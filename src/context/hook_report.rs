//! The cross-runtime hook report: for a launch directory, whether each hook runs in every runtime
//! whose hooks mdmanager models, grouped by hook rather than by file. One status vocabulary covers
//! every runtime, and each problem names the hook, the runtime, the reason and the fix.
//!
//! Claude (`claude_hooks.rs`), Codex (`codex_hooks.rs`), Grok (`grok_hooks.rs`) and Antigravity
//! (`antigravity_hooks.rs`) resolve their hook sources into `HookCopy` values; `RuntimeHooks`
//! groups one runtime's copies by hook identity, and `HookReport` regroups every runtime's copies
//! (`group_hook_rows`) so a hook has one row across the grid.
//! `mdmanager hooks`, `mdmanager context`, `mdmanager status` and the TUI Hooks and Context pages
//! read it. Read-only: mdmanager never edits, approves, trusts or disables hooks; a fix says what
//! the user or their agent changes.
//!
//! Unsupported: Pi hooks, and per-launch flags such as `--plugin-dir`, `--settings`, Codex's `-p`
//! profiles and `-c` overrides.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{
    ContextRuntime, antigravity, antigravity_hooks, claude_hooks, codex_hooks, grok, grok_hooks,
};
use crate::config::Paths;

/// What a runtime does with one copy of a hook, or with a hook as a whole (a grid cell).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HookStatus {
    /// Runs for the events it is registered on.
    Runs,
    /// The same command runs this many times per event.
    RunsTimes(usize),
    /// The runtime runs a hook written for another runtime, such as Grok running Claude's.
    RunsForeign,
    /// Fires for some events or tools and misses others.
    Partly,
    /// Would run, but a gate such as folder trust stops it here.
    HeldBack,
    /// The runtime requires approval and has none.
    NotApproved,
    /// Approved, but edited since.
    Changed,
    /// Loads but can never trigger.
    NeverFires,
    /// Its file fails to parse, so nothing in it runs.
    Dropped,
    /// Turned off by a setting.
    Off,
    /// Whether it runs depends on something mdmanager cannot check, such as the hash in a Grok
    /// plugin ID.
    Unknown,
}

impl HookStatus {
    /// The status word the grid and the Context page show.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Runs => "runs".into(),
            Self::RunsTimes(times) => format!("runs {times}×"),
            Self::RunsForeign => "runs (foreign)".into(),
            Self::Partly => "partly".into(),
            Self::HeldBack => "held back".into(),
            Self::NotApproved => "not approved".into(),
            Self::Changed => "changed".into(),
            Self::NeverFires => "never fires".into(),
            Self::Dropped => "dropped".into(),
            Self::Off => "off".into(),
            Self::Unknown => "unknown".into(),
        }
    }

    /// The status word for a grid too narrow for `label`, at most seven columns wide: `held`,
    /// `unapprv`, `never`, `foreign`; the rest keep their word.
    pub(crate) fn short_label(self) -> String {
        match self {
            Self::RunsForeign => "foreign".into(),
            Self::HeldBack => "held".into(),
            Self::NotApproved => "unapprv".into(),
            Self::NeverFires => "never".into(),
            status => status.label(),
        }
    }

    /// The status's machine-readable ID in JSON output.
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Runs => "runs",
            Self::RunsTimes(_) => "runs_times",
            Self::RunsForeign => "runs_foreign",
            Self::Partly => "partly",
            Self::HeldBack => "held_back",
            Self::NotApproved => "not_approved",
            Self::Changed => "changed",
            Self::NeverFires => "never_fires",
            Self::Dropped => "dropped",
            Self::Off => "off",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the hook runs for at least some calls.
    pub(crate) const fn runs(self) -> bool {
        matches!(
            self,
            Self::Runs | Self::RunsTimes(_) | Self::RunsForeign | Self::Partly
        )
    }

    /// Whether a cell with this status is a hook problem: the hook does not run, runs more than
    /// once per event, or misses calls. `off` is a setting the user chose, and a foreign hook
    /// runs.
    pub(crate) const fn is_problem(self) -> bool {
        !matches!(self, Self::Runs | Self::RunsForeign | Self::Off)
    }

    /// How bad a status is among copies that do not run, for the cell's worst status.
    const fn severity(self) -> u8 {
        match self {
            Self::Dropped => 7,
            Self::NeverFires => 6,
            Self::NotApproved => 5,
            Self::Changed => 4,
            Self::HeldBack => 3,
            Self::Unknown => 2,
            Self::Off => 1,
            Self::Runs | Self::RunsTimes(_) | Self::RunsForeign | Self::Partly => 0,
        }
    }
}

/// Why a copy of a hook does not plainly run: its status, the reason, and the change that would
/// make it run as intended. Reasons and fixes carry no closing period; problem sentences add it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HookGate {
    pub(crate) status: HookStatus,
    pub(crate) reason: String,
    pub(crate) fix: String,
    /// For `partly`: what the copy misses, such as `read_file, write_file and edit_file calls`.
    pub(crate) misses: Option<String>,
    /// The gate stops only an interactive session; a headless run (`grok -p`, `agy -p`) runs it.
    pub(crate) interactive_only: bool,
}

impl HookGate {
    pub(crate) fn new(
        status: HookStatus,
        reason: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            status,
            reason: reason.into(),
            fix: fix.into(),
            misses: None,
            interactive_only: false,
        }
    }

    /// The same gate, stopping only an interactive session.
    pub(crate) fn interactive(mut self) -> Self {
        self.interactive_only = true;
        self
    }
}

/// A dead matcher name: a name in a matcher that no tool call or event source answers to, such
/// as the legacy `view_file` in an Antigravity matcher, `bash` in Claude's, or Claude's `startup`
/// in a Grok `SessionStart` matcher. `meant` is the call the name was written to catch, in the
/// runtime's own name (`read_file`, `Bash`), or `None` when the runtime has nothing it could
/// catch, such as Codex for Claude's `Grep` or any `SessionStart` source name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeadMatcherName {
    pub(crate) name: String,
    pub(crate) meant: Option<String>,
}

/// What a matcher's dead names do to its copy (`judge_dead_matcher_names`): a gate when
/// they cost calls, and a quiet note for those that cost nothing.
#[derive(Debug, Default)]
pub(crate) struct DeadMatcherVerdict {
    pub(crate) gate: Option<HookGate>,
    pub(crate) note: Option<String>,
}

/// The one rule for dead matcher names in every runtime. The copy `never fires` when nothing
/// the matcher names is `reachable`; it runs `partly` when a dead name's meant call is not
/// selected by the matcher (`selects`), missing those calls; any other dead name costs nothing
/// and becomes a note on the copy, not a problem. `answerer` names what the matcher is compared
/// against, for the note: `Codex tool`, `Grok SessionStart source`. `explain` gives the
/// runtime's reason and fix for the dead names behind a gate, with the gate's status
/// (`NeverFires` or `Partly`).
pub(crate) fn judge_dead_matcher_names(
    answerer: &str,
    dead: &[DeadMatcherName],
    reachable: bool,
    selects: impl Fn(&str) -> bool,
    explain: impl Fn(&[&DeadMatcherName], HookStatus) -> (String, String),
) -> DeadMatcherVerdict {
    if dead.is_empty() {
        return DeadMatcherVerdict::default();
    }
    if !reachable {
        let (reason, fix) = explain(&dead.iter().collect::<Vec<_>>(), HookStatus::NeverFires);
        return DeadMatcherVerdict {
            gate: Some(HookGate::new(HookStatus::NeverFires, reason, fix)),
            note: None,
        };
    }
    let (costly, free): (Vec<&DeadMatcherName>, Vec<&DeadMatcherName>) = dead
        .iter()
        .partition(|name| name.meant.as_deref().is_some_and(|meant| !selects(meant)));
    let gate = (!costly.is_empty()).then(|| {
        let mut missed: Vec<&str> = Vec::new();
        for meant in costly.iter().filter_map(|name| name.meant.as_deref()) {
            if !missed.contains(&meant) {
                missed.push(meant);
            }
        }
        let (reason, fix) = explain(&costly, HookStatus::Partly);
        HookGate {
            misses: Some(format!("{} calls", join_names(&missed))),
            ..HookGate::new(HookStatus::Partly, reason, fix)
        }
    });
    let note = (!free.is_empty()).then(|| {
        let names = free
            .iter()
            .map(|name| name.name.as_str())
            .collect::<Vec<_>>();
        let mut selected: Vec<&str> = Vec::new();
        for meant in free.iter().filter_map(|name| name.meant.as_deref()) {
            if !selected.contains(&meant) {
                selected.push(meant);
            }
        }
        let mut note = format!(
            "its matcher also names {}, which no {answerer} answers to",
            join_names(&names),
        );
        if !selected.is_empty() {
            note.push_str(&format!("; it already selects {}", join_names(&selected)));
        }
        note
    });
    DeadMatcherVerdict { gate, note }
}

/// One copy of a hook in one runtime: one command a hook file registers for one event.
#[derive(Clone, Debug)]
pub(crate) struct HookCopy {
    /// The runtime's own name for the hook, such as an Antigravity hook's key, which wins over
    /// the name derived from the command.
    pub(crate) name: Option<String>,
    /// The hook file that registers it.
    pub(crate) path: PathBuf,
    pub(crate) display: String,
    /// Where the file comes from in the runtime's terms, such as `Claude`, `plugin demo` or
    /// `workspace`.
    pub(crate) origin: String,
    pub(crate) event: String,
    pub(crate) matcher: Option<String>,
    /// The command with its arguments, an HTTP handler's URL, or `prompt: …`.
    pub(crate) command: String,
    /// `None` when the copy plainly runs.
    pub(crate) gate: Option<HookGate>,
    /// Every other gate on the copy, which adds a problem but never changes its status
    /// (`add_hook_gate`): a repeat on a copy whose matcher already misses tools, or the matcher
    /// problem or repeat of a copy that folder trust or a policy holds back, so lifting one gate
    /// does not reveal another.
    pub(crate) also: Vec<HookGate>,
    /// Detail that changes no status, such as the copy that takes a duplicate's calls or the
    /// position in the runtime's run order.
    pub(crate) note: Option<String>,
    /// A copy in a file the runtime lists but never reads. It counts toward its hook's status
    /// only when the hook has no other copy.
    pub(crate) inert: bool,
}

impl HookCopy {
    pub(crate) fn status(&self) -> HookStatus {
        self.gate
            .as_ref()
            .map_or(HookStatus::Runs, |gate| gate.status)
    }

    /// The gates that shape how a running copy runs: its own, then `also`.
    fn running_gates(&self) -> impl Iterator<Item = &HookGate> {
        self.gate
            .iter()
            .chain(&self.also)
            .filter(|_| self.status().runs())
    }

    /// Whether `self`, which runs, takes every call `other` would: the same event, the same
    /// command text (spacing can be meaningful inside shell quotes), and a matcher that selects at least what `other`'s does.
    fn covers(&self, other: &HookCopy) -> bool {
        let selects_all = |matcher: &Option<String>| {
            matcher
                .as_deref()
                .is_none_or(|matcher| matches!(matcher, "" | "*"))
        };
        self.event == other.event
            && self.command == other.command
            && (selects_all(&self.matcher) || self.matcher == other.matcher)
    }
}

/// Adds `added` to a copy's gates, the one rule every runtime's resolver follows: `gate` decides
/// the copy's status and `also` holds every other gate. `added` decides when the copy has no gate
/// yet, when it stops a copy the deciding gate lets run, such as folder trust over a matcher
/// that misses tools, or when it is a known stop and the deciding gate is only `unknown`; the
/// gate it displaces moves to the front of `also`. Otherwise the deciding gate stays, as the
/// runtime checks it first, and `added` joins `also`, unless a gate on the copy already has its
/// status and fix, such as a second trust gate for the same folder. So a copy that runs has only
/// running gates in `also`.
pub(crate) fn add_hook_gate(
    gate: &mut Option<HookGate>,
    also: &mut Vec<HookGate>,
    added: HookGate,
) {
    let repeats = gate
        .iter()
        .chain(also.iter())
        .any(|known| known.status == added.status && known.fix == added.fix);
    if repeats {
        return;
    }
    let displaces = gate.as_ref().is_none_or(|current| {
        !added.status.runs()
            && (current.status.runs()
                || current.status == HookStatus::Unknown && added.status != HookStatus::Unknown)
    });
    if displaces {
        if let Some(displaced) = gate.replace(added) {
            also.insert(0, displaced);
        }
    } else {
        also.push(added);
    }
}

/// One hook file a copy comes from, with its text for previews.
#[derive(Clone, Debug)]
pub(crate) struct HookFile {
    pub(crate) path: PathBuf,
    pub(crate) display: String,
    pub(crate) content: Arc<str>,
}

/// One hook in one runtime: every copy of it, in the runtime's file order.
#[derive(Clone, Debug)]
pub(crate) struct RuntimeHook {
    pub(crate) runtime: ContextRuntime,
    pub(crate) name: String,
    /// The program that tells this hook from another of the same name in the same runtime,
    /// when copies name different programs; under the home folder it is spelled `~/…`.
    pub(crate) program: Option<String>,
    pub(crate) copies: Vec<HookCopy>,
}

/// What a hook problem says happens: the verb of its sentence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HookOutcome {
    DoesNotRun,
    /// Whether it runs is `unknown`.
    MayNotRun,
    RunsTimes(usize),
    /// Misses the named events or tools.
    Misses(String),
    /// May miss the named copies, whose status is `unknown`.
    MayMiss(String),
}

/// One hook problem: the hooks it affects in one runtime, why, and what to change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HookProblem {
    /// Hook labels, in grid order.
    pub(crate) hooks: Vec<String>,
    pub(crate) runtime: ContextRuntime,
    pub(crate) outcome: HookOutcome,
    pub(crate) interactive_only: bool,
    pub(crate) reason: String,
    pub(crate) fix: String,
}

impl HookProblem {
    /// The problem sentence: `<hooks> <doesn't run | runs N times | misses …> in <runtime>
    /// here: <reason>. <fix>.`
    pub(crate) fn sentence(&self) -> String {
        let plural = self.hooks.len() > 1;
        let verb = match (&self.outcome, plural) {
            (HookOutcome::DoesNotRun, false) => "doesn't run".to_owned(),
            (HookOutcome::DoesNotRun, true) => "don't run".to_owned(),
            (HookOutcome::MayNotRun, _) => "may not run".to_owned(),
            (HookOutcome::RunsTimes(times), false) => format!("runs {times} times per event"),
            (HookOutcome::RunsTimes(times), true) => format!("run {times} times per event"),
            (HookOutcome::Misses(what), false) => format!("misses {what}"),
            (HookOutcome::Misses(what), true) => format!("miss {what}"),
            (HookOutcome::MayMiss(what), _) => format!("may miss {what}"),
        };
        format!(
            "{} {verb} in {}{} here: {}. {}.",
            join_names(&self.hooks),
            if self.interactive_only {
                "interactive "
            } else {
                ""
            },
            self.runtime.label(),
            self.reason,
            self.fix
        )
    }
}

impl RuntimeHook {
    /// The row label: the hook's name, with its program when another hook shares the name.
    pub(crate) fn label(&self) -> String {
        match &self.program {
            Some(program) => format!("{} ({program})", self.name),
            None => self.name.clone(),
        }
    }

    /// The row label followed by the runtime's own names for this hook where they differ from
    /// its name, such as `herdr-agent-state (Antigravity: herdr)`: a runtime's Context list
    /// shows it, so a hook found by its key in the runtime's hook file is found there too.
    pub(crate) fn label_with_runtime_names(&self) -> String {
        let mut names: Vec<&str> = Vec::new();
        for name in self.copies.iter().filter_map(|copy| copy.name.as_deref()) {
            if name != self.name && !names.contains(&name) {
                names.push(name);
            }
        }
        self.label_naming(&names)
    }

    /// The row label followed by `name`, the runtime's own name for one of this hook's copies,
    /// when it differs from the hook's name: how a reference to that copy by its declared name,
    /// such as an Antigravity plugin's hook list, names the hook.
    pub(crate) fn label_with_runtime_name(&self, name: &str) -> String {
        if name == self.name {
            return self.label();
        }
        self.label_naming(&[name])
    }

    fn label_naming(&self, names: &[&str]) -> String {
        if names.is_empty() {
            return self.label();
        }
        format!(
            "{} ({}: {})",
            self.label(),
            self.runtime.label(),
            names.join(", ")
        )
    }

    /// The copies that decide the status: every copy the runtime reads, or the inert ones when
    /// the hook has no other.
    fn counted(&self) -> Vec<&HookCopy> {
        let live = self.copies.iter().any(|copy| !copy.inert);
        self.copies
            .iter()
            .filter(|copy| !live || !copy.inert)
            .collect()
    }

    /// Copies that do not run and are not turned off, while no running copy takes their calls
    /// (`HookCopy::covers`): what the hook misses although it runs. A copy whose status is
    /// `unknown` is never covered: if it runs, it may run besides the running copy, such as a
    /// Grok plugin's copy, which runs again beside every other.
    fn missed(&self) -> Vec<&HookCopy> {
        let counted = self.counted();
        let running = counted
            .iter()
            .filter(|copy| copy.status().runs())
            .collect::<Vec<_>>();
        if running.is_empty() {
            return Vec::new();
        }
        counted
            .iter()
            .filter(|copy| {
                !copy.status().runs()
                    && copy.status() != HookStatus::Off
                    && (copy.status() == HookStatus::Unknown
                        || !running.iter().any(|runner| runner.covers(copy)))
            })
            .copied()
            .collect()
    }

    /// What a missed copy's problem says the hook misses: its event (and matcher), or, when
    /// another copy runs on that event, the copy itself.
    fn missed_label(&self, copy: &HookCopy) -> String {
        let matcher = copy
            .matcher
            .as_ref()
            .map_or_else(String::new, |matcher| format!(" [{matcher}]"));
        let event_runs = self
            .counted()
            .iter()
            .any(|other| other.status().runs() && other.event == copy.event);
        if event_runs {
            format!("the {}{matcher} copy in {}", copy.event, copy.display)
        } else {
            format!("{}{matcher}", copy.event)
        }
    }

    /// The cell's status: with no running copy, the worst status among its copies. Otherwise
    /// `dropped` when a copy no running copy covers is dropped, `partly` when a copy misses tools
    /// or the hook misses another copy's calls, `unknown` when the only copies it may miss are
    /// `unknown`, then `runs N×`, then `runs (foreign)`, else `runs`.
    pub(crate) fn status(&self) -> HookStatus {
        let counted = self.counted();
        let running = counted
            .iter()
            .filter(|copy| copy.status().runs())
            .collect::<Vec<_>>();
        if running.is_empty() {
            return counted
                .iter()
                .map(|copy| copy.status())
                .max_by_key(|status| status.severity())
                .unwrap_or(HookStatus::Off);
        }
        let missed = self.missed();
        if missed
            .iter()
            .any(|copy| copy.status() == HookStatus::Dropped)
        {
            return HookStatus::Dropped;
        }
        let unknown = |copy: &&HookCopy| copy.status() == HookStatus::Unknown;
        if !missed.iter().all(unknown)
            || running
                .iter()
                .any(|copy| copy.status() == HookStatus::Partly)
        {
            return HookStatus::Partly;
        }
        if !missed.is_empty() {
            return HookStatus::Unknown;
        }
        if let Some(times) = running
            .iter()
            .flat_map(|copy| copy.running_gates())
            .filter_map(|gate| match gate.status {
                HookStatus::RunsTimes(times) => Some(times),
                _ => None,
            })
            .max()
        {
            return HookStatus::RunsTimes(times);
        }
        if running
            .iter()
            .any(|copy| copy.status() == HookStatus::RunsForeign)
        {
            return HookStatus::RunsForeign;
        }
        HookStatus::Runs
    }

    /// This hook's problems, one per distinct reason, before grouping across hooks.
    pub(crate) fn problems(&self) -> Vec<HookProblem> {
        let status = self.status();
        if !status.is_problem() {
            return Vec::new();
        }
        let problem = |outcome: HookOutcome, gate: &HookGate| HookProblem {
            hooks: vec![self.label()],
            runtime: self.runtime,
            outcome,
            interactive_only: gate.interactive_only,
            reason: gate.reason.clone(),
            fix: gate.fix.clone(),
        };
        let mut problems: Vec<HookProblem> = Vec::new();
        let mut push = |candidate: HookProblem| {
            if !problems.contains(&candidate) {
                problems.push(candidate);
            }
        };
        // What a gate that keeps a copy from running says: it doesn't run, or may not.
        let stopped_outcome = |gate: &HookGate| match gate.status {
            HookStatus::Unknown => HookOutcome::MayNotRun,
            _ => HookOutcome::DoesNotRun,
        };
        // The problem a gate makes on a copy that runs, or would once its hold is lifted: the
        // calls its matcher misses, or its repeats.
        let running_problem = |copy: &HookCopy, gate: &HookGate| match gate.status {
            HookStatus::Partly => Some(problem(
                HookOutcome::Misses(
                    gate.misses
                        .clone()
                        .unwrap_or_else(|| format!("some {} calls", copy.event)),
                ),
                gate,
            )),
            HookStatus::RunsTimes(times) => Some(problem(HookOutcome::RunsTimes(times), gate)),
            _ => None,
        };
        // The problem each of a copy's other gates (`also`) adds: what it would cost once the
        // deciding gate is lifted. A gate that stops the copy too says it doesn't run; one that
        // lets it run plainly, or is turned off, is no problem. `stopped` is what a stopping
        // gate's sentence says: the hook doesn't run, or misses this copy.
        let also_problems = |copy: &HookCopy, stopped: HookOutcome| {
            copy.also
                .iter()
                .filter_map(|gate| match gate.status {
                    HookStatus::Runs | HookStatus::RunsForeign | HookStatus::Off => None,
                    status if status.runs() => running_problem(copy, gate),
                    HookStatus::Unknown => Some(problem(HookOutcome::MayNotRun, gate)),
                    _ => Some(problem(stopped.clone(), gate)),
                })
                .collect::<Vec<_>>()
        };
        let counted = self.counted();
        if !status.runs() && self.missed().is_empty() {
            // Every reason a copy gives, the cell's own status first: fixing one may leave
            // another in the way. Each copy's other gates (`also`) come last.
            let mut copies = counted
                .iter()
                .filter(|copy| copy.status() != HookStatus::Off)
                .collect::<Vec<_>>();
            copies.sort_by_key(|copy| copy.status() != status);
            for gate in copies.iter().filter_map(|copy| copy.gate.as_ref()) {
                push(problem(stopped_outcome(gate), gate));
            }
            for copy in copies {
                for kept in also_problems(copy, HookOutcome::DoesNotRun) {
                    push(kept);
                }
            }
            return problems;
        }
        for copy in &counted {
            for gate in copy.running_gates() {
                if let Some(found) = running_problem(copy, gate) {
                    push(found);
                }
            }
        }
        // Missed copies that share a reason make one problem naming each.
        let mut missed: Vec<(&HookGate, Vec<String>)> = Vec::new();
        for copy in self.missed() {
            let Some(gate) = &copy.gate else {
                continue;
            };
            let label = self.missed_label(copy);
            match missed.iter_mut().find(|(known, _)| {
                known.reason == gate.reason
                    && known.fix == gate.fix
                    && known.interactive_only == gate.interactive_only
            }) {
                Some((_, labels)) => labels.push(label),
                None => missed.push((gate, vec![label])),
            }
        }
        for (gate, labels) in missed {
            let what = join_names(&labels);
            let outcome = match gate.status {
                HookStatus::Unknown => HookOutcome::MayMiss(what),
                _ => HookOutcome::Misses(what),
            };
            push(problem(outcome, gate));
        }
        for copy in self.missed() {
            let label = self.missed_label(copy);
            for kept in also_problems(copy, HookOutcome::Misses(label)) {
                push(kept);
            }
        }
        problems
    }
}

/// One runtime's hooks for a launch directory.
#[derive(Clone, Debug)]
pub(crate) struct RuntimeHooks {
    pub(crate) runtime: ContextRuntime,
    /// Hooks sorted by label.
    pub(crate) hooks: Vec<RuntimeHook>,
    /// Every copy in the runtime's own order, before grouping: the hook report regroups the
    /// runtimes from these, so a split name's pathless copy joins the same program it does here.
    pub(crate) copies: Vec<HookCopy>,
    /// Each hook file a copy comes from, in the runtime's order.
    pub(crate) files: Vec<HookFile>,
}

impl RuntimeHooks {
    /// Groups one runtime's `copies` into hooks by the rules of `group_hook_rows`, seeing only
    /// this runtime: a resolver's own result, which the hook report regroups across runtimes
    /// (`group_report_rows`) before any view shows it.
    pub(crate) fn new(
        runtime: ContextRuntime,
        copies: Vec<HookCopy>,
        files: Vec<HookFile>,
        paths: &Paths,
    ) -> Self {
        let hooks = group_hook_rows(vec![(runtime, copies.clone())], paths)
            .pop()
            .unwrap_or_default();
        Self {
            runtime,
            hooks,
            copies,
            files,
        }
    }

    /// The hook with `label`, if this runtime has it.
    pub(crate) fn hook(&self, label: &str) -> Option<&RuntimeHook> {
        self.hooks.iter().find(|hook| hook.label() == label)
    }

    /// The hook holding the copy that `path` declares under the runtime's own name `name`, such
    /// as an Antigravity `hooks.json` key, if this runtime reads it.
    pub(crate) fn declared_hook(&self, path: &Path, name: &str) -> Option<&RuntimeHook> {
        self.hooks.iter().find(|hook| {
            hook.copies
                .iter()
                .any(|copy| copy.path == path && copy.name.as_deref() == Some(name))
        })
    }

    pub(crate) fn file(&self, path: &Path) -> Option<&HookFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// This runtime's problems; hooks that share a problem share one sentence.
    pub(crate) fn problems(&self) -> Vec<HookProblem> {
        group_problems(self.hooks.iter().flat_map(RuntimeHook::problems))
    }
}

/// Merges problems that differ only in their hooks, keeping first-seen order.
fn group_problems(problems: impl Iterator<Item = HookProblem>) -> Vec<HookProblem> {
    let mut grouped: Vec<HookProblem> = Vec::new();
    for problem in problems {
        let same = grouped.iter_mut().find(|known| {
            known.runtime == problem.runtime
                && known.outcome == problem.outcome
                && known.interactive_only == problem.interactive_only
                && known.reason == problem.reason
                && known.fix == problem.fix
        });
        match same {
            Some(known) => {
                for hook in problem.hooks {
                    if !known.hooks.contains(&hook) {
                        known.hooks.push(hook);
                    }
                }
            }
            None => grouped.push(problem),
        }
    }
    grouped
}

/// The runtime a hook script is installed for, by the runtime folder it is in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HookInstall {
    Claude,
    Codex,
    Grok,
    Antigravity,
    Cursor,
}

/// Folder names that hold a runtime's own files, at home or in a project. Homes moved by
/// `GROK_HOME` or `CODEX_HOME` are matched by path first (`hook_install_homes`).
const HOOK_INSTALL_FOLDERS: [(&str, HookInstall); 6] = [
    (".claude", HookInstall::Claude),
    (".codex", HookInstall::Codex),
    (".grok", HookInstall::Grok),
    (".gemini", HookInstall::Antigravity),
    (".agents", HookInstall::Antigravity),
    (".cursor", HookInstall::Cursor),
];

/// Each runtime's home folder as the runtime resolves it, environment overrides included.
fn hook_install_homes(paths: &Paths) -> Vec<(PathBuf, HookInstall)> {
    vec![
        (grok::grok_home(paths), HookInstall::Grok),
        (super::codex_home(paths), HookInstall::Codex),
        (
            antigravity::antigravity_home(paths),
            HookInstall::Antigravity,
        ),
        (paths.home.join(".claude"), HookInstall::Claude),
    ]
}

/// The program a copy's command names by path, as row grouping compares it.
#[derive(Clone, Debug)]
struct HookProgram {
    /// The path, spelled `~/…` under the home folder: the row label's `(program)`.
    display: String,
    /// The runtime whose folder holds the program, if any.
    install: Option<HookInstall>,
}

impl HookProgram {
    fn new(path: &str, homes: &[(PathBuf, HookInstall)], paths: &Paths) -> Self {
        let path = Path::new(path);
        let install = homes
            .iter()
            .find(|(home, _)| path.starts_with(home))
            .map(|(_, install)| *install)
            .or_else(|| {
                // The nearest runtime folder above the program.
                path.parent()?.ancestors().find_map(|folder| {
                    let name = folder.file_name()?;
                    HOOK_INSTALL_FOLDERS
                        .iter()
                        .find(|(known, _)| name == *known)
                        .map(|(_, install)| *install)
                })
            });
        Self {
            display: path.strip_prefix(&paths.home).map_or_else(
                |_| path.display().to_string(),
                |relative| format!("~/{}", relative.display()),
            ),
            install,
        }
    }

    /// The same path, or copies of one script installed for two different runtimes, such as
    /// `~/.claude/hooks/x.sh` and `~/.grok/hooks/x.sh`. Two paths in one runtime's folders are
    /// different programs.
    fn same_program(&self, other: &Self) -> bool {
        self.display == other.display
            || matches!((self.install, other.install), (Some(one), Some(two)) if one != two)
    }
}

/// What a row stands for: a program, named by `hook_identity`, or a runtime's own name for a hook
/// whose program has no row. The two stay apart even when their names match.
#[derive(Clone, Debug, Eq, PartialEq)]
enum HookRowIdentity {
    Program(String),
    RuntimeName(String),
}

/// A copy waiting for its row: its runtime column, the program it runs and that program's name.
struct RowCopy {
    column: usize,
    program: Option<HookProgram>,
    program_name: String,
    copy: HookCopy,
}

/// Groups copies into hooks, one row per hook across every runtime given, in column order, from
/// each runtime's copies in its own order; each runtime's hooks come back sorted by label.
///
/// A copy's row is the program `hook_identity` derives from its command. A runtime's own name
/// for the hook (an Antigravity key) joins that program's row when another copy's command (or a
/// runtime name equal to it) gives the program a row; otherwise the name is its own row, labeled
/// `name (program)` when a program row has the same name. A program row splits into rows by
/// program, labeled `name (path)`, only when one runtime has two different programs of that name,
/// whatever their status: copies of one script installed for different runtimes
/// (`HookProgram::same_program`) stay one row and one cell. Once a name splits, every copy goes to
/// its program's row; one that names no path joins its runtime's first program.
fn group_hook_rows(
    runtimes: Vec<(ContextRuntime, Vec<HookCopy>)>,
    paths: &Paths,
) -> Vec<Vec<RuntimeHook>> {
    let homes = hook_install_homes(paths);
    let columns = runtimes
        .iter()
        .map(|(runtime, _)| *runtime)
        .collect::<Vec<_>>();
    let copies = runtimes
        .into_iter()
        .enumerate()
        .flat_map(|(column, (_, copies))| copies.into_iter().map(move |copy| (column, copy)))
        .map(|(column, copy)| (column, hook_identity(&copy.command), copy))
        .collect::<Vec<_>>();
    // The programs commands give rows: a copy the runtime does not name, or names after its
    // program.
    let program_rows = copies
        .iter()
        .filter(|(_, identity, copy)| copy.name.as_ref().is_none_or(|name| *name == identity.name))
        .map(|(_, identity, _)| identity.name.clone())
        .collect::<Vec<_>>();
    let mut groups: Vec<(HookRowIdentity, Vec<RowCopy>)> = Vec::new();
    for (column, identity, copy) in copies {
        let row = match &copy.name {
            Some(name)
                if copy.command.trim().is_empty() || !program_rows.contains(&identity.name) =>
            {
                HookRowIdentity::RuntimeName(name.clone())
            }
            _ => HookRowIdentity::Program(identity.name.clone()),
        };
        let row_copy = RowCopy {
            column,
            program: identity
                .program
                .map(|program| HookProgram::new(&program, &homes, paths)),
            program_name: identity.name,
            copy,
        };
        match groups.iter_mut().find(|(known, _)| *known == row) {
            Some((_, group)) => group.push(row_copy),
            None => groups.push((row, vec![row_copy])),
        }
    }
    let mut hooks: Vec<Vec<RuntimeHook>> = columns.iter().map(|_| Vec::new()).collect();
    let mut push = |column: usize, name: &str, program: Option<String>, copies: Vec<HookCopy>| {
        hooks[column].push(RuntimeHook {
            runtime: columns[column],
            name: name.to_owned(),
            program,
            copies,
        });
    };
    for (row, group) in &groups {
        let name = match row {
            HookRowIdentity::Program(name) | HookRowIdentity::RuntimeName(name) => name,
        };
        if let HookRowIdentity::RuntimeName(_) = row {
            // A runtime name beside a program row of the same name says which program it runs.
            let program = groups
                .iter()
                .any(|(other, _)| *other == HookRowIdentity::Program(name.clone()))
                .then(|| {
                    group[0].program.as_ref().map_or_else(
                        || group[0].program_name.clone(),
                        |program| program.display.clone(),
                    )
                });
            for (column, copies) in column_copies(group, columns.len()) {
                push(column, name, program.clone(), copies);
            }
            continue;
        }
        let rows = program_rows_of(group);
        if rows.len() < 2 {
            for (column, copies) in column_copies(group, columns.len()) {
                push(column, name, None, copies);
            }
            continue;
        }
        let row_of = |program: &HookProgram| {
            rows.iter().position(|members| {
                members
                    .iter()
                    .any(|member| member.display == program.display)
            })
        };
        // A copy naming no path joins its runtime's first program.
        let column_rows = (0..columns.len())
            .map(|column| {
                group
                    .iter()
                    .filter(|row_copy| row_copy.column == column)
                    .find_map(|row_copy| row_copy.program.as_ref())
                    .and_then(row_of)
            })
            .collect::<Vec<_>>();
        let mut cells: Vec<(usize, usize, Vec<HookCopy>)> = Vec::new();
        for row_copy in group {
            let row = row_copy
                .program
                .as_ref()
                .and_then(row_of)
                .or(column_rows[row_copy.column])
                .unwrap_or(0);
            match cells
                .iter_mut()
                .find(|(column, known, _)| *column == row_copy.column && *known == row)
            {
                Some((_, _, copies)) => copies.push(row_copy.copy.clone()),
                None => cells.push((row_copy.column, row, vec![row_copy.copy.clone()])),
            }
        }
        for (column, row, copies) in cells {
            push(column, name, Some(rows[row][0].display.clone()), copies);
        }
    }
    for column in &mut hooks {
        column.sort_by_key(RuntimeHook::label);
    }
    hooks
}

/// A group's copies by runtime column, each column's in its order.
fn column_copies(group: &[RowCopy], columns: usize) -> Vec<(usize, Vec<HookCopy>)> {
    (0..columns)
        .map(|column| {
            (
                column,
                group
                    .iter()
                    .filter(|row_copy| row_copy.column == column)
                    .map(|row_copy| row_copy.copy.clone())
                    .collect::<Vec<_>>(),
            )
        })
        .filter(|(_, copies)| !copies.is_empty())
        .collect()
}

/// The rows a program name's copies need: one, unless some runtime has two different programs
/// of the name. Then each row holds programs that are all one program pairwise, in first-seen
/// order; the first names the row.
fn program_rows_of(group: &[RowCopy]) -> Vec<Vec<&HookProgram>> {
    let splits = group.iter().any(|one| {
        group.iter().any(|two| {
            one.column == two.column
                && matches!((&one.program, &two.program),
                    (Some(a), Some(b)) if !a.same_program(b))
        })
    });
    let mut rows: Vec<Vec<&HookProgram>> = Vec::new();
    if !splits {
        return rows;
    }
    for program in group
        .iter()
        .filter_map(|row_copy| row_copy.program.as_ref())
    {
        if rows
            .iter()
            .flatten()
            .any(|known| known.display == program.display)
        {
            continue;
        }
        match rows
            .iter_mut()
            .find(|members| members.iter().all(|member| member.same_program(program)))
        {
            Some(members) => members.push(program),
            None => rows.push(vec![program]),
        }
    }
    rows
}

/// Regroups the runtimes' hooks so each hook has one row across all of them (`group_hook_rows`),
/// from each runtime's copies in its resolver's order: a runtime resolves its hooks seeing only
/// itself.
fn group_report_rows(runtimes: &mut [RuntimeHooks], paths: &Paths) {
    let copies = runtimes
        .iter()
        .map(|runtime| (runtime.runtime, runtime.copies.clone()))
        .collect();
    for (runtime, hooks) in runtimes.iter_mut().zip(group_hook_rows(copies, paths)) {
        runtime.hooks = hooks;
    }
}

/// The runtimes whose hooks the hook report models, in grid column order. Pi has no hooks.
pub(crate) const HOOK_RUNTIMES: [ContextRuntime; 4] = [
    ContextRuntime::Claude,
    ContextRuntime::Codex,
    ContextRuntime::Grok,
    ContextRuntime::Antigravity,
];

/// The hook grid for one launch directory: one column per runtime in `HOOK_RUNTIMES`.
#[derive(Clone, Debug)]
pub(crate) struct HookReport {
    pub(crate) directory: PathBuf,
    pub(crate) runtimes: Vec<RuntimeHooks>,
    /// Every file the resolution read or looked for, present or not, such as hook files,
    /// plugin manifests and trust settings: the TUI watches them.
    pub(crate) watched_files: Vec<PathBuf>,
    /// Folders whose existence, not content, can change the report, such as the install folders
    /// of Claude's plugin records: the TUI watches whether each exists.
    pub(crate) watched_folders: Vec<PathBuf>,
}

/// One grid row: a hook label and its hook in each runtime column, if the runtime has it.
pub(crate) struct HookRow<'a> {
    pub(crate) label: String,
    pub(crate) cells: Vec<Option<&'a RuntimeHook>>,
}

impl HookReport {
    /// Rows sorted by label, one per hook label any runtime has.
    pub(crate) fn rows(&self) -> Vec<HookRow<'_>> {
        let mut labels = self
            .runtimes
            .iter()
            .flat_map(|runtime| runtime.hooks.iter().map(RuntimeHook::label))
            .collect::<Vec<_>>();
        labels.sort();
        labels.dedup();
        labels
            .into_iter()
            .map(|label| HookRow {
                cells: self
                    .runtimes
                    .iter()
                    .map(|runtime| runtime.hook(&label))
                    .collect(),
                label,
            })
            .collect()
    }

    /// The runtime column for `runtime`, if the report models its hooks.
    pub(crate) fn runtime(&self, runtime: ContextRuntime) -> Option<&RuntimeHooks> {
        self.runtimes.iter().find(|hooks| hooks.runtime == runtime)
    }

    /// Every runtime's problems, in column order.
    pub(crate) fn problems(&self) -> Vec<HookProblem> {
        self.runtimes
            .iter()
            .flat_map(RuntimeHooks::problems)
            .collect()
    }
}

/// Resolves every modeled runtime's hooks for a launch in `directory`, in grid column order:
/// Claude, Codex, Grok, then Antigravity. Reads and parses every hook file and plugin, so the TUI
/// calls it only on its reload worker.
pub(crate) fn resolve_hook_report(directory: &Path, paths: &Paths) -> HookReport {
    let antigravity_scan = antigravity::antigravity_plugin_scan(directory, paths);
    let (antigravity, antigravity_paths) =
        antigravity_hooks::resolve_antigravity_hooks(directory, paths, &antigravity_scan);
    let (claude, claude_watch) = claude_hooks::resolve_claude_hooks(directory, paths);
    let (codex, codex_paths) = codex_hooks::resolve_codex_hooks(directory, paths);
    let mut runtimes = vec![
        claude,
        codex,
        grok_hooks::resolve_grok_hooks(directory, paths),
        antigravity,
    ];
    group_report_rows(&mut runtimes, paths);
    let mut watched_files = runtimes
        .iter()
        .flat_map(|runtime| runtime.files.iter().map(|file| file.path.clone()))
        .chain(claude_watch.files)
        .chain(codex_paths)
        .chain(antigravity_paths)
        .chain(antigravity_scan.consulted)
        .collect::<Vec<_>>();
    watched_files.sort();
    watched_files.dedup();
    HookReport {
        directory: directory.to_owned(),
        runtimes,
        watched_files,
        watched_folders: claude_watch.folders,
    }
}

/// A hook's name and, when the command names it by path, its program.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct HookIdentity {
    pub(crate) name: String,
    pub(crate) program: Option<String>,
}

/// The command text a copy shows when its handler has no command, such as `{"type": "command"}`;
/// Claude's follows it with the handler's `args`. `hook_identity` names its row after it whole.
pub(crate) const NO_HOOK_COMMAND: &str = "(no command)";

/// Programs that run the script or module named after them; the hook is named after that
/// script. Versioned names such as `python3.12` match by prefix.
const HOOK_INTERPRETERS: [&str; 15] = [
    "sh", "bash", "zsh", "dash", "ksh", "fish", "node", "nodejs", "deno", "bun", "python", "ruby",
    "perl", "php", "pwsh",
];

/// Script extensions dropped from a program's name.
const HOOK_SCRIPT_EXTENSIONS: [&str; 13] = [
    "sh", "bash", "zsh", "py", "js", "mjs", "cjs", "ts", "rb", "pl", "php", "ps1", "exe",
];

/// Derives a hook's name from its command: leading `env` and `NAME=value` assignments and an
/// interpreter (`sh`, `bash`, `node`, `python3`, …) are dropped, and the program's basename
/// without its script extension names the hook. `/opt/nah/bin/nah hook grok run` is `nah`,
/// `bash '/…/herdr-agent-state.sh' session` is `herdr-agent-state`, and an HTTP handler is named
/// after its host.
pub(crate) fn hook_identity(command: &str) -> HookIdentity {
    let command = command.trim();
    for scheme in ["https://", "http://"] {
        if let Some(rest) = command.strip_prefix(scheme) {
            let host = rest.split(['/', ':', '?']).next().unwrap_or(rest);
            return HookIdentity {
                name: host.to_owned(),
                program: None,
            };
        }
    }
    if command.starts_with("prompt: ") {
        return HookIdentity {
            name: "prompt".into(),
            program: None,
        };
    }
    let no_command = command
        .strip_prefix(NO_HOOK_COMMAND)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
    if no_command {
        return HookIdentity {
            name: NO_HOOK_COMMAND.into(),
            program: None,
        };
    }
    let words = shell_words(command);
    let mut words = words.iter().map(String::as_str).peekable();
    let basename = |word: &str| word.rsplit('/').next().unwrap_or(word).to_owned();
    let assignment = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
                && !name.starts_with(|character: char| character.is_ascii_digit())
        })
    };
    loop {
        match words.peek() {
            Some(word) if assignment(word) => {
                words.next();
            }
            Some(word) if basename(word) == "env" => {
                words.next();
                // `env -u NAME` and `env -S` take an argument; other options stand alone.
                while let Some(option) = words.peek().copied().filter(|word| word.starts_with('-'))
                {
                    words.next();
                    if matches!(option, "-u" | "--unset" | "-C" | "--chdir") {
                        words.next();
                    }
                }
            }
            _ => break,
        }
    }
    let Some(mut program) = words.next() else {
        return HookIdentity {
            name: NO_HOOK_COMMAND.into(),
            program: None,
        };
    };
    let interpreter = |word: &str| {
        let name = basename(word);
        HOOK_INTERPRETERS.iter().any(|interpreter| {
            name == *interpreter
                || name
                    .strip_prefix(interpreter)
                    .is_some_and(|version| version.chars().all(|c| c.is_ascii_digit() || c == '.'))
        })
    };
    if interpreter(program) {
        while let Some(word) = words.next() {
            match word {
                "-c" | "-e" | "--eval" => {
                    return words.next().map_or_else(
                        || HookIdentity {
                            name: basename(program),
                            program: None,
                        },
                        hook_identity,
                    );
                }
                "-m" => {
                    return HookIdentity {
                        name: words.next().unwrap_or(program).to_owned(),
                        program: None,
                    };
                }
                option if option.starts_with('-') => {}
                script => {
                    program = script;
                    break;
                }
            }
        }
    }
    let base = basename(program);
    let name = match base.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty() && HOOK_SCRIPT_EXTENSIONS.contains(&extension) =>
        {
            stem.to_owned()
        }
        _ => base,
    };
    HookIdentity {
        name,
        program: program.contains('/').then(|| program.to_owned()),
    }
}

/// Splits a command into words as a POSIX shell would, honoring single and double quotes and
/// backslashes; expansions stay as written.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut characters = command.chars();
    while let Some(character) = characters.next() {
        match character {
            '\'' => {
                started = true;
                for quoted in characters.by_ref() {
                    if quoted == '\'' {
                        break;
                    }
                    word.push(quoted);
                }
            }
            '"' => {
                started = true;
                while let Some(quoted) = characters.next() {
                    match quoted {
                        '"' => break,
                        '\\' => word.extend(characters.next()),
                        _ => word.push(quoted),
                    }
                }
            }
            '\\' => {
                started = true;
                word.extend(characters.next());
            }
            character if character.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            character => {
                started = true;
                word.push(character);
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Joins names for a hook sentence: `a`, `a and b`, `a, b and c`.
pub(crate) fn join_names<T: AsRef<str>>(names: &[T]) -> String {
    let names = names.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// One copy as JSON: the runtime's own name for it, its file, event, matcher, command, status,
/// reason, fix and note.
fn hook_copy_json(copy: &HookCopy) -> Value {
    let status = copy.status();
    json!({
        "name": copy.name,
        "path": copy.path,
        "display": copy.display,
        "origin": copy.origin,
        "event": copy.event,
        "matcher": copy.matcher,
        "command": copy.command,
        "status": status.id(),
        "label": status.label(),
        "reason": copy.gate.as_ref().map(|gate| &gate.reason),
        "also": copy.also.iter().map(|gate| json!({
            "status": gate.status.id(),
            "label": gate.status.label(),
            "reason": gate.reason,
            "fix": gate.fix,
            "interactive_only": gate.interactive_only,
        })).collect::<Vec<_>>(),
        "fix": copy.gate.as_ref().map(|gate| &gate.fix),
        "interactive_only": copy.gate.as_ref().is_some_and(|gate| gate.interactive_only),
        "note": copy.note,
        "inert": copy.inert,
    })
}

/// One problem as JSON, with its sentence.
pub(crate) fn hook_problem_json(problem: &HookProblem) -> Value {
    let (outcome, times, misses) = match &problem.outcome {
        HookOutcome::DoesNotRun => ("does_not_run", None, None),
        HookOutcome::MayNotRun => ("may_not_run", None, None),
        HookOutcome::RunsTimes(times) => ("runs_times", Some(*times), None),
        HookOutcome::Misses(what) => ("misses", None, Some(what.as_str())),
        HookOutcome::MayMiss(what) => ("may_miss", None, Some(what.as_str())),
    };
    json!({
        "hooks": problem.hooks,
        "runtime": problem.runtime.id(),
        "outcome": outcome,
        "times": times,
        "misses": misses,
        "interactive_only": problem.interactive_only,
        "reason": problem.reason,
        "fix": problem.fix,
        "sentence": problem.sentence(),
    })
}

/// One hook in one runtime as JSON: its label, status, problems and copies. `mdmanager context
/// --json` lists these as `hooks`; `mdmanager hooks --json` nests them under each runtime.
pub(crate) fn runtime_hook_json(hook: &RuntimeHook) -> Value {
    let status = hook.status();
    json!({
        "name": hook.name,
        "program": hook.program,
        "label": hook.label(),
        "status": status.id(),
        "label_status": status.label(),
        "problems": hook.problems().iter().map(hook_problem_json).collect::<Vec<_>>(),
        "copies": hook.copies.iter().map(hook_copy_json).collect::<Vec<_>>(),
    })
}

/// The grid as JSON: runtimes, then hooks × runtimes, then the problem sentences.
pub(crate) fn hook_report_json(report: &HookReport) -> Value {
    let runtimes = report
        .runtimes
        .iter()
        .map(|runtime| runtime.runtime.id())
        .collect::<Vec<_>>();
    let hooks = report
        .rows()
        .into_iter()
        .map(|row| {
            let cells = runtimes
                .iter()
                .zip(&row.cells)
                .filter_map(|(runtime, cell)| {
                    Some(((*runtime).to_owned(), runtime_hook_json((*cell)?)))
                })
                .collect::<serde_json::Map<_, _>>();
            json!({ "label": row.label, "runtimes": cells })
        })
        .collect::<Vec<_>>();
    json!({
        "directory": report.directory,
        "runtimes": runtimes,
        "hooks": hooks,
        "problems": report.problems().iter().map(hook_problem_json).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_identity_names_hooks_after_their_program() {
        let identity = |command: &str| hook_identity(command);
        assert_eq!(
            identity("/opt/nah/bin/nah hook grok run"),
            HookIdentity {
                name: "nah".into(),
                program: Some("/opt/nah/bin/nah".into())
            }
        );
        assert_eq!(
            identity("'/opt/nah/bin/nah' hook antigravity run --settle").program,
            Some("/opt/nah/bin/nah".into())
        );
        assert_eq!(
            identity("bash '/Users/me/.claude/hooks/herdr-agent-state.sh' session").name,
            "herdr-agent-state"
        );
        assert_eq!(
            identity("env SWARMR_SESSION_HOOK=grok /Users/me/.local/bin/swarmr ping").name,
            "swarmr"
        );
        assert_eq!(
            identity("FOO=1 BAR=\"a b\" python3.12 -u tool.py").name,
            "tool"
        );
        assert_eq!(identity("/usr/bin/env -u X node ./guard.mjs").name, "guard");
        assert_eq!(identity("bash -c 'nah hook claude'").name, "nah");
        assert_eq!(identity("python3 -m audit_hook").name, "audit_hook");
        assert_eq!(
            identity("https://hooks.example.com/run").name,
            "hooks.example.com"
        );
        assert_eq!(identity("prompt: check the diff").name, "prompt");
        assert_eq!(identity("  ").name, NO_HOOK_COMMAND);
        // A handler without a command is named after the placeholder, not its first word.
        assert_eq!(identity(NO_HOOK_COMMAND).name, NO_HOOK_COMMAND);
        assert_eq!(identity("(no command) --flag").name, NO_HOOK_COMMAND);
        assert_eq!(identity("nah-2.0 run").name, "nah-2.0");
    }

    fn home_paths() -> Paths {
        Paths {
            home: PathBuf::from("/home/me"),
            config: PathBuf::from("/home/me/.mdmanager/config.toml"),
            data_dir: PathBuf::from("/home/me/.mdmanager"),
            state_dir: PathBuf::from("/home/me/.mdmanager/state"),
            claude_managed: PathBuf::from("/claude-managed"),
        }
    }

    fn copy(command: &str, event: &str, gate: Option<HookGate>) -> HookCopy {
        HookCopy {
            name: None,
            path: PathBuf::from("/h.json"),
            display: "/h.json".into(),
            origin: "Grok".into(),
            event: event.into(),
            matcher: None,
            command: command.into(),
            gate,
            also: Vec::new(),
            note: None,
            inert: false,
        }
    }

    /// The cell rules the grid's statuses rest on: turned-off copies never make a running hook a
    /// problem, a copy no running copy covers makes the hook `partly` (or `dropped`, when its
    /// file is about to be lost), a repeat survives beside a matcher problem, as does a held-back
    /// copy's matcher problem, programs of one name
    /// are separate hooks whatever their status, inert copies count only alone, and hooks sharing
    /// a reason share one sentence.
    #[test]
    fn runtime_hooks_aggregate_copies_into_cells_and_grouped_problems() {
        let paths = home_paths();
        let dropped = HookGate::new(HookStatus::Dropped, "replaced at next start", "Merge it");
        let partly = HookGate {
            misses: Some("read_file".into()),
            ..HookGate::new(HookStatus::Partly, "old tool name", "Rename the tool")
        };
        let repeat = HookGate::new(HookStatus::RunsTimes(2), "registered twice", "Keep one");
        let matched = |command: &str, matcher: &str, gate: Option<HookGate>| HookCopy {
            matcher: Some(matcher.into()),
            ..copy(command, "PreToolUse", gate)
        };
        let never = HookGate::new(HookStatus::NeverFires, "Grok does not know it", "Rename it");
        let off = HookGate::new(HookStatus::Off, "turned off", "Turn it on");
        let trust = HookGate::new(HookStatus::HeldBack, "untrusted", "Trust it").interactive();
        let unknown = HookGate::new(HookStatus::Unknown, "listed by an ID", "List it by name");
        let inert = HookCopy {
            inert: true,
            ..copy("/bin/listed", "Stop", Some(never.clone()))
        };
        let hooks = RuntimeHooks::new(
            ContextRuntime::Grok,
            vec![
                copy("/bin/a run", "PreToolUse", None),
                copy("/bin/a run", "Stop", Some(off.clone())),
                copy("/bin/b", "PreToolUse", None),
                copy("/bin/b", "SessionStart", Some(never.clone())),
                copy("/bin/c", "Stop", Some(trust.clone())),
                // A hook that does not run names every reason its copies give.
                copy("/bin/c", "SessionStart", Some(never.clone())),
                copy("/bin/d", "Stop", Some(trust.clone())),
                inert.clone(),
                // The same name from two programs is two hooks, also when one is off.
                copy("/one/e", "Stop", None),
                copy("/two/e", "Stop", Some(off.clone())),
                copy("/home/me/bin/e", "Stop", None),
                // A running copy on the same event with another matcher does not cover a held-back
                // one, nor does one with another command cover a dropped one.
                matched("/bin/f", "read_file", None),
                matched("/bin/f", "write_file", Some(trust.clone())),
                matched("/bin/f", "*", Some(trust.clone())),
                copy("/bin/g old", "Stop", None),
                copy("/bin/g new", "Stop", Some(dropped.clone())),
                // A copy without a matcher covers one with any matcher.
                copy("/bin/h", "PreToolUse", None),
                matched("/bin/h", "write_file", Some(trust.clone())),
                HookCopy {
                    also: vec![repeat.clone()],
                    ..matched("/bin/i", "write_file|view_file", Some(partly.clone()))
                },
                // A held-back copy no running copy covers names its matcher problem too.
                matched("/bin/k", "read_file", None),
                HookCopy {
                    also: vec![partly.clone()],
                    ..matched("/bin/k", "write_file|view_file", Some(trust.clone()))
                },
                // A copy whose status is unknown beside a running one: the hook may miss it, even
                // where the running copy would cover it, as the unknown copy may run besides.
                copy("/bin/u", "PreToolUse", None),
                copy("/bin/u", "Stop", Some(unknown.clone())),
                copy("/bin/v", "Stop", None),
                copy("/bin/v", "Stop", Some(unknown.clone())),
            ],
            Vec::new(),
            &paths,
        );
        let status = |label: &str| hooks.hook(label).unwrap().status();
        assert_eq!(status("a"), HookStatus::Runs);
        assert_eq!(status("b"), HookStatus::Partly);
        // The worst copy decides a hook that does not run.
        assert_eq!(status("c"), HookStatus::NeverFires);
        assert_eq!(status("d"), HookStatus::HeldBack);
        assert_eq!(status("listed"), HookStatus::NeverFires);
        assert_eq!(status("e (/one/e)"), HookStatus::Runs);
        assert_eq!(status("e (/two/e)"), HookStatus::Off);
        assert_eq!(status("e (~/bin/e)"), HookStatus::Runs);
        assert_eq!(status("f"), HookStatus::Partly);
        assert_eq!(status("g"), HookStatus::Dropped);
        assert_eq!(status("h"), HookStatus::Runs);
        assert_eq!(status("i"), HookStatus::Partly);
        assert_eq!(status("k"), HookStatus::Partly);
        assert_eq!(status("u"), HookStatus::Unknown);
        assert_eq!(status("v"), HookStatus::Unknown);

        let problems = hooks.problems();
        let sentences = problems
            .iter()
            .map(HookProblem::sentence)
            .collect::<Vec<_>>();
        let find = |hook: &str, reason: &str| {
            problems
                .iter()
                .find(|problem| {
                    problem.hooks.iter().any(|name| name == hook) && problem.reason == reason
                })
                .unwrap_or_else(|| panic!("no {hook} problem for {reason}: {sentences:#?}"))
        };
        assert_eq!(problems.len(), 10, "{sentences:#?}");
        assert_eq!(
            find("u", &unknown.reason).outcome,
            HookOutcome::MayMiss("Stop".into())
        );
        assert!(matches!(
            &find("v", &unknown.reason).outcome,
            HookOutcome::MayMiss(what) if what.starts_with("the Stop copy")
        ));
        assert_eq!(
            find("b", &never.reason).outcome,
            HookOutcome::Misses("SessionStart".into())
        );
        assert_eq!(find("c", &never.reason).hooks, ["c", "listed"]);
        let held_back = find("d", &trust.reason);
        assert_eq!(held_back.hooks, ["c", "d"]);
        assert!(held_back.interactive_only);
        // A missed copy on an event that runs is named by its file and matcher.
        assert!(matches!(
            &find("f", &trust.reason).outcome,
            HookOutcome::Misses(what) if what.contains("[write_file]") && what.contains("[*]")
        ));
        assert!(matches!(
            find("g", &dropped.reason).outcome,
            HookOutcome::Misses(_)
        ));
        assert!(matches!(
            find("i", &partly.reason).outcome,
            HookOutcome::Misses(ref tools) if tools == "read_file"
        ));
        assert_eq!(find("i", &repeat.reason).outcome, HookOutcome::RunsTimes(2));
        assert_eq!(find("k", &partly.reason).hooks, ["i", "k"]);
        assert!(matches!(
            &find("k", &trust.reason).outcome,
            HookOutcome::Misses(what) if what.contains("[write_file|view_file]")
        ));

        // An inert copy beside a running one does not count.
        let hooks = RuntimeHooks::new(
            ContextRuntime::Antigravity,
            vec![copy("/bin/listed", "Stop", None), inert],
            Vec::new(),
            &paths,
        );
        assert_eq!(hooks.hooks[0].status(), HookStatus::Runs);
        assert!(hooks.problems().is_empty());
    }

    /// Row identity across runtimes: one script installed for several runtimes is one row and one
    /// cell per runtime, while two scripts in one runtime's folders split; a split name's pathless
    /// copy joins its runtime's first program in the report as in the runtime alone; and an
    /// Antigravity hook name joins the row of the program it runs, or keeps a row of its own that
    /// says its program when a program row has the same name.
    #[test]
    fn hook_report_rows_show_one_row_per_hook_across_runtimes() {
        let paths = home_paths();
        let off = HookGate::new(HookStatus::Off, "turned off", "Turn it on");
        let trust = HookGate::new(HookStatus::HeldBack, "untrusted", "Trust it").interactive();
        let unapproved = HookGate::new(HookStatus::NotApproved, "no approval", "Approve it");
        let herdr = |folder: &str| format!("bash '/home/me/{folder}/herdr-agent-state.sh' session");
        let named = |name: &str, command: &str| HookCopy {
            name: Some(name.into()),
            ..copy(command, "Stop", None)
        };
        let codex = RuntimeHooks::new(
            ContextRuntime::Codex,
            vec![
                copy(&herdr(".codex"), "Stop", None),
                // Two scripts in Codex's own folder are two programs.
                copy(
                    "bash /home/me/.codex/hooks/audit.sh",
                    "Stop",
                    Some(unapproved.clone()),
                ),
                copy(
                    "bash /home/me/.codex/tools/audit.sh",
                    "Stop",
                    Some(off.clone()),
                ),
                // Out of label order, so the pathless copy's first program is /z/guard.
                copy("/z/guard", "PreToolUse", Some(off.clone())),
                copy("/a/guard", "PreToolUse", Some(off.clone())),
                copy("guard --check", "PreToolUse", Some(unapproved.clone())),
            ],
            Vec::new(),
            &paths,
        );
        let antigravity = RuntimeHooks::new(
            ContextRuntime::Antigravity,
            vec![
                named("herdr", &herdr(".gemini/config/hooks")),
                named("lint", "/opt/eslint-hook --fix"),
                named("different-name", "/a/guard"),
                // Runtime names whose programs have no row, beside program rows of that name.
                named("guard", "/other/logger"),
                named("check", "/other/lint-check"),
            ],
            Vec::new(),
            &paths,
        );
        let summary = |hooks: &RuntimeHooks| {
            hooks
                .hooks
                .iter()
                .map(|hook| (hook.label(), hook.status()))
                .collect::<Vec<_>>()
        };
        let codex_alone = summary(&codex);
        // Alone, Antigravity has no program rows, so its own names label its hooks.
        assert_eq!(
            summary(&antigravity)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>(),
            ["check", "different-name", "guard", "herdr", "lint"]
        );
        let mut runtimes = vec![
            RuntimeHooks::new(
                ContextRuntime::Claude,
                vec![
                    copy(&herdr(".claude/hooks"), "Stop", None),
                    copy("/a/guard", "PreToolUse", None),
                    copy("/bin/check", "PreToolUse", None),
                ],
                Vec::new(),
                &paths,
            ),
            codex,
            RuntimeHooks::new(
                ContextRuntime::Grok,
                vec![
                    copy(&herdr(".claude/hooks"), "Stop", Some(off.clone())),
                    copy(&herdr(".grok/hooks"), "Stop", Some(trust.clone())),
                ],
                Vec::new(),
                &paths,
            ),
            antigravity,
        ];
        group_report_rows(&mut runtimes, &paths);
        // Codex's cells are the same in the report as alone.
        assert_eq!(summary(&runtimes[1]), codex_alone);
        let report = HookReport {
            directory: PathBuf::from("/repo"),
            runtimes,
            watched_files: Vec::new(),
            watched_folders: Vec::new(),
        };
        let rows = report.rows();
        let row = |label: &str| {
            rows.iter()
                .find(|row| row.label == label)
                .unwrap_or_else(|| panic!("no {label} row"))
        };
        let statuses = |label: &str| {
            row(label)
                .cells
                .iter()
                .map(|cell| cell.map(RuntimeHook::status))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows.iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            [
                "audit (~/.codex/hooks/audit.sh)",
                "audit (~/.codex/tools/audit.sh)",
                "check",
                "check (/other/lint-check)",
                "guard (/a/guard)",
                "guard (/other/logger)",
                "guard (/z/guard)",
                "herdr-agent-state",
                "lint"
            ]
        );
        // Grok's two installs are one cell: off beside held back shows held back.
        assert_eq!(
            statuses("herdr-agent-state"),
            [
                Some(HookStatus::Runs),
                Some(HookStatus::Runs),
                Some(HookStatus::HeldBack),
                Some(HookStatus::Runs)
            ]
        );
        assert_eq!(row("herdr-agent-state").cells[2].unwrap().copies.len(), 2);
        assert_eq!(
            statuses("audit (~/.codex/tools/audit.sh)"),
            [None, Some(HookStatus::Off), None, None]
        );
        // The pathless Codex copy stays with /z/guard; Antigravity's different-name runs /a/guard.
        assert_eq!(
            statuses("guard (/z/guard)"),
            [None, Some(HookStatus::NotApproved), None, None]
        );
        assert_eq!(
            statuses("guard (/a/guard)"),
            [
                Some(HookStatus::Runs),
                Some(HookStatus::Off),
                None,
                Some(HookStatus::Runs)
            ]
        );
        assert_eq!(
            statuses("guard (/other/logger)"),
            [None, None, None, Some(HookStatus::Runs)]
        );
        assert_eq!(
            statuses("check"),
            [Some(HookStatus::Runs), None, None, None]
        );
        assert_eq!(
            statuses("check (/other/lint-check)"),
            [None, None, None, Some(HookStatus::Runs)]
        );
        assert_eq!(statuses("lint"), [None, None, None, Some(HookStatus::Runs)]);
    }
}
