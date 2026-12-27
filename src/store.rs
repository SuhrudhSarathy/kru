//! Persistent storage of buckets and their tasks.
//!
//! Layout inside the store directory (the user cache dir by default,
//! overridable with `KRU_DIR`):
//!
//! ```text
//! state.json             # { "active": <bucket id> }  (this device only)
//! buckets/<id>.json      # one file per bucket, tasks included
//! tombstones.json        # when deleted tasks and buckets were deleted
//! notes/<task id>.md     # markdown files attached to tasks
//! undo.bak               # the last changes, to undo them (this device only)
//! ```
//!
//! Every frontend (CLI, TUI, ...) goes through [`Store`]; it is the only
//! place that adds, edits or removes buckets and tasks.
//!
//! The `impl Store` is split by responsibility:
//! - `store.rs`: the structs and simple getters
//! - `bucket.rs`: adding, renaming, removing and selecting buckets
//! - `task.rs`: numbering, looking up and changing tasks
//! - `io.rs`: opening, saving and pruning
//! - `privacy.rs`: private buckets: creating, unlocking, locking
//! - `undo.rs`: the history of changes, and undoing them

mod bucket;
pub(crate) mod io;
pub(crate) mod migrate;
mod notes;
mod privacy;
mod task;
mod tombstones;
mod undo;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::bucket::Bucket;
use crate::config::Config;
use crate::privacy::Sealed;
use crate::sync::Snapshot;
use crate::task::Task;
use crate::utils::error::{Error, Result};
use directories::ProjectDirs;

pub use notes::NotesEdit;
pub use tombstones::{TOMBSTONE_RETENTION, Tombstones};
pub use undo::{LastChange, UNDO_RETENTION, UNDO_STEPS};

use privacy::Unlocked;

/// How long done tasks are kept before [`Store::prune`] deletes them.
pub const DONE_RETENTION: SignedDuration = SignedDuration::from_hours(7 * 24);

/// Environment variable that overrides the store directory.
pub const DIR_ENV: &str = "KRU_DIR";

// This stores the UUID of the active bucket as of now
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    active: Option<Uuid>,
}

/// A task together with its bucket and its user-facing number.
///
/// Numbers are assigned over all tasks (done ones included) in a fixed
/// order: buckets by creation, then tasks by creation. Filtering a listing
/// therefore never changes a task's number.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub num: usize,
    pub bucket: &'a Bucket,
    pub task: &'a Task,
}

impl<'a> Entry<'a> {
    /// The task this one is a subtask of, if it is one.
    pub fn parent(&self) -> Option<&'a Task> {
        self.bucket.parent_of(self.task)
    }

    /// This task's subtasks, in creation order.
    pub fn subtasks(&self) -> impl Iterator<Item = &'a Task> {
        self.bucket.subtasks(self.task.header.id)
    }

    /// How many of this task's subtasks are done, and how many there are.
    pub fn progress(&self) -> (usize, usize) {
        let done = self.subtasks().filter(|task| task.is_done()).count();
        (done, self.subtasks().count())
    }

    /// The task as a line of its parent's checklist: `[x] #3 Buy paint`.
    pub fn checklist_line(&self) -> String {
        let mark = if self.task.is_done() { "x" } else { " " };
        format!("[{mark}] #{} {}", self.num, self.task.description)
    }

    /// Whether the description or context contains every word of `query`,
    /// ignoring case.
    pub fn matches(&self, query: &str) -> bool {
        let text = format!("{}\n{}", self.task.description, self.task.ctx).to_lowercase();
        let query = query.to_lowercase();
        query.split_whitespace().all(|word| text.contains(word))
    }

    /// The description as shown in a list: with the progress of its
    /// subtasks, and for a subtask, marked as `nested` under its parent or
    /// naming it.
    pub fn title(&self, nested: bool) -> String {
        let description = &self.task.description;
        match (self.parent(), self.progress()) {
            (Some(_), _) if nested => format!("└ {description}"),
            (Some(parent), _) => format!("{description} ‹ {}", parent.description),
            (None, (_, 0)) => description.clone(),
            (None, (done, total)) => format!("{description} ({done}/{total})"),
        }
    }
}

/// Puts subtasks right after their parent, keeping the order otherwise.
/// Each entry comes with whether it is nested that way; a subtask whose
/// parent isn't in the list stays where it is.
pub fn nest(entries: Vec<Entry<'_>>) -> Vec<(Entry<'_>, bool)> {
    let listed: BTreeSet<Uuid> = entries.iter().map(|e| e.task.header.id).collect();
    let mut nested: BTreeMap<Uuid, Vec<Entry>> = BTreeMap::new();
    let mut top = Vec::new();
    for entry in entries {
        match entry.parent().map(|parent| parent.header.id) {
            Some(parent) if listed.contains(&parent) => {
                nested.entry(parent).or_default().push(entry)
            }
            _ => top.push(entry),
        }
    }
    top.into_iter()
        .flat_map(|entry| {
            let subtasks = nested.remove(&entry.task.header.id).unwrap_or_default();
            std::iter::once((entry, false)).chain(subtasks.into_iter().map(|e| (e, true)))
        })
        .collect()
}

#[derive(Debug)]
pub struct Store {
    // Directory where the json files are stored
    dir: PathBuf,

    // Datastructure to hold the Buckets
    buckets: BTreeMap<Uuid, Bucket>,

    // State: Active bucket uuid
    state: State,

    /// When deleted tasks and buckets were deleted, for syncing.
    tombstones: Tombstones,

    /// Private buckets as stored (encrypted). Unlocked ones also have a
    /// readable copy in `buckets` and an entry in `unlocked`.
    sealed: BTreeMap<Uuid, Sealed>,

    /// Private buckets unlocked in this session: their key, and the bucket
    /// as it was when last sealed, so unchanged ones aren't re-encrypted.
    unlocked: BTreeMap<Uuid, Unlocked>,

    /// What was on disk when the store was loaded or last saved; a save
    /// merges against it if another process changed the files meanwhile.
    base: Snapshot,

    /// The active bucket at that time.
    base_active: Option<Uuid>,

    /// The notes files changed since, as they were (`None`: there was none).
    touched_notes: BTreeMap<Uuid, Option<String>>,

    /// Tasks created since by finishing repeating ones, as `(done, next)`.
    repeated: Vec<(Uuid, Uuid)>,
}

impl Store {
    /// The store's syncable contents (see [`Snapshot`]). Private buckets
    /// appear sealed, as of the last save.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            buckets: self
                .buckets
                .iter()
                .filter(|(id, _)| !self.unlocked.contains_key(id))
                .map(|(id, bucket)| (*id, bucket.clone()))
                .collect(),
            sealed: self.sealed.clone(),
            tombstones: self.tombstones.clone(),
        }
    }

    /// The directory the store reads from and writes to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the store lives: `$KRU_DIR` if set, else the `dir` setting
    /// (see [`Config`]), else [`Store::cache_dir`].
    pub fn default_dir() -> Result<PathBuf> {
        let (dir, _) = Config::load()?.effective("dir")?;
        Ok(dir.into())
    }

    /// The platform cache dir: `~/Library/Caches/kru` on macOS,
    /// `~/.cache/kru` on Linux.
    pub fn cache_dir() -> Result<PathBuf> {
        ProjectDirs::from("", "", "kru")
            .map(|dirs| dirs.cache_dir().to_path_buf())
            .ok_or(Error::NoCacheDir)
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;

    /// A unique directory under the system temp dir, deleted on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new() -> TempDir {
            TempDir(std::env::temp_dir().join(format!("kru-test-{}", uuid::Uuid::new_v4())))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
