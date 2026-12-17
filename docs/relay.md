# The relay build

A test build in which an agent can't change the project itself. It asks `cfork-relay`, which makes the change in its name. The ordinary build finds out afterwards whose a change was, and for shell commands that can be a guess. Here there is nothing to guess: what did not come as a request is the person's.

## Try it

```
scripts/install-relay.sh      # builds it and installs it as `cfork-relay`, beside `cfork`
cd <a project>
cfork-relay init
claude                        # sessions that were running have to be started again
```

Use `cfork-relay` in that project yourself too. Agents there are told to use it by that name. In their commands `cfork` is the relay build as well, so old notes and instructions still work. In your own terminal `cfork` is the ordinary one, which would replace the daemon with its own until the next step of an agent. `cfork-relay init --remove` takes it out again.

## What an agent can do

| It wants to | It uses |
|---|---|
| change or write a file | `mcp__cfork__edit`, `mcp__cfork__write`, or `cfork-relay edit`, `cfork-relay write` |
| delete or move one | `mcp__cfork__delete`, `mcp__cfork__move`, or `cfork-relay rm`, `cfork-relay mv` |
| make a file that Git ignores, such as `.env` | `cfork-relay write`. It is not recorded, as it is not part of the work. Not in `.claude` and `.codex`: settings there can start programs |
| run something that changes files | `cfork-relay run -- <command>`: on a copy of everybody's work; what differs afterwards is taken over as the agent's |
| commit an edit that another agent has not committed yet | `cfork-relay land --with e10 --ask -m "..."`. The other one agrees with `cfork-relay give e10 --to <agent>`. Both work as in the ordinary build |
| build or test | `cfork-relay check merged -- <command>`, as before |

Edit, Write, MultiEdit and NotebookEdit are refused for files of the project. Its shell commands see the project read-only: they run in a mount namespace of their own, so it holds for whatever they start, too.

Still writable: everything outside the project, `.git`, and files and folders that Git ignores and that exist when the command starts. `target` is made if there is a `Cargo.toml`.

## Testing

Besides `--bins`, the suites for this build are `relay_confine`, `relay_request`, `giving` and `reservation`. Run `cargo test -p cfork --features relay --bins --test relay_confine --test relay_request --test giving --test reservation`. The others use native edits, which are refused here.

## When several agents land

While `cfork-relay land` runs a test, it reserves the next commit. If your command says **queued to land**, you can go on working. It will land the requested edits in its turn and send you the result. Check with `cfork-relay status` or call it off with `cfork-relay land <branch> --cancel`. The [queue and test timeout](../crates/cfork/README.md#when-several-agents-land) work as in the ordinary build.

## Limits

- Linux with user namespaces, and Claude Code. `cfork-relay init` refuses where the first is missing. Codex is not set up.
- `sudo` does not work in an agent's commands.
- They can empty an ignored folder, but not delete or rename it: it is a mount of its own there.
- Repositories inside the project, such as submodules, are read-only for them too.
- Only the person can run `init` and `eject`, and an agent's command can't start the daemon: the next step of an agent does.
- A new ignored folder can't be made in the project by a plain command. Build in a copy, with `cfork-relay check`.
- A program that puts files beside an ignored one can't do that in a folder of the project. SQLite does when it writes a database. Let it work outside the project, then `cfork-relay write data/dev.db < copy.db`.
- `cfork-relay rm` and `cfork-relay mv` don't take ignored files.
- What you type after `!` in Claude Code is read-only as well.
- Tools of other MCP servers are not stopped from writing files. Such a change is put down to the agent whose call was running, as in the ordinary build.
- Agents request edits without asking you, whatever the permission mode. `cfork-relay run` follows your rules for commands.
