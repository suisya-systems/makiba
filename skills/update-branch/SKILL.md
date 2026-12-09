---
name: update-branch
description: Have makibad take the base branch into a pushed worker branch with a merge commit and push it, so no push is ever forced, then record the new head.
when_to_use: A branch that is already pushed must take main in, and makibad does not do it on its own: makibad updates a pull request it follows itself when its queue readiness rule says so (src/daemon/ready.rs), and a move of main is otherwise no reason to update.
---

# update-branch

You never run git in a worker's worktree yourself. A branch that is not pushed yet is the worker's to rebase: tell it with mcp__makiba__send.

1. mcp__makiba__update with `task` and `base` (the pull request's base branch). It answers `accepted`; end your turn.
2. `makibad` merges the base in, pushes and sends you a notice. The worker's worktree is not changed.
3. Record the head the notice names, unless it is recorded already: mcp__makiba__pr with `state` `pushed`, the pull request's `repo`, `pr` and `task`, and that full `head`.
4. Only when the notice asks you to tell the worker, send: "origin/<branch> is updated to <head>: run git fetch origin, then git merge --ff-only origin/<branch>, and report done in one line ("fast-forwarded to <head>, nothing committed"). If you have committed since, the fast-forward fails: run git merge origin/<branch> and report done again". Its done report is dealt with as the pull-request skill's step 3 says: one that carries makibad's line "makibad pushes the head this report names itself" is not yours to push; push any other with mcp__makiba__push.
5. The notice says it failed:
   - A conflict: the worker merges the base, resolves and commits. `makibad` tells it so, unless the notice leaves that to you. Its done report is dealt with as in step 4.
   - Uncommitted changes, or the worktree on another branch: ask the worker, then call update again.
   - The branch moved at origin: somebody else pushed to it. Tell the person.
   - The push failed: once the cause is dealt with, call update again.
