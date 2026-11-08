//! The pages of messages that the daemon sends: history and search results, cut to fit the socket.
//! The cached media of a chat, for its gallery.

use anyhow::{Result, anyhow};

use crate::{
    daemon::Daemon,
    ipc::{Request, Response},
    model::{ConvId, Message, SearchScope},
};

/// The daemon cuts a message page at this encoded size, well inside `ipc::MAX_FRAME`. A reply
/// that the server cannot frame reaches the client only as an error. The daemon logs a cut
/// page and replies with `more`, so the client pages on from its edge.
pub(in crate::daemon) const MAX_PAGE_BYTES: usize = 48 * 1024 * 1024;

/// Which end of a page survives a cut. The oldest messages of a forward page and of search
/// results survive (both start where the client asked), and the newest of a backward page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::daemon) enum Keep {
    Front,
    Back,
}

/// `messages` cut to those whose encoded size fits `max_bytes`, counted from the kept end.
pub(in crate::daemon) fn fit_page(
    mut messages: Vec<Message>,
    max_bytes: usize,
    keep: Keep,
) -> Vec<Message> {
    let size = |m: &Message| postcard::experimental::serialized_size(m).unwrap_or(usize::MAX);
    let mut total = 0usize;
    let fits = |m: &&Message| {
        total = total.saturating_add(size(m));
        total <= max_bytes
    };
    let n = match keep {
        Keep::Front => messages.iter().take_while(fits).count(),
        Keep::Back => messages.iter().rev().take_while(fits).count(),
    };
    if n < messages.len() {
        tracing::warn!(
            "a page of {} messages is cut to {n} to fit the socket",
            messages.len()
        );
        match keep {
            Keep::Front => messages.truncate(n),
            Keep::Back => drop(messages.drain(..messages.len() - n)),
        }
    }
    messages
}

/// `page` as a reply, cut to `max_bytes`. The reply has `more` in two cases, and then the
/// client pages on from the edge that it got:
/// - The store filled the page (`limit` rows, or beyond it after the tie completion added a
///   run of equal timestamps).
/// - The cut dropped rows.
pub(in crate::daemon) fn page_response(
    page: Vec<Message>,
    limit: usize,
    max_bytes: usize,
    keep: Keep,
) -> Response {
    let fetched = page.len();
    let messages = fit_page(page, max_bytes, keep);
    let more = fetched >= limit || messages.len() < fetched;
    Response::Messages { messages, more }
}

impl Daemon {
    /// Searches, history pages and the media of a chat.
    pub(super) async fn page_request(&self, req: Request) -> Result<Response> {
        match req {
            Request::Search {
                query,
                limit,
                scope,
            } => self.search(&query, limit, &scope).await,
            Request::History {
                conv,
                before_ts,
                after_ts,
                limit,
            } => self.history(&conv, before_ts, after_ts, limit).await,
            Request::ChatMedia { conv } => self.chat_media(&conv).await,
            _ => Err(anyhow!("not a page request")),
        }
    }

    /// Search results start with the newest hit, so a cut keeps the front.
    async fn search(&self, query: &str, limit: u32, scope: &SearchScope) -> Result<Response> {
        let limit = limit.clamp(1, 500) as usize;
        let hits = self.store.search(query, limit, scope).await?;
        Ok(page_response(hits, limit, MAX_PAGE_BYTES, Keep::Front))
    }

    /// One history page. `after_ts` pages forward from a view that left the newest messages.
    async fn history(
        &self,
        conv: &ConvId,
        before_ts: Option<i64>,
        after_ts: Option<i64>,
        limit: u32,
    ) -> Result<Response> {
        let limit = limit.clamp(1, 500) as usize;
        let (page, keep) = match after_ts {
            Some(after) => (
                self.store.history_after(conv, after, limit).await?,
                Keep::Front,
            ),
            None => (
                self.store.history(conv, before_ts, limit).await?,
                Keep::Back,
            ),
        };
        Ok(page_response(page, limit, MAX_PAGE_BYTES, keep))
    }

    /// The cached media of a chat. The cache trim or a user can remove a file that a row still
    /// names, so the daemon leaves out each path that does not exist.
    async fn chat_media(&self, conv: &ConvId) -> Result<Response> {
        let mut items = self.store.chat_media(conv).await?;
        let items = tokio::task::spawn_blocking(move || {
            items.retain(|item| item.path.exists());
            items
        })
        .await?;
        Ok(Response::ChatMedia(items))
    }
}
