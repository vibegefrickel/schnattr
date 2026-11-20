//! `schnattr login signal`: link as a secondary device by scanning a QR code with the phone.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "interactive login flow"
)]

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use futures::{channel::oneshot as fut_oneshot, future};
use presage::{Manager, libsignal_service::configuration::SignalServers};

use super::{load_manager, session::open_store};
use crate::{adapters::sqlite_files, prompt};

/// Link this Mac. With `reset`, drop the current link first. Without it, a linked account stays.
pub(crate) async fn link(store_path: PathBuf, device_name: String, reset: bool) -> Result<()> {
    if reset {
        remove_store(&store_path)?;
        println!(
            "Removed the local link. Also remove the stale entry under Signal > Settings > Linked \
             devices on the phone."
        );
    } else if load_manager(&store_path).await?.is_some() {
        println!(
            "Signal is already linked. To unlink it here and link it again, run `schnattr login \
             signal --reset`. Then remove the stale entry under Signal > Settings > Linked devices \
             on the phone."
        );
        return Ok(());
    }
    let store = open_store(&store_path).await?;
    let (tx, rx) = fut_oneshot::channel();
    let (manager, ()) = future::join(
        Manager::link_secondary_device(store, SignalServers::Production, device_name.clone(), tx),
        async move {
            match rx.await {
                Ok(url) => prompt::show_qr(
                    "On the phone, open Signal > Settings > Linked devices > Link new device. \
                     Then scan this code:",
                    url.as_str(),
                ),
                Err(_) => eprintln!("Linking stopped before a QR code arrived."),
            }
        },
    )
    .await;
    let manager = manager.context("link_secondary_device failed")?;
    // Only the ACI, and only in the log. The phone number and the PNI stay off the terminal.
    tracing::debug!("signal: linked as {}", manager.whoami().await?.aci);
    println!("Linked as {device_name:?}. The daemon picks up the account now.");
    Ok(())
}

/// The presage store and its sqlite side files. A missing file is not an error.
pub(super) fn remove_store(path: &Path) -> Result<()> {
    sqlite_files::remove_with_sidecars(path)
}
