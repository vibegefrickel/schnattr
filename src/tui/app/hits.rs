//! The places of the last frame, for the mouse.

use ratatui::layout::{Position, Rect};

use crate::model::Network;

/// Where the last frame put things, so a click or wheel event can find its target.
#[derive(Default, Debug)]
pub(crate) struct Hits {
    pub tabs: Vec<(Rect, Option<Network>)>,
    /// The chat list and the index of its first visible row.
    pub list: Rect,
    pub list_offset: usize,
    /// The rows of one chat in the list: two (picture, name and second row), one in the finder.
    pub list_row_height: u16,
    /// Chat header and timeline (or the search results).
    pub main: Rect,
    pub composer: Rect,
    /// The visible part of each message on screen, with its index into `TimelineView::messages`.
    pub messages: Vec<(Rect, usize)>,
    /// The search result list and the index of its first visible row.
    pub results: Rect,
    pub results_offset: usize,
}

impl Hits {
    /// The tab drawn at `at`, as (where, which).
    pub(crate) fn tab_at(&self, at: Position) -> Option<&(Rect, Option<Network>)> {
        self.tabs.iter().find(|(r, _)| r.contains(at))
    }

    /// Index into `App::sidebar_items` of the list row at `at` (it can be past the end). The
    /// spare row under the last whole chat of an odd height holds no chat.
    pub(crate) fn list_row(&self, at: Position) -> Option<usize> {
        let height = self.list_row_height.max(1);
        let drawn = self.list.height - self.list.height % height;
        (self.list.contains(at) && at.y - self.list.y < drawn)
            .then(|| self.list_offset + usize::from((at.y - self.list.y) / height))
    }

    /// Index into the search results of the row at `at` (it can be past the end).
    pub(crate) fn result_row(&self, at: Position) -> Option<usize> {
        self.results
            .contains(at)
            .then(|| self.results_offset + usize::from(at.y - self.results.y))
    }

    /// Index into `TimelineView::messages` of the message drawn at `at`.
    pub(crate) fn message_at(&self, at: Position) -> Option<usize> {
        self.messages
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, idx)| *idx)
    }
}
