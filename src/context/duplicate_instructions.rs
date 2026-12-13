//! Duplicate instructions: the same text reaching one Context runtime twice at startup. Context
//! warns once per group of loaded files that have identical text, contain the same Personal
//! (Global catalog) or Project Sections, or share paragraphs of at least `MIN_PARAGRAPH_BYTES`.
//! Each runtime's resolver decides which files load and what text each sends; this module only
//! compares them. A file whose text another file supplied in part, such as an Antigravity
//! include, is compared whole, names the parts the repeated text came through, and is also checked
//! for parts that repeat each other or the rest of the file. Unsupported: duplicates in files that
//! load later, such as path-filtered rules and subfolder instructions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::ops::Range;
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
    /// Antigravity plugin that loads it.
    pub(super) fix: Option<String>,
    /// A runtime setting that stops this copy together with every other file it gates, such as
    /// Grok's `[compat.cursor] rules` cell. It fixes a duplicate only when exactly one copy stays
    /// outside it and each copy it stops holds nothing but the repeated text, and it never
    /// replaces editing the files.
    pub(super) setting_fix: Option<String>,
    /// Parts of `text` that other files supplied, in text order. An empty part names a file the
    /// runtime would have included but could not read, which Context still watches.
    pub(super) parts: Vec<IncludedText>,
}

/// Text one loaded file takes from another, such as an Antigravity `@[label](path)` include.
pub(super) struct IncludedText {
    /// Byte range of the included text in the including file's `text`.
    pub(super) range: Range<usize>,
    pub(super) path: PathBuf,
    /// The included file as Context displays it, with its owner, such as Claude's user
    /// instructions.
    pub(super) display: String,
    /// The line of the including file that includes it.
    pub(super) line: usize,
    /// How to stop it loading, such as dropping the include.
    pub(super) fix: String,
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

/// Whether `text` holds nothing beyond the `repeated` texts but Markdown headings and blank
/// lines, so that no longer loading it loses no other instruction.
pub(super) fn holds_only_repeated_text(text: &str, repeated: &[&str]) -> bool {
    let mut rest = text.to_owned();
    for repeated in repeated.iter().map(|text| text.trim()) {
        if !repeated.is_empty() {
            rest = rest.replace(repeated, "");
        }
    }
    rest.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with('#')
    })
}

/// A Claude or Grok rule's text without its leading `---` frontmatter, which both runtimes drop.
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

/// The fix that fits a duplicate group: editing the files, then each file's own `fix` and the
/// fixes of the `parts` the repeated text came through, without the edit when each file has one
/// of those, then each `setting_fix` that leaves exactly one copy loading and drops only copies
/// that hold nothing but `repeated_text`. Claude can also exclude a file or import a same-folder
/// AGENTS.md from CLAUDE.md instead of copying it; other runtimes drop the copy.
fn duplicate_fix(
    runtime: ContextRuntime,
    files: &[&LoadedInstructions],
    parts: &[Vec<&IncludedText>],
    repeated: Repeated,
    repeated_text: &[&str],
) -> String {
    let edit = match repeated {
        Repeated::IdenticalText => "remove the extra file",
        Repeated::Sections => "compose them into only one of these files",
        Repeated::Paragraphs => "keep that text in only one file",
    };
    let mut fixes = Vec::new();
    if files
        .iter()
        .zip(parts)
        .any(|(file, parts)| file.fix.is_none() && parts.is_empty())
    {
        fixes.push(edit);
    }
    let own = files.iter().filter_map(|file| file.fix.as_deref());
    let included = parts.iter().flatten().map(|part| part.fix.as_str());
    for fix in own.chain(included) {
        if !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    for setting in files.iter().filter_map(|file| file.setting_fix.as_deref()) {
        let (stopped, kept): (Vec<&LoadedInstructions>, Vec<_>) = files
            .iter()
            .partition(|file| file.setting_fix.as_deref() == Some(setting));
        let fixes_the_duplicate = kept.len() == 1
            && stopped
                .iter()
                .all(|file| holds_only_repeated_text(&file.text, repeated_text));
        if fixes_the_duplicate && !fixes.contains(&setting) {
            fixes.push(setting);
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

/// The parts of `file` that hold some of `repeated`, the text a duplicate group shares.
fn repeated_parts<'a>(file: &'a LoadedInstructions, repeated: &[&str]) -> Vec<&'a IncludedText> {
    file.parts
        .iter()
        .filter(|part| {
            // An empty part, such as an include agy leaves literal, holds no text.
            !part.range.is_empty()
                && repeated.iter().filter(|text| !text.is_empty()).any(|text| {
                    file.text.match_indices(text).any(|(start, found)| {
                        start < part.range.end && part.range.start < start + found.len()
                    })
                })
        })
        .collect()
}

/// Warnings for instructions that reach `runtime` twice, one per group of `loaded` files, in load
/// order: identical text, then shared Personal or Project Sections, then shared paragraphs. Files
/// with identical text are reported once, not again for their Sections and paragraphs. A file
/// with `parts` is then checked on its own for parts that repeat each other or the rest of it.
/// Every warning starts with `Duplicate instructions:`.
pub(super) fn duplicate_instruction_warnings(
    runtime: ContextRuntime,
    loaded: &[LoadedInstructions],
    directory: &Path,
    global: Option<&GlobalConfig>,
) -> Vec<String> {
    let sections = known_sections(directory, global);
    let mut identities = HashSet::new();
    let loaded = loaded
        .iter()
        .filter(|file| identities.insert(&file.identity))
        .collect::<Vec<_>>();
    let mut warnings = compare_loaded_instructions(runtime, &loaded, &sections);
    for file in loaded.iter().filter(|file| !file.parts.is_empty()) {
        let segments = included_segments(file);
        let segments = segments.iter().collect::<Vec<_>>();
        warnings.extend(compare_loaded_instructions(runtime, &segments, &sections));
    }
    warnings
}

/// A file with parts split into its own text, with each part removed, and one copy per part, each
/// named after the line that includes it.
fn included_segments(file: &LoadedInstructions) -> Vec<LoadedInstructions> {
    let mut own = String::new();
    let mut copied = 0;
    for part in &file.parts {
        own.push_str(&file.text[copied..part.range.start]);
        copied = part.range.end;
    }
    own.push_str(&file.text[copied..]);
    let mut segments = vec![LoadedInstructions {
        path: file.path.clone(),
        display: file.display.clone(),
        identity: FileIdentity::Separate(0),
        text: own,
        fix: file.fix.clone(),
        setting_fix: file.setting_fix.clone(),
        parts: Vec::new(),
    }];
    for part in &file.parts {
        segments.push(LoadedInstructions {
            path: part.path.clone(),
            display: format!(
                "{} [included at {}:{}]",
                part.display, file.display, part.line
            ),
            identity: FileIdentity::Separate(segments.len()),
            text: file.text[part.range.clone()].to_owned(),
            fix: Some(part.fix.clone()),
            setting_fix: None,
            parts: Vec::new(),
        });
    }
    segments
}

/// The duplicate warnings among `loaded`, files of distinct identity.
fn compare_loaded_instructions(
    runtime: ContextRuntime,
    loaded: &[&LoadedInstructions],
    sections: &[(String, Arc<str>)],
) -> Vec<String> {
    if loaded.len() < 2 {
        return Vec::new();
    }
    let texts = loaded
        .iter()
        .map(|file| file.text.trim())
        .collect::<Vec<_>>();
    // Each file of a group with the parts that hold `repeated`, named after its display.
    let describe = |files: &[usize], repeated: &[&str], kind: Repeated| {
        let group = files.iter().map(|index| loaded[*index]).collect::<Vec<_>>();
        let parts = group
            .iter()
            .map(|file| repeated_parts(file, repeated))
            .collect::<Vec<_>>();
        let names = group
            .iter()
            .zip(&parts)
            .map(|(file, parts)| {
                if parts.is_empty() {
                    return file.display.clone();
                }
                let included = parts
                    .iter()
                    .map(|part| format!("includes {} at line {}", part.display, part.line))
                    .collect::<Vec<_>>();
                format!("{} [{}]", file.display, included.join("; "))
            })
            .collect::<Vec<_>>();
        let names = match names.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => names.concat(),
        };
        (
            names,
            duplicate_fix(runtime, &group, &parts, kind, repeated),
        )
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
            let (names, fix) = describe(files, &[texts[files[0]]], Repeated::IdenticalText);
            format!(
                "Duplicate instructions: {} loads identical text from {names}; {fix}",
                runtime.label(),
            )
        })
        .collect::<Vec<_>>();

    let mut sections_by_files: BTreeMap<Vec<usize>, Vec<(&str, &str)>> = BTreeMap::new();
    for (id, content) in sections {
        let content = content.trim();
        let files = (0..loaded.len())
            .filter(|index| texts[*index].contains(content))
            .collect::<Vec<_>>();
        if files.len() > 1 && !same_text(&files) {
            let ids = sections_by_files.entry(files).or_default();
            if !ids.iter().any(|(known, _)| known == id) {
                ids.push((id.as_str(), content));
            }
        }
    }
    let mut paragraph_files: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, text) in texts.iter().enumerate() {
        for paragraph in instruction_paragraphs(text) {
            paragraph_files.entry(paragraph).or_default().push(index);
        }
    }
    let mut paragraphs_by_files: BTreeMap<Vec<usize>, Vec<String>> = BTreeMap::new();
    for (paragraph, files) in paragraph_files {
        if files.len() > 1 && !same_text(&files) && !sections_by_files.contains_key(&files) {
            paragraphs_by_files
                .entry(files)
                .or_default()
                .push(paragraph);
        }
    }
    warnings.extend(sections_by_files.iter().map(|(files, ids)| {
        let contents = ids.iter().map(|(_, content)| *content).collect::<Vec<_>>();
        let ids = ids.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let (names, fix) = describe(files, &contents, Repeated::Sections);
        format!(
            "Duplicate instructions: {} loads Sections {} from each of {names}; {fix}",
            runtime.label(),
            ids.join(", "),
        )
    }));
    warnings.extend(paragraphs_by_files.iter().map(|(files, shared)| {
        let count = shared.len();
        let paragraphs = if count == 1 {
            "paragraph"
        } else {
            "paragraphs"
        };
        let shared = shared.iter().map(String::as_str).collect::<Vec<_>>();
        let (names, fix) = describe(files, &shared, Repeated::Paragraphs);
        format!(
            "Duplicate instructions: {} loads {count} shared {paragraphs} from {names}; {fix}",
            runtime.label(),
        )
    }));
    warnings
}
