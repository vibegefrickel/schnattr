//! Formatting helpers shared by the widgets.

/// Time only for today, weekday + date within the year, full date otherwise.
pub fn fmt_when(ts: i64, offset: time::UtcOffset) -> String {
    let Ok(t) = time::OffsetDateTime::from_unix_timestamp(ts / 1000) else {
        return String::new();
    };
    let t = t.to_offset(offset);
    let today = time::OffsetDateTime::now_utc().to_offset(offset).date();
    let fmt = if t.date() == today {
        time::macros::format_description!("[hour]:[minute]")
    } else if t.year() == today.year() {
        time::macros::format_description!(
            "[weekday repr:short] [day padding:none] [month repr:short] [hour]:[minute]"
        )
    } else {
        time::macros::format_description!(
            "[day padding:none] [month repr:short] [year] [hour]:[minute]"
        )
    };
    t.format(fmt).unwrap_or_default()
}

/// Cut `s` to at most `max` terminal cells (not chars: emoji and CJK take two), marking a cut
/// with `…`. Measured per grapheme, as the terminal draws it: ❤️ is one heart, two cells.
pub fn truncate_width(s: &str, max: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation as _;
    if display_width(s) <= max {
        return s.to_owned();
    }
    let Some(room) = max.checked_sub(1) else {
        return String::new();
    };
    let mut used = 0;
    let mut cut: String = s
        .graphemes(true)
        .take_while(|g| {
            used += display_width(g);
            used <= room
        })
        .collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// `s` with each control character (newline, tab) as a space: network text that must stay on
/// one line, so the drawn line and its measure agree.
pub fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A length as minutes and seconds, `0:07`: the time of a recording and a voice message.
pub fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Terminal cells `s` occupies.
pub fn display_width(s: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(s)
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
