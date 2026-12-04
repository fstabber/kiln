//! Finding text in a conversation. Matching ignores case, and works on folded
//! copies of the text that keep every byte offset, so a match found in the
//! copy is a range in the original.

use kiln_core::Message;
use std::ops::Range;

/// One occurrence: the message it is in and which occurrence in that message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Match {
    pub message: usize,
    pub nth: usize,
}

/// `text` in lower case wherever that keeps each character's length, so byte
/// offsets in the result are offsets in `text`.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let mut lower = c.to_lowercase();
        match (lower.next(), lower.next()) {
            (Some(l), None) if l.len_utf8() == c.len_utf8() => out.push(l),
            _ => out.push(c),
        }
    }
    out
}

/// Where `query`, already folded, occurs in `folded`, without overlaps.
pub fn ranges<'a>(folded: &'a str, query: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    folded
        .match_indices(query)
        .filter(|_| !query.is_empty())
        .map(|(at, found)| at..at + found.len())
}

/// The folded text of each message, kept between searches so typing a query
/// or a growing conversation does not fold everything again.
#[derive(Default)]
pub struct Index {
    folded: Vec<String>,
}

impl Index {
    /// Fold the messages that are new or whose length changed, and say
    /// whether anything did.
    pub fn update(&mut self, messages: &[Message]) -> bool {
        let mut changed = self.folded.len() != messages.len();
        self.folded.truncate(messages.len());
        for (folded, message) in self.folded.iter_mut().zip(messages) {
            if folded.len() != message.body.len() {
                *folded = fold(&message.body);
                changed = true;
            }
        }
        let have = self.folded.len();
        self.folded.extend(messages[have..].iter().map(|m| fold(&m.body)));
        changed
    }

    pub fn clear(&mut self) {
        self.folded.clear();
    }

    /// Every occurrence of `query`, already folded, in conversation order.
    pub fn search(&self, query: &str) -> Vec<Match> {
        if query.is_empty() {
            return Vec::new();
        }
        self.folded
            .iter()
            .enumerate()
            .flat_map(|(message, text)| {
                ranges(text, query).enumerate().map(move |(nth, _)| Match { message, nth })
            })
            .collect()
    }
}

/// Called with the bounds of the current occurrence once it is painted.
pub type Reveal = std::rc::Rc<dyn Fn(gpui::Bounds<gpui::Pixels>, &mut gpui::Window)>;

/// What a message paints for the open search: every occurrence of `query`,
/// with occurrence `current` stronger. `reveal` is called with the current
/// occurrence's bounds once it has been painted.
#[derive(Clone)]
pub struct Highlight {
    pub query: std::rc::Rc<str>,
    pub current: Option<usize>,
    pub color: gpui::Hsla,
    pub current_color: gpui::Hsla,
    pub reveal: Option<Reveal>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_keeps_byte_offsets() {
        for text in ["Hello WORLD", "ŻÓŁW and İstanbul", "ẞ straße", "日本語 ABC"] {
            let folded = fold(text);
            assert_eq!(folded.len(), text.len(), "{text}");
            assert!(text.char_indices().all(|(at, _)| folded.is_char_boundary(at)));
        }
        assert_eq!(fold("Hello ŻÓŁW"), "hello żółw");
    }

    #[test]
    fn matching_ignores_case_and_does_not_overlap() {
        let text = "Aaa aA";
        assert_eq!(ranges(&fold(text), "aa").collect::<Vec<_>>(), [0..2, 4..6]);
        assert_eq!(ranges("abc", "").count(), 0);
    }

    #[test]
    fn the_index_finds_occurrences_in_order_and_follows_edits() {
        let mut messages = vec![
            Message::user("Find the needle"),
            Message::tool_call("Bash", "$ grep needle\nNEEDLE found, needle again"),
            Message::agent("Nothing here"),
        ];
        let mut index = Index::default();
        assert!(index.update(&messages));
        assert!(!index.update(&messages));
        let at = |message, nth| Match { message, nth };
        assert_eq!(index.search("needle"), [at(0, 0), at(1, 0), at(1, 1), at(1, 2)]);
        assert!(index.search("").is_empty());

        messages[2].body = "A needle at last".into();
        messages.push(Message::agent("needle"));
        index.update(&messages);
        assert_eq!(index.search("needle").len(), 6);

        messages.truncate(1);
        index.update(&messages);
        assert_eq!(index.search("needle"), [at(0, 0)]);
    }
}
