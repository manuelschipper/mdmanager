//! Codex CLI's hook sources, modeled on Codex 0.172.0 (research task mdmanager-340: source tag
//! `rust-v0.172.0` and offline `codex exec` runs whose fixture hooks logged every call). They
//! feed Codex's column of the hook report (`hook_report.rs`); mdmanager never edits, approves,
//! trusts or disables hooks.
//!
//! Codex reads, in this order: managed hooks in `/etc/codex/requirements.toml`, then for each
//! config layer its `hooks.json` and its `config.toml` `[hooks]` (`/etc/codex`, `$CODEX_HOME`,
//! then every trusted project `.codex/` folder from the project root down, a linked worktree's
//! read from the main checkout), then the hooks of active plugins. Every hook outside managed
//! sources and Codex's built-in plugin hooks runs only once `[hooks.state]` in the user
//! `config.toml` approves its current hash (`codex_hook_trust_hash`). Codex starts every
//! selected copy of an event at once and never merges repeated commands.
//!
//! Unsupported: `-p` profiles and `-c` overrides, MDM and cloud-managed hooks, the remote plugin
//! catalog and the sign-in mode that picks curated marketplaces, per-session plugin disables,
//! agent plugins (a root `plugin.json`), a plugin's content hash (Codex checks it when the hook
//! runs), environment hooks from remote executors, `async` delivery, and Windows
//! `commandWindows`.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value};

use super::codex_plugins::{CodexPlugin, codex_plugin_hooks};
use super::hook_report::{
    DeadMatcherName, DeadMatcherVerdict, HookCopy, HookFile, HookGate, HookStatus, NO_HOOK_COMMAND,
    RuntimeHooks, add_hook_gate, join_names, judge_dead_matcher_names,
};
use super::{ContextRuntime, codex_checkout_roots, codex_home, codex_settings, display_path};
use crate::config::Paths;

/// The folder Codex reads system and managed configuration from. Unit tests read a folder that
/// never exists, so a machine's managed Codex hooks cannot change their results; the Codex
/// tests pass their own fixture folder to `resolve_codex_hooks_with_system`.
#[cfg(not(test))]
pub(crate) const CODEX_SYSTEM_DIRECTORY: &str = "/etc/codex";
#[cfg(test)]
pub(crate) const CODEX_SYSTEM_DIRECTORY: &str = "/nonexistent/mdmanager-test/etc/codex";

/// Files Codex reads hooks from in each config folder: `/etc/codex`, `$CODEX_HOME` and every
/// project `.codex/` folder.
pub(crate) const CODEX_HOOK_FILES: [&str; 2] = ["hooks.json", "config.toml"];

/// Codex's hook events with the snake-case names its `[hooks.state]` keys use.
const CODEX_HOOK_EVENTS: [(&str, &str); 14] = [
    ("PreModelRequest", "pre_model_request"),
    ("PostModelRequest", "post_model_request"),
    ("PreToolUse", "pre_tool_use"),
    ("PermissionRequest", "permission_request"),
    ("PostToolUse", "post_tool_use"),
    ("PreCompact", "pre_compact"),
    ("PostCompact", "post_compact"),
    ("SessionStart", "session_start"),
    ("SessionEnd", "session_end"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("SubagentStart", "subagent_start"),
    ("SubagentStop", "subagent_stop"),
    ("Stop", "stop"),
    ("Interrupt", "interrupt"),
];

/// Events whose matcher Codex ignores: every copy selects every call.
const CODEX_MATCHERLESS_EVENTS: [&str; 5] = [
    "PreModelRequest",
    "PostModelRequest",
    "UserPromptSubmit",
    "Stop",
    "Interrupt",
];

/// Events whose matcher sees a tool name.
const CODEX_TOOL_EVENTS: [&str; 3] = ["PreToolUse", "PermissionRequest", "PostToolUse"];

/// The names each Codex tool answers to in a tool event's matcher: its reported name, then the
/// Claude aliases Codex also tests. A handler is selected once when any of them matches, so
/// `Write`, `Edit` and `apply_patch` copies all select one `apply_patch` call.
const CODEX_TOOL_MATCHER_NAMES: [&[&str]; 3] = [
    &["Bash"],
    &["apply_patch", "Edit", "Write"],
    &["spawn_agent", "Agent"],
];

/// The `source` values Codex's `SessionStart` matcher sees.
const CODEX_SESSION_START_SOURCES: [&str; 5] = ["startup", "resume", "clear", "compact", "fork"];

/// The only reason Codex's `SessionEnd` matcher sees.
const CODEX_SESSION_END_REASON: &str = "other";

/// Events whose handlers may set `additionalContextLimit`.
const CODEX_CONTEXT_LIMIT_EVENTS: [&str; 5] = [
    "PreToolUse",
    "PostToolUse",
    "SessionStart",
    "UserPromptSubmit",
    "SubagentStart",
];

/// The `additionalContextLimit` Codex uses when a handler sets none; the hash leaves it out.
const CODEX_DEFAULT_CONTEXT_LIMIT: u64 = 2500;

/// Tool names a matcher may list that no Codex tool reports: Claude's tools Codex lacks and
/// Codex's internal names, which it reports as `Bash`. Codex reports shell calls as `Bash`,
/// `apply_patch` (also matched by `Write` and `Edit`), `spawn_agent` (also `Agent`), MCP tools as
/// `mcp__<server>__<tool>`, and other tools by their own names.
const CODEX_ABSENT_TOOL_NAMES: [&str; 21] = [
    "Read",
    "Glob",
    "Grep",
    "LS",
    "WebFetch",
    "WebSearch",
    "MultiEdit",
    "NotebookEdit",
    "NotebookRead",
    "Task",
    "TodoWrite",
    "TodoRead",
    "BashOutput",
    "KillShell",
    "KillBash",
    "ExitPlanMode",
    "bash",
    "shell",
    "local_shell",
    "exec_command",
    "unified_exec",
];

/// The Codex tool each absent name was written to catch, by its reported name: Codex's internal
/// shell names report as `Bash`, Claude's `MultiEdit` edits files as `apply_patch` does, and
/// Claude's legacy `Task` is its `Agent`, which `spawn_agent` answers to. The other absent names
/// have no Codex tool.
const CODEX_TOOL_MEANT_FOR: [(&str, &str); 7] = [
    ("bash", "Bash"),
    ("shell", "Bash"),
    ("local_shell", "Bash"),
    ("exec_command", "Bash"),
    ("unified_exec", "Bash"),
    ("MultiEdit", "apply_patch"),
    ("Task", "spawn_agent"),
];

const CODEX_TOOL_NAMES_FIX: &str = "Use Codex's tool names: Bash for shell commands, apply_patch (or Edit|Write) for file edits, spawn_agent (or Agent), mcp__<server>__<tool> for MCP tools; Codex has no Read, Grep, Glob or WebFetch tool";

const CODEX_UNKNOWN_EVENT_FIX: &str = "Register it on one of Codex's events, such as SessionStart, UserPromptSubmit, PreToolUse, PostToolUse or Stop";

const CODEX_GROUP_FIX: &str = "Wrap it in a matcher group: {\"matcher\": ..., \"hooks\": [...]}";

const CODEX_REVIEW_FIX: &str = "Review it in Codex (/hooks) to approve it";

// The hook file schema Codex deserializes (`HooksFile`, `HookEventsToml`, `MatcherGroup`,
// `HookHandlerConfig`), mirrored so a file Codex drops fails here with the same serde error.
// Unknown events and unknown keys in groups and handlers are ignored, as Codex ignores them.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "mirrors Codex's schema to validate files")]
struct CodexHooksFile {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    hooks: CodexHookEvents,
}

#[derive(Default, Deserialize)]
#[expect(dead_code, reason = "mirrors Codex's schema to validate files")]
struct CodexHookEvents {
    #[serde(rename = "PreModelRequest", default)]
    pre_model_request: Vec<CodexMatcherGroup>,
    #[serde(rename = "PostModelRequest", default)]
    post_model_request: Vec<CodexMatcherGroup>,
    #[serde(rename = "PreToolUse", default)]
    pre_tool_use: Vec<CodexMatcherGroup>,
    #[serde(rename = "PermissionRequest", default)]
    permission_request: Vec<CodexMatcherGroup>,
    #[serde(rename = "PostToolUse", default)]
    post_tool_use: Vec<CodexMatcherGroup>,
    #[serde(rename = "PreCompact", default)]
    pre_compact: Vec<CodexMatcherGroup>,
    #[serde(rename = "PostCompact", default)]
    post_compact: Vec<CodexMatcherGroup>,
    #[serde(rename = "SessionStart", default)]
    session_start: Vec<CodexMatcherGroup>,
    #[serde(rename = "SessionEnd", default)]
    session_end: Vec<CodexMatcherGroup>,
    #[serde(rename = "UserPromptSubmit", default)]
    user_prompt_submit: Vec<CodexMatcherGroup>,
    #[serde(rename = "SubagentStart", default)]
    subagent_start: Vec<CodexMatcherGroup>,
    #[serde(rename = "SubagentStop", default)]
    subagent_stop: Vec<CodexMatcherGroup>,
    #[serde(rename = "Stop", default)]
    stop: Vec<CodexMatcherGroup>,
    #[serde(rename = "Interrupt", default)]
    interrupt: Vec<CodexMatcherGroup>,
}

#[derive(Deserialize)]
#[expect(dead_code, reason = "mirrors Codex's schema to validate files")]
struct CodexMatcherGroup {
    #[serde(default)]
    matcher: Option<String>,
    #[serde(default)]
    hooks: Vec<CodexHookHandlerConfig>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
#[expect(dead_code, reason = "mirrors Codex's schema to validate files")]
enum CodexHookHandlerConfig {
    #[serde(rename = "command")]
    Command {
        command: String,
        #[serde(default, rename = "commandWindows", alias = "command_windows")]
        command_windows: Option<String>,
        #[serde(default)]
        timeout: Option<u64>,
        #[serde(default, rename = "async")]
        is_async: bool,
        #[serde(default, rename = "statusMessage")]
        status_message: Option<String>,
        #[serde(default, rename = "additionalContextLimit")]
        additional_context_limit: Option<usize>,
    },
    #[serde(rename = "mcp_tool")]
    McpTool {
        server: String,
        tool: String,
        #[serde(default)]
        input: Map<String, Value>,
        #[serde(default)]
        timeout: Option<u64>,
        #[serde(default, rename = "statusMessage")]
        status_message: Option<String>,
    },
    #[serde(rename = "prompt")]
    Prompt {},
    #[serde(rename = "agent")]
    Agent {},
}

/// A `config.toml` `[hooks]` table: its events and its `[hooks.state]` records.
#[derive(Deserialize)]
#[expect(dead_code, reason = "mirrors Codex's schema to validate files")]
struct CodexHookSettings {
    #[serde(flatten)]
    events: CodexHookEvents,
    #[serde(default)]
    state: BTreeMap<String, CodexHookState>,
}

/// One `[hooks.state."<key>"]` record: whether the hook is on and the hash the user approved.
#[derive(Clone, Default, Deserialize)]
struct CodexHookState {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    trusted_hash: Option<String>,
}

/// One TOML file Codex reads, as read.
struct CodexTomlFile {
    path: PathBuf,
    /// `None` when the file is missing.
    text: Option<Arc<str>>,
    /// The parsed table, or Codex's parse error; an empty table when the file is missing.
    table: Result<toml::Table, String>,
}

impl CodexTomlFile {
    fn read(path: PathBuf) -> Self {
        match fs::read_to_string(&path) {
            Ok(text) => {
                let table = toml::from_str::<toml::Table>(&text).map_err(|error| {
                    error
                        .to_string()
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                });
                Self {
                    path,
                    text: Some(text.into()),
                    table,
                }
            }
            Err(_) => Self {
                path,
                text: None,
                table: Ok(toml::Table::new()),
            },
        }
    }

    fn table(&self) -> Option<&toml::Table> {
        self.table.as_ref().ok()
    }
}

/// Where a hook source comes from in Codex's terms.
#[derive(Clone, Copy, Eq, PartialEq)]
enum CodexLayerKind {
    /// `[hooks]` in `/etc/codex/requirements.toml`: required, and always runs.
    Requirements,
    /// `/etc/codex`: managed, and always runs.
    System,
    User,
    Project,
    Plugin,
}

/// One config layer that can register hooks.
struct CodexLayer {
    kind: CodexLayerKind,
    /// The layer's own `config.toml`, whose `[features]` and `[plugins]` count while the layer
    /// is enabled.
    config: CodexTomlFile,
    /// The folder whose `hooks.json` Codex reads for this layer: a linked worktree's main
    /// checkout counterpart.
    hooks_folder: PathBuf,
    /// The `config.toml` whose `[hooks]` Codex reads: the main checkout's in a linked worktree.
    hooks_config: Option<CodexTomlFile>,
    /// Why Codex disables the layer: a project folder Codex hasn't trusted.
    held_back: Option<HookGate>,
    /// A linked worktree's own `.codex/` folder, whose hook files Codex ignores because it reads
    /// `hooks_folder` in the main checkout instead.
    ignored_folder: Option<PathBuf>,
}

/// One file or inline table that registers hooks, in Codex's order.
struct CodexHookSource {
    path: PathBuf,
    display: String,
    origin: String,
    kind: CodexLayerKind,
    plugin: Option<Arc<CodexPlugin>>,
    /// Why nothing in it runs: a file Codex drops, an untrusted project, a plugin that is off.
    gate: Option<HookGate>,
    /// The file's other gates (`add_hook_gate`), such as the parse error of a file project
    /// trust holds back.
    also: Vec<HookGate>,
    handlers: Vec<CodexHookHandler>,
    content: Arc<str>,
    /// A file Codex never reads: a linked worktree's own hook file.
    inert: bool,
}

impl CodexHookSource {
    /// Hooks Codex runs without approval: managed requirements and `/etc/codex` hooks.
    fn managed(&self) -> bool {
        matches!(
            self.kind,
            CodexLayerKind::Requirements | CodexLayerKind::System
        )
    }
}

/// A matcher as Codex reads it: empty or `*` selects every input, a pattern of letters,
/// digits, `_` and `|` lists exact names, anything else is an unanchored regular expression.
#[derive(Clone)]
enum CodexMatcher {
    All,
    Exact(Vec<String>),
    Regex(regex::Regex),
}

impl CodexMatcher {
    fn parse(pattern: &str) -> Result<Self, String> {
        if pattern.is_empty() || pattern == "*" {
            Ok(Self::All)
        } else if pattern
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_|".contains(character))
        {
            Ok(Self::Exact(pattern.split('|').map(str::to_owned).collect()))
        } else {
            regex::Regex::new(pattern)
                .map(Self::Regex)
                .map_err(|error| error.to_string().lines().next().unwrap_or("").to_owned())
        }
    }

    fn selects(&self, input: &str) -> bool {
        match self {
            Self::All => true,
            Self::Exact(names) => names.iter().any(|name| name == input),
            Self::Regex(regex) => regex.is_match(input),
        }
    }
}

/// One handler a hook source registers for one event.
struct CodexHookHandler {
    /// Codex's event name, or the file's own key for an event Codex does not know.
    event: String,
    /// The `[hooks.state]` key, for a handler of a known event.
    key: Option<String>,
    /// The group's matcher as written.
    matcher: Option<String>,
    /// The matcher Codex applies: `None` selects every call.
    effective: Option<CodexMatcher>,
    /// The command with plugin variables expanded, `mcp__<server>__<tool>`, or `prompt: …`.
    command: String,
    is_async: bool,
    /// The trust hash of the handler's current definition, for one Codex can run.
    hash: Option<String>,
    /// A plugin's built-in hook, which Codex trusts and enables without approval.
    built_in: bool,
    /// Why Codex never runs it, or what it misses.
    gate: Option<HookGate>,
    notes: Vec<String>,
}

fn codex_event_key(event: &str) -> Option<&'static str> {
    CODEX_HOOK_EVENTS
        .iter()
        .find(|(name, _)| *name == event)
        .map(|(_, key)| *key)
}

/// Serializes `value` as compact JSON with every object's keys sorted, as Codex's
/// `version_for_toml` does before hashing.
fn codex_canonical_json(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let sorted = fields.iter().collect::<BTreeMap<_, _>>();
            let body = sorted
                .into_iter()
                .map(|(key, value)| {
                    format!(
                        "{}:{}",
                        Value::String(key.clone()),
                        codex_canonical_json(value)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{body}}}")
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(codex_canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// The `[hooks.state] trusted_hash` Codex 0.172.0 stores when you approve `handler` (a hook file's
/// handler object) in a group with `matcher` on `event`: the SHA-256 of the normalized
/// definition as sorted compact JSON, `sha256:<hex>`. Codex normalizes the timeout (600 s by
/// default, at least 1; `SessionEnd` and `Interrupt` 1–3 s), keeps the matcher only on events
/// that use one, drops `commandWindows`, and keeps `additionalContextLimit` only where the event
/// allows it and it differs from 2500. `None` for a handler Codex cannot run.
pub(crate) fn codex_hook_trust_hash(
    event: &str,
    matcher: Option<&str>,
    handler: &Map<String, Value>,
) -> Option<String> {
    let event_key = codex_event_key(event)?;
    let timeout = handler.get("timeout").and_then(Value::as_u64);
    let timeout = if matches!(event, "SessionEnd" | "Interrupt") {
        timeout.unwrap_or(1).clamp(1, 3)
    } else {
        timeout.unwrap_or(600).max(1)
    };
    let mut normalized = Map::new();
    let status_message = handler
        .get("statusMessage")
        .filter(|value| !value.is_null());
    match handler.get("type").and_then(Value::as_str)? {
        "command" => {
            normalized.insert("type".into(), "command".into());
            normalized.insert("command".into(), handler.get("command")?.clone());
            normalized.insert("timeout".into(), timeout.into());
            normalized.insert(
                "async".into(),
                handler
                    .get("async")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    .into(),
            );
            if let Some(limit) = handler
                .get("additionalContextLimit")
                .and_then(Value::as_u64)
                .filter(|limit| {
                    *limit != CODEX_DEFAULT_CONTEXT_LIMIT
                        && CODEX_CONTEXT_LIMIT_EVENTS.contains(&event)
                })
            {
                normalized.insert("additionalContextLimit".into(), limit.into());
            }
        }
        "mcp_tool" => {
            normalized.insert("type".into(), "mcp_tool".into());
            normalized.insert("server".into(), handler.get("server")?.clone());
            normalized.insert("tool".into(), handler.get("tool")?.clone());
            normalized.insert(
                "input".into(),
                codex_hashed_numbers(
                    handler
                        .get("input")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(Map::new())),
                ),
            );
            normalized.insert("timeout".into(), timeout.into());
        }
        _ => return None,
    }
    if let Some(status_message) = status_message {
        normalized.insert("statusMessage".into(), status_message.clone());
    }
    let mut identity = Map::new();
    identity.insert("event_name".into(), event_key.into());
    if !CODEX_MATCHERLESS_EVENTS.contains(&event)
        && let Some(matcher) = matcher
    {
        identity.insert("matcher".into(), matcher.into());
    }
    identity.insert(
        "hooks".into(),
        Value::Array(vec![Value::Object(normalized)]),
    );
    Some(format!(
        "sha256:{}",
        crate::config::sha256_hex(codex_canonical_json(&Value::Object(identity)).as_bytes())
    ))
}

/// An MCP hook's `input` as Codex hashes it: Codex builds serde_json with arbitrary precision,
/// so each number serializes as `{"$serde_json::private::Number": "<digits>"}`.
fn codex_hashed_numbers(value: Value) -> Value {
    match value {
        Value::Number(number) => {
            let mut wrapped = Map::new();
            wrapped.insert(
                "$serde_json::private::Number".into(),
                number.to_string().into(),
            );
            Value::Object(wrapped)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(codex_hashed_numbers).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, codex_hashed_numbers(value)))
                .collect(),
        ),
        other => other,
    }
}

/// A handler's label when it has no command: its prompt, or what it is.
fn codex_handler_label(handler: &Value) -> String {
    let field = |name: &str| {
        handler
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
    };
    if let (Some(server), Some(tool)) = (field("server"), field("tool")) {
        return format!("mcp__{server}__{tool}");
    }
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

/// Keys Codex reads on a handler; any other key, such as Claude's `if`, is ignored.
const CODEX_HANDLER_KEYS: [&str; 11] = [
    "type",
    "command",
    "commandWindows",
    "command_windows",
    "timeout",
    "async",
    "statusMessage",
    "additionalContextLimit",
    "server",
    "tool",
    "input",
];

/// What a matcher does with what Codex compares it against, by the shared dead-name rule
/// (`judge_dead_matcher_names`). A `SessionStart` matcher that selects none of
/// `CODEX_SESSION_START_SOURCES`, or a `SessionEnd` matcher that misses the reason `other`, never
/// fires; beside a selected source, other names cost nothing. On tool events, a name meant for a
/// Codex tool (`CODEX_TOOL_MEANT_FOR`), such as the internal `exec_command` for `Bash`, makes the
/// copy `partly` only when that tool reaches the event (`codex_tool_reaches_event`) and the
/// matcher does not select it; Claude's tools Codex lacks, such as `Read` or `Grep`, cost
/// nothing.
fn codex_matcher_verdict(event: &str, matcher: &CodexMatcher) -> DeadMatcherVerdict {
    let names = match matcher {
        CodexMatcher::Exact(names) => names.as_slice(),
        _ => &[],
    };
    let (answerer, sources, reason, fix): (_, &[&str], _, _) = match event {
        "SessionStart" => (
            "Codex SessionStart source",
            &CODEX_SESSION_START_SOURCES,
            "Codex's SessionStart matcher sees only startup, resume, clear, compact or fork, and this matcher selects none of them",
            "Match startup|resume|clear|compact|fork, or drop the matcher",
        ),
        "SessionEnd" => (
            "Codex SessionEnd reason",
            &[CODEX_SESSION_END_REASON],
            "Codex's SessionEnd matcher sees only the reason `other`, which this matcher does not select",
            "Drop the matcher, or match `other`",
        ),
        _ if CODEX_TOOL_EVENTS.contains(&event) => {
            return codex_tool_matcher_verdict(event, names, matcher);
        }
        _ => return DeadMatcherVerdict::default(),
    };
    let reachable = sources.iter().any(|source| matcher.selects(source));
    if !reachable {
        return DeadMatcherVerdict {
            gate: Some(HookGate::new(HookStatus::NeverFires, reason, fix)),
            note: None,
        };
    }
    let dead = names
        .iter()
        .filter(|name| !sources.contains(&name.as_str()))
        .map(|name| DeadMatcherName {
            name: name.clone(),
            meant: None,
        })
        .collect::<Vec<_>>();
    judge_dead_matcher_names(
        answerer,
        &dead,
        reachable,
        |_| false,
        |_, _| (reason.to_owned(), fix.to_owned()),
    )
}

/// Whether Codex sends calls of `tool`, by its reported name, to `event`: `PermissionRequest`
/// comes only from approval requests (shell and network, patches, MCP tools and
/// `request_permissions`), so a subagent launch never reaches it.
fn codex_tool_reaches_event(tool: &str, event: &str) -> bool {
    !(event == "PermissionRequest" && tool == "spawn_agent")
}

/// The tool-event half of `codex_matcher_verdict`: the exact `names` no Codex tool reports.
fn codex_tool_matcher_verdict(
    event: &str,
    names: &[String],
    matcher: &CodexMatcher,
) -> DeadMatcherVerdict {
    let dead = names
        .iter()
        .filter(|name| CODEX_ABSENT_TOOL_NAMES.contains(&name.as_str()))
        .map(|name| DeadMatcherName {
            name: name.clone(),
            meant: CODEX_TOOL_MEANT_FOR
                .iter()
                .find(|(absent, tool)| absent == name && codex_tool_reaches_event(tool, event))
                .map(|(_, tool)| (*tool).to_owned()),
        })
        .collect::<Vec<_>>();
    judge_dead_matcher_names(
        "Codex tool",
        &dead,
        dead.len() < names.len(),
        |tool| {
            CODEX_TOOL_MATCHER_NAMES
                .iter()
                .find(|aliases| aliases[0] == tool)
                .is_some_and(|aliases| aliases.iter().any(|alias| matcher.selects(alias)))
        },
        |dead, status| {
            let listed = join_names(
                &dead
                    .iter()
                    .map(|name| name.name.as_str())
                    .collect::<Vec<_>>(),
            );
            if status == HookStatus::NeverFires {
                return (
                    format!("its matcher names only {listed}, which no Codex tool reports"),
                    CODEX_TOOL_NAMES_FIX.to_owned(),
                );
            }
            let renames = dead
                .iter()
                .filter_map(|name| Some(format!("{} → {}", name.name, name.meant.as_deref()?)))
                .collect::<Vec<_>>();
            (
                format!("its matcher names {listed}, which no Codex tool reports"),
                format!(
                    "Rename them in the matcher to Codex's tool names: {}",
                    renames.join(", ")
                ),
            )
        },
    )
}

/// The handlers one `hooks` object registers. `required` marks managed requirements, whose
/// entry failures stop the session: each such failure is added to `required_failures`.
fn codex_hook_handlers(
    events: &Map<String, Value>,
    key_source: &str,
    plugin: Option<&CodexPlugin>,
    toml: bool,
    required_failures: &mut Vec<String>,
) -> Vec<CodexHookHandler> {
    let mut handlers = Vec::new();
    for (event, groups) in events {
        if toml && event == "state" {
            continue;
        }
        let event_key = codex_event_key(event);
        let Some(groups) = groups.as_array() else {
            continue;
        };
        for (group_index, group) in groups.iter().enumerate() {
            let matcher = group.get("matcher").and_then(Value::as_str);
            let group_handlers = group
                .get("hooks")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let flat = group_handlers.is_empty()
                && (group.get("command").is_some() || group.get("type").is_some());
            let unknown = event_key.is_none();
            if flat {
                handlers.push(CodexHookHandler {
                    event: event.clone(),
                    key: None,
                    matcher: matcher.map(str::to_owned),
                    effective: None,
                    command: codex_handler_label(group),
                    is_async: false,
                    hash: None,
                    built_in: false,
                    gate: Some(HookGate::new(
                        HookStatus::NeverFires,
                        if unknown {
                            format!("Codex does not know the {event} event")
                        } else {
                            "an entry without a `hooks` list parses as an empty matcher group, so Codex never runs it".into()
                        },
                        if unknown {
                            CODEX_UNKNOWN_EVENT_FIX
                        } else {
                            CODEX_GROUP_FIX
                        },
                    )),
                    notes: Vec::new(),
                });
                continue;
            }
            let applies =
                event_key.is_some() && !CODEX_MATCHERLESS_EVENTS.contains(&event.as_str());
            let effective = if applies {
                matcher.map(CodexMatcher::parse).transpose()
            } else {
                Ok(None)
            };
            let matcher_verdict = match &effective {
                Ok(Some(matcher)) => codex_matcher_verdict(event, matcher),
                _ => DeadMatcherVerdict::default(),
            };
            for (handler_index, handler) in group_handlers.iter().enumerate() {
                let fields = handler.as_object().cloned().unwrap_or_default();
                let kind = fields.get("type").and_then(Value::as_str).unwrap_or("");
                let text = |name: &str| fields.get(name).and_then(Value::as_str).unwrap_or("");
                let raw_command = text("command");
                let command = match (kind, plugin) {
                    ("command", Some(plugin)) => plugin.expand_command(raw_command),
                    _ => codex_handler_label(handler),
                };
                let never = |reason: String, fix: &str| {
                    Some(HookGate::new(HookStatus::NeverFires, reason, fix))
                };
                // Codex's own warning for an entry it skips, which stops the session when the
                // entry is a required managed hook.
                let mut failure = None;
                let gate = if unknown {
                    never(
                        format!(
                            "Codex does not know the {event} event, and ignores it without a warning"
                        ),
                        CODEX_UNKNOWN_EVENT_FIX,
                    )
                } else if let Err(error) = &effective {
                    failure = Some(format!(
                        "invalid matcher {:?}: {error}",
                        matcher.unwrap_or("")
                    ));
                    never(
                        format!(
                            "Codex refuses the matcher {:?}: {error}",
                            matcher.unwrap_or("")
                        ),
                        "Fix the matcher's regular expression",
                    )
                } else if matches!(kind, "prompt" | "agent") {
                    failure = Some(format!("{kind} hooks are not supported yet"));
                    never(
                        format!("Codex skips {kind} hooks: it does not support them yet"),
                        "Make it a command hook",
                    )
                } else if kind == "command" && raw_command.trim().is_empty() {
                    failure = Some("empty hook command".into());
                    never(
                        "Codex skips a command hook whose command is empty".into(),
                        "Give the hook a command",
                    )
                } else if kind == "mcp_tool" && event == "SessionEnd" {
                    failure = Some("SessionEnd MCP hooks are not supported".into());
                    never(
                        "Codex does not run MCP tool hooks on SessionEnd".into(),
                        "Register it on another event, or make it a command hook",
                    )
                } else if kind == "mcp_tool"
                    && (text("server").trim().is_empty() || text("tool").trim().is_empty())
                {
                    failure = Some("MCP tool hook server and tool must not be empty".into());
                    never(
                        "Codex skips an MCP tool hook without a server or tool".into(),
                        "Give the hook a server and a tool",
                    )
                } else {
                    matcher_verdict.gate.clone()
                };
                if let Some(failure) = failure {
                    required_failures.push(failure);
                }
                let mut notes = matcher_verdict.note.iter().cloned().collect::<Vec<_>>();
                if matcher.is_some() && !applies && !unknown {
                    notes.push(format!(
                        "Codex ignores the matcher on {event}, so it runs on every {event}"
                    ));
                }
                let ignored = fields
                    .keys()
                    .filter(|key| !CODEX_HANDLER_KEYS.contains(&key.as_str()))
                    .map(|key| format!("`{key}`"))
                    .collect::<Vec<_>>();
                if !ignored.is_empty() {
                    notes.push(format!(
                        "Codex ignores {} on a handler",
                        join_names(&ignored.iter().map(String::as_str).collect::<Vec<_>>())
                    ));
                }
                let is_async = fields.get("async").and_then(Value::as_bool) == Some(true);
                if is_async {
                    notes.push(if event == "SessionEnd" {
                        "Codex runs an async SessionEnd hook synchronously".into()
                    } else {
                        "async: Codex starts it in the background and does not wait for it".into()
                    });
                }
                if fields.contains_key("additionalContextLimit")
                    && !CODEX_CONTEXT_LIMIT_EVENTS.contains(&event.as_str())
                {
                    notes.push(format!("Codex ignores additionalContextLimit on {event}"));
                }
                let built_in = kind == "mcp_tool"
                    && plugin.is_some_and(|plugin| {
                        plugin.built_in_hook(event, matcher, text("server"), text("tool"))
                    });
                handlers.push(CodexHookHandler {
                    event: event.clone(),
                    key: event_key.map(|event_key| {
                        format!("{key_source}:{event_key}:{group_index}:{handler_index}")
                    }),
                    matcher: matcher.map(str::to_owned),
                    effective: effective.as_ref().ok().cloned().flatten(),
                    command,
                    is_async: is_async && event != "SessionEnd",
                    hash: if gate.as_ref().is_some_and(|gate| !gate.status.runs()) {
                        None
                    } else {
                        codex_hook_trust_hash(event, matcher, &fields)
                    },
                    built_in,
                    gate,
                    notes,
                });
            }
        }
    }
    handlers
}

/// A Codex `hooks.json`'s handlers, or why Codex drops the file.
fn codex_hooks_json(
    text: &str,
    key_source: &str,
    plugin: Option<&CodexPlugin>,
    required_failures: &mut Vec<String>,
) -> Result<Vec<CodexHookHandler>, String> {
    serde_json::from_str::<CodexHooksFile>(text).map_err(|error| error.to_string())?;
    let document = serde_json::from_str::<Value>(text).map_err(|error| error.to_string())?;
    let events = document
        .get("hooks")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Ok(codex_hook_handlers(
        &events,
        key_source,
        plugin,
        false,
        required_failures,
    ))
}

/// A `config.toml` `[hooks]` table's handlers, or why Codex drops every hook in it.
fn codex_hooks_toml(
    hooks: &toml::Value,
    key_source: &str,
    required_failures: &mut Vec<String>,
) -> Result<Vec<CodexHookHandler>, String> {
    CodexHookEvents::deserialize(hooks.clone()).map_err(|error| codex_toml_error(&error))?;
    let events = serde_json::to_value(hooks)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    Ok(codex_hook_handlers(
        &events,
        key_source,
        None,
        true,
        required_failures,
    ))
}

fn codex_toml_error(error: &toml::de::Error) -> String {
    error.message().to_owned()
}

/// The `[projects."<path>"] trust_level` Codex saved for `directory`, by its canonical path.
fn codex_saved_trust<'a>(projects: Option<&'a toml::Table>, directory: &Path) -> Option<&'a str> {
    let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_owned());
    let project = projects?.get(canonical.to_str()?)?;
    Some(
        project
            .get("trust_level")
            .and_then(toml::Value::as_str)
            .unwrap_or(""),
    )
}

/// `~/.codex/config.toml` as fixes name it: `$CODEX_HOME` under the home folder is `~/…`.
fn codex_home_display(path: &Path, paths: &Paths) -> String {
    path.strip_prefix(&paths.home).map_or_else(
        |_| path.display().to_string(),
        |relative| format!("~/{}", relative.display()),
    )
}

/// A boolean feature flag from a `[features]` table, under its name or its legacy alias.
fn codex_feature(table: &toml::Table, names: &[&str]) -> Option<bool> {
    let features = table.get("features")?.as_table()?;
    names.iter().find_map(|name| features.get(*name)?.as_bool())
}

/// Every hook source for a session launched in `directory`, with the settings that gate them.
struct CodexHookScan {
    sources: Vec<CodexHookSource>,
    /// Why Codex starts no session at all for a plain launch here.
    fatal: Option<HookGate>,
    /// `[hooks.state]` from the user `config.toml`.
    states: BTreeMap<String, CodexHookState>,
    /// Why ordinary hooks are off: `[features] hooks = false`.
    hooks_off: Option<HookGate>,
    /// `allow_managed_hooks_only` in requirements.
    managed_only: Option<HookGate>,
    /// The user `config.toml`, as fixes name it.
    user_config: String,
    /// Every file and folder read or looked for, for the TUI watcher.
    consulted: Vec<PathBuf>,
}

impl CodexHookScan {
    /// Records the first reason Codex starts no session; later ones add nothing a user can act
    /// on before fixing the first.
    fn refuse_session(&mut self, reason: String, fix: impl Into<String>) {
        if self.fatal.is_none() {
            self.fatal = Some(HookGate::new(HookStatus::Dropped, reason, fix));
        }
    }

    fn read(&mut self, path: PathBuf) -> CodexTomlFile {
        self.consulted.push(path.clone());
        CodexTomlFile::read(path)
    }

    /// Adds `source` with the handlers its hooks JSON `text` registers, or with the gate for a
    /// file Codex drops; a file that registers nothing is no hook source.
    fn push_hooks_json(
        &mut self,
        source: CodexHookSource,
        text: &str,
        key_source: &str,
        plugin: Option<&CodexPlugin>,
    ) {
        let (gate, handlers) = match codex_hooks_json(text, key_source, plugin, &mut Vec::new()) {
            Ok(handlers) => (None, handlers),
            Err(error) => (
                Some(codex_dropped_gate(&source.display, &error)),
                Vec::new(),
            ),
        };
        if gate.is_some() || !handlers.is_empty() {
            let mut source = CodexHookSource { handlers, ..source };
            if let Some(dropped) = gate {
                add_hook_gate(&mut source.gate, &mut source.also, dropped);
            }
            self.sources.push(source);
        }
    }
}

/// The config layers Codex reads for a launch in `directory`, lowest precedence first:
/// `/etc/codex` at `system`, `$CODEX_HOME`, then each project `.codex/` folder from the project
/// root down with its trust decision. Records files that stop every session on `scan`.
fn codex_config_layers(
    scan: &mut CodexHookScan,
    directory: &Path,
    paths: &Paths,
    system: &Path,
) -> Vec<CodexLayer> {
    let home = codex_home(paths);
    let system_config = scan.read(system.join("config.toml"));
    let user = scan.read(home.join("config.toml"));
    for file in [&system_config, &user] {
        if let Err(error) = &file.table {
            scan.refuse_session(
                format!(
                    "Codex cannot parse {}, so it starts no session: {error}",
                    codex_home_display(&file.path, paths)
                ),
                "Fix the file's TOML syntax",
            );
        }
    }
    let projects = user
        .table()
        .and_then(|table| table.get("projects"))
        .and_then(toml::Value::as_table)
        .cloned();
    let project_root = codex_settings(&home).project_root(directory).to_owned();
    let checkout = codex_checkout_roots(directory);
    let mut layers = vec![
        CodexLayer {
            kind: CodexLayerKind::System,
            hooks_folder: system.to_owned(),
            hooks_config: None,
            config: system_config,
            held_back: None,
            ignored_folder: None,
        },
        CodexLayer {
            kind: CodexLayerKind::User,
            hooks_folder: home.clone(),
            hooks_config: None,
            config: user,
            held_back: None,
            ignored_folder: None,
        },
    ];
    let canonical_home = fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
    // With no saved decision, Codex suggests trusting the main checkout, else the project root.
    let suggested_key = checkout
        .as_ref()
        .map_or(project_root.as_path(), |(_, repository)| {
            repository.as_path()
        });
    for ancestor in super::ancestors_from(&project_root, directory) {
        let dot_codex = ancestor.join(".codex");
        if !dot_codex.is_dir()
            || dot_codex == home
            || fs::canonicalize(&dot_codex).ok().as_ref() == Some(&canonical_home)
        {
            continue;
        }
        // The folder's own key, then the project root's, then the main checkout's: the first
        // one saved decides, and a problem names that key.
        let decision = [Some(ancestor.as_path()), Some(project_root.as_path())]
            .into_iter()
            .chain([checkout
                .as_ref()
                .map(|(_, repository)| repository.as_path())])
            .flatten()
            .find_map(|candidate| {
                codex_saved_trust(projects.as_ref(), candidate).map(|level| (candidate, level))
            });
        let held_back = (decision.map(|(_, level)| level) != Some("trusted")).then(|| {
            let key = decision.map_or(suggested_key, |(key, _)| key);
            let shown = display_path(key, paths, Path::new("/\0"));
            let canonical = fs::canonicalize(key).unwrap_or_else(|_| key.to_owned());
            let setting = format!(
                "set trust_level = \"trusted\" under [projects.\"{}\"] in {}",
                canonical.display(),
                scan.user_config
            );
            match decision {
                Some((_, "untrusted")) => HookGate::new(
                    HookStatus::HeldBack,
                    format!("{} marks {shown} untrusted, and Codex loads project hooks only from a trusted project", scan.user_config),
                    format!("To trust it, {setting}"),
                ),
                Some((_, level)) => HookGate::new(
                    HookStatus::HeldBack,
                    format!("{} gives {shown} trust_level {level:?}, and Codex loads project hooks only from a trusted project", scan.user_config),
                    format!("To trust it, {setting}"),
                ),
                None => HookGate::new(
                    HookStatus::HeldBack,
                    format!("Codex hasn't trusted {shown}, and it loads project hooks only from a trusted project"),
                    format!("Trust the project when Codex asks, or {setting}"),
                ),
            }
        });
        // A linked worktree reads hooks from the matching folder in the main checkout.
        let hooks_folder = match &checkout {
            Some((worktree, repository)) if worktree != repository => {
                ancestor.strip_prefix(worktree).map_or_else(
                    |_| dot_codex.clone(),
                    |relative| repository.join(relative).join(".codex"),
                )
            }
            _ => dot_codex.clone(),
        };
        let config = scan.read(dot_codex.join("config.toml"));
        let hooks_config =
            (hooks_folder != dot_codex).then(|| scan.read(hooks_folder.join("config.toml")));
        // An untrusted folder's file may fail to parse: Codex disables the layer anyway.
        if held_back.is_none() {
            for file in std::iter::once(&config).chain(&hooks_config) {
                if let Err(error) = &file.table {
                    scan.refuse_session(
                        format!(
                            "Codex cannot parse {}, so it starts no session here: {error}",
                            display_path(&file.path, paths, directory)
                        ),
                        "Fix the file's TOML syntax",
                    );
                }
            }
        }
        layers.push(CodexLayer {
            kind: CodexLayerKind::Project,
            ignored_folder: (hooks_folder != dot_codex).then_some(dot_codex),
            hooks_folder,
            hooks_config,
            config,
            held_back,
        });
    }
    layers
}

/// A `[features]` flag's effective value: enabled layers in order, then a pin in
/// `requirements.toml`. Off is a gate naming the file that set it.
fn codex_feature_gate(
    layers: &[&CodexLayer],
    requirements: &CodexTomlFile,
    names: &[&str],
    paths: &Paths,
) -> Option<HookGate> {
    let name = names[0];
    let pinned = requirements
        .table()
        .and_then(|table| codex_feature(table, names))
        .map(|on| (on, &requirements.path, true));
    let configured = layers.iter().rev().find_map(|layer| {
        codex_feature(layer.config.table()?, names).map(|on| (on, &layer.config.path, false))
    });
    let (on, file, pinned) = pinned.or(configured)?;
    let file = codex_home_display(file, paths);
    (!on).then(|| {
        HookGate::new(
            HookStatus::Off,
            format!("[features] {name} = false in {file} turns Codex {name} off"),
            if pinned {
                format!("Ask whoever manages {file}")
            } else {
                format!("Remove {name} = false from [features] in {file}")
            },
        )
    })
}

/// Why the effective `[hooks]` value stops every session: each event's tables come from the
/// highest enabled layer that defines them and `[hooks.state]` merges key by key, so a broken
/// event in a lower layer is masked by a higher one.
fn codex_merged_hooks_error(layers: &[&CodexLayer]) -> Option<String> {
    let mut merged = toml::Table::new();
    for layer in layers {
        let hooks = layer
            .hooks_config
            .as_ref()
            .unwrap_or(&layer.config)
            .table()
            .and_then(|table| table.get("hooks"))
            .and_then(toml::Value::as_table);
        for (key, value) in hooks.into_iter().flatten() {
            match (key.as_str(), merged.get_mut(key), value.as_table()) {
                ("state", Some(toml::Value::Table(known)), Some(state)) => {
                    for (key, value) in state {
                        known.insert(key.clone(), value.clone());
                    }
                }
                _ => {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
    }
    CodexHookSettings::deserialize(toml::Value::Table(merged))
        .err()
        .map(|error| codex_toml_error(&error))
}

/// Managed hooks under `[hooks]` in `requirements.toml`, and why they would stop every
/// session: a required managed hook that fails to load does.
fn codex_requirement_hooks(scan: &mut CodexHookScan, requirements: &CodexTomlFile, paths: &Paths) {
    let Some(hooks) = requirements.table().and_then(|table| table.get("hooks")) else {
        return;
    };
    let mut table = hooks.as_table().cloned().unwrap_or_default();
    table.remove("managed_dir");
    table.remove("windows_managed_dir");
    let display = codex_home_display(&requirements.path, paths);
    let mut failures = Vec::new();
    let (gate, handlers) = match codex_hooks_toml(
        &toml::Value::Table(table),
        &requirements.path.display().to_string(),
        &mut failures,
    ) {
        Ok(handlers) => (None, handlers),
        Err(error) => {
            failures.push(error.clone());
            (Some(codex_dropped_gate(&display, &error)), Vec::new())
        }
    };
    if let Some(failure) = failures.first() {
        scan.refuse_session(
            format!(
                "Codex refuses to start a session when a managed hook in {display} fails to load, and one does: {failure}"
            ),
            format!("Ask whoever manages {display} to fix it"),
        );
    }
    scan.sources.push(CodexHookSource {
        path: requirements.path.clone(),
        display,
        origin: "managed".into(),
        kind: CodexLayerKind::Requirements,
        plugin: None,
        gate,
        also: Vec::new(),
        handlers,
        content: requirements.text.clone().unwrap_or_default(),
        inert: false,
    });
}

/// Each layer's `hooks.json`, then its `config.toml` `[hooks]`, and a linked worktree's own
/// hook files, which Codex never reads.
fn codex_layer_hooks(
    scan: &mut CodexHookScan,
    layers: &[CodexLayer],
    directory: &Path,
    paths: &Paths,
) {
    let mut visited = HashSet::new();
    for layer in layers {
        let origin = match layer.kind {
            CodexLayerKind::System => "system",
            CodexLayerKind::User => "user",
            _ => "project",
        };
        let source = |path: &Path, gate: Option<HookGate>, inert: bool| CodexHookSource {
            path: path.to_owned(),
            display: display_path(path, paths, directory),
            origin: origin.into(),
            kind: layer.kind,
            plugin: None,
            gate,
            also: Vec::new(),
            handlers: Vec::new(),
            content: Arc::from(""),
            inert,
        };
        if let Some(folder) = &layer.ignored_folder {
            let main = display_path(&layer.hooks_folder, paths, directory);
            let ignored = HookGate::new(
                HookStatus::NeverFires,
                format!(
                    "in a linked worktree Codex reads project hooks from the main checkout's {main}, never from this file"
                ),
                format!("Move the hook to {main} in the main checkout"),
            );
            let json = folder.join("hooks.json");
            scan.consulted.push(json.clone());
            if let Ok(text) = fs::read_to_string(&json) {
                let handlers =
                    codex_hooks_json(&text, "", None, &mut Vec::new()).unwrap_or_default();
                scan.sources.push(CodexHookSource {
                    handlers,
                    content: text.into(),
                    ..source(&json, Some(ignored.clone()), true)
                });
            }
            if let Some(hooks) = layer.config.table().and_then(|table| table.get("hooks")) {
                scan.sources.push(CodexHookSource {
                    handlers: codex_hooks_toml(hooks, "", &mut Vec::new()).unwrap_or_default(),
                    content: layer.config.text.clone().unwrap_or_default(),
                    ..source(&layer.config.path, Some(ignored), true)
                });
            }
        }
        let json = layer.hooks_folder.join("hooks.json");
        scan.consulted.push(json.clone());
        // A profile shares `$CODEX_HOME` with the user layer; Codex reads each folder once.
        if visited.insert(layer.hooks_folder.clone())
            && let Ok(text) = fs::read_to_string(&json)
        {
            let key_source = json.display().to_string();
            let source = CodexHookSource {
                content: text.as_str().into(),
                ..source(&json, layer.held_back.clone(), false)
            };
            scan.push_hooks_json(source, &text, &key_source, None);
        }
        let config = layer.hooks_config.as_ref().unwrap_or(&layer.config);
        let Some(hooks) = config.table().and_then(|table| table.get("hooks")) else {
            continue;
        };
        let display = display_path(&config.path, paths, directory);
        let (gate, handlers) = match codex_hooks_toml(
            hooks,
            &config.path.display().to_string(),
            &mut Vec::new(),
        ) {
            Ok(handlers) => (None, handlers),
            Err(error) => (
                Some(HookGate::new(
                    HookStatus::Dropped,
                    format!(
                        "Codex cannot read the [hooks] tables in {display}, so it drops every hook in them: {error}"
                    ),
                    "Fix the [hooks] tables",
                )),
                Vec::new(),
            ),
        };
        if gate.is_some() || !handlers.is_empty() {
            let mut source = CodexHookSource {
                handlers,
                content: config.text.clone().unwrap_or_default(),
                ..source(&config.path, layer.held_back.clone(), false)
            };
            if let Some(dropped) = gate {
                add_hook_gate(&mut source.gate, &mut source.also, dropped);
            }
            scan.sources.push(source);
        }
    }
}

/// Reads every hook source for a session launched in `directory`, with `/etc/codex` at
/// `system`, in Codex's order: managed requirements, each config layer, then plugins.
fn codex_hook_scan(directory: &Path, paths: &Paths, system: &Path) -> CodexHookScan {
    let user_config = codex_home_display(&codex_home(paths).join("config.toml"), paths);
    let mut scan = CodexHookScan {
        sources: Vec::new(),
        fatal: None,
        states: BTreeMap::new(),
        hooks_off: None,
        managed_only: None,
        user_config,
        consulted: Vec::new(),
    };
    let requirements = scan.read(system.join("requirements.toml"));
    let requirements_display = codex_home_display(&requirements.path, paths);
    if let Err(error) = &requirements.table {
        scan.refuse_session(
            format!("Codex cannot parse {requirements_display}, so it starts no session: {error}"),
            format!("Ask whoever manages {requirements_display} to fix it"),
        );
    }
    let layers = codex_config_layers(&mut scan, directory, paths, system);
    let enabled = layers
        .iter()
        .filter(|layer| layer.held_back.is_none())
        .collect::<Vec<_>>();
    scan.hooks_off = codex_feature_gate(&enabled, &requirements, &["hooks", "codex_hooks"], paths);
    let plugins_off = codex_feature_gate(&enabled, &requirements, &["plugins"], paths);
    scan.managed_only = requirements
        .table()
        .and_then(|table| table.get("allow_managed_hooks_only"))
        .and_then(toml::Value::as_bool)
        .filter(|only| *only)
        .map(|_| {
            HookGate::new(
                HookStatus::Off,
                format!(
                    "allow_managed_hooks_only in {requirements_display} lets Codex run only managed hooks"
                ),
                format!("Ask whoever manages {requirements_display}"),
            )
        });
    if let Some(error) = codex_merged_hooks_error(&enabled) {
        scan.refuse_session(
            format!(
                "Codex refuses to start a session: its merged [hooks] settings do not load ({error})"
            ),
            "Fix the [hooks] tables in your config.toml files",
        );
    }
    // Only the user layer's `[hooks.state]` counts; a project's is ignored.
    scan.states = layers[1]
        .config
        .table()
        .and_then(|table| table.get("hooks")?.get("state")?.as_table())
        .map(|state| {
            state
                .iter()
                .filter_map(|(key, value)| {
                    Some((
                        key.clone(),
                        CodexHookState::deserialize(value.clone()).ok()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    codex_requirement_hooks(&mut scan, &requirements, paths);
    codex_layer_hooks(&mut scan, &layers, directory, paths);
    let user_config = scan.user_config.clone();
    let plugin_hooks = codex_plugin_hooks(
        enabled.iter().filter_map(|layer| layer.config.table()),
        plugins_off.as_ref(),
        paths,
        &user_config,
        &mut scan.consulted,
    );
    for hooks in plugin_hooks {
        let source = CodexHookSource {
            path: hooks.path.clone(),
            display: display_path(&hooks.path, paths, directory),
            origin: format!("plugin {}", hooks.plugin.id),
            kind: CodexLayerKind::Plugin,
            plugin: Some(hooks.plugin.clone()),
            gate: hooks.plugin.off.clone(),
            also: Vec::new(),
            handlers: Vec::new(),
            content: hooks.content.clone(),
            inert: false,
        };
        scan.push_hooks_json(source, &hooks.hooks, &hooks.key_source, Some(&hooks.plugin));
    }
    scan
}

fn codex_dropped_gate(display: &str, error: &str) -> HookGate {
    HookGate::new(
        HookStatus::Dropped,
        format!("Codex cannot parse {display}, so it drops the whole file: {error}"),
        "Fix the file; one invalid entry drops every hook in it",
    )
}

/// A copy's gates (`add_hook_gate`): the first in Codex's order (`codex_handler_gate`), then
/// the file's other gates and the handler's own. Project trust holds a copy back before Codex
/// reads its approval, so a held-back copy also gets the gate it would meet once trusted.
fn codex_handler_gates(
    scan: &CodexHookScan,
    source: &CodexHookSource,
    handler: &CodexHookHandler,
) -> (Option<HookGate>, Vec<HookGate>) {
    let mut gate = codex_handler_gate(scan, source.gate.as_ref(), source, handler);
    let mut also = Vec::new();
    let held_back = source
        .gate
        .as_ref()
        .is_some_and(|gate| gate.status == HookStatus::HeldBack);
    let once_trusted = held_back
        .then(|| codex_handler_gate(scan, None, source, handler))
        .flatten();
    for added in source.also.iter().chain(&once_trusted).chain(&handler.gate) {
        add_hook_gate(&mut gate, &mut also, added.clone());
    }
    (gate, also)
}

/// Why Codex does not run `handler` from `source`, after its own gate: the session, the
/// file's gate (`source_gate`), the feature flag, managed-only policy, a plugin that is off,
/// `enabled = false`, then approval.
fn codex_handler_gate(
    scan: &CodexHookScan,
    source_gate: Option<&HookGate>,
    source: &CodexHookSource,
    handler: &CodexHookHandler,
) -> Option<HookGate> {
    if let Some(fatal) = &scan.fatal {
        return Some(fatal.clone());
    }
    if let Some(gate) = source_gate {
        return Some(gate.clone());
    }
    if handler
        .gate
        .as_ref()
        .is_some_and(|gate| !gate.status.runs())
    {
        return handler.gate.clone();
    }
    // Managed-only policy skips every plugin, built-in hooks included; the hooks feature flag
    // leaves built-in hooks running.
    if !source.managed()
        && let Some(only) = &scan.managed_only
    {
        return Some(only.clone());
    }
    if handler.built_in {
        return handler.gate.clone();
    }
    if let Some(off) = &scan.hooks_off {
        return Some(off.clone());
    }
    if source.managed() {
        return handler.gate.clone();
    }
    let key = handler.key.as_deref().unwrap_or_default();
    let state = scan.states.get(key);
    if state.and_then(|state| state.enabled) == Some(false) {
        return Some(HookGate::new(
            HookStatus::Off,
            "it is turned off in Codex (/hooks)",
            format!(
                "Turn it on in Codex (/hooks), or remove enabled = false under [hooks.state.\"{key}\"] in {}",
                scan.user_config
            ),
        ));
    }
    match state.and_then(|state| state.trusted_hash.as_deref()) {
        None => Some(HookGate::new(
            HookStatus::NotApproved,
            "Codex hasn't approved it, and it runs only hooks you approved",
            CODEX_REVIEW_FIX,
        )),
        Some(trusted) if Some(trusted) != handler.hash.as_deref() => Some(HookGate::new(
            HookStatus::Changed,
            "the hook changed since you approved it",
            "Review it in Codex (/hooks) to approve it again",
        )),
        Some(_) => handler.gate.clone(),
    }
}

/// Marks running copies of one command that Codex starts together for one call: every admitted
/// copy whose matcher selects the call runs, at the same time. The count is the most copies one
/// call selects, over `SessionStart`'s sources, `SessionEnd`'s reason, the names exact matchers
/// list, a name none of them lists, and each regular expression's own matches; two different
/// regular expressions are never assumed to select the same call.
fn mark_codex_repeats(copies: &mut [(HookCopy, Option<CodexMatcher>, bool)]) {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, (copy, _, is_async)) in copies.iter().enumerate() {
        if !copy.status().runs() || *is_async {
            continue;
        }
        // The command exactly as Codex runs it: whitespace inside quotes is part of the command.
        let key = format!("{}\u{0}{}", copy.event, copy.command);
        match groups.iter_mut().find(|(known, _)| *known == key) {
            Some((_, members)) => members.push(index),
            None => groups.push((key, vec![index])),
        }
    }
    for (_, members) in groups.into_iter().filter(|(_, members)| members.len() > 1) {
        let event = copies[members[0]].0.event.clone();
        let selects = |index: usize, call: &CodexCall| match (&copies[index].1, call) {
            (None | Some(CodexMatcher::All), _) => true,
            (Some(matcher), CodexCall::Input(names)) => {
                names.iter().any(|name| matcher.selects(name))
            }
            (Some(_), CodexCall::Unlisted) => false,
            (Some(CodexMatcher::Regex(regex)), CodexCall::Matching(pattern)) => {
                regex.as_str() == pattern
            }
            (Some(_), CodexCall::Matching(_)) => false,
        };
        let mut calls = Vec::new();
        if CODEX_MATCHERLESS_EVENTS.contains(&event.as_str()) {
            calls.push(CodexCall::Unlisted);
        } else if event == "SessionStart" {
            calls.extend(
                CODEX_SESSION_START_SOURCES.map(|source| CodexCall::Input(vec![source.into()])),
            );
        } else if event == "SessionEnd" {
            calls.push(CodexCall::Input(vec![CODEX_SESSION_END_REASON.into()]));
        } else {
            calls.push(CodexCall::Unlisted);
            let tool_event = CODEX_TOOL_EVENTS.contains(&event.as_str());
            // On a tool event a listed name stands for the tool it names, with every alias.
            let call_for = |name: &str| {
                let names = CODEX_TOOL_MATCHER_NAMES
                    .iter()
                    .find(|names| tool_event && names.contains(&name))
                    .map_or_else(
                        || vec![name.to_owned()],
                        |names| names.iter().map(|name| (*name).to_owned()).collect(),
                    );
                CodexCall::Input(names)
            };
            if tool_event {
                calls.extend(
                    CODEX_TOOL_MATCHER_NAMES
                        .iter()
                        .map(|names| call_for(names[0])),
                );
            }
            for &index in &members {
                match &copies[index].1 {
                    Some(CodexMatcher::Exact(names)) => {
                        calls.extend(names.iter().map(|name| call_for(name)));
                    }
                    Some(CodexMatcher::Regex(regex)) => {
                        calls.push(CodexCall::Matching(regex.as_str().to_owned()));
                    }
                    _ => {}
                }
            }
        }
        let times = calls
            .iter()
            .map(|call| {
                members
                    .iter()
                    .filter(|&&index| selects(index, call))
                    .count()
            })
            .max()
            .unwrap_or_default();
        let mut files = Vec::new();
        for &index in &members {
            if !files.contains(&copies[index].0.display) {
                files.push(copies[index].0.display.clone());
            }
        }
        let files = join_names(&files.iter().map(String::as_str).collect::<Vec<_>>());
        if times < 2 {
            let note = format!(
                "also registered on {event} with another matcher in {files}; Codex runs each copy whose matcher selects a call"
            );
            for &index in &members {
                let copy = &mut copies[index].0;
                copy.note = Some(match copy.note.take() {
                    Some(known) => format!("{note}; {known}"),
                    None => note.clone(),
                });
            }
            continue;
        }
        let gate = HookGate::new(
            HookStatus::RunsTimes(times),
            format!(
                "Codex starts every copy whose matcher selects a call, all at once, and this {event} command is registered in {files}"
            ),
            "Keep one copy of the command",
        );
        for &index in &members {
            let copy = &mut copies[index].0;
            add_hook_gate(&mut copy.gate, &mut copy.also, gate.clone());
        }
    }
}

/// A call a repeated command's copies may each select, while repeats are counted.
enum CodexCall {
    /// The names one call answers to: a tool's name and its aliases, or a source.
    Input(Vec<String>),
    /// A tool no exact matcher lists, which only a copy that selects every call takes.
    Unlisted,
    /// Whatever this regular expression selects.
    Matching(String),
}

/// Codex's hooks for a session launched in `directory`, each copy with its status, and every
/// file consulted, present or not, for the TUI watcher. Reads and parses every hook file and
/// plugin manifest, so the TUI calls it only on its reload worker.
pub(super) fn resolve_codex_hooks(directory: &Path, paths: &Paths) -> (RuntimeHooks, Vec<PathBuf>) {
    resolve_codex_hooks_with_system(directory, paths, Path::new(CODEX_SYSTEM_DIRECTORY))
}

fn resolve_codex_hooks_with_system(
    directory: &Path,
    paths: &Paths,
    system: &Path,
) -> (RuntimeHooks, Vec<PathBuf>) {
    let scan = codex_hook_scan(directory, paths, system);
    let mut copies = Vec::new();
    for source in &scan.sources {
        if source.handlers.is_empty() {
            // A file Codex drops names no hook; the row is the file.
            copies.push((
                HookCopy {
                    name: Some(source.display.clone()),
                    path: source.path.clone(),
                    display: source.display.clone(),
                    origin: source.origin.clone(),
                    event: String::new(),
                    matcher: None,
                    command: String::new(),
                    gate: scan.fatal.clone().or_else(|| source.gate.clone()),
                    also: source.also.clone(),
                    note: None,
                    inert: source.inert,
                },
                None,
                false,
            ));
        }
        for handler in &source.handlers {
            let (mut gate, mut also) = codex_handler_gates(&scan, source, handler);
            let plugin = source.plugin.as_deref();
            if let Some(vendor) = plugin.and_then(|plugin| plugin.foreign) {
                add_hook_gate(
                    &mut gate,
                    &mut also,
                    HookGate::new(
                        HookStatus::RunsForeign,
                        format!(
                            "Codex runs this {vendor} plugin's hook with CLAUDE_PLUGIN_ROOT set and no marker that it runs under Codex"
                        ),
                        format!(
                            "Set enabled = false under [plugins.\"{}\"] in {} to stop Codex running it",
                            plugin.map_or("", |plugin| plugin.id.as_str()),
                            scan.user_config
                        ),
                    ),
                );
            }
            let mut notes = handler.notes.clone();
            if handler.built_in {
                notes.push(
                    "built-in: Codex runs it without approval and leaves it out of /hooks".into(),
                );
            } else if plugin.is_some() && gate.as_ref().is_none_or(|gate| gate.status.runs()) {
                notes.push("Codex also checks the plugin's files against the approved copy each time the hook runs".into());
            }
            if let Some(note) = plugin.and_then(|plugin| plugin.note.clone()) {
                notes.push(note);
            }
            if source.managed() {
                notes.push("managed: Codex runs it without approval".into());
            } else if !handler.built_in
                && let Some(key) = &handler.key
            {
                notes.push(format!("approval key {key}"));
            }
            copies.push((
                HookCopy {
                    name: None,
                    path: source.path.clone(),
                    display: source.display.clone(),
                    origin: source.origin.clone(),
                    event: handler.event.clone(),
                    matcher: handler.matcher.clone(),
                    command: handler.command.clone(),
                    gate,
                    also,
                    note: (!notes.is_empty()).then(|| notes.join("; ")),
                    inert: source.inert,
                },
                handler
                    .effective
                    .as_ref()
                    .and_then(|matcher| match matcher {
                        CodexMatcher::All => None,
                        CodexMatcher::Exact(names) => Some(CodexMatcher::Exact(names.clone())),
                        CodexMatcher::Regex(regex) => Some(CodexMatcher::Regex(regex.clone())),
                    }),
                handler.is_async,
            ));
        }
    }
    mark_codex_repeats(&mut copies);
    let mut files: Vec<HookFile> = Vec::new();
    for source in &scan.sources {
        if !files.iter().any(|file| file.path == source.path) {
            files.push(HookFile {
                path: source.path.clone(),
                display: source.display.clone(),
                content: source.content.clone(),
            });
        }
    }
    let copies = copies.into_iter().map(|(copy, _, _)| copy).collect();
    let mut consulted = scan.consulted;
    consulted.sort();
    consulted.dedup();
    (
        RuntimeHooks::new(ContextRuntime::Codex, copies, files, paths),
        consulted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::hook_report::{HookOutcome, RuntimeHook};
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn command(command: &str) -> Map<String, Value> {
        serde_json::from_value(serde_json::json!({"type": "command", "command": command})).unwrap()
    }

    /// A hooks.json with one matcher group per `(event, matcher, command)`, in order.
    fn hooks_json(groups: &[(&str, Option<&str>, &str)]) -> String {
        let mut events: Map<String, Value> = Map::new();
        for (event, matcher, command) in groups {
            let mut group = serde_json::json!({"hooks": [{"type": "command", "command": command}]});
            if let Some(matcher) = matcher {
                group["matcher"] = (*matcher).into();
            }
            events
                .entry(event.to_string())
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .unwrap()
                .push(group);
        }
        serde_json::json!({ "hooks": events }).to_string()
    }

    /// `[hooks.state]` approving each `(key source, event, group index, matcher, command)`.
    fn approve(entries: &[(&Path, &str, usize, Option<&str>, &str)]) -> String {
        entries
            .iter()
            .map(|(source, event, group, matcher, handler)| {
                format!(
                    "[hooks.state.\"{}:{}:{group}:0\"]\ntrusted_hash = \"{}\"\n",
                    source.display(),
                    codex_event_key(event).unwrap(),
                    codex_hook_trust_hash(event, *matcher, &command(handler)).unwrap()
                )
            })
            .collect()
    }

    fn trust(directory: &Path, level: &str) -> String {
        format!(
            "[projects.\"{}\"]\ntrust_level = \"{level}\"\n",
            directory.display()
        )
    }

    fn git(directory: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.email=a@b", "-c", "user.name=a"])
            .args(arguments)
            .current_dir(directory)
            .status()
            .unwrap();
        assert!(status.success(), "git {arguments:?}");
    }

    /// The copy registering the command that ends in `label` on `event`.
    fn copy<'a>(hooks: &'a RuntimeHooks, event: &str, label: &str) -> &'a HookCopy {
        hooks
            .hooks
            .iter()
            .flat_map(|hook| &hook.copies)
            .find(|copy| copy.event == event && copy.command.ends_with(label))
            .unwrap_or_else(|| panic!("no {event} copy of {label}: {:#?}", hooks.hooks))
    }

    fn status(hooks: &RuntimeHooks, event: &str, label: &str) -> HookStatus {
        copy(hooks, event, label).status()
    }

    fn reason<'a>(hooks: &'a RuntimeHooks, event: &str, label: &str) -> &'a str {
        copy(hooks, event, label)
            .gate
            .as_ref()
            .map_or("", |gate| gate.reason.as_str())
    }

    fn hook<'a>(hooks: &'a RuntimeHooks, label: &str) -> &'a RuntimeHook {
        hooks
            .hook(label)
            .unwrap_or_else(|| panic!("no hook {label}: {:#?}", hooks.hooks))
    }

    /// Hashes `codex app-server` `hooks/list` reported as `currentHash` for Codex 0.172.0, and the
    /// three hashes the operator's own `~/.codex/config.toml` stores: a mismatch makes every
    /// approved hook `changed`.
    #[test]
    fn codex_hook_trust_hash_matches_the_hashes_codex_stores() {
        let hash = |event: &str, matcher: Option<&str>, handler: Value| {
            codex_hook_trust_hash(event, matcher, handler.as_object().unwrap()).unwrap()
        };
        use serde_json::json;
        assert_eq!(
            hash(
                "SessionStart",
                None,
                json!({"type": "command", "command": "bash '/Users/agents/.codex/herdr-agent-state.sh' session", "timeout": 10})
            ),
            "sha256:29b64c9f26c3d3c6b2d46911d1b36f1a13355c43a710cc0f842a5c5201b0b8cd"
        );
        assert_eq!(
            hash(
                "SessionStart",
                None,
                json!({"type": "command", "command": "env SWARMR_SESSION_HOOK=codex /Users/agents/.local/bin/swarmr ping", "timeout": 30})
            ),
            "sha256:2775f605333e37edb9de7a033c7e4159ff9e5ee7cbe774b0329a282f0d241153"
        );
        assert_eq!(
            hash(
                "UserPromptSubmit",
                None,
                json!({"type": "command", "command": "env SWARMR_SESSION_HOOK=codex /Users/agents/.local/bin/swarmr ping --prompt-submit", "timeout": 30})
            ),
            "sha256:04041dbea34f0e552ba1e25dc8b275593d80582dd52bb09ea24f9ad9bed39dee"
        );
        // Defaults, escapes and non-ASCII text.
        assert_eq!(
            hash(
                "SessionStart",
                None,
                json!({"type": "command", "command": "swarmr ping"})
            ),
            "sha256:8f8f3a7ed91819c0fc3b01bac6d1d2683f34bf5ff59eac537c05166db7ab4b87"
        );
        assert_eq!(
            hash(
                "SessionStart",
                None,
                json!({"type": "command", "command": "echo \"h\u{e9}llo\"\tdone"})
            ),
            "sha256:2afca10c15324f6d3c0b06c819d24b92dd2780bd6eaa703d211dea78322e5b19"
        );
        // Stop ignores its matcher, and a zero timeout becomes one second.
        assert_eq!(
            hash(
                "Stop",
                Some("ignored"),
                json!({"type": "command", "command": "guard", "timeout": 0, "async": true, "statusMessage": "Checking"})
            ),
            "sha256:389edda47ec878022736cadf2e9a1918185f8fef8df83c9947daf3c7b3df7d19"
        );
        // SessionEnd timeouts are clamped to three seconds.
        assert_eq!(
            hash(
                "SessionEnd",
                Some("other"),
                json!({"type": "command", "command": "bye", "timeout": 9})
            ),
            "sha256:53816bd6132dbbff600890ed8e965d977df37809dd718fea5d6d93e6be787d92"
        );
        assert_eq!(
            hash(
                "PreToolUse",
                Some("Bash"),
                json!({"type": "command", "command": "nah", "timeout": 5, "additionalContextLimit": 100})
            ),
            "sha256:19d83337dea36363a63752f6626279f95c5edd749afbabbc96fc691553784dca"
        );
        assert_eq!(
            hash(
                "Stop",
                None,
                json!({"type": "mcp_tool", "server": "node_repl", "tool": "turn_ended", "input": {"b": 1, "a": "x"}})
            ),
            "sha256:83a5ee3f1ff58e3441855704ef79a6420ba5a07ecbbea8831f5a4117e38d34de"
        );
    }

    /// Approval, `enabled = false`, project trust decided per `.codex` folder, a linked worktree
    /// reading the main checkout, managed hooks, and the settings that turn hooks off.
    #[test]
    fn codex_hooks_need_approval_project_trust_and_the_main_checkout() {
        let temp = TempDir::new().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let system = root.join("etc-codex");
        let paths = Paths::for_home(&home);
        let codex = home.join(".codex");
        let user_hooks = codex.join("hooks.json");
        write(
            &user_hooks,
            &hooks_json(&[
                ("SessionStart", None, "/bin/h approved"),
                ("SessionStart", None, "/bin/h disabled"),
                ("SessionStart", None, "/bin/h changed"),
                ("SessionStart", None, "/bin/h unapproved"),
            ]),
        );
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        git(&ws, &["init", "-q"]);
        git(&ws, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let main_hooks = ws.join(".codex/hooks.json");
        write(
            &main_hooks,
            &hooks_json(&[("SessionStart", None, "/bin/h main")]),
        );
        let sub_hooks = ws.join("sub/.codex/hooks.json");
        write(
            &sub_hooks,
            &hooks_json(&[
                ("SessionStart", None, "/bin/h sub"),
                (
                    "PreToolUse",
                    Some("exec_command|apply_patch"),
                    "/bin/subtool shell-and-edit",
                ),
            ]),
        );
        let wt = root.join("wt");
        git(&ws, &["worktree", "add", "-q", wt.to_str().unwrap()]);
        write(
            &wt.join(".codex/hooks.json"),
            &hooks_json(&[("SessionStart", None, "/bin/h worktree-only")]),
        );
        let state = approve(&[
            (&user_hooks, "SessionStart", 0, None, "/bin/h approved"),
            (&user_hooks, "SessionStart", 1, None, "/bin/h disabled"),
            (&user_hooks, "SessionStart", 2, None, "/bin/h approved"),
            (&main_hooks, "SessionStart", 0, None, "/bin/h main"),
            (&sub_hooks, "SessionStart", 0, None, "/bin/h sub"),
        ])
        .replace(
            ":session_start:1:0\"]\n",
            ":session_start:1:0\"]\nenabled = false\n",
        );
        let user_config = |extra: &str| {
            write(
                &codex.join("config.toml"),
                &format!(
                    "{extra}\n{}{}{state}",
                    trust(&ws, "trusted"),
                    trust(&ws.join("sub"), "untrusted")
                ),
            );
        };
        user_config("");
        write(
            &system.join("requirements.toml"),
            "[[hooks.PreToolUse]]\nmatcher = \"*\"\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"/opt/nah/bin/nah hook codex run --managed\"\n",
        );
        let resolve =
            |directory: &Path| resolve_codex_hooks_with_system(directory, &paths, &system);

        let (hooks, consulted) = resolve(&ws.join("sub"));
        assert_eq!(status(&hooks, "SessionStart", "approved"), HookStatus::Runs);
        assert_eq!(status(&hooks, "SessionStart", "disabled"), HookStatus::Off);
        assert_eq!(
            status(&hooks, "SessionStart", "changed"),
            HookStatus::Changed
        );
        assert_eq!(
            status(&hooks, "SessionStart", "unapproved"),
            HookStatus::NotApproved
        );
        // Managed hooks run without approval.
        assert_eq!(status(&hooks, "PreToolUse", "--managed"), HookStatus::Runs);
        // The trusted root's layer runs; the sub folder's own `untrusted` key wins over it.
        assert_eq!(status(&hooks, "SessionStart", "main"), HookStatus::Runs);
        assert_eq!(status(&hooks, "SessionStart", "sub"), HookStatus::HeldBack);
        // The problem names the key that decided, not the trusted root.
        let sub = copy(&hooks, "SessionStart", "sub").gate.as_ref().unwrap();
        let sub_key = format!("[projects.\"{}\"]", ws.join("sub").display());
        assert!(
            sub.reason
                .contains(&format!("{} untrusted", ws.join("sub").display()))
        );
        assert!(sub.fix.contains(&sub_key), "{}", sub.fix);
        // A held-back copy names every problem at once: trust, the approval it lacks and its
        // matcher missing Bash (mdmanager-566), so trusting the folder reveals none of them.
        let subtool = hook(&hooks, "subtool");
        assert_eq!(subtool.status(), HookStatus::HeldBack);
        let problems = subtool.problems();
        assert_eq!(
            problems
                .iter()
                .map(|problem| problem.outcome.clone())
                .collect::<Vec<_>>(),
            [
                HookOutcome::DoesNotRun,
                HookOutcome::DoesNotRun,
                HookOutcome::Misses("Bash calls".into())
            ]
        );
        assert!(
            problems[1].reason.contains("hasn't approved"),
            "{problems:#?}"
        );
        // `[hooks.state]` approvals live in config.toml, so the TUI watches it.
        assert!(consulted.contains(&codex.join("config.toml")));
        // One hook whose other copies wait for approval runs only partly, and its problems say
        // why each copy does not run.
        let h = hook(&hooks, "h");
        assert_eq!(h.status(), HookStatus::Partly);
        let problems = h.problems();
        for expected in ["changed since you approved", "hasn't approved", "untrusted"] {
            let problem = problems
                .iter()
                .find(|problem| problem.reason.contains(expected))
                .unwrap_or_else(|| panic!("no problem for {expected}: {problems:#?}"));
            assert!(matches!(problem.outcome, HookOutcome::Misses(_)));
        }

        // A linked worktree runs the main checkout's project hooks and never its own.
        let (hooks, _) = resolve(&wt);
        assert_eq!(status(&hooks, "SessionStart", "main"), HookStatus::Runs);
        let ignored = copy(&hooks, "SessionStart", "worktree-only");
        assert_eq!(ignored.status(), HookStatus::NeverFires);
        assert!(ignored.inert);

        // `[features] hooks = false` turns every hook off; pinned by requirements, the fix
        // names them.
        user_config("[features]\nhooks = false\n");
        let (hooks, _) = resolve(&ws);
        assert_eq!(status(&hooks, "SessionStart", "approved"), HookStatus::Off);
        assert_eq!(status(&hooks, "PreToolUse", "--managed"), HookStatus::Off);
        user_config("");
        let requirements = fs::read_to_string(system.join("requirements.toml")).unwrap();
        write(
            &system.join("requirements.toml"),
            &format!("allow_managed_hooks_only = true\n{requirements}"),
        );
        let (hooks, _) = resolve(&ws);
        assert_eq!(status(&hooks, "SessionStart", "approved"), HookStatus::Off);
        assert!(reason(&hooks, "SessionStart", "approved").contains("allow_managed_hooks_only"));
        assert_eq!(status(&hooks, "PreToolUse", "--managed"), HookStatus::Runs);
    }

    /// Entries Codex skips without running (silently or with a warning), files it drops, a
    /// `[hooks]` layer it drops beside one that masks it, settings that stop every session, and
    /// copies of one command Codex starts together.
    #[test]
    fn codex_hooks_report_skipped_entries_dropped_files_and_repeats() {
        let temp = TempDir::new().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let system = root.join("etc-codex");
        let paths = Paths::for_home(&home);
        let codex = home.join(".codex");
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".git")).unwrap();
        fs::write(ws.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let user_hooks = codex.join("hooks.json");
        write(
            &user_hooks,
            r#"{"hooks": {
                "Notification": [{"hooks": [{"type": "command", "command": "/bin/h unknown-event"}]}],
                "SessionStart": [
                    {"type": "command", "command": "/bin/h flat"},
                    {"matcher": "new", "hooks": [{"type": "command", "command": "/bin/h new-source"}]},
                    {"matcher": "(", "hooks": [{"type": "command", "command": "/bin/h bad-regex"}]},
                    {"hooks": [{"type": "command", "command": "/bin/dup"}]},
                    {"matcher": "startup", "hooks": [{"type": "command", "command": "/bin/dup"}]},
                    {"matcher": "resume", "hooks": [{"type": "command", "command": "/bin/dup"}]},
                    {"hooks": [{"type": "command", "command": "/bin/say 'A B'"}]},
                    {"hooks": [{"type": "command", "command": "/bin/say 'A  B'"}]},
                    {"matcher": "startup|resume|clear|compact|fork|bogus", "hooks": [{"type": "command", "command": "/bin/h source-covered"}]}
                ],
                "PermissionRequest": [
                    {"matcher": "Bash|Task", "hooks": [{"type": "command", "command": "/bin/h ask-bash-task"}]}
                ],
                "UserPromptSubmit": [{"hooks": [
                    {"type": "prompt", "prompt": "check"},
                    {"type": "command", "command": "  "},
                    {"type": "command", "command": "/bin/h if", "if": "Bash(git *)"}
                ]}],
                "PreToolUse": [
                    {"matcher": "Read|Grep", "hooks": [{"type": "command", "command": "/bin/h reads"}]},
                    {"matcher": "Bash|Read", "hooks": [{"type": "command", "command": "/bin/h bash-and-read"}]},
                    {"matcher": "Bash", "hooks": [{"type": "command", "command": "/bin/tool"}]},
                    {"matcher": "Edit", "hooks": [{"type": "command", "command": "/bin/tool"}]},
                    {"matcher": "Write", "hooks": [{"type": "command", "command": "/bin/edit"}]},
                    {"matcher": "Edit", "hooks": [{"type": "command", "command": "/bin/edit"}]},
                    {"matcher": "apply_patch", "hooks": [{"type": "command", "command": "/bin/edit"}]},
                    {"matcher": "exec_command|apply_patch", "hooks": [{"type": "command", "command": "/bin/h shell-and-edit"}]},
                    {"matcher": "Bash|bash", "hooks": [{"type": "command", "command": "/bin/h both-cases"}]}
                ]
            }}"#,
        );
        let project_hooks = ws.join(".codex/hooks.json");
        write(
            &project_hooks,
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command"}]}]}}"#,
        );
        let approvals = approve(&[
            (&user_hooks, "SessionStart", 1, Some("new"), "/bin/h new-source"),
            (&user_hooks, "SessionStart", 3, None, "/bin/dup"),
            (&user_hooks, "SessionStart", 4, Some("startup"), "/bin/dup"),
            (&user_hooks, "SessionStart", 5, Some("resume"), "/bin/dup"),
            (&user_hooks, "PreToolUse", 1, Some("Bash|Read"), "/bin/h bash-and-read"),
            (&user_hooks, "PreToolUse", 2, Some("Bash"), "/bin/tool"),
            (&user_hooks, "PreToolUse", 3, Some("Edit"), "/bin/tool"),
            (&user_hooks, "SessionStart", 6, None, "/bin/say 'A B'"),
            (&user_hooks, "SessionStart", 7, None, "/bin/say 'A  B'"),
            (&user_hooks, "SessionStart", 8, Some("startup|resume|clear|compact|fork|bogus"), "/bin/h source-covered"),
            (&user_hooks, "PermissionRequest", 0, Some("Bash|Task"), "/bin/h ask-bash-task"),
            (&user_hooks, "PreToolUse", 4, Some("Write"), "/bin/edit"),
            (&user_hooks, "PreToolUse", 5, Some("Edit"), "/bin/edit"),
            (&user_hooks, "PreToolUse", 6, Some("apply_patch"), "/bin/edit"),
            (&user_hooks, "PreToolUse", 7, Some("exec_command|apply_patch"), "/bin/h shell-and-edit"),
            (&user_hooks, "PreToolUse", 8, Some("Bash|bash"), "/bin/h both-cases"),
        ])
        // The handler that sets Claude's `if` is the third of its group.
        + &approve(&[(&user_hooks, "UserPromptSubmit", 0, None, "/bin/h if")]).replace(":0:0\"]", ":0:2\"]");
        let config = |extra: &str| {
            write(
                &codex.join("config.toml"),
                &format!("{}{approvals}{extra}", trust(&ws, "trusted")),
            );
        };
        config("");
        let resolve = || resolve_codex_hooks_with_system(&ws, &paths, &system).0;
        let hooks = resolve();
        let never = |event: &str, label: &str, reason_part: &str| {
            assert_eq!(
                status(&hooks, event, label),
                HookStatus::NeverFires,
                "{label}"
            );
            assert!(
                reason(&hooks, event, label).contains(reason_part),
                "{label}: {}",
                reason(&hooks, event, label)
            );
        };
        never(
            "Notification",
            "unknown-event",
            "does not know the Notification event",
        );
        never("SessionStart", "flat", "without a `hooks` list");
        never(
            "SessionStart",
            "new-source",
            "startup, resume, clear, compact or fork",
        );
        never("SessionStart", "bad-regex", "refuses the matcher");
        never("UserPromptSubmit", "prompt: check", "prompt hooks");
        never("UserPromptSubmit", "(no command)", "command is empty");
        never("PreToolUse", "reads", "no Codex tool reports");
        // Codex ignores Claude's `if`, so the hook runs on every call.
        assert_eq!(status(&hooks, "UserPromptSubmit", "if"), HookStatus::Runs);
        assert!(
            copy(&hooks, "UserPromptSubmit", "if")
                .note
                .as_deref()
                .unwrap()
                .contains("ignores `if`")
        );
        // A name no Codex tool reports costs a call only when it was meant for a Codex tool the
        // matcher does not select: Claude's Read has no Codex tool, and Bash is listed beside bash.
        // Subagent launches never ask for approval, so Task costs no PermissionRequest call; an
        // extra name beside the SessionStart sources costs nothing either.
        for (event, label) in [
            ("PreToolUse", "bash-and-read"),
            ("PreToolUse", "both-cases"),
            ("PermissionRequest", "ask-bash-task"),
            ("SessionStart", "source-covered"),
        ] {
            let runs = copy(&hooks, event, label);
            assert_eq!(runs.status(), HookStatus::Runs, "{label}");
            assert!(
                runs.note.as_deref().unwrap().contains("which no Codex"),
                "{label}: {:?}",
                runs.note
            );
        }
        let partly = copy(&hooks, "PreToolUse", "shell-and-edit");
        assert_eq!(partly.status(), HookStatus::Partly);
        let gate = partly.gate.as_ref().unwrap();
        assert_eq!(gate.misses.as_deref(), Some("Bash calls"));
        assert!(gate.fix.contains("exec_command → Bash"), "{}", gate.fix);
        // A fresh session's `startup` selects two copies of /bin/dup at once; Bash and Edit
        // calls never select both copies of /bin/tool.
        assert_eq!(hook(&hooks, "dup").status(), HookStatus::RunsTimes(2));
        assert_eq!(hook(&hooks, "tool").status(), HookStatus::Runs);
        assert!(
            copy(&hooks, "PreToolUse", "/bin/tool")
                .note
                .as_deref()
                .unwrap()
                .contains("another matcher")
        );
        // Codex tests every alias of a tool once per handler: one apply_patch call selects the
        // Write, Edit and apply_patch copies together.
        assert_eq!(hook(&hooks, "edit").status(), HookStatus::RunsTimes(3));
        // Spacing inside quotes makes a different command, not a repeat.
        assert_eq!(status(&hooks, "SessionStart", "'A B'"), HookStatus::Runs);
        assert_eq!(status(&hooks, "SessionStart", "'A  B'"), HookStatus::Runs);
        // One invalid handler drops its whole file; the row is the file.
        let dropped = hook(&hooks, "./.codex/hooks.json");
        assert_eq!(dropped.status(), HookStatus::Dropped);
        assert!(
            dropped.copies[0]
                .gate
                .as_ref()
                .unwrap()
                .reason
                .contains("missing field `command`")
        );

        // A `[hooks]` table that does not load drops that file's TOML hooks; a higher layer's
        // array for the same event masks the error, so Codex still starts.
        let bad = "\n[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ntype = \"command\"\n";
        config(bad);
        write(
            &ws.join(".codex/config.toml"),
            "[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ntype = \"command\"\ncommand = \"/bin/h project-toml\"\n",
        );
        let hooks = resolve();
        assert_eq!(
            hook(&hooks, "~/.codex/config.toml").status(),
            HookStatus::Dropped
        );
        assert_eq!(
            status(&hooks, "SessionStart", "project-toml"),
            HookStatus::NotApproved
        );
        // Unmasked, the same table stops every session.
        fs::remove_file(ws.join(".codex/config.toml")).unwrap();
        let hooks = resolve();
        let fatal = copy(&hooks, "SessionStart", "/bin/dup");
        assert_eq!(fatal.status(), HookStatus::Dropped);
        assert!(
            fatal
                .gate
                .as_ref()
                .unwrap()
                .reason
                .contains("refuses to start a session")
        );
        // A TOML syntax error stops every session too.
        config("\n[broken");
        assert!(
            reason(&resolve(), "SessionStart", "/bin/dup")
                .contains("cannot parse ~/.codex/config.toml")
        );
    }

    /// Plugin hooks: only configured, active plugins load, from the active version and the
    /// manifest's hook files; ordinary ones need approval, Claude-format ones run as foreign
    /// hooks, and built-in cleanup hooks run without approval even with hooks turned off.
    #[test]
    fn codex_plugin_hooks_follow_activation_and_approval() {
        let temp = TempDir::new().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let system = root.join("etc-codex");
        let paths = Paths::for_home(&home);
        let codex = home.join(".codex");
        let cache = codex.join("plugins/cache");
        let plugin =
            |marketplace: &str, name: &str, version: &str, manifest_dir: &str, manifest: &str| {
                let directory = cache.join(marketplace).join(name).join(version);
                write(&directory.join(manifest_dir).join("plugin.json"), manifest);
                directory
            };
        let approved = plugin(
            "mkt",
            "approved",
            "local",
            ".codex-plugin",
            r#"{"name": "approved"}"#,
        );
        write(
            &approved.join("hooks/hooks.json"),
            &hooks_json(&[("SessionStart", None, "${PLUGIN_ROOT}/bin/approved")]),
        );
        for name in ["off", "unapproved", "unconfigured"] {
            let directory = plugin(
                "mkt",
                name,
                "local",
                ".codex-plugin",
                &format!(r#"{{"name": "{name}"}}"#),
            );
            write(
                &directory.join("hooks/hooks.json"),
                &hooks_json(&[("SessionStart", None, &format!("/bin/{name}"))]),
            );
        }
        let claude = plugin(
            "mkt",
            "claude",
            "local",
            ".claude-plugin",
            r#"{"name": "claude"}"#,
        );
        write(
            &claude.join("hooks/hooks.json"),
            &hooks_json(&[("SessionStart", None, "${CLAUDE_PLUGIN_ROOT}/bin/claude")]),
        );
        for version in ["1.9.0", "1.10.0", "1.10.0-beta"] {
            let directory = plugin(
                "mkt",
                "versions",
                version,
                ".codex-plugin",
                r#"{"name": "versions", "hooks": "./custom.json"}"#,
            );
            write(
                &directory.join("custom.json"),
                &hooks_json(&[("SessionStart", None, &format!("/bin/v{version}"))]),
            );
            write(
                &directory.join("hooks/hooks.json"),
                &hooks_json(&[("SessionStart", None, "/bin/default-file")]),
            );
        }
        let bundled = plugin(
            "openai-bundled",
            "browser",
            "local",
            ".codex-plugin",
            r#"{"name": "browser"}"#,
        );
        write(
            &bundled.join("hooks/hooks.json"),
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "mcp_tool", "server": "node_repl", "tool": "turn_ended"}]}]}}"#,
        );
        let plugins = ["approved", "unapproved", "claude", "versions"]
            .iter()
            .map(|name| format!("[plugins.\"{name}@mkt\"]\nenabled = true\n"))
            .collect::<String>()
            + "[plugins.\"off@mkt\"]\nenabled = false\n[plugins.\"browser@openai-bundled\"]\n";
        let key = |id: &str, file: &str| PathBuf::from(format!("{id}:{file}"));
        let approvals = approve(&[
            (
                &key("approved@mkt", "hooks/hooks.json"),
                "SessionStart",
                0,
                None,
                "${PLUGIN_ROOT}/bin/approved",
            ),
            (
                &key("claude@mkt", "hooks/hooks.json"),
                "SessionStart",
                0,
                None,
                "${CLAUDE_PLUGIN_ROOT}/bin/claude",
            ),
            (
                &key("versions@mkt", "custom.json"),
                "SessionStart",
                0,
                None,
                "/bin/v1.9.0",
            ),
        ]);
        let config = |extra: &str| {
            write(
                &codex.join("config.toml"),
                &format!("{extra}\n{plugins}{approvals}"),
            )
        };
        config("");
        let resolve = || resolve_codex_hooks_with_system(&home, &paths, &system).0;
        let hooks = resolve();
        // Commands show plugin variables expanded to the active version's folder.
        let approved_copy = copy(&hooks, "SessionStart", "/bin/approved");
        assert!(
            approved_copy
                .command
                .starts_with(&approved.display().to_string())
        );
        assert_eq!(approved_copy.status(), HookStatus::Runs);
        assert_eq!(approved_copy.origin, "plugin approved@mkt");
        assert_eq!(status(&hooks, "SessionStart", "/bin/off"), HookStatus::Off);
        assert_eq!(
            status(&hooks, "SessionStart", "/bin/unapproved"),
            HookStatus::NotApproved
        );
        assert!(hooks.hooks.iter().all(|hook| hook.name != "unconfigured"));
        assert_eq!(
            status(&hooks, "SessionStart", "/bin/claude"),
            HookStatus::RunsForeign
        );
        // 1.10.0 is the highest version, above its own prerelease; its manifest points at
        // custom.json, so the copy approved for 1.9.0's command is a changed hook and
        // hooks/hooks.json is not read.
        assert_eq!(
            status(&hooks, "SessionStart", "/bin/v1.10.0"),
            HookStatus::Changed
        );
        assert!(
            hooks
                .hooks
                .iter()
                .all(|hook| !hook.name.starts_with("v1.9.0")
                    && hook.name != "v1.10.0-beta"
                    && hook.name != "default-file")
        );
        let built_in = copy(&hooks, "Stop", "mcp__node_repl__turn_ended");
        assert_eq!(built_in.status(), HookStatus::Runs);
        assert!(built_in.note.as_deref().unwrap().starts_with("built-in"));

        // With hooks off, built-in hooks still run; with plugins off, no plugin hook runs.
        config("[features]\nhooks = false\n");
        let hooks = resolve();
        assert_eq!(
            status(&hooks, "SessionStart", "/bin/approved"),
            HookStatus::Off
        );
        assert_eq!(
            status(&hooks, "Stop", "mcp__node_repl__turn_ended"),
            HookStatus::Runs
        );
        config("[features]\nplugins = false\n");
        let hooks = resolve();
        assert_eq!(
            status(&hooks, "Stop", "mcp__node_repl__turn_ended"),
            HookStatus::Off
        );
        assert!(reason(&hooks, "SessionStart", "/bin/approved").contains("plugins = false"));
        // Managed-only policy skips every plugin, built-in hooks included.
        config("");
        write(
            &system.join("requirements.toml"),
            "allow_managed_hooks_only = true\n",
        );
        let hooks = resolve();
        assert!(
            reason(&hooks, "Stop", "mcp__node_repl__turn_ended")
                .contains("allow_managed_hooks_only")
        );
    }
}
