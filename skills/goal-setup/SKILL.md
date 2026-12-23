---
name: goal-setup
description: Write or revise a project's goal ledger in a dialogue with the person. Propose a few clauses as states, ask one clause at a time what is aimed at and what would show it unmet, validate, show the draft and its difference, and place it with the goal tool only on the person's word.
when_to_use: The triage reports "No goal ledger" or "Goal ledger error" for a project, or Issues that match no clause of the ledger; or the person wants to set, change or repair a project's goals.
---

# goal-setup

A goal ledger lists a project's clauses `G1..Gn`; the scan serves the higher one first. The person says what they aim at. Only mcp__makiba__goal reads, checks and places the ledger: no shell, no editor.

1. **What is placed now.** `action` `show` with the `repo` (`<owner>/<name>`, as the notice or the person names it; never guess it). `unset`: a new ledger. `ok`: a revision; read the clauses to the person with who placed them and when. `error`: a repair; tell the person the error, and start the draft from its `text`.
2. **Say what is sent**, and wait for the person's yes: what is read or said in this dialogue (the README, the Issue titles, their answers, the draft) goes to the model's provider; placing the ledger sends nothing more. If they do not want the README or the Issues sent, ask for the clauses without them.
3. **Propose three to five clauses** from the README and the open Issues (`mcp__makiba__issue`, `action` `list`, for the Issues). For the README, first call mcp__makiba__project with the project's `slug` and `repo`, end the turn and wait for its notice, which names the default branch and its commit, or why it failed. When it failed, or the call is refused (no notice follows a refusal), read nothing from the clone and tell the person the reason. The clone is `<clone>`: `~/makiba-repos/<slug>` (`$MAKIBA_REPOS_DIR/<slug>` where that is set). Every read is `git -C <clone> show <commit>:<path>` or `git -C <clone> ls-tree --name-only <commit>` at the notice's commit. Each a state the project should be in ("a change reaches main without the person's hands"), never a piece of work or one Issue. An Issue that serves none is a question to the person. In a revision, keep the clauses they did not ask to change.
4. **One clause at a time**, one question per turn: what is aimed at (the heading and, if they want, a line of text), then what would show it unmet. An `unmet if` line must be one that a person or a script could judge yes or no from what is observable ("no Issue was started by the organization for a week"); refuse one that cannot ("it is not good") and ask what would be seen if it were true. Then read the clauses back and ask whether the order is right.
5. **Draft and check**, in the project's artifact language:

   ```markdown
   # <title>

   ## G1 <heading>
   <text, optional>
   - unmet if: <one line or more>
   ```

   The numbers run from 1 with no gap. `action` `check` with the draft as `text`; on `usage`, fix the line it names with the person. Show them the whole checked draft and, against the old `text`, which clauses and `unmet if` lines were added, removed, reworded or moved.
6. **Place** (`action` `place`) only when the person, in their own terminal line, says to place this draft. Tell them it is placed, that the previous one is kept as `<repo>.md.prev`, and that the next scan uses it. On an error nothing was placed: say why; a `conflict` is the person's to settle by hand.
7. When a notice of Issues that match no clause started this, name for the person which clause each of them serves now. An Issue names its clause itself (`makiba:issue`): edit none for it without the person's word.
