//! Grok Build's hook sources, modeled on Grok Build 2.0.9: its bundled guides (`10-hooks.md`,
//! `09-plugins.md`) and observed `grok inspect --json` rows and headless runs. Context reports
//! which hooks Grok runs in the launch directory; mdmanager never edits or deploys hook settings.
//!
//! Unsupported: `managed_config.toml`, `requirements.toml` and `/etc/grok` hooks,
//! `allow_managed_hooks_only`, `hooks-paths`, agent frontmatter `hooks:`, per-hook disables in
//! `~/.grok/disabled-hooks`, `[plugins] paths`, `.claude/plugins/`, plugin IDs in
//! `[plugins] enabled`, plugin manifests that move `hooks/hooks.json`, installed repositories
//! holding several plugins, and Cursor's matcher, field-type and symlink checks on `hooks.json`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::grok::{
    GrokCompatCell, GrokSettings, grok_file_identity, grok_folder_trusted, grok_home_display,
    grok_settings, grok_workspace_root,
};
use super::{ancestors_from, display_path};
use crate::config::Paths;

/// The runtime whose settings format a Grok hook file uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GrokHookVendor {
    Grok,
    Claude,
    Cursor,
    Plugin,
}

impl GrokHookVendor {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Grok => "Grok",
            Self::Claude => "Claude",
            Self::Cursor => "Cursor",
            Self::Plugin => "plugin",
        }
    }

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Grok => "grok",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Plugin => "plugin",
        }
    }
}

/// One hook file that registers hooks for a session, or that Grok cannot parse, listed in
/// Grok's order: the first copy of a command in this order is the one Grok runs.
#[derive(Clone, Debug)]
pub(crate) struct GrokHookSource {
    pub(crate) path: PathBuf,
    pub(crate) display: String,
    pub(crate) vendor: GrokHookVendor,
    /// The plugin's name, for a plugin's `hooks/hooks.json`.
    pub(crate) plugin: Option<String>,
    /// Why Grok runs nothing from this file: folder trust, a compatibility cell, a plugin that
    /// is off, the same file loaded earlier, or a file Grok cannot parse.
    pub(crate) skipped: Option<String>,
    pub(crate) handlers: Vec<GrokHookHandler>,
    pub(crate) content: Arc<str>,
}

/// One handler a hook file registers for one event.
#[derive(Clone, Debug)]
pub(crate) struct GrokHookHandler {
    /// Grok's event name, such as `SessionStart`, or the file's own key for an event Grok does
    /// not know.
    pub(crate) event: String,
    pub(crate) matcher: Option<String>,
    /// The command followed by its `args`, or an HTTP handler's URL.
    pub(crate) command: String,
    /// Why Grok does not run this handler although its file loads.
    pub(crate) skipped: Option<String>,
    /// What makes two handlers the same for Grok's run-once rule; `None` for handlers that
    /// never merge (plugins') and for Cursor's own entries, which are compared by shell words.
    identity: Option<String>,
    cursor_entry: bool,
}

impl GrokHookSource {
    /// Why `handler` does not run, if it does not: the file's reason first, then its own.
    pub(crate) fn handler_reason<'a>(&'a self, handler: &'a GrokHookHandler) -> Option<&'a str> {
        self.skipped.as_deref().or(handler.skipped.as_deref())
    }

    pub(crate) fn running_handlers(&self) -> usize {
        self.handlers
            .iter()
            .filter(|handler| self.handler_reason(handler).is_none())
            .count()
    }

    /// `runs` when at least one handler runs, otherwise `not run`.
    pub(crate) fn status(&self) -> &'static str {
        if self.running_handlers() > 0 {
            "runs"
        } else {
            "not run"
        }
    }
}

/// Grok's hook events, with the Claude and Cursor names Grok maps onto them. Names compare
/// ignoring case and underscores, so `SessionStart`, `sessionStart` and `session_start` match.
const GROK_HOOK_EVENTS: [(&str, &str); 25] = [
    ("sessionstart", "SessionStart"),
    ("sessionend", "SessionEnd"),
    ("userpromptsubmit", "UserPromptSubmit"),
    ("pretooluse", "PreToolUse"),
    ("posttooluse", "PostToolUse"),
    ("posttoolusefailure", "PostToolUseFailure"),
    ("permissiondenied", "PermissionDenied"),
    ("stop", "Stop"),
    ("stopfailure", "StopFailure"),
    ("stopcancelled", "StopCancelled"),
    ("notification", "Notification"),
    ("subagentstart", "SubagentStart"),
    ("subagentstop", "SubagentStop"),
    ("subagentend", "SubagentStop"),
    ("precompact", "PreCompact"),
    ("postcompact", "PostCompact"),
    ("beforeshellexecution", "PreToolUse"),
    ("beforemcpexecution", "PreToolUse"),
    ("beforereadfile", "PreToolUse"),
    ("aftershellexecution", "PostToolUse"),
    ("aftermcpexecution", "PostToolUse"),
    ("afterfileedit", "PostToolUse"),
    ("afteragentresponse", "PostToolUse"),
    ("afteragentthought", "PostToolUse"),
    ("beforesubmitprompt", "UserPromptSubmit"),
];

fn grok_hook_event(key: &str) -> Option<&'static str> {
    let folded = key.replace('_', "").to_ascii_lowercase();
    GROK_HOOK_EVENTS
        .iter()
        .find(|(name, _)| *name == folded)
        .map(|(_, event)| *event)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum HookFileFormat {
    /// `[[hooks.<Event>]]` tables in `config.toml`.
    Toml,
    Json,
}

/// One file Grok may read hooks from, before parsing.
struct HookFile {
    path: PathBuf,
    vendor: GrokHookVendor,
    format: HookFileFormat,
    plugin: Option<String>,
    /// A project file, which needs the workspace folder trusted.
    project: bool,
    /// `~/.cursor/hooks.json` or the project root's: the only files whose Cursor entries run.
    cursor_entries: bool,
    /// A reason decided before reading, such as a plugin that is off.
    skipped: Option<String>,
}

impl HookFile {
    fn new(path: PathBuf, vendor: GrokHookVendor, project: bool) -> Self {
        Self {
            path,
            vendor,
            format: HookFileFormat::Json,
            plugin: None,
            project,
            cursor_entries: false,
            skipped: None,
        }
    }
}

/// Where Grok looks for hooks: fixed file names (present or not) and the `hooks/` directories
/// whose top-level `*.json` files it reads.
struct GrokHookLayout {
    files: Vec<HookFile>,
    directories: Vec<PathBuf>,
}

/// `*.json` files directly inside `directory`, alphabetical.
fn grok_hook_json_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && path.is_file()
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// The directories from the workspace root to the launch directory whose project hook files
/// Grok reads; none when launched in the home folder or at the filesystem root.
fn grok_hook_project_dirs(root: &Path, directory: &Path, paths: &Paths) -> Vec<PathBuf> {
    let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_owned());
    if canonical.parent().is_none() || fs::canonicalize(&paths.home).ok() == Some(canonical) {
        return Vec::new();
    }
    ancestors_from(root, directory)
}

/// A plugin directory's name: `plugin.json`'s `name`, or the folder name.
fn grok_plugin_name(directory: &Path) -> String {
    fs::read_to_string(directory.join("plugin.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|manifest| manifest.get("name")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| {
            directory
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// Plugins with a `hooks/hooks.json`: installed ones from the registry, then those copied into
/// `$GROK_HOME/plugins/` and the workspace root's `.grok/plugins/`. Each is off until
/// `[plugins] enabled` names it; installing adds it there.
fn grok_plugin_hook_files(settings: &GrokSettings, project_root: Option<&Path>) -> Vec<HookFile> {
    let mut plugins = Vec::new();
    let registry = fs::read_to_string(settings.home.join("installed-plugins/registry.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    for repository in registry
        .as_ref()
        .and_then(|registry| registry.get("repos")?.as_object())
        .into_iter()
        .flat_map(|repos| repos.values())
    {
        let (Some(path), Some(names)) = (
            repository.get("path").and_then(Value::as_str),
            repository.get("plugins").and_then(Value::as_object),
        ) else {
            continue;
        };
        if let [name] = names.keys().collect::<Vec<_>>()[..] {
            plugins.push((PathBuf::from(path), name.clone(), false));
        }
    }
    let mut copied = |plugins_dir: PathBuf, project: bool| {
        let mut directories = fs::read_dir(plugins_dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>();
        directories.sort();
        for directory in directories {
            let name = grok_plugin_name(&directory);
            plugins.push((directory, name, project));
        }
    };
    copied(settings.home.join("plugins"), false);
    if let Some(root) = project_root {
        copied(root.join(".grok/plugins"), true);
    }
    plugins
        .into_iter()
        .filter(|(directory, _, _)| directory.join("hooks/hooks.json").is_file())
        .map(|(directory, name, project)| {
            let skipped = if settings.disabled_plugins.contains(&name) {
                Some(format!("[plugins] disabled lists the {name} plugin"))
            } else if !settings.enabled_plugins.contains(&name) {
                Some(format!(
                    "the {name} plugin is off until [plugins] enabled lists it"
                ))
            } else {
                None
            };
            HookFile {
                plugin: Some(name),
                skipped,
                ..HookFile::new(
                    directory.join("hooks/hooks.json"),
                    GrokHookVendor::Plugin,
                    project,
                )
            }
        })
        .collect()
}

/// Every hook file Grok reads for a session launched in `directory`, in Grok's order:
/// `config.toml`, `$GROK_HOME/hooks/*.json`, `~/.claude/settings.json` and
/// `settings.local.json`, `~/.cursor/hooks.json`, then for each directory from the workspace
/// root to the launch directory its `.claude/settings*.json`, `.grok/hooks/*.json` and
/// `.cursor/hooks.json`, then plugins.
fn grok_hook_layout(
    settings: &GrokSettings,
    root: &Path,
    directory: &Path,
    paths: &Paths,
) -> GrokHookLayout {
    use GrokHookVendor::*;
    let mut layout = GrokHookLayout {
        files: vec![HookFile {
            format: HookFileFormat::Toml,
            ..HookFile::new(settings.home.join("config.toml"), Grok, false)
        }],
        directories: Vec::new(),
    };
    let hook_directory = |layout: &mut GrokHookLayout, directory: PathBuf, project: bool| {
        layout.files.extend(
            grok_hook_json_files(&directory)
                .into_iter()
                .map(|path| HookFile::new(path, Grok, project)),
        );
        layout.directories.push(directory);
    };
    hook_directory(&mut layout, settings.home.join("hooks"), false);
    for name in ["settings.json", "settings.local.json"] {
        layout.files.push(HookFile::new(
            paths.home.join(".claude").join(name),
            Claude,
            false,
        ));
    }
    layout.files.push(HookFile {
        cursor_entries: true,
        ..HookFile::new(paths.home.join(".cursor/hooks.json"), Cursor, false)
    });
    let project_dirs = grok_hook_project_dirs(root, directory, paths);
    for ancestor in &project_dirs {
        for name in ["settings.json", "settings.local.json"] {
            layout.files.push(HookFile::new(
                ancestor.join(".claude").join(name),
                Claude,
                true,
            ));
        }
        hook_directory(&mut layout, ancestor.join(".grok/hooks"), true);
        layout.files.push(HookFile {
            cursor_entries: ancestor == root,
            ..HookFile::new(ancestor.join(".cursor/hooks.json"), Cursor, true)
        });
    }
    layout.files.extend(grok_plugin_hook_files(
        settings,
        project_dirs.first().map(PathBuf::as_path),
    ));
    layout
}

/// Files and `hooks/` directories the TUI watches so a hook change reloads Context: every
/// fixed-name hook file Grok probes, present or not, plus the plugin registry.
pub(crate) fn grok_hook_watch_paths(
    paths: &Paths,
    directory: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let settings = grok_settings(paths);
    let (root, _) = grok_workspace_root(directory, paths);
    let layout = grok_hook_layout(&settings, &root, directory, paths);
    let mut files = layout
        .files
        .into_iter()
        .map(|file| file.path)
        .collect::<Vec<_>>();
    files.push(settings.home.join("installed-plugins/registry.json"));
    (files, layout.directories)
}

/// How a relative command resolves, so copies Grok runs once compare equal: a bare name runs
/// the file beside its hook file when there is one, and a relative path in a Claude settings
/// file resolves from the workspace root, in any other file from the file's folder. Shell text
/// and absolute paths stay as written.
fn grok_hook_command_identity(command: &str, file: &HookFile, workspace_root: &Path) -> String {
    let command = command.trim();
    if command.contains(char::is_whitespace) || command.starts_with(['/', '~', '$', '"', '\'']) {
        return command.to_owned();
    }
    let folder = file.path.parent().unwrap_or(Path::new("/"));
    if command.contains('/') {
        let base = if file.vendor == GrokHookVendor::Claude {
            workspace_root
        } else {
            folder
        };
        return base.join(command).display().to_string();
    }
    let beside = folder.join(command);
    if beside.is_file() {
        beside.display().to_string()
    } else {
        command.to_owned()
    }
}

/// Why Cursor refuses a `hooks.json` whose own entries Grok would otherwise run.
fn cursor_hook_file_refusal(
    document: &Value,
    hooks: &serde_json::Map<String, Value>,
) -> Option<String> {
    let items = hooks
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .collect::<Vec<_>>();
    let groups = items.iter().any(|item| item.get("hooks").is_some());
    let entries = items.iter().any(|item| item.get("hooks").is_none());
    if !entries {
        return None;
    }
    if groups {
        return Some("Cursor refuses a hooks.json that mixes matcher groups with its own entries, so Grok runs none of its entries".into());
    }
    if document
        .get("version")
        .and_then(Value::as_u64)
        .is_none_or(|version| version == 0)
    {
        return Some("Cursor refuses a hooks.json without a positive integer `version`, so Grok runs none of its entries".into());
    }
    None
}

/// Whether a `SessionStart` matcher selects a start source Grok sends: `new` for a fresh session
/// or `load` for a reopened one. A matcher of plain names lists them, split by `|` or `,`;
/// anything else is a regular expression. One the `regex` crate cannot compile, such as a
/// lookaround Grok's fancy-regex accepts, counts as matching.
fn grok_session_start_matches(matcher: &str) -> bool {
    let names = matcher
        .chars()
        .all(|character| character.is_alphanumeric() || "_- ,|".contains(character));
    if names {
        return matcher
            .split(['|', ','])
            .map(str::trim)
            .any(|name| name == "new" || name == "load");
    }
    regex::Regex::new(matcher).map_or(true, |regex| {
        regex.is_match("new") || regex.is_match("load")
    })
}

/// A handler inside a matcher group.
fn grok_hook_handler(
    handler: &Value,
    key: &str,
    event: Option<&'static str>,
    matcher: Option<String>,
    file: &HookFile,
    workspace_root: &Path,
) -> GrokHookHandler {
    let kind = handler.get("type").and_then(Value::as_str).unwrap_or("");
    let text = |field: &str| handler.get(field).and_then(Value::as_str).unwrap_or("");
    let command = match kind {
        "http" => text("url").to_owned(),
        _ => {
            let args = handler
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned);
            std::iter::once(grok_hook_label(handler))
                .chain(args)
                .collect::<Vec<_>>()
                .join(" ")
        }
    };
    let asks_for_if = handler.get("if").is_some_and(|value| match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => true,
    });
    let skipped = if event.is_none() {
        Some(format!("Grok does not know the {key} event"))
    } else if !matches!(kind, "command" | "http") {
        Some(format!(
            "Grok runs only command and http handlers, not {}",
            if kind.is_empty() {
                "one without a type"
            } else {
                kind
            }
        ))
    } else if asks_for_if {
        Some("Grok skips a handler that sets `if`".into())
    } else if event == Some("SessionStart")
        && matcher
            .as_deref()
            .is_some_and(|matcher| !grok_session_start_matches(matcher))
    {
        Some("Grok's SessionStart matcher sees only new or load, never Claude's startup, resume, clear or compact, so this matcher never fires".into())
    } else {
        None
    };
    let identity = (file.vendor != GrokHookVendor::Plugin).then(|| {
        let target = if kind == "http" {
            command.clone()
        } else {
            grok_hook_command_identity(text("command"), file, workspace_root)
        };
        format!(
            "{}\u{0}{target}\u{0}{}\u{0}{}",
            event.unwrap_or(key),
            handler
                .get("args")
                .map(Value::to_string)
                .unwrap_or_default(),
            handler.get("env").map(Value::to_string).unwrap_or_default(),
        )
    });
    GrokHookHandler {
        event: event.unwrap_or(key).to_owned(),
        matcher,
        command,
        skipped,
        identity,
        cursor_entry: false,
    }
}

/// A handler's or entry's `command`; a prompt handler, which has none, shows its prompt.
fn grok_hook_label(handler: &Value) -> String {
    let field = |name: &str| {
        handler
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    field("command").map_or_else(
        || {
            field("prompt").map_or_else(
                || "(no command)".into(),
                |prompt| format!("prompt: {prompt}"),
            )
        },
        str::to_owned,
    )
}

/// One of Cursor's own entries, written straight under an event without a `hooks` list.
fn cursor_hook_entry(
    entry: &Value,
    key: &str,
    event: Option<&'static str>,
    file: &HookFile,
    refusal: Option<&str>,
    settings: &GrokSettings,
) -> GrokHookHandler {
    let command = grok_hook_label(entry);
    let skipped = if event.is_none() {
        Some(format!("Grok does not know the {key} event"))
    } else if !settings.cursor_hook_entries {
        Some("Grok runs Cursor's own entries only while [features] cursor_hook_entries is on (off by default; GROK_CURSOR_HOOK_ENTRIES=1 turns it on)".into())
    } else if key != "preToolUse" {
        Some("Grok runs Cursor's own entries only under preToolUse".into())
    } else if !file.cursor_entries {
        Some("Grok runs Cursor's own entries only from ~/.cursor/hooks.json or the project root's .cursor/hooks.json".into())
    } else if let Some(refusal) = refusal {
        Some(refusal.to_owned())
    } else if entry.get("type").and_then(Value::as_str) == Some("prompt") {
        Some("Grok does not run Cursor prompt entries yet".into())
    } else {
        None
    };
    GrokHookHandler {
        event: event.unwrap_or(key).to_owned(),
        matcher: entry
            .get("matcher")
            .and_then(Value::as_str)
            .filter(|matcher| !matcher.is_empty() && *matcher != "*")
            .map(str::to_owned),
        command,
        skipped,
        identity: None,
        cursor_entry: true,
    }
}

/// The handlers a hook file registers; `Err` when Grok cannot parse it. A blank file, or one
/// without a `hooks` object, registers none.
fn grok_hook_handlers(
    file: &HookFile,
    content: &str,
    settings: &GrokSettings,
    workspace_root: &Path,
) -> Result<Vec<GrokHookHandler>, String> {
    let content = content.trim_start_matches('\u{feff}');
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let document = match file.format {
        HookFileFormat::Json => {
            serde_json::from_str::<Value>(content).map_err(|error| error.to_string())?
        }
        HookFileFormat::Toml => {
            let table =
                toml::from_str::<toml::Table>(content).map_err(|error| error.to_string())?;
            serde_json::to_value(table).map_err(|error| error.to_string())?
        }
    };
    let Some(hooks) = document.get("hooks") else {
        return Ok(Vec::new());
    };
    let Some(hooks) = hooks.as_object() else {
        return Err("`hooks` is not an object".into());
    };
    let refusal = (file.vendor == GrokHookVendor::Cursor)
        .then(|| cursor_hook_file_refusal(&document, hooks))
        .flatten();
    let mut handlers = Vec::new();
    for (key, items) in hooks {
        let event = grok_hook_event(key);
        for item in items.as_array().into_iter().flatten() {
            if let Some(group) = item.get("hooks").and_then(Value::as_array) {
                let matcher = item
                    .get("matcher")
                    .and_then(Value::as_str)
                    .filter(|matcher| !matcher.is_empty() && *matcher != "*")
                    .map(str::to_owned);
                handlers.extend(group.iter().map(|handler| {
                    grok_hook_handler(handler, key, event, matcher.clone(), file, workspace_root)
                }));
            } else if file.vendor == GrokHookVendor::Cursor {
                handlers.push(cursor_hook_entry(
                    item,
                    key,
                    event,
                    file,
                    refusal.as_deref(),
                    settings,
                ));
            } else {
                handlers.push(GrokHookHandler {
                    event: event.unwrap_or(key).to_owned(),
                    matcher: None,
                    command: grok_hook_label(item),
                    skipped: Some(
                        "an entry without a `hooks` list is a load error; Grok never runs it"
                            .into(),
                    ),
                    identity: None,
                    cursor_entry: false,
                });
            }
        }
    }
    Ok(handlers)
}

/// Marks every copy after the first of a handler Grok runs once, and every Cursor entry whose
/// command another running hook already runs. Returns one duplicate warning per command.
fn mark_grok_hook_duplicates(sources: &mut [GrokHookSource]) -> Vec<String> {
    // (source, handler) of each running handler that can merge, in Grok's order.
    let running = |sources: &[GrokHookSource]| {
        sources
            .iter()
            .enumerate()
            .flat_map(|(source_index, source)| {
                source
                    .handlers
                    .iter()
                    .enumerate()
                    .filter(move |(_, handler)| source.handler_reason(handler).is_none())
                    .map(move |(handler_index, _)| (source_index, handler_index))
            })
            .collect::<Vec<_>>()
    };
    let mut first: HashMap<String, (usize, usize)> = HashMap::new();
    // Each runner's (source, handler) with the sources of the copies it stands for.
    let mut copies: Vec<((usize, usize), Vec<usize>)> = Vec::new();
    let mut record = |runner: (usize, usize), copy: usize| match copies
        .iter_mut()
        .find(|(candidate, _)| *candidate == runner)
    {
        Some((_, sources)) => sources.push(copy),
        None => copies.push((runner, vec![copy])),
    };
    for (source_index, handler_index) in running(sources) {
        let Some(identity) = sources[source_index].handlers[handler_index]
            .identity
            .clone()
        else {
            continue;
        };
        match first.get(&identity) {
            Some(&runner) => {
                sources[source_index].handlers[handler_index].skipped = Some(format!(
                    "same command as in {}; Grok runs it once, from there",
                    sources[runner.0].display
                ));
                record(runner, source_index);
            }
            None => {
                first.insert(identity, (source_index, handler_index));
            }
        }
    }
    // A Cursor entry gives way to any other running hook with the same shell words.
    let running_now = running(sources);
    for &(source_index, handler_index) in &running_now {
        let entry = &sources[source_index].handlers[handler_index];
        if !entry.cursor_entry {
            continue;
        }
        let words = entry.command.split_whitespace().collect::<Vec<_>>();
        let runner = running_now
            .iter()
            .copied()
            .find(|&(other_source, other_handler)| {
                let other = &sources[other_source].handlers[other_handler];
                !other.cursor_entry
                    && sources[other_source].vendor != GrokHookVendor::Plugin
                    && other.event == entry.event
                    && other.command.split_whitespace().eq(words.iter().copied())
            });
        if let Some(runner) = runner {
            sources[source_index].handlers[handler_index].skipped = Some(format!(
                "Grok runs the same command from {} instead",
                sources[runner.0].display
            ));
            record(runner, source_index);
        }
    }
    copies
        .into_iter()
        .map(|((source_index, handler_index), others)| {
            let runner = &sources[source_index];
            let handler = &runner.handlers[handler_index];
            let mut seen = HashSet::new();
            let others = others
                .into_iter()
                .filter(|index| seen.insert(*index))
                .map(|index| sources[index].display.as_str())
                .collect::<Vec<_>>();
            format!(
                "Grok runs the {} hook `{}` once, from {}; it is also registered in {}",
                handler.event,
                handler.command,
                runner.display,
                grok_join_names(&others)
            )
        })
        .collect()
}

fn grok_join_names(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// Grok's hook sources for a session launched in `directory`, in Grok's order, with warnings
/// for Claude and Cursor hooks that run under Grok, commands registered in several sources,
/// and an untrusted folder holding back an interactive session's hooks.
pub(super) fn resolve_grok_hooks(
    settings: &GrokSettings,
    directory: &Path,
    paths: &Paths,
) -> (Vec<GrokHookSource>, Vec<String>) {
    let (root, in_repo) = grok_workspace_root(directory, paths);
    let trusted = grok_folder_trusted(settings, &root, in_repo, paths);
    // The launch directory's own spelling, ".", would not say which folder to trust.
    let root_display = grok_home_display(&root, paths);
    let trust_file = grok_home_display(&settings.home.join("trusted_folders.toml"), paths);
    let mut loaded = HashMap::new();
    let mut sources = Vec::new();
    for file in grok_hook_layout(settings, &root, directory, paths).files {
        let Ok(content) = fs::read_to_string(&file.path) else {
            continue;
        };
        let display = display_path(&file.path, paths, directory);
        let cell = match file.vendor {
            GrokHookVendor::Claude => Some(GrokCompatCell::ClaudeHooks),
            GrokHookVendor::Cursor => Some(GrokCompatCell::CursorHooks),
            GrokHookVendor::Grok | GrokHookVendor::Plugin => None,
        };
        let identity = grok_file_identity(&file.path);
        let mut skipped = file.skipped.clone().or_else(|| {
            if let Some(reason) = cell.and_then(|cell| settings.disabled_reason(cell)) {
                Some(reason.to_owned())
            } else if file.project && !trusted {
                Some(format!(
                    "Grok skips project hooks until {root_display} is trusted in {trust_file}"
                ))
            } else {
                identity
                    .as_ref()
                    .and_then(|identity| loaded.get(identity))
                    .map(|original: &String| format!("same file as {original}; Grok loads it once"))
            }
        });
        let handlers = match grok_hook_handlers(&file, &content, settings, &root) {
            // A file that registers no hooks, such as a settings file without `hooks`, is no
            // hook source.
            Ok(handlers) if handlers.is_empty() => continue,
            Ok(handlers) => handlers,
            Err(error) => {
                skipped.get_or_insert(format!("Grok cannot parse this file: {error}"));
                Vec::new()
            }
        };
        if skipped.is_none()
            && let Some(identity) = identity
        {
            loaded.insert(identity, display.clone());
        }
        sources.push(GrokHookSource {
            path: file.path,
            display,
            vendor: file.vendor,
            plugin: file.plugin,
            skipped,
            handlers,
            content: content.into(),
        });
    }

    let mut warnings = Vec::new();
    for (vendor, cell, variable) in [
        (
            GrokHookVendor::Claude,
            "[compat.claude] hooks",
            "GROK_CLAUDE_HOOKS_ENABLED",
        ),
        (
            GrokHookVendor::Cursor,
            "[compat.cursor] hooks",
            "GROK_CURSOR_HOOKS_ENABLED",
        ),
    ] {
        let running = sources
            .iter()
            .filter(|source| source.vendor == vendor && source.running_handlers() > 0)
            .map(|source| source.display.as_str())
            .collect::<Vec<_>>();
        if running.is_empty() {
            continue;
        }
        let marker = match vendor {
            GrokHookVendor::Claude => "no Claude marker such as CLAUDECODE",
            _ => "no sign of Grok in their input",
        };
        warnings.push(format!(
            "Grok runs {} hooks from {}: they run with CLAUDE_PROJECT_DIR set and {marker}, so a hook cannot tell it runs under Grok unless it checks GROK_AGENT or GROK_HOOK_EVENT; {cell} = false or {variable}=0 turns them off",
            vendor.label(),
            grok_join_names(&running),
        ));
    }
    warnings.extend(mark_grok_hook_duplicates(&mut sources));
    if !trusted && sources.iter().any(|source| source.running_handlers() > 0) {
        warnings.push(format!(
            "Grok waits until {root_display} is trusted in {trust_file} before an interactive session runs your own hooks; headless grok -p runs them anyway"
        ));
    }
    (sources, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::grok::grok_settings;
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// A hook file with one matcher group per event, each running `/bin/h.sh LABEL`.
    fn hook_json(events: &[(&str, &[&str])]) -> String {
        let events = events
            .iter()
            .map(|(event, labels)| {
                let handlers = labels
                    .iter()
                    .map(|label| format!(r#"{{"type":"command","command":"/bin/h.sh {label}"}}"#))
                    .collect::<Vec<_>>()
                    .join(",");
                format!(r#""{event}":[{{"hooks":[{handlers}]}}]"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(r#"{{"hooks":{{{events}}}}}"#)
    }

    fn handler<'a>(
        sources: &'a [GrokHookSource],
        display: &str,
        label: &str,
    ) -> (&'a GrokHookSource, &'a GrokHookHandler) {
        let source = sources
            .iter()
            .find(|source| source.display == display)
            .unwrap_or_else(|| panic!("{display}"));
        let handler = source
            .handlers
            .iter()
            .find(|handler| handler.command.ends_with(label))
            .unwrap_or_else(|| panic!("{display} {label}"));
        (source, handler)
    }

    fn reason<'a>(sources: &'a [GrokHookSource], display: &str, label: &str) -> Option<&'a str> {
        let (source, handler) = handler(sources, display, label);
        source.handler_reason(handler)
    }

    #[test]
    fn grok_reports_hook_sources_in_order_and_explains_what_does_not_run() {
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
        let config = "[[hooks.SessionStart]]\nhooks = [{ type = \"command\", command = \"/bin/h.sh config\" }, { type = \"command\", command = \"/bin/h.sh dup\" }]\n\n[plugins]\nenabled = [\"marker\"]\n";
        write(&home.join(".grok/config.toml"), config);
        write(
            &home.join(".grok/hooks/b.json"),
            &hook_json(&[("SessionStart", &["grok-user", "dup"])]),
        );
        write(
            &home.join(".grok/hooks/a.json"),
            &hook_json(&[("PreToolUse", &["guard"])]),
        );
        write(
            &home.join(".claude/settings.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/bin/h.sh claude-user"},{"type":"command","command":"/bin/h.sh dup"}]}],"Stop":[{"hooks":[{"type":"prompt","prompt":"check"}]}],"PermissionRequest":[{"hooks":[{"type":"command","command":"/bin/h.sh unknown"}]}]}}"#,
        );
        write(
            &home.join(".claude/settings.local.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/bin/h.sh claude-local"}]},{"matcher":"startup|resume","hooks":[{"type":"command","command":"/bin/h.sh claude-startup"}]},{"matcher":"^(startup|compact)$","hooks":[{"type":"command","command":"/bin/h.sh claude-regex"}]},{"matcher":"^(new|startup)$","hooks":[{"type":"command","command":"/bin/h.sh claude-new"}]}]}}"#,
        );
        write(
            &home.join(".cursor/hooks.json"),
            r#"{"version":1,"hooks":{"preToolUse":[{"command":"/bin/h.sh guard"}],"sessionStart":[{"command":"/bin/h.sh cursor-entry"}]}}"#,
        );
        write(
            &repo.join(".claude/settings.json"),
            &hook_json(&[("SessionStart", &["claude-project"])]),
        );
        write(
            &repo.join(".grok/hooks/p.json"),
            &hook_json(&[("session_start", &["grok-project", "dup"])]),
        );
        write(
            &repo.join(".cursor/hooks.json"),
            &hook_json(&[("sessionStart", &["cursor-project"])]),
        );
        write(
            &cwd.join(".grok/hooks/s.json"),
            &hook_json(&[("SessionStart", &["grok-sub"])]),
        );
        let installed = home.join(".grok/installed-plugins/marker-1");
        write(
            &home.join(".grok/installed-plugins/registry.json"),
            &format!(
                r#"{{"version":1,"repos":{{"marker-1":{{"path":{:?},"plugins":{{"marker":{{}}}}}}}}}}"#,
                installed.display().to_string()
            ),
        );
        write(
            &installed.join("hooks/hooks.json"),
            &hook_json(&[("SessionStart", &["dup"])]),
        );
        write(
            &home.join(".grok/plugins/idle/hooks/hooks.json"),
            &hook_json(&[("Stop", &["idle"])]),
        );
        let resolve = || resolve_grok_hooks(&grok_settings(&paths), &cwd, &paths);

        // Untrusted: project files wait for folder trust; your own hooks still run headless.
        let (sources, warnings) = resolve();
        assert!(
            reason(&sources, "~/work/repo/.grok/hooks/p.json", "grok-project")
                .is_some_and(|reason| reason.contains("trusted_folders.toml"))
        );
        assert_eq!(reason(&sources, "~/.grok/hooks/b.json", "grok-user"), None);
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("interactive"))
        );

        write(
            &home.join(".grok/trusted_folders.toml"),
            &format!(
                "[folders.{:?}]\ntrusted = true\n",
                repo.display().to_string()
            ),
        );
        let (sources, warnings) = resolve();
        let order = sources
            .iter()
            .map(|source| source.display.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            order,
            [
                "~/.grok/config.toml",
                "~/.grok/hooks/a.json",
                "~/.grok/hooks/b.json",
                "~/.claude/settings.json",
                "~/.claude/settings.local.json",
                "~/.cursor/hooks.json",
                "~/work/repo/.claude/settings.json",
                "~/work/repo/.grok/hooks/p.json",
                "~/work/repo/.cursor/hooks.json",
                "./.grok/hooks/s.json",
                "~/.grok/installed-plugins/marker-1/hooks/hooks.json",
                "~/.grok/plugins/idle/hooks/hooks.json",
            ]
        );
        assert_eq!(
            handler(&sources, "~/work/repo/.grok/hooks/p.json", "grok-project")
                .1
                .event,
            "SessionStart"
        );
        // The same command runs once, from the first source; a plugin's copy is its own.
        for display in [
            "~/.grok/hooks/b.json",
            "~/.claude/settings.json",
            "~/work/repo/.grok/hooks/p.json",
        ] {
            assert!(
                reason(&sources, display, "dup")
                    .is_some_and(|reason| reason.contains("~/.grok/config.toml")),
                "{display}"
            );
        }
        assert_eq!(reason(&sources, "~/.grok/config.toml", "dup"), None);
        assert_eq!(
            reason(
                &sources,
                "~/.grok/installed-plugins/marker-1/hooks/hooks.json",
                "dup"
            ),
            None
        );
        assert!(warnings.iter().any(|warning| {
            warning.contains("`/bin/h.sh dup` once, from ~/.grok/config.toml")
                && warning.contains("~/work/repo/.grok/hooks/p.json")
        }));
        // Claude-only handlers, events and SessionStart sources do not run under Grok.
        for label in ["claude-startup", "claude-regex"] {
            assert!(
                reason(&sources, "~/.claude/settings.local.json", label)
                    .is_some_and(|reason| reason.contains("new or load")),
                "{label}"
            );
        }
        assert_eq!(
            reason(&sources, "~/.claude/settings.local.json", "claude-new"),
            None
        );
        assert!(reason(&sources, "~/.claude/settings.json", "check").is_some());
        assert!(
            reason(&sources, "~/.claude/settings.json", "unknown")
                .is_some_and(|reason| reason.contains("PermissionRequest"))
        );
        assert!(
            reason(&sources, "~/.cursor/hooks.json", "guard")
                .is_some_and(|reason| reason.contains("cursor_hook_entries"))
        );
        assert!(
            reason(&sources, "~/.grok/plugins/idle/hooks/hooks.json", "idle")
                .is_some_and(|reason| reason.contains("[plugins] enabled"))
        );
        let foreign = |vendor: &str| {
            warnings
                .iter()
                .find(|warning| warning.starts_with(&format!("Grok runs {vendor} hooks from")))
                .cloned()
                .unwrap_or_default()
        };
        assert!(foreign("Claude").contains("~/work/repo/.claude/settings.json"));
        assert!(foreign("Claude").contains("GROK_CLAUDE_HOOKS_ENABLED=0"));
        assert!(foreign("Cursor").contains("~/work/repo/.cursor/hooks.json"));
        assert!(!foreign("Cursor").contains("~/.cursor/hooks.json"));
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.contains("interactive"))
        );

        // With entries on, Cursor's preToolUse entry gives way to the Grok hook with its command,
        // and its other entries still do not run; a compat cell removes Claude's files.
        write(
            &home.join(".grok/config.toml"),
            &format!(
                "{config}\n[features]\ncursor_hook_entries = true\n\n[compat.claude]\nhooks = false\n"
            ),
        );
        let (sources, warnings) = resolve();
        assert!(
            reason(&sources, "~/.cursor/hooks.json", "guard")
                .is_some_and(|reason| reason.contains("~/.grok/hooks/a.json"))
        );
        assert!(
            reason(&sources, "~/.cursor/hooks.json", "cursor-entry")
                .is_some_and(|reason| reason.contains("only under preToolUse"))
        );
        for display in [
            "~/.claude/settings.json",
            "~/work/repo/.claude/settings.json",
        ] {
            let source = sources
                .iter()
                .find(|source| source.display == display)
                .unwrap();
            assert_eq!(source.status(), "not run");
            assert!(
                source
                    .skipped
                    .as_ref()
                    .unwrap()
                    .contains("[compat.claude] hooks")
            );
        }
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.starts_with("Grok runs Claude hooks from"))
        );
    }
}
