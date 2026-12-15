//! Random sessions: several authors reading old and new copies, writing, hiding and yielding.
//! Choices are raw numbers interpreted against the state they meet, so every sequence is valid.

pub mod omit;
use cfork_core::*;
use proptest::prelude::*;

pub type Files = Vec<(String, Vec<u8>)>;

pub const AUTHORS: [(&str, &str, Role); 5] = [
    ("ann", "a", Role::Agent),
    ("bob", "b", Role::Agent),
    ("cid", "c", Role::Agent),
    ("sub", "a", Role::Agent), // a subagent sharing ann's branch
    ("hum", "h", Role::Human),
];
const PATHS: [&str; 6] = ["f", "g", "d/x", "d", "k", "f2"];

pub fn actor(n: usize) -> Actor {
    let (author, branch, role) = AUTHORS[n % AUTHORS.len()];
    Actor { author: author.into(), role, branch: branch.into() }
}

#[derive(Clone, Debug)]
pub enum Read {
    Fresh,
    Stale(u8),
    /// What the author last wrote or read, without re-reading.
    Own,
    Branch(u8),
    Set(u64),
    Blind,
}

#[derive(Clone, Debug)]
pub enum Do {
    Replace(u8, u8),
    Insert(u8, u8),
    Remove(u8, u8),
    Rewrite(Vec<u8>),
    Binary(u8),
}

#[derive(Clone, Debug)]
pub enum Action {
    Write(u8, Read, u8, Vec<Do>),
    Create(u8, Read, u8, Vec<u8>),
    Delete(u8, Read, u8),
    Rename(u8, Read, u8, u8),
    HideBranch(u8),
    UnhideBranch(u8),
    HideEdit(u8),
    UnhideEdit(u8),
    Yield(u8),
}

/// Few distinct lines, so that identical changes and ambiguous diffs are common.
fn line(n: u8) -> Vec<u8> {
    match n % 12 {
        0 => b"".to_vec(),
        1 => b"cr\r".to_vec(),
        2 => vec![0xff, 0xfe, b'!'],
        n => format!("line {n}").into_bytes(),
    }
}

fn content(lines: &[u8]) -> Vec<u8> {
    lines.iter().map(|&n| line(n)).collect::<Vec<_>>().join(&b'\n')
}

pub fn read() -> impl Strategy<Value = Read> {
    prop_oneof![
        4 => Just(Read::Fresh),
        4 => any::<u8>().prop_map(Read::Stale),
        3 => Just(Read::Own),
        2 => any::<u8>().prop_map(Read::Branch),
        1 => any::<u64>().prop_map(Read::Set),
        1 => Just(Read::Blind),
    ]
}

pub fn action() -> impl Strategy<Value = Action> {
    let change = prop_oneof![
        5 => any::<(u8, u8)>().prop_map(|(a, b)| Do::Replace(a, b)),
        4 => any::<(u8, u8)>().prop_map(|(a, b)| Do::Insert(a, b)),
        3 => any::<(u8, u8)>().prop_map(|(a, b)| Do::Remove(a, b)),
        1 => prop::collection::vec(any::<u8>(), 0..5).prop_map(Do::Rewrite),
        1 => (0u8..4).prop_map(Do::Binary),
    ];
    let text = prop::collection::vec(any::<u8>(), 0..4);
    prop_oneof![
        16 => (any::<u8>(), read(), any::<u8>(), prop::collection::vec(change, 1..4))
            .prop_map(|(w, r, f, d)| Action::Write(w, r, f, d)),
        2 => (any::<u8>(), read(), any::<u8>(), text)
            .prop_map(|(w, r, p, t)| Action::Create(w, r, p, t)),
        1 => (any::<u8>(), read(), any::<u8>()).prop_map(|(w, r, f)| Action::Delete(w, r, f)),
        2 => (any::<u8>(), read(), any::<u8>(), any::<u8>())
            .prop_map(|(w, r, f, t)| Action::Rename(w, r, f, t)),
        1 => any::<u8>().prop_map(Action::HideBranch),
        1 => any::<u8>().prop_map(Action::UnhideBranch),
        1 => any::<u8>().prop_map(Action::HideEdit),
        1 => any::<u8>().prop_map(Action::UnhideEdit),
        1 => any::<u8>().prop_map(Action::Yield),
    ]
}

pub fn base() -> impl Strategy<Value = Files> {
    let file = || prop::collection::vec(any::<u8>(), 1..8);
    (file(), file())
        .prop_map(|(f, g)| vec![("f".to_string(), content(&f)), ("g".to_string(), content(&g))])
}

pub fn session(max: usize) -> impl Strategy<Value = (Files, Vec<Action>)> {
    (base(), prop::collection::vec(action(), 1..max))
}

/// One write, as the test saw it happen.
pub struct Wrote {
    pub by: Actor,
    pub seen: At,
    pub fresh: bool,
    pub blind: bool,
    /// Where the content is in the author's copy afterwards, and what it is; `None` if deleted.
    pub path: String,
    pub content: Option<Vec<u8>>,
    pub result: Written,
}

pub struct Session {
    pub base: Files,
    pub engine: Engine,
    own: Vec<Option<At>>,
}

impl Session {
    pub fn new(base: Files) -> Self {
        let engine = Engine::new(base.clone());
        Session { base, engine, own: vec![None; AUTHORS.len()] }
    }

    fn at(&self, who: usize, read: &Read) -> At {
        let head = self.engine.head();
        match read {
            Read::Stale(n) => At::merged(*n as Id % (head + 1)),
            Read::Own => self.own[who].clone().unwrap_or(At::merged(0)),
            Read::Branch(n) => {
                let branch = AUTHORS[*n as usize % AUTHORS.len()].1;
                At::branch(branch, head - (*n as Id / 16).min(head))
            }
            Read::Set(bits) => At::set((1..=head).filter(|i| bits >> (i % 64) & 1 == 1), head),
            Read::Fresh | Read::Blind => self.engine.home(AUTHORS[who].1),
        }
    }

    /// Runs one action. Returns what was written, if anything was.
    pub fn run(&mut self, action: &Action) -> Option<Wrote> {
        let edits: Vec<Id> =
            (1..=self.engine.head()).filter(|&i| self.engine.edit(i).is_some()).collect();
        let edit = |n: u8| edits.get(n as usize % edits.len().max(1)).map(|&e| Target::Edit(e));
        let branch = |n: u8| Target::Branch(AUTHORS[n as usize % AUTHORS.len()].1.into());
        let hum = "hum";
        match action {
            Action::HideBranch(n) => drop(self.engine.hide(hum, branch(*n)).unwrap()),
            Action::UnhideBranch(n) => drop(self.engine.unhide(hum, branch(*n)).unwrap()),
            Action::HideEdit(n) => drop(edit(*n).map(|t| self.engine.hide(hum, t).unwrap())),
            Action::UnhideEdit(n) => drop(edit(*n).map(|t| self.engine.unhide(hum, t).unwrap())),
            Action::Yield(n) => {
                let open = self.engine.clashes(&At::merged(self.engine.head()));
                if let Some(c) = open.get(*n as usize % open.len().max(1)) {
                    self.engine.yield_clash("x", c.loser).unwrap();
                }
            }
            Action::Write(w, r, f, changes) => return self.write(*w, r, *f, changes),
            Action::Create(w, r, p, text) => {
                let path = PATHS[*p as usize % PATHS.len()];
                return self.put(*w, r, path, content(text));
            }
            Action::Delete(w, r, f) => {
                let (who, seen) = self.who(*w, r);
                let path = self.pick(&seen, *f)?;
                let read = (!matches!(r, Read::Blind)).then_some(&seen);
                let result = self.engine.delete(&actor(who), &path, read).unwrap();
                return Some(self.wrote(who, r, seen, path, None, result));
            }
            Action::Rename(w, r, f, t) => {
                let (who, seen) = self.who(*w, r);
                let from = self.pick(&seen, *f)?;
                let to = PATHS[*t as usize % PATHS.len()];
                let content = self.engine.render(&seen, &from);
                let read = (!matches!(r, Read::Blind)).then_some(&seen);
                match self.engine.rename(&actor(who), &from, to, read) {
                    Ok(result) => {
                        return Some(self.wrote(who, r, seen, to.into(), content, result));
                    }
                    Err(e) => self.check_blocked(&seen, to, Some(&from), e),
                }
            }
        }
        None
    }

    fn who(&self, w: u8, r: &Read) -> (usize, At) {
        let who = w as usize % AUTHORS.len();
        (who, self.at(who, r))
    }

    fn pick(&self, at: &At, n: u8) -> Option<String> {
        let files = self.engine.files(at);
        files.keys().nth(n as usize % files.len().max(1)).cloned()
    }

    fn write(&mut self, w: u8, r: &Read, f: u8, changes: &[Do]) -> Option<Wrote> {
        let (_, seen) = self.who(w, r);
        let path = self.pick(&seen, f)?;
        let old = self.engine.render(&seen, &path).unwrap();
        let mut lines: Vec<Vec<u8>> = old.split(|&b| b == b'\n').map(Vec::from).collect();
        for change in changes {
            let at = |n: &u8| *n as usize % (lines.len() + 1);
            match change {
                Do::Replace(n, t) if at(n) < lines.len() => {
                    let i = at(n);
                    lines[i] = line(*t);
                }
                Do::Replace(n, t) | Do::Insert(n, t) => lines.insert(at(n), line(*t)),
                Do::Remove(n, count) => {
                    let i = at(n);
                    let end = (i + 1 + *count as usize % 3).min(lines.len());
                    lines.drain(i.min(end)..end);
                }
                Do::Rewrite(text) => lines = text.iter().map(|&n| line(n)).collect(),
                Do::Binary(n) => lines = vec![vec![b'b', 0, b'\n', *n]],
            }
        }
        self.put(w, r, &path, lines.join(&b'\n'))
    }

    fn put(&mut self, w: u8, r: &Read, path: &str, content: Vec<u8>) -> Option<Wrote> {
        let (who, seen) = self.who(w, r);
        let read = (!matches!(r, Read::Blind)).then_some(&seen);
        match self.engine.write(&actor(who), path, &content, read) {
            Ok(result) => Some(self.wrote(who, r, seen, path.into(), Some(content), result)),
            Err(e) => {
                self.check_blocked(&seen, path, None, e);
                None
            }
        }
    }

    /// A refusal is only ever about the author's own copy.
    fn check_blocked(&self, seen: &At, path: &str, moving: Option<&str>, e: Error) {
        assert_eq!(
            e,
            Error::Blocked(path.into()),
            "at {path} in {seen:?}{}",
            story(&self.base, &self.engine)
        );
        let files = self.engine.files(seen);
        let nested = |a: &str, b: &str| a.starts_with(&format!("{b}/"));
        assert!(
            files.keys().any(|p| Some(&p[..]) != moving && (nested(p, path) || nested(path, p)))
        );
    }

    fn wrote(
        &mut self,
        who: usize,
        read: &Read,
        seen: At,
        path: String,
        content: Option<Vec<u8>>,
        result: Written,
    ) -> Wrote {
        self.own[who] = Some(result.next.clone());
        let fresh = matches!(read, Read::Fresh);
        let blind = matches!(read, Read::Blind);
        Wrote { by: actor(who), seen, fresh, blind, path, content, result }
    }
}

pub fn tree(e: &Engine, at: &At) -> std::collections::BTreeMap<String, Vec<u8>> {
    e.files(at).into_keys().map(|p| (p.clone(), e.render(at, &p).unwrap())).collect()
}

/// Is the edit part of what this view is made from?
pub fn in_view(e: &Engine, at: &At, id: Id) -> bool {
    id != 0 && e.status(at, id).unwrap().iter().any(|s| *s != Status::Absent)
}

/// The log in readable form, for failure messages.
pub fn story(base: &Files, e: &Engine) -> String {
    let text = |l: &[u8]| String::from_utf8_lossy(l).escape_debug().to_string();
    let mut out = String::new();
    for (path, content) in base {
        out += &format!("\n  base {path} {:?}", text(content));
    }
    for (i, event) in e.log().iter().enumerate() {
        out += &format!("\n  {} ", i + 1);
        match event {
            Event::Edit(x) => {
                let seen = match &x.seen.view {
                    View::Merged => "merged".to_string(),
                    View::Branch(b) => format!("branch {b}"),
                    View::Set(s) => format!("{s:?}"),
                };
                let (who, seen) = (&x.by.author, format!("{seen}@{}{:?}", x.seen.pos, x.seen.plus));
                out += &format!("{who} {:?} file {} seen {seen}", x.kind, x.file.0);
                for op in &x.ops {
                    let r = |l: &LineRef| format!("{}.{}", l.edit, l.index);
                    let del: Vec<_> = op.delete.iter().map(r).collect();
                    let ins: Vec<_> = op.insert.iter().map(|l| text(l)).collect();
                    out += &format!(" | -{del:?} +{ins:?} after {:?}", op.after.as_ref().map(r));
                }
                out += &format!(" => {:?}", e.status(&At::merged(e.head()), i as Id + 1).unwrap());
            }
            other => out += &format!("{other:?}"),
        }
    }
    let at = At::merged(e.head());
    for (path, file) in e.files(&at) {
        out += &format!(
            "\n  merged {path} (file {}) {:?}",
            file.0,
            text(&e.render(&at, &path).unwrap())
        );
    }
    for c in e.clashes(&at) {
        out +=
            &format!("\n  clash {:?} beat {} {:?} at {}", c.winners, c.loser, c.dependents, c.path);
    }
    out
}

/// `prop_assert!` that tells the story of a session on failure.
#[macro_export]
macro_rules! check {
    ($s:expr, $cond:expr, $($msg:tt)*) => {
        if !$cond {
            let story = $crate::common::story(&$s.base, &$s.engine);
            let msg = format!($($msg)*);
            return Err(proptest::test_runner::TestCaseError::fail(format!("{msg}{story}\n")));
        }
    };
}

/// Keep the full random suffix, with extra weight on histories rare by chance.
pub fn hide_session() -> impl Strategy<Value = (Files, Vec<Action>, u8)> {
    (session(20), 0u8..8).prop_map(|((mut base, mut actions), case)| {
        use Action::*;
        use Read::*;
        let mut prefix = match case {
            0 => {
                base[0].1 = content(&[3, 4, 5]);
                vec![Create(0, Fresh, 0, vec![3, 5]), Create(1, Fresh, 0, vec![3, 4, 5])]
            }
            1 => {
                base[0].1 = content(&[3, 4, 5]);
                vec![
                    Create(0, Fresh, 0, vec![3, 6, 5]),
                    Create(1, Stale(0), 0, vec![3, 6, 5]),
                    Delete(2, Stale(1), 0),
                ]
            }
            2 => vec![Delete(0, Fresh, 1), Rename(1, Fresh, 0, 1)],
            3 => vec![Rename(0, Fresh, 1, 4), Create(1, Fresh, 1, vec![6])],
            4 => {
                base[0].1 = content(&[3, 4, 5]);
                vec![
                    Create(0, Fresh, 0, vec![3, 5]),
                    Create(1, Fresh, 0, vec![3, 4, 6, 5]),
                    Create(2, Stale(1), 0, vec![3, 4, 6, 5]),
                ]
            }
            _ => vec![],
        };
        prefix.append(&mut actions);
        (base, prefix, case)
    })
}
