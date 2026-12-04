//! Grok Build's instruction loader, modeled on Grok Build 2.0.9: its bundled guides
//! (`12-project-rules.md`, `05-configuration.md`) and observed `grok inspect --json` rows and
//! captured prompts. Grok loads every file it finds; nothing is selected per directory, imports
//! are not expanded, files are never truncated, and rule frontmatter is ignored, so every rule is
//! always applied. Unsupported: `AGENTS.override.md`, which Grok does not read.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::sync::Arc;

use super::{
    Audit, ContextRuntime, ContextSource, SourceGroup, SourceState, ancestors_from, display_path,
    push_source, regular_file, runtime_config_dir, scope_for,
};
use crate::config::{GlobalConfig, Paths};
use crate::git_worktree;
use crate::project::Workspace;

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

/// A Grok harness-compatibility cell that gates another runtime's instruction or hook files.
/// Each defaults to on; its environment variable beats `$GROK_HOME/config.toml`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GrokCompatCell {
    ClaudeAgents,
    ClaudeRules,
    ClaudeHooks,
    CursorAgents,
    CursorRules,
    CursorHooks,
}

impl GrokCompatCell {
    const ALL: [Self; 6] = [
        Self::ClaudeAgents,
        Self::ClaudeRules,
        Self::ClaudeHooks,
        Self::CursorAgents,
        Self::CursorRules,
        Self::CursorHooks,
    ];

    /// The cell's name in reasons, then its `[compat.<vendor>] <surface>` keys in `config.toml`.
    const fn config_key(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::ClaudeAgents => ("[compat.claude] agents", "claude", "agents"),
            Self::ClaudeRules => ("[compat.claude] rules", "claude", "rules"),
            Self::ClaudeHooks => ("[compat.claude] hooks", "claude", "hooks"),
            Self::CursorAgents => ("[compat.cursor] agents", "cursor", "agents"),
            Self::CursorRules => ("[compat.cursor] rules", "cursor", "rules"),
            Self::CursorHooks => ("[compat.cursor] hooks", "cursor", "hooks"),
        }
    }

    const fn env_var(self) -> &'static str {
        match self {
            Self::ClaudeAgents => "GROK_CLAUDE_AGENTS_ENABLED",
            Self::ClaudeRules => "GROK_CLAUDE_RULES_ENABLED",
            Self::ClaudeHooks => "GROK_CLAUDE_HOOKS_ENABLED",
            Self::CursorAgents => "GROK_CURSOR_AGENTS_ENABLED",
            Self::CursorRules => "GROK_CURSOR_RULES_ENABLED",
            Self::CursorHooks => "GROK_CURSOR_HOOKS_ENABLED",
        }
    }
}

/// What Grok reads from `$GROK_HOME` to decide which instruction and hook files load.
pub(super) struct GrokSettings {
    pub(super) home: PathBuf,
    /// Each turned-off compat cell with the reason Context reports for the files it removes.
    pub(super) disabled: Vec<(GrokCompatCell, String)>,
    extra_rule_dirs: Vec<PathBuf>,
    folder_trust: bool,
    /// Canonical folders `trusted_folders.toml` marks trusted.
    trusted_folders: Vec<PathBuf>,
    /// `[features] cursor_hook_entries` (default off): whether Grok runs Cursor's own
    /// `preToolUse` entries, the ones written without a `hooks` list.
    pub(super) cursor_hook_entries: bool,
    /// `[plugins] enabled` and `[plugins] disabled`: plugin names or IDs Grok turns on or skips.
    pub(super) enabled_plugins: Vec<String>,
    pub(super) disabled_plugins: Vec<String>,
    /// `[plugins] paths`: extra plugin folders, each one plugin, on unless disabled.
    pub(super) plugin_paths: Vec<PathBuf>,
    pub(super) warnings: Vec<String>,
}

impl GrokSettings {
    /// The reason a turned-off compat cell gives, if `cell` is off.
    pub(super) fn disabled_reason(&self, cell: GrokCompatCell) -> Option<&str> {
        self.disabled
            .iter()
            .find(|(disabled, _)| *disabled == cell)
            .map(|(_, reason)| reason.as_str())
    }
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

/// A Grok TOML file; a missing file is empty, and `None` means it exists but cannot be used.
fn read_grok_toml(path: &Path, warnings: &mut Vec<String>) -> Option<toml::Table> {
    match fs::read_to_string(path) {
        Ok(source) => toml::from_str(&source)
            .map_err(|error| warnings.push(format!("invalid {}: {error}", path.display())))
            .ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(toml::Table::new()),
        Err(error) => {
            warnings.push(format!("cannot read {}: {error}", path.display()));
            None
        }
    }
}

/// A path under the home folder as `~/…`, whatever the launch directory; Context reasons name
/// Grok's own files this way so they never read as project files.
pub(super) fn grok_home_display(path: &Path, paths: &Paths) -> String {
    path.strip_prefix(&paths.home).map_or_else(
        |_| path.display().to_string(),
        |relative| format!("~/{}", relative.display()),
    )
}

pub(super) fn grok_settings(paths: &Paths) -> GrokSettings {
    let home = grok_home(paths);
    let mut warnings = Vec::new();
    let config_path = home.join("config.toml");
    let config = read_grok_toml(&config_path, &mut warnings);
    let trust =
        read_grok_toml(&home.join("trusted_folders.toml"), &mut warnings).unwrap_or_default();
    let config_display = grok_home_display(&config_path, paths);
    let table = |name: &str| {
        config
            .as_ref()
            .and_then(|config| config.get(name)?.as_table())
    };

    let disabled = GrokCompatCell::ALL
        .into_iter()
        .filter_map(|cell| {
            let (name, vendor, surface) = cell.config_key();
            let reason = match grok_env_flag(paths, cell.env_var()) {
                Some(true) => return None,
                Some(false) => format!("Grok compatibility cell {name} is off: {}", cell.env_var()),
                // Grok turns every cell off when its config cannot be read.
                None if config.is_none() => format!(
                    "Grok compatibility cell {name} is off because {config_display} is invalid"
                ),
                None => {
                    let configured = table("compat")
                        .and_then(|compat| compat.get(vendor)?.get(surface)?.as_bool());
                    if configured != Some(false) {
                        return None;
                    }
                    format!("Grok compatibility cell {name} is off in {config_display}")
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
    let cursor_hook_entries =
        grok_env_flag(paths, "GROK_CURSOR_HOOK_ENTRIES").unwrap_or_else(|| {
            table("features").and_then(|section| section.get("cursor_hook_entries")?.as_bool())
                == Some(true)
        });
    let plugin_names = |key: &str| {
        table("plugins")
            .and_then(|section| section.get(key)?.as_array())
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let enabled_plugins = plugin_names("enabled");
    let disabled_plugins = plugin_names("disabled");
    let plugin_paths = plugin_names("paths")
        .into_iter()
        .filter_map(|raw| {
            let expanded = raw
                .strip_prefix("~/")
                .or_else(|| raw.strip_prefix("$HOME/"))
                .map_or_else(|| PathBuf::from(&raw), |relative| paths.home.join(relative));
            expanded.is_absolute().then_some(expanded)
        })
        .collect();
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
        cursor_hook_entries,
        enabled_plugins,
        disabled_plugins,
        plugin_paths,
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

/// Grok's named instruction files in `directory`, as (on-disk path, candidate path), once per
/// candidate spelling that finds a file. On a case-insensitive disk several spellings find the
/// same entry; Grok gates each spelling on its own, and the first that loads places the file.
fn grok_named_files(directory: &Path) -> Vec<(PathBuf, PathBuf)> {
    let names = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    let mut found = Vec::new();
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
        found.push((directory.join(name), probe));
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
pub(super) fn grok_workspace_root(directory: &Path, paths: &Paths) -> (PathBuf, bool) {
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
pub(super) fn grok_folder_trusted(
    settings: &GrokSettings,
    root: &Path,
    in_repo: bool,
    paths: &Paths,
) -> bool {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    if !settings.folder_trust
        || canonical.parent().is_none()
        || fs::canonicalize(&paths.home).ok() == Some(canonical.clone())
    {
        return true;
    }
    if settings.trusted_folders.contains(&canonical) {
        return true;
    }
    // Only a linked worktree needs its main checkout's entry; finding that checkout runs Git.
    let main = in_repo
        .then(|| git_worktree::main_worktree(root).ok())
        .flatten();
    main.is_some_and(|main| settings.trusted_folders.contains(&main))
}

/// The workspace root's `.gitignore`. Unsupported: `.gitignore` files in subdirectories,
/// `.git/info/exclude` and `core.excludesFile`, which Grok does not honour.
fn grok_gitignore(root: &Path) -> Gitignore {
    let mut builder = GitignoreBuilder::new(root);
    // A missing or unreadable .gitignore adds no patterns.
    let _ = builder.add(root.join(".gitignore"));
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// One file's identity, so two paths to it load once.
#[cfg(unix)]
pub(super) fn grok_file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
pub(super) fn grok_file_identity(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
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
    let gitignore = in_repo.then(|| grok_gitignore(&root));
    // The launch directory's own spelling, ".", would not say which folder to trust.
    let root_display = grok_home_display(&root, paths);
    let trust_file = grok_home_display(&settings.home.join("trusted_folders.toml"), paths);

    // Project candidates come first, so a project file that loads wins over a home source that
    // is the same file; one that does not load leaves the home route to load it.
    let mut candidates = grok_project_candidates(&root, directory);
    candidates.extend(grok_home_candidates(&settings, paths));
    let mut rows: Vec<Option<(GrokCandidate, SourceState)>> = Vec::new();
    let mut row_by_path: HashMap<PathBuf, usize> = HashMap::new();
    let mut loaded_by_identity: HashMap<_, PathBuf> = HashMap::new();
    for candidate in candidates {
        let previous = row_by_path.get(&candidate.path).copied();
        if previous.is_some_and(|index| {
            rows[index]
                .as_ref()
                .is_some_and(|(_, state)| *state == SourceState::Startup)
        }) {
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
            && gitignore.as_ref().is_some_and(|gitignore| {
                gitignore
                    .matched_path_or_any_parents(&candidate.ignore_path, false)
                    .is_ignore()
            })
        {
            Some("ignored by the repository's root .gitignore; Grok skips ignored files".into())
        } else if let Some(reason) = candidate
            .cell
            .and_then(|cell| settings.disabled_reason(cell))
        {
            Some(reason.to_owned())
        } else if candidate.project && !trusted {
            Some(format!(
                "Grok skips project files until {root_display} is trusted in {trust_file}"
            ))
        } else {
            None
        };
        let identity = grok_file_identity(&candidate.path);
        let state = match (
            excluded,
            identity.as_ref().and_then(|id| loaded_by_identity.get(id)),
        ) {
            (Some(reason), _) => SourceState::Excluded(reason),
            (None, Some(original)) => SourceState::Excluded(format!(
                "same file as {}; Grok loads it once",
                display_path(original, paths, directory)
            )),
            (None, None) => SourceState::Startup,
        };
        if let Some(index) = previous {
            // The path already has an excluded row; only a route that loads replaces it.
            if state != SourceState::Startup {
                continue;
            }
            rows[index] = None;
        }
        if state == SourceState::Startup
            && let Some(identity) = identity
        {
            loaded_by_identity.insert(identity, candidate.path.clone());
        }
        row_by_path.insert(candidate.path.clone(), rows.len());
        rows.push(Some((candidate, state)));
    }
    let (mut sources, mut home) = (Vec::new(), Vec::new());
    for (candidate, state) in rows.into_iter().flatten() {
        push_source(
            if candidate.project {
                &mut sources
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
    sources.append(&mut home);

    let startup = sources
        .iter()
        .filter(|source| source.state == SourceState::Startup)
        .count();
    Audit {
        runtime: ContextRuntime::Grok,
        directory: directory.to_owned(),
        sources,
        hooks: None,
        warnings: settings.warnings,
        summary: format!(
            "{startup} load at startup · project files come first as always-applied workspace rules, then home files as user rules followed if appropriate"
        ),
    }
}

/// The text Grok sends for a source: rules lose their frontmatter, other files are sent whole.
fn grok_prompt_text(source: &ContextSource) -> &str {
    let content = &*source.content;
    if !source.scope.ends_with("rule") {
        return content;
    }
    let Some(header) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return content;
    };
    let mut end = 0;
    for line in header.split_inclusive('\n') {
        end += line.len();
        if line.trim_end() == "---" {
            return &header[end..];
        }
    }
    content
}

/// Paragraphs long enough that sharing one means two files repeat an instruction.
fn grok_paragraphs(text: &str) -> HashSet<String> {
    const MIN_PARAGRAPH_BYTES: usize = 40;
    text.replace("\r\n", "\n")
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| paragraph.len() >= MIN_PARAGRAPH_BYTES)
        .map(str::to_owned)
        .collect()
}

/// Section bodies mdmanager composes: Personal Sections from the Global catalog and the
/// launch directory's Project Sections.
fn grok_known_sections(directory: &Path, global: Option<&GlobalConfig>) -> Vec<(String, Arc<str>)> {
    let mut sections = global.map_or_else(Vec::new, |global| {
        global
            .manifest
            .sections
            .iter()
            .filter_map(|section| {
                Some((
                    section.id.clone(),
                    global.section_content(&section.id)?.into(),
                ))
            })
            .collect::<Vec<_>>()
    });
    if let Ok(Some(project)) = Workspace::discover(directory) {
        sections.extend(project.manifest.sections.iter().filter_map(|section| {
            Some((
                section.id.clone(),
                project.section_content(&section.id)?.clone(),
            ))
        }));
    }
    sections.retain(|(_, content)| !content.trim().is_empty());
    sections
}

/// The Grok duplicate warning for a Global Grok rule target: Grok loads both a catalog Grok rule
/// target and the Claude Global file `~/.claude/CLAUDE.md`, which `[compat.claude] agents` lets
/// in, so it gets both Global compositions. Read from `audit`'s startup files, not from the
/// Profile, so the fix is named only while the Grok rule really loads. mdmanager never edits
/// Grok's config.
fn grok_claude_global_warning(
    audit: &Audit,
    paths: &Paths,
    global: &GlobalConfig,
) -> Option<String> {
    let loads = |path: &Path| {
        audit
            .sources
            .iter()
            .any(|source| source.state == SourceState::Startup && source.path == path)
    };
    if !loads(&paths.home.join(".claude/CLAUDE.md")) {
        return None;
    }
    let (target, path) = global
        .target_names()
        .filter_map(|id| Some((id, global.target_path(id).ok()?)))
        .find(|(_, path)| crate::config::is_grok_rule(path, paths) && loads(path))?;
    Some(format!(
        "Grok loads ~/.claude/CLAUDE.md beside Global target {target} ({}); set [compat.claude] agents = false in {} or GROK_CLAUDE_AGENTS_ENABLED=0 so Grok reads only its own Global instructions",
        grok_home_display(&path, paths),
        grok_home_display(&grok_home(paths).join("config.toml"), paths),
    ))
}

/// The Global Grok rule warning `mdmanager status` prints: the same check as Context, on what
/// Grok loads when launched in `directory`.
pub(crate) fn grok_claude_global_status_warning(
    directory: &Path,
    paths: &Paths,
    global: &GlobalConfig,
) -> Option<String> {
    grok_claude_global_warning(&resolve_grok(directory, paths), paths, global)
}

/// Warnings for instructions that reach Grok twice, one per group of loaded files: files with
/// identical prompt text, files that contain the same Personal or Project Sections, or files
/// that share paragraphs, then the Global Grok target's `[compat.claude] agents` fix. Rule
/// frontmatter, which Grok drops, is not compared. Two paths to one file load once and are not
/// duplicates.
pub(super) fn grok_duplicate_warnings(
    audit: &Audit,
    paths: &Paths,
    global: Option<&GlobalConfig>,
) -> Vec<String> {
    let mut warnings = grok_loaded_duplicate_warnings(audit, global);
    warnings.extend(global.and_then(|global| grok_claude_global_warning(audit, paths, global)));
    warnings
}

fn grok_loaded_duplicate_warnings(audit: &Audit, global: Option<&GlobalConfig>) -> Vec<String> {
    let loaded = audit
        .sources
        .iter()
        .filter(|source| source.state == SourceState::Startup)
        .collect::<Vec<_>>();
    if loaded.len() < 2 {
        return Vec::new();
    }
    let texts = loaded
        .iter()
        .map(|source| grok_prompt_text(source).trim())
        .collect::<Vec<_>>();
    let names = |files: &[usize]| {
        let names = files
            .iter()
            .map(|index| loaded[*index].display.as_str())
            .collect::<Vec<_>>();
        match names.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => names.concat(),
        }
    };

    let mut identical: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, text) in texts
        .iter()
        .enumerate()
        .filter(|(_, text)| !text.is_empty())
    {
        identical.entry(text).or_default().push(index);
    }
    let mut groups = identical
        .into_values()
        .filter(|files| files.len() > 1)
        .collect::<Vec<_>>();
    groups.sort();
    // Files with identical text also share every Section and paragraph; report them once.
    let same_text = |files: &[usize]| {
        groups
            .iter()
            .any(|group| files.iter().all(|file| group.contains(file)))
    };
    let mut warnings = groups
        .iter()
        .map(|files| {
            format!(
                "Grok loads duplicate instructions from {}: identical text",
                names(files)
            )
        })
        .collect::<Vec<_>>();

    let mut sections_by_files: BTreeMap<Vec<usize>, Vec<String>> = BTreeMap::new();
    for (id, content) in grok_known_sections(&audit.directory, global) {
        let files = (0..loaded.len())
            .filter(|index| texts[*index].contains(content.trim()))
            .collect::<Vec<_>>();
        if files.len() > 1 && !same_text(&files) {
            let ids = sections_by_files.entry(files).or_default();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let mut paragraph_files: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, text) in texts.iter().enumerate() {
        for paragraph in grok_paragraphs(text) {
            paragraph_files.entry(paragraph).or_default().push(index);
        }
    }
    let mut paragraphs_by_files: BTreeMap<Vec<usize>, usize> = BTreeMap::new();
    for files in paragraph_files.into_values() {
        if files.len() > 1 && !same_text(&files) && !sections_by_files.contains_key(&files) {
            *paragraphs_by_files.entry(files).or_default() += 1;
        }
    }
    warnings.extend(sections_by_files.iter().map(|(files, ids)| {
        format!(
            "Grok loads duplicate instructions from {}: each contains Sections {}",
            names(files),
            ids.join(", ")
        )
    }));
    warnings.extend(paragraphs_by_files.iter().map(|(files, count)| {
        let paragraphs = if *count == 1 {
            "paragraph"
        } else {
            "paragraphs"
        };
        format!(
            "Grok loads duplicate instructions from {}: {count} shared {paragraphs}",
            names(files)
        )
    }));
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
            "work/repo/.cursor/rules/ignored.md",
            "work/repo/sub/AGENTS.md",
            "work/repo/sub/.cursorrules",
        ] {
            write(&home.join(relative), &format!("{relative}\n"));
        }
        write(
            &home.join(".grok/config.toml"),
            "[paths]\nextra_rule_dirs = [\"~/extra\", \"relative\", \"~/work/repo/.grok/rules\"]\n\n[compat.cursor]\nagents = false\n",
        );
        // Only the root .gitignore counts; the extra rule directory still loads ignored rules.
        write(
            &repo.join(".gitignore"),
            ".grok/rules/*\n!.grok/rules/g.md\n.cursor/rules/ignored.md\n",
        );
        write(&cwd.join(".gitignore"), "AGENTS.md\nAgents.md\n");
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
        // A project file the folder's trust keeps out still loads through a home route.
        for path in [home.join(".grok/AGENTS.md"), repo.join(".grok/rules/g.md")] {
            assert_eq!(state(&untrusted, &path), Some(SourceState::Startup));
        }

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
            repo.join(".grok/rules/h.md"),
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
            &repo.join(".cursor/rules/ignored.md"),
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

        // A linked worktree is trusted through its main checkout's entry.
        let linked = home.join("work/linked");
        git_worktree::git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        )
        .unwrap();
        git_worktree::git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        )
        .unwrap();
        write(&linked.join("AGENTS.md"), "linked\n");
        assert_eq!(
            state(&resolve_grok(&linked, &paths), &linked.join("AGENTS.md")),
            Some(SourceState::Startup)
        );

        // Grok turns every compatibility cell off while its config cannot be parsed.
        write(&home.join(".grok/config.toml"), "[compat.claude\n");
        let invalid = resolve_grok(&cwd, &paths);
        assert!(excluded_because(
            &invalid,
            &home.join(".claude/CLAUDE.md"),
            "~/.grok/config.toml is invalid"
        ));
    }

    #[test]
    fn grok_warns_when_the_same_instructions_load_twice() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let home = fs::canonicalize(temp.path()).unwrap();
        let paths = Paths::for_home(&home);
        let repo = home.join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        write(
            &home.join(".grok/trusted_folders.toml"),
            &format!(
                "[folders.{:?}]\ntrusted = true\n",
                repo.display().to_string()
            ),
        );
        let section = "### Common\n\nEvery agent keeps this shared rule in each profile.\n";
        write(
            &paths.config,
            "[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n",
        );
        write(
            &paths.config.parent().unwrap().join("sections/common.md"),
            section,
        );
        let global = GlobalConfig::load(&paths).unwrap();
        // A short Project Section that both root files render.
        write(
            &repo.join(".mdmanager/project.toml"),
            "format = 1\n\n[[sections]]\nid = \"tabs\"\nname = \"Tabs\"\npath = \"sections/tabs.md\"\n\n[targets.agents]\nsections = [\"tabs\"]\n",
        );
        write(&repo.join(".mdmanager/sections/tabs.md"), "Use tabs.\n");
        write(
            &repo.join("AGENTS.md"),
            "# Agents\n\nUse tabs.\n\nAgents only.\n",
        );
        write(
            &repo.join("CLAUDE.md"),
            "# Claude\n\nUse tabs.\n\nClaude only.\n",
        );
        write(
            &home.join(".claude/CLAUDE.md"),
            &format!("# Global Claude\n\n{section}\nClaude only.\n"),
        );
        write(
            &home.join(".grok/rules/team.md"),
            &format!("# Team\n\n{section}"),
        );
        for twin in [
            ".grok/rules/twin.md",
            ".claude/rules/twin.md",
            ".cursor/rules/twin.md",
        ] {
            write(&home.join(twin), "Twin text.\n");
        }
        // Grok drops rule frontmatter: different headers over one body are duplicates, and one
        // long header over different bodies is not.
        write(
            &home.join(".claude/rules/a.md"),
            "---\npaths: [src/**]\n---\nUse semicolons.\n",
        );
        write(
            &home.join(".grok/rules/b.md"),
            "---\ndescription: style\n---\nUse semicolons.\n",
        );
        let header = "---\ndescription: a header long enough to count as a paragraph\n---\n";
        write(&home.join(".grok/rules/h1.md"), &format!("{header}One.\n"));
        write(&home.join(".grok/rules/h2.md"), &format!("{header}Two.\n"));
        let paragraph = "A paragraph two unmanaged files repeat word for word.";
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
            home.join(".grok/rules/team.md"),
            home.join(".grok/rules/zz-link.md"),
        )
        .unwrap();

        let audit = Audit::resolve(ContextRuntime::Grok, &repo, &paths, Some(&global));
        let groups: [&[&str]; 5] = [
            &[
                "~/.grok/rules/twin.md",
                "~/.claude/rules/twin.md",
                "~/.cursor/rules/twin.md",
            ],
            &["~/.grok/rules/b.md", "~/.claude/rules/a.md"],
            &["~/.grok/rules/team.md", "~/.claude/CLAUDE.md", "common"],
            &["./AGENTS.md", "./CLAUDE.md", "tabs"],
            &["~/.grok/AGENTS.md", "~/.cursor/AGENTS.md"],
        ];
        assert_eq!(audit.warnings.len(), groups.len(), "{:#?}", audit.warnings);
        for group in groups {
            assert!(
                audit
                    .warnings
                    .iter()
                    .any(|warning| group.iter().all(|needle| warning.contains(needle))),
                "{group:?}: {:#?}",
                audit.warnings
            );
        }
    }
}
