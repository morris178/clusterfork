//! `cfork trust`: the person's word, given once, that Codex may run our hooks.
//!
//! T3 Code starts Codex itself and for all projects together, so nothing can be said at the start
//! as in `launch.rs`. Codex keeps such a word in its own `config.toml`, as a hash for each hook. We
//! have Codex's app server write there what its `/hooks` would write, for exactly the hooks that
//! `cfork init` makes. In `.git/cfork` we keep what that was, to be able to take it back.
//!
//! The folder is another matter (tried with codex-cli 0.177.4). Who trusts that also lets the project's own settings for Codex
//! apply, so it is never included without being named.

use crate::agents::{Harness, Hooks};
use crate::core::Core;
use crate::daemon;
use crate::launch::{self, Server};
use crate::relay::{CFORK, cfork};
use crate::repo::Repo;
use crate::store::Entry;
use crate::util;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What we had saved in one of the person's Codex homes.
#[derive(Serialize, Deserialize)]
struct Saved {
    home: PathBuf,
    /// Codex's name for a hook, and its hash.
    hooks: BTreeMap<String, String>,
    /// The folder, if it was not trusted before.
    folder: Option<String>,
}

fn record(repo: &Repo) -> PathBuf {
    repo.state().join("trusted.json")
}

fn saved(repo: &Repo) -> Vec<Saved> {
    let text = std::fs::read(record(repo)).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn keep(repo: &Repo, all: &[Saved]) -> Result<()> {
    if all.is_empty() {
        let _ = std::fs::remove_file(record(repo));
        return Ok(());
    }
    Ok(std::fs::write(record(repo), serde_json::to_vec_pretty(all)?)?)
}

/// Where the person has said yes to all projects. Outside of any of them, so that none can bring
/// it along.
fn agreement() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let config = var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")))?;
    // The relay runs an edit inside PreToolUse. Trust in the ordinary build
    // should not opt anyone into that, or vice versa.
    Some(config.join(CFORK).join("codex-hooks-trusted"))
}

pub fn agreed() -> bool {
    agreement().is_some_and(|f| f.is_file())
}

pub fn agree() -> Result<String> {
    let file = agreement().context("neither XDG_CONFIG_HOME nor HOME is set")?;
    std::fs::create_dir_all(file.parent().expect("has one"))?;
    std::fs::write(
        &file,
        format!(
            "From `{CFORK} trust --always`: `{CFORK} init` trusts Clusterfork's own hooks in Codex.\n\
         `{CFORK} trust --undo --always` or deleting this file ends that.\n"
        ),
    )?;
    Ok(format!(
        "From now on `{CFORK} init` does this in every project, for Clusterfork's hooks only. That \
         is noted in {}; `{CFORK} trust --undo --always` ends it.",
        file.display()
    ))
}

pub fn disagree() -> Result<Option<String>> {
    let Some(file) = agreement().filter(|f| f.is_file()) else { return Ok(None) };
    std::fs::remove_file(file)?;
    Ok(Some(format!("`{CFORK} init` no longer trusts hooks by itself.")))
}

/// Whether an agent is calling. Its word is not the person's.
pub fn by_agent() -> bool {
    let set = |name: &&str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let names = ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID", "CODEX_SESSION_ID"];
    names.iter().chain(&["T3CODE_THREAD_ID"]).any(set)
}

fn entries(config: &Value, at: [&str; 2]) -> Value {
    config["config"][at[0]][at[1]].clone()
}

/// Saves it. `folder` stands for the project's own settings too.
pub fn save(repo: &Repo, folder: bool) -> Result<Vec<String>> {
    let root = repo.root.to_str().context("the path of the project is not UTF-8")?;
    let launch::Trust(ours) = launch::trust(repo)?;
    let mut server = Server::start(&repo.root, &[], None)?;
    let untrusted = server.hooks(&repo.root)?.untrusted;
    let layers = server.ask("config/read", json!({ "includeLayers": true }))?["layers"].take();
    let user = layers.as_array().and_then(|l| l.iter().find(|l| l["name"]["type"] == "user"));
    let file = user.and_then(|l| l["name"]["file"].as_str()).map(PathBuf::from);
    let file = file.context("Codex does not say where its settings are")?;
    let home = file.parent().context("Codex's settings are in no directory")?.to_path_buf();

    // Before it is done, so that it can be taken back in any case.
    let mut all = saved(repo);
    let at = all.iter().position(|s| s.home == home).unwrap_or_else(|| {
        all.push(Saved { home: home.clone(), hooks: BTreeMap::new(), folder: None });
        all.len() - 1
    });
    let old: Vec<String> =
        all[at].hooks.keys().filter(|k| !ours.contains_key(*k)).cloned().collect();
    all[at].hooks.extend(ours.clone());
    if folder && untrusted {
        all[at].folder = Some(root.into());
    }
    keep(repo, &all)?;

    let state = ours.iter().map(|(k, hash)| (k.clone(), json!({ "trusted_hash": hash })));
    let state = Value::Object(state.collect());
    let upsert = |path: &str, value: Value| json!({ "keyPath": path, "mergeStrategy": "upsert", "value": value });
    let mut edits = vec![upsert("hooks.state", state)];
    if folder && untrusted {
        edits.push(upsert("projects", json!({ root: { "trust_level": "trusted" } })));
    }
    server.ask("config/batchWrite", json!({ "edits": edits, "reloadUserConfig": true }))?;
    forget(&mut server, &all[at], &old)?;
    all[at].hooks = ours.clone();
    keep(repo, &all)?;
    drop(server);

    // As the next session will find it.
    let mut server = Server::start(&repo.root, &[], Some(&home))?;
    let now = entries(&server.ask("config/read", json!({}))?, ["hooks", "state"]);
    ensure!(
        ours.iter().all(|(k, hash)| now[k]["trusted_hash"] == hash[..]),
        "Codex has not kept it in {}",
        file.display()
    );
    let found = server.hooks(&repo.root)?;
    let runs = |h: &&Value| h["trustStatus"] == "trusted" && h["enabled"] == true;
    let running = found.hooks.iter().filter(|h| ours.contains_key(h["key"].as_str().unwrap_or("")));
    ensure!(
        found.untrusted || running.filter(runs).count() == ours.len(),
        "Codex has it in {}, but does not run the hooks; look at /hooks in Codex",
        file.display()
    );
    let mut said = vec![format!(
        "Codex runs Clusterfork's {} hooks in {root} without asking, also in T3 Code, from the next \
         session on. That is saved in {}; `{CFORK} trust --undo` takes it back.",
        ours.len(),
        file.display()
    )];
    if folder && untrusted {
        said.push(
            "The folder is trusted too. Codex now also follows this project's own .codex/config.toml \
             and rules, and reviews other hooks in it with you as before."
                .into(),
        );
    } else if found.untrusted {
        said.push(FOLDER.into());
    }
    Ok(said)
}

pub const FOLDER: &str = concat!(
    "\
But Codex doesn't trust the folder itself yet, and until then it ignores every hook in it. `codex` \
asks you about that when you start it there; T3 Code and `codex exec` don't ask, and leave the hooks \
out. `",
    cfork!(),
    " trust --folder` settles it. It also makes Codex follow the project's own \
.codex/config.toml, so do that only for a project you would trust with that."
);

/// Takes hooks out of Codex's settings, if they are still as we put them there.
fn forget(server: &mut Server, saved: &Saved, keys: &[String]) -> Result<usize> {
    let now = entries(&server.ask("config/read", json!({}))?, ["hooks", "state"]);
    let mut edits = Vec::new();
    for key in keys {
        if now[key]["trusted_hash"].as_str() != saved.hooks.get(key).map(String::as_str) {
            continue;
        }
        // The person may have switched it off as well. That stays.
        let alone =
            now[key].as_object().is_some_and(|o| o.values().filter(|v| !v.is_null()).count() == 1);
        let rest = if alone { "" } else { ".trusted_hash" };
        let path = format!("hooks.state.{}{rest}", json!(key));
        edits.push(json!({ "keyPath": path, "mergeStrategy": "replace", "value": null }));
    }
    let count = edits.len();
    if count > 0 {
        server.ask("config/batchWrite", json!({ "edits": edits, "reloadUserConfig": true }))?;
    }
    Ok(count)
}

/// Takes back all that `save` did for this project.
pub fn undo(repo: &Repo) -> Result<Vec<String>> {
    let mut said = Vec::new();
    let mut all = saved(repo);
    while let Some(one) = all.last() {
        let mut server = Server::start(&repo.root, &[], Some(&one.home))?;
        let keys: Vec<String> = one.hooks.keys().cloned().collect();
        let count = forget(&mut server, one, &keys)?;
        let mut what = format!("the trust in {count} hooks");
        if let Some(folder) = &one.folder {
            let now = entries(&server.ask("config/read", json!({}))?, ["projects", folder]);
            if now["trust_level"] == "trusted" {
                let path = format!("projects.{}", json!(folder));
                let edit = json!({ "keyPath": path, "mergeStrategy": "replace", "value": null });
                server.ask("config/batchWrite", json!({ "edits": [edit] }))?;
                what += " and in the folder";
            }
        }
        said.push(format!("Took {what} out of {}.", one.home.join("config.toml").display()));
        all.pop();
        keep(repo, &all)?;
    }
    Ok(said)
}

/// What keeps Codex from running our hooks here, if it is started like any other program.
pub fn lacking(repo: &Repo) -> Result<Option<String>> {
    let trust = launch::trust(repo)?;
    let ours = &trust.0;
    let mut server = Server::start(&repo.root, &[], None)?;
    let now = entries(&server.ask("config/read", json!({}))?, ["hooks", "state"]);
    let hooks = ours.iter().all(|(k, hash)| now[k]["trusted_hash"] == hash[..]);
    let found = server.hooks(&repo.root)?;
    let folder = !found.untrusted;
    #[cfg(feature = "relay")]
    if folder {
        if found.bash_env != Some(crate::codex_config::script(repo)) {
            return Ok(Some("Codex is not using the project's BASH_ENV. Check your Codex settings and restart Codex.".into()));
        }
        if hooks && !trust.runs(&found) {
            return Ok(Some(
                "Codex is skipping some relay hooks. Check /hooks, then restart Codex.".into(),
            ));
        }
    }
    Ok(match (hooks, folder) {
        (true, true) => None,
        (true, false) => Some(FOLDER.trim_start_matches("But ").into()),
        (false, _) => Some(format!(
            "Plain `codex` and T3 Code don't run Clusterfork's hooks here until you have trusted \
             them: `{CFORK} trust{}`, or /hooks in Codex.",
            if folder { "" } else { " --folder" }
        )),
    })
}

// ---- Codex at work, and no word from it ----

/// How long to leave it at an answer.
const AGAIN: i64 = 120_000;

#[derive(Default)]
pub struct Silence {
    /// Something was saved and no agent has said that it was it.
    pub heard: bool,
    asked: i64,
    asking: bool,
    /// For `cfork status`.
    pub warning: Option<String>,
}

/// Codex leaves out hooks without a word. Then its edits look like the person's, and nothing else
/// tells. Called every second; what takes time is done beside it.
pub fn listen(core: &Arc<Mutex<Core>>) {
    let mut guard = daemon::lock(core);
    let now = util::now_ms();
    let reporting = guard.agents.values().any(|a| {
        a.harness == Harness::Codex
            && matches!(a.hooks, Hooks::Seen)
            && !a.ended
            && now - a.last < 600_000
    });
    if reporting {
        guard.silence.warning = None;
        guard.silence.heard = false;
        return;
    }
    let again = guard.silence.warning.is_some();
    let silence = &mut guard.silence;
    if silence.asking || !(silence.heard || again) || now - silence.asked < AGAIN {
        return;
    }
    silence.heard = false;
    silence.asked = now;
    let repo = guard.repo.clone();
    let hooks = std::fs::read_to_string(repo.root.join(".codex/hooks.json")).unwrap_or_default();
    if !hooks.contains("cfork") {
        guard.silence.warning = None;
        return;
    }
    guard.silence.asking = true;
    drop(guard);
    let core = core.clone();
    std::thread::spawn(move || {
        let lacking =
            if again || codex_near(&repo.root) { lacking(&repo).ok().flatten() } else { None };
        let mut core = daemon::lock(&core);
        core.silence.asking = false;
        let before = std::mem::replace(
            &mut core.silence.warning,
            lacking.map(|l| {
                format!(
                    "Files changed here that no agent has reported, and a Codex is running that may \
                     have done it. They count as yours. {l}"
                )
            }),
        );
        // Once, where the person finds what others told them. The warning goes when it is over.
        if before.is_none() && core.silence.warning.is_some() {
            let text =
                "Codex seems to have worked here without Clusterfork's hooks. What it changed \
                        until you settle that counts as yours."
                    .into();
            let entry = Entry::Tell { from: "clusterfork".into(), to: core.human.clone(), text };
            let pos = core.model.pos();
            if let Err(e) = core.model.store.note(pos, &entry) {
                eprintln!("{e:#}");
            }
        }
    });
}

/// Whether a Codex is at work in the folder, or one that serves any folder, as T3 Code has it.
fn codex_near(root: &Path) -> bool {
    if crate::system::like_macos() {
        return codex_by_ps(root);
    }
    let Ok(processes) = std::fs::read_dir("/proc") else { return false };
    processes.flatten().any(|p| {
        let at = p.path();
        let name = std::fs::read_to_string(at.join("comm")).unwrap_or_default();
        if !name.starts_with("codex") {
            return false;
        }
        let args = std::fs::read(at.join("cmdline")).unwrap_or_default();
        args.split(|b| *b == 0).any(|a| a == b"app-server")
            || std::fs::read_link(at.join("cwd")).is_ok_and(|d| d.starts_with(root))
    })
}

/// The same without `/proc`. Called rarely, and not in the daemon's way.
fn codex_by_ps(root: &Path) -> bool {
    let ask = |program: &str, args: &[&str]| {
        let out = std::process::Command::new(program).args(args).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    };
    let me = rustix::process::getuid().as_raw().to_string();
    // The program's own name, and the one that it was started by.
    let of = ["-ww", "-U", &me, "-o", "pid=", "-o", "ucomm=", "-o", "args="];
    ask("ps", &of).lines().any(|line| {
        let mut words = line.split_whitespace();
        let Some(pid) = words.next() else { return false };
        let is_codex = |w: &str| w.rsplit('/').next().is_some_and(|n| n.starts_with("codex"));
        if !words.clone().take(2).any(is_codex) {
            return false;
        }
        // `n/home/hana/project`
        let there = |l: &str| l.strip_prefix('n').is_some_and(|d| Path::new(d).starts_with(root));
        words.any(|w| w == "app-server")
            || ask("lsof", &["-w", "-a", "-d", "cwd", "-Fn", "-p", pid]).lines().any(there)
    })
}
