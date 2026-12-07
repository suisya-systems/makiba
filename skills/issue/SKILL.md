---
name: issue
description: Open a GitHub issue with gh from fixed sections and a goal clause, with its dependencies written as one "Depends on #N #M" line at the end of the body.
when_to_use: A decision, a piece of work or a follow-up needs an issue in a repository; you would otherwise write an issue body freely.
---

# issue

The triage scan reads dependencies only from the same line as the keyword (`Blocked by`, `Depends on`, `Requires`); references under a heading are read as no dependency. A line that starts with one of those keywords and names no Issue number ("Depends on the belt's step 2.") leaves the issue out of the range and the scan as `dependency_unreadable`. So every issue you open ends with one dependency line, or none.

## Steps

1. The repository is always named as `<owner>/<name>`; never guess it. Ask the person when the request does not say.
2. Pick the kind and write the sections, in the project's artifact language (English unless your launch task or a later notice names another for the project; spec section 13):

| Kind | Headings, in order |
| --- | --- |
| decide | Question, What we know (with sources), Options, Definition of done, Goal clause |
| build | Why, Definition of done, Goal clause |
| followup | What was seen, Ask, Goal clause |

   The goal clause is one list line under its heading, `- G<number> <heading>`, from the project's goal ledger (`- G5 What must not happen, and the steps decided, are held by something outside the agent`). The scan reads only that list line: a section without it (a bare `G5 ...` line, or nothing) leaves the issue out of the scan as `goal_clause_unreadable`.
   A followup also carries, each on a line of its own before the dependency line: `Follow-up of #N` (the Issue it was found on), `Needs host: <host>, <host>` when its work needs a network host, and `Stop line: <line>` when it would hit a stop line (`decision`, `irreversible`, ...). A range whose follow-ups are inside takes a followup by itself unless it needs a host the project does not list or names a stop line: then it is asked for.
   A followup also carries `Triage: now` or `Triage: backlog`, on a line of its own before the dependency line. `now` needs one of: it was observed (a failure, a lost turn of the person, a filled disk; say where), a holder has a hole or may have one, it meets an `unmet if` line of the ledger (name the clause), or it blocks an open Issue (name it). Anything else is `backlog`: open it with `--label backlog` (step 4) and a line `Taken up when: <a condition that can be checked>`.
   An Issue a worker will build may carry `Model: sonnet`, on a line of its own before the dependency line: `makibad` launches its task on that model, over the range's. Whoever files the Issue decides it then, not at dispatch. Write it only when every item holds:
   - the change is small and in one place;
   - it touches nothing of the merge gate, the keys, the hooks or the review rules;
   - it is no screen or design work, or it is a screen change of words only.

   If one does not hold, or you are not sure, write no line: the task runs on the range's model, else the default. `sonnet` is the one name read; any other, or more than one, is as no line.
   Before you open a followup, look for an open Issue that already asks the same; if there is one, add a comment there instead.
3. Dependencies: check each number exists in that repository (`gh issue view <N> --repo <owner>/<name>`); a number that does not exist is a mistake to fix, not to drop. Give each number once. If there is any, the last line of the body is `Depends on #N #M`, alone, on one line.
4. Write the body to a file in `$TMPDIR` and run `gh issue create --repo <owner>/<name> --title "<title>" --body-file <file>`, with `--label backlog` for a followup marked `Triage: backlog`. It prints the issue's link: use that.

If `gh` is not there or the create fails, tell the person the reason; nothing was created.

## The person's words

Where the person's conversation language is not the project's artifact language, an Issue also has a title and a summary of two or three lines in the person's language, kept by makiba only (Issue 1532). Write them with mcp__makiba__range, `action` `words`, the `project` and `words`: for each Issue `issue`, `for_title` (its title on GitHub, exactly), `title` and `summary`. Say in plain words what gets better for the person: no file name, no number, no term of makiba.

- After every create, for the new Issue.
- At each launch and on a triage notice, call it with empty `words` for each such project: its answer's `missing` lists the Issues that still have none, with the title to pass as `for_title`. Read each on GitHub, write its words, and go on until `missing` is empty.

The words never go to GitHub or into a brief. They approve nothing.

## Slices of a cut

You do not cut work: a design does, and you file what it proposes. The signals of a split the design weighs are: (1) two behaviours a user would notice that could each land and be useful alone; (2) groups of assertions in the declared test that could fail for separate causes in other modules; (3) two existing owners of separate duties extended, not one owner and its callers; (4) a part that waits for another open task or carries a risk another task closes, while the rest does not; (5) a part that must change a test helper, `.github/`, the merge gate or the acceptance checker while the rest does not. These are judgments found in the code, not counts. A part that no declared test of its own can show, or that is useful only with the rest, stays with it.

- A build Issue proposed by a design is one slice: it names its declared test's claim (what its declared test asserts) and its dependencies, as the design gives them.
- A slice of #N that leaves its task is a followup with `Follow-up of #N`, filed from the Issue text the worker proposes in its blocked report, with the followup's other lines (`Needs host:`, `Stop line:`, `Triage:`) as any followup has them. #N gets a comment narrowing its definition of done to the first slice, the one its task builds, and naming the follow-ups that carry the rest; the first slice's pull request closes #N.
- When the split is approved, before the first slice's test commit is pushed, every open Issue that depends on #N has its dependency line rewritten to the slices it needs, from the Cut section's map of each item of #N's definition of done to its slice: keep #N only where the first slice is enough. A text search does not find them all: list every open Issue of the repository with pagination (`gh api --paginate "repos/<owner>/<name>/issues?state=open&per_page=100"`, pull requests left out) and read every number on every dependency line (`Blocked by`, `Depends on`, `Requires`, in any case, behind any Markdown lead, `#N` or `<owner>/<name>#N`): the belt waits for each of them. Rewrite each line in the one form of step 3. A dependent you cannot judge goes to the designer of #N as a question before the landing.

A repository may be public. An issue carries no operator-private content (the secretary's rules list it), and not the details of a defect that a dependency (the base, the agent program, a reader) has not fixed yet: whether a text is such a detail is judged by its meaning, before you write it, and such a defect goes to the person.
