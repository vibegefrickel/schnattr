# schnattr - Design plan

schnattr is a local tool. The stack mirrors herdr.
This plan is not legal advice. The section "Legal feasibility per network" is a reading of vendor
terms, licences and enforcement history.

## 1. Goal and scope

`schnattr` is a terminal chat client for macOS. It shows the direct chats and group chats of
several networks in one list, with pictures in the timeline (Kitty graphics protocol). It is for
one user with personal accounts on one Mac. The licence is AGPL-3.0-only. There is no release,
no package and no CI: each user clones the repository and builds schnattr with `just install`.

AGPL-3.0-only is the licence of presage and libsignal-service-rs, which schnattr links in
process. The source is the git repository.

The table lists the networks in the order of priority. The section "Legal feasibility per network"
gives the legal basis of each network.

| Network  | Library                                           | State                         |
|----------|---------------------------------------------------|-------------------------------|
| Signal   | presage, as a linked device                       | in daily use                  |
| iMessage | `chat.db` read-only, sends through AppleScript    | in daily use                  |
| WhatsApp | whatsapp-rust, behind `acknowledge_unofficial`    | linked, in testing            |
| Telegram | grammers, QR login                                | in daily use                  |
| Slack    | own Web API client and Socket Mode, one account for each workspace | live on a real workspace |

MS Teams is out of scope. Teams stays in its own app for calls and calendars. Microsoft Graph
gives access to chats only for work or school accounts, and the admin of each client tenant
must give consent.

In scope:

- Text, replies, reactions, edits and deletes, where the network has them. Polls on Signal.
- Read state, delivery state, direct chats and groups.
- Pictures in the timeline. Other attachments show as cards that the user can download and open.
- Full history: schnattr imports all that the network gives.
- Block, unblock, delete a chat, mute on the network, local pins.

Out of scope:

- Calls, stories and status posts, bots, broadcast lists, channel administration.
- Typing indicators, Note to self and Saved Messages.
- Matrix and Beeper. Discord, because it is tier D (see "Legal feasibility per network").
- Access from other machines, hosted components of our own, CI.

The target environment is macOS Tahoe 26.x and Ghostty with herdr as the multiplexer. The maintainer
tests only Ghostty. The section "Images" describes how the TUI selects a picture protocol.

## 2. Legal feasibility per network

Tiers:

- A: official API.
- B: your own local data, through automation that the vendor provides.
- C: unsupported but not prohibited.
- D: explicitly prohibited by the terms of the vendor.

| Network   | Tier | Basis | Realistic consequence of use | Decision |
|-----------|------|-------|------------------------------|----------|
| Signal    | C    | The terms have no third-party-client clause. They only forbid "unauthorized manners". libsignal says "use outside of Signal is unsupported". That is a support statement, not a ban. Linked devices are a documented protocol. presage and libsignal-service-rs are AGPL-3.0. schnattr does not use the Signal name or logo. | If Signal changes provisioning (2 or 3 times a year), the client breaks. Account termination is possible in theory. No case is known for personal linked-device clients. | **In** |
| iMessage  | B    | schnattr reads `~/Library/Messages/chat.db` on your own Mac (your data, Full Disk Access). It sends through the public AppleScript interface of Messages.app, which Apple ships for this use. There is no protocol re-implementation, no SIP change and no private API. | The client breaks on macOS releases (Tahoe changed chat GUIDs). There is no problem with the terms. Apple shut down the reverse-engineered route (rustpush, pypush, Beeper Mini style) in 2023. schnattr does not use it. | **In** |
| WhatsApp  | D    | The "Legal and Acceptable Use" terms forbid access to the Services "through unauthorized or automated means". They also forbid reverse engineering and derivative clients. The FAQ says that linking unofficial apps "may result in a temporary or permanent account ban". whatsapp-rust and whatsmeow are unofficial clients. | The account can get a ban (a 2025 wave hit personal users with low volume). A civil action against a personal user has no precedent. Meta sued the makers of mods with malware, not users. Under German law, a breach of the terms is a contract matter, not an offence. | **In, behind an opt-in gate** |
| Telegram  | A    | Third-party clients are welcome. The conditions are an own api_id and api_hash, no spam and no official branding. | If the conditions hold, there is none. Flood or spam leads to a permanent ban. | **In** |
| Slack     | A    | schnattr uses an own Slack app with user-token scopes in each workspace and Socket Mode for events. The app is internal, so the normal rate limits apply. Guests cannot authorize apps. A workspace that needs app approval needs an admin. The browser-session token route (`xoxc` and cookie, as wee-slack, slackdump and mautrix-slack use) covers guest workspaces, but it breaks the wording of the Developer Policy. | The official route has none. schnattr does not use the session route. | **In, official app mode only** |
| Discord   | D    | The Community Guidelines (2025-09-29, rule 14) forbid "self-bots or user-bots". The support article on self-bots says that an automated user account "can result in an account termination". No official route reads the DMs of the user: a bot sees only its own DMs, `dm_channels.read` and `rpc` are "only available to approved partners", and the Social SDK gives DMs only in a game context, with 72 hours of history. A full client needs a user token, the web client headers and a browser TLS fingerprint. | In 2025 and 2026, accounts got disabled in normal use of discordo, Dissent, Abaddon and concord, often after the first DM or an image upload. hCaptcha can stop the login and a first DM, and a TUI cannot solve it. | **Out** (2026-11-25) |

EU angle: the EU Software Directive 2009/24/EC, Art. 6, permits decompilation for
interoperability. That protects the work of the library authors, not your WhatsApp account. A
breach of the terms stays a contract matter, and the remedy of the vendor is termination.

## 3. Language: Rust

| Criterion            | Rust                                                                   | TypeScript                                                            | Zig                                        |
|----------------------|------------------------------------------------------------------------|-----------------------------------------------------------------------|--------------------------------------------|
| Signal               | presage and libsignal-service-rs (libsignal itself is Rust)            | none native: wrap signal-cli JSON-RPC (Java or GraalVM sidecar)        | none                                       |
| iMessage             | sqlx on `chat.db`, `crabstep` for the typedstream `attributedBody`     | sqlite and hand-written typedstream parsing                            | sqlite through C, hand-written parsing     |
| WhatsApp             | whatsapp-rust 0.7 (MIT, active, media, groups, history sync)           | Baileys 7.x (worst ban record, wraps a Rust wasm bridge anyway)        | none                                       |
| Telegram             | grammers (active, Codeberg), tdlib-rs 1.4                              | gramjs (archived 2026-07), fork `teleproto` (active)                   | TDLib through C FFI only                   |
| TUI and Kitty images | ratatui 0.30 and the own Kitty engine (`pictures/`)                    | ink 7 and ink-picture (needs sharp), OpenTUI (Bun only)                | libvaxis (good native Kitty support)       |
| Local build          | `cargo build`, one binary                                              | needs Node 22 or newer, or Bun                                         | one binary                                 |
| Verdict              | **chosen**                                                             | runner-up, weak Signal and iMessage support                            | no protocol ecosystem                      |

herdr is Rust and ratatui, so the UX reference and the stack match.

### 3.1 Stack, mirrored from herdr

| Concern          | herdr uses                                                        | schnattr uses                                |
|------------------|-------------------------------------------------------------------|----------------------------------------------|
| Layout           | single crate, `src/` modules, one helper crate                    | single crate, `src/` modules                 |
| TUI              | ratatui 0.30 (`unstable-rendered-line-info`), crossterm 0.29      | same                                         |
| Async            | tokio 1 (`rt-multi-thread`, `macros`, `sync`, `time`, `process`, `io-util`) | same features                      |
| Config           | serde, toml 0.8, jsonc for keybindings, schemars for the schema   | serde and toml only                          |
| CLI              | clap 4.5 (`std`, `help`, `usage`), clap_complete                  | clap 4.5, same features                      |
| IPC              | `interprocess` 2.4 local sockets, postcard (`serde`) frames       | same                                         |
| Logging          | tracing 0.1 and tracing-subscriber (`env-filter`)                 | same                                         |
| Text             | unicode-width 0.2, unicode-segmentation 1                         | same                                         |
| Time             | jiff 1 (`std`, `tz-system`, `tzdb-zoneinfo`)                      | time 0.3 (`formatting`)                      |
| Images           | none (child PTY output passes through)                            | own Kitty engine (`pictures/`), own tty query |
| Storage          | none                                                              | sqlx and SQLite, Keychain through `security` |
| Protocols        | none                                                              | presage, `crabstep`, whatsapp-rust, grammers, reqwest |

sqlx and the protocol crates are the only additions to the set of herdr.

`rust-toolchain.toml` follows the current stable (edition 2024). The lint set is in `Cargo.toml`
(`[lints]`: clippy `pedantic` plus some restriction lints) and `clippy.toml`. The other tool files
are `rustfmt.toml`, `deny.toml`, `rust-analyzer.toml` and `.editorconfig`.

## 4. Architecture

### 4.1 Crate layout

schnattr is one crate, like herdr. `AGENTS.md`, section "Layout", has the map: one line for each
file, and the file set of each network directory. This plan keeps no second copy.

### 4.2 Core model (network-agnostic)

`src/model/` has the shared types. No type in it depends on a network.

- `Network` names the five networks. `Account` holds the id, the network, the label and the
  connection state (`ConnState`).
- `ConvId` is the account and the remote of a chat. `Conversation` is one row of the chat list.
- `Message` holds the text, the attachments, the reactions, the reply target, the delivery
  state and, for a poll, the options and the votes. `Attachment`, `Reaction`, `Poll` and
  `Receipt` belong to it.
- `Author` is `Me` or a peer. Adapters build our own content from `Author::of`.
- `SearchScope` is the scope of a search: all, one network or one chat.

Ids:

- A conversation id is `<account>:<remote>`. Signal groups use `g:<master key hex>` as the remote.
- A message id is `<account>:<remote>:<network id>`.
- An attachment id is `<message id>:a<index>`.
- The sender of our own content is `ME` (`"me"`) on each network.

### 4.3 Adapter trait

`src/adapter.rs` has the contract between the daemon and an adapter:

```rust
pub trait Adapter: Send {
    fn start(
        self: Box<Self>,
        ctx: AdapterContext,
        cmds: mpsc::Receiver<Command>,
    ) -> oneshot::Receiver<Result<()>>;
}
```

- Adapters talk only through channels. They receive `Command`s and emit `Event`s.
- `start` returns at once. When the adapter stops, the channel resolves. The daemon then starts
  the adapter again with backoff.
- A `Command` goes from the daemon to the adapter. The commands are sends, downloads, reads,
  message actions, chat actions, login, logout and shutdown. The larger commands carry a payload
  struct. Each command except `Shutdown` carries a reply channel.
- An `Event` goes from the adapter to the daemon. The events are the connection state, chats,
  messages, reactions, votes, receipts, reads, mutes, merges, our own network ids and the login
  steps.
- `adapter::permanent(..)` marks an error that a retry cannot fix. The outbox retries all other
  errors.
- The daemon folds reactions, votes and receipts into the stored message and sends the full
  message again. So the TUI only upserts messages. A replayed message, a repeated reaction or an
  older reaction changes no row, and the daemon pushes nothing for it.

Four adapters run on the shared runtime: iMessage, WhatsApp, Telegram and Slack. Each implements
`common::Run` and `common::Commands`. The blanket impl of `Run` is their `Adapter::start`.
`common::run_commands` owns the command loop and sends the replies. A `Commands` method returns
its answer. A slow transfer returns `common::Reply::Later`. Signal implements `Adapter` itself,
because presage runs on its own thread with a `LocalSet`.

Logins:

- `schnattr login <account>` links Signal and Telegram (QR code) and stores the Slack tokens.
- WhatsApp pairs inside the daemon (`Command::Login`, codes as `Event::LoginCode`).
- While a login runs, the account supervisor holds the adapter stopped (`Control::Pause`, then
  `Control::Resume`).

`AGENTS.md`, section "Adapters", has the rules for adapter code.

### 4.4 Daemon, IPC, storage

Process model:

- `schnattr daemon` owns all adapters and the store. The TUI is a thin client.
- If no daemon runs, the TUI starts one. If the daemon comes from an older build, the TUI
  replaces it (`src/tui/start.rs`). A newer daemon stays. There is no launchd agent.
- One daemon runs for each data directory (`daemon.lock` and a `Hello` probe).
- One supervisor for each account restarts a stopped adapter with backoff.
- A watchdog (`daemon/watchdog.rs`) watches the core tasks. If one panics, the daemon stops with
  an error, so that the next start is clean.

IPC (same Mac only):

- The transport is an `interprocess` local socket at `~/.local/share/schnattr/sock`.
  Frames are postcard with a u32 length prefix. All files are owner-only. The daemon refuses a
  logout, a shutdown and a file send from a peer that is not the schnattr binary (`ipc::peer`).
  Every other request is open to each process of the user.
- `ipc::Request` and `ipc::Response` are in `src/ipc/mod.rs`. The answer to `Hello` carries
  the build id, the only compatibility gate, and a reserved `protocol` field.
- After `Request::Subscribe`, the daemon pushes `ipc::Pushed` values: `Account(AccountPush)` or
  `Resync`. Clients never see an adapter `Event`.

Event flow:

1. Each adapter sends its `Event`s into one channel.
2. The dispatcher (`daemon/events/`) writes them to the store.
3. The dispatcher turns the stored result into `ipc::Push` values for the clients.
4. Conversation rows follow 200 ms after messages and reads (debounced). They carry the unread
   count and the order, which only the store computes. The TUI never takes them from messages.

The dispatcher sanitizes network text once (`sanitize_event`):

- It strips control characters except `\n` and `\t`, and the bidi overrides U+202D and U+202E.
- Balanced embeddings (U+202A, U+202B with U+202C) and isolates (U+2066 to U+2068 with U+2069)
  stay for Arabic and Hebrew. An unbalanced opener or closer goes.

Unlisted chats (`Store::delete_unlisted`): one listing cannot delete history, and the network cannot
delete what the user keeps.

- `conversations.unlisted` is 0 (listed), 1 (missed once) or 2 (gone). `unlisted_since` holds the
  `SystemTime` of the first miss.
- A first miss in a listing (`Event::ConversationsComplete`) writes 1 (`Unlisted::Marked`).
  Clients see no change, and sends work. Only 2 sets `Conversation::unlisted`.
- A miss less than 24 hours after the first miss (`SWEEP_CONFIRM`) changes nothing, so a reconnect
  is not a second day. A later miss deletes the chat with its messages (`Unlisted::Removed`). On a
  Slack free plan, the local copy is the only copy of messages older than 90 days.
- A pinned chat or a chat with a draft stays (`Unlisted::Kept`). When it is gone, it gets 2, a
  push and one `info` line per run (`Daemon::kept_logged`). `:delete`, an unpin or a cleared draft
  releases it (`Store::release_unlisted`). `:block` still deletes it.
- A chat with activity after the snapshot stays. A listing that names the chat
  (`Store::relist_listed`), a message and an announce clear the mark. `Event::ConversationRemoved`
  deletes at once. The sweep leaves no marker in `deleted_chats`.

Delete a chat (`:delete`, `Request::DeleteConversation`, `daemon/deleted.rs`) is local first:

1. `Store::forget_conversation` forgets the rows under a marker (`deleted_chats`). The marker
   stops at the time of the delete, because a sender can date a message up to a day ahead. A
   message dated ahead that the network imports again brings the chat back. Mark-all-read stops
   at the same time.
2. `Command::DeleteConversation` deletes the chat for us on the network.
3. `dispatch` ignores messages and reads up to the marker, and tombstones and edits of messages
   that it no longer holds (`past_delete`). It parks new announcements in memory, and a newer
   message brings the chat back under its parked row.
4. A merge (`MergeConversation`) gives `into` the later marker of the two chats
   (`merge_conversation`, `Daemon::carry_delete`). `from` keeps its own marker.

Store (`~/.local/share/schnattr/schnattr.db`, sqlx and SQLite in WAL mode):

- The tables are `conversations`, `messages` (with the FTS5 table `messages_fts`), `read_markers`,
  `outbox`, `drafts`, `blocked`, `deleted_chats`, `own_ids`.
- `store/schema.rs` makes the final shape and stamps `USER_VERSION` 10. `schema::migrate` lifts
  a store from version 7 one step at a time, after a copy to `backups/before-v<N>.db`. The store
  refuses a store below version 7 or newer than the build, and it prints a hint.
- The daily housekeeping (`daemon/prune.rs`) copies the store into `backups/` (three copies
  kept) and optimizes it.
- The store never limits history by age or count and never removes messages. Telegram and Slack
  backfill each chat to its first message in the background. `docs/slack.md` has the Slack
  details.
- The files are plain, owner-only files (umask 0077, directories 0700). FileVault is the
  protection at rest. schnattr does not use SQLCipher, because it needs its own libsqlite3-sys
  build, and presage, the WhatsApp storage and grammers must share one version.

Sends and read receipts:

- Sends go through the outbox (section "Offline-first sending", `daemon/outbox.rs`).
- When you open the chat, `read_receipts = "on_open"` (the default) tells the sender.
  `read_receipts = "never"` sends none. Read receipts without an answer from the adapter go out
  again after the next connection (`daemon/receipts.rs`).
- `AGENTS.md`, section "Chat actions", has the rules for read receipts, block, delete and mute.

Files:

- The media cache is `~/.cache/schnattr/media/<account>/`. `common::media_path` names
  attachments. `common::avatar_path` names pictures under `avatars/`.
- The housekeeping holds the cache to `media_cache_mb` and removes the oldest files first. An
  attachment that lost its file becomes pointer-only, and the TUI downloads it again.
- iMessage attachments stay under `~/Library/Messages/Attachments`. schnattr opens a copy in the
  media cache, never the original.
- The adapter state of each account is under
  `~/.local/share/schnattr/accounts/<account>/`. It holds the presage store, the
  WhatsApp store, the Telegram session file and `slack.json`.

Secrets go to the macOS Keychain through `/usr/bin/security` (`secrets.rs`). The service is
`schnattr`. The account is `<account>.<name>`, for example `telegram.api_hash` or
`slack.acme.user_token`. Secrets are never in the config file. schnattr does not use the
`keyring` crate. Items that the system tool creates stay readable after each rebuild, with no
code-signing prompts.

The config file is `~/.config/schnattr/config.toml`. `README.md`, section "Config", has the example
and each key.

The account id is the network name: `signal`, `imessage`, `whatsapp`, `telegram`. Slack has one
account for each workspace: `[accounts.slack.<workspace>]` is the account `slack.<workspace>`.
There is no `network =` field and no short form. The account order is the order of the sections
in the config file, everywhere.

Naming: user-facing text says "chat". Code says "conversation".

## 5. TUI and UX

`README.md`, sections "Keys" and "How schnattr behaves", describe the TUI for users. `AGENTS.md`,
section "TUI", has the rules for TUI code. This section gives the design: what the TUI shows and how
it acts.

### 5.1 Layout

- One line instead of boxes divides the screen into three parts (`ui::draw`):
  1. The chat list and the chat, from the first row down to the status bar. One plain vertical line
     divides them (`frame::divider`, dimmed, no joints). The rule under the chat header stops at
     that line.
  2. The status bar: one row over the full width, directly under the list and the chat
     (`ui/status.rs`).
  3. The omnibox: the last rows, as the command line of vim (`ui/composer.rs`).
- There is no outer frame and no top row. The widgets draw no frames. Only the help overlay is a
  box.
- The right column holds the chat header and the timeline. Our own messages are on the right. The
  timeline and the list keep one empty row over the status bar (`header::draw_main`,
  `sidebar::draw`). The maximal layout has no such row, because the bottom border of each box
  does that work (`ui::spare_rows`).
- The TUI dims the pane without the focus (`frame::dim_pane`, `Modifier::DIM` on each cell). It dims
  the list while the chat or the composer has the focus, and the chat while the list has it. With
  the list hidden, the TUI dims nothing. The pictures dim with their pane (2026-11-16). The cells
  cannot dim a picture, so a dimmed pane places the dimmed copy of each picture (alpha × 0.5, sent
  as RGBA, no second decode): the list entries, the header picture or stand-in, the message
  pictures and the tiles. The lines have no focus color.
- Below 60 columns (`frame::NARROW_BELOW`, `frame::Split::Above`), the list sits above the
  chat. It takes a third of the height over the full width, and one dimmed horizontal line divides it from the
  chat. The keys stay the same.
- `ctrl+b` hides the chat list and sets the minimal layout (`App::panes`, `frame::Panes`,
  `actions::toggle_list`). Then the TUI shows no list and no divider. The chat and the composer
  take the width, or the full height in the narrow layout. `ctrl+b` again shows the list in the
  layout from before. A key that focuses the list shows it again (`keys::reveal_focused_list`),
  and so does `f`. The TUI does not save the state.
- The layout "maximal" (`layout = "maximal"`, `B` for this run, 2026-11-16) puts the list and
  the chat in rounded boxes, as lazygit does (`frame::split_boxed`, `frame::pane_box`). The
  title sits in the top border: "Contacts", and "Chat" or "Search" while search results show.
  `ui/` gives the titles, so the frame holds no title text and youtr can name its own panes.
  The box with the focus takes the accent, and the other box and its title are `DarkGray`. The rule
  under the chat header joins the sides of the box with T pieces (`frame::join_rule`, `├────┤`)
  in the color of the box. `ui::draw` draws it after the dimming, so it never looks dimmer than
  the border. The boxes touch, with no divider column. The list box keeps the outer width of
  `frame::list_width`. Below 60 columns, the boxes stack. With the list hidden, the
  chat box takes the full width. The status bar and the omnibox have no border. Everything
  inside a box uses its inner area (`ui::panes`): the header, the timeline, the pictures and
  `App::hits`. The layout "maximal" is the default (`tuilibr::frame::Layout`, the maintainer,
  2026-11-19).
- The selected row of a focused pane (the list, the search results, the header of the selected
  message) is `ui::selection`. It is `Color::Black` on `Color::Gray`, the dark of the palette on its
  gray (slot 7), as herdr draws its active tab. It is never reverse video, which takes the bright
  text color as the ground. Every letter on the selection is dark: the selected message header
  drops the colors of its name, time and ticks there and keeps their weight. The selected row of
  an unfocused list has the dark gray ground (`Color::DarkGray`).

### 5.2 Omnibox and status bar

- The omnibox holds every input. `App::mode()` gives the mode: NORMAL, INSERT, EDIT, REACT, VOTE,
  RECORD, ATTACH, FILTER (`f`), SEARCH (`/`), COMMAND (`:`) or CONFIRM.
- The omnibox shows one thing at a time (`composer::shown`), in this order:
  1. A question (CONFIRM).
  2. The input of FILTER, SEARCH or COMMAND (`❯ al`, `❯ hello`, `❯ :re`): one row, with the end of a
     wide text in view. The draft stays in its state and comes back after esc or enter.
  3. The status text (`StatusLine`), while the user does not type in the composer.
  4. The draft of the open chat.
- Each input row starts with `❯ ` in column 0. The omnibox has no left padding and one column of
  right padding. Wrapped rows of a message start at column 2. In NORMAL, the draft is dim.
- The draft grows the omnibox with its text, up to eight rows, and the chat keeps at least four rows
  (`ui::draw`). The other inputs and the status text take one row. The omnibox has no line of its
  own.
- The ground of the status bar (`status::draw_bar`) is the black of the palette (`Color::Black`, one
  step above the background in a theme). It is never the bright black that themes use for dim text.
  The text on it is `Color::Gray`. From left to right, the bar shows these parts:
  - The mode block: the background color of the terminal on the mode color, bold
    (`status::mode_color`). Below 60 columns, the block is one letter (`?` for CONFIRM). The colors
    follow a vim status line:
    - red (the accent of a warm theme) for NORMAL
    - light green for INSERT
    - blue for FILTER and SEARCH
    - yellow for COMMAND
    - light cyan for EDIT, REACT, VOTE and ATTACH
    - light red for CONFIRM and RECORD
  - The network tabs (section 5.3).
  - The middle, in the center of the room that the sides leave. While the user types an input in the
    omnibox, it shows the status text first. When the room is short, the parts drop from the end, so
    the status text stays. After the status text, the middle shows the hint of the mode:
    - the reply, edit, react or attach title
    - the vote title, its keys and the numbered options
    - the search scope and the result count
    - the filter matches
    - the commands that match the typed prefix
    - in INSERT, while an "@" token stands before the cursor, the matching members of the chat
      (`@ Anna  [Bea]  Carl`). Up and Down select, Tab and Enter put in "@Name ", and Esc closes
      the list. The daemon finds the mentions in the sent or edited text (`model::mentions_in`):
      an "@" at the start or after a char that is not a letter or a digit, then the longest
      member name. A name that two members share makes no mention.
  - The right side, in `Color::White`, has three groups. The first is the open or selected chat with
    its network (`Signal: Alice`). The second is the unread total of the unmuted chats (none at
    zero). The third is the date and time (`Thu 16 Nov 22:13`, from `App::now`). When the middle
    does not fit whole, the groups drop from the left. The time stays whole while the bar has room.
  - The icons of the run at the right edge (`status::icons`), green while fine, else red. The bell
    shows the notifications of this run (`App::notifications`): `󰂚` (`notify`), or `󰂛` (`quiet`)
    after `:notify` or the config silenced them. The daemon link (`App::daemon_linked`) is `󰌘`
    (`daemon`), or `󰌙` (`no daemon`) before the first connect and during a reconnect (`tui::Link`).
  - Two spaces (`status::SEPARATOR`) divide the parts of the hint and the groups of the right side.
    The bar has no dividers.
- A notice (`StatusLine::notice`, gray) goes away after 10 s (`actions::expire_status`), but not
  while a `:delete` or `:block` question waits. `events::CONNECTING` stays until the first chat list
  arrives.
- An alert (`StatusLine::alert`, red: failed requests, `Msg::Error`, login hints) stays. When an
  account reports `ConnState::Connected`, `StatusLine::clear_account` removes its alerts. Esc in the
  chat list, with nothing left to leave, removes either kind (`StatusLine::dismiss`).
- A `Question` keeps the prompt that it showed (`Question::shown`), also after a rename of its chat.
  When another line replaces a question, the question is gone.

### 5.3 Network tabs and the chat list

- The tabs are the first group of the status bar (`status::tabs`). The first tab is All (a globe).
  Then one tab follows for each network, in the order of the config file. Each tab has one space on
  both sides.
- A tab only filters the chat list (`App::tab` filters `App::sidebar_items()`). The daemon knows
  nothing about tabs. `sidebar_sel` is an index into that filtered list. Each tab remembers its
  selected chat (`App::tab_selection`). The TUI does not save the tab state.
- The color of a tab shows the connection state of its network. All is always green. The current tab
  is bold on the dark gray ground of a selected row (`Color::DarkGray`). It is never reverse video,
  because reverse video puts a block in the state color next to the mode block.
- The tabs get the width that the mode block, the icons and the date and time leave. When they do
  not fit, they scroll (2026-11-16, `frame::draw_bar` with `current`): the window of tabs starts
  late enough that the current tab shows. A left-out tab has an empty mouse hit
  (`App::hits.tabs`). With text icons and five networks, 2 tabs show at 60 columns and none at 40.
- Each chat has two rows in the list (`sidebar::draw_pictured_list`):
  - The picture of the chat, or its generated stand-in, is a square box at the left:
    `frame::square_columns(font, 2)` columns from the cell size of the font (4 with a 1:2 cell).
  - The first row is the name: bold while unread or selected, dim while the network no longer lists
    the chat. The unread pill is at its right edge.
  - The second row comes from `chat_row::SecondRow`, and `chat_row::spread` places it. It has the
    network glyph in its color (`signal` with text icons) and two spaces. Then it has the age of the
    newest activity in words (`tuilibr::time::age` (`AgeStyle::Yesterday`): `just now`, `3 hours ago`, `yesterday`, `2 days ago`,
    `3 weeks ago`, `4 months ago`, `1 year ago`). At its right edge, it has the markers (draft, pin,
    mute, gone) and one column of padding, for example `󰭹  4 days ago … 󰏫 󰐃 `.
  - On the gray selection of the focused list, the glyph has no color, because a colored glyph is a
    colored block there (`SecondRow::of`, `plain`). A short row cuts the left text from its end and
    keeps the pill and the markers.
- The secondary text of the list (the second row, the title of a gone chat) follows
  `sidebar::secondary`. It has one of three styles:
  - dim
  - the faint dark on the gray selection of the focused list
  - the lighter gray on the dark gray ground of the selected chat in the unfocused list
- The list dims a chat that the network no longer lists (`Conversation::unlisted`) and puts a marker
  after the others (`ui::unlisted_marker`, ` (gone)` in text icons).
- The list takes three tenths of the width (`frame::list_width`), at least 36 columns and never more
  than half, with no other cap. It scrolls so that the selected chat is the last one shown.
- A chat without a picture, or with a picture that still decodes, shows a stand-in: the Phosphor
  icon `User` for a direct chat or `Users` for a group, in black on a rounded square
  (`tuilibr::icons::render`, `Look::badge`). The hash of the title picks the square color from 12
  terminal colors (`images::stand_in_color`). The stand-in fills the box like a real picture. It
  is a 128x128 bitmap, without a file and without a decode worker.
- In a terminal without Kitty, the list and the header show the Nerd Font glyph of the same icon
  in the same color (`ui::pictures`, `Pictures::glyph`). With `icons = "text"`, they show no glyph.
- Every chat picture is a rounded square: the list picture, its dimmed copy, the header picture and
  the stand-in. The radius is 10 % of the shorter side. A picture of another shape is cut to the
  middle part with the shape of its box. Each chat picture keeps 1 transparent pixel on each side,
  so two pictures in the list have 2 px between them. Message pictures keep hard corners.
- The list hides Signal contacts without a message, because the contact sync of the phone makes a
  chat of each contact (`app::list::is_empty_contact`). The finder and an open chat show them. This
  is a view filter of `sidebar_items`, and the daemon keeps every row.
- The finder (`f`) keeps one row per chat, with the network marker and the group marker
  (`sidebar::draw_list`).

### 5.4 Chat header and timeline

- The chat header has four rows while the chat area is wide enough (`frame::header::HEADER_ROWS`,
  `PICTURE_MAX_COLUMNS` + 2 + `TEXT_MIN_COLUMNS`, 24 columns). The area also needs 6 rows or more: four rows, the rule and one timeline row.
  The picture, or the stand-in, is at the left. Next to it:
  - Row 1: the name, bold. The header shows no unread pill.
  - Row 2: the second row of the list, in `dim()`. The red details (`read-only`,
    `not on <Network> any more`) sit at the right side, before the markers.
  - Rows 3 and 4, for a group: the members (`header::members`: `38 participants: …`).
- Else the header has one row, so a picture never draws over the rule. It shows the name, then the
  second row and the details. When the room is short, the details go first, then the markers
  (`header::right_side`).
- The member rows hold whole names, the newest sender among the loaded messages first. They skip a
  name that is wider than a row. When not all names show, `, …` follows the last name. A direct chat
  has no member rows.
- `Conversation::participants` holds the names of the members without ourselves on iMessage, Signal,
  WhatsApp and small Telegram groups. `Conversation::participants_count` holds the full count.
  Telegram channels and supergroups show the count only.
- A Signal member without a name in the local stores shows as a short id, and so does a WhatsApp LID
  without a name. A stored row from before the names can still hold ids. An id takes the name of its
  loaded messages (`Message::sender_id`). The TUI never shows an id raw (`header::is_network_id`).
  An id is a WhatsApp JID on `s.whatsapp.net`, `lid` or `c.us`, or a Signal ACI or PNI in the shape
  of a UUID. A name with an `@`, such as a Telegram `@username` or an iMessage e-mail handle, is a
  name. The next announce replaces a stored id.
- The timeline draws a dim rule with the day above the first message of each recent day
  (`timeline::rules::Rules`, `format::day_label`: `Today`, `Yesterday`, `last Monday` within six
  days). An older day gets no rule, because each message shows its date. A recent day with more than
  30 loaded messages (`timeline::rules::BUSY_DAY`) gets a rule at each hour with messages
  (`Today, 14:00`). A day rule has one empty line over it (the gap after the message before) and
  one under it (`DAY_RULE_ROWS`). It keeps 4 empty columns at each side (`RULE_MARGIN`), and so
  does the `new` rule. The rules take the clock of `App::now`. The time of each message
  (`format::fmt_when`) takes the clock of the system.
- A message taller than the chat keeps the view inside it (`ui::timeline::layout::keep_in_view`).
  From above, the view shows its start. From below, it shows its end. While rows of it are hidden,
  `j` and `k` scroll it by half a screen (`TimelineView::hidden_rows`,
  `actions::scroll_tall_message`). Only then do they move the cursor.
- A poll (`MsgKind::Poll`) shows the question, then one line per option (`✓ 2. text (count) names`,
  `✓` and bold for our pick), then `poll · multiple choice · closed` in dim text. The timeline cuts
  the names to the width, and control characters become spaces (`format::one_line`).

### 5.5 Keymap (modal, no prefix key)

schnattr runs inside herdr, so it uses no prefix key. herdr owns `meh+h` and `meh+l`, so `H` and `L`
switch the tabs. The keys are modal, in the style of vim. The focus is the chat list, the timeline
or the composer.

The user types the search (`/`), the find (`f`) and the command line (`:`) in the omnibox. `?` shows
the help overlay with all keys. `:help` shows the commands. `README.md`, section "Keys", explains
them. When two columns do not fit the width and one column fits the height, the help shows one
column. Otherwise it keeps two columns. The date and time of the status bar redraw at each full
minute, also while the app is idle.

| Focus             | Keys                                                                      |
|-------------------|---------------------------------------------------------------------------|
| List and timeline | `q` quit, `?` help, `/` search, `f` find, `u` next unread, `H` / `L` tabs, `ctrl+b` hide the list, `:` command line |
| Chat list         | `j` / `k`, `gg` / `G` move, enter / `l` / Tab open, `i` write, esc dismiss the status text |
| Timeline          | `j` / `k`, `ctrl+d` / `ctrl+u`, `gg` / `G` move, `i` write, `r` reply, `+` react, `e` edit, `a` attach, enter / `l` open (pictures in the gallery), `o` open outside, `y` copy the text, `s` send again, `h` / esc back |
| Composer          | enter send, `shift+enter` or `alt+enter` new line, `ctrl+w` delete a word, `ctrl+u` clear, `ctrl+k` delete to the end, up / down a line, `alt+b` / `alt+f` a word, home / end the line, `ctrl+home` / `ctrl+end` the draft, `ctrl+g` editor, esc leave |

- The command line opens with `:` in the chat list or the chat, not in the composer, the finder or
  the search (`App::command`, `CommandLine`). `actions::run_command` runs a command. `:help` lists
  every command with the `about` text of its row in `command::COMMANDS`, a table of
  `frame::CommandSpec` rows that `frame::parse_command` and `frame::complete_command` read
  (`ui/help.rs`, `HelpPage::Commands`).
- The commands are `:delete`, `:block`, `:mute`, `:notify`, `:pin`, `:read-all`, `:reload`,
  `:logout` and `:help`. `:delete`, `:block` and `:logout` ask `y/n` through a `Question`. `y`
  answers yes in the focus of the question (`Question::focus`), and the answer `!` skips the
  question.
- `:notify` flips the notifications of this run (`App::notifications`, the mode that
  `notify::notification` uses). It goes to off, or from off to `auto`, and back to the config value.
  The TUI does not save the state.
- `:logout` sends the same `Request::Logout` as `schnattr logout`. Then it deletes the Keychain
  items of the account.
- The mouse selects tabs, chats, messages and search results (`keys::handle_mouse`). A left click
  can also move the focus to the chat or the composer. The wheel acts as `j` / `k` under the
  pointer. While a search is open, it moves the results. A click on the spare row under the last
  chat does nothing. Native text selection needs shift+drag.
- A mouse action closes the command line, and clicks and the wheel cancel a pending question
  (`keys::cancel_questions`). The positions come from `App::hits`: each draw fills it with the list
  and result offsets and the rect of each visible message (`Hits::list_row_height`).
- A search has a scope (`SearchScope`: all, network or conversation, from the focus and the tab).
  The query is in the omnibox, and the scope and the result count are in the status bar. The results
  fill the right pane under the chat header. When no chat is open, they fill the whole pane. A jump
  to a result that the TUI did not load opens the page around it. In this detached timeline, `j` at
  the bottom loads newer pages. Sending or `G` opens the newest page again.

### 5.6 Images

- Each picture has a bright and a dimmed copy for each box (`Entry::copy_for`). The dimmed copy
  comes from the bright copy, without a new decode. A chat picture needs 4 copies (the list and the
  header, each in two forms), which is `MAX_COPIES`. A message picture or a tile needs 2. After the
  first change of the focus, the terminal holds both forms, and a change of the focus only moves
  placements. A picture that the last frame did not draw keeps only the copies that it showed last
  (`ImageCache::trim_hidden_copies` at each `begin_frame`). So only the pictures on screen keep
  both forms in RAM. A box that changes its size can push out a copy of the other form. The next
  change of the focus then sends that copy again.
- Pictures need the Kitty graphics protocol. At start, the TUI asks the tty for the cell size,
  the foreground colour and the Kitty probe in one query (`tuilibr::terminal::start::query`), in
  raw mode before the reader of the keys starts.
- The picture module is `tuilibr::pictures` of the crate `../tuilibr`, with all decoders
  (features `turbo`, `heic`, `jxl`, `sips`). It decodes, resizes, shapes the copies, runs the
  decode jobs and writes the Kitty output. A change of the module is a change in tuilibr.
  `src/tui/images/mod.rs` keeps its own LRU of box copies, not `ThumbnailCache`, and no disk cache.
- The start query picks the transfer medium (`tui::query_start`). A local terminal that
  reads a temp file gets `t=t`, another terminal gets `t=d`, and SSH gets PNG.
  `SCHNATTR_KITTY_TRANSFER=direct|png|file` overrides the probe. The log names the medium at `info`.
- The frame engine (`pictures::kitty::screen`) sends each picture once (`a=T` with its placement,
  `C=1`, `q=2`). Each place gets `c=`, `r=` and its own placement id. Only a new or a moved
  placement goes out (`Placing::Changed`), so an unchanged frame costs 0 bytes. A full screen of
  17 places costs 2.55 MB in one direct pass, or 3 133 bytes through `t=t`.
- A flush sends at most 4 MB of new pixels (`EMIT_PASS_BYTES`). The rest waits for the next pass.
  While `ImageCache::pictures_wait` is true, the tick draws again.
- After a resize or a `terminal.clear()`, the engine sends the pixels of every picture again
  (`ImageCache::screen_cleared`). After a focus gain of the terminal, each picture sends its pixels
  again at its next placement (`ImageCache::focus_gained`). The pictures still count for the
  budget, and an old placement still gets its delete. `tui::draw` puts the cells and the
  pictures of a frame into one synchronized update (`backend::PictureOutput`).
- Above `terminal_images::TERMINAL_IMAGE_BUDGET` (128 MB), the engine deletes the oldest pictures
  off screen. The terminal evicts pictures without placement silently: Ghostty at 320 MB, and herdr
  stores each picture twice. After an eviction, the engine believes that the terminal holds the
  picture and only places it, and nothing shows. So the budget stays far under that limit.
- Without the Kitty protocol, `ImageCache::shows_pictures` is false. Then the list has no picture
  column, and the header has one row. The first status line after the connect shows
  `images::NO_PICTURES` once per run.
- Each box gets its own copy with its own Kitty id, because the engine does not scale
  (`Entry::copy_for`, at most `MAX_COPIES`). The header and the list share one cache key
  (`avatar_key`, `stand_in_key`). A copy is a `shape::copies::Bitmap`, RGB8 or RGBA8.
- A chat picture copy has the exact pixel size of its box. Message pictures and tiles go out at
  most `shape::copies::MESSAGE_MAX_PX` (1024 px) on the long side, and the terminal scales them
  into their cells.
- If a picture is partly on screen, the TUI places a Kitty crop of its visible cell rows
  (`images::Cut`, `Placements::place_crop`). The copy and its Kitty id come from the full box, so
  a scroll moves the crop and sends no pixels. The crop moves in whole cells. A loop that is partly
  on screen shows its still with the crop and plays again when its box is whole. The TUI
  limits the height of a picture, so a message always fits the viewport. A message picture never
  grows, and transparent pixels fill the rest of its box (`pictures::shape::copies`).
- A chat picture and the stand-in fill their box: the middle part of the picture with the shape of
  the box, rounded, with 1 transparent pixel on each side. The box copy is cut to the shape of its
  box less 1 px on each side (`CHAT_INSET`). `fast_image_resize` sizes it to that exact size
  (`pictures::resize`), and `shape::corners::round_corners` rounds it (`CORNER_RADIUS`, 10 % of
  the shorter side). Then it goes into the middle of a transparent box (`shape::copies`,
  `chat_copy`). So the soft edge is one screen pixel, and two list pictures keep 2 px between
  them. Message pictures and tiles keep hard corners.
- The cells cannot dim a picture, because the terminal draws it over them. So while the list is
  dimmed, it places a dimmed copy. That copy is the rounded bright copy of the same box with alpha
  × 0.5 (`shape::copies::DIMMED_ALPHA`), sent as RGBA. A focus change decodes no file.
- One picture in a message keeps its aspect. Two or more pictures make a grid of square tiles: each
  tile is a third of the width, 3 per row, 2 rows at most (`layout::measure_tiles`, `tile_size`,
  `MAX_TILES`). The cells of the tiles touch. Each tile copy (`Kind::Tile`, `tile_copy`) is the
  middle of the picture in a transparent inset of `TILE_INSET` (2 px), with hard corners. So two
  tiles have 4 px between them, across and down.
- With 7 or more pictures, tiles 1 to 5 show the first 5 pictures. The sixth tile is the more tile.
  It places the sixth picture dimmed under its cells (`DIMMED_ALPHA`, as an inactive list
  picture), with a z index below the cell grounds (`screen::Placements::place_under`). It shows
  `+N more` on a black ground, with no border (2026-11-18). A narrow tile shows `+N` only.
- A picture that is not downloaded still gets a tile with its card text. `layout::in_grid` decides
  which attachments are cards, for the measure and for the draw. Own messages align the rows right.
  Files that are not pictures stay cards under the grid. `o` opens the gallery of the whole chat.
- Tiles need no picture size, so a tile decodes only at its first place (`ImageCache::place_tile`).
- The decode (`pictures::decode::decode_image`) applies the orientation of the file. libheif
  decodes HEIC, HEIF and AVIF. The other files go by the extension (`Route::for_path`).
  libjpeg-turbo decodes JPEG, and the `image` crate decodes the other rasters. jxl-oxide decodes
  JPEG XL. `sips` decodes camera RAW, PSD, PDF, SVG and the other ImageIO formats. The cache fits
  each picture into `MAX_DECODE_PX` (1200 px) in sRGB.
- The module stops a `sips` run after 10 s and kills the process (`SIPS_TIMEOUT`). A file with an
  extension that the module does not list tries `sips` once after a failed raster decode, because
  avatars and contact photos are `.img` files.
- Decodes run on the rayon pool of the module (`spawn_job`), at most `MAX_DECODES` at a time, and
  one per key. A draw ask ranks in the order of the screen and starts at once. A layout ask
  (`ImageCache::size_for`) ranks behind the draw asks, the newest first, and starts at the flush.
  The first draw starts 16 decodes.
- Each decode has a number, so a late decode never replaces a newer one. A decode that panics
  counts as failed (`decode_caught`), and the cache tries it again after 15 s. `decode_caught` must
  stay, because a panic in a rayon job ends the process. Avatars compare their file stamp each
  second (`AVATAR_STAMP_EVERY`), because adapters rewrite their file in place.
- Trade-offs (decision 2 of `docs/picture-refactor.md`): libheif and libjpeg-turbo decode untrusted
  files in the TUI process. `decode_caught` catches a Rust panic, but not a memory fault in C code.
  So a malformed file can end the TUI, and the daemon keeps running. The `image` crate reads 11
  formats, and each format adds parser code for untrusted input. libjpeg-turbo links statically,
  so a `brew upgrade jpeg-turbo` reaches schnattr only after a rebuild.

- Videos and animations. A video shows its first frame as its still, through ffmpeg. The decode
  starts only when the card of the video is on screen; until then it is a one-row card, and the
  box takes the height of the still after the decode. An SVG and a PDF show their `sips` still,
  and the gallery does not take them. A video, an animated GIF, WebP or APNG loops in its box: 12
  frames over a clip, or the frames of the animation at most 12 fps. The still shows until the
  terminal holds every frame. Only the boxes on screen loop, at most 4 at a time. A loop stops
  when its box leaves the screen or its pane loses the focus. The 100 ms tick moves the frames.
  The loop files stay in `~/.cache/schnattr/loops`, under the cap of the media cache, so
  a second visit starts the loop without ffmpeg. The motion of an iMessage Live Photo loops in
  place of its still. A TGS sticker (Lottie in gzip) is a picture after its first frame
  decoded, and it loops under the same rules, through the pure Rust renderer of tuilibr, also
  without ffmpeg. Its emoji stays as the text line above the picture. `sips` follows no external reference in a received SVG (checked on
  2026-11-19 against a local HTTP server, macOS 26), so received SVG files keep their picture.

### 5.7 Video, audio, files, links

- There is no inline video or audio. Each attachment that is not a picture shows as a card with its
  name, type and size. A card of audio with a known `duration_ms` shows `voice message 0:07`. Our
  own file under `<cache>/voice/` without a length shows `voice message`.
- `o` picks its opener in `actions::opening`. The first picture or video of the message that is
  available opens (a `local_path` that exists, or a `remote_ref` to download), else the first
  attachment, else the first link (`open`). A missing file downloads first.
- An `[open]` entry for the mime type wins. For a message with pictures, it gets all pictures of
  the message.
- Else a picture or a video opens the gallery of the whole chat in the `gallery` command, with
  that item selected (`actions/gallery.rs`). `Request::ChatMedia` gives the cached pictures and
  videos of the chat over the full history (`Store::chat_media`, `model::MediaItem`). The TUI
  writes `<cache>/gallery/<fnv1a of the chat id>/` with links `00001.<ext>`, … in chat order,
  under a lock, through a temporary folder and a rename. The command gets the link of the opened
  item. The gallery downloads no other file.
- Every other file opens in Quick Look (`qlmanage -p`), and so do pictures without `gallery`.
  Quick Look gets all pictures of the message as one set. A video without `gallery` plays in
  `mpv --force-window` (`attachments::video_player`, else `open`), because `qlmanage -p` ends
  with an exception on a video on macOS 26 (2026-11-17).
- The gallery starts detached, as each opener does. So a terminal viewer such as phewr needs its own
  window (`open -na Ghostty.app --args -e …`). The daily housekeeping removes gallery folders older
  than 24 hours (`prune::GALLERY_AGE`).
- An `[open]` value is a command line. `actions::launch` splits it at whitespace (no quoting) and
  puts its words before the file. The child gets null stdin, stdout and stderr, so a player never
  reads the keys of the TUI or writes over its screen. It runs on after the TUI quits.
- Downloaded attachments carry the quarantine attribute. Pictures and documents open as before, and
  Gatekeeper examines an executable before it runs. iMessage files open from their copy in the media
  cache, never from `~/Library/Messages`.
- Telegram static stickers show as pictures. Animated stickers show as "<emoji> (sticker)".
- `y` copies the message text to the clipboard (`pbcopy`).
- `S` saves every attachment of the message to `~/Downloads` (`actions::save_attachments`,
  `Paths::downloads_dir`). A file on disk copies at once, and a missing file downloads first. The
  copy keeps the quarantine attribute and the name of the sender. A taken name gets ` 2`, ` 3`, …
  before the extension (`free_name`). The long text of a Signal message is the body and stays out.
  The status line counts the saved files and names the last error.
- `a` attaches files. It gives the terminal to an external picker (`attach_picker`, yazi by
  default):
  1. `a` only sets `app.composer.pending_picker`.
  2. The event loop runs `attach::run_pending`. Its `pick` (`tui::run_picker`) pauses the terminal
     reader thread. The thread polls, so it can stop without taking the keys of the picker.
  3. `run_picker` leaves raw mode, the alternate screen, mouse, paste and focus reporting. It runs
     the picker and restores all of it.
  4. The loop clears the screen and draws again.

  Without a picker, the user types a path, and Tab completes it.
- `m` records a voice message (`actions/record.rs`, `tui/voice.rs`):
  - An `ffmpeg` child reads the default microphone (`-f avfoundation -i :default`) in the
    background. It never takes the terminal. stdin and stdout are null, and stderr goes to a pipe
    for the reason of a failure.
  - WhatsApp and Telegram get Ogg Opus, mono, 48 kHz, 24 kbit/s. Signal, iMessage and Slack get AAC
    in M4A, mono, 44.1 kHz (`aac_at`).
  - The file is `<cache>/voice/<unix ms>.<ogg|m4a>`. The daily cap counts `voice/`, so a sent
    recording stays as the file of our own echo until the cap takes it.
  - A chat that cannot send refuses `m` (`actions::send::refusal`). Without ffmpeg on the PATH, `m`
    shows the install hint.
  - RECORD shows `● 0:07` in red in the mode block (`●7` below 60 columns), and the hint says
    `enter sends  esc cancels`.
  - Enter and the limit of 5 minutes (`voice::LIMIT`, also `-t 300`) send SIGINT. A thread then
    waits up to 5 s for the end of the file, and the mode shows `■ 0:07 stopping`. The thread sends
    the result back as `Msg::RecordingStopped`. ffmpeg exits with 255 after a SIGINT, and that
    counts as a whole file. The file goes out as `Request::SendFile` with `voice: true`.
  - The adapter side (`SendFile::voice`, `common::voice_send`) measures the duration (`ffprobe`)
    and the samples (`ffmpeg`, 8 kHz mono) at send time. So a retry gives the same values. A wrong
    container goes out as a plain file. Without `ffprobe` or `ffmpeg`, the voice message has no
    duration and no waveform (`warn` once per run).
  - Esc kills ffmpeg at once and deletes the file. A `Recording` that drops unsent and a quit do the
    same.
  - Every other key, the mouse, a paste and a notification click do nothing (`App::records`). The
    draft stays.
  - For a refused microphone (only the `AVFoundation` lines of stderr count), the TUI shows
    `macos::microphone_hint`. The TUI never opens System Settings.
- `v` on an open poll opens VOTE (`actions/vote.rs`) with our vote filled in. The user types option
  numbers (spaces or commas), and enter sends `Request::Vote`. An empty input takes our vote back.
  Digits are not quick picks, because a poll can have more than nine options. A wrong number, or
  several numbers on a single-choice poll, keeps the mode open and sends nothing. When a poll closes
  while VOTE is open, enter ends the mode.

### 5.8 Notifications

- The TUI sends the notifications (`tui/notify.rs`). While no TUI runs, there are none.
- If terminal-notifier is installed, `notifications = "auto"` (the default) uses it. Otherwise, it
  uses osascript. `"osascript"` always uses osascript. `"off"` shows none.
- A click on a terminal-notifier notification brings the terminal to the front (`-activate`) and
  runs `schnattr open <id>` (`-execute`).
- The daemon passes `Request::OpenChat` on to the TUIs as `Push::OpenChat` and stores nothing.
  `actions::open_chat` leaves the help, the finder, the search, the command line and a question.
  Then it opens the chat in normal mode, with the focus on the timeline. Only the user enters
  insert mode (the maintainer, 2026-11-20).
- Inside herdr, the TUI also focuses its herdr workspace and tab (`notify::show_this_tui`:
  `herdr workspace focus` and `herdr tab focus`, with the ids from the environment of the TUI).
  Without herdr, the TUI selects no terminal tab.
- macOS files osascript notifications under Script Editor, so a click opens Script Editor. A
  notification without a click target is not possible.
- `notification_preview = false` shows the sender only.
- Only a message from another person that is less than 60 s old sends a notification. Muted chats
  and the chat on screen get none. A message notifies only on its first push.

## 6. Per-network adapter notes (priority order)

`AGENTS.md`, section "Gotchas", has the traps of each network for code work. `README.md`, section
"Network limits", lists what each network cannot do.

### 6.1 Signal (presage, pure Rust, no sidecar)

- presage is a git dependency at a pinned rev (crates.io `presage` is an unrelated crate).
  presage brings libsignal-service unchanged. Its keep-alive is a `GET /v1/keepalive` request,
  and Signal-Server answers it with `200 OK`.
- `schnattr login signal` links schnattr as a secondary device through a QR code. A linked
  device gets no history from before the link.
- Signal unlinks a device after 45 days without a connection. The daemon starts only with the
  TUI. After a reboot or a logout, the device stays offline until the user starts the TUI.
- presage futures are not `Send`. The adapter runs on its own thread with a `LocalSet` and
  implements `Adapter` itself.
- The receive loop runs behind `reconnect_forever`. It catches the panics of presage on
  malformed content.
- The store trusts new identity keys (`OnNewIdentity::Trust`).
- Block is a message-request sync to the phone. Delete a chat is a `DeleteForMe` sync. Signal
  has no mute that schnattr can set.
- A sender can choose the timestamp of a message. The adapter clamps it to one day ahead, so
  that no chat sticks to the top of the list.
- A send to an unregistered recipient fails permanently.
- A contact without a stored profile name takes the profile key from one of three sources:
  - the contact sync
  - a message of the contact
  - the member list of a shared group

  The key gives the name and the picture.
- A live change of a group (title, picture, members) describes the group again at once. This
  includes a change that the phone made. Replayed history at start does not do this.
- The adapter caches group pictures for each version. It fetches a changed group picture at the
  next start or contact sync. Contact profile pictures stay as presage stored them.
- Since presage `aeaedf9`, a text with an https link fetches a preview from the Mac
  (`fetch_link_previews`: 10 s, 2 MB, no internal hosts). The host sees the IP. No opt-out exists.
- The presage store has sqlx migrations (`left_groups` since `aeaedf9`). So an older build refuses
  a store that a newer build opened (`docs/todo.md`, "Dependency updates").
- A group of the storage service can show up without messages.
- A voice note is an upload with `voice_note: Some(true)`, `audio/aac` and no file name
  (`send::with_duration`).
- The Signal apps cut a body at 2048 bytes and send the full text as an attachment of the type
  `text/x-signal-plain` (`model::is_long_text_mime`). The adapter fetches that attachment and
  uses its text as the body, for a message and for an edit (`convert::body_of`). The message then
  does not show it as a file. If the fetch fails, the cut body and the file stay, and the next
  import tries again. When a later import brings the full text, the merge drops the stored file
  (`merge_message`).
- Polls are Signal only (`MsgKind::Poll`, `Message::poll`). `Command::Vote` is one above our
  stored vote, and `Commands::vote` defaults to `CANNOT_VOTE` on the other networks. A vote with a
  lower `PollVote::count` than the stored vote changes nothing. A re-import keeps the stored votes.
- No signal-cli fallback exists. If presage breaks, pin the last rev that works. Patch it
  locally. Report the fix upstream.

### 6.2 iMessage (chat.db + AppleScript)

- schnattr reads `~/Library/Messages/chat.db` through sqlx, read-only and never `immutable=1`
  (that flag hides the WAL with the newest rows). It uses its own SQL over the message, chat,
  handle and attachment tables.
- `crabstep` decodes the `attributedBody` typedstream. schnattr does not use
  `imessage-database`, because its rusqlite cannot link next to the sqlx of presage.
- The adapter polls `chat.db` every 2 s for new rows. The poll also sees edits and unsends
  (`date_retracted`). Tapbacks become reactions. The read poll starts at least seven days back
  (`State::read_floor`).
- The chat list holds only chats with live messages. A deleted chat keeps a `chat` row while its
  messages sit in Recently Deleted. A chat goes only when its row is gone, when it is filtered or
  when it has rows in Recently Deleted. A chat whose messages expired ("Keep Messages") stays, and
  the import names it in its complete listing, so the sweep keeps it.
- Sends go through `osascript`. Direct chats send by participant, an SMS or RCS chat through the
  SMS account (`send::target_of`). iMessage groups send by chat id (the `guid` in `chat.db`).
  SMS/MMS and RCS groups are read-only (`send::can_send`). Nobody tested an RCS send yet. A send
  error names the participant only in its redacted form.
- AppleScript cannot react, edit, delete, reply, mark as read or block.
- schnattr hides chats that Messages files under Unknown Senders or Junk (`chat.is_filtered`).
- macOS stores Contacts pictures in the form of Core Data. A marker byte comes first: `0x01`
  and the JPEG, or `0x02` and the id of a file in `.AddressBook-v22_SUPPORT/_EXTERNAL_DATA/`.
  schnattr removes the marker and reads the external file. A picture that only iCloud holds is
  not available.
- The adapter needs Full Disk Access and, to send, the Automation permission for Messages.app.
  macOS gives both to the terminal app and the multiplexer that run schnattr, not to schnattr
  (`README.md`, section "Permissions").
- `schnattr doctor` makes sure that `chat.db` and Contacts are readable. It names the programs
  that need Full Disk Access and prints a hint for Automation.
- schnattr does not use the Private API (it needs SIP off) or a protocol re-implementation
  (rustpush, pypush).

### 6.3 WhatsApp (whatsapp-rust 0.7, behind opt-in gate)

- whatsapp-rust and `whatsapp-rust-sqlite-storage` have their default features off (one
  libsqlite3-sys for the whole crate).
- The account stays disabled until the config sets `acknowledge_unofficial = true`.
- The pairing runs in the daemon (`Command::Login`, QR codes as `Event::LoginCode`), because
  WhatsApp sends the history only once, to the first connection after the pairing.
- The history sync sets the read marker of each chat from `unreadCount` and `markedAsUnread`. It
  also gives our own messages the delivery state that the phone knew. `MarkChatAsReadUpdate`
  (app-state sync) moves the marker to the last read message. A chat that you mark unread on the
  phone does not become unread in schnattr, because markers only move forward.
- A `ReadSelf` or `PlayedSelf` receipt means that we read the message on another device. The
  adapter turns it into `Event::Read`.
- Groups address most members by LID. The adapter reports each LID and phone-number pair as
  `Event::MergeConversation`, and the store merges the two chats (`store/merge.rs`).
- Status posts (`status@broadcast`) are no chat. The adapter skips them.
- The adapter keeps push names in memory only. The daemon never replaces a stored chat title with
  a bare phone number (`common::is_phone_number`).
- Pictures come from `get_profile_picture`, one fetch every 2 s while connected. The adapter
  asks for a picture again after 7 days or on `PictureUpdate`. `pictures.json` keeps the index.
- Media from before the link is not available. The adapter does not ask the phone to upload an
  expired file again.
- A voice note is an `AudioMessage` with `ptt`, `media::VOICE_MIME`, the duration in seconds and a
  waveform of 64 bytes (`send::voice_options`).
- Mute uses `mute_chat` / `unmute_chat` (app state). Delete a chat uses `delete_chat`.
- Block reports the newest incoming message, blocks the contact or leaves the group, and deletes
  the chat.
- If whatsapp-rust falls behind, whatsmeow (Go) over a JSON-lines pipe is the fallback.

### 6.4 Telegram (grammers)

- The adapter uses grammers 0.11 (`grammers-client`, `grammers-session`, `grammers-crypto`).
- Login is by QR code only, plus the two-step verification password (SRP through
  `grammers-crypto`). Telegram does not send login codes to third-party apps.
- The user registers an app of their own at my.telegram.org. `schnattr login telegram` keeps
  `api_id` and `api_hash` in the Keychain. schnattr never ships a shared `api_id`.
- The session is a JSON file of our own (`telegram.json`), not the SQLite session of grammers.
- The import loads the newest 60 messages of each chat. A background backfill then pages to the
  first message of each chat, 100 messages every 1.5 s. It honours `FLOOD_WAIT`.
  `telegram-backfill.json` keeps the progress. The adapter downloads backfilled media only on
  request.
- Telegram reports reactions as a full list (`Event::Reactions`), not as single changes.
- If you are not the creator or an admin, broadcast channels are read-only.
- Static stickers (`.webp`) show as pictures. Animated and video stickers stay text.
- A live group message whose update carries no user (short updates of basic groups) takes a
  name that schnattr saw before. Otherwise, the sender is "Telegram user". Only a message
  without a sender id (a channel post) takes the chat title.
- A voice note is a document with only `DocumentAttributeAudio` (`send::voice_media`).
- Mute uses `account.updateNotifySettings`. Delete a chat deletes the history.
- The read state is shared: a read in schnattr marks the chat as read on Telegram, also with
  `read_receipts = "never"`.
- tdlib-rs is the fallback.

### 6.5 Slack (own Web API client)

`docs/slack.md` has the design and each API call.

- schnattr uses an own Slack app in each workspace, with the 21 user-token scopes of
  `slack::login::USER_SCOPES` (`docs/slack.md`, section 2.3). Socket Mode (app-level `xapp` token)
  delivers the events. Files download from `files.slack.com` with the user token.
- A self-built app that is not distributed counts as internal. So the rate clamp for apps outside
  the Marketplace (1 request a minute on history) does not apply.
- A guest cannot install or authorize apps. A workspace with "Require approved apps" needs an
  admin to approve the app once. Each workspace has its own app.
- schnattr does not build the browser-session token route (`xoxc` and a `d` cookie). The user is a
  member of every workspace. The route breaks the App Developer Policy ("unpublished APIs",
  "circumventing access controls").
- The API Terms restrict distribution, bulk export and persistent copies for apps that are
  offered to third parties. A client for one user is exempt.
- The client is a thin Web API client on `reqwest`, plus Socket Mode on `reqwest-websocket`.
  There is no Slack SDK.
- Each workspace has one account: `[accounts.slack.<workspace>]` is the account
  `slack.<workspace>`.
- `schnattr login slack.<workspace>` prints the app manifest. The user installs the app and
  pastes the user token and the app token. The Keychain keeps both (`user_token`, `app_token`).
- schnattr lists each conversation that we are a member of, and each person as a direct chat.
  The remote of a direct chat is the user id of the person, not its channel. schnattr lists
  closed DMs, and their history imports.
- schnattr hides archived channels. A channel that archives live leaves the list. If it unarchives,
  it comes back.
- An event of a public channel that we are not a member of announces no chat.
- A Slack Connect user from another workspace gets no DM chat. Home workspaces on Enterprise
  Grid are a known limit.
- Threads show in the channel timeline as replies to their root message.
- A background backfill pages each conversation to its first message.
- Slack has no read receipts, no block (schnattr hides the chat) and no mute. A periodic read
  poll (`read_state.rs`, every 60 s) brings reads from other Slack apps.

## 7. Offline-first sending

A send does not wait for the network. The design follows the phone apps: an outbox.

- The `outbox` table in the store holds these columns:
  - the local id and the conversation
  - the body or file, and `reply_to`
  - the creation time
  - the attempts, the last error and the state
- `SendText` and `SendFile` write the outbox row. They also emit an optimistic message with
  the delivery state `Pending` (local id `<account>:local:<n>`), so the timeline shows it at once.
- One worker for each account drains the outbox. When the adapter reports `Connected`, the
  worker runs. It also runs every 15 s. After an error, it waits with backoff (10 s up to 5 min).
- On success, the worker replaces the optimistic message with the real one and marks the outbox
  row done.
- A send times out after 180 s. After 30 attempts, the worker gives up.
- A permanent error (unknown chat, read-only group, adapter not linked) marks the message
  `Failed`. The `s` key (`Request::Retry`) sends it again.
- `:delete` on a pending or failed message (`Ask::DeleteUnsent`, `Request::Delete` with the local
  id) deletes the outbox row and the optimistic message in one write (`Store::outbox_cancel`).
  The network never gets the send. The worker claims each item before its attempt
  (`Store::outbox_claim`), so a delete after the due scan also stops the send. While an attempt
  runs, the delete fails with "the send runs now". The later items of the chat go out with the
  next pass.
- The worker recovers interrupted sends at start.
- The send key is the enqueue time of the row, the same on each retry. A network that lets the
  client name the message uses it, so a repeated send cannot arrive twice.
- iMessage hands the text to Messages.app, which has its own queue. The worker needs only a
  reachable Messages.app, not the network.
- When the Mac sleeps, macOS suspends the daemon. On wake, the adapters reconnect and the worker
  flushes the outbox.

## 8. Risks and mitigations

| Risk                                                        | Mitigation                                                                                           |
|-------------------------------------------------------------|------------------------------------------------------------------------------------------------------|
| A server-side change of Signal or WhatsApp breaks an adapter | The dependencies use git-pinned revs. The adapters are isolated, so one failure does not stop the daemon. If an adapter breaks, fix it. |
| WhatsApp account ban                                        | schnattr has an opt-in gate. Use a secondary number for tests.                                                   |
| A macOS release changes the `chat.db` schema or AppleScript | schnattr uses its own SQL. If the change breaks the adapter, fix it. Of the groups, schnattr sends only to iMessage groups. |
| Full Disk Access and Automation prompts                     | `schnattr doctor` reports the permissions, the readability of `chat.db` and the Automation of Messages.app. |
| Build complexity                                            | schnattr uses grammers instead of TDLib, its own tty query for the cell size, one libsqlite3-sys.    |
| Device slot exhaustion (WhatsApp 4, Signal 5)               | `schnattr logout` frees the slot.                                                                    |
| A large history import (busy iMessage groups)               | The import runs per conversation in the background. The UI is usable at once.                        |
| Upstream drift (no CI)                                      | Before a dependency update, run the upstream checks of `docs/todo.md` by hand.                       |

## 9. Sources

- herdr: https://github.com/herdrdev/herdr · https://herdr.dev/docs/keyboard/
- ratatui: https://github.com/ratatui/ratatui/releases
- Kitty graphics protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/
- Signal legal: https://signal.org/legal/ · libsignal: https://github.com/signalapp/libsignal · presage: https://github.com/whisperfish/presage · linked devices: https://support.signal.org/hc/en-us/articles/360007320551-Linked-Devices
- iMessage: imessage-exporter / imessage-database: https://github.com/ReagentX/imessage-exporter · Tahoe AppleScript fallback: https://github.com/BlueBubblesApp/bluebubbles-server/pull/832 · imessage-rs: https://github.com/dadrian/imessage-rs
- WhatsApp ToS: https://www.whatsapp.com/legal/terms-of-service · unofficial apps FAQ: https://faq.whatsapp.com/1217634902127718 · whatsapp-rust: https://github.com/oxidezap/whatsapp-rust · whatsmeow: https://github.com/tulir/whatsmeow
- Telegram API terms: https://core.telegram.org/api/terms · api_id: https://core.telegram.org/api/obtaining_api_id · grammers: https://codeberg.org/Lonami/grammers · tdlib-rs: https://github.com/FedericoBruzzone/tdlib-rs
- Slack: https://docs.slack.dev/apis/events-api/ · https://docs.slack.dev/apis/events-api/using-socket-mode/ · https://slack.com/help/articles/202518103-Understand-guest-roles-in-Slack · https://slack.com/help/articles/222386767-Manage-app-approval-for-your-workspace · https://docs.slack.dev/changelog/2025/05/29/rate-limit-changes-for-non-marketplace-apps/ · https://docs.slack.dev/developer-policy/ · https://slack.com/terms-of-service/api · https://docs.mau.fi/bridges/go/slack/authentication.html
- Discord (read on 2026-11-25): guidelines: https://discord.com/guidelines · self-bots: https://support.discord.com/hc/en-us/articles/115002192352 · OAuth2 scopes: https://docs.discord.com/developers/topics/oauth2 · Social SDK DMs: https://docs.discord.com/developers/discord-social-sdk/development-guides/sending-direct-messages · bans: https://github.com/ayn2op/discordo/issues/816 · https://github.com/diamondburned/dissent/issues/343 · https://github.com/uowuo/abaddon/issues/349 · user API: https://docs.discord.food · Rust reference client: https://github.com/chojs23/concord
- EU Software Directive 2009/24/EC: https://eur-lex.europa.eu/eli/dir/2009/24/oj

## 10. Status

One binary runs as the daemon and as the TUI. The table in the section "Goal and scope" shows
the state of each network. There is no release and no package, and none is planned before Q1
2027. The user builds schnattr from the git repository.

Daemon:

- A supervisor for each account restarts a stopped adapter with backoff. If a core task panics,
  a watchdog stops the daemon.
- The SQLite store keeps the full history. It also holds the FTS5 search, the read markers, the
  outbox, the drafts, the blocks, the delete markers and our own network ids.
- The daily backup uses the wall clock, also on a laptop that sleeps.
- Sends are offline-first. Read receipts stay owed until the adapter reports success.
- The chat actions are react, edit, delete a message, vote on a Signal poll, block, unblock, delete
  a chat, mute on the network, local pins.
- The daemon files our own content under `ME` on each network. WhatsApp LID chats merge into
  the phone-number chat.
- Clients get `ipc::Push` values and a `Resync` on lag. The TUI replaces a daemon from an
  older build, by request and then by SIGTERM. All files on disk are owner-only (umask
  0077). The daemon refuses a logout, a stop and a file send from a program that is not
  schnattr.

TUI:

- The chat list, the chat header and the network tabs in the status bar.
- The timeline with Kitty pictures and attachment cards.
- The status bar and the omnibox (the composer).
- Scoped search (`/`), the chat finder (`f`), the command line (`:`), drafts, the attach picker,
  macOS notifications, the help overlay and mouse support.
- Headless render tests at many terminal sizes, with insta snapshots.

Names come from Signal contacts and profiles, macOS Contacts, WhatsApp push names, Telegram and
Slack. The CLI has `login`, `logout`, `doctor`, `daemon`, `blocked`, `unblock` and `open`.

Per network:

| Network  | Status                                                      |
|----------|-------------------------------------------------------------|
| Signal   | In daily use.                                               |
| iMessage | In daily use. Groups send by chat id.                       |
| WhatsApp | Linked, in testing. A live check of read sync is open.      |
| Telegram | In daily use.                                               |
| Slack    | Live on a real workspace.                                   |
