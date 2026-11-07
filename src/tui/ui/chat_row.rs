//! The second row of one chat, which the list and the chat header share: the markers, the age
//! of the newest activity and the network, `󰏫  4 days ago on 󰭹`.

use ratatui::{
    style::Style,
    text::{Line, Span},
};

use super::{
    draft_marker, muted_marker, network_color, network_label, pinned_marker, unlisted_marker,
};
use crate::{
    config::Icons,
    model::Conversation,
    tui::format::{age, display_width, truncate_width},
};

/// The second row of `c` in `style`, cut to `width`: one function, so the list and the header
/// can never differ. A short row is cut from its end, so the markers stay longest.
pub(super) fn second_row(
    icons: Icons,
    c: &Conversation,
    now: time::OffsetDateTime,
    style: Style,
    width: usize,
) -> Line<'static> {
    let shown = markers(icons, c);
    let markers = match shown.trim_start() {
        "" => String::new(),
        shown => format!("{shown}  "),
    };
    let when = format!("{} on ", age(c.last_activity, now));
    let network = network_label(icons, c.network).trim_end().to_owned();
    let pieces = [
        (markers, style),
        (when, style),
        (network, style.fg(network_color(c.network))),
    ];
    let mut room = width;
    let mut spans = Vec::new();
    for (text, piece_style) in pieces {
        if room == 0 {
            break;
        }
        let text = truncate_width(&text, room);
        room = room.saturating_sub(display_width(&text));
        spans.push(Span::styled(text, piece_style));
    }
    Line::from(spans)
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
