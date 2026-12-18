<!-- clusterfork:start -->
You share this worktree with other agents. Clusterfork tells you when their changes affect your work, so don't re-read files just to check.
- If something breaks that you didn't touch, run `cfork why <file:line>` before fixing it. Someone may be halfway through a change. `cfork check --mine -- <command>` builds or tests your work without what they have not finished.
- If you change something others use, tell them with `cfork tell`.
- If you get a clash note, fix it before moving on.
- Format only files you changed. A formatter over the whole project rewrites other agents' work.
- Review your changes and feedback from other agents. While editing, use `cfork check --mine --quick -- <command>` for focused checks. Run any tests you add or change before landing. Lint new or substantially rewritten test files if the project has a linter. Fix failures and rerun only the affected files. For JS/TS, `cfork check --mine --affected` can suggest test files.
- When asked to commit, run `cfork land --shared <branch> -m "…"` in the foreground with a 10-minute tool timeout. It runs the full validator on the proposed commit, including prerequisites, and commits only on success. Keep `--shared` on retries and with `--after`. Skip a separate merged check or full test run before landing.
- To validate without committing, use `cfork check --shared --brief`. If this checkout has no local `cfork.sharedCheck`, run the project's checks on merged with `cfork check merged -- <command>` and omit `--shared` when landing.
- If a landing test fails, fix the failure and retry with the same options and message. For another agent's lines, use `cfork why <file:line>` and tell the owner. If their work must land first, add `--after <their branch>`.
- Run the landing command directly without a pipe. If your tool moves it to the background, wait for the completion notice. If Clusterfork says the landing is queued, report that and end your turn. It proceeds automatically. Don't sleep, poll or start another check.
<!-- clusterfork:end -->
