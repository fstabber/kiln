//! The text and selection of an editable field, without layout or rendering.
//!
//! Offsets are UTF-8 byte offsets that always fall on character boundaries.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// How many edit groups Undo can step back through.
const HISTORY_LIMIT: usize = 200;

/// What kind of edit this is, which decides whether it joins the one before.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// Characters typed at the caret: a burst of them is one step.
    Type,
    /// Characters deleted one at a time: a run of them is one step.
    Delete,
    /// Paste, cut, a replaced selection or an accepted suggestion: always its own step.
    Other,
}

/// The text and selection as they were before an edit.
struct Snapshot {
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

#[derive(Default)]
pub struct Buffer {
    text: String,
    selection: Range<usize>,
    /// The caret sits at the start of the selection rather than its end.
    reversed: bool,
    /// Text the input method is still composing.
    marked: Option<Range<usize>>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The kind of the latest edit while the next one may still join it.
    open_group: Option<Edit>,
}

impl Buffer {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    pub fn reversed(&self) -> bool {
        self.reversed
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection.clone()]
    }

    /// Where the caret is: the moving end of the selection.
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// Empty the text and forget its history.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Collapse the selection to `offset`.
    pub fn move_to(&mut self, offset: usize) {
        self.open_group = None;
        self.place(offset);
    }

    fn place(&mut self, offset: usize) {
        let offset = self.floor(offset);
        self.selection = offset..offset;
        self.reversed = false;
    }

    /// Move the caret to `offset`, keeping the other end of the selection.
    pub fn select_to(&mut self, offset: usize) {
        self.open_group = None;
        let offset = self.floor(offset);
        let anchor = if self.reversed { self.selection.end } else { self.selection.start };
        self.reversed = offset < anchor;
        self.selection = anchor.min(offset)..anchor.max(offset);
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.open_group = None;
        self.set_selection(range);
    }

    fn set_selection(&mut self, range: Range<usize>) {
        self.selection = self.floor(range.start)..self.floor(range.end);
        self.reversed = false;
    }

    pub fn select_all(&mut self) {
        self.select(0..self.len());
    }

    pub fn unmark(&mut self) {
        self.marked = None;
    }

    /// Replace `range` (else the marked text, else the selection) and put the
    /// caret after the new text.
    pub fn replace(&mut self, range: Option<Range<usize>>, new: &str) {
        self.replace_as(Edit::Other, range, new);
    }

    /// Replace like [`Self::replace`], recorded for Undo as `edit`. Finishing
    /// a composition belongs to the step the composition began.
    pub fn replace_as(&mut self, edit: Edit, range: Option<Range<usize>>, new: &str) {
        let range = self.target(range);
        if self.marked.is_some() {
            self.open_group = None;
        } else {
            // Typing over a selection, or deleting nothing, is not a burst.
            let edit = if (edit == Edit::Type && !range.is_empty()) || (range.is_empty() && new.is_empty()) {
                Edit::Other
            } else {
                edit
            };
            self.record(edit);
        }
        self.text.replace_range(range.clone(), new);
        self.place(range.start + new.len());
        self.marked = None;
    }

    /// Replace like [`Self::replace`], marking the new text as still being
    /// composed. `selected` is relative to the new text.
    pub fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        new: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = self.target(range);
        // The whole composition is one step, taken when it begins.
        if self.marked.is_none() {
            self.record(Edit::Other);
        }
        self.open_group = None;
        self.text.replace_range(range.clone(), new);
        let start = range.start;
        self.marked = (!new.is_empty()).then(|| start..start + new.len());
        match selected {
            Some(s) => self.set_selection(start + s.start.min(new.len())..start + s.end.min(new.len())),
            None => self.place(start + new.len()),
        }
    }

    /// Keep the state before an edit, unless the edit joins the previous step.
    fn record(&mut self, edit: Edit) {
        self.redo.clear();
        if edit != Edit::Other && self.open_group == Some(edit) {
            return;
        }
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.remove(0);
        }
        let snapshot = self.snapshot();
        self.undo.push(snapshot);
        self.open_group = (edit != Edit::Other).then_some(edit);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.text.clone(), selection: self.selection.clone(), reversed: self.reversed }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.text = snapshot.text;
        self.selection = snapshot.selection;
        self.reversed = snapshot.reversed;
        self.marked = None;
        self.open_group = None;
    }

    /// Whether Undo has a step to take back.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Take back the latest step. Nothing changes while the input method is
    /// composing, so a composition is never split.
    pub fn undo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(snapshot) = self.undo.pop() else { return false };
        let current = self.snapshot();
        self.redo.push(current);
        self.restore(snapshot);
        true
    }

    /// Put back the step Undo took back.
    pub fn redo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(snapshot) = self.redo.pop() else { return false };
        let current = self.snapshot();
        self.undo.push(current);
        self.restore(snapshot);
        true
    }

    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        let r = range.or_else(|| self.marked.clone()).unwrap_or_else(|| self.selection.clone());
        let (a, b) = (self.floor(r.start), self.floor(r.end));
        a.min(b)..a.max(b)
    }

    /// The nearest character boundary at or before `offset`, within the text.
    fn floor(&self, offset: usize) -> usize {
        let mut o = offset.min(self.len());
        while !self.text.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    pub fn prev_grapheme(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        self.text[..o].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    pub fn next_grapheme(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        self.text[o..].graphemes(true).next().map_or(o, |g| o + g.len())
    }

    /// The start of the word before `offset`, skipping whitespace first.
    pub fn prev_word(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        let mut chars = self.text[..o].char_indices().rev().peekable();
        let mut pos = o;
        while let Some(&(i, c)) = chars.peek() {
            if class(c) != Class::Space {
                break;
            }
            pos = i;
            chars.next();
        }
        let Some(&(_, first)) = chars.peek() else { return pos };
        let kind = class(first);
        for (i, c) in chars {
            if class(c) != kind {
                break;
            }
            pos = i;
        }
        pos
    }

    /// The end of the word after `offset`, skipping whitespace first.
    pub fn next_word(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        let mut chars = self.text[o..].char_indices().map(|(i, c)| (o + i, c)).peekable();
        let mut pos = o;
        while let Some(&(i, c)) = chars.peek() {
            if class(c) != Class::Space {
                break;
            }
            pos = i + c.len_utf8();
            chars.next();
        }
        let Some(&(_, first)) = chars.peek() else { return pos };
        let kind = class(first);
        for (i, c) in chars {
            if class(c) != kind {
                break;
            }
            pos = i + c.len_utf8();
        }
        pos
    }

    /// The run of same-kind characters around `offset`, for double-click.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let o = self.floor(offset);
        let Some(c) = self.text[o..].chars().next().or_else(|| self.text[..o].chars().next_back())
        else {
            return o..o;
        };
        let kind = class(c);
        let start = self.text[..o]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| class(c) == kind)
            .last()
            .map_or(o, |(i, _)| i);
        let end = self.text[o..]
            .char_indices()
            .take_while(|&(_, c)| class(c) == kind)
            .last()
            .map_or(o, |(i, c)| o + i + c.len_utf8());
        start..end
    }

    /// Start of the paragraph (hard line) containing `offset`.
    pub fn line_start(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        self.text[..o].rfind('\n').map_or(0, |i| i + 1)
    }

    /// End of the paragraph (hard line) containing `offset`, before its newline.
    pub fn line_end(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        self.text[o..].find('\n').map_or(self.len(), |i| o + i)
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..self.floor(offset)].encode_utf16().count()
    }

    pub fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.text.char_indices() {
            if units >= offset {
                return i;
            }
            units += c.len_utf16();
        }
        self.len()
    }

    pub fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(r.start)..self.offset_to_utf16(r.end)
    }

    pub fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(r.start)..self.offset_from_utf16(r.end)
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> Buffer {
        let mut b = Buffer::default();
        b.replace(None, text);
        b
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut b = buffer("hello world");
        b.select(0..5);
        b.replace(None, "goodbye");
        assert_eq!(b.text(), "goodbye world");
        assert_eq!(b.selection(), 7..7);
    }

    #[test]
    fn selecting_past_the_anchor_reverses() {
        let mut b = buffer("abcdef");
        b.move_to(3);
        b.select_to(5);
        assert_eq!((b.selection(), b.reversed()), (3..5, false));
        b.select_to(1);
        assert_eq!((b.selection(), b.reversed(), b.cursor()), (1..3, true, 1));
        b.select_to(4);
        assert_eq!((b.selection(), b.reversed(), b.cursor()), (3..4, false, 4));
    }

    #[test]
    fn graphemes_move_over_whole_clusters() {
        let b = buffer("a👍🏽b");
        let after_emoji = 1 + "👍🏽".len();
        assert_eq!(b.next_grapheme(1), after_emoji);
        assert_eq!(b.prev_grapheme(after_emoji), 1);
        assert_eq!(b.prev_grapheme(0), 0);
        assert_eq!(b.next_grapheme(b.len()), b.len());
    }

    #[test]
    fn words_skip_spaces_then_one_kind_of_character() {
        let b = buffer("foo  bar.baz qux");
        assert_eq!(b.prev_word(5), 0);
        assert_eq!(b.prev_word(8), 5);
        assert_eq!(b.prev_word(9), 8);
        assert_eq!(b.next_word(0), 3);
        assert_eq!(b.next_word(3), 8);
        assert_eq!(b.next_word(12), b.len());
        assert_eq!(b.word_at(6), 5..8);
        assert_eq!(b.word_at(b.len()), 13..16);
    }

    #[test]
    fn lines_end_at_newlines() {
        let b = buffer("one\ntwo\n");
        assert_eq!((b.line_start(5), b.line_end(5)), (4, 7));
        assert_eq!((b.line_start(8), b.line_end(8)), (8, 8));
        assert_eq!((b.line_start(2), b.line_end(0)), (0, 3));
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let b = buffer("aé😀b");
        assert_eq!(b.offset_to_utf16(b.len()), 5);
        assert_eq!(b.offset_from_utf16(2), 3);
        assert_eq!(b.offset_from_utf16(4), 7);
        assert_eq!(b.offset_from_utf16(99), b.len());
        assert_eq!(b.offset_to_utf16(4), 2, "a byte inside a character rounds down");
    }

    #[test]
    fn composition_marks_then_commits() {
        let mut b = buffer("ab");
        b.move_to(1);
        b.replace_and_mark(None, "ni", Some(2..2));
        assert_eq!((b.text(), b.marked(), b.selection()), ("anib", Some(1..3), 3..3));
        b.replace(None, "你");
        assert_eq!((b.text(), b.marked(), b.cursor()), ("a你b", None, 4));
    }

    #[test]
    fn a_burst_of_typing_is_one_undo_step() {
        let mut b = Buffer::default();
        for c in ["h", "e", "l", "l", "o"] {
            b.replace_as(Edit::Type, None, c);
        }
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.undo());
        assert!(b.redo());
        assert_eq!((b.text(), b.cursor()), ("hello", 5));
    }

    #[test]
    fn moving_the_caret_ends_a_typing_burst() {
        let mut b = Buffer::default();
        b.replace_as(Edit::Type, None, "ab");
        b.move_to(1);
        b.replace_as(Edit::Type, None, "X");
        b.replace_as(Edit::Type, None, "Y");
        assert_eq!(b.text(), "aXYb");
        b.undo();
        assert_eq!((b.text(), b.selection()), ("ab", 1..1));
        b.undo();
        assert_eq!(b.text(), "");
    }

    #[test]
    fn deleting_and_typing_are_separate_steps() {
        let mut b = buffer_typed("abcd");
        b.replace_as(Edit::Delete, Some(3..4), "");
        b.replace_as(Edit::Delete, Some(2..3), "");
        b.replace_as(Edit::Type, None, "Z");
        assert_eq!(b.text(), "abZ");
        b.undo();
        assert_eq!(b.text(), "ab");
        b.undo();
        assert_eq!(b.text(), "abcd");
    }

    #[test]
    fn paste_and_cut_are_each_their_own_step() {
        let mut b = buffer_typed("one");
        b.replace(None, " two");
        b.replace(None, " three");
        b.select(0..3);
        b.replace(None, "");
        assert_eq!(b.text(), " two three");
        b.undo();
        assert_eq!((b.text(), b.selection()), ("one two three", 0..3));
        b.undo();
        assert_eq!(b.text(), "one two");
        b.undo();
        assert_eq!(b.text(), "one");
    }

    #[test]
    fn typing_over_a_selection_does_not_join_the_burst() {
        let mut b = buffer_typed("hello");
        b.select(0..5);
        b.replace_as(Edit::Type, None, "j");
        b.replace_as(Edit::Type, None, "i");
        assert_eq!(b.text(), "ji");
        b.undo();
        assert_eq!(b.text(), "j");
        b.undo();
        assert_eq!(b.text(), "hello");
    }

    #[test]
    fn a_new_edit_discards_what_could_be_redone() {
        let mut b = buffer_typed("one");
        b.replace(None, " two");
        b.undo();
        b.replace(None, " three");
        assert!(!b.redo());
        assert_eq!(b.text(), "one three");
        b.undo();
        b.undo();
        assert!(b.redo());
        assert!(b.redo());
        assert!(!b.redo());
        assert_eq!(b.text(), "one three");
    }

    #[test]
    fn a_composition_is_never_split() {
        let mut b = buffer_typed("ab");
        b.move_to(1);
        b.replace_and_mark(None, "n", Some(1..1));
        b.replace_and_mark(None, "ni", Some(2..2));
        assert!(!b.undo(), "nothing to undo while composing");
        assert_eq!(b.text(), "anib");
        b.replace(None, "你");
        assert_eq!(b.text(), "a你b");
        assert!(b.undo());
        assert_eq!((b.text(), b.selection(), b.marked()), ("ab", 1..1, None));
        assert!(b.redo());
        assert_eq!(b.text(), "a你b");
    }

    #[test]
    fn clearing_forgets_the_history() {
        let mut b = buffer_typed("sent");
        b.clear();
        assert!(!b.can_undo());
        assert!(!b.undo());
    }

    #[test]
    fn history_keeps_only_the_latest_steps() {
        let mut b = Buffer::default();
        for _ in 0..HISTORY_LIMIT + 10 {
            b.replace(None, "x");
        }
        let mut steps = 0;
        while b.undo() {
            steps += 1;
        }
        assert_eq!(steps, HISTORY_LIMIT);
        assert_eq!(b.len(), 10);
    }

    fn buffer_typed(text: &str) -> Buffer {
        let mut b = Buffer::default();
        b.replace_as(Edit::Type, None, text);
        b
    }
}
