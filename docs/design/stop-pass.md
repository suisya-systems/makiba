# The person's key lets one stopped case past a holder, once, recorded

Status: decision note for Issue 666, 2026-11-30, on origin/main 181ff4bcb50e1e8f3c6041a7918f1715a2c311d3.
Goal clause G2: the flow of work does not wait for the person's turn. The owner chose option 1 on
2026-11-29: one generic verb. An act of the person's key lets one named stopped case past a holder
once. The ledger records it, and each holder reads that record. This note is design only. Section 7
lists the build Issues, one per holder.

## 1. What is true today

- **Per-holder ways exist, each with its own record.**
  - A merge under `human` is approved with `makiba merge approve <id>` (merge-act.md section 5).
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
  - A worker hook that reads the command as text (lines.md: `full-suite`, `deny-rm-expansion`
    and the others) refuses a spelling it misreads. Nothing lets that one command
    through. The worker reports blocked, and the work waits until the hook is fixed and lands.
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
- `case_text`: those fields as the lines the person is shown, one `name: value` per line, in the
  table's order.
- `case_sum`: the SHA-256 of `case_text`, in hex.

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
| `hook` (a worker hook line, from a supported list only) | `task`, `line` (the lines.md id), `hook` (its name), `cwd` (the resolved working folder), `command_sum` (the SHA-256 of the command text exactly as the hook receives it) | The door's `pass_claim` request (section 5.3). |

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

- **A `gate` query** (the verb `gate`, the merge gate hook) never claims. It answers `allow` false
  as before, and `pass` with the event id, so that a merge request knows a pass waits.
- **A `merge` request, or makibad's own auto-merge,** judges again. In the transaction that writes
  `merge_attempted`, it writes `stop_pass_used` and treats the verdict as allowed. Both
  `merge_attempted` and the `acceptance_gate` row name the pass.

GitHub's required checks and branch protection still bind: a pass does not lift them. These
verdicts are never passed:

- `unavailable`, because nothing was judged.
- A head whose newest `ci_completed` did not pass, because the door refuses before the gate runs.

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

A worker hook cannot read `state.db`, because the worker's sandbox denies it. A marker file cannot
give "once": the hook could not consume it, and a marker cannot share the ledger's transaction.
The hook therefore claims through the door, as the secretary's merge gate hook asks `gate` with a
key of its own (spec section 4).

1. The worker's `report blocked` takes an optional `refused` object: `hook`, `line`, `cwd` and
   `command` (the exact text).
2. makibad writes a stop entry of the task with `pass`. The person is shown the command and the
   folder, so the person decides on exactly what is shown.
3. When a supported hook would refuse, it sends `pass_claim` with its case fields.
4. The door claims an unclaimed matching pass in one transaction and answers yes. The hook then
   lets that one call through and says so on stderr. Any other answer, including no answer,
   keeps the refusal.

**Only listed hooks.** The text a hook reads must be the whole of what its line judges. The first
list is `deny-rm-expansion` and `full-suite`. For these, the command's effect is the paths it
names and the suite of the worktree.

**No pass.** These get no pass, and an unlisted hook is refused at `pass_claim`:

- hooks whose input is not a command: `worker-boundary` judges file-tool paths, and the git hooks
  judge staged blobs and messages;
- lines whose holder is not the hook: the sandbox or a missing credential (L-K1 keys, L-K2 push,
  L-K5 settings, the network list);
- hooks whose passed command could reach what the person was not shown (`deny-base`,
  `deny-dangerous-git`, `deny-no-verify`).

Known limit: the command text and the folder do not bind files that the command reads (a script
the worker can still change). That is why the list keeps only hooks whose line judges the text
itself.

The hook's key is a new key that is not a door key of any agent. Its design goes to the owner, as
a change to the worker hooks and the keys.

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
3. **The listed worker hooks.** They have no way today. They come last because they need a new
   key for a hook and the `pass_claim` request.

Not first: the per-holder ways of section 1 that already record the person's key
(`merge approve`, the `tests` carry, `edits_tests`, the language check question, `close --limit`).
Moving them onto this record is a later Issue each. It is not needed for G2.

## 7. Build Issues (one per holder; not filed by this note)

1. **The verb `pass`, its records, and the merge gate as its first holder** (sections 2, 3, 4 and
   5.1). This changes the gate's verdicts and the stop key, so its design goes to the owner.
   Tests:
   - a `review_missing` stop is passed and lands;
   - a `gate` query before the merge claims nothing;
   - a different reason at the same head makes a new entry, and the pass is not claimed for it;
   - a new head is stopped again;
   - a second merge at the same head finds the pass spent;
   - the secretary's `answer yes` passes nothing.
2. **`makiba up` reads a pass of its `approval_key` entry** (section 5.2). Tests:
   - a pass whose scan sum matches makes the key once;
   - a changed scan snapshot makes nothing;
   - a failure after the claim leaves the pass spent and writes a new entry at the next `up`.
3. **The listed worker hooks claim a pass through the door** (section 5.3). This changes the
   worker hooks and adds a key, so its design goes to the owner. Tests:
   - a refused command, once passed, runs once;
   - the same command again, a command one byte different, or another folder is refused;
   - an unlisted hook is refused at `pass_claim`;
   - with the door down, the refusal stands.
