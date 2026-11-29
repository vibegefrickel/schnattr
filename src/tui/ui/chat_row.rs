//! The second row of one chat, which the list and the chat header share. At the left, it has
//! the network and the age of the newest activity (`󰭹  4 days ago`). At the right edge, it has
//! the markers.

use jiff::{Timestamp, tz::TimeZone};
use ratatui::{style::Style, text::Span};
use tuilibr::time::{AgeStyle, age_in};

use super::{
    draft_marker, muted_marker, network_color, network_label, pinned_marker, unlisted_marker,
};
use crate::{config::Icons, model::Conversation, tui::app::App};

/// The second row of a chat, before it is placed: one builder, so the list and the header can
/// never differ.
pub(super) struct SecondRow {
    /// The network and the age, which give way first in a narrow row.
    pub(super) left: Vec<Span<'static>>,
    /// The markers for the right edge with one column of padding. If the chat carries none, the
    /// text is empty.
    pub(super) icons: Vec<Span<'static>>,
}

impl SecondRow {
    /// The texts of the second row of `c` in `style`. Unless `plain` is set, the network glyph
    /// keeps its color. On the gray ground of the selected row, a colored glyph is a colored
    /// block.
    pub(super) fn of(app: &App, c: &Conversation, style: Style, plain: bool) -> Self {
        let icons = app.cfg.icons;
        let network = network_label(icons, c.network).trim().to_owned();
        let network_style = if plain {
            style
        } else {
            style.fg(network_color(c.network))
        };
        let left = vec![
            Span::styled(network, network_style),
            Span::styled(
                format!(
                    "  {}",
                    activity_age(c.last_activity, (app.now)(), &app.zone)
                ),
                style,
            ),
        ];
        let shown = markers(icons, c);
        let icons = match shown.trim_start() {
            "" => Vec::new(),
            // One column of padding, so the last glyph keeps off the divider and the screen
            // edge. Terminals often draw Nerd Font glyphs wider than one cell.
            shown => vec![Span::styled(format!("{shown} "), style)],
        };
        Self { left, icons }
    }
}

/// The age of the newest activity (`ms`, milliseconds) in words, because the list reads
/// `yesterday` in the calendar days of `zone`. A time outside the range of jiff reads `just now`.
fn activity_age(ms: i64, now: Timestamp, zone: &TimeZone) -> String {
    age_in(
        Timestamp::from_millisecond(ms).unwrap_or(now),
        now,
        zone,
        AgeStyle::Yesterday,
    )
}

/// What a chat carries beyond its name: draft, pinned, muted and unlisted markers, in that
/// order, each after a space.
pub(super) fn markers(icons: Icons, c: &Conversation) -> String {
    [
        (c.draft.is_some(), draft_marker(icons)),
        (c.pinned, pinned_marker(icons)),
        (c.muted, muted_marker(icons)),
        (c.unlisted, unlisted_marker(icons)),
    ]
    .into_iter()
    .filter_map(|(on, marker)| on.then_some(marker))
    .collect()
}
