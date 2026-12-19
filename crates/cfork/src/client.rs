//! Asking the daemon, and starting it if there is none.

use crate::daemon::{Request, Response, build, program, replaced};
use crate::hooks::{EDITS, deny};
use crate::relay::{self, CFORK};
use crate::repo::Repo;
use crate::shell::{self, PASSED_ON};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What tells the daemon who is asking.
pub fn environment() -> Value {
    let names = [
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_SESSION_ID",
        "CODEX_THREAD_ID",
        "CFORK_SESSION",
        "CFORK_BRANCH",
        "CFORK_AGENT",
        "CLAUDE_PID",
        "CLAUDE_CONFIG_DIR",
        "AI_AGENT",
        "T3CODE_THREAD_ID",
        "T3CODE_CLI_PATH",
        relay::CONFINED,
    ];
    let vars =
        names.iter().filter_map(|n| Some((n.to_string(), Value::String(std::env::var(n).ok()?))));
    Value::Object(vars.collect())
}

/// The same for a command, with what is around it, see `caller.rs`. That changes, so it is looked
/// at each time.
pub fn environment_of_command() -> Value {
    let mut env = environment();
    let has = |name: &str| !env[name].is_null();
    let terminal = std::fs::File::open("/dev/tty").is_ok();
    let person = !has("CLAUDE_CODE_SESSION_ID") && (has("CODEX_THREAD_ID") || terminal);
    if !has("CFORK_SESSION") && !person {
        let claude = env["CLAUDE_PID"].as_str().and_then(|p| p.parse().ok());
        env["around"] = json!(crate::running::Around::look(claude));
        env["terminal"] = terminal.into();
    }
    env
}

/// Roughly when this process started.
pub fn begun() -> Instant {
    static BEGUN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *BEGUN.get_or_init(Instant::now)
}

/// How long to ask again if it is not clear who is asking.
const UNCLEAR: Duration = Duration::from_millis(1500);

/// A daemon that an agent's command started would see the project read-only as well, and it serves
/// everybody. Hooks start it, and one that is being replaced is there again in a moment.
const COMES_BACK: Duration = Duration::from_secs(3);
const NOT_FROM_HERE: &str = "Clusterfork's daemon is not running, and a command of an agent can't \
                             start it. Run the command again: the next step starts it";

pub fn ask(repo: &Repo, name: &str, args: Value) -> Result<Response> {
    ask_from(repo, name, args, None)
}

/// Codex can share a server among threads. The identity belongs to one MCP message,
/// never to the environment of the server or the tool's arguments.
pub fn ask_from(repo: &Repo, name: &str, args: Value, codex: Option<&Value>) -> Result<Response> {
    let until = Instant::now() + UNCLEAR;
    let r = loop {
        let mut env = match codex {
            Some(meta) => json!({
                "CODEX_SESSION_ID": meta["sessionId"],
                "CODEX_THREAD_ID": meta["threadId"],
                "CFORK_HARNESS": "codex",
            }),
            None => environment_of_command(),
        };
        // A CLI invocation (init, for instance) can make multiple requests.
        // MCP supplies a call field even when the harness omitted its ID.
        if args.get("call").is_none() && !matches!(name, "dev-note" | "app-health") {
            env["cli_pid"] = std::process::id().into();
        }
        let r = ask_within(repo, name, args.clone(), env, Duration::from_secs(120))?;
        if !r.unclear || Instant::now() > until {
            break r;
        }
        std::thread::sleep(Duration::from_millis(60));
    };
    if let Some(warning) = &r.warning
        && r.error.as_ref() != Some(warning)
    {
        eprintln!("{warning}");
    }
    match r.error {
        Some(e) => bail!("{e}"),
        None => Ok(r),
    }
}

pub fn ask_within(
    repo: &Repo,
    name: &str,
    args: Value,
    env: Value,
    time: Duration,
) -> Result<Response> {
    if replaced() {
        bail!("cfork was updated while this was running; start it again");
    }
    let until = Instant::now() + time;
    let patience = Instant::now() + COMES_BACK;
    while Instant::now() < until {
        let request =
            Request { build: build(), name: name.into(), args: args.clone(), env: env.clone() };
        let stream = connect(repo, until)?;
        let remaining =
            || until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        let mut line = serde_json::to_vec(&request)?;
        line.push(b'\n');
        let gone = || HungUp(repo.state().join("daemon.log"));
        let mut unsent = &line[..];
        while !unsent.is_empty() {
            unless_closed(stream.set_write_timeout(Some(remaining())))?;
            match (&stream).write(unsent) {
                Ok(0) => return Err(gone().into()),
                Ok(n) => unsent = &unsent[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(gone().into()),
            }
        }
        unless_closed(stream.set_read_timeout(Some(remaining())))?;
        let mut text = String::new();
        match BufReader::new(&stream).read_line(&mut text) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                bail!("no answer from the daemon in {} s", time.as_secs());
            }
            Ok(_) if text.ends_with('\n') => {}
            _ => return Err(gone().into()),
        }
        let response: Response = serde_json::from_str(&text)?;
        if name == "hook" {
            let _ = stream.set_nonblocking(true);
            let _ = writeln!(&stream, "{}", begun().elapsed().as_micros());
        }
        if !response.outdated {
            return Ok(response);
        }
        if Instant::now() > patience && relay::is_confined(&repo.root) {
            bail!(NOT_FROM_HERE);
        }
        // Every daemon it could start now is of the new build, and it would send each one away.
        if replaced() {
            bail!("cfork was updated while this was running; start it again");
        }
        // The old one is on its way out; its lock tells when it has gone.
        std::thread::sleep(Duration::from_millis(20));
    }
    bail!("could not replace an outdated daemon")
}

/// macOS refuses a time limit once the other side has closed, also while its answer is still there
/// to read. Nothing can block then.
fn unless_closed(set: std::io::Result<()>) -> std::io::Result<()> {
    set.or_else(|e| if e.kind() == ErrorKind::InvalidInput { Ok(()) } else { Err(e) })
}

/// The answers of a subscription, one per line.
pub fn follow(repo: &Repo, args: Value, mut each: impl FnMut(&str) -> Result<()>) -> Result<()> {
    ask(repo, "ping", json!({}))?;
    let stream = connect(repo, Instant::now() + Duration::from_secs(30))?;
    let request = Request { build: build(), name: "subscribe".into(), args, env: environment() };
    writeln!(&stream, "{}", serde_json::to_string(&request)?)?;
    for line in BufReader::new(&stream).lines() {
        each(&line?)?;
    }
    Ok(())
}

// Even connect can block when a stopped daemon has a full listen queue.
fn dial(repo: &Repo) -> std::io::Result<UnixStream> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, connect};
    #[cfg(not(target_vendor = "apple"))]
    let fd = {
        use rustix::net::{SocketFlags, socket_with};
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?
    };
    // There, a socket gets its flags one by one.
    #[cfg(target_vendor = "apple")]
    let fd = {
        let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
        rustix::io::ioctl_fionbio(&fd, true)?;
        fd
    };
    connect(&fd, &SocketAddrUnix::new(repo.socket())?)?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn in_codex() -> bool {
    std::env::var_os("CODEX_THREAD_ID").is_some()
}

pub fn running(repo: &Repo) -> bool {
    dial(repo).is_ok()
}

pub(crate) fn connect(repo: &Repo, until: Instant) -> Result<UnixStream> {
    match dial(repo) {
        Ok(stream) => return Ok(stream),
        // Another daemon could not be reached either.
        Err(e) if e.kind() == ErrorKind::PermissionDenied && in_codex() => bail!(
            "Codex's sandbox keeps this command from Clusterfork's daemon. Run the same command \
             again with permission to run outside the sandbox."
        ),
        Err(_) => {}
    }
    if !repo.initialised() {
        bail!("Clusterfork is not set up in {}; run `{CFORK} init`", repo.root.display());
    }
    start(repo, false, until)
}

/// Starts a daemon and waits until it answers.
pub fn start(repo: &Repo, create: bool, until: Instant) -> Result<UnixStream> {
    if relay::is_confined(&repo.root) {
        let until = until.min(Instant::now() + COMES_BACK);
        while Instant::now() < until {
            if let Ok(stream) = dial(repo) {
                return Ok(stream);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        bail!(NOT_FROM_HERE);
    }
    let state = repo.state();
    std::fs::create_dir_all(&state)?;
    let log_path = state.join("daemon.log");
    if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 4 << 20) {
        let _ = std::fs::rename(&log_path, state.join("daemon.log.1"));
    }
    loop {
        let log = std::fs::File::options().create(true).append(true).open(&log_path)?;
        let before = log.metadata()?.len();
        let mut command = Command::new(&program().0);
        command.arg("daemon").arg("--root").arg(&repo.root);
        if create {
            command.arg("--create");
        }
        // Not the session that happens to start it: the daemon serves everybody.
        for var in [
            "CLAUDE_CODE_SESSION_ID",
            "CODEX_SESSION_ID",
            "CODEX_THREAD_ID",
            "T3CODE_THREAD_ID",
            "CFORK_BRANCH",
            "CFORK_AGENT",
            "CFORK_SESSION",
            "CFORK_COPY",
            "CLAUDECODE",
            "CLAUDE_PID",
            "AI_AGENT",
            relay::CONFINED,
        ] {
            command.env_remove(var);
        }
        let child =
            command.current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(log).spawn();
        let mut child = child.context("starting the daemon")?;
        loop {
            if let Ok(stream) = dial(repo) {
                return Ok(stream);
            }
            if let Some(status) = child.try_wait()? {
                if (status.success() || status.signal() == Some(libc::SIGKILL))
                    && Instant::now() < until
                {
                    // Another one holds the lock, or ours was killed before
                    // we could connect. No request has been sent yet.
                    std::thread::sleep(Duration::from_millis(25));
                    break;
                }
                let text = std::fs::read(&log_path).unwrap_or_default();
                let text = text.get(before as usize..).unwrap_or_default();
                return Err(anyhow!(
                    "the daemon did not start: {}",
                    String::from_utf8_lossy(text).trim()
                ));
            }
            if Instant::now() > until {
                bail!("the daemon is still starting; see {}", log_path.display());
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }
}

/// Has every shell of the session say whose it is, and in the relay build first get the project
/// read-only. A session that goes on has the same file.
fn pass_on(file: &Path, repo: &Repo) -> Result<()> {
    let mut ours = String::new();
    if relay::ON {
        let text = |p: &Path| p.to_str().map(String::from).context("a path that is not text");
        ours = shell::confining(&text(&repo.root)?, &text(&program().0)?);
    }
    ours.push_str(PASSED_ON);
    let before = std::fs::read_to_string(file).unwrap_or_default();
    let after = shell::in_front(&before, &ours);
    if after != before {
        std::fs::write(file, after)?;
    }
    Ok(())
}

// ---- what the relay build refuses without asking the daemon ----

/// Is there as long as the commands of a session can't write to the project. Not left to the
/// daemon: it may not have heard of the beginning, and it forgets agents.
fn confined_note(repo: &Repo, args: &Value) -> PathBuf {
    let session = args["session_id"].as_str().unwrap_or_default();
    repo.state().join("confined").join(crate::util::hash(session.as_bytes()))
}

fn note_confined(repo: &Repo, args: &Value, is: bool) {
    let note = confined_note(repo, args);
    // Without the note the session's commands are refused, so nothing is lost if this fails.
    let _ = match note.parent().filter(|_| is) {
        Some(dir) => std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&note, "")),
        None => std::fs::remove_file(&note),
    };
}

/// Why this tool call must not run, since what it did to the project would be nobody's.
fn refusal(repo: &Repo, args: &Value, codex: bool) -> Option<&'static str> {
    let tool = args["tool_name"].as_str()?;
    if codex {
        #[cfg(feature = "relay")]
        if tool == "Bash" && crate::codex_config::check_lock(repo).is_err() {
            return Some(
                "Nothing was run. Codex's Bash lock is missing or changed. Ask the person to run `cfork-relay init --codex` and restart Codex.",
            );
        }
        return None;
    }
    (tool == "Bash" && !confined_note(repo, args).is_file()).then_some(
        "Nothing was run. This session began before Clusterfork was set up here, so its commands \
         could change files unseen. Only the person can do something about it: end the session and \
         start it again in this project, `claude --resume` goes on with it.",
    )
}

/// Whether a file tool is about to change something in the project.
fn edits_project(repo: &Repo, args: &Value) -> bool {
    let input = &args["tool_input"];
    let path = input["file_path"].as_str().or(input["notebook_path"].as_str());
    let dir = Path::new(args["cwd"].as_str().unwrap_or_default());
    args["tool_name"].as_str().is_some_and(|t| EDITS.contains(&t))
        && path.is_some_and(|p| dir.join(p).starts_with(&repo.root))
}

// ---- `cfork hook` ----

pub const HOOK_TIMEOUT: Duration = Duration::from_secs(3);

/// Never fails and never makes the harness wait long: whatever goes wrong, the edit is on disk
/// and is found there.
pub fn hook(codex: bool) {
    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_err() {
        return;
    }
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let Ok(args) = serde_json::from_str::<Value>(&input) else { return };
    // Codex may have been started by Claude Code, for another project.
    let project = std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|_| !codex);
    let start = project.or_else(|| args["cwd"].as_str().map(String::from));
    let before_codex = relay::ON && codex && args["hook_event_name"] == "PreToolUse";
    let patch = before_codex && args["tool_name"] == "apply_patch";
    let repo = start.and_then(|s| Repo::find(s.as_ref()).ok());
    let Some(repo) = repo.filter(Repo::initialised) else {
        if patch || before_codex && args["tool_name"] == "Bash" {
            println!(
                "{}",
                deny(
                    "Clusterfork cannot find the project. Restart Codex in the folder set up with `cfork-relay init --codex`."
                )
            );
        }
        return;
    };
    let mut env = environment();
    env["CFORK_HARNESS"] = if codex { "codex" } else { "claude" }.into();
    let event = args["hook_event_name"].as_str().unwrap_or_default();
    if !codex && event == "SessionStart" {
        let file = std::env::var_os("CLAUDE_ENV_FILE");
        let done = file.map(|file| pass_on(file.as_ref(), &repo).is_ok());
        if let Some(done) = done {
            // Without it the daemon looks at the shells itself.
            env["CFORK_PASSED_ON"] = done.into();
        }
        // After a compaction the commands still have what they had.
        if relay::ON && (done.is_some() || args["source"] != "compact") {
            note_confined(&repo, &args, done == Some(true));
        }
    }
    if relay::ON && event == "SessionEnd" {
        note_confined(&repo, &args, false);
    }
    if relay::ON
        && event == "PreToolUse"
        && let Some(why) = refusal(&repo, &args, codex)
    {
        let mut out = deny(why);
        out["systemMessage"] = why.into();
        println!("{out}");
        return;
    }
    if codex && event == "UserPromptSubmit" {
        // The daemon may have another PATH, or none of the person's settings.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let found = std::env::split_paths(&path).map(|d| d.join("codex")).find(|p| p.is_file());
        if let Some(program) = found.as_ref().and_then(|p| p.to_str()) {
            env["CFORK_CODEX"] = program.into();
            env["CODEX_HOME"] = std::env::var("CODEX_HOME").unwrap_or_default().into();
        }
    }
    let waiting = repo.state().join("waiting");
    let name = format!("{:020}-{}.json", crate::util::now_ms(), std::process::id());
    if event == "UserPromptSubmit" {
        env["CFORK_PROMPT_ID"] = name.clone().into();
    }
    let queue = || {
        let text = json!({ "args": args, "env": env }).to_string();
        let half = waiting.join(format!("{name}.half"));
        std::fs::create_dir_all(&waiting)?;
        std::fs::write(&half, text)?;
        std::fs::rename(&half, waiting.join(&name))
    };
    let until = begun() + HOOK_TIMEOUT;
    let mut queued = false;
    loop {
        // A daemon that has to be started looks at the folder first. It should know by then whose
        // edit it finds there.
        if !queued && event.starts_with("PostToolUse") && !running(&repo) {
            queued = queue().is_ok();
        }
        let left = until.saturating_duration_since(Instant::now());
        match ask_within(&repo, "hook", args.clone(), env.clone(), left) {
            Ok(r) => {
                if queued {
                    let _ = std::fs::remove_file(waiting.join(&name));
                }
                if patch && r.data["hookSpecificOutput"]["permissionDecision"] != "deny" {
                    break;
                }
                if !r.data.is_null() {
                    println!("{}", r.data);
                }
                return;
            }
            // The daemon was killed while it had our call. Every call has an id, so asking the
            // next one is safe.
            Err(e) if e.is::<HungUp>() && Instant::now() < until => {}
            Err(_) => break,
        }
    }
    if patch {
        println!(
            "{}",
            deny(
                "[clusterfork] No answer about this patch. Check the files before retrying. Codex must not apply it again."
            )
        );
        return;
    }
    if relay::ON && event == "PreToolUse" && edits_project(&repo, &args) {
        let why = "Nothing was changed, because Clusterfork's daemon gave no answer. Try again.";
        println!("{}", deny(why));
    }
    // The daemon hears of it later, so that the edit keeps its author. What comes before a tool
    // is only of use in time.
    if !queued && event != "PreToolUse" {
        let _ = queue();
    }
}

/// The daemon was there and went without an answer.
#[derive(Debug)]
struct HungUp(std::path::PathBuf);

impl std::fmt::Display for HungUp {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the daemon hung up; see {}", self.0.display())
    }
}

impl std::error::Error for HungUp {}
