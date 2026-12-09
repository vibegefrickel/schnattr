//! The status bar, right under the chat list and the chat, as the status line of vim. From
//! left to right: the mode block, the network tabs, then centered the status text while the
//! omnibox cannot show it and the hint of the mode, at the right the chat, the unread total
//! and the date and time, and at the right edge the icons of the run (the bell of the
//! notifications, the daemon link, green or red). Two spaces set the parts apart, never a
//! divider.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Span,
};
use tuilibr::time::{LengthStyle, bar_time, media_length};

use super::{composer, state_color};
use crate::{
    config::{Icons, Notifications},
    model::{Network, SearchScope},
    tui::{
        App, ComposerMode,
        actions::QUICK_REACTIONS,
        app::{Mode, Search},
        command,
        format::one_line,
        frame::{self, BarText, BarView, ModeView, SEPARATOR, truncate_width, unfocused_selection},
        keys::PREFIX_KEYS,
        mention,
    },
};

/// How many characters of the replied-to message or of the poll question the hint shows.
const REPLY_PREVIEW_CHARS: usize = 30;

/// How many cells of the title of the chat the right edge shows.
const TITLE_CELLS: usize = 40;

/// The bar, left to right: the mode block, the tabs, the middle (the status text, then the
/// hint) centered in the free room, the right edge and the icons of the run at the end. The
/// right edge gives up its groups from the left when the middle does not fit whole, and keeps
/// the time whole as long as the bar has room: the tabs give way to the icons and the time.
/// Returns where the tabs landed, for the mouse. On a narrow bar, the tabs scroll so that the
/// current tab shows, and `H` and `L` reach the others.
pub(super) fn draw_bar(f: &mut Frame<'_>, app: &App, area: Rect) -> Vec<(Rect, Option<Network>)> {
    let mode = app.mode();
    let mut middle = Vec::with_capacity(2);
    if let Some(status) = status_part(app) {
        middle.push(BarText {
            parts: vec![status],
            style: status_style(app),
            keep_end: false,
        });
    }
    // The typed input lives in the omnibox, so no part of the bar grows at its end. After a
    // prefix key, the hint names the keys that can follow.
    middle.push(
        app.prefix
            .and_then(|prefix| frame::prefix_hint(&PREFIX_KEYS, prefix, Style::default()))
            .unwrap_or_else(|| BarText {
                parts: hint(app, mode),
                style: Style::default(),
                keep_end: false,
            }),
    );
    let view = BarView {
        mode: mode_view(app, mode),
        left: tabs(app),
        middle,
        right: right_groups(app),
        time: bar_time(&(app.now)().to_zoned_datetime(app.zone.clone())),
        icons: icons(app),
    };
    let tabs = app.tabs();
    let current = tabs.iter().position(|tab| *tab == app.tab).unwrap_or(0);
    let places = frame::draw_bar(f, view, area, current);
    places.into_iter().zip(tabs).collect()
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

/// One tab for All, then one per network, in the color of the connection state of the network.
/// The current one is bold on the dark gray ground of a selected row. The bar leaves out a tab
/// that does not fit.
fn tabs(app: &App) -> Vec<Span<'static>> {
    app.tabs()
        .into_iter()
        .map(|tab| {
            // All is always "connected": it only differs from the others when it is selected.
            let color = match tab {
                None => Color::Green,
                Some(n) => app.network_state(n).map_or(Color::Reset, state_color),
            };
            let mut style = Style::default().fg(color);
            if tab == app.tab {
                // The ground of the selected chat row in the unfocused list, not reverse video:
                // a block in the state color sits next to the block of the mode.
                style = style
                    .patch(unfocused_selection())
                    .add_modifier(Modifier::BOLD);
            }
            Span::styled(tab_label(app.cfg.icons, tab), style)
        })
        .collect()
}

/// The globe for All, the network glyph (or name) for the rest, one space on each side. A
/// nerd glyph gets one more space after it: a terminal draws the glyph over the empty cell
/// that follows it (ghostty, kitty), so the glyph takes two cells and sits between one space
/// on each side. With one space, it sits against the mode block.
fn tab_label(icons: Icons, tab: Option<Network>) -> String {
    match (icons, tab) {
        (Icons::Nerd, None) => " \u{F0AC}  ".to_owned(), // fa-globe
        (Icons::Text, None) => " all ".to_owned(),
        (Icons::Nerd, Some(n)) => format!(" {}  ", n.icon()),
        (Icons::Text, Some(n)) => format!(" {} ", n.name()),
    }
}

/// The status text on the bar: the alerts in red, a notice in the text color of the bar.
fn status_style(app: &App) -> Style {
    if app.status.alerts_shown() {
        frame::alert()
    } else {
        Style::default()
    }
}

/// The color of the mode block, from the semantic families of a vim status line: the accent
/// for NORMAL, ok for INSERT, the selection blue for the modes that look through the chats,
/// the command yellow, the hint cyan for the other inputs and the error red for a question and
/// a recording. Only the normal palette, so the theme of the terminal picks the shades.
const fn mode_color(mode: Mode) -> Color {
    match mode {
        Mode::Normal => Color::Red,
        Mode::Insert => Color::LightGreen,
        Mode::Filter | Mode::Search => Color::Blue,
        Mode::Command => Color::Yellow,
        Mode::Edit | Mode::React | Mode::Vote | Mode::Attach => Color::LightCyan,
        Mode::Confirm | Mode::Record => Color::LightRed,
    }
}

/// The mode block: its name, one letter on a narrow screen. A recording shows its time:
/// `● 0:07`, narrow `●7`. While ffmpeg finishes the file: `■ 0:07 stopping`, narrow `■7`.
fn mode_view(app: &App, mode: Mode) -> ModeView {
    let recorded = match app.composer.mode {
        ComposerMode::Record { seconds, stopping } if mode == Mode::Record => {
            Some((seconds, stopping))
        }
        _ => None,
    };
    let (name, short_name) = match recorded {
        Some((seconds, false)) => (
            format!("● {}", media_length(seconds, LengthStyle::Minutes)),
            format!("●{seconds}"),
        ),
        Some((seconds, true)) => (
            format!("■ {} stopping", media_length(seconds, LengthStyle::Minutes)),
            format!("■{seconds}"),
        ),
        None => (mode.name().to_owned(), mode.letter().to_string()),
    };
    ModeView {
        name,
        short_name,
        color: mode_color(mode),
    }
}

/// The right edge before the time: the chat with its network and the unread total.
fn right_groups(app: &App) -> Vec<String> {
    let mut groups = Vec::with_capacity(2);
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
    groups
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
        Mode::Insert => {
            mention::shown(app).map_or_else(|| title_parts(app), |list| mention_parts(&list))
        }
        _ => title_parts(app),
    }
}

/// The title as the one part, or no part for an empty title.
fn title_parts(app: &App) -> Vec<String> {
    Some(title(app))
        .filter(|t| !t.is_empty())
        .into_iter()
        .collect()
}

/// The names of the mention list after "@", the selected one in brackets. The bar cuts the
/// names that do not fit, so the parts start two names before the selection.
fn mention_parts(list: &mention::Shown<'_>) -> Vec<String> {
    let mut parts: Vec<String> = list
        .names
        .iter()
        .enumerate()
        .skip(list.sel.saturating_sub(2))
        .map(|(i, name)| match one_line(name) {
            name if i == list.sel => format!("[{name}]"),
            name => name,
        })
        .collect();
    if let Some(first) = parts.first_mut() {
        first.insert_str(0, "@ ");
    }
    parts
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

/// The message that the reply answers. The target of a restored draft can lie outside the
/// loaded page. The reply goes out all the same, so the title is never hidden.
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
const fn stopping(app: &App) -> bool {
    matches!(
        app.composer.mode,
        ComposerMode::Record { stopping: true, .. }
    )
}

/// The poll, the keys, then the options by number. On a short line the last options drop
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
        .map_or_default(|p| p.options.as_slice());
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
    let names = if line.candidates.is_empty() {
        frame::command_candidates(&command::COMMANDS, line.field.text())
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
