---
name: curate
description: Keep a worker's raw lesson note and its `Lessons:` line (a use record) in the knowledge folder, read the curator's report, put pending candidates to the person with their form, record the decision, and have an approved candidate made into its form.
when_to_use: A worker's done report ends with a note under the four headings or carries a `Lessons:` line; the curator's report arrives; skill candidates are pending; the person decides a candidate.
---

# curate

Workers' lessons become raw notes; the curator merges them into curated notes, which workers select from, and proposes candidates; the person decides; only an approved candidate changes a tracked file. `makibad` writes the files of the knowledge folder (`$MAKIBA_KNOWLEDGE_DIR`, by default `~/makiba-knowledge`), never you.

## Notes and use records

A done report that ends with a line `[makiba] saved raw/<file>` has that note saved: do not save it again. Save with mcp__makiba__note, **before** you close the worker (a close counts the notes), what a report carries and no such line names:

- A lesson note (the four headings): `task`, `topic` in English kebab-case, `text` the note as the worker wrote it. One refused for a missing heading goes back to the worker.
- A `Lessons:` line, `Lessons: none matched` too: `topic` `lesson-use`, `text` the four headings `## Facts` (the line word for word), `## Judgment`, `## Grounds` and `## Where it applies` (each "a use record (Issue 330)"), and `idem` `lesson-use-<the report's message id>`.

## The curator's report

A cycle does not read every kept note: its report says how many it read and what it did not read, the candidates with their form, what is close, and what the measures show.

File each proposed Issue in it with the issue skill, in the repository it names, as a followup. Before you file one for a safety line or lost work, look at the open and the closed Issues with `mcp__makiba__issue`, `action` `list` and `words`: once for the open ones, and with `state` `closed` and `closed_since` (that task's close) for the closed ones, which come a part at a time: while `complete` is false, ask again with `from` set to `next`; on a `conflict`, start again without `from`; file only once `complete` is true. Do not file one that an Issue closed after that task's close already answered. A ticket carries nothing of another project's questions or findings, since some repositories are public: check that its text names only that repository's own tasks, and take out what does not.

## Candidates

An entry of `skill-candidates.md` is open while its `status` is `pending` or `deferred`; `approved`, `rejected` and `merged-into-<skill>` are decided. Its `form` is `check`, `rule`, `role-item` or `skill`; an old entry with no `form` line is a skill, unless its decision's reason names another. One whose `reason` starts `repair:` or `narrow:` is for a pattern that already has a form.

1. Put the `pending` entries to the person when 5 or more are `pending`, or when they ask: in one batch, each with its `when`, its `form` (the person decides that too), its `judgment` (the curator's reason for proposing it; an old entry without one says so), a `repair:` or `narrow:` reason, the notes behind it, and an earlier decision on the pattern with its reason. With fewer, give only their count with the curator's report. A `deferred` entry is not put again unless the person asks. A batch of 5 or more also starts an audit of the skills (`makiba:skill-audit`), put to the person after the batch.
2. Record the decision with mcp__makiba__candidate: `pattern`, `decision` (`approved`, `rejected`, `into-<skill>` to fold it into an existing skill, or `deferred`) and `reason`, their words on one line. When they approve another form than the entry's, or it has none, the reason names the form ("approved as a role item"), and that form is made. The verb replaces the curator's reason: one that starts `repair:` or `narrow:` is kept in front of theirs (`repair: <the curator's fact>; approved: <their words>`). While the curator is at work it is refused: decide after its report.
3. An approved entry is made only by a worker: mcp__makiba__dispatch a `code` task with `pattern` and `form`, whose brief names the pattern, its form, the entry, the curated note and the raw notes to draw on.

| Form | A task that | Done when merged and |
| --- | --- | --- |
| check | adds it in the project it guards | its test shows the check refusing the case the notes describe |
| rule | adds `.claude/rules/<pattern>.md` to the repository | its `paths` cover the files the When names |
| role-item | edits `roles/worker/rules.md` | the item's sentence states the When |
| skill | adds `skills/<skill>/SKILL.md` | the skill's trigger matches the entry's `when` |
| `repair:` or `narrow:`, any form | fixes or removes what it names | the file says what the reason asks, or is removed |

## Before you say the form is in

Before you tell the person the form is in, check that the notes the entry names exist and come from 3 or more different Issues (one without an `Issue:` line counts by its task; for `repair:` or `narrow:`, that they say what its reason says), that it is `approved` with a date, and that it is done by the table. Name the first that fails.
