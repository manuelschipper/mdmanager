//! Antigravity's hook sources, modeled on agy 1.5.25 in offline fixture runs (research task
//! mdmanager-222 §1) and its `/hooks` listing. They feed Antigravity's column of the hook report
//! (`hook_report.rs`): which hooks a session runs, in which order, and where a hook silently never
//! runs; mdmanager never edits, deploys or turns off hooks. The Antigravity IDE and 2.0 App are documented, not observed, to share these files.
//!
//! agy reads `~/.gemini/config/hooks.json`, a `hooks.json` in each dot directory along its walk,
//! and the root `hooks.json` of each enabled plugin. It merges every named hook from every file,
//! runs them in hook-name order, and never merges copies of one command. JSON keys match
//! ignoring case, as Go's decoder does.
//!
//! Unsupported: organization-required hooks, Agent Plugins 1.1.0 portable `hooks.json`, MCP
//! tool names in matchers, and the order between copies of one hook name beyond workspace, then
//! user, then plugin (one observation).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::antigravity::{
    ANTIGRAVITY_DOT_DIRECTORIES, AntigravityPluginScan, antigravity_held_back_reason,
    antigravity_home, antigravity_path_bytes,
};
use super::hook_report::{
    DeadMatcherName, DeadMatcherVerdict, HookCopy, HookFile, HookGate, HookStatus, RuntimeHooks,
    add_hook_gate, join_names, judge_dead_matcher_names,
};
use super::{ContextRuntime, display_path};
use crate::config::Paths;

/// The hook file Antigravity reads in `~/.gemini/config`, in each dot directory of its walk and
/// at each plugin's root.
pub(crate) const ANTIGRAVITY_HOOK_FILE: &str = "hooks.json";

/// Events whose list holds handlers directly, in the order a session fires them.
const ANTIGRAVITY_FLAT_HOOK_EVENTS: [&str; 4] =
    ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];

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

/// Claude Code's tool names and Antigravity's legacy ones (which `agy plugin import claude`
/// still writes), with the agy 1.5.25 tool that does the same job.
const ANTIGRAVITY_TOOL_RENAMES: [(&str, &str); 10] = [
    ("view_file", "read_file"),
    ("write_to_file", "write_file"),
    ("replace_file_content", "edit_file"),
    ("multi_replace_file_content", "edit_file"),
    ("Read", "read_file"),
    ("Write", "write_file"),
    ("Edit", "edit_file"),
    ("MultiEdit", "edit_file"),
    ("Bash", "run_command"),
    ("WebSearch", "search_web"),
];

const ANTIGRAVITY_MATCHER_FIX: &str =
    "Use agy's tool names in the matcher, such as read_file, edit_file, write_file or run_command";

const ANTIGRAVITY_TOOL_GROUP_FIX: &str =
    "Wrap it in a matcher group: {\"matcher\": ..., \"hooks\": [...]}";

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
enum AntigravityHookOrigin {
    Workspace,
    User,
    Plugin(String),
    /// A file `/hooks` lists that agy does not run: `~/.gemini/hooks.json`, the legacy CLI file,
    /// or a plugin's `hooks/hooks.json`.
    Listed,
}

impl AntigravityHookOrigin {
    fn label(&self) -> String {
        match self {
            Self::Workspace => "workspace".into(),
            Self::User => "user".into(),
            Self::Plugin(name) => format!("plugin {name}"),
            Self::Listed => "listed only".into(),
        }
    }
}

/// One `hooks.json` Antigravity reads, lists or ignores, with the handlers it registers.
struct AntigravityHookSource {
    path: PathBuf,
    display: String,
    origin: AntigravityHookOrigin,
    /// Why agy runs nothing from this file: folder trust, a plugin that is off, a file agy
    /// does not run, or a file it cannot parse.
    inactive: Option<HookGate>,
    handlers: Vec<AntigravityHookHandler>,
    content: Arc<str>,
    /// The folder its hooks run in: the one holding its `hooks.json`. For a legacy
    /// `~/.gemini/antigravity-cli/hooks.json` that agy's next start moves, `~/.gemini/config`,
    /// where it will run from.
    run_folder: PathBuf,
}

/// One command a named hook registers for one event.
struct AntigravityHookHandler {
    /// The hook's name, the top-level key that orders it.
    name: String,
    /// Antigravity's event name, or the file's own key for an event Antigravity does not have.
    event: String,
    /// A tool event's matcher as written; `None` for flat events and groups without one.
    matcher: Option<String>,
    command: String,
    /// Why agy never runs this handler although its file loads, or how it runs.
    skipped: Option<HookGate>,
    /// The repeat on a handler whose `skipped` already says it runs partly: agy runs it more
    /// than once on the calls it does match.
    repeat: Option<HookGate>,
    /// Matcher names agy does not have that cost no call, for the copy's note.
    matcher_note: Option<String>,
}

impl AntigravityHookSource {
    /// Why `handler` does not plainly run: the file's gate first, then its own.
    fn handler_gate<'a>(&'a self, handler: &'a AntigravityHookHandler) -> Option<&'a HookGate> {
        self.inactive.as_ref().or(handler.skipped.as_ref())
    }

    fn runs(&self, handler: &AntigravityHookHandler) -> bool {
        self.handler_gate(handler)
            .is_none_or(|gate| gate.status.runs())
    }

    /// Whether agy would run `handler` once the folder is trusted: it runs now, or folder trust
    /// is all that holds its file back.
    fn runs_once_trusted(&self, handler: &AntigravityHookHandler) -> bool {
        self.runs(handler)
            || self
                .inactive
                .as_ref()
                .is_some_and(|gate| gate.status == HookStatus::HeldBack)
                && handler
                    .skipped
                    .as_ref()
                    .is_none_or(|gate| gate.status.runs())
    }

    fn held_back(&self) -> bool {
        self.inactive
            .as_ref()
            .is_some_and(|gate| gate.status == HookStatus::HeldBack)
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
                event: event.to_owned(),
                matcher,
                command,
                skipped,
                repeat: None,
                matcher_note: None,
            }
        };
        let turned_off = || {
            HookGate::new(
                HookStatus::Off,
                format!("hook {name} is turned off by \"enabled\": false"),
                format!("Set \"enabled\": true on hook {name}"),
            )
        };
        for (key, items) in spec {
            if key.eq_ignore_ascii_case("enabled") {
                continue;
            }
            let Some(event) = antigravity_hook_event(key) else {
                // Go's decoder ignores keys that are not events; report the commands they hold.
                let gate = if GEMINI_CLI_HOOK_EVENTS.contains(&key.as_str()) {
                    HookGate::new(
                        HookStatus::NeverFires,
                        format!(
                            "Antigravity has no {key} event: this is Gemini CLI's hook format, which agy plugin import gemini copies unchanged"
                        ),
                        "Rewrite the hook for Antigravity's events: SessionStart, PreInvocation, PreToolUse, PostToolUse, PostInvocation or Stop",
                    )
                } else {
                    HookGate::new(
                        HookStatus::NeverFires,
                        format!("Antigravity has no {key} event and ignores it"),
                        "Register it on SessionStart, PreInvocation, PreToolUse, PostToolUse, PostInvocation or Stop",
                    )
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
                                Some(gate.clone()),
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
                    let skipped = (!enabled).then(turned_off);
                    handlers.push(handler(event, None, command, skipped));
                    continue;
                }
                let Some((group, nested)) = group else {
                    if !command.is_empty() {
                        handlers.push(handler(
                            event,
                            None,
                            command,
                            Some(HookGate::new(
                                HookStatus::NeverFires,
                                format!(
                                    "a flat entry under {event} never runs: tool events need {{\"matcher\": ..., \"hooks\": [...]}} groups"
                                ),
                                ANTIGRAVITY_TOOL_GROUP_FIX,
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
                    let verdict = matcher
                        .as_deref()
                        .map(antigravity_matcher_verdict)
                        .unwrap_or_default();
                    let skipped = if enabled {
                        verdict.gate
                    } else {
                        Some(turned_off())
                    };
                    handlers.push(AntigravityHookHandler {
                        matcher_note: verdict.note,
                        ..handler(event, matcher.clone(), command, skipped)
                    });
                }
            }
        }
    }
    Ok(handlers)
}

/// What a tool-event matcher does with agy's tools, when it is not "selects every tool it
/// names": an invalid regular expression or a pattern that selects no agy tool never fires, and
/// names agy does not have are judged by the shared dead-name rule
/// (`judge_dead_matcher_names`): `partly` only when an old name's agy tool is not selected.
fn antigravity_matcher_verdict(matcher: &str) -> DeadMatcherVerdict {
    let never = |reason: String, fix: &str| DeadMatcherVerdict {
        gate: Some(HookGate::new(HookStatus::NeverFires, reason, fix)),
        note: None,
    };
    // `""` and `*` select every tool.
    if matches!(matcher, "" | "*") {
        return DeadMatcherVerdict::default();
    }
    if antigravity_matcher_selects(Some(matcher), "").is_none() {
        return never(
            format!(
                "its matcher `{matcher}` is not a valid regular expression, so it never matches"
            ),
            "Fix the matcher's regular expression",
        );
    }
    let names_only = matcher
        .chars()
        .all(|character| character.is_alphanumeric() || "_|".contains(character));
    if !names_only {
        let selects_none = ANTIGRAVITY_TOOL_NAMES
            .iter()
            .all(|tool| antigravity_matcher_selects(Some(matcher), tool) == Some(false));
        if selects_none {
            return never(
                format!(
                    "its matcher `{matcher}` selects no agy tool: matchers must match the whole, case-sensitive tool name, unless they name an MCP tool"
                ),
                ANTIGRAVITY_MATCHER_FIX,
            );
        }
        return DeadMatcherVerdict::default();
    }
    let names = matcher.split('|').collect::<Vec<_>>();
    let dead = names
        .iter()
        .filter(|name| !ANTIGRAVITY_TOOL_NAMES.contains(name))
        .map(|name| DeadMatcherName {
            name: (*name).to_owned(),
            meant: ANTIGRAVITY_TOOL_RENAMES
                .iter()
                .find(|(old, _)| old == name)
                .map(|(_, new)| (*new).to_owned()),
        })
        .collect::<Vec<_>>();
    judge_dead_matcher_names(
        "Antigravity tool",
        &dead,
        dead.len() < names.len(),
        |tool| names.contains(&tool),
        antigravity_dead_name_words,
    )
}

/// The reason and fix for matcher names agy does not have: the fix maps each old name to agy's
/// tool, such as `view_file → read_file`, and says which names have no agy tool at all.
fn antigravity_dead_name_words(dead: &[&DeadMatcherName], _: HookStatus) -> (String, String) {
    let names = dead
        .iter()
        .map(|name| name.name.as_str())
        .collect::<Vec<_>>();
    let reason = format!(
        "its matcher names {}, which agy doesn't have; a matcher must match the whole, case-sensitive name of an agy or MCP tool",
        join_names(&names)
    );
    let renames = dead
        .iter()
        .filter_map(|name| Some(format!("{} → {}", name.name, name.meant.as_deref()?)))
        .collect::<Vec<_>>();
    let unmapped = dead
        .iter()
        .filter(|name| name.meant.is_none())
        .map(|name| name.name.as_str())
        .collect::<Vec<_>>();
    let fix = if renames.is_empty() {
        ANTIGRAVITY_MATCHER_FIX.to_owned()
    } else {
        let mut fix = format!(
            "Rename them in the matcher to agy's tools: {}",
            renames.join(", ")
        );
        if !unmapped.is_empty() {
            fix.push_str(&format!(
                "; agy has no tool for {}",
                join_names(&unmapped).replace(" and ", " or ")
            ));
        }
        fix
    };
    (reason, fix)
}

/// One `hooks.json` to report, before reading.
struct AntigravityHookFile {
    path: PathBuf,
    origin: AntigravityHookOrigin,
    /// A gate decided before reading, such as a plugin that is off.
    inactive: Option<HookGate>,
}

/// The gate folder trust puts on workspace hooks in an interactive session.
fn antigravity_trust_gate(directory: &Path) -> HookGate {
    let directory = directory.display();
    HookGate::new(
        HookStatus::HeldBack,
        format!("Antigravity hasn't trusted {directory}: trustedWorkspaces in ~/.gemini/antigravity-cli/settings.json doesn't list it"),
        format!("Trust the folder when agy asks, or add {directory} to trustedWorkspaces in ~/.gemini/antigravity-cli/settings.json"),
    )
    .interactive()
}

/// Every hook file to report for a launch, in this order: the user file, each walk level's dot
/// directories from the Git root down, then the personal folder's, each plugin's root
/// `hooks.json`, then the files `/hooks` lists but agy does not run. Returns them with whether
/// agy's next start moves the legacy file.
fn antigravity_hook_files(
    scan: &AntigravityPluginScan,
    directory: &Path,
    paths: &Paths,
) -> (Vec<AntigravityHookFile>, bool) {
    let home = antigravity_home(paths);
    let config = home.join("config");
    let shared = config.join(ANTIGRAVITY_HOOK_FILE);
    let legacy = home.join("antigravity-cli").join(ANTIGRAVITY_HOOK_FILE);
    // Without the marker, agy's next start moves the legacy file over the shared one.
    let migrates = legacy.is_file() && !config.join(".migrated").exists();
    let never = |reason: &str, fix: &str| Some(HookGate::new(HookStatus::NeverFires, reason, fix));
    let mut files = vec![AntigravityHookFile {
        path: shared,
        origin: AntigravityHookOrigin::User,
        inactive: migrates.then(|| {
            HookGate::new(
                HookStatus::Dropped,
                "agy's next start replaces ~/.gemini/config/hooks.json with ~/.gemini/antigravity-cli/hooks.json, because ~/.gemini/config/.migrated is missing",
                "Merge these hooks into ~/.gemini/antigravity-cli/hooks.json, or create ~/.gemini/config/.migrated, before agy starts again",
            )
        }),
    }];
    for level in scan.levels.iter().chain(&scan.personal) {
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            files.push(AntigravityHookFile {
                path: level.join(dot).join(ANTIGRAVITY_HOOK_FILE),
                origin: AntigravityHookOrigin::Workspace,
                inactive: (!scan.trusted).then(|| antigravity_trust_gate(directory)),
            });
        }
    }
    for (plugin, _) in &scan.plugins {
        let name = &plugin.name;
        files.push(AntigravityHookFile {
            path: plugin.directory.join(ANTIGRAVITY_HOOK_FILE),
            origin: AntigravityHookOrigin::Plugin(name.clone()),
            inactive: plugin.excluded.as_ref().map(|reason| {
                if *reason == antigravity_held_back_reason() {
                    antigravity_trust_gate(directory)
                } else {
                    HookGate::new(
                        HookStatus::Off,
                        reason.clone(),
                        format!("Turn plugin {name} on to run its hooks"),
                    )
                }
            }),
        });
    }
    for (plugin, _) in &scan.plugins {
        files.push(AntigravityHookFile {
            path: plugin.directory.join("hooks").join(ANTIGRAVITY_HOOK_FILE),
            origin: AntigravityHookOrigin::Listed,
            inactive: never(
                &format!(
                    "Antigravity reads plugin {}'s hooks from its root hooks.json, not hooks/hooks.json",
                    plugin.name
                ),
                "Move the hooks to the plugin's root hooks.json",
            ),
        });
    }
    files.push(AntigravityHookFile {
        path: home.join(ANTIGRAVITY_HOOK_FILE),
        origin: AntigravityHookOrigin::Listed,
        inactive: never(
            "agy lists ~/.gemini/hooks.json in /hooks but never runs it (whether the IDE or App runs it is undocumented)",
            "Move its hooks to ~/.gemini/config/hooks.json",
        ),
    });
    files.push(AntigravityHookFile {
        path: legacy,
        origin: if migrates {
            AntigravityHookOrigin::User
        } else {
            AntigravityHookOrigin::Listed
        },
        inactive: if migrates {
            None
        } else {
            never(
                "agy lists the legacy ~/.gemini/antigravity-cli/hooks.json in /hooks but no longer runs it",
                "Move its hooks to ~/.gemini/config/hooks.json",
            )
        },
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
/// order within a file. With `trust_lifted`, the pairs it would run once the folder is trusted.
fn antigravity_hook_run_order(
    sources: &[AntigravityHookSource],
    trust_lifted: bool,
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
                            handler.event == event
                                && if trust_lifted {
                                    source.runs_once_trusted(handler)
                                } else {
                                    source.runs(handler)
                                }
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

/// Marks each command agy runs more than once on one event with the count, and returns each
/// running copy's run-order note. A copy folder trust holds back carries the count it would run
/// with once the folder is trusted, so trusting it reveals no new problem.
fn mark_antigravity_repeats(
    sources: &mut [AntigravityHookSource],
) -> std::collections::HashMap<(usize, usize), String> {
    let order = antigravity_hook_run_order(sources, false);
    let mut notes = std::collections::HashMap::new();
    for (event, running) in &order {
        if running.len() > 1 {
            for (position, copy) in running.iter().enumerate() {
                notes.insert(
                    *copy,
                    format!(
                        "runs {} of {} on {event}, in hook-name order",
                        position + 1,
                        running.len()
                    ),
                );
            }
        }
    }
    let running_repeats = antigravity_repeat_gates(sources, &order);
    let trusted_repeats =
        antigravity_repeat_gates(sources, &antigravity_hook_run_order(sources, true));
    let held_back = |&(source, _): &(usize, usize)| sources[source].held_back();
    let trusted_repeats = trusted_repeats
        .into_iter()
        .map(|(found, gate)| {
            (
                found.into_iter().filter(held_back).collect::<Vec<_>>(),
                gate,
            )
        })
        .collect::<Vec<_>>();
    for (found, gate) in running_repeats.into_iter().chain(trusted_repeats) {
        for (source, handler) in found {
            let handler = &mut sources[source].handlers[handler];
            // A copy whose matcher misses tools keeps that status and carries the repeat too.
            if handler.skipped.is_none() {
                handler.skipped = Some(gate.clone());
            } else {
                handler.repeat = Some(gate.clone());
            }
        }
    }
    notes
}

/// Each command `order` runs more than once on one event, with its `runs N×` gate. Copies under
/// different tool matchers count for the built-in tool most of them select.
#[allow(clippy::type_complexity)]
fn antigravity_repeat_gates(
    sources: &[AntigravityHookSource],
    order: &[(&'static str, Vec<(usize, usize)>)],
) -> Vec<(Vec<(usize, usize)>, HookGate)> {
    let mut repeats = Vec::new();
    for (event, running) in order {
        let mut copies: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
        for &(source, handler) in running {
            let identity = antigravity_command_identity(
                &sources[source].handlers[handler].command,
                &sources[source].run_folder,
            );
            match copies
                .iter_mut()
                .find(|(candidate, _)| *candidate == identity)
            {
                Some((_, found)) => found.push((source, handler)),
                None => copies.push((identity, vec![(source, handler)])),
            }
        }
        for (_, found) in copies.into_iter().filter(|(_, found)| found.len() > 1) {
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
            for &(source, _) in &found {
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
            let gate = HookGate::new(
                HookStatus::RunsTimes(count),
                format!(
                    "agy runs every copy of a command, and this {event} command is registered {}{count} times: in {}",
                    if same_matcher { "" } else { "up to " },
                    join_names(&files)
                ),
                "Keep one copy of the command",
            );
            repeats.push((found, gate));
        }
    }
    repeats
}

/// The hooks agy cannot parse a file into, read leniently so the report still names them: each
/// top-level key's commands, or one row named after the file when it is not even JSON.
fn antigravity_dropped_handlers(
    content: &str,
    display: &str,
) -> Vec<(Option<String>, String, Option<String>, String)> {
    let Ok(Value::Object(hooks)) = serde_json::from_str::<Value>(content) else {
        return vec![(Some(display.to_owned()), String::new(), None, String::new())];
    };
    let mut handlers = Vec::new();
    for (name, spec) in &hooks {
        let before = handlers.len();
        for (event, items) in spec.as_object().into_iter().flatten() {
            for item in items.as_array().into_iter().flatten() {
                let matcher = item
                    .get("matcher")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let nested = item.get("hooks").and_then(Value::as_array);
                for entry in nested.map_or_else(|| vec![item], |nested| nested.iter().collect()) {
                    if let Some(command) = entry.get("command").and_then(Value::as_str) {
                        handlers.push((
                            Some(name.clone()),
                            event.clone(),
                            matcher.clone(),
                            command.to_owned(),
                        ));
                    }
                }
            }
        }
        if handlers.len() == before {
            handlers.push((Some(name.clone()), String::new(), None, String::new()));
        }
    }
    handlers
}

/// Antigravity's hooks for a launch in `directory`, from the plugins `scan` found, each copy with
/// its status: commands that run more than once, files agy drops, wrong list shapes, matchers
/// that never or only partly match, imported Gemini CLI hooks, a pending legacy migration and
/// folder trust. Also returns every hook path it considered, present or not, for the TUI watch.
/// Reads and parses every hook file, so the TUI calls it only on its reload worker.
pub(super) fn resolve_antigravity_hooks(
    directory: &Path,
    paths: &Paths,
    scan: &AntigravityPluginScan,
) -> (RuntimeHooks, Vec<PathBuf>) {
    let (files, migrates) = antigravity_hook_files(scan, directory, paths);
    let config = antigravity_home(paths).join("config");
    let legacy = antigravity_home(paths)
        .join("antigravity-cli")
        .join(ANTIGRAVITY_HOOK_FILE);
    let mut considered = vec![config.join(".migrated")];
    let mut sources = Vec::new();
    let mut dropped = Vec::new();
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
                // A file agy cannot parse is dropped whether or not the folder is trusted.
                if inactive
                    .as_ref()
                    .is_none_or(|gate| gate.status == HookStatus::HeldBack)
                {
                    inactive = Some(HookGate::new(
                        HookStatus::Dropped,
                        format!("Antigravity silently drops every hook in {display}: {error}"),
                        "Fix the file so agy can parse it",
                    ));
                }
                dropped.push(sources.len());
                Vec::new()
            }
        };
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
    let notes = mark_antigravity_repeats(&mut sources);

    let mut copies = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        let copy = |name: Option<String>,
                    event: String,
                    matcher: Option<String>,
                    command: String| HookCopy {
            name,
            path: source.path.clone(),
            display: source.display.clone(),
            origin: source.origin.label(),
            event,
            matcher,
            command,
            gate: source.inactive.clone(),
            also: Vec::new(),
            note: None,
            inert: source.origin == AntigravityHookOrigin::Listed,
        };
        if dropped.contains(&source_index) {
            copies.extend(
                antigravity_dropped_handlers(&source.content, &source.display)
                    .into_iter()
                    .map(|(name, event, matcher, command)| copy(name, event, matcher, command)),
            );
            continue;
        }
        for (handler_index, handler) in source.handlers.iter().enumerate() {
            let cwd = display_path(&source.run_folder, paths, directory);
            let order = notes.get(&(source_index, handler_index));
            // The file's gate decides, such as folder trust; the handler's own gates, such as a
            // matcher that misses tools, stay as further problems.
            let mut gate = source.inactive.clone();
            let mut also = Vec::new();
            for own in handler.skipped.iter().chain(&handler.repeat) {
                add_hook_gate(&mut gate, &mut also, own.clone());
            }
            copies.push(HookCopy {
                gate,
                also,
                note: Some(
                    order
                        .into_iter()
                        .cloned()
                        .chain([format!("runs in {cwd}")])
                        .chain(handler.matcher_note.clone())
                        .collect::<Vec<_>>()
                        .join("; "),
                ),
                ..copy(
                    Some(handler.name.clone()),
                    handler.event.clone(),
                    handler.matcher.clone(),
                    handler.command.clone(),
                )
            });
        }
    }
    let files = sources
        .into_iter()
        .map(|source| HookFile {
            path: source.path,
            display: source.display,
            content: source.content,
        })
        .collect();
    (
        RuntimeHooks::new(ContextRuntime::Antigravity, copies, files, paths),
        considered,
    )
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
    use crate::context::hook_report::HookOutcome;
    use serde_json::json;
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn hooks_file(path: &Path, name: &str, commands: &[&str]) {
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

    fn resolve(directory: &Path, paths: &Paths) -> RuntimeHooks {
        let scan = antigravity_plugin_scan(directory, paths);
        resolve_antigravity_hooks(directory, paths, &scan).0
    }

    fn copies(hooks: &RuntimeHooks) -> impl Iterator<Item = &HookCopy> {
        hooks.hooks.iter().flat_map(|hook| &hook.copies)
    }

    /// The copies registered in the hook file at `path`.
    fn copies_in<'a>(hooks: &'a RuntimeHooks, path: &Path) -> Vec<&'a HookCopy> {
        let found = copies(hooks)
            .filter(|copy| copy.path == path)
            .collect::<Vec<_>>();
        assert!(!found.is_empty(), "no hook copies in {}", path.display());
        found
    }

    fn reason<'a>(hooks: &'a RuntimeHooks, path: &Path) -> &'a str {
        copies_in(hooks, path)[0]
            .gate
            .as_ref()
            .map_or("", |gate| gate.reason.as_str())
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
        hooks_file(&config.join("hooks.json"), "user", &["echo shared"]);
        hooks_file(&ws.join(".agents/hooks.json"), "ws-root", &["echo shared"]);
        hooks_file(&sub.join("_agent/hooks.json"), "ws-sub", &["echo sub"]);
        hooks_file(&ws.join(".gemini/hooks.json"), "ws-gemini", &["echo never"]);
        hooks_file(
            &home.join(".agents/hooks.json"),
            "home-agents",
            &["echo never"],
        );
        hooks_file(
            &home.join(".gemini/hooks.json"),
            "home-gemini",
            &["echo listed"],
        );
        let legacy = home.join(".gemini/antigravity-cli/hooks.json");
        hooks_file(&legacy, "home-cli", &["echo listed"]);
        write(
            &ws.join(".gemini/config.json"),
            r#"{"personal_customization_dir": "personal"}"#,
        );
        hooks_file(
            &ws.join("personal/.agents/hooks.json"),
            "personal",
            &["echo personal"],
        );
        let plugin = |directory: &Path, manifest: Value| {
            write(&directory.join("plugin.json"), &manifest.to_string());
            let name = directory.file_name().unwrap().to_str().unwrap();
            hooks_file(
                &directory.join("hooks.json"),
                &format!("p-{name}"),
                &["echo plugin"],
            );
            hooks_file(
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
        let held = resolve(&sub, &paths);
        let mut held_back = copies(&held)
            .filter(|copy| copy.status() == HookStatus::HeldBack)
            .inspect(|copy| assert!(copy.gate.as_ref().unwrap().interactive_only))
            .map(|copy| copy.path.strip_prefix(&fixture).unwrap().to_owned())
            .collect::<Vec<_>>();
        held_back.sort();
        held_back.dedup();
        assert_eq!(
            held_back,
            [
                "ws/.agents/hooks.json",
                "ws/.agents/plugins/twin/hooks.json",
                "ws/personal/.agents/hooks.json",
                "ws/sub/_agent/hooks.json",
            ]
            .map(PathBuf::from)
        );
        assert!(held.problems().iter().any(|problem| {
            problem.interactive_only
                && problem.sentence().starts_with("personal, ws-root and ws-sub don't run in interactive Antigravity here: Antigravity hasn't trusted")
        }));

        trust(&home, &sub);
        let hooks = resolve(&sub, &paths);
        let names = |running: bool| {
            let mut names = copies(&hooks)
                .filter(|copy| {
                    if running {
                        copy.status().runs()
                    } else {
                        copy.inert
                    }
                })
                .map(|copy| copy.name.clone().unwrap())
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
        assert!(!hooks.files.iter().any(|file| {
            file.path.ends_with(".gemini/hooks.json") && file.path.starts_with(&ws)
                || file.path.starts_with(home.join(".agents"))
        }));
        // Off and shadowed plugins say why their hooks do not run.
        assert!(
            reason(&hooks, &config.join("plugins/declared-off/hooks.json"))
                .contains("\"disabled\": true")
        );
        assert!(reason(&hooks, &config.join("plugins/twin/hooks.json")).contains("shadowed"));
        assert!(reason(&hooks, &legacy).contains("no longer runs"));
        // A listed-only copy does not decide its hook's status while the hook has other copies.
        assert_eq!(
            hooks.hook("home-cli").unwrap().status(),
            HookStatus::NeverFires
        );

        // agy runs every copy, merged by hook name across files, and notes each copy's place.
        let mut order = copies(&hooks)
            .filter(|copy| copy.status().runs())
            .map(|copy| {
                let note = copy.note.as_deref().unwrap();
                let place = note
                    .strip_prefix("runs ")
                    .and_then(|rest| rest.split(' ').next())
                    .and_then(|place| place.parse::<usize>().ok())
                    .unwrap();
                assert!(note.contains("of 7 on PreInvocation"), "{note}");
                (place, copy.name.clone().unwrap())
            })
            .collect::<Vec<_>>();
        order.sort();
        assert_eq!(
            order.into_iter().map(|(_, name)| name).collect::<Vec<_>>(),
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
        assert!(
            copies_in(&hooks, &sub.join("_agent/hooks.json"))[0]
                .note
                .as_deref()
                .unwrap()
                .ends_with("runs in ./_agent")
        );
        // A command in several files runs once per copy.
        assert_eq!(
            hooks.hook("p-on").unwrap().status(),
            HookStatus::RunsTimes(3)
        );
        assert_eq!(
            hooks.hook("user").unwrap().status(),
            HookStatus::RunsTimes(2)
        );
        assert_eq!(hooks.hook("ws-sub").unwrap().status(), HookStatus::Runs);
        let repeated = hooks
            .problems()
            .into_iter()
            .filter(|problem| problem.outcome == HookOutcome::RunsTimes(2))
            .collect::<Vec<_>>();
        assert_eq!(repeated.len(), 1, "{repeated:#?}");
        assert_eq!(repeated[0].hooks, ["user", "ws-root"]);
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
                        { "matcher": "run_command|view_file|grep_search", "hooks": [{ "command": "mixed" }] },
                        // The operator's nah matcher: every old name's agy tool is already listed.
                        { "matcher": "run_command|read_file|write_file|edit_file|view_file|write_to_file|replace_file_content|multi_replace_file_content|list_dir|find_by_name|grep_search", "hooks": [{ "command": "covered" }] },
                        { "matcher": "run_command|list_dir", "hooks": [{ "command": "toolless" }] },
                        { "matcher": "", "hooks": [{ "command": "empty-matcher" }] },
                    ],
                },
                "off": { "enabled": false, "Stop": [{ "command": "turned-off" }] },
                // The same partly matching group twice: agy runs it twice on the calls it does
                // match.
                "twice": {
                    "PreToolUse": [
                        { "matcher": "write_file|view_file", "hooks": [{ "command": "twice" }] },
                        { "matcher": "write_file|view_file", "hooks": [{ "command": "twice" }] },
                    ],
                },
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

        let hooks = resolve(&ws, &paths);
        for (name, _) in &dropped {
            let path = config.join("plugins").join(name).join("hooks.json");
            assert!(
                copies_in(&hooks, &path).iter().all(|copy| {
                    copy.status() == HookStatus::Dropped
                        && copy
                            .gate
                            .as_ref()
                            .unwrap()
                            .reason
                            .starts_with("Antigravity silently drops every hook in")
                }),
                "{name}"
            );
        }
        // Even a dropped file's hooks keep their names; a file that is not JSON is its own row.
        assert_eq!(hooks.hook("h").unwrap().status(), HookStatus::Dropped);
        assert_eq!(
            hooks.hook("./.agent/hooks.json").unwrap().status(),
            HookStatus::Dropped
        );

        let shapes = copies_in(&hooks, &ws.join(".agents/hooks.json"));
        let status = |command: &str| {
            shapes
                .iter()
                .find(|copy| copy.command == command)
                .unwrap_or_else(|| panic!("no copy {command}"))
                .status()
        };
        for command in [
            "upper-keys",
            "no-matcher",
            "lower-event",
            "regex",
            "empty-matcher",
            "covered",
            "toolless",
        ] {
            assert_eq!(status(command), HookStatus::Runs, "{command}");
        }
        let note = |command: &str| {
            shapes
                .iter()
                .find(|copy| copy.command == command)
                .and_then(|copy| copy.note.clone())
                .unwrap_or_default()
        };
        // Names that cost no call are a quiet note: what they are, and what is selected anyway.
        assert!(
            note("covered").contains("view_file") && note("covered").contains("grep_search"),
            "{}",
            note("covered")
        );
        assert!(
            note("covered").contains("read_file, write_file and edit_file"),
            "{}",
            note("covered")
        );
        assert!(
            note("toolless").contains("list_dir"),
            "{}",
            note("toolless")
        );
        for command in ["flat-on-tool", "bad-regex", "legacy", "partial"] {
            assert_eq!(status(command), HookStatus::NeverFires, "{command}");
        }
        assert_eq!(status("turned-off"), HookStatus::Off);
        // A matcher that names agy tools beside an old name whose agy tool it does not list fires
        // partly, and says which of agy's tools that name stands for; a name agy has no tool for
        // costs nothing and stays in the note.
        let partly = shapes
            .iter()
            .find(|copy| copy.command == "mixed")
            .and_then(|copy| copy.gate.as_ref())
            .unwrap();
        assert_eq!(partly.status, HookStatus::Partly);
        assert_eq!(partly.misses.as_deref(), Some("read_file calls"));
        assert!(
            partly.fix.contains("view_file → read_file"),
            "{}",
            partly.fix
        );
        assert!(!partly.reason.contains("grep_search"), "{}", partly.reason);
        assert!(note("mixed").contains("grep_search"), "{}", note("mixed"));
        let twice = hooks.hook("twice").unwrap();
        assert_eq!(twice.status(), HookStatus::Partly);
        let outcomes = twice
            .problems()
            .into_iter()
            .map(|problem| problem.outcome)
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes,
            [
                HookOutcome::Misses("read_file calls".into()),
                HookOutcome::RunsTimes(2)
            ]
        );
        // Untrusted, folder trust holds the workspace hook back, and its matcher problem and the
        // repeat it would run with show before the folder is trusted.
        trust(&home, &fixture.join("elsewhere"));
        let held = resolve(&ws, &paths);
        let twice = held.hook("twice").unwrap();
        assert_eq!(twice.status(), HookStatus::HeldBack);
        assert_eq!(
            twice
                .problems()
                .into_iter()
                .map(|problem| (problem.outcome, problem.interactive_only))
                .collect::<Vec<_>>(),
            [
                (HookOutcome::DoesNotRun, true),
                (HookOutcome::Misses("read_file calls".into()), false),
                (HookOutcome::RunsTimes(2), false)
            ]
        );
        trust(&home, &ws);
        let gemini_copy = &copies_in(&hooks, &gemini.join("hooks.json"))[0];
        assert_eq!(gemini_copy.status(), HookStatus::NeverFires);
        assert!(
            gemini_copy
                .gate
                .as_ref()
                .unwrap()
                .reason
                .contains("no BeforeTool event")
        );

        // Without .migrated, agy's next start moves the legacy file over the shared one, losing
        // the shared copy of a hook although the legacy copy of the same name runs.
        hooks_file(&config.join("hooks.json"), "shared", &["echo shared"]);
        let legacy = home.join(".gemini/antigravity-cli/hooks.json");
        hooks_file(&legacy, "shared", &["echo legacy"]);
        let hooks = resolve(&ws, &paths);
        // It runs where agy moves it.
        let moved = copies_in(&hooks, &legacy)[0];
        assert_eq!(moved.status(), HookStatus::Runs);
        assert!(
            moved
                .note
                .as_deref()
                .unwrap()
                .ends_with("runs in ~/.gemini/config")
        );
        assert_eq!(hooks.hook("shared").unwrap().status(), HookStatus::Dropped);
        assert!(reason(&hooks, &config.join("hooks.json")).contains(".migrated is missing"));
        write(&config.join(".migrated"), "");
        let hooks = resolve(&ws, &paths);
        assert_eq!(
            copies_in(&hooks, &legacy)[0].status(),
            HookStatus::NeverFires
        );
        assert_eq!(hooks.hook("shared").unwrap().status(), HookStatus::Runs);
    }
}
