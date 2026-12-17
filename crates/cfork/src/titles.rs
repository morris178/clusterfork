//! Names a branch after its thread in T3 Code. Asking for a title takes seconds and may get no
//! answer, so it never happens while a hook waits.
//!
//! For Codex the thread has to be found first. T3 Code runs all its Codex threads in one process,
//! whose hooks don't say which one they are from. But T3 Code knows the prompt.

use crate::agents::{Harness, Item};
use crate::core::Core;
use crate::daemon;
use crate::model;
use crate::relay::CFORK;
use crate::util;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// When to ask, counted from the first prompt. T3 Code has a title only after a while, and until
/// then the beginning of the prompt.
const TIMES: &[i64] = &[0, 4_000, 12_000, 30_000];
const PATIENCE: Duration = Duration::from_secs(15);

/// A title to ask for.
pub struct Ask {
    key: String,
    prompt: String,
    since: i64,
    tries: usize,
}

impl Core {
    /// To be called with an agent's first prompt.
    pub fn want_title(&mut self, key: &str, prompt: &str) {
        let Some(a) = self.agents.get(key) else { return };
        if a.sub.is_none() && !a.titled && a.thread.is_some() && a.t3.is_some() {
            let (key, prompt) = (key.into(), prompt.into());
            self.titles.push(Ask { key, prompt, since: util::now_ms(), tries: 0 });
        }
    }

    /// To be called with every prompt, until the thread is known.
    pub fn want_thread(&mut self, key: &str, prompt: &str) {
        let Some(a) = self.agents.get(key) else { return };
        let codex = a.harness == Harness::Codex && a.sub.is_none();
        if codex && a.thread.is_none() && a.t3.is_some() && !prompt.trim().is_empty() {
            let (key, prompt) = (key.into(), prompt.into());
            self.threads.retain(|t| t.key != key);
            self.threads.push(Ask { key, prompt, since: util::now_ms(), tries: 0 });
        }
    }

    /// Edits carry the name of their branch for good, so it can only change before the first.
    fn can_rename(&self, key: &str) -> bool {
        self.agents.get(key).is_some_and(|a| {
            !self.is_used(&a.branch)
                && !a.ended
                && !a.titled
                && !self.private.contains_key(&a.branch)
        })
    }

    /// Whether something is recorded by this name, or a landing waits that has it.
    pub fn is_used(&self, name: &str) -> bool {
        // Its subagents' branches begin with its name.
        let of = |b: &String| b == name || model::is_below(b, name);
        self.model.branches().any(of) || self.waiting.iter().any(|w| of(&w.branch))
    }

    fn rename(&mut self, key: &str, title: &str) {
        let Some(name) = util::slug(title) else { return };
        let Some(agent) = self.agents.get(key) else { return };
        let (session, old) = (agent.session.clone(), agent.branch.clone());
        let mut taken = self.taken();
        taken.remove(&old);
        let new = util::unique(&name, &taken);
        let agent = self.agents.get_mut(key).expect("found above");
        agent.titled = true;
        if new == old {
            return self.touch_session(&session);
        }
        (agent.branch, agent.name, agent.named) = (new.clone(), new.clone(), true);
        agent.was.insert(old.clone());
        agent.doing = util::short(title);
        agent.push(Item::News(format!(
            "your branch is called `{new}` now, after this thread: `{CFORK} land {new} -m \"...\"`"
        )));
        self.rename_below(&session, &old, &new);
        self.touch_session(&session);
    }

    /// Its subagents go along with an agent that got another name.
    pub fn rename_below(&mut self, session: &str, old: &str, new: &str) {
        let subs = self.agents.values_mut().filter(|a| a.session == session && a.sub.is_some());
        for a in subs.filter(|a| model::is_below(&a.name, old)) {
            let name = format!("{new}{}", &a.name[old.len()..]);
            let was = std::mem::replace(&mut a.name, name.clone());
            a.branch = name;
            a.was.insert(was);
        }
    }

    /// Names a new branch cannot have.
    pub fn taken(&self) -> BTreeSet<String> {
        use crate::core::{UNATTRIBUTED, UPSTREAM};
        let mut taken: BTreeSet<String> = self.model.branches().cloned().collect();
        taken.extend(self.agents.values().flat_map(|a| a.was.iter().chain([&a.branch])).cloned());
        let words = [&self.human[..], UNATTRIBUTED, UPSTREAM, "merged", "human", "me", "all"];
        taken.extend(words.map(String::from));
        taken
    }

    fn touch_session(&mut self, session: &str) {
        let keys = self.agents.values().filter(|a| a.session == session).map(|a| a.key.clone());
        keys.collect::<Vec<_>>().iter().for_each(|k| self.touch(k));
    }
}

/// Starts asking for the titles that are due. Returns at once.
pub fn ask(core: &Arc<Mutex<Core>>) {
    let mut guard = daemon::lock(core);
    let now = util::now_ms();
    let due = guard.titles.extract_if(.., |a| now >= a.since + TIMES[a.tries]).collect::<Vec<_>>();
    for mut ask in due {
        if !guard.can_rename(&ask.key) {
            continue;
        }
        let agent = &guard.agents[&ask.key];
        let (Some(thread), Some(t3)) = (agent.thread.clone(), agent.t3.clone()) else { continue };
        let core = core.clone();
        std::thread::spawn(move || {
            let title = title(&t3, &thread).filter(|t| !is_stand_in(t, &ask.prompt));
            let mut core = daemon::lock(&core);
            if !core.can_rename(&ask.key) {
                return;
            }
            match title {
                Some(title) => core.rename(&ask.key, &title),
                None => {
                    ask.tries += 1;
                    if ask.tries < TIMES.len() {
                        core.titles.push(ask);
                    }
                }
            }
            core.save();
        });
    }
}

/// Starts looking for the threads of agents that don't know theirs. Returns at once.
pub fn find(core: &Arc<Mutex<Core>>) {
    let mut guard = daemon::lock(core);
    let now = util::now_ms();
    let due = guard.threads.extract_if(.., |a| now >= a.since + TIMES[a.tries]).collect::<Vec<_>>();
    for mut ask in due {
        let Some(agent) = guard.agents.get(&ask.key).filter(|a| a.thread.is_none()) else {
            continue;
        };
        let Some(t3) = agent.t3.clone() else { continue };
        let root = guard.repo.root.display().to_string();
        let others = guard.agents.values().filter_map(|a| a.thread.clone()).collect();
        let core = core.clone();
        std::thread::spawn(move || {
            let found = thread_with(&t3, &root, &ask.prompt, &others);
            let mut core = daemon::lock(&core);
            let taken = |t: &String| core.agents.values().any(|a| a.thread.as_ref() == Some(t));
            match found.filter(|t| !taken(t)) {
                Some(thread) => {
                    let Some(agent) = core.agents.get_mut(&ask.key) else { return };
                    // One of its commands may have said it meanwhile.
                    agent.thread.get_or_insert(thread);
                    core.touch(&ask.key);
                    core.want_title(&ask.key, &ask.prompt);
                }
                None => {
                    ask.tries += 1;
                    if ask.tries < TIMES.len() {
                        core.threads.push(ask);
                    }
                }
            }
            core.save();
        });
    }
}

/// The one thread at work here whose user has just written this. If there are two, neither.
fn thread_with(t3: &str, root: &str, prompt: &str, others: &BTreeSet<String>) -> Option<String> {
    let list = ask_t3(t3, &["list", "--project", root, "--json"])?;
    let list = list.as_array().or_else(|| list["threads"].as_array())?;
    let at_work = list.iter().filter(|t| t["status"] != "completed" && t["archived"] != true);
    let ids = at_work.filter_map(|t| t["threadId"].as_str()).filter(|t| !others.contains(*t));
    let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let prompt = words(prompt);
    let mut same = ids.take(12).filter(|id| {
        let shown = ask_t3(t3, &["show", id, "--messages", "20", "--json"]);
        let Some(Value::Array(messages)) = shown.map(|mut s| s["messages"].take()) else {
            return false;
        };
        // T3 Code may put something around what was typed.
        let last = messages.iter().rfind(|m| m["role"] == "user").and_then(|m| m["text"].as_str());
        last.map(words).is_some_and(|text| !text.is_empty() && prompt.contains(&text))
    });
    let first = same.next()?;
    same.next().is_none().then(|| first.into())
}

fn title(t3: &str, thread: &str) -> Option<String> {
    let answer = ask_t3(t3, &["show", thread, "--messages", "0", "--json"])?;
    Some(answer["thread"]["title"].as_str()?.trim().to_string())
}

/// `t3 thread …`, with patience.
fn ask_t3(t3: &str, args: &[&str]) -> Option<Value> {
    let mut child = Command::new(t3)
        .arg("thread")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        out.read_to_string(&mut text).map(|_| text)
    });
    let until = Instant::now() + PATIENCE;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = reader.join().ok()?.ok()?;
    serde_json::from_str(&text).ok()
}

/// What a thread is called before it has a title: nothing much, or the beginning of the prompt,
/// from which the branch has a better name already.
fn is_stand_in(title: &str, prompt: &str) -> bool {
    let start = title.trim_end_matches(['.', '…']).trim().to_lowercase();
    let known = ["", "new thread", "new chat", "untitled", "untitled thread"];
    let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    known.contains(&&start[..]) || words(&prompt.to_lowercase()).contains(&words(&start))
}

#[cfg(test)]
mod tests {
    use super::is_stand_in;

    #[test]
    fn stand_ins() {
        let prompt = "[T3 Code]\n\nYou have package B.  Look at the brief first";
        assert!(is_stand_in("New thread", prompt));
        assert!(is_stand_in("You have package B. Look at…", prompt));
        assert!(!is_stand_in("Landing and checks", prompt));
    }
}
