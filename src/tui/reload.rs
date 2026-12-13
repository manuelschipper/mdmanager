use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use walkdir::WalkDir;

use super::inspection::{
    InspectionInput, InstructionInspection, observe_global_owned_files, same_file_through_folders,
};
use crate::config::{GlobalConfig, Paths};
use crate::context::antigravity::antigravity_watch_paths;
use crate::context::codex_hooks::CODEX_HOOK_FILES;
use crate::context::codex_plugins::{codex_plugin_cache, codex_plugin_manifest_candidates};
use crate::context::grok::{
    GROK_DOT_CLAUDE_CANDIDATES, GROK_INSTRUCTION_CANDIDATES, grok_extra_rule_dirs, grok_home,
};
use crate::context::grok_desktop::{GROK_DESKTOP_WALK_IGNORE_FILES, grok_desktop_home_rules};
use crate::context::grok_hooks::{
    GROK_HOOK_FILES, GROK_PLUGIN_DIRECTORIES, GROK_PLUGIN_MANIFESTS, GROK_PROJECT_HOOK_DIRECTORY,
    grok_plugin_watch_paths,
};
use crate::context::hook_report::{HookReport, resolve_hook_report};
use crate::context::{
    Audit, ContextRuntime, ContextSource, NestedAgentsMd, SourceGroup, SourceState,
    claude_config_dir, claude_filename_matches, claude_settings_files, codex_home, codex_settings,
    is_rule_path, pi_agent_dir,
};
use crate::deploy;
use crate::git_worktree::Topology;
use crate::local::LocalRepository;
use crate::project::Workspace;

const AUTO_RELOAD_INTERVAL: Duration = Duration::from_secs(1);

/// Paths the watch signature covers, copied from the session's accepted observations so the
/// reload worker can hash them.
pub(super) struct WatchInput {
    paths: Paths,
    directory: PathBuf,
    known: Vec<WatchedPath>,
}

/// One path the accepted generation depends on: a file's content, or a folder's existence.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum WatchedPath {
    File(PathBuf),
    Folder(PathBuf),
}

impl WatchInput {
    pub(super) fn new(inspection: &InstructionInspection, paths: &Paths) -> Self {
        Self {
            known: known_paths(inspection),
            ..Self::before_discovery(paths, &inspection.context.directory)
        }
    }

    // Before the first discovery no file has been observed yet.
    fn before_discovery(paths: &Paths, directory: &Path) -> Self {
        Self {
            paths: paths.clone(),
            directory: directory.to_owned(),
            known: Vec::new(),
        }
    }
}

/// Every path the accepted generation read or looked for: Context sources and their imports,
/// the files the duplicate-instruction check compared, such as Claude's nested `@` imports, the
/// files the hook report read or looked for, and each file its inspection observed, such as
/// Project, Local and Global targets, Sections, and open documents; and the folders whose
/// existence the audit or the hook report depends on.
fn known_paths(inspection: &InstructionInspection) -> Vec<WatchedPath> {
    let mut known = inspection
        .context
        .sources
        .iter()
        .flat_map(|source| std::iter::once(&source.path).chain(&source.imports))
        .chain(&inspection.context.compared_files)
        .chain(&inspection.context.watched_files)
        .chain(
            inspection
                .context
                .hooks
                .iter()
                .flat_map(|hooks| &hooks.files)
                .map(|file| &file.path),
        )
        .chain(
            inspection
                .hook_report
                .iter()
                .flat_map(|report| &report.watched_files),
        )
        .chain(inspection.files.keys())
        .cloned()
        .map(WatchedPath::File)
        .chain(
            inspection
                .context
                .watched_folders
                .iter()
                .chain(
                    inspection
                        .hook_report
                        .iter()
                        .flat_map(|report| &report.watched_folders),
                )
                .cloned()
                .map(WatchedPath::Folder),
        )
        .collect::<Vec<_>>();
    known.sort();
    known.dedup();
    known
}

// A path counts only as a file discovery could read, so a missing path, a directory, and a
// directory's own metadata all hash alike.
fn hash_file(path: &Path, hasher: &mut DefaultHasher) {
    let Ok(metadata) = fs::metadata(path) else {
        // A dangling link still records where it points.
        if fs::symlink_metadata(path).is_ok() {
            path.hash(hasher);
            fs::read_link(path).ok().hash(hasher);
        }
        return;
    };
    if metadata.is_dir() {
        return;
    }
    hash_file_metadata(path, &metadata, hasher);
}

fn hash_file_metadata(path: &Path, metadata: &fs::Metadata, hasher: &mut DefaultHasher) {
    path.hash(hasher);
    // The resolved path changes when a linked directory anywhere above the file is
    // retargeted, whatever the new file's metadata.
    fs::canonicalize(path).ok().hash(hasher);
    fs::read_link(path).ok().hash(hasher);
    metadata.len().hash(hasher);
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .hash(hasher);
}

fn hash_known(path: &WatchedPath) -> u64 {
    let mut hasher = DefaultHasher::new();
    match path {
        WatchedPath::File(path) => hash_file(path, &mut hasher),
        WatchedPath::Folder(path) => path.is_dir().hash(&mut hasher),
    }
    hasher.finish()
}

// Every file below the managed settings drop-in directory.
fn hash_all(root: &Path, hasher: &mut DefaultHasher) {
    for entry in WalkDir::new(root).into_iter().flatten() {
        hash_file(entry.path(), hasher);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum WatchTree {
    ClaudeDescendants,
    ClaudeRules,
    /// Grok's rule directories: top-level `*.md` files in any letter case, no subdirectories,
    /// and in a `.cursor/rules` folder also Cursor's `*.mdc`.
    GrokRules,
    /// The Grok Build desktop app's `.cursor/rules` folders: `*.mdc` files in any letter case,
    /// and the ignore files its ripgrep walk honours, at any depth.
    GrokDesktopRules,
    /// Grok's `hooks/` directories: top-level `*.json` files, no subdirectories.
    GrokHooks,
    /// Folders of Grok plugins: each subfolder's manifests (`GROK_PLUGIN_MANIFESTS`) and
    /// `hooks/hooks.json`.
    GrokPlugins,
    /// Antigravity's `rules/` folders: the names of top-level `*.md` files, no subdirectories.
    AntigravityRules,
    /// Claude's `skills/` folders: each subfolder's `SKILL.md`, and a skills-dir plugin's
    /// `.claude-plugin/plugin.json` and `hooks/hooks.json`.
    ClaudeSkills,
    /// Claude's `agents/` folders: top-level `*.md` files, no subdirectories.
    ClaudeAgents,
}

impl WatchTree {
    fn follows_directory_link(self, path: &Path) -> bool {
        self != Self::ClaudeDescendants || is_rule_path(path)
    }
}

#[derive(Default)]
pub(super) struct DirectoryListings {
    previous: HashMap<(WatchTree, PathBuf), DirectoryListing>,
    current: HashMap<(WatchTree, PathBuf), DirectoryListing>,
}

#[derive(PartialEq)]
struct DirectoryStamp {
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

impl DirectoryStamp {
    fn new(metadata: &fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

struct DirectoryListing {
    stamp: Option<DirectoryStamp>,
    directories: Vec<PathBuf>,
    candidates: Vec<PathBuf>,
}

impl DirectoryListing {
    fn read(
        directory: &Path,
        root: &Path,
        tree: WatchTree,
        stamp: Option<DirectoryStamp>,
    ) -> Option<Self> {
        let mut listing = Self {
            stamp,
            directories: Vec::new(),
            candidates: Vec::new(),
        };
        let rule_extension = match tree {
            WatchTree::ClaudeRules | WatchTree::AntigravityRules => Some("md"),
            WatchTree::ClaudeAgents => Some("md"),
            WatchTree::GrokRules
            | WatchTree::GrokDesktopRules
            | WatchTree::GrokHooks
            | WatchTree::GrokPlugins
            | WatchTree::ClaudeSkills => None,
            WatchTree::ClaudeDescendants => is_rule_path(directory).then_some("md"),
        };
        for entry in fs::read_dir(directory).ok()? {
            let Ok((path, kind)) = entry.and_then(|entry| Ok((entry.path(), entry.file_type()?)))
            else {
                // Give the next check a chance to list a partially read directory again.
                listing.stamp = None;
                continue;
            };
            let name = path.file_name().unwrap();
            if tree == WatchTree::ClaudeDescendants
                && (name == ".git" || directory == root && name == ".claude")
            {
                continue;
            }
            if tree == WatchTree::GrokPlugins {
                // A plugin's files are rechecked every time, so edits inside a plugin count
                // without relisting the folder.
                if kind.is_dir() || kind.is_symlink() {
                    for manifest in GROK_PLUGIN_MANIFESTS {
                        listing.candidates.push(path.join(manifest));
                    }
                    listing.candidates.push(path.join("hooks/hooks.json"));
                }
                continue;
            }
            if tree == WatchTree::ClaudeSkills {
                // Like plugins: a skill's frontmatter and a skills-dir plugin's hook files are
                // rechecked every time.
                if kind.is_dir() || kind.is_symlink() {
                    listing.candidates.push(path.join("SKILL.md"));
                    listing
                        .candidates
                        .push(path.join(".claude-plugin/plugin.json"));
                    listing.candidates.push(path.join("hooks/hooks.json"));
                }
                continue;
            }
            // A linked rule directory can appear even while this listing stays unchanged.
            if !matches!(
                tree,
                WatchTree::GrokRules
                    | WatchTree::GrokHooks
                    | WatchTree::AntigravityRules
                    | WatchTree::ClaudeAgents
            ) && (kind.is_dir() || kind.is_symlink() && tree.follows_directory_link(&path))
            {
                listing.directories.push(path.clone());
            }
            let candidate = if tree == WatchTree::GrokRules {
                path.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("md")
                        || extension.eq_ignore_ascii_case("mdc")
                            && directory.ends_with(".cursor/rules")
                })
            } else if tree == WatchTree::GrokDesktopRules {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("mdc"))
                    || GROK_DESKTOP_WALK_IGNORE_FILES
                        .iter()
                        .any(|ignore| name == *ignore)
            } else if tree == WatchTree::GrokHooks {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            } else if let Some(extension) = rule_extension {
                path.extension().is_some_and(|value| value == extension)
            } else {
                directory != root
                    && (["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"]
                        .iter()
                        .any(|candidate| name.eq_ignore_ascii_case(candidate))
                        || is_grok_desktop_subfolder_rule(&path)
                        || name == ".cursorignore"
                        || GROK_DESKTOP_WALK_IGNORE_FILES
                            .iter()
                            .any(|ignore| name == *ignore))
            };
            if candidate && (kind.is_file() || kind.is_symlink()) {
                listing.candidates.push(path);
            }
        }
        listing.directories.sort();
        listing.candidates.sort();
        Some(listing)
    }
}

impl DirectoryListings {
    // Check each directory's metadata even when its ancestors' listings are unchanged. Keep
    // only subdirectories and potential instruction files, and recheck those files every time.
    fn hash_tree(
        &mut self,
        root: &Path,
        tree: WatchTree,
        hasher: &mut DefaultHasher,
        includes: impl Fn(&Path) -> bool,
    ) {
        let mut pending = vec![root.to_owned()];
        while let Some(directory) = pending.pop() {
            let Ok(mut metadata) = fs::symlink_metadata(&directory) else {
                continue;
            };
            if metadata.is_symlink() {
                if directory != root && !tree.follows_directory_link(&directory) {
                    continue;
                }
                let (Ok(target), Ok(resolved)) =
                    (fs::canonicalize(&directory), fs::metadata(&directory))
                else {
                    continue;
                };
                if directory
                    .ancestors()
                    .skip(1)
                    .take_while(|ancestor| ancestor.starts_with(root))
                    .any(|ancestor| fs::canonicalize(ancestor).is_ok_and(|path| path == target))
                {
                    continue;
                }
                metadata = resolved;
            }
            if !metadata.is_dir() {
                continue;
            }
            let key = (tree, directory);
            let stamp = DirectoryStamp::new(&metadata);
            let listing = self
                .current
                .remove(&key)
                .or_else(|| self.previous.remove(&key))
                .filter(|listing| stamp.is_some() && listing.stamp == stamp)
                .or_else(|| DirectoryListing::read(&key.1, root, tree, stamp));
            let Some(listing) = listing else {
                continue;
            };
            for path in &listing.candidates {
                // Antigravity rule files are hashed by name: while Antigravity is selected each
                // loaded rule is a known path, and its edits count there.
                if tree == WatchTree::AntigravityRules {
                    path.hash(hasher);
                    continue;
                }
                if includes(path)
                    && let Ok(metadata) = fs::metadata(path)
                    && metadata.is_file()
                {
                    hash_file_metadata(path, &metadata, hasher);
                }
            }
            pending.extend(listing.directories.iter().rev().cloned());
            self.current.insert(key, listing);
        }
    }

    fn finish_check(&mut self) {
        self.previous.clear();
        std::mem::swap(&mut self.current, &mut self.previous);
    }
}

/// Watched state: one hash over the locations discovery probes, and one hash per file the
/// accepted generation knows. Per-file hashes let a finished Claude descendant scan or a runtime
/// switch add the files it newly knows while each file already known keeps the hash accepted
/// with its observation, so an edit made since then is still a difference.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct WatchSignature {
    candidates: u64,
    known: BTreeMap<WatchedPath, u64>,
}

impl WatchSignature {
    /// Hashed before a refresh reads disk. Accepting a refresh with this signature, rather than
    /// one taken after discovery, keeps an edit that lands while discovery runs a difference
    /// for the next check.
    fn observe(input: &WatchInput, listings: &mut DirectoryListings) -> Self {
        Self {
            candidates: hash_candidates(&input.paths, &input.directory, listings),
            known: input
                .known
                .iter()
                .map(|path| (path.clone(), hash_known(path)))
                .collect(),
        }
    }

    /// The signature before the session's first discovery, when no file is known yet.
    pub(super) fn startup(
        paths: &Paths,
        directory: &Path,
        listings: &mut DirectoryListings,
    ) -> Self {
        Self::observe(&WatchInput::before_discovery(paths, directory), listings)
    }

    /// The signature for observations that know `known`: paths this signature hashed keep
    /// that hash, and only newly known paths are hashed now.
    fn extended(&self, known: &[WatchedPath]) -> Self {
        Self {
            candidates: self.candidates,
            known: known
                .iter()
                .map(|path| {
                    let hash = self
                        .known
                        .get(path)
                        .copied()
                        .unwrap_or_else(|| hash_known(path));
                    (path.clone(), hash)
                })
                .collect(),
        }
    }

    pub(super) fn observe_known(&mut self, inspection: &InstructionInspection) {
        *self = self.extended(&known_paths(inspection));
    }
}

/// Whether `path` is a `.mdc` rule below a `.cursor/rules` folder, which the Grok Build desktop
/// app's subfolder walk reads.
fn is_grok_desktop_subfolder_rule(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".mdc"))
        && path
            .components()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| {
                pair[0].as_os_str().eq_ignore_ascii_case(".cursor")
                    && pair[1].as_os_str().eq_ignore_ascii_case("rules")
            })
}

/// Names Claude, Codex, Grok or Pi look for in the launch directory and every ancestor.
const ANCESTOR_CANDIDATES: [&str; 12] = [
    "AGENTS.override.md",
    "AGENTS.md",
    "AGENTS.MD",
    "Agents.md",
    "AGENT.md",
    "CLAUDE.md",
    "CLAUDE.MD",
    "Claude.md",
    "CLAUDE.local.md",
    ".claude/CLAUDE.md",
    ".claude/CLAUDE.local.md",
    ".claude/AGENTS.md",
];

/// Files and trees discovery looks for where it looks for them, whether or not they exist yet,
/// so creating one is noticed. Files the accepted generation already knows are hashed
/// separately.
fn hash_candidates(paths: &Paths, directory: &Path, listings: &mut DirectoryListings) -> u64 {
    let mut hasher = DefaultHasher::new();
    hash_file(&paths.config, &mut hasher);
    hash_file(&deploy::state_path(paths), &mut hasher);
    for section in GlobalConfig::declared_section_paths(paths) {
        hash_file(&section, &mut hasher);
    }
    if let Ok(repository) = LocalRepository::discover(directory, paths) {
        hash_file(&repository.local_manifest_path(), &mut hasher);
        hash_file(&repository.state_path, &mut hasher);
    }

    let claude_config = claude_config_dir(paths);
    let codex_home = codex_home(paths);
    let codex = codex_settings(&codex_home);
    let pi_agent = pi_agent_dir(paths);
    for path in [
        paths.claude_managed.join("CLAUDE.md"),
        claude_config.join("CLAUDE.md"),
        codex_home.join("AGENTS.override.md"),
        codex_home.join("AGENTS.md"),
        codex_home.join("config.toml"),
        pi_agent.join("AGENTS.override.md"),
        pi_agent.join("AGENTS.md"),
        pi_agent.join("AGENTS.MD"),
        pi_agent.join("CLAUDE.md"),
        pi_agent.join("CLAUDE.MD"),
    ] {
        hash_file(&path, &mut hasher);
    }
    listings.hash_tree(
        &claude_config.join("rules"),
        WatchTree::ClaudeRules,
        &mut hasher,
        |_| true,
    );
    // Grok's settings and trust, and each home root's named files and rules.
    let grok_home = grok_home(paths);
    hash_file(&grok_home.join("config.toml"), &mut hasher);
    hash_file(&grok_home.join("trusted_folders.toml"), &mut hasher);
    for root in [
        grok_home,
        paths.home.join(".claude"),
        paths.home.join(".cursor"),
    ] {
        for name in GROK_INSTRUCTION_CANDIDATES
            .iter()
            .chain(&GROK_DOT_CLAUDE_CANDIDATES)
        {
            hash_file(&root.join(name), &mut hasher);
        }
        listings.hash_tree(
            &root.join("rules"),
            WatchTree::GrokRules,
            &mut hasher,
            |_| true,
        );
    }
    for directory in grok_extra_rule_dirs(paths) {
        listings.hash_tree(&directory, WatchTree::GrokRules, &mut hasher, |_| true);
    }
    // Grok's hook files and plugins at home, by name and metadata only: the reload worker
    // reads and parses them during a refresh.
    let grok_home = crate::context::grok::grok_home(paths);
    listings.hash_tree(
        &grok_home.join("hooks"),
        WatchTree::GrokHooks,
        &mut hasher,
        |_| true,
    );
    for plugins in [
        grok_home.join("plugins"),
        grok_home.join("installed-plugins"),
        paths.home.join(".claude/plugins"),
    ] {
        listings.hash_tree(&plugins, WatchTree::GrokPlugins, &mut hasher, |_| true);
    }
    hash_file(
        &grok_home.join("installed-plugins/registry.json"),
        &mut hasher,
    );
    // Codex's plugin cache by folder name, and each version folder's manifests: a new version
    // folder, or a manifest written into one, changes which hook files a plugin loads.
    for entry in WalkDir::new(codex_plugin_cache(paths))
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_dir())
    {
        entry.path().hash(&mut hasher);
        if entry.depth() == 3 {
            for manifest in codex_plugin_manifest_candidates(entry.path()) {
                hash_file(&manifest, &mut hasher);
            }
        }
    }
    for path in GROK_HOOK_FILES
        .iter()
        .map(|name| paths.home.join(name))
        .chain(grok_plugin_watch_paths(paths))
    {
        hash_file(&path, &mut hasher);
    }
    // Antigravity's home and walk files, hook files, rule folders and plugin manifests.
    let (antigravity_files, antigravity_rules) = antigravity_watch_paths(directory, paths);
    for path in &antigravity_files {
        hash_file(path, &mut hasher);
    }
    for rules in &antigravity_rules {
        listings.hash_tree(rules, WatchTree::AntigravityRules, &mut hasher, |_| true);
    }
    // Claude's settings chain includes the main checkout's local settings from a linked
    // worktree; new managed drop-ins join it.
    for path in claude_settings_files(directory, paths) {
        hash_file(&path, &mut hasher);
    }
    hash_all(
        &paths.claude_managed.join("managed-settings.d"),
        &mut hasher,
    );
    // Claude's hooks also come from its plugin registry and from skills, skills-dir plugins and
    // agents; a selected plugin's files are known paths once Claude's audit read them.
    for registry in ["installed_plugins.json", "known_marketplaces.json"] {
        hash_file(&claude_config.join("plugins").join(registry), &mut hasher);
    }
    for root in [claude_config.clone(), directory.join(".claude")] {
        listings.hash_tree(
            &root.join("skills"),
            WatchTree::ClaudeSkills,
            &mut hasher,
            |_| true,
        );
        listings.hash_tree(
            &root.join("agents"),
            WatchTree::ClaudeAgents,
            &mut hasher,
            |_| true,
        );
    }

    for ancestor in directory.ancestors() {
        for name in ANCESTOR_CANDIDATES {
            hash_file(&ancestor.join(name), &mut hasher);
        }
        listings.hash_tree(
            &ancestor.join(".claude/rules"),
            WatchTree::ClaudeRules,
            &mut hasher,
            |_| true,
        );
        // Grok reads top-level Markdown rules from all three runtimes' rule directories, and
        // Cursor's `.mdc` rules from `.cursor/rules`.
        for rules in [".grok/rules", ".claude/rules", ".cursor/rules"] {
            listings.hash_tree(
                &ancestor.join(rules),
                WatchTree::GrokRules,
                &mut hasher,
                |_| true,
            );
        }
        // The Grok Build desktop app reads `.mdc` rules at any depth of each `.cursor/rules`, in
        // walks that honour the ignore files of every folder above them.
        for folder in [ancestor.to_owned(), ancestor.join(".cursor")] {
            for name in GROK_DESKTOP_WALK_IGNORE_FILES {
                hash_file(&folder.join(name), &mut hasher);
            }
        }
        listings.hash_tree(
            &ancestor.join(".cursor/rules"),
            WatchTree::GrokDesktopRules,
            &mut hasher,
            |_| true,
        );
        // Grok's project hook files.
        for name in GROK_HOOK_FILES {
            hash_file(&ancestor.join(name), &mut hasher);
        }
        listings.hash_tree(
            &ancestor.join(GROK_PROJECT_HOOK_DIRECTORY),
            WatchTree::GrokHooks,
            &mut hasher,
            |_| true,
        );
    }

    // A marker appearing or disappearing changes the resolved root. Missing markers leave
    // Codex reading fallback filenames only in the launch directory.
    let codex_root = codex.project_root(directory);
    codex_root.hash(&mut hasher);
    for ancestor in directory.ancestors() {
        for name in &codex.fallback_names {
            hash_file(&ancestor.join(name), &mut hasher);
        }
        // A new `.codex/` folder adds a Codex project layer and its hook files; files of
        // existing layers are known once a Codex audit consulted them.
        let dot_codex = ancestor.join(".codex");
        dot_codex.is_dir().hash(&mut hasher);
        for name in CODEX_HOOK_FILES {
            hash_file(&dot_codex.join(name), &mut hasher);
        }
        if ancestor == codex_root {
            break;
        }
    }

    // A repository created or removed changes Grok's project root, Project discovery and the
    // subfolder scope.
    let worktree = crate::git_worktree::worktree_root(directory).ok();
    worktree.hash(&mut hasher);
    // Grok reads .cursorrules from the worktree root only, skips project files the root's
    // .gitignore ignores, and reads project plugins from the root.
    let project_root = worktree.as_deref().unwrap_or(directory);
    for name in [".cursorrules", ".gitignore"] {
        hash_file(&project_root.join(name), &mut hasher);
    }
    for plugins in GROK_PLUGIN_DIRECTORIES {
        listings.hash_tree(
            &project_root.join(plugins),
            WatchTree::GrokPlugins,
            &mut hasher,
            |_| true,
        );
    }
    // Project discovery looks for a manifest from the launch directory up to the worktree root.
    let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_owned());
    for ancestor in canonical.ancestors() {
        hash_file(&ancestor.join(".mdmanager/project.toml"), &mut hasher);
        if worktree.as_deref() == Some(ancestor) {
            break;
        }
    }
    // Watch each declared entry even when the Project fails to load, so a repaired Section
    // triggers a reload. Only watch file metadata for destinations inside .mdmanager/.
    for section in crate::project::declared_sections(directory) {
        section.path.hash(&mut hasher);
        fs::symlink_metadata(&section.path)
            .map(|metadata| metadata.file_type().is_symlink())
            .ok()
            .hash(&mut hasher);
        fs::read_link(&section.path).ok().hash(&mut hasher);
        section.resolved.hash(&mut hasher);
        if let Some(resolved) = section.resolved
            && !section.outside
        {
            hash_file(&resolved, &mut hasher);
        }
    }
    // Subfolder discovery reloads only inside Git worktrees.
    if worktree.is_some() {
        let agents_md = NestedAgentsMd::new(directory, paths);
        listings.hash_tree(
            directory,
            WatchTree::ClaudeDescendants,
            &mut hasher,
            |path| {
                is_rule_path(path)
                    || claude_filename_matches(path, "CLAUDE.md")
                    || claude_filename_matches(path, "CLAUDE.local.md")
                    || agents_md.reports(directory, path)
                    // The Grok Build desktop app reads every subfolder AGENTS.md and
                    // `.cursor/rules` rule of a Git workspace, steered by the ignore files of its
                    // subfolders; a subfolder's `.cursorignore` can hide the named files below it.
                    || path.file_name().is_some_and(|name| {
                        name == "AGENTS.md"
                            || name == ".cursorignore"
                            || GROK_DESKTOP_WALK_IGNORE_FILES.iter().any(|ignore| name == *ignore)
                    })
                    || is_grok_desktop_subfolder_rule(path)
            },
        );
    }
    listings.finish_check();
    hasher.finish()
}

#[cfg(test)]
pub(super) fn current_watch_signature(input: &WatchInput) -> WatchSignature {
    let mut topology = Topology::default();
    topology.scope(|| WatchSignature::observe(input, &mut DirectoryListings::default()))
}

/// One refresh generation of Project, Local and Global discovery, Context resolution and
/// inspection, observed together off the input thread.
pub(super) struct Observations {
    pub(super) project: Option<Workspace>,
    pub(super) project_error: Option<String>,
    pub(super) project_root: PathBuf,
    pub(super) global: Option<GlobalConfig>,
    pub(super) global_error: Option<String>,
    pub(super) global_active_profile: Option<String>,
    pub(super) local_repository: Option<LocalRepository>,
    pub(super) global_sources: Vec<(ContextRuntime, ContextSource)>,
    // Its `context` is the selected runtime's Audit, before any Claude descendant scan.
    pub(super) inspection: InstructionInspection,
    // The watch signature of these observations' own inputs, hashed before discovery read them.
    pub(super) signature: WatchSignature,
}

impl Observations {
    /// Discovers one generation. `hook_report` is this generation's hook report, resolved by
    /// the caller or carried from the accepted generation when no file changed; `None` leaves
    /// it to a later check, as startup does so Home draws without waiting for hook scans.
    #[expect(
        clippy::too_many_arguments,
        reason = "one generation's inputs, each from a different owner"
    )]
    pub(super) fn discover(
        paths: &Paths,
        directory: &Path,
        runtime: ContextRuntime,
        global: Option<GlobalConfig>,
        global_error: Option<String>,
        document_paths: &[PathBuf],
        baseline: &WatchSignature,
        hook_report: Option<Arc<HookReport>>,
    ) -> Self {
        let (project, project_error) = match Workspace::discover(directory) {
            Ok(project) => (project, None),
            Err(error) => (None, Some(error)),
        };
        let worktree_root = crate::git_worktree::worktree_root(directory).ok();
        let project_root = project.as_ref().map_or_else(
            || worktree_root.unwrap_or_else(|| directory.to_owned()),
            |project| project.root.clone(),
        );
        let local_repository = LocalRepository::discover(directory, paths).ok();
        let (global_active_profile, global_error) =
            match global.as_ref().map_or(Ok(None), deploy::active_profile) {
                Ok(profile) => (profile, global_error),
                Err(error) => (None, Some(error)),
            };
        let global_sources = discovered_global_sources(
            paths,
            directory,
            global.as_ref(),
            global_active_profile.as_deref(),
        );
        let global_owned_files = observe_global_owned_files(
            paths,
            global.as_ref(),
            global_active_profile.as_deref(),
            &global_sources,
        );
        let mut context = Audit::resolve(runtime, directory, paths, global.as_ref());
        // The runtime's hooks come from this generation's hook report, labeled as the Hooks grid
        // labels them, and its watch lists cover the files and folders they depend on. Without
        // a report (startup), App fills them in when it accepts the report.
        if let Some(report) = &hook_report {
            context.add_report_hooks(report);
        }
        if runtime == ContextRuntime::Antigravity {
            context.add_antigravity_plugins(paths);
        }
        let mut inspection = InstructionInspection::observe(&InspectionInput {
            context: &context,
            global: &global,
            global_active_profile: &global_active_profile,
            global_error: &global_error,
            global_sources: &global_sources,
            global_owned_files: &global_owned_files,
            local_repository: &local_repository,
            project: &project,
            project_error: &project_error,
            project_root: &project_root,
            document_paths: document_paths.iter().map(PathBuf::as_path).collect(),
        });
        inspection.hook_report = hook_report;
        let signature = baseline.extended(&known_paths(&inspection));
        Self {
            project,
            project_error,
            project_root,
            global,
            global_error,
            global_active_profile,
            local_repository,
            global_sources,
            inspection,
            signature,
        }
    }
}

fn discovered_global_sources(
    paths: &Paths,
    directory: &Path,
    global: Option<&GlobalConfig>,
    active_profile: Option<&str>,
) -> Vec<(ContextRuntime, ContextSource)> {
    let configured = global.map_or_else(Vec::new, |global| {
        let ids: Vec<&str> = match active_profile {
            Some(profile) => global
                .profile_target_names(profile)
                .map(|ids| ids.collect())
                .unwrap_or_default(),
            None => global.target_names().collect(),
        };
        ids.into_iter()
            .filter_map(|id| global.target_path(id).ok())
            .collect::<Vec<_>>()
    });
    let mut seen = HashSet::new();
    ContextRuntime::ALL
        .into_iter()
        // Resolving Antigravity's plugins and rules on every refresh would slow every runtime
        // switch, so the overview lists only a configured Antigravity Global target, no other
        // Antigravity home files.
        .filter(|runtime| *runtime != ContextRuntime::Antigravity)
        .flat_map(|runtime| {
            // Both Grok Build apps load every home source they find, named files and rules alike.
            let every_home_source =
                matches!(runtime, ContextRuntime::Grok | ContextRuntime::GrokDesktop);
            // The desktop model walks every folder of the workspace, its Git subfolders included;
            // the rows need only its home rules.
            let sources = if runtime == ContextRuntime::GrokDesktop {
                grok_desktop_home_rules(directory, paths)
            } else {
                Audit::resolve_sources(runtime, directory, paths, None).sources
            };
            sources
                .into_iter()
                .filter(move |source| {
                    (source.scope == "user" || every_home_source && source.scope == "user rule")
                        && source.group == SourceGroup::Startup
                        && matches!(
                            source.state,
                            SourceState::Startup
                                | SourceState::SelectedEmpty
                                | SourceState::Truncated { .. }
                        )
                })
                .take(if every_home_source { usize::MAX } else { 1 })
                .map(move |source| (runtime, source))
        })
        // A configured target's row shows it, also when the runtime reaches the same file
        // through a symlinked runtime folder.
        .filter(|(_, source)| {
            !configured
                .iter()
                .any(|path| *path == source.path || same_file_through_folders(path, &source.path))
                && seen.insert(source.path.clone())
        })
        .collect()
}

/// What the session asks the reload worker to check, taken from its accepted observations.
pub(super) struct RefreshRequest {
    pub(super) watch: WatchInput,
    pub(super) runtime: ContextRuntime,
    // Open and historical documents, observed again by a refresh.
    pub(super) document_paths: Vec<PathBuf>,
    // The accepted hook report, which a refresh that finds no change carries forward; `None`
    // until the first check resolves one.
    pub(super) hook_report: Option<Arc<HookReport>>,
}

struct Finished {
    topology: Topology,
    listings: DirectoryListings,
    // The watch signature differed from the compared one, or there was none to compare.
    changed: bool,
    observations: Option<Observations>,
    // A hook report resolved by a check that found no change and refreshed nothing else, with
    // the signature extended by the files it read.
    hook_report: Option<(Arc<HookReport>, WatchSignature)>,
}

/// Compares the watch signature with `signature` and refreshes when it changed or `force`
/// asks; without a signature it refreshes unconditionally. Every runtime's hooks are resolved
/// again only when a file changed or none were resolved yet, so a runtime switch reuses them.
fn check(
    request: RefreshRequest,
    signature: Option<WatchSignature>,
    force: bool,
    mut topology: Topology,
    mut listings: DirectoryListings,
) -> Finished {
    let kept = topology.revalidate(&request.watch.directory);
    let baseline = topology.scope(|| WatchSignature::observe(&request.watch, &mut listings));
    let changed = signature.is_none_or(|signature| baseline != signature);
    let directory = &request.watch.directory;
    let paths = &request.watch.paths;
    if !changed && !force {
        let hook_report = request.hook_report.is_none().then(|| {
            let report = Arc::new(topology.scope(|| resolve_hook_report(directory, paths)));
            let mut known = request.watch.known.clone();
            known.extend(report.watched_files.iter().cloned().map(WatchedPath::File));
            known.extend(
                report
                    .watched_folders
                    .iter()
                    .cloned()
                    .map(WatchedPath::Folder),
            );
            known.sort();
            known.dedup();
            let signature = baseline.extended(&known);
            (report, signature)
        });
        return Finished {
            topology,
            listings,
            changed,
            observations: None,
            hook_report,
        };
    }
    let observations = Some({
        // A refresh for a disk change asks Git once for its generation instead of trusting
        // answers kept between quiet checks; answers this check already asked for again are this
        // generation's. A forced refresh that found no change, such as a runtime switch, keeps
        // the answers the quiet checks still trust, so it starts no Git process.
        if kept && changed {
            topology.forget();
        }
        topology.scope(|| {
            let hook_report = match &request.hook_report {
                Some(report) if !changed => report.clone(),
                _ => Arc::new(resolve_hook_report(directory, paths)),
            };
            let (global, global_error) = if paths.config.exists() {
                match GlobalConfig::load(paths) {
                    Ok(global) => (Some(global), None),
                    Err(error) => (None, Some(error)),
                }
            } else {
                (None, None)
            };
            Observations::discover(
                paths,
                directory,
                request.runtime,
                global,
                global_error,
                &request.document_paths,
                &baseline,
                Some(hook_report),
            )
        })
    });
    Finished {
        topology,
        listings,
        changed,
        observations,
        hook_report: None,
    }
}

/// How a refresh the session asked for is announced once accepted. Requests merged before the
/// worker starts keep the louder notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RefreshNotice {
    /// The session announces the change itself, such as a saved render mode.
    Quiet,
    /// Announces a disk change only when the files the accepted generation knew changed since
    /// it was accepted, such as an edit just before a runtime switch.
    WhenChanged,
}

struct Pending {
    generation: u64,
    runtime: ContextRuntime,
    // `None` is the session's periodic watch check, which refreshes only for a disk change.
    requested: Option<RefreshNotice>,
    receiver: Receiver<Finished>,
}

/// A worker result the session accepted.
pub(super) enum Refreshed {
    /// A new generation; `notify` announces a detected disk change.
    Observations {
        observations: Box<Observations>,
        notify: bool,
    },
    /// The first hook report, from a check that found nothing else to refresh.
    HookReport(Arc<HookReport>),
}

/// Runs watch checks and refreshes on a worker thread, at most one at a time, and hands the
/// session only results that are still current.
pub(super) struct ReloadWatcher {
    pub(super) signature: WatchSignature,
    topology: Topology,
    listings: DirectoryListings,
    // Raised by every started check and every explicit refresh request; a result is current only
    // while its generation is the latest.
    generation: u64,
    pending: Option<Pending>,
    // A refresh the session asked for, and how its acceptance is announced.
    requested: Option<RefreshNotice>,
    last_watch: Instant,
}

impl ReloadWatcher {
    pub(super) fn new(
        signature: WatchSignature,
        topology: Topology,
        listings: DirectoryListings,
    ) -> Self {
        Self {
            signature,
            topology,
            listings,
            generation: 0,
            pending: None,
            requested: None,
            last_watch: Instant::now(),
        }
    }

    /// Git answers of the accepted generation, for discovery the session runs itself.
    pub(super) fn topology(&mut self) -> &mut Topology {
        &mut self.topology
    }

    /// Discards any running check and refreshes as soon as the worker is free.
    pub(super) fn request_refresh(&mut self, notice: RefreshNotice) {
        self.generation += 1;
        self.requested = Some(
            self.requested
                .map_or(notice, |requested| requested.max(notice)),
        );
    }

    pub(super) fn due(&self) -> bool {
        self.pending.is_none()
            && (self.requested.is_some() || self.last_watch.elapsed() >= AUTO_RELOAD_INTERVAL)
    }

    pub(super) fn start(&mut self, mut request: RefreshRequest) {
        let requested = self.requested.take();
        if requested == Some(RefreshNotice::WhenChanged) {
            // A switched-to runtime's placeholder knows fewer files; compare the files the
            // accepted generation knew, so an edit to one of them is still a difference.
            request.watch.known = self.signature.known.keys().cloned().collect();
        }
        let signature = (requested != Some(RefreshNotice::Quiet)).then(|| self.signature.clone());
        let force = requested.is_some();
        let topology = self.topology.clone();
        let listings = std::mem::take(&mut self.listings);
        let runtime = request.runtime;
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(check(request, signature, force, topology, listings));
        });
        self.generation += 1;
        self.pending = Some(Pending {
            generation: self.generation,
            runtime,
            requested,
            receiver,
        });
    }

    /// Returns a refresh that finishes within `wait` while it is current: the session still
    /// shows `runtime` and requested no newer generation since the check started. A hook report
    /// from a check that found no change holds for every runtime and generation, so a runtime
    /// switch during the first hook scan does not discard it.
    pub(super) fn poll(&mut self, runtime: ContextRuntime, wait: Duration) -> Option<Refreshed> {
        let finished = match self.pending.as_ref()?.receiver.recv_timeout(wait) {
            Ok(finished) => Some(finished),
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => None,
        };
        let pending = self.pending.take()?;
        self.last_watch = Instant::now();
        let finished = finished?;
        if let Some((report, signature)) = finished.hook_report {
            self.topology = finished.topology;
            self.listings = finished.listings;
            self.signature = signature;
            return Some(Refreshed::HookReport(report));
        }
        if pending.generation != self.generation || pending.runtime != runtime {
            return None;
        }
        self.topology = finished.topology;
        self.listings = finished.listings;
        let observations = finished.observations?;
        self.signature = observations.signature.clone();
        let notify = pending.requested != Some(RefreshNotice::Quiet) && finished.changed;
        Some(Refreshed::Observations {
            observations: Box::new(observations),
            notify,
        })
    }

    /// Whether a check should start now: one is due, or the session has no hook report yet.
    pub(super) fn due_with(&self, hook_report_missing: bool) -> bool {
        self.due() || (hook_report_missing && self.pending.is_none())
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fixture, global_fixture};
    use super::super::*;
    use super::*;
    use std::fs;
    use std::process::Command;

    use tempfile::TempDir;

    #[test]
    fn watcher_ignores_runtime_session_churn() {
        let (home, repository, _paths, mut app) = fixture();
        let watch = app.watch_input();
        let mut listings = DirectoryListings::default();
        let topology = app.watcher.topology();
        let mut signature = || topology.scope(|| WatchSignature::observe(&watch, &mut listings));
        let initial = signature();
        let transcript = home
            .path()
            .join(".claude/projects/session/transcript.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(transcript, "session output\n").unwrap();
        assert_eq!(signature(), initial);

        // Files no discovery reads change their directories' metadata, not the signature.
        let rules = repository.path().join(".claude/rules");
        fs::create_dir_all(&rules).unwrap();
        fs::write(rules.join("seed.md"), "rule\n").unwrap();
        fs::create_dir_all(repository.path().join(".cursor/rules")).unwrap();
        fs::create_dir_all(repository.path().join("notes/deep/existing")).unwrap();
        let before_churn = signature();
        for churn in [
            "notes/build.log",
            "__pycache__/x.pyc",
            ".AGENTS.md.swp",
            ".venv/lib/settings.json",
            ".swarmr/report.md",
            ".claude/rules/.seed.md.swp",
            // Each rule directory loads only its runtimes' rule formats.
            ".claude/rules/cursor-format.mdc",
            ".grok/rules/cursor-format.mdc",
            // Grok reads only top-level rules.
            ".grok/rules/nested/deep.md",
            ".cursor/rules/notes.txt",
            // Runtime-like names count only where a resolver looks for them.
            ".swarmr/reviews/.cursorrules",
            ".swarmr/reviews/.mdmanager/build.log",
            ".swarmr/reviews/.claude/settings.json",
            // Grok reads only top-level JSON hook files.
            ".grok/hooks/nested/guard.json",
            ".grok/hooks/notes.txt",
            // Claude reads a skill's SKILL.md and top-level agent files only.
            ".claude/skills/sk/notes.md",
            ".claude/agents/nested/deep.md",
            // Antigravity reads only top-level `.md` rules, with a lowercase extension.
            ".agents/rules/nested/deep.md",
            "_agent/rules/upper.MD",
        ] {
            let path = repository.path().join(churn);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "churn\n").unwrap();
            assert_eq!(signature(), before_churn, "{churn}");
            fs::remove_file(&path).unwrap();
            assert_eq!(signature(), before_churn, "{churn}");
        }
        // Creating or removing a rule directory that holds no supported rule is churn too.
        let cursor = repository.path().join(".cursor");
        fs::remove_dir_all(&cursor).unwrap();
        assert_eq!(signature(), before_churn);
        fs::create_dir_all(cursor.join("rules")).unwrap();
        fs::write(cursor.join("rules/first.txt"), "churn\n").unwrap();
        assert_eq!(signature(), before_churn);
        fs::remove_dir_all(&cursor).unwrap();

        // Claude's subfolder scan reports instructions inside dependency and build directories.
        // Grok reads Markdown rules from every runtime's rule directory and skips ignored files.
        for nested in [
            "notes/deep/existing/CLAUDE.md",
            "node_modules/a/CLAUDE.md",
            "target/a/CLAUDE.md",
            ".grok/rules/grok.md",
            ".cursor/rules/grok.md",
            ".cursor/rules/cursor.mdc",
            // The Grok Build desktop app reads `.mdc` rules at any depth, also in subfolders.
            ".cursor/rules/nested/old.mdc",
            "app/.cursor/rules/team/ui.mdc",
            // ...in walks that honour ignore files inside and above the rule folders.
            ".cursor/rules/.gitignore",
            ".cursor/.ignore",
            "app/sub/.rgignore",
            // A subfolder's `.cursorignore` hides the desktop app's named files below it.
            "packages/a/.cursorignore",
            ".gitignore",
            // Grok's project hook files and plugins.
            ".grok/hooks/guard.json",
            ".cursor/hooks.json",
            ".grok/plugins/team/hooks/hooks.json",
            ".claude/plugins/team/plugin.json",
            ".grok/plugins/team/.grok-plugin/plugin.json",
            ".claude/plugins/team/.claude-plugin/plugin.json",
            // Antigravity's walk files, dot-directory rules and manifests.
            "GEMINI.md",
            "_agents/GEMINI.md",
            ".agent/rules/team.md",
            ".agents/rules.json",
            ".agents/plugins.json",
            // Antigravity's workspace hook files.
            ".agents/hooks.json",
            "_agent/hooks.json",
        ] {
            let nested = repository.path().join(nested);
            fs::create_dir_all(nested.parent().unwrap()).unwrap();
            fs::write(&nested, "# Nested\n").unwrap();
            let with_nested = signature();
            assert_ne!(with_nested, before_churn, "{nested:?}");
            fs::remove_file(&nested).unwrap();
            assert_eq!(signature(), before_churn);
        }

        for global in [
            ".grok/rules/team.md",
            ".grok/rules/upper.MD",
            ".cursor/rules/mdmanager.mdc",
            ".grok/trusted_folders.toml",
            ".grok/hooks/user.json",
            ".cursor/hooks.json",
            ".grok/installed-plugins/registry.json",
            ".grok/plugins/team/hooks/hooks.json",
            ".claude/plugins/team/hooks/hooks.json",
            ".grok/plugins/team/.claude-plugin/plugin.json",
            ".claude/plugins/team/.grok-plugin/plugin.json",
            ".gemini/GEMINI.md",
            ".gemini/config/rules/team.md",
            ".gemini/config/config.json",
            ".gemini/antigravity-cli/settings.json",
            ".gemini/config/hooks.json",
            ".gemini/config/.migrated",
            ".gemini/hooks.json",
            ".gemini/antigravity-cli/hooks.json",
            ".gemini/config/plugins/team/hooks.json",
        ] {
            let global = home.path().join(global);
            fs::create_dir_all(global.parent().unwrap()).unwrap();
            fs::write(&global, "# Global\n").unwrap();
            assert_ne!(signature(), before_churn, "{global:?}");
            fs::remove_file(&global).unwrap();
            assert_eq!(signature(), before_churn);
        }

        let instruction = home.path().join(".claude/CLAUDE.md");
        fs::write(instruction, "# Global instructions\n").unwrap();
        assert_ne!(signature(), initial);
    }

    #[test]
    fn runtime_switches_accept_only_the_selected_runtime() {
        let (_home, repository, _paths, mut app) = fixture();
        fs::write(repository.path().join("AGENTS.md"), "# Changed\n").unwrap();
        app.watcher.request_refresh(RefreshNotice::WhenChanged);
        app.poll_reload();
        assert!(app.watcher.is_pending());
        let index = |runtime| {
            ContextRuntime::ALL
                .iter()
                .position(|candidate| *candidate == runtime)
                .unwrap()
        };
        // Rapid switches while the Claude check runs; each switch resolves nothing itself.
        for runtime in [
            ContextRuntime::Pi,
            ContextRuntime::Codex,
            ContextRuntime::Pi,
        ] {
            app.select_runtime(index(runtime));
            assert!(app.context.resolving);
            assert_eq!(app.inspection.context.runtime, runtime);
            assert!(app.inspection.context.sources.is_empty());
            app.poll_reload();
        }
        // The Claude and Codex checks finish but are discarded; only Pi's audit is accepted.
        let mut accepted = Vec::new();
        while app.context.resolving {
            std::thread::yield_now();
            if app.poll_reload() {
                accepted.push(app.inspection.context.runtime);
            }
        }
        assert_eq!(accepted, [ContextRuntime::Pi]);
        assert!(!app.inspection.context.sources.is_empty());
        // The discarded check never reported the edit, so the switch's refresh announces it.
        assert!(matches!(app.message, Some((true, _))));
        assert_eq!(
            app.watcher.signature,
            current_watch_signature(&app.watch_input())
        );
        // With disk unchanged, a switch is not announced as a disk change.
        app.clear_message();
        app.select_runtime_resolved(index(ContextRuntime::Codex));
        assert_eq!(app.inspection.context.runtime, ContextRuntime::Codex);
        assert!(app.message.is_none());
    }

    #[test]
    fn watcher_tracks_instruction_names_from_configuration_and_filesystem_case() {
        let (home, repository, _paths, app) = fixture();
        let codex = home.path().join(".codex");
        fs::create_dir_all(&codex).unwrap();
        fs::write(
            codex.join("config.toml"),
            "project_doc_fallback_filenames = [\"PROJECT_GUIDE.md\"]\n",
        )
        .unwrap();
        let nested = repository.path().join("nested");
        fs::create_dir(&nested).unwrap();
        // Codex reads fallback names only from its project root down to the launch directory.
        for (created, read) in [
            (repository.path().join("PROJECT_GUIDE.md"), true),
            (nested.join("PROJECT_GUIDE.md"), false),
            (
                repository.path().join(".swarmr/reviews/PROJECT_GUIDE.md"),
                false,
            ),
        ] {
            let before = current_watch_signature(&app.watch_input());
            fs::create_dir_all(created.parent().unwrap()).unwrap();
            fs::write(&created, "created\n").unwrap();
            assert_eq!(
                current_watch_signature(&app.watch_input()) != before,
                read,
                "{created:?}"
            );
        }

        // Claude's subfolder scan accepts another spelling only where the filesystem resolves
        // it to CLAUDE.md.
        let before = current_watch_signature(&app.watch_input());
        fs::write(nested.join("ClAuDe.md"), "mixed case\n").unwrap();
        let case_insensitive = nested.join("CLAUDE.md").exists();
        assert_eq!(
            current_watch_signature(&app.watch_input()) != before,
            case_insensitive
        );
    }

    #[test]
    fn watcher_tracks_codex_fallbacks_on_the_resolved_chain() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let root = workspace.path().join("project");
        let launch = root.join("sub");
        fs::create_dir_all(&launch).unwrap();
        let paths = Paths::for_home(home.path());
        let codex = codex_home(&paths);
        fs::create_dir(&codex).unwrap();
        fs::write(
            codex.join("config.toml"),
            "project_root_markers = [\".codex-root\"]\nproject_doc_fallback_filenames = [\"GUIDE.md\"]\n",
        )
        .unwrap();
        let app = App::new_at(paths, None, launch.clone()).unwrap();
        let signature = || current_watch_signature(&app.watch_input());
        let markerless = signature();
        let ancestor = root.join("GUIDE.md");
        fs::write(&ancestor, "# Ancestor\n").unwrap();
        assert_eq!(signature(), markerless);
        fs::write(launch.join("GUIDE.md"), "# Launch\n").unwrap();
        let launch_only = signature();
        assert_ne!(launch_only, markerless);
        let marker = root.join(".codex-root");
        fs::write(&marker, "").unwrap();
        let with_marker = signature();
        assert_ne!(with_marker, launch_only);
        fs::write(&ancestor, "# Changed ancestor\n").unwrap();
        assert_ne!(signature(), with_marker);
        fs::remove_file(&marker).unwrap();
        assert_eq!(signature(), launch_only);
        // A new project `.codex/` folder adds a Codex layer, and its hooks.json new hooks.
        let dot_codex = launch.join(".codex");
        fs::create_dir(&dot_codex).unwrap();
        let with_layer = signature();
        assert_ne!(with_layer, launch_only);
        fs::write(dot_codex.join("hooks.json"), "{}").unwrap();
        assert_ne!(signature(), with_layer);
        // A plugin version folder installed before its manifest changes again once the
        // manifest is written.
        let version = codex.join("plugins/cache/mkt/demo/1.0.0");
        fs::create_dir_all(&version).unwrap();
        let without_manifest = signature();
        fs::create_dir_all(version.join(".codex-plugin")).unwrap();
        fs::write(version.join(".codex-plugin/plugin.json"), "{}").unwrap();
        assert_ne!(signature(), without_manifest);
    }

    #[cfg(unix)]
    #[test]
    fn watcher_follows_linked_claude_directories_like_the_rule_resolver() {
        use std::os::unix::fs::symlink;

        let (_home, repository, _paths, mut app) = fixture();
        let external = TempDir::new().unwrap();
        let first = external.path().join("first");
        let second = external.path().join("second");
        fs::create_dir_all(first.join("rules")).unwrap();
        fs::create_dir_all(second.join("rules")).unwrap();
        fs::write(second.join("rules/retargeted.md"), "rule\n").unwrap();
        let link = repository.path().join(".claude");
        symlink(&first, &link).unwrap();

        let before = current_watch_signature(&app.watch_input());
        fs::write(first.join("rules/added.md"), "rule\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);

        // The resolver skips no directory inside a rule tree.
        let before = current_watch_signature(&app.watch_input());
        fs::create_dir_all(first.join("rules/node_modules")).unwrap();
        fs::write(first.join("rules/node_modules/new-rule.md"), "rule\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);

        let before = current_watch_signature(&app.watch_input());
        let staged = repository.path().join(".claude-next");
        symlink(&second, &staged).unwrap();
        fs::rename(&staged, &link).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);

        // A retarget to a rule tree with the same names, sizes and times still counts.
        let third = external.path().join("third");
        fs::create_dir_all(third.join("rules")).unwrap();
        let original = second.join("rules/retargeted.md");
        let copy = third.join("rules/retargeted.md");
        fs::write(&copy, "rule\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(fs::metadata(&original).unwrap().modified().unwrap())
            .unwrap();
        let before = current_watch_signature(&app.watch_input());
        symlink(&third, &staged).unwrap();
        fs::rename(&staged, &link).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);

        // A linked directory with no supported rule changes nothing the resolver reads.
        let before = current_watch_signature(&app.watch_input());
        let empty = external.path().join("empty");
        fs::create_dir(&empty).unwrap();
        symlink(&empty, third.join("rules/linked-empty")).unwrap();
        assert_eq!(current_watch_signature(&app.watch_input()), before);

        // A cached nested rule tree must probe a link again when its target appears, and
        // identify cycles without losing rules in the same directory.
        let nested = repository.path().join("sub/.claude/rules");
        fs::create_dir_all(&nested).unwrap();
        let target = external.path().join("future");
        symlink(&target, nested.join("shared")).unwrap();
        let watch = app.watch_input();
        let mut listings = DirectoryListings::default();
        let topology = app.watcher.topology();
        let mut signature = || topology.scope(|| WatchSignature::observe(&watch, &mut listings));
        let before = signature();
        fs::create_dir_all(target.join("deep")).unwrap();
        symlink(&nested, target.join("deep/loop")).unwrap();
        assert_eq!(signature(), before);
        let linked_rule = target.join("deep/added.md");
        fs::write(&linked_rule, "# Nested rule\n").unwrap();
        let added = signature();
        assert_ne!(added, before);
        fs::write(&linked_rule, "# Edited nested rule\n").unwrap();
        assert_ne!(signature(), added);
        fs::remove_file(&linked_rule).unwrap();
        assert_eq!(signature(), before);
    }

    #[test]
    fn refresh_accepts_the_state_hashed_before_discovery() {
        let (_home, repository, paths, app) = fixture();
        let baseline = current_watch_signature(&app.watch_input());
        // An edit that lands while discovery runs must still differ at the next check.
        fs::write(
            repository.path().join("AGENTS.md"),
            "# Edited mid-refresh\n",
        )
        .unwrap();
        let observations = Observations::discover(
            &paths,
            &app.inspection.context.directory,
            app.context.audit.runtime,
            None,
            None,
            &[],
            &baseline,
            None,
        );
        assert_eq!(observations.signature, baseline);
        let refreshed = WatchInput::new(&observations.inspection, &paths);
        assert_ne!(current_watch_signature(&refreshed), observations.signature);
    }

    #[test]
    fn non_git_watcher_tracks_project_sections() {
        let home = TempDir::new().unwrap();
        let directory = TempDir::new().unwrap();
        fs::write(directory.path().join("AGENTS.md"), "# Agents\n").unwrap();
        crate::project::adopt(directory.path(), "agents").unwrap();
        let mut app = App::new_at(
            Paths::for_home(home.path()),
            None,
            directory.path().to_owned(),
        )
        .unwrap();
        let section = app
            .project
            .as_ref()
            .unwrap()
            .section_path("agents")
            .unwrap();
        assert!(crate::git_worktree::worktree_root(directory.path()).is_err());
        let before = current_watch_signature(&app.watch_input());
        fs::write(&section, "# Edited Section\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        assert_eq!(
            app.project
                .as_ref()
                .unwrap()
                .section_content("agents")
                .map(AsRef::as_ref),
            Some("# Edited Section\n")
        );
    }

    #[test]
    fn watcher_widens_to_subfolders_when_a_repository_is_created() {
        let home = TempDir::new().unwrap();
        let directory = TempDir::new().unwrap();
        let mut app = App::new_at(
            Paths::for_home(home.path()),
            None,
            directory.path().to_owned(),
        )
        .unwrap();
        let before = current_watch_signature(&app.watch_input());
        crate::git_worktree::git(directory.path(), &["init", "-q"]).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        let before = current_watch_signature(&app.watch_input());
        fs::create_dir(directory.path().join("sub")).unwrap();
        fs::write(directory.path().join("sub/CLAUDE.md"), "# Sub\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
    }

    // A Project whose Section name no subfolder rule matches, so only Project discovery reads it.
    fn common_project(root: &Path) {
        fs::create_dir_all(root.join(".mdmanager/sections")).unwrap();
        fs::write(root.join(".mdmanager/sections/common.md"), "# Common\n").unwrap();
        fs::write(
            root.join(".mdmanager/project.toml"),
            "format = 1\n[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n\n[targets.agents]\nsections = [\"common\"]\n",
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn project_section_recovers_from_a_missing_or_escaping_entry() {
        use super::super::tests::{draw, open_library};

        let (_home, repository, _paths, mut app) = fixture();
        common_project(repository.path());
        app.reload_from_disk();
        let project = app.project.as_ref().unwrap();
        let manifest = project.manifest_path.clone();
        let section = project.section_path("common").unwrap();
        let content = fs::read_to_string(&section).unwrap();
        fs::remove_file(&section).unwrap();
        app.reload_from_disk();
        assert!(app.project_error.is_some());
        // Restoring the Section is a change while the Project still fails to load.
        fs::write(&section, content).unwrap();
        assert_ne!(
            current_watch_signature(&app.watch_input()),
            app.watcher.signature
        );
        app.reload_from_disk();
        assert!(app.project_error.is_none());
        open_library(&mut app);
        enter(&mut app);
        assert_eq!(app.searchable_text().as_deref(), Some("# Common\n"));

        // A Section linked outside `.mdmanager/` fails to load; its target's contents are never
        // read or watched, but replacing the link still recovers.
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("common.md");
        fs::write(&target, "# Outside\n").unwrap();
        let staged = section.with_extension("next");
        std::os::unix::fs::symlink(&target, &staged).unwrap();
        fs::rename(&staged, &section).unwrap();
        assert_ne!(
            current_watch_signature(&app.watch_input()),
            app.watcher.signature
        );
        app.reload_from_disk();
        let diagnostic = Workspace::load(&manifest).unwrap_err();
        assert_eq!(
            app.section_document(&section, Some("common")),
            Err(diagnostic)
        );
        assert!(app.searchable_text().is_none());
        let screen = draw(&mut app);
        assert!(screen.contains("project Section"));
        assert!(!screen.contains("Outside"));
        assert!(!app.inspection.files.contains_key(&section));
        fs::write(&target, "# Outside, edited\n").unwrap();
        assert_eq!(
            current_watch_signature(&app.watch_input()),
            app.watcher.signature
        );

        app.open(View::Info {
            kind: DiagnosticKind::Global,
            title: "Global Instructions unavailable".into(),
            text: String::new(),
        });
        app.reload_from_disk();
        assert!(!app.inspection.files.contains_key(&section));
        app.back();
        assert!(app.searchable_text().is_none());

        fs::write(&staged, "# Restored Section\n").unwrap();
        fs::rename(&staged, &section).unwrap();
        assert_ne!(
            current_watch_signature(&app.watch_input()),
            app.watcher.signature
        );
        app.reload_from_disk();
        assert!(app.project_error.is_none());
        assert_eq!(
            app.searchable_text().as_deref(),
            Some("# Restored Section\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn watcher_follows_a_linked_state_directory() {
        use std::os::unix::fs::symlink;

        let (home, _repository, paths, app) = fixture();
        let external = TempDir::new().unwrap();
        for name in ["first", "second"] {
            fs::create_dir(external.path().join(name)).unwrap();
            fs::write(external.path().join(name).join("state.toml"), name).unwrap();
        }
        fs::create_dir_all(&paths.data_dir).unwrap();
        symlink(external.path().join("first"), &paths.state_dir).unwrap();
        let before = current_watch_signature(&app.watch_input());
        let staged = home.path().join("state-next");
        symlink(external.path().join("second"), &staged).unwrap();
        fs::rename(&staged, &paths.state_dir).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
    }

    #[test]
    fn watcher_only_tracks_shared_data_used_by_global_and_local() {
        let (_home, _repository, paths, mut app) = global_fixture();
        let signature = |app: &App| current_watch_signature(&app.watch_input());
        let initial = signature(&app);
        for name in [
            "state/debug.log",
            "backups/claude.bak",
            "projects/other/scratch.json",
        ] {
            let path = paths.data_dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            for content in ["created", "edited"] {
                fs::write(&path, content).unwrap();
                assert_eq!(signature(&app), initial, "{path:?}");
            }
            fs::remove_file(path).unwrap();
            assert_eq!(signature(&app), initial);
        }
        let local = app.local_repository.as_ref().unwrap();
        for path in [
            deploy::state_path(&paths),
            local.local_manifest_path(),
            local.state_path.clone(),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "created").unwrap();
            let created = signature(&app);
            assert_ne!(created, initial, "{path:?}");
            fs::write(&path, "edited state").unwrap();
            assert_ne!(signature(&app), created, "{path:?}");
            fs::remove_file(path).unwrap();
            assert_eq!(signature(&app), initial);
        }

        let section = app.global.as_ref().unwrap().section_path("common").unwrap();
        let content = fs::read_to_string(&section).unwrap();
        fs::remove_file(&section).unwrap();
        app.reload_from_disk();
        assert!(app.global_error.is_some());
        fs::write(&section, content).unwrap();
        assert_ne!(signature(&app), app.watcher.signature);
        app.reload_from_disk();
        assert!(app.global_error.is_none());
    }

    #[test]
    fn context_changes_keep_pending_edits_to_known_files() {
        let (_home, repository, _paths, mut app) = fixture();
        // An edit lands before the next check, then the runtime switch adds new Context files.
        fs::write(
            repository.path().join("AGENTS.md"),
            "# Edited before the check\n",
        )
        .unwrap();
        app.select_runtime(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Pi)
                .unwrap(),
        );
        assert_ne!(
            current_watch_signature(&app.watch_input()),
            app.watcher.signature
        );
    }

    #[test]
    fn watcher_notices_subfolder_agents_md_even_when_claude_skips_it() {
        let (home, repository, _paths, app) = fixture();
        let before = current_watch_signature(&app.watch_input());
        fs::create_dir(repository.path().join("notes")).unwrap();
        fs::write(repository.path().join("notes/AGENTS.md"), "# Notes\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);

        // Claude without its AGENTS.md plugin skips a subfolder AGENTS.md, but the Grok Build
        // desktop app reads every one in a Git workspace.
        fs::create_dir_all(home.path().join(".claude")).unwrap();
        fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"enabledPlugins": {"cc-plugin-agents-md@builtin": false}}"#,
        )
        .unwrap();
        let before = current_watch_signature(&app.watch_input());
        let draft = repository.path().join(".swarmr/reviews/AGENTS.md");
        fs::create_dir_all(draft.parent().unwrap()).unwrap();
        fs::write(&draft, "# Draft\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
    }

    #[test]
    fn watcher_tracks_instruction_files_above_the_repository() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let repository = workspace.path().join("repo");
        let directory = repository.join("child");
        fs::create_dir_all(&directory).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repository)
                .status()
                .unwrap()
                .success()
        );
        let ancestor = workspace.path().join("CLAUDE.md");
        fs::write(&ancestor, "# Before\n").unwrap();
        let paths = Paths::for_home(home.path());
        fs::create_dir_all(paths.config.parent().unwrap().join("sections")).unwrap();
        fs::write(
            paths.config.parent().unwrap().join("sections/common.md"),
            "# Common\n",
        )
        .unwrap();
        fs::write(
            &paths.config,
            r#"
[[sections]]
id = "common"
name = "Common"
path = "sections/common.md"

[targets.custom]
path = "~/custom/AGENTS.md"
title = "Custom"

[profiles.default]
custom = ["common"]
"#,
        )
        .unwrap();
        let global = GlobalConfig::load(&paths).unwrap();
        let app = App::new_at(paths, Some(global), directory).unwrap();
        let signature = |app: &App| current_watch_signature(&app.watch_input());
        let initial = signature(&app);
        fs::write(ancestor, "# After\n").unwrap();
        assert_ne!(signature(&app), initial);

        // A Global target outside every runtime's default location still refreshes Home.
        let before = signature(&app);
        let custom = home.path().join("custom/AGENTS.md");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(custom, "# Edited\n").unwrap();
        assert_ne!(signature(&app), before);
    }

    #[cfg(unix)]
    #[test]
    fn watcher_refreshes_linked_worktree_settings_and_external_claude_rules() {
        use crate::context::SourceState;
        use std::os::unix::fs::symlink;

        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let main = workspace.path().join("main");
        let linked = workspace.path().join("linked");
        fs::create_dir(&main).unwrap();
        for arguments in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial",
            ],
            vec!["worktree", "add", "-qb", "linked", linked.to_str().unwrap()],
        ] {
            assert!(
                Command::new("git")
                    .args(arguments)
                    .current_dir(&main)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let source = linked.join("CLAUDE.md");
        fs::write(&source, "shared").unwrap();
        fs::create_dir_all(main.join(".claude")).unwrap();
        fs::create_dir_all(linked.join(".claude/rules")).unwrap();
        let external = workspace.path().join("external");
        fs::create_dir_all(external.join("existing/deep")).unwrap();
        symlink(&external, linked.join(".claude/rules/shared")).unwrap();
        symlink(&external, external.join("existing/cycle")).unwrap();
        let unrelated = workspace.path().join("unrelated");
        fs::create_dir(&unrelated).unwrap();
        symlink(&unrelated, linked.join("ordinary-link")).unwrap();
        // Claude's subfolder scan skips only `.git` directories.
        fs::create_dir_all(linked.join("controls/.git/watch-control")).unwrap();

        let mut app = App::new_at(Paths::for_home(home.path()), None, linked.clone()).unwrap();
        let signature = |app: &App| current_watch_signature(&app.watch_input());
        let state = |app: &App, path: &Path| {
            app.context
                .audit
                .sources
                .iter()
                .find(|source| source.path == path)
                .map(|source| source.state.clone())
        };
        assert_eq!(state(&app, &source), Some(SourceState::Startup));
        let initial = signature(&app);
        fs::write(unrelated.join("CLAUDE.md"), "unrelated").unwrap();
        fs::write(
            linked.join("controls/.git/watch-control/CLAUDE.md"),
            "ignored",
        )
        .unwrap();
        assert_eq!(signature(&app), initial);
        let settings = main.join(".claude/settings.local.json");
        fs::write(
            &settings,
            serde_json::json!({"claudeMdExcludes": [source]}).to_string(),
        )
        .unwrap();
        assert_ne!(signature(&app), initial);
        assert_eq!(state(&app, &source), Some(SourceState::Startup));
        app.reload_from_disk();
        assert!(matches!(
            state(&app, &source),
            Some(SourceState::Excluded(_))
        ));
        assert_eq!(app.watcher.signature, signature(&app));

        let rule = linked.join(".claude/rules/shared/existing/deep/new.md");
        for content in [
            Some("new rule"),
            Some("---\npaths: ['src/**']\n---\nchanged rule"),
            None,
        ] {
            let before = signature(&app);
            let previous = state(&app, &rule);
            if let Some(content) = content {
                fs::write(&rule, content).unwrap();
            } else {
                fs::remove_file(&rule).unwrap();
            }
            assert_ne!(signature(&app), before);
            assert_eq!(state(&app, &rule), previous);
            app.reload_from_disk();
            match content {
                Some("new rule") => assert_eq!(state(&app, &rule), Some(SourceState::Startup)),
                Some(_) => assert!(matches!(
                    state(&app, &rule),
                    Some(SourceState::Conditional(_))
                )),
                None => assert_eq!(state(&app, &rule), None),
            }
            assert_eq!(app.watcher.signature, signature(&app));
        }
        let before = signature(&app);
        fs::remove_file(settings).unwrap();
        assert_ne!(signature(&app), before);
        app.reload_from_disk();
        assert_eq!(state(&app, &source), Some(SourceState::Startup));
    }

    #[test]
    fn watcher_refreshes_duplicate_warnings_when_a_nested_claude_import_changes() {
        let home = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let claude = home.path().join(".claude");
        fs::create_dir_all(claude.join("rules")).unwrap();
        let shared = "A rule the leaf import and a user rule both repeat word for word.\n";
        fs::write(claude.join("CLAUDE.md"), "@middle.md\n").unwrap();
        fs::write(claude.join("middle.md"), "@leaf.md\n").unwrap();
        let leaf = claude.join("leaf.md");
        fs::write(&leaf, shared).unwrap();
        fs::write(claude.join("rules/copy.md"), shared).unwrap();

        let mut app = App::new_at(
            Paths::for_home(home.path()),
            None,
            project.path().to_owned(),
        )
        .unwrap();
        let duplicated = |app: &App| {
            app.context
                .audit
                .warnings
                .iter()
                .any(|warning| warning.starts_with("Duplicate instructions:"))
        };
        assert!(duplicated(&app), "{:#?}", app.context.audit.warnings);
        // Editing only the import two hops away changes the watch and clears the warning.
        let before = current_watch_signature(&app.watch_input());
        fs::write(&leaf, "Different text now.\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        assert!(!duplicated(&app), "{:#?}", app.context.audit.warnings);
    }

    #[test]
    fn watcher_refreshes_antigravity_when_a_registered_plugin_manifest_or_hook_file_changes() {
        let home = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let root = fs::canonicalize(project.path()).unwrap();
        let settings = home.path().join(".gemini/antigravity-cli");
        fs::create_dir_all(&settings).unwrap();
        fs::write(
            settings.join("settings.json"),
            serde_json::json!({ "trustedWorkspaces": [&root] }).to_string(),
        )
        .unwrap();
        // shared/p is a plugin only because .agents/plugins.json registers it.
        let plugin = root.join("shared/p");
        fs::create_dir_all(plugin.join("rules")).unwrap();
        fs::write(plugin.join("plugin.json"), r#"{"name": "p"}"#).unwrap();
        let hooks = plugin.join("hooks.json");
        fs::write(&hooks, r#"{"guard": {"Stop": [{"command": "first"}]}}"#).unwrap();
        let rule = plugin.join("rules/r.md");
        fs::write(&rule, "---\ntrigger: always_on\n---\nrule\n").unwrap();
        fs::create_dir_all(root.join(".agents")).unwrap();
        fs::write(
            root.join(".agents/plugins.json"),
            r#"{"entries": [{"path": "shared/p"}]}"#,
        )
        .unwrap();

        let mut app = App::new_at(Paths::for_home(home.path()), None, root.clone()).unwrap();
        app.select_runtime_resolved(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Antigravity)
                .unwrap(),
        );
        let state = |app: &App| {
            app.context
                .audit
                .sources
                .iter()
                .find(|source| source.path == rule)
                .map(|source| source.state.clone())
        };
        assert_eq!(state(&app), Some(SourceState::Startup));
        // The registered plugin's hook file lies outside every default folder, so only the
        // accepted audit's watched files cover it.
        let command = |app: &App| {
            app.context.audit.hooks.as_ref().and_then(|runtime| {
                runtime
                    .hooks
                    .iter()
                    .flat_map(|hook| &hook.copies)
                    .find(|copy| copy.path == hooks)
                    .map(|copy| copy.command.clone())
            })
        };
        assert_eq!(command(&app).as_deref(), Some("first"));
        let before = current_watch_signature(&app.watch_input());
        fs::write(&hooks, r#"{"guard": {"Stop": [{"command": "second"}]}}"#).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        assert_eq!(command(&app).as_deref(), Some("second"));
        let before = current_watch_signature(&app.watch_input());
        fs::write(
            plugin.join("plugin.json"),
            r#"{"name": "p", "disabled": true}"#,
        )
        .unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        assert!(matches!(state(&app), Some(SourceState::Excluded(_))));
    }

    #[test]
    fn watcher_refreshes_claude_hooks_when_a_skill_or_plugin_registry_changes() {
        let home = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let root = fs::canonicalize(project.path()).unwrap();
        let mut app = App::new_at(Paths::for_home(home.path()), None, root).unwrap();
        app.select_runtime_resolved(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Claude)
                .unwrap(),
        );
        let labels = |app: &App| {
            app.context.audit.hooks.as_ref().map(|runtime| {
                runtime
                    .hooks
                    .iter()
                    .map(|hook| hook.label())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(labels(&app), Some(Vec::new()));
        // A new skill folder is a new hook source.
        let before = current_watch_signature(&app.watch_input());
        let skill = home.path().join(".claude/skills/guard/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(
            &skill,
            "---\nname: guard\ndescription: d\nhooks:\n  Stop:\n    - hooks:\n        - type: command\n          command: /fx/guard\n---\nBody\n",
        )
        .unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        assert_eq!(labels(&app), Some(vec!["guard".to_owned()]));
        // So is a plugin registry change.
        let before = current_watch_signature(&app.watch_input());
        let registry = home.path().join(".claude/plugins/installed_plugins.json");
        fs::create_dir_all(registry.parent().unwrap()).unwrap();
        fs::write(&registry, r#"{"version": 2, "plugins": {}}"#).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        // An earlier install record whose folder appears becomes the one Claude loads, though
        // the registry stays as it was.
        let first = home.path().join("cache/first");
        let later = home.path().join("cache/later");
        fs::create_dir_all(later.join("hooks")).unwrap();
        fs::write(
            later.join("hooks/hooks.json"),
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "/fx/later"}]}]}}"#,
        )
        .unwrap();
        fs::write(
            &registry,
            serde_json::json!({"version": 2, "plugins": {"p@m": [
                {"scope": "user", "installPath": first},
                {"scope": "user", "installPath": later}
            ]}})
            .to_string(),
        )
        .unwrap();
        fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"enabledPlugins": {"p@m": true}}"#,
        )
        .unwrap();
        app.reload_from_disk();
        let before = current_watch_signature(&app.watch_input());
        fs::create_dir_all(&first).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
    }

    #[test]
    fn non_git_watcher_tracks_candidates_without_scanning_the_directory_tree() {
        let home = TempDir::new().unwrap();
        let directory = home.path().join("workspace");
        fs::create_dir_all(directory.join("cache/nested")).unwrap();
        let app = App::new_at(Paths::for_home(home.path()), None, directory.clone()).unwrap();
        assert!(crate::git_worktree::worktree_root(&directory).is_err());
        let initial = current_watch_signature(&app.watch_input());

        fs::write(directory.join("cache/nested/unrelated.txt"), "changed\n").unwrap();
        assert_eq!(current_watch_signature(&app.watch_input()), initial);

        fs::write(directory.join("AGENTS.md"), "# Instructions\n").unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), initial);
    }
}
