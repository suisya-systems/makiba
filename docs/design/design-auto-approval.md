# A design approved by makibad itself

Status: design for Issue 1422, 2026-12-06, on origin/main 206d4f781654560f9ee079cdcce9c1eb70f93858; approved by the person (pending entry 568) with the trust list as the file `.github/trust-paths`, design-first tasks never approved by makibad, and visibility through events and the entry only; built (`src/daemon/design_approval.rs`, test `tests/design_auto_approval.rs`).

## 1. What happens today (read from the code)

- A design stop is a pending entry of kind `question` with `context_json.kind` = `design`, made by the secretary's `pending add` (`door.rs` fn `pending`, `belt::stop_fields`) and sent to the person by `pending escalate` (status `open` -> `escalated`, then `belt::stopped` writes `belt_stopped`). `call.rs` calls the person for every escalated entry once `notify_command` is set.
- The person (or the operator, Issue 1201) answers with their key; `push::design_wait` opens a design-first task's test commit only for an answer by `spec::approved_for_the_person`. For a task that is not design-first nothing in makibad reads the design entry: the secretary waits for the answer and tells the worker to go on.
- The design review: `door.rs` (the `review` verb) records each round as a `commands` row (verb `review`, `args_json` holding the `note`, `result_json.result` holding `kind`, `verdict`, `reader`, `round`, `findings` {blocker, major, minor}, `head`) and a `codex_round_started` event with `base`, `head` and `note_sha256`. `verdict` `passed` means only "established"; the findings say what was found.
- The Issue's cause (design approvals wait for the person while 93% are yes) is the operator's count, a hypothesis I cannot check (my sandbox cannot read state.db). The mechanism it names holds in the code: every design stop the secretary escalates waits for the person; nothing answers one by itself.
- `notify_command` exists (Issue 272, `docs/design/person-call.md`): `makiba config set notify_command <path>`, the person's verb only (the door refuses it to every other role). Whether it is set on this machine I cannot read.

## 2. The change

### 2.1 When makibad approves a design itself

At `pending escalate` of an entry with `context_json.kind` = `design`, before the status changes, makibad decides. It approves when every one of these holds; otherwise the escalation is exactly as today:

1. The entry has no `edits_tests` and no `owner` mark, and its task is not dispatched `design_first` (a range or dispatch the person marked as a trust boundary keeps the person's approval for every design, whatever its files).
2. The task's newest design round (the newest `commands` row of verb `review`, status `done`, `result.kind` `design`, by the task's worker actor, as `review_state` reads diff rounds) has `verdict` `passed` and `findings` with `blocker` 0 and `major` 0. A round whose findings line could not be read (no `findings`) does not pass. Since Issue 1651 a design has up to three rounds (the worker fixes a Blocker or Major and has it read again), and past three only with the person's yes; a round started after the answered one and not yet answered sends the design to the person. A design changed after its last round is not read again: what is approved is the reviewed note.
3. That round's note carries the design's changed files in the strict accepted form below, and none of them touches a trust boundary (2.2).
4. The task has no design entry answered by `makibad` yet: makibad approves at most one design per task; any later design question of the task (after a push refusal of 2.4, or a re-design) goes to the person.

The strict form (lesson strict-accepted-form-over-hand-parsers): exactly one line that is `Files:` alone, followed by one or more lines `- <path>` (a dash, one space, a repository-relative path of plain components: no leading `/`, no `.` or `..`, no `*`, `?`, `[`, space or backquote), ending at the first blank line or the end of the note. No such line, two of them, an empty list, or any line between `Files:` and the blank line that is not of that form: not approved (the person is asked). A folder is written as `<dir>/` and counts as every path under it.

The worker's claim is only the list; whether a listed path is a trust boundary is decided by makibad from the list (2.2), and the branch's real changes are checked again at the push (2.4), so a list that leaves a file out does not get a trust-boundary change past the person.

### 2.2 What touches a trust boundary

A listed path touches a trust boundary when any of these holds, read at the base of the design round (`codex_round_started.base`) in the project's clone (makibad's own repository under `repos/`, never the worker's folder):

- it is under `.github/`, `.claude/`, or is `.mcp.json` (built in, for every project);
- it is a test the gate counts as one (`gate::is_test`, made `pub(crate)`) that the base holds: an existing test (a new test file is not); a listed folder touches when the base holds such a test anywhere under it (diff review round 1);
- it matches an entry of the project's trust list, the file `.github/trust-paths` at that base: one entry per line, a path or a folder ending in `/`, `#` lines and blank lines ignored; any other line makes the whole file unreadable.

A project whose base has no `.github/trust-paths`, or one that cannot be read, gets no approval by makibad at all: every design goes to the person, as today (fail closed). The file is itself under `.github/`, so a design that changes it goes to the person.

For this repository the file lists the gate, the acceptance checker, hooks, keys, the sandbox, settings, the push and fetch path, the review rules and the agents' rules. It was audited by reading which files read a key file (`person.key`, `operator.key`, `approval.key`, `gate.key`), write or read sandbox settings (`allowWrite`, `sandbox`), run git `fetch` or `push`, or decide a merge (design review finding 1 named three the first list missed): `.github/` and `.claude/` (built in already), `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `build.rs`, `scripts/`, `tools/`, `roles/`, `skills/`, `docs/design/lines.md`, `tests/common/`, the folders `src/base/`, `src/hooks/`, `src/db/`, `src/agents/`, the files `src/spec.rs`, `src/lines.rs`, `src/cli.rs`, `src/main.rs`, `src/up.rs`, `src/restart.rs`, `src/transport.rs`, `src/status_local.rs`, `src/stop_pass.rs`, `src/holder_cost.rs` (diff review round 2: they read or mask key files and bind approvals), `src/build.rs`, and in `src/daemon/`: `mod.rs`, `door.rs`, `gate.rs`, `merge.rs`, `auto_merge.rs`, `required_checks.rs`, `ready.rs`, `landing.rs`, `prwatch.rs`, `behind.rs`, `push.rs`, `run_repo.rs`, `project.rs`, `snapshot.rs`, `prepare.rs`, `launch.rs`, `close.rs`, `person_key.rs`, `approval_key_log.rs`, `review.rs`, `review_rules.rs`, `call.rs`, `belt.rs`, and `src/daemon/design_approval.rs`. A list kept by hand can miss a file: its errors fall on the side of asking the person when the list is too long, and of an approval the person did not see when it is too short, so the owner reads it as part of this design and every later change of it is itself a trust-boundary change. (`door.rs` holds the merge verb, the review verb and the answer, so every design that changes it goes to the person; that is the cost of a path list.)

### 2.3 The record

The approval is written in the escalation's transaction, instead of the escalation:

- the entry: status `answered`, `answer` `yes`, `answered_by` `makibad`, `answered_at` now, and `context_json.approved_on` = {`review_command`: the round's commands id, `round`, `reader`, `findings`, `head`, `base`, `note_sha256`, `files`: the parsed list};
- one event `design_approved` (actor `makibad`, run of the task; payload `pending_id`, `task_id`, `review_command`, `round`, `reader`, `head`, `note_sha256`, `files`);
- no `belt_stopped`, so the run is never parked on it and counts as working;
- the answer of `escalate` is `{"id", "status": "answered", "answered_by": "makibad", "approved_on": {...}}`, which the secretary relays to the worker as it relays a yes today.

`answered_by` `makibad` is not `approved_for_the_person`, so it opens no design-first test commit (`design_wait`) and no `edits_tests` lift in the gate (both already read only the person's and the operator's answers; unchanged). The entry is never escalated, so `call.rs` never calls the person for it.

The person sees it afterwards in `makiba events --task <t>` (`design_approved`, with the review it rests on) and in the entry itself. No new screen or status word is added (a screen row of auto-approvals is a follow-up for the owner, not built here).

The record's life: created only by `escalate` of a design entry (no other verb answers as makibad); an entry once answered is never escalated or withdrawn again (both need `open`/`escalated`), as for any answer; a new design question of the task is a new entry, which goes to the person by condition 4; counted by nothing that counts the person's answers (`holder_cost` and the recommendation counts read `answered_by` person or operator: to check while building, and named in the done report).

### 2.4 The check at the push (the binding)

The push is the last point where an order can still be fixed (lesson guard-irreversible-order-at-the-last-repairable-point). In `push.rs` fn `work`, on both entry points that send a branch to origin (`push`, and `update` which merges the base and pushes), before anything is sent: when the task's design approvals are makibad's only (an entry answered `yes` by `makibad`, and no design entry answered `yes` by the person or the operator), the paths the branch changes against the judged base (`git diff --no-renames --name-only -z <judged base>...<head sent>`, read NUL by NUL, so a merge of the base brings nothing and a rename is reported at both its source and its destination, as `gate.rs` reads diffs; design review finding 2) are judged by the same rule as 2.2 (the trust list read at the judged base; an existing test is one the gate's `edited_tests` reports, as the gate reads it). Any path that touches a trust boundary refuses the push, nothing is sent, and the refusal names the paths and says: the design was approved by makibad on files that did not include them; add the design question with pending add, stop_kind design, escalate it, and the person answers yes. A project without a readable trust list refuses too (fail closed), for a task with a makibad approval only. (A push refusal is a `commands` row finished failed with this message, as every push refusal is; no new event.)

As built (diff review round 1): `update` judges the head it pushes, the merge with its base included, right before the push (a base other than the default branch can bring changes of its own), not the worktree's head before the merge; and the push judges an existing test by the paths the branch changes, whatever the test commit declares, and reads the gate's `edited_tests` against the merge base with no test commit left out (round 2), so a test commit cannot hide an edited unit test in a source file.

### 2.5 Files

- `src/daemon/design_approval.rs` holding 2.1 (the decision and the strict form), 2.2 (the trust rule, the trust list reader) and the check of 2.4; `src/daemon/mod.rs` names it.
- `src/daemon/door.rs`: `pending escalate` calls the decision and writes 2.3.
- `src/daemon/push.rs`: `work` calls the check of 2.4 for `push` and `update`.
- `src/daemon/gate.rs`: `is_test` made `pub(crate)` (no behaviour change).
- `src/spec.rs`: event kind `design_approved` and its payload paths in the lists (`tests/sql_names_spec.rs`).
- `.github/trust-paths`: new, the list of 2.2 (a change under `.github/`, named here for the owner's yes).
- `roles/worker/rules.md`, the review section's design bullet (design review finding 3): the design note ends its file list in the form `Files:` then `- <path>` lines (a folder as `<dir>/`), every file the change will add or change; makibad approves a design itself only from a note in that exact form whose review left no blocker or major and whose files touch no trust boundary, and asks the person otherwise. It is a new bullet after the design bullet; no existing sentence changes. Tests that read these files (`tests/design_cut_rules.rs`, `tests/review_design_note.rs`, `tests/review_out_of_scope_major.rs`, `tests/secretary_rules_edits_tests.rs`, `tests/design_entry_edits_tests.rs`, and others found by grep) pin existing sentences and are not edited; I run them after the edit (lesson agent-rule-and-skill-text-is-built-in). If one fails, that is a new stop.
- `skills/escalation/SKILL.md`: one sentence in step 2: an escalate of a design entry may come back answered yes by makibad, with the review it rests on; tell the worker to go on as for the person's yes.
- `docs/design/spec.md` section 10: the event kind; this note; the event in `spec/events/design_approved.md`.
- the declared test: `tests/design_auto_approval.rs` (3).

No existing test, hook, script, workflow, merge-gate condition, acceptance checker, key path, sandbox rule, schema or migration (the columns used exist), lines.md row or screen word is changed. The push check is a new refusal of the push verb (its words go to the secretary, not the person).

## 3. The declared test

`tests/design_auto_approval.rs`, the door and makibad's push in process on the stand-in base, with the helpers of `tests/design_first_push.rs` copied (a project `p` whose `main` is pushed to a local bare origin; the base holds a `.github/trust-paths` listing `src/guard.rs` and an existing `tests/old.rs`). A design round is a `commands` row and a `codex_round_started` event written by SQL, as the review verb writes them (a reader cannot run in the test).

`belt::stopped` writes `belt_stopped` only for a range task (it joins `runs` to `ranges`; design review finding 4), so the stop assertions use a range-backed task, made as `tests/belt_stops.rs` makes one (a range proposed and approved through the door, its task dispatched by the belt), and a one-off task (dispatched with `dispatch`) is asserted on the entry's status only.

1. Round passed, findings 0/0/2, note with `Files:` `- src/plain.rs`, `- tests/new.rs`: escalate answers `answered` by `makibad`; the entry is `answered`/`yes`/`makibad` with `approved_on.review_command` = the row's id; one `design_approved` event with that id and the files. For the range task: no `belt_stopped` for the entry, while the same task's entry in case 2 (major 1) does write one, so the absence is not vacuous. For a one-off task: the entry is answered the same way.
2. Each of these escalates as today (status `escalated`, and for the range task `belt_stopped` written; no `design_approved`): major 1; blocker 1; verdict `not-established`; no `findings`; no design round; note without `Files:`; two `Files:` lines; a list line with a space or `..`; listed `src/guard.rs`; listed `tests/old.rs`; listed `.github/x`; the base without `.github/trust-paths`; the task dispatched `design_first`; the entry with `owner` true; the entry with `edits_tests`; a second design entry of a task already approved by makibad.
3. Push: the task of case 1 whose branch changes `src/plain.rs` only: pushed. Whose branch also changes `src/guard.rs`: refused, nothing at origin, the refusal names `src/guard.rs`; the same question added and escalated again: `escalated` (not approved); the person's yes to it: the push goes.
3b. A branch that renames `src/guard.rs` to `src/moved.rs` (no other change): refused, naming `src/guard.rs`.
3c. A branch that edits the existing test `tests/old.rs`: refused, naming it.
4. `update` of a makibad-approved task whose branch changes `src/guard.rs`: refused, nothing at origin.
5. A task whose design entry the person answered yes (no makibad approval), branch changing `src/guard.rs`: pushed (the check reads only makibad approvals).

Each assertion is shown failing against an uncommitted break of the code it pins before the test commit (order for a change of src/).

## 4. The notify command

No code: `notify_command` is built and is the person's verb alone. The person runs, in their own shell, `makiba config set notify_command <absolute path of their script>`, with a script like those of `docs/design/person-call.md` section 11 (body on stdin, title as the one argument), at a path no agent's sandbox can write (the set refuses one). I cannot do it (no worker may run `config`), so it is a step for the person, named in my report.

## Cut

One slice. The approval at escalation (2.1-2.3) is not safe alone: without the push check (2.4) the worker's list would decide, which the Issue forbids; the push check does nothing without approvals by makibad. Both are in one declared test file whose groups fail for causes in the same new module. The notify command is the person's act with no code. Definition of done of #1422 -> this slice: item 1 (approved, recorded, visible) 2.1-2.3; item 2 (trust boundary from the changed files, not the claim) 2.2 and 2.4; item 3 (notify) section 4, the person's step; item 4 (design-first) this design.

## Design review (round 1 of 1)

verdict passed, reader codex, round 1, findings blocker 2, major 2, minor 0. All four are folded in above: (B1) the trust list missed boundary code (`required_checks.rs`, `src/base/herdr.rs`, `project.rs`): re-audited by grep for key files, sandbox settings, fetch/push and merge decisions, and widened (2.2); (B2) `git diff --name-only` hides a rename's protected source: now `--no-renames -z`, with test 3b; (M3) no instruction taught workers the `Files:` form: a new bullet in `roles/worker/rules.md` (2.5); (M4) `belt_stopped` is written only for range tasks: the stop assertions use a range-backed task and the absence in case 1 is paired with a presence (3). The fixed design was not read again (one round).

## For the owner to decide

- The trust list as a file at the base (`.github/trust-paths`, per project, changed only through a reviewed change the person approves) rather than a list in code. Recommended: the file. With the list in code instead, it would be makiba's paths applied to every project.
- design_first tasks excluded from approval by makibad (recommended: yes, they are the person's own mark of a trust boundary).
- Visibility through events and the entry only (recommended for now; a screen row is a follow-up with new screen words).
- Known limit: a design that lists only `src/x.rs` and edits a `#[cfg(test)]` test in it is approved; the gate's `edited_tests` still stops such an edit at the pull request (Issue 694), and the push check reads `edited_tests` too.

