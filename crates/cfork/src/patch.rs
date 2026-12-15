//! The patches of Codex's `apply_patch`, read and applied as Codex 0.177 does it.
//!
//! Codex looks at all files of a patch before it writes the first. If the lines of one are not
//! there, it refuses the patch and no hook hears of that.

use crate::util;
use std::ops::Range;

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const ADD: &str = "*** Add File: ";
const DELETE: &str = "*** Delete File: ";
const UPDATE: &str = "*** Update File: ";
const MOVE: &str = "*** Move to: ";
const LAST: &str = "*** End of File";

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Add(String),
    Delete,
    /// Lines with `@@`, ` `, `-` and `+`, as they are in the patch.
    Update(String),
}

/// What a patch does to one file.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// As the patch has it: absolute, or relative to the directory of the call.
    pub path: String,
    pub to: Option<String>,
    pub what: What,
}

/// The files of a patch, and where in the command the patch is.
pub fn read(command: &str) -> Option<(Vec<Piece>, Range<usize>)> {
    let start = command.find(BEGIN)?;
    let mut pieces: Vec<Piece> = Vec::new();
    let mut at = start;
    for (i, raw) in command[start..].split_inclusive('\n').enumerate() {
        at += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let head = line.trim();
        let new = |path: &str, what| Piece { path: path.trim().into(), to: None, what };
        if i == 0 {
            continue;
        } else if head == END {
            let end = at - (raw.len() - raw.trim_end().len());
            return (!pieces.is_empty()).then_some((pieces, start..end));
        } else if let Some(path) = head.strip_prefix(ADD) {
            pieces.push(new(path, What::Add(String::new())));
        } else if let Some(path) = head.strip_prefix(DELETE) {
            pieces.push(new(path, What::Delete));
        } else if let Some(path) = head.strip_prefix(UPDATE) {
            pieces.push(new(path, What::Update(String::new())));
        } else if let Some(piece) = pieces.last_mut() {
            match &mut piece.what {
                What::Add(text) => {
                    text.push_str(line.strip_prefix('+')?);
                    text.push('\n');
                }
                What::Update(body) => match head.strip_prefix(MOVE) {
                    Some(to) if body.is_empty() => piece.to = Some(to.trim().into()),
                    _ => {
                        body.push_str(line);
                        body.push('\n');
                    }
                },
                What::Delete if head.is_empty() => {}
                What::Delete => return None,
            }
        } else if !head.is_empty() && !head.starts_with("*** Environment ID: ") {
            return None;
        }
    }
    None
}

/// The reverse of `read`.
pub fn write(pieces: &[Piece]) -> String {
    let mut out = format!("{BEGIN}\n");
    for p in pieces {
        match &p.what {
            What::Add(text) => {
                out.push_str(&format!("{ADD}{}\n", p.path));
                text.lines().for_each(|l| out.push_str(&format!("+{l}\n")));
            }
            What::Delete => out.push_str(&format!("{DELETE}{}\n", p.path)),
            What::Update(body) => {
                out.push_str(&format!("{UPDATE}{}\n", p.path));
                if let Some(to) = &p.to {
                    out.push_str(&format!("{MOVE}{to}\n"));
                }
                out.push_str(body);
            }
        }
    }
    out + END
}

#[derive(Default)]
struct Chunk<'a> {
    /// A line above the place, after `@@`.
    below: Option<&'a str>,
    old: Vec<&'a str>,
    new: Vec<&'a str>,
    /// Positions in `old` and `new` of lines that stay.
    kept: Vec<(usize, usize)>,
    last: bool,
}

fn chunks(body: &str) -> Option<Vec<Chunk<'_>>> {
    let mut out: Vec<Chunk> = Vec::new();
    for line in body.lines() {
        let head = line.trim_end();
        if head == "@@" || head.starts_with("@@ ") {
            out.push(Chunk { below: head.strip_prefix("@@ "), ..Chunk::default() });
            continue;
        }
        if out.is_empty() {
            out.push(Chunk::default());
        }
        let chunk = out.last_mut()?;
        if head == LAST {
            chunk.last = true;
        } else if let Some(l) = line.strip_prefix('+') {
            chunk.new.push(l);
        } else if let Some(l) = line.strip_prefix('-') {
            chunk.old.push(l);
        } else {
            let l = if line.is_empty() { line } else { line.strip_prefix(' ')? };
            chunk.kept.push((chunk.old.len(), chunk.new.len()));
            chunk.old.push(l);
            chunk.new.push(l);
        }
    }
    Some(out)
}

/// What an update makes of a text, or `None` if Codex would refuse it.
pub fn apply(body: &str, text: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(text).ok()?;
    let whole: Vec<&str> = text.split_inclusive('\n').collect();
    let lines: Vec<&str> =
        whole.iter().map(|l| l.trim_end_matches('\n').trim_end_matches('\r')).collect();
    let mut changes: Vec<(Range<usize>, Vec<&str>)> = Vec::new();
    let mut at = 0;
    for mut c in chunks(body)? {
        if let Some(line) = c.below {
            at = find(&lines, &[line], at, false)? + 1;
        }
        if c.old.is_empty() {
            changes.push((lines.len()..lines.len(), c.new));
            continue;
        }
        let mut found = find(&lines, &c.old, at, c.last);
        // An empty line at the end can stand for the end of the file.
        if found.is_none() && c.old.last() == Some(&"") {
            c.old.pop();
            c.new.pop_if(|l| l.is_empty());
            found = find(&lines, &c.old, at, c.last);
        }
        let start = found?;
        let (mut old, mut new) = (0, 0);
        c.kept.retain(|k| k.0 < c.old.len() && k.1 < c.new.len());
        for (i, j) in c.kept.into_iter().chain([(c.old.len(), c.new.len())]) {
            if old != i || new != j {
                changes.push((start + old..start + i, c.new[new..j].to_vec()));
            }
            (old, new) = (i + 1, j + 1);
        }
        at = start + c.old.len();
    }
    changes.sort_by_key(|c| c.0.start);
    let end = if whole.first().is_some_and(|l| l.ends_with("\r\n")) { "\r\n" } else { "\n" };
    let mut out = String::new();
    let mut done = 0;
    for (range, new) in changes {
        if range.start < done {
            return None;
        }
        out.extend(whole[done..range.start].iter().copied());
        if !new.is_empty() && !out.is_empty() && !out.ends_with('\n') {
            out.push_str(end);
        }
        new.iter().for_each(|l| out.extend([*l, end]));
        done = range.end;
    }
    out.extend(whole[done..].iter().copied());
    Some(out.into_bytes())
}

/// Where the lines are, at or after `from`: exactly, or else more and more roughly.
fn find(lines: &[&str], wanted: &[&str], from: usize, last: bool) -> Option<usize> {
    let end = lines.len().checked_sub(wanted.len())?;
    let from = if last { end.max(from) } else { from };
    let ways: [fn(&str) -> String; 4] =
        [|l| l.into(), |l| l.trim_end().into(), |l| l.trim().into(), plain];
    ways.iter().find_map(|way| {
        let wanted: Vec<String> = wanted.iter().map(|l| way(l)).collect();
        (from..=end).find(|&i| wanted.iter().zip(&lines[i..]).all(|(w, l)| *w == way(l)))
    })
}

/// Typographic dashes, quotes and spaces as on a keyboard.
fn plain(line: &str) -> String {
    let one = |c| match c {
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{2018}'..='\u{201b}' => '\'',
        '\u{201c}'..='\u{201f}' => '"',
        '\u{a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        c => c,
    };
    line.trim().chars().map(one).collect()
}

/// The lines of an update that turns one text into the other.
pub fn between(old: &[u8], new: &[u8]) -> Option<String> {
    const AROUND: usize = 3;
    let (a, b) = (std::str::from_utf8(old).ok()?, std::str::from_utf8(new).ok()?);
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let bytes = |l: &[&'_ str]| l.iter().map(|l| l.as_bytes().to_vec()).collect::<Vec<_>>();
    let (x, y) = (bytes(&a), bytes(&b));
    let (x, y): (Vec<&[u8]>, Vec<&[u8]>) =
        (x.iter().map(|l| &l[..]).collect(), y.iter().map(|l| &l[..]).collect());
    let line = |out: &mut String, sign: char, l: &str| {
        out.push(sign);
        out.push_str(l);
        out.push('\n');
    };
    let mut out = String::new();
    let mut done = 0;
    let hunks = util::hunks(&x, &y);
    for (i, h) in hunks.iter().enumerate() {
        let start = h.old.start.saturating_sub(AROUND).max(done);
        if i == 0 || start > done {
            out.push_str("@@\n");
        }
        a[start..h.old.start].iter().for_each(|l| line(&mut out, ' ', l));
        a[h.old.clone()].iter().for_each(|l| line(&mut out, '-', l));
        b[h.new.clone()].iter().for_each(|l| line(&mut out, '+', l));
        let next = hunks.get(i + 1).map_or(a.len(), |n| n.old.start);
        done = (h.old.end + AROUND).min(next);
        a[h.old.end..done].iter().for_each(|l| line(&mut out, ' ', l));
    }
    if !hunks.is_empty() && apply(&out, old).is_some_and(|t| t == new) {
        return Some(out);
    }
    // The same lines occur more than once, or nothing changes.
    let mut out = String::from("@@\n");
    a.iter().for_each(|l| line(&mut out, '-', l));
    b.iter().for_each(|l| line(&mut out, '+', l));
    (!a.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = "*** Begin Patch\n*** Update File: src/a.py\n@@\n-    return 1\n+    return 10\n*** Add File: src/c.py\n+C = 3\n*** Delete File: src/old.txt\n*** Update File: src/b.py\n*** Move to: src/bb.py\n@@\n-B = 1\n+B = 2\n*** End Patch";

    fn made(body: &str, text: &str) -> Option<String> {
        apply(body, text.as_bytes()).map(|t| String::from_utf8(t).unwrap())
    }

    #[test]
    fn a_patch_of_codex() {
        let (pieces, range) = read(REAL).unwrap();
        assert_eq!(range, 0..REAL.len());
        assert_eq!(write(&pieces), REAL);
        let names: Vec<&str> = pieces.iter().map(|p| &p.path[..]).collect();
        assert_eq!(names, ["src/a.py", "src/c.py", "src/old.txt", "src/b.py"]);
        assert_eq!(pieces[1].what, What::Add("C = 3\n".into()));
        assert_eq!(pieces[3].to.as_deref(), Some("src/bb.py"));
        let What::Update(body) = &pieces[0].what else { panic!() };
        let text = "def one():\n    return 1\n\n\ndef two():\n    return 2\n";
        assert_eq!(made(body, text).unwrap(), text.replace("return 1\n", "return 10\n"));
        assert_eq!(made(body, "def one():\n    return 5\n"), None);
    }

    #[test]
    fn a_patch_inside_a_shell_command() {
        let command = format!("apply_patch <<\"EOF\"\n{REAL}\nEOF\n");
        let (pieces, range) = read(&command).unwrap();
        assert_eq!(&command[range], REAL);
        assert_eq!(pieces.len(), 4);
        assert_eq!(read("echo '*** Begin Patch'"), None);
    }

    #[test]
    fn places_are_found_as_codex_finds_them() {
        let text = "class A:\n    def go(self):\n        pass\n\nclass B:\n    def go(self):\n        pass\n";
        let body = "@@ class B:\n     def go(self):\n-        pass\n+        return 1\n";
        assert!(
            made(body, text).unwrap().ends_with("class B:\n    def go(self):\n        return 1\n")
        );
        // Each place is looked for after the one before.
        let body = "@@\n-        pass\n+        a\n@@\n-        pass\n+        b\n";
        let both = made(body, text).unwrap();
        assert!(both.find("        a\n").unwrap() < both.find("        b\n").unwrap());
        // Other spaces are forgiven, and the lines that stay keep theirs.
        assert_eq!(
            made("@@\n x = 1\n-y = 2\n+y = 3\n", "  x = 1\ny = 2  \n").unwrap(),
            "  x = 1\ny = 3\n"
        );
        assert_eq!(made("@@\n+end\n", "a\n").unwrap(), "a\nend\n");
        assert_eq!(made("@@\n-a\n+b\n*** End of File\n", "a\nc\na\n").unwrap(), "a\nc\nb\n");
        assert_eq!(made("@@\n-a\n+b\n", "x\r\na\r\n").unwrap(), "x\r\nb\r\n");
    }

    #[test]
    fn any_change_can_be_said_as_a_patch() {
        let texts = [
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\n",
            "a\nB\nc\nd\ne\nf\ng\nh\ni\nJ\nk\nl\n",
            "x\nx\nx\nx\nx\nx\nx\nx\nx\nx\n",
            "x\nx\nx\nx\nx\nx\nx\nx\ny\nx\nx\n",
            "a\n",
        ];
        for a in texts {
            for b in texts {
                let body = between(a.as_bytes(), b.as_bytes()).unwrap();
                assert_eq!(made(&body, a).as_deref(), Some(b), "{a:?} to {b:?}: {body}");
            }
        }
    }
}
