//! `~/.config/schnattr/config.toml`

use std::collections::BTreeMap;

use indexmap::IndexMap;

use anyhow::{Context as _, Result};
use serde::Deserialize;

use tuilibr::frame::Layout;

use crate::{model::Network, paths::Paths};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// The cap for cached attachments per daemon (all accounts together). The oldest go first.
    #[serde(default = "default_media_cache_mb")]
    pub media_cache_mb: u64,
    #[serde(default)]
    pub read_receipts: ReadReceipts,
    #[serde(default)]
    pub notifications: Notifications,
    /// Whether a notification shows the message text (and attachment name). When it is off,
    /// the notification only says who wrote. Notification Center keeps a copy of every
    /// notification that it showed.
    #[serde(default = "default_true")]
    pub notification_preview: bool,
    #[serde(default)]
    pub icons: Icons,
    /// How the TUI frames its two panes: `minimal` or `maximal` (the default). `B` switches it
    /// for one run.
    #[serde(default, deserialize_with = "layout_by_name")]
    pub layout: Layout,

    /// The file picker for `a` (attach): `auto` (an installed yazi), `none`, or a command.
    /// The `{out}` of the command becomes the file that the picker writes the chosen paths to.
    #[serde(default)]
    pub attach_picker: AttachPicker,
    /// The key is the network name: `[accounts.signal]`, `[accounts.imessage]` and the other
    /// networks. One account per network. The section name is the account id everywhere
    /// (conversation ids, data dirs). Per-workspace networks (Slack) take one sub-section per
    /// workspace instead: `[accounts.slack.acme]` is the account `slack.acme`.
    #[serde(default, deserialize_with = "accounts_by_network")]
    /// In config.toml order. The network tabs of the TUI follow it.
    pub accounts: IndexMap<String, AccountConfig>,
    /// mime pattern -> opener command, for example `"video/*" = "mpv"`. It wins over the
    /// gallery. The default is Quick Look, and mpv for a video.
    #[serde(default)]
    pub open: BTreeMap<String, String>,
    /// The command for enter or `l` on a picture or a video, for a gallery viewer. It gets one
    /// path: the link of the opened file in a folder that holds the cached pictures and videos of the
    /// chat in chat order. Without it, pictures open in Quick Look, and videos play in mpv.
    #[serde(default)]
    pub gallery: Option<String>,
}

const fn default_media_cache_mb() -> u64 {
    2048
}

const fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            media_cache_mb: default_media_cache_mb(),
            notification_preview: true,

            read_receipts: ReadReceipts::default(),
            notifications: Notifications::default(),
            icons: Icons::default(),
            layout: Layout::default(),
            attach_picker: AttachPicker::default(),
            accounts: IndexMap::new(),
            open: BTreeMap::new(),
            gallery: None,
        }
    }
}

/// `attach_picker`: which program picks files to attach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) enum AttachPicker {
    /// With yazi on PATH, yazi. Else the user types the path.
    #[default]
    Auto,
    /// Always type the path (Tab completes).
    None,
    /// A chooser command, split on whitespace. `{out}` is the file that it writes the chosen
    /// paths to (one per line), `{dir}` the directory that it starts in.
    Command(String),
}

impl TryFrom<String> for AttachPicker {
    type Error = String;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        match value.trim() {
            "auto" => Ok(Self::Auto),
            "none" => Ok(Self::None),
            command if command.contains("{out}") => Ok(Self::Command(command.to_owned())),
            other => Err(format!(
                "attach_picker {other:?}: use \"auto\", \"none\" or a command containing {{out}}, \
                 for example \"lf -selection-path={{out}}\""
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadReceipts {
    #[default]
    OnOpen,
    Never,
}

/// How the TUI announces new messages in conversations that are not on screen.
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Notifications {
    /// An installed terminal-notifier (a click brings the terminal to the front), else
    /// `osascript`
    #[default]
    Auto,
    /// macOS notification centre via `osascript display notification`. macOS files these under
    /// Script Editor, so a click opens Script Editor
    Osascript,
    Off,
}

/// Network markers in the TUI.
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Icons {
    /// Nerd Fonts glyphs (needs a terminal with the symbols, Ghostty has them built in)
    #[default]
    Nerd,
    /// Network names as text
    Text,
}

/// Per-network settings. The section name selects the variant, never a field.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum AccountConfig {
    Signal {
        #[serde(default)]
        label: Option<String>,
    },
    Imessage {
        #[serde(default)]
        label: Option<String>,
    },
    Whatsapp {
        #[serde(default)]
        label: Option<String>,
        /// Off by default. The adapter then only shows the terms-of-service notice.
        #[serde(default)]
        acknowledge_unofficial: bool,
    },
    /// `schnattr login` keeps `api_id` and `api_hash` in the Keychain.
    Telegram {
        #[serde(default)]
        label: Option<String>,
    },
    /// One Slack workspace, `[accounts.slack.<workspace>]`. The tokens live in the Keychain.
    Slack {
        #[serde(default)]
        label: Option<String>,
    },
}

/// The `layout` value through the parser of tuilibr, so every app accepts the same names.
fn layout_by_name<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Layout, D::Error> {
    use serde::de::Error as _;
    let name = String::deserialize(d)?;
    name.parse().map_err(D::Error::custom)
}

/// The `[accounts]` table in file order: one account per network section, one per Slack
/// workspace, and an error that names the valid sections.
fn accounts_by_network<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<IndexMap<String, AccountConfig>, D::Error> {
    use serde::de::Error as _;
    // toml's `preserve_order` keeps the sections in file order.
    let raw: toml::map::Map<String, toml::Value> = Deserialize::deserialize(d)?;
    let mut out = IndexMap::new();
    for (network, value) in raw {
        let Some(known) = Network::ALL.into_iter().find(|n| n.name() == network) else {
            return Err(D::Error::custom(format!(
                "[accounts.{network}]: unknown network. Sections are named {}.",
                Network::ALL.map(Network::name).join(", ")
            )));
        };
        if known == Network::Slack {
            for (id, acc) in workspace_accounts(&network, value).map_err(D::Error::custom)? {
                out.insert(id, acc);
            }
        } else {
            let acc = account_config(&network, &network, value).map_err(D::Error::custom)?;
            out.insert(network, acc);
        }
    }
    Ok(out)
}

/// The accounts of a per-workspace network, in file order: one per sub-section.
fn workspace_accounts(
    network: &str,
    value: toml::Value,
) -> std::result::Result<Vec<(String, AccountConfig)>, String> {
    let toml::Value::Table(table) = value else {
        return Err(format!("[accounts.{network}] must be a section"));
    };
    let example =
        format!("[accounts.{network}.<workspace>], for example [accounts.{network}.acme]");
    if table.is_empty() {
        return Err(format!("[accounts.{network}]: add one {example}"));
    }
    table
        .into_iter()
        .map(|(name, value)| {
            if !value.is_table() {
                return Err(format!(
                    "[accounts.{network}]: `{name}` is not a workspace. Settings go into {example}."
                ));
            }
            let id = format!("{network}.{name}");
            if !is_workspace_name(&name) {
                return Err(format!(
                    "[accounts.{id}]: workspace names use only a-z, 0-9 and -"
                ));
            }
            let acc = account_config(&id, network, value)?;
            Ok((id, acc))
        })
        .collect()
}

/// A workspace name is safe inside ids and Keychain keys: no dots, colons or upper case.
pub(crate) fn is_workspace_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// One section as the account config of `network`. `section` names it in errors.
fn account_config(
    section: &str,
    network: &str,
    value: toml::Value,
) -> std::result::Result<AccountConfig, String> {
    if !value.is_table() {
        return Err(format!("[accounts.{section}] must be a section"));
    }
    toml::Value::Table(toml::map::Map::from_iter([(network.to_owned(), value)]))
        .try_into()
        .map_err(|e| format!("[accounts.{section}]: {e}"))
}

impl AccountConfig {
    pub(crate) const fn network(&self) -> Network {
        match self {
            Self::Signal { .. } => Network::Signal,
            Self::Imessage { .. } => Network::Imessage,
            Self::Whatsapp { .. } => Network::Whatsapp,
            Self::Telegram { .. } => Network::Telegram,
            Self::Slack { .. } => Network::Slack,
        }
    }

    pub(crate) fn label(&self) -> Option<&str> {
        match self {
            Self::Signal { label, .. }
            | Self::Imessage { label, .. }
            | Self::Whatsapp { label, .. }
            | Self::Telegram { label, .. }
            | Self::Slack { label, .. } => label.as_deref(),
        }
    }
}

/// The Keychain items that `schnattr login --reset` and `schnattr logout` forget for an account on
/// this network.
pub(crate) const fn secret_names(network: Network) -> &'static [&'static str] {
    match network {
        Network::Telegram => &["api_id", "api_hash"],
        Network::Slack => &[SLACK_USER_TOKEN, SLACK_APP_TOKEN],
        Network::Signal | Network::Imessage | Network::Whatsapp => &[],
    }
}

/// The Keychain item names of the tokens of a Slack account, `<account>.user_token` and
/// `.app_token`.
pub(crate) const SLACK_USER_TOKEN: &str = "user_token";
pub(crate) const SLACK_APP_TOKEN: &str = "app_token";

/// The tokens of a Slack workspace, as far as the Keychain has them. The user token (`xoxp-`)
/// is for the Web API, the app-level token (`xapp-`) for Socket Mode.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct SlackTokens {
    pub user: Option<String>,
    pub app: Option<String>,
}

impl SlackTokens {
    /// Both tokens, or `None` while the account still needs `schnattr login`.
    pub(crate) fn both(self) -> Option<(String, String)> {
        self.user.zip(self.app)
    }
}

/// Never print a token, not even in a debug log line.
impl std::fmt::Debug for SlackTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackTokens")
            .field("user", &self.user.as_ref().map(|_| "…"))
            .field("app", &self.app.as_ref().map(|_| "…"))
            .finish()
    }
}

/// The tokens of a Slack account through `lookup` (`secrets::get`, the Keychain). They never go
/// into the config file.
pub(crate) fn slack_credentials(
    account: &str,
    lookup: impl Fn(&str) -> Result<Option<String>>,
) -> Result<SlackTokens> {
    let token = |name| -> Result<Option<String>> {
        Ok(lookup(&crate::secrets::key(account, name))?.filter(|t| !t.is_empty()))
    };
    Ok(SlackTokens {
        user: token(SLACK_USER_TOKEN)?,
        app: token(SLACK_APP_TOKEN)?,
    })
}

/// The `api_id` and `api_hash` of a Telegram account through `lookup` (`secrets::get`, the
/// Keychain). `None` until `schnattr login` stored both.
pub(crate) fn telegram_credentials(
    account: &str,
    lookup: impl Fn(&str) -> Result<Option<String>>,
) -> Result<Option<(i32, String)>> {
    let id = lookup(&crate::secrets::key(account, "api_id"))?.and_then(|v| v.parse().ok());
    let hash = lookup(&crate::secrets::key(account, "api_hash"))?;
    Ok(id.zip(hash))
}

/// Read the config. If there is none yet, write the commented template first. The value is
/// `true` for the call that wrote it (the first run).
pub(crate) fn load(paths: &Paths) -> Result<(Config, bool)> {
    let file = paths.config_file();
    let created = !file.exists();
    if created {
        std::fs::create_dir_all(&paths.config_dir)?;
        std::fs::write(&file, TEMPLATE).with_context(|| format!("write {}", file.display()))?;
    }
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    let cfg = parse(&text).with_context(|| format!("parse {}", file.display()))?;
    Ok((cfg, created))
}

/// The config from its toml text. An unknown key is an error.
pub(crate) fn parse(text: &str) -> Result<Config> {
    Ok(toml::from_str(text)?)
}

const TEMPLATE: &str = r#"# schnattr configuration. The keys are explained in the README.

media_cache_mb = 2048           # cached attachments beyond this are dropped, oldest first
                                # (messages are never deleted)
read_receipts = "on_open"       # on_open (tell senders when you open the chat) | never
notifications = "auto"          # auto (terminal-notifier if installed, else osascript) | osascript | off
notification_preview = true     # false: notifications name the sender only, never the text
icons         = "nerd"          # nerd (needs a Nerd Font in the terminal) | text
layout        = "maximal"       # maximal (rounded boxes) | minimal (one line between the panes)
attach_picker = "auto"          # auto (yazi if installed) | none | a command with {out}
# The command for enter or `l` on a picture or a video. It gets one file in a folder that holds
# the cached pictures and videos of the chat, named in chat order. Without it, pictures open in
# Quick Look, and videos play in mpv. The command starts apart from this terminal, so a viewer that
# draws in a terminal needs a window of its own, for example:
# gallery = "open -na Ghostty.app --args -e /Users/me/.local/bin/phewr"

# Accounts are named after their network, one per network. The name is the account id in
# chat ids and data directories. An empty section enables the account. `label` names
# the account in the TUI instead of its id.
[accounts.signal]
# label = "Phone"

[accounts.imessage]

# [accounts.telegram]            # `schnattr login telegram` asks for api_id / api_hash
                                 # (https://my.telegram.org) and keeps them in the Keychain

# [accounts.whatsapp]
# acknowledge_unofficial = true

# Slack takes one section per workspace. The name (a-z, 0-9, -) makes the account id
# "slack.acme". `schnattr login slack.acme` prints the app manifest and keeps the tokens in
# the Keychain. Every channel you are a member of comes, and every member of the workspace
# is a chat to write to.
# [accounts.slack.acme]

# Openers by mime pattern for `o`, enter or `l`. An opener wins over the gallery.
# Without one, a video plays in mpv, and any other file shows in Quick Look.
# A value is a command line: its words (split at spaces) come before the file. mpv shows no
# window for audio unless asked to.
[open]
# "video/*" = "mpv"
# "audio/*" = "mpv --force-window=immediate"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_keep_the_order_of_the_file() {
        let cfg = parse(
            "[accounts.signal]\n[accounts.imessage]\n[accounts.telegram]\n[accounts.whatsapp]\nacknowledge_unofficial = true\n",
        )
        .unwrap();
        let ids: Vec<&str> = cfg.accounts.keys().map(String::as_str).collect();
        assert_eq!(ids, ["signal", "imessage", "telegram", "whatsapp"]);
    }

    #[test]
    fn attach_picker_takes_auto_none_or_a_command_with_out() {
        let picker = |text: &str| parse(text).map(|c| c.attach_picker);
        assert_eq!(picker("").unwrap(), AttachPicker::Auto);
        assert_eq!(
            picker("attach_picker = \"none\"").unwrap(),
            AttachPicker::None
        );
        assert_eq!(
            picker("attach_picker = \"lf -selection-path={out}\"").unwrap(),
            AttachPicker::Command("lf -selection-path={out}".into())
        );
        let err = picker("attach_picker = \"yazi\"").unwrap_err();
        assert!(format!("{err:#}").contains("containing {out}"), "{err:#}");
    }

    #[test]
    fn template_parses_and_defaults_apply() {
        let cfg = parse(TEMPLATE).unwrap();
        assert_eq!(cfg.media_cache_mb, 2048);
        assert_eq!(cfg.read_receipts, ReadReceipts::OnOpen);
        assert_eq!(cfg.notifications, Notifications::Auto);
        assert_eq!(cfg.icons, Icons::Nerd);
        assert_eq!(cfg.layout, Layout::Maximal);
        assert_eq!(cfg.attach_picker, AttachPicker::Auto);

        assert_eq!(cfg.accounts.len(), 2);
        assert_eq!(cfg.accounts["imessage"].network(), Network::Imessage);
        assert_eq!(cfg.accounts["signal"].network(), Network::Signal);
        let err = format!(
            "{:#}",
            parse("[accounts.telegram]\napi_id = 1\n").unwrap_err()
        );
        assert!(
            err.contains("unknown field `api_id`"),
            "Keychain only: {err}"
        );
        let minimal = parse("[accounts.signal]\n").unwrap();
        assert_eq!(minimal.notifications, Notifications::Auto);
        assert_eq!(minimal.media_cache_mb, 2048);
        assert_eq!(parse("media_cache_mb = 512\n").unwrap().media_cache_mb, 512);
        assert!(parse("bogus = 1").is_err(), "unknown keys are rejected");
        let err = format!(
            "{:#}",
            parse("[accounts.signal]\nnetwork = \"telegram\"\n").unwrap_err()
        );
        assert!(
            err.contains("[accounts.signal]: unknown field `network`"),
            "the section names the network: {err}"
        );
        let err = parse("[accounts.sig]\n").unwrap_err().to_string();
        assert!(err.contains("unknown network"), "{err}");
        let whatsapp = parse("[accounts.whatsapp]\n").unwrap();
        assert!(
            matches!(
                whatsapp.accounts["whatsapp"],
                AccountConfig::Whatsapp {
                    acknowledge_unofficial: false,
                    ..
                }
            ),
            "whatsapp loads without the acknowledgement. The adapter shows the notice"
        );
    }

    #[test]
    fn load_writes_the_template_once_and_names_the_file_on_errors() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config_dir: dir.path().join("config"),
            data_dir: dir.path().join("data"),
            cache_dir: dir.path().join("cache"),
            downloads_dir: dir.path().join("downloads"),
        };
        let (cfg, created) = load(&paths).unwrap();
        assert!(created);
        assert_eq!(cfg.accounts.len(), 2);
        assert_eq!(
            std::fs::read_to_string(paths.config_file()).unwrap(),
            TEMPLATE
        );
        assert!(!load(&paths).unwrap().1, "written only once");
        std::fs::write(paths.config_file(), "media_cache_mb = 7\n").unwrap();
        assert_eq!(
            load(&paths).unwrap().0.media_cache_mb,
            7,
            "an existing file is kept"
        );
        std::fs::write(paths.config_file(), "media_cache_mb = \"x\"\n").unwrap();
        let err = load(&paths).unwrap_err().to_string();
        assert!(
            err.starts_with("parse ") && err.ends_with("config.toml"),
            "{err}"
        );
    }

    #[test]
    fn notification_preview_defaults_on_and_can_be_switched_off() {
        assert!(parse("").unwrap().notification_preview);
        assert!(
            !parse("notification_preview = false")
                .unwrap()
                .notification_preview
        );
    }

    #[test]
    fn notifications_are_auto_osascript_or_off() {
        assert_eq!(
            parse("notifications = \"off\"").unwrap().notifications,
            Notifications::Off
        );
        assert_eq!(
            parse("notifications = \"osascript\"")
                .unwrap()
                .notifications,
            Notifications::Osascript
        );
        parse("notifications = \"terminal\"").unwrap_err();
    }

    #[test]
    fn layout_is_maximal_by_default_and_parses_the_names_of_tuilibr() {
        assert_eq!(parse("").unwrap().layout, Layout::Maximal);
        assert_eq!(Config::default().layout, Layout::Maximal);
        assert_eq!(
            parse("layout = \"minimal\"").unwrap().layout,
            Layout::Minimal
        );
        assert_eq!(
            parse("layout = \"MAXIMAL\"").unwrap().layout,
            Layout::Maximal
        );
        let err = format!("{:#}", parse("layout = \"boxed\"").unwrap_err());
        assert!(err.contains("unknown layout \"boxed\""), "{err}");
    }

    #[test]
    fn defaults_match_an_empty_file() {
        let empty = parse("").unwrap();
        let default = Config::default();
        assert_eq!(empty.media_cache_mb, default.media_cache_mb);
        assert_eq!(empty.read_receipts, default.read_receipts);
        assert!(default.accounts.is_empty() && default.open.is_empty());
    }

    #[test]
    fn unknown_keys_and_bad_values_are_refused_with_their_line() {
        let err = parse("media_cache_mb = 512\nhistory_days = 90\n").unwrap_err();
        assert!(format!("{err:#}").contains("history_days"), "{err:#}");
        let err = parse("media_cache_mb = \"x\"\n").unwrap_err().to_string();
        assert!(err.contains("line 1"), "{err}");
    }

    #[test]
    fn every_section_knows_its_network_and_label() {
        let cfg = parse(
            "[accounts.signal]\nlabel = \"Phone\"\n[accounts.imessage]\n\
             [accounts.whatsapp]\nacknowledge_unofficial = true\n[accounts.telegram]\n\
             [accounts.slack.acme]\n",
        )
        .unwrap();
        for (id, acc) in &cfg.accounts {
            let name = acc.network().name();
            assert!(id == name || id.starts_with(&format!("{name}.")), "{id}");
        }
        assert_eq!(cfg.accounts["signal"].label(), Some("Phone"));
        assert!(
            cfg.accounts
                .iter()
                .filter(|(id, _)| *id != "signal")
                .all(|(_, a)| a.label().is_none())
        );
    }

    #[test]
    fn telegram_credentials_come_from_the_keychain() {
        let keychain = |key: &str| {
            Ok(match key {
                "telegram.api_id" => Some("42".to_owned()),
                "telegram.api_hash" => Some("abc".to_owned()),
                _ => None,
            })
        };
        assert_eq!(
            telegram_credentials("telegram", keychain).unwrap(),
            Some((42, "abc".to_owned()))
        );
        assert_eq!(
            telegram_credentials("other", keychain).unwrap(),
            None,
            "nothing stored for this account"
        );
        let garbage = |_: &str| Ok(Some("not a number".to_owned()));
        assert_eq!(telegram_credentials("telegram", garbage).unwrap(), None);
        let locked = |_: &str| Err(anyhow::anyhow!("locked"));
        telegram_credentials("telegram", locked).unwrap_err();
    }

    #[test]
    fn slack_workspaces_become_dotted_accounts_in_file_order() {
        let cfg = parse(
            "[accounts.signal]\n[accounts.slack.clientco]\n\
             [accounts.slack.acme]\nlabel = \"ACME\"\n\
             [accounts.imessage]\n",
        )
        .unwrap();
        let ids: Vec<&str> = cfg.accounts.keys().map(String::as_str).collect();
        assert_eq!(ids, ["signal", "slack.clientco", "slack.acme", "imessage"]);
        let AccountConfig::Slack { label } = &cfg.accounts["slack.acme"] else {
            panic!("not a Slack account");
        };
        assert_eq!(label.as_deref(), Some("ACME"));
        assert_eq!(cfg.accounts["slack.acme"].network(), Network::Slack);
    }

    #[test]
    fn an_account_that_is_not_a_section_is_refused_with_its_name() {
        let err = parse("[accounts]\nsignal = 1\n").unwrap_err().to_string();
        assert!(err.contains("[accounts.signal] must be a section"), "{err}");
    }

    #[test]
    fn slack_sections_are_refused_unless_they_name_a_workspace() {
        let error = |text: &str| parse(text).unwrap_err().to_string();
        let flat = error("[accounts.slack]\nlabel = \"ACME\"\n");
        assert!(
            flat.contains("`label` is not a workspace") && flat.contains("[accounts.slack.acme]"),
            "{flat}"
        );
        let empty = error("[accounts.slack]\n");
        assert!(
            empty.contains("add one [accounts.slack.<workspace>]"),
            "{empty}"
        );
        for bad in ["ACME", "a.b", "a:b", "a b", "", "ä"] {
            let err = error(&format!("[accounts.slack.{bad:?}]\n"));
            assert!(err.contains("use only a-z, 0-9 and -"), "{bad}: {err}");
        }
        let unknown = error("[accounts.slack.acme]\ntoken = \"xoxp-1\"\n");
        assert!(
            unknown.contains("[accounts.slack.acme]: unknown field `token`"),
            "{unknown}"
        );
        let tagged = error("[accounts.slack.acme]\nnetwork = \"slack\"\n");
        assert!(tagged.contains("unknown field `network`"), "{tagged}");
        assert!(error("[accounts]\nslack = 1\n").contains("[accounts.slack] must be a section"));
        assert!(is_workspace_name("client-co2"));
        assert!(!is_workspace_name(""));
    }

    #[test]
    fn slack_credentials_come_from_the_keychain_only() {
        let keychain = |key: &str| {
            Ok(match key {
                "slack.acme.user_token" => Some("xoxp-1".to_owned()),
                "slack.acme.app_token" => Some("xapp-1".to_owned()),
                "slack.half.user_token" => Some("xoxp-2".to_owned()),
                "slack.half.app_token" => Some(String::new()),
                _ => None,
            })
        };
        let acme = slack_credentials("slack.acme", keychain).unwrap();
        assert_eq!(acme.user.as_deref(), Some("xoxp-1"));
        assert_eq!(
            acme.clone().both(),
            Some(("xoxp-1".to_owned(), "xapp-1".to_owned()))
        );
        assert_eq!(
            format!("{acme:?}"),
            r#"SlackTokens { user: Some("…"), app: Some("…") }"#,
            "tokens never reach a log"
        );
        let half = slack_credentials("slack.half", keychain).unwrap();
        assert_eq!(half.app, None, "an empty item counts as missing");
        assert_eq!(half.both(), None);
        assert_eq!(
            slack_credentials("slack.other", keychain).unwrap(),
            SlackTokens::default()
        );
        let locked = |_: &str| Err(anyhow::anyhow!("locked"));
        slack_credentials("slack.acme", locked).unwrap_err();
        let slack = AccountConfig::Slack { label: None };
        assert_eq!(secret_names(slack.network()), ["user_token", "app_token"]);
        let telegram = &parse("[accounts.telegram]\n").unwrap().accounts["telegram"];
        assert_eq!(secret_names(telegram.network()), ["api_id", "api_hash"]);
        let imessage = &parse("[accounts.imessage]\n").unwrap().accounts["imessage"];
        assert!(secret_names(imessage.network()).is_empty());
    }
}
