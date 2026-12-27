//! The footer: the latest message and the keys available right now.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::tui::app::{App, Focus, Mode, Prompt};
use crate::tui::wrap::wrap;

pub(super) fn render(frame: &mut Frame, app: &App, area: Rect) {
    // A search is typed here, so its results stay in view.
    if let Mode::Input {
        prompt: Prompt::Search,
        buffer,
    } = &app.mode
    {
        let width = usize::from(area.width).saturating_sub(1).max(1);
        let lines = wrap(buffer.text(), width);
        let (row, column) = buffer.place(width);
        let typed = Line::from(format!("/{}", lines[row])).yellow();
        let keys = Line::from(key_hints(app)).dark_gray();
        frame.render_widget(Paragraph::new(vec![typed, keys]), area);
        frame.set_cursor_position((area.x + 1 + column as u16, area.y));
        return;
    }
    let message = match &app.message {
        Some(message) if message.is_error => Line::from(message.text.as_str()).red(),
        Some(message) => Line::from(message.text.as_str()).green(),
        None => Line::default(),
    };
    let keys = Line::from(key_hints(app)).dark_gray();
    frame.render_widget(Paragraph::new(vec![message, keys]), area);
}

/// Keys that act on a task, wherever a task is selected or expanded.
/// A macro so it can be joined with `concat!` at compile time.
macro_rules! task_keys {
    () => {
        "z/Z snooze · A add subtask · e edit · o notes · s status · p priority · d due · m move · r remove · U undo"
    };
}

fn key_hints(app: &App) -> &'static str {
    match (&app.mode, app.focus) {
        (
            Mode::Input {
                prompt: Prompt::Search,
                ..
            },
            _,
        ) => "searches every bucket as you type · enter go to the results · esc cancel",
        (Mode::Input { .. }, _) => "enter save · esc cancel",
        (Mode::Edit(editor), _) if editor.typing.is_some() => {
            "enter keep · alt+enter or ctrl+j new line · arrows move · esc undo typing"
        }
        (Mode::Edit(_), _) => {
            "j/k field · h/l or space change option · enter type text · esc finish"
        }
        (Mode::Confirm(_), _) => "y confirm · n/esc cancel",
        (Mode::Normal, _) if app.has_selection() => {
            "j/k or esc clear · shift+j/k extend · space done/reopen · p priority · z/Z snooze · m move · r remove"
        }
        (Mode::Normal, _) if app.expanded.is_some() => concat!(
            "x/esc close · j/k next task · space done/reopen · ",
            task_keys!()
        ),
        (Mode::Normal, Focus::Buckets) => {
            "j/k move · a add · e rename · r remove · u use · t today · / search · U undo · P/L unlock/lock · tab next pane · S sync · q quit"
        }
        (Mode::Normal, Focus::Tasks | Focus::Done) if app.search.is_some() => concat!(
            "esc end search · / change it · j/k move · x expand · space done/reopen · ",
            task_keys!(),
            " · tab next pane"
        ),
        (Mode::Normal, Focus::Tasks) if app.today => concat!(
            "t back to bucket · j/k move · x expand · a add (due today) · space done · ",
            task_keys!(),
            " · tab next pane · S sync · q quit"
        ),
        (Mode::Normal, Focus::Tasks) => concat!(
            "j/k move · shift+j/k select · x expand · a add · t today · / search · space done · ",
            task_keys!(),
            " · tab next pane · S sync · q quit"
        ),
        (Mode::Normal, Focus::Done) => concat!(
            "j/k move · shift+j/k select · x expand · space reopen · ",
            task_keys!(),
            " · tab next pane · S sync · q quit"
        ),
    }
}
