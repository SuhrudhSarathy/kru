//! Background syncing for the frontends that stay open: the TUI and the web
//! server.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use kru::sync::{self, Report};

/// How often the periodic sync runs.
const AUTOSYNC_EVERY: Duration = Duration::from_secs(5 * 60);

/// How long after a change [`Syncer::soon`] syncs.
const AFTER_CHANGE: Duration = Duration::from_secs(5);

/// Runs syncs on background threads so the UI never waits for the network.
/// At most one sync runs at a time; its result arrives on `results`.
pub struct Syncer {
    dir: PathBuf,
    results: Receiver<kru::Result<Report>>,
    sender: Sender<kru::Result<Report>>,
    pub running: bool,
    /// When the next periodic sync is due; `None` if it's off.
    next_auto: Option<Instant>,
}

impl Syncer {
    pub fn new(dir: PathBuf, periodic: bool) -> Self {
        let (sender, results) = mpsc::channel();
        Self {
            dir,
            results,
            sender,
            running: false,
            next_auto: periodic.then(|| Instant::now() + AUTOSYNC_EVERY),
        }
    }

    /// Starts a sync in the background. Returns false if one is already
    /// running.
    pub fn start(&mut self) -> bool {
        if self.running {
            return false;
        }
        self.running = true;
        let (dir, sender) = (self.dir.clone(), self.sender.clone());
        thread::spawn(move || {
            let _ = sender.send(sync::run(&dir, false));
        });
        true
    }

    /// The result of a finished sync, if any. Also starts the periodic sync
    /// when it is due.
    pub fn poll(&mut self) -> Option<kru::Result<Report>> {
        if let Ok(result) = self.results.try_recv() {
            self.running = false;
            return Some(result);
        }
        if !self.running && self.next_auto.is_some_and(|at| Instant::now() >= at) {
            self.next_auto = Some(Instant::now() + AUTOSYNC_EVERY);
            if sync::is_set_up(&self.dir) {
                self.start();
            }
        }
        None
    }

    /// Brings the next periodic sync forward, after a change worth sharing.
    /// A burst of changes goes out together.
    pub fn soon(&mut self) {
        if let Some(at) = &mut self.next_auto {
            *at = (*at).min(Instant::now() + AFTER_CHANGE);
        }
    }

    /// Waits for a running sync to finish.
    pub fn finish(&mut self) {
        if self.running {
            let _ = self.results.recv();
            self.running = false;
        }
    }
}

/// A one-line summary of a sync to show the user, and whether it failed.
pub fn describe(result: kru::Result<Report>) -> (String, bool) {
    match result {
        Ok(report) => {
            let mut message = if report.pulled == 0 && report.pushed == 0 {
                "Already in sync".to_string()
            } else {
                format!("Synced: pulled {}, pushed {}", report.pulled, report.pushed)
            };
            if !report.conflicts.is_empty() {
                message.push_str(&format!(
                    "; resolved {} conflict(s)",
                    report.conflicts.len()
                ));
            }
            (message, false)
        }
        Err(err) => (format!("Sync failed: {err}"), true),
    }
}
