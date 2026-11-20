//! The `+N more` stand-in for reactors that a network counted but did not name.

use crate::model::{Author, Reaction};

/// The `+N more` stand-in for `unlisted` reactors that a network counted but did not name, one
/// per emoji. `key` names the emoji in its sender id (`?<key>`). It is `None` where nothing is
/// unlisted.
pub(crate) fn unlisted_reactors(
    emoji: &str,
    key: &str,
    unlisted: usize,
    ts: i64,
) -> Option<Reaction> {
    (unlisted > 0).then(|| {
        let author = Author::of(false, format!("+{unlisted} more"), format!("?{key}"));
        Reaction::new(emoji, author, ts)
    })
}

/// How many reactors a stand-in from [`unlisted_reactors`] stands for. It is `None` for
/// anything else. This function stays next to the encoding, so that the two cannot drift apart.
fn unlisted_count(r: &Reaction) -> Option<usize> {
    r.sender_id.strip_prefix('?')?;
    r.sender
        .strip_prefix('+')?
        .strip_suffix(" more")?
        .parse()
        .ok()
}

/// Take one reactor out of the `+N more` stand-in of `emoji` (a reactor that the list now names
/// itself). At zero, the stand-in goes. A missing or unreadable stand-in stays as it is.
pub(crate) fn lower_unlisted(reactions: &mut Vec<Reaction>, emoji: &str) {
    let found = reactions
        .iter()
        .enumerate()
        .find_map(|(at, r)| (r.emoji == emoji).then(|| unlisted_count(r).map(|n| (at, n)))?);
    let Some((at, count)) = found else {
        return;
    };
    let old = &reactions[at];
    let lowered = old
        .sender_id
        .get(1..)
        .and_then(|key| unlisted_reactors(emoji, key, count.saturating_sub(1), old.ts));
    match lowered {
        Some(r) => reactions[at] = r,
        None => {
            reactions.remove(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlisted_reactors_are_one_stand_in_per_emoji() {
        assert!(unlisted_reactors("👍", "+1", 0, 5).is_none());
        let r = unlisted_reactors("👍", "+1", 3, 5).unwrap();
        assert_eq!(
            (
                r.emoji.as_str(),
                r.sender.as_str(),
                r.sender_id.as_str(),
                r.ts
            ),
            ("👍", "+3 more", "?+1", 5)
        );
    }

    #[test]
    fn lowering_a_stand_in_keeps_its_encoding_and_leaves_unreadable_ones() {
        let mut list = vec![unlisted_reactors("👍", "+1", 3, 5).unwrap()];
        lower_unlisted(&mut list, "👍");
        assert_eq!(list, [unlisted_reactors("👍", "+1", 2, 5).unwrap()]);
        lower_unlisted(&mut list, "🔥");
        assert_eq!(list.len(), 1, "another emoji is untouched");
        let mut odd = unlisted_reactors("👍", "+1", 3, 5).unwrap();
        odd.sender = "3 others".into();
        let mut list = vec![odd.clone()];
        lower_unlisted(&mut list, "👍");
        assert_eq!(list, [odd], "an unreadable count stays as it is");
        let mut list = vec![unlisted_reactors("👍", "+1", 1, 5).unwrap()];
        lower_unlisted(&mut list, "👍");
        assert!(list.is_empty(), "the last one takes the stand-in with it");
    }
}
