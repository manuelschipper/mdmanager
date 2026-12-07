use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::GlobalConfig;
use crate::context::{Audit, ClaudeScan, ContextRuntime, ContextSource, scan_claude_descendants};
use crate::git_worktree::Topology;

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Debug)]
/// Scan completion belongs to the current receiver; unreadable descendants remain explicit.
pub(crate) enum ContextScanStatus {
    NotApplicable,
    NotStarted,
    Scanning,
    Complete { unreadable: Vec<PathBuf> },
    Failed,
}

/// Owns the runtime and scan receiver; replacing the receiver invalidates older worker results.
pub(crate) struct ContextUi {
    pub(crate) paths: crate::config::Paths,
    pub(crate) audit: Audit,
    pub(crate) runtime_index: usize,
    pub(crate) source_index: usize,
    pub(crate) scan_status: ContextScanStatus,
    /// True from a runtime switch until the reload worker's audit for that runtime is accepted;
    /// meanwhile `audit` is an empty placeholder naming the selected runtime.
    pub(crate) resolving: bool,
    scan_receiver: Option<Receiver<ClaudeScan>>,
    scan_started_at: Option<Instant>,
}

impl ContextUi {
    pub(crate) fn new(paths: crate::config::Paths, audit: Audit) -> Self {
        Self {
            paths,
            runtime_index: ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == audit.runtime)
                .unwrap_or(0),
            audit,
            source_index: 0,
            scan_status: ContextScanStatus::NotStarted,
            resolving: false,
            scan_receiver: None,
            scan_started_at: None,
        }
    }

    pub(crate) fn selected(&self) -> Option<&ContextSource> {
        self.audit.sources.get(self.source_index)
    }

    /// Selects a runtime without resolving it: the input thread reads nothing, and the reload
    /// worker's refresh for this runtime replaces the empty placeholder audit through `reload`.
    pub(crate) fn select_runtime(&mut self, index: usize) {
        self.runtime_index = index.min(ContextRuntime::ALL.len().saturating_sub(1));
        self.source_index = 0;
        self.reload(Audit {
            runtime: ContextRuntime::ALL[self.runtime_index],
            directory: self.audit.directory.clone(),
            sources: Vec::new(),
            summary: String::new(),
            warnings: Vec::new(),
            grok_hooks: None,
            antigravity_hooks: None,
            antigravity_plugins: None,
            compared_files: Vec::new(),
            watched_files: Vec::new(),
        });
        self.resolving = true;
        // A descendant scan waits for the resolved audit, whose sources it skips.
        self.scan_status = ContextScanStatus::NotApplicable;
    }

    /// Accepts the selected runtime's freshly resolved audit.
    pub(crate) fn reload(&mut self, audit: Audit) {
        let selected = self.selected().map(|source| source.path.clone());
        // Dropping the receiver prevents a previous runtime or reload from publishing a scan.
        self.scan_receiver = None;
        self.scan_started_at = None;
        self.audit = audit;
        self.resolving = false;
        self.source_index = selected
            .and_then(|path| {
                self.audit
                    .sources
                    .iter()
                    .position(|source| source.path == path)
            })
            .unwrap_or_else(|| {
                self.source_index
                    .min(self.audit.sources.len().saturating_sub(1))
            });
        self.scan_status = if self.audit.runtime == ContextRuntime::Claude {
            ContextScanStatus::NotStarted
        } else {
            ContextScanStatus::NotApplicable
        };
    }

    pub(crate) fn reload_and_scan(&mut self, audit: Audit, topology: &Topology) {
        self.reload(audit);
        self.start_scan(topology);
    }

    pub(crate) fn start_scan(&mut self, topology: &Topology) {
        if self.audit.runtime != ContextRuntime::Claude
            || !matches!(self.scan_status, ContextScanStatus::NotStarted)
        {
            return;
        }
        let directory = self.audit.directory.clone();
        let paths = self.paths.clone();
        let seen = self
            .audit
            .sources
            .iter()
            .map(|source| source.path.clone())
            .collect::<HashSet<_>>();
        let (sender, receiver) = mpsc::channel();
        let mut topology = topology.clone();
        thread::spawn(move || {
            let scan = topology.scope(|| scan_claude_descendants(&directory, &paths, seen));
            let _ = sender.send(scan);
        });
        self.scan_receiver = Some(receiver);
        self.scan_started_at = Some(Instant::now());
        self.scan_status = ContextScanStatus::Scanning;
    }

    pub(crate) fn poll_scan(&mut self, global: Option<&GlobalConfig>) -> bool {
        let Some(receiver) = &self.scan_receiver else {
            return false;
        };
        match receiver.try_recv() {
            Ok(scan) => {
                let unreadable = scan.unreadable.clone();
                let selected = self.selected().map(|source| source.path.clone());
                self.audit.add_claude_scan(scan, &self.paths, global);
                if let Some(index) = selected.and_then(|path| {
                    self.audit
                        .sources
                        .iter()
                        .position(|source| source.path == path)
                }) {
                    self.source_index = index;
                }
                self.scan_receiver = None;
                self.scan_started_at = None;
                self.scan_status = ContextScanStatus::Complete { unreadable };
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.scan_receiver = None;
                self.scan_started_at = None;
                self.scan_status = ContextScanStatus::Failed;
                true
            }
        }
    }

    pub(crate) fn is_scanning(&self) -> bool {
        matches!(self.scan_status, ContextScanStatus::Scanning)
    }

    pub(crate) fn scan_spinner(&self) -> Option<&'static str> {
        self.scan_started_at
            .map(|started| spinner_frame(started.elapsed()))
    }
}

fn spinner_frame(elapsed: Duration) -> &'static str {
    let frame = elapsed.as_millis() / SPINNER_INTERVAL.as_millis();
    SPINNER_FRAMES[(frame % SPINNER_FRAMES.len() as u128) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_scan_discards_results_after_runtime_switch_or_reload() {
        let directory = tempfile::TempDir::new().unwrap();
        let paths = crate::config::Paths::for_home(directory.path());
        let mut context = ContextUi::new(
            paths.clone(),
            Audit::resolve(ContextRuntime::ALL[0], directory.path(), &paths, None),
        );
        for switch_runtime in [false, true] {
            let (sender, receiver) = mpsc::channel();
            context.scan_receiver = Some(receiver);
            sender
                .send(ClaudeScan {
                    sources: Vec::new(),
                    unreadable: vec![directory.path().join("stale-scan")],
                })
                .unwrap();
            if switch_runtime {
                context.select_runtime(
                    ContextRuntime::ALL
                        .iter()
                        .position(|runtime| *runtime == ContextRuntime::Pi)
                        .unwrap(),
                );
            } else {
                context.reload(context.audit.clone());
            }
            assert!(!context.poll_scan(None));
            assert!(!matches!(
                context.scan_status,
                ContextScanStatus::Complete { .. }
            ));
            assert!(
                sender
                    .send(ClaudeScan {
                        sources: Vec::new(),
                        unreadable: Vec::new()
                    })
                    .is_err()
            );
        }
        assert_eq!(context.audit.runtime, ContextRuntime::Pi);
    }
}
