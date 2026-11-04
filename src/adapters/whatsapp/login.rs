//! Pairing runs inside the daemon's adapter: `WhatsApp` sends the initial sync and the history
//! once, to the first connection after pairing, so that connection must be the one that keeps
//! running. `schnattr login whatsapp` only shows the codes the adapter emits.

use whatsapp_rust::prelude::Event as WaEvent;

/// Why a running client has to stop: the adapter is restarted (and waits for a login) after.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// Codes ran out or the phone refused; the store is still unpaired.
    PairingFailed,
    /// The phone removed this device; the stored keys are dead.
    LoggedOut,
}

/// Whether `ev` ends this client's run.
pub(super) fn stop_reason(ev: &WaEvent) -> Option<Stop> {
    match ev {
        WaEvent::PairError(_) | WaEvent::PairingQrCodesExhausted(_) => Some(Stop::PairingFailed),
        WaEvent::LoggedOut(_) => Some(Stop::LoggedOut),
        _ => None,
    }
}

/// Print one pairing code as a terminal QR, with the plain payload as a fallback.
pub fn show_code(code: &str, valid_secs: u64) {
    let hint = format!(
        "Phone: WhatsApp > Linked devices > Link a device, then scan (valid {valid_secs} s):"
    );
    crate::prompt::show_qr(&hint, code);
}
