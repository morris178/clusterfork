//! A team runs its app: data of one's own, who broke it, and a daemon that comes and goes.
mod harness;
use harness::{Agent, Project, kill, wait_for};
use rusqlite::Connection;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);

struct Server {
    child: Child,
    root: PathBuf,
    port: String,
    err: Arc<Mutex<String>>,
}

/// Prints its port and directory and goes on until there is a file called "quit".
const WAIT: &str = r#"echo "$PORT $PWD $URL"; while ! test -f quit; do sleep .02; done"#;

impl Server {
    fn new(p: &Project, args: &[&str], command: &str) -> Server {
        Server::start(p.command("cfork"), args, command)
    }

    fn start(mut cfork: Command, args: &[&str], command: &str) -> Server {
        let mut child = cfork
            .arg("dev")
            .args(args)
            .args(["--", "sh", "-c", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let err = Arc::new(Mutex::new(String::new()));
        let (mut from, to) = (child.stderr.take().unwrap(), err.clone());
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                to.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        let mut line = String::new();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        out.read_line(&mut line).unwrap();
        let mut words = line.split_whitespace().map(String::from);
        let (Some(port), Some(root)) = (words.next(), words.next()) else {
            std::thread::sleep(Duration::from_millis(200));
            panic!("no server: {}", err.lock().unwrap())
        };
        // Or a full pipe would stop it.
        std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
        Server { child, root: root.into(), port, err }
    }

    fn expect(&self, path: &str, content: &str) {
        wait_for(|| std::fs::read_to_string(self.root.join(path)).is_ok_and(|s| s == content), LONG)
    }

    fn says(&self, text: &str) -> bool {
        self.err.lock().unwrap().contains(text)
    }

    fn get(&self, page: &str) -> String {
        let url = format!("http://127.0.0.1:{}{page}", self.port);
        let out = Command::new("curl").args(["-s", "-w", "%{http_code}", &url]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg(self.child.id().to_string()).status();
        let _ = self.child.wait();
    }
}

fn users(db: &std::path::Path) -> i64 {
    Connection::open(db).unwrap().query_row("SELECT count(*) FROM users", [], |r| r.get(0)).unwrap()
}

fn change(db: &std::path::Path, sql: &str) {
    Connection::open(db).unwrap().execute_batch(sql).unwrap();
}

// ---- own data ----

#[test]
fn own_data_is_private_and_kept_until_a_fresh_copy_is_asked_for() {
    let p =
        Project::new(&[("a", "base"), (".gitignore", "data/*\n!data/seed\n"), ("data/seed", "s")]);
    let original = p.root.join("data/app.db");
    let link = format!("URL=file:{}?mode=rw\n", original.display());
    p.put(".env", &link);
    // Somebody has it open, and what they wrote last is only in the file beside it.
    let open = Connection::open(&original).unwrap();
    open.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
    open.execute_batch(
        "PRAGMA wal_autocheckpoint=0; CREATE TABLE users(name); INSERT INTO users VALUES('a'),('b')",
    )
    .unwrap();
    let before = std::fs::read(&original).unwrap();
    let agent = |session: &str| {
        let mut c = p.command("cfork");
        c.env("CFORK_SESSION", session).env("CFORK_BRANCH", session).env("URL", link.trim());
        c
    };
    let own = ["merged", "--own", "data"];
    let first = Server::start(agent("first"), &own, WAIT);
    let second = Server::start(agent("second"), &own, WAIT);
    let (mine, theirs) = (first.root.join("data/app.db"), second.root.join("data/app.db"));
    assert_eq!((users(&mine), users(&theirs)), (2, 2));
    let env = std::fs::read_to_string(first.root.join(".env")).unwrap();
    assert_eq!(env, format!("URL=file:{}?mode=rw\n", mine.display()));

    change(&mine, "DELETE FROM users");
    std::fs::write(first.root.join("data/upload"), "new").unwrap();
    assert_eq!((users(&mine), users(&theirs)), (0, 2));
    assert_eq!(open.query_row("SELECT count(*) FROM users", [], |r| r.get(0)), Ok(2));
    assert_eq!(std::fs::read(&original).unwrap(), before);
    let list = p.cfork(&["dev", "--list"]);
    assert!(list.contains("by first, own data"), "{list}");

    // One at a time, but the data outlives the server.
    let busy = agent("first").args(["dev"]).args(own).args(["--", "true"]).output().unwrap();
    let busy = String::from_utf8_lossy(&busy.stderr).to_string();
    assert!(busy.contains("you already have a server with this data"), "{busy}");
    drop(first);
    assert!(mine.exists() && !mine.with_file_name("seed").exists());
    let again = Server::start(agent("first"), &own, WAIT);
    assert_eq!(again.root.join("data/app.db"), mine);
    assert_eq!(users(&mine), 0);
    again.expect("data/upload", "new");
    again.expect("data/seed", "s");
    drop(again);
    let fresh = Server::start(agent("first"), &[&own[..], &["--fresh"]].concat(), WAIT);
    assert_eq!(users(&mine), 2);
    assert!(!fresh.root.join("data/upload").exists());
    assert!(!p.exists("data/upload"));
}

#[test]
fn own_takes_only_ignored_paths_inside_the_project() {
    let p = Project::new(&[("a", "base"), (".gitignore", "*.db\nlink\n")]);
    p.put("notes", "not ignored");
    let outside = p.root.parent().unwrap().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("x.db"), "theirs").unwrap();
    std::os::unix::fs::symlink(&outside, p.root.join("link")).unwrap();
    for (path, why) in [
        ("../outside/x.db", "not a file or directory inside the project"),
        ("/etc/passwd", "not a file or directory inside the project"),
        (".", "not a file or directory inside the project"),
        ("link/x.db", "leads out of the project"),
        ("a", "Git tracks it"),
        ("notes", "not ignored by Git"),
        (".git", "not for this"),
    ] {
        let said = p.fails(&["dev", "merged", "--own", path, "--", "true"]);
        assert!(said.contains(why), "{path}: {said}");
    }
    // Inside a directory a link out of it would be a way to somebody else's files.
    p.put("store.db/real", "r");
    std::os::unix::fs::symlink(&outside, p.root.join("store.db/out")).unwrap();
    let s = Server::new(&p, &["merged", "--own", "store.db"], WAIT);
    s.expect("store.db/real", "r");
    assert!(s.root.join("store.db/out").symlink_metadata().is_err());
    assert!(s.says("left out store.db/out"));
}

#[test]
fn a_full_path_to_shared_data_is_pointed_out() {
    let p = Project::new(&[("a", "base"), (".gitignore", "*.db\n")]);
    p.put("app.db", "data");
    p.put(".env", &format!("DB={}\n", p.root.join("app.db").display()));
    let s = Server::new(&p, &["merged"], WAIT);
    assert!(s.says(".env names app.db by its full path"));
    let s = Server::new(&p, &["merged", "--own", "app.db"], WAIT);
    assert!(!s.says("by its full path"));
}

// ---- a daemon that comes and goes ----

#[test]
fn a_server_goes_on_when_the_daemon_is_restarted_and_catches_up() {
    let p = Project::new(&[("a", "base"), ("b", "base"), ("c", "base")]);
    let mut a = p.agent("First");
    let merged = Server::new(&p, &["merged"], WAIT);
    let good = Server::new(&p, &["last-good", "--gate", "! grep -q bad a"], WAIT);
    a.write("a", "one");
    merged.expect("a", "one");
    good.expect("a", "one");

    p.cfork(&["stop"]);
    p.put("b", "while nobody looked");
    std::fs::remove_file(p.root.join("c")).unwrap();
    for s in [&merged, &good] {
        s.expect("b", "while nobody looked");
        wait_for(|| !s.root.join("c").exists(), LONG);
        assert!(s.says("the daemon is back"));
    }
    a.write("a", "bad");
    merged.expect("a", "bad");

    let old = p.pid();
    kill(old.clone());
    wait_for(|| p.pid() != old, LONG);
    a.write("b", "two");
    merged.expect("b", "two");
    good.expect("a", "one");
    a.write("a", "three");
    good.expect("a", "three");
    good.expect("b", "two");

    // Everything lands, and after a quiet time the next daemon starts a new log.
    p.cfork(&["land", "--all", "--unfinished", "-m", "all"]);
    a.write("a", "four");
    good.expect("a", "four");
    merged.expect("a", "four");
}

#[test]
fn a_server_goes_on_as_the_new_program() {
    let p = Project::new(&[("a", "base"), ("b", "base"), (".gitignore", "*.db\n")]);
    p.cfork(&["stop"]);
    p.put("x.db", "data");
    let program = p.root.parent().unwrap().join("home/bin/installed");
    let install = || {
        let new = program.with_extension("new");
        // Not in this process: a command started meanwhile would hold the file open for writing.
        let mut copy = Command::new("cp");
        copy.args([env!("CARGO_BIN_EXE_cfork").as_ref(), new.as_os_str()]);
        assert!(copy.status().unwrap().success());
        std::fs::rename(new, &program).unwrap();
    };
    install();
    let cfork = || p.command(program.to_str().unwrap());
    let status = || assert!(cfork().arg("status").output().unwrap().status.success());
    let merged = Server::start(cfork(), &["merged", "--own", "x.db"], WAIT);
    let good = Server::start(cfork(), &["last-good", "--gate", "! grep -q bad a"], WAIT);
    p.put("a", "one");
    merged.expect("a", "one");
    good.expect("a", "one");
    std::fs::write(merged.root.join("x.db"), "changed").unwrap();
    let list = || {
        let out = cfork().args(["dev", "--list"]).output().unwrap().stdout;
        let mut lines: Vec<_> = String::from_utf8(out).unwrap().lines().map(String::from).collect();
        lines.sort();
        lines
    };
    let running = list();
    assert_eq!(running.len(), 2);

    install();
    status();
    let pid = p.pid();
    p.put("a", "two");
    std::fs::remove_file(p.root.join("b")).unwrap();
    for s in [&merged, &good] {
        wait_for(|| s.says("going on with the new cfork"), LONG);
        s.expect("a", "two");
        wait_for(|| !s.root.join("b").exists(), LONG);
    }
    merged.expect("x.db", "changed");
    assert_eq!(list(), running, "the same processes at the same place");
    p.put("a", "three");
    merged.expect("a", "three");
    good.expect("a", "three");
    assert_eq!(p.pid(), pid, "an old program must not send the new daemon away");
    let roots = [merged.root.clone(), good.root.clone()];
    drop((merged, good));
    assert!(list().is_empty());
    assert!(!roots[1].exists());
    assert!(roots[0].join("x.db").exists() && !roots[0].join("a").exists());
}

/// T3 Code for one runs every session in a scope and ends that as a whole.
#[cfg(target_os = "linux")]
#[test]
fn the_daemon_outlives_the_scope_of_whoever_started_it() {
    // Only what is set: an empty address is not the same as none.
    let var = |name| std::env::var(name).ok().map(|value| (name, value));
    let bus: Vec<_> =
        ["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"].into_iter().filter_map(var).collect();
    let works = |program: &str, args: &[&str]| {
        let out = Command::new(program).arg("--user").args(args).output();
        out.is_ok_and(|o| o.status.success())
    };
    // A CI job runs in a system service, and from there nothing can move into a user's scope.
    if !works("systemd-run", &["--scope", "--quiet", "--collect", "true"]) {
        return eprintln!("no systemd scopes for this user; not tested");
    }
    let p = Project::new(&[("a", "base")]);
    p.cfork(&["stop"]);
    let scope = format!("cfork-test-{}.scope", std::process::id());
    let run = format!("{} status && touch started && sleep 60", env!("CARGO_BIN_EXE_cfork"));
    let mut session = p
        .command("systemd-run")
        .envs(bus.clone())
        .args(["--user", "--scope", "--quiet", "--collect", "--unit", &scope, "sh", "-c", &run])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(|| p.exists("started"), LONG);
    let pid = p.pid();
    let cgroup = || std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
    wait_for(|| cgroup().contains(&format!("cfork-{pid}.scope")), LONG);
    assert!(works("systemctl", &["stop", &scope]));
    session.wait().unwrap();
    assert!(cgroup().contains("cfork-"), "still running");
    let stop = p.command(env!("CARGO_BIN_EXE_cfork")).envs(bus).arg("stop").status();
    assert!(stop.unwrap().success());
}

#[test]
fn a_server_ends_when_clusterfork_is_removed() {
    let p = Project::new(&[("a", "base")]);
    let mut s = Server::new(&p, &["merged"], WAIT);
    p.cfork(&["eject"]);
    wait_for(|| s.child.try_wait().unwrap().is_some(), LONG);
    wait_for(|| s.says("Clusterfork was removed from this project"), LONG);
    assert!(!s.root.exists());
}

// ---- who broke the app ----

/// Answers like a dev server: a page is a file, "throw" in it an error, "import x" needs an
/// "export" in lib. "crash" and "mismatch" are found only by a browser, which sends what it found
/// back here. Prints what Next prints.
const APP: &str = r#"
const fs = require('fs'), http = require('http');
const read = f => fs.existsSync(f) ? fs.readFileSync(f, 'utf8') : null;
const mismatch = `[browser] Uncaught Error: Hydration failed because the server rendered HTML didn't match the client. This can happen if a SSR-ed Client Component used:

- Variable input such as \`Date.now()\` or \`Math.random()\` which changes each time it's called.

It can also happen if the client has a browser extension installed which messes with the HTML before React loaded.

https://react.dev/link/hydration-mismatch

  ...
    <HTTPAccessFallbackErrorBoundary pathname="/shop" notFound={<SegmentViewNode>}>
      <RedirectErrorBoundary router={{...}}>
+       <a className="skip">
-       <ErrorPage>
`;
http.createServer((q, r) => {
  const file = 'pages' + (q.url === '/' ? '/index' : q.url), text = read(file);
  if (q.headers['user-agent'] !== 'cfork') (text ?? '').split('\n').forEach((l, i) => {
    const at = `\n    at Page (${process.cwd()}/${file}:${i + 1}:3)`;
    if (l.includes('crash')) console.error(`[browser] Uncaught TypeError: ${l}${at}`);
    if (l.includes('mismatch')) console.error(mismatch + at);
  });
  let at = 0, error;
  (text ?? '').split('\n').forEach((l, i) => {
    if (l.includes('throw')) [at, error] = [i + 1, l];
    if (l.includes('import') && !read('lib').includes('export')) [at, error] = [i + 1, 'no such export'];
  });
  const status = text === null ? 404 : at ? 500 : 200;
  if (at) console.error(` ⨯ Error: ${error}\n    at Page (${process.cwd()}/${file}:${at}:3)`);
  r.statusCode = status; r.end('');
  console.log(` ${q.method} ${q.url} ${status} in 3ms`);
}).listen(process.env.PORT, () => console.log(process.env.PORT, process.cwd()));
"#;

fn app<'a>(more: &[(&'a str, &'a str)]) -> Project {
    let files = [("server.js", APP), ("pages/index", "hello"), ("lib", "export")];
    Project::new(&[&files[..], more].concat())
}

#[test]
fn whoever_broke_the_app_hears_of_it_once_until_it_works_again() {
    let p = app(&[("pages/users", "one\ntwo")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let s = Server::new(&p, &["merged"], "exec node server.js");
    assert_eq!(s.get("/users"), "200");
    // Nobody asks for the page again but the server itself.
    a.write("pages/users", "one\nthrow 1");
    let broken = || p.cfork(&["status"]).contains("The app is broken");
    wait_for(broken, LONG);
    let said = a.read("pages/index");
    let text = "The app is broken at pages/users:2: Error: throw 1 (/users: server error, seen on \
                merged, http://localhost:";
    assert!(said.contains("To do") && said.contains(text), "{said}");
    // Whoever runs into it sees who is on it.
    assert_eq!(s.get("/users"), "500");
    let said = b.read("pages/index");
    assert!(!said.contains("broken"), "{said}");
    for seen in [p.cfork(&["status"]), p.cfork(&["why", "pages/users:2"])] {
        assert!(seen.contains(text) && seen.contains("first: has read it"), "{seen}");
    }
    // The same again is no news, another error is.
    a.write("pages/users", "zero\none\nthrow 1");
    std::thread::sleep(Duration::from_secs(4));
    assert!(broken());
    assert!(!a.read("pages/index").contains("broken"));
    a.write("pages/users", "throw other");
    let mut said = String::new();
    wait_for(
        || {
            said = a.read("pages/index");
            said.contains("The app is broken")
        },
        LONG,
    );
    assert!(said.contains("pages/users:1: Error: throw other"), "{said}");
    // Somebody else repairs it.
    b.read("pages/users");
    b.write("pages/users", "fine");
    wait_for(|| !broken(), LONG);
    let said = a.read("pages/index");
    assert!(said.contains("The app works again (pages/users)"), "{said}");
    assert!(!said.contains("To do"), "{said}");
}

#[test]
fn an_error_shown_elsewhere_goes_to_whoever_changed_something_since_it_worked() {
    let p = app(&[]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("pages/shop", "import x");
    let s = Server::new(&p, &["merged"], "exec node server.js");
    assert_eq!(s.get("/shop"), "200");
    b.write("lib", "nothing here");
    wait_for(|| p.cfork(&["status"]).contains("The app is broken"), LONG);
    let said = a.read("pages/index");
    assert!(!said.contains("broken"), "the line is first's, the cause is not: {said}");
    let said = b.read("pages/index");
    assert!(said.contains("broken at pages/shop:1: Error: no such export"), "{said}");
}

/// One mismatch was shown to everybody as "The app is broken" at a line of React's drawing of it.
#[test]
fn what_react_says_about_hydration_is_not_a_broken_app() {
    let p = app(&[("pages/shop", "one")]);
    let mut a = p.agent("First");
    let s = Server::new(&p, &["merged"], "exec node server.js");
    a.write("pages/shop", "one\nmismatch");
    s.expect("pages/shop", "one\nmismatch");
    assert_eq!(s.get("/shop"), "200");
    wait_for(|| s.says("Hydration failed"), LONG);
    std::thread::sleep(Duration::from_secs(4));
    assert!(!p.cfork(&["status"]).contains("broken"), "{}", p.cfork(&["status"]));
    assert!(!a.read("lib").contains("broken"));
    // Not so a real error right behind one.
    a.write("pages/shop", "mismatch\ncrash here");
    s.expect("pages/shop", "mismatch\ncrash here");
    assert_eq!(s.get("/shop"), "200");
    wait_for(|| p.cfork(&["status"]).contains("The app is broken"), LONG);
    let said = a.read("lib");
    assert!(said.contains("broken at pages/shop:2: [browser] Uncaught TypeError: crash"), "{said}");
}

/// Its file need not change for that, and nobody but a browser can tell.
#[test]
fn an_error_of_the_browser_is_over_once_the_app_was_rebuilt_without_it() {
    let p = app(&[("pages/shop", "one")]);
    let mut a = p.agent("First");
    let s = Server::new(&p, &["merged"], "exec node server.js");
    a.write("pages/shop", "crash");
    s.expect("pages/shop", "crash");
    assert_eq!(s.get("/shop"), "200");
    let broken = || p.cfork(&["status"]).contains("The app is broken");
    wait_for(broken, LONG);
    assert!(a.read("lib").contains("The app is broken at pages/shop:1"));
    a.write("lib", "export what was missing");
    wait_for(|| !broken(), LONG);
    assert!(a.read("lib").contains("The app works again (pages/shop)"));
}

#[test]
fn an_error_on_a_server_of_ones_own_is_nobody_elses_business() {
    let p = app(&[("pages/shop", "one"), (".gitignore", "*.db\n")]);
    p.put("x.db", "data");
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    let shared = Server::new(&p, &["merged"], "exec node server.js");
    let own = ["merged", "--own", "x.db"];
    let mine = Server::start(a.command("cfork"), &own, "exec node server.js");
    b.write("pages/shop", "crash");
    for s in [&shared, &mine] {
        s.expect("pages/shop", "crash");
    }
    assert_eq!(mine.get("/shop"), "200");
    let mut said = String::new();
    let mut told = || {
        said += &a.read("lib");
        said.contains("broken")
    };
    wait_for(&mut told, LONG);
    let text = format!(
        "first's own server is broken at pages/shop:1: [browser] Uncaught TypeError: crash (seen \
         on merged, http://localhost:{}, ",
        mine.port
    );
    assert!(said.contains(&text), "{said}");
    assert!(a.bash_as_agent(&["status"]).contains("first's own server is broken"));
    for seen in [b.read("lib"), c.read("lib"), c.bash_as_agent(&["status"])] {
        assert!(!seen.contains("broken"), "{seen}");
    }
    assert!(!p.cfork(&["why", "pages/shop:1"]).contains("broken"));
    // On the one for all it is the author's.
    assert_eq!(shared.get("/shop"), "200");
    wait_for(|| p.cfork(&["status"]).contains("The app is broken"), LONG);
    let said = b.read("lib");
    let text = format!("(seen on merged, http://localhost:{}, ", shared.port);
    assert!(said.contains("The app is broken at pages/shop:1") && said.contains(&text), "{said}");
    assert!(!said.contains("own server"), "{said}");
    assert!(!c.read("lib").contains("broken"));
    // Without that one, nobody else would tell the author.
    drop(shared);
    b.write("pages/shop", "crash again");
    mine.expect("pages/shop", "crash again");
    assert_eq!(mine.get("/shop"), "200");
    let mut said = String::new();
    let mut told = || {
        said += &b.read("lib");
        said.contains("first's own server is broken at pages/shop:1")
    };
    wait_for(&mut told, LONG);
    assert!(!c.read("lib").contains("broken"));
}

#[test]
fn what_is_fixed_before_anybody_read_it_is_never_told() {
    let p = app(&[]);
    let mut a = p.agent("First");
    let s = Server::new(&p, &["merged"], "exec node server.js");
    assert_eq!(s.get("/"), "200");
    a.write("pages/index", "throw 1");
    let broken = || p.cfork(&["status"]).contains("The app is broken");
    wait_for(broken, LONG);
    p.put("pages/index", "fine");
    wait_for(|| !broken(), LONG);
    let said = a.read("lib");
    assert!(!said.contains("broken") && !said.contains("works again"), "{said}");

    // An open trouble outlives the daemon and is not told twice.
    a.write("pages/index", "throw 2");
    wait_for(broken, LONG);
    assert!(a.read("lib").contains("throw 2"));
    p.cfork(&["stop"]);
    wait_for(|| s.says("the daemon is back"), LONG);
    std::thread::sleep(Duration::from_secs(3));
    assert!(broken());
    assert!(!a.read("lib").contains("throw 2"));
    drop(s);
    wait_for(|| !broken(), LONG);
}

/// Six subagents were told "fix it" about a file that one of them was just about to write.
#[test]
fn what_is_missing_is_for_whoever_imports_it() {
    let p = Project::new(&[("src/a.ts", "export const a = 1;\n")]);
    let mut main = p.agent("First");
    let (mut one, mut two) = (main.subagent("Worker"), main.subagent("Worker"));
    let start = |patience: &str| {
        let mut cfork = p.command("cfork");
        cfork.env("CFORK_PATIENCE", patience);
        Server::start(cfork, &["last-good"], WAIT)
    };
    let s = start("0.1"); // 2 s, and 18 s
    two.write("src/two.ts", "export const two = 2;\n");
    s.expect("src/two.ts", "export const two = 2;\n");
    // In time nobody hears a word.
    one.write("src/page.ts", "import { b } from './b';\nexport const p = b;\n");
    wait_for(|| s.err.lock().unwrap().contains("missing import ./b"), LONG);
    one.write("src/b.ts", "export const b = 1;\n");
    s.expect("src/b.ts", "export const b = 1;\n");
    for agent in [&mut main, &mut one, &mut two] {
        assert!(!agent.read("src/a.ts").contains("last-good"));
    }
    // Then its author does, and nobody else.
    one.write("src/more.ts", "import { c } from './c';\nexport const m = c;\n");
    two.write("src/three.ts", "export const three = 3;\n");
    wait_for(|| p.cfork(&["status"]).contains("missing import ./c"), LONG);
    let said = one.read("src/a.ts");
    assert!(said.contains("Once that is there, the work goes in by itself"), "{said}");
    assert!(!two.read("src/a.ts").contains("last-good"));
    assert!(!main.read("src/a.ts").contains("last-good"));
    // Whoever leads them, if it stays like that.
    wait_for(|| main.read("src/a.ts").contains("missing import ./c"), LONG);
    assert!(!two.read("src/a.ts").contains("last-good"));
}

/// The server says it a moment before the agent is told, and the agent is told only once.
fn hears(agent: &mut Agent, told: &mut String, what: &str) {
    let end = Instant::now() + LONG;
    while !told.contains(what) {
        assert!(Instant::now() < end, "no {what:?} in {told:?}");
        std::thread::sleep(Duration::from_millis(20));
        *told += &agent.bash("true");
    }
}

/// What one of them breaks held back all, as they had one branch.
#[test]
fn a_broken_file_of_one_subagent_holds_back_only_that_one() {
    let p = Project::new(&[("src/a.ts", "export const a = 1;\n")]);
    let main = p.agent("First");
    let (mut one, mut two) = (main.subagent("Worker"), main.subagent("Worker"));
    let s = Server::start(p.command("cfork"), &["last-good"], WAIT);
    // It is told once, with whatever it does next when that is known.
    let mut told = one.write("src/one.ts", "export const one = {;\n");
    wait_for(|| s.says("last-good held first/worker:"), LONG);
    two.write("src/two.ts", "export const two = 2;\n");
    s.expect("src/two.ts", "export const two = 2;\n");
    hears(&mut one, &mut told, "last-good held first/worker");
    assert!(!two.read("src/a.ts").contains("last-good"));
    assert!(!s.root.join("src/one.ts").exists());
    one.edit("src/one.ts", "{;", "{};");
    s.expect("src/one.ts", "export const one = {};\n");
    p.sound();
}

/// All files parse and all imports are there, and still the app died while it loaded. Finding that
/// takes Babel's parser, as Next.js brings it along: here `NODE_PATH` says where it is.
#[test]
fn modules_that_import_each_other_are_held_if_that_cannot_load() {
    let modules = std::env::var("NODE_PATH").unwrap_or_default();
    if !PathBuf::from(&modules).join("@babel/parser").exists() {
        eprintln!("skipped: no @babel/parser in NODE_PATH");
        return;
    }
    let p = Project::new(&[
        // Like this from the start, and nobody's fault.
        ("old/page.ts", "import { x } from './x';\nexport const page = () => x;\n"),
        ("old/x.ts", "import { y } from './y';\nexport const x = 1;\nexport const z = y;\n"),
        ("old/y.ts", "import { x } from './x';\nexport const y = [x];\n"),
        ("src/all.ts", "export class No extends Error {}\nexport const all = {};\n"),
        ("src/page.ts", "import { play } from './play';\nexport const page = () => play();\n"),
        ("src/play.ts", "export const play = () => 1;\n"),
    ]);
    let mut a = p.agent("First");
    let mut cfork = p.command("cfork");
    cfork.env("NODE_PATH", modules);
    let s = Server::start(cfork, &["last-good"], WAIT);
    let held = |text: &str| s.err.lock().unwrap().contains(text);
    s.expect("old/y.ts", "import { x } from './x';\nexport const y = [x];\n");
    a.write("old/y.ts", "import { x } from './x';\nexport const y = [x, 2];\n");
    s.expect("old/y.ts", "import { x } from './x';\nexport const y = [x, 2];\n");
    // Only a type, only later, or a function: that loads.
    let fine = "import type { All } from './all';\nimport { No } from './all';\n\
                export type My = All;\nexport const play = () => new No();\n";
    let all = "import { play } from './play';\nexport class No extends Error {}\n\
               export type All = typeof play;\nexport function all() {\n  return { play };\n}\n";
    a.write("src/all.ts", all);
    a.write("src/play.ts", fine);
    s.expect("src/play.ts", fine);
    s.expect("src/all.ts", all);
    // The page loads play.ts first, that loads all.ts, and there is no `play` yet.
    let bad = all
        .replace("export function all() {\n  return { play };\n}", "export const all = { play };");
    // It is told once, with whatever it does next when that is known.
    let mut told = a.write("src/all.ts", &bad);
    wait_for(|| held("src/all.ts:4: uses play from ./play before that is ready"), LONG);
    s.expect("src/all.ts", all);
    hears(&mut a, &mut told, "and src/page.ts loads that one first");
    // A file of its own for what both need.
    a.write("src/no.ts", "export class No extends Error {}\n");
    let fine = fine.replace("{ No } from './all'", "{ No } from './no'");
    a.write("src/play.ts", &fine);
    s.expect("src/play.ts", &fine);
    s.expect("src/all.ts", &bad);
}
