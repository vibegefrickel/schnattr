//! The chat area: header (picture, name, the second row of the list, state, members) above the
//! timeline.

use std::collections::HashMap;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{chat_row::SecondRow, pictures::ChatPicture, timeline};
use crate::{
    model::{ConvKind, Conversation, Message},
    tui::{
        App,
        format::one_line,
        frame::{
            self, HEADER_ROWS, Pictures, dim, display_width, spans_width, spread, truncate_width,
        },
    },
};

/// The chat header, its rule and the timeline, without a frame: the shared lines in `ui::draw`
/// frame them. Returns the area below the rule, so the box of the maximal layout can join the
/// rule.
pub(super) fn draw_main(f: &mut Frame<'_>, app: &mut App, area: Rect) -> Option<Rect> {
    let below = draw_top(f, app, area)?;
    // In the minimal layout, one empty row between the last message and the status bar.
    let [timeline, _gap] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(super::spare_rows(app)),
    ])
    .areas(below);
    timeline::draw(f, app, timeline);
    Some(below)
}

/// The header and its rule, for the timeline and the search results alike. Returns the area
/// below the rule.
pub(super) fn draw_top(f: &mut Frame<'_>, app: &mut App, area: Rect) -> Option<Rect> {
    let conv = app
        .open
        .as_ref()
        .and_then(|id| app.convs.iter().find(|c| &c.id == id));
    let picture = conv.map(ChatPicture::of);
    let draw_header = if super::chat_dimmed(app) {
        frame::draw_dimmed_header
    } else {
        frame::draw_header
    };
    let mut placed = picture
        .as_ref()
        .map(|picture| picture.with(&mut app.images));
    // The picture needs all four rows above the rule and one row of the timeline: Kitty cannot
    // clip, so in a shorter header it draws over the rule and the timeline.
    let header = draw_header(
        f,
        placed
            .as_mut()
            .map(|placed| -> &mut dyn Pictures { placed }),
        area,
        HEADER_ROWS + 2,
    )?;
    let lines = match &conv {
        Some(c) => header_lines(app, c, header.single_row, usize::from(header.text.width)),
        None => vec![Line::from(Span::styled(" no chat selected", dim()))],
    };
    f.render_widget(Paragraph::new(lines), header.text);
    Some(header.below)
}

/// The name, then the second row of the list with the details before its markers, then the
/// members of a group over two rows beside a picture. Without a picture, all of it is one line.
fn header_lines(app: &App, c: &Conversation, single_row: bool, width: usize) -> Vec<Line<'static>> {
    // One column of padding at the left.
    let width = width.saturating_sub(1);
    let title = one_line(&c.title);
    let room = width.saturating_sub(display_width(&title) + 1);
    let name = Span::styled(title, Style::default().add_modifier(Modifier::BOLD));
    let second = SecondRow::of(app.cfg.icons, c, (app.now)(), dim(), false);
    if single_row {
        let right = right_side(details(c), second.icons, room);
        let mut left = vec![name, Span::raw("  ")];
        left.extend(second.left);
        return vec![padded(spread(left, right, width))];
    }
    let right = right_side(details(c), second.icons, usize::MAX);
    let mut lines = vec![
        padded(Line::from(name)),
        padded(spread(second.left, right, width)),
    ];
    lines.extend(
        members(c, &app.timeline.messages, width)
            .into_iter()
            .map(|row| padded(Line::from(Span::styled(row, dim())))),
    );
    lines
}

/// The right side of the second row, the details before the markers, narrower than `room`:
/// the details go first and then the markers, so the name keeps its place in the one-row form.
fn right_side(
    details: Vec<Span<'static>>,
    icons: Vec<Span<'static>>,
    room: usize,
) -> Vec<Span<'static>> {
    let mut right = details;
    if !right.is_empty() && !icons.is_empty() {
        right.push(Span::raw("  "));
    }
    right.extend(icons.iter().cloned());
    if spans_width(&right) < room {
        right
    } else if spans_width(&icons) < room {
        icons
    } else {
        Vec::new()
    }
}

/// A header row after the one column of padding at the left.
fn padded(line: Line<'static>) -> Line<'static> {
    let mut padded = vec![Span::raw(" ")];
    padded.extend(line.spans);
    Line::from(padded)
}

/// Whether the chat is read-only and whether the network still lists it: what the second row
/// does not carry.
fn details(c: &Conversation) -> Vec<Span<'static>> {
    let mut details = Vec::new();
    if !c.can_send {
        push_detail(
            &mut details,
            Span::styled("read-only", Style::default().fg(Color::Red)),
        );
    }
    if c.unlisted {
        push_detail(
            &mut details,
            Span::styled(
                format!("not on {} any more", c.network.title()),
                Style::default().fg(Color::Red),
            ),
        );
    }
    details
}

/// The rows that the members of a group fill.
const MEMBER_ROWS: usize = 2;

/// The members of a group, `38 participants: Detlef, Hans, …`, over two rows of `width`: who
/// wrote last comes first, so the names that matter in the open chat fit. A group without a
/// stored name (a Telegram channel or supergroup) has the count alone. A direct chat has no row.
fn members(c: &Conversation, messages: &[Message], width: usize) -> Vec<String> {
    if c.kind != ConvKind::Group {
        return Vec::new();
    }
    let count = c
        .participants_count
        .map_or(c.participants.len(), |n| n as usize);
    if count == 0 {
        return Vec::new();
    }
    let senders = Senders::of(messages);
    let mut names: Vec<(&str, Option<i64>)> = c
        .participants
        .iter()
        .filter_map(|participant| senders.name(participant))
        .collect();
    if names.is_empty() {
        return vec![truncate_width(&format!("{count} participants"), width)];
    }
    // A stable sort: the newest sender first, the names without a loaded message keep their
    // stored order after them.
    names.sort_by_key(|&(_, last)| std::cmp::Reverse(last));
    let names: Vec<&str> = names.into_iter().map(|(name, _)| name).collect();
    wrap_names(&format!("{count} participants:"), &names, width)
}

/// `names` after `prefix` in whole names over at most two rows, each name with a comma before
/// the next. When not all show, `…` follows the last shown name. The fill leaves out a name
/// wider than a row, and it stops when both rows are full, so a group of a thousand members
/// looks only at what shows.
fn wrap_names(prefix: &str, names: &[&str], width: usize) -> Vec<String> {
    let mut rows = vec![vec![prefix.to_owned()]];
    let mut shown = 0;
    for (at, name) in names.iter().enumerate() {
        let comma = if at + 1 < names.len() { "," } else { "" };
        match push_word(&mut rows, format!("{}{comma}", one_line(name)), width) {
            Placed::Shown => shown += 1,
            Placed::TooWide => {}
            Placed::Full => break,
        }
    }
    if shown < names.len() {
        end_with_ellipsis(&mut rows, width);
    }
    rows.iter()
        .map(|row| truncate_width(&row.join(" "), width))
        .collect()
}

/// What became of one name in the member rows.
enum Placed {
    /// On the last row or the next one.
    Shown,
    /// Wider than a row: left out, and the next name can still fit.
    TooWide,
    /// Both rows are full: the fill ends.
    Full,
}

/// The columns of a row of words, one space between them.
fn row_width(row: &[String]) -> usize {
    row.iter().map(|word| display_width(word)).sum::<usize>() + row.len().saturating_sub(1)
}

/// Adds `word` to the last row, or starts the next row with it, when one of them has room.
fn push_word(rows: &mut Vec<Vec<String>>, word: String, width: usize) -> Placed {
    let Some(last) = rows.last_mut() else {
        return Placed::Full;
    };
    if row_width(last) + 1 + display_width(&word) <= width {
        last.push(word);
        return Placed::Shown;
    }
    if display_width(&word) > width {
        return Placed::TooWide;
    }
    if rows.len() < MEMBER_ROWS {
        rows.push(vec![word]);
        return Placed::Shown;
    }
    Placed::Full
}

/// Ends the rows with `, …`: after the last row when it has room, else on the next row, else in
/// place of the last names of the second row.
fn end_with_ellipsis(rows: &mut Vec<Vec<String>>, width: usize) {
    // The last shown name needs its comma when a name after it was left out.
    let comma = |row: &[String]| usize::from(row.last().is_some_and(|word| !word.ends_with(',')));
    let fits = |row: &[String], prefix_only: bool| {
        let comma = if prefix_only { 0 } else { comma(row) };
        row_width(row) + comma + 2 <= width
    };
    let prefix_only = |rows: &[Vec<String>]| rows.len() == 1 && rows[0].len() == 1;
    if rows.len() < MEMBER_ROWS && rows.last().is_some_and(|row| !fits(row, prefix_only(rows))) {
        rows.push(Vec::new());
    }
    let prefix_only = prefix_only(rows);
    let Some(last) = rows.last_mut() else {
        return;
    };
    while !last.is_empty() && !fits(last, prefix_only) {
        last.pop();
    }
    if let Some(word) = last.last_mut()
        && !prefix_only
        && !word.ends_with(',')
    {
        word.push(',');
    }
    last.push("…".to_owned());
}

/// The senders of the loaded messages, gathered in one pass: the member row looks each member
/// up here instead of in every message.
struct Senders<'a> {
    /// The name and the newest time of each sender id.
    by_id: HashMap<&'a str, (&'a str, i64)>,
    /// The newest time of each sender name.
    by_name: HashMap<&'a str, i64>,
}

impl<'a> Senders<'a> {
    /// The newest message of each sender, by id and by name.
    fn of(messages: &'a [Message]) -> Self {
        let mut senders = Self {
            by_id: HashMap::new(),
            by_name: HashMap::new(),
        };
        for m in messages {
            let by_id = senders
                .by_id
                .entry(m.sender_id.as_str())
                .or_insert((m.sender.as_str(), m.ts));
            if m.ts >= by_id.1 {
                *by_id = (m.sender.as_str(), m.ts);
            }
            let by_name = senders.by_name.entry(m.sender.as_str()).or_insert(m.ts);
            *by_name = (*by_name).max(m.ts);
        }
        senders
    }

    /// The name of one member and when it last wrote. The adapters store names, but a row from
    /// before the names holds ids (Signal ACIs, `WhatsApp` JIDs): an id gets the name of its
    /// loaded messages, and an id without one stays out, so the row never shows a raw id.
    fn name(&self, participant: &'a str) -> Option<(&'a str, Option<i64>)> {
        if let Some(&(name, ts)) = self.by_id.get(participant) {
            return Some((name, Some(ts)));
        }
        (!is_network_id(participant)).then(|| (participant, self.by_name.get(participant).copied()))
    }
}

/// The servers of the `WhatsApp` JIDs that a stored member row from before the names holds.
const JID_SERVERS: [&str; 3] = ["s.whatsapp.net", "lid", "c.us"];

/// Whether a stored member is a network id and not a name: a `WhatsApp` JID (`<digits>@lid`), a
/// Signal ACI or PNI (a UUID, `PNI:` before it). A name with an `@` (a Telegram `@username`, an
/// e-mail handle on iMessage, `Max @ Home`) is no id.
fn is_network_id(participant: &str) -> bool {
    let jid = participant.split_once('@').is_some_and(|(user, server)| {
        !user.is_empty() && !user.contains(' ') && JID_SERVERS.contains(&server)
    });
    jid || participant.rsplit(':').next().is_some_and(is_uuid)
}

/// Whether `text` has the shape of a UUID: hex digits in groups of 8, 4, 4, 4 and 12.
fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit()))
}

fn separator() -> Span<'static> {
    Span::styled("  ·  ", dim())
}

/// A dot separates the details. The first one stands alone.
fn push_detail<'a>(details: &mut Vec<Span<'a>>, span: Span<'a>) {
    if !details.is_empty() {
        details.push(separator());
    }
    details.push(span);
}

#[cfg(test)]
mod tests {
    use super::members;
    use crate::model::{
        ConvKind, Message, Network,
        fixtures::{conv, message},
    };

    /// A message of `sender` at `ts` in the group.
    fn from(sender: &str, ts: i64) -> Message {
        let mut m = message(&format!("{sender}{ts}"), "imessage:group", ts, false, "hi");
        m.sender = sender.to_owned();
        m.sender_id = format!("{sender}@example.org");
        m
    }

    /// An iMessage group with five members in their stored order: iMessage stores names.
    fn group() -> crate::model::Conversation {
        let mut c = conv("imessage:group");
        c.network = Network::Imessage;
        c.kind = ConvKind::Group;
        c.participants = ["Detlef", "Hans", "Petra", "Ulla", "Werner"]
            .map(String::from)
            .to_vec();
        c.participants_count = Some(38);
        c
    }

    #[test]
    fn the_newest_sender_comes_first_and_the_rest_keep_their_order() {
        let messages = [from("Petra", 10), from("Werner", 30), from("Petra", 20)];
        assert_eq!(
            members(&group(), &messages, 80),
            ["38 participants: Werner, Petra, Detlef, Hans, Ulla"]
        );
        assert_eq!(
            members(&group(), &[], 80),
            ["38 participants: Detlef, Hans, Petra, Ulla, Werner"]
        );
    }

    /// Signal ACIs, as a stored row from before the names holds them.
    const ACI_1: &str = "00000000-0000-4000-8000-000000000001";
    const ACI_2: &str = "00000000-0000-4000-8000-000000000002";

    #[test]
    fn member_ids_take_the_names_of_their_messages_and_never_show_raw() {
        let mut signal = group();
        signal.network = Network::Signal;
        signal.participants = [ACI_1, ACI_2, "PNI:00000000-0000-4000-8000-00000000000a"]
            .map(String::from)
            .to_vec();
        signal.participants_count = None;
        let mut hans = from("Hans", 10);
        hans.sender_id = ACI_2.to_owned();
        let mut renamed = from("Hans Example", 20);
        renamed.sender_id = ACI_2.to_owned();
        assert_eq!(
            members(&signal, &[hans, renamed], 80),
            ["3 participants: Hans Example"],
            "the name of the newest message, and no ids"
        );
        assert_eq!(
            members(&signal, &[], 80),
            ["3 participants"],
            "no loaded message names an id"
        );
    }

    #[test]
    fn stored_names_show_on_each_network_with_the_newest_writer_first() {
        for network in [Network::Signal, Network::Whatsapp, Network::Telegram] {
            let mut c = group();
            c.network = network;
            let messages = [from("Ulla", 10), from("Hans", 30), from("Ulla", 20)];
            assert_eq!(
                members(&c, &messages, 26),
                ["38 participants: Hans,", "Ulla, Detlef, Petra, …"],
                "{network:?}"
            );
        }
    }

    #[test]
    fn a_stored_whatsapp_id_never_shows_and_a_name_with_an_at_sign_does() {
        let mut c = group();
        c.network = Network::Whatsapp;
        c.participants = [
            "4915100000001@s.whatsapp.net",
            "100000000000001@lid",
            "Petra",
        ]
        .map(String::from)
        .to_vec();
        c.participants_count = None;
        assert_eq!(members(&c, &[], 80), ["3 participants: Petra"]);
        let mut telegram = group();
        telegram.network = Network::Telegram;
        telegram.participants = ["@alice", "Max @ Home"].map(String::from).to_vec();
        telegram.participants_count = None;
        assert_eq!(
            members(&telegram, &[], 80),
            ["2 participants: @alice, Max @ Home"],
            "a username and a name with an @ are names"
        );
        let mut imessage = group();
        imessage.participants = vec!["petra@example.org".to_owned()];
        imessage.participants_count = None;
        assert_eq!(
            members(&imessage, &[], 80),
            ["1 participants: petra@example.org"],
            "an iMessage handle is a name"
        );
    }

    #[test]
    fn the_members_fill_two_rows_with_whole_names() {
        let mut c = group();
        c.participants[0] = "Det\nlef".to_owned();
        assert_eq!(
            members(&c, &[], 26),
            ["38 participants: Det lef,", "Hans, Petra, Ulla, Werner"],
            "a name that does not fit moves whole to the second row"
        );
    }

    #[test]
    fn the_last_shown_name_is_followed_by_an_ellipsis() {
        assert_eq!(
            members(&group(), &[], 22),
            ["38 participants:", "Detlef, Hans, Petra, …"]
        );
        assert_eq!(
            members(&group(), &[], 21),
            ["38 participants:", "Detlef, Hans, …"],
            "Petra gives way to the ellipsis"
        );
    }

    #[test]
    fn a_large_group_joins_only_what_fits() {
        let mut c = group();
        c.participants = (0..1000).map(|n| format!("Member {n}")).collect();
        c.participants_count = None;
        let messages = [from("Member 999", 5)];
        assert_eq!(
            members(&c, &messages, 40),
            [
                "1000 participants: Member 999, Member 0,",
                "Member 1, Member 2, Member 3, …"
            ]
        );
    }

    #[test]
    fn a_name_wider_than_a_row_is_skipped_and_the_next_one_shows() {
        let mut c = group();
        c.participants = vec!["A very long name of a member".to_owned(), "Hans".to_owned()];
        assert_eq!(
            members(&c, &[], 20),
            ["38 participants:", "Hans, …"],
            "the next name still shows, and the ellipsis says that one is left out"
        );
        c.participants.insert(0, "Detlef".to_owned());
        assert_eq!(
            members(&c, &[], 26),
            ["38 participants: Detlef,", "Hans, …"]
        );
    }

    #[test]
    fn a_count_without_names_and_a_direct_chat() {
        let mut telegram = group();
        telegram.network = Network::Telegram;
        telegram.participants.clear();
        assert_eq!(members(&telegram, &[], 80), ["38 participants"]);
        let mut counted = group();
        counted.participants_count = None;
        assert!(members(&counted, &[], 80)[0].starts_with("5 participants:"));
        assert!(members(&conv("signal:alice"), &[from("Alice", 1)], 80).is_empty());
        let mut empty = group();
        empty.participants.clear();
        empty.participants_count = None;
        assert!(members(&empty, &[], 80).is_empty());
    }
}
