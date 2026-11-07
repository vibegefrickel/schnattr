//! The paced background backfill. It walks every conversation back to its first message,
//! threads included, the most recently active first. Its progress is in `slack.json`, so a
//! restart resumes where it stopped. One saver task writes the file a few seconds after a change.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;

use super::{
    SAVE_DELAY, State,
    convert::MessageJson,
    ids::{is_newer, ts_key, ts_to_ms},
    import::{HistoryPage, Media, PAGE},
    limiter::Priority,
    names::with_cursor,
    session::{Gap, Progress, is_auth, slack_error},
};
use crate::{
    adapter::is_permanent,
    adapters::common::{self, lock},
};

/// How often a finished backfill looks for conversations that appeared since.
const BACKFILL_IDLE: Duration = Duration::from_mins(5);
/// The pause after a failed step before the backfill tries it again.
const RETRY_PAUSE: Duration = Duration::from_secs(30);
/// The failures in a row before the backfill leaves a conversation for the next pass.
const RETRIES: u32 = 3;
/// The threads per conversation whose activity the backfill keeps for the re-check after time
/// away.
const ACTIVE_KEPT: usize = 10;
/// The backfill asks again the threads with a reply this close before the newest message seen.
const RECHECK_WINDOW_MS: i64 = 3 * 24 * 60 * 60 * 1000;

/// Whether two gaps neither overlap nor touch.
fn apart(a: &Gap, b: &Gap) -> bool {
    is_newer(&a.after, &b.before) || is_newer(&b.after, &a.before)
}

/// The next piece of one conversation's backfill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    /// Fill (the newest page of) a stretch missing between two known messages.
    Gap(Gap),
    /// Fetch one thread's replies.
    Thread(String),
    /// Ask an active thread (parent, newest reply seen) for the replies after that one.
    Recheck(String, String),
    /// The page before this `ts` (empty: the newest page).
    Older(String),
}

impl Progress {
    /// What a start-up page brought. On the first start, the backfill continues from it. A page
    /// that does not reach back to the newest message seen before leaves a gap.
    pub(super) fn imported(&mut self, page: &HistoryPage) {
        self.unreadable = false;
        if !self.newest.is_empty() {
            self.recheck_threads();
        }
        self.queue_threads(page);
        let Some((newest, oldest)) = page.bounds() else {
            // An empty conversation has nothing to walk back to.
            if self.newest.is_empty() {
                self.complete = true;
            }
            return;
        };
        if self.newest.is_empty() {
            self.oldest = oldest;
            self.complete = !page.has_more;
        } else if page.has_more {
            self.gaps.push(Gap {
                after: self.newest.clone(),
                before: oldest,
            });
        }
        self.saw(&newest);
    }

    /// A page of `gap` arrived. The gap shrinks to what lies below the page, or it closes. The
    /// backfill finds the gap by overlap, because a catch-up can merge it into a larger one
    /// while the page is on its way. The parts of the larger gap that the page did not fill stay.
    pub(super) fn gap_filled(&mut self, gap: &Gap, page: &HistoryPage) {
        self.queue_threads(page);
        let Some(index) = self.gaps.iter().position(|g| !apart(g, gap)) else {
            return;
        };
        let held = self.gaps.remove(index);
        // The page is the newest part of the gap: it fills down to its oldest message. When it
        // is the last page, it fills the whole gap.
        let reached = match page.bounds() {
            Some((_, oldest)) if page.has_more && is_newer(&gap.before, &oldest) => oldest,
            _ => gap.after.clone(),
        };
        let mut rest = Vec::new();
        if is_newer(&held.before, &gap.before) {
            rest.push(Gap {
                after: gap.before.clone(),
                before: held.before.clone(),
            });
        }
        if is_newer(&reached, &held.after) {
            rest.push(Gap {
                after: held.after,
                before: reached,
            });
        }
        self.gaps.splice(index..index, rest);
    }

    /// An older page arrived. The walk continues below it, or the walk reached the first
    /// message. A page that brought nothing older is the end too.
    pub(super) fn walked_back(&mut self, page: &HistoryPage) {
        self.queue_threads(page);
        match page.bounds() {
            Some((newest, oldest)) if self.oldest.is_empty() || is_newer(&self.oldest, &oldest) => {
                self.oldest = oldest;
                self.complete = !page.has_more;
                self.saw(&newest);
            }
            _ => self.complete = true,
        }
    }

    /// The thread under `parent` is here (or gone).
    pub(super) fn thread_done(&mut self, parent: &str) {
        self.threads.retain(|t| t != parent);
        self.rechecks.remove(parent);
    }

    /// Gaps first (they are recent), then whole threads, then threads asked again, then older
    /// pages. An unreadable conversation has no step.
    pub(super) fn next_step(&self) -> Option<Step> {
        if self.unreadable {
            return None;
        }
        if let Some(gap) = self.gaps.first() {
            return Some(Step::Gap(gap.clone()));
        }
        if let Some(parent) = self.threads.first() {
            return Some(Step::Thread(parent.clone()));
        }
        if let Some((parent, after)) = self.rechecks.first_key_value() {
            return Some(Step::Recheck(parent.clone(), after.clone()));
        }
        (!self.complete).then(|| Step::Older(self.oldest.clone()))
    }

    /// The adapter cannot fetch a catch-up page. What came after the newest message seen until
    /// `until` is then a gap for the backfill. A gap that overlaps or touches it becomes part of
    /// it, so repeated failures leave one stretch to fill.
    pub(super) fn missed(&mut self, until: &str) {
        if self.newest.is_empty() || !is_newer(until, &self.newest) {
            return;
        }
        let mut gap = Gap {
            after: self.newest.clone(),
            before: until.to_owned(),
        };
        self.gaps.retain(|g| {
            let apart = apart(g, &gap);
            if !apart {
                if is_newer(&gap.after, &g.after) {
                    gap.after.clone_from(&g.after);
                }
                if is_newer(&g.before, &gap.before) {
                    gap.before.clone_from(&g.before);
                }
            }
            apart
        });
        self.gaps.push(gap);
    }

    /// A reply at `ts` in the thread under `parent` (or the `latest_reply` of the parent). The
    /// backfill keeps only the [`ACTIVE_KEPT`] most recently active threads.
    pub(super) fn thread_activity(&mut self, parent: &str, ts: &str) {
        let latest = self.active.entry(parent.to_owned()).or_default();
        if is_newer(ts, latest) {
            ts.clone_into(latest);
        }
        if self.active.len() > ACTIVE_KEPT
            && let Some(stalest) = self
                .active
                .iter()
                .min_by_key(|(_, latest)| ts_key(latest))
                .map(|(parent, _)| parent.clone())
        {
            self.active.remove(&stalest);
        }
    }

    /// Ask again the threads that had replies shortly before the newest message seen, from
    /// their newest reply on. Replies to them while we were away appear in no history page.
    fn recheck_threads(&mut self) {
        let Some(newest) = ts_to_ms(&self.newest) else {
            return;
        };
        let due = self.active.iter().filter(|(_, latest)| {
            ts_to_ms(latest).is_some_and(|ms| ms >= newest - RECHECK_WINDOW_MS)
        });
        for (parent, latest) in due {
            let after = self.rechecks.entry(parent.clone()).or_default();
            if after.is_empty() || is_newer(after, latest) {
                after.clone_from(latest);
            }
        }
    }

    /// Queue the threads of `page` that are not queued yet.
    fn queue_threads(&mut self, page: &HistoryPage) {
        for parent in page.parents() {
            self.queue_thread(parent);
        }
    }

    /// Queue one thread unless it is queued already.
    fn queue_thread(&mut self, parent: &str) {
        if !self.threads.iter().any(|t| t == parent) {
            self.threads.push(parent.to_owned());
        }
    }

    /// The adapter saw `ts`. The newest message and the activity move up to it. The
    /// conversation is readable again.
    pub(super) fn saw(&mut self, ts: &str) {
        self.unreadable = false;
        if is_newer(ts, &self.newest) {
            ts.clone_into(&mut self.newest);
            self.last_activity = ts_to_ms(ts).unwrap_or(self.last_activity);
        }
    }
}

/// The conversation to walk next and how: the most recently active one with work left, among
/// the `known` conversations and without the `skipped` ones.
pub(super) fn next_conversation(
    progress: &BTreeMap<String, Progress>,
    known: &BTreeSet<String>,
    skipped: &BTreeSet<String>,
) -> Option<(String, Step)> {
    progress
        .iter()
        .filter(|(channel, _)| known.contains(*channel) && !skipped.contains(*channel))
        .filter_map(|(channel, p)| Some((channel, p.last_activity, p.next_step()?)))
        .max_by_key(|(channel, activity, _)| (*activity, Reverse(*channel)))
        .map(|(channel, _, step)| (channel.clone(), step))
}

/// One backfill pass: conversations left for the next pass, failures in a row, and totals.
#[derive(Debug, Default)]
pub(super) struct Pass {
    pub(super) skipped: BTreeSet<String>,
    pub(super) failures: u32,
    pub(super) steps: usize,
    pub(super) messages: usize,
}

impl Pass {
    /// After a failed step in `channel`: how long to wait before the next try. When the backfill
    /// leaves the conversation for the next pass, the result is `None`. This happens at once
    /// for errors that a retry cannot fix.
    pub(super) fn failed(&mut self, channel: &str, e: &anyhow::Error) -> Option<Duration> {
        if !is_permanent(e) && self.failures < RETRIES {
            self.failures += 1;
            return Some(RETRY_PAUSE);
        }
        self.failures = 0;
        self.skipped.insert(channel.to_owned());
        None
    }
}

impl State {
    /// Walk every conversation back to its first message, the most recent first, one paced
    /// step at a time. This runs until the adapter stops, and it picks up conversations that
    /// appear later.
    pub(super) async fn backfill(&self) {
        loop {
            let pass = self.backfill_pass().await;
            if pass.steps > 0 {
                tracing::info!(
                    "{}: backfill pass done: {} steps, {} older messages",
                    self.ctx.account,
                    pass.steps,
                    pass.messages
                );
            }
            // New conversations and the gaps and threads of a catch-up wake it early.
            tokio::select! {
                () = tokio::time::sleep(BACKFILL_IDLE) => {}
                () = self.wake.notified() => {}
            }
        }
    }

    /// Steps until every known conversation is complete or left for the next pass.
    pub(super) async fn backfill_pass(&self) -> Pass {
        let mut pass = Pass::default();
        loop {
            let next = {
                let file = lock(&self.file);
                let known = lock(&self.known);
                next_conversation(&file.conversations, &known, &pass.skipped)
            };
            let Some((channel, step)) = next else {
                return pass;
            };
            match self.backfill_step(&channel, step).await {
                Ok(messages) => {
                    pass.failures = 0;
                    pass.steps += 1;
                    pass.messages += messages;
                    self.save_progress();
                }
                Err(e) => self.step_failed(&mut pass, &channel, &e).await,
            }
        }
    }

    /// A failed step of `channel`. An unreadable conversation waits for the next start. Other
    /// failures wait for a retry or for the next pass.
    async fn step_failed(&self, pass: &mut Pass, channel: &str, e: &anyhow::Error) {
        let account = &self.ctx.account;
        if self.mark_unreadable(channel, e) {
            pass.failures = 0;
            tracing::warn!("{account}: backfill of {channel}: {e:#}; skipped until the next start");
        } else if let Some(pause) = pass.failed(channel, e) {
            tokio::time::sleep(pause).await;
        } else {
            tracing::warn!("{account}: backfill of {channel}: {e:#}; trying again later");
        }
    }

    /// One step of the backfill of `channel`. The result is how many messages it brought.
    async fn backfill_step(&self, channel: &str, step: Step) -> Result<usize> {
        let page = match &step {
            Step::Gap(gap) => {
                self.history(channel, &gap.after, &gap.before, PAGE, Priority::Background)
                    .await?
            }
            Step::Older(latest) => {
                self.history(channel, "", latest, PAGE, Priority::Background)
                    .await?
            }
            Step::Thread(parent) | Step::Recheck(parent, _) => {
                let after = match &step {
                    Step::Recheck(_, after) => after.as_str(),
                    _ => "",
                };
                let messages = match self.import_thread(channel, parent, after).await {
                    Err(e) if !gone(&e) => return Err(e),
                    res => res.unwrap_or_default(),
                };
                self.update(channel, |p| p.thread_done(parent));
                return Ok(messages);
            }
        };
        let messages = self
            .emit_page(channel, &page.messages, Priority::Background, Media::Later)
            .await;
        let complete = self.update(channel, |p| match &step {
            Step::Gap(gap) => p.gap_filled(gap, &page),
            _ => p.walked_back(&page),
        });
        if complete && matches!(step, Step::Older(_)) {
            tracing::info!(
                "{}: backfill of {channel} reached the first message",
                self.ctx.account
            );
        }
        Ok(messages)
    }

    /// The replies of the thread under `parent`, page by page. If `after` is not empty, the
    /// function fetches only the replies after it. The result is how many messages they were.
    async fn import_thread(&self, channel: &str, parent: &str, after: &str) -> Result<usize> {
        let mut cursor = String::new();
        let mut imported = 0;
        let limit = PAGE.to_string();
        loop {
            let mut base = vec![
                ("channel", channel),
                ("ts", parent),
                ("limit", limit.as_str()),
            ];
            if !after.is_empty() {
                base.push(("oldest", after));
            }
            let params = with_cursor(&base, &cursor);
            let page: HistoryPage = self
                .ask(Priority::Background, "conversations.replies", &params)
                .await?;
            // Every page starts with the parent, which the history brought already.
            let replies: Vec<MessageJson> = page
                .messages
                .into_iter()
                .filter(|m| m.ts != parent)
                .collect();
            imported += self
                .emit_page(channel, &replies, Priority::Background, Media::Later)
                .await;
            cursor = page.response_metadata.next_cursor;
            if cursor.is_empty() {
                return Ok(imported);
            }
        }
    }

    /// Change the progress of `channel` (a known conversation without progress gets a start).
    /// The result tells whether its history is complete afterwards.
    pub(super) fn update(&self, channel: &str, change: impl FnOnce(&mut Progress)) -> bool {
        let known = lock(&self.known).contains(channel);
        let mut file = lock(&self.file);
        let progress = if known {
            file.conversations.entry(channel.to_owned()).or_default()
        } else {
            let Some(progress) = file.conversations.get_mut(channel) else {
                return true;
            };
            progress
        };
        change(progress);
        progress.complete
    }

    /// When a history request answered `channel_not_found`, mark `channel` unreadable. Then the
    /// backfill and the catch-up do not ask for it. The result tells whether `e` was that answer.
    pub(super) fn mark_unreadable(&self, channel: &str, e: &anyhow::Error) -> bool {
        let not_found = slack_error(e).is_some_and(|s| s.code == "channel_not_found");
        if not_found {
            self.update(channel, |p| p.unreadable = true);
            self.save_progress();
        }
        not_found
    }

    /// `channel`'s progress so far (empty for a new conversation).
    pub(super) fn progress_of(&self, channel: &str) -> Progress {
        lock(&self.file)
            .conversations
            .get(channel)
            .cloned()
            .unwrap_or_default()
    }

    /// The progress changed: the saver writes it soon.
    pub(super) fn save_progress(&self) {
        self.dirty.notify_one();
    }

    /// Write `slack.json` a while after it changed, from this one task, so a busy backfill does
    /// not sync the file every few seconds.
    #[expect(clippy::infinite_loop, reason = "aborted with the session")]
    pub(super) async fn saver(self: Arc<Self>) {
        loop {
            self.dirty.notified().await;
            tokio::time::sleep(SAVE_DELAY).await;
            self.flush().await;
        }
    }

    /// Write `slack.json` now, off the runtime threads, one write at a time and always the
    /// newest state. A failure costs refetched pages.
    pub(super) async fn flush(self: &Arc<Self>) {
        let state = Arc::clone(self);
        let what = format!("{}: save progress", self.ctx.account);
        common::blocking_or_warn(what, move || {
            let _one = lock(&state.writing);
            let snapshot = lock(&state.file).clone();
            snapshot.save(&state.account_file)
        })
        .await;
    }
}

/// A thread that the adapter cannot fetch any more. Its parent is gone, or the code says that
/// no retry helps.
fn gone(e: &anyhow::Error) -> bool {
    slack_error(e).is_some_and(|s| s.code == "thread_not_found") || (is_permanent(e) && !is_auth(e))
}
