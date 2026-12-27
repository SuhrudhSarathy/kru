//! Changes waiting for the user to press `y`, and applying them.

use kru::utils::due;
use uuid::Uuid;

use super::{Action, App, Mode, Result};

/// A change waiting for the user to confirm it with `y`.
#[derive(Clone, Debug)]
pub struct Pending {
    pub question: String,
    op: Op,
}

/// The change itself, carrying the ids it was asked about so it applies to
/// the same task even if the selection moves.
#[derive(Clone, Debug)]
pub(super) enum Op {
    /// Set fields from `(key, input)` pairs (see [`kru::Store::edit_task`]);
    /// `close` closes the expanded view afterwards, saved or not.
    EditTask {
        id: Uuid,
        edits: Vec<(&'static str, String)>,
        close: bool,
    },
    MoveTask {
        id: Uuid,
        to: String,
    },
    RemoveTask {
        id: Uuid,
    },
    /// The same edit for every task in a multi-selection.
    EditTasks {
        ids: Vec<Uuid>,
        edits: Vec<(&'static str, String)>,
    },
    MoveTasks {
        ids: Vec<Uuid>,
        to: String,
    },
    RemoveTasks {
        ids: Vec<Uuid>,
    },
    RemoveBucket {
        name: String,
    },
    /// Undo this change (see [`kru::Store::undo`]).
    Undo {
        change: Uuid,
    },
    Quit,
}

impl App {
    /// Opens a confirmation for `op`.
    pub(super) fn confirm(&mut self, question: String, op: Op) {
        self.mode = Mode::Confirm(Pending { question, op });
    }

    /// Applies the pending change on `y`, drops it on `n`/Esc.
    pub(super) fn on_confirm(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Submit => {
                let Mode::Confirm(pending) = std::mem::replace(&mut self.mode, Mode::Normal) else {
                    return Ok(());
                };
                self.apply(pending.op)?;
            }
            Action::Cancel => {
                let mode = std::mem::replace(&mut self.mode, Mode::Normal);
                if let Mode::Confirm(Pending {
                    op: Op::EditTask { close: true, .. },
                    ..
                }) = mode
                {
                    self.expanded = None;
                }
                self.info("Cancelled");
            }
            _ => self.error("Press y to confirm or n to cancel"),
        }
        Ok(())
    }

    /// Performs a confirmed change through the store and saves.
    fn apply(&mut self, op: Op) -> Result<()> {
        match op {
            Op::Quit => {
                self.should_quit = true;
                Ok(())
            }
            Op::EditTask { id, edits, close } => {
                self.store.edit_task(id, &edits)?;
                if close {
                    self.expanded = None;
                }
                // The edit may have moved the task in the sorted list.
                self.select_task(id);
                let next = self.next_tasks()?;
                let num = self.store.find(id)?.num;
                self.commit(format!("Updated task #{num}{next}"))
            }
            Op::MoveTask { id, to } => {
                self.store.move_task(id, &to)?;
                self.commit(format!("Moved task to {to}"))
            }
            Op::RemoveTask { id } => {
                let task = self.store.remove_task(id)?;
                self.commit(format!("Removed \"{}\"", task.description))
            }
            Op::EditTasks { ids, edits } => {
                for id in &ids {
                    self.store.edit_task(*id, &edits)?;
                }
                self.anchor = None;
                let next = self.next_tasks()?;
                self.commit(format!("Updated {} tasks{next}", ids.len()))
            }
            Op::MoveTasks { ids, to } => {
                for id in &ids {
                    self.store.move_task(*id, &to)?;
                }
                self.anchor = None;
                self.commit(format!("Moved {} tasks to {to}", ids.len()))
            }
            Op::RemoveTasks { ids } => {
                let removed = self.store.remove_tasks(&ids)?;
                self.anchor = None;
                self.commit(format!("Removed {removed} tasks"))
            }
            Op::RemoveBucket { name } => {
                self.store.remove_bucket(&name, true)?;
                self.commit(format!("Removed bucket {name}"))
            }
            Op::Undo { change } => {
                let selected = self.selected_task().map(|e| e.task.header.id);
                let undone = self.store.undo(Some(change));
                self.anchor = None;
                self.clamp_selection();
                if let Some(id) = selected {
                    self.select_task(id);
                }
                self.info(format!("Undid: {}", undone?));
                Ok(())
            }
        }
    }

    /// Says when the tasks after repeating ones just finished are due.
    fn next_tasks(&mut self) -> Result<String> {
        let mut text = String::new();
        for (_, id) in self.store.take_repeated() {
            let task = self.store.find(id)?.task;
            let due = task.due.map(due::format).unwrap_or_default();
            text.push_str(&format!(" · next \"{}\" is due {due}", task.description));
        }
        Ok(text)
    }
}
