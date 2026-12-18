//! Ordinary checks always run. Only the project's explicitly named, non-interactive
//! validator may share a result. Its build lock also serializes receipt publication.
use crate::agents::Item;
use crate::commands::{Reply, say};
use crate::core::Core;
use crate::measure::Measure;
use crate::repo::Repo;
use crate::{affected, builds, check_queue, client, daemon, landing, needs, output, util};
use anyhow::{Context, Result, bail, ensure};
use cfork_core::At;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;
use tempfile::NamedTempFile;

struct Timing {
    requested: i64,
    start: Instant,
    queue_ms: u64,
    setup_ms: u64,
    run_ms: u64,
    command: String,
}

impl Timing {
    fn new(command: &[String]) -> Self {
        let bytes = serde_json::to_vec(command).expect("strings serialize");
        Self {
            requested: util::now_ms(),
            start: Instant::now(),
            queue_ms: 0,
            setup_ms: 0,
            run_ms: 0,
            command: util::hash(&bytes),
        }
    }
    fn acquired(&mut self) {
        self.queue_ms = self.start.elapsed().as_millis() as u64;
    }
    fn ready(&mut self) {
        self.setup_ms = self.start.elapsed().as_millis() as u64 - self.queue_ms;
    }
    fn ran(&mut self) {
        self.run_ms = self.start.elapsed().as_millis() as u64 - self.queue_ms - self.setup_ms;
    }
    fn record(&self, repo: &Repo, plan: &Value, result: &str, code: i32, extra: Value) {
        let elapsed = self.start.elapsed().as_millis() as u64;
        let timing = json!({"requested":self.requested,"queue_ms":self.queue_ms,"setup_ms":self.setup_ms,
            "run_ms":self.run_ms,"elapsed_ms":elapsed,"command_id":self.command,"tree":plan["tree"],"view":plan["view"],
            "result":result,"exit":code});
        if let Err(e) = client::ask(repo, "check_done", json!({"timing":timing,"extra":extra})) {
            eprintln!("cfork: could not report check: {e:#}");
        }
    }
}

pub fn run(
    repo: &Repo,
    mut args: Value,
    mut copy: Value,
    mut command: Vec<String>,
    again: Vec<String>,
    quick: bool,
) -> Result<ExitCode> {
    if quick {
        copy["view"] = format!("quick-{}", copy["view"].as_str().context("missing view")?).into();
    }
    let mut time = Timing::new(&command);
    let held =
        landing::hold(repo, &copy, command.last().context("missing command")?, &mut || Ok(()))?;
    time.acquired();
    let dir = &held.path;
    args["dir"] = dir.to_str().context("a path that is not text")?.into();
    let r = landing::prepare(repo, "check_prepare", &args)?;
    eprintln!(
        "cfork: running on {} in {}{}",
        r.data["view"].as_str().unwrap_or_default(),
        dir.display(),
        r.text
    );
    if args["affected"] == true {
        command.extend(affected::select(repo, &r.data)?);
        time.command = util::hash(&serde_json::to_vec(&command)?);
    }
    crate::give_modules(repo, dir);
    time.ready();
    let done = needs::run(dir, Command::new(&command[0]).args(&command[1..]), None);
    time.ran();
    let status = done.as_ref().ok().and_then(|(s, _)| s.code()).unwrap_or(1);
    time.record(repo, &r.data, if quick { "quick" } else { "ran" }, status, Value::Null);
    let (status, failure) = done.with_context(|| command[0].clone())?;
    needs::tell_whose(repo, &r.data, &failure, &again);
    Ok(crate::code(status))
}

/// Include command, execution environment and dependency install markers. The
/// validator explicitly agrees not to depend on the caller's session identity.
fn fingerprint(repo: &Repo, command: &str) -> String {
    let mut hash = blake3::Hasher::new();
    let mut add = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    add(command.as_bytes());
    add(daemon::build().as_bytes());
    for (name, value) in std::env::vars_os().collect::<BTreeMap<_, _>>() {
        if matches!(
            name.to_str(),
            Some(
                "_" | "PWD"
                    | "OLDPWD"
                    | "SHLVL"
                    | "CFORK_SESSION"
                    | "CFORK_BRANCH"
                    | "CFORK_AGENT"
                    | "CLAUDE_CODE_SESSION_ID"
                    | "CLAUDE_PID"
                    | "CLAUDE_CODE_ENTRYPOINT"
                    | "CLAUDE_CODE_SHELL_SESSION_ID"
                    | "CODEX_THREAD_ID"
                    | "CODEX_SESSION_ID"
                    | "T3CODE_THREAD_ID"
            )
        ) {
            continue;
        }
        add(name.as_encoded_bytes());
        add(value.as_encoded_bytes());
    }
    for file in [
        "node_modules",
        "node_modules/.modules.yaml",
        "node_modules/.package-lock.json",
        "node_modules/.yarn-state.yml",
        "node_modules/.yarn-integrity",
        ".env",
        ".env.local",
    ] {
        let modified = fs::metadata(repo.root.join(file)).and_then(|m| m.modified()).ok();
        add(format!("{modified:?}").as_bytes());
    }
    hash.finalize().to_hex().to_string()
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    fingerprint: String,
    tree: String,
    head: Option<String>,
    finished: i64,
    exit: u8,
}

impl Receipt {
    fn matches(&self, plan: &Value, key: &str, requested: i64, fresh: bool) -> bool {
        let age = util::now_ms() - self.finished;
        self.fingerprint == key
            && plan["tree"] == self.tree
            && plan["head"] == json!(self.head)
            && age >= 0
            && (self.finished > requested || (!fresh && self.exit == 0 && age <= 30_000))
    }
}

pub fn shared(repo: &Repo, background: bool, fresh: bool, notify: bool) -> Result<ExitCode> {
    let command = check_queue::command(repo)
        .context("set the project validator with git config cfork.sharedCheck '<command>'")?;
    let copy = client::ask(repo, "copy", json!({"background":background}))?.data;
    if background {
        let mut child = Command::new(&daemon::program().0);
        child.arg("-C").arg(&repo.root).args(["check", "--shared", "--notify"]);
        if fresh {
            child.arg("--fresh");
        }
        if let Some(key) = copy["caller"].as_str() {
            child.env("CFORK_SESSION", key);
        }
        let id =
            child.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?.id();
        println!("Shared validation requested (pid {id}). Check status for the result.");
        return Ok(ExitCode::SUCCESS);
    }
    if notify {
        let _ = rustix::process::setsid();
    }
    let result = validate(repo, &command, &copy, fresh, notify);
    if result.is_err() && notify {
        let _ = client::ask(repo, "check_done", json!({"extra":{"notify":true,"error":true}}));
    }
    result
}

fn validate(
    repo: &Repo,
    command: &str,
    copy: &Value,
    fresh: bool,
    notify: bool,
) -> Result<ExitCode> {
    let state = repo.views().join(".checks");
    fs::create_dir_all(&state)?;
    let receipt = state.join("result.json");
    let log = state.join("shared.log");
    let validation = [command.to_string()];
    let mut time = Timing::new(&validation);
    // One coordinator for this repository. A waiter asks for the latest tree
    // *after* obtaining the lock, so pending requests fold into one follow-up.
    let held = landing::hold(
        repo,
        &json!({"view":"shared","by":copy["by"]}),
        "shared validation",
        &mut || Ok(()),
    )?;
    time.acquired();
    let dir = &held.path;
    let plan = |inspect: bool| -> Result<Value> {
        ensure!(
            check_queue::command(repo).as_deref() == Some(command),
            "cfork.sharedCheck changed. Request validation again"
        );
        let r = landing::prepare(repo, "check_prepare", &json!({"dir":dir,"inspect":inspect}))?;
        ensure!(
            r.data["incomplete"] == false,
            "merged has unread or stuck files, try again when they settle"
        );
        Ok(r.data)
    };
    for attempt in 0..3 {
        if attempt > 0 {
            time = Timing::new(&validation);
        }
        let mut view = plan(false)?;
        let tree = view["tree"].as_str().context("no tree")?.to_owned();
        view["view"] = "shared".into();
        let key = fingerprint(repo, command);
        let last = fs::read(&receipt).ok().and_then(|b| serde_json::from_slice::<Receipt>(&b).ok());
        let (exit, action, failure) = if let Some(last) = last
            && last.matches(&view, &key, time.requested, fresh)
            && log.is_file()
        {
            time.ready();
            let how = if last.finished > time.requested { "joined" } else { "reused" };
            eprintln!("cfork: {how} shared validation on {tree}");
            (last.exit, how, diagnose(dir, &log, last.exit)?)
        } else {
            // Invalidate before launching, including a forced rerun which
            // might be interrupted between replacing the log and the receipt.
            match fs::remove_file(&receipt) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            crate::core::own_modules(&repo.root, dir)?;
            let file = NamedTempFile::new_in(&state)?;
            let mut child = Command::new("sh");
            child
                .arg("-c")
                .arg(command)
                .current_dir(dir)
                .stdin(Stdio::null())
                .stdout(file.as_file().try_clone()?)
                .stderr(file.as_file().try_clone()?);
            builds::environment(&mut child, dir);
            eprintln!("cfork: shared validation on merged {tree}");
            let end = Instant::now() + landing::timeout(repo)?;
            time.ready();
            let status = output::logged(&mut child, &mut || {
                ensure!(Instant::now() < end, "shared validation timed out (cfork.landTimeout)");
                Ok(())
            });
            time.ran();
            let status = match status {
                Ok(s) => s,
                Err(e) => {
                    time.record(repo, &view, "interrupted", 1, json!({}));
                    return Err(e);
                }
            };
            let exit = status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1);
            let current = match plan(true) {
                Ok(plan) => plan,
                Err(e) => {
                    time.record(repo, &view, "interrupted", 1, json!({}));
                    return Err(e);
                }
            };
            if current["tree"] != view["tree"]
                || current["head"] != view["head"]
                || fingerprint(repo, command) != key
            {
                time.record(repo, &view, "superseded", exit.into(), json!({}));
                eprintln!(
                    "cfork: inputs changed during validation, discarding the result for {tree}"
                );
                continue;
            }
            file.persist(&log)?;
            let result = Receipt {
                fingerprint: key,
                tree: tree.clone(),
                head: serde_json::from_value(view["head"].clone())?,
                finished: util::now_ms(),
                exit,
            };
            let file = NamedTempFile::new_in(&state)?;
            serde_json::to_writer(&file, &result)?;
            file.persist(&receipt)?;
            (exit, "ran", diagnose(dir, &log, exit)?)
        };
        let extra =
            json!({"notify":notify,"at":view["at"],"log":view["log"],"places":failure.places});
        time.record(repo, &view, action, exit.into(), extra);
        if !notify {
            io::copy(&mut File::open(&log)?, &mut io::stdout())?;
            needs::tell_whose(repo, &view, &failure, &[]);
        }
        return Ok(ExitCode::from(exit));
    }
    bail!(
        "merged changed during three validation runs. No current result, try again when edits settle"
    )
}

fn diagnose(dir: &Path, log: &Path, exit: u8) -> Result<needs::Failure> {
    if exit == 0 {
        return Ok(needs::Failure::default());
    }
    let mut file = File::open(log)?;
    file.seek(SeekFrom::Start(file.metadata()?.len().saturating_sub(1024 * 1024)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    let lines = String::from_utf8_lossy(&tail).lines().map(String::from).collect::<Vec<_>>();
    Ok(needs::diagnose(dir, &lines))
}

impl Core {
    pub fn check_done(&mut self, args: &Value, caller: Option<&str>, by: &str) -> Result<Reply> {
        let timing = &args["timing"];
        let extra = &args["extra"];
        let error = extra["error"] == true;
        if !error {
            self.measure(Measure::new("check", by).detail(&timing.to_string()));
        }
        if !error && extra.is_null() {
            return say("");
        }
        let tree = timing["tree"].as_str().unwrap_or_default();
        let failed = error || timing["exit"] != 0;
        let text = if error {
            "Shared validation stopped without a current result. Run it in the foreground for details.".into()
        } else {
            let outcome = if failed { "failed" } else { "passed" };
            let log = if failed {
                format!(
                    ". Latest output in {}",
                    self.repo.views().join(".checks/shared.log").display()
                )
            } else {
                String::new()
            };
            format!("Shared validation {outcome} on merged tree {tree}{log}")
        };
        if matches!(timing["result"].as_str(), Some("superseded" | "interrupted")) {
            self.last_validation = Some(json!({"message":"no current result", "timing":timing}));
            return say("");
        }
        self.last_validation = Some(json!({"message":text, "timing":timing}));
        let mut notes = BTreeMap::new();
        if extra["notify"] == true
            && let Some(key) = caller
        {
            notes.insert(key.to_string(), text.clone());
        }
        // Only notify an author of a failing line in the actual tested view.
        if failed && timing["result"] == "ran" && extra["log"] == self.model.label(1) {
            let at: At = serde_json::from_value(extra["at"].clone())?;
            let places: Vec<(String, usize)> = serde_json::from_value(extra["places"].clone())?;
            let paths = self.model.files(&at);
            for (path, line) in places {
                if !paths.contains_key(&path) || line == 0 {
                    continue;
                }
                let blame = self.model.blame(&at, &path);
                let Some(author) = blame.get(line - 1).and_then(|b| self.model.branch_of(b.edit))
                else {
                    continue;
                };
                for a in self
                    .agents
                    .values()
                    .filter(|a| a.live() && a.branch == author && Some(a.key.as_str()) != caller)
                {
                    notes
                        .entry(a.key.clone())
                        .or_insert_with(|| format!("{text}. Check {path}:{line}"));
                }
            }
        }
        for (key, note) in notes {
            if let Some(agent) = self.agents.get_mut(&key) {
                agent.push(if failed { Item::Todo(note) } else { Item::News(note) });
                self.touch(&key);
            }
        }
        say("")
    }
}
