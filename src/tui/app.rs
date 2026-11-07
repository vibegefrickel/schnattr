//! UI state. Everything here is plain data plus pure helpers; IO lives in `tasks`/`actions`.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use ratatui::layout::{Position, Rect};

use crate::{
    config::{Config, Notifications},
    model::{Account, ConnState, ConvId, ConvKind, Conversation, Message, Network, SearchScope},
    paths::Paths,
};

use super::{
    drafts::Drafts,
    find::{self, Find},
    images::ImageCache,
    tasks::Tasks,
};

/// Messages fetched per history page.
pub const HISTORY_PAGE: u32 = 200;
/// How many alerts share the status line before the oldest is dropped.
pub const MAX_ALERTS: usize = 4;
/// Between alerts shown on one line.
pub const ALERT_SEPARATOR: &str = " · ";
/// Upper bound for messages held in memory for the open conversation.
pub const MAX_LOADED_MESSAGES: usize = 2000;
pub const SEARCH_LIMIT: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Sidebar,
    Timeline,
    Composer,
    Search,
}

/// What the keys do now, as the block in the status bar names it. Derived, never stored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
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
    pub fn name(self) -> &'static str {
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

    /// The letter in the short block; `?` for a question, because `C` is the command line.
    pub fn letter(self) -> char {
        match self {
            Self::Confirm => '?',
            other => other.name().chars().next().unwrap_or('?'),
        }
    }

    /// The composer text is what the user types.
    pub fn types_in_composer(self) -> bool {
        matches!(
            self,
            Self::Insert | Self::Edit | Self::React | Self::Vote | Self::Attach
        )
    }
}

/// The pages of the help overlay.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum HelpPage {
    #[default]
    Keys,
    Commands,
}

/// A pending confirmation on the status line; the very next key or click answers it. Only
/// `:delete`, `:block` and `:logout` ask, and `y` confirms.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Question {
    pub ask: Ask,
    /// The prompt as it was put on the status line, empty until `actions::ask` shows it.
    pub shown: String,
}

/// What a question is about.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ask {
    /// This own message is deleted for everyone.
    DeleteMessage(String),
    /// This conversation is reported, blocked and deleted.
    Block(ConvId),
    /// This conversation is deleted for us.
    DeleteConversation(ConvId),
    /// This account is logged out: revoked on the network, its data removed here. Asked in the
    /// list or in the chat, and answered there.
    Logout { account: String, asked_in: Focus },
}

impl Question {
    pub fn new(ask: Ask) -> Self {
        Self {
            ask,
            shown: String::new(),
        }
    }

    /// The status line that asks it.
    pub fn prompt(&self, app: &App) -> String {
        let what = match &self.ask {
            Ask::DeleteMessage(_) => "delete for everyone".to_owned(),
            Ask::DeleteConversation(conv) => {
                format!("delete {} for you", question_title(app, conv))
            }
            Ask::Block(conv) => format!(
                "report {} as spam, block and delete it",
                question_title(app, conv)
            ),
            Ask::Logout { account, .. } => {
                format!("log out of {account}: revoke this device and remove its chats here")
            }
        };
        format!("{what}? y/n")
    }

    /// The focus that `y` must be pressed in: the part that the question is about.
    pub fn focus(&self) -> Focus {
        match self.ask {
            Ask::DeleteMessage(_) => Focus::Timeline,
            Ask::Block(_) | Ask::DeleteConversation(_) => Focus::Sidebar,
            Ask::Logout { asked_in, .. } => asked_in,
        }
    }

    /// The status line once anything else answered it.
    pub fn cancelled(&self) -> &'static str {
        match self.ask {
            Ask::DeleteMessage(_) | Ask::DeleteConversation(_) => "delete cancelled",
            Ask::Block(_) => "block cancelled",
            Ask::Logout { .. } => "logout cancelled",
        }
    }
}

/// A chat's title for a question, its id when the list no longer has it.
fn question_title(app: &App, conv: &ConvId) -> String {
    app.convs
        .iter()
        .find(|c| &c.id == conv)
        .map_or_else(|| conv.to_string(), |c| c.title.clone())
}

/// Where the last frame put things, so a click or wheel event can find its target.
#[derive(Default, Debug)]
pub struct Hits {
    pub tabs: Vec<(Rect, Option<Network>)>,
    /// The chat list and the index of its first visible row.
    pub list: Rect,
    pub list_offset: usize,
    /// The rows of one chat in the list: two (picture, name and second row), one in the finder.
    pub list_row_height: u16,
    /// Chat header and timeline (or the search results).
    pub main: Rect,
    pub composer: Rect,
    /// The visible part of each message on screen, with its index into `TimelineView::messages`.
    pub messages: Vec<(Rect, usize)>,
    /// The search result list and the index of its first visible row.
    pub results: Rect,
    pub results_offset: usize,
}

impl Hits {
    /// The tab drawn at `at`, as (where, which).
    pub fn tab_at(&self, at: Position) -> Option<&(Rect, Option<Network>)> {
        self.tabs.iter().find(|(r, _)| r.contains(at))
    }

    /// Index into `App::sidebar_items` of the list row at `at` (it can be past the end). The
    /// spare row under the last whole chat of an odd height holds no chat.
    pub fn list_row(&self, at: Position) -> Option<usize> {
        let height = self.list_row_height.max(1);
        let drawn = self.list.height - self.list.height % height;
        (self.list.contains(at) && at.y - self.list.y < drawn)
            .then(|| self.list_offset + usize::from((at.y - self.list.y) / height))
    }

    /// Index into the search results of the row at `at` (it can be past the end).
    pub fn result_row(&self, at: Position) -> Option<usize> {
        self.results
            .contains(at)
            .then(|| self.results_offset + usize::from(at.y - self.results.y))
    }

    /// Index into `TimelineView::messages` of the message drawn at `at`.
    pub fn message_at(&self, at: Position) -> Option<usize> {
        self.messages
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, idx)| *idx)
    }
}

pub struct Search {
    pub query: String,
    pub results: Vec<Message>,
    pub sel: usize,
    pub editing: bool,
    /// The request whose results this search waits for (`App::search_generation`); a reply
    /// to any other, or to a query edited since, is dropped.
    pub asked: Option<u64>,
    /// Where it searches, decided by where `/` was pressed; esc goes back there.
    pub scope: SearchScope,
}

/// What enter does with the composer text. Everything but `Write` is entered from the
/// timeline and left with esc or on completion.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum ComposerMode {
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
    /// A voice message records (`App::voice`); the text is the draft, untouched. `seconds`
    /// counts up on each tick. `stopping`: ffmpeg finishes the file after enter or the limit.
    Record { seconds: u64, stopping: bool },
}

/// The open chat's loaded window of messages and where the timeline stands in it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent paging flags, not a state machine"
)]
pub struct TimelineView {
    pub messages: Vec<Message>,
    pub cursor: usize,
    /// The open chat's unread count when it was opened: opening marks it read right after.
    pub unread_at_open: u32,
    /// The first message that was unread when the chat opened; the timeline marks it "new".
    pub unread_marker: Option<String>,
    /// Unread messages older than the marker when it is only the oldest loaded message; an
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
    /// Bumped every time a conversation is opened, so history pages requested for an earlier
    /// view of the same conversation are ignored when they arrive late.
    pub open_generation: u64,
    /// Wrapped line counts of the text block (header, quote, body) per message id: (text width,
    /// body length, lines). Measuring every message on every frame is the main cost of the UI.
    pub line_cache: HashMap<String, (u16, usize, u16)>,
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
pub struct ComposerState {
    pub text: String,
    /// Byte offset into `text`, always on a char boundary.
    pub cursor: usize,
    pub reply_to: Option<String>,
    pub mode: ComposerMode,
    /// Tab completion state of the typed-path field.
    pub completion: Option<super::attach::Completion>,
    /// The file picker command for `a` (placeholders unfilled), `None` to type paths.
    pub picker: Option<Vec<String>>,
    /// `a` asked for the picker for this chat; the event loop hands it the terminal.
    pub pending_picker: Option<ConvId>,
    /// Where the last attached file was, so the picker starts there next time.
    pub last_attach_dir: Option<std::path::PathBuf>,
}

/// The command line (`:`) while it is open: it takes the omnibox, and the
/// terminal cursor stands at the end of its text.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct CommandLine {
    pub text: String,
    /// The names an ambiguous Tab listed; they show after the text until the next edit.
    pub candidates: Vec<&'static str>,
}

/// The line in the composer's bottom border: a notice, the alerts or a question.
#[derive(Default)]
pub struct StatusLine {
    pub text: String,
    /// The status text as first seen by the tick, and when: it expires after a few seconds.
    pub since: Option<(String, Instant)>,
    /// Errors and hints that need action, oldest first: shown joined as one status line that
    /// stays until esc dismisses them one by one or the next status line replaces it.
    pub alerts: Vec<String>,
    /// A `:delete`, `:block` or `:logout` waiting for its `y`; anything else cancels it.
    pub question: Option<Question>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI flags, not a state machine"
)]
pub struct App {
    pub paths: Paths,
    pub cfg: Config,
    pub offset: time::UtcOffset,
    /// The current time for the status bar; tests pin it, so a render is reproducible.
    pub now: fn() -> time::OffsetDateTime,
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
    /// The chat each tab had selected when it was left; coming back selects it again.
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
    /// `:` opened the command line; keys type into it until enter or esc.
    pub command: Option<CommandLine>,
    pub images: ImageCache,
    pub tasks: Tasks,
    /// The recorder of voice messages and the recording that runs.
    pub voice: super::voice::Voice,
    pub show_help: bool,
    /// Which overlay `show_help` shows: the keys (`?`) or the commands (`:help`).
    pub help: HelpPage,
    /// `ctrl+b` hides the chat list; the chat and the composer then take the whole width. Each
    /// start shows it.
    pub show_list: bool,
    /// terminal-notifier, when `tui::run` found it on PATH: notifications go through it.
    pub notifier: Option<std::path::PathBuf>,
    /// A `Push::OpenChat` also shows this TUI in herdr (`notify::show_this_tui`). Only `tui::run`
    /// sets it: the tests must not move the focus of the terminal that runs them.
    pub focus_on_open: bool,
    /// The messages that notified already, so a push of the same row again stays quiet.
    pub notified: super::notify::Notified,
    /// Bumped for every search request, so a late reply cannot fill a newer search.
    pub search_generation: u64,
    /// The first conversation list has not come yet: mutes are unknown, so nothing notifies.
    pub loading: bool,
    /// A full conversation list fetch is in flight (one, however many unknown messages arrive).
    pub conversations_refresh_pending: bool,
    /// A resync asked for the open chat to be fetched again once the list confirms it exists.
    pub reopen_after_reload: bool,
    /// Sidebar movement opens the selected conversation only once the keys have paused.
    pub pending_open: Option<Instant>,
    /// A push batch showed new messages of this open chat: one read for the whole batch.
    pub read_after_pushes: Option<ConvId>,
    pub search: Option<Search>,
    /// The chat finder; while it is open the list shows its matches from every network.
    pub find: Option<Find>,
    pub terminal_focused: bool,
    pub quit: bool,
}

impl App {
    pub fn new(
        paths: Paths,
        cfg: Config,
        offset: time::UtcOffset,
        images: ImageCache,
        tasks: Tasks,
    ) -> Self {
        Self {
            notifications: cfg.notifications,
            daemon_linked: false,
            paths,
            cfg,
            offset,
            now: time::OffsetDateTime::now_utc,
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
            show_list: true,
            notifier: None,
            focus_on_open: false,
            notified: super::notify::Notified::default(),
            search_generation: 0,
            loading: false,
            conversations_refresh_pending: false,
            reopen_after_reload: false,
            pending_open: None,
            read_after_pushes: None,
            search: None,
            find: None,
            terminal_focused: true,
            quit: false,
        }
    }

    /// Change the conversation list and re-sort it, pinned chats first, each part newest first.
    /// The selection stays on the chat it was on; if that is gone, on the open chat; else on
    /// the nearest row.
    pub fn update_convs(&mut self, change: impl FnOnce(&mut Vec<Conversation>)) {
        let selected = self.selected_id();

        change(&mut self.convs);
        self.convs.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.last_activity.cmp(&a.last_activity))
                .then_with(|| a.title.cmp(&b.title))
        });
        find::refresh(self);
        let pos = selected
            .as_ref()
            .and_then(|id| self.position_of(id))
            .or_else(|| self.open.as_ref().and_then(|id| self.position_of(id)));
        let last = self.sidebar_items().len().saturating_sub(1);
        self.sidebar_sel = pos.unwrap_or(self.sidebar_sel).min(last);
    }

    /// Where `id` is in the list as shown now (the tab's chats or the finder's matches).
    pub fn position_of(&self, id: &ConvId) -> Option<usize> {
        self.sidebar_items().iter().position(|c| &c.id == id)
    }

    /// Move the list selection one row, never past either end.
    pub fn step_selection(&mut self, down: bool) {
        self.sidebar_sel = stepped(self.sidebar_sel, self.sidebar_items().len(), down);
    }

    /// The sidebar shows the current tab's conversations, pinned first, newest activity first;
    /// while finding, the matches of every network, best first.
    pub fn sidebar_items(&self) -> Vec<&Conversation> {
        if let Some(find) = &self.find {
            return find.matches(&self.convs);
        }
        self.convs
            .iter()
            .filter(|c| self.tab.is_none_or(|n| c.network == n))
            .filter(|c| !is_empty_contact(c) || self.open.as_ref() == Some(&c.id))
            .collect()
    }

    /// The mode of the keys: a recording first, then a question, then the inputs that take the
    /// box, then the composer, else NORMAL.
    pub fn mode(&self) -> Mode {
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
    pub fn records(&self) -> bool {
        matches!(self.composer.mode, ComposerMode::Record { .. })
    }

    /// The conversation under the sidebar cursor.
    pub fn selected_conv(&self) -> Option<&Conversation> {
        self.sidebar_items().get(self.sidebar_sel).copied()
    }

    /// The id of the chat selected in the list, if any.
    pub fn selected_id(&self) -> Option<ConvId> {
        self.selected_conv().map(|c| c.id.clone())
    }

    /// All, then every configured network once, in account order.
    pub fn tabs(&self) -> Vec<Option<Network>> {
        let mut tabs = vec![None];
        for a in &self.accounts {
            if !tabs.contains(&Some(a.network)) {
                tabs.push(Some(a.network));
            }
        }
        tabs
    }

    /// The least healthy state of a network's accounts: one broken account colours the tab.
    pub fn network_state(&self, network: Network) -> Option<&ConnState> {
        let rank = |s: &ConnState| match s {
            ConnState::Connected => 0,
            ConnState::Connecting => 1,
            ConnState::Disconnected => 2,
            ConnState::LoggedOut | ConnState::Error(_) => 3,
        };
        self.accounts
            .iter()
            .filter(|a| a.network == network)
            .map(|a| &a.state)
            .max_by_key(|s| rank(s))
    }

    pub fn open_conv(&self) -> Option<&Conversation> {
        let id = self.open.as_ref()?;
        self.convs.iter().find(|c| &c.id == id)
    }

    /// The next chat of the current tab with unread messages after the selection, wrapping
    /// around; muted chats are skipped, and so is the open one.
    pub fn next_unread(&self) -> Option<usize> {
        let items = self.sidebar_items();
        let n = items.len();
        (1..=n)
            .map(|k| (self.sidebar_sel + k) % n)
            .find(|&i| self.wants_reading(items[i]))
    }

    /// An unread, unmuted chat that is not the one on screen.
    pub fn wants_reading(&self, c: &Conversation) -> bool {
        c.unread > 0 && !c.muted && self.open.as_ref() != Some(&c.id)
    }

    /// Back to plain writing with the chat's draft: after esc or a completed mode action.
    pub fn leave_mode(&mut self) {
        self.composer.mode = ComposerMode::Write;
        self.restore_draft();
    }

    /// The chat's saved draft into the composer, the cursor at its end.
    pub fn restore_draft(&mut self) {
        self.composer.text.clone_from(&self.drafts.saved.body);
        self.composer
            .reply_to
            .clone_from(&self.drafts.saved.reply_to);
        self.composer.cursor = self.composer.text.len();
    }

    pub fn conv_title(&self, id: &ConvId) -> String {
        self.convs
            .iter()
            .find(|c| &c.id == id)
            .map_or_else(|| id.remote.clone(), |c| c.title.clone())
    }

    pub fn upsert_conv(&mut self, c: Conversation) {
        self.forget_changed_avatar(&c);
        self.update_convs(|convs| match convs.iter_mut().find(|x| x.id == c.id) {
            Some(x) => *x = c,
            None => convs.push(c),
        });
    }

    /// Drop the decoded picture of `c` when its avatar changed: a removed picture must not come
    /// back from the cache when a new one later lands at the same path.
    pub fn forget_changed_avatar(&mut self, c: &Conversation) {
        if self
            .convs
            .iter()
            .find(|x| x.id == c.id)
            .is_some_and(|x| x.avatar != c.avatar)
        {
            self.images.forget_avatar(&c.id);
        }
    }
}

impl TimelineView {
    /// The index of the newest loaded message (0 when none is loaded).
    pub fn last_index(&self) -> usize {
        self.messages.len().saturating_sub(1)
    }

    /// A history page replaces the loaded window; `more` says the daemon has older rows.
    pub fn replace_page(&mut self, messages: Vec<Message>, more: bool) {
        let kept: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        self.line_cache.retain(|id, _| kept.contains(id.as_str()));
        self.messages = messages;
        self.top_line = None;
        self.oldest_reached = !more;
    }

    /// The cursor on the message `id`, or on the newest loaded one when it is not loaded.
    pub fn cursor_to(&mut self, id: Option<&str>) {
        self.cursor = id
            .and_then(|t| self.messages.iter().position(|m| m.id == t))
            .unwrap_or_else(|| self.last_index());
    }

    /// The message under the timeline cursor.
    pub fn selected_message(&self) -> Option<&Message> {
        self.messages.get(self.cursor)
    }

    /// A live message into the loaded window; true when it is new there. A changed one replaces
    /// its row (false). One newer than a window that does not reach the newest stays out
    /// (false): between the two lie messages not loaded.
    pub fn upsert_message(&mut self, m: Message) -> bool {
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

    /// Keep the loaded window bounded, dropping the end far from the cursor and the line counts
    /// of what it drops; it can always be paged in again. Pages are bounded by timestamp, so
    /// the cut never splits messages of one timestamp: the part dropped lies on the far side
    /// of the bound and never comes back. The run stays loaded instead, a window over the
    /// bound by its size.
    pub fn trim_messages(&mut self) {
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

    /// Wrapped lines of `m`'s text block at `width`, measured once per (width, body) pair.
    pub fn text_lines(&mut self, m: &Message, width: u16, measure: impl FnOnce() -> u16) -> u16 {
        if let Some((w, len, lines)) = self.line_cache.get(&m.id)
            && *w == width
            && *len == m.body.len()
        {
            return *lines;
        }
        let lines = measure();
        self.line_cache
            .insert(m.id.clone(), (width, m.body.len(), lines));
        lines
    }
}

impl StatusLine {
    /// What the pending question is about, if one waits.
    #[cfg(test)]
    pub fn asks(&self) -> Option<&Ask> {
        self.question.as_ref().map(|q| &q.ask)
    }

    /// A status line that hides after a few seconds.
    pub fn notice(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.since = None;
    }

    /// An error or a hint that needs action: it stays until esc or the next status line. Alerts
    /// that arrive together (every account's start-up error) share the line, newest last.
    pub fn alert(&mut self, text: impl Into<String>) {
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
    pub fn alert_line(&self) -> String {
        self.alerts.join(ALERT_SEPARATOR)
    }

    /// The status line is the alerts (nothing replaced them since).
    pub fn alerts_shown(&self) -> bool {
        !self.alerts.is_empty() && self.text == self.alert_line()
    }

    /// The alerts of `account` go when it connects again, so an old error does not stay in view.
    /// The other alerts stay. A line that replaced the alerts stays too.
    pub fn clear_account(&mut self, account: &str) {
        let shown = self.alerts_shown();
        let prefix = format!("{account}: ");
        let before = self.alerts.len();
        self.alerts.retain(|a| !a.starts_with(&prefix));
        if shown && self.alerts.len() != before {
            self.text = self.alert_line();
        }
    }

    /// Esc on the status line: the oldest alert goes, the others stay; any other line clears.
    pub fn dismiss(&mut self) {
        if self.alerts_shown() {
            self.alerts.remove(0);
            self.text = self.alert_line();
        } else {
            self.alerts.clear();
            self.text.clear();
        }
    }
}

/// A Signal contact without a message: the phone's contact sync makes a chat of each contact,
/// and the Signal app lists none of them. The list hides it; the finder still finds it, and an
/// open one stays in view.
pub fn is_empty_contact(c: &Conversation) -> bool {
    c.network == Network::Signal
        && c.kind == ConvKind::Dm
        && c.last_activity == 0
        && c.draft.is_none()
        && !c.pinned
}

/// `sel` one row down or up in a list of `len` rows, staying on the list.
pub fn stepped(sel: usize, len: usize, down: bool) -> usize {
    if down {
        (sel + 1).min(len.saturating_sub(1))
    } else {
        sel.saturating_sub(1)
    }
}

/// How many of `unread` incoming messages lie before `messages`, beyond the oldest loaded one.
pub fn unread_before(messages: &[Message], unread: u32) -> u32 {
    let incoming = messages.iter().filter(|m| !m.from_me).count();
    unread.saturating_sub(incoming as u32)
}

/// The first of the last `unread` incoming messages; the oldest loaded one when fewer are
/// loaded, since the rest of the unread ones lie before it.
pub fn first_unread(messages: &[Message], unread: u32) -> Option<&Message> {
    let n = (unread as usize).checked_sub(1)?;
    messages
        .iter()
        .rev()
        .filter(|m| !m.from_me)
        .nth(n)
        .or_else(|| messages.first())
}
