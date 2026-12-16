//! Whether the app works. `cfork dev` reads what its server prints and asks it for pages after a
//! change; the daemon finds out whose change broke it and tells them, once, until it works again.

use crate::agents::{Issue, Item};
use crate::core::{Core, UNATTRIBUTED};
use crate::program::Fault;
use crate::util::{self, ago};
use cfork_core::{At, Engine, Event, Id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// An agent's change often takes several steps. What is in order again by then was no problem.
const GRACE: i64 = 2500;
/// Pages that somebody looked at this recently are asked for after a change.
const RECENT: i64 = 10 * 60 * 1000;
/// An error that only a browser shows counts as gone if it doesn't come back this long after its
/// file changed.
const QUIET: i64 = 10_000;
/// After so long an error that no page can show again is forgotten.
const FADES: i64 = 300_000;

type Names = BTreeSet<String>;

/// What somebody has to repair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Broken {
    /// What a server prints or answers.
    #[default]
    Server,
    /// The program cannot be built. Over with the next build that works.
    Build,
    /// It ended by itself, and not well. Over when it runs again.
    Crash,
}

/// One thing that is broken, as a server sees it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trouble {
    #[serde(default)]
    kind: Broken,
    /// Lines of code below the message.
    #[serde(default)]
    more: Vec<String>,
    /// The file with the error, or the page that fails.
    pub what: String,
    /// 0 for a page.
    pub line: usize,
    pub text: String,
    /// What to ask for to see it. One error can break many pages.
    pages: Names,
    at: At,
    /// Log position when the first of them last worked.
    good: Option<Id>,
    /// Authors of the line, where the view is not a plain position in the log.
    by: Option<Names>,
    /// Authors of what was published right before.
    before: Names,
    since: i64,
    last: i64,
    /// Our own request shows it too, so that it can also tell when it is over.
    repeats: bool,
    /// When its file changed after that.
    touched: Option<i64>,
    /// All its messages so far. Two errors in one file take turns.
    known: BTreeSet<String>,
}

#[derive(Default)]
struct Page {
    good: Option<Id>,
    seen: i64,
}

/// Which `cfork dev` it is, for those who hear from it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Server {
    #[serde(rename = "server")]
    pub id: String,
    pub view: String,
    pub port: u16,
    /// Something to build and start, which need not listen on that port.
    #[serde(default)]
    pub program: bool,
    /// Whose branch runs it, if it has data of its own. Then it is nobody else's app.
    pub owner: Option<String>,
}

/// What one `cfork dev` knows.
pub struct Health {
    pub troubles: BTreeMap<String, Trouble>,
    from: Server,
    root: PathBuf,
    at: At,
    authors: Names,
    published: i64,
    vite: bool,
    /// A message without a place so far, and whether one has been found.
    message: Option<(String, i64, bool)>,
    /// A place without a message.
    place: Option<(String, usize, String, i64)>,
    /// Since when what React says about hydration is being printed.
    hydration: Option<i64>,
    pages: BTreeMap<String, Page>,
    /// A page that failed without saying where.
    failed: Option<(String, i64)>,
    /// Own requests, to tell their lines in the output from other people's.
    asked: BTreeMap<String, i64>,
    wanted: BTreeSet<String>,
    due: i64,
    asking: bool,
    ask: Sender<Vec<String>>,
    /// Troubles that were let go without anything having shown that they are over.
    faded: Names,
    reported: Option<Value>,
}

impl Health {
    /// `answer` gets the status of each page asked for; `None` if there was no answer.
    pub fn new(
        from: Server,
        root: PathBuf,
        at: At,
        answer: impl Fn(String, Option<u16>) + Send + 'static,
    ) -> Health {
        let (ask, jobs) = channel();
        let (port, restarts) = (from.port, from.program);
        std::thread::spawn(move || requests(port, restarts, &jobs, &answer));
        Health {
            troubles: BTreeMap::new(),
            from,
            root,
            at,
            authors: Names::new(),
            published: 0,
            vite: false,
            message: None,
            place: None,
            hydration: None,
            pages: BTreeMap::new(),
            failed: None,
            asked: BTreeMap::new(),
            // Whether it works now, to know later what broke it.
            wanted: ["/".to_string()].into(),
            due: 0,
            asking: false,
            ask,
            faded: Names::new(),
            reported: None,
        }
    }

    /// After new files were put in place.
    pub fn published(&mut self, paths: &Names, at: At, authors: Names) {
        let now = util::now_ms();
        (self.at, self.authors, self.published) = (at, authors, now);
        self.message = None;
        for t in self.troubles.values_mut() {
            // Without a page that fails, only its not coming back says that it is over.
            if paths.contains(&t.what) || t.pages.is_empty() {
                t.touched = Some(now);
            }
            self.wanted.extend(t.pages.iter().filter(|p| may_ask(p)).cloned());
        }
        self.want_pages(now);
        if self.vite {
            // It looks at a module only when asked for it.
            let modules = paths.iter().filter(|p| is_module(p)).take(8);
            let modules: Vec<_> = modules.map(|p| self.module(p)).collect();
            self.wanted.extend(modules);
        }
        self.due = now + 200;
    }

    /// What a build found, or that it went well. `good` is the last position that could be built.
    pub fn built(
        &mut self,
        faults: Vec<Fault>,
        at: At,
        good: Option<Id>,
        projection: Option<&Engine>,
    ) {
        self.now(Broken::Build, faults, at, good, projection);
    }

    /// What a program died of, or that it runs.
    pub fn crashed(
        &mut self,
        fault: Option<Fault>,
        at: At,
        good: Option<Id>,
        projection: Option<&Engine>,
    ) {
        self.now(Broken::Crash, fault.into_iter().collect(), at, good, projection);
    }

    /// These and no others of their kind. One that was there before keeps its age.
    fn now(
        &mut self,
        kind: Broken,
        faults: Vec<Fault>,
        at: At,
        good: Option<Id>,
        projection: Option<&Engine>,
    ) {
        let time = util::now_ms();
        let key = |f: &Fault| match (&f.path[..], kind) {
            ("", Broken::Build) => "the build".to_string(),
            ("", _) => "the program".to_string(),
            (path, _) => path.to_string(),
        };
        let keys: Names = faults.iter().map(key).collect();
        self.troubles.retain(|what, t| t.kind != kind || keys.contains(what));
        for fault in faults {
            let what = key(&fault);
            let by = projection.filter(|_| fault.line > 0);
            let by = by.map(|e| authors_in(e, &what, fault.line));
            let t = self.troubles.entry(what.clone()).or_insert(Trouble {
                kind,
                more: vec![],
                what,
                line: fault.line,
                text: String::new(),
                pages: Names::new(),
                at: at.clone(),
                good,
                by,
                before: Names::new(),
                since: time,
                last: time,
                repeats: true,
                touched: None,
                known: BTreeSet::new(),
            });
            (t.kind, t.last, t.repeats) = (kind, time, true);
            if t.known.insert(alike(&fault.text)) {
                (t.line, t.text, t.more) = (fault.line, fault.text, fault.more);
                t.at = at.clone();
            }
        }
    }

    /// A program started anew, with what there was when its build began. It may be a server.
    pub fn restarted(&mut self, at: At) {
        let now = util::now_ms();
        self.at = at;
        let failing = self.troubles.values().flat_map(|t| &t.pages);
        self.wanted.extend(failing.filter(|p| may_ask(p)).cloned());
        self.want_pages(now);
        self.due = now + 200;
    }

    fn want_pages(&mut self, now: i64) {
        self.wanted.insert("/".into());
        let mut recent: Vec<_> =
            self.pages.iter().filter(|(p, s)| now - s.seen < RECENT && may_ask(p)).collect();
        recent.sort_by_key(|(_, s)| -s.seen);
        self.wanted.extend(recent.iter().take(3).map(|(p, _)| p.to_string()));
    }

    /// What was shown since this position lacked something that comes only now.
    pub fn unsure_since(&mut self, pos: Id) {
        let goods = self.pages.values_mut().filter_map(|p| p.good.as_mut());
        goods.for_each(|good| *good = pos.min(*good));
    }

    /// Positions start anew in another log.
    pub fn new_log(&mut self) {
        self.pages.values_mut().for_each(|p| p.good = None);
        self.troubles.values_mut().for_each(|t| t.good = None);
    }

    /// The daemon may have been replaced and know nothing.
    pub fn report_again(&mut self) {
        self.reported = None;
    }

    fn module(&self, path: &str) -> String {
        format!("/@fs{}/{path}", self.root.display())
    }

    /// One line of the server's output. `has` says which files the view has.
    pub fn line(
        &mut self,
        line: &str,
        time: i64,
        has: &dyn Fn(&str) -> bool,
        projection: Option<&Engine>,
    ) {
        if let Some((get, page, status)) = request(line) {
            let ours = get && self.asked.remove(&page).is_some_and(|t| time - t < 30_000);
            if !ours {
                self.answered(&page, status, false, time);
                if get && status >= 500 && may_ask(&page) {
                    self.wanted.insert(page);
                }
            }
            return;
        }
        let lower = line.to_lowercase();
        self.vite |= lower.contains("[vite]") || lower.contains("vite v");
        if HYDRATION.iter().any(|h| lower.contains(h)) {
            (self.hydration, self.message, self.place) = (Some(time), None, None);
            return;
        }
        if self.hydration.is_some_and(|t| time - t < 1000 && explains(line)) {
            return;
        }
        self.hydration = None;
        // What React draws of its components names some that have "Error" in their names.
        if excerpt(line) || line.trim_start_matches(['+', '-', ' ']).starts_with('<') {
            return;
        }
        let frame = line.trim_start().starts_with("at ");
        const BAD: [&str; 7] =
            ["error", "failed", "⨯", "✘", "exception", "can't resolve", "cannot find"];
        let bad = BAD.iter().any(|b| lower.contains(b));
        let short = |s: &str| {
            let s = s.trim().trim_start_matches(['⨯', '✘', ' ']);
            let s = s.strip_prefix("(client)").or(s.strip_prefix("(ssr)")).unwrap_or(s);
            s.trim().chars().take(300).collect::<String>()
        };
        if let Some((path, n)) = location(line, has) {
            let (path, n) = (path.to_string(), n);
            let message = self.message.take().filter(|(_, t, _)| time - t < 1000);
            let alone = !line.replace(&path, "").chars().any(char::is_alphabetic);
            let new = bad && !frame;
            match message {
                Some((text, t, false)) => {
                    self.message = Some((text.clone(), t, true));
                    self.found(path, n, text, time, projection);
                }
                // The next line says what it is.
                _ if alone => self.place = Some((path, n, line.into(), time)),
                _ if new => self.found(path, n, short(line), time, projection),
                // The lines of a stack below the first one in the project say who called.
                message => self.message = message,
            }
        } else if let Some((path, n, _, _)) = self.place.take() {
            self.found(path, n, short(line), time, projection);
        } else if bad && !frame {
            let text = line.split_once("[vite]").map_or(line, |x| x.1);
            self.message = Some((short(text), time, false));
        }
    }

    fn found(
        &mut self,
        path: String,
        line: usize,
        text: String,
        time: i64,
        projection: Option<&Engine>,
    ) {
        let by = projection.map(|e| authors_in(e, &path, line));
        let page = self.failed.take().filter(|(_, t)| time - t < 1000).map(|f| f.0);
        let page = page.or_else(|| (self.vite && is_module(&path)).then(|| self.module(&path)));
        // Once. Our own request prints the same error, and then that would go on and on.
        if !self.troubles.contains_key(&path) {
            self.wanted.extend(page.clone().filter(|p| may_ask(p)));
        }
        let good = page.as_ref().and_then(|p| self.pages.get(p)?.good);
        let recent = time - self.published < 5000;
        let new = Trouble {
            kind: Broken::Server,
            more: vec![],
            what: path.clone(),
            line,
            text: String::new(),
            pages: Names::new(),
            at: self.at.clone(),
            good,
            by,
            before: if recent { self.authors.clone() } else { Names::new() },
            since: time,
            last: time,
            repeats: false,
            touched: None,
            known: BTreeSet::new(),
        };
        let t = self.troubles.entry(path).or_insert(new);
        (t.last, t.touched) = (time, None);
        t.pages.extend(page);
        if t.known.insert(alike(&text)) {
            (t.line, t.text, t.at) = (line, text, self.at.clone());
        }
    }

    /// Somebody asked for a page, or we did.
    fn answered(&mut self, page: &str, status: u16, ours: bool, time: i64) {
        let good = self.pages.get(page).and_then(|p| p.good);
        if status >= 500 {
            let known = self.troubles.values().any(|t| t.pages.contains(page));
            // Printed just before this: the same error, also if it broke another page first.
            let just = self.troubles.values_mut().filter(|t| !known && time - t.last < 3000);
            if let Some(t) = just.max_by_key(|t| t.last) {
                if t.pages.is_empty() {
                    t.good = good;
                }
                t.pages.insert(page.into());
            }
            let mut found = false;
            for t in self.troubles.values_mut().filter(|t| t.pages.contains(page)) {
                found = true;
                t.repeats |= ours;
                t.last = t.last.max(time);
            }
            if !found {
                self.failed = Some((page.into(), time));
            }
            return;
        }
        let entry = self.pages.entry(page.into()).or_default();
        if !ours {
            entry.seen = time;
        }
        // Without anybody's login we may have been sent elsewhere.
        if !ours || status < 300 {
            entry.good = Some(self.at.pos);
        }
        let asked = may_ask(page);
        self.troubles.retain(|_, t| {
            let old = ours && !t.repeats || time <= t.last;
            // Nobody may ever ask again for `/stream?window=1`. It does if the page works.
            old || !t.pages.remove(page) || t.pages.iter().any(|p| !asked || may_ask(p))
        });
        if self.failed.as_ref().is_some_and(|f| f.0 == page) {
            self.failed = None;
        }
        if self.pages.len() > 200 {
            self.pages.retain(|_, p| time - p.seen < RECENT);
        }
    }

    /// The answer to one of our own requests.
    pub fn answer(&mut self, page: &str, status: Option<u16>) {
        self.asking = false;
        if let Some(status) = status {
            self.answered(page, status, true, util::now_ms());
        }
    }

    /// Asks for what is due. Returns what the daemon should know, if that is new.
    pub fn tick(&mut self, now: i64) -> Option<Value> {
        if let Some((path, n, line, _)) = self.place.take_if(|p| now - p.3 > 300) {
            self.found(path, n, line.trim().into(), now, None);
        }
        if let Some((page, time)) = self.failed.take_if(|f| now - f.1 > 600) {
            let just = self.troubles.values_mut().filter(|t| (t.last - time).abs() < 3000);
            if let Some(t) = just.max_by_key(|t| t.last) {
                t.pages.insert(page);
            } else if let Some(good) = self.pages.get(&page).and_then(|p| p.good)
                // Only if it worked before has a change anything to do with it.
                && good < self.at.pos
            {
                let text = format!("{page}: server error");
                let module = page.strip_prefix(&self.module(""));
                let what = module.unwrap_or(&page).to_string();
                self.troubles.entry(what.clone()).or_insert(Trouble {
                    kind: Broken::Server,
                    more: vec![],
                    what,
                    line: 0,
                    text,
                    pages: [page.clone()].into(),
                    at: self.at.clone(),
                    good: Some(good),
                    by: None,
                    before: Names::new(),
                    since: time,
                    last: time,
                    repeats: false,
                    touched: None,
                    known: BTreeSet::new(),
                });
                self.wanted.extend(Some(page).filter(|p| may_ask(p)));
            }
        }
        self.troubles.retain(|what, t| {
            // Not on a page that could be asked for again. What builds and crashes is tried anew.
            let faded = t.kind == Broken::Server
                && !t.pages.iter().any(|p| may_ask(p))
                && now - t.last > FADES;
            if faded {
                self.faded.insert(what.clone());
            }
            let quiet = t.touched.is_some_and(|touched| now - touched.max(t.last) >= QUIET);
            !faded && (t.repeats || !quiet)
        });
        if !self.asking && now >= self.due && !self.wanted.is_empty() {
            let pages: Vec<String> = std::mem::take(&mut self.wanted).into_iter().collect();
            self.asked.retain(|_, t| now - *t < 30_000);
            self.asked.extend(pages.iter().map(|p| (p.clone(), now)));
            // The last one's answer makes room for the next round.
            self.asking = self.ask.send(pages).is_ok();
            self.due = now + 1000;
        }
        self.report(now - GRACE)
    }

    /// For a server that ends. What it died of stays known; after a normal end nobody can say
    /// any more what works.
    pub fn end(&mut self, crashed: bool) -> Option<Value> {
        if !crashed {
            self.troubles.clear();
        }
        let mut last = self.report(i64::MAX)?;
        last["end"] = (!crashed).into();
        Some(last)
    }

    fn report(&mut self, before: i64) -> Option<Value> {
        // Those the daemon knows stay, with the latest message.
        let known = |t: &Trouble| {
            let old = self.reported.as_ref().and_then(|r| r["troubles"].as_array());
            old.is_some_and(|r| r.iter().any(|o| o["what"] == t.what.as_str()))
        };
        let due: Vec<Value> = (self.troubles.values())
            .filter(|t| t.since <= before || known(t))
            .map(|t| {
                json!({ "kind": t.kind, "more": t.more,
                    "what": t.what, "line": t.line, "text": t.text, "pages": t.pages,
                    "at": t.at, "good": t.good, "by": t.by, "before": t.before })
            })
            .collect();
        let mut new = json!(self.from);
        new["troubles"] = due.clone().into();
        // Not part of what makes a report new.
        let faded = std::mem::take(&mut self.faded);
        if self.reported.is_none() && due.is_empty() || self.reported.as_ref() == Some(&new) {
            return None;
        }
        self.reported = Some(new.clone());
        new["faded"] = json!(faded);
        Some(new)
    }
}

/// Who wrote a line of a view that is no plain position in the log.
fn authors_in(e: &Engine, path: &str, line: usize) -> Names {
    let lines = e.blame(&At::merged(e.head()), path).unwrap_or_default();
    let why = line.checked_sub(1).and_then(|l| lines.get(l));
    let edits = why.into_iter().flat_map(|w| w.also.iter().chain([&w.edit]));
    edits.filter_map(|&id| Some(e.edit(id)?.by.author.clone())).collect()
}

/// How React begins when the HTML of the server is not what the browser makes of the page. The
/// app works all the same, and often the cause is a browser extension or a rebuild under way.
const HYDRATION: [&str; 8] = [
    "hydration failed",
    "hydration error",
    "hydration mismatch",
    "tree hydrated but",
    "while hydrating",
    "server rendered html",
    "server-rendered html",
    "server html to contain",
];

/// Whether a line goes on with that: advice, components, changed attributes, a stack. Anything
/// else is the next message.
fn explains(line: &str) -> bool {
    let text = line.trim_start();
    let next = text.starts_with(['[', '⨯', '✘', '✓', '○']);
    let more = ["+", "-", "<", ">", "at ", "...", "http", "It can also ", "This ", "See more"];
    !next
        && (text.len() < line.len() || text.is_empty() || more.iter().any(|m| text.starts_with(m)))
}

/// The same error after lines above it came or went.
fn alike(text: &str) -> String {
    text.chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// Pages that are safe and useful to ask for again.
fn may_ask(page: &str) -> bool {
    page.starts_with("/@fs/")
        || !["/api", "/_", "/@"].iter().any(|p| page.starts_with(p))
            && !page.contains(['?', '.'])
            && !["logout", "signout", "sign-out"].iter().any(|w| page.contains(w))
}

fn is_module(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let end = name.rsplit('.').next().unwrap_or_default();
    matches!(end, "js" | "jsx" | "ts" | "tsx" | "mjs" | "mts" | "vue" | "svelte" | "css" | "scss")
        && ![".config.", ".test.", ".spec.", ".d."].iter().any(|m| name.contains(m))
}

/// A line of source code in an error message: "> 12 | return <div>".
fn excerpt(line: &str) -> bool {
    let line = line.trim_start().trim_start_matches(['>', ' ']);
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start();
    rest.starts_with(['|', '│'])
}

/// "GET /users 500 in 12ms" of Next, "GET / HTTP/1.1" 500 of Python servers and the like.
fn request(line: &str) -> Option<(bool, String, u16)> {
    let mut words = line.split_whitespace().map(|w| w.trim_matches(['"', '\'', '[', ']', ',']));
    let method = words
        .find(|w| matches!(*w, "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"))?;
    let page = words.next().filter(|p| p.starts_with('/'))?;
    let status = words.find_map(|w| (w.len() == 3).then(|| w.parse::<u16>().ok()).flatten())?;
    (100..600).contains(&status).then(|| (method == "GET", page.into(), status))
}

/// The first "path:line" of a file in the view, or Python's way to write it.
pub fn location<'a>(line: &'a str, has: &dyn Fn(&str) -> bool) -> Option<(&'a str, usize)> {
    if let Some((path, rest)) = line.split_once("File \"").and_then(|x| x.1.split_once('"'))
        && let Some(rest) = rest.strip_prefix(", line ")
    {
        let n = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
        return has(path).then_some((path, n));
    }
    for (pos, _) in line.match_indices(':') {
        let n = &line[pos + 1..];
        let end = n.find(|c: char| !c.is_ascii_digit()).unwrap_or(n.len());
        let Ok(num) = n[..end].parse::<usize>() else { continue };
        if num == 0 {
            continue;
        }
        let prefix = &line[..pos];
        // Try the longest matching suffix first. Spaces and brackets
        // inside a path are common, e.g. pages/users/[id].tsx.
        let starts = prefix
            .char_indices()
            .filter_map(|(i, c)| " /([\t'\"".contains(c).then_some(i + c.len_utf8()));
        for i in std::iter::once(0).chain(starts) {
            if has(&prefix[i..]) {
                return Some((&prefix[i..], num));
            }
        }
    }
    None
}

/// Where a compiler says something is wrong: "a.go:3:14: undefined", "a.ts(3,14): error". Unlike
/// `grep -n` they name the column, too.
pub fn complaint(line: &str, has: &dyn Fn(&str) -> bool) -> Option<(String, usize)> {
    let digits = |s: &str| s.chars().take_while(char::is_ascii_digit).count();
    if let Some((path, rest)) = line.split_once('(')
        && let n = digits(rest)
        && n > 0
        && let Some(more) = rest[n..].strip_prefix(',')
        && more[digits(more)..].starts_with("): error")
    {
        return has(path.trim()).then_some((path.trim().into(), rest[..n].parse().ok()?));
    }
    let (path, n) = location(line, has)?;
    let place = format!("{path}:{n}:");
    let rest = line.split_once(&place)?.1;
    (digits(rest) > 0).then(|| (path.into(), n))
}

// ---- asking for pages ----

fn requests(
    port: u16,
    restarts: bool,
    jobs: &Receiver<Vec<String>>,
    answer: &impl Fn(String, Option<u16>),
) {
    // The server takes a moment to start, and some commands never listen.
    let until = Instant::now() + Duration::from_secs(60);
    while connect(port).is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(250));
    }
    let mut listened = false;
    for pages in jobs {
        // A program that has just started again takes its moment, too.
        let until = Instant::now() + Duration::from_secs(10);
        while restarts && listened && connect(port).is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
        for page in pages {
            let status = ask(port, &page);
            listened |= status.is_some();
            answer(page, status);
        }
    }
}

fn connect(port: u16) -> Option<TcpStream> {
    [SocketAddr::from(([127, 0, 0, 1], port)), SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port))]
        .iter()
        .find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(2)).ok())
}

fn ask(port: u16, page: &str) -> Option<u16> {
    let mut s = connect(port)?;
    s.set_read_timeout(Some(Duration::from_secs(20))).ok()?;
    let page: String = page.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_graphic() {
            out.push(b.into());
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        out
    });
    write!(
        s,
        "GET {page} HTTP/1.1\r\nHost: localhost:{port}\r\nUser-Agent: cfork\r\n\
         Accept: text/html,*/*\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut head = Vec::new();
    let mut buf = [0; 8192];
    // To the end, or the server would complain about a reader that went away.
    let until = Instant::now() + Duration::from_secs(20);
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 || Instant::now() > until {
            break;
        }
        if head.len() < 16 {
            head.extend_from_slice(&buf[..n.min(64)]);
        }
    }
    let head = String::from_utf8_lossy(&head);
    head.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()
}

// ---- in the daemon ----

#[derive(Default)]
struct Running {
    connection: u64,
    /// Shows everybody's work to everybody.
    shared: bool,
    /// The keys of what is broken there.
    troubles: BTreeSet<String>,
}

/// What servers report.
#[derive(Default)]
pub struct Apps {
    servers: BTreeMap<String, Running>,
    connections: u64,
    /// Troubles whose server is gone: since when and the log position then.
    orphans: BTreeMap<String, (i64, Id)>,
}

/// All keys of ours in `Core::issues` start with this.
const APP: &str = "app";
/// Between a view and whose own server it is, in such a key.
const OWN: char = '@';

impl Core {
    pub fn app_health(&mut self, args: &Value) -> anyhow::Result<()> {
        let from: Server = serde_json::from_value(args.clone())?;
        let view = &from.view;
        // Merged and last-good show the same work, so it is the same trouble.
        let (scope, app) = match (&from.owner, &view[..]) {
            (Some(owner), _) => (format!("{view}{OWN}{owner}"), format!("{owner}'s own server")),
            (None, "merged" | "last-good") => (String::new(), "The app".to_string()),
            (None, view) => (view.to_string(), format!("The app on {view}")),
        };
        let mut now = BTreeSet::new();
        for t in args["troubles"].as_array().into_iter().flatten() {
            let field = |name: &str| t[name].as_str().unwrap_or_default();
            let (what, line) = (field("what"), t["line"].as_u64().unwrap_or(0) as usize);
            let key = format!("{APP}:{scope}:{what}");
            let kind = Broken::deserialize(&t["kind"]).unwrap_or_default();
            let mut text = match (kind, line) {
                (Broken::Server, 0) => format!("{app} is broken: "),
                (Broken::Server, n) => format!("{app} is broken at {what}:{n}: "),
                (Broken::Build, 0) => format!("{app} does not build: "),
                (Broken::Build, n) => format!("{app} does not build: {what}:{n}: "),
                (Broken::Crash, 0) => format!("{app} crashed: "),
                (Broken::Crash, n) => format!("{app} crashed at {what}:{n}: "),
            };
            text.push_str(&format!("{} (", field("text")));
            let pages = t["pages"].as_array().into_iter().flatten().filter_map(Value::as_str);
            let pages: Vec<&str> = pages.filter(|p| !p.starts_with("/@")).take(3).collect();
            if line > 0 && !pages.is_empty() {
                text.push_str(&format!("{}: server error, ", pages.join(", ")));
            }
            match kind {
                Broken::Server => {
                    text.push_str(&format!("seen on {view}, http://localhost:{})", from.port));
                }
                _ => text.push_str(&format!("seen on {view})")),
            }
            now.insert(key.clone());
            self.apps.orphans.remove(&key);
            // Which server and which pages it was first makes no difference.
            let start = |text: &str| {
                let text = text.lines().next().unwrap_or_default();
                alike(text.rsplit_once(" (").map_or(text, |t| t.0))
            };
            for line in t["more"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                text.push_str(&format!("\n  {line}"));
            }
            if self.issues.get(&key).is_some_and(|i| start(&i.text) == start(&text)) {
                continue;
            }
            let owners = match &from.owner {
                None => self.who_broke(what, line, t),
                // A server for everybody tells the author itself.
                Some(owner) if self.apps.shared() => [owner.clone()].into(),
                Some(owner) => {
                    let mut to = self.wrote(what, line, t);
                    to.insert(owner.clone());
                    to
                }
            };
            if owners.is_empty() {
                continue; // No change that has not landed has to do with it.
            }
            self.raise(&key, &owners, &text);
            // Nobody else would tell an agent that has finished its turn. On a server of its own it
            // can look when it goes on.
            for name in owners.iter().filter(|n| Some(*n) != from.owner.as_ref()) {
                let Some(agent) = self.answers_for(name) else { continue };
                if self.wake(&agent, &format!("[clusterfork] {text}")) {
                    if let Some(a) = self.agents.get_mut(&agent) {
                        a.inbox.retain(|i| *i != Item::Issue(key.clone()));
                    }
                    if let Some(issue) = self.issues.get_mut(&key) {
                        issue.read.insert(agent);
                    }
                }
            }
        }
        let entry = self.apps.servers.entry(from.id).or_default();
        let before = std::mem::replace(&mut entry.troubles, now);
        let gone: Vec<String> = before.into_iter().filter(|k| !self.apps.lists(k)).collect();
        for key in gone {
            let what = key.splitn(3, ':').nth(2).unwrap_or_default();
            let faded = args["faded"].as_array().is_some_and(|f| f.iter().any(|w| w == what));
            let why = if args["end"] == true {
                String::new()
            } else if faded {
                format!("{app}: the error in {what} has not been seen again.")
            } else {
                format!("{app} works again ({what}).")
            };
            self.settle_issue(&key, &why);
        }
        Ok(())
    }

    /// Lets go of troubles nobody can tell us about any more.
    pub fn sweep_apps(&mut self) {
        let (now, pos) = (util::now_ms(), self.model.pos());
        let ours = self.issues.keys().filter(|k| k.starts_with(APP) && !self.apps.lists(k));
        let alone: Vec<String> = ours.cloned().collect();
        self.apps.orphans.retain(|k, _| alone.contains(k));
        for key in alone {
            let &mut (since, from) = self.apps.orphans.entry(key.clone()).or_insert((now, pos));
            let what = key.splitn(3, ':').nth(2).unwrap_or_default();
            let changed = pos > from
                && (from + 1..=pos)
                    .any(|p| self.model.edit(p).is_some() && self.model.path_of_edit(p) == what);
            if changed || now - since > RECENT {
                self.settle_issue(&key, "");
            }
        }
    }

    /// The view in which a server found something.
    fn seen_at(&self, t: &Value) -> Option<At> {
        let at: At = serde_json::from_value(t["at"].clone()).ok()?;
        Some(At { pos: at.pos.min(self.model.pos()), ..at })
    }

    /// The edits behind a line.
    fn behind(&self, at: &At, path: &str, line: usize) -> Vec<Id> {
        let blame = self.model.blame(at, path);
        let why = line.checked_sub(1).and_then(|l| blame.get(l));
        why.into_iter().flat_map(|w| w.also.iter().copied().chain([w.edit])).collect()
    }

    /// Those of edits that have not landed.
    fn authors(&self, ids: impl IntoIterator<Item = Id>) -> Names {
        let edits = ids.into_iter().filter(|e| !self.model.landed.contains(e));
        let names = edits.filter_map(|e| self.model.edit(e)).flat_map(|(e, meta)| {
            let one = vec![e.by.author.clone()];
            if e.by.author == UNATTRIBUTED { meta.may.clone() } else { one }
        });
        names.filter(|n| n != "git").collect()
    }

    /// Who wrote the line with an error.
    fn wrote(&self, path: &str, line: usize, t: &Value) -> Names {
        match &t["by"] {
            Value::Null => {
                let at = self.seen_at(t);
                self.authors(at.map(|at| self.behind(&at, path, line)).unwrap_or_default())
            }
            by => serde_json::from_value(by.clone()).unwrap_or_default(),
        }
    }

    /// Whose change it was: that of the line, of those since the page last worked.
    fn who_broke(&self, path: &str, line: usize, t: &Value) -> Names {
        let before: Names = serde_json::from_value(t["before"].clone()).unwrap_or_default();
        let Some(at) = self.seen_at(t) else { return before };
        let wrote = self.behind(&at, path, line);
        let line_by = self.wrote(path, line, t);
        let file = self.model.files(&at).get(path).copied();
        let here = |e: &Id| {
            file.is_some() && self.model.edit(*e).is_some_and(|(e, _)| Some(e.file) == file)
        };
        if let Some(good) = t["good"].as_u64() {
            // Also for what is hidden again and the like: those who did it can tell.
            let since = good + 1..=at.pos;
            let candidates = [
                self.authors(wrote.into_iter().filter(|e| since.contains(e))),
                self.authors(since.clone().filter(|e| here(e))),
                self.authors(since.clone()),
                since
                    .filter_map(|p| match self.model.event(p)?.0 {
                        Event::Edit(_) => None,
                        Event::Hide { by, .. }
                        | Event::Unhide { by, .. }
                        | Event::Yield { by, .. } => Some(by.clone()),
                    })
                    .collect(),
            ];
            if let Some(found) = candidates.into_iter().find(|c| !c.is_empty()) {
                return found;
            }
        }
        if !before.is_empty() && before.is_disjoint(&line_by) {
            // It may have been the line, or what came just before the error.
            return before.union(&line_by).cloned().collect();
        }
        if !line_by.is_empty() {
            return line_by;
        }
        let last = (1..=at.pos).rev().find(|e| here(e) && !self.model.landed.contains(e));
        self.authors(last)
    }

    /// What is broken now and who is on it, a line each, for people and for agents who run into
    /// it. All of it, or what names this file. What is broken only on somebody's own server is
    /// for those who were told.
    pub fn broken(&self, me: &str, path: Option<&str>) -> Vec<String> {
        let ends = |c: char| c.is_whitespace() || ":,;()'\"`".contains(c);
        let here = |i: &&Issue| path.is_none_or(|p| i.text.split(ends).any(|w| w == p));
        let line = |i: &Issue| {
            let who: Vec<String> = i.to.iter().map(|n| self.who(n)).collect();
            let told = if i.read.is_empty() { "not read yet" } else { "has read it" };
            let text = i.text.lines().next().unwrap_or_default().trim_end();
            format!("{text}  (first seen {}; {}: {told})", ago(i.since), who.join(" and "))
        };
        let own = |key: &str| {
            key.starts_with(APP) && key.split(':').nth(1).is_some_and(|s| s.contains(OWN))
        };
        let mine = |i: &Issue| i.to.iter().any(|n| n == me || crate::model::is_below(n, me));
        let open = self.issues.iter().filter(|(key, i)| !own(key) || mine(i)).map(|(_, i)| i);
        open.filter(here).map(line).collect()
    }
}

impl Apps {
    fn lists(&self, key: &str) -> bool {
        self.servers.values().any(|s| s.troubles.contains(key))
    }

    fn shared(&self) -> bool {
        self.servers.values().any(|s| s.shared)
    }

    /// A server started, or is back.
    pub fn connect(&mut self, server: &str, shared: bool) -> u64 {
        self.connections += 1;
        let entry = self.servers.entry(server.into()).or_default();
        (entry.connection, entry.shared) = (self.connections, shared);
        self.connections
    }

    /// Unless it is back already.
    pub fn disconnect(&mut self, server: &str, connection: u64) {
        if self.servers.get(server).is_some_and(|s| s.connection == connection) {
            self.servers.remove(server);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health() -> Health {
        let from =
            Server { id: "s".into(), view: "merged".into(), port: 1, program: false, owner: None };
        Health::new(from, "/served/app".into(), At::merged(4), |_, _| {})
    }

    fn feed(h: &mut Health, text: &str) {
        let files = ["app/page.tsx", "src/App.tsx", "web/app.py", "lib/db.ts"];
        for line in text.lines() {
            h.line(line, 1000, &|p| files.contains(&p), None);
        }
    }

    fn only(h: &Health) -> (String, usize, String) {
        assert_eq!(h.troubles.len(), 1, "{:?}", h.troubles);
        let t = h.troubles.values().next().unwrap();
        (t.what.clone(), t.line, t.text.clone())
    }

    #[test]
    fn errors_of_next_and_its_pages() {
        let mut h = health();
        feed(&mut h, " GET /users 200 in 30ms");
        feed(
            &mut h,
            " ⨯ Error: no such user\n    at load (lib/db.ts:7:9)\n    at Page (app/page.tsx:5:9)\n\
             \x20 3 |\n> 5 |   throw new Error(\"no such user\")\n    |         ^ {\n  digest: '1'\n}\n\
             \x20GET /users 500 in 43ms",
        );
        assert_eq!(only(&h), ("lib/db.ts".into(), 7, "Error: no such user".into()));
        let t = &h.troubles["lib/db.ts"];
        assert_eq!((&t.pages, t.good), (&["/users".to_string()].into(), Some(4)));
        // Another page with the same cause is no second trouble.
        h.line(" GET /all 500 in 4ms", 1100, &|_| false, None);
        only(&h);
        assert_eq!(h.failed, None);
        h.line(" GET /all 200 in 4ms", 1900, &|_| false, None);
        h.line(" GET /users 200 in 12ms", 2000, &|_| false, None);
        assert!(h.troubles.is_empty());

        // Nobody will ever ask for that window again.
        feed(
            &mut h,
            " ⨯ Error: no such user\n    at load (lib/db.ts:7:9)\n GET /users 500 in 43ms\n\
             \x20GET /api/stream?window=1&after=3 500 in 4ms",
        );
        assert_eq!(h.troubles["lib/db.ts"].pages.len(), 2);
        h.line(" GET /users 200 in 12ms", 2100, &|_| false, None);
        assert!(h.troubles.is_empty(), "{:?}", h.troubles);

        feed(&mut h, "⨯ ./app/page.tsx:5:1\nParsing ecmascript source code failed\n  4 | x");
        let text = "Parsing ecmascript source code failed";
        assert_eq!(only(&h), ("app/page.tsx".into(), 5, text.into()));
    }

    #[test]
    fn an_error_that_no_page_can_show_again_fades() {
        let mut h = health();
        feed(&mut h, "[browser] TypeError: no role (lib/db.ts:7:9)");
        assert_eq!(only(&h).0, "lib/db.ts");
        assert!(h.tick(1000 + GRACE).unwrap()["faded"].as_array().unwrap().is_empty());
        h.tick(1000 + FADES);
        only(&h);
        let last = h.tick(1001 + FADES).unwrap();
        assert!(h.troubles.is_empty());
        assert_eq!(last["faded"][0], "lib/db.ts");
    }

    #[test]
    fn errors_of_vite_and_python() {
        let mut h = health();
        feed(
            &mut h,
            "10:31:12 AM [vite] (client) Internal server error: src/App.tsx: Unexpected token (3:4)\n\
             \x20 Plugin: vite:react-babel\n  File: src/App.tsx:3:4",
        );
        let text = "Internal server error: src/App.tsx: Unexpected token (3:4)";
        assert_eq!(only(&h), ("src/App.tsx".into(), 3, text.into()));
        let pages = &h.troubles["src/App.tsx"].pages;
        assert_eq!(pages, &["/@fs/served/app/src/App.tsx".to_string()].into());

        assert_eq!(
            location("  File \"web/app.py\", line 12, in index", &|p| p == "web/app.py"),
            Some(("web/app.py", 12))
        );
    }

    /// Asking prints the error again. That must not make us ask again.
    #[test]
    fn an_open_error_is_asked_for_once_per_change() {
        let mut h = health();
        let error = "[vite] Internal server error: no\n  File: src/App.tsx:3:4";
        feed(&mut h, error);
        assert!(h.wanted.contains("/@fs/served/app/src/App.tsx"));
        h.wanted.clear();
        feed(&mut h, error);
        assert!(h.wanted.is_empty());
        h.published(&["lib/db.ts".to_string()].into(), At::merged(5), Names::new());
        assert!(h.wanted.contains("/@fs/served/app/src/App.tsx"));
    }

    /// The component tree names an "ErrorBoundary", and the stack a line of the project.
    #[test]
    fn hydration_is_no_trouble_but_what_follows_it_can_be() {
        for start in [
            "[browser] Uncaught Error: Hydration failed because the server rendered HTML didn't match",
            "[browser] A tree hydrated but some attributes of the server rendered HTML didn't match",
        ] {
            let mut h = health();
            let text = "
- Variable input such as `Date.now()`

https://react.dev/link/x
  ...
                            <RedirectErrorBoundary router={{...}}>
+     <div>
-     <ErrorPage>
                            at Shell (app/page.tsx:5:9)
> 5 |   <div>
    |   ^";
            feed(&mut h, &format!("{start}{text}"));
            h.tick(util::now_ms());
            assert!(h.troubles.is_empty(), "{:?}", h.troubles);
            feed(
                &mut h,
                " ⨯ Error: no such user
    at load (lib/db.ts:7:9)",
            );
            assert_eq!(only(&h), ("lib/db.ts".into(), 7, "Error: no such user".into()));
        }
        // Such a drawing can come with other messages, too.
        let mut h = health();
        let text = "Each child in a list needs a key
  <ErrorBoundary>
    at Page (app/page.tsx:5:9)";
        feed(&mut h, text);
        assert!(h.troubles.is_empty(), "{:?}", h.troubles);
    }

    #[test]
    fn ordinary_output_is_no_trouble() {
        let mut h = health();
        feed(&mut h, "loaded app/page.tsx:3\n✓ Compiled in 20ms\n GET /api/x 404 in 3ms");
        assert!(h.troubles.is_empty());
        assert_eq!(h.tick(util::now_ms()), None);
    }

    #[test]
    fn request_lines() {
        let is = request;
        assert_eq!(is(" GET /a 500 in 3ms"), Some((true, "/a".into(), 500)));
        assert_eq!(
            is("127.0.0.1 - - [15/Dec/2026 10:00:00] \"GET /a HTTP/1.1\" 200 -"),
            Some((true, "/a".into(), 200))
        );
        assert_eq!(is("POST /login 303 in 100ms"), Some((false, "/login".into(), 303)));
        assert_eq!(is("GET /a took 500ms"), None);
        assert!(!may_ask("/api/users") && !may_ask("/logout") && may_ask("/users"));
    }
}
