//! `cfork codex`: Codex with our hooks, and without the review it asks for.
//!
//! Codex has a flag for that, but it lets every hook there is run unseen, also those that came
//! with a cloned repository. Codex also takes the hashes of single hooks it may trust, for one run
//! (`-c hooks.state=…`, tried with codex-cli 0.177.4). So it gets the hashes of what `cfork init`
//! writes, and all others are left to its own review. The hashes come from Codex, for a file that
//! we write for that in an empty directory. Those of the project are never taken from its own
//! file: if somebody has altered a hook of ours there, it has another hash.

use crate::init;
use crate::repo::Repo;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(15);

/// Codex, ready to be started in `dir`, and what the user should know before that.
pub fn codex(dir: &Path, args: &[String]) -> Result<(Command, Vec<String>)> {
    let mut command = Command::new("codex");
    command.current_dir(dir);
    if let [only] = args
        && ["-h", "--help", "-V", "--version"].contains(&only.as_str())
    {
        command.args(args);
        return Ok((command, Vec::new()));
    }
    let passed = Passed::new(dir, args);
    let repo = Repo::find(&passed.dir)?;
    let mut said = Vec::new();
    match trust(&repo) {
        Ok(trust) => {
            let option = trust.option();
            let mut options = vec!["-c", &option];
            options.extend(passed.options.iter().map(String::as_str));
            match hooks(&passed.dir, &options) {
                Ok(found) => {
                    #[cfg(feature = "relay")]
                    {
                        ensure!(
                            trust.runs(&found),
                            "Codex is not running the relay hooks. Check `cfork-relay doctor`. If you trust this folder and its settings, run `cfork-relay trust --folder`."
                        );
                        ensure!(
                            found.bash_env == Some(crate::codex_config::script(&repo)),
                            "Codex is not using the project's BASH_ENV. Check your Codex settings and command-line overrides."
                        );
                    }
                    said = trust.check(&found, passed.unseen);
                }
                Err(e) if crate::relay::ON => return Err(e.context("cannot check the relay hooks")),
                Err(e) => said.push(format!("could not ask Codex which hooks it will run: {e:#}")),
            }
            command.args(["-c", &option]);
        }
        Err(e) if crate::relay::ON || e.is::<NotSetUp>() => return Err(e),
        Err(e) => said.push(format!(
            "Codex did not say how to trust Clusterfork's hooks, so it will ask you: {e:#}"
        )),
    }
    command.args(args);
    Ok((command, said))
}

/// What in Codex's arguments decides which hooks there are. Only for what we tell the user:
/// whatever is missed here, no other hook is trusted for it.
struct Passed {
    dir: PathBuf,
    options: Vec<String>,
    /// The user wants all of them run.
    unseen: bool,
}

impl Passed {
    fn new(dir: &Path, args: &[String]) -> Passed {
        let mut passed = Passed { dir: dir.into(), options: Vec::new(), unseen: false };
        let mut args = args.iter().take_while(|a| *a != "--");
        while let Some(arg) = args.next() {
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
                _ => (arg.as_str(), None),
            };
            match name {
                "--dangerously-bypass-hook-trust" => passed.unseen = true,
                "-c" | "--config" | "--enable" | "--disable" => {
                    if let Some(value) = value.or_else(|| args.next().cloned()) {
                        passed.options.extend([name.into(), value]);
                    }
                }
                "-C" | "--cd" => {
                    if let Some(value) = value.or_else(|| args.next().cloned()) {
                        passed.dir = dir.join(value);
                    }
                }
                _ => {}
            }
        }
        passed
    }
}

#[derive(Debug)]
struct NotSetUp;

impl std::fmt::Display for NotSetUp {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "the hooks of this {} are not in .codex/hooks.json; run `{} init --codex` first",
            crate::relay::CFORK,
            crate::relay::CFORK
        )
    }
}

impl std::error::Error for NotSetUp {}

/// Our hooks in a project, by the name Codex has for each, with the hash of what we write.
pub struct Trust(pub BTreeMap<String, String>);

pub fn trust(repo: &Repo) -> Result<Trust> {
    let ours = init::codex_hooks()?;
    let file = repo.root.join(".codex/hooks.json");
    let there = std::fs::read_to_string(&file).unwrap_or_default();
    let there: Value = serde_json::from_str(&there).unwrap_or_default();
    let places: BTreeMap<&str, usize> = ours["hooks"]
        .as_object()
        .expect("we made it")
        .iter()
        .filter_map(|(event, groups)| {
            let at = there["hooks"][event].as_array()?.iter().position(|g| *g == groups[0])?;
            Some((event.as_str(), at))
        })
        .collect();
    if !repo.initialised()
        || places.is_empty()
        || crate::relay::ON && !places.contains_key("PreToolUse")
    {
        bail!(NotSetUp);
    }
    #[cfg(feature = "relay")]
    crate::codex_config::check(repo)?;
    let file = file.to_str().context("the path of the project is not UTF-8")?;
    let trust = hashes(&ours)?.into_iter().filter_map(|(event, hash)| {
        let (_, at) = places.iter().find(|(name, _)| snake(name) == event)?;
        Some((format!("{file}:{event}:{at}:0"), hash))
    });
    Ok(Trust(trust.collect()))
}

/// `PreToolUse` is `pre_tool_use` in the names of hooks.
fn snake(event: &str) -> String {
    let mut out = String::new();
    for c in event.chars() {
        if c.is_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// The hash of each of our hooks, by event.
fn hashes(ours: &Value) -> Result<BTreeMap<String, String>> {
    let empty = tempfile::tempdir()?;
    let dir = empty.path().canonicalize()?;
    std::fs::create_dir(dir.join(".codex"))?;
    let file = dir.join(".codex/hooks.json");
    std::fs::write(&file, ours.to_string())?;
    let project = format!("projects={{{}={{trust_level=\"trusted\"}}}}", json!(dir));
    // Without looking for a project around it.
    let found = hooks(&dir, &["-c", &project, "-c", "project_root_markers=[]"])?;
    let prefix = format!("{}:", file.display());
    let all: BTreeMap<String, String> = found
        .hooks
        .iter()
        .filter_map(|h| {
            let event = h["key"].as_str()?.strip_prefix(&prefix)?.strip_suffix(":0:0")?;
            Some((event.into(), h["currentHash"].as_str()?.into()))
        })
        .collect();
    ensure!(!all.is_empty(), "this version of Codex doesn't list hooks as expected");
    Ok(all)
}

impl Trust {
    #[cfg(feature = "relay")]
    pub fn runs(&self, found: &Found) -> bool {
        !found.untrusted
            && self.0.keys().any(|k| k.contains(":pre_tool_use:"))
            && self.0.keys().all(|key| {
                found.hooks.iter().any(|h| {
                    h["key"] == *key
                        && h["enabled"] == true
                        && (h["trustStatus"] == "trusted" || h["trustStatus"] == "managed")
                })
            })
    }

    /// For `-c`. The same quotes are right in JSON and in TOML.
    fn option(&self) -> String {
        let all = self.0.iter().map(|(k, h)| format!("{}={{trusted_hash={}}}", json!(k), json!(h)));
        format!("hooks.state={{{}}}", all.collect::<Vec<_>>().join(","))
    }

    /// What Codex makes of it.
    fn check(&self, found: &Found, unseen: bool) -> Vec<String> {
        let mut said = Vec::new();
        let of = |h: &Value, what: &str| h[what].as_str().unwrap_or_default().to_string();
        let runs = |h: &&Value| ["trusted", "managed"].contains(&&of(h, "trustStatus")[..]);
        let on = |h: &&Value| h["enabled"] == true;
        let ours = found.hooks.iter().filter(|h| self.0.contains_key(&of(h, "key")));
        let ours: Vec<&Value> = ours.collect();
        if ours.is_empty() && found.untrusted {
            said.push(
                "Codex doesn't trust this folder yet, so it ignores the hooks in it. It asks you \
                 about the folder when it starts. `codex exec` doesn't ask: there this run gets no \
                 notes, and its edits count as yours."
                    .into(),
            );
        } else if ours.is_empty() {
            said.push(
                "Codex doesn't see Clusterfork's hooks here, so it gets no notes, and its edits \
                 count as yours."
                    .into(),
            );
        } else if ours.iter().any(|h| !on(h)) {
            said.push("You have turned some of Clusterfork's hooks off: /hooks in Codex.".into());
        } else if !unseen && ours.iter().any(|h| !runs(h)) {
            said.push(
                "Codex doesn't take Clusterfork's word for its hooks. It asks you to review them; \
                 `codex exec` leaves them out without asking."
                    .into(),
            );
        }
        let others = found.hooks.iter().filter(|h| !self.0.contains_key(&of(h, "key")));
        let others: Vec<String> = others
            .filter(|h| on(h) && !runs(h))
            .map(|h| {
                let what = h["command"].as_str().or(h["tool"].as_str()).unwrap_or("a prompt");
                // It comes from a file that nobody has looked at.
                let what: String = what.chars().flat_map(|c| c.escape_debug()).take(300).collect();
                format!("  {} in {}: {what}", of(h, "eventName"), of(h, "sourcePath"))
            })
            .collect();
        if !others.is_empty() {
            let then = if unseen {
                "With --dangerously-bypass-hook-trust they run all the same."
            } else {
                "Codex asks you to review them; `codex exec` leaves them out without asking."
            };
            said.push(format!(
                "These hooks are not Clusterfork's, or have been changed, and you have not trusted \
                 them. {then}\n{}",
                others.join("\n")
            ));
        }
        said
    }
}

pub struct Found {
    pub hooks: Vec<Value>,
    /// The project's own settings are left out, because the folder is not trusted.
    pub untrusted: bool,
    #[cfg(feature = "relay")]
    pub bash_env: Option<PathBuf>,
}

/// The hooks that Codex would have in a directory. It starts no session and runs none of them.
fn hooks(dir: &Path, options: &[&str]) -> Result<Found> {
    Server::start(dir, options, None)?.hooks(dir)
}

/// `codex app-server`, for questions about its settings.
pub struct Server {
    process: Child,
    to: ChildStdin,
    lines: mpsc::Receiver<String>,
    asked: u32,
}

impl Server {
    /// With another `CODEX_HOME` than ours, if one is given.
    pub fn start(dir: &Path, options: &[&str], home: Option<&Path>) -> Result<Server> {
        let mut command = Command::new("codex");
        command.args(options).arg("app-server").current_dir(dir);
        if let Some(home) = home {
            command.env("CODEX_HOME", home);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut process = command.spawn().context("cannot start codex")?;
        let to = process.stdin.take().expect("piped");
        let from = BufReader::new(process.stdout.take().expect("piped"));
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in from.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Server { process, to, lines, asked: 0 };
        let client = json!({ "name": "cfork", "version": env!("CARGO_PKG_VERSION") });
        server.ask("initialize", json!({ "clientInfo": client }))?;
        writeln!(server.to, "{}", json!({ "method": "initialized" }))?;
        Ok(server)
    }

    pub fn ask(&mut self, method: &str, params: Value) -> Result<Value> {
        self.asked += 1;
        let id = self.asked;
        writeln!(self.to, "{}", json!({ "id": id, "method": method, "params": params }))
            .context("`codex app-server` is gone")?;
        let until = Instant::now() + PATIENCE;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let line =
                self.lines.recv_timeout(left).context("no answer from `codex app-server`")?;
            let Ok(mut answer) = serde_json::from_str::<Value>(&line) else { continue };
            if answer["id"] == id && answer.get("method").is_none() {
                if let Some(error) = answer.get("error") {
                    bail!("{}", error["message"].as_str().unwrap_or("Codex says no"));
                }
                return Ok(answer["result"].take());
            }
        }
    }

    pub fn hooks(&mut self, dir: &Path) -> Result<Found> {
        let mut list = self.ask("hooks/list", json!({ "cwds": [dir] }))?;
        let Value::Array(hooks) = list["data"][0]["hooks"].take() else {
            bail!("this version of Codex doesn't list hooks as expected");
        };
        let config = self.ask("config/read", json!({ "cwd": dir, "includeLayers": true }));
        #[cfg(feature = "relay")]
        let bash_env = config
            .as_ref()
            .ok()
            .and_then(|c| c["config"]["shell_environment_policy"]["set"]["BASH_ENV"].as_str())
            .map(PathBuf::from);
        let layers = config.map(|mut c| c["layers"].take()).unwrap_or_default();
        let untrusted = layers.as_array().is_some_and(|l| {
            l.iter().any(|l| l["name"]["type"] == "project" && l["disabledReason"].is_string())
        });
        Ok(Found {
            hooks,
            untrusted,
            #[cfg(feature = "relay")]
            bash_env,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
