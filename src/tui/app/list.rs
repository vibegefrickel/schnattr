//! The chat list: its order, its rows per tab, its selection and the state of each tab.

use std::collections::HashMap;

use super::{App, find};
use crate::model::{ConnState, ConvId, ConvKind, Conversation, Network};

impl App {
    /// Change the conversation list and re-sort it, pinned chats first, each part newest first.
    /// The selection stays on the chat it was on. If that is gone, it goes to the open chat,
    /// else to the nearest row.
    pub(crate) fn update_convs(&mut self, change: impl FnOnce(&mut Vec<Conversation>)) {
        let selected = self.selected_id();

        change(&mut self.convs);
        self.convs.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.last_activity.cmp(&a.last_activity))
                .then_with(|| a.title.cmp(&b.title))
        });
        find::refresh(self);
        let pos = selected
            .as_ref()
            .and_then(|id| self.position_of(id))
            .or_else(|| self.open.as_ref().and_then(|id| self.position_of(id)));
        let last = self.sidebar_items().len().saturating_sub(1);
        self.sidebar_sel = pos.unwrap_or(self.sidebar_sel).min(last);
    }

    /// Where `id` is in the list as shown now (the tab's chats or the finder's matches).
    pub(crate) fn position_of(&self, id: &ConvId) -> Option<usize> {
        self.sidebar_items().iter().position(|c| &c.id == id)
    }

    /// Move the list selection one row, never past either end.
    pub(crate) fn step_selection(&mut self, down: bool) {
        self.sidebar_sel = stepped(self.sidebar_sel, self.sidebar_items().len(), down);
    }

    /// The sidebar shows the current tab's conversations, pinned first, newest activity first.
    /// While finding, it shows the matches of every network, best first.
    pub(crate) fn sidebar_items(&self) -> Vec<&Conversation> {
        if let Some(find) = &self.find {
            return find.matches(&self.convs);
        }
        self.convs
            .iter()
            .filter(|c| self.tab.is_none_or(|n| c.network == n))
            .filter(|c| !is_empty_contact(c) || self.open.as_ref() == Some(&c.id))
            .collect()
    }

    /// The conversation under the sidebar cursor.
    pub(crate) fn selected_conv(&self) -> Option<&Conversation> {
        self.sidebar_items().get(self.sidebar_sel).copied()
    }

    /// The id of the chat selected in the list, if any.
    pub(crate) fn selected_id(&self) -> Option<ConvId> {
        self.selected_conv().map(|c| c.id.clone())
    }

    /// All, then every configured network once, in account order.
    pub(crate) fn tabs(&self) -> Vec<Option<Network>> {
        let mut tabs = vec![None];
        for a in &self.accounts {
            if !tabs.contains(&Some(a.network)) {
                tabs.push(Some(a.network));
            }
        }
        tabs
    }

    /// The least healthy state of a network's accounts: one broken account colours the tab.
    pub(crate) fn network_state(&self, network: Network) -> Option<&ConnState> {
        let rank = |s: &ConnState| match s {
            ConnState::Connected => 0,
            ConnState::Connecting => 1,
            ConnState::Disconnected => 2,
            ConnState::LoggedOut | ConnState::Error(_) => 3,
        };
        self.accounts
            .iter()
            .filter(|a| a.network == network)
            .map(|a| &a.state)
            .max_by_key(|s| rank(s))
    }

    /// The next chat of the current tab with unread messages after the selection, wrapping
    /// around. It skips muted chats and the open one.
    pub(crate) fn next_unread(&self) -> Option<usize> {
        let items = self.sidebar_items();
        let n = items.len();
        (1..=n)
            .map(|k| (self.sidebar_sel + k) % n)
            .find(|&i| self.wants_reading(items[i]))
    }

    /// An unread, unmuted chat that is not the one on screen.
    pub(crate) fn wants_reading(&self, c: &Conversation) -> bool {
        c.unread > 0 && !c.muted && self.open.as_ref() != Some(&c.id)
    }

    /// Pushed rows replace the rows with their ids or join the list, with one sort for all of
    /// them, because an import pushes thousands.
    pub(crate) fn upsert_convs(&mut self, rows: Vec<Conversation>) {
        self.forget_changed_avatars(&rows);
        self.update_convs(|convs| {
            let mut at: HashMap<ConvId, usize> = convs
                .iter()
                .enumerate()
                .map(|(i, c)| (c.id.clone(), i))
                .collect();
            for c in rows {
                if let Some(&i) = at.get(&c.id) {
                    convs[i] = c;
                } else {
                    at.insert(c.id.clone(), convs.len());
                    convs.push(c);
                }
            }
        });
    }

    /// Drop the decoded picture of each row whose avatar changed: a removed picture must not come
    /// back from the cache when a new one later lands at the same path.
    pub(crate) fn forget_changed_avatars(&mut self, rows: &[Conversation]) {
        let old: HashMap<&ConvId, &Option<std::path::PathBuf>> =
            self.convs.iter().map(|c| (&c.id, &c.avatar)).collect();
        let changed: Vec<ConvId> = rows
            .iter()
            .filter(|c| old.get(&c.id).is_some_and(|avatar| **avatar != c.avatar))
            .map(|c| c.id.clone())
            .collect();
        for id in changed {
            self.images.forget_avatar(&id);
        }
    }
}

/// A Signal contact without a message: the phone's contact sync makes a chat of each contact,
/// and the Signal app lists none of them. The list hides it. The finder still finds it, and an
/// open one stays in view.
pub(super) fn is_empty_contact(c: &Conversation) -> bool {
    c.network == Network::Signal
        && c.kind == ConvKind::Dm
        && c.last_activity == 0
        && c.draft.is_none()
        && !c.pinned
}

/// `sel` one row down or up in a list of `len` rows, staying on the list.
pub(crate) fn stepped(sel: usize, len: usize, down: bool) -> usize {
    if down {
        (sel + 1).min(len.saturating_sub(1))
    } else {
        sel.saturating_sub(1)
    }
}
