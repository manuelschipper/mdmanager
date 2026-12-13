//! Claude Code's hook format, read as Claude Code 2.1.337 reads it (mdmanager-338's fixtures and
//! the bundled source): its 35 case-sensitive events, its matcher classes, the five handler
//! types and the events each runs on, and which entries it refuses. Settings files, plugin hook
//! files and skill or agent frontmatter share this format; `claude_hooks.rs` and
//! `claude_plugin_hooks.rs` decide what a refused entry costs in each.
//!
//! Unsupported: evaluating a regular-expression matcher outside a small ASCII subset that
//! JavaScript and Rust read alike, tool names beyond Claude's core tools, and the value sets of
//! events other than `SessionStart` and the tool events.

use std::path::PathBuf;

use serde_json::Value;

use super::claude_matcher_regex::{ClaudeRegexSyntax, claude_regex_syntax};
use super::hook_report::{
    DeadMatcherName, DeadMatcherVerdict, HookGate, HookStatus, NO_HOOK_COMMAND,
    judge_dead_matcher_names,
};

/// Claude Code's hook events. Names are case-sensitive: `userPromptSubmit` is unknown.
pub(super) const CLAUDE_HOOK_EVENTS: [&str; 35] = [
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "Notification",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "SessionStart",
    "SessionEnd",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PreModelSwitch",
    "PostModelSwitch",
    "PermissionRequest",
    "PermissionDenied",
    "Setup",
    "TeammateIdle",
    "TaskCreated",
    "TaskCompleted",
    "Elicitation",
    "ElicitationResult",
    "ConfigChange",
    "WorktreeCreate",
    "WorktreeRemove",
    "InstructionsLoaded",
    "CwdChanged",
    "FileChanged",
    "DirectoryAdded",
    "MessageDisplay",
    "PreSkillShellCommand",
];

/// Events whose entry, when Claude cannot load it, drops the whole settings file or plugin: a
/// hook there may be what guards the permissions declared beside it.
pub(super) const CLAUDE_GUARD_EVENTS: [&str; 3] =
    ["PreToolUse", "PermissionRequest", "PreSkillShellCommand"];

/// Events whose matcher is a list of exact names when it uses only ASCII letters, digits, `_`,
/// `|`, `,`, spaces and `-` (Claude's `uun` set).
const CLAUDE_LIST_MATCHER_EVENTS: [&str; 23] = [
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
    "UserPromptExpansion",
    "SessionStart",
    "SessionEnd",
    "Setup",
    "PreCompact",
    "PostCompact",
    "PreModelSwitch",
    "PostModelSwitch",
    "Notification",
    "SubagentStart",
    "SubagentStop",
    "Elicitation",
    "ElicitationResult",
    "ConfigChange",
    "InstructionsLoaded",
    "DirectoryAdded",
    "PreSkillShellCommand",
    "Interrupt",
];

/// Events whose matcher is a list of exact names only when it uses ASCII letters, digits, `_`
/// and `|`. Every other event ignores its matcher.
const CLAUDE_NARROW_MATCHER_EVENTS: [&str; 2] = ["FileChanged", "StopFailure"];

/// Events whose matcher selects a tool by name, where `if` is evaluated.
const CLAUDE_TOOL_EVENTS: [&str; 5] = [
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
];

/// The `source` values a `SessionStart` matcher sees.
const CLAUDE_SESSION_SOURCES: [&str; 5] = ["startup", "resume", "clear", "compact", "fork"];

/// The reasons a `SessionEnd` hook's matcher is tested against.
const CLAUDE_SESSION_END_REASONS: [&str; 5] =
    ["clear", "resume", "logout", "prompt_input_exit", "other"];

/// Values a call on `event` can carry that a matcher is tested against, as far as mdmanager
/// knows them: `SessionStart` sources, `SessionEnd` reasons, and the core tools of tool events.
pub(super) fn claude_event_values(event: &str) -> &'static [&'static str] {
    match event {
        "SessionStart" => &CLAUDE_SESSION_SOURCES,
        "SessionEnd" => &CLAUDE_SESSION_END_REASONS,
        _ if CLAUDE_LIST_MATCHER_EVENTS.contains(&event) && CLAUDE_TOOL_EVENTS.contains(&event) => {
            &CLAUDE_CORE_TOOLS
        }
        _ => &[],
    }
}

/// Legacy tool names Claude maps onto current ones before comparing exact matcher names.
const CLAUDE_TOOL_ALIASES: [(&str, &str); 9] = [
    ("Task", "Agent"),
    ("KillShell", "TaskStop"),
    ("KillBash", "TaskStop"),
    ("ListPeers", "ListAgents"),
    ("Brief", "SendUserMessage"),
    ("ListMcpResources", "ListMcpResourcesTool"),
    ("ReadMcpResource", "ReadMcpResourceTool"),
    ("ReadMcpResourceDir", "ReadMcpResourceDirTool"),
    ("ProposeGoal", "SetGoal"),
];

/// Claude's core tools, whose name in another letter case never matches.
const CLAUDE_CORE_TOOLS: [&str; 14] = [
    "Agent",
    "AskUserQuestion",
    "Bash",
    "Edit",
    "ExitPlanMode",
    "Glob",
    "Grep",
    "NotebookEdit",
    "Read",
    "Skill",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
    "Write",
];

/// A field name, the type Claude expects it to have in words, and the check for that type.
pub(super) type ClaudeFieldType = (&'static str, &'static str, fn(&Value) -> bool);

/// The handler types Claude knows.
const CLAUDE_HANDLER_TYPES: [&str; 5] = ["command", "http", "mcp_tool", "prompt", "agent"];

/// Where a Claude hook source comes from: it decides the source's dedup pool and which gates
/// stop it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ClaudeHookScope {
    /// A managed settings file: `managed-settings.json` or a `managed-settings.d` drop-in.
    Managed,
    User,
    /// The launch directory's `.claude/settings.json`.
    Project,
    /// A `.claude/settings.local.json`: the launch directory's or the main checkout root's.
    Local,
    /// An installed plugin or a skills-dir plugin, by its `name@marketplace` ID.
    Plugin {
        id: String,
        root: std::path::PathBuf,
        /// Managed `enabledPlugins` turns it on, which exempts it from `disableAllHooks` and
        /// `allowManagedHooksOnly`.
        force_enabled: bool,
        /// A `.claude/skills/<name>/.claude-plugin` plugin, which a locked customization stops.
        skills_dir: bool,
    },
    /// A skill's frontmatter `hooks`, registered when the skill is invoked.
    Skill {
        name: String,
    },
    /// A subagent's frontmatter `hooks`, active while that subagent runs.
    Agent {
        name: String,
        project: bool,
    },
}

impl ClaudeHookScope {
    /// The copy's origin in the hook report.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Managed => "managed".into(),
            Self::User => "user".into(),
            Self::Project => "project".into(),
            Self::Local => "local".into(),
            Self::Plugin { id, .. } => format!("plugin {id}"),
            Self::Skill { name } => format!("skill {name}"),
            Self::Agent { name, .. } => format!("agent {name}"),
        }
    }
}

/// One file that registers Claude hooks, with why Claude runs none of them when it does not.
pub(super) struct ClaudeHookSource {
    pub(super) path: std::path::PathBuf,
    pub(super) scope: ClaudeHookScope,
    /// Why Claude runs nothing from this source: a dropped file or plugin, a plugin that is off
    /// or not installed here, or an untrusted folder for a project plugin.
    pub(super) gate: Option<HookGate>,
    pub(super) handlers: Vec<ClaudeHandler>,
    pub(super) content: std::sync::Arc<str>,
    /// Detail for every copy from this source, such as which install record a plugin loads.
    pub(super) note: Option<String>,
}

/// Whether Claude knows `event`, compared case-sensitively.
pub(super) fn claude_hook_event_known(event: &str) -> bool {
    CLAUDE_HOOK_EVENTS.contains(&event)
}

/// Whether Claude runs a `kind` handler on `event` (Claude's hooks guide, "Hook types by
/// event"). `Interrupt`, which the guide does not list, accepts every type.
fn claude_handler_type_runs_on(kind: &str, event: &str) -> bool {
    const EVERY_TYPE: [&str; 12] = [
        "PermissionDenied",
        "PostToolBatch",
        "PostToolUse",
        "PostToolUseFailure",
        "PreToolUse",
        "Stop",
        "SubagentStop",
        "TaskCompleted",
        "TaskCreated",
        "TeammateIdle",
        "UserPromptExpansion",
        "UserPromptSubmit",
    ];
    match event {
        _ if EVERY_TYPE.contains(&event) || event == "Interrupt" => true,
        "PermissionRequest" => kind != "agent",
        "SessionStart" => matches!(kind, "command" | "mcp_tool"),
        "Setup" => kind == "command",
        _ => matches!(kind, "command" | "http" | "mcp_tool"),
    }
}

/// What the TUI watches to refresh Claude's hooks: files whose content counts, present or not,
/// and folders whose existence counts, such as a plugin's install folders.
#[derive(Debug, Default)]
pub(crate) struct ClaudeHookWatch {
    pub(crate) files: Vec<PathBuf>,
    pub(crate) folders: Vec<PathBuf>,
}

/// A matcher read as Claude reads it on one event.
#[derive(Clone, Debug)]
pub(super) enum ClaudeMatcher {
    /// Absent, empty or `*`, or on an event that ignores matchers: every call.
    All,
    /// Exact, case-sensitive names, legacy tool names mapped to current ones.
    Names(Vec<String>),
    /// A JavaScript regular expression in the ASCII subset that Rust's engine reads alike.
    Regex(regex::Regex),
    /// A regular expression mdmanager does not evaluate: JavaScript and Rust may read it apart.
    Unevaluated,
    /// A regular expression JavaScript cannot compile, so its group never matches.
    Invalid,
}

impl ClaudeMatcher {
    /// Reads `matcher` on `event`: a list of exact names when it uses only the event's name
    /// characters, else an unanchored JavaScript regular expression.
    pub(super) fn parse(event: &str, matcher: Option<&str>) -> Self {
        let list = CLAUDE_LIST_MATCHER_EVENTS.contains(&event);
        if !list && !CLAUDE_NARROW_MATCHER_EVENTS.contains(&event) {
            return Self::All;
        }
        let Some(matcher) = matcher.filter(|matcher| !matcher.is_empty() && *matcher != "*") else {
            return Self::All;
        };
        let name_character = |character: char| {
            character.is_ascii_alphanumeric()
                || character == '_'
                || character == '|'
                || list && matches!(character, ',' | ' ' | '-')
        };
        if matcher.chars().all(name_character) {
            let separators: &[char] = if list { &['|', ','] } else { &['|'] };
            return Self::Names(
                matcher
                    .split(separators)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(|name| {
                        CLAUDE_TOOL_ALIASES
                            .iter()
                            .find(|(legacy, _)| *legacy == name)
                            .map_or(name, |(_, current)| current)
                            .to_owned()
                    })
                    .collect(),
            );
        }
        claude_regex_matcher(matcher)
    }

    /// Whether the matcher selects `value`, a tool name or an event's value; `None` when
    /// mdmanager does not evaluate it.
    pub(super) fn selects(&self, value: &str) -> Option<bool> {
        match self {
            Self::All => Some(true),
            Self::Names(names) => Some(names.iter().any(|name| name == value)),
            // A regular expression is also tested against the tool's legacy names.
            Self::Regex(regex) => Some(
                regex.is_match(value)
                    || CLAUDE_TOOL_ALIASES
                        .iter()
                        .any(|(legacy, current)| *current == value && regex.is_match(legacy)),
            ),
            Self::Unevaluated => None,
            Self::Invalid => Some(false),
        }
    }

    /// Whether the matcher selects any value at all: every call, or a regular expression with no
    /// `^`, `$` or `\b` that matches empty text, and so matches at the start of every value,
    /// such as `.*`.
    pub(super) fn selects_every_value(&self) -> bool {
        match self {
            Self::All => true,
            Self::Regex(regex) => {
                let pattern = regex.as_str();
                !pattern.contains(['^', '$'])
                    && !pattern.contains("\\b")
                    && !pattern.contains("\\B")
                    && regex.is_match("")
            }
            _ => false,
        }
    }

    /// Values the matcher names, to test other matchers against: its exact names, or the
    /// literal text a regular expression starts with after any `^`, such as `other` for
    /// `^other$` and `mcp__github__` for `mcp__github__.*`.
    pub(super) fn named_values(&self) -> Vec<String> {
        match self {
            Self::Names(names) => names.clone(),
            Self::Regex(regex) => {
                let pattern = regex.as_str().trim_start_matches('^');
                let literal: String = pattern
                    .chars()
                    .take_while(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | ' ')
                    })
                    .collect();
                // A quantifier after the prefix may drop its last character.
                let quantified = pattern[literal.len()..].starts_with(['*', '?', '{']);
                let literal = if quantified {
                    literal[..literal.len().saturating_sub(1)].to_owned()
                } else {
                    literal
                };
                [literal]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A regular-expression matcher: evaluated when it stays in the ASCII subset JavaScript and
/// Rust read alike, never firing when JavaScript cannot compile it, else not evaluated.
fn claude_regex_matcher(matcher: &str) -> ClaudeMatcher {
    match claude_regex_syntax(matcher) {
        ClaudeRegexSyntax::Invalid => ClaudeMatcher::Invalid,
        ClaudeRegexSyntax::JavaScriptOnly => ClaudeMatcher::Unevaluated,
        ClaudeRegexSyntax::Shared if !matcher.is_ascii() => ClaudeMatcher::Unevaluated,
        ClaudeRegexSyntax::Shared => {
            regex::Regex::new(matcher).map_or(ClaudeMatcher::Unevaluated, ClaudeMatcher::Regex)
        }
    }
}

/// One handler a Claude hook source registers for one event, as Claude reads it.
#[derive(Clone, Debug)]
pub(super) struct ClaudeHandler {
    pub(super) event: String,
    /// The group's matcher as written, `None` when absent.
    pub(super) matcher: Option<String>,
    pub(super) parsed: ClaudeMatcher,
    /// The handler's `type`, empty when it has none.
    pub(super) kind: String,
    /// What runs: the command with its `args`, an HTTP handler's URL, `mcp_tool SERVER TOOL`,
    /// or `prompt: …` / `agent: …`.
    pub(super) command: String,
    /// The hook's name where the handler names no program: an MCP server or `agent`.
    pub(super) name: Option<String>,
    /// The fields Claude compares when it runs a handler once per pool: the type, `shell`
    /// (default `bash`), command, `args` and `if` for a command; URL, MCP call or prompt for the
    /// others, each with `if`. Matcher, timeout, `async` and `statusMessage` are not part of it.
    pub(super) key: String,
    /// Why Claude never runs it, or runs it only for some calls, from the format alone.
    pub(super) gate: Option<HookGate>,
    /// Matcher names Claude never sees that cost no call, for the copy's note.
    pub(super) matcher_note: Option<String>,
    /// An HTTP handler's URL.
    pub(super) url: Option<String>,
    /// Environment variables an HTTP handler's header values reference.
    pub(super) header_variables: Vec<String>,
    /// An HTTP handler's `allowedEnvVars`.
    pub(super) allowed_env_vars: Vec<String>,
}

/// A hooks object read as Claude reads it: every handler it lists, and the first entry Claude
/// cannot load under a guard event, which costs the whole settings file or plugin.
pub(super) struct ClaudeParsedHooks {
    pub(super) handlers: Vec<ClaudeHandler>,
    pub(super) guard_error: Option<String>,
}

/// Why Claude refuses one entry: the reason and the fix.
struct ClaudeEntryError {
    reason: String,
    fix: String,
}

impl ClaudeEntryError {
    fn new(reason: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            fix: fix.into(),
        }
    }

    fn gate(&self) -> HookGate {
        HookGate::new(HookStatus::NeverFires, &self.reason, &self.fix)
    }
}

/// Reads a `hooks` object: event → matcher groups → handlers. `Err` when `hooks` is not an
/// object. An entry Claude refuses stays listed, with a `never fires` gate; under a guard event
/// it is also the returned `guard_error`.
pub(super) fn parse_claude_hooks(hooks: &Value) -> Result<ClaudeParsedHooks, String> {
    let Some(hooks) = hooks.as_object() else {
        return Err("`hooks` is not an object of events".into());
    };
    let mut parsed = ClaudeParsedHooks {
        handlers: Vec::new(),
        guard_error: None,
    };
    for (event, groups) in hooks {
        let guard = CLAUDE_GUARD_EVENTS.contains(&event.as_str());
        let refuse = |error: &ClaudeEntryError, parsed: &mut ClaudeParsedHooks| {
            if guard && parsed.guard_error.is_none() {
                parsed.guard_error = Some(format!("{event}: {}", error.reason));
            }
        };
        let event_error = if claude_hook_event_known(event) {
            groups.as_array().is_none().then(|| {
                ClaudeEntryError::new(
                    format!("Claude ignores {event}: it is not a list of matcher groups"),
                    format!("Make {event} a list of {{\"matcher\": ..., \"hooks\": [...]}} groups"),
                )
            })
        } else {
            let fix = CLAUDE_HOOK_EVENTS
                .iter()
                .find(|known| known.eq_ignore_ascii_case(event))
                .map_or_else(
                    || "Register it on one of Claude's events, such as SessionStart, UserPromptSubmit, PreToolUse or Stop".to_owned(),
                    |known| format!("Rename the event {known}"),
                );
            Some(ClaudeEntryError::new(
                format!("Claude doesn't know the {event} event; event names are case-sensitive"),
                fix,
            ))
        };
        if let Some(error) = &event_error {
            refuse(error, &mut parsed);
        }
        let groups = match groups {
            Value::Array(groups) => groups.clone(),
            other => vec![other.clone()],
        };
        for group in &groups {
            let matcher_value = group.get("matcher");
            let matcher = matcher_value.and_then(Value::as_str).map(str::to_owned);
            let group_error = if event_error.is_some() {
                None
            } else if matcher_value.is_some_and(|value| !value.is_string()) {
                Some(ClaudeEntryError::new(
                    format!("Claude ignores a {event} group whose matcher is not text"),
                    "Make the matcher a string, such as \"Bash\"",
                ))
            } else if !group.get("hooks").is_some_and(Value::is_array) {
                Some(ClaudeEntryError::new(
                    format!("Claude ignores a {event} group whose `hooks` is not a list"),
                    "Make the group's hooks a list of handlers",
                ))
            } else {
                None
            };
            if let Some(error) = &group_error {
                refuse(error, &mut parsed);
            }
            let handlers = match group.get("hooks") {
                Some(Value::Array(handlers)) => handlers.clone(),
                Some(other @ Value::Object(_)) => vec![other.clone()],
                _ => vec![group.clone()],
            };
            let parsed_matcher = ClaudeMatcher::parse(event, matcher.as_deref());
            let dead_names = claude_matcher_verdict(event, matcher.as_deref(), &parsed_matcher);
            for handler in &handlers {
                let handler_error = claude_handler_error(handler);
                if event_error.is_none()
                    && group_error.is_none()
                    && let Some(error) = &handler_error
                {
                    refuse(error, &mut parsed);
                }
                let mut read = claude_handler(handler, event, matcher.clone(), &parsed_matcher);
                read.gate = event_error
                    .as_ref()
                    .or(group_error.as_ref())
                    .or(handler_error.as_ref())
                    .map(ClaudeEntryError::gate)
                    .or_else(|| {
                        claude_handler_never_fires(&read, handler, dead_names.gate.as_ref())
                    });
                read.matcher_note = dead_names.note.clone();
                parsed.handlers.push(read);
            }
        }
    }
    Ok(parsed)
}

/// Why Claude refuses a handler's own fields, if it does.
fn claude_handler_error(handler: &Value) -> Option<ClaudeEntryError> {
    let Some(fields) = handler.as_object() else {
        return Some(ClaudeEntryError::new(
            "Claude ignores a handler that is not an object",
            "Write the handler as {\"type\": \"command\", \"command\": ...}",
        ));
    };
    let Some(kind) = fields.get("type") else {
        return Some(ClaudeEntryError::new(
            "Claude ignores a handler without a type",
            "Add \"type\": \"command\" to the handler",
        ));
    };
    let Some(kind) = kind
        .as_str()
        .filter(|kind| CLAUDE_HANDLER_TYPES.contains(kind))
    else {
        return Some(ClaudeEntryError::new(
            format!("Claude doesn't know the handler type {kind}"),
            "Use command, http, mcp_tool, prompt or agent",
        ));
    };
    let required: &[&str] = match kind {
        "command" => &["command"],
        "http" => &["url"],
        "mcp_tool" => &["server", "tool"],
        _ => &["prompt"],
    };
    // Claude takes any text here, even empty text.
    for field in required {
        if !fields.get(*field).is_some_and(Value::is_string) {
            return Some(ClaudeEntryError::new(
                format!("Claude ignores a {kind} handler without {field}"),
                format!("Give the handler a {field}"),
            ));
        }
    }
    if kind == "http" && !claude_hook_url_valid(fields["url"].as_str().unwrap_or("")) {
        return Some(ClaudeEntryError::new(
            "Claude ignores an http handler whose url is not a valid URL",
            "Give the handler a full URL, such as http://127.0.0.1:8080/hook",
        ));
    }
    let own: &[ClaudeFieldType] = match kind {
        "command" => &CLAUDE_COMMAND_HANDLER_FIELDS,
        "http" => &CLAUDE_HTTP_HANDLER_FIELDS,
        "mcp_tool" => &[("input", "an object", Value::is_object)],
        "prompt" => &[
            ("model", "text", Value::is_string),
            ("continueOnBlock", "true or false", Value::is_boolean),
        ],
        _ => &[("model", "text", Value::is_string)],
    };
    CLAUDE_HANDLER_FIELDS
        .iter()
        .chain(own)
        .find_map(|(field, expected, valid)| {
            fields.get(*field).filter(|value| !valid(value)).map(|_| {
                ClaudeEntryError::new(
                    format!("Claude ignores a handler whose {field} is not {expected}"),
                    format!("Make {field} {expected}"),
                )
            })
        })
}

/// Optional fields every handler type checks, with the value Claude expects. A field set to null
/// counts as a wrong value; Claude ignores fields it does not know.
const CLAUDE_HANDLER_FIELDS: [ClaudeFieldType; 4] = [
    ("if", "text", Value::is_string),
    ("timeout", "a number above 0", |value| {
        value.as_f64().is_some_and(|seconds| seconds > 0.0)
    }),
    ("statusMessage", "text", Value::is_string),
    ("once", "true or false", Value::is_boolean),
];

/// Optional fields of a command handler.
const CLAUDE_COMMAND_HANDLER_FIELDS: [ClaudeFieldType; 8] = [
    ("args", "a list of text", claude_text_list),
    ("shell", "bash or powershell", |value| {
        matches!(value.as_str(), Some("bash" | "powershell"))
    }),
    ("onFailure", "continue or block", claude_on_failure),
    ("async", "true or false", Value::is_boolean),
    ("asyncRewake", "true or false", Value::is_boolean),
    ("holdsTools", "true or false", Value::is_boolean),
    ("rewakeMessage", "non-empty text", claude_non_empty_text),
    ("rewakeSummary", "non-empty text", claude_non_empty_text),
];

/// Optional fields of an http handler.
const CLAUDE_HTTP_HANDLER_FIELDS: [ClaudeFieldType; 3] = [
    ("onFailure", "continue or block", claude_on_failure),
    ("headers", "an object of text values", |value| {
        value
            .as_object()
            .is_some_and(|headers| headers.values().all(Value::is_string))
    }),
    ("allowedEnvVars", "a list of text", claude_text_list),
];

/// Whether a JSON value is a list of text.
pub(super) fn claude_text_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn claude_on_failure(value: &Value) -> bool {
    matches!(value.as_str(), Some("continue" | "block"))
}

fn claude_non_empty_text(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

/// Whether an http handler's url parses as a URL in Claude: a scheme, and a host when the scheme
/// is http, https, ws, wss or ftp. A close reading of the WHATWG URL parser, not all of it.
fn claude_hook_url_valid(url: &str) -> bool {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    let mut scheme_characters = scheme.chars();
    if !scheme_characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        || !scheme_characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
    {
        return false;
    }
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss" | "ftp"
    ) {
        return true;
    }
    let authority = rest
        .trim_start_matches(['/', '\\'])
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = if host.starts_with('[') {
        host
    } else {
        host.split(':').next().unwrap_or("")
    };
    !host.is_empty() && !host.contains([' ', '<', '>', '^', '|', '%'])
}

/// Reads a handler's identity and display, whether or not Claude loads it.
fn claude_handler(
    handler: &Value,
    event: &str,
    matcher: Option<String>,
    parsed: &ClaudeMatcher,
) -> ClaudeHandler {
    let text = |field: &str| {
        handler
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let json = |field: &str| {
        handler
            .get(field)
            .filter(|value| !value.is_null())
            .map_or_else(|| "null".to_owned(), Value::to_string)
    };
    let kind = text("type");
    let condition = text("if");
    let (command, name, key) = match kind.as_str() {
        "http" => (
            text("url"),
            None,
            format!("http\u{0}{}\u{0}{condition}", text("url")),
        ),
        "mcp_tool" => (
            format!("mcp_tool {} {}", text("server"), text("tool")),
            Some(text("server")),
            format!(
                "mcp_tool\u{0}{}\u{0}{}\u{0}{}\u{0}{condition}",
                text("server"),
                text("tool"),
                json("input")
            ),
        ),
        "prompt" | "agent" => (
            format!("{kind}: {}", text("prompt")),
            (kind == "agent").then(|| "agent".to_owned()),
            format!("{kind}\u{0}{}\u{0}{condition}", text("prompt")),
        ),
        _ => {
            let args = handler
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            let command = text("command");
            let shown = std::iter::once(if command.is_empty() {
                NO_HOOK_COMMAND
            } else {
                command.as_str()
            })
            .chain(args)
            .collect::<Vec<_>>()
            .join(" ");
            let shell = handler
                .get("shell")
                .and_then(Value::as_str)
                .unwrap_or("bash");
            (
                shown,
                None,
                format!(
                    "command\u{0}{shell}\u{0}{command}\u{0}{}\u{0}{condition}",
                    json("args")
                ),
            )
        }
    };
    let header_variables = handler
        .get("headers")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|headers| headers.values())
        .filter_map(Value::as_str)
        .flat_map(claude_header_variables)
        .collect::<Vec<_>>();
    ClaudeHandler {
        event: event.to_owned(),
        matcher,
        parsed: parsed.clone(),
        command,
        name,
        key,
        gate: None,
        matcher_note: None,
        url: (kind == "http").then(|| text("url")),
        header_variables,
        allowed_env_vars: handler
            .get("allowedEnvVars")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        kind,
    }
}

/// The variables a header value interpolates: `$NAME` and `${NAME}`.
fn claude_header_variables(value: &str) -> Vec<String> {
    let mut variables = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find('$') {
        rest = &rest[start + 1..];
        let braced = rest.starts_with('{');
        let name = rest
            .trim_start_matches('{')
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
            .collect::<String>();
        if !name.is_empty() && (!braced || rest[1 + name.len()..].starts_with('}')) {
            variables.push(name);
        }
    }
    variables
}

/// Why Claude loads a handler but never runs it, or runs it only for some calls: a type the
/// event does not run, `if` off a tool event, a matcher that cannot compile or names nothing the
/// event sees, an `mcp_tool` handler on `SessionStart`, which Claude skips at launch, or
/// `dead_names`, the gate the group's matcher earns (`claude_matcher_verdict`).
fn claude_handler_never_fires(
    read: &ClaudeHandler,
    handler: &Value,
    dead_names: Option<&HookGate>,
) -> Option<HookGate> {
    let event = read.event.as_str();
    let never =
        |reason: String, fix: &str| Some(HookGate::new(HookStatus::NeverFires, reason, fix));
    if !claude_handler_type_runs_on(&read.kind, event) {
        let kinds = CLAUDE_HANDLER_TYPES
            .iter()
            .filter(|kind| claude_handler_type_runs_on(kind, event))
            .copied()
            .collect::<Vec<_>>();
        return never(
            format!(
                "Claude doesn't run {} handlers on {event}, which runs only {}",
                read.kind,
                kinds.join(", ")
            ),
            "Make it a command handler, or move it to an event that runs this type",
        );
    }
    if handler
        .get("if")
        .is_some_and(|condition| condition.is_string())
        && !CLAUDE_TOOL_EVENTS.contains(&event)
        && event != "PreSkillShellCommand"
    {
        return never(
            format!(
                "Claude evaluates `if` only on tool events, so on {event} it never runs this handler"
            ),
            "Remove `if`, or move the handler to a tool event such as PreToolUse",
        );
    }
    if let ClaudeMatcher::Invalid = read.parsed {
        return never(
            format!(
                "Claude cannot compile the matcher {:?} as a regular expression, so the group never matches",
                read.matcher.as_deref().unwrap_or_default()
            ),
            "Fix the matcher's regular expression",
        );
    }
    if event == "SessionStart" {
        let selected = CLAUDE_SESSION_SOURCES
            .iter()
            .filter(|source| read.parsed.selects(source) != Some(false))
            .copied()
            .collect::<Vec<_>>();
        // A matcher that selects no source never fires: `dead_names` carries that gate.
        if read.kind == "mcp_tool" && selected.contains(&"startup") {
            if selected.len() == 1 {
                return never(
                    "Claude skips mcp_tool handlers when a session starts, and this matcher selects only startup".into(),
                    "Make it a command handler",
                );
            }
            return Some(HookGate {
                misses: Some("session launch".into()),
                ..HookGate::new(
                    HookStatus::Partly,
                    "Claude skips mcp_tool handlers when a session starts",
                    "Make it a command handler to run at launch",
                )
            });
        }
    }
    dead_names.cloned()
}

/// What a group's matcher does with what Claude compares it against, by the shared dead-name
/// rule (`judge_dead_matcher_names`). A `SessionStart` matcher that selects none of
/// `CLAUDE_SESSION_SOURCES` never fires, and beside a selected source other names cost nothing.
/// On tool events the dead names are a core tool in another letter case, meant for that tool, or
/// an MCP server without a tool, meant for every tool of the server, which only
/// `mcp__server__.*` selects: `partly` only when the meant tool is not selected, so `Bash|bash`
/// runs.
fn claude_matcher_verdict(
    event: &str,
    matcher: Option<&str>,
    parsed: &ClaudeMatcher,
) -> DeadMatcherVerdict {
    if event == "SessionStart" {
        let reason = format!(
            "Claude's SessionStart matcher sees startup, resume, clear, compact or fork, and {:?} selects none of them",
            matcher.unwrap_or_default()
        );
        let fix = "Use those names in the matcher, or drop the matcher";
        let reachable = CLAUDE_SESSION_SOURCES
            .iter()
            .any(|source| parsed.selects(source) != Some(false));
        if !reachable {
            return DeadMatcherVerdict {
                gate: Some(HookGate::new(HookStatus::NeverFires, reason, fix)),
                note: None,
            };
        }
        let ClaudeMatcher::Names(names) = parsed else {
            return DeadMatcherVerdict::default();
        };
        let dead = names
            .iter()
            .filter(|name| !CLAUDE_SESSION_SOURCES.contains(&name.as_str()))
            .map(|name| DeadMatcherName {
                name: name.clone(),
                meant: None,
            })
            .collect::<Vec<_>>();
        return judge_dead_matcher_names(
            "Claude SessionStart source",
            &dead,
            reachable,
            |_| false,
            |_, _| (reason.clone(), fix.to_owned()),
        );
    }
    let ClaudeMatcher::Names(names) = parsed else {
        return DeadMatcherVerdict::default();
    };
    if !CLAUDE_TOOL_EVENTS.contains(&event) {
        return DeadMatcherVerdict::default();
    }
    let meant = |name: &str| {
        CLAUDE_CORE_TOOLS
            .iter()
            .find(|tool| **tool != name && tool.eq_ignore_ascii_case(name))
            .map(|tool| (*tool).to_owned())
            .or_else(|| {
                let server = name.strip_prefix("mcp__")?;
                (!server.is_empty() && !server.contains("__")).then(|| format!("mcp__{server}__.*"))
            })
    };
    let dead = names
        .iter()
        .filter_map(|name| {
            meant(name).map(|meant| DeadMatcherName {
                name: name.clone(),
                meant: Some(meant),
            })
        })
        .collect::<Vec<_>>();
    judge_dead_matcher_names(
        "Claude tool",
        &dead,
        dead.len() < names.len(),
        |tool| parsed.selects(tool) == Some(true),
        |dead, _| {
            let written = dead
                .iter()
                .map(|name| name.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let meant = dead
                .iter()
                .filter_map(|name| name.meant.as_deref())
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(
                    "Claude compares tool names exactly and case-sensitively, so {written} never matches a tool"
                ),
                format!("Write {meant} in the matcher"),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Claude's matcher classes against mdmanager-338's observed tables: on `PreToolUse` for a
    /// `Bash` call and `SessionStart` at startup.
    #[test]
    fn claude_matchers_select_what_claude_observed() {
        let bash =
            |matcher: &str| ClaudeMatcher::parse("PreToolUse", Some(matcher)).selects("Bash");
        for matched in [
            "",
            "*",
            ".*",
            "Bash",
            "Bash|Read",
            "Read, Bash",
            " Bash ",
            "^Bash$",
            "B.*",
            ".sh",
            "Bash-x|Bash",
            "Bash|",
        ] {
            assert_eq!(bash(matched), Some(true), "{matched:?}");
        }
        for unmatched in ["bash", "Ba", "ash", "BASH|bash"] {
            assert_eq!(bash(unmatched), Some(false), "{unmatched:?}");
        }
        let startup =
            |matcher: &str| ClaudeMatcher::parse("SessionStart", Some(matcher)).selects("startup");
        // mdmanager-371: SessionStart matchers Claude ran, ran not, or logged as an invalid regex.
        for matched in [
            "startup",
            "startup|resume",
            "^startup$",
            "sta.*",
            "^s.*?p$",
            "star??tup",
            "startu*?p",
            "startu+?p",
            "startu{1}p",
            "[a-z]+",
            "(?:start)up",
        ] {
            assert_eq!(startup(matched), Some(true), "{matched:?}");
        }
        for unmatched in ["Startup", "start", "sta", "new", "load", "resume"] {
            assert_eq!(startup(unmatched), Some(false), "{unmatched:?}");
        }
        for invalid in [
            "startu?*p",
            "startu{1,0}p",
            "^*startup",
            "start(up",
            "startup)",
            "startup\\",
            "[z-a]",
            "a**",
            "startu*??p",
            "startup$*",
        ] {
            assert!(
                matches!(
                    ClaudeMatcher::parse("SessionStart", Some(invalid)),
                    ClaudeMatcher::Invalid
                ),
                "{invalid:?}"
            );
        }
        // Valid in JavaScript, which reads a lone brace, `]` and `[]` its own way.
        for javascript_only in ["start{up", "startu{,2}p", "[]startup", "start]up", r"\x41"] {
            assert!(
                matches!(
                    ClaudeMatcher::parse("SessionStart", Some(javascript_only)),
                    ClaudeMatcher::Unevaluated
                ),
                "{javascript_only:?}"
            );
        }
        // A non-ASCII name is a regular expression, which mdmanager does not evaluate.
        assert_eq!(startup("é|sta"), None);
        // A legacy name selects the current tool.
        assert_eq!(
            ClaudeMatcher::parse("PreToolUse", Some("Task")).selects("Agent"),
            Some(true)
        );
        // The narrow class on FileChanged reads a comma as a regular expression.
        assert!(matches!(
            ClaudeMatcher::parse("FileChanged", Some("a.txt,b")),
            ClaudeMatcher::Regex(_)
        ));
        // Events without matcher support ignore even an invalid one.
        assert!(matches!(
            ClaudeMatcher::parse("UserPromptSubmit", Some("[")),
            ClaudeMatcher::All
        ));
        for invalid in ["[", "(Bash"] {
            assert!(matches!(
                ClaudeMatcher::parse("PreToolUse", Some(invalid)),
                ClaudeMatcher::Invalid
            ));
        }
        assert_eq!(bash(r"\w+"), Some(true));
    }

    /// Each refusal Claude applies to a handler, and which one costs the source a guard error.
    #[test]
    fn claude_hook_entries_refused_or_never_fired_carry_their_gate() {
        let parsed = parse_claude_hooks(&json!({
            "Stop": [{"hooks": [
                {"type": "command", "command": "/bin/good"},
                {"command": "/bin/untyped"},
                {"type": "bogus", "command": "/bin/bogus"},
                {"type": "command", "command": "/bin/timeout", "timeout": "x"},
                {"type": "command", "command": "/bin/zero", "timeout": 0},
                {"type": "command", "command": "/bin/sh", "shell": "sh"},
                {"type": "command", "command": "/bin/fail", "onFailure": "x"},
                {"type": "command", "command": "/bin/if", "if": "Bash(ls *)"},
                {"type": "http", "url": "http://127.0.0.1/stop"},
                {"type": "http", "url": "http://127.0.0.1/header", "headers": {"a": 5}},
                {"type": "http", "url": "http://"}
            ]}, {"matcher": null, "hooks": [{"type": "command", "command": "/bin/null"}]}],
            "userPromptSubmit": [{"hooks": [{"type": "command", "command": "/bin/case"}]}],
            "SessionStart": [
                {"matcher": "new|load", "hooks": [{"type": "command", "command": "/bin/grok"}]},
                {"hooks": [{"type": "http", "url": "http://127.0.0.1/ss"}]},
                {"matcher": "startup|resume", "hooks": [{"type": "mcp_tool", "server": "s", "tool": "t"}]},
                {"matcher": "startup|resume|clear|compact|fork|bogus", "hooks": [{"type": "command", "command": "/bin/source-covered"}]}
            ],
            "PostToolUse": [
                {"matcher": "[", "hooks": [{"type": "command", "command": "/bin/regex"}]},
                {"matcher": "bash|Read", "hooks": [{"type": "command", "command": "/bin/case-tool"}]},
                {"matcher": "bash", "hooks": [{"type": "command", "command": "/bin/case-only"}]},
                {"matcher": "Bash|bash", "hooks": [{"type": "command", "command": "/bin/case-covered"}]}
            ]
        }))
        .unwrap();
        assert!(parsed.guard_error.is_none());
        let status = |command: &str| {
            parsed
                .handlers
                .iter()
                .find(|handler| handler.command == command)
                .unwrap_or_else(|| panic!("{command}"))
                .gate
                .as_ref()
                .map(|gate| gate.status)
        };
        assert_eq!(status("/bin/good"), None);
        for never in [
            "/bin/untyped",
            "/bin/bogus",
            "/bin/timeout",
            "/bin/zero",
            "/bin/sh",
            "/bin/fail",
            "http://127.0.0.1/header",
            "http://",
            "/bin/null",
            "/bin/if",
            "/bin/case",
            "/bin/grok",
            "http://127.0.0.1/ss",
            "/bin/regex",
            "/bin/case-only",
        ] {
            assert_eq!(status(never), Some(HookStatus::NeverFires), "{never}");
        }
        assert_eq!(status("http://127.0.0.1/stop"), None);
        assert_eq!(status("mcp_tool s t"), Some(HookStatus::Partly));
        // A wrong-case name misses its tool's calls only when the right case is not listed too;
        // otherwise it is a note on the copy.
        let handler = |command: &str| {
            parsed
                .handlers
                .iter()
                .find(|handler| handler.command == command)
                .unwrap()
        };
        let case_tool = handler("/bin/case-tool").gate.as_ref().unwrap();
        assert_eq!(case_tool.status, HookStatus::Partly);
        assert_eq!(case_tool.misses.as_deref(), Some("Bash calls"));
        assert!(case_tool.fix.contains("Bash"), "{}", case_tool.fix);
        assert_eq!(status("/bin/case-covered"), None);
        // A name no SessionStart source answers to, beside the sources, is a note too.
        assert_eq!(status("/bin/source-covered"), None);
        assert!(
            handler("/bin/source-covered")
                .matcher_note
                .as_deref()
                .is_some_and(|note| note.contains("bogus")),
            "{:?}",
            handler("/bin/source-covered").matcher_note
        );
        assert!(
            handler("/bin/case-covered")
                .matcher_note
                .as_deref()
                .is_some_and(|note| note.contains("bash")),
            "{:?}",
            handler("/bin/case-covered").matcher_note
        );

        // The same refusal under a guard event is a guard error; an invalid regex is not, and
        // neither is an empty command, which Claude loads.
        for refused in [
            json!({"matcher": 5, "hooks": [{"type": "command", "command": "/bin/five"}]}),
            json!({"matcher": null, "hooks": [{"type": "command", "command": "/bin/null"}]}),
            json!({"hooks": [{"type": "command", "command": "/bin/zsh", "shell": "zsh"}]}),
            json!({"hooks": [{"type": "command", "command": "/bin/neg", "timeout": -1}]}),
            json!({"hooks": [{"type": "http", "url": "http://x/h", "headers": {"a": 5}}]}),
        ] {
            let guarded = parse_claude_hooks(&json!({"PreToolUse": [
                {"matcher": "[", "hooks": [{"type": "command", "command": "/bin/regex"}]},
                {"hooks": [{"type": "command", "command": ""}]},
                refused
            ]}))
            .unwrap();
            assert!(
                guarded
                    .guard_error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("PreToolUse: ")),
                "{:?}",
                guarded.guard_error
            );
        }
        let loaded = parse_claude_hooks(&json!({"PreToolUse": [
            {"matcher": "[", "hooks": [{"type": "command", "command": "/bin/regex"}]},
            {"hooks": [{"type": "command", "command": "", "timeout": 0.5, "shell": "bash"}]}
        ]}))
        .unwrap();
        assert!(loaded.guard_error.is_none(), "{:?}", loaded.guard_error);
        assert!(parse_claude_hooks(&json!([])).is_err());
    }
}
