//! Dates and times as people say them, in the system's time zone.

use std::time::Duration;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

const DAYS: [&str; 7] = [
    "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche",
];
const MONTHS: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];

/// The present, in milliseconds since 1970.
#[must_use]
pub fn now_ms() -> u64 {
    Timestamp::now().as_millisecond().max(0) as u64
}

/// A length of time in milliseconds.
#[must_use]
pub fn whole_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn local(ms: u64) -> ZonedDateTime {
    let ms = i64::try_from(ms).unwrap_or(0);
    let at = Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH);
    at.to_zoned_datetime(TimeZone::system())
}

/// The day a moment belongs to.
#[must_use]
pub fn day(ms: u64) -> Date {
    local(ms).date()
}

/// `14:32`.
#[must_use]
pub fn clock(ms: u64) -> String {
    let at = local(ms);
    format!("{:02}:{:02}", at.hour(), at.minute())
}

/// `aujourd'hui`, `hier`, `mardi 24 décembre`, `24 décembre 2025`.
#[must_use]
pub fn day_name(day: Date, today: Date) -> String {
    let ago = today.duration_since(day).as_hours() / 24;
    let month = MONTHS[day.month() as usize - 1];
    let number = match day.day() {
        1 => "1er".to_string(),
        n => n.to_string(),
    };
    match ago {
        0 => "aujourd'hui".into(),
        1 => "hier".into(),
        _ if ago.abs() < 300 => {
            let name = DAYS[day.weekday().to_monday_zero_offset() as usize];
            format!("{name} {number} {month}")
        }
        _ => format!("{number} {month} {}", day.year()),
    }
}

/// A moment, as precisely as is useful: `14:32`, `hier à 14:32`…
#[must_use]
pub fn moment(ms: u64, now: u64) -> String {
    let (day, today) = (day(ms), day(now));
    if day == today {
        clock(ms)
    } else {
        format!("{} à {}", day_name(day, today), clock(ms))
    }
}

/// How long until, or since: `2 h`, `3 jours`.
#[must_use]
pub fn span(ms: u64) -> String {
    let minutes = ms / 60_000;
    let plural = |n: u64, one: &str| format!("{n} {one}{}", if n > 1 { "s" } else { "" });
    match minutes {
        0 => "moins d'une minute".into(),
        1..=59 => format!("{minutes} min"),
        60..=1439 => format!("{} h", minutes / 60),
        1440..=43_199 => plural(minutes / 1440, "jour"),
        43_200..=525_599 => format!("{} mois", minutes / 43_200),
        _ => plural(minutes / 525_600, "an"),
    }
}

/// A duration as a counter shows it: `4:05`, `1:02:03`.
#[must_use]
pub fn counter(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A size as people read it: `1,2 Mo`.
#[must_use]
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "octets";
    for next in ["Ko", "Mo", "Go", "To"] {
        if value < 1000.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    match unit {
        "octets" => format!("{bytes} {}", if bytes > 1 { "octets" } else { "octet" }),
        _ if value < 10.0 => format!("{value:.1} {unit}").replace('.', ","),
        _ => format!("{value:.0} {unit}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_named_from_today() {
        let today = Date::constant(2026, 12, 24);
        let name = |y, m, d| day_name(Date::constant(y, m, d), today);
        assert_eq!(name(2026, 12, 24), "aujourd'hui");
        assert_eq!(name(2026, 12, 23), "hier");
        assert_eq!(name(2026, 12, 22), "mardi 22 décembre");
        assert_eq!(name(2026, 11, 1), "dimanche 1er novembre");
        assert_eq!(name(2025, 1, 5), "5 janvier 2025");
    }

    #[test]
    fn moments_and_spans() {
        let now = now_ms();
        assert_eq!(moment(now, now), clock(now));
        assert!(moment(now - 86_400_000 * 2, now).contains(" à "));
        let minute = 60_000;
        for (ms, text) in [
            (10, "moins d'une minute"),
            (59 * minute, "59 min"),
            (120 * minute, "2 h"),
            (1440 * minute, "1 jour"),
            (4320 * minute, "3 jours"),
            (100_000 * minute, "2 mois"),
            (1_200_000 * minute, "2 ans"),
        ] {
            assert_eq!(span(ms), text);
        }
        assert!(!clock(u64::MAX).is_empty(), "nonsense does no harm");
        assert_eq!(counter(Duration::from_secs(245)), "4:05");
        assert_eq!(counter(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn sizes() {
        for (bytes, text) in [
            (0, "0 octet"),
            (999, "999 octets"),
            (1000, "1,0 Ko"),
            (1_300_000, "1,2 Mo"),
            (50 << 20, "50 Mo"),
            (3 << 30, "3,0 Go"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }
}
