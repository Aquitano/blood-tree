//! Numbers and dates as text.

use jiff::Timestamp;
use jiff::tz::TimeZone;

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64 / 1024.0;
    let mut unit = 0;
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if value < 9.995 { 2 } else if value < 99.95 { 1 } else { 0 };
    format!("{value:.decimals$} {}", UNITS[unit])
}

pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Bytes with a sign, for differences.
pub fn change(n: i64) -> String {
    let sign = match n.signum() {
        1 => "+",
        -1 => "\u{2212}",
        _ => "",
    };
    format!("{sign}{}", bytes(n.unsigned_abs()))
}

/// `1 file`, `2 files`.
pub fn counted(n: u64, one: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{} {one}{s}", count(n))
}

pub fn percent(share: f32) -> String {
    match share * 100.0 {
        p if p > 0.0 && p < 0.1 => "<0.1%".to_owned(),
        p => format!("{p:.1}%"),
    }
}

/// The local day, or nothing when the time is unknown.
pub fn date(unix_seconds: u32) -> String {
    match Timestamp::from_second(unix_seconds.into()) {
        Ok(time) if unix_seconds != 0 => time.to_zoned(TimeZone::system()).strftime("%Y-%m-%d").to_string(),
        _ => String::new(),
    }
}

/// The local day and minute, or nothing when the time is unknown.
#[cfg(windows)]
pub fn date_time(unix_seconds: u32) -> String {
    match Timestamp::from_second(unix_seconds.into()) {
        Ok(time) if unix_seconds != 0 => time.to_zoned(TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_keep_three_digits() {
        assert_eq!([0, 1023, 1024, 10_485_760, 1_072_693_248].map(bytes), ["0 B", "1023 B", "1.00 KB", "10.0 MB", "1.00 GB"]);
    }
}
