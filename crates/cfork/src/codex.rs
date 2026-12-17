//! What is different about Codex's hooks.
//!
//! Found out by trying (codex-cli 0.177.4):
//! - Files are edited with `apply_patch`, several in one call. Its output names them, but has
//!   neither the old text nor the new one. A patch given to the shell comes as a call of its own,
//!   and then the shell command's end is never reported.
//! - Codex looks for a patch's lines after PreToolUse. If they are not there, no other hook hears
//!   of it. So a patch to an older version of a file is brought up to date before that. It
//!   then says what will really be changed, because it is what the person is asked to allow.
//! - There is no event for a group of calls, so notes come with each one.
//! - There is no tool for reading. What a command printed says which version of a file it was.

use crate::agents::{Copy, Harness, Pending};
use crate::core::{Core, apply_tool, same_text};
use crate::kinds;
use crate::measure::Measure;
use crate::model::{self, Change};
use crate::patch::{self, Piece, What};
use crate::store::Meta;
use crate::util;
use cfork_core::At;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;

/// One file of a patch: id, path, tool and arguments, as if each were a call.
type Part = (String, String, &'static str, Value);

impl Core {
    pub fn is_codex(&self, key: &str) -> bool {
        self.agents.get(key).is_some_and(|a| a.harness == Harness::Codex)
    }

    /// Takes note of what a patch is about to do, and brings it up to date if it needs that.
    pub fn before_patch(&mut self, key: &str, input: &Value) -> Value {
        let call = input["tool_use_id"].as_str().unwrap_or_default();
        // The shell command this patch was in does nothing else, and its end is not reported.
        if let Some(parent) = input["parent_tool_use_id"].as_str() {
            self.shells.retain(|s| s.call != parent);
        }
        // Asked again after a crash: the answer has to be the same.
        self.take_patch(call);
        let command = input["tool_input"]["command"].as_str().unwrap_or_default();
        let Some((mut pieces, range)) = patch::read(command) else { return Value::Null };
        let dir = self.dir_of(input);
        if let Some(private) = self.private.get(&self.agents[key].branch) {
            // The same files, in the private directory of a hidden branch.
            let root = private.root.clone();
            let there = |path: &mut String| {
                if let Some(inside) = self.tree.relative(&dir.join(&path[..])) {
                    *path = root.join(inside).display().to_string();
                }
            };
            for p in &mut pieces {
                there(&mut p.path);
                p.to.iter_mut().for_each(there);
            }
            return rewritten(command, range, &pieces);
        }
        let named = pieces.iter().flat_map(|p| [Some(&p.path), p.to.as_ref()]).flatten();
        let named = named.filter_map(|p| self.tree.relative(&dir.join(p)));
        self.sync_paths(&named.collect());
        let mut updated: BTreeMap<String, String> = BTreeMap::new();
        for p in &mut pieces {
            let What::Update(body) = &mut p.what else { continue };
            let Some(path) = self.tree.relative(&dir.join(&p.path)) else { continue };
            let Some(now) = self.model.content(&self.model.merged(), &path) else { continue };
            if patch::apply(body, &now).is_none()
                && let Some(new) = self.up_to_date(key, &path, body, &now)
                && let Some(change) = patch::between(&now, &new)
            {
                *body = change;
                updated.insert(path, util::hash(&new));
            }
        }
        // What the agent wrote, and for an old version also what will be on disk.
        let (since, pos) = (util::now_ms(), self.model.pos());
        for (call, path, tool, mut args) in self.parts(command, call, &dir) {
            let from = args["from"].as_str().unwrap_or(&path);
            if let Some(hash) = updated.get(from) {
                args["updated"] = hash.clone().into();
            }
            let pending =
                Pending { agent: key.into(), call, tool: tool.into(), input: args, since, pos };
            self.pending.entry(path).or_default().push(pending);
        }
        if updated.is_empty() { Value::Null } else { rewritten(command, range, &pieces) }
    }

    fn parts(&mut self, command: &str, call: &str, dir: &Path) -> Vec<Part> {
        let pieces = patch::read(command).map(|p| p.0).unwrap_or_default();
        let mut out: Vec<Part> = Vec::new();
        let tree = &mut self.tree;
        let mut inside = |path: &str| tree.relative(&dir.join(path)).filter(|p| !tree.ignored(p));
        for p in pieces {
            let (from, to) = (inside(&p.path), p.to.as_deref().map(&mut inside));
            let mut add = |path: String, tool, args| {
                match out.iter_mut().find(|o| o.1 == path) {
                    // The same file twice. What is on disk in the end has to do.
                    Some(before) => (before.2, before.3) = ("Patch", json!({})),
                    None => out.push((format!("{call}#{}", out.len()), path, tool, args)),
                }
            };
            match (p.what, from, to) {
                (What::Add(text), Some(path), _) => add(path, "Write", json!({ "content": text })),
                (What::Delete, Some(path), _) => add(path, "Delete", json!({})),
                (What::Update(body), Some(path), None) => {
                    add(path, "Patch", json!({ "patch": body }));
                }
                (What::Update(body), Some(from), Some(Some(to))) => {
                    add(from.clone(), "Moved", json!({}));
                    add(to, "Move", json!({ "patch": body, "from": from }));
                }
                // Out of the project, or into it.
                (What::Update(_), Some(path), Some(None)) => add(path, "Delete", json!({})),
                (What::Update(_), None, Some(Some(path))) => add(path, "Patch", json!({})),
                _ => {}
            }
        }
        out
    }

    fn take_patch(&mut self, call: &str) -> Vec<(String, Pending)> {
        let mut out = Vec::new();
        for (path, calls) in &mut self.pending {
            let mine = |p: &mut Pending| p.call.rsplit_once('#').is_some_and(|(c, _)| c == call);
            out.extend(calls.extract_if(.., mine).map(|p| (path.clone(), p)));
        }
        self.pending.retain(|_, calls| !calls.is_empty());
        out
    }

    /// What a patch to an older version the agent has seen makes of the file as it is now.
    fn up_to_date(&mut self, key: &str, path: &str, body: &str, now: &[u8]) -> Option<Vec<u8>> {
        let fits =
            |c: &Copy| Some((c.text.clone().into_bytes(), patch::apply(body, c.text.as_bytes())?));
        let know = self.agents.get(key)?.knows.get(path);
        let known = know.and_then(|k| k.copies().find_map(fits));
        let (before, new) = match known {
            Some(found) => found,
            // It quotes a version that we did not notice it reading.
            None => {
                let mut all = self.model.versions(path, 8).into_iter();
                let (at, text, new) = all.find_map(|(at, text)| {
                    let new = patch::apply(body, &text)?;
                    Some((at, text, new))
                })?;
                let copy = Copy { at, text: String::from_utf8(text.clone()).ok()? };
                self.after_read(key, path, copy, false);
                (text, new)
            }
        };
        let text = |b: &[u8]| String::from_utf8(b.to_vec()).ok();
        let carried = || kinds::carry_over(&text(&before)?, &text(&new)?, &text(now)?);
        let merged = carried().map(String::into_bytes);
        let merged = merged.or_else(|| util::merge3(&before, now, &new));
        Some(merged.unwrap_or_else(|| util::impose(&before, &new, now)))
    }

    /// Records what a patch did. Returns the files where the agent had an older version in mind.
    pub fn after_patch(&mut self, key: &str, input: &Value) -> BTreeSet<String> {
        let mut old = BTreeSet::new();
        let branch = self.agents[key].branch.clone();
        if self.private.contains_key(&branch) {
            self.sync_private(&branch, Some(key));
            return old;
        }
        let call = input["tool_use_id"].as_str().unwrap_or_default();
        // If Codex missed the denial, do not replay what the relay already applied.
        #[cfg(feature = "relay")]
        if self.model.store.patched(&format!("patch:{key}:{call}")).unwrap_or(false) {
            return old;
        }
        let mut parts = self.take_patch(call);
        if parts.is_empty() {
            // The daemon was not there when it started.
            let command = input["tool_input"]["command"].as_str().unwrap_or_default();
            let (since, pos) = (util::now_ms(), self.model.pos());
            for (call, path, tool, input) in self.parts(command, call, &self.dir_of(input)) {
                let (agent, tool) = (key.into(), tool.into());
                parts.push((path, Pending { agent, call, tool, input, since, pos }));
            }
        }
        let said = input["tool_response"].as_str().unwrap_or_default();
        if said.starts_with("Exit code: ") && !said.starts_with("Exit code: 0") {
            // It may have got as far as some of the files.
            self.sync_paths(&parts.into_iter().map(|p| p.0).collect());
            return old;
        }
        for (path, p) in parts {
            if !self.model.has_call(&p.call) {
                match &p.tool[..] {
                    "Moved" => continue,
                    "Delete" => self.deleted(key, &path, &p),
                    _ => {
                        if self.patched(key, &path, p) {
                            old.insert(path.clone());
                        }
                    }
                }
            }
            self.presence(key, &path);
        }
        old
    }

    /// Records one file of a patch. True if the agent had an older version in mind.
    fn patched(&mut self, key: &str, path: &str, mut p: Pending) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let start = self.model.pos();
        let paths = BTreeSet::from([path.to_string()]);
        if p.tool == "Move" {
            let from = p.input["from"].as_str().unwrap_or_default().to_string();
            self.moved(key, &from, path, &p);
            (p.tool, p.pos) = ("Patch".into(), self.model.pos());
        }
        let at = self.repo.root.join(path);
        let disk = crate::tree::settled_read(&at).ok().flatten();
        let known = self.tree.known(path).map(|(h, e)| (h.to_string(), e));
        let exec = std::fs::metadata(&at).map(|m| m.permissions().mode() & 0o100 != 0);
        let exec = exec.unwrap_or_else(|_| known.as_ref().is_some_and(|k| k.1));
        if let Some(expected) = p.input["updated"].as_str() {
            // The disk has the patch as it was brought up to date. The log gets what the agent
            // wrote and what it had seen then, and that decides.
            let hash = disk.as_ref().map(|d| util::hash(d)).filter(|h| h == expected);
            if let Some(hash) = hash {
                self.tree.adopt(path, Some((hash, exec)));
            }
            let done = self.apply_to_copy(key, path, &p.tool, &p.input, &p.call, "recovered");
            let what = match done {
                Some(false) => "applied",
                Some(true) => "clash",
                None => "no copy fits",
            };
            let name = self.agents[key].name.clone();
            let m = Measure::new("refused", &name).tool("apply_patch").path(path).detail(what);
            self.measure(m);
            if done.is_some() {
                return true;
            }
            self.tree.adopt(path, known.clone());
        }
        let makes = |base: &[u8]| apply_tool(&p.tool, &p.input, base);
        let then = self.model.content(&At::merged(p.pos), path);
        // Codex read the file again before it wrote. Somebody may have come in between.
        let right = |base: &Vec<u8>| {
            let wrote = makes(base).filter(|_| p.tool == "Patch");
            wrote.zip(disk.as_ref()).is_some_and(|(w, d)| same_but_end(&w, d))
        };
        let before = match then.as_ref().is_some_and(right) {
            true => then,
            false => {
                let all = self.model.bases(path).into_iter().map(|b| b.1);
                { all }.find(right).or(then)
            }
        };
        let wrote = makes(before.as_deref().unwrap_or_default());
        // Where the disk has something else, somebody has saved the file since.
        let actual = disk.as_ref().filter(|d| wrote.as_ref().is_none_or(|w| same_but_end(w, d)));
        if let Some(bytes) = actual.or(wrote.as_ref()) {
            self.record_tool(&p, path, before.as_deref(), bytes, exec, None);
            if disk.is_none() {
                self.sync_paths(&paths);
            } else if actual.is_none() {
                self.tree.adopt(path, known);
            }
        }
        self.settle(start, paths, "");
        false
    }

    fn deleted(&mut self, key: &str, path: &str, p: &Pending) {
        let paths = BTreeSet::from([path.to_string()]);
        if self.repo.root.join(path).exists() {
            return self.sync_paths(&paths); // Somebody has made it anew.
        }
        let from = self.model.pos();
        if self.model.files(&self.model.merged()).contains_key(path) {
            // What others added since it looked is not what it wanted to delete.
            let know = self.agents[key].knows.get(path).filter(|k| !k.unread);
            let seen = know.map_or_else(|| At::merged(p.pos), |k| k.mind.at.clone());
            self.tree.adopt(path, None);
            self.patch_change(key, Change::Delete { path }, &seen, p);
        }
        self.settle(from, paths, "");
    }

    fn moved(&mut self, key: &str, from: &str, to: &str, p: &Pending) {
        if !self.model.files(&self.model.merged()).contains_key(from) {
            return; // Done before a crash.
        }
        let known = self.tree.known(from).map(|(h, e)| (h.to_string(), e));
        let seen = self.model.merged();
        self.tree.adopt(from, None);
        if !self.patch_change(key, Change::Rename { from, to }, &seen, p) {
            // There is another file of that name.
            self.patch_change(key, Change::Delete { path: from }, &seen, p);
            return;
        }
        self.tree.adopt(to, known);
        let agent = self.agents.get_mut(key).expect("identified");
        if let Some(know) = agent.knows.remove(from) {
            agent.knows.insert(to.into(), know);
        }
        agent.watch.remove(from);
        self.mark_known(key, from);
        self.mark_known(key, to);
    }

    fn patch_change(&mut self, key: &str, change: Change, seen: &At, p: &Pending) -> bool {
        let agent = &self.agents[key];
        let by = model::agent(&agent.name, &agent.branch);
        // The call's own id is for what it writes; a move comes before that.
        let call = matches!(change, Change::Delete { .. }).then(|| p.call.clone());
        let meta = Meta { how: "patch".into(), call, ..Meta::default() };
        match self.apply(Some(key), &by, change, Some(seen), meta) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("apply_patch: {e:#}");
                false
            }
        }
    }
}

/// The same command with another patch in it. Codex still asks the person if it has to, and
/// shows them this one.
fn rewritten(command: &str, range: Range<usize>, pieces: &[Piece]) -> Value {
    let new =
        format!("{}{}{}", &command[..range.start], patch::write(pieces), &command[range.end..]);
    json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "allow",
        "updatedInput": { "command": new },
    }})
}

/// Codex ends a file with a newline where there was none.
fn same_but_end(a: &[u8], b: &[u8]) -> bool {
    same_text(a.strip_suffix(b"\n").unwrap_or(a), b.strip_suffix(b"\n").unwrap_or(b))
}
