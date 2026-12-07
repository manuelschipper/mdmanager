//! Antigravity's hook sources, modeled on agy 1.5.25 in offline fixture runs (research task
//! mdmanager-222 §1) and its `/hooks` listing. Context reports which hooks a session runs, in
//! which order, and where a hook silently never runs; mdmanager never edits, deploys or turns off
//! hooks. The Antigravity IDE and 2.0 App are documented, not observed, to share these files.
//!
//! agy reads `~/.gemini/config/hooks.json`, a `hooks.json` in each dot directory along its walk,
//! and the root `hooks.json` of each enabled plugin. It merges every named hook from every file,
//! runs them in hook-name order, and never merges copies of one command. JSON keys match
//! ignoring case, as Go's decoder does.
//!
//! Unsupported: organization-required hooks, Agent Plugins 1.1.0 portable `hooks.json`, MCP
//! tool names in matchers, and the order between copies of one hook name beyond workspace, then
//! user, then plugin (one observation).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::antigravity::{
    ANTIGRAVITY_DOT_DIRECTORIES, AntigravityPluginScan, antigravity_held_back_reason,
    antigravity_home, antigravity_path_bytes,
};
use super::display_path;
use crate::config::Paths;

/// The hook file Antigravity reads in `~/.gemini/config`, in each dot directory of its walk and
/// at each plugin's root.
pub(crate) const ANTIGRAVITY_HOOK_FILE: &str = "hooks.json";

/// Events whose list holds handlers directly, in the order a session fires them.
const ANTIGRAVITY_FLAT_HOOK_EVENTS: [&str; 4] =
    ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];

/// Events whose list holds `{matcher, hooks}` groups, matched against the tool name.
const ANTIGRAVITY_TOOL_HOOK_EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];

/// The order a session fires events: `PreInvocation` and `PostInvocation` once per model call.
const ANTIGRAVITY_HOOK_EVENT_ORDER: [&str; 6] = [
    "SessionStart",
    "PreInvocation",
    "PreToolUse",
    "PostToolUse",
    "PostInvocation",
    "Stop",
];

/// The tool names agy 1.5.25 sends, which a tool-event matcher must match whole and with case.
pub(crate) const ANTIGRAVITY_TOOL_NAMES: [&str; 15] = [
    "read_file",
    "run_command",
    "manage_task",
    "update_steps",
    "send_message",
    "schedule",
    "invoke_subagent",
    "define_subagent",
    "manage_subagents",
    "write_file",
    "edit_file",
    "search_web",
    "run_workflow",
    "swarm",
    "ask_question",
];

/// Gemini CLI's hook events, which `agy plugin import gemini` copies unchanged and Antigravity
/// ignores.
const GEMINI_CLI_HOOK_EVENTS: [&str; 10] = [
    "BeforeTool",
    "AfterTool",
    "BeforeAgent",
    "AfterAgent",
    "BeforeModel",
    "AfterModel",
    "BeforeToolSelection",
    "SessionEnd",
    "PreCompress",
    "Notification",
];

/// Where a hook file comes from, which also orders copies of one hook name.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum AntigravityHookOrigin {
    Workspace,
    User,
    Plugin(String),
    /// A file `/hooks` lists that agy does not run: `~/.gemini/hooks.json`, the legacy CLI file,
    /// or a plugin's `hooks/hooks.json`.
    Listed,
}

impl AntigravityHookOrigin {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Workspace => "workspace".into(),
            Self::User => "user".into(),
            Self::Plugin(name) => format!("plugin {name}"),
            Self::Listed => "inactive".into(),
        }
    }
}

/// One `hooks.json` Antigravity reads, lists or ignores, with the handlers it registers.
#[derive(Clone, Debug)]
pub(crate) struct AntigravityHookSource {
    pub(crate) path: PathBuf,
    pub(crate) display: String,
    pub(crate) origin: AntigravityHookOrigin,
    /// Why agy runs nothing from this file: folder trust, a plugin that is off, a file agy
    /// does not run, or a file it cannot parse.
    pub(crate) inactive: Option<String>,
    pub(crate) handlers: Vec<AntigravityHookHandler>,
    pub(crate) content: Arc<str>,
    /// The folder its hooks run in; see `cwd`.
    run_folder: PathBuf,
}

/// One command a named hook registers for one event.
#[derive(Clone, Debug)]
pub(crate) struct AntigravityHookHandler {
    /// The hook's name, the top-level key that orders it.
    pub(crate) name: String,
    pub(crate) enabled: bool,
    /// Antigravity's event name, or the file's own key for an event Antigravity does not have.
    pub(crate) event: String,
    /// A tool event's matcher as written; `None` for flat events and groups without one.
    pub(crate) matcher: Option<String>,
    pub(crate) command: String,
    /// Why agy never runs this handler although its file loads.
    pub(crate) skipped: Option<String>,
}

impl AntigravityHookSource {
    /// The folder a hook runs in: the one holding its `hooks.json`. For a legacy
    /// `~/.gemini/antigravity-cli/hooks.json` that agy's next start moves, `~/.gemini/config`,
    /// where it will run from.
    pub(crate) fn cwd(&self) -> &Path {
        &self.run_folder
    }

    /// Why `handler` never runs, if it does not: the file's reason first, then its own.
    pub(crate) fn handler_reason<'a>(
        &'a self,
        handler: &'a AntigravityHookHandler,
    ) -> Option<&'a str> {
        self.inactive.as_deref().or(handler.skipped.as_deref())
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

/// A key of `object` as Go's decoder finds it: ignoring ASCII case.
fn antigravity_json_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    object
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
        .next_back()
        .filter(|value| !value.is_null())
}

fn antigravity_hook_event(key: &str) -> Option<&'static str> {
    ANTIGRAVITY_HOOK_EVENT_ORDER
        .into_iter()
        .find(|event| event.eq_ignore_ascii_case(key))
}

/// A handler's `command`, after the type and field checks agy's decoder makes; `Err` drops the
/// whole file.
fn antigravity_handler_command(handler: &Value, at: &str) -> Result<String, String> {
    let Some(handler) = handler.as_object() else {
        return Err(format!("{at} is not an object"));
    };
    match antigravity_json_field(handler, "type") {
        None => {}
        Some(Value::String(kind)) if kind.is_empty() || kind == "command" => {}
        Some(Value::String(kind)) => {
            return Err(format!(
                "{at}: unsupported hook type {kind:?}; agy runs only command hooks"
            ));
        }
        Some(_) => return Err(format!("{at}: `type` is not text")),
    }
    if let Some(timeout) = antigravity_json_field(handler, "timeout")
        && timeout
            .as_i64()
            .is_none_or(|seconds| i32::try_from(seconds).is_err())
    {
        return Err(format!("{at}: `timeout` is not a whole number of seconds"));
    }
    if antigravity_json_field(handler, "matcher").is_some_and(|matcher| !matcher.is_string()) {
        return Err(format!("{at}: `matcher` is not text"));
    }
    match antigravity_json_field(handler, "command") {
        None => Ok(String::new()),
        Some(Value::String(command)) => Ok(command.clone()),
        Some(_) => Err(format!("{at}: `command` is not text")),
    }
}

/// A list field: absent or `null` is empty; any other non-list drops the file.
fn antigravity_json_list<'a>(value: Option<&'a Value>, at: &str) -> Result<&'a [Value], String> {
    match value {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("{at} is not a list")),
    }
}

/// Whether a tool-event matcher selects `tool`: absent, empty and `*` select every tool, any
/// other matcher is a whole-name, case-sensitive regular expression. `None` when it is invalid.
fn antigravity_matcher_selects(matcher: Option<&str>, tool: &str) -> Option<bool> {
    match matcher {
        None | Some("" | "*") => Some(true),
        Some(matcher) => regex::Regex::new(&format!("^(?:{matcher})$"))
            .ok()
            .map(|regex| regex.is_match(tool)),
    }
}

/// The handlers a hook file registers, in name and event order; `Err` when agy drops the whole
/// file, as it does for invalid JSON, a wrong field type, a non-command hook type, a handler
/// without a command, or a matcher group under a flat event.
fn antigravity_hook_handlers(content: &str) -> Result<Vec<AntigravityHookHandler>, String> {
    let document = serde_json::from_str::<Value>(content).map_err(|error| error.to_string())?;
    let hooks = match &document {
        Value::Null => return Ok(Vec::new()),
        Value::Object(hooks) => hooks,
        _ => return Err("the file is not an object of named hooks".into()),
    };
    let mut handlers = Vec::new();
    for (name, spec) in hooks {
        let spec = match spec {
            Value::Null => continue,
            Value::Object(spec) => spec,
            _ => return Err(format!("hook {name:?} is not an object")),
        };
        let enabled = match antigravity_json_field(spec, "enabled") {
            None => true,
            Some(Value::Bool(enabled)) => *enabled,
            Some(_) => return Err(format!("hook {name:?}: `enabled` is not true or false")),
        };
        let handler = |event: &str, matcher: Option<String>, command: String, skipped| {
            AntigravityHookHandler {
                name: name.clone(),
                enabled,
                event: event.to_owned(),
                matcher,
                command,
                skipped,
            }
        };
        for (key, items) in spec {
            if key.eq_ignore_ascii_case("enabled") {
                continue;
            }
            let Some(event) = antigravity_hook_event(key) else {
                // Go's decoder ignores keys that are not events; report the commands they hold.
                let reason = if GEMINI_CLI_HOOK_EVENTS.contains(&key.as_str()) {
                    format!(
                        "Antigravity has no {key} event: this is Gemini CLI's hook format, which agy plugin import gemini copies unchanged"
                    )
                } else {
                    format!("Antigravity has no {key} event and ignores it")
                };
                for item in items.as_array().into_iter().flatten() {
                    let nested = item.get("hooks").and_then(Value::as_array);
                    for entry in nested.map_or_else(|| vec![item], |nested| nested.iter().collect())
                    {
                        if let Some(command) = entry.get("command").and_then(Value::as_str) {
                            handlers.push(handler(
                                key,
                                item.get("matcher")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                command.to_owned(),
                                Some(reason.clone()),
                            ));
                        }
                    }
                }
                continue;
            };
            let items = antigravity_json_list(Some(items), &format!("hook {name:?}: {event}"))?;
            for (index, item) in items.iter().enumerate() {
                let at = format!("invalid hook {name:?}: {event}[{index}]");
                let command = antigravity_handler_command(item, &at)?;
                let group = item.as_object().and_then(|item| {
                    antigravity_json_field(item, "hooks").map(|hooks| (item, hooks))
                });
                if ANTIGRAVITY_FLAT_HOOK_EVENTS.contains(&event) {
                    if command.is_empty() {
                        return Err(if group.is_some() {
                            format!(
                                "{at} is a matcher group, but {event} takes handlers directly: command hook must specify 'command'"
                            )
                        } else {
                            format!("{at}: command hook must specify 'command'")
                        });
                    }
                    let skipped = (!enabled)
                        .then(|| format!("hook {name} is turned off by \"enabled\": false"));
                    handlers.push(handler(event, None, command, skipped));
                    continue;
                }
                let Some((group, nested)) = group else {
                    if !command.is_empty() {
                        handlers.push(handler(
                            event,
                            None,
                            command,
                            Some(format!(
                                "a flat entry under {event} never runs: tool events need {{\"matcher\": ..., \"hooks\": [...]}} groups"
                            )),
                        ));
                    }
                    continue;
                };
                let matcher = antigravity_json_field(group, "matcher")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let nested = antigravity_json_list(Some(nested), &format!("{at}.hooks"))?;
                for (position, nested) in nested.iter().enumerate() {
                    let at = format!("{at}.hooks[{position}]");
                    let command = antigravity_handler_command(nested, &at)?;
                    if command.is_empty() {
                        return Err(format!("{at}: command hook must specify 'command'"));
                    }
                    let skipped = if !enabled {
                        Some(format!("hook {name} is turned off by \"enabled\": false"))
                    } else if antigravity_matcher_selects(matcher.as_deref(), "").is_none() {
                        Some(
                            "its matcher is not a valid regular expression, so it never matches"
                                .into(),
                        )
                    } else {
                        None
                    };
                    handlers.push(handler(event, matcher.clone(), command, skipped));
                }
            }
        }
    }
    Ok(handlers)
}

/// One `hooks.json` to report, before reading.
struct HookFile {
    path: PathBuf,
    origin: AntigravityHookOrigin,
    /// A reason decided before reading, such as a plugin that is off.
    inactive: Option<String>,
}

/// Every hook file to report for a launch, in this order: the user file, each walk level's dot
/// directories from the Git root down, then the personal folder's, each plugin's root `hooks.json`, then the files `/hooks`
/// lists but agy does not run. Returns them with the legacy-migration warning, if any.
fn antigravity_hook_files(scan: &AntigravityPluginScan, paths: &Paths) -> (Vec<HookFile>, bool) {
    let home = antigravity_home(paths);
    let config = home.join("config");
    let shared = config.join(ANTIGRAVITY_HOOK_FILE);
    let legacy = home.join("antigravity-cli").join(ANTIGRAVITY_HOOK_FILE);
    // Without the marker, agy's next start moves the legacy file over the shared one.
    let migrates = legacy.is_file() && !config.join(".migrated").exists();
    let mut files = vec![HookFile {
        path: shared,
        origin: AntigravityHookOrigin::User,
        inactive: (migrates).then(|| {
            "agy's next start replaces this file with ~/.gemini/antigravity-cli/hooks.json, because ~/.gemini/config/.migrated is missing".into()
        }),
    }];
    for level in scan.levels.iter().chain(&scan.personal) {
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            files.push(HookFile {
                path: level.join(dot).join(ANTIGRAVITY_HOOK_FILE),
                origin: AntigravityHookOrigin::Workspace,
                inactive: (!scan.trusted).then(antigravity_held_back_reason),
            });
        }
    }
    for (plugin, _) in &scan.plugins {
        files.push(HookFile {
            path: plugin.directory.join(ANTIGRAVITY_HOOK_FILE),
            origin: AntigravityHookOrigin::Plugin(plugin.name.clone()),
            inactive: plugin.excluded.clone(),
        });
    }
    for (plugin, _) in &scan.plugins {
        files.push(HookFile {
            path: plugin.directory.join("hooks").join(ANTIGRAVITY_HOOK_FILE),
            origin: AntigravityHookOrigin::Listed,
            inactive: Some(format!(
                "Antigravity reads plugin {}'s hooks from its root hooks.json, not hooks/hooks.json",
                plugin.name
            )),
        });
    }
    files.push(HookFile {
        path: home.join(ANTIGRAVITY_HOOK_FILE),
        origin: AntigravityHookOrigin::Listed,
        inactive: Some("agy lists this file in /hooks but never runs it; user hooks belong in ~/.gemini/config/hooks.json (whether the IDE or App runs it is undocumented)".into()),
    });
    files.push(HookFile {
        path: legacy,
        origin: if migrates {
            AntigravityHookOrigin::User
        } else {
            AntigravityHookOrigin::Listed
        },
        inactive: (!migrates).then(|| {
            "agy lists this legacy file in /hooks but no longer runs it; it moved user hooks to ~/.gemini/config/hooks.json".into()
        }),
    });
    (files, migrates)
}

/// How a command compares with its copies: a relative path resolves from the hook's folder,
/// where it runs; anything else stays as written.
fn antigravity_command_identity(command: &str, cwd: &Path) -> String {
    let command = command.trim();
    let program = command.split_whitespace().next().unwrap_or_default();
    if program.contains('/') && !program.starts_with(['/', '~', '$', '"', '\'']) {
        format!(
            "{}{}",
            cwd.join(program).display(),
            &command[program.len()..]
        )
    } else {
        command.to_owned()
    }
}

/// `(source, handler)` pairs agy runs, per event in firing order and, within one event, in its
/// run order: by hook name, then workspace, user and plugin copies, then path, keeping list
/// order within a file.
pub(crate) fn antigravity_hook_run_order(
    sources: &[AntigravityHookSource],
) -> Vec<(&'static str, Vec<(usize, usize)>)> {
    ANTIGRAVITY_HOOK_EVENT_ORDER
        .into_iter()
        .filter_map(|event| {
            let mut running = sources
                .iter()
                .enumerate()
                .flat_map(|(source_index, source)| {
                    source
                        .handlers
                        .iter()
                        .enumerate()
                        .filter(move |(_, handler)| {
                            handler.event == event && source.handler_reason(handler).is_none()
                        })
                        .map(move |(handler_index, _)| (source_index, handler_index))
                })
                .collect::<Vec<_>>();
            running.sort_by_cached_key(|&(source, handler)| {
                (
                    sources[source].handlers[handler].name.clone(),
                    sources[source].origin.clone(),
                    antigravity_path_bytes(&sources[source].path).to_vec(),
                )
            });
            (!running.is_empty()).then_some((event, running))
        })
        .collect()
}

fn antigravity_join_names(names: &[String]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// One warning per command agy runs more than once on one event, with the count. Copies under
/// different tool matchers count for the built-in tool most of them select.
fn antigravity_duplicate_hook_warnings(sources: &[AntigravityHookSource]) -> Vec<String> {
    let mut warnings = Vec::new();
    for (event, running) in antigravity_hook_run_order(sources) {
        let mut copies: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
        for (source, handler) in running {
            let identity = antigravity_command_identity(
                &sources[source].handlers[handler].command,
                sources[source].cwd(),
            );
            match copies
                .iter_mut()
                .find(|(candidate, _)| *candidate == identity)
            {
                Some((_, found)) => found.push((source, handler)),
                None => copies.push((identity, vec![(source, handler)])),
            }
        }
        for (_, found) in copies.iter().filter(|(_, found)| found.len() > 1) {
            let handler = |&(source, handler): &(usize, usize)| &sources[source].handlers[handler];
            let same_matcher = found
                .iter()
                .all(|copy| handler(copy).matcher == handler(&found[0]).matcher);
            let count = if same_matcher {
                found.len()
            } else {
                ANTIGRAVITY_TOOL_NAMES
                    .iter()
                    .map(|tool| {
                        found
                            .iter()
                            .filter(|copy| {
                                antigravity_matcher_selects(handler(copy).matcher.as_deref(), tool)
                                    == Some(true)
                            })
                            .count()
                    })
                    .max()
                    .unwrap_or_default()
            };
            if count < 2 {
                continue;
            }
            let mut files: Vec<(usize, usize)> = Vec::new();
            for &(source, _) in found {
                match files.iter_mut().find(|(candidate, _)| *candidate == source) {
                    Some((_, times)) => *times += 1,
                    None => files.push((source, 1)),
                }
            }
            let files = files
                .iter()
                .map(|&(source, times)| {
                    let display = &sources[source].display;
                    if times > 1 {
                        format!("{display} ({times}×)")
                    } else {
                        display.clone()
                    }
                })
                .collect::<Vec<_>>();
            warnings.push(format!(
                "Antigravity runs the {event} hook command `{}` {}{count} times each time {event} fires, once per copy: from {}",
                handler(&found[0]).command.trim(),
                if same_matcher { "" } else { "up to " },
                antigravity_join_names(&files)
            ));
        }
    }
    warnings
}

/// Warnings for tool matchers that select no built-in tool: a name agy does not have, such as
/// Claude's `Read` or the legacy `view_file`, a case mismatch, or a partial name.
fn antigravity_matcher_warnings(sources: &[AntigravityHookSource]) -> Vec<String> {
    let mut warnings = Vec::new();
    for source in sources {
        for handler in &source.handlers {
            let Some(matcher) = &handler.matcher else {
                continue;
            };
            // `""` and `*` select every tool.
            if source.inactive.is_some()
                || !handler.enabled
                || !ANTIGRAVITY_TOOL_HOOK_EVENTS.contains(&handler.event.as_str())
                || matches!(matcher.as_str(), "" | "*")
            {
                continue;
            }
            let warning = if antigravity_matcher_selects(Some(matcher), "").is_none() {
                format!(
                    "Antigravity never runs hook {} ({} `{}`) in {}: its matcher `{matcher}` is not a valid regular expression",
                    handler.name, handler.event, handler.command, source.display
                )
            } else if matcher
                .chars()
                .all(|character| character.is_alphanumeric() || "_|".contains(character))
            {
                let unknown = matcher
                    .split('|')
                    .filter(|name| !ANTIGRAVITY_TOOL_NAMES.contains(name))
                    .collect::<Vec<_>>();
                if unknown.is_empty() {
                    continue;
                }
                format!(
                    "the {} matcher `{matcher}` of hook {} in {} names {} agy does not have ({}): a matcher must match the whole, case-sensitive tool name, such as read_file, edit_file, write_file or run_command, so {} never match{} unless {} an MCP tool",
                    handler.event,
                    handler.name,
                    source.display,
                    if unknown.len() == 1 {
                        "a tool"
                    } else {
                        "tools"
                    },
                    unknown.join(", "),
                    if unknown.len() == 1 { "it" } else { "they" },
                    if unknown.len() == 1 { "es" } else { "" },
                    if unknown.len() == 1 {
                        "it is"
                    } else {
                        "they are"
                    },
                )
            } else if ANTIGRAVITY_TOOL_NAMES
                .iter()
                .all(|tool| antigravity_matcher_selects(Some(matcher), tool) == Some(false))
            {
                format!(
                    "the {} matcher `{matcher}` of hook {} in {} selects no agy tool: matchers must match the whole, case-sensitive tool name, such as read_file or run_command",
                    handler.event, handler.name, source.display
                )
            } else {
                continue;
            };
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    }
    warnings
}

/// Antigravity's hook sources for a launch in `directory`, from the plugins `scan` found, with
/// warnings for commands that run more than once, files agy drops, wrong list shapes, matchers
/// that never match, imported Gemini CLI hooks, a pending legacy migration and folder trust.
/// Returns every hook path it considered, present or not, for the TUI watch. Reads and parses
/// every hook file, so the TUI calls it only on its reload worker.
pub(super) fn resolve_antigravity_hooks(
    directory: &Path,
    paths: &Paths,
    scan: &AntigravityPluginScan,
) -> (Vec<AntigravityHookSource>, Vec<String>, Vec<PathBuf>) {
    let (files, migrates) = antigravity_hook_files(scan, paths);
    let config = antigravity_home(paths).join("config");
    let legacy = antigravity_home(paths)
        .join("antigravity-cli")
        .join(ANTIGRAVITY_HOOK_FILE);
    let mut considered = vec![config.join(".migrated")];
    let mut sources = Vec::new();
    let mut warnings = Vec::new();
    let mut held_back = 0;
    for file in files {
        considered.push(file.path.clone());
        let Ok(content) = fs::read_to_string(&file.path) else {
            continue;
        };
        let display = display_path(&file.path, paths, directory);
        let mut inactive = file.inactive;
        let handlers = match antigravity_hook_handlers(&content) {
            Ok(handlers) if handlers.is_empty() => continue,
            Ok(handlers) => handlers,
            Err(error) => {
                if inactive.is_none() {
                    warnings.push(format!(
                        "Antigravity silently drops every hook in {display}: {error}"
                    ));
                }
                inactive.get_or_insert(format!("Antigravity cannot parse this file: {error}"));
                Vec::new()
            }
        };
        if inactive.as_deref() == Some(antigravity_held_back_reason().as_str()) {
            held_back += 1;
        }
        // A pending migration moves the legacy file into ~/.gemini/config before it runs.
        let run_folder = if migrates && file.path == legacy {
            config.clone()
        } else {
            file.path.parent().unwrap_or(Path::new("/")).to_owned()
        };
        sources.push(AntigravityHookSource {
            run_folder,
            path: file.path,
            display,
            origin: file.origin,
            inactive,
            handlers,
            content: content.into(),
        });
    }

    warnings.extend(antigravity_duplicate_hook_warnings(&sources));
    for source in sources.iter().filter(|source| source.inactive.is_none()) {
        // Flat entries under a tool event, counted per hook and event.
        let mut flat = BTreeMap::new();
        let mut gemini = Vec::new();
        for handler in source.handlers.iter().filter(|handler| handler.enabled) {
            if ANTIGRAVITY_TOOL_HOOK_EVENTS.contains(&handler.event.as_str())
                && handler.matcher.is_none()
                && handler.skipped.is_some()
            {
                *flat
                    .entry((handler.name.as_str(), handler.event.as_str()))
                    .or_insert(0usize) += 1;
            }
            if GEMINI_CLI_HOOK_EVENTS.contains(&handler.event.as_str())
                && !gemini.contains(&handler.event)
            {
                gemini.push(handler.event.clone());
            }
        }
        for ((name, event), count) in flat {
            warnings.push(format!(
                "Antigravity never runs {count} flat {event} entr{} of hook {name} in {}: tool events need {{\"matcher\": ..., \"hooks\": [...]}} groups",
                if count == 1 { "y" } else { "ies" },
                source.display
            ));
        }
        if !gemini.is_empty() {
            warnings.push(format!(
                "Antigravity never runs the Gemini CLI hooks in {}: they use Gemini CLI events ({}), which agy plugin import gemini copies unchanged and Antigravity does not have",
                source.display,
                gemini.join(", ")
            ));
        }
    }
    warnings.extend(antigravity_matcher_warnings(&sources));
    if migrates {
        warnings.push(
            "agy's next start moves ~/.gemini/antigravity-cli/hooks.json over ~/.gemini/config/hooks.json, because ~/.gemini/config/.migrated is missing: the hooks now in ~/.gemini/config/hooks.json are lost".into(),
        );
    }
    if held_back > 0 {
        warnings.push(format!(
            "Antigravity holds back {held_back} workspace hook file{} in an interactive session until {} is in trustedWorkspaces in ~/.gemini/antigravity-cli/settings.json; agy -p runs them anyway",
            if held_back == 1 { "" } else { "s" },
            directory.display()
        ));
    }
    (sources, warnings, considered)
}

/// The hook names a plugin's root `hooks.json` declares, in file order; empty when it has none
/// or agy cannot parse it.
pub(super) fn antigravity_hook_names(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|document| {
            document
                .as_object()
                .map(|hooks| hooks.keys().cloned().collect())
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::antigravity::antigravity_plugin_scan;
    use serde_json::json;
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn hooks(path: &Path, name: &str, commands: &[&str]) {
        let handlers = commands
            .iter()
            .map(|command| json!({ "command": command }))
            .collect::<Vec<_>>();
        write(
            path,
            &json!({ name: { "PreInvocation": handlers } }).to_string(),
        );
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

    fn trust(home: &Path, folder: &Path) {
        write(
            &home.join(".gemini/antigravity-cli/settings.json"),
            &json!({ "trustedWorkspaces": [folder] }).to_string(),
        );
    }

    fn resolve(directory: &Path, paths: &Paths) -> (Vec<AntigravityHookSource>, Vec<String>) {
        let scan = antigravity_plugin_scan(directory, paths);
        let (sources, warnings, _) = resolve_antigravity_hooks(directory, paths, &scan);
        (sources, warnings)
    }

    fn source<'a>(sources: &'a [AntigravityHookSource], path: &Path) -> &'a AntigravityHookSource {
        sources
            .iter()
            .find(|source| source.path == path)
            .unwrap_or_else(|| panic!("no hook source {}", path.display()))
    }

    /// The fixture's active and listed hooks were checked against `agy -p /hooks --output-format
    /// json` (agy 1.5.25, same tree, launch `ws/sub`): it lists exactly the hooks whose file runs
    /// here, plus the two home files reported as inactive.
    #[test]
    fn antigravity_hooks_match_agy_sources_trust_and_run_order() {
        let temp = TempDir::new().unwrap();
        let fixture = fs::canonicalize(temp.path()).unwrap();
        let home = fixture.join("home");
        let paths = Paths::for_home(&home);
        let config = home.join(".gemini/config");
        write(&config.join(".migrated"), "");
        let ws = fixture.join("ws");
        let sub = ws.join("sub");
        git_init(&ws);
        fs::create_dir_all(&sub).unwrap();
        hooks(&config.join("hooks.json"), "user", &["echo shared"]);
        hooks(&ws.join(".agents/hooks.json"), "ws-root", &["echo shared"]);
        hooks(&sub.join("_agent/hooks.json"), "ws-sub", &["echo sub"]);
        hooks(&ws.join(".gemini/hooks.json"), "ws-gemini", &["echo never"]);
        hooks(
            &home.join(".agents/hooks.json"),
            "home-agents",
            &["echo never"],
        );
        hooks(
            &home.join(".gemini/hooks.json"),
            "home-gemini",
            &["echo listed"],
        );
        let legacy = home.join(".gemini/antigravity-cli/hooks.json");
        hooks(&legacy, "home-cli", &["echo listed"]);
        write(
            &ws.join(".gemini/config.json"),
            r#"{"personal_customization_dir": "personal"}"#,
        );
        hooks(
            &ws.join("personal/.agents/hooks.json"),
            "personal",
            &["echo personal"],
        );
        let plugin = |directory: &Path, manifest: Value| {
            write(&directory.join("plugin.json"), &manifest.to_string());
            let name = directory.file_name().unwrap().to_str().unwrap();
            hooks(
                &directory.join("hooks.json"),
                &format!("p-{name}"),
                &["echo plugin"],
            );
            hooks(
                &directory.join("hooks/hooks.json"),
                &format!("pn-{name}"),
                &["echo nested"],
            );
        };
        plugin(&config.join("plugins/on"), json!({ "name": "on" }));
        plugin(
            &config.join("plugins/declared-off"),
            json!({ "name": "declared-off", "disabled": true }),
        );
        plugin(&config.join("plugins/twin"), json!({ "name": "twin" }));
        plugin(&ws.join(".agents/plugins/twin"), json!({ "name": "twin" }));
        plugin(&fixture.join("registered"), json!({ "name": "registered" }));
        write(
            &config.join("plugins.json"),
            &json!({ "entries": [{ "path": fixture.join("registered") }] }).to_string(),
        );

        // Untrusted, an interactive session holds back every workspace source.
        let (sources, warnings) = resolve(&sub, &paths);
        let held_back = sources
            .iter()
            .filter(|source| source.inactive.as_deref() == Some(&antigravity_held_back_reason()))
            .map(|source| source.path.strip_prefix(&fixture).unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            held_back,
            [
                "ws/.agents/hooks.json",
                "ws/sub/_agent/hooks.json",
                "ws/personal/.agents/hooks.json",
                "ws/.agents/plugins/twin/hooks.json",
            ]
            .map(PathBuf::from)
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("holds back 4 workspace hook files")),
            "{warnings:#?}"
        );

        trust(&home, &sub);
        let (sources, warnings) = resolve(&sub, &paths);
        let names = |running: bool| {
            let mut names = sources
                .iter()
                .filter(|source| {
                    source.inactive.is_none() == running
                        && (running || source.origin == AntigravityHookOrigin::Listed)
                })
                .flat_map(|source| &source.handlers)
                .map(|handler| handler.name.as_str())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        assert_eq!(
            names(true),
            [
                "p-on",
                "p-registered",
                "p-twin",
                "personal",
                "user",
                "ws-root",
                "ws-sub"
            ]
        );
        assert_eq!(
            names(false),
            [
                "home-cli",
                "home-gemini",
                "pn-declared-off",
                "pn-on",
                "pn-registered",
                "pn-twin",
                "pn-twin"
            ]
        );
        // Files agy never reads are not reported at all.
        assert!(!sources.iter().any(|source| {
            source.path.ends_with(".gemini/hooks.json") && source.path.starts_with(&ws)
                || source.path.starts_with(home.join(".agents"))
        }));
        // Off and shadowed plugins say why their hooks do not run.
        let reason = |path: &Path| source(&sources, path).inactive.clone().unwrap();
        assert!(
            reason(&config.join("plugins/declared-off/hooks.json")).contains("\"disabled\": true")
        );
        assert!(reason(&config.join("plugins/twin/hooks.json")).contains("shadowed"));
        assert!(reason(&legacy).contains("no longer runs"));
        assert_eq!(
            source(&sources, &sub.join("_agent/hooks.json")).cwd(),
            sub.join("_agent")
        );

        // agy runs every copy, merged by hook name across files.
        let order = antigravity_hook_run_order(&sources);
        let [(event, handlers)] = &order[..] else {
            panic!("{order:?}");
        };
        assert_eq!(*event, "PreInvocation");
        let names = handlers
            .iter()
            .map(|&(source, handler)| sources[source].handlers[handler].name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "p-on",
                "p-registered",
                "p-twin",
                "personal",
                "user",
                "ws-root",
                "ws-sub"
            ]
        );
        let duplicates = warnings
            .iter()
            .filter(|warning| warning.contains("times each time"))
            .collect::<Vec<_>>();
        assert_eq!(duplicates.len(), 2, "{warnings:#?}");
        assert!(
            duplicates[0].contains("`echo plugin` 3 times"),
            "{duplicates:?}"
        );
        assert!(
            duplicates[1].contains("`echo shared` 2 times"),
            "{duplicates:?}"
        );
    }

    /// Each rule was observed with agy 1.5.25 in fixture runs: what drops a whole file, what
    /// parses but never runs, and keys matched ignoring case.
    #[test]
    fn antigravity_hook_files_warn_for_dropped_files_shapes_matchers_and_gemini_hooks() {
        let temp = TempDir::new().unwrap();
        let fixture = fs::canonicalize(temp.path()).unwrap();
        let home = fixture.join("home");
        let paths = Paths::for_home(&home);
        let config = home.join(".gemini/config");
        let ws = fixture.join("ws");
        git_init(&ws);
        trust(&home, &ws);
        let dropped = [
            (
                "http",
                json!({ "h": { "PreInvocation": [{ "type": "http", "command": "x" }] } }),
            ),
            (
                "empty",
                json!({ "h": { "PreInvocation": [{ "command": "" }] } }),
            ),
            (
                "grouped",
                json!({ "h": { "SessionStart": [{ "matcher": "", "hooks": [{ "command": "x" }] }] } }),
            ),
            (
                "enabled",
                json!({ "h": { "enabled": "false", "PreInvocation": [{ "command": "x" }] } }),
            ),
            (
                "timeout",
                json!({ "h": { "PreInvocation": [{ "command": "x", "timeout": "10" }] } }),
            ),
            (
                "not-list",
                json!({ "h": { "PreInvocation": { "command": "x" } } }),
            ),
            (
                "nested-empty",
                json!({ "h": { "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command" }] }] } }),
            ),
        ];
        for (name, document) in &dropped {
            let directory = config.join("plugins").join(name);
            write(
                &directory.join("plugin.json"),
                &json!({ "name": name }).to_string(),
            );
            write(&directory.join("hooks.json"), &document.to_string());
        }
        write(&ws.join(".agent/hooks.json"), "{ not json");
        write(
            &ws.join(".agents/hooks.json"),
            &json!({
                "shapes": {
                    "PRETOOLUSE": [
                        { "command": "flat-on-tool" },
                        { "MATCHER": "read_file", "HOOKS": [{ "COMMAND": "upper-keys" }] },
                        { "hooks": [{ "command": "no-matcher" }] },
                    ],
                    "preinvocation": [{ "command": "lower-event" }],
                    // A null event list is an empty one, not a reason to drop the file.
                    "SessionStart": null,
                },
                "matchers": {
                    "PostToolUse": [
                        { "matcher": "Read|view_file", "hooks": [{ "command": "legacy" }] },
                        { "matcher": "read_", "hooks": [{ "command": "partial" }] },
                        { "matcher": "(", "hooks": [{ "command": "bad-regex" }] },
                        { "matcher": "read.*|run_command", "hooks": [{ "command": "regex" }] },
                        { "matcher": "", "hooks": [{ "command": "empty-matcher" }] },
                    ],
                },
                "off": { "enabled": false, "Stop": [{ "command": "turned-off" }] },
            })
            .to_string(),
        );
        // agy plugin import gemini copies Gemini CLI's hooks file unchanged.
        let gemini = config.join("plugins/gext");
        write(&gemini.join("plugin.json"), r#"{"name": "gext"}"#);
        write(
            &gemini.join("hooks.json"),
            r#"{"hooks":{"BeforeTool":[{"matcher":"run_shell_command","hooks":[{"type":"command","command":"gemini-guard"}]}]}}"#,
        );

        let (sources, warnings) = resolve(&ws, &paths);
        for (name, _) in &dropped {
            let path = config.join("plugins").join(name).join("hooks.json");
            assert!(
                source(&sources, &path)
                    .inactive
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("Antigravity cannot parse")),
                "{name}"
            );
        }
        let dropped_warnings = warnings
            .iter()
            .filter(|warning| warning.starts_with("Antigravity silently drops every hook in"))
            .count();
        assert_eq!(dropped_warnings, dropped.len() + 1, "{warnings:#?}");

        let shapes = source(&sources, &ws.join(".agents/hooks.json"));
        let runs = |command: &str| {
            let handler = shapes
                .handlers
                .iter()
                .find(|handler| handler.command == command)
                .unwrap_or_else(|| panic!("no handler {command}"));
            shapes.handler_reason(handler).is_none()
        };
        for command in [
            "upper-keys",
            "no-matcher",
            "lower-event",
            "legacy",
            "partial",
            "regex",
            "empty-matcher",
        ] {
            assert!(runs(command), "{command}");
        }
        for command in ["flat-on-tool", "bad-regex", "turned-off"] {
            assert!(!runs(command), "{command}");
        }
        let warned = |needle: &str| {
            warnings
                .iter()
                .filter(|warning| warning.contains(needle))
                .count()
        };
        assert_eq!(
            warned("flat PreToolUse entry of hook shapes"),
            1,
            "{warnings:#?}"
        );
        assert_eq!(warned("`Read|view_file`"), 1, "{warnings:#?}");
        assert_eq!(warned("`read_` of hook matchers"), 1, "{warnings:#?}");
        assert_eq!(warned("its matcher `(`"), 1, "{warnings:#?}");
        assert_eq!(warned("`read.*|run_command`"), 0, "{warnings:#?}");
        assert_eq!(warned("matcher ``"), 0, "{warnings:#?}");
        assert_eq!(warned("Gemini CLI events (BeforeTool)"), 1, "{warnings:#?}");
        assert!(
            source(&sources, &gemini.join("hooks.json")).handlers[0]
                .skipped
                .as_deref()
                .is_some_and(|reason| reason.contains("no BeforeTool event"))
        );

        // Without .migrated, agy's next start moves the legacy file over the shared one.
        hooks(&config.join("hooks.json"), "shared", &["echo shared"]);
        let legacy = home.join(".gemini/antigravity-cli/hooks.json");
        hooks(&legacy, "legacy", &["echo legacy"]);
        let (sources, warnings) = resolve(&ws, &paths);
        assert!(source(&sources, &legacy).inactive.is_none());
        // It runs where agy moves it.
        assert_eq!(source(&sources, &legacy).cwd(), config);
        assert!(
            source(&sources, &config.join("hooks.json"))
                .inactive
                .as_deref()
                .is_some_and(|reason| reason.contains(".migrated is missing"))
        );
        assert_eq!(
            warned_in(&warnings, "moves ~/.gemini/antigravity-cli/hooks.json"),
            1
        );
        write(&config.join(".migrated"), "");
        let (sources, warnings) = resolve(&ws, &paths);
        assert!(source(&sources, &legacy).inactive.is_some());
        assert_eq!(source(&sources, &legacy).cwd(), legacy.parent().unwrap());
        assert!(
            source(&sources, &config.join("hooks.json"))
                .inactive
                .is_none()
        );
        assert_eq!(
            warned_in(&warnings, "moves ~/.gemini/antigravity-cli/hooks.json"),
            0
        );
    }

    fn warned_in(warnings: &[String], needle: &str) -> usize {
        warnings
            .iter()
            .filter(|warning| warning.contains(needle))
            .count()
    }
}
