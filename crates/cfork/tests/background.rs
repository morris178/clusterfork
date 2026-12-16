//! Commands that an agent leaves running. No hook tells when one has ended, so this is about what
//! the processes say, or `lsof` where there is no `/proc`.

mod harness;
use harness::{Project, wait_for, without_proc};
use std::time::Duration;

/// The daemon looks every second.
fn until_noticed() {
    std::thread::sleep(Duration::from_millis(2500));
}

/// Waits until a file has this text, and says who made it so.
fn author(p: &Project, path: &str, text: &str) -> String {
    wait_for(|| p.exists(path) && p.file(path) == text, Duration::from_secs(20));
    // `e7  now  hana  notes.md +1 -0`
    let log = p.cfork(&["log", path]);
    let last = log.lines().next().unwrap().trim().to_string();
    last.split("  ").map(str::trim).filter(|w| !w.is_empty()).nth(2).unwrap_or(&last).into()
}

/// Writes the file once somebody asks for it, as a server or a watcher would, until `end_servers`.
fn writes_on_demand(path: &str, signal: &str) -> String {
    format!(
        "while [ -d ../home ] && [ ! -e ../end ]; do if [ -e ../{signal} ]; then rm ../{signal}; echo made > {path}; fi; sleep 0.1; done"
    )
}

#[test]
fn what_was_killed_gets_no_more_edits() {
    let p = Project::new(&[("notes.md", "one\n"), ("src/a.txt", "a\n")]);
    let (a, b) = (p.agent("Build it"), p.agent("Notes"));
    let mut command = a.background("sleep 600; echo done > notes.md; rustfmt src; cp -r x src");
    until_noticed();
    command.kill();
    until_noticed();
    p.put("notes.md", "one\nby hand\n");
    assert_eq!(author(&p, "notes.md", "one\nby hand\n"), "hana");
    b.bash("echo b > src/a.txt");
    assert_eq!(author(&p, "src/a.txt", "b\n"), "notes");
}

#[test]
fn what_still_runs_keeps_its_edits() {
    let p = Project::new(&[("a", "a\n")]);
    let a = p.agent("Serve it");
    let _command = a.background(&writes_on_demand("made.txt", "go"));
    // Longer than the daemon would trust an old sign of life.
    std::thread::sleep(Duration::from_secs(7));
    std::fs::write(p.root.join("../go"), "").unwrap();
    assert_eq!(author(&p, "made.txt", "made\n"), "serve");
    // A new daemon finds it as well.
    p.cfork(&["stop"]);
    std::fs::remove_file(p.root.join("made.txt")).unwrap();
    std::thread::sleep(Duration::from_secs(6));
    p.cfork(&["status"]);
    until_noticed();
    std::fs::write(p.root.join("../go"), "").unwrap();
    assert_eq!(author(&p, "made.txt", "made\n"), "serve");
}

#[test]
fn the_last_thing_it_writes_is_its_own() {
    let p = Project::new(&[("a", "a\n")]);
    let a = p.agent("Make it");
    let mut command = a.background("sleep 2; echo made > made.txt");
    command.wait();
    assert_eq!(author(&p, "made.txt", "made\n"), "make");
    until_noticed();
    p.put("made.txt", "by hand\n");
    assert_eq!(author(&p, "made.txt", "by hand\n"), "hana");
}

/// It is found by its variables. `lsof` only knows what still writes to the file of the task.
#[test]
fn what_left_the_killed_shell_keeps_its_edits() {
    if without_proc() {
        return;
    }
    let p = Project::new(&[("a", "a\n")]);
    let a = p.agent("Serve it");
    let server = writes_on_demand("made.txt", "go");
    let mut command =
        a.background(&format!("setsid sh -c '{server}; : made.txt' > /dev/null 2>&1 & sleep 600"));
    until_noticed();
    command.kill();
    std::thread::sleep(Duration::from_secs(7));
    std::fs::write(p.root.join("../go"), "").unwrap();
    assert_eq!(author(&p, "made.txt", "made\n"), "serve");
    end_servers(&p);
}

/// It writes to no file of a task, so here, too, only the variables tell.
#[test]
fn what_was_started_with_an_ampersand_counts_while_it_runs() {
    if without_proc() {
        return;
    }
    let p = Project::new(&[("a", "a\n")]);
    let a = p.agent("Serve it");
    let server = writes_on_demand("made.txt", "go");
    a.bash(&format!("sh -c '{server}; : made.txt' > /dev/null 2>&1 &"));
    // What the agent does next is not part of it.
    let mut other = a.background("sleep 600");
    std::thread::sleep(Duration::from_secs(7));
    std::fs::write(p.root.join("../go"), "").unwrap();
    assert_eq!(author(&p, "made.txt", "made\n"), "serve");
    end_servers(&p);
    until_noticed();
    p.put("made.txt", "by hand\n");
    assert_eq!(author(&p, "made.txt", "by hand\n"), "hana");
    other.kill();
}

#[test]
fn what_ended_while_nobody_looked_is_unattributed() {
    let p = Project::new(&[("a", "a\n")]);
    let a = p.agent("Make it");
    let mut command = a.background("sleep 600; cp a made.txt");
    until_noticed();
    p.cfork(&["stop"]);
    p.put("made.txt", "whose\n");
    command.kill();
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(author(&p, "made.txt", "whose\n"), "unattributed");
    until_noticed();
    p.put("made.txt", "by hand\n");
    assert_eq!(author(&p, "made.txt", "by hand\n"), "hana");
}

/// The daemon took a last look after it had said that it was gone. On a busy machine that was after
/// the next change.
#[test]
fn what_comes_after_the_stop_is_left_to_the_next_daemon() {
    let p = Project::new(&[("a", "a\n")]);
    let a = p.agent("Make it");
    let _command = a.background("sleep 600; cp a made.txt");
    let busy = std::sync::atomic::AtomicBool::new(true);
    let many = 4 * std::thread::available_parallelism().map_or(2, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..many {
            s.spawn(|| {
                while busy.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        let found = (0..12).find(|n| {
            let text = format!("after stop {n}\n");
            p.cfork(&["status"]);
            p.cfork(&["stop"]);
            p.put("made.txt", &text);
            std::thread::sleep(Duration::from_millis(300));
            p.log_text().contains(&text)
        });
        busy.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(found, None);
    });
}

/// The file could be read only once the first command was forgotten, and so it was the other's.
#[test]
fn what_is_still_open_at_the_end_of_a_command_may_be_its_own() {
    use std::io::Write;
    let p = Project::new(&[("notes.txt", "one\n"), ("make.sh", "sleep 0.1\n")]);
    let (a, b) = (p.agent("first"), p.agent("second"));
    let (x, y) = (a.start("sh make.sh things"), b.start("sh make.sh more"));
    let mut file = std::fs::File::options().append(true).open(p.root.join("notes.txt")).unwrap();
    file.write_all(b"two\n").unwrap();
    a.finish(x);
    drop(file);
    // What another test starts at this moment has the file open too until it is a program.
    let logged = |n: usize| {
        wait_for(|| p.cfork(&["log"]).matches("notes.txt").count() == n, Duration::from_secs(20));
        p.cfork(&["log"])
    };
    let log = logged(1);
    assert!(log.contains("unattributed  notes.txt"), "{log}");
    // From then on the first one has nothing to do with it.
    p.put("notes.txt", "one\ntwo\nthree\n");
    let log = logged(2);
    assert!(log.contains("second  notes.txt"), "{log}");
    b.finish(y);
}

/// Ends the servers of a test, which are in nobody's process group any more.
fn end_servers(p: &Project) {
    std::fs::write(p.root.join("../end"), "").unwrap();
}
