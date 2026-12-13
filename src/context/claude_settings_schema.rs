//! Which settings values make Claude Code 2.1.337 drop a whole user, project or local settings
//! file, hooks included (a managed file loses only the value). Surveyed for mdmanager-371 by
//! setting each of the 204 top-level keys Claude's settings schema lists to fourteen sample values
//! and reading the issues Claude logged: a key that takes any value, or whose bad value Claude
//! only ignores (`hooks`, `teammateMode`, `remoteControl` and others), is not listed, nor is a key
//! Claude does not know.
//!
//! Unsupported: fields nested inside object settings other than `permissions`, `enabledPlugins`,
//! `statusLine`, `fileSuggestion`, `spinnerVerbs`, `skillOverrides` and `modelOverrides` (such as
//! `sandbox` or `worktree`), which Claude also checks; permission rule syntax, which Claude checks
//! rule by rule and skips without dropping the file.

use serde_json::{Map, Value};

use super::claude_hook_format::claude_text_list;

/// The value one settings key takes without making Claude drop the file.
#[derive(Clone, Copy, Debug)]
enum ClaudeSettingShape {
    Bool,
    NullableBool,
    Text,
    TextList,
    TextOrTextList,
    /// A whole number above 0.
    PositiveInteger,
    /// A whole number of 0 or more.
    NonNegativeInteger,
    /// A number above 0, up to 1.
    Fraction,
    /// A number from 0 to 1.
    Rate,
    OneOf(&'static [&'static str]),
    Object,
    BoolOrObject,
    TextMap,
    OneOfMap(&'static [&'static str]),
    ObjectMap,
    ObjectList,
    NullableObjectList,
    /// `{"type": "command", "command": ...}`, as `statusLine` and `fileSuggestion` take.
    CommandObject,
    SpinnerVerbs,
    Permissions,
    /// Plugin IDs mapped to true, false or a list of versions.
    EnabledPlugins,
}

use ClaudeSettingShape::{
    Bool, BoolOrObject, CommandObject, EnabledPlugins, Fraction, NonNegativeInteger, NullableBool,
    NullableObjectList, Object, ObjectList, ObjectMap, OneOf, OneOfMap, Permissions,
    PositiveInteger, Rate, SpinnerVerbs, Text, TextList, TextMap, TextOrTextList,
};

/// The top-level settings keys whose bad value drops a user, project or local file, with the value
/// each takes.
const CLAUDE_SETTING_SHAPES: &[(&str, ClaudeSettingShape)] = &[
    ("respectGitignore", Bool),
    ("wslInheritsWindowsSettings", Bool),
    ("includeCoAuthoredBy", Bool),
    ("includeGitInstructions", Bool),
    ("disableAllHooks", Bool),
    ("disableReplyCheck", Bool),
    ("workflowKeywordTriggerEnabled", Bool),
    ("bashEditDiffEnabled", Bool),
    ("respondToBashCommands", Bool),
    ("allowAllClaudeAiMcps", Bool),
    ("allowClaudeInChromeWithManagedMcp", Bool),
    ("allowNestedModelAccessUnderForceLogin", Bool),
    ("forceRemoteSettingsRefresh", Bool),
    ("spinnerTipsEnabled", Bool),
    ("clawdFileProgressEnabled", Bool),
    ("syntaxHighlightingDisabled", Bool),
    ("terminalTitleFromRename", Bool),
    ("alwaysThinkingEnabled", Bool),
    ("fastMode", Bool),
    ("promptSuggestionEnabled", Bool),
    ("emojiCompletionEnabled", Bool),
    ("awaySummaryEnabled", Bool),
    ("showClearContextOnPlanAccept", Bool),
    ("prefersReducedMotion", Bool),
    ("doneMeansMerged", Bool),
    ("totalTokensReminderAfterUserTurn", Bool),
    ("autoMemoryEnabled", Bool),
    ("autoDreamEnabled", Bool),
    ("showThinkingSummaries", Bool),
    ("verbose", Bool),
    ("autoCompactEnabled", Bool),
    ("precomputeCompactionEnabled", Bool),
    ("idleCompaction", Bool),
    ("switchModelsOnFlag", Bool),
    ("autoScrollEnabled", Bool),
    ("wheelScrollAccelerationEnabled", Bool),
    ("showTurnDuration", Bool),
    ("showMessageTimestamps", Bool),
    ("terminalProgressBarEnabled", Bool),
    ("todoFeatureEnabled", Bool),
    ("inputNeededNotifEnabled", Bool),
    ("agentPushNotifEnabled", Bool),
    ("syncClaudeAiSkills", NullableBool),
    ("syncClaudeAiPlugins", NullableBool),
    ("enforceAvailableModels", NullableBool),
    ("enableAllProjectMcpServers", NullableBool),
    ("disableClaudeAiConnectors", NullableBool),
    ("disableBundledSkills", NullableBool),
    ("disableDirectMcpSkills", NullableBool),
    ("disableAgentView", NullableBool),
    ("disableRemoteControl", NullableBool),
    ("disableWorkflows", NullableBool),
    ("disableArtifact", NullableBool),
    ("enableArtifact", NullableBool),
    ("enableWorkflows", NullableBool),
    ("disableSkillShellExecution", NullableBool),
    ("disableWindowsBashCommandSplit", NullableBool),
    ("allowManagedHooksOnly", NullableBool),
    ("allowManagedPermissionRulesOnly", NullableBool),
    ("allowManagedMcpServersOnly", NullableBool),
    ("disableLocalMcpServers", NullableBool),
    ("disableCommandPluginSources", NullableBool),
    ("disableSideloadFlags", NullableBool),
    ("skipWebFetchPreflight", NullableBool),
    ("fastModePerSessionOptIn", NullableBool),
    ("responseComparisonEnabled", NullableBool),
    ("channelsEnabled", NullableBool),
    ("skipDangerousModePermissionPrompt", NullableBool),
    ("skipWorkflowUsageWarning", NullableBool),
    ("autoContinueAtUsageLimit", NullableBool),
    ("fileCheckpointingEnabled", NullableBool),
    ("remoteControlAtStartup", NullableBool),
    ("isolatePeerMachines", NullableBool),
    ("autoUploadSessions", NullableBool),
    ("$schema", Text),
    ("apiKeyHelper", Text),
    ("proxyAuthHelper", Text),
    ("awsCredentialExport", Text),
    ("awsAuthRefresh", Text),
    ("gcpAuthRefresh", Text),
    ("processWrapper", Text),
    ("attributionProject", Text),
    ("model", Text),
    ("modelCatalogUrl", Text),
    ("modelCatalogPublicKey", Text),
    ("prUrlTemplate", Text),
    ("otelHeadersHelper", Text),
    ("outputStyle", Text),
    ("language", Text),
    ("advisorModel", Text),
    ("agent", Text),
    ("minimumVersion", Text),
    ("requiredMinimumVersion", Text),
    ("requiredMaximumVersion", Text),
    ("downloadsMirrorUrl", Text),
    ("plansDirectory", Text),
    ("timeFormat", Text),
    ("timeZone", Text),
    ("autoMemoryDirectory", Text),
    ("claudeMd", Text),
    ("pluginTrustMessage", Text),
    ("fallbackModel", TextList),
    ("availableModels", TextList),
    ("allowedHttpHookUrls", TextList),
    ("httpHookAllowedEnvVars", TextList),
    ("pluginSuggestionMarketplaces", TextList),
    ("companyAnnouncements", TextList),
    ("claudeMdExcludes", TextList),
    ("enabledMcpjsonServers", TextOrTextList),
    ("disabledMcpjsonServers", TextOrTextList),
    ("forceLoginOrgUUID", TextOrTextList),
    ("allowedAdminConsoleOrgUUIDs", TextOrTextList),
    ("cleanupPeriodDays", PositiveInteger),
    ("skillListingMaxDescChars", PositiveInteger),
    ("totalTokensReminderBudget", PositiveInteger),
    ("desktopSessionCleanupPeriodDays", NonNegativeInteger),
    ("skillListingBudgetFraction", Fraction),
    ("feedbackSurveyRate", Rate),
    (
        "workflowSizeGuideline",
        OneOf(&["unrestricted", "small", "medium", "large"]),
    ),
    ("defaultShell", OneOf(&["bash", "powershell"])),
    ("parentSettingsBehavior", OneOf(&["first-wins", "merge"])),
    ("managedSourcesBehavior", OneOf(&["first-wins", "merge"])),
    ("autoUpdatesChannel", OneOf(&["latest", "stable", "rc"])),
    ("tui", OneOf(&["default", "fullscreen"])),
    (
        "totalTokensReminder",
        OneOf(&["off", "infinite", "fixed", "countdown", "padded-countdown"]),
    ),
    ("daemonColdStart", OneOf(&["transient", "ask"])),
    ("feedbackDrafts", OneOf(&["notify", "quiet", "off"])),
    ("disableAutoMode", OneOf(&["disable"])),
    ("breakReminder", Object),
    ("quietHours", Object),
    ("env", Object),
    ("worktree", Object),
    ("sandbox", Object),
    ("remote", Object),
    ("voice", Object),
    ("remoteTools", Object),
    ("attribution", BoolOrObject),
    ("modelOverrides", TextMap),
    (
        "skillOverrides",
        OneOfMap(&["on", "name-only", "user-invocable-only", "off"]),
    ),
    ("pluginConfigs", ObjectMap),
    ("allowedChannelPlugins", ObjectList),
    ("sshConfigs", ObjectList),
    ("strictKnownMarketplaces", NullableObjectList),
    ("blockedMarketplaces", NullableObjectList),
    ("statusLine", CommandObject),
    ("fileSuggestion", CommandObject),
    ("spinnerVerbs", SpinnerVerbs),
    ("permissions", Permissions),
    ("enabledPlugins", EnabledPlugins),
];

/// The `permissions` fields whose bad value drops the file. `defaultMode` also takes the legacy
/// `manual`.
const CLAUDE_PERMISSION_SHAPES: &[(&str, ClaudeSettingShape)] = &[
    ("allow", TextList),
    ("deny", TextList),
    ("ask", TextList),
    (
        "defaultMode",
        OneOf(&[
            "acceptEdits",
            "auto",
            "bypassPermissions",
            "default",
            "dontAsk",
            "plan",
            "manual",
        ]),
    ),
    ("disableBypassPermissionsMode", OneOf(&["disable"])),
    ("disableAutoMode", OneOf(&["disable"])),
    ("blockReadsOutsideWorkingDirectories", Bool),
    ("blockFileToolReadsOutsideWorkingDirectories", Bool),
    ("blockWritesOutsideWorkingDirectories", Bool),
    ("denyInsteadOfPrompting", Bool),
    ("additionalDirectories", TextList),
];

/// The first value in a settings object that makes Claude drop a user, project or local file, as
/// `(dotted key path, the value Claude expects)`, in the file's key order.
pub(super) fn claude_settings_schema_error(
    document: &Map<String, Value>,
) -> Option<(String, String)> {
    document
        .iter()
        .find_map(|(key, value)| claude_setting_error(key, value))
}

/// Why Claude refuses `value` for the top-level settings `key`, as `(dotted key path, the value
/// Claude expects)`; `None` when Claude takes it or does not check the key.
pub(super) fn claude_setting_error(key: &str, value: &Value) -> Option<(String, String)> {
    let (_, shape) = CLAUDE_SETTING_SHAPES
        .iter()
        .find(|(known, _)| *known == key)?;
    claude_shape_error(key, *shape, value)
}

fn claude_shape_error(
    path: &str,
    shape: ClaudeSettingShape,
    value: &Value,
) -> Option<(String, String)> {
    let refuse = |expected: String| Some((path.to_owned(), expected));
    let one_of = |choices: &[&str]| {
        let quoted: Vec<String> = choices
            .iter()
            .map(|choice| format!("\"{choice}\""))
            .collect();
        format!("one of {}", quoted.join(", "))
    };
    match shape {
        Bool if !value.is_boolean() => refuse("true or false".into()),
        NullableBool if !value.is_boolean() && !value.is_null() => {
            refuse("true, false or null".into())
        }
        Text if !value.is_string() => refuse("text".into()),
        TextList if !claude_text_list(value) => refuse("a list of text".into()),
        TextOrTextList if !value.is_string() && !claude_text_list(value) => {
            refuse("text or a list of text".into())
        }
        PositiveInteger if !claude_whole_number(value).is_some_and(|number| number > 0.0) => {
            refuse("a whole number above 0".into())
        }
        NonNegativeInteger if !claude_whole_number(value).is_some_and(|number| number >= 0.0) => {
            refuse("a whole number of 0 or more".into())
        }
        Fraction
            if !value
                .as_f64()
                .is_some_and(|number| number > 0.0 && number <= 1.0) =>
        {
            refuse("a number above 0, up to 1".into())
        }
        Rate if !value
            .as_f64()
            .is_some_and(|number| (0.0..=1.0).contains(&number)) =>
        {
            refuse("a number from 0 to 1".into())
        }
        OneOf(choices) if !value.as_str().is_some_and(|text| choices.contains(&text)) => {
            refuse(one_of(choices))
        }
        Object if !value.is_object() => refuse("an object".into()),
        BoolOrObject if !value.is_boolean() && !value.is_object() => {
            refuse("true, false or an object".into())
        }
        TextMap if !claude_map_all(value, Value::is_string) => {
            refuse("an object of text values".into())
        }
        OneOfMap(choices)
            if !claude_map_all(value, |item| {
                item.as_str().is_some_and(|text| choices.contains(&text))
            }) =>
        {
            refuse(format!("an object whose values are {}", one_of(choices)))
        }
        ObjectMap if !claude_map_all(value, Value::is_object) => {
            refuse("an object of objects".into())
        }
        NullableObjectList if value.is_null() => None,
        ObjectList | NullableObjectList
            if !value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_object)) =>
        {
            refuse("a list of objects".into())
        }
        CommandObject => {
            let fields = value.as_object();
            if fields.and_then(|fields| fields.get("type")) != Some(&Value::from("command"))
                || !fields
                    .and_then(|fields| fields.get("command"))
                    .is_some_and(Value::is_string)
            {
                refuse("{\"type\": \"command\", \"command\": ...}".into())
            } else {
                None
            }
        }
        SpinnerVerbs => {
            let Some(fields) = value.as_object() else {
                return refuse("an object with mode and verbs".into());
            };
            claude_shape_error(
                &format!("{path}.mode"),
                OneOf(&["append", "replace"]),
                fields.get("mode").unwrap_or(&Value::Null),
            )
            .or_else(|| {
                claude_shape_error(
                    &format!("{path}.verbs"),
                    TextList,
                    fields.get("verbs").unwrap_or(&Value::Null),
                )
            })
        }
        Permissions => {
            let Some(fields) = value.as_object() else {
                return refuse("an object".into());
            };
            CLAUDE_PERMISSION_SHAPES.iter().find_map(|(field, shape)| {
                fields
                    .get(*field)
                    .and_then(|value| claude_shape_error(&format!("{path}.{field}"), *shape, value))
            })
        }
        EnabledPlugins => {
            let Some(plugins) = value.as_object() else {
                return refuse("an object of plugin IDs".into());
            };
            plugins.iter().find_map(|(plugin, enabled)| {
                (!enabled.is_boolean() && !claude_text_list(enabled)).then(|| {
                    (
                        format!("{path}.{plugin}"),
                        "true, false or a list of versions".to_owned(),
                    )
                })
            })
        }
        _ => None,
    }
}

/// A JSON number with no fraction, as JavaScript reads `5` and `5.0` alike.
fn claude_whole_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.fract() == 0.0)
}

fn claude_map_all(value: &Value, valid: impl Fn(&Value) -> bool) -> bool {
    value
        .as_object()
        .is_some_and(|entries| entries.values().all(&valid))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::claude_settings_schema_error;

    /// mdmanager-371: values Claude 2.1.337 dropped a user settings file for, and values it
    /// loaded the file with (or only ignored).
    #[test]
    fn claude_settings_schema_drops_what_claude_drops() {
        let error = |document: serde_json::Value| {
            claude_settings_schema_error(document.as_object().unwrap()).map(|(key, _)| key)
        };
        for (dropped, key) in [
            (json!({"cleanupPeriodDays": "x"}), "cleanupPeriodDays"),
            (json!({"cleanupPeriodDays": 0.5}), "cleanupPeriodDays"),
            (json!({"disableAllHooks": null}), "disableAllHooks"),
            (json!({"model": 5}), "model"),
            (json!({"defaultShell": "zsh"}), "defaultShell"),
            (
                json!({"enabledPlugins": {"a@b": null}}),
                "enabledPlugins.a@b",
            ),
            (
                json!({"enabledPlugins": {"a@b": "x"}}),
                "enabledPlugins.a@b",
            ),
            (
                json!({"enabledPlugins": {"a@b": [5]}}),
                "enabledPlugins.a@b",
            ),
            (
                json!({"permissions": {"allow": "Bash"}}),
                "permissions.allow",
            ),
            (
                json!({"permissions": {"defaultMode": "bogus"}}),
                "permissions.defaultMode",
            ),
            (json!({"statusLine": {}}), "statusLine"),
        ] {
            assert_eq!(error(dropped.clone()).as_deref(), Some(key), "{dropped}");
        }
        for loaded in [
            json!({"cleanupPeriodDays": 5.0, "feedbackSurveyRate": 0}),
            json!({"syncClaudeAiSkills": null, "attribution": false}),
            json!({"enabledPlugins": {"a@b": false, "c@d": ["1.0"]}}),
            json!({"permissions": {"allow": ["Bash("], "defaultMode": "manual", "fooBar": 5}}),
            json!({"env": {"A": 5, "B": null}}),
            json!({"hooks": "x", "remoteControl": "x", "teammateMode": 5, "fooBarBaz": 5}),
        ] {
            assert_eq!(error(loaded.clone()), None, "{loaded}");
        }
    }
}
