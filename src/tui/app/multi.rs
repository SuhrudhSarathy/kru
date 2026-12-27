//! Selecting several tasks with Shift+movement, and acting on all of them.
//!
//! The first Shift+move anchors the selection on the highlighted task; the
//! selection is every task between the anchor and the highlighted one.
//! Plain movement, Esc, changing pane or finishing an action clears it.

use std::ops::RangeInclusive;

use kru::utils::due::Snooze;
use uuid::Uuid;

use super::confirm::Op;
use super::edit::next_option;
use super::{Action, App, Focus, Prompt, Result, UiError};

impl App {
    /// The highlighted index in the focused task pane.
    fn cursor_index(&self) -> usize {
        match self.focus {
            Focus::Done => self.done_index,
            _ => self.task_index,
        }
    }

    /// Positions of the selected tasks in the focused pane, if a Shift
    /// selection is active.
    pub fn selection(&self) -> Option<RangeInclusive<usize>> {
        let anchor = self.anchor?;
        let cursor = self.cursor_index();
        Some(anchor.min(cursor)..=anchor.max(cursor))
    }

    /// Whether a Shift selection is on screen.
    pub fn has_selection(&self) -> bool {
        self.has_multi_selection()
    }

    /// Whether a Shift selection is active (and not shown in the expanded
    /// view, where actions are for the one task).
    pub(super) fn has_multi_selection(&self) -> bool {
        self.selection().is_some() && self.expanded.is_none() && self.focus != Focus::Buckets
    }

    /// Shift+movement: starts or extends the selection, moving the cursor.
    pub(super) fn extend(&mut self, step: impl Fn(usize) -> usize) -> Result<()> {
        if self.focus == Focus::Buckets {
            return Err(UiError("Select tasks in a task pane: press l".to_string()));
        }
        if self.expanded.is_some() {
            return Err(UiError(
                "Close the expanded view first: press x".to_string(),
            ));
        }
        let at = self.cursor_index();
        self.anchor.get_or_insert(at);
        let last = match self.focus {
            Focus::Done => self.done_tasks().len(),
            _ => self.open_tasks().len(),
        }
        .saturating_sub(1);
        let to = step(at).min(last);
        match self.focus {
            Focus::Done => self.done_index = to,
            _ => self.task_index = to,
        }
        Ok(())
    }

    /// Ids and short labels of the selected tasks.
    fn selected_ids(&self) -> Vec<Uuid> {
        let Some(range) = self.selection() else {
            return Vec::new();
        };
        let entries = match self.focus {
            Focus::Done => self.done_tasks(),
            _ => self.open_tasks(),
        };
        entries
            .into_iter()
            .enumerate()
            .filter(|(i, _)| range.contains(i))
            .map(|(_, e)| e.task.header.id)
            .collect()
    }

    /// Asks to move the selected tasks to bucket `to`.
    pub(super) fn confirm_move_selected(&mut self, to: String) {
        let ids = self.selected_ids();
        self.confirm(
            format!("Move {} tasks to {to}?", ids.len()),
            Op::MoveTasks { ids, to },
        );
    }

    /// Task actions while several tasks are selected.
    pub(super) fn on_multi(&mut self, action: Action) -> Result<()> {
        let ids = self.selected_ids();
        let n = ids.len();
        let tasks: Vec<_> = ids
            .iter()
            .filter_map(|id| self.store.find(*id).ok())
            .collect();
        match action {
            Action::ToggleDone => {
                let to = if tasks.iter().all(|e| e.task.is_done()) {
                    "todo"
                } else {
                    "done"
                };
                let verb = if to == "done" { "Mark done" } else { "Reopen" };
                let edits = vec![("status", to.to_string())];
                self.confirm(format!("{verb} {n} tasks?"), Op::EditTasks { ids, edits });
            }
            Action::CyclePriority => {
                let first = tasks
                    .first()
                    .ok_or_else(|| UiError("No tasks".to_string()))?;
                let field = first
                    .task
                    .fields()
                    .into_iter()
                    .find(|f| f.key == "priority")
                    .ok_or_else(|| kru::Error::UnknownField("priority".to_string()))?;
                let next = next_option(&field, 1)?;
                let edits = vec![("priority", next.clone())];
                self.confirm(
                    format!("Set priority of {n} tasks to {next}?"),
                    Op::EditTasks { ids, edits },
                );
            }
            // Like one task, without asking.
            Action::Snooze(to) => {
                for id in &ids {
                    self.store.snooze_task(*id, to)?;
                }
                self.anchor = None;
                let to = match to {
                    Snooze::Tomorrow => "tomorrow",
                    Snooze::NextWeek => "next week",
                };
                self.commit(format!("Snoozed {n} tasks to {to} (U to undo)"))?;
            }
            Action::MoveTask => self.prompt(Prompt::MoveTask, String::new()),
            Action::Remove => self.confirm(format!("Remove {n} tasks?"), Op::RemoveTasks { ids }),
            _ => {
                return Err(UiError(
                    "That works on one task at a time: press esc to clear the selection"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }
}
