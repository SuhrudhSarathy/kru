//! TUI state and its update logic. No ratatui types in here, so it can be
//! tested without a terminal.
//!
//! - `app.rs`: the state types, [`App::update`] and footer messages
//! - `select`: which bucket and task are selected or expanded
//! - `normal`: actions while no prompt or confirmation is open
//! - `multi`: Shift+movement selecting several tasks, and acting on them
//! - `edit`: editing a task's fields in the expanded view
//! - `prompt`: text prompts and what their input does
//! - `text`: the text field behind prompts and typing into a task's field
//! - `confirm`: changes waiting for `y`, and applying them

mod confirm;
mod edit;
mod multi;
mod normal;
mod prompt;
mod select;
mod text;

use kru::Store;
use kru::store::NotesEdit;
use kru::utils::due::Snooze;
use uuid::Uuid;

pub use confirm::Pending;
pub use edit::Editor;
pub use prompt::Prompt;
pub use text::{Motion, TextInput};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Buckets,
    Tasks,
    Done,
}

impl Focus {
    const ORDER: [Focus; 3] = [Focus::Buckets, Focus::Tasks, Focus::Done];
}

#[derive(Debug)]
pub enum Mode {
    Normal,
    Input {
        prompt: Prompt,
        buffer: TextInput,
    },
    /// Editing a task in the expanded view.
    Edit(Editor),
    Confirm(Pending),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Action {
    Quit,
    /// Esc: closes the expanded view, otherwise an invalid key.
    Back,
    /// Opens or closes the expanded view of the selected task.
    Expand,
    Up,
    Down,
    /// Shift+Up: extends the multi-selection one task up.
    ExtendUp,
    /// Shift+Down: extends the multi-selection one task down.
    ExtendDown,
    /// Previous option, while editing.
    Left,
    /// Next option, while editing.
    Right,
    FocusBuckets,
    FocusTasks,
    FocusNext,
    FocusPrev,
    Add,
    /// Adds a subtask to the task, or another one next to a subtask.
    AddSubtask,
    Edit,
    Remove,
    UseBucket,
    ToggleDone,
    CycleStatus,
    CyclePriority,
    EditDue,
    /// Push the due date to tomorrow or next week.
    Snooze(Snooze),
    MoveTask,
    /// Open the task's markdown file in the editor, creating it if needed.
    OpenMd,
    /// Sync with the other devices now.
    Sync,
    /// Ask for the password and unlock private buckets.
    Unlock,
    /// Lock private buckets again.
    Lock,
    /// Switch the tasks pane between the selected bucket and the today view.
    ToggleToday,
    /// Search the tasks of every bucket.
    Search,
    /// Undo the last change, after asking.
    Undo,
    Input(char),
    /// Alt+Enter or Ctrl+J while typing: a line break, in text fields.
    Newline,
    Backspace,
    /// Moves the cursor while typing.
    Move(Motion),
    /// Deletes up to where the motion would move the cursor, while typing.
    Delete(Motion),
    Submit,
    Cancel,
    InvalidKey(String),
}

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

pub struct App {
    pub store: Store,
    pub focus: Focus,
    pub bucket_index: usize,
    pub task_index: usize,
    pub done_index: usize,
    /// Where a Shift+movement selection started, in the focused task pane;
    /// the selection is every task between it and the highlighted one.
    pub anchor: Option<usize>,
    /// The tasks pane shows open tasks due today or earlier, from every
    /// (unlocked) bucket, instead of the selected bucket's.
    pub today: bool,
    /// The task panes show only tasks matching this, from every (unlocked)
    /// bucket.
    pub search: Option<String>,
    pub mode: Mode,
    /// The task shown in the expanded view, if open.
    pub expanded: Option<Uuid>,
    /// A file to open in the editor; the event loop takes it, suspends the
    /// TUI while the editor runs, then calls [`App::editor_closed`].
    pub open_file: Option<NotesEdit>,
    /// Set by the sync key; the event loop syncs, then reloads the store.
    pub sync_requested: bool,
    pub message: Option<Message>,
    pub should_quit: bool,
}

impl App {
    /// Starts with the active bucket selected.
    pub fn new(store: Store) -> App {
        let active = store.active_bucket().map(|b| b.header.id);
        let bucket_index = store
            .buckets()
            .position(|b| Some(b.header.id) == active)
            .unwrap_or(0);
        let focus = match store.buckets().next() {
            Some(_) => Focus::Tasks,
            None => Focus::Buckets,
        };
        App {
            store,
            focus,
            bucket_index,
            task_index: 0,
            done_index: 0,
            anchor: None,
            today: false,
            search: None,
            mode: Mode::Normal,
            expanded: None,
            open_file: None,
            sync_requested: false,
            message: None,
            should_quit: false,
        }
    }

    /// Handles one action and shows any resulting error in the footer.
    pub fn update(&mut self, action: Action) {
        if !matches!(action, Action::Input(_) | Action::Backspace) {
            self.message = None;
        }
        let result = match self.mode {
            Mode::Normal => self.on_normal(action),
            Mode::Input { .. } => self.on_input(action),
            Mode::Edit(_) => self.on_edit(action),
            Mode::Confirm(_) => self.on_confirm(action),
        };
        if let Err(UiError(err)) = result {
            self.error(err);
        }
        self.clamp_selection();
    }

    /// Shows a message in the footer.
    pub fn notify(&mut self, text: impl Into<String>, is_error: bool) {
        if is_error {
            self.error(text);
        } else {
            self.info(text);
        }
    }

    /// Re-reads the store from disk (after a sync brought in changes),
    /// keeping the selection as close as possible.
    pub fn reload(&mut self) {
        match Store::open(self.store.dir()) {
            Ok(store) => {
                self.store = store;
                self.clamp_selection();
            }
            Err(err) => self.error(format!("Couldn't reload after syncing: {err}")),
        }
    }

    /// Takes back notes opened for the editor (re-encrypting private ones
    /// and deleting their temporary copy) and reports how it went.
    pub fn editor_closed(&mut self, edit: NotesEdit, result: std::result::Result<(), String>) {
        let ended = self.store.end_notes(edit).and_then(|()| self.store.save());
        match (result, ended) {
            (Err(err), _) => self.error(err),
            (Ok(()), Err(err)) => self.error(format!("Couldn't save the notes: {err}")),
            (Ok(()), Ok(())) => self.info("Closed the notes"),
        }
    }

    /// Saves the store and shows `message` on success.
    fn commit(&mut self, message: String) -> Result<()> {
        self.store.save()?;
        self.info(message);
        Ok(())
    }

    /// Shows a success message in the footer.
    fn info(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            is_error: false,
        });
    }

    /// Shows an error message in the footer.
    fn error(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            is_error: true,
        });
    }
}

/// An error shown in the footer. Library errors convert into it, so
/// handlers can use `?` on [`Store`] calls.
struct UiError(String);

impl From<kru::Error> for UiError {
    fn from(err: kru::Error) -> UiError {
        UiError(err.to_string())
    }
}

type Result<T> = std::result::Result<T, UiError>;
