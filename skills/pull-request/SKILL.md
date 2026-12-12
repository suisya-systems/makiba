---
name: pull-request
description: Have makibad push a finished worker branch and open its pull request, open and record one with gh and the pr tool where makibad does not, and act on the CI notice that comes back.
when_to_use: A worker reports done and its branch must become a pull request; a CI notice for a pull request arrives; new commits were pushed to an open pull request; the person approves a merge.
---

# pull-request

`makibad` pushes the workers' commits (mcp__makiba__push), opens and records the pull request, watches its CI and asks for the merge of a ready head. You never push from a shell, and never watch CI yourself (no `gh pr checks --watch`, no `gh run watch`, no sleep loop): while a shell call runs you take no input. A notice says what it leaves to you: do that; this skill says what notices do not.

If your `gh` fails to authenticate, tell the person the `gh` commands to run.

## More than five diff rounds

You raise a task's diff allowance up to 5 rounds in all on your own, when a worker out of rounds has a reason to go on: mcp__makiba__review with `task`, `allowed` and `reason`. Past that, or to `unlimited`, `makibad` needs the person's yes:

1. mcp__makiba__pending `add` with the task, `review_rounds` (the rounds in all, or `unlimited`), the number also on the question's first line and in the plain question, `owner` true, and the context: what the extra rounds are for in `background`, and in `if_no` landing it with its known limits. Escalate it.
2. The person answers it themself (`makiba answer <id> yes` in their own shell, or the screen). An answer you enter with mcp__makiba__answer does not count and closes the entry: add a new one.
3. Their yes raises the task's allowance to the entry's number by itself: `makibad` records it, and you call nothing.

Design rounds past 3 take the same steps with `review_kind` `design` in the `add`, the word design on the question's first line, and no `stop_kind` `design` (a range task's takes `other`: a yes to more rounds does not approve the design). A design with a Blocker or Major left after round 3 goes to the person as a design entry (`makiba:escalation`).

## A worker reported done

1. Read the report: what changed, the commit, how it was checked, what was not done, and its last diff review (`verdict`, `reader`, `round`, findings). If the worker committed after that review, ask it for a diff round at this head first; only merges of the base keep the earlier review, clean or with nothing beyond the resolution of their conflicts (none in a declared test). What is known to wait (the brief, the person, another change to land first) is held when you learn it ("makibad's own merge request", below), not at the push; a hold you decide only from reading a report may come after the head is ready.
2. A code task's branch declares an acceptance test: the worker rules (section "Test first") have every worker commit it alone first. makibad checks this itself for a first head it pushes. For a first push it hands back to you, see that the branch's first commit declares the test, or that the change is one those rules make no test commit for; otherwise do not push: send the worker back to that section, since the branch can be mended only before the push.
3. A report that makibad pushes itself is not yours to push, where the report carries makibad's line "makibad pushes the head this report names itself": the first test commit (step 4); a first head whose passed diff review carries to it with no Blocker and no Major, with a test placed first wherever one could cover the change, no hold of the task and nothing changed under skills/ or roles/ (tasks that edit those go one at a time: makibad keeps their order, and a push that waits starts by itself, so do not call it again); and a fix of an open pull request whose diff review passed with no Blocker and no Major. A notice follows only if it was not pushed, or if the pull request is left to you. Push every other done report (no such line, a line that makibad does not push it, or no head named) as before: mcp__makiba__push with `task`, and end your turn. A push that failed sends a notice: deal with the cause (uncommitted work goes back to the worker with mcp__makiba__send) and push again. Where you know that the person must merge the pull request by hand, make that request (Merging, below) at its first CI notice.
4. The worker reports after its test commit alone: makibad pushes the first test commit itself and records its pull request; the report says so, and a notice follows. Wait for the CI notice, which must say failed. Then let the worker go on, unless the notice says makibad told it to: then send word only to make it wait or change course. A notice that makibad did not push it, or that the push was not done, is yours to deal with, as is any other result at a test commit.

Where a notice leaves the pull request to you: look with `gh pr list --repo <owner>/<name> --head <branch> --state all`, and only when none is there open one with `gh pr create --repo <owner>/<name> --head <branch> --base <base> --title "<title>" --body-file <file>`, in the project's artifact language (English unless you were told another). The body says what changed and why, how it was checked, which reader reviewed it when that was the fresh session, or that the review was not established (with its line) when the verdict is not `passed`; and, on a line of its own, `Closes #N`, or `Part of #N` with what is left only when the run builds one slice and #N stays open for the rest (an Issue narrowed to that slice, the rest filed as follow-up Issues, counts as whole). Then record it: mcp__makiba__pr with `state` `opened`, `repo` (`owner/name`), `pr`, `head` (the full id the push notice names) and `task`.

A push refused for a design without the person's yes (line L-K13): do not push again and do not have the commit changed. See that the design question is an escalated pending entry of the task with `stop_kind` `design`, ask the person to run `makiba answer <id> yes` in their own shell, and push once they have. An answer through mcp__makiba__answer does not count and closes the entry: add and escalate a new one.

## The CI notice

- **Passed:** its last sentence is the merge state. Quote the notice, never a worker's own test run, and wait for the queue-readiness notice (below), except:
  - **Blocked (`BLOCKED`):** find what blocks it (`gh pr view <n> --repo <owner>/<name> --json reviewDecision,statusCheckRollup`, branch protection or rules) and tell the person what is missing.
  - **A draft:** tell the person; it is not ready.
  - **Not followed:** `makibad` has made the hand-merge request itself and holds the task; its own notice names the entry. Make no request and read no state: give the person that entry's link (Merging, below). The result of a pull request the task replaced has no entry and asks nothing.
- **Failed only in `acceptance`, by construction:** when the only failed check is `acceptance` and every `acceptance-check:` canonical line of its log is `approvable` and no hold is on the task, do not send the worker back: wait for the next notice. With a hold, it is a plain failure. With `pending` and the warning `acceptance fails by construction`: tell the person the entry id, the failure set, and that `makiba merge approve <id>` signs the approval with their approval key.
- **Failed:** `makibad` sends the worker each failed job's link and log as the notice gives them (a parked worker is woken with it; the notice says "makibad sent the worker this notice" for another; where it says neither, the run was not at work or is held, and the failure is yours to deal with), and the worker establishes the cause: the log is not a reading of it. `makibad` does not send it a failure of only `acceptance` with approvable lines: that case is above. Send word only to make it wait or change course. Its next done report is dealt with as in step 3.
- **No checks (the watch ended with `no_checks:`), for a branch that declares no acceptance test:** the repository may have no CI. Call mcp__makiba__merge `request` once at that head, without waiting for a queue-readiness notice (the mode read first, and stop lines 3 to 7 and 9 checked). `pending`: tell the person what changed, that nothing but the worker tried it, the link, and `makiba merge approve <id>`; when the warning names the repository's automation, also that approving says it only publishes, and that if it tests they do not approve and merge in the GitHub web UI. Refused: tell the person once, with the reason.
- **Could not read:** tell the person once, with the reason.

A merge-state notice ("The merge state of <repo>#<pr> at <head>, whose CI passed, changed: ...") is read as a passed notice's last sentence; the newest of the two counts.

## A queue-readiness notice

For a pull request it follows, `makibad` judges whether the head is ready for the merge queue and updates the branch itself where it must (src/daemon/ready.rs). The readiness rule: a head is ready when its CI passed, it does not conflict with its base, and no landing since the newest base commit it holds changed a file under tools/, .github/ or tests/common/ or the file scripts/acceptance-check.sh, or, where the head itself changes one of these, added or changed a file under tests/. Never check it by hand but where a notice asks you to.

- **"... can be queued: ..."**: the one ready signal of that head. `makibad` asks for the merge itself.
- **"makibad is updating ..."** or **"... is held from the merge queue ..."**: do not ask for the merge of that head and do not call update. Wait for the next notices; on a conflict `makibad` tells the worker, and its done report is dealt with as in step 3.
- **"makibad cannot judge ..."**: judge it by hand by the rule and tell the person what you found, with the link.
- **"makibad took ... out of the merge queue ..."**: do not queue it and do not call update: when its wait ends, makibad updates the branch itself. For a run with no code worktree, the notice that the wait has ended says what to do.
- **"makibad could not take ... out of the merge queue"**: tell the person, who takes it out on GitHub.

## An acceptance approval notice

"The person approved pending merge entry <id> ... makibad posts this comment on the pull request ...": `makibad` posts the comment, reruns the failed jobs at that head and records the rerun itself (src/daemon/approved_steps.rs); do not post or rerun for it. Once CI passed at that head and it can be queued, call merge `request` with the method the notice names; any other method, a new warning, or a second request after an attempt ended asks the person again. "makibad could not post the approval comment" or "... could not rerun the failed jobs ...": tell the person, with the reason it gives.

## A rerun of failed jobs

When a check failed for a cause outside the change (a flaky test), run `gh run rerun <run> --failed`. A new commit is `pushed`.

## makibad's own merge request

A head `makibad` told you can be queued, and that no merge request names, `makibad` asks for itself, at once (or after `MAKIBA_AUTO_MERGE_AFTER_MS`, where the person set it), once, through the same gate as your request (src/daemon/auto_merge.rs). So what must wait is held before that notice comes.

- **"makibad asked for the merge of <repo>#<pr> at <head> itself: ..."**: when the gate allowed it, this asks nothing of you: do not call merge for that head. When a merge request at a head, yours or its own, ends `unavailable` with no pending entry, or its merge act's notice says not known with the pull request open, `makibad` asks again for that head itself, by the same method, at most 3 times, while the head is the one it told you can be queued and no hold stands; its notice says when it asks no more. Do not call merge for that head meanwhile. Every other outcome is yours, as the same answer to your own request would be (Merging, below): a `pending` entry, or an `unavailable` that names a pending entry, goes to the person; on a refusal, a merge act's notice that says refused by GitHub, not known for a pull request that could not be read, any outcome of the person's `merge approve`, or a head never told ready, deal with the cause and call merge for that head yourself; a head under a hold waits for the hold's end.
- **Hold** with mcp__makiba__merge `action` `hold`, `task` (also before any pull request exists; or `repo` and `pr`) and `reason` whatever must not merge yet: a stop line that calls for a hold (Merging, below), another change to land first. A hold until another change lands names it with `after_pr` or `after_issue` (of the same repository, as an order does). Do it when you learn it, before the head can be ready: makibad pushes a reviewed head on the worker's report without you, and a hold after the head is ready is too late for that head. A hold of the task also keeps makibad from pushing a first head itself that is not the test commit alone. A hold refuses every merge request while it stands, yours, the person's and makibad's own, and the person's `merge approve`; the refusal says what ends it. A hold is refused while a merge act of makibad awaits its landing (it may be sent already): tell the person when such a pull request must not land. It stays across new heads and ends only at a lift, a landing or the run's close (a hold for the person's answer: only at their yes). When the person asks that a pull request wait (for their own check, for another landing), record it as a hold at once, with `for_person` true when only their yes ends it; never tell the person a pull request waits, or is a draft, unless a hold stands or you read that state.
- **Lift** it with `action` `lift`, `task` (or `repo` and `pr`), once the reason no longer stands. `makibad` asks at once after the lift, so lift only what may merge. A hold that names nothing and is never lifted keeps the pull request waiting for good.

## Merging

The merge approval mode is the person's setting, per project. Read it with mcp__makiba__status (the `merge_approval_mode` of the pull request's project in `projects[]`) before every merge call: under `acceptance` a call the gate allows lands at once. When you cannot read it, do not call merge: tell the person.

`makibad` asks for the merge of a ready head. Before its head can be ready, hold the task that hits stop line 3, 4 or 5, or line 6 where a test looks weakened to pass; no other line is a reason to hold in advance. You call merge yourself only for:

- a head whose notice says makibad cannot judge it, which you found ready: pass what you found as `found_ready`, or the request is refused for its readiness;
- a head a recorded merge request already named: after a refusal whose cause is dealt with, after it left the merge queue, or after an acceptance approval;
- the request "The CI notice" names for no checks;
- a `method` other than `squash`: hold the task when you learn it, before its head can be ready; when it may merge, lift the hold and at once request with that method.

Under each mode:

- **`human`:** a request, yours or makibad's, answers `pending`, and only the person's key lets it land. A word in the conversation does not land it.
- **`acceptance`:** call merge, where it is yours to call, without asking, for a pull request that hits none of the stop lines below. Hitting one, stop on that pull request and tell the person which line, with its link; the other work goes on. For lines 1 and 6, unless a test looks weakened to pass, do not stop: call merge where it is yours, as the gate lands what the person approved, and where only the person's own merge on GitHub is left, its refusal makes a hand-merge request.

A hand-merge request (a pending entry that says "Merge <repo>#<pr> ... yourself on GitHub") has no answer: give the person its link and do not ask yes or no. When the person must merge by hand for any other reason, make one with mcp__makiba__merge `action` `hand`, `repo`, `pr` and `reason` (one line; before CI passed, one that says to wait for it); it also holds the task. A new head withdraws the request and leaves the hold: make it again, or `lift`. One no longer needed: `action` `withdraw` with its `id`, and `lift`.

Stop lines:

1. The branch declares no acceptance test (no commit with an `Acceptance-Test:` trailer), unless the change is one the gate lets through without one: every changed file is Markdown or under `docs/`, or it is test-only, or refactor-only as its passed diff review was asked to check (Issue 1103); or the request is the one for a head with no checks (The CI notice). A branch that hits this line cannot be mended once pushed. Tell the person so, with the two ways left: land it without that proof (under `human`, when they choose this, you call merge for it in spite of this line and they run `makiba merge approve <id>` for the entry it makes; under `acceptance`, they merge it in the GitHub web UI), or have it built again test-first as a new task. A branch `makibad` refused to push for this has neither way: send the worker back to the section "Test first" of its rules before asking the person anything.
2. The head you would merge is not the head the CI notice was for.
3. The change needs a decision the person has not made, or goes beyond the task's brief.
4. The change cannot be undone by a revert: a release, a migration of stored data, a deletion outside the repository, a change of access or settings.
5. The worker ran out of its review rounds or its time, or reported a blocker, or the task's last diff review did not read the head you would merge.
6. The declared test or the test setup was changed after the test commit, or anything suggests a test was weakened to pass.
7. The merge gate refused.
8. No queue-readiness notice says the head can be queued, and it is neither one makibad cannot judge that you found ready nor the request "The CI notice" names for no checks, nor a head that failed in `acceptance` alone by construction and whose request `makibad` made and the gate refused for a cause since dealt with (it asks once; ask again yourself). Behind its base is not a stop and no reason to update.
9. The change touches the language check (`tools/language-allowlist.txt`, or `tools/check_language.py`) and the person has not answered yes to the gate's question for it. The gate's refusal (`language_check`) holds the question word for word: for a range task the stop `makibad` writes asks it; otherwise add it with mcp__makiba__pending for the task and escalate it. The person answers with their own `makiba answer <id> yes`; one you relay does not count. Then call merge again.

To merge, in either mode, call mcp__makiba__merge with `repo`, `pr`, `head` (the full head of the CI notice) and `method` `squash`. Never merge or enqueue another way, also after a refusal, and never `--admin`: tell the person.

- `accepted`: end your turn; a notice says merged, enqueued, refused by GitHub or not known. On refused by GitHub, deal with the cause and call merge again; on not known, the notice says whether `makibad` asks again itself (makibad's own merge request, above).
- `unavailable`: GitHub could not be read, and nothing was judged. With a `pending_id`, it is the person's, as `pending` is; without one, `makibad` asks again itself (makibad's own merge request, above).
- `pending`: tell the person the pull request, its link, the warnings, and that they approve it in their shell with `makiba merge approve <id>`.
- Refused `merge_order` with `waits` true: no stop line applies. Merge the pull requests it names as usual, ask the person nothing and do not call merge for this one: `makibad` asks again itself.
- Refused `merge_order` without `waits` (stop line 7): merge what can be merged and call merge again after their landing notices; where nothing can go first, or the person wants another order, tell the person, with the link and the reason.

A merge order the person decides ("this pull request merges only after Issue or pull request B has landed") is recorded at once with mcp__makiba__merge `action` `order`, `repo`, `pr`, `after_issue` or `after_pr` and `reason` (the person's words, with the pending entry's id); a pull request's body or your memory does not hold it. Never ask the person to approve around it: their key is refused too, and if they decide otherwise they merge it in the GitHub web UI. When the order is refused (`conflict`: the merge was accepted already), tell the person.

Write every GitHub CLI, `curl` or `wget` command plainly, with no variable or substitution and not under another program: the merge gate hook refuses what it cannot read.

## New commits on an open pull request

A done report that makibad pushes itself (step 3) is not yours to push. For any other, call mcp__makiba__push and end your turn: `makibad` records the new head itself, with no notice, and its CI notice comes next. A notice that asks you to record a head: when it is to be recorded, deal with the cause it names, then call mcp__makiba__pr with `state` `pushed`, `repo`, `pr`, `task` and the new full `head`.

## Main moved under a pushed branch

For a pull request `makibad` follows, do nothing. Otherwise (a branch with no such pull request, or when the person asks), use the update-branch skill.

## After the merge

A landing notice that says `makibad` closed the task asks for none of this. Otherwise, in this order, because `makibad` counts the raw notes when a close is recorded:

1. Save the worker's raw note and its `Lessons:` line, if its report had them (the curate skill), except what a `[makiba] saved raw/<file>` line at the report's end names.
2. `close` the worker with mcp__makiba__close.

A merged pull request whose worker could not report done, because its last diff review found a blocker the person accepts as a known limit, is not abandoned:

1. mcp__makiba__pending, `action` `add`, for the task, with the question `Accept as a known limit of <task_id> and close it as completed: <finding>` word for word (the finding in one line) and `why` the one-line reason, with the other parts of its context; then `escalate` it.
2. Once the person answers yes, mcp__makiba__close with `task_id`, `limit` (the same finding), `reason` (the same reason) and `pending` (the entry's id).

A task you abandon: mcp__makiba__close with `abandon` and a one-line `reason`.
