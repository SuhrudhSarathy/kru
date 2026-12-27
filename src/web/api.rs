//! What the page can see and do: [`state`] describes the store as JSON, and
//! [`apply`] performs one [`Op`]. Every change goes through the same
//! [`kru::Store`] methods as the CLI and the TUI.
//!
//! Tasks are described by their fields ([`kru::task::Task::fields`]), so a
//! new field shows up on the page without changes.

use std::collections::BTreeMap;

use jiff::{Timestamp, Zoned};
use kru::quick::Quick;
use kru::task::{Editing, Field, Task, Tone, Value as FieldValue};
use kru::utils::due::{self, Snooze};
use kru::{Entry, Error, Result, Store};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Something the page asks for. Buckets and tasks are named by id, since
/// names and numbers may have changed since the page was drawn.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    AddTask {
        bucket: Uuid,
        /// As typed: a quick-add line (see [`kru::quick`]).
        description: String,
        /// Other fields to set, as typed: `{"due": "today"}`. What the line
        /// says itself goes first.
        #[serde(default)]
        edits: BTreeMap<String, String>,
    },
    AddSubtask {
        parent: Uuid,
        description: String,
        #[serde(default)]
        edits: BTreeMap<String, String>,
    },
    EditTasks {
        ids: Vec<Uuid>,
        edits: BTreeMap<String, String>,
    },
    SnoozeTasks {
        ids: Vec<Uuid>,
        /// To next Monday instead of tomorrow.
        #[serde(default)]
        next_week: bool,
    },
    /// Undoes this change, if it is still the last one.
    Undo {
        change: Uuid,
    },
    MoveTasks {
        ids: Vec<Uuid>,
        bucket: Uuid,
    },
    RemoveTasks {
        ids: Vec<Uuid>,
    },
    WriteNotes {
        id: Uuid,
        text: String,
        /// The notes as the page last read them, so that newer ones aren't
        /// overwritten.
        was: Option<String>,
    },
    AddBucket {
        name: String,
    },
    RenameBucket {
        bucket: Uuid,
        name: String,
    },
    RemoveBucket {
        bucket: Uuid,
    },
    UseBucket {
        bucket: Uuid,
    },
}

/// Performs `op`, saves, and returns a message for the user. If it fails,
/// `store` may hold a half-made change: refresh it before using it again.
pub fn apply(store: &mut Store, op: Op) -> std::result::Result<String, String> {
    if let Op::WriteNotes { id, was, .. } = &op
        && store.read_notes(*id).map_err(|err| err.to_string())? != *was
    {
        return Err(
            "These notes were changed somewhere else meanwhile. Copy your text, then reopen them."
                .into(),
        );
    }
    change(store, op)
        .and_then(|message| store.save().map(|()| message))
        .map_err(|err| err.to_string())
}

fn change(store: &mut Store, op: Op) -> Result<String> {
    Ok(match op {
        Op::AddTask {
            bucket,
            description,
            edits,
        } => {
            let quick = store.quick(&description);
            let bucket = match &quick.bucket {
                Some(name) => name.clone(),
                None => bucket_name(store, bucket)?,
            };
            let task = new_task(&quick, &edits)?;
            store.add_task(Some(&bucket), task)?;
            format!("Added task to {bucket}{}", also_set(&quick))
        }
        Op::AddSubtask {
            parent,
            description,
            edits,
        } => {
            let quick = store.quick_subtask(&description);
            store.add_subtask(parent, new_task(&quick, &edits)?)?;
            let num = store.find(parent)?.num;
            format!("Added subtask to #{num}{}", also_set(&quick))
        }
        Op::EditTasks { ids, edits } => {
            let edits = Vec::from_iter(edits);
            let mut changes = Vec::new();
            for id in &ids {
                changes.extend(store.edit_task(*id, &edits)?);
            }
            let mut next = String::new();
            for (_, id) in store.take_repeated() {
                let due = store.find(id)?.task.due.map(due::format);
                next.push_str(&format!("; next one due {}", due.unwrap_or_default()));
            }
            let message = match (&ids[..], &changes[..]) {
                (_, []) => "Nothing changed".to_string(),
                ([id], _) => {
                    let num = store.find(*id)?.num;
                    let changes: Vec<_> = changes.iter().map(ToString::to_string).collect();
                    format!("#{num}: {}", changes.join("; "))
                }
                _ => format!("Updated {} tasks", ids.len()),
            };
            message + &next
        }
        Op::SnoozeTasks { ids, next_week } => {
            let to = if next_week {
                Snooze::NextWeek
            } else {
                Snooze::Tomorrow
            };
            for id in &ids {
                store.snooze_task(*id, to)?;
            }
            match ids[..] {
                [id] => {
                    let entry = store.find(id)?;
                    let due = entry.task.due.map(due::format).unwrap_or_default();
                    format!("#{} is now due {due}", entry.num)
                }
                _ => format!("Snoozed {}", count(ids.len())),
            }
        }
        Op::Undo { change } => format!("Undid: {}", store.undo(Some(change))?),
        Op::MoveTasks { ids, bucket } => {
            let bucket = bucket_name(store, bucket)?;
            for id in &ids {
                store.move_task(*id, &bucket)?;
            }
            format!("Moved {} to {bucket}", count(ids.len()))
        }
        Op::RemoveTasks { ids } => {
            format!("Removed {}", count(store.remove_tasks(&ids)?))
        }
        Op::WriteNotes { id, text, .. } => {
            store.write_notes(id, &text)?;
            "Saved the notes".to_string()
        }
        Op::AddBucket { name } => format!("Added bucket {}", store.add_bucket(&name)?.name),
        Op::RenameBucket { bucket, name } => {
            let old = bucket_name(store, bucket)?;
            store.rename_bucket(&old, &name)?;
            format!("Renamed {old} to {}", bucket_name(store, bucket)?)
        }
        Op::RemoveBucket { bucket } => {
            let name = bucket_name(store, bucket)?;
            store.remove_bucket(&name, true)?;
            format!("Removed bucket {name}")
        }
        Op::UseBucket { bucket } => {
            let name = bucket_name(store, bucket)?;
            store.set_active_bucket(&name)?;
            format!("Active bucket is now {name}")
        }
    })
}

/// The task from a quick-add line, with `edits` where it doesn't say.
fn new_task(quick: &Quick, edits: &BTreeMap<String, String>) -> Result<Task> {
    let mut task = quick.task()?;
    for (key, input) in edits {
        if key != "due" || task.due.is_none() {
            task.set(key, input)?;
        }
    }
    Ok(task)
}

/// What a quick-add line set, for the message about it.
fn also_set(quick: &Quick) -> String {
    let quick = Quick {
        bucket: None,
        ..quick.clone()
    };
    match quick.summary() {
        summary if summary.is_empty() => summary,
        summary => format!(" · {summary}"),
    }
}

fn bucket_name(store: &Store, id: Uuid) -> Result<String> {
    store
        .buckets()
        .find(|bucket| bucket.header.id == id)
        .map(|bucket| bucket.name.clone())
        .ok_or_else(|| Error::BucketNotFound(id.to_string()))
}

fn count(tasks: usize) -> String {
    match tasks {
        1 => "1 task".to_string(),
        n => format!("{n} tasks"),
    }
}

/// Everything the page shows: the buckets, then the open tasks (most urgent
/// first) and the done ones (most recently completed first) of every bucket.
pub fn state(store: &Store) -> Value {
    let active = store.active_bucket().map(|bucket| bucket.header.id);
    let buckets: Vec<Value> = store
        .buckets()
        .map(|bucket| {
            let id = bucket.header.id;
            json!({
                "id": id,
                "name": bucket.name,
                "active": active == Some(id),
                "private": store.is_private(id),
                "open": bucket.open_count(),
                "total": bucket.len(),
            })
        })
        .collect();

    let (mut done, mut open): (Vec<Entry>, Vec<Entry>) =
        store.entries().partition(|entry| entry.task.is_done());
    open.sort_by(|a, b| a.task.cmp_urgency(b.task));
    done.sort_by_key(|entry| std::cmp::Reverse(entry.task.time_completed));

    let now = Timestamp::now();
    let end_of_day = due::end_of_day(&Zoned::now()).unwrap_or(now);
    let tasks = |entries: Vec<Entry>| -> Vec<Value> {
        entries.iter().map(|e| task(e, now, end_of_day)).collect()
    };
    // Not a change in a private bucket that is locked here.
    let undo = store.last_change().ok().flatten();
    json!({
        "undo": undo.map(|change| json!({ "id": change.id, "summary": change.summary })),
        "buckets": buckets,
        "locked": store.locked_count(),
        "open": tasks(open),
        "done": tasks(done),
    })
}

fn task(entry: &Entry, now: Timestamp, end_of_day: Timestamp) -> Value {
    let fields: Vec<Value> = entry.task.fields().iter().map(|f| field(f, now)).collect();
    json!({
        "id": entry.task.header.id,
        "num": entry.num,
        "bucket": entry.bucket.header.id,
        "parent": entry.parent().map(|parent| parent.header.id),
        "description": entry.task.description,
        "done": entry.task.is_done(),
        "today": entry.task.is_due_by(end_of_day),
        "notes": entry.task.mdpath.is_some(),
        "fields": fields,
    })
}

/// A field, with its value as shown in lists (`short`, which is also what
/// editing starts from) and in details (`long`).
fn field(field: &Field, now: Timestamp) -> Value {
    let (kind, options) = match &field.value {
        FieldValue::Text(_) => ("text", None),
        FieldValue::Time(_) => ("time", None),
        FieldValue::Choice { options, .. } => ("choice", Some(options)),
    };
    json!({
        "key": field.key,
        "label": field.label,
        "kind": kind,
        "options": options,
        "short": field.value.short(),
        "long": field.value.long(now),
        "tone": match field.tone {
            Tone::Neutral => "neutral",
            Tone::Muted => "muted",
            Tone::Info => "info",
            Tone::Progress => "progress",
            Tone::Warning => "warning",
            Tone::Danger => "danger",
            Tone::Success => "success",
        },
        "listed": field.in_list,
        "detailed": field.in_detail,
        "editable": field.editing != Editing::ReadOnly,
    })
}
