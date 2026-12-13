//! Claude Code's plugin hooks, modeled on Claude Code 2.1.337 (mdmanager-338 §1.2 and §3.4):
//! which plugins `enabledPlugins` turns on, which install record in `installed_plugins.json`
//! supplies an installed plugin's files, where a `directory` marketplace's plugin loads from,
//! skills-dir plugins under `.claude/skills/<name>/.claude-plugin`, and how much a defect in a
//! plugin's hook files or manifest costs. `claude_hooks.rs` applies the session-wide gates.
//!
//! Unsupported: `--plugin-dir` and `CLAUDE_CODE_PLUGIN_DIRS`, synced plugins, `--add-dir`
//! `enabledPlugins`, install records with `copyHash` (marked in the copy's note), Windows path
//! spellings, plugin hooks modules, which of two enabled plugins with one name registers its
//! hooks, and skills-dir plugins in folders above the launch directory.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::claude_hook_format::{
    ClaudeHookScope, ClaudeHookSource, ClaudeHookWatch, claude_hook_event_known, parse_claude_hooks,
};
use super::display_path;
use super::hook_report::{HookGate, HookStatus};
use crate::config::Paths;

/// What decides which plugins a session loads: the merged `enabledPlugins` and the folder's
/// trust.
pub(super) struct ClaudePluginInputs<'a> {
    pub(super) directory: &'a Path,
    pub(super) paths: &'a Paths,
    /// `CLAUDE_CONFIG_DIR`, or `~/.claude`.
    pub(super) config_dir: &'a Path,
    /// `enabledPlugins` merged user < project < local < managed: each ID with its value and the
    /// settings file that decides it.
    pub(super) enabled: &'a BTreeMap<String, (bool, String)>,
    /// The scopes (`user`, `project`, `local`, `managed`) whose settings set each ID to `true`.
    pub(super) enabling_scopes: &'a BTreeMap<String, Vec<&'static str>>,
    /// IDs managed `enabledPlugins` turns on.
    pub(super) force_enabled: &'a HashSet<String>,
    /// Why a project skills-dir plugin does not load, when the folder is not trusted.
    pub(super) untrusted: Option<&'a HookGate>,
}

/// The plugin hook sources a session uses, and every file and install folder consulted to find
/// them, for the TUI watcher: installed plugins `enabledPlugins` names, then skills-dir plugins.
pub(super) fn claude_plugin_hook_sources(
    inputs: &ClaudePluginInputs,
) -> (Vec<ClaudeHookSource>, ClaudeHookWatch) {
    let plugins_dir = inputs.config_dir.join("plugins");
    let installed_path = plugins_dir.join("installed_plugins.json");
    let marketplaces_path = plugins_dir.join("known_marketplaces.json");
    let mut consulted = vec![installed_path.clone(), marketplaces_path.clone()];
    // Whether each install record's folder exists decides which record Claude loads.
    let mut install_folders = Vec::new();
    let read_json = |path: &Path| {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    };
    let installed = read_json(&installed_path);
    let marketplaces = read_json(&marketplaces_path);
    let canonical = fs::canonicalize(inputs.directory).unwrap_or_else(|_| inputs.directory.into());
    let checkout = main_checkout_root(&canonical);
    let mut sources = Vec::new();
    let mut loaded_names = HashSet::new();
    for (id, (on, decided_by)) in inputs.enabled {
        let Some((name, marketplace)) = id.rsplit_once('@') else {
            continue;
        };
        if marketplace == "skills-dir" {
            continue;
        }
        let records = installed
            .as_ref()
            .and_then(|installed| installed.get("plugins")?.get(id)?.as_array())
            .cloned()
            .unwrap_or_default();
        install_folders.extend(records.iter().filter_map(|record| {
            record
                .get("installPath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
        }));
        let folder = |record: &Value| {
            record
                .get("installPath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|path| path.is_dir())
        };
        let applies = |record: &Value| {
            let scope = record.get("scope").and_then(Value::as_str).unwrap_or("");
            if matches!(scope, "user" | "managed") {
                return true;
            }
            let Some(project) = record.get("projectPath").and_then(Value::as_str) else {
                return false;
            };
            let project = fs::canonicalize(project).unwrap_or_else(|_| project.into());
            project == canonical || checkout.is_some() && main_checkout_root(&project) == checkout
        };
        // Claude loads the first record that applies here and whose files exist.
        let selected = records
            .iter()
            .find(|record| applies(record) && folder(record).is_some());
        let mut gate = None;
        let mut note = None;
        let record = match selected {
            Some(record) => Some(record),
            None => {
                let scopes = inputs.enabling_scopes.get(id).cloned().unwrap_or_default();
                let scope_has_record = |scope: &str| {
                    records
                        .iter()
                        .any(|record| record.get("scope").and_then(Value::as_str) == Some(scope))
                };
                let added = scopes.iter().any(|scope| !scope_has_record(scope));
                gate = Some(if added {
                    HookGate::new(
                        HookStatus::HeldBack,
                        format!(
                            "{decided_by} turns on the {id} plugin, but no install record applies to this folder; Claude adds one when it starts, so its hooks run from the launch after"
                        ),
                        format!("Start Claude here once, or run claude plugin install {id}"),
                    )
                } else {
                    HookGate::new(
                        HookStatus::HeldBack,
                        format!(
                            "{decided_by} turns on the {id} plugin, but it isn't installed for this folder"
                        ),
                        format!("Run claude plugin install {id} --scope project here"),
                    )
                });
                records.iter().find(|record| folder(record).is_some())
            }
        };
        if !on {
            gate = Some(HookGate::new(
                HookStatus::Off,
                format!("enabledPlugins in {decided_by} turns the {id} plugin off"),
                format!("Set \"{id}\": true under enabledPlugins in {decided_by}"),
            ));
        }
        let Some(record) = record else {
            // No copy of the plugin's files to read: the plugin is the row.
            if gate.is_some() {
                sources.push(ClaudeHookSource {
                    path: installed_path.clone(),
                    scope: plugin_scope(id, &installed_path, inputs, false),
                    gate,
                    handlers: Vec::new(),
                    content: Arc::from(""),
                    note: None,
                });
            }
            continue;
        };
        let install_path = folder(record).unwrap_or_default();
        let copy_hash = record.get("copyHash").is_some();
        let root = if copy_hash {
            None
        } else {
            directory_marketplace_root(marketplaces.as_ref(), marketplace, name, &mut consulted)
        }
        .unwrap_or(install_path);
        if copy_hash {
            note = Some(
                "its install record has a copyHash, so Claude may load another copy of its files"
                    .to_owned(),
            );
        }
        if *on && gate.is_none() {
            loaded_names.insert(name.to_owned());
        }
        sources.extend(plugin_hook_sources(
            &root,
            plugin_scope(id, &root, inputs, false),
            gate,
            note,
            inputs,
            &mut consulted,
        ));
    }
    sources.extend(skills_dir_plugin_sources(
        inputs,
        &loaded_names,
        &mut consulted,
    ));
    (
        sources,
        ClaudeHookWatch {
            files: consulted,
            folders: install_folders,
        },
    )
}

fn plugin_scope(
    id: &str,
    root: &Path,
    inputs: &ClaudePluginInputs,
    skills_dir: bool,
) -> ClaudeHookScope {
    ClaudeHookScope::Plugin {
        id: id.to_owned(),
        root: root.to_owned(),
        force_enabled: inputs.force_enabled.contains(id),
        skills_dir,
    }
}

/// The main checkout root of the repository holding `path`, if any.
fn main_checkout_root(path: &Path) -> Option<PathBuf> {
    let root = crate::git_worktree::worktree_root(path).ok()?;
    crate::git_worktree::main_worktree(&root).ok()
}

/// Where a `directory` marketplace's plugin loads from: Claude reads it in place, at the
/// marketplace folder joined with the plugin's `source` in `.claude-plugin/marketplace.json`.
/// `None` for other marketplaces, which load from the install record's `installPath`.
fn directory_marketplace_root(
    marketplaces: Option<&Value>,
    marketplace: &str,
    name: &str,
    consulted: &mut Vec<PathBuf>,
) -> Option<PathBuf> {
    let source = marketplaces?.get(marketplace)?.get("source")?;
    if source.get("source").and_then(Value::as_str) != Some("directory") {
        return None;
    }
    let folder = PathBuf::from(source.get("path")?.as_str()?);
    let manifest = folder.join(".claude-plugin/marketplace.json");
    consulted.push(manifest.clone());
    let manifest = serde_json::from_str::<Value>(&fs::read_to_string(&manifest).ok()?).ok()?;
    let entry = manifest
        .get("plugins")?
        .as_array()?
        .iter()
        .find(|plugin| plugin.get("name").and_then(Value::as_str) == Some(name))?;
    let relative = entry.get("source")?.as_str()?;
    let root = folder.join(relative);
    Some(fs::canonicalize(&root).unwrap_or(root))
}

/// A plugin's hook sources: `hooks/hooks.json`, then each file or inline object its
/// `plugin.json` names under `hooks`. A defect that Claude refuses for the whole plugin, such as
/// a broken manifest or an unloadable guard-event entry, drops every source.
fn plugin_hook_sources(
    root: &Path,
    scope: ClaudeHookScope,
    gate: Option<HookGate>,
    note: Option<String>,
    inputs: &ClaudePluginInputs,
    consulted: &mut Vec<PathBuf>,
) -> Vec<ClaudeHookSource> {
    let ClaudeHookScope::Plugin { id, .. } = &scope else {
        return Vec::new();
    };
    let id = id.clone();
    let display = |path: &Path| display_path(path, inputs.paths, inputs.directory);
    let manifest_path = root.join(".claude-plugin/plugin.json");
    let standard = root.join("hooks/hooks.json");
    consulted.extend([manifest_path.clone(), standard.clone()]);
    let mut sources = Vec::new();
    let mut plugin_drop: Option<String> = None;
    let source = |path: PathBuf, content: String| ClaudeHookSource {
        path,
        scope: scope.clone(),
        gate: gate.clone(),
        handlers: Vec::new(),
        content: content.into(),
        note: note.clone(),
    };
    // Hook files and inline objects, in Claude's order.
    let mut entries: Vec<(PathBuf, Option<Value>)> = vec![(standard.clone(), None)];
    if let Ok(text) = fs::read_to_string(&manifest_path) {
        match serde_json::from_str::<Value>(&text) {
            Err(error) => {
                plugin_drop = Some(format!(
                    "Claude refuses the {id} plugin: its plugin.json is not valid JSON ({error})"
                ));
            }
            Ok(manifest) => {
                let text_field = |field: &str| {
                    manifest
                        .get(field)
                        .is_some_and(|value| !value.is_string() && !value.is_null())
                };
                if let Some(field) = ["name", "version"]
                    .into_iter()
                    .find(|field| text_field(field))
                {
                    plugin_drop = Some(format!(
                        "Claude refuses the {id} plugin: its plugin.json's {field} is not text"
                    ));
                }
                let named = match manifest.get("hooks") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(items)) => items.clone(),
                    Some(other) => vec![other.clone()],
                };
                for item in named {
                    match item {
                        Value::String(relative) => {
                            let path = root.join(&relative);
                            if path != standard && !entries.iter().any(|(known, _)| *known == path)
                            {
                                consulted.push(path.clone());
                                entries.push((path, None));
                            }
                        }
                        Value::Object(_) => entries.push((manifest_path.clone(), Some(item))),
                        _ => {
                            plugin_drop = Some(format!(
                                "Claude refuses the {id} plugin: its plugin.json's hooks is not a path or an object"
                            ));
                        }
                    }
                }
            }
        }
        if plugin_drop.is_some() {
            sources.push(source(manifest_path.clone(), text));
        }
    }
    let manifest_text = fs::read_to_string(&manifest_path).unwrap_or_default();
    if plugin_drop.is_none() {
        for (path, inline) in entries {
            let inline_source = inline.is_some();
            let (text, document) = match inline {
                Some(inline) => (manifest_text.clone(), Ok(inline)),
                None => match fs::read_to_string(&path) {
                    Ok(text) => {
                        let document = serde_json::from_str::<Value>(&text);
                        (text, document)
                    }
                    Err(_) if path == standard => continue,
                    Err(_) => {
                        sources.push(ClaudeHookSource {
                            gate: Some(HookGate::new(
                                HookStatus::Dropped,
                                format!(
                                    "the {id} plugin's plugin.json names {}, which doesn't exist",
                                    display(&path)
                                ),
                                "Create the file, or remove it from the manifest's hooks",
                            )),
                            ..source(path, String::new())
                        });
                        continue;
                    }
                },
            };
            let mut file = source(path.clone(), text);
            let hooks = match &document {
                Err(error) => {
                    file.gate = Some(HookGate::new(
                        HookStatus::Dropped,
                        format!("Claude cannot parse {}: {error}", display(&path)),
                        "Fix the file's JSON syntax",
                    ));
                    sources.push(file);
                    continue;
                }
                Ok(document) if inline_source => Some(document),
                Ok(document) => document.get("hooks"),
            };
            let Some(hooks) = hooks else {
                if document
                    .as_ref()
                    .is_ok_and(|document| document.get("modules").is_none())
                {
                    file.gate = Some(HookGate::new(
                        HookStatus::Dropped,
                        format!(
                            "Claude ignores {}: a plugin hooks file must keep its top-level \"hooks\" object",
                            display(&path)
                        ),
                        "Wrap the events in {\"hooks\": {...}}",
                    ));
                    sources.push(file);
                }
                continue;
            };
            match parse_claude_hooks(hooks) {
                Err(error) => {
                    plugin_drop = Some(format!(
                        "Claude refuses the whole {id} plugin because {} has {error}",
                        display(&path)
                    ));
                }
                Ok(parsed) => {
                    let unknown_inline = inline_source
                        .then(|| {
                            hooks
                                .as_object()
                                .into_iter()
                                .flat_map(|events| events.keys())
                                .find(|event| !claude_hook_event_known(event))
                                .cloned()
                        })
                        .flatten();
                    if let Some(error) = parsed.guard_error {
                        plugin_drop = Some(format!(
                            "Claude refuses the whole {id} plugin, skills and agents included, because an entry in {} doesn't load: {error}",
                            display(&path)
                        ));
                    } else if let Some(event) = unknown_inline {
                        plugin_drop = Some(format!(
                            "Claude refuses the {id} plugin: its plugin.json's inline hooks name {event}, which is not a hook event"
                        ));
                    }
                    file.handlers = parsed.handlers;
                }
            }
            sources.push(file);
        }
    }
    if let Some(reason) = plugin_drop {
        let gate = HookGate::new(
            HookStatus::Dropped,
            reason,
            format!(
                "Fix the plugin (claude plugin validate {} shows the error)",
                display(root)
            ),
        );
        for source in &mut sources {
            source.gate = Some(gate.clone());
        }
    }
    sources
}

/// Skills-dir plugins: `<config>/skills/<name>/.claude-plugin`, then the launch directory's
/// `.claude/skills/<name>/.claude-plugin`. Each is on unless its manifest sets
/// `defaultEnabled: false` or `enabledPlugins` turns `<name>@skills-dir` off; an installed
/// plugin of the same name, or a user one before a project one, wins; a project one needs the
/// folder trusted, even headless.
fn skills_dir_plugin_sources(
    inputs: &ClaudePluginInputs,
    installed_names: &HashSet<String>,
    consulted: &mut Vec<PathBuf>,
) -> Vec<ClaudeHookSource> {
    let mut sources = Vec::new();
    let mut winners: BTreeMap<String, String> = installed_names
        .iter()
        .map(|name| (name.clone(), format!("the installed {name} plugin")))
        .collect();
    let containers = [
        (inputs.config_dir.join("skills"), false),
        (inputs.directory.join(".claude/skills"), true),
    ];
    for (container, project) in containers {
        let mut folders = fs::read_dir(&container)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.join(".claude-plugin/plugin.json").is_file())
            .collect::<Vec<_>>();
        folders.sort();
        for folder in folders {
            let manifest = fs::read_to_string(folder.join(".claude-plugin/plugin.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let name = manifest
                .as_ref()
                .and_then(|manifest| manifest.get("name")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| folder.file_name().unwrap().to_string_lossy().into_owned());
            let id = format!("{name}@skills-dir");
            let setting = inputs.enabled.get(&id);
            let default_off = manifest
                .as_ref()
                .and_then(|manifest| manifest.get("defaultEnabled")?.as_bool())
                == Some(false);
            let gate = if let Some(winner) = winners.get(&name) {
                Some(HookGate::new(
                    HookStatus::Off,
                    format!("Claude loads {winner} instead, which comes first"),
                    "Rename one of the two plugins, or remove the one you don't use",
                ))
            } else if let Some((false, decided_by)) = setting {
                Some(HookGate::new(
                    HookStatus::Off,
                    format!("enabledPlugins in {decided_by} turns the {id} plugin off"),
                    format!("Set \"{id}\": true under enabledPlugins in {decided_by}"),
                ))
            } else if default_off && setting.is_none() {
                Some(HookGate::new(
                    HookStatus::Off,
                    format!("the {name} plugin's plugin.json sets defaultEnabled: false"),
                    format!("Set \"{id}\": true under enabledPlugins in your settings"),
                ))
            } else if project {
                inputs.untrusted.cloned()
            } else {
                None
            };
            if gate.is_none() {
                winners.insert(
                    name.clone(),
                    display_path(&folder, inputs.paths, inputs.directory),
                );
            }
            sources.extend(plugin_hook_sources(
                &folder,
                plugin_scope(&id, &folder, inputs, true),
                gate,
                None,
                inputs,
                consulted,
            ));
        }
    }
    sources
}
