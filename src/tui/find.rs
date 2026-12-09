//! The chat finder (`f`): a query typed in the omnibox ranks every chat of every
//! network by how its title matches. Enter opens the best one in normal mode.

use std::{cmp::Reverse, collections::HashSet};

use crate::model::{ConvId, Conversation};

use std::time::Instant;

use tuilibr::text_field::TextField;

use super::{App, Focus, actions::open_anywhere};

/// Find mode: the list shows the chats matching `query`, best first.
pub(crate) struct Find {
    pub query: TextField,
    /// The chat that was selected before finding. When the user leaves find mode, the list
    /// selects it again.
    pub before: Option<ConvId>,
    /// Where the focus was before finding. Esc returns there.
    pub focus_before: Focus,
    /// The matches as indices into `App::convs`, best first. When the query or the chats change,
    /// `refresh` ranks them again, so a frame does not rank at all.
    order: Vec<usize>,
}

impl Find {
    /// The matching chats of `convs`, best first.
    pub(crate) fn matches<'a>(&self, convs: &'a [Conversation]) -> Vec<&'a Conversation> {
        self.order.iter().filter_map(|&i| convs.get(i)).collect()
    }
}

/// Rank the chats again for the current query.
pub(super) fn refresh(app: &mut App) {
    if let Some(find) = &mut app.find {
        find.order = ranked_order(&app.convs, find.query.text());
    }
}

/// Every chat that matches `query`, best first. For an empty query, all of them by activity.
#[cfg(test)]
pub(super) fn ranked<'a>(convs: &'a [Conversation], query: &str) -> Vec<&'a Conversation> {
    ranked_order(convs, query)
        .into_iter()
        .map(|i| &convs[i])
        .collect()
}

/// `ranked` as indices into `convs`.
fn ranked_order(convs: &[Conversation], query: &str) -> Vec<usize> {
    if query.trim().is_empty() {
        return (0..convs.len()).collect();
    }
    let mut hits = matching(convs.iter().map(|c| c.title.as_str()), query);
    hits.sort_by_key(|&(t, i)| {
        let c = &convs[i];
        (t, c.title.chars().count(), Reverse(c.last_activity))
    });
    hits.into_iter().map(|(_, i)| i).collect()
}

/// The tier (`tier`) and the index of each of the `titles` that `query` matches, in title order.
/// The finder and the mention list share it. An empty query matches each title at tier 1.
pub(super) fn matching<'a>(
    titles: impl IntoIterator<Item = &'a str>,
    query: &str,
) -> Vec<(u8, usize)> {
    let query = fold(query.trim());
    titles
        .into_iter()
        .enumerate()
        .filter_map(|(i, title)| tier(&fold(title), &query).map(|t| (t, i)))
        .collect()
}

/// The worst tier of `tier` where the title or a word of it starts with the query.
pub(super) const WORD_START: u8 = 2;

/// How `query` matches `title` (both folded), best first. The title starts with it, or a word
/// starts with it. Else the word starts spell it in order, or it is a subsequence. Else `None`.
fn tier(title: &str, query: &str) -> Option<u8> {
    if title.starts_with(query) {
        return Some(1);
    }
    let tails = word_tails(title);
    let words: Vec<&str> = tails
        .iter()
        .filter_map(|t| t.split(|c: char| !c.is_alphanumeric()).next())
        .collect();
    let compact: String = query.chars().filter(|c| !c.is_whitespace()).collect();
    if tails.iter().any(|t| t.starts_with(query)) {
        Some(WORD_START)
    } else if by_word_starts(&words, &compact) {
        Some(3)
    } else if is_subsequence(title, &compact) {
        Some(4)
    } else {
        None
    }
}

/// The title from each word start on. A word starts with an alphanumeric char after
/// anything else.
fn word_tails(title: &str) -> Vec<&str> {
    let mut prev: Option<char> = None;
    title
        .char_indices()
        .filter_map(|(i, c)| {
            let start = c.is_alphanumeric() && !prev.is_some_and(char::is_alphanumeric);
            prev = Some(c);
            start.then(|| title.get(i..)).flatten()
        })
        .collect()
}

/// `query` split into non-empty prefixes of `words`, in order ("mam": "**Ma**x **M**ustermann").
fn by_word_starts(words: &[&str], query: &str) -> bool {
    starts_from(words, query, (0, 0), &mut HashSet::new())
}

/// `query[at..]` split into prefixes of `words[from..]`. A failed `(from, at)` pair stays in
/// `failed`, so a title of many short words costs polynomial time, not exponential.
fn starts_from(
    words: &[&str],
    query: &str,
    (from, at): (usize, usize),
    failed: &mut HashSet<(usize, usize)>,
) -> bool {
    let Some(tail) = query.get(at..) else {
        return false;
    };
    if tail.is_empty() {
        return true;
    }
    if failed.contains(&(from, at)) {
        return false;
    }
    let found = words.iter().enumerate().skip(from).any(|(i, word)| {
        let common: usize = word
            .chars()
            .zip(tail.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        (1..=common)
            .rev()
            .filter(|n| tail.is_char_boundary(*n))
            .any(|n| starts_from(words, query, (i + 1, at + n), failed))
    });
    if !found {
        failed.insert((from, at));
    }
    found
}

/// Every char of `query` appears in `text`, in order.
fn is_subsequence(text: &str, query: &str) -> bool {
    let mut chars = text.chars();
    query.chars().all(|q| chars.any(|c| c == q))
}

/// Lower case without accents, so "jose" finds "José" and "strasse" finds "Straße". Combining
/// marks go: decomposed (NFD) titles and lowercasing (`İ` is "i\u{307}") carry them.
pub(super) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            '\u{300}'..='\u{36f}' => {}
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'æ' => out.push_str("ae"),
            'ç' | 'ć' | 'č' => out.push('c'),
            'ď' | 'đ' | 'ð' => out.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'ğ' => out.push('g'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => out.push('i'),
            'ł' | 'ľ' | 'ĺ' => out.push('l'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'œ' => out.push_str("oe"),
            'ŕ' | 'ř' => out.push('r'),
            'ś' | 'š' | 'ş' | 'ș' => out.push('s'),
            'ß' => out.push_str("ss"),
            'ť' | 'ţ' | 'ț' => out.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// What the keys do while finding

/// `f`: find a chat. The list takes the focus and shows every chat until the user types
/// something.
pub(super) fn start(app: &mut App) {
    app.find = Some(Find {
        query: TextField::default(),
        before: app.selected_id(),
        focus_before: app.focus,
        order: (0..app.convs.len()).collect(),
    });
    app.focus = Focus::Sidebar;
    app.panes.show_list();
    app.sidebar_sel = 0;
}

/// Esc: back to the list of the tab as it was, selection and focus included. A selection that is
/// not the open chat (a debounced open the finder held back) opens after the usual debounce.
/// If the open chat went away in the meantime, the focus stays on the list.
pub(super) fn close(app: &mut App) {
    let Some(find) = app.find.take() else {
        return;
    };
    app.sidebar_sel = find.before.and_then(|id| app.position_of(&id)).unwrap_or(0);
    app.focus = if app.open.is_some() {
        find.focus_before
    } else {
        Focus::Sidebar
    };
    if app
        .selected_conv()
        .is_some_and(|c| app.open.as_ref() != Some(&c.id))
    {
        app.pending_open = Some(Instant::now());
    }
}

/// Enter: open the selected match in normal mode. A chat outside the current tab switches to
/// All, so the open chat is the one selected in the list.
pub(super) fn open(app: &mut App) {
    let Some(id) = app.selected_id() else {
        return;
    };
    close(app);
    open_anywhere(app, &id);
}

/// A click on match `row` opens it as enter does.
pub(super) fn click(app: &mut App, row: usize) {
    if row < app.sidebar_items().len() {
        app.sidebar_sel = row;
        open(app);
    }
}

/// Change the query. `change` tells whether the text changed: then the list selects the best
/// match again. A cursor move keeps the selection.
pub(super) fn edit(app: &mut App, change: impl FnOnce(&mut TextField) -> bool) {
    if let Some(find) = &mut app.find
        && change(&mut find.query)
    {
        app.sidebar_sel = 0;
        refresh(app);
    }
}
