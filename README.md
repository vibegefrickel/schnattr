# schnattr

schnattr is a terminal chat client for macOS. It shows your Signal, iMessage, Telegram, WhatsApp
and Slack chats in one window. There is no server in between: the connections and the message
history stay on your Mac.

| Network | Status |
|---------|--------|
| Signal, iMessage, Telegram | in daily use |
| WhatsApp | linked, in testing |
| Slack | in use on a real workspace |

The table shows what each network can do through schnattr. A dash means that the network or its
API has no such thing, so schnattr cannot add it.

| Feature | Signal | iMessage | Telegram | WhatsApp | Slack |
|---------|--------|----------|----------|----------|-------|
| Text, pictures, files | yes | yes | yes | yes | yes |
| Replies | quote | - | reply | quote | thread |
| Reactions | send and receive | receive only | send and receive | send and receive | send and receive, several per person |
| Edit and delete own messages | yes | - | yes | yes | yes |
| Voice messages, send | voice note | as an audio file | voice message | voice message | as an audio file, plays inline |
| Voice messages, receive | yes | yes | yes, with the length | yes, with the length | yes, with the length |
| Polls | show and vote | - | - | - | - |
| Read receipts | yes | - | yes | yes | read position only |
| Mute on the network | - | - | yes | yes | - |
| Block | yes | - | yes | yes | - |
| Delete a chat | yes | - | yes | yes | - |
| Pin | local, on every network | | | | |

schnattr is one binary with two parts. The **daemon** runs in the background and holds the
network connections and the message store. The **TUI** is the window that you read and write in.
It talks to the daemon over a local socket. If no daemon runs, the TUI starts one. The daemon
keeps running after you quit the TUI, so messages still arrive. If the daemon stops because of
an internal error, it stays stopped until you start the TUI or run `schnattr daemon start`.

**Status:** schnattr is in development. There is no release, no package and no installer. To get
schnattr, clone the repository and build it as "Install" shows.

## Install

You need macOS, Rust (through rustup), just, protoc, pkgconf and the picture libraries
libjpeg-turbo and libheif:

```sh
brew install rustup just protobuf pkgconf jpeg-turbo libheif
git clone https://github.com/vibegefrickel/schnattr.git
cd schnattr
just install
```

`just install` builds an optimized binary and copies it to `~/.local/bin/schnattr`. Set `PREFIX` to
install into another prefix. `just uninstall` removes the binary again.

The binary links libjpeg-turbo and libheif dynamically. `turbojpeg-sys` finds libjpeg-turbo
through pkgconf, so a plain `cargo build` needs no extra variables. To build without the native
libraries, run
`cargo build --no-default-features --features jxl,sips`.

Pictures need a terminal with the Kitty graphics protocol: Ghostty, Kitty or WezTerm, also inside
herdr. In other terminals, schnattr shows text only and says so once.

These tools are optional:

- terminal-notifier for notifications that open the chat on a click
- yazi as the file picker for attachments
- mpv to play audio and video attachments

## First run

1. Run `schnattr`. The first start writes `~/.config/schnattr/config.toml` with Signal and
   iMessage enabled. Quit with `q`.
2. Enable the accounts that you want in the config file (see [Config](#config)).
3. Run `schnattr daemon restart`. The daemon reads the config file only at its start. So the daemon
   must start again after each change.
4. Log in to each account with `schnattr login <account>` (see [Log in](#log-in)).
5. Give schnattr the macOS permissions (see [Permissions](#permissions)).
6. Run `schnattr doctor`. It shows the state of the config, the permissions, the stores, the
   daemon and each account. It tells you what is missing.
7. Start `schnattr` again.

## Commands

| Command | What it does |
|---------|--------------|
| `schnattr` | Start the TUI. If no daemon runs, the TUI starts one. |
| `schnattr login <account>` | Link or sign in an account. `--reset` forgets the old link or credentials first. |
| `schnattr logout <account>` | Remove an account completely (see [Remove an account](#remove-an-account)). `--yes` skips the question. |
| `schnattr doctor` | Show the state of the config, the permissions, the stores, the daemon and the accounts. |
| `schnattr daemon` | Run the daemon in the foreground. It logs to the terminal and to `daemon.log`. |
| `schnattr daemon start` | Start the daemon in the background. A daemon of this build stays, and an older one stops first. |
| `schnattr daemon restart` | Stop the running daemon of any build, then start this build. |
| `schnattr daemon stop` | Stop a running daemon. |
| `schnattr blocked` | List the blocked chats by id. |
| `schnattr unblock <id>` | Lift a block. The daemon must run. |
| `schnattr open <id>` | Open a chat in the running TUI. A click on a notification runs this command. |
| `schnattr --version` | Show the version. |

After an update, you do not have to stop the daemon. If the TUI finds a daemon from an older
build, it replaces it.

## Log in

The account name is the network name: `signal`, `imessage`, `telegram` or `whatsapp`. Slack has
one account per workspace: `slack.<workspace>`, for example `slack.acme`.

Before you log in to a new account, add its section to the config file and run
`schnattr daemon restart`. A daemon that started before the change does not know the new account.

### Signal

Run `schnattr login signal` and scan the QR code with the Signal app (Settings > Linked devices).
schnattr becomes a linked device of your phone. A linked device gets no messages from before the
link.

### iMessage

iMessage needs no login. It needs Full Disk Access, and the Automation permission to send (see
[Permissions](#permissions)). `schnattr login imessage` shows these requirements.

### Telegram

1. Create your own app at <https://my.telegram.org>.
2. Run `schnattr login telegram`.
3. Type the `api_id` and the `api_hash` of your app. schnattr keeps them in the macOS Keychain.
4. Scan the QR code with the Telegram app (Settings > Devices > Link Desktop Device).

Telegram sends no login codes to third-party apps, so schnattr uses the QR code only.

### WhatsApp

CAUTION: Know the risk before you link. schnattr uses whatsapp-rust, an unofficial client.
WhatsApp's terms do not allow unofficial clients, and Meta can ban your account.

1. Add `acknowledge_unofficial = true` to `[accounts.whatsapp]`. Without it, the account stays
   off.
2. Start `schnattr`, then quit it with `q`. The daemon keeps running.
3. Run `schnattr login whatsapp`.
4. Scan the QR code with the WhatsApp app (Linked devices).

WhatsApp sends the chat history only once, to the first connection after the pairing. So the
pairing runs in the daemon, and `schnattr login whatsapp` needs a running daemon.

### Slack

Slack needs a small internal app of your own in each workspace. Slack does not review such apps.

1. Add `[accounts.slack.<workspace>]` to the config file, for example `[accounts.slack.acme]`.
2. Run `schnattr login slack.acme`. It shows the steps and the app manifest, then waits for two
   tokens.
3. Open <https://api.slack.com/apps>. Select Create New App > From a manifest. Then select the
   workspace.
4. Paste the manifest. Then select Install to Workspace.
5. Under OAuth & Permissions, copy the User OAuth Token (`xoxp-…`) into schnattr.
6. Under Basic Information > App-Level Tokens, create a token with the scope `connections:write`.
   Copy it (`xapp-…`) into schnattr.

schnattr tests both tokens and keeps them in the macOS Keychain. If a scope is missing, the login
stops and names it. You must be a full member of the workspace. Guest accounts and workspaces
that allow only approved apps cannot install the app.

## Permissions

### Full Disk Access

iMessage (`~/Library/Messages/chat.db`) and the contact names need Full Disk Access. macOS gives
this access to the program that started schnattr, not to schnattr itself. So give it to your
terminal app. If you use a terminal multiplexer (herdr, tmux, zellij), give it to the
multiplexer too. macOS looks at the multiplexer binary and not at the terminal.
`schnattr doctor` names the programs and the real path of the multiplexer binary.

1. Open System Settings > Privacy & Security > Full Disk Access and select **+**.
2. Select the terminal app. For a command-line binary, press **⌘⇧G**. Then paste its path.
   `realpath "$(command -v herdr)"` shows the path.
3. Quit the terminal with ⌘Q and start it again. Restart the multiplexer with all its sessions.
4. Run this command where you run schnattr. If it shows a number, the access works:

   ```sh
   sqlite3 "file:$HOME/Library/Messages/chat.db?mode=ro" "select count(*) from chat"
   ```

5. Run `schnattr daemon restart`. iMessage imports the messages that it missed, and the
   contact names load.

Homebrew installs command-line tools under a path with the version number. After an update of
the multiplexer, remove its old entry and add the new path. If macOS ignores an app that has the
access, remove the entry and add it again. Then restart the app.

### Automation

schnattr sends iMessages through the Messages app with AppleScript. On the first send, macOS asks
"… wants to control Messages". Allow it, for the terminal and for the multiplexer. The setting is
in System Settings > Privacy & Security > Automation.

### Microphone

On the first recording, macOS asks you to allow the Microphone for the terminal app (and the
multiplexer).
If you refused it, allow it in System Settings > Privacy & Security > Microphone. Voice
messages need `ffmpeg` (`brew install ffmpeg`).

### Notifications

If terminal-notifier is installed, schnattr sends notifications through it. Otherwise it uses
`osascript`. Allow the app ("terminal-notifier" or "Script Editor") in System Settings >
Notifications.

A click on a terminal-notifier notification brings the terminal to the front and opens the chat.
Inside herdr, it also selects the workspace and the tab of the TUI. A click on an osascript
notification opens Script Editor. schnattr cannot change that.

## Config

The config file is `~/.config/schnattr/config.toml`, or `$XDG_CONFIG_HOME/schnattr/config.toml`.
The first start writes a template with comments. An unknown key or a wrong value stops schnattr
with an error that names the key.

| Key | Default | Values |
|-----|---------|--------|
| `media_cache_mb` | `2048` | The size limit of the attachment cache for all accounts. Above it, schnattr deletes the oldest cached files. It never deletes messages. |
| `read_receipts` | `"on_open"` | When you open a chat, `"on_open"` sends read receipts. `"never"` sends none. |
| `notifications` | `"auto"` | If terminal-notifier is installed, `"auto"` uses it, else osascript. `"osascript"` always uses osascript. `"off"` sends none. |
| `notification_preview` | `true` | `false` shows only the sender, never the text. |
| `icons` | `"nerd"` | `"nerd"` shows Nerd Font symbols. `"text"` shows the network names. |
| `layout` | `"maximal"` | `"maximal"` puts the chat list and the chat each in a rounded box with a title. `"minimal"` divides them with one line. The box with the focus takes the accent. |
| `attach_picker` | `"auto"` | If yazi is installed, `"auto"` uses it. `"none"` lets you type the path. A command with `{out}` (and optionally `{dir}`) runs another picker, for example `"lf -selection-path={out}"`. |

The account sections look like this:

```toml
[accounts.signal]
label = "Phone"            # optional name in the TUI

[accounts.imessage]

[accounts.telegram]

[accounts.whatsapp]
acknowledge_unofficial = true

[accounts.slack.acme]      # account "slack.acme", names use only a-z, 0-9 and -
```

An empty section enables the account. The network tabs follow the order of the sections.

Enter or `l` on an attachment opens it:

- A picture or a video opens the gallery of the whole chat, with that item selected. The
  gallery holds every picture and video of the chat that is in the cache now. Set `gallery` at
  the top of the file to the command of your gallery viewer. The command gets one file in
  `~/.cache/schnattr/gallery/<chat>/`, a folder of links in the order of the chat.
- Without `gallery`, pictures open in Quick Look (esc closes it), and videos play in
  `mpv --force-window`. Without mpv, `open` gives a video to the default app of macOS.
- Every other attachment opens in Quick Look too: PDFs, voice messages, archives and documents.
- `o` skips the gallery: pictures open in Quick Look and videos in the video player.
- A message without an attachment opens its first link in your browser.

The command starts apart from the terminal of schnattr. So a viewer that draws in a terminal
needs its own window, for example phewr in a new Ghostty window:

```toml
gallery = "open -na Ghostty.app --args -e /Users/me/.local/bin/phewr"
```

An `[open]` entry for a MIME type wins over the gallery and over Quick Look. Its words come
before the file:

```toml
[open]
"video/*" = "mpv"
```

The config file holds no credentials. The Telegram `api_id` and `api_hash` and the Slack tokens
are in the macOS Keychain (service `schnattr`). schnattr writes them with the system `security`
tool. So a rebuild does not cause Keychain prompts. The trade-off is that every process of your
user can read these items without a prompt.

## Files

| Path | Content |
|------|---------|
| `~/.config/schnattr/config.toml` | the config file |
| `~/.local/share/schnattr/schnattr.db` | the message store |
| `~/.local/share/schnattr/daemon.log` | the daemon log, moved to `daemon.log.1` at 10 MB |
| `~/.local/share/schnattr/accounts/<account>/` | the session data of each account |
| `~/.local/share/schnattr/backups/` | one copy of the store per day, the last three stay |
| `~/.cache/schnattr/` | attachments (limited by `media_cache_mb`) and decoded pictures |

Only you can read these files. To restore a backup, stop the daemon. Then put the copy in place of
`schnattr.db`.

schnattr never limits the history by age or count. Each account imports all the history that its
network gives. Telegram loads older history in the background.

## Remove an account

`schnattr logout <account>` asks once, then removes the account completely:

1. It ends the link on the network: Signal and WhatsApp unlink the device, Telegram ends the
   session, Slack revokes the user token. The Slack app token stays valid until you remove the app
   from the workspace.
2. It deletes the chats, the messages, the data directory, the media cache and the Keychain items
   of the account.
3. It replaces all store backups with one new copy without the account.

CAUTION: Before you run `logout`, copy the backups that you want to keep out of `backups/`.
`logout` also replaces the older history of the other accounts in these backups.

If no daemon runs, `logout` deletes only the local data and tells you where to unlink the device
by hand. The `[accounts.<account>]` section stays in the config file. Delete it, or log in again.

To start a new login without a logout, run `schnattr login <account> --reset`. For Signal and
WhatsApp, it links again. Remove the old entry under Linked devices on the phone. For Telegram
and Slack, it asks for the credentials again. The imported history stays in `schnattr.db`. To
start with an empty store, stop the daemon. Then delete `schnattr.db`.

## Uninstall

1. Run `schnattr logout <account>` for each account. This unlinks the devices and deletes the
   Keychain items.
2. Run `schnattr daemon stop`.
3. Run `just uninstall` in the source directory, or delete `~/.local/bin/schnattr`.
4. Delete `~/.config/schnattr`, `~/.local/share/schnattr` and
   `~/.cache/schnattr`.
5. Remove the Slack app from each workspace.

If you skip step 1, unlink the devices on each phone by hand. To delete the Keychain items, run
`security delete-generic-password -s schnattr` until it fails.

## Keys

`?` shows all keys. This section explains the keys that do more than the help says.

You type everything in the last line, as in vim: messages, the chat finder (`f`), the message
search (`/`) and commands (`:`). That line also shows the messages of schnattr and its
questions. A long message grows the line upwards. The status bar above it starts with the
mode: `NORMAL`, `INSERT`, `EDIT`, `REACT`, `VOTE`, `RECORD`, `ATTACH`, `FILTER`, `SEARCH`,
`COMMAND` or `CONFIRM`. Then come the network tabs. The middle shows what the mode works on, for
example the message that you reply to. At the right, it shows the chat, the number of unread
messages and the date and time. At its right edge are the bell of the notifications and the link
to the daemon. The chat list and the chat fill the rest of the screen. schnattr dims the one
without the focus.

Each chat in the list has two rows. The first row is its picture, its name and the number of
unread messages. The second row is the network and how long ago the chat was active
(`󰭹  4 days ago`). At its right edge are the icons for a draft, a pin, a mute and a gone chat.
This is the same on the All tab and on a network tab. The chat finder (`f`) lists one row per
chat. The chat header repeats the two rows and adds the state of the chat. For a group, it also
shows the number of members and their names over two rows, the most recent writer first.

- `j` / `k` and `gg` / `G` move in the chat list. The selected chat opens. After `g`, the bar
  shows the keys that can follow, and any other key cancels the `g`.
- `u` opens the next chat with unread messages in the current tab. It skips muted chats.
- `+` reacts to a message. `1` to `6` select ❤️ 👍 👎 😂 ‼️ ❓, or you type an emoji. The same
  emoji again removes your reaction.
- `m` records a voice message with the microphone. The mode block counts up. Enter sends it,
  and esc deletes it. A recording ends after five minutes. Signal, WhatsApp and Telegram
  show it as a voice message. iMessage and Slack get the audio file.
- `e` edits one of your own text messages.
- `a`, or `ctrl+a` while you write, attaches files. If yazi is installed, it opens and you select
  one or more files. Otherwise you type a path, and Tab completes it. Each file goes out as one
  message.
- Enter or `l` opens a picture or a video in the gallery of the whole chat, any other attachment
  in Quick Look, and a link in your browser (see "Config"). `o` opens every file outside
  schnattr: in Quick Look, the video player or the opener of its type. schnattr downloads missing
  files first.
- `S` saves every file of a message to `~/Downloads`, under the name of the sender. A taken name
  gets ` 2`, ` 3` and so on before the extension. schnattr downloads missing files first.
- `f` finds a chat. It ignores case and accents, and the letters do not have to be next to each
  other: `mir` finds "Mira" and "Mila Rose". Enter opens the chat.
- `/` searches messages: in all networks from the All tab, in one network from a network tab, or
  in the open chat. Enter jumps to the message, also deep in the history. `G` goes back to the
  newest message.
- `ctrl+b` hides the chat list and sets the minimal layout. `ctrl+b` again shows the list in the
  layout from before.
- `B` changes between the minimal and the maximal layout for this run. The config file keeps its
  value.
- `:` opens the command line. Tab completes a command, and `:help` lists all commands.

| Command | What it does |
|---------|--------------|
| `:delete` | Delete the chat in the list, or your own message in the chat. |
| `:block` | Report the chat as spam, block it and delete it. |
| `:mute` | Mute or unmute the chat. |
| `:notify` | Turn the notifications to the opposite of `notifications` in the config, until you quit. If the config turns them off, `:notify` allows them. Else it silences them. The bell on the status bar shows the state: green while they go out, red and crossed while they are silent. |
| `:pin` | Pin or unpin the chat. |
| `:read-all` | Mark all chats of the current tab as read. |
| `:reload` | Load the chat list again. |
| `:logout` | Log out the account of the chat, as `schnattr logout` does. |

`:delete`, `:block` and `:logout` ask for `y` first. With `!`, for example `:delete!`, they run at
once.

Text that you do not send stays with its chat as a draft, also after a restart. A pencil marks a
chat with a draft. When you open a chat with unread messages, the cursor goes to the first unread
one.

The mouse works too: click a tab, a chat, a message or a search result, and scroll with the wheel.
To select text, hold Shift and drag.

If the window is narrower than 60 columns, the chat list sits above the chat, and the mode shows
as one letter.

## How schnattr behaves

### Sending

schnattr sends offline-first. A new message shows at once as pending (○). When the account is
connected, the daemon sends it. After a failure, the daemon tries again with longer delays. A
message that cannot go out shows ✗. `s` queues it again.

`:delete` on a pending or failed message deletes it before it goes out. The network never gets
it. If the daemon sends the message at that moment, the delete fails. Then try again a moment
later.

On Signal, a text with an https link gets a link preview, as in the official apps. The daemon
loads the page from your Mac, so the site sees the address of your Mac once.

### Other programs on your Mac

Every program that runs as your user can talk to the daemon: read chats, send texts and change
the state of chats. The macOS Keychain gives the same programs your tokens. The daemon refuses
three requests from a program that is not schnattr itself:

- a logout
- a stop of the daemon
- a send of a file from your disk

### Read state

When you open a chat, schnattr marks it as read. While the terminal has the focus, schnattr also
marks new messages in the open chat as read. schnattr marks a chat as read only up to the newest
message that you saw.

- Signal and WhatsApp send read receipts to the senders and sync the read state to your other
  devices.
- Telegram and Slack always mark the chat as read on the network, also with
  `read_receipts = "never"`. Telegram senders see the read. Slack shows it to no one else.
- iMessage gets reads from the phone, but schnattr cannot mark messages as read on the Mac.

### Mute, pin, block and delete

- `:mute` mutes or unmutes a Telegram or WhatsApp chat on the network, so the phone shows the
  same mute. Signal, Slack and iMessage have no mute that schnattr can set.
- `:pin` is local to schnattr. If the network no longer lists a pinned chat or a chat with a
  draft, schnattr keeps it, dims it and marks it as gone.
- `:block` on Telegram and WhatsApp reports the chat as spam, blocks the sender (or leaves the
  group) and deletes the chat. On Signal, it tells your phone to block the contact. iMessage and
  Slack have no block, so schnattr only hides the chat. `schnattr unblock <id>` lifts a block,
  and the chat comes back with its next message.
- `:delete` in the chat list deletes the chat in schnattr. Telegram, WhatsApp and Signal also
  delete it for you (not for the others) on the network. Slack and iMessage cannot delete chats,
  so `:delete` changes nothing there. A deleted chat comes back only with a new message, without
  its old history.

### Names and pictures

Names come from Signal contacts and profiles, and from the macOS Contacts database for phone
numbers and e-mail addresses. An iMessage chat shows the photo from Contacts, or the photo that
the person shares through iMessage.

The daemon reads a changed Contacts database within 5 minutes. A chat gets its new name or photo
only when its network announces the chat again, at the next daemon start. If you add or rename
a contact in macOS Contacts, run `schnattr daemon restart`.

### Network limits

- **iMessage:** schnattr reads `chat.db` and sends through Messages.app. AppleScript cannot
  react, edit, delete, reply, mark as read or block. schnattr hides chats that Messages files
  under Unknown Senders or Junk. SMS and MMS group chats are read-only.
- **Signal:** a linked device gets no history from before the link.
- **Telegram:** if you are not an administrator, broadcast channels are read-only.
- **WhatsApp:** schnattr uses an unofficial client. See the caution under [Log in](#whatsapp).
- **Slack:** Slack has no read receipts, no block and no mute. Threads show as replies in the
  channel. Custom emoji show as `:name:`.

## Report a bug

Open an issue at <https://github.com/vibegefrickel/schnattr/issues>. Include the output of
`schnattr --version` and `schnattr doctor`, and the last lines of
`~/.local/share/schnattr/daemon.log`.

The log contains no message text at the default level. With `RUST_LOG=debug`, the log can
contain message text. Read the log before you attach it.

## Development

```sh
brew install cargo-nextest cargo-deny cargo-llvm-cov
just          # format check, clippy, tests, rustdoc and cargo deny
just run      # build and start the TUI
just --list   # all recipes
```

`AGENTS.md` has the code layout, the rules and the workflow for contributors. The design is in
`docs/plan.md`.

## AI assistance

The maintainer writes schnattr with the help of Claude by Anthropic, mainly the models Claude Opus
and Claude Fable. The maintainer reviews and tests each change.

## License

The license of schnattr is AGPL-3.0-only. See `LICENSE`. schnattr links presage and
libsignal-service-rs, which are AGPL-3.0-only too.
