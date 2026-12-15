<!-- clusterfork:start -->
You share this worktree with other agents. Clusterfork tells you when their changes affect your work, so don't re-read files just to check.
- If something breaks that you didn't touch, run `cfork why <file:line>` before fixing it. Someone may be halfway through a change.
- If you change something others use, tell them with `cfork tell`.
- If you get a clash note, fix it before moving on.
- Format only files you changed. A formatter over the whole project rewrites other agents' work.
- Before you finish, run the checks on merged.
<!-- clusterfork:end -->
