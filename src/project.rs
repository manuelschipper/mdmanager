use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Command;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Deserialize;

use crate::config::{
    atomic_create, atomic_write, persist_atomic_create, prepare_atomic_create, target_display_name,
};
use crate::deploy::unified_diff;
use crate::git_worktree::worktree_root;
use crate::section::{Section, render_format_1, validate_id, validate_relative_path};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub(crate) sections: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub(crate) format: u32,
    #[serde(default)]
    pub(crate) sections: Vec<Section>,
    #[serde(default)]
    pub(crate) targets: IndexMap<String, Target>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Project target status: how the root AGENTS.md or CLAUDE.md compares with the
/// committed Project composition. `label()` owns its displayed vocabulary.
pub(crate) enum ProjectTargetStatus {
    Current,
    OutOfSync,
    Missing,
}

impl ProjectTargetStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::OutOfSync => "out of sync",
            Self::Missing => "not found",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TargetView {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    pub(crate) expected: String,
    pub(crate) deployed: String,
    pub(crate) status: ProjectTargetStatus,
    pub(crate) diff: String,
    section_paths: Vec<PathBuf>,
    // Content comparison is independent of deployment ownership and CLI labels.
    pub(crate) difference: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CreatePlan {
    pub(crate) section_path: PathBuf,
    pub(crate) target_path: PathBuf,
    pub(crate) content: String,
    manifest_path: PathBuf,
    reviewed_manifest: Option<String>,
    manifest_source: String,
}

impl CreatePlan {
    pub(crate) fn manifest_diff(&self) -> String {
        unified_diff(
            self.reviewed_manifest.as_deref().unwrap_or(""),
            &self.manifest_source,
            self.reviewed_manifest
                .as_ref()
                .map_or("/dev/null".to_owned(), |_| {
                    self.manifest_path.display().to_string()
                })
                .as_str(),
            &self.manifest_path.display().to_string(),
        )
    }

    pub(crate) fn apply(&self) -> Result<Workspace, String> {
        let current = match fs::read_to_string(&self.manifest_path) {
            Ok(source) => Some(source),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(format!(
                    "cannot read {}: {error}",
                    self.manifest_path.display()
                ));
            }
        };
        if current != self.reviewed_manifest {
            return Err("project manifest changed after review".into());
        }
        reject_target_symlink(&self.target_path)?;
        if self.target_path.exists() {
            return Err(format!(
                "refusing to overwrite {}",
                self.target_path.display()
            ));
        }
        if self.section_path.exists() {
            return Err(format!(
                "refusing to overwrite {}",
                self.section_path.display()
            ));
        }
        if self.reviewed_manifest.is_none() {
            fs::create_dir_all(
                self.section_path
                    .parent()
                    .ok_or_else(|| "project Section has no parent directory".to_owned())?,
            )
            .map_err(|error| format!("cannot create project Sections directory: {error}"))?;
        }
        // Retain the exact created file so a replacement cannot become cleanup's owner.
        let created = prepare_atomic_create(&self.section_path, self.content.as_bytes())
            .and_then(|temporary| {
                persist_atomic_create(temporary, &self.section_path).map_err(|error| error.error)
            })
            .map_err(|error| format!("cannot create {}: {error}", self.section_path.display()))?;
        let result = if self.reviewed_manifest.is_some() {
            atomic_write(&self.manifest_path, self.manifest_source.as_bytes())
        } else {
            atomic_create(&self.manifest_path, self.manifest_source.as_bytes())
        };
        if let Err(error) = result {
            if let (Ok(original), Ok(current)) =
                (created.metadata(), fs::symlink_metadata(&self.section_path))
            {
                #[cfg(unix)]
                let same_file = {
                    use std::os::unix::fs::MetadataExt;
                    original.dev() == current.dev() && original.ino() == current.ino()
                };
                #[cfg(not(unix))]
                let same_file = original.created().ok().is_some()
                    && original.created().ok() == current.created().ok();
                if same_file
                    && current.is_file()
                    && fs::read(&self.section_path).ok().as_deref() == Some(self.content.as_bytes())
                {
                    let _ = fs::remove_file(&self.section_path);
                }
            }
            return Err(error);
        }
        Workspace::load(&self.manifest_path)
    }
}

#[derive(Clone, Debug)]
/// Loaded Project manifest and Section contents; rendering uses these bytes until reloaded.
pub(crate) struct Workspace {
    pub(crate) root: PathBuf,
    pub(crate) manifest_path: PathBuf,
    pub(crate) source: String,
    pub(crate) manifest: Manifest,
    contents: IndexMap<String, Arc<str>>,
}

impl Workspace {
    pub(crate) fn discover(start: &Path) -> Result<Option<Self>, String> {
        find_manifest(start)?
            .map(|manifest| Self::load(&manifest))
            .transpose()
    }

    pub(crate) fn load(manifest_path: &Path) -> Result<Self, String> {
        let source = fs::read_to_string(manifest_path)
            .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
        let manifest: Manifest = toml::from_str(&source)
            .map_err(|error| format!("invalid {}: {error}", manifest_path.display()))?;
        let root = manifest_path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| format!("{} has no project root", manifest_path.display()))?
            .to_owned();
        validate(&manifest)?;
        validate_target_paths(&root, &manifest)?;
        let contents = read_sections(&root, &manifest)?;
        Ok(Self {
            root,
            manifest_path: manifest_path.to_owned(),
            source,
            manifest,
            contents,
        })
    }

    pub(crate) fn target_names(&self) -> impl Iterator<Item = &str> {
        self.manifest.targets.keys().map(String::as_str)
    }

    pub(crate) fn target_path(&self, id: &str) -> Result<PathBuf, String> {
        Ok(self.root.join(target_filename(id)?))
    }

    pub(crate) fn composition(&self, id: &str) -> Result<&[String], String> {
        self.manifest
            .targets
            .get(id)
            .map(|target| target.sections.as_slice())
            .ok_or_else(|| format!("project has no {id} target"))
    }

    pub(crate) fn section(&self, id: &str) -> Option<&Section> {
        self.manifest
            .sections
            .iter()
            .find(|section| section.id == id)
    }

    pub(crate) fn section_content(&self, id: &str) -> Option<&Arc<str>> {
        self.contents.get(id)
    }

    pub(crate) fn section_path(&self, id: &str) -> Option<PathBuf> {
        self.section(id)
            .map(|section| self.root.join(".mdmanager").join(&section.path))
    }

    /// Renders a root target. Beside an `agents` target, `CLAUDE.md` starts with the
    /// `@AGENTS.md` import and holds only its own Sections, so Claude loads `AGENTS.md` once
    /// through the import and Grok, which loads both files, gets only the Claude-only lines twice.
    pub(crate) fn render(&self, id: &str) -> Result<String, String> {
        let mut contents = Vec::new();
        if claude_imports_agents(&self.manifest, id) {
            contents.push(CLAUDE_AGENTS_IMPORT);
        }
        for section in self.rendered_sections(id)? {
            contents.push(
                self.contents
                    .get(section)
                    .map(AsRef::as_ref)
                    .ok_or_else(|| format!("section {section} has no loaded content"))?,
            );
        }
        Ok(render_format_1(&contents))
    }

    /// The Sections a target's file contains, in composition order. Beside an `agents` target,
    /// `CLAUDE.md` leaves out Sections the `agents` target already has, since it imports
    /// `AGENTS.md`; a copy would reach Claude and Grok twice.
    pub(crate) fn rendered_sections(&self, id: &str) -> Result<Vec<&String>, String> {
        let shared = claude_imports_agents(&self.manifest, id)
            .then(|| self.composition("agents"))
            .transpose()?
            .unwrap_or_default();
        Ok(self
            .composition(id)?
            .iter()
            .filter(|section| !shared.contains(section))
            .collect())
    }

    /// The problem `project check` reports when the `claude` target lists Sections of the
    /// `agents` target, which its render leaves out. Names the fix; the manifest is never
    /// rewritten.
    pub(crate) fn claude_repeats_agents_problem(&self) -> Option<String> {
        let rendered = self.rendered_sections("claude").ok()?;
        let repeated = self
            .composition("claude")
            .ok()?
            .iter()
            .filter(|id| !rendered.contains(id))
            .map(String::as_str)
            .collect::<Vec<_>>();
        (!repeated.is_empty()).then(|| {
            format!(
                "the claude target lists Sections {} of the agents target; CLAUDE.md imports AGENTS.md and leaves them out, so remove them from [targets.claude] sections in {}",
                repeated.join(", "),
                self.manifest_path.display()
            )
        })
    }

    pub(crate) fn inspect(&self, id: &str) -> Result<TargetView, String> {
        let expected = self.render(id)?;
        let path = self.target_path(id)?;
        reject_target_symlink(&path)?;
        let deployed = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let status = if !path.exists() {
            ProjectTargetStatus::Missing
        } else if deployed == expected {
            ProjectTargetStatus::Current
        } else {
            ProjectTargetStatus::OutOfSync
        };
        let old = if status == ProjectTargetStatus::Missing {
            "/dev/null".to_owned()
        } else {
            path.display().to_string()
        };
        let diff = if status == ProjectTargetStatus::Current {
            "No changes.".to_owned()
        } else {
            unified_diff(&deployed, &expected, &old, &format!("rendered:{id}"))
        };
        let difference = (deployed != expected).then(|| diff.clone());
        Ok(TargetView {
            id: id.to_owned(),
            path,
            expected,
            deployed,
            status,
            diff,
            section_paths: self
                .rendered_sections(id)?
                .into_iter()
                .map(|id| self.section_path(id).unwrap())
                .collect(),
            difference,
        })
    }

    pub(crate) fn inspect_all(&self) -> Result<Vec<TargetView>, String> {
        self.target_names().map(|id| self.inspect(id)).collect()
    }

    /// Rechecks reviewed bytes, existence and source paths before replacing the root target.
    pub(crate) fn apply(&self, reviewed: &TargetView) -> Result<ProjectTargetStatus, String> {
        let current = Self::load(&self.manifest_path)?.inspect(&reviewed.id)?;
        if *reviewed != current {
            return Err("project target changed after review; inspect and confirm again".into());
        }
        if current.status != ProjectTargetStatus::Current {
            atomic_write(&current.path, current.expected.as_bytes())?;
        }
        Ok(current.status)
    }
}

// The nearest manifest from the launch directory up to the Git worktree root.
fn find_manifest(start: &Path) -> Result<Option<PathBuf>, String> {
    let start = canonical_directory(start)?;
    let worktree = worktree_root(&start).ok();
    for ancestor in start.ancestors() {
        let manifest = ancestor.join(".mdmanager/project.toml");
        if manifest.is_file() {
            return Ok(Some(manifest));
        }
        if worktree.as_deref() == Some(ancestor) {
            break;
        }
    }
    Ok(None)
}

/// A Section entry the discovered manifest declares.
pub(crate) struct DeclaredSection {
    pub(crate) path: PathBuf,
    pub(crate) resolved: Option<PathBuf>,
    /// The entry resolves outside `.mdmanager/`, where the Project loader refuses to read it.
    pub(crate) outside: bool,
}

/// The Section entries the discovered manifest declares, readable even when the Project fails
/// to load, such as while a Section is missing. A manifest that does not parse declares none.
pub(crate) fn declared_sections(start: &Path) -> Vec<DeclaredSection> {
    let Ok(Some(manifest_path)) = find_manifest(start) else {
        return Vec::new();
    };
    let Some(manifest) = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|source| toml::from_str::<Manifest>(&source).ok())
    else {
        return Vec::new();
    };
    let mdmanager = manifest_path.parent().unwrap_or(&manifest_path);
    let boundary = mdmanager
        .parent()
        .and_then(|root| section_boundary(root).ok());
    manifest
        .sections
        .iter()
        .filter_map(|section| {
            validate_relative_path("project Section", &section.path).ok()?;
            let path = mdmanager.join(&section.path);
            let resolved = fs::canonicalize(&path).ok();
            let outside = resolved.as_ref().is_some_and(|resolved| {
                boundary
                    .as_ref()
                    .is_none_or(|boundary| !resolved.starts_with(boundary))
            });
            Some(DeclaredSection {
                path,
                resolved,
                outside,
            })
        })
        .collect()
}

pub(crate) fn init(root: &Path) -> Result<Workspace, String> {
    let manifest = root.join(".mdmanager/project.toml");
    if manifest.exists() {
        return Err(format!("refusing to overwrite {}", manifest.display()));
    }
    fs::create_dir_all(root.join(".mdmanager/sections"))
        .map_err(|error| format!("cannot create project Sections directory: {error}"))?;
    atomic_create(&manifest, b"format = 1\n")?;
    Workspace::load(&manifest)
}

pub(crate) fn create_plan(root: &Path, id: &str, content: &str) -> Result<CreatePlan, String> {
    target_filename(id)?;
    if content.trim().is_empty() {
        return Err("project instructions cannot be empty".into());
    }
    let target_path = root.join(target_filename(id)?);
    reject_target_symlink(&target_path)?;
    let manifest_path = root.join(".mdmanager/project.toml");
    let reviewed_manifest = match fs::read_to_string(&manifest_path) {
        Ok(source) => {
            let workspace = Workspace::load(&manifest_path)?;
            if workspace.manifest.targets.contains_key(id) {
                return Err(format!("project already manages {id}"));
            }
            if workspace
                .manifest
                .sections
                .iter()
                .any(|section| section.id == id)
            {
                return Err(format!("project already defines section {id}"));
            }
            Some(source)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot read {}: {error}", manifest_path.display())),
    };
    if target_path.exists() {
        return Err(format!(
            "{} already exists; adopt it instead",
            target_path.display()
        ));
    }
    let base = reviewed_manifest.as_deref().unwrap_or("format = 1\n");
    let section_relative = default_section_path(id);
    let manifest_source = format!(
        "{}\n\n[[sections]]\nid = \"{id}\"\nname = \"{}\"\npath = \"{section_relative}\"\n\n[targets.{id}]\nsections = [\"{id}\"]\n",
        base.trim_end(),
        target_display_name(id)
    );
    parse_source(&manifest_source)?;
    Ok(CreatePlan {
        section_path: root.join(".mdmanager").join(section_relative),
        target_path,
        content: content.into(),
        manifest_path,
        reviewed_manifest,
        manifest_source,
    })
}

pub(crate) fn adopt(root: &Path, id: &str) -> Result<Workspace, String> {
    let target = root.join(target_filename(id)?);
    reject_target_symlink(&target)?;
    let bytes = fs::read(&target)
        .map_err(|error| format!("cannot read adoption source {}: {error}", target.display()))?;
    let content =
        String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8", target.display()))?;
    if content.is_empty() {
        return Err(format!("cannot adopt empty {}", target.display()));
    }
    let manifest_path = root.join(".mdmanager/project.toml");
    if !manifest_path.exists() {
        init(root)?;
    }
    let workspace = Workspace::load(&manifest_path)?;
    if workspace.manifest.targets.contains_key(id) {
        return Err(format!("project already manages {id}"));
    }
    if workspace
        .manifest
        .sections
        .iter()
        .any(|section| section.id == id)
    {
        return Err(format!("project already defines section {id}"));
    }
    let section_relative = default_section_path(id);
    let section_path = root.join(".mdmanager").join(&section_relative);
    if section_path.exists() {
        return Err(format!("refusing to overwrite {}", section_path.display()));
    }
    // Beside a managed agents target, CLAUDE.md renders as the import plus its own Section.
    let imports_agents = claude_imports_agents(&workspace.manifest, id);
    let section = if imports_agents {
        content
            .strip_prefix(CLAUDE_AGENTS_IMPORT)
            .ok_or_else(|| {
                format!(
                    "{} does not start with an @AGENTS.md line; beside the managed agents target, CLAUDE.md imports AGENTS.md and holds only Claude-only instructions",
                    target.display()
                )
            })?
            .trim_start_matches(['\r', '\n'])
    } else {
        content.as_str()
    };
    let appended = if section.is_empty() {
        format!(
            "{}\n[targets.{id}]\nsections = []\n",
            workspace.source.trim_end()
        )
    } else {
        format!(
            "{}\n[[sections]]\nid = \"{id}\"\nname = \"{}\"\npath = \"{section_relative}\"\n\n[targets.{id}]\nsections = [\"{id}\"]\n",
            workspace.source.trim_end(),
            target_display_name(id)
        )
    };
    let parsed = parse_source(&appended)?;
    let mut parts = Vec::new();
    if imports_agents {
        parts.push(CLAUDE_AGENTS_IMPORT);
    }
    if !section.is_empty() {
        parts.push(section);
    }
    let rendered = render_format_1(&parts);
    if rendered.as_bytes() != content.as_bytes() {
        return Err("adoption render is not byte-identical; no files were changed".into());
    }
    if !section.is_empty() {
        atomic_create(&section_path, section.as_bytes())?;
    }
    if let Err(error) = atomic_write(&manifest_path, appended.as_bytes()) {
        if !section.is_empty() {
            let _ = fs::remove_file(&section_path);
        }
        return Err(error);
    }
    let loaded = Workspace::load(&manifest_path)?;
    if loaded.manifest.targets.len() != parsed.targets.len() {
        return Err("adoption verification failed".into());
    }
    Ok(loaded)
}

fn parse_source(source: &str) -> Result<Manifest, String> {
    let manifest: Manifest =
        toml::from_str(source).map_err(|error| format!("invalid project manifest: {error}"))?;
    validate(&manifest)?;
    Ok(manifest)
}

fn validate(manifest: &Manifest) -> Result<(), String> {
    if manifest.format != 1 {
        return Err(format!(
            "unsupported project render format {}",
            manifest.format
        ));
    }
    let mut ids = HashSet::new();
    for section in &manifest.sections {
        validate_id("project section", &section.id)?;
        if !ids.insert(section.id.as_str()) {
            return Err(format!("duplicate project section {}", section.id));
        }
        if section.name.trim().is_empty() {
            return Err(format!("project section {} has an empty name", section.id));
        }
        validate_relative_path("project Section", &section.path)?;
    }
    for (id, target) in &manifest.targets {
        target_filename(id)?;
        // An import-only CLAUDE.md is a complete render beside the agents target.
        if target.sections.is_empty() && !claude_imports_agents(manifest, id) {
            return Err(format!(
                "project target {id} must contain at least one Section"
            ));
        }
        let mut seen = HashSet::new();
        for section in &target.sections {
            if !ids.contains(section.as_str()) {
                return Err(format!(
                    "project target {id} refers to unknown section {section}"
                ));
            }
            if !seen.insert(section) {
                return Err(format!("project target {id} repeats section {section}"));
            }
        }
    }
    Ok(())
}

fn validate_target_paths(root: &Path, manifest: &Manifest) -> Result<(), String> {
    for id in manifest.targets.keys() {
        reject_target_symlink(&root.join(target_filename(id)?))?;
    }
    Ok(())
}

fn reject_target_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "project target {} is a symlink; mdmanager.ai will not replace it",
            path.display()
        )),
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(format!(
            "project target {} is not an ordinary file",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot inspect project target {}: {error}",
            path.display()
        )),
    }
}

// A clone must render the same bytes, so Sections resolve inside the committed .mdmanager/.
fn section_boundary(root: &Path) -> Result<PathBuf, String> {
    Ok(fs::canonicalize(root)
        .map_err(|error| format!("cannot resolve project root {}: {error}", root.display()))?
        .join(".mdmanager"))
}

fn read_sections(root: &Path, manifest: &Manifest) -> Result<IndexMap<String, Arc<str>>, String> {
    let boundary = section_boundary(root)?;
    let mut contents = IndexMap::new();
    for section in &manifest.sections {
        let path = root.join(".mdmanager").join(&section.path);
        let resolved = fs::canonicalize(&path)
            .map_err(|error| format!("cannot read project Section {}: {error}", path.display()))?;
        if !resolved.starts_with(&boundary) {
            return Err(format!(
                "project Section {} resolves to {}, outside the repository's .mdmanager/",
                path.display(),
                resolved.display()
            ));
        }
        let content = fs::read_to_string(&resolved)
            .map_err(|error| format!("cannot read project Section {}: {error}", path.display()))?;
        if content.is_empty() {
            return Err(format!("project Section {} is empty", path.display()));
        }
        contents.insert(section.id.clone(), content.into());
    }
    Ok(contents)
}

/// The line that opens a rendered `CLAUDE.md` beside an `agents` target. Claude expands it and
/// loads `AGENTS.md` once; Grok does not expand imports and reads the line as text.
const CLAUDE_AGENTS_IMPORT: &str = "@AGENTS.md\n";

/// Whether target `id` renders as `CLAUDE.md` importing the managed root `AGENTS.md`.
fn claude_imports_agents(manifest: &Manifest, id: &str) -> bool {
    id == "claude" && manifest.targets.contains_key("agents")
}

/// Supported Project targets and their root filenames, `agents` first: it is the default
/// Project target, and `claude` is written only when asked for or already present.
pub(crate) const PROJECT_TARGETS: [(&str, &str); 2] =
    [("agents", "AGENTS.md"), ("claude", "CLAUDE.md")];

/// Project target filename policy, independent of display labels.
pub(crate) fn target_filename(id: &str) -> Result<&'static str, String> {
    PROJECT_TARGETS
        .iter()
        .find(|(target, _)| *target == id)
        .map(|(_, filename)| *filename)
        .ok_or_else(|| format!("unknown project target {id}; expected agents or claude"))
}

fn default_section_path(id: &str) -> String {
    // sections/claude.md would load as a nested CLAUDE.md on case-insensitive filesystems.
    let filename = if id == "claude" { "claude-code" } else { id };
    format!("sections/{filename}.md")
}

fn canonical_directory(path: &Path) -> Result<PathBuf, String> {
    let path = fs::canonicalize(path).map_err(|error| {
        format!(
            "cannot resolve launch directory {}: {error}",
            path.display()
        )
    })?;
    if !path.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn workspace(source: &str, sections: &[(&str, &str)]) -> (TempDir, Workspace) {
        let temp = TempDir::new().unwrap();
        let mdmanager = temp.path().join(".mdmanager");
        fs::create_dir_all(mdmanager.join("sections")).unwrap();
        fs::write(mdmanager.join("project.toml"), source).unwrap();
        for (path, content) in sections {
            fs::write(mdmanager.join(path), content).unwrap();
        }
        let loaded = Workspace::load(&mdmanager.join("project.toml")).unwrap();
        (temp, loaded)
    }

    #[test]
    fn format_one_preserves_one_section_exactly() {
        assert_eq!(
            render_format_1(&["# A\r\n\r\nText\r\n"]),
            "# A\r\n\r\nText\r\n"
        );
    }

    #[test]
    fn format_one_joins_only_adjacent_line_endings() {
        assert_eq!(
            render_format_1(&["# A\n\n", "\r\n## B\r\n"]),
            "# A\n\n## B\n"
        );
    }

    #[test]
    fn discovery_stops_at_the_git_worktree_root() {
        let temp = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join(".mdmanager")).unwrap();
        fs::write(
            temp.path().join(".mdmanager/project.toml"),
            "invalid = true\n",
        )
        .unwrap();
        let repository = temp.path().join("repository");
        fs::create_dir(&repository).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repository)
                .status()
                .unwrap()
                .success()
        );

        assert!(Workspace::discover(&repository).unwrap().is_none());
    }

    #[test]
    fn status_is_stateless() {
        let source = "format = 1\n\n[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n\n[targets.agents]\nsections = [\"common\"]\n";
        let (temp, workspace) = workspace(source, &[("sections/common.md", "hello\n")]);
        assert_eq!(
            workspace.inspect("agents").unwrap().status,
            ProjectTargetStatus::Missing
        );
        fs::write(temp.path().join("AGENTS.md"), "different\n").unwrap();
        assert_eq!(
            workspace.inspect("agents").unwrap().status,
            ProjectTargetStatus::OutOfSync
        );
        fs::write(temp.path().join("AGENTS.md"), "hello\n").unwrap();
        assert_eq!(
            workspace.inspect("agents").unwrap().status,
            ProjectTargetStatus::Current
        );
    }

    #[test]
    fn project_apply_requires_the_reviewed_bytes_existence_and_paths() {
        let repository = TempDir::new().unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repository.path())
            .status()
            .unwrap();
        fs::write(repository.path().join("AGENTS.md"), "original\n").unwrap();
        let workspace = adopt(repository.path(), "agents").unwrap();
        let reviewed = workspace.inspect("agents").unwrap();
        let path = &reviewed.path;
        fs::write(path, "edited during confirmation\n").unwrap();
        assert!(workspace.apply(&reviewed).is_err());
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "edited during confirmation\n"
        );
        fs::remove_file(path).unwrap();
        assert!(workspace.apply(&reviewed).is_err());
        assert!(!path.exists());
        let missing = workspace.inspect("agents").unwrap();
        fs::write(path, "").unwrap();
        assert!(workspace.apply(&missing).is_err());
        assert_eq!(fs::read(path).unwrap(), b"");
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
        assert!(workspace.apply(&missing).is_err());
        assert!(path.is_dir());
        fs::remove_dir(path).unwrap();
        workspace.apply(&missing).unwrap();
        let section = workspace.section_path("agents").unwrap();
        fs::write(&section, "changed source\n").unwrap();
        assert!(workspace.apply(&reviewed).is_err());
        fs::write(&section, "original\n").unwrap();
        let renamed = section.with_file_name("renamed.md");
        fs::rename(&section, renamed).unwrap();
        fs::write(
            &workspace.manifest_path,
            workspace
                .source
                .replace("sections/agents.md", "sections/renamed.md"),
        )
        .unwrap();
        assert!(workspace.apply(&reviewed).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "original\n");

        // Identical contents at a different project root do not authorize that output.
        let other = TempDir::new().unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(other.path())
            .status()
            .unwrap();
        fs::write(other.path().join("AGENTS.md"), "original\n").unwrap();
        let other_workspace = adopt(other.path(), "agents").unwrap();
        assert!(other_workspace.apply(&reviewed).is_err());
        assert_eq!(
            fs::read_to_string(other.path().join("AGENTS.md")).unwrap(),
            "original\n"
        );
    }

    #[test]
    fn create_plan_refuses_stale_manifests_and_occupied_paths() {
        for change in [
            "changed",
            "removed",
            "new",
            "section",
            "target",
            "directory",
        ] {
            let temp = TempDir::new().unwrap();
            if change != "new" {
                init(temp.path()).unwrap();
            }
            let plan = create_plan(temp.path(), "agents", "created\n").unwrap();
            match change {
                "changed" | "new" => {
                    fs::create_dir_all(plan.manifest_path.parent().unwrap()).unwrap();
                    fs::write(&plan.manifest_path, "format = 1\n# intervening edit\n").unwrap();
                }
                "removed" => fs::remove_file(&plan.manifest_path).unwrap(),
                "section" => fs::write(&plan.section_path, "foreign Section").unwrap(),
                "target" => fs::write(&plan.target_path, "foreign target").unwrap(),
                "directory" => fs::create_dir(&plan.target_path).unwrap(),
                _ => unreachable!(),
            }
            let manifest = fs::read(&plan.manifest_path).ok();
            assert!(plan.apply().is_err(), "{change}");
            assert_eq!(fs::read(&plan.manifest_path).ok(), manifest);
            if change == "section" {
                assert_eq!(fs::read(&plan.section_path).unwrap(), b"foreign Section");
            } else {
                assert!(!plan.section_path.exists());
            }
            if change == "target" {
                assert_eq!(fs::read(&plan.target_path).unwrap(), b"foreign target");
            } else if change == "directory" {
                assert!(plan.target_path.is_dir());
            } else {
                assert!(!plan.target_path.exists());
            }
        }
    }

    #[test]
    fn create_plan_manifest_failure_cleans_only_its_unchanged_section() {
        for existing_manifest in [false, true] {
            for change in ["unchanged", "edited", "replaced", "symlink"] {
                let temp = TempDir::new().unwrap();
                if existing_manifest {
                    init(temp.path()).unwrap();
                }
                let plan = create_plan(temp.path(), "agents", "created\n").unwrap();
                let manifest = fs::read(&plan.manifest_path).ok();
                let unrelated = temp.path().join("unrelated");
                fs::write(&unrelated, "foreign sentinel").unwrap();
                let section = plan.section_path.clone();
                let referent = unrelated.clone();
                let _hook = crate::config::write_hook::install(&plan.manifest_path, 0, move || {
                    assert_eq!(fs::read(&section)?, b"created\n");
                    match change {
                        "edited" => fs::write(&section, "intervening edit")?,
                        "replaced" => {
                            fs::remove_file(&section)?;
                            fs::write(&section, "created\n")?;
                        }
                        "symlink" => {
                            #[cfg(unix)]
                            {
                                fs::remove_file(&section)?;
                                std::os::unix::fs::symlink(&referent, &section)?;
                            }
                        }
                        _ => {}
                    }
                    Err(std::io::Error::other("injected manifest commit failure"))
                });
                assert!(plan.apply().unwrap_err().contains("injected"));
                assert_eq!(fs::read(&plan.manifest_path).ok(), manifest);
                assert!(!plan.target_path.exists());
                assert_eq!(fs::read(&unrelated).unwrap(), b"foreign sentinel");
                match change {
                    "unchanged" => assert!(!plan.section_path.exists()),
                    "edited" => {
                        assert_eq!(fs::read(&plan.section_path).unwrap(), b"intervening edit")
                    }
                    "replaced" => assert_eq!(fs::read(&plan.section_path).unwrap(), b"created\n"),
                    "symlink" => {
                        #[cfg(unix)]
                        assert_eq!(fs::read_link(&plan.section_path).unwrap(), unrelated);
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    #[test]
    fn project_loader_rejects_invalid_target_compositions() {
        let source = "format = 1\n[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n[targets.agents]\nsections = [\"common\"]\n";
        let (temp, workspace) = workspace(source, &[("sections/common.md", "source")]);
        let target = temp.path().join("AGENTS.md");
        fs::write(&target, "target sentinel").unwrap();
        for invalid in [
            source.replace("format = 1", "format = 2"),
            source.replace("[\"common\"]", "[\"common\", \"common\"]"),
            source.replace("[\"common\"]", "[\"unknown\"]"),
            source.replace("[\"common\"]", "[]"),
        ] {
            fs::write(&workspace.manifest_path, &invalid).unwrap();
            assert!(Workspace::load(&workspace.manifest_path).is_err());
            assert_eq!(fs::read(&target).unwrap(), b"target sentinel");
            assert_eq!(
                fs::read_to_string(&workspace.manifest_path).unwrap(),
                invalid
            );
        }
        fs::write(&workspace.manifest_path, "format = 1\n").unwrap();
        assert!(
            Workspace::load(&workspace.manifest_path)
                .unwrap()
                .manifest
                .targets
                .is_empty()
        );
    }

    #[test]
    fn create_plan_reports_an_already_managed_target() {
        let repository = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );
        create_plan(repository.path(), "agents", "# Project\n")
            .unwrap()
            .apply()
            .unwrap();

        let error = create_plan(repository.path(), "agents", "# Again\n").unwrap_err();

        assert_eq!(error, "project already manages agents");
    }

    #[test]
    fn claude_adoption_beside_agents_keeps_the_import_out_of_its_section() {
        for (claude, section) in [
            ("@AGENTS.md\n\n# Claude\n", Some("# Claude\n")),
            ("@AGENTS.md\n", None),
        ] {
            let repository = TempDir::new().unwrap();
            fs::write(repository.path().join("AGENTS.md"), "# Shared\n").unwrap();
            adopt(repository.path(), "agents").unwrap();

            // A CLAUDE.md that copies AGENTS.md instead of importing it is not adopted.
            fs::write(repository.path().join("CLAUDE.md"), "# Shared\n").unwrap();
            assert!(
                adopt(repository.path(), "claude")
                    .unwrap_err()
                    .contains("@AGENTS.md")
            );

            fs::write(repository.path().join("CLAUDE.md"), claude).unwrap();
            let workspace = adopt(repository.path(), "claude").unwrap();
            assert_eq!(
                workspace.inspect("claude").unwrap().status,
                ProjectTargetStatus::Current
            );
            assert_eq!(
                workspace
                    .composition("claude")
                    .unwrap()
                    .iter()
                    .map(|id| workspace.section_content(id).unwrap().as_ref())
                    .collect::<Vec<_>>(),
                Vec::from_iter(section)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn project_sections_cannot_resolve_outside_mdmanager() {
        use std::os::unix::fs::symlink;

        let source = "format = 1\n\n[[sections]]\nid = \"a\"\nname = \"A\"\npath = \"sections/a.md\"\n\n[targets.agents]\nsections = [\"a\"]\n";
        let (temp, _) = workspace(source, &[("sections/a.md", "inside\n")]);
        let mdmanager = temp.path().join(".mdmanager");
        let manifest = mdmanager.join("project.toml");
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("a.md"), "external\n").unwrap();

        // A symlink that stays inside .mdmanager/ keeps working.
        fs::rename(mdmanager.join("sections/a.md"), mdmanager.join("a.md")).unwrap();
        symlink("../a.md", mdmanager.join("sections/a.md")).unwrap();
        assert_eq!(
            Workspace::load(&manifest)
                .unwrap()
                .render("agents")
                .unwrap(),
            "inside\n"
        );

        // Neither a symlinked file nor a symlinked parent directory may leave it.
        fs::remove_file(mdmanager.join("sections/a.md")).unwrap();
        symlink(outside.path().join("a.md"), mdmanager.join("sections/a.md")).unwrap();
        assert!(
            Workspace::load(&manifest)
                .unwrap_err()
                .contains("outside the repository's .mdmanager/")
        );
        fs::remove_file(mdmanager.join("sections/a.md")).unwrap();
        fs::remove_dir(mdmanager.join("sections")).unwrap();
        symlink(outside.path(), mdmanager.join("sections")).unwrap();
        assert!(
            Workspace::load(&manifest)
                .unwrap_err()
                .contains("outside the repository's .mdmanager/")
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_management_never_replaces_target_symlinks() {
        use std::os::unix::fs::symlink;

        for resolving in [false, true] {
            let temp = TempDir::new().unwrap();
            let plan = create_plan(temp.path(), "agents", "created\n").unwrap();
            let referent = temp.path().join("referent");
            if resolving {
                fs::write(&referent, "foreign sentinel").unwrap();
            }
            symlink(&referent, &plan.target_path).unwrap();
            assert!(plan.apply().unwrap_err().contains("symlink"));
            assert_eq!(fs::read_link(&plan.target_path).unwrap(), referent);
            assert!(!plan.section_path.exists());
            assert!(!plan.manifest_path.exists());
            if resolving {
                assert_eq!(fs::read(&referent).unwrap(), b"foreign sentinel");
            } else {
                assert!(!referent.exists());
            }
        }

        let repository = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );
        fs::write(repository.path().join("AGENTS.md"), "shared\n").unwrap();
        symlink("AGENTS.md", repository.path().join("CLAUDE.md")).unwrap();

        let error = adopt(repository.path(), "claude").unwrap_err();
        assert!(error.contains("CLAUDE.md is a symlink"));
        assert!(!repository.path().join(".mdmanager/project.toml").exists());

        fs::remove_file(repository.path().join("CLAUDE.md")).unwrap();
        fs::write(repository.path().join("CLAUDE.md"), "claude\n").unwrap();
        let workspace = adopt(repository.path(), "claude").unwrap();
        let reviewed = workspace.inspect("claude").unwrap();
        fs::remove_file(repository.path().join("CLAUDE.md")).unwrap();
        symlink("AGENTS.md", repository.path().join("CLAUDE.md")).unwrap();

        let error = workspace.apply(&reviewed).unwrap_err();
        assert!(error.contains("CLAUDE.md is a symlink"));
        assert!(
            fs::symlink_metadata(repository.path().join("CLAUDE.md"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
