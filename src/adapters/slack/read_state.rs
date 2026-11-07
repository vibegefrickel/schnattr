//! The read positions of Slack: `conversations.info` at start-up and in the `tick` poll,
//! because Slack sends apps no read events.

use std::collections::BTreeMap;

use super::{
    READ_POLL_MAX, State,
    ids::{is_newer, ts_to_ms},
    limiter::Priority,
};
use crate::{
    adapter::{Event, is_permanent},
    adapters::common::lock,
    model::ConvId,
};

/// Where the read positions of Slack stand, and which conversations possibly moved.
#[derive(Debug, Default)]
pub(super) struct ReadState {
    /// The `last_read` of Slack per channel, as the adapter last reported it to the daemon.
    read: BTreeMap<String, String>,
    /// The newest incoming message per channel.
    incoming: BTreeMap<String, String>,
    /// The poll round in which the poll last asked each channel, so that every candidate gets
    /// its turn.
    polled: BTreeMap<String, u64>,
    round: u64,
}

/// The poll asks a channel that nobody ever opened in Slack (zero `last_read`) again only every
/// this many rounds. There can be hundreds of them, and a read there is rare. A channel with a
/// real read position keeps the one-minute cadence.
const NEVER_OPENED_EVERY: u64 = 10;

impl ReadState {
    /// An incoming message at `ts` in `channel`.
    pub(super) fn incoming(&mut self, channel: &str, ts: &str) {
        let newest = self.incoming.entry(channel.to_owned()).or_default();
        if is_newer(ts, newest) {
            ts.clone_into(newest);
        }
    }

    /// Up to `limit` channels with incoming messages past their read position, the longest
    /// unasked first.
    pub(super) fn due(&mut self, limit: usize) -> Vec<String> {
        self.round += 1;
        let round = self.round;
        let mut due: Vec<(u64, String)> = self
            .incoming
            .iter()
            .filter(|(channel, ts)| {
                let read = self.read.get(*channel).map_or("", String::as_str);
                let rested = ts_to_ms(read) == Some(0)
                    && self
                        .polled
                        .get(*channel)
                        .is_some_and(|last| round - last < NEVER_OPENED_EVERY);
                is_newer(ts, read) && !rested
            })
            .map(|(channel, _)| {
                (
                    self.polled.get(channel).copied().unwrap_or(0),
                    channel.clone(),
                )
            })
            .collect();
        due.sort();
        due.truncate(limit);
        for (_, channel) in &due {
            self.polled.insert(channel.clone(), self.round);
        }
        due.into_iter().map(|(_, channel)| channel).collect()
    }

    /// Take the `last_read` of Slack for `channel`. When the marker moved forward, the result is
    /// the new marker in milliseconds. A marker never moves back.
    pub(super) fn read(&mut self, channel: &str, last_read: &str) -> Option<i64> {
        let ms = ts_to_ms(last_read)?;
        let known = self.read.get(channel).map_or("", String::as_str);
        if !is_newer(last_read, known) {
            return None;
        }
        // This also records the zero marker of a never-opened channel, so that the poll does
        // not ask about it every round.
        self.read.insert(channel.to_owned(), last_read.to_owned());
        (ms > 0).then_some(ms)
    }
}

impl State {
    /// Take the `last_read` of Slack for `channel`. A marker that moved forward goes to the
    /// daemon, and the daemon never moves a marker back either.
    pub(super) async fn observe_read(&self, channel: &str, last_read: &str) {
        let moved = lock(&self.read).read(channel, last_read);
        if let Some(upto_ts) = moved {
            let conv = ConvId::new(&self.ctx.account, self.remote_of(channel));
            self.ctx.emit(Event::Read { conv, upto_ts }).await;
        }
    }

    /// The `tick`: the poll asks the conversations with incoming messages past their read
    /// position for that position, a few per round.
    pub(super) async fn poll_read(&self) {
        let due = lock(&self.read).due(READ_POLL_MAX);
        for channel in due {
            match self.info(&channel, Priority::User).await {
                Ok(info) => self.observe_read(&channel, &info.last_read).await,
                Err(e) if is_permanent(&e) => {
                    tracing::debug!("{}: read state of {channel}: {e:#}", self.ctx.account);
                }
                Err(e) => {
                    tracing::debug!("{}: read poll: {e:#}; next round", self.ctx.account);
                    return;
                }
            }
        }
    }
}
