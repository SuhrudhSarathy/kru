//! Quick add: a task typed as one line, like `Pay rent fri high #home`.
//!
//! What the line *ends* with sets the task's fields, in any order; the rest
//! is the description:
//!
//! - a due date: `today`, `fri`, `by fri 17:00`, `next week`, `2026-10-12`,
//!   `3d`, `in 2 hours`
//! - a priority: `high`, `medium`, `low`
//! - a repeat: `daily`, `every mon, thu`, `every 2 weeks`
//! - an existing bucket: `#home`, with `-` for spaces in its name
//!
//! Only the end counts, so "Book high chairs for Friday lunch" stays as it
//! is. A `\` before a word keeps it, and what is before it, as text.

use jiff::Zoned;

use crate::Store;
use crate::task::{Priority, Repeat, Task};
use crate::utils::due;
use crate::utils::error::Result;

/// The most words one field takes: `every 2 weeks on the mon, tue`.
const MAX_WORDS: usize = 9;

/// A line, taken apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Quick {
    pub description: String,
    /// The due date as typed.
    pub due: Option<String>,
    pub priority: Option<Priority>,
    pub repeat: Option<Repeat>,
    /// The name of an existing bucket.
    pub bucket: Option<String>,
}

impl Store {
    /// Takes a quick-add line apart, for a new task.
    pub fn quick(&self, line: &str) -> Quick {
        parse(line, |tag| {
            let normal = |name: &str| name.to_lowercase().replace(' ', "-");
            self.buckets()
                .find(|bucket| normal(&bucket.name) == normal(tag))
                .map(|bucket| bucket.name.clone())
        })
    }

    /// Takes a quick-add line apart, for a new subtask. It has no bucket or
    /// repeat of its own, so those words stay in the description.
    pub fn quick_subtask(&self, line: &str) -> Quick {
        parse_with(line, |_| None, false)
    }
}

impl Quick {
    /// The task it describes. Its bucket is up to the caller.
    pub fn task(&self) -> Result<Task> {
        let mut task = Task::new(&self.description);
        if let Some(due) = &self.due {
            task.set("due", due)?;
        }
        if let Some(priority) = self.priority {
            task.priority = priority;
        }
        if let Some(repeat) = &self.repeat {
            task.set("repeat", &repeat.to_string())?;
        }
        Ok(task)
    }

    /// The fields that were found, e.g. `due Fri 2026-10-16 · high`; empty if
    /// none were.
    pub fn summary(&self) -> String {
        let Ok(task) = self.task() else {
            return String::new();
        };
        let parts = [
            task.due.map(|at| format!("due {}", due::format(at))),
            self.priority.map(|priority| priority.to_string()),
            self.repeat.as_ref().map(ToString::to_string),
            self.bucket.as_ref().map(|bucket| format!("in {bucket}")),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
}

/// Takes `line` apart. `bucket` gives the name of the bucket meant by a tag
/// (without its `#`), if there is one.
pub fn parse(line: &str, bucket: impl Fn(&str) -> Option<String>) -> Quick {
    parse_with(line, bucket, true)
}

fn parse_with(line: &str, bucket: impl Fn(&str) -> Option<String>, repeats: bool) -> Quick {
    let mut words: Vec<&str> = line.split_whitespace().collect();
    let mut quick = Quick::default();
    // The first word is always description.
    'fields: while words.len() > 1 {
        let most = MAX_WORDS.min(words.len() - 1);
        // The longest first: `every fri` over `fri`.
        for start in words.len() - most..words.len() {
            if quick.take(&words[start..], &bucket, repeats) {
                words.truncate(start);
                continue 'fields;
            }
        }
        break;
    }
    // `\fri` is the word "fri", not a due date.
    let mut words: Vec<String> = words.into_iter().map(str::to_string).collect();
    if let Some(last) = words.last_mut()
        && let Some(word) = last.strip_prefix('\\')
        && Quick::default().take(&[word], &bucket, repeats)
    {
        *last = word.to_string();
    }
    quick.description = words.join(" ");
    quick
}

impl Quick {
    /// Sets the field that `words` are, if they are one that isn't set yet.
    fn take(
        &mut self,
        words: &[&str],
        bucket: impl Fn(&str) -> Option<String>,
        repeats: bool,
    ) -> bool {
        let phrase = words.join(" ").to_lowercase();
        if let [word] = words {
            let priority = match phrase.as_str() {
                "high" => Some(Priority::High),
                "medium" => Some(Priority::Medium),
                "low" => Some(Priority::Low),
                _ => None,
            };
            if priority.is_some() {
                return set(&mut self.priority, priority);
            }
            if let Some(tag) = word.strip_prefix('#') {
                return set(&mut self.bucket, bucket(tag));
            }
        }
        let first = words[0].to_lowercase();
        if matches!(
            first.as_str(),
            "every" | "daily" | "weekdays" | "weekly" | "monthly" | "yearly"
        ) {
            return repeats && set(&mut self.repeat, phrase.parse().ok());
        }
        set(&mut self.due, due_date(&phrase))
    }
}

/// Fills an empty field; false if it was set already or there is no value.
fn set<T>(field: &mut Option<T>, value: Option<T>) -> bool {
    if field.is_some() || value.is_none() {
        return false;
    }
    *field = value;
    true
}

/// The due date in `phrase`, if it's surely meant as one: more is accepted
/// where only a due date is asked for.
fn due_date(phrase: &str) -> Option<String> {
    let bare = ["by ", "on ", "due "]
        .iter()
        .find_map(|word| phrase.strip_prefix(word))
        .unwrap_or(phrase);
    let first = bare.split(' ').next().unwrap_or_default();
    let is_day = matches!(first, "today" | "tomorrow")
        || bare.starts_with("next week")
        || due::parse_weekday(first).is_some()
        || (first.len() == 10 && first.as_bytes()[4] == b'-');
    // `3d` or `+2h`; but "read for 2h" and "rest 3 days" are how long.
    let is_span = match first.trim_start_matches('+').split_at_checked(
        first
            .trim_start_matches('+')
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(0),
    ) {
        Some((digits, unit)) if !digits.is_empty() => {
            matches!(unit, "d" | "w") || (unit == "h" && first.starts_with('+'))
        }
        _ => false,
    };
    let text = match bare.strip_prefix("in ") {
        Some(span) if span.starts_with(|c: char| c.is_ascii_digit()) => span,
        _ if is_day || (is_span && bare == first) => bare,
        _ => return None,
    };
    let known = due::parse_at(text, &Zoned::now()).ok().flatten();
    known.map(|_| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `description | due | priority | repeat | bucket`, unset ones as `-`.
    fn parsed(line: &str) -> String {
        let quick = parse(line, |tag| {
            let tag = tag.to_lowercase();
            ["home", "side-project"]
                .contains(&tag.as_str())
                .then(|| tag.replace('-', " "))
        });
        let or_dash = |text: Option<String>| text.unwrap_or_else(|| "-".into());
        [
            quick.description,
            or_dash(quick.due),
            or_dash(quick.priority.map(|p| p.to_string())),
            or_dash(quick.repeat.map(|r| r.to_string())),
            or_dash(quick.bucket),
        ]
        .join(" | ")
    }

    #[test]
    fn the_end_of_the_line_sets_fields_in_any_order() {
        for (line, expected) in [
            (
                "Pay rent fri high #home",
                "Pay rent | fri | high | - | home",
            ),
            (
                "Pay rent #Home HIGH Fri",
                "Pay rent | fri | high | - | home",
            ),
            ("Buy milk", "Buy milk | - | - | - | -"),
            (
                "Call mum tomorrow 5pm",
                "Call mum | tomorrow 5pm | - | - | -",
            ),
            ("Report by next week", "Report | next week | - | - | -"),
            (
                "File taxes 2030-04-15 17:00",
                "File taxes | 2030-04-15 17:00 | - | - | -",
            ),
            ("Renew pass 3d", "Renew pass | 3d | - | - | -"),
            ("Check oven in 2 hours", "Check oven | 2 hours | - | - | -"),
            (
                "Water plants every mon, thu low",
                "Water plants | - | low | every mon, thu | -",
            ),
            (
                "Rent monthly on the 1st",
                "Rent | - | - | monthly on the 1st | -",
            ),
            (
                "Rent every month on the 1st",
                "Rent | - | - | monthly on the 1st | -",
            ),
            (
                "Standup daily tomorrow 9am",
                "Standup | tomorrow 9am | - | daily | -",
            ),
            (
                "Ship it #side-project",
                "Ship it | - | - | - | side project",
            ),
        ] {
            assert_eq!(parsed(line), expected, "{line}");
        }
    }

    #[test]
    fn everything_else_stays_as_typed() {
        for (line, expected) in [
            ("Fix bug #123", "Fix bug #123 | - | - | - | -"),
            (
                "Book high chairs for Friday lunch",
                "Book high chairs for Friday lunch | - | - | - | -",
            ),
            ("Read for 2h", "Read for 2h | - | - | - | -"),
            ("Rest 3 days", "Rest 3 days | - | - | - | -"),
            ("friday", "friday | - | - | - | -"),
            ("high", "high | - | - | - | -"),
            (
                "Turn the volume \\low",
                "Turn the volume low | - | - | - | -",
            ),
            (
                "Turn the volume \\low fri",
                "Turn the volume low | fri | - | - | -",
            ),
            ("Open C:\\", "Open C:\\ | - | - | - | -"),
            // Each field once: the last one counts.
            ("Compare fri sat", "Compare fri | sat | - | - | -"),
            (
                "Call everyone every now",
                "Call everyone every now | - | - | - | -",
            ),
        ] {
            assert_eq!(parsed(line), expected, "{line}");
        }
    }

    #[test]
    fn subtasks_have_no_bucket_or_repeat() {
        let quick = parse_with("Buy paint daily fri", |_| None, false);
        assert_eq!(quick.description, "Buy paint daily");
        assert_eq!(quick.due.as_deref(), Some("fri"));
    }
}
