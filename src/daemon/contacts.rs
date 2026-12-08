//! macOS Contacts in the daemon: the first load at start and the reload when the databases
//! change.

use std::{sync::Arc, time::Duration};

use futures::FutureExt as _;

use super::watchdog;
use crate::adapters;

/// The first load of macOS Contacts. `serve` starts the watched reload after it.
pub(super) async fn load_contacts() -> Arc<adapters::contacts::Contacts> {
    let contacts = first_contacts_load(adapters::contacts::Contacts::load()).await;
    tracing::info!(
        "contacts: {} phone/e-mail entries from macOS Contacts",
        contacts.entries()
    );
    Arc::new(contacts)
}

/// A corrupt Contacts database must not stop the daemon at each start. A panicking first load
/// gives an empty book, and the reload tries again at its next check.
pub(super) async fn first_contacts_load(
    load: impl Future<Output = adapters::contacts::Contacts>,
) -> adapters::contacts::Contacts {
    std::panic::AssertUnwindSafe(load)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| {
            tracing::error!(
                "contacts: the first load panicked: {}. The daemon starts without Contacts names \
                 and tries again at the next check.",
                watchdog::panic_text(panic.as_ref())
            );
            adapters::contacts::Contacts::default()
        })
}

/// The adapters read new names at their next lookup. A chat title changes only when its adapter
/// announces the chat again. The databases change rarely, so a slow mtime check is enough.
pub(super) async fn reload_contacts(contacts: Arc<adapters::contacts::Contacts>) {
    run_contacts_checks(CONTACTS_CHECK, || {
        let contacts = Arc::clone(&contacts);
        async move {
            if contacts.stale() {
                contacts.reload().await;
                tracing::info!("contacts: reloaded, {} entries", contacts.entries());
            }
        }
    })
    .await;
}

/// How often the contacts reload looks at the modification times of the databases.
pub(super) const CONTACTS_CHECK: Duration = Duration::from_secs(300);

/// Run `step` after each `period`. Log a panicking step (a corrupt Contacts database), and let
/// the next period try again. So only a panic of the loop itself reaches the watchdog.
#[expect(clippy::infinite_loop, reason = "runs for the daemon's lifetime")]
pub(super) async fn run_contacts_checks<F, Step>(period: Duration, mut step: F)
where
    F: FnMut() -> Step,
    Step: Future<Output = ()>,
{
    let mut ticks = tokio::time::interval(period);
    ticks.tick().await;
    let mut last_panic = None;
    loop {
        ticks.tick().await;
        let outcome = std::panic::AssertUnwindSafe(step()).catch_unwind().await;
        let panic = outcome.err();
        report_reload_panic(&mut last_panic, panic.as_deref().map(watchdog::panic_text));
    }
}

/// A database that panics at each check must not fill the log. A new panic text logs at
/// `error`, the same text again at `debug`, and a good check forgets the text.
fn report_reload_panic(last: &mut Option<String>, panic: Option<&str>) {
    let Some(text) = panic else {
        *last = None;
        return;
    };
    if last.as_deref() == Some(text) {
        tracing::debug!("contacts: the reload panicked again: {text}");
    } else {
        tracing::error!("contacts: the reload panicked: {text}. The next check tries again.");
        *last = Some(text.to_owned());
    }
}
