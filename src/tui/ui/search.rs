//! Full-text search view that replaces the chat area while a search is open.

use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{List, ListItem, ListState},
};

use super::network_label;
use crate::tui::{
    App,
    format::fmt_when,
    frame::{dim, display_width, selection, truncate_width},
};

/// Draws the results in the right pane. When a chat is open, they sit below the chat header.
/// The query is in the omnibox, and its hints are in the status bar. Returns the area of the
/// result list and its first visible row, for the mouse.
pub(super) fn draw(f: &mut Frame<'_>, app: &App, area: Rect) -> (Rect, usize) {
    let Some(search) = &app.search else {
        return (Rect::default(), 0);
    };
    if area.height < 1 || area.width < 3 {
        return (Rect::default(), 0);
    }
    let list_area = area;
    // No frame: the shared lines in `ui::draw` frame the chat area. One column of space on each
    // side, as the timeline has.
    let inner = Rect::new(
        list_area.x + 1,
        list_area.y,
        list_area.width.saturating_sub(2),
        list_area.height,
    );
    let width = inner.width as usize;
    let items: Vec<ListItem<'_>> = search
        .results
        .iter()
        .map(|m| {
            let (net, title) = match app.convs.iter().find(|c| c.id == m.conv) {
                Some(c) => (network_label(app.cfg.icons, c.network), c.title.as_str()),
                None => ("? ".to_owned(), m.conv.remote.as_str()),
            };
            let head = format!("{} {}{}  ", fmt_when(m.ts, &app.zone), net, title);
            let excerpt = truncate_width(
                &format!("{}: {}", m.sender, m.body.replace('\n', " ")),
                width.saturating_sub(display_width(&head) + 1),
            );
            ListItem::new(Line::from(vec![
                Span::styled(head, dim()),
                Span::raw(excerpt),
            ]))
        })
        .collect();
    let list = List::new(items).highlight_style(selection());
    let mut state = ListState::default().with_selected(Some(search.sel));
    f.render_stateful_widget(list, inner, &mut state);
    (inner, state.offset())
}
