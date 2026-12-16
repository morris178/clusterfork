//! Asking the daemon, and starting it if there is none.

use crate::daemon::{Request, Response, build, program, replaced};
use crate::repo::Repo;
use crate::shell::PASSED_ON;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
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

pub fn ask(repo: &Repo, name: &str, args: Value) -> Result<Response> {
    let until = Instant::now() + UNCLEAR;
    let r = loop {
        let mut env = environment_of_command();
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
    if let Some(warning) = &r.warning {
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
        bail!("Clusterfork is not set up in {}; run `cfork init`", repo.root.display());
    }
    start(repo, false, until)
}

/// Starts a daemon and waits until it answers.
pub fn start(repo: &Repo, create: bool, until: Instant) -> Result<UnixStream> {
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

/// Has every shell of the session say whose it is. A session that goes on has the same file.
fn pass_on(file: &std::path::Path) -> std::io::Result<()> {
    let before = std::fs::read_to_string(file).unwrap_or_default();
    if before.contains(PASSED_ON) {
        return Ok(());
    }
    let end = if before.is_empty() || before.ends_with('\n') { "" } else { "\n" };
    std::fs::write(file, format!("{before}{end}{PASSED_ON}"))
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
    let Some(repo) = start.and_then(|s| Repo::find(s.as_ref()).ok()) else { return };
    if !repo.initialised() {
        return;
    }
    let mut env = environment();
    env["CFORK_HARNESS"] = if codex { "codex" } else { "claude" }.into();
    let event = args["hook_event_name"].as_str().unwrap_or_default();
    if !codex
        && event == "SessionStart"
        && let Some(file) = std::env::var_os("CLAUDE_ENV_FILE")
    {
        // Without it the daemon looks at the shells itself.
        env["CFORK_PASSED_ON"] = pass_on(file.as_ref()).is_ok().into();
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
