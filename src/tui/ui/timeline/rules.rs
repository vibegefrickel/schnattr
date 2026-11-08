//! The dim rules of the timeline: the day, and the hour in a busy day, above the first message
//! of it.

use ratatui::{Frame, layout::Alignment, layout::Rect, widgets::Paragraph};

use crate::{
    model::Message,
    tui::{
        format::{day_label, local_date, local_hour},
        frame::{dim, display_width},
    },
};

/// A day with more loaded messages than this gets a rule at each hour too.
const BUSY_DAY: usize = 30;

/// The empty columns at each side of a rule, so the rule does not touch the dividers.
const RULE_MARGIN: u16 = 4;

/// The rows of a day rule: the rule and one empty line under it. The empty line over it is the
/// gap after the message before.
pub(super) const DAY_RULE_ROWS: u16 = 2;

/// Draw a rule with `label` in the first row of `area`, inside the margin. `clip_top` is the
/// number of rows above `area` that scrolled away: then the rule row is gone, and nothing draws.
pub(super) fn draw_rule(f: &mut Frame<'_>, area: Rect, label: &str, clip_top: u16) {
    if clip_top > 0 || area.height == 0 {
        return;
    }
    let margin = if area.width > 4 * RULE_MARGIN {
        RULE_MARGIN
    } else {
        0
    };
    let width = area.width - 2 * margin;
    let row = Rect::new(area.x + margin, area.y, width, 1);
    f.render_widget(rule(width, label), row);
}

/// A dim rule across `width` columns with `label` in its middle.
fn rule(width: u16, label: &str) -> Paragraph<'static> {
    let sides = usize::from(width).saturating_sub(display_width(label));
    let (left, right) = ("─".repeat(sides / 2), "─".repeat(sides - sides / 2));
    Paragraph::new(format!("{left}{label}{right}"))
        .alignment(Alignment::Center)
        .style(dim())
}

/// The day of each loaded message and how many messages each day has, for the rules.
pub(super) struct Rules {
    days: Vec<Option<time::Date>>,
    per_day: std::collections::HashMap<time::Date, usize>,
    now: time::OffsetDateTime,
    offset: time::UtcOffset,
}

impl Rules {
    pub(super) fn new(
        messages: &[Message],
        now: time::OffsetDateTime,
        offset: time::UtcOffset,
    ) -> Self {
        let days: Vec<Option<time::Date>> =
            messages.iter().map(|m| local_date(m.ts, offset)).collect();
        let mut per_day = std::collections::HashMap::new();
        for day in days.iter().flatten() {
            *per_day.entry(*day).or_insert(0) += 1;
        }
        Self {
            days,
            per_day,
            now,
            offset,
        }
    }

    /// The rule above message `idx`. If the message is the first of its day, the rule has the
    /// day. In a busy day, if the message is the first of its hour, the rule also has the hour.
    pub(super) fn before(&self, idx: usize, messages: &[Message]) -> Option<String> {
        let day = self.days[idx]?;
        let busy = self.per_day.get(&day).is_some_and(|n| *n > BUSY_DAY);
        let hour = local_hour(messages[idx].ts, self.offset);
        let new_day = idx == 0 || self.days[idx - 1] != Some(day);
        let new_hour = busy && (new_day || local_hour(messages[idx - 1].ts, self.offset) != hour);
        if !new_day && !new_hour {
            return None;
        }
        let label = day_label(day, self.now, self.offset)?;
        Some(if busy {
            format!("{label}, {hour:02}:00")
        } else {
            label
        })
    }
}
