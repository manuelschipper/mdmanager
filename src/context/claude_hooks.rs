//! Claude Code's hook sources, modeled on Claude Code 2.1.337 (mdmanager-338: fixture runs of
//! `claude -p`, its bundled source and its public docs). They feed Claude's column of the hook
//! report (`hook_report.rs`); mdmanager never edits, approves, trusts or disables hooks.
//!
//! Sources: the managed settings files, `$CLAUDE_CONFIG_DIR/settings.json` (or
//! `~/.claude/settings.json`), the launch directory's `.claude/settings.json`, the launch
//! directory's and the main checkout root's `.claude/settings.local.json`, plugins
//! (`claude_plugin_hooks.rs`), and the frontmatter `hooks` of user and launch-directory skills
//! and agents. Matching handlers run in parallel, so the report lists no run order.
//!
//! Unsupported: per-launch flags (`--settings`, `--setting-sources`, `--plugin-dir`, `--bare`,
//! `--safe-mode`); remote, MDM, `policyHelper` and Agent SDK settings and SDK callbacks, which
//! can replace or add to the managed files; skills and agents above the launch directory or
//! inside plugins; the settings fields `claude_settings_schema.rs` does not check;
//! `allowedHttpHookUrls` hostname rules beyond case-insensitive `*` patterns; and
//! hooks modules.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::claude_hook_format::{
    ClaudeHandler, ClaudeHookScope, ClaudeHookSource, ClaudeHookWatch, claude_event_values,
    parse_claude_hooks,
};
use super::claude_plugin_hooks::{ClaudePluginInputs, claude_plugin_hook_sources};
use super::claude_settings_schema::{claude_setting_error, claude_settings_schema_error};
use super::hook_report::{HookCopy, HookFile, HookGate, HookStatus, RuntimeHooks, add_hook_gate};
use super::{
    ContextRuntime, claude_config_dir, claude_global_config_file, claude_local_settings_files,
    claude_managed_settings_files, display_path,
};
use crate::config::Paths;

/// A settings file Claude reads for a session, as loading it went.
struct ClaudeSettingsFile {
    path: PathBuf,
    display: String,
    scope: ClaudeHookScope,
    content: String,
    /// The settings Claude applies from it: for a managed file, each value that is valid.
    document: Option<Value>,
    /// Why Claude drops the whole file; for a managed file, why Claude refuses to start.
    dropped: Option<String>,
    handlers: Vec<ClaudeHandler>,
}

impl ClaudeSettingsFile {
    fn managed(&self) -> bool {
        self.scope == ClaudeHookScope::Managed
    }

    /// The file's value for `key`, when Claude applies the file.
    fn get(&self, key: &str) -> Option<&Value> {
        self.dropped
            .is_none()
            .then_some(self.document.as_ref()?.get(key))
            .flatten()
    }
}

/// Reads one settings file. A user, project or local file Claude cannot load is dropped whole:
/// invalid JSON, a value its settings schema refuses (`claude_settings_schema.rs`), or an entry
/// it cannot load under a guard event. A managed file keeps every valid value instead, but one
/// that is not a JSON object stops Claude from starting.
fn read_claude_settings_file(
    path: &Path,
    scope: ClaudeHookScope,
    paths: &Paths,
    directory: &Path,
) -> Option<ClaudeSettingsFile> {
    let content = fs::read_to_string(path).ok()?;
    if content.trim().is_empty() {
        return None;
    }
    let display = display_path(path, paths, directory);
    let mut file = ClaudeSettingsFile {
        path: path.to_owned(),
        display: display.clone(),
        content: content.clone(),
        document: None,
        dropped: None,
        handlers: Vec::new(),
        scope,
    };
    let managed = file.managed();
    let mut document = match serde_json::from_str::<Value>(&content) {
        Ok(document @ Value::Object(_)) => document,
        Ok(_) if managed => {
            file.dropped = Some(format!(
                "Claude refuses to start while {display} is not a JSON object"
            ));
            return Some(file);
        }
        Err(error) if managed => {
            file.dropped = Some(format!(
                "Claude refuses to start while {display} is not a JSON object ({error})"
            ));
            return Some(file);
        }
        Ok(_) => {
            file.dropped = Some(format!(
                "Claude cannot load {display}: it is not a JSON object"
            ));
            return Some(file);
        }
        Err(error) => {
            file.dropped = Some(format!("Claude cannot parse {display}: {error}"));
            return Some(file);
        }
    };
    let drop_file = |what: String| {
        format!(
            "Claude drops all of {display}, hooks and permission rules included, because {what}"
        )
    };
    let object = document
        .as_object_mut()
        .expect("settings document is an object");
    if managed {
        object.retain(|key, value| claude_setting_error(key, value).is_none());
    } else if let Some((key, expected)) = claude_settings_schema_error(object) {
        file.dropped = Some(drop_file(format!("its {key} is not {expected}")));
    }
    if let Some(hooks) = document.get("hooks") {
        match parse_claude_hooks(hooks) {
            // Claude ignores a `hooks` value that is not an object and loads the rest.
            Err(_) => {
                document.as_object_mut().unwrap().remove("hooks");
            }
            Ok(parsed) => {
                if !managed && let Some(error) = parsed.guard_error {
                    file.dropped = file.dropped.take().or_else(|| {
                        Some(drop_file(format!(
                            "an entry it cannot load sits under {error}"
                        )))
                    });
                }
                file.handlers = parsed.handlers;
            }
        }
    }
    file.document = Some(document);
    Some(file)
}

/// The settings that gate every hook, merged across the files Claude loads.
#[derive(Default)]
struct ClaudeHookSettings {
    /// The file whose `disableAllHooks: true` decides, and whether it is managed.
    disable_all: Option<(String, bool)>,
    /// The managed file that sets `allowManagedHooksOnly`.
    allow_managed_only: Option<String>,
    /// The managed file whose `strictPluginOnlyCustomization` locks hooks.
    strict_hooks: Option<String>,
    /// The managed file whose `strictPluginOnlyCustomization` locks any surface, which stops
    /// skills-dir plugins.
    strict_any: Option<String>,
    /// A managed file names a `policyHelper`, whose output replaces managed settings.
    policy_helper: bool,
    /// `allowedHttpHookUrls` merged across files, with the files that set it; `None` when none
    /// does.
    http_urls: Option<(Vec<String>, Vec<String>)>,
    /// `httpHookAllowedEnvVars` merged across files; `None` when none sets it.
    http_env: Option<Vec<String>>,
    enabled: BTreeMap<String, (bool, String)>,
    enabling_scopes: BTreeMap<String, Vec<&'static str>>,
    force_enabled: HashSet<String>,
    /// Why Claude refuses to start: a managed file that is not a JSON object.
    refuse_start: Option<String>,
}

/// Merges the gating settings of `files`, listed highest precedence first: managed, local,
/// project, user. A single value comes from the first file that sets it; lists combine;
/// `enabledPlugins` merges per plugin.
fn merge_claude_hook_settings(files: &[ClaudeSettingsFile]) -> ClaudeHookSettings {
    let mut settings = ClaudeHookSettings {
        refuse_start: files
            .iter()
            .find(|file| file.managed() && file.dropped.is_some())
            .and_then(|file| file.dropped.clone()),
        ..ClaudeHookSettings::default()
    };
    settings.disable_all = files
        .iter()
        .find_map(|file| {
            let value = file.get("disableAllHooks")?.as_bool()?;
            Some(value.then(|| (file.display.clone(), file.managed())))
        })
        .flatten();
    let managed = || files.iter().filter(|file| file.managed());
    settings.allow_managed_only = managed()
        .find_map(|file| {
            let value = file.get("allowManagedHooksOnly")?.as_bool()?;
            Some(value.then(|| file.display.clone()))
        })
        .flatten();
    if let Some((file, value)) =
        managed().find_map(|file| Some((file, file.get("strictPluginOnlyCustomization")?)))
    {
        let (hooks, any) = match value {
            Value::Bool(locked) => (*locked, *locked),
            Value::Array(surfaces) => (
                surfaces.iter().any(|surface| surface == "hooks"),
                !surfaces.is_empty(),
            ),
            _ => (false, false),
        };
        settings.strict_hooks = hooks.then(|| file.display.clone());
        settings.strict_any = any.then(|| file.display.clone());
    }
    settings.policy_helper = managed().any(|file| file.get("policyHelper").is_some());
    let list = |key: &str| {
        let setters = files
            .iter()
            .filter(|file| file.get(key).is_some())
            .collect::<Vec<_>>();
        (!setters.is_empty()).then(|| {
            let mut values = Vec::new();
            for value in setters
                .iter()
                .filter_map(|file| file.get(key)?.as_array())
                .flatten()
                .filter_map(Value::as_str)
            {
                if !values.iter().any(|known| known == value) {
                    values.push(value.to_owned());
                }
            }
            (
                values,
                setters
                    .iter()
                    .map(|file| file.display.clone())
                    .collect::<Vec<_>>(),
            )
        })
    };
    settings.http_urls = list("allowedHttpHookUrls");
    settings.http_env = list("httpHookAllowedEnvVars").map(|(values, _)| values);
    for file in files.iter().rev() {
        let Some(plugins) = file.get("enabledPlugins").and_then(Value::as_object) else {
            continue;
        };
        let scope = match file.scope {
            ClaudeHookScope::Managed => "managed",
            ClaudeHookScope::Project => "project",
            ClaudeHookScope::Local => "local",
            _ => "user",
        };
        for (id, value) in plugins {
            // A list of versions is valid but leaves the plugin off; only true turns it on.
            let on = value.as_bool() == Some(true);
            settings
                .enabled
                .insert(id.clone(), (on, file.display.clone()));
            if on {
                let scopes = settings.enabling_scopes.entry(id.clone()).or_default();
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
            if file.managed() {
                if on {
                    settings.force_enabled.insert(id.clone());
                } else {
                    settings.force_enabled.remove(id);
                }
            }
        }
    }
    settings
}

/// Whether Claude has trusted the launch folder, read from `projects[...]
/// .hasTrustDialogAccepted` in `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/.claude.json`).
struct ClaudeTrust {
    /// An interactive session runs hooks: an entry for the launch directory or a folder above
    /// it, up to the repository root (any folder above it outside a repository), or for the main
    /// checkout.
    interactive: bool,
    /// Project subagents' hooks and project skills-dir plugins load, even headless: an entry for
    /// the repository root or the main checkout (the launch directory outside a repository).
    strict: bool,
    /// The folder Claude's trust dialog records.
    root: PathBuf,
    /// The `.claude.json` that holds trust.
    config_file: PathBuf,
}

/// One `projects` entry of `.claude.json`, reduced to its trust flag.
#[derive(serde::Deserialize)]
struct ClaudeProjectTrust {
    #[serde(default, rename = "hasTrustDialogAccepted")]
    has_trust_dialog_accepted: Option<Value>,
}

/// Whether `.claude.json` text records trust for `folder`: an object keyed by the folder's path
/// has `hasTrustDialogAccepted: true`. It parses only those objects: the file holds every
/// project's history and runs to hundreds of kilobytes. A JSON string followed by `:` is always
/// an object key, and only `projects` is keyed by folder paths.
fn claude_trust_recorded(text: &str, folder: &Path) -> bool {
    let Ok(key) = serde_json::to_string(&folder.to_string_lossy()) else {
        return false;
    };
    let mut rest = text;
    while let Some(found) = rest.find(&key) {
        rest = &rest[found + key.len()..];
        let Some(value) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let mut values =
            serde_json::Deserializer::from_str(value).into_iter::<ClaudeProjectTrust>();
        if let Some(Ok(project)) = values.next()
            && project.has_trust_dialog_accepted == Some(Value::Bool(true))
        {
            return true;
        }
    }
    false
}

fn claude_trust(directory: &Path, paths: &Paths) -> ClaudeTrust {
    let config_file = claude_global_config_file(paths);
    let text = fs::read_to_string(&config_file).unwrap_or_default();
    let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_owned());
    let root = crate::git_worktree::worktree_root(directory).ok();
    let main = root
        .as_deref()
        .and_then(|root| crate::git_worktree::main_worktree(root).ok());
    let roots = root.iter().chain(&main).cloned().collect::<Vec<_>>();
    let accepted = |path: &Path| {
        claude_trust_recorded(&text, path)
            || fs::canonicalize(path).is_ok_and(|canonical| {
                canonical != path && claude_trust_recorded(&text, &canonical)
            })
    };
    let canonical_root = root.as_deref().and_then(|root| fs::canonicalize(root).ok());
    let walk = canonical
        .ancestors()
        .chain(directory.ancestors())
        .filter(|ancestor| {
            root.as_deref().is_none_or(|root| {
                ancestor.starts_with(root)
                    || canonical_root
                        .as_deref()
                        .is_some_and(|root| ancestor.starts_with(root))
            })
        })
        .any(accepted);
    let strict = if roots.is_empty() {
        accepted(directory)
    } else {
        roots.iter().any(|root| accepted(root))
    };
    ClaudeTrust {
        interactive: walk || strict,
        strict,
        root: root.unwrap_or_else(|| directory.to_owned()),
        config_file,
    }
}

impl ClaudeTrust {
    fn fix(&self, paths: &Paths) -> String {
        format!(
            "Accept the trust dialog when Claude asks, or set projects[\"{}\"].hasTrustDialogAccepted: true in {}",
            self.root.display(),
            display_path(&self.config_file, paths, Path::new("/\0"))
        )
    }

    fn root_display(&self, paths: &Paths) -> String {
        display_path(&self.root, paths, Path::new("/\0"))
    }
}

/// The YAML text of a skill or agent file's frontmatter, between its `---` lines.
fn claude_frontmatter(content: &str) -> Option<&str> {
    let content = content.trim_start_matches('\u{feff}');
    let rest = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))?;
    let end = rest.find("\n---").unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Skill and agent frontmatter hook sources: `<config>/skills/<name>/SKILL.md`, the launch
/// directory's `.claude/skills/<name>/SKILL.md`, then `<config>/agents/*.md` and the launch
/// directory's `.claude/agents/*.md`. A project agent's hooks need the folder trusted.
fn claude_frontmatter_sources(
    config_dir: &Path,
    directory: &Path,
    untrusted: Option<&HookGate>,
) -> (Vec<ClaudeHookSource>, Vec<PathBuf>) {
    let mut sources = Vec::new();
    let mut consulted = Vec::new();
    let sorted = |container: &Path| {
        let mut entries = fs::read_dir(container)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    };
    // `agent` is `Some(project)` for an agent file, `None` for a skill's `SKILL.md`; `fallback`
    // names it when its frontmatter has no `name`.
    let mut push = |path: PathBuf, fallback: &Path, agent: Option<bool>| {
        let Ok(content) = fs::read_to_string(&path) else {
            return;
        };
        consulted.push(path.clone());
        // Most skills and agents register no hooks; skip parsing their YAML.
        let Some(frontmatter) = claude_frontmatter(&content)
            .filter(|header| header.contains("hooks"))
            .and_then(|header| serde_yaml_ng::from_str::<Value>(header).ok())
        else {
            return;
        };
        let Some(hooks) = frontmatter.get("hooks").filter(|hooks| !hooks.is_null()) else {
            return;
        };
        let name = frontmatter
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                fallback
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let (scope, gate) = match agent {
            None => (ClaudeHookScope::Skill { name }, None),
            Some(project) => (
                ClaudeHookScope::Agent { name, project },
                project.then(|| untrusted.cloned()).flatten(),
            ),
        };
        let (handlers, gate) = match parse_claude_hooks(hooks) {
            Ok(parsed) => (parsed.handlers, gate),
            Err(error) => (
                Vec::new(),
                Some(HookGate::new(
                    HookStatus::NeverFires,
                    format!("Claude ignores the frontmatter hooks: {error}"),
                    "Write hooks as a mapping of events to matcher groups",
                )),
            ),
        };
        sources.push(ClaudeHookSource {
            path,
            scope,
            gate,
            handlers,
            content: content.into(),
            note: None,
        });
    };
    for container in [config_dir.join("skills"), directory.join(".claude/skills")] {
        for folder in sorted(&container) {
            let skill = folder.join("SKILL.md");
            if skill.is_file() {
                push(skill, &folder, None);
            }
        }
    }
    for (container, project) in [
        (config_dir.join("agents"), false),
        (directory.join(".claude/agents"), true),
    ] {
        for agent in sorted(&container) {
            if agent.extension().is_some_and(|extension| extension == "md") && agent.is_file() {
                push(agent.clone(), &agent, Some(project));
            }
        }
    }
    (sources, consulted)
}

/// The set of copies Claude runs a handler once for: every settings file and agent frontmatter
/// share one pool; the managed files, each plugin root and each skill have their own.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ClaudeHookPool {
    Settings,
    Managed,
    Plugin(PathBuf),
    Skill(PathBuf),
}

fn claude_hook_pool(source: &ClaudeHookSource) -> ClaudeHookPool {
    match &source.scope {
        ClaudeHookScope::Managed => ClaudeHookPool::Managed,
        ClaudeHookScope::Plugin { root, .. } => ClaudeHookPool::Plugin(root.clone()),
        ClaudeHookScope::Skill { .. } => ClaudeHookPool::Skill(source.path.clone()),
        _ => ClaudeHookPool::Settings,
    }
}

/// Whether `url` matches an `allowedHttpHookUrls` pattern: `*` matches any text, and letters
/// compare case-insensitively.
fn claude_url_pattern_matches(pattern: &str, url: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase().into_bytes();
    let url = url.to_ascii_lowercase().into_bytes();
    // Positions in `url` that the pattern read so far can end at.
    let mut ends = vec![false; url.len() + 1];
    ends[0] = true;
    for byte in pattern {
        let mut next = vec![false; url.len() + 1];
        for position in 0..=url.len() {
            if !ends[position] {
                continue;
            }
            if byte == b'*' {
                next[position..].iter_mut().for_each(|end| *end = true);
                break;
            }
            if position < url.len() && url[position] == byte {
                next[position + 1] = true;
            }
        }
        ends = next;
    }
    ends[url.len()]
}

/// A copy's gates before duplicates and interactive trust (`add_hook_gate`): the file's
/// (`claude_source_gate`), then the handler's own, then the HTTP allowlist, so a blocked HTTP
/// hook is `held back` and keeps its matcher problem.
fn claude_copy_gates(
    source: &ClaudeHookSource,
    handler: Option<&ClaudeHandler>,
    settings: &ClaudeHookSettings,
) -> (Option<HookGate>, Vec<HookGate>) {
    let mut gate = claude_source_gate(source, settings);
    let mut also = Vec::new();
    if let Some(handler) = handler {
        for added in handler
            .gate
            .iter()
            .cloned()
            .chain(claude_http_url_gate(handler, settings))
        {
            add_hook_gate(&mut gate, &mut also, added);
        }
    }
    (gate, also)
}

/// The gate Claude's settings or the copy's file put on every hook in that file, the first that
/// applies: Claude refusing to start, a dropped file, then the hook policies.
fn claude_source_gate(
    source: &ClaudeHookSource,
    settings: &ClaudeHookSettings,
) -> Option<HookGate> {
    if let Some(reason) = &settings.refuse_start {
        return Some(HookGate::new(
            HookStatus::Dropped,
            reason,
            "Ask your administrator to fix the managed settings file",
        ));
    }
    if let Some(gate) = source
        .gate
        .as_ref()
        .filter(|gate| gate.status == HookStatus::Dropped)
    {
        return Some(gate.clone());
    }
    let (managed, force_enabled, skills_dir) = match &source.scope {
        ClaudeHookScope::Managed => (true, false, false),
        ClaudeHookScope::Plugin {
            force_enabled,
            skills_dir,
            ..
        } => (false, *force_enabled, *skills_dir),
        _ => (false, false, false),
    };
    let exempt = managed || force_enabled;
    let settings_hook = !matches!(
        source.scope,
        ClaudeHookScope::Managed | ClaudeHookScope::Plugin { .. }
    );
    if let Some((file, true)) = &settings.disable_all {
        return Some(HookGate::new(
            HookStatus::Off,
            format!(
                "disableAllHooks is true in {file}, which turns off every hook, managed ones included"
            ),
            format!("Ask your administrator to remove disableAllHooks from {file}"),
        ));
    }
    if let Some(file) = settings.allow_managed_only.as_ref().filter(|_| !exempt) {
        return Some(HookGate::new(
            HookStatus::HeldBack,
            format!(
                "allowManagedHooksOnly in {file} lets only managed hooks and the plugins managed settings turn on run"
            ),
            "Ask your administrator to ship the hook in managed settings or a plugin they turn on",
        ));
    }
    if let Some(file) = settings.strict_hooks.as_ref().filter(|_| settings_hook) {
        return Some(HookGate::new(
            HookStatus::HeldBack,
            format!(
                "strictPluginOnlyCustomization in {file} lets hooks come only from plugins and managed settings"
            ),
            "Ship the hook in a plugin, or ask your administrator",
        ));
    }
    if let Some(file) = settings.strict_any.as_ref().filter(|_| skills_dir) {
        return Some(HookGate::new(
            HookStatus::HeldBack,
            format!("strictPluginOnlyCustomization in {file} stops every skills-dir plugin"),
            "Install the plugin from a marketplace, or ask your administrator",
        ));
    }
    if let Some((file, false)) = settings.disable_all.as_ref().filter(|_| !exempt) {
        return Some(HookGate::new(
            HookStatus::Off,
            format!("disableAllHooks is true in {file}"),
            format!("Remove disableAllHooks from {file}, or set it to false"),
        ));
    }
    source.gate.clone()
}

/// The gate `allowedHttpHookUrls` puts on an HTTP handler whose URL no pattern matches.
fn claude_http_url_gate(
    handler: &ClaudeHandler,
    settings: &ClaudeHookSettings,
) -> Option<HookGate> {
    let (url, (patterns, files)) = handler.url.as_ref().zip(settings.http_urls.as_ref())?;
    if patterns
        .iter()
        .any(|pattern| claude_url_pattern_matches(pattern, url))
    {
        return None;
    }
    let files = files.join(", ");
    Some(HookGate::new(
        HookStatus::HeldBack,
        if patterns.is_empty() {
            format!("allowedHttpHookUrls in {files} is an empty list, which blocks every HTTP hook")
        } else {
            format!("allowedHttpHookUrls in {files} lists no pattern matching {url}")
        },
        "Add a pattern matching the URL to allowedHttpHookUrls",
    ))
}

/// One kind of call the copies of a repeated handler may each select, while repeats are counted.
enum ClaudeCall {
    /// A call no copy's matcher names, which only a copy that selects every value takes.
    Unlisted,
    /// A value the event is known to carry, or one a copy's matcher names.
    Value(String),
    /// Whatever a regular expression every copy shares selects.
    Matching(String),
}

impl ClaudeCall {
    fn selected_by(&self, handler: &ClaudeHandler) -> bool {
        match self {
            Self::Unlisted => handler.parsed.selects_every_value(),
            Self::Value(value) => handler.parsed.selects(value) == Some(true),
            Self::Matching(matcher) => handler.matcher.as_deref() == Some(matcher.as_str()),
        }
    }
}

/// A copy being resolved: its source, handler, gates and notes.
struct ClaudeCopy {
    source: usize,
    handler: Option<usize>,
    gate: Option<HookGate>,
    also: Vec<HookGate>,
    notes: Vec<String>,
}

impl ClaudeCopy {
    fn runs(&self) -> bool {
        self.gate.as_ref().is_none_or(|gate| gate.status.runs())
    }
}

/// Claude's hooks for a session launched in `directory`, each copy with its status, and every
/// file consulted to find them. Reads and parses every settings file, plugin and frontmatter, so
/// the TUI calls it only on its reload worker.
pub(crate) fn resolve_claude_hooks(
    directory: &Path,
    paths: &Paths,
) -> (RuntimeHooks, ClaudeHookWatch) {
    let config_dir = claude_config_dir(paths);
    let mut candidates = claude_managed_settings_files(&paths.claude_managed)
        .into_iter()
        .map(|path| (path, ClaudeHookScope::Managed))
        .collect::<Vec<_>>();
    candidates.extend(
        claude_local_settings_files(directory, paths)
            .into_iter()
            .map(|path| (path, ClaudeHookScope::Local)),
    );
    candidates.push((
        directory.join(".claude/settings.json"),
        ClaudeHookScope::Project,
    ));
    candidates.push((config_dir.join("settings.json"), ClaudeHookScope::User));
    let mut watched = candidates
        .iter()
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    let files = candidates
        .into_iter()
        .filter_map(|(path, scope)| read_claude_settings_file(&path, scope, paths, directory))
        .collect::<Vec<_>>();
    let settings = merge_claude_hook_settings(&files);
    let trust = claude_trust(directory, paths);
    let untrusted = (!trust.strict).then(|| {
        HookGate::new(
            HookStatus::HeldBack,
            format!(
                "Claude hasn't trusted {}, and it loads project subagents' hooks and project skills-dir plugins only in a trusted folder, even with -p",
                trust.root_display(paths)
            ),
            trust.fix(paths),
        )
    });

    let mut sources = files
        .into_iter()
        .map(|file| ClaudeHookSource {
            gate: file.dropped.as_ref().map(|reason| {
                HookGate::new(
                    HookStatus::Dropped,
                    reason,
                    if file.document.is_some() {
                        "Fix or remove the entry or value Claude cannot load"
                    } else {
                        "Fix the file's JSON syntax"
                    },
                )
            }),
            note: file.managed().then(|| {
                let mut note = "managed settings file: Claude ignores it while remote or MDM managed settings are active".to_owned();
                if settings.policy_helper {
                    note.push_str("; a policyHelper's output replaces managed settings, and mdmanager does not run it");
                }
                note
            }),
            path: file.path,
            scope: file.scope,
            handlers: file.handlers,
            content: file.content.into(),
        })
        .collect::<Vec<_>>();
    let (plugins, plugin_watch) = claude_plugin_hook_sources(&ClaudePluginInputs {
        directory,
        paths,
        config_dir: &config_dir,
        enabled: &settings.enabled,
        enabling_scopes: &settings.enabling_scopes,
        force_enabled: &settings.force_enabled,
        untrusted: untrusted.as_ref(),
    });
    let (frontmatter, frontmatter_paths) =
        claude_frontmatter_sources(&config_dir, directory, untrusted.as_ref());
    sources.extend(plugins);
    sources.extend(frontmatter);
    watched.extend(plugin_watch.files);
    watched.extend(frontmatter_paths);

    let display = |source: &ClaudeHookSource| display_path(&source.path, paths, directory);
    let mut copies = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        if source.handlers.is_empty() {
            // A file that registers no hooks, such as settings without `hooks`, is no source.
            if source.gate.is_none() {
                continue;
            }
            let (gate, also) = claude_copy_gates(source, None, &settings);
            copies.push(ClaudeCopy {
                source: source_index,
                handler: None,
                gate,
                also,
                notes: Vec::new(),
            });
            continue;
        }
        for (handler_index, handler) in source.handlers.iter().enumerate() {
            let mut notes = Vec::new();
            match &source.scope {
                ClaudeHookScope::Skill { name } => notes.push(format!(
                    "registered when the {name} skill is invoked, for the rest of the session"
                )),
                ClaudeHookScope::Agent { name, .. } => notes.push(format!(
                    "runs only while the {name} subagent runs; its Stop runs as SubagentStop"
                )),
                _ => {}
            }
            notes.extend(handler.matcher_note.clone());
            let blanked = handler
                .header_variables
                .iter()
                .filter(|variable| {
                    !handler.allowed_env_vars.contains(variable)
                        || settings
                            .http_env
                            .as_ref()
                            .is_some_and(|allowed| !allowed.contains(variable))
                })
                .cloned()
                .collect::<Vec<_>>();
            if !blanked.is_empty() {
                notes.push(format!(
                    "Claude sends {} empty in its headers: the handler's allowedEnvVars and any httpHookAllowedEnvVars must both name a variable",
                    blanked.join(", ")
                ));
            }
            let (gate, also) = claude_copy_gates(source, Some(handler), &settings);
            copies.push(ClaudeCopy {
                source: source_index,
                handler: Some(handler_index),
                gate,
                also,
                notes,
            });
        }
    }
    mark_claude_hook_duplicates(&sources, &mut copies, &display);

    if !trust.interactive {
        let gate = HookGate::new(
            HookStatus::HeldBack,
            format!(
                "Claude hasn't trusted {}, and an interactive session runs no hooks until you accept its trust dialog",
                trust.root_display(paths)
            ),
            trust.fix(paths),
        )
        .interactive();
        // Every copy waits for the dialog, also one another gate already stops, such as an HTTP
        // URL the allowlist blocks: fixing that alone still leaves it held back.
        for copy in &mut copies {
            add_hook_gate(&mut copy.gate, &mut copy.also, gate.clone());
        }
    }

    let hook_copies = copies
        .into_iter()
        .map(|copy| {
            let source = &sources[copy.source];
            let handler = copy.handler.map(|index| &source.handlers[index]);
            let notes = source
                .note
                .iter()
                .cloned()
                .chain(copy.notes)
                .collect::<Vec<_>>();
            let name = match handler {
                Some(handler) => handler.name.clone(),
                // A source with nothing Claude reads names no hook; the row is the plugin or file.
                None => Some(match &source.scope {
                    ClaudeHookScope::Plugin { id, .. } => id.clone(),
                    _ => display(source),
                }),
            };
            HookCopy {
                name,
                path: source.path.clone(),
                display: display(source),
                origin: source.scope.label(),
                event: handler.map_or_else(String::new, |handler| handler.event.clone()),
                matcher: handler.and_then(|handler| handler.matcher.clone()),
                command: handler.map_or_else(String::new, |handler| handler.command.clone()),
                gate: copy.gate,
                also: copy.also,
                note: (!notes.is_empty()).then(|| notes.join("; ")),
                inert: false,
            }
        })
        .collect::<Vec<_>>();
    let mut hook_files: Vec<HookFile> = Vec::new();
    for source in &sources {
        if !hook_files.iter().any(|file| file.path == source.path) {
            hook_files.push(HookFile {
                path: source.path.clone(),
                display: display(source),
                content: source.content.clone(),
            });
        }
    }
    watched.sort();
    watched.dedup();
    let mut folders = plugin_watch.folders;
    folders.sort();
    folders.dedup();
    (
        RuntimeHooks::new(ContextRuntime::Claude, hook_copies, hook_files, paths),
        ClaudeHookWatch {
            files: watched,
            folders,
        },
    )
}

/// Applies Claude's duplicate rule. Within one pool (`ClaudeHookPool`) Claude runs a handler
/// once per call, whichever copies' matchers select it; later copies get a note. Each other
/// pool with a copy whose matcher selects the call runs it again, so every running copy of a
/// handler that one call selects in several pools is marked `runs N×`, N being the most pools
/// one call selects: over the event's known values (`claude_event_values`), the names and
/// literal prefixes the copies' matchers list, a call none of them names, and a regular
/// expression every copy shares.
fn mark_claude_hook_duplicates(
    sources: &[ClaudeHookSource],
    copies: &mut [ClaudeCopy],
    display: &dyn Fn(&ClaudeHookSource) -> String,
) {
    let handler = |copy: &ClaudeCopy| {
        copy.handler
            .map(|index| &sources[copy.source].handlers[index])
    };
    // Running copies of each handler, by event and key.
    let mut groups: Vec<((String, String), Vec<usize>)> = Vec::new();
    for (index, copy) in copies.iter().enumerate() {
        let Some(read) = handler(copy).filter(|_| copy.runs()) else {
            continue;
        };
        let key = (read.event.clone(), read.key.clone());
        match groups.iter_mut().find(|(known, _)| *known == key) {
            Some((_, members)) => members.push(index),
            None => groups.push((key, vec![index])),
        }
    }
    for ((event, _), members) in groups.into_iter().filter(|(_, members)| members.len() > 1) {
        let pools = members
            .iter()
            .map(|&index| claude_hook_pool(&sources[copies[index].source]))
            .collect::<Vec<_>>();
        for (position, &index) in members.iter().enumerate() {
            if let Some(first) = (0..position).find(|earlier| pools[*earlier] == pools[position]) {
                let first = &sources[copies[members[first]].source];
                let note = format!(
                    "same handler as in {}; Claude runs it once per call there",
                    display(first)
                );
                copies[index].notes.push(note);
            }
        }
        let mut calls = vec![ClaudeCall::Unlisted];
        calls.extend(
            claude_event_values(&event)
                .iter()
                .map(|value| ClaudeCall::Value((*value).to_owned())),
        );
        for &index in &members {
            if let Some(read) = handler(&copies[index]) {
                calls.extend(
                    read.parsed
                        .named_values()
                        .into_iter()
                        .map(ClaudeCall::Value),
                );
            }
        }
        let shared = handler(&copies[members[0]]).and_then(|read| read.matcher.clone());
        if let Some(shared) = shared
            && members.iter().all(|&index| {
                handler(&copies[index]).and_then(|read| read.matcher.as_deref())
                    == Some(shared.as_str())
            })
        {
            calls.push(ClaudeCall::Matching(shared));
        }
        let times = calls
            .iter()
            .map(|call| {
                let mut selecting: Vec<&ClaudeHookPool> = Vec::new();
                for (position, &index) in members.iter().enumerate() {
                    if handler(&copies[index]).is_some_and(|read| call.selected_by(read))
                        && !selecting.contains(&&pools[position])
                    {
                        selecting.push(&pools[position]);
                    }
                }
                selecting.len()
            })
            .max()
            .unwrap_or_default();
        if times < 2 {
            continue;
        }
        let mut files: Vec<String> = Vec::new();
        for &index in &members {
            let file = display(&sources[copies[index].source]);
            if !files.contains(&file) {
                files.push(file);
            }
        }
        let files = match files.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => files.concat(),
        };
        let gate = HookGate::new(
            HookStatus::RunsTimes(times),
            format!(
                "Claude runs a handler once across settings files but again for each plugin's, skill's and the managed settings' copy, and this {event} handler is in {files}"
            ),
            "Keep one copy of the handler",
        );
        for &index in &members {
            let copy = &mut copies[index];
            add_hook_gate(&mut copy.gate, &mut copy.also, gate.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::hook_report::{HookOutcome, HookProblem};
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn git_init(path: &Path) {
        fs::create_dir_all(path).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
    }

    /// A settings document with one matcher group per entry, each running `/fx/<tag>`.
    fn hooks(groups: &[(&str, Option<&str>, &[&str])]) -> String {
        let mut events: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for (event, matcher, tags) in groups {
            let handlers = tags
                .iter()
                .map(|tag| serde_json::json!({"type": "command", "command": format!("/fx/{tag}")}))
                .collect::<Vec<_>>();
            let mut group = serde_json::json!({ "hooks": handlers });
            if let Some(matcher) = matcher {
                group["matcher"] = Value::from(*matcher);
            }
            events.entry(event).or_default().push(group);
        }
        serde_json::json!({ "hooks": events }).to_string()
    }

    struct Fixture {
        _temp: TempDir,
        home: PathBuf,
        managed: PathBuf,
        paths: Paths,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let home = fs::canonicalize(temp.path()).unwrap();
            let paths = Paths::for_home(&home);
            Self {
                managed: paths.claude_managed.clone(),
                paths,
                home,
                _temp: temp,
            }
        }

        fn resolve(&self, directory: &Path) -> RuntimeHooks {
            resolve_claude_hooks(directory, &self.paths).0
        }

        fn trust(&self, folder: &Path) {
            write(
                &self.home.join(".claude.json"),
                &serde_json::json!({"projects": {folder.display().to_string(): {"hasTrustDialogAccepted": true}}}).to_string(),
            );
        }
    }

    /// The copies whose command is `/fx/<tag>`, in source order.
    fn copies<'a>(hooks: &'a RuntimeHooks, tag: &str) -> Vec<&'a HookCopy> {
        let command = format!("/fx/{tag}");
        hooks
            .hooks
            .iter()
            .flat_map(|hook| &hook.copies)
            .filter(|copy| copy.command == command)
            .collect()
    }

    fn status(hooks: &RuntimeHooks, tag: &str) -> HookStatus {
        hooks
            .hook(tag)
            .unwrap_or_else(|| panic!("no hook {tag}: {:#?}", hooks.hooks))
            .status()
    }

    fn sentences(hooks: &RuntimeHooks) -> Vec<String> {
        hooks.problems().iter().map(HookProblem::sentence).collect()
    }

    /// mdmanager-338 §1.1 and §4: from `ws/sub/deep`, Claude reads the user file, the launch
    /// directory's project and local files and the root's local file, and nothing else; an
    /// untrusted folder holds every hook back in an interactive session, and a held-back copy's
    /// matcher problem shows beside the trust problem (mdmanager-566); `disableAllHooks`
    /// spares managed hooks; a guard-event entry it cannot load drops its whole file while other
    /// bad entries drop only themselves; a managed file that is not an object stops Claude.
    #[test]
    fn claude_reports_launch_settings_sources_trust_and_gates() {
        let fixture = Fixture::new();
        let home = &fixture.home;
        let ws = home.join("ws");
        let deep = ws.join("sub/deep");
        git_init(&ws);
        fs::create_dir_all(&deep).unwrap();
        let user = home.join(".claude/settings.json");
        write(
            &user,
            &hooks(&[
                ("SessionStart", None, &["user-s", "shared"]),
                ("PreToolUse", Some("bash|Read"), &["case"]),
            ]),
        );
        write(
            &home.join(".claude/settings.local.json"),
            &hooks(&[("SessionStart", None, &["user-l"])]),
        );
        write(
            &ws.join(".claude/settings.json"),
            &hooks(&[("SessionStart", None, &["root-s"])]),
        );
        write(
            &ws.join(".claude/settings.local.json"),
            &hooks(&[("SessionStart", None, &["root-l"])]),
        );
        write(
            &ws.join("sub/.claude/settings.json"),
            &hooks(&[("SessionStart", None, &["sub-s"])]),
        );
        let project = deep.join(".claude/settings.json");
        write(
            &project,
            &hooks(&[("SessionStart", None, &["launch-s", "shared"])]),
        );
        write(
            &deep.join(".claude/settings.local.json"),
            &hooks(&[("SessionStart", None, &["launch-l"])]),
        );
        let drop_in = fixture.managed.join("managed-settings.d/50-guard.json");
        write(
            &drop_in,
            &hooks(&[
                ("PreToolUse", Some("*"), &["guard"]),
                ("SessionStart", None, &["shared"]),
            ]),
        );

        let resolved = fixture.resolve(&deep);
        let mut labels = resolved
            .hooks
            .iter()
            .map(|hook| hook.label())
            .collect::<Vec<_>>();
        labels.sort();
        assert_eq!(
            labels,
            [
                "case", "guard", "launch-l", "launch-s", "root-l", "shared", "user-s"
            ]
        );
        // Untrusted: an interactive session runs nothing, and the fix names the root. The
        // `bash|Read` copy is held back too, and its matcher problem shows now rather than after
        // the user trusts the folder, as does the managed copy's repeat.
        assert!(
            resolved
                .hooks
                .iter()
                .all(|hook| hook.status() == HookStatus::HeldBack)
        );
        let case_problems = |resolved: &RuntimeHooks| {
            resolved
                .hook("case")
                .unwrap()
                .problems()
                .into_iter()
                .map(|problem| (problem.outcome, problem.interactive_only))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            case_problems(&resolved),
            [
                (HookOutcome::DoesNotRun, true),
                (HookOutcome::Misses("Bash calls".into()), false),
            ]
        );
        let problems = sentences(&resolved);
        assert_eq!(problems.len(), 3, "{problems:#?}");
        assert!(
            problems[0].contains("in interactive Claude here"),
            "{problems:#?}"
        );
        assert!(
            problems[2].starts_with("shared runs 2 times per event"),
            "{problems:#?}"
        );
        assert!(
            problems[0].contains(&format!("projects[\"{}\"]", ws.display())),
            "{problems:#?}"
        );

        // A trust entry for a folder between the launch directory and the root counts for an
        // interactive session. The settings copies run once; the managed copy runs again.
        fixture.trust(&ws.join("sub"));
        let resolved = fixture.resolve(&deep);
        assert_eq!(status(&resolved, "launch-s"), HookStatus::Runs);
        assert_eq!(status(&resolved, "case"), HookStatus::Partly);
        assert_eq!(
            case_problems(&resolved),
            [(HookOutcome::Misses("Bash calls".into()), false)]
        );
        assert_eq!(status(&resolved, "shared"), HookStatus::RunsTimes(2));
        let shared = copies(&resolved, "shared");
        assert_eq!(shared.len(), 3);
        assert!(
            shared[2]
                .note
                .as_deref()
                .is_some_and(|note| note.contains("same handler as in ./.claude/settings.json")),
            "{shared:#?}"
        );
        assert_eq!(shared[0].origin, "managed");

        // disableAllHooks in user settings turns every hook off but the managed ones, and off is
        // not a problem.
        write(
            &user,
            &hooks(&[("SessionStart", None, &["user-s", "shared"])])
                .replace("{\"hooks\"", "{\"disableAllHooks\": true, \"hooks\""),
        );
        let resolved = fixture.resolve(&deep);
        assert_eq!(status(&resolved, "launch-s"), HookStatus::Off);
        assert_eq!(status(&resolved, "guard"), HookStatus::Runs);
        assert!(
            sentences(&resolved).is_empty(),
            "{:#?}",
            sentences(&resolved)
        );

        // An entry Claude cannot load under PreToolUse drops the whole user file; under Stop it
        // drops only itself. Invalid JSON drops the project file, shown as its own row.
        write(
            &user,
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "/fx/user-s"}]}],
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command"}]}]}}"#,
        );
        write(&project, "{ not json");
        let resolved = fixture.resolve(&deep);
        assert_eq!(status(&resolved, "user-s"), HookStatus::Dropped);
        assert_eq!(
            status(&resolved, "./.claude/settings.json"),
            HookStatus::Dropped
        );
        assert!(
            sentences(&resolved).iter().any(|sentence| sentence
                .contains("because an entry it cannot load sits under PreToolUse")),
            "{:#?}",
            sentences(&resolved)
        );
        write(
            &user,
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "/fx/user-s"}]}],
                "Stop": [{"hooks": [{"command": "/fx/untyped"}]}]}}"#,
        );
        let resolved = fixture.resolve(&deep);
        assert_eq!(status(&resolved, "user-s"), HookStatus::Runs);
        assert_eq!(status(&resolved, "untyped"), HookStatus::NeverFires);

        // An HTTP hook allowedHttpHookUrls blocks is held back, and its matcher problem stays.
        write(
            &user,
            r#"{"allowedHttpHookUrls": ["https://ok.example/*"], "hooks": {
                "SessionStart": [{"hooks": [{"type": "command", "command": "/fx/user-s"}]}],
                "PreToolUse": [{"matcher": "bash|Read", "hooks": [{"type": "http", "url": "https://blocked.example/h"}]}]}}"#,
        );
        let resolved = fixture.resolve(&deep);
        let blocked = resolved.hook("blocked.example").unwrap();
        assert_eq!(blocked.status(), HookStatus::HeldBack);
        assert_eq!(
            blocked
                .problems()
                .into_iter()
                .map(|problem| problem.outcome)
                .collect::<Vec<_>>(),
            [
                HookOutcome::DoesNotRun,
                HookOutcome::Misses("Bash calls".into())
            ]
        );
        // Untrusted, it also waits for the trust dialog: fixing the URL alone leaves it held back.
        fixture.trust(&fixture.home.join("elsewhere"));
        let resolved = fixture.resolve(&deep);
        assert_eq!(
            resolved
                .hook("blocked.example")
                .unwrap()
                .problems()
                .into_iter()
                .map(|problem| (problem.outcome, problem.interactive_only))
                .collect::<Vec<_>>(),
            [
                (HookOutcome::DoesNotRun, false),
                (HookOutcome::Misses("Bash calls".into()), false),
                (HookOutcome::DoesNotRun, true),
            ]
        );
        fixture.trust(&ws.join("sub"));

        // allowManagedHooksOnly keeps only managed hooks; a managed file that is not an object
        // stops Claude from starting at all.
        write(
            &fixture.managed.join("managed-settings.json"),
            r#"{"allowManagedHooksOnly": true}"#,
        );
        let resolved = fixture.resolve(&deep);
        assert_eq!(status(&resolved, "user-s"), HookStatus::HeldBack);
        assert_eq!(status(&resolved, "guard"), HookStatus::Runs);
        write(&fixture.managed.join("managed-settings.json"), "[]");
        let resolved = fixture.resolve(&deep);
        assert!(
            resolved
                .hooks
                .iter()
                .all(|hook| hook.status() == HookStatus::Dropped)
        );
    }

    /// mdmanager-338 §3.2: one pool for every settings file and agent frontmatter, one per
    /// plugin root, skill and the managed files; the key is the handler, not its matcher, and
    /// the exec form or an `if` makes another handler. A project agent's hooks need the root
    /// trusted even headless.
    #[test]
    fn claude_runs_a_handler_once_per_pool_and_again_per_plugin_skill_or_managed_copy() {
        let fixture = Fixture::new();
        let home = &fixture.home;
        let ws = home.join("ws");
        git_init(&ws);
        write(
            &home.join(".claude/settings.json"),
            &serde_json::json!({"hooks": {"PreToolUse": [
                {"matcher": "Bash", "hooks": [
                    {"type": "command", "command": "/fx/dup"},
                    {"type": "command", "command": "/fx/agentdup"},
                    {"type": "command", "command": "/fx/plug"},
                    {"type": "command", "command": "/fx/form a"},
                    {"type": "command", "command": "/fx/form", "args": ["a"]},
                    {"type": "command", "command": "/fx/cond"},
                    {"type": "command", "command": "/fx/cond", "if": "Bash(ls *)"}
                ]}
            ]}})
            .to_string(),
        );
        write(
            &ws.join(".claude/settings.json"),
            &hooks(&[("PreToolUse", Some("*"), &["dup"])]),
        );
        let frontmatter = |tags: &[&str]| {
            let handlers = tags
                .iter()
                .map(|tag| format!("        - type: command\n          command: /fx/{tag}\n"))
                .collect::<String>();
            format!(
                "---\nname: fm\ndescription: test\nhooks:\n  PreToolUse:\n    - matcher: Bash\n      hooks:\n{handlers}---\nBody\n"
            )
        };
        write(
            &home.join(".claude/skills/sk/SKILL.md"),
            &frontmatter(&["dup"]),
        );
        write(
            &home.join(".claude/agents/ag.md"),
            &frontmatter(&["agentdup"]),
        );
        write(
            &ws.join(".claude/agents/pag.md"),
            &frontmatter(&["project-agent"]),
        );
        let plugin = home.join(".claude/skills/sdp");
        write(
            &plugin.join(".claude-plugin/plugin.json"),
            r#"{"name": "sdp"}"#,
        );
        write(
            &plugin.join("hooks/hooks.json"),
            &hooks(&[("PreToolUse", Some("Read"), &["plug"])]),
        );
        fixture.trust(&ws);

        let resolved = fixture.resolve(&ws);
        // Settings files once, the skill again; the later settings copy notes the first.
        assert_eq!(status(&resolved, "dup"), HookStatus::RunsTimes(2));
        let dup = copies(&resolved, "dup");
        assert_eq!(dup.len(), 3);
        assert!(
            dup[1]
                .note
                .as_deref()
                .unwrap()
                .starts_with("same handler as in")
        );
        assert!(dup[2].origin.starts_with("skill"));
        assert!(dup[2].note.as_deref().unwrap().contains("skill is invoked"));
        // An agent's copy merges into the settings pool.
        assert_eq!(status(&resolved, "agentdup"), HookStatus::Runs);
        // A plugin copy whose matcher selects other tools never runs on the same call.
        assert_eq!(status(&resolved, "plug"), HookStatus::Runs);
        assert_eq!(status(&resolved, "form"), HookStatus::Runs);
        assert_eq!(status(&resolved, "cond"), HookStatus::Runs);
        assert_eq!(status(&resolved, "project-agent"), HookStatus::Runs);

        // A plugin copy that takes the same Bash call runs again.
        write(
            &plugin.join("hooks/hooks.json"),
            &hooks(&[("PreToolUse", Some("Bash|Read"), &["plug"])]),
        );
        let resolved = fixture.resolve(&ws);
        assert_eq!(status(&resolved, "plug"), HookStatus::RunsTimes(2));

        // mdmanager-371: matchers spelled apart that select one SessionEnd reason both run.
        write(
            &ws.join(".claude/settings.json"),
            &hooks(&[
                ("SessionEnd", Some("*"), &["end"]),
                ("SessionEnd", Some("^other$"), &["other"]),
                ("SessionEnd", Some("^clear$"), &["apart"]),
            ]),
        );
        write(
            &plugin.join("hooks/hooks.json"),
            &hooks(&[
                ("SessionEnd", Some(".*"), &["end"]),
                ("SessionEnd", Some("oth.*"), &["other"]),
                ("SessionEnd", Some("logout"), &["apart"]),
            ]),
        );
        let resolved = fixture.resolve(&ws);
        assert_eq!(status(&resolved, "end"), HookStatus::RunsTimes(2));
        assert_eq!(status(&resolved, "other"), HookStatus::RunsTimes(2));
        assert_eq!(status(&resolved, "apart"), HookStatus::Runs);

        // Trusting a folder below the root is not enough for a project agent, even headless.
        fixture.trust(&ws.join("sub"));
        fs::create_dir_all(ws.join("sub")).unwrap();
        let resolved = fixture.resolve(&ws);
        let agent = copies(&resolved, "project-agent");
        assert_eq!(agent[0].status(), HookStatus::HeldBack);
        assert!(!agent[0].gate.as_ref().unwrap().interactive_only);
    }

    /// mdmanager-338 §1.2 and §3.4: an enabled installed plugin loads from the first install
    /// record that applies here, a `directory` marketplace's from its source folder; a plugin
    /// turned off, or installed only for another folder, does not run; an entry Claude cannot
    /// load under a guard event drops the whole plugin; skills-dir plugins run, a project one
    /// only in a trusted folder.
    #[test]
    fn claude_loads_enabled_plugins_from_the_install_record_that_applies_here() {
        let fixture = Fixture::new();
        let home = &fixture.home;
        let ws = home.join("ws");
        git_init(&ws);
        let cache = home.join(".claude/plugins/cache");
        let plugin = |root: &Path, tag: &str| {
            write(
                &root.join("hooks/hooks.json"),
                &hooks(&[("UserPromptSubmit", None, &[tag])]),
            );
        };
        plugin(&cache.join("good-user"), "good-user");
        plugin(&cache.join("good-other"), "good-other");
        plugin(&cache.join("off"), "off");
        plugin(&cache.join("scoped"), "scoped");
        plugin(&cache.join("dir-cache"), "dir-cache");
        plugin(&home.join("mkt/dir"), "dir-source");
        write(
            &home.join("mkt/.claude-plugin/marketplace.json"),
            r#"{"name": "local", "plugins": [{"name": "dir", "source": "./dir"}]}"#,
        );
        write(
            &cache.join("broken/hooks/hooks.json"),
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "/fx/broken-stop"}]}],
                "PreToolUse": [{"hooks": [{"type": "command", "timeout": "x", "command": "/fx/broken-pre"}]}]}}"#,
        );
        let record = |scope: &str, project: Option<&Path>, folder: &str| {
            let mut record = serde_json::json!({
                "scope": scope,
                "installPath": cache.join(folder).display().to_string(),
            });
            if let Some(project) = project {
                record["projectPath"] = Value::from(project.display().to_string());
            }
            record
        };
        let elsewhere = home.join("elsewhere");
        write(
            &home.join(".claude/plugins/installed_plugins.json"),
            &serde_json::json!({"version": 2, "plugins": {
                "good@mkt": [record("project", Some(&elsewhere), "good-other"), record("user", None, "good-user")],
                "off@mkt": [record("user", None, "off")],
                "scoped@mkt": [record("project", Some(&elsewhere), "scoped")],
                "dir@local": [record("user", None, "dir-cache")],
                "broken@mkt": [record("user", None, "broken")],
            }})
            .to_string(),
        );
        write(
            &home.join(".claude/plugins/known_marketplaces.json"),
            &serde_json::json!({"local": {"source": {"source": "directory", "path": home.join("mkt").display().to_string()}}}).to_string(),
        );
        write(
            &home.join(".claude/settings.json"),
            r#"{"enabledPlugins": {"good@mkt": true, "off@mkt": false, "dir@local": true, "broken@mkt": true}}"#,
        );
        let sub = ws.join("sub");
        write(
            &sub.join(".claude/settings.json"),
            r#"{"enabledPlugins": {"scoped@mkt": true}}"#,
        );
        plugin(&home.join(".claude/skills/user-sd"), "user-sd");
        write(
            &home.join(".claude/skills/user-sd/.claude-plugin/plugin.json"),
            r#"{"name": "user-sd"}"#,
        );
        plugin(&sub.join(".claude/skills/project-sd"), "project-sd");
        write(
            &sub.join(".claude/skills/project-sd/.claude-plugin/plugin.json"),
            r#"{"name": "project-sd"}"#,
        );
        // A launch-directory trust entry passes the interactive check, not a project plugin's.
        fixture.trust(&sub);

        let resolved = fixture.resolve(&sub);
        assert_eq!(status(&resolved, "good-user"), HookStatus::Runs);
        assert!(resolved.hook("good-other").is_none());
        assert_eq!(status(&resolved, "off"), HookStatus::Off);
        assert_eq!(status(&resolved, "scoped"), HookStatus::HeldBack);
        assert!(
            copies(&resolved, "scoped")[0]
                .gate
                .as_ref()
                .unwrap()
                .reason
                .contains("isn't installed for this folder")
        );
        assert_eq!(status(&resolved, "dir-source"), HookStatus::Runs);
        assert!(resolved.hook("dir-cache").is_none());
        assert_eq!(status(&resolved, "broken-stop"), HookStatus::Dropped);
        assert!(
            sentences(&resolved)
                .iter()
                .any(|sentence| sentence.contains("Claude refuses the whole broken@mkt plugin")),
            "{:#?}",
            sentences(&resolved)
        );
        assert_eq!(status(&resolved, "user-sd"), HookStatus::Runs);
        assert_eq!(status(&resolved, "project-sd"), HookStatus::HeldBack);
        assert_eq!(
            copies(&resolved, "user-sd")[0].origin,
            "plugin user-sd@skills-dir"
        );
    }
}
