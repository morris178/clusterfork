//! Builds a program in the served directory, starts it, and does so again after changes. The old
//! one runs until there is a new one.

use super::*;
use crate::builds;
use crate::program::{self, Made, Program};
use std::io::{BufRead, IsTerminal, Seek};
use std::thread::JoinHandle;

/// How long a program has to save its work when it is replaced.
const PATIENCE: Duration = Duration::from_secs(3);
/// One that has run for so long works.
const WORKS: Duration = Duration::from_secs(3);
/// Lines of a build that are looked at.
const LINES: usize = 20_000;

/// What a program needs to be started.
pub struct Place<'a> {
    pub repo: &'a Repo,
    pub root: &'a Root,
    pub port: u16,
}

pub struct Native {
    program: Program,
    building: Option<Building>,
    /// Something has changed since the last build began.
    pub stale: bool,
    made: Made,
    /// What is running or ran last.
    state: State,
    /// When it started.
    start: Instant,
    /// Its last lines, and whether they are from stderr.
    said: VecDeque<(String, bool)>,
    readers: Vec<JoinHandle<()>>,
    /// Whether its crash is known to the daemon.
    crashed: bool,
    log: i64,
    shown: u64,
}

/// What the next program in this process has to know.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// Changes with the result of a build.
    made: Option<String>,
    at: Option<At>,
    /// The last position that could be built.
    built: Option<Id>,
    /// The last two whose program worked.
    worked: [Option<Id>; 2],
    crashed: bool,
    stale: bool,
}

struct Building {
    group: Group,
    start: Instant,
    at: At,
    lines: Arc<Mutex<Vec<String>>>,
    listed: Arc<Mutex<Vec<PathBuf>>>,
    readers: Vec<JoinHandle<()>>,
}

impl Group {
    /// Asks once and waits, so that a program can save what it has.
    fn stop(&mut self, patience: Duration) {
        use rustix::process::{Signal, kill_process_group, test_kill_process_group};
        let start = Instant::now();
        if kill_process_group(self.pid, Signal::TERM).is_err() {
            return;
        }
        while start.elapsed() < patience {
            let _ = self.try_wait();
            if test_kill_process_group(self.pid).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Waits for the rest of some output, but not for what somebody has left running.
fn finish(readers: Vec<JoinHandle<()>>) {
    let start = Instant::now();
    while !readers.iter().all(JoinHandle::is_finished)
        && start.elapsed() < Duration::from_millis(500)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn say(text: &str) {
    eprintln!("cfork dev: {text}");
}

impl Native {
    pub fn new(program: Program, root: &Root, live: &Live, before: Option<State>) -> Self {
        let state = before.unwrap_or(State { stale: true, ..State::default() });
        Self {
            program: program.with_out(&root.path),
            building: None,
            stale: state.stale || live.shown > 0,
            made: Made::default(),
            crashed: state.crashed,
            state,
            start: Instant::now(),
            said: VecDeque::new(),
            readers: vec![],
            log: live.log,
            shown: live.shown,
        }
    }

    pub fn is_building(&self) -> bool {
        self.building.is_some()
    }

    pub fn state(&self) -> State {
        State { crashed: self.crashed, stale: self.stale, ..self.state.clone() }
    }

    pub fn line(&mut self, line: String, err: bool) {
        if self.said.len() == 400 {
            self.said.pop_front();
        }
        self.said.push_back((line, err));
    }

    /// Takes note of what was published, begins a build if there is none, and ends one that is
    /// done. Returns the exit code if nothing can come after it.
    pub fn tick(
        &mut self,
        here: &Place,
        live: &mut Live,
        running: &mut Running,
        tx: &mpsc::Sender<Message>,
        frozen: bool,
    ) -> Result<Option<ExitCode>> {
        if std::mem::replace(&mut self.shown, live.shown) != live.shown {
            self.stale = true;
        }
        if std::mem::replace(&mut self.log, live.log) != live.log {
            // Positions start anew in another log.
            (self.state.built, self.state.worked) = (None, [None; 2]);
        }
        if running.child.is_some() && self.start.elapsed() > WORKS {
            self.works(live);
        }
        let status = match &mut self.building {
            Some(b) => b.group.try_wait()?,
            None => None,
        };
        if let Some(status) = status {
            let done = self.building.take().expect("it has ended");
            let good = self.built(here, live, running, tx, done, status)?;
            if !good && frozen {
                return Ok(Some(ExitCode::FAILURE));
            }
        }
        if self.stale && self.building.is_none() {
            self.stale = false;
            match self.build(here, live) {
                Ok(b) => self.building = Some(b),
                Err(e) => {
                    ensure!(!STOP.load(Ordering::Relaxed) && !frozen, e);
                    say(&format!("{e:#}"));
                }
            }
            self.enter(live, running)?;
        }
        Ok(None)
    }

    fn build(&self, here: &Place, live: &Live) -> Result<Building> {
        let dir = &live.folder.root;
        let mut cmd = command(here.repo, &self.program.build, dir, &here.root.own, here.port)?;
        builds::environment(&mut cmd, dir);
        if std::io::stderr().is_terminal() && std::env::var_os("CARGO_TERM_COLOR").is_none() {
            cmd.env("CARGO_TERM_COLOR", "always");
        }
        say(&format!("building: {}", self.program.shown()));
        let start = Instant::now();
        let (group, output) = Group::with_output(cmd.stdin(Stdio::null()))?;
        let (lines, listed) = (Arc::default(), Arc::default());
        let readers = output.into_iter().flatten();
        let readers = readers.map(|r| gather(r.into(), Arc::clone(&lines), Arc::clone(&listed)));
        let readers = readers.collect();
        Ok(Building { group, start, at: live.at.clone(), lines, listed, readers })
    }

    /// Returns whether the program was built and could be started.
    fn built(
        &mut self,
        here: &Place,
        live: &mut Live,
        running: &mut Running,
        tx: &mpsc::Sender<Message>,
        done: Building,
        status: ExitStatus,
    ) -> Result<bool> {
        let Building { group, start, at, lines, listed, readers } = done;
        let took = format!("{:.1} s", start.elapsed().as_secs_f64());
        finish(readers);
        drop(group);
        live.folder.built = SystemTime::now();
        let (dir, files) = (live.folder.root.clone(), &live.folder.files);
        let listed = std::mem::take(&mut *listed.lock().unwrap());
        let made = match status.success() {
            true => self.made.look(&self.program, &listed, &dir, files),
            false => None,
        };
        let Some(made) = made else {
            let lines = lines.lock().unwrap();
            let faults = if status.success() {
                let missing = format!("there is no {} after it", self.program.run[0]);
                vec![program::Fault { text: missing, ..Default::default() }]
            } else {
                program::faults(&lines, &dir, files)
            };
            let old = if running.child.is_some() {
                "the program from before still runs"
            } else {
                "nothing runs until it builds"
            };
            let first = &faults[0];
            let place = match first.line {
                0 => String::new(),
                n => format!("{}:{n}: ", first.path),
            };
            say(&format!("the build failed after {took}, {old}: {place}{}", first.text));
            let engine = live.good.as_ref().and_then(|g| g.projected.as_ref());
            if let Some(h) = &mut live.health {
                h.built(faults, at, self.state.built, engine);
            }
            self.enter(live, running)?;
            return Ok(false);
        };
        self.state.built = Some(at.pos);
        if let Some(h) = &mut live.health {
            h.built(vec![], at.clone(), None, None);
        }
        // After a crash it may be a file that the program only reads.
        let again = running.child.is_none() && self.crashed;
        if self.state.made.as_ref() == Some(&made) && !again {
            say(&format!("built in {took}, and the program is the same as before"));
            // So what has come in since did it no harm.
            let old = self.state.at.replace(at.clone()).map(|old| old.pos);
            if old.is_some() && self.state.worked[0] == old {
                self.state.worked[0] = Some(at.pos);
            }
            self.enter(live, running)?;
            return Ok(true);
        }
        let restarted = running.child.is_some();
        if restarted && self.start.elapsed() > WORKS {
            self.works(live);
        }
        self.stop(running);
        (self.state.made, self.state.at) = (Some(made), Some(at.clone()));
        let mut cmd = command(here.repo, &self.program.run, &dir, &here.root.own, here.port)?;
        builds::environment(&mut cmd, &dir);
        // `cargo run` would repeat every warning.
        cmd.env("CARGO_BUILD_WARNINGS", "allow");
        if std::io::stdin().is_terminal() {
            // In the background, where reading from a terminal stops a program for good.
            cmd.stdin(Stdio::null());
        }
        self.start = Instant::now();
        self.said.clear();
        let (child, output) = match Group::with_output(&mut cmd) {
            Ok(started) => started,
            Err(e) => {
                ensure!(!STOP.load(Ordering::Relaxed), e);
                let fault = program::Fault { text: format!("{e:#}"), ..Default::default() };
                self.crash(live, running, fault)?;
                return Ok(false);
            }
        };
        let [Some(out), Some(err)] = output else { bail!("no output to read") };
        let pid = child.pid.as_raw_nonzero();
        self.read(&out, &err, tx)?;
        (running.child, running.out, running.err) = (Some(child), Some(out), Some(err));
        say(&format!(
            "built in {took}, {} (pid {pid})",
            if restarted { "restarted" } else { "started" }
        ));
        if let Some(h) = &mut live.health {
            h.restarted(at);
        }
        self.enter(live, running)?;
        Ok(true)
    }

    /// Passes on what the program prints.
    pub fn read(&mut self, out: &OwnedFd, err: &OwnedFd, tx: &mpsc::Sender<Message>) -> Result<()> {
        self.readers = forward_all(out, err, tx)?;
        Ok(())
    }

    /// The program is of use, so whatever comes later was not in it.
    fn works(&mut self, live: &mut Live) {
        let Some(at) = &self.state.at else { return };
        if self.state.worked[0] != Some(at.pos) {
            self.state.worked = [Some(at.pos), self.state.worked[0]];
        }
        if std::mem::take(&mut self.crashed)
            && let Some(h) = &mut live.health
        {
            h.crashed(None, at.clone(), None, None);
        }
    }

    pub fn stop(&mut self, running: &mut Running) {
        if let Some(mut child) = running.child.take() {
            child.stop(PATIENCE);
        }
        (running.out, running.err) = (None, None);
        finish(std::mem::take(&mut self.readers));
    }

    /// It has ended by itself. `last` is what it printed and nobody has read yet.
    pub fn ended(
        &mut self,
        live: &mut Live,
        running: &mut Running,
        status: ExitStatus,
        rx: &mpsc::Receiver<Message>,
        later: &mut Vec<Message>,
    ) -> Result<()> {
        let after = self.start.elapsed();
        self.stop(running);
        for message in rx.try_iter() {
            match message {
                Message::Output(line, _, err) => self.line(line, err),
                message => later.push(message),
            }
        }
        if program::ended_well(status) {
            say("the program has ended; it starts again when there is a new one");
            self.works(live);
            return self.enter(live, running);
        }
        // What it died of is on stderr, if it says so at all.
        let errors = self.said.iter().any(|l| l.1);
        let said: Vec<&str> =
            self.said.iter().filter(|l| l.1 || !errors).map(|l| l.0.trim()).collect();
        let folder = &live.folder;
        let fault = program::crash(status, after, &said, &folder.root, &folder.files);
        self.crash(live, running, fault)
    }

    fn crash(
        &mut self,
        live: &mut Live,
        running: &mut Running,
        fault: program::Fault,
    ) -> Result<()> {
        let place = match fault.line {
            0 => String::new(),
            n => format!(" at {}:{n}", fault.path),
        };
        say(&format!("the program crashed{place}: {}", fault.text));
        say("it starts again after the next change");
        self.crashed = true;
        let at = self.state.at.clone().unwrap_or_else(|| live.at.clone());
        // One that had worked already was broken by what came into it, not since.
        let [last, before] = self.state.worked;
        let good = if last == Some(at.pos) { before } else { last };
        let engine = live.good.as_ref().and_then(|g| g.projected.as_ref());
        if let Some(h) = &mut live.health {
            h.crashed(Some(fault), at, good, engine);
        }
        self.enter(live, running)
    }

    /// For `cfork dev --list`.
    fn enter(&self, live: &Live, running: &mut Running) -> Result<()> {
        let is = match (&running.child, &self.building) {
            (Some(child), _) => format!("pid={}", child.pid.as_raw_nonzero()),
            (None, Some(_)) => "building".into(),
            (None, None) if self.crashed => "crashed".into(),
            (None, None) if self.state.built.is_none() => "does not build".into(),
            (None, None) => "ended".into(),
        };
        let (view, dir) = (&live.view, live.folder.root.display());
        let name = &running.name;
        let line = format!("{view}  PORT={}  {is}  {dir}  {name}\n", running.port);
        running.lock.set_len(0)?;
        running.lock.rewind()?;
        running.lock.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// Reads what a build prints: for the person, for a look at its errors, and from Cargo the list
/// of programs.
fn gather(
    from: fs::File,
    lines: Arc<Mutex<Vec<String>>>,
    listed: Arc<Mutex<Vec<PathBuf>>>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut from = BufReader::new(from);
        let mut line = Vec::new();
        while from.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if line.starts_with(b"{\"reason\":") {
                let found = program::listed(&String::from_utf8_lossy(&line));
                listed.lock().unwrap().extend(found);
            } else {
                let _ = std::io::stderr().write_all(&line);
                let mut lines = lines.lock().unwrap();
                if lines.len() < LINES {
                    lines.push(clean(&line));
                }
            }
            line.clear();
        }
    })
}

/// The program behind the command of `cfork dev`, if it is one to build.
pub fn find(repo: &Repo, args: &Args, first: &Frame) -> Result<Option<Program>> {
    let build = args.build.clone().or_else(|| repo.text(&["config", "cfork.build"]).ok());
    if build.as_ref().is_some_and(|b| b.trim().is_empty()) {
        return Ok(None);
    }
    // The base is not yet what last-good shows.
    let names: Names = if first.view == "last-good" {
        let all = repo.text(&["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?;
        all.split('\0').map(String::from).collect()
    } else {
        first.files.iter().map(|f| f.0.clone()).collect()
    };
    let program = Program::find(&args.command, build.as_deref(), &names)?;
    if program.is_none()
        && let Some(hint) = program::hint(&args.command, &names)
    {
        say(hint);
    }
    Ok(program)
}
