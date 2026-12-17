---
name: clusterfork
description: Work in a folder that other coding agents are editing at the same time (set up with `cfork init`). Use when you share a worktree under Clusterfork, get a [clusterfork] note, or want to commit, test or run the app there.
---

# Sharing a folder with cfork

Notes starting with `[clusterfork]` tell you what others changed. Trust them and don't re-read files to check. `To do:` needs you, `No action needed:` doesn't.

**Before you start**
- `cfork status`: who is here, on what, and what is broken.
- `cfork tell all "..."`: what you are about to do, and which files or names. Do this before a rename or a change to something shared, not after.
- To start a Codex here, use `cfork codex exec "..."`. Plain `codex exec` silently leaves out hooks that nobody has reviewed, and then it gets no notes.

**While you work**
- Something broke that you didn't touch: `cfork why <file>:<line>` first. Its author may be halfway through.
- Somebody's half-finished work stops your build or tests? Don't wait: `cfork check --mine -- <command>` runs on your work and what it needs, without what others have not finished. Also good for "is it me or them?": if it fails, it says whose the lines are, and whether something missing is in work that was left out. `--with <branch or file>` takes that along, finished or not. Without `--mine`: on everybody's.
- A clash: settle it before anything else. Edit the lines so that both intentions hold, or `cfork yield <id>` if theirs is enough.
- Format only files you changed. Never run a formatter or codemod over the whole project unannounced.
- No `git stash`, `reset --hard`, `checkout .` or `commit`: they would hit everybody's work.

**Running the app**
- `cfork dev --list` first: there may be a server already. Otherwise `cfork dev merged -- <command>`.
- Programs that are compiled work the same: `cfork dev merged -- cargo run`, `-- go run .`, `-- ./build/app`, or `--build 'make app' -- ./app`. It builds and starts them again after each change, so don't do that by hand.
- `cfork dev merged --own <database file> -- <command>` before you change or delete data. The log covers files, not databases.

**Committing**
- `cfork land --dry-run`: what the commit would contain, whose lines come along, what is left out.
- Builds on somebody's uncommitted lines? `cfork land --after <agent> -m "..."` lands by itself after theirs. You may end your turn; the result comes as a message.
- `not landed: it uses what is not committed yet`: your code needs somebody else's. Run the command it names, mostly `cfork land --after <agent>`. Add `--lacking` only if you have looked and your code works without that; don't use it to get past the message.
- `Perhaps it needs this too`: something of that name is in a private attempt of somebody else, and cfork can't tell whether it is meant. It doesn't stop the landing.
- `it uses what is hidden`: your code needs work that was taken out of the folder. If the message says that this is for the person or another agent to decide, ask them, and don't run `cfork unhide` yourself.
- `cfork land -m "..." --test "<command>"` tests exactly the files to be committed and reserves the next commit while it runs.
- If `cfork land` says `queued to land`, wait for the result message before reporting a commit. You can keep working or end your turn. Later edits stay out. `cfork land --cancel` calls off your queued request.
- Subagents have branches of their own, `<agent>/helper-2`. `cfork land` run by one commits its own work, also from a script; run by you, only yours. If `cfork` says that it is not clear which agent runs it, nothing was done: run `cfork` itself as your command, not in the background. `--with-subagents` takes theirs along, also with `check`, `diff` and `hide`.
- Only one file stands in the way, such as a shared README? `--without README.md` commits the rest now.
- What you were asked to do is done already, in uncommitted edits of somebody who isn't through yet? Don't write it again and don't wait in a loop. `cfork why <file>:<line>` names the command: `cfork land --with e10 --with e11 --ask -m "..."` asks for these edits and lands by itself once you have them. You may end your turn.
- Asked for edits of yours? If they are whole, run the `cfork give e10 e11 --to <agent>` from the note. It commits them, and you go on with the rest. If not, tell it why.
- A file of yours is listed as left out: add `--with <file>`. Only if it really is yours.
- Land small pieces often. Others may be waiting for them.

**At the end**
- Run the checks on everybody's work, land, and tell the others if they have to know.
