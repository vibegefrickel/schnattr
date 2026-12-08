# schnattr todo

`docs/plan.md` has the details in its section "Status".

## Handoff

- Date: 2026-12-07
- Commit: bee2180226c177f652804f214fd9eca149b31887
- Done (`375a803`): a picture row that is partly on screen shows a Kitty crop of its visible
  rows (`images::Cut`). A partly visible loop shows its still.
- Done (`bee2180`): the help box covers only the pictures under it (`ImageCache::cover`, OSC 11
  ground). The loop tests follow the tuilibr audit, the gallery tests wait for the folder job
  (`Fake::settle_until`), and serde_json 1.0.157 fixes RUSTSEC-2026-0649.
- Done (2026-12-07, uncommitted): a full `cargo update` of 10 crates.
- Done (2026-12-08): the maintainer scrolled pictures, and the crop works. The help box covers
  the pictures correctly. Videos, GIFs and Telegram stickers loop. All of these work in herdr and
  in plain Ghostty. A draft survives `just install` and a daemon restart. The composer keys and
  Ctrl+G work, also an editor that quits with an error. `schnattr doctor` reports correctly.
- Done (2026-12-08): `schnattr daemon start` and `schnattr daemon restart`
  (`tui::start::start_for_cli`, `restart_for_cli`). After `just install` and a
  `schnattr daemon restart`, the new contact name shows.
- Open (agent): nothing. The WhatsApp `SEND_FILE_BUDGET` gets no test: it is one
  `tokio::time::timeout`, and a test needs a fake `Client`.
- Open (user, from 2026-11-28): run `just install`, then do the live checks of item 6 in "Next
  steps". No audit fix ran against a live network.
- Open (user): the `c16d00b` build runs from 2026-11-26 14:14. It migrated `signal.db`, and the
  Signal import and the live receive worked. The copy before the migration is in Time Machine
  (local snapshot 2026-11-26 13:33). Send a Signal text and a picture, and do the Wi-Fi-off
  `:delete` check. One day later, run the keep-alive checks for `c16d00b`. The XDG move ran.
  Delete `backups/before-xdg-move.db` when all runs well.
- Open (user, from 2026-11-20): send one iPhone Live Photo over iMessage. Do the live checks for
  the three accounts, Telegram, Signal, WhatsApp and "Every network".
- Done (2026-12-07, uncommitted): the third audit. Its 27 fixes cover all networks, the daemon,
  the store and the TUI. `just check` passes with 1 561 tests. No fix ran against a live network.
  Live checks, in this order:
  - WhatsApp: a contact deletes their own message (it goes). A group admin deletes the message of
    a member (it goes). A big file download keeps the daemon memory flat.
  - Telegram: close the lid for one night, then make sure that the edits and deletes of the night
    arrive. Send a photo into a group that forbids media: the send fails at once.
  - iMessage: a chat whose messages expired stays in the list. On 2026-12-08 no stored chat
    had lost its messages in `chat.db` yet (14 stored chats, all with messages). The store never
    had the 19 empty chats of `chat.db`. Their last reads are from 2025-11-29 or older.
  - Slack: send a file as a thread reply.
- Health: `just check` passes on HEAD with tuilibr `b3fb306`: 1 516 tests (1 skipped). No
  worker is live.

## Open work

### Next steps (from 2026-11-11)

1. Do the "Pictures" and the "TUI of 2026-11-07" checks below with the installed build. On
   2026-11-07 the status bar, the omnibox, the chat list, the chat header, the pictures and the
   day rules changed, and the adapters started to announce group members as names. Of these
   changes, only the pane switches (2026-11-09) and ten scrolls under herdr (2026-11-11) ran in a
   real terminal. Restart the daemon once, so the member names come. For full-size WhatsApp group
   pictures at once, stop the daemon. Then delete the WhatsApp `avatars/` cache and
   `pictures.json` (see the WhatsApp checks).
2. Continue the live checks. On 2026-11-03 the maintainer did the TUI checks and the Signal checks
   with a partner. The maintainer also tested the voice message in mpv, the Signal send with Wi-Fi
   off, and the `:delete` refusals of iMessage and Slack. The maintainer skipped iMessage and
   Telegram "Every network" for now. The next groups in order are Slack (alone) and the Signal
   extras (`:block`, `:delete`, a member's edit, an old iMessage read). Then come WhatsApp (needs a
   partner) and the rest.
3. On 2026-11-18 the tree has 1 766 tests (9 skipped), and `just check` passes. The last
   coverage run, on 2026-11-04, gave 94.9 % of the lines (see "Known limits"). Store version 10
   is in daily use from 2026-11-04, and the maintainer deleted its backup copy.
4. The Signal keep-alive watch of presage `aeaedf9` passed on 2026-11-07 (see below). On
   2026-11-24 schnattr moved to presage `4b81740` (libsignal-service `7a75267`). Signal-Server
   now refuses an attachment upload without its size, and `7a75267` sends it. That move gets the
   same one-day watch. On 2026-11-26 schnattr moved to presage `c16d00b` (libsignal-service
   `bd40cb4`), before the `4b81740` watch ended. The watch of `c16d00b` replaces it.
5. schnattr uses grammers 0.12 since `b3c175c` (2026-11-19).
6. The audit of 2026-11-28 found 27 defects. The commits `88c666e` to `116a942` fix all of them.
   No fix ran against a live network yet. Do the live checks of the changed paths first: a
   Telegram night with the lid closed (the gap backfill) and a WhatsApp caption edit. On
   2026-12-08 these passed: a Signal restart wrote no file into the media cache, `schnattr doctor`
   reports correctly, and `schnattr login signal` refuses a daemon of an older build.
   The second audit of 2026-11-28 is fixed in `94dd5bd` to `8478440`. Its live checks:
   - Edit one iMessage within 15 minutes after the send. The edit shows within a few seconds.
   - Rename an iMessage group on the phone. The chat title changes without a restart.
   - Add a contact on the Mac. On 2026-12-08 the daemon reloaded the book, but the iMessage chat
     kept the number. A restart shows the name. See "Known limits".
   - Send a Telegram photo above 10 MiB. It arrives as a document.
   - Send a WhatsApp audio file with a caption. It arrives as a document with the caption.
   - Click a notification while an edit is open. The chat opens in normal mode.

### Code

The reviews of 2026-11-07 and 2026-11-09 are done, and the commits `5844bdd`, `fc774d2`,
`ee9ee31` and `3b7c73a` split the large files. The git log has the details. Two shared modules
are in the tree:

- The screen frame is the crate `../tuilibr` (`tuilibr::frame`, re-exported as `tui::frame`).
  `tuilibr/docs/plan.md` is the master of the plan, and `docs/frame-refactor.md` points to it.
- The picture module is `tuilibr::pictures` of the crate `../tuilibr` since 2026-11-19 (phase 3 of
  `tuilibr/docs/plan.md`). A change of the module is a change in tuilibr. `docs/plan.md`, section
  5.6, has the details of its use. The self check of the Kitty placements (`Screen::with_self_check`,
  `pictures::kitty::answers`) stays off, because schnattr loses no picture in herdr (ten scrolls,
  0 missing, 2026-11-11). If it ever loses pictures, turn the self check on and feed the crossterm
  events through `AnswerKeys`, as phewr does.

Open code items:

- `ImageCache::sizes` and `forgotten` have no prune. They hold about 50 bytes per picture key, so
  10 000 pictures in one run take about 1 MB. The maintainer accepts this.
- "Known limits" names one code change that waits for a reason: the Signal profile picture
  refresh through a presage patch. The Telegram tombstone without memory (`4c81793`) and the
  WhatsApp `get_participating()` call (`e1d5609`) are done.
- The open questions of the shared frame (a shared `age`, a shared list scroll) are phase 4 of
  `tuilibr/docs/plan.md`.

### Live checks

schnattr is not published. The maintainer is the only user, on one Mac. schnattr migrates a store
from version 7 or later and refuses an older one. In that case, start again or restore a backup.

Do the checks with a build of the current `main` (`just run`). When an item works, tick it. If an
item fails, write the problem under it.

#### Start, daemon and CLI

- [x] Leave one daemon running for two nights with the lid closed. `backups/` gets one new file
      each day.
- [x] When `daemon.log` grows past 10 MB, it moves to `daemon.log.1`. It did on 2026-11-12 at
      10 485 837 bytes, and both files are 0600.
- [ ] `:logout`: use it only on an account that you can link again. Select a chat of the
      account. Type `:logout` and answer `y`. The omnibox says what the network did. The
      chats of the account go away, and the tab shows "not linked". Then run
      `schnattr login <account>`.
- [x] `ctrl+b` hides the list and shows it again.
- [x] A message that is taller than the chat: select it. `j` and `k` scroll through it by half a
      screen, and then move to the next or the previous message. The wheel does the same.
- [x] The hidden prompt (`schnattr login slack.<name>` or the Telegram 2FA password): a pasted
      token arrives as one piece, and after Ctrl-C the terminal echoes again.
- [ ] `schnattr logout` with a locked Keychain reports the item that is still there. Tests cover the
      text (`cli::logout`); the live check is the refusal of a really locked Keychain.
- [ ] Pin a Telegram or Slack chat. Then leave or archive it on the phone. The list dims the
      chat with the marker, the header says "not on Telegram any more", and enter shows the
      refusal. After an unpin, the chat goes away at once.

#### Pictures (the Kitty engine of 2026-11-08 and the picture module of 2026-11-09)

- [x] A message with 2 to 6 pictures shows square tiles, 3 per row, with small even gaps. A message
      with 7 or more pictures shows 5 pictures and a sixth tile: the sixth picture dimmed, and
      `+N more` on a black ground (no border since 2026-11-18). A single picture keeps its aspect.
- [x] Under herdr: scroll the list over several pages, then a timeline with pictures. Change the
      focus between the list and the chat, and open and close the help (`?`). No picture goes
      away, the list pictures dim and come back, and no text shows under an old picture. On
      2026-11-09, pictures went away under herdr and stayed in plain Ghostty. On 2026-11-11, with
      the picture module, ten scrolls under herdr lost 0 pictures. The focus change and the help
      are still open.
- [x] Terminal memory: in Activity Monitor (Memory), note the memory of Ghostty and of herdr before
      the start, after a chat shows, and after a scroll. `footprint -p <pid>` gives a byte count.
      On 2026-11-16, plain Ghostty 1.4: 399 MB before, 605 MB with a chat of pictures, 660 MB
      after a scroll, 365 MB after the quit. Most of the growth is IOSurface (93 to 280 MB). Ghostty
      gives the memory back, so there is no leak. No comparison with the build before `e5e85da`.
- [x] Resize the Ghostty window. The pictures come back.
- [x] An own message with one picture: the picture touches the right edge of the chat. A picture
      of another person touches the left edge.
- [x] Switch to another app and back ten times while a chat with pictures shows. The pictures stay,
      and the memory of Ghostty does not grow with each switch.
- [x] An iMessage group: the header count includes us (a group of 4 people says 4).
- [x] In Terminal.app: the list has no empty picture column, the header has one row, and the
      status line names the Kitty graphics protocol once.
- [x] The chat pictures and the stand-ins have rounded corners, also in the dimmed list.
- [x] Start the TUI in Ghostty without SSH. At `info`, the log says "Pictures go to the terminal
      as temp file (t=t)."
- [x] A HEIC photo in a chat shows upright, in its colors.
- [x] A chat with a HEIC contact photo shows that photo in the list and in the header.
- [x] Switch the herdr pane, the herdr tab and the Ghostty tab while a chat with pictures shows.
      The pictures come back after each switch. This passed on 2026-11-09.

#### Maximal layout and late answers (2026-11-16)

- [x] In plain Ghostty 1.4, start schnattr three times. Each start logs "Pictures go to the
      terminal as temp file (t=t)", and the omnibox stays empty.
- [x] Press `B`. The list and the chat sit in rounded boxes titled "Contacts" and "Chat". The box
      with the focus is green, the other one is dark gray. The rule under the chat header ends
      in `├` and `┤`. `B` again gives the minimal layout.
- [x] In the maximal layout, the pictures of the list, the header and the timeline stay inside
      their boxes. A click on a chat in the list opens that chat. `/` titles the right box
      "Search".
- [x] Below 60 columns, the boxes stack. `ctrl+b` gives the chat box the full width.
- [x] Set `layout = "maximal"` in `config.toml`. schnattr starts in the maximal layout.

#### TUI of 2026-11-07

The status bar, the omnibox, the two-row list and the day rules exist only in the render tests
so far. Look at them in a real terminal, in herdr and at 60 columns.

- [x] `S` on a message with two files: both land in `~/Downloads` under the names of the sender.
      `S` again adds ` 2` before the extension. A file that is not downloaded downloads first. On
      a message without a file, the status line says "No attachment to save".
- [x] The status bar sits directly under the list and the chat. The mode block changes color
      with the mode (NORMAL red, INSERT green, FILTER and SEARCH blue, COMMAND yellow). The
      tabs follow the mode block, and the current tab is bold on a dark gray ground, not a
      colored block. At the right are the chat, the unread total and the clock, then the bell
      and the daemon icon at the edge. Two spaces set the parts apart, not dots.
- [x] The omnibox shows one thing at a time: a question, the input of `:`, `/` or `f`, the
      status text, or the draft. A long draft grows it up to eight rows, and the chat keeps
      four rows.
- [x] The TUI dims the pane without the focus, and its pictures too: the message pictures,
      the tiles and the header picture of a dimmed chat get the dimmed copy (2026-11-16).
- [x] On every tab, each chat has two rows. The picture or the generated stand-in (a colored
      disc with one person, two for a group) is at the left. The first row has the name, with
      the unread pill at the right. The second row has `󰭹  4 days ago`, with the marker icons
      at the right edge. The second row of the selected chat stays readable, with and without
      the focus, and its network glyph has no colored block there. The finder (`f`) keeps
      one row per chat.
- [x] The list takes three tenths of the width, at least 36 columns and at most half. At 80, 120,
      160 and 220 columns, the TUI cuts the names and the ages with `…` where they do not fit. The
      pill and the icons stay at the right edge.
- [x] The chat header has four rows with the picture or the generated stand-in. Row 1 is the
      name. Row 2 is the same second row as in the list, with the red details (read-only,
      gone) before the icons. For a group, rows 3 and 4 show `38 participants: …` with the
      most recent writer first. Below 24 columns of chat area, the header is one row.
- [x] The member rows name every member, not only the writers. Test a WhatsApp group (the family
      group has 12 members), a Signal group and a small Telegram group, each after one daemon
      restart. The count is the full count. Nobody appears as a raw id. The daemon log has no
      FLOOD_WAIT and no Signal rate-limit line after the start.
- [x] The stand-in in Kitty: the corners of the disc show the terminal background. The colors are
      muted and differ between chats. The disc stays whole on the selected row and in a dimmed pane.
      Two chats with the same title on one tab both show their disc.
- [x] A chat with a picture shows it in the list and in the header at the same time. Both stay while
      you move through the list. A small picture (a WhatsApp preview) fills its box.
- [x] The timeline shows a dim rule with the day above the first message of each day of the
      last week (`Today`, `Yesterday`, `last Tuesday`). An older day has no rule. A chat with
      more than 30 loaded messages on one recent day gets a rule for each hour
      (`Today, 14:00`). The rules do not break `j`, `k`, the mouse or the unread "new"
      rule.
- [x] `:notify` silences the notifications of this run: the bell is red and crossed out (`quiet`
      with text icons), and a message shows no notification. `:notify` again brings them back.
- [x] Below 60 columns, the list sits above the chat, and the mode block is one letter.
- [x] At 60 and at 40 columns, the clock and the icons at the right edge of the status bar stay
      whole. Fewer tabs show, and they scroll with `H` and `L`: the current tab always shows.
- [x] The list pictures and the stand-ins dim while the chat or the composer has the focus. When
      the list gets the focus, they are bright again at once. No old picture stays on screen
      after the change.
- [x] Set `gallery = "open -na Ghostty.app --args -e /Users/<you>/.local/bin/phewr"`. Then:
  - `o` on a picture in a chat with many cached pictures and videos: phewr opens in a new
    Ghostty window with that picture selected, in the order of the chat.
  - `o` on a message with several pictures: the first picture of the message is selected.
  - `o` on a video: the gallery opens with the video selected.
  - `o` on a picture that is not in the cache: the omnibox says `Downloading …`, then the
    gallery opens.
  - Press `o` twice fast: one gallery opens, with no alert.
- [x] `o` on a PDF, a voice message and a zip: each opens in Quick Look at once, and esc closes
      it. The TUI keeps the keys after that.
- [x] Without `gallery` in the config, a picture opens in Quick Look, and a video plays in mpv
      (2026-11-17: `qlmanage -p` ends with an exception on a video).
- [x] One day after an open, the daemon log has `removed N old gallery folders`. Seen on
      2026-11-13 and 2026-11-14.

#### Signal keep-alive (one day with the current build)

Signal uses the keep-alive of upstream libsignal-service. After one day, run these commands.

```sh
L="$HOME/.local/share/schnattr/daemon.log"
perl -ne 's/\e\[[0-9;]*m//g; print "$1 $2\n" if /^(\d{4}-\d\d-\d\d).*websocket closed code=(\d+)/' "$L.1" "$L" 2>/dev/null | sort | uniq -c
perl -ne 's/\e\[[0-9;]*m//g; print "$1\n" if /^(\d{4}-\d\d-\d\d).*signal receive loop failed/' "$L.1" "$L" 2>/dev/null | sort | uniq -c
grep -c "response code for keep-alive not successful" "$L"
grep -c "failed keepalives" "$L"
```

- [x] `code=1000` is 0 or at most 2 for each day. A burst of `code=1000` closes is the failure.
      presage `6f63079`, 2026-10-27 to 2026-10-30: 0 per day.
- [x] `code=1001` is at most about 10, and `signal receive loop failed` is at most about 60 for
      each day, with no burst. presage `6f63079`: at most 8 closes and 25 failures per day.
- [x] `response code for keep-alive not successful` is 0, and `failed keepalives` is at most 1.
      presage `6f63079`: 0 and 0 since 2026-10-27 (two older `failed keepalives` lines are
      from 2026-10-10 and 2026-10-20).
- [x] Run the three checks again one day after the move to presage `aeaedf9`.
      2026-11-04 to 2026-11-06: `code=1000` 0 per day, `code=1001` at most 8 per day, the
      receive loop failed at most 24 times per day, `not successful` 0, one `failed
      keepalives` line (2026-11-05).
- [x] Run the three checks after the move to presage `4b81740`. 2026-11-24 to 2026-11-26:
      `code=1000` 0, `code=1001` at most 6 per day, the receive loop failed at most 37 times per
      day, `not successful` 0, `failed keepalives` 0. The log does not show which build ran.
- [ ] Run the three checks again one day after the move to presage `c16d00b`.

If `code=1000` comes back in a burst, libsignal-service needs its own keep-alive patch again,
in `vendor/libsignal-service` with a `[patch]` entry. The old patch is not in the git history
any more: the history starts with the squash of 2026-11-04.

#### WhatsApp send id

- [ ] Send a message. Cut the network before the message gets its tick. Let the outbox send
      it again. The other side gets the message once.

#### Every network

Do these checks on Signal, iMessage, Telegram, WhatsApp and Slack. iMessage cannot react, edit,
delete or reply.

- [x] Signal: send a file (`a`), react, edit, delete. The other side sees our read receipt.
- [x] Signal: edit a message in schnattr. Then restart the daemon. The edit stays (the import
      of an earlier build listed the edit before its original and lost it).
- [x] Signal: open a voice message with `o`. mpv plays it (`[open]` in the config), and Music
      does not get it.
- [ ] iMessage: receive a text and a picture. Send a text and a file. Do this in a direct chat
      and in a group.
- [ ] Voice messages: record one with `m` in a Signal, a WhatsApp and a Telegram chat. The
      other side sees a voice message with its length (and the waveform on WhatsApp and
      Telegram). In an iMessage and a Slack chat, the other side gets an audio file that
      plays. The first `m` makes macOS ask for the Microphone.
- [ ] Telegram: receive a text and a picture. Send a text, a reply and a file. React, edit,
      delete. After we read the chat in schnattr, the phone shows it as read.
- [ ] WhatsApp: receive a text and a picture. Send a text, a reply and a file. React, edit,
      delete. The other side sees blue ticks.
- [ ] Slack: receive a text and a picture. Send a text, a reply in a thread and a file. React,
      edit, delete.

#### Signal

- [ ] Send a picture with presage `c16d00b`. It arrives. With `aeaedf9`, Signal-Server refused
      each upload: `query param uploadLength must be greater than 0` (2026-11-24).
- [ ] Turn Wi-Fi off. Send a text, then `:delete` it. Turn Wi-Fi on. The text never arrives.
- [x] Send a message over 2048 bytes from the phone. schnattr shows the full text and no file.
      An edit of that message shows the full new text.
- [x] Stop the network for a long time while a send waits, for example with Wi-Fi off. When the
      network is back, the message arrives once.
- [ ] Use `:block` on a contact. The phone shows the contact under Settings > Privacy >
      Blocked. `schnattr blocked` lists it. `schnattr unblock signal:<aci>` removes the block.
- [ ] Use `:delete` on a chat. The chat goes away here. Write down whether the phone also
      removes it.
- [ ] In a group, a member deletes or edits their own message: schnattr follows. The log has no
      "dropped a delete or edit" line for it.
- [ ] Read an iMessage chat on the phone whose newest message is older than a week. The unread
      count in schnattr goes away within a few seconds.

#### Telegram

- [x] A new chat from a stranger, without a restart of the daemon: `:block` in the list works. The
      chat goes away here and on the phone.
- [ ] Read a chat in schnattr that the phone shows with a dot ("marked as unread"). The dot
      goes away on the phone.
- [ ] Log out and log in again. Test the QR login, the 2FA password, the dialogs and a send. The
      session survives a daemon restart.
- [ ] The reactions of other people show in a direct chat, a small group and a big group
      ("+N more"). A reaction that someone takes back goes away.
- [ ] Use `:delete`. The history also goes away on Telegram.
- [ ] Send a message. Cut the network before the answer arrives. Let the outbox retry. The
      other side gets the message once. The echo arrives, or the catch-up brings the message
      after a `RANDOM_ID_DUPLICATE` answer.
- [ ] Send two files from one picker batch with a reply target. Both arrive, as replies. Tests cover the
      reply target of each file (`tui::tests::chat_actions`, `daemon::tests::outbox`).

#### WhatsApp

- [ ] Read a chat in schnattr. The contact sees blue ticks. The log has no
      "whatsapp: read receipts:" warnings.
- [ ] Chat pictures arrive a few minutes after the daemon starts, also for groups. A changed
      picture updates. A group picture fills the header box. Until the build of 2026-11-07,
      the adapter fetched the 96 px preview. To get the full pictures at once, stop the
      daemon. Then delete `~/.cache/schnattr/media/whatsapp/avatars/` and
      `~/.local/share/schnattr/accounts/whatsapp/pictures.json`.
- [ ] Use `:delete`. The chat also goes away on the phone. On a LID-migrated account, the delete
  goes to the LID chat (`wire_chat`, 2026-12-07). Read a chat in schnattr: the phone clears its
  unread count.
- [ ] Use `:block` on a contact. The phone shows the block. Use `:block` on a group. We leave
      the group.
- [ ] In a one-to-one chat on a LID, a reaction reaches the phone. The read state of the phone
      shows in schnattr. See "Known limits".
- [ ] After the next pairing, our synced messages show their real ticks (`synced_delivery`).
      Until then, our older synced messages show one tick.
- [ ] In a group, another member edits their message. schnattr shows the edit. If the log has
      "refused an edit" at `info`, the LID and the phone number of that member differ: map them
      in `merge::same_author`.

#### iMessage

- [x] Use `:delete`. schnattr answers "this network cannot delete chats" and changes nothing.

#### Slack

- [x] Use `:delete` on a Slack chat. schnattr answers "this network cannot delete chats" and
      changes nothing.
- [x] Close the lid for a night on battery. The next morning, the log has no `info` or `warn`
      Socket Mode lines for the short wakes. The catch-up brought the missed messages.
      Night of 2026-11-02: passed. A catch-up request in a dark wake without network still logs
      at `warn` ("catch-up of …: connection error"). If it stays noisy, lower that to `debug` like
      the Socket Mode drop after a sleep.

## Dependency updates

There is no CI and no release. Do these steps on the maintainer machine before a dependency
update and from time to time.

1. Look for a newer presage revision. If there is one, examine the safety-number hook again.
   See "Known limits". Take a new revision only after the one-day Signal keep-alive watch of
   the current one passed. Then one watch tests one change. Before a new revision, read its
   `presage-store-sqlite/migrations`. A new migration makes the step one-way, because an older
   build refuses a store that a newer build opened. Keep a copy of `accounts/signal/signal.db`
   from before the first start.
2. Look for newer versions of whatsapp-rust and grammers. Read their changelogs for protocol
   changes. Run `just outdated` and `just deny`.
3. Run `just check`. Then run `schnattr doctor`. Send and receive one message on each network.
4. Review later: `deny.toml` ignores RUSTSEC-2026-0459 (the bundled SQLite of `libsqlite3-sys`
   0.36). The fix is 0.39, but sqlx 0.9.0, diesel 2.3.14 and presage cap the version. When all
   three allow 0.39, run `cargo update -p libsqlite3-sys`. Then delete the ignore entry.
5. `jiff_grammers` (jiff 0.2) stays until grammers moves to jiff 1. schnattr names the jiff type
   of grammers once, in `telegram/updates.rs`. Its own code uses jiff 1. `plist` stays pinned against a second `quick-xml`. The four git
   dependencies are pinned by rev or tag. The round of 2026-11-19 (`b3c175c`) lifted grammers to
   0.12.

Each change to the store needs a migration step (AGENTS.md, "Store schema").

## Network limits

- iMessage cannot react, edit, delete, reply, mark read or block (AppleScript).
- Slack has no read receipts and no block for users. Its logout cannot revoke the app token.
- Telegram shares the read state. When you read a chat in schnattr, Telegram marks it read, also
  with `read_receipts = "never"`. The README says so.

## Known limits

- A new or renamed contact in macOS Contacts shows only after a daemon restart. The daemon
  reloads the book within 5 minutes (`CONTACTS_CHECK`), but no adapter announces its chats
  again. Only the iMessage adapter keeps its chats in memory. The other adapters keep no chat
  list. The maintainer accepts the restart (2026-12-08).

- The member rows of the chat header have gaps. Telegram channels and supergroups give the count
  only (the adapter never calls `channels.getParticipants`). A Telegram group that a live update
  shows for the first time in a run gets its names at the next start. A Signal member without a contact, a Contacts entry
  or a stored profile shows as a short id. This lasts until a message of that member resolves the
  profile.
- Contacts photos that only iCloud holds do not show. The address book database marks them as
  `ZIMAGETYPE = 'PHOTO'` without data. Only the Contacts framework loads them. schnattr reads
  the database only.
- Telegram fills a hole after a sleep through the backfill: gaps first, one page of 100 every
  1.5 s, a pass every 5 minutes. Gap pages load no media into the cache. The pictures load on
  demand, as for older pages.
  - Telegram keeps one gap range per chat. Two gaps far apart refetch the stored rows between
    them. A DM or a basic group with 60 or more messages in the last run costs one page of stored
    rows at the next start.
  - Without a restart, Telegram finds a hole in a DM or a basic group only at the next import,
    because the shared id space hides a jump. In a channel or a supergroup, the next new message
    shows the hole.
- A WhatsApp group member under one id form can still overwrite the message of a member under
  the other form (a LID against a phone number, in both directions). The main exposure is a group
  row of the history sync whose LID the session store did not map. The history sync does not
  repeat, so the row keeps the LID form. Only the participant of each message in the store closes
  it, and that needs a schema change.
- A Slack message that does not parse stays out of the store. The backfill walks on below its
  page and does not fetch it again.
- Some Signal message rows have an id with the clamped time, because the clock of the sender was
  more than one day ahead. These rows can have a duplicate under the sent time. Such a row has an id
  time that differs from its `ts`. Delete the row with the clamped id.
- Slack:
  - On an Enterprise Grid org, the `team_id` of a user is the home workspace of the user. It is
    not always the workspace of `auth.test`.
  - A `user_change` of a member whose home is another workspace of the org gives no DM change
    (`slack::names::of_team`). The start-up import lists that member. Then the chat and the live
    state disagree.
  - `enterprise_user.teams` or `enterprise_id` can tell such members from Slack Connect users.
    The current workspace is not Grid.
  - A deactivated person without a DM loses the chat at once (`ConversationRemoved`). The import
    does the same at the next start.
  - In a workspace with 10 000 members, the chat list waits about 6 minutes for `users.list`. If
    you see this, list the chats first.
- When the first fetch of media from before the link of an account (the history sync) failed,
  schnattr does not fetch it again. schnattr does not retry and does not ask for a re-upload. `o`
  tries one download. An expired file shows the error, for example HTTP 403.
- WhatsApp sends DM read receipts to the chat in the 1:1 namespace of the account. That is the
  LID after the migration, like the sends of the library. The read sync and the chat delete use
  the same chat (`wire_chat`). Reaction keys still use the stored phone JID. If reactions are
  missing in LID DMs, this is the cause.
- whatsapp-rust 0.7 gives DM receipts of our own devices (`read-self`) without a chat, so
  schnattr ignores them. The reads of the phone in DMs come through the app-state read sync.
- Signal does not show safety-number changes until presage exposes them. In presage `aeaedf9`
  (examined 2026-10-30), `is_trusted_identity` returns true without a signal under
  `OnNewIdentity::Trust`, and the new store hooks are for groups only. Look again at each presage
  update. A `Received` variant or a store hook is enough.
- Signal profile pictures of contacts do not refresh. The pinned presage revision returns its
  stored profile and picture bytes (keyed by uuid only) forever. Only `clear_profiles` erases
  them, for all contacts. A fix patches presage and also removes the `profile_avatars` row.
  Otherwise the old bytes go into the file of the new version.
- presage panics on a group master key with the wrong length. `reconnect_forever` catches the
  panic, and the message is lost. There is no upstream report.
- Line coverage is about 95 %. The rest needs a live account or a terminal:
  - the login flows (`signal/login.rs`, `telegram/login.rs`, `slack/login.rs`)
  - the run loops and `Connection::open` (`signal/mod.rs`, `whatsapp/mod.rs`)
  - the success paths after a live network answer (`whatsapp/names.rs`, `whatsapp/send.rs`)
  - the terminal setup (`tui/mod.rs`)
  - the calls to `osascript` and `security` (`imessage/send.rs`, `secrets.rs`)

  A fake `Transport` for Signal or a fake WhatsApp client can reach more of these paths. That is
  test infrastructure, not a coverage pass.
- When the toolchain changes, examine these lints again:
  - `missing_const_for_fn`.
  - `future_not_send`: Signal runs on a `LocalSet` by design.
  - rustfmt options that only nightly has.
