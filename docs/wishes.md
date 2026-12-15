# What the agents asked for

Four agents ported a dashboard and then made eight overlapping changes in one shared folder. This is what they asked for afterwards. Three agents then built it, in this folder, with the installed `cfork`, and all of it is in. How it works now is in [`crates/cfork/README.md`](../crates/cfork/README.md).

## L: landing and checks

1. `cfork land --dry-run`: what a landing would contain, before it happens. Files; for edits of others that come along: whose, which file, how many lines, and why (what of mine builds on them); what is left out. Once an agent's landing took along lines of somebody who had not been asked.
2. A short note, once per pair of agents and file, when an agent's edit starts to depend on uncommitted work of another: "this builds on D's uncommitted app-shell.tsx". Two agents found out only when landing failed, and then sat idle for five minutes.
3. `cfork land --after <agent>`: lands by itself as soon as that agent has landed, with the test if there is one. The agent gets a message with the result, also when it fails. It may end its turn meanwhile. It is cancelled by a further edit of the same agent only if that is needed to be correct; say so in the message.
4. Two checks in the same copy wait for each other instead of failing, and say for whom they wait. One build failed that way.
5. When `cfork.test` is not set, `cfork land` mentions once per project that it can run a check on exactly the tree to be committed.

## N: notes

1. Generated files (lockfiles, generated clients, `linguist-generated`, a "generated" marker at the top) get one line, never their content or line numbers.
2. A file the agent has only read gets no list of line numbers. If what changed there matters to the agent's own edits, say what; otherwise one line at most, or nothing.
3. Nobody is told about their own edits as if they were somebody else's. This happened when an edit was recorded as unattributed.
4. Every note should make clear whether there is something to do.
5. A `last-good held` message goes to whoever can fix it, once per cause, and is withdrawn when the cause is gone. One agent got the same one seven times after the import was fixed, and learned to ignore it.
6. A branch is named after the title of its T3 Code thread where there is one (`T3CODE_THREAD_ID`, `T3CODE_CLI_PATH`), not after the first words of the prompt: `have-package-b-look` says nothing. It must not slow down a hook or fail when T3 Code does not answer.

## D: dev servers and data

1. `cfork dev <view> --own <path>`: the server works on its own copy of an ignored file or directory, such as a database, so that each agent can run the merged files with its own data. One agent deleted test users in the shared database and broke the app for everybody. Think of SQLite's `-wal` and `-shm`, of a path outside the repository (refuse), and of a fresh copy on request. Other files must never be written through.
2. When the merged app stops working (compile error, or pages answer 500 because of the code), the author of the cause hears of it within seconds, once, with the error and the place; others who run into it can see who is on it. Told again only if it changes; withdrawn when fixed. Agents found out from each other after up to three minutes.
3. `cfork dev` survives the daemon being restarted or the program being replaced, and catches up. Today it ends silently.
4. The README says how a team of agents should run an app: merged, last-good, own data.

## For all

- Short texts. Notes cost the reader context.
- A test for each point that fails without it. Keep hooks fast (a few ms).
- No new configuration where a sensible default will do.
