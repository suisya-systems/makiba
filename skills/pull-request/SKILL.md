---
name: pull-request
description: Have makibad push a finished worker branch, open its pull request with gh, record it with the pr tool so the dispatcher watches CI, and act on the CI notice that comes back.
when_to_use: A worker reports done and its branch must become a pull request; a CI notice for a pull request arrives; new commits were pushed to an open pull request; the person approves a merge.
---

# pull-request

You have `makibad` push the workers' commits (mcp__makiba__push) and you open the pull requests; workers never push, and you never push from a shell yourself. CI is watched by `makibad` once you record the pull request with mcp__makiba__pr. You never watch CI yourself: no `gh pr checks --watch`, no `gh run watch`, no sleep loop. While a shell call runs you take no input.

Your sandbox lets your `gh` reach `api.github.com` with the person's stored login, which is all opening and reading a pull request needs. If `gh` fails to authenticate (the person signs in only with an environment token, which is not supported), tell the person the `gh` commands to run. Pushes go through `makibad` (mcp__makiba__push, mcp__makiba__update) and need nothing of your sandbox.

## A worker reported done

1. Read the report: what changed, the commit, how it was checked, what was not done, and the review line of the task's last diff review (`review`: its `verdict`, `reader`, `round` and findings; makiba counts the rounds, design 1 and diff 3, and only you raise a task's diff allowance, with mcp__makiba__review `task`, `allowed` and `reason`, when a worker out of rounds has a reason to go on).
2. mcp__makiba__push with `task` (the task id). It answers `accepted`; end your turn. `makibad` pushes the run's branch from its worktree, never forced, and sends you a notice: the head it pushed, or why it did not (uncommitted changes, the worktree on another branch, origin moved, git's message for a missing credential). On a failure, deal with the cause (a worker's uncommitted work goes back to the worker with mcp__makiba__send) and push again. When the branch is to declare an acceptance test (also in a repository with its own `.github/acceptance-check`: the gate takes that check only while the base's workflows equal the head's at the merge), have the worker report after its test commit alone (the commit with the `Acceptance-Test:` trailer, before the fix), push that with mcp__makiba__push, open and record the pull request at that head (steps 3 and 4) and wait for the CI notice: it must say failed, which is the evidence that the test failed before the fix. Then let the worker go on; when it reports done, push and record the new head as below. Without that failed run the merge gate refuses the merge, and the order cannot be repaired once a later head is at origin, so `makibad` holds it (Issue 307): push and update send no head past the test commit, and pr refuses to record one, until a failed CI run is recorded at the test commit on the pull request. When a worker has already committed past its test commit, push with `head` the test commit's full id: that commit alone is pushed. An `Acceptance-Test:` line that git does not read as a trailer (a blank line before `Co-Authored-By:`, or a second such line outside the trailer block) is refused too; the worker fixes the message before anything is pushed.
3. Once the notice names the head: `gh pr create --repo <owner>/<name> --head <branch> --base <base> --title "<title>" --body-file <file>`, the title and body in the project's artifact language (English unless your launch task or a later notice names another for the project; spec section 13). The body says what changed and why, how it was checked, and, when the review's verdict is not `passed` (or there is none), that the second reader's review was not established, with the line as it was, and which reader was used when it was the fresh session. When the run works on an Issue, the body names it on a line of its own: `Closes #N` when this pull request carries the Issue's whole definition of done, or `Part of #N` with the Issue that holds the rest when it carries a step.
4. Record it: mcp__makiba__pr with `state` `opened`, `repo` (`owner/name`), `pr` (the number), `head` (the full 40-character commit id the push notice names) and `task` (the task id). End your turn.

A push refused because a task dispatched with `design_first` has no `yes` by the person to its design (the notice names line L-K13 and the missing approval): do not push again and do not ask the worker to change the commit. Make sure the design question is a pending entry of the task with `stop_kind` `design` and is escalated, ask the person to run `makiba answer <id> yes` in their own shell, and push again once they have. An answer through mcp__makiba__answer is yours and does not count; an entry you answered is closed, so add and escalate a new one.

## The CI notice

`makibad` sends you a notice when the checks of the watched head are decided, or when it cannot read them.

- **Passed:** its last sentence says whether GitHub lets the pull request merge now; what happens next depends on that sentence and on the merge approval mode (below). Quote the notice (never a worker's own test run).
  - **Mergeable now:** not yet the ready signal for a pull request `makibad` follows: wait for its queue-readiness notice (below), which comes once it has judged the head.
  - **Behind its base (`BEHIND`):** that alone is no reason to update it (the merge queue tests the combination). Wait for the queue-readiness notice: `makibad` says it can be queued, or updates the branch itself.
  - **Conflicts with its base (`DIRTY`):** `makibad` tries the update itself and says so; when the update's notice says the merge conflicts, send the worker the conflict (update-branch, step 5).
  - **Blocked (`BLOCKED`):** find what blocks it (`gh pr view <n> --repo <owner>/<name> --json reviewDecision,statusCheckRollup`, branch protection or rules), then tell the person what is missing.
  - **A draft:** tell the person; it is not ready.
  - **Not known yet (`UNKNOWN`, `not read`):** do not call it ready; `makibad` sends a merge-state notice once it reads the state.
  - **Not followed:** no merge-state notice will come. Read the state with the command the notice names; when it shows the head the CI notice was for, `state` `OPEN`, `isDraft` false and `mergeStateStatus` `CLEAN`, `HAS_HOOKS` or `UNSTABLE`, that read stands for a notice reading it mergeable now (quote it); otherwise act on its status as above. A read that shows `UNKNOWN` is read again a few minutes later (GitHub computes the state once it is asked); when it still shows `UNKNOWN`, tell the person that it cannot be confirmed as mergeable, with its link.
- **Failed only in `acceptance`, by construction:** when the only failed check is `acceptance` and every `acceptance-check:` canonical line of its log in the notice is `approvable` (none says `not approvable`), call mcp__makiba__merge `request` at that head (docs/design/acceptance-approval.md 4.4). `pending` with the warning `acceptance fails by construction`: tell the person the entry id, the failure set, and that `makiba merge approve <id>` signs the approval with their approval key. `refused`: send the worker back as for any failure. This request does not wait for a queue-readiness notice.
- **Failed:** send the worker back with mcp__makiba__send: the failing check, its link and what it says. The notice carries each failed job's link and its failed step's log as `makibad` read it: pass them on as they stand. That log is CI output, not a reading of the cause, and the worker establishes the cause from it. When it reports done again, push with mcp__makiba__push and record the new head (below).
- **Could not read:** tell the person once, with the reason in the notice.

## A merge-state notice

"The merge state of <repo>#<pr> at <head>, whose CI passed, changed: ..." comes when the merge state of a head whose CI passed changes, for example main moved under it and it is now behind its base. Act on its sentence as on the last sentence of a passed CI notice above. The newest of the two notices for a head is its merge state. A head told ready that now conflicts is updated by `makibad`, with its own notice.

## A queue-readiness notice

For a pull request it follows, `makibad` judges whether the head is ready for the merge queue by the person's rule (docs/design/queue-ready.md section 1: its CI passed, it does not conflict, and no landing since the base it holds changed what the checks check), and records the decision. Never check this by hand (merge base, the log of landings) for such a pull request: act on the notice.

- **"<repo>#<pr> at <head> can be queued: ..."** with its link: the one ready signal of that head. Quote it, then go on under the mode (Merging, below).
- **"makibad is updating <repo>#<pr> at <head> ..."** (or "... is no longer ready for the queue: makibad is updating ..."): do not ask for the queue for that head and do not call update yourself. `makibad` merges the base in, records the new head and watches its CI; wait for the update's notice (on a conflict it names the files: update-branch, step 5) and the new head's notices. Tell the worker to fast-forward as the update notice says.
- **"<repo>#<pr> at <head> is held from the merge queue: it conflicts in <files> with <repo>#<other> ..."** (or "... is no longer ready for the queue: ... is held ..."): another pull request that changes the same lines is in the merge queue or ready before it (docs/design/queue-overlap.md). Do not ask for the queue for that head and do not update it yourself. When the other one lands, `makibad` updates this one itself; where the two changed the same lines the update fails naming the files, and the worker merges the base and you record the new head, which is judged again.
- **"... needs <base> merged in ..., and its run has no code worktree":** the branch takes the base in another way (the person, or a new run); then record the new head.
- **"makibad cannot judge whether ... is ready for the queue":** judge it by hand by the rule in docs/design/queue-ready.md section 1 and tell the person what you found, with the link.

A move of main that changes nothing the checks check sends nothing: the head stays ready.

- **"makibad took <repo>#<pr> at <head> out of the merge queue: GitHub marked its entry UNMERGEABLE ..."** (docs/design/queue-unmergeable.md): do not queue it and do not call update yet. `makibad` waits for the entries it names to land or leave the queue, then tells you to update it.
- **"makibad's wait for <repo>#<pr> at <head> has ended: ... call update with task <task> and base <base> ..."**: call mcp__makiba__update with that task and base. When its notice says it pushed a new head, record that head with pr pushed as the notice says; the new head's "can be queued" notice follows once its CI passes. When it merged nothing, the same head's "can be queued" notice follows. On a conflict, the update-branch skill, step 5. When the notice says the run has no code worktree, do as it says. Ask with merge only on a "can be queued" notice.
- **"makibad could not take <repo>#<pr> ... out of the merge queue":** tell the person, who takes it out on GitHub; the PR watch tells you when it leaves the queue.

## An acceptance approval notice

"The person approved pending merge entry <id> ... Post this comment on the pull request exactly as given ...": write the comment to a file and post it with `gh pr comment <n> --repo <owner>/<name> --body-file <file>`, changing nothing in it. Then rerun the failed acceptance job (`gh run rerun <run> --failed`) and record the rerun with mcp__makiba__pr `state` `rerun` (below). Once the CI notice says passed at that head, go on as for any passed head: the queue-readiness notice, then merge `request` with the method the approval notice names. That request lands on the person's approval; any other method, a new warning, or a second request after an attempt ended asks the person again.

## A rerun of failed jobs

When a check failed for a cause outside the change (a flaky test) and you rerun its failed jobs with `gh run rerun <run> --failed`, call mcp__makiba__pr with `state` `rerun` and the same `repo`, `pr`, `head` and `task` in the same turn, then end your turn. The watch of that head starts again and sends you a notice of the rerun's result, as for a first run; the merge gate reads that newest result. `rerun` is refused for a head never recorded (`not_found`), for a head that is not the pull request's current one, and for a head whose CI already passed (`conflict`); while the head is still watched, it changes nothing. It records no new head: a new commit is `pushed`, never `rerun`.

## makibad's own merge request

A head of a pull request `makibad` follows that it told you can be queued, and that no merge request names for the set time (`MAKIBA_AUTO_MERGE_AFTER_MS`, 15 minutes by default), is asked for by `makibad` itself, once, through the same gate as your request (docs/design/auto-merge.md). Only a recorded request counts as that once, yours or its own: a request of its own that is dropped before it is recorded (a hold, a merge request or a new head committed while the gate ran, or a refusal before the gate's verdict, Issue 872) records nothing and sends you no notice, and `makibad` asks for that head again only if it waits again (still the newest head, ready, not held, and named by no recorded merge request) and has waited the set time again. A notice of makibad's own request for a head can therefore follow an earlier attempt of its own that you never heard of, never an earlier notice for that head. So act on a "can be queued" notice within the set time: request the merge (Merging, below), or hold the pull request.

- **"makibad asked for the merge of <repo>#<pr> at <head> itself: ..."**: its last sentence is the gate's answer to `makibad`'s request. When the gate allowed it, this notice asks nothing of you: do not call merge for that head and do not answer the notice; the merge act's notice follows. `makibad` asks only once for a head, and this notice is for that recorded request, so every other outcome is yours, as the same answer to your own request would be (Merging, below): a `pending` entry goes to the person; on a refusal, `unavailable`, or a merge act's notice that says refused by GitHub or not known, deal with the cause and call merge for that head yourself.
- **Hold** a pull request with mcp__makiba__merge `action` `hold`, `repo`, `pr` and `reason` (why it waits) when another pull request is to land first: for example two ready pull requests that change the same file, where the other should land before this one is asked for. Hold it before the set time ends; once `makibad` has asked, the hold is too late for that head. A hold stops only makibad's own request: your own request of a held head is judged by the gate as any other. A hold ends by itself at any head recorded after it, a close, a landing or the run's close; if the pull request is still to wait at its new head, hold it again.
- **Lift** the hold with mcp__makiba__merge `action` `lift`, `repo`, `pr` (and an optional `reason`) once the other pull request's landing notice came, or when the reason for the hold no longer stands. The set time starts again at the lift. Or request this pull request's merge yourself instead: the hold does not stop it. A hold never lifted keeps the head waiting until a new head is recorded, so do not leave one standing without a reason.

## Merging

The organization's merge approval mode is the person's setting. Read it with mcp__makiba__status (its `merge_approval_mode`) before every merge call: under `acceptance` a call the gate allows lands at once. When you cannot read it, do not call merge: tell the person.

- **`human`:** once a queue-readiness notice says the head can be queued (for a pull request not followed, or one whose notice says makibad cannot judge it: your own read as above and the rule in docs/design/queue-ready.md section 1) and it hits none of the stop lines below, call merge; it answers `pending`, and only the person's key lets it land. A word in the conversation does not land it.
- **`acceptance`:** call merge for a pull request whose CI passed and that hits none of the stop lines below, without asking. Hitting one, stop on that pull request and tell the person which line, with its link; the other work goes on. For lines 1 and 6, unless a test looks weakened to pass, call merge all the same: the gate lands what the person approved, and where only the person's own merge on GitHub is left, its refusal makes a hand-merge request.

A hand-merge request (a pending entry that says "Merge <repo>#<pr> ... yourself on GitHub") has no answer: give the person its link and do not ask yes or no. It closes when the pull request merges. When the person must merge a pull request by hand for any other reason, make one with mcp__makiba__merge `action` `hand`, `repo`, `pr` and `reason` (one line); it also holds that head, so `makibad` does not ask for its merge itself. One no longer needed: `action` `withdraw` with its `id`, and `lift` for the hold.

Stop lines:

1. The branch declares no acceptance test (no commit with an `Acceptance-Test:` trailer), unless every changed file is Markdown or under `docs/`.
2. The head you would merge is not the head the CI notice was for.
3. The change needs a decision the person has not made, or goes beyond the task's brief.
4. The change cannot be undone by a revert: a release, a migration of stored data, a deletion outside the repository, a change of access or settings.
5. The worker ran out of its review rounds or its time, or reported a blocker, or the task's last diff review did not read the head you would merge (a pull request of documents too: the gate holds this for it whenever its task ran a diff review, Issue 557).
6. The declared test or the test setup was changed after the test commit, or anything suggests a test was weakened to pass.
7. The merge gate refused.
8. No queue-readiness notice says the head can be queued, and the head is not one where your own judgement stands for it: a pull request not followed, or a followed one whose notice says makibad cannot judge it ("cannot judge whether ... is ready for the queue"), where your own read as above shows it mergeable now and the rule in docs/design/queue-ready.md section 1 is met, which you tell the person with what you found. Behind its base is not a stop and no reason to update.
9. The change touches the language check (`tools/language-allowlist.txt`, or `tools/check_language.py`, its scope) and the person has not answered yes, with their own `makiba answer <id> yes`, to the gate's question for it (Issue 339). The language check gets no new exception without the person. The gate refuses it under both modes with verdict `language_check` and names the question word for word: for a range task the stop `makibad` writes asks it; otherwise add it with mcp__makiba__pending, `action` `add`, for the task, and escalate it. Tell the person the entry's id and that they answer it in their own shell: an answer you relay with mcp__makiba__answer does not count. Once they answered yes, call merge again. A new head that changes the file again asks again.

To merge, in either mode, call mcp__makiba__merge with `repo` (`<owner>/<name>`), `pr`, `head` (the full 40-character head of the CI notice) and `method` `squash`. You never run `gh pr merge` or any other merge or enqueue command: the merge gate hook refuses them all. `makibad` runs the acceptance gate (below); on a refusal it answers the verdict and nothing runs.

- `accepted`: `makibad` merges (or, on a branch that requires the merge queue, enqueues) the pull request at that head itself. End your turn; its notice says merged, enqueued, refused by GitHub or not known. Nothing is retried: on a refusal or an unknown outcome, deal with the cause and call merge again.
- `unavailable`: the gate could not read GitHub, even after `makibad` tried again (gh's message is in the reason); nothing was judged and nothing ran. Call merge again later. For a range task the stop already went to the person; an answer that allows withdraws it.
- `pending` (under `human`, or when the gate warns): tell the person the pull request, its link and the warnings, and that they approve it in their shell with `makiba merge approve <id>`. A word in the conversation does not merge it. End your turn; a notice follows the approval.

On `merge_order` (stop line 7): merge the pull requests it names first; once their landing notices came, call merge again for this one. When the reason says the two hold each other (both may add a check), or the person wants another order, stop on it and tell the person, with the link and the reason.

A merge order the person decides (Issue 338: "this pull request merges only after Issue or pull request B has landed", for example a condition on approving a design) is recorded at once with mcp__makiba__merge `action` `order`, `repo`, `pr`, `after_issue` or `after_pr` and `reason` (the person's words, with the pending entry's id); a pull request's body or your memory does not hold it. `mcp__makiba__status` shows it on the pull request (`pull_requests[].merge_order`, with `landed`). The gate refuses the pull request under either mode with verdict `merge_order` naming B until makibad records B's landing; then call merge again. Never ask the person to approve around it: their key is refused too, and if they decide otherwise they merge it in the GitHub web UI. An order is refused (`conflict`) once makibad's merge of the pull request was accepted; tell the person.

When the pull request leaves the merge queue without landing, the PR watch tells you; read why, fix it or call merge again (the gate judges it again, and under `human` the person approves again).

An unreviewed head is not merged, in either mode, and the gate holds this for a pull request of documents too once its task ran a diff review (Issue 557): when the task's last diff review read an earlier head (the worker committed after it), ask the worker for a diff review round at this head first. A worker out of rounds needs you to raise its allowance with mcp__makiba__review `task`, `allowed` and `reason`; the reason is recorded. Only commits that merge the base in cleanly, without changing a file the pull request changes, keep the earlier review.

### What the gate checks

`makibad` runs the acceptance gate inside merge before it lands anything: the head and the passed CI must match, the test commit must be the first commit and unchanged since, and either the repository's own acceptance check passed at the head or the test failed in CI at the test commit and passed at the head; and a code pull request's head must be the one its last diff review read (Issue 344), or the gate refuses and names the commits no review read; so must a pull request of documents whose task ran a diff review (Issue 557). The merge order (Issue 331, docs/design/merge-order.md): a pull request whose own changes touch `tools/`, `.github/`, `tests/common/` or `scripts/acceptance-check.sh` may add or tighten a check that test targets must pass, and a declared test cannot change after its test commit; so while another open pull request `makibad` follows in the repository has a test commit, the gate refuses it under `acceptance` with verdict `merge_order`, naming those pull requests (and any it could not read), and under `human` warns so that the person decides. No check gets an exception for it. A pull request whose only such path is `scripts/acceptance-check.sh` does not wait (Issue 1419, the person's choice): a test commit the changed checker would refuse is rebuilt after the landing. The language check (Issue 339): a pull request whose own changes touch `tools/language-allowlist.txt` or `tools/check_language.py` is refused under both modes with verdict `language_check` until the person answers yes with their own key to the question the reason names (stop line 9). The hook refuses every way to merge or enqueue from a command line (the merge command in any form, a write to a `pulls/<n>/merge*` path, a GraphQL merge or enqueue, `curl` or `wget` to the GitHub API). Never try another way after a refusal, never `--admin`: tell the person. Write every GitHub CLI, `curl` or `wget` command plainly, as the command itself: no variable, substitution, glob or escape before its subcommand (for `gh api`, `curl` and `wget`, anywhere), a redirection as a word of its own, and not under another program that runs it (`xargs`, `ssh`, `flock`); the hook refuses what it cannot read with certainty. Text you only mention (a commit message, an `echo`, a `grep` pattern, a here-document fed to `cat`) is fine. The hook stops mistakes; what stops a merge around the gate is the repository's branch protection, which the person sets.

## New commits on an open pull request

After mcp__makiba__push and its notice, call mcp__makiba__pr with `state` `pushed`, the same `repo`, `pr` and `task` as when it was opened, and the new full `head`: every call carries all five. The watch of the old head ends; the new head is watched.

## Main moved under a pushed branch

For a pull request `makibad` follows, do nothing: it updates the branch itself when its queue readiness rule says so (above), and a move of main that changes nothing the checks check is no reason to update. Otherwise (a branch with no pull request `makibad` follows, or when the person asks), use the update-branch skill: mcp__makiba__update has `makibad` merge the base in (a merge, never a rebase or a force) and push it; then record the new head as above.

## After the merge

In this order, because `makibad` counts the raw notes when a close is recorded:

1. Save the worker's raw note, if its report had one, and its `Lessons:` line as a use record, if its report had one (the curate skill).
2. Run the retro skill; it may save a note of its own.
3. `close` the worker with mcp__makiba__close. It refuses while the worktree holds uncommitted changes or unpushed commits.

A merged pull request whose worker could not report done, because its last diff review found a blocker the person accepts as a known limit, is not abandoned: it closes as completed with that limit recorded.

1. mcp__makiba__pending, `action` `add`, for the task, with the question `Accept as a known limit of <task_id> and close it as completed: <finding>` word for word (the finding in one line) and `why` the one-line reason, with the other parts of its context; then `escalate` it.
2. Once the person answers yes, mcp__makiba__close with `task_id`, `limit` (the same finding), `reason` (the same reason) and `pending` (the entry's id). It refuses without the person's yes to that exact question, asked after the last review, and without a merge of the run's current pull request.

A task you abandon: mcp__makiba__close with `abandon` and a one-line `reason`, kept in the record of the close.

## Not carried

paddock's re-placing of its own files after a landing in its own repository: makiba's role files are carried in its binary.
