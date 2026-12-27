//! Dates and times the way people and Everything write them.

use jiff::civil::{Date, Time};
use jiff::{Span, Zoned};

pub fn parse_date(text: &str) -> Option<Date> {
    Date::strptime("%Y/%m/%d", text).or_else(|_| Date::strptime("%Y-%m-%d", text)).or_else(|_| Date::strptime("%d.%m.%Y", text)).ok()
}

pub fn start_of(date: Date, now: &Zoned) -> Option<u64> {
    date.to_zoned(now.time_zone().clone()).ok().map(|z| seconds(&z))
}

fn seconds(moment: &Zoned) -> u64 {
    moment.timestamp().as_second().max(0) as u64
}

/// The first and last second that a date, `today-7` or `now-1h` stands for.
pub fn parse_moment(text: &str, now: &Zoned) -> Option<(u64, u64)> {
    let day = |date: Date| Some((start_of(date, now)?, start_of(date.tomorrow().ok()?, now)?.saturating_sub(1)));
    if let Some(date) = parse_date(text) {
        return day(date);
    }
    let (from_now, rest) = match (text.strip_prefix("now"), text.strip_prefix("today")) {
        (Some(rest), _) => (true, rest),
        (_, Some(rest)) => (false, rest),
        _ => return None,
    };
    if rest.is_empty() {
        return if from_now { Some((seconds(now), seconds(now))) } else { day(now.date()) };
    }
    let sign = if rest.starts_with('-') { -1 } else { 1 };
    let amount = rest.strip_prefix(['+', '-'])?;
    let (digits, unit) = amount.split_at(amount.find(|c: char| !c.is_ascii_digit()).unwrap_or(amount.len()));
    let count = sign * digits.parse::<i64>().ok()?;
    let exact = |span: Result<Span, jiff::Error>| {
        let moment = seconds(&now.checked_add(span.ok()?).ok()?);
        Some((moment, moment))
    };
    match unit {
        "s" => exact(Span::new().try_seconds(count)),
        "m" => exact(Span::new().try_minutes(count)),
        "h" => exact(Span::new().try_hours(count)),
        "" if from_now => exact(Span::new().try_minutes(count)),
        "" | "d" => day(now.date().checked_add(Span::new().try_days(count).ok()?).ok()?),
        _ => None,
    }
}

/// The first and last second of Everything's names for times, such as `lastweek`, `last3days`, `2026-12` or `december`.
pub fn parse_period(text: &str, now: &Zoned) -> Option<(u64, u64)> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let lower = text.to_ascii_lowercase();
    if let Some(moment) = parse_moment(&lower, now) {
        return Some(moment);
    }
    if let Ok(moment) = text.replace(' ', "T").parse::<jiff::civil::DateTime>() {
        let moment = seconds(&moment.to_zoned(now.time_zone().clone()).ok()?);
        return Some((moment, moment));
    }
    let today = now.date();
    let between = |first: Date, next: Date| Some((start_of(first, now)?, start_of(next, now)?.saturating_sub(1)));
    let month = |first: Date| between(first, first.checked_add(Span::new().months(1)).ok()?);
    if let Some(at) = MONTHS.iter().position(|name| lower.starts_with(name)) {
        return month(Date::new(today.year(), at as i8 + 1, 1).ok()?);
    }
    let mut numbers = lower.split(['-', '/']).map(str::parse::<i16>);
    if let Some(Ok(year @ 1970..=9999)) = numbers.next() {
        return match (numbers.next(), numbers.next()) {
            (None, _) => between(Date::new(year, 1, 1).ok()?, Date::new(year + 1, 1, 1).ok()?),
            (Some(Ok(number)), None) => month(Date::new(year, number.try_into().ok()?, 1).ok()?),
            _ => None,
        };
    }
    let monday = today.checked_sub(Span::new().days(today.weekday().to_monday_zero_offset())).ok()?;
    match lower.as_str() {
        "yesterday" => return between(today.yesterday().ok()?, today),
        "thisweek" => return between(monday, monday.checked_add(Span::new().days(7)).ok()?),
        "prevweek" => return between(monday.checked_sub(Span::new().days(7)).ok()?, monday),
        "thismonth" => return month(today.first_of_month()),
        "prevmonth" => return month(today.first_of_month().checked_sub(Span::new().months(1)).ok()?),
        "thisyear" => return between(today.first_of_year(), Date::new(today.year() + 1, 1, 1).ok()?),
        "prevyear" => return between(Date::new(today.year() - 1, 1, 1).ok()?, today.first_of_year()),
        _ => {}
    }
    let amount = ["last", "past"].iter().find_map(|word| lower.strip_prefix(word))?;
    let (digits, unit) = amount.split_at(amount.find(|c: char| !c.is_ascii_digit())?);
    let count: i64 = if digits.is_empty() { 1 } else { digits.parse().ok()? };
    let span = Span::new();
    let span = match unit.trim_end_matches('s') {
        "sec" | "second" => span.try_seconds(count),
        "min" | "minute" => span.try_minutes(count),
        "hour" => span.try_hours(count),
        "day" => span.try_days(count),
        "week" => span.try_weeks(count),
        "month" => span.try_months(count),
        "year" => span.try_years(count),
        _ => return None,
    };
    let first = now.checked_sub(span.ok()?).ok()?;
    let is_clock = matches!(unit.trim_end_matches('s'), "sec" | "second" | "min" | "minute" | "hour");
    Some((if is_clock { seconds(&first) } else { start_of(first.date(), now)? }, seconds(now)))
}

/// `1y` ago, counted by the calendar.
pub fn parse_age(text: &str, now: &Zoned) -> Option<u64> {
    let (digits, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let count: i64 = digits.parse().ok()?;
    let span = Span::new();
    let span = match unit.to_ascii_lowercase().as_str() {
        "h" => span.try_hours(count),
        "d" => span.try_days(count),
        "w" => span.try_weeks(count),
        "m" | "mo" => span.try_months(count),
        "y" => span.try_years(count),
        _ => return None,
    };
    now.checked_sub(span.ok()?).ok().map(|z| seconds(&z))
}

/// Seconds since midnight for `13:00`, `1:00pm` or `3am`.
pub fn parse_time(text: &str) -> Option<u64> {
    let time = ["%H:%M:%S", "%H:%M", "%I:%M:%S%p", "%I:%M%p", "%I%p"].iter().find_map(|f| Time::strptime(f, text).ok())?;
    Some(time.hour() as u64 * 3600 + time.minute() as u64 * 60 + time.second() as u64)
}
