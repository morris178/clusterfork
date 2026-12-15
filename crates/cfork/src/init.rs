//! Setting a project up for agents, and undoing exactly that.

use crate::repo::Repo;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const START: &str = "<!-- clusterfork:start -->";
const END: &str = "<!-- clusterfork:end -->";

/// From section 9 of the spec.
const INSTRUCTIONS: &str = "\
You share this worktree with other agents. Clusterfork tells you when their changes affect your work, so don't re-read files just to check.
- If something breaks that you didn't touch, run `cfork why <file:line>` before fixing it. Someone may be halfway through a change.
- If you change something others use, tell them with `cfork tell`.
- If you get a clash note, fix it before moving on.
- Format only files you changed. A formatter over the whole project rewrites other agents' work.
- Before you finish, run the project's checks on merged, which is everybody's work together: `cfork check merged -- <command>`.";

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
/// Commands an agent may run without asking.
const ALLOWED: &[&str] = &["status", "why", "tell", "log", "diff", "yield"];

/// A file as it was before and as we left it. If it is still as we left it, removal restores it
/// to the byte; otherwise only our parts are taken out.
#[derive(Serialize, Deserialize)]
struct Touched {
    path: PathBuf,
    before: Option<String>,
    after: String,
}

pub struct Options {
    pub t3: bool,
    pub mcp: bool,
    pub instructions: bool,
}

fn record(repo: &Repo) -> PathBuf {
    repo.state().join("installed.json")
}

pub fn install(repo: &Repo, options: &Options) -> Result<Vec<String>> {
    let mut touched: Vec<Touched> = Vec::new();
    let mut said = Vec::new();
    if record(repo).exists() {
        uninstall(repo)?;
    }
    let root = &repo.root;
    let me = std::env::current_exe()?;
    let me = me.to_str().context("the path of cfork is not UTF-8")?;
    let quoted = if me.contains([' ', '\'', '"', '$']) {
        format!("'{}'", me.replace('\'', "'\\''"))
    } else {
        me.into()
    };

    let settings = root.join(".claude/settings.local.json");
    change(&mut touched, &settings, |old| {
        let mut all = parse(old, &settings)?;
        for (event, matcher) in HOOKS {
            let mut entry = json!({ "hooks": [
                { "type": "command", "command": format!("{quoted} hook"), "timeout": 30 }
            ]});
            if let Some(m) = matcher {
                entry["matcher"] = (*m).into();
            }
            let list = &mut all["hooks"][event];
            if !list.is_array() {
                *list = json!([]);
            }
            list.as_array_mut().expect("made one").push(entry);
        }
        let allow = &mut all["permissions"]["allow"];
        if !allow.is_array() {
            *allow = json!([]);
        }
        let allow = allow.as_array_mut().expect("made one");
        let rules = ALLOWED.iter().map(|c| format!("Bash(cfork {c}:*)"));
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
    said.push("hooks in .claude/settings.local.json".into());

    if repo.run(&["check-ignore", "-q", ".claude/settings.local.json"]).is_err() {
        let common = fs::read_to_string(repo.git.join("commondir"));
        let common = common.map_or(repo.git.clone(), |to| repo.git.join(to.trim()));
        change(&mut touched, &common.join("info/exclude"), |old| {
            let gap = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
            Ok(format!("{old}{gap}/.claude/settings.local.json\n"))
        })?;
    }

    if options.mcp {
        let path = root.join(".mcp.json");
        change(&mut touched, &path, |old| {
            let mut all = parse(old, &path)?;
            all["mcpServers"]["cfork"] = json!({ "command": me, "args": ["mcp"] });
            Ok(pretty(&all))
        })?;
        said.push("MCP server in .mcp.json".into());
    }

    if options.instructions {
        for name in instruction_files(root) {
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
                Ok(format!("{old}{gap}{START}\n{INSTRUCTIONS}\n{END}\n"))
            })?;
            said.push(format!("instructions for agents in {name}"));
        }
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

/// CLAUDE.md and AGENTS.md as far as they exist, but each text once.
fn instruction_files(root: &Path) -> Vec<String> {
    let names = ["CLAUDE.md", "AGENTS.md"];
    let there: Vec<&str> = names.into_iter().filter(|n| root.join(n).is_file()).collect();
    let claude = fs::read_to_string(root.join("CLAUDE.md")).unwrap_or_default();
    let linked = fs::canonicalize(root.join("CLAUDE.md")).ok()
        == fs::canonicalize(root.join("AGENTS.md")).ok();
    match there[..] {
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
                // `.claude`, if it was ours alone.
                if let Some(dir) = t.path.parent().filter(|d| *d != repo.root) {
                    let _ = fs::remove_dir(dir);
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
        return Ok(now.replacen("/.claude/settings.local.json\n", "", 1));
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
                        h["command"].as_str().is_some_and(|c| {
                            c.ends_with("cfork hook") || c.ends_with("cfork' hook")
                        })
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
                    r.starts_with("Bash(cfork ") || r == "mcp__cfork" || r == "cfork"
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
