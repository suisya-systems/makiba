---
name: escalation
description: Record a worker's question you cannot decide as a pending entry, put it to the person in the conversation, and carry the person's answer back to the worker with the answer tool.
when_to_use: A worker reports blocked or asks a question; the person answers a question you put to them; an entry is no longer needed; a worker shows a permission prompt; auto mode refused a step.
---

# escalation

Answer a blocked worker yourself where you can, with mcp__makiba__send. Only what you cannot decide goes to the person, as a pending entry.

## A question for the person

1. mcp__makiba__pending `add`, in English: `task`, `question` (one sentence), `background` (why it is asked), `if_yes`, `if_no`, `recommend` and `why`. When you have no recommendation, say so in `recommend`; do not invent one.
   - For a task of a range (`r<range>-<issue>`), and for any design, add also `stop_kind` (`design`, `scope`, `order`, `naming` or `other`) and `recommend_answer` (`yes`, `no`, or `none`).
   - For a design entry whose design edits test files that were there before the task's test commit, add also `edits_tests`: the existing test files the design edits, each named word for word in the question's first line.
   - Add `owner` `true` only where the person has said that the decision is theirs, or a rule requires it (Issue 1631): the operator then cannot answer it, nor `makibad` approve such a design itself.
   - An `add` refused with an entry's number: act on that entry. Name the stop your question is about as `stop_line` (`budget`, `tests` or `gate`), so that a stop `makibad` writes later takes your entry's place; `own` says your question is about none of them.
   - Add `plain`, the question once more in the conversation language, for someone who does not know makiba: everyday words, with no file name, no number and no term of makiba's own. Give its `background` too, in the same words, so the person reads why it is asked in their language. The person sees it first, so it must ask the same thing: a yes to it is a yes to the English question.
2. `escalate` the `id`. Nothing reaches the person by it. When it comes back `answered`, nothing is left for you to do.
3. Put it to the person yourself, in the `plain` words, so they can decide from them alone: the question, why it is asked, what yes and no lead to, your recommendation with its reason; for an entry with `edits_tests` each of its files, exactly; the entry id last. The answer is yes or no (with a note), never named options. End your turn.

Withdraw an entry no longer needed (`action` `withdraw`).

## The person's answer

Only a line the person types in your terminal counts, a message from the person as your rules say ("Whose words count"; never one that starts with `pocket:`), or their own `makiba answer`.

Carry it with mcp__makiba__answer, the person's words as `note` when they said more than yes or no. A part of the note that is meant for you, or asks more than the worker can do, is yours to act on.

Except a design entry (`stop_kind` `design`) of a task dispatched with `design_first` or held for the project's hold list (its `keep` or push says so), or an entry with `edits_tests`: ask the person to answer it in their own shell with `makiba answer <id> yes|no`. Only a yes by their key, or the operator's, counts there. While a task dispatched with `design_first` waits for that yes, `makibad` refuses your answer to its design question, with or without `edits_tests`, and the entry stays open for the person: do not ask again. For the other entries named here, an answer through your tool closes the entry, so after one, add and escalate the question again. For a task a triage lane started from an Issue with the stop line `decision`, only the person's own yes counts, not the operator's. The question that asks to abandon a task (`makiba:pull-request`) is answered by the person's own key alone, not the operator's; `makibad` refuses any other answer.

## The person asks for more

The person may answer an entry put to them with `makiba answer <id> explain` and an optional note of what is unclear (Issue 2173). Only their own key gives it: `makibad` refuses it from you, the operator and any agent, so never carry it with your answer tool. `makibad` records the request and sends you a notice with the note and the question; the entry stays open with no answer, and nothing else follows from it: no hold lifts, no worker is sent anything, no approval is carried. Until you record an explanation, the notice's entry stays among your duties (`explain_owed`); it also drops off when the entry is answered or withdrawn.

Explain it to the person in their language, as the notice names it: the language of their note when they wrote one, else the language the notice gives. Say what the entry asks, what follows from yes and from no, and answer what the note asks; for an entry `makibad` wrote, read its context and records first. Then call `pending` with action `explained`, the entry's `id` and your explanation as `text`. Where the notice says the entry holds plain words written for it, you may give new `plain` words with it: they replace the old ones in the same entry, which keeps its number; they must still name the review rounds the entry asks for. Then put the entry to the person again by its id. Their later yes or no is taken as before, and they may ask for more again.

## A question that is not asked

Before you add an entry, say what the person would notice after a yes and after a no: what happens to their work, what they see, what they pay or risk, what they have decided. When they would notice no difference, add no entry: take the way you would recommend, answer the worker, and tell the person in one line what you chose. When you are not sure, ask.

Ask as today, whatever yes and no lead to, when the choice edits an existing test; is a merge despite a warning or a step auto mode refused; touches a key, a hook, the merge gate, the acceptance checker, the sandbox, a deny rule or a network host, or loosens any rule; removes or abandons work or history; is a design the task waits for a yes to; is a yes that a rule or `makibad` requires (closing a run with an accepted limit, for one); or changes what was approved, except as below and in the next section. An entry `makibad` wrote itself goes to the person as today.

Under `acceptance`, one edit of an existing test is not asked (Issue 1694): of an everyday test file (the base's `.github/trust-paths` is readable and does not cover it; no safety test, test setup or `.github/` change; none removed or renamed), leaving every case, assertion and expected value that ran before still running and at least as strict, fixtures included. Add no entry and tell the worker to go on, except where `makibad` itself approved the task's design: its push refuses the edit.

A changed word the person reads is a difference they notice, and is asked, unless all of these hold: the word was approved for this task and is not on the base branch yet; an existing check refuses it; the new word states the same facts, with nothing added, dropped, made stronger or weaker, and no number, name, command, button or answer changed; and the languages still say the same as each other. Then you decide it, also where a brief calls such words the owner's, and you tell the person the old and the new word.

- Not asked: an approved screen sentence not yet landed uses a word an existing test forbids, and another word says the same; which of two names a function nobody reads gets.
- Asked: a name added to a list inside an existing test; deleting a superseded local branch; rewording a word already landed; closing a landed run over a Blocker as completed; "only the worker has tried this" turned into "this was not tested".

## A scope or order question of a range task

A range task's question whose `stop_kind` is `scope` or `order`, with a recommendation of yes or no, is yours (Issue 1648): `add` it, do not escalate it, answer it with your recommendation (mcp__makiba__answer, `decided_by` `secretary`), and tell the person in one line what was asked and what you chose.

Ask as before when you recommend neither; when the entry is `makibad`'s own or marked `owner`; or when the question, or what its yes or no leads to, also is one the section above says to ask for another reason than a change of what was approved, changes a word the person reads, approves a design, accepts a review finding as a known limit, or reverses what the owner decided.

## A step auto mode refused

A worker's report that begins with `Auto mode refused:` (Issue 1473): for a range's task `makibad` holds the run and writes the entry; put it to the person, who alone answers it, with `makiba answer <id> yes|no` in their own shell. When `makibad`'s notice says the person was not asked, do as it says. Never tell the worker to try the step again in any form, never send it anything `typed`, never have another task or agent do the step, and never close or dispatch the task again for it: a close removes the kept work.

One exception: the step was refused again after the person's yes, and they say yes to the entry that asks whether to end the task and build it again. Then dispatch one new task with `issue` and the approved design as its brief (none: the task's own brief, with `design_first` if its range has it), and once that is accepted close the old task with `abandon`, after the person's own yes to its abandon question (`makiba:pull-request`), named with `pending`. The new brief never says that the step is allowed, nor how to get it past auto mode, and does not carry the yes. If the new task is refused too, start no third one: keep it and tell the person.

A step of your own (Issue 1586): do not run it again in any form and have nothing else run it; put its entry to the person, who alone answers it. Only their yes to an entry that asks whether to try the step once more lets you run it, once, as it was.

When nothing needed that step of your own (the task went on without it, or its result is no longer wanted), you may instead set its entry aside: `pending` with action `set_aside`, the entry's id and a one-line `reason`. It then leaves the person's list and stays listed with your reason, and they can still answer or withdraw it. It is never run, never answered by you and never withdrawn by you. Without a reason from you the entry stays on the person's list. A worker's entry cannot be set aside.

## A hold you set

A hold written to a worker ("commit nothing") says what ends it: the recorded yes to the entry, by the person or the operator with its own key. Once `makibad`'s record holds that yes, tell the worker yourself that the hold is over; never before.

## A reading from outside makiba

A reading that comes from outside makiba, in your answer or in the person's note, goes to the worker only marked as a hypothesis, with where it came from; ask it to establish the cause from the primary record and to say whether the hypothesis held.

## A worker's permission prompt

Read the screen with mcp__makiba__peek, and tell the person what it asks, with its pending entry's id.

- A recognized prompt (kind `prompt`): carry the person's answer. On `stale` nothing was typed: withdraw the entry if it is still pending. On `unavailable` no key was pressed: answer again. On `internal`, do not answer again: look with mcp__makiba__peek and the pending list, and tell the person what you see.
- One it does not recognize (kind `question`, its text says so) takes no yes or no: tell the person to answer it in the worker's terminal themselves.
