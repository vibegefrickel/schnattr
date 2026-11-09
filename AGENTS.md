# AGENTS.md

This file is the entry point for each person and coding agent that works on schnattr. Read it first.
Then read the status section of `docs/plan.md` and `docs/todo.md` (open work).

## What this is

schnattr is a private, local-only terminal chat client for macOS, written in Rust. One binary runs
in two roles:

- The **daemon** is always on while a TUI ran it. It owns the network connections and the SQLite
  store. If the watchdog stops it, it stays stopped until the next TUI start.
- The **TUI** is a thin client of the daemon over a unix socket.

Signal, iMessage and Telegram are in daily use. WhatsApp is linked and in testing. Slack is live on
a real workspace. MS Teams is out of scope. The stack follows herdr: ratatui 0.30, crossterm 0.29,
tokio, serde/toml, clap, tracing, interprocess and postcard. schnattr adds ratatui-image, sqlx and
the protocol crates. User-facing text says "chat", and code says "conversation".

schnattr is not published. The maintainer is the only user, on one Mac, and tests schnattr until the
end of 2026. Version 0.1.0 will be the first release, in Q1 2027 at the earliest. Until then, the
Codeberg repository holds only the source. The dotfiles install clones it and runs `just install`.
Write the first-run, permission and error texts for other people. They will read these texts after
the release.

## Build, test, run

```sh
just                 # = just check: fmt --check, clippy -D warnings, nextest, rustdoc, cargo deny
just fix             # clippy --fix + cargo fmt
just test [FILTER]   # cargo nextest (falls back to cargo test)
just snapshots       # re-render and accept the insta snapshots after an intended UI change
just build           # cargo build --release (needs protoc: brew install protobuf)
just run             # build, then the TUI; it starts the daemon or replaces a stale one
just install         # build, then copy to ~/.local/bin (PREFIX); `just uninstall` removes it
just hooks           # install the pre-commit hook (fmt + clippy); `git commit -n` skips it once
just fmt | lint | doc | deny | outdated | coverage | doctor | daemon-stop | log   # `just --list`
just dist            # universal macOS binary in dist/ (both targets, lipo, ad-hoc codesign, sha256)
just render          # dist + the filled formula and install.sh in dist/, publishes nothing
just release         # check + tag + Codeberg release + tap + pages (maintainer only, see below)
just frame-sync [TARGET]   # copy src/tui/frame/ to TARGET (../youtr), write SOURCE, fmt + clippy
just frame-check [TARGET]  # fail when the copy in TARGET drifted from the master copy
```

`frame-sync` refuses when the copy has edits of its own. `FRAME_SYNC_FORCE=1` drops them, and
`FRAME_SYNC_SKIP_CARGO=1` skips the cargo steps.

Plain cargo works too. Homebrew's rustup is keg-only, so run
`export PATH="/opt/homebrew/opt/rustup/bin:$PATH"` first. The justfile does this itself.
`rust-toolchain.toml` follows the current stable (edition 2024). A new stable can bring clippy lints
that fail `just check` on an unchanged tree. Then run `just fix` and read the rest. The lint set is
in `Cargo.toml` (`[lints]`: clippy `pedantic` plus some restriction lints) and `clippy.toml`. The
other tool files are `rustfmt.toml`, `deny.toml`, `rust-analyzer.toml` and `.editorconfig`.

- Log at run time: `~/Library/Application Support/schnattr/daemon.log`, mode 0600, for the daemon
  and each TUI. At 10 MB, it moves to `daemon.log.1` (`log_file.rs`). Without `RUST_LOG`, the filter
  is `cli::DEFAULT_FILTER`. A TUI does not pass its `RUST_LOG` to a daemon that it starts. When the
  TUI cannot open the log, it runs without one and says so.
- Config: `~/.config/schnattr/config.toml`. Data: `~/Library/Application Support/schnattr/` (store,
  socket, `accounts/<account>/`). Media: `~/Library/Caches/schnattr/media/<account>/`.

### Release (maintainer only)

CAUTION: Do not run `just release` unless the maintainer asks for it. It publishes to Codeberg.

The maintainer postponed the release to Q1 2027 at the earliest. Until then, there is no Codeberg
release, no Homebrew tap, no curl installer and no Codeberg Pages site. Do not prepare or change
release steps unless the maintainer asks for it. Keep the recipes and `packaging/` as they are. The
release will be a universal macOS binary under AGPL-3.0-only, without CI. It needs the Codeberg
repositories `schnattr`, `homebrew-tap` and `pages` of `webgefrickel`, and `CODEBERG_TOKEN`. It also
needs `schnattr.webgefrickel.de` on Codeberg Pages and clones of `homebrew-tap` and `pages` next to
this repository. The justfile comments describe the steps. `docs/todo.md` lists the steps before
each release.

## Rules

### Daemon and clients

- **The daemon is the single source of truth.** The TUI shows what the daemon pushes and sends
  requests back. The TUI never computes unread counts, delivery state or read markers.
- **Clients never see an adapter `Event`.** The daemon turns what it stores into `ipc::Push`.
- **Account order is the `config.toml` order**, from end to end. `Config::accounts` and the account
  list of the daemon are `IndexMap`s (toml `preserve_order`). Never sort accounts by id.
- **Full history, always.** There is no import window and no pruning. Adapters import all that the
  network gives. Only the media cache has a size limit (`media_cache_mb`).
- **Do not add compatibility shims or migrations.** There is no older release. Delete a removed
  setting, so an unknown key fails to parse. The one exception is a step in `schema::migrate` (see
  "Store schema"), so the store of the maintainer survives a rebuild.
- **The daemon sanitizes network text once** (`sanitize_event`, in `dispatch` before the delete
  guard parks a row). It strips control characters except `\n` and `\t`, and the bidi overrides
  U+202D and U+202E. Balanced embeddings (U+202A, U+202B with U+202C) and isolates (U+2066 to U+2068
  with U+2069) stay for Arabic and Hebrew. An unbalanced opener or closer goes. Ids stay as the
  network sends them. The log gets adapter `Event::Log` lines only through `events::redact_ids`.
- **Edits and deletes keep the author** (`merge::merge_message`). A tombstone keeps the stored
  sender, sender id and `from_me`. An edit applies only from the same side and the same sender
  (`merge::same_author`). A refused edit logs at `info` on WhatsApp (a LID and a phone number can
  name one person), else at `debug`. A message without an edit mark never undoes a stored edit, so
  the Signal import walks each thread oldest first. A re-emit keeps the stored attachments (except
  `merge::is_demoted`) and their measurements (`merge::keep_measurements`).
- **One listing cannot delete history, and the network cannot delete what the user keeps**
  (`Store::delete_unlisted`). `conversations.unlisted` is 0 (listed), 1 (missed once) or 2 (gone),
  and `unlisted_since` holds the `SystemTime` of the first miss.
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
- **A receipt can come before its message**, because the send echo arrives after the network call
  returns. `on_receipt` keeps it in `Daemon::early_receipts` (the best `Delivery` per id, 1 000 at
  most, `EARLY_RECEIPTS`), and `on_message` applies it before the merge.
- **Send order:** `outbox_due` holds back each item of a chat while an older one waits for its
  backoff. `outbox_finish` deletes the outbox row and the optimistic message in one transaction.
- **An empty member list keeps the stored names** (`Store::write_conversation`). If an adapter did
  not read the members of a group in this run, it sends an empty list.

### Adapters

- **Adapters talk only through channels.** They receive `Command`s and emit `Event`s
  (`src/adapter.rs`). No other part of the crate imports a protocol crate.
- **The supervisor answers a command that it cannot forward** with `supervisor::BUSY` or
  `supervisor::NOT_RUNNING`. Both are transient, so the outbox retries.
- **`start` returns a channel.** When the adapter stops, the channel resolves, and the daemon
  restarts the adapter with backoff. So an adapter returns `Err` to say "open me again", not an
  endless loop.
- **The command loop is shared.** Adapters on the shared runtime implement `common::Run`. Only
  Signal implements `Adapter` itself, on its own thread. Implement `common::Commands` for
  `common::run_commands`. No adapter matches on `Command` itself. Implement `logout` where the
  network can revoke a device or token (Signal `unlink_self`, Telegram `sign_out`, WhatsApp
  `logout`, Slack `auth.revoke`).
- **Transfers answer later** through `common::Reply::Later`. Signal futures are `!Send`, so Signal
  uses `signal::Handler::later`. Signal and Telegram refuse a second download of one attachment
  while the first runs (`STILL_DOWNLOADING`).
- **Voice sends** (`SendFile::voice`): `common::voice_send` measures the duration (`ffprobe`) and
  the samples (`ffmpeg`, 8 kHz mono) at send time, so a retry gives the same values. A wrong
  container goes out as a plain file. Without `ffprobe` or `ffmpeg`, the voice message has no
  duration and no waveform (`warn` once per run).
- **Sends carry a key** (`SendText::key`, `SendFile::key`), the enqueue time of the outbox row. If
  the network lets the client name a message, the key names it (Signal sent timestamp, WhatsApp
  stanza id, Telegram `random_id` from `telegram::send::random_id_of`). Then a repeated send arrives
  once. Slack and iMessage have no client id, so a send there can arrive twice.
- **`Connected` means serving.** Emit `ConnState::Connected` only after `run_commands` serves.
  Signal and iMessage import first. An earlier `Connected` gives sends to a loop that cannot run.
- **A send error is transient unless the adapter marks it.** Wrap errors that a retry cannot fix
  (bad input, unsupported, not linked) in `adapter::permanent(..)`. Do not match on error text.
- **Our own content is `Author::Me`, on each network and each path.** Build messages and reactions
  from `Author::of(from_me, name, id)`. Each adapter also emits `Event::Identity { ids }` with its
  own network ids, and the daemon files content from them under `ME`. iMessage uses a flag only.
- **Reactions:** Slack allows more than one per sender, the others one
  (`Network::one_reaction_per_sender`). Emoji stay as the network spells them (Telegram `❤` without
  U+FE0F). The TUI compares them through `format::emoji_style`.
- **Polls are Signal only** (`MsgKind::Poll`, `Message::poll`). A vote with a lower
  `PollVote::count` than the stored vote changes nothing. `Command::Vote` is one above our stored
  vote, and `Commands::vote` defaults to `CANNOT_VOTE`. A re-import keeps the stored votes.
- **Note to self and Saved Messages are out of scope.** Each adapter ignores them.

The shared code is in `src/adapters/common/`, re-exported as an explicit list (`common::x`). Items
without a user outside `common/` stay private. Name a cached file only through `media_path`,
`save_attachment` or `avatar_path` (`extension_for` turns `media::DENIED_EXTENSIONS` into `bin`).
Write into the media cache only through a temporary file and a rename (`PartFile`), and write state
files through `write_private`. Downloaded attachments get `quarantine` before the rename. Profile
pictures and avatars do not. Build rows with the constructors (`Message::new`, `Message::own`,
`Message::tombstone`, `Reaction::new`, `Attachment::new`, `Conversation::new`,
`Event::own_reaction`, `Event::own_tombstone`), never with struct literals. Adapter tests use the
helpers in `src/adapter.rs` (`start_and_shutdown`).

### Chat actions

- **Block and unblock.** `Command::Block` reports, blocks and deletes where the network can (Signal:
  a message-request sync, no delete), and the daemon forgets the chat. `Command::Unblock` lifts the
  block on the network, then the daemon removes the stored block (`schnattr unblock <id>`).
- **Delete a chat** (`:delete`, `Request::DeleteConversation`, `daemon/deleted.rs`). Only a network
  with `Network::can_delete_chats` deletes. iMessage and Slack get `model::CANNOT_DELETE_CHATS`. A
  delete reports nothing. It is local first:
  1. `Store::forget_conversation` forgets the rows under a marker (`deleted_chats`).
  2. `Command::DeleteConversation` deletes the chat for us on the network.
  3. `dispatch` ignores messages and reads up to the marker, and tombstones and edits of messages
     that it no longer holds (`past_delete`). It parks new announcements in memory, and a newer
     message brings the chat back under its parked row.
  4. A merge (`MergeConversation`) gives `into` the later marker of the two chats
     (`merge_conversation`, `Daemon::carry_delete`). `from` keeps its own marker.

  CAUTION: Write the `deleted` and `blocked` sets only before the guards of `dispatch`. `dispatch`
  holds the guards through `apply`, so a later write deadlocks the tokio `RwLock`.
- **Mute is the network's.** The stored flag changes only after the adapter answers `Ok` to
  `Command::SetMuted`. Signal, Slack and iMessage answer `common::CANNOT_MUTE`. Changes on the phone
  arrive as `Event::Muted`. In an import, a `None` in `Conversation::network_muted` keeps the mute.
- **Pins are local.** They change only through `Request::SetPinned`.
- **Read receipts stay owed until the adapter answers `Command::MarkRead`.** The owed range is
  (`read_markers.receipted_upto`, `owed_upto`]. Only a read in schnattr moves `owed_upto`, never
  reads on other devices, our own messages or mark-all-read. After a connection or a start, the
  outbox worker sends the owed ranges again (`daemon/receipts.rs`). Networks mark read only up to
  the newest read message, never the full chat.
- **The draft is the one row field that the TUI sets itself** (`Conversation::draft`,
  `Request::SetDraft`).
- **A refused send gives its text and its reply target back to the composer**
  (`actions::restore_unsent`), unless the user typed since or left the chat.
- **The TUI sends one `MarkRead` per push batch** (`events::after_pushes`). A chat that the network
  no longer lists refuses a send and `a` before the request (`actions::send::refusal`).

### TUI

Read `docs/plan.md`, section 5, for the look and the behavior of the TUI. Keep these rules:

- **Every daemon call goes through `tasks::request`.** `tasks::request_or_report` turns it into a
  `Msg` or a status line.
- **The user types every input in the omnibox** (`ui/composer.rs`). `App::mode()` derives the one
  `app::Mode`, and the drawing code picks the input, the hint and the mode block only from it. The
  widgets draw no frames. Only the help overlay is a box.
- **Change `App::convs` only through `App::update_convs`.** It sorts and keeps the selection by id.
- **The frame (`tui/frame/`) knows no app type.** `ui/` fills its view structs and stores the
  returned rectangles in `App::hits`. Change the frame only as the master copy
  (`docs/frame-refactor.md`).
- **Network tabs are a view only.** The daemon knows nothing about tabs. `App::tab` filters
  `App::sidebar_items()`, and `sidebar_sel` is an index into that filtered list. Use
  `App::selected_conv()`, never `app.convs[sidebar_sel]`.
- **`sidebar_items` hides Signal contacts without a message** (`app::list::is_empty_contact`). This
  is a view filter. The finder and an open chat show them, and the daemon keeps every row.
- **A command exists only where no usable key does the same.** Do not add a command that mirrors a
  key, or a key for a command. The rare and the dangerous actions are commands only (`command.rs`,
  pure). No key answers a question that is not on screen (`actions::drop_hidden_question`).
- **`:logout` deletes the Keychain items of the account** (`config::secret_names`). Tests that log
  out use an account without Keychain items.
- **Tests show no notification.** `events::on_message` records it in `Notified::shown`. The fixture
  sets the run to `auto` over a config that says off. Only `App::focus_on_open` allows
  `notify::show_this_tui`, so a `cargo test` inside herdr does not move the focus.
- **A search jump can detach the timeline** (`app.timeline.newest_reached == false`). The TUI then
  adds no live messages until it loads the newest page again. The loaded window stays limited.

### Code style

- **Functions stay small:** cognitive complexity 25, 150 lines, fewer than 7 arguments
  (`clippy.toml`). `tracing` macros count heavily, so a dispatcher is a thin `match` over methods
  (`daemon/events/`, `daemon/handler/`, the `run` of each adapter).
- **A new `Request` variant needs three entries:** an arm in `handler::handle_inner`, an arm in its
  group function, and an entry in the test `every_request_reaches_the_group_that_answers_it`. The
  compiler makes sure of the first one only.
- **Pure code motion stays pure.** A refactor does not change behavior. Features come separately.
- **Idiomatic, short Rust:** `let else`, `is_some_and`, iterators, small functions. Give each
  function a one-line doc comment that says why, not what.
- **Lints are in the manifest, not in attributes.** A local exception is
  `#[expect(lint, reason = "...")]`, never a bare `#[allow]`.
- **No `unwrap` or `expect` outside tests.** `unsafe` needs a `// SAFETY:` comment and an
  `expect(unsafe_code)`. Format with rustfmt. Code, comments and docs are in English.
- **No abbreviations.** An account has the name of its network (`signal`, `imessage`, `whatsapp`,
  `telegram`) as its id, config section and data directory. Never write `sig`, `wa` or `tg`.
- **No credentials in files that git tracks.** Secrets go to the macOS Keychain (`secrets.rs`).
- **Edit Rust mechanically with care.** Replace whole functions, or anchor on unique lines. Regular
  expressions over code that rustfmt wrapped failed many times.

## Layout

Each file starts with a `//!` comment that says what it holds.

```
src/cli/          clap types and dispatch, doctor/, login.rs, logout.rs
src/daemon/       mod.rs (the Daemon struct), startup.rs (run, serve), lock.rs (one daemon per
                  data directory), contacts.rs (the Contacts reload), shutdown.rs, supervisor.rs,
                  own.rs, merge.rs (re-keyed chats, re-emitted messages), outbox.rs,
                  receipts.rs, deleted.rs, logout.rs, prune.rs (cache cap, backups, old gallery
                  folders), watchdog.rs, events/ (Event -> store -> ipc::Push: dispatch,
                  sanitize, annotations, sweep), handler/ (Request -> Response, one arm per
                  group, ChatMedia in pages.rs), tests/
src/store/        mod.rs (open, backup), schema.rs, conversations.rs, messages.rs (FTS5, LIKE for
                  short tokens), read_markers.rs, drafts.rs, outbox.rs, merge.rs, tests/
src/ipc/          mod.rs (framing), client.rs (60 s, Logout 5 min), peer.rs, server.rs
src/tui/          mod.rs (run, event loop, run_picker), app/ (App, list, question, hits, unread),
                  frame/ (the shared screen frame: split, lines, entry, header, bar, help, text,
                  clock, Pictures, kitty (the picture engine), the master copy of the copy in
                  youtr), actions/ (what keys do, gallery.rs), ui/ (one file per widget,
                  pictures.rs, timeline/), images.rs (copies, corners, decode, stand_in),
                  keys.rs, events.rs, tasks.rs, start.rs, backend.rs, command.rs, find.rs,
                  drafts.rs, voice.rs, attach.rs, notify.rs, format.rs, compose.rs, tests/
src/adapter.rs    Adapter trait, Command, Event, AdapterContext, permanent, test helpers
src/adapters/     mod.rs (build per account), common/, sqlite_files.rs, contacts.rs, <network>/
src/model/        Network, ConvId, Conversation, Message and the shared test rows (fixtures.rs)
src/              main.rs, config.rs, paths.rs, log_file.rs, secrets.rs, macos.rs, prompt.rs
```

Where the network has the content, each network directory uses these names: `mod.rs`, `session.rs`,
`login.rs`, `ids.rs`, `names.rs`, `import.rs`, `updates.rs`, `convert.rs`, `media.rs`, `send.rs`,
`commands.rs`, `tests/`. There are no empty files and no files that only forward. A file that grows
too large becomes more files. A message id is `<account>:<remote>:<network id>`, a conversation id
is `<account>:<remote>`, and a Signal group remote is `g:<master key hex>`.

## Gotchas

### Build and dependencies

- **libsqlite3-sys:** presage (sqlx 0.9), whatsapp-rust-sqlite-storage (diesel) and grammers must
  agree on one version. For this reason, the WhatsApp storage has its default features off, Telegram
  sessions are a JSON file, and schnattr does not use `imessage-database` (rusqlite).
- **libsignal-service** comes unchanged through the presage pin (`72a0987` since presage `aeaedf9`).
  Its keep-alive is `GET /v1/keepalive`, answered with `200 OK`. If the log shows a burst of closes
  with `code=1000`, suspect the keep-alive first.
- **TLS:** reqwest has no TLS provider of its own. `main` installs ring as the process default
  (`common::install_tls_provider`), and `slack::session::Api::new` calls it for tests. presage pulls
  reqwest with aws-lc-rs, so aws-lc-sys (C) builds in each build.
- **plist** stays at `=1.10.0`: 1.10.1 and later pull `quick-xml 0.42` next to the 0.41 of
  `phonenumber` (through libsignal-service).

### Daemon, store and IPC

- **Files are owner-only.** `main.rs` sets umask 0077 before anything else, and `Paths::ensure_dirs`
  makes the data and cache directories 0700.
- **Timers stop while the Mac sleeps.** `Instant` and `tokio::time` do not count sleep. For work by
  the day or the hour, compare `SystemTime` on a short tick (`daemon/prune.rs`, `TICK`). Slack
  Socket Mode compares both clocks (`socket.rs`, `slept`). The bar clock redraws at each full
  minute: the 100 ms tick compares the wall clock with `MinuteClock` (`frame::until_next_minute`).
- **The connect and the first load run as tasks** (`tui::event_loop`, `tui::start_load`). Until the
  connect answers, `Tasks` has no responder, and only `q` and ctrl+c act. A quit during the connect
  waits for it, so a replaced daemon still gets its successor. While `App::loading` is true, nothing
  notifies, because the mutes are unknown. A message notifies once (`App::notified`).
- **One daemon per data directory** (`daemon.lock` with the pid, a `Hello` probe,
  `start::LATE_HELLO`). The TUI never starts a daemon while a process holds the lock
  (`daemon::lock_is_held`, `start::wait_while_locked`). An old daemon gets `Request::Shutdown`, then
  `SIGTERM` (`start::SHUTDOWN_GRACE`). The daemon runs in its own session (`setsid`).
- **A newer daemon stays** (`ipc::is_newer_build`). `main` pins the build id at start. Nobody
  restarts a daemon that the watchdog stopped. There is no launchd agent, because Full Disk Access
  binds to the binary.
- **The `Hello` keeps its bytes.** The build id is the only compatibility gate, and
  `PROTOCOL_VERSION` never changes. `Request::Hello` and `Response::Hello` stay variant 0 with the
  same fields, because postcard encodes a variant by its index
  (`ipc::tests::hello_frames_keep_their_bytes`).
- **Only the daemon binary can send `Logout`, `Shutdown` and `SendFile`** (`ipc::peer`). A schnattr
  at another path is foreign, so only the SIGTERM stops an old daemon there. A connection runs at
  most 16 requests at a time (`ipc::server::REQUESTS_IN_FLIGHT`).
- **The daemon stores our own ids** (`own_ids`). Only a changed id set makes `Event::Identity` file
  the stored rows again, because that scan reads every row.
- **Unread count:** keep the predicate of `CONV_SELECT` the same as the partial index
  `messages_unread` (`conv, ts` where `from_me = 0`).
- **A busy store gets retries** (`busy_timeout`, `dispatch_retrying`). A handler that commits a
  first step must push on the retry too (`on_muted`, `on_merge` with `Daemon::merges_due`,
  `revive_parked`, `unpark`).
- **Store schema.** A schema change increases `USER_VERSION` and adds one step to `schema::migrate`,
  behind `if version < N`. `Store::open` first copies the store to `backups/before-v<N>.db`. When
  the step is correct, delete that copy by hand. schnattr refuses a store below `OLDEST_MIGRATED`
  and a store newer than the build. `store/tests/schema.rs` migrates the frozen DDL of version 7
  (`VERSION_7`), so each step must give the shape of `SCHEMA`.
- **Pushes:** the daemon pushes `Conversation` rows 200 ms after messages and reads (debounced). The
  TUI never takes order or unread counts from messages. On broadcast lag, it gets `Pushed::Resync`.

### Signal

- Read syncs carry the sender as a 16-byte `*AciBinary`. Always read the binary and the string form.
  Group sends need the `group_v2` context.
- presage trusts new identity keys (`OnNewIdentity::Trust`), because a refusal breaks delivery after
  each reinstall on the other side. presage panics on some malformed content, so keep the receive
  loop behind `reconnect_forever`. `without_panic` catches a panic of the import or a command.
- A delete, an edit or a poll close applies only from the author of its target
  (`convert::by_author`). presage stores an edit as a new message, so the original keeps its sender.
- The command side sends one message at a time (`send::OneAtATime`). Two encrypts to one recipient
  at the same time can store different steps of one session.
- Since presage `aeaedf9`, a text with an https link fetches a preview from the Mac
  (`fetch_link_previews`: 10 s, 2 MB, no internal hosts). The host sees the IP. No opt-out exists.
- A voice note is an upload with `voice_note: Some(true)`, `audio/aac` and no file name
  (`send::with_duration`). A sent reaction or vote names its target author through
  `send::stored_author`, because a new link starts with an empty presage store.
- The presage store has sqlx migrations (`left_groups` since `aeaedf9`), so an older build refuses a
  store that a newer build opened. A group of the storage service can show up without messages.
- Group members get names from the local stores only (`names::stored_member_name`), else `short_id`,
  because Signal-Server rate-limits profile fetches.

### Telegram

- Login codes never arrive for third-party api_ids, so only the QR flow works. Each connection needs
  the api_id of the my.telegram.org app of the user.
- The first message of a stranger can arrive without an access hash (`State::known_peer`). A chat
  that stays unknown is an error, never a silent success.
- A read also clears the "marked as unread" flag (`clear_unread_mark`). A voice note is a document
  with only `DocumentAttributeAudio` (`send::voice_media`).
- The adapter builds `SendMessage` and `SendMedia` itself for its own `random_id`
  (`send::sent_message`). `RANDOM_ID_DUPLICATE` means that an earlier attempt landed.
- After the import, small groups get member names from `messages.getFullChat`, one group per 2 s
  (`names::fetch_queued_members`, `through_floods`). Channels and supergroups give the count only.

### WhatsApp

- WhatsApp sends the history once, to the first connection after the pairing. So the pairing runs in
  the adapter of the daemon (`Command::Login`, `Event::LoginCode`).
- A voice note is an `AudioMessage` with `ptt`, `media::VOICE_MIME`, the duration in seconds and a
  waveform of 64 bytes (`send::voice_options`). A chat picture is the full picture
  (`get_profile_picture(.., false)`), not the 96 px preview.
- Groups address most members by LID. A reaction key names the author of the target as the message
  arrived (`Origin::participant`), also from the stored `sender_id` after a restart.
- `names::member_numbers` gives a LID its number for the name only (no `lid_to_pn` entry, no merge).
  A LID without a name shows as `common::short_id` (`name_for`).

### iMessage

- Open `chat.db` read-only but never `immutable=1`, because immutable hides the WAL with the newest
  rows. Never read the `*KeyStore.db` files in `~/Library/Messages/NickNameCache`. They hold keys.
- Groups send by the `guid` in `chat.db` (the AppleScript `chat id`). SMS/MMS groups stay read-only
  (`send::can_send`). The read poll starts at least seven days back (`State::read_floor`).
- The TUI never opens a file under `~/Library/Messages`. That path is the `remote_ref`, and the
  `local_path` is a copy in the media cache (`media::cache_copy`), an APFS clone outside the cap.
- A send script runs at most 30 s for text and 120 s for a file (`TEXT_TIMEOUT`, `FILE_TIMEOUT`). A
  killed script can still send, so the retry can arrive twice.

### Slack

- `[accounts.slack.<name>]` is the account `slack.<name>`. An id can contain a dot, never a colon.
  The remote of a DM is the user id, not its channel (`State::remote_of`, `ims` in `slack.json`).
- `session::kind_of` sorts every Web API error code into permanent, auth and transient. A new
  permanent code changes the outbox, the backfill, the Socket Mode connect and `users.info`.
- A history request that answers `channel_not_found` marks the chat `unreadable` in `slack.json`
  (the Slackbot DM). The backfill and the catch-up skip it. A page or a live message clears it.
- After a sleep of the Mac, the Socket Mode drop, the first connect failure and its retry log at
  `debug`. Later failures log at `warn`, so a real outage stays visible.

### TUI

- **Kitty cannot clip.** A picture shows only in full, so the TUI limits its height. The engine
  places each copy 1:1 in its cells. A chat picture fills its box. A message picture never grows,
  and transparent pixels fill the rest of its box (`images::copies`).
- **One picture, several places.** The engine of the frame (`frame::kitty`) sends a picture once
  (`a=t`) and places it with `a=p`, `c=`, `r=` and one placement id per place. Each frame places
  every picture again (a few bytes, no pixels), so a dropped placement comes back. A focus gain
  of the terminal sends the pixels of every picture again (`ImageCache::screen_cleared`).
  The header and the list share one cache key (`avatar_key`,
  `stand_in_key`). Each box gets its own copy with its own Kitty id, because the engine does not
  scale (`Entry::copy_for`, at most `MAX_COPIES`). A copy is a `copies::Bitmap`, RGB8 or RGBA8.
  After a resize or a `terminal.clear()`, the engine sends every picture again
  (`ImageCache::screen_cleared`). Above `kitty::TERMINAL_BUDGET` (128 MB), it deletes the oldest
  pictures off screen. `tui::draw` puts the cells and the pictures of a frame into one
  synchronized update (`backend::PictureOutput`).
- **The cells cannot dim a picture**, because the terminal draws it over them. So the list places
  a dimmed copy while it is dimmed: the bright copy of the same box with alpha × 0.5
  (`images::copies::DIMMED_ALPHA`), sent as RGBA. A focus change decodes no file.
- **Chat pictures have rounded corners** (`images::corners::round_corners`, `CORNER_RADIUS`, 10 %
  of the shorter side). The box copy of a chat picture or a stand-in is cut to the shape of its box
  less 1 px on each side (`copies::CHAT_INSET`), sized to that exact size with
  `FilterType::Triangle`, rounded, and put in the middle of a transparent box
  (`copies::chat_copy`). So the soft edge is one screen pixel, and two list pictures keep 2 px
  between them. The dimmed copy comes from the rounded copy. Message pictures and tiles keep hard
  corners.
- **The terminal evicts pictures without placement silently.** Ghostty does it at 320 MB, and
  herdr stores each picture twice. The engine then believes a picture is stored and only places
  it, and nothing shows. So the budget stays far under that limit, and message pictures and tiles
  go out at most `copies::MESSAGE_MAX_PX` (1024 px) on the long side. The terminal scales them
  into their cells. The more tile places the dimmed sixth picture under its cells (a z index below
  the cell grounds, `Placements::place_under`), with a border and the count on a black ground.
- **Overlays hide the pictures.** The terminal draws a picture above the text, so `ui::draw` calls
  `ImageCache::hide` (`kitty::Placements::hide`) before the help box.
- **Kitty only, and the TUI says so.** Without the Kitty protocol, `ImageCache::shows_pictures` is
  false: the list has no picture column, the header has one row, and the first status line after
  the connect shows `images::NO_PICTURES` once per run. The test picker answers for Kitty with a
  cell of 10 x 20 px (`tests::kitty_picker`), and render tests read the placements
  (`ImageCache::placed`, `picture_colors`), not the cell colors.
- **Two or more pictures make tiles.** A message with one picture keeps its aspect. With two or more
  pictures, the timeline shows square tiles, 3 per row and 2 rows at most (`layout::measure_tiles`,
  `tile_size`, `MAX_TILES`). Each tile is a third of the width, and the cells of the tiles touch.
  Each tile copy (`copies::Kind::Tile`, `tile_copy`) is the middle of the picture in a transparent
  inset of `TILE_INSET` (2 px), with hard corners. So two tiles have 4 px between them, across and
  down. With more than 6 pictures, the last tile shows `+N more` as dim text without a ground,
  because the terminal draws pictures above the text. A narrow tile shows `+N` only. A picture that
  is not downloaded still gets a tile with its card text. `layout::in_grid` decides which
  attachments are cards, for the measure and for the draw.
- **The image cache never decodes for the layout** (`ImageCache::sizes`, `MAX_DECODES`). Avatars use
  `load`, because adapters rewrite their file in place. Tiles need no picture size, so a tile
  decodes only at its first place (`ImageCache::place_tile`).
- **Only a panic on the UI thread restores the terminal** (`tui::install_panic_hook`).
- **Render tests** drive `actions` against a fake daemon (`fixture_with_fake`), with `App::now`
  pinned. After an intended visual change, run `just snapshots` and read the `.snap` diff. When a
  test moves to another topic file, move its `.snap` file by hand.
- **Wide emoji:** ratatui 0.30 writes the trailing cell of a VS16 emoji (`❤️`) without a cursor
  move. A terminal that draws the emoji wide then smears the row. `tui::backend::WideCells` writes
  the trailing cells first. When `crossterm_alone_shifts_the_cells_after_a_heart_that_replaces_text`
  fails after a ratatui update, delete the wrapper and use `ratatui::init` again.

## Workflow for agents

1. Read `docs/todo.md` for the current list.
2. Run `just check` after each change. If clippy has suggestions, run `just fix` first.
3. To test daemon-side changes, start the TUI. It replaces a daemon from an older build by itself.
   `schnattr daemon stop` also works by hand.
4. Work through the "Code" list of `docs/todo.md` in its order.

### Git rules

- You can always read git: `git status`, `git diff`, `git log`, `git show`, `git blame`.
- Do not commit, merge, rebase, reset, amend, stash, tag or push unless the user asks for that exact
  step.
- Do not use `git add`, `git rm`, `git checkout` or `git restore` on files unless the user asks.
- Exception: when the user approves a herdr-worktrees branch, `merge.sh` merges it. Directly after
  that merge, `docs.sh --merge` can commit the doc update.
- Doc edits, todo ticks and notes stay uncommitted.
- When the work is ready for a commit, stop. Report the changed files and a suggested commit
  message. The maintainer commits.

### Guidance for the user

- When the user must do something, give one small step per message.
- Wait for the answer "done" before the next step.
- When the user must choose between items, ask one question with options. Mark the recommended one.

### Open worktrees

- Before you start work, look at the open herdr worktrees.
- If an open worktree changes the same files or the same feature, do not start the work. Tell the
  user about the clash.
