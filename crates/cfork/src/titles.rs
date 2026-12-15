//! Names a branch after its thread in T3 Code. Asking for a title takes seconds and may get no
//! answer, so it never happens while a hook waits.

use crate::agents::Item;
use crate::core::Core;
use crate::daemon;
use crate::util;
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

    /// Edits carry the name of their branch for good, so it can only change before the first.
    fn can_rename(&self, key: &str) -> bool {
        self.agents.get(key).is_some_and(|a| {
            let unused = self.model.edits_of(&a.branch).next().is_none();
            unused && !a.ended && !a.titled && !self.private.contains_key(&a.branch)
        })
    }

    fn rename(&mut self, key: &str, title: &str) {
        let Some(name) = util::slug(title) else { return };
        let Some(agent) = self.agents.get(key) else { return };
        let (session, old) = (agent.session.clone(), agent.branch.clone());
        let mut taken = self.taken();
        taken.remove(&old);
        let new = util::unique(&name, &taken);
        for a in self.agents.values_mut().filter(|a| a.session == session && a.branch == old) {
            a.titled = true;
            if new == old {
                continue;
            }
            let rest = a.name.strip_prefix(&old[..]).unwrap_or_default().to_string();
            (a.branch, a.name) = (new.clone(), format!("{new}{rest}"));
            a.named = true;
            a.was.insert(old.clone());
            if a.sub.is_none() {
                a.doing = util::short(title);
                a.push(Item::News(format!(
                    "your branch is called `{new}` now, after this thread: `cfork land {new} -m \
                     \"...\"`"
                )));
            }
        }
        self.touch_session(&session);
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

fn title(t3: &str, thread: &str) -> Option<String> {
    let mut child = Command::new(t3)
        .args(["thread", "show", thread, "--messages", "0", "--json"])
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
    let answer: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(answer["thread"]["title"].as_str()?.trim().to_string())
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
