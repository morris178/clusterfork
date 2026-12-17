//! Codex would write even after a successful PreToolUse. Make the whole request
//! here and always refuse that second write. There will be no PostToolUse.

use super::Who;
use crate::core::Core;
use crate::hooks::deny;
use crate::model::{Change, Done, Model};
use crate::patch::{self, Piece, What};
use crate::store::{Meta, Store};
use anyhow::{Context, Result, bail, ensure};
use cfork_core::At;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

struct File {
    path: String,
    to: Option<String>,
    seen: At,
    bytes: Option<Vec<u8>>,
    input: Value,
}

impl Core {
    pub fn relay_patch(&mut self, key: &str, input: &Value) -> Value {
        if let Some(parent) = input["parent_tool_use_id"].as_str() {
            self.shells.retain(|s| s.call != parent || s.agent != key);
        }
        match self.ask_patch(key, input) {
            Ok(note) => deny(&format!(
                "[clusterfork] Done: cfork-relay applied this patch for you. Don't repeat it.{note}"
            )),
            Err(e) => deny(&format!("[clusterfork] Nothing was changed. {e:#}")),
        }
    }

    fn ask_patch(&mut self, key: &str, input: &Value) -> Result<String> {
        ensure!(input["tool_target_is_remote"] != true, "Cannot apply a remote patch locally.");
        let call = input["tool_use_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing patch call id.")?;
        let receipt = format!("patch:{key}:{call}");
        if self.model.store.patched(&receipt)? {
            return Ok(String::new());
        }
        let command = input["tool_input"]["command"].as_str().context("Missing patch.")?;
        let (mut pieces, _) = patch::read(command).context("Cannot read this patch.")?;
        let agent = &self.agents[key];
        let who =
            Who { key: Some(key.into()), name: agent.name.clone(), branch: agent.branch.clone() };
        let dir = self.dir_of(input);
        let mut paths = BTreeSet::new();
        for p in &mut pieces {
            for name in std::iter::once(&mut p.path).chain(&mut p.to) {
                let args = json!({ "path": dir.join(&*name) });
                *name = self.file_meant(&who, &args, "path")?;
                ensure!(
                    paths.insert(name.clone()),
                    "{name} occurs twice. Combine its hunks into one update."
                );
            }
        }
        for path in &paths {
            for parent in Path::new(path).ancestors().skip(1).filter_map(Path::to_str) {
                ensure!(!paths.contains(parent), "{parent} cannot be both a file and a folder.");
            }
        }
        self.sync_paths(&paths);
        if self.private.contains_key(&who.branch) {
            self.sync_private(&who.branch, Some(key));
        }
        ensure!(
            !(self.repo.index_locked() && self.repo.git_at_work())
                && paths.is_disjoint(&self.later),
            "Git is changing the project. Try again."
        );
        let tree = self.tree_for(&who.branch);
        for path in &paths {
            tree.check_put(path)?;
        }
        let home = self.model.home(&who.branch);
        let files = pieces
            .into_iter()
            .map(|p| self.patch_file(key, &home, p))
            .collect::<Result<Vec<_>>>()?;
        let from = self.model.pos();
        let meta = Meta { how: "patch".into(), call: Some(receipt.clone()), ..Meta::default() };

        // Hold the log open until every change has passed the same merge and clash
        // checks as a single request. Don't publish files or notes inside it.
        self.model.store.begin_patch()?;
        let written = self.record_patch(&who, &files, &meta).and_then(|done| {
            self.model.store.commit_patch(&receipt)?;
            Ok(done)
        });
        let written = match written {
            Ok(done) => done,
            Err(e) => {
                let reload = self
                    .model
                    .store
                    .abort_patch()
                    .and_then(|()| Store::open(&self.repo.state()))
                    .and_then(|store| Model::load(&self.repo, store));
                self.model = reload.unwrap_or_else(|error| {
                    // As on a failed log write, never serve from an uncommitted model.
                    eprintln!("cannot reload the log after refusing a patch: {error:#}");
                    std::process::exit(3)
                });
                return Err(e);
            }
        };
        for (file, (done, moved)) in files.iter().zip(written) {
            let path = &file.path;
            if file.bytes.is_some() {
                self.after_write(Some(key), path, &done, Some(("Patch", &file.input)));
            } else {
                self.note_dependence(key, path, &done.edits);
            }
            if let (Some(to), Some(moved)) = (&file.to, moved) {
                self.note_dependence(key, to, &moved.edits);
                let agent = self.agents.get_mut(key).expect("identified");
                if let Some(know) = agent.knows.remove(path) {
                    agent.knows.insert(to.clone(), know);
                }
                agent.watch.remove(path);
                self.mark_known(key, path);
                self.mark_known(key, to);
            }
        }
        self.settle(from, paths.clone(), &who.name);
        for path in &paths {
            self.presence(key, path);
        }
        Ok(self.became(&who, from, &paths))
    }

    fn patch_file(&self, key: &str, home: &At, piece: Piece) -> Result<File> {
        let Piece { path, to, what } = piece;
        let agent = &self.agents[key];
        let root = &self.private.get(&agent.branch).unwrap_or(&self.tree).root;
        let absent = |name: &str| -> Result<()> {
            let exists = root.join(name).try_exists()? || self.model.content(home, name).is_some();
            ensure!(!exists, "{name} already exists. Update it instead.");
            Ok(())
        };
        if let Some(to) = &to {
            absent(to)?;
        }
        let mut file = File { path, to, seen: home.clone(), bytes: None, input: Value::Null };
        let path = &file.path;
        if let What::Add(text) = what {
            absent(path)?;
            file.bytes = Some(text.into_bytes());
            return Ok(file);
        }
        let current =
            self.model.content(home, path).with_context(|| format!("{path} does not exist."))?;
        let What::Update(body) = what else {
            if let Some(know) = agent.knows.get(path).filter(|k| !k.unread) {
                ensure!(
                    know.mind.text.as_bytes() == current,
                    "{path} changed since you read it. Read it again before deleting it."
                );
            }
            return Ok(file);
        };
        ensure!(file.to.is_some() || !body.is_empty(), "Empty update to {path}.");
        file.input = json!({ "patch": body });
        file.bytes = patch::apply(&body, &current);
        if file.bytes.is_none() {
            // As in the ordinary build, the patch may quote a recent version
            // that we didn't notice the agent reading.
            let known = self
                .on_copy(key, path, "Patch", &file.input)
                .and_then(|(at, bytes)| Some((at?, bytes)));
            let recent = || {
                self.model
                    .versions(path, 8)
                    .into_iter()
                    .find_map(|(at, old)| Some((at, patch::apply(&body, &old)?)))
            };
            let Some((at, bytes)) = known.or_else(recent) else {
                bail!("The lines in {path} do not match the file or an earlier copy.");
            };
            ensure!(
                self.model.files(&at).get(path) == self.model.files(home).get(path),
                "{path} has been replaced. Read it again."
            );
            file.seen = at;
            file.bytes = Some(bytes);
        }
        Ok(file)
    }

    fn record_patch(
        &mut self,
        who: &Who,
        files: &[File],
        meta: &Meta,
    ) -> Result<Vec<(Done, Option<Done>)>> {
        let mut written = Vec::new();
        for file in files {
            let path = &file.path;
            let record = |this: &mut Self, change, seen: &At| -> Result<Done> {
                let done = this.apply(who.key(), &who.actor(), change, Some(seen), meta.clone())?;
                ensure!(done.wrong.is_empty(), "{path} could not be recorded exactly.");
                for clash in &done.clashes {
                    let mut involved =
                        clash.winners.iter().chain(&clash.dependents).chain([&clash.loser]);
                    ensure!(
                        !involved.any(|e| done.edits.contains(e)),
                        "The change to {path} clashes with another edit. Read it again and reconcile the changes."
                    );
                }
                Ok(done)
            };
            let change = match &file.bytes {
                Some(bytes) => Change::Write { path, bytes, exec: None },
                None => Change::Delete { path },
            };
            let done = record(self, change, &file.seen)?;
            let moved = if let Some(to) = &file.to {
                let home = self.model.home(&who.branch);
                Some(record(self, Change::Rename { from: path, to }, &home)?)
            } else {
                None
            };
            written.push((done, moved));
        }
        Ok(written)
    }
}
