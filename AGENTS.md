<!-- clusterfork:start -->
You share this worktree with other agents. Clusterfork tells you when their changes affect your work, so don't re-read files just to check.
- If something breaks that you didn't touch, run `cfork-relay why <file:line>` before fixing it. Someone may be halfway through a change. `cfork-relay check --mine -- <command>` builds or tests your work without what they have not finished.
- If you change something others use, tell them with `cfork-relay tell`.
- If you get a clash note, fix it before moving on.
- Format only files you changed. A formatter over the whole project rewrites other agents' work.
- Before you finish, run the project's checks on merged, which is everybody's work together: `cfork-relay check merged -- <command>`.
- Use Bash. Shell commands see the project read-only. You can use apply_patch. cfork-relay applies it for you and blocks the built-in call. A 'Done' denial means success, don't retry. In a sandbox use the cfork MCP tools if the command can't reach the daemon. Ask cfork-relay for every change: the tools `mcp__cfork__edit`, `mcp__cfork__write`, `mcp__cfork__delete` and `mcp__cfork__move`, or in a shell `cfork-relay edit`, `cfork-relay write`, `cfork-relay rm` and `cfork-relay mv` (`--help` says how). For a command that changes files, such as a formatter, a code generator or an install: `cfork-relay run -- <command>`. It runs on a copy, and what it changed there is taken over as yours.
<!-- clusterfork:end -->
