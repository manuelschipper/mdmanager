use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use similar::TextDiff;

use crate::config::{
    GlobalConfig, Paths, atomic_write, persist_atomic_create, prepare_atomic_create,
    recorded_target_display_name, sha256_hex,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    active_profile: Option<String>,
    #[serde(default)]
    targets: IndexMap<String, AppliedTarget>,
    /// Records a target's newer path displaced from `targets`: the target moved, or its ID was
    /// reused for another path. One target ID may own several of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retired: Vec<RetiredRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AppliedTarget {
    path: String,
    hash: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RetiredRecord {
    target: String,
    path: String,
    hash: String,
}

impl State {
    /// Every ownership record as (target ID, path, hash): each target's current record, then
    /// the records displaced from `targets`.
    fn records(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.targets
            .iter()
            .map(|(id, applied)| (id.as_str(), applied.path.as_str(), applied.hash.as_str()))
            .chain(self.retired.iter().map(|record| {
                (
                    record.target.as_str(),
                    record.path.as_str(),
                    record.hash.as_str(),
                )
            }))
    }

    /// Removes every record of `path` except `keep`'s own target record, and returns the target
    /// IDs that recorded it.
    fn remove_records_at(&mut self, path: &str, keep: Option<&str>) -> Vec<String> {
        let mut removed = Vec::new();
        self.targets.retain(|id, applied| {
            let drop = applied.path == path && Some(id.as_str()) != keep;
            if drop {
                removed.push(id.clone());
            }
            !drop
        });
        self.retired.retain(|record| {
            let drop = record.path == path;
            if drop {
                removed.push(record.target.clone());
            }
            !drop
        });
        removed
    }
}

/// Why Global deployment state could not be loaded. Doctor repairs only `Invalid` state: an
/// unreadable file may still hold valid ownership records once its permissions are fixed.
#[derive(Clone, Debug)]
pub(crate) enum StateLoadError {
    Unreadable(String),
    Invalid(String),
}

impl std::fmt::Display for StateLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(message) | Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

// Explicit unlock also releases the lock if a spawned process briefly inherited the
// descriptor before exec. The stable lock file itself is never removed.
struct GlobalMutationLock(fs::File);

impl Drop for GlobalMutationLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Global target status: how a configured Global target file on disk compares with
/// the active Profile's rendered composition. `label()` owns the displayed status
/// vocabulary shared by the CLI and TUI.
pub(crate) enum GlobalTargetStatus {
    Current,
    Stale,
    Modified,
    Unmanaged,
    Missing,
    Symlink,
    DanglingSymlink,
}

impl GlobalTargetStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "out of sync",
            Self::Modified => "changed on disk",
            Self::Unmanaged => "existing · not managed by mdmanager",
            Self::Missing => "not found",
            Self::Symlink => "symlink",
            Self::DanglingSymlink => "dangling symlink",
        }
    }

    pub(crate) const fn needs_force(self) -> bool {
        matches!(
            self,
            Self::Modified | Self::Unmanaged | Self::Symlink | Self::DanglingSymlink
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TargetView {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    pub(crate) expected: String,
    pub(crate) status: GlobalTargetStatus,
    pub(crate) diff: String,
    // Content comparison is independent of deployment ownership and CLI labels.
    pub(crate) difference: Option<String>,
    fingerprint: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ApplyReport {
    pub(crate) id: String,
    pub(crate) previous: GlobalTargetStatus,
    pub(crate) backup: Option<PathBuf>,
    /// Another target ID whose retired ownership record of this same path this target took over.
    pub(crate) carried_from: Option<String>,
}

/// What one Global apply did: each selected target, then the retired ownership records it
/// cleared because their files are gone.
#[derive(Clone, Debug)]
pub(crate) struct ApplyOutcome {
    pub(crate) targets: Vec<ApplyReport>,
    pub(crate) cleared: Vec<RetiredTarget>,
}

/// Retired target status: how a file mdmanager wrote, and that no target of the active
/// Profile writes now, compares with the SHA-256 hash in its ownership record. A refused
/// manifest has no active Profile, so `inspect_recorded_files` judges every record this way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RetiredTargetStatus {
    Unchanged,
    Changed,
    Missing,
    /// The path exists but cannot be read (permissions); mdmanager cannot compare it.
    Unreadable,
}

impl RetiredTargetStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Changed => "changed",
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Why no target of the Profile writes a recorded file any more.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RetiredReason {
    /// The record's target ID left the catalog.
    RemovedFromCatalog,
    /// The target is in the catalog, but the Profile does not deploy it, or no valid Profile
    /// is active.
    NotInProfile,
    /// The Profile still deploys the target, at this new path.
    PathChanged(PathBuf),
}

impl RetiredReason {
    /// The retired reason as a short phrase, relative to `profile`, the Profile the record was
    /// judged against (`None`: no valid active Profile).
    pub(crate) fn phrase(&self, profile: Option<&str>) -> String {
        match (self, profile) {
            (Self::RemovedFromCatalog, _) => "not in the catalog".into(),
            (Self::NotInProfile, Some(profile)) => format!("not in Profile {profile}"),
            (Self::NotInProfile, None) => "no active Profile".into(),
            (Self::PathChanged(path), _) => format!("target now writes {}", path.display()),
        }
    }
}

/// Retired ownership: a state record of a Global file mdmanager wrote, kept after its target
/// left the catalog or the active Profile, or moved. The path identifies it. mdmanager never
/// deletes the file; the record clears when an apply finds the file gone, when
/// `mdmanager release PATH` removes it, or when a target writes the same path again and takes
/// the record over.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RetiredTarget {
    pub(crate) id: String,
    /// The display name of the recorded target (`recorded_target_display_name`).
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) status: RetiredTargetStatus,
    pub(crate) reason: RetiredReason,
    hash: String,
    // The bytes on disk when inspected, so a reviewed release refuses any later edit.
    fingerprint: Option<String>,
}

/// A recorded file: a Global file deployment state says mdmanager wrote, read without the
/// Global manifest. When the manifest is refused, no Profile says which records are current,
/// so the record and its hash are the only ownership evidence left to show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordedFile {
    pub(crate) id: String,
    /// The display name of the recorded target (`recorded_target_display_name`).
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) status: RetiredTargetStatus,
}

/// Every ownership record in Global deployment state, one per path in state order, with its
/// file compared against the recorded hash. Reads no manifest, so it works while the manifest
/// is refused or absent.
pub(crate) fn inspect_recorded_files(paths: &Paths) -> Result<Vec<RecordedFile>, StateLoadError> {
    let state = read_state(paths)?;
    let mut seen = HashSet::new();
    Ok(state
        .records()
        .filter(|(_, path, _)| seen.insert(*path))
        .map(|(id, path, hash)| {
            let path = PathBuf::from(path);
            let (status, _) = recorded_file_status(&path, hash);
            RecordedFile {
                id: id.to_owned(),
                name: recorded_target_display_name(id, &path, paths),
                path,
                status,
            }
        })
        .collect())
}

pub(crate) fn active_profile(global: &GlobalConfig) -> Result<Option<String>, String> {
    let profile = recorded_active_profile(global)?;
    if let Some(profile) = &profile
        && !global.manifest.profiles.contains_key(profile)
    {
        return Err(format!(
            "active Profile `{profile}` no longer exists in {}; run `mdmanager doctor`",
            global.paths.config.display()
        ));
    }
    Ok(profile)
}

pub(crate) fn recorded_active_profile(global: &GlobalConfig) -> Result<Option<String>, String> {
    Ok(load_state(global)?.active_profile)
}

/// Why the deployment state file cannot be loaded, or `None` when it loads.
pub(crate) fn state_load_error(global: &GlobalConfig) -> Option<StateLoadError> {
    read_state(&global.paths).err()
}

pub(crate) fn matching_profiles_on_disk(global: &GlobalConfig) -> Result<Vec<String>, String> {
    let mut matching = Vec::new();
    for profile in global.profile_names() {
        if matching_targets_on_disk(global, profile)?.len()
            == global.profile_target_names(profile)?.count()
        {
            matching.push(profile.to_owned());
        }
    }
    Ok(matching)
}

pub(crate) fn matching_targets_on_disk(
    global: &GlobalConfig,
    profile: &str,
) -> Result<Vec<String>, String> {
    let mut matching = Vec::new();
    for target in global.profile_target_names(profile)? {
        let path = global.target_path(target)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
        };
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            continue;
        }
        let bytes = fs::read(&path)
            .map_err(|error| format!("cannot read deployed target {}: {error}", path.display()))?;
        if bytes == global.render(profile, target)?.as_bytes() {
            matching.push(target.to_owned());
        }
    }
    Ok(matching)
}

pub(crate) fn repair_state(global: &GlobalConfig, profile: &str) -> Result<(), String> {
    let _lock = lock_mutation(global)?;
    ensure_state_still_invalid(global)?;
    global.ensure_unchanged()?;
    if !global.manifest.profiles.contains_key(profile) {
        return Err(format!(
            "unknown profile {profile}; expected one of: {}",
            global.profile_names().collect::<Vec<_>>().join(", ")
        ));
    }
    let matching = matching_targets_on_disk(global, profile)?
        .into_iter()
        .collect::<HashSet<_>>();
    let mut state = State {
        active_profile: Some(profile.to_owned()),
        ..State::default()
    };
    for target in global
        .profile_target_names(profile)?
        .filter(|target| matching.contains(*target))
    {
        let path = global.target_path(target)?;
        let expected = global.render(profile, target)?;
        state.targets.insert(
            target.to_owned(),
            AppliedTarget {
                path: path.display().to_string(),
                hash: sha256_hex(expected.as_bytes()),
            },
        );
    }
    save_state(global, &state)
}

pub(crate) fn clear_state(global: &GlobalConfig) -> Result<(), String> {
    let _lock = lock_mutation(global)?;
    ensure_state_still_invalid(global)?;
    global.ensure_unchanged()?;
    save_state(global, &State::default())
}

pub(crate) fn inspect(global: &GlobalConfig, profile: &str) -> Result<Vec<TargetView>, String> {
    let state = load_state(global)?;
    global
        .profile_target_names(profile)?
        .map(|target| inspect_target(global, &state, profile, target))
        .collect()
}

/// The Profile retired records are judged against: the recorded active Profile while the
/// manifest still defines it. Without one (none recorded, the Profile was removed, or the
/// catalog has no targets) every record is retired.
pub(crate) fn retirement_profile(global: &GlobalConfig) -> Result<Option<String>, String> {
    Ok(recorded_active_profile(global)?
        .filter(|profile| global.manifest.profiles.contains_key(profile)))
}

/// Retired ownership records relative to `profile` (no Profile: every record), in state order.
pub(crate) fn inspect_retired(
    global: &GlobalConfig,
    profile: Option<&str>,
) -> Result<Vec<RetiredTarget>, String> {
    retired_targets(global, &load_state(global)?, profile)
}

// A record is retired when no target of the Profile writes its path. A record whose path a
// Profile target writes is that target's ownership evidence (see `ownership_record`), whatever
// target ID recorded it.
fn retired_targets(
    global: &GlobalConfig,
    state: &State,
    profile: Option<&str>,
) -> Result<Vec<RetiredTarget>, String> {
    let deployed = match profile {
        Some(profile) => global.profile_target_names(profile)?.collect::<Vec<_>>(),
        None => Vec::new(),
    };
    let written = deployed
        .iter()
        .map(|target| Ok(global.target_path(target)?.display().to_string()))
        .collect::<Result<HashSet<_>, String>>()?;
    let mut retired = Vec::new();
    for (id, path, hash) in state.records() {
        if written.contains(path) {
            continue;
        }
        let reason = if !global.manifest.targets.contains_key(id) {
            RetiredReason::RemovedFromCatalog
        } else if deployed.contains(&id) {
            RetiredReason::PathChanged(global.target_path(id)?)
        } else {
            RetiredReason::NotInProfile
        };
        let path = PathBuf::from(path);
        let (status, fingerprint) = recorded_file_status(&path, hash);
        retired.push(RetiredTarget {
            id: id.to_owned(),
            name: recorded_target_display_name(id, &path, &global.paths),
            status,
            path,
            reason,
            hash: hash.to_owned(),
            fingerprint,
        });
    }
    Ok(retired)
}

// mdmanager wrote a regular file; anything else at the path (a symlink, a directory, other
// bytes) is a change since then. No file can exist below a missing folder or a regular file.
// A retired file that cannot be read is reported, never an error, so it cannot block
// commands about other files. Returns the status and a fingerprint of what is on disk.
fn recorded_file_status(path: &Path, hash: &str) -> (RetiredTargetStatus, Option<String>) {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return (RetiredTargetStatus::Missing, None);
        }
        Err(_) => return (RetiredTargetStatus::Unreadable, None),
    };
    if metadata.file_type().is_symlink() {
        let destination = fs::read_link(path).ok();
        let fingerprint =
            destination.map(|destination| format!("symlink:{}", destination.display()));
        return (RetiredTargetStatus::Changed, fingerprint);
    }
    if !metadata.is_file() {
        return (RetiredTargetStatus::Changed, Some("other".into()));
    }
    let Ok(bytes) = fs::read(path) else {
        return (RetiredTargetStatus::Unreadable, None);
    };
    let current = sha256_hex(&bytes);
    let status = if current == hash {
        RetiredTargetStatus::Unchanged
    } else {
        RetiredTargetStatus::Changed
    };
    (status, Some(format!("file:{current}")))
}

// Removes the records of retired files that are gone: they have nothing left to protect.
fn clear_missing_records(
    global: &GlobalConfig,
    state: &mut State,
    profile: Option<&str>,
) -> Result<Vec<RetiredTarget>, String> {
    let missing = retired_targets(global, state, profile)?
        .into_iter()
        .filter(|retired| retired.status == RetiredTargetStatus::Missing)
        .collect::<Vec<_>>();
    for retired in &missing {
        state.remove_records_at(&retired.path.display().to_string(), None);
    }
    Ok(missing)
}

/// Settles state while the catalog has no targets, so no Profile can be applied: clears the
/// records of retired files that are gone and the active Profile, and returns those records.
pub(crate) fn settle_without_targets(global: &GlobalConfig) -> Result<Vec<RetiredTarget>, String> {
    let _lock = lock_mutation(global)?;
    global.ensure_unchanged()?;
    if !global.manifest.targets.is_empty() {
        return Err("the catalog has targets; run `mdmanager apply PROFILE`".into());
    }
    let mut state = load_state(global)?;
    let cleared = clear_missing_records(global, &mut state, None)?;
    if !cleared.is_empty() || state.active_profile.is_some() {
        state.active_profile = None;
        save_state(global, &state)?;
    }
    Ok(cleared)
}

/// Removes one retired ownership record and leaves its file in place. `reviewed` is the record
/// the user confirmed; a record that changed since (another apply, an edited file) is refused.
pub(crate) fn release_retired(
    global: &GlobalConfig,
    reviewed: &RetiredTarget,
) -> Result<(), String> {
    let _lock = lock_mutation(global)?;
    global.ensure_unchanged()?;
    let profile = retirement_profile(global)?;
    let mut state = load_state(global)?;
    let current = retired_targets(global, &state, profile.as_deref())?
        .into_iter()
        .find(|retired| retired.path == reviewed.path);
    if current.as_ref() != Some(reviewed) {
        return Err(format!(
            "the retired record of {} changed after review; inspect and confirm again",
            reviewed.path.display()
        ));
    }
    state.remove_records_at(&reviewed.path.display().to_string(), None);
    save_state(global, &state)
}

pub(crate) fn inspect_one(
    global: &GlobalConfig,
    profile: &str,
    target: &str,
) -> Result<TargetView, String> {
    let state = load_state(global)?;
    inspect_target(global, &state, profile, target)
}

fn inspect_target(
    global: &GlobalConfig,
    state: &State,
    profile: &str,
    target: &str,
) -> Result<TargetView, String> {
    let expected = global.render(profile, target)?;
    let path = global.target_path(target)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    };

    let (status, old, fingerprint, symlink, matches_content) = if let Some(metadata) = metadata {
        if metadata.file_type().is_dir() {
            return Err(format!(
                "target path {} is a directory; inspect it and move it out of the target path before applying",
                path.display()
            ));
        }
        let (bytes, dangling) = match fs::read(&path) {
            Ok(bytes) => (bytes, false),
            Err(error)
                if metadata.file_type().is_symlink()
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::IsADirectory
                    ) =>
            {
                (vec![], error.kind() == std::io::ErrorKind::NotFound)
            }
            Err(error) => {
                return Err(format!(
                    "cannot read deployed target {}: {error}",
                    path.display()
                ));
            }
        };
        let target_hash = sha256_hex(&bytes);
        let symlink = if metadata.file_type().is_symlink() {
            let destination = fs::read_link(&path)
                .map_err(|error| format!("cannot inspect symlink {}: {error}", path.display()))?;
            Some((destination, dangling))
        } else {
            None
        };
        let fingerprint = if let Some((destination, _)) = &symlink {
            format!("symlink:{}:{target_hash}", destination.display())
        } else {
            format!("file:{target_hash}")
        };
        let old = String::from_utf8_lossy(&bytes).into_owned();
        let applied = ownership_record(state, target, &path.display().to_string());
        let status = if let Some((_, dangling)) = &symlink {
            if *dangling {
                GlobalTargetStatus::DanglingSymlink
            } else {
                GlobalTargetStatus::Symlink
            }
        } else {
            match applied {
                None => GlobalTargetStatus::Unmanaged,
                Some(_) if bytes == expected.as_bytes() => GlobalTargetStatus::Current,
                Some(recorded_hash) if recorded_hash == target_hash => GlobalTargetStatus::Stale,
                Some(_) => GlobalTargetStatus::Modified,
            }
        };
        (
            status,
            old,
            Some(fingerprint),
            symlink,
            bytes == expected.as_bytes(),
        )
    } else {
        (
            GlobalTargetStatus::Missing,
            String::new(),
            None,
            None,
            expected.is_empty(),
        )
    };

    let old_label = if let Some((destination, dangling)) = symlink {
        format!(
            "{} -> {}{}",
            path.display(),
            destination.display(),
            if dangling { " (dangling)" } else { "" }
        )
    } else if status == GlobalTargetStatus::Missing {
        "/dev/null".to_owned()
    } else {
        path.display().to_string()
    };
    let diff = if status == GlobalTargetStatus::Current {
        "No changes.".into()
    } else {
        unified_diff(
            &old,
            &expected,
            &old_label,
            &format!("expected: {profile}/{target}"),
        )
    };
    let difference = (!matches_content).then(|| diff.clone());
    Ok(TargetView {
        id: target.into(),
        path,
        expected,
        status,
        diff,
        difference,
        fingerprint,
    })
}

// Ownership follows the file: the recorded hash of `target`'s own record when it records this
// path, otherwise of any record of this path, such as a retired one. So a target that writes a
// path a retired record holds owns that file while its bytes still match the recorded hash,
// with no migration.
fn ownership_record<'a>(state: &'a State, target: &str, path: &str) -> Option<&'a str> {
    state
        .targets
        .get(target)
        .filter(|applied| applied.path == path)
        .map(|applied| applied.hash.as_str())
        .or_else(|| {
            state
                .records()
                .find(|(_, recorded, _)| *recorded == path)
                .map(|(_, _, hash)| hash)
        })
}

pub(crate) fn apply(
    global: &GlobalConfig,
    profile: &str,
    selected: Option<&[String]>,
    force: bool,
    activate: bool,
) -> Result<ApplyOutcome, String> {
    apply_inner(global, profile, selected, force, activate, None)
}

pub(crate) fn apply_reviewed(
    global: &GlobalConfig,
    profile: &str,
    reviewed: &[TargetView],
    activate: bool,
) -> Result<ApplyOutcome, String> {
    let selected = reviewed
        .iter()
        .map(|view| view.id.clone())
        .collect::<Vec<_>>();
    apply_inner(
        global,
        profile,
        Some(&selected),
        true,
        activate,
        Some(reviewed),
    )
}

fn apply_inner(
    global: &GlobalConfig,
    profile: &str,
    selected: Option<&[String]>,
    force: bool,
    activate: bool,
    reviewed: Option<&[TargetView]>,
) -> Result<ApplyOutcome, String> {
    // Inspection, the reviewed-plan check, target writes and state saves form one
    // transaction, so a concurrent writer cannot interleave or lose ownership entries.
    let _lock = lock_mutation(global)?;
    global.ensure_unchanged()?;
    if !global.manifest.profiles.contains_key(profile) {
        return Err(format!(
            "unknown profile {profile}; expected one of: {}",
            global.profile_names().collect::<Vec<_>>().join(", ")
        ));
    }
    let deployed = global
        .profile_target_names(profile)?
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let target_ids = selected.map_or_else(|| deployed.clone(), <[String]>::to_vec);
    if target_ids.is_empty() {
        return Err("no targets selected".into());
    }
    if target_ids.iter().collect::<HashSet<_>>().len() != target_ids.len() {
        return Err("a target was selected more than once".into());
    }

    let mut views = Vec::new();
    for target in &target_ids {
        if !global.manifest.targets.contains_key(target) {
            return Err(format!(
                "unknown target {target}; expected one of: {}",
                global.target_names().collect::<Vec<_>>().join(", ")
            ));
        }
        views.push(inspect_one(global, profile, target)?);
    }
    if activate && target_ids.len() != deployed.len() {
        return Err("activating a profile requires applying every target in the profile".into());
    }
    if let Some(reviewed) = reviewed
        && (views.len() != reviewed.len()
            || views.iter().zip(reviewed).any(|(current, reviewed)| {
                current.id != reviewed.id
                    || current.path != reviewed.path
                    || current.expected != reviewed.expected
                    || current.status != reviewed.status
                    || current.fingerprint != reviewed.fingerprint
            }))
    {
        return Err("a target changed after review; inspect and confirm again".into());
    }
    if !force && let Some(view) = views.iter().find(|view| view.status.needs_force()) {
        return Err(format!(
            "{} is {}; inspect its diff and retry with --force",
            view.path.display(),
            view.status.label()
        ));
    }

    let mut reports = Vec::new();
    // Records of targets that left the catalog stay: they are retired ownership.
    let mut state = load_state(global)?;
    for view in &views {
        let backup = if view.status.needs_force() {
            Some(backup_target(global, &view.id, &view.path)?)
        } else {
            None
        };
        if view.status != GlobalTargetStatus::Current {
            atomic_write(&view.path, view.expected.as_bytes())?;
        }
        let path = view.path.display().to_string();
        // One file has one record: this target's record replaces any other record of the same
        // path, which carries ownership over.
        let carried_from = state
            .remove_records_at(&path, Some(&view.id))
            .into_iter()
            .find(|id| *id != view.id);
        let previous = state.targets.insert(
            view.id.clone(),
            AppliedTarget {
                path: path.clone(),
                hash: sha256_hex(view.expected.as_bytes()),
            },
        );
        // The target moved or its ID was reused: its previous file stays recorded as retired,
        // unless another target's record already owns that path.
        if let Some(previous) = previous.filter(|previous| {
            previous.path != path
                && !state
                    .targets
                    .values()
                    .any(|applied| applied.path == previous.path)
        }) {
            state.retired.retain(|record| record.path != previous.path);
            state.retired.push(RetiredRecord {
                target: view.id.clone(),
                path: previous.path,
                hash: previous.hash,
            });
        }
        save_state(global, &state)?;
        reports.push(ApplyReport {
            id: view.id.clone(),
            previous: view.status,
            backup,
            carried_from,
        });
    }

    let mut cleared = Vec::new();
    if activate {
        // Records of files this Profile no longer writes stay as retired ownership; only a
        // record whose file is gone has nothing left to protect.
        cleared = clear_missing_records(global, &mut state, Some(profile))?;
        state.active_profile = Some(profile.into());
        save_state(global, &state)?;
    }
    Ok(ApplyOutcome {
        targets: reports,
        cleared,
    })
}

pub(crate) fn state_path(paths: &Paths) -> PathBuf {
    paths.state_dir.join("state.toml")
}

// A stable inode beside state serializes all Global deployment writers.
// Dropping the handle releases the OS lock, including on failure or process exit.
fn lock_mutation(global: &GlobalConfig) -> Result<GlobalMutationLock, String> {
    let path = global.paths.state_dir.join("state.lock");
    fs::create_dir_all(&global.paths.state_dir)
        .map_err(|error| format!("cannot create Global state directory: {error}"))?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| format!("cannot open Global lock {}: {error}", path.display()))?;
    file.lock()
        .map_err(|error| format!("cannot lock Global deployment state: {error}"))?;
    Ok(GlobalMutationLock(file))
}

// Doctor chose a repair after reading invalid state; another writer may have
// replaced it with valid state before the lock was acquired.
fn ensure_state_still_invalid(global: &GlobalConfig) -> Result<(), String> {
    match read_state(&global.paths) {
        Err(StateLoadError::Invalid(_)) => Ok(()),
        Err(StateLoadError::Unreadable(error)) => Err(format!(
            "{error}; doctor repairs only state it can read; fix the file's permissions, then run `mdmanager doctor` again"
        )),
        Ok(_) => Err(
            "Global deployment state changed during repair; run `mdmanager doctor` again".into(),
        ),
    }
}

fn load_state(global: &GlobalConfig) -> Result<State, String> {
    read_state(&global.paths).map_err(|error| error.to_string())
}

fn read_state(paths: &Paths) -> Result<State, StateLoadError> {
    let path = state_path(paths);
    match fs::read_to_string(&path) {
        Ok(source) => toml::from_str(&source).map_err(|error| {
            StateLoadError::Invalid(format!("invalid {}: {error}", path.display()))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(error) => Err(StateLoadError::Unreadable(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

fn save_state(global: &GlobalConfig, state: &State) -> Result<(), String> {
    let source = toml::to_string_pretty(state)
        .map_err(|error| format!("cannot serialize state: {error}"))?;
    atomic_write(&state_path(&global.paths), source.as_bytes())
}

fn backup_target(global: &GlobalConfig, id: &str, path: &Path) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {} for backup: {error}", path.display()))?;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error)
            if metadata.file_type().is_symlink()
                && matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::IsADirectory
                ) =>
        {
            let destination = fs::read_link(path).map_err(|link_error| {
                format!(
                    "cannot read symlink {} for backup: {link_error}",
                    path.display()
                )
            })?;
            let label = if error.kind() == std::io::ErrorKind::NotFound {
                "dangling symlink"
            } else {
                "symlink"
            };
            format!("{label} -> {}\n", destination.display()).into_bytes()
        }
        Err(error) => {
            return Err(format!(
                "cannot read {} for backup: {error}",
                path.display()
            ));
        }
    };
    let directory = global.paths.data_dir.join("backups");
    fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    let mut temporary = prepare_atomic_create(&directory.join(format!("{id}.bak")), &bytes)
        .map_err(|error| format!("cannot prepare backup in {}: {error}", directory.display()))?;
    for number in 0_u64.. {
        let name = if number == 0 {
            format!("{id}.bak")
        } else {
            format!("{id}.{number}.bak")
        };
        let backup = directory.join(name);
        match persist_atomic_create(temporary, &backup) {
            Ok(_) => return Ok(backup),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                temporary = error.file;
            }
            Err(error) => {
                return Err(format!(
                    "cannot create backup {}: {}",
                    backup.display(),
                    error.error
                ));
            }
        }
    }
    unreachable!()
}

pub(crate) fn unified_diff(old: &str, new: &str, old_label: &str, new_label: &str) -> String {
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(old_label, new_label)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use tempfile::TempDir;

    fn fixture() -> (TempDir, Paths, GlobalConfig) {
        let temp = TempDir::new().unwrap();
        let paths = Paths::for_home(temp.path());
        let root = paths.config.parent().unwrap();
        fs::create_dir_all(root.join("sections")).unwrap();
        fs::write(root.join("sections/common.md"), "### Common\n\nFirst\n").unwrap();
        fs::write(
            &paths.config,
            r#"
[[sections]]
id = "common"
name = "Common"
path = "sections/common.md"

[targets.claude]
path = "~/.claude/CLAUDE.md"
title = "Global Claude"

[profiles.default]
claude = ["common"]
"#,
        )
        .unwrap();
        let global = GlobalConfig::load(&paths).unwrap();
        (temp, paths, global)
    }

    #[test]
    fn distinguishes_stale_and_modified_targets() {
        let (_temp, paths, global) = fixture();
        assert_eq!(
            inspect(&global, "default").unwrap()[0].status,
            GlobalTargetStatus::Missing
        );
        apply(&global, "default", None, false, true).unwrap();
        assert_eq!(
            inspect(&global, "default").unwrap()[0].status,
            GlobalTargetStatus::Current
        );

        let section = paths.config.parent().unwrap().join("sections/common.md");
        fs::write(&section, "### Common\n\nSecond\n").unwrap();
        let changed = GlobalConfig::load(&paths).unwrap();
        assert_eq!(
            inspect(&changed, "default").unwrap()[0].status,
            GlobalTargetStatus::Stale
        );

        fs::write(changed.target_path("claude").unwrap(), "manual\n").unwrap();
        assert_eq!(
            inspect(&changed, "default").unwrap()[0].status,
            GlobalTargetStatus::Modified
        );
    }

    #[test]
    fn modified_target_requires_force_and_is_backed_up() {
        let (_temp, _paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "manual\n").unwrap();
        assert!(
            apply(&global, "default", None, false, true)
                .unwrap_err()
                .contains("--force")
        );
        let report = apply(&global, "default", None, true, true).unwrap();
        let backup = report.targets[0].backup.as_ref().unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), "manual\n");
        assert_eq!(
            fs::read_to_string(target).unwrap(),
            global.render("default", "claude").unwrap()
        );
    }

    #[test]
    fn repeated_forced_applies_keep_every_backup() {
        let (_temp, paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "first manual edit\n").unwrap();
        let first = apply(&global, "default", None, true, true).unwrap();

        fs::write(&target, "second manual edit\n").unwrap();
        let second = apply(&global, "default", None, true, true).unwrap();

        assert_ne!(first.targets[0].backup, second.targets[0].backup);
        assert_eq!(
            fs::read_to_string(first.targets[0].backup.as_ref().unwrap()).unwrap(),
            "first manual edit\n"
        );
        assert_eq!(
            fs::read_to_string(second.targets[0].backup.as_ref().unwrap()).unwrap(),
            "second manual edit\n"
        );
        assert!(paths.data_dir.join("backups/claude.bak").exists());
        assert!(paths.data_dir.join("backups/claude.1.bak").exists());
    }

    #[test]
    fn interleaved_backup_reservations_preserve_both_snapshots() {
        let (_temp, paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "first snapshot").unwrap();
        let first_slot = paths.data_dir.join("backups/claude.bak");
        let second_global = global.clone();
        let second_target = target.clone();
        let slot = first_slot.clone();
        let _hook = crate::config::write_hook::install(&first_slot, 0, move || {
            fs::write(&second_target, "second snapshot")?;
            assert_eq!(
                backup_target(&second_global, "claude", &second_target).unwrap(),
                slot
            );
            Ok(())
        });
        let first = backup_target(&global, "claude", &target).unwrap();
        assert_eq!(first, paths.data_dir.join("backups/claude.1.bak"));
        assert_eq!(fs::read(first_slot).unwrap(), b"second snapshot");
        assert_eq!(fs::read(first).unwrap(), b"first snapshot");
    }

    #[test]
    fn backup_failure_stops_replacement_without_retrying_another_slot() {
        let (_temp, paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "manual sentinel").unwrap();
        let slot = paths.data_dir.join("backups/claude.bak");
        let _hook = crate::config::write_hook::install(&slot, 0, || {
            Err(std::io::Error::other("injected backup failure"))
        });
        assert!(
            apply(&global, "default", None, true, true)
                .unwrap_err()
                .contains("injected")
        );
        assert_eq!(fs::read(&target).unwrap(), b"manual sentinel");
        assert!(!slot.exists());
        assert!(!paths.data_dir.join("backups/claude.1.bak").exists());
        assert!(!state_path(&global.paths).exists());
    }

    #[test]
    fn changing_a_target_path_makes_the_new_file_unmanaged() {
        let (_temp, paths, global) = fixture();
        apply(&global, "default", None, false, true).unwrap();
        let source = fs::read_to_string(&paths.config)
            .unwrap()
            .replace("~/.claude/CLAUDE.md", "~/.config/claude/CLAUDE.md");
        fs::write(&paths.config, source).unwrap();
        let changed = GlobalConfig::load(&paths).unwrap();
        let target = changed.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, changed.render("default", "claude").unwrap()).unwrap();
        assert_eq!(
            inspect(&changed, "default").unwrap()[0].status,
            GlobalTargetStatus::Unmanaged
        );
    }

    #[cfg(unix)]
    #[test]
    fn forced_apply_replaces_a_migration_symlink() {
        use std::os::unix::fs::symlink;

        let (_temp, paths, global) = fixture();
        let wrapper = paths.config.parent().unwrap().join("wrapper.md");
        fs::write(&wrapper, "old wrapper\n").unwrap();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        symlink(&wrapper, &target).unwrap();

        let view = inspect(&global, "default").unwrap().remove(0);
        assert_eq!(view.status, GlobalTargetStatus::Symlink);
        assert!(view.diff.contains(&format!("-> {}", wrapper.display())));
        apply(&global, "default", None, true, true).unwrap();
        assert!(
            !fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(target).unwrap(),
            global.render("default", "claude").unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn forced_apply_replaces_and_records_a_dangling_symlink() {
        use std::os::unix::fs::symlink;

        let (_temp, _paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        symlink("missing-wrapper.md", &target).unwrap();

        let view = inspect(&global, "default").unwrap().remove(0);
        assert_eq!(view.status, GlobalTargetStatus::DanglingSymlink);
        assert!(view.diff.contains("-> missing-wrapper.md (dangling)"));

        let report = apply(&global, "default", None, true, true).unwrap();
        let backup = report.targets[0].backup.as_ref().unwrap();
        assert_eq!(
            fs::read_to_string(backup).unwrap(),
            "dangling symlink -> missing-wrapper.md\n"
        );
        assert!(
            !fs::symlink_metadata(target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn forced_apply_replaces_and_records_a_directory_symlink() {
        use std::os::unix::fs::symlink;

        let (_temp, _paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap().join("old-tree")).unwrap();
        symlink("old-tree", &target).unwrap();

        let report = apply(&global, "default", None, true, true).unwrap();
        let backup = report.targets[0].backup.as_ref().unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), "symlink -> old-tree\n");
        assert!(fs::symlink_metadata(target).unwrap().file_type().is_file());
    }

    #[test]
    fn apply_refuses_source_changes_made_after_review() {
        let (_temp, paths, global) = fixture();
        fs::write(
            paths.config.parent().unwrap().join("sections/common.md"),
            "changed after load\n",
        )
        .unwrap();
        let error = apply(&global, "default", None, false, true).unwrap_err();
        assert!(error.contains("source configuration changed on disk"));
        assert!(!global.target_path("claude").unwrap().exists());
    }

    #[test]
    fn apply_rejects_duplicate_target_selection() {
        let (_temp, _paths, global) = fixture();
        let targets = vec!["claude".to_owned(), "claude".to_owned()];
        assert!(
            apply(&global, "default", Some(&targets), false, false)
                .unwrap_err()
                .contains("more than once")
        );
    }

    #[test]
    fn reviewed_apply_refuses_a_target_changed_after_review() {
        let (_temp, _paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "before review\n").unwrap();
        let reviewed = inspect(&global, "default").unwrap();
        fs::write(&target, "after review\n").unwrap();

        let error = apply_reviewed(&global, "default", &reviewed, true).unwrap_err();
        assert!(error.contains("changed after review"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "after review\n");

        // A plan reviewed before another writer's apply is stale once that apply commits.
        let reviewed = inspect(&global, "default").unwrap();
        apply(&global, "default", None, true, true).unwrap();
        let state = fs::read_to_string(state_path(&global.paths)).unwrap();
        let error = apply_reviewed(&global, "default", &reviewed, true).unwrap_err();
        assert!(error.contains("changed after review"));
        assert_eq!(
            fs::read_to_string(state_path(&global.paths)).unwrap(),
            state
        );
    }

    #[test]
    fn directory_target_has_a_directed_error() {
        let (_temp, _paths, global) = fixture();
        fs::create_dir_all(global.target_path("claude").unwrap()).unwrap();
        assert!(
            inspect(&global, "default")
                .unwrap_err()
                .contains("is a directory")
        );
    }

    #[cfg(unix)]
    #[test]
    fn apply_preserves_existing_target_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let (_temp, _paths, global) = fixture();
        let target = global.target_path("claude").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "manual\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();

        apply(&global, "default", None, true, true).unwrap();
        assert_eq!(
            fs::metadata(target).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn removed_target_stays_as_retired_ownership_until_settled() {
        let (_temp, paths, global) = fixture();
        apply(&global, "default", None, false, true).unwrap();
        let claude = global.target_path("claude").unwrap();
        let written = fs::read(&claude).unwrap();
        // The catalog swaps claude for codex, and the Section changes, so the apply writes.
        let source = global
            .source
            .replace("targets.claude", "targets.codex")
            .replace("~/.claude/CLAUDE.md", "~/.codex/AGENTS.md")
            .replace("Global Claude", "Global Codex")
            .replace("claude =", "codex =");
        fs::write(&paths.config, source).unwrap();
        fs::write(
            paths.data_dir.join("sections/common.md"),
            "### Common\n\nSecond\n",
        )
        .unwrap();
        let changed = GlobalConfig::load(&paths).unwrap();

        let outcome = apply(&changed, "default", None, false, true).unwrap();
        assert!(outcome.cleared.is_empty());
        assert_eq!(fs::read(&claude).unwrap(), written);
        let retired = inspect_retired(&changed, Some("default")).unwrap();
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, "claude");
        assert_eq!(retired[0].path, claude);
        assert_eq!(retired[0].reason, RetiredReason::RemovedFromCatalog);
        assert_eq!(retired[0].status, RetiredTargetStatus::Unchanged);

        fs::write(&claude, "user edit\n").unwrap();
        let edited = inspect_retired(&changed, Some("default")).unwrap();
        assert_eq!(edited[0].status, RetiredTargetStatus::Changed);
        apply(&changed, "default", None, false, true).unwrap();
        assert_eq!(fs::read(&claude).unwrap(), b"user edit\n");

        // Release refuses a record that changed after review, including a second edit of an
        // already changed file, then removes only the record.
        assert!(
            release_retired(&changed, &retired[0])
                .unwrap_err()
                .contains("changed after review")
        );
        fs::write(&claude, "second user edit\n").unwrap();
        assert!(
            release_retired(&changed, &edited[0])
                .unwrap_err()
                .contains("changed after review")
        );
        fs::write(&claude, "user edit\n").unwrap();
        release_retired(&changed, &edited[0]).unwrap();
        assert!(
            inspect_retired(&changed, Some("default"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read(&claude).unwrap(), b"user edit\n");
    }

    #[test]
    fn apply_clears_a_retired_record_only_when_its_file_is_gone() {
        let (_temp, _paths, global) = subset_fixture();
        apply(&global, "default", None, false, true).unwrap();
        let pi = global.target_path("pi").unwrap();
        fs::remove_file(&pi).unwrap();
        let retired = inspect_retired(&global, Some("work")).unwrap();
        assert_eq!(retired[0].status, RetiredTargetStatus::Missing);
        assert_eq!(retired[0].reason, RetiredReason::NotInProfile);

        let outcome = apply(&global, "work", None, false, true).unwrap();
        assert_eq!(outcome.cleared, retired);
        assert!(inspect_retired(&global, Some("work")).unwrap().is_empty());
        assert!(!pi.exists());
    }

    #[test]
    fn a_target_writing_a_retired_path_carries_its_ownership() {
        let (_temp, paths, global) = fixture();
        apply(&global, "default", None, false, true).unwrap();
        let claude = global.target_path("claude").unwrap();
        // Renaming the target keeps its path: the old record still proves ownership.
        fs::write(
            &paths.config,
            global
                .source
                .replace("targets.claude", "targets.main")
                .replace("claude =", "main ="),
        )
        .unwrap();
        let renamed = GlobalConfig::load(&paths).unwrap();
        let path = claude.display().to_string();
        assert!(
            inspect_retired(&renamed, Some("default"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            inspect(&renamed, "default").unwrap()[0].status,
            GlobalTargetStatus::Current
        );

        let outcome = apply(&renamed, "default", None, false, true).unwrap();
        assert_eq!(outcome.targets[0].carried_from.as_deref(), Some("claude"));
        let state = load_state(&renamed).unwrap();
        assert_eq!(
            state.targets.keys().map(String::as_str).collect::<Vec<_>>(),
            ["main"]
        );
        assert_eq!(state.targets["main"].path, path);

        // A retired record whose file the user edited makes the new target `changed on disk`.
        fs::write(
            &paths.config,
            renamed
                .source
                .replace("targets.main", "targets.other")
                .replace("main =", "other ="),
        )
        .unwrap();
        fs::write(&claude, "user edit\n").unwrap();
        let edited = GlobalConfig::load(&paths).unwrap();
        assert_eq!(
            inspect(&edited, "default").unwrap()[0].status,
            GlobalTargetStatus::Modified
        );
    }

    #[test]
    fn a_moved_target_keeps_each_previous_file_retired() {
        let (_temp, paths, global) = fixture();
        apply(&global, "default", None, false, true).unwrap();
        let first = global.target_path("claude").unwrap();
        // Moving twice leaves two retired records for one target ID, each released by path.
        let mut previous = "~/.claude/CLAUDE.md";
        for next in ["~/.config/claude/CLAUDE.md", "~/.local/claude/CLAUDE.md"] {
            let source = fs::read_to_string(&paths.config)
                .unwrap()
                .replace(previous, next);
            fs::write(&paths.config, source).unwrap();
            previous = next;
            let moved = GlobalConfig::load(&paths).unwrap();
            assert_eq!(
                inspect_retired(&moved, Some("default"))
                    .unwrap()
                    .last()
                    .unwrap()
                    .reason,
                RetiredReason::PathChanged(moved.target_path("claude").unwrap())
            );
            apply(&moved, "default", None, false, true).unwrap();
        }
        let moved = GlobalConfig::load(&paths).unwrap();
        let second = paths.home.join(".config/claude/CLAUDE.md");
        let retired = inspect_retired(&moved, Some("default")).unwrap();
        assert_eq!(
            retired
                .iter()
                .map(|retired| (retired.id.as_str(), &retired.path, retired.status))
                .collect::<Vec<_>>(),
            [
                ("claude", &first, RetiredTargetStatus::Unchanged),
                ("claude", &second, RetiredTargetStatus::Unchanged)
            ]
        );
        release_retired(&moved, &retired[0]).unwrap();
        assert_eq!(
            inspect_retired(&moved, Some("default")).unwrap()[0].path,
            second
        );
        assert!(first.exists() && second.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_retired_file_that_cannot_be_inspected_does_not_block_other_files() {
        use std::os::unix::fs::PermissionsExt;

        let (_temp, paths, global) = subset_fixture();
        apply(&global, "default", None, false, true).unwrap();
        let pi = global.target_path("pi").unwrap();
        fs::set_permissions(&pi, fs::Permissions::from_mode(0o000)).unwrap();
        fs::write(
            paths.data_dir.join("sections/common.md"),
            "updated source\n",
        )
        .unwrap();
        let changed = GlobalConfig::load(&paths).unwrap();

        apply(&changed, "work", None, false, true).unwrap();
        let retired = inspect_retired(&changed, Some("work")).unwrap();
        assert_eq!(retired[0].status, RetiredTargetStatus::Unreadable);
        fs::set_permissions(&pi, fs::Permissions::from_mode(0o644)).unwrap();

        // No file can exist below a regular file: the record is missing, not an error.
        let pi_folder = pi.parent().unwrap();
        fs::remove_file(&pi).unwrap();
        fs::remove_dir(pi_folder).unwrap();
        fs::write(pi_folder, "a file where the folder was").unwrap();
        assert_eq!(
            inspect_retired(&changed, Some("work")).unwrap()[0].status,
            RetiredTargetStatus::Missing
        );
    }

    fn subset_fixture() -> (TempDir, Paths, GlobalConfig) {
        let temp = TempDir::new().unwrap();
        let paths = Paths::for_home(temp.path());
        let root = paths.config.parent().unwrap();
        fs::create_dir_all(root.join("sections")).unwrap();
        fs::write(root.join("sections/common.md"), "### Common\n\nFirst\n").unwrap();
        fs::write(
            &paths.config,
            r#"
[[sections]]
id = "common"
name = "Common"
path = "sections/common.md"

[targets.pi]
path = "~/.pi/agent/AGENTS.md"
title = "Global Pi"

[targets.claude]
path = "~/.claude/CLAUDE.md"
title = "Global Claude"

[profiles.default]
pi = ["common"]
claude = ["common"]

[profiles.work]
claude = ["common"]
"#,
        )
        .unwrap();
        let global = GlobalConfig::load(&paths).unwrap();
        (temp, paths, global)
    }

    #[test]
    fn partial_apply_reloads_durable_ownership_and_requires_protected_recovery() {
        for previous_active in [false, true] {
            for failure in ["later output", "first state", "later state", "activation"] {
                let (_temp, paths, initial) = subset_fixture();
                if previous_active {
                    apply(&initial, "work", None, false, true).unwrap();
                }
                let before = load_state(&initial).unwrap();
                let pi = initial.target_path("pi").unwrap();
                let claude = initial.target_path("claude").unwrap();
                let old_claude = fs::read(&claude).ok();
                fs::write(
                    paths.data_dir.join("sections/common.md"),
                    "updated source\n",
                )
                .unwrap();
                let global = GlobalConfig::load(&paths).unwrap();
                let expected_pi = global.render("default", "pi").unwrap().into_bytes();
                let expected_claude = global.render("default", "claude").unwrap().into_bytes();
                let (path, skip) = match failure {
                    "later output" => (claude.clone(), 0),
                    "first state" => (state_path(&global.paths), 0),
                    "later state" => (state_path(&global.paths), 1),
                    "activation" => (state_path(&global.paths), 2),
                    _ => unreachable!(),
                };
                let hook = crate::config::write_hook::install(&path, skip, || {
                    Err(std::io::Error::other("injected deployment failure"))
                });
                assert!(
                    apply(&global, "default", None, false, true)
                        .unwrap_err()
                        .contains("injected")
                );
                drop(hook);
                let fresh = GlobalConfig::load(&paths).unwrap();
                let durable = load_state(&fresh).unwrap();
                assert_eq!(durable.active_profile, before.active_profile);
                assert_eq!(fs::read(&pi).unwrap(), expected_pi);
                let wrote_claude = matches!(failure, "later state" | "activation");
                assert_eq!(
                    fs::read(&claude).ok(),
                    if wrote_claude {
                        Some(expected_claude.clone())
                    } else {
                        old_claude
                    }
                );
                let mut expected_state = before;
                if failure != "first state" {
                    expected_state.targets.insert(
                        "pi".into(),
                        AppliedTarget {
                            path: pi.display().to_string(),
                            hash: sha256_hex(&expected_pi),
                        },
                    );
                }
                if failure == "activation" {
                    expected_state.targets.insert(
                        "claude".into(),
                        AppliedTarget {
                            path: claude.display().to_string(),
                            hash: sha256_hex(&expected_claude),
                        },
                    );
                }
                assert_eq!(
                    toml::to_string(&durable).unwrap(),
                    toml::to_string(&expected_state).unwrap()
                );
                let durable_bytes = fs::read(state_path(&fresh.paths)).ok();
                let target_bytes = [fs::read(&pi).ok(), fs::read(&claude).ok()];
                let retry = apply(&fresh, "default", None, false, true);
                let needs_recovery =
                    failure == "first state" || (failure == "later state" && !previous_active);
                assert_eq!(
                    retry.is_err(),
                    needs_recovery,
                    "{failure}, previous={previous_active}"
                );
                if needs_recovery {
                    assert_eq!(fs::read(state_path(&fresh.paths)).ok(), durable_bytes);
                    assert_eq!([fs::read(&pi).ok(), fs::read(&claude).ok()], target_bytes);
                    // A user edit after failure must also survive an ordinary retry.
                    let unowned = if failure == "first state" {
                        &pi
                    } else {
                        &claude
                    };
                    fs::write(unowned, "user recovery edit").unwrap();
                    let fresh = GlobalConfig::load(&paths).unwrap();
                    assert!(apply(&fresh, "default", None, false, true).is_err());
                    assert_eq!(fs::read(unowned).unwrap(), b"user recovery edit");
                    let reports = apply(&fresh, "default", None, true, true).unwrap();
                    let backup = reports
                        .targets
                        .iter()
                        .find_map(|report| report.backup.as_ref())
                        .unwrap();
                    assert_eq!(fs::read(backup).unwrap(), b"user recovery edit");
                }
                let recovered = GlobalConfig::load(&paths).unwrap();
                let state = load_state(&recovered).unwrap();
                assert_eq!(state.active_profile.as_deref(), Some("default"));
                assert_eq!(state.targets.len(), 2);
                for (id, path, bytes) in [
                    ("pi", &pi, &expected_pi),
                    ("claude", &claude, &expected_claude),
                ] {
                    assert_eq!(fs::read(path).unwrap(), *bytes);
                    assert_eq!(state.targets[id].path, path.display().to_string());
                    assert_eq!(state.targets[id].hash, sha256_hex(bytes));
                }
            }
        }
    }

    #[test]
    fn apply_does_not_create_an_omitted_pi_target() {
        let (_temp, _paths, global) = subset_fixture();
        apply(&global, "work", None, false, true).unwrap();
        assert!(global.target_path("claude").unwrap().exists());
        assert!(!global.target_path("pi").unwrap().exists());
        assert!(apply(&global, "work", Some(&["pi".to_owned()]), false, false).is_err());
        assert!(!global.target_path("pi").unwrap().exists());
        assert_eq!(
            inspect(&global, "work")
                .unwrap()
                .iter()
                .map(|view| view.id.as_str())
                .collect::<Vec<_>>(),
            ["claude"]
        );
    }

    #[test]
    fn activating_a_partial_profile_keeps_omitted_ownership_as_retired() {
        let (_temp, _paths, global) = subset_fixture();
        apply(&global, "default", None, false, true).unwrap();
        let pi = global.target_path("pi").unwrap();
        let leftover = fs::read_to_string(&pi).unwrap();
        assert!(!leftover.is_empty());

        apply(&global, "work", None, false, true).unwrap();

        assert_eq!(fs::read_to_string(&pi).unwrap(), leftover);
        let state = load_state(&global).unwrap();
        assert_eq!(state.active_profile.as_deref(), Some("work"));
        let retired = inspect_retired(&global, Some("work")).unwrap();
        assert_eq!(retired.len(), 1);
        assert_eq!(
            (
                retired[0].id.as_str(),
                &retired[0].reason,
                retired[0].status
            ),
            (
                "pi",
                &RetiredReason::NotInProfile,
                RetiredTargetStatus::Unchanged
            )
        );

        // Switching back finds the kept record, so the file is current, not unmanaged.
        assert!(
            inspect(&global, "default")
                .unwrap()
                .iter()
                .all(|view| view.status == GlobalTargetStatus::Current)
        );
    }

    #[test]
    fn matching_and_repair_use_the_profile_subset() {
        let (_temp, _paths, global) = subset_fixture();
        apply(&global, "default", None, false, true).unwrap();
        fs::write(global.target_path("pi").unwrap(), "manual pi\n").unwrap();

        assert_eq!(
            matching_targets_on_disk(&global, "work").unwrap(),
            ["claude"]
        );
        assert_eq!(matching_profiles_on_disk(&global).unwrap(), ["work"]);

        // Doctor repairs only state that is still invalid once it holds the lock.
        assert!(
            repair_state(&global, "work")
                .unwrap_err()
                .contains("changed during repair")
        );
        fs::write(state_path(&global.paths), "invalid").unwrap();
        repair_state(&global, "work").unwrap();
        let state = load_state(&global).unwrap();
        assert_eq!(
            state.targets.keys().map(String::as_str).collect::<Vec<_>>(),
            ["claude"]
        );
        assert_eq!(
            fs::read_to_string(global.target_path("pi").unwrap()).unwrap(),
            "manual pi\n"
        );
    }
}
