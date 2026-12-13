use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use walkdir::{DirEntry, WalkDir};

use crate::config::{GlobalConfig, Paths};
use crate::deploy;
use duplicate_instructions::{
    FileIdentity, LoadedInstructions, file_identity, rule_without_frontmatter,
};

pub(crate) mod antigravity;
mod antigravity_duplicates;
pub(crate) mod antigravity_hooks;
pub(crate) mod antigravity_plugins;
mod claude_hook_format;
pub(crate) mod claude_hooks;
mod claude_matcher_regex;
mod claude_plugin_hooks;
mod claude_settings_schema;
pub(crate) mod codex_hooks;
pub(crate) mod codex_plugins;
mod duplicate_instructions;
pub(crate) mod grok;
mod grok_cursor_rules;
pub(crate) mod grok_desktop;
mod grok_desktop_mdc;
pub(crate) mod grok_hooks;
pub(crate) mod hook_report;

/// Pi candidate order: the first existing file wins, even an empty override.
pub(crate) const PI_INSTRUCTION_CANDIDATES: [&str; 5] = [
    "AGENTS.override.md",
    "AGENTS.md",
    "AGENTS.MD",
    "CLAUDE.md",
    "CLAUDE.MD",
];

/// Context runtime: the coding agent whose loaded instruction files an `Audit` explains.
/// Selected by `mdmanager context --runtime` and the TUI picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContextRuntime {
    Claude,
    Codex,
    /// The Grok Build terminal app (`grok`).
    Grok,
    /// The Grok Build desktop app, formerly Cursor ([grok_desktop]).
    GrokDesktop,
    Pi,
    Antigravity,
}

impl ContextRuntime {
    pub(crate) const ALL: [Self; 6] = [
        Self::Claude,
        Self::Codex,
        Self::Grok,
        Self::GrokDesktop,
        Self::Pi,
        Self::Antigravity,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Grok => "Grok Build",
            Self::GrokDesktop => "Grok Build desktop",
            Self::Pi => "Pi",
            Self::Antigravity => "Antigravity",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "grok" => Ok(Self::Grok),
            "grok-desktop" => Ok(Self::GrokDesktop),
            "pi" => Ok(Self::Pi),
            "antigravity" => Ok(Self::Antigravity),
            _ => Err(format!(
                "unknown runtime {raw}; expected claude, codex, grok, grok-desktop, pi, or antigravity"
            )),
        }
    }

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::GrokDesktop => "grok-desktop",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceGroup {
    Startup,
    PathFiltered,
    Nested,
}

impl SourceGroup {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Startup => "LOADS AT STARTUP",
            Self::PathFiltered => "LOADS WHEN RELEVANT",
            Self::Nested => "SUBFOLDER INSTRUCTIONS",
        }
    }
}

#[derive(Debug)]
pub(crate) struct ClaudeScan {
    pub(crate) sources: Vec<ContextSource>,
    pub(crate) unreadable: Vec<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourceState {
    Startup,
    Conditional(String),
    Relevant(String),
    Nested(String),
    Excluded(String),
    Shadowed(PathBuf),
    Empty,
    SelectedEmpty,
    Truncated { included: usize, total: usize },
    Ambiguous(String),
    Unreadable(String),
}

impl SourceState {
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::Startup => "at startup",
            Self::Conditional(_) => "path filter",
            Self::Relevant(_) => "when relevant",
            Self::Nested(_) => "on demand",
            Self::Excluded(_) => "excluded",
            Self::Shadowed(_) => "not selected",
            Self::Empty | Self::SelectedEmpty => "empty",
            Self::Truncated { .. } => "partial",
            Self::Ambiguous(_) => "uncertain",
            Self::Unreadable(_) => "unreadable",
        }
    }

    pub(crate) fn reason(&self, paths: &Paths, directory: &Path) -> Option<String> {
        match self {
            Self::Conditional(reason)
            | Self::Relevant(reason)
            | Self::Nested(reason)
            | Self::Excluded(reason)
            | Self::Ambiguous(reason)
            | Self::Unreadable(reason) => Some(reason.clone()),
            Self::Shadowed(path) => Some(format!(
                "not loaded because {} takes priority",
                display_path(path, paths, directory)
            )),
            Self::Truncated { included, total } => {
                Some(format!("included {included} of {total} bytes"))
            }
            Self::SelectedEmpty => {
                Some("selected by the runtime; contributes no instruction text".into())
            }
            Self::Startup | Self::Empty => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ManagedSource {
    pub(crate) target: String,
    pub(crate) profile: Option<String>,
    pub(crate) status: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ContextSource {
    pub(crate) path: PathBuf,
    pub(crate) display: String,
    pub(crate) scope: String,
    pub(crate) group: SourceGroup,
    pub(crate) state: SourceState,
    pub(crate) content: Arc<str>,
    pub(crate) imports: Vec<PathBuf>,
    pub(crate) managed: Option<ManagedSource>,
}

#[derive(Clone, Debug)]
/// Runtime load-chain observation; managed ownership annotates sources without granting write authority.
pub(crate) struct Audit {
    pub(crate) runtime: ContextRuntime,
    pub(crate) directory: PathBuf,
    pub(crate) sources: Vec<ContextSource>,
    pub(crate) summary: String,
    // Warnings are data; summary formatting belongs to the public CLI boundary.
    pub(crate) warnings: Vec<String>,
    /// This runtime's column of the hook report, once `add_report_hooks` took it, so a hook
    /// carries its grid row label here too. `None` for runtimes whose hooks the hook report does
    /// not model, and in the TUI until its reload worker has resolved the report.
    pub(crate) hooks: Option<hook_report::RuntimeHooks>,
    /// The Antigravity plugin inventory, once `add_antigravity_plugins` read it.
    pub(crate) antigravity_plugins: Option<Vec<antigravity_plugins::AntigravityPluginReport>>,
    /// Every file the duplicate-instruction check compared, Claude's `@` imports at any depth
    /// and Antigravity's includes included. The TUI watches them so that editing one refreshes the warnings.
    pub(crate) compared_files: Vec<PathBuf>,
    /// Files besides the sources whose change can change this audit, present or not, such as
    /// the settings and manifests Antigravity consulted. The TUI watches them.
    pub(crate) watched_files: Vec<PathBuf>,
    /// Folders whose existence, not content, can change this audit, such as the install folders
    /// of Claude's plugin records. The TUI watches whether each exists.
    pub(crate) watched_folders: Vec<PathBuf>,
}

impl Audit {
    pub(crate) fn formatted_summary(&self) -> String {
        let mut summary = self.summary.clone();
        for warning in &self.warnings {
            summary.push_str(&format!(" · Warning: {warning}"));
        }
        summary
    }

    /// Resolves `runtime`'s load chain for a launch in `directory`, with its warnings, including
    /// duplicate instructions and, for Grok, each catalog Grok Build rule its Cursor rules cell
    /// hides.
    pub(crate) fn resolve(
        runtime: ContextRuntime,
        directory: &Path,
        paths: &Paths,
        global: Option<&GlobalConfig>,
    ) -> Self {
        let mut audit = Self::resolve_sources(runtime, directory, paths, global);
        let loaded = audit.loaded_instructions(paths, global);
        let warnings = audit.duplicate_warnings(&loaded, paths, global);
        audit.warnings.extend(warnings);
        if runtime == ContextRuntime::Grok
            && let Some(global) = global
        {
            audit
                .warnings
                .extend(global.target_names().filter_map(|id| {
                    grok::grok_hidden_target_warning(id, &global.target_path(id).ok()?, paths)
                }));
        }
        audit.compared_files = loaded
            .into_iter()
            .flat_map(|file| {
                let included = file.parts.into_iter().map(|part| part.path);
                std::iter::once(file.path).chain(included)
            })
            .collect();
        audit
    }

    /// Resolves the load chain without the duplicate-instruction check, for callers that read
    /// only the sources or check duplicates themselves.
    pub(crate) fn resolve_sources(
        runtime: ContextRuntime,
        directory: &Path,
        paths: &Paths,
        global: Option<&GlobalConfig>,
    ) -> Self {
        let directory = directory.to_owned();
        let mut audit = match runtime {
            ContextRuntime::Claude => resolve_claude(&directory, paths),
            ContextRuntime::Codex => resolve_codex(&directory, paths),
            ContextRuntime::Grok => grok::resolve_grok(&directory, paths),
            ContextRuntime::GrokDesktop => grok_desktop::resolve_grok_desktop(&directory, paths),
            ContextRuntime::Pi => resolve_pi(&directory, paths),
            ContextRuntime::Antigravity => antigravity::resolve_antigravity(&directory, paths),
        };
        if let Some(global) = global {
            annotate_managed(&mut audit, global);
        }
        audit
    }

    /// The files this runtime loads at startup, with the text each sends, that the
    /// duplicate-instruction check compares. `global` names the Global targets Antigravity
    /// includes.
    fn loaded_instructions(
        &self,
        paths: &Paths,
        global: Option<&GlobalConfig>,
    ) -> Vec<LoadedInstructions> {
        match self.runtime {
            ContextRuntime::Claude => {
                claude_loaded_instructions(&self.sources, paths, &self.directory)
            }
            ContextRuntime::Antigravity => {
                antigravity_duplicates::antigravity_loaded_instructions(self, paths, global)
            }
            ContextRuntime::Grok => grok::grok_loaded_instructions(&self.sources, paths, global),
            ContextRuntime::GrokDesktop => {
                grok_desktop::grok_desktop_loaded_instructions(&self.sources)
            }
            ContextRuntime::Codex | ContextRuntime::Pi => startup_instructions(&self.sources),
        }
    }

    /// Duplicate-instruction warnings for `loaded`, then, for Grok, the Global Grok rule's
    /// `[compat.claude] agents` fix.
    fn duplicate_warnings(
        &self,
        loaded: &[LoadedInstructions],
        paths: &Paths,
        global: Option<&GlobalConfig>,
    ) -> Vec<String> {
        let mut warnings = duplicate_instructions::duplicate_instruction_warnings(
            self.runtime,
            loaded,
            &self.directory,
            global,
        );
        if self.runtime == ContextRuntime::Grok {
            warnings.extend(
                global.and_then(|global| grok::grok_claude_global_warning(self, paths, global)),
            );
        }
        warnings
    }

    /// Takes this runtime's hooks from `report`, grouped as the grid groups them, so the
    /// Context views name each hook by its grid row label. Leaves `hooks` unset for a runtime the
    /// report does not model. The report's own watch lists cover the files these hooks depend
    /// on; the TUI resolves the report only on its reload worker.
    pub(crate) fn add_report_hooks(&mut self, report: &hook_report::HookReport) {
        self.hooks = report.runtime(self.runtime).cloned();
    }

    /// Reads the Antigravity plugin inventory for this Antigravity audit and watches the
    /// settings and manifests it consulted. Its hooks come from the hook report
    /// (`add_report_hooks`). The TUI calls it on its reload worker, since it reads every plugin.
    pub(crate) fn add_antigravity_plugins(&mut self, paths: &Paths) {
        let scan = antigravity::antigravity_plugin_scan(&self.directory, paths);
        let (plugins, plugin_paths) =
            antigravity_plugins::resolve_antigravity_plugins(&self.directory, paths, &scan);
        self.antigravity_plugins = Some(plugins);
        self.watched_files
            .extend(scan.consulted.into_iter().chain(plugin_paths));
        self.watched_files.sort();
        self.watched_files.dedup();
    }

    pub(crate) fn add_claude_scan(
        &mut self,
        mut scan: ClaudeScan,
        paths: &Paths,
        global: Option<&GlobalConfig>,
    ) {
        let existing = self
            .sources
            .iter()
            .map(|source| source.path.clone())
            .collect::<HashSet<_>>();
        scan.sources
            .retain(|source| !existing.contains(&source.path));
        self.sources.extend(scan.sources);
        // A startup CLAUDE.md can import a subfolder AGENTS.md the scan found.
        skip_agents_md_loaded_through_claude_md(&mut self.sources, paths);
        sort_sources(&mut self.sources);
        if let Some(global) = global {
            annotate_managed(self, global);
        }
    }
}

fn resolve_claude(directory: &Path, paths: &Paths) -> Audit {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    let config_dir = claude_config_dir(paths);
    let instruction_files = claude_instruction_files(directory, paths);
    let exclusions = claude_exclusion_patterns(directory, paths);
    // By default an unexcluded CLAUDE file on the launch path stops every AGENTS.md from loading.
    let agents_shadow = match instruction_files {
        ClaudeInstructionFiles::ClaudeMdOrAgentsMd => {
            claude_md_on_path(directory, paths, &exclusions)
        }
        _ => None,
    };

    push_loaded(
        &mut sources,
        &mut seen,
        &paths.claude_managed.join("CLAUDE.md"),
        "managed policy",
        paths,
        directory,
    );
    push_loaded(
        &mut sources,
        &mut seen,
        &config_dir.join("CLAUDE.md"),
        "user",
        paths,
        directory,
    );
    push_rules(
        &mut sources,
        &mut seen,
        &config_dir.join("rules"),
        "user rule",
        paths,
        directory,
    );

    for ancestor in ancestors_from_root(directory) {
        let direct = ancestor.join("CLAUDE.md");
        let nested = ancestor.join(".claude/CLAUDE.md");
        let direct_exists = regular_file(&direct);
        let nested_exists = regular_file(&nested);
        if direct_exists && nested_exists && !seen.contains(&nested) {
            let reason = "both CLAUDE.md locations exist at this directory level; their order is undocumented";
            push_with_state(
                &mut sources,
                &mut seen,
                &direct,
                &scope_for(&ancestor, directory),
                SourceState::Ambiguous(reason.into()),
                paths,
                directory,
            );
            push_with_state(
                &mut sources,
                &mut seen,
                &nested,
                &scope_for(&ancestor, directory),
                SourceState::Ambiguous(reason.into()),
                paths,
                directory,
            );
        } else {
            push_loaded(
                &mut sources,
                &mut seen,
                &direct,
                &scope_for(&ancestor, directory),
                paths,
                directory,
            );
            push_loaded(
                &mut sources,
                &mut seen,
                &nested,
                &scope_for(&ancestor, directory),
                paths,
                directory,
            );
        }
        push_loaded(
            &mut sources,
            &mut seen,
            &ancestor.join("CLAUDE.local.md"),
            "local",
            paths,
            directory,
        );
        if matches!(
            instruction_files,
            ClaudeInstructionFiles::ClaudeMdOrAgentsMd
                | ClaudeInstructionFiles::ClaudeMdAndAgentsMd
        ) {
            for agents in [
                ancestor.join("AGENTS.md"),
                ancestor.join(".claude/AGENTS.md"),
            ] {
                if regular_file(&agents) {
                    let state = agents_shadow
                        .clone()
                        .map_or(SourceState::Startup, SourceState::Shadowed);
                    push_with_state(
                        &mut sources,
                        &mut seen,
                        &agents,
                        &scope_for(&ancestor, directory),
                        state,
                        paths,
                        directory,
                    );
                }
            }
        }
        push_rules(
            &mut sources,
            &mut seen,
            &ancestor.join(".claude/rules"),
            "project rule",
            paths,
            directory,
        );
    }

    if instruction_files == ClaudeInstructionFiles::ManagedOnly {
        // Only managed instructions load at launch; path-scoped rules still load on demand.
        sources.retain(|source| {
            source.scope == "managed policy" || matches!(source.state, SourceState::Conditional(_))
        });
    }
    annotate_claude_imports(&mut sources, paths);
    skip_oversized_claude_files(&mut sources);
    apply_claude_exclusions(&mut sources, directory, paths, &exclusions);
    skip_agents_md_loaded_through_claude_md(&mut sources, paths);
    sort_sources(&mut sources);

    let warnings = claude_settings_files(directory, paths)
        .into_iter()
        .filter(|path| path.starts_with(&paths.claude_managed))
        .filter_map(|path| {
            let value =
                serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&path).ok()?).ok()?;
            value
                .get("claudeMd")?
                .as_str()
                .filter(|text| !text.is_empty())
                .map(|_| {
                    format!(
                        "{} injects managed claudeMd instructions that Context does not show",
                        display_path(&path, paths, directory)
                    )
                })
        })
        .collect::<Vec<_>>();
    let startup = sources
        .iter()
        .filter(|source| matches!(source.state, SourceState::Startup))
        .count();
    Audit {
        hooks: None,
        antigravity_plugins: None,
        compared_files: Vec::new(),
        watched_files: Vec::new(),
        watched_folders: Vec::new(),
        runtime: ContextRuntime::Claude,
        directory: directory.to_owned(),
        sources,
        warnings,
        summary: format!("{startup} load at startup"),
    }
}

/// The duplicate-instruction warnings `mdmanager status` prints for a launch in `directory`:
/// those of each runtime that loads a Global target, from any Profile, at startup there. Run it
/// inside a `Topology` scope, which `status` shares with the hook report.
pub(crate) fn status_duplicate_warnings(
    directory: &Path,
    paths: &Paths,
    global: &GlobalConfig,
) -> Vec<String> {
    let targets = global
        .target_names()
        .filter_map(|id| global.target_path(id).ok())
        .collect::<HashSet<_>>();
    ContextRuntime::ALL
        .into_iter()
        .map(|runtime| Audit::resolve_sources(runtime, directory, paths, None))
        .filter(|audit| {
            // A target the runtime cuts still loads, such as an oversized Antigravity rule.
            audit.sources.iter().any(|source| {
                matches!(
                    source.state,
                    SourceState::Startup | SourceState::Truncated { .. }
                ) && targets.contains(&source.path)
            })
        })
        .flat_map(|audit| {
            let loaded = audit.loaded_instructions(paths, Some(global));
            audit.duplicate_warnings(&loaded, paths, Some(global))
        })
        .collect()
}

/// Which subfolder `AGENTS.md` files Claude's descendant scan reports, decided by the Project
/// instructions setting, CLAUDE files on the launch path, and exclusions.
pub(crate) struct NestedAgentsMd {
    instruction_files: ClaudeInstructionFiles,
    exclusions: Vec<(String, glob::Pattern, PathBuf)>,
    loads: bool,
}

impl NestedAgentsMd {
    pub(crate) fn new(directory: &Path, paths: &Paths) -> Self {
        let instruction_files = claude_instruction_files(directory, paths);
        let exclusions = claude_exclusion_patterns(directory, paths);
        let loads = match instruction_files {
            ClaudeInstructionFiles::ClaudeMdOrAgentsMd => {
                claude_md_on_path(directory, paths, &exclusions).is_none()
            }
            ClaudeInstructionFiles::ClaudeMdAndAgentsMd => true,
            ClaudeInstructionFiles::ClaudeMd | ClaudeInstructionFiles::ManagedOnly => false,
        };
        Self {
            instruction_files,
            exclusions,
            loads,
        }
    }

    /// Whether the scan reports `path`, a file below the launch `directory`.
    pub(crate) fn reports(&self, directory: &Path, path: &Path) -> bool {
        self.loads
            && claude_filename_matches(path, "AGENTS.md")
            && path.parent().is_some_and(|parent| {
                parent != directory
                    && !(self.instruction_files == ClaudeInstructionFiles::ClaudeMdOrAgentsMd
                        && has_claude_md(parent, &self.exclusions))
            })
            && !is_rule_path(path)
            && !path
                .components()
                .any(|component| component.as_os_str() == ".agents")
    }
}

pub(crate) fn scan_claude_descendants(
    directory: &Path,
    paths: &Paths,
    mut seen: HashSet<PathBuf>,
) -> ClaudeScan {
    let mut sources = Vec::new();
    let mut unreadable = Vec::new();
    let agents_md = NestedAgentsMd::new(directory, paths);
    let entries = WalkDir::new(directory)
        .follow_links(true)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            // Startup resolution owns the launch directory's .claude files.
            entry.file_name() != ".git"
                && entry.path() != directory.join(".claude")
                && (!entry.path().is_symlink()
                    || !entry.path().is_dir()
                    || is_rule_path(entry.path()))
        });

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                if let Some(path) = error.path()
                    && is_claude_instruction_path(path)
                {
                    unreadable.push(path.to_owned());
                }
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if is_claude_instruction_path(path)
            && path.parent().is_some_and(|parent| parent != directory)
            && !is_rule_path(path)
        {
            push_with_state(
                &mut sources,
                &mut seen,
                path,
                "nested instruction",
                SourceState::Nested(format!(
                    "Claude can load this after working with files under {}",
                    display_path(path.parent().unwrap_or(directory), paths, directory)
                )),
                paths,
                directory,
            );
        } else if agents_md.reports(directory, path)
            && let Some(parent) = path.parent()
        {
            push_with_state(
                &mut sources,
                &mut seen,
                path,
                "nested instruction",
                SourceState::Nested(format!(
                    "Claude can load this after reading files under {}",
                    display_path(parent, paths, directory)
                )),
                paths,
                directory,
            );
        } else if path.extension().is_some_and(|extension| extension == "md")
            && is_rule_path(path)
            && !seen.contains(path)
        {
            let content = fs::read_to_string(path).unwrap_or_default();
            let state = claude_rule_state(
                &content,
                SourceState::Nested(
                    "Claude can load this after working with files below its nested rule directory"
                        .into(),
                ),
            );
            push_with_state(
                &mut sources,
                &mut seen,
                path,
                "nested rule",
                state,
                paths,
                directory,
            );
        }
    }

    annotate_claude_imports(&mut sources, paths);
    skip_oversized_claude_files(&mut sources);
    apply_claude_exclusions(&mut sources, directory, paths, &agents_md.exclusions);
    sort_sources(&mut sources);
    ClaudeScan {
        sources,
        unreadable,
    }
}

/// Claude skips an instruction file larger than 4 MiB instead of loading it.
const CLAUDE_MAX_INSTRUCTION_BYTES: u64 = 4 * 1024 * 1024;

fn skip_oversized_claude_files(sources: &mut [ContextSource]) {
    for source in sources {
        if matches!(
            source.state,
            SourceState::Shadowed(_) | SourceState::Unreadable(_)
        ) {
            continue;
        }
        let Ok(metadata) = fs::metadata(&source.path) else {
            continue;
        };
        if metadata.len() > CLAUDE_MAX_INSTRUCTION_BYTES {
            source.state = SourceState::Excluded(format!(
                "Claude skips instruction files over 4 MiB; this file is {} bytes",
                metadata.len()
            ));
        }
    }
}

fn claude_exclusion_patterns(
    directory: &Path,
    paths: &Paths,
) -> Vec<(String, glob::Pattern, PathBuf)> {
    // Arrays merge across every settings layer, managed settings included.
    let mut patterns = Vec::new();
    for settings_path in claude_settings_files(directory, paths) {
        let Ok(source) = fs::read_to_string(&settings_path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&source) else {
            continue;
        };
        let Some(entries) = value
            .get("claudeMdExcludes")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        patterns.extend(
            entries
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter_map(|raw| {
                    glob::Pattern::new(raw)
                        .ok()
                        .map(|pattern| (raw.to_owned(), pattern, settings_path.clone()))
                }),
        );
    }
    patterns
}

fn claude_excluded_by<'a>(
    path: &Path,
    patterns: &'a [(String, glob::Pattern, PathBuf)],
) -> Option<&'a Path> {
    // Claude builds canonical instruction filenames; rules retain their on-disk names.
    let path = if !is_rule_path(path)
        && let Some(name) = ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"]
            .into_iter()
            .find(|name| claude_filename_matches(path, name))
    {
        path.with_file_name(name)
    } else {
        path.to_owned()
    };
    // Only rules match file symlink targets; filename case still matters.
    let target = fs::canonicalize(&path).ok().filter(|target| {
        is_rule_path(&path)
            && (*target == path || !target.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
    });
    patterns
        .iter()
        .find(|(raw, pattern, _)| {
            pattern.matches_path(&path)
                || target
                    .as_ref()
                    .is_some_and(|target| pattern.matches_path(target))
                || (Path::new(raw).is_absolute()
                    && Path::new(raw).file_name() == path.file_name()
                    && Path::new(raw)
                        .parent()
                        .and_then(|dir| fs::canonicalize(dir).ok())
                        == path.parent().and_then(|dir| fs::canonicalize(dir).ok()))
        })
        .map(|(_, _, settings_path)| settings_path.as_path())
}

fn apply_claude_exclusions(
    sources: &mut [ContextSource],
    directory: &Path,
    paths: &Paths,
    patterns: &[(String, glob::Pattern, PathBuf)],
) {
    for source in sources {
        if source.scope == "managed policy" {
            continue;
        }
        if let Some(settings_path) = claude_excluded_by(&source.path, patterns) {
            source.state = SourceState::Excluded(format!(
                "excluded by {}",
                display_path(settings_path, paths, directory)
            ));
        }
    }
}

fn annotate_claude_imports(sources: &mut [ContextSource], paths: &Paths) {
    for source in sources {
        if !["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"]
            .iter()
            .any(|name| claude_filename_matches(&source.path, name))
        {
            continue;
        }
        let parent = source.path.parent().unwrap_or(Path::new("."));
        source.imports = claude_imports(&source.content, parent, &paths.home);
    }
}

/// Drops an AGENTS.md that a loading CLAUDE file already reads by symlink or import;
/// Claude reads it once, through that CLAUDE file. A subfolder CLAUDE file loads only on
/// demand, so it can hide only a subfolder AGENTS.md, never one that loads at startup.
/// A user `CLAUDE.md` that is itself a symlink hides one only by import: Claude loads its
/// target and a project AGENTS.md resolving to the same file twice (a duplicate-instruction
/// warning names them; see `claude_loaded_instructions`). A regular user file still hides an
/// AGENTS.md symlinked to it.
fn skip_agents_md_loaded_through_claude_md(sources: &mut Vec<ContextSource>, paths: &Paths) {
    let user = claude_config_dir(paths).join("CLAUDE.md");
    let user_is_symlink = claude_user_md_is_symlink(&user);
    let loaded_by = |nested: bool| {
        let mut loaded = HashSet::new();
        for source in sources.iter().filter(|source| {
            is_claude_instruction_path(&source.path)
                && !is_rule_path(&source.path)
                && (source.group == SourceGroup::Nested) == nested
                && !matches!(
                    source.state,
                    SourceState::Excluded(_) | SourceState::Shadowed(_)
                )
        }) {
            let mut reads = claude_loaded_paths(&source.path, &source.content, &paths.home);
            if user_is_symlink
                && source.path == user
                && let Ok(target) = fs::canonicalize(&source.path)
            {
                reads.remove(&target);
            }
            loaded.extend(reads.into_keys());
        }
        loaded
    };
    let startup = loaded_by(false);
    let nested = loaded_by(true);
    sources.retain(|source| {
        !claude_filename_matches(&source.path, "AGENTS.md")
            || fs::canonicalize(&source.path).map_or(true, |path| {
                !(startup.contains(&path)
                    || source.group == SourceGroup::Nested && nested.contains(&path))
            })
    });
}

/// Whether the user `CLAUDE.md` is a symlink. Claude then reads it and any project AGENTS.md
/// resolving to the same file separately; a regular user file is read once.
fn claude_user_md_is_symlink(user: &Path) -> bool {
    fs::symlink_metadata(user).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

/// The files an audit loads at startup with the text each sends: a truncated file sends its
/// included bytes, and a rule drops its frontmatter. Two paths to one file share an identity and
/// are not duplicates.
fn startup_instructions(sources: &[ContextSource]) -> Vec<LoadedInstructions> {
    sources
        .iter()
        .filter_map(|source| {
            let content = match source.state {
                SourceState::Startup => &*source.content,
                SourceState::Truncated { included, .. } => {
                    // Codex's byte budget can split a character; the partial one is not compared.
                    let mut end = included.min(source.content.len());
                    while !source.content.is_char_boundary(end) {
                        end -= 1;
                    }
                    &source.content[..end]
                }
                _ => return None,
            };
            let text = if source.scope.ends_with("rule") {
                rule_without_frontmatter(content)
            } else {
                content
            };
            Some(LoadedInstructions {
                path: source.path.clone(),
                display: source.display.clone(),
                identity: file_identity(&source.path),
                text: text.to_owned(),
                fix: None,
                setting_fix: None,
                parts: Vec::new(),
            })
        })
        .collect()
}

/// Claude's startup files, each followed by the files its `@` imports load. An imported file
/// loads once and is compared on its own, never as part of its importer. A symlinked user
/// `CLAUDE.md` keeps its own identity: Claude reads it apart from a project AGENTS.md that
/// resolves to the same file, so the two load twice.
fn claude_loaded_instructions(
    sources: &[ContextSource],
    paths: &Paths,
    directory: &Path,
) -> Vec<LoadedInstructions> {
    let user = claude_config_dir(paths).join("CLAUDE.md");
    let mut loaded = Vec::new();
    for mut file in startup_instructions(sources) {
        // A missing or unreadable import compares as empty text but is still watched.
        let mut imports = claude_loaded_paths(&file.path, &file.text, &paths.home)
            .into_values()
            .map(|import| LoadedInstructions {
                display: display_path(&import, paths, directory),
                text: fs::read_to_string(&import).unwrap_or_default(),
                identity: file_identity(&import),
                path: import,
                fix: None,
                setting_fix: None,
                parts: Vec::new(),
            })
            .filter(|import| import.identity != file.identity)
            .collect::<Vec<_>>();
        imports.sort_by(|left, right| left.path.cmp(&right.path));
        if file.path == user && claude_user_md_is_symlink(&user) {
            file.identity = FileIdentity::Path(user.clone());
        }
        loaded.push(file);
        loaded.append(&mut imports);
    }
    loaded
}

fn claude_loaded_paths(path: &Path, content: &str, home: &Path) -> HashMap<PathBuf, PathBuf> {
    let mut loaded = HashMap::new();
    if let Ok(canonical) = fs::canonicalize(path) {
        loaded.insert(canonical, path.to_owned());
    }
    let mut hop = claude_imports(content, path.parent().unwrap_or(Path::new(".")), home);
    // Claude expands imports up to four hops deep.
    for _ in 0..4 {
        let mut next = Vec::new();
        for import in hop {
            let parent = import.parent().unwrap_or(Path::new("."));
            // A first Project apply can import an AGENTS.md that does not exist yet.
            let canonical = if import.exists() {
                fs::canonicalize(&import)
            } else {
                fs::canonicalize(parent).map(|parent| parent.join(import.file_name().unwrap()))
            };
            if let Ok(canonical) = canonical {
                let first = !loaded.contains_key(&canonical);
                // Preserve an AGENTS.md alias even if another import reached its target first.
                if first || claude_filename_matches(&import, "AGENTS.md") {
                    loaded.insert(canonical, import.clone());
                }
                if first {
                    let content = fs::read_to_string(&import).unwrap_or_default();
                    next.extend(claude_imports(&content, parent, home));
                }
            }
        }
        hop = next;
    }
    loaded
}

fn claude_imports(content: &str, parent: &Path, home: &Path) -> Vec<PathBuf> {
    let mut imports = markdown_without_code(content)
        .split_whitespace()
        .filter_map(|word| word.strip_prefix('@'))
        .map(|word| word.trim_start_matches(['\'', '"', '(', '[', '{']))
        .map(|word| word.trim_end_matches(['\'', '"', ')', ']', '}', ',', ';', ':', '.', '!', '?']))
        .filter(|word| !word.is_empty())
        .filter(|word| {
            Path::new(word)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        })
        .map(|word| {
            if let Some(relative) = word.strip_prefix("~/") {
                home.join(relative)
            } else {
                let path = Path::new(word);
                if path.is_absolute() {
                    path.to_owned()
                } else {
                    parent.join(path)
                }
            }
        })
        .collect::<Vec<_>>();
    imports.sort();
    imports.dedup();
    imports
}

/// Content Claude scans for imports: code and block-level HTML comments are removed,
/// because Claude strips those comments before injecting the file.
fn markdown_without_code(content: &str) -> String {
    let mut output = String::with_capacity(content.len());
    let mut fence: Option<(char, usize)> = None;
    let mut in_comment = false;
    for line in content.lines() {
        let mut line = line;
        if fence.is_none() && (in_comment || line.trim_start().starts_with("<!--")) {
            let Some(end) = line.find("-->") else {
                in_comment = true;
                output.push('\n');
                continue;
            };
            in_comment = false;
            line = &line[end + 3..];
        }
        let trimmed = line.trim_start();
        let marker = trimmed
            .chars()
            .next()
            .filter(|character| matches!(character, '`' | '~'));
        let marker_len = marker.map_or(0, |marker| {
            trimmed
                .chars()
                .take_while(|character| *character == marker)
                .count()
        });
        if let Some((open_marker, open_len)) = fence {
            if marker == Some(open_marker) && marker_len >= open_len {
                fence = None;
            }
            output.push('\n');
            continue;
        }
        if marker_len >= 3 {
            fence = marker.map(|marker| (marker, marker_len));
            output.push('\n');
            continue;
        }

        let mut remainder = line;
        while let Some(start) = remainder.find('`') {
            output.push_str(&remainder[..start]);
            let ticks = remainder[start..]
                .chars()
                .take_while(|character| *character == '`')
                .count();
            let delimiter = "`".repeat(ticks);
            let after_open = &remainder[start + ticks..];
            let Some(end) = after_open.find(&delimiter) else {
                output.push_str(&remainder[start..]);
                remainder = "";
                break;
            };
            output.push(' ');
            remainder = &after_open[end + ticks..];
        }
        output.push_str(remainder);
        output.push('\n');
    }
    output
}

/// Claude's **Project instructions** setting, which decides whether `AGENTS.md` loads.
/// The built-in `agents-md` plugin stores it; disabling that plugin reads `CLAUDE.md` only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClaudeInstructionFiles {
    /// Default: `AGENTS.md` loads only when no CLAUDE file is on the launch path.
    ClaudeMdOrAgentsMd,
    ClaudeMdAndAgentsMd,
    ClaudeMd,
    /// Only managed instructions at launch; subfolder files and path-scoped rules still load.
    ManagedOnly,
}

fn claude_instruction_files(directory: &Path, paths: &Paths) -> ClaudeInstructionFiles {
    let settings = claude_settings_files(directory, paths)
        .into_iter()
        .filter_map(|path| {
            let value =
                serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&path).ok()?).ok()?;
            Some((path, value))
        })
        .collect::<Vec<_>>();
    // Claude Code 2.1.311 prefers the new ID within each settings file.
    let enabled = settings.iter().find_map(|(_, value)| {
        value
            .pointer("/enabledPlugins/cc-plugin-agents-md@builtin")
            .or_else(|| value.pointer("/enabledPlugins/agents-md@builtin"))?
            .as_bool()
    });
    if enabled == Some(false) {
        return ClaudeInstructionFiles::ClaudeMd;
    }
    // Claude ignores pluginConfigs in project and local settings.
    let user = claude_config_dir(paths).join("settings.json");
    let configured = settings
        .iter()
        .filter(|(path, _)| path.starts_with(&paths.claude_managed) || *path == user)
        .find_map(|(_, value)| {
            value
                .pointer("/pluginConfigs/cc-plugin-agents-md@builtin/options/instructionFiles")
                .or_else(|| {
                    value.pointer("/pluginConfigs/agents-md@builtin/options/instructionFiles")
                })?
                .as_str()
        });
    match configured {
        Some("claude-md-and-agents-md") => ClaudeInstructionFiles::ClaudeMdAndAgentsMd,
        Some("claude-md") => ClaudeInstructionFiles::ClaudeMd,
        Some("managed-only") => ClaudeInstructionFiles::ManagedOnly,
        _ => ClaudeInstructionFiles::ClaudeMdOrAgentsMd,
    }
}

/// Claude settings files that apply to a session launched in `directory`, highest precedence
/// first: managed drop-ins and file, local, project, then user. Project settings come from the
/// launch directory only. In a Git repository the local file lives at the main checkout's root
/// and wins over one an older Claude left in the launch directory; outside Git, or when the
/// repository root is the home directory, it stays beside the project settings.
pub(crate) fn claude_settings_files(directory: &Path, paths: &Paths) -> Vec<PathBuf> {
    let mut files = claude_managed_settings_files(&paths.claude_managed);
    files.extend(claude_local_settings_files(directory, paths));
    files.push(directory.join(".claude/settings.json"));
    files.push(claude_config_dir(paths).join("settings.json"));
    files.dedup();
    files
}

/// Claude's managed settings files in `managed`, highest precedence first: the
/// `managed-settings.d/*.json` drop-ins in reverse alphabetical order (Claude merges them
/// alphabetically, so later files win), then `managed-settings.json`. Hidden drop-ins are skipped.
pub(crate) fn claude_managed_settings_files(managed: &Path) -> Vec<PathBuf> {
    let mut files = fs::read_dir(managed.join("managed-settings.d"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && !path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        })
        .collect::<Vec<_>>();
    files.sort();
    files.reverse();
    files.push(managed.join("managed-settings.json"));
    files
}

/// Claude's local settings files for a launch in `directory`, highest precedence first: in a
/// Git repository whose root is not the home folder, the main checkout root's
/// `.claude/settings.local.json`, then the launch directory's, which an older Claude left there.
/// The two are one entry when they are the same path.
pub(crate) fn claude_local_settings_files(directory: &Path, paths: &Paths) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(root) = crate::git_worktree::worktree_root(directory)
        && fs::canonicalize(&root).ok() != fs::canonicalize(&paths.home).ok()
        && let Ok(main_checkout) = crate::git_worktree::main_worktree(&root)
    {
        files.push(main_checkout.join(".claude/settings.local.json"));
    }
    files.push(directory.join(".claude/settings.local.json"));
    files.dedup();
    files
}

/// Files that stop Claude's default `AGENTS.md` loading at their directory level.
const CLAUDE_MD_FILES: [&str; 3] = ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"];

/// The nearest unexcluded CLAUDE file on the launch path; user and managed CLAUDE.md do not count.
fn claude_md_on_path(
    directory: &Path,
    paths: &Paths,
    exclusions: &[(String, glob::Pattern, PathBuf)],
) -> Option<PathBuf> {
    let user = claude_config_dir(paths).join("CLAUDE.md");
    directory
        .ancestors()
        .flat_map(|ancestor| CLAUDE_MD_FILES.map(|name| ancestor.join(name)))
        .find(|path| {
            *path != user && regular_file(path) && claude_excluded_by(path, exclusions).is_none()
        })
}

fn has_claude_md(directory: &Path, exclusions: &[(String, glob::Pattern, PathBuf)]) -> bool {
    CLAUDE_MD_FILES.iter().any(|name| {
        let path = directory.join(name);
        regular_file(&path) && claude_excluded_by(&path, exclusions).is_none()
    })
}

/// Loaded `AGENTS.md` files a Claude write would displace under the default
/// **Project instructions** setting. An `AGENTS.md` that `content` imports, even one that
/// does not exist yet, is kept rather than displaced.
pub(crate) fn agents_md_displaced_by_claude(
    claude_path: &Path,
    content: &str,
    paths: &Paths,
) -> Vec<PathBuf> {
    let directory = claude_path.parent().unwrap();
    if claude_instruction_files(directory, paths) != ClaudeInstructionFiles::ClaudeMdOrAgentsMd
        || claude_excluded_by(claude_path, &claude_exclusion_patterns(directory, paths)).is_some()
    {
        return Vec::new();
    }
    let rendered = claude_loaded_paths(claude_path, content, &paths.home);
    let mut retained = rendered.keys().cloned().collect::<HashSet<_>>();
    let mut loaded = HashMap::new();
    for source in resolve_claude(directory, paths).sources {
        if is_claude_instruction_path(&source.path)
            && !is_rule_path(&source.path)
            && !matches!(
                source.state,
                SourceState::Excluded(_) | SourceState::Shadowed(_)
            )
        {
            let imports = claude_loaded_paths(&source.path, &source.content, &paths.home);
            loaded.extend(
                imports
                    .iter()
                    .filter(|(_, path)| claude_filename_matches(path, "AGENTS.md"))
                    .map(|(canonical, path)| (canonical.clone(), path.clone())),
            );
            if source.path != claude_path {
                retained.extend(imports.into_keys());
            }
        } else if source.state == SourceState::Startup
            && claude_filename_matches(&source.path, "AGENTS.md")
            && let Ok(canonical) = fs::canonicalize(&source.path)
        {
            loaded.insert(canonical, source.path);
        }
    }
    loaded.retain(|canonical, _| regular_file(canonical) && !retained.contains(canonical));
    let mut displaced = loaded.into_values().collect::<Vec<_>>();
    displaced.sort();
    displaced
}

/// The Codex home folder as Codex resolves it: an explicit `CODEX_HOME` canonicalized (a
/// symlink resolved), else `~/.codex` as spelled. Hook approval keys and plugin paths use this
/// spelling. `CODEX_HOME` applies only when `paths` describes the process's own home.
pub(crate) fn codex_home(paths: &Paths) -> PathBuf {
    let process_home = env::var_os("HOME").map(PathBuf::from);
    match env::var_os("CODEX_HOME").filter(|_| process_home.as_ref() == Some(&paths.home)) {
        Some(explicit) => {
            let explicit = PathBuf::from(explicit);
            fs::canonicalize(&explicit).unwrap_or(explicit)
        }
        None => paths.home.join(".codex"),
    }
}

fn resolve_codex(directory: &Path, paths: &Paths) -> Audit {
    let codex_home = codex_home(paths);
    let settings = codex_settings(&codex_home);
    let mut sources = Vec::new();

    push_priority_candidates(
        &mut sources,
        &[
            codex_home.join("AGENTS.override.md"),
            codex_home.join("AGENTS.md"),
        ],
        "user",
        true,
        None,
        paths,
        directory,
    );

    let root = settings.project_root(directory);
    let untrusted = codex_untrusted_project(&settings, directory);
    let mut remaining = settings.max_bytes;
    for ancestor in ancestors_from(root, directory) {
        let mut candidates = vec![
            ancestor.join("AGENTS.override.md"),
            ancestor.join("AGENTS.md"),
        ];
        candidates.extend(
            settings
                .fallback_names
                .iter()
                .map(|name| ancestor.join(name)),
        );
        let start = sources.len();
        let budget = remaining;
        push_priority_candidates(
            &mut sources,
            &candidates,
            &scope_for(&ancestor, directory),
            false,
            Some(&mut remaining),
            paths,
            directory,
        );
        if let Some(project) = &untrusted {
            remaining = budget;
            for source in &mut sources[start..] {
                source.state = SourceState::Excluded(format!(
                    "project {} is explicitly untrusted in {}",
                    project,
                    codex_home.join("config.toml").display()
                ));
            }
        }
    }

    let loaded = sources
        .iter()
        .filter(|source| {
            matches!(
                source.state,
                SourceState::Startup | SourceState::Truncated { .. }
            )
        })
        .count();
    let used = settings.max_bytes.saturating_sub(remaining);
    Audit {
        hooks: None,
        antigravity_plugins: None,
        compared_files: Vec::new(),
        watched_files: Vec::new(),
        watched_folders: Vec::new(),
        runtime: ContextRuntime::Codex,
        directory: directory.to_owned(),
        sources,
        warnings: settings.warning.into_iter().collect(),
        summary: format!(
            "{loaded} load at startup · {used}/{} project instruction bytes",
            settings.max_bytes,
        ),
    }
}

/// Claude rule frontmatter models complete delimiter headers and simple lists, not general YAML.
/// Unterminated rule frontmatter is ambiguous.
fn rule_frontmatter(content: &str) -> Result<Option<Vec<&str>>, &'static str> {
    let mut lines = content.lines();
    if lines.next() != Some("---") {
        return Ok(None);
    }
    let mut frontmatter = Vec::new();
    for line in lines {
        if line == "---" {
            return Ok(Some(frontmatter));
        }
        frontmatter.push(line);
    }
    Err("rule frontmatter has no closing --- delimiter")
}

fn frontmatter_list(frontmatter: &[&str], key: &str) -> Vec<String> {
    let Some(start) = frontmatter.iter().position(|line| {
        line.trim_start()
            .strip_prefix(key)
            .is_some_and(|value| value.starts_with(':'))
    }) else {
        return Vec::new();
    };
    let inline = frontmatter[start]
        .trim_start()
        .strip_prefix(key)
        .and_then(|value| value.strip_prefix(':'))
        .unwrap_or("")
        .trim();
    if !inline.is_empty() {
        return inline
            .trim_matches(['[', ']'])
            .split(',')
            .map(|value| value.trim().trim_matches(['\'', '"']).to_owned())
            .filter(|value| !value.is_empty())
            .collect();
    }
    frontmatter
        .iter()
        .skip(start + 1)
        .take_while(|line| line.trim_start().starts_with('-') || line.trim().is_empty())
        .filter_map(|line| line.trim().strip_prefix('-'))
        .map(|value| value.trim().trim_matches(['\'', '"']).to_owned())
        .filter(|value| !value.is_empty())
        .collect()
}

fn resolve_pi(directory: &Path, paths: &Paths) -> Audit {
    let mut sources = Vec::new();
    let global = pi_agent_dir(paths);
    push_priority_candidates(
        &mut sources,
        &PI_INSTRUCTION_CANDIDATES
            .iter()
            .map(|name| global.join(name))
            .collect::<Vec<_>>(),
        "user",
        false,
        None,
        paths,
        directory,
    );
    let shadowed = pi_shadowed_context_file(directory);
    for ancestor in ancestors_from_root(directory) {
        let start = sources.len();
        push_priority_candidates(
            &mut sources,
            &PI_INSTRUCTION_CANDIDATES
                .iter()
                .map(|name| ancestor.join(name))
                .collect::<Vec<_>>(),
            &scope_for(&ancestor, directory),
            false,
            None,
            paths,
            directory,
        );
        if let Some((main_file, worktree_file)) = &shadowed {
            for source in &mut sources[start..] {
                if matches!(
                    source.state,
                    SourceState::Startup | SourceState::SelectedEmpty
                ) && fs::canonicalize(&source.path).ok().as_ref() == Some(main_file)
                {
                    source.state = SourceState::Shadowed(worktree_file.clone());
                }
            }
        }
    }
    let mut seen = HashSet::new();
    sources.retain(|source| seen.insert(source.path.clone()));
    let loaded = sources
        .iter()
        .filter(|source| matches!(source.state, SourceState::Startup))
        .count();
    Audit {
        hooks: None,
        antigravity_plugins: None,
        compared_files: Vec::new(),
        watched_files: Vec::new(),
        watched_folders: Vec::new(),
        runtime: ContextRuntime::Pi,
        directory: directory.to_owned(),
        sources,
        warnings: Vec::new(),
        summary: format!("{loaded} load at startup"),
    }
}

#[derive(Debug)]
pub(crate) struct CodexSettings {
    root_markers: Vec<String>,
    pub(crate) fallback_names: Vec<String>,
    max_bytes: usize,
    warning: Option<String>,
    projects: std::collections::BTreeMap<String, CodexProjectSettings>,
}

impl CodexSettings {
    pub(crate) fn project_root<'a>(&self, directory: &'a Path) -> &'a Path {
        directory
            .ancestors()
            .find(|ancestor| {
                self.root_markers
                    .iter()
                    .any(|marker| ancestor.join(marker).exists())
            })
            .unwrap_or(directory)
    }
}

#[derive(Deserialize)]
struct RawCodexSettings {
    project_root_markers: Option<Vec<String>>,
    project_doc_fallback_filenames: Option<Vec<String>>,
    project_doc_max_bytes: Option<usize>,
    #[serde(default)]
    projects: std::collections::BTreeMap<String, CodexProjectSettings>,
}

#[derive(Debug, Deserialize)]
struct CodexProjectSettings {
    trust_level: Option<String>,
}

pub(crate) fn codex_settings(home: &Path) -> CodexSettings {
    let mut settings = CodexSettings {
        root_markers: vec![".git".into()],
        fallback_names: Vec::new(),
        max_bytes: 32 * 1024,
        warning: None,
        projects: Default::default(),
    };
    let path = home.join("config.toml");
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return settings,
        Err(error) => {
            settings.warning = Some(format!("cannot read {}: {error}", path.display()));
            return settings;
        }
    };
    let value = match toml::from_str::<RawCodexSettings>(&source) {
        Ok(value) => value,
        Err(error) => {
            settings.warning = Some(format!("invalid {}: {error}", path.display()));
            return settings;
        }
    };
    if let Some(markers) = value.project_root_markers {
        settings.root_markers = markers;
    }
    if let Some(names) = value.project_doc_fallback_filenames {
        let mut seen = HashSet::from(["AGENTS.override.md".to_owned(), "AGENTS.md".to_owned()]);
        settings.fallback_names = names
            .into_iter()
            .filter(|name| {
                if name.is_empty()
                    || matches!(name.as_str(), "." | "..")
                    || name.contains(['/', '\0'])
                    || cfg!(windows) && name.contains(['\\', ':'])
                {
                    return false;
                }
                seen.insert(name.clone())
            })
            .collect();
    }
    if let Some(value) = value.project_doc_max_bytes {
        settings.max_bytes = value;
    }
    settings.projects = value.projects;
    settings
}

fn codex_untrusted_project(settings: &CodexSettings, directory: &Path) -> Option<String> {
    let normalize = |path: &Path| {
        let key = path.to_string_lossy().into_owned();
        if cfg!(windows) {
            key.to_ascii_lowercase()
        } else {
            key
        }
    };
    for path in std::iter::once(directory.to_owned()).chain(codex_trust_root(directory)) {
        for key in fs::canonicalize(&path)
            .ok()
            .iter()
            .chain(std::iter::once(&path))
            .map(|path| normalize(path))
        {
            let matched = settings.projects.get_key_value(&key).or_else(|| {
                settings
                    .projects
                    .iter()
                    .find(|(candidate, _)| normalize(Path::new(candidate)) == key)
            });
            if let Some((key, project)) = matched {
                return (project.trust_level.as_deref() == Some("untrusted")).then(|| key.clone());
            }
        }
    }
    None
}

// Codex checks the launch directory first, then a verified main-checkout trust key.
fn codex_trust_root(directory: &Path) -> Option<PathBuf> {
    codex_checkout_roots(directory).map(|(_, repository)| repository)
}

/// The Git checkout holding `directory` and its repository root, as Codex verifies them: the
/// same folder twice for a regular checkout, or a linked worktree and its main checkout. Codex
/// reads a linked worktree's project hooks from the main checkout.
pub(crate) fn codex_checkout_roots(directory: &Path) -> Option<(PathBuf, PathBuf)> {
    let root = directory.ancestors().find(|ancestor| {
        let git = ancestor.join(".git");
        git.exists() && (!git.is_dir() || git.join("HEAD").exists())
    })?;
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some((root.to_owned(), root.to_owned()));
    }
    let git_dir = codex_gitdir_target(&dot_git)?;
    let metadata = fs::symlink_metadata(&git_dir).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let canonical = fs::canonicalize(&git_dir).ok()?;
    let worktrees = canonical.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    let common = worktrees.parent()?;
    let registered = canonical.join(codex_git_metadata(&canonical.join("gitdir"))?.trim());
    if registered.file_name()? != ".git"
        || fs::canonicalize(registered.parent()?).ok()? != fs::canonicalize(root).ok()?
        || fs::canonicalize(
            canonical.join(codex_git_metadata(&canonical.join("commondir"))?.trim()),
        )
        .ok()?
            != common
    {
        return None;
    }
    let main = git_dir.parent()?.parent()?.parent()?;
    let main_dot_git = main.join(".git");
    let main_git_dir = if main_dot_git.is_dir() {
        main_dot_git
    } else {
        codex_gitdir_target(&main_dot_git)?
    };
    (fs::canonicalize(main_git_dir).ok()? == common).then(|| (root.to_owned(), main.to_owned()))
}

fn codex_git_metadata(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    (text.len() <= 64 * 1024 && !text.trim().is_empty()).then_some(text)
}

fn codex_gitdir_target(path: &Path) -> Option<PathBuf> {
    let text = codex_git_metadata(path)?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    // Normalize relative metadata paths without resolving aliases used as trust keys.
    let mut resolved = PathBuf::new();
    for component in path.parent()?.join(target).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            component => resolved.push(component),
        }
    }
    Some(resolved)
}

fn pi_shadowed_context_file(directory: &Path) -> Option<(PathBuf, PathBuf)> {
    let root = directory
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())?;
    let dot_git = root.join(".git");
    let common = if dot_git.is_dir() {
        dot_git
    } else {
        let text = fs::read_to_string(dot_git).ok()?;
        let git_dir = root.join(text.trim().strip_prefix("gitdir: ")?.trim());
        if !git_dir.join("HEAD").exists() {
            return None;
        }
        let commondir = git_dir.join("commondir");
        if commondir.exists() {
            git_dir.join(fs::read_to_string(commondir).ok()?.trim())
        } else {
            git_dir
        }
    };
    let common = fs::canonicalize(common).ok()?;
    let root = fs::canonicalize(root).ok()?;
    let main = common.parent()?;
    if root == main
        || !root.starts_with(main)
        || fs::canonicalize(main.join(".git")).ok()? != common
    {
        return None;
    }
    let selected = PI_INSTRUCTION_CANDIDATES
        .iter()
        .map(|name| root.join(name))
        .find(|path| regular_file(path) && fs::read(path).is_ok())?;
    Some((main.join(selected.file_name()?), selected))
}

fn priority_same_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        match (fs::metadata(left), fs::metadata(right)) {
            (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }
}

fn push_priority_candidates(
    sources: &mut Vec<ContextSource>,
    candidates: &[PathBuf],
    scope: &str,
    skip_empty: bool,
    mut remaining: Option<&mut usize>,
    paths: &Paths,
    directory: &Path,
) {
    let mut existing: Vec<PathBuf> = Vec::new();
    for path in candidates.iter().filter(|path| regular_file(path)) {
        if !existing.iter().any(|other| priority_same_file(path, other)) {
            existing.push(path.clone());
        }
    }
    let winner = existing
        .iter()
        .find(|path| {
            if skip_empty {
                fs::read(path).is_ok_and(|bytes| !String::from_utf8_lossy(&bytes).trim().is_empty())
            } else if remaining.is_none() {
                // Pi tries the next candidate when reading a file fails.
                fs::read(path).is_ok()
            } else {
                true
            }
        })
        .cloned();
    for path in &existing {
        let bytes = fs::read(path);
        let state = match bytes {
            Err(error) => SourceState::Unreadable(error.to_string()),
            Ok(bytes) if winner.as_ref() == Some(path) => {
                if let Some(remaining) = remaining.as_deref_mut() {
                    if *remaining == 0 {
                        SourceState::Excluded("project instruction byte budget exhausted".into())
                    } else {
                        let included = bytes.len().min(*remaining);
                        if String::from_utf8_lossy(&bytes[..included])
                            .trim()
                            .is_empty()
                        {
                            SourceState::SelectedEmpty
                        } else {
                            *remaining -= included;
                            if included < bytes.len() {
                                SourceState::Truncated {
                                    included,
                                    total: bytes.len(),
                                }
                            } else {
                                SourceState::Startup
                            }
                        }
                    }
                } else if bytes.is_empty() {
                    SourceState::SelectedEmpty
                } else {
                    SourceState::Startup
                }
            }
            Ok(bytes) if skip_empty && String::from_utf8_lossy(&bytes).trim().is_empty() => {
                SourceState::Empty
            }
            Ok(_) => SourceState::Shadowed(winner.clone().unwrap_or_default()),
        };
        push_source(
            sources,
            path,
            scope,
            SourceGroup::Startup,
            state,
            paths,
            directory,
        );
    }
}

fn push_rules(
    sources: &mut Vec<ContextSource>,
    seen: &mut HashSet<PathBuf>,
    root: &Path,
    scope: &str,
    paths: &Paths,
    directory: &Path,
) {
    if !root.is_dir() {
        return;
    }
    let mut rules = WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "md")
        })
        .map(DirEntry::into_path)
        .collect::<Vec<_>>();
    rules.sort();
    for rule in rules {
        let content = fs::read_to_string(&rule).unwrap_or_default();
        let state = claude_rule_state(&content, SourceState::Startup);
        push_with_state(sources, seen, &rule, scope, state, paths, directory);
    }
}

pub(crate) fn claude_config_dir(paths: &Paths) -> PathBuf {
    runtime_config_dir(paths, "CLAUDE_CONFIG_DIR", ".claude")
}

pub(crate) fn pi_agent_dir(paths: &Paths) -> PathBuf {
    runtime_config_dir(paths, "PI_CODING_AGENT_DIR", ".pi/agent")
}

/// Claude's global config file, which holds folder trust: `$CLAUDE_CONFIG_DIR/.claude.json`
/// whenever the variable is set, even to `~/.claude`, else `~/.claude.json`.
pub(crate) fn claude_global_config_file(paths: &Paths) -> PathBuf {
    runtime_config_override(paths, "CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| paths.home.clone())
        .join(".claude.json")
}

fn runtime_config_dir(paths: &Paths, variable: &str, default: &str) -> PathBuf {
    runtime_config_override(paths, variable).unwrap_or_else(|| paths.home.join(default))
}

/// The directory a non-empty `variable` names, read only when `paths` is this process's home.
fn runtime_config_override(paths: &Paths, variable: &str) -> Option<PathBuf> {
    let process_home = env::var_os("HOME").map(PathBuf::from);
    (process_home.as_ref() == Some(&paths.home))
        .then(|| env::var_os(variable))
        .flatten()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|path| {
            path.strip_prefix("~")
                .map_or(path.clone(), |relative| paths.home.join(relative))
        })
}

fn rule_paths(content: &str) -> Result<Vec<String>, &'static str> {
    Ok(rule_frontmatter(content)?
        .map(|header| frontmatter_list(&header, "paths"))
        .unwrap_or_default())
}

fn claude_rule_state(content: &str, unconditional: SourceState) -> SourceState {
    match rule_paths(content) {
        Err(reason) => SourceState::Ambiguous(reason.into()),
        Ok(patterns) if patterns.is_empty() => unconditional,
        Ok(patterns) => {
            SourceState::Conditional(format!("declares paths: {}", patterns.join(", ")))
        }
    }
}

fn push_loaded(
    sources: &mut Vec<ContextSource>,
    seen: &mut HashSet<PathBuf>,
    path: &Path,
    scope: &str,
    paths: &Paths,
    directory: &Path,
) {
    if regular_file(path) {
        push_with_state(
            sources,
            seen,
            path,
            scope,
            SourceState::Startup,
            paths,
            directory,
        );
    }
}

fn push_with_state(
    sources: &mut Vec<ContextSource>,
    seen: &mut HashSet<PathBuf>,
    path: &Path,
    scope: &str,
    state: SourceState,
    paths: &Paths,
    directory: &Path,
) {
    if seen.insert(path.to_owned()) {
        let group = source_group(&state);
        push_source(sources, path, scope, group, state, paths, directory);
    }
}

const fn source_group(state: &SourceState) -> SourceGroup {
    match state {
        SourceState::Conditional(_) | SourceState::Relevant(_) => SourceGroup::PathFiltered,
        SourceState::Nested(_) => SourceGroup::Nested,
        _ => SourceGroup::Startup,
    }
}

fn push_source(
    sources: &mut Vec<ContextSource>,
    path: &Path,
    scope: &str,
    group: SourceGroup,
    mut state: SourceState,
    paths: &Paths,
    directory: &Path,
) {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            state = SourceState::Unreadable(error.to_string());
            String::new()
        }
    };
    sources.push(ContextSource {
        path: path.to_owned(),
        display: display_path(path, paths, directory),
        scope: scope.into(),
        group,
        state,
        content: content.into(),
        imports: Vec::new(),
        managed: None,
    });
}

fn annotate_managed(audit: &mut Audit, global: &GlobalConfig) {
    let Some(active) = deploy::active_profile(global).ok().flatten() else {
        return;
    };
    let views = deploy::inspect(global, &active).ok();
    let Ok(targets) = global.profile_target_names(&active) else {
        return;
    };
    for target in targets {
        let Ok(path) = global.target_path(target) else {
            continue;
        };
        let status = views.as_ref().and_then(|views| {
            views
                .iter()
                .find(|view| view.id == target)
                .map(|view| view.status.label().to_owned())
        });
        for source in &mut audit.sources {
            if source.path == path {
                source.managed = Some(ManagedSource {
                    target: target.to_owned(),
                    profile: Some(active.clone()),
                    status: status.clone(),
                });
            }
        }
    }
}

fn sort_sources(sources: &mut [ContextSource]) {
    sources.sort_by_key(|source| match source.group {
        SourceGroup::Startup => 0,
        SourceGroup::PathFiltered => 1,
        SourceGroup::Nested => 2,
    });
}

fn regular_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

pub(crate) fn is_rule_path(path: &Path) -> bool {
    let components = path.components().collect::<Vec<_>>();
    components
        .windows(2)
        .any(|pair| pair[0].as_os_str() == ".claude" && pair[1].as_os_str() == "rules")
}

fn is_claude_instruction_path(path: &Path) -> bool {
    ["CLAUDE.md", "CLAUDE.local.md"]
        .iter()
        .any(|name| claude_filename_matches(path, name))
        || is_rule_path(path)
}

pub(crate) fn claude_filename_matches(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|file_name| {
        if file_name == name {
            return true;
        }
        if !file_name.eq_ignore_ascii_case(name) {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            // Compare directory entries so a separate symlink alias does not count.
            match (
                fs::symlink_metadata(path),
                fs::symlink_metadata(path.with_file_name(name)),
            ) {
                (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            priority_same_file(path, &path.with_file_name(name))
        }
    })
}

fn ancestors_from_root(path: &Path) -> Vec<PathBuf> {
    let mut ancestors = path.ancestors().map(Path::to_owned).collect::<Vec<_>>();
    ancestors.reverse();
    ancestors
}

fn ancestors_from(root: &Path, directory: &Path) -> Vec<PathBuf> {
    ancestors_from_root(directory)
        .into_iter()
        .skip_while(|ancestor| ancestor != root)
        .collect()
}

fn scope_for(path: &Path, directory: &Path) -> String {
    if path == directory {
        "launch directory".into()
    } else {
        "project ancestor".into()
    }
}

pub(crate) fn display_path(path: &Path, paths: &Paths, directory: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(directory) {
        if relative.as_os_str().is_empty() {
            return ".".into();
        }
        return format!("./{}", relative.display());
    }
    if let Ok(relative) = path.strip_prefix(&paths.home) {
        if relative.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~/{}", relative.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn paths(home: &Path) -> Paths {
        Paths::for_home(home)
    }

    #[test]
    fn claude_separates_startup_and_conditional_sources() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let cwd = root.join("app");
        fs::create_dir_all(cwd.join("tests")).unwrap();
        fs::create_dir_all(cwd.join(".claude/rules")).unwrap();
        // Claude loads a file of exactly 4 MiB and skips a larger one.
        let limit = CLAUDE_MAX_INSTRUCTION_BYTES as usize;
        fs::write(root.join("CLAUDE.md"), "r".repeat(limit + 1)).unwrap();
        fs::write(cwd.join("CLAUDE.md"), "a".repeat(limit)).unwrap();
        fs::write(cwd.join("tests/CLAUDE.md"), "tests").unwrap();
        fs::write(
            cwd.join(".claude/rules/testing.md"),
            "---\npaths:\n  - 'tests/**'\n---\nTest rules\n",
        )
        .unwrap();

        let mut audit = Audit::resolve(ContextRuntime::Claude, &cwd, &paths(temp.path()), None);
        assert!(audit.sources.iter().any(|source| {
            source.path == cwd.join("CLAUDE.md") && matches!(source.state, SourceState::Startup)
        }));
        assert!(audit.sources.iter().any(|source| {
            source.path == root.join("CLAUDE.md")
                && matches!(source.state, SourceState::Excluded(_))
        }));
        assert!(
            audit
                .sources
                .iter()
                .all(|source| source.path != cwd.join("tests/CLAUDE.md"))
        );

        let seen = audit
            .sources
            .iter()
            .map(|source| source.path.clone())
            .collect();
        let scan = scan_claude_descendants(&cwd, &paths(temp.path()), seen);
        audit.add_claude_scan(scan, &paths(temp.path()), None);
        assert!(audit.sources.iter().any(|source| {
            source.path == cwd.join("tests/CLAUDE.md") && source.group == SourceGroup::Nested
        }));
        assert!(audit.sources.iter().any(|source| {
            source.path == cwd.join(".claude/rules/testing.md")
                && source.group == SourceGroup::PathFiltered
        }));
    }

    #[test]
    fn claude_reads_agents_md_only_without_claude_md_on_the_launch_path() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let root = temp.path().join("repo");
        let cwd = root.join("app");
        fs::create_dir_all(cwd.join("lib")).unwrap();
        fs::create_dir_all(cwd.join("docs")).unwrap();
        fs::create_dir_all(cwd.join("sub")).unwrap();
        fs::create_dir_all(temp.path().join(".claude")).unwrap();
        fs::write(temp.path().join(".claude/CLAUDE.md"), "user").unwrap();
        // A subfolder CLAUDE.md loads on demand, so its import cannot hide a startup AGENTS.md.
        fs::write(cwd.join("sub/CLAUDE.md"), "@../AGENTS.md").unwrap();
        fs::write(root.join("AGENTS.md"), "root agents").unwrap();
        fs::write(cwd.join("AGENTS.md"), "app agents").unwrap();
        fs::write(cwd.join("lib/AGENTS.md"), "lib agents").unwrap();
        fs::write(cwd.join("docs/AGENTS.md"), "docs agents").unwrap();
        fs::write(cwd.join("docs/CLAUDE.md"), "docs claude").unwrap();
        let state = |audit: &Audit, path: &Path| {
            audit
                .sources
                .iter()
                .find(|source| source.path == path)
                .map(|source| source.state.clone())
        };

        let mut audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        let seen = audit
            .sources
            .iter()
            .map(|source| source.path.clone())
            .collect();
        audit.add_claude_scan(scan_claude_descendants(&cwd, &home, seen), &home, None);
        assert_eq!(
            state(&audit, &root.join("AGENTS.md")),
            Some(SourceState::Startup)
        );
        assert_eq!(
            state(&audit, &cwd.join("AGENTS.md")),
            Some(SourceState::Startup)
        );
        assert!(matches!(
            state(&audit, &cwd.join("lib/AGENTS.md")),
            Some(SourceState::Nested(_))
        ));
        assert_eq!(state(&audit, &cwd.join("docs/AGENTS.md")), None);
        assert_eq!(
            agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "claude", &home),
            [root.join("AGENTS.md"), cwd.join("AGENTS.md")]
        );
        fs::write(cwd.join("docs/shared.md"), "@../AGENTS.md").unwrap();
        fs::write(cwd.join("docs/second.md"), "@shared.md").unwrap();
        fs::write(cwd.join("docs/third.md"), "@second.md").unwrap();
        fs::write(cwd.join("docs/fourth.md"), "@third.md").unwrap();
        for content in [
            "@AGENTS.md",
            "@./AGENTS.md",
            "@../app/AGENTS.md",
            "@docs/shared.md",
            "@docs/third.md",
        ] {
            assert_eq!(
                agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), content, &home),
                [root.join("AGENTS.md")]
            );
        }
        assert_eq!(
            agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "@../AGENTS.md", &home),
            [cwd.join("AGENTS.md")]
        );
        assert!(
            agents_md_displaced_by_claude(
                &cwd.join("CLAUDE.md"),
                "@AGENTS.md\n@../AGENTS.md",
                &home
            )
            .is_empty()
        );
        assert_eq!(
            agents_md_displaced_by_claude(
                &cwd.join("CLAUDE.md"),
                "`@AGENTS.md`\n<!-- @../AGENTS.md -->\n@docs/fourth.md",
                &home
            ),
            [root.join("AGENTS.md"), cwd.join("AGENTS.md")]
        );

        // Any CLAUDE file on the launch path turns AGENTS.md off, including descendants.
        fs::write(root.join("CLAUDE.local.md"), "local").unwrap();
        let mut audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        let seen = audit
            .sources
            .iter()
            .map(|source| source.path.clone())
            .collect();
        audit.add_claude_scan(scan_claude_descendants(&cwd, &home, seen), &home, None);
        assert_eq!(
            state(&audit, &cwd.join("AGENTS.md")),
            Some(SourceState::Shadowed(root.join("CLAUDE.local.md")))
        );
        assert_eq!(state(&audit, &cwd.join("lib/AGENTS.md")), None);
        assert!(agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "claude", &home).is_empty());

        // An AGENTS.md that a CLAUDE.md imports is read once, through the import.
        fs::write(cwd.join("CLAUDE.md"), "@AGENTS.md\n").unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        assert_eq!(state(&audit, &cwd.join("AGENTS.md")), None);
        assert!(audit.sources.iter().any(|source| {
            source.path == cwd.join("CLAUDE.md") && source.imports == [cwd.join("AGENTS.md")]
        }));
        assert_eq!(
            agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "claude", &home),
            [cwd.join("AGENTS.md")]
        );
        assert!(
            agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "@docs/shared.md", &home)
                .is_empty()
        );
        #[cfg(unix)]
        {
            fs::rename(cwd.join("AGENTS.md"), cwd.join("docs/agents-src.md")).unwrap();
            std::os::unix::fs::symlink("docs/agents-src.md", cwd.join("AGENTS.md")).unwrap();
            assert_eq!(
                agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "claude", &home),
                [cwd.join("AGENTS.md")]
            );
        }
        // Another startup Claude file keeps the imported instructions loaded.
        fs::write(root.join("CLAUDE.local.md"), "@app/AGENTS.md").unwrap();
        assert!(agents_md_displaced_by_claude(&cwd.join("CLAUDE.md"), "claude", &home).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn claude_loads_a_user_claude_md_symlinked_to_home_agents_md_twice() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let cwd = temp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(temp.path().join(".claude")).unwrap();
        let user = temp.path().join(".claude/CLAUDE.md");
        let agents = temp.path().join(".claude/AGENTS.md");
        fs::write(&agents, "shared").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", &user).unwrap();
        let startup = |audit: &Audit| {
            audit
                .sources
                .iter()
                .filter(|source| source.state == SourceState::Startup)
                .map(|source| source.path.clone())
                .collect::<Vec<_>>()
        };

        // Under home, Claude reads the user file and the ancestor .claude/AGENTS.md separately.
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        assert_eq!(startup(&audit), [user.clone(), agents.clone()]);
        assert_eq!(audit.warnings.len(), 1);

        // Both linked to a third file still load twice.
        let shared = temp.path().join("shared.md");
        fs::rename(&agents, &shared).unwrap();
        std::os::unix::fs::symlink(&shared, &agents).unwrap();
        fs::remove_file(&user).unwrap();
        std::os::unix::fs::symlink(&shared, &user).unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        assert_eq!(startup(&audit), [user.clone(), agents.clone()]);
        assert_eq!(audit.warnings.len(), 1);

        // An import instead of a symlink loads the AGENTS.md once.
        fs::remove_file(&user).unwrap();
        fs::write(&user, "@AGENTS.md").unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        assert_eq!(startup(&audit), std::slice::from_ref(&user));
        assert!(audit.warnings.is_empty());

        // A regular user file is read once even when a project AGENTS.md links to it.
        fs::remove_file(&agents).unwrap();
        fs::write(&user, "user").unwrap();
        let project_agents = cwd.join("AGENTS.md");
        std::os::unix::fs::symlink(&user, &project_agents).unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        assert_eq!(startup(&audit), [user]);
        assert!(audit.warnings.is_empty());
    }

    #[test]
    fn claude_warns_about_duplicate_instructions_but_not_imports() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let cwd = temp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let user = temp.path().join(".claude/CLAUDE.md");
        let agents = temp.path().join(".claude/AGENTS.md");
        let paragraph = "Every agent keeps this one shared rule in its instructions.";
        fs::create_dir_all(temp.path().join(".claude")).unwrap();
        fs::write(&agents, format!("# Agents\n\n{paragraph}\n")).unwrap();
        let duplicates = |audit: &Audit| {
            audit
                .warnings
                .iter()
                .filter(|warning| warning.starts_with("Duplicate instructions:"))
                .cloned()
                .collect::<Vec<_>>()
        };

        // Identical regular files: the user CLAUDE.md and home's .claude/AGENTS.md both load.
        fs::copy(&agents, &user).unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        let warnings = duplicates(&audit);
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(warnings[0].contains("~/.claude/CLAUDE.md"));
        assert!(warnings[0].contains("~/.claude/AGENTS.md"));
        // The same-folder pair can import AGENTS.md instead of copying it.
        assert!(warnings[0].contains("@AGENTS.md"));

        // An import loads AGENTS.md once and is not a duplicate of its importer.
        fs::write(&user, format!("@AGENTS.md\n\n{paragraph} Claude only.\n")).unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        assert!(duplicates(&audit).is_empty(), "{:#?}", audit.warnings);

        // Imported text still counts once: a rule repeating it, under frontmatter Claude drops,
        // is a duplicate of the imported file.
        fs::create_dir_all(temp.path().join(".claude/rules")).unwrap();
        let rule = temp.path().join(".claude/rules/shared.md");
        fs::write(
            &rule,
            format!("---\ndescription: shared\n---\n# Agents\n\n{paragraph}\n"),
        )
        .unwrap();
        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        let warnings = duplicates(&audit);
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(warnings[0].contains("~/.claude/rules/shared.md"));
        assert!(warnings[0].contains("~/.claude/AGENTS.md"));
        assert!(!warnings[0].contains("~/.claude/CLAUDE.md"));
        assert!(warnings[0].contains("claudeMdExcludes"));
    }

    #[cfg(unix)]
    #[test]
    fn codex_and_pi_warn_when_the_same_instructions_load_twice() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let cwd = temp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let body =
            "# Shared\n\nA rule that both the home and project files repeat word for word.\n";
        fs::write(cwd.join("AGENTS.md"), body).unwrap();
        let codex = temp.path().join(".codex/AGENTS.md");
        let homes = [
            (ContextRuntime::Codex, codex.clone(), body.to_owned()),
            (
                ContextRuntime::Pi,
                temp.path().join(".pi/agent/AGENTS.md"),
                body.to_owned(),
            ),
        ];
        for (_, path, content) in &homes {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        for (runtime, path, _) in &homes {
            let audit = Audit::resolve(*runtime, &cwd, &home, None);
            assert_eq!(
                audit.warnings.len(),
                1,
                "{runtime:?}: {:#?}",
                audit.warnings
            );
            let home_display = display_path(path, &home, &cwd);
            assert!(
                audit.warnings[0].starts_with("Duplicate instructions:")
                    && audit.warnings[0].contains(&home_display)
                    && audit.warnings[0].contains("./AGENTS.md"),
                "{runtime:?}: {:#?}",
                audit.warnings
            );
        }

        // Two paths to one file, by symlink or hard link, load once and are not a duplicate.
        fs::remove_file(&codex).unwrap();
        std::os::unix::fs::symlink(cwd.join("AGENTS.md"), &codex).unwrap();
        let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &home, None);
        assert!(audit.warnings.is_empty(), "{:#?}", audit.warnings);
        fs::remove_file(&codex).unwrap();
        fs::hard_link(cwd.join("AGENTS.md"), &codex).unwrap();
        let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &home, None);
        assert!(audit.warnings.is_empty(), "{:#?}", audit.warnings);

        // Only the bytes Codex includes count: a budget that splits the first character of the
        // project file leaves nothing of it to repeat the global file.
        fs::remove_file(&codex).unwrap();
        let accented = format!("\u{e9}{body}");
        fs::write(&codex, &accented).unwrap();
        fs::write(cwd.join("AGENTS.md"), &accented).unwrap();
        fs::write(
            temp.path().join(".codex/config.toml"),
            "project_doc_max_bytes = 1\n",
        )
        .unwrap();
        let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &home, None);
        assert!(
            audit
                .sources
                .iter()
                .any(|source| source.path == cwd.join("AGENTS.md")
                    && source.state
                        == SourceState::Truncated {
                            included: 1,
                            total: accented.len()
                        }),
            "{:#?}",
            audit.sources
        );
        assert!(audit.warnings.is_empty(), "{:#?}", audit.warnings);
    }

    #[test]
    fn claude_project_instructions_setting_selects_agents_md() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let cwd = temp.path().join("repo");
        fs::create_dir_all(cwd.join(".claude/rules")).unwrap();
        fs::create_dir_all(cwd.join("child")).unwrap();
        fs::create_dir_all(cwd.join(".agents")).unwrap();
        fs::create_dir_all(temp.path().join(".claude")).unwrap();
        fs::write(cwd.join("CLAUDE.md"), "@bridge.md").unwrap();
        fs::write(cwd.join("bridge.md"), "@child/AGENTS.md").unwrap();
        fs::write(cwd.join("AGENTS.md"), "agents").unwrap();
        fs::write(cwd.join("child/AGENTS.md"), "child agents").unwrap();
        fs::write(cwd.join(".agents/AGENTS.md"), "not Claude").unwrap();
        fs::write(cwd.join(".claude/rules/always.md"), "always").unwrap();
        fs::write(
            cwd.join(".claude/rules/tests.md"),
            "---\npaths:\n  - 'tests/**'\n---\ntests\n",
        )
        .unwrap();
        let loaded = |home: &Paths| {
            let mut audit = Audit::resolve(ContextRuntime::Claude, &cwd, home, None);
            let seen = audit
                .sources
                .iter()
                .map(|source| source.path.clone())
                .collect();
            audit.add_claude_scan(scan_claude_descendants(&cwd, home, seen), home, None);
            audit
                .sources
                .into_iter()
                .filter(|source| {
                    matches!(
                        source.state,
                        SourceState::Startup | SourceState::Conditional(_) | SourceState::Nested(_)
                    )
                })
                .map(|source| source.path)
                .collect::<Vec<_>>()
        };
        let set = |file: &Path, value: &str| fs::write(file, value).unwrap();
        let user_settings = temp.path().join(".claude/settings.json");
        let instruction_files = |plugin: &str, value: &str| {
            format!(
                "{{\"pluginConfigs\":{{\"{plugin}\":{{\"options\":{{\"instructionFiles\":\"{value}\"}}}}}}}}"
            )
        };

        for plugin in ["agents-md@builtin", "cc-plugin-agents-md@builtin"] {
            set(
                &user_settings,
                &instruction_files(plugin, "claude-md-and-agents-md"),
            );
            let loaded = loaded(&home);
            assert!(loaded.contains(&cwd.join("CLAUDE.md")));
            assert!(loaded.contains(&cwd.join("AGENTS.md")));
            // The two-hop import already loads child/AGENTS.md; Claude never reads .agents/.
            assert!(!loaded.contains(&cwd.join("child/AGENTS.md")));
            assert!(!loaded.contains(&cwd.join(".agents/AGENTS.md")));
        }
        set(
            &user_settings,
            &serde_json::json!({
                "pluginConfigs": {
                    "agents-md@builtin": {"options": {"instructionFiles": "claude-md"}},
                    "cc-plugin-agents-md@builtin": {
                        "options": {"instructionFiles": "claude-md-and-agents-md"}
                    }
                }
            })
            .to_string(),
        );
        assert!(loaded(&home).contains(&cwd.join("AGENTS.md")));
        // An excluded importer loads nothing, so the imported file loads on its own.
        set(
            &user_settings,
            &format!(
                "{{\"claudeMdExcludes\":[{}],{}",
                serde_json::to_string(&cwd.join("CLAUDE.md")).unwrap(),
                &instruction_files("cc-plugin-agents-md@builtin", "claude-md-and-agents-md")[1..]
            ),
        );
        assert!(loaded(&home).contains(&cwd.join("child/AGENTS.md")));

        // Claude ignores pluginConfigs in project settings.
        set(&user_settings, "{}");
        set(
            &cwd.join(".claude/settings.json"),
            &instruction_files("cc-plugin-agents-md@builtin", "claude-md-and-agents-md"),
        );
        assert!(!loaded(&home).contains(&cwd.join("AGENTS.md")));

        set(
            &user_settings,
            &instruction_files("cc-plugin-agents-md@builtin", "managed-only"),
        );
        assert_eq!(loaded(&home), [cwd.join(".claude/rules/tests.md")]);

        // Disabling the built-in plugin reads CLAUDE.md files only.
        fs::remove_file(cwd.join("CLAUDE.md")).unwrap();
        set(&user_settings, "{}");
        assert!(loaded(&home).contains(&cwd.join("AGENTS.md")));
        let local_settings = cwd.join(".claude/settings.local.json");
        set(
            &local_settings,
            r#"{"enabledPlugins":{"agents-md@builtin":false}}"#,
        );
        assert!(!loaded(&home).contains(&cwd.join("AGENTS.md")));
        for enabled in [false, true] {
            set(
                &local_settings,
                &serde_json::json!({
                    "enabledPlugins": {
                        "agents-md@builtin": !enabled,
                        "cc-plugin-agents-md@builtin": enabled
                    }
                })
                .to_string(),
            );
            assert_eq!(loaded(&home).contains(&cwd.join("AGENTS.md")), enabled);
        }
    }

    #[test]
    fn claude_descendant_filenames_follow_filesystem_case_rules() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let cwd = temp.path().join("repo");
        fs::create_dir_all(temp.path().join(".claude")).unwrap();
        fs::write(
            temp.path().join(".claude/settings.json"),
            r#"{"pluginConfigs":{"cc-plugin-agents-md@builtin":{"options":{"instructionFiles":"claude-md-and-agents-md"}}}}"#,
        )
        .unwrap();
        fs::create_dir_all(cwd.join("canonical")).unwrap();
        fs::write(cwd.join("canonical/CLAUDE.md"), "canonical").unwrap();
        fs::write(cwd.join("shared.md"), "shared").unwrap();
        let variants = [
            "claude/claude.md",
            "local/ClAuDe.LoCaL.MD",
            "agents/aGeNtS.Md",
        ];
        for relative in variants {
            let path = cwd.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "@../shared.md").unwrap();
        }
        let case_insensitive = regular_file(&cwd.join("claude/CLAUDE.md"));
        #[cfg(unix)]
        let alias_names = ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            fs::create_dir(cwd.join("aliases")).unwrap();
            for name in alias_names {
                if !case_insensitive {
                    symlink("../shared.md", cwd.join("aliases").join(name)).unwrap();
                }
                symlink(
                    "../shared.md",
                    cwd.join("aliases").join(name.to_ascii_lowercase()),
                )
                .unwrap();
            }
        }
        let scan = scan_claude_descendants(&cwd, &home, HashSet::new());
        assert!(scan.sources.iter().any(|source| {
            source.path == cwd.join("canonical/CLAUDE.md")
                && matches!(source.state, SourceState::Nested(_))
        }));
        for relative in variants {
            let path = cwd.join(relative);
            let source = scan.sources.iter().find(|source| source.path == path);
            assert_eq!(source.is_some(), case_insensitive);
            if let Some(source) = source {
                assert!(matches!(source.state, SourceState::Nested(_)));
                assert_eq!(
                    source.imports,
                    [path.parent().unwrap().join("../shared.md")]
                );
            }
        }
        #[cfg(unix)]
        {
            let aliases = cwd.join("aliases");
            assert_eq!(
                scan.sources
                    .iter()
                    .filter(|source| source.path.parent() == Some(aliases.as_path()))
                    .count(),
                alias_names.len()
            );
            for name in alias_names {
                assert_eq!(
                    scan.sources
                        .iter()
                        .any(|source| source.path == aliases.join(name.to_ascii_lowercase())),
                    case_insensitive
                );
            }
        }

        // A differently cased CLAUDE file still imports a differently cased AGENTS.md once.
        fs::write(cwd.join("claude/claude.md"), "@../agents/aGeNtS.Md").unwrap();
        let mut audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
        audit.add_claude_scan(
            scan_claude_descendants(&cwd, &home, HashSet::new()),
            &home,
            None,
        );
        assert!(
            audit
                .sources
                .iter()
                .all(|source| source.path != cwd.join("agents/aGeNtS.Md"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn descendant_scan_ignores_unrelated_traversal_errors() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        fs::create_dir_all(cwd.join("nested")).unwrap();
        symlink("missing", cwd.join("unrelated")).unwrap();
        symlink("missing", cwd.join("nested/CLAUDE.md")).unwrap();

        let scan = scan_claude_descendants(&cwd, &paths(temp.path()), HashSet::new());

        assert!(!scan.unreadable.contains(&cwd.join("unrelated")));
        assert!(scan.unreadable.contains(&cwd.join("nested/CLAUDE.md")));
    }

    #[test]
    fn claude_user_file_does_not_create_a_home_level_ambiguity() {
        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        fs::create_dir_all(temp.path().join(".claude")).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        fs::write(temp.path().join(".claude/CLAUDE.md"), "user").unwrap();
        fs::write(temp.path().join("CLAUDE.md"), "home project").unwrap();

        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &paths(temp.path()), None);
        for source in audit.sources.iter().filter(|source| {
            source.path == temp.path().join(".claude/CLAUDE.md")
                || source.path == temp.path().join("CLAUDE.md")
        }) {
            assert!(matches!(source.state, SourceState::Startup));
        }
    }

    #[cfg(unix)]
    #[test]
    fn claude_follows_symlinked_rule_files_and_directories() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        let shared = temp.path().join("shared-rules");
        fs::create_dir_all(cwd.join(".claude/rules")).unwrap();
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("directory.md"), "directory rule").unwrap();
        fs::write(temp.path().join("file.md"), "file rule").unwrap();
        symlink(&shared, cwd.join(".claude/rules/shared")).unwrap();
        symlink(
            temp.path().join("file.md"),
            cwd.join(".claude/rules/file.md"),
        )
        .unwrap();
        // An exclusion glob can name a linked rule by its resolved target.
        fs::write(
            cwd.join(".claude/settings.json"),
            format!(
                "{{\"claudeMdExcludes\":[{}]}}",
                serde_json::to_string(&fs::canonicalize(&shared).unwrap().join("*.md")).unwrap()
            ),
        )
        .unwrap();

        let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &paths(temp.path()), None);
        let state = |path: &Path| {
            audit
                .sources
                .iter()
                .find(|source| source.path == path)
                .map(|source| source.state.clone())
        };
        assert_eq!(
            state(&cwd.join(".claude/rules/file.md")),
            Some(SourceState::Startup)
        );
        assert!(matches!(
            state(&cwd.join(".claude/rules/shared/directory.md")),
            Some(SourceState::Excluded(_))
        ));
    }

    #[test]
    fn claude_local_exclusion_is_visible_in_context() {
        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&cwd)
                .status()
                .unwrap()
                .success()
        );
        let instruction = cwd.join("CLAUDE.md");
        fs::write(&instruction, "project").unwrap();
        fs::write(
            cwd.join(".claude/settings.local.json"),
            format!(
                "{{\"claudeMdExcludes\":[{}]}}",
                serde_json::to_string(&instruction.display().to_string()).unwrap()
            ),
        )
        .unwrap();

        // Project settings apply only from the launch directory; local settings from the root.
        let sub = cwd.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("CLAUDE.md"), "sub").unwrap();
        fs::write(
            cwd.join(".claude/settings.json"),
            format!(
                "{{\"claudeMdExcludes\":[{}]}}",
                serde_json::to_string(&sub.join("CLAUDE.md")).unwrap()
            ),
        )
        .unwrap();

        for directory in [&cwd, &sub] {
            let audit =
                Audit::resolve(ContextRuntime::Claude, directory, &paths(temp.path()), None);
            let source = audit
                .sources
                .iter()
                .find(|source| source.path == instruction)
                .unwrap();
            assert!(matches!(source.state, SourceState::Excluded(_)));
            assert!(
                source
                    .state
                    .reason(&paths(temp.path()), directory)
                    .unwrap()
                    .contains(".claude/settings.local.json")
            );
        }
        let audit = Audit::resolve(ContextRuntime::Claude, &sub, &paths(temp.path()), None);
        assert!(audit.sources.iter().any(|source| {
            source.path == sub.join("CLAUDE.md") && source.state == SourceState::Startup
        }));

        for name in CLAUDE_MD_FILES {
            let temp = TempDir::new().unwrap();
            let home = paths(temp.path());
            let cwd = temp.path().join("repo");
            let child = cwd.join("child");
            fs::create_dir_all(cwd.join(".claude")).unwrap();
            fs::create_dir_all(child.join(".claude")).unwrap();
            fs::create_dir_all(temp.path().join(".claude")).unwrap();
            for directory in [&cwd, &child] {
                fs::write(directory.join(name), "claude").unwrap();
                fs::write(directory.join("AGENTS.md"), "agents").unwrap();
            }
            fs::write(
                temp.path().join(".claude/settings.json"),
                serde_json::json!({"claudeMdExcludes": [cwd.join(name), child.join(name)]})
                    .to_string(),
            )
            .unwrap();
            let audit = Audit::resolve(ContextRuntime::Claude, &child, &home, None);
            for directory in [&cwd, &child] {
                assert!(audit.sources.iter().any(|source| {
                    source.path == directory.join(name)
                        && matches!(source.state, SourceState::Excluded(_))
                }));
                assert!(audit.sources.iter().any(|source| {
                    source.path == directory.join("AGENTS.md")
                        && source.state == SourceState::Startup
                }));
            }
            let scan = scan_claude_descendants(&cwd, &home, HashSet::new());
            assert!(scan.sources.iter().any(|source| {
                source.path == child.join("AGENTS.md")
                    && matches!(source.state, SourceState::Nested(_))
            }));
            assert!(agents_md_displaced_by_claude(&cwd.join(name), "claude", &home).is_empty());
            let replacement = if name == "CLAUDE.local.md" {
                "CLAUDE.md"
            } else {
                "CLAUDE.local.md"
            };
            assert_eq!(
                agents_md_displaced_by_claude(&cwd.join(replacement), "claude", &home),
                [cwd.join("AGENTS.md")]
            );

            if name == "CLAUDE.md" {
                fs::write(cwd.join("CLAUDE.local.md"), "local").unwrap();
                let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
                assert!(audit.sources.iter().any(|source| {
                    source.path == cwd.join("AGENTS.md")
                        && source.state == SourceState::Shadowed(cwd.join("CLAUDE.local.md"))
                }));
                fs::rename(cwd.join("CLAUDE.local.md"), child.join("CLAUDE.local.md")).unwrap();
                let scan = scan_claude_descendants(&cwd, &home, HashSet::new());
                assert!(
                    scan.sources
                        .iter()
                        .all(|source| source.path != child.join("AGENTS.md"))
                );
            }
        }
    }

    #[test]
    fn claude_exclusion_patterns_match_absolute_paths() {
        let temp = TempDir::new().unwrap();
        let home = paths(temp.path());
        let cwd = temp.path().join("repo");
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        let cwd = fs::canonicalize(cwd).unwrap();
        let instruction = cwd.join("CLAUDE.md");
        fs::write(&instruction, "project").unwrap();
        let case_insensitive = cwd.with_file_name("REPO").is_dir();
        for (pattern, excluded) in [
            ("CLAUDE.md".to_owned(), false),
            (
                instruction
                    .with_file_name("claude.md")
                    .display()
                    .to_string(),
                false,
            ),
            (
                cwd.with_file_name("REPO")
                    .join("CLAUDE.md")
                    .display()
                    .to_string(),
                case_insensitive,
            ),
        ] {
            fs::write(
                cwd.join(".claude/settings.local.json"),
                serde_json::json!({"claudeMdExcludes": [pattern]}).to_string(),
            )
            .unwrap();

            let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
            let source = audit
                .sources
                .iter()
                .find(|source| source.path == instruction)
                .unwrap();
            assert_eq!(matches!(source.state, SourceState::Excluded(_)), excluded);
        }
        fs::remove_file(instruction).unwrap();
        let settings = temp.path().join(".claude/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        for (relative, name) in [
            ("claude/claude.md", "CLAUDE.md"),
            ("local/ClAuDe.LoCaL.MD", "CLAUDE.local.md"),
            ("agents/aGeNtS.Md", "AGENTS.md"),
        ] {
            let instruction = cwd.join(relative);
            let parent = instruction.parent().unwrap();
            fs::create_dir_all(parent).unwrap();
            fs::write(&instruction, "nested").unwrap();
            let canonical = instruction.with_file_name(name);
            let case_insensitive = regular_file(&canonical);
            for (pattern, excluded) in [
                (instruction.display().to_string(), false),
                (
                    format!("**/{}", instruction.file_name().unwrap().to_string_lossy()),
                    false,
                ),
                (canonical.display().to_string(), true),
                (format!("**/{name}"), true),
            ] {
                fs::write(
                    &settings,
                    serde_json::json!({"claudeMdExcludes": [pattern]}).to_string(),
                )
                .unwrap();
                let startup = Audit::resolve(ContextRuntime::Claude, parent, &home, None);
                let scan = scan_claude_descendants(&cwd, &home, HashSet::new());
                for (sources, path) in [(startup.sources, &canonical), (scan.sources, &instruction)]
                {
                    let source = sources.iter().find(|source| source.path == *path);
                    assert_eq!(source.is_some(), case_insensitive);
                    if let Some(source) = source {
                        assert_eq!(
                            matches!(source.state, SourceState::Excluded(_)),
                            excluded,
                            "{pattern} against {}",
                            path.display()
                        );
                    }
                }
            }
        }

        let rule = cwd.join(".claude/rules/claude.md");
        fs::create_dir_all(rule.parent().unwrap()).unwrap();
        fs::write(&rule, "rule").unwrap();
        for (pattern, excluded) in [
            (rule.display().to_string(), true),
            ("**/CLAUDE.md".into(), false),
        ] {
            fs::write(
                &settings,
                serde_json::json!({"claudeMdExcludes": [pattern]}).to_string(),
            )
            .unwrap();
            let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
            let source = audit
                .sources
                .iter()
                .find(|source| source.path == rule)
                .unwrap();
            assert_eq!(matches!(source.state, SourceState::Excluded(_)), excluded);
        }
    }

    #[cfg(unix)]
    #[test]
    fn claude_exclusion_through_a_symlink_matches_the_resolved_source() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        let linked = temp.path().join("linked-repo");
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&cwd)
                .status()
                .unwrap()
                .success()
        );
        let instruction = cwd.join("CLAUDE.md");
        fs::write(&instruction, "project").unwrap();
        symlink(&cwd, &linked).unwrap();
        let linked_instruction = linked.join("CLAUDE.md");
        fs::write(
            cwd.join(".claude/settings.local.json"),
            format!(
                "{{\"claudeMdExcludes\":[{}]}}",
                serde_json::to_string(&linked_instruction.display().to_string()).unwrap()
            ),
        )
        .unwrap();

        for directory in [cwd.clone(), fs::canonicalize(&cwd).unwrap()] {
            let audit = Audit::resolve(
                ContextRuntime::Claude,
                &directory,
                &paths(temp.path()),
                None,
            );
            let source = audit
                .sources
                .iter()
                .find(|source| source.path == directory.join("CLAUDE.md"))
                .unwrap();
            assert!(matches!(source.state, SourceState::Excluded(_)));
        }

        for (relative, target_name, rule) in [
            ("CLAUDE.md", "CLAUDE.md", false),
            ("CLAUDE.local.md", "shared.md", false),
            ("AGENTS.md", "AGENTS.md", false),
            (".claude/rules/link.md", "rule.md", true),
        ] {
            let temp = TempDir::new().unwrap();
            let home = paths(temp.path());
            let cwd = temp.path().join("repo");
            let instruction = cwd.join(relative);
            fs::create_dir_all(instruction.parent().unwrap()).unwrap();
            fs::create_dir_all(temp.path().join("real")).unwrap();
            fs::create_dir_all(temp.path().join(".claude")).unwrap();
            let target = fs::canonicalize(temp.path().join("real"))
                .unwrap()
                .join(target_name);
            fs::write(&target, "shared").unwrap();
            symlink(&target, &instruction).unwrap();
            for (pattern, excluded) in [(&target, rule), (&instruction, true)] {
                fs::write(
                    temp.path().join(".claude/settings.json"),
                    serde_json::json!({"claudeMdExcludes": [pattern]}).to_string(),
                )
                .unwrap();
                let audit = Audit::resolve(ContextRuntime::Claude, &cwd, &home, None);
                let scan = scan_claude_descendants(temp.path(), &home, HashSet::new());
                for sources in [audit.sources, scan.sources] {
                    let source = sources
                        .iter()
                        .find(|source| source.path == instruction)
                        .unwrap();
                    assert_eq!(matches!(source.state, SourceState::Excluded(_)), excluded);
                }
            }
        }
    }

    #[test]
    fn codex_selects_empty_project_overrides_and_applies_the_project_budget() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let cwd = root.join("app/deeper");
        let home = temp.path().join(".codex");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(home.join("config.toml"), "project_doc_max_bytes = 5\n").unwrap();
        fs::write(root.join("AGENTS.md"), "123").unwrap();
        fs::write(root.join("app/AGENTS.md"), "456789").unwrap();
        fs::write(cwd.join("AGENTS.md"), "later").unwrap();
        fs::write(home.join("AGENTS.md"), "user instructions").unwrap();

        for empty in ["", " \n\t"] {
            fs::write(root.join("AGENTS.override.md"), empty).unwrap();
            fs::write(home.join("AGENTS.override.md"), empty).unwrap();
            let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &paths(temp.path()), None);
            let state = |path: PathBuf| {
                &audit
                    .sources
                    .iter()
                    .find(|source| source.path == path)
                    .unwrap()
                    .state
            };
            assert_eq!(state(home.join("AGENTS.md")), &SourceState::Startup);
            assert_eq!(state(home.join("AGENTS.override.md")), &SourceState::Empty);
            assert_eq!(
                state(root.join("AGENTS.override.md")),
                &SourceState::SelectedEmpty
            );
            assert_eq!(
                state(root.join("AGENTS.md")),
                &SourceState::Shadowed(root.join("AGENTS.override.md"))
            );
            assert_eq!(
                state(root.join("app/AGENTS.md")),
                &SourceState::Truncated {
                    included: 5,
                    total: 6
                }
            );
            assert!(matches!(
                state(cwd.join("AGENTS.md")),
                SourceState::Excluded(_)
            ));
            assert!(audit.summary.contains("2 load at startup"));
            assert!(audit.summary.contains("5/5"));
        }

        // A truncated whitespace-only prefix does not consume the project budget.
        fs::write(root.join("AGENTS.override.md"), "     ignored suffix").unwrap();
        let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &paths(temp.path()), None);
        assert!(
            audit
                .sources
                .iter()
                .any(|source| source.path == root.join("AGENTS.override.md")
                    && source.state == SourceState::SelectedEmpty)
        );
        assert!(
            audit
                .sources
                .iter()
                .any(|source| source.path == root.join("app/AGENTS.md")
                    && source.state
                        == SourceState::Truncated {
                            included: 5,
                            total: 6
                        })
        );
    }

    #[test]
    fn codex_honors_empty_markers_zero_budget_and_unique_fallback_filenames() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let cwd = root.join("app");
        let home = temp.path().join(".codex");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("AGENTS.md"), "abc").unwrap();
        fs::write(cwd.join("TEAM.md"), "def").unwrap();
        fs::write(home.join("AGENTS.md"), "global").unwrap();
        let fallbacks = r#"project_doc_fallback_filenames = ["AGENTS.md", "AGENTS.md", "", ".", "..", "../outside.md", "TEAM.md", "TEAM.md"]"#;
        for (config, root_present, expected_bytes) in [
            (
                format!("{fallbacks}\nproject_doc_max_bytes = 6"),
                true,
                "6/6",
            ),
            (
                format!("{fallbacks}\nproject_root_markers = []"),
                false,
                "3/32768",
            ),
            (
                format!("{fallbacks}\nproject_doc_max_bytes = 0"),
                true,
                "0/0",
            ),
        ] {
            fs::write(home.join("config.toml"), config).unwrap();
            let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &paths(temp.path()), None);
            assert!(audit.warnings.is_empty());
            assert_eq!(
                audit
                    .sources
                    .iter()
                    .filter(|source| source.path == root.join("AGENTS.md"))
                    .count(),
                usize::from(root_present)
            );
            assert_eq!(
                audit
                    .sources
                    .iter()
                    .filter(|source| source.path == cwd.join("TEAM.md"))
                    .count(),
                1
            );
            assert!(audit.summary.contains(expected_bytes));
            for source in &audit.sources {
                if expected_bytes == "0/0" && source.scope != "user" {
                    assert!(matches!(source.state, SourceState::Excluded(_)));
                } else {
                    assert_eq!(source.state, SourceState::Startup);
                }
            }
        }
        // An invalid fallback must never escape the directory to load another file.
        fs::write(root.join("outside.md"), "outside").unwrap();
        fs::write(home.join("config.toml"), "project_root_markers = []\nproject_doc_fallback_filenames = ['../outside.md', '', '.', '..']").unwrap();
        let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &paths(temp.path()), None);
        assert!(audit.sources.iter().all(|source| source.scope == "user"));
    }

    #[test]
    fn codex_trust_matches_launch_directory_before_main_worktree() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let cwd = root.join("app");
        let home = temp.path().join(".codex");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        crate::git_worktree::git(&root, &["init", "-q"]).unwrap();
        crate::git_worktree::git(
            &root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial",
            ],
        )
        .unwrap();
        fs::write(root.join("AGENTS.md"), "repo").unwrap();
        fs::write(cwd.join("AGENTS.md"), "app").unwrap();
        fs::write(home.join("AGENTS.md"), "global").unwrap();
        let worktree = temp.path().join("linked");
        crate::git_worktree::git(
            &root,
            &["worktree", "add", "--detach", worktree.to_str().unwrap()],
        )
        .unwrap();
        fs::write(worktree.join("AGENTS.md"), "worktree").unwrap();
        let root_key = toml::Value::String(fs::canonicalize(&root).unwrap().display().to_string());
        let cwd_key = toml::Value::String(fs::canonicalize(&cwd).unwrap().display().to_string());
        for launch in [&cwd, &worktree] {
            fs::write(
                home.join("config.toml"),
                format!("[projects.{root_key}]\ntrust_level = 'untrusted'\n"),
            )
            .unwrap();
            let audit = Audit::resolve(ContextRuntime::Codex, launch, &paths(temp.path()), None);
            assert!(audit.sources.iter().any(|source| source.scope != "user"));
            for source in &audit.sources {
                if source.scope == "user" {
                    assert_eq!(source.state, SourceState::Startup);
                } else {
                    assert!(
                        matches!(&source.state, SourceState::Excluded(reason) if reason.contains("untrusted") && reason.contains("config.toml"))
                    );
                }
            }
            assert!(audit.summary.contains("0/32768"));
        }
        for launch_config in ["trust_level = 'trusted'", ""] {
            fs::write(home.join("config.toml"), format!("[projects.{root_key}]\ntrust_level = 'untrusted'\n[projects.{cwd_key}]\n{launch_config}")).unwrap();
            let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &paths(temp.path()), None);
            assert!(
                audit
                    .sources
                    .iter()
                    .all(|source| source.state == SourceState::Startup)
            );
        }
        #[cfg(unix)]
        {
            let alias = temp.path().join("alias");
            std::os::unix::fs::symlink(&cwd, &alias).unwrap();
            let alias_key = toml::Value::String(alias.display().to_string());
            for canonical_entry in ["", "trust_level = 'trusted'"] {
                let config = if canonical_entry.is_empty() {
                    format!("[projects.{alias_key}]\ntrust_level = 'untrusted'")
                } else {
                    format!(
                        "[projects.{alias_key}]\ntrust_level = 'untrusted'\n[projects.{cwd_key}]\n{canonical_entry}"
                    )
                };
                fs::write(home.join("config.toml"), config).unwrap();
                let audit =
                    Audit::resolve(ContextRuntime::Codex, &alias, &paths(temp.path()), None);
                let source = audit
                    .sources
                    .iter()
                    .find(|source| source.path == alias.join("AGENTS.md"))
                    .unwrap();
                assert_eq!(
                    matches!(source.state, SourceState::Excluded(_)),
                    canonical_entry.is_empty()
                );
            }
        }
        // Arbitrary parent entries do not inherit outside a Git repository.
        let outside = temp.path().join("outside/nested");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("AGENTS.md"), "outside").unwrap();
        let parent_key = toml::Value::String(outside.parent().unwrap().display().to_string());
        fs::write(
            home.join("config.toml"),
            format!("[projects.{parent_key}]\ntrust_level = 'untrusted'"),
        )
        .unwrap();
        let audit = Audit::resolve(ContextRuntime::Codex, &outside, &paths(temp.path()), None);
        assert!(
            audit
                .sources
                .iter()
                .all(|source| source.state == SourceState::Startup)
        );
    }

    #[test]
    fn codex_reports_invalid_settings_as_warnings() {
        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        fs::create_dir_all(temp.path().join(".codex")).unwrap();
        fs::create_dir_all(cwd.join(".git")).unwrap();
        fs::write(temp.path().join(".codex/config.toml"), "invalid = [").unwrap();

        let audit = Audit::resolve(ContextRuntime::Codex, &cwd, &paths(temp.path()), None);
        assert!(!audit.warnings.is_empty());
        assert!(audit.warnings[0].contains("config.toml"));
    }

    #[test]
    fn claude_imports_preserve_relative_paths_and_ignore_code() {
        let parent = Path::new("/repo/docs");
        let home = Path::new("/home/test");
        let imports = claude_imports(
            "@./local.md @../shared.md `@inline.md`\n```md\n@fenced.md\n```\n~~~\n@also-fenced.md\n~~~\n<!-- @hidden.md -->\n<!--\n@multiline-hidden.md\n-->\n",
            parent,
            home,
        );

        assert_eq!(
            imports,
            [parent.join("../shared.md"), parent.join("./local.md")]
        );
    }

    #[test]
    fn pi_deduplicates_global_paths_and_physical_candidate_aliases() {
        let temp = TempDir::new().unwrap();
        let global = temp.path().join(".pi/agent");
        fs::create_dir_all(&global).unwrap();
        for basename in ["AGENTS", "CLAUDE"] {
            let cwd = global.join(basename);
            fs::create_dir_all(&cwd).unwrap();
            let normal = cwd.join(format!("{basename}.md"));
            let uppercase = cwd.join(format!("{basename}.MD"));
            fs::write(&normal, "instructions").unwrap();
            // Hardlinks exercise identical file identity even on case-sensitive CI hosts.
            if !uppercase.exists() {
                fs::hard_link(&normal, &uppercase).unwrap();
            }
            let audit = Audit::resolve(ContextRuntime::Pi, &cwd, &paths(temp.path()), None);
            assert_eq!(
                audit
                    .sources
                    .iter()
                    .filter(|source| source.path.parent() == Some(cwd.as_path()))
                    .count(),
                1
            );
        }
        fs::write(global.join("AGENTS.md"), "global").unwrap();
        let audit = Audit::resolve(ContextRuntime::Pi, &global, &paths(temp.path()), None);
        let global_sources = audit
            .sources
            .iter()
            .filter(|source| source.path == global.join("AGENTS.md"))
            .collect::<Vec<_>>();
        assert_eq!(global_sources.len(), 1);
        assert_eq!(global_sources[0].scope, "user");
        assert_eq!(global_sources[0].state, SourceState::Startup);

        let cwd = temp.path().join("distinct");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(cwd.join("AGENTS.md"), "first").unwrap();
        let uppercase = cwd.join("AGENTS.MD");
        if !uppercase.exists() {
            fs::write(&uppercase, "second").unwrap();
            let audit = Audit::resolve(ContextRuntime::Pi, &cwd, &paths(temp.path()), None);
            assert!(audit.sources.iter().any(|source| source.path == uppercase
                && source.state == SourceState::Shadowed(cwd.join("AGENTS.md"))));
        }
    }

    #[test]
    fn pi_shadows_only_matching_main_checkout_files_for_nested_worktrees() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        crate::git_worktree::git(&root, &["init", "-q"]).unwrap();
        fs::write(root.join("AGENTS.md"), "main").unwrap();
        crate::git_worktree::git(&root, &["add", "-f", "AGENTS.md"]).unwrap();
        crate::git_worktree::git(
            &root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "initial",
            ],
        )
        .unwrap();
        let nested = root.join(".worktrees/feat");
        let sibling = temp.path().join("sibling");
        for worktree in [&nested, &sibling] {
            crate::git_worktree::git(
                &root,
                &["worktree", "add", "--detach", worktree.to_str().unwrap()],
            )
            .unwrap();
            let cwd = worktree.join("subdir");
            fs::create_dir_all(&cwd).unwrap();
            let audit = Audit::resolve(ContextRuntime::Pi, &cwd, &paths(temp.path()), None);
            assert!(
                audit
                    .sources
                    .iter()
                    .any(|source| source.path == worktree.join("AGENTS.md")
                        && source.state == SourceState::Startup)
            );
            let main = audit
                .sources
                .iter()
                .find(|source| source.path == root.join("AGENTS.md"));
            if worktree == &nested {
                let canonical_selected = fs::canonicalize(worktree.join("AGENTS.md")).unwrap();
                assert_eq!(
                    main.unwrap().state,
                    SourceState::Shadowed(canonical_selected)
                );
            } else {
                assert!(main.is_none());
            }
        }
        fs::write(nested.join("AGENTS.override.md"), "").unwrap();
        let audit = Audit::resolve(ContextRuntime::Pi, &nested, &paths(temp.path()), None);
        assert!(
            audit
                .sources
                .iter()
                .any(|source| source.path == root.join("AGENTS.md")
                    && source.state == SourceState::Startup)
        );
        fs::write(root.join("AGENTS.override.md"), "main override").unwrap();
        let audit = Audit::resolve(ContextRuntime::Pi, &nested, &paths(temp.path()), None);
        assert!(
            audit
                .sources
                .iter()
                .any(|source| source.path == root.join("AGENTS.override.md")
                    && source.state
                        == SourceState::Shadowed(
                            fs::canonicalize(nested.join("AGENTS.override.md")).unwrap()
                        ))
        );

        // A bare repository's containing directory is not a main checkout.
        let bare_parent = temp.path().join("bare-layout");
        fs::create_dir_all(&bare_parent).unwrap();
        fs::write(bare_parent.join("AGENTS.md"), "ancestor").unwrap();
        let bare = bare_parent.join(".bare");
        crate::git_worktree::git(
            temp.path(),
            &[
                "clone",
                "--bare",
                root.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        )
        .unwrap();
        let checkout = bare_parent.join("main");
        crate::git_worktree::git(
            &bare,
            &["worktree", "add", "--detach", checkout.to_str().unwrap()],
        )
        .unwrap();
        let audit = Audit::resolve(ContextRuntime::Pi, &checkout, &paths(temp.path()), None);
        for file in [bare_parent.join("AGENTS.md"), checkout.join("AGENTS.md")] {
            assert!(
                audit
                    .sources
                    .iter()
                    .any(|source| source.path == file && source.state == SourceState::Startup)
            );
        }

        let host = temp.path().join("host");
        fs::create_dir_all(&host).unwrap();
        crate::git_worktree::git(&host, &["init", "-q"]).unwrap();
        crate::git_worktree::git(
            &host,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                root.to_str().unwrap(),
                "sub",
            ],
        )
        .unwrap();
        fs::write(host.join("AGENTS.md"), "host").unwrap();
        let submodule = host.join("sub");
        let audit = Audit::resolve(ContextRuntime::Pi, &submodule, &paths(temp.path()), None);
        for file in [host.join("AGENTS.md"), submodule.join("AGENTS.md")] {
            assert!(
                audit
                    .sources
                    .iter()
                    .any(|source| source.path == file && source.state == SourceState::Startup)
            );
        }
    }

    #[test]
    fn pi_uses_the_first_existing_candidate_even_when_empty() {
        let temp = TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(cwd.join("AGENTS.override.md"), "").unwrap();
        fs::write(cwd.join("AGENTS.md"), "instructions").unwrap();

        let audit = Audit::resolve(ContextRuntime::Pi, &cwd, &paths(temp.path()), None);
        let override_source = audit
            .sources
            .iter()
            .find(|source| source.path == cwd.join("AGENTS.override.md"))
            .unwrap();
        let agents = audit
            .sources
            .iter()
            .find(|source| source.path == cwd.join("AGENTS.md"))
            .unwrap();
        assert!(matches!(override_source.state, SourceState::SelectedEmpty));
        assert!(matches!(agents.state, SourceState::Shadowed(_)));
        assert!(
            override_source
                .state
                .reason(&paths(temp.path()), &cwd)
                .is_some_and(|reason| reason.contains("contributes no instruction text"))
        );
    }

    #[test]
    fn parses_block_and_inline_rule_paths() {
        assert_eq!(
            rule_paths("---\npaths:\n  - 'src/**'\n  - \"tests/**\"\n---\n").unwrap(),
            ["src/**", "tests/**"]
        );
        assert_eq!(
            rule_paths("---\npaths: ['*.rs', 'Cargo.toml']\n---\n").unwrap(),
            ["*.rs", "Cargo.toml"]
        );
        for list in ["['src/**', 'tests/**']", "\n  - 'src/**'\n  - \"tests/**\""] {
            let content = format!("---\npaths: {list}\n---\nbody");
            let state = claude_rule_state(&content, SourceState::Startup);
            assert!(
                matches!(state, SourceState::Conditional(reason) if reason.contains("src/**") && reason.contains("tests/**"))
            );
        }
        for metadata in ["paths: ['src/**']", "body"] {
            let content = format!("---\n{metadata}\n");
            let state = claude_rule_state(&content, SourceState::Startup);
            assert!(matches!(state, SourceState::Ambiguous(reason) if !reason.is_empty()));
        }
    }

    #[test]
    fn omitted_leftover_global_target_is_not_managed() {
        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let cwd = home.join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::for_home(home);
        fs::create_dir_all(paths.config.parent().unwrap().join("sections")).unwrap();
        fs::write(
            &paths.config,
            r#"
[[sections]]
id = "common"
name = "Common"
path = "sections/common.md"

[targets.pi]
path = "~/.pi/agent/AGENTS.md"
title = "Global Pi"

[targets.claude]
path = "~/.claude/CLAUDE.md"
title = "Global Claude"

[profiles.default]
pi = ["common"]
claude = ["common"]

[profiles.work]
claude = ["common"]
"#,
        )
        .unwrap();
        fs::write(
            paths.config.parent().unwrap().join("sections/common.md"),
            "# Common\n",
        )
        .unwrap();
        let global = GlobalConfig::load(&paths).unwrap();
        deploy::apply(&global, "default", None, false, true).unwrap();
        deploy::apply(&global, "work", None, false, true).unwrap();
        let leftover = global.target_path("pi").unwrap();
        assert!(leftover.exists());

        let audit = Audit::resolve(ContextRuntime::Pi, &cwd, &paths, Some(&global));
        let source = audit
            .sources
            .iter()
            .find(|source| source.path == leftover)
            .unwrap();
        assert!(source.managed.is_none());

        let claude = Audit::resolve(ContextRuntime::Claude, &cwd, &paths, Some(&global));
        let claude_path = global.target_path("claude").unwrap();
        let claude_source = claude
            .sources
            .iter()
            .find(|source| source.path == claude_path)
            .unwrap();
        assert!(claude_source.managed.is_some());
    }
}
