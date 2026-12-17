//! Checks by a person in a terminal: what cfork reads along, and that the command doesn't notice.

mod harness;

use harness::{CFORK, Project, wait_for};
use rustix::termios::{LocalModes, OutputModes, Termios, Winsize, tcgetattr, tcsetwinsize};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(30);

/// A terminal window with one program in it.
struct Window {
    keys: File,
    /// The program's end. It also keeps the window open after the program has ended.
    end: OwnedFd,
    child: Child,
    shown: Arc<Mutex<Vec<u8>>>,
}

fn size(columns: u16, rows: u16) -> Winsize {
    Winsize { ws_col: columns, ws_row: rows, ws_xpixel: 0, ws_ypixel: 0 }
}

impl Window {
    fn new(command: &mut Command, change: impl FnOnce(&mut Command)) -> Window {
        use rustix::fs::{Mode, OFlags};
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        rustix::io::fcntl_setfd(&ours, rustix::io::FdFlags::CLOEXEC).unwrap();
        grantpt(&ours).unwrap();
        unlockpt(&ours).unwrap();
        let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
        let end = rustix::fs::open(ptsname(&ours, vec![]).unwrap(), flags, Mode::empty()).unwrap();
        tcsetwinsize(&end, size(100, 30)).unwrap();
        let to = || Stdio::from(end.try_clone().unwrap());
        command.env("TERM", "xterm").stdin(to()).stdout(to()).stderr(to());
        change(command);
        // SAFETY: two system calls.
        unsafe {
            command.pre_exec(|| {
                rustix::process::setsid()?;
                Ok(rustix::process::ioctl_tiocsctty(std::io::stdin())?)
            });
        }
        let child = command.spawn().unwrap();
        // Or they stay open here.
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let keys = File::from(ours);
        let (mut from, shown) = (keys.try_clone().unwrap(), Arc::<Mutex<Vec<u8>>>::default());
        let to = shown.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0; 1 << 16];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                to.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Window { keys, end, child, shown }
    }

    fn shown(&self) -> String {
        String::from_utf8_lossy(&self.shown.lock().unwrap()).into()
    }

    fn until(&self, text: &str) {
        let end = Instant::now() + LONG;
        while !self.shown().contains(text) {
            assert!(Instant::now() < end, "no {text:?} in {:?}", self.shown());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The shell after the check. What is typed before that would be for the command where nobody
    /// can be asked who reads, and not come back in a Linux that forbids it.
    fn prompts_after(&self, text: &str) {
        self.until(text);
        wait_for(|| self.shown().split_once(text).is_some_and(|(_, s)| s.contains("$ ")), LONG);
    }

    fn types(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    /// Asked from our side: on macOS the other one is dead once its first process has ended.
    fn set(&self) -> Termios {
        let mut set = tcgetattr(&self.keys).unwrap();
        // macOS sets this by itself for a moment.
        set.local_modes.remove(LocalModes::PENDIN);
        set
    }

    fn ended(&mut self) -> ExitStatus {
        let end = Instant::now() + LONG;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.catch_up();
                return status;
            }
            assert!(Instant::now() < end, "still running: {:?}", self.shown());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The last of it may still be on its way to the thread. What is written now comes after it.
    fn catch_up(&self) {
        const MARK: &str = "\x01that was all\x01";
        if rustix::io::write(&self.end, MARK.as_bytes()).is_err() {
            // On macOS it is dead by now.
            return std::thread::sleep(Duration::from_millis(50));
        }
        self.until(MARK);
        let mut shown = self.shown.lock().unwrap();
        let at = memchr::memmem::find(&shown, MARK.as_bytes()).unwrap();
        shown.drain(at..at + MARK.len());
    }

    /// What the command wrote: all after cfork's first line and before what it says at the end.
    fn output(&mut self) -> String {
        self.ended();
        let all = self.shown();
        let all = all.split_once("/app\r\n").unwrap_or_else(|| panic!("{all:?}")).1;
        all.split("cfork: whose").next().unwrap().into()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn check(p: &Project, command: &str) -> Window {
    Window::new(p.command(CFORK).args(["check", "--", command]), |_| {})
}

/// With a shell around it, which can do more with it than wait.
fn shell(p: &Project, line: &str) -> Window {
    Window::new(p.command("sh").args(["-c", line]), |_| {})
}

/// One that somebody types in.
fn bash(p: &Project) -> Window {
    let shell = ["--norc", "--noprofile", "-i"];
    let w = Window::new(p.command("bash").args(shell).env("PS1", "$ "), |_| {});
    w.until("$ ");
    w
}

/// Whether a process runs that was started with that text, besides the shell from `shell`.
fn runs(text: &str) -> bool {
    let all =
        Command::new("ps").args(["-A", "-o", "stat=", "-o", "args="]).output().unwrap().stdout;
    let is_it = |l: &str| l.contains(text) && !l.starts_with('Z') && !l.contains("sh -c cfork");
    String::from_utf8_lossy(&all).lines().any(is_it)
}

/// Kills the cfork that a window of `shell` waits for.
fn kill_cfork(w: &Window) {
    let all = ["-A", "-o", "pid=", "-o", "ppid=", "-o", "args="];
    let all = Command::new("ps").args(all).output().unwrap().stdout;
    let shell = w.child.id().to_string();
    let all = String::from_utf8_lossy(&all);
    let mut words = all.lines().map(|l| l.split_whitespace().collect::<Vec<_>>());
    harness::kill(words.find(|l| l[1] == shell).unwrap()[0]);
}

fn project() -> Project {
    Project::new(&[("src/cart.py", "a = 1\nb = 2\nc = 3\n"), ("src/pay.py", "a = 1\nb = 2\n")])
}

#[test]
fn a_person_hears_whose_a_failure_is() {
    let p = project();
    let mut a = p.agent("build the shop page");
    a.edit("src/cart.py", "b = 2", "b = 3");
    p.put("src/pay.py", "a = 1\nb = 4\n");
    let mut w = check(&p, "echo src/cart.py:2:1: no; echo src/pay.py:2:1: no >&2; exit 3");
    assert_eq!(w.ended().code(), Some(3));
    let said = w.shown();
    assert!(said.contains("src/cart.py:2: by build-shop-page"), "{said}");
    assert!(said.contains("src/pay.py:2: yours"), "{said}");
    assert!(!check(&p, "echo src/cart.py:2:1: no").output().contains("whose"));
    // The test of a landing goes the same way.
    let land = ["land", "-m", "Pay", "--test", "echo src/pay.py:2:1: no; exit 3"];
    let mut w = Window::new(p.command(CFORK).args(land), |_| {});
    assert!(!w.ended().success());
    assert!(w.shown().contains("src/pay.py:2: yours"), "{}", w.shown());
}

/// The output goes to the same screen as before, byte by byte.
#[test]
fn the_command_is_in_a_terminal() {
    let p = project();
    let said =
        check(&p, "test -t 0 && test -t 1 && test -t 2 && stty size <&1 && stty size <&2").output();
    assert_eq!(said, "30 100\r\n30 100\r\n");
    let said = check(&p, "printf 'a\\033[31mb\\033[0m\\n1%%\\r2%%\\r\\nc\\td'").output();
    assert_eq!(said, "a\x1b[31mb\x1b[0m\r\n1%\r2%\r\r\nc\td");
    // Both in one, so in order.
    let said = check(&p, "for i in 1 2 3 4 5 6 7 8 9; do echo o$i; echo e$i >&2; done").output();
    let all: String = (1..10).map(|i| format!("o{i}\r\ne{i}\r\n")).collect();
    assert_eq!(said, all);
}

#[test]
fn only_one_of_the_two_is_a_terminal() {
    let p = project();
    let ask = "test -t 1 && echo out >&2; test -t 2 && echo err >&2; echo src/pay.py:1:1; exit 3";
    let file = |name: &str| File::create(p.root.join("..").join(name)).unwrap();
    let check = |change: &dyn Fn(&mut Command)| {
        Window::new(p.command(CFORK).args(["check", "--", ask]), |c| change(c))
    };
    let mut w = check(&|c| {
        c.stdout(file("out"));
    });
    assert_eq!(w.ended().code(), Some(3));
    let said = w.shown();
    assert!(said.contains("\nerr\r\n") && !said.contains("\nout\r\n"), "{said}");
    assert!(said.contains("src/pay.py:1: committed before"), "{said}");
    assert_eq!(p.file("../out"), "src/pay.py:1:1\n");
    let mut w = check(&|c| {
        c.stderr(file("err"));
    });
    w.ended();
    assert_eq!(w.shown(), "src/pay.py:1:1\r\n");
    assert!(p.file("../err").contains("\nout\ncfork: whose"), "{}", p.file("../err"));
}

#[test]
fn nothing_is_lost_of_much_output() {
    let p = project();
    let mut w = check(&p, "seq 400000; echo src/pay.py:1:1; exit 3");
    let said = w.output();
    assert!(said.lines().take(400_000).map(str::parse).eq((1..=400_000).map(Ok)));
    assert_eq!(said.matches("\r\n").count(), said.matches('\n').count());
    assert!(said.ends_with("src/pay.py:1:1\r\n"));
    assert!(w.shown().contains("src/pay.py:1: committed before"));
}

/// Meanwhile the terminal takes it as it comes. Whatever ends that, it is as before.
#[test]
fn much_output_leaves_the_terminal_as_it_was() {
    let p = project();
    let flooded = |w: &Window| !w.set().output_modes.contains(OutputModes::OPOST);
    let is_flooded = |w: &Window| wait_for(|| flooded(w), LONG);
    let was = |w: &Window, set: &Termios| {
        wait_for(|| w.set().output_modes == set.output_modes, LONG);
        assert_eq!(w.set().local_modes, set.local_modes);
    };
    // A pause.
    p.put("pause.sh", "yes & read x; kill $!; echo quiet; sleep 60; echo never\n");
    let mut w = check(&p, "exec sh pause.sh");
    let before = w.set();
    is_flooded(&w);
    w.types("\n");
    w.until("quiet");
    was(&w, &before);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!flooded(&w));
    // Ctrl-C.
    w.types("\x03");
    assert_eq!(w.ended().signal(), Some(2));
    was(&w, &before);
    let mut w = check(&p, "yes");
    is_flooded(&w);
    w.types("\x03");
    assert_eq!(w.ended().signal(), Some(2));
    was(&w, &before);
    // Ctrl-Z, and then the end.
    let mut w = bash(&p);
    w.types("cfork check -- 'yes flood1'\n");
    is_flooded(&w);
    w.types("\x1a");
    w.until("Stopped");
    w.types("echo; stty -a | grep -c -e -opost; kill %1\n");
    w.until("\n0\r\n");
    wait_for(|| !runs("yes flood1"), LONG);
    // cfork is killed.
    let w = shell(&p, "cfork check -- 'yes flood2'; sleep 60");
    is_flooded(&w);
    kill_cfork(&w);
    was(&w, &before);
    wait_for(|| !runs("yes flood2"), LONG);
    assert!(!flooded(&w));
}

#[test]
fn a_progress_bar_hides_no_place() {
    let p = project();
    for before in [
        "1/2 [=> ]\\r",
        "1/2\\033[2K\\033[1G",
        "\\033[1A|\\b/\\b",
        "\\033]9;4;1;50\\033\\\\",
        "1/2\\033[A",
        "x\\033]8;;https://a.b/c\\007link\\033]8;;\\007\\t",
        "\\033(B\\033[m",
        "\\033[01m\\033[K",
    ] {
        let mut w = check(&p, &format!("printf '{before}src/pay.py:1:1: no'; exit 3"));
        w.ended();
        assert!(w.shown().contains("src/pay.py:1: committed before"), "{before}: {}", w.shown());
    }
}

#[test]
fn the_command_reads_from_the_terminal() {
    let p = project();
    let ask = "printf 'Name? '; read n; stty -echo; printf 'Word? '; read w; stty echo; echo; echo \"$n/$w\"";
    let mut w = check(&p, ask);
    w.until("Name? ");
    w.types("hana\n");
    w.until("Word? ");
    w.types("secret\n");
    assert_eq!(w.output(), "Name? hana\r\nWord? \r\nhana/secret\r\n");
}

#[test]
fn what_was_typed_ahead_is_for_whoever_reads_next() {
    let p = project();
    // Like macOS, cfork would have to put it back, and only there it may.
    if cfg!(target_os = "macos") || std::env::var_os("CFORK_LIKE_MACOS").is_none() {
        let mut w = shell(&p, "cfork check -- 'echo on; sleep 0.5'; read n; echo \"left $n\"");
        w.until("\non");
        w.types("next\n");
        w.until("left next");
    }
    // The command may be that, after a while. It is shown once, as it was when it was typed.
    let ask = "echo on; sleep 0.5; printf 'Name? '; read a; read b; echo $a/$b";
    let mut w = check(&p, ask);
    w.until("\non");
    w.types("hana\nkim\n");
    assert_eq!(w.output(), "on\r\nhana\r\nkim\r\nName? hana/kim\r\n");
}

/// Whoever asks for a password has discarded what was typed before, or it would be sent as one.
/// Many at once, since it depends on who is faster.
#[test]
fn what_was_typed_ahead_is_no_password() {
    let p = project();
    let ask = "echo on; sleep 0.3; exec python3 -c 'import getpass; print(getpass.getpass())'";
    let one = || {
        let mut w = check(&p, ask);
        w.until("\non\r\n");
        w.types("ahead\n");
        w.until("Password: ");
        w.types("secret\n");
        assert_eq!(w.output(), "on\r\nahead\r\nPassword: \r\nsecret\r\n");
    };
    std::thread::scope(|s| (0..24).for_each(|_| drop(s.spawn(one))));
}

/// As curses does it: the settings are made where the program writes, and keys come from its
/// input. Killed like that, it leaves the terminal as it was.
#[test]
fn settings_made_through_the_output_are_the_terminals() {
    let p = project();
    let program = "import os, sys, termios, tty
def keys():
    old = termios.tcgetattr(1)
    new = termios.tcgetattr(1)
    new[3] &= ~(termios.ICANON | termios.ECHO)
    termios.tcsetattr(1, termios.TCSADRAIN, new)
    os.write(1, b'key? ')
    key = os.read(0, 1)
    if key == b'k':
        os.kill(os.getpid(), 9)
    termios.tcsetattr(1, termios.TCSADRAIN, old)
    os.write(1, b'it was ' + key + b'\\n')
keys()
";
    p.put("keys.py", program);
    for (key, end) in [("x", "it was x\r\n"), ("k", "")] {
        let mut w = check(&p, "exec python3 keys.py");
        let before = w.set();
        assert!(before.output_modes.contains(OutputModes::OPOST));
        w.until("key? ");
        let during = w.set();
        assert!(!during.local_modes.intersects(LocalModes::ICANON | LocalModes::ECHO));
        assert_eq!(during.output_modes, before.output_modes);
        w.types(key);
        assert_eq!(w.output(), format!("key? {end}"));
        assert_eq!(w.set().local_modes, before.local_modes);
        assert_eq!(w.set().input_modes, before.input_modes);
    }
}

/// It reads from its input, only not at once.
#[test]
fn a_busy_program_loses_no_keys() {
    let p = project();
    let program = "import os, termios, time
old = termios.tcgetattr(1)
new = termios.tcgetattr(1)
new[3] &= ~(termios.ICANON | termios.ECHO)
termios.tcsetattr(1, termios.TCSADRAIN, new)
os.write(1, b'busy ')
time.sleep(1.2)
key = os.read(0, 1)
termios.tcsetattr(1, termios.TCSADRAIN, old)
os.write(1, b'it was ' + key + b'\\n')
";
    p.put("keys.py", program);
    let mut w = check(&p, "exec python3 keys.py");
    w.until("busy ");
    w.types("x");
    assert_eq!(w.output(), "busy it was x\r\n");
}

/// The same for one that reads where it writes, and without a delay.
#[test]
fn a_key_is_there_at_once() {
    let p = project();
    let program = "import os, termios, time
new = termios.tcgetattr(2)
new[3] &= ~(termios.ICANON | termios.ECHO)
termios.tcsetattr(2, termios.TCSADRAIN, new)
os.write(1, b'key? ')
os.write(1, b'it was ' + os.read(2, 1))
";
    p.put("keys.py", program);
    let times = (0..5).map(|_| {
        let mut w = check(&p, "exec python3 keys.py");
        w.until("key? ");
        let start = Instant::now();
        w.types("x");
        w.until("it was x");
        start.elapsed()
    });
    let best = times.min().unwrap();
    assert!(best < Duration::from_millis(300), "{best:?}");
}

#[test]
fn lines_reach_a_program_that_reads_where_it_writes() {
    let p = project();
    let mut w = check(&p, "printf 'Name? '; read n <&2; read m <&1; read o </dev/tty; echo $n$m$o");
    w.until("Name? ");
    w.types("ha\n");
    w.types("na\n");
    w.types("!\n");
    let said = w.output();
    assert!(said.starts_with("Name? ") && said.ends_with("hana!\r\n"), "{said:?}");
}

/// `less` does it: it opens the terminal that its errors go to.
#[test]
fn keys_reach_a_program_that_reads_where_it_writes() {
    let p = project();
    let program = "import os, termios
tty = os.open(os.ttyname(2), os.O_RDONLY)
old = termios.tcgetattr(tty)
new = termios.tcgetattr(tty)
new[3] &= ~(termios.ICANON | termios.ECHO)
termios.tcsetattr(tty, termios.TCSADRAIN, new)
for _ in range(3):
    os.write(1, b'key? ')
    os.write(1, os.read(tty, 1) + b'\\n')
termios.tcsetattr(tty, termios.TCSADRAIN, old)
";
    p.put("keys.py", program);
    let mut w = check(&p, "exec python3 keys.py");
    w.until("key? ");
    w.types("a");
    w.until("key? a\r\nkey? ");
    w.types("bc");
    assert_eq!(w.output(), "key? a\r\nkey? b\r\nkey? c\r\n");
}

#[test]
fn a_new_size_reaches_the_command() {
    let p = project();
    let ask =
        "trap 'stty size <&1' WINCH; trap 'exit 1' INT; echo on; while :; do sleep 0.05; done";
    let mut w = check(&p, ask);
    w.until("\non");
    tcsetwinsize(&w.keys, size(70, 20)).unwrap();
    w.until("20 70");
    w.types("\x03");
    assert_eq!(w.ended().signal(), Some(libc::SIGINT));
}

/// The command may take its time to clean up, and all of that is still shown.
#[test]
fn ctrl_c_ends_both_after_the_command_cleaned_up() {
    let p = project();
    let ask = "trap 'sleep 0.4; printf \"\\033[?25h\"; echo src/pay.py:1:1 bye; exit 0' INT; printf '\\033[?25lon'; while :; do sleep 0.05; done";
    let mut w = check(&p, ask);
    let before = w.set();
    w.until("\x1b[?25lon");
    w.types("\x03");
    assert_eq!(w.ended().signal(), Some(libc::SIGINT));
    let said = w.shown();
    assert!(said.ends_with("\x1b[?25hsrc/pay.py:1:1 bye\r\n"), "{said:?}");
    assert_eq!(w.set().local_modes, before.local_modes);
    // So nothing is committed whose test was stopped, whatever the test says.
    p.put("src/pay.py", "a = 5\n");
    let mut w = Window::new(p.command(CFORK).args(["land", "-m", "Pay", "--test", ask]), |_| {});
    w.until("\x1b[?25lon");
    w.types("\x03");
    assert_eq!(w.ended().signal(), Some(libc::SIGINT));
    assert_eq!(p.git(&["log", "--format=%s"]), "base\n");
}

#[test]
fn ctrl_z_and_fg_work() {
    let p = project();
    let mut w = bash(&p);
    // Says something when it is stopped, and then stops.
    p.put(
        "stop.py",
        "import os, select, signal, sys, time
def stop(*_):
    time.sleep(0.02)
    os.write(1, b'cleared\\n')
    signal.signal(signal.SIGTSTP, signal.SIG_DFL)
    os.kill(os.getpid(), signal.SIGTSTP)
    os.write(1, b'back\\n')
signal.signal(signal.SIGTSTP, stop)
os.write(1, b'started\\n')
# A signal just before a read would wait for its end.
while not select.select([0], [], [], 0.1)[0]:
    pass
sys.stdin.readline()
os.write(1, b'done\\n')
sys.exit(4)
",
    );
    w.types("cfork check -- 'exec python3 stop.py'\n");
    w.until("started");
    w.types("\x1a");
    w.until("Stopped");
    let said = w.shown();
    assert!(said.find("cleared").unwrap() < said.find("Stopped").unwrap(), "{said}");
    w.types("fg\n");
    w.until("back");
    w.types("\n");
    w.prompts_after("done\r\n");
    w.types("echo \"code $?\"\n");
    w.until("code 4");
    w.types("exit\n");
    w.ended();
}

#[test]
fn a_shell_to_type_in_has_jobs() {
    let p = project();
    let mut w = check(&p, "bash --norc --noprofile -i");
    w.types("set -o | grep monitor\n");
    w.until("monitor        \ton");
    w.types("exit 6\n");
    assert_eq!(w.ended().code(), Some(6));
    assert!(!w.shown().contains("no job control"), "{}", w.shown());
}

/// Without a shell around it nobody could continue it, so Ctrl-Z does nothing.
#[test]
fn ctrl_z_without_a_shell_stops_nothing() {
    let p = project();
    let mut w = check(&p, "echo on; read x; echo \"got $x\"");
    w.until("\non");
    w.types("\x1a");
    std::thread::sleep(Duration::from_millis(300));
    w.types("it\n");
    assert!(w.ended().success());
    assert!(w.shown().contains("got it"));
}

#[test]
fn how_the_command_ends() {
    let p = project();
    assert_eq!(check(&p, "exit 7").ended().code(), Some(7));
    assert_eq!(check(&p, "kill -9 $$").ended().code(), Some(1));
    // It stays, with the output open.
    let start = Instant::now();
    let mut w = check(&p, "sleep 20 & echo $! > ../pid; echo src/pay.py:1:1; exit 3");
    assert_eq!(w.ended().code(), Some(3));
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(w.shown().contains("src/pay.py:1: committed before"), "{}", w.shown());
    // Nor does it wait when only this process is asked to end.
    let mut w = check(&p, "echo on; sleep 5");
    w.until("\non");
    let pid = rustix::process::Pid::from_child(&w.child);
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    wait_for(|| w.child.try_wait().unwrap().is_some(), Duration::from_secs(3));
    assert_eq!(w.ended().signal(), Some(libc::SIGTERM));
}

/// Whoever sends a signal to cfork means the command, and it is told at once.
#[test]
fn a_signal_to_cfork_alone_reaches_the_command() {
    use rustix::process::{Pid, Signal, kill_process};
    let p = project();
    for (signal, name) in [(Signal::INT, "INT"), (Signal::TERM, "TERM")] {
        let ask = format!("trap 'echo told; exit 0' {name}; echo on; while :; do sleep 0.05; done");
        let mut w = check(&p, &ask);
        w.until("\non");
        kill_process(Pid::from_child(&w.child), signal).unwrap();
        assert_eq!(w.ended().signal(), Some(signal.as_raw()));
        assert!(w.shown().contains("told"), "{}", w.shown());
    }
    // A program that takes a Ctrl-C for something else goes on, and it ends as it wants to.
    let ask = "trap 'echo told' INT; echo on; while ! read x; do :; done; exit 5";
    let mut w = check(&p, ask);
    w.until("\non");
    w.types("\x03");
    w.until("told");
    w.types("more\n");
    assert_eq!(w.ended().code(), Some(5));
}

/// What is left running writes to the screen or the file as long as it wants, and nothing of
/// cfork is left after that.
#[test]
fn a_program_in_the_background_goes_on_writing() {
    let p = project();
    let ask = |name: &str| format!("(sleep 1.5; echo {name}; echo {name} >&2) & echo now");
    let mut w = shell(&p, &format!("cfork check -- '{}'; echo over; sleep 4", ask("later1")));
    w.until("over");
    assert!(!w.shown().contains("\nlater1"), "{}", w.shown());
    w.until("later1\r\nlater1\r\n");
    wait_for(|| !runs("echo later1; echo later1 >&2) &"), LONG);
    assert!(w.child.try_wait().unwrap().is_none());
    // The same without a terminal.
    let file = p.root.join("../out");
    let to = File::create(&file).unwrap();
    let mut c = p.command(CFORK);
    c.args(["check", "--", &ask("later2")]).stdin(Stdio::null());
    let status = c.stdout(to.try_clone().unwrap()).stderr(to).status().unwrap();
    assert!(status.success());
    assert!(p.file("../out").ends_with("now\n"), "{}", p.file("../out"));
    wait_for(|| p.file("../out").ends_with("now\nlater2\nlater2\n"), LONG);
    wait_for(|| !runs("echo later2; echo later2 >&2) &"), LONG);
}

/// Killed, cfork can't clean up, but what it leaves behind does it.
#[test]
fn a_killed_cfork_leaves_the_terminal_in_order() {
    let p = project();
    let program = "import os, signal, sys, termios, time
new = termios.tcgetattr(1)
new[3] &= ~(termios.ICANON | termios.ECHO)
new[1] &= ~termios.OPOST
def bye(*_):
    os.write(1, b'bye')
    sys.exit()
signal.signal(signal.SIGHUP, bye)
termios.tcsetattr(1, termios.TCSADRAIN, new)
os.write(1, b'raw')
time.sleep(60)
";
    p.put("raw.py", program);
    let w = shell(&p, "cfork check -- 'exec python3 raw.py killed1'; sleep 3");
    let before = w.set();
    w.until("raw");
    wait_for(|| !w.set().local_modes.contains(LocalModes::ICANON), LONG);
    kill_cfork(&w);
    // The program is told that its terminal has gone, and what it says to that is still shown. The
    // shell may be faster with its "Killed".
    w.until("bye");
    wait_for(|| w.set().local_modes == before.local_modes, LONG);
    assert_eq!(w.set().output_modes, before.output_modes);
    wait_for(|| !runs("raw.py killed1"), LONG);
    // Nor does anything stay when the window is closed.
    let mut w = check(&p, "exec python3 raw.py killed2");
    w.until("raw");
    assert!(runs("raw.py killed2"));
    w.child.kill().unwrap();
    drop(w);
    wait_for(|| !runs("raw.py killed2"), LONG);
}

/// As in any other job: it goes on in the background until it wants to read.
#[test]
fn a_check_in_the_background() {
    let p = project();
    let mut w = bash(&p);
    w.types("cfork check -- 'echo on; sleep 0.5; read x; echo its $x' &\n");
    w.until("\non");
    w.until("\r\n");
    let end = Instant::now() + LONG;
    // The shell only says it with its next prompt.
    while !w.shown().contains("Stopped") {
        assert!(Instant::now() < end, "{}", w.shown());
        w.types("\n");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(!w.shown().contains("its it"), "{}", w.shown());
    w.types("fg\n");
    std::thread::sleep(Duration::from_millis(200));
    w.types("it\n");
    w.prompts_after("\nits it");
    w.types("exit\n");
    w.ended();
}

/// Not only as the whole command, but somewhere in it.
#[test]
fn a_shell_inside_has_jobs() {
    let p = project();
    let mut w = check(&p, "echo first; PS1='$ ' bash --norc --noprofile -i; echo last; exit 3");
    w.until("$ ");
    w.types("sleep 77\n");
    w.until("sleep 77\r\n");
    std::thread::sleep(Duration::from_millis(200));
    w.types("\x1a");
    w.until("Stopped");
    w.types("fg\n");
    std::thread::sleep(Duration::from_millis(200));
    w.types("\x03");
    w.until("^C");
    w.types("exit\n");
    assert_eq!(w.ended().code(), Some(3));
    assert!(w.shown().contains("last"), "{}", w.shown());
    assert!(!w.shown().contains("no job control"), "{}", w.shown());
}

/// Its keys stay its own.
#[test]
fn a_pager_next_to_it_gets_its_keys() {
    let p = project();
    let program = "import os, sys, termios
text = sys.stdin.read()
tty = os.open('/dev/tty', os.O_RDWR)
new = termios.tcgetattr(tty)
new[3] &= ~(termios.ICANON | termios.ECHO)
termios.tcsetattr(tty, termios.TCSADRAIN, new)
os.write(tty, b'key? ')
os.write(tty, b'it was ' + os.read(tty, 1) + text.encode())
";
    p.put("../pager.py", program);
    let mut w = shell(&p, "cfork check -- 'echo text; exec >&2; sleep 1' | python3 ../pager.py");
    std::thread::sleep(Duration::from_millis(400));
    w.types("x");
    w.until("it was xtext");
    w.ended();
}

#[test]
fn a_command_that_is_not_there() {
    let p = project();
    let mut w = Window::new(p.command(CFORK).args(["check", "--", "no-such-thing", "a"]), |_| {});
    assert!(!w.ended().success());
    assert!(w.shown().contains("no-such-thing"), "{}", w.shown());
}
