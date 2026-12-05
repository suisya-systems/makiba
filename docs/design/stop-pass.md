# The person's key lets one stopped case past a holder, once, recorded

Status: decision note for Issue 666, 2026-11-30, on origin/main 181ff4bcb50e1e8f3c6041a7918f1715a2c311d3.
Goal clause G2: the flow of work does not wait for the person's turn. The owner chose option 1 on
2026-11-29: one generic verb. An act of the person's key lets one named stopped case past a holder
once. The ledger records it, and each holder reads that record. This note is design only. Section 7
lists the build Issues, one per holder.

## 1. What is true today

- **Per-holder ways exist, each with its own record.**
  - A merge under `human` is approved with `makiba merge approve <id>` (merge-act.md section 5).
    Since Issue 951 an accepted approve without a signature also writes this note's record
    (section 6).
  - A `tests` stop answered yes by the person carries to later heads that only merge the base
    (Issues 663, 686, 728; spec/verbs/gate.md).
  - A change to the language check is approved by a question worded exactly as the gate expects
    (Issue 339).
  - Edits of named existing tests are approved at design through `edits_tests` (Issue 843,
    design-tests-approval.md).
  - A known limit is accepted with `close --limit` (Issue 320).
  - `makiba approval-key --make` makes the approval key whatever `up`'s scan says, and records
    `approval_key_made` (Issue 673).
  - Each of these reads a different field, so no single place shows what the person let past.
- **The Issue's text and the code differ.**
  - The Issue says `makiba up`'s approval key step has no way. Since Issue 673 it does:
    `approval-key --make`.
  - The Issue presents #663's carry-over as an option. It is built (Issues 663, 686, 728).
  - The two causes of 2026-11-28 (#661, and `sessions_in` counting the base's hold socket) are
    covered by spec section 2 and Issue 672. I read that in the spec text only. I did not
    re-run that case.
- **Holders with no way.**
  - A worker hook that reads the command as text (lines.md) refuses a spelling it misreads.
    Nothing lets that one command through. The worker reports blocked, and the work waits until
    the hook is fixed and lands. Section 5.3 decides that this stays so for now.
  - The merge gate's refusal of a range task's pull request under `acceptance` (a `gate` stop:
    `review_missing`, `merge_order`, a `tests_edited` that no yes carries, `language_check`) has
    one way out today. The person merges in the GitHub web UI. That way is outside makiba and
    leaves no record in the ledger.

## 2. The verb

`makiba pass <pending id> [--yes]` runs in the person's shell. It does this:

1. It reads the entry from `state.db` as `status` reads it.
2. It prints the entry's case text (section 3) and its sum.
3. Unless `--yes` is given, it asks y/N.
4. It sends the door verb `pass` with `id` and `shown` (the sum it printed), using the person key.

There is no tool for agents. `answer` never stands for a pass, so a relayed yes from the secretary
cannot become one.

The door accepts the pass only from the person. It refuses it in these cases:

- `denied` for any other actor.
- `not_found` for no such entry.
- `denied` for an entry whose context has no `pass` object. Such an entry belongs to a holder that
  gives no way yet. The answer names the holder.
- `stale` when the entry's `pass.case_sum` is not `shown`, or the entry is not `open` or
  `escalated`.

To accept the pass, the door makes one conditional update in one transaction:

- The entry becomes `answered`, with answer `passed` and `answered_by` `person`. The update
  runs `WHERE id = ? AND status IN ('open','escalated') AND json_extract(context_json,
  '$.pass.case_sum') = ?`. A zero-row update answers `stale`.
- It writes the event `stop_passed`.
- It writes one notice to the secretary (`door::person_act`, spec section 12).

The pass itself lets nothing through. The holder claims it when it acts (section 3.3).

## 3. The record

### 3.1 The stop entry

A holder that gives a way writes the stop as a pending entry, as it does today. The entry's
`context_json` also holds `pass`:

- `holder`: one of `hook`, `gate` or `up`.
- `case`: the fields of section 4, as an object.
- `texts`: the whole texts that the sums of `case` are taken over, so the person reads the texts
  and not only their hashes. For the gate this is `reason`, the verdict's reason. For `up` it is
  `scan`, the snapshot's lines. A field named `<x>_sum` is the SHA-256 of `texts.<x>`.
- `case_text`: the lines the person is shown, in the table's order. Each field is one
  `name: value` line, followed by each text of `texts` in full.
- `case_sum`: the SHA-256 of `case_text`, in hex.

`makiba pass` recomputes every `<x>_sum` from `texts` and `case_sum` from `case_text` before it
prints anything. When one differs, it shows nothing and sends nothing. So what the person approves
is the text, and the text is bound by the sums the holder compares.

### 3.2 `stop_passed`

Actor `person`. Payload:

- `pending_id`
- `holder`
- `case`
- `case_sum`
- `note`, or null

The run is the entry's run, or none.

### 3.3 `stop_pass_used`

The holder writes it to claim the pass. It writes it **before** the act the pass lets through, in
a transaction that commits before that act starts. Payload:

- `pass_event`: the id of the `stop_passed` event.
- `holder`
- `case_sum`
- `where`: what the claim was made for. For the gate this is the `merge_attempted` event written
  in the same transaction. For `up` it is the key path. For a hook it is the claim's door request.

At most one `stop_pass_used` is written for a `stop_passed`. The holder checks for none in the
same transaction. A claim fails closed. When the act fails, or a crash comes between the claim and
the act, the pass is spent and is never claimed again. The case is then a new stop, which the
person can pass again. This means a crash costs the person one more act, and it never lets a
pass through twice.

Both kinds are new rows of `events`. That table takes any `kind` (`src/db/schema.sql`), so no
schema step is needed. Each build Issue adds its kinds to spec section 10.

## 4. How a pass binds to one case

A pass names one entry and one case sum. Every field of the case is an exact value. No field is
a pattern, a prefix, a list to choose from, or "any". A holder grants a pass only after two checks
pass:

1. It recomputes `case_text` from what it reads now, in the claiming transaction.
2. It finds the same `case_sum` on an unclaimed `stop_passed`.

Any difference means no pass. The case is then a new stop.

**The case sum is part of the stop's identity.** Today `belt::stop` keeps one entry per key, and
the newest entry of a key stands whatever its status. A `gate` stop's key is the repository, the
pull request and the head. A holder that gives a way puts `case_sum` into the stop's `key`, which
has two effects:

- A different reason at the same head is a new entry, and the older open entry is withdrawn as
  makibad's own.
- After a claim, the same case stopping again (for example, a merge that GitHub refused after the
  claim) is a new entry with a claim suffix in its key (`<key>#after-<pass_event>`). The spent
  pass is never reused for it.

| Holder | Case fields | Claimed by |
| --- | --- | --- |
| `gate` (the merge gate on a range task's pull request) | `repo` (lower case), `pr`, `head` (40 hex), `verdict`, `reason_sum` (the SHA-256 of the verdict's whole reason text) | The transaction of the `merge` verb (or of makibad's own auto-merge) that writes `merge_attempted`. |
| `up` (the approval key step) | `subject` `approval_key`, `key` (the resolved path), `scan_sum` (the SHA-256 of the scan snapshot, section 5.2) | `up`'s ledger transaction, committed before `ssh-keygen` runs. |
| `language` (the language check question of Issue 339; Issue 1371) | `repo` (lower case) and `pr`, read back from the question; `head` (the head recorded for the pull request when the person answered); `question_sum` (the SHA-256 of the question) | The transaction of the `merge` or `merge approve` attempt whose verdict that yes approved. The pass is written by the person's own `answer yes`, not by `makiba pass`, and the verdict still reads the answer. |
| `acceptance` (`merge approve` with a signature, Issue 592; Issue 1373, section 6) | `repo` (lower case), `pr`, `head`, `method`, `text_sum` (the SHA-256 of the signed approval text) | Written with `acceptance_approved`; claimed in the transaction of the `merge` request that approval authorizes, which writes `merge_attempted`. |
| `hook` (a worker hook line; none now, section 5.3) | `task`, `line` (the lines.md id), `hook` (its name), `cwd` (the resolved working folder), `command_sum`, and whatever the line's own build Issue shows binds the effect | The door's `pass_claim` request (section 5.3). |

A pass is never a class:

- A new head is a new case for the gate. The carry of Issue 663 is that holder's own decided rule,
  and this verb does not widen it.
- Another scan snapshot is a new case for `up`.
- Another command or another working folder is a new case for a hook.

## 5. How each holder reads the record

### 5.1 The merge gate

The gate reads the passes in `gate_rows` and compares them again in the recording transaction. A
range task's pull request may have an unclaimed `stop_passed` with this head, this verdict and
this reason sum.

- **A `gate` query** (the verb `gate`) never claims. It answers `allow` false
  as before, and `pass` with the event id, so that a merge request knows a pass waits.
- **A `merge` request, or makibad's own auto-merge,** judges again. In the transaction that writes
  `merge_attempted`, it writes `stop_pass_used` and treats the verdict as allowed. Both
  `merge_attempted` and the `acceptance_gate` row name the pass.

GitHub's required checks and branch protection still bind: a pass does not lift them. These
verdicts are never passed:

- `unavailable`, because nothing was judged.
- A head whose newest `ci_completed` is not `passed` at this head: failed, missing, or at another
  head. The door does not refuse every such head before the gate runs. `gate_outside` goes on to
  judge a head whose CI failed there (Issue 592, `src/daemon/door.rs`). So the claiming
  transaction checks this itself, reading the newest `ci_completed` again. A head whose acceptance
  check failed by construction keeps its own way, the signed acceptance approval of Issue 592
  (acceptance-approval.md). This verb does not replace it.

### 5.2 `makiba up`

`up` runs before makibad and reads `state.db` directly. Its approval key entry (Issue 664, subject
`approval_key`) carries `pass`.

**The scan snapshot.** Today `approval_refusal` stops at its first reason. For example, "makibad
is running" hides which agents could read the key. For a pass, the scan computes every reason in a
fixed order and lists each one with its subject:

- whether makibad runs;
- each base session, and whether it could be listed;
- each agent that may read the key, by session, terminal and organization tag;
- each socket that was skipped;
- the resolved key path.

These lines, in that order, are the snapshot. The entry shows them, and `scan_sum` is their
SHA-256.

**The claim.** When an unclaimed `stop_passed` of the entry has this run's `scan_sum`, `up` does
these steps in order:

1. It runs the scan again.
2. In one ledger transaction, it checks the claim and writes `stop_pass_used`.
3. After that transaction commits, it makes the key as `--make` does, and writes
   `approval_key_made` naming the pass.

A crash or a failure between steps 2 and 3 leaves the pass spent and no key made. The next `up`
writes a new entry.

`approval-key --make` stays. It needs no door, which matters when makibad cannot start. Its
`approval_key_made` stays its record.

### 5.3 A worker hook

**Decision: no worker hook line gets a pass now.** The way for a hook that misreads a command is
the hook's fix. A hook line gets a pass only when its own build Issue shows a case that the
command text binds. These are the reasons:

- **`deny-rm-expansion`.** It refuses a recursive deletion whose path holds a variable, a
  substitution, a glob, a brace expansion or a `~`. Most of these leave the targets unfixed by the
  text: `rm -rf "$TARGET"` with the same text and folder can delete other paths. A pass would
  approve paths that the person was never shown. A brace expansion (`rm -rf a/{b,c}`) is fixed by
  the text, but the worker can write it as literal paths, which already pass.
- **`full-suite`.** It does not judge the text alone. It also reads the grant marker and the
  cargo processes running in the worktree (`src/hooks/full_suite.rs`). The grant and its queue
  (lines S-1, S-2, S-20) are already this holder's way.
- **Hooks whose input is not a command.** `worker-boundary` judges file-tool paths, and the git
  hooks judge staged blobs and messages.
- **Lines whose holder is not the hook.** These are held by the sandbox or by a missing
  credential: L-K1 keys, L-K2 push, L-K5 settings, the network list.
- **Hooks whose passed command could reach what the person was not shown.** These are
  `deny-base`, `deny-dangerous-git` and `deny-no-verify`.

**A hook that gets a pass later claims it through the door.** A worker hook cannot read
`state.db`, because the worker's sandbox denies it. A marker file cannot give "once" either: the
hook could not consume it, and a marker cannot share the ledger's transaction. The order is:

1. The worker's `report blocked` names the refusal, with the hook, the line, the folder and the
   exact command.
2. makibad writes the stop with `pass`.
3. The hook sends `pass_claim`.
4. The door claims the pass in one transaction. Any answer but yes keeps the refusal.

No hook asks the door today. The secretary's merge gate hook reads no key and asks nothing
(`src/hooks/merge_gate.rs`). So a hook's request needs a new key of its own, and that design goes
to the owner.

**Re-checked for Issue 950 (2026-12-05, on origin/main 0014b18).** Issue 950 asked for a pass for
one worker hook line. Every worker Bash hook was read again, asking two questions: does another
holder stand behind the hook, and does a spelling of the same act already pass it? No line has a
case that the person needs to let past. The owner approved this result on 2026-12-05, and the
decision above stands.

| Hook (line) | Why the person needs no pass |
| --- | --- |
| `deny-push` (L-K2) | Another holder: no credential, and GitHub's hosts are off the network list. |
| `deny-base` (L-N2) | Another holder: the sandbox denies the base's socket and folders. |
| `deny-workers-delete` (L-K6) | The sandbox stops it outside the worker's worktree. Inside the worktree, a relative literal path is not refused. |
| `deny-rm-expansion` (S-21) | The same paths written literally pass. |
| `full-suite` (S-1, S-2) | The grant and its queue are this holder's way. |
| `deny-no-verify-code-run` (L-K12, L-K3) | A pass would turn off the git hooks that hold L-K12 (the token scan) and L-K9 (the test-commit checks). What they read (staged blobs, the message) is not in the command text. A broken repository hook is fixed, not passed. |
| `deny-dangerous-git` (L-K3) | By class, below. |

The refusals of `deny-dangerous-git` fall into three classes:

- **The same act passes in another spelling.** `checkout -- <path>` restores the worktree from the
  index. `git restore <path>`, `git restore --worktree <path>` and `git checkout <path>` do the
  same, and the hook lets them through.
- **A way that keeps the work, named in the refusal, passes.** For `reset --hard` and `stash`:
  commit with `git add -u`, then undo with `git reset --soft HEAD~1`. For `add -A`, `--all` or
  `.`: `git add -u`, and new files by path. For `clean -f`: delete each file by name. For
  `branch -D`: `branch -d`.
- **The act is outside a worker's work.** This covers `tag -d`, `update-ref -d` or `--stdin`, a
  `reflog expire` of everything, and a force push (which the missing credential also holds).

These are measured with the debug build's `makiba hook deny-dangerous-git`, fed one Bash payload
each:

- `git checkout -- src/a.rs` exits 2.
- `git restore src/a.rs`, `git checkout src/a.rs` and `git restore --worktree src/a.rs` exit 0.
- `git checkout HEAD src/a.rs` exits 0. It also drops staged changes, so it is not the same act.
- `git add -u`, `git reset --soft HEAD~1` and `git branch -d x` exit 0.

The restore spellings that pass are filed as their own follow-up of Issue 950. The owner chooses
between narrowing L-K3's wording and refusing those spellings too.

docs/design/text-hook-refusals.md classes the 13 kind-(f) tasks as an act and does not record how
they ended. None of the notes it counts records the person being asked to let a refused act
through. That is the absence of a record, not proof that no case exists.

Take a hook pass up again only for a refused act of a worker hook line that meets all three of
these:

- no other holder stands behind the hook;
- no spelling of the same act passes;
- no way named in the refusal keeps the work.

That line's own build Issue then designs the hook's key and `pass_claim`, in the order above. Its
case binds the effect, not only the command text. For a worktree act, that means the diff the act
would drop.

### 5.4 Read back by the person

- `makiba events` (with `--task` for a task's) shows `stop_passed` and `stop_pass_used` among the
  other events. They pass through the read surface as section 10's payloads do. The build Issue
  adds them to `tests/read_surface.rs`'s tables.
- `makiba status` lists each unclaimed pass under its entry.

## 6. Which holders get a way first

1. **The merge gate's `gate` stop on a range task.** Its way today (the web UI) leaves no record
   and needs the person's hands on GitHub. Its claim fits in a transaction that exists already
   (`merge_attempted`). This Issue also builds the verb and the record.
2. **`makiba up`'s key step.** It has a way already (`--make`). Its Issue puts the record onto
   this format and adds the complete scan snapshot.
3. **The worker hook lines.** None gets a pass now (section 5.3). Their way stays the hook's
   fix.

Not first: the per-holder ways of section 1 that already record the person's key
(`merge approve`, the `tests` carry, `edits_tests`, the language check question, `close --limit`).
Moving them onto this record is a later Issue each. It is not needed for G2. The language check
question writes this record since Issue 1371 (holder `language`, section 4).

Issue 951 moved them onto the record and nothing else: each way keeps its verb, its checks and
its own record. No entry of these ways gets a `pass` object, so `makiba pass` never stands for
one of them.

- `merge approve` without a signature (Issue 951): the approve that consumes the entry writes, in
  the attempt's transaction, `stop_passed` (actor `person`, holder `merge`, `pending_id` the
  entry; `case` `repo` in lower case, `pr`, `head`, `text_sum`, the entry's; `case_sum` the
  SHA-256 of the case text, whose text is `text`, the entry's printed text) before
  `merge_attempted`, and `stop_pass_used` (`where` `{"merge_attempted": <id>}`) after it.
- `close --limit` (Issue 1372): the close that writes `run_closed` with a limit the person
  accepted, by the person's own key or by a secretary close naming the person's yes (`pending`),
  writes in its transaction `stop_passed` (actor `person`, holder `limit`, `pending_id` the entry
  or null; `case` `task`, `limit_sum`, `reason_sum`, `pending_id`, a null shown as `null`;
  `case_sum` the SHA-256 of the case text, whose texts are `limit` and `reason`) before
  `run_closed`, and `stop_pass_used` (`where` `{"run_closed": <id>}`) after it. A close without
  a limit, a refused close and a retry of a failed teardown write neither.
- `merge approve` with a signature, the signed acceptance approval of Issue 592 (Issue 1373):
  the approve that consumes the entry writes, in its transaction, `stop_passed` (actor `person`,
  holder `acceptance`, `pending_id` the entry; `case` `repo` in lower case, `pr`, `head`,
  `method`, `text_sum`, the SHA-256 of the signed approval text; `case_sum` the SHA-256 of the
  case text, whose text is `text`, that approval text) before `acceptance_approved`. The request
  that approval authorizes writes `stop_pass_used` (`where` `{"merge_attempted": <id>}`) after
  its `merge_attempted`, when an unclaimed pass of that entry exists; an approval recorded before
  Issue 1373 still lands, with no claim.
- The language check question moved in Issue 1371.
- The `tests` carry and `edits_tests` stay off this record, by the owner's decision on Issue 951.
  Each approves a class (later heads that only merge the base; named test files at any later
  head), and section 4 says a pass is never a class.

## 7. Build Issues (one per holder that gets a way; not filed by this note)

1. **The verb `pass`, its records, and the merge gate as its first holder** (sections 2, 3, 4 and
   5.1). This changes the gate's verdicts and the stop key, so its design goes to the owner.
   Tests:
   - a `review_missing` stop is passed and lands;
   - a `gate` query before the merge claims nothing;
   - a different reason at the same head makes a new entry, and the pass is not claimed for it;
   - a new head is stopped again;
   - a second merge at the same head finds the pass spent;
   - the secretary's `answer yes` passes nothing;
   - a passed stop whose head's newest `ci_completed` is failed, missing or at another head is
     not claimed;
   - an entry whose `texts` do not give its sums is shown nothing and sent nothing by
     `makiba pass`.
2. **`makiba up` reads a pass of its `approval_key` entry** (section 5.2). Tests:
   - a pass whose scan sum matches makes the key once;
   - a changed scan snapshot makes nothing;
   - a failure after the claim leaves the pass spent and writes a new entry at the next `up`.
No build Issue is proposed for the worker hook lines (section 5.3). A later Issue may propose a
pass for one line when it shows a case that the text binds. That Issue also designs the hook's key
and `pass_claim`, and that design goes to the owner. Issue 950 re-checked every worker hook line
and found no such case (section 5.3, "Re-checked for Issue 950").
