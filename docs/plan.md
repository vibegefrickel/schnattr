# schnattr - Design Plan

The direction is a simple local tool. The stack mirrors herdr.
This plan is not legal advice. The section "Legal feasibility per network" is a reading of vendor
terms, licences and enforcement history.

## 1. Goal and scope

`schnattr` is a terminal chat client for macOS. It shows the direct chats and group chats of
several networks in one list, with pictures in the timeline (Kitty graphics protocol). It is for
one user with personal accounts on one Mac. The release is a universal macOS binary under
AGPL-3.0-only. The maintainer builds and publishes it from their own Mac. There is no CI.

AGPL-3.0-only is the licence of presage and libsignal-service-rs, which schnattr links in
process. Each release ships with its source (the tag on Codeberg).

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
- Matrix, Discord, Beeper.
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
| TUI and Kitty images | ratatui 0.30 and ratatui-image 11                                      | ink 7 and ink-picture (needs sharp), OpenTUI (Bun only)                | libvaxis (good native Kitty support)       |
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
| Time             | time 0.3 (`formatting`)                                           | same                                         |
| Images           | none (child PTY output passes through)                            | ratatui-image 11, kitty backend only         |
| Storage          | none                                                              | sqlx and SQLite, Keychain through `security` |
| Protocols        | none                                                              | presage, `crabstep`, whatsapp-rust, grammers, reqwest |

ratatui-image, sqlx and the protocol crates are the only additions to the set of herdr.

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
  message again. So the TUI only upserts messages.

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

- The transport is an `interprocess` local socket at `~/Library/Application Support/schnattr/sock`.
  Frames are postcard with a u32 length prefix. All files are owner-only. The daemon refuses a
  logout, a shutdown and a file send from a peer that is not the schnattr binary (`ipc::peer`).
  Every other request is open to each process of the user.
- `ipc::Request` and `ipc::Response` are in `src/ipc/mod.rs`. The answer to `Hello` carries
  the build id, the only compatibility gate, and a reserved `protocol` field.
- After `Request::Subscribe`, the daemon pushes `ipc::Pushed` values: `Account(AccountPush)` or
  `Resync`. Clients never see an adapter `Event`.

Event flow:

1. Each adapter sends its `Event`s into one channel.
2. The dispatcher (`daemon/events.rs`) writes them to the store.
3. The dispatcher turns the stored result into `ipc::Push` values for the clients.
4. Conversation rows follow 200 ms after messages and reads (debounced). They carry the unread
   count and the order, which only the store computes.

Store (`~/Library/Application Support/schnattr/schnattr.db`, sqlx and SQLite in WAL mode):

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

- The media cache is `~/Library/Caches/schnattr/media/<account>/`. `common::media_path` names
  attachments. `common::avatar_path` names pictures under `avatars/`.
- The housekeeping holds the cache to `media_cache_mb` and removes the oldest files first. An
  attachment that lost its file becomes pointer-only, and the TUI downloads it again.
- iMessage attachments stay under `~/Library/Messages/Attachments`. schnattr opens a copy in the
  media cache, never the original.
- The adapter state of each account is under
  `~/Library/Application Support/schnattr/accounts/<account>/`. It holds the presage store, the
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

`README.md`, sections "Keys" and "How schnattr behaves", describes the TUI for users.
`AGENTS.md`, section "TUI", has the rules for TUI code. This section gives the design.

### 5.1 Network tabs

- The tabs are the first group of the status bar. The chat list starts on the first row, in
  the left column. `ctrl+b` hides the list. The chat and the composer then take the width.
- The first tab is All (a globe). Then one tab follows for each network, in the order of the
  config file.
- A tab only filters the chat list (`App::tab`). The daemon knows nothing about tabs. The TUI does
  not save the tab state.
- Each tab remembers its selected chat (`App::tab_selection`).
- The color of a tab shows the connection state of its network. All is always green. The
  current tab is bold on the dark gray ground of a selected row.
- Each chat in the list has two rows on every tab. Its picture (or a generated stand-in) is at
  the left. The first row has the name and the unread count, bold while unread or selected.
  The second row has the network and the age of its newest activity in words. The markers for draft, pin and
  mute are at its right edge. The chat header starts with the same two
  rows and lists the members of a group over two rows. The list takes three tenths of the
  width, at least 36 columns and at most half. The finder keeps one row per chat. The
  timeline marks each day of the last week with a rule, and each hour in a busy chat.

The right column has three parts:

1. The chat header: the picture, the name, the second row of the list, the state and the
   members of a group.
2. The timeline: our own messages are on the right. One empty row stays between the last
   message and the status bar, and one under the chat list.
3. The status bar, directly under the chat and the list, over the full width.

The bottom of the screen follows vim. The status bar has the mode block at its left edge and the
tabs after it. The hint of the mode is in the middle. The chat, the unread total and the date
and time are at the right. The bell and the daemon link are at its right edge. The bar has no
dividers: two spaces set the parts apart. Under it, the omnibox holds every input: the draft,
which grows with its text, and the input of `:`, `/` and `f`. While the user types nothing, the
omnibox holds the status text (`StatusLine`).

The parts share one line instead of boxes: the divider between the list and the chat. There
is no outer frame and no top row. The TUI dims the pane without the focus.

### 5.2 Keymap (modal, no prefix key)

schnattr runs inside herdr, so it uses no prefix key. herdr owns `meh+h` and `meh+l`, so `H` and
`L` switch the tabs. The keys are modal, in the style of vim. The focus is the chat list, the
timeline or the composer.

The user types the search (`/`), the find (`f`) and the command line (`:`) in the omnibox. `?` shows
the help overlay with all keys. `:help` shows the commands. `README.md`, section "Keys", explains
them.

| Focus             | Keys                                                                      |
|-------------------|---------------------------------------------------------------------------|
| List and timeline | `q` quit, `?` help, `/` search, `f` find, `u` next unread, `H` / `L` tabs, `ctrl+b` hide the list, `:` command line |
| Chat list         | `j` / `k`, `g` / `G` move, enter / `l` / Tab open, `i` write, esc dismiss the status text |
| Timeline          | `j` / `k`, `ctrl+d` / `ctrl+u`, `g` / `G` move, `i` write, `r` reply, `x` react, `e` edit, `a` attach, `o` / enter open, `y` copy the text, `s` send again, `h` / esc back |
| Composer          | enter send, `shift+enter` or `alt+enter` new line, `ctrl+w` delete a word, `ctrl+u` clear, esc leave |

The commands are `:delete`, `:block`, `:mute`, `:notify`, `:pin`, `:read-all`, `:reload`,
`:logout` and `:help`. A command that needs a decision asks `y/n`. The answer `!` skips the question.

The mouse selects tabs, chats, messages and search results. The wheel scrolls under the pointer
(`keys::handle_mouse`).

### 5.3 Images

- `ratatui-image` has its default features off (no chafa). At start, the TUI queries the
  terminal (`Picker::from_query_stdio`), and the answer selects the protocol: Kitty, sixel or
  iTerm2. If the query fails, the TUI draws pictures with half blocks.
- The maintainer tests only the Kitty graphics protocol in Ghostty. The code does not pin Kitty.
- If a picture is not fully on screen, the TUI does not show it, because Kitty cannot clip. The
  TUI limits the height of a picture, so a message always fits the viewport.
- Decoding (`tui/images/decode.rs`) applies the EXIF orientation. HEIC goes through QuickLook
  (`qlmanage`), with `sips` as the fallback.
- Decodes run in the background. Each decode has a number, so a late decode never replaces a
  newer one.

### 5.4 Video, audio, files, links

- There is no inline video or audio. Each attachment that is not a picture shows as a card with
  its name, type and size.
- `o` downloads missing files first. Then it opens all pictures of the message together: several
  pictures with the `gallery` command when the config names one, else with the `[open]` opener
  for their mime type. Without an opener, pictures and PDFs show in Quick Look, and the rest goes
  to `open`. If the message has no pictures, `o` opens the first other attachment or link.
- iMessage files open from their copy in the media cache.
- Telegram static stickers show as pictures. Animated stickers show as "<emoji> (sticker)".
- `y` copies the message text to the clipboard (`pbcopy`).
- `a` attaches files. It gives the terminal to an external picker (`attach_picker`, yazi by
  default). Without a picker, the user types a path, and Tab completes it.

### 5.5 Notifications

- The TUI sends the notifications (`tui/notify.rs`). While no TUI runs, there are none.
- If terminal-notifier is installed, `notifications = "auto"` (the default) uses it. Otherwise,
  it uses osascript. `"osascript"` always uses osascript. `"off"` shows none.
- A click on a terminal-notifier notification brings the terminal to the front (`-activate`)
  and runs `schnattr open <id>` (`-execute`).
- The daemon passes `Request::OpenChat` on to the TUIs as `Push::OpenChat`, and the TUI opens
  the chat.
- Inside herdr, the TUI also focuses its herdr workspace and tab (`herdr workspace focus`,
  `herdr tab focus`).
- macOS files osascript notifications under Script Editor, so a click opens Script Editor. A
  notification without a click target is not possible.
- `notification_preview = false` shows the sender only.
- Only a message from another person that is less than 60 s old sends a notification. Muted
  chats and the chat on screen get none.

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
- No signal-cli fallback exists. If presage breaks, pin the last rev that works. Patch it
  locally. Report the fix upstream.

### 6.2 iMessage (chat.db + AppleScript)

- schnattr reads `~/Library/Messages/chat.db` through sqlx, read-only and never `immutable=1`
  (that flag hides the WAL with the newest rows). It uses its own SQL over the message, chat,
  handle and attachment tables.
- `crabstep` decodes the `attributedBody` typedstream. schnattr does not use
  `imessage-database`, because its rusqlite cannot link next to the sqlx of presage.
- The adapter polls `chat.db` every 2 s for new rows. The poll also sees edits and unsends
  (`date_retracted`). Tapbacks become reactions.
- The chat list holds only chats with live messages. A deleted chat keeps a `chat` row while its
  messages sit in Recently Deleted.
- Sends go through `osascript`. Direct chats send by participant. iMessage groups send by chat
  id (the `guid` in `chat.db`). SMS/MMS groups are read-only (`send::can_send`).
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
- Mute uses `account.updateNotifySettings`. Delete a chat deletes the history.
- The read state is shared: a read in schnattr marks the chat as read on Telegram, also with
  `read_receipts = "never"`.
- tdlib-rs is the fallback.

### 6.5 Slack (own Web API client)

`docs/slack.md` has the design and each API call.

- schnattr uses an own Slack app in each workspace, with user-token scopes
  (`channels:history groups:history im:history mpim:history channels:read groups:read im:read
  mpim:read users:read chat:write files:read files:write`). Socket Mode (app-level `xapp` token)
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
| Build complexity                                            | schnattr uses grammers instead of TDLib, ratatui-image with the kitty backend only, one libsqlite3-sys.            |
| Device slot exhaustion (WhatsApp 4, Signal 5)               | `schnattr logout` frees the slot.                                                                    |
| A large history import (busy iMessage groups)               | The import runs per conversation in the background. The UI is usable at once.                        |
| Upstream drift (no CI)                                      | Before each release, run the upstream checks of `docs/todo.md` by hand.                              |

## 9. Sources

- herdr: https://github.com/herdrdev/herdr · https://herdr.dev/docs/keyboard/
- ratatui: https://github.com/ratatui/ratatui/releases · ratatui-image: https://github.com/ratatui/ratatui-image
- Kitty graphics protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/
- Signal legal: https://signal.org/legal/ · libsignal: https://github.com/signalapp/libsignal · presage: https://github.com/whisperfish/presage · linked devices: https://support.signal.org/hc/en-us/articles/360007320551-Linked-Devices
- iMessage: imessage-exporter / imessage-database: https://github.com/ReagentX/imessage-exporter · Tahoe AppleScript fallback: https://github.com/BlueBubblesApp/bluebubbles-server/pull/832 · imessage-rs: https://github.com/dadrian/imessage-rs
- WhatsApp ToS: https://www.whatsapp.com/legal/terms-of-service · unofficial apps FAQ: https://faq.whatsapp.com/1217634902127718 · whatsapp-rust: https://github.com/oxidezap/whatsapp-rust · whatsmeow: https://github.com/tulir/whatsmeow
- Telegram API terms: https://core.telegram.org/api/terms · api_id: https://core.telegram.org/api/obtaining_api_id · grammers: https://codeberg.org/Lonami/grammers · tdlib-rs: https://github.com/FedericoBruzzone/tdlib-rs
- Slack: https://docs.slack.dev/apis/events-api/ · https://docs.slack.dev/apis/events-api/using-socket-mode/ · https://slack.com/help/articles/202518103-Understand-guest-roles-in-Slack · https://slack.com/help/articles/222386767-Manage-app-approval-for-your-workspace · https://docs.slack.dev/changelog/2025/05/29/rate-limit-changes-for-non-marketplace-apps/ · https://docs.slack.dev/developer-policy/ · https://slack.com/terms-of-service/api · https://docs.mau.fi/bridges/go/slack/authentication.html
- EU Software Directive 2009/24/EC: https://eur-lex.europa.eu/eli/dir/2009/24/oj

## 10. Status

One binary runs as the daemon and as the TUI. The table in the section "Goal and scope" shows
the state of each network. No version is published. The maintainer postponed the release of 0.1.0 to
Q1 2027 at the earliest. `docs/todo.md` lists the steps for 0.1.0.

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
