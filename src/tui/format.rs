//! Formatting helpers shared by the widgets.

use jiff::{Timestamp, ZonedDateTime, civil::Date, fmt::strtime, tz::TimeZone};

/// The time for today, the weekday and the date within the year, else the full date.
pub fn fmt_when(ts: i64, zone: &TimeZone) -> String {
    let Some(t) = zoned(ts, zone) else {
        return String::new();
    };
    let today = Timestamp::now().to_zoned_datetime(zone.clone()).date();
    let fmt = if t.date() == today {
        "%H:%M"
    } else if t.year() == today.year() {
        "%a %-d %b %H:%M"
    } else {
        "%-d %b %Y %H:%M"
    };
    strtime::format(fmt, &t).unwrap_or_default()
}

/// The age of `ts` in words, for the chat list: `just now`, `3 hours ago`, `yesterday`,
/// `2 days ago`, `3 weeks ago`, `4 months ago`, `1 year ago`.
pub fn age(ts: i64, now: Timestamp) -> String {
    let hours = (now.as_second() - ts / 1000).max(0) / 3600;
    let days = hours / 24;
    let (count, unit) = if hours < 1 {
        return "just now".to_owned();
    } else if hours < 24 {
        (hours, "hour")
    } else if days == 1 {
        return "yesterday".to_owned();
    } else if days < 7 {
        (days, "day")
    } else if days < 30 {
        (days / 7, "week")
    } else if days < 365 {
        ((days / 30).max(1), "month")
    } else {
        (days / 365, "year")
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// The time of `ts` (milliseconds) in `zone`, or `None` outside the range of jiff.
fn zoned(ts: i64, zone: &TimeZone) -> Option<ZonedDateTime> {
    Timestamp::from_second(ts / 1000)
        .ok()
        .map(|t| t.to_zoned_datetime(zone.clone()))
}

/// The day of `ts` in `zone`, for the rules of the timeline.
pub fn local_date(ts: i64, zone: &TimeZone) -> Option<Date> {
    zoned(ts, zone).map(|t| t.date())
}

/// The hour of `ts` in `zone`.
pub fn local_hour(ts: i64, zone: &TimeZone) -> i8 {
    zoned(ts, zone).map_or(0, |t| t.hour())
}

/// A recent day in words, for the rules of the timeline: `Today`, `Yesterday`, `last Monday`
/// within the last six days. For an older day, `None`: each message shows its date, so a rule
/// with a date only repeats it.
pub fn day_label(day: Date, now: Timestamp, zone: &TimeZone) -> Option<String> {
    let back = now
        .to_zoned_datetime(zone.clone())
        .date()
        .since(day)
        .ok()?
        .get_days();
    match back {
        0 => Some("Today".to_owned()),
        1 => Some("Yesterday".to_owned()),
        2..=6 => strtime::format("last %A", day).ok(),
        _ => None,
    }
}

/// `s` with each control character (newline, tab) as a space. Network text must stay on one
/// line, so that the drawn line and its measure agree.
pub fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A length as minutes and seconds, `0:07`: the time of a recording and a voice message.
pub fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Emoji that a terminal draws as text (a plain black heart) unless U+FE0F follows them.
/// Telegram sends its reactions without U+FE0F: `❤`, `✍`, `☃`, `🕊`, `🤷‍♂`.
const TEXT_DEFAULT_EMOJI: &[char] = &[
    '\u{203C}',
    '\u{2049}',
    '\u{2603}',
    '\u{2620}',
    '\u{2639}',
    '\u{263A}',
    '\u{2640}',
    '\u{2642}',
    '\u{2665}',
    '\u{261D}',
    '\u{270C}',
    '\u{270D}',
    '\u{2714}',
    '\u{2716}',
    '\u{2763}',
    '\u{2764}',
    '\u{1F54A}',
];

/// `emoji` in emoji style: U+FE0F after each emoji that a terminal draws as text by default, so
/// `❤` shows as the red heart `❤️`. Reactions of all networks compare in this form.
pub fn emoji_style(emoji: &str) -> String {
    let mut out = String::with_capacity(emoji.len() + 3);
    let mut chars = emoji.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        let selected = chars
            .peek()
            .is_some_and(|n| matches!(n, '\u{FE0E}' | '\u{FE0F}'));
        if TEXT_DEFAULT_EMOJI.contains(&c) && !selected {
            out.push('\u{FE0F}');
        }
    }
    out
}
