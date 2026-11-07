//! The status bar, right under the chat list and the chat, as the status line of vim. From
//! left to right: the mode block, the network tabs, then centered the status text while the
//! omnibox cannot show it and the hint of the mode, at the right the chat, the unread total
//! and the date and time, and at the right edge the icons of the run (the bell of the
//! notifications, the daemon link; green or red). Parts are set apart by two spaces, never
//! by a divider.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use unicode_width::UnicodeWidthStr as _;

use super::{composer, state_color};
use crate::{
    config::{Icons, Notifications},
    model::{Network, SearchScope},
    tui::{
        App, ComposerMode,
        actions::QUICK_REACTIONS,
        app::{Mode, Search},
        command,
        format::{clock, display_width, one_line, truncate_width},
    },
};

/// Separates the parts of the hint and the groups at the right edge: room, no divider.
const SEPARATOR: &str = "  ";

/// How many characters of the replied-to message or of the poll question the hint shows.
const REPLY_PREVIEW_CHARS: usize = 30;

/// How many cells of the title of the chat the right edge shows.
const TITLE_CELLS: usize = 40;

/// The bar, left to right: the mode block, the tabs, the middle (the status text, then the
/// hint) centered in the free room, the right edge and the icons of the run at the end. The
/// right edge gives up its groups from the left when the middle does not fit whole, and keeps
/// the time whole as long as the bar has room: the tabs give way to the icons and the time.
/// Returns where the tabs landed, for the mouse.
pub fn draw_bar(f: &mut Frame<'_>, app: &App, area: Rect) -> Vec<(Rect, Option<Network>)> {
    let mode = app.mode();
    let block = mode_block(app, mode, area.width);
    let icons = icons(app);
    let cells = |spans: &[Span<'_>]| {
        u16::try_from(spans.iter().map(Span::width).sum::<usize>()).unwrap_or(u16::MAX)
    };
    let block_cells = cells(std::slice::from_ref(&block));
    let groups = right_groups(app);
    let time = groups.last().map_or(0, |g| padded(g).width());
    // The tabs get what the mode block, the icons of the run and the time leave, so the icons
    // and the time stay whole; `H` and `L` reach the tabs that are left out.
    let tabs_room = area
        .width
        .saturating_sub(block_cells)
        .saturating_sub(cells(&icons))
        .saturating_sub(u16::try_from(time).unwrap_or(u16::MAX));
    let tabs_from = area.x.saturating_add(block_cells);
    let (tabs, hits) = tabs(app, Rect::new(tabs_from, area.y, tabs_room, 1));
    let mut spans = vec![block];
    spans.extend(tabs);
    let used: usize = spans.iter().chain(&icons).map(Span::width).sum();
    let width = usize::from(area.width).saturating_sub(used);
    let status = status_part(app);
    let hint = hint(app, mode);
    let middle_full =
        status.as_deref().map_or(0, |s| padded(s).width()) + padded(&hint.join(SEPARATOR)).width();
    let right = fit_right(
        groups,
        width.saturating_sub(middle_full).max(time).min(width),
    );
    let mut room = width.saturating_sub(right.width());
    let mut middle = Vec::with_capacity(2);
    if let Some(status) = status {
        let text = fit_parts(&[status], room);
        room = room.saturating_sub(text.width());
        middle.push(Span::styled(text, status_style(app)));
    }
    middle.push(Span::raw(fit_parts(&hint, room)));
    // The middle sits in the center of what the sides leave.
    let free = width
        .saturating_sub(right.width())
        .saturating_sub(middle.iter().map(Span::width).sum::<usize>());
    spans.push(Span::raw(" ".repeat(free / 2)));
    spans.extend(middle);
    spans.push(Span::raw(" ".repeat(free - free / 2)));
    spans.push(Span::styled(right, Style::default().fg(Color::White)));
    spans.extend(icons);
    f.render_widget(Paragraph::new(Line::from(spans)).style(bar()), area);
    hits
}

/// The icons of the run at the right edge, always there, green while all is as usual and red
/// when not: the bell of the notifications, then the daemon link. Each nerd glyph gets its
/// trailing space, as the tabs do.
fn icons(app: &App) -> Vec<Span<'static>> {
    let on = app.notifications != Notifications::Off;
    let bell = match (app.cfg.icons, on) {
        (Icons::Nerd, true) => " \u{F009A} ",  // md-bell
        (Icons::Nerd, false) => " \u{F009B} ", // md-bell_off
        (Icons::Text, true) => " notify ",
        (Icons::Text, false) => " quiet ",
    };
    let daemon = match (app.cfg.icons, app.daemon_linked) {
        (Icons::Nerd, true) => " \u{F0318} ",  // md-lan_connect
        (Icons::Nerd, false) => " \u{F0319} ", // md-lan_disconnect
        (Icons::Text, true) => " daemon ",
        (Icons::Text, false) => " no daemon ",
    };
    vec![
        Span::styled(bell, state(on)),
        Span::styled(daemon, state(app.daemon_linked)),
    ]
}

/// Green while fine, red when not.
fn state(fine: bool) -> Style {
    Style::default().fg(if fine { Color::Green } else { Color::Red })
}

/// One tab for All, then one per network, in the color of the connection state of the network;
/// the current one bold on the dark gray ground of a selected row. A tab that does not fit
/// the width is left out.
fn tabs(app: &App, area: Rect) -> (Vec<Span<'static>>, Vec<(Rect, Option<Network>)>) {
    let mut spans = Vec::new();
    let mut hits = Vec::new();
    let mut x = area.x;
    for tab in app.tabs() {
        let label = tab_label(app.cfg.icons, tab);
        let w = u16::try_from(display_width(&label)).unwrap_or(u16::MAX);
        if x.saturating_add(w) > area.right() {
            break;
        }
        // All is always "connected": it only differs from the others when it is selected.
        let color = match tab {
            None => Color::Green,
            Some(n) => app.network_state(n).map_or(Color::Reset, state_color),
        };
        let mut style = Style::default().fg(color);
        if tab == app.tab {
            // The ground of the selected chat row in the unfocused list, not reverse video:
            // a block in the state color would sit next to the block of the mode.
            style = style.bg(Color::DarkGray).add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(label, style));
        hits.push((Rect::new(x, area.y, w, 1), tab));
        x += w;
    }
    (spans, hits)
}

/// The globe for All, the network glyph (or name) for the rest, one space on each side. A
/// nerd glyph gets one more space after it: a terminal draws the glyph over the empty cell
/// that follows it (ghostty, kitty), so the glyph takes two cells and sits between one space
/// on each side. With one space, it would sit against the mode block.
fn tab_label(icons: Icons, tab: Option<Network>) -> String {
    match (icons, tab) {
        (Icons::Nerd, None) => " \u{F0AC}  ".to_owned(), // fa-globe
        (Icons::Text, None) => " all ".to_owned(),
        (Icons::Nerd, Some(n)) => format!(" {}  ", n.icon()),
        (Icons::Text, Some(n)) => format!(" {} ", n.name()),
    }
}

/// The ground of the bar, as the status line of vim: the black of the palette, which a theme
/// sets a step above the background, with the secondary text color on it. Not the bright
/// black: most palettes use it for dimmed text, and text on it has no contrast.
fn bar() -> Style {
    Style::default().fg(Color::Gray).bg(Color::Black)
}

/// The status text on the bar: the alerts in red, a notice in the text color of the bar.
fn status_style(app: &App) -> Style {
    if app.status.alerts_shown() {
        Style::default().fg(Color::Red)
    } else {
        Style::default()
    }
}

/// A group of the bar: one space on each side.
fn padded(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!(" {text} ")
    }
}

/// The color of the mode block, from the semantic families of a vim status line: the accent
/// for NORMAL, ok for INSERT, the selection blue for the modes that look through the chats,
/// the command yellow, the hint cyan for the other inputs and the error red for a question and
/// a recording. Only the normal palette, so the theme of the terminal picks the shades.
fn mode_color(mode: Mode) -> Color {
    match mode {
        Mode::Normal => Color::Red,
        Mode::Insert => Color::LightGreen,
        Mode::Filter | Mode::Search => Color::Blue,
        Mode::Command => Color::Yellow,
        Mode::Edit | Mode::React | Mode::Vote | Mode::Attach => Color::LightCyan,
        Mode::Confirm | Mode::Record => Color::LightRed,
    }
}

/// The mode block: the background color of the terminal on the mode color (bold reverse
/// video), one space of padding, one letter on a narrow screen. A recording shows its time:
/// `● 0:07`, narrow `●7`. While ffmpeg finishes the file: `■ 0:07 stopping`, narrow `■7`.
fn mode_block(app: &App, mode: Mode, width: u16) -> Span<'static> {
    let narrow = width < super::NARROW_BELOW;
    let recorded = match app.composer.mode {
        ComposerMode::Record { seconds, stopping } if mode == Mode::Record => {
            Some((seconds, stopping))
        }
        _ => None,
    };
    let text = match recorded {
        Some((seconds, false)) if narrow => format!(" ●{seconds} "),
        Some((seconds, true)) if narrow => format!(" ■{seconds} "),
        Some((seconds, false)) => format!(" ● {} ", clock(seconds)),
        Some((seconds, true)) => format!(" ■ {} stopping ", clock(seconds)),
        None if narrow => format!(" {} ", mode.letter()),
        None => format!(" {} ", mode.name()),
    };
    // The ground of the bar must not show through the reversed block.
    Span::styled(
        text,
        Style::default()
            .fg(mode_color(mode))
            .bg(Color::Reset)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD),
    )
}

/// The parts as they fit `room`: the last parts go first, then the rest is cut.
fn fit_parts(parts: &[String], room: usize) -> String {
    let inner = room.saturating_sub(2);
    let mut kept = parts.len();
    while kept > 1 && parts[..kept].join(SEPARATOR).width() > inner {
        kept -= 1;
    }
    let text = parts[..kept].join(SEPARATOR);
    if text.is_empty() {
        return text;
    }
    padded(&truncate_width(&text, inner))
}

/// The groups at the right edge as they fit `room`: the first groups go first, and the last
/// one (the time) stays, cut if it must.
fn fit_right(mut groups: Vec<String>, room: usize) -> String {
    while groups.len() > 1 && padded(&groups.join(SEPARATOR)).width() > room {
        groups.remove(0);
    }
    let text = groups.join(SEPARATOR);
    padded(&truncate_width(&text, room.saturating_sub(2)))
}

/// The right edge: the chat with its network, the unread total, the date and the time.
fn right_groups(app: &App) -> Vec<String> {
    let mut groups = Vec::with_capacity(3);
    if let Some(conv) = app.open_conv().or_else(|| app.selected_conv()) {
        let title = truncate_width(&one_line(&conv.title), TITLE_CELLS);
        groups.push(format!("{}: {title}", conv.network.title()));
    }
    let unread: u32 = app
        .convs
        .iter()
        .filter(|c| !c.muted)
        .map(|c| c.unread)
        .sum();
    if unread > 0 {
        groups.push(format!("{unread} unread"));
    }
    groups.push(when(app));
    groups
}

/// The date and the time: `Wed 5 Nov 17:42`.
fn when(app: &App) -> String {
    let now = (app.now)().to_offset(app.offset);
    let fmt = time::macros::format_description!(
        "[weekday repr:short] [day padding:none] [month repr:short] [hour]:[minute]"
    );
    now.format(fmt).unwrap_or_default()
}

/// The status text as the first part of the middle, while the omnibox cannot show it.
fn status_part(app: &App) -> Option<String> {
    (!app.status.text.is_empty() && !composer::shows_status(app))
        .then(|| one_line(&app.status.text))
}

/// The parts of the hint: what the typed text works on and what enter does. The composer
/// modes have one part, the title.
fn hint(app: &App, mode: Mode) -> Vec<String> {
    match mode {
        Mode::Search => app
            .search
            .as_ref()
            .map_or_else(Vec::new, |s| search_parts(app, s)),
        Mode::Filter => vec![
            format!("{} matches", app.sidebar_items().len()),
            "enter opens".to_owned(),
        ],
        Mode::Command => command_parts(app),
        Mode::Vote => vote_parts(app),
        Mode::Record if stopping(app) => vec!["finishing the recording".to_owned()],
        Mode::Record => vec!["enter sends".to_owned(), "esc cancels".to_owned()],
        _ => Some(title(app))
            .filter(|t| !t.is_empty())
            .into_iter()
            .collect(),
    }
}

/// The title says what enter will do: the mode, or the message being replied to.
fn title(app: &App) -> String {
    match &app.composer.mode {
        ComposerMode::Attach => {
            "attach: path to a file, tab completes, enter sends, esc cancels".to_owned()
        }
        ComposerMode::React { .. } => format!(
            "react: type an emoji, 1–6 quick picks ({})",
            QUICK_REACTIONS.join(" ")
        ),
        ComposerMode::Edit { .. } => "edit message, enter saves".to_owned(),
        ComposerMode::Vote { message_id } => vote_title(app, message_id),
        // The hint has parts of its own (`hint`).
        ComposerMode::Record { .. } => String::new(),
        ComposerMode::Write => match &app.composer.reply_to {
            Some(reply) => reply_title(app, reply),
            None => String::new(),
        },
    }
}

/// The message being replied to; the target of a restored draft can lie outside the loaded
/// page. The reply is sent all the same, so the title is never hidden.
fn reply_title(app: &App, reply: &str) -> String {
    let Some(m) = app.timeline.messages.iter().find(|m| m.id == reply) else {
        return "replying to (not loaded)".to_owned();
    };
    let first_line: String = m
        .body
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(REPLY_PREVIEW_CHARS)
        .collect();
    format!("replying to {}: {first_line}", m.sender)
}

/// ffmpeg finishes the file of a recording, and no key acts.
fn stopping(app: &App) -> bool {
    matches!(
        app.composer.mode,
        ComposerMode::Record { stopping: true, .. }
    )
}

/// The poll, the keys, then the options by number; on a short line the last options drop
/// first, so the keys stay in view.
fn vote_parts(app: &App) -> Vec<String> {
    let ComposerMode::Vote { message_id } = &app.composer.mode else {
        return Vec::new();
    };
    let options = app
        .timeline
        .messages
        .iter()
        .find(|m| &m.id == message_id)
        .and_then(|m| m.poll.as_ref())
        .map(|p| p.options.as_slice())
        .unwrap_or_default();
    let numbered = options
        .iter()
        .enumerate()
        .map(|(i, option)| format!("{} {}", i + 1, one_line(option)));
    [
        vote_title(app, message_id),
        "enter votes, empty takes back".to_owned(),
    ]
    .into_iter()
    .chain(numbered)
    .collect()
}

/// The poll that the numbers vote on, and whether it takes one option or several.
fn vote_title(app: &App, message_id: &str) -> String {
    let Some(m) = app.timeline.messages.iter().find(|m| m.id == message_id) else {
        return "vote (poll not loaded)".to_owned();
    };
    let picks = if m.poll.as_ref().is_some_and(|p| p.allow_multiple) {
        "numbers"
    } else {
        "one number"
    };
    let question: String = m
        .body
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(REPLY_PREVIEW_CHARS)
        .collect();
    format!("vote, {picks}: {question}")
}

/// The names Tab listed, else the commands that match what is typed so far.
fn command_parts(app: &App) -> Vec<String> {
    let Some(line) = &app.command else {
        return Vec::new();
    };
    let names = if line.candidates.is_empty() && !line.text.contains([' ', '!']) {
        command::candidates(&line.text)
    } else {
        line.candidates.clone()
    };
    if names.is_empty() {
        Vec::new()
    } else {
        vec![names.join(SEPARATOR)]
    }
}

/// What is searched, so a scoped search with no hits is not mistaken for none, then the keys.
fn search_parts(app: &App, search: &Search) -> Vec<String> {
    let scope = match &search.scope {
        SearchScope::All => "all chats".to_owned(),
        SearchScope::Network(n) => n.title().to_owned(),
        SearchScope::Conversation(conv) => format!("in {}", app.conv_title(conv)),
    };
    let keys: Vec<String> = if search.editing {
        vec!["enter searches".to_owned(), "esc closes".to_owned()]
    } else {
        vec![
            format!("{} results", search.results.len()),
            "enter opens".to_owned(),
            "/ edits".to_owned(),
            "esc closes".to_owned(),
        ]
    };
    std::iter::once(scope).chain(keys).collect()
}

#[cfg(test)]
mod tests {
    use super::{fit_parts, fit_right};

    fn parts(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| (*t).to_owned()).collect()
    }

    #[test]
    fn the_middle_drops_its_last_parts_first_and_then_cuts() {
        let p = parts(&["scope", "enter opens", "esc closes"]);
        assert_eq!(fit_parts(&p, 40), " scope  enter opens  esc closes ");
        assert_eq!(fit_parts(&p, 24), " scope  enter opens ");
        assert_eq!(fit_parts(&p, 6), " sco… ");
        assert_eq!(fit_parts(&[], 40), "");
    }

    #[test]
    fn the_right_edge_drops_its_first_groups_and_keeps_the_time() {
        let g = parts(&["Signal: Alice", "3 unread", "Thu 16 Nov 22:13"]);
        assert_eq!(
            fit_right(g.clone(), 60),
            " Signal: Alice  3 unread  Thu 16 Nov 22:13 "
        );
        assert_eq!(fit_right(g.clone(), 30), " 3 unread  Thu 16 Nov 22:13 ");
        assert_eq!(fit_right(g.clone(), 20), " Thu 16 Nov 22:13 ");
        assert_eq!(fit_right(g, 10), " Thu 16… ");
    }
}
