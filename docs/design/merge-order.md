# A pull request that adds a check waits for the open test commits (Issue 331)

Design note for Issue 331. Goal clause G3: past incidents do not come back.

## 1. What happened, and what is true today

- On 2026-11-23 PR 314 (Issue 312) landed `tests/knowledge_isolation.rs`, whose scan refuses every test target that starts makibad except through `tests/common/makibad.rs` (added in the same pull request). PR 315 (Issue 282) and PR 316 (Issue 307) were open with test commits written before that helper existed. A declared test cannot change after its test commit (`scripts/acceptance-check.sh` rule 2 and 4; the gate's condition (a)), so neither could pass the new scan; both were rebuilt (PR 323, PR 324), each at the cost of a CI cycle and a review round.
- The owner decided: avoid it by the order of merges; add no exception to any check.
- Issue 461 (`src/daemon/landing.rs`, docs/design/landing-test-commits.md) already tells open runs with a pushed test commit **after** a landing that changed `tools/`, `.github/` or `tests/common/`. It runs git only: the person decided (pending entry 50) that nothing of a project runs outside a sandbox, so makibad never runs project code. It stops nothing.
- The merge gate (`src/daemon/gate.rs`, judged and recorded by `Door::judge` in `src/daemon/door.rs`, shared by the verbs `gate` and `merge`) runs no test either.

## 2. The question the Issue leaves open, and the options

The Issue's example ("the merge gate runs the new check against the declared tests of the other open pull requests") would have makibad run project code. That is what the person refused in pending entry 50. So the options are:

1. **Conservative, git only (recommended).** A pull request is *check-adding* when its own changes touch a path that may bring a check over `tests/`. While any other open pull request makibad follows in the same repository has a test commit, the gate holds it, naming those pull requests. Whether that test commit would really fail the check is not judged: every open test commit counts. No project code runs.
2. **makibad runs the check in a sandbox** over each open test commit merged with the candidate's head. It judges exactly what the Issue asks, but reverses pending entry 50 and needs a sandbox runner of makibad's own (a new capability, a build of minutes per open pull request inside a door call). Only the person can choose this.
3. **The other runs' workers run the check** in their sandboxes (as landing.rs asks after a landing) and report. That is a worker's word, not a check; the Issue asks for a check. Not proposed.

The rest of this note is option 1. Its difference from the Issue's text: "allowed ... when no declared test fails it" becomes "allowed when no other open pull request has a test commit"; a declared test that would pass the check still holds the merge (the person decides, below).

## 3. Design (option 1)

### 3.1 The owners

- What may bring a check over `tests/`: `src/daemon/landing.rs`, which owns that list (`WATCHED`, the person's list of Issue 461). A new, separate constant beside it, `CHECKS`, is `WATCHED`'s three folders plus `scripts/acceptance-check.sh` (a rule of the acceptance check: CI runs the base's copy over every open pull request). `WATCHED` is not replaced, and landing.rs's scan and notices are not changed (whether its notices should also read `scripts/acceptance-check.sh` is a proposed follow-up).
- Which pull requests are open and known: `prwatch::followed` (`src/daemon/prwatch.rs`), the set the merge verb already requires the candidate to be in. No second list.
- The refusal: the gate. `gate.rs` gains the git reads (3.2), `door.rs` the rows (`gate_rows`), the reads outside the lock (`gate_outside`) and the judgment (`judge`), beside the edited-tests rule (Issue 282), which has the same shape.

### 3.2 What the gate reads

In `gate_outside`, after `gate::evaluate`, for the pull request P at head H on base B (the ids the gate fetched):

1. `gate::check_paths(clone, B, H)`: the paths P's own changes touch (`git diff --name-only <merge-base B H> H`, with `core.quotePath=true` and the quoted names unquoted, as landing.rs reads them) that are under one of `landing::CHECKS`. Empty: P is not check-adding and nothing more is read.
2. Otherwise, each other followed pull request O of the same repository (any case), other than P's number and not read closed (`Followed.closed` false: a pull request read closed unmerged holds nothing even while its run is open or is a completed range run; read reopened, it holds again), read by `gate_rows` from `prwatch::followed` (task, pr, and its generations `gen_reg` and `gen_close`): `gate::pr_view` of O for its base branch (added at the diff review: a pull request into another branch is not named, since the check does not reach it there), then `gate::fetch(clone, repo, O, <that branch>)` (the gate's own fetch, git only, the refs under `refs/makiba/gate/`) and `gate::find_manifest(clone, <O's fetched base>, <O's fetched head>)`, so each pull request is read against its own base. With a manifest M: O waits (its number, task, M and declared paths). A fetch or read that fails: O is named as not read, with git's reason, and holds P as a waiting one does (never read as "no test commit"). Without a manifest: O is not named. For each waiting O the gate also notes whether O's own changes touch `landing::CHECKS` (the same `check_paths`, from O's base to O's head): then O is check-adding too, and the two hold each other (3.3).

All of 3.2 (every fetch and manifest read) runs in `gate_outside`, with the door's lock released and no transaction open, as the gate's own fetch does today; `judge` only re-reads the ledger and records.

### 3.3 The judgment

In `judge`, after the edited-tests rule and before the range rule, when the list of waiting and not-read pull requests is not empty:

- Under `merge_approval_mode` `acceptance`, an answer that would allow becomes `allow` false with verdict `merge_order`; reason: `<repo>#<P> changes <paths, at most 10> (it may add or tighten a check over tests/); open pull requests have test commits whose declared tests cannot change: #<O> (task <t>, test commit <7>: <declared>), ...; not read: #<O> (<why>). It waits until they land or are closed, or the person decides: the person merges it in the GitHub web UI`.
- Under `human`, `allow` stays, `warn` is true, the line goes into `warnings` (so the pending merge entry the person approves with their key shows it), and the reason carries `WARNING <line>: the person decides this landing`.
- A mutual hold (a waiting O that is check-adding too) is not resolved by makibad: the line adds `#<O> is check-adding too: the two hold each other; the person decides their order`, under both modes as above (refused under `acceptance`, a warning under `human`). No rule of makibad's lets one through first: whether one's check would refuse the other's declared test is exactly what makibad cannot judge without running project code (option 2).
- A refusal of an earlier rule keeps its verdict and has the line appended.
- A range task's refusal is a gate stop, as every refusal is (`belt::gate_stop`; the verdict `merge_order` is not `tests_edited`, so `refused` is true).

The `acceptance_gate` row gains `merge_order` when the list is not empty: `paths` (step 1), `waits_for` (each `pr`, `task`, `test_commit`, `declared`) and `not_read` (each `pr`, `task`, `why`). No new event kind, no schema change.

"Changed while the gate ran": `gate_rows` takes a snapshot of the candidates, each followed pull request of the repository other than P with its `task`, `pr`, `gen_reg` (newest `pr_opened` or `fix_pushed`), `gen_close` (newest `pr_closed` or `pr_reopened`) and `closed`. `judge` reads `gate_rows` again inside its `BEGIN IMMEDIATE` transaction, and any difference of that snapshot (a pull request newly recorded, a new head, a close, a reopen, a landing that left the set) makes the answer `rejected` with "the open pull requests of the repository changed while the gate ran; ask again", as a review or CI change does today. So a test commit recorded while the fetches ran cannot escape the hold. Issue 1506: when that snapshot is all that changed, a `merge` request or approval (the secretary's, the person's or makibad's) first runs the gate again on the rows as they are now, at most three runs in all, and records nothing of the runs it drops; the run that decides judges the new list whole. The `gate` verb, which lands nothing, answers as above after one run.

### 3.4 When the hold ends

O stops holding P when it is no longer followed: its `pr_merged` is recorded, or it was read closed (`pr_closed`) and its run left the followed set, or its run was closed. Then the next `merge` (or `gate`) call allows P. Nothing is watched or woken for it: the secretary asks again (the skill says when, 3.6).

### 3.5 State, ordering and restart

No state in memory beside the ledger. Each answer reads the followed set and git anew; a restart changes nothing.

### 3.6 Where the rule is written

- `skills/pull-request/SKILL.md`: in "What the gate checks", the rule (a pull request whose own changes touch `tools/`, `.github/`, `tests/common/` or `scripts/acceptance-check.sh` waits while another open pull request makibad follows has a test commit; the gate refuses it under `acceptance` with verdict `merge_order` naming them, and warns under `human`); in "Merging", what to do on `merge_order`: merge the named pull requests first, call merge again after their landing notice; when they wait for this one (each holds the other) or the person wants otherwise, tell the person. A new stop line is not added: the existing line 7 ("The merge gate refused") holds it; "Stop lines:" stays (tests/conveyor_skill.rs).
- `docs/acceptance-check.md`: a section "Merge order" with the rule and its limits.
- `docs/design/spec.md`: the `gate` row of the verb table (section 12) gains the rule and the verdict `merge_order`; the `acceptance_gate` paragraph gains the payload field `merge_order`. No event kind changes, so `src/spec.rs` and `tests/spec_matches_code.rs` do not change.

### 3.7 Files the build changes

- New: this note; the declared test `tests/merge_order.rs`; added at the diff review, `tests/merge_order_other_base.rs` (a pull request into another branch does not hold; one into the same branch does).
- `src/daemon/landing.rs`: the constant `CHECKS` (public in the crate); nothing else.
- `src/daemon/gate.rs`: `check_paths`; `Verdict` gains the merge-order lists.
- `src/daemon/door.rs`: `GateRows` gains the followed list of the repository; `gate_outside` reads 3.2 (each pull request number once); `judge` applies 3.3 and writes the payload field. Added in the build: the `merge` verb's refused answers (of `request` and of `approve`) carry `allow` false, as `gate`'s answer does; the declared test reads it.
- `src/daemon/prwatch.rs`: none, unless `followed` or its `Followed` fields must be made visible to `door.rs` (both are `pub(super)` already).
- `skills/pull-request/SKILL.md`, `docs/acceptance-check.md`, `docs/design/spec.md` as in 3.6.
- No existing test, no file under `.github/`, no script, no change to the merge gate hook or the acceptance checker, no schema change.

## 4. The declared test: `tests/merge_order.rs`

The world of `tests/gate_review_head.rs` (helpers copied into the file, none under `tests/common`): the door in this process on real git repositories (an origin, the project's clone with a GitHub-shaped `origin` rewritten by `insteadOf`, `refs/pull/<n>/head` published in the origin), a `gh` stand-in for `pr view` and the check-run and workflow-run reads, and each mode in a child of the test binary with `MAKIBA_MERGE_APPROVAL_MODE` set. Each pull request has its run (`review`, with a `pr_opened` at its head) so that `prwatch::followed` holds it. PR 314 is the case of Issue 312: its test commit adds `tests/knowledge_isolation.rs` and `tests/common/makibad.rs` (declared), then a fix; CI failed at the test commit and passed at head on one base; its worker's last diff review passed at its head with no blocker. PR 315 and PR 316 each have a test commit declaring a test of their own (`tests/pr315.rs`, `tests/pr316.rs`) and a published head.

1. Under `acceptance`, the `merge` request of PR 314 at its head while 315 and 316 are followed: `status` `refused`, `verdict` `merge_order`, the reason names `#315` and `#316`, `tests/common/makibad.rs` and both test commits' first 7 characters; no `merge_attempted` is written; the newest `acceptance_gate` row has `merge_order.waits_for` with exactly the pull requests 315 and 316 and their test commits.
2. Then `pr_merged` is recorded for 315: the `gate` answer for 314 is `merge_order` naming `#316` and not `#315`. Then `pr_merged` for 316: the answer is `passed` with `allow` true and no `merge_order` in the row.
3. Under `acceptance`, with 315 followed but its branch with no `Acceptance-Test` commit (and no 316): 314 is allowed (`passed`, `allow` true).
4. Under `acceptance`, a pull request whose own changes touch none of `tools/`, `.github/`, `tests/common/`, `scripts/acceptance-check.sh` (a test commit of `tests/test_calc.py` and a fix of `calc.py`), while 315 and 316 with test commits are followed: allowed (`passed`, `allow` true).
5. Under `human`, 314 while 315 is followed: `allow` true, `warn` true, the reason holds `WARNING` and `#315`.
6. Under `acceptance`, 314 while 315 is followed and its `refs/pull/315/head` is not published: refused `merge_order`, the reason names `#315` as not read.
7. Under `acceptance`, 314 while 315's run is still `review` and a `pr_closed` of 315 is recorded on it (read closed unmerged): allowed. Then a `pr_reopened` of 315 is recorded: refused `merge_order` naming `#315`.
8. Under `acceptance`, the mutual hold: PR 317's test commit declares `tests/pr317.rs` and also adds `tests/common/other.rs`; 314 as above; both followed, with passed CI and reviews. The `gate` answer for 314 is `merge_order` naming `#317` and holding "hold each other"; the answer for 317 is `merge_order` naming `#314` and holding "hold each other".
9. Under `acceptance`, a candidate recorded while the gate ran: the `gh` stand-in, when it answers `pr view` of 314 and a marker file is present, first runs this test binary in a helper mode (selected by an environment variable; the stand-in script itself is written through `tests/common/exe.rs`) that appends a new `pr_opened` of 315's run at a new head to `state.db`; 315 is followed before and after, with no test commit before and one after. The answer is `rejected` with "changed while the gate ran".

## 5. Known limits

- Over-approximation: an open test commit that would pass the new check still holds the merge; the person decides.
- Two check-adding pull requests that both have test commits hold each other; the gate names the mutual hold, and under `acceptance` neither lands until the person decides (in a range the two refusals pause it, belt.md's rule).
- The path list is fixed: a check over `tests/` added without touching those paths (a new test target that scans `tests/` alone, `Cargo.toml`, a `build.rs`) is not seen. A check-adding PR whose check lives in a new top-level test target and no helper passes.
- Only pull requests makibad follows count: one opened outside makiba, or of a run closed more than a day ago, is not seen.
- Tightening a check that lives in a test file outside those folders is not seen either; and a pull request that only removes a check is held as one that adds it.

## 6. A merge order the person sets (Issue 338)

Goal clause G5: what must not happen is stopped by something outside the agent. On 2026-11-23 the person approved a design on the condition that its pull request merges only after another Issue has landed; that condition was held only by the secretary's memory and a line in the pull request's body.

### 6.1 Recording

`merge` action `order` (secretary or person; no new verb or tool): `repo`, `pr` (A, the pull request that waits), exactly one of `after_pr` or `after_issue` (B, in the same repository) and `reason` (the person's decision, not blank). The Issue suggested `pr`, which records heads and needs a head and a task; an order has neither, and `merge` is the verb that owns merges. For an Issue, the order's project is the one active project whose recorded repository is `repo` (none: `not_found`; more than one: `conflict`, since a landing under the other would never count). In one transaction with its command: refused (`conflict`) while A has a merge act of makibad awaiting its landing (`door::act_awaiting`), since an accepted or enqueued act runs without a new judgement; otherwise `merge_order_set` (`repo`, `pr`, `after`, `number`, `project`, `reason`, `by`), or nothing for the same order again. No action lifts an order: it ends when B lands, or the person merges A in the GitHub web UI.

### 6.2 When B has landed

From the ledger only (`gate::person_orders`, `gate::order_landed`): a pull request B has landed with a `pr_merged` of it (repository in any case), of any run; an Issue B with a `pr_merged` of the order's repository (any case) on a run of the order's project whose `issue_refs` names `<project>#<n>`, of that run's current pull request (`belt::is_current_pr_sql`: a merge of a pull request the run has since replaced does not count). A landing makibad did not record is never read as one.

### 6.3 The gate

`gate_rows` reads the orders; `judge` uses the copy read again inside its `BEGIN IMMEDIATE` transaction, so an order or a landing recorded while the gate read GitHub and git is judged. `MergeOrder.after` holds the orders not landed (`person_holds`); `holds` keeps the meaning of section 3. After the block of section 3.3: with an order not landed, an answer that would allow becomes `allow` false with verdict `merge_order` under either mode, the reason naming each B, the order's event and its reason; an earlier refusal keeps its verdict and has the line appended. Under `human` it is a refusal, not a warning: the person decided already, and `merge approve` judges again, so neither a later secretary nor an approval with the key that forgets the order passes it. The payload field `merge_order` gains `after` (each `event_id`, `after`, `number`, `reason`, `by`) only then; with no order recorded nothing changes.

### 6.4 Status, state

`pull_requests[].merge_order` lists each order of the pull request with `landed`. No state in memory beside the ledger; a restart changes nothing.

### 6.5 Known limits

- A landing makibad did not record is not seen: A stays held until the person merges it by hand.
- An Issue is matched only through `issue_refs` of runs dispatched with that Issue, in a project whose repository is recorded.
- No lift; B must be in A's repository.
- An order refused for an act awaiting its landing leaves that act to land.

Test: `tests/merge_order_person.rs`.

## 7. A change of the acceptance checker alone does not wait (Issue 1419)

Goal clause G2: the flow of work does not wait for the person's turn. On 2026-12-06 the gate held #1376, whose only check path was `scripts/acceptance-check.sh` (a declared path with `..` or a link leading outside is refused), first for #1415 and then, once #1415 had landed and the person had signed the approval, for #1418, which had opened in between. Under a steady flow of test-first pull requests the wait never ends; the person merged #1376 in the GitHub web UI. Neither declared test was one the new check refused.

A probe was designed that would run the base's and the pull request's checker on each open test commit inside makibad's boundary and compare. The person answered no (pending entry 560) and chose the small rule instead (pending entry 561): a pull request whose only check path is the acceptance checker does not wait for open test commits at all. A test commit the changed checker would refuse is rebuilt after the landing, the cost section 1 describes, and recovered that way.

- `landing::holds_open_tests(paths)`: true when some check path is not `landing::CHECKER`. `gate::merge_order` returns with nothing held, reading no other pull request, when it is false; with any other check path (`tools/`, `.github/`, `tests/common/`, alone or beside the checker) the hold of section 3 is unchanged, and its line still names every check path.
- The same predicate decides `check_adding` (3.3's mutual hold): a pull request whose only check path is the checker is not held, so it does not hold another one in return.
- Unchanged: `landing::CHECKS`, `is_check_path` and their other readers (the queue readiness of `ready.rs`, Issues 567 and 585; the notices of `landing.rs`, which use `WATCHED`).

Known limits: a checker change that refuses an open test commit's declared test lands, and that test commit is rebuilt; the workers of open test commits get no notice when the checker lands.

Test: `tests/merge_order_checker_only.rs`.
