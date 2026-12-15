//! Bytes to lines and back, and the line diff.
//!
//! Content is split *between* lines, so `"a\nb\n"` is `a`, `b` and an empty last line. A missing
//! final newline is then an ordinary line difference, and no view can run two lines together.

use crate::event::Line;
use similar::{Algorithm, DiffOp, capture_diff_slices};
use std::ops::Range;

pub(crate) fn is_binary(content: &[u8]) -> bool {
    content.contains(&0)
}

pub(crate) fn split(content: &[u8]) -> Vec<Line> {
    if is_binary(content) {
        return vec![content.into()];
    }
    content.split(|&b| b == b'\n').map(Line::from).collect()
}

pub(crate) fn join(lines: &[&Line]) -> Vec<u8> {
    lines.iter().map(|l| &l[..]).collect::<Vec<_>>().join(&b'\n')
}

/// Changed regions as (old range, new range), in order, never touching each other.
pub(crate) fn diff(old: &[&Line], new: &[Line]) -> Vec<(Range<usize>, Range<usize>)> {
    // An empty file is one placeholder, not a trailing newline shared
    // by two independently written programs.
    if old.len() == 1 && old[0].is_empty() && !new[0].is_empty() {
        return vec![(0..1, 0..new.len())];
    }
    let new: Vec<&Line> = new.iter().collect();
    // Pair up the last lines first, so that appending to a file inserts above its final newline.
    let tail = usize::from(!old.is_empty() && old.last() == new.last());
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    let mut out: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, old, new) {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        match out.last_mut() {
            Some((po, pn)) if po.end == o.start && pn.end == n.start => {
                (po.end, pn.end) = (o.end, n.end);
            }
            _ => out.push((o, n)),
        }
    }
    // Equivalent pure deletions can slide across a run of repeated
    // lines (especially closing braces). Prefer the longest unchanged
    // prefix, regardless of which other hunks the diff matched.
    let mut boundary = old.len();
    for (o, n) in out.iter_mut().rev() {
        if n.start == n.end {
            while o.end < boundary && old[o.start] == old[o.end] {
                o.start += 1;
                o.end += 1;
                n.start += 1;
                n.end += 1;
            }
        }
        boundary = o.start.saturating_sub(1);
    }
    out
}
