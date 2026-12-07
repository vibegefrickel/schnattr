//! grammers `Session` persisted as JSON, readable by the owner only. grammers' own storage
//! bundles a second SQLite (libsql), which clashes at link time.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex as StdMutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, Result};
use grammers_session::{
    BoxFuture, Session, SessionData,
    types::{ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState},
};
use serde::{Deserialize, Serialize};

use crate::adapters::common;

#[derive(Serialize, Deserialize)]
struct Persisted {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peers: Vec<PeerInfo>,
    updates_state: UpdatesState,
}

pub(crate) struct FileSession {
    path: PathBuf,
    data: StdMutex<SessionData>,
    dirty: AtomicBool,
}

#[derive(Debug)]
pub(crate) struct FileSessionError;

impl std::fmt::Display for FileSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "telegram session error")
    }
}

impl std::error::Error for FileSessionError {}

impl FileSession {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let mut data = SessionData::default();
        // Anything `exists` cannot see (a parent that is a file) is a fresh session too.
        if path.exists()
            && let Some(p) = common::read_json::<Persisted>(path).context("telegram session")?
        {
            data.home_dc = p.home_dc;
            for o in p.dc_options {
                data.dc_options.insert(o.id, o);
            }
            for peer in p.peers {
                data.peer_infos.insert(peer.id(), peer);
            }
            data.updates_state = p.updates_state;
        }
        Ok(Self {
            path: path.to_path_buf(),
            data: StdMutex::new(data),
            dirty: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> MutexGuard<'_, SessionData> {
        common::lock(&self.data)
    }

    pub(super) fn touch(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// If the session changed since the last flush, write it (atomic rename, mode 0600).
    pub(crate) fn flush(&self) -> Result<()> {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let res = self.write();
        if res.is_err() {
            // Keep the change pending. If not, a failed write loses the auth key in silence.
            self.dirty.store(true, Ordering::SeqCst);
        }
        res
    }

    fn write(&self) -> Result<()> {
        let p = {
            let d = self.lock();
            Persisted {
                home_dc: d.home_dc,
                dc_options: d.dc_options.values().cloned().collect(),
                peers: d.peer_infos.values().cloned().collect(),
                updates_state: d.updates_state.clone(),
            }
        };
        // The file holds the account's authorization key: owner-only from the first byte.
        common::write_json(&self.path, &p)
    }

    /// Where the history backfill keeps its progress: next to the session file.
    pub(super) fn backfill_path(&self) -> PathBuf {
        self.path.with_file_name(BACKFILL_FILE)
    }
}

/// Progress of the Telegram history backfill, beside `telegram.json`.
const BACKFILL_FILE: &str = "telegram-backfill.json";

impl Session for FileSession {
    type Error = FileSessionError;

    fn home_dc_id(&self) -> Result<i32, FileSessionError> {
        Ok(self.lock().home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            self.lock().home_dc = dc_id;
            self.touch();
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, FileSessionError> {
        Ok(self.lock().dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), FileSessionError>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.lock().dc_options.insert(dc_option.id, dc_option);
            self.touch();
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, FileSessionError>> {
        Box::pin(async move { Ok(self.lock().peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            // Every message carries its peers. Only a real change can mark the file as dirty.
            let changed = {
                let mut data = self.lock();
                if let Some(known) = data.peer_infos.get_mut(&peer.id()) {
                    let before = known.clone();
                    known.extend_info(&peer);
                    *known != before
                } else {
                    data.peer_infos.insert(peer.id(), peer);
                    true
                }
            };
            if changed {
                self.touch();
            }
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, FileSessionError>> {
        Box::pin(async move { Ok(self.lock().updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            // The flush tick syncs the full state every few seconds. Only a real change can mark
            // the file as dirty.
            let changed = {
                let mut data = self.lock();
                let before = data.updates_state.clone();
                let state = &mut data.updates_state;
                match update {
                    UpdateState::All(all) => *state = all,
                    UpdateState::Primary { pts, date, seq } => {
                        state.pts = pts;
                        state.date = date;
                        state.seq = seq;
                    }
                    UpdateState::Secondary { qts } => state.qts = qts,
                    UpdateState::Channel { id, pts } => {
                        match state.channels.iter_mut().find(|c| c.id == id) {
                            Some(channel) => channel.pts = pts,
                            None => state.channels.push(ChannelState { id, pts }),
                        }
                    }
                }
                data.updates_state != before
            };
            if changed {
                self.touch();
            }
            Ok(())
        })
    }
}
