//! Text prompts: typing into them and acting on the submitted text.

use kru::task::Task;
use kru::utils::due;
use uuid::Uuid;

use super::confirm::Op;
use super::text::TextInput;
use super::{Action, App, Focus, Mode, Result};

/// What a text prompt is asking for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prompt {
    AddBucket,
    RenameBucket,
    AddTask,
    AddSubtask {
        parent: Uuid,
    },
    MoveTask,
    /// The password of private buckets; typed characters aren't shown.
    Unlock,
}

impl App {
    /// Opens a text prompt, pre-filled with `buffer`.
    pub(super) fn prompt(&mut self, prompt: Prompt, buffer: String) {
        self.mode = Mode::Input {
            prompt,
            buffer: TextInput::new(buffer),
        };
    }

    /// Handles typing in a prompt; Enter submits, Esc cancels.
    pub(super) fn on_input(&mut self, action: Action) -> Result<()> {
        let Mode::Input { prompt, buffer } = &mut self.mode else {
            return Ok(());
        };
        if buffer.apply(&action) {
            return Ok(());
        }
        match action {
            Action::Cancel => self.mode = Mode::Normal,
            Action::Submit => {
                let (prompt, text) = (*prompt, buffer.text().to_string());
                self.mode = Mode::Normal;
                if let Err(err) = self.submit(prompt, &text) {
                    // Keep the prompt open so the input can be fixed.
                    self.mode = Mode::Input {
                        prompt,
                        buffer: TextInput::new(text),
                    };
                    return Err(err);
                }
            }
            Action::Newline => {
                self.error("Line breaks only work in a task's context: press e to edit it")
            }
            Action::InvalidKey(key) => self.error(format!("`{key}` can't be used while typing")),
            _ => {}
        }
        Ok(())
    }

    /// Acts on submitted prompt text. Bucket changes and new tasks apply
    /// immediately; moving a task asks first.
    fn submit(&mut self, prompt: Prompt, text: &str) -> Result<()> {
        match prompt {
            Prompt::AddBucket => {
                let bucket = self.store.add_bucket(text)?;
                let (id, name) = (bucket.header.id, bucket.name.clone());
                self.select_bucket(id);
                self.commit(format!("Added bucket {name}"))?;
            }
            Prompt::RenameBucket => {
                if let Some(bucket) = self.selected_bucket().map(|b| b.name.clone()) {
                    self.store.rename_bucket(&bucket, text)?;
                    self.commit(format!("Renamed {bucket} to {}", text.trim()))?;
                }
            }
            Prompt::AddTask => {
                if let Some(bucket) = self.selected_bucket().map(|b| b.name.clone()) {
                    let task = self.new_task(text)?;
                    let id = self.store.add_task(Some(&bucket), task)?;
                    self.focus = Focus::Tasks;
                    self.expanded = None;
                    self.select_task(id);
                    self.commit(format!("Added task to {bucket}"))?;
                }
            }
            Prompt::AddSubtask { parent } => {
                let task = self.new_task(text)?;
                let id = self.store.add_subtask(parent, task)?;
                self.focus = Focus::Tasks;
                // An expanded parent stays open and shows its new subtask.
                self.select_task(self.expanded.unwrap_or(id));
                let parent = self.store.find(parent)?.task.description.clone();
                self.commit(format!("Added subtask to \"{parent}\""))?;
            }
            Prompt::Unlock => {
                let opened = self.store.unlock(text)?;
                self.clamp_selection();
                self.info(format!(
                    "Unlocked {opened} private bucket(s); L locks them again"
                ));
            }
            Prompt::MoveTask if self.has_multi_selection() => {
                let to = self.store.bucket(text)?.name.clone();
                self.confirm_move_selected(to);
            }
            Prompt::MoveTask => {
                let (id, label) = self.require_selected()?;
                let to = self.store.bucket(text)?.name.clone();
                let entry = self.store.find(id)?;
                let alone = if entry.parent().is_some() && entry.bucket.name != to {
                    " It will no longer be a subtask."
                } else {
                    ""
                };
                self.confirm(
                    format!("Move {label} to {to}?{alone}"),
                    Op::MoveTask { id, to },
                );
            }
        }
        Ok(())
    }

    /// A task described by `text`. In the today view, new tasks are due
    /// today so they show up there.
    fn new_task(&self, text: &str) -> Result<Task> {
        let task = Task::new(text.trim());
        Ok(match due::parse("today")? {
            Some(due) if self.today => task.with_due(due),
            _ => task,
        })
    }
}
