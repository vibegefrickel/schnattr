# Fix plan after the review of 2026-10-27

This file lists the open bugs from the full review of 2026-10-27 and how they get fixed. Round
1 holds the fixes that need no decision from the maintainer. Four herdr workers do them in
parallel. Round 2 holds the items that need a decision first.

## Status

| Round | Worker | Branch | State |
|-------|--------|--------|-------|
| 1 | daemon and store | `fix/daemon-store` | merged (`31fbd16`) |
| 1 | TUI | `fix/tui` | merged (`062834a`) |
| 1 | Slack adapter | `fix/slack` | merged (`20dbab9`) |
| 1 | other adapters, CLI, packaging | `fix/adapters-cli` | merged (`5f4f69a`) |
| 2 | release recipes | `fix/justfile` | merged (`c43bef8`) |
| 2 | Telegram `random_id` | `fix/telegram-send-id` | merged (`3988836`) |
| 2 | quarantine attribute and fixed tick interval | `fix/quarantine-tick` | merged (`b4e1da9`) |
| 2 | history sweep and backups on logout | `fix/daemon-sweep-backups` | merged (`e96ede3`) |
| 3 | unlisted chats marked, unique outbox keys, store migration | `fix/unlisted-keys` | merged (`3513c85`) |
| 4 | a re-import of the original undid an edit (Signal import newest first) | main checkout | committed (`4b430b1`) |
| 4 | voice messages went to Music: audio opener in the config template and the README | main checkout | committed (`4b430b1`) |
| 4 | dependencies: `cargo update`, presage `aeaedf9`, the `plist` pin reason, the flaky Telegram test, the IPC stream without the deprecated split | `fix/deps` | merged (`6c45c9b`) |
| 4 | voice messages without controls: openers run apart from the terminal and take arguments, `"audio/*" = "mpv --force-window=immediate"` | main checkout | committed (`adda1ee`) |
| 5 | code review: tests split by topic, `daemon/supervisor.rs`, `slack/socket.rs` and `limiter.rs`, `cli/doctor/`, `model/`, comments trimmed, coverage 95.3 % | `review/*` (five workers) | merged (`951468b` to `ca90923`) |
| 6 | the architecture review of 2026-11-04 (four read-only reviews: process model and IPC, data flow and store, adapters and TUI, security), Round 1: the cache extension from the mime type, a handler panic answered and 16 requests per connection, retries for every event and sanitize of every text, delete markers through merges and failed sends in one write and thumbnails under the cap (store version 9), the daemon handover by SIGTERM and the TUI log, one notification per message and the first frame before the load, long transfers answered later and Signal panics reported and an osascript timeout | `r1-*` | merged (`78c3a77`, `5632c38`, `8e4e8d7`, `dffe05a`, `951ee44`, `796c21d`, `5465309`) |
| 6 | Round 2: a chat forgotten only after two listings a day apart (store version 10), the peer check for logout, shutdown and file sends | `r2-*` | merged (`68a30f8`, `74c2e4d`) |
| 6 | follow-ups: iMessage attachments from a cache copy, every download through a temporary file and a rename, the contacts reload under the watchdog, the connect and the first load as tasks, pushes kept on a store retry with early receipts and demoted files and balanced bidi marks | `f-*` | merged (`7a43a18`, `38246d3`, `3707096`, `eda4014`, `ff4e440`) |
| 7 | voice messages from schnattr (`docs/voice-messages.md`): the voice flag through the request, the outbox and the adapters, `m` records with ffmpeg in a RECORD mode, Signal voice notes, WhatsApp push-to-talk audio and Telegram voice documents with the duration and the waveform | `v-*` | merged (`b5cf506`, `a7e6a9b`, `890e8a9`) |
| 6 | the medium findings of the review (one dispatcher lane per account, pointer-only messages before the fetch, the arrival time next to `ts`, a connecting watchdog) | none | dropped by the maintainer on 2026-11-04, see the git history of `docs/maybe-another-review-plan.md` |

The maintainer decided the round 2 items on 2026-10-27 (see "Round 2: decisions").

## Round 1

### Worker 1: daemon and store (`src/daemon/**`, `src/store/**`, `src/ipc/server.rs`)

1. **The dispatcher drops an event on a store error** (`src/daemon/mod.rs:372`). The store
   gets an explicit busy timeout of 30 s (`SqliteConnectOptions::busy_timeout`). The
   dispatcher retries a failed `Event::Message` and `Event::Reaction` up to three times with
   a short pause. After the third failure it logs at `error` with the message id.
2. **Tombstones and edits take any sender** (`src/daemon/merge.rs:113-133`). A tombstone keeps
   the stored `sender`, `sender_id` and `from_me`. An edit applies only when `m.from_me ==
   old.from_me` and (`m.sender_id == old.sender_id` or `m.from_me`). A refused edit logs at
   `debug` and keeps the stored row.
3. **Send order breaks across outbox passes** (`src/daemon/outbox.rs:138-151`). A chat with a
   queued item that is not due yet gives out no later item. The rule lives in
   `Store::outbox_due` (SQL) or in a hold-back map that survives the pass.
4. **`outbox_done` and `delete_message` are two writes** (`src/daemon/outbox.rs:166-176`). One
   store method does both in one transaction, like `outbox_enqueue`.
5. **Buffered events come back after a logout** (`src/daemon/logout.rs:32-35`). The dispatcher
   drops events of an account that is logged out or removed, until `ResumeAccount`.
6. **The supervisor awaits a send on a full queue** (`src/daemon/mod.rs:581`). `stop` uses
   `try_send` and the 4 s timeout.
7. **One `accept` error stops the daemon** (`src/ipc/server.rs:43`). The server logs the error,
   sleeps 100 ms, and accepts again. Ten errors in a row still end the server.
8. **Receipt tasks have no timeout** (`src/daemon/receipts.rs:73-77`). Each gets the 60 s of
   `resend`.
9. **`flush_touched` warns every 200 ms on a push error** (`src/daemon/events.rs:335-338`).
   After a failure the next pass waits 2 s.

### Worker 2: TUI (`src/tui/**`, `src/ipc/mod.rs`)

1. **A failed send loses the text** (`src/tui/actions/send.rs:39-49`, `send_file`,
   `attach.rs:116`). On `Msg::Sent(Err)` the composer gets its body and reply target back,
   unless the user typed something new since.
2. **A TUI replaces a newer daemon** (`src/tui/start.rs:40-49`). The build id is
   `<size>-<mtime>`. A daemon with a newer mtime stays. The TUI then shows "a newer schnattr
   runs, restart this TUI" and stops the reconnect attempts. `ipc::mod.rs` gets the
   comparison helper with tests.
3. **The panic hook restores the terminal from any thread** (`src/tui/mod.rs:80-91`). The hook
   restores only on the main thread. On another thread it only calls the previous hook.
4. **One `MarkRead` per pushed message** (`src/tui/events.rs:257-266`, `app.rs:637-644`). One
   request per drained push batch, with the newest timestamp. `upsert_message` returns
   `false` for a message that stays out of the window.
5. **`open` processes stay as zombies** (`src/tui/actions/attachments.rs:159`,
   `src/tui/start.rs:95-102`). A thread waits for each child.
6. **`sips` has no time limit** (`src/tui/images/decode.rs:143-151`). It gets the 10 s limit of
   `qlmanage`.
7. **A reader thread error leaves the TUI without keys** (`src/tui/mod.rs:240-247`). The thread
   sends an error message to the loop. The loop shows it and quits.
8. **`Pushed::Resync` skips the account states** (`src/tui/events.rs:184-188`). The resync
   reloads the accounts too.
9. **`line_cache` grows without bound** (`src/tui/app.rs:275`). The cache keeps at most the
   loaded window.

### Worker 3: Slack adapter (`src/adapters/slack/**`)

1. **An upload holds the command loop** (`src/adapters/slack/mod.rs:198-207`). `send_file`
   answers `Reply::spawn`, like Telegram and WhatsApp.
2. **An upload timeout is permanent** (`src/adapters/slack/session.rs:386`). It stays
   transient.
3. **`admit` has no negative cache** (`src/adapters/slack/updates.rs:736-754`). A refused
   channel is remembered for one hour in a bounded map.
4. **The socket reader blocks on the event queue** (`src/adapters/slack/updates.rs:452-467`,
   `496-517`). The arm acknowledges and pushes to a local buffer. A separate arm drains the
   buffer into the queue. Pings keep their arm.
5. **Mention ids drive uncapped `users.info` calls** (`src/adapters/slack/convert.rs:225-253`,
   `names.rs:307-325`). At most 20 new ids per message. The `unknown` set is bounded.
6. **The `.part` file is not exclusive** (`src/adapters/slack/session.rs:457-490`). Each fetch
   writes its own temporary name and renames it.
7. **Media side tasks outlive the session** (`src/adapters/slack/import.rs:408-420`). They run
   under a `JoinSet` that the session drops.
8. **`kind_of` leaves permanent codes transient** (`src/adapters/slack/session.rs:81-131`).
   The reviewer named `too_many_reactions`, `too_many_emoji`, `bad_timestamp`,
   `invalid_timestamp`, `as_user_not_supported`, `org_user_not_in_team`,
   `message_limit_exceeded`, `slack_connect_file_link_sharing_blocked`, `is_inactive`,
   `user_is_restricted`.
9. **`missed()` stacks overlapping gaps** (`src/adapters/slack/import.rs:543-552`). A new gap
   merges with an overlapping one.
10. **`https_reaches_slack` needs the internet** (`src/adapters/slack/tests.rs:703`). The test
    gets `#[ignore]` with the reason.

Open doc question for the maintainer: `docs/slack.md` section 6.3 says that Socket Mode sends
only events of channels that we are in. The code says the opposite. The worker reports which
one holds.

### Worker 4: other adapters, CLI, packaging

Scope: `src/adapters/signal/**`, `src/adapters/imessage/**`, `src/adapters/common/mod.rs`,
`src/adapters/contacts.rs`, `src/secrets.rs`, `src/log_file.rs`, `src/prompt.rs`,
`src/cli/**`, `packaging/**`, `deny.toml`.

1. **Signal applies a delete or an edit from any group member**
   (`src/adapters/signal/convert.rs`). Before it emits a tombstone or an edit, the adapter reads
   the author of the target from the presage store (`store.message(thread, target)`). If the
   author differs from the sender, the adapter drops the event and logs at `debug`.
2. **iMessage misses reads of messages older than seven days**
   (`src/adapters/imessage/updates.rs`, `reads`). The poll asks without the seven-day bound.
   The worker checks the query plan with `EXPLAIN QUERY PLAN` and reports the cost.
3. **`secrets::delete` hides a locked Keychain** (`src/secrets.rs:67-74`). Only "item not
   found" (exit code 44) is `Ok(false)`. Every other failure is an error.
4. **Panic output of the daemon lands outside the log cap** (`src/log_file.rs`,
   `src/cli/mod.rs`). The daemon installs a panic hook that writes the panic through
   `tracing::error!`.
5. **`prompt_hidden` leaves `stty -echo` on after Ctrl-C** (`src/prompt.rs:52-59`). A guard
   restores echo on drop.
6. **The doctor refuses "yes"** (`src/cli/doctor.rs:54-57`). It uses `prompt::confirm`.
7. **`contacts::db_paths` hides a refused `Sources` directory** (`src/adapters/contacts.rs`).
   A refused `read_dir` counts as "not readable", and the doctor says so.
8. **`write_private` uses one fixed temporary name** (`src/adapters/common/mod.rs`). The name
   gets the pid and a counter, like `cache_picture`.
9. **The installer extracts into the target directory** (`packaging/install.sh.in`). It
   extracts into the temporary directory and moves the binary. `curl` gets
   `--proto '=https' --tlsv1.2`.
10. **`deny.toml` has a stale comment** about a missing license field.

## Round 2: decisions

The maintainer decided these items on 2026-10-27.

| Item | Decision | Done |
|------|----------|------|
| README, AGENTS.md and todo say "not published" and ship in the asset | The text stays until release day. Step 7 of the release list rewrites it. | docs/todo.md |
| `just publish` pushes the tag before the upload | Idempotent steps, the tag last. | `fix/justfile` |
| `brew services` daemon breaks the Full Disk Access model | Out of 0.1.0. | docs/todo.md |
| Browser downloads are quarantined | README gets the `xattr` note. | README.md |
| `rust-toolchain.toml` floats on `stable` | Keep stable, fix the AGENTS.md sentence. | AGENTS.md |
| Telegram sends can land twice after a timeout | Raw invoke with `random_id` from the key. | `fix/telegram-send-id` |
| Network listings and `channel_archive` delete local history | Spare pinned and drafted chats. | `fix/daemon-sweep-backups` |
| Every logout deletes `backups/` | Write the new backup first, then remove the older copies. | `fix/daemon-sweep-backups` |
| The Keychain items are readable by every process of the user | README gets the sentence. | README.md |
| The opener uses the mime type from the network | Downloads get the quarantine attribute. | `fix/quarantine-tick` |
| The Slack read poll runs only in quiet minutes | The tick fires at a fixed interval. | `fix/quarantine-tick` |
| `just tap` and `just pages` run `git add -A` in sibling checkouts | Depend on `dist`, add only the generated file, lazy version, token off argv. | `fix/justfile` |
| The pre-commit hook lints the working tree | Keep the tree, add `clippy.toml` and `rustfmt.toml` to the trigger. | `.githooks/pre-commit` |

## Round 3: decisions of 2026-10-28

| Item | Decision | Done |
|------|----------|------|
| A kept chat (pinned or drafted) can be an orphan on the network | Mark it: a `Conversation::unlisted` field, dimmed in the list, a note in the header, a refused send. An unpin or a cleared draft forgets it at once. The store moves to version 8 with a migration step and a copy in `backups/before-v8.db`. | `fix/unlisted-keys` |
| Signal deletes of messages outside the author record (the newest 100 000) pass | Keep the limit. Documented in AGENTS.md. | done |
| The `Msg::Accounts` answer of a resync can replace a newer `Push::State` | Keep it. The next push corrects it. | done |
| Two outbox rows of one account in one millisecond share the key | `outbox_enqueue` gives each row a key above the newest one of the account. | `fix/unlisted-keys` |

## Merge order

1. `fix/adapters-cli` (smallest, no shared files)
2. `fix/slack`
3. `fix/tui`
4. `fix/daemon-store`

Each merge runs `just check` on the rebased branch.

## Doc notes after the merges

- `docs/todo.md`: add the live checks for the restored composer text, the newer-daemon
  message, and the Signal delete from a non-author.
- `docs/slack.md`: resolve section 6.3 after the report of worker 3.
- AGENTS.md "Chat actions": note that a tombstone keeps the stored author and an edit needs
  the same sender.
