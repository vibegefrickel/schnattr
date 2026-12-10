# AGENTS.md

This file is the entry point for each person and coding agent that works on schnattr. Read it first.
Then read the status section of `docs/plan.md` and `docs/todo.md` (open work). Work through the
"Code" list of `docs/todo.md` in its order.

## What this is

schnattr is a private, local-only terminal chat client for macOS, written in Rust. One binary runs
in two roles:

- The **daemon** is always on while a TUI ran it. It owns the network connections and the SQLite
  store. If the watchdog stops it, it stays stopped until the next TUI start.
- The **TUI** is a thin client of the daemon over a unix socket.

Signal, iMessage and Telegram are in daily use. WhatsApp is linked and in testing. Slack is live on
a real workspace. MS Teams is out of scope. The stack follows herdr (`docs/plan.md` 3.1).
User-facing text says "chat", and code says "conversation".

schnattr is not published. The maintainer is the only user, on one Mac. There is no release, no
package and no installer, and none is planned before Q1 2027. The only way to get schnattr is to
clone the repository and run `just install`. Write the first-run, permission and error texts for
other people, who build it the same way.

## Build, test, run

```sh
just                 # = just check: fmt --check, clippy (denied warnings), audit, rustdoc, deny
just fix             # clippy --fix + cargo fmt
just test [FILTER]   # cargo nextest (falls back to cargo test)
just snapshots       # re-render and accept the insta snapshots after an intended UI change
just build           # cargo build --release (needs protoc: brew install protobuf)
just run             # build, then the TUI; it starts the daemon or replaces a stale one
just install         # build, then copy to ~/.local/bin (PREFIX); `just uninstall` removes it
just audit           # taplo, just --fmt, typos, cargo shear, every test through insta (in check)
just fmt | lint | doc | deny | outdated | coverage | doctor | daemon-stop | log   # `just --list`
```

The shared hooks of the dotfiles (`core.hooksPath = ~/.config/git/hooks`) run `just fmt-check lint`
before each commit and `just check` before each push. `SKIP_CHECK=1 git commit` or `git commit -n`
skips the pre-commit hook once. The lint and test recipes set `CARGO_BUILD_WARNINGS=deny`, not
`-D warnings`: the setting changes no compiler flag, so rust-analyzer and the gate share their
artifacts. `just audit` (part of `check`) needs `brew install taplo typos-cli cargo-shear
cargo-insta`. `_typos.toml` names the domain words (`pn`, `aci`, `grammers`), `.taplo.toml` the TOML
format. schnattr is a binary crate, so it has no doc tests. `cargo nextest run --profile ci` runs
every test and writes `target/nextest/ci/junit.xml`. Plain cargo works too. Homebrew's rustup is
keg-only, so run `export PATH="/opt/homebrew/opt/rustup/bin:$PATH"` first. The justfile does this
itself. If a new stable brings clippy lints that fail `just check` on an unchanged tree, run
`just fix` and read the rest. The lint set is in `Cargo.toml` (`[lints]`) and `clippy.toml`
(`docs/plan.md` 3.1).

- Log at run time: `~/.local/share/schnattr/daemon.log`, mode 0600, for the daemon
  and each TUI. At 10 MB, it moves to `daemon.log.1` (`tuilibr::log_file::CappedLog`). Without
  `RUST_LOG`, the filter is `cli::DEFAULT_FILTER`. A TUI does not pass its `RUST_LOG` to a daemon
  that it starts. When the TUI cannot open the log, it runs without one and says so.
- **The folders follow XDG** (`tuilibr::dirs::AppDirs`, `paths.rs`). The first start of a build
  after 2026-11-20 moves the old macOS folders once (`cli::folder_move`): it stops a daemon that
  serves in the old data folder, backs up the store (`backups/before-xdg-move.db`), moves the data
  and the cache as a pair (a rename, or a copy, a compare and a delete), and rewrites the stored
  cache paths in one transaction. A link at the old cache path keeps the old paths in reach until
  the rewrite succeeded. When both old and new folders exist, nothing moves and a `warn` names
  them. An old folder that resolves to the new folder (`old_present`, a link or an XDG variable)
  counts as absent. The new cache folder carries the Time Machine exclusion mark.
- Config: `~/.config/schnattr/config.toml`. Data: `~/.local/share/schnattr/` (store,
  socket, `accounts/<account>/`). Media: `~/.cache/schnattr/media/<account>/`.
  Loops: `~/.cache/schnattr/loops/` (loop files and tone map cubes), under
  `media_cache_mb` with the media (`prune::cache_dirs`); a logout removes the folder.

## Rules

### Daemon and clients

- **The daemon is the single source of truth.** The TUI shows what the daemon pushes and sends
  requests back. The TUI never computes unread counts, delivery state or read markers. One
  exception is a view sum: the status bar adds the pushed `unread` of the chats without a mute
  (`ui::status::right_groups`).
- **Clients never see an adapter `Event`.** The daemon turns what it stores into `ipc::Push`.
- **Account order is the `config.toml` order**, from end to end. `Config::accounts` and the account
  list of the daemon are `IndexMap`s (toml `preserve_order`). Never sort accounts by id.
- **Full history, always.** There is no import window and no pruning. Adapters import all that the
  network gives. Only the media cache has a size limit (`media_cache_mb`). The cache trim keeps
  every file that an outbox row names (`Store::outbox_paths`). A download returns a cached path
  only when its file exists.
- **Do not add compatibility shims or migrations.** There is no older release. Delete a removed
  setting, so an unknown key fails to parse. The one exception is a step in `schema::migrate` (see
  "Store schema"), so the store of the maintainer survives a rebuild.
- **The daemon sanitizes network text once** (`sanitize_event`, in `dispatch` before the delete
  guard parks a row, `docs/plan.md` 4.4). Ids stay as the network sends them. The log gets adapter
  `Event::Log` lines only through `events::redact_ids`.
- **Edits and deletes keep the author** (`merge::merge_message`). A tombstone keeps the stored
  sender, sender id and `from_me`. A tombstone for a message that the store does not hold changes
  nothing (`on_message`). iMessage and Slack are the exceptions, because there the tombstone can
  be the only form of a message: an iMessage that its sender unsent before the import, or a
  deleted Slack thread parent. A tombstone is final: a later edit or re-emit of the same id
  keeps it and takes only a better delivery. An edit applies only from the same side and the same sender
  (`merge::same_author`). A refused edit logs at `info` on WhatsApp (a LID and a phone number can
  name one person), else at `debug`. A message without an edit mark never undoes a stored edit, so
  the Signal import walks each thread oldest first. A re-emit keeps the stored attachments (except
  `merge::is_demoted`) and their measurements (`merge::keep_measurements`). A re-emit that is not
  an edit keeps the stored row when it comes from another author, because the sender picks the id
  (`merge::is_forged_re_emit`). On Signal, any other author counts. On WhatsApp, a changed
  `from_me` or another id of the same form (two LIDs or two phone numbers) counts, because one
  person has a LID and a phone number. An older edit never replaces a newer one (`edited_at`, as in
  `store::merge::moved_is_new`). An edit of a caption keeps `MsgKind::Media`. On WhatsApp, a
  tombstone applies only from the author of the stored row (`merge::is_forged_whatsapp_delete`,
  the author rule of `is_forged_re_emit`). The adapter gives an admin delete the author of its
  target. An older reaction never replaces a newer one of the same sender (`apply_reaction`).
- **A replay writes nothing.** `Store::store_message` gives `None` for a merged row that equals the
  stored row. Then the daemon writes, touches and pushes nothing, so the Signal import of the whole
  presage store costs no writes. A repeated reaction also pushes nothing.
- **One listing cannot delete history, and the network cannot delete what the user keeps**
  (`Store::delete_unlisted`, `docs/plan.md` 4.4). A first miss marks the chat (`Unlisted::Marked`).
  A miss after `SWEEP_CONFIRM` (24 hours) deletes it (`Unlisted::Removed`). A pinned chat or a chat
  with a draft stays (`Unlisted::Kept`). A new or changed message clears the mark
  (`Store::relist_listed`). A listing that dropped an item that does not parse is not whole, so it
  sends no `ConversationsComplete`.
- **A receipt can come before its message**, because the send echo arrives after the network call
  returns. `on_receipt` keeps it in `Daemon::early_receipts` (the best `Delivery` per id, 1 000 at
  most, `EARLY_RECEIPTS`), and `on_message` applies it before the merge.
- **Send order:** `outbox_due` holds back each item of a chat while an older one waits for its
  backoff. `outbox_finish` deletes the outbox row and the optimistic message in one transaction.
  The worker skips the items of a chat in `blocked`, so a block in flight sends nothing.
- **A delete of an unsent message keeps it off the network** (`Store::outbox_cancel`). The worker
  claims each item before its attempt (`Store::outbox_claim`). Never send an item without the claim.
  While an attempt runs, the delete fails, because nothing can stop the network call.
  `Store::outbox_retry` resets only a `failed` item.
- **An empty member list keeps the stored names** (`Store::write_conversation`). If an adapter did
  not read the members of a group in this run, it sends an empty list.

### Adapters

- **Adapters talk only through channels.** They receive `Command`s and emit `Event`s
  (`src/adapter.rs`). No other part of the crate imports a protocol crate.
- **The supervisor answers a command that it cannot forward** with `supervisor::BUSY` or
  `supervisor::NOT_RUNNING`. Both are transient, so the outbox retries.
- **An unlinked account refuses every chat action** (`common::Unavailable`): react, vote, edit,
  delete, block, unblock, delete a chat and mute get the permanent "not linked" error. A default
  `Ok(false)` makes the daemon delete a stored block that the network keeps.
  `common::not_linked(ctx, cmds)` builds the one not-linked text from the context.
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
- **Voice sends measure at send time** (`SendFile::voice`, `common::voice_send`, `docs/plan.md`
  5.7), so a retry gives the same values.
- **Moving media:** `Attachment::animated` is the mark of the network for a GIF or an animated
  sticker: the Signal pointer flag `Gif` and the sticker types `image/apng` and `image/gif`,
  WhatsApp `gif_playback` and `is_animated`, Telegram `DocumentAttributeAnimated` and the TGS
  and WebM stickers. An animated WebP sticker of Signal stays false, and the TUI reads the file
  itself. `Attachment::motion` is the cached copy of the video of an iMessage Live Photo. A
  re-import that keeps a stored download keeps both marks (`merge::with_marks_of`).
- **Sends carry a key** (`SendText::key`, `SendFile::key`), the enqueue time of the outbox row. If
  the network lets the client name a message, the key names it (Signal sent timestamp, WhatsApp
  stanza id, Telegram `random_id` from `telegram::send::random_id_of`). Then a repeated send arrives
  once. Slack and iMessage have no client id, so a send there can arrive twice.
- **`Connected` means serving.** Emit `ConnState::Connected` only after `run_commands` serves.
  Signal and iMessage import first. An earlier `Connected` gives sends to a loop that cannot run.
- **A send error is transient unless the adapter marks it.** Wrap errors that a retry cannot fix
  (bad input, unsupported, not linked) in `adapter::permanent(..)`. Do not match on error text.
  Every file send ends within `common::SEND_FILE_BUDGET` (170 s, `common::within_send_budget`),
  under the outbox `SEND_TIMEOUT` (180 s), so a retry never runs next to an upload.
- **Our own content is `Author::Me`, on each network and each path.** Build messages and reactions
  from `Author::of(from_me, name, id)`. Each adapter also emits `Event::Identity { ids }` with its
  own network ids, and the daemon files content from them under `ME`. iMessage uses a flag only.
- **Reactions:** Slack allows more than one per sender, the others one
  (`Network::one_reaction_per_sender`). Emoji stay as the network spells them (Telegram `❤`
  without U+FE0F). The TUI compares them through `format::emoji_style`.
- **Polls are Signal only** (`MsgKind::Poll`, `Message::poll`, `docs/plan.md` 6.1). A vote with a
  lower `PollVote::count` than the stored vote changes nothing.
- **Note to self and Saved Messages are out of scope.** Each adapter ignores them.

The shared code is in `src/adapters/common/`, re-exported as an explicit list (`common::x`). Items
without a user outside `common/` stay private. Name a cached file only through `media_path`,
`save_attachment` or `avatar_path` (`extension_for` turns `media::DENIED_EXTENSIONS` into `bin`).
The list holds the types that `open` runs, mounts or follows: scripts, installers, the disk images
of DiskImageMounter (`dmg`, `img`, `iso` and more), Terminal files (`terminal`, `term`) and the
Finder location files (`webloc`, `afploc`, `atloc`, `nslloc` and more).
Write into the media cache only through a temporary file and a rename (`PartFile`, no `fsync`:
a lost file comes again). Temp files end with `.tmp` (`tuilibr::files`). Write state
files through `write_private`. Downloaded attachments get `quarantine` before the rename. Profile
pictures and avatars do not. Build rows with the constructors (`Message::new`, `Message::own`,
`Message::tombstone`, `Reaction::new`, `Attachment::new`, `Conversation::new`,
`Event::own_reaction`, `Event::own_tombstone`), never with struct literals. Adapter tests use the
helpers in `src/adapter.rs` (`start_and_shutdown`).

### Chat actions

- **Block and unblock.** `Command::Block` reports, blocks and deletes where the network can (Signal:
  a message-request sync, no delete), and the daemon forgets the chat. `Command::Unblock` lifts the
  block on the network, then the daemon removes the stored block (`schnattr unblock <id>`). On a
  network without `Network::can_block` (iMessage, Slack), the unblock removes the stored block
  without the adapter, so it also works while the account is unavailable.
- **Delete a chat** (`:delete`, `Request::DeleteConversation`, `daemon/deleted.rs`). Only a network
  with `Network::can_delete_chats` deletes. iMessage and Slack get `model::CANNOT_DELETE_CHATS`. A
  delete reports nothing. It is local first, under a marker in `deleted_chats` (`past_delete`,
  `docs/plan.md` 4.4 has the steps).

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
  the newest read message, never the full chat. A chat merge keeps the owed range of each side
  (`move_rest`). The daemon stops a network read marker at now, so a forged sent time cannot hide
  later messages.
- **The draft is the one row field that the TUI sets itself** (`Conversation::draft`,
  `Request::SetDraft`).
- **A refused send gives its text and its reply target back to the composer**
  (`actions::restore_unsent`), unless the user typed since or left the chat. A refused edit opens
  its edit mode again with its text (`actions::restore_edit`), only while normal mode still
  points at its message. iMessage cannot edit, so `e` refuses there (`Network::can_edit`).
- **The draft saves and the sends of one chat go out in order** (`Tasks::request_in_order` with
  the chat), so a draft save in flight cannot bring a sent text back. A save stays in
  `Drafts::unconfirmed` until the daemon answers. A list reload and a quit send every such draft
  again, so a daemon restart loses no typed text.
- **The TUI sends one `MarkRead` per push batch** (`events::after_pushes`). A chat that the network
  no longer lists refuses a send and `a` before the request (`actions::send::refusal`).

### TUI

Read `docs/plan.md`, section 5, for the look and the behavior of the TUI. Keep these rules:

- **Every daemon call goes through `tasks::request`.** `tasks::request_or_report` turns it into a
  `Msg` or a status line.
- **The user types every input in the omnibox** (`ui/composer.rs`). `App::mode()` derives the one
  `app::Mode`, and the drawing code picks the input, the hint and the mode block only from it. The
  draft is a `tuilibr::text_field::TextField` (`ComposerState::field`). Its keys come from
  `tuilibr::text_field::edit_for_key` (`keys::handle_composer_key`). Esc, Enter, the mode keys and
  the keys of `dispatch_key` come first.
  `ui/composer.rs` picks the one `frame::OmniboxView` (`composer::view`), and `frame::draw_omnibox`
  draws it. `frame::omnibox_rows` gives its rows. The command line, the finder query and the search
  query are `TextField`s too (`CommandLine::field`, `Find::query`, `Search::query`).
  `tuilibr::text_field::line_edit_for_key` gives their edit: the readline map without Up, Down and
  Ctrl-G. Ctrl-U clears, and Alt and a letter types the letter. Ctrl+G opens the draft in the editor
  of the user (`editor.rs`): the event loop lends the terminal through `Session::lend` of tuilibr,
  which holds the reader (`ReaderPause`), through `Session::lend_keeping`: a failed take-back keeps the edited text and
  the files that the picker chose (`LendError::value`), as for the file picker.
- **Only the user enters insert mode.** A chat opens in normal mode, with the focus on the
  timeline, after a notification, the finder or a search jump (`actions::open_anywhere`). Only a
  key (`i`, `r`, the modes that need typing) or a click into the composer row focuses the
  composer. A notification click, the finder and a search jump also leave a react, vote, edit or
  attach mode (`App::leave_hidden_mode`), as a click does. The one exception is a refused edit,
  which answers the Enter of the user (`actions::restore_edit`).
- **Change `App::convs` only through `App::update_convs`.** It sorts and keeps the selection by id.
- **A list answer can be older than the pushes before it.** While a list fetch runs, the TUI keeps
  the pushed rows and states and applies them over the answer (`App::pushed_during_reload`,
  `App::states_during_reload`). A resync during a fetch fetches once more.
- **The frame (`tuilibr::frame`, re-exported as `tui::frame`) knows no app type.** `ui/` fills
  its view structs and stores the returned rectangles in `App::hits`. The frame lives in the
  sibling crate `../tuilibr` (`docs/frame-refactor.md`), so a change of the frame is a change
  there. The pane titles of the maximal layout come from `ui/` (`frame::pane_box`), so the frame
  holds no title text.
- **In the maximal layout, a pane is the area inside its box** (`ui::panes`, `docs/plan.md` 5.1).
  Draw text, place pictures and store `App::hits` only inside it.
- **Network tabs and hidden contacts are a view only** (`docs/plan.md` 5.3). `App::tab` and
  `app::list::is_empty_contact` filter `App::sidebar_items()`. Use `App::selected_conv()`, never
  `app.convs[sidebar_sel]`.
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
- **The mention list follows the text** (`tui/mention.rs`). It comes from the text before the
  cursor. Only its selection and its Esc are state (`ComposerState::mention`), and an edit that
  changes the "@" token resets them. The composer keeps no mention ids: the daemon finds the
  mentions at send time. The list takes only names where the name or a word of it starts with
  the query (`find` tiers 1 and 2). It hides raw network ids (`ui::is_network_id`) and a name
  that two members share (`model::name_is_shared`), because the daemon mentions nobody there.
- **SIGHUP and SIGTERM quit through the normal path** (`tui::event_loop`), so a closed terminal
  tab saves the drafts. After a SIGHUP, the quit writes nothing more to the terminal. A failed
  read, draw or attach also saves the drafts before the loop ends (`fail_saving`).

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
  `#[expect(lint, reason = "...")]`, never a bare `#[allow]`. `[lints.cargo] unused_dependencies`
  denies an unused dependency. A module with submodules is `name/mod.rs`, never `name.rs` next to
  `name/` (`self_named_module_files`). Tests use `x.unwrap()` or `x.unwrap_err()`, not
  `assert!(x.is_ok())` (`assertions_on_result_states`). A closure that returns a future is an async
  closure (`async move |x| {}`).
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
                  own.rs, merge.rs (re-keyed chats, re-emitted messages), outbox.rs, receipts.rs,
                  deleted.rs, logout.rs, prune.rs (cache cap, backups, old gallery folders),
                  watchdog.rs, events/ (Event -> store -> ipc::Push: dispatch, sanitize,
                  annotations, sweep), handler/ (Request -> Response, one arm per group, ChatMedia
                  in pages.rs), tests/
src/store/        mod.rs (open, backup), schema.rs, conversations.rs, messages.rs (FTS5, LIKE for
                  short tokens), read_markers.rs, drafts.rs, outbox.rs, merge.rs, tests/
src/ipc/          mod.rs (framing), client.rs (60 s, PauseAccount 5 min under the 10 min of the
                  supervisor, Logout 15 min above it, Download 30 min, `Refused` for an error
                  answer), peer.rs, server.rs
src/tui/          mod.rs (run, event loop, reader, draw), app/ (App, list, question, hits, unread),
                  actions/ (what keys do, gallery.rs), ui/ (one file per widget, pictures.rs,
                  timeline/), images/ (mod.rs: the cache, the box copies, the decode jobs,
                  the stand-in icons), and
                  one file each: keys, events, tasks, start, backend, editor,
                  command, find, drafts, voice, attach, notify, format, compose. tests/
src/adapter.rs    Adapter trait, Command, Event, AdapterContext, permanent, test helpers
src/adapters/     mod.rs (build per account), common/, sqlite_files.rs, contacts.rs, <network>/
src/model/        Network, ConvId, Conversation, Message and the shared test rows (fixtures.rs)
src/              main.rs, config.rs, paths.rs, secrets.rs, macos.rs, prompt.rs,
                  hash.rs (fnv1a, stable across runs)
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
- **libsignal-service** comes unchanged through the presage pin (`bd40cb4` since presage `c16d00b`).
  Its keep-alive is `GET /v1/keepalive`, answered with `200 OK`. If the log shows a burst of closes
  with `code=1000`, suspect the keep-alive first.
- **TLS:** reqwest has no TLS provider of its own. `main` installs aws-lc-rs as the process
  default (`common::install_tls_provider`), and `slack::session::Api::new` calls it for tests.
  rustls 0.23.48 deprecates its ring provider, because ring has no post-quantum key exchange.
  presage pulls reqwest with aws-lc-rs, so aws-lc-sys (C) builds in each build.
- **TGS stickers** need the tuilibr feature `lottie`. Its renderer `tlottie` is a git source,
  pinned by rev in tuilibr, so `deny.toml` allows that one git URL. Any Telegram contact can send
  it data. The bounds: tuilibr refuses a TGS file above 64 KiB and a JSON above 4 MiB, a loop
  render stops after 500 ms and keeps the still (`docs/pictures.md` rule 10 of tuilibr, measured
  on 13 hostile stickers: at most 0.34 s for a still on a pool thread), `decode_caught`, and the
  decode only for a card on screen.
- **plist** stays at `=1.10.0`: 1.10.1 and later pull `quick-xml 0.42` next to the 0.41 of
  `phonenumber` (through libsignal-service). **jiff:** schnattr uses jiff 1 for its own dates
  and times (`TimeZone::system()`, which follows daylight saving time; features `std`,
  `tz-system`, `tzdb-zoneinfo`). grammers still needs jiff 0.2, so it stays as the second
  dependency `jiff_grammers` (`telegram/updates.rs`) until grammers moves to jiff 1. `deny.toml`
  skips `jiff@0.2` and `jiff-core@0.1` for that reason.
- **The frame and the picture module are the crate `tuilibr`** (`../tuilibr`, a path dependency,
  `tuilibr/docs/plan.md`). schnattr turns on its features `turbo`, `heic`, `jxl` and `sips`, so
  turbojpeg-sys finds the Homebrew libjpeg-turbo through pkgconf, and libjpeg-turbo and libheif
  link dynamically. `main` sets the app name with `tuilibr::pictures::names::set_app_name`, so the
  module names its temp files, its threads and its `SCHNATTR_*` variables after schnattr. A
  `#[cfg(test)]` item of the crate is invisible here. The tests of schnattr get the test helpers
  through the dev-dependency feature `test-support`.
  The time texts of the bar, the chat list ages and the media lengths come from `tuilibr::time`.
  `tui/format.rs` keeps the timeline texts (`fmt_when`, `day_label`).

### Daemon, store and IPC

- **Files are owner-only.** `main.rs` sets umask 0077 before anything else, and `Paths::ensure_dirs`
  makes the data and cache directories 0700.
- **Timers stop while the Mac sleeps.** `Instant` and `tokio::time` do not count sleep. For work by
  the day or the hour, compare `SystemTime` on a short tick (`daemon/prune.rs`, `TICK`). Slack
  Socket Mode compares both clocks (`socket.rs`, `slept`). The bar clock redraws at each full
  minute: the 100 ms tick compares the wall clock with `tuilibr::time::MinuteClock`.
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
  (`ipc::tests::hello_frames_keep_their_bytes`). `Request::Shutdown` stays variant 23 without
  fields, because `schnattr daemon stop` and the TUI send it to any build.
- **CLI requests check the build** (`cli::same_build`, `cli::OtherBuild`). `daemon_request` and
  the WhatsApp pairing send `Hello` first and refuse a daemon of another build. A login stops on
  that refusal. Only `stop` and the greeting of `schnattr doctor` reach any build
  (`daemon_request_any_build`). `schnattr daemon start` and `restart` use the start steps of the
  TUI (`tui::start::start_for_cli`, `restart_for_cli`). `restart` also stops a newer daemon.
- **`schnattr doctor` opens the store read-only** (`Store::open_read_only`). It does not create,
  migrate or stamp the store. A missing store and a store due for a migration are report lines.
- **A login without a running daemon holds `daemon.lock`** until the login ends, so no daemon
  starts the account without its new session. So each text about a held lock names both holders:
  a daemon or a `schnattr login` (`lock_within`, `tui::start`, `cli::folder_move`). A login that
  cannot take the lock stops. A login runs without a pause only when a daemon refuses the pause
  (`ipc::client::Refused`). The supervisor answers a pause, a logout and a shutdown only after a
  stuck adapter has stopped (a Signal import reads no command), so no login writes the files of
  an open account.
- **Only the daemon binary can send `Logout`, `Shutdown` and `SendFile`** (`ipc::peer`). A schnattr
  at another path is foreign, so only the SIGTERM stops an old daemon there. A connection runs at
  most 16 requests at a time (`ipc::server::REQUESTS_IN_FLIGHT`). A Download takes no permit, as a
  Shutdown does, so slow downloads block no send.
- **The daemon stores our own ids** (`own_ids`). Only a changed id set makes `Event::Identity` file
  the stored rows again, because that scan reads every row.
- **Unread count:** keep the predicate of `CONV_SELECT` the same as the partial index
  `messages_unread` (`conv, ts` where `from_me = 0`).
- **A busy store gets retries** (`busy_timeout`, `dispatch_retrying`). A handler that commits a
  first step must push on the retry too (`on_muted`, `on_merge` with `Daemon::merges_due`,
  `revive_parked`, `unpark`). `events::retrying_busy` holds the attempts and the pause.
  `dispatch_retrying` and the outbox worker (`outbox_finish`, `outbox_fail`) use it.
- **Store schema.** A schema change increases `USER_VERSION` and adds one step to `schema::migrate`,
  behind `if version < N`. `Store::open` first copies the store to `backups/before-v<N>.db`. When
  the step is correct, delete that copy by hand. schnattr refuses a store below `OLDEST_MIGRATED`
  and a store newer than the build. `store/tests/schema.rs` migrates the frozen DDL of version 7
  (`VERSION_7`), so each step must give the shape of `SCHEMA`.
- **Pushes:** `Conversation` rows follow 200 ms after messages (`docs/plan.md` 4.4). On broadcast
  lag, the TUI gets `Pushed::Resync`.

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
- A sent reaction or vote names its target author through `send::stored_author`, because a new
  link starts with an empty presage store.
- Group members get names from the local stores only (`names::stored_member_name`), else `short_id`,
  because Signal-Server rate-limits profile fetches.
- A body over 2048 bytes arrives cut. The full text is an attachment of the type
  `text/x-signal-plain`, and `convert::body_of` makes it the body (`media::long_text`).
- A sticker is `dm.sticker.data`, not an entry of `dm.attachments` (`media::sticker_pointer`).
  A pointer without a type gets `image/webp`. A GIF is `video/mp4` with the pointer flag `Gif`.
- The import replays the whole presage store at each start, and presage keeps no attachment
  files. So `media::attachment` takes a file that exists at its `media_path` and fetches nothing
  on the import. `o` downloads it. `media::long_text` takes a cached file, else it fetches up to
  5 MiB, because a cut body replaces the full stored body. A fetched long text goes into the cache
  too.
- A read receipt names the sent time of the message id (`send::sent_ts`), not the stored `ts`,
  because the store clamps a time more than one day ahead.
- A send refuses a file above `media::MAX_UPLOAD` (100 MiB) for good, before the read.
- A mention is U+FFFC in the body and a body range with the ACI of the member. A received range
  becomes "@name" (`convert::with_mentions`). Only a range that covers one U+FFFC counts, at most
  `common::MAX_MENTIONS` (100) per message, and each id gets one lookup. A mention name comes from the
  name cache and the local stores only (`Names::mention_name`), never from a profile fetch. Our
  own ACI gets our own name or number. A send and an edit turn each mention into U+FFFC and a
  `MentionAciBinary` range in UTF-16 units, and they set `required_protocol_version` to
  `MENTIONS` (`send::text_message`). The echo keeps "@Name". A PNI member stays plain text. The
  send puts a long body inline and builds no long-text attachment.

### Telegram

- The first message of a stranger can arrive without an access hash (`State::known_peer`). A chat
  that stays unknown is an error, never a silent success. `known_peer` marks its errors: a failed
  dialogs request is transient, and a chat that a successful refresh does not bring is permanent.
  Callers do not wrap the error in `permanent`. An unknown chat gives an owed read receipt up.
- A channel delete is a tombstone for each id, also for a message that the adapter does not
  remember (`updates::deleted_in`). Each channel counts its own ids. A delete without a channel
  names no chat. Its ids that the adapter does not remember go to the daemon as one
  `Event::DeletedSomewhere` with `updates::shares_message_ids`. The daemon tombstones the one
  stored row of each id outside channels and supergroups. It finds the chat with the first id,
  reads the other ids in that chat, and sends only the misses to one batch query over every chat
  (`Daemon::rows_deleted_somewhere`, `Store::messages_with_network_ids`). An id with two rows
  changes nothing, also when a row does not parse.
- grammers drops the missed messages of a `channelDifferenceTooLong`. So the backfill fills gaps
  first (`Progress::gap` in `telegram-backfill.json`), and gap messages go into `seen`. The import
  records a gap when a full first page does not reach the `newest` of the earlier run. A new
  message in a channel or a supergroup records one when its id jumps above `newest`
  (`Backfill::arrived`). DMs and basic groups share one id space, so only the import moves their
  `newest`.
- A read also clears the "marked as unread" flag (`clear_unread_mark`).
- grammers writes the update position (pts) into the session only in `sync_update_state`. The
  10 s flush tick calls `persist` only while no update waits (`biased` `select!`), and the error
  path of `serve` calls it too. So a dropped connection does not restart from an old position.
- A 403 RPC error is permanent (`send::rpc_error`), as is `YOU_BLOCKED_USER`.
- A complete dialog listing removes the chats that it does not name from
  `telegram-backfill.json`. `CHANNEL_PRIVATE`, `CHANNEL_INVALID` and `PEER_ID_INVALID` remove a
  chat from the backfill (`State::backfill_failed`). A later import or update adds it again.
- The adapter builds `SendMessage` and `SendMedia` itself for its own `random_id`
  (`send::sent_message`). `RANDOM_ID_DUPLICATE` means that an earlier attempt landed.
- After the import, small groups get member names from `messages.getFullChat`, one group per 2 s
  (`names::fetch_queued_members`, `through_floods`). Channels and supergroups give the count only.
- Static, animated (`application/x-tgsticker`, Lottie, extension `tgs`) and video (`video/webm`)
  stickers are attachments. GIFs and animated stickers load on import up to 2 MB and live up to
  20 MB. The import takes a cached file and fetches nothing, and a live edit fetches again, because
  it can replace the media. Other documents load only live (`media::fetch_now`). A nameless document with a picture
  type has the live cap `LIVE_DOCUMENT_LIMIT`. Only a real `Media::Photo` loads live at any
  declared size. An explicit download checks `common::check_explicit`, as on Signal and WhatsApp.
  A JPEG or PNG above `send::PHOTO_LIMIT` (10 MiB) goes out as a document. An upload error that
  wraps an RPC error goes through `rpc_error` (`send::upload_error`).
- A send and an edit link each mention whose member has an access hash in the session
  (`State::known_user`, `send::mention_entity`, UTF-16 units). The edit sends
  `messages.editMessage` itself (`State::edit_request`). The text keeps the "@". A mention inside
  the linked one before it and the other mentions stay text, without a request. `ENTITY_MENTION_USER_INVALID` and
  `ENTITY_BOUNDS_INVALID` are permanent. Only small groups list their members, so a supergroup or
  a channel gets no mentions.

### WhatsApp

- The TUI shows a TGS sticker as a picture after its still decoded, and it loops on screen
  (`motion::Route::Lottie`, by the mime or the `tgs` extension).
- WhatsApp sends the history once, to the first connection after the pairing. So the pairing runs in
  the adapter of the daemon (`Command::Login`, `Event::LoginCode`).
- After the first history sync chunk with a group, one `get_participating()` request per run
  gives every group its members (`names::fill_group_members`). Later announces take them from
  `State::members`.
- The history sync resolves a group participant through the LID store of the session
  (`canon_live`), so a synced row and a live row of one member have one form.
- A send refuses a file above `send::MAX_UPLOAD` (2 GiB) for good, before the read. An audio file
  with a caption goes out as a document, because WhatsApp audio has no caption.
- A chat picture is the full picture (`get_profile_picture(.., false)`), not the 96 px preview.
- Groups address most members by LID. A reaction key names the author of the target as the message
  arrived (`Origin::participant`), also from the stored `sender_id` after a restart.
- `names::member_numbers` gives a LID its number for the name only (no `lid_to_pn` entry, no merge).
  A LID without a name shows as `common::short_id` (`name_for`).
- A received revoke applies only from us, from the author of its target, or from a group admin
  (`convert::revoke_verdict`). The admins come from the group metadata of the run
  (`State::admins`), read once per group when the list is missing. The daemon checks the author
  of the tombstone again, so the adapter gives an admin revoke the author of its target.
- A download streams into a `PartFile` through `media::Capped`, which stops at the size limit.
  The whole file never sits in memory.
- A group send that the server refuses with 403 or 404 is permanent (`chats::not_a_member`).
- A chat delete and the read sync name the chat as the phone does (`send::wire_chat`), as the mute
  does.
- A received "@<user>" whose JID is in `mentioned_jid` shows as "@name", also in an edit
  (`convert::named_mentions`), for at most `common::MAX_MENTIONS` different JIDs. The name of
  the member list wins over `name_for`. A mention in a
  send or an edit (`send::edit_content`) names the member JID in the addressing mode of the group (`send::mention_jids`, through
  `in_mode`), so the member id keeps the phone number for the name lookup.

### iMessage

- Open `chat.db` read-only but never `immutable=1`, because immutable hides the WAL with the newest
  rows. Never read the `*KeyStore.db` files in `~/Library/Messages/NickNameCache`. They hold keys.
- A chat without messages stays (`session::kept_chats`), because "Keep Messages" in Messages
  erases old rows. A chat goes only when its row is gone, when it is filtered (a junk report) or
  when its messages are in `chat_recoverable_message_join` (Recently Deleted, macOS 13 or later).
  The import names every kept chat in `ConversationsComplete`.
- The poll moves each cursor and marker only after its work succeeded, so a busy `chat.db`
  loses no row.
- The TUI never opens a file under `~/Library/Messages`. That path is the `remote_ref`, and the
  `local_path` is a copy in the media cache (`media::cache_copy`), an APFS clone outside the cap.
- A send script runs at most 30 s for text and 120 s for a file (`TEXT_TIMEOUT`, `FILE_TIMEOUT`). A
  killed script can still send, so the retry can arrive twice.
- An SMS or an RCS direct chat sends through the SMS account. SMS and RCS groups are read-only
  (`send::target_of`, `send::can_send`). The osascript error redacts the participant, because the
  outbox logs and stores it.
- On each poll, `changed_rows` finds an edit or an unsend only for a row sent at most
  `updates::CHANGE_WINDOW` (16 minutes) before the newest seen change. `ORDER BY m.date` makes
  SQLite use the date index, because in `ROWID` order it scans the whole `message` table. Every
  `FULL_CHANGE_PASS` (15 minutes), one pass runs without the window. The edit floor is the newest
  seen change minus `CHANGE_WINDOW`, and minus `FULL_PASS_REACH` (24 hours) in the full pass, so
  an edit that syncs after a newer one still arrives. `State::changes_sent` reports each change
  once.
- The reads marker is the count and the `ROWID` sum of the unread incoming rows, which
  `message_idx_is_read` covers, plus `last_rowid` for a row that arrives read. `MAX(date_read)`
  read every read row on each poll.
- A group event row (`item_type` 1 to 3) makes the poll load the chats again and announce the
  changed chat with its members (`updates::reannounce`). A rename keeps the chat ids, so
  `refresh_chats` does not see it.
- The contacts stale check compares the mtime of each `AddressBook-v22.abcddb` and of its `-wal`
  file, because Core Data writes into the WAL until a checkpoint.
- `media::add_motion` copies the video of a Live Photo into the cache as `motion`: a QuickTime
  file with the transfer name stem of the still, as a second attachment row or as a file next to
  the still. No real Live Photo has confirmed the form yet. A video row leaves the list only
  when its copy became the motion.

### Slack

- `[accounts.slack.<name>]` is the account `slack.<name>`. An id can contain a dot, never a colon.
  The remote of a DM is the user id, not its channel (`State::remote_of`, `ims` in `slack.json`).
- `session::kind_of` sorts every Web API error code into permanent, auth and transient. A new
  permanent code changes the outbox, the backfill, the Socket Mode connect and `users.info`.
- A history request that answers `channel_not_found` marks the chat `unreadable` in `slack.json`
  (the Slackbot DM). The backfill and the catch-up skip it. A page or a live message clears it.
- After a sleep of the Mac, the Socket Mode drop, the first connect failure and its retry log at
  `debug`. Later failures log at `warn`, so a real outage stays visible.
- Socket Mode queues an event before its ack (`on_frame`), so a failed ack loses no event. A
  reaction outside `EMOJI` keeps its tone as `:name::skin-tone-N:`.
- `session::readable` drops the items of a list that do not parse, with one `warn` per list. A
  history page keeps the `ts` of every raw item (`HistoryPage::listed_ts`), so a page where no
  message parses does not end the walk. Only `has_more == false` ends it. A message that does
  not parse stays out of the store.
- A channel listing where no item parses fails, and a member listing where no item parses is not
  whole (`session::none_readable`). So the unlisted sweep never sees an empty list. A channel
  listing that dropped an item sends no `ConversationsComplete`.
- A failed newest page at the start leaves a gap up to now (`missed_until_now`), so the backfill
  fills it before the next reconnect.
- Only top-level messages and `thread_broadcast` count as incoming for the read poll
  (`moves_last_read`), because a read thread does not move the `last_read` of its channel.
- Channels and group DMs list their members through `conversations.members`
  (`names::channel_members`), with the user id as the member id. A channel above
  `MAX_CHANNEL_MEMBERS` (1000) or a listing that is not whole sends no members, so the stored
  members stay. A member that `users.list` did not bring shows its user id as the name. A send
  and an edit write each mention as `<@U…>` and escapes only the text between the mentions.

### TUI

`docs/plan.md`, section 5.6, has the details of the pictures.

- **Kitty clips only by a crop, and one picture has several places** (`pictures::kitty::screen`).
  A picture that is partly on screen shows a crop of its full copy in whole cell rows
  (`images::Cut`, `place_crop`). The TUI still limits its height. The engine sends a picture once,
  and only a new
  or a moved placement goes out (`Placing::Changed`). Each box gets its own copy (`Entry::copy_for`,
  `MAX_COPIES`). After a resize or a `terminal.clear()`, `ImageCache::screen_cleared` sends every
  picture again. A focus gain clears nothing: `ImageCache::focus_gained` sends the pixels again and
  keeps the budget count. `tui::draw` puts cells and pictures into one synchronized update
  (`backend::PictureOutput`, `tuilibr::terminal::synchronized`, which ends the update also after a
  panic). A flush sends at most 4 MB of new pixels (`EMIT_PASS_BYTES`). While `pictures_wait` is
  true, the tick draws again.
- **The start query picks the transfer medium** (`tuilibr::terminal::start::query`, called by
  `tui::query_start`): `t=t` (a temp file) in a local terminal, else `t=d`, and PNG over SSH.
  `SCHNATTR_KITTY_TRANSFER=direct|png|file` overrides it. The log names the medium at `info`.
- **The terminal evicts pictures without placement silently** (Ghostty at 320 MB, and herdr stores
  each picture twice). Then nothing shows. So `terminal_images::TERMINAL_IMAGE_BUDGET` (128 MB) and
  `shape::copies::MESSAGE_MAX_PX` (1024 px) stay far under that limit.
- **The copies come from `pictures::shape`.** A dimmed pane places a dimmed copy
  (`DIMMED_ALPHA`), because the cells cannot dim a picture: the list with `frame::Shade::Dimmed`,
  the chat header with `frame::draw_header(.., dimmed)`, and the timeline with `Shown::dimmed`
  (`ui::chat_dimmed`). Chat pictures have rounded corners
  (`chat_copy`, `CORNER_RADIUS`, `CHAT_INSET`). Two or more pictures make tiles (`tile_copy`,
  `layout::measure_tiles`, `layout::in_grid`).
- **Overlays cover the pictures.** The terminal draws a picture above the text, so `ui::draw` calls
  `ImageCache::cover` (`Placements::cover`) before the help box. Each picture goes under the
  cells, and the ground of `frame::dialog_box` (`frame::ground`, the OSC 11 answer) covers the
  pictures under the box. Without an OSC 11 answer, `cover` hides every picture. A popup that
  uses `Clear` needs `frame::ground()` as its background. A cell with a colored ground covers
  its picture, so no selected row ground may lie over a picture.
- **Kitty only, and the TUI says so** (`ImageCache::shows_pictures`). One start query asks the tty
  for the cell size, the foreground colour, the Kitty probe and DA1, in raw mode before the reader
  of the keys starts (`terminal::start::Start`). The tests answer for Kitty with a cell of
  10 x 20 px (`Start::for_kitty`, `Start::without_kitty`, feature `test-support`). Render tests
  read the placements (`ImageCache::placed`, `picture_colors`), not the cell colors.
- **Late terminal answers never reach the keys** (`tuilibr::terminal::answers::LateAnswerFilter`).
  crossterm reads a late answer as key presses. The reader thread of schnattr sends each event
  through the filter first (`tuilibr::terminal::spawn_filtered_reader`, `tui::forward_events`) and
  ignores the Kitty answers that it returns, because schnattr runs no self check. `AnswerKeys` drops
  each `ESC _ G` answer, because the pictures go with `q=2`. The owed Kitty answers and the owed OSC
  10 answer count apart, and a Kitty answer pays for no OSC 10 answer. The OSC 10 answer stays owed
  after DA1, because Ghostty 1.4 sends DA1 first. A held Alt+`_` comes back after `ANSWER_WAIT`. The
  filter has its tests in tuilibr. schnattr tests only its reader (`tui/tests/late_answers.rs`).
- **Decodes run on the rayon pool of the module** (`spawn_job`, `MAX_DECODES`), draw asks before
  layout asks (`ImageCache::size_for`). `decode_caught` must stay, because a panic in a rayon job
  ends the process. The module stops a `sips` run after 10 s (`SIPS_TIMEOUT`).
- **Videos and animations loop in the timeline** (`images/loops.rs`, `docs/plan.md` 5.6). A
  video shows its first frame (`motion::first_frame_of`), an SVG and a PDF their `sips` still.
  A TGS sticker of Telegram shows its first frame and loops through
  `tuilibr::pictures::motion::lottie` (`motion::sticker_still`, `motion::sticker_loop`), without
  ffmpeg.
  They count as pictures only after that still decoded (`ImageCache::is_picture`).
  `Attachment::is_image` stays the test of the gallery. The layout never starts a video decode:
  only the card of a video or a sticker on screen does (`ImageCache::ask_still`,
  `Route::waits_for_card`), so ffmpeg reads only a
  received video that the user scrolls to (the maintainer, 2026-11-19). A loop plays in the
  message picture and in each tile on screen, never in a dimmed pane, the header, the list or
  the more tile. The loops run on the shared player of tuilibr
  (`pictures::kitty::loops::player::LoopPlayer`, `LoopLimits { max_jobs: 4, max_loops: Some(4) }`),
  and a loop job starts only when no still decodes. A failed loop tries again when its box comes
  back on screen. The loop frames go out in the `Update` of `flush` before `Screen::write_frame`,
  so they share the sync, the cursor restore and the byte cap. The still copies take the Kitty ids
  below `LOOP_IDS_START` (2^31), and the player takes the rest. The event loop wakes at the next
  frame of a loop (`ImageCache::loop_wake`, `LoopPlayer::next_wake`). While stills wait for their
  transfer, the player holds the loops, and the 100 ms tick paces them. `images::motion::loop_source`
  picks the file of a loop. The motion of a Live Photo (`Attachment::motion`) loops in
  place of its still when its file exists. `sips` follows no external reference in a received
  SVG: no file, no URL, no external entity; it draws a red box in place of an external image
  (`loop_tests::sips_draws_no_file_that_an_svg_names`, checked by hand on 2026-11-19). Without
  ffmpeg and ffprobe (`Motion::tools` is `None`), a video stays a card, and only the stickers
  loop.
- **Only a panic on the UI thread restores the terminal**
  (`tuilibr::terminal::install_panic_hook_with` with `tui::MODES`). A panic of a worker goes to the
  log and prints nothing onto the screen. `terminal::Session` owns raw mode, the alternate screen
  and the modes. The picker gets the terminal through `Session::suspend` and `Session::resume`. The
  event loop deletes the pictures before the restore.
- **Render tests** drive `actions` against a fake daemon (`fixture_with_fake`), with `App::now`
  pinned. After an intended visual change, run `just snapshots` and read the `.snap` diff. When a
  test moves to another topic file, move its `.snap` file by hand.
- **Wide emoji:** ratatui 0.30 writes the trailing cell of a VS16 emoji (`❤️`) without a cursor
  move. A terminal that draws the emoji wide then smears the row. `tui::backend::WideCells` writes
  the trailing cells first. When `crossterm_alone_shifts_the_cells_after_a_heart_that_replaces_text`
  fails after a ratatui update, delete the wrapper and use `ratatui::init` again.

## Workflow for agents

- Before you start work, look at the open herdr worktrees. If one changes the same files or the
  same feature, do not start. Tell the user about the clash.
- Run `just check` after each change. If clippy has suggestions, run `just fix` first.
- To test daemon-side changes, start the TUI. It replaces a daemon from an older build by itself.
  `schnattr daemon restart` replaces a daemon of any build by hand.
- When the user must do something, give one small step per message. Wait for "done" before the
  next step. When the user must choose, ask one question with options. Mark the recommended one.

Git rules:

- You can always read git: `git status`, `git diff`, `git log`, `git show`, `git blame`.
- Unless the user asks for that exact step, do not commit, merge, rebase, reset, amend, stash, tag
  or push. Unless the user asks, do not use `git add`, `git rm`, `git checkout` or `git restore`.
- Exception: when the user approves a herdr-worktrees branch, `merge.sh` merges it. Directly after
  that merge, `docs.sh --merge` can commit the doc update.
- Doc edits, todo ticks and notes stay uncommitted. When the work is ready for a commit, stop.
  Report the changed files and a suggested commit message. The maintainer commits.
