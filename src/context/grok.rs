//! Grok Build's instruction loader, modeled on Grok Build 2.0.9: its bundled guides
//! (`12-project-rules.md`, `05-configuration.md`) and observed `grok inspect --json` rows and
//! captured prompts. Grok loads every file it finds; nothing is selected per directory, imports
//! are not expanded, files are never truncated, and rule frontmatter is ignored, so every rule is
//! always applied. Unsupported: `AGENTS.override.md`, which Grok does not read.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::{
    Audit, ContextRuntime, ContextSource, SourceGroup, SourceState, ancestors_from, display_path,
    priority_same_file, push_source, regular_file, runtime_config_dir, scope_for,
};
use crate::config::{GlobalConfig, Paths};
use crate::git_worktree;

/// Grok's instruction filenames in its per-directory candidate order. On a case-insensitive disk
/// `Agents.md` finds `AGENTS.md` first, and Grok matches `.gitignore` against that spelling.
pub(crate) const GROK_INSTRUCTION_CANDIDATES: [&str; 6] = [
    "Agents.md",
    "Claude.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENT.md",
    "AGENTS.md",
];

/// Claude Code memory files Grok probes in every home root and project directory.
pub(crate) const GROK_DOT_CLAUDE_CANDIDATES: [&str; 2] =
    [".claude/CLAUDE.md", ".claude/CLAUDE.local.md"];

/// A Grok harness-compatibility cell that gates another runtime's instruction files. Each
/// defaults to on; its environment variable beats `$GROK_HOME/config.toml`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GrokCompatCell {
    ClaudeAgents,
    ClaudeRules,
    CursorAgents,
    CursorRules,
}

impl GrokCompatCell {
    const ALL: [Self; 4] = [
        Self::ClaudeAgents,
        Self::ClaudeRules,
        Self::CursorAgents,
        Self::CursorRules,
    ];

    /// The cell's name in reasons, then its `[compat.<vendor>] <surface>` keys in `config.toml`.
    const fn config_key(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::ClaudeAgents => ("[compat.claude] agents", "claude", "agents"),
            Self::ClaudeRules => ("[compat.claude] rules", "claude", "rules"),
            Self::CursorAgents => ("[compat.cursor] agents", "cursor", "agents"),
            Self::CursorRules => ("[compat.cursor] rules", "cursor", "rules"),
        }
    }

    const fn env_var(self) -> &'static str {
        match self {
            Self::ClaudeAgents => "GROK_CLAUDE_AGENTS_ENABLED",
            Self::ClaudeRules => "GROK_CLAUDE_RULES_ENABLED",
            Self::CursorAgents => "GROK_CURSOR_AGENTS_ENABLED",
            Self::CursorRules => "GROK_CURSOR_RULES_ENABLED",
        }
    }
}

/// What Grok reads from `$GROK_HOME` to decide which instruction files load.
struct GrokSettings {
    home: PathBuf,
    /// Each turned-off compat cell with the reason Context reports for the files it removes.
    disabled: Vec<(GrokCompatCell, String)>,
    extra_rule_dirs: Vec<PathBuf>,
    folder_trust: bool,
    /// Canonical folders `trusted_folders.toml` marks trusted.
    trusted_folders: Vec<PathBuf>,
    warnings: Vec<String>,
}

/// `GROK_HOME` (default `~/.grok`); like other runtime directories, the environment applies only
/// when `paths` describes the process's own home.
pub(crate) fn grok_home(paths: &Paths) -> PathBuf {
    runtime_config_dir(paths, "GROK_HOME", ".grok")
}

/// `extra_rule_dirs` from `$GROK_HOME/config.toml`; entries must be absolute or start with `~/`.
pub(crate) fn grok_extra_rule_dirs(paths: &Paths) -> Vec<PathBuf> {
    grok_settings(paths).extra_rule_dirs
}

/// A Grok boolean environment value; anything else leaves the setting to `config.toml`.
fn grok_env_flag(paths: &Paths, name: &str) -> Option<bool> {
    if env::var_os("HOME").map(PathBuf::from).as_ref() != Some(&paths.home) {
        return None;
    }
    match env::var(name).ok()?.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn read_grok_toml(path: &Path, warnings: &mut Vec<String>) -> toml::Table {
    match fs::read_to_string(path) {
        Ok(source) => toml::from_str(&source).unwrap_or_else(|error| {
            warnings.push(format!("invalid {}: {error}", path.display()));
            toml::Table::new()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(error) => {
            warnings.push(format!("cannot read {}: {error}", path.display()));
            toml::Table::new()
        }
    }
}

fn grok_settings(paths: &Paths) -> GrokSettings {
    let home = grok_home(paths);
    let mut warnings = Vec::new();
    let config_path = home.join("config.toml");
    let config = read_grok_toml(&config_path, &mut warnings);
    let trust = read_grok_toml(&home.join("trusted_folders.toml"), &mut warnings);
    let table = |name: &str| config.get(name).and_then(toml::Value::as_table);

    let disabled = GrokCompatCell::ALL
        .into_iter()
        .filter_map(|cell| {
            let (name, vendor, surface) = cell.config_key();
            let reason = match grok_env_flag(paths, cell.env_var()) {
                Some(true) => return None,
                Some(false) => format!("Grok compatibility cell {name} is off: {}", cell.env_var()),
                None => {
                    let configured = table("compat")
                        .and_then(|compat| compat.get(vendor)?.get(surface)?.as_bool());
                    if configured != Some(false) {
                        return None;
                    }
                    format!(
                        "Grok compatibility cell {name} is off in {}",
                        display_path(&config_path, paths, &paths.home)
                    )
                }
            };
            Some((cell, reason))
        })
        .collect();
    let extra_rule_dirs = table("paths")
        .and_then(|section| section.get("extra_rule_dirs")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .filter_map(|raw| match raw.strip_prefix("~/") {
            Some(relative) => Some(paths.home.join(relative)),
            None => Path::new(raw).is_absolute().then(|| PathBuf::from(raw)),
        })
        .collect();
    let folder_trust = grok_env_flag(paths, "GROK_FOLDER_TRUST").unwrap_or_else(|| {
        table("folder_trust").and_then(|section| section.get("enabled")?.as_bool()) != Some(false)
    });
    let trusted_folders = trust
        .get("folders")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|(_, folder)| folder.get("trusted").and_then(toml::Value::as_bool) == Some(true))
        .map(|(folder, _)| fs::canonicalize(folder).unwrap_or_else(|_| PathBuf::from(folder)))
        .collect();
    GrokSettings {
        home,
        disabled,
        extra_rule_dirs,
        folder_trust,
        trusted_folders,
        warnings,
    }
}

/// One instruction file Grok discovers, before gating.
struct GrokCandidate {
    path: PathBuf,
    /// The spelling Grok matches against `.gitignore`: the candidate name that found the file.
    ignore_path: PathBuf,
    scope: String,
    cell: Option<GrokCompatCell>,
    project: bool,
}

/// Grok's named instruction files in `directory`, as (on-disk path, candidate path). A
/// case-insensitive alias of an earlier candidate is the same entry and appears once.
fn grok_named_files(directory: &Path) -> Vec<(PathBuf, PathBuf)> {
    let names = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    let mut found: Vec<(PathBuf, PathBuf)> = Vec::new();
    for candidate in GROK_INSTRUCTION_CANDIDATES {
        let probe = directory.join(candidate);
        if !regular_file(&probe) {
            continue;
        }
        // On a case-insensitive disk the probe finds an entry spelled another way.
        let Some(name) = names.iter().find(|name| *name == candidate).or_else(|| {
            names
                .iter()
                .find(|name| name.eq_ignore_ascii_case(candidate))
        }) else {
            continue;
        };
        let path = directory.join(name);
        if found.iter().all(|(existing, _)| *existing != path) {
            found.push((path, probe));
        }
    }
    found
}

/// `*.md` files directly inside `directory`, alphabetical; Grok does not scan subdirectories.
fn grok_rule_files(directory: &Path) -> Vec<PathBuf> {
    let mut rules = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
                && regular_file(path)
        })
        .collect::<Vec<_>>();
    rules.sort();
    rules
}

/// Pushes one directory's candidates in Grok's per-directory order: named files, then
/// `.claude/CLAUDE*.md`, then the rule directories.
#[allow(clippy::too_many_arguments)]
fn push_grok_directory(
    candidates: &mut Vec<GrokCandidate>,
    directory: &Path,
    named_scope: &str,
    named_cell: Option<GrokCompatCell>,
    dot_claude_cell: Option<GrokCompatCell>,
    rule_scope: &str,
    rule_directories: &[(&str, Option<GrokCompatCell>)],
    project: bool,
) {
    for (path, ignore_path) in grok_named_files(directory) {
        candidates.push(GrokCandidate {
            path,
            ignore_path,
            scope: named_scope.into(),
            cell: named_cell,
            project,
        });
    }
    for name in GROK_DOT_CLAUDE_CANDIDATES {
        let path = directory.join(name);
        if regular_file(&path) {
            candidates.push(GrokCandidate {
                ignore_path: path.clone(),
                path,
                scope: named_scope.into(),
                cell: dot_claude_cell,
                project,
            });
        }
    }
    for (relative, cell) in rule_directories {
        for path in grok_rule_files(&directory.join(relative)) {
            candidates.push(GrokCandidate {
                ignore_path: path.clone(),
                path,
                scope: rule_scope.into(),
                cell: *cell,
                project,
            });
        }
    }
}

/// Home sources in discovery order: `$GROK_HOME`, `~/.claude`, `~/.cursor`, then
/// `extra_rule_dirs`. They load whatever the folder's trust and `.gitignore` say.
fn grok_home_candidates(settings: &GrokSettings, paths: &Paths) -> Vec<GrokCandidate> {
    use GrokCompatCell::*;
    let mut candidates = Vec::new();
    for (root, named_cell, dot_claude_cell, rules_cell) in [
        (settings.home.clone(), None, Some(ClaudeAgents), None),
        (
            paths.home.join(".claude"),
            Some(ClaudeAgents),
            Some(ClaudeAgents),
            Some(ClaudeRules),
        ),
        (
            paths.home.join(".cursor"),
            Some(CursorAgents),
            Some(CursorAgents),
            Some(CursorRules),
        ),
    ] {
        push_grok_directory(
            &mut candidates,
            &root,
            "user",
            named_cell,
            dot_claude_cell,
            "user rule",
            &[("rules", rules_cell)],
            false,
        );
    }
    for directory in &settings.extra_rule_dirs {
        for path in grok_rule_files(directory) {
            candidates.push(GrokCandidate {
                ignore_path: path.clone(),
                path,
                scope: "user rule".into(),
                cell: None,
                project: false,
            });
        }
    }
    candidates
}

/// Grok's workspace root, spelled as the launch directory's ancestor: the Git worktree root, or
/// the launch directory outside a repository or when Git's root is the home folder or the
/// filesystem root. Returns whether `.gitignore` applies there.
fn grok_workspace_root(directory: &Path, paths: &Paths) -> (PathBuf, bool) {
    let Ok(root) = git_worktree::worktree_root(directory) else {
        return (directory.to_owned(), false);
    };
    if root.parent().is_none() || fs::canonicalize(&paths.home).ok().as_ref() == Some(&root) {
        return (directory.to_owned(), false);
    }
    directory
        .ancestors()
        .find(|ancestor| fs::canonicalize(ancestor).ok().as_ref() == Some(&root))
        .map_or_else(
            || (directory.to_owned(), false),
            |ancestor| (ancestor.to_owned(), true),
        )
}

/// Project sources from the workspace root to the launch directory, in Grok's per-directory
/// order; `.cursorrules` loads from the root only.
fn grok_project_candidates(root: &Path, directory: &Path) -> Vec<GrokCandidate> {
    use GrokCompatCell::*;
    let mut candidates = Vec::new();
    for ancestor in ancestors_from(root, directory) {
        let cursorrules = ancestor.join(".cursorrules");
        if ancestor == root && regular_file(&cursorrules) {
            candidates.push(GrokCandidate {
                ignore_path: cursorrules.clone(),
                path: cursorrules,
                scope: "project rule".into(),
                cell: Some(CursorRules),
                project: true,
            });
        }
        push_grok_directory(
            &mut candidates,
            &ancestor,
            &scope_for(&ancestor, directory),
            None,
            Some(ClaudeAgents),
            "project rule",
            &[
                (".grok/rules", None),
                (".claude/rules", Some(ClaudeRules)),
                (".cursor/rules", Some(CursorRules)),
            ],
            true,
        );
    }
    candidates
}

/// Whether a project folder is trusted: folder trust is off, the folder is the home folder or
/// the filesystem root, or `trusted_folders.toml` trusts it or, for a linked worktree, its main
/// checkout. Trusting a parent folder does not count.
fn grok_folder_trusted(settings: &GrokSettings, root: &Path, in_repo: bool, paths: &Paths) -> bool {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    if !settings.folder_trust
        || canonical.parent().is_none()
        || fs::canonicalize(&paths.home).ok() == Some(canonical.clone())
    {
        return true;
    }
    let main = in_repo
        .then(|| git_worktree::main_worktree(root).ok())
        .flatten();
    settings
        .trusted_folders
        .iter()
        .any(|folder| *folder == canonical || Some(folder) == main.as_ref())
}

/// `.gitignore` files from the workspace root down. Unsupported: `.git/info/exclude` and
/// `core.excludesFile`, which Grok does not honour.
struct GrokGitignore {
    root: PathBuf,
    matchers: HashMap<PathBuf, Gitignore>,
}

impl GrokGitignore {
    /// Whether `path` or a directory above it, below the root, is ignored. The deepest
    /// `.gitignore` with a matching pattern decides each step, as Git does.
    fn ignores(&mut self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return false;
        };
        let components = relative.components().collect::<Vec<_>>();
        let mut directories = vec![self.root.clone()];
        let mut current = self.root.clone();
        for (index, component) in components.iter().enumerate() {
            current.push(component);
            let is_dir = index + 1 < components.len();
            let ignored = directories.iter().rev().find_map(|directory| {
                let matched = self.matcher(directory).matched(&current, is_dir);
                (!matched.is_none()).then(|| matched.is_ignore())
            });
            if ignored == Some(true) {
                return true;
            }
            directories.push(current.clone());
        }
        false
    }

    fn matcher(&mut self, directory: &Path) -> &Gitignore {
        self.matchers
            .entry(directory.to_owned())
            .or_insert_with(|| {
                let mut builder = GitignoreBuilder::new(directory);
                // A missing or unreadable .gitignore adds no patterns.
                let _ = builder.add(directory.join(".gitignore"));
                builder.build().unwrap_or_else(|_| Gitignore::empty())
            })
    }
}

/// Grok's instruction sources for a session launched in `directory`, listed in prompt order:
/// every project file is sent first as an always-applied workspace rule, then every home source
/// as a user rule the model follows if appropriate. Grok's own discovery lists home sources
/// first, but that order does not reach the prompt.
pub(super) fn resolve_grok(directory: &Path, paths: &Paths) -> Audit {
    let settings = grok_settings(paths);
    let (root, in_repo) = grok_workspace_root(directory, paths);
    let trusted = grok_folder_trusted(&settings, &root, in_repo, paths);
    let canonical_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut gitignore = in_repo.then(|| GrokGitignore {
        root: root.clone(),
        matchers: HashMap::new(),
    });
    // The launch directory's own spelling, ".", would not say which folder to trust.
    let root_display = root.strip_prefix(&paths.home).map_or_else(
        |_| root.display().to_string(),
        |relative| format!("~/{}", relative.display()),
    );
    let trust_file = display_path(
        &settings.home.join("trusted_folders.toml"),
        paths,
        directory,
    );

    // A project file wins over a home source that is the same file, such as a home rule that
    // links into the repository or a home root seen again from a launch in the home folder.
    let mut candidates = grok_project_candidates(&root, directory);
    candidates.extend(grok_home_candidates(&settings, paths));
    let mut pushed = HashSet::new();
    let mut loaded: Vec<PathBuf> = Vec::new();
    let (mut project, mut home) = (Vec::new(), Vec::new());
    for candidate in candidates {
        if !pushed.insert(candidate.path.clone()) {
            continue;
        }
        let excluded = if candidate.project
            && !fs::canonicalize(&candidate.path)
                .is_ok_and(|path| path.starts_with(&canonical_root))
        {
            Some(format!(
                "Grok skips a project symlink whose target is outside {root_display}"
            ))
        } else if candidate.project
            && let Some(gitignore) = gitignore.as_mut()
            && gitignore.ignores(&candidate.ignore_path)
        {
            Some("ignored by .gitignore; Grok skips ignored files".into())
        } else if let Some((_, reason)) = settings
            .disabled
            .iter()
            .find(|(cell, _)| Some(*cell) == candidate.cell)
        {
            Some(reason.clone())
        } else if candidate.project && !trusted {
            Some(format!(
                "Grok skips project files until {root_display} is trusted in {trust_file}"
            ))
        } else {
            None
        };
        let state = match excluded {
            Some(reason) => SourceState::Excluded(reason),
            None => match loaded
                .iter()
                .find(|other| priority_same_file(&candidate.path, other))
            {
                Some(original) => SourceState::Excluded(format!(
                    "same file as {}; Grok loads it once",
                    display_path(original, paths, directory)
                )),
                None => {
                    loaded.push(candidate.path.clone());
                    SourceState::Startup
                }
            },
        };
        push_source(
            if candidate.project {
                &mut project
            } else {
                &mut home
            },
            &candidate.path,
            &candidate.scope,
            SourceGroup::Startup,
            state,
            paths,
            directory,
        );
    }
    let mut sources = project;
    sources.append(&mut home);

    let startup = sources
        .iter()
        .filter(|source| source.state == SourceState::Startup)
        .count();
    Audit {
        runtime: ContextRuntime::Grok,
        directory: directory.to_owned(),
        sources,
        warnings: settings.warnings,
        summary: format!(
            "{startup} load at startup · project files come first as always-applied workspace rules, then home files as user rules followed if appropriate"
        ),
    }
}

/// Paragraphs long enough that sharing one means two files repeat an instruction.
fn grok_paragraphs(content: &str) -> HashSet<String> {
    const MIN_PARAGRAPH_BYTES: usize = 40;
    content
        .replace("\r\n", "\n")
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| paragraph.len() >= MIN_PARAGRAPH_BYTES)
        .map(str::to_owned)
        .collect()
}

/// Warnings for instructions that reach Grok twice: each pair of loaded files with identical
/// text, Personal Sections from the Global catalog in both, or shared paragraphs. Two paths to
/// the same file load once and are not duplicates.
pub(super) fn grok_duplicate_warnings(audit: &Audit, global: Option<&GlobalConfig>) -> Vec<String> {
    let loaded = audit
        .sources
        .iter()
        .filter(|source| source.state == SourceState::Startup)
        .collect::<Vec<_>>();
    let sections = global.map_or_else(Vec::new, |global| {
        global
            .manifest
            .sections
            .iter()
            .filter_map(|section| {
                let content = global.section_content(&section.id)?.trim();
                (!content.is_empty()).then_some((section.id.as_str(), content))
            })
            .collect()
    });
    let contained = |source: &ContextSource| {
        sections
            .iter()
            .filter(|(_, content)| source.content.contains(content))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>()
    };
    let facts = loaded
        .iter()
        .map(|source| (contained(source), grok_paragraphs(&source.content)))
        .collect::<Vec<_>>();
    let mut warnings = Vec::new();
    for (index, first) in loaded.iter().enumerate() {
        for (offset, second) in loaded[index + 1..].iter().enumerate() {
            let (first_sections, first_paragraphs) = &facts[index];
            let (second_sections, second_paragraphs) = &facts[index + 1 + offset];
            let shared_sections = first_sections
                .iter()
                .filter(|id| second_sections.contains(id))
                .copied()
                .collect::<Vec<_>>();
            let detail = if !first.content.trim().is_empty()
                && first.content.trim() == second.content.trim()
            {
                "identical text".to_owned()
            } else if !shared_sections.is_empty() {
                format!("both contain Sections {}", shared_sections.join(", "))
            } else {
                match first_paragraphs.intersection(second_paragraphs).count() {
                    0 => continue,
                    1 => "1 shared paragraph".to_owned(),
                    shared => format!("{shared} shared paragraphs"),
                }
            };
            warnings.push(format!(
                "Grok loads duplicate instructions from {} and {}: {detail}",
                first.display, second.display
            ));
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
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

    #[test]
    fn grok_lists_sources_in_prompt_order_and_explains_skipped_files() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let home = fs::canonicalize(temp.path()).unwrap();
        let paths = Paths::for_home(&home);
        let repo = home.join("work/repo");
        let cwd = repo.join("sub");
        fs::create_dir_all(&cwd).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        for relative in [
            ".grok/AGENTS.md",
            ".grok/rules/b.md",
            ".grok/rules/a.md",
            ".grok/rules/c.mdc",
            ".grok/rules/nested/n.md",
            ".claude/CLAUDE.md",
            ".claude/rules/r.md",
            ".cursor/AGENTS.md",
            "extra/e.md",
            "outside.md",
            "work/repo/.cursorrules",
            "work/repo/AGENTS.md",
            "work/repo/CLAUDE.md",
            "work/repo/AGENTS.override.md",
            "work/repo/.claude/CLAUDE.md",
            "work/repo/.grok/rules/g.md",
            "work/repo/.grok/rules/h.md",
            "work/repo/.claude/rules/c.md",
            "work/repo/.cursor/rules/x.md",
            "work/repo/sub/AGENTS.md",
            "work/repo/sub/.cursorrules",
        ] {
            write(&home.join(relative), &format!("{relative}\n"));
        }
        write(
            &home.join(".grok/config.toml"),
            "[paths]\nextra_rule_dirs = [\"~/extra\", \"relative\"]\n\n[compat.cursor]\nagents = false\n",
        );
        write(
            &repo.join(".gitignore"),
            ".grok/rules/*\n!.grok/rules/g.md\n",
        );
        // Grok does not honour .git/info/exclude.
        write(&repo.join(".git/info/exclude"), "CLAUDE.md\n");
        symlink(home.join("outside.md"), repo.join("AGENT.md")).unwrap();
        symlink("../../AGENTS.md", repo.join(".cursor/rules/same.md")).unwrap();

        let untrusted = resolve_grok(&cwd, &paths);
        assert!(excluded_because(
            &untrusted,
            &repo.join("AGENTS.md"),
            "trusted_folders.toml"
        ));
        assert_eq!(
            state(&untrusted, &home.join(".grok/AGENTS.md")),
            Some(SourceState::Startup)
        );

        write(
            &home.join(".grok/trusted_folders.toml"),
            &format!(
                "[folders.{:?}]\ntrusted = true\n",
                repo.display().to_string()
            ),
        );
        let audit = resolve_grok(&cwd, &paths);
        // On a case-insensitive disk the `Agents.md` candidate finds AGENTS.md before CLAUDE.md.
        let named = if repo.join("agents.md").exists() {
            ["AGENTS.md", "CLAUDE.md"]
        } else {
            ["CLAUDE.md", "AGENTS.md"]
        };
        let expected = [
            repo.join(".cursorrules"),
            repo.join(named[0]),
            repo.join(named[1]),
            repo.join(".claude/CLAUDE.md"),
            repo.join(".grok/rules/g.md"),
            repo.join(".claude/rules/c.md"),
            repo.join(".cursor/rules/x.md"),
            cwd.join("AGENTS.md"),
            home.join(".grok/AGENTS.md"),
            home.join(".grok/rules/a.md"),
            home.join(".grok/rules/b.md"),
            home.join(".claude/CLAUDE.md"),
            home.join(".claude/rules/r.md"),
            home.join("extra/e.md"),
        ];
        let loaded = audit
            .sources
            .iter()
            .filter(|source| source.state == SourceState::Startup)
            .map(|source| source.path.clone())
            .collect::<Vec<_>>();
        assert_eq!(loaded, expected);
        assert!(excluded_because(&audit, &repo.join("AGENT.md"), "outside"));
        assert!(excluded_because(
            &audit,
            &repo.join(".grok/rules/h.md"),
            ".gitignore"
        ));
        assert!(excluded_because(
            &audit,
            &repo.join(".cursor/rules/same.md"),
            "same file"
        ));
        assert!(excluded_because(
            &audit,
            &home.join(".cursor/AGENTS.md"),
            "[compat.cursor] agents"
        ));
        for absent in [
            repo.join("AGENTS.override.md"),
            cwd.join(".cursorrules"),
            home.join(".grok/rules/c.mdc"),
            home.join(".grok/rules/nested/n.md"),
        ] {
            assert_eq!(state(&audit, &absent), None, "{absent:?}");
        }
    }

    #[test]
    fn grok_warns_when_the_same_instructions_load_twice() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let paths = Paths::for_home(home);
        let cwd = home.join("plain");
        fs::create_dir_all(&cwd).unwrap();
        let section = "### Common\n\nEvery agent keeps this shared rule in each profile.\n";
        let paragraph = "A paragraph two unmanaged files repeat word for word.";
        write(
            &paths.config,
            "[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n",
        );
        write(
            &paths.config.parent().unwrap().join("sections/common.md"),
            section,
        );
        let global = GlobalConfig::load(&paths).unwrap();
        write(
            &home.join(".claude/CLAUDE.md"),
            &format!("# Global Claude\n\n{section}\nClaude only.\n"),
        );
        write(
            &home.join(".grok/rules/team.md"),
            &format!("# Team\n\n{section}"),
        );
        write(&home.join(".grok/rules/twin.md"), "Twin text.\n");
        write(&home.join(".cursor/rules/twin.md"), "Twin text.\n");
        write(
            &home.join(".grok/AGENTS.md"),
            &format!("{paragraph}\n\nOne.\n"),
        );
        write(
            &home.join(".cursor/AGENTS.md"),
            &format!("Two.\n\n{paragraph}\n"),
        );
        // Two paths to one file load once, so they are not a duplicate.
        symlink(
            home.join(".grok/rules/twin.md"),
            home.join(".grok/rules/zz-link.md"),
        )
        .unwrap();

        let audit = Audit::resolve(ContextRuntime::Grok, &cwd, &paths, Some(&global));
        let pairs = [
            ("~/.grok/rules/team.md", "~/.claude/CLAUDE.md"),
            ("~/.grok/rules/twin.md", "~/.cursor/rules/twin.md"),
            ("~/.grok/AGENTS.md", "~/.cursor/AGENTS.md"),
        ];
        assert_eq!(audit.warnings.len(), pairs.len(), "{:?}", audit.warnings);
        for (first, second) in pairs {
            assert!(
                audit
                    .warnings
                    .iter()
                    .any(|warning| warning.contains(first) && warning.contains(second)),
                "{first} {second}: {:?}",
                audit.warnings
            );
        }
        assert!(audit.warnings.iter().any(|warning| {
            warning.contains("~/.claude/CLAUDE.md") && warning.contains("common")
        }));
    }
}
