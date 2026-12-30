//! What the app's view holds of the focused input's text, apart from the platform so it is tested on
//! any machine (`android/text_input.rs` talks to the view).
//!
//! The view edits a copy of the text on Android's thread while the app changes the text on GPUI's.
//! Each text sent is numbered, and each edit names the text it was made on, so an edit made on an
//! older one gives only its own change, moved to where that belongs now (`carry`). The view drops a
//! text sent before its newest edit reached us, so nothing sent since the one it names was taken.

use std::ops::Range;

/// The input's text around its caret, in UTF-16 units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    /// Where `text` starts in the document.
    pub base: usize,
    pub text: Vec<u16>,
    /// How much of the document follows `text`.
    pub tail: usize,
    pub selection: Range<usize>,
    pub compose: Option<Range<usize>>,
}

/// How many sent texts are remembered while the view answers none.
const SENT: usize = 32;

#[derive(Default)]
pub(crate) struct TypedText {
    number: u32,
    /// Sent since the view's last edit, oldest first.
    sent: Vec<(u32, Held)>,
    /// What the view holds after its last edit, and the text sent that it began with.
    held: Option<(u32, Held)>,
}

impl TypedText {
    /// Another input has the focus, or none.
    pub(crate) fn forget(&mut self) {
        self.sent.clear();
        self.held = None;
    }

    /// What the view holds once it has what was sent.
    pub(crate) fn shown(&self) -> Option<&Held> {
        self.sent
            .last()
            .or(self.held.as_ref())
            .map(|(_, held)| held)
    }

    /// The number to send `now` with; none when the view has it.
    pub(crate) fn send(&mut self, now: Held) -> Option<u32> {
        if let Some((_, last)) = self.sent.last_mut().or(self.held.as_mut()) {
            if (last.base, &last.text, &last.selection, &last.compose)
                == (now.base, &now.text, &now.selection, &now.compose)
            {
                last.tail = now.tail;
                return None;
            }
        }
        self.number += 1;
        if self.sent.len() == SENT {
            self.sent.remove(0);
        }
        self.sent.push((self.number, now));
        Some(self.number)
    }

    /// The view edited text `number`: what it held before. None for one no longer known.
    pub(crate) fn edited(&mut self, number: u32) -> Option<Held> {
        let sent = std::mem::take(&mut self.sent);
        let held = self.held.take();
        let (_, before) = sent.into_iter().chain(held).find(|(n, _)| *n == number)?;
        self.held = Some((number, before.clone()));
        Some(before)
    }

    /// What the view holds after the edit last given to `edited`.
    pub(crate) fn holds(&mut self, after: Held) {
        if let Some((_, held)) = &mut self.held {
            *held = after;
        }
    }
}

impl Held {
    /// Whether an edit of the view's on this text, which made `after` of it, comes behind the app's own:
    /// another text there `now`, or the caret elsewhere (`selection`) for an edit that only marks a word
    /// or moves the caret, as a keyboard coming up does round the caret it knew.
    pub(crate) fn behind(&self, after: &[u16], now: &[u16], selection: &Range<usize>) -> bool {
        now != self.text || (after == self.text && *selection != self.selection)
    }
}

/// The smallest run of `old` that became another in `new`, with the caret at `caret` after it, and
/// that run of `new`. The caret says which of a run of equal characters is the one typed.
fn change(old: &[u16], new: &[u16], caret: usize) -> (Range<usize>, Range<usize>) {
    let high = |u: u16| (0xD800..0xDC00).contains(&u);
    let low = |u: u16| (0xDC00..0xE000).contains(&u);
    let most = caret.saturating_sub(new.len().saturating_sub(old.len()));
    let mut start = old
        .iter()
        .zip(new)
        .take(most)
        .take_while(|(a, b)| a == b)
        .count();
    // Never between the halves of a character.
    if start > 0 && high(old[start - 1]) {
        start -= 1;
    }
    let mut end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if end > 0 && low(old[old.len() - end]) {
        end -= 1;
    }
    (start..old.len() - end, start..new.len() - end)
}

/// An edit of the view's that made `after` (its text, and the caret in it) of `before`, for the text that is `now` there: the run of
/// `now` it replaces, and with what. None when that leaves nothing to change.
pub(crate) fn carry(
    before: &[u16],
    after: (&[u16], usize),
    now: &[u16],
) -> Option<(Range<usize>, Vec<u16>)> {
    let (from, to) = change(before, after.0, after.1);
    if from.is_empty() && to.is_empty() {
        return None;
    }
    // Nothing says where theirs was made among its like: the caret there is the view's own.
    let (theirs, became) = change(before, now, usize::MAX);
    // It corrected or deleted what is gone.
    if !from.is_empty() && theirs.start <= from.start && from.end <= theirs.end {
        return None;
    }
    // At the place of theirs, it goes after it.
    let at = |i: usize| {
        let i = if i >= theirs.end {
            i - theirs.end + became.end
        } else {
            i.min(became.end)
        };
        // Never between the halves of a character of theirs.
        let split = i > 0
            && now.get(i).is_some_and(|u| (0xDC00..0xE000).contains(u))
            && (0xD800..0xDC00).contains(&now[i - 1]);
        if split { i + 1 } else { i }
    };
    let start = at(from.start);
    Some((start..at(from.end).max(start), after.0[to].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn held(s: &str) -> Held {
        let n = units(s).len();
        Held {
            base: 0,
            text: units(s),
            tail: 0,
            selection: n..n,
            compose: None,
        }
    }

    /// The app's view, by an `InputConnection`'s rules, and the document, with what is on its way
    /// between them.
    struct Both {
        ours: TypedText,
        doc: Vec<u16>,
        view: Vec<u16>,
        taken: u32,
        edits: u32,
        applied: u32,
        to_view: Vec<(u32, u32, Vec<u16>)>,
        to_us: Vec<(u32, u32, Vec<u16>)>,
    }

    impl Both {
        fn new(s: &str) -> Self {
            let mut both = Both {
                ours: TypedText::default(),
                doc: units(s),
                view: vec![],
                taken: 0,
                edits: 0,
                applied: 0,
                to_view: vec![],
                to_us: vec![],
            };
            both.push();
            both.view_hears();
            both
        }

        fn push(&mut self) {
            if let Some(n) = self.ours.send(held(&String::from_utf16_lossy(&self.doc))) {
                self.to_view.push((self.applied, n, self.doc.clone()));
            }
        }

        fn app(&mut self, s: &str) {
            self.doc = units(s);
            self.push();
        }

        fn types(&mut self, view: &str) {
            self.view = units(view);
            self.edits += 1;
            self.to_us.push((self.edits, self.taken, self.view.clone()));
        }

        fn view_hears(&mut self) {
            for (seq, n, text) in std::mem::take(&mut self.to_view) {
                if seq >= self.edits {
                    self.taken = n;
                    self.view = text;
                }
            }
        }

        fn we_hear(&mut self) {
            for (seq, on, after) in std::mem::take(&mut self.to_us) {
                self.applied = seq;
                if let Some(before) = self.ours.edited(on) {
                    if let Some((run, text)) = carry(&before.text, (&after, after.len()), &self.doc)
                    {
                        self.doc.splice(run, text);
                    }
                    self.ours.holds(Held {
                        text: after.clone(),
                        selection: after.len()..after.len(),
                        ..before
                    });
                }
                self.push();
            }
        }

        fn settles(&mut self, s: &str) {
            for _ in 0..4 {
                self.we_hear();
                self.view_hears();
            }
            assert_eq!(
                (
                    String::from_utf16_lossy(&self.doc),
                    String::from_utf16_lossy(&self.view)
                ),
                (s.into(), s.into())
            );
        }
    }

    #[test]
    fn a_letter_on_its_way_as_the_box_empties_is_alone_in_it() {
        let mut both = Both::new("hello");
        both.app("");
        both.types("hellod");
        both.view_hears();
        both.settles("d");
        both.types("");
        both.settles("");
    }

    #[test]
    fn letters_typed_as_another_person_writes_stay_together() {
        let mut both = Both::new("abc");
        both.types("abcd");
        both.app("Xabc");
        both.types("abcde");
        both.view_hears();
        both.settles("Xabcde");
        both.types("Xabcdef");
        both.settles("Xabcdef");
    }

    #[test]
    fn the_view_takes_the_first_of_two_texts_and_types_on_it() {
        let mut both = Both::new("one");
        both.app("one two");
        let second = both.to_view.len();
        both.app("zero one two");
        let late = both.to_view.split_off(second);
        both.view_hears();
        both.types("one two!");
        both.to_view = late;
        both.view_hears();
        both.settles("zero one two!");
    }

    #[test]
    fn an_edit_on_another_inputs_text_is_dropped_and_the_text_sent_again() {
        let mut both = Both::new("old field");
        both.ours.forget();
        both.app("new");
        both.types("old fields");
        both.view_hears();
        both.settles("new");
    }

    #[test]
    fn a_change_is_carried_past_another() {
        let on = |before: &str, after: &str, now: &str| {
            let mut now = units(now);
            let after = units(after);
            if let Some((run, text)) = carry(&units(before), (&after, after.len()), &now) {
                now.splice(run, text);
            }
            String::from_utf16(&now).expect("whole characters")
        };
        assert_eq!(on("one two", "one 2", "zero one two"), "zero one 2");
        assert_eq!(on("one two", "on two", "one two three"), "on two three");
        assert_eq!(on("one two", "one two", "three"), "three");
        assert_eq!(on("a😀", "a😁", "ba😀"), "ba😁");
        // The other took the words it was in.
        assert_eq!(on("one two six", "one twos six", "one six"), "one ssix");
        // A name was picked for the letters it follows.
        assert_eq!(on("to @jo", "to @jox", "to @john "), "to @john x");
        // The word it corrects was sent.
        assert_eq!(on("teh", "the", ""), "");
        // A letter put inside a word that became one character goes after it.
        let carried = carry(&units("aa"), (&units("aba"), 2), &units("😀"));
        assert_eq!(carried, Some((2..2, units("b"))));
    }

    #[test]
    fn an_edit_before_what_another_added_is_kept() {
        let now = units("one two three");
        assert_eq!(
            carry(&units("one two"), (&units("on two"), 2), &now),
            Some((2..3, vec![]))
        );
    }

    #[test]
    fn a_word_marked_round_a_caret_the_app_moved_since_is_behind() {
        let on = held("one two");
        assert!(on.behind(&on.text, &on.text, &(0..0)));
        assert!(!on.behind(&on.text, &on.text, &(7..7)));
        // A letter is never lost for it, and goes where the view had the caret.
        assert!(!on.behind(&units("one twos"), &on.text, &(0..0)));
        assert!(on.behind(&on.text, &units("one"), &(7..7)));
    }

    #[test]
    fn a_letter_typed_among_its_like_goes_where_the_caret_was() {
        let (before, after, now) = (units("aab"), units("aaab"), units("aaXb"));
        assert_eq!(carry(&before, (&after, 1), &now), Some((0..0, units("a"))));
        assert_eq!(carry(&before, (&after, 3), &now), Some((3..3, units("a"))));
    }
}
