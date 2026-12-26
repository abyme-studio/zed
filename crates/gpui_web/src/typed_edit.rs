//! What an `input` event of the IME mirror changed, apart from the browser so it is tested on any machine.

/// An edit's shape relative to the element's selection before it, in UTF-16 units: how much it
/// removed on either side of the selection, and what took the place of that and of the selection.
#[derive(Debug, PartialEq, Eq)]
pub struct TypedEdit {
    pub removed_before_selection: usize,
    pub removed_after_selection: usize,
    pub inserted_text: String,
}

impl TypedEdit {
    /// The edit that made `new` of `old`, where `selection` was selected and the caret is at `caret` now.
    ///
    /// A prefix/suffix diff is ambiguous when the inserted text
    /// shares characters with what follows it (inserting "pactor "
    /// before "pact" also reads as inserting "or pact" four units
    /// later). The edit's true position is not ambiguous: the browser
    /// leaves the caret at the end of an IME edit, so the suffix is
    /// anchored as "everything after the post-edit caret", and the
    /// prefix is capped to fit. Greedy matching is only a fallback
    /// for edits where the anchored suffix doesn't verify.
    ///
    /// The selection is replaced whole, so neither reaches into it: typing "C" over "Check" keeps
    /// no "C" of the old text, it types one.
    pub fn between(old: &str, new: &str, selection: (usize, usize), caret: Option<usize>) -> Self {
        let old: Vec<u16> = old.encode_utf16().collect();
        let new: Vec<u16> = new.encode_utf16().collect();
        let selection_start = selection.0.min(old.len());
        let selection_end = selection.1.clamp(selection_start, old.len());

        let anchored_suffix_length =
            caret
                .map(|caret| new.len().saturating_sub(caret))
                .filter(|&suffix_length| {
                    suffix_length <= old.len()
                        && old[old.len() - suffix_length..] == new[new.len() - suffix_length..]
                });
        let mut suffix_length = anchored_suffix_length
            .unwrap_or_else(|| {
                old.iter()
                    .rev()
                    .zip(new.iter().rev())
                    .take_while(|(old_unit, new_unit)| old_unit == new_unit)
                    .count()
            })
            .min(old.len() - selection_end);
        // Neither ends between the halves of a character: 😀 and 😁 begin with the same one.
        if suffix_length > 0 && (0xDC00..0xE000).contains(&old[old.len() - suffix_length]) {
            suffix_length -= 1;
        }
        let mut prefix_length = old
            .iter()
            .zip(&new)
            .take_while(|(old_unit, new_unit)| old_unit == new_unit)
            .count()
            .min(selection_start)
            .min(old.len() - suffix_length)
            .min(new.len() - suffix_length);
        if prefix_length > 0 && (0xD800..0xDC00).contains(&old[prefix_length - 1]) {
            prefix_length -= 1;
        }

        Self {
            removed_before_selection: selection_start - prefix_length,
            removed_after_selection: old.len() - suffix_length - selection_end,
            inserted_text: String::from_utf16_lossy(&new[prefix_length..new.len() - suffix_length]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the app's text becomes when the edit is made on it, as `register_input` makes it.
    fn applied(old: &str, new: &str, selection: (usize, usize), caret: Option<usize>) -> String {
        let edit = TypedEdit::between(old, new, selection, caret);
        let mut units: Vec<u16> = old.encode_utf16().collect();
        units.splice(
            selection.0 - edit.removed_before_selection..selection.1 + edit.removed_after_selection,
            edit.inserted_text.encode_utf16(),
        );
        String::from_utf16_lossy(&units)
    }

    #[test]
    fn typing_over_a_selection_keeps_a_letter_they_share() {
        let old = "Check the version number.";
        let all = (0, old.len());
        assert_eq!(applied(old, "C", all, Some(1)), "C");
        assert_eq!(applied(old, "Check it.", all, Some(9)), "Check it.");
        // The last word alone, and its last letter where the browser does not say the caret.
        assert_eq!(
            applied(old, "Check the version n", (18, 25), Some(19)),
            "Check the version n"
        );
        assert_eq!(
            applied(old, "Check the version .", (18, 25), None),
            "Check the version ."
        );
    }

    #[test]
    fn a_keyboards_edits_round_the_caret_are_its_own() {
        // Autocorrection, a deletion, and text that begins as what follows it.
        assert_eq!(
            TypedEdit::between("teh", "the ", (3, 3), Some(4)),
            TypedEdit {
                removed_before_selection: 2,
                removed_after_selection: 0,
                inserted_text: "he ".into()
            }
        );
        assert_eq!(applied("hello", "hell", (5, 5), Some(4)), "hell");
        assert_eq!(
            TypedEdit::between("a pact", "a pactor pact", (2, 2), Some(9)),
            TypedEdit {
                removed_before_selection: 0,
                removed_after_selection: 0,
                inserted_text: "pactor ".into()
            }
        );
    }

    #[test]
    fn an_emoji_put_in_place_of_another_is_whole() {
        // Of two that share their first half, and of two that share their second.
        for (old, new) in [
            ("a\u{1F600}b", "a\u{1F601}b"),
            ("a\u{1F600}b", "a\u{1FA00}b"),
        ] {
            // The caret after it, before it, and not said.
            for (selection, caret) in [(3, Some(3)), (3, None), (1, None)] {
                assert_eq!(applied(old, new, (selection, selection), caret), new);
            }
        }
    }

    #[test]
    fn every_edit_of_a_short_text_comes_out_as_the_browser_has_it() {
        let texts: Vec<String> = (0..=4usize)
            .flat_map(|length| {
                (0..1usize << length).map(move |bits| {
                    (0..length)
                        .map(|at| if bits >> at & 1 == 0 { 'a' } else { 'b' })
                        .collect()
                })
            })
            .collect();
        for old in &texts {
            for start in 0..=old.len() {
                for end in start..=old.len() {
                    for typed in &texts {
                        let new = format!("{}{typed}{}", &old[..start], &old[end..]);
                        for caret in [Some(start + typed.len()), None] {
                            assert_eq!(
                                applied(old, &new, (start, end), caret),
                                new,
                                "{typed:?} over {start}..{end} of {old:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
