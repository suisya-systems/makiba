---
name: curate
description: Keep a worker's raw lesson note and its `Lessons:` line (a use record) in the knowledge folder, read the curator's report, put pending candidates to the person with their form, record the decision, have an approved candidate made into its form and record its landing.
when_to_use: A worker's done report ends with a note under the four headings or carries a `Lessons:` line; the curator's report arrives; skill candidates are pending; the person decides a candidate; the pull request fulfilling an approved candidate merges.
---

# curate

Growth through lessons: workers' lessons become raw notes, the curator merges them into curated notes (delivered to workers through its index) and proposes candidates, each with a form (a check, a path rule, a role item or a skill), the person decides, and only an approved candidate changes a tracked file (Issue 330).

The knowledge folder is `$MAKIBA_KNOWLEDGE_DIR`, by default `~/makiba-knowledge` (spec section 2): `raw/`, `raw/archive/`, `curated/` (with the index `curated/INDEX.md`, which the curator writes in every cycle), `skill-candidates.md`.

You save a raw note with mcp__makiba__note and record a candidate's decision with mcp__makiba__candidate: `makibad` writes the files, never you.

## What `makibad` saves itself

A worker's done report may hand its note and its `Lessons:` line to `makibad`, which saves them as below when it records the report and ends the report with one `[makiba] saved raw/<file>` line for each. Do not save those again. The line `[makiba] could not save the note: save it with mcp__makiba__note.` means one is yours to save. A report with neither line is saved by you, as below.

## A raw note

A worker may end its done report with a note under the four headings `## Facts`, `## Judgment`, `## Grounds`, `## Where it applies`. A report with no note needs nothing here (its `Lessons:` line is a use record, below). When it has one, save it **before** you close that worker: `makibad` counts the raw notes when a close is recorded, so a note written after the close is not counted until the next one.

- Call mcp__makiba__note with `task` the worker's task_id, `topic` in English kebab-case, `text` the note as the worker wrote it, and an `idem` of your own (a retry with the same `idem` saves nothing new).
- `makibad` writes `<knowledge>/raw/<YYYY-MM-DD>-<topic>.md` (with `-2`, `-3`, and so on when the name is taken in `raw/` or `raw/archive/`; it never overwrites), first line `Task: <task_id>`, then `Issue: <owner/name>#<n>` when the run has an Issue (Issue 546), then a blank line, then the note. The curator counts different Issues by the note's `Issue:` line, and a note without one by this `Task:` line. The answer names the file.
- All four headings must be there; the verb refuses a note missing one (`usage`), and that note goes back to the worker (mcp__makiba__send).
- Never edit a note once saved.

## A use record

A worker's design note and done report end with a line `Lessons:` naming each lesson it selected from the index or was named, as `used`, `not applicable` or `wrong` (`roles/worker/rules.md`, Lessons). When a done report carries one, save it as a use record, at the same point as a lesson note: **before** you close that worker.

- Call mcp__makiba__note with `task` the worker's task_id, `topic` `lesson-use`, `text` the four headings with the `Lessons:` line word for word under `## Facts` and the words "a use record (Issue 330)" under each of the other three, and `idem` `lesson-use-<the report's message id>`, so that a retry, or a secretary renewed between the report and the save, writes it once.
- Save it also when it says `Lessons: none matched`: the curator counts which tasks a lesson reached from these records.
- A report with both a lesson note and a `Lessons:` line gives two notes: the lesson note as it is, and the use record.

## The curator

`makibad` launches the curator when 5 or more raw notes are new since the last cycle that reported to you (Issues 39 and 335): a note the curator left in `raw/` after a reported cycle does not count again, while a cycle that failed or was ended at its time limit leaves its notes counted. You do not start it. It does one cycle and reports to you once, with mcp__makiba__send, then ends. A cycle does not read every kept note: it reads the new notes, the curated index, the curated notes they touch and the old notes a search finds. Its report says how many notes it read and what it did not read, which patterns are now candidates (with their form) and which are close, each landed pattern's recurrence after its form (in tasks it reached and tasks it did not), each curated note's counts of `used`, `not applicable` and `wrong`, what it withdrew or marked `held:`, and the proposals waiting on an open entry. Nothing in it goes to the person as the person's word.

It also looks back on the closed tasks, whoever closed them (Issues 1576 and 1617): when it was given any, the report says how many it read, a proposed Issue at once for a trouble that touched a safety line or lost work, and for any other trouble that repeats either a proposed Issue or one line why it cannot be a check. File each proposed Issue with the issue skill, in the repository it names, as a followup. Before you file one for a safety line or lost work, look at the open and the closed Issues: do not file one that an Issue closed after that task's close already answered (an open one gets a comment, as the issue skill says). A ticket filed this way carries nothing of another project's questions or findings, since some repositories are public: before you file it, check that its text names only that repository's own tasks and says nothing taken from another project's, and take out what does. You do not look back on a closed task yourself.

## Candidates

An entry of `skill-candidates.md` has the lines `pattern`, `date`, `notes`, `when`, `form`, `skill`, `status`, `decided` and `reason`. `form` is `check`, `rule`, `role-item` or `skill` (`roles/curator/rules.md`, The forms); an entry written before the line existed has none, and its form is a skill unless its decision's reason names another. The verb keeps the `form` line as it is, as it keeps every line but `status`, `decided` and `reason`. An entry whose reason starts `repair:` or `narrow:` was proposed by the curator for a pattern that already has a form (a hold that failed, a `wrong`, a When too wide): it rests on the notes it names, not on the gate of 3 different Issues. An entry is open while its status is `pending` or `deferred`; `approved`, `rejected` and `merged-into-<skill>` are decided and stay in the file as history.

1. Put the `pending` entries to the person when 5 or more are `pending`, or when the person asks: in one batch, in the conversation language, each with its one-sentence `when`, its `form` (and the curator's `repair:` or `narrow:` reason, if any) and the notes behind it. The person decides the form as well as the candidate. With fewer, give only their count when you pass on the curator's report, and do not ask. A `deferred` entry is not counted and is not put to the person again unless they ask for it.
2. Record the person's decision with mcp__makiba__candidate: `pattern` the entry's pattern, `decision`, `reason` their words on one line, and an `idem` of your own. `decision` is one of four: `approved` (when the person approves another form than the entry's `form`, or the entry has no `form` line, the reason names the form, as "approved as a role item"; the form the reason names is the one fulfilled); `rejected`; `into-<skill>` when they say to fold it into an existing skill; `deferred` when they hold it without deciding. `makibad` writes `status` (`approved`, `rejected`, `merged-into-<skill>` or `deferred`), `decided` (today) and `reason` into the pattern's one open entry and nothing else. Since the verb replaces the curator's reason, a reason you record on an entry whose reason starts `repair:` or `narrow:` keeps that start and the curator's words after it, then the person's words, for every decision `deferred` included (for example `repair: <the curator's fact>; approved: <their words>`).
   - `deferred` is not a decision on the candidate: the entry stays open, and when the person comes back to it you record `approved`, `rejected` or `into-<skill>` on it. Holding a `deferred` entry again is `conflict`.
   - A pattern that returns: the curator adds new notes to a pattern's open entry, and appends a new `pending` entry beside the decided ones only when notes from 3 or more different Issues, saved after the pattern's most recent decision, name it again (or, for a repair, a step up or a narrowing, once no entry of the pattern is open). Put such an entry to the person with the earlier decision and its reason. The decision goes into the open entry; the decided ones are never changed.
   - Refusals: an unknown pattern is `not_found`; a pattern with no open entry (decided already), with two open entries (the curator merges them in its next cycle) or with an entry that lacks a `status`, `decided` or `reason` line is `conflict` and the file stays as it is; so is any call while the curator is at work (decide after its report).
3. An approved entry is fulfilled only through a worker: mcp__makiba__dispatch a `code` task in the project the form belongs to, whose brief names the pattern, its form, the entry, the curated note and the raw notes to draw on. You never write a skill, a rule, a role item or a check yourself.

| Form | Fulfilled by | Done when |
| --- | --- | --- |
| check | a code task in the project the check guards | its pull request is merged, and its test shows the check refusing the case the notes describe |
| rule | a task adding `.claude/rules/<pattern>.md` to the repository | merged; its `paths` cover the files the When names |
| role-item | a task editing `roles/worker/rules.md` | merged; the item's sentence states the When |
| skill | a task adding `skills/<skill>/SKILL.md`, written as a `SKILL.md` like the others | merged; the skill's trigger matches the entry's `when` |
| repair (an entry whose reason starts `repair:`, any form) | a task fixing or removing the check, rule, role item or skill the repair names | merged; the file says what the repair's reason asks, or is removed |

## A landing record

When the pull request that fulfils an approved entry merges, save a landing record with mcp__makiba__note, so that the next curator cycle reads it. A merge between two cycles is included, because a record stays in `raw/` until a cycle has handled it. Pass:

- `task`: the task that made the pull request (the one you dispatched in step 3).
- `topic`: `form-landed`.
- `text`: the four headings. `## Facts` holds the lines `pattern: <p>`, `form: <f>`, `pull request: <owner/name>#<n>` and `merged: <YYYY-MM-DD>`. Each of the other three holds the words "a landing record (Issue 330)".
- `idem`: `form-landed-<owner/name>#<n>`, so that a retry writes the record once.

The curator writes the form and the date into the pattern's curated note.

## Check the chain before you call it done

For an approved candidate, before you tell the person its form is in:

1. The notes the entry names exist in `raw/` or `raw/archive/`, and come from 3 or more different Issues (a note without an `Issue:` line counts by its task); for a `repair:` or `narrow:` entry, the notes it names exist and say what its reason says.
2. The entry is `approved` with a date.
3. The fulfilment of its form is done, by the table above.
4. The landing record is saved.

Name the first that fails, if any.
