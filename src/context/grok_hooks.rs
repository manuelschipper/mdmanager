//! Grok Build's hook sources, modeled on Grok Build 2.0.9: its bundled guides (`10-hooks.md`,
//! `09-plugins.md`) and observed `grok inspect --json` rows and headless runs. Context reports
//! which hooks Grok runs in the launch directory; mdmanager never edits or deploys hook settings.
//!
//! Unsupported: `managed_config.toml`, `requirements.toml` and `/etc/grok` hooks,
//! `allow_managed_hooks_only`, `hooks-paths`, agent frontmatter `hooks:`, per-hook disables in
//! `~/.grok/disabled-hooks`, plugins loaded with `--plugin-dir` or `_meta.pluginDirs`, plugin
//! manifests that move `hooks/hooks.json`, installed repositories holding several plugins,
//! matchers on events other than `SessionStart` beyond "selects every call", and Cursor's
//! matcher, field-type and symlink checks on `hooks.json`.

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

/// Hook files Grok reads in the home folder and in every project directory, relative to it.
pub(crate) const GROK_HOOK_FILES: [&str; 3] = [
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".cursor/hooks.json",
];

/// Folders whose top-level `*.json` files are Grok hook files: `$GROK_HOME/hooks` and each
/// project directory's `.grok/hooks`.
pub(crate) const GROK_PROJECT_HOOK_DIRECTORY: &str = ".grok/hooks";

/// Folders whose subfolders are plugins, relative to the workspace root (project) or the home
/// folder (user); `$GROK_HOME/plugins` and `$GROK_HOME/installed-plugins` hold user plugins too.
pub(crate) const GROK_PLUGIN_DIRECTORIES: [&str; 2] = [".grok/plugins", ".claude/plugins"];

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
/// Grok's order: for each call, Grok runs a command from the first file whose matcher selects
/// that call.
#[derive(Clone, Debug)]
pub(crate) struct GrokHookSource {
    pub(crate) path: PathBuf,
    pub(crate) display: String,
    pub(crate) vendor: GrokHookVendor,
    /// The plugin's name, for a plugin's `hooks/hooks.json`.
    pub(crate) plugin: Option<String>,
    /// Why Grok runs nothing from this file: folder trust, a compatibility cell, a plugin that
    /// is off or hidden, the same file loaded earlier, or a file Grok cannot parse.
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
    /// Why Grok never runs this handler although its file loads.
    pub(crate) skipped: Option<String>,
    /// For a handler that runs only for some calls because an earlier copy of the same command
    /// takes the others: which copy that is.
    pub(crate) note: Option<String>,
    /// What makes two handlers the same for Grok's run-once rule; `None` for handlers that
    /// never merge (plugins') and for Cursor's own entries, which are compared by shell words.
    identity: Option<String>,
    /// The `SessionStart` sources this handler's matcher selects: `new`, then `load`.
    session_sources: [bool; 2],
    cursor_entry: bool,
}

impl GrokHookSource {
    /// Why `handler` never runs, if it does not: the file's reason first, then its own.
    pub(crate) fn handler_reason<'a>(&'a self, handler: &'a GrokHookHandler) -> Option<&'a str> {
        self.skipped.as_deref().or(handler.skipped.as_deref())
    }

    pub(crate) fn running_handlers(&self) -> usize {
        self.handlers
            .iter()
            .filter(|handler| self.handler_reason(handler).is_none())
            .count()
    }

    /// `runs` when at least one handler can run, otherwise `not run`.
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

/// The `SessionStart` sources Grok sends: `new` for a fresh session, `load` for a reopened one.
const GROK_SESSION_SOURCES: [&str; 2] = ["new", "load"];

/// A matcher Grok accepts, read as Grok reads it (`10-hooks.md` Matcher Syntax).
enum GrokMatcher {
    /// Only letters, digits, `_`, `-`, spaces, `,` and `|`: names compared exactly.
    Names(Vec<String>),
    Regex(regex::Regex),
    /// Lookaround or a numbered backreference, which Grok compiles with fancy-regex.
    Fancy(fancy_regex::Regex),
}

impl GrokMatcher {
    /// Parses a matcher; `Err` carries the reason Grok refuses it.
    fn parse(matcher: &str) -> Result<Self, String> {
        if matcher
            .chars()
            .all(|character| character.is_alphanumeric() || "_- ,|".contains(character))
        {
            return Ok(Self::Names(
                matcher
                    .split(['|', ','])
                    .map(|name| name.trim().to_owned())
                    .collect(),
            ));
        }
        if let Ok(regex) = regex::Regex::new(matcher) {
            return Ok(Self::Regex(regex));
        }
        let fancy = ["(?=", "(?!", "(?<=", "(?<!"]
            .iter()
            .any(|lookaround| matcher.contains(lookaround))
            || matcher
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0] == b'\\' && pair[1].is_ascii_digit() && pair[1] != b'0');
        match fancy.then(|| fancy_regex::Regex::new(matcher)) {
            Some(Ok(regex)) => Ok(Self::Fancy(regex)),
            _ => Err(format!(
                "Grok refuses the matcher {matcher:?}: it is not a valid regular expression"
            )),
        }
    }

    fn selects(&self, value: &str) -> bool {
        match self {
            Self::Names(names) => names.iter().any(|name| name == value),
            Self::Regex(regex) => regex.is_match(value),
            Self::Fancy(regex) => regex.is_match(value).unwrap_or(true),
        }
    }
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

/// Each `[plugins] paths` folder's `hooks/hooks.json`, present or not, for the TUI watcher.
pub(crate) fn grok_plugin_path_hooks(paths: &Paths) -> Vec<PathBuf> {
    grok_settings(paths)
        .plugin_paths
        .into_iter()
        .map(|directory| directory.join("hooks/hooks.json"))
        .collect()
}

/// One plugin Grok discovers, before its name is checked against higher-priority plugins.
struct GrokPlugin {
    directory: PathBuf,
    name: String,
    /// `project`, `user` or `config`, the scope a plugin ID starts with.
    scope: &'static str,
    /// A `[plugins] paths` plugin starts on; every other plugin is off until enabled.
    on_by_default: bool,
    /// Why Grok does not trust it, for a `[plugins] paths` folder outside the home folder.
    untrusted: Option<String>,
}

/// Whether a `[plugins] enabled` or `disabled` entry names `plugin`: its name, or an ID
/// `<scope>/<hash>/<name>` with the plugin's scope. Context cannot compute the hash, so any
/// hash matches.
fn grok_plugin_listed(entries: &[String], plugin: &GrokPlugin) -> bool {
    entries.iter().any(|entry| {
        let parts = entry.split('/').collect::<Vec<_>>();
        *entry == plugin.name
            || parts.len() == 3 && parts[0] == plugin.scope && parts[2] == plugin.name
    })
}

/// Subfolders of `container`, alphabetical.
fn grok_plugin_folders(container: &Path) -> Vec<PathBuf> {
    let mut folders = fs::read_dir(container)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    folders.sort();
    folders
}

/// Plugins in Grok's priority order: the workspace root's `.grok/plugins` and
/// `.claude/plugins`, `$GROK_HOME/plugins`, `~/.claude/plugins`, plugins installed with
/// `grok plugin install`, then `[plugins] paths`. Observed with Grok 2.0.9.
fn grok_plugins(
    settings: &GrokSettings,
    project_root: Option<&Path>,
    paths: &Paths,
) -> Vec<GrokPlugin> {
    let mut plugins = Vec::new();
    let mut copied = |container: PathBuf, scope: &'static str| {
        for directory in grok_plugin_folders(&container) {
            plugins.push(GrokPlugin {
                name: grok_plugin_name(&directory),
                directory,
                scope,
                on_by_default: false,
                untrusted: None,
            });
        }
    };
    if let Some(root) = project_root {
        for container in GROK_PLUGIN_DIRECTORIES {
            copied(root.join(container), "project");
        }
    }
    copied(settings.home.join("plugins"), "user");
    copied(paths.home.join(".claude/plugins"), "user");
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
            plugins.push(GrokPlugin {
                directory: PathBuf::from(path),
                name: name.clone(),
                scope: "user",
                on_by_default: false,
                untrusted: None,
            });
        }
    }
    let home = fs::canonicalize(&paths.home).unwrap_or_else(|_| paths.home.clone());
    for directory in &settings.plugin_paths {
        let inside_home = fs::canonicalize(directory).is_ok_and(|path| path.starts_with(&home));
        plugins.push(GrokPlugin {
            name: grok_plugin_name(directory),
            directory: directory.clone(),
            scope: "config",
            on_by_default: true,
            untrusted: (!inside_home).then(|| {
                "Grok does not trust a [plugins] paths folder outside your home folder".into()
            }),
        });
    }
    plugins
}

/// Each plugin's `hooks/hooks.json`, with why it does not run: hidden by a higher-priority
/// plugin of the same name, disabled, off, or untrusted.
fn grok_plugin_hook_files(
    settings: &GrokSettings,
    project_root: Option<&Path>,
    paths: &Paths,
) -> Vec<HookFile> {
    let mut winners: HashMap<String, PathBuf> = HashMap::new();
    let mut files = Vec::new();
    for plugin in grok_plugins(settings, project_root, paths) {
        let hidden_by = winners.get(&plugin.name).cloned();
        winners
            .entry(plugin.name.clone())
            .or_insert_with(|| plugin.directory.clone());
        let hooks = plugin.directory.join("hooks/hooks.json");
        if !hooks.is_file() {
            continue;
        }
        let name = &plugin.name;
        let skipped = if let Some(winner) = hidden_by {
            Some(format!(
                "Grok loads the {name} plugin from {} instead, which comes first",
                grok_home_display(&winner, paths)
            ))
        } else if grok_plugin_listed(&settings.disabled_plugins, &plugin) {
            Some(format!("[plugins] disabled lists the {name} plugin"))
        } else if !plugin.on_by_default && !grok_plugin_listed(&settings.enabled_plugins, &plugin) {
            Some(format!(
                "the {name} plugin is off until [plugins] enabled lists it"
            ))
        } else {
            plugin.untrusted
        };
        files.push(HookFile {
            plugin: Some(plugin.name.clone()),
            skipped,
            ..HookFile::new(hooks, GrokHookVendor::Plugin, plugin.scope == "project")
        });
    }
    files
}

/// Every hook file Grok reads for a session launched in `directory`, in Grok's order:
/// `config.toml`, `$GROK_HOME/hooks/*.json`, `~/.claude/settings.json` and
/// `settings.local.json`, `~/.cursor/hooks.json`, then for each directory from the workspace
/// root to the launch directory its `.claude/settings*.json`, `.grok/hooks/*.json` and
/// `.cursor/hooks.json`, then plugins.
fn grok_hook_files(
    settings: &GrokSettings,
    root: &Path,
    directory: &Path,
    paths: &Paths,
) -> Vec<HookFile> {
    use GrokHookVendor::*;
    let mut files = vec![HookFile {
        format: HookFileFormat::Toml,
        ..HookFile::new(settings.home.join("config.toml"), Grok, false)
    }];
    // In each folder: Claude's two settings files, the folder's Grok hook files, then Cursor's.
    let folder = |files: &mut Vec<HookFile>, base: &Path, hooks: &Path, project: bool| {
        let [settings, local, cursor] = GROK_HOOK_FILES;
        for name in [settings, local] {
            files.push(HookFile::new(base.join(name), Claude, project));
        }
        files.extend(
            grok_hook_json_files(hooks)
                .into_iter()
                .map(|path| HookFile::new(path, Grok, project)),
        );
        files.push(HookFile::new(base.join(cursor), Cursor, project));
    };
    // `$GROK_HOME/hooks` comes before the home folder's Claude settings.
    files.extend(
        grok_hook_json_files(&settings.home.join("hooks"))
            .into_iter()
            .map(|path| HookFile::new(path, Grok, false)),
    );
    folder(&mut files, &paths.home, Path::new(""), false);
    let project_dirs = grok_hook_project_dirs(root, directory, paths);
    for ancestor in &project_dirs {
        folder(
            &mut files,
            ancestor,
            &ancestor.join(GROK_PROJECT_HOOK_DIRECTORY),
            true,
        );
    }
    // Cursor's own entries run only from the home folder's and the project root's file.
    let entry_files = [
        paths.home.join(GROK_HOOK_FILES[2]),
        root.join(GROK_HOOK_FILES[2]),
    ];
    for file in &mut files {
        file.cursor_entries = file.vendor == Cursor && entry_files.contains(&file.path);
    }
    files.extend(grok_plugin_hook_files(
        settings,
        project_dirs.first().map(PathBuf::as_path),
        paths,
    ));
    files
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

/// A field that asks for something: not absent, `null`, `false`, empty text, list or object.
fn grok_hook_field_set(handler: &Value, field: &str) -> bool {
    handler.get(field).is_some_and(|value| match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(true) | Value::Number(_) => true,
    })
}

/// A handler inside a matcher group; `matcher` is the group's matcher as Grok reads it, or
/// the reason Grok refuses it.
fn grok_hook_handler(
    handler: &Value,
    key: &str,
    event: Option<&'static str>,
    matcher: (Option<String>, Result<Option<&GrokMatcher>, &str>),
    file: &HookFile,
    workspace_root: &Path,
) -> GrokHookHandler {
    let (matcher_text, parsed) = matcher;
    let kind = handler.get("type").and_then(Value::as_str).unwrap_or("");
    let text = |field: &str| {
        handler
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
    };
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
    let session_sources = GROK_SESSION_SOURCES.map(|source| {
        parsed
            .as_ref()
            .is_ok_and(|matcher| matcher.is_none_or(|matcher| matcher.selects(source)))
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
    } else if kind == "command" && text("command").is_empty() {
        Some("Grok refuses a command handler without a command".into())
    } else if kind == "http" && text("url").is_empty() {
        Some("Grok refuses an http handler without a url".into())
    } else if grok_hook_field_set(handler, "if") {
        Some("Grok skips a handler that sets `if`".into())
    } else if let Err(reason) = parsed {
        Some(reason.to_owned())
    } else if event == Some("SessionStart") && session_sources == [false, false] {
        Some("Grok's SessionStart matcher sees only new or load, never Claude's startup, resume, clear or compact, so this matcher never fires".into())
    } else {
        None
    };
    // Grok compares the effective `env`, so a missing or empty one is the same.
    let env = handler
        .get("env")
        .filter(|env| env.as_object().is_some_and(|env| !env.is_empty()))
        .map(Value::to_string)
        .unwrap_or_default();
    let identity = (file.vendor != GrokHookVendor::Plugin).then(|| {
        let target = if kind == "http" {
            command.clone()
        } else {
            grok_hook_command_identity(text("command"), file, workspace_root)
        };
        format!(
            "{}\u{0}{kind}\u{0}{target}\u{0}{}\u{0}{env}",
            event.unwrap_or(key),
            handler
                .get("args")
                .filter(|args| !args.is_null())
                .map(Value::to_string)
                .unwrap_or_default(),
        )
    });
    GrokHookHandler {
        event: event.unwrap_or(key).to_owned(),
        matcher: matcher_text,
        command,
        skipped,
        note: None,
        identity,
        session_sources,
        cursor_entry: false,
    }
}

/// A handler's or entry's `command`; a prompt handler, which has none, shows its prompt.
fn grok_hook_label(handler: &Value) -> String {
    let field = |name: &str| {
        handler
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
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
    } else if command == "(no command)" {
        Some("Grok refuses a Cursor entry without a command".into())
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
        note: None,
        identity: None,
        session_sources: [true, true],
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
                let parsed = matcher.as_deref().map(GrokMatcher::parse).transpose();
                handlers.extend(group.iter().map(|handler| {
                    grok_hook_handler(
                        handler,
                        key,
                        event,
                        (
                            matcher.clone(),
                            parsed.as_ref().map(Option::as_ref).map_err(String::as_str),
                        ),
                        file,
                        workspace_root,
                    )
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
                    note: None,
                    identity: None,
                    session_sources: [true, true],
                    cursor_entry: false,
                });
            }
        }
    }
    Ok(handlers)
}

/// Applies Grok's run-once rule. For each call, Grok selects the matcher groups that match it
/// and runs each command once, from the first copy in Grok's order. A later copy never runs
/// when earlier copies select every call it selects: an earlier copy without a matcher, one
/// with the same matcher, or for `SessionStart` earlier copies that cover its sources. Any
/// other later copy runs for the calls the earlier ones leave, and gets a note. A Cursor entry
/// gives way to any other running hook with the same shell words. Returns one warning per
/// command registered more than once.
fn mark_grok_hook_duplicates(sources: &mut [GrokHookSource]) -> Vec<String> {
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
    // Copies of each command, in Grok's order.
    let mut groups: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
    for (source_index, handler_index) in running(sources) {
        let Some(identity) = &sources[source_index].handlers[handler_index].identity else {
            continue;
        };
        match groups
            .iter_mut()
            .find(|(candidate, _)| candidate == identity)
        {
            Some((_, copies)) => copies.push((source_index, handler_index)),
            None => groups.push((identity.clone(), vec![(source_index, handler_index)])),
        }
    }
    let mut warnings = Vec::new();
    for (_, copies) in groups.iter().filter(|(_, copies)| copies.len() > 1) {
        let mut always_first = true;
        for (position, &(source_index, handler_index)) in copies.iter().enumerate().skip(1) {
            let later = &sources[source_index].handlers[handler_index];
            let earlier = &copies[..position];
            let handler = |&(source, handler): &(usize, usize)| &sources[source].handlers[handler];
            let covering = if later.event == "SessionStart" {
                let covered = (0..GROK_SESSION_SOURCES.len()).all(|source| {
                    !later.session_sources[source]
                        || earlier
                            .iter()
                            .any(|copy| handler(copy).session_sources[source])
                });
                covered.then(|| {
                    earlier
                        .iter()
                        .filter(|copy| {
                            (0..GROK_SESSION_SOURCES.len()).any(|source| {
                                later.session_sources[source]
                                    && handler(copy).session_sources[source]
                            })
                        })
                        .map(|copy| copy.0)
                        .collect::<Vec<_>>()
                })
            } else {
                earlier
                    .iter()
                    .find(|copy| {
                        handler(copy).matcher.is_none() || handler(copy).matcher == later.matcher
                    })
                    .map(|copy| vec![copy.0])
            };
            let names = |indices: &mut dyn Iterator<Item = usize>| {
                let mut seen = HashSet::new();
                let names = indices
                    .filter(|index| seen.insert(*index))
                    .map(|index| sources[index].display.as_str())
                    .collect::<Vec<_>>();
                grok_join_names(&names)
            };
            match covering {
                Some(indices) => {
                    let skipped = format!(
                        "same command as in {}, whose matcher selects every call this one does; Grok runs it once per call, from there",
                        names(&mut indices.into_iter())
                    );
                    sources[source_index].handlers[handler_index].skipped = Some(skipped);
                }
                None => {
                    always_first = false;
                    let note = format!(
                        "runs only for calls the matcher of the same command in {} does not select; Grok runs a command once per call, from the first file whose matcher selects the call",
                        names(&mut earlier.iter().map(|copy| copy.0))
                    );
                    sources[source_index].handlers[handler_index].note = Some(note);
                }
            }
        }
        let (first_source, first_handler) = copies[0];
        let first = &sources[first_source].handlers[first_handler];
        let mut seen = HashSet::new();
        let files = copies
            .iter()
            .filter(|copy| seen.insert(copy.0))
            .map(|copy| sources[copy.0].display.as_str())
            .collect::<Vec<_>>();
        let mut warning = if always_first {
            format!(
                "Grok runs the {} hook `{}` once, from {}; it is also registered in {}",
                first.event,
                first.command,
                files[0],
                grok_join_names(&files[1..])
            )
        } else {
            format!(
                "Grok runs the {} hook `{}` once per call, from the first of {} whose matcher selects the call",
                first.event,
                first.command,
                grok_join_names(&files)
            )
        };
        if copies
            .iter()
            .any(|copy| sources[copy.0].vendor == GrokHookVendor::Cursor)
        {
            warning.push_str("; with a copy from a Cursor hooks.json, Grok reads its reply by Cursor's rules too and keeps the stricter result");
        }
        warnings.push(warning);
    }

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
        if let Some((runner_source, _)) = runner {
            let runner = sources[runner_source].display.clone();
            let entry = &mut sources[source_index].handlers[handler_index];
            entry.skipped = Some(format!("Grok runs the same command from {runner} instead"));
            warnings.push(format!(
                "Grok runs the {} hook `{}` from {runner}, not as the Cursor entry in {}",
                entry.event, entry.command, sources[source_index].display
            ));
        }
    }
    warnings
}

fn grok_join_names(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// Grok's hook sources for a session launched in `directory`, in Grok's order, with warnings
/// for Claude and Cursor hooks that run under Grok, commands registered in several sources,
/// and an untrusted folder holding back an interactive session's hooks. Reads and parses every
/// hook file, so the TUI calls it only on its reload worker.
pub(super) fn resolve_grok_hooks(
    directory: &Path,
    paths: &Paths,
) -> (Vec<GrokHookSource>, Vec<String>) {
    let settings = grok_settings(paths);
    let (root, in_repo) = grok_workspace_root(directory, paths);
    let trusted = grok_folder_trusted(&settings, &root, in_repo, paths);
    // The launch directory's own spelling, ".", would not say which folder to trust.
    let root_display = grok_home_display(&root, paths);
    let trust_file = grok_home_display(&settings.home.join("trusted_folders.toml"), paths);
    let mut loaded = HashMap::new();
    let mut sources = Vec::new();
    for file in grok_hook_files(&settings, &root, directory, paths) {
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
        let handlers = match grok_hook_handlers(&file, &content, &settings, &root) {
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

    let duplicates = mark_grok_hook_duplicates(&mut sources);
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
        warnings.push(format!(
            "Grok runs {} hooks from {}: they run with CLAUDE_PROJECT_DIR set and no Claude marker such as CLAUDECODE, so a hook cannot tell it runs under Grok unless it checks GROK_AGENT or GROK_HOOK_EVENT; {cell} = false or {variable}=0 turns them off",
            vendor.label(),
            grok_join_names(&running),
        ));
    }
    warnings.extend(duplicates);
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
        let config = "[[hooks.SessionStart]]\nhooks = [{ type = \"command\", command = \"/bin/h.sh config\" }, { type = \"command\", command = \"/bin/h.sh dup\" }]\n\n[plugins]\nenabled = [\"marker\", \"demo\", \"claude-plugin\"]\npaths = [\"~/custom/tool\"]\n";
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
        // A project plugin hides a user plugin of the same name; `[plugins] paths` and
        // `~/.claude/plugins` load plugins too.
        for (folder, label) in [
            (repo.join(".grok/plugins/demo-project"), "demo-project"),
            (home.join(".grok/plugins/demo-user"), "demo-user"),
        ] {
            write(&folder.join("plugin.json"), r#"{"name":"demo"}"#);
            write(
                &folder.join("hooks/hooks.json"),
                &hook_json(&[("Stop", &[label])]),
            );
        }
        write(
            &home.join(".claude/plugins/claude-plugin/hooks/hooks.json"),
            &hook_json(&[("Stop", &["claude-plugin"])]),
        );
        write(
            &home.join("custom/tool/hooks/hooks.json"),
            &hook_json(&[("Stop", &["custom-tool"])]),
        );
        let resolve = || resolve_grok_hooks(&cwd, &paths);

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
                "~/work/repo/.grok/plugins/demo-project/hooks/hooks.json",
                "~/.grok/plugins/demo-user/hooks/hooks.json",
                "~/.grok/plugins/idle/hooks/hooks.json",
                "~/.claude/plugins/claude-plugin/hooks/hooks.json",
                "~/.grok/installed-plugins/marker-1/hooks/hooks.json",
                "~/custom/tool/hooks/hooks.json",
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
        assert!(
            reason(
                &sources,
                "~/.grok/plugins/demo-user/hooks/hooks.json",
                "demo-user"
            )
            .is_some_and(|reason| reason.contains("~/work/repo/.grok/plugins/demo-project"))
        );
        for (display, label) in [
            (
                "~/work/repo/.grok/plugins/demo-project/hooks/hooks.json",
                "demo-project",
            ),
            (
                "~/.claude/plugins/claude-plugin/hooks/hooks.json",
                "claude-plugin",
            ),
            ("~/custom/tool/hooks/hooks.json", "custom-tool"),
        ] {
            assert_eq!(reason(&sources, display, label), None, "{display}");
        }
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

    #[test]
    fn grok_runs_each_command_once_per_call_from_the_first_matching_copy() {
        let temp = TempDir::new().unwrap();
        let home = fs::canonicalize(temp.path()).unwrap();
        let paths = Paths::for_home(&home);
        let group = |matcher: &str, handler: &str| {
            format!(r#"{{"matcher":{matcher:?},"hooks":[{handler}]}}"#)
        };
        let command =
            |label: &str| format!(r#"{{"type":"command","command":"/bin/h.sh {label}"}}"#);
        let file = |event: &str, groups: &[String]| {
            format!(r#"{{"hooks":{{"{event}":[{}]}}}}"#, groups.join(","))
        };
        write(
            &home.join(".grok/hooks/a.json"),
            &file(
                "SessionStart",
                &[
                    group("load", &command("by-source")),
                    group("", &command("covered")),
                    group(
                        "*",
                        r#"{"type":"command","command":"/bin/h.sh","args":["env"]}"#,
                    ),
                ],
            ),
        );
        write(
            &home.join(".grok/hooks/b.json"),
            &file(
                "PreToolUse",
                &[
                    group("Bash", &command("tool")),
                    group("Edit", &command("edit")),
                ],
            ),
        );
        write(
            &home.join(".claude/settings.json"),
            &format!(
                r#"{{"hooks":{{"SessionStart":[{},{},{}],"PreToolUse":[{},{}]}}}}"#,
                group("new", &command("by-source")),
                group("new", &command("covered")),
                group(
                    "*",
                    r#"{"type":"command","command":"/bin/h.sh","args":["env"],"env":{}}"#
                ),
                group("Edit", &command("tool")),
                group("Edit", &command("edit")),
            ),
        );
        write(
            &home.join(".cursor/hooks.json"),
            &file("sessionStart", &[group("load|new", &command("by-source"))]),
        );
        // Handlers and matchers Grok refuses, and a lookahead that never selects new or load.
        write(
            &home.join(".grok/hooks/c.json"),
            &file(
                "Stop",
                &[
                    group(
                        "",
                        r#"{"type":"command"},{"type":"command","command":" "},{"type":"http"}"#,
                    ),
                    group("(", &command("invalid")),
                ],
            )
            .replace(
                "]}}",
                &format!(
                    r#"],"SessionStart":[{}]}}}}"#,
                    group("(?=startup)", &command("lookahead"))
                ),
            ),
        );
        let launch = home.join("work");
        fs::create_dir_all(&launch).unwrap();
        let (sources, warnings) = resolve_grok_hooks(&launch, &paths);
        let (source, handler) = handler(&sources, "~/.claude/settings.json", "by-source");
        // An earlier copy selects only `load`, so a new session runs the Claude copy.
        assert_eq!(source.handler_reason(handler), None);
        assert!(
            handler
                .note
                .as_deref()
                .is_some_and(|note| note.contains("~/.grok/hooks/a.json"))
        );
        // Earlier copies covering both sources leave nothing for the Cursor copy.
        assert!(
            reason(&sources, "~/.cursor/hooks.json", "by-source").is_some_and(
                |reason| reason.contains("~/.grok/hooks/a.json and ~/.claude/settings.json")
            )
        );
        assert!(
            reason(&sources, "~/.claude/settings.json", "covered")
                .is_some_and(|reason| reason.contains("~/.grok/hooks/a.json"))
        );
        // A missing env and an empty one are the same handler.
        assert!(reason(&sources, "~/.claude/settings.json", "env").is_some());
        // On other events, only a missing or identical matcher covers a later copy.
        assert_eq!(reason(&sources, "~/.claude/settings.json", "tool"), None);
        assert!(reason(&sources, "~/.claude/settings.json", "edit").is_some());
        assert!(warnings.iter().any(|warning| {
            warning.contains("`/bin/h.sh by-source` once per call, from the first of")
                && warning.contains("Cursor's rules")
        }));
        assert!(warnings.iter().any(|warning| {
            warning.contains("`/bin/h.sh covered` once, from ~/.grok/hooks/a.json")
        }));
        let c = sources
            .iter()
            .find(|source| source.display == "~/.grok/hooks/c.json")
            .unwrap();
        assert_eq!(c.status(), "not run", "{:#?}", c.handlers);
        assert!(
            reason(&sources, "~/.grok/hooks/c.json", "invalid")
                .is_some_and(|reason| reason.contains("not a valid regular expression"))
        );
        assert!(
            reason(&sources, "~/.grok/hooks/c.json", "lookahead")
                .is_some_and(|reason| reason.contains("new or load"))
        );
        // The Claude file still runs a hook, so its foreign-origin warning stays; a file whose
        // every copy is merged away gets none.
        assert!(warnings.iter().any(|warning| {
            warning.starts_with("Grok runs Claude hooks from ~/.claude/settings.json")
        }));
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.starts_with("Grok runs Cursor hooks"))
        );
    }
}
