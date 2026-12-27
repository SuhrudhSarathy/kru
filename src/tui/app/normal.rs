//! Actions while no prompt or confirmation is open: navigation, bucket
//! actions and task actions.

use super::confirm::Op;
use kru::utils::due;

use super::{Action, App, Focus, Prompt, Result};

impl App {
    /// Handles an action while no prompt or confirmation is open.
    pub(super) fn on_normal(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Quit => self.confirm("Quit kru?".to_string(), Op::Quit),
            Action::Sync => self.sync_requested = true,
            Action::Unlock if self.store.locked_count() == 0 => {
                self.error("No locked private buckets")
            }
            Action::Unlock => self.prompt(Prompt::Unlock, String::new()),
            Action::Search => self.start_search(),
            Action::Undo => match self.store.last_change()? {
                Some(change) => self.confirm(
                    format!("Undo the last change: {}?", change.summary),
                    Op::Undo { change: change.id },
                ),
                None => self.info("Nothing to undo"),
            },
            Action::ToggleToday => {
                self.anchor = None;
                self.search = None;
                self.today = !self.today;
                self.task_index = 0;
                self.set_focus(Focus::Tasks);
            }
            Action::Lock => {
                self.anchor = None;
                self.expanded = None;
                self.store.lock_all()?;
                self.clamp_selection();
                self.commit("Locked private buckets".to_string())?;
            }
            Action::Back => match self.expanded {
                Some(_) => self.expanded = None,
                None if self.anchor.take().is_some() => {}
                None if self.search.is_some() => self.end_search(),
                None => self.error("Invalid key: esc (press q to quit)"),
            },
            Action::Expand => {
                self.expanded = match self.expanded {
                    Some(_) => None,
                    None => Some(self.require_selected()?.0),
                };
            }
            Action::ExtendUp => self.extend(|i| i.saturating_sub(1))?,
            Action::ExtendDown => self.extend(|i| i + 1)?,
            Action::Up => {
                self.anchor = None;
                self.step(|i| i.saturating_sub(1))
            }
            Action::Down => {
                self.anchor = None;
                self.step(|i| i + 1)
            }
            Action::FocusBuckets => self.set_focus(Focus::Buckets),
            Action::FocusTasks => self.set_focus(Focus::Tasks),
            Action::FocusNext => self.cycle_focus(1),
            Action::FocusPrev => self.cycle_focus(Focus::ORDER.len() - 1),

            Action::Edit
            | Action::Add
            | Action::AddSubtask
            | Action::Remove
            | Action::ToggleDone
            | Action::CycleStatus
            | Action::CyclePriority
            | Action::EditDue
            | Action::Snooze(_)
            | Action::MoveTask
            | Action::OpenMd
                if self.has_multi_selection() =>
            {
                self.on_multi(action)?
            }

            Action::Add | Action::Edit | Action::Remove | Action::UseBucket
                if self.focus == Focus::Buckets =>
            {
                self.on_bucket(action)?
            }
            Action::UseBucket => self.error("u works in the buckets pane (press h)"),
            Action::Add
            | Action::AddSubtask
            | Action::Edit
            | Action::Remove
            | Action::ToggleDone
            | Action::CycleStatus
            | Action::CyclePriority
            | Action::EditDue
            | Action::Snooze(_)
            | Action::MoveTask
            | Action::OpenMd => self.on_task(action)?,

            Action::InvalidKey(key) => self.error(format!("`{key}` does nothing here")),
            Action::Input(_)
            | Action::Newline
            | Action::Backspace
            | Action::Move(_)
            | Action::Delete(_)
            | Action::Submit
            | Action::Cancel
            | Action::Left
            | Action::Right => {}
        }
        Ok(())
    }

    /// Moves the selection in the focused pane; the expanded view follows.
    fn step(&mut self, step: impl Fn(usize) -> usize) {
        match self.focus {
            // Picking a bucket shows its tasks, leaving the today view or a
            // search.
            Focus::Buckets => {
                self.bucket_index = step(self.bucket_index);
                self.task_index = 0;
                self.today = false;
                self.search = None;
            }
            Focus::Tasks => self.task_index = step(self.task_index),
            Focus::Done => self.done_index = step(self.done_index),
        }
        if self.expanded.is_some() {
            self.clamp_selection();
            self.expanded = self.selected_task().map(|e| e.task.header.id);
        }
    }

    /// Focuses a pane, closing the expanded view.
    fn set_focus(&mut self, focus: Focus) {
        self.anchor = None;
        self.focus = focus;
        self.expanded = None;
    }

    /// Moves focus `by` panes forward, wrapping around.
    fn cycle_focus(&mut self, by: usize) {
        let i = Focus::ORDER.iter().position(|&f| f == self.focus).unwrap();
        self.set_focus(Focus::ORDER[(i + by) % Focus::ORDER.len()]);
    }

    /// Add, rename, remove or activate the selected bucket.
    fn on_bucket(&mut self, action: Action) -> Result<()> {
        if action == Action::Add {
            self.prompt(Prompt::AddBucket, String::new());
            return Ok(());
        }
        let Some(bucket) = self.selected_bucket() else {
            return Ok(());
        };
        let name = bucket.name.clone();
        match action {
            Action::Edit => self.prompt(Prompt::RenameBucket, name),
            Action::Remove => {
                let question = format!("Remove bucket {name} and its {} task(s)?", bucket.len());
                self.confirm(question, Op::RemoveBucket { name });
            }
            Action::UseBucket => {
                self.store.set_active_bucket(&name)?;
                self.commit(format!("Active bucket is now {name}"))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Actions on the target task (or adding one to the selected bucket).
    /// Field changes go through the generic editor in `edit`; the keys
    /// below are shortcuts to particular fields.
    fn on_task(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Add if self.selected_bucket().is_none() => {
                self.error("Create a bucket first: press h, then a")
            }
            Action::Add => self.prompt(Prompt::AddTask, String::new()),
            Action::AddSubtask => {
                let parent = self.require_parent()?;
                self.prompt(Prompt::AddSubtask { parent }, String::new());
            }
            Action::Edit => self.open_editor(None, false)?,
            Action::EditDue => self.open_editor(Some("due"), true)?,
            Action::CycleStatus => self.open_editor(Some("status"), false)?,
            Action::CyclePriority => self.cycle_field("priority")?,
            Action::Snooze(to) => {
                let (id, label) = self.require_selected()?;
                self.store.snooze_task(id, to)?;
                self.select_task(id);
                let due = self.store.find(id)?.task.due.map(due::format);
                self.commit(format!(
                    "{label} is now due {} (U to undo)",
                    due.unwrap_or_default()
                ))?;
            }
            Action::ToggleDone => {
                let to = if self.require_task()?.is_done() {
                    "todo"
                } else {
                    "done"
                };
                self.request_edit("status", to)?;
            }
            Action::MoveTask => {
                self.require_task()?;
                self.prompt(Prompt::MoveTask, String::new());
            }
            Action::OpenMd => {
                let (id, _) = self.require_selected()?;
                self.open_file = Some(self.store.begin_notes(id)?);
                self.store.save()?;
            }
            Action::Remove => {
                let (id, label) = self.require_selected()?;
                let subtasks = match self.store.find(id)?.subtasks().count() {
                    0 => String::new(),
                    n => format!(" and its {n} subtask(s)"),
                };
                self.confirm(format!("Remove {label}{subtasks}?"), Op::RemoveTask { id });
            }
            _ => {}
        }
        Ok(())
    }
}
