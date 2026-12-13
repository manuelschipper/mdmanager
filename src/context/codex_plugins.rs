//! Which Codex plugins are active and which hook files they contribute, modeled on Codex 0.172.0
//! (research task mdmanager-340). `codex_hooks.rs` parses and gates the hooks these files
//! register.
//!
//! A plugin is active when the `plugins` feature is on and a `[plugins."<name>@<marketplace>"]`
//! entry in an enabled config layer enables it: the entry's `enabled`, else
//! `[plugins._default] enabled`, else on. Remote-installed plugins in the
//! `openai-curated-remote` cache load without an entry while the remote catalog is active.
//!
//! Unsupported: the remote plugin catalog itself, the sign-in mode that picks curated
//! marketplaces, per-session plugin disables, the requirements marketplace policy, and agent
//! plugins (a root `plugin.json`, whose hooks Codex never loads).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::codex_home;
use super::hook_report::{HookGate, HookStatus};
use crate::config::Paths;

/// Plugin manifest paths Codex recognizes beneath a plugin's version folder, in its order.
const CODEX_PLUGIN_MANIFESTS: [&str; 3] = [
    ".codex-plugin/plugin.json",
    ".claude-plugin/plugin.json",
    ".cursor-plugin/plugin.json",
];

/// The hook file a plugin uses when its manifest names none.
const CODEX_PLUGIN_DEFAULT_HOOKS: &str = "hooks/hooks.json";

/// Plugin hooks Codex treats as built-in: trusted and enabled without `[hooks.state]`, and left
/// out of Codex's own `/hooks` listing. Each is an `mcp_tool` handler without a matcher calling
/// `server`/`tool` from the plugin on `Stop`, `Interrupt` or `SubagentStop`. Codex calls this
/// allowlist temporary, so it changes between versions.
const CODEX_BUILT_IN_CLEANUP_HOOKS: [(&str, &str, &str); 7] = [
    ("browser@openai-bundled", "node_repl", "turn_ended"),
    ("chrome@openai-bundled", "node_repl", "turn_ended"),
    ("chrome-dev@openai-bundled", "node_repl", "turn_ended"),
    ("chrome-internal@openai-bundled", "node_repl", "turn_ended"),
    ("computer-use@openai-bundled", "node_repl", "turn_ended"),
    (
        "unified-computer-use@openai-bundled",
        "cua_repl",
        "turn_ended",
    ),
    (
        "browser@openai-curated-remote",
        "codex_apps",
        "browser.turn_ended",
    ),
];

/// The manifests Codex looks for in a plugin version folder, in its order: the first that
/// exists is the plugin's. Missing ones are watched too, since writing one changes the plugin.
pub(crate) fn codex_plugin_manifest_candidates(version_folder: &Path) -> [PathBuf; 3] {
    CODEX_PLUGIN_MANIFESTS.map(|manifest| version_folder.join(manifest))
}

/// The folder Codex installs plugins in: `$CODEX_HOME/plugins/cache/<marketplace>/<plugin>/<version>`.
pub(crate) fn codex_plugin_cache(paths: &Paths) -> PathBuf {
    codex_home(paths).join("plugins/cache")
}

/// A plugin Codex may load hooks from.
pub(super) struct CodexPlugin {
    /// `<plugin>@<marketplace>`.
    pub(super) id: String,
    root: PathBuf,
    data_root: PathBuf,
    /// The runtime whose plugin format the manifest uses, for a Claude or Cursor plugin.
    pub(super) foreign: Option<&'static str>,
    /// Why Codex loads none of its hooks: plugins off, or the plugin disabled.
    pub(super) off: Option<HookGate>,
    /// Detail that changes no status, such as a marketplace that depends on the sign-in mode.
    pub(super) note: Option<String>,
}

impl CodexPlugin {
    /// `command` with the plugin variables Codex expands: `${PLUGIN_ROOT}`,
    /// `${CLAUDE_PLUGIN_ROOT}`, `${PLUGIN_DATA}` and `${CLAUDE_PLUGIN_DATA}`.
    pub(super) fn expand_command(&self, command: &str) -> String {
        let root = self.root.display().to_string();
        let data = self.data_root.display().to_string();
        [
            ("PLUGIN_ROOT", &root),
            ("CLAUDE_PLUGIN_ROOT", &root),
            ("PLUGIN_DATA", &data),
            ("CLAUDE_PLUGIN_DATA", &data),
        ]
        .iter()
        .fold(command.to_owned(), |command, (name, value)| {
            command.replace(&format!("${{{name}}}"), value)
        })
    }

    /// Whether Codex treats this plugin's `mcp_tool` handler calling `server`/`tool` on `event`
    /// as built-in: the cleanup allowlist, or the dream-memory session hook.
    pub(super) fn built_in_hook(
        &self,
        event: &str,
        matcher: Option<&str>,
        server: &str,
        tool: &str,
    ) -> bool {
        let cleanup = matcher.is_none()
            && matches!(event, "Stop" | "Interrupt" | "SubagentStop")
            && CODEX_BUILT_IN_CLEANUP_HOOKS.contains(&(self.id.as_str(), server, tool));
        let dream_memory = self.id == "codex-dream-memory@openai-bundled"
            && event == "SessionStart"
            && matcher == Some("^(startup|compact)$")
            && (server, tool) == ("codex_apps", "codex_dream_memory.get_mec");
        cleanup || dream_memory
    }
}

/// One hook file, or one inline hooks object in a manifest, of an active or turned-off plugin.
pub(super) struct CodexPluginHooks {
    pub(super) plugin: Arc<CodexPlugin>,
    /// The hook file, or the manifest for inline hooks.
    pub(super) path: PathBuf,
    /// The first part of each handler's `[hooks.state]` key: `<id>:<file relative to the
    /// plugin>` or `<id>:plugin.json#hooks[<index>]`.
    pub(super) key_source: String,
    /// The hooks file text to parse.
    pub(super) hooks: String,
    /// The file's text, for previews.
    pub(super) content: Arc<str>,
}

/// Merges `[plugins]` tables key by key, as Codex merges config layers: later layers win.
fn codex_merge_plugins(merged: &mut toml::Table, table: &toml::Table) {
    let Some(plugins) = table.get("plugins").and_then(toml::Value::as_table) else {
        return;
    };
    for (id, entry) in plugins {
        match (merged.get_mut(id), entry.as_table()) {
            (Some(toml::Value::Table(known)), Some(entry)) => {
                for (key, value) in entry {
                    known.insert(key.clone(), value.clone());
                }
            }
            _ => {
                merged.insert(id.clone(), entry.clone());
            }
        }
    }
}

/// A plugin's active version folder: `local` if present, otherwise the highest version, as
/// Codex compares them: by semantic version when both names parse (so `1.0.0` beats
/// `1.0.0-beta`), else by name.
fn codex_plugin_version(directory: &Path) -> Option<PathBuf> {
    if directory.join("local").is_dir() {
        return Some(directory.join("local"));
    }
    let compare = |left: &String, right: &String| match (
        semver::Version::parse(left),
        semver::Version::parse(right),
    ) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        _ => left.cmp(right),
    };
    fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .max_by(compare)
        .map(|name| directory.join(name))
}

/// Why Codex may not load a plugin from a curated marketplace: the sign-in mode decides.
fn codex_marketplace_note(marketplace: &str) -> Option<String> {
    match marketplace {
        "openai-curated" | "openai-curated-remote" => Some(format!(
            "Codex loads {marketplace} plugins only when you sign in with ChatGPT, not with an API key; mdmanager cannot see how you sign in"
        )),
        "openai-api-curated" => Some(
            "Codex loads openai-api-curated plugins only when you sign in with an API key; mdmanager cannot see how you sign in".into(),
        ),
        _ => None,
    }
}

/// The hook files of every configured plugin, ordered by plugin ID, from the `[plugins]` tables
/// of the enabled config layers in `configs` (lowest precedence first). `plugins_off` is the
/// gate when the `plugins` feature is off; `user_config` names the file fixes point at. Pushes
/// every folder and file read to `consulted`.
pub(super) fn codex_plugin_hooks<'a>(
    configs: impl Iterator<Item = &'a toml::Table>,
    plugins_off: Option<&HookGate>,
    paths: &Paths,
    user_config: &str,
    consulted: &mut Vec<PathBuf>,
) -> Vec<CodexPluginHooks> {
    let mut entries = toml::Table::new();
    for config in configs {
        codex_merge_plugins(&mut entries, config);
    }
    let default_enabled = entries
        .get("_default")
        .and_then(|entry| entry.get("enabled"))
        .and_then(toml::Value::as_bool);
    let cache = codex_plugin_cache(paths);
    let mut ids = entries
        .keys()
        .filter(|id| *id != "_default" && id.contains('@'))
        .cloned()
        .collect::<Vec<_>>();
    for entry in fs::read_dir(cache.join("openai-curated-remote"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        if let Ok(name) = entry.file_name().into_string() {
            let id = format!("{name}@openai-curated-remote");
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids.sort();
    let mut hooks = Vec::new();
    for id in ids {
        let Some((name, marketplace)) = id.rsplit_once('@') else {
            continue;
        };
        let directory = cache.join(marketplace).join(name);
        consulted.push(directory.clone());
        let Some(root) = codex_plugin_version(&directory) else {
            continue;
        };
        // Every candidate is watched, missing ones too: a manifest written after its version
        // folder, or one of a format Codex prefers, changes which hooks load.
        let candidates = codex_plugin_manifest_candidates(&root);
        consulted.extend(candidates.iter().cloned());
        let Some(manifest) = candidates.into_iter().find(|path| path.is_file()) else {
            continue;
        };
        let Some((manifest_text, document)) = fs::read_to_string(&manifest).ok().and_then(|text| {
            let document = serde_json::from_str::<Value>(&text).ok()?;
            Some((Arc::<str>::from(text), document))
        }) else {
            continue;
        };
        let entry = entries.get(&id);
        let explicit = entry
            .and_then(|entry| entry.get("enabled"))
            .and_then(toml::Value::as_bool);
        let off = plugins_off.cloned().or_else(|| {
            (!explicit.or(default_enabled).unwrap_or(true)).then(|| {
                HookGate::new(
                    HookStatus::Off,
                    if explicit.is_some() {
                        format!("[plugins.\"{id}\"] enabled = false turns the plugin off")
                    } else {
                        "[plugins._default] enabled = false turns off every plugin that does not set enabled".into()
                    },
                    format!("Set enabled = true under [plugins.\"{id}\"] in {user_config}"),
                )
            })
        });
        let foreign = if manifest.ends_with(".claude-plugin/plugin.json") {
            Some("Claude")
        } else if manifest.ends_with(".cursor-plugin/plugin.json") {
            Some("Cursor")
        } else {
            None
        };
        let mut note = codex_marketplace_note(marketplace);
        if entry.is_none() {
            note = Some(format!(
                "no [plugins] entry: Codex loads remote-installed plugins while the remote plugin catalog is active{}",
                note.map_or_else(String::new, |note| format!("; {note}"))
            ));
        }
        let plugin = Arc::new(CodexPlugin {
            data_root: codex_home(paths).join(format!("plugins/data/{name}-{marketplace}")),
            id: id.clone(),
            root: root.clone(),
            foreign,
            off,
            note,
        });
        // Manifest `hooks`: inline hooks objects, or `./` paths inside the plugin; anything
        // else, and paths that all fail, mean `hooks/hooks.json`.
        let declared = document.get("hooks");
        let inline = match declared {
            Some(Value::Object(_)) => declared.into_iter().cloned().collect::<Vec<_>>(),
            Some(Value::Array(items)) if items.iter().all(Value::is_object) => items.clone(),
            _ => Vec::new(),
        };
        if !inline.is_empty() {
            hooks.extend(
                inline
                    .iter()
                    .enumerate()
                    .map(|(index, object)| CodexPluginHooks {
                        plugin: plugin.clone(),
                        path: manifest.clone(),
                        key_source: format!("{id}:plugin.json#hooks[{index}]"),
                        hooks: object.to_string(),
                        content: manifest_text.clone(),
                    }),
            );
            continue;
        }
        let inside = |path: &Value| {
            let path = path.as_str()?.strip_prefix("./")?;
            (!path.is_empty() && !path.split('/').any(|part| part == "..")).then(|| root.join(path))
        };
        let mut files = match declared {
            Some(Value::String(_)) => declared.and_then(inside).into_iter().collect(),
            Some(Value::Array(items)) => items.iter().filter_map(inside).collect(),
            _ => Vec::new(),
        };
        if files.is_empty() {
            files.push(root.join(CODEX_PLUGIN_DEFAULT_HOOKS));
        }
        for path in files {
            consulted.push(path.clone());
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let relative = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            hooks.push(CodexPluginHooks {
                plugin: plugin.clone(),
                key_source: format!("{id}:{relative}"),
                content: text.as_str().into(),
                hooks: text,
                path,
            });
        }
    }
    hooks
}
