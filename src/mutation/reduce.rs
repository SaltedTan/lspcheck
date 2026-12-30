// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Leaves edits out of a planned case, for minimising a failure: the edits
//! that stay keep their operator, the characters they remove and the text
//! they insert, and only their offsets move.
//!
//! Each changed document is followed twice, with every edit and with the kept
//! ones. The two texts are the same outside a few [`Gap`]s, one for each run
//! of omitted edits, so a place outside the gaps has one counterpart. A place
//! that depends on an omitted edit has none, and the projection is refused
//! rather than guessed. Pure functions only, like the planner.

use std::collections::BTreeMap;
use std::ops::Range;

use super::{Case, MAX_MUTATIONS_PER_STEP, MAX_STEPS, Mutation, Step, inside_crlf, line_ends};
use crate::capabilities::Spot;

/// `original` without the edits whose `keep` is false, and the `spots` of the
/// steps that remain, moved to the same places in the shorter case's texts.
///
/// `clean` holds the texts the case was planned from. `keep` has one mask per
/// step with one entry per edit, and `spots` one list per step, each spot in
/// the step's document as all the original edits up to that step left it. A
/// step with no edit left is dropped with its spots. Keeping everything gives
/// the case back unchanged.
///
/// `None` when nothing is kept, when the arguments don't fit together, when a
/// document would pass `max_document_bytes`, and when a kept edit or spot has
/// no certain counterpart:
/// - it removes text an omitted edit inserted, or spans an omitted edit;
/// - it is inside text an omitted edit inserted;
/// - it is a point where an omitted edit only removed text, which could be
///   either side of that text;
/// - it would newly fall between a `\r` and a `\n`.
pub(crate) fn project(
    original: &Case,
    clean: &[String],
    keep: &[Vec<bool>],
    spots: &[Vec<Spot>],
    max_document_bytes: usize,
) -> Option<(Case, Vec<Vec<Spot>>)> {
    let count = original.steps.len();
    if count > MAX_STEPS || keep.len() != count || spots.len() != count {
        return None;
    }
    let mut documents: BTreeMap<usize, Document> = BTreeMap::new();
    let mut steps = Vec::new();
    let mut moved = Vec::new();
    for ((step, keep), spots) in original.steps.iter().zip(keep).zip(spots) {
        if step.mutations.len() > MAX_MUTATIONS_PER_STEP || keep.len() != step.mutations.len() {
            return None;
        }
        let text = clean.get(step.document).filter(|text| text.len() <= max_document_bytes)?;
        let document = documents.entry(step.document).or_insert_with(|| Document::new(text));
        let mut mutations = Vec::new();
        for (m, &keep) in step.mutations.iter().zip(keep) {
            if keep {
                mutations.push(document.keep(m, max_document_bytes)?);
            } else {
                document.omit(m, max_document_bytes)?;
            }
        }
        if !mutations.is_empty() {
            steps.push(Step { document: step.document, mutations });
            moved.push(document.move_spots(spots)?);
        }
    }
    (!steps.is_empty()).then_some((Case { index: original.index, steps }, moved))
}

/// Where the two texts differ: `full` of the text with every edit stands for
/// `kept` of the text with the kept ones. Never empty in both.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Gap {
    full: Range<usize>,
    kept: Range<usize>,
}

/// A document with every edit so far, and with only the kept ones.
struct Document {
    full: String,
    kept: String,
    /// In order in both texts, which are the same between them.
    gaps: Vec<Gap>,
}

/// `at` moved as an edit that replaces `removed` bytes with `inserted` moves
/// what follows it.
fn shift(at: &mut Range<usize>, removed: usize, inserted: usize) {
    *at = at.start - removed + inserted..at.end - removed + inserted;
}

/// The bytes `m` removes from `text`, if it applies there and its result is
/// at most `max` bytes.
fn span(m: &Mutation, text: &str, max: usize) -> Option<Range<usize>> {
    let span = m.offset..m.offset.checked_add(m.removed)?;
    text.get(span.clone())?;
    ((text.len() - m.removed).checked_add(m.inserted.len())? <= max).then_some(span)
}

impl Document {
    fn new(clean: &str) -> Self {
        Self { full: clean.to_owned(), kept: clean.to_owned(), gaps: Vec::new() }
    }

    /// The place in the kept text of `at`, a place in the full text in the
    /// common text just after the first `gaps` gaps.
    fn after_gaps(&self, gaps: usize, at: usize) -> usize {
        match gaps.checked_sub(1).map(|last| &self.gaps[last]) {
            Some(gap) => gap.kept.end + (at - gap.full.end),
            None => at,
        }
    }

    /// The span of the kept text that is `at` of the full text, and how many
    /// gaps are before it, if `at` has exactly one counterpart.
    fn locate(&self, at: Range<usize>) -> Option<(Range<usize>, usize)> {
        let before = self.gaps.partition_point(|gap| gap.full.end <= at.start);
        if self.gaps.get(before).is_some_and(|gap| gap.full.start < at.end) {
            return None;
        }
        // A point where omitted edits only removed text: before that text, or
        // after it? Removed characters settle it, a point doesn't.
        if at.is_empty() && self.gaps[..before].iter().any(|gap| gap.full.start == at.start) {
            return None;
        }
        let kept = self.after_gaps(before, at.start)..self.after_gaps(before, at.end);
        // The gaps say the text is the same: check it, never assume it.
        if self.kept.get(kept.clone())? != self.full.get(at.clone())? {
            return None;
        }
        let splits = |full, kept| inside_crlf(&self.kept, kept) && !inside_crlf(&self.full, full);
        (!splits(at.start, kept.start) && !splits(at.end, kept.end)).then_some((kept, before))
    }

    /// Applies an edit to both texts, and gives it as the kept text has it.
    fn keep(&mut self, m: &Mutation, max: usize) -> Option<Mutation> {
        let (kept, before) = self.locate(span(m, &self.full, max)?)?;
        let moved = Mutation { offset: kept.start, ..m.clone() };
        span(&moved, &self.kept, max)?;
        self.full = m.apply(&self.full);
        self.kept = moved.apply(&self.kept);
        for gap in &mut self.gaps[before..] {
            shift(&mut gap.full, m.removed, m.inserted.len());
            shift(&mut gap.kept, m.removed, m.inserted.len());
        }
        Some(moved)
    }

    /// Applies an edit to the full text alone. Its gap takes in every gap it
    /// overlaps or touches.
    fn omit(&mut self, m: &Mutation, max: usize) -> Option<()> {
        let at = span(m, &self.full, max)?;
        let first = self.gaps.partition_point(|gap| gap.full.end < at.start);
        let end = self.gaps.partition_point(|gap| gap.full.start <= at.end);
        let (mut full, mut kept) = (at.clone(), 0..0);
        if first < end {
            full.start = full.start.min(self.gaps[first].full.start);
            full.end = full.end.max(self.gaps[end - 1].full.end);
        }
        kept.start = self.after_gaps(first, full.start);
        kept.end = self.after_gaps(end, full.end);
        full.end = full.end - m.removed + m.inserted.len();
        for gap in &mut self.gaps[end..] {
            shift(&mut gap.full, m.removed, m.inserted.len());
        }
        let gap = Gap { full, kept };
        let gap = (!gap.full.is_empty() || !gap.kept.is_empty()).then_some(gap);
        self.gaps.splice(first..end, gap);
        self.full = m.apply(&self.full);
        Some(())
    }

    /// Spots of the full text as spots of the kept text.
    fn move_spots(&self, spots: &[Spot]) -> Option<Vec<Spot>> {
        if spots.is_empty() {
            return Some(Vec::new());
        }
        let (full, kept) = (line_ends(&self.full), line_ends(&self.kept));
        spots
            .iter()
            .map(|&spot| {
                let at = byte_of(&self.full, &full, spot)?;
                spot_of(&self.kept, &kept, self.locate(at..at)?.0.start)
            })
            .collect()
    }
}

/// The byte of `text`, whose [`line_ends`] are `ends`, that `spot` names.
fn byte_of(text: &str, ends: &[(usize, usize)], spot: Spot) -> Option<usize> {
    let start = match spot.line.checked_sub(1) {
        Some(previous) => ends.get(previous)?.1,
        None => 0,
    };
    let line = &text[start..ends.get(spot.line).map_or(text.len(), |end| end.0)];
    line.char_indices().map(|(i, _)| i).chain([line.len()]).nth(spot.column).map(|i| start + i)
}

/// The spot of byte `at` of `text`, whose [`line_ends`] are `ends`; `None`
/// between a `\r` and a `\n`.
fn spot_of(text: &str, ends: &[(usize, usize)], at: usize) -> Option<Spot> {
    let line = ends.partition_point(|end| end.1 <= at);
    if ends.get(line).is_some_and(|end| end.0 < at) {
        return None;
    }
    let start = line.checked_sub(1).map_or(0, |previous| ends[previous].1);
    Some(Spot { line, column: text.get(start..at)?.chars().count() })
}

#[cfg(test)]
mod tests {
    use super::super::{Config, Lexicon, Operator, SplitMix64, StringDelimiters, identifiers, plan_case, request_spot};
    use super::*;

    const MAX: usize = 4096;

    fn edit(offset: usize, removed: usize, inserted: &str) -> Mutation {
        Mutation { operator: Operator::Fragment, fallback: false, offset, removed, inserted: inserted.into() }
    }

    fn step(document: usize, mutations: &[Mutation]) -> Step {
        Step { document, mutations: mutations.to_vec() }
    }

    fn at(line: usize, column: usize) -> Spot {
        Spot { line, column }
    }

    /// Projects one step of `edits` on `clean`, keeping those marked, and
    /// gives the kept edits' offsets and the moved spots.
    fn one(clean: &str, edits: &[(Mutation, bool)], spots: &[Spot]) -> Option<(Vec<usize>, Vec<Spot>)> {
        let (mutations, keep): (Vec<_>, Vec<_>) = edits.iter().cloned().unzip();
        let case = Case { index: 5, steps: vec![step(0, &mutations)] };
        let (case, mut moved) = project(&case, &[clean.into()], &[keep], &[spots.to_vec()], MAX)?;
        assert_eq!((case.index, case.steps.len(), moved.len()), (5, 1, 1));
        Some((case.steps[0].mutations.iter().map(|m| m.offset).collect(), moved.remove(0)))
    }

    #[test]
    fn later_edits_and_spots_move_back_over_an_omitted_insertion() {
        let edits = [(edit(1, 0, "XY"), false), (edit(4, 1, "Q"), true)];
        // "abcd" -> "aXYbcd" -> "aXYbQd", or "abQd" without the insertion.
        assert_eq!(one("abcd", &edits, &[at(0, 0), at(0, 5)]), Some((vec![2], vec![at(0, 0), at(0, 3)])));
    }

    #[test]
    fn an_edit_that_depends_on_an_omitted_one_is_refused() {
        let insert = (edit(2, 0, "XY"), false);
        // Removing the inserted text, part of it, or a span around it.
        for (offset, removed) in [(2, 2), (3, 1), (1, 2), (3, 2), (0, 6)] {
            assert_eq!(one("abcd", &[insert.clone(), (edit(offset, removed, ""), true)], &[]), None);
        }
        // Inserting inside it; before it and after it are the same place.
        assert_eq!(one("abcd", &[insert.clone(), (edit(3, 0, "Q"), true)], &[]), None);
        for offset in [2, 4] {
            assert_eq!(one("abcd", &[insert.clone(), (edit(offset, 0, "Q"), true)], &[]), Some((vec![2], vec![])));
        }
        // Spots likewise.
        let kept = (edit(0, 0, "Q"), true);
        assert_eq!(one("abcd", &[insert.clone(), kept.clone()], &[at(0, 4)]), None);
        assert_eq!(one("abcd", &[insert, kept], &[at(0, 3), at(0, 5)]), Some((vec![0], vec![at(0, 3), at(0, 3)])));
        // A span across text an omitted edit removed would remove it too.
        assert_eq!(one("abcd", &[(edit(1, 1, ""), false), (edit(0, 2, ""), true)], &[]), None);
    }

    #[test]
    fn only_removed_characters_settle_a_place_beside_omitted_deletions() {
        let delete = (edit(1, 2, ""), false);
        // "abcd" -> "ad": a point between a and d could be before or after "bc".
        assert_eq!(one("abcd", &[delete.clone(), (edit(1, 0, "Q"), true)], &[]), None);
        assert_eq!(one("abcd", &[delete.clone(), (edit(0, 0, "Q"), true)], &[at(0, 2)]), None);
        // Removing a or d says which side.
        assert_eq!(one("abcd", &[delete.clone(), (edit(0, 1, ""), true)], &[]), Some((vec![0], vec![])));
        assert_eq!(one("abcd", &[delete, (edit(1, 1, ""), true)], &[]), Some((vec![3], vec![])));
        // Beside an omitted replacement each side is certain.
        let replace = (edit(1, 2, "Q"), false);
        assert_eq!(one("abcd", &[replace.clone(), (edit(1, 0, "x"), true)], &[]), Some((vec![1], vec![])));
        assert_eq!(one("abcd", &[replace, (edit(2, 0, "x"), true)], &[]), Some((vec![3], vec![])));
    }

    #[test]
    fn omitted_edits_that_undo_each_other_leave_no_trace() {
        let edits = [(edit(1, 0, "XY"), false), (edit(1, 2, ""), false), (edit(1, 0, "Q"), true)];
        assert_eq!(one("ab", &edits, &[at(0, 1), at(0, 3)]), Some((vec![1], vec![at(0, 1), at(0, 3)])));
        // An omitted edit that removes kept text leaves that text in place.
        let edits = [(edit(1, 0, "XY"), true), (edit(1, 2, ""), false), (edit(1, 1, ""), true)];
        assert_eq!(one("ab", &edits, &[]), Some((vec![1, 3], vec![])));
    }

    #[test]
    fn unicode_and_line_ends_keep_whole_characters_and_crlfs() {
        // A 4-byte character and a CR LF, both inserted and then left out.
        let clean = "\u{E9}\u{1F600}b\r\nc\u{4E2D}d";
        let omitted = (edit(2, 0, "\u{1F600}\r\n"), false);
        // "é😀⏎😀b⏎czd": the last line's spots move up one line.
        let spots = [at(0, 1), at(1, 1), at(2, 2), at(2, 3)];
        let want = [at(0, 1), at(0, 2), at(1, 2), at(1, 3)];
        assert_eq!(&clean[10..13], "\u{4E2D}");
        assert_eq!(one(clean, &[omitted.clone(), (edit(16, 3, "z"), true)], &spots), Some((vec![10], want.to_vec())));
        // Not a character boundary, or past the end.
        assert_eq!(one(clean, &[omitted, (edit(18, 3, "z"), true)], &[]), None);
        assert_eq!(one(clean, &[(edit(3, 0, "x"), true)], &[]), None);
        assert_eq!(one(clean, &[(edit(0, usize::MAX, "x"), true)], &[]), None);
        assert_eq!(one("ab", &[(edit(0, 0, "x"), true)], &[at(0, 4)]), None);
        assert_eq!(one("ab", &[(edit(0, 0, "x"), true)], &[at(1, 0)]), None);
    }

    #[test]
    fn a_place_that_would_newly_split_a_crlf_is_refused() {
        // "\rX\n" -> "\rXY\n" -> "\rY\n": without Y, "\r\n".
        let join = [(edit(2, 0, "Y"), false), (edit(1, 1, ""), true)];
        assert_eq!(one("\rX\n", &join, &[at(0, 0), at(2, 0)]), Some((vec![1], vec![at(0, 0), at(1, 0)])));
        assert_eq!(one("\rX\n", &join, &[at(1, 0)]), None);
        let [omitted, kept] = join;
        assert_eq!(one("\rX\n", &[omitted, kept, (edit(1, 0, "Z"), true)], &[]), None);
        // A plan that already splits one, as a comment closed by "\n" can, may.
        assert_eq!(one("a\r\n", &[(edit(2, 1, ""), true)], &[]), Some((vec![2], vec![])));
    }

    #[test]
    fn documents_are_independent_and_empty_steps_are_dropped() {
        let clean = ["abcd".to_owned(), "abcd".to_owned()];
        let case = Case {
            index: 9,
            steps: vec![step(0, &[edit(0, 0, "XY")]), step(1, &[edit(0, 3, "")]), step(0, &[edit(3, 1, "Q")])],
        };
        let spots = [vec![at(0, 1)], vec![at(0, 1)], vec![at(0, 6)]];
        let run = |keep: [bool; 3]| project(&case, &clean, &keep.map(|k| vec![k]), &spots, MAX);
        // Without the first step, document 0 moves and document 1 doesn't.
        let want = Case { index: 9, steps: vec![step(1, &[edit(0, 3, "")]), step(0, &[edit(1, 1, "Q")])] };
        assert_eq!(run([false, true, true]), Some((want, vec![vec![at(0, 1)], vec![at(0, 4)]])));
        let want = Case { index: 9, steps: vec![step(0, &[edit(0, 0, "XY")]), step(0, &[edit(3, 1, "Q")])] };
        assert_eq!(run([true, false, true]), Some((want, vec![vec![at(0, 1)], vec![at(0, 6)]])));
        assert_eq!(run([false; 3]), None);
    }

    #[test]
    fn arguments_that_do_not_fit_and_oversized_documents_are_refused() {
        let clean = ["abcd".to_owned()];
        let case = Case { index: 0, steps: vec![step(0, &[edit(0, 4, ""), edit(0, 0, "wxyz")])] };
        let keep = vec![vec![true, true]];
        let spots = vec![vec![]];
        assert!(project(&case, &clean, &keep, &spots, 4).is_some());
        assert_eq!(project(&case, &clean, &keep, &spots, 3), None);
        assert_eq!(project(&case, &[], &keep, &spots, 4), None);
        assert_eq!(project(&case, &clean, &[], &spots, 4), None);
        assert_eq!(project(&case, &clean, &[vec![true]], &spots, 4), None);
        assert_eq!(project(&case, &clean, &keep, &[], 4), None);
        let many = Case { index: 0, steps: vec![case.steps[0].clone(); 4] };
        assert_eq!(project(&many, &clean, &vec![vec![true; 2]; 4], &vec![vec![]; 4], MAX), None);
        // The original fits in 5 bytes, but not without its deletion.
        let grow = Case { index: 0, steps: vec![step(0, &[edit(0, 2, ""), edit(2, 0, "xyz")])] };
        assert!(project(&grow, &clean, &[vec![true, true]], &spots, 5).is_some());
        assert_eq!(project(&grow, &clean, &[vec![false, true]], &spots, 5), None);
        assert!(project(&grow, &clean, &[vec![false, true]], &spots, 7).is_some());
    }

    /// Where a byte came from: a clean text, or the edit that inserted it.
    type Origin = (Option<(usize, usize)>, usize);

    /// The origins of the bytes either side of `at`.
    fn sides(origins: &[Origin], at: usize) -> (Option<Origin>, Option<Origin>) {
        (at.checked_sub(1).map(|i| origins[i]), origins.get(at).copied())
    }

    fn same_place(full: &[Origin], a: usize, kept: &[Origin], b: usize) -> bool {
        let (full, kept) = (sides(full, a), sides(kept, b));
        full.0 == kept.0 || full.1 == kept.1
    }

    fn lexicon() -> Lexicon {
        Lexicon {
            line_comments: vec!["--".into()],
            block_comments: vec![("/*".into(), "*/".into())],
            strings: vec![StringDelimiters { open: "\"".into(), close: "\"".into(), escape: Some('\\') }],
            brackets: vec![('(', ')'), ('{', '}')],
            keywords: vec!["end".into()],
            ..Lexicon::default()
        }
    }

    /// Every mask of generated plans, against a model that follows where each
    /// byte came from instead of doing the offsets' arithmetic.
    #[test]
    fn every_mask_of_generated_plans_keeps_bytes_and_places() {
        let clean = [
            "f(a, \"h\u{E9}\") -- \u{1F600}\r\nlet b = {a}\r/* x\r\ny */ end\n\nb a 42".to_owned(),
            "\r\n\r\r\n\n\r\u{1F600}x y\r\n".to_owned(),
            String::new(),
        ];
        let config = Config {
            operators: Operator::ALL.to_vec(),
            fragments: vec!["\r\n".into(), "0x".into()],
            max_document_bytes: 512,
            lexicon: lexicon(),
            ..Config::default()
        };
        let (mut projected, mut refused) = (0, 0);
        for index in 0..300 {
            let case = plan_case(11, index, &clean, &config);
            let mut rng = SplitMix64::stream(11, index, "requests");
            let mut texts = clean.to_vec();
            let mut spots = Vec::new();
            for step in &case.steps {
                let text = &mut texts[step.document];
                step.mutations.iter().for_each(|m| *text = m.apply(text));
                let names = identifiers(text, &config.lexicon);
                let mut draw = || request_spot(&mut rng, text, &names);
                spots.push([draw(), draw()].map(|(line, column)| at(line, column)).to_vec());
            }
            let edits: usize = case.steps.iter().map(|s| s.mutations.len()).sum();
            for bits in 0..1_u32 << edits {
                let mut bit = 0..;
                let mut next = || bits >> bit.next().unwrap() & 1 == 1;
                let keep: Vec<Vec<bool>> =
                    case.steps.iter().map(|s| s.mutations.iter().map(|_| next()).collect()).collect();
                let got = project(&case, &clean, &keep, &spots, config.max_document_bytes);
                if bits + 1 == 1 << edits {
                    assert_eq!(got, Some((case.clone(), spots.clone())), "case {index}");
                }
                let Some((short, moved)) = got else {
                    refused += u32::from(bits != 0);
                    continue;
                };
                projected += 1;
                check(&case, &clean, &keep, &spots, &short, &moved, &format!("case {index}, mask {bits:b}"));
            }
        }
        // Both happen often, so neither side of the test is empty.
        assert!(projected > 1000 && refused > 1000, "{projected} projected, {refused} refused");
    }

    fn check(
        case: &Case,
        clean: &[String],
        keep: &[Vec<bool>],
        spots: &[Vec<Spot>],
        short: &Case,
        moved: &[Vec<Spot>],
        what: &str,
    ) {
        let origins = |t: &String| (0..t.len()).map(|i| (None, i)).collect::<Vec<Origin>>();
        let mut full: Vec<(String, Vec<Origin>)> = clean.iter().map(|t| (t.clone(), origins(t))).collect();
        let mut kept = full.clone();
        let mut shorter = short.steps.iter().zip(moved);
        for (s, step) in case.steps.iter().enumerate() {
            let (full, kept) = (&mut full[step.document], &mut kept[step.document]);
            let mut output = keep[s].contains(&true).then(|| shorter.next().expect(what));
            let mut edits = output.iter().flat_map(|(step, _)| &step.mutations);
            for (e, m) in step.mutations.iter().enumerate() {
                let inserted = || (0..m.inserted.len()).map(|i| (Some((s, e)), i));
                if keep[s][e] {
                    let p = edits.next().expect(what);
                    assert_eq!(p, &Mutation { offset: p.offset, ..m.clone() }, "{what}");
                    let removed = &kept.1[p.offset..p.offset + p.removed];
                    assert_eq!(removed, &full.1[m.offset..m.offset + m.removed], "{what}");
                    assert!(m.removed > 0 || same_place(&full.1, m.offset, &kept.1, p.offset), "{what}");
                    kept.0 = p.apply(&kept.0);
                    kept.1.splice(p.offset..p.offset + p.removed, inserted());
                }
                full.0 = m.apply(&full.0);
                full.1.splice(m.offset..m.offset + m.removed, inserted());
            }
            assert_eq!(edits.next(), None, "{what}");
            let Some((short, moved)) = output.take() else { continue };
            assert_eq!((short.document, moved.len()), (step.document, spots[s].len()), "{what}");
            for (&from, &to) in spots[s].iter().zip(moved) {
                let byte = |text: &str, spot| byte_of(text, &line_ends(text), spot).expect(what);
                let (a, b) = (byte(&full.0, from), byte(&kept.0, to));
                assert!(same_place(&full.1, a, &kept.1, b), "{what}: {from:?} moved to {to:?}");
            }
        }
        assert!(shorter.next().is_none(), "{what}");
    }

    #[test]
    fn spots_and_bytes_agree_with_the_planners_positions() {
        let text = "\u{1F600}a\r\n\r\r\n\u{E9}\n";
        let ends = line_ends(text);
        for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let spot = spot_of(text, &ends, i);
            let want = super::super::position_of(text, i, crate::text::Encoding::Utf32);
            assert_eq!(spot, want.map(|p| at(p.line, p.character)));
            assert!(spot.is_none_or(|spot| byte_of(text, &ends, spot) == Some(i)));
        }
    }
}
