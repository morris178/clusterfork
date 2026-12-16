//! Small helpers: time, hashes, names, line diffs.

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};
use std::collections::BTreeSet;
use std::ops::Range;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn ago(then: i64) -> String {
    let s = (now_ms() - then).max(0) / 1000;
    match s {
        0..=1 => "just now".into(),
        2..=89 => format!("{s} s ago"),
        90..=5399 => format!("{} min ago", (s + 30) / 60),
        5400..=129_599 => format!("{} h ago", (s + 1800) / 3600),
        _ => format!("{} days ago", (s + 43_200) / 86_400),
    }
}

pub fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex()[..32].to_string()
}

pub fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// A size as people say it.
pub fn bytes(n: u64) -> String {
    match n as f64 / f64::from(1 << 20) {
        mb if mb < 1.0 => "less than 1 MB".into(),
        mb if mb < 1000.0 => format!("{mb:.0} MB"),
        mb => format!("{:.1} GB", mb / 1024.0),
    }
}

/// The beginning of a long sentence.
pub fn short(text: &str) -> String {
    let short: String = text.chars().take(70).collect();
    if short.len() < text.len() { format!("{}...", short.trim_end()) } else { short }
}

/// A readable branch name from the first words of a prompt.
pub fn slug(prompt: &str) -> Option<String> {
    const SKIP: &[&str] = &[
        "a", "an", "and", "are", "as", "at", "be", "can", "could", "do", "for", "from", "hey",
        "hi", "i", "in", "is", "it", "its", "just", "let", "lets", "me", "my", "need", "of", "on",
        "or", "our", "please", "should", "so", "some", "that", "the", "their", "then", "there",
        "this", "to", "want", "we", "which", "will", "with", "would", "you", "your", "task",
        "project", "repo", "here", "same", "time",
    ];
    // Wrappers such as "[T3 Code: ...]" or "<system...>" say nothing about the work.
    let line = prompt.lines().map(str::trim).find(|l| {
        l.chars().any(char::is_alphabetic) && !l.starts_with('[') && !l.starts_with('<')
    })?;
    let mut out = String::new();
    // Long paths and links make bad names.
    let plain = line.split_whitespace().filter(|w| w.matches('/').count() < 2);
    let words = plain.flat_map(|w| w.split(|c: char| !c.is_alphanumeric()));
    let words = words.filter(|w| !w.is_empty());
    for word in words.map(str::to_lowercase).filter(|w| !SKIP.contains(&w.as_str())).take(4) {
        if !out.is_empty() && out.len() + word.len() > 28 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.extend(word.chars().take(20));
    }
    (!out.is_empty()).then_some(out)
}

/// Names for the work a prompt describes, with the sentence each comes from. What follows "Your
/// part:" or "Your task is" goes first, the rest is in order.
pub fn tasks(prompt: &str) -> Vec<(String, String)> {
    let lines = prompt.lines().map(str::trim).filter(|l| !l.starts_with(['[', '<']));
    let mut text = lines.collect::<Vec<_>>().join("\n");
    for end in [". ", ": ", "! ", "? ", "; "] {
        text = text.replace(end, "\n");
    }
    let mut first = Vec::new();
    let mut rest = Vec::new();
    let mut announced = false;
    for line in text.lines().map(str::trim) {
        let line = match after_your(line) {
            Some(more) => {
                announced = true;
                more
            }
            None => line,
        };
        let Some(name) = slug(line) else { continue };
        let to = if announced && first.is_empty() { &mut first } else { &mut rest };
        announced = false;
        to.push((name, line.trim_end_matches([':', '.']).to_string()));
        if rest.len() > 8 {
            break;
        }
    }
    first.append(&mut rest);
    first
}

/// The rest of a sentence such as "Your part is the start page".
fn after_your(line: &str) -> Option<&str> {
    const WHAT: &[&str] =
        &["part", "task", "job", "area", "scope", "role", "focus", "assignment", "responsibility"];
    let at = line.to_ascii_lowercase().find("your ")?;
    let rest = &line[at + 5..];
    let end = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
    if !WHAT.contains(&rest[..end].to_ascii_lowercase().as_str()) {
        return None;
    }
    let rest = rest[end..].trim_start_matches([':', ' ', '-']);
    Some(["is to ", "is ", "will be "].iter().find_map(|w| rest.strip_prefix(w)).unwrap_or(rest))
}

/// The name and sentence that tell this prompt apart: prompts often start with the same
/// instructions, which `said` by others don't count.
pub fn task(
    prompt: &str,
    said: &BTreeSet<String>,
    taken: &BTreeSet<String>,
) -> Option<(String, String)> {
    let tasks = tasks(prompt);
    let mut free = tasks.iter().filter(|(n, _)| !taken.contains(n));
    let own = free.clone().find(|(n, _)| !said.contains(n)).or(free.next()).or(tasks.first())?;
    Some((unique(&own.0, taken), own.1.clone()))
}

pub fn unique(name: &str, taken: &BTreeSet<String>) -> String {
    if !taken.contains(name) {
        return name.into();
    }
    (2..).map(|n| format!("{name}-{n}")).find(|n| !taken.contains(n)).expect("endless")
}

/// A word as a shell takes it.
pub fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "_-./:".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.into();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// Lines as the engine splits them: "a\nb\n" is a, b and an empty last line.
pub fn lines(content: &[u8]) -> Vec<&[u8]> {
    content.split(|&b| b == b'\n').collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

pub fn hunks(old: &[&[u8]], new: &[&[u8]]) -> Vec<Hunk> {
    let tail = usize::from(!old.is_empty() && old.last() == new.last());
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    let until = Instant::now() + Duration::from_millis(300);
    let mut out: Vec<Hunk> = Vec::new();
    for op in capture_diff_slices_deadline(Algorithm::Myers, old, new, Some(until)) {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        match out.last_mut() {
            Some(h) if h.old.end == o.start && h.new.end == n.start => {
                (h.old.end, h.new.end) = (o.end, n.end);
            }
            _ => out.push(Hunk { old: o, new: n }),
        }
    }
    out
}

/// How many lines differ, as a distance between two versions.
pub fn distance(a: &[u8], b: &[u8]) -> usize {
    if a == b {
        return 0;
    }
    hunks(&lines(a), &lines(b)).iter().map(|h| h.old.len() + h.new.len()).sum()
}

/// What an Edit tool call does to a text. `None` if it would be refused.
pub fn apply_edit(text: &[u8], old: &[u8], new: &[u8], all: bool) -> Option<Vec<u8>> {
    if old.is_empty() {
        return None;
    }
    let found: Vec<usize> = memchr::memmem::find_iter(text, old).collect();
    if found.is_empty() || (found.len() > 1 && !all) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() + new.len());
    let mut at = 0;
    for i in found {
        out.extend_from_slice(&text[at..i]);
        out.extend_from_slice(new);
        at = i + old.len();
    }
    out.extend_from_slice(&text[at..]);
    Some(out)
}

/// Both sides' changes to `base`, or `None` where they touch the same place.
pub fn merge3(base: &[u8], ours: &[u8], theirs: &[u8]) -> Option<Vec<u8>> {
    if ours == theirs || theirs == base {
        return Some(ours.to_vec());
    }
    if ours == base {
        return Some(theirs.to_vec());
    }
    let (b, o, t) = (lines(base), lines(ours), lines(theirs));
    let side = |s: &[&[u8]]| -> Vec<(Range<usize>, Vec<Vec<u8>>)> {
        let text = |r: Range<usize>| s[r].iter().map(|l| l.to_vec()).collect();
        hunks(&b, s).into_iter().map(|h| (h.old, text(h.new))).collect()
    };
    let mut all = side(&o);
    all.extend(side(&t));
    all.sort_by_key(|(r, _)| (r.start, r.end));
    all.dedup();
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut at = 0;
    for (i, (range, text)) in all.iter().enumerate() {
        let same_spot = i > 0 && all[i - 1].0.start == range.start;
        if range.start < at || same_spot {
            return None;
        }
        out.extend(b[at..range.start].iter().map(|l| l.to_vec()));
        out.extend(text.iter().cloned());
        at = range.end;
    }
    out.extend(b[at..].iter().map(|l| l.to_vec()));
    Some(out.join(&b'\n'))
}

/// The change from `base` to `new`, made to `now` even where that has other lines by now.
pub fn impose(base: &[u8], new: &[u8], now: &[u8]) -> Vec<u8> {
    let (b, n, o) = (lines(base), lines(new), lines(now));
    let others = hunks(&b, &o);
    let place = |at: usize, end: bool| {
        let mut shift = 0;
        for h in &others {
            if at <= h.old.start {
                break;
            }
            if at < h.old.end {
                return if end { h.new.end } else { h.new.start };
            }
            shift = h.new.end as isize - h.old.end as isize;
        }
        at.saturating_add_signed(shift)
    };
    let mut out: Vec<&[u8]> = Vec::new();
    let mut done = 0;
    for h in hunks(&b, &n) {
        let start = place(h.old.start, false).max(done);
        out.extend(&o[done..start]);
        out.extend(&n[h.new]);
        done = place(h.old.end, true).max(start);
    }
    out.extend(&o[done..]);
    out.join(&b'\n')
}

pub fn show(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end();
    if text.chars().count() > 160 {
        return text.chars().take(157).chain("...".chars()).collect();
    }
    text.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        let s = |p| slug(p).unwrap();
        assert_eq!(s("Add a quantity field to the cart, please"), "add-quantity-field-cart");
        assert_eq!(
            s("[T3 Code: the agent sent this]\n\nFix rounding in price.py"),
            "fix-rounding-price-py"
        );
        assert_eq!(slug("  \n?"), None);
        let mut taken = BTreeSet::new();
        for want in ["use-edit-tool", "store-money-cents", "use-edit-tool-2"] {
            let got = task("Use the Edit tool. Store money as cents", &BTreeSet::new(), &taken)
                .unwrap()
                .0;
            assert_eq!(got, want);
            taken.insert(got);
        }
    }

    #[test]
    fn names_for_work() {
        let same = "The app in /home/x/code/app is ported to Next.js here. Four agents do this. ";
        let a = format!("{same}Your part: the tasks page: app/tasks/page.tsx with lib/tasks.ts.");
        let name = |p: &str| task(p, &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(name(&a), ("tasks-page".into(), "the tasks page".into()));
        assert_eq!(name("Your task is to fix the login. Be quick.").0, "fix-login");
        assert_eq!(name("# Task\n\nFix the login").0, "fix-login");
        assert_eq!(name("Clean up your part of the code").0, "code");
        let said = tasks(same).into_iter().map(|t| t.0).collect();
        let b = format!("{same}Build the start page.");
        assert_eq!(task(&b, &said, &BTreeSet::new()).unwrap().0, "build-start-page");
        assert_eq!(task(same, &said, &BTreeSet::new()).unwrap().0, "app-ported-next-js");
    }

    #[test]
    fn merging() {
        let m = |b: &str, o: &str, t: &str| {
            merge3(b.as_bytes(), o.as_bytes(), t.as_bytes()).map(|v| String::from_utf8(v).unwrap())
        };
        assert_eq!(m("a\nb\nc\nd\n", "A\nb\nc\nd\n", "a\nb\nc\nD\n").unwrap(), "A\nb\nc\nD\n");
        assert_eq!(m("a\nb\n", "a\nx\n", "a\ny\n"), None);
        assert_eq!(m("a\nb\n", "a\nx\n", "a\nx\n").unwrap(), "a\nx\n");
        assert_eq!(m("a\nb\nc\n", "a\nc\n", "a\nb\nc\nd\n").unwrap(), "a\nc\nd\n");
    }

    #[test]
    fn edits() {
        assert_eq!(apply_edit(b"a b a", b"b", b"c", false).unwrap(), b"a c a");
        assert_eq!(apply_edit(b"a b a", b"a", b"c", false), None);
        assert_eq!(apply_edit(b"a b a", b"a", b"c", true).unwrap(), b"c b c");
    }
}
