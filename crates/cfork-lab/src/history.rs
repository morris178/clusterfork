//! Reads the commits of a repository with Git.

use crate::code::kind;
use crate::found::{Line, lines_of};
use crate::util::{hunks, lines};
use anyhow::{Context, Result, ensure};
use cfork_core::FileId;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// The files of a commit by path, with what Git calls their content.
pub type Tree = BTreeMap<String, String>;

pub struct History {
    repo: String,
    git: RefCell<(Child, ChildStdin, BufReader<ChildStdout>)>,
    texts: RefCell<HashMap<String, Option<String>>>,
}

pub struct Change {
    pub before: Tree,
    pub after: Tree,
    /// The code that it changed, with the lines that are new.
    pub files: BTreeMap<String, BTreeSet<usize>>,
}

pub fn numbered(tree: &Tree) -> BTreeMap<String, FileId> {
    tree.keys().enumerate().map(|(n, path)| (path.clone(), FileId(n as u32))).collect()
}

pub fn ending(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |p| p.1)
}

impl History {
    pub fn new(repo: &str) -> Result<History> {
        let mut git = Command::new("git")
            .args(["-C", repo, "cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let to = git.stdin.take().context("no input")?;
        let from = BufReader::new(git.stdout.take().context("no output")?);
        let texts = RefCell::default();
        Ok(History { repo: repo.into(), git: RefCell::new((git, to, from)), texts })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("git").args(["-C", &self.repo]).args(args).output()?;
        ensure!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The newest ones with one parent.
    pub fn commits(&self, count: usize) -> Result<Vec<String>> {
        let count = format!("-{count}");
        let all = self.git(&["rev-list", "--no-merges", "--min-parents=1", &count, "HEAD"])?;
        Ok(all.lines().map(String::from).collect())
    }

    fn tree(&self, commit: &str) -> Result<Tree> {
        let all = self.git(&["ls-tree", "-r", "-z", commit])?;
        let one = |line: &str| {
            let (about, path) = line.split_once('\t')?;
            let mut about = about.split(' ').skip(1);
            (about.next()? == "blob").then(|| Some((path.into(), about.next()?.into())))?
        };
        Ok(all.split('\0').filter_map(one).collect())
    }

    pub fn change(&self, commit: &str) -> Result<Option<Change>> {
        let (before, after) = (self.tree(&format!("{commit}^"))?, self.tree(commit)?);
        let is_new = |(path, id): &(&String, &String)| {
            kind(path).is_some() && before.get(*path) != Some(*id)
        };
        let mut files = BTreeMap::new();
        for (path, id) in after.iter().filter(is_new) {
            let Some(new) = self.text(id) else { continue };
            let old = before.get(path).and_then(|id| self.text(id)).unwrap_or_default();
            let hunks = hunks(&lines(old.as_bytes()), &lines(new.as_bytes()));
            files.insert(path.clone(), hunks.into_iter().flat_map(|h| h.new).collect());
        }
        Ok((!files.is_empty()).then_some(Change { before, after, files }))
    }

    /// `None` for what is no text, or so large that nobody wrote it.
    pub fn text(&self, id: &String) -> Option<String> {
        if let Some(known) = self.texts.borrow().get(id) {
            return known.clone();
        }
        let text = self.read(id).ok().flatten();
        self.texts.borrow_mut().insert(id.clone(), text.clone());
        text
    }

    fn read(&self, id: &str) -> Result<Option<String>> {
        let (_, to, from) = &mut *self.git.borrow_mut();
        writeln!(to, "{id}")?;
        to.flush()?;
        let mut head = String::new();
        from.read_line(&mut head)?;
        let size: usize = head.trim().rsplit(' ').next().context("no size")?.parse()?;
        let mut text = vec![0; size + 1];
        from.read_exact(&mut text)?;
        text.pop();
        let is_text = size < 1 << 20 && !text.contains(&0);
        Ok(is_text.then(|| String::from_utf8_lossy(&text).into_owned()))
    }
}

impl Drop for History {
    fn drop(&mut self) {
        let _ = self.git.get_mut().0.kill();
        let _ = self.git.get_mut().0.wait();
    }
}

impl Change {
    /// The new lines of all files but one, as work of others.
    pub fn lines_without(&self, history: &History, path: &str) -> Vec<Line> {
        let mut out = Vec::new();
        for (n, (file, new)) in self.files.iter().enumerate().filter(|(_, f)| f.0 != path) {
            let text = history.text(&self.after[file]).unwrap_or_default();
            let edit = |line| new.contains(&line).then_some(n as u64 + 1);
            out.extend(lines_of(file, text.as_bytes(), edit));
        }
        out
    }
}
