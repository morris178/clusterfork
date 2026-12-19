# Engine semantics

The rules for `cfork-core` follow section 15 of `spec.md` where other sections differ.
See `crates/cfork-core/tests/rules.rs` for small examples and `tests/sessions.rs` for
longer editing sessions. In the examples, `a b c` denotes three lines. The suffix `@0`
means the author read merged at log position 0. Edit ids start at 1.

## What a view computes

The log records operations on line identities and facts from the actual read. These include
overlaps the writer saw, losses and their winners, which of those losses the writer could
settle, and insertions they had not seen. A view selects whole edits, resolves competing
operations, allocates path slots and reconstructs the line order. A base or inserted line
shows until an applied cut removes it. A restore can undo particular cuts.

## Lines

**Content is split between newlines.** `"a\nb\n"` is `a`, `b` and an empty last line. A missing final
newline is then an ordinary line difference and two lines never run together.
*Example:* f is `"a\n"`. Ann writes `"a\nb"`, Bob writes `"a\nc\n"`. Merged: `"a\nc\nb"`, not `"a\nbc\n"`.

**A file with a NUL byte is binary:** one line holding everything. Changing to or from binary replaces
the whole content, and clashes with every concurrent content change.

A stale binary replacement can miss a base line that has come back after a hide. For
example, Bob deletes b from a b. Hide Bob. Cid writes a binary from the old copy with
only a. The engine cannot drop b unseen. Both inputs stay visible in merged and a clash
names the binary edit and base (0). The binary author still has the exact bytes in their
own copy. Treat the mixed bytes as unresolved and unsuitable for use as a binary file.
The warning also applies if a binary base returns beside a surviving text insertion.

**Adjacent changed lines are one op**, which wins, loses and is withdrawn as a whole.
*Example:* f: `1 2`. Ann: 1→one @0. Bob: 1→uno, 2→dos @0. Bob's whole op loses, `dos` included.

**Replacement normally makes a new identity.** The previous identity remains available
as a tombstone. Ann changes b to B and hides that edit. Bob changes b to x. When Ann
unhides her edit, Bob keeps x and Ann sees a clash.

**Ambiguous deletions** slide to the right across identical lines while keeping the final
matching line anchored and separate hunks apart. This makes two deletions of the same
function agree about which closing brace was deleted. Filling an empty file with a nonempty
first line replaces the empty placeholder, so two such programs compete even when both
end in a newline.

**A cut spans its interior.** Ann deletes b from a b c d. Bob reads a c d and deletes a c
or replaces them with x. His operation also covers the tombstone of b. Hiding Ann leaves d
or x d. This extra coverage records which lines were already deleted between the two
endpoints. It neither requires Ann's edit nor covers a new insertion made behind Bob's back.

**Position.** A replacement goes directly below the lines it replaces. A pure insert goes below the
line the author saw above it, and below other inserts there that the author had not seen. Concurrent
inserts at one place are all kept, normally in id order. An absent insertion can't stop another
insert from passing its concurrent neighbours. For example, Ann and Bob both insert above z.
Cid inserts above Ann's line having seen only Ann. Hide Ann and Bob's line precedes Cid's.
*Example:* f: `a z`. Ann inserts 1, Bob 2, Cid 3 between them, all @0. Merged: `a 1 2 3 z`.

## Dependencies and hide

**An edit depends on the edits that inserted the lines it deletes or inserts below**, and on the
creation of its file. It does not depend on an edit that *deleted* a neighbouring line.
*Example:* f: `a b c`. Ann deletes b (e1). Bob, having read that, inserts `new` below a (e2). Hide
e1: `a new b c`.

**Hide works on whole edits, clashes work on ops.** Hiding e1 hides every edit that depends on it,
including the parts that don't. Losing a clash leaves out only the losing op and the ops built on it.

**Putting a whole block back** reuses its line identities and undoes the cuts the author read.
Match the complete block consecutively and in order within the gap between the unchanged
neighbours. Extra text on either side gets fresh identities. A single closing brace, even
indented, is insufficient evidence. Changing b to B and back to b restores the original b.
A later edit to that b can survive hiding both changes.

A restore needs the file and the original line providers. It does not depend on the deletion.
A pure restore needs no neighbouring anchor. An ordinary new insertion still needs its
anchor. Concurrent copies of the same restore with the same extra text share that text too.
If a yielded cut is needed again by another branch, restores of that cut take effect again.
Two restores can compete. A later write can use the restore that actually won, even if it
lost in a provisional decision that depended on the other restore winning.

*Example.* Ann deletes b from a b c. Bob inserts b again. Hiding Ann gives a b c with the
original b. Hiding just Bob gives a c. If Cid independently deletes b without seeing Bob's
restore, the two operations compete and the loser is reported, in either arrival order.
Changing the restored b and hiding just the restore also produces a contest with the
outstanding cut. With no cut left, a pure restore has no work to do. A later write
that read this dormant restore can replace the line without reactivating the restore
against earlier work. A concurrent cut that missed the restore still competes with it.

**Part of a block is new text.** Ann deletes b c from a b c d. Bob writes b x between a and d.
Hiding Ann gives a b x b c d. Both runs stay intact. While both copies of b show, `clashes`
names Bob's operation and the provider of the original b (0 for base). This warning is special.
The operation in `Clash::ops` is still `Applied`. A consumer must read the clash list even
when every operation applied. Removing the duplicate or unhiding the deletion clears it.
A line counts only if it was there for Bob: not if just a later identical change keeps it.

**Hide is a switch on a branch or on an edit.** Both switches must allow an edit for it to be in
merged. Hiding a branch covers edits it writes while hidden. The branch continues to work in its
own view via `Engine::home`. Historical reads and explicit edit sets retain their own selection.

**Leaving an edit out means replaying the recorded operations.** Remove the target and edits
whose required identities then have no provider. Renumber positions, edits, files and line
references, retaining the actual observations of surviving operations. A writer doesn't acquire
knowledge of a formerly invisible winner just because their read position would now show it.
A yield still names its withdrawals and their witnesses. The two edits of an overwrite rename can be
hidden individually. Rediffing entire buffers would turn unchanged parts
of stale copies into new writes. If the remaining claims can't coexist, resolve and report the
clash in `Engine::clashes` and `Engine::status`. Hide and unhide themselves return log positions.

**Returning work queues behind intervening work at the contested place.** This includes an edit
hidden through a missing dependency and a continuation of an old loser. Keep the original ids for
attribution. A round trip without a write restores the previous tree and clashes. A write elsewhere
doesn't reverse an existing contest. Work returning together keeps its internal order.
A write that is hidden, or builds on a hidden edit, doesn't count as work in between.
This takes precedence over ordinary role order. Even a human edit written on
a hidden branch queues behind a conflicting agent edit made during the absence. This holds
when the agent wrote first during that interval as well.

*Example.* Ann changes a to A in a b. Hide Ann. Ann changes b on her branch. Bob changes a to bob
in merged. Unhide Ann and merged has bob followed by Ann's changed second line. Ann's first op
loses to Bob and her own view still has A.

## Clashes

**When.** Two ops whose authors had not seen each other, and
- both delete the same line, unless both only delete or both make the identical change;
- one deletes a line, the other inserts directly below it;
- one replaces the whole content (binary) and the other changes the content;
- one deletes the file and the other changes its content or moves it, or both rename it differently.

Two files also clash if they claim incompatible paths. Partial put-backs and mixed binaries can also
produce warnings while their operations are still applied.

**differs:** this also applies within one branch. An author can write from a stale copy of their own
file, and logs of Clusterfork up to 0.1.3 have an agent and its subagents on one branch.
*Example:* Ann: a→x @0 (e1), then Ann: a→y @0 (e2). e2 loses. Passing on the copy that the first
write returned (`Written::next`) avoids it.

**"Inserts next to" means below.** An insert is anchored to the line above it.
*Example:* f: `a b c`. Ann deletes b. Bob inserts `new` below b: clash. Cid inserts `new` above b: none.

**Identical concurrent changes share line identities.** A later edit can use any surviving
provider available at the time of its write. A subsequent identical insertion can still share
an identity after a cut, but must compete with the intervening cut. This also applies to the
same rename and to identical creates. A create must match the creation itself.
Knowing one participating provider counts as knowing the change. Each provider keeps
its own read history. An old loser cannot claim to have seen what a later co-author saw.
When backing a shared move, a later edit prefers a provider that holds the slot over
one that lost it. Among equally contested providers it backs the one it read first.

A writer who has already read a cut covering the old identity supplies a fresh identity.
For example, Ann changes b to B in a b c, then removes B. Bob replaces a c with D,
covering the tombstone of B. Hide Ann's first change and Bob sees b D. When he writes
B D, that new B survives his own earlier cut.

*Example.* Ann and Bob both change b to x from base. Cid changes x to y. Hide Ann and y remains.
Hide Bob too and b returns. In a separate history Cid deletes the file after reading only Ann's x.
While Ann participates, Cid knows the shared change. Hide only Bob and the file stays deleted.
Hide only Ann and Bob's x survives, with Cid's deletion reported as the loser. In the shorter
history Cid's read precedes Bob's change.

**Within one file**, higher role goes first (human, upstream, agent), then an edit over a
file deletion at the same role, then the lower id. The first-holder rule below applies
between files.

**An op stands as high as the highest op built on it**, from that op's id on. Otherwise a human who
continues from an agent's losing text would lose with it.
*Example:* Ann: a→x @0 (e1), Bob: a→y @0 (e2, loses). A human reads Bob's branch and changes y to y2
(e3). Merged: y2, and Ann is the loser.

**What builds on a losing op loses with it**, and is listed in the clash as a dependent.
*Example:* Ann: a→x @0 (e1). Bob: a→x2 @1 (e2). A human: a→h @0 (e3). Merged: h. One clash: e3 beat
e1, dependents e2.

**In its own branch view a branch's work wins**, whoever wins in merged. So the loser always finds
their text there.

**Hiding the winner brings the loser back;** unhiding reopens the clash. With three sides, the next in
line wins.
*Example:* Ann a→x, Bob a→y, Cid a→z, all @0: x shows, two clashes, both against x. Hide x: y shows,
one clash, y against z.

## Settling a clash

**Who may settle.** A write touching the disputed place can close a loss if its author
is on the losing branch, is human, or was explicitly shown the clash. Pass the losing edit
ids to `write_shown`, `delete_shown` or `rename_shown`. The usual methods pass an empty
list. Reading merged alone gives a formatter no authority. Its edit can preserve the
precedence of the winner it read while the original loss stays open.

The copy must actually contain the loss and the writer must touch the disputed place.
If the loser now shows in merged because the winner was hidden, that old observation
cannot settle the contest.

**A settlement needs its basis.** The deciding operation must itself apply and the witnessed
winner must still participate. A decision alongside a winner only settles an actual loss.
If a later edit of higher role backs the loser, the contest can reopen. If a new edit
defeats a file deletion that had settled a rival, the released rival queues behind the
operation that reopened the contest. This is decided per operation. Another operation
of the same edit may have lost. Confirming the outcome later closes the loss without
changing which operations won.

*Example.* Ann inserts a note below a. Bob independently replaces a with b and loses. Cid reads
merged, is shown Bob's loss and changes a to c, settling the clash. Hiding Ann leaves two competing replacements.
Bob wins on order and Cid gets a clash. If Cid edited Ann's note instead, hiding Ann would take
that dependent edit out as well.

**Yield is conditional.** It withdraws the losing operations in every view along with the
same branch's work built on them. Each operation records the winners it yielded to.
If none still participates in merged, the withdrawal ceases. Thus hiding the winner
brings the yielded operation back. If two parts lost to different winners, hiding one
releases just that part. Unhiding the winner restores the withdrawal. The text remains
available through `as_written`.

**Yield does not withdraw other branches' work.** If Cid built on what Bob yields, Cid's edit becomes
the loser of its own clash and Cid's view keeps the text. If later circumstances let Cid's edit in,
Bob's lines come with it, at Cid's place in the queue.

## Copies

**A copy is a view, a position and a list of local writes** (`At::plus`). The writer's
next copy is exactly the original read followed by those writes. Use `Written::next` for
a further write without rereading. A deletion or move leaves the source empty. No other
claimant wins a new election in that copy, even if merged changed in the meantime.

**Write against the actual copy.** An invalid path, a missing source or a file/directory
conflict in that copy can prevent the write. A concurrent change outside it can produce a
clash. It cannot block the disk operation in the writer's copy.

**Blind writes** are diffed against the author's current home view and flagged.

**Writing what is already in the copy makes no edit.**

**An agent's write never removes text from merged that its author had not seen.** A human's can, by
winning. **differs** from invariant 4 read literally. The text is left out, not deleted, and the clash
is reported to the human at once, unless somebody had already settled it against that text.

## Files

**File identity survives a move.** A rename changes a file's name. A content edit goes
with the same file. If Ann moves f to g and Bob edits f from base, g has Bob's edit.
A same-role concurrent content edit beats a file deletion in either order. The losing
deleter can read again and delete the changed file.

**A path is a slot.** Replay competing claims in arrival order, including directory
conflicts such as `d` against `d/x`. The first holder keeps the slot, even against a
different file created by a human from a stale copy. A lost move stays at the previous
name if free. A fallback asks for that slot at the time of fallback. If it is occupied,
the displaced file stays out of merged. Its author can recover it from their branch or
`as_written`. The clash keeps the disputed name even after the holder moves on.

*Example.* Ann and Bob create `new` independently with different bytes. Ann gets there
first. Deleting or moving Ann's file leaves `new` vacant. Bob's claim has already lost.
Hiding Ann's creation instead recomputes the contest without that claim and Bob gets
`new`. Likewise, if Ann deletes f, Cid creates a new f and Bob edits the old f from a
stale copy, Cid keeps f and the displaced claim is reported.

*Example.* Ann deletes base g and Bob moves h to g. Hiding Ann restores the original g.
Bob stays at h and loses at g to id 0, the base claim. An authorised writer who sees
that specific loss can settle it by editing the winning file. A later unhide queues
behind claims made at the affected slots during the absence.

**Overwriting a file by rename** records the move and the destination deletion as two
edits with the same read. When both participate, the destination deletion is considered
immediately before the paired move asks for the slot. Neither half grants a lost claimant
another turn.

**Paths** must be relative, with no empty, `.`, `..` or `.git` component and no NUL.
`valid_path` checks the spelling. `Engine::try_new` also rejects conflicting base paths.
`Engine::new` assumes a trusted valid base. File modes are still outside this engine.

## Persistence and the daemon

Store `RULES_VERSION` (currently 3) with the events or use `Engine::versioned_log` and
`Engine::replay_versioned`. A different version is rejected with `BadEvent(0)`. The original
`log` and `replay` methods remain available for event streams. Old events lacking read
evidence are interpreted under the current rules. Old yields without witnesses use the
opponents at the time of the yield. Invalid references and malformed operation shapes
can be rejected during replay. Validation cannot detect every mutation that also describes
a different valid log. The storage layer must protect log integrity.

Version 3 changes the choice of shared identities and the outcome of some contested
edits. Replaying a raw version 2 log preserves its recorded identity choices, including
an erroneous reuse of an already cut line. Check old sessions against saved writes
before migrating them.

Keep each raw write independently. Immediately after each successful write, delete or
move, call `engine.audit_write(&written, &expected)`. Supply the writer's full directory
as a `BTreeMap<String, Vec<u8>>` after applying the disk operation independently. The
check compares the path set and touched files' bytes, or every file on a no-op.
`AuditIssue::Copy` includes the expected and actual bytes of the author's copy.

For a write based on the current merged view, the same operation should produce the
same result in merged. If the copy matches but merged differs, `AuditIssue::Merged`
reports the path and bytes. This check covers path membership and the touched files,
including rename destinations. It skips hidden branches and stale or private reads,
where a different merged result is expected. Independently of freshness, a binary
joined to other content in a touched file produces `AuditIssue::Merged` with the
binary and the actual combined bytes.

The audit also checks that applied lines in the affected files show in merged or were
accounted for by a subsequent cut. `AuditIssue::Missing` identifies the edit, line and
text. Report issues alongside normal clashes and retain the bytes. This library has no
disk or notification service. The check does not re-audit unrelated file contents or run
automatically on a hide or unhide.

## Running the checks

Debug builds sample up to 1,000 sessions per adversarial check. Use
`mise exec -- cargo test --release --test adversarial` for the full per-check budgets,
or set `ADV_CASES` to choose a count in either profile. The property suite still runs
2,000 sessions per property by default. `PROPTEST_CASES` overrides that count. The
separate deterministic hide check compares every edit in 2,000 sessions in both profiles.

## Known limits

- A multi-operation rewrite can lose a declaration while an independent use survives.
  The losing operation is reported and the per-operation statuses describe the partial
  application. Textual dependencies cannot tell that the two pieces must travel together.
  This is the remaining `half_of_a_lost_rewrite_stays_in` case in finding 9.
- Concurrent inserts with unequal runs can both include the same import. Section 5 keeps
  both runs without a clash. Sharing only a common prefix would also collapse intentional
  repeats, including boilerplate or braces. This is `the_same_import_twice` in finding 9.
- Replay tests compare recorded operations and observations. They cannot say what an author
  would have written after a different read or independently validate all original evidence.
- Switch states with no writes between them add no work to replaying return intervals.
  Distinct intervening writes still matter. A long contested history can require many
  same-file resolutions. The full line order cache only helps when all edits participate.
  For contested content the engine also caches ordinary merged results before and after the
  last append. Hides, returns, yields, pending claims and branch views bypass that cache.
- Restores match locally and greedily. Repeated lines can still attach differently from the
  author's intention. The engine cannot infer a move across an unchanged line or always
  tell a deliberate duplicate from putting back the same bytes.
- Lines are joined with `\n`. The `\r` of a CRLF file belongs to the line, so a line added at the very
  end of such a file can leave an old last line without `\r`.
- Deleting a file against a concurrent edit is judged per edit, not per line: any content edit the
  deleter had not seen keeps the file.
