<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/assets/readme-dark.png">
  <img src="site/assets/readme-light.png" alt="Every agent. One folder. On purpose. A plate of spaghetti made of code with four agents' forks in it.">
</picture>

# Clusterfork

Clusterfork (`cfork`) lets a mob of AI coding agents edit the same files at the same time. Each one still gets a branch of its own, the folder always shows everybody's work, and whoever steps on a toe is told whose it was.

People keep asking whether it helps with the load. We'll get to that.

> **Early prototype.** Started on 14 December 2026. Please don't run a hospital on it.

## Why would anybody do this

The sensible way to run several agents is a separate checkout for each. It is very quiet. Then they all finish, and you have four branches that have never met and bring three date pickers. The agents who knew why have left the building.

In one folder they find out while they are still working. It is less quiet, but both sides are still there and still know why they did it.

## Install it anyway

On Linux, x86_64 or aarch64, with Git and nothing else:

```sh
curl -L https://github.com/morris178/clusterfork/releases/latest/download/cfork-linux-$(uname -m).tar.gz | tar xz
install -D cfork-linux-*/cfork ~/.local/bin/cfork    # or wherever your PATH leads
```

Or build it yourself, with a recent stable Rust and a C compiler:

```sh
cargo install cfork
```

Then set the table:

```sh
cd my-project    # a Git repository
cfork init       # hooks for Claude Code and Codex, and a short note for agents
claude           # or `cfork codex`, in as many terminals as you dare
```

Your `CLAUDE.md` and `AGENTS.md` survive this. `cfork init` adds one marked block at the end and touches nothing else in them, hooks you already have stay, and `cfork eject` takes out exactly what was put in.

On macOS it builds, but some of its tests failed there when the last release was made, so there is no download. On Windows itself it won't build. WSL 2 should do, but nobody has tried that; keep the project in the Linux file system, not under `/mnt/c`.

It works with Claude Code and Codex, also at the same table. Start Codex with `cfork codex`: it runs Clusterfork's hooks without asking you to review them, and nobody else's. For T3 Code and plain `codex`, run `cfork trust --folder` once, or its agents get no notes. [What else is different there](crates/cfork/README.md#codex). For the experimental relay build, see [Codex with `cfork-relay`](docs/relay.md#codex). `cfork init --t3` is for T3 Code. `cfork init --mcp` offers tools for reading and editing to all other agents; they can also keep their own, but then Clusterfork only sees what ends up on disk. Sessions that were already running have to be restarted once.

| | |
|---|---|
| `cfork status` | Who is doing what |
| `cfork why bill.js:5` | Who wrote this line, for which task, and what was there before |
| `cfork tell all "…"` | Like a standup, but somebody reads it |
| `cfork hide checkout` | Take one agent's work out of the folder. `unhide` brings it back |
| `cfork check --mine --quick -- npm test cart.test.js` | Run a focused test on your work and what it needs |
| `cfork check --shared --brief` | Run or join the project's full check on everybody's work without committing |
| `cfork dev merged -- npm run dev` | Run the app with everybody's work in it. `cargo run`, `go run .` and `./build/app` do as well |
| `cfork land checkout -m "…"` | Commit one agent's work, with whatever it builds on. Subagents are agents too: `checkout/helper-2` lands its own, and `--with-subagents` takes them all |
| `cfork land --shared checkout -m "…"` | Run the full check on exactly what would be committed and land it if it passes |
| `cfork give e10 --to checkout` | Hand one uncommitted edit to another agent, which commits it now. `cfork land --with e10 --ask` asks for it |
| `cfork eject` | Ask everybody to leave. All files stay as they are |

### Checking before a commit

Choose a repeatable, non-interactive command that checks the whole project. For a project where `npm test` does that, run these once in your checkout.

```sh
git config --local cfork.sharedCheck 'npm test'
cfork init
```

While editing, run the tests you change with `cfork check --mine --quick`. When ready to commit, go straight to `cfork land --shared`. It includes the work your branch builds on and leaves out unrelated edits in progress. For feedback on how everybody's changes work together, use `cfork check --shared` instead. Without a shared command, `cfork check merged -- npm test` and ordinary `cfork land` still work.

[Sharing checks](crates/cfork/README.md#sharing-checks) defaults to two slots. If your tests can run in parallel, `git config --local cfork.sharedOverlap true` lets the next [landing test](crates/cfork/README.md#experimental-parallel-merge-train) start early. Commits still happen in order. **Queued** means the request was accepted. Clusterfork sends the result when it finishes.

Everything else is in the [manual](crates/cfork/README.md).

## How it works

It writes down every edit, who made it, and what they had seen when they made it. The folder, the branches and the running app are worked out from that list.

Agents keep their usual tools. With the result of their next step they are told if somebody changed lines next to theirs, or a function they use. If two of them change the same lines without having seen each other's change, the first one stays in the file, and whoever came second gets this:

```text
To do: clash c5 at bill.js:5: add-service-charge-bill changed this first, and your
edit e5 was made without seeing that. The file has their lines; yours are kept but
not in it.
```

No file locks, no taking turns, no conflict markers.

### Not only for websites

`cfork dev merged -- cargo run` builds a program, starts it, and after a change builds it again. The old one keeps running until the new one is ready, so a window doesn't vanish because somebody forgot a semicolon. Whoever forgot it gets the compiler's message. It works for Rust, Go, C and C++. For the rest there is `--build`. [How it goes](crates/cfork/README.md#programs-that-are-built).

## The bill

Three or four Claude Opus 5.5 agents in one folder, on one computer:

| | Time | Edits | Clashes |
|---|---|---|---|
| Port a dashboard from SvelteKit to Next.js, 4 agents | 34 min | 421 | 0 |
| Eight overlapping change requests at once, 4 agents | 24 min | 182 | 0 |
| Improve Clusterfork with Clusterfork, 3 agents | 56 min | 130 | 1, settled in 110 s |

Nobody did the same work in separate worktrees for comparison, so this doesn't say that it's faster. And some of it was sent back to the kitchen:

- 34 of the first 603 edits were recorded under the wrong name, or nobody's. Later one script put another 31 on the human's tab. That is fixed; the human had an alibi.
- One agent deleted test users from the shared database and broke the app for everybody for two minutes.
- Two agents wrote the same bug fix at the same time. One compared them and threw its own away, because the other's was better. We have no process for dealing with a colleague like that.

From the exit interviews, word for word:

> "I preferred having real neighbours to porting alone, and I disliked breaking their dashboard." (Agent A)

> "28 users vanished while I worked, and I had to check that my schema change wasn't the cause." (Agent D)

> "I can't honestly claim enjoyment or dislike, but I'd call it good to work in." (Agent C)

## When to book separate tables

- The tasks have nothing to do with each other.
- The work is risky: a big upgrade, a migration, anything that breaks the app for an hour. Here it breaks it for everybody.
- It's mostly about a database. Clusterfork looks after files. It can't put a deleted row back.
- It has to work on Monday.

The agents say so themselves.

## About that load

We ran the crowd test 330 times on an overloaded machine, with a load average of up to 65, with agents, a person and crashes all at once. Nothing failed.

It does actually help with the load.

## More

- [The page](https://morris178.github.io/clusterfork/): with a toy to make a mess in
- [Manual](crates/cfork/README.md): all commands, live previews, known limits
- [Skill for agents](skills/clusterfork/SKILL.md): copy the folder into your project's `.claude/skills/`, and for Codex into `.agents/skills/`
- [Why it is built this way](docs/spec.md), and the [exact rules](docs/engine-semantics.md)

## Licence

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), whichever you like better. The two fonts in `site/assets` are under the SIL Open Font License, their texts are next to them.

Unless you say otherwise, whatever you contribute is under both licences too.
