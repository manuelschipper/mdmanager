//! The Antigravity plugin inventory Context reports: for each plugin folder agy finds, how it
//! found it, whether it is on and why, its import origin, its rules with their triggers, its
//! skills and its hook names (research task mdmanager-222 §2). mdmanager never enables,
//! disables, imports or edits plugins.
//!
//! Unsupported: `agy plugin list --json` as a source (it sees only `~/.gemini/config/plugins`),
//! a plugin's agents, commands and MCP servers, and which name `config.json` keys a plugin by
//! beyond its folder name.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::antigravity::{
    AntigravityPluginScan, AntigravityTrigger, antigravity_child_directories, antigravity_home,
    antigravity_rule_trigger, is_antigravity_instruction_file,
};
use super::antigravity_hooks::{ANTIGRAVITY_HOOK_FILE, antigravity_hook_names};
use super::display_path;
use super::hook_report::RuntimeHooks;
use crate::config::Paths;

/// One plugin folder Antigravity found, as the plugin inventory reports it.
#[derive(Clone, Debug)]
pub(crate) struct AntigravityPluginReport {
    pub(crate) directory: PathBuf,
    pub(crate) display: String,
    pub(crate) name: String,
    /// How agy found it: the plugins folder that holds it, or the `plugins.json` that lists it.
    pub(crate) route: String,
    /// Why the plugin is on: by default, or turned on in `config.json`.
    pub(crate) enabled_reason: String,
    /// Why agy loads nothing from it: turned off, held back by folder trust, shadowed by a
    /// same-named plugin, outside the Git root, or not a plugin.
    pub(crate) excluded: Option<String>,
    /// `import_manifest.json`'s `source`, such as `claude-code` or `gemini-cli`, for a plugin
    /// `agy plugin import` created.
    pub(crate) import_source: Option<String>,
    pub(crate) rules: Vec<AntigravityPluginRule>,
    /// Folder names under `skills/` that hold a `SKILL.md`.
    pub(crate) skills: Vec<String>,
    /// The hook names its root `hooks.json` declares, as written there. Views name each hook as
    /// the hook grid does through `declared_hooks`.
    pub(crate) hook_names: Vec<String>,
    /// The manifest's text, empty for a folder without one.
    pub(crate) content: Arc<str>,
}

/// One hook a plugin's root `hooks.json` declares, named both ways.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AntigravityPluginHook {
    /// The key the plugin's `hooks.json` declares it under.
    pub(crate) name: String,
    /// The hook grid's label for it, or `name` when the hook report does not show the hook.
    pub(crate) label: String,
    /// The label with `name` added where it differs, such as
    /// `audit-shuttle (Antigravity: plugin-local)`: the inventory's Hooks row.
    pub(crate) listed: String,
}

/// One rule file of a plugin, with what its trigger contributes at startup.
#[derive(Clone, Debug)]
pub(crate) struct AntigravityPluginRule {
    pub(crate) display: String,
    /// The trigger, or why agy drops the file.
    pub(crate) trigger: String,
    /// Whether its body is startup text: an `always_on` rule or an `AGENTS.md`/`GEMINI.md` of a
    /// plugin that is on.
    pub(crate) startup: bool,
}

impl AntigravityPluginReport {
    /// `on` or `off`.
    pub(crate) fn status(&self) -> &'static str {
        if self.excluded.is_none() { "on" } else { "off" }
    }

    /// The hooks its root `hooks.json` declares, in file order, each labeled by the hook grid
    /// row `hooks` (Antigravity's column of the hook report) puts it in, so a hook found in the
    /// plugin inventory is found by the same name in the grid and in `status`.
    pub(crate) fn declared_hooks(
        &self,
        hooks: Option<&RuntimeHooks>,
    ) -> Vec<AntigravityPluginHook> {
        let path = self.directory.join(ANTIGRAVITY_HOOK_FILE);
        self.hook_names
            .iter()
            .map(|name| {
                let hook = hooks.and_then(|hooks| hooks.declared_hook(&path, name));
                AntigravityPluginHook {
                    name: name.clone(),
                    label: hook.map_or_else(|| name.clone(), |hook| hook.label()),
                    listed: hook
                        .map_or_else(|| name.clone(), |hook| hook.label_with_runtime_name(name)),
                }
            })
            .collect()
    }

    /// The inventory as labeled rows: how agy found it, its state and why, import origin, rules
    /// with their triggers, skills and hooks, named as `declared_hooks` names them. Context's
    /// text output and the TUI show the same rows.
    pub(crate) fn inventory_rows(
        &self,
        hooks: Option<&RuntimeHooks>,
    ) -> Vec<(&'static str, String)> {
        let mut rows = vec![
            ("Found", self.route.clone()),
            (
                "Status",
                match &self.excluded {
                    Some(reason) => format!("off · {reason}"),
                    None => format!("on · {}", self.enabled_reason),
                },
            ),
        ];
        if let Some(source) = &self.import_source {
            rows.push(("Imported", format!("from {source} by agy plugin import")));
        }
        for rule in &self.rules {
            rows.push((
                "Rule",
                format!(
                    "{} · {}{}",
                    rule.display,
                    rule.trigger,
                    if rule.startup { " · at startup" } else { "" }
                ),
            ));
        }
        if !self.skills.is_empty() {
            rows.push(("Skills", self.skills.join(", ")));
        }
        let declared = self.declared_hooks(hooks);
        if !declared.is_empty() {
            rows.push((
                "Hooks",
                declared
                    .iter()
                    .map(|hook| hook.listed.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        rows
    }
}

/// Plugin folders `agy plugin import` created under `~/.gemini/config/plugins/`, by the name it
/// recorded in `~/.gemini/config/import_manifest.json`, with the runtime each came from, such as
/// `claude-code` or `gemini-cli`.
pub(super) fn antigravity_plugin_imports(paths: &Paths) -> HashMap<String, String> {
    let manifest = antigravity_home(paths).join("config/import_manifest.json");
    let Some(value) = fs::read_to_string(manifest)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return HashMap::new();
    };
    value
        .get("imports")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|import| {
            Some((
                import.get("name")?.as_str()?.to_owned(),
                import.get("source")?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

fn antigravity_plugin_rule(path: &Path, on: bool, display: String) -> AntigravityPluginRule {
    let (trigger, startup) = match fs::read_to_string(path) {
        Err(error) => (format!("unreadable: {error}"), false),
        Ok(_) if is_antigravity_instruction_file(path) => {
            ("none needed for AGENTS.md or GEMINI.md".to_owned(), true)
        }
        Ok(content) => match antigravity_rule_trigger(&content) {
            Err(reason) => (reason, false),
            Ok((AntigravityTrigger::AlwaysOn, _)) => ("always_on".to_owned(), true),
            Ok((AntigravityTrigger::ModelDecision(_), _)) => (
                "model_decision: the prompt lists only its path and description".to_owned(),
                false,
            ),
            Ok((AntigravityTrigger::Glob(globs), _)) => {
                (format!("glob {}", globs.join(", ")), false)
            }
            Ok((AntigravityTrigger::Manual, _)) => ("manual".to_owned(), false),
        },
    };
    AntigravityPluginRule {
        display,
        trigger,
        startup: startup && on,
    }
}

/// The plugin inventory for a launch in `directory`, one row per plugin folder and route agy
/// may use, in `scan`'s order. Returns it with the import manifest it consulted.
pub(super) fn resolve_antigravity_plugins(
    directory: &Path,
    paths: &Paths,
    scan: &AntigravityPluginScan,
) -> (Vec<AntigravityPluginReport>, Vec<PathBuf>) {
    let imports = antigravity_plugin_imports(paths);
    let imported_folder = antigravity_home(paths).join("config/plugins");
    let mut considered = vec![antigravity_home(paths).join("config/import_manifest.json")];
    let display = |path: &Path| display_path(path, paths, directory);
    let plugins = scan
        .plugins
        .iter()
        .map(|(plugin, rule_files)| {
            let skills = antigravity_child_directories(&plugin.directory.join("skills"))
                .into_iter()
                .filter(|skill| skill.join("SKILL.md").is_file())
                .filter_map(|skill| Some(skill.file_name()?.to_string_lossy().into_owned()))
                .collect();
            let on = plugin.excluded.is_none();
            let hooks = plugin.directory.join(ANTIGRAVITY_HOOK_FILE);
            considered.push(hooks.clone());
            AntigravityPluginReport {
                display: display(&plugin.directory),
                name: plugin.name.clone(),
                route: plugin.route.clone(),
                enabled_reason: plugin.enabled_reason.clone(),
                excluded: plugin.excluded.clone(),
                // agy plugin import stages each plugin in ~/.gemini/config/plugins/<name>, so
                // only that folder carries the import's origin, not a same-named plugin found
                // elsewhere.
                import_source: plugin
                    .directory
                    .parent()
                    .filter(|parent| *parent == imported_folder)
                    .and_then(|_| imports.get(plugin.directory.file_name()?.to_str()?))
                    .cloned(),
                rules: rule_files
                    .iter()
                    .map(|path| antigravity_plugin_rule(path, on, display(path)))
                    .collect(),
                skills,
                hook_names: antigravity_hook_names(&hooks),
                content: plugin
                    .manifest
                    .as_ref()
                    .and_then(|manifest| fs::read_to_string(manifest).ok())
                    .unwrap_or_default()
                    .into(),
                directory: plugin.directory.clone(),
            }
        })
        .collect();
    (plugins, considered)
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

    #[test]
    fn antigravity_plugin_inventory_reports_route_state_import_rules_skills_and_hooks() {
        let temp = TempDir::new().unwrap();
        let fixture = fs::canonicalize(temp.path()).unwrap();
        let home = fixture.join("home");
        let paths = Paths::for_home(&home);
        let config = home.join(".gemini/config");
        let ws = fixture.join("ws");
        fs::create_dir_all(&ws).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&ws)
                .status()
                .unwrap()
                .success()
        );
        write(
            &home.join(".gemini/antigravity-cli/settings.json"),
            &json!({ "trustedWorkspaces": [ws] }).to_string(),
        );
        // An imported Claude plugin, turned on in config.json although its manifest says
        // disabled.
        let cplug = config.join("plugins/cplug");
        write(
            &cplug.join("plugin.json"),
            r#"{"name": "cplug", "disabled": true}"#,
        );
        write(
            &cplug.join("rules/always.md"),
            "---\ntrigger: always_on\n---\nA\n",
        );
        write(
            &cplug.join("rules/model.md"),
            "---\ntrigger: model_decision\ndescription: when\n---\nB\n",
        );
        write(&cplug.join("rules/plain.md"), "no frontmatter\n");
        write(&cplug.join("rules/AGENTS.md"), "C\n");
        write(&cplug.join("skills/csk/SKILL.md"), "---\nname: csk\n---\n");
        fs::create_dir_all(cplug.join("skills/empty")).unwrap();
        write(
            &cplug.join("hooks.json"),
            r#"{"cplug": {"PreToolUse": [{"matcher": "run_command", "hooks": [{"command": "guard"}]}]}}"#,
        );
        write(
            &config.join("config.json"),
            r#"{"plugins": {"cplug": {"enabled": true}}}"#,
        );
        write(
            &config.join("import_manifest.json"),
            r#"{"imports": [{"name": "cplug", "source": "claude-code"}, {"name": "twin", "source": "gemini-cli"}]}"#,
        );
        // A workspace plugin hides the home plugin of the same name.
        write(
            &config.join("plugins/twin/plugin.json"),
            r#"{"name": "twin"}"#,
        );
        write(
            &config.join("plugins/twin/rules/r.md"),
            "---\ntrigger: always_on\n---\nT\n",
        );
        write(
            &ws.join(".agents/plugins/twin/plugin.json"),
            r#"{"name": "twin"}"#,
        );
        // A plugin a workspace plugins.json inherits from another manifest.
        write(
            &fixture.join("shared/inherited/plugin.json"),
            r#"{"name": "inherited"}"#,
        );
        write(
            &fixture.join("shared/plugins.json"),
            &json!({ "entries": [{ "path": fixture.join("shared/inherited") }] }).to_string(),
        );
        write(
            &config.join("plugins.json"),
            &json!({ "inherits": [{ "path": fixture.join("shared/plugins.json") }] }).to_string(),
        );

        let scan = antigravity_plugin_scan(&ws, &paths);
        let (plugins, _) = resolve_antigravity_plugins(&ws, &paths, &scan);
        let plugin = |directory: &Path| {
            plugins
                .iter()
                .find(|plugin| plugin.directory == directory)
                .unwrap_or_else(|| panic!("no plugin {}", directory.display()))
        };

        let imported = plugin(&cplug);
        assert_eq!(imported.status(), "on");
        assert!(imported.enabled_reason.contains("config.json"));
        assert_eq!(imported.route, "in ~/.gemini/config/plugins");
        assert_eq!(imported.import_source.as_deref(), Some("claude-code"));
        let rules = imported
            .rules
            .iter()
            .map(|rule| {
                (
                    Path::new(&rule.display)
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap(),
                    rule.startup,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rules,
            [
                ("AGENTS.md", true),
                ("always.md", true),
                ("model.md", false),
                ("plain.md", false)
            ]
        );
        assert!(
            imported.rules[3]
                .trigger
                .contains("without a frontmatter trigger")
        );
        assert_eq!(imported.skills, ["csk"]);
        assert_eq!(imported.hook_names, ["cplug"]);
        assert!(imported.content.contains("\"disabled\": true"));

        let shadowed = plugin(&config.join("plugins/twin"));
        assert_eq!(shadowed.status(), "off");
        assert!(shadowed.excluded.as_deref().unwrap().contains("shadowed"));
        // Its always-on rule is not startup text while the plugin is off.
        assert!(!shadowed.rules[0].startup);
        assert_eq!(shadowed.import_source.as_deref(), Some("gemini-cli"));
        // The workspace plugin of the same name was never imported.
        let workspace = plugin(&ws.join(".agents/plugins/twin"));
        assert_eq!(workspace.status(), "on");
        assert_eq!(workspace.import_source, None);

        let inherited = plugin(&fixture.join("shared/inherited"));
        assert_eq!(inherited.status(), "on");
        assert!(
            inherited
                .route
                .contains("inherited by ~/.gemini/config/plugins.json")
        );
    }
}
