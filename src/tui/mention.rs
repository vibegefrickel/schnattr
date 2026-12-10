//! The mention list: "@" and letters in the composer list the matching members of the chat in
//! the hint of the status bar. The list is derived from the text before the cursor, so it follows
//! each edit. The composer inserts only text, and the daemon finds the mentions at send time.

use crossterm::event::{KeyCode, KeyEvent};
use tuilibr::text_field::Edit;

use super::{App, app::Mode, find, ui::is_network_id};
use crate::model::name_is_shared;

/// What the keys did to the list of one "@" token. A changed token resets it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MentionKeys {
    /// The byte offset of the "@" and the query after it.
    token: (usize, String),
    sel: usize,
    /// Esc or a pick closed the list of this token.
    closed: bool,
}

/// The open list: the matching names, best first, and the selected one.
#[derive(Debug)]
pub(crate) struct Shown<'a> {
    at: usize,
    query: &'a str,
    pub names: Vec<&'a str>,
    pub sel: usize,
}

/// The list of the "@" token before the cursor, while it is open and some name matches.
pub(crate) fn shown(app: &App) -> Option<Shown<'_>> {
    if app.mode() != Mode::Insert {
        return None;
    }
    let (at, query) = token(app.composer.field.text_before_cursor())?;
    let keys = &app.composer.mention;
    let same = keys.token.0 == at && keys.token.1 == query;
    if same && keys.closed {
        return None;
    }
    let members = &app.open_conv()?.participants;
    let mut hits = find::matching(members.iter().map(|m| m.name.as_str()), query);
    // Only the name or a word of it starts with the query: a subsequence ("@here" in "Herbert
    // Krebs") would replace a word that the user means as text.
    hits.retain(|&(tier, _)| tier <= find::WORD_START);
    hits.sort_by_key(|&(tier, i)| (tier, members[i].name.chars().count()));
    let names: Vec<&str> = hits
        .into_iter()
        .map(|(_, i)| members[i].name.as_str())
        .filter(|name| !name.is_empty() && !is_network_id(name) && !name_is_shared(members, name))
        .collect();
    let sel = if same { keys.sel } else { 0 };
    let sel = sel.min(names.len().checked_sub(1)?);
    Some(Shown {
        at,
        query,
        names,
        sel,
    })
}

/// The "@" token that ends `before`: the byte offset of its "@" and the query after it. The "@"
/// starts the text or follows whitespace. The query can hold spaces, but it does not start with
/// one ("see you @ home"), and it holds no newline.
fn token(before: &str) -> Option<(usize, &str)> {
    let at = before.rfind('@')?;
    let query = before.get(at + 1..)?;
    let starts_word = before
        .get(..at)?
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    let query_ok = !query.starts_with(char::is_whitespace) && !query.contains('\n');
    (starts_word && query_ok).then_some((at, query))
}

/// The "@" token before the cursor of the composer, owned.
fn current_token(app: &App) -> Option<(usize, String)> {
    token(app.composer.field.text_before_cursor()).map(|(at, query)| (at, query.to_owned()))
}

/// Apply `edit` to the composer. A changed token forgets the selection and the Esc of the old
/// one, so an emptied and retyped "@" lists the members again.
pub(super) fn apply_edit(app: &mut App, edit: Edit) {
    let before = current_token(app);
    app.composer.field.apply(edit);
    if current_token(app) != before {
        app.composer.mention = MentionKeys::default();
    }
}

/// The keys of an open list: Up and Down select, Tab and Enter pick, Esc closes. `false` when
/// the list is closed or the key is another one, so the composer handles it as before.
pub(super) fn handle_key(app: &mut App, key: &KeyEvent) -> bool {
    let Some(list) = shown(app) else {
        return false;
    };
    let token = (list.at, list.query.to_owned());
    let last = list.names.len() - 1;
    let (sel, picked) = (list.sel, list.names.get(list.sel).map(|n| (*n).to_owned()));
    let keys = match key.code {
        KeyCode::Up => MentionKeys {
            token,
            sel: sel.saturating_sub(1),
            closed: false,
        },
        KeyCode::Down => MentionKeys {
            token,
            sel: (sel + 1).min(last),
            closed: false,
        },
        KeyCode::Esc => MentionKeys {
            token,
            sel,
            closed: true,
        },
        KeyCode::Tab | KeyCode::Enter => {
            let Some(name) = picked else {
                return false;
            };
            pick(app, token.0, &name);
            return true;
        }
        _ => return false,
    };
    app.composer.mention = keys;
    true
}

/// Replace the "@query" before the cursor with "@", the name and one space. The list of the new
/// token stays closed, so the next Enter sends.
fn pick(app: &mut App, at: usize, name: &str) {
    let field = &mut app.composer.field;
    while field.text_before_cursor().len() > at && field.delete_before() {}
    field.insert_text(&format!("@{name} "));
    let query = field
        .text_before_cursor()
        .get(at + 1..)
        .unwrap_or_default()
        .to_owned();
    app.composer.mention = MentionKeys {
        token: (at, query),
        sel: 0,
        closed: true,
    };
}

#[cfg(test)]
mod tests {
    use super::token;

    #[test]
    fn a_token_starts_the_text_or_follows_whitespace_and_stays_on_its_line() {
        assert_eq!(token("@"), Some((0, "")));
        assert_eq!(token("hi @Anna Ex"), Some((3, "Anna Ex")));
        assert_eq!(token("hi\n@b"), Some((3, "b")));
        assert_eq!(token("mail@example"), None);
        assert_eq!(token("@Anna\nhi"), None);
        assert_eq!(token("no at sign"), None);
        assert_eq!(token("see you @ home"), None);
        assert_eq!(token("meet @ "), None);
    }
}
