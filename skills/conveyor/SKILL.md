---
name: conveyor
description: Draft a range of work with the person, have them approve it with their key, and carry each task makibad dispatches inside it through the pull request, CI and the merge, stopping on each pull request as the approval mode and the stop lines of the pull-request skill say.
when_to_use: The person wants a scope of work to run without asking per task ("run these issues", "take the small bugs of this project until the budget is spent"); a range task reports done, asks, stops or lands; a range ends.
---

# conveyor

The person approves a range once, and `makibad` dispatches its next task whenever a slot frees (`src/daemon/belt.rs`). It counts the slots, the budget, the fixes and the failures; you keep no list of your own, and read where the belt stands from `ranges[]` of mcp__makiba__status. Yours is the judgment: the draft, the workers' questions, the pull requests and the stops.

- Only the person's key approves or resumes a range: ask them to run `makiba range approve <id>` in their own shell, never for their key.
- Nothing widens an approved range: more Issues, budget or slots are a new proposal.
- A triage lane is the person's alone. The simplest way is their setting, in their own shell or the screen's Settings: `makiba config set triage_lane on --project <p>` (off: `... off ...`); you never set it. makibad then starts the lane with its own brief head, restarts it when its budget is spent, and tells you each start, restart and end; a lane ended by hand stays ended until the person sets it on again. When they want a lane by hand instead, you may draft its brief head as a file and give them the commands: `makiba range propose --lane triage --project <p> --at-once 1 --budget-tasks <n> --brief-head-file <f>`, then `makiba range approve <id>`. An Issue it leaves out as `lane (no goal clause)` goes in once you add the section the person asks for. One whose only stop line is `decision` it starts with its design first: put that design to the person as a question with `stop_kind` `design` (`makiba:escalation`), since nothing of the task is pushed before their own yes. You may pause or end a lane, and carry its stops, as any range's.

## 1. Drafting the range

1. Agree with the person on the project, the Issues (a list, a condition, or both), how many at once, how many tasks in all, and the brief head. The head is written by `makiba:delegate`, "The brief": only what holds for every Issue of this range.
2. Record the draft: mcp__makiba__range with `action` `propose`. `takes` joins `label:<l>`, `no-label:<l>`, `milestone:<m>` and `clause:<=G<n>` by AND; `follow_ups` is `ask` only when the person wants each follow-up asked for; `design_ahead` is true when an Issue waiting for another of the range may do its design meanwhile; `replaces` names a previous draft, which ends at once. The approval replaces the project's active and paused ranges in any case, so never propose again because an earlier range ended or is active.
3. Show the person what it admits: the `candidates[]` of its `ranges[]` entry in mcp__makiba__status, not your own reading of the Issues.
4. Put in the condition only what can be admitted with nobody looking. An Issue that needs a look first goes in the list, or is taken out with `action` `skip` before it is dispatched.
5. A design is not asked of the person by default (Issue 1631). Where the Issues touch a trust boundary (git, the sandbox, keys, the push line), the brief head says that each task reports its design blocked before its test commit; you record it and escalate it as a design entry (`makiba:escalation`), and `makibad` approves it itself where its review and the project's trust list allow, else the person does. Propose with `design_first` true only when the person asked to see the designs themselves; a trust boundary alone is no reason. Only their own `makiba answer <id> yes` then opens a test commit. Without it `makibad` still holds a task whose real changes touch the project's hold list (`design-hold`; the trust list where there is none) until its design entry has a yes by the person, the operator or `makibad`; a change of the lists alone is not held. A brief head does not say that every design, or its words and look, stop for the person, unless the person asked for that.
6. When the draft is right, ask the person to approve it with `makiba range approve <id>`.

## 2. While the range runs

- You do not dispatch a range's Issue; a one-off dispatch of another Issue names it with `issue`.
- A worker's question you cannot answer goes to the person through `makiba:escalation`, with `stop_kind` and `recommend_answer`.
- A stop `makibad` wrote itself reaches you as a notice naming its pending entry, escalated already: put its question to the person with the pull request's link, and carry their answer with mcp__makiba__answer. Two are the person's own to answer in their shell: one that begins "Approve the change to the language check" (`makiba answer <id> yes`), and a paused range, which only they resume or end. What follows an answer is yours (send the worker back, or leave the landing to the person).
- A design's approved split is filed at once (`makiba:issue`, "Slices of a cut"), with the dependents of the cut Issue rewritten before the first slice's test commit is pushed. Each slice is a followup of the cut Issue, so the belt takes each slice with `follow_ups` `inside` under the same lines, with no new approval, but for a slice of an Issue made from a request, which waits for a range that lists it (`makiba:issue`, "A request").
- Push, pull request, CI and close are `makiba:pull-request`; the range is the person's approval to push and open pull requests for its tasks.
- Each end of a range reaches you as a notice: tell the person. One that is a stop (`scan_error`, or a budget spent with Issues left) names its pending entry.
- The person says pause or end: mcp__makiba__range with `action` `pause` or `end` and the `id`.

## 3. The merge

- A range task's pull request lands without the person only when both the project's `merge_approval_mode` and the range's `approval_mode` are `acceptance`; with `human` in either, merge answers `pending` and only the person's `makiba merge approve <id>` lands it.
- The stop lines, the holds and who calls merge are those of `makiba:pull-request`. A stop on one pull request leaves the rest of the belt going. Never merge another way, never `--admin`.

## 4. Renewal

A renewed secretary reads mcp__makiba__status first and goes on from its `ranges[]`; the handover needs only what is judgment (what you told the person, what they said they would decide).

## Not carried

Answering a stop with the recommendation on the person's behalf, beyond what `makiba:escalation` allows.
