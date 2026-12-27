//! Undoing the last change.
//!
//! Every [`Store::save`] that changed something adds a step to a history on
//! this device: what each changed task, bucket and notes file was before,
//! and what it became. [`Store::undo`] puts the latest step back and drops
//! it, so undoing again goes one change further back.
//!
//! - Only this device's changes are in the history, not what a sync brought
//!   in. A change isn't undone if what it touched was changed again since.
//! - What is put back counts as edited now, so it also wins when syncing.
//! - Changes to a private bucket are kept encrypted, and need it unlocked to
//!   be undone. Moving plain tasks into a private bucket, or making a bucket
//!   private, clears the history, which could otherwise still show them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Store;
use crate::bucket::Bucket;
use crate::privacy::{self, Sealed};
use crate::sync::Snapshot;
use crate::task::{Field, Task};
use crate::utils::error::{Error, Result};
use crate::utils::header::Header;

/// How many changes can be undone.
pub const UNDO_STEPS: usize = 20;

/// How long a change can be undone; removed tasks don't linger on disk.
pub const UNDO_RETENTION: SignedDuration = SignedDuration::from_hours(7 * 24);

/// The history's format; one written in another is ignored.
const VERSION: u32 = 1;

/// The change that [`Store::undo`] would undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastChange {
    pub id: Uuid,
    /// What it did, e.g. `removed "Buy milk"`.
    pub summary: String,
}

/// What saving does to the history.
pub(super) enum Record {
    /// Adds the change as a step.
    Step,
    /// Leaves it alone, for changes the user didn't make.
    Nothing,
    /// Drops the step that was just undone.
    Undone(Uuid),
}

#[derive(Serialize, Deserialize)]
struct History {
    version: u32,
    steps: Vec<Step>,
}

/// One saved change.
#[derive(Serialize, Deserialize)]
pub(super) struct Step {
    id: Uuid,
    at: Timestamp,
    /// The active bucket, if it changed.
    active: Option<Was<Uuid>>,
    /// Plain buckets, their tasks and their tasks' notes files.
    #[serde(flatten)]
    plain: Changes,
    /// Private buckets.
    sealed: BTreeMap<Uuid, Was<Sealed>>,
}

/// Something before and after a change; `None` where it didn't exist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Was<T> {
    before: Option<T>,
    after: Option<T>,
}

impl<T> Default for Was<T> {
    fn default() -> Was<T> {
        Was {
            before: None,
            after: None,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Changes {
    buckets: BTreeMap<Uuid, Was<Named>>,
    tasks: BTreeMap<Uuid, Was<Placed>>,
    notes: BTreeMap<Uuid, Was<String>>,
}

/// A bucket without its tasks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Named {
    header: Header,
    name: String,
}

/// A task and the bucket it is in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Placed {
    bucket: Uuid,
    task: Task,
}

impl Placed {
    /// Whether both are the same but for when they were edited.
    fn matches(&self, other: &Placed) -> bool {
        let mut task = other.task.clone();
        task.header = self.task.header;
        self.bucket == other.bucket && self.task == task
    }
}

impl Changes {
    /// Adds what `bucket` was before or after the change.
    fn add_side(&mut self, bucket: &Bucket, after: bool) {
        fn side<T>(was: &mut Was<T>, after: bool) -> &mut Option<T> {
            if after {
                &mut was.after
            } else {
                &mut was.before
            }
        }
        let id = bucket.header.id;
        *side(self.buckets.entry(id).or_default(), after) = Some(Named {
            header: bucket.header,
            name: bucket.name.clone(),
        });
        for task in bucket.iter() {
            let task_id = task.header.id;
            *side(self.tasks.entry(task_id).or_default(), after) = Some(Placed {
                bucket: id,
                task: task.clone(),
            });
            if let Some(text) = bucket.notes(task_id) {
                *side(self.notes.entry(task_id).or_default(), after) = Some(text.to_string());
            }
        }
    }

    fn drop_unchanged(&mut self) {
        self.buckets.retain(|_, was| was.before != was.after);
        self.tasks.retain(|_, was| was.before != was.after);
        self.notes.retain(|_, was| was.before != was.after);
    }

    fn is_empty(&self) -> bool {
        self.buckets.is_empty() && self.tasks.is_empty() && self.notes.is_empty()
    }
}

/// A step with its private buckets decrypted.
struct Opened {
    changes: Changes,
    /// Private buckets that were removed. Their password is no longer known,
    /// so they are put back as they were stored.
    removed: Vec<Sealed>,
    active: Option<Was<Uuid>>,
}

impl Store {
    /// The change that [`Store::undo`] would undo, if there is one. Fails
    /// with [`Error::UndoLocked`] if it was in a locked private bucket.
    pub fn last_change(&self) -> Result<Option<LastChange>> {
        let Some(step) = read(&self.dir).pop() else {
            return Ok(None);
        };
        let summary = self.describe(&self.open_step(&step)?);
        Ok(Some(LastChange {
            id: step.id,
            summary,
        }))
    }

    /// Id of the last change, whether or not it can be described.
    pub fn last_change_id(&self) -> Option<Uuid> {
        read(&self.dir).pop().map(|step| step.id)
    }

    /// Undoes the last change and saves; returns what that change did. With
    /// `expected`, only if that is still the last change.
    ///
    /// Reads the store again first, so changes not saved yet are dropped.
    pub fn undo(&mut self, expected: Option<Uuid>) -> Result<String> {
        self.refresh()?;
        let step = read(&self.dir).pop().ok_or(Error::NothingToUndo)?;
        if expected.is_some_and(|id| id != step.id) {
            return Err(Error::UndoOutdated);
        }
        let opened = self.open_step(&step)?;
        let summary = self.describe(&opened);
        let undone = (self.check(&opened))
            .and_then(|()| self.put_back(opened))
            .and_then(|()| self.write(Record::Undone(step.id)));
        if let Err(err) = undone {
            self.refresh()?;
            if matches!(err, Error::ChangedSince(_)) {
                // It never will be possible; get to the one before it.
                let _lock = super::io::lock(&self.dir)?;
                record(&self.dir, Some(step.id), None)?;
            }
            return Err(err);
        }
        Ok(summary)
    }

    /// Forgets every change; nothing can be undone after this.
    pub(super) fn clear_history(&self) {
        let _ = fs::remove_file(history_path(&self.dir));
    }

    /// Remembers a task's notes file as it is, before it is changed.
    pub(super) fn touch_notes(&mut self, id: Uuid) {
        if !self.touched_notes.contains_key(&id) {
            let text = fs::read_to_string(self.dir.join(super::notes::notes_path(id))).ok();
            self.touched_notes.insert(id, text);
        }
    }

    /// What this store changed since it was loaded or last saved. `None` if
    /// that was nothing, or if it hid something in a private bucket, which
    /// also clears the history.
    pub(super) fn step(&mut self) -> Option<Step> {
        let after = self.snapshot();
        let before = &self.base;
        let touched = std::mem::take(&mut self.touched_notes);

        let mut changes = Changes::default();
        for (snapshot, is_after) in [(before, false), (&after, true)] {
            for bucket in snapshot.buckets.values() {
                changes.add_side(bucket, is_after);
            }
        }
        let hidden = self.hides_something(before, &after);
        for (id, before) in touched {
            let after = fs::read_to_string(self.dir.join(super::notes::notes_path(id))).ok();
            changes.notes.insert(id, Was { before, after });
        }
        changes.drop_unchanged();

        let ids: BTreeSet<Uuid> = (before.sealed.keys())
            .chain(after.sealed.keys())
            .copied()
            .collect();
        let sealed: BTreeMap<Uuid, Was<Sealed>> = ids
            .into_iter()
            .map(|id| {
                let was = Was {
                    before: before.sealed.get(&id).cloned(),
                    after: after.sealed.get(&id).cloned(),
                };
                (id, was)
            })
            .filter(|(_, was)| was.before != was.after)
            .collect();
        let active = (self.state.active != self.base_active).then_some(Was {
            before: self.base_active,
            after: self.state.active,
        });

        if hidden {
            self.clear_history();
            return None;
        }
        if changes.is_empty() && sealed.is_empty() && active.is_none() {
            return None;
        }
        Some(Step {
            id: Uuid::now_v7(),
            at: Timestamp::now(),
            active,
            plain: changes,
            sealed,
        })
    }

    /// Whether a bucket became private, or a plain task moved into a private
    /// bucket: it is gone from the plain ones but wasn't deleted.
    fn hides_something(&self, before: &Snapshot, after: &Snapshot) -> bool {
        let still_plain: BTreeSet<Uuid> = after
            .buckets
            .values()
            .flat_map(|bucket| bucket.iter().map(|task| task.header.id))
            .collect();
        before
            .buckets
            .keys()
            .any(|id| after.sealed.contains_key(id))
            || before
                .buckets
                .values()
                .flat_map(Bucket::iter)
                .map(|task| task.header.id)
                .any(|id| !still_plain.contains(&id) && !after.tombstones.tasks.contains_key(&id))
    }

    /// Decrypts what a step changed in private buckets.
    fn open_step(&self, step: &Step) -> Result<Opened> {
        let mut private = Changes::default();
        let mut removed = Vec::new();
        for (id, was) in &step.sealed {
            match (self.unlocked.get(id), was) {
                (Some(unlocked), _) => {
                    for (sealed, after) in [(&was.before, false), (&was.after, true)] {
                        if let Some(sealed) = sealed {
                            let bucket = privacy::open(sealed, &unlocked.key)
                                .map_err(|_| Error::UndoLocked)?;
                            private.add_side(&bucket, after);
                        }
                    }
                }
                (
                    None,
                    Was {
                        before: Some(sealed),
                        after: None,
                    },
                ) if !self.sealed.contains_key(id) => removed.push(sealed.clone()),
                _ => return Err(Error::UndoLocked),
            }
        }

        // A task that left a private bucket is on one side of each.
        let mut changes = private;
        fn join<T: Clone>(into: &mut BTreeMap<Uuid, Was<T>>, from: &BTreeMap<Uuid, Was<T>>) {
            for (id, was) in from {
                let both = into.entry(*id).or_default();
                both.before = both.before.take().or_else(|| was.before.clone());
                both.after = both.after.take().or_else(|| was.after.clone());
            }
        }
        join(&mut changes.buckets, &step.plain.buckets);
        join(&mut changes.tasks, &step.plain.tasks);
        join(&mut changes.notes, &step.plain.notes);
        changes.drop_unchanged();
        Ok(Opened {
            changes,
            removed,
            active: step.active.clone(),
        })
    }

    /// Fails if anything the change touched is no longer as it left it, or
    /// if it can't be put back.
    fn check(&self, step: &Opened) -> Result<()> {
        let Changes {
            buckets,
            tasks,
            notes,
        } = &step.changes;
        for (id, was) in buckets {
            let now = self.buckets.get(id);
            let name = |named: &Option<Named>| named.as_ref().map(|named| named.name.clone());
            if now.map(|bucket| bucket.name.clone()) != name(&was.after) {
                let name = name(&was.after).or(name(&was.before));
                return Err(Error::ChangedSince(name.unwrap_or_default()));
            }
            if let Some(named) = &was.before
                && let Ok(other) = self.bucket_id(&named.name)
                && other != *id
            {
                return Err(Error::BucketExists(named.name.clone()));
            }
            if was.before.is_none()
                && let Some(bucket) = now
                && bucket.iter().any(|t| !tasks.contains_key(&t.header.id))
            {
                return Err(Error::ChangedSince(bucket.name.clone()));
            }
        }
        for (id, was) in tasks {
            let now = self.placed(*id);
            let same = match (&now, &was.after) {
                (Some(now), Some(after)) => after.matches(now),
                (now, after) => now.is_none() && after.is_none(),
            };
            // Its bucket may be gone, or it may have new subtasks.
            let fits = match &was.before {
                Some(placed) => {
                    self.buckets.contains_key(&placed.bucket)
                        || (buckets.get(&placed.bucket)).is_some_and(|was| was.before.is_some())
                }
                None => self.find(*id).map_or(true, |entry| {
                    entry.subtasks().all(|t| tasks.contains_key(&t.header.id))
                }),
            };
            if !same || !fits {
                return Err(Error::ChangedSince(title(was)));
            }
        }
        for (id, was) in notes {
            let entry = self.find(*id).ok();
            let now = match &entry {
                Some(_) => self.read_notes(*id)?,
                None => None,
            };
            if now != was.after {
                let title = entry.map(|entry| entry.task.description.clone());
                return Err(Error::ChangedSince(title.unwrap_or_default()));
            }
        }
        Ok(())
    }

    /// Makes everything as it was before the change, edited now.
    fn put_back(&mut self, step: Opened) -> Result<()> {
        let Changes {
            buckets,
            tasks,
            mut notes,
        } = step.changes;
        let now = Timestamp::now();

        for mut sealed in step.removed {
            sealed.header.time_last_edited = now;
            self.tombstones.buckets.remove(&sealed.id());
            self.sealed.insert(sealed.id(), sealed);
        }
        for (id, was) in &buckets {
            let Some(named) = &was.before else { continue };
            let bucket = self.buckets.entry(*id).or_insert_with(|| {
                let mut bucket = Bucket::new("");
                bucket.header = named.header;
                bucket
            });
            bucket.name = named.name.clone();
            bucket.header = bucket.header.update_edited();
            self.tombstones.buckets.remove(id);
        }

        let ids: Vec<Uuid> = tasks.keys().copied().collect();
        for (id, was) in tasks {
            let bucket = |placed: &Option<Placed>| placed.as_ref().map(|placed| placed.bucket);
            let stays = bucket(&was.before) == bucket(&was.after);
            let text = match notes.remove(&id) {
                Some(was) => Some(was.before),
                // Its notes move along.
                None if !stays && was.after.is_some() => Some(self.read_notes(id)?),
                None => None,
            };
            if let Some(from) = bucket(&was.after)
                && (!stays || text.is_some())
            {
                self.take_notes(id)?;
                self.buckets.get_mut(&from).and_then(|b| b.remove(id));
            }
            match was.before {
                Some(Placed { bucket, mut task }) => {
                    task.header = task.header.update_edited();
                    self.buckets
                        .get_mut(&bucket)
                        .ok_or(Error::TaskNotFound(id))?
                        .add(task);
                    self.tombstones.tasks.remove(&id);
                    if let Some(Some(text)) = text {
                        self.put_notes(id, text)?;
                    }
                }
                None => {
                    self.tombstones.tasks.insert(id, now);
                }
            }
        }
        // Notes that changed without their task.
        for (id, was) in notes {
            match was.before {
                Some(text) => self.put_notes(id, text)?,
                None => {
                    self.remove_md(id)?;
                }
            }
        }
        for id in ids {
            if let Ok(entry) = self.find(id)
                && entry.task.parent.is_some()
                && entry.parent().is_none()
            {
                self.task_mut(id)?.parent = None;
            }
        }

        for (id, was) in &buckets {
            if was.before.is_none() {
                self.buckets.remove(id);
                self.sealed.remove(id);
                self.unlocked.remove(id);
                self.tombstones.buckets.insert(*id, now);
            }
        }
        if let Some(was) = step.active
            && self.state.active == was.after
        {
            self.state.active = was.before;
        }
        if let Some(active) = self.state.active
            && !self.buckets.contains_key(&active)
            && !self.sealed.contains_key(&active)
        {
            self.state.active = None;
        }
        Ok(())
    }

    /// A task as it is now, with its bucket.
    fn placed(&self, id: Uuid) -> Option<Placed> {
        let entry = self.find(id).ok()?;
        Some(Placed {
            bucket: entry.bucket.header.id,
            task: entry.task.clone(),
        })
    }

    /// What a change did, in a few words.
    fn describe(&self, step: &Opened) -> String {
        let Changes {
            buckets,
            tasks,
            notes,
        } = &step.changes;
        if !step.removed.is_empty() {
            return "removed a private bucket".to_string();
        }
        if let Some(was) = buckets.values().next() {
            return match (&was.before, &was.after) {
                (Some(before), Some(after)) => {
                    format!("renamed bucket {} to {}", before.name, after.name)
                }
                (None, Some(after)) => format!("added bucket {}", after.name),
                (Some(before), None) if tasks.is_empty() => {
                    format!("removed bucket {}", before.name)
                }
                (Some(before), None) => {
                    format!("removed bucket {} and {}", before.name, count(tasks.len()))
                }
                (None, None) => "nothing".to_string(),
            };
        }

        // The edits first: finishing a repeating task also adds one.
        let pick = |before: bool, after: bool| -> Vec<&Was<Placed>> {
            tasks
                .values()
                .filter(|was| was.before.is_some() == before && was.after.is_some() == after)
                .collect()
        };
        let edited = pick(true, true);
        let removed = pick(true, false);
        let (group, verb) = if !edited.is_empty() {
            (edited, "changed")
        } else if !removed.is_empty() {
            (removed, "removed")
        } else {
            (pick(false, true), "added")
        };
        let alone: Vec<_> = group
            .iter()
            .filter(|was| {
                let task = was.before.as_ref().or(was.after.as_ref());
                let parent = task.and_then(|placed| placed.task.parent);
                !group.iter().any(|other| {
                    let other = other.before.as_ref().or(other.after.as_ref());
                    other.map(|placed| placed.task.header.id) == parent && parent.is_some()
                })
            })
            .collect();
        match alone[..] {
            [] => match (notes.keys().next(), &step.active) {
                (Some(id), _) => {
                    let title = self.find(*id).map(|e| e.task.description.clone());
                    format!("changed the notes of \"{}\"", title.unwrap_or_default())
                }
                (None, Some(_)) => "changed the active bucket".to_string(),
                (None, None) => "nothing".to_string(),
            },
            [was] => {
                let subtasks = match group.len() - 1 {
                    0 => String::new(),
                    n => format!(" and its {n} subtask(s)"),
                };
                let title = title(was);
                match (&was.before, &was.after) {
                    (Some(before), Some(after)) if before.bucket != after.bucket => {
                        let to = self.buckets.get(&after.bucket);
                        let to = to.map_or("another bucket", |bucket| bucket.name.as_str());
                        format!("moved \"{title}\"{subtasks} to {to}")
                    }
                    (Some(before), Some(after)) => {
                        let details = edits(&before.task, &after.task);
                        format!("changed \"{title}\"{subtasks} ({details})")
                    }
                    _ => format!("{verb} \"{title}\"{subtasks}"),
                }
            }
            _ => format!("{verb} {}", count(group.len())),
        }
    }
}

/// `status: todo → done; due: — → Fri 2026-10-16`.
fn edits(before: &Task, after: &Task) -> String {
    let fields = after.fields();
    let keys: Vec<&str> = fields
        .iter()
        .filter(|field| Field::is_editable(field))
        .map(|field| field.key)
        .collect();
    let changes: Vec<String> = after
        .changes_from(before, &keys)
        .iter()
        // Finishing a task hands its repeat to the next one.
        .filter(|change| !(change.key == "repeat" && after.is_done()))
        .map(|change| match change.key {
            // Long texts, which may span lines.
            "ctx" | "description" => change.label.to_lowercase(),
            _ => change.to_string(),
        })
        .collect();
    match changes.is_empty() {
        true => "notes".to_string(),
        false => changes.join("; "),
    }
}

fn title(was: &Was<Placed>) -> String {
    let placed = was.before.as_ref().or(was.after.as_ref());
    placed.map_or(String::new(), |placed| placed.task.description.clone())
}

fn count(tasks: usize) -> String {
    match tasks {
        1 => "1 task".to_string(),
        n => format!("{n} tasks"),
    }
}

/// Where the history is kept. The name matters: stores that were set up for
/// syncing keep `*.bak` files on the device, and this must never be synced.
fn history_path(dir: &Path) -> PathBuf {
    dir.join("undo.bak")
}

/// The changes that can still be undone, oldest first. A history that can't
/// be read counts as empty.
fn read(dir: &Path) -> Vec<Step> {
    let cutoff = Timestamp::now()
        .checked_sub(UNDO_RETENTION)
        .unwrap_or(Timestamp::MIN);
    fs::read_to_string(history_path(dir))
        .ok()
        .and_then(|text| serde_json::from_str::<History>(&text).ok())
        .filter(|history| history.version == VERSION)
        .map(|history| history.steps)
        .unwrap_or_default()
        .into_iter()
        .filter(|step| step.at >= cutoff)
        .collect()
}

/// Drops step `undone` from the history and adds `step`. Call it with the
/// store locked.
pub(super) fn record(dir: &Path, undone: Option<Uuid>, step: Option<Step>) -> Result<()> {
    let mut steps = read(dir);
    steps.retain(|step| Some(step.id) != undone);
    steps.extend(step);
    let excess = steps.len().saturating_sub(UNDO_STEPS);
    steps.drain(..excess);

    let path = history_path(dir);
    let history = History {
        version: VERSION,
        steps,
    };
    let text = serde_json::to_string(&history).map_err(|source| Error::Json {
        path: path.clone(),
        source,
    })?;
    let tmp = dir.join("undo.tmp");
    fs::write(&tmp, text)
        .and_then(|()| fs::rename(&tmp, &path))
        .map_err(|source| Error::Io { path, source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::privacy::tests::cheap_kdf;
    use crate::store::test_util::TempDir;

    /// A store with buckets `home` (active) and `work`.
    fn store(dir: &TempDir) -> Store {
        let mut store = Store::open(&dir.0).unwrap();
        store.add_bucket("home").unwrap();
        store.add_bucket("work").unwrap();
        store.save().unwrap();
        store
    }

    fn add(store: &mut Store, bucket: &str, description: &str) -> Uuid {
        let id = store
            .add_task(Some(bucket), Task::new(description))
            .unwrap();
        store.save().unwrap();
        id
    }

    fn last(store: &Store) -> String {
        store.last_change().unwrap().unwrap().summary
    }

    #[test]
    fn changes_are_undone_one_by_one_back_to_the_start() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        let id = add(&mut store, "home", "Buy milk");
        store.edit_task(id, &[("priority", "high")]).unwrap();
        store.save().unwrap();
        store.save().unwrap(); // changes nothing, so isn't a step
        store.move_task(id, "work").unwrap();
        store.save().unwrap();
        store.remove_task(id).unwrap();
        store.save().unwrap();

        // Another process can undo it.
        let mut store = Store::open(&dir.0).unwrap();
        assert_eq!(last(&store), "removed \"Buy milk\"");
        assert_eq!(store.undo(None).unwrap(), "removed \"Buy milk\"");
        assert_eq!(store.find(id).unwrap().bucket.name, "work");
        assert!(!store.tombstones.tasks.contains_key(&id));
        assert_eq!(store.undo(None).unwrap(), "moved \"Buy milk\" to work");
        assert_eq!(store.find(id).unwrap().bucket.name, "home");
        assert_eq!(
            store.undo(None).unwrap(),
            "changed \"Buy milk\" (priority: low → high)"
        );
        assert_eq!(store.undo(None).unwrap(), "added \"Buy milk\"");
        assert!(store.tombstones.tasks.contains_key(&id));
        assert_eq!(Store::open(&dir.0).unwrap().entries().count(), 0);
        assert_eq!(store.undo(None).unwrap(), "added bucket home");
        assert!(matches!(store.undo(None), Err(Error::NothingToUndo)));
        assert_eq!(store.buckets().count(), 0);
    }

    #[test]
    fn a_removed_bucket_comes_back_with_its_subtasks_and_notes() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        let paint = add(&mut store, "home", "Paint");
        let buy = store.add_subtask(paint, Task::new("Buy paint")).unwrap();
        store.write_notes(buy, "blue").unwrap();
        store.save().unwrap();
        store.remove_bucket("home", true).unwrap();
        store.save().unwrap();
        assert!(store.active_bucket().is_none());

        assert_eq!(store.undo(None).unwrap(), "removed bucket home and 2 tasks");
        assert_eq!(store.active_bucket().unwrap().name, "home");
        let entry = store.find(buy).unwrap();
        assert_eq!(entry.parent().unwrap().header.id, paint);
        assert_eq!(store.read_notes(buy).unwrap().as_deref(), Some("blue"));

        store.remove_task(paint).unwrap();
        store.save().unwrap();
        assert_eq!(last(&store), "removed \"Paint\" and its 1 subtask(s)");
    }

    #[test]
    fn what_was_changed_since_is_left_alone() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        let id = add(&mut store, "home", "Buy milk");
        store.edit_task(id, &[("priority", "high")]).unwrap();
        store.save().unwrap();

        // Say, by a sync, which doesn't add to the history.
        store.edit_task(id, &[("description", "Buy oats")]).unwrap();
        store.write(Record::Nothing).unwrap();
        assert!(matches!(store.undo(None), Err(Error::ChangedSince(_))));
        assert_eq!(store.find(id).unwrap().task.description, "Buy oats");

        // Nor are notes written since lost with their task.
        let id = add(&mut store, "home", "Fix the sink");
        let (path, _) = store.attach_md(id).unwrap();
        store.save().unwrap();
        fs::write(&path, "a long story").unwrap();
        assert!(store.undo(None).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "a long story");
    }

    #[test]
    fn only_the_expected_change_is_undone() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        add(&mut store, "home", "a");
        let expected = store.last_change_id();
        add(&mut store, "home", "b");
        assert!(matches!(store.undo(expected), Err(Error::UndoOutdated)));
        assert_eq!(store.entries().count(), 2);
    }

    #[test]
    fn pruning_when_kru_starts_is_not_a_change() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        let mut old = Task::new("old");
        old.set_status(crate::task::Status::Done);
        old.time_completed = Some(Timestamp::now() - SignedDuration::from_hours(8 * 24));
        store.add_task(None, old).unwrap();
        store.save().unwrap();
        let store = Store::open(&dir.0).unwrap();
        assert_eq!(store.entries().count(), 0);
        assert_eq!(
            store.last_change().unwrap().unwrap().summary,
            "added \"old\""
        );
    }

    #[test]
    fn private_changes_stay_encrypted_and_need_unlocking() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        store.add_bucket("diary").unwrap();
        store.make_private_with("diary", "pw", cheap_kdf()).unwrap();
        store.save().unwrap();
        let id = add(&mut store, "diary", "a secret");
        store.write_notes(id, "the whole story").unwrap();
        store.save().unwrap();
        store.remove_task(id).unwrap();
        store.save().unwrap();
        let history = fs::read_to_string(history_path(&dir.0)).unwrap();
        assert!(!history.contains("secret") && !history.contains("diary"));

        let mut locked = Store::open(&dir.0).unwrap();
        assert!(matches!(locked.last_change(), Err(Error::UndoLocked)));
        assert!(matches!(locked.undo(None), Err(Error::UndoLocked)));
        locked.unlock("pw").unwrap();
        assert_eq!(locked.undo(None).unwrap(), "removed \"a secret\"");
        let notes = locked.read_notes(id).unwrap();
        assert_eq!(notes.as_deref(), Some("the whole story"));

        // Moved out of the private bucket and back, notes included.
        locked.move_task(id, "home").unwrap();
        locked.save().unwrap();
        assert_eq!(locked.undo(None).unwrap(), "moved \"a secret\" to home");
        assert_eq!(locked.find(id).unwrap().bucket.name, "diary");
        let notes = locked.read_notes(id).unwrap();
        assert_eq!(notes.as_deref(), Some("the whole story"));
        assert!(!dir.0.join(super::super::notes::notes_path(id)).exists());

        // A removed private bucket comes back locked.
        locked.remove_bucket("diary", true).unwrap();
        locked.save().unwrap();
        assert_eq!(locked.undo(None).unwrap(), "removed a private bucket");
        assert_eq!(locked.locked_count(), 1);
        locked.unlock("pw").unwrap();
        assert!(locked.find(id).is_ok());
    }

    #[test]
    fn hiding_tasks_clears_the_history() {
        let dir = TempDir::new();
        let mut store = store(&dir);
        store.add_bucket("diary").unwrap();
        store.make_private_with("diary", "pw", cheap_kdf()).unwrap();
        let id = add(&mut store, "home", "a secret");
        assert!(store.last_change().unwrap().is_some());
        store.move_task(id, "diary").unwrap();
        store.save().unwrap();
        assert!(!history_path(&dir.0).exists());

        add(&mut store, "work", "another secret");
        store.make_private_with("work", "pw", cheap_kdf()).unwrap();
        store.save().unwrap();
        assert!(!history_path(&dir.0).exists());
    }
}
