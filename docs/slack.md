# Slack adapter: design notes

`docs/plan.md` holds the overview (sections "Legal feasibility per network" and "Per-network
adapter notes"). The API facts come from docs.slack.dev. The sources are at the end (`[n]`).

The code refers to sections 2.3, 5 and 6.1 of this file by number. Keep these numbers.

## 1. Summary

- **One mode: the official app.** The user makes an app once for each workspace, from a manifest
  that `schnattr login` shows. The user token (`xoxp-`) is for the Web API. The app-level token
  (`xapp-`) is for Socket Mode. This mode does not conflict with the terms of service.
- **No browser session.** The browser-session route (`xoxc-` token plus `d` cookie) breaks the
  wording of Slack's Developer Policy. So schnattr does not support it. Guest accounts and
  workspaces that refuse app installs are out of scope.
- **No Slack SDK.** The adapter has a thin Web API client on `reqwest` 0.13 and
  `reqwest-websocket` 0.6. Both crates are in `Cargo.lock` through libsignal-service. The adapter
  does not use `slack-morphism` 2.30 [14], for these reasons:
  - It needs a second `tungstenite` (through `tokio-tungstenite` 0.30), a second `signal-hook`
    (0.4 beside 0.3), `ctrlc`, `hyper-util` with its server feature, and `rsb_derive`/`rvstruct`.
  - It has no `conversations.mark`, so the read state needs a call outside of it anyway.
  - Its typed models and rate controller replace about 600 lines of serde structs in our own
    code.
- **Emoji:** `emoji.rs` has its own table of Slack short names for the emoji that people use
  most. There is no emoji crate.

## 2. Accounts, config, credentials

### 2.1 Config

Each workspace is one account, as a `[accounts.slack.<workspace>]` sub-section. The account id
is `slack.<workspace>`. `<workspace>` is the own name of the user for the workspace, in lower
case. It has no abbreviations and no team id.

```toml
[accounts.slack.acme]            # account id "slack.acme"
label = "ACME"                   # optional tab and badge text

[accounts.slack.clientco]
```

`config.rs` enforces these rules:

- `[accounts.slack]` holds only sub-sections. A flat `[accounts.slack]` with keys, or an empty
  one, gets an error that shows the correct form.
- A workspace name uses only `[a-z0-9-]`. A dot or a colon breaks `ConvId` and the Keychain keys.
- `AccountConfig::Slack { label }` refuses unknown keys.
- The tab order follows the file order (`IndexMap`), as for all accounts.

The adapter imports each conversation that the user is a member of: DMs, group DMs, private
channels and public channels. It leaves out archived channels, as the sidebar of Slack does. Each
person in the workspace is a DM chat that stays empty until the first message. A DM has the user
id of the person as its remote (`slack.acme:U…`), not the DM channel (`D…`). `slack.json` maps
user ids to DM channels (`ims`). The first message to a person opens the channel with
`conversations.open`.

Files:

- The account file is `~/.local/share/schnattr/accounts/slack.acme/slack.json`
  (`AccountFile` in `session.rs`).
- The media directory is `paths.media_dir("slack.acme")`.

### 2.2 Keychain items

The service is `schnattr`. The item name is `secrets::key(account, name)`.

| Item (`<account>.<name>`) | Content |
|---------------------------|---------|
| `slack.acme.user_token` | `xoxp-…` user OAuth token, no rotation |
| `slack.acme.app_token` | `xapp-…` app-level token with `connections:write` |

Credentials never go into the config file. `config::slack_credentials(account, lookup)` reads
them through a lookup function, so the tests can give their own.

### 2.3 Login and manifest

The login needs no OAuth redirect and no PKCE. An internal app that the user installs with
"Install to Workspace" shows the user token on its OAuth page. Token rotation stays off, because
with rotation the access tokens expire every 12 hours [9].

`schnattr login slack.acme` does these steps (`login.rs`):

1. If both tokens are in the Keychain, it uses them. `--reset` forgets them first.
2. Otherwise it shows the setup steps and the manifest. The steps are: api.slack.com/apps >
   Create New App > From a manifest > Install to Workspace > copy the User OAuth Token. Then
   Basic Information > App-Level Tokens > generate one with `connections:write`.
3. It asks for both tokens, hidden. A token must have the correct prefix (`xoxp-`, `xapp-`).
4. It tests the tokens:
   - `auth.test` with the user token gives `user_id`, `team_id`, `team` and `url`. The
     `x-oauth-scopes` header gives the granted scopes. If a scope is missing, the login names
     it and fails.
   - `apps.connections.open` with the app token must succeed.
5. It stores new tokens in the Keychain and writes `slack.json` (team id, name and domain, user
   id, granted scopes).

Like the other logins, it runs inside `with_account_paused` (`cli/login.rs`).

The manifest asks for user scopes only, with no bot user. `{name}` is `schnattr (<host name>)`,
cut to 35 characters:

```yaml
display_information:
  name: "{name}"
oauth_config:
  scopes:
    user: [channels:history, groups:history, im:history, mpim:history,
           channels:read, groups:read, im:read, mpim:read,
           channels:write, groups:write, im:write, mpim:write,
           chat:write, reactions:read, reactions:write, files:read, files:write,
           users:read, users:read.email, team:read, emoji:read]
settings:
  socket_mode_enabled: true
  token_rotation_enabled: false
  org_deploy_enabled: false
  event_subscriptions:
    user_events: [message.channels, message.groups, message.im, message.mpim,
                  reaction_added, reaction_removed, channel_rename, group_rename,
                  channel_archive, channel_unarchive, group_archive, group_unarchive,
                  channel_deleted, group_deleted, member_joined_channel, channel_left,
                  group_left, team_join, user_change, emoji_changed]
```

The scopes have these reasons:

- `*:history`: for `conversations.history`, `conversations.replies` and the `message.*`
  events [3].
- `*:read`: for `users.conversations` and `conversations.info` [12].
- `*:write`: `conversations.mark` needs them with a user token [4]. They also cover
  `conversations.open`.
- `users:read.email`: macOS Contacts can then match people by e-mail.

The events need no other scopes. `channel_*` events come with `channels:read`, `group_*` events
with `groups:read`, and `team_join` and `user_change` with `users:read`.

### 2.4 Doctor

The doctor lines for Slack work offline (`slack_lines` in `cli/doctor/accounts.rs`):

```
account:  slack.acme (Slack)
  user token present · app token present · slack.json: ACME (T0123), user U0456
  scopes ok (21/21)
```

If a token or `slack.json` is missing, the line ends with `(run `schnattr login slack.acme`)`.
If scopes are missing, doctor names them. It tells the user to add them to the app, install the
app again and log in with `--reset`.

## 3. Ids

| Thing | Scheme | Example |
|-------|--------|---------|
| account | `slack.<workspace>` | `slack.acme` |
| channel, group DM | `<account>:<channel id>` (C…, G…, unique in a workspace) | `slack.acme:C024BE91L` |
| DM | `<account>:<user id>` (U…, W…) | `slack.acme:U0456` |
| message | `common::message_id(account, remote, ts)`, `ts` as the exact string | `slack.acme:C1:1712345678.123456` |
| attachment | `common::attachment_id(message_id, index)` | `…:1712345678.123456:a0` |
| `Message.ts` | milliseconds from `ts`. The microseconds are only in the id. | |
| sender id | Slack user id `U…`/`W…`. Bots: `B…` (`bot_id`). | |
| `remote_ref` | `<file id> <url_private_download>` | `F0AB… https://files.slack.com/…` |

- `common::network_id` gives back the `ts` unchanged, because a `ts` has no colon.
- **Ownership:** the adapter emits `Event::Identity { ids: vec![user_id] }` right after
  `auth.test`. It builds messages and reactions with `Author::of(user == me, name, user)`. So the
  send echo and the import agree under `ME`.
- **Threads show in the channel timeline** (`docs/plan.md`, section "Per-network adapter notes"). A
  reply (`thread_ts != ts`) becomes a normal message at its own time, with `reply_to =
  message_id(account, remote, thread_ts)`. The TUI shows it as a quoted reply.
- `thread_broadcast` replies also appear in `conversations.history` with the same `ts`. They get
  the same id, so they do not show twice.
- A reply to a reply must name the root of the thread, because Slack says "never use a reply's
  ts" [6]. `send.rs` keeps an LRU cache of `ts -> thread_ts` (4096 entries). If the cache has no
  entry, `conversations.replies(channel, ts, limit=1)` gives the root, because Slack lists the
  root first.
- `ConvKind`: an `is_im` conversation is `Dm`. Group DMs, public channels and private channels
  are `Group`.

## 4. Files

The adapter uses the usual adapter layout in `src/adapters/slack/`.

| File | Contents |
|------|----------|
| `mod.rs` | `SlackAdapter { account_file, api_base, credentials }`, `State`, `Handler` (implements `common::Commands`), `impl Run`. The session runs commands, the import with its backfill, and Socket Mode side by side until one of them ends it. Constants: `FIRST_PAGE` (200, newest messages per conversation at start-up), `READ_POLL` (60 s), `READ_POLL_MAX` (20), `SAVE_DELAY` (10 s), `MEDIA_SLOTS` (4). |
| `session.rs` | The persistent part. The name comes from the file layout. There is no browser session. `Api` has one `reqwest::Client`, both tokens and a base URL that tests can replace (`API_BASE`). It handles the `ok`/`error` envelope, HTTP 429 with `Retry-After`, the error mapping (`kind_of`, `error_of`, section 5), downloads and uploads. `AccountFile` is `slack.json`. It holds team, user, scopes, `ims` and the import progress per conversation. The adapter writes it owner-only and atomically. |
| `limiter.rs` | The per-method token buckets (`Limiter`, `Priority`, `per_minute`, section 6.1). |
| `login.rs` | Token prompts, the manifest, prefix tests, `missing_scopes`, `USER_SCOPES`. |
| `ids.rs` | `ts` to milliseconds and back, `thread_parent`, `remote_ref` and `parse_remote_ref`, and the DM mapping (`remote_of`, `channel_of`, `channel_to_send`). |
| `names.rs` | Names and pictures: `users.list`, `users.info` (at most 20 new ids per message, at most 5000 unknown ids kept), titles, avatars, member counts, macOS Contacts, custom emoji (`emoji.list`). |
| `import.rs` | Conversation list, newest page per conversation, `Coverage`, catch-up after each fresh connection. Emits `ConversationsComplete`. |
| `backfill.rs` | The paced background backfill to the first message (threads, gaps, active threads), its progress and its saver. |
| `read_state.rs` | Read positions: `conversations.info` at start-up and in the `tick` poll. |
| `socket.rs` | Socket Mode: `apps.connections.open`, the websocket, an ack for each envelope, refresh overlap, ping and silence watchdog, event-id dedup, backoff and sleep detection, the event queue. |
| `updates.rs` | The subscribed events (`EventJson`) and their handlers, in order (`on_event`). |
| `convert.rs` | Slack message JSON to `Message` (subtypes, edits, tombstones, files, reactions). |
| `text.rs` | mrkdwn and Block Kit text to plain text (`<@U>`, `<#C\|n>`, `<!here>`, `<!subteam^…\|@x>`, `<url\|label>`, `&lt;&gt;&amp;`), escaping of outgoing text. |
| `emoji.rs` | Shortcodes to Unicode and back, with `::skin-tone-N`. |
| `media.rs` | `files[]` to `Attachment`s (MIME type, size, name, `original_w`/`original_h`), the fetch policy, downloads. |
| `send.rs` | `send_text`, `send_file` (external upload), `react`, `edit`, `delete`, `mark_read`. |
| `tests/` | Tests by topic with inline JSON fixtures, a local HTTP server and a scripted Socket Mode (section 9). `mod.rs` holds the shared fixtures. |

Outside the directory:

- `adapters/mod.rs`: the `build` arm and `slack_account_file`.
- `config.rs`: section 2.1, `slack_credentials`, `SlackTokens`.
- `cli/login.rs`, `cli/doctor/`, `cli/logout.rs`.
- `Cargo.toml`: `reqwest` (features `json`, `multipart`, `stream`, `rustls-no-provider`) and
  `reqwest-websocket`.

With `rustls-no-provider`, the aws-lc-rs provider must be the process default. `main` installs it
(`common::install_tls_provider`). `Api::new` calls it too, for tests.

## 5. Contract mapping

### Commands

| Command | Slack call | Notes |
|---------|------------|-------|
| `send_text` | `chat.postMessage(channel, text, thread_ts?)` (special tier, about 1 per second per channel [2]) | The adapter escapes the text. `reply_to` becomes `thread_ts` (root resolved, section 3). The adapter emits the `Message` from the answer (`Author::Me`). The socket echo updates the same id. If the text has more than 40 000 characters, the error is a permanent `msg_too_long` [5]. |
| `send_file` | `files.getUploadURLExternal(filename, length)`, then POST the bytes to `upload_url`, then `files.completeUploadExternal(files=[{id,title}], channel_id, initial_comment=caption, thread_ts?)` [6][7] | Slack ended `files.upload` on 2025-11-12 [8]. The upload runs on a task beside the command loop, so reads, reactions and edits do not wait for it. The message arrives as an event, so the adapter emits nothing. Empty files and files above 1 GB are permanent errors. An upload that is not finished in time is a transient error, and the outbox tries it again. |
| `download` | GET `url_private_download` with `Authorization: Bearer <token>` [10] | The file goes into `common::media_path`. A `text/html` answer means an auth failure. |
| `mark_read` | `conversations.mark(channel, ts)` (Tier 3 [4]) with the newest `ts` among `receipts` | Slack shows the read state to no one else. The call moves only our own read position, so the adapter sends it whatever `notify_senders` says. Without new receipts, there is no call. |
| `react` | `reactions.add` / `reactions.remove(channel, timestamp, name)` | The adapter maps Unicode to the shortcode, with the skin tone. An emoji without a Slack name is a permanent error. `already_reacted` and `no_reaction` count as `Ok`. The adapter emits `Event::Reaction` with `Author::Me`. |
| `edit` | `chat.update(channel, ts, text)` | The adapter emits the edited `Message`. `cant_update_message` and `edit_window_closed` are permanent. |
| `delete` | `chat.delete(channel, ts)` | The adapter emits a tombstone. A message that is already gone counts as deleted. `cant_delete_message` is permanent. |
| `logout` | `auth.revoke` (user token) | The app-level token has no revoke call. It stays valid until the user removes the app from the workspace. |
| `block`, `unblock`, `delete_conversation` | none | The adapter gives the default `Ok(false)`: the daemon acts locally only. Slack has no block API for users. |
| `set_muted` | none | The adapter answers `common::CANNOT_MUTE`. |
| `login` | none | The adapter gives the default permanent error. The login is `schnattr login`. |
| `tick` | read poll (section 6.3) | |

### Errors

The `error` field of a Slack answer is a documented, machine-readable code, not error text.
`session::kind_of` maps it once, and `session::error_of` makes the error:

- **Permanent:** `channel_not_found`, `not_in_channel`, `is_archived`, `msg_too_long`,
  `no_text`, `restricted_action`, `cant_update_message`, `cant_delete_message`,
  `edit_window_closed`, `invalid_name`, `file_too_large`, `user_not_found`, `user_disabled`,
  `cannot_dm_bot`, `missing_scope`, `not_allowed_token_type`. Also the codes of
  `conversations.open` and `chat.postMessage` that a retry cannot fix. Examples are
  `user_not_visible`, `access_denied`, `no_permission`, the `restricted_action_*` codes,
  `too_many_reactions`, `too_many_emoji`, `bad_timestamp`, `invalid_timestamp`,
  `as_user_not_supported`, `org_user_not_in_team`, `message_limit_exceeded`,
  `slack_connect_file_link_sharing_blocked`, `is_inactive` and `user_is_restricted`.
  `kind_of` has the full list. The kind applies to the answers of every Web API method.
- **Unreadable chats:** if a history request answers `channel_not_found`, the chat gets the
  mark `unreadable` in `slack.json`. The backfill and the catch-up do not ask for it. The
  start-up import asks one time on each start. A successful page or a live message removes
  the mark.
- **Auth** (permanent, and the session ends with a login request): `invalid_auth`,
  `not_authed`, `token_revoked`, `token_expired`, `account_inactive`.
- **Transient:** all other codes, for example `ratelimited`, HTTP 429, 5xx and network errors.

### Events

| Event | When |
|-------|------|
| `State(Connecting/Connected/Error/LoggedOut)` | connect, Socket Mode `hello`, backoff, auth failure |
| `Identity { ids: [U…] }` | after `auth.test`, before anything else |
| `Conversation` | See the list below. |
| `ConversationsComplete` | after the full `users.conversations` and `users.list` paging. A partial member list or a channel listing that dropped an item that does not parse emits none. |
| `ConversationRemoved` | `channel_left`/`group_left` (ourselves), `channel_archive`/`group_archive`, `channel_deleted`/`group_deleted`, `user_change` to deactivated for a person without a DM |
| `Message` | history, `message.*` events, `message_changed` (edit), our own sends |
| `Message` (tombstone) | `message_deleted` (`deleted_ts`) |
| `Reaction { removed }` | `reaction_added`/`reaction_removed`, our own reactions |
| `Read { upto_ts }` | the read poll (section 6.3) |
| `LoginRequired` | missing or refused tokens |

The adapter emits `Conversation` for these causes:

- The list import.
- `channel_rename`.
- `channel_unarchive` and `group_unarchive`, as a join.
- `member_joined_channel` for ourselves.
- `team_join`, with the new person as a DM chat.
- `user_change` to deactivated or active again. The DM chat is read-only while the person is
  deactivated.
- Names and pictures.

Slack has no typing events for apps (`user_typing` is RTM-only [13]) and no receipts for other
people.

A live message with files goes out at once with pointers to the files. A side task fetches the
files within the live limit and emits the message again with the paths. At most 4 side tasks run
at a time. So the event worker never waits for a download.

If Slack lists only some reactors (`count` above `users`), the adapter adds one `+N more`
stand-in for each emoji (`common::unlisted_reactors`). Rich-text `user` elements count as
mentions for the name lookups.

## 6. Import, live updates, reconnect, offline

### 6.1 Rate limits

- Slack counts per method, per workspace and per app, in windows of one minute. Tier 2 is 20 or
  more per minute, Tier 3 is 50 or more, Tier 4 is 100 or more. `chat.postMessage` is about 1 per
  second per channel [2].
- The clamp of 2025-05-29 applies only to commercially distributed non-Marketplace apps. It
  allows 1 request per minute and 15 objects for `conversations.history` and
  `conversations.replies`. Internal apps that the customer builds keep Tier 3 and a `limit` of up
  to 999 [1][3]. An app made from our manifest for one workspace is internal.
- `limiter::per_minute` sets these tiers:
  - Tier 1: `apps.connections.open`.
  - Tier 2: `conversations.list`, `users.list`, `emoji.list`, `reactions.remove`.
  - Tier 4: `users.info`, `conversations.members`, `files.getUploadURLExternal`,
    `files.completeUploadExternal`.
  - Special: `chat.postMessage` (60 per minute).
  - Tier 3: all other methods.
- `Limiter` keeps a token bucket for each method. The steady rate is 80 % of the tier
  (`RATE_SHARE`). The bucket holds the other 20 % as a burst, and at least one call. So no
  window of one minute sees more than the tier allows.
- Background calls (the backfill) count double and never take a bucket below half. So a user
  action always finds a burst left.
- After a 429, the client waits for `Retry-After` (at most 300 s, 30 s without the header).
  Then it tries the same call again, at most 5 times. A user action waits at most 45 s in
  total, because the outbox gives a send 180 s.
- The Tier 1 wait for a Socket Mode ticket comes before the 30 s timeout of the connection
  (`Api::pace_connection`). When the minute has no call left, a reconnect is slow but does not fail.

### 6.2 Start-up import

1. `users.conversations(types=im,mpim,public_channel,private_channel, exclude_archived=true,
   limit=200)`, all pages. This lists only what we are a member of. `conversations.list`
   returns every public channel instead.
2. The adapter announces the list at once: channels with their names, DMs under the user id.
3. Then it loads the names: `users.list`, all pages of 1000 at user pace. The burst covers 4000
   members, and each page after that waits 3.75 s.
4. It announces the list again, with the DM names and a DM chat for each person. If the member
   list and the channel list came complete, it then emits `ConversationsComplete`. `emoji.list` loads the custom
   emoji.
5. The adapter loads the newest page, in the order DMs, group DMs, private channels, public
   channels. Each kind starts with the most recently active conversation. The adapter makes one call
   for each conversation: `conversations.history(oldest = newest ts seen, limit = FIRST_PAGE)`. The
   newest `ts` of each conversation goes into `slack.json`, so a restart continues and does not
   start over. If the page fails for a conversation with a known newest `ts`, the adapter records
   a gap up to now, and the backfill fills it.
6. **Full history, no limit by age or count** (the same for all networks). A paced background
   backfill walks each conversation back to its first message, the most recently active first:
   - `conversations.history(latest = oldest ts reached, limit = 200)` pages.
   - `conversations.replies` for each parent with replies.
   - Gaps between two known messages (after a long time offline) come first.
   - It uses at most half of the bucket of each method, so user actions and the catch-up never
     wait for it.
   - `slack.json` keeps the progress of each conversation (oldest `ts` reached, `complete`,
     gaps, threads still to fetch). The saver writes it 10 s after a change, so a restart
     continues where the backfill stopped.
   - After 3 failures in a row, it leaves a conversation for the next pass.
   - When it is done, it looks for new conversations every 5 minutes.

   A busy channel with 100 000 messages needs about 500 history pages, plus its threads.
7. Attachments: during the start-up import and the catch-up, the adapter fetches pictures up to
   2 MB. The others and backfilled media come only on request
   (`common::should_fetch`). The media cache has only its size limit.

### 6.3 Live updates

Socket Mode [11][7]:

- `apps.connections.open` (app token) returns a single-use wss URL. The adapter connects to it
  with `reqwest-websocket`. Connecting and the `hello` of Slack must take less than 30 s.
- `hello` means `Connected`.
- `events_api`: the adapter sends the ack `{"envelope_id"}` at once. It keeps `payload.event`
  in a waiting list that outlives the connection. When the queue of the event worker has room,
  the adapter moves the event into it. When the worker falls 2000 events behind, the adapter
  pauses the reading of frames until the worker makes room. The pings continue, and each event
  that the worker takes counts as life for the 90 s watchdog. Retries carry `retry_attempt`
  under the same `event_id`. So the adapter remembers the last 2000 event ids and handles each
  event once.
- `disconnect` with `warning` or `refresh_requested`: the adapter opens the next connection
  before the old one closes. Slack allows up to 10 connections.
- `link_disabled`: Socket Mode is off for the app. The live side ends with an error that tells
  the user to turn it on again.
- The watchdog sends a websocket ping every 30 s. No frame for 90 s means that the connection is
  dead.

The events go to the user who installed the app (section 2.3). Socket Mode also sends events of
public channels that we are not in. The adapter asks `conversations.info` one time for a
conversation that it does not know. The adapter does not ask about a refused conversation (not a
member, the self DM, `channel_not_found`) again for one hour. It remembers at most 1000 refused
conversations. `member_joined_channel` for us or an unarchive removes the mark. This rule comes from
the code and its test fixtures, not from recorded traffic of a real workspace. The adapter announces
a conversation that it meets live for the first time (a DM under its person). The backfill brings
its history.

`channel_marked`, `im_marked` and `user_typing` are RTM-only [13]. So the app mode gets no live
read sync and no typing. Instead, `tick` polls the read position every 60 s, on a fixed
interval that commands do not restart:

- It asks `conversations.info` for at most 20 conversations with incoming messages past their
  read position. Only top-level messages and `thread_broadcast` count as incoming, because a
  read thread does not move `last_read`. The conversation with the oldest ask goes first.
- A channel that nobody opened in Slack (zero `last_read`) gets a turn only every 10th
  round.
- If `last_read` moved forward, the adapter emits `Event::Read`. A read position never moves
  back.
- Slack returns `unread_count` only for DMs [12], so `last_read` is the source.

### 6.4 Reconnect, sleep, offline

- The backoff is 5 s, 15 s, 60 s. If a connection lived for 60 s, the backoff starts over. While the
  backoff runs, commands continue, and the outbox retries transient send errors.
- **Catch-up after each fresh connection.** Socket Mode does not replay a gap. Each fresh
  connection marks the conversations stale. The catch-up asks each stale conversation for
  `conversations.history(oldest = newest ts seen)`, the most recently active first. The first
  20 go at user pace. The rest go at backfill pace. If one page does not reach the newest message
  seen, the rest is a gap for the backfill.
- After time away, the backfill asks some threads again. These are the 10 most active threads
  of each conversation that had a reply within 3 days before the newest message seen. Replies in
  other threads appear in no history page.
- Laptop sleep: the watchdog sees the silence, and the connection and catch-up run after wake.
  On macOS, the monotonic clock stops during sleep. `serve_socket` compares it with the wall
  clock since the last frame from Slack. A difference of more than 30 s (`ASLEEP`) means that
  the Mac slept. Such a drop logs at `debug`, counts as no failure and reconnects at once. A
  connection error or a missing hello in the first attempt after a sleep also logs at `debug`,
  and so does its retry. Later failures log at `warn`.
- The first catch-up request after a wake often meets a pooled connection that died. The
  catch-up asks that page one more time (`is_connection_error`) before it records a gap. A new
  gap merges with a gap that overlaps or touches it, and a page of a merged gap still shrinks it.
- A refused token ends the session through `common::not_linked`, which emits `LoginRequired`.
  All other errors return `Err`, and the supervisor of the daemon starts the adapter again.

## 7. Media

- **Download:** `url_private_download` (fallback `url_private`) with `Authorization: Bearer`.
  - The token goes only to the own hosts of Slack over https. reqwest removes `Authorization` on
    redirects to another host. A redirect away from Slack or an HTML body (the login page) is an
    auth failure.
  - The path always comes from `common::media_path`. Each fetch writes its own
    `.<name>.<pid>.<sequence>.tmp` file (`common::PartFile`) and renames it at the
    end. So a broken download never looks complete, and two fetches of one file never write
    into each other. An aborted fetch removes its part file. The live file fetches belong to
    the session and stop at shutdown and logout.
  - A `download` gets one minute plus the time for the file at 64 KiB/s. If the size is
    unknown, it gets 10 minutes. Downloads stop at 1 GB.
- **Size:** width and height come from `original_w` and `original_h`.
- **Upload:** the adapter uses the external flow (section 5). The body streams from disk in chunks
  of 256 KiB. The MIME type comes from `common::mime_of_path`. The limit of Slack per file is 1 GB,
  and workspace administrators can set a lower one. The adapter refuses larger files at once.
- **Upload time:** a file send must end within 170 s, below the 180 s of the outbox. The adapter
  keeps 30 s of that for `files.completeUploadExternal`. If less than 20 s are left for the bytes,
  the send fails as transient. The outbox tries again later.
- **Special files:** Slack Connect files with `file_access = "check_file_info"` need
  `files.info` first. Canvases, posts and lists exist in Slack only, so a line with the link
  replaces them. Deleted files and files that the plan of the workspace hides show nothing.
- **Custom emoji:** an alias of a standard emoji shows as that emoji. All others show as
  `:name:` text. `emoji_changed` updates the table.

## 8. Legal

- The mode is an internal app of one user. The API Terms (2025-10) restrict distribution, bulk
  export and persistent copies for apps that are offered to third parties. The terms do not affect a
  private internal client for one user. `docs/plan.md` has the legal assessment (sections "Legal
  feasibility per network" and "Per-network adapter notes").
- Slack paused the retirement of classic apps and RTM in 2025-12 [15]. This does not affect the
  adapter, because it uses Socket Mode only.
- wee-slack, slackdump and mautrix-slack use the browser-session route (`xoxc-` + `d` cookie).
  The route breaks the wording of the Developer Policy ("unpublished APIs", "circumventing
  access controls"). The adapter does not need it.

## 9. Testing

`tests/` has the tests, one file per topic, and `tests/mod.rs` the shared helpers. The
fixtures are inline `r#"…"#` JSON from real answers, with anonymous ids. There is no fixture
directory. The tests cover:

- ids: `ts` to milliseconds (microsecond precision), message id round trip, `network_id`,
  `remote_ref`, workspace names.
- convert: subtypes, thread replies, edits, deletes, system lines, blocks-only messages, our own
  messages.
- mrkdwn, emoji and skin tones, outgoing escaping.
- session and limiter (`tests/api.rs`): the error envelope, `kind_of`, 429 and `Retry-After`,
  the `Limiter` with `tokio::time::pause`.
- socket (`tests/socket_mode.rs`): Socket Mode envelopes and acks, `disconnect` reasons,
  event-id dedup. updates: conversations met live.
- names, import progress, the read poll, sends and uploads.

`Api` takes a base URL. So a test can start a `tokio::net::TcpListener` that answers with prepared
HTTP/1.1 answers. This needs no extra dev-dependency. `config.rs` and `cli/doctor/` have their
own Slack tests. `model/` tests that a dotted account id (`slack.acme`) survives `ConvId`
parsing.

Live checklist, for a test workspace:

1. Make the app from the manifest. Install it. Run `schnattr login slack.<workspace>`. Then run
   `schnattr doctor`.
2. Make sure that the TUI shows each DM, group DM and channel that you are a member of, with
   correct titles and pictures. It must show each person of the workspace, at the bottom until
   you write to them. A message to a person without a DM opens one, and the chat keeps its place.
   The newest messages come first. Older history fills in over time, back to the first message
   of each conversation, also after a restart in between.
3. Receive a DM, a channel message, a thread reply (shown as a reply to its root) and a
   broadcast reply (not twice).
4. Send text, a thread reply, a reply to a reply (it goes into the same thread), a file with a
   caption, and a picture.
5. React and remove the reaction, with a skin tone too. A custom emoji from the phone shows as
   `:name:`.
6. Edit and delete your own message. Both changes show in the Slack app.
7. Read in the TUI. The unread badge of the Slack app clears. Read on the phone. The TUI follows
   within about 60 s.
8. Put the Mac to sleep for 15 minutes while someone writes. All messages arrive after wake.
9. Revoke the token (remove the app). The account asks for a login, and doctor says so.

## 10. Limits and design rules

Known limits:

- Big workspaces: the full backfill of busy channels takes hours of paced requests. The newest
  page comes first, DMs come first, and the progress survives a restart. Each member is a chat,
  so a workspace with thousands of people lists thousands of empty chats.
- Workspaces that require approved apps need an administrator. Guests cannot install apps.
  Both are out of scope.
- The adapter has no live read sync and no typing. The read sync is a poll.
- Block Kit, canvases and huddles become text or a link.
- Edits and deletes of older messages while the adapter was away do not show. Socket Mode
  replays nothing, and no history page after the newest message seen lists them.
- `user_change` updates the names of senders, but does not update DM titles or pictures. Only
  a change of the deactivation announces the DM chat again. A user of another workspace (Slack
  Connect) gets no DM chat.

Design rules:

1. Each workspace has one sub-section in the config, `[accounts.slack.<workspace>]`, with the id
   `slack.<workspace>`.
2. The adapter uses the official app mode only.
3. Threads show in the channel timeline as replies to their root.
4. The adapter imports each conversation that we are a member of. It lists each person of the
   workspace as a DM chat.
5. A read in schnattr moves only our own read position, because Slack has no read receipts for
   senders. So the adapter syncs whatever `read_receipts` says. This matches Signal and WhatsApp:
   `MarkRead.notify_senders` affects only receipts.
6. The adapter keeps the full history, with no limit by age or count. The newest page comes at
   start-up. Then a paced background backfill walks to the first message of each conversation,
   threads included. It continues after a restart.
7. Custom emoji show as `:name:` text. An alias of a standard emoji shows as that emoji.

## Sources

1. Rate limit changes for non-Marketplace apps: https://docs.slack.dev/changelog/2025/05/29/rate-limit-changes-for-non-marketplace-apps/
2. Rate limits: https://docs.slack.dev/apis/web-api/rate-limits/
3. conversations.history: https://docs.slack.dev/reference/methods/conversations.history/
4. conversations.mark: https://docs.slack.dev/reference/methods/conversations.mark/
5. chat.postMessage: https://docs.slack.dev/reference/methods/chat.postMessage/
6. files.completeUploadExternal: https://docs.slack.dev/reference/methods/files.completeUploadExternal/
7. files.getUploadURLExternal: https://docs.slack.dev/reference/methods/files.getUploadURLExternal/ · apps.connections.open: https://docs.slack.dev/reference/methods/apps.connections.open/
8. files.upload (ended 2025-11-12): https://docs.slack.dev/reference/methods/files.upload/
9. Token rotation: https://docs.slack.dev/authentication/using-token-rotation/ · App manifest (`user_events`, `token_rotation_enabled`): https://docs.slack.dev/reference/app-manifest/
10. Working with files: https://docs.slack.dev/messaging/working-with-files/
11. Socket Mode: https://docs.slack.dev/apis/events-api/using-socket-mode/
12. conversations.info: https://docs.slack.dev/reference/methods/conversations.info/ · users.conversations: https://docs.slack.dev/reference/methods/users.conversations/
13. RTM-only events: https://docs.slack.dev/reference/events/channel_marked/ · https://docs.slack.dev/reference/events/user_typing/
14. slack-morphism 2.30.0 (Apache-2.0): https://crates.io/crates/slack-morphism · https://github.com/abdolence/slack-morphism-rust
15. Classic apps deprecation paused: https://docs.slack.dev/changelog/2024-09-legacy-custom-bots-classic-apps-deprecation/ · https://docs.slack.dev/changelog/2025/07/29/classic-apps-extension/
