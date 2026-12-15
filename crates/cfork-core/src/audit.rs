//! Runtime check for the daemon. Compare with a separately maintained disk
//! image and check the affected files once each, without querying the whole
//! history once per edit.
use crate::{At, Engine, Id, Line, LineRef, Target, Written};
use std::collections::{BTreeMap, BTreeSet};

/// Report these alongside ordinary clashes and retain the original input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditIssue {
    Copy {
        path: String,
        expected: Option<Vec<u8>>,
        actual: Option<Vec<u8>>,
    },
    /// A fresh write differs from the writer's copy in merged, or
    /// merged mixes a binary replacement with other content.
    Merged {
        path: String,
        expected: Option<Vec<u8>>,
        actual: Option<Vec<u8>>,
    },
    Missing {
        path: String,
        edit: Id,
        line: LineRef,
        text: Line,
    },
}

impl Engine {
    /// Call immediately after each write, delete or rename. Supply the
    /// author's full expected directory after applying their raw write.
    /// Check membership throughout and bytes on the affected files in
    /// the copy, and also in merged for a fresh merged write. A no-op
    /// carries no file id, so compare the entire copy in that case.
    pub fn audit_write(
        &self,
        write: &Written,
        expected: &BTreeMap<String, Vec<u8>>,
    ) -> Vec<AuditIssue> {
        let copy = self.look(&write.next);
        let files = copy.tree();
        let touched: BTreeSet<_> =
            write.edits.iter().filter_map(|&id| self.edit(id)).map(|e| e.file.0 as usize).collect();
        let now = self.look(&At::merged(self.head()));
        // A fresh merged write has no intervening work to preserve. A
        // change in precedence can still lose old text even when the new
        // op applied and every individual line has a plausible history.
        let fresh = write.edits.first().is_some_and(|&id| {
            self.edit(id).is_some_and(|e| {
                e.seen == At::merged(id - 1)
                    && !now.sel.hidden.contains(&Target::Branch(e.by.branch.clone()))
            })
        });
        let merged = if fresh { now.tree() } else { BTreeMap::new() };
        let mut out = Vec::new();
        for path in files
            .keys()
            .copied()
            .chain(expected.keys().map(String::as_str))
            .chain(merged.keys().copied())
            .collect::<BTreeSet<_>>()
        {
            let got = files.get(path);
            let want = expected.get(path);
            if let Some(f) = got
                && want.is_some()
                && !touched.is_empty()
                && !touched.contains(f)
                && (!fresh || merged.get(path) == got)
            {
                continue;
            }
            let actual = got.map(|&f| copy.content(f, &copy.file(f)));
            if actual.as_ref() != want {
                out.push(AuditIssue::Copy {
                    path: path.to_owned(),
                    expected: want.cloned(),
                    actual,
                });
            } else if fresh {
                let actual = merged.get(path).map(|&f| now.content(f, &now.file(f)));
                if actual.as_ref() != want {
                    out.push(AuditIssue::Merged {
                        path: path.to_owned(),
                        expected: want.cloned(),
                        actual,
                    });
                }
            }
        }
        for f in touched {
            let file = &self.files[f];
            let r = now.file(f);
            let Some(name) = file.path_line(&r) else { continue };
            let visible = file.shown(&r);
            if let Some(blob) = file.mixed_binary(&visible)
                && !out.iter().any(|issue| {
                    matches!(issue, AuditIssue::Merged { path, .. } if path == file.path_text(name))
                })
            {
                out.push(AuditIssue::Merged {
                    path: file.path_text(name).to_owned(),
                    expected: Some(file.text(blob).to_vec()),
                    actual: Some(now.content(f, &r)),
                });
            }
            let mut shown = vec![false; file.lines.len()];
            for l in visible {
                shown[l] = true;
            }
            for (h, op) in file.hunks.iter().enumerate() {
                if op.on_path || !r.kept(h) {
                    continue;
                }
                for &l in &op.insert {
                    if shown[l] || file.accounted_for(&r, h, l) {
                        continue;
                    }
                    out.push(AuditIssue::Missing {
                        path: file.path_text(name).to_owned(),
                        edit: file.id_of(h),
                        line: file.lines[l].id,
                        text: file.text(l).clone(),
                    });
                }
            }
        }
        out
    }
}
