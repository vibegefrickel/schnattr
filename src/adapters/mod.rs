pub(crate) mod common;
pub(crate) mod contacts;
pub(crate) mod imessage;
pub(crate) mod signal;
pub(crate) mod slack;
pub(crate) mod sqlite_files;
pub(crate) mod telegram;
pub(crate) mod whatsapp;

use std::path::PathBuf;

use crate::{adapter::Adapter, config::AccountConfig, paths::Paths};

/// Build the adapter for an account config. Every network has one.
pub(crate) fn build(account: &str, cfg: &AccountConfig, paths: &Paths) -> Box<dyn Adapter> {
    match cfg {
        AccountConfig::Signal { .. } => Box::new(signal::SignalAdapter {
            store_path: signal_store(paths, account),
        }),
        AccountConfig::Imessage { .. } => Box::new(imessage::ImessageAdapter { db_path: None }),
        AccountConfig::Whatsapp {
            acknowledge_unofficial,
            ..
        } => Box::new(whatsapp::WhatsappAdapter {
            store_path: whatsapp_store(paths, account),
            acknowledged: *acknowledge_unofficial,
        }),
        AccountConfig::Telegram { .. } => Box::new(telegram::TelegramAdapter {
            session_path: telegram_session(paths, account),
            // 0 = no credentials yet. The adapter then reports that it needs a login.
            api_id: crate::config::telegram_credentials(account, crate::secrets::get)
                .unwrap_or_else(|e| {
                    tracing::warn!("telegram credentials: {e:#}");
                    None
                })
                .map_or(0, |(id, _)| id),
        }),
        AccountConfig::Slack { .. } => Box::new(slack::SlackAdapter {
            account_file: slack_account_file(paths, account),
            api_base: slack::API_BASE.to_owned(),
            credentials: |account| crate::config::slack_credentials(account, crate::secrets::get),
        }),
    }
}

pub(crate) fn telegram_session(paths: &Paths, account: &str) -> PathBuf {
    paths.account_dir(account).join("telegram.json")
}

pub(crate) fn slack_account_file(paths: &Paths, account: &str) -> PathBuf {
    paths.account_dir(account).join("slack.json")
}

pub(crate) fn whatsapp_store(paths: &Paths, account: &str) -> PathBuf {
    paths.account_dir(account).join("whatsapp.db")
}

pub(crate) fn signal_store(paths: &Paths, account: &str) -> PathBuf {
    paths.account_dir(account).join("signal.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Paths {
        Paths {
            config_dir: "/tmp/schnattr-test/config".into(),
            data_dir: "/tmp/schnattr-test/data".into(),
            cache_dir: "/tmp/schnattr-test/cache".into(),
            downloads_dir: "/tmp/schnattr-test/downloads".into(),
        }
    }

    #[test]
    fn stores_live_under_the_account_directory() {
        let p = paths();
        assert_eq!(
            signal_store(&p, "signal"),
            p.account_dir("signal").join("signal.db")
        );
        assert_eq!(
            whatsapp_store(&p, "whatsapp"),
            p.account_dir("whatsapp").join("whatsapp.db")
        );
        assert_eq!(
            telegram_session(&p, "telegram"),
            p.account_dir("telegram").join("telegram.json")
        );
        assert_eq!(
            slack_account_file(&p, "slack.acme"),
            p.data_dir.join("accounts/slack.acme/slack.json")
        );
    }

    #[test]
    fn build_knows_the_implemented_networks() {
        let p = paths();
        let signal = AccountConfig::Signal { label: None };
        let _built = build("signal", &signal, &p);
        let imessage = AccountConfig::Imessage { label: None };
        let _built = build("imessage", &imessage, &p);
        let whatsapp = AccountConfig::Whatsapp {
            label: None,
            acknowledge_unofficial: false,
        };
        let _built = build("whatsapp", &whatsapp, &p);
        // The adapter reads the Keychain at its start, not here.
        let slack = AccountConfig::Slack { label: None };
        let _built = build("slack.acme", &slack, &p);
    }
}
