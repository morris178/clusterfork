//! Ordinary checks always run. Only the project's explicitly named, non-interactive
//! validator may share a result. One worker publishes to all live subscribers
//! before anyone decides whether the next merged tree needs a run.
use crate::agents::Item;
use crate::check_queue::{Delivery, Permit};
use crate::commands::{Reply, say};
use crate::core::Core;
use crate::measure::Measure;
use crate::repo::Repo;
use crate::{affected, builds, check_queue, client, daemon, landing, needs, output, util};
use anyhow::{Context, Result, bail, ensure};
use cfork_core::At;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;
use tempfile::NamedTempFile;

pub(crate) struct Timing {
    requested: i64,
    start: Instant,
    queue_ms: u64,
    setup_ms: u64,
    run_ms: u64,
    command: String,
    miss: Vec<&'static str>,
    changed: Vec<&'static str>,
    historical: bool,
    independent: Vec<String>,
    uncovered: Vec<String>,
    round: u64,
    worker_environment: bool,
    follow_up: bool,
    overlap: bool,
}

impl Timing {
    pub(crate) fn new(command: &[String]) -> Self {
        let bytes = serde_json::to_vec(command).expect("strings serialize");
        Self {
            requested: util::now_ms(),
            start: Instant::now(),
            queue_ms: 0,
            setup_ms: 0,
            run_ms: 0,
            command: util::hash(&bytes),
            miss: Vec::new(),
            changed: Vec::new(),
            historical: false,
            independent: Vec::new(),
            uncovered: Vec::new(),
            round: 0,
            worker_environment: false,
            follow_up: false,
            overlap: false,
        }
    }
    pub(crate) fn acquired(&mut self) {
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
            "result":result,"exit":code,"head":plan["head"],"cache_miss":self.miss,
            "changed":self.changed,"historical":self.historical,"worker_environment":self.worker_environment,
            "follow_up":self.follow_up, "overlap":self.overlap, "ahead":plan["ahead"] == true, "independent":self.independent,
            "round":self.round, "uncovered":self.uncovered});
        if let Err(e) = client::ask(repo, "check_done", json!({"timing":timing,"extra":extra})) {
            eprintln!("cfork: could not report check: {e:#}");
        }
    }
}

/// Only check children get a private temporary directory. In particular,
/// changing our own TMPDIR could change how we connect to the daemon.
fn temp_root(repo: &Repo) -> Result<Option<PathBuf>> {
    let output = repo
        .command()
        .args(["config", "--local", "--null", "--get", "cfork.checkTmpdir"])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    ensure!(output.status.success(), "could not read cfork.checkTmpdir");
    let value = std::str::from_utf8(&output.stdout)?.trim_end_matches('\0');
    let root = Path::new(value);
    ensure!(root.is_absolute(), "cfork.checkTmpdir must be an absolute path");
    let root = root.canonicalize().with_context(|| format!("cfork.checkTmpdir: {value}"))?;
    ensure!(
        root.is_dir() && !root.starts_with(&repo.root) && !root.starts_with(&repo.git),
        "cfork.checkTmpdir must be an existing directory outside the project"
    );
    Ok(Some(root))
}

fn private_temp(command: &mut Command, root: Option<&Path>) -> Result<Option<tempfile::TempDir>> {
    let Some(root) = root else { return Ok(None) };
    let dir = tempfile::Builder::new()
        .prefix("cfork-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(root)
        .with_context(|| {
            format!("cannot create a temporary directory in cfork.checkTmpdir {}", root.display())
        })?;
    command.env("TMPDIR", dir.path());
    Ok(Some(dir))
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
        command.extend(affected::select(repo, &r.data, false)?);
        time.command = util::hash(&serde_json::to_vec(&command)?);
    }
    crate::give_modules(repo, dir);
    let mut child = Command::new(&command[0]);
    child.args(&command[1..]);
    let _temp = private_temp(&mut child, temp_root(repo)?.as_deref())?;
    time.ready();
    let done = needs::run(dir, &mut child, None);
    time.ran();
    let status = done.as_ref().ok().and_then(|(s, _)| s.code()).unwrap_or(1);
    time.record(repo, &r.data, if quick { "quick" } else { "ran" }, status, Value::Null);
    let (status, failure) = done.with_context(|| command[0].clone())?;
    needs::tell_whose(repo, &r.data, &failure, &again);
    Ok(crate::code(status))
}

pub(crate) struct Validator<'a> {
    command: &'a str,
    temp_root: Option<PathBuf>,
}

/// Include command, execution environment and dependency install markers. The
/// validator explicitly agrees not to depend on the caller's session identity.
#[derive(Serialize, Deserialize)]
struct Fingerprint {
    command: String,
    build: String,
    environment: String,
    dependencies: String,
    #[serde(default)]
    temp_root: Option<String>,
}

fn fingerprint(repo: &Repo, validator: &Validator<'_>) -> Fingerprint {
    let mut hash = blake3::Hasher::new();
    let mut add = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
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
                    | "CODEX_TOOL_CALL_ID"
                    | "T3CODE_THREAD_ID"
            )
        ) {
            continue;
        }
        add(name.as_encoded_bytes());
        add(value.as_encoded_bytes());
    }
    let environment = hash.finalize().to_hex().to_string();
    let mut installs = blake3::Hasher::new();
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
        installs.update(format!("{modified:?}").as_bytes());
    }
    Fingerprint {
        command: util::hash(validator.command.as_bytes()),
        temp_root: validator
            .temp_root
            .as_ref()
            .map(|p| util::hash(p.as_os_str().as_encoded_bytes())),
        build: daemon::build(),
        environment,
        dependencies: installs.finalize().to_hex().to_string(),
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    #[serde(default)]
    round: u64,
    fingerprint: Fingerprint,
    log: String,
    at: Value,
    failure: needs::Failure,
    tree: String,
    head: Option<String>,
    finished: i64,
    exit: u8,
}

impl Receipt {
    fn differences(&self, plan: &Value, key: &Fingerprint) -> Vec<&'static str> {
        let old = &self.fingerprint;
        [
            ("tree", plan["tree"] != self.tree),
            ("head", plan["head"] != json!(self.head)),
            ("command", old.command != key.command),
            ("build", old.build != key.build),
            ("environment", old.environment != key.environment),
            ("dependencies", old.dependencies != key.dependencies),
            ("checkTmpdir", old.temp_root != key.temp_root),
        ]
        .into_iter()
        .filter_map(|(name, changed)| changed.then_some(name))
        .collect()
    }

    fn view(&self) -> Value {
        json!({"view":"shared", "tree":self.tree, "head":self.head, "log":self.log, "at":self.at})
    }

    /// A live project check has one execution environment, the worker's.
    /// The stricter completed-result cache never ignores an environment miss.
    fn covers(&self, repo: &Repo, current: &Value, scope: Scope, time: &mut Timing) -> bool {
        time.worker_environment = time.changed.contains(&"environment");
        if scope != Scope::Current {
            time.changed.retain(|c| *c != "environment");
        }
        if time.changed.is_empty() {
            return true;
        }
        if scope == Scope::Current
            || current["log"] != self.log
            || time.changed.iter().any(|c| !matches!(*c, "tree" | "head"))
        {
            return false;
        }
        if scope == Scope::Snapshot
            && (self.exit != 0
                || current["scope"]["last"]
                    .as_u64()
                    .zip(self.at["pos"].as_u64())
                    .is_none_or(|(last, pos)| last > pos))
        {
            return false;
        }
        let Ok(paths) =
            serde_json::from_value::<BTreeSet<String>>(current["scope"]["paths"].clone())
        else {
            return false;
        };
        if paths.is_empty()
            || paths.contains("?")
            || !matches!(self.tree.len(), 40 | 64)
            || !self.tree.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return false;
        }
        let Some(now) = current["tree"].as_str() else { return false };
        if now == self.tree {
            return true;
        }
        let Some(changes) = changed_entries(repo, &self.tree, now, &paths) else {
            return false;
        };
        // Full file equality remains the fast path. For a passing run only,
        // verify the daemon's independent edits against both Git objects.
        for (path, meta) in changes {
            if scope == Scope::Branch
                && self.exit == 0
                && independent_blobs(repo, &meta, &current["scope"]["independent"][&path])
            {
                time.independent.push(path);
            } else {
                time.uncovered.push(path);
            }
        }
        time.uncovered.is_empty()
    }

    fn reusable(&self, view: &Value, key: &Fingerprint, time: &mut Timing, fresh: bool) -> bool {
        let age = util::now_ms().saturating_sub(self.finished);
        let mut miss = self.differences(view, key);
        if age < 0 {
            miss.push("clock");
        }
        if fresh {
            miss.push("fresh");
        }
        if self.exit != 0 {
            miss.push("failure");
        }
        if age > 30_000 {
            miss.push("expired");
        }
        time.miss = miss;
        time.miss.is_empty()
    }
}

/// Raw tree entries include modes and both sides of renames. No pathspecs.
fn changed_entries(
    repo: &Repo,
    old: &str,
    new: &str,
    paths: &BTreeSet<String>,
) -> Option<BTreeMap<String, String>> {
    let diff = repo
        .run(&[
            "diff-tree",
            "-r",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            old,
            new,
            "--",
        ])
        .ok()?;
    let mut entries = BTreeMap::new();
    let mut fields = diff.split(|&b| b == 0);
    loop {
        let header = fields.next()?;
        if header.is_empty() {
            break;
        }
        let path = std::str::from_utf8(fields.next()?).ok()?;
        if paths.contains(path) {
            entries.insert(path.into(), std::str::from_utf8(header).ok()?.into());
        }
    }
    Some(entries)
}

fn independent_blobs(repo: &Repo, header: &str, hashes: &Value) -> bool {
    let fields = header.split_whitespace().collect::<Vec<_>>();
    let [before, after, old, new, "M"] = fields.as_slice() else { return false };
    if !matches!(*after, "100644" | "100755")
        || before.strip_prefix(':') != Some(*after)
        || !hashes.is_array()
    {
        return false;
    }
    [*old, *new].iter().enumerate().all(|(i, oid)| {
        repo.run(&["cat-file", "blob", oid]).is_ok_and(|bytes| hashes[i] == util::hash(&bytes))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Branch,
    Current,
    Snapshot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Normal,
    Fresh,
    JoinOnly,
}

pub fn shared(
    repo: &Repo,
    background: bool,
    request: Request,
    notify: bool,
    scope: Scope,
    brief: bool,
) -> Result<ExitCode> {
    let command = check_queue::command(repo)
        .context("set the project validator with git config cfork.sharedCheck '<command>'")?;
    let copy = client::ask(repo, "copy", json!({"background":background}))?.data;
    if background {
        let mut child = Command::new(&daemon::program().0);
        child.arg("-C").arg(&repo.root).args(["check", "--shared", "--notify"]);
        match scope {
            Scope::Snapshot => {
                child.arg("--snapshot");
            }
            Scope::Current => {
                child.arg("--current");
            }
            Scope::Branch => {}
        }
        if request == Request::Fresh {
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
    let result = validate(repo, &command, &copy, request, notify, scope, brief);
    if result.is_err() {
        // Subscribers can also see an interrupted worker without getting
        // a receipt. Guard their edits even if the shell masks the error.
        let _ = client::ask(
            repo,
            "check_done",
            json!({
                "timing":{"view":"shared"}, "extra":{"notify":notify,"error":true}
            }),
        );
    }
    result
}

impl Validator<'_> {
    pub(crate) fn unchanged(&self, repo: &Repo) -> Result<()> {
        ensure!(
            check_queue::command(repo).as_deref() == Some(self.command),
            "cfork.sharedCheck changed. Request validation again"
        );
        ensure!(
            temp_root(repo)? == self.temp_root,
            "cfork.checkTmpdir changed. Request validation again"
        );
        Ok(())
    }
}

fn prepare(
    repo: &Repo,
    validator: &Validator<'_>,
    dir: Option<&Path>,
    scope: Scope,
    tested: Option<&Receipt>,
) -> Result<Value> {
    validator.unchanged(repo)?;
    let inspect = dir.is_none();
    let r = landing::prepare(
        repo,
        "check_prepare",
        &json!({
            "dir":dir, "inspect":inspect, "shared_worker":!inspect, "snapshot":inspect && scope == Scope::Snapshot,
            "caller_files":inspect && scope == Scope::Branch,
            "tested":tested.filter(|r| r.exit == 0).map(|r|json!({"log":r.log,"pos":r.at["pos"]})),
        }),
    )?;
    ensure!(
        r.data["incomplete"] == false,
        "merged has unread or stuck files, try again when they settle"
    );
    let mut view = r.data;
    view["view"] = "shared".into();
    Ok(view)
}

/// Shared validators always use noninteractive output and the project's
/// temporary directory, including when a failed check requires an exact test.
/// A daemon worker starts outside the agent's read-only mount.
fn validator_command(
    repo: &Repo,
    dir: &Path,
    test: &str,
    log: &File,
    confine: bool,
) -> Result<Command> {
    let mut child = if crate::relay::ON && confine {
        let mut child = Command::new(&daemon::program().0);
        child.arg("confine").arg(&repo.root).args(["--", "sh"]);
        child
    } else {
        Command::new("sh")
    };
    child
        .arg("-c")
        .arg(test)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    builds::environment(&mut child, dir);
    Ok(child)
}

/// Run the shared command on the reserved commit. Its result belongs only
/// to this landing, never to the merged cache or another branch's guard.
pub fn retest<'a>(
    repo: &Repo,
    dir: &Path,
    plan: &Value,
    args: &'a Value,
    mut time: Timing,
    watch: output::Watch<'_>,
) -> Result<Validator<'a>> {
    let test = args["test"].as_str().context("missing shared validator")?;
    let waited = args["waited"].is_string();
    let validator = Validator { command: test, temp_root: temp_root(repo)? };
    crate::core::own_modules(&repo.root, dir)?;
    let log = dir.with_extension("log");
    let file = File::create(&log)?;
    let mut child = validator_command(repo, dir, test, &file, waited && args["agent"] == true)?;
    let _temp = private_temp(&mut child, validator.temp_root.as_deref())?;
    watch()?;
    validator.unchanged(repo)?;
    eprintln!("cfork: testing exactly what will be committed: {test}");
    time.ready();
    let status = output::logged(&mut child, watch);
    time.ran();
    let view =
        json!({"view":"land", "tree":plan["tree"], "head":plan["parent"], "ahead":plan["ahead"]});
    let status = status.inspect_err(|_| time.record(repo, &view, "interrupted", 1, Value::Null))?;
    let exit = status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1);
    time.record(repo, &view, "ran", exit.into(), Value::Null);
    watch()?;
    validator.unchanged(repo)?;
    if !waited {
        print_output(File::open(&log)?, &log, true)?;
        let failure = diagnose(dir, &log, exit)?;
        needs::tell_whose(repo, &plan["view"], &failure, &[]);
    }
    ensure!(
        status.success(),
        "not landed: `{test}` failed on the tree to be committed, in {}{}{}",
        dir.display(),
        if waited { landing::end_of(&log) } else { String::new() },
        plan["uses"].as_str().unwrap_or_default()
    );
    Ok(validator)
}

fn state_for(repo: &Repo, round: u64) -> std::path::PathBuf {
    let dir = repo.views().join(".checks");
    if round.is_multiple_of(2) { dir } else { dir.join("overlap") }
}

/// Called by the next primary before it advertises its tree. No reader of
/// either previous result is left. Promote the newer snapshot for exact reuse.
fn promote(state: &Path) -> Result<()> {
    let next = state.join("overlap");
    if next.join("result.json").is_file() && next.join("shared.log").is_file() {
        // A newer batch may have completed before its predecessor.
        // Prefer snapshot order even when the older result arrived last.
        if let (Ok(current), Ok(other)) = (read_receipt(state), read_receipt(&next))
            && current.round > other.round
        {
            fs::remove_file(next.join("result.json"))?;
            fs::remove_file(next.join("shared.log"))?;
            return Ok(());
        }
        let receipt = state.join("result.json");
        if receipt.exists() {
            fs::remove_file(&receipt)?;
        }
        fs::rename(next.join("shared.log"), state.join("shared.log"))?;
        fs::rename(next.join("result.json"), receipt)?;
    }
    Ok(())
}

fn read_receipt(state: &Path) -> Result<Receipt> {
    Ok(serde_json::from_slice(&fs::read(state.join("result.json"))?)?)
}

/// Only the elected worker allocates a build directory. Always make the
/// completed run available, even if the worker itself needs the next tree.
fn produce(
    repo: &Repo,
    validator: &Validator<'_>,
    by: &str,
    permit: &Permit,
    time: &mut Timing,
    fresh: bool,
) -> Result<(Receipt, Delivery)> {
    let state = state_for(repo, time.round);
    fs::create_dir_all(&state)?;
    if time.round == 0 {
        promote(&state)?;
    }
    let log = state.join("shared.log");
    let held = builds::Kept::shared(repo, by, permit, !time.round.is_multiple_of(2))?;
    let dir = &held.path;
    let view = prepare(repo, validator, Some(dir), Scope::Current, None)?;
    let key = fingerprint(repo, validator);
    if let Ok(last) = read_receipt(&state)
        && log.is_file()
        && last.reusable(&view, &key, time, fresh)
    {
        time.ready();
        return Ok((last, Delivery::Reused));
    }
    if time.miss.is_empty() {
        time.miss.push("no_result");
    }
    let receipt = state.join("result.json");
    match fs::remove_file(&receipt) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    crate::core::own_modules(&repo.root, dir)?;
    let file = NamedTempFile::new_in(&state)?;
    let mut child = validator_command(repo, dir, validator.command, file.as_file(), false)?;
    let _temp = private_temp(&mut child, validator.temp_root.as_deref())?;
    let tree = view["tree"].as_str().context("no tree")?.to_owned();
    if time.overlap {
        let which = if time.follow_up { "follow-up" } else { "next batch" };
        eprintln!("cfork: running the shared {which} early in a spare slot");
    }
    permit.testing(
        &tree,
        view["log"].as_str().context("missing log")?,
        view["at"]["pos"].as_u64().context("missing position")?,
    )?;
    eprintln!("cfork: shared validation on merged {tree}");
    let end = Instant::now() + landing::timeout(repo)?;
    time.ready();
    let status = output::logged(&mut child, &mut || {
        ensure!(Instant::now() < end, "shared validation timed out (cfork.landTimeout)");
        Ok(())
    });
    time.ran();
    let status = status.inspect_err(|_| time.record(repo, &view, "interrupted", 1, json!({})))?;
    let exit = status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1);
    let result = Receipt {
        round: time.round,
        fingerprint: key,
        tree,
        head: serde_json::from_value(view["head"].clone())?,
        log: view["log"].as_str().context("missing log")?.to_owned(),
        at: view["at"].clone(),
        failure: diagnose(dir, file.path(), exit)?,
        finished: util::now_ms(),
        exit,
    };
    file.persist(&log)?;
    let file = NamedTempFile::new_in(&state)?;
    serde_json::to_writer(&file, &result)?;
    file.persist(receipt)?;
    Ok((result, Delivery::Ran))
}

/// Don't launch another command on speculation. Require a later edit by
/// this caller and an actual change to one of its paths in the merged tree.
fn missed_running(
    repo: &Repo,
    validator: &Validator<'_>,
    permit: &Permit,
) -> Option<check_queue::Running> {
    if repo.text(&["config", "--local", "--bool", "cfork.sharedOverlap"]).ok()?.trim() != "true" {
        return None;
    }
    let run = permit.running().ok()??;
    let now = prepare(repo, validator, None, Scope::Branch, None).ok()?;
    if now["log"] != run.log
        || now["scope"]["last"].as_u64()? <= run.pos
        || !matches!(run.tree.len(), 40 | 64)
        || !run.tree.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let paths = serde_json::from_value(now["scope"]["paths"].clone()).ok()?;
    let changed = changed_entries(repo, &run.tree, now["tree"].as_str()?, &paths)?;
    (!changed.is_empty()).then_some(run)
}

fn validate(
    repo: &Repo,
    command: &str,
    copy: &Value,
    request: Request,
    notify: bool,
    scope: Scope,
    brief: bool,
) -> Result<ExitCode> {
    let validator = Validator { command, temp_root: temp_root(repo)? };
    let validation = [command.to_string()];
    let by = copy["by"].as_str().context("no requester")?;
    let mut time = Timing::new(&validation);
    let fresh = request == Request::Fresh;
    // A recovery request joins only a worker already testing this version.
    // In particular, don't wait for an older run that missed the fix.
    let current = (request == Request::JoinOnly)
        .then(|| prepare(repo, &validator, None, Scope::Current, None))
        .transpose()?;
    let only = current.as_ref().map(|view| {
        (view["tree"].as_str().unwrap_or_default(), view["log"].as_str().unwrap_or_default())
    });
    let mut permit = Permit::shared(repo, by, only)?;
    if only.is_none()
        && scope == Scope::Branch
        && let Some(running) = missed_running(repo, &validator, &permit)
    {
        permit.missed(running);
    }
    loop {
        let turn = permit.wait(&mut || Ok(()))?;
        time.acquired();
        // Subscribers keep their original queue time across attempts.
        // Coverage evidence belongs only to the tree being compared.
        time.independent.clear();
        time.uncovered.clear();
        time.follow_up = turn.follow_up;
        time.overlap = turn.overlap;
        time.round = turn.round;
        let state = state_for(repo, turn.round);
        let log = state.join("shared.log");
        let worker = turn.delivery.is_none();
        ensure!(!worker || only.is_none(), "no active shared validation to join");
        let (result, delivery) = match turn.delivery {
            Some(Delivery::Interrupted) => bail!("the shared validation was interrupted"),
            Some(delivery) => {
                let receipt = read_receipt(&state)?;
                time.ready();
                (receipt, delivery)
            }
            None => produce(repo, &validator, by, &permit, &mut time, fresh || turn.round != 0)
                .inspect_err(|_| {
                    let _ = permit.publish(Delivery::Interrupted);
                })?,
        };
        let view = result.view();
        let current = prepare(repo, &validator, None, scope, Some(&result)).inspect_err(|_| {
            if worker {
                time.record(repo, &view, "interrupted", 1, json!({}));
                let _ = permit.publish(Delivery::Interrupted);
            }
        })?;
        let key = fingerprint(repo, &validator);
        let covered = match delivery {
            Delivery::Ran => {
                time.changed = result.differences(&current, &key);
                let covered = result.covers(repo, &current, scope, &mut time);
                time.historical = covered && !time.changed.is_empty();
                covered
            }
            Delivery::Reused => result.reusable(&current, &key, &mut time, fresh),
            Delivery::Interrupted => unreachable!(),
        };
        let action = match delivery {
            Delivery::Reused => "reused",
            _ if worker => "ran",
            _ => "joined",
        };
        let exit = result.exit;
        if covered {
            let extra = json!({"notify":notify,"at":result.at,"log":result.log,
                "places":result.failure.places});
            time.record(repo, &view, action, exit.into(), extra);
        } else if worker {
            time.record(repo, &view, "superseded", exit.into(), json!({}));
        } else if turn.follow_up {
            time.record(repo, &view, "uncovered", 1, Value::Null);
        }
        // Wake all subscribers before scheduling any follow-up. Every live
        // reader pins this receipt until it drops out or requests that run.
        if worker {
            permit.publish(delivery)?;
        }
        if !covered {
            let changes = if time.changed.is_empty() { &time.miss } else { &time.changed };
            eprintln!(
                "cfork: discarding {} for this request because these inputs differ: {}",
                result.tree,
                changes.join(", ")
            );
            if !time.uncovered.is_empty() {
                eprintln!(
                    "cfork: changed files outside this result's coverage: {}",
                    time.uncovered.join(", ")
                );
            }
            ensure!(
                only.is_none(),
                "the joined check did not cover this request. No follow-up started. A plain landing will test the proposed commit."
            );
            ensure!(
                !turn.follow_up,
                "inputs changed during validation and its one follow-up. No current result. A plain landing will test the proposed commit."
            );
            permit.follow_up()?;
            eprintln!("cfork: requesting the shared follow-up on the latest tree");
            if worker {
                time = Timing::new(&validation);
            }
            continue;
        }
        // Open the immutable inode before releasing the receipt. A slow
        // output consumer cannot block a new shared run or see its output.
        let file = if notify { None } else { Some(File::open(&log)?) };
        drop(permit);
        if let Some(file) = file {
            if action != "ran" {
                let environment =
                    if time.worker_environment { " using the worker's environment" } else { "" };
                eprintln!("cfork: {action} shared validation on {}{environment}", result.tree);
            }
            print_output(file, &log, brief || scope == Scope::Snapshot)?;
            needs::tell_whose(repo, &view, &result.failure, &[]);
            if !time.independent.is_empty() {
                eprintln!(
                    "cfork: other agents changed independent lines in {}",
                    time.independent.join(", ")
                );
            }
            if time.historical {
                eprintln!("cfork: {}", snapshot_message(&result.tree, exit != 0));
            } else if brief && exit == 0 {
                eprintln!("cfork: shared check passed on {}", result.tree);
            }
            if exit != 0 {
                eprintln!(
                    "cfork: shared check FAILED (exit {exit}). A plain landing will test the commit before it can land."
                );
            }
        }
        return Ok(ExitCode::from(exit));
    }
}

/// Keep agent-facing output short without dropping the separate attribution
/// summary. The full log remains available until the next validation.
fn print_output(mut file: File, log: &Path, brief: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    const HALF: u64 = 2048;
    if brief && file.metadata()?.len() > 2 * HALF {
        let mut bytes = Vec::new();
        (&mut file).take(HALF).read_to_end(&mut bytes)?;
        writeln!(out, "{}\ncfork: omitted middle of output", String::from_utf8_lossy(&bytes))?;
        bytes.clear();
        file.seek(SeekFrom::End(-(HALF as i64)))?;
        file.read_to_end(&mut bytes)?;
        writeln!(out, "{}\ncfork: Full log in {}", String::from_utf8_lossy(&bytes), log.display())?;
    } else {
        io::copy(&mut file, &mut out)?;
    }
    Ok(())
}

fn snapshot_message(tree: &str, failed: bool) -> String {
    let outcome = if failed { "failed" } else { "passed" };
    format!(
        "Snapshot {tree} {outcome}. The requesting branch's edits matched, but merged has moved. This check does not validate the current merged view."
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

/// Remember which edits still need a successful test. A quick check, a
/// different branch's pass or a shell pipeline masking an exit cannot clear it.
#[derive(Serialize, Deserialize)]
struct FailedCheck {
    log: String,
    edits: BTreeSet<u64>,
}

impl Core {
    pub fn needs_shared_retest(&self, edits: &BTreeSet<u64>) -> Result<bool> {
        let log = self.model.label(1);
        Ok(self
            .model
            .store
            .load::<FailedCheck>("failed-check:")?
            .iter()
            .any(|f| f.log == log && !f.edits.is_disjoint(edits)))
    }

    fn remember_shared_result(&self, timing: &Value, caller: Option<&str>) -> Result<()> {
        if timing["view"] != "shared" {
            return Ok(());
        }
        let branch =
            caller.and_then(|k| self.agents.get(k)).map(|a| &a.branch).unwrap_or(&self.human);
        let key = format!("failed-check:{branch}");
        let edits = self.model.unlanded(branch);
        let passed = timing["exit"] == 0
            && matches!(timing["result"].as_str(), Some("ran" | "joined" | "reused"));
        if passed || edits.is_empty() {
            self.model.store.forget(&key)?;
        } else {
            self.model.store.save(&key, &FailedCheck { log: self.model.label(1), edits })?;
        }
        Ok(())
    }

    pub fn check_done(&mut self, args: &Value, caller: Option<&str>, by: &str) -> Result<Reply> {
        let timing = &args["timing"];
        let extra = &args["extra"];
        let error = extra["error"] == true;
        // An ordinary private check may itself be on a branch named "shared".
        if !extra.is_null() || timing["result"] == "uncovered" {
            self.remember_shared_result(timing, caller)?;
        }
        if !error {
            self.measure(Measure::new("check", by).detail(&timing.to_string()));
        }
        if (!error && extra.is_null()) || (error && extra["notify"] != true) {
            return say("");
        }
        let tree = timing["tree"].as_str().unwrap_or_default();
        let failed = error || timing["exit"] != 0;
        let text = if timing["historical"] == true {
            snapshot_message(tree, failed)
        } else if error {
            "Shared validation stopped without a current result. Run it in the foreground for details.".into()
        } else {
            let outcome = if failed { "failed" } else { "passed" };
            let log = if failed {
                format!(
                    ". Latest output in {}",
                    state_for(&self.repo, timing["round"].as_u64().unwrap_or(0))
                        .join("shared.log")
                        .display()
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
