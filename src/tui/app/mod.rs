//! UI state: plain data, grouped by part. The submodules hold the pure helpers. IO is in `tasks`
//! and `actions`.

mod hits;
mod list;
mod question;
mod unread;

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use tuilibr::text_field::TextField;

use crate::{
    config::{Config, Notifications},
    model::{Account, ConnState, ConvId, Conversation, Message, Network, SearchScope},
    paths::Paths,
};

use super::{
    drafts::Drafts,
    find::{self, Find},
    frame,
    images::ImageCache,
    tasks::Tasks,
};

pub(super) use hits::Hits;
pub(super) use list::stepped;
pub(super) use question::{Ask, CANCEL, Question};
pub(super) use unread::{first_unread, unread_before};

/// Messages fetched per history page.
pub(super) const HISTORY_PAGE: u32 = 200;
/// How many alerts share the status line before the oldest is dropped.
pub(super) const MAX_ALERTS: usize = 4;
/// Between alerts shown on one line.
pub(super) const ALERT_SEPARATOR: &str = " · ";
/// Upper bound for messages held in memory for the open conversation.
pub(super) const MAX_LOADED_MESSAGES: usize = 2000;
pub(super) const SEARCH_LIMIT: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Focus {
    Sidebar,
    Timeline,
    Composer,
    Search,
}

/// What the keys do now, as the block in the status bar names it. Derived, never stored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Normal,
    Insert,
    Edit,
    React,
    Vote,
    Attach,
    Filter,
    Search,
    Command,
    Confirm,
    Record,
}

impl Mode {
    /// The name in the long block.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Edit => "EDIT",
            Self::React => "REACT",
            Self::Vote => "VOTE",
            Self::Attach => "ATTACH",
            Self::Filter => "FILTER",
            Self::Search => "SEARCH",
            Self::Command => "COMMAND",
            Self::Confirm => "CONFIRM",
            Self::Record => "RECORD",
        }
    }

    /// The letter in the short block. A question gets `?`, because `C` is the command line.
    pub(crate) fn letter(self) -> char {
        match self {
            Self::Confirm => '?',
            other => other.name().chars().next().unwrap_or('?'),
        }
    }

    /// The composer text is what the user types.
    pub(crate) const fn types_in_composer(self) -> bool {
        matches!(
            self,
            Self::Insert | Self::Edit | Self::React | Self::Vote | Self::Attach
        )
    }
}

/// The pages of the help overlay.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum HelpPage {
    #[default]
    Keys,
    Commands,
}

pub(crate) struct Search {
    pub query: TextField,
    pub results: Vec<Message>,
    pub sel: usize,
    pub editing: bool,
    /// The request whose results this search waits for (`App::search_generation`). The TUI
    /// drops a reply to any other, or to a query edited since.
    pub asked: Option<u64>,
    /// Where it searches, decided by where the user pressed `/`. Esc goes back there.
    pub scope: SearchScope,
}

/// What enter does with the composer text. Everything but `Write` is entered from the
/// timeline and left with esc or on completion.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) enum ComposerMode {
    #[default]
    Write,
    /// The text is a path to a file to send.
    Attach,
    /// The text is an emoji for `message_id`.
    React { message_id: String },
    /// The text is the option numbers of the poll `message_id`.
    Vote { message_id: String },
    /// The text replaces the body of our own `message_id`.
    Edit { message_id: String },
    /// A voice message records (`App::voice`). The text is the draft, untouched. `seconds`
    /// counts up on each tick. `stopping`: ffmpeg finishes the file after enter or the limit.
    Record { seconds: u64, stopping: bool },
}

/// The open chat's loaded window of messages and where the timeline stands in it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent paging flags, not a state machine"
)]
pub(crate) struct TimelineView {
    pub messages: Vec<Message>,
    pub cursor: usize,
    /// The open chat's unread count when it was opened: opening marks it read right after.
    pub unread_at_open: u32,
    /// The first message that was unread when the chat opened. The timeline marks it "new".
    pub unread_marker: Option<String>,
    /// Unread messages older than the marker when it is only the oldest loaded message. An
    /// older page moves the marker back while some remain.
    pub unread_beyond: u32,
    pub top_line: Option<usize>,
    /// Rows of the selected message above and below the screen (the last draw). Only a message
    /// taller than the chat has any, and `j` / `k` scroll through them first.
    pub hidden_rows: (usize, usize),
    /// Rows of the chat on screen (the last draw): `j` / `k` scroll a tall message by half of it.
    pub view_rows: usize,
    pub loading_older: bool,
    pub loading_newer: bool,
    pub oldest_reached: bool,
    /// The loaded window ends at the chat's newest message. Not after a jump to an old search
    /// hit or a trim from that end: live messages then stay out until paging down reaches it.
    pub newest_reached: bool,
    /// Each open of a conversation bumps it, so the TUI ignores the history pages of an
    /// earlier view of the same conversation when they arrive late.
    pub open_generation: u64,
    /// Wrapped line counts of the text block (header, quote, body) per message id: (text width,
    /// body length, today, lines). Measuring every message on every frame is the main cost of
    /// the UI. The header time grows after midnight, so a new day measures again.
    pub line_cache: HashMap<String, (u16, usize, Date, u16)>,
    pub jump_to: Option<String>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            cursor: 0,
            unread_at_open: 0,
            unread_marker: None,
            unread_beyond: 0,
            top_line: None,
            hidden_rows: (0, 0),
            view_rows: 0,
            loading_older: false,
            loading_newer: false,
            oldest_reached: false,
            newest_reached: true,
            open_generation: 0,
            line_cache: HashMap::new(),
            jump_to: None,
        }
    }
}

/// The composer's text and what enter does with it, plus the attach picker.
#[derive(Default)]
pub(crate) struct ComposerState {
    /// The text and its cursor. The shared field steps over graphemes and wraps its rows.
    pub field: TextField,
    /// Ctrl+G asked for the editor of the user. The event loop lends it the terminal.
    pub pending_editor: bool,
    pub reply_to: Option<String>,
    pub mode: ComposerMode,
    /// Tab completion state of the typed-path field.
    pub completion: Option<super::attach::Completion>,
    /// The file picker command for `a` (placeholders unfilled), `None` to type paths.
    pub picker: Option<Vec<String>>,
    /// `a` asked for the picker for this chat. The event loop hands it the terminal.
    pub pending_picker: Option<ConvId>,
    /// Where the last attached file was, so the picker starts there next time.
    pub last_attach_dir: Option<std::path::PathBuf>,
    /// The selection and the Esc of the mention list (`mention::shown`).
    pub mention: super::mention::MentionKeys,
}

/// The command line (`:`) while it is open: it takes the omnibox, and the terminal cursor
/// stands at the edit position.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub(crate) struct CommandLine {
    /// The text after the `:`.
    pub field: TextField,
    /// The names that an ambiguous Tab listed. They show after the text until the next edit.
    pub candidates: Vec<&'static str>,
}

/// The line in the composer's bottom border: a notice, the alerts or a question.
#[derive(Default)]
pub(crate) struct StatusLine {
    pub text: String,
    /// The status text as first seen by the tick, and when: it expires after a few seconds.
    pub since: Option<(String, Instant)>,
    /// Errors and hints that need action, oldest first: shown joined as one status line that
    /// stays until esc dismisses them one by one or the next status line replaces it.
    pub alerts: Vec<String>,
    /// A `:delete`, `:block` or `:logout` that waits for its `y`. Any other key cancels it.
    pub question: Option<Question>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI flags, not a state machine"
)]
pub(crate) struct App {
    pub paths: Paths,
    pub cfg: Config,
    /// The time zone of the Mac for each shown date and time. Tests pin UTC.
    pub zone: TimeZone,
    /// The current time for the status bar. Tests pin it, so a render is reproducible.
    pub now: fn() -> Timestamp,
    /// How notifications go out in this run: the config value at start, flipped by `:notify`.
    /// The bell on the bar shows it.
    pub notifications: Notifications,
    /// The daemon answers: false until the first connect, and while a reconnect runs. The bar
    /// shows an icon while it is false.
    pub daemon_linked: bool,
    pub accounts: Vec<Account>,
    pub convs: Vec<Conversation>,
    /// The tab above the sidebar: one network, or `None` for All.
    pub tab: Option<Network>,
    /// Where everything was drawn last, for the mouse.
    pub hits: Hits,
    /// The chat that each tab had selected when the user left it. A return selects it again.
    pub tab_selection: HashMap<Option<Network>, ConvId>,
    /// Index into `sidebar_items`, the conversations of the current tab.
    pub sidebar_sel: usize,
    pub focus: Focus,
    pub open: Option<ConvId>,
    pub timeline: TimelineView,
    pub composer: ComposerState,
    /// The open chat's draft and what the daemon has of it.
    pub drafts: Drafts,
    pub status: StatusLine,
    /// `:` opened the command line. Keys type into it until enter or esc.
    pub command: Option<CommandLine>,
    pub images: ImageCache,
    pub tasks: Tasks,
    /// The recorder of voice messages and the recording that runs.
    pub voice: super::voice::Voice,
    pub show_help: bool,
    /// Which overlay `show_help` shows: the keys (`?`) or the commands (`:help`).
    pub help: HelpPage,
    /// The layout of this run and the chat list: the config value at the start, then `B` and
    /// `ctrl+b`. `ctrl+b` hides the list in the minimal layout, and the chat and the composer
    /// take the whole width. Each start shows the list.
    pub panes: frame::Panes,
    /// terminal-notifier, when `tui::run` found it on PATH: notifications go through it.
    pub notifier: Option<std::path::PathBuf>,
    /// A `Push::OpenChat` also shows this TUI in herdr (`notify::show_this_tui`). Only `tui::run`
    /// sets it: the tests must not move the focus of the terminal that runs them.
    pub focus_on_open: bool,
    /// The messages that notified already, so a push of the same row again stays quiet.
    pub notified: super::notify::Notified,
    /// Bumped for every search request, so a late reply cannot fill a newer search.
    pub search_generation: u64,
    /// The first conversation list did not come yet: mutes are unknown, so nothing notifies.
    pub loading: bool,
    /// A full conversation list fetch is in flight (one, however many unknown messages arrive).
    pub conversations_refresh_pending: bool,
    /// The rows pushed while the list fetch runs (`None`: removed). The list can be older than
    /// them, so they go over its answer.
    pub pushed_during_reload: HashMap<ConvId, Option<Conversation>>,
    /// The `Push::Conversation` rows of the push batch so far. They go in with one sort, before
    /// the next push of another kind and at the end of the batch (`events::apply_pushed_rows`).
    pub pushed_rows: Vec<Conversation>,
    /// A resync came while the list fetch ran: that list can miss the lost pushes, so one more
    /// fetch follows its answer.
    pub reload_again: bool,
    /// The states pushed while an account list fetch runs. `None`: no fetch runs.
    pub states_during_reload: Option<HashMap<String, ConnState>>,
    /// A resync asked for the open chat to be fetched again once the list confirms it exists.
    pub reopen_after_reload: bool,
    /// Sidebar movement opens the selected conversation only after the keys pause.
    pub pending_open: Option<Instant>,
    /// A prefix key of `keys::PREFIX_KEYS` (`g`) that waits for its second key.
    pub prefix: Option<&'static str>,
    /// A push batch showed new messages of this open chat: one read for the whole batch.
    pub read_after_pushes: Option<ConvId>,
    /// The open chat and the time of its newest message, while that time is ahead of the clock.
    /// The last read stopped at the clock, so the tick reads again when the clock passes it.
    pub read_due: Option<(ConvId, i64)>,
    pub search: Option<Search>,
    /// The chat finder. While it is open, the list shows its matches from every network.
    pub find: Option<Find>,
    pub terminal_focused: bool,
    pub quit: bool,
}

impl App {
    pub(crate) fn new(
        paths: Paths,
        cfg: Config,
        zone: TimeZone,
        images: ImageCache,
        tasks: Tasks,
    ) -> Self {
        Self {
            panes: frame::Panes::new(cfg.layout, true),
            notifications: cfg.notifications,
            daemon_linked: false,
            paths,
            cfg,
            zone,
            now: Timestamp::now,
            accounts: Vec::new(),
            convs: Vec::new(),
            tab: None,
            hits: Hits::default(),
            tab_selection: HashMap::new(),
            sidebar_sel: 0,
            focus: Focus::Sidebar,
            open: None,
            timeline: TimelineView::default(),
            composer: ComposerState::default(),
            drafts: Drafts::default(),
            status: StatusLine::default(),
            command: None,
            images,
            tasks,
            voice: super::voice::Voice::default(),
            show_help: false,
            help: HelpPage::Keys,
            notifier: None,
            focus_on_open: false,
            notified: super::notify::Notified::default(),
            search_generation: 0,
            loading: false,
            conversations_refresh_pending: false,
            pushed_during_reload: HashMap::new(),
            pushed_rows: Vec::new(),
            reload_again: false,
            states_during_reload: None,
            reopen_after_reload: false,
            pending_open: None,
            prefix: None,
            read_after_pushes: None,
            read_due: None,
            search: None,
            find: None,
            terminal_focused: true,
            quit: false,
        }
    }

    /// The mode of the keys: a recording first, then a question, then the inputs that take the
    /// box, then the composer, else NORMAL.
    pub(crate) fn mode(&self) -> Mode {
        if self.records() {
            Mode::Record
        } else if self.status.question.is_some() {
            Mode::Confirm
        } else if self.command.is_some() {
            Mode::Command
        } else if self.find.is_some() {
            Mode::Filter
        } else if self.search.is_some() {
            Mode::Search
        } else if self.focus != Focus::Composer {
            Mode::Normal
        } else {
            match self.composer.mode {
                ComposerMode::Write => Mode::Insert,
                ComposerMode::Edit { .. } => Mode::Edit,
                ComposerMode::React { .. } => Mode::React,
                ComposerMode::Vote { .. } => Mode::Vote,
                ComposerMode::Attach => Mode::Attach,
                ComposerMode::Record { .. } => Mode::Record,
            }
        }
    }

    /// A recording runs or finishes its file: only enter and esc act, and only while it runs.
    pub(crate) const fn records(&self) -> bool {
        matches!(self.composer.mode, ComposerMode::Record { .. })
    }

    pub(crate) fn open_conv(&self) -> Option<&Conversation> {
        let id = self.open.as_ref()?;
        self.convs.iter().find(|c| &c.id == id)
    }

    /// Back to plain writing with the chat's draft: after esc or a completed mode action.
    pub(crate) fn leave_mode(&mut self) {
        self.composer.mode = ComposerMode::Write;
        self.restore_draft();
    }

    /// A react, vote, edit or attach mode must end with the composer focus. Otherwise `r` or `i`
    /// returns to it, and enter sends the text in a mode that is not on screen.
    pub(crate) fn leave_hidden_mode(&mut self) {
        if self.focus != Focus::Composer && self.composer.mode != ComposerMode::Write {
            self.leave_mode();
        }
    }

    /// The chat's saved draft into the composer, the cursor at its end.
    pub(crate) fn restore_draft(&mut self) {
        self.composer.field.set_text(self.drafts.saved.body.clone());
        self.composer
            .reply_to
            .clone_from(&self.drafts.saved.reply_to);
    }

    pub(crate) fn conv_title(&self, id: &ConvId) -> String {
        self.convs
            .iter()
            .find(|c| &c.id == id)
            .map_or_else(|| id.remote.clone(), |c| c.title.clone())
    }
}

impl TimelineView {
    /// The index of the newest loaded message (0 when none is loaded).
    pub(crate) const fn last_index(&self) -> usize {
        self.messages.len().saturating_sub(1)
    }

    /// A history page replaces the loaded window. `more` says that the daemon has older rows.
    pub(crate) fn replace_page(&mut self, messages: Vec<Message>, more: bool) {
        let kept: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        self.line_cache.retain(|id, _| kept.contains(id.as_str()));
        self.messages = messages;
        self.top_line = None;
        self.oldest_reached = !more;
    }

    /// The cursor on the message `id`, or on the newest loaded one when it is not loaded.
    pub(crate) fn cursor_to(&mut self, id: Option<&str>) {
        self.cursor = id
            .and_then(|t| self.messages.iter().position(|m| m.id == t))
            .unwrap_or_else(|| self.last_index());
    }

    /// The message under the timeline cursor.
    pub(crate) fn selected_message(&self) -> Option<&Message> {
        self.messages.get(self.cursor)
    }

    /// A live message into the loaded window, true when it is new there. A changed one replaces
    /// its row (false). One newer than a window that does not reach the newest stays out
    /// (false): between the two lie messages not loaded.
    pub(crate) fn upsert_message(&mut self, m: Message) -> bool {
        let at_bottom = self.cursor + 1 >= self.messages.len();
        if let Some(x) = self.messages.iter_mut().find(|x| x.id == m.id) {
            self.line_cache.remove(&m.id);
            *x = m;
            return false;
        }
        if !self.newest_reached && self.messages.last().is_none_or(|last| m.ts > last.ts) {
            return false;
        }
        // Older than the window's start while older pages exist (a backfill): paging in
        // skips everything between it and the window.
        if !self.oldest_reached && self.messages.first().is_some_and(|first| m.ts < first.ts) {
            return false;
        }

        let pos = self.messages.partition_point(|x| x.ts <= m.ts);
        self.messages.insert(pos, m);
        if at_bottom {
            self.cursor = self.messages.len() - 1;
            self.top_line = None;
        } else if pos <= self.cursor {
            self.cursor += 1;
        }
        self.trim_messages();
        true
    }

    /// Keep the loaded window bounded. It drops the end far from the cursor and the line counts
    /// of what it drops. A page can always come in again. Pages are bounded by timestamp, so
    /// the cut never splits messages of one timestamp: the part dropped lies on the far side
    /// of the bound and never comes back. The run stays loaded instead, a window over the
    /// bound by its size.
    pub(crate) fn trim_messages(&mut self) {
        let len = self.messages.len();
        if len <= MAX_LOADED_MESSAGES {
            return;
        }
        let same_ts = |i: usize| self.messages[i].ts == self.messages[i - 1].ts;
        if self.cursor >= len / 2 {
            let mut cut = len - MAX_LOADED_MESSAGES;
            while cut > 0 && same_ts(cut) {
                cut -= 1;
            }
            if cut == 0 {
                return;
            }
            for m in self.messages.drain(..cut) {
                self.line_cache.remove(&m.id);
            }
            self.cursor = self.cursor.saturating_sub(cut);
            self.oldest_reached = false;
        } else {
            let mut keep = MAX_LOADED_MESSAGES;
            while keep < len && same_ts(keep) {
                keep += 1;
            }
            if keep == len {
                return;
            }
            for m in self.messages.drain(keep..) {
                self.line_cache.remove(&m.id);
            }
            self.newest_reached = false;
        }
        self.top_line = None;
    }

    /// Wrapped lines of `m`'s text block at `width`, measured once per (width, body, day).
    pub(crate) fn text_lines(
        &mut self,
        m: &Message,
        width: u16,
        today: Date,
        measure: impl FnOnce() -> u16,
    ) -> u16 {
        if let Some((w, len, day, lines)) = self.line_cache.get(&m.id)
            && *w == width
            && *len == m.body.len()
            && *day == today
        {
            return *lines;
        }
        let lines = measure();
        self.line_cache
            .insert(m.id.clone(), (width, m.body.len(), today, lines));
        lines
    }
}

impl StatusLine {
    /// What the pending question is about, if one waits.
    #[cfg(test)]
    pub(crate) fn asks(&self) -> Option<&Ask> {
        self.question.as_ref().map(|q| &q.ask)
    }

    /// A status line that hides after a few seconds.
    pub(crate) fn notice(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.since = None;
    }

    /// An error or a hint that needs action: it stays until esc or the next status line. Alerts
    /// that arrive together (every account's start-up error) share the line, newest last.
    pub(crate) fn alert(&mut self, text: impl Into<String>) {
        let text = text.into();
        if !self.alerts_shown() {
            self.alerts.clear();
        }
        self.alerts.retain(|a| *a != text);
        self.alerts.push(text);
        if self.alerts.len() > MAX_ALERTS {
            self.alerts.remove(0);
        }
        self.notice(self.alert_line());
    }

    /// The alerts as one status line.
    pub(crate) fn alert_line(&self) -> String {
        self.alerts.join(ALERT_SEPARATOR)
    }

    /// The status line is the alerts (nothing replaced them since).
    pub(crate) fn alerts_shown(&self) -> bool {
        !self.alerts.is_empty() && self.text == self.alert_line()
    }

    /// The alerts of `account` go when it connects again, so an old error does not stay in view.
    /// The other alerts stay. A line that replaced the alerts stays too.
    pub(crate) fn clear_account(&mut self, account: &str) {
        let shown = self.alerts_shown();
        let prefix = format!("{account}: ");
        let before = self.alerts.len();
        self.alerts.retain(|a| !a.starts_with(&prefix));
        if shown && self.alerts.len() != before {
            self.text = self.alert_line();
        }
    }

    /// Esc on the status line: the oldest alert goes, the others stay. Any other line clears.
    pub(crate) fn dismiss(&mut self) {
        if self.alerts_shown() {
            self.alerts.remove(0);
            self.text = self.alert_line();
        } else {
            self.alerts.clear();
            self.text.clear();
        }
    }
}
