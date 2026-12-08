# makibad asks for the merge of a ready head itself (Issue 844): a design

Status: design, reviewed once (section 9), each finding answered in this text. Code is cited at 7a72060.

Changed by Issue 1556 (approved by the person; section 10): the set time is none by default, and a
hold stays until it is lifted. Sections 2, 4, 5, 7 and 8 read as changed; section 9 and the case of
section 1 are as first written.

## 1. The case

On 2026-11-29/30 three pull requests whose heads makibad had told the secretary "can be queued"
(docs/design/queue-ready.md section 3.5) waited 8, 20 and 47 minutes outside the merge queue,
because their workers ran a local suite CI had already run (Issue 837), and nobody noticed until
the owner read the pull request list. The owner's rule (2026-11-30): where a stall can be undone,
makibad undoes it itself, instead of a watch or a notice that asks someone to act.

## 2. The rule

A head is **waiting** when all of these hold, read from the ledger each pass:

1. its pull request is followed (`prwatch::followed`, not closed; a landed pull request is not
   followed), the head is the run's newest recorded head (`prwatch::newest_head`), and the newest
   `queue_readiness` of that head has verdict `ready` (the event of the "can be queued" notice);
2. the pull request has no act awaiting its landing (`door::act_awaiting`) and no open stay in the
   merge queue (`Followed.act`, Issue 587);
3. no **merge request** for that head has come: no `commands` row of verb `merge`, action
   `request` (or none), whose `repo` (any case), `pr` and `head` are this head's, by any actor
   (makibad's own request included);
4. no **hold** stands for that head (section 4).

A head waiting for the **set time** (section 5: none by default) since the later of its `ready`
record and the task's last hold lift (`merge_hold_lifted` on its run) is asked for once: makibad
makes the merge request of that head itself, through the door's `merge` verb, as the secretary's
request would be made (section 3).

So the wait of a head ends with: a new head (rule 1, the newest head changes), a merge request
(rule 3), a landing or a close (rule 1, no longer followed or followed closed), the pull request
leaving makibad's watch (rule 1), a readiness other than `ready` (an `update` or `hold` of
queue-ready.md, rule 1), an act or a stay in the queue (rule 2), or a hold (rule 4). A restart
lists the waiting heads again from the ledger.

**Counted by this process (Issue 919).** The pass asks for a waiting head only once its `ready`
record is counted by this makibad process: the PR watch of this process wrote it, or a watched
reading of this process covered it (found the base where it was covered, or no landing since that
counts). The set of counted records (`prwatch::ReadyCounted`, given to the pass by
`AutoMerge::counting`) is kept in memory with the requests in flight, and a restart starts it
empty: a `ready` record of the process before may be stale for a landing made while makibad was
down, and the PR watch re-judges the head only at its first reading in the new process. The
door's final check (section 3) also compares the head's newest readiness id with the one the pass
counted (`args.auto.readiness`, Issue 924): a newer `ready` written while the gate runs ends the
request with nothing recorded, and a later pass asks on that record once it is counted and its set
time has run. Args with no readiness id (a test's direct call) are not compared. A pass built with `AutoMerge::new` alone (the tests that write `ready` records by
hand) counts every record.

## 3. The request

**Owner.** A new pass, `src/daemon/auto_merge.rs`, `AutoMerge`, run by makibad's loop right after the
PR watch's pass (the merge pass, earlier in the tick, runs an attempt on the next tick). It owns only this request; it neither judges readiness
(the PR watch does) nor runs the act (the merge pass does). It holds its own `Door`
(`Door::new` on its own `StateWriter` of the same `state.db`, the events base and the launch agent
of the loop), made at start whether or not the door listens: the merge verb serialises on the
database's write transaction (`begin_as`), not on one door's mutex, so a second `Door` value is as
safe as the door's own connection threads.

**The call.** For each waiting head past the set time with no request in flight, the pass starts
one thread that calls `Door::merge_by_makibad(repo, pr, head)`, a new public function that calls
the existing `merge` with actor `makibad`, role `Secretary`, args `{"action": "request", "repo",
"pr", "head", "method": "squash"}` (the verb's default method), idem
`auto-merge:<repo>#<pr>@<head>`, and a flag `auto`. The verb releases its lock while the gate
reads GitHub; with `auto`, its final transaction (after `merge_check` is run again, before the
attempt or the entry is written, and before a refusal is recorded) checks section 2's rule again
for the head, the set time aside (`auto_merge::waiting`, the same function the pass lists with).
A head no longer waiting (a hold, a merge request, a new head or a new readiness committed while
the gate ran), or waiting on a readiness id other than the one the pass counted (Issue 924): the
transaction is rolled back and nothing is recorded, no command, no gate row, no
event, no notice; the next pass finds the head not waiting. So a hold committed while the gate
runs stops the request. Issue 872: this check runs before `merge_check`, and it also measures the
set time from the wait's start as it is now (`Waiting.since`, against the pass's `after_ms`), so a
hold made and lifted while the gate ran starts the wait again and drops the request. A refusal of
`merge_check` for makibad's request (before the gate, or in the final transaction: an update
started, say) records nothing either, so it does not count as the head's merge request (rule 3);
makibad asks again on a later pass once the head waits past the set time again. Otherwise the request is the secretary's in every respect the gate
judges: under `acceptance` with no warning the attempt is committed and the merge pass lands it;
under `human`, or with a warning, it is a pending entry for the person; a refusal of the gate (a
stop) answers its verdict, writes `rejected` and sends nothing. No rule of the gate or the verb
changes.

**The record, from the ledger.** The pass does not take the thread's answer as the record. Each
pass it lists makibad's `merge` commands (actor `makibad`, idem beginning `auto-merge:`) that no
`merge_auto_requested` names (`command`), whatever the head's state now (an attempt, a landing or
a new head since do not matter), and for each writes, in one transaction, from the command's
stored `args_json` and `result_json`:

- the event `merge_auto_requested` (actor `makibad`, on the task's run): `repo`, `pr`, `head`,
  `task_id`, `readiness` (the `queue_readiness` id), `after_ms` (the set time), `waited_ms` (from
  the start of the wait to the request), `command` (the id of the `merge` command makibad's call
  wrote, or null), `status` (the answer's `status`, or the error's kind: `accepted`, `pending`,
  `refused`, `unavailable`, `conflict`, ...), `verdict` and `reason` (the gate's, when it judged;
  the error's message for an error), `attempt` and `pending_id` (when the answer has them);
- one notice to the secretary: "makibad asked for the merge of <repo>#<pr> at <7> itself: it was
  told ready for the queue (queue_readiness <id>) <n> min ago and no merge request for that head
  came. <answer> <link>", with <answer> one of "The gate allowed it (attempt <id>); the merge act's
  notice follows.", "The gate needs the person: pending entry <id> (makiba merge approve <id>).",
  "The gate refused it (<verdict>): <reason>. Nothing runs.", "The door answered <kind>:
  <message>. Nothing runs." The notice asks nothing.

Issue 1571: the notice whose answer is `accepted` is held (spec section 8, "Held messages"), and so
is the "can be queued" notice of a head that waits (section 2) when it is written; every other
answer and verdict is pushed at once.

**A restart in between.** makibad stopped after the door committed its request and before the
event was written: the command is in the ledger with no `merge_auto_requested`, so the next pass
after the start writes the event and the notice from it; rule 3 keeps the head from being asked
again. Nothing is replayed through the verb. A call that returns with no command written (the
door could not take the write lock, or the final check dropped it) leaves the head as it was; it
is asked again on a later pass if it still waits. So one head gets at most one request and one
notice.

## 4. The hold

The secretary (or the person) holds a pull request on purpose with the `merge` verb, as merge
orders are recorded (merge-order.md). With the set time at none, a hold is declared before the head
is ready: the target is the pull request (`repo`, `pr`) or the task (`task`), and the task form
needs no pull request, so it can be recorded from the dispatch on. Both given is `usage`.

| `action` | Arguments | What it does |
| --- | --- | --- |
| `hold` | `repo` and `pr`, or `task`; `reason` (required) | Refused `conflict` for a pull request makibad does not follow, or for a completed or abandoned run named by `task`; `not_found` for an unknown task. Else records `merge_held` on the run (`keep` true, `task_id`, `reason`, `by`, and with `repo` and `pr` those and `head`, the newest recorded one) and answers `{"status": "held", "hold": <event id>, ...}` with the target. A hold with `keep` that already stands is answered again (no second event), whichever form asks. |
| `lift` | `repo` and `pr`, or `task`; optional `reason` | A standing hold: records `merge_hold_lifted` on the run (`hold`: its id, `task_id`, `reason`, `by`, and the target as above) and answers `{"status": "lifted", "hold", ...}`. None: refused `not_found`. |

**Life of a hold with `keep`.** Made by `hold` (the secretary, the person, the operator) and by
`hand`. It stands until a `merge_hold_lifted`, a `pr_merged` or a `run_closed` of its run follows
it. A new head (makibad's own update too), a close, a reopen or a replacement of the pull request
does not end it. After any end it may be made again. `auto_merge::kept_hold` and `standing_hold`
alone read it: the pass, the door's final check, the `hold` and `lift` actions, and the waiting
rule of section 11, which is the one place a status or screen reader says that a pull request is
held.

**A hold with no `keep`** was recorded before Issue 1556 and keeps its old rule: it stands for a
head while the newest `merge_held` of the pull request names that head and no lift of the pull
request or the run and no `pr_opened`, `fix_pushed`, `pr_closed`, `pr_merged` or `run_closed` of the
run follows it. So no hold that had ended stands again. `hold` or `hand` over a standing one records
a new hold with `keep`. An older binary ignores `keep`: it reads such a hold as bound to its head,
and a hold by task alone holds nothing for it.

A hold stops only makibad's own request: the secretary's request of a held head is judged by the
gate as any other. A person's hold or lift tells the secretary, as every act of the person's key
does (`door::person_act`, Issue 612).

The person's command (Issue 871) is `makiba merge hold --repo <owner/name> --pr <n> --reason <t>`
and `makiba merge lift --repo <owner/name> --pr <n> [--reason <t>]`; the door answers it as it
answers the secretary's tool, and only a hold or lift it records tells the secretary (a hold that
already stands is answered again with no event and no notice).

## 5. The set time

`MAKIBA_AUTO_MERGE_AFTER_MS`, read once at start as the other intervals are (`park::after_from_env`
pattern): a number of milliseconds, default 0; an unreadable value is the default. By default the
pass that sees a ready head asks for it (Issue 1556; before, 15 minutes, which left the secretary
room to hold a pull request and cost a turn of it for each ready head). What must wait is held
before it is ready (section 4). An environment variable and not a project setting: it is a property
of makibad's loop, as the PR watch interval is.

## 6. Files

New: `src/daemon/auto_merge.rs`, `tests/auto_merge.rs` (the declared test), this note.
Changed: `src/daemon/mod.rs` (the module, the pass in the loop), `src/daemon/door.rs`
(`merge_by_makibad`, the actions `hold` and `lift`, the tool description and its `action` enum),
`docs/design/spec.md` (section 2 the variable, 5.6 a paragraph, section 10 the three events in
prose, kept out of the folder spec/events/ as the merge act's are, the `merge` verb's actions),
`docs/design/queue-ready.md` (a pointer from 3.5 to this note). No schema, key, hook, script,
`.github/`, gate verdict or existing test changes.

## 7. The declared test

`Acceptance-Test: tests/auto_merge.rs`. As `tests/merge_act.rs`: a local origin, the project's
clone in the repositories folder, `gh` a stand-in (written through `tests/common/exe.rs`), the gate
allowing the head under `acceptance`, the door in process; a `queue_readiness` `ready` of the head
is written; `AutoMerge::new(door, after)` and its `pass` are called by the test.

1. A ready head past the time: passes until the request is recorded, then more passes: exactly
   one `merge` command by `makibad` for the head, one `merge_attempted`, one
   `merge_auto_requested` (`status` `accepted`), one notice containing "itself".
2. The secretary's request before the time: none of makibad's command, event or notice.
3. A held pull request past the time: none; after `lift` and the time again, one. A hold followed
   by a head recorded again still stands (Issue 1556; before, it did not).
4. A gate stop (the head has no passed diff review): makibad's request is answered `refused`, its
   command `rejected`, no `merge_attempted`, one `merge_auto_requested` with `status` `refused`,
   one notice, and no second request on later passes.
5. A hold committed while makibad's request is in the gate (the stand-in `gh` waits on a file
   before it answers the check runs): no `merge_attempted`, no `merge` command of makibad, no
   event, no notice.

## 8. Known limits

- The method is always `squash`, the verb's default; a project that lands otherwise has the
  secretary hold the task before the push and request itself.
- A hold never lifted waits for good; the hold is the secretary's or the person's decision.

## 9. The design review (round 1, reader codex: passed, 1 blocker, 2 majors)

- Blocker, a hold committed while the verb's gate runs (lock released) cannot stop the request:
  with `auto`, the final transaction checks the rule again and drops the request (section 3);
  test case 5.
- Major, the restart case cannot be found through the waiting rule (an attempt or a landing ends
  the wait), and a replay through `merge` meets `merge_check` first: the record is written from
  makibad's commands in the ledger, independently of the head's state, and nothing is replayed
  (section 3).
- Major, a hold of head A stands again after A, B, A: a hold ends at any head recorded after it,
  and at a close, a landing or the run's close (section 4); test case 3.

## 10. Asking at once (Issue 1556)

The gate holds CI, the test commit, the diff review, edited tests, the merge order and the language
check. It does not hold the pull-request skill's stop lines 3 and 4, a worker's `blocked` report or
used-up rounds, or a weakened test it cannot see. The 15 minutes were the secretary's last chance to
hold such a pull request; now it holds before it pushes the head, and nothing makes it remember.
Under `acceptance` a forgotten hold means a merge; under `human` nothing lands without the person's
key. The person chose this on the design of the Issue. Test: `tests/ask_at_once_1556.rs`.

## 11. What nothing moves is shown as waiting (Issue 1587)

makibad asks for a head once, so a refused request, a hold or a head judged not ready can leave a
pull request whose CI passed with nothing to move it and no entry. `auto_merge::stalled` reads that
at each `status`; nothing is stored, asked or retried. A pull request is **waiting** when all hold:

1. it is open and its CI passed at `head_oid` (`pull_requests[]`);
2. makibad follows it, and that head is a following run's newest recorded one;
3. no run that follows it is `queued`, `in_use` or `suspended`;
4. no `open` or `escalated` entry is of such a run or names the pull request;
5. it has no merge act awaiting its landing and no stay in the merge queue;
6. no `update` of such a run is running, and the head's newest readiness is neither `hold` nor a
   wait for the entries ahead (the PR watch moves those itself);
7. makibad does not ask for it: a merge request for the head is recorded, a hold stands, or the
   head's newest readiness is `update` or `unknown`.

What it waits for, only as far as it is known now: the merge orders (the person's not landed, and
the open pull requests the head's newest gate record waited for), a standing hold, that record's
missing or older review (until a passed diff review names the head), a merge state of the head that
keeps it from merging, and a change to the language check that no answer approves (only the web UI
lands it).

Limits: a head never judged and never asked for (a draft, a project with no repository to read) is
not shown; a worker idle in `in_use` hides the line; a repository without CI has none; while the
secretary deals with a refusal the line is already there. Test:
`tests/waiting_pull_request_1587.rs`.
