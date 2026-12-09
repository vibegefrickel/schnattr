//! Network text made safe once, before the store and the clients see it, and ids redacted for the
//! log.

use crate::{
    adapter::Event,
    model::{Conversation, Message, Reaction, redact},
};

/// Strip terminal control characters, bidi overrides and unbalanced bidi marks from network
/// text. ratatui filters control characters too. But the store and notifications must not
/// depend on a rendering library for that. A bidi override in a name reverses what the
/// terminal shows. Balanced embeddings and isolates stay, because Arabic and Hebrew text uses
/// them. An unterminated one reorders the rest of the line that shows it.
fn sanitize(s: &mut String) {
    if !s.chars().any(|c| is_unsafe(c) || bidi_mark(c).is_some()) {
        return;
    }
    let chars: Vec<char> = s.chars().collect();
    let mut keep = vec![true; chars.len()];
    let (mut embeddings, mut isolates) = (Vec::new(), Vec::new());
    for (i, &c) in chars.iter().enumerate() {
        let Some((pair, open)) = bidi_mark(c) else {
            keep[i] = !is_unsafe(c);
            continue;
        };
        let stack = match pair {
            BidiPair::Embedding => &mut embeddings,
            BidiPair::Isolate => &mut isolates,
        };
        if open {
            stack.push(i);
        } else {
            keep[i] = stack.pop().is_some();
        }
    }
    for i in embeddings.into_iter().chain(isolates) {
        keep[i] = false;
    }
    *s = chars
        .into_iter()
        .zip(keep)
        .filter_map(|(c, kept)| kept.then_some(c))
        .collect();
}

/// A character that changes what the terminal shows, and that the terminal does not show.
const fn is_unsafe(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{202D}' | '\u{202E}')
}

/// The two kinds of bidi marks that come in pairs: an embedding closes with PDF (U+202C), an
/// isolate with PDI (U+2069).
#[derive(Clone, Copy)]
enum BidiPair {
    Embedding,
    Isolate,
}

/// The pair that `c` opens (`true`) or closes (`false`), so the strip can match them.
const fn bidi_mark(c: char) -> Option<(BidiPair, bool)> {
    match c {
        '\u{202A}' | '\u{202B}' => Some((BidiPair::Embedding, true)),
        '\u{202C}' => Some((BidiPair::Embedding, false)),
        '\u{2066}'..='\u{2068}' => Some((BidiPair::Isolate, true)),
        '\u{2069}' => Some((BidiPair::Isolate, false)),
        _ => None,
    }
}

/// Sanitize every text of an event that a person reads, so no widget or CLI print has to. Ids
/// stay as the network spells them: they are keys that must match the stored rows.
pub(super) fn sanitize_event(event: &mut Event) {
    match event {
        Event::Conversation(c) => sanitize_conversation(c),
        Event::Message(m) => sanitize_message(m),
        Event::Reaction { reaction, .. } => sanitize_reaction(reaction),
        Event::Reactions { reactions, .. } => reactions.iter_mut().for_each(sanitize_reaction),
        Event::PollVote { vote, .. } => sanitize(&mut vote.sender),
        Event::Log(s) | Event::LoginFailed(s) => sanitize(s),
        _ => {}
    }
}

/// The TUI shows the title, the participants and a draft in the list and the header.
fn sanitize_conversation(c: &mut Conversation) {
    sanitize(&mut c.title);
    c.participants
        .iter_mut()
        .for_each(|member| sanitize(&mut member.name));
    if let Some(draft) = &mut c.draft {
        sanitize(&mut draft.body);
    }
}

/// A message carries the texts of its attachments, reactions and poll too.
fn sanitize_message(m: &mut Message) {
    sanitize(&mut m.body);
    sanitize(&mut m.sender);
    for attachment in &mut m.attachments {
        sanitize(&mut attachment.mime);
        if let Some(name) = &mut attachment.filename {
            sanitize(name);
        }
    }
    m.reactions.iter_mut().for_each(sanitize_reaction);
    if let Some(poll) = &mut m.poll {
        poll.options.iter_mut().for_each(sanitize);
        poll.votes
            .iter_mut()
            .for_each(|vote| sanitize(&mut vote.sender));
    }
}

/// The TUI shows the emoji and the name of a reaction under the message.
fn sanitize_reaction(reaction: &mut Reaction) {
    sanitize(&mut reaction.emoji);
    sanitize(&mut reaction.sender);
}

/// An adapter log line with each word that looks like a network id redacted. Adapters write
/// free text, and the log file must not keep phone numbers or account ids.
pub(in crate::daemon) fn redact_ids(line: &str) -> String {
    line.split(' ')
        .map(|word| {
            if looks_like_id(word) {
                redact(word)
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Phone numbers, UUIDs, JIDs and user ids are long and carry digits, and Slack ids are upper
/// case with a few digits. Counts and words are neither. A part after a colon counts alone.
fn looks_like_id(word: &str) -> bool {
    word.split(':')
        .map(|part| part.trim_matches(|c: char| c.is_ascii_punctuation() && c != '+'))
        .any(|part| {
            let digits = part.chars().filter(char::is_ascii_digit).count();
            let upper = part
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
            part.chars().count() >= 8 && (digits >= 4 || (digits >= 1 && upper))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_escape_sequences_but_keeps_newlines() {
        let mut s = "hi\x1b]52;c;SGVsbG8=\x07 there\nnext\tcol".to_owned();
        sanitize(&mut s);
        assert_eq!(s, "hi]52;c;SGVsbG8= there\nnext\tcol");
    }

    #[test]
    fn sanitize_drops_the_bidi_overrides_and_keeps_balanced_pairs() {
        let kept = "\u{202A}a\u{202C} \u{202B}ب\u{202C} \u{2066}c\u{2069} \u{2067}d\u{2068}e\u{2069}\u{2069}";
        let mut s = format!("\u{202D}{kept}\u{202E}");
        sanitize(&mut s);
        assert_eq!(s, kept);
        let hebrew = "\u{202B}שלום \u{2067}דנה\u{2069}\u{202C}";
        let mut s = hebrew.to_owned();
        sanitize(&mut s);
        assert_eq!(s, hebrew, "balanced Hebrew text stays");
    }

    #[test]
    fn sanitize_drops_unbalanced_bidi_marks() {
        let cases = [
            ("Bob\u{202B}", "Bob", "an unterminated RLE"),
            ("\u{202C}Bob", "Bob", "a lone PDF"),
            ("\u{2068}Bob", "Bob", "an unterminated FSI"),
            ("Bob\u{2069}", "Bob", "a lone PDI"),
            (
                "\u{202B}a\u{202B}b\u{202C}",
                "a\u{202B}b\u{202C}",
                "the outer RLE",
            ),
            ("\u{202B}a\u{2069}", "a", "a PDI does not close an RLE"),
        ];
        for (text, expected, what) in cases {
            let mut s = text.to_owned();
            sanitize(&mut s);
            assert_eq!(s, expected, "{what}");
        }
    }
}
