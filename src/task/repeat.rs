//! How a task repeats: "every monday", "monthly", "every 2 weeks".
//!
//! Finishing a repeating task creates the next one (see
//! [`Store::edit_task`](crate::Store::edit_task)); [`Repeat::next`] says when
//! that is due.
//!
//! A repeat counts from the task's due date, unless it names a day itself
//! (`every mon`, `monthly on the 31st`).

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use jiff::civil::{Date, Weekday};
use jiff::{Span, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::utils::due;
use crate::utils::error::{Error, Result};

/// The most units apart two occurrences can be.
const MAX_EVERY: i32 = 999;

/// What a repeat counts in, with the day it falls on, if it names one.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Unit {
    Days,
    /// On these weekdays, as days after Monday; empty means the due date's.
    Weeks(BTreeSet<i8>),
    /// On this day of the month, or the last one if the month is shorter.
    Months(Option<i8>),
    /// On this `(month, day)`.
    Years(Option<(i8, i8)>),
}

/// How often a task repeats. Read and written as text, like `every mon, thu`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Repeat {
    every: i32,
    unit: Unit,
}

impl Repeat {
    /// Reads a repeat from user input; `none` means that it doesn't repeat.
    pub fn parse(input: &str) -> Result<Option<Repeat>> {
        match input.trim().to_lowercase().as_str() {
            "" | "none" | "clear" | "never" | "-" => Ok(None),
            _ => input.parse().map(Some),
        }
    }

    /// The first due date of a task that has none: the first day from today
    /// that the repeat falls on.
    pub fn first(&self, now: &Zoned) -> Result<Timestamp> {
        let today = now.date();
        let named = match &self.unit {
            Unit::Days => false,
            Unit::Weeks(days) => !days.is_empty(),
            Unit::Months(day) => day.is_some(),
            Unit::Years(day) => day.is_some(),
        };
        let date = if named {
            let yesterday = today.yesterday().map_err(|_| self.out_of_range())?;
            let every_one = Repeat {
                every: 1,
                unit: self.unit.clone(),
            };
            every_one.after(yesterday)?
        } else {
            today
        };
        self.at(date, None, now)
    }

    /// When the task after one due at `due` is due: the next occurrence,
    /// skipping those before today, at the same time of day. Comes with the
    /// repeat to give that task.
    pub fn next(&self, due: Option<Timestamp>, now: &Zoned) -> Result<(Timestamp, Repeat)> {
        let due = due.map(|due| due.to_zoned(now.time_zone().clone()));
        let from = due.as_ref().map_or(now.date(), Zoned::date);
        let mut date = self.after(from)?;
        while date < now.date() {
            date = self.after(date)?;
        }
        // The 31st moves to a shorter month's last day and back again.
        let repeat = if from.day() > 28 {
            match self.unit {
                Unit::Months(None) | Unit::Years(None) => self.pinned(from),
                _ => self.clone(),
            }
        } else {
            self.clone()
        };
        // Counting from a day like the 31st must not lose it on the way.
        if repeat != *self {
            date = repeat.after(from)?;
            while date < now.date() {
                date = repeat.after(date)?;
            }
        }
        Ok((self.at(date, due.as_ref(), now)?, repeat))
    }

    /// The same repeat, naming the day it has for a task due on `date`, so
    /// that moving that one task doesn't move the ones after it.
    pub fn pinned(&self, date: Date) -> Repeat {
        let unit = match &self.unit {
            Unit::Weeks(days) if days.is_empty() => {
                Unit::Weeks([date.weekday().to_monday_zero_offset()].into())
            }
            Unit::Months(None) => Unit::Months(Some(date.day())),
            Unit::Years(None) => Unit::Years(Some((date.month(), date.day()))),
            unit => unit.clone(),
        };
        Repeat {
            every: self.every,
            unit,
        }
    }

    /// The first occurrence after `date`.
    fn after(&self, date: Date) -> Result<Date> {
        let add = |date: Date, span: Span| date.checked_add(span).map_err(|_| self.out_of_range());
        // Day `day` of the month that `date` is in, or its last day.
        let in_month = |date: Date, day: i8| {
            let day = day.min(date.days_in_month());
            Date::new(date.year(), date.month(), day).map_err(|_| self.out_of_range())
        };
        let every = i64::from(self.every);
        match &self.unit {
            Unit::Days => add(date, Span::new().days(every)),
            Unit::Weeks(days) if days.is_empty() => add(date, Span::new().weeks(every)),
            Unit::Weeks(days) => {
                let at = date.weekday().to_monday_zero_offset();
                if let Some(day) = days.iter().find(|&&day| day > at) {
                    return add(date, Span::new().days(day - at));
                }
                let monday = add(date, Span::new().days(-i64::from(at)))?;
                let first = i64::from(*days.first().expect("not empty"));
                add(monday, Span::new().weeks(every).days(first))
            }
            Unit::Months(day) => {
                // A task moved past its day can still make this month's.
                let day = day.unwrap_or(date.day());
                let this_month = in_month(date, day)?;
                if self.every == 1 && this_month > date {
                    return Ok(this_month);
                }
                in_month(add(date.first_of_month(), Span::new().months(every))?, day)
            }
            Unit::Years(on) => {
                let (month, day) = on.unwrap_or((date.month(), date.day()));
                let in_year = |year: i16| {
                    let first = Date::new(year, month, 1).map_err(|_| self.out_of_range())?;
                    in_month(first, day)
                };
                let this_year = in_year(date.year())?;
                if self.every == 1 && this_year > date {
                    return Ok(this_year);
                }
                in_year(add(date.first_of_year(), Span::new().years(every))?.year())
            }
        }
    }

    /// `date` at the time of day of `like`, or at the end of the day.
    fn at(&self, date: Date, like: Option<&Zoned>, now: &Zoned) -> Result<Timestamp> {
        let datetime = match like {
            Some(like) => date.to_datetime(like.time()),
            None => date.at(23, 59, 59, 0),
        };
        datetime
            .to_zoned(now.time_zone().clone())
            .map(|zoned| zoned.timestamp())
            .map_err(|_| self.out_of_range())
    }

    fn out_of_range(&self) -> Error {
        Error::InvalidRepeat(self.to_string())
    }
}

impl FromStr for Repeat {
    type Err = Error;

    /// Accepts `daily`, `weekdays`, `weekly`, `monthly`, `yearly`,
    /// `every 2 weeks`, `every other day`, `every mon, thu`, `every 15th`,
    /// `every 2 weeks on fri`, `monthly on the 31st`, `yearly on 1 mar`.
    fn from_str(input: &str) -> Result<Repeat> {
        let invalid = || Error::InvalidRepeat(input.to_string());
        let text = input.to_lowercase().replace([',', '&'], " ");
        let mut words: Vec<&str> = text.split_whitespace().collect();
        if words.first() == Some(&"every") {
            words.remove(0);
        }
        words.retain(|word| !matches!(*word, "and" | "the"));
        let (count, on) = match words.iter().position(|word| *word == "on") {
            Some(at) => (&words[..at], &words[at + 1..]),
            None => (&words[..], &[][..]),
        };

        let (every, unit) = match count {
            ["other", unit] => (2, *unit),
            [n, unit] if n.bytes().all(|b| b.is_ascii_digit()) => {
                (n.parse().map_err(|_| invalid())?, *unit)
            }
            [unit] => (1, *unit),
            _ => (1, ""),
        };
        if !(1..=MAX_EVERY).contains(&every) {
            return Err(invalid());
        }
        let unit = match unit {
            "daily" | "day" | "days" if on.is_empty() => Unit::Days,
            "weekday" | "weekdays" if on.is_empty() && every == 1 => Unit::Weeks((0..5).collect()),
            "weekly" | "week" | "weeks" => Unit::Weeks(weekdays(on).ok_or_else(invalid)?),
            "monthly" | "month" | "months" => match on {
                [] => Unit::Months(None),
                [day] => Unit::Months(Some(day_of_month(day).ok_or_else(invalid)?)),
                _ => return Err(invalid()),
            },
            "yearly" | "annually" | "year" | "years" => match on {
                [] => Unit::Years(None),
                [a, b] => {
                    let date = month(b)
                        .zip(day_of_month(a))
                        .or_else(|| month(a).zip(day_of_month(b)));
                    let (month, day) = date.ok_or_else(invalid)?;
                    // 2024 has a 29 February.
                    Date::new(2024, month, day).map_err(|_| invalid())?;
                    Unit::Years(Some((month, day)))
                }
                _ => return Err(invalid()),
            },
            _ if !on.is_empty() => return Err(invalid()),
            // `every 15th`; a bare number is too easily something else.
            _ => match count {
                [day] if !day.ends_with(|c: char| c.is_ascii_digit()) => match day_of_month(day) {
                    Some(day) => Unit::Months(Some(day)),
                    None => named_weekdays(count).ok_or_else(invalid)?,
                },
                _ => named_weekdays(count).ok_or_else(invalid)?,
            },
        };
        Ok(Repeat { every, unit })
    }
}

fn named_weekdays(words: &[&str]) -> Option<Unit> {
    weekdays(words)
        .filter(|days| !days.is_empty())
        .map(Unit::Weeks)
}

/// `mon thu`, `mondays`, as days after Monday.
fn weekdays(words: &[&str]) -> Option<BTreeSet<i8>> {
    words
        .iter()
        .map(|word| {
            due::parse_weekday(word)
                .or_else(|| due::parse_weekday(word.strip_suffix('s')?))
                .map(Weekday::to_monday_zero_offset)
        })
        .collect()
}

/// `31st` or `31`.
fn day_of_month(word: &str) -> Option<i8> {
    let digits = ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix))
        .unwrap_or(word);
    let day = digits.parse().ok()?;
    (1..=31).contains(&day).then_some(day)
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// `mar` or `march`.
fn month(word: &str) -> Option<i8> {
    let short = word.get(..3)?;
    let at = MONTHS.iter().position(|month| *month == short)?;
    Some(at as i8 + 1)
}

fn ordinal(day: i8) -> String {
    let suffix = match (day / 10, day % 10) {
        (1, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{day}{suffix}")
}

impl fmt::Display for Repeat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = |days: &BTreeSet<i8>| {
            let names: Vec<_> = days.iter().map(|&day| WEEKDAYS[day as usize]).collect();
            names.join(", ")
        };
        let (one, many, on) = match &self.unit {
            Unit::Days => ("daily", "days", None),
            Unit::Weeks(days) if self.every == 1 && !days.is_empty() => {
                return if days.iter().copied().eq(0..5) {
                    f.pad("weekdays")
                } else {
                    f.pad(&format!("every {}", named(days)))
                };
            }
            Unit::Weeks(days) => ("weekly", "weeks", (!days.is_empty()).then(|| named(days))),
            Unit::Months(day) => (
                "monthly",
                "months",
                day.map(|day| format!("the {}", ordinal(day))),
            ),
            Unit::Years(on) => (
                "yearly",
                "years",
                on.map(|(month, day)| format!("{day} {}", MONTHS[month as usize - 1])),
            ),
        };
        let mut text = match self.every {
            1 => one.to_string(),
            n => format!("every {n} {many}"),
        };
        if let Some(on) = on {
            text.push_str(&format!(" on {on}"));
        }
        f.pad(&text)
    }
}

impl TryFrom<String> for Repeat {
    type Error = Error;

    fn try_from(text: String) -> Result<Repeat> {
        text.parse()
    }
}

impl From<Repeat> for String {
    fn from(repeat: Repeat) -> String {
        repeat.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Zoned {
        // A Friday.
        "2026-10-09T10:30:00[UTC]".parse().unwrap()
    }

    fn at(text: &str) -> Timestamp {
        due::parse_at(text, &now()).unwrap().unwrap()
    }

    fn shown(at: Timestamp) -> String {
        at.strftime("%Y-%m-%d %H:%M").to_string()
    }

    /// The due dates of the next `n` tasks, finishing each on its day.
    fn series(repeat: &str, due: &str, n: usize) -> Vec<String> {
        let mut repeat: Repeat = repeat.parse().unwrap();
        let mut due = at(due);
        (0..n)
            .map(|_| {
                let day = due.to_zoned(jiff::tz::TimeZone::UTC);
                (due, repeat) = repeat.next(Some(due), &day).unwrap();
                due.strftime("%m-%d").to_string()
            })
            .collect()
    }

    #[test]
    fn input_is_read_and_shown_the_same_way() {
        for (input, shown) in [
            ("Daily", "daily"),
            ("every day", "daily"),
            ("every other day", "every 2 days"),
            ("every weekday", "weekdays"),
            ("mon", "every mon"),
            ("every Monday", "every mon"),
            ("thursdays and mondays", "every mon, thu"),
            ("every week on tue", "every tue"),
            ("every 2 weeks on fri", "every 2 weeks on fri"),
            ("month", "monthly"),
            ("every 31st", "monthly on the 31st"),
            ("every 3 months", "every 3 months"),
            ("yearly on March 1", "yearly on 1 mar"),
            ("every 2 years on 29 feb", "every 2 years on 29 feb"),
        ] {
            let repeat: Repeat = input.parse().unwrap_or_else(|err| panic!("{input}: {err}"));
            assert_eq!(repeat.to_string(), shown, "{input}");
            assert_eq!(shown.parse::<Repeat>().unwrap(), repeat, "{shown}");
        }
        for input in [
            "sometimes",
            "every",
            "every 0 days",
            "every 9999 days",
            "5",
            "daily on mon",
            "monthly on the 32nd",
            "yearly on 30 feb",
            "every 2 mon",
        ] {
            assert!(input.parse::<Repeat>().is_err(), "{input}");
        }
        assert_eq!(Repeat::parse("none").unwrap(), None);
    }

    #[test]
    fn occurrences_follow_each_other() {
        assert_eq!(series("daily", "2026-10-09", 2), ["10-10", "10-11"]);
        assert_eq!(series("weekdays", "2026-10-09", 2), ["10-12", "10-13"]);
        assert_eq!(series("weekly", "2026-10-09", 2), ["10-16", "10-23"]);
        assert_eq!(
            series("mon, thu", "2026-10-12", 3),
            ["10-15", "10-19", "10-22"]
        );
        assert_eq!(
            series("every 2 weeks on mon, thu", "2026-10-12", 3),
            ["10-15", "10-26", "10-29"]
        );
        // The end of the month is kept through shorter months.
        assert_eq!(
            series("monthly", "2026-10-31", 5),
            ["11-30", "12-31", "01-31", "02-28", "03-31"]
        );
        assert_eq!(
            series("yearly", "2024-02-29", 4),
            ["02-28", "02-28", "02-28", "02-29"]
        );
    }

    #[test]
    fn missed_occurrences_are_skipped_but_not_todays() {
        let next = |repeat: &str, due: &str| {
            let repeat: Repeat = repeat.parse().unwrap();
            shown(repeat.next(Some(at(due)), &now()).unwrap().0)
        };
        assert_eq!(next("weekly", "2026-09-04"), "2026-10-09 23:59");
        assert_eq!(next("weekly", "2026-09-03"), "2026-10-15 23:59");
        assert_eq!(next("daily", "2026-10-08 08:00"), "2026-10-09 08:00");
        // The end of the month survives skipping February.
        assert_eq!(next("monthly", "2026-01-31"), "2026-10-31 23:59");
        // Finishing early still moves on.
        assert_eq!(next("weekly", "2026-10-12"), "2026-10-19 23:59");
    }

    #[test]
    fn a_moved_task_does_not_move_the_ones_after_it() {
        let pinned = |repeat: &str, on: &str| {
            let repeat: Repeat = repeat.parse().unwrap();
            repeat.pinned(on.parse().unwrap()).to_string()
        };
        assert_eq!(pinned("weekly", "2026-10-12"), "every mon");
        assert_eq!(pinned("monthly", "2026-10-31"), "monthly on the 31st");
        assert_eq!(pinned("yearly", "2026-12-31"), "yearly on 31 dec");
        assert_eq!(pinned("every 3 days", "2026-10-12"), "every 3 days");
        assert_eq!(series("every mon", "2026-10-13", 1), ["10-19"]);
        assert_eq!(series("monthly on the 1st", "2026-10-02", 1), ["11-01"]);
        assert_eq!(series("monthly on the 31st", "2026-11-02", 1), ["11-30"]);
        assert_eq!(series("yearly on 31 dec", "2027-01-01", 1), ["12-31"]);
    }

    #[test]
    fn tasks_without_a_due_date_start_on_the_first_day_that_fits() {
        let first = |repeat: &str| shown(repeat.parse::<Repeat>().unwrap().first(&now()).unwrap());
        assert_eq!(first("daily"), "2026-10-09 23:59");
        assert_eq!(first("every fri"), "2026-10-09 23:59");
        assert_eq!(first("every mon"), "2026-10-12 23:59");
        assert_eq!(first("every 2 weeks on mon"), "2026-10-12 23:59");
        assert_eq!(first("every 1st"), "2026-11-01 23:59");
    }
}
