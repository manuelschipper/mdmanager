//! Grok Build's hook sources, modeled on Grok Build 2.0.15: its bundled guides (`10-hooks.md`,
//! `09-plugins.md`), observed `grok inspect --json` rows and hook logs from headless runs. They
//! feed Grok's column of the hook report (`hook_report.rs`); mdmanager never edits or deploys hook
//! settings.
//!
//! Unsupported: `managed_config.toml`, `requirements.toml` and `/etc/grok` hooks,
//! `allow_managed_hooks_only`, `hooks-paths`, agent frontmatter `hooks:`, per-hook disables in
//! `~/.grok/disabled-hooks`, plugins loaded with `--plugin-dir` or `_meta.pluginDirs`, plugin
//! manifests that move `hooks/hooks.json`, installed repositories holding several plugins, the
//! hash in a `[plugins] enabled` or `disabled` plugin ID (such a plugin is `unknown`), and
//! matchers on events other than `SessionStart` beyond "selects every call".

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::grok::{
    GrokCompatCell, GrokSettings, grok_folder_trusted, grok_home_display, grok_settings,
    grok_workspace_root,
};
use super::hook_report::{
    DeadMatcherName, DeadMatcherVerdict, HookCopy, HookFile, HookGate, HookStatus, NO_HOOK_COMMAND,
    RuntimeHooks, add_hook_gate, join_names, judge_dead_matcher_names,
};
use super::{ContextRuntime, ancestors_from, display_path};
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
enum GrokHookVendor {
    Grok,
    Claude,
    Cursor,
    Plugin,
}

impl GrokHookVendor {
    const fn label(self) -> &'static str {
        match self {
            Self::Grok => "Grok",
            Self::Claude => "Claude",
            Self::Cursor => "Cursor",
            Self::Plugin => "plugin",
        }
    }
}

/// One hook file that registers hooks for a session, or that Grok cannot parse, listed in
/// Grok's order: for each call, Grok runs a command from the first file whose matcher selects
/// that call.
struct GrokHookSource {
    path: PathBuf,
    display: String,
    vendor: GrokHookVendor,
    /// The plugin's name, for a plugin's `hooks/hooks.json`.
    plugin: Option<String>,
    /// Why Grok runs nothing from this file: folder trust, a compatibility cell, a plugin that
    /// is off or hidden, or a file Grok cannot parse.
    skipped: Option<HookGate>,
    /// The file's other gates (`add_hook_gate`), such as folder trust behind a plugin ID whose
    /// hash is `unknown`.
    also: Vec<HookGate>,
    /// The file loaded earlier under another path, which Grok loads once.
    same_file_as: Option<String>,
    handlers: Vec<GrokHookHandler>,
    content: Arc<str>,
}

/// One handler a hook file registers for one event.
struct GrokHookHandler {
    /// Grok's event name, such as `SessionStart`, or the file's own key for an event Grok does
    /// not know.
    event: String,
    matcher: Option<String>,
    /// The command followed by its `args`, an HTTP handler's URL, or `prompt: …`.
    command: String,
    /// Why Grok never runs this handler although its file loads, or what changes how it runs.
    skipped: Option<HookGate>,
    /// The handler's other gates (`add_hook_gate`), such as a plugin repeat on a handler whose
    /// matcher already misses calls.
    also: Vec<HookGate>,
    /// For a later copy of a command whose earlier copies select every call it does: the files
    /// Grok runs it from instead.
    merged: Option<String>,
    /// For a handler that runs only for some calls because an earlier copy of the same command
    /// takes the others: which copy that is.
    note: Option<String>,
    /// `SessionStart` matcher names no Grok source answers to that cost no call, for the copy's
    /// note.
    matcher_note: Option<String>,
    /// What makes two handlers the same for Grok's run-once rule; `None` for handlers that
    /// never merge (plugins') and for Cursor's own entries, which are compared by shell words.
    identity: Option<String>,
    /// The `SessionStart` sources this handler's matcher selects: `new`, then `load`.
    session_sources: [bool; 2],
    cursor_entry: bool,
}

impl GrokHookSource {
    /// Why `handler` never runs, if it does not: the file's gate first, then its own.
    fn handler_gate<'a>(&'a self, handler: &'a GrokHookHandler) -> Option<&'a HookGate> {
        self.skipped.as_ref().or(handler.skipped.as_ref())
    }

    /// Whether Grok runs `handler` from this file: nothing stops it and no earlier copy takes
    /// every call.
    fn runs(&self, handler: &GrokHookHandler) -> bool {
        handler.merged.is_none()
            && self
                .handler_gate(handler)
                .is_none_or(|gate| gate.status.runs())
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

/// A hook file's identity, so two paths to one file run its hooks once: its device and inode, so
/// hard links count as one file. Hard-linked hook files were not checked against Grok 2.0.15,
/// whose instruction loader tells files apart by canonical path instead.
#[cfg(unix)]
fn grok_hook_file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn grok_hook_file_identity(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
}

fn grok_hook_event(key: &str) -> Option<&'static str> {
    let folded = key.replace('_', "").to_ascii_lowercase();
    GROK_HOOK_EVENTS
        .iter()
        .find(|(name, _)| *name == folded)
        .map(|(_, event)| *event)
}

/// The `SessionStart` sources Grok sends: `new` for a fresh session, `load` for a reopened one.
const GROK_SESSION_SOURCES: [&str; 2] = ["new", "load"];

const GROK_UNKNOWN_EVENT_FIX: &str = "Register it on one of Grok's events, such as SessionStart, UserPromptSubmit, PreToolUse or Stop";

const GROK_CURSOR_ENTRY_FIX: &str = "Wrap it in a matcher group ({\"hooks\": [...]}), which Grok runs on any event from any hooks.json";

const GROK_GROUP_FIX: &str = "Wrap it in a matcher group: {\"matcher\": ..., \"hooks\": [...]}";

/// `config.toml` in the Grok home this session uses (`GROK_HOME` or `~/.grok`), as fixes name it.
fn grok_config_display(settings: &GrokSettings, paths: &Paths) -> String {
    grok_home_display(&settings.home.join("config.toml"), paths)
}

/// The fix for an untrusted folder, naming the `trusted_folders.toml` Grok reads.
fn grok_trust_fix(settings: &GrokSettings, paths: &Paths) -> String {
    format!(
        "Trust it when Grok asks, or add it to {}",
        grok_home_display(&settings.home.join("trusted_folders.toml"), paths)
    )
}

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
struct GrokHookFile {
    path: PathBuf,
    vendor: GrokHookVendor,
    format: HookFileFormat,
    plugin: Option<String>,
    /// A project file, which needs the workspace folder trusted.
    project: bool,
    /// `~/.cursor/hooks.json` or the project root's: the only files whose Cursor entries run.
    cursor_entries: bool,
    /// A gate decided before reading, such as a plugin that is off.
    skipped: Option<HookGate>,
    /// Other gates decided before reading, such as an untrusted plugin folder.
    also: Vec<HookGate>,
}

impl GrokHookFile {
    fn new(path: PathBuf, vendor: GrokHookVendor, project: bool) -> Self {
        Self {
            path,
            vendor,
            format: HookFileFormat::Json,
            plugin: None,
            project,
            cursor_entries: false,
            skipped: None,
            also: Vec::new(),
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

/// Where Grok looks for a plugin's manifest, in order; the first file present names the plugin.
/// The TUI watches each in every plugin folder.
pub(crate) const GROK_PLUGIN_MANIFESTS: [&str; 3] = [
    "plugin.json",
    ".grok-plugin/plugin.json",
    ".claude-plugin/plugin.json",
];

const GROK_PLUGIN_NAME_RULE: &str =
    "a plugin name has 1 to 64 lowercase letters, digits and hyphens, with no hyphen at either end";

/// Whether Grok accepts `name` as a plugin name.
fn grok_plugin_name_valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// The plugin name Grok makes from a folder name without a manifest: ASCII letters lowercased,
/// every other character but a digit turned into `-`, and hyphens at either end dropped, so
/// `My Plug` is `my-plug` and `x__y` is `x--y`.
fn grok_plugin_folder_slug(folder: &str) -> String {
    folder
        .chars()
        .map(|character| match character.to_ascii_lowercase() {
            lower @ ('a'..='z' | '0'..='9') => lower,
            _ => '-',
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

/// How Grok reads one field of a plugin manifest; a value of another type keeps Grok from
/// loading the plugin. Observed with Grok 2.0.15.
#[derive(Clone, Copy)]
enum GrokManifestField {
    /// A string or `null`.
    Text,
    /// A list of strings; `null` is refused.
    TextList,
    /// A path or a list of paths, or `null`.
    Paths,
    /// `null`, an object whose `name`, `email` and `url` are strings or `null`, or the same three
    /// fields as a list.
    Author,
}

/// The manifest fields Grok checks; it ignores the type of any other field, `hooks`,
/// `mcpServers` and `lspServers` included.
const GROK_MANIFEST_FIELDS: [(&str, GrokManifestField); 10] = [
    ("version", GrokManifestField::Text),
    ("description", GrokManifestField::Text),
    ("repository", GrokManifestField::Text),
    ("license", GrokManifestField::Text),
    ("homepage", GrokManifestField::Text),
    ("keywords", GrokManifestField::TextList),
    ("commands", GrokManifestField::Paths),
    ("skills", GrokManifestField::Paths),
    ("agents", GrokManifestField::Paths),
    ("author", GrokManifestField::Author),
];

/// Why Grok refuses a plugin manifest's shape, if it does: not an object, or a field above of
/// the wrong type.
fn grok_plugin_manifest_type_error(document: &Value) -> Option<String> {
    let Some(manifest) = document.as_object() else {
        return Some("it is not a JSON object".into());
    };
    let text_or_null = |value: &Value| value.is_string() || value.is_null();
    let strings = |value: &Value| {
        value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    };
    GROK_MANIFEST_FIELDS.iter().find_map(|&(field, kind)| {
        let value = manifest.get(field)?;
        let accepted = match kind {
            GrokManifestField::Text => text_or_null(value),
            GrokManifestField::TextList => strings(value),
            GrokManifestField::Paths => value.is_string() || value.is_null() || strings(value),
            GrokManifestField::Author => match value {
                Value::Null => true,
                Value::Object(author) => ["name", "email", "url"]
                    .iter()
                    .all(|key| author.get(*key).is_none_or(text_or_null)),
                Value::Array(parts) => parts.len() <= 3 && parts.iter().all(text_or_null),
                _ => false,
            },
        };
        let expected = match kind {
            GrokManifestField::Text => "a string",
            GrokManifestField::TextList => "a list of strings",
            GrokManifestField::Paths => "a path or a list of paths",
            GrokManifestField::Author => "an object with a string name, email and url",
        };
        (!accepted).then(|| format!("`{field}` must be {expected}"))
    })
}

/// A plugin directory's name as Grok reads it: the first manifest's `name`, or the folder name
/// made into a slug. `Err` carries why Grok does not load the plugin at all: a manifest it
/// cannot parse, a field of the wrong type, no `name`, or a name it refuses. Grok never falls
/// back to a later manifest or the folder name.
fn grok_plugin_name(directory: &Path, paths: &Paths) -> Result<String, HookGate> {
    let dropped = |reason: String, fix: &str| HookGate::new(HookStatus::Dropped, reason, fix);
    let rename_fix = "Rename the plugin to lowercase letters, digits and hyphens";
    if let Some(manifest) = GROK_PLUGIN_MANIFESTS
        .iter()
        .map(|candidate| directory.join(candidate))
        .find(|candidate| candidate.is_file())
    {
        let display = grok_home_display(&manifest, paths);
        let document = fs::read_to_string(&manifest)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                serde_json::from_str::<Value>(&text).map_err(|error| error.to_string())
            })
            .map_err(|error| {
                dropped(
                    format!("Grok cannot parse the plugin manifest {display}: {error}"),
                    "Fix the manifest's syntax",
                )
            })?;
        if let Some(problem) = grok_plugin_manifest_type_error(&document) {
            return Err(dropped(
                format!("Grok cannot read the plugin manifest {display}: {problem}"),
                "Fix the field's type in the manifest",
            ));
        }
        let Some(name) = document.get("name").and_then(Value::as_str) else {
            return Err(dropped(
                format!(
                    "the plugin manifest {display} has no name, so Grok does not load the plugin"
                ),
                "Give the manifest a name of lowercase letters, digits and hyphens",
            ));
        };
        return if grok_plugin_name_valid(name) {
            Ok(name.to_owned())
        } else {
            Err(dropped(
                format!(
                    "Grok refuses the plugin name {name:?} in {display}: {GROK_PLUGIN_NAME_RULE}"
                ),
                rename_fix,
            ))
        };
    }
    let folder = directory
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let slug = grok_plugin_folder_slug(&folder);
    if grok_plugin_name_valid(&slug) {
        Ok(slug)
    } else {
        Err(dropped(
            format!(
                "Grok cannot name the plugin after its folder {folder:?}, since {GROK_PLUGIN_NAME_RULE}"
            ),
            "Rename the folder, or add a plugin.json with a valid name",
        ))
    }
}

/// The manifests and `hooks/hooks.json` of each plugin outside Grok's plugin folders, present or
/// not, for the TUI watcher: every `[plugins] paths` folder and every folder
/// `installed-plugins/registry.json` names. A manifest's `name` decides whether `[plugins]
/// disabled` or `enabled` lists the plugin, which same-named plugin wins, and whether Grok loads
/// the plugin at all.
pub(crate) fn grok_plugin_watch_paths(paths: &Paths) -> Vec<PathBuf> {
    let settings = grok_settings(paths);
    grok_registry_plugins(&settings)
        .into_iter()
        .map(|(directory, _)| directory)
        .chain(settings.plugin_paths)
        .flat_map(|directory| {
            GROK_PLUGIN_MANIFESTS
                .iter()
                .chain(["hooks/hooks.json"].iter())
                .map(|file| directory.join(file))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Each plugin `grok plugin install` recorded in `installed-plugins/registry.json`: its folder
/// and name, for a repository entry that names exactly one plugin.
fn grok_registry_plugins(settings: &GrokSettings) -> Vec<(PathBuf, String)> {
    let registry = fs::read_to_string(settings.home.join("installed-plugins/registry.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let mut plugins = Vec::new();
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
            plugins.push((PathBuf::from(path), name.clone()));
        }
    }
    plugins
}

/// One plugin Grok discovers, before its name is checked against higher-priority plugins.
struct GrokPlugin {
    directory: PathBuf,
    /// The name Grok gives the plugin, or for a plugin Grok does not load, its folder name.
    name: String,
    /// Why Grok does not load the plugin: a manifest it cannot read or a name it refuses.
    refused: Option<HookGate>,
    /// `project`, `user` or `config`, the scope a plugin ID starts with.
    scope: &'static str,
    /// A `[plugins] paths` plugin starts on; every other plugin is off until enabled.
    on_by_default: bool,
    /// Why Grok does not trust it, for a `[plugins] paths` folder outside the home folder.
    untrusted: Option<HookGate>,
}

/// How a `[plugins] enabled` or `disabled` list names a plugin.
#[derive(Clone, Debug, Eq, PartialEq)]
enum GrokPluginListing {
    /// The list holds the plugin's name.
    ByName,
    /// The list holds only a full ID `<scope>/<hash>/<name>` with the plugin's scope and name.
    /// Grok counts it only when the hash is the one it derives for the plugin, and neither its
    /// guides nor its `grok plugin list --json` say how, so mdmanager cannot tell.
    ById(String),
    Unlisted,
}

/// How `entries`, a `[plugins] enabled` or `disabled` list, names `plugin`.
fn grok_plugin_listing(entries: &[String], plugin: &GrokPlugin) -> GrokPluginListing {
    if entries.contains(&plugin.name) {
        return GrokPluginListing::ByName;
    }
    entries
        .iter()
        .find(|entry| {
            let parts = entry.split('/').collect::<Vec<_>>();
            parts.len() == 3 && parts[0] == plugin.scope && parts[2] == plugin.name
        })
        .map_or(GrokPluginListing::Unlisted, |entry| {
            GrokPluginListing::ById(entry.clone())
        })
}

/// The `unknown` gate on a plugin that a `[plugins] enabled` or `disabled` list names only by a
/// full ID (`GrokPluginListing::ById`).
fn grok_plugin_id_gate(list: &str, id: &str, name: &str, config: &str) -> HookGate {
    HookGate::new(
        HookStatus::Unknown,
        format!(
            "[plugins] {list} names the {name} plugin only by the ID {id}, and Grok counts an ID only when its hash is the one Grok derives for the plugin, which mdmanager cannot check"
        ),
        format!("List the plugin by its name, {name}, in [plugins] {list} in {config}"),
    )
}

/// A discovered plugin's name and, when Grok does not load it, why; such a plugin keeps its
/// folder name for display.
fn grok_plugin_identity(directory: &Path, paths: &Paths) -> (String, Option<HookGate>) {
    match grok_plugin_name(directory, paths) {
        Ok(name) => (name, None),
        Err(refused) => (
            directory
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Some(refused),
        ),
    }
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
/// `grok plugin install`, then `[plugins] paths`. Observed with Grok 2.0.15.
fn grok_plugins(
    settings: &GrokSettings,
    project_root: Option<&Path>,
    paths: &Paths,
) -> Vec<GrokPlugin> {
    let mut plugins = Vec::new();
    let mut copied = |container: PathBuf, scope: &'static str| {
        for directory in grok_plugin_folders(&container) {
            let (name, refused) = grok_plugin_identity(&directory, paths);
            plugins.push(GrokPlugin {
                name,
                refused,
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
    for (directory, name) in grok_registry_plugins(settings) {
        plugins.push(GrokPlugin {
            directory,
            name,
            refused: None,
            scope: "user",
            on_by_default: false,
            untrusted: None,
        });
    }
    let home = fs::canonicalize(&paths.home).unwrap_or_else(|_| paths.home.clone());
    for directory in &settings.plugin_paths {
        let inside_home = fs::canonicalize(directory).is_ok_and(|path| path.starts_with(&home));
        let (name, refused) = grok_plugin_identity(directory, paths);
        plugins.push(GrokPlugin {
            name,
            refused,
            directory: directory.clone(),
            scope: "config",
            on_by_default: true,
            untrusted: (!inside_home).then(|| {
                HookGate::new(
                    HookStatus::HeldBack,
                    "Grok does not trust a [plugins] paths folder outside your home folder",
                    "Move the plugin folder under your home folder",
                )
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
) -> Vec<GrokHookFile> {
    let mut winners: HashMap<String, PathBuf> = HashMap::new();
    let mut files = Vec::new();
    for plugin in grok_plugins(settings, project_root, paths) {
        // A plugin Grok does not load hides no other plugin.
        let hidden_by = winners.get(&plugin.name).cloned();
        if plugin.refused.is_none() {
            winners
                .entry(plugin.name.clone())
                .or_insert_with(|| plugin.directory.clone());
        }
        let hooks = plugin.directory.join("hooks/hooks.json");
        if !hooks.is_file() {
            continue;
        }
        let name = &plugin.name;
        let listed = if let Some(refused) = plugin.refused {
            Some(refused)
        } else if let Some(winner) = hidden_by {
            Some(HookGate::new(
                HookStatus::Off,
                format!(
                    "Grok loads the {name} plugin from {} instead, which comes first",
                    grok_home_display(&winner, paths)
                ),
                "Rename one of the two plugins, or remove the one you don't use",
            ))
        } else {
            let config = grok_config_display(settings, paths);
            let disabled = grok_plugin_listing(&settings.disabled_plugins, &plugin);
            let enabled = grok_plugin_listing(&settings.enabled_plugins, &plugin);
            let off_until_enabled = HookGate::new(
                HookStatus::Off,
                format!("the {name} plugin is off until [plugins] enabled lists it"),
                format!("Add {name} to [plugins] enabled in {config}"),
            );
            match (disabled, enabled) {
                (GrokPluginListing::ByName, _) => Some(HookGate::new(
                    HookStatus::Off,
                    format!("[plugins] disabled lists the {name} plugin"),
                    format!("Remove {name} from [plugins] disabled in {config}"),
                )),
                // Off by default and not enabled, it stays off whatever the ID's hash.
                (_, GrokPluginListing::Unlisted) if !plugin.on_by_default => {
                    Some(off_until_enabled)
                }
                (GrokPluginListing::ById(id), _) => {
                    Some(grok_plugin_id_gate("disabled", &id, name, &config))
                }
                (_, GrokPluginListing::ById(id)) if !plugin.on_by_default => {
                    Some(grok_plugin_id_gate("enabled", &id, name, &config))
                }
                _ => None,
            }
        };
        // An untrusted folder stays a problem behind any other gate, an unknown ID's included.
        let mut skipped = None;
        let mut also = Vec::new();
        for gate in listed.into_iter().chain(plugin.untrusted) {
            add_hook_gate(&mut skipped, &mut also, gate);
        }
        files.push(GrokHookFile {
            plugin: Some(plugin.name.clone()),
            skipped,
            also,
            ..GrokHookFile::new(hooks, GrokHookVendor::Plugin, plugin.scope == "project")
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
) -> Vec<GrokHookFile> {
    use GrokHookVendor::*;
    let mut files = vec![GrokHookFile {
        format: HookFileFormat::Toml,
        ..GrokHookFile::new(settings.home.join("config.toml"), Grok, false)
    }];
    // In each folder: Claude's two settings files, the folder's Grok hook files, then Cursor's.
    let folder = |files: &mut Vec<GrokHookFile>, base: &Path, hooks: &Path, project: bool| {
        let [settings, local, cursor] = GROK_HOOK_FILES;
        for name in [settings, local] {
            files.push(GrokHookFile::new(base.join(name), Claude, project));
        }
        files.extend(
            grok_hook_json_files(hooks)
                .into_iter()
                .map(|path| GrokHookFile::new(path, Grok, project)),
        );
        files.push(GrokHookFile::new(base.join(cursor), Cursor, project));
    };
    // `$GROK_HOME/hooks` comes before the home folder's Claude settings.
    files.extend(
        grok_hook_json_files(&settings.home.join("hooks"))
            .into_iter()
            .map(|path| GrokHookFile::new(path, Grok, false)),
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
fn grok_hook_command_identity(command: &str, file: &GrokHookFile, workspace_root: &Path) -> String {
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

/// The hook steps Cursor knows. Cursor refuses a `hooks.json` that names any other, so Grok
/// runs none of its own entries; `workspaceOpen`, `beforeTabFileRead` and `afterTabFileEdit` are
/// steps Grok has no event for. Observed with Grok 2.0.15.
const CURSOR_HOOK_STEPS: [&str; 21] = [
    "sessionStart",
    "sessionEnd",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "beforeShellExecution",
    "beforeMCPExecution",
    "beforeReadFile",
    "afterShellExecution",
    "afterMCPExecution",
    "afterFileEdit",
    "beforeTabFileRead",
    "afterTabFileEdit",
    "beforeSubmitPrompt",
    "afterAgentResponse",
    "afterAgentThought",
    "subagentStart",
    "subagentStop",
    "preCompact",
    "stop",
    "workspaceOpen",
];

/// The one tool Grok runs Cursor's own entries for, by Cursor's name for it.
const CURSOR_SHELL_TOOL: &str = "Shell";

/// A name in a Cursor matcher Grok can read: ASCII letters, digits and `_`.
fn cursor_matcher_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// A Cursor entry matcher as Grok matches it the way Cursor does: `None` for a matcher Grok
/// cannot read yet, else whether it selects Cursor's `Shell` tool. Grok reads no matcher, `""`
/// or `*` (every tool), names joined by `|` (a tool whose name contains one of them), and
/// `^Name$` or `^(A|B)$` (exactly those names).
fn cursor_matcher_selects_shell(matcher: Option<&str>) -> Option<bool> {
    let Some(matcher) = matcher.filter(|matcher| !matcher.is_empty() && *matcher != "*") else {
        return Some(true);
    };
    let anchored = matcher
        .strip_prefix('^')
        .and_then(|rest| rest.strip_suffix('$'));
    let names = match anchored {
        Some(inner) => inner
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or(inner),
        None => matcher,
    };
    let names = names.split('|').collect::<Vec<_>>();
    if !names.iter().all(|name| cursor_matcher_name(name))
        || anchored.is_some_and(|inner| inner.contains('|') && !inner.starts_with('('))
    {
        return None;
    }
    Some(names.iter().any(|name| {
        if anchored.is_some() {
            *name == CURSOR_SHELL_TOOL
        } else {
            CURSOR_SHELL_TOOL.contains(name)
        }
    }))
}

/// Why Cursor's own entries in a Cursor `hooks.json` never run although the file loads: Grok
/// refuses a symlinked file, Cursor would refuse the file (both `dropped`), or a matcher in it is
/// one Grok cannot match the way Cursor does yet. Grok checks a symlinked `.cursor` folder or
/// `hooks.json`, then `version`, then
/// each step and entry, and only then the matchers. Every item counts as an entry, a matcher
/// group too: one without its own string `command` refuses the file. Grok names the first
/// problem in file order; steps are compared here in name order, so with problems in several
/// steps the one named may differ.
fn cursor_hook_file_refusal(
    file: &GrokHookFile,
    document: &Value,
    hooks: &serde_json::Map<String, Value>,
) -> Option<HookGate> {
    let refuse = |detail: String, fix: &str| {
        Some(HookGate::new(
            HookStatus::Dropped,
            format!(
                "Cursor refuses this hooks.json ({detail}), so Grok runs none of its own entries"
            ),
            fix,
        ))
    };
    let cursor_folder = file.path.parent().unwrap_or(Path::new("/"));
    if [cursor_folder, file.path.as_path()].iter().any(|path| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    }) {
        // Grok's own rule: Cursor runs a symlinked ~/.cursor/hooks.json.
        return Some(HookGate::new(
            HookStatus::Dropped,
            "Grok refuses a symlinked .cursor folder or hooks.json for Cursor's own entries, though Cursor itself runs a symlinked ~/.cursor/hooks.json, so Grok runs none of this file's entries",
            "Replace the symlink with the file itself, or move these entries into matcher groups",
        ));
    }
    let version_ok = document
        .get("version")
        .and_then(Value::as_f64)
        .is_some_and(|version| version >= 1.0 && version.fract() == 0.0);
    if !version_ok {
        return refuse(
            "its `version` isn't a positive integer".into(),
            "Add \"version\": 1 to the file",
        );
    }
    let mut matchers = Vec::new();
    for (step, items) in hooks {
        if !CURSOR_HOOK_STEPS.contains(&step.as_str()) {
            return refuse(
                format!("it names the hook step {step}, which Cursor doesn't know"),
                "Rename the step to one of Cursor's, such as preToolUse, or move it to a Grok hook file",
            );
        }
        let Some(items) = items.as_array() else {
            return refuse(
                format!("its {step} step doesn't hold a list"),
                "Make the step a list of entries",
            );
        };
        for item in items {
            let Some(entry) = item.as_object() else {
                return refuse(
                    "an entry isn't an object".into(),
                    "Make every entry an object",
                );
            };
            let string = |field: &str| entry.get(field).and_then(Value::as_str);
            let kind = match entry.get("type") {
                None => "command",
                Some(kind) => match kind.as_str() {
                    Some(kind @ ("command" | "prompt")) => kind,
                    _ => {
                        return refuse(
                            "an entry's `type` is neither `command` nor `prompt`".into(),
                            "Make it a command or prompt entry",
                        );
                    }
                },
            };
            if kind == "command" && string("command").is_none() {
                let detail = if entry.contains_key("hooks") {
                    "a matcher group without its own `command` sits among Cursor's own entries, which need a string `command`"
                } else {
                    "an entry has no string `command`"
                };
                return refuse(
                    detail.into(),
                    "Give every entry a string command, and keep matcher groups in a separate Grok or Claude hook file",
                );
            }
            if kind == "prompt" && string("prompt").is_none() {
                return refuse(
                    "a prompt entry has no `prompt`".into(),
                    "Give the prompt entry a prompt",
                );
            }
            if entry.contains_key("matcher") && string("matcher").is_none() {
                return refuse(
                    "an entry's `matcher` isn't a string".into(),
                    "Make the matcher a string",
                );
            }
            if entry
                .get("timeout")
                .is_some_and(|timeout| timeout.as_f64().is_none_or(|timeout| timeout <= 0.0))
            {
                return refuse(
                    "an entry's `timeout` isn't a positive number".into(),
                    "Give the timeout a positive number of seconds, or remove it",
                );
            }
            if entry
                .get("failClosed")
                .is_some_and(|value| !value.is_boolean())
            {
                return refuse(
                    "an entry's `failClosed` isn't a boolean".into(),
                    "Set failClosed to true or false, or remove it",
                );
            }
            matchers.extend(string("matcher"));
        }
    }
    matchers
        .into_iter()
        .find(|matcher| cursor_matcher_selects_shell(Some(matcher)).is_none())
        .map(|matcher| {
            HookGate::new(
                HookStatus::NeverFires,
                format!(
                    "the matcher {matcher:?} in this hooks.json is a regular expression Grok doesn't match the way Cursor does yet, so Grok runs none of its own entries"
                ),
                "Write each matcher as names joined by |, such as Shell, or as ^Shell$ or ^(Shell|Read)$, or remove it",
            )
        })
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
    file: &GrokHookFile,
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
    let matcher_verdict = match &parsed {
        Ok(matcher) if event == Some("SessionStart") => {
            grok_session_matcher_verdict(*matcher, session_sources)
        }
        _ => DeadMatcherVerdict::default(),
    };
    let never =
        |reason: String, fix: &str| Some(HookGate::new(HookStatus::NeverFires, reason, fix));
    let skipped = if event.is_none() {
        never(
            format!("Grok does not know the {key} event"),
            GROK_UNKNOWN_EVENT_FIX,
        )
    } else if !matches!(kind, "command" | "http") {
        never(
            format!(
                "Grok runs only command and http handlers, not {}",
                if kind.is_empty() {
                    "one without a type"
                } else {
                    kind
                }
            ),
            "Make it a command or http handler",
        )
    } else if kind == "command" && text("command").is_empty() {
        never(
            "Grok refuses a command handler without a command".into(),
            "Give the handler a command",
        )
    } else if kind == "http" && text("url").is_empty() {
        never(
            "Grok refuses an http handler without a url".into(),
            "Give the handler a url",
        )
    } else if grok_hook_field_set(handler, "if") {
        never(
            "Grok skips a handler that sets `if`".into(),
            "Remove `if` from the handler",
        )
    } else if let Err(reason) = parsed {
        never(reason.to_owned(), "Fix the matcher's regular expression")
    } else {
        matcher_verdict.gate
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
        merged: None,
        note: None,
        matcher_note: matcher_verdict.note,
        also: Vec::new(),
        identity,
        session_sources,
        cursor_entry: false,
    }
}

/// What a `SessionStart` matcher does with Grok's sources, by the shared dead-name rule
/// (`judge_dead_matcher_names`): one that selects neither `new` nor `load` never fires, and
/// beside a selected source other names, such as Claude's `startup`, cost nothing.
/// `session_sources` is what the matcher selects, in `GROK_SESSION_SOURCES` order.
fn grok_session_matcher_verdict(
    matcher: Option<&GrokMatcher>,
    session_sources: [bool; 2],
) -> DeadMatcherVerdict {
    let reason = "Grok's SessionStart matcher sees only new or load, never Claude's startup, resume, clear or compact";
    let fix = "Add new|load to the matcher, or drop the matcher";
    if session_sources == [false, false] {
        return DeadMatcherVerdict {
            gate: Some(HookGate::new(HookStatus::NeverFires, reason, fix)),
            note: None,
        };
    }
    let Some(GrokMatcher::Names(names)) = matcher else {
        return DeadMatcherVerdict::default();
    };
    let dead = names
        .iter()
        .filter(|name| !name.is_empty() && !GROK_SESSION_SOURCES.contains(&name.as_str()))
        .map(|name| DeadMatcherName {
            name: name.clone(),
            meant: None,
        })
        .collect::<Vec<_>>();
    judge_dead_matcher_names(
        "Grok SessionStart source",
        &dead,
        true,
        |_| false,
        |_, _| (reason.to_owned(), fix.to_owned()),
    )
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
                || NO_HOOK_COMMAND.into(),
                |prompt| format!("prompt: {prompt}"),
            )
        },
        str::to_owned,
    )
}

/// One of Cursor's own entries, written straight under an event without a `hooks` list, or the
/// `command` of a matcher group in a Cursor file (`beside_group`), which Grok never runs.
/// `refusal` is why Grok runs none of the file's entries, if it runs none.
#[allow(clippy::too_many_arguments)]
fn cursor_hook_entry(
    entry: &Value,
    key: &str,
    event: Option<&'static str>,
    file: &GrokHookFile,
    refusal: Option<&HookGate>,
    beside_group: bool,
    settings: &GrokSettings,
    config: &str,
) -> GrokHookHandler {
    let command = grok_hook_label(entry);
    let matcher = entry
        .get("matcher")
        .and_then(Value::as_str)
        .filter(|matcher| !matcher.is_empty() && *matcher != "*")
        .map(str::to_owned);
    let never = |reason: &str, fix: &str| Some(HookGate::new(HookStatus::NeverFires, reason, fix));
    let skipped = if event.is_none() {
        never(
            &format!("Grok does not know the {key} event"),
            GROK_UNKNOWN_EVENT_FIX,
        )
    } else if beside_group {
        never(
            "this command sits beside a `hooks` list, which Grok runs as a matcher group instead",
            "Move the command into the hooks list, or remove the hooks list",
        )
    } else if !settings.cursor_hook_entries {
        Some(HookGate::new(
            HookStatus::Off,
            "Grok runs Cursor's own entries only while [features] cursor_hook_entries is on, and it is off by default",
            format!(
                "Set cursor_hook_entries = true under [features] in {config}, or GROK_CURSOR_HOOK_ENTRIES=1"
            ),
        ))
    } else if !file.cursor_entries {
        never(
            "Grok runs Cursor's own entries only from ~/.cursor/hooks.json or the project root's .cursor/hooks.json",
            GROK_CURSOR_ENTRY_FIX,
        )
    } else if let Some(refusal) = refusal {
        Some(refusal.clone())
    } else if key != "preToolUse" {
        never(
            "Grok runs Cursor's own entries only under preToolUse",
            GROK_CURSOR_ENTRY_FIX,
        )
    } else if entry.get("type").and_then(Value::as_str) == Some("prompt") {
        never(
            "Grok does not run Cursor prompt entries yet",
            "Make it a command entry",
        )
    } else if entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| command.trim().is_empty())
    {
        never(
            "Grok refuses a Cursor entry with an empty command",
            "Give the entry a command",
        )
    } else if cursor_matcher_selects_shell(matcher.as_deref()) == Some(false) {
        never(
            "Grok runs Cursor's own entries only for its shell tool, which Cursor calls Shell, and this matcher does not select Shell",
            "Match Shell, or remove the matcher",
        )
    } else {
        None
    };
    GrokHookHandler {
        event: event.unwrap_or(key).to_owned(),
        matcher,
        command,
        skipped,
        merged: None,
        note: None,
        matcher_note: None,
        also: Vec::new(),
        identity: None,
        session_sources: [true, true],
        cursor_entry: true,
    }
}

/// The handlers a hook file registers; `Err` when Grok cannot parse it. A blank file, or one
/// without a `hooks` object, registers none.
fn grok_hook_handlers(
    file: &GrokHookFile,
    content: &str,
    settings: &GrokSettings,
    workspace_root: &Path,
    config: &str,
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
        .then(|| cursor_hook_file_refusal(file, &document, hooks))
        .flatten();
    // A handler Grok's loader refuses: it reports a load error and runs nothing from the item,
    // whatever else the file holds.
    let load_error = |key: &str, item: &Value, matcher: Option<String>, detail: &str, fix: &str| {
        GrokHookHandler {
            event: grok_hook_event(key).unwrap_or(key).to_owned(),
            matcher,
            command: grok_hook_label(item),
            skipped: Some(HookGate::new(
                HookStatus::NeverFires,
                format!("{detail}, which is a load error, so Grok never runs it"),
                fix,
            )),
            merged: None,
            note: None,
            matcher_note: None,
            also: Vec::new(),
            identity: None,
            session_sources: [true, true],
            cursor_entry: false,
        }
    };
    let mut handlers = Vec::new();
    for (key, items) in hooks {
        let event = grok_hook_event(key);
        let Some(items) = items.as_array() else {
            // Grok reads each event as a list of matcher groups (or, in a Cursor file, entries);
            // `null` registers nothing.
            if !items.is_null() {
                handlers.push(load_error(
                    key,
                    items,
                    None,
                    &format!("its {key} step is not a list"),
                    "Make the step a list of matcher groups or entries",
                ));
            }
            continue;
        };
        for item in items {
            // A `hooks` of another type than a list is a load error in every file, a Cursor
            // entry's included; `null` counts as no `hooks` at all.
            if item
                .get("hooks")
                .is_some_and(|hooks| !hooks.is_null() && !hooks.is_array())
            {
                handlers.push(load_error(
                    key,
                    item,
                    None,
                    "its `hooks` is not a list",
                    "Make `hooks` a list of handlers, or remove it",
                ));
            } else if let Some(group) = item.get("hooks").and_then(Value::as_array) {
                // A matcher that is neither text nor `null` makes the whole group a load error.
                if let Some(matcher) = item
                    .get("matcher")
                    .filter(|matcher| !matcher.is_null() && !matcher.is_string())
                {
                    // An empty group still has its row, named after the group itself.
                    let members = if group.is_empty() {
                        vec![item]
                    } else {
                        group.iter().collect()
                    };
                    handlers.extend(members.into_iter().map(|handler| {
                        load_error(
                            key,
                            handler,
                            Some(matcher.to_string()),
                            "its group's `matcher` is not a string",
                            "Write the matcher as a string, such as \"Bash\", or remove it",
                        )
                    }));
                    continue;
                }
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
                // Grok reads a Cursor matcher group's own `command` as an entry it never runs.
                if file.vendor == GrokHookVendor::Cursor
                    && item.get("command").and_then(Value::as_str).is_some()
                {
                    handlers.push(cursor_hook_entry(
                        item,
                        key,
                        event,
                        file,
                        refusal.as_ref(),
                        true,
                        settings,
                        config,
                    ));
                }
            } else if file.vendor == GrokHookVendor::Cursor {
                handlers.push(cursor_hook_entry(
                    item,
                    key,
                    event,
                    file,
                    refusal.as_ref(),
                    false,
                    settings,
                    config,
                ));
            } else {
                handlers.push(load_error(
                    key,
                    item,
                    None,
                    "an entry without a `hooks` list",
                    GROK_GROUP_FIX,
                ));
            }
        }
    }
    Ok(handlers)
}

/// The names Grok's shell tool answers to in a matcher: its own, Claude's and Cursor's.
const GROK_SHELL_TOOL_NAMES: [&str; 3] = ["run_terminal_command", "Bash", "Shell"];

/// Whether a matcher group's matcher selects Grok's shell tool, the only tool Cursor's own
/// entries run for.
fn grok_matcher_selects_shell(matcher: Option<&str>) -> bool {
    matcher.is_none_or(|matcher| {
        GrokMatcher::parse(matcher).is_ok_and(|matcher| {
            GROK_SHELL_TOOL_NAMES
                .iter()
                .any(|name| matcher.selects(name))
        })
    })
}

/// Applies Grok's run-once rule. For each call, Grok selects the matcher groups that match it
/// and runs each command once, from the first copy in Grok's order. A later copy never runs
/// when earlier copies select every call it does: an earlier copy without a matcher, one with
/// the same matcher, or for `SessionStart` earlier copies that cover its sources; it is marked
/// merged. Any other later copy runs for the calls the earlier ones leave, and gets a note. A
/// Cursor entry gives way to any other running hook with the same shell words whose matcher
/// selects the shell tool, the only tool the entry runs for.
fn mark_grok_hook_duplicates(sources: &mut [GrokHookSource]) {
    let running = |sources: &[GrokHookSource]| {
        sources
            .iter()
            .enumerate()
            .flat_map(|(source_index, source)| {
                source
                    .handlers
                    .iter()
                    .enumerate()
                    .filter(move |(_, handler)| source.runs(handler))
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
    for (_, copies) in groups.iter().filter(|(_, copies)| copies.len() > 1) {
        let cursor = copies
            .iter()
            .any(|copy| sources[copy.0].vendor == GrokHookVendor::Cursor);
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
                join_names(&names)
            };
            let cursor_rule = if cursor {
                "; with a copy in a Cursor hooks.json, Grok also reads its reply by Cursor's rules and keeps the stricter result"
            } else {
                ""
            };
            match covering {
                Some(indices) => {
                    let merged = format!(
                        "same command as in {}, whose matcher selects every call this one does; Grok runs it once per call, from there{cursor_rule}",
                        names(&mut indices.into_iter())
                    );
                    sources[source_index].handlers[handler_index].merged = Some(merged);
                }
                None => {
                    let note = format!(
                        "runs only for calls the matcher of the same command in {} does not select; Grok runs a command once per call, from the first file whose matcher selects the call{cursor_rule}",
                        names(&mut earlier.iter().map(|copy| copy.0))
                    );
                    sources[source_index].handlers[handler_index].note = Some(note);
                }
            }
        }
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
                    && grok_matcher_selects_shell(other.matcher.as_deref())
                    && other.command.split_whitespace().eq(words.iter().copied())
            });
        if let Some((runner_source, _)) = runner {
            let runner = sources[runner_source].display.clone();
            sources[source_index].handlers[handler_index].merged =
                Some(format!("Grok runs the same command from {runner} instead"));
        }
    }
}

/// One kind of call a repeated command's copies may each select, while plugin repeats are counted.
enum GrokCall {
    /// A `SessionStart` source, by its index in `GROK_SESSION_SOURCES`.
    Source(usize),
    /// A tool no copy's matcher lists, which only a copy without a matcher selects.
    Unlisted,
    /// A tool name a copy's matcher lists.
    Tool(String),
    /// Whatever a matcher every copy shares selects.
    Matching(String),
}

impl GrokCall {
    fn selected_by(&self, handler: &GrokHookHandler) -> bool {
        match self {
            Self::Source(source) => handler.session_sources[*source],
            Self::Unlisted => handler.matcher.is_none(),
            Self::Tool(name) => handler.matcher.as_deref().is_none_or(|matcher| {
                GrokMatcher::parse(matcher).is_ok_and(|matcher| matcher.selects(name))
            }),
            Self::Matching(shared) => handler.matcher.as_deref() == Some(shared.as_str()),
        }
    }
}

/// Marks plugin copies that run besides another running copy of the same command on the same
/// event: a plugin's copy never merges, so Grok runs the command once per plugin copy whose
/// matcher selects a call, plus once for the other copies between them. The count is the most
/// copies one call selects, over `SessionStart`'s sources or the names the copies' matchers
/// list; a call no listed name covers is selected only by copies without a matcher. Two
/// different regular-expression matchers are not compared.
fn mark_grok_plugin_repeats(sources: &mut [GrokHookSource]) {
    // Copies keyed by event and shell words.
    let mut groups: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        for (handler_index, handler) in source.handlers.iter().enumerate() {
            if !source.runs(handler) || handler.cursor_entry {
                continue;
            }
            let key = format!(
                "{}\u{0}{}",
                handler.event,
                handler
                    .command
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            match groups.iter_mut().find(|(candidate, _)| *candidate == key) {
                Some((_, copies)) => copies.push((source_index, handler_index)),
                None => groups.push((key, vec![(source_index, handler_index)])),
            }
        }
    }
    for (_, copies) in groups {
        let handler = |&(source, handler): &(usize, usize)| &sources[source].handlers[handler];
        let plugin = |copy: &(usize, usize)| sources[copy.0].vendor == GrokHookVendor::Plugin;
        if !copies.iter().any(plugin) || copies.len() < 2 {
            continue;
        }
        let event = handler(&copies[0]).event.clone();
        // Each call a copy may select.
        let calls = if event == "SessionStart" {
            (0..GROK_SESSION_SOURCES.len())
                .map(GrokCall::Source)
                .collect::<Vec<_>>()
        } else {
            let mut calls = vec![GrokCall::Unlisted];
            for copy in &copies {
                if let Some(Ok(GrokMatcher::Names(listed))) =
                    handler(copy).matcher.as_deref().map(GrokMatcher::parse)
                {
                    calls.extend(listed.into_iter().map(GrokCall::Tool));
                }
            }
            if let Some(first) = handler(&copies[0]).matcher.clone()
                && copies
                    .iter()
                    .all(|copy| handler(copy).matcher.as_deref() == Some(first.as_str()))
            {
                calls.push(GrokCall::Matching(first));
            }
            calls
        };
        let times = calls
            .iter()
            .map(|selects| {
                let selected = copies
                    .iter()
                    .filter(|copy| selects.selected_by(handler(copy)))
                    .collect::<Vec<_>>();
                let plugins = selected.iter().filter(|copy| plugin(copy)).count();
                plugins + usize::from(plugins < selected.len())
            })
            .max()
            .unwrap_or_default();
        if times < 2 {
            continue;
        }
        let mut seen = HashSet::new();
        let files = copies
            .iter()
            .filter(|copy| seen.insert(copy.0))
            .map(|copy| sources[copy.0].display.clone())
            .collect::<Vec<_>>();
        let files = files.iter().map(String::as_str).collect::<Vec<_>>();
        let gate = HookGate::new(
            HookStatus::RunsTimes(times),
            format!(
                "Grok runs a plugin's copy of a command besides every other copy whose matcher selects the same call, and this {event} command is in {}",
                join_names(&files)
            ),
            "Keep one copy of the command",
        );
        for (source_index, handler_index) in copies {
            let handler = &mut sources[source_index].handlers[handler_index];
            add_hook_gate(&mut handler.skipped, &mut handler.also, gate.clone());
        }
    }
}

/// Grok's hooks for a session launched in `directory`, each copy with its status: Claude and
/// Cursor hooks run as foreign hooks, a command registered in several files runs once, and an
/// untrusted folder holds every hook back in an interactive session. Reads and parses every
/// hook file, so the TUI calls it only on its reload worker.
pub(super) fn resolve_grok_hooks(directory: &Path, paths: &Paths) -> RuntimeHooks {
    let settings = grok_settings(paths);
    let (root, in_repo) = grok_workspace_root(directory, paths);
    let trusted = grok_folder_trusted(&settings, &root, in_repo, paths);
    // The launch directory's own spelling, ".", would not say which folder to trust.
    let root_display = grok_home_display(&root, paths);
    let config = grok_config_display(&settings, paths);
    let trust_fix = grok_trust_fix(&settings, paths);
    let mut loaded = HashMap::new();
    let mut sources = Vec::new();
    for file in grok_hook_files(&settings, &root, directory, paths) {
        let Ok(content) = fs::read_to_string(&file.path) else {
            continue;
        };
        let display = display_path(&file.path, paths, directory);
        let cell = match file.vendor {
            GrokHookVendor::Claude => Some((
                GrokCompatCell::ClaudeHooks,
                format!(
                    "Set hooks = true under [compat.claude] in {config} and unset GROK_CLAUDE_HOOKS_ENABLED"
                ),
            )),
            GrokHookVendor::Cursor => Some((
                GrokCompatCell::CursorHooks,
                format!(
                    "Set hooks = true under [compat.cursor] in {config} and unset GROK_CURSOR_HOOKS_ENABLED"
                ),
            )),
            GrokHookVendor::Grok | GrokHookVendor::Plugin => None,
        };
        let identity = grok_hook_file_identity(&file.path);
        let mut skipped = file.skipped.clone();
        let mut also = file.also.clone();
        if let Some((reason, fix)) =
            cell.and_then(|(cell, fix)| settings.disabled_reason(cell).map(|reason| (reason, fix)))
        {
            add_hook_gate(
                &mut skipped,
                &mut also,
                HookGate::new(HookStatus::Off, reason, fix),
            );
        }
        if file.project && !trusted {
            add_hook_gate(
                &mut skipped,
                &mut also,
                HookGate::new(
                    HookStatus::HeldBack,
                    format!(
                        "Grok hasn't trusted {root_display}, and it runs project hooks only in a trusted folder"
                    ),
                    trust_fix.clone(),
                ),
            );
        }
        let same_file_as = if skipped.is_none() {
            identity
                .as_ref()
                .and_then(|identity| loaded.get(identity))
                .cloned()
        } else {
            None
        };
        let handlers = match grok_hook_handlers(&file, &content, &settings, &root, &config) {
            // A file that registers no hooks, such as a settings file without `hooks`, is no
            // hook source.
            Ok(handlers) if handlers.is_empty() => continue,
            Ok(handlers) => handlers,
            Err(error) => {
                // A file Grok cannot parse is dropped whether or not the folder is trusted, and
                // whatever the hash of the plugin ID that enables it; the other gates stay.
                let dropped = HookGate::new(
                    HookStatus::Dropped,
                    format!("Grok cannot parse {display}: {error}"),
                    "Fix the file's syntax",
                );
                let decides = skipped.as_ref().is_none_or(|gate| {
                    matches!(gate.status, HookStatus::HeldBack | HookStatus::Unknown)
                });
                if decides {
                    also.splice(0..0, skipped.replace(dropped));
                } else {
                    add_hook_gate(&mut skipped, &mut also, dropped);
                }
                Vec::new()
            }
        };
        if skipped.is_none()
            && same_file_as.is_none()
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
            also,
            same_file_as,
            handlers,
            content: content.into(),
        });
    }
    // A second path to a file Grok already loaded adds nothing.
    for source in &mut sources {
        if let Some(original) = &source.same_file_as {
            for handler in &mut source.handlers {
                handler.merged = Some(format!("same file as {original}; Grok loads it once"));
            }
        }
    }
    mark_grok_hook_duplicates(&mut sources);
    mark_grok_plugin_repeats(&mut sources);

    let mut copies = Vec::new();
    for source in &sources {
        let origin = source.plugin.as_ref().map_or_else(
            || source.vendor.label().to_owned(),
            |plugin| format!("plugin {plugin}"),
        );
        let foreign = match source.vendor {
            GrokHookVendor::Claude => Some((
                "Claude",
                format!(
                    "Set hooks = false under [compat.claude] in {config}, or GROK_CLAUDE_HOOKS_ENABLED=0, to stop Grok running Claude's hooks"
                ),
            )),
            GrokHookVendor::Cursor => Some((
                "Cursor",
                format!(
                    "Set hooks = false under [compat.cursor] in {config}, or GROK_CURSOR_HOOKS_ENABLED=0, to stop Grok running Cursor's hooks"
                ),
            )),
            GrokHookVendor::Grok | GrokHookVendor::Plugin => None,
        };
        let copy = |handler: Option<&GrokHookHandler>| {
            // The file's gate decides, such as project trust; the handler's own gates stay as
            // further problems.
            let mut gate = source.skipped.clone();
            let mut also = source.also.clone();
            for own in handler
                .into_iter()
                .flat_map(|handler| handler.skipped.iter().chain(&handler.also))
            {
                add_hook_gate(&mut gate, &mut also, own.clone());
            }
            let merged = handler.and_then(|handler| handler.merged.clone());
            if merged.is_none()
                && let Some((vendor, fix)) = &foreign
            {
                add_hook_gate(
                    &mut gate,
                    &mut also,
                    HookGate::new(
                        HookStatus::RunsForeign,
                        format!(
                            "Grok runs this {vendor} hook with CLAUDE_PROJECT_DIR set and no Claude marker such as CLAUDECODE, so it cannot tell it runs under Grok unless it checks GROK_AGENT or GROK_HOOK_EVENT"
                        ),
                        fix.clone(),
                    ),
                );
            }
            // An untrusted folder holds back an interactive session's hooks, also ones another
            // gate already stops; headless `grok -p` runs the ones outside the project anyway.
            if !trusted {
                add_hook_gate(
                    &mut gate,
                    &mut also,
                    HookGate::new(
                        HookStatus::HeldBack,
                        format!("Grok hasn't trusted {root_display}"),
                        trust_fix.clone(),
                    )
                    .interactive(),
                );
            }
            let note = [
                merged.or_else(|| handler.and_then(|handler| handler.note.clone())),
                handler.and_then(|handler| handler.matcher_note.clone()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            let note = (!note.is_empty()).then(|| note.join("; "));
            HookCopy {
                name: None,
                path: source.path.clone(),
                display: source.display.clone(),
                origin: origin.clone(),
                event: handler.map_or_else(String::new, |handler| handler.event.clone()),
                matcher: handler.and_then(|handler| handler.matcher.clone()),
                command: handler.map_or_else(String::new, |handler| handler.command.clone()),
                gate,
                also,
                note,
                inert: false,
            }
        };
        if source.handlers.is_empty() {
            // A file Grok cannot parse names no hook; the row is the file.
            copies.push(HookCopy {
                name: Some(source.display.clone()),
                ..copy(None)
            });
        }
        copies.extend(source.handlers.iter().map(|handler| copy(Some(handler))));
    }
    let files = sources
        .into_iter()
        .map(|source| HookFile {
            path: source.path,
            display: source.display,
            content: source.content,
        })
        .collect();
    RuntimeHooks::new(ContextRuntime::Grok, copies, files, paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::hook_report::HookOutcome;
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

    /// The copy of the command ending in `label` that `display` registers.
    fn copy<'a>(hooks: &'a RuntimeHooks, display: &str, label: &str) -> &'a HookCopy {
        hooks
            .hooks
            .iter()
            .flat_map(|hook| &hook.copies)
            .find(|copy| copy.display == display && copy.command.ends_with(label))
            .unwrap_or_else(|| panic!("no copy {display} {label}"))
    }

    fn status(hooks: &RuntimeHooks, display: &str, label: &str) -> HookStatus {
        copy(hooks, display, label).status()
    }

    /// The copy's gate reason, if something keeps it from plainly running.
    fn reason<'a>(hooks: &'a RuntimeHooks, display: &str, label: &str) -> &'a str {
        copy(hooks, display, label)
            .gate
            .as_ref()
            .map_or("", |gate| gate.reason.as_str())
    }

    fn note<'a>(hooks: &'a RuntimeHooks, display: &str, label: &str) -> &'a str {
        copy(hooks, display, label).note.as_deref().unwrap_or("")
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
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/bin/h.sh claude-local"}]},{"matcher":"startup|resume","hooks":[{"type":"command","command":"/bin/h.sh claude-startup"}]},{"matcher":"^(startup|compact)$","hooks":[{"type":"command","command":"/bin/h.sh claude-regex"}]},{"matcher":"^(new|startup)$","hooks":[{"type":"command","command":"/bin/h.sh claude-new"}]},{"matcher":"new|load|startup","hooks":[{"type":"command","command":"/bin/h.sh claude-covered"}]}]}}"#,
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
        // A project file Grok cannot parse is dropped, trusted or not.
        write(&repo.join(".grok/hooks/broken.json"), "{ not json");
        let resolve = || resolve_grok_hooks(&cwd, &paths);

        // Untrusted: project files wait for folder trust; your own hooks still run headless,
        // so only an interactive session holds them back.
        let hooks = resolve();
        let project = copy(&hooks, "~/work/repo/.grok/hooks/p.json", "grok-project");
        let user = copy(&hooks, "~/.grok/hooks/b.json", "grok-user");
        assert_eq!(
            hooks
                .hook("~/work/repo/.grok/hooks/broken.json")
                .unwrap()
                .status(),
            HookStatus::Dropped
        );
        for (copy, interactive_only) in [(project, false), (user, true)] {
            let gate = copy.gate.as_ref().unwrap();
            assert_eq!(gate.status, HookStatus::HeldBack);
            assert_eq!(gate.interactive_only, interactive_only);
            assert!(gate.reason.contains("~/work/repo"), "{}", gate.reason);
            assert!(gate.fix.contains("trusted_folders.toml"));
        }
        // A plugin's repeat stays on the copy while trust holds it back.
        let dup = copy(&hooks, "~/.grok/config.toml", "dup");
        assert_eq!(dup.status(), HookStatus::HeldBack);
        assert_eq!(
            dup.also.iter().map(|gate| gate.status).collect::<Vec<_>>(),
            [HookStatus::RunsTimes(2)]
        );

        write(
            &home.join(".grok/trusted_folders.toml"),
            &format!(
                "[folders.{:?}]\ntrusted = true\n",
                repo.display().to_string()
            ),
        );
        let hooks = resolve();
        let order = hooks
            .files
            .iter()
            .map(|file| file.display.as_str())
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
                "~/work/repo/.grok/hooks/broken.json",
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
            copy(&hooks, "~/work/repo/.grok/hooks/p.json", "grok-project").event,
            "SessionStart"
        );
        // The same command runs once, from the first source; a plugin's copy is its own, so
        // the command runs twice per event.
        for display in [
            "~/.grok/hooks/b.json",
            "~/.claude/settings.json",
            "~/work/repo/.grok/hooks/p.json",
        ] {
            assert_eq!(
                status(&hooks, display, "dup"),
                HookStatus::Runs,
                "{display}"
            );
            assert!(
                note(&hooks, display, "dup").contains("~/.grok/config.toml"),
                "{display}"
            );
        }
        for display in [
            "~/.grok/config.toml",
            "~/.grok/installed-plugins/marker-1/hooks/hooks.json",
        ] {
            assert_eq!(
                status(&hooks, display, "dup"),
                HookStatus::RunsTimes(2),
                "{display}"
            );
        }
        // Claude-only handlers, events and SessionStart sources never fire under Grok.
        for label in ["claude-startup", "claude-regex"] {
            assert_eq!(
                status(&hooks, "~/.claude/settings.local.json", label),
                HookStatus::NeverFires
            );
            assert!(reason(&hooks, "~/.claude/settings.local.json", label).contains("new or load"));
        }
        assert_eq!(
            status(&hooks, "~/.claude/settings.local.json", "claude-new"),
            HookStatus::RunsForeign
        );
        // Beside Grok's own sources, a Claude source name costs nothing: a note, not a problem.
        assert_eq!(
            status(&hooks, "~/.claude/settings.local.json", "claude-covered"),
            HookStatus::RunsForeign
        );
        assert!(
            note(&hooks, "~/.claude/settings.local.json", "claude-covered")
                .contains("startup, which no Grok SessionStart source answers to"),
            "{}",
            note(&hooks, "~/.claude/settings.local.json", "claude-covered")
        );
        assert_eq!(
            status(&hooks, "~/.claude/settings.json", "check"),
            HookStatus::NeverFires
        );
        assert!(reason(&hooks, "~/.claude/settings.json", "unknown").contains("PermissionRequest"));
        assert_eq!(
            status(&hooks, "~/.cursor/hooks.json", "guard"),
            HookStatus::Off
        );
        assert!(reason(&hooks, "~/.cursor/hooks.json", "guard").contains("cursor_hook_entries"));
        assert_eq!(
            status(&hooks, "~/.grok/plugins/idle/hooks/hooks.json", "idle"),
            HookStatus::Off
        );
        assert!(
            reason(&hooks, "~/.grok/plugins/idle/hooks/hooks.json", "idle")
                .contains("[plugins] enabled")
        );
        assert!(
            reason(
                &hooks,
                "~/.grok/plugins/demo-user/hooks/hooks.json",
                "demo-user"
            )
            .contains("~/work/repo/.grok/plugins/demo-project")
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
            assert_eq!(
                status(&hooks, display, label),
                HookStatus::Runs,
                "{display}"
            );
        }
        // Claude and Cursor matcher groups run as foreign hooks; Cursor's own entries do not run.
        assert_eq!(
            status(
                &hooks,
                "~/work/repo/.claude/settings.json",
                "claude-project"
            ),
            HookStatus::RunsForeign
        );
        assert!(
            copy(
                &hooks,
                "~/work/repo/.claude/settings.json",
                "claude-project"
            )
            .gate
            .as_ref()
            .is_some_and(|gate| gate.fix.contains("GROK_CLAUDE_HOOKS_ENABLED=0"))
        );
        assert_eq!(
            status(&hooks, "~/work/repo/.cursor/hooks.json", "cursor-project"),
            HookStatus::RunsForeign
        );
        assert!(
            !hooks
                .hooks
                .iter()
                .flat_map(|hook| &hook.copies)
                .any(|copy| copy.status() == HookStatus::HeldBack)
        );

        // With entries on, Cursor's preToolUse entry gives way to the Grok hook with its command,
        // and its other entries still do not run; a compat cell turns Claude's files off.
        write(
            &home.join(".grok/config.toml"),
            &format!(
                "{config}\n[features]\ncursor_hook_entries = true\n\n[compat.claude]\nhooks = false\n"
            ),
        );
        let hooks = resolve();
        assert_eq!(
            status(&hooks, "~/.cursor/hooks.json", "guard"),
            HookStatus::Runs
        );
        assert!(note(&hooks, "~/.cursor/hooks.json", "guard").contains("~/.grok/hooks/a.json"));
        assert!(
            reason(&hooks, "~/.cursor/hooks.json", "cursor-entry")
                .contains("only under preToolUse")
        );
        for display in [
            "~/.claude/settings.json",
            "~/work/repo/.claude/settings.json",
        ] {
            let copies = hooks
                .hooks
                .iter()
                .flat_map(|hook| &hook.copies)
                .filter(|copy| copy.display == display)
                .collect::<Vec<_>>();
            assert!(!copies.is_empty());
            for copy in copies {
                assert_eq!(copy.status(), HookStatus::Off);
                assert!(
                    copy.gate
                        .as_ref()
                        .unwrap()
                        .reason
                        .contains("[compat.claude] hooks")
                );
            }
        }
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
        write(&home.join(".grok/hooks/d.json"), "{ not json");
        // A plugin's copy never merges: it repeats a command whose other copy selects the same
        // session source, but not one whose matchers name other tools.
        write(
            &home.join(".grok/config.toml"),
            "[plugins]\nenabled = [\"overlap\"]\n",
        );
        let plugin = home.join(".grok/plugins/overlap");
        write(&plugin.join("plugin.json"), r#"{"name":"overlap"}"#);
        write(
            &plugin.join("hooks/hooks.json"),
            &format!(
                r#"{{"hooks":{{"SessionStart":[{}],"PreToolUse":[{}]}}}}"#,
                group("new", &command("covered")),
                group("Write", &command("tool")),
            ),
        );
        let launch = home.join("work");
        fs::create_dir_all(&launch).unwrap();
        write(
            &home.join(".grok/trusted_folders.toml"),
            &format!(
                "[folders.{:?}]\ntrusted = true\n",
                launch.display().to_string()
            ),
        );
        let hooks = resolve_grok_hooks(&launch, &paths);
        // An earlier copy selects only `load`, so a new session runs the Claude copy.
        assert_eq!(
            status(&hooks, "~/.claude/settings.json", "by-source"),
            HookStatus::RunsForeign
        );
        assert!(
            note(&hooks, "~/.claude/settings.json", "by-source").contains("~/.grok/hooks/a.json")
        );
        // Earlier copies covering both sources leave nothing for the Cursor copy.
        assert!(
            note(&hooks, "~/.cursor/hooks.json", "by-source")
                .contains("~/.grok/hooks/a.json and ~/.claude/settings.json")
        );
        assert!(note(&hooks, "~/.cursor/hooks.json", "by-source").contains("Cursor's rules"));
        assert!(
            note(&hooks, "~/.claude/settings.json", "covered").contains("~/.grok/hooks/a.json")
        );
        // A missing env and an empty one are the same handler.
        assert!(note(&hooks, "~/.claude/settings.json", "env").contains("same command"));
        // On other events, only a missing or identical matcher covers a later copy.
        assert_eq!(
            status(&hooks, "~/.claude/settings.json", "tool"),
            HookStatus::RunsForeign
        );
        assert!(note(&hooks, "~/.claude/settings.json", "edit").contains("same command"));
        let overlap = "~/.grok/plugins/overlap/hooks/hooks.json";
        assert_eq!(status(&hooks, overlap, "covered"), HookStatus::RunsTimes(2));
        assert_eq!(
            status(&hooks, "~/.grok/hooks/a.json", "covered"),
            HookStatus::RunsTimes(2)
        );
        assert_eq!(status(&hooks, overlap, "tool"), HookStatus::Runs);
        let c = hooks
            .hooks
            .iter()
            .flat_map(|hook| &hook.copies)
            .filter(|copy| copy.display == "~/.grok/hooks/c.json")
            .collect::<Vec<_>>();
        assert_eq!(c.len(), 5);
        assert!(c.iter().all(|copy| copy.status() == HookStatus::NeverFires));
        assert!(
            reason(&hooks, "~/.grok/hooks/c.json", "invalid")
                .contains("not a valid regular expression")
        );
        assert!(reason(&hooks, "~/.grok/hooks/c.json", "lookahead").contains("new or load"));
        // A file Grok cannot parse is a row of its own.
        let dropped = hooks.hook("~/.grok/hooks/d.json").unwrap();
        assert_eq!(dropped.status(), HookStatus::Dropped);
        assert_eq!(dropped.problems()[0].outcome, HookOutcome::DoesNotRun);
    }

    /// A trusted folder outside any repository to launch Grok in, so home files display as `~/…`.
    fn trusted_launch(home: &Path) -> PathBuf {
        let launch = home.join("work");
        fs::create_dir_all(&launch).unwrap();
        write(
            &home.join(".grok/trusted_folders.toml"),
            &format!(
                "[folders.{:?}]\ntrusted = true\n",
                launch.display().to_string()
            ),
        );
        launch
    }

    #[test]
    fn grok_runs_cursor_entries_only_from_a_hooks_json_cursor_accepts() {
        let temp = TempDir::new().unwrap();
        let home = fs::canonicalize(temp.path()).unwrap();
        let paths = Paths::for_home(&home);
        write(
            &home.join(".grok/config.toml"),
            "[features]\ncursor_hook_entries = true\n",
        );
        let cursor = home.join(".cursor/hooks.json");
        let display = "~/.cursor/hooks.json";
        let launch = trusted_launch(&home);
        let resolve = |content: &str| {
            write(&cursor, content);
            resolve_grok_hooks(&launch, &paths)
        };

        // A field Cursor refuses keeps every entry from running, while matcher groups still run.
        let hooks = resolve(
            r#"{"version":1,"hooks":{"preToolUse":[{"command":"/bin/h.sh entry","timeout":0}],"sessionStart":[{"hooks":[{"type":"command","command":"/bin/h.sh group"}]}]}}"#,
        );
        assert_eq!(status(&hooks, display, "entry"), HookStatus::Dropped);
        assert!(reason(&hooks, display, "entry").contains("`timeout`"));
        assert_eq!(status(&hooks, display, "group"), HookStatus::RunsForeign);
        // So does a step Cursor doesn't know, even one Grok runs.
        let hooks = resolve(
            r#"{"version":1,"hooks":{"preToolUse":[{"command":"/bin/h.sh entry"}],"notification":[{"command":"/bin/h.sh note"}]}}"#,
        );
        assert_eq!(status(&hooks, display, "entry"), HookStatus::Dropped);
        assert!(reason(&hooks, display, "entry").contains("notification"));
        // A step that is not a list and a group whose matcher is not a string are load errors,
        // reported as rows of their own; a sibling group still runs.
        let hooks = resolve(
            r#"{"version":1,"hooks":{"preToolUse":{"command":"/bin/h.sh map"},"sessionStart":[{"matcher":42,"hooks":[{"type":"command","command":"/bin/h.sh numbered"}]},{"matcher":42,"hooks":[]},{"hooks":[{"type":"command","command":"/bin/h.sh sibling"}]}]}}"#,
        );
        assert_eq!(status(&hooks, display, "map"), HookStatus::NeverFires);
        assert!(reason(&hooks, display, "map").contains("preToolUse step is not a list"));
        assert_eq!(status(&hooks, display, "numbered"), HookStatus::NeverFires);
        assert!(reason(&hooks, display, "numbered").contains("`matcher` is not a string"));
        // A group with no handlers keeps its row too.
        assert_eq!(
            status(&hooks, display, NO_HOOK_COMMAND),
            HookStatus::NeverFires
        );
        assert_eq!(status(&hooks, display, "sibling"), HookStatus::RunsForeign);

        // A version written 1.0 is a positive integer. Entries run only for the shell tool, by
        // Cursor's matching: `Sh` is part of Shell, Claude's `Read` matches no shell call, and a
        // regular expression Grok can't match as Cursor does stops every entry in the file.
        let entries = |extra: &str| {
            format!(
                r#"{{"version":1.0,"hooks":{{"preToolUse":[{{"command":"/bin/h.sh part","matcher":"Sh"}},{{"command":"/bin/h.sh read","matcher":"Read"}},{{"command":"/bin/h.sh beside","hooks":[{{"type":"command","command":"/bin/h.sh inner"}}]}}{extra}]}}}}"#
            )
        };
        let hooks = resolve(&entries(
            r#",{"command":"/bin/h.sh mistyped","hooks":"oops"}"#,
        ));
        assert_eq!(status(&hooks, display, "part"), HookStatus::RunsForeign);
        // A `hooks` that is not a list is a load error, not one of Cursor's entries.
        assert_eq!(status(&hooks, display, "mistyped"), HookStatus::NeverFires);
        assert_eq!(status(&hooks, display, "read"), HookStatus::NeverFires);
        assert!(reason(&hooks, display, "read").contains("Shell"));
        // A matcher group's own `command` never runs; its hooks list does.
        assert_eq!(status(&hooks, display, "beside"), HookStatus::NeverFires);
        assert_eq!(status(&hooks, display, "inner"), HookStatus::RunsForeign);
        let hooks = resolve(&entries(
            r#",{"command":"/bin/h.sh mcp","matcher":"MCP:.*"}"#,
        ));
        for label in ["part", "mcp"] {
            assert_eq!(status(&hooks, display, label), HookStatus::NeverFires);
            assert!(reason(&hooks, display, label).contains("MCP:.*"));
        }
        assert_eq!(status(&hooks, display, "inner"), HookStatus::RunsForeign);

        // An entry gives way only to a copy whose matcher selects the shell call.
        write(
            &home.join(".grok/hooks/g.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"/bin/h.sh read-only"}]},{"matcher":"Bash","hooks":[{"type":"command","command":"/bin/h.sh shell"}]}]}}"#,
        );
        let hooks = resolve(
            r#"{"version":1,"hooks":{"preToolUse":[{"command":"/bin/h.sh read-only"},{"command":"/bin/h.sh shell"}]}}"#,
        );
        assert_eq!(
            status(&hooks, display, "read-only"),
            HookStatus::RunsForeign
        );
        assert!(note(&hooks, display, "shell").contains("~/.grok/hooks/g.json"));

        // Grok refuses a symlinked hooks.json for its entries, though Cursor runs one.
        let real = home.join("dotfiles/hooks.json");
        write(
            &real,
            r#"{"version":1,"hooks":{"preToolUse":[{"command":"/bin/h.sh linked"}]}}"#,
        );
        fs::remove_file(&cursor).unwrap();
        std::os::unix::fs::symlink(&real, &cursor).unwrap();
        let hooks = resolve_grok_hooks(&launch, &paths);
        assert_eq!(status(&hooks, display, "linked"), HookStatus::Dropped);
        assert!(reason(&hooks, display, "linked").contains("symlink"));
    }

    #[test]
    fn grok_names_plugins_by_manifest_or_folder_and_skips_names_it_refuses() {
        let temp = TempDir::new().unwrap();
        let home = fs::canonicalize(temp.path()).unwrap();
        let paths = Paths::for_home(&home);
        let elsewhere = TempDir::new().unwrap();
        let outside = fs::canonicalize(elsewhere.path()).unwrap().join("outside");
        write(
            &outside.join("hooks/hooks.json"),
            &hook_json(&[("SessionStart", &["outside"])]),
        );
        write(
            &home.join(".grok/config.toml"),
            &format!(
                "[plugins]\nenabled = [\"my-plug\", \"Shouty\", \"from-grok\", \"tools\", \"typed\", \"user/abc/pid\", \"skip\", \"user/abc/broken\"]\ndisabled = [\"user/abc/skip\", \"user/abc/idle\", \"config/abc/outside\"]\npaths = [{:?}]\n",
                outside.display().to_string()
            ),
        );
        let plugin = |folder: &str, label: &str| {
            let directory = home.join(".grok/plugins").join(folder);
            write(
                &directory.join("hooks/hooks.json"),
                &hook_json(&[("SessionStart", &[label])]),
            );
            directory
        };
        // A folder name becomes a lowercase slug, so `[plugins] enabled` must list the slug.
        plugin("My Plug", "slug");
        plugin("Shouty", "shouty");
        // `.grok-plugin/plugin.json` names the plugin before `.claude-plugin/plugin.json`.
        let both = plugin("both", "both");
        write(
            &both.join(".grok-plugin/plugin.json"),
            r#"{"name":"from-grok"}"#,
        );
        write(
            &both.join(".claude-plugin/plugin.json"),
            r#"{"name":"from-claude"}"#,
        );
        // Grok does not load a plugin whose manifest name it refuses, so it hides no other.
        write(
            &plugin("a-refused", "refused").join("plugin.json"),
            r#"{"name":"Tools"}"#,
        );
        write(
            &plugin("b-tools", "tools").join("plugin.json"),
            r#"{"name":"tools"}"#,
        );

        // Nor does one whose manifest gives a field the wrong type, such as a number `version`.
        write(
            &plugin("a-typed", "typed-refused").join(".grok-plugin/plugin.json"),
            r#"{"name":"typed","version":7}"#,
        );
        write(
            &plugin("b-typed", "typed").join("plugin.json"),
            r#"{"name":"typed","version":"1.0.0"}"#,
        );

        // A full plugin ID counts only when its hash is Grok's, which mdmanager cannot check; a
        // plugin no list enables stays off whatever a disabled ID says.
        plugin("pid", "by-id");
        plugin("skip", "skip");
        plugin("idle", "idle");
        // A known obstacle decides over an unknown ID, which stays as a further problem.
        write(
            &plugin("broken", "broken").join("hooks/hooks.json"),
            "{ not json",
        );

        let hooks = resolve_grok_hooks(&trusted_launch(&home), &paths);
        let display = |folder: &str| format!("~/.grok/plugins/{folder}/hooks/hooks.json");
        for (folder, label) in [("pid", "by-id"), ("skip", "skip")] {
            assert_eq!(
                status(&hooks, &display(folder), label),
                HookStatus::Unknown,
                "{folder}"
            );
            assert!(reason(&hooks, &display(folder), label).contains("user/abc/"));
        }
        assert_eq!(
            hooks
                .hook("h")
                .unwrap()
                .problems()
                .iter()
                .filter(|problem| matches!(problem.outcome, HookOutcome::MayMiss(_)))
                .count(),
            2
        );
        assert_eq!(status(&hooks, &display("idle"), "idle"), HookStatus::Off);
        let also = |copy: &HookCopy| copy.also.iter().map(|gate| gate.status).collect::<Vec<_>>();
        let broken = hooks
            .hooks
            .iter()
            .flat_map(|hook| &hook.copies)
            .find(|copy| copy.display == display("broken"))
            .unwrap();
        assert_eq!(broken.status(), HookStatus::Dropped);
        assert_eq!(also(broken), [HookStatus::Unknown]);
        let outside_copy = hooks
            .hooks
            .iter()
            .flat_map(|hook| &hook.copies)
            .find(|copy| copy.command.ends_with("outside"))
            .unwrap();
        assert_eq!(outside_copy.status(), HookStatus::HeldBack);
        assert_eq!(also(outside_copy), [HookStatus::Unknown]);
        assert_eq!(
            status(&hooks, &display("My Plug"), "slug"),
            HookStatus::Runs
        );
        assert_eq!(
            status(&hooks, &display("Shouty"), "shouty"),
            HookStatus::Off
        );
        assert!(reason(&hooks, &display("Shouty"), "shouty").contains("shouty plugin"));
        assert_eq!(status(&hooks, &display("both"), "both"), HookStatus::Runs);
        assert_eq!(
            status(&hooks, &display("a-refused"), "refused"),
            HookStatus::Dropped
        );
        assert!(reason(&hooks, &display("a-refused"), "refused").contains("\"Tools\""));
        assert_eq!(
            status(&hooks, &display("b-tools"), "tools"),
            HookStatus::Runs
        );
        assert_eq!(
            status(&hooks, &display("a-typed"), "typed-refused"),
            HookStatus::Dropped
        );
        assert!(reason(&hooks, &display("a-typed"), "typed-refused").contains("`version`"));
        assert_eq!(
            status(&hooks, &display("b-typed"), "/bin/h.sh typed"),
            HookStatus::Runs
        );
    }
}
