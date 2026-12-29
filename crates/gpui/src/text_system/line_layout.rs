use crate::{
    Bounds, FontId, GlyphId, Pixels, PlatformTextSystem, Point, SharedString, Size, TextAlign,
    TextWrapStyle, WordBreak, point, px, size,
};
use collections::{FxHashMap, FxHashSet};
use itertools::Itertools;
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;
use std::{
    borrow::{Borrow, Cow},
    cell::RefCell,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::{LineWrapper, WrapOptions};

/// A laid out and styled line of text
#[derive(Clone, Default, Debug)]
pub struct LineLayout {
    /// The font size for this line
    pub font_size: Pixels,
    /// The width of the line
    pub width: Pixels,
    /// The ascent of the line
    pub ascent: Pixels,
    /// The descent of the line
    pub descent: Pixels,
    /// The shaped runs that make up this line
    pub runs: Vec<ShapedRun>,
    /// The length of the line in utf-8 bytes
    pub len: usize,
}

/// A run of text that has been shaped .
#[derive(Debug, Clone)]
pub struct ShapedRun {
    /// The font id for this run
    pub font_id: FontId,
    /// The glyphs that make up this run
    pub glyphs: Vec<ShapedGlyph>,
    /// The size of this run's glyphs, where it is not the line's.
    pub font_size: Option<Pixels>,
}

/// A single glyph, ready to paint.
#[derive(Clone, Debug)]
pub struct ShapedGlyph {
    /// The ID for this glyph, as determined by the text system.
    pub id: GlyphId,

    /// The position of this glyph in its containing line.
    pub position: Point<Pixels>,

    /// The index of this glyph in the original text.
    pub index: usize,

    /// Whether this glyph is an emoji
    pub is_emoji: bool,

    /// Whether this glyph is a placeholder for an [`InlineObject`] and should not be painted.
    pub is_replaced: bool,
}

/// Dimensions and byte span of an inline object embedded within shaped text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InlineObject {
    /// The UTF-8 byte range in the text replaced by this inline object.
    pub range: Range<usize>,
    /// The horizontal advance width reserved for this inline object.
    pub width: Pixels,
    /// The height of this inline object above the text baseline.
    pub ascent: Pixels,
    /// The depth of this inline object below the text baseline.
    pub descent: Pixels,
}

/// Layout metrics for a single wrapped row within a [`WrappedLineLayout`].
#[derive(Clone, Debug, PartialEq)]
pub struct WrappedRowLayout {
    /// The UTF-8 byte range covered by this row within the line.
    pub byte_range: Range<usize>,
    /// The horizontal x-range of this row in the unwrapped [`LineLayout`].
    pub unwrapped_x_range: Range<Pixels>,
    /// The vertical offset of the top of this row from the top of the [`WrappedLineLayout`].
    pub y: Pixels,
    /// The total height of this row.
    pub height: Pixels,
    /// The distance from `y` to the text baseline of this row.
    pub baseline: Pixels,
}

/// Resolved bounds and baseline position of a laid-out [`InlineObject`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineObjectPlacement {
    /// The bounding box of the inline object (`width` by `ascent + descent`).
    pub bounds: Bounds<Pixels>,
    /// The y-coordinate of the text baseline for the row containing this inline object.
    pub baseline_y: Pixels,
}

impl LineLayout {
    /// The x at which the row wrapped at `boundary` ends, for aligning it: the spaces it is
    /// wrapped after hang past its end, as CSS's do. `text` is this line's.
    pub fn row_end_x(&self, boundary: &WrapBoundary, text: &str) -> Pixels {
        let glyphs = &self.runs[boundary.run_ix].glyphs[..boundary.glyph_ix];
        let mut end = self.runs[boundary.run_ix].glyphs[boundary.glyph_ix].position.x;
        let before = self.runs[..boundary.run_ix].iter().map(|run| &run.glyphs[..]);
        for glyph in before.chain([glyphs]).rev().flat_map(|glyphs| glyphs.iter().rev()) {
            if text.as_bytes().get(glyph.index) != Some(&b' ') {
                break;
            }
            end = glyph.position.x;
        }
        end
    }

    /// The index for the character at the given x coordinate
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x >= self.width {
            None
        } else {
            for run in self.runs.iter().rev() {
                for glyph in run.glyphs.iter().rev() {
                    if glyph.position.x <= x {
                        return Some(glyph.index);
                    }
                }
            }
            Some(0)
        }
    }

    /// closest_index_for_x returns the character boundary closest to the given x coordinate
    /// (e.g. to handle aligning up/down arrow keys)
    pub fn closest_index_for_x(&self, x: Pixels) -> usize {
        if self.is_reordered() {
            let clusters = self.clusters();
            let Some(at) = clusters
                .iter()
                .find(|cluster| x < cluster.x.end)
                .or(clusters.iter().max_by_key(|cluster| cluster.index))
            else {
                return 0;
            };
            let right_half = x > (at.x.start + at.x.end) / 2.;
            return if right_half == at.right_to_left {
                at.index
            } else {
                at.end
            };
        }

        let mut prev_index = 0;
        let mut prev_x = px(0.);

        for run in self.runs.iter() {
            for glyph in run.glyphs.iter() {
                if glyph.position.x >= x {
                    if glyph.position.x - x < x - prev_x {
                        return glyph.index;
                    } else {
                        return prev_index;
                    }
                }
                prev_index = glyph.index;
                prev_x = glyph.position.x;
            }
        }

        if self.len == 1 {
            if x > self.width / 2. {
                return 1;
            } else {
                return 0;
            }
        }

        self.len
    }

    /// The x position of the character at the given index
    pub fn x_for_index(&self, index: usize) -> Pixels {
        if self.is_reordered() {
            // Where the character begins, which is its right edge in Arabic; past the last one,
            // where that ends.
            let clusters = self.clusters();
            let next = clusters
                .iter()
                .filter(|cluster| cluster.index >= index)
                .min_by_key(|cluster| cluster.index);
            return match (next, clusters.iter().max_by_key(|cluster| cluster.index)) {
                (Some(next), _) => next.edge(next.right_to_left),
                (None, Some(last)) => last.edge(!last.right_to_left),
                (None, None) => self.width,
            };
        }

        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return glyph.position.x;
                }
            }
        }
        self.width
    }

    /// The corresponding Font at the given index
    pub fn font_id_for_index(&self, index: usize) -> Option<FontId> {
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return Some(run.font_id);
                }
            }
        }
        None
    }

    /// Split this layout at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` contains glyphs for bytes `[0, byte_index)` with original positions.
    ///   Its width equals the x-advance up to the split point.
    /// - `suffix` contains glyphs for bytes `[byte_index, len)` with positions
    ///   shifted left so the first glyph starts at x=0, and byte indices rebased to 0.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (LineLayout, LineLayout) {
        let x_offset = self.x_for_index(byte_index);

        // Partition glyph runs. A single run may contribute glyphs to both halves.
        let mut left_runs = Vec::new();
        let mut right_runs = Vec::new();

        for run in &self.runs {
            let split_pos = run.glyphs.partition_point(|g| g.index < byte_index);

            if split_pos > 0 {
                left_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: run.glyphs[..split_pos].to_vec(),
                    font_size: run.font_size,
                });
            }

            if split_pos < run.glyphs.len() {
                let right_glyphs = run.glyphs[split_pos..]
                    .iter()
                    .map(|g| ShapedGlyph {
                        id: g.id,
                        position: point(g.position.x - x_offset, g.position.y),
                        index: g.index - byte_index,
                        is_emoji: g.is_emoji,
                        is_replaced: g.is_replaced,
                    })
                    .collect();
                right_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: right_glyphs,
                    font_size: run.font_size,
                });
            }
        }

        let left = LineLayout {
            font_size: self.font_size,
            width: x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: left_runs,
            len: byte_index,
        };

        let right = LineLayout {
            font_size: self.font_size,
            width: self.width - x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: right_runs,
            len: self.len - byte_index,
        };

        (left, right)
    }

    #[cfg(test)]
    fn compute_wrap_boundaries(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        scratch: &mut WrapScratch,
    ) -> SmallVec<[WrapBoundary; 1]> {
        self.compute_wrap_boundaries_with_inline_objects(
            text,
            wrap_width,
            max_lines,
            &[],
            WordBreak::Normal,
            scratch,
        )
    }

    /// The wrap boundaries for `wrap_width` and `wrap_options`. A balanced paragraph keeps the
    /// line count it has at `wrap_width`, at the narrowest width that still gives it. The
    /// layout's width stays `wrap_width`, so the text's box and its alignment are unchanged.
    fn wrap(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        inline_objects: &[InlineObject],
        wrap_options: WrapOptions,
        scratch: &mut WrapScratch,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let mut wrap_at = |width| {
            self.compute_wrap_boundaries_with_inline_objects(
                text,
                width,
                max_lines,
                inline_objects,
                wrap_options.word_break,
                scratch,
            )
        };
        let boundaries = wrap_at(wrap_width);
        let lines = boundaries.len() + 1;
        // A clamped paragraph is not balanced: its hidden lines would move the visible breaks.
        if wrap_options.text_wrap_style != TextWrapStyle::Balance
            || lines < 2
            || lines > TextWrapStyle::BALANCE_MAX_LINES
            || max_lines.is_some()
        {
            return boundaries;
        }

        // No width under the text's width over its line count keeps the count, and one under the
        // widest word cuts it, so the search starts there. Fewer lines never come from a narrower
        // width.
        let mut narrowest = boundaries;
        let mut fits = wrap_width;
        let widest_word = self.min_content_width(text, inline_objects, wrap_options.word_break);
        let mut too_narrow = (self.width / lines as f32).max(widest_word).min(wrap_width);
        while fits - too_narrow > px(0.5) {
            let width = (fits + too_narrow) / 2.;
            let boundaries = wrap_at(width);
            if boundaries.len() + 1 == lines {
                fits = width;
                narrowest = boundaries;
            } else {
                too_narrow = width;
            }
        }
        narrowest
    }

    /// The clusters of a reordered line from left to right, each with the way it is read.
    fn clusters(&self) -> Vec<Cluster> {
        let mut clusters: Vec<Cluster> = Vec::new();
        for glyph in self.runs.iter().flat_map(|run| &run.glyphs) {
            // A letter's marks are glyphs of its own cluster, drawn anywhere over it.
            if let Some(last) = clusters.last_mut()
                && last.index == glyph.index
            {
                last.x.start = last.x.start.min(glyph.position.x);
                continue;
            }
            clusters.push(Cluster {
                index: glyph.index,
                end: self.len,
                x: glyph.position.x..self.width,
                right_to_left: false,
            });
        }
        for ix in 1..clusters.len() {
            clusters[ix - 1].x.end = clusters[ix].x.start;
        }
        let mut order: Vec<usize> = (0..clusters.len()).collect();
        order.sort_unstable_by_key(|&ix| clusters[ix].index);
        // A neighbour in the text that is a neighbour on the line says the way: the character
        // after it, or before it at the end of a stretch.
        for (nth, &ix) in order.iter().enumerate() {
            let after = order.get(nth + 1).copied();
            let before = nth.checked_sub(1).map(|nth| order[nth]);
            clusters[ix].right_to_left = if after == Some(ix + 1) {
                false
            } else if after.is_some_and(|after| after + 1 == ix) {
                true
            } else {
                before == Some(ix + 1)
            };
            if let Some(after) = after {
                clusters[ix].end = clusters[after].index;
            }
        }
        clusters
    }

    /// Whether some glyph stands before one of an earlier character, as right to left text's do.
    fn is_reordered(&self) -> bool {
        !self
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
            .is_sorted()
    }

    /// The width of the widest part no line may break in, a word mostly: no wrap width makes a line
    /// narrower without cutting one. The spaces a line may break after hang past its end.
    pub(crate) fn min_content_width(
        &self,
        text: &str,
        inline_objects: &[InlineObject],
        word_break: WordBreak,
    ) -> Pixels {
        // An object holds to the words beside it, as `compute_wrap_boundaries_with_inline_objects` has it.
        let mut source = Cow::Borrowed(text);
        for object in inline_objects {
            source
                .to_mut()
                .replace_range(object.range.clone(), &"a".repeat(object.range.len()));
        }
        let breaks: Vec<usize> = match word_break {
            WordBreak::Normal => LineWrapper::break_indices(&source).collect(),
            WordBreak::BreakAll => source.grapheme_indices(true).map(|(ix, _)| ix).collect(),
        };
        let mut widest = Pixels::ZERO;
        // The part the last glyph is in, and where on the line it starts.
        let mut part = (usize::MAX, Pixels::ZERO);
        let mut glyphs = self.runs.iter().flat_map(|run| &run.glyphs).peekable();
        while let Some(glyph) = glyphs.next() {
            let ix = breaks.partition_point(|at| *at <= glyph.index);
            if part.0 != ix {
                part = (ix, glyph.position.x);
            }
            if source.as_bytes().get(glyph.index) != Some(&b' ') {
                let end = glyphs.peek().map_or(self.width, |next| next.position.x);
                widest = widest.max(end - part.1);
            }
        }
        widest
    }

    /// The byte each row starts at when the text is cut at `wrap_width` in its own order.
    fn row_starts(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        inline_objects: &[InlineObject],
        word_break: WordBreak,
    ) -> SmallVec<[usize; 4]> {
        // Each cluster's width, by its first byte.
        let mut widths: std::collections::BTreeMap<usize, Pixels> = Default::default();
        let mut glyphs = self.runs.iter().flat_map(|run| &run.glyphs).peekable();
        while let Some(glyph) = glyphs.next() {
            let end = glyphs.peek().map_or(self.width, |next| next.position.x);
            *widths.entry(glyph.index).or_default() += end - glyph.position.x;
        }
        // An object holds to the words beside it, as `compute_wrap_boundaries_with_inline_objects` has it.
        let mut source = text.to_string();
        for object in inline_objects {
            source.replace_range(object.range.clone(), &"a".repeat(object.range.len()));
        }
        let breaks: Vec<usize> = match word_break {
            WordBreak::Normal => LineWrapper::break_indices(&source)
                .filter(|index| *index > 0 && widths.contains_key(index))
                .collect(),
            WordBreak::BreakAll => widths.keys().copied().filter(|index| *index > 0).collect(),
        };

        let mut starts: SmallVec<[usize; 4]> = SmallVec::from_slice(&[0]);
        let mut row = Pixels::ZERO;
        let mut start = 0;
        for end in breaks.into_iter().chain([source.len()]) {
            if start == end {
                continue;
            }
            let width = |range: Range<usize>| {
                widths
                    .range(range)
                    .fold(Pixels::ZERO, |sum, (_, width)| sum + *width)
            };
            // A space past the edge hangs: it never takes its word to the next row.
            let solid = width(start..start + source[start..end].trim_end_matches(' ').len());
            if row > Pixels::ZERO && row + solid > wrap_width {
                starts.push(start);
                row = Pixels::ZERO;
            }
            if solid > wrap_width {
                // A word wider than the row is cut between its clusters.
                for (&index, &width) in widths.range(start..end) {
                    if row > Pixels::ZERO
                        && row + width > wrap_width
                        && source.as_bytes()[index] != b' '
                    {
                        starts.push(index);
                        row = Pixels::ZERO;
                    }
                    row += width;
                }
            } else {
                row += width(start..end);
            }
            start = end;
        }
        starts.truncate(max_lines.unwrap_or(usize::MAX).max(1));
        starts
    }

    fn compute_wrap_boundaries_with_inline_objects(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        inline_objects: &[InlineObject],
        word_break: WordBreak,
        scratch: &mut WrapScratch,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let mut boundaries = SmallVec::new();
        let mut current_segment: Option<Range<usize>> = None;
        let mut last_candidate_ix = None;
        let mut last_candidate_x = px(0.);
        let mut last_boundary = WrapBoundary {
            run_ix: 0,
            glyph_ix: 0,
        };
        let mut last_boundary_x = px(0.);
        // Shaping can combine characters across a line break opportunity, so we ignore those
        // break opportunities that would separate them.
        let WrapScratch {
            glyph_indices,
            break_indices,
            break_text,
        } = scratch;
        let break_source = if inline_objects.is_empty() {
            text
        } else {
            // U+FFFC has UAX #14 class CB (Contingent Break), which allows line breaks immediately
            // before and after the placeholder even when adjacent to word characters or punctuation
            // (such as `($x$,` or `$n$th`). Substituting ASCII letters across inline-object spans
            // matches `LineWrapper::wrap_line` so inline objects attach to surrounding words.
            break_text.clear();
            break_text.reserve(text.len());
            let mut cursor = 0;
            for object in inline_objects {
                break_text.push_str(&text[cursor..object.range.start]);
                break_text.extend(std::iter::repeat_n('a', object.range.len()));
                cursor = object.range.end;
            }
            break_text.push_str(&text[cursor..]);
            break_text.as_str()
        };
        glyph_indices.clear();
        glyph_indices.extend(
            self.runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index)),
        );
        break_indices.clear();
        match word_break {
            WordBreak::Normal => break_indices.extend(
                LineWrapper::break_indices(break_source)
                    .filter(|index| glyph_indices.contains(index)),
            ),
            // Every grapheme starts a segment of its own, so a line may end after any of them.
            // A shaped cluster still holds together, as its parts share one glyph index.
            WordBreak::BreakAll => break_indices.extend(
                break_source
                    .grapheme_indices(true)
                    .map(|(index, _)| index)
                    .filter(|index| *index > 0 && glyph_indices.contains(index)),
            ),
        }
        let mut glyphs = self
            .runs
            .iter()
            .enumerate()
            .flat_map(move |(run_ix, run)| {
                run.glyphs.iter().enumerate().map(move |(glyph_ix, glyph)| {
                    (
                        WrapBoundary { run_ix, glyph_ix },
                        glyph.index,
                        glyph.position.x,
                    )
                })
            })
            .dedup_by(|(_, previous_index, ..), (_, index, ..)| previous_index == index)
            .peekable();

        while let Some((boundary, index, x)) = glyphs.next() {
            let byte = break_source.as_bytes()[index];
            if byte == b'\n' {
                continue;
            }

            if byte != b' '
                && current_segment
                    .as_ref()
                    .is_none_or(|segment| !segment.contains(&index))
            {
                // Detect transitions between line-break segments rather than matching glyph
                // indices directly, to accommodate RTL text. Workaround for the lack of complete
                // UAX #9 support.
                let segment = break_indices.partition_point(|break_index| *break_index <= index);
                if current_segment.is_some() {
                    last_candidate_ix = Some(boundary);
                    last_candidate_x = x;
                }
                let start = segment
                    .checked_sub(1)
                    .and_then(|previous| break_indices.get(previous))
                    .copied()
                    .unwrap_or(0);
                let end = break_indices
                    .get(segment)
                    .copied()
                    .unwrap_or(break_source.len());
                current_segment = Some(start..end);
            }

            let next_x = glyphs.peek().map_or(self.width, |(_, _, x)| *x);
            let width = next_x - last_boundary_x;

            // A space past the edge hangs, as CSS's does: it never takes its word to the next line.
            if byte != b' ' && width > wrap_width && boundary > last_boundary {
                // When used line_clamp, we should limit the number of lines.
                if let Some(max_lines) = max_lines
                    && boundaries.len() >= max_lines.saturating_sub(1)
                {
                    break;
                }

                if let Some(last_candidate_ix) = last_candidate_ix.take() {
                    last_boundary = last_candidate_ix;
                    last_boundary_x = last_candidate_x;
                } else {
                    last_boundary = boundary;
                    last_boundary_x = x;
                }
                boundaries.push(last_boundary);
            }
        }

        boundaries
    }
}

/// One or more characters shaped as one, on a line that holds right to left letters.
struct Cluster {
    /// Its first byte, and the byte after it.
    index: usize,
    end: usize,
    x: Range<Pixels>,
    right_to_left: bool,
}

impl Cluster {
    fn edge(&self, right: bool) -> Pixels {
        if right { self.x.end } else { self.x.start }
    }
}

/// Whether `c` is a letter of a script written right to left: Hebrew, Arabic and its kin, and the
/// blocks Unicode keeps for others of them.
fn is_right_to_left(c: char) -> bool {
    matches!(c, '\u{590}'..='\u{8FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}' | '\u{10800}'..='\u{10FFF}' | '\u{1E800}'..='\u{1EFFF}')
}

/// Unicode's zero width joiner: the letter beside it takes the shape it has beside another.
const JOINER: &str = "\u{200D}";

/// Whether `index` is between two right to left letters of one word.
fn is_joined_at(text: &str, index: usize) -> bool {
    let is_letter = |c: Option<char>| c.is_some_and(|c| c.is_alphabetic() && is_right_to_left(c));
    is_letter(text[..index].chars().next_back()) && is_letter(text[index..].chars().next())
}

/// A line of text that has been wrapped to fit a given width
#[derive(Default, Debug)]
pub struct WrappedLineLayout {
    /// The line layout, pre-wrapping.
    pub unwrapped_layout: Arc<LineLayout>,

    /// The boundaries at which the line was wrapped
    pub wrap_boundaries: SmallVec<[WrapBoundary; 1]>,

    /// The width of the line, if it was wrapped
    pub wrap_width: Option<Pixels>,

    /// Inline objects embedded in this line, if any.
    pub(crate) inline_objects: Option<Arc<[InlineObject]>>,

    /// Whether the rows were shaped one by one, as text that holds right to left letters is: a
    /// row's first glyph is then not always its first character.
    pub(crate) rows_reordered: bool,
}

/// A boundary at which a line was wrapped
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WrapBoundary {
    /// The index in the run just before the line was wrapped
    pub run_ix: usize,
    /// The index of the glyph just before the line was wrapped
    pub glyph_ix: usize,
}

impl WrappedLineLayout {
    /// The byte index the row after `boundary_ix` starts at, and its left edge in the unwrapped layout.
    fn row_start(&self, boundary_ix: usize) -> (usize, Pixels) {
        let boundary = self.wrap_boundaries[boundary_ix];
        let runs = &self.unwrapped_layout.runs;
        let glyph = &runs[boundary.run_ix].glyphs[boundary.glyph_ix];
        if !self.rows_reordered {
            return (glyph.index, glyph.position.x);
        }
        // Every row starts a run of its own, so its glyphs are those of whole runs.
        let end = self
            .wrap_boundaries
            .get(boundary_ix + 1)
            .map_or(runs.len(), |next| next.run_ix);
        let index = runs[boundary.run_ix..end]
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
            .min()
            .unwrap_or(glyph.index);
        (index, glyph.position.x)
    }

    /// The length of the underlying text, in utf8 bytes.
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// The width of this line, in pixels, whether or not it was wrapped.
    pub fn width(&self) -> Pixels {
        self.wrap_width
            .unwrap_or(Pixels::MAX)
            .min(self.unwrapped_layout.width)
    }

    /// The size of the whole wrapped text, for the given line_height.
    /// can span multiple lines if there are multiple wrap boundaries.
    pub fn size(&self, line_height: Pixels) -> Size<Pixels> {
        let height = if self.inline_objects.is_some() {
            self.wrapped_rows(line_height)
                .last()
                .map_or(line_height, |row| row.y + row.height)
        } else {
            line_height * (self.wrap_boundaries.len() + 1)
        };
        Size {
            width: self.width(),
            height,
        }
    }

    /// The inline objects embedded in this layout, in source byte order.
    pub fn inline_objects(&self) -> &[InlineObject] {
        self.inline_objects.as_deref().unwrap_or(&[])
    }

    /// Computes the horizontal and vertical metrics of each wrapped row in this layout.
    pub fn wrapped_rows(&self, line_height: Pixels) -> SmallVec<[WrappedRowLayout; 2]> {
        let default_padding_top =
            (line_height - self.unwrapped_layout.ascent - self.unwrapped_layout.descent) / 2.;
        let default_baseline = default_padding_top + self.unwrapped_layout.ascent;
        let default_below = line_height - default_baseline;
        let inline_objects = self.inline_objects();

        let mut rows = SmallVec::with_capacity(self.wrap_boundaries.len() + 1);
        let mut row_start_index = 0;
        let mut row_start_x = Pixels::ZERO;
        let mut current_y = Pixels::ZERO;
        let mut object_cursor = 0;

        let row_ends = (0..self.wrap_boundaries.len())
            .map(|boundary_ix| self.row_start(boundary_ix))
            .chain([(self.len(), self.unwrapped_layout.width)]);

        for (row_end_index, row_end_x) in row_ends {
            let mut above = default_baseline;
            let mut below = default_below;

            if !inline_objects.is_empty() {
                while let Some(object) = inline_objects.get(object_cursor)
                    && object.range.start < row_start_index
                {
                    object_cursor += 1;
                }
                let mut scan = object_cursor;
                while let Some(object) = inline_objects.get(scan)
                    && object.range.start < row_end_index
                {
                    above = above.max(object.ascent);
                    below = below.max(object.descent);
                    scan += 1;
                }
                object_cursor = scan;
            }

            let height = above + below;
            rows.push(WrappedRowLayout {
                byte_range: row_start_index..row_end_index,
                unwrapped_x_range: row_start_x..row_end_x,
                y: current_y,
                height,
                baseline: above,
            });

            row_start_index = row_end_index;
            row_start_x = row_end_x;
            current_y += height;
        }

        rows
    }

    /// Resolves the painted bounds and baseline for the inline object at `object_index`.
    pub fn inline_object_placement(
        &self,
        object_index: usize,
        text: &str,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
    ) -> Option<InlineObjectPlacement> {
        let object = self.inline_objects().get(object_index)?;
        let rows = self.wrapped_rows(line_height);
        let (row_ix, row) = rows.iter().enumerate().find(|(_, row)| {
            object.range.start >= row.byte_range.start && object.range.start < row.byte_range.end
        })?;

        let row_end_x = match self.wrap_boundaries.get(row_ix) {
            Some(boundary) => self.unwrapped_layout.row_end_x(boundary, text),
            None => row.unwrapped_x_range.end,
        };
        let row_width = (row_end_x - row.unwrapped_x_range.start).max(px(0.));
        let effective_align_width = align_width
            .or(self.wrap_width)
            .unwrap_or(self.unwrapped_layout.width);
        let row_origin_x = match align {
            TextAlign::Left => origin.x,
            TextAlign::Center => (origin.x * 2.0 + effective_align_width - row_width) / 2.0,
            TextAlign::Right => origin.x + effective_align_width - row_width,
        };
        let x_in_row =
            self.unwrapped_layout.x_for_index(object.range.start) - row.unwrapped_x_range.start;
        let baseline_y = origin.y + row.y + row.baseline;
        let bounds = Bounds {
            origin: point(row_origin_x + x_in_row, baseline_y - object.ascent),
            size: size(object.width, object.ascent + object.descent),
        };
        Some(InlineObjectPlacement { bounds, baseline_y })
    }

    /// The ascent of a line in this layout
    pub fn ascent(&self) -> Pixels {
        self.unwrapped_layout.ascent
    }

    /// The descent of a line in this layout
    pub fn descent(&self) -> Pixels {
        self.unwrapped_layout.descent
    }

    /// The wrap boundaries in this layout
    pub fn wrap_boundaries(&self) -> &[WrapBoundary] {
        &self.wrap_boundaries
    }

    /// The font size of this layout
    pub fn font_size(&self) -> Pixels {
        self.unwrapped_layout.font_size
    }

    /// The runs in this layout, sans wrapping
    pub fn runs(&self) -> &[ShapedRun] {
        &self.unwrapped_layout.runs
    }

    /// The index corresponding to a given position in this layout for the given line height.
    ///
    /// See also [`Self::closest_index_for_position`].
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, false)
    }

    /// The closest index to a given position in this layout for the given line height.
    ///
    /// Closest means the character boundary closest to the given position.
    ///
    /// See also [`LineLayout::closest_index_for_x`].
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, true)
    }

    fn _index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
        closest: bool,
    ) -> Result<usize, usize> {
        let (
            wrapped_line_start_index,
            wrapped_line_start_x,
            wrapped_line_end_index,
            wrapped_line_end_x,
        ) = if self.inline_objects.is_some() {
            if position.y < Pixels::ZERO {
                return Err(0);
            }
            let rows = self.wrapped_rows(line_height);
            let Some(row) = rows.iter().find(|row| position.y < row.y + row.height) else {
                return Err(0);
            };
            (
                row.byte_range.start,
                row.unwrapped_x_range.start,
                row.byte_range.end,
                row.unwrapped_x_range.end,
            )
        } else {
            let wrapped_line_ix = (position.y / line_height) as usize;

            let wrapped_line_start_index;
            let wrapped_line_start_x;
            if wrapped_line_ix > 0 {
                if wrapped_line_ix > self.wrap_boundaries.len() {
                    return Err(0);
                }
                (wrapped_line_start_index, wrapped_line_start_x) =
                    self.row_start(wrapped_line_ix - 1);
            } else {
                wrapped_line_start_index = 0;
                wrapped_line_start_x = Pixels::ZERO;
            };

            let wrapped_line_end_index;
            let wrapped_line_end_x;
            if wrapped_line_ix < self.wrap_boundaries.len() {
                (wrapped_line_end_index, wrapped_line_end_x) = self.row_start(wrapped_line_ix);
            } else {
                wrapped_line_end_index = self.unwrapped_layout.len;
                wrapped_line_end_x = self.unwrapped_layout.width;
            };
            (
                wrapped_line_start_index,
                wrapped_line_start_x,
                wrapped_line_end_index,
                wrapped_line_end_x,
            )
        };

        let mut position_in_unwrapped_line = position;
        position_in_unwrapped_line.x += wrapped_line_start_x;
        if self.rows_reordered {
            // Past either edge is the character there, whichever way it is read.
            let within =
                position.x >= Pixels::ZERO && position_in_unwrapped_line.x < wrapped_line_end_x;
            let x = position_in_unwrapped_line
                .x
                .clamp(wrapped_line_start_x, wrapped_line_end_x - px(0.01));
            let index = if closest || !within {
                self.unwrapped_layout.closest_index_for_x(x)
            } else {
                self.unwrapped_layout.index_for_x(x).unwrap_or(0)
            };
            return if within { Ok(index) } else { Err(index) };
        }
        if position_in_unwrapped_line.x < wrapped_line_start_x {
            Err(wrapped_line_start_index)
        } else if position_in_unwrapped_line.x >= wrapped_line_end_x {
            Err(wrapped_line_end_index)
        } else {
            if closest {
                Ok(self
                    .unwrapped_layout
                    .closest_index_for_x(position_in_unwrapped_line.x))
            } else {
                // The shaper can place a trailing zero-width wrap boundary glyph slightly past
                // the line's width, so the row can extend past where `index_for_x` has glyphs.
                self.unwrapped_layout
                    .index_for_x(position_in_unwrapped_line.x)
                    .ok_or(wrapped_line_end_index)
            }
        }
    }

    /// Returns the pixel position for the given byte index.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        if self.inline_objects.is_some() {
            for row in self.wrapped_rows(line_height) {
                if index < row.byte_range.start {
                    break;
                } else if index > row.byte_range.end
                    || (self.rows_reordered && index == row.byte_range.end && index < self.len())
                {
                    continue;
                } else {
                    let x = self.unwrapped_layout.x_for_index(index) - row.unwrapped_x_range.start;
                    return Some(point(x, row.y));
                }
            }
            return None;
        }

        let mut line_start_ix = 0;
        let line_end_indices = (0..self.wrap_boundaries.len())
            .map(|boundary_ix| self.row_start(boundary_ix).0)
            .chain([self.len()])
            .enumerate();
        for (ix, line_end_ix) in line_end_indices {
            let line_y = ix as f32 * line_height;
            if index < line_start_ix {
                break;
            } else if index > line_end_ix
                // A row's end and the next one's start are two places in a reordered line.
                || (self.rows_reordered && index == line_end_ix && ix < self.wrap_boundaries.len())
            {
                line_start_ix = line_end_ix;
                continue;
            } else {
                let line_start_x = match ix.checked_sub(1) {
                    Some(boundary_ix) => self.row_start(boundary_ix).1,
                    None => Pixels::ZERO,
                };
                let x = self.unwrapped_layout.x_for_index(index) - line_start_x;
                return Some(point(x, line_y));
            }
        }

        None
    }
}

pub(crate) struct LineLayoutCache {
    state: RefCell<LineLayoutCacheState>,
    wrap_scratch: RefCell<WrapScratch>,
    platform_text_system: Arc<dyn PlatformTextSystem>,
    /// Advances when [`TextSystem::add_fonts`] successfully changes the font database.
    font_generation: Arc<AtomicUsize>,
    /// Records the generation represented by both frame caches.
    cached_font_generation: AtomicUsize,
}

#[derive(Default)]
struct WrapScratch {
    glyph_indices: FxHashSet<usize>,
    break_indices: Vec<usize>,
    break_text: String,
}

#[derive(Default)]
struct LineLayoutCacheState {
    previous_frame: FrameCache,
    current_frame: FrameCache,
}

#[derive(Default)]
struct FrameCache {
    lines: FxHashMap<Arc<CacheKey>, Arc<LineLayout>>,
    wrapped_lines: FxHashMap<Arc<CacheKey>, Arc<WrappedLineLayout>>,
    used_lines: Vec<Arc<CacheKey>>,
    used_wrapped_lines: Vec<Arc<CacheKey>>,
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct LineLayoutIndex {
    font_generation: usize,
    lines_index: usize,
    wrapped_lines_index: usize,
}

impl LineLayoutIndex {
    /// Where this index is once what follows `from` was copied to `to`.
    pub(crate) fn carried(&self, from: &Self, to: &Self) -> Self {
        Self {
            font_generation: self.font_generation,
            lines_index: self.lines_index - from.lines_index + to.lines_index,
            wrapped_lines_index: self.wrapped_lines_index - from.wrapped_lines_index
                + to.wrapped_lines_index,
        }
    }
}

impl LineLayoutCache {
    pub fn new(
        platform_text_system: Arc<dyn PlatformTextSystem>,
        font_generation: Arc<AtomicUsize>,
    ) -> Self {
        let cached_font_generation = font_generation.load(Ordering::Acquire);
        Self {
            state: RefCell::default(),
            wrap_scratch: RefCell::default(),
            platform_text_system,
            font_generation,
            cached_font_generation: AtomicUsize::new(cached_font_generation),
        }
    }

    pub fn layout_index(&self) -> LineLayoutIndex {
        let font_generation = self.clear_if_font_generation_changed();
        let state = self.state.borrow();
        let frame = &state.current_frame;
        LineLayoutIndex {
            font_generation,
            lines_index: frame.used_lines.len(),
            wrapped_lines_index: frame.used_wrapped_lines.len(),
        }
    }

    pub fn reuse_layouts(&self, range: Range<LineLayoutIndex>) {
        let font_generation = self.clear_if_font_generation_changed();
        if range.start.font_generation != font_generation
            || range.end.font_generation != font_generation
        {
            return;
        }
        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *state;

        for key in &previous_frame.used_lines[range.start.lines_index..range.end.lines_index] {
            if let Some((key, line)) = previous_frame.lines.remove_entry(key) {
                current_frame.lines.insert(key, line);
            }
            current_frame.used_lines.push(key.clone());
        }

        for key in &previous_frame.used_wrapped_lines
            [range.start.wrapped_lines_index..range.end.wrapped_lines_index]
        {
            if let Some((key, line)) = previous_frame.wrapped_lines.remove_entry(key) {
                current_frame.wrapped_lines.insert(key, line);
            }
            current_frame.used_wrapped_lines.push(key.clone());
        }
    }

    pub fn truncate_layouts(&self, index: LineLayoutIndex) {
        let font_generation = self.clear_if_font_generation_changed();
        if index.font_generation != font_generation {
            return;
        }
        let mut state = self.state.borrow_mut();
        let current_frame = &mut state.current_frame;
        current_frame.used_lines.truncate(index.lines_index);
        current_frame
            .used_wrapped_lines
            .truncate(index.wrapped_lines_index);
    }

    pub fn finish_frame(&self) {
        let _font_generation = self.clear_if_font_generation_changed();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *self.state.borrow_mut();
        std::mem::swap(previous_frame, current_frame);
        current_frame.lines.clear();
        current_frame.wrapped_lines.clear();
        current_frame.used_lines.clear();
        current_frame.used_wrapped_lines.clear();
    }

    pub fn layout_wrapped_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        wrap_width: Option<Pixels>,
        max_lines: Option<usize>,
        wrap_options: WrapOptions,
    ) -> Arc<WrappedLineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        self.layout_wrapped_line_with_inline_objects(
            text,
            font_size,
            runs,
            wrap_width,
            max_lines,
            &[],
            wrap_options,
        )
    }

    pub fn layout_wrapped_line_with_inline_objects<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        wrap_width: Option<Pixels>,
        max_lines: Option<usize>,
        inline_objects: &[InlineObject],
        wrap_options: WrapOptions,
    ) -> Arc<WrappedLineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            wrap_width,
            force_width: None,
            inline_objects,
            wrap_options,
        } as &dyn AsCacheKeyRef;

        let state = self.state.borrow();
        if let Some(layout) = state.current_frame.wrapped_lines.get(key) {
            return layout.clone();
        }
        drop(state);

        let mut state = self.state.borrow_mut();
        let previous_frame_entry = state.previous_frame.wrapped_lines.remove_entry(key);
        if let Some((key, layout)) = previous_frame_entry {
            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);
            layout
        } else {
            drop(state);
            let text = SharedString::from(text);
            let mut unwrapped_layout = if inline_objects.is_empty() {
                self.layout_line::<&SharedString>(&text, font_size, runs, None)
            } else {
                self.layout_line_with_inline_objects::<&SharedString>(
                    &text,
                    font_size,
                    runs,
                    inline_objects,
                )
            };
            if let Some(tab_size) = wrap_options.tab_size
                && text.contains('\t')
            {
                let mut layout = LineLayout::clone(&unwrapped_layout);
                apply_tab_size_to_layout(&mut layout, &text, tab_size, |font_id| {
                    self.space_width(font_id, font_size)
                });
                unwrapped_layout = Arc::new(layout);
            }
            let by_rows = wrap_width
                .filter(|width| unwrapped_layout.width > *width && unwrapped_layout.is_reordered())
                .and_then(|width| {
                    self.layout_rows(
                        &unwrapped_layout,
                        &text,
                        font_size,
                        runs,
                        width,
                        max_lines,
                        inline_objects,
                        wrap_options.word_break,
                    )
                });
            let rows_reordered = by_rows.is_some();
            let wrap_boundaries = match wrap_width {
                _ if let Some((by_rows, boundaries)) = by_rows => {
                    unwrapped_layout = Arc::new(by_rows);
                    boundaries
                }
                Some(wrap_width) => unwrapped_layout.wrap(
                    text.as_ref(),
                    wrap_width,
                    max_lines,
                    inline_objects,
                    wrap_options,
                    &mut self.wrap_scratch.borrow_mut(),
                ),
                None => SmallVec::new(),
            };
            let inline_objects_arc =
                (!inline_objects.is_empty()).then(|| Arc::<[InlineObject]>::from(inline_objects));
            let layout = Arc::new(WrappedLineLayout {
                unwrapped_layout,
                wrap_boundaries,
                wrap_width,
                inline_objects: inline_objects_arc.clone(),
                rows_reordered,
            });
            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                wrap_width,
                force_width: None,
                inline_objects: inline_objects_arc,
                wrap_options,
            });

            let mut state = self.state.borrow_mut();
            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);

            layout
        }
    }

    /// Lays out text that holds right to left letters over several rows. Its glyphs stand in the
    /// order they are read by eye, so cutting the one long line at a width would put its last words
    /// on its first row: the rows are cut in the text's own order, as UAX #9 has it (L1 to L2 after
    /// the lines are known), and each is shaped by itself, in the paragraph's direction. The layout
    /// answered has the rows one after another, as a cut line has. None when it takes one row, or
    /// holds a tab, whose stops are measured over the whole line.
    fn layout_rows(
        &self,
        line: &LineLayout,
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
        wrap_width: Pixels,
        max_lines: Option<usize>,
        inline_objects: &[InlineObject],
        word_break: WordBreak,
    ) -> Option<(LineLayout, SmallVec<[WrapBoundary; 1]>)> {
        if text.contains('\t') {
            return None;
        }
        let starts = line.row_starts(text, wrap_width, max_lines, inline_objects, word_break);
        if starts.len() < 2 {
            return None;
        }

        // The paragraph's direction, said again at each row: its own first letter may be the other's.
        let mark = if text
            .chars()
            .find(|c| c.is_alphabetic())
            .is_some_and(is_right_to_left)
        {
            "\u{200F}"
        } else {
            "\u{200E}"
        };
        let mut all = LineLayout {
            font_size: line.font_size,
            width: Pixels::ZERO,
            ascent: line.ascent,
            descent: line.descent,
            runs: Vec::with_capacity(line.runs.len() + starts.len()),
            len: line.len,
        };
        let mut boundaries = SmallVec::new();
        for (row_ix, &start) in starts.iter().enumerate() {
            let end = starts.get(row_ix + 1).copied().unwrap_or(text.len());
            // The space a row ends with hangs past its edge, which is its left one in Arabic.
            let row = match starts.get(row_ix + 1) {
                Some(_) => text[start..end].trim_end_matches(' '),
                None => &text[start..end],
            };
            // A word cut in two keeps its letters joined at the cut, as it was measured.
            let before = if row_ix > 0 && is_joined_at(text, start) {
                JOINER
            } else {
                ""
            };
            let after = if is_joined_at(text, start + row.len()) { JOINER } else { "" };
            let row_text = format!("{mark}{before}{row}{after}");
            let lead = mark.len() + before.len();
            let shift = |index: usize| index + lead - start;
            let mut row_runs: SmallVec<[FontRun; 4]> = SmallVec::new();
            let mut run_start = 0;
            for run in runs {
                let run_end = run_start + run.len;
                let len = run_end
                    .min(start + row.len())
                    .saturating_sub(run_start.max(start));
                run_start = run_end;
                if len > 0 {
                    row_runs.push(FontRun { len, ..run.clone() });
                }
            }
            row_runs.first_mut()?.len += lead;
            row_runs.last_mut()?.len += after.len();
            let row_objects: SmallVec<[InlineObject; 1]> = inline_objects
                .iter()
                .filter(|object| object.range.start >= start && object.range.end <= end)
                .map(|object| InlineObject {
                    range: shift(object.range.start)..shift(object.range.end),
                    ..object.clone()
                })
                .collect();
            let shaped = self.layout_line_with_inline_objects::<&str>(
                &row_text,
                font_size,
                &row_runs,
                &row_objects,
            );
            let first_run = all.runs.len();
            for run in &shaped.runs {
                let glyphs: Vec<_> = run
                    .glyphs
                    .iter()
                    .filter(|glyph| (lead..lead + row.len()).contains(&glyph.index))
                    .map(|glyph| ShapedGlyph {
                        position: point(glyph.position.x + all.width, glyph.position.y),
                        index: glyph.index - lead + start,
                        ..glyph.clone()
                    })
                    .collect();
                if !glyphs.is_empty() {
                    all.runs.push(ShapedRun {
                        font_id: run.font_id,
                        glyphs,
                        font_size: run.font_size,
                    });
                }
            }
            if all.runs.len() == first_run {
                return None;
            }
            if row_ix > 0 {
                boundaries.push(WrapBoundary {
                    run_ix: first_run,
                    glyph_ix: 0,
                });
            }
            all.width += shaped.width;
        }
        Some((all, boundaries))
    }

    pub fn layout_line_with_inline_objects<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        inline_objects: &[InlineObject],
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        self.layout_line_internal(text, font_size, runs, None, inline_objects)
    }

    pub fn layout_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        self.layout_line_internal(text, font_size, runs, force_width, &[])
    }

    fn layout_line_internal<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
        inline_objects: &[InlineObject],
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            wrap_width: None,
            force_width,
            inline_objects,
            wrap_options: WrapOptions::default(),
        } as &dyn AsCacheKeyRef;

        let state = self.state.borrow();
        if let Some(layout) = state.current_frame.lines.get(key) {
            return layout.clone();
        }
        drop(state);

        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *state;
        if let Some((key, layout)) = previous_frame.lines.remove_entry(key) {
            current_frame.lines.insert(key.clone(), layout.clone());
            current_frame.used_lines.push(key);
            layout
        } else {
            let text = SharedString::from(text);
            let inline_objects_arc =
                (!inline_objects.is_empty()).then(|| Arc::<[InlineObject]>::from(inline_objects));
            let mut layout = if inline_objects.is_empty() {
                self.platform_text_system
                    .layout_line(&text, font_size, runs)
            } else {
                shape_line_replacing_inline_objects(
                    &*self.platform_text_system,
                    &text,
                    font_size,
                    runs,
                    inline_objects,
                )
            };

            apply_font_sizes_to_layout(&mut layout, runs);
            apply_letter_spacing_to_layout(&mut layout, runs);

            if let Some(force_width) = force_width {
                apply_force_width_to_layout(&mut layout, force_width);
            }

            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                wrap_width: None,
                force_width,
                inline_objects: inline_objects_arc,
                wrap_options: WrapOptions::default(),
            });
            let layout = Arc::new(layout);
            current_frame.lines.insert(key.clone(), layout.clone());
            current_frame.used_lines.push(key);
            layout
        }
    }

    fn space_width(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        let Some(glyph_id) = self.platform_text_system.glyph_for_char(font_id, ' ') else {
            return px(0.);
        };
        let Ok(advance) = self.platform_text_system.advance(font_id, glyph_id) else {
            return px(0.);
        };
        let units_per_em = self.platform_text_system.font_metrics(font_id).units_per_em;
        font_size * advance.width / units_per_em as f32
    }

    fn clear_if_font_generation_changed(&self) -> usize {
        let font_generation = self.font_generation.load(Ordering::Acquire);
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        let mut state = self.state.borrow_mut();
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        *state = LineLayoutCacheState::default();
        self.cached_font_generation
            .store(font_generation, Ordering::Release);
        font_generation
    }
}

// The platform shapers set a run at its own size, but may join its glyphs with those of a
// neighbour in the same font, and say nothing of the size. Each shaped run is split where the
// size changes and told its own, so every text system gets it the same way.
fn apply_font_sizes_to_layout(layout: &mut LineLayout, runs: &[FontRun]) {
    if runs.iter().all(|run| run.font_size.is_none()) {
        return;
    }

    let mut shaped = Vec::with_capacity(layout.runs.len() + runs.len());
    for run in layout.runs.drain(..) {
        let font_id = run.font_id;
        let mut split: Option<ShapedRun> = None;
        for glyph in run.glyphs {
            let font_size = font_size_at(runs, glyph.index);
            match &mut split {
                Some(split) if split.font_size == font_size => split.glyphs.push(glyph),
                _ => shaped.extend(split.replace(ShapedRun {
                    font_id,
                    glyphs: vec![glyph],
                    font_size,
                })),
            }
        }
        shaped.extend(split);
    }
    layout.runs = shaped;
}

/// The size `runs` give the character at a byte index, or none where it has the line's.
pub fn font_size_at(runs: &[FontRun], index: usize) -> Option<Pixels> {
    let mut end = 0;
    runs.iter()
        .find(|run| {
            end += run.len;
            index < end
        })
        .and_then(|run| run.font_size)
}

// Letter spacing adds its space after each character, as CSS `letter-spacing` does,
// trailing space included. Glyphs that share a text index (a ligature's parts,
// a cluster's marks) are one character and move together. The platform shapers
// never see the spacing, so every text system gets it the same way.
fn apply_letter_spacing_to_layout(layout: &mut LineLayout, runs: &[FontRun]) {
    if runs.iter().all(|run| run.letter_spacing.is_none()) {
        return;
    }

    let mut run_ends = Vec::with_capacity(runs.len());
    let mut end = 0;
    for run in runs {
        end += run.len;
        run_ends.push((end, run.letter_spacing.unwrap_or_default()));
    }
    let spacing_at = |index: usize| {
        run_ends
            .iter()
            .find(|(end, _)| index < *end)
            .map_or(px(0.), |(_, spacing)| *spacing)
    };

    let mut offset = px(0.);
    let mut previous: Option<usize> = None;
    for run in layout.runs.iter_mut() {
        for glyph in run.glyphs.iter_mut() {
            if let Some(previous) = previous
                && previous != glyph.index
            {
                offset += spacing_at(previous);
            }
            glyph.position.x += offset;
            previous = Some(glyph.index);
        }
    }
    if let Some(previous) = previous {
        offset += spacing_at(previous);
    }
    layout.width += offset;
}

// A tab advances to the next tab stop, a multiple of `tab_size` spaces of its run's font
// from the line's start, as CSS `tab-size` does; a stop nearer than half a space is passed
// for the one after it. The glyphs after the tab move by the change in its advance. A shaper
// that gives a tab no glyph leaves it as shaped.
fn apply_tab_size_to_layout(
    layout: &mut LineLayout,
    text: &str,
    tab_size: u32,
    space_width: impl Fn(FontId) -> Pixels,
) {
    let mut next_xs = Vec::new();
    let glyphs: Vec<_> = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(move |glyph| (run.font_id, glyph)))
        .collect();
    for (ix, (_, glyph)) in glyphs.iter().enumerate() {
        let next_x = glyphs[ix + 1..]
            .iter()
            .find(|(_, next)| next.index != glyph.index)
            .map_or(layout.width, |(_, next)| next.position.x);
        next_xs.push(next_x);
    }

    let mut offset = px(0.);
    let mut glyph_ix = 0;
    let mut previous: Option<usize> = None;
    for run in layout.runs.iter_mut() {
        for glyph in run.glyphs.iter_mut() {
            let shaped_x = glyph.position.x;
            glyph.position.x += offset;
            let first_of_its_index = previous != Some(glyph.index);
            previous = Some(glyph.index);
            if first_of_its_index && text.as_bytes().get(glyph.index) == Some(&b'\t') {
                let space = space_width(run.font_id);
                let stop = space * tab_size as f32;
                let x = glyph.position.x;
                let advance = if stop > px(0.) {
                    let mut next_stop = stop * ((x / stop).floor() + 1.);
                    if next_stop - x < space / 2. {
                        next_stop += stop;
                    }
                    next_stop - x
                } else {
                    px(0.)
                };
                offset += advance - (next_xs[glyph_ix] - shaped_x);
            }
            glyph_ix += 1;
        }
    }
    layout.width += offset;
}

// Combining marks (e.g. Thai vowel signs, Arabic diacritics) are shaped by
// HarfBuzz at the same x position as their base character. The force-width
// loop must not advance the cell counter for these zero-advance glyphs,
// otherwise they get displaced into the next cell. We detect them by checking
// whether shaped x has advanced by at least half a cell beyond the last base.
fn apply_force_width_to_layout(layout: &mut LineLayout, force_width: Pixels) {
    let mut glyph_pos: usize = 0;
    // NEG_INFINITY ensures the first glyph is always classified as a base.
    let mut last_base_shaped_x = px(f32::NEG_INFINITY);
    let mut last_base_actual_x = px(0.);

    for run in layout.runs.iter_mut() {
        for glyph in run.glyphs.iter_mut() {
            let shaped_x = glyph.position.x;

            if shaped_x > last_base_shaped_x + force_width * 0.5 {
                let forced_x = glyph_pos * force_width;
                if (shaped_x - forced_x).abs() > px(1.) {
                    glyph.position.x = forced_x;
                }
                last_base_shaped_x = shaped_x;
                last_base_actual_x = glyph.position.x;
                glyph_pos += 1;
            } else {
                glyph.position.x = last_base_actual_x + (shaped_x - last_base_shaped_x);
            }
        }
    }
}

/// A run of text with a single font.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[expect(missing_docs)]
pub struct FontRun {
    pub len: usize,
    pub font_id: FontId,
    /// Extra space added after each character of the run, applied after shaping.
    pub letter_spacing: Option<Pixels>,
    /// The size of the run's letters, where it is not the line's.
    pub font_size: Option<Pixels>,
}

trait AsCacheKeyRef {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_>;
}

#[derive(Clone, Debug, Eq)]
struct CacheKey {
    text: SharedString,
    font_size: Pixels,
    runs: SmallVec<[FontRun; 1]>,
    wrap_width: Option<Pixels>,
    force_width: Option<Pixels>,
    inline_objects: Option<Arc<[InlineObject]>>,
    wrap_options: WrapOptions,
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct CacheKeyRef<'a> {
    text: &'a str,
    font_size: Pixels,
    runs: &'a [FontRun],
    wrap_width: Option<Pixels>,
    force_width: Option<Pixels>,
    inline_objects: &'a [InlineObject],
    wrap_options: WrapOptions,
}

impl Hash for CacheKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text.hash(state);
        self.font_size.hash(state);
        self.runs.hash(state);
        self.wrap_width.hash(state);
        self.force_width.hash(state);
        if !self.inline_objects.is_empty() {
            self.inline_objects.hash(state);
        }
        self.wrap_options.hash(state);
    }
}

impl PartialEq for dyn AsCacheKeyRef + '_ {
    fn eq(&self, other: &dyn AsCacheKeyRef) -> bool {
        self.as_cache_key_ref() == other.as_cache_key_ref()
    }
}

impl Eq for dyn AsCacheKeyRef + '_ {}

impl Hash for dyn AsCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state)
    }
}

impl AsCacheKeyRef for CacheKey {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        CacheKeyRef {
            text: &self.text,
            font_size: self.font_size,
            runs: self.runs.as_slice(),
            wrap_width: self.wrap_width,
            force_width: self.force_width,
            inline_objects: self.inline_objects.as_deref().unwrap_or(&[]),
            wrap_options: self.wrap_options,
        }
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.as_cache_key_ref().eq(&other.as_cache_key_ref())
    }
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state);
    }
}

impl<'a> Borrow<dyn AsCacheKeyRef + 'a> for Arc<CacheKey> {
    fn borrow(&self) -> &(dyn AsCacheKeyRef + 'a) {
        self.as_ref() as &dyn AsCacheKeyRef
    }
}

impl AsCacheKeyRef for CacheKeyRef<'_> {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        *self
    }
}

fn orig_to_shaping_offset(orig_index: usize, inline_objects: &[InlineObject]) -> usize {
    let mut removed_bytes = 0;
    for object in inline_objects {
        if orig_index <= object.range.start {
            break;
        }
        if orig_index < object.range.end {
            return (object.range.start - removed_bytes) + 1;
        }
        removed_bytes += object.range.len() - 1;
    }
    orig_index - removed_bytes
}

fn shaping_to_orig_offset(shaping_index: usize, inline_objects: &[InlineObject]) -> usize {
    let mut added_bytes = 0;
    for object in inline_objects {
        let object_shaping_index = object.range.start - added_bytes;
        if shaping_index <= object_shaping_index {
            return shaping_index + added_bytes;
        }
        added_bytes += object.range.len() - 1;
    }
    shaping_index + added_bytes
}

fn shape_line_replacing_inline_objects(
    platform_text_system: &dyn PlatformTextSystem,
    text: &str,
    font_size: Pixels,
    runs: &[FontRun],
    inline_objects: &[InlineObject],
) -> LineLayout {
    let mut shaping_text = String::with_capacity(text.len());
    let mut replacement_slots: SmallVec<[(usize, usize, Pixels); 4]> =
        SmallVec::with_capacity(inline_objects.len());
    let mut cursor = 0;
    for object in inline_objects {
        debug_assert!(object.range.start >= cursor);
        debug_assert!(object.range.start < object.range.end);
        debug_assert!(object.range.end <= text.len());
        debug_assert!(text.is_char_boundary(object.range.start));
        debug_assert!(text.is_char_boundary(object.range.end));

        shaping_text.push_str(&text[cursor..object.range.start]);
        let shaping_index = shaping_text.len();
        // Substitute an ASCII 'H' rather than U+FFFC during platform shaping so shapers never
        // trigger missing-glyph reporting, system fallback font scans, ligatures, or diagonal
        // kerning pairs with neighboring punctuation.
        shaping_text.push('H');
        replacement_slots.push((shaping_index, object.range.start, object.width));
        cursor = object.range.end;
    }
    shaping_text.push_str(&text[cursor..]);

    let mut shaping_runs: SmallVec<[FontRun; 4]> = SmallVec::with_capacity(runs.len());
    let mut orig_offset = 0;
    for run in runs {
        let orig_end = orig_offset + run.len;
        let shaping_start = orig_to_shaping_offset(orig_offset, inline_objects);
        let shaping_end = orig_to_shaping_offset(orig_end, inline_objects);
        if shaping_end > shaping_start {
            shaping_runs.push(FontRun {
                len: shaping_end - shaping_start,
                font_id: run.font_id,
                letter_spacing: run.letter_spacing,
                font_size: run.font_size,
            });
        }
        orig_offset = orig_end;
    }

    let mut layout = platform_text_system.layout_line(&shaping_text, font_size, &shaping_runs);
    let old_layout_width = layout.width;
    let mut x_shift = Pixels::ZERO;
    let mut applied_slots = SmallVec::<[bool; 4]>::from_elem(false, replacement_slots.len());

    for run_ix in 0..layout.runs.len() {
        for glyph_ix in 0..layout.runs[run_ix].glyphs.len() {
            let shaped_x = layout.runs[run_ix].glyphs[glyph_ix].position.x;
            let next_shaped_x = layout.runs[run_ix]
                .glyphs
                .get(glyph_ix + 1)
                .map(|glyph| glyph.position.x)
                .or_else(|| {
                    layout.runs[run_ix + 1..]
                        .iter()
                        .find_map(|run| run.glyphs.first().map(|glyph| glyph.position.x))
                })
                .unwrap_or(old_layout_width);

            let glyph = &mut layout.runs[run_ix].glyphs[glyph_ix];
            glyph.position.x = shaped_x + x_shift;

            if let Ok(slot_ix) = replacement_slots
                .binary_search_by_key(&glyph.index, |&(shaping_ix, _, _)| shaping_ix)
            {
                let (_, orig_start, target_width) = replacement_slots[slot_ix];
                let shaped_advance = (next_shaped_x - shaped_x).max(Pixels::ZERO);
                glyph.position.y = Pixels::ZERO;
                glyph.index = orig_start;
                glyph.is_replaced = true;
                if !applied_slots[slot_ix] {
                    applied_slots[slot_ix] = true;
                    x_shift += target_width - shaped_advance;
                } else {
                    x_shift -= shaped_advance;
                }
            } else {
                glyph.index = shaping_to_orig_offset(glyph.index, inline_objects);
            }
        }
    }

    layout.width = (old_layout_width + x_shift).max(Pixels::ZERO);
    layout.len = text.len();
    layout
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GlyphId, NoopTextSystem, TextRun, TextSystem, WindowTextSystem, font};

    #[test]
    fn shape_line_shares_its_text_with_the_layout_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        // Long enough to be stored on the heap rather than inline.
        let text = SharedString::from("let value = compute_something(argument_one, argument_two);");
        let runs = [TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        }];

        text_system.shape_line(text.clone(), px(14.), &runs, None);
        let state = text_system.line_layout_cache.state.borrow();
        let (key, _) = state.current_frame.lines.iter().next().unwrap();
        assert_eq!(key.text.as_ptr(), text.as_ptr());
    }

    fn glyph_at(x: f32, index: usize) -> ShapedGlyph {
        ShapedGlyph {
            id: GlyphId(0),
            position: point(px(x), px(0.)),
            index,
            is_emoji: false,
            is_replaced: false,
        }
    }

    fn make_layout(glyphs: Vec<ShapedGlyph>) -> LineLayout {
        LineLayout {
            font_size: px(16.),
            width: px(100.),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs,
                font_size: None,
            }],
            len: 0,
        }
    }

    fn glyph_x_positions(layout: &LineLayout) -> Vec<f32> {
        layout.runs[0]
            .glyphs
            .iter()
            .map(|g| f32::from(g.position.x))
            .collect()
    }

    #[test]
    fn test_wrap_preserves_shaped_clusters() {
        let mut layout = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(5., 0),
            glyph_at(10., 3),
            glyph_at(15., 3),
        ]);
        layout.width = px(20.);
        layout.len = "你好".len();
        assert_eq!(
            layout
                .compute_wrap_boundaries("你好", px(15.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );

        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 0)]);
        layout.width = px(20.);
        layout.len = 1;
        assert!(
            layout
                .compute_wrap_boundaries("a", px(10.), None, &mut WrapScratch::default())
                .is_empty()
        );
    }

    #[test]
    fn a_letter_read_right_to_left_keeps_its_place_with_marks_over_it() {
        // Three letters of 10 px each, the first two of the text with a mark over their middle.
        for glyphs in [
            [(0., 8), (15., 4), (10., 4), (25., 0), (20., 0)],
            [(0., 8), (10., 4), (15., 4), (20., 0), (25., 0)],
        ] {
            let mut layout = make_layout(glyphs.map(|(x, index)| glyph_at(x, index)).to_vec());
            layout.width = px(30.);
            layout.len = 12;
            for (index, x) in [(0, 30.), (4, 20.), (8, 10.), (12, 0.)] {
                assert_eq!(layout.x_for_index(index), px(x), "{index}");
            }
            for (x, index) in [(29., 0), (21., 4), (16., 4), (11., 8), (1., 12)] {
                assert_eq!(layout.closest_index_for_x(px(x)), index, "{x}");
            }
        }
    }

    #[test]
    fn test_wrap_right_to_left_text() {
        for (text, indices, expected_boundaries) in [
            ("אבג דהו", vec![11, 9, 7, 6, 4, 2, 0], vec![4]),
            ("a אבג b", vec![0, 1, 6, 4, 2, 8, 9], vec![2, 6]),
        ] {
            let mut layout = make_layout(
                indices
                    .iter()
                    .enumerate()
                    .map(|(position, index)| glyph_at(position as f32 * 10., *index))
                    .collect(),
            );
            layout.width = px(indices.len() as f32 * 10.);
            layout.len = text.len();
            assert_eq!(
                layout.compute_wrap_boundaries(text, px(40.), None, &mut WrapScratch::default()),
                expected_boundaries
                    .into_iter()
                    .map(|glyph_ix| WrapBoundary {
                        run_ix: 0,
                        glyph_ix
                    })
                    .collect::<SmallVec<[WrapBoundary; 1]>>(),
                "{text:?}",
            );
        }
    }

    #[test]
    fn test_wrap_ignores_breaks_inside_shaped_clusters() {
        let text = "x a-bcde";
        let mut layout = make_layout(
            [0, 1, 2, 5, 6, 7]
                .into_iter()
                .map(|index| glyph_at(index as f32 * 10., index))
                .collect(),
        );
        layout.width = px(80.);
        layout.len = text.len();
        assert_eq!(
            layout
                .compute_wrap_boundaries(text, px(60.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );
    }

    #[test]
    fn test_a_row_ends_at_its_last_word() {
        // The two spaces are one in each run; the row wraps before the "c".
        let mut layout = make_layout((0..4).map(|i| glyph_at(i as f32 * 10., i)).collect());
        layout.runs[0].glyphs.truncate(3);
        let mut second = layout.runs[0].clone();
        second.glyphs = vec![glyph_at(30., 3), glyph_at(40., 4)];
        layout.runs.push(second);
        layout.width = px(50.);
        let boundary = WrapBoundary {
            run_ix: 1,
            glyph_ix: 1,
        };
        assert_eq!(layout.row_end_x(&boundary, "ab  c"), px(20.));
        // Broken within a word, it ends where the next row begins.
        assert_eq!(layout.row_end_x(&boundary, "abcde"), px(40.));
    }

    #[test]
    fn test_a_space_past_the_edge_hangs() {
        let text = "ab cd ef";
        let mut layout = make_layout((0..8).map(|i| glyph_at(i as f32 * 10., i)).collect());
        layout.width = px(80.);
        layout.len = text.len();
        // "ab cd" is as wide as the line; the space after it is past the edge.
        assert_eq!(
            layout
                .compute_wrap_boundaries(text, px(50.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 6
            }],
        );
    }

    #[test]
    fn test_force_width_latin_unchanged() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(8., 1), glyph_at(16., 2)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_marks_not_advanced() {
        let cell_width = px(8.);
        // Simulates Thai "กี" — base consonant at x=0, combining vowel also at x=0
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // ี (combining mark, same x)
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0.]);
    }

    #[test]
    fn test_force_width_base_after_combining_mark() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(0., 3), glyph_at(8., 6)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 8.]);
    }

    #[test]
    fn test_force_width_multiple_combining_marks() {
        let cell_width = px(8.);
        // Simulates "ก้" — base + vowel + tone mark (two combining marks stacked)
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // vowel (combining)
            glyph_at(0., 6), // tone mark (combining)
            glyph_at(8., 9), // next base
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 0., 8.]);
    }

    #[test]
    fn test_force_width_corrects_drifted_base_positions() {
        let cell_width = px(8.);
        // Font metrics don't perfectly match cell grid — glyphs drift >1px from cell boundary
        let mut layout = make_layout(vec![
            glyph_at(0.5, 0),  // within 1px tolerance, kept as-is
            glyph_at(10.2, 1), // >1px off from 8.0, corrected
            glyph_at(19.8, 2), // >1px off from 16.0, corrected
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_mark_after_within_tolerance_base() {
        let cell_width = px(8.);
        // Base glyph is within 1px of grid so it keeps its shaped position.
        // The combining mark must align to the base's actual position, not the grid slot.
        let mut layout = make_layout(vec![glyph_at(0.5, 0), glyph_at(0.5, 3)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 0.5]);
    }

    #[test]
    fn test_inline_object_shaping_and_x_mapping() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        // "a\u{fffc}bc\u{fffc}d":
        // 'a' at 0..1 (advance 6px at font_size 10px in NoopTextSystem)
        // '\u{fffc}' at 1..4 (replaced with width 40px)
        // 'b' at 4..5 (advance 6px)
        // 'c' at 5..6 (advance 6px)
        // '\u{fffc}' at 6..9 (replaced with width 25px)
        // 'd' at 9..10 (advance 6px)
        let text = SharedString::from("a\u{fffc}bc\u{fffc}d");
        let runs = [TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        }];
        let inline_objects = [
            InlineObject {
                range: 1..4,
                width: px(40.),
                ascent: px(18.),
                descent: px(6.),
            },
            InlineObject {
                range: 6..9,
                width: px(25.),
                ascent: px(10.),
                descent: px(2.),
            },
        ];

        let shaped = text_system.shape_line_with_inline_objects(
            text.clone(),
            px(10.),
            &runs,
            &inline_objects,
        );

        {
            let state = text_system.line_layout_cache.state.borrow();
            assert_eq!(state.current_frame.lines.len(), 1);
        }
        let plain_shaped = text_system.shape_line(text.clone(), px(10.), &runs, None);
        assert_ne!(shaped.width, plain_shaped.width);
        {
            let state = text_system.line_layout_cache.state.borrow();
            assert_eq!(state.current_frame.lines.len(), 2);
        }

        assert_eq!(shaped.len, text.len());
        assert_eq!(shaped.width, px(89.));
        let glyphs = &shaped.runs[0].glyphs;
        assert_eq!(glyphs.len(), 6);
        assert_eq!(
            glyphs
                .iter()
                .map(|glyph| (glyph.index, f32::from(glyph.position.x), glyph.is_replaced))
                .collect::<Vec<_>>(),
            vec![
                (0, 0., false),
                (1, 6., true),
                (4, 46., false),
                (5, 52., false),
                (6, 58., true),
                (9, 83., false),
            ],
        );

        assert_eq!(shaped.x_for_index(0), px(0.));
        assert_eq!(shaped.x_for_index(1), px(6.));
        assert_eq!(shaped.x_for_index(4), px(46.));
        assert_eq!(shaped.x_for_index(6), px(58.));
        assert_eq!(shaped.x_for_index(9), px(83.));
        assert_eq!(shaped.x_for_index(10), px(89.));

        assert_eq!(shaped.index_for_x(px(20.)), Some(1));
        assert_eq!(shaped.closest_index_for_x(px(25.)), 1);
        assert_eq!(shaped.closest_index_for_x(px(27.)), 4);
    }

    #[test]
    fn test_wrap_keeps_inline_objects_attached_to_adjacent_punctuation_and_words() {
        // Each ASCII char is 6px wide at 10px in NoopTextSystem.
        // "See " = 24px, "\u{fffc}" = 30px, "," = 6px -> "See \u{fffc}," = 60px.
        // With wrap_width = 56px, "," would overflow if broken after '\u{fffc}',
        // so UAX #14 must wrap BEFORE "\u{fffc}," at byte 4.
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let text = SharedString::from("See \u{fffc}, and \u{fffc}th");
        let runs = [TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        }];
        let first_start = "See ".len();
        let first_end = first_start + '\u{fffc}'.len_utf8();
        let second_start = "See \u{fffc}, and ".len();
        let second_end = second_start + '\u{fffc}'.len_utf8();
        let inline_objects = [
            InlineObject {
                range: first_start..first_end,
                width: px(30.),
                ascent: px(12.),
                descent: px(4.),
            },
            InlineObject {
                range: second_start..second_end,
                width: px(30.),
                ascent: px(12.),
                descent: px(4.),
            },
        ];

        let wrapped = text_system
            .shape_text_with_inline_objects(
                text,
                px(10.),
                &runs,
                Some(px(56.)),
                None,
                &inline_objects,
            )
            .unwrap();
        assert_eq!(wrapped.len(), 1);
        let boundary_indices: Vec<usize> = wrapped[0]
            .wrap_boundaries
            .iter()
            .map(|boundary| {
                wrapped[0].unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
            })
            .collect();
        assert_eq!(
            boundary_indices,
            vec![first_start, "See \u{fffc}, ".len(), second_start]
        );
    }

    #[test]
    fn test_wrapped_rows_and_inline_object_placement() {
        // Row 0: "ab " (bytes 0..3, x 0..30), plain text -> height 20px, baseline 14px
        // Row 1: "c\u{fffc}d" (bytes 3..8, x 30..90), object at 4..7 (width 40, ascent 24, descent 11)
        //        -> above = max(14, 24) = 24, below = max(6, 11) = 11, height = 35px
        let unwrapped_layout = Arc::new(LineLayout {
            font_size: px(16.),
            width: px(90.),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: vec![
                    glyph_at(0., 0),
                    glyph_at(10., 1),
                    glyph_at(20., 2),
                    glyph_at(30., 3),
                    ShapedGlyph {
                        id: GlyphId(0),
                        position: point(px(40.), px(0.)),
                        index: 4,
                        is_emoji: false,
                        is_replaced: true,
                    },
                    glyph_at(80., 7),
                ],
                font_size: None,
            }],
            len: 8,
        });
        let inline_objects: Arc<[InlineObject]> = Arc::from([InlineObject {
            range: 4..7,
            width: px(40.),
            ascent: px(24.),
            descent: px(11.),
        }]);
        let wrapped = WrappedLineLayout {
            unwrapped_layout,
            wrap_boundaries: SmallVec::from_slice(&[WrapBoundary {
                run_ix: 0,
                glyph_ix: 3,
            }]),
            wrap_width: Some(px(100.)),
            inline_objects: Some(inline_objects),
            rows_reordered: false,
        };

        let line_height = px(20.);
        let rows = wrapped.wrapped_rows(line_height);
        assert_eq!(
            rows.as_slice(),
            &[
                WrappedRowLayout {
                    byte_range: 0..3,
                    unwrapped_x_range: px(0.)..px(30.),
                    y: px(0.),
                    height: px(20.),
                    baseline: px(14.),
                },
                WrappedRowLayout {
                    byte_range: 3..8,
                    unwrapped_x_range: px(30.)..px(90.),
                    y: px(20.),
                    height: px(35.),
                    baseline: px(24.),
                },
            ],
        );
        assert_eq!(wrapped.size(line_height), size(px(90.), px(55.)));
        assert_eq!(
            wrapped.position_for_index(1, line_height),
            Some(point(px(10.), px(0.)))
        );
        assert_eq!(
            wrapped.position_for_index(4, line_height),
            Some(point(px(10.), px(20.)))
        );
        assert_eq!(
            wrapped.position_for_index(7, line_height),
            Some(point(px(50.), px(20.)))
        );
        assert_eq!(
            wrapped.index_for_position(point(px(12.), px(10.)), line_height),
            Ok(1)
        );
        assert_eq!(
            wrapped.index_for_position(point(px(25.), px(45.)), line_height),
            Ok(4)
        );
        assert_eq!(
            wrapped.index_for_position(point(px(52.), px(45.)), line_height),
            Ok(7)
        );

        let origin = point(px(10.), px(5.));
        assert_eq!(
            wrapped.inline_object_placement(
                0,
                "ab c\u{fffc}d",
                origin,
                line_height,
                crate::TextAlign::Left,
                Some(px(100.))
            ),
            Some(InlineObjectPlacement {
                bounds: Bounds {
                    origin: point(px(20.), px(25.)),
                    size: size(px(40.), px(35.)),
                },
                baseline_y: px(49.),
            }),
        );
        assert_eq!(
            wrapped.inline_object_placement(
                0,
                "ab c\u{fffc}d",
                origin,
                line_height,
                crate::TextAlign::Center,
                Some(px(100.))
            ),
            Some(InlineObjectPlacement {
                bounds: Bounds {
                    origin: point(px(40.), px(25.)),
                    size: size(px(40.), px(35.)),
                },
                baseline_y: px(49.),
            }),
        );
        assert_eq!(
            wrapped.inline_object_placement(
                0,
                "ab c\u{fffc}d",
                origin,
                line_height,
                crate::TextAlign::Right,
                Some(px(100.))
            ),
            Some(InlineObjectPlacement {
                bounds: Bounds {
                    origin: point(px(60.), px(25.)),
                    size: size(px(40.), px(35.)),
                },
                baseline_y: px(49.),
            }),
        );
    }

    #[test]
    fn test_font_sizes_split_a_shaped_run_where_the_size_changes() {
        let mut layout =
            crate::PlatformTextSystem::layout_line(&NoopTextSystem::new(), "abcd", px(10.), &[]);
        let run = |len, font_size| FontRun {
            len,
            font_id: FontId(0),
            letter_spacing: None,
            font_size,
        };

        apply_font_sizes_to_layout(
            &mut layout,
            &[run(1, None), run(2, Some(px(8.))), run(1, None)],
        );

        let runs: Vec<_> = layout
            .runs
            .iter()
            .map(|run| (run.font_size, run.glyphs.len()))
            .collect();
        assert_eq!(runs, vec![(None, 1), (Some(px(8.)), 2), (None, 1)]);
    }

    #[test]
    fn letter_spacing_follows_each_character_and_moves_a_cluster_together() {
        // "ab" then "é" as two glyphs sharing index 2, the second run spaced wider.
        let mut layout = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(10., 1),
            glyph_at(20., 2),
            glyph_at(20., 2),
        ]);
        layout.width = px(30.);
        let runs = [
            FontRun {
                len: 2,
                font_id: FontId(0),
                letter_spacing: Some(px(2.)),
                font_size: None,
            },
            FontRun {
                len: 3,
                font_id: FontId(0),
                letter_spacing: Some(px(5.)),
                font_size: None,
            },
        ];

        apply_letter_spacing_to_layout(&mut layout, &runs);

        assert_eq!(glyph_x_positions(&layout), vec![0., 12., 24., 24.]);
        // 2 + 2 after "a" and "b", 5 after the cluster.
        assert_eq!(layout.width, px(39.));
    }

    #[test]
    fn letter_spacing_none_leaves_the_layout_as_shaped() {
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 1)]);
        layout.width = px(20.);
        let runs = [FontRun {
            len: 2,
            font_id: FontId(0),
            letter_spacing: None,
            font_size: None,
        }];

        apply_letter_spacing_to_layout(&mut layout, &runs);

        assert_eq!(glyph_x_positions(&layout), vec![0., 10.]);
        assert_eq!(layout.width, px(20.));
    }

    #[test]
    fn letter_spacing_widens_a_shaped_line_and_keys_the_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let text = SharedString::from("abcd");
        let run = TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        };
        let spaced = TextRun {
            letter_spacing: Some(px(3.)),
            ..run.clone()
        };

        let plain = text_system.shape_line(text.clone(), px(14.), &[run], None);
        let wide = text_system.shape_line(text.clone(), px(14.), &[spaced], None);

        assert_eq!(wide.width, plain.width + px(12.));
        let plain_x: Vec<_> = plain.runs[0].glyphs.iter().map(|g| g.position.x).collect();
        let wide_x: Vec<_> = wide.runs[0].glyphs.iter().map(|g| g.position.x).collect();
        for (ix, (plain_x, wide_x)) in plain_x.iter().zip(&wide_x).enumerate() {
            assert_eq!(*wide_x, *plain_x + px(3.) * ix as f32);
        }
    }

    fn wrap_indices(layout: &WrappedLineLayout) -> Vec<usize> {
        layout
            .wrap_boundaries
            .iter()
            .map(|boundary| {
                layout.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
            })
            .collect()
    }

    #[test]
    fn break_all_breaks_between_any_graphemes() {
        let text = "ab cdefgh";
        let mut layout = make_layout(
            (0..text.len())
                .map(|index| glyph_at(index as f32 * 10., index))
                .collect(),
        );
        layout.width = px(90.);
        layout.len = text.len();
        let wrap = |word_break| {
            layout
                .compute_wrap_boundaries_with_inline_objects(
                    text,
                    px(50.),
                    None,
                    &[],
                    word_break,
                    &mut WrapScratch::default(),
                )
                .into_iter()
                .map(|boundary| boundary.glyph_ix)
                .collect::<Vec<_>>()
        };

        // Normal moves the word to the next line, then breaks it where it overflows.
        assert_eq!(wrap(WordBreak::Normal), vec![3, 8]);
        // Break-all fills the line and breaks inside the word.
        assert_eq!(wrap(WordBreak::BreakAll), vec![5]);
    }

    #[test]
    fn word_break_reaches_the_shaped_text_and_keys_the_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let text = SharedString::from("ab cdefgh");
        let runs = [TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        }];
        let em_run = TextRun {
            len: 1,
            ..runs[0].clone()
        };
        let em = text_system
            .shape_line("m".into(), px(10.), &[em_run], None)
            .width;
        let shape = |word_break| {
            text_system
                .shape_text_with_options(
                    text.clone(),
                    px(10.),
                    &runs,
                    Some(em * 5.),
                    None,
                    &[],
                    WrapOptions {
                        word_break,
                        ..Default::default()
                    },
                )
                .unwrap()
        };

        assert_eq!(wrap_indices(&shape(WordBreak::Normal)[0].layout), vec![3, 8]);
        assert_eq!(wrap_indices(&shape(WordBreak::BreakAll)[0].layout), vec![5]);
        assert_eq!(wrap_indices(&shape(WordBreak::Normal)[0].layout), vec![3, 8]);
    }

    #[test]
    fn balance_evens_the_lines_and_keeps_the_box() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let em_run = TextRun {
            len: 1,
            font: font(".ZedMono"),
            ..Default::default()
        };
        let em = text_system
            .shape_line("m".into(), px(10.), std::slice::from_ref(&em_run), None)
            .width;
        let shape = |text: &'static str, text_wrap_style, line_clamp| {
            let runs = [TextRun {
                len: text.len(),
                ..em_run.clone()
            }];
            text_system
                .shape_text_with_options(
                    text.into(),
                    px(10.),
                    &runs,
                    Some(em * 12.5),
                    line_clamp,
                    &[],
                    WrapOptions {
                        text_wrap_style,
                        ..Default::default()
                    },
                )
                .unwrap()
                .remove(0)
                .layout
        };

        let text = "aa bb cc dd ee";
        let auto = shape(text, TextWrapStyle::Auto, None);
        let balanced = shape(text, TextWrapStyle::Balance, None);
        // Auto fills the first line and leaves "ee" alone; balance moves "dd" down.
        assert_eq!(wrap_indices(&auto), vec![12]);
        assert_eq!(wrap_indices(&balanced), vec![9]);
        assert_eq!(balanced.width(), auto.width());

        // A word that fits the box stays whole, though a narrower width that cuts it keeps the count.
        let long_word = shape("abcdefghijk bb cc", TextWrapStyle::Balance, None);
        assert_eq!(wrap_indices(&long_word), vec![12]);

        // One line, or a clamped paragraph, wraps as auto. The clamp is not in the cache's key,
        // so the clamped paragraph is new text.
        assert!(wrap_indices(&shape("aa bb", TextWrapStyle::Balance, None)).is_empty());
        assert_eq!(
            wrap_indices(&shape("ab cd ef gh ij", TextWrapStyle::Balance, Some(2))),
            vec![12]
        );
    }

    #[test]
    fn a_tab_advances_to_the_next_stop() {
        // "a\tb" with the tab shaped 10 wide: stops every 4 spaces of 10.
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 1), glyph_at(20., 2)]);
        layout.width = px(30.);
        apply_tab_size_to_layout(&mut layout, "a\tb", 4, |_| px(10.));
        assert_eq!(glyph_x_positions(&layout), vec![0., 10., 40.]);
        assert_eq!(layout.width, px(50.));

        // A stop nearer than half a space is passed for the next one.
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(37., 1), glyph_at(47., 2)]);
        layout.width = px(57.);
        apply_tab_size_to_layout(&mut layout, "a\tb", 4, |_| px(10.));
        assert_eq!(glyph_x_positions(&layout), vec![0., 37., 80.]);
        assert_eq!(layout.width, px(90.));

        // A size of 0 gives a tab no advance.
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 1), glyph_at(20., 2)]);
        layout.width = px(30.);
        apply_tab_size_to_layout(&mut layout, "a\tb", 0, |_| px(10.));
        assert_eq!(glyph_x_positions(&layout), vec![0., 10., 10.]);
        assert_eq!(layout.width, px(20.));
    }

    #[test]
    fn tab_size_reaches_the_shaped_text_and_keys_the_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let text = SharedString::from("a\tb");
        let runs = [TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        }];
        let b_x = |tab_size| {
            let lines = text_system
                .shape_text_with_options(
                    text.clone(),
                    px(10.),
                    &runs,
                    None,
                    None,
                    &[],
                    WrapOptions {
                        tab_size,
                        ..Default::default()
                    },
                )
                .unwrap();
            lines[0].layout.unwrapped_layout.x_for_index(2)
        };

        let shaped = b_x(None);
        let em = shaped / 2.;
        assert_eq!(b_x(Some(4)), em * 4.);
        assert_eq!(b_x(Some(8)), em * 8.);
        assert_eq!(b_x(None), shaped);
    }
}
