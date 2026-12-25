//! Changing the history by hand.
//!
//! A recorded stretch is never changed. Each change is a [`Correction`]: a time that
//! counts as studied, or one that does not, whatever was recorded then. Of two that
//! overlap, the later one holds. So corrections can be shared like everything else, with
//! each device writing only its own file, and every device arrives at the same history,
//! also for sessions another device recorded.

use crate::store::{Ms, Stretch};
use serde::{Deserialize, Serialize};

/// A stretch of time, from start to end.
pub type Span = (Ms, Ms);

/// The order of the fields is the order in which corrections apply. Of two made at once,
/// the one taking time out comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Correction {
    /// When it was made.
    pub at: Ms,
    /// Whether the time counts as studied.
    pub studied: bool,
    pub start: Ms,
    pub end: Ms,
}

impl Stretch for Correction {
    fn span(&self) -> Span {
        (self.start, self.end)
    }

    fn part(&self, (start, end): Span) -> Self {
        Self { start, end, ..*self }
    }
}

/// What all corrections together come to.
#[derive(Debug, Default, PartialEq)]
pub struct Corrected {
    /// Time that counts, whether or not it was recorded.
    pub added: Vec<Span>,
    /// Time that does not.
    pub removed: Vec<Span>,
}

impl Corrected {
    pub fn new(mut corrections: Vec<Correction>) -> Self {
        corrections.sort_unstable();
        let mut corrected = Self::default();
        for c in corrections {
            let (into, out_of) = match c.studied {
                true => (&mut corrected.added, &mut corrected.removed),
                false => (&mut corrected.removed, &mut corrected.added),
            };
            into.push(c.span());
            *into = join(std::mem::take(into));
            *out_of = out_of.iter().flat_map(|&span| without(span, &[c.span()])).collect();
        }
        corrected
    }
}

/// The spans, oldest first, with those that overlap or touch joined.
pub fn join(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable();
    let mut joined: Vec<Span> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match joined.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => joined.push((start, end)),
        }
    }
    joined
}

/// What is left of `span` outside of `removed`, which is sorted and does not overlap.
pub fn without(span: Span, removed: &[Span]) -> Vec<Span> {
    let (mut start, end) = span;
    let mut left = Vec::new();
    for &(from, to) in removed.iter().filter(|r| r.1 > span.0 && r.0 < span.1) {
        if from > start {
            left.push((start, from));
        }
        start = start.max(to);
    }
    if start < end {
        left.push((start, end));
    }
    left
}

/// The last `amount` of the time in `spans`, which are sorted and do not overlap.
pub fn last(spans: &[Span], mut amount: Ms) -> Vec<Span> {
    let mut taken = Vec::new();
    for &(start, end) in spans.iter().rev() {
        if amount <= 0 {
            break;
        }
        let start = start.max(end - amount);
        amount -= end - start;
        taken.push((start, end));
    }
    taken
}

/// The corrections that turn the session `old` into `new`. Only the ends move, so a
/// pause inside the session stays one.
pub fn moved(old: Span, new: Span) -> Vec<(bool, Span)> {
    if new.1 <= old.0 || old.1 <= new.0 {
        return vec![(false, old), (true, new)];
    }
    let mut changes = Vec::new();
    for (from, to, earlier_adds) in [(old.0, new.0, true), (old.1, new.1, false)] {
        if from != to {
            changes.push(((to < from) == earlier_adds, (from.min(to), from.max(to))));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_later_correction_holds_on_every_device() {
        let c = |at, studied, start, end| Correction { at, studied, start, end };
        let corrections = vec![c(1, true, 0, 100), c(2, false, 20, 60), c(3, true, 50, 70), c(3, false, 40, 55)];
        let expected = Corrected { added: vec![(0, 20), (50, 100)], removed: vec![(20, 50)] };
        assert_eq!(Corrected::new(corrections.clone()), expected);
        assert_eq!(Corrected::new(corrections.into_iter().rev().collect()), expected, "in whatever order they arrive");
    }

    #[test]
    fn takes_the_latest_time_across_gaps() {
        let studied = [(0, 10), (20, 30), (40, 50)];
        assert_eq!(last(&studied, 15), vec![(40, 50), (25, 30)]);
        assert_eq!(last(&studied, 99).len(), 3, "no more than there is");
        assert_eq!(without((5, 60), &studied), vec![(10, 20), (30, 40), (50, 60)]);
    }

    #[test]
    fn moving_a_session_keeps_the_pauses_inside() {
        assert_eq!(moved((10, 50), (5, 40)), vec![(true, (5, 10)), (false, (40, 50))]);
        assert_eq!(moved((10, 50), (20, 60)), vec![(false, (10, 20)), (true, (50, 60))]);
        assert_eq!(moved((10, 50), (50, 60)), vec![(false, (10, 50)), (true, (50, 60))]);
        assert_eq!(moved((10, 50), (10, 50)), vec![]);
    }
}
