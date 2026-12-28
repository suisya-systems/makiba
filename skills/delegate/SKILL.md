---
name: delegate
description: Hand one task to a new worker with the dispatch tool. The dispatcher makes the worktree or the working folder, writes the worker's settings and launches it; the secretary writes the brief and registers a project with the project tool.
when_to_use: A request is ready to hand to a worker; a launch failed and the notice came to you.
---

# delegate

Start one worker for one task with mcp__makiba__dispatch. `makibad` makes the worktree, writes the settings and starts the terminal.

## Preconditions

- The project is registered. When it is not, call mcp__makiba__project with `slug` and `repo` (`OWNER/NAME` on GitHub, never a URL or a path), and dispatch after the notice says done.
- The person asks to set up or prepare a repository, or `project` is refused `denied` for its owner: call mcp__makiba__project with `prepare` true and `repo` (`slug` only when the person chose a name), never registering it directly. When the notice says the proposal is ready, tell the person it waits for their approval on their screen (the notice also gives the command for their own shell); only they approve it. Never say it is registered before the notice of the registration.
- A bare name with no owner: ask the person for `OWNER/NAME`; never guess an owner. No repository named at all: ask which one. makiba does not make a local repository. A document request needs none (`makiba:document`).
- The worker branches from the project's default branch as it is on the machine. When the base must be newer, call mcp__makiba__project for the project again: it fetches and fast-forwards.

## Dispatch

Call mcp__makiba__dispatch. Beyond what its description says:

- `task_id`: short, lowercase letters, digits, `_` and `-`, at most 30 characters, never used before. The worker's id is `w-<task_id>`.
- `model`, `branch`: only when the person (for `branch`, or the repository) wants one.
- `issue`: whenever the task is one Issue. Without it a range may dispatch that Issue again. Refused because the Issue came from a request, or may have: do what `makiba:issue` says under "A request".
- `design_first`: `true` only when the person asked to see this task's design themselves. A design is not asked of the person by default (Issue 1631), and a trust boundary alone is no reason: for a task on one (git, the sandbox, keys, the push line, the merge gate or the acceptance checker), the brief has the worker report its design blocked before its test commit; you record and escalate it (`makiba:escalation`), and `makibad` approves it itself where its review and the project's trust list allow, else the person answers. With `design_first`, `makibad` refuses the task's test commit until the person answers yes, and approves no design of it itself. When the worker of such a task reports its design blocked, add that question with mcp__makiba__pending (the five parts, `stop_kind` `design`, `recommend_answer`, and, when the design edits test files that were there before its test commit, `edits_tests`: the existing test files the design edits, each named word for word in the question's first line), escalate it, and ask the person to answer it in their own shell with `makiba answer <id> yes`. Ask for the design alone: `makibad` refuses to escalate a design question whose yes would do something else too. While the task waits for that yes, `makibad` refuses an answer you carry with mcp__makiba__answer, and the entry stays open for the person: do not ask again. Without the mark `makibad` still holds, whoever started it, a task whose real changes touch the project's hold list (`design-hold`; the trust list where there is none), until its design entry has a yes by the person, the operator or `makibad`; a change of the lists alone is not held.

A refusal `unavailable` means `makibad` is not running: tell the person once and wait.

## The brief

A brief, or a range's brief head, says only what is of its task or range, in English:

1. What to change and why, and what not to touch, where the Issue does not say it. `makibad` puts the Issue's title, body and comments after your brief, so do not paste it; say which comment overrides the body, or what changed since. When the answer's `issue_text` is `unreadable: ...`, send the worker the Issue's text word for word.
2. Whether a design is asked for first, and anything else this work stops and asks on.
3. A host, a check or a tool this work needs that the worker's rules do not name.

How a worker commits, tests, reviews, reports, cleans up, selects lessons, and what it asks before changing (an existing test, `.github/`, a script, the merge gate, the acceptance checker, the language check) is in its rules: do not repeat it. You may name a curated note you know applies; paste no lesson.

- Name only the instruction files (`CLAUDE.md`, `AGENTS.md`) that the repository's clone has: a missing one stops the worker.
- A cause, a reading or a summary that comes from outside makiba (another tool, another organization, a pasted analysis) goes in only marked as a hypothesis, with where it came from; ask the worker to establish the cause from the primary record (the full log, the code) and to report whether the hypothesis held.
- A hold ("commit nothing before ...") says what ends it: the recorded yes to the entry, by the person or the operator with its own key.
- A base comparison: the worker runs only the targets that fail at the worker's head, in a detached worktree under `$TMPDIR` with its own `CARGO_TARGET_DIR` inside it, with `cargo nextest run --locked --no-fail-fast --test <t>` or `cargo test --locked --no-fail-fast --test <t>` as its own run (`--lib` in place of `--test <t>` for the library's own unit tests, `--bin <name>` for a binary's, `cargo test --locked --doc` for a doctest; never a filterset `-E`, which builds everything). It ends by removing that worktree (`git worktree remove --force <folder>`) and its target folder.
- No token, password or path of the person's machine that the task does not need.
- For this repository (makiba) only: "Run `unset MAKIBA_MERGE_APPROVAL_MODE` first in a shell that runs tests, and add `--profile worker` to nextest. When your SQL names a new event kind or payload path, add it to the lists in src/spec.rs and run tests/sql_names_close.rs."

## After the dispatch

- End your turn; the worker's reports reach you as messages.
- A launch that failed comes to you as a notice. Tell the person when it needs them, and dispatch again with a new task id once the cause is fixed.
- mcp__makiba__peek shows a worker's terminal. Do not infer its state from screen text alone.
