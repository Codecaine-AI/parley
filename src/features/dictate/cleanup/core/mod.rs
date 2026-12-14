//! Deletion-only cleanup. The caller owns the baseline and the scoring deadline.
mod guard;
mod render;
use std::ops::Range;

pub const DELETE: f64 = 0.9784085750579834;
pub const LIKE: f64 = 0.95;

#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}
pub struct Window<'a> {
    pub unit: usize,
    pub words: &'a [Word],
    pub start: usize,
    pub offset: usize,
    pub gaps: Vec<f64>,
}
#[derive(Debug, PartialEq)]
pub struct Output {
    pub text: String,
    pub kept: Vec<usize>,
    pub fallback: bool,
}

pub(super) fn segment(words: &[Word]) -> Vec<Range<usize>> {
    let mut units = vec![];
    let mut start = 0;
    for (i, w) in words.iter().enumerate() {
        if i + 1 - start == 25
            || words
                .get(i + 1)
                .is_none_or(|next| next.start - w.end >= 0.5)
        {
            units.push(start..i + 1);
            start = i + 1;
        }
    }
    units
}

/// Supply the exact baseline and original provider words. Return None from
/// the callback on any stale reply, timeout, digest mismatch or pipe failure.
pub fn clean(
    raw: &str,
    words: &[Word],
    terms: &[String],
    score: impl FnMut(Window<'_>) -> Option<Vec<[f64; 2]>>,
) -> Output {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        attempt(raw, words, terms, score, |_, _| {})
    }))
    .ok()
    .flatten()
    .unwrap_or_else(|| Output {
        text: raw.into(),
        kept: (0..words.len()).collect(),
        fallback: true,
    })
}

fn attempt(
    raw: &str,
    words: &[Word],
    terms: &[String],
    mut score: impl FnMut(Window<'_>) -> Option<Vec<[f64; 2]>>,
    mut audit: impl FnMut(usize, &guard::Plan),
) -> Option<Output> {
    if words.is_empty()
        || words.iter().any(|w| {
            !w.start.is_finite()
                || !w.end.is_finite()
                || w.start < 0.
                || w.end < w.start
                || w.text.is_empty()
                || w.text.contains(char::is_whitespace)
                || w.text.contains(char::is_control)
        })
        || terms.iter().any(|t| t.trim().is_empty())
    {
        return None;
    }
    let text: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
    if text.join(" ") != raw {
        return None;
    }
    let keys: Vec<_> = text.iter().map(|w| guard::key(w)).collect();
    let dictionary: Vec<Vec<_>> = terms
        .iter()
        .map(|term| term.split_whitespace().map(guard::key).collect())
        .collect();
    let units = segment(words);
    let mut deleted = vec![false; words.len()];
    for (unit, range) in units.iter().enumerate() {
        let offset = range.start;
        let left = units[unit.saturating_sub(2)].start;
        let right = units.get(unit + 1).unwrap_or(range).end;
        let gaps = range
            .clone()
            .map(|i| {
                if i == 0 {
                    0.
                } else {
                    words[i].start - words[i - 1].end
                }
            })
            .collect();
        let scores = score(Window {
            unit,
            words: &words[left..right],
            start: offset - left,
            offset,
            gaps,
        })?;
        if scores.len() != range.len() || scores.iter().flatten().any(|p| !(0.0..=1.).contains(p)) {
            return None;
        }
        let prev = units[unit.saturating_sub(1)].start;
        let plan = guard::plan(
            &text[prev..right],
            &keys[prev..right],
            offset - prev,
            &dictionary,
            &scores,
        )?;
        audit(unit, &plan);
        deleted[range.clone()].copy_from_slice(&plan.deleted);
    }
    let (text, kept) = render::render(&text, &keys, &deleted)?;
    Some(Output {
        text,
        kept,
        fallback: false,
    })
}

#[cfg(test)]
mod tests;
