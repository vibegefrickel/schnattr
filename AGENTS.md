# AGENTS.md

This file is the entry point for each person and coding agent that works on schnattr. Read it
first. Then read the status section of `docs/plan.md` and `docs/todo.md` (open work).

## What this is

schnattr is a private, local-only terminal chat client for macOS, written in Rust. One binary
runs in two roles:

- The **daemon** is always on while a TUI ran it. It owns the network connections and the
  SQLite store. If the watchdog stops it, it stays stopped until the next TUI start.
- The **TUI** is a thin client of the daemon over a unix socket.

Networks:

| Network | Status |
|---------|--------|
| Signal, iMessage, Telegram | in daily use |
| WhatsApp | linked, in testing |
| Slack | live on a real workspace |

MS Teams is out of scope.

schnattr is not published. The maintainer is the only user, on one Mac. The maintainer tests
schnattr until the end of 2026. Version 0.1.0 will be the first release, in Q1 2027 at the
earliest. Until then, the Codeberg repository holds only the source. The dotfiles install clones
it and runs `just install`. The release will be a universal macOS binary on Codeberg under
AGPL-3.0-only, with a curl installer and a Homebrew tap (`just release`, no CI). Write the
first-run, permission and error texts for other people. They will read these texts after the
release.

The stack follows herdr: ratatui 0.30, crossterm 0.29, tokio, serde/toml, clap, tracing,
interprocess and postcard for IPC. schnattr adds ratatui-image, sqlx and the protocol crates.

Naming: user-facing text says "chat". Code says "conversation" (`Conversation`, `ConvId`).

## Build, test, run

```sh
just                 # = just check: fmt --check, clippy -D warnings, nextest, rustdoc, cargo deny
just fix             # clippy --fix + cargo fmt
just test [FILTER]   # cargo nextest (falls back to cargo test)
just snapshots       # re-render and accept the insta snapshots after an intended UI change
just coverage        # line coverage summary (cargo-llvm-cov)
just build           # cargo build --release (needs protoc: brew install protobuf)
just run             # build, then the TUI; it starts the daemon or replaces a stale one
just install         # build, then copy to ~/.local/bin (PREFIX); `just uninstall` removes it
just doctor | daemon-stop | log
just hooks           # install the pre-commit hook (fmt + clippy); `git commit -n` skips it once
just fmt | lint | doc | deny | outdated   # the single steps; `just --list` has the rest
just dist            # universal macOS binary in dist/ (both targets, lipo, ad-hoc codesign, sha256)
just render          # dist + the filled formula and install.sh in dist/, publishes nothing
just release         # check + tag + Codeberg release + tap + pages (maintainer only, see below)
```

Plain cargo works too. Homebrew's rustup is keg-only, so run
`export PATH="/opt/homebrew/opt/rustup/bin:$PATH"` first. The justfile does this itself.

The repository sets the toolchain channel, the formatter and the lints:

- `rust-toolchain.toml`: the current stable, not a pinned version, with rustfmt, clippy and
  rust-analyzer. A new stable can bring new clippy lints that fail `just check` on an unchanged
  tree. Then run `just fix` and read the rest. The edition is 2024.
- `rustfmt.toml`: 2024 style, stable options only.
- `Cargo.toml`, the `[lints]` tables: clippy `pedantic` plus some restriction lints. In
  `just check`, every warning is an error.
- `clippy.toml`: the thresholds.
- `deny.toml`: licenses, advisories, duplicate versions, git sources.
- `rust-analyzer.toml`: clippy as the checker of the editor, its own target directory, the
  import style.
- `.editorconfig`.

Files at run time:

- Log: `~/Library/Application Support/schnattr/daemon.log`, mode 0600. The daemon and each TUI
  write to it. At 10 MB, it moves to `daemon.log.1`. Each writer reads the size from the file,
  and one writer at a time moves it under a `flock` (`log_file.rs`). Without `RUST_LOG`, the
  filter is `cli::DEFAULT_FILTER`. A TUI does not pass its `RUST_LOG` to the daemon that it
  starts. When the TUI cannot open the log, it runs without one and says so.
- Config: `~/.config/schnattr/config.toml`.
- Data: `~/Library/Application Support/schnattr/` (store, socket, `accounts/<account>/`).
- Media cache: `~/Library/Caches/schnattr/media/<account>/`.

### Release (maintainer only)

CAUTION: Do not run `just release` unless the maintainer asks for it. It publishes to Codeberg.

The maintainer postponed the release to Q1 2027 at the earliest. Until then, there is no Codeberg
release, no Homebrew tap, no curl installer and no Codeberg Pages site. Do not prepare or change
release steps unless the maintainer asks for it. Keep the recipes and the templates in `packaging/`
as they are.

There is no CI. The maintainer builds and publishes each release from their own machine.

One-time setup:

1. Create the Codeberg repositories `schnattr`, `homebrew-tap` and `pages` under `webgefrickel`.
2. Export `CODEBERG_TOKEN`.
3. Point `schnattr.webgefrickel.de` at Codeberg Pages.
4. Clone `homebrew-tap` and `pages` next to this repository (`../homebrew-tap`, `../pages`).

For each release:

1. Change `version` in `Cargo.toml`, commit and push. Codeberg makes the tag from that commit.
2. Run `just release`. It does these steps:
   - `just check` and the universal build.
   - The Codeberg release, its asset, then the tag.
   - The formula in the tap and `install.sh` in the pages repository.

   When a step fails, run `just release` again. Each step looks first and continues. The
   tarball is reproducible per commit, so a re-run on the same commit gives the same checksum.
   `just publish` never replaces a published asset. If the asset on Codeberg differs from the
   build, the recipe stops. If you intend to replace the asset, delete it on Codeberg by hand.
   `just tap` and `just pages` build `dist` first, commit only their file, and refuse a checkout
   with other changes or unpushed commits.

`just dist` and `just render` build and fill the templates in `dist/` and publish nothing.
`docs/todo.md` lists the steps before each release.

## Rules

### Daemon and clients

- **The daemon is the single source of truth.** The TUI shows what the daemon pushes and sends
  requests back. The TUI never computes unread counts, delivery state or read markers.
- **Clients never see an adapter `Event`.** The daemon turns what it stores into `ipc::Push`
  values.
- **Account order is the `config.toml` order**, from end to end. `Config::accounts` and the
  account list of the daemon are `IndexMap`s (toml `preserve_order`). Never sort accounts by id.
- **Full history, always.** Nothing limits history by age or count: no import window, no
  message pruning. Adapters import all that the network gives. Telegram backfills in the
  background. Only the media cache has a size limit (`media_cache_mb`).
- **Do not add compatibility shims or migrations.** There is no older release. When you remove
  a setting, delete it. An unknown key then fails to parse. The one exception is the store:
  a schema change is a step in `schema::migrate` (see "Store schema"), so the maintainer's
  store survives a rebuild.
- **The daemon sanitizes network text once.** `events::sanitize::sanitize_event` strips control
  characters (except `\n` and `\t`) and the bidi overrides U+202D (LRO) and U+202E (RLO) from
  every text field of an event. Balanced embeddings (U+202A, U+202B with U+202C) and isolates
  (U+2066 to U+2068 with U+2069) stay, because Arabic and Hebrew text uses them. It removes an
  opener without its closer after it, and a closer without an opener, so a mark cannot reorder
  the rest of a line. The fields are titles, participants, bodies, senders, attachment
  names, reaction emoji, poll options and votes, and `Log` lines. `dispatch` calls it before
  the delete guard parks a row. Ids stay as the network sends them. The daemon also redacts
  adapter `Event::Log` lines before it logs them (`events::redact_ids`). Clients get the full
  line.
- **Edits and deletes keep the author** (`merge::merge_message`). A tombstone keeps the stored
  sender, sender id and `from_me`. An edit applies only from the same side (`from_me`) and,
  for incoming messages, from the same `sender_id` (`merge::same_author`). Our own edits can
  come with an empty sender id. A refused edit logs at `info` on WhatsApp (a LID and a phone
  number can name one person) and at `debug` elsewhere. A message without an edit mark never
  undoes a stored edit: a re-import of the original keeps the edited text. The Signal import
  walks each thread oldest first for the same reason (presage lists newest first).
  A re-emit without a downloaded file keeps the stored attachments. A demoted file is the
  exception. When a new attachment has no `local_path` and its `remote_ref` equals the stored
  `local_path` at the same index, the new attachment wins (`merge::is_demoted`). The iMessage
  adapter does this for documents that now go through the media cache. A re-emit that does not
  know the `duration_ms`, `width` or `height` of an attachment keeps the stored value at the
  same index (`merge::keep_measurements`). A Signal pointer has no duration, so our own voice
  note keeps the length of its echo after the start-up import.
- **The network cannot delete what the user keeps, and one listing cannot delete history.**
  `Store::delete_unlisted` handles a chat that the network no longer shows. The column
  `conversations.unlisted` holds a miss mark: 0 listed, 1 missed once, 2 gone.
  `unlisted_since` holds the `SystemTime` of the first miss.
  - The first listing (`Event::ConversationsComplete`) that misses a chat writes the value 1
    and the time (`Unlisted::Marked`). The chat keeps its messages, and the clients see no
    change: `Conversation::unlisted` is true only for the value 2. Sends work.
  - A listing that misses the chat less than 24 hours after the first miss
    (`SWEEP_CONFIRM`) changes nothing. Telegram, Slack and iMessage list on each connection,
    so a reconnect does not count as a second day.
  - A listing that misses the chat 24 hours or more after the first miss deletes the chat
    with its messages (`Unlisted::Removed`). On a Slack free plan, the local copy is the only
    copy of messages older than 90 days. For this reason, one short listing must not delete
    them.
  - A removal from the network (`Event::ConversationRemoved`) deletes the chat at once.
  - A pinned chat or a chat with a draft stays in each case (`Unlisted::Kept`). When a
    second miss or a removal shows that the chat is gone, the chat gets the value 2 and
    the mark `Conversation::unlisted`. The daemon pushes the row and logs it at `info` once
    per run (`Daemon::kept_logged`).
  - A chat with activity or a message after the snapshot of the listing stays unchanged.
  - At the end of each sweep, the daemon logs the count of marked and removed chats at
    `info`.
  - These events clear the mark, and the next miss is a first miss again:
    - a listing that names the chat (`Store::relist_listed`)
    - a message from the network (`store_message`)
    - an announce (`write_conversation`)
  - A kept chat can be an orphan on the network. When we leave a Slack channel, the adapter
    forgets the channel first, so sends fail and the backfill skips the chat.
  - The user removes a kept chat with `:delete`. The user can also unpin the chat or clear its
    draft (`Store::release_unlisted`).
    - If the chat has the value 2, the daemon forgets it at once.
    - If only one listing missed the chat, the chat stays with the value 1, and a later
      listing decides.
  - `:delete` and `:block` still delete.
- **A receipt can come before its message.** The send echo arrives after the network call
  returns, so a fast delivery receipt can come first. `on_receipt` keeps a receipt for an
  unknown message id in `Daemon::early_receipts`: the best `Delivery` per message id, at most
  1 000 entries (`events::annotations::EARLY_RECEIPTS`), oldest out. `on_message` applies it
  before the merge and removes it by both ids after the store. When the map is full, a receipt for a
  message that never arrives leaves it.
- **Send order:** `outbox_due` gives out no item of a chat while an older pending item of that
  chat waits for its backoff. `outbox_finish` deletes the outbox row and the optimistic message
  in one transaction.
- **A group announce without members keeps the stored names.** When a group announce carries an
  empty list, `Store::write_conversation` keeps `participants`. An adapter can fail to read the
  member list in this run (a failed fetch, a live announce before the import). In that case, it
  sends an empty list. A direct chat and a non-empty list replace the stored list.

### Adapters

- **Adapters talk only through channels.** They receive `Command`s and emit `Event`s
  (`src/adapter.rs`). No other part of the crate imports a protocol crate.
- **The supervisor answers a command that it cannot forward at once.** A full queue gets
  `supervisor::BUSY`. A stopped adapter (closed queue, restart backoff, pause) gets
  `supervisor::NOT_RUNNING`. Both are transient, so the outbox retries.
- **`start` returns a channel.** When the adapter stops, the channel resolves. The daemon then
  starts the adapter again with backoff. So an adapter can return `Err` to say "open me again",
  instead of a loop that never ends.
- **Adapters on the shared runtime implement `common::Run`.** Its blanket impl is their
  `Adapter::start`, through `spawn_adapter`. Only Signal implements `Adapter` itself, because it
  runs on its own thread.
- **The command loop is shared.** Implement `common::Commands` and call `common::run_commands`.
  No adapter matches on `Command` itself.
  - The methods are `send_text`, `send_file`, `download`, `mark_read` and others, plus an
    optional `tick`. `run_commands` reads `tick_every` once and keeps one interval across the
    commands (`MissedTickBehavior::Delay`). When a tick and a command are both ready, the loop
    picks one at random. So a busy adapter ticks on time, and a slow tick does not hold the
    commands back. An `Err` from `tick` stops the adapter. The larger commands carry a payload
    struct from `src/adapter.rs` (`SendText`, `SendFile`, `MarkRead`, `React`), and the method
    gets that one value.
  - Implement `logout` where the network can revoke a device or token: Signal `unlink_self`,
    Telegram `sign_out`, WhatsApp `logout`, Slack `auth.revoke`.
  - Each method returns its answer (`Result<T>`), and `run_commands` sends the replies.
    `send_file` and `download` return a `common::Reply`. If a task of the adapter gives the
    answer, use `Reply::Later` (for example through `Reply::spawn`). Signal cannot use
    `Reply::spawn`, because its futures are `!Send`. `signal::Handler::later` runs a transfer
    with `spawn_local` on the `LocalSet` of the Signal thread. A stop waits up to 2 s for these
    transfers (`TRANSFERS_GRACE`) and then cuts them. Signal uploads and downloads, Telegram
    downloads, iMessage downloads and iMessage file sends answer later. Signal and Telegram
    refuse a second download of an attachment while the first one runs (`STILL_DOWNLOADING`).
- **Voice sends.** `SendFile::voice` asks for a voice message. `common::voice_send` reads the
  container from the first bytes of the file. At send time, it measures the duration (`ffprobe`) and
  the samples (`ffmpeg`, 8 kHz mono). So a retry gives the same values, and the outbox stores
  nothing more. A recording in the wrong container for the network goes out as a plain file and logs
  at `info`. A file that it cannot read does the same. Without `ffprobe` or `ffmpeg`, the voice
  message goes out without duration and waveform, and the daemon logs at `warn` once per run. Signal
  plays M4A, and `WhatsApp` and Telegram play Ogg Opus. Slack and iMessage send the file as it is.
  The echo of our own voice message carries `Attachment::duration_ms`.
- **Sends carry a key.** `SendText::key` and `SendFile::key` hold the enqueue
  time of the outbox row, the same on each retry. If the network lets the client name the
  message, the adapter uses the key (Signal: the sent timestamp. WhatsApp: a stable stanza id.
  Telegram: the `random_id` of `messages.sendMessage` / `sendMedia`, from the chat, the key and
  the payload, `telegram::send::random_id_of`). Then a send that the outbox repeats after a
  timeout cannot arrive twice. Slack and iMessage have no client id, so a send there can arrive twice
  after a timeout.
- **`Connected` means serving.** An adapter emits `ConnState::Connected` only after `run_commands`
  starts to serve. Signal and iMessage import first. If an adapter emits it earlier, the outbox
  gives sends to a loop that cannot run.
- **A send error is transient unless the adapter marks it.** Wrap errors that a retry cannot fix
  (bad input, unsupported, not linked) in `adapter::permanent(..)`. The outbox retries all other
  errors with backoff. Do not match on error text.
- **Our own content is `Author::Me`, on each network and each path.** Build messages and
  reactions from an `Author` (`Author::of(from_me, name, id)`). It files our content under `ME`,
  so the send echo, the sync copy from the phone and a re-import agree. As a second line, each
  adapter emits `Event::Identity { ids }` with its own network ids (Signal ACI/PNI, WhatsApp
  PN/LID, Telegram user id). The daemon then files all content from those ids under `ME`, also
  in stored rows. iMessage marks our content with a flag only.
- **Reactions:** Signal, WhatsApp, iMessage and Telegram allow one reaction per sender. Slack
  allows more than one (`Network::one_reaction_per_sender`).
- **Polls are Signal only.** A poll is a `MsgKind::Poll` message: the question is the body,
  `Message::poll` holds the options and the votes. The daemon records `Event::PollVote` and
  `Event::PollClosed` on the poll message. A vote with a lower `PollVote::count` than the
  stored vote of the same voter is a late arrival and changes nothing. `Request::Vote` becomes
  `Command::Vote`, numbered one above our stored vote. `Commands::vote` defaults to
  `CANNOT_VOTE`. Signal sends `DataMessage.poll_vote` with `required_protocol_version` `POLLS`
  and echoes `Event::own_vote`. A re-import of a poll keeps the stored votes
  (`merge::merge_message`).
- **Reaction emoji stay as the network spells them.** Telegram sends `❤` without U+FE0F, and
  the other networks send `❤️`. The TUI shows and compares reactions through
  `format::emoji_style`. The Telegram adapter sends without U+FE0F (`telegram_emoticon`).
- **Note to self and Saved Messages are out of scope.** Each adapter ignores them.

Shared adapter code is in `src/adapters/common/`. `mod.rs` re-exports an explicit list, so
callers write `common::x`. Items without a user outside `common/` stay private.

- `ids.rs`: `message_id`, `network_id`, `network_id_of`, `attachment_id`, `attachment_parts`.
- `media.rs`: cache paths and the fetch policy. `media_path` and `save_attachment` name attachments
  (`<network id>-<hash of the message id>-<index>-<name>`, so two chats never share a path),
  `avatar_path` names pictures. These are the only ways to name a cached file. When the type is
  known, the extension of an attachment comes from the mime type (lower case, without parameters).
  When the type lists the extension of the sender, that extension stays. The extension of the sender
  counts also for an unknown type or `application/octet-stream`. An extension that runs code or
  follows a link (`media::DENIED_EXTENSIONS`) becomes `bin`. iMessage attachments follow this rule
  through a copy: the file under `~/Library/Messages` is only the `remote_ref`. Each write into the
  media cache goes through a temporary file and a rename (`common::temporary_path`,
  `.<name>.<pid>.<counter>.schnattr-part`, the same name as for `write_private`). No cached file can
  have that name, because a cached extension is plain ASCII letters and digits. `PartFile` is the
  guard for one download. When the guard is dropped before `finish`, it deletes its temporary file,
  so an error, a cut stream or an aborted task leaves nothing. `write_media`, `save_attachment`,
  `cache_picture`, the Slack `stream_to`, the Telegram fetch, the Telegram avatar download and the
  iMessage copy use it. `save_attachment` and the streams quarantine the temporary file before the
  rename, so the final name never exists without the attribute. The first write into a directory in
  a run removes the temporary files there that are older than a minute, on the blocking pool. The
  file also holds `should_fetch`, `check_fetched`, `cached_file` and `mime_of_path`. `quarantine`
  sets `com.apple.quarantine` (`0081;<hex seconds>;schnattr;`) on each downloaded attachment, as a
  browser does. `save_attachment`, the Slack `stream_to` and the Telegram fetch call it. Profile
  pictures and avatars do not get it. A failure logs at `warn` and keeps the file.
- `commands.rs`: the command loop. `Run` (with the private `spawn_adapter`), `Commands`,
  `run_commands`, `Reply` and `CANNOT_MUTE`. Its tests are in `commands/tests.rs`.
- `unavailable.rs`: the answers while an account is not linked. `not_linked`, `drain` and
  `wait_for_login`.
- `reactions.rs`: `unlisted_reactors` (the "+N more" stand-in).
- `voice.rs`: `Container`, `VoiceInfo`, `voice_send`, `waveform_64` (`WhatsApp`, 64 bytes
  from 0 to 100) and `waveform_telegram` (100 values of 5 bits, packed little-endian).
- `mod.rs`: small helpers. `NameCache`, `AbortOnDrop`, `blocking_or_warn`,
  `reconnect_backoff`, `write_private`, `read_json` / `write_json`, `fnv1a` and
  `install_tls_provider`. JSON state files keep their own policy for a missing or corrupt
  file. `write_private` writes `.<name>.<pid>.<counter>.schnattr-part` and renames it, and it
  removes such files that are older than a minute.

`src/adapters/sqlite_files.rs` has the helpers for the SQLite stores of Signal and WhatsApp:
`probe`, `remove_with_sidecars`, `sidecars`.

Our own reactions and deletes are `Event::own_reaction` and `Event::own_tombstone`.
`model/` has the constructors that each adapter needs: `Message::new`, `Message::own`,
`Message::tombstone`, `Reaction::new`, `Attachment::new`, `Conversation::new`. Do not write
struct literals with ten `None`s.

Adapter tests use the helpers in `src/adapter.rs`: `test_context`, `drain_events`, `messages`,
`conversations`, `start_and_shutdown` (start an adapter, one refused send, shutdown).

### Chat actions

- **Block.** `Command::Block` reports, blocks and deletes where the network can. On Signal, a
  message-request sync tells the phone to block, and the adapter deletes nothing. The daemon forgets
  the chat.
- **Unblock.** `Command::Unblock` lifts the block on the network. Signal accepts the message
  request again, Telegram and WhatsApp unblock the contact. Then the daemon removes the stored
  block. The chat comes back with its next message. The CLI commands are `schnattr blocked` and
  `schnattr unblock <id>`.
- **Delete a chat** (`:delete` in the list, `Request::DeleteConversation`, `daemon/deleted.rs`). The
  delete works only on networks that can delete chats (`Network::can_delete_chats`). iMessage and
  Slack cannot: the TUI and the daemon answer `model::CANNOT_DELETE_CHATS` and change nothing. The
  delete is local first:
  1. `Store::forget_conversation` forgets the rows and keeps a marker (`deleted_chats`, the
     newest time of the chat).
  2. `Command::DeleteConversation` deletes the chat for us on the network: Telegram deletes the
     history, WhatsApp uses `delete_chat`, Signal sends a `DeleteForMe` sync.
  3. `dispatch` ignores messages and reads up to the marker. It ignores tombstones, and edits
     stamped at the edit time (WhatsApp), of messages that it no longer holds. It parks new
     announcements of the chat.
  4. A newer message brings the chat back under its parked row: the row as it was at the delete,
     or the latest announcement. The parked row does not survive a restart. The parked row
     goes only after the store holds the chat again, so a retry after a busy store still
     names the chat.
  5. A merge (`MergeConversation`) gives `into` the later delete marker of the two chats. It does
     this in the store (`merge_conversation`, also for a `from` that the store does not hold). It
     also does this in memory (`Daemon::carry_delete`, before the guards of `dispatch`). `from`
     keeps its own marker. `dispatch` holds the `deleted` and `blocked` guards through `apply`. A
     handler that writes either set must do it before the guards, or the tokio `RwLock` deadlocks.

  A delete is not a block: the daemon reports nothing.

  The sweep of an unlisted chat is not a delete either. It leaves no marker in
  `deleted_chats`, so a later message brings the chat back as a new chat.
- **Mute is the network's.** There is no local mute.
  - `Request::SetMuted` becomes `Command::SetMuted`. The stored flag changes only after the
    adapter answers `Ok` (Telegram `account.updateNotifySettings`, WhatsApp app state).
  - Networks without a mute (Signal, Slack, iMessage) answer `common::CANNOT_MUTE`.
  - Changes on the phone arrive as `Event::Muted`.
  - An import's `Conversation::network_muted` (adapter to daemon only) can be `Some` or `None`.
    `Some` replaces the stored mute, `None` keeps it.
- **Pins are local.** They change only through `Request::SetPinned`.
- **Read receipts stay owed until the adapter answers.** The owed range is
  (`read_markers.receipted_upto`, `owed_upto`].
  - Only a read in schnattr moves `owed_upto`. Reads on other devices, our own messages and
    mark-all-read never widen the range.
  - The reply of the adapter to `Command::MarkRead` is the confirmation.
  - After a connection or start, the outbox worker sends the owed ranges again
    (`daemon/receipts.rs`, at most 200 receipts per chat). A chat stops after 5 failed passes.
  - Networks mark read only up to the newest read message (Telegram `max_id`, WhatsApp message
    range), never the full chat.
- **Drafts are the one row field that the TUI sets itself.** When the TUI saves a draft, it
  updates the local `Conversation::draft` at once (sidebar pencil, quick switch back).
  `Request::SetDraft` makes the daemon store the same value and push it. The TUI makes no other
  row field.
- **A refused send gives its text and its reply target back to the composer**
  (`actions::restore_unsent`), unless the user typed since or left the chat.
- **The TUI sends one `MarkRead` per push batch** (`events::after_pushes`).
  `TimelineView::upsert_message` is `true` only for a row that goes into the window.
- **The list dims a chat that the network no longer lists** (`Conversation::unlisted`) and
  puts a marker after the others (`ui::unlisted_marker`, ` (gone)` in text icons). The header
  says `not on <Network> any more`. `actions::send::refusal` refuses a send and `a` before the
  request.

### TUI

- **`tasks::request_or_report` turns a daemon call into a `Msg` or a status line.**
- **The layout is one line, not boxes.** `ui::draw` lays out three parts:
  - The list and the chat, from the first row down to the status bar, with one plain
    vertical line between them (`ui::draw_divider`, dimmed, no joints). The rule under the
    chat header stops at that line. The timeline and the list keep one empty row
    over the bar (`header::draw_main`, `sidebar::draw`).
  - The status bar: one row, directly under the list and the chat (`ui/status.rs`). The
    network tabs are its first group.
  - The omnibox: the last rows, as the command line of vim (`ui/composer.rs`).

  The widgets draw no frames, and there is no top row. The help overlay stays a box.
- **The TUI dims the pane without the focus** (`ui::dim_pane`, `Modifier::DIM` on each cell).
  It dims the list while the chat or the composer has the focus, and the chat while the list
  has it. With the list hidden, the TUI dims nothing. It does not dim pictures, because the
  terminal draws them over the cells. There is no focus color on the lines.
- **Below 60 columns, the list sits above the chat** (`ui::NARROW_BELOW`, `ui::Split::Above`).
  The list takes a third of the height over the full width, and one dimmed horizontal line
  separates it from the chat. The keys stay the same.
- **`ctrl+b` hides the chat list** (`App::show_list`, `actions::toggle_list`).
  While the list is hidden, the TUI shows no list and no divider. The chat and the composer
  take the width, or the full height in the narrow layout. A key that focuses the list shows
  it again (`keys::reveal_focused_list`), and so does `f`. The TUI does not save the state.
- **The user types every input in the omnibox** (`ui/composer.rs`), the last rows of the screen.
  The status bar and the chat or results pane never show input.
  - `App::mode()` derives the one `app::Mode` from the focus, the finder, the search, the
    command line, the composer mode and a question. The modes are NORMAL, INSERT, EDIT, REACT,
    VOTE, RECORD, ATTACH, FILTER (`f`), SEARCH (`/`), COMMAND (`:`) and CONFIRM. The drawing
    code picks the input, the hint and the mode block only from it.
  - The omnibox shows one thing at a time (`composer::shown`), in this order:
    1. A question (CONFIRM).
    2. The input of FILTER, SEARCH or COMMAND: `❯ al`, `❯ hello` or `❯ :re`, one row, the end
       of a wide text in view. The composer draft stays in its state and comes back after esc
       or enter.
    3. The status text, while the user does not type in the composer: a notice, the alerts.
    4. The draft of the open chat.
  - Each input row starts with `❯ ` in column 0. The omnibox has no left padding and one
    column of right padding. Wrapped rows of a message start at column 2. In NORMAL, the
    draft shows dimmed.
  - The draft grows the omnibox with its text, up to eight rows, and the chat keeps at least
    four rows (`ui::draw`). The other inputs and the status text take one row.
  - The omnibox has no line of its own. The focus color of the lines follows the list and
    the chat only.
- **The status bar is the row over the omnibox** (`status::draw_bar`), over the full width.
  Its ground is the black of the palette (`Color::Black`, one step above the background in a
  theme). It is never the bright black that themes use for dimmed text. The secondary text
  color (`Color::Gray`) is on it. From left to right:
  - The mode block at the left edge: the background color of the terminal on the mode color,
    bold. The colors follow the semantic families of a vim status line (`status::mode_color`):
    - red (the accent of a warm theme) for NORMAL
    - light green for INSERT
    - blue for FILTER and SEARCH
    - yellow for COMMAND
    - light cyan for EDIT, REACT, VOTE and ATTACH
    - light red for CONFIRM and RECORD

    Below 60 columns (`ui::NARROW_BELOW`), the block is one letter (`?`
    for CONFIRM).
  - The network tabs (`status::tabs`): All (a globe) and one tab per network, in the order
    of the config file, each one space wide on both sides. A tab has the color of the
    connection state of its network (All is always green). The current one is bold on the
    dark gray ground of a selected chat row (`Color::DarkGray`, as the selected row of the
    unfocused list). It is never reverse video, because reverse video puts a block in the
    state color next to the mode block. The tabs get the width that the mode block, the icons
    of the run and the date and time leave, so the time and the icons stay whole while the bar
    has room. The bar and the mouse hits leave out a tab that does not fit. `H` and `L` still
    reach it. With text icons and five networks, 2 tabs show at 60 columns and none at 40.
    `App::hits.tabs` holds the rects.
  - The middle sits in the center of the room that the sides leave. It shows the status text
    first, while the omnibox cannot show it (the user types an input there). Then it shows the
    hint of the mode. The hint is one of these:
    - the reply, edit, react or attach title
    - the vote title, its keys and the numbered options
    - the search scope and the result count
    - the filter matches
    - the commands that match the typed prefix

    When the room is short, the bar leaves out parts from the end, so the status text stays.
  - The right side, in the main text color (`Color::White`), shows three groups. The first is the
    open or selected chat with its network (`Signal: Alice`). The second is the unread total of the
    unmuted chats. If the total is zero, the bar leaves it out. The third is the date and time
    (`Thu 16 Nov 22:13`, from `App::now`, which the tests pin). When the middle does not fit whole,
    the bar leaves out groups from the left. The time stays whole as long as the bar has room.
  - The right edge always shows the icons of the run (`status::icons`). Each icon is green
    while its state is fine and red while it is not:
    - the bell of the notifications of this run (`App::notifications`): `󰂚` (`notify`) while
      they go out, `󰂛` (`quiet`) while `:notify` or the config silenced them
    - the daemon link (`App::daemon_linked`): `󰌘` (`daemon`), or `󰌙` (`no daemon`) before
      the first connect and while a reconnect runs (`tui::Link`)
  - Two spaces (`status::SEPARATOR`) set apart the parts of the hint and the groups of the
    right side. The bar has no dividers.
  - `StatusLine::notice` lines (`app.status`, gray) go away after 10 s
    (`actions::expire_status`), but not while a `:delete` / `:block` question waits.
  - `StatusLine::alert` lines (red: failed requests, `Msg::Error`, login hints) stay. When an
    account reports `ConnState::Connected`, `StatusLine::clear_account` removes its alerts.
  - Esc in the chat list, with nothing left to leave, removes either kind
    (`StatusLine::dismiss`).
  - A `Question` keeps the prompt that it showed (`Question::shown`). A rename of its chat does
    not remove it.
  - If another line replaces a question, the question is gone
    (`actions::drop_hidden_question`). No key answers a question that is not on screen.
- **The command line** (`:` in the chat list or the chat, not in the composer, find or search)
  is `App::command` (`CommandLine`). `command.rs` parses and completes. It is pure, and its
  unit tests are in the same file.
  - A command exists only where no usable key does the same. Do not add a command that
    mirrors a key, and do not add a key for a command.
  - The rare and the dangerous actions are commands only: `:delete`, `:block`, `:mute`,
    `:notify`, `:pin`, `:read-all`, `:reload` and `:logout`.
  - `:notify` flips `App::notifications` for this run, the mode that `notify::notification`
    uses: to off, or from off to `auto`, and back to the config value. The TUI does not save
    the state.
    In tests, `events::on_message` records the notification in `Notified::shown`, and
    `notify::show` does not run. The fixture sets the run to `auto` over a config that says
    off.
  - `:help` shows every command with `Command::about` (`ui/help.rs`, `HelpPage::Commands`).
    `?` shows the keys.
  - `actions::run_command` runs a command. `:logout` sends the same `Request::Logout` as
    `schnattr logout` and then deletes the Keychain items of the account
    (`config::secret_names`). Tests that log out use an account without Keychain items.
  - `:delete`, `:block` and `:logout` ask through a `Question`, and `y` answers yes in the
    focus that the question is about (`Question::focus`). `!` skips the question.
  - A mouse action closes the line (`keys::cancel_questions`).
- **Network tabs are a view only.** The daemon knows nothing about tabs.
  - `App::tab` filters `App::sidebar_items()`. `sidebar_sel` is an index into that filtered
    list. Use `App::selected_conv()`, never `app.convs[sidebar_sel]`.
  - `App::tab_selection` remembers the chat of each tab.
  - Each tab shows two rows per chat (`sidebar::draw_pictured_list`). The picture of the
    chat, or its generated stand-in, is in four columns at the left. The first row is the
    name, bold while unread or selected, and dimmed while the network no longer lists the
    chat. The unread pill is at its right edge. The second row comes from `chat_row::SecondRow`, and
    `chat_row::spread` places it. At the left, it has the network glyph in its color
    (`signal` with text icons) and two spaces. Then it has the age of the newest activity in
    words (`format::age`: `just now`, `3 hours ago`, `yesterday`, `2 days ago`, `3 weeks ago`,
    `4 months ago`, `1 year ago`). At the right edge, it has the marker icons (draft, pin,
    mute, gone) and one column of padding, for example `󰭹  4 days ago … 󰏫 󰐃 `. On the
    gray selection of the focused list, the glyph has no color: a colored glyph is a
    colored block there (`SecondRow::of`, `plain`). A short row cuts the left text from its
    end and keeps the pill and the icons. The list takes three tenths of the width
    (`ui::sidebar_width`), at least 36 columns and never more than half, with no cap above.
    While a chat has no picture, or while its decode runs, a generated picture sits in the box
    (`images/stand_in.rs`). It is a disc in a muted color from the hash of the title. It shows
    a person for a direct chat and two persons for a group. It fills the box like a real
    picture. The finder keeps one row per chat with the network marker and the group marker
    (`sidebar::draw_list`). `Hits::list_row_height` maps the mouse. The list scrolls so that
    the selected chat is the last one shown.
  - The selected row of a focused pane (the list, the search results, the header of the
    selected message) is `ui::selection`: `Color::Black` on `Color::Gray`, the dark of the
    palette on its gray (slot 7), as herdr draws its active tab. It is never reverse video,
    which takes the bright text color as the ground. The selected row of an unfocused list keeps
    the dark gray ground.
  - Secondary text of the list (the second row, the title of a gone chat) follows
    `sidebar::secondary`. It has one of three styles:
    - dim
    - the faint dark on the gray selection of the focused list
    - the lighter gray on the dark gray ground of the selected chat in the unfocused list
  - The chat header has four rows while the chat area is wide enough (`header::HEADER_ROWS`,
    `TITLE_MIN_COLS`) and has 6 rows or more (four rows, the rule and one timeline row). Else
    the header has one row, so a picture never draws over the rule. The picture, or the
    generated stand-in, is at the left. Next to it:
    - Row 1: the name, bold. The header shows no unread pill.
    - Row 2: the same second row as in the list, in `dim()`. The red details (`read-only`,
      `not on <Network> any more`) sit at the right side, before the marker icons.
    - Rows 3 and 4, for a group: the members (`header::members`: `38 participants: …`).
      The rows hold whole names, the newest sender among the loaded messages first. The rows
      skip a name that is wider than a row. When not all names show, `, …` follows the last shown
      name. A direct chat has no member rows. `Conversation::participants` holds the names
      of the members without ourselves on iMessage, Signal, WhatsApp and small Telegram
      groups, and `Conversation::participants_count` the full count. Telegram channels and
      supergroups show the count only. A Signal member without a name in the local stores
      shows as a short id, and so does a WhatsApp LID without a name. A stored row from
      before the names can still hold ids. An id takes the name of its loaded messages
      (`Message::sender_id`), and the TUI never shows it raw (`header::is_network_id`: a
      WhatsApp JID on `s.whatsapp.net`, `lid` or `c.us`, or a Signal ACI or PNI in the shape
      of a UUID). A name with an `@`, such as a Telegram `@username` or an iMessage e-mail
      handle, is a name. The next announce replaces a stored id.

    If the chat area is not wide enough, the header has one row: the name first, then the second row
    and the details. When the room is short, the details go first, then the icons
    (`header::right_side`).
  - The timeline draws a dim rule with the day above the first message of each recent day
    (`timeline::rules::Rules`, `format::day_label`: `Today`, `Yesterday`, `last Monday` within six
    days). An older day gets no rule, because each message shows its date. A recent day with
    more than 30 loaded messages (`timeline::rules::BUSY_DAY`) gets the rule at each hour that has
    messages: `Today, 14:00`. The rules take the clock of `App::now`. The time of each
    message (`format::fmt_when`) takes the clock of the system.
  - `sidebar_items` also hides Signal contacts without a message (`app::list::is_empty_contact`):
    the phone's contact sync makes a chat of each contact. The finder and an open chat still
    show them. This is a view filter, and the daemon keeps every row.
  - Change `App::convs` only through `App::update_convs`. It sorts again and keeps the
    selection on its chat (by id, not by index).
- **A notification click opens its chat.** terminal-notifier runs `schnattr open <id>`
  (`-execute`) and activates the terminal app (`-activate`).
  - The daemon passes `Request::OpenChat` on as `Push::OpenChat`. It stores nothing.
  - `actions::open_chat` leaves the help, the finder, the search, the command line and a
    question, and opens the chat with the focus on the composer.
  - Inside herdr, `notify::show_this_tui` runs `herdr workspace focus` and `herdr tab focus`
    with the ids from the environment of the TUI. Without herdr, the TUI selects no terminal
    tab. Only `App::focus_on_open` allows the call. `tui::run` sets it, and the tests do not.
    So a `cargo test` inside herdr does not move the focus.
- **Each search has a scope** (`SearchScope`: all / network / conversation, from the focus and the
  tab).
  - The query is in the omnibox. The scope and the result count are in the status bar. The
    results fill the right pane under the chat header. When no chat is open, they fill the
    whole pane.
  - A jump to a result that the TUI did not load opens the page around it. The timeline is then
    "detached" (`app.timeline.newest_reached == false`).
  - In a detached timeline, `j` at the bottom loads newer pages (`Request::History.after_ts`).
    The TUI does not add live messages until it loads the newest page again.
  - Sending or `G` opens the newest page again.
  - The loaded window stays limited in both directions.

### Code style

- **Functions stay small.** The clippy threshold for cognitive complexity is 25, and for lines 150.
  `tracing` macros count heavily, so a dispatcher is a thin `match` over methods
  (`daemon/events/`, `daemon/handler/`, the `run` of each adapter). Functions take fewer
  than 7 arguments.
- **A new `Request` variant needs three entries:** an arm in `handler::handle_inner`, an arm in
  its group function, and an entry in the test `every_request_reaches_the_group_that_answers_it`.
  The compiler makes sure of the first one only.
- **Pure code motion stays pure.** A refactor does not change behavior. Features come
  separately.
- **Idiomatic, short Rust.** Use `let else`, `is_some_and`, iterators and small functions. Give
  each function a one-line doc comment that says why, not what.
- **Lints are in the manifest, not in attributes.** The lint set is in `Cargo.toml`. A local
  exception is `#[expect(lint, reason = "...")]`, never a bare `#[allow]`. If the exception is no
  longer necessary, `expect` fails the build.
- **No `unwrap` or `expect` outside tests.** clippy enforces this.
- **`unsafe` needs a `// SAFETY:` comment** and an `expect(unsafe_code)`.
- **One formatter, one style.** Use rustfmt with `rustfmt.toml`. Format on save in the editor.
  The hook runs `cargo fmt --check`.
- **No abbreviations.** Accounts have the name of their network (`signal`, `imessage`,
  `whatsapp`, `telegram`). The name is the account id, the config section and the data
  directory. Never write `sig`, `wa` or `tg`.
- **No credentials in files that git tracks.** Secrets go to the macOS Keychain through
  `secrets.rs`.
- **Language:** code, comments and docs are in English.
- **Edit Rust mechanically with care.** Replace whole functions, or anchor on unique lines.
  Regular expressions over code that rustfmt wrapped failed many times.

## Layout

```
src/main.rs                 module declarations, calls cli::run()
src/cli/mod.rs              clap types and dispatch (login, logout, doctor, daemon, blocked, unblock,
                            open)
src/cli/doctor/mod.rs       `schnattr doctor`: the report, the store and the daemon lines
src/cli/doctor/accounts.rs  the checks of one account (store or session, credentials, link)
src/cli/doctor/permissions.rs
                            Full Disk Access (chat.db, Contacts) and Automation
src/cli/login.rs            `schnattr login <account>` (Signal QR, Telegram QR, WhatsApp QR,
                            Slack app manifest + tokens)
src/cli/logout.rs           `schnattr logout <account>`: confirmation, Request::Logout through the
                            daemon (store rows + directories by itself without one, then the new
                            store backup that replaces the older copies), Keychain items

src/daemon/mod.rs           Daemon struct, start-up, shutdown
src/daemon/supervisor.rs    adapter supervision: restarts with backoff, pause and resume, the
                            control channel (`Daemon::control`)
src/daemon/events/mod.rs    adapter Event -> store update -> ipc::Push: dispatch, apply, messages,
                            the debounced conversation pushes
src/daemon/events/sanitize.rs
                            network text made safe once (sanitize_event), ids redacted for the log
src/daemon/events/annotations.rs
                            reactions, poll votes, mutes, delivery receipts and early receipts
src/daemon/events/sweep.rs  the end of a listing and a removal: the sweep of unlisted chats
src/daemon/own.rs           our own network ids: content from them is filed under ME
src/daemon/merge.rs         WhatsApp LID merges: blocks and delete markers carried along
src/daemon/outbox.rs        offline-first sends: enqueue, worker per account, backoff
src/daemon/receipts.rs      read receipts owed until an adapter confirms them, resent on reconnect
src/daemon/prune.rs         daily housekeeping: media-cache cap over the media of each account
                            and the TUI's `thumbs/`, not `avatars/` (evicted attachments become
                            pointer-only, `messages.has_local` names the rows with a cached
                            file), store backup (`backups/`, three kept), store upkeep.
                            After a logout, `replace_backups` writes a new copy and then removes
                            the older ones
src/daemon/watchdog.rs      core tasks (dispatcher, IPC server, supervisors, outbox, push,
                            housekeeping, contacts reload): a panic stops the daemon for a clean
                            restart. The contacts reload and the first contacts load catch a
                            panic of one load: the first one logs at `error`, the same panic
                            again at `debug`, and the next check tries again
src/daemon/handler/mod.rs   IPC Request -> Response: one arm per group of requests, accounts
src/daemon/handler/conversations.rs
                            the chat list, reads, mutes, pins and drafts
src/daemon/handler/blocks.rs
                            block and unblock, the block that finishes in the background
src/daemon/handler/messages.rs
                            sends, retries, downloads, reactions, votes, edits and deletes
src/daemon/handler/pages.rs history and search pages, cut to fit the socket (MAX_PAGE_BYTES)
src/daemon/deleted.rs       Request::DeleteConversation: forget the chat under a marker, the network
                            delete, and what keeps it deleted (`past_delete` in `dispatch`)
src/daemon/logout.rs        Request::Logout: Command::Logout to the adapter (network revoke), pause
                            it, Store::delete_account, data and media directories, Resync. In the
                            background, a new store backup follows, then the older copies go (one
                            backup at a time).
                            Events that the adapter queued before the stop are dropped
                            (`Daemon::logged_out`) until `ResumeAccount`
src/daemon/tests/           daemon rules against a temporary store and fake adapters: `mod.rs`
                            holds the harness and the fake adapter, one file per topic

src/store/mod.rs            Store::open, Store::backup, the schema and its migrations in schema.rs
src/store/conversations.rs  conversations table (unread computed against read_markers)
src/store/messages.rs       messages table, history paging, FTS5 search (LIKE for short tokens)
src/store/read_markers.rs   per-conversation read position
src/store/drafts.rs         per-conversation composer drafts (text + reply target)
src/store/outbox.rs         queued sends (OutboxKind). outbox_enqueue writes the send, its local id,
                            the pending message and the activity in one transaction
src/store/merge.rs          one chat merged into another in one transaction (LID merges)
src/store/tests/            `mod.rs` holds the fixtures, one file per topic

src/ipc/mod.rs              Request, Response, Pushed (what clients are sent: per-account Push
                            or Resync), PROTOCOL_VERSION, framing
src/ipc/client.rs           TUI/CLI side. Requests time out after 60 s, Logout after 5 min
src/ipc/peer.rs             the peer check: Logout, Shutdown and SendFile only from the daemon
                            binary
src/ipc/server.rs           daemon side. An accept error is retried after 100 ms, ten in a row end
                            the server

src/tui/mod.rs              run(): terminal setup (init_terminal), event loop, run_picker
src/tui/backend.rs          the crossterm backend: trailing cells of wide emoji written first
src/tui/start.rs            the daemon connection: start one, or replace one from an older build
src/tui/app/mod.rs          App state, grouped into TimelineView, ComposerState and StatusLine
src/tui/app/list.rs         the chat list: order, rows per tab, selection, tab states,
                            is_empty_contact
src/tui/app/question.rs     the questions of the status line
src/tui/app/hits.rs         the places of the last frame, for the mouse
src/tui/app/unread.rs       the first unread message of a loaded page
src/tui/keys.rs             key bindings per focus, mouse
src/tui/actions/            what keys do (open, search, send, modes, tabs, attachments, votes,
                            recordings),
                            every daemon call goes through tasks::request
src/tui/events.rs           daemon pushes and task results applied to App
src/tui/tasks.rs            background IPC requests, Msg channel back to the UI thread
src/tui/command.rs          the command line: parses and completes commands (pure)
src/tui/find.rs             `f` chat finder: find mode, accent-folding fuzzy ranking
src/tui/drafts.rs           drafts: save on switch / 1 s after typing / quit, restore on open
src/tui/voice.rs            the ffmpeg recorder of voice messages (`m`), its format per network
src/tui/attach.rs           `a`: the file picker handover and Tab completion of typed paths
src/tui/notify.rs           macOS notifications (terminal-notifier if installed, else osascript), a
                            click runs `schnattr open <id>` and focuses the herdr workspace and tab
src/tui/images.rs           Kitty inline pictures (ratatui-image)
src/tui/images/decode.rs    EXIF, downsizing, HEIC via qlmanage (sips fallback)
src/tui/images/stand_in.rs  the generated picture of a chat without one (disc and silhouette)
src/tui/format.rs           timestamps, emoji style, one_line (control characters to spaces)
src/tui/compose.rs          composer editing: cursor, grapheme backspace, word delete
src/tui/ui/mod.rs           layout, colours, the divider, the dimmed pane, one file per widget:
                            sidebar (the list), header, chat_row (the second row of a chat,
                            shared by the list and the header), timeline, status (the status
                            bar with the network tabs), composer (the omnibox: draft, inputs,
                            status text), search, help
src/tui/ui/timeline/        the timeline: mod.rs (draw, render, the shared types), layout.rs
                            (measure, scroll, keep_in_view, picture rows), message.rs (one
                            message: header, text, poll, pictures, cards, reactions), rules.rs
                            (the day and hour rules)
src/tui/tests/mod.rs        headless render tests: the fixtures, the fake daemon, shared helpers
src/tui/tests/<topic>.rs    the tests by topic (basics, chat_actions, render, events, keys,
                            event_loop, answers, tabs, commands, navigation, drafts, search,
                            attachments)
src/tui/tests/snapshots/    insta snapshots of the renders

src/adapter.rs              Adapter trait, Command, Event, AdapterContext, permanent, test helpers
src/adapters/mod.rs         build() per account config, store paths per account
src/adapters/common/        shared adapter helpers (see "Adapters" above)
src/adapters/sqlite_files.rs  SQLite store probe and sidecar files (Signal, WhatsApp)
src/adapters/contacts.rs    macOS Contacts (names and photos by phone/e-mail)
src/adapters/<network>/     one directory per network (see below)

src/config.rs               config.toml (accounts keyed by network, [open]), Keychain lookups
src/model/mod.rs            Network, ConvId, SearchScope, ConnState, Account, and the re-exports
                            of the rest
src/model/conversation.rs   ConvKind, Conversation, Draft
src/model/message.rs        Message, Attachment, Reaction, Poll, PollVote, Receipt, Author, ME
src/model/fixtures.rs       test rows shared by the daemon and store tests
src/paths.rs                config/data/cache directories
src/log_file.rs             the capped log of the daemon and the TUI, panics included (`cli::log_panics`). A panic
                            inside the writer goes only to stderr
src/secrets.rs              macOS Keychain through /usr/bin/security
src/macos.rs                AppleScript quoting, privacy permissions and their settings panes
src/prompt.rs               line prompts for login commands
```

Each network directory uses these file names where the network has the content. There are no
empty files and no files that only forward. If one file grows too large, the directory gets more
files. Slack has `emoji.rs`, `text.rs`, `backfill.rs`, `read_state.rs`, `limiter.rs` and
`socket.rs` (Socket Mode), and WhatsApp has `chats.rs` and `receipts.rs`. Large test files become a
`tests/` directory: `tests/mod.rs` holds the shared fixtures, and each part holds one topic.

```
mod.rs       adapter type, State, run loop (commands in, events out)
session.rs   the persistent part: presage store, WhatsApp store, Telegram session file,
             chat.db pool, Slack Web API client and slack.json
login.rs     `schnattr login <account>` flow (Signal/Telegram QR, WhatsApp pairs inside the
             daemon adapter and login.rs only shows its codes, iMessage: requirements only)
ids.rs       network ids <-> schnattr conversation remotes and message ids
names.rs     titles, display names, member counts, pictures
import.rs    start-up import (stored history, history sync, dialogs, all of chat.db) and the
             background backfill to the first message of each chat (Telegram, Slack)
updates.rs   live updates (presage stream, client events, grammers updates, chat.db polling,
             the Slack events. The Slack Socket Mode connection is in socket.rs)
convert.rs   network message -> schnattr Message/Event
media.rs     attachments down (and up where the network needs it)
send.rs      outgoing text and files (Signal: also read receipts)
commands.rs  Signal and Telegram: the command methods (sends, reads, reactions, edits, deletes,
             blocks, mutes). send.rs keeps the transport and the request or message builders
tests/       unit tests: mod.rs (the fixtures) and one file per topic
```

| Directory | Notes |
|-----------|-------|
| `signal/` | presage, linked device, its own thread + `LocalSet` (the futures are `!Send`) |
| `imessage/` | `chat.db` read-only (never `immutable=1`) + AppleScript send |
| `whatsapp/` | whatsapp-rust, behind `acknowledge_unofficial` |
| `telegram/` | grammers, QR login only, its own JSON session |
| `slack/` | its own thin Web API client (reqwest) + Socket Mode, official app mode only, one account per workspace. Design: `docs/slack.md` |

Ids:

- A message id is `<account>:<remote>:<network id>`.
- A conversation id is `<account>:<remote>`.
- Signal groups use `g:<master key hex>` as the remote.

## Gotchas

### Build and dependencies

- **libsqlite3-sys:** presage (sqlx 0.9), whatsapp-rust-sqlite-storage (diesel) and grammers
  must agree on one version. For this reason, the WhatsApp storage has its default features
  off, Telegram sessions are a JSON file, and schnattr does not use `imessage-database`
  (rusqlite).
- **libsignal-service** comes unchanged through the presage pin (`72a0987` since presage
  `aeaedf9`). Its keep-alive is a `GET /v1/keepalive` request, and Signal-Server answers it
  with `200 OK`. If the log shows closes with `code=1000` in a burst, the keep-alive is the
  first suspect.
- **TLS:** reqwest has no TLS provider of its own. `main` installs ring as the process default
  (`common::install_tls_provider`). `slack::session::Api::new` also calls it, for tests. presage
  pulls reqwest with aws-lc-rs for its link previews. So aws-lc-sys (C) builds in each build,
  and rustls has two providers in the tree. The process default stays ring.
- **plist** stays at `=1.10.0`: 1.10.1 and later pull `quick-xml 0.42` next to the 0.41 of
  `phonenumber` (through libsignal-service). Cargo.toml names the reason.

### Daemon, store and IPC

- **Files are owner-only.** `main.rs` sets umask 0077 before anything else. `Paths::ensure_dirs`
  makes the data and cache directories 0700.
- **Timers stop while the Mac sleeps.** On macOS, `Instant` and `tokio::time` do not count
  sleep. A 24 h `tokio::time::sleep` can last for days on a laptop. For work by the day or by
  the hour, compare `SystemTime` and wake on a short tick (`daemon/prune.rs`, `TICK`). Slack
  Socket Mode compares both clocks to find a sleep (`socket.rs`, `slept`).
- **The connect and the first load run as tasks** (`tui::event_loop`, `tui::start_load`).
  `run` sets the terminal up first. The first frame shows `events::CONNECTING` before the
  connect, the subscribe and the first conversation list, and `expire_status` does not clear
  it. Until the connect answers, `Tasks` has no responder, and only `q` and ctrl+c act. A quit
  during the connect waits for it, so a daemon that it replaces also gets its successor. A
  first connect that fails ends the TUI with its error. A failed first load is an alert, and
  the TUI keeps running. `Msg::ConversationsFailed` lets the next reload ask again. While
  `App::loading` is true, the TUI notifies nothing, because it does not know the mutes.
- **A message notifies once** (`App::notified`). Only its first push can notify. A push of
  the same row again stays quiet, also after the user saw the message in the open chat. When an
  id leaves the 60 s window, the TUI forgets it.
- **The TUI reconnects in a task.** When the daemon goes away, keys keep working, and the TUI
  tries again until it is back (`tui::reconnect`).
- **One daemon per data directory** (`daemon.lock` + a `Hello` probe). When the first hello gets no
  answer in 2 s, the TUI asks once more on a new connection and waits 10 s (`start::LATE_HELLO`).
  The TUI then reuses or replaces a busy daemon that greets late, and it does not start a second
  daemon next to it. Only a second silence, a close or an answer that is no greeting counts as no
  daemon. The daemon writes its pid into `daemon.lock`. The TUI never starts a daemon while a
  process holds the lock (`daemon::lock_is_held`, `start::wait_while_locked`). It waits up to 15 s.
  It uses a daemon of this build that greets. It stops an older daemon that greets, once. When the
  lock comes free, it starts a daemon. Else the TUI reports "A daemon (pid N) holds the lock but
  does not answer". An old daemon gets `Request::Shutdown`. If its pid still runs 5 s after the
  request, it also gets `SIGTERM` (`start::SHUTDOWN_GRACE`). The pid is the one of the hello. Else
  it is the one in the lock, while a process holds the lock. The daemon runs in its own session
  (`setsid`) and stops on SIGTERM and SIGHUP alike. The TUI compares the build id of the daemon with
  its own. It replaces a daemon with an older or unreadable build id (`ipc::is_newer_build`, by the
  mtime part). A newer daemon stays. During a reconnect, the TUI then shows "A newer schnattr runs.
  Quit and start schnattr again." It shows the text again after each failed request and stops its
  reconnects. At start-up, it exits with "This schnattr is older than the daemon that runs". `main`
  pins the id at process start. An old daemon that reads it later describes the rebuilt file, not
  itself. Nobody restarts a daemon that the watchdog stopped. When the TUI runs, it starts a new
  one. Without a TUI, the daemon stays stopped. There is no launchd agent, because Full Disk Access
  binds to the binary.
- **IPC frames** are postcard with a u32 length prefix. The daemon's `Hello` carries the build id,
  so wire-format changes need no manual step. The build id is the only compatibility gate. The field
  `protocol` (`PROTOCOL_VERSION`, 10) is a reserved part of the hello wire shape and never changes.
  `Request::Hello` and `Response::Hello` stay variant 0 with the same fields, because postcard
  encodes a variant by its index (`ipc::tests::hello_frames_keep_their_bytes`). The daemon reads the
  executable of each peer once per connection (`ipc::peer`, `LOCAL_PEERPID` and `proc_pidpath`). It
  refuses `Logout`, `Shutdown` and `SendFile` from a peer that is not the daemon binary, or whose
  path it cannot read. The peer and the daemon must be the same file. A schnattr at another path
  counts as foreign, and then the SIGTERM after `SHUTDOWN_GRACE` stops an old daemon. A handler
  panic answers `Response::Error`. Each connection runs at most 16 requests at a time
  (`ipc::server::REQUESTS_IN_FLIGHT`). The permit goes back after the write of the reply. `Shutdown`
  and `Subscribe` take no permit.
- **The daemon remembers our own ids** (`own_ids` table). When the id set of an account
  changes, `Event::Identity` files the stored rows again. It does not file them on each
  connection, because that scan reads every row.
- **Unread count:** it uses the partial index `messages_unread` (`conv, ts` where
  `from_me = 0`). Keep the predicate of `CONV_SELECT` the same as the index.
- **Store errors in the dispatcher:** the store waits up to 30 s for a lock (`busy_timeout`).
  When any event meets a busy store (SQLITE_BUSY or SQLITE_LOCKED), `dispatch_retrying`
  stores it up to three times, with 500 ms between the attempts. Each attempt that it tries
  again logs at `info`. After the third failure, it logs at `error` with redacted ids (the
  message, else the chat). Other errors get one attempt. A handler that commits a first step
  must push on the retry too. `on_muted` reads the row before it writes. `on_merge` keeps a
  stored merge in `Daemon::merges_due` until its pushes go out. `revive_parked` and `unpark`
  remove a parked row only after the store holds the chat.
- **Store schema:** `store/schema.rs` makes the final shape for a fresh store and stamps
  `USER_VERSION` (10) in one transaction. `store/tests/schema.rs` keeps the DDL of version 7
  frozen (`VERSION_7`). A test compares a migrated store with a fresh one (`sqlite_master`), so
  a new step must give the same shape as `SCHEMA`.
  - `schema::migrate` lifts a store from `OLDEST_MIGRATED` (7) to `USER_VERSION`, each step
    behind `if version < N`, with the stamp in one transaction. Before it, `Store::open` copies
    the store to `backups/before-v<N>.db` (`VACUUM INTO`) and logs one line. When you know
    that the step is correct, delete that copy by hand.
  - schnattr refuses a store below `OLDEST_MIGRATED` as pre-release with a hint (start over
    or restore a backup). It also refuses a store newer than the build.
  - A schema change increases `USER_VERSION` and adds one step to `schema::migrate`.
- **Pushes:** the daemon pushes `Conversation` rows 200 ms after messages and reads (debounced).
  The TUI never gets order or unread counts from messages. On broadcast lag, the server sends
  `Pushed::Resync` and the TUI loads the conversations and the account states again. After a
  failed push pass, the next one waits 2 s.

### Signal

- Read syncs carry the sender as a 16-byte `*AciBinary`. Always read the binary form and the
  string form.
- Group sends need the `group_v2` context.
- A linked device gets no history from before the link.
- The presage store trusts new identity keys (`OnNewIdentity::Trust`, trust on first use). A
  refusal breaks delivery after each reinstall on the other side.
- presage panics on some malformed content inside its receive stream (a group master key that
  is not 32 bytes). The connection loop catches that panic, so keep the receive loop behind
  `reconnect_forever`.
- A delete or an edit applies only from the author of its target (`convert::by_author`). The
  author comes from the record `Names::authors`, else from the presage store. The record holds
  the newest 100 000 messages that the import and this run converted, and the import fills it
  again at each start. presage writes the nil ACI over a deleted target before the adapter sees
  the delete. So a delete of a message outside the record passes. presage stores an edit as a
  message of its own, so the original keeps its sender.
- `without_panic` catches a panic outside `reconnect_forever` (the import or a command) around
  `local.block_on`. The thread reports it through `report_stopped`.
- The command side sends one message at a time (`send::OneAtATime`). The reason is that two encrypts
  to one recipient at the same time can store a different step of one session. The receive loop
  sends on its own clone without that turn.
- Since presage `aeaedf9`, a text send with an https link fetches a link preview from the Mac
  (`fetch_link_previews`: 10 s, 2 MB, no internal hosts, the host sees the IP). presage has no
  opt-out. A failed fetch sends the text without a preview.
- A voice note is an upload with `voice_note: Some(true)`, the content type `audio/aac` and no
  file name, as the Signal apps send it. The pointer has no duration, so
  `send::with_duration` adds the measured duration to the echo.
- Polls: `poll_create` is a `MsgKind::Poll` message with the question as its body.
  `convert::poll_update` turns votes and closes into `Event::PollVote` and `Event::PollClosed`,
  as `reaction_or_tombstone` turns reactions and deletes into events. A close applies only from
  the author of the poll (`authored_target`, `by_author`), as a delete does.
- A sent reaction or vote names the author of its target from the presage store. Else it names
  the stored author that the daemon sends (`React::sender_id`, `Vote::sender_id`, `ME` as our ACI,
  `send::stored_author`). A new link starts with an empty presage store.
- The presage store has sqlx migrations (`left_groups` since `aeaedf9`). An older build refuses
  a store that a newer build opened. presage also fetches the groups of the storage service, so
  a group without messages can show up as a chat.
- Group members get names from the local stores only: the contact, macOS Contacts and the
  stored profile (`names::stored_member_name`), else `short_id`. A member never costs a
  profile fetch, because the import describes every group before `Connected`, and
  Signal-Server rate-limits profile fetches. Message senders keep the full `resolve`. A
  `short_id` stays out of the cache, so a message of the member still resolves the full name.

### Telegram

- Login codes never arrive for third-party api_ids. Only the QR flow works.
- Keep the my.telegram.org app. Each connection needs its api_id.
- Each request needs the access hash of its chat, and the session caches it from updates and
  dialog lists. The first message of a stranger can arrive as a short update without the user,
  so the session has no hash for that chat. `State::known_peer` then loads the newest dialogs
  once and looks again. A chat that stays unknown is an error, never a silent success.
- A read clears Telegram's "marked as unread" flag too (`clear_unread_mark`), as the official
  apps do. Without it, the phone keeps a dot on the chat.
- A voice note is a document with the mime `audio/ogg` and one attribute only,
  `DocumentAttributeAudio { voice: true, duration, waveform }` (`send::voice_media`). It has
  no file name attribute.
- grammers' `send_message` picks its own `random_id`, so the adapter builds `SendMessage` and
  `SendMedia` itself and maps the answer (`send::sent_message`). `RANDOM_ID_DUPLICATE` means
  that an earlier attempt landed: the send counts as done, and the catch-up brings the message.
- After the import, the member names of small groups come from `messages.getFullChat`, beside the
  backfill. The adapter fetches one group at a time with 2 s between them (`MEMBERS_PACE`,
  `names::fetch_queued_members`). A failed fetch announces nothing, and the store keeps the names of
  an earlier run. A small group that a live update shows for the first time in a run gets its pass
  at the next start. Channels and supergroups give the count only (`channels.getFullChannel`), never
  a member list. The pass waits out a `FLOOD_WAIT` over the limit of grammers, as the backfill
  does (`through_floods`, `members_wait`), and then continues. Another error skips the group.

### WhatsApp

- WhatsApp sends the initial sync and the chat history once, to the first connection after the
  pairing. For this reason, the pairing runs in the adapter of the daemon (`Command::Login`,
  codes as `Event::LoginCode`). A separate login process receives the history and loses it.
- A voice note is an `AudioMessage` with `ptt` and the mime `audio/ogg; codecs=opus`
  (`media::VOICE_MIME`). It carries the duration in seconds and a waveform of 64 bytes from 0 to 100
  (`send::voice_options`). Incoming audio gets `duration_ms` from `seconds`. A push-to-talk note
  without a mime gets the Ogg Opus mime.
- A chat picture is the full picture (`get_profile_picture(.., false)`), not the 96 px
  preview. The adapter names the cached file by the picture id. So a preview that is already
  in the cache stays until the picture changes or a week passes (`PICTURE_REFRESH_MS`).
- WhatsApp groups address most members by LID. A reaction key must name the author of the
  target as the message arrived (`Origin::participant`), not the phone JID that we show. After a
  restart, the adapter uses the stored `sender_id` that `Command::React` carries, and maps it to
  the addressing mode of the group.
- The adapter keeps the members of a group for the run (`State::members`) and names them
  through `name_for`. The LID of a member gets its number from the metadata or the LID store of
  the session (`names::member_numbers`), for the name only. This writes no `lid_to_pn` entry and
  emits no merge. So a message under a LID still merges through `canon_live`. Right after a
  pairing, the history sync remembers the group titles first, so those groups get their names
  at the next run. A LID without a contact name, a Contacts name or a push name shows as
  `common::short_id`, as on Signal (`name_for`). This applies to member rows, direct chat
  titles and message senders.

### iMessage

- Open `chat.db` read-only but not immutable. Immutable hides the WAL with the newest rows.
- Shared photos ("Share Name and Photo") come from `~/Library/Messages/NickNameCache`.
  - `nicknameRecordsStore.db`, key `activeNicknameRecords`, is an `NSKeyedArchiver` map from
    the handle to a record id.
  - The photo is the PNG `<record id, / as _>-ad`.
  - `names::SharedPhotos` reads them once at start with `plist`.

  Never read the `*KeyStore.db` files there. They hold keys, and the photos do not need them.
- Direct chats send by participant. iMessage groups send by chat id: the `guid` in `chat.db`
  (for example `any;+;…`) is the `chat id` of AppleScript.
- SMS/MMS groups stay read-only (`send::can_send`).
- schnattr hides chats that Messages files under unknown senders or junk (`chat.is_filtered`),
  as Messages does. `chats_marker` sees the flag change. A chat that the adapter lists after the
  change brings its existing rows (`emit_existing`).
- The read poll starts at the oldest unread incoming row of a listed chat, but at least seven
  days back (`State::read_floor`, set by the import). Reads of old rows then arrive.
- The TUI never opens a file under `~/Library/Messages`. Each attachment there has its path as
  `remote_ref`. A copy in the media cache under a `media_path` name, with the quarantine attribute,
  is the `local_path` (`media::cache_copy`). The import copies pictures at once. When a copy fails,
  the picture is pointer-only. When the user downloads a document, a video or an audio file, the
  adapter copies it. The adapter uses a copy in the cache again. On APFS, a copy is a clone, so the
  cap does not count the iMessage media directory (`prune::cache_dirs`). Each copy goes through
  `common::PartFile`.
- A text send script runs at most 30 s and a file send script at most 120 s (`TEXT_TIMEOUT`,
  `FILE_TIMEOUT`). Then the adapter kills the child, and the outbox retries. A killed script can
  still send later, so the retry can arrive twice.

### Slack

- Slack accounts are per workspace. `[accounts.slack.<name>]` sub-sections become the account
  ids `slack.<name>` (`config.rs`). Ids can contain a dot, never a colon.
- Slack lists the whole workspace: each conversation that we are a member of, and each person
  as a DM chat.
- The remote of a DM is the user id of the person (`U…`/`W…`), not its channel (`D…`).
  `State::remote_of` and `State::channel_of` map between them (`ims` in `slack.json`). The first
  send opens the DM (`channel_to_send`) and does not change the id of the chat.
- `session::kind_of` sorts the error codes of every Web API method into permanent, auth and
  transient. A new permanent code changes all paths: the outbox, the backfill, Socket Mode
  connect and `users.info`.
- A chat whose history request answers `channel_not_found` gets the mark `unreadable` in
  `slack.json` (the Slackbot DM does this). The backfill and the catch-up skip it. The start-up
  import asks one time on each start. It logs `channel_not_found` at `warn` the first time and
  at `debug` for a chat that a start before marked. A page or a live message removes the mark.
- After a sleep of the Mac, the Socket Mode drop and the first connect failure and its retry
  log at `debug`. Later failures log at `warn`, so a real outage stays visible.

### TUI

- **Pictures** need the full picture on screen, because Kitty cannot clip. The TUI limits
  their height, so a message always fits the viewport. The layout reserves at most the decoded
  size (`Resize::Fit` never enlarges). A chat picture is the exception: it fills its box
  (`Resize::Scale`, `images::resize_of`), because a WhatsApp preview is 96 px. The
  generated stand-in of a chat without a picture fills its box too. The UI thread builds it
  on the first draw (`ImageCache::size_for_stand_in`): a 128x128 RGBA bitmap with
  transparent corners, without a file and without a decode worker. It stays in the same
  LRU.
- **One Kitty image per place.** The list and the header draw the picture of a chat at two
  sizes in one frame. One `StatefulProtocol` holds one Kitty id, and each draw at another
  size transmits the image again under that id, so only the last placement shows. The header
  uses `images::avatar_key`, the list `images::list_avatar_key`, and `forget_avatar` removes
  both. The stand-in has its own keys per place too: `images::stand_in_key` (header) and
  `images::list_stand_in_key` (list). The key holds the kind and the hash of the title, so a
  rename gets a new picture and nothing has to forget it. Two chats with the same kind and
  title share one entry and place one Kitty id twice at the same size.
- **A message taller than the chat** keeps the view inside it
  (`ui::timeline::layout::keep_in_view`). From above, the view shows its start. From below, it shows its end. `j` and `k` scroll it by
  half a screen while rows of it are hidden (`TimelineView::hidden_rows`,
  `actions::scroll_tall_message`), and only then move the cursor.
- **Decoding turns pictures upright.** It applies the EXIF orientation. HEIC goes through
  QuickLook (`qlmanage`, `sips` as the fallback, each with a 10 s limit, `CONVERTER_TIMEOUT`),
  because `sips` loses the rotation of HEIC.
- **Render tests:** the tests in `src/tui/tests/` render the whole UI headless and drive
  `actions` against a fake daemon (`fixture_with_fake`). The renders are insta snapshots in
  `src/tui/tests/snapshots`, named after the topic module. After an intended visual change,
  run `just snapshots` and read the `.snap` diff. A test that moves to another topic file
  renames its snapshot: move the `.snap` file by hand with the same content.
- **Mouse:** the TUI captures the mouse (`keys::handle_mouse`).
  - Left clicks select a tab, open a chat, select a message or a search result, or move the
    focus to the chat or the composer.
  - The wheel acts as `j` / `k` under the pointer. While a search is open, it moves the
    results.
  - Clicks and the wheel cancel a pending `:delete` / `:block` question.
  - The positions come from `App::hits`. Each draw fills it with the list and result offsets
    and the rect of each visible message.
  - A click on the spare row under the last chat of the list does nothing.
  - Native text selection needs shift+drag.
- **`H` / `L` switch tabs**, because herdr owns meh+h/l.
- **`m` records a voice message** (`actions/record.rs`, `tui/voice.rs`).
  - An `ffmpeg` child reads the default microphone (`-f avfoundation -i :default`) in the
    background. It never takes the terminal. stdin and stdout are null, and stderr goes to a
    pipe for the reason of a failure.
  - The format follows the network. WhatsApp and Telegram get Ogg Opus, mono, 48 kHz,
    24 kbit/s. Signal, iMessage and Slack get AAC in M4A, mono, 44.1 kHz (`aac_at`).
  - The file is `<cache>/voice/<unix ms>.<ogg|m4a>`. The daily cap counts `voice/`, so a
    sent recording stays as the file of our own echo until the cap takes it.
  - A chat that cannot send refuses `m` (`actions::send::refusal`). Without ffmpeg on the
    PATH, `m` shows the install hint.
  - RECORD shows `● 0:07` in red in the mode block (`●7` below 60 columns), and the hint in
    the status bar says `enter sends  esc cancels`.
  - Enter and the 5-minute limit (`voice::LIMIT`, also `-t 300`) send SIGINT. A thread then
    waits up to 5 s for the end of the file. The mode shows `■ 0:07 stopping` while it waits,
    and the thread sends the result back as `Msg::RecordingStopped`. ffmpeg exits with 255
    after a SIGINT, and that counts as a whole file. The file then goes out as
    `Request::SendFile` with `voice: true`.
  - Esc kills ffmpeg at once and deletes the file. A `Recording` that is dropped unsent kills
    the child and deletes the file. A quit does this too.
  - Every other key, the mouse, a paste and a notification click do nothing (`App::records`).
    The draft stays.
  - A refused microphone (only the `AVFoundation` lines of stderr count) shows
    `macos::microphone_hint`. The TUI never opens System Settings.
  - Tests give a fake child through `Voice::start`.
  - A card of audio with a known `duration_ms` shows `voice message 0:07`. Our own attachment
    under `<cache>/voice/` without a length shows `voice message`.
- **Polls** (`MsgKind::Poll`): the timeline shows the question, then one line per option
  (`✓ 2. text (count) names`, `✓` and bold for our pick), then `poll · multiple choice ·
  closed` dimmed. The timeline cuts the names to the width, and control characters become spaces
  (`format::one_line`). `v` on an open poll opens VOTE (`actions/vote.rs`) with our vote
  prefilled. The user types option numbers (spaces or commas), and enter sends
  `Request::Vote`. An empty input takes our vote back. Digits are not quick picks: a poll can
  have more than nine options. A wrong number or several numbers on a single-choice poll keep
  the mode open and send nothing. A poll that closes while VOTE is open ends the mode on
  enter.
- **Attach:** attaching gives the terminal to an external picker (`attach_picker`, yazi by
  default).
  1. `a` only sets `app.composer.pending_picker`.
  2. The event loop runs `attach::run_pending`. Its production `pick` (`tui::run_picker`)
     pauses the terminal reader thread. The thread polls, so it can stop without taking the
     keys of the picker.
  3. `run_picker` leaves raw mode, the alternate screen, mouse, paste and focus reporting, runs
     the picker and restores all of it.
  4. The loop then clears the screen and draws again.

  Tests give a fake `pick`. Without a picker, the path field has Tab completion.
- **Open:** `o` on a message with pictures starts one command with all pictures
  (`actions::show_pictures`). For more than one picture, it is the `gallery` command of the config.
  Else it is the `[open]` opener of their type. Without an `[open]` entry, pictures and PDFs go to
  Quick Look (`qlmanage -p`, `actions::opener`) and the rest to `open`. The gallery starts detached
  as each opener does, so a terminal viewer such as phewr needs its own window
  (`open -na Ghostty.app --args -e …`). `start::reap` waits for each process that the TUI starts
  (opener, daemon), so that none stays a zombie. Downloaded attachments carry the quarantine
  attribute: pictures and documents open as before, and Gatekeeper examines an executable before it
  runs. iMessage attachments open from their copy in the media cache, never from
  `~/Library/Messages`. An `[open]` value is a command line: `actions::launch` splits it at
  whitespace (no quoting) and puts its words before the file. The child gets null stdin, stdout and
  stderr, so a player never reads the keys of the TUI or writes over its screen. It runs on after
  the TUI quits.
- **Sizing never decodes twice, the screen stays pinned, and decodes are bounded.** The timeline
  sizes every loaded picture in each frame. A message picture keeps its pixel size in
  `ImageCache::sizes` after its first decode, so the layout reads the size and only drawing loads
  the bitmap. `ui::draw` starts a cache frame (`ImageCache::begin_frame`). The cache never evicts a
  picture that the TUI drew in this frame or the last one. The cache keeps 48 other bitmaps
  (`images::MAX_ENTRIES`). `trim` removes only pictures off screen, never the entry that the current
  request asks for. Any decode result of a message picture lands, also in a slot that the cache
  evicted and that the TUI asked for again. At most two decodes run at a time (`MAX_DECODES`), the
  newest request first. So a chat with more pictures than the cache holds decodes each picture
  once. Avatars still go through `load`, because the adapters rewrite their file in place.
- **A decode that panics counts as failed** (`images::decode_caught`), and the cache tries
  it again after 15 s.
- **Only a panic on the UI thread restores the terminal** (`tui::install_panic_hook`). A read
  error of the terminal reader ends the TUI with that error.
- **Wide emoji:** ratatui 0.30 writes the trailing cell of a VS16 emoji (`❤️`) right after it,
  and crossterm sends no cursor move for it. A terminal that draws the emoji two cells wide
  then smears the row. `tui::backend::WideCells` writes the trailing cells first. When
  `crossterm_alone_shifts_the_cells_after_a_heart_that_replaces_text` fails after a ratatui
  update, delete the wrapper and use `ratatui::init` again.

## Workflow for agents

1. Read `docs/todo.md` for the current list.
2. Run `just check` after each change (formatting, clippy with every warning as an error, tests,
   rustdoc, dependency policy). If clippy has suggestions, run `just fix` first.
3. To test daemon-side changes, start the TUI. It replaces a daemon from an older build by
   itself. `schnattr daemon stop` also works by hand.
4. Work through the "Code" list of `docs/todo.md` in its order.

### Git rules

- You can always read git: `git status`, `git diff`, `git log`, `git show`, `git blame`.
- Do not commit, merge, rebase, reset, amend, stash, tag or push unless the user asks for that
  exact step.
- Do not use `git add`, `git rm`, or `git checkout` or `git restore` of files unless the user
  asks.
- Exception: when the user approves a herdr-worktrees branch, `merge.sh` merges it. Directly
  after that merge, `docs.sh --merge` can commit the doc update.
- Doc edits, todo ticks and notes stay uncommitted.
- When the work is ready for a commit, stop. Report the changed files and a suggested commit
  message. The maintainer commits.

### Guidance for the user

- When the user must do something, give one small step per message.
- Wait for the answer "done" before the next step.
- When the user must decide between several items, ask one question with options. Mark the
  recommended option.

### Open worktrees

- Before you start work, look at the open herdr worktrees.
- If an open worktree changes the same files or the same feature, do not start the work. Tell
  the user about the clash.
