# The relay build

In this test build agents ask `cfork-relay` to change the project in their name. Their Bash commands see the project read-only. Changes found on disk without a request generally count as the person's. With Codex, a missed hook can still let a built-in patch through.

## Try it

Each release has it for Linux, x86_64 and aarch64:

```sh
curl -L https://github.com/morris178/clusterfork/releases/latest/download/cfork-relay-linux-$(uname -m).tar.gz | tar xz
cfork-relay-linux-*/install-relay.sh    # installs it as `cfork-relay`, beside `cfork`
```

`scripts/install-relay.sh --from <archive>` installs it from a downloaded archive. To build it from source, run `scripts/install-relay.sh` in a checkout. Then:

```
cd <a project>
cfork-relay init
claude                        # or cfork-relay codex in a trusted folder
```

Use `cfork-relay` in that project yourself too. Agents there are told to use it by that name. In their commands `cfork` is the relay build as well, so old notes and instructions still work. In your own terminal `cfork` is the ordinary one, which would replace the daemon with its own until the next step of an agent. `cfork-relay init --remove` takes it out again.

## Codex

`cfork-relay init` sets up Codex if it finds `codex` on PATH or a `.codex` directory in the project. Choose explicitly with `--codex` or `--no-codex`. Restart existing sessions after setup or a change of build.

- Review the project before trusting the folder. Codex will load its settings, rules and MCP servers. In a trusted folder, `cfork-relay codex` trusts just Clusterfork's hooks for that run.
- For plain `codex` or T3 Code, run `cfork-relay trust` once. Add `--folder` if you also want to trust the folder. `cfork-relay trust --undo` takes back the saved trust. Each build has its own `--always` choice. See [how trust works](../crates/cfork/README.md#once-and-for-all-and-in-t3-code).
- Run `cfork-relay doctor` to check the setup. If a Codex session has asked for changes without any hook events, Clusterfork refuses them and names the session in `doctor` and `status`. Check the folder and hooks, repair missing settings with `cfork-relay init --codex`, then restart Codex.

Alongside the hooks and rules for both command names, init adds a Bash startup file and a `cfork` MCP server to the project's `.codex/config.toml`. Keep the absolute paths out of commits. An existing `BASH_ENV` or a server already called `cfork` needs resolving first. The server's tools are approved by default. In Codex's workspace-write sandbox a shell can't reach the daemon's Unix socket. Use MCP or a patch there.

**A patch succeeds with a denial.** The PreToolUse hook asks Clusterfork to apply the whole patch. It then tells Codex “Done” and denies Codex's own write. Don't retry it. A conflict, a path outside the project, or a file ignored by Git stops the whole patch. For an ignored file use `cfork-relay write` or the MCP write tool.

**A single crashed or timed-out hook can let one `apply_patch` through.** Codex runs the original call if a hook fails or gives an invalid answer. It skips untrusted hooks. Codex itself can write the files without starting Bash. The missing-hooks warning detects a session whose hooks have never reported in. It can't catch every missed call.

## What an agent can do

| It wants to | It uses |
|---|---|
| apply a patch in Codex | `apply_patch` for one or more files, including adds, moves and deletes |
| change or write a file | `mcp__cfork__edit`, `mcp__cfork__write`, or `cfork-relay edit`, `cfork-relay write` |
| delete or move one | `mcp__cfork__delete`, `mcp__cfork__move`, or `cfork-relay rm`, `cfork-relay mv` |
| make a file that Git ignores, such as `.env` | `cfork-relay write`. It is not recorded, as it is not part of the work. Not in `.claude` and `.codex`: settings there can start programs |
| run something that changes files | `cfork-relay run -- <command>`: on a copy of everybody's work; what differs afterwards is taken over as the agent's |
| commit an edit that another agent has not committed yet | `cfork-relay land --with e10 --ask -m "..."`. The other one agrees with `cfork-relay give e10 --to <agent>`. Both work as in the ordinary build |
| build or test | `cfork-relay check merged -- <command>`, as before |

Claude Code's Edit, Write, MultiEdit and NotebookEdit are refused for files of the project. Shell commands run in a mount namespace of their own. The read-only mounts hold for whatever they start, too.

The relay leaves `.git`, paths outside the project and existing Git-ignored files and folders writable. With a `Cargo.toml` it creates `target` if Git ignores that directory. Codex's own sandbox can restrict these paths further. In workspace-write it protects `.git` and `.codex`.

## Testing

Besides `--bins`, the suites for this build are `relay_confine`, `relay_request`, `relay_codex`, `giving`, `reservation` and `shared_checks`. Run `cargo test -p cfork --features relay --bins --test relay_confine --test relay_request --test relay_codex --test giving --test reservation --test shared_checks`. The others use native edits, which are refused here.

## Sharing checks

Choose a repeatable, non-interactive full check. For a project where `pnpm check` and `pnpm test` cover it, run these commands in the checkout.

```sh
git config --local cfork.sharedCheck 'pnpm check && pnpm test'
cfork-relay init
```

- **While editing**, use `cfork-relay check --mine --quick -- <command>` for focused checks. Run any tests you add or change. Lint new or substantially rewritten tests if the project has a linter.
- **To commit**, go straight to `cfork-relay land --shared <branch> -m "…"`. It tests exactly the proposed commit, including prerequisites, and commits only on success. Unrelated unfinished edits stay out. Keep `--shared` on retries and with `--after`. Skip a separate full check on merged.
- **To check without committing**, use `cfork-relay check --shared --brief`. It can join a running check on merged and reports the tested tree. `--brief` shortens the output and preserves the exit status. Use `--current` to require the current tree, HEAD and environment.
- **Without a shared command**, run `cfork-relay check merged -- <command>` and use ordinary `cfork-relay land`. A configured `cfork.test` runs on the proposed commit.

Before a shared check of merged takes its copy, it gives a recently started `cfork-relay run` up to three seconds from the start of that command to publish changes. This helps a short generator finish updating files after a schema change. A longer command can still finish after the snapshot. Quick checks and `--join-only` do not wait for generators.

Tests run in copies with the agent's read-only project lock. Use `cfork-relay run` to bring changes back. The [shared check settings](../crates/cfork/README.md#sharing-checks) also apply here. A configured validator defaults to two slots. `init` can suggest overlap and a temporary directory on Linux without changing local settings.

## When several agents land

While `cfork-relay land` runs a test, it reserves the next commit. If your command says **queued to land**, you can go on working. It will land the requested edits in its turn and send you the result. Check with `cfork-relay status` or call it off with `cfork-relay land <branch> --cancel`. The [queue and test timeout](../crates/cfork/README.md#when-several-agents-land) work as in the ordinary build.

If the shared validator is safe to repeat and run in parallel, `git config --local cfork.sharedOverlap true` lets it start testing the next proposed commit in a spare slot. Other test commands require `cfork.mergeTrain true`. The [experimental parallel merge train](../crates/cfork/README.md#experimental-parallel-merge-train) uses separate copies with the same read-only project lock. It checks the parent commit and tree again before accepting an early result. Set `cfork.mergeTrain false` to disable early landing tests.

## Limits

- Linux with user namespaces. For Codex use Bash. With the project settings loaded, Bash runs the lock through `BASH_ENV` even if a hook fails. If the lock can't start the command stops. The hook also checks for a missing or changed lock file.
- Don't override `BASH_ENV` or select a different shell. In codex-cli 0.177.4 a login command with `shell="/bin/sh"` happened to inherit the lock from an outer Bash that loads a shell snapshot. A non-login command ran `sh` directly and bypassed it. The hook sees the command text without the shell choice. Zsh hasn't been tested.
- `sudo` does not work in an agent's commands.
- They can empty an ignored folder, but not delete or rename it: it is a mount of its own there.
- Repositories inside the project, such as submodules, are read-only for them too.
- Only the person can run `init` and `eject`, and an agent's command can't start the daemon: the next step of an agent does.
- A new ignored folder can't be made in the project by a plain command. Build in a copy, with `cfork-relay check`.
- A program that puts files beside an ignored one can't do that in a folder of the project. SQLite does when it writes a database. Let it work outside the project, then `cfork-relay write data/dev.db < copy.db`.
- The check limit covers `cfork-relay check` and landing tests. Commands run directly in a shell or through `cfork-relay run` can still compete for CPU and memory.
- `cfork-relay rm` and `cfork-relay mv` don't take ignored files.
- What you type after `!` in Claude Code is read-only as well.
- Tools of other MCP servers are not stopped from writing files. Such a change is put down to the agent whose call was running, as in the ordinary build.
- Agents request edits without asking you, whatever the permission mode. This includes patches made by the Codex hook before Codex's own approval step. `cfork-relay run` follows your rules for commands.
