//! An independent log transformation. No Engine queries about dependencies,
//! visibility or winners. Physically drop events and compact every namespace.
use cfork_core::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Projection {
    pub ids: BTreeMap<Id, Id>,
    pub files: BTreeMap<FileId, FileId>,
    pub log: Vec<Event>,
    lines: BTreeMap<LineRef, LineRef>,
    pos: Vec<Id>,
}

impl Projection {
    pub fn line(&self, l: LineRef) -> Option<LineRef> {
        if l.edit == 0 { Some(l) } else { self.lines.get(&l).copied() }
    }

    fn edit(&mut self, orig: &Edit) -> Option<Edit> {
        let mut edit = orig.clone();
        let seen = &mut edit.seen;
        seen.pos = self.pos[seen.pos as usize];
        seen.plus = seen.plus.iter().filter_map(|i| self.ids.get(i).copied()).collect();
        if let View::Set(ids) = &mut seen.view {
            *ids = ids.iter().filter_map(|i| self.ids.get(i).copied()).collect();
        }
        let next = FileId(self.files.len() as u32);
        if edit.kind == Kind::Create {
            self.files.entry(edit.file).or_insert(next);
        }
        edit.file = *self.files.get(&edit.file)?;
        for op in &mut edit.ops {
            for l in &mut op.delete {
                *l = self.line(*l)?;
            }
            if let Some(l) = &mut op.after {
                *l = self.line(*l)?;
            }
            for r in &mut op.restores {
                r.line = self.line(r.line)?;
                r.cuts = r.cuts.iter().filter_map(|i| self.ids.get(i).copied()).collect();
            }
            if let Some(c) = &mut op.context {
                let map = |(id, n): OpRef| Some((*self.ids.get(&id)?, n));
                c.covered = c.covered.iter().filter_map(|&l| self.line(l)).collect();
                c.repeated = c.repeated.iter().filter_map(|&l| self.line(l)).collect();
                c.paired = c.paired.and_then(|id| self.ids.get(&id).copied());
                c.vacated = c
                    .vacated
                    .iter()
                    .filter_map(|&(f, l, w)| {
                        Some((*self.files.get(&f)?, self.line(l)?, *self.ids.get(&w)?))
                    })
                    .collect();
                c.path_losses = c
                    .path_losses
                    .iter()
                    .filter_map(|&(op, w)| Some((map(op)?, *self.ids.get(&w)?)))
                    .collect();
                c.concurrent =
                    c.concurrent.iter().filter_map(|id| self.ids.get(id).copied()).collect();
                c.unconfirmed = c.unconfirmed.iter().copied().filter_map(map).collect();
                c.saw = c.saw.iter().copied().filter_map(map).collect();
                c.decisions = c
                    .decisions
                    .iter()
                    .filter_map(|&(op, w)| Some((map(op)?, *self.ids.get(&w)?)))
                    .collect();
                c.unconfirmed.retain(|op| c.decisions.iter().any(|d| d.0 == *op));
            }
            op.same = op.same.and_then(|l| self.line(l));
        }
        Some(edit)
    }

    fn push(&mut self, old: Id, ev: &Event) -> Option<Event> {
        let new = self.log.len() as Id + 1;
        Some(match ev {
            Event::Edit(e) => {
                let edit = self.edit(e)?;
                self.ids.insert(old, new);
                let mut index = 0;
                for op in &e.ops {
                    let mut first = None;
                    for i in 0..op.insert.len() as u32 {
                        if op.restores.iter().any(|r| r.offset == i) {
                            index += 1;
                            continue;
                        }
                        let offset = i - *first.get_or_insert(i);
                        let canonical = op.same.map_or(LineRef { edit: old, index }, |l| LineRef {
                            edit: l.edit,
                            index: l.index + offset,
                        });
                        self.lines.entry(canonical).or_insert(LineRef { edit: new, index });
                        index += 1;
                    }
                }
                Event::Edit(edit)
            }
            Event::Hide { target, .. } | Event::Unhide { target, .. } => {
                let mut result = ev.clone();
                if let Target::Edit(id) = target {
                    let t = Target::Edit(*self.ids.get(id)?);
                    match &mut result {
                        Event::Hide { target, .. } | Event::Unhide { target, .. } => *target = t,
                        _ => unreachable!(),
                    }
                }
                result
            }
            Event::Yield { by, loser, winners, ops } => {
                let (ops, winners): (Vec<_>, Vec<_>) = ops
                    .iter()
                    .zip(winners)
                    .filter_map(|(&(id, n), won)| {
                        let mapped: Vec<_> =
                            won.iter().filter_map(|i| self.ids.get(i).copied()).collect();
                        if mapped.is_empty() {
                            return None;
                        }
                        Some(((*self.ids.get(&id)?, n), mapped))
                    })
                    .unzip();
                let loser = self
                    .ids
                    .get(loser)
                    .copied()
                    .filter(|i| ops.iter().any(|x| x.0 == *i))
                    .unwrap_or(ops.first()?.0);
                Event::Yield { by: by.clone(), loser, winners, ops }
            }
        })
    }

    pub fn without(base: usize, log: &[Event], omit: Id) -> Self {
        let mut out = Projection::default();
        for f in (0..base as u32).map(FileId) {
            out.files.insert(f, f);
        }
        out.ids.insert(0, 0);
        out.pos.push(0);
        for (i, ev) in log.iter().enumerate() {
            let id = i as Id + 1;
            if id != omit
                && let Some(mapped) = out.push(id, ev)
            {
                out.log.push(mapped);
            }
            out.pos.push(out.log.len() as Id);
        }
        out
    }
}
