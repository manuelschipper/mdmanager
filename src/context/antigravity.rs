//! Antigravity's instruction loader, modeled on the `systemInstruction` that agy 1.5.25 sent in
//! offline captures (research tasks mdmanager-218 and mdmanager-222). Its `<user_rules>` holds
//! three inline blocks: the `user_global` files in `~/.gemini` and `~/.gemini/config`, then the
//! rules of enabled plugins by path, then every other rule by depth and path. `model_decision`
//! rules follow as pointers with their description. The Antigravity IDE and 2.0 App are
//! documented, not observed, to read the same files.
//!
//! Two paths to one file load once, but in two separate sets: the `user_global` files among
//! themselves, and every other rule together. A `user_global` file that is also reached as a rule
//! loads twice.
//!
//! `antigravity_duplicates.rs` expands `@[label](path)` includes for duplicate warnings; Context
//! does not list included files as sources. Hooks are reported by `antigravity_hooks.rs` and the
//! plugin inventory by `antigravity_plugins.rs`, both from `antigravity_plugin_scan`'s discovery.
//!
//! Unsupported: the per-session flags `--add-dir`, `--project` and `--gemini_dir`; and which files
//! agy demotes to pointers over its rules budget (Context only estimates the total).

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use super::{
    Audit, ContextRuntime, ContextSource, SourceGroup, SourceState, ancestors_from, display_path,
    regular_file, scope_for, sort_sources,
};
use crate::config::Paths;

/// The standalone instruction filenames Antigravity reads without frontmatter, wherever it finds
/// them: on the walk, in a dot directory, in a `rules/` directory or as a manifest entry.
pub(crate) const ANTIGRAVITY_INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "GEMINI.md"];

/// The customization directories Antigravity reads in every folder of its walk, in the byte
/// order that decides which path to a shared file it keeps.
pub(crate) const ANTIGRAVITY_DOT_DIRECTORIES: [&str; 4] =
    [".agent", ".agents", "_agent", "_agents"];

/// The manifest spellings that make a folder an Antigravity plugin, in lookup order.
pub(crate) const ANTIGRAVITY_PLUGIN_MANIFESTS: [&str; 3] = [
    "plugin.json",
    ".antigravity-plugin/plugin.json",
    ".gemini-plugin/plugin.json",
];

/// agy inlines at most this many bytes of one file and cuts the rest at a line boundary.
const ANTIGRAVITY_MAX_FILE_BYTES: usize = 24_000;

/// agy's rules token budget; past it, the largest files become path pointers, `~/.gemini`
/// entries first. Context estimates tokens from bytes.
const ANTIGRAVITY_RULES_TOKEN_BUDGET: usize = 20_000;
const ANTIGRAVITY_BYTES_PER_TOKEN: usize = 4;

/// `~/.gemini`, Antigravity's home. agy 1.5.25 reads no environment override; only the hidden
/// per-session `--gemini_dir` flag moves it.
pub(crate) fn antigravity_home(paths: &Paths) -> PathBuf {
    paths.home.join(".gemini")
}

/// The `user_global` files in prompt order.
fn antigravity_user_global_files(paths: &Paths) -> [PathBuf; 4] {
    let home = antigravity_home(paths);
    [
        home.join("AGENTS.md"),
        home.join("GEMINI.md"),
        home.join("config/AGENTS.md"),
        home.join("config/GEMINI.md"),
    ]
}

/// The folders agy walks for workspace sources, Git root first, and that root: the nearest
/// ancestor holding `.git` (a directory, or a linked worktree's file) down to the launch
/// directory, or the launch directory alone outside a repository. Nothing below the launch
/// directory loads.
pub(crate) fn antigravity_walk(directory: &Path) -> (Vec<PathBuf>, PathBuf) {
    match directory
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
    {
        Some(root) => (ancestors_from(root, directory), root.to_owned()),
        None => (vec![directory.to_owned()], directory.to_owned()),
    }
}

/// What one resolution reads besides its sources: its warnings, and every settings file,
/// manifest and plugin manifest it consulted, present or not, which the TUI watches.
#[derive(Default)]
struct AntigravityReads {
    warnings: Vec<String>,
    consulted: Vec<PathBuf>,
}

/// A JSON file Antigravity reads; a missing file is `None` without a warning.
fn read_antigravity_json(path: &Path, reads: &mut AntigravityReads) -> Option<Value> {
    reads.consulted.push(path.to_owned());
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|error| {
                reads
                    .warnings
                    .push(format!("invalid {}: {error}", path.display()))
            })
            .ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            reads
                .warnings
                .push(format!("cannot read {}: {error}", path.display()));
            None
        }
    }
}

/// A path's bytes, the order agy sorts plugins and rule labels by. `Path`'s own ordering
/// compares components, which puts `a/x` before `a-b/x`.
pub(super) fn antigravity_path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// Whether `trustedWorkspaces` in `~/.gemini/antigravity-cli/settings.json` lists the exact
/// launch directory. Trusting a parent folder does not count.
fn antigravity_launch_trusted(
    directory: &Path,
    paths: &Paths,
    reads: &mut AntigravityReads,
) -> bool {
    let settings = read_antigravity_json(
        &antigravity_home(paths).join("antigravity-cli/settings.json"),
        reads,
    );
    let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_owned());
    settings
        .as_ref()
        .and_then(|settings| settings.get("trustedWorkspaces")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|folder| {
            fs::canonicalize(folder).unwrap_or_else(|_| PathBuf::from(folder)) == canonical
        })
}

/// The folder a repository's `.gemini/config.json` names as `personal_customization_dir`, read
/// like one more folder of the walk. `{user}` is the process's `USER`, known only when `paths`
/// describes the process's own home.
fn antigravity_personal_directory(
    root: &Path,
    paths: &Paths,
    reads: &mut AntigravityReads,
) -> Option<PathBuf> {
    let config = read_antigravity_json(&root.join(".gemini/config.json"), reads)?;
    let raw = config.get("personal_customization_dir")?.as_str()?;
    let raw = if raw.contains("{user}") {
        if env::var_os("HOME").map(PathBuf::from).as_ref() != Some(&paths.home) {
            return None;
        }
        raw.replace("{user}", &env::var("USER").ok()?)
    } else {
        raw.to_owned()
    };
    let directory = root.join(raw);
    directory.is_dir().then_some(directory)
}

/// `*.md` files directly in `directory`, in byte order. The extension is case-sensitive and
/// subfolders are not read.
fn antigravity_rule_files(directory: &Path) -> Vec<PathBuf> {
    let mut rules = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|extension| extension == "md") && regular_file(path)
        })
        .collect::<Vec<_>>();
    rules.sort();
    rules
}

pub(super) fn is_antigravity_instruction_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| ANTIGRAVITY_INSTRUCTION_FILES.contains(&name))
}

/// A `rules.json` or `plugins.json` manifest: `entries` name files or folders, and `inherits`
/// merges another manifest's entries under its own filters.
#[derive(Default, Deserialize)]
#[serde(default)]
struct AntigravityManifest {
    entries: Vec<AntigravityManifestEntry>,
    inherits: Vec<AntigravityManifestEntry>,
}

/// `include_only` and `exclude` hold exact item names, with or without `.md`; agy 1.5.25 matched
/// no glob or regular expression.
#[derive(Default, Deserialize)]
#[serde(default)]
struct AntigravityManifestEntry {
    path: String,
    include_only: Vec<String>,
    exclude: Vec<String>,
}

impl AntigravityManifestEntry {
    fn keeps(&self, name: &str) -> bool {
        let named = |patterns: &[String]| {
            patterns
                .iter()
                .any(|pattern| pattern == name || pattern.strip_suffix(".md") == Some(name))
        };
        (self.include_only.is_empty() || named(&self.include_only)) && !named(&self.exclude)
    }
}

/// What a manifest lists: rule files, or plugin folders.
#[derive(Clone, Copy, Eq, PartialEq)]
enum ManifestItems {
    Rules,
    Plugins,
}

/// Where a manifest resolves relative paths, in order, and the canonical folder a project
/// manifest's entries must stay inside.
struct ManifestScope<'a> {
    bases: Vec<PathBuf>,
    confine: Option<&'a Path>,
}

impl ManifestScope<'_> {
    /// The path an entry names, with `.` and `..` removed lexically: absolute as written,
    /// relative against the first base where it exists. A `~/` path resolves to nothing, as in
    /// agy 1.5.25.
    fn resolve(&self, raw: &str) -> Option<PathBuf> {
        if raw.is_empty() || raw.starts_with('~') {
            return None;
        }
        let raw = Path::new(raw);
        if raw.is_absolute() {
            return Some(antigravity_clean_path(raw));
        }
        self.bases
            .iter()
            .map(|base| antigravity_clean_path(&base.join(raw)))
            .find(|path| path.exists())
    }

    fn leaves(&self, path: &Path) -> bool {
        self.confine
            .is_some_and(|root| fs::canonicalize(path).is_ok_and(|path| !path.starts_with(root)))
    }
}

/// `path` with `.` dropped and each `..` removing the component before it, without following
/// symlinks: the label and depth agy gives a manifest entry such as `shared/../other/b.md`.
pub(super) fn antigravity_clean_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean
}

/// The items one entry names, each with the name filters match: a file entry is that file; a
/// folder entry is its `.md` files (or plugin subfolders) one level deep, or exactly the items
/// `include_only` names, nested ones included.
fn antigravity_manifest_entry_items(
    target: &Path,
    entry: &AntigravityManifestEntry,
    items: ManifestItems,
) -> Vec<(String, PathBuf)> {
    // A direct file or plugin entry answers to the same filters, by its stem or folder name.
    let direct = match items {
        ManifestItems::Rules if target.is_file() => Some(
            target
                .extension()
                .is_some_and(|extension| extension == "md")
                .then(|| target.file_stem())
                .flatten(),
        ),
        ManifestItems::Plugins if antigravity_plugin_manifest(target).is_some() => {
            Some(target.file_name())
        }
        _ => None,
    };
    if let Some(name) = direct {
        return name
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| entry.keeps(name))
            .map(|name| (name, target.to_owned()))
            .into_iter()
            .collect();
    }
    if !target.is_dir() {
        return Vec::new();
    }
    let listed = if entry.include_only.is_empty() {
        match items {
            ManifestItems::Rules => antigravity_rule_files(target),
            ManifestItems::Plugins => antigravity_child_directories(target),
        }
    } else {
        entry
            .include_only
            .iter()
            .map(|name| match items {
                ManifestItems::Rules if !name.ends_with(".md") => target.join(format!("{name}.md")),
                _ => target.join(name),
            })
            .filter(|path| match items {
                ManifestItems::Rules => regular_file(path),
                ManifestItems::Plugins => path.is_dir(),
            })
            .collect()
    };
    listed
        .into_iter()
        .filter_map(|path| {
            let relative = path
                .strip_prefix(target)
                .ok()?
                .to_string_lossy()
                .into_owned();
            let name = relative.strip_suffix(".md").unwrap_or(&relative).to_owned();
            entry.keeps(&name).then_some((name, path))
        })
        .collect()
}

/// One file (or plugin folder) a manifest lists, and the manifest whose `inherits` brought it in,
/// if it came that way.
struct ManifestItem {
    path: PathBuf,
    inherited_from: Option<PathBuf>,
}

/// The files (or plugin folders) a manifest lists, in entry order, then its `inherits`. An entry
/// outside `scope.confine` is skipped with a warning.
fn antigravity_manifest_items(
    manifest: &Path,
    scope: &ManifestScope<'_>,
    items: ManifestItems,
    reads: &mut AntigravityReads,
) -> Vec<ManifestItem> {
    let read = |path: &Path, reads: &mut AntigravityReads| {
        let value = read_antigravity_json(path, reads)?;
        serde_json::from_value::<AntigravityManifest>(value)
            .map_err(|error| {
                reads
                    .warnings
                    .push(format!("invalid {}: {error}", path.display()))
            })
            .ok()
    };
    let Some(parsed) = read(manifest, reads) else {
        return Vec::new();
    };
    let resolve = |entry: &AntigravityManifestEntry, reads: &mut AntigravityReads| {
        let target = scope.resolve(&entry.path)?;
        if scope.leaves(&target) {
            reads.warnings.push(format!(
                "Antigravity skips entry {} in {}: it leaves the Git root",
                entry.path,
                manifest.display()
            ));
            return None;
        }
        Some(target)
    };
    let mut found = Vec::new();
    for entry in &parsed.entries {
        if let Some(target) = resolve(entry, reads) {
            found.extend(
                antigravity_manifest_entry_items(&target, entry, items)
                    .into_iter()
                    .map(|(_, path)| ManifestItem {
                        path,
                        inherited_from: None,
                    }),
            );
        }
    }
    for inherit in &parsed.inherits {
        let Some(inherited_path) = resolve(inherit, reads) else {
            continue;
        };
        let Some(inherited) = read(&inherited_path, reads) else {
            continue;
        };
        for entry in &inherited.entries {
            if let Some(target) = resolve(entry, reads) {
                found.extend(
                    antigravity_manifest_entry_items(&target, entry, items)
                        .into_iter()
                        .filter(|(name, _)| inherit.keeps(name))
                        .map(|(_, path)| ManifestItem {
                            path,
                            inherited_from: Some(inherited_path.clone()),
                        }),
                );
            }
        }
    }
    found
}

pub(super) fn antigravity_child_directories(directory: &Path) -> Vec<PathBuf> {
    let mut children = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    children.sort();
    children
}

/// The first plugin manifest `directory` holds.
pub(super) fn antigravity_plugin_manifest(directory: &Path) -> Option<PathBuf> {
    ANTIGRAVITY_PLUGIN_MANIFESTS
        .iter()
        .map(|name| directory.join(name))
        .find(|path| regular_file(path))
}

/// What one launch's discovery reads before it lists sources.
struct AntigravityLaunch<'a> {
    directory: &'a Path,
    paths: &'a Paths,
    /// The walk, Git root first; see `antigravity_walk`.
    levels: Vec<PathBuf>,
    root: PathBuf,
    /// The canonical Git root, which project and workspace plugin rule files must stay inside.
    canonical_root: PathBuf,
    personal: Option<PathBuf>,
    /// Whether `trustedWorkspaces` lists the launch directory.
    trusted: bool,
}

impl<'a> AntigravityLaunch<'a> {
    fn observe(directory: &'a Path, paths: &'a Paths, reads: &mut AntigravityReads) -> Self {
        let (levels, root) = antigravity_walk(directory);
        Self {
            canonical_root: fs::canonicalize(&root).unwrap_or_else(|_| root.clone()),
            trusted: antigravity_launch_trusted(directory, paths, reads),
            personal: antigravity_personal_directory(&root, paths, reads),
            levels,
            root,
            directory,
            paths,
        }
    }

    /// Each folder whose dot directories hold workspace rules and plugins, with the folders its
    /// manifests resolve relative paths against: walk levels try their own folder, then the Git
    /// root; the personal folder comes last and resolves against the Git root only.
    fn workspace_folders(&self) -> Vec<(&Path, Vec<PathBuf>)> {
        self.levels
            .iter()
            .map(|level| (level.as_path(), vec![level.clone(), self.root.clone()]))
            .chain(
                self.personal
                    .as_deref()
                    .map(|personal| (personal, vec![self.root.clone()])),
            )
            .collect()
    }
}

/// One plugin folder Antigravity found, and why its rules and hooks do not load, if they do not.
pub(super) struct AntigravityPlugin {
    pub(super) directory: PathBuf,
    pub(super) name: String,
    /// Found on the walk or through a workspace `plugins.json`, not under `~/.gemini/config`.
    pub(super) workspace: bool,
    /// How agy found it: the plugins folder that holds it, or the `plugins.json` that lists it.
    pub(super) route: String,
    /// The manifest that makes the folder a plugin, if it has one.
    pub(super) manifest: Option<PathBuf>,
    /// Why the plugin is on, when it is: by default, or turned on in `config.json`.
    pub(super) enabled_reason: String,
    pub(super) excluded: Option<String>,
}

/// Every plugin folder in discovery order, once per resolved folder among the routes agy may use,
/// with enablement, folder trust and name shadowing applied: per name, the first enabled workspace
/// plugin in path byte order wins, else the first home plugin.
fn antigravity_plugins(
    launch: &AntigravityLaunch<'_>,
    reads: &mut AntigravityReads,
) -> Vec<AntigravityPlugin> {
    let AntigravityLaunch {
        canonical_root,
        trusted,
        paths,
        ..
    } = launch;
    let display = |path: &Path| display_path(path, paths, launch.directory);
    let config = antigravity_home(paths).join("config");
    let folder_route = |plugins: &Path| format!("in {}", display(plugins));
    let manifest_route = |manifest: &Path, item: &ManifestItem| match &item.inherited_from {
        None => format!("entry in {}", display(manifest)),
        Some(inherited) => format!(
            "entry in {}, inherited by {}",
            display(inherited),
            display(manifest)
        ),
    };
    let mut found = Vec::new();
    for (folder, bases) in launch.workspace_folders() {
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            let dot = folder.join(dot);
            let plugins = dot.join("plugins");
            found.extend(
                antigravity_child_directories(&plugins)
                    .into_iter()
                    .map(|path| (path, true, folder_route(&plugins))),
            );
            let scope = ManifestScope {
                bases: bases.clone(),
                confine: Some(canonical_root),
            };
            let manifest = dot.join("plugins.json");
            found.extend(
                antigravity_manifest_items(&manifest, &scope, ManifestItems::Plugins, reads)
                    .into_iter()
                    .map(|item| {
                        let route = manifest_route(&manifest, &item);
                        (item.path, true, route)
                    }),
            );
        }
    }
    let home_plugins = config.join("plugins");
    found.extend(
        antigravity_child_directories(&home_plugins)
            .into_iter()
            .map(|path| (path, false, folder_route(&home_plugins))),
    );
    let scope = ManifestScope {
        bases: vec![config.clone()],
        confine: None,
    };
    let manifest = config.join("plugins.json");
    found.extend(
        antigravity_manifest_items(&manifest, &scope, ManifestItems::Plugins, reads)
            .into_iter()
            .map(|item| {
                let route = manifest_route(&manifest, &item);
                (item.path, false, route)
            }),
    );

    let config_json = config.join("config.json");
    let enabled_settings = read_antigravity_json(&config_json, reads);
    let mut seen = Vec::new();
    let mut plugins = Vec::new();
    for (directory, workspace, route) in found {
        let canonical = fs::canonicalize(&directory).unwrap_or_else(|_| directory.clone());
        if seen.contains(&canonical) {
            continue;
        }
        // A route agy may not use claims neither the folder nor its name, leaving both to a later
        // route: a workspace route held back by folder trust, or one that leaves the Git root.
        let route_excluded = if workspace && !trusted {
            Some(antigravity_held_back_reason())
        } else if workspace && !canonical.starts_with(canonical_root) {
            reads.warnings.push(format!(
                "Antigravity skips plugin {}: it resolves outside the Git root {}",
                display(&directory),
                canonical_root.display()
            ));
            Some(format!(
                "resolves outside the Git root {}; Antigravity skips workspace plugins that leave it",
                canonical_root.display()
            ))
        } else {
            seen.push(canonical);
            None
        };
        reads.consulted.extend(
            ANTIGRAVITY_PLUGIN_MANIFESTS
                .iter()
                .map(|name| directory.join(name)),
        );
        let folder = directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let manifest_path = antigravity_plugin_manifest(&directory);
        let manifest = manifest_path
            .clone()
            .and_then(|path| read_antigravity_json(&path, reads).map(|value| (path, value)));
        let configured = enabled_settings.as_ref().and_then(|settings| {
            settings
                .get("plugins")?
                .get(&folder)?
                .get("enabled")?
                .as_bool()
        });
        let (name, excluded) = match &manifest {
            None => (
                folder.clone(),
                Some(match &manifest_path {
                    Some(path) => format!("not loaded: Antigravity cannot parse {}", display(path)),
                    None => "not an Antigravity plugin: it has no plugin.json, .antigravity-plugin/plugin.json or .gemini-plugin/plugin.json".to_owned(),
                }),
            ),
            Some((path, value)) => {
                let name = value.get("name").and_then(Value::as_str).unwrap_or(&folder).to_owned();
                let excluded = match configured {
                    Some(false) => Some(format!("plugin {name} is turned off in {}", display(&config_json))),
                    Some(true) => None,
                    None if value.get("disabled").and_then(Value::as_bool) == Some(true) => Some(format!(
                        "plugin {name} is turned off by \"disabled\": true in {}",
                        display(path)
                    )),
                    None => None,
                };
                (name, excluded)
            }
        };
        let excluded = excluded.or(route_excluded);
        let enabled_reason = if configured == Some(true) {
            format!("turned on in {}", display(&config_json))
        } else {
            "on by default".to_owned()
        };
        plugins.push(AntigravityPlugin {
            directory,
            name,
            workspace,
            route,
            manifest: manifest_path,
            enabled_reason,
            excluded,
        });
    }

    let mut winners: HashMap<String, usize> = HashMap::new();
    for (index, plugin) in plugins.iter().enumerate() {
        if plugin.excluded.is_some() {
            continue;
        }
        let rank = |plugin: &AntigravityPlugin| {
            (
                !plugin.workspace,
                antigravity_path_bytes(&plugin.directory).to_vec(),
            )
        };
        winners
            .entry(plugin.name.clone())
            .and_modify(|winner| {
                if rank(plugin) < rank(&plugins[*winner]) {
                    *winner = index;
                }
            })
            .or_insert(index);
    }
    let shadowed = plugins
        .iter()
        .enumerate()
        .filter_map(|(index, plugin)| {
            let winner = *winners.get(&plugin.name)?;
            (plugin.excluded.is_none() && winner != index)
                .then(|| (index, plugins[winner].directory.clone()))
        })
        .collect::<Vec<_>>();
    for (index, winner) in shadowed {
        plugins[index].excluded = Some(format!(
            "plugin {} is shadowed by {}, which has the same name",
            plugins[index].name,
            display(&winner)
        ));
    }
    // Workspace plugins come before home plugins in the order that picks a shared file's label.
    plugins.sort_by_cached_key(|plugin| {
        (
            plugin.excluded.is_some(),
            !plugin.workspace,
            antigravity_path_bytes(&plugin.directory).to_vec(),
        )
    });
    plugins
}

/// The plugins a launch in `directory` finds, for hook reporting and the plugin inventory.
pub(super) struct AntigravityPluginScan {
    /// The walk, Git root first; see `antigravity_walk`.
    pub(super) levels: Vec<PathBuf>,
    /// The repository's `personal_customization_dir`, read like one more walk folder.
    pub(super) personal: Option<PathBuf>,
    /// Whether `trustedWorkspaces` lists the launch directory.
    pub(super) trusted: bool,
    /// Each plugin with its rule files, in the order `antigravity_plugins` returns them.
    pub(super) plugins: Vec<(AntigravityPlugin, Vec<PathBuf>)>,
    /// Every settings file and manifest it consulted, present or not.
    pub(super) consulted: Vec<PathBuf>,
}

/// Discovers plugins the way `resolve_antigravity` does. Its warnings are left out: the
/// instruction audit of the same launch already carries them.
pub(super) fn antigravity_plugin_scan(directory: &Path, paths: &Paths) -> AntigravityPluginScan {
    let mut reads = AntigravityReads::default();
    let launch = AntigravityLaunch::observe(directory, paths, &mut reads);
    let plugins = antigravity_plugins(&launch, &mut reads)
        .into_iter()
        .map(|plugin| {
            let rules = antigravity_plugin_rule_files(&plugin.directory, &mut reads);
            (plugin, rules)
        })
        .collect();
    AntigravityPluginScan {
        levels: launch.levels,
        personal: launch.personal,
        trusted: launch.trusted,
        plugins,
        consulted: reads.consulted,
    }
}

pub(super) fn antigravity_held_back_reason() -> String {
    "held back in an interactive session until the launch directory is in trustedWorkspaces in ~/.gemini/antigravity-cli/settings.json; agy -p loads it anyway".into()
}

/// A rule file's activation, from its frontmatter `trigger`.
pub(super) enum AntigravityTrigger {
    AlwaysOn,
    ModelDecision(String),
    Glob(Vec<String>),
    Manual,
}

/// A rule's `trigger` and the text after its frontmatter. The header between the `---` lines,
/// which may follow blank lines and use CRLF, is YAML: comments, quoted keys and folded
/// descriptions read as YAML does, and a duplicated key makes it invalid. A missing header, a
/// missing trigger, invalid YAML or any other trigger value drops the rule.
pub(super) fn antigravity_rule_trigger(
    content: &str,
) -> Result<(AntigravityTrigger, &str), String> {
    const VALUES: &str = "always_on, model_decision, glob or manual";
    let mut offset = 0;
    let mut lines = content.split_inclusive('\n');
    let opening = lines.by_ref().find(|line| {
        offset += line.len();
        !line.trim().is_empty()
    });
    let missing = || format!("Antigravity drops a rule without a frontmatter trigger ({VALUES})");
    if opening.map(str::trim_end) != Some("---") {
        return Err(missing());
    }
    let mut header = String::new();
    let mut body = None;
    for line in lines {
        offset += line.len();
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim_end() == "---" {
            body = Some(&content[offset..]);
            break;
        }
        header.push_str(line);
        header.push('\n');
    }
    let body = body.ok_or_else(missing)?;
    let header = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&header).map_err(|error| {
        format!("Antigravity drops a rule whose frontmatter is not valid YAML: {error}")
    })?;
    let text = |key: &str| header.get(key).and_then(serde_yaml_ng::Value::as_str);
    let list = |key: &str| match header.get(key) {
        Some(serde_yaml_ng::Value::String(glob)) => vec![glob.clone()],
        Some(serde_yaml_ng::Value::Sequence(globs)) => globs
            .iter()
            .filter_map(serde_yaml_ng::Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    let trigger = match text("trigger") {
        None => return Err(missing()),
        Some("always_on") => AntigravityTrigger::AlwaysOn,
        Some("model_decision") => AntigravityTrigger::ModelDecision(
            text("description").unwrap_or_default().trim().to_owned(),
        ),
        Some("glob") => {
            let globs = list("globs");
            AntigravityTrigger::Glob(if globs.is_empty() {
                list("glob")
            } else {
                globs
            })
        }
        Some("manual") => AntigravityTrigger::Manual,
        Some(other) => {
            return Err(format!(
                "Antigravity drops a rule whose trigger is {other}; it expects {VALUES}"
            ));
        }
    };
    Ok((trigger, body))
}

/// One path to a file Antigravity may load as a rule, in the order that picks the label of a
/// file reached twice.
struct AntigravityCandidate {
    path: PathBuf,
    scope: String,
    /// Workspace sources are held back in an untrusted interactive session.
    workspace: bool,
    /// Rule files need a valid `trigger`, except `AGENTS.md` and `GEMINI.md`.
    rule: bool,
    /// The canonical Git root a project rule file must resolve inside.
    confine: Option<PathBuf>,
    plugin: bool,
    excluded: Option<String>,
}

/// Where a loaded entry appears in `<user_rules>`.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum AntigravityBlock {
    UserGlobal,
    Plugin,
    Ordinary,
}

struct AntigravityRow {
    source: ContextSource,
    block: AntigravityBlock,
}

/// Every path to a non-`user_global` rule, in agy's inferred discovery order: project rule
/// files level by level from the Git root (each level's `rules/` folders, then its `rules.json`
/// entries), home rules, the standalone files from the launch directory up (walk files, then
/// dot-directory files), then plugin rules, workspace plugins first.
fn antigravity_rule_candidates(
    launch: &AntigravityLaunch<'_>,
    plugins: &[AntigravityPlugin],
    reads: &mut AntigravityReads,
) -> Vec<AntigravityCandidate> {
    let AntigravityLaunch {
        levels,
        canonical_root,
        paths,
        directory,
        ..
    } = launch;
    let personal = launch.personal.as_deref();
    let config = antigravity_home(paths).join("config");
    let project = |path: PathBuf, scope: &str, rule: bool| AntigravityCandidate {
        path,
        scope: scope.into(),
        workspace: true,
        rule,
        confine: rule.then(|| canonical_root.to_owned()),
        plugin: false,
        excluded: None,
    };
    let mut candidates = Vec::new();
    for (folder, bases) in launch.workspace_folders() {
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            for path in antigravity_rule_files(&folder.join(dot).join("rules")) {
                candidates.push(project(path, "project rule", true));
            }
        }
        let scope = ManifestScope {
            bases,
            confine: Some(canonical_root),
        };
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            let manifest = folder.join(dot).join("rules.json");
            for item in antigravity_manifest_items(&manifest, &scope, ManifestItems::Rules, reads) {
                candidates.push(project(item.path, "project rule", true));
            }
        }
    }
    let home_rule = |path: PathBuf| AntigravityCandidate {
        path,
        scope: "user rule".into(),
        workspace: false,
        rule: true,
        confine: None,
        plugin: false,
        excluded: None,
    };
    candidates.extend(
        antigravity_rule_files(&config.join("rules"))
            .into_iter()
            .map(home_rule),
    );
    let scope = ManifestScope {
        bases: vec![config.clone()],
        confine: None,
    };
    candidates.extend(
        antigravity_manifest_items(
            &config.join("rules.json"),
            &scope,
            ManifestItems::Rules,
            reads,
        )
        .into_iter()
        .map(|item| home_rule(item.path)),
    );
    // Standalone files are found from the launch directory up, then in the personal folder.
    let upward = levels
        .iter()
        .rev()
        .map(|level| (level.as_path(), scope_for(level, directory)))
        .chain(personal.map(|level| (level, "personal customization".to_owned())))
        .collect::<Vec<_>>();
    for (level, scope) in &upward {
        for name in ["GEMINI.md", "AGENTS.md"] {
            candidates.push(project(level.join(name), scope, false));
        }
    }
    for (level, _) in &upward {
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            for name in ["GEMINI.md", "AGENTS.md"] {
                candidates.push(project(level.join(dot).join(name), "project rule", false));
            }
        }
    }
    candidates.retain(|candidate| regular_file(&candidate.path));
    for plugin in plugins {
        let scope = format!("plugin {}", plugin.name);
        for path in antigravity_plugin_rule_files(&plugin.directory, reads) {
            candidates.push(AntigravityCandidate {
                path,
                scope: scope.clone(),
                workspace: plugin.workspace,
                rule: true,
                // A workspace plugin's rule files must stay inside the Git root too.
                confine: plugin.workspace.then(|| canonical_root.to_owned()),
                plugin: true,
                excluded: plugin.excluded.clone(),
            });
        }
    }
    candidates
}

/// A plugin's rule files: its `rules/*.md`, then the files its `rules.json` lists.
fn antigravity_plugin_rule_files(directory: &Path, reads: &mut AntigravityReads) -> Vec<PathBuf> {
    let scope = ManifestScope {
        bases: vec![directory.to_owned()],
        confine: None,
    };
    let mut files = antigravity_rule_files(&directory.join("rules"));
    files.extend(
        antigravity_manifest_items(
            &directory.join("rules.json"),
            &scope,
            ManifestItems::Rules,
            reads,
        )
        .into_iter()
        .map(|item| item.path),
    );
    files
}

/// The state of a file agy may inline, and the bytes it sends: past the per-file limit it keeps
/// whole lines up to the limit.
fn antigravity_inline_state(
    text: &str,
    display: &str,
    warnings: &mut Vec<String>,
) -> (SourceState, usize) {
    // agy leaves a file out when it sends no bytes; whitespace alone still loads.
    if text.is_empty() {
        return (SourceState::Empty, 0);
    }
    if text.len() <= ANTIGRAVITY_MAX_FILE_BYTES {
        return (SourceState::Startup, text.len());
    }
    let included = antigravity_inline_bytes(text);
    warnings.push(format!(
        "Antigravity truncates {display}: it is {} bytes over the 24,000-byte limit per file, so agy cuts it at a line boundary",
        text.len() - ANTIGRAVITY_MAX_FILE_BYTES
    ));
    (
        SourceState::Truncated {
            included,
            total: text.len(),
        },
        included,
    )
}

/// How many bytes of `text` agy inlines: all of it up to 24,000 bytes, else the whole lines that
/// fit. It cuts a file's text after expanding its includes.
pub(super) fn antigravity_inline_bytes(text: &str) -> usize {
    if text.len() <= ANTIGRAVITY_MAX_FILE_BYTES {
        return text.len();
    }
    text.as_bytes()[..ANTIGRAVITY_MAX_FILE_BYTES]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1)
}

fn antigravity_source(
    path: &Path,
    scope: &str,
    group: SourceGroup,
    state: SourceState,
    content: String,
    paths: &Paths,
    directory: &Path,
) -> ContextSource {
    ContextSource {
        path: path.to_owned(),
        display: display_path(path, paths, directory),
        scope: scope.into(),
        group,
        state,
        content: content.into(),
        imports: Vec::new(),
        managed: None,
    }
}

/// Antigravity's instruction sources for a session launched in `directory`, in prompt order:
/// `user_global` files, plugin rules by path, then the other rules by depth and path; conditional
/// and on-demand rules follow in their own group.
pub(super) fn resolve_antigravity(directory: &Path, paths: &Paths) -> Audit {
    let mut reads = AntigravityReads::default();
    let launch = AntigravityLaunch::observe(directory, paths, &mut reads);
    let trusted = launch.trusted;
    let plugins = antigravity_plugins(&launch, &mut reads);
    let candidates = antigravity_rule_candidates(&launch, &plugins, &mut reads);
    let AntigravityReads {
        mut warnings,
        mut consulted,
    } = reads;

    let mut rows = Vec::new();
    let mut sent_bytes = 0;
    // Dedupe set A: the user_global files, by resolved path among themselves only.
    let mut user_global = HashMap::new();
    for path in antigravity_user_global_files(paths) {
        if !regular_file(&path) {
            continue;
        }
        let display = display_path(&path, paths, directory);
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let original = user_global.get(&canonical).cloned();
        let (state, content) = match (original, fs::read_to_string(&path)) {
            (Some(original), Ok(content)) => (
                SourceState::Excluded(format!(
                    "same file as {original}; Antigravity loads it once"
                )),
                content,
            ),
            (_, Err(error)) => (SourceState::Unreadable(error.to_string()), String::new()),
            (None, Ok(content)) => {
                let (state, bytes) = antigravity_inline_state(&content, &display, &mut warnings);
                sent_bytes += bytes;
                user_global.insert(canonical, display);
                (state, content)
            }
        };
        rows.push(AntigravityRow {
            source: antigravity_source(
                &path,
                "user",
                SourceGroup::Startup,
                state,
                content,
                paths,
                directory,
            ),
            block: AntigravityBlock::UserGlobal,
        });
    }

    // Dedupe set B: every other rule, by resolved path. The first route agy may use claims the
    // file and labels it, even when its trigger then drops it; a route it may not use, such as
    // one held back by folder trust, leaves the file to a later route, even one at the same path.
    // Each path keeps one row.
    let mut row_by_path: HashMap<PathBuf, usize> = HashMap::new();
    let mut claimed_by_file: HashMap<PathBuf, usize> = HashMap::new();
    for candidate in candidates {
        let existing = row_by_path.get(&candidate.path).copied();
        let canonical =
            fs::canonicalize(&candidate.path).unwrap_or_else(|_| candidate.path.clone());
        let block = if candidate.plugin {
            AntigravityBlock::Plugin
        } else {
            AntigravityBlock::Ordinary
        };
        let leaves_root = candidate
            .confine
            .as_ref()
            .filter(|root| !canonical.starts_with(root));
        let excluded = candidate.excluded.clone().or_else(|| {
            if candidate.workspace && !trusted {
                return Some(antigravity_held_back_reason());
            }
            leaves_root.map(|root| {
                format!(
                    "resolves outside the Git root {}; Antigravity skips rule files that leave it",
                    root.display()
                )
            })
        });
        let claimed = claimed_by_file.get(&canonical).copied();
        if excluded.is_none()
            && let Some(winner) = claimed
            && candidate.plugin
        {
            // A file a plugin also reaches stays in the plugin block under its first label.
            rows[winner].block = AntigravityBlock::Plugin;
        }
        // A later route only replaces a row its path already has when it claims the file.
        if existing.is_some() && (excluded.is_some() || claimed.is_some()) {
            continue;
        }
        let display = display_path(&candidate.path, paths, directory);
        let content = match fs::read_to_string(&candidate.path) {
            Ok(content) => content,
            Err(error) => {
                if existing.is_none() {
                    row_by_path.insert(candidate.path.clone(), rows.len());
                    rows.push(AntigravityRow {
                        source: antigravity_source(
                            &candidate.path,
                            &candidate.scope,
                            SourceGroup::Startup,
                            SourceState::Unreadable(error.to_string()),
                            String::new(),
                            paths,
                            directory,
                        ),
                        block,
                    });
                }
                continue;
            }
        };
        if candidate.excluded.is_none()
            && (trusted || !candidate.workspace)
            && let Some(root) = leaves_root
        {
            warnings.push(format!(
                "Antigravity skips {display}: it resolves outside the Git root {}",
                root.display()
            ));
        }
        let index = existing.unwrap_or(rows.len());
        let trigger = match (excluded, claimed) {
            (Some(reason), _) => Err(reason),
            (None, Some(winner)) => {
                let winner = &rows[winner].source;
                Err(if matches!(winner.state, SourceState::Excluded(_)) {
                    format!(
                        "same file as {}, which Antigravity finds first and drops",
                        winner.display
                    )
                } else {
                    format!("same file as {}; Antigravity loads it once", winner.display)
                })
            }
            (None, None) => {
                claimed_by_file.insert(canonical, index);
                if !candidate.rule || is_antigravity_instruction_file(&candidate.path) {
                    Ok((AntigravityTrigger::AlwaysOn, content.as_str()))
                } else {
                    antigravity_rule_trigger(&content)
                }
            }
        };
        let (group, state) = match trigger {
            Err(reason) => (SourceGroup::Startup, SourceState::Excluded(reason)),
            Ok((AntigravityTrigger::AlwaysOn, text)) => {
                let (state, bytes) = antigravity_inline_state(text, &display, &mut warnings);
                sent_bytes += bytes;
                (SourceGroup::Startup, state)
            }
            Ok((AntigravityTrigger::ModelDecision(description), _)) => (
                SourceGroup::PathFiltered,
                SourceState::Relevant(if description.is_empty() {
                    "model_decision rule without a description: the prompt lists only its path, and the model reads it when relevant".into()
                } else {
                    format!(
                        "model_decision rule: the prompt lists its path and description, and the model reads it when relevant: {description}"
                    )
                }),
            ),
            Ok((AntigravityTrigger::Glob(globs), _)) => (
                SourceGroup::PathFiltered,
                SourceState::Nested(format!(
                    "glob rule for {}: documented to load when the agent works with matching files; agy 1.5.25 was not seen to load one",
                    if globs.is_empty() {
                        "no globs".to_owned()
                    } else {
                        globs.join(", ")
                    }
                )),
            ),
            Ok((AntigravityTrigger::Manual, _)) => (
                SourceGroup::PathFiltered,
                SourceState::Nested(
                    "manual rule: loads only when @-mentioned in the Antigravity IDE or App (documented); agy has no rule mentions".into(),
                ),
            ),
        };
        let row = AntigravityRow {
            source: antigravity_source(
                &candidate.path,
                &candidate.scope,
                group,
                state,
                content,
                paths,
                directory,
            ),
            block,
        };
        if existing.is_some() {
            rows[index] = row;
        } else {
            row_by_path.insert(candidate.path.clone(), index);
            rows.push(row);
        }
    }

    let held_back_reason = SourceState::Excluded(antigravity_held_back_reason());
    let held_back = rows
        .iter()
        .filter(|row| row.source.state == held_back_reason)
        .count();
    if held_back > 0 {
        warnings.push(format!(
            "Antigravity holds back {held_back} workspace source{} in an interactive session until {} is in trustedWorkspaces in ~/.gemini/antigravity-cli/settings.json; agy -p loads them anyway",
            if held_back == 1 { "" } else { "s" },
            directory.display()
        ));
    }
    let tokens = sent_bytes / ANTIGRAVITY_BYTES_PER_TOKEN;
    if tokens > ANTIGRAVITY_RULES_TOKEN_BUDGET {
        warnings.push(format!(
            "Antigravity's rules budget is about 20,000 tokens and the inline rules come to about {tokens} (estimated at 4 bytes per token): agy lists the largest files as path pointers instead, ~/.gemini files first"
        ));
    }

    // Prompt order: user_global as listed, the plugin block by path bytes, the rest by depth
    // and then path bytes.
    rows.sort_by_cached_key(|row| {
        let path = &row.source.path;
        let depth = if row.block == AntigravityBlock::Ordinary {
            path.components().count()
        } else {
            0
        };
        let label = if row.block == AntigravityBlock::UserGlobal {
            Vec::new()
        } else {
            antigravity_path_bytes(path).to_vec()
        };
        (row.block, depth, label)
    });
    let mut sources = rows.into_iter().map(|row| row.source).collect::<Vec<_>>();
    sort_sources(&mut sources);
    let startup = sources
        .iter()
        .filter(|source| {
            matches!(
                source.state,
                SourceState::Startup | SourceState::Truncated { .. }
            )
        })
        .count();
    consulted.sort();
    consulted.dedup();
    Audit {
        runtime: ContextRuntime::Antigravity,
        directory: directory.to_owned(),
        sources,
        summary: format!(
            "{startup} load at startup · prompt order: ~/.gemini user_global files, plugin rules, then other rules by depth"
        ),
        warnings,
        grok_hooks: None,
        antigravity_hooks: None,
        antigravity_plugins: None,
        compared_files: Vec::new(),
        watched_files: consulted,
    }
}

/// Files and rule folders whose change can change what Antigravity loads or runs for a launch in
/// `directory`, hook files included, or how its duplicate warnings name a plugin
/// (`import_manifest.json`), for the TUI's reload watch. Unsupported: files a manifest entry
/// names, and a `personal_customization_dir`, which are watched once a resolution consulted them
/// (`Audit::watched_files`).
pub(crate) fn antigravity_watch_paths(
    directory: &Path,
    paths: &Paths,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let home = antigravity_home(paths);
    let config = home.join("config");
    let mut files = antigravity_user_global_files(paths).to_vec();
    files.extend(
        [
            "rules.json",
            "plugins.json",
            "config.json",
            "hooks.json",
            ".migrated",
            "import_manifest.json",
        ]
        .map(|name| config.join(name)),
    );
    files.push(home.join("antigravity-cli/settings.json"));
    files.push(home.join("antigravity-cli/hooks.json"));
    files.push(home.join("hooks.json"));
    let mut rule_directories = vec![config.join("rules")];
    let mut plugin_roots = vec![config.join("plugins")];
    let (levels, root) = antigravity_walk(directory);
    files.push(root.join(".gemini/config.json"));
    for level in levels {
        files.extend(ANTIGRAVITY_INSTRUCTION_FILES.map(|name| level.join(name)));
        for dot in ANTIGRAVITY_DOT_DIRECTORIES {
            let dot = level.join(dot);
            files.extend(ANTIGRAVITY_INSTRUCTION_FILES.map(|name| dot.join(name)));
            files.extend(["rules.json", "plugins.json", "hooks.json"].map(|name| dot.join(name)));
            rule_directories.push(dot.join("rules"));
            plugin_roots.push(dot.join("plugins"));
        }
    }
    // A new plugin folder adds its paths, which changes the watch signature.
    for plugin in plugin_roots
        .iter()
        .flat_map(|plugins| antigravity_child_directories(plugins))
    {
        files.extend(ANTIGRAVITY_PLUGIN_MANIFESTS.map(|name| plugin.join(name)));
        files
            .extend(["rules.json", "hooks.json", "hooks/hooks.json"].map(|name| plugin.join(name)));
        rule_directories.push(plugin.join("rules"));
    }
    (files, rule_directories)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use tempfile::TempDir;

    const ALWAYS_ON: &str = "---\ntrigger: always_on\n---\nrule\n";

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn link(path: &Path, target: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(target, path).unwrap();
    }

    fn plugin(directory: &Path, name: &str, rules: &[&str]) {
        write(
            &directory.join("plugin.json"),
            &format!("{{\"name\": \"{name}\"}}"),
        );
        for rule in rules {
            write(&directory.join("rules").join(rule), ALWAYS_ON);
        }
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
            &serde_json::json!({ "trustedWorkspaces": [folder] }).to_string(),
        );
    }

    /// Labels as agy prints them: `user_global` for the named home files, else the path
    /// relative to `base`.
    fn labels(audit: &Audit, loaded: fn(&SourceState) -> bool, base: &Path) -> Vec<String> {
        audit
            .sources
            .iter()
            .filter(|source| loaded(&source.state))
            .map(|source| {
                if source.scope == "user" {
                    "user_global".into()
                } else {
                    source
                        .path
                        .strip_prefix(base)
                        .unwrap()
                        .display()
                        .to_string()
                }
            })
            .collect()
    }

    fn reason(audit: &Audit, path: &Path) -> String {
        match &audit
            .sources
            .iter()
            .find(|source| source.path == path)
            .unwrap_or_else(|| panic!("no row for {}", path.display()))
            .state
        {
            SourceState::Excluded(reason) | SourceState::Nested(reason) => reason.clone(),
            state => panic!("{} is {state:?}", path.display()),
        }
    }

    /// The fixture and expected prompt order were checked against the `systemInstruction` agy
    /// 1.5.25 sent for the same tree (offline capture, launch `r/sub`).
    #[test]
    fn antigravity_lists_sources_in_agy_prompt_order_with_both_dedupe_sets() {
        let temp = TempDir::new().unwrap();
        let fixture = fs::canonicalize(temp.path()).unwrap();
        let home = fixture.join("home");
        let paths = Paths::for_home(&home);
        let gemini = home.join(".gemini");
        let config = gemini.join("config");
        let root = fixture.join("r");
        let launch = root.join("sub");
        git_init(&root);
        fs::create_dir_all(&launch).unwrap();
        trust(&home, &launch);

        // user_global, with config/AGENTS.md a second path to GEMINI.md (dedupe set A).
        for name in ["AGENTS.md", "GEMINI.md", "config/GEMINI.md"] {
            write(&gemini.join(name), "home\n");
        }
        link(&config.join("AGENTS.md"), &gemini.join("GEMINI.md"));
        // Home rules: every trigger, plus files agy drops.
        write(&config.join("rules/g.md"), ALWAYS_ON);
        write(&config.join("rules/AGENTS.md"), "no frontmatter needed\n");
        write(
            &config.join("rules/hm.md"),
            "---\ntrigger: model_decision\ndescription: home decision\n---\nbody\n",
        );
        write(
            &config.join("rules/hglob.md"),
            "---\ntrigger: glob\nglobs: \"**/*.py\"\n---\nbody\n",
        );
        write(
            &config.join("rules/hman.md"),
            "---\ntrigger: manual\n---\nbody\n",
        );
        write(&config.join("rules/hnofm.md"), "body\n");
        write(
            &config.join("rules/hbad.md"),
            "---\ntrigger: alwaysOn\n---\nbody\n",
        );
        write(
            &config.join("rules.json"),
            r#"{"entries": [{"path": "shared"}]}"#,
        );
        write(&config.join("shared/s1.md"), ALWAYS_ON);
        // Home plugins: one shadowed by a workspace plugin, one turned off, one without a
        // manifest, and one with a standalone rules/AGENTS.md and a plugin rules.json.
        plugin(&config.join("plugins/hp"), "hp", &["a.md"]);
        plugin(&config.join("plugins/dup-home"), "dup", &["d.md"]);
        plugin(&config.join("plugins/off"), "off", &["o.md"]);
        write(&config.join("plugins/nomani/rules/n.md"), ALWAYS_ON);
        write(
            &config.join("plugins/pa/.gemini-plugin/plugin.json"),
            r#"{"name": "pa"}"#,
        );
        write(&config.join("plugins/pa/rules/AGENTS.md"), "plugin\n");
        write(
            &config.join("plugins/pa/rules.json"),
            r#"{"entries": [{"path": "extra"}]}"#,
        );
        write(&config.join("plugins/pa/extra/e.md"), ALWAYS_ON);
        write(
            &config.join("config.json"),
            r#"{"plugins": {"off": {"enabled": false}}}"#,
        );

        // The walk from the Git root to the launch directory.
        for relative in [
            "AGENTS.md",
            "GEMINI.md",
            "sub/AGENTS.md",
            ".agents/AGENTS.md",
            "_agent/GEMINI.md",
        ] {
            write(&root.join(relative), "project\n");
        }
        let big = (0..1100)
            .map(|line| format!("D3:r/sub/GEMINI.md line {line:05}\n"))
            .collect::<String>();
        write(&launch.join("GEMINI.md"), &big);
        for relative in [
            ".agent/rules/x.md",
            ".agents/rules/y.md",
            "sub/_agents/rules/z.md",
            "store/T1.md",
            "store/T2.md",
        ] {
            write(&root.join(relative), ALWAYS_ON);
        }
        write(
            &root.join(".agents/rules/md.md"),
            "---\ntrigger: model_decision\ndescription: project decision\n---\nbody\n",
        );
        // A trigger-less rule claims AGENTS.md's file first, so neither path loads.
        link(&root.join(".agents/rules/l.md"), &root.join("AGENTS.md"));
        write(&fixture.join("outside/o.md"), ALWAYS_ON);
        link(
            &root.join(".agents/rules/out.md"),
            &fixture.join("outside/o.md"),
        );
        write(
            &root.join(".agents/rules.json"),
            r#"{"entries": [{"path": "store"}]}"#,
        );
        // rules.json filters, the Git root fallback and inherits.
        write(
            &launch.join(".agents/rules.json"),
            r#"{"entries": [{"path": "inc", "include_only": ["x", "deep/z"]}, {"path": "rootonly"},
                {"path": "excl", "exclude": ["tmp-a"]}],
                "inherits": [{"path": "base/base.json", "exclude": ["i2"]}]}"#,
        );
        for relative in [
            "sub/inc/x.md",
            "sub/inc/y.md",
            "sub/inc/deep/z.md",
            "rootonly/f.md",
            "sub/excl/tmp-a.md",
            "sub/excl/keep.md",
            "inh/i1.md",
            "inh/i2.md",
        ] {
            write(&root.join(relative), ALWAYS_ON);
        }
        write(
            &launch.join("base/base.json"),
            r#"{"entries": [{"path": "inh"}]}"#,
        );
        write(
            &root.join(".gemini/config.json"),
            r#"{"personal_customization_dir": "people/me"}"#,
        );
        write(&root.join("people/me/AGENTS.md"), "personal\n");
        write(&root.join("people/me/.agents/rules/p.md"), ALWAYS_ON);
        // Workspace plugins: dup beats the home dup; a workspace plugin rule leaving the Git
        // root is skipped; plugins.json registers a plugin and filters a container.
        plugin(&root.join(".agents/plugins/dup"), "dup", &["w.md"]);
        link(
            &root.join(".agents/plugins/dup/rules/hg.md"),
            &config.join("rules/g.md"),
        );
        write(
            &root.join(".agents/plugins.json"),
            r#"{"entries": [{"path": "reg"}, {"path": "ext", "include_only": ["keep-me"]}]}"#,
        );
        plugin(&root.join("reg/regp"), "regp", &["r.md"]);
        plugin(&root.join("ext/keep-me"), "keep-me", &["k.md"]);
        plugin(&root.join("ext/drop-me"), "drop-me", &["dm.md"]);

        let audit = resolve_antigravity(&launch, &paths);
        let inline = |state: &SourceState| {
            matches!(state, SourceState::Startup | SourceState::Truncated { .. })
        };
        let r = |relative: &str| format!("r/{relative}");
        let h = |relative: &str| format!("home/.gemini/config/{relative}");
        let mut expected = vec!["user_global".to_owned(); 3];
        expected.extend([
            h("plugins/hp/rules/a.md"),
            h("plugins/pa/extra/e.md"),
            h("plugins/pa/rules/AGENTS.md"),
        ]);
        expected.extend(
            [
                ".agents/plugins/dup/rules/w.md",
                "ext/keep-me/rules/k.md",
                "reg/regp/rules/r.md",
                "GEMINI.md",
                ".agents/AGENTS.md",
                "_agent/GEMINI.md",
                "inh/i1.md",
                "rootonly/f.md",
                "store/T1.md",
                "store/T2.md",
                "sub/AGENTS.md",
                "sub/GEMINI.md",
                ".agent/rules/x.md",
                ".agents/rules/y.md",
                "people/me/AGENTS.md",
                "sub/excl/keep.md",
                "sub/inc/x.md",
            ]
            .map(r),
        );
        expected.extend([h("rules/AGENTS.md"), h("rules/g.md"), h("shared/s1.md")]);
        expected.extend(
            [
                "sub/_agents/rules/z.md",
                "sub/inc/deep/z.md",
                "people/me/.agents/rules/p.md",
            ]
            .map(r),
        );
        let actual = labels(&audit, inline, &fixture);
        assert_eq!(actual, expected);
        assert_eq!(
            labels(
                &audit,
                |state| matches!(state, SourceState::Relevant(_)),
                &fixture
            ),
            ["r/.agents/rules/md.md", "home/.gemini/config/rules/hm.md"]
        );
        assert!(matches!(
            audit
                .sources
                .iter()
                .find(|source| source.path == launch.join("GEMINI.md"))
                .unwrap()
                .state,
            SourceState::Truncated {
                included: 24_000,
                total: 33_000
            }
        ));

        for (path, needle) in [
            (config.join("AGENTS.md"), "same file as ~/.gemini/GEMINI.md"),
            (root.join("AGENTS.md"), "finds first and drops"),
            (
                root.join(".agents/rules/l.md"),
                "without a frontmatter trigger",
            ),
            (
                config.join("rules/hnofm.md"),
                "without a frontmatter trigger",
            ),
            (config.join("rules/hbad.md"), "trigger is alwaysOn"),
            (root.join(".agents/rules/out.md"), "outside the Git root"),
            (
                root.join(".agents/plugins/dup/rules/hg.md"),
                "outside the Git root",
            ),
            (config.join("plugins/dup-home/rules/d.md"), "shadowed by"),
            (config.join("plugins/off/rules/o.md"), "turned off"),
            (
                config.join("plugins/nomani/rules/n.md"),
                "not an Antigravity plugin",
            ),
            (config.join("rules/hglob.md"), "glob rule for **/*.py"),
            (config.join("rules/hman.md"), "@-mentioned"),
        ] {
            assert!(
                reason(&audit, &path).contains(needle),
                "{}: {}",
                path.display(),
                reason(&audit, &path)
            );
        }
        for skipped in [
            "sub/inc/y.md",
            "sub/excl/tmp-a.md",
            "inh/i2.md",
            "ext/drop-me/rules/dm.md",
        ] {
            assert!(
                audit
                    .sources
                    .iter()
                    .all(|source| source.path != root.join(skipped))
            );
        }
        assert!(
            audit
                .warnings
                .iter()
                .any(|warning| warning.contains("24,000-byte limit"))
        );
        assert!(
            audit
                .warnings
                .iter()
                .any(|warning| warning.contains("outside the Git root"))
        );
        assert!(
            !audit
                .warnings
                .iter()
                .any(|warning| warning.contains("trustedWorkspaces"))
        );
    }

    #[test]
    fn antigravity_holds_back_workspace_sources_until_the_exact_launch_directory_is_trusted() {
        let temp = TempDir::new().unwrap();
        let home = fs::canonicalize(temp.path()).unwrap();
        let paths = Paths::for_home(&home);
        let config = home.join(".gemini/config");
        let root = home.join("repo");
        let launch = root.join("sub");
        git_init(&root);
        write(&root.join("AGENTS.md"), "project\n");
        plugin(&root.join(".agents/plugins/twin"), "twin", &["ws.md"]);
        plugin(&config.join("plugins/twin"), "twin", &["home.md"]);
        write(&config.join("rules/g.md"), ALWAYS_ON);
        // Four large inline rules push the estimate past the rules budget.
        write(&home.join(".gemini/GEMINI.md"), "home\n");
        for index in 0..4 {
            write(
                &config.join(format!("rules/big{index}.md")),
                &format!("---\ntrigger: always_on\n---\n{}", "word\n".repeat(4_700)),
            );
        }
        fs::create_dir_all(&launch).unwrap();

        // A file a workspace manifest and a home manifest both name loads through the home
        // route while the workspace route is held back.
        write(&root.join("shared/single.md"), ALWAYS_ON);
        write(
            &root.join(".agents/rules.json"),
            r#"{"entries": [{"path": "shared/single.md"}]}"#,
        );
        write(
            &config.join("rules.json"),
            &serde_json::json!({ "entries": [{ "path": root.join("shared/single.md") }] })
                .to_string(),
        );
        // So does a plugin folder that a workspace and a home plugins.json both register.
        plugin(&root.join("shared/p"), "p", &["p.md"]);
        write(
            &root.join(".agents/plugins.json"),
            r#"{"entries": [{"path": "shared/p"}]}"#,
        );
        write(
            &config.join("plugins.json"),
            &serde_json::json!({ "entries": [{ "path": root.join("shared/p") }] }).to_string(),
        );
        // Trusting the Git root does not trust its subfolder.
        trust(&home, &root);
        let audit = resolve_antigravity(&launch, &paths);
        for path in [
            root.join("AGENTS.md"),
            root.join(".agents/plugins/twin/rules/ws.md"),
        ] {
            assert!(reason(&audit, &path).contains("agy -p loads it anyway"));
        }
        // With the workspace plugin held back, the home plugin of the same name loads.
        let home_rule = config.join("plugins/twin/rules/home.md");
        let loads = |audit: &Audit, path: &Path| {
            audit
                .sources
                .iter()
                .any(|source| source.path == path && source.state == SourceState::Startup)
        };
        assert!(loads(&audit, &home_rule));
        assert!(loads(&audit, &config.join("rules/g.md")));
        assert!(loads(&audit, &root.join("shared/single.md")));
        assert!(loads(&audit, &root.join("shared/p/rules/p.md")));
        assert!(
            audit
                .warnings
                .iter()
                .any(|warning| warning.contains("holds back 2 workspace sources"))
        );
        assert!(
            audit
                .warnings
                .iter()
                .any(|warning| warning.contains("rules budget"))
        );

        trust(&home, &launch);
        let audit = resolve_antigravity(&launch, &paths);
        assert!(loads(&audit, &root.join("AGENTS.md")));
        assert!(reason(&audit, &home_rule).contains("shadowed by"));
        assert!(
            !audit
                .warnings
                .iter()
                .any(|warning| warning.contains("holds back"))
        );
    }

    /// Each case was checked against the prompt agy 1.5.25 sent for the same files.
    #[test]
    fn antigravity_reads_rule_frontmatter_as_yaml() {
        let trigger = |header: &str| {
            antigravity_rule_trigger(&format!("---\n{header}\n---\nbody\n")).map(|(trigger, _)| {
                match trigger {
                    AntigravityTrigger::AlwaysOn => "always_on".to_owned(),
                    AntigravityTrigger::ModelDecision(description) => {
                        format!("model_decision: {description}")
                    }
                    AntigravityTrigger::Glob(globs) => format!("glob: {}", globs.join(",")),
                    AntigravityTrigger::Manual => "manual".to_owned(),
                }
            })
        };
        for header in [
            "trigger: always_on # comment",
            "trigger : always_on",
            "  trigger: always_on",
            "\"trigger\": always_on",
        ] {
            assert_eq!(trigger(header).as_deref(), Ok("always_on"), "{header}");
        }
        assert_eq!(
            trigger("trigger: model_decision\ndescription: >\n  First line\n  Second line")
                .as_deref(),
            Ok("model_decision: First line Second line")
        );
        assert_eq!(
            trigger("trigger: glob\nglobs: [\"*.py\", \"*.rs\"]").as_deref(),
            Ok("glob: *.py,*.rs")
        );
        for header in [
            "trigger: manual\ntrigger: always_on",
            "trigger: alwaysOn",
            "other: x",
        ] {
            assert!(trigger(header).is_err(), "{header}");
        }
        let (_, body) =
            antigravity_rule_trigger("\r\n---\r\ntrigger: always_on\r\n---\r\nbody\r\n").unwrap();
        assert_eq!(body, "body\r\n");
    }

    /// Each fixture mirrors one the d2 review captured from agy 1.5.25 (launch at the Git root).
    #[test]
    fn antigravity_matches_agy_for_shared_paths_byte_order_filters_and_personal_folder() {
        let temp = TempDir::new().unwrap();
        let fixture = fs::canonicalize(temp.path()).unwrap();
        let home = fixture.join("home");
        let paths = Paths::for_home(&home);
        let root = fixture.join("r");
        git_init(&root);
        trust(&home, &root);
        // A manifest names a workspace plugin's rule: it stays in the plugin block.
        write(&root.join("AGENTS.md"), "project\n");
        plugin(&root.join(".agents/plugins/p"), "p", &["a.md"]);
        // Byte order puts `a-x` before `a/` and `a-b/x.md` before `a/x.md`.
        plugin(&root.join(".agents/plugins/a"), "a", &["a.md"]);
        plugin(&root.join(".agents/plugins/a-x"), "a-x", &["a.md"]);
        write(&root.join("a/x.md"), ALWAYS_ON);
        write(&root.join("a-b/x.md"), ALWAYS_ON);
        // Direct entries answer to filters and must be Markdown; `.` and `..` leave the label.
        write(&root.join("shared/single.md"), ALWAYS_ON);
        write(&root.join(".agents/rules/text.txt"), ALWAYS_ON);
        write(&root.join("another/b.md"), ALWAYS_ON);
        write(&root.join("shared/c.md"), ALWAYS_ON);
        write(
            &root.join(".agents/rules.json"),
            r#"{"entries": [{"path": ".agents/plugins/p/rules/a.md"}, {"path": "a"}, {"path": "a-b"},
                {"path": ".agents/rules/text.txt"}, {"path": "shared/single.md", "exclude": ["single"]},
                {"path": "shared/../another/b.md"}, {"path": "shared/./c.md"}]}"#,
        );
        // A workspace plugin linked outside the Git root does not take its name from a home
        // plugin.
        plugin(&fixture.join("outside/twin"), "twin", &["outside.md"]);
        link(
            &root.join(".agents/plugins/twin"),
            &fixture.join("outside/twin"),
        );
        plugin(
            &home.join(".gemini/config/plugins/twin"),
            "twin",
            &["home.md"],
        );
        // The personal folder adds its plugins; its manifests resolve against the Git root only.
        write(
            &root.join(".gemini/config.json"),
            r#"{"personal_customization_dir": "people/me"}"#,
        );
        plugin(&root.join("people/me/.agents/plugins/pd"), "pd", &["a.md"]);
        write(&root.join("people/me/mine.md"), ALWAYS_ON);
        write(&root.join("from-root.md"), ALWAYS_ON);
        write(
            &root.join("people/me/.agents/rules.json"),
            r#"{"entries": [{"path": "mine.md"}, {"path": "from-root.md"}]}"#,
        );
        for name in ["filtered", "kept", "also-filtered"] {
            plugin(&root.join("store").join(name), name, &["r.md"]);
        }
        write(
            &root.join(".agents/plugins.json"),
            r#"{"entries": [{"path": "store/filtered", "exclude": ["filtered"]},
                {"path": "store/kept", "include_only": ["kept"]},
                {"path": "store/also-filtered", "include_only": ["other"]}]}"#,
        );
        // Files that send no bytes do not load; whitespace does.
        write(&home.join(".gemini/GEMINI.md"), "");
        write(&root.join("GEMINI.md"), "   \n\n");
        write(
            &root.join(".agents/rules/empty.md"),
            "---\ntrigger: always_on\n---\n",
        );

        let audit = resolve_antigravity(&root, &paths);
        let inline = |state: &SourceState| {
            matches!(state, SourceState::Startup | SourceState::Truncated { .. })
        };
        assert_eq!(
            labels(&audit, inline, &fixture),
            [
                "home/.gemini/config/plugins/twin/rules/home.md",
                "r/.agents/plugins/a-x/rules/a.md",
                "r/.agents/plugins/a/rules/a.md",
                "r/.agents/plugins/p/rules/a.md",
                "r/people/me/.agents/plugins/pd/rules/a.md",
                "r/store/kept/rules/r.md",
                "r/AGENTS.md",
                "r/GEMINI.md",
                "r/from-root.md",
                "r/a-b/x.md",
                "r/a/x.md",
                "r/another/b.md",
                "r/shared/c.md",
            ]
        );
        for empty in [
            home.join(".gemini/GEMINI.md"),
            root.join(".agents/rules/empty.md"),
        ] {
            assert!(
                audit
                    .sources
                    .iter()
                    .any(|source| source.path == empty && source.state == SourceState::Empty)
            );
        }
        // Registered plugins' manifests are watched even though no default plugins/ holds them.
        assert!(
            audit
                .watched_files
                .contains(&root.join("store/kept/plugin.json"))
        );
    }
}
