//! What compilers leave is used again, by the right view and for the right files.
mod harness;

use harness::{Project, wait_for};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(60);

/// "Compiles" by copying, and says so in a log beside it. Like the real thing it goes by the
/// times of files.
const MAKEFILE: &str = "all: app\nmain.o: main.c\n\tcp main.c main.o; echo main >> log\n\
                        util.o: util.c\n\tcp util.c util.o; echo util >> log\n\
                        app: main.o util.o\n\tcat main.o util.o > app\n";

fn small() -> Project {
    Project::new(&[
        ("Makefile", MAKEFILE),
        ("main.c", "main\n"),
        ("util.c", "util\n"),
        (".gitignore", "*.o\napp\nlog\ntarget\n"),
    ])
}

fn builds(p: &Project) -> PathBuf {
    let projects = std::fs::read_dir(p.root.with_file_name("home/cache/cfork")).unwrap();
    projects.flatten().next().unwrap().path().join(".builds")
}

const BUILD: &str = "make -s && cat app && echo built $(cat log) && rm log || true";

#[test]
fn a_build_serves_all_views_and_is_never_taken_for_another() {
    let p = small();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let check = |args: &[&str]| p.cfork(&[&["check"], args, &["--", BUILD]].concat());
    assert_eq!(check(&[]), "main\nutil\nbuilt main util\n");
    a.write("main.c", "main by first\n");
    b.write("util.c", "util by second\n");
    // Each time the files of this view, and compiled only what differs from the one before.
    assert_eq!(check(&["first"]), "main by first\nutil\nbuilt main\n");
    assert_eq!(check(&["second"]), "main\nutil by second\nbuilt main util\n");
    assert_eq!(check(&["merged"]), "main by first\nutil by second\nbuilt main\n");
    assert!(check(&["merged"]).ends_with("built\n"), "nothing to do");
    // What is to be committed is the same once more.
    p.cfork(&["land", "first", "--test", "make -s && grep first app && rm log"]);
    p.cfork(&["land", "second", "--test", "make -s && grep first app && grep second app"]);
    assert_eq!(std::fs::read_dir(builds(&p)).unwrap().flatten().count(), 2, "run-1 and the lock");
}

#[test]
fn two_views_at_once_do_not_meet() {
    let p = small();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("main.c", "main by first\n");
    b.write("util.c", "util by second\n");
    let (started, go) = (p.root.with_file_name("started"), p.root.with_file_name("go"));
    let wait = format!(
        "touch {}; until test -e {}; do sleep 0.05; done; make -s; cat app",
        started.display(),
        go.display()
    );
    let first = a.start(&format!("cfork check first -- '{wait}'"));
    wait_for(|| started.exists(), LONG);
    assert_eq!(p.cfork(&["check", "second", "--", "make -s && cat app"]), "main\nutil by second\n");
    std::fs::write(go, "").unwrap();
    let said = a.finish(first);
    assert!(said.contains("main by first\nutil\n"), "{said}");
    assert!(builds(&p).join("run-2").exists());
    // Alone again, a view gets the one it had.
    let same = p.cfork(&["check", "second", "--", "pwd"]);
    assert!(same.trim_end().ends_with("run-2/app"), "{same}");
}

#[test]
fn what_is_kept_has_a_limit_and_can_be_cleared() {
    let p = small();
    let fill = "head -c 3000000 /dev/urandom > big.o; make -s; ls";
    p.cfork(&["check", "--", fill]);
    let said = p.cfork(&["doctor"]);
    assert!(said.contains("1 kept build, 3 MB of at most 20.0 GB"), "{said}");
    assert!(said.contains("`cfork clean` clears it"), "{said}");
    // Those of an earlier cfork, which nobody uses again.
    let old = builds(&p).with_file_name("check-merged");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.with_file_name("check-merged.index"), "").unwrap();
    // Only named like one.
    let other = builds(&p).with_file_name("check-in");
    std::fs::create_dir(&other).unwrap();
    p.git(&["config", "cfork.cache", "2m"]);
    let out = p.command("cfork").args(["check", "--", "ls"]).output().unwrap();
    let (said, files) =
        (String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(said.contains("starts from zero") && said.contains("cfork.cache 40g"), "{said}");
    assert_eq!(files, "Makefile\nmain.c\nutil.c\n");
    assert!(!old.exists() && other.exists());
    p.git(&["config", "cfork.cache", "lots"]);
    let said = p.fails(&["check", "--", "ls"]);
    assert!(said.contains("cfork.cache has to be a size"), "{said}");
    p.git(&["config", "--unset", "cfork.cache"]);

    p.cfork(&["check", "--", fill]);
    // Nobody's running build is cleared.
    let said = p.cfork(&["check", "--", "cfork clean; ls big.o"]);
    assert!(said.contains("in use was left alone") && said.ends_with("big.o\n"), "{said}");
    let said = p.cfork(&["clean"]);
    assert_eq!(said, "cleared 3 MB\n");
    assert_eq!(p.cfork(&["check", "--", "ls"]), "Makefile\nmain.c\nutil.c\n");
}

#[test]
fn the_persons_target_directory_stays_theirs() {
    let p = small();
    let mut check = p.command("cfork");
    check.env("CARGO_TARGET_DIR", p.root.join("target"));
    let out = check.args(["check", "--", "echo $CARGO_TARGET_DIR"]).output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(said.trim_end().ends_with("/.builds/run-1/app/target"), "{said}");
    assert_eq!(p.cfork(&["check", "--", "echo [$CARGO_TARGET_DIR]"]), "[]\n");
}

// ---- last-good ----

/// A last-good server that goes on until its file `quit` is there.
struct Good {
    child: Child,
    root: PathBuf,
    said: PathBuf,
}

impl Good {
    fn start(p: &Project, args: &[&str]) -> Good {
        let said = tempfile::Builder::new()
            .tempfile_in(p.root.parent().unwrap())
            .unwrap()
            .keep()
            .unwrap()
            .1;
        let mut command = p.command("cfork");
        command.args(["dev", "last-good"]).args(args).args(["--", "sh", "-c"]);
        command.arg("echo \"$PWD\"; until test -f quit; do sleep .02; done");
        // The real one's, as the home directory here is empty.
        let rustup = std::env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| {
            let home = std::env::var_os("HOME")?;
            Some(PathBuf::from(home).join(".rustup")).filter(|r| r.exists())
        });
        command.envs(rustup.map(|r| ("RUSTUP_HOME", r)));
        command.envs(std::env::var_os("RUSTUP_TOOLCHAIN").map(|t| ("RUSTUP_TOOLCHAIN", t)));
        command.stdout(Stdio::piped()).stderr(std::fs::File::create(&said).unwrap());
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let root = PathBuf::from(line.trim_end());
        assert!(root.is_dir(), "{}", std::fs::read_to_string(&said).unwrap());
        Good { child, root, said }
    }

    fn said(&self) -> String {
        std::fs::read_to_string(&self.said).unwrap()
    }

    fn expect(&self, path: &str, part: &str) {
        let has = || std::fs::read_to_string(self.root.join(path)).is_ok_and(|s| s.contains(part));
        wait_for(has, LONG);
    }
}

impl Drop for Good {
    fn drop(&mut self) {
        let _ = std::fs::write(self.root.join("quit"), "");
        let _ = self.child.wait();
    }
}

fn there(program: &str) -> bool {
    Command::new(program).arg("--version").output().is_ok()
        || Command::new(program).arg("version").output().is_ok()
}

/// One agent breaks the build and another one's work goes in. The first hears of it, with the
/// place, and goes in after the repair.
fn one_breaks_it(p: &Project, good: &Good, file: &str, old: &str, bad: &str, sign: &str) {
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read(file);
    // It is told once, with whatever it does next when that is known.
    let mut told = a.edit(file, old, bad);
    let place = format!("{file}:");
    wait_for(|| good.said().contains("held first"), LONG);
    b.write("notes.txt", "fine");
    good.expect("notes.txt", "fine");
    assert!(!std::fs::read_to_string(good.root.join(file)).unwrap().contains(bad));
    told += &a.read("notes.txt");
    assert!(told.contains("last-good held first") && told.contains(&place), "{told}");
    assert!(told.contains(sign) && !told.contains("candidate"), "{told}");
    assert!(!told.contains("held first: #") && !told.contains("For more information"), "{told}");
    assert!(!told.contains("held first: 01") && !told.contains("exit status:"), "{told}");
    assert!(!b.read("notes.txt").contains("held"));
    // Tried again with the other one's change, but said once.
    assert_eq!(good.said().matches("held first").count(), 1, "{}", good.said());
    let mut told = a.edit(file, bad, &format!("{old} "));
    good.expect(file, &format!("{old} "));
    told.push_str(&a.read("notes.txt"));
    assert!(told.contains("last-good has your work again"), "{told}");
}

#[test]
fn last_good_compiles_rust_once_and_then_only_changes() {
    let p = Project::new(&[
        ("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("Cargo.lock", "version = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n"),
        ("src/main.rs", "fn old() {}\nfn main() {\n    println!(\"{}\", 1);\n}\n"),
        (".gitignore", "target\n"),
    ]);
    let good = Good::start(&p, &[]);
    assert!(good.said().contains("`cargo check` here for the first time"), "{}", good.said());
    // Warnings come before the error.
    one_breaks_it(
        &p,
        &good,
        "src/main.rs",
        "println!(\"{}\", 1)",
        "let x: u8 = \"\"",
        "error[E0308]",
    );
    drop(good);
    let target = builds(&p).join("gate-1/candidate/target");
    assert!(target.exists());
    let again = Good::start(&p, &[]);
    assert!(!again.said().contains("for the first time"), "{}", again.said());
    again.expect("src/main.rs", "println!(\"{}\", 1) ");
}

#[test]
fn last_good_runs_make_for_c() {
    let makefile = "app: main.c util.h\n\t$(CC) -o app main.c\n";
    let main = "#include \"util.h\"\nint main(void) { return util(1); }\n";
    let p = Project::new(&[
        ("Makefile", makefile),
        ("main.c", main),
        ("util.h", "static int util(int n) { return n; }\n"),
        (".gitignore", "app\n"),
    ]);
    // An object of the person's own does not count as built from what is checked.
    p.put("app", "");
    let good = Good::start(&p, &[]);
    one_breaks_it(&p, &good, "main.c", "util(1)", "utile(1)", "error");
}

#[test]
fn last_good_runs_cmake_and_go_where_they_are() {
    if there("cmake") {
        let p = Project::new(&[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.10)\nproject(app CXX)\nfile(GLOB all src/*.cpp)\n\
                 add_executable(app ${all})\n",
            ),
            ("src/main.cpp", "int util(int);\nint main() { return util(1); }\n"),
            ("src/util.cpp", "int util(int n) { return n; }\n"),
        ]);
        let good = Good::start(&p, &[]);
        one_breaks_it(&p, &good, "src/main.cpp", "util(1)", "utile(1)", "error");
        // Found by its place, so CMake has to look again.
        let mut c = p.agent("Third");
        c.write("src/more.cpp", "int util(int n) { return 2; }\n");
        wait_for(|| good.said().contains("held third"), LONG);
    }
    if there("go") {
        let p = Project::new(&[
            ("go.mod", "module example.com/app\n\ngo 1.21\n"),
            ("main.go", "package main\n\nfunc main() {\n\tprintln(1)\n}\n"),
        ]);
        let good = Good::start(&p, &[]);
        one_breaks_it(&p, &good, "main.go", "println(1)", "printline(1)", "undefined: printline");
        assert!(!good.root.join("app").exists());
    }
}

#[test]
fn a_check_that_cannot_work_is_left_out_and_said() {
    // Nothing of this compiles, with or without agents.
    let p = Project::new(&[
        ("package.json", "{}"),
        ("native/CMakeLists.txt", "this is no CMake\n"),
        ("native/a.c", "int a;\n"),
        ("tool/main.zig", "\n"),
    ]);
    let mut a = p.agent("First");
    a.write("native/a.c", "int b;\n");
    let good = Good::start(&p, &[]);
    let said = good.said();
    assert!(said.contains("goes on without compiling the Cmake project in native"), "{said}");
    assert!(said.contains("no check of its own for the Zig here"), "{said}");
    good.expect("native/a.c", "int b");
    a.write("native/a.c", "int c;\n");
    good.expect("native/a.c", "int c");
}

#[test]
fn the_first_run_of_a_slow_check_is_nobodys_fault() {
    let p = Project::new(&[
        ("Makefile", MAKEFILE),
        ("main.c", "main\n"),
        ("util.c", "util\n"),
        (".gitignore", "*.o\napp\nlog\nwarm\n"),
    ]);
    let gate = "if test -e warm; then grep -q slow main.c && sleep 30; make -s; \
                else sleep 2; make -s && touch warm; fi";
    let good = Good::start(&p, &["--gate", gate, "--timeout", "1"]);
    let mut a = p.agent("First");
    a.write("main.c", "quick\n");
    good.expect("main.c", "quick");
    a.write("main.c", "slow\n");
    wait_for(|| good.said().contains("held first: timed out after 1s"), LONG);
}
