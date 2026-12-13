//! The Grok Build desktop app's instruction loader: `/Applications/Cursor.app` 3.33.23, rebranded
//! Grok Build. Modeled on its bundled agent daemon's `LocalCursorRulesService`
//! (`extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs`), which was run
//! offline against fixture workspaces: the rule list it returns is observed, how the model then
//! applies each rule type is documented by the vendor, not observed.
//!
//! The app walks from the workspace up to `/`. In each folder it reads `.cursor/rules/**/*.mdc`
//! (a ripgrep walk that follows symlinks, includes hidden files and honours ignore files), then
//! `CLAUDE.md` and `CLAUDE.local.md`, then `AGENTS.md`. It reads `.cursorrules` at the Git root,
//! and in a Git workspace also the named files and `.cursor/rules` found in subfolders. Before
//! returning, it drops a named Markdown file (`AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`) whose
//! identity or trimmed text a kept one in the same or an ancestor folder already has; `.mdc`
//! rules and `.cursorrules` are never compared, so the duplicate check treats each as its own
//! copy. `~/.cursor/rules` therefore loads only for a workspace inside the home folder.
//!
//! Unsupported: User Rules from the app's Settings, which sync with the Grok Build account where
//! mdmanager cannot read them; the Settings switch "Include Third-Party Plugins, Skills, and Other
//! Configs" (on by default, kept in the app's own storage), which Context assumes is on; the
//! team and global ignore lists; `.cursorignore` files below the workspace; a rule's `metadata`
//! (`scopedTo`, `environments`); the app's hooks, skills and plugins.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ignore::WalkBuilder;
use ignore::gitignore::GitignoreBuilder;
use ignore::overrides::OverrideBuilder;

use super::duplicate_instructions::{FileIdentity, LoadedInstructions};
use super::grok_desktop_mdc::{GrokDesktopRuleType, read_grok_desktop_rule};
use super::{
    Audit, ContextRuntime, ContextSource, SourceGroup, SourceState, display_path, push_source,
    sort_sources, source_group,
};
use crate::config::Paths;
use crate::git_worktree;

/// The named Markdown files the app reads in each folder, in its order. `CLAUDE.md` and
/// `CLAUDE.local.md` need third-party extensibility, which Context assumes is on (the default).
const GROK_DESKTOP_NAMED_FILES: [&str; 3] = ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];

/// The ignore files the app's ripgrep walks honour, in the folders they walk and above them.
/// The TUI watches them.
pub(crate) const GROK_DESKTOP_WALK_IGNORE_FILES: [&str; 3] = [".gitignore", ".ignore", ".rgignore"];

/// The app sends only this many bytes of a named Markdown file, then a truncation marker.
const GROK_DESKTOP_MARKDOWN_CAP: usize = 100 * 1024;

/// Folders whose contents the app's subfolder walk skips at any depth (`DEFAULT_GLOB_IGNORE_DIRS`,
/// matched in any letter case).
const GROK_DESKTOP_SKIPPED_FOLDERS: [&str; 18] = [
    "node_modules",
    ".git",
    ".turbo",
    ".next",
    ".cache",
    ".pnpm",
    ".yarn",
    "dist",
    "build",
    "out",
    "target",
    ".vscode",
    ".idea",
    "venv",
    "__pycache__",
    "logs",
    "tmp",
    "temp",
];

/// macOS home folders whose presence below the workspace stops the subfolder walk, with
/// `/Volumes`.
const GROK_DESKTOP_PROTECTED_HOME_FOLDERS: [&str; 8] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Music",
    "Movies",
    "Pictures",
    "Library",
    ".Trash",
];

/// Which kind of instruction file a candidate is, which decides how the app reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DesktopFileKind {
    /// A Cursor `.mdc` rule, loaded by its frontmatter type.
    CursorRule,
    /// The legacy `.cursorrules` file, always applied.
    LegacyCursorRules,
    /// `AGENTS.md`, `CLAUDE.md` or `CLAUDE.local.md`, always applied and deduplicated.
    NamedMarkdown,
}

struct DesktopCandidate {
    path: PathBuf,
    scope: String,
    kind: DesktopFileKind,
    /// Found by the subfolder walk below the workspace.
    subfolder: bool,
}

/// One named Markdown file the app would load, before its duplicate pass.
struct NamedMarkdown {
    index: usize,
    folder: PathBuf,
    identity: FileIdentity,
    trimmed: String,
    is_agents: bool,
}

/// The Grok Build desktop app's instruction files for a workspace opened at `directory`: startup
/// rules from the folders between `/` and the workspace (general to specific), then rules that
/// load when relevant, then subfolder instructions. Files the app drops are listed as excluded
/// with the reason.
pub(super) fn resolve_grok_desktop(directory: &Path, paths: &Paths) -> Audit {
    let git_root = git_worktree::worktree_root(directory).ok();
    let workspace_root = git_root.clone().unwrap_or_else(|| directory.to_owned());
    let real_workspace = fs::canonicalize(directory).ok();

    let candidates = grok_desktop_candidates(directory, paths, &workspace_root, git_root.is_some());
    let mut states = candidates
        .iter()
        .map(|candidate| grok_desktop_state(candidate, real_workspace.as_deref(), paths, directory))
        .collect::<Vec<_>>();
    drop_grok_desktop_named_duplicates(&candidates, &mut states, paths, directory);

    let mut sources = Vec::new();
    for (candidate, state) in candidates.iter().zip(states) {
        // Every subfolder file is listed with the subfolder instructions, also one the app skips.
        let group = if candidate.subfolder {
            SourceGroup::Nested
        } else {
            source_group(&state)
        };
        push_source(
            &mut sources,
            &candidate.path,
            &candidate.scope,
            group,
            state,
            paths,
            directory,
        );
    }
    sort_sources(&mut sources);
    let startup = sources
        .iter()
        .filter(|source| {
            matches!(
                source.state,
                SourceState::Startup | SourceState::Truncated { .. }
            )
        })
        .count();
    let mut watched_files = directory
        .ancestors()
        .map(|ancestor| ancestor.join(".cursorignore"))
        .collect::<Vec<_>>();
    watched_files.push(workspace_root.join(".cursorrules"));
    Audit {
        runtime: ContextRuntime::GrokDesktop,
        directory: directory.to_owned(),
        sources,
        hooks: None,
        antigravity_plugins: None,
        compared_files: Vec::new(),
        watched_files,
        watched_folders: Vec::new(),
        warnings: Vec::new(),
        summary: format!(
            "{startup} load at startup · User Rules in the app's Settings sync with your Grok Build account and are not shown"
        ),
    }
}

/// Every file the app considers, in the order Context lists them: for each folder from `/` down
/// to the workspace, `.cursorrules` at the Git root, the folder's `.cursor/rules` rules, then its
/// named files; then the subfolder files of a Git workspace.
fn grok_desktop_candidates(
    directory: &Path,
    paths: &Paths,
    workspace_root: &Path,
    in_repo: bool,
) -> Vec<DesktopCandidate> {
    let mut candidates = Vec::new();
    let mut ancestors = directory.ancestors().collect::<Vec<_>>();
    ancestors.reverse();
    for folder in ancestors {
        if folder == workspace_root {
            let legacy = folder.join(".cursorrules");
            if fs::metadata(&legacy).is_ok_and(|metadata| metadata.is_file()) {
                candidates.push(DesktopCandidate {
                    path: legacy,
                    scope: "legacy rule".into(),
                    kind: DesktopFileKind::LegacyCursorRules,
                    subfolder: false,
                });
            }
        }
        let scope = if folder == paths.home {
            "user rule"
        } else if folder.starts_with(workspace_root) {
            "project rule"
        } else {
            "ancestor rule"
        };
        candidates.extend(grok_desktop_folder_rules(folder, scope, paths));
        let scope = if folder == directory {
            "launch directory"
        } else if folder == paths.home {
            "home folder"
        } else if folder.starts_with(workspace_root) {
            "project ancestor"
        } else {
            "ancestor folder"
        };
        for name in GROK_DESKTOP_NAMED_FILES {
            let path = folder.join(name);
            if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                candidates.push(DesktopCandidate {
                    path,
                    scope: scope.into(),
                    kind: DesktopFileKind::NamedMarkdown,
                    subfolder: false,
                });
            }
        }
    }
    if in_repo && grok_desktop_walks_subfolders(directory, paths) {
        candidates.extend(grok_desktop_subfolder_files(directory, paths));
    }
    candidates
}

/// The rules of one folder's `.cursor/rules`, at any depth, as candidates with `scope`.
fn grok_desktop_folder_rules(folder: &Path, scope: &str, paths: &Paths) -> Vec<DesktopCandidate> {
    let rules = folder.join(".cursor/rules");
    if !rules.is_dir() {
        return Vec::new();
    }
    grok_desktop_rule_files(&rules, paths)
        .into_iter()
        .map(|path| DesktopCandidate {
            path,
            scope: scope.into(),
            kind: DesktopFileKind::CursorRule,
            subfolder: false,
        })
        .collect()
}

/// The Grok Build desktop app's home rules (`~/.cursor/rules`, scope `user rule`) for a workspace
/// opened at `directory`, listed as `resolve_grok_desktop` lists them, without its walk of the
/// workspace's other folders and Git subfolders: TUI Home reads them on every refresh to list
/// the Global files, and that walk can take most of a second in a large repository. Empty for a
/// workspace outside the home folder, since the app reads `~/.cursor/rules` only inside it.
pub(crate) fn grok_desktop_home_rules(directory: &Path, paths: &Paths) -> Vec<ContextSource> {
    if !directory.ancestors().any(|folder| folder == paths.home) {
        return Vec::new();
    }
    let real_workspace = fs::canonicalize(directory).ok();
    let mut sources = Vec::new();
    for candidate in grok_desktop_folder_rules(&paths.home, "user rule", paths) {
        let state = grok_desktop_state(&candidate, real_workspace.as_deref(), paths, directory);
        push_source(
            &mut sources,
            &candidate.path,
            &candidate.scope,
            source_group(&state),
            state,
            paths,
            directory,
        );
    }
    sort_sources(&mut sources);
    sources
}

/// A ripgrep walk as the app runs it (`rg --files --hidden --no-require-git --follow`, with
/// `--iglob` patterns in any letter case): hidden files count and symlinks are followed. A file a
/// positive glob matches is always listed, as in ripgrep; `.gitignore`, `.ignore` and `.rgignore`
/// files (also outside a repository) only keep the walk out of the folders they ignore. Your
/// global Git excludes apply only when `paths` is this process's own home.
fn grok_desktop_walk(root: &Path, paths: &Paths, globs: &[&str]) -> WalkBuilder {
    let own_home = env::var_os("HOME").map(PathBuf::from).as_ref() == Some(&paths.home);
    let mut overrides = OverrideBuilder::new(root);
    overrides.case_insensitive(true).ok();
    for glob in globs {
        overrides.add(glob).ok();
    }
    let mut walk = WalkBuilder::new(root);
    walk.hidden(false)
        .follow_links(true)
        .require_git(false)
        .git_global(own_home)
        .add_custom_ignore_filename(".rgignore");
    if let Ok(overrides) = overrides.build() {
        walk.overrides(overrides);
    }
    walk
}

/// The `.mdc` files anywhere below one `.cursor/rules` folder, in any letter case, sorted.
fn grok_desktop_rule_files(rules: &Path, paths: &Paths) -> Vec<PathBuf> {
    let mut files = grok_desktop_walk(rules, paths, &["**/*.mdc"])
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(ignore::DirEntry::into_path)
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// Whether the app walks the workspace's subfolders: not in the home folder, and on macOS not
/// when a protected home folder or `/Volumes` lies below the workspace.
fn grok_desktop_walks_subfolders(directory: &Path, paths: &Paths) -> bool {
    if directory == paths.home {
        return false;
    }
    if !cfg!(target_os = "macos") {
        return true;
    }
    let protected = GROK_DESKTOP_PROTECTED_HOME_FOLDERS
        .iter()
        .map(|folder| paths.home.join(folder))
        .chain(std::iter::once(PathBuf::from("/Volumes")));
    let lowered = directory.to_string_lossy().to_lowercase();
    !protected.into_iter().any(|folder| {
        let folder = folder.to_string_lossy().to_lowercase();
        folder.len() > lowered.len()
            && folder.starts_with(&lowered)
            && (lowered.ends_with('/') || folder.as_bytes()[lowered.len()] == b'/')
    })
}

/// The named files and `.cursor/rules/**/*.mdc` rules the app finds in the workspace's
/// subfolders, not in the workspace folder itself.
fn grok_desktop_subfolder_files(directory: &Path, paths: &Paths) -> Vec<DesktopCandidate> {
    // The app's include globs (the third-party names assumed on) and its skipped folders.
    let mut globs = vec![
        "*/**/.cursor/**".to_owned(),
        "*/**/AGENTS.md".to_owned(),
        "*/**/CLAUDE.md".to_owned(),
        "*/**/CLAUDE.local.md".to_owned(),
    ];
    globs.extend(
        GROK_DESKTOP_SKIPPED_FOLDERS
            .iter()
            .map(|folder| format!("!**/{folder}/**")),
    );
    let globs = globs.iter().map(String::as_str).collect::<Vec<_>>();
    let walk = grok_desktop_walk(directory, paths, &globs);
    let mut rules = Vec::new();
    let mut named = Vec::new();
    for entry in walk.build().flatten() {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.into_path();
        let Ok(relative) = path.strip_prefix(directory) else {
            continue;
        };
        let components = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>();
        let Some((name, folders)) = components.split_last() else {
            continue;
        };
        if folders.is_empty() {
            continue;
        }
        if GROK_DESKTOP_NAMED_FILES.contains(name) {
            named.push(path);
        } else if name.ends_with(".mdc")
            && folders.windows(2).skip(1).any(|pair| {
                pair[0].eq_ignore_ascii_case(".cursor") && pair[1].eq_ignore_ascii_case("rules")
            })
        {
            rules.push(path);
        }
    }
    rules.sort();
    named.sort();
    rules
        .into_iter()
        .map(|path| (path, "subfolder rule", DesktopFileKind::CursorRule))
        .chain(
            named
                .into_iter()
                .map(|path| (path, "subfolder", DesktopFileKind::NamedMarkdown)),
        )
        .map(|(path, scope, kind)| DesktopCandidate {
            path,
            scope: scope.into(),
            kind,
            subfolder: true,
        })
        .collect()
}

/// The `.cursorignore` file whose patterns last decide `path`, when they ignore it. The app checks
/// a named Markdown file's resolved path against the `.cursorignore` of every folder above it.
fn grok_desktop_cursorignore(path: &Path) -> Option<PathBuf> {
    let real = fs::canonicalize(path).ok()?;
    let mut folders = real.ancestors().skip(1).collect::<Vec<_>>();
    folders.reverse();
    let mut ignored_by = None;
    for folder in folders {
        let file = folder.join(".cursorignore");
        if !file.is_file() {
            continue;
        }
        let mut builder = GitignoreBuilder::new(folder);
        if builder.add(&file).is_some() {
            continue;
        }
        let Ok(gitignore) = builder.build() else {
            continue;
        };
        let matched = gitignore.matched_path_or_any_parents(&real, false);
        if matched.is_ignore() {
            ignored_by = Some(file);
        } else if matched.is_whitelist() {
            ignored_by = None;
        }
    }
    ignored_by
}

/// Why the app refuses `path` as an instruction file (`isLoadableRuleFile`), if it does. It reads
/// any file that is not a symlink. It follows a symlink only when no `.cursorignore` ignores the
/// target, and the target is named `*.md`, `*.mdc`, `*.markdown` or `.cursorrules` or lies inside
/// the workspace.
fn grok_desktop_link_refusal(
    path: &Path,
    real_workspace: Option<&Path>,
    paths: &Paths,
    directory: &Path,
) -> Option<String> {
    if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return None;
    }
    let Ok(target) = fs::canonicalize(path) else {
        return Some("broken symlink: the app skips it".into());
    };
    if let Some(ignore) = grok_desktop_cursorignore(&target) {
        return Some(format!(
            "symlink to {}, which {} ignores: the app skips it",
            display_path(&target, paths, directory),
            display_path(&ignore, paths, directory)
        ));
    }
    let instruction_name = target.extension().is_some_and(|extension| {
        ["md", "mdc", "markdown"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    }) || target
        .file_name()
        .is_some_and(|name| name == ".cursorrules");
    let inside_workspace = real_workspace
        .is_some_and(|workspace| target != workspace && target.starts_with(workspace));
    (!instruction_name && !inside_workspace).then(|| {
        "symlink to a file outside the workspace that is not named *.md, *.mdc or *.markdown: the app skips it".into()
    })
}

/// What the app does with one candidate, before its duplicate pass.
fn grok_desktop_state(
    candidate: &DesktopCandidate,
    real_workspace: Option<&Path>,
    paths: &Paths,
    directory: &Path,
) -> SourceState {
    if let Some(reason) =
        grok_desktop_link_refusal(&candidate.path, real_workspace, paths, directory)
    {
        return SourceState::Excluded(reason);
    }
    let Ok(content) = fs::read_to_string(&candidate.path) else {
        // Context reports it unreadable when it reads the file again.
        return SourceState::Startup;
    };
    let folder = || display_path(&grok_desktop_subfolder(&candidate.path), paths, directory);
    match candidate.kind {
        DesktopFileKind::LegacyCursorRules => SourceState::Startup,
        DesktopFileKind::NamedMarkdown => {
            if let Some(ignore) = grok_desktop_cursorignore(&candidate.path) {
                return SourceState::Excluded(format!(
                    "ignored by {}: the app skips it",
                    display_path(&ignore, paths, directory)
                ));
            }
            if candidate.subfolder {
                SourceState::Nested(format!(
                    "subfolder instructions: the app applies them when the agent works on files in {}",
                    folder()
                ))
            } else if content.len() > GROK_DESKTOP_MARKDOWN_CAP {
                SourceState::Truncated {
                    included: grok_desktop_markdown_end(&content),
                    total: content.len(),
                }
            } else {
                SourceState::Startup
            }
        }
        DesktopFileKind::CursorRule => {
            let Some(rule) = read_grok_desktop_rule(&content) else {
                return SourceState::Excluded(
                    "Cursor rule without a --- frontmatter header: the app skips it".into(),
                );
            };
            match rule.rule_type {
                GrokDesktopRuleType::AlwaysApply if candidate.subfolder => {
                    SourceState::Nested(format!(
                        "always-applied rule found in subfolder {}: the app sends it, and its documentation does not say whether it applies outside that folder",
                        folder()
                    ))
                }
                GrokDesktopRuleType::AlwaysApply => SourceState::Startup,
                GrokDesktopRuleType::FileGlobs(globs) => SourceState::Relevant(format!(
                    "attached when a file matching {} is in context",
                    globs.join(", ")
                )),
                GrokDesktopRuleType::AgentFetched(description) => SourceState::Relevant(format!(
                    "the agent sees its description \"{description}\" and reads the rule when it decides the rule applies"
                )),
                GrokDesktopRuleType::Manual => SourceState::Excluded(
                    "manual rule: no alwaysApply: true, globs or description, so it applies only when you mention it with @".into(),
                ),
            }
        }
    }
}

/// The folder subfolder instructions apply to: the folder holding a named file, or the one
/// holding the `.cursor` folder of a rule.
fn grok_desktop_subfolder(path: &Path) -> PathBuf {
    path.ancestors()
        .find(|ancestor| {
            ancestor
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(".cursor"))
        })
        .unwrap_or(path)
        .parent()
        .map_or_else(|| path.to_owned(), Path::to_owned)
}

/// Where the app cuts an oversized named Markdown file: at the cap, moved back to a character
/// boundary.
fn grok_desktop_markdown_end(content: &str) -> usize {
    let mut end = GROK_DESKTOP_MARKDOWN_CAP.min(content.len());
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// The text the app sends for the named Markdown file `path`: whole, or cut at the cap and
/// followed by its truncation marker, which names the file and its size in KB
/// (`truncateRuleMarkdownFile`). The app compares this text in its duplicate pass.
fn grok_desktop_markdown_text(path: &Path, content: &str) -> String {
    if content.len() <= GROK_DESKTOP_MARKDOWN_CAP {
        return content.to_owned();
    }
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    // JavaScript's Math.round: halves round up.
    let size_kb = (content.len() + 512) / 1024;
    format!(
        "{}\n\n[truncated: {name} is {size_kb} KB; only the first {} KB is included]",
        &content[..grok_desktop_markdown_end(content)],
        GROK_DESKTOP_MARKDOWN_CAP / 1024
    )
}

/// The app's duplicate pass (`dedupeInstructionMarkdownItems`): over the named Markdown files it
/// would load, shallowest folder first and `AGENTS.md` first within a folder, it drops a file when
/// a kept one in the same or an ancestor folder is the same file (device and inode, through
/// symlinks and hard links) or has the same trimmed text. Folders compare by the paths the app
/// found, not resolved ones.
fn drop_grok_desktop_named_duplicates(
    candidates: &[DesktopCandidate],
    states: &mut [SourceState],
    paths: &Paths,
    directory: &Path,
) {
    let mut named = candidates
        .iter()
        .zip(states.iter())
        .enumerate()
        .filter(|(_, (candidate, state))| {
            candidate.kind == DesktopFileKind::NamedMarkdown
                && matches!(
                    state,
                    SourceState::Startup | SourceState::Truncated { .. } | SourceState::Nested(_)
                )
        })
        .filter_map(|(index, (candidate, _))| {
            let content = fs::read_to_string(&candidate.path).ok()?;
            Some(NamedMarkdown {
                index,
                folder: candidate.path.parent()?.to_owned(),
                identity: grok_desktop_identity(&candidate.path),
                trimmed: grok_desktop_markdown_text(&candidate.path, &content)
                    .trim()
                    .to_owned(),
                is_agents: candidate
                    .path
                    .file_name()
                    .is_some_and(|name| name == "AGENTS.md"),
            })
        })
        .collect::<Vec<_>>();
    // A stable sort, as the app's: candidates keep their discovery order within a rank.
    named.sort_by_key(|file| {
        (
            file.folder.components().count(),
            usize::from(!file.is_agents),
        )
    });
    let mut kept: Vec<&NamedMarkdown> = Vec::new();
    let mut dropped = Vec::new();
    for file in &named {
        let original = kept.iter().find(|kept| {
            file.folder.starts_with(&kept.folder)
                && (kept.identity == file.identity || kept.trimmed == file.trimmed)
        });
        match original {
            Some(original) => {
                let reason = if original.identity == file.identity {
                    "same file as"
                } else {
                    "same text as"
                };
                dropped.push((file.index, reason, original.index));
            }
            None => kept.push(file),
        }
    }
    for (index, reason, original) in dropped {
        states[index] = SourceState::Excluded(format!(
            "{reason} {}: the app loads it once",
            display_path(&candidates[original].path, paths, directory)
        ));
    }
}

/// A file's identity as the app's duplicate pass reads it: device and inode through symlinks,
/// else its resolved path.
fn grok_desktop_identity(path: &Path) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if let Ok(metadata) = fs::metadata(path) {
            return FileIdentity::Inode {
                device: metadata.dev(),
                inode: metadata.ino(),
            };
        }
    }
    FileIdentity::Path(fs::canonicalize(path).unwrap_or_else(|_| path.to_owned()))
}

/// The app's startup files with the text each sends, for the duplicate-instruction check: a `.mdc`
/// rule's text after its frontmatter as the app splits it, a named Markdown file up to the cap,
/// `.cursorrules` whole. Every file is its own copy: the app's duplicate pass has already dropped
/// the named files it loads once, and it never compares `.mdc` rules or `.cursorrules`, even two
/// paths to one file.
pub(super) fn grok_desktop_loaded_instructions(
    sources: &[ContextSource],
) -> Vec<LoadedInstructions> {
    let mut seen = HashSet::new();
    sources
        .iter()
        .filter(|source| {
            matches!(
                source.state,
                SourceState::Startup | SourceState::Truncated { .. }
            ) && seen.insert(source.path.clone())
        })
        .enumerate()
        .map(|(index, source)| {
            let text = if source
                .path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mdc"))
            {
                read_grok_desktop_rule(&source.content).map_or_else(String::new, |rule| rule.text)
            } else if source
                .path
                .file_name()
                .is_some_and(|name| name == ".cursorrules")
            {
                source.content.to_string()
            } else {
                grok_desktop_markdown_text(&source.path, &source.content)
            };
            LoadedInstructions {
                path: source.path.clone(),
                display: source.display.clone(),
                identity: FileIdentity::Separate(index),
                text,
                fix: None,
                setting_fix: None,
                parts: Vec::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn git_init(directory: &Path) {
        fs::create_dir_all(directory).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(directory)
                .status()
                .unwrap()
                .success()
        );
    }

    fn state(audit: &Audit, path: &Path) -> Option<SourceState> {
        audit
            .sources
            .iter()
            .find(|source| source.path == path)
            .map(|source| source.state.clone())
    }

    fn excluded_because(audit: &Audit, path: &Path, needle: &str) -> bool {
        matches!(state(audit, path), Some(SourceState::Excluded(reason)) if reason.contains(needle))
    }

    const ALWAYS: &str = "---\nalwaysApply: true\n---\n\n";

    /// The fixture the desktop 3.33.23 loader was run on offline, with the files it returned.
    #[test]
    fn grok_desktop_lists_what_the_app_loader_returns_and_drops() {
        let temp = TempDir::new().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let paths = Paths::for_home(&home);
        let project = home.join("proj");
        git_init(&project);
        let shared = "# Global\n\nSECTION-BODY-shared\n";
        let rules = home.join(".cursor/rules");
        write(&rules.join("mdmanager.mdc"), &format!("{ALWAYS}{shared}"));
        write(&rules.join("copy.mdc"), &format!("{ALWAYS}{shared}"));
        write(&rules.join("sub/nested.mdc"), &format!("{ALWAYS}NESTED"));
        write(
            &rules.join("desc.mdc"),
            "---\ndescription: Use for tests\n---\nDESC",
        );
        write(&rules.join("globs.mdc"), "---\nglobs: \"*.rs\"\n---\nGLOB");
        write(&rules.join("empty.mdc"), "---\n---\nEMPTY");
        write(&rules.join("noheader.mdc"), "NO-HEADER");
        write(
            &rules.join("quoted.mdc"),
            "---\nalwaysApply: \"true\"\n---\nQUOTED",
        );
        write(&rules.join("plain.md"), "PLAIN");
        write(&home.join("AGENTS.md"), shared);
        write(&project.join("AGENTS.md"), &format!("\n\n{shared}\n\n"));
        symlink("AGENTS.md", project.join("CLAUDE.md")).unwrap();
        write(&project.join("CLAUDE.local.md"), "LOCAL");
        write(&project.join(".cursorrules"), "LEGACY");
        write(
            &project.join(".cursor/rules/proj.mdc"),
            &format!("{ALWAYS}PROJECT"),
        );
        write(&root.join("outside/x.mdc"), &format!("{ALWAYS}OUTSIDE"));
        symlink(
            root.join("outside/x.mdc"),
            project.join(".cursor/rules/link.mdc"),
        )
        .unwrap();
        write(&root.join("outside/shared.txt"), "OUTSIDE-TXT");
        fs::create_dir_all(project.join("sub2")).unwrap();
        symlink(
            root.join("outside/shared.txt"),
            project.join("sub2/AGENTS.md"),
        )
        .unwrap();
        write(&project.join("sub2/CLAUDE.md"), shared);
        write(&project.join("sub/AGENTS.md"), "SUB");
        write(
            &project.join("sub/.cursor/rules/n.mdc"),
            &format!("{ALWAYS}SUB-RULE"),
        );
        write(&project.join("a/AGENTS.md"), "SIBLING");
        write(&project.join("b/AGENTS.md"), "SIBLING");
        write(&project.join("node_modules/x/AGENTS.md"), "DEPENDENCY");
        // A `.cursorignore` that ignores a symlink's target hides the link, also a rule's.
        write(
            &project.join("for-ignore.mdc"),
            &format!("{ALWAYS}IGNORED-TARGET"),
        );
        write(&project.join(".cursorignore"), "for-ignore.mdc\n");
        symlink(
            project.join("for-ignore.mdc"),
            project.join(".cursor/rules/ignored-link.mdc"),
        )
        .unwrap();
        write(
            &project.join(".cursor/rules/regular.mdc"),
            &format!("{ALWAYS}IGNORED-TARGET"),
        );

        let audit = resolve_grok_desktop(&project, &paths);
        for always in [
            rules.join("mdmanager.mdc"),
            rules.join("copy.mdc"),
            rules.join("sub/nested.mdc"),
            home.join("AGENTS.md"),
            project.join(".cursorrules"),
            project.join(".cursor/rules/proj.mdc"),
            project.join(".cursor/rules/link.mdc"),
            project.join(".cursor/rules/regular.mdc"),
            project.join("CLAUDE.local.md"),
        ] {
            assert_eq!(
                state(&audit, &always),
                Some(SourceState::Startup),
                "{always:?}"
            );
        }
        assert!(matches!(
            state(&audit, &rules.join("desc.mdc")),
            Some(SourceState::Relevant(_))
        ));
        assert!(matches!(
            state(&audit, &rules.join("globs.mdc")),
            Some(SourceState::Relevant(_))
        ));
        for manual in ["empty.mdc", "quoted.mdc"] {
            assert!(excluded_because(&audit, &rules.join(manual), "manual rule"));
        }
        assert!(excluded_because(
            &audit,
            &rules.join("noheader.mdc"),
            "frontmatter"
        ));
        assert_eq!(state(&audit, &rules.join("plain.md")), None);
        // The duplicate pass keeps the shallowest copy of a named file, by text or identity.
        for dropped in [
            project.join("AGENTS.md"),
            project.join("CLAUDE.md"),
            project.join("sub2/CLAUDE.md"),
        ] {
            assert!(
                excluded_because(&audit, &dropped, "the app loads it once"),
                "{dropped:?}"
            );
        }
        assert!(excluded_because(
            &audit,
            &project.join("sub2/AGENTS.md"),
            "symlink"
        ));
        assert!(excluded_because(
            &audit,
            &project.join(".cursor/rules/ignored-link.mdc"),
            "./.cursorignore ignores"
        ));
        // Subfolder files load, siblings are never compared, dependency folders are skipped.
        for nested in [
            "sub/AGENTS.md",
            "sub/.cursor/rules/n.mdc",
            "a/AGENTS.md",
            "b/AGENTS.md",
        ] {
            assert!(
                matches!(
                    state(&audit, &project.join(nested)),
                    Some(SourceState::Nested(_))
                ),
                "{nested}"
            );
        }
        assert_eq!(
            state(&audit, &project.join("node_modules/x/AGENTS.md")),
            None
        );
        // `.mdc` rules are never deduplicated, so the copies and ~/AGENTS.md all load.
        let warnings = super::super::duplicate_instructions::duplicate_instruction_warnings(
            ContextRuntime::GrokDesktop,
            &grok_desktop_loaded_instructions(&audit.sources),
            &project,
            None,
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        for file in [
            "~/.cursor/rules/copy.mdc",
            "~/.cursor/rules/mdmanager.mdc",
            "~/AGENTS.md",
        ] {
            assert!(warnings[0].contains(file), "{warnings:?}");
        }
        assert!(!warnings[0].contains("./AGENTS.md"), "{warnings:?}");
    }

    #[test]
    fn grok_desktop_reads_home_rules_only_below_home_and_honours_ignore_files() {
        let temp = TempDir::new().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let paths = Paths::for_home(&home);
        let home_rule = home.join(".cursor/rules/mdmanager.mdc");
        write(&home_rule, &format!("{ALWAYS}HOME"));
        write(
            &home.join(".cursor/rules/team/manual.mdc"),
            "---\n---\nMANUAL",
        );
        // TUI Home lists the home rules without the workspace walk; they match the full audit's.
        let home_rules_match = |audit: &Audit, directory: &Path| {
            let listed = |sources: &[ContextSource]| {
                sources
                    .iter()
                    .filter(|source| source.scope == "user rule")
                    .map(|source| (source.path.clone(), source.group, source.state.clone()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                listed(&grok_desktop_home_rules(directory, &paths)),
                listed(&audit.sources)
            );
        };
        let elsewhere = root.join("elsewhere/repo");
        git_init(&elsewhere);
        write(&elsewhere.join("AGENTS.md"), "ELSEWHERE");
        let audit = resolve_grok_desktop(&elsewhere, &paths);
        assert_eq!(state(&audit, &home_rule), None);
        home_rules_match(&audit, &elsewhere);
        assert_eq!(
            state(&audit, &elsewhere.join("AGENTS.md")),
            Some(SourceState::Startup)
        );

        let project = home.join("proj");
        git_init(&project);
        write(&project.join("AGENTS.md"), "ROOT");
        write(&project.join("CLAUDE.local.md"), "LOCAL");
        write(&project.join("sub/CLAUDE.md"), "SUB");
        write(&project.join("ignored/AGENTS.md"), "IGNORED");
        // A subfolder's `.cursorignore` hides the named files below it (observed).
        write(&project.join("packages/a/AGENTS.md"), "PACKAGE");
        write(&project.join("packages/a/.cursorignore"), "AGENTS.md\n");
        write(
            &project.join(".cursor/rules/sub/s.mdc"),
            &format!("{ALWAYS}SUB-RULE"),
        );
        write(
            &project.join(".cursor/rules/team.mdc"),
            &format!("{ALWAYS}TEAM"),
        );
        // `.gitignore` only keeps the walks out of folders it ignores below the walk's start (as
        // ripgrep, whose include globs beat ignore files), never the named files of the walk up.
        write(
            &project.join(".gitignore"),
            ".cursor/\nteam.mdc\nignored/\nCLAUDE.local.md\nsub/\n",
        );
        // `.cursorignore` above the workspace applies to named files, never to rules.
        write(&home.join(".cursorignore"), "AGENTS.md\n.cursor/\n");
        let audit = resolve_grok_desktop(&project, &paths);
        assert_eq!(state(&audit, &home_rule), Some(SourceState::Startup));
        home_rules_match(&audit, &project);
        assert_eq!(grok_desktop_home_rules(&project, &paths).len(), 2);
        assert!(excluded_because(
            &audit,
            &project.join("AGENTS.md"),
            "~/.cursorignore"
        ));
        assert_eq!(
            state(&audit, &project.join("CLAUDE.local.md")),
            Some(SourceState::Startup)
        );
        assert_eq!(state(&audit, &project.join("ignored/AGENTS.md")), None);
        assert!(excluded_because(
            &audit,
            &project.join("packages/a/AGENTS.md"),
            "./packages/a/.cursorignore"
        ));
        assert_eq!(
            state(&audit, &project.join(".cursor/rules/sub/s.mdc")),
            None
        );
        assert_eq!(
            state(&audit, &project.join(".cursor/rules/team.mdc")),
            Some(SourceState::Startup)
        );
        assert_eq!(state(&audit, &project.join("sub/CLAUDE.md")), None);

        // The app compares an oversized named file with its truncation marker, which names the
        // file and its size, so copies that share only the first 100 KB all load.
        let big = root.join("big");
        let prefix = "x".repeat(GROK_DESKTOP_MARKDOWN_CAP);
        write(&big.join("AGENTS.md"), &format!("{prefix}AGENTS-TAIL"));
        write(&big.join("CLAUDE.md"), &format!("{prefix}CLAUDE-TAIL"));
        write(&big.join("CLAUDE.local.md"), &prefix);
        let audit = resolve_grok_desktop(&big, &paths);
        for name in ["AGENTS.md", "CLAUDE.md"] {
            assert!(
                matches!(
                    state(&audit, &big.join(name)),
                    Some(SourceState::Truncated { .. })
                ),
                "{name}"
            );
        }
        assert_eq!(
            state(&audit, &big.join("CLAUDE.local.md")),
            Some(SourceState::Startup)
        );
    }
}
