//! Clusterfork: many coding agents in one worktree.

mod affected;
mod agents;
mod builds;
mod caller;
mod check_queue;
mod checks;
mod client;
mod code;
mod codex;
mod codex_config;
mod commands;
#[cfg(feature = "relay")]
mod confine;
mod core;
mod daemon;
mod dev;
mod follow;
mod found;
mod git_out;
mod giving;
mod health;
mod hidden;
mod hooks;
mod ignores;
mod imports;
mod init;
mod json;
mod keeper;
mod kinds;
mod lacking;
mod landing;
mod launch;
mod mcp;
mod measure;
mod missing;
mod model;
mod names;
mod needs;
mod notes;
mod output;
mod own;
mod packages;
mod patch;
mod program;
mod reading;
mod relay;
mod repo;
#[cfg(feature = "relay")]
mod request;
mod running;
mod shell;
mod shells;
mod store;
mod system;
mod terminal;
mod titles;
mod tree;
mod trust;
mod users;
mod uses;
mod util;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use relay::CFORK;
use repo::Repo;
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "cfork", version = relay::VERSION, about = "Many coding agents in one worktree")]
struct Cli {
    /// Act on the repository at this path
    #[arg(short = 'C', global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Set this repository up for several agents, or undo that
    Init {
        /// Also make T3 Code threads work in the project folder
        #[arg(long)]
        t3: bool,
        /// Set up Codex even if it is not installed here
        #[arg(long, conflicts_with = "no_codex")]
        codex: bool,
        /// Leave Codex out
        #[arg(long)]
        no_codex: bool,
        /// Also offer the tools over MCP, for harnesses without hooks
        #[arg(long)]
        mcp: bool,
        /// Leave CLAUDE.md and AGENTS.md alone
        #[arg(long)]
        no_instructions: bool,
        /// Remove hooks and instructions and stop the daemon; the log stays
        #[arg(long)]
        remove: bool,
    },
    /// Start Codex here so that it runs Clusterfork's hooks without asking you to review them
    #[command(disable_help_flag = true)]
    Codex {
        /// Anything that `codex` takes
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Let Codex run Clusterfork's hooks here without a review, also in T3 Code
    Trust {
        /// Trust the project's folder too, and with it the project's own settings for Codex
        #[arg(long)]
        folder: bool,
        #[arg(long, help = format!("Let `{CFORK} init` do this for its hooks in every project from now on"))]
        always: bool,
        /// Take it back
        #[arg(long, conflicts_with = "folder")]
        undo: bool,
        /// For agents, when the person has said yes to exactly this
        #[arg(long)]
        the_person_agreed: bool,
    },
    /// Who is working on what, and open clashes
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Who wrote a line, and what it replaced
    Why {
        /// <file>:<line>
        place: String,
    },
    /// Send a message to an agent
    Tell {
        #[arg(help = format!("A branch from `{CFORK} status`, `human` or `all`"))]
        who: String,
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// What was recorded, newest first
    Log {
        /// A branch or a file
        what: Option<String>,
        #[arg(short = 'n', long, default_value_t = 30)]
        count: usize,
    },
    /// A branch's work that is not committed yet, as a patch
    Diff {
        branch: Option<String>,
        /// Also that of its subagents
        #[arg(long)]
        with_subagents: bool,
    },
    /// Take a branch or one edit (e12) out of the folder
    Hide {
        what: String,
        /// Also hide the work of its subagents
        #[arg(long)]
        with_subagents: bool,
        /// Also hide work of others that builds on it
        #[arg(long)]
        yes: bool,
    },
    /// Put it back
    Unhide {
        what: String,
        /// Also the work of its subagents
        #[arg(long)]
        with_subagents: bool,
    },
    /// Settle a clash by keeping what is in the file
    Yield { clash: String },
    /// Start a private attempt that others don't see
    Try {
        #[arg(long, required = true)]
        hidden: bool,
        name: Option<String>,
        /// Run this on the new branch, for example `claude`
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Run a live server on merged, last-good, a branch or a frozen view
    Dev(dev::Args),
    /// Run a command on an exact copy of a view
    Check {
        /// merged (the default), mine or a branch
        #[arg(conflicts_with_all = ["mine", "branch", "without"])]
        view: Vec<String>,
        /// Only your work and what it builds on: is it me or them?
        #[arg(long, conflicts_with_all = ["branch", "without"])]
        mine: bool,
        /// With that of the subagents of whoever is meant
        #[arg(long)]
        with_subagents: bool,
        /// Only this branch
        #[arg(long)]
        branch: Option<String>,
        /// Everything but this branch
        #[arg(long, conflicts_with = "branch")]
        without: Option<String>,
        /// Also the uncommitted work of this branch or in this file, finished or not
        #[arg(long, value_name = "BRANCH OR FILE", conflicts_with = "without")]
        with: Vec<String>,
        /// Join the project's validation on merged for your current files (cfork.sharedCheck)
        #[arg(long, conflicts_with_all = ["mine","branch","without","with","with_subagents","command","quick","affected"])]
        shared: bool,
        /// Show a short shared log and keep the validator's exit status
        #[arg(long, requires = "shared", conflicts_with = "background")]
        brief: bool,
        /// Require the current merged tree, HEAD and matching environment
        #[arg(long, requires = "shared", conflicts_with = "snapshot")]
        current: bool,
        /// Request a short log and accept older passes only for unchanged --mine files
        #[arg(long, requires = "shared")]
        snapshot: bool,
        /// Return immediately and send the shared result to your session
        #[arg(long, requires = "shared")]
        background: bool,
        /// Join a live run on the current tree without starting one or requesting a follow-up
        #[arg(long, requires = "shared", conflicts_with_all = ["background","notify","fresh"])]
        join_only: bool,
        /// Ignore a previously completed pass
        #[arg(long, requires = "shared")]
        fresh: bool,
        #[arg(long, hide = true, requires = "shared", conflicts_with = "background")]
        notify: bool,
        /// Use a separate build copy for a short check
        #[arg(long)]
        quick: bool,
        /// Suggest affected JS/TS tests, or append their paths to an explicit test command
        #[arg(long)]
        affected: bool,
        /// Default: `git config cfork.test`
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Commit a branch with what it builds on
    Land {
        branch: Option<String>,
        /// Commit everybody's work, all of what is in the folder but hidden branches
        #[arg(long, conflicts_with = "branch")]
        all: bool,
        /// Also what its subagents did and have not committed themselves
        #[arg(long, conflicts_with = "all")]
        with_subagents: bool,
        /// With `--all` or `--with-subagents`: also what agents have made in a turn they have not
        /// finished
        #[arg(long)]
        unfinished: bool,
        #[arg(short, long)]
        message: Option<String>,
        /// Run this on exactly the tree to be committed. Other landings queue while it runs.
        /// Default: `git config cfork.test`
        #[arg(long)]
        test: Option<String>,
        #[arg(long, conflicts_with = "test")]
        no_test: bool,
        /// Run cfork.sharedCheck on exactly the proposed commit, including when queued
        #[arg(long, conflicts_with_all = ["test", "no_test", "cancel", "dry_run"])]
        shared: bool,
        /// Also commit this file or edit (e12), recorded as the person's or as unattributed
        /// although it is yours. Or an edit of another agent, with `--ask`
        #[arg(long, value_name = "FILE|EDIT", conflicts_with = "all")]
        with: Vec<String>,
        /// Ask the agents that have the edits of `--with` to give them to you, without waiting here
        /// for it. Lands by itself once you have them
        #[arg(long, requires = "with", conflicts_with_all = ["all", "dry_run", "after"])]
        ask: bool,
        /// Leave this file, folder or edit (e12) out, and what builds on it. It stays uncommitted
        #[arg(long, value_name = "FILE|EDIT")]
        without: Vec<String>,
        /// Commit without the unattributed edits: they are not yours
        #[arg(long)]
        leave: bool,
        /// Commit although it uses others' work that is not committed yet. Nothing was compiled
        /// to find that out, so it may not need it
        #[arg(long)]
        lacking: bool,
        /// Only say what the commit would contain, and whose
        #[arg(long)]
        dry_run: bool,
        /// Do it as soon as this agent has landed, without waiting here for it
        #[arg(long, value_name = "AGENT", conflicts_with_all = ["all", "dry_run"])]
        after: Option<String>,
        /// Call off a queued landing, including one started with `--after` or `--ask`
        #[arg(long, conflicts_with_all = ["after", "dry_run", "ask"])]
        cancel: bool,
        /// Called by the daemon for a landing whose time has come
        #[arg(long, hide = true)]
        waited: Option<String>,
    },
    /// Give uncommitted edits of yours to another agent, so that it can commit them now
    Give {
        /// By number, like e12. `log <FILE>` lists them
        #[arg(required = true, value_name = "EDIT")]
        edits: Vec<String>,
        /// Who gets them. They count as its work from then on
        #[arg(long, value_name = "AGENT")]
        to: String,
    },
    #[cfg(feature = "relay")]
    #[command(flatten)]
    Relay(request::Cmd),
    /// Stop the daemon
    Stop,
    /// How a run went: edits, clashes, notes, reads and waiting, per agent
    Report {
        /// Everything that was measured, with times
        #[arg(long)]
        json: bool,
        /// Only the last so many minutes
        #[arg(long, value_name = "MINUTES")]
        last: Option<i64>,
    },
    /// Check that log, folder and setup are sound
    Doctor,
    /// Clear the builds and packages that are kept between runs
    Clean,
    /// Leave an ordinary folder: stop, remove hooks, put the log aside
    Eject,
    /// Batches of changed files in a view, one JSON line each
    #[command(hide = true)]
    Watch {
        #[arg(default_value = "merged")]
        view: String,
    },
    /// Called by the harness
    #[command(hide = true)]
    Hook {
        /// Which one calls, if not Claude Code
        harness: Option<String>,
    },
    /// Called by the harness
    #[command(hide = true)]
    Mcp,
    #[command(hide = true)]
    Daemon {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        create: bool,
    },
}

fn main() -> ExitCode {
    client::begun();
    daemon::program();
    // A closed pipe, as in `cfork log | head`, is no error.
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cfork: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn print(text: &str) {
    use std::io::Write;
    if !text.is_empty() {
        let _ = writeln!(std::io::stdout(), "{}", text.trim_end());
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    if let Cmd::Hook { harness } = &cli.command {
        client::hook(harness.as_deref() == Some("codex"));
        return Ok(ExitCode::SUCCESS);
    }
    if let Cmd::Daemon { root, create } = &cli.command {
        daemon::run(Repo::find(root)?, *create)?;
        return Ok(ExitCode::SUCCESS);
    }
    #[cfg(feature = "relay")]
    if let Cmd::Relay(request::Cmd::Confine { root, command }) = &cli.command {
        return confine::run(root, command);
    }
    let here = match (&cli.dir, std::env::var_os("CLAUDE_PROJECT_DIR")) {
        (Some(dir), _) => dir.clone(),
        // An agent on a hidden branch runs commands in a copy outside the repository.
        (None, project) => {
            let cwd = std::env::current_dir()?;
            match project {
                Some(p) if Repo::find(&cwd).is_err() => p.into(),
                _ => cwd,
            }
        }
    };
    if let Cmd::Codex { args } = &cli.command {
        // Where the user is, also if Claude Code's project is another.
        let dir = cli.dir.clone().map_or_else(std::env::current_dir, Ok)?;
        let (mut codex, said) = launch::codex(&dir, args)?;
        said.iter().for_each(|s| eprintln!("cfork: {s}"));
        // From here on this is Codex: the terminal, signals and the exit code are its own.
        let e = std::os::unix::process::CommandExt::exec(&mut codex);
        return Err(e).context("cannot start codex");
    }
    let repo = match Repo::find(&here) {
        Ok(repo) => repo,
        Err(e) => origin_of_view(&here).ok_or(e)?,
    };
    ensure!(
        !matches!(cli.command, Cmd::Init { .. } | Cmd::Eject) || !relay::is_confined(&repo.root),
        "this sets up what keeps agents from changing the project, so it is the person's to do. \
         Ask them to run it in a terminal of their own"
    );
    let ask = |name: &str, args: Value| client::ask(&repo, name, args);
    match cli.command {
        Cmd::Init { remove: true, .. } => {
            take_back_trust(&repo);
            for line in init::uninstall(&repo)? {
                print(&line);
            }
            if client::running(&repo) {
                ask("stop", json!({}))?;
            }
            print(&format!(
                "Clusterfork is off here. The log is kept; `{CFORK} init` goes on from it, \
                 `{CFORK} eject` puts it aside."
            ));
        }
        Cmd::Init { t3, codex, no_codex, mcp, no_instructions, .. } => {
            let codex = codex || !no_codex && init::codex_in_use(&repo);
            #[cfg(feature = "relay")]
            {
                if codex {
                    init::check_codex_config(&repo)?;
                }
                confine::check(&repo.root)
                    .context("agents can't be kept from writing files on this computer")?;
            }
            let new = !repo.initialised();
            if new {
                client::start(&repo, true, Instant::now() + Duration::from_secs(600))?;
            }
            // What changes now is our doing and nobody's work.
            ask("ping", json!({ "init": true }))?;
            let mcp = mcp || relay::ON;
            let options = init::Options { codex, t3, mcp, instructions: !no_instructions };
            let installed = init::install(&repo, &options);
            ask("ping", json!({ "init": false }))?;
            let did = installed?;
            print(&format!("{} is ready for several agents:", repo.root.display()));
            did.iter().for_each(|d| print(&format!("  {d}")));
            print(&ask("status", json!({}))?.text);
            let on_path = std::env::var_os("PATH")
                .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("cfork").is_file()));
            // There each session finds the cfork that was set up here.
            if !on_path && !relay::ON {
                let me = std::env::current_exe()?;
                print(&format!(
                    "Agents call `cfork` by name, but it is not on your PATH. For example:\n  ln -s {} ~/.local/bin/cfork",
                    me.display()
                ));
            }
            print(
                "Start agents in this folder as usual. Sessions that are already running have to be restarted.",
            );
            if codex {
                print(init::CODEX_START);
                let state = if trust::agreed() {
                    trust::save(&repo, false).map(|said| said.join("\n"))
                } else {
                    trust::lacking(&repo).map(Option::unwrap_or_default)
                };
                match state {
                    Ok(said) => print(&said),
                    Err(e) => print(&format!("Codex gave no answer about its hooks: {e:#}")),
                }
            }
        }
        Cmd::Trust { folder, always, undo, the_person_agreed } => {
            ensure!(
                undo || the_person_agreed || !trust::by_agent(),
                "this changes what Codex may run on this computer, so it is the person's to decide. \
                 Ask them to run it in a terminal of their own, or whether you may; if they say yes \
                 to exactly this, add --the-person-agreed"
            );
            let said = if undo {
                let mut said = trust::undo(&repo)?;
                if always {
                    said.extend(trust::disagree()?);
                }
                if said.is_empty() {
                    said.push("There was nothing to take back.".into());
                }
                said
            } else {
                // First, so that the word for all projects is not given without its effect here.
                let mut said = trust::save(&repo, folder)?;
                if client::running(&repo) {
                    ask("ping", json!({ "trusted": true }))?;
                }
                if always {
                    said.push(trust::agree()?);
                }
                said
            };
            said.iter().for_each(|s| print(s));
        }
        Cmd::Status { json } => {
            let r = ask("status", json!({}))?;
            print(&if json { serde_json::to_string_pretty(&r.data)? } else { r.text });
        }
        Cmd::Why { place } => {
            print(&ask("why", json!({ "place": from_here(&repo, &here, &place) }))?.text)
        }
        Cmd::Tell { who, text } => {
            print(&ask("tell", json!({ "to": who, "text": text.join(" ") }))?.text)
        }
        Cmd::Log { what, count } => {
            let what = what.map(|w| from_here(&repo, &here, &w));
            print(&ask("log", json!({ "what": what, "count": count }))?.text)
        }
        Cmd::Diff { branch, with_subagents: group } => {
            print(&ask("diff", json!({ "branch": branch, "group": group }))?.text)
        }
        Cmd::Hide { what, with_subagents: group, yes } => {
            let r = ask("hide", json!({ "what": what, "group": group, "yes": yes }));
            match r {
                Err(e)
                    if !yes
                        && e.to_string().contains("--yes")
                        && std::io::stdin().is_terminal() =>
                {
                    let text = e.to_string();
                    print(text.rsplit_once('\n').map_or(text.as_str(), |t| t.0));
                    eprint!("Hide it all? [y/N] ");
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer)?;
                    if !answer.trim().eq_ignore_ascii_case("y") {
                        return Ok(ExitCode::FAILURE);
                    }
                    let args = json!({ "what": what, "group": group, "yes": true });
                    print(&ask("hide", args)?.text);
                }
                r => print(&r?.text),
            }
        }
        Cmd::Unhide { what, with_subagents: group } => {
            print(&ask("unhide", json!({ "what": what, "group": group }))?.text)
        }
        Cmd::Yield { clash } => print(&ask("yield", json!({ "clash": clash }))?.text),
        Cmd::Try { name, command, .. } => {
            let r = ask("try", json!({ "name": name }))?;
            let Some((program, args)) = command.split_first() else {
                print(&r.text);
                return Ok(ExitCode::SUCCESS);
            };
            let branch = r.data["branch"].as_str().context("no branch")?;
            let status = Command::new(program).args(args).env("CFORK_BRANCH", branch).status();
            return Ok(code(status.with_context(|| program.clone())?));
        }
        Cmd::Dev(args) => return dev::run(&repo, &here, args),
        Cmd::Check {
            view,
            mine,
            with_subagents: group,
            branch,
            without,
            with,
            command,
            shared,
            brief,
            current,
            snapshot,
            background,
            join_only,
            fresh,
            notify,
            quick,
            affected,
        } => {
            if shared {
                ensure!(view.is_empty() || view == ["merged"], "shared validation runs on merged");
                let scope = if current {
                    checks::Scope::Current
                } else if snapshot {
                    checks::Scope::Snapshot
                } else {
                    checks::Scope::Branch
                };
                let mode = if join_only {
                    checks::Request::JoinOnly
                } else if fresh {
                    checks::Request::Fresh
                } else {
                    checks::Request::Normal
                };
                return checks::shared(&repo, background, mode, notify, scope, brief);
            }
            // Without the dashes a command looks like a view.
            let typed = view.join(" ");
            let dashes =
                format!("if \"{typed}\" is the command: `{CFORK} check merged -- {typed}`");
            ensure!(view.len() < 2, "{dashes}");
            let known = matches!(&typed[..], "" | "merged" | "me" | "mine");
            let branch = match &typed[..] {
                _ if mine => Some("me".to_string()),
                "" if (group || !with.is_empty()) && without.is_none() => {
                    branch.or(Some("me".into()))
                }
                "" => branch,
                "merged" => {
                    ensure!(with.is_empty(), "merged is everybody's work already");
                    None
                }
                _ => Some(typed.clone()),
            };
            let typed_command = command.clone();
            let suggest = affected && command.is_empty();
            let command = if affected {
                command
            } else if command.is_empty() {
                let Some(c) = test_command(&repo) else {
                    ensure!(known, "which command? {dashes}");
                    let view = if typed.is_empty() { "merged" } else { &typed };
                    bail!(
                        "which command? `{CFORK} check {view} -- npm test`, or set one: git config cfork.test \"npm test\""
                    );
                };
                vec!["sh".into(), "-c".into(), c]
            } else if command.len() == 1 {
                vec!["sh".into(), "-c".into(), command[0].clone()]
            } else {
                command
            };
            let with: Vec<String> = with.iter().map(|w| from_here(&repo, &here, w)).collect();
            // To ask for more with. Of merged there is no more.
            let again = branch.as_ref().map(|b| {
                let which = if b == "me" { "--mine".into() } else { format!("--branch {b}") };
                let group = if group { " --with-subagents" } else { "" };
                let with = with.iter().map(|w| format!(" --with {}", util::quoted(w)));
                let start = format!("{CFORK} check {which}{group}{}", with.collect::<String>());
                [start].into_iter().chain(typed_command.clone()).collect::<Vec<_>>()
            });
            let args = json!({ "branch": branch, "without": without, "group": group, "with": with, "affected":affected });
            if suggest {
                return affected::suggest(&repo, args);
            }
            let copy = ask("copy", args.clone());
            let copy = if known { copy } else { copy.context(dashes) }?.data;
            return checks::run(
                &repo,
                args,
                copy,
                command,
                again.unwrap_or_default(),
                quick || affected,
            );
        }
        Cmd::Land { waited: Some(branch), .. } => {
            let landed = || -> Result<()> {
                let mut args = ask("land_waited", json!({ "waited": branch }))?.data;
                // An early automatic retry belongs to this worker only. If its
                // prerequisite fails, the queued request keeps its original guard.
                let test =
                    if let Some(cmd) = args["prediction"]["retest"].as_str().map(String::from) {
                        args["untested"] = false.into();
                        args["shared_retest"] = true.into();
                        Some(cmd)
                    } else {
                        args["test"].as_str().map(String::from)
                    };
                args["waited"] = branch.clone().into();
                land(&repo, args, test).map(|_| ())
            };
            if let Err(e) = landed() {
                ask("land_failed", json!({ "waited": branch, "text": format!("{e:#}") }))?;
            }
        }
        Cmd::Land { branch, all, cancel: true, .. } => {
            print(&ask("land_cancel", json!({ "branch": branch, "all": all }))?.text)
        }
        Cmd::Land {
            branch,
            all,
            with_subagents: group,
            unfinished,
            message,
            test,
            no_test,
            shared,
            with,
            without,
            leave,
            lacking,
            dry_run: dry,
            after,
            ask: asks,
            ..
        } => {
            let test = if shared {
                Some(
                    check_queue::command(&repo)
                        .context("land --shared requires a local cfork.sharedCheck")?,
                )
            } else if no_test {
                None
            } else {
                test.or_else(|| test_command(&repo))
            };
            let untested = test.is_none() && !no_test;
            let without: Vec<String> = without.iter().map(|w| from_here(&repo, &here, w)).collect();
            let args = json!({
                "without": without,
                "branch": branch, "all": all, "group": group, "unfinished": unfinished,
                "message": message, "with": with, "leave": leave, "lacking": lacking,
                "dry": dry, "untested": untested, "shared": shared,
            });
            if dry {
                print(&landing::prepare(&repo, "land_prepare", &args)?.text);
                return Ok(ExitCode::SUCCESS);
            }
            if asks || after.is_some() {
                let mut args = args.clone();
                args["after"] = after.into();
                args["test"] = test.clone().into();
                args["path"] = std::env::var("PATH").ok().into();
                let r = ask(if asks { "land_ask" } else { "land_after" }, args)?;
                print(&r.text);
                if r.data["now"] != true {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            print(&land(&repo, args, test)?);
        }
        Cmd::Give { edits, to } => print(&ask("give", json!({ "edits": edits, "to": to }))?.text),
        #[cfg(feature = "relay")]
        Cmd::Relay(command) => return request::run(&repo, &here, command),
        Cmd::Stop => {
            if client::running(&repo) {
                print(&ask("stop", json!({}))?.text);
            } else {
                print("not running");
            }
        }
        Cmd::Report { json, last } => {
            let r = ask("report", json!({ "last": last }))?;
            print(&if json { serde_json::to_string_pretty(&r.data)? } else { r.text });
        }
        Cmd::Doctor => return doctor(&repo),
        Cmd::Clean => print(&builds::clean(&repo)?),
        Cmd::Eject => eject(&repo)?,
        Cmd::Watch { view } => {
            client::follow(&repo, json!({ "view": view }), |line| {
                print(line);
                Ok(())
            })?;
        }
        Cmd::Mcp => mcp::run(&repo)?,
        Cmd::Codex { .. } | Cmd::Hook { .. } | Cmd::Daemon { .. } => unreachable!("handled above"),
    }
    Ok(ExitCode::SUCCESS)
}

fn code(status: std::process::ExitStatus) -> ExitCode {
    ExitCode::from(status.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1))
}

/// Queued tests start outside the agent's read-only mount. Both an early
/// test and a regular one need the same confinement, logging and supervision.
fn queued_test(
    repo: &Repo,
    agent: bool,
    dir: &Path,
    test: &str,
    check: output::Watch<'_>,
) -> Result<()> {
    let mut command = if relay::ON && agent {
        let mut command = Command::new(&daemon::program().0);
        command.arg("confine").arg(&repo.root).args(["--", "sh"]);
        command
    } else {
        Command::new("sh")
    };
    let log = dir.with_extension("log");
    let file = std::fs::File::create(&log)?;
    command.arg("-c").arg(test).stdout(file.try_clone()?).stderr(file);
    builds::environment(&mut command, dir);
    let status = output::logged(command.current_dir(dir), check)?;
    check()?;
    ensure!(
        status.success(),
        "not landed: `{test}` failed on the tree to be committed, in {}{}",
        dir.display(),
        landing::end_of(&log)
    );
    Ok(())
}

/// Test one possible successor in a separate build directory. This function
/// never asks to commit. Keep even a failure private until the plan is known.
fn test_ahead<'a>(
    repo: &Repo,
    args: &'a Value,
    test: &str,
    timeout: Duration,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<Option<checks::Validator<'a>>> {
    let tree = args["prediction"]["tree"].as_str().context("missing predicted tree")?;
    let deadline = Instant::now() + timeout;
    let mut next = Instant::now();
    let mut check = || -> Result<()> {
        ensure!(
            Instant::now() < deadline,
            "not landed: test timed out after {} seconds (cfork.landTimeout)",
            timeout.as_secs()
        );
        ensure!(!cancelled.load(std::sync::atomic::Ordering::Relaxed), "prediction discarded");
        if Instant::now() >= next {
            let state = client::ask(repo, "land_waited", json!({"waited":args["waited"]}))?;
            // Once promoted, stop even a long test if Git moves again.
            if state.data["prediction"].is_null() {
                ensure!(
                    repo.head()?.as_deref() == args["prediction"]["parent"].as_str(),
                    "{}",
                    landing::MOVED
                );
            }
            next = Instant::now() + Duration::from_millis(250);
        }
        Ok(())
    };
    check()?;
    let mut time = checks::Timing::new(&[test.to_string()]);
    // A promoted worker can still be testing when its successor starts.
    // They share the job budget but must not contend for the same view.
    let view = format!("land-ahead-{}", std::process::id());
    let copy = landing::hold(repo, &json!({"view":view, "by":args["by"]}), test, &mut check)?;
    time.acquired();
    git_out::export(repo, tree, &copy.path)?;
    if args["shared"] == true || args["shared_retest"] == true {
        let plan = json!({"tree":tree, "parent":args["prediction"]["parent"], "ahead":true});
        return checks::retest(repo, &copy.path, &plan, args, time, &mut check).map(Some);
    }
    give_modules(repo, &copy.path);
    check()?;
    queued_test(repo, args["agent"] == true, &copy.path, test, &mut check)?;
    Ok(None)
}

/// A test reserves the next commit. Git itself can still move HEAD.
fn land(repo: &Repo, mut args: Value, test: Option<String>) -> Result<String> {
    let waited = args["waited"].is_string();
    let mut held = None;
    let mut until = None;
    let timeout = if test.is_some() { landing::timeout(repo)? } else { Duration::ZERO };
    args["timeout"] = timeout.as_secs().into();
    args["test"] = test.clone().into();
    args["path"] = std::env::var("PATH").ok().into();
    let mut attempt = || -> Result<String> {
        args["retry"] = until.is_some().into();
        let prepare = || landing::prepare(repo, "land_prepare", &args);
        let mut early = None;
        let daemon::Response { text, data: plan, .. } = if let Some(cmd) = test.as_deref()
            && waited
            && args["prediction"].is_object()
            && until.is_none()
        {
            // Claim our turn even if the test is still running. This lets
            // the next worker start as soon as the first slot opens.
            let cancelled = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| -> Result<_> {
                let worker = scope.spawn(|| test_ahead(repo, &args, cmd, timeout, &cancelled));
                let fresh = prepare();
                let predicted = &args["prediction"];
                if fresh.as_ref().is_ok_and(|plan| {
                    plan.data["parent"] == predicted["parent"]
                        && plan.data["tree"] == predicted["tree"]
                }) {
                    early =
                        Some(worker.join().map_err(|_| anyhow::anyhow!("test worker panicked"))?);
                } else {
                    cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                fresh
            })?
        } else {
            prepare()?
        };
        if plan["queued"] == true {
            return Ok(text);
        }
        if !text.is_empty() {
            eprintln!("cfork: landing{text}");
        }
        if plan["retest"] == true {
            let validator = check_queue::command(repo).context(
                "not landed: the last shared check did not pass. Supply a landing test with --test",
            )?;
            eprintln!(
                "cfork: shared validation did not pass. Testing the exact commit before landing."
            );
            let mut retry = args.clone();
            retry["untested"] = false.into();
            retry["shared_retest"] = true.into();
            return land(repo, retry, Some(validator));
        }
        if let Some(done) = plan["done"].as_str() {
            return Ok(done.into());
        }
        let test = test.as_deref().context("missing landing test")?;
        let deadline = *until.get_or_insert_with(|| Instant::now() + timeout);
        let parent = plan["parent"].as_str();
        let daemon = plan["daemon"].to_string();
        let mut timing = (args["shared"] == true || args["shared_retest"] == true)
            .then(|| checks::Timing::new(&[test.to_string()]));
        let mut next = Instant::now() + Duration::from_secs(1);
        let mut check = || -> Result<()> {
            ensure!(
                Instant::now() < deadline,
                "not landed: test timed out after {} seconds (cfork.landTimeout)",
                timeout.as_secs()
            );
            if !waited {
                let pid = std::fs::read_to_string(repo.state().join("pid"))?;
                ensure!(pid == daemon, "not landed: the daemon restarted while testing");
            } else if Instant::now() >= next {
                client::ask(repo, "land_waited", json!({"waited": args["waited"]}))?;
                next = Instant::now() + Duration::from_secs(1);
            }
            ensure!(repo.head()?.as_deref() == parent, "{}", landing::MOVED);
            Ok(())
        };
        check()?;
        let uses = plan["uses"].as_str().unwrap_or_default();
        if let Some(result) = early {
            if let Some(validator) = result.map_err(|e| anyhow::anyhow!("{e:#}{uses}"))? {
                // An early pass may have been waiting for the front commit.
                validator.unchanged(repo)?;
            }
            return Ok(client::ask(repo, "land_finish", plan)?.text);
        }
        let copy = match &held {
            Some(copy) => copy,
            None => held.insert(landing::hold(
                repo,
                &json!({"view":"land", "by":plan["by"]}),
                test,
                &mut check,
            )?),
        };
        let dir = &copy.path;
        if let Some(time) = &mut timing {
            time.acquired();
        }
        git_out::export(repo, plan["tree"].as_str().context("missing tree")?, dir)?;
        if let Some(time) = timing {
            checks::retest(repo, dir, &plan, &args, time, &mut check)?;
            check()?;
            return Ok(client::ask(repo, "land_finish", plan)?.text);
        }
        give_modules(repo, dir);
        check()?;
        eprintln!("cfork: testing exactly what will be committed: {test}");
        if waited {
            queued_test(repo, args["agent"] == true, dir, test, &mut check)
                .map_err(|e| anyhow::anyhow!("{e:#}{uses}"))?;
        } else {
            let mut command = Command::new("sh");
            command.arg("-c").arg(test);
            let (status, failure) = needs::run(dir, &mut command, Some(&mut check))?;
            check()?;
            let branch = plan["branch"].as_str().filter(|_| args["all"] != true);
            let again =
                branch.map(|b| vec![format!("{CFORK} check --branch {b}"), test.to_owned()]);
            needs::tell_whose(repo, &plan["view"], &failure, &again.unwrap_or_default());
            check()?;
            ensure!(
                status.success(),
                "not landed: `{test}` failed on the tree to be committed, in {}{uses}",
                dir.display()
            );
        }
        Ok(client::ask(repo, "land_finish", plan)?.text)
    };
    let mut tries = 0;
    loop {
        tries += 1;
        match attempt() {
            Err(e) if tries < 10 && e.to_string().starts_with(landing::MOVED) => {
                eprintln!("cfork: somebody else committed meanwhile; once more on top of that");
            }
            Err(e) if tries < 10 && e.to_string().starts_with(landing::HIDDEN) => {
                eprintln!("cfork: something in it was hidden meanwhile; once more without that");
            }
            Err(e) if tries < 10 && e.to_string().starts_with(landing::GIVEN) => {
                eprintln!(
                    "cfork: something in it was given away meanwhile; once more without that"
                );
            }
            done => return done,
        }
    }
}

/// The link that is there otherwise is good enough for most commands.
fn give_modules(repo: &Repo, dir: &Path) {
    if let Err(e) = core::own_modules(&repo.root, dir) {
        eprintln!("cfork: node_modules is only linked, because it could not be copied: {e:#}");
    }
}

fn test_command(repo: &Repo) -> Option<String> {
    repo.text(&["config", "cfork.test"]).ok().filter(|c| !c.is_empty())
}

/// A path typed in a subdirectory, seen from the root.
fn from_here(repo: &Repo, here: &Path, path: &str) -> String {
    let here = here.canonicalize().unwrap_or_else(|_| here.into());
    let full = here.join(path);
    let file = path.rsplit_once(':').map_or(path, |p| p.0);
    match full.strip_prefix(&repo.root) {
        Ok(inside) if here.join(file).exists() => inside.display().to_string(),
        _ => path.into(),
    }
}

/// The repository behind a directory Clusterfork made for one view.
fn origin_of_view(dir: &Path) -> Option<Repo> {
    let dir = dir.canonicalize().ok()?;
    dir.ancestors().find_map(|d| {
        let root = std::fs::read_to_string(d.join(".origin")).ok()?;
        Repo::find(Path::new(root.trim())).ok()
    })
}

fn doctor(repo: &Repo) -> Result<ExitCode> {
    let mut bad = false;
    let mut line = |ok: bool, text: String| {
        bad |= !ok;
        print(&format!("{}   {text}", if ok { "ok " } else { "BAD" }));
    };
    line(repo.initialised(), format!("set up in {}", repo.root.display()));
    let command = |file: &str, end: &str| {
        let text = std::fs::read_to_string(repo.root.join(file)).unwrap_or_default();
        let settings: Value = serde_json::from_str(&text).unwrap_or_default();
        let groups = settings["hooks"].as_object().into_iter().flat_map(|h| h.values());
        let groups = groups.filter_map(Value::as_array).flatten();
        let hooks = groups.filter_map(|g| g["hooks"].as_array()).flatten();
        let mut programs = hooks.filter_map(|h| {
            let program = h["command"].as_str()?.strip_suffix(end)?.trim_matches('\'');
            let ours = relay::NAMES.iter().any(|name| program.ends_with(name));
            ours.then(|| program.to_string())
        });
        programs.next()
    };
    match command(".claude/settings.local.json", " hook") {
        Some(c) => line(Path::new(&c).is_file(), format!("Claude Code's hooks call {c}")),
        None => line(false, format!("no hooks in .claude/settings.local.json; run `{CFORK} init`")),
    }
    match command(".codex/hooks.json", " hook codex") {
        Some(c) => {
            line(Path::new(&c).is_file(), format!("Codex's hooks call {c}"));
            #[cfg(feature = "relay")]
            match codex_config::check(repo) {
                Ok(()) => line(true, "Codex's Bash lock and MCP server are set up".into()),
                Err(e) => line(false, format!("{e:#}")),
            }
            match trust::lacking(repo) {
                Ok(None) => line(true, "Codex runs them, also in T3 Code".into()),
                Ok(Some(said)) => print(&format!("note  {said}")),
                Err(e) => print(&format!("note  {e:#}")),
            }
        }
        None if init::codex_in_use(repo) => print(&format!(
            "note  no hooks in .codex/hooks.json; for Codex, run `{CFORK} init --codex`"
        )),
        None => {}
    }
    #[cfg(feature = "relay")]
    match confine::check(&repo.root) {
        Ok(()) => line(true, "agents' commands can't write to the project".into()),
        Err(e) => line(false, format!("agents' commands can't be kept from writing: {e:#}")),
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    // Agents' commands have the folder of the relay build on their PATH, see `shell::confining`.
    let own = std::env::current_exe().ok().filter(|_| relay::ON);
    let own = own.and_then(|me| Some(me.parent()?.to_path_buf()));
    let mut dirs = own.into_iter().chain(std::env::split_paths(&path));
    let found = dirs.find_map(|d| Some(d.join(CFORK)).filter(|p| p.is_file()));
    line(
        found.is_some(),
        found.map_or(format!("{CFORK} is not on PATH, so agents cannot call it"), |p| {
            format!("agents find {}", p.display())
        }),
    );
    if repo.initialised() {
        match client::ask(repo, "doctor", json!({})) {
            Ok(r) => {
                bad |= r.text.contains("BAD");
                print(&r.text);
                match builds::describe(repo) {
                    Ok(text) => print(&format!("note  {text}")),
                    Err(e) => print(&format!("note  {e:#}")),
                }
            }
            Err(e) => {
                bad = true;
                print(&format!("BAD   {e:#}"));
            }
        }
    }
    Ok(if bad { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

/// Getting out must not depend on Codex.
fn take_back_trust(repo: &Repo) {
    match trust::undo(repo) {
        Ok(said) => said.iter().for_each(|s| print(s)),
        Err(e) => eprintln!(
            "cfork: Codex still has its trust in Clusterfork's hooks here, which does no harm; \
             /hooks in Codex shows them: {e:#}"
        ),
    }
}

fn eject(repo: &Repo) -> Result<()> {
    let aside = repo.git.join(format!("cfork-ejected-{}", util::now_ms() / 1000));
    let mut kept = String::new();
    // Even with a damaged log: the folder is what counts.
    match client::ask(repo, "eject", json!({ "to": aside })) {
        Ok(r) => {
            kept = r.text;
            client::ask(repo, "stop", json!({}))?;
        }
        Err(e) => eprintln!("cfork: {e:#}; the files stay as they are"),
    }
    take_back_trust(repo);
    init::uninstall(repo)?;
    std::fs::create_dir_all(&aside)?;
    // The daemon lets go of its lock when it is gone.
    let lock = std::fs::File::create(repo.state().join("lock"))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)?;
    std::fs::rename(repo.state(), aside.join("state"))?;
    let _ = repo.run(&["update-ref", "-d", "refs/cfork/base"]);
    let _ = std::fs::remove_dir_all(repo.views());
    print("This is an ordinary folder again, with everything as it was in the merged view.");
    if !kept.is_empty() {
        print(&format!("Not in the folder, so kept aside:\n{kept}"));
    }
    print(&format!("The log is in {}; delete it when you no longer need it.", aside.display()));
    Ok(())
}

#[cfg(test)]
mod recovery_tests;
