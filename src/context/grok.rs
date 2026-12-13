//! Grok Build's instruction loader, modeled on the Grok Build TUI 2.0.15: its bundled guides
//! (`12-project-rules.md`, `05-configuration.md`) and observed `grok inspect --json` rows and
//! captured prompts. Grok loads every file it finds; nothing is selected per directory, imports
//! are not expanded and files are never truncated. A `*.md` rule loads whole whatever its
//! frontmatter says; a Cursor `*.mdc` rule in a `.cursor/rules` folder loads by its frontmatter
//! ([grok_cursor_rules](super::grok_cursor_rules)). Unsupported: `AGENTS.override.md`, which Grok
//! does not read. The Grok Build desktop app (Cursor.app) loads rules its own way and is its own
//! runtime ([grok_desktop](super::grok_desktop)).

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::duplicate_instructions::{FileIdentity, LoadedInstructions, holds_only_repeated_text};
use super::grok_cursor_rules::{GrokCursorRuleLoad, is_grok_cursor_mdc, read_grok_cursor_rule};
use super::{
    Audit, ContextRuntime, ContextSource, SourceState, ancestors_from, display_path, push_source,
    regular_file, runtime_config_dir, scope_for, source_group, startup_instructions,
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
    /// Each turned-off compat cell, with why it is off and how to turn it back on.
    pub(super) disabled: Vec<GrokCellOff>,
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

/// A turned-off Grok compat cell: the reason Context reports for the files it removes, and the
/// fix that turns it back on, naming the setting that turned it off.
pub(super) struct GrokCellOff {
    cell: GrokCompatCell,
    reason: String,
    fix: String,
}

impl GrokSettings {
    /// The reason a turned-off compat cell gives, if `cell` is off.
    pub(super) fn disabled_reason(&self, cell: GrokCompatCell) -> Option<&str> {
        self.disabled_cell(cell).map(|off| off.reason.as_str())
    }

    /// How to turn `cell` back on, if it is off: unset its environment variable, set its key in
    /// `config.toml`, or make that file valid TOML again.
    pub(super) fn enable_fix(&self, cell: GrokCompatCell) -> Option<&str> {
        self.disabled_cell(cell).map(|off| off.fix.as_str())
    }

    fn disabled_cell(&self, cell: GrokCompatCell) -> Option<&GrokCellOff> {
        self.disabled.iter().find(|off| off.cell == cell)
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

/// Why a Grok TOML file that exists cannot be used: its text is not valid TOML, or it cannot be
/// read at all, such as without read permission. Each takes its own fix.
#[derive(Clone, Copy)]
enum GrokTomlProblem {
    Invalid,
    Unreadable,
}

/// A Grok TOML file; a missing file is empty.
fn read_grok_toml(path: &Path, warnings: &mut Vec<String>) -> Result<toml::Table, GrokTomlProblem> {
    match fs::read_to_string(path) {
        Ok(source) => toml::from_str(&source).map_err(|error| {
            warnings.push(format!("invalid {}: {error}", path.display()));
            GrokTomlProblem::Invalid
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(error) => {
            warnings.push(format!("cannot read {}: {error}", path.display()));
            Err(GrokTomlProblem::Unreadable)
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
            .ok()
            .and_then(|config| config.get(name)?.as_table())
    };

    let disabled = GrokCompatCell::ALL
        .into_iter()
        .filter_map(|cell| {
            let (name, vendor, surface) = cell.config_key();
            // What `config.toml` alone says: why it turns the cell off, and the fix there. Grok
            // turns every cell off when its config cannot be used.
            let config_off = if let Err(problem) = config {
                Some(match problem {
                    GrokTomlProblem::Invalid => (
                        format!(
                            "Grok compatibility cell {name} is off because {config_display} is invalid"
                        ),
                        format!("make {config_display} valid TOML"),
                    ),
                    GrokTomlProblem::Unreadable => (
                        format!(
                            "Grok compatibility cell {name} is off because {config_display} cannot be read"
                        ),
                        format!("let your user read {config_display}"),
                    ),
                })
            } else {
                (table("compat").and_then(|compat| compat.get(vendor)?.get(surface)?.as_bool())
                    == Some(false))
                .then(|| {
                    (
                        format!("Grok compatibility cell {name} is off in {config_display}"),
                        format!("set {surface} = true under [compat.{vendor}] in {config_display}"),
                    )
                })
            };
            let (reason, fix) = match grok_env_flag(paths, cell.env_var()) {
                Some(true) => return None,
                // The variable beats the file, so a fix that unsets it must also fix the file.
                Some(false) => (
                    format!("Grok compatibility cell {name} is off: {}", cell.env_var()),
                    match config_off {
                        Some((_, config_fix)) => {
                            format!("unset {} and {config_fix}", cell.env_var())
                        }
                        None => format!("unset {}", cell.env_var()),
                    },
                ),
                None => config_off?,
            };
            Some(GrokCellOff { cell, reason, fix })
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

/// Rule files directly inside `directory`, alphabetical: `*.md`, and in a `.cursor/rules` folder
/// (`cursor`) also Cursor's `*.mdc`, interleaved with them. Grok does not scan subdirectories.
fn grok_rule_files(directory: &Path, cursor: bool) -> Vec<PathBuf> {
    let mut rules = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            (path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
                || cursor && is_grok_cursor_mdc(path))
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
        // Each `.cursor/rules` folder, and only those, is gated by the Cursor rules cell.
        let cursor = *cell == Some(GrokCompatCell::CursorRules);
        for path in grok_rule_files(&directory.join(relative), cursor) {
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
        for path in grok_rule_files(directory, false) {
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

/// An instruction file's identity as Grok tells files apart: its canonical path. Two names a
/// symlink joins load once; two hard links to one file load twice (observed in 2.0.15, for `.md`
/// and `.mdc` alike).
fn grok_instruction_identity(path: &Path) -> Option<PathBuf> {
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
        // A Cursor `.mdc` rule Grok would read loads by its frontmatter; an unreadable one is
        // left to load, and Context reports it unreadable.
        let excluded = excluded.map(Err).or_else(|| {
            if !is_grok_cursor_mdc(&candidate.path) {
                return None;
            }
            match read_grok_cursor_rule(&fs::read_to_string(&candidate.path).ok()?) {
                GrokCursorRuleLoad::Always(_) => None,
                GrokCursorRuleLoad::Pointer(reason) => Some(Ok(reason)),
                GrokCursorRuleLoad::Skipped(reason) => Some(Err(reason)),
            }
        });
        // A second name for a file Grok already took, rule text or pointer, loads nothing.
        let identity = grok_instruction_identity(&candidate.path);
        let state = match (
            excluded,
            identity.as_ref().and_then(|id| loaded_by_identity.get(id)),
        ) {
            (Some(Err(reason)), _) => SourceState::Excluded(reason),
            (_, Some(original)) => SourceState::Excluded(format!(
                "same file as {}; Grok loads it once",
                display_path(original, paths, directory)
            )),
            (Some(Ok(pointer)), None) => SourceState::Relevant(pointer),
            (None, None) => SourceState::Startup,
        };
        if let Some(index) = previous {
            // The path already has an excluded row; only a route that loads replaces it.
            if state != SourceState::Startup {
                continue;
            }
            rows[index] = None;
        }
        if matches!(state, SourceState::Startup | SourceState::Relevant(_))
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
            source_group(&state),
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
        antigravity_plugins: None,
        compared_files: Vec::new(),
        watched_files: Vec::new(),
        watched_folders: Vec::new(),
        warnings: settings.warnings,
        summary: format!(
            "{startup} load at startup · project files come first as always-applied workspace rules, then home files as user rules followed if appropriate"
        ),
    }
}

/// Whether `path` is a kind of Global Grok Build target: the Grok Build rule
/// `~/.cursor/rules/*.mdc`, which both Grok Build apps load, or a Grok rule `~/.grok/rules/*.md`.
fn is_grok_build_target(path: &Path, paths: &Paths) -> bool {
    crate::config::is_grok_mdc_rule(path, paths) || crate::config::is_grok_rule(path, paths)
}

/// The catalog's Grok Build rule targets (`~/.cursor/rules/*.mdc`), from any Profile: files
/// mdmanager manages, never a leftover Cursor rule, and never to be dropped by turning the Cursor
/// rules cell off.
fn managed_grok_mdc_targets(global: Option<&GlobalConfig>, paths: &Paths) -> Vec<PathBuf> {
    global.map_or_else(Vec::new, |global| {
        global
            .target_names()
            .filter_map(|id| global.target_path(id).ok())
            .filter(|path| crate::config::is_grok_mdc_rule(path, paths))
            .collect()
    })
}

/// The hidden Grok Build target warning: Global target `id` writes the Grok Build rule `target`
/// (`~/.cursor/rules/*.mdc`), the file is on disk, and the Grok Build terminal app skips it because
/// its Cursor rules cell, `[compat.cursor] rules`, is off. Names the setting that turned the cell
/// off and the fix. A home `.mdc` rule passes no other gate before that cell (no trust, no
/// `.gitignore`), so the cell alone decides. `None` for any other target, a target not on disk,
/// or while the cell is on. The desktop app does not read Grok's configuration and still loads
/// the rule. mdmanager never edits Grok's config.
pub(crate) fn grok_hidden_target_warning(id: &str, target: &Path, paths: &Paths) -> Option<String> {
    if !crate::config::is_grok_mdc_rule(target, paths) || !regular_file(target) {
        return None;
    }
    let settings = grok_settings(paths);
    let reason = settings.disabled_reason(GrokCompatCell::CursorRules)?;
    let fix = settings.enable_fix(GrokCompatCell::CursorRules)?;
    Some(format!(
        "The Grok Build terminal app skips Global target {id} ({}) and gets none of its instructions: {reason}; {fix} so the terminal app loads it. The desktop app does not read this setting",
        grok_home_display(target, paths)
    ))
}

/// Whether Grok's Cursor rules cell, `[compat.cursor] rules`, gates `path`: a rule directly in a
/// `.cursor/rules` folder, or `.cursorrules`.
fn is_grok_cursor_rule_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".cursorrules")
        || path
            .parent()
            .is_some_and(|parent| parent.ends_with(".cursor/rules"))
}

/// The text Grok sends for a startup file: a Cursor `.mdc` rule's text after its frontmatter, as
/// Grok cuts it; any other file whole.
fn grok_sent_text(source: &ContextSource) -> &str {
    if is_grok_cursor_mdc(&source.path)
        && let GrokCursorRuleLoad::Always(body) = read_grok_cursor_rule(&source.content)
    {
        return body;
    }
    &source.content
}

/// Grok's startup files with the text each sends, for the duplicate-instruction check: Cursor
/// `.mdc` rules lose their frontmatter as Grok cuts it, and other rules as `startup_instructions`
/// cuts it. Each is one copy per canonical path, as Grok loads it. While the Cursor rules cell is
/// on, each file it gates names turning it off as a fix, unless an `extra_rule_dirs` entry also
/// reaches the file, which keeps it loading. No file names it while a managed Grok Build rule
/// target loads, since turning the cell off would drop that target too.
pub(super) fn grok_loaded_instructions(
    sources: &[ContextSource],
    paths: &Paths,
    global: Option<&GlobalConfig>,
) -> Vec<LoadedInstructions> {
    let settings = grok_settings(paths);
    let extra_rule_dirs = settings
        .extra_rule_dirs
        .iter()
        .filter_map(|directory| fs::canonicalize(directory).ok())
        .collect::<Vec<_>>();
    // Extra rule directories load `*.md` files whatever the cells say.
    let reached_by_extra_rule_dir = |path: &Path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            && path
                .parent()
                .and_then(|parent| fs::canonicalize(parent).ok())
                .is_some_and(|parent| extra_rule_dirs.contains(&parent))
    };
    let managed_target_loads = managed_grok_mdc_targets(global, paths)
        .iter()
        .any(|target| {
            sources
                .iter()
                .any(|source| source.state == SourceState::Startup && source.path == *target)
        });
    let cursor_rules_fix = (settings
        .disabled_reason(GrokCompatCell::CursorRules)
        .is_none()
        && !managed_target_loads)
        .then(|| {
            format!(
                "set [compat.cursor] rules = false in {} or GROK_CURSOR_RULES_ENABLED=0 so Grok skips every Cursor rule",
                grok_home_display(&grok_home(paths).join("config.toml"), paths)
            )
        });
    let mut loaded = startup_instructions(sources);
    for file in &mut loaded {
        if is_grok_cursor_mdc(&file.path)
            && let Some(source) = sources.iter().find(|source| source.path == file.path)
        {
            grok_sent_text(source).clone_into(&mut file.text);
        }
        if let Some(canonical) = grok_instruction_identity(&file.path) {
            file.identity = FileIdentity::Path(canonical);
        }
        if is_grok_cursor_rule_file(&file.path) && !reached_by_extra_rule_dir(&file.path) {
            file.setting_fix.clone_from(&cursor_rules_fix);
        }
    }
    loaded
}

/// The Grok duplicate warning for a Global Grok Build target (the Grok Build rule
/// `~/.cursor/rules/*.mdc` or a Grok rule `~/.grok/rules/*.md`): Grok loads both a catalog target
/// and the Claude Global file `~/.claude/CLAUDE.md`, which `[compat.claude] agents` lets in, so it
/// gets both Global compositions. An unmanaged Cursor rule that repeats the target's Personal
/// Sections is named with its own fix, since turning the Claude cell off leaves it loading; a
/// catalog Grok Build rule is managed, never such a copy. Read from `audit`'s startup files, not
/// from the Profile, so the fix is named only while the target really loads. mdmanager never edits
/// Grok's config or deletes the Cursor rule.
pub(super) fn grok_claude_global_warning(
    audit: &Audit,
    paths: &Paths,
    global: &GlobalConfig,
) -> Option<String> {
    let startup = |path: &Path| {
        audit
            .sources
            .iter()
            .find(|source| source.state == SourceState::Startup && source.path == path)
    };
    startup(&paths.home.join(".claude/CLAUDE.md"))?;
    let (target, path, target_source) = global
        .target_names()
        .filter_map(|id| Some((id, global.target_path(id).ok()?)))
        .filter(|(_, path)| is_grok_build_target(path, paths))
        .find_map(|(id, path)| Some((id, path.clone(), startup(&path)?)))?;
    let target_sections = global
        .manifest
        .sections
        .iter()
        .filter_map(|section| {
            let content = global.section_content(&section.id)?.trim().to_owned();
            (!content.is_empty() && target_source.content.contains(content.as_str()))
                .then_some((section.id.as_str(), content))
        })
        .collect::<Vec<_>>();
    // Each other startup rule that no catalog target names and that repeats some of the target's
    // Sections, with those Sections: a Cursor rule, or a Grok rule such as the
    // `~/.grok/rules/mdmanager.md` mdmanager 0.6 wrote before the Grok Build rule replaced it.
    let catalog_targets = global
        .target_names()
        .filter_map(|id| global.target_path(id).ok())
        .collect::<Vec<_>>();
    let managed_mdc_loads = managed_grok_mdc_targets(Some(global), paths)
        .iter()
        .any(|target| startup(target).is_some());
    let cursor_copies = audit
        .sources
        .iter()
        .filter(|source| {
            source.state == SourceState::Startup
                && source.path != path
                && !catalog_targets.contains(&source.path)
                && (is_grok_cursor_rule_file(&source.path)
                    || crate::config::is_grok_rule(&source.path, paths))
        })
        .filter_map(|source| {
            let text = grok_sent_text(source);
            let repeated = target_sections
                .iter()
                .filter(|(_, content)| text.contains(content.as_str()))
                .collect::<Vec<_>>();
            (!repeated.is_empty()).then_some((source, text, repeated))
        })
        .collect::<Vec<_>>();
    let config = grok_home_display(&grok_home(paths).join("config.toml"), paths);
    // A copy that holds nothing else, such as an earlier mdmanager's Global target, can go whole;
    // one that also holds other instructions keeps them and loses only the repeated Sections.
    // Turning the Cursor rules cell off drops only Cursor rules, and also any managed Grok Build
    // rule, so it is offered only for Cursor copies while no managed Grok Build rule loads.
    let leftover = |(_, text, repeated): &(&ContextSource, &str, Vec<&(&str, String)>)| {
        let contents = repeated
            .iter()
            .map(|(_, content)| content.as_str())
            .collect::<Vec<_>>();
        holds_only_repeated_text(text, &contents)
    };
    let cursor_fix = if cursor_copies.is_empty() {
        String::new()
    } else if cursor_copies.iter().all(leftover) {
        let names = cursor_copies
            .iter()
            .map(|(source, _, _)| source.display.as_str())
            .collect::<Vec<_>>();
        let cell = cursor_copies
            .iter()
            .all(|(source, _, _)| is_grok_cursor_rule_file(&source.path))
            && !managed_mdc_loads;
        format!(
            ", and delete {}, which repeat{} its Sections and nothing else{}",
            names.join(" and "),
            if names.len() == 1 { "s" } else { "" },
            if cell {
                format!(
                    ", or set [compat.cursor] rules = false in {config} or GROK_CURSOR_RULES_ENABLED=0,"
                )
            } else {
                ",".to_owned()
            },
        )
    } else {
        let actions = cursor_copies
            .iter()
            .map(|copy| {
                let (source, _, repeated) = copy;
                if leftover(copy) {
                    format!("delete {}", source.display)
                } else {
                    let ids = repeated.iter().map(|(id, _)| *id).collect::<Vec<_>>();
                    format!(
                        "remove Sections {} from {}, which also holds other instructions",
                        ids.join(", "),
                        source.display
                    )
                }
            })
            .collect::<Vec<_>>();
        format!(", and {}", actions.join(" and "))
    };
    Some(format!(
        "Grok loads ~/.claude/CLAUDE.md beside Global target {target} ({}); set [compat.claude] agents = false in {config} or GROK_CLAUDE_AGENTS_ENABLED=0{cursor_fix} so Grok reads only its own Global instructions",
        grok_home_display(&path, paths),
    ))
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
        // Cursor `.mdc` rules load by frontmatter, only directly in a `.cursor/rules` folder.
        let always = "---\nalwaysApply: true\n---\nAlways.\n";
        for relative in [
            ".cursor/rules/m.mdc",
            ".cursor/rules/sub/n.mdc",
            ".claude/rules/z.mdc",
            "extra/x.mdc",
            "work/repo/.cursor/rules/v.MDC",
        ] {
            write(&home.join(relative), always);
        }
        write(
            &home.join(".cursor/rules/pointer.mdc"),
            "---\ndescription: Style guide\n---\nBody.\n",
        );
        write(
            &repo.join(".cursor/rules/quoted.mdc"),
            "---\nalwaysApply: \"true\"\n---\nBody.\n",
        );
        // Grok tells files apart by canonical path: a symlinked pointer loads once, while a hard
        // link loads as a file of its own.
        symlink("pointer.mdc", home.join(".cursor/rules/zz-pointer.mdc")).unwrap();
        fs::hard_link(
            home.join(".grok/rules/a.md"),
            home.join(".grok/rules/ah.md"),
        )
        .unwrap();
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
        for path in [repo.join("AGENTS.md"), repo.join(".cursor/rules/v.MDC")] {
            assert!(excluded_because(&untrusted, &path, "trusted_folders.toml"));
        }
        // Folder trust does not gate home Cursor rules.
        assert_eq!(
            state(&untrusted, &home.join(".cursor/rules/m.mdc")),
            Some(SourceState::Startup)
        );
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
            repo.join(".cursor/rules/v.MDC"),
            repo.join(".cursor/rules/x.md"),
            cwd.join("AGENTS.md"),
            home.join(".grok/AGENTS.md"),
            home.join(".grok/rules/a.md"),
            home.join(".grok/rules/ah.md"),
            home.join(".grok/rules/b.md"),
            home.join(".claude/CLAUDE.md"),
            home.join(".claude/rules/r.md"),
            home.join(".cursor/rules/m.mdc"),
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
        let pointer = home.join(".cursor/rules/pointer.mdc");
        assert!(
            matches!(state(&audit, &pointer), Some(SourceState::Relevant(reason)) if reason.contains("Style guide"))
        );
        assert!(excluded_because(
            &audit,
            &repo.join(".cursor/rules/quoted.mdc"),
            "alwaysApply: \"true\""
        ));
        assert!(excluded_because(
            &audit,
            &home.join(".cursor/rules/zz-pointer.mdc"),
            "same file"
        ));
        for absent in [
            repo.join("AGENTS.override.md"),
            cwd.join(".cursorrules"),
            home.join(".grok/rules/c.mdc"),
            home.join(".grok/rules/nested/n.md"),
            home.join(".cursor/rules/sub/n.mdc"),
            home.join(".claude/rules/z.mdc"),
            home.join("extra/x.mdc"),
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
        let leftover = "### Leftover\n\nAn unmanaged Cursor rule repeats this.\n";
        write(
            &paths.config,
            "[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n\n[[sections]]\nid = \"leftover\"\nname = \"Leftover\"\npath = \"sections/leftover.md\"\n",
        );
        write(
            &paths.config.parent().unwrap().join("sections/common.md"),
            section,
        );
        write(
            &paths.config.parent().unwrap().join("sections/leftover.md"),
            leftover,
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
        // A Cursor rule no catalog target names loads beside a Grok rule; Grok compares its text
        // without the frontmatter. Rules Grok sends only as a pointer, or not at all, never count.
        write(
            &home.join(".grok/rules/mdmanager.md"),
            &format!("# Global Grok\n\n{leftover}"),
        );
        write(
            &home.join(".cursor/rules/mdmanager.mdc"),
            &format!("---\nalwaysApply: true\n---\n\n# Global Cursor\n\n{leftover}"),
        );
        write(
            &home.join(".cursor/rules/pointer.mdc"),
            &format!("---\ndescription: d\n---\n{leftover}"),
        );
        write(
            &home.join(".cursor/rules/quoted.mdc"),
            &format!("---\nalwaysApply: \"true\"\n---\n{leftover}"),
        );
        // Turning the Cursor rules cell off would drop both copies, so it is no fix here.
        write(&home.join(".cursor/rules/pair.md"), "Pair text.\n");
        write(
            &home.join(".cursor/rules/pair.mdc"),
            "--- \nalwaysApply: true\n---\nPair text.\n",
        );
        // The cell is no fix while two other copies keep loading, for a Cursor rule that also
        // holds other instructions, or for a rule an extra rule directory reaches anyway.
        write(
            &home.join(".cursor/rules/common.mdc"),
            &format!("---\nalwaysApply: true\n---\n# Cursor\n\n{section}"),
        );
        let style = "Style rule that both a Grok and a Cursor rule repeat in full.";
        write(&home.join(".grok/rules/style.md"), &format!("{style}\n"));
        write(
            &home.join(".cursor/rules/style.mdc"),
            &format!("---\nalwaysApply: true\n---\n{style}\n\nOnly the Cursor rule says this.\n"),
        );
        write(
            &home.join(".grok/config.toml"),
            "[paths]\nextra_rule_dirs = [\"~/repo/.cursor/rules\"]\n",
        );
        write(&home.join(".grok/rules/extra.md"), "Extra text.\n");
        write(&repo.join(".cursor/rules/extra.md"), "Extra text.\n");
        // Two paths to one file through a symlink load once, so they are not a duplicate; two
        // hard links load twice.
        symlink(
            home.join(".grok/rules/team.md"),
            home.join(".grok/rules/zz-link.md"),
        )
        .unwrap();
        write(&home.join(".grok/rules/hard1.md"), "Hard-linked text.\n");
        fs::hard_link(
            home.join(".grok/rules/hard1.md"),
            home.join(".grok/rules/hard2.md"),
        )
        .unwrap();

        let audit = Audit::resolve(ContextRuntime::Grok, &repo, &paths, Some(&global));
        let groups: [&[&str]; 10] = [
            &[
                "~/.grok/rules/mdmanager.md",
                "~/.cursor/rules/mdmanager.mdc",
                "leftover",
                "compose them into only one of these files",
                "[compat.cursor] rules = false in ~/.grok/config.toml or GROK_CURSOR_RULES_ENABLED=0",
            ],
            &[
                "~/.cursor/rules/pair.md",
                "~/.cursor/rules/pair.mdc",
                "remove the extra file",
            ],
            &[
                "~/.grok/rules/twin.md",
                "~/.claude/rules/twin.md",
                "~/.cursor/rules/twin.md",
            ],
            &["~/.grok/rules/b.md", "~/.claude/rules/a.md"],
            &[
                "~/.grok/rules/team.md",
                "~/.claude/CLAUDE.md",
                "~/.cursor/rules/common.mdc",
                "common",
            ],
            &["~/.grok/rules/style.md", "~/.cursor/rules/style.mdc"],
            &["./.cursor/rules/extra.md", "~/.grok/rules/extra.md"],
            &["~/.grok/rules/hard1.md", "~/.grok/rules/hard2.md"],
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
        assert!(
            audit.warnings.iter().all(|warning| {
                let no_cell_fix = [
                    "pair.mdc",
                    "common.mdc",
                    "style.mdc",
                    "cursor/rules/extra.md",
                ];
                let wrong_cell_fix = warning.contains("[compat.cursor]")
                    && no_cell_fix.iter().any(|name| warning.contains(name));
                !(warning.contains("pointer.mdc")
                    || warning.contains("quoted.mdc")
                    || wrong_cell_fix)
            }),
            "{:#?}",
            audit.warnings
        );
    }
}
