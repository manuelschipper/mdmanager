//! Duplicate instructions: the same text reaching one Context runtime twice at startup. Context
//! warns once per group of loaded files that have identical text, contain the same Personal
//! (Global catalog) or Project Sections, or share paragraphs of at least `MIN_PARAGRAPH_BYTES`.
//! Each runtime's resolver decides which files load and what text each sends; this module only
//! compares them. Unsupported: duplicates in files that load later, such as path-filtered rules
//! and subfolder instructions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{ContextRuntime, claude_filename_matches, is_rule_path};
use crate::config::GlobalConfig;
use crate::project::Workspace;

/// Shared paragraphs shorter than this, such as a one-line heading, do not count as duplicates.
const MIN_PARAGRAPH_BYTES: usize = 40;

/// One file's instruction text as a runtime sends it at startup.
pub(super) struct LoadedInstructions {
    pub(super) path: PathBuf,
    /// The file as Context displays it.
    pub(super) display: String,
    /// Files with one identity load once, such as two paths to one file, and are not duplicates.
    pub(super) identity: FileIdentity,
    pub(super) text: String,
    /// How to stop this copy loading when deleting the file is not the fix, such as disabling the
    /// Antigravity plugin that loads it or dropping the include that inlines it.
    pub(super) fix: Option<String>,
}

/// Which file a loaded path reads. On Unix two paths to one file, through a symlink or a hard
/// link, share a device and inode; elsewhere they share a canonical path. `Path` also marks a
/// path a runtime reads on its own even when another path reaches the same file.
#[derive(Debug, Eq, Hash, PartialEq)]
pub(super) enum FileIdentity {
    Inode {
        device: u64,
        inode: u64,
    },
    Path(PathBuf),
    /// One of the copies a runtime loads separately, numbered in load order: its resolver has
    /// already merged the paths the runtime reads once, as Antigravity's does.
    Separate(usize),
}

/// The identity of the file `path` reads; a missing file is identified by its path.
pub(super) fn file_identity(path: &Path) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if let Ok(metadata) = fs::metadata(path) {
            return FileIdentity::Inode {
                device: metadata.dev(),
                inode: metadata.ino(),
            };
        }
    }
    FileIdentity::Path(fs::canonicalize(path).unwrap_or_else(|_| path.to_owned()))
}

/// A Claude or Grok rule's text without its leading `---` frontmatter, which both runtimes drop.
/// The Cursor editor parses headers its own way (`cursor_rule_body`).
pub(super) fn rule_without_frontmatter(content: &str) -> &str {
    let Some(header) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return content;
    };
    let mut end = 0;
    for line in header.split_inclusive('\n') {
        end += line.len();
        if line.trim_end() == "---" {
            return &header[end..];
        }
    }
    content
}

/// Paragraphs long enough that sharing one means two files repeat an instruction.
fn instruction_paragraphs(text: &str) -> HashSet<String> {
    text.replace("\r\n", "\n")
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| paragraph.len() >= MIN_PARAGRAPH_BYTES)
        .map(str::to_owned)
        .collect()
}

/// Section bodies mdmanager composes: Personal Sections from the Global catalog and the
/// launch directory's Project Sections.
fn known_sections(directory: &Path, global: Option<&GlobalConfig>) -> Vec<(String, Arc<str>)> {
    let mut sections = global.map_or_else(Vec::new, |global| {
        global
            .manifest
            .sections
            .iter()
            .filter_map(|section| {
                Some((
                    section.id.clone(),
                    global.section_content(&section.id)?.into(),
                ))
            })
            .collect::<Vec<_>>()
    });
    if let Ok(Some(project)) = Workspace::discover(directory) {
        sections.extend(project.manifest.sections.iter().filter_map(|section| {
            Some((
                section.id.clone(),
                project.section_content(&section.id)?.clone(),
            ))
        }));
    }
    sections.retain(|(_, content)| !content.trim().is_empty());
    sections
}

/// What two or more loaded files repeat; it selects the warning's fix.
#[derive(Clone, Copy)]
enum Repeated {
    IdenticalText,
    Sections,
    Paragraphs,
}

/// The fix that fits a duplicate group: editing the files, then each file's own `fix`, without
/// the edit when every file has its own. Claude can also exclude a file or import a same-folder
/// AGENTS.md from CLAUDE.md instead of copying it; other runtimes drop the copy.
fn duplicate_fix(
    runtime: ContextRuntime,
    files: &[&LoadedInstructions],
    repeated: Repeated,
) -> String {
    let edit = match repeated {
        Repeated::IdenticalText => "remove the extra file",
        Repeated::Sections => "compose them into only one of these files",
        Repeated::Paragraphs => "keep that text in only one file",
    };
    let mut fixes = Vec::new();
    if files.iter().any(|file| file.fix.is_none()) {
        fixes.push(edit);
    }
    for fix in files.iter().filter_map(|file| file.fix.as_deref()) {
        if !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    let remove = fixes.join(", or ");
    if runtime != ContextRuntime::Claude {
        return remove;
    }
    let exclude = "exclude one with claudeMdExcludes in .claude/settings.local.json";
    let import = files.iter().find(|claude| {
        claude_filename_matches(&claude.path, "CLAUDE.md")
            && !is_rule_path(&claude.path)
            && files.iter().any(|agents| {
                claude_filename_matches(&agents.path, "AGENTS.md")
                    && agents.path.parent() == claude.path.parent()
            })
    });
    match import {
        Some(claude) => format!(
            "{remove}, {exclude}, or replace the copy in {} with an @AGENTS.md line",
            claude.display
        ),
        None => format!("{remove} or {exclude}"),
    }
}

/// Warnings for instructions that reach `runtime` twice, one per group of `loaded` files, in load
/// order: identical text, then shared Personal or Project Sections, then shared paragraphs. Files
/// with identical text are reported once, not again for their Sections and paragraphs. Every
/// warning starts with `Duplicate instructions:`.
pub(super) fn duplicate_instruction_warnings(
    runtime: ContextRuntime,
    loaded: &[LoadedInstructions],
    directory: &Path,
    global: Option<&GlobalConfig>,
) -> Vec<String> {
    let mut identities = HashSet::new();
    let loaded = loaded
        .iter()
        .filter(|file| identities.insert(&file.identity))
        .collect::<Vec<_>>();
    if loaded.len() < 2 {
        return Vec::new();
    }
    let texts = loaded
        .iter()
        .map(|file| file.text.trim())
        .collect::<Vec<_>>();
    let group = |files: &[usize]| files.iter().map(|index| loaded[*index]).collect::<Vec<_>>();
    let names = |files: &[usize]| {
        let names = files
            .iter()
            .map(|index| loaded[*index].display.as_str())
            .collect::<Vec<_>>();
        match names.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => names.concat(),
        }
    };

    let mut identical: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, text) in texts
        .iter()
        .enumerate()
        .filter(|(_, text)| !text.is_empty())
    {
        identical.entry(text).or_default().push(index);
    }
    let mut groups = identical
        .into_values()
        .filter(|files| files.len() > 1)
        .collect::<Vec<_>>();
    groups.sort();
    let same_text = |files: &[usize]| {
        groups
            .iter()
            .any(|group| files.iter().all(|file| group.contains(file)))
    };
    let mut warnings = groups
        .iter()
        .map(|files| {
            format!(
                "Duplicate instructions: {} loads identical text from {}; {}",
                runtime.label(),
                names(files),
                duplicate_fix(runtime, &group(files), Repeated::IdenticalText)
            )
        })
        .collect::<Vec<_>>();

    let mut sections_by_files: BTreeMap<Vec<usize>, Vec<String>> = BTreeMap::new();
    for (id, content) in known_sections(directory, global) {
        let files = (0..loaded.len())
            .filter(|index| texts[*index].contains(content.trim()))
            .collect::<Vec<_>>();
        if files.len() > 1 && !same_text(&files) {
            let ids = sections_by_files.entry(files).or_default();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let mut paragraph_files: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, text) in texts.iter().enumerate() {
        for paragraph in instruction_paragraphs(text) {
            paragraph_files.entry(paragraph).or_default().push(index);
        }
    }
    let mut paragraphs_by_files: BTreeMap<Vec<usize>, usize> = BTreeMap::new();
    for files in paragraph_files.into_values() {
        if files.len() > 1 && !same_text(&files) && !sections_by_files.contains_key(&files) {
            *paragraphs_by_files.entry(files).or_default() += 1;
        }
    }
    warnings.extend(sections_by_files.iter().map(|(files, ids)| {
        format!(
            "Duplicate instructions: {} loads Sections {} from each of {}; {}",
            runtime.label(),
            ids.join(", "),
            names(files),
            duplicate_fix(runtime, &group(files), Repeated::Sections)
        )
    }));
    warnings.extend(paragraphs_by_files.iter().map(|(files, count)| {
        let paragraphs = if *count == 1 {
            "paragraph"
        } else {
            "paragraphs"
        };
        format!(
            "Duplicate instructions: {} loads {count} shared {paragraphs} from {}; {}",
            runtime.label(),
            names(files),
            duplicate_fix(runtime, &group(files), Repeated::Paragraphs)
        )
    }));
    warnings
}
