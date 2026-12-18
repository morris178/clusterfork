# Clusterfork

*Everyone in the same worktree at once. On purpose.*

Spec sheet, draft 3, 2026-12-15. Exact engine rules, with examples: `docs/engine-semantics.md`, which wins over this file on details. Binary: `cfork`, written in Rust. Build status: see section 16.

## 1. Pitch and problem

**Pitch.** A version control layer that lets many coding agents edit one shared worktree and watch one running app update as they do. It records every edit with its author and what that author had seen, and computes everything else (merged tree, per-agent branch, snapshot, hot-reloading app) from that record.

**Problem.** Parallel agents today either get a worktree each and find their disagreements at merge time, after the context that would settle them is gone, or they share a directory and overwrite each other unseen. Clusterfork takes the second arrangement, the one its name describes, and makes it safe.

**Status tags**

| Tag | Meaning |
|---|---|
| **[D]** | Decided by the project's owner |
| **[P]** | Proposed in discussion, not confirmed |
| **[N]** | New in this spec: my fix for a hole in the model. Also unconfirmed |
| **[O]** | Open; see section 15 |

## 2. Goals and non-goals

Goals:

- One worktree that is always the merge of all agents' work **[D]**; each agent owns a soft branch **[D]**.
- Every file touch is recorded at once **[D]**. No write is lost and no write blocks on another agent.
- Hot reload is a major feature **[D]**: a dev server on any view updates whenever that view changes.
- No coordination workflow while editing: no merge step, resolver role, lock or claim **[D]**.
- Tested restore points **[D]**. Git in and out **[P]**.

Non-goals:

- Runtime isolation. Databases and processes stay shared, except that a dev server can have its own copy of ignored files (section 8).
- Semantic merging. Breakage is detected and routed, not merged away **[P]**.
- More than one machine. One daemon and one log give a total order of edits, and every rule below relies on it **[N]**.
- A merged tree that builds at every moment.

"No workflow" has one exception: landing is a deliberate checkpoint with gates (section 11).

## 3. Terms

| Term | Meaning |
|---|---|
| edit | One immutable change to one file, with author, branch and what the author had read |
| branch | The edits made for one task, owned by one agent at a time **[D]**; can be handed over **[P]**. A subagent is an agent and has its own, named below that of the agent that started it **[D]** |
| base | The Git commit everything sits on |
| view | A file tree computed from base plus a set of edits |
| merged | The view of all active edits |
| clash | Two edits that changed the same lines without either having seen the other |
| batch | A group of edits delivered to dev servers together |
| snapshot | A saved edit set that passed the test suite |
| land | Turn a branch into ordinary Git commits |

## 4. Data model [P, with N details]

A single append-only log. Views are pure functions of `(base, log prefix, edit set)`.

```
Edit {
  id      // position in the log; the total order
  author, branch
  file    // stable id; survives renames
  kind    // text | binary | create | delete | rename | mode
  seen    // (view, log position, own writes since) of the copy the author read
  ops     // [{ delete: [LineRef], insert: [lines], after: LineRef }]
  group   // harness tool-call id, if known
}
An op can also restore deleted lines under their old identity, and records what its author saw at that spot.
LineRef = (edit id, line index)   // a line is named by the edit that inserted it
```

Other log events: `hide`, `unhide`, `yield`, `snapshot`, `gate-result`, `land`, `base-move`, `handover` (edits that go to another branch; their author stays), `message`, `purge`.

Two things differ from "edits stored as text ranges" **[P]**:

- Lines are addressed by identity, not offset **[N]**. Offsets only mean something against one version, so "recompute without these edits" is undefined with them. Deleted lines stay as invisible tombstones and keep their position.
- Granularity is the line, for the prototype **[O]**.

Test and gate results are log events, so views that depend on them stay functions of the log **[N]**.

## 5. Computation rules

| Thing | Rule | Status |
|---|---|---|
| merged | base + every edit that is neither hidden nor dependent on a hidden edit; clash losers left out hunk by hunk | P |
| dependency | `e` depends on the edits that inserted any line `e` deletes or inserts next to, transitively | P, anchors N |
| branch view | base + the branch's edits + their dependencies | P |
| clash | `e1 < e2`, `e1` not in what `e2` saw (branches may be the same: an agent can write from an old copy of its own file), and either both delete the same line with different replacements, or one deletes a line the other inserts next to | N |
| winner | human, then upstream, then the lower id (the edit already in the file). The later agent is told at once and is expected to fix it with a normal edit | D |
| hide | A log event. Gives exactly the result of the target never having been made, judged on the recorded edits. Where that is impossible, a clash is reported, never a silent difference | D |
| unhide | The returning work counts as new: at a contested place it loses to whatever was written while it was away, human edits included. Nothing written in between: exact restore | D |

Details:

- Concurrent inserts at the same place are both kept, ordered by id. Not a clash.
- Identical concurrent changes are one change with several authors. Not a clash. It stays until the last of them is hidden.
- Putting a whole deleted block back restores those lines; it does not add copies.
- Two files never share a path. A file that can't have its path back is reported as a clash.
- The lower id wins so that merged never flips under agents who already read it; the loser just wrote, so it is the cheapest one to ask.
- A clash is settled by an edit to those lines whose author saw both sides, or by the loser running `cfork yield`. Until then the loser's text stays in its own branch view.
- Whole-file delete against a concurrent edit: the edit wins regardless of order **[N]**, unless the deleter is human **[D]**.

**Hole: dependencies are textual, breakage is semantic.** If B calls a function A added in another file, B does not depend on A by this rule, and B's branch view will not build. I can't fix that by computation over text. The spec therefore treats a branch view as "possibly incomplete" and requires tests on the exact tree before anything leaves the system (section 11).

**Write rule [P, base selection N].** When a process flushes a written file through mount `m`:

1. Pick the copy the writer worked from. If the harness says which, use that. Otherwise, of the versions `m` has read, use the one with the smallest line diff to the new content. If `m` never read the file, use the current version and flag the edit `blind`.
2. Diff the new content against that copy. Store the difference as ops on line identities.
3. Recompute, then look for clashes with edits made since that copy.

"Diff against the version B actually read" **[P]** is unknowable from the file system alone: a `grep` through the same mount reads the newest version even though the model is still reasoning from an older one. Smallest-diff is a guess; a harness adapter that reports the real copy is better and should exist.

**Example: stale write.** `price.py` in base:

```
3  for i in items:
4      s += i.price
5  return s
```

A and B both read it. A changes line 5 to `return round(s, 2)` (e7). B, still holding the old copy, rewrites the whole file with line 4 as `s += i.price * i.qty` and line 5 unchanged. Naively, B's write reverts A. Here B's copy is identified as base, the diff is line 4 only, and e8 replaces line 4. Merged has both changes. No clash; B is told its write came from an older copy and that e7 was kept.

**Example: true clash.** Both read base. A sets line 4 to `s += i.price * i.qty` (e7). B, not having seen e7, sets it to `s += i.price * i.quantity` (e8). Same line, different text: clash c1. e7 wins by lower id. Merged shows A's line, B's branch view shows B's, both are told on their next tool call. If B edits line 4 again after reading merged, that edit has seen both and settles c1.

## 6. Invariants

1. The log is append-only. `purge` (secrets) is the sole exception: it blanks an edit's text and keeps its id.
2. The same base, log prefix and edit set always give the same bytes.
3. No write is rejected or delayed because of another agent, and every written byte is recoverable.
4. An agent's edit never removes text its author had not read without a reported clash (`blind` edits are flagged). A human's can: the text leaves merged, stays recoverable, and is reported.
5. No view contains conflict markers or other text Clusterfork invented.
6. Every line in every view traces to one edit or to base.
7. A snapshot's tree is immutable and is the exact tree that passed.
8. Landing does not change the bytes of merged.
9. A change event is emitted for a file in a view if and only if its bytes in that view changed **[N]**.

## 7. File system

Views are separate paths, not one path that switches **[P]**. One mount per agent gives attribution, including for `sed` and formatters **[P]**.

```
<mount>/views/merged      read-write; default working directory
<mount>/views/<branch>    read-only in the prototype [O]
<mount>/views/snap-12     read-only
```

- An edit is made when a written file is flushed or renamed into place, not per `write()` call **[N]**. Save-by-rename is treated as an edit to the target.
- Reads are recorded per mount and file. Kernel caching must be off for tracked files or reads go unseen; cost unmeasured.
- Ignored paths (`.gitignore`) are not logged. Each view gets its own copy on first use **[N]**, because `node_modules` must match that view's lockfile.
- Renames follow the file id. Binary files are whole-file edits; concurrent ones clash.
- Subprocesses are attributed by the mount they run in. A process that writes through another agent's mount path is misattributed.
- A hidden branch works in its branch view, writable **[N]**. `cfork try --hidden` starts a branch that way: a private attempt, for competing solutions that must not see each other, with no worktree.
- In version two, a hidden branch's mount serves that view. Otherwise its agent would be editing a tree that lacks its own work. Hide then amounts to an instant private worktree, and unhide is a recompute under the rules above.

## 8. Hot reload [D as a major feature; the design below is P and N]

**What you get [P].** A dev server can run on any view. On merged it shows everyone's work live. On a branch view it shows that branch plus its dependencies, which is not quite "one agent's work alone", and by the hole in section 5 it may not build when merged does. Snapshot views never change.

**What triggers a reload.** Invariant 9: bytes changing in the view, whatever the cause. That covers other agents' edits, hide and unhide, a clash settling, a base move. It also excludes some things the proposal listed: landing does not reload merged (invariant 8), though it does change other branches' views, and a clash settling in the winner's favour changes nothing.

**How unmodified dev servers get events.**

| Option | Works with unmodified Vite/Next | Sees computed changes | Exact batches | Cost |
|---|---|---|---|---|
| Native watcher on the FUSE mount | Yes | No | No | None |
| Polling | Yes, by config | Yes | No | CPU, latency, a stat storm through FUSE |
| Dev-server plugin | No, one per framework | Yes | Yes | Upkeep |
| Served directory: a real directory Clusterfork writes | Yes | Yes | Nearly | Disk, one more copy |

On the first row, from memory and **unverified**: inotify on a FUSE mount reports operations that pass through that mount in the kernel. It does not report changes the daemon makes to what the mount shows, and FUSE cache invalidation does not raise inotify events. So a watcher on agent A's mount misses B's edits made through B's mount, and misses every recompute. A single shared mount would fix the first and not the second. I have not checked FSEvents on macOS.

**Recommendation for the prototype: served directories [N].** `cfork dev <view> -- <command>` materialises the view into a real directory, runs the command there with its own `PORT`, and keeps the directory current. Clusterfork is the only writer of tracked files in it, which is the precise form of "Clusterfork is the source of change events". Files whose bytes did not change are not rewritten. Reads are native speed and each view has its own build cache. Tracked files are read-only there; dev tools that generate tracked files will complain.

**Batches [N].** No one declares a batch. A batch is:

- all edits from one tool call, closed when the call ends or after 300 ms without a write inside it;
- for writers with no harness (the human's editor), edits within 50 ms of each other;
- one computed event (hide, unhide, base move, yield), however many files it touches.

A batch is written to the served directory file by file, each by atomic rename. It is not atomic across files; the window is milliseconds. Whether Vite and Next coalesce such a burst into one update is **unverified**. A plugin could make it exact later.

Tool-call batches do not solve the larger problem: an agent's multi-file change spans several tool calls with thinking in between, so the app is half-changed for seconds or minutes.

**Broken intermediate states [N].** Merged stays strictly all active edits; that is not negotiable without breaking the model. The alternative is a second computed view, `last-good`:

- It holds an edit set. When a batch arrives from branch `b`, try the current set plus all of `b`'s held batches. Run a fast gate (parse or type check, configurable). Pass: advance. Fail: hold `b`'s batches and tell `b`, once per cause; take that back when the batches pass. If everybody's work passes together, it all goes in, even where single branches failed.
- Other branches keep advancing unless they depend on held edits.

So a branch in mid-change is held back alone, and the gate decides where a multi-call change ends. I reject the simpler "serve the last state of merged that compiled": with several agents, one broken branch would freeze everyone's app, and an agent checking its own change would be looking at a stale one. Snapshots are the same mechanism with a slower gate.

`last-good` costs a gate run per batch. The prototype serves merged strictly, measures how often reloads break, and runs `last-good` beside it from the same log **[D]**. Recorded logs are also replayed through both for a like-for-like comparison.

**Own data [N].** `--own <path>` gives a server a private copy of an ignored file or directory, kept per agent and view. The served directory then stays after the server has ended, with nothing but that data in it. No file of the project is ever linked into a served directory, so a server cannot write through to one, unless it is given a full path; those in `.env`, the environment and the command are pointed to the copy.

**A broken app [N].** `cfork dev` reads its server's output for errors with a place and for pages that answer with a server error, and after each publication asks for the pages in use. It keeps a list of what is broken now and sends that to the daemon whenever it changes. A list instead of events, so that a restart of either side loses nothing. The daemon looks for the cause in this order: the author of the line, if it was written since the page last worked; authors of other changes to that file since then; authors of anything since then; without such a position, the author of the line and whoever published right before the error. Changes that have landed are nobody's. Each cause is told once (`Core::raise`) and taken back when the page works again. Errors that only a browser shows are known if the framework prints them; they are over when a later publication does not bring them back. Hydration warnings are ignored. An error on a server with `--own` goes to its owner, and to the author only if no shared server runs that would show it.

**Programs that are built [N].** Without hot reload a change needs a build and a start. `cfork dev` recognises the usual commands (`cargo run`, `go run`, a path below a build directory) or takes `--build`. It builds in the served directory and publishes nothing meanwhile, so a build sees one moment. The running program is replaced only after a build that worked, and only if the result is another one by content. Errors of the compiler and crashes are entries in the list of what is broken, with the last position that could be built, or whose program worked, in place of the page that last worked.

**A server outlives the daemon [N].** It reconnects and gets the whole view again, or for `last-good` the log, of which it replays what is new. If the program has been replaced, the process executes the new one and hands over the child's process id, the pipes and the lock. Only the program in the place it was started from counts as new.

**Limits.** Keeping app state across a reload is the framework's job. Ports are per served directory, and so are ignored files. Many agents on merged can cause reload storms: batches arriving within a minimum interval (default 250 ms, **[O]**) are combined, and config or lockfile changes that force a full restart are flagged to their author. An install runs beside the publications and holds back only what needs it **[N]**.

## 9. Agent interaction

Agents work in merged by default **[P]**. An agent may change another's code; the edit goes in its own branch and the other is told **[P]**.

Notes arrive with the agent's next tool call **[P]**. A file system cannot deliver them without writing into files, which invariant 5 forbids, so Clusterfork needs a harness hook that appends notes to tool results **[N]**. Recipients: agents with unlanded edits on or depending on the changed lines, plus authors named by a check or reload error. "Has read the file" **[P]** is too broad to use alone.

```
[clusterfork] 2 notes for agent-b (branch checkout-qty)
 clash c1   src/price.py:4   your edit e8 lost to e7 (agent-a, 40 s ago).
            Merged shows theirs; yours is kept. Edit the line to settle, or `cfork yield c1`.
 check      src/cart.py:31   new type error since e7: Item has no attribute `qty`.
            Involved: you (wrote line 31), agent-a (changed Item in e5).
```

**What a note looks like.** Built differently from the example above, after a trial in which agents could not tell what asked for something: the parts are `To do:`, messages, and `No action needed:`. A changed definition is something to do for those whose edits use it. Generated files get one line. Of a file the reader edits, it hears of changes near its own lines and of definitions they use. A change only elsewhere there brings nothing, and doesn't count as seen either. A file that was only read brings definitions that the reader's own files import, also if they begin to import one that has changed since it was read, and nothing else. That a file was moved or deleted concerns those who edit or import it. A new file is named and not quoted, if the reader's own files import from it already. Otherwise only if it has proven to be a shared helper: not committed yet, in a folder such as `lib` or `utils` that the reader imports from, and imported by at least two other branches. Replayed on a run with 12 agents, that picks 8 files, where naming each new one gave over 100 useless notes. In prose, markup and comments a plain word such as "format" counts as a name only if it is written as code. An unattributed edit keeps the names of the agents whose commands may have made it, and those are not told of it as somebody else's.

**Problems that last [N].** Work held by `last-good`, and whatever else is broken until somebody fixes it, is one entry per cause: told once to those who can fix it, again only if it changes, dropped if it is over before they read it, and answered with one line if it is over afterwards.

**Semantic breakage [P].** Type checks and affected tests run continuously on merged. Errors that are new since the previous run go to the authors of the edits between the two runs and of the lines named **[N]**.

**Presence [D].** When an agent is at work in a file it has edited, the note lists branches with unlanded edits in it from the last few minutes, once per file. One that only reads it hears nothing. This is a claim computed from the log: it informs and never blocks. Section 13 says why it is here.

**Changes are pushed, not polled [D].** When lines an agent's work touches or depends on change, the note carries the changed lines, so the agent need not read the file again. Large changes get one line. Several changes to one spot are combined.

**Agent instructions [D].** `cfork init` adds this to `AGENTS.md` / `CLAUDE.md`, and keeps it short:

> You share this worktree with other agents. Clusterfork tells you when their changes affect your work, so don't re-read files just to check.
> - If something breaks that you didn't touch, run `cfork why <file:line>` before fixing it. Someone may be halfway through a change. `cfork check --mine -- <command>` builds or tests your work without what they have not finished.
> - If you change something others use, tell them with `cfork tell`.
> - If you get a clash note, fix it before moving on.
> - Format only files you changed. A formatter over the whole project rewrites other agents' work.
> - Review your changes and feedback from other agents. While editing, use `cfork check --mine --quick -- <command>` for focused checks. Run any tests you add or change before landing. […]
> - When asked to commit, run `cfork land --shared <branch> -m "…"` in the foreground with a 10-minute tool timeout. It runs the full validator on the proposed commit, including prerequisites, and commits only on success. […]

The last lines depend on the checkout. With a local `cfork.sharedCheck` they say to land with `--shared` and to validate with `cfork check --shared --brief`. Without one, they say to run the project's checks on merged with `cfork check merged -- <command>` and to land with `cfork land`. `crates/cfork/src/init.rs` has the whole text.

## 10. Human CLI [P]

| Command | Does |
|---|---|
| `cfork status` | Branches, open clashes, failing checks, last snapshot |
| `cfork why <file:line>` | Edit, author, branch and what it replaced |
| `cfork tell <agent> "..."` | Message delivered as a note |
| `cfork check --mine` | Run checks on your branch view and what it uses of others' finished work: "is it me or them". `--with <branch\|file>` adds what is not finished. Says whose the lines are that a failed command names, also in a terminal, where the command gets a pseudo-terminal and a session of its own, with the settings of both kept the same **[N]** |
| `cfork hide <branch\|edit>` / `unhide` | Shows what else goes with it first |
| `cfork yield <clash>` | Withdraw the losing edit **[N]** |
| `cfork try --hidden` | Start a private attempt **[N]** |
| `cfork dev <view> [--own <path>] [--build <cmd>] -- <cmd>` | Dev server on a served directory, or a program that is built there, with data of its own **[N]** |
| `cfork check --shared` | Run or join the project's full check (`cfork.sharedCheck`) on merged **[N]** |
| `cfork snapshot` | Snapshot now. Not built: `cfork dev snap-e12` freezes merged after an event |
| `cfork give <e12>… --to <branch>` | Hand uncommitted edits to another agent, which lands them **[N]** |
| `cfork land <branch>` | To Git. `--dry-run` only lists, `--after <agent>` waits for another landing. Stops if unattributed edits would be left out: `--with <file>` takes them along, `--leave` does not. `--with <e12> --ask` asks another agent for an edit of its and lands once it was given. Names files of the person that it leaves out. Refuses work that uses what others have not committed or what is hidden, unless `--lacking`. `--all` takes everybody's work and refuses while others are in the middle of a turn, unless `--unfinished`. `--with-subagents` does the same for one agent and those it started. `--shared` tests the proposed commit with `cfork.sharedCheck` |

The human is an author and wins clashes **[P]**.

## 11. Snapshots and landing

**Snapshots [D that they exist; P/N how].** Run on demand and when edits go quiet, against a frozen log position so agents keep working **[P]**.

Hole: with several agents in mid-task, merged is rarely green and rarely quiet, so "snapshot when tests pass" may never fire. A snapshot is a saved edit set, so it need not be all of merged **[N]**: test the frozen merged; on failure, retry leaving out each branch changed since the last snapshot, with its dependents; save the largest passing set. Cost is one suite run per candidate **[O]**.

**Landing [P].** The land set is the branch plus its dependencies. Rules **[N]**:

- Tests run on base + land set exactly, not on merged.
- A branch with an unsettled clash does not land **[O]**.
- If the set includes other branches' unlanded edits, they are named as co-authors and told **[O]**.
- Afterwards base moves to the new commit and those edits fold into it. Merged is unchanged.
- `--dry-run` names the files, every line count of others in the set with the edits that build on them, and what is left out **[N]**.
- An agent is told once per branch and file when an edit of its own starts to depend on another branch's unlanded edits **[N]**.
- `--after <agent>` fixes the branch's own edits at that moment and lands them, with what they then still build on, once that agent has landed and none of its unlanded edits are in the set. Later edits of the branch neither join nor cancel it **[N]**.
- **Handover [N].** An uncommitted edit counts as the work of its author's branch until that gives it to another one. Then all that asks whose work it is, such as the land set, needs, clashes and waiting landings, means the receiver, and all that asks who wrote it still means the author, as do the log and the commit, which names both. The engine knows nothing of it, so the files stay the same.
  - Only the branch that has an edit gives it, a receiver only back to the author. The person may give all. The edit of an agent that is gone needs no consent: `--with <e12>` commits it.
  - Given edits are closed under two relations within the giver's uncommitted work: what they build on, and what has changed their lines since. The refusal names the whole set. Later edits that only build on them stay behind, and depend on the receiver's landing.
  - Not given are hidden edits, those on the losing side of an open clash, and anything to a branch that is hidden or has nobody left to land it.
  - As the engine hides a branch by its author, neither of the two branches can be hidden while a given edit of it is uncommitted.
  - `--ask` is a landing that waits, like `--after`, but for edits instead of a commit. Its checks run when it is asked for, so nobody is asked in vain. It ends without a commit if the edits are committed or given to somebody else, or their agent is gone; the asker is told.
  - A landing whose edits are given away during its test starts again without them.
- Landing everybody's work is refused while an agent with unlanded edits in it is in the middle of a turn: only that agent knows whether its files are whole. Confirmed with a flag **[N]**.
- A directory made for a check or a landing is used by one command at a time **[N]**. All landings with a test share one.
- A landing with a test reserves the next Clusterfork commit before exporting the tree. Other landings, including untested ones and `--all`, queue their current edits and report the result like `--after`. The oldest ready request goes first. Neither `--after` nor `--ask` takes a turn before it is ready.
- Failure, cancellation, process death or timeout releases the turn. The default limit is 1800 seconds including retries, set by `cfork.landTimeout`. The daemon keeps foreground reservations in memory. The queue survives a restart and an active background worker keeps its turn.
- A change of HEAD by Git stops the obsolete test and starts a new attempt on the new base. The last check of HEAD and the conditional ref update still apply. The limit is ten attempts including retries for hidden or transferred edits.
- A name means one branch, also that of an agent with subagents. The group is asked for **[D]**.
- What a set uses of others' work is found by a light scanner, without a parser or a compiler: imports are followed to files in JavaScript, TypeScript, Rust, Python and Go, with names compared only where that fails, in other languages, and for members, whose types are unknown **[N]**. If a checked command says that a name or module is missing and others' uncommitted work has it, that is said with the command that includes it. It is not run again by itself, as it may have side effects **[D]**.
- What the set uses and does not contain is named. If the name or file is not in the commit at all, the landing is refused before its test, for agents, subagents and the person alike: whoever asks, HEAD would be broken. The refusal says whose it is and how to go on: `--after`, the group in one commit, or the author's work first if they are gone. `--after` is not suggested, and not accepted, where the other uses this branch's work as well. Needs are found without compiling and may be wrong, so `--lacking` commits anyway **[D]**.
- The same holds for what is hidden, be it a branch, a single edit, what builds on either, or a private attempt, and for `--all`. The refusal says who hid it. Only they, whoever started them and the person are given `cfork unhide`; everybody else is told whom to ask, and that an agent doesn't undo a person's hide **[D]**. Of a private attempt it names the branch and the file, as `status` does, and the name that the asker's own code has. Nothing else of it is told, and a member that only has the same name there is uncertain.
- What is hidden between the preparation of a landing and its end isn't committed: the landing starts again without it. One that waits for a hidden branch goes on waiting, and the asker is told once.
- cfork takes no closer look at the code than that: types, signatures and what macros make are for the project's own compiler and tests, which `check` runs on exactly what would be committed, and `land` too once `cfork.test` is set. cfork says whose the work is that they find missing **[D]**. `crates/cfork-lab`, which is in no release, compares what cfork finds with a closer look at the history of any repository.
- A landing that waited is looked at again when its time comes. If it still lacks a third one's work, it is not landed, and whoever asked is told **[N]**.

**Base moves [N].** Upstream changes enter as edits by author `upstream`, written against the old base, under the ordinary rules.

## 12. Failure cases and limits

| Case | Behaviour |
|---|---|
| Hide a branch others built on | Dependents hidden too; listed first; their authors told |
| Wrong guess of the copy a writer used | Extra or missing clashes; never loses bytes |
| Hot files | Dependency sets grow towards "everything"; branch views converge on merged. Unmeasured |
| Secrets | Ignored files are never logged; `purge` for the rest; the log is local and landing squashes |
| Log growth | Landed edits fold into base; unbounded only for work that never lands |
| History noise | Per-touch edits exist only in the log; Git sees squashed commits |

## 13. Prior art

| | What it does (as checked) | Clusterfork differs by |
|---|---|---|
| [AgentRoom](https://arxiv.org/html/2608.23740v2) | CRDT workspace plus claims and messages | No claims; attribution and notes derived from the log |
| [GitButler](https://docs.gitbutler.com/ai-agents/parallel-agents) | Several agents in one directory with per-branch commits; docs say it is not runtime isolation | Edit-level record of what each author saw; computed views |
| [Zed Delta / DeltaDB](https://delta.dev/deltadb) | Public beta; edit-level CRDT tracking; isolated worktrees by default | Shared merged tree by default. Closest prior art |

AgentRoom is evidence against part of this design. Its authors credit coordination, not merging; uncoordinated parallel merging scored below a single agent; quality peaked at two agents. Clusterfork drops claims, which is the thing they credit. The counterweight is thin: the study is small, mostly one TypeScript project, and the gain from the coordination tools alone was not statistically conclusive. Clusterfork's bet is that seeing edits live, plus presence notes, does the work of claims without the blocking. That is untested, so the prototype tests it directly.

## 14. Smallest useful prototype

**In.** Line-granular log; write rule; clashes; merged and branch views; notes and presence through harness hooks; `status`, `why`, `check --mine`, `hide`, `dev`; `last-good` with a configurable fast gate; served directories for any view; landing as a plain squash.

**Out.** FUSE, automatic snapshots, binary files, base moves. Agent file tools go through a shim that knows exactly what the model read; shell writes are found by scanning after each shell call. When two agents' shell calls overlap, a scan cannot tell who wrote what, so those edits are flagged `unattributed` and counted; stale shell writes can also overwrite work before the scan sees it. Without FUSE, invariants 3, 4 and 6 therefore hold only for writes through the shim. This defers the virtual file system to version two **[D]**: it is the main engineering risk and separable from the question of whether the idea works.

**Trial.** One real repository with a test suite and a dev server; 20 bundles of 3 to 4 parallelisable tasks; hidden acceptance tests. Arms: one agent; N agents in Git worktrees with an agent merging; Clusterfork with presence notes; Clusterfork without. Thresholds are placeholders to fix before running.

| | Success | Kill |
|---|---|---|
| Acceptance pass rate | At least equal to worktrees | Below the single agent, or 10 points below worktrees |
| Wall-clock per bundle | 20% under worktrees | Slower than worktrees |
| Tokens per passing bundle | Within 1.2x of worktrees | Over 1.5x |
| Silently lost edits | 0 | Any |
| Missed reloads (bytes changed, no update within 5 s), across agent edit, hide, unhide, yield | 0 | Any that survive a fix attempt |
| Edit-to-visible latency against the same dev server on a plain directory | p95 at most 150 ms added | p95 over 500 ms added |
| Broken reloads (error or full reload where the final state is fine) against the same edits replayed on a plain directory | Reported for strict and `last-good`; decides the default | Agents or the human stop using the live app |

## 15. Decisions

Settled 2026-12-14 **[D]**:

| Decision | Outcome |
|---|---|
| Virtual file system | Version two. The prototype uses MCP file tools plus real directories |
| Presence notes | Included; trial runs with and without |
| Live view | Build both strict merged and `last-good`, and compare |
| Clash winner | First edit stays; the later agent is told and fixes it. Human edits and deletes win |
| Hide | As if never made, or a reported clash |
| Unhide | Returning work counts as new and loses to what was written meanwhile |
| Yield | Undone when the winner is hidden: without it there would have been nothing to yield to |
| Put back | Only a whole deleted block counts as put back. Part of one is new text; if hiding the deletion then shows lines twice, that is a reported clash |
| Paths | First holder keeps the path, every other claim is a reported clash. A lost move stays at its old path if that is free. Lost claims don't revive by themselves |
| Settling | Only the losing branch, a human, or an agent that was shown the clash can settle it. A formatter can't |
| Runtime check | Raw bytes of every write are stored. Each write is checked against the result; a mismatch keeps the bytes and reports a clash |
| Own use | From step 4 on, Clusterfork is developed with an installed, fixed version of itself; finished work lands in Git often |
| Language and command | Rust, one binary, `cfork` |
| First host | T3 Code; integration is a requirement |

Still open. Work proceeds on the recommendation until it is decided:

| # | Decision | Recommendation |
|---|---|---|
| 1 | Dev servers: served directory, plugin or polling | Served directory; a Vite plugin later for exact batches |
| 2 | Dependencies per edit or per branch | Per edit; rely on the land-time test for coherence |
| 3 | Landing with others' unlanded edits in the set | Allow if tests pass on the exact tree; name co-authors |
| 4 | Unsettled clash at landing | Block, as a failing land-time test does |
| 5 | Line or character granularity | Line |
| 6 | Snapshot search | Leave-one-branch-out, capped; otherwise record red |
| 7 | Writable branch views | Only while hidden |
| 8 | Reload coalescing interval | 250 ms; tune from the storm data |
| 9 | Own log or DeltaDB underneath | Own log in SQLite for the prototype; DeltaDB not evaluated |
| 10 | Trial thresholds (section 14) | Placeholders; agree on them before any run |

## 16. Implementation

One binary, four roles: daemon (owns the log, computes views, writes served directories), CLI, MCP server (`read`, `edit`, `write`, so the copy each agent read is known exactly), and harness hook handler (scans after shell calls, delivers notes). Git is used only for the base and for landing.

| Step | Contents | Status |
|---|---|---|
| 1 | Core engine: log, views, dependencies, clashes, hide. Pure, no disk or agents. Property-tested against section 6 | Built. Hide was implemented twice (GPT-6.3 Astra, Claude Opus 5.5), and Astra's chosen. Findings that are still open are ignored tests in `crates/cfork-core/tests/` |
| 2 | Daemon, SQLite log, CLI | Built |
| 3 | `cfork dev` with strict and `last-good` views | Built |
| 4 | MCP server and Claude Code hooks; two T3 Code threads in one project, with `cfork init --t3` (section 17) | Built |
| 4b | Codex hooks, with the same notes as Claude Code. What differs is in the [manual](../crates/cfork/README.md#codex) | Built |
| 4c | `cfork ui` | Not started |
| 5 | Landing, then the trial | Landing built. Three rounds with three or four agents done, without the comparison arms of section 14 |

## 17. T3 Code integration [D as a requirement; design P]

T3 Code is the first host Clusterfork must work well in: several threads of one project share one merged tree. Checked against the T3 Code source at `a302be94` (2026-12-14). Its CONTRIBUTING file rules out outside PRs for features, plugins and source control methods, so everything here uses existing extension points and needs no change to T3 Code.

| Need | Mechanism |
|---|---|
| Shared tree | Threads run in the project folder (`"defaultThreadEnvMode": "local"` in `t3.json`), which is merged. No worktree per thread |
| Identity | `T3CODE_THREAD_ID` in the agent's environment maps thread to branch. The branch takes the thread's title, asked for with `t3 thread show` outside of any hook, as long as it has no edits: those carry its name for good. Native subagents share their parent's id, so the harness's own agent id is added where the hook supplies one. Each gets a branch below its parent's. A subagent's commands carry that id in a comment, and what they start has it in `CFORK_AGENT`. In a session older than the hooks the daemon remembers which shell started what. Where nothing tells, `cfork` refuses: the likeliest agent is never taken **[D]** |
| Recording and notes | The same MCP server and harness hooks as outside T3. T3 starts Claude with project and local settings enabled, so project-level hooks should load |
| Messages | Notes normally arrive with the next tool call. An idle thread gets none, so `cfork tell` falls back to `t3 thread send`. That starts a turn and costs tokens, so only explicit messages and unsettled clashes may use it, never routine notes |
| Hot reload | `t3.json` actions run `cfork dev`, with `previewUrl` and `autoOpenPreview` opening the in-app browser. One action each for strict merged and `last-good` |
| Setup | `cfork init --t3` writes the `t3.json` actions, hooks and MCP entry, merging with what is there |
| Overview | `cfork ui`: a small local web page with branches, clashes, checks and hide switches, opened in T3's browser panel |

Known mismatches:

- T3's per-turn diff compares the whole folder, so in a shared tree it may show other agents' edits. The per-agent diff lives in `cfork ui`.
- T3's "Revert files too" is documented as unavailable when threads share a directory. That is the safe behaviour; undoing one agent's work is `cfork hide`.
- T3's file editor writes straight to disk. Those edits are picked up by scan and recorded as the human's.

To verify before building on it (step 4): that hooks and MCP servers receive `T3CODE_THREAD_ID` under Claude and Codex; that project hooks load in T3 sessions; how Codex hooks deliver notes; what the per-turn diff shows in a shared folder; that two threads can preview two ports at once.

A T3 Code fork with Clusterfork built into its interface is possible through custom frontends, but it must be rebased for every release. Not planned.
