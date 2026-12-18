//! Setting a project up for agents, and undoing exactly that.

use crate::codex_config;
use crate::relay::{self, cfork};
use crate::repo::Repo;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const START: &str = "<!-- clusterfork:start -->";
const END: &str = "<!-- clusterfork:end -->";

/// From section 9 of the spec.
const INSTRUCTIONS: &str = concat!(
    "\
You share this worktree with other agents. Clusterfork tells you when their changes affect your work, so don't re-read files just to check.
- If something breaks that you didn't touch, run `",
    cfork!(),
    " why <file:line>` before fixing it. Someone may be halfway through a change. `",
    cfork!(),
    " check --mine -- <command>` builds or tests your work without what they have not finished.
- If you change something others use, tell them with `",
    cfork!(),
    " tell`.
- If you get a clash note, fix it before moving on.
- Format only files you changed. A formatter over the whole project rewrites other agents' work."
);

const EDITORS: &str = "Read|Edit|Write|MultiEdit|NotebookEdit|Bash|mcp__.*";
/// Event and matcher.
const HOOKS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some("Read|Grep|Glob|Edit|Write|MultiEdit|NotebookEdit|Bash|mcp__.*")),
    ("PostToolUse", Some(EDITORS)),
    ("PostToolUseFailure", Some(EDITORS)),
    ("PostToolBatch", None),
    ("Stop", None),
    ("SubagentStop", None),
    ("SessionEnd", None),
];
/// The same for Codex. It has no event for a group of calls, and none for a call that failed.
const CODEX_HOOKS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some("^(Bash|apply_patch|mcp__.*)$")),
    ("PostToolUse", Some("^(Bash|apply_patch|mcp__.*)$")),
    ("Stop", None),
    ("SubagentStop", None),
    ("SessionEnd", None),
];
/// Commands an agent may run without asking.
const ALLOWED: &[&str] = if relay::ON {
    &["status", "why", "tell", "log", "diff", "yield", "give", "edit", "write", "rm", "mv"]
} else {
    &["status", "why", "tell", "log", "diff", "yield", "give"]
};

/// A file as it was before and as we left it. If it is still as we left it, removal restores it
/// to the byte; otherwise only our parts are taken out.
#[derive(Serialize, Deserialize)]
struct Touched {
    path: PathBuf,
    before: Option<String>,
    after: String,
}

/// Files that hold the path of cfork on this computer and stay out of Git.
pub const OWN: &[&str] = if relay::ON {
    &[
        ".claude/settings.local.json",
        ".codex/hooks.json",
        codex_config::FILE,
        ".codex/rules/clusterfork.rules",
        // There each project gets one, so that agents have tools to ask with.
        ".mcp.json",
    ]
} else {
    &[".claude/settings.local.json", ".codex/hooks.json", ".codex/rules/clusterfork.rules"]
};

pub struct Options {
    pub codex: bool,
    pub t3: bool,
    pub mcp: bool,
    pub instructions: bool,
}

/// Codex runs nothing from a project that nobody has looked at.
pub const CODEX_START: &str = if relay::ON {
    "Start Codex with `cfork-relay codex`. For plain `codex` or T3 Code run `cfork-relay trust` \
     once. Codex needs a trusted folder and Bash. Restart existing sessions. A missed hook can \
     still let a built-in patch through."
} else {
    "\
Start Codex with `cfork codex`, and everything behind that goes to Codex: `cfork codex exec \"…\"`, \
`cfork codex resume --last`. Codex runs a project's hooks only after a review, and this answers it \
for Clusterfork's own hooks, for that run. For plain `codex` and T3 Code, run `cfork trust` once. Without either, Codex agents get no notes \
and their edits count as yours."
};

/// Whether somebody here works with Codex.
pub fn codex_in_use(repo: &Repo) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    repo.root.join(".codex").is_dir()
        || std::env::split_paths(&path).any(|d| d.join("codex").is_file())
}

fn codex_rules() -> String {
    let names: Vec<String> = ALLOWED.iter().map(|c| format!("\"{c}\"")).collect();
    let commands = names.join(", ");
    let mut rules = format!(
        "# From `{} init`: what agents may run without asking. It has to be outside the sandbox,\n\
         # which would keep these commands from Clusterfork's daemon.\n\
         prefix_rule(pattern = [\"cfork\", [{commands}]], decision = \"allow\")\n",
        relay::CFORK
    );
    if relay::ON {
        rules.push_str(&format!(
            "prefix_rule(pattern = [\"cfork-relay\", [{commands}]], decision = \"allow\")\n"
        ));
    }
    rules
}

/// Adds our hooks after those that are there.
fn add_hooks(all: &mut Value, hooks: &[(&str, Option<&str>)], handler: impl Fn(&str) -> Value) {
    for (event, matcher) in hooks {
        let mut entry = json!({ "hooks": [handler(event)] });
        if let Some(m) = matcher {
            entry["matcher"] = (*m).into();
        }
        let list = &mut all["hooks"][event];
        if !list.is_array() {
            *list = json!([]);
        }
        list.as_array_mut().expect("made one").push(entry);
    }
}

/// Where this cfork is.
fn this_cfork() -> Result<String> {
    let me = std::env::current_exe()?;
    Ok(me.to_str().context("the path of cfork is not UTF-8")?.into())
}

/// The same, as a hook calls it.
fn quoted_path() -> Result<String> {
    let me = this_cfork()?;
    Ok(if me.contains([' ', '\'', '"', '$']) {
        format!("'{}'", me.replace('\'', "'\\''"))
    } else {
        me
    })
}

fn add_codex_hooks(all: &mut Value, quoted: &str) {
    add_hooks(all, CODEX_HOOKS, |event| {
        // Codex gives the end of a session no more than 3 seconds.
        let time = if event == "SessionEnd" { 3 } else { 30 };
        let command = format!("{quoted} hook codex");
        let mut hook = json!({ "type": "command", "command": command, "timeout": time });
        if matches!(event, "UserPromptSubmit" | "PostToolUse") {
            // Longer notes than 2500 tokens would go to a file. Ours are cut already.
            hook["additionalContextLimit"] = 8000.into();
        }
        hook
    });
}

/// What `.codex/hooks.json` has from us and nobody else.
pub fn codex_hooks() -> Result<Value> {
    let mut all = json!({});
    add_codex_hooks(&mut all, &quoted_path()?);
    Ok(all)
}

fn record(repo: &Repo) -> PathBuf {
    repo.state().join("installed.json")
}

fn instructions(codex: bool, shared: bool) -> String {
    let tool = relay::CFORK;
    let mut text = format!(
        "{INSTRUCTIONS}\n\
         - Review your changes and feedback from other agents. While editing, use `{tool} check --mine --quick -- <command>` for focused checks. Run any tests you add or change before landing. Lint new or substantially rewritten test files if the project has a linter. Fix failures and rerun only the affected files. For JS/TS, `{tool} check --mine --affected` can suggest test files."
    );
    if shared {
        text.push_str(&format!(
            "\n- When asked to commit, run `{tool} land --shared <branch> -m \"…\"` in the foreground with a 10-minute tool timeout. It runs the full validator on the proposed commit, including prerequisites, and commits only on success. Keep `--shared` on retries and with `--after`. Skip a separate merged check or full test run before landing.\n\
             - To validate without committing, use `{tool} check --shared --brief`. If this checkout has no local `cfork.sharedCheck`, run the project's checks on merged with `{tool} check merged -- <command>` and omit `--shared` when landing."
        ));
    } else {
        text.push_str(&format!(
            "\n- Before finishing, run the project's checks on merged with `{tool} check merged -- <command>`. When asked to commit, use `{tool} land <branch> -m \"…\"`. If `cfork.test` is configured, landing runs it on the proposed commit. Skip a separate run of the same command before landing."
        ));
    }
    text.push_str(&format!(
        "\n- If a landing test fails, fix the failure and retry with the same options and message. For another agent's lines, use `{tool} why <file:line>` and tell the owner. If their work must land first, add `--after <their branch>`.\n\
         - Run the landing command directly without a pipe. If your tool moves it to the background, wait for the completion notice. If Clusterfork says the landing is queued, report that and end your turn. It proceeds automatically. Don't sleep, poll or start another check."
    ));
    if relay::ON {
        text.push_str("\n- ");
        text.push_str(if codex { relay::CODEX_HOW } else { relay::ONLY_BY_ASKING });
    }
    text
}

/// Offer local choices, without changing how a project's tests run. Even a
/// repeatable command might use a single database or listen on a fixed port.
fn suggest_checks(repo: &Repo, shared: bool, said: &mut Vec<String>) {
    let unset = |key: &str| repo.text(&["config", "--get", key]).is_err();
    if !shared {
        said.push(format!(
            "For a repeatable full check, set `git config --local cfork.sharedCheck '<command>'` and rerun `{} init`.",
            relay::CFORK
        ));
    }
    let Ok(slots) = crate::check_queue::budget(repo) else {
        return;
    };
    if slots != Some(1) {
        if shared && unset("cfork.sharedOverlap") {
            said.push("If the shared validator can run twice in parallel, try `git config --local cfork.sharedOverlap true` for checks and shared landing tests.".into());
        }
        if unset("cfork.mergeTrain") && (shared || !unset("cfork.test")) {
            said.push("For other landing tests safe to repeat and run in parallel, try `git config --local cfork.mergeTrain true`.".into());
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(jobs) = slots
        && unset("cfork.checkTmpdir")
        && room_for_tests(repo, jobs)
    {
        said.push("If temporary test data fits in shared memory, try `git config --local cfork.checkTmpdir /dev/shm`. Check peak use across concurrent jobs first.".into());
    }
}

#[cfg(target_os = "linux")]
fn room_for_tests(repo: &Repo, jobs: usize) -> bool {
    use rustix::fs::{Access, StatVfsMountFlags, access, statvfs};

    // One GiB free per slot is a floor for a suggestion, not a reservation.
    let Ok(dir) = fs::canonicalize("/dev/shm") else { return false };
    dir.is_dir()
        && !dir.starts_with(&repo.root)
        && !dir.starts_with(&repo.git)
        && access(&dir, Access::WRITE_OK | Access::EXEC_OK).is_ok()
        && statvfs(&dir).is_ok_and(|s| {
            !s.f_flag.intersects(StatVfsMountFlags::RDONLY | StatVfsMountFlags::NOEXEC)
                && s.f_bavail.saturating_mul(s.f_frsize) / (1 << 30) >= jobs as u64
        })
}

/// Check before taking down an existing installation, or starting a new daemon.
#[cfg(feature = "relay")]
pub fn check_codex_config(repo: &Repo) -> Result<()> {
    codex_config::check_existing(repo)?;
    let path = repo.root.join(codex_config::FILE);
    let mut text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).context(codex_config::FILE),
    };
    if let Ok(bytes) = fs::read(record(repo)) {
        let touched: Vec<Touched> = serde_json::from_slice(&bytes)?;
        if let Some(t) = touched.iter().find(|t| t.path == path) {
            text = if text == t.after {
                t.before.clone().unwrap_or_default()
            } else {
                take_out(&text, t)?
            };
        }
    }
    codex_config::add(repo, &text)?;
    Ok(())
}

pub fn install(repo: &Repo, options: &Options) -> Result<Vec<String>> {
    #[cfg(feature = "relay")]
    if options.codex {
        crate::confine::prepare_codex(repo)?;
    }
    let mut touched: Vec<Touched> = Vec::new();
    let mut said = Vec::new();
    if record(repo).exists() {
        uninstall(repo)?;
    }
    let root = &repo.root;
    let quoted = quoted_path()?;

    // First, so that nobody takes these files for somebody's work.
    let ours = OWN.iter().filter(|f| options.codex || !f.starts_with(".codex"));
    let ours: String = ours
        .filter(|f| repo.run(&["check-ignore", "-q", f]).is_err())
        .map(|f| format!("/{f}\n"))
        .collect();
    if !ours.is_empty() {
        let common = fs::read_to_string(repo.git.join("commondir"));
        let common = common.map_or(repo.git.clone(), |to| repo.git.join(to.trim()));
        change(&mut touched, &common.join("info/exclude"), |old| {
            let gap = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
            Ok(format!("{old}{gap}{ours}"))
        })?;
    }

    let settings = root.join(".claude/settings.local.json");
    change(&mut touched, &settings, |old| {
        let mut all = parse(old, &settings)?;
        add_hooks(
            &mut all,
            HOOKS,
            |_| json!({ "type": "command", "command": format!("{quoted} hook"), "timeout": 30 }),
        );
        let allow = &mut all["permissions"]["allow"];
        if !allow.is_array() {
            *allow = json!([]);
        }
        let allow = allow.as_array_mut().expect("made one");
        // In the relay build agents can call it either way, see `relay::NAMES`.
        let names: &[&str] = if relay::ON { &relay::NAMES } else { &[relay::CFORK] };
        let rules = |n| ALLOWED.iter().map(move |c| format!("Bash({n} {c}:*)"));
        let rules = names.iter().flat_map(rules);
        let rules = rules.chain(options.mcp.then(|| "mcp__cfork".into()));
        for rule in rules {
            if !allow.iter().any(|a| *a == rule) {
                allow.push(rule.into());
            }
        }
        if options.mcp {
            let list = &mut all["enabledMcpjsonServers"];
            if !list.is_array() {
                *list = json!([]);
            }
            list.as_array_mut().expect("made one").push("cfork".into());
        }
        Ok(pretty(&all))
    })?;
    said.push("hooks for Claude Code in .claude/settings.local.json".into());

    if options.codex {
        let path = root.join(".codex/hooks.json");
        change(&mut touched, &path, |old| {
            let mut all = parse(old, &path)?;
            add_codex_hooks(&mut all, &quoted);
            Ok(pretty(&all))
        })?;
        change(&mut touched, &root.join(".codex/rules/clusterfork.rules"), |old| {
            let rules = codex_rules();
            if !relay::ON || old.is_empty() {
                return Ok(rules);
            }
            let gap = if old.ends_with('\n') { "" } else { "\n" };
            Ok(format!("{old}{gap}{rules}"))
        })?;
        #[cfg(feature = "relay")]
        {
            change(&mut touched, &codex_config::script(repo), |_| codex_config::lock(repo))?;
            change(&mut touched, &root.join(codex_config::FILE), |old| {
                codex_config::add(repo, old)
            })?;
            said.push("Bash lock and MCP server for Codex in .codex/config.toml".into());
            if repo.run(&["ls-files", "--error-unmatch", codex_config::FILE]).is_ok() {
                said.push(
                    "note: .codex/config.toml is tracked. Keep the local paths out of commits."
                        .into(),
                );
            }
        }
        said.push("hooks and rules for Codex in .codex".into());
        if repo.run(&["ls-files", "--error-unmatch", ".codex/hooks.json"]).is_ok() {
            said.push(format!(
                "note: .codex/hooks.json is in Git. What was added is for this computer only. \
                 `{} land` leaves it out; don't commit it yourself either.",
                relay::CFORK
            ));
        }
    }

    if options.mcp {
        let path = root.join(".mcp.json");
        change(&mut touched, &path, |old| {
            let mut all = parse(old, &path)?;
            all["mcpServers"]["cfork"] = json!({ "command": this_cfork()?, "args": ["mcp"] });
            Ok(pretty(&all))
        })?;
        said.push("MCP server in .mcp.json".into());
    }

    if options.instructions {
        let shared = crate::check_queue::command(repo).is_some();
        for name in instruction_files(root, options.codex) {
            change(&mut touched, &root.join(&name), |old| {
                if old.split_once(START).is_some_and(|(_, rest)| rest.contains(END)) {
                    return Ok(old.to_owned());
                }
                let gap = match old {
                    "" => "",
                    o if o.ends_with("\n\n") => "",
                    o if o.ends_with('\n') => "\n",
                    _ => "\n\n",
                };
                Ok(format!(
                    "{old}{gap}{START}\n{}\n{END}\n",
                    instructions(options.codex && name == "AGENTS.md", shared)
                ))
            })?;
            said.push(format!("instructions for agents in {name}"));
        }
        suggest_checks(repo, shared, &mut said);
    }

    if options.t3 {
        let path = root.join("t3.json");
        change(&mut touched, &path, |old| {
            let mut all = parse(old, &path)?;
            if all.as_object().is_some_and(|o| o.is_empty()) {
                all["$schema"] = "https://t3.codes/schema/t3.json".into();
            }
            all["defaultThreadEnvMode"] = "local".into();
            Ok(pretty(&all))
        })?;
        said.push("T3 Code threads in the project folder, in t3.json".into());
    }
    fs::write(record(repo), serde_json::to_vec_pretty(&touched)?)?;
    Ok(said)
}

/// CLAUDE.md for Claude Code and AGENTS.md for Codex, and whichever else exists, but each text
/// once: neither of them reads the other's file by itself.
fn instruction_files(root: &Path, codex: bool) -> Vec<String> {
    let names = ["CLAUDE.md", "AGENTS.md"];
    let there: Vec<&str> = names.into_iter().filter(|n| root.join(n).is_file()).collect();
    let claude = fs::read_to_string(root.join("CLAUDE.md")).unwrap_or_default();
    let linked = fs::canonicalize(root.join("CLAUDE.md")).ok()
        == fs::canonicalize(root.join("AGENTS.md")).ok();
    match there[..] {
        [] | ["CLAUDE.md"] if codex => vec!["CLAUDE.md".into(), "AGENTS.md".into()],
        [] => vec!["CLAUDE.md".into()],
        // Claude Code does not read AGENTS.md by itself.
        ["AGENTS.md"] => vec!["AGENTS.md".into(), "CLAUDE.md".into()],
        [_, _] if linked || claude.contains("@AGENTS.md") => vec!["AGENTS.md".into()],
        _ => there.into_iter().map(String::from).collect(),
    }
}

fn change(
    all: &mut Vec<Touched>,
    path: &Path,
    make: impl FnOnce(&str) -> Result<String>,
) -> Result<()> {
    let before = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let after = make(before.as_deref().unwrap_or_default())?;
    // An existing block belongs to the project. Don't claim it on
    // uninstall, even if somebody changes the surrounding text later.
    if before.as_deref() == Some(after.as_str()) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, &after).with_context(|| path.display().to_string())?;
    all.push(Touched { path: path.into(), before, after });
    Ok(())
}

fn parse(text: &str, path: &Path) -> Result<Value> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(text)
        .with_context(|| format!("{} is not plain JSON; left alone", path.display()))
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("plain JSON") + "\n"
}

pub fn uninstall(repo: &Repo) -> Result<Vec<String>> {
    let mut said = Vec::new();
    let Ok(text) = fs::read(record(repo)) else { return Ok(said) };
    let touched: Vec<Touched> = serde_json::from_slice(&text)?;
    for t in touched.iter().rev() {
        let Ok(now) = fs::read_to_string(&t.path) else { continue };
        let rest = if now == t.after {
            t.before.clone()
        } else {
            let cut = take_out(&now, t)?;
            Some(cut).filter(|c| t.before.is_some() || !matches!(c.trim(), "" | "{}"))
        };
        match rest {
            Some(text) => fs::write(&t.path, text)?,
            None => {
                fs::remove_file(&t.path)?;
                // `.claude` and `.codex`, if they were ours alone.
                let above = t.path.ancestors().skip(1).take_while(|d| *d != repo.root);
                for dir in above.filter(|d| d.starts_with(&repo.root)) {
                    if fs::remove_dir(dir).is_err() {
                        break;
                    }
                }
            }
        }
        let name = t.path.strip_prefix(&repo.root).unwrap_or(&t.path);
        said.push(format!("{} restored", name.display()));
    }
    fs::remove_file(record(repo))?;
    Ok(said)
}

/// Removes our parts from a file somebody has edited since.
fn take_out(now: &str, t: &Touched) -> Result<String> {
    let name = t.path.file_name().unwrap_or_default().to_string_lossy().to_string();
    if name == "exclude" {
        let before = t.before.as_deref().unwrap_or_default();
        // Use the recorded additions even if the other build installed them.
        let added = t.after.strip_prefix(before).unwrap_or_default();
        let ours = added.split_inclusive('\n').filter(|line| line.starts_with('/'));
        return Ok(ours.fold(now.into(), |text, l| text.replacen(l, "", 1)));
    }
    if t.path.ends_with(codex_config::FILE) {
        return codex_config::remove(now, t.before.as_deref().unwrap_or_default(), &t.after);
    }
    if name.ends_with(".rules") {
        let ours =
            t.after.strip_prefix(t.before.as_deref().unwrap_or_default()).unwrap_or(&t.after);
        return Ok(now.replacen(ours, "", 1));
    }
    if !name.ends_with(".json") {
        let Some((head, tail)) = now.split_once(START) else { return Ok(now.into()) };
        let tail = tail.split_once(END).map_or("", |t| t.1);
        let head = if head.ends_with("\n\n") { &head[..head.len() - 1] } else { head };
        return Ok(format!("{head}{}", tail.strip_prefix('\n').unwrap_or(tail)));
    }
    let mut all: Value = serde_json::from_str(now).with_context(|| t.path.display().to_string())?;
    let before: Value =
        t.before.as_deref().and_then(|b| serde_json::from_str(b).ok()).unwrap_or(json!({}));
    if let Some(hooks) = all["hooks"].as_object_mut() {
        for list in hooks.values_mut().filter_map(Value::as_array_mut) {
            list.retain(|e| {
                !e["hooks"].as_array().is_some_and(|h| {
                    h.iter().any(|h| {
                        let command = h["command"].as_str();
                        command
                            .is_some_and(|c| relay::is_hook(c.strip_suffix(" codex").unwrap_or(c)))
                    })
                })
            });
        }
        hooks.retain(|_, l| l.as_array().is_none_or(|l| !l.is_empty()));
    }
    for (a, b) in [("permissions", "allow"), ("enabledMcpjsonServers", "")] {
        let old = if b.is_empty() { &before[a] } else { &before[a][b] };
        let old = old.as_array().cloned().unwrap_or_default();
        let list =
            if b.is_empty() { all.get_mut(a) } else { all.get_mut(a).and_then(|v| v.get_mut(b)) };
        if let Some(list) = list.and_then(Value::as_array_mut) {
            list.retain(|r| {
                let ours = r.as_str().is_some_and(|r| {
                    let rule = |n: &&str| r.starts_with(&format!("Bash({n} "));
                    relay::NAMES.iter().any(rule) || r == "mcp__cfork" || r == "cfork"
                });
                !ours || old.contains(r)
            });
        }
    }
    if before["mcpServers"]["cfork"].is_null()
        && let Some(servers) = all["mcpServers"].as_object_mut()
    {
        servers.shift_remove("cfork");
    }
    if name == "t3.json"
        && let Some(o) = all.as_object_mut()
    {
        match before.get("defaultThreadEnvMode") {
            Some(old) => drop(o.insert("defaultThreadEnvMode".into(), old.clone())),
            None => drop(o.shift_remove("defaultThreadEnvMode")),
        }
        if before.get("$schema").is_none() && o.len() == 1 {
            o.shift_remove("$schema");
        }
    }
    // Objects and lists that exist only because we made them.
    if let Some(o) = all.as_object_mut() {
        if let Some(p) = o.get_mut("permissions").and_then(Value::as_object_mut)
            && before["permissions"]["allow"].is_null()
            && p.get("allow").is_some_and(|a| a.as_array().is_some_and(Vec::is_empty))
        {
            p.shift_remove("allow");
        }
        o.retain(|k, v| {
            let empty = v.as_object().is_some_and(|v| v.is_empty())
                || v.as_array().is_some_and(|v| v.is_empty());
            !empty || before.get(k).is_some()
        });
    }
    Ok(pretty(&all))
}
