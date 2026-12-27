//! Parsing and formatting of due dates.
//!
//! Accepted inputs (all interpreted in the local time zone):
//! - `none` / `clear` / `-`          → no due date
//! - `today`, `tomorrow`             → end of that day
//! - `mon` … `sunday`                → end of the next such weekday
//! - `next week`                     → end of next Monday
//! - `2026-10-12`                    → end of that day
//! - `fri 17:00`, `tomorrow 9am`     → that day, at that time
//! - `2026-10-12 17:00` / `…T17:00`  → that exact time
//! - `3d`, `+2h`, `1w`, `2 days`     → now plus that span

use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::{Span, Timestamp, Zoned};

use crate::utils::error::{Error, Result};

/// Parses a due date relative to the current local time.
pub fn parse(input: &str) -> Result<Option<Timestamp>> {
    parse_at(input, &Zoned::now())
}

/// Parses a due date relative to `now`.
pub fn parse_at(input: &str, now: &Zoned) -> Result<Option<Timestamp>> {
    let s = input.trim().to_lowercase();
    let invalid = || Error::InvalidDue(input.to_string());

    if matches!(s.as_str(), "none" | "clear" | "-" | "") {
        return Ok(None);
    }

    let end_of = |date: Date| -> Result<Option<Timestamp>> {
        let zoned = date
            .at(23, 59, 59, 0)
            .to_zoned(now.time_zone().clone())
            .map_err(|_| invalid())?;
        Ok(Some(zoned.timestamp()))
    };

    if let Some(date) = parse_day(&s, now) {
        return end_of(date);
    }
    if let Some((day, time)) = s.rsplit_once(' ')
        && let Some(date) = parse_day(day.trim_end(), now)
        && let Some(time) = parse_time(time)
    {
        let zoned = date
            .to_datetime(time)
            .to_zoned(now.time_zone().clone())
            .map_err(|_| invalid())?;
        return Ok(Some(zoned.timestamp()));
    }
    // Accept what `format` prints, e.g. `Sat 2026-10-10 16:26`.
    if let Some((first, rest)) = s.split_once(' ')
        && parse_weekday(first).is_some()
        && rest.starts_with(|c: char| c.is_ascii_digit())
    {
        return parse_at(rest, now);
    }
    if let Ok(datetime) = s.parse::<DateTime>() {
        let zoned = datetime
            .to_zoned(now.time_zone().clone())
            .map_err(|_| invalid())?;
        return Ok(Some(zoned.timestamp()));
    }
    if let Ok(timestamp) = s.parse::<Timestamp>() {
        return Ok(Some(timestamp));
    }
    if let Ok(span) = s.trim_start_matches('+').parse::<Span>() {
        let zoned = now.checked_add(span).map_err(|_| invalid())?;
        return Ok(Some(zoned.timestamp()));
    }
    Err(invalid())
}

/// Formats a due date in local time. Dates set via a day-only input
/// (end of day) are shown without the time.
pub fn format(due: Timestamp) -> String {
    let zoned = due.to_zoned(jiff::tz::TimeZone::system());
    let time = zoned.time();
    if (time.hour(), time.minute(), time.second()) == (23, 59, 59) {
        zoned.strftime("%a %Y-%m-%d").to_string()
    } else {
        zoned.strftime("%a %Y-%m-%d %H:%M").to_string()
    }
}

/// When the day of `now` ends, in its time zone: the first instant of the
/// next day. Anything due before it is due today or earlier.
pub fn end_of_day(now: &Zoned) -> Result<Timestamp> {
    let next = now
        .date()
        .tomorrow()
        .and_then(|date| date.to_zoned(now.time_zone().clone()))
        .map_err(|_| Error::InvalidDue("tomorrow".to_string()))?;
    Ok(next.timestamp())
}

/// How far `at` is from `now`, rounded to the nearest unit,
/// e.g. `in 3 days` or `2 hours ago`.
pub fn relative(at: Timestamp, now: Timestamp) -> String {
    let secs = at.duration_since(now).as_secs();
    let (unit, size) = match secs.unsigned_abs() {
        s if s < 60 => return "just now".to_string(),
        s if s < 3_570 => ("minute", 60),
        s if s < 84_600 => ("hour", 3_600),
        _ => ("day", 86_400),
    };
    let amount = (secs.unsigned_abs() + size / 2) / size;
    let plural = if amount == 1 { "" } else { "s" };
    if secs > 0 {
        format!("in {amount} {unit}{plural}")
    } else {
        format!("{amount} {unit}{plural} ago")
    }
}

/// How far [`snooze`] pushes a due date.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Snooze {
    Tomorrow,
    /// To next Monday.
    NextWeek,
}

/// The due date `due` pushed `to` later, keeping its time of day. A task
/// that is due after today is pushed from that day on, never pulled closer.
pub fn snooze(due: Option<Timestamp>, to: Snooze, now: &Zoned) -> Result<Timestamp> {
    let due = due.map(|due| due.to_zoned(now.time_zone().clone()));
    let from = (due.as_ref()).map_or(now.date(), |due| due.date().max(now.date()));
    let time = match &due {
        Some(due) => due.time(),
        None => Time::constant(23, 59, 59, 0),
    };
    let date = match to {
        Snooze::Tomorrow => from.tomorrow(),
        Snooze::NextWeek => from.nth_weekday(1, Weekday::Monday),
    };
    date.and_then(|date| date.to_datetime(time).to_zoned(now.time_zone().clone()))
        .map(|zoned| zoned.timestamp())
        .map_err(|_| Error::InvalidDue("snoozed".to_string()))
}

/// Parses a day: `today`, `fri`, `next week`, `2026-10-12`.
fn parse_day(s: &str, now: &Zoned) -> Option<Date> {
    let today = now.date();
    match s {
        "today" => Some(today),
        "tomorrow" => today.tomorrow().ok(),
        "next week" => today.nth_weekday(1, Weekday::Monday).ok(),
        _ => match parse_weekday(s) {
            Some(weekday) => today.nth_weekday(1, weekday).ok(),
            // `Date` also parses datetimes, dropping the time.
            None if s.contains(':') => None,
            None => s.parse().ok(),
        },
    }
}

/// Parses a time of day: `17:00`, `9am`, `5:30pm`.
fn parse_time(s: &str) -> Option<Time> {
    let (clock, noon) = match (s.strip_suffix("am"), s.strip_suffix("pm")) {
        (Some(clock), _) => (clock, Some(0)),
        (_, Some(clock)) => (clock, Some(12)),
        _ => (s, None),
    };
    let (hour, minute) = match clock.split_once(':') {
        Some((hour, minute)) if minute.len() == 2 => (hour, minute.parse().ok()?),
        None if noon.is_some() => (clock, 0),
        _ => return None,
    };
    let hour: i8 = hour.parse().ok()?;
    let hour = match noon {
        Some(noon) if (1..=12).contains(&hour) => hour % 12 + noon,
        Some(_) => return None,
        None => hour,
    };
    Time::new(hour, minute, 0, 0).ok()
}

/// Parses a full or abbreviated English weekday name.
pub(crate) fn parse_weekday(s: &str) -> Option<Weekday> {
    let weekday = match s {
        "mon" | "monday" => Weekday::Monday,
        "tue" | "tues" | "tuesday" => Weekday::Tuesday,
        "wed" | "wednesday" => Weekday::Wednesday,
        "thu" | "thur" | "thurs" | "thursday" => Weekday::Thursday,
        "fri" | "friday" => Weekday::Friday,
        "sat" | "saturday" => Weekday::Saturday,
        "sun" | "sunday" => Weekday::Sunday,
        _ => return None,
    };
    Some(weekday)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Zoned {
        // A Friday.
        "2026-10-09T10:30:00[UTC]".parse().unwrap()
    }

    fn parsed(input: &str) -> String {
        let ts = parse_at(input, &now()).unwrap().unwrap();
        ts.to_zoned(jiff::tz::TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M")
            .to_string()
    }

    #[test]
    fn keywords() {
        assert_eq!(parsed("today"), "2026-10-09 23:59");
        assert_eq!(parsed("Tomorrow"), "2026-10-10 23:59");
        assert_eq!(parsed("mon"), "2026-10-12 23:59");
        assert_eq!(parsed("friday"), "2026-10-16 23:59");
        assert_eq!(parse_at("none", &now()).unwrap(), None);
    }

    #[test]
    fn days_with_a_time() {
        assert_eq!(parsed("next week"), "2026-10-12 23:59");
        assert_eq!(parsed("fri 17:00"), "2026-10-16 17:00");
        assert_eq!(parsed("tomorrow 9am"), "2026-10-10 09:00");
        assert_eq!(parsed("today 12:30pm"), "2026-10-09 12:30");
        assert_eq!(parsed("mon 12am"), "2026-10-12 00:00");
        assert_eq!(parsed("2026-12-01 5pm"), "2026-12-01 17:00");
        for invalid in ["fri 25:00", "fri 13pm", "fri 9", "17:00", "fri 0am"] {
            assert!(parse_at(invalid, &now()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn snoozing_never_pulls_a_task_closer() {
        let snoozed = |due: &str, to| {
            let due = parse_at(due, &now()).unwrap();
            let at = snooze(due, to, &now()).unwrap();
            at.strftime("%Y-%m-%d %H:%M").to_string()
        };
        assert_eq!(snoozed("none", Snooze::Tomorrow), "2026-10-10 23:59");
        assert_eq!(snoozed("2026-10-01", Snooze::Tomorrow), "2026-10-10 23:59");
        assert_eq!(snoozed("today 17:00", Snooze::Tomorrow), "2026-10-10 17:00");
        assert_eq!(snoozed("2026-10-20", Snooze::Tomorrow), "2026-10-21 23:59");
        assert_eq!(snoozed("today", Snooze::NextWeek), "2026-10-12 23:59");
        assert_eq!(snoozed("mon", Snooze::NextWeek), "2026-10-19 23:59");
    }

    #[test]
    fn absolute() {
        assert_eq!(parsed("2026-12-01"), "2026-12-01 23:59");
        assert_eq!(parsed("2026-12-01 17:00"), "2026-12-01 17:00");
        assert_eq!(parsed("2026-12-01T09:15"), "2026-12-01 09:15");
    }

    #[test]
    fn relative() {
        assert_eq!(parsed("3d"), "2026-10-12 10:30");
        assert_eq!(parsed("+2h"), "2026-10-09 12:30");
        assert_eq!(parsed("1w"), "2026-10-16 10:30");
        assert_eq!(parsed("2 days"), "2026-10-11 10:30");
    }

    #[test]
    fn relative_times() {
        // `super::` because the `relative` test below shadows the function.
        use jiff::SignedDuration;
        let now = Timestamp::now();
        let at = |hours: i64| now + SignedDuration::from_hours(hours);
        assert_eq!(super::relative(now, now), "just now");
        assert_eq!(super::relative(at(1), now), "in 1 hour");
        assert_eq!(super::relative(at(-5), now), "5 hours ago");
        assert_eq!(super::relative(at(72), now), "in 3 days");
        assert_eq!(super::relative(at(-24), now), "1 day ago");
        let almost_3_days = at(72) - SignedDuration::from_secs(1);
        assert_eq!(super::relative(almost_3_days, now), "in 3 days");
    }

    #[test]
    fn reads_back_what_format_prints() {
        // `format` prints local time, so read it back in local time too.
        let local_now = Zoned::now();
        for at in ["2026-12-01 17:00", "2026-12-01"] {
            let ts = parse_at(at, &local_now).unwrap().unwrap();
            let printed = format(ts);
            assert_eq!(
                parse_at(&printed, &local_now).unwrap(),
                Some(ts),
                "{printed}"
            );
        }
    }

    #[test]
    fn end_of_day_is_the_start_of_tomorrow() {
        let end = end_of_day(&now()).unwrap();
        assert_eq!(end.to_string(), "2026-10-10T00:00:00Z");
        let today = parse_at("today", &now()).unwrap().unwrap();
        let tomorrow = parse_at("tomorrow", &now()).unwrap().unwrap();
        assert!(today < end && end < tomorrow);
    }

    #[test]
    fn invalid() {
        assert!(parse_at("someday", &now()).is_err());
    }
}
