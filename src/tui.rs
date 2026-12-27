//! Terminal UI. Holds only view state (selection, focus, prompts); every
//! change to buckets and tasks goes through the same [`kru::Store`] methods
//! the CLI uses.

mod app;
mod event;
mod terminal;
mod ui;
mod wrap;

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use kru::Store;
use kru::config::Config;
use kru::sync;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{Event, KeyEventKind, poll, read};

use crate::syncer::{Syncer, describe};
use app::App;

/// How long to wait for a key before checking on background work.
const TICK: Duration = Duration::from_millis(250);

/// Opens the TUI and blocks until the user quits.
/// The terminal is restored even if the loop returns an error.
///
/// If the store syncs with other devices, a sync starts in the background
/// when the TUI opens (the UI doesn't wait for it), and runs again on `S` and
/// every few minutes with `autosync` on. One last sync runs when it closes.
pub fn run(store: Store) -> Result<()> {
    let config = Config::load()?;
    let editor = config.editor();
    let dir = store.dir().to_path_buf();
    let syncs = sync::is_set_up(&dir);

    let mut app = App::new(store);
    let mut syncer = Syncer::new(dir.clone(), syncs && config.autosync());
    if syncs {
        syncer.start();
        app.notify("Syncing…", false);
    }

    let mut terminal = terminal::enter();
    let result = event_loop(&mut terminal, &mut app, &editor, &dir, &mut syncer);
    terminal::leave();

    if syncs {
        syncer.finish();
        eprint!("Syncing… ");
        eprintln!("{}", describe(sync::run(&dir, false)).0);
    }
    result
}

/// Draws, waits briefly for a key, applies the matching action; repeats
/// until quit. In between, it hands the terminal to the editor when a file
/// should be opened, and starts syncs or picks up their results.
fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    editor: &str,
    dir: &Path,
    syncer: &mut Syncer,
) -> Result<()> {
    while !app.should_quit {
        terminal.draw(|frame| ui::render(frame, app))?;
        if poll(TICK)?
            && let Event::Key(key) = read()?
            && key.kind == KeyEventKind::Press
            && let Some(action) = event::action_for(key, &app.mode)
        {
            app.update(action);
        }
        if let Some(edit) = app.open_file.take() {
            terminal::leave();
            let result = crate::editor::open(editor, &edit.path).map_err(|err| format!("{err:#}"));
            *terminal = terminal::enter();
            app.editor_closed(edit, result);
        }
        if std::mem::take(&mut app.sync_requested) {
            if !sync::is_set_up(dir) {
                app.notify("Sync isn't set up: run `kru sync init <remote-url>`", true);
            } else if syncer.start() {
                app.notify("Syncing…", false);
            } else {
                app.notify("Already syncing…", false);
            }
        }
        if let Some(result) = syncer.poll() {
            let (message, failed) = describe(result);
            app.reload();
            app.notify(message, failed);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::app::{Action, App, Focus, Mode};
    use super::{event, ui};
    use kru::Store;
    use kru::task::{Priority, Status, Task};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.update(Action::Input(c));
        }
        app.update(Action::Submit);
    }

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 18)).unwrap();
        terminal.draw(|frame| ui::render(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(buffer.area.width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_adds_subtasks_that_are_listed_under_their_parent() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut store = Store::open(&dir).unwrap();
        store.add_bucket("home").unwrap();
        store.add_task(None, Task::new("Paint")).unwrap();
        store.add_task(None, Task::new("Milk")).unwrap();
        let mut app = App::new(store);

        // On the task, then on the new subtask: both go to the same task.
        for description in ["Buy paint", "Sand walls"] {
            press(&mut app, KeyCode::Char('A'));
            type_text(&mut app, description);
        }
        let shown = screen(&app);
        let at = |text: &str| {
            shown
                .find(text)
                .unwrap_or_else(|| panic!("{text}: {shown}"))
        };
        assert!(at("Paint (0/2)") < at("└ Buy paint"));
        assert!(at("└ Buy paint") < at("└ Sand walls"));
        assert!(at("└ Sand walls") < at("Milk"));

        // Finishing or removing the task includes them, and says so.
        app.update(Action::Up);
        app.update(Action::Up);
        press(&mut app, KeyCode::Char('x'));
        assert!(screen(&app).contains("[ ] #3 Buy paint"));
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Char('r'));
        assert!(screen(&app).contains("and its 2 subtask(s)?"));
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Char(' '));
        assert!(screen(&app).contains("with its 2 open subtask(s)?"));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!((app.open_tasks().len(), app.done_tasks().len()), (1, 3));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Feeds a key through the same mapping the event loop uses.
    fn press(app: &mut App, code: KeyCode) {
        if let Some(action) = event::action_for(KeyEvent::from(code), &app.mode) {
            app.update(action);
        }
    }

    fn task(app: &App, num: usize) -> kru::task::Task {
        app.store.entry(num).unwrap().task.clone()
    }

    #[test]
    fn task_changes_need_confirmation() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        assert_eq!(app.focus, Focus::Buckets);

        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::Add);
        type_text(&mut app, "work");
        app.update(Action::FocusTasks);
        for description in ["Buy milk", "Fix bike"] {
            app.update(Action::Add);
            type_text(&mut app, description);
        }
        app.update(Action::Up);

        // Enter does nothing, in normal mode and in a confirmation.
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(app.mode, Mode::Confirm(_)));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Confirm(_)));
        assert_eq!(task(&app, 1).status, Status::ToDo);

        // n cancels, y applies.
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(task(&app, 1).status, Status::ToDo);
        // s opens the editor on Status; l changes it in place, and Esc asks
        // to save.
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(&app.mode, Mode::Edit(editor) if editor.cursor == "status"));
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(task(&app, 1).status, Status::ToDo);
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Confirm(_)));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(task(&app, 1).status, Status::InProgress);

        // Priority is the exception: it changes without asking.
        press(&mut app, KeyCode::Char('p'));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(task(&app, 1).priority, Priority::Medium);

        // d starts typing a due date; a bad one is refused and typing goes
        // on, a good one is saved after Esc and y.
        app.update(Action::EditDue);
        type_text(&mut app, "not a date");
        assert!(app.message.as_ref().unwrap().is_error);
        assert!(matches!(&app.mode, Mode::Edit(editor) if editor.typing.is_some()));
        for _ in 0.."not a date".len() {
            app.update(Action::Backspace);
        }
        type_text(&mut app, "tomorrow");
        assert!(task(&app, 1).due.is_none());
        save(&mut app);
        assert!(task(&app, 1).due.is_some());
        assert!(
            app.expanded.is_none(),
            "opened from the list, so closed after"
        );

        // Unknown keys raise an error and change nothing.
        press(&mut app, KeyCode::Char('w'));
        let message = app.message.as_ref().unwrap();
        assert!(message.is_error && message.text.contains('w'));

        // Done tasks move to the bottom pane, which spans every bucket.
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.open_tasks().len(), 1);
        assert_eq!(app.done_tasks().len(), 1);
        app.update(Action::FocusBuckets);
        app.update(Action::Down); // select "work"
        let screen_text = screen(&app);
        assert!(
            screen_text.contains("Done · all buckets (1)"),
            "{screen_text}"
        );
        assert!(screen_text.contains("Buy milk"), "{screen_text}");

        // Changes were saved: a fresh store sees them.
        let reloaded = Store::open(&dir).unwrap();
        assert_eq!(reloaded.entry(1).unwrap().task.status, Status::Done);

        // Reopen from the done pane.
        app.update(Action::FocusPrev);
        assert_eq!(app.focus, Focus::Done);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('y'));
        assert!(app.done_tasks().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_tasks_are_sorted_and_selection_follows_edits() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::FocusTasks);
        for description in ["Water plants", "Pay rent"] {
            app.update(Action::Add);
            type_text(&mut app, description);
        }
        let order = |app: &App| -> Vec<String> {
            let tasks = app.open_tasks();
            tasks.iter().map(|e| e.task.description.clone()).collect()
        };
        assert_eq!(order(&app), ["Water plants", "Pay rent"]);

        // Raising the second task's priority moves it to the top, and the
        // selection moves with it.
        assert_eq!(app.task_index, 1);
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(order(&app), ["Pay rent", "Water plants"]);
        assert_eq!(app.selected_task().unwrap().task.description, "Pay rent");

        // A due date beats priority.
        press(&mut app, KeyCode::Char('j'));
        app.update(Action::EditDue);
        type_text(&mut app, "tomorrow");
        save(&mut app);
        assert_eq!(order(&app), ["Water plants", "Pay rent"]);
        assert_eq!(
            app.selected_task().unwrap().task.description,
            "Water plants"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Esc to finish editing, then y to save.
    fn save(app: &mut App) {
        press(app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Confirm(_)), "{:?}", app.mode);
        press(app, KeyCode::Char('y'));
    }

    #[test]
    fn e_edits_fields_in_the_expanded_view() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::FocusTasks);
        app.update(Action::Add);
        type_text(&mut app, "Buy milk");

        // e opens the task in edit mode, on the first editable field.
        press(&mut app, KeyCode::Char('e'));
        assert!(matches!(&app.mode, Mode::Edit(editor) if editor.cursor == "description"));
        let screen_text = screen(&app);
        assert!(screen_text.contains("Editing task #1"), "{screen_text}");
        assert!(screen_text.contains("Created"), "{screen_text}");

        // Text is typed in place, starting from the current value.
        press(&mut app, KeyCode::Enter);
        for _ in 0.."milk".len() {
            app.update(Action::Backspace);
        }
        type_text(&mut app, "oat   milk");

        // Choices change in place with h/l; going back and forth is fine.
        press(&mut app, KeyCode::Char('j')); // Context
        press(&mut app, KeyCode::Char('j')); // Priority
        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Char('h'));
        let staged: Vec<_> = app
            .draft_changes()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            staged,
            [
                "description: Buy milk → Buy oat milk",
                "priority: low → medium"
            ]
        );
        let screen_text = screen(&app);
        assert!(screen_text.contains("(was low)"), "{screen_text}");

        // Nothing is saved until Esc and y, and then all at once.
        assert_eq!(task(&app, 1).description, "Buy milk");
        save(&mut app);
        assert_eq!(task(&app, 1).description, "Buy oat milk");
        assert_eq!(task(&app, 1).priority, Priority::Medium);
        assert!(app.expanded.is_none());

        // Finishing without changes just closes; n discards changes.
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal) && app.expanded.is_none());
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(task(&app, 1).status, Status::ToDo);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alt_enter_adds_line_breaks_while_typing() {
        use ratatui::crossterm::event::KeyModifiers;
        let alt_enter = |app: &mut App| {
            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
            if let Some(action) = event::action_for(key, &app.mode) {
                app.update(action);
            }
        };
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::FocusTasks);
        app.update(Action::Add);
        type_text(&mut app, "Fix the sink");

        // Context: Alt+Enter breaks the line, Enter keeps the text.
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Char('j')); // Context
        press(&mut app, KeyCode::Enter);
        for c in "Leak under the left tap".chars() {
            app.update(Action::Input(c));
        }
        alt_enter(&mut app);
        assert!(matches!(&app.mode, Mode::Edit(editor) if editor.typing.is_some()));
        type_text(&mut app, "Plumber: 555-0100");
        save(&mut app);
        assert_eq!(
            task(&app, 1).ctx,
            "Leak under the left tap\nPlumber: 555-0100"
        );

        // Dates can't hold line breaks.
        app.update(Action::EditDue);
        alt_enter(&mut app);
        let message = app.message.as_ref().unwrap();
        assert!(message.is_error && message.text.contains("line breaks"));
        app.update(Action::Cancel);
        press(&mut app, KeyCode::Esc);

        // In a prompt, Alt+Enter explains itself instead of submitting.
        app.update(Action::Add);
        for c in "Half".chars() {
            app.update(Action::Input(c));
        }
        alt_enter(&mut app);
        assert!(matches!(&app.mode, Mode::Input { buffer, .. } if buffer.text() == "Half"));
        assert!(app.message.as_ref().unwrap().is_error);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typing_edits_at_the_cursor_with_the_real_keys() {
        use ratatui::crossterm::event::KeyModifiers;
        let chord = |app: &mut App, code, modifiers| {
            if let Some(action) = event::action_for(KeyEvent::new(code, modifiers), &app.mode) {
                app.update(action);
            }
        };
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::FocusTasks);
        app.update(Action::Add);
        type_text(&mut app, "Fix the sink");

        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Char('j')); // Context
        press(&mut app, KeyCode::Enter);
        for c in "ac".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Char('b'));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('h')); // Types, rather than moving.
        chord(&mut app, KeyCode::Enter, KeyModifiers::ALT);
        press(&mut app, KeyCode::Char('d'));
        chord(&mut app, KeyCode::Char('j'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('e'));
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up);
        chord(&mut app, KeyCode::Left, KeyModifiers::SUPER);
        press(&mut app, KeyCode::Char('>'));
        chord(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert!(app.message.as_ref().unwrap().is_error, "not typed");
        let screen_text = screen(&app);
        assert!(screen_text.contains(">d"), "{screen_text}");

        press(&mut app, KeyCode::Enter);
        save(&mut app);
        assert_eq!(task(&app, 1).ctx, "abch\n>d\ne\nf");

        // Prompts use the same keys.
        app.update(Action::Add);
        for c in "ac".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Left);
        type_text(&mut app, "b");
        assert!(app.store.entries().any(|e| e.task.description == "abc"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn o_attaches_and_opens_the_markdown_file() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::FocusTasks);
        app.update(Action::Add);
        type_text(&mut app, "Fix the sink");

        // o creates the file and asks the event loop to open it.
        press(&mut app, KeyCode::Char('o'));
        let edit = app.open_file.take().expect("a file to open");
        assert_eq!(
            std::fs::read_to_string(&edit.path).unwrap(),
            "# Fix the sink\n\n"
        );
        let id = task(&app, 1).header.id;
        assert_eq!(task(&app, 1).mdpath, Some(format!("notes/{id}.md")));

        // The expanded view shows where it is.
        press(&mut app, KeyCode::Char('x'));
        let screen_text = screen(&app);
        assert!(screen_text.contains("Markdown"), "{screen_text}");

        app.editor_closed(edit, Err("the editor `nope` exited".into()));
        assert!(app.message.as_ref().unwrap().is_error);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn o_edits_private_notes_through_a_temporary_copy() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut store = Store::open(&dir).unwrap();
        store.add_private_bucket("diary", "pw").unwrap();
        store
            .add_task(Some("diary"), kru::task::Task::new("a secret"))
            .unwrap();
        store.save().unwrap();
        let mut app = App::new(Store::open(&dir).unwrap());
        press(&mut app, KeyCode::Char('P'));
        type_text(&mut app, "pw");
        app.update(Action::FocusTasks);

        press(&mut app, KeyCode::Char('o'));
        let edit = app.open_file.take().expect("a file to open");
        assert!(!edit.path.starts_with(&dir), "the copy isn't in the store");
        std::fs::write(&edit.path, "kept encrypted").unwrap();
        let copy = edit.path.clone();
        app.editor_closed(edit, Ok(()));
        assert!(!copy.exists(), "the copy is deleted");

        let mut reopened = Store::open(&dir).unwrap();
        reopened.unlock("pw").unwrap();
        let id = reopened.entries().next().unwrap().task.header.id;
        let again = reopened.begin_notes(id).unwrap();
        assert_eq!(
            std::fs::read_to_string(&again.path).unwrap(),
            "kept encrypted"
        );
        reopened.end_notes(again).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_buckets_unlock_with_p_and_lock_with_l() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut store = Store::open(&dir).unwrap();
        store.add_bucket("home").unwrap();
        store.add_private_bucket("diary", "secret pw").unwrap();
        store
            .add_task(Some("diary"), kru::task::Task::new("a secret"))
            .unwrap();
        store.save().unwrap();

        let mut app = App::new(Store::open(&dir).unwrap());
        let locked = screen(&app);
        assert!(locked.contains("1 locked"), "{locked}");
        assert!(!locked.contains("diary"), "{locked}");

        // A wrong password is refused and the prompt stays open.
        press(&mut app, KeyCode::Char('P'));
        type_text(&mut app, "nope");
        assert!(matches!(app.mode, Mode::Input { .. }));
        assert!(app.message.as_ref().unwrap().is_error);
        press(&mut app, KeyCode::Esc);

        // The password isn't shown while typing.
        press(&mut app, KeyCode::Char('P'));
        for c in "secret pw".chars() {
            app.update(Action::Input(c));
        }
        let typing = screen(&app);
        assert!(
            !typing.contains("secret pw") && typing.contains("•••"),
            "{typing}"
        );
        app.update(Action::Submit);
        let unlocked = screen(&app);
        assert!(unlocked.contains("diary"), "{unlocked}");
        assert!(!unlocked.contains("locked ·"), "{unlocked}");

        press(&mut app, KeyCode::Char('L'));
        assert!(!screen(&app).contains("diary"));
        assert_eq!(app.store.locked_count(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app on a new store with the buckets `home` (selected) and `work`.
    fn app_with_buckets() -> (std::path::PathBuf, App) {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut store = Store::open(&dir).unwrap();
        store.add_bucket("home").unwrap();
        store.add_bucket("work").unwrap();
        store.save().unwrap();
        (dir, App::new(store))
    }

    fn listed(app: &App) -> Vec<String> {
        let tasks = app.open_tasks();
        tasks.iter().map(|e| e.task.description.clone()).collect()
    }

    #[test]
    fn a_new_tasks_fields_can_be_typed_after_it() {
        let (dir, mut app) = app_with_buckets();
        press(&mut app, KeyCode::Char('a'));
        assert!(screen(&app).contains("end with: fri"));
        for c in "Pay rent tomorrow high #work".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let typing = screen(&app);
        assert!(typing.contains("· high · in work"), "{typing}");
        press(&mut app, KeyCode::Enter);
        let entry = app.store.entry(1).unwrap();
        assert_eq!(entry.task.description, "Pay rent");
        assert_eq!(entry.task.priority, Priority::High);
        assert_eq!(entry.bucket.name, "work");
        assert!(entry.task.due.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn slash_searches_every_bucket_as_you_type() {
        let (dir, mut app) = app_with_buckets();
        for line in [
            "Pay rent",
            "Pay the plumber #work",
            "Buy milk",
            "Paint fence",
        ] {
            press(&mut app, KeyCode::Char('a'));
            type_text(&mut app, line);
        }
        app.update(Action::Up);
        press(&mut app, KeyCode::Char('/'));
        for c in "pay".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(listed(&app), ["Pay rent", "Pay the plumber"]);
        let shown = screen(&app);
        assert!(shown.contains("Found · all buckets (2)"), "{shown}");
        assert!(shown.contains("/pay"), "{shown}");

        // Words in any order; Enter goes to the results, where keys work.
        for c in " the".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(listed(&app), ["Pay the plumber"]);
        press(&mut app, KeyCode::Char('p'));
        let plumber = app.selected_task().unwrap();
        assert_eq!(plumber.task.priority, Priority::Medium);

        // Done tasks are found too.
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('y'));
        assert!(listed(&app).is_empty() && app.done_tasks().len() == 1);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus, Focus::Done);

        // Esc goes back to the bucket.
        press(&mut app, KeyCode::Esc);
        assert!(app.search.is_none());
        assert_eq!(listed(&app).len(), 3);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Esc);
        assert!(app.search.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn z_snoozes_and_u_undoes() {
        let (dir, mut app) = app_with_buckets();
        for line in ["Pay rent today", "Water plants today daily"] {
            press(&mut app, KeyCode::Char('a'));
            type_text(&mut app, line);
        }
        let due = |app: &App, num| app.store.entry(num).unwrap().task.due;
        let day = |text: &str| kru::utils::due::parse(text).unwrap();
        app.update(Action::Up);
        press(&mut app, KeyCode::Char('z'));
        assert!(matches!(app.mode, Mode::Normal), "without asking");
        assert_eq!(due(&app, 1), day("tomorrow"));
        assert_eq!(app.selected_task().unwrap().task.description, "Pay rent");

        // Undoing asks, saying what.
        press(&mut app, KeyCode::Char('U'));
        assert!(screen(&app).contains("Undo the last change: changed \"Pay rent\""));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(due(&app, 1), day("today"));

        // Several at once, undone together.
        press(&mut app, KeyCode::Char('J'));
        press(&mut app, KeyCode::Char('Z'));
        assert_eq!(
            (due(&app, 1), due(&app, 2)),
            (day("next week"), day("next week"))
        );
        press(&mut app, KeyCode::Char('U'));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!((due(&app, 1), due(&app, 2)), (day("today"), day("today")));

        // Finishing a repeating task says when the next one is due.
        app.update(Action::Down);
        app.update(Action::Down);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('y'));
        let message = &app.message.as_ref().unwrap().text;
        assert!(message.contains("next \"Water plants\""), "{message}");
        assert_eq!(app.store.entries().count(), 3);

        // A removed task comes back.
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.store.entries().count(), 2);
        press(&mut app, KeyCode::Char('U'));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.store.entries().count(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn t_shows_tasks_due_today_from_every_bucket() {
        use jiff::{SignedDuration, Timestamp};
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut store = Store::open(&dir).unwrap();
        store.add_bucket("home").unwrap();
        store.add_bucket("work").unwrap();
        store.add_private_bucket("diary", "pw").unwrap();
        let today = kru::utils::due::parse("today").unwrap().unwrap();
        let days = |n: i64| Timestamp::now() + SignedDuration::from_hours(24 * n);
        let tasks = [
            ("home", Task::new("Water plants").with_due(today)),
            ("work", Task::new("Late report").with_due(days(-3))),
            ("work", Task::new("Next week").with_due(days(7))),
            ("work", Task::new("Someday")),
            ("diary", Task::new("Secret errand").with_due(today)),
        ];
        for (bucket, task) in tasks {
            store.add_task(Some(bucket), task).unwrap();
        }
        let mut done = Task::new("Already done").with_due(days(-1));
        done.set_status(Status::Done);
        store.add_task(Some("home"), done).unwrap();
        store.save().unwrap();

        let mut app = App::new(Store::open(&dir).unwrap());
        let listed = |app: &App| -> Vec<String> {
            let tasks = app.open_tasks();
            tasks.iter().map(|e| e.task.description.clone()).collect()
        };

        // Overdue first; locked private buckets stay hidden.
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.focus, Focus::Tasks);
        assert_eq!(listed(&app), ["Late report", "Water plants"]);
        let screen_text = screen(&app);
        assert!(
            screen_text.contains("Due today · all buckets (2)"),
            "{screen_text}"
        );
        assert!(screen_text.contains("Bucket"), "{screen_text}");

        // Unlocking brings in private tasks.
        press(&mut app, KeyCode::Char('P'));
        type_text(&mut app, "pw");
        assert_eq!(listed(&app).len(), 3);
        assert!(listed(&app).contains(&"Secret errand".to_string()));

        // Tasks added here are due today, so they stay in view.
        app.update(Action::Add);
        type_text(&mut app, "Call mum");
        assert!(app.today);
        assert_eq!(app.selected_task().unwrap().task.description, "Call mum");

        // Completing a task drops it from the view.
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(listed(&app).len(), 3);

        // t again, or picking a bucket, goes back to a bucket's tasks.
        press(&mut app, KeyCode::Char('t'));
        assert!(!app.today);
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('j'));
        assert!(!app.today);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expanded_view_and_remove_key() {
        let dir = std::env::temp_dir().join(format!("kru-tui-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Store::open(&dir).unwrap());
        app.update(Action::Add);
        type_text(&mut app, "home");
        app.update(Action::FocusTasks);
        for description in ["Call the plumber about the kitchen tap", "Fix bike"] {
            app.update(Action::Add);
            type_text(&mut app, description);
        }
        app.update(Action::Up);

        // x opens the blown-up view of the selected task.
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.expanded_task().unwrap().num, 1);
        let screen_text = screen(&app);
        assert!(screen_text.contains("Task #1 · home"), "{screen_text}");
        assert!(screen_text.contains("Created"), "{screen_text}");

        // Editing from the expanded view keeps it open afterwards; j/k
        // then move the view along.
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('l'));
        save(&mut app);
        assert_eq!(task(&app, 1).status, Status::InProgress);
        assert_eq!(app.expanded_task().unwrap().num, 1);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.expanded_task().unwrap().num, 2);

        // Esc closes the view first, and is otherwise ignored; q asks to quit.
        press(&mut app, KeyCode::Esc);
        assert!(app.expanded.is_none() && !app.should_quit);

        // r removes (after confirming); x no longer does.
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.store.entries().count(), 1);

        press(&mut app, KeyCode::Esc);
        assert!(!app.should_quit);
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.should_quit);
        press(&mut app, KeyCode::Char('n'));
        assert!(!app.should_quit);
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('y'));
        assert!(app.should_quit);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
