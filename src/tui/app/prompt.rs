//! Text prompts: typing into them and acting on the submitted text.

use kru::quick::Quick;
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
    /// Words to search every bucket for; the task panes follow along.
    Search,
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
            if *prompt == Prompt::Search {
                self.search = Some(buffer.text().to_string());
                (self.task_index, self.done_index) = (0, 0);
            }
            return Ok(());
        }
        match action {
            Action::Cancel => {
                if *prompt == Prompt::Search {
                    self.end_search();
                }
                self.mode = Mode::Normal;
            }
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
            Prompt::Search => {
                if text.trim().is_empty() {
                    self.end_search();
                } else if self.open_tasks().is_empty() && !self.done_tasks().is_empty() {
                    self.focus = Focus::Done;
                }
            }
            Prompt::AddTask => {
                if let Some(bucket) = self.selected_bucket().map(|b| b.name.clone()) {
                    let quick = self.store.quick(text);
                    let task = self.new_task(&quick)?;
                    let bucket = quick.bucket.unwrap_or(bucket);
                    let id = self.store.add_task(Some(&bucket), task)?;
                    self.focus = Focus::Tasks;
                    self.expanded = None;
                    // The new task may not match.
                    self.search = None;
                    self.select_task(id);
                    self.commit(format!("Added task to {bucket}"))?;
                }
            }
            Prompt::AddSubtask { parent } => {
                let task = self.new_task(&self.store.quick_subtask(text))?;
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

    /// The task that was typed. In the today view, new tasks are due today
    /// unless it says otherwise, so they show up there.
    fn new_task(&self, quick: &Quick) -> Result<Task> {
        let task = quick.task()?;
        Ok(match due::parse("today")? {
            Some(due) if self.today && task.due.is_none() => task.with_due(due),
            _ => task,
        })
    }

    /// What the text typed so far sets besides the description, while adding
    /// a task.
    pub fn quick_summary(&self) -> String {
        match &self.mode {
            Mode::Input {
                prompt: Prompt::AddTask,
                buffer,
            } => self.store.quick(buffer.text()).summary(),
            Mode::Input {
                prompt: Prompt::AddSubtask { .. },
                buffer,
            } => self.store.quick_subtask(buffer.text()).summary(),
            _ => String::new(),
        }
    }

    /// Starts typing a search, or goes on typing the current one.
    pub(super) fn start_search(&mut self) {
        self.anchor = None;
        self.expanded = None;
        self.today = false;
        self.focus = Focus::Tasks;
        let text = self.search.get_or_insert_default().clone();
        self.prompt(Prompt::Search, text);
    }

    /// Goes back to the selected bucket's tasks.
    pub(super) fn end_search(&mut self) {
        self.search = None;
        (self.task_index, self.done_index) = (0, 0);
    }
}
