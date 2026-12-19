//! Programs that are built: what starts them again, what doesn't, and who hears of errors.
mod harness;
use harness::{Project, wait_for};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(60);

type Text = Arc<Mutex<String>>;

struct Dev {
    child: Child,
    out: Text,
    err: Text,
}

impl Dev {
    fn new(p: &Project, args: &[&str]) -> Dev {
        Dev::start(p.command("cfork"), args)
    }

    fn start(mut cfork: Command, args: &[&str]) -> Dev {
        cfork.arg("dev").args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cfork.spawn().unwrap();
        let out = gather(child.stdout.take().unwrap());
        let err = gather(child.stderr.take().unwrap());
        Dev { child, out, err }
    }

    fn says(&self, text: &str) -> usize {
        self.err.lock().unwrap().matches(text).count()
    }

    fn prints(&self, text: &str) -> usize {
        self.out.lock().unwrap().matches(text).count()
    }

    /// Waits until it has said something so many times.
    #[track_caller]
    fn expect(&self, text: &str, times: usize) {
        let start = std::time::Instant::now();
        while self.says(text) + self.prints(text) < times {
            let said = || format!("{}\n{}", self.out.lock().unwrap(), self.err.lock().unwrap());
            assert!(start.elapsed() < LONG, "not {times} times {text:?}:\n{}", said());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn root(&self) -> PathBuf {
        self.expect("PORT=", 1);
        let err = self.err.lock().unwrap();
        let line = err.lines().find(|l| l.contains("PORT=")).unwrap();
        line.split_whitespace().find(|w| w.starts_with('/')).unwrap().into()
    }

    fn stop(&mut self) {
        let _ = Command::new("kill").arg(self.child.id().to_string()).status();
        let _ = self.child.wait();
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        self.stop();
    }
}

fn gather(mut from: impl Read + Send + 'static) -> Text {
    let text = Text::default();
    let to = text.clone();
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            to.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    text
}

/// "Builds" a program by copying it, and fails with a compiler's words for "broken".
const CC: &str = "#!/bin/sh\necho $$ >> builds\nsleep ${SLOW:-0}\nif n=$(grep -n broken main.c); \
                  then echo \"main.c:${n%%:*}:1: error: broken things\" >&2; exit 1; fi\n\
                  grep -v '^//' main.c > app; chmod +x app\n";

/// Prints a line and goes on until it is asked to end.
fn forever(line: &str) -> String {
    format!("#!/bin/sh\necho {line} $$\nwhile :; do sleep .05; done\n")
}

/// With `sh cc` for a compiler.
fn small(main: &str) -> Project {
    let files = [("cc", CC), ("main.c", main), ("README.md", "one\n"), (".gitignore", "app\n")];
    Project::new(&files)
}

const SMALL: &[&str] = &["merged", "--build", "sh cc", "--", "./app"];

#[test]
fn a_rust_program_is_built_and_started_again() {
    let main = "mod sum;\nfn main() {\n    let unused = 1;\n    println!(\"sum {}\", sum::of(2));\n    \
                loop { std::thread::sleep(std::time::Duration::from_secs(1)) }\n}\n";
    let toml = "[package]\nname = \"small\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let p = Project::new(&[
        ("Cargo.toml", toml),
        ("src/main.rs", main),
        ("src/sum.rs", "pub fn of(x: i32) -> i32 {\n    x + 1\n}\n"),
        ("README.md", "one\n"),
        (".gitignore", "target\n"),
    ]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let cargo = || {
        let mut c = p.command("cfork");
        let home = std::env::var("HOME").unwrap_or_default();
        for (name, usual) in [("RUSTUP_HOME", ".rustup"), ("CARGO_HOME", ".cargo")] {
            c.env(name, std::env::var(name).unwrap_or(format!("{home}/{usual}")));
        }
        c.envs(std::env::var("RUSTUP_TOOLCHAIN").map(|t| ("RUSTUP_TOOLCHAIN", t)));
        Dev::start(c, &["merged", "--", "cargo", "run"])
    };
    let mut s = cargo();
    s.expect("sum 3", 1);
    s.expect("started (pid", 1);
    assert_eq!(s.says("unused variable"), 1, "cargo run would say it again");
    assert!(!p.exists("target"), "the project's own");
    // Cargo may write its lockfile there, and nobody puts an older one back.
    assert!(s.root().join("Cargo.lock").exists());

    b.write("README.md", "two\n");
    s.expect("the program is the same as before", 1);
    a.write("src/sum.rs", "pub fn of(x: i32) -> i32 {\n    x + 2\n}\n");
    s.expect("sum 4", 1);
    s.expect("restarted (pid", 1);

    // B's line is wrong since A's change, so it is A who hears of it.
    b.write("src/main.rs", &main.replace("sum {}", "total {}"));
    s.expect("total 4", 1);
    a.write("src/sum.rs", "pub fn of(x: &str) -> usize {\n    x.len()\n}\n");
    s.expect("the program from before still runs: src/main.rs:4: error[E0308]", 1);
    wait_for(|| p.cfork(&["status"]).contains("does not build"), LONG);
    let seen = a.bash("true");
    let text =
        "The app does not build: src/main.rs:4: error[E0308]: mismatched types (seen on merged";
    assert!(seen.contains("To do:") && seen.contains(text), "{seen}");
    assert!(seen.contains("expected `&str`, found integer"), "{seen}");
    let seen = b.bash("true");
    assert!(!seen.contains("does not build"), "{seen}");
    assert!(!a.bash("true").contains("does not build"), "once");
    a.write("src/sum.rs", "pub fn of(x: i32) -> i32 {\n    x + 3\n}\n");
    s.expect("total 5", 1);
    wait_for(|| !p.cfork(&["status"]).contains("does not build"), LONG);
    let seen = a.bash("true");
    assert!(seen.contains("The app works again"), "{seen}");

    // The next one finds everything built.
    s.stop();
    let s = cargo();
    s.expect("total 5", 1);
    assert_eq!(s.says("Compiling"), 0, "{}", s.err.lock().unwrap());
}

#[test]
fn a_c_program_needs_only_its_makefile() {
    let main = "#include <stdio.h>\n#include \"say.h\"\nint main(void) {\n    puts(SAY);\n    return 0;\n}\n";
    let p = Project::new(&[
        ("Makefile", "app: main.c say.h\n\tcc -o app main.c\nrun: app\n\t./app\n"),
        ("main.c", main),
        ("say.h", "#define SAY \"hello\"\n"),
        (".gitignore", "app\n"),
    ]);
    // Newer than everything, and not to be taken for what the view makes.
    p.put("app", "#!/bin/sh\necho somebody else\n");
    let mut a = p.agent("First");
    let s = Dev::new(&p, &["merged", "--", "./app"]);
    s.expect("hello\n", 1);
    s.expect("the program has ended", 1);
    let run = Dev::new(&p, &["merged", "--", "make", "run"]);
    run.expect("hello\n", 1);
    assert_ne!(s.root(), run.root(), "each has its own");
    a.write("say.h", "#define SAY undefined_name\n");
    s.expect("the build failed", 1);
    s.expect("undefined_name", 1);
    wait_for(|| p.cfork(&["status"]).contains("The app does not build: say.h:1"), LONG);
    a.write("say.h", "#define SAY \"good bye\"\n");
    s.expect("good bye\n", 1);
    run.expect("good bye\n", 1);
}

#[test]
fn a_go_program_runs_without_go_run() {
    if Command::new("go").arg("version").output().is_err() {
        return eprintln!("no Go here");
    }
    let main = "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"say\", 1)\n}\n";
    let p = Project::new(&[("go.mod", "module small\n\ngo 1.21\n"), ("main.go", main)]);
    let mut a = p.agent("First");
    let s = Dev::new(&p, &["merged", "--", "go", "run", "."]);
    s.expect("say 1", 1);
    a.write("main.go", &main.replace("1)", "nothing)"));
    s.expect("the build failed", 1);
    wait_for(|| p.cfork(&["status"]).contains("main.go:6: undefined: nothing"), LONG);
    a.write("main.go", &main.replace("1)", "[]int{1}[len(\"a\")])"));
    s.expect("the program crashed at main.go:6: panic: runtime error: index out of range", 1);
    wait_for(|| p.cfork(&["status"]).contains("The app crashed at main.go:6"), LONG);
    a.write("main.go", &main.replace("1)", "2)"));
    s.expect("say 2", 1);
    wait_for(|| !p.cfork(&["status"]).contains("crashed"), LONG);
}

#[test]
fn the_old_program_runs_until_there_is_a_new_one() {
    let p = small(&forever("one"));
    let mut a = p.agent("First");
    let mut cfork = p.command("cfork");
    // Long enough for what comes during a build, also on a busy machine.
    cfork.env("SLOW", "1.5");
    let s = Dev::start(cfork, SMALL);
    s.expect("one ", 1);
    let pid = s.out.lock().unwrap().split_whitespace().nth(1).unwrap().to_string();
    let runs = || harness::runs(&pid);
    // A change during a build waits, and gets a build of its own.
    a.write("main.c", &forever("two"));
    s.expect("building", 2);
    a.write("main.c", &forever("three"));
    assert!(runs());
    s.expect("two ", 1);
    assert!(!runs());
    s.expect("three ", 1);
    s.expect("restarted", 2);
    let builds = std::fs::read_to_string(s.root().join("builds")).unwrap();
    assert_eq!(builds.lines().count(), 3);
    let list = p.cfork(&["dev", "--list"]);
    assert!(list.starts_with("merged  PORT=") && list.contains("  pid="), "{list}");
}

#[test]
fn a_tool_that_is_done_runs_again_only_if_it_is_another() {
    let p = small("#!/bin/sh\necho done $(cat README.md)\n");
    let mut a = p.agent("First");
    let s = Dev::new(&p, SMALL);
    s.expect("done one", 1);
    s.expect("the program has ended", 1);
    a.write("README.md", "two\n");
    s.expect("the program is the same", 1);
    a.write("main.c", "// no difference\n#!/bin/sh\necho done $(cat README.md)\n");
    s.expect("the program is the same", 2);
    assert_eq!(s.prints("done"), 1);
    a.write("main.c", "#!/bin/sh\necho ready $(cat README.md)\n");
    s.expect("ready two", 1);
    assert_eq!(s.says("started (pid"), 2);
}

#[test]
fn a_crash_is_told_and_not_repeated() {
    let p = small(&forever("one"));
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let s = Dev::new(&p, SMALL);
    s.expect("one ", 1);
    // Long enough to count as one that works.
    std::thread::sleep(Duration::from_millis(3300));
    b.write("other", "x");
    s.expect("the program is the same", 1);
    b.bash("true");
    a.write(
        "main.c",
        "#!/bin/sh\necho starting\necho no settings >&2\ntest -f settings && sleep 60\nexit 3\n",
    );
    s.expect("the program crashed: exit code 3", 1);
    wait_for(|| p.cfork(&["status"]).contains("The app crashed: exit code 3"), LONG);
    let seen = a.bash("true");
    assert!(seen.contains("after its start: no settings (seen on merged"), "{seen}");
    assert!(!b.bash("true").contains("crashed"), "what B changed was in the one that worked");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(s.prints("starting"), 1, "no loop");
    // The program is the same, but what it reads is not.
    b.write("settings", "x");
    s.expect("starting", 2);
    wait_for(|| !p.cfork(&["status"]).contains("crashed"), LONG);
    let seen = a.bash("true");
    assert!(seen.contains("The app works again"), "{seen}");
}

#[test]
fn errors_of_ones_own_build_are_nobody_elses_business() {
    let p = small(&forever("one"));
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    let shared = Dev::new(&p, SMALL);
    shared.expect("one ", 1);
    p.put(".gitignore", "app\n*.db\n");
    p.put("x.db", "data");
    let own = [
        &["merged", "--own", "x.db", "--build"],
        &["echo main.c:1:1: error: only here; false"][..],
        &["--", "./app"],
    ]
    .concat();
    let own = Dev::start(b.command("cfork"), &own);
    own.expect("the build failed", 1);
    let mut seen = String::new();
    wait_for(
        || {
            seen.push_str(&b.bash("true"));
            seen.contains("does not build")
        },
        LONG,
    );
    assert!(
        seen.contains("second's own server does not build: main.c:1: error: only here"),
        "{seen}"
    );
    assert!(!a.read("main.c").contains("only here"));
    assert!(!p.cfork(&["status"]).contains("only here"));
    b.stop();
}

#[test]
fn a_program_can_save_its_work_and_one_that_hangs_is_ended() {
    let ends = "#!/bin/sh\ntrap 'echo saved; exit 0' TERM\necho one\nwhile :; do sleep .05; done\n";
    let hangs =
        "#!/bin/sh\ntrap '' TERM\nsleep 300 &\necho two $$ $!\nwhile :; do sleep .05; done\n";
    let p = small(ends);
    let mut a = p.agent("First");
    let mut s = Dev::new(&p, SMALL);
    s.expect("one", 1);
    a.write("main.c", hangs);
    s.expect("two ", 1);
    assert_eq!(s.prints("saved"), 1);
    a.write("main.c", ends);
    s.expect("one", 2);
    let out = s.out.lock().unwrap().clone();
    let line = out.lines().find(|l| l.starts_with("two ")).unwrap();
    for pid in line.split(' ').skip(1) {
        assert!(!harness::runs(pid), "{pid} is left");
    }
    s.stop();
    assert_eq!(s.prints("saved"), 2);
}

#[test]
fn a_build_command_can_be_set_for_the_project() {
    let p = small(&forever("one"));
    p.git(&["config", "cfork.build", "sh cc"]);
    let s = Dev::new(&p, &["merged", "--", "./app"]);
    s.expect("one ", 1);
    // For the one that is no program.
    let web = Dev::new(&p, &["merged", "--build", "", "--", "sh", "-c", "echo plain; sleep 60"]);
    web.expect("plain", 1);
    assert_eq!(web.says("building"), 0);
    web.expect("http://localhost:", 1);
    // A frozen view has nothing to wait for.
    p.put("main.c", "#!/bin/sh\nexit 7\n");
    let mut snap = Dev::new(&p, &["snap-e1", "--", "./app"]);
    assert_eq!(snap.child.wait().unwrap().code(), Some(7));
}

#[test]
fn a_build_may_copy_files_again_but_not_change_them() {
    let cc = "#!/bin/sh\nmkdir -p out && cp asset out/ && echo changed >> asset && rm -f app\n\
              cp main.c app && grep -q exit main.c || chmod +x app\n";
    let p = Project::new(&[("cc", cc), ("asset", "a\n"), ("main.c", &forever("one"))]);
    let mut a = p.agent("First");
    let s = Dev::new(&p, SMALL);
    s.expect("one ", 1);
    let asset = s.root().join("asset");
    wait_for(|| std::fs::read_to_string(&asset).unwrap() == "a\n", LONG);
    // One that cannot even be started.
    a.write("main.c", "exit\n");
    s.expect("the program crashed: starting ./app: Permission denied", 1);
    a.write("main.c", &forever("two"));
    s.expect("two ", 1);
}

/// The command need not be what is built, and it may be a server that goes on but fails.
#[test]
fn a_server_that_is_started_again_is_asked_for_its_page() {
    let server = "const { page } = require('./page.js');\nrequire('http').createServer((q, a) => {\n  \
                  a.statusCode = page(); a.end();\n}).listen(process.env.PORT);\n";
    let page = |status: u16| format!("exports.page = () => {status};\n");
    let p = Project::new(&[("server.js", server), ("page.js", &page(200))]);
    let mut a = p.agent("First");
    let s = Dev::new(&p, &["merged", "--build", "true", "--", "node", "server.js"]);
    s.expect("started (pid", 1);
    // It has to have worked once, or nobody can have broken it.
    std::thread::sleep(Duration::from_secs(2));
    a.write("page.js", &page(500));
    s.expect("restarted (pid", 1);
    wait_for(|| p.cfork(&["status"]).contains("The app is broken: /: server error"), LONG);
    a.write("page.js", &page(201));
    s.expect("restarted (pid", 2);
    wait_for(|| !p.cfork(&["status"]).contains("broken"), LONG);
}

#[test]
fn last_good_builds_only_what_passes() {
    let p = small(&forever("one"));
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let good =
        ["last-good", "--gate", "! grep -q broken main.c", "--build", "sh cc", "--", "./app"];
    let s = Dev::new(&p, &good);
    s.expect("one ", 1);
    a.write("main.c", "broken\n");
    s.expect("last-good held first", 1);
    b.write("other.c", "x\n");
    s.expect("the program is the same", 1);
    assert_eq!(s.says("the build failed"), 0);
    a.write("main.c", &forever("two"));
    s.expect("two ", 1);
}

#[test]
fn the_end_comes_also_during_a_build() {
    let p = small(&forever("one"));
    let mut cfork = p.command("cfork");
    cfork.env("SLOW", "60");
    let mut s = Dev::start(cfork, SMALL);
    let builds = s.root().join("builds");
    wait_for(|| std::fs::read_to_string(&builds).is_ok_and(|b| b.ends_with('\n')), LONG);
    let pid = std::fs::read_to_string(&builds).unwrap();
    s.stop();
    assert!(!harness::runs(pid));
    assert!(p.cfork(&["dev", "--list"]).is_empty());
}

/// `cargo run` and the like go on with the next version of cfork, also if they have ended.
#[test]
fn a_program_goes_on_when_cfork_is_updated() {
    let p = small("#!/bin/sh\necho done\n");
    let mut a = p.agent("First");
    let program = p.root.parent().unwrap().join("home/bin/cfork-copy");
    let install = || {
        let new = program.with_extension("new");
        // Not in this process: a command started meanwhile would hold the file open for writing.
        let mut copy = Command::new("cp");
        copy.args([env!("CARGO_BIN_EXE_cfork").as_ref(), new.as_os_str()]);
        assert!(copy.status().unwrap().success());
        std::fs::rename(&new, &program).unwrap();
    };
    install();
    let cfork = || p.command(program.to_str().unwrap());
    // Several at once, like the hooks of several sessions: whoever comes first sends the old
    // daemon away, and the others must not be left without an answer.
    let status = || {
        let runs: Vec<_> = (0..4)
            .map(|_| {
                let mut status = cfork();
                status.arg("status").stdout(Stdio::null()).stderr(Stdio::piped());
                status.spawn().unwrap()
            })
            .collect();
        for run in runs {
            let out = run.wait_with_output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    };
    status();
    let s = Dev::start(cfork(), SMALL);
    s.expect("the program has ended", 1);
    install();
    status();
    s.expect("going on with the new cfork", 1);
    a.write("main.c", &forever("two"));
    s.expect("two ", 1);
    let pid = s.out.lock().unwrap().split_whitespace().last().unwrap().to_string();
    install();
    status();
    s.expect("going on with the new cfork", 2);
    assert!(harness::runs(&pid), "it was started again");
    a.write("main.c", &forever("three"));
    s.expect("three ", 1);
    assert!(!harness::runs(&pid));
}
