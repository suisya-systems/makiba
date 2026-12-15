---
name: skill-audit
description: Audit the skills of a repository. Judge each skill under `skills/` as kept, to retire or to merge into another, with its reason, put the list to the person, and file what they approve as Issues. The audit itself changes no file.
when_to_use: A repository holds 20 or more skills under `skills/`; you put a batch of 5 or more pending candidates to the person (`makiba:curate`); the person asks for an audit of the skills.
---

# skill-audit

Skills are made from approved candidates and by hand, and nothing removes one by itself. When there are many, the audit finds those no work needs any more and those that say the same thing twice. You judge and list; the person decides; a worker makes the change.

1. **The skills.** Name the repository as `<owner>/<name>`; never guess it, ask. Read each `skills/<skill>/SKILL.md` of its default branch with `gh`, never from a worker's worktree: its `name`, `description` and `when_to_use`, and all of its steps, with each verb, tool and file they name checked against that branch.
2. **Their use.** For a skill made from a candidate, find the curated note of its pattern in the knowledge folder and its latest line `landed: skill, <owner>/<name>#<n>, <date>` for that repository: a repair lands again, and what came before it does not count. Count its use since that date yourself: the curator's report gives counts over all time, not since a landing. The use records are the files `<date>-lesson-use*.md` in `raw/` and `raw/archive/` of the knowledge folder, dated by their name; search them for the pattern's name (`grep -l`) and keep those dated after the landing. Keep only the records of that repository: those whose `Issue:` line names `<owner>/<name>`, and those without an `Issue:` line whose `Task:` line names a task of that repository's project; another repository's records say nothing of this one's skill. Count `used`, `not applicable` and `wrong` for the pattern by different Issues (a record without an `Issue:` line counts by its `Task:` line). No record since the landing is no evidence either way: the use is unknown, not none. A skill with no `landed:` line was written by hand and has no counts: say so, and judge it by its trigger and its steps without them.
3. **The judgment.** Each skill gets one of:
   - `retire`: use records since its landing give `not applicable` or `wrong` in 3 or more different Issues and `used` in none; or its curated note is `held:` by a check or a rule that does what the skill does; or its trigger or its steps name a verb, tool or file the repository no longer has. Unknown use alone retires nothing.
   - `merge into <skill>`: its trigger and another skill's describe the same situation in other words, or all of its steps are steps of the other. Of a group of skills that would merge into one another, one is kept as the destination (the one with the wider trigger, then the one more used) and each other merges into it; a destination is itself never to retire or to merge.
   - `keep`: neither.
   Each judgment carries its reason on one line: the counts, the hold, the missing name, or the two triggers side by side.
4. **The list.** Put it to the person in one message: the skills to retire, then those to merge, each with its reason; then the number kept. Nothing changes without their yes, skill by skill.
5. **What they approve.** For each retirement or merge they approve, file a followup with `makiba:issue` in that repository: the skill, what becomes of it and its reason; for a merge, which steps move into which skill; and that a removed or renamed skill of makiba also has its copy removed from where `makibad` placed it, since placing removes nothing. A worker builds it as any other Issue. Tell the person what you filed, and what they declined.
