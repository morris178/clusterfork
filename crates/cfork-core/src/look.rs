//! One view at one position across all files: which file is where, and who holds a disputed path.

use crate::View;
use crate::engine::Engine;
use crate::text;
use crate::weave::{Evicted, Fate, Resolved, Sel};
use std::collections::BTreeMap;

pub(crate) struct Look<'a> {
    pub(crate) engine: &'a Engine,
    pub sel: Sel,
    resolved: BTreeMap<usize, Resolved>,
}

impl<'a> Look<'a> {
    pub fn new(engine: &'a Engine, mut sel: Sel) -> Self {
        // A copy is the original read, followed by literal local writes.
        // Never rerun elections in that copy, even on a delete or move.
        let plus = std::mem::take(&mut sel.at.plus);
        let mut out = Look { engine, sel, resolved: BTreeMap::new() };
        out.slots();
        for &id in &plus {
            let Some(edit) = engine.edit(id) else { continue };
            let f = edit.file.0 as usize;
            let file = &engine.files[f];
            let i = file.edits.binary_search_by_key(&id, |e| e.id).unwrap();
            let r = out
                .resolved
                .entry(f)
                .or_insert_with(|| file.resolve(&out.sel, &Evicted::default()));
            r.active[i] = true;
            r.fate[file.edits[i].hunks.clone()].fill(Fate::Kept);
        }
        out.sel.at.plus = plus;
        out
    }

    pub fn file(&self, f: usize) -> Resolved {
        self.resolved
            .get(&f)
            .cloned()
            .unwrap_or_else(|| self.engine.files[f].resolve(&self.sel, &Evicted::default()))
    }

    /// The file at a path.
    pub fn locate(&self, path: &str) -> Option<(usize, Resolved)> {
        self.engine.claims.get(path)?.iter().find_map(|&(f, line)| {
            let r = self.file(f);
            (self.engine.files[f].path_line(&r) == Some(line)).then_some((f, r))
        })
    }

    pub fn tree(&self) -> BTreeMap<&'a str, usize> {
        let files = self.engine.files.iter().enumerate();
        files
            .filter_map(|(f, file)| {
                let fixed = !file.moves && !self.engine.contested.contains(&f);
                let line = if fixed { Some(0) } else { file.path_line(&self.file(f)) };
                Some((file.path_text(line?), f))
            })
            .collect()
    }

    pub fn content(&self, f: usize, r: &Resolved) -> Vec<u8> {
        let file = &self.engine.files[f];
        text::join(&file.shown(r).into_iter().map(|l| file.text(l)).collect::<Vec<_>>())
    }

    /// Replay each contested slot in arrival order. A lost claim is
    /// rejected for the rest of this view, even if the holder moves on.
    /// Hides rebuild the contest from the remaining participants.
    fn slots(&mut self) {
        let engine = self.engine;
        if engine.contested.is_empty() {
            return;
        }
        let mut holders = BTreeMap::new();
        let mut held = BTreeMap::new();
        let mut lost = BTreeMap::<usize, Evicted>::new();
        let mut events = Vec::new();
        for &f in &engine.contested {
            let file = &engine.files[f];
            if file.base_lines > 0 {
                holders.insert(file.path_text(0).to_owned(), (0, f));
                held.insert(f, 0);
            }
            // Text cannot change the holder without a same-file contest,
            // a dependent withdrawal or a return. In that common case
            // resolve all content together with the last path operation.
            let paths_only =
                !file.disputed && self.sel.withdrawn.is_empty() && self.sel.returns.is_empty();
            for (edit, on) in file.edits.iter().zip(file.active(&self.sel)) {
                if on && (!paths_only || file.hunks[edit.hunks.start].on_path) {
                    events.push((edit.id, f));
                }
            }
        }
        self.sel.pending.extend(events.iter().map(|x| x.0));
        let mut order = Vec::new();
        let mut pairs = BTreeMap::new();
        let mut arrival = BTreeMap::new();
        for &(id, f) in &events {
            let e = engine.edit(id).unwrap();
            let mut time = id;
            // A return queues behind intervening work on this file or
            // one of its slots. Only count names claimed in this view.
            if self.sel.returns.contains_key(&id) {
                let active_name = |file: &crate::weave::File, l: usize, through: crate::Id| {
                    let by = &file.lines[l].by;
                    by.is_empty()
                        || by.iter().any(|&h| {
                            file.id_of(h) <= through && self.sel.pending.contains(&file.id_of(h))
                        })
                };
                for &(other, g) in &events {
                    if let Some(back) = self.sel.rejoined_after(id, other)
                        && (g == f
                            || engine.files[f].paths.iter().any(|&l| {
                                let file = &engine.files[f];
                                active_name(file, l, id)
                                    && colliding(&engine.claims, file.path_text(l)).flatten().any(
                                        |&(i, x)| i == g && active_name(&engine.files[i], x, other),
                                    )
                            }))
                    {
                        time = time.max(back);
                    }
                }
            }
            // Overwriting releases the destination immediately before
            // the paired move asks for the slot.
            if let Some(m) = e.ops[0].context.as_ref().and_then(|c| c.paired)
                && self.sel.pending.contains(&m)
            {
                pairs.insert(m, id);
                pairs.insert(id, m);
            }
            arrival.insert(id, time);
            order.push((time, id, f));
        }
        // Keep the relative order of work returning together.
        order.sort_unstable_by_key(|&(t, id, _)| {
            let pair = pairs.get(&id).copied().unwrap_or(id);
            let (time, last) = (arrival[&pair], pair.max(id));
            let dependency = matches!(&self.sel.at.view, View::Branch(b) if engine.edit(id).unwrap().by.branch != *b);
            (dependency, time.max(t), last, id != last)
        });
        for (_, id, f) in order {
            self.sel.pending.remove(&id);
            let file = &engine.files[f];
            let old = held.remove(&f);
            if let Some(l) = old {
                holders.remove(file.path_text(l));
            }
            let evicted = lost.entry(f).or_default();
            loop {
                let r = file.resolve(&self.sel, evicted);
                if let Some(l) = file.path_line(&r) {
                    let path = file.path_text(l);
                    let blocker = colliding(&holders, path).next().copied();
                    let providers = file.lines[l].by.iter().copied().filter(|&h| r.kept(h));
                    if let Some(winner) = blocker {
                        if file.lines[l].by.is_empty() {
                            evicted.base = Some(winner);
                        } else {
                            evicted.hunks.extend(providers.map(|h| (h, winner)));
                        }
                        continue;
                    }
                    if let Some(blocker) = evicted.base.take() {
                        // Only lift the block if the same name is still
                        // wanted with the displaced contents restored.
                        if file.path_line(&file.resolve(&self.sel, evicted)) == Some(l) {
                            continue;
                        }
                        evicted.base = Some(blocker);
                    }
                    let owner = providers.map(|h| file.id_of(h)).min().unwrap_or(0);
                    holders.insert(path.to_owned(), (owner, f));
                    held.insert(f, l);
                }
                self.resolved.insert(f, r);
                break;
            }
        }
    }
}

/// Entries at `path`, at a directory above it, or inside it.
pub(crate) fn colliding<'a, T>(
    map: &'a BTreeMap<String, T>,
    path: &str,
) -> impl Iterator<Item = &'a T> {
    let above = path.match_indices('/').filter_map(|(i, _)| map.get(&path[..i]));
    let above: Vec<&T> = above.chain(map.get(path)).collect();
    let dir = format!("{path}/");
    let inside = map.range(dir.clone()..).take_while(move |(p, _)| p.starts_with(&dir));
    above.into_iter().chain(inside.map(|(_, t)| t))
}
