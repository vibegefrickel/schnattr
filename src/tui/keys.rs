//! Key bindings, one match per focus, and the mouse. Actions live in `actions`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;
use tuilibr::text_field::line_edit_for_key;

use std::time::Instant;

use super::{
    App, Focus,
    actions::{
        QUICK_REACTIONS, cancel_mode, cancel_recording, click_conversation, close_search,
        complete_command, confirm, cycle_tab, drop_hidden_question, edit_search_query,
        jump_to_result, load_older, mark_read, open_attachment, open_command, open_next_unread,
        open_outside, open_selected, retry_send, run_command, run_search, save_attachments,
        scroll_tall_message, select_tab, send_reaction, send_recording, start_attach, start_edit,
        start_react, start_recording, start_search, start_vote, step_down, step_up,
        submit_composer, to_newest, toggle_layout, toggle_list, yank,
    },
    app::{CANCEL, ComposerMode, HelpPage, SEARCH_LIMIT, stepped},
    compose, find,
    frame::{self, Choice, PrefixKey, QuestionView, question_answer},
};

pub(super) fn handle_key(app: &mut App, key: KeyEvent) {
    dispatch_key(app, key);
    reveal_focused_list(app);
}

/// A hidden list that a key focused (esc or tab from the chat, the finder) is shown again:
/// nothing works on a list that is not on screen.
fn reveal_focused_list(app: &mut App) {
    if !app.panes.list_shown() && app.focus == Focus::Sidebar {
        app.panes.show_list();
    }
}

fn dispatch_key(app: &mut App, key: KeyEvent) {
    // Every key ends a pending prefix, also a key that a branch below takes first.
    let prefix = app.prefix.take();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    if ctrl && key.code == KeyCode::Char('c') {
        app.quit = true;
        return;
    }
    // A recording takes no other key: enter sends it, esc drops it.
    if app.records() {
        handle_record_key(app, key.code);
        return;
    }
    // A pending `:delete`, `:block` or `:logout` is answered by the very next key: `y` does it,
    // esc only cancels, any other key cancels and then does what it always does.
    drop_hidden_question(app);
    if let Some(q) = app.status.question.take() {
        let answers = q.answers();
        let view = QuestionView {
            text: &q.shown,
            answers: &answers,
            cancel: CANCEL,
        };
        let choice = question_answer(&key, &view);
        // `y` counts only in the part that the question is about.
        if matches!(choice, Some(Choice::Picked(_))) && app.focus == q.focus() {
            confirm(app, q);
            return;
        }
        app.status.text = q.cancelled().into();
        if choice == Some(Choice::Cancel) {
            return;
        }
    }
    if app.show_help {
        app.show_help = false;
        return;
    }
    if app.command.is_some() {
        handle_command_key(app, key);
        return;
    }
    // Ctrl+a attaches in each focus of an open chat and keeps a reply target: Esc drops it.
    if ctrl
        && key.code == KeyCode::Char('a')
        && app.open.is_some()
        && app.find.is_none()
        && app.focus != Focus::Search
    {
        start_attach(app);
        return;
    }
    // Shift+enter arrives only where the terminal speaks the kitty keyboard protocol
    // (`tui::run` asks for it). Alt+enter works in each terminal.
    if (alt || shift) && key.code == KeyCode::Enter && app.focus == Focus::Composer {
        compose::newline(app);
        return;
    }
    if frame::is_list_key(&key) {
        toggle_list(app);
        return;
    }

    if app.find.is_some() {
        handle_find_key(app, key, ctrl);
        return;
    }

    if matches!(app.focus, Focus::Sidebar | Focus::Timeline)
        && (handle_prefix_key(app, &key, prefix) || handle_shared_key(app, key))
    {
        return;
    }

    match app.focus {
        Focus::Search => handle_search_key(app, key),
        Focus::Composer => handle_composer_key(app, key, ctrl),
        Focus::Sidebar => handle_sidebar_key(app, key),
        Focus::Timeline => handle_timeline_key(app, key, ctrl),
    }
}

/// Left clicks pick a tab, chat, message or search hit, or move the focus. The wheel is `j` / `k`
/// under the pointer, whatever has the focus. Like a key, both cancel a pending question.
pub(super) fn handle_mouse(app: &mut App, ev: MouseEvent) {
    // The mouse cancels a prefix, as a key that follows no prefix row does.
    app.prefix = None;
    // A click must not move the focus out of a recording: only enter or esc ends it.
    if app.records() {
        return;
    }
    let at = Position::new(ev.column, ev.row);
    let down = match ev.kind {
        MouseEventKind::Down(MouseButton::Left) => None,
        MouseEventKind::ScrollDown => Some(true),
        MouseEventKind::ScrollUp => Some(false),
        _ => return,
    };
    cancel_questions(app);
    match down {
        None => click(app, at),
        Some(down) => wheel(app, at, down),
    }
    app.leave_hidden_mode();
    reveal_focused_list(app);
}

/// A mouse action answers a pending question with "no", like any other key, and closes an
/// open command line.
fn cancel_questions(app: &mut App) {
    app.command = None;
    if let Some(q) = app.status.question.take() {
        app.status.text = q.cancelled().into();
    }
}

/// Any click closes the help overlay first, like any key does. The chat and the composer only
/// take the focus while a chat is open and no search covers it.
fn click(app: &mut App, at: Position) {
    if app.show_help {
        app.show_help = false;
    } else if let Some(&(_, tab)) = app.hits.tab_at(at) {
        // A click on a tab leaves find mode first, then selects the tab.
        find::close(app);
        select_tab(app, tab);
    } else if let Some(row) = app.hits.list_row(at) {
        if app.find.is_some() {
            find::click(app, row);
        } else {
            click_conversation(app, row);
        }
    } else if app.find.is_some() {
        // A click outside the matches leaves find mode, then does what it always does.
        find::close(app);
        click(app, at);
    } else if let Some(search) = &mut app.search {
        if let Some(row) = app
            .hits
            .result_row(at)
            .filter(|r| *r < search.results.len())
        {
            search.sel = row;
            jump_to_result(app);
        }
    } else if app.open.is_some() {
        if let Some(idx) = app.hits.message_at(at) {
            app.timeline.cursor = idx;
            app.focus = Focus::Timeline;
        } else if app.hits.main.contains(at) {
            app.focus = Focus::Timeline;
        } else if app.hits.composer.contains(at) {
            app.focus = Focus::Composer;
        }
    }
}

fn wheel(app: &mut App, at: Position, down: bool) {
    let key = KeyEvent::new(
        KeyCode::Char(if down { 'j' } else { 'k' }),
        KeyModifiers::NONE,
    );
    if app.show_help {
        return;
    }
    if let Some(search) = &mut app.search {
        // The list behind a search stays put. The results move.
        if app.hits.main.contains(at) {
            search.sel = stepped(search.sel, search.results.len(), down);
        }
    } else if app.hits.list.contains(at) {
        if app.find.is_some() {
            app.step_selection(down);
        } else {
            handle_sidebar_key(app, key);
        }
    } else if app.hits.main.contains(at) {
        handle_timeline_key(app, key, false);
    }
}

fn handle_timeline_key(app: &mut App, key: KeyEvent, ctrl: bool) {
    match key.code {
        // The reply target stays: it is part of the draft, and esc in the composer drops it.
        KeyCode::Esc | KeyCode::Tab | KeyCode::Char('h') | KeyCode::Left => {
            app.focus = Focus::Sidebar;
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if !scroll_tall_message(app, true) {
                step_down(app, 1);
            }
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if !scroll_tall_message(app, false) {
                step_up(app);
            }
        }
        KeyCode::Char('d') if ctrl => step_down(app, 10),
        KeyCode::Char('u') if ctrl => app.timeline.cursor = app.timeline.cursor.saturating_sub(10),
        KeyCode::Char('G') => to_newest(app),
        KeyCode::Char('i') => app.focus = Focus::Composer,
        KeyCode::Char('r') => {
            if let Some(m) = app.timeline.messages.get(app.timeline.cursor) {
                app.composer.reply_to = Some(m.id.clone());
                app.focus = Focus::Composer;
            }
        }
        KeyCode::Char('a') => start_attach(app),
        KeyCode::Char('+') => start_react(app),
        KeyCode::Char('v') => start_vote(app),
        KeyCode::Char('m') => start_recording(app),
        KeyCode::Char('e') => start_edit(app),
        KeyCode::Char('l') | KeyCode::Enter | KeyCode::Right => open_attachment(app),
        KeyCode::Char('o') => open_outside(app),
        KeyCode::Char('s') => retry_send(app),
        KeyCode::Char('S') => save_attachments(app),
        KeyCode::Char('y') => yank(app),
        _ => {}
    }
}

/// RECORD: enter sends the recording, esc drops it, every other key does nothing.
fn handle_record_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Enter => send_recording(app),
        KeyCode::Esc => cancel_recording(app),
        _ => {}
    }
}

fn handle_composer_key(app: &mut App, key: KeyEvent, ctrl: bool) {
    // Digits are quick picks while reacting. The typed-emoji path stays open for the rest.
    if let ComposerMode::React { message_id } = &app.composer.mode
        && let KeyCode::Char(c @ '1'..='6') = key.code
        && let Some(emoji) = c
            .to_digit(10)
            .and_then(|d| QUICK_REACTIONS.get(d as usize - 1))
    {
        let message_id = message_id.clone();
        send_reaction(app, &message_id, (*emoji).to_owned());
        return;
    }
    if app.composer.mode == ComposerMode::Attach
        && let KeyCode::Tab | KeyCode::BackTab = key.code
    {
        super::attach::complete(app, key.code == KeyCode::BackTab);
        return;
    }
    match key.code {
        KeyCode::Esc => cancel_mode(app),
        KeyCode::Enter => submit_composer(app),
        KeyCode::Backspace => compose::backspace(app),
        KeyCode::Delete => compose::delete(app),
        KeyCode::Left => compose::left(app),
        KeyCode::Right => compose::right(app),
        KeyCode::Home => compose::home(app),
        KeyCode::End => compose::end(app),
        KeyCode::Char('u') if ctrl => compose::clear(app),
        KeyCode::Char('w') if ctrl => compose::delete_word(app),
        // The draft in the editor of the user, as in Claude Code. The event loop runs it.
        KeyCode::Char('g') if ctrl => app.composer.pending_editor = true,
        KeyCode::Char(c) if !ctrl => compose::insert(app, c.encode_utf8(&mut [0; 4])),
        _ => {}
    }
}

/// Movement only moves the highlight. The conversation opens from the tick after the keys
/// pause, so a held `j` does not fetch every chat on the way down.
fn handle_sidebar_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            app.step_selection(true);
            app.pending_open = Some(Instant::now());
        }
        KeyCode::Char('k') | KeyCode::Up => {
            app.step_selection(false);
            app.pending_open = Some(Instant::now());
        }
        KeyCode::Char('G') => {
            app.sidebar_sel = app.sidebar_items().len().saturating_sub(1);
            app.pending_open = Some(Instant::now());
        }
        KeyCode::Enter | KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => {
            open_selected(app);
            if app.open.is_some() {
                app.focus = Focus::Timeline;
                // Only an already open chat has messages to mark. A new one gets its read
                // when its history page arrives.
                mark_read(app);
            }
        }
        KeyCode::Char('i') => {
            open_selected(app);
            if app.open.is_some() {
                mark_read(app);
                app.focus = Focus::Composer;
            }
        }
        // The last esc, with nothing left to leave: it dismisses the status line.
        KeyCode::Esc => app.status.dismiss(),
        _ => {}
    }
}

/// Every two-key binding of the list and the chat. The key handler and the bar hint read it, so
/// both name the same keys.
pub(super) const PREFIX_KEYS: [PrefixKey<'static>; 1] = [PrefixKey {
    prefix: "g",
    key: "g",
    label: "top",
}];

/// A prefix key waits for its second key, and that key runs the pair or cancels it. True when the
/// key belonged to a prefix.
fn handle_prefix_key(app: &mut App, key: &KeyEvent, prefix: Option<&'static str>) -> bool {
    let typed = match key.code {
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            c.to_string()
        }
        _ => String::new(),
    };
    if let Some(prefix) = prefix {
        if let Some(row) = PREFIX_KEYS
            .iter()
            .find(|r| r.prefix == prefix && r.key == typed)
        {
            run_prefix_key(app, row);
        }
        return true;
    }
    let Some(row) = PREFIX_KEYS.iter().find(|r| r.prefix == typed) else {
        return false;
    };
    app.prefix = Some(row.prefix);
    true
}

/// What a row of `PREFIX_KEYS` does.
fn run_prefix_key(app: &mut App, row: &PrefixKey<'_>) {
    if (row.prefix, row.key) == ("g", "g") {
        to_top(app);
    }
}

/// `gg`: the first chat of the list, or the oldest loaded message, which loads older ones.
fn to_top(app: &mut App) {
    if app.focus == Focus::Sidebar {
        app.sidebar_sel = 0;
        app.pending_open = Some(Instant::now());
    } else {
        app.timeline.cursor = 0;
        load_older(app);
    }
}

/// The bindings that the sidebar and the timeline share. True when the key was one of them.
fn handle_shared_key(app: &mut App, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('q') => app.quit = true,
        KeyCode::Char('?') => {
            app.help = HelpPage::Keys;
            app.show_help = true;
        }
        KeyCode::Char('/') => start_search(app),
        // ctrl+u is page up in the chat.
        KeyCode::Char('u') if !ctrl => open_next_unread(app),
        KeyCode::Char('f') if !ctrl => find::start(app),
        KeyCode::Char('H') => cycle_tab(app, false),
        KeyCode::Char('L') => cycle_tab(app, true),
        KeyCode::Char('B') => toggle_layout(app),
        KeyCode::Char(':') => open_command(app),
        _ => return false,
    }
    true
}

/// The command line: text edits it, Tab completes, enter runs, esc closes. Backspace on an
/// empty line closes it too, as in vim. Every change of the text drops the candidates of the
/// last Tab.
fn handle_command_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => app.command = None,
        KeyCode::Enter => run_command(app),
        KeyCode::Tab => complete_command(app),
        KeyCode::Backspace if app.command.as_ref().is_some_and(|c| c.field.is_empty()) => {
            app.command = None;
        }
        _ => {
            if let Some(edit) = line_edit_for_key(&key)
                && let Some(line) = app.command.as_mut()
                && line.field.edit_text(edit)
            {
                line.candidates.clear();
            }
        }
    }
}

/// Find mode: text edits the query, the up and down arrows and ctrl+n / ctrl+p pick a match.
/// Backspace on an empty query leaves find mode.
fn handle_find_key(app: &mut App, key: KeyEvent, ctrl: bool) {
    match key.code {
        KeyCode::Esc => find::close(app),
        KeyCode::Enter => find::open(app),
        KeyCode::Backspace if app.find.as_ref().is_some_and(|f| f.query.is_empty()) => {
            find::close(app);
        }
        KeyCode::Up => app.step_selection(false),
        KeyCode::Down => app.step_selection(true),
        KeyCode::Char('p') if ctrl => app.step_selection(false),
        KeyCode::Char('n') if ctrl => app.step_selection(true),
        _ => {
            if let Some(edit) = line_edit_for_key(&key) {
                find::edit(app, |query| query.edit_text(edit));
            }
        }
    }
}

fn handle_search_key(app: &mut App, key: KeyEvent) {
    let Some(search) = app.search.as_mut() else {
        app.focus = Focus::Sidebar;
        return;
    };
    if search.editing {
        match key.code {
            // With results to go back to, esc only ends the editing.
            KeyCode::Esc if !search.results.is_empty() => search.editing = false,
            KeyCode::Esc => close_search(app),
            KeyCode::Enter => {
                let query = search.query.text().trim().to_owned();
                if query.is_empty() {
                    close_search(app);
                    return;
                }
                run_search(app, query, SEARCH_LIMIT);
            }
            _ => {
                if let Some(edit) = line_edit_for_key(&key) {
                    edit_search_query(app, |query| query.edit_text(edit));
                }
            }
        }
        return;
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => close_search(app),
        KeyCode::Char('/' | 'i') => search.editing = true,
        KeyCode::Char('j') | KeyCode::Down => {
            if search.sel + 1 < search.results.len() {
                search.sel += 1;
            }
        }
        KeyCode::Char('k') | KeyCode::Up => search.sel = search.sel.saturating_sub(1),
        KeyCode::Enter => jump_to_result(app),
        _ => {}
    }
}
