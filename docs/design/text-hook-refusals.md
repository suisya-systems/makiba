# Text-hook refusals in the raw notes

Issue #697 (a decide Issue, goal clause G5). The owner decided on 2026-11-29 that no hook changes now: first the refusals in the raw notes are counted by hook and by line, and each is marked as a sound call or not. Options A to D of the Issue (keep every hook, remove it, make it record-only, narrow what it reads) are decided after this count. Sections 1 to 5 are that count. On 2026-11-30 the owner chose option D for every line (section 5), and `docs/design/lines.md` and the line files name it. This note changes no hook, setting or test: each hook that changes has a build Issue.

## 1. Source and method

- Source: every note in the knowledge folder's `raw/` and `raw/archive/` (`skills/curate/SKILL.md`), 281 notes, read on 2026-11-30. Each note's first line names its task. The notes run from 2026-11-22 to 2026-11-30.
- A note counts when it says that a makiba `PreToolUse` hook on Bash refused a call of its own task, or states as a fact of the task's worktree that a hook refuses a kind of call (most notes are written that way: the lesson, then "in this task" when they say it happened).
- Unit: one task, one hook and one kind of match. A note seldom gives the number of refused calls, so tasks are counted, not calls. Where a note gives a number, the per-task table keeps it in the note's file.
- Hook: the one the note names. A note names the message it read; several Bash hooks run on the same call and the kinds (a) and (b) below are refused by the same shared reader in each of them, so the hook column shows which message a worker read, not every hook that refused. For (a) and (b) the count per hook is a lower bound. "Unnamed" is a note that names no hook; its line follows from the kind.
- Excluded, and why:
  - refusals by `worker-boundary` (Write and Edit to a path outside the worktree, $TMPDIR included): a path hook on the file tools, not a reading of Bash text;
  - the commit hook's secret scanner (r28-590) and the pre-commit hook naming a replaced binary (r6-412): git's hooks, run on what is committed;
  - `gh issue view` refused for a worker (r2-285): the permission deny rule `Bash(gh issue:*)`, not a hook (`docs/design/lines.md`, "Deny rules that refuse without a reason");
  - notes about building or reviewing a hook, not about a refused call of the task (hook-refusals, r8-433), and a note that says no hook refused (r2-288).
- `deny-rm-expansion`, `full-suite` and the secretary's `merge-gate` are Bash hooks that read text too. No note describes a refusal by any of them.

## 2. Kinds of match

What the hook read, with the hooks that read it and their lines (`src/hooks/*.rs`, each hook's `LINE`):

| Kind | What matched | Read by (line) |
| --- | --- | --- |
| (a) | One name assigned twice anywhere in the call, a Python heredoc or inline script included (`s=` twice, `p=`, `out=`, `base=`, `PATH=`, `HC_BIN=`): "X is assigned more than once" | `shell::unreadable_at`, called by deny-push (L-K2), deny-dangerous-git (L-K3) and deny-no-verify and deny-no-verify-code-run (L-K3) on the whole command; merge-gate (L-K9) calls it only when the command mentions a merge, and after blanking heredocs fed to text programs (`without_text_heredocs`) |
| (b) | A git subcommand word quoted, or git followed by a quoted word, in text: `"push"` in Rust code in a heredoc, `"git folder"`, a phrase "git repository" in a heredoc, `git` + a quoted word in a printf commit message, `"+refs/heads/..."` in a Python string | the same `shell::unreadable_at` (the quoted-subcommand reason), so the same four hooks; deny-dangerous-git also refuses a word in a quoted literal that reads like a dangerous command |
| (c) | The word gh followed by a word in a heredoc, a grep or sed pattern, a commit message, a test's stand-in script or a CSS class (`gh Open`) | deny-push (L-K2), `check_gh` |
| (d) | The base's command word in a grep pattern, a sed or heredoc body, or a commit message | deny-base (L-N2) |
| (e) | A recursive rm in a call whose text names the workers' folder (a `cd` into the worktree, a path under $TMPDIR) | deny-workers-delete (L-K6) |
| (f) | `git checkout -- <path>`, `git checkout <rev> -- <path>`, `git stash`, `git add` of everything | deny-dangerous-git (L-K3), for what the command runs, not for text |
| (g) | A real call of the base's command | deny-base (L-N2), for what the command runs |

Where the Issue and the code disagree: the Issue says deny-push already leaves alone a heredoc fed to python or git commit when the command is plain enough. That holds only for its gh check: `deny_push::check` runs `shell::unreadable_at` on the unmasked command before `check_gh`, and only `check_gh` blanks those heredocs (`mask_data_heredocs`). deny-dangerous-git and deny-no-verify blank nothing. So the largest kind, (a), is refused in a Python heredoc by three of the worker's Bash hooks whatever the heredoc feeds.

## 3. Sound or not

Each row is marked by what the refused call would have done:

- **needless**: the call ran nothing the line forbids (an edit script, a grep, a file written with cat, a commit with a message). The refusal was for text alone.
- **justified**: the call did what the line forbids.
- **act**: the call ran the command the hook names (kind (f)); whether it would have lost work the worker meant to keep is not recorded in the notes.

Every text refusal in the notes (kinds (a) to (e), 61 tasks) is needless: no note describes one that stopped a push, a GitHub write, a call of the base, a delete outside the worker's own folders or a skipped hook. Each note says the worker took the alternative the message named (a script file, the Edit tool, `git commit -F`) and went on. One refusal is justified: base-0-1-22's call of the base's command (kind (g)), which L-N2 forbids. The 13 tasks of kind (f) are refused for the act, not the text; `docs/design/lines/L-K3.md` says the hooks are "the second layer, and the only one for a worker's own uncommitted work", so for them no holder that does not read the command exists, and they are outside the Issue's question.

## 4. The count

Tasks per kind (a task with two kinds counts in each):

| Kind | Tasks | Verdict |
| --- | --- | --- |
| (a) name assigned twice | 50 | needless |
| (b) quoted git word in text | 7 | needless |
| (c) gh + a word in text | 16 | needless |
| (d) the base's word in text | 5 | needless |
| (e) rm with the workers' folder in its text | 4 | needless |
| any text kind, (a) to (e) | 61 | needless |
| (f) the git act (checkout --, stash, add of everything) | 13 | act |
| (g) a call of the base | 1 | justified |

Tasks per hook as the note names it, and line:

| Hook | Line | (a) | (b) | (c) | (d) | (e) | (f) | (g) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| deny-push | L-K2 | 14 | 3 | 6 | | | | |
| deny-dangerous-git | L-K3 | 14 | 1 | | | | 13 | |
| deny-no-verify | L-K3 | 5 | | | | | | |
| deny-no-verify-code-run | L-K3 | 2 | | | | | | |
| deny-base | L-N2 | | | | 2 | | | 1 |
| deny-workers-delete | L-K6 | | | | | 1 | | |
| unnamed (worker) | by kind | 18 | 2 | 10 | 3 | 3 | | |
| unnamed (secretary) | by kind | 1 | 1 | | | | | |
| deny-rm-expansion, full-suite, merge-gate | S-21, S-1, L-K9 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

A note naming two hooks for one kind (nextest-485, r8-430b and r36-684: deny-push and deny-dangerous-git; r40-551: deny-no-verify-code-run and deny-dangerous-git) counts under each. Rows of kinds (a) and (b) are lower bounds per hook (section 1).

Tasks per line, text kinds only, and the line's holder that does not read the command (`docs/design/lines/`):

| Line | Kinds | Tasks | Holder that does not read the command |
| --- | --- | --- | --- |
| L-K2 | (a), (b) under deny-push; (c) | 32 named; any of the 54 worker tasks of (a) or (b) may have been refused by deny-push too (the secretary has no deny-push) | no credential to push or write with is reachable from a worker's Bash, and the strict network list without GitHub's hosts |
| L-K3 | (a), (b) under deny-dangerous-git, deny-no-verify and deny-no-verify-code-run | 21 named; any of the 55 tasks of (a) or (b) may have been refused by them too | origin's history is out of a worker's reach (no credential; makibad pushes only the run's branch); the ruleset is `Open: #242`; none for the worker's own uncommitted work |
| L-N2 | (d) | 5 | the sandbox denies the base's socket and folders |
| L-K6 | (e) | 4 | the sandbox's write surface, except the worker's own worktree, where the hook is the only layer |

Tasks with a text refusal per day of the note: 2026-11-22: 2, 11-23: 6, 11-24: 11, 11-25: 13, 11-26: 3, 11-27: 2, 11-28: 4, 11-29: 8, 11-30: 12. From 2026-11-24 to 2026-11-25, 24 tasks (the Issue says "at least 20").

The Issue's comments name the tasks of #855, #828, #772, #868 and #867. The first four have notes and are counted (r46-855, r46-828, r46-772, r48-868); no note names #867's task, so it is not.

## 5. The owner's choice: option D for every line

The owner answered on 2026-11-30 (relayed by the secretary): option D for every line. The text-reading Bash hooks stay, and each reads only the command's own words: not the body of a heredoc, not the inside of quotes, not the content of files; the same when the command is not in a plain form. Options A, B and C are not taken for any line.

### 5.1 What "the command's own words" are

- Read: each simple command as the shell cuts it into words (at `;`, `&`, `|`, newlines, parentheses and braces), each word with its quotes removed, as the program receives it: the program word, after leading assignments, redirections and the wrappers a hook already reads through (`env`, `command`, `sudo`, `xargs`, find's `-exec`); its arguments; and the commands of a `$(...)` or backtick substitution wherever the same shell runs it (outside quotes, inside double quotes, in the body of an unquoted heredoc), since those are commands of the line, not text; and the unquoted words after `eval` (`eval rm -rf $X`), which the same shell runs as a command of the line, as it runs those substitutions (the person's decision of 2026-12-01). A leading assignment (`X=1 cmd`, `X=1`) is a word of the command, so a shell name assigned twice is still read as such.
- Not read: the body of a heredoc, whatever program it is fed to, except the substitutions the shell runs in an unquoted one; the inside of a quoted word, except a substitution in double quotes (single or double quotes), so a commit message, a grep or sed pattern, a `python -c` script, the argument of `bash -c`, `sh -c`, `zsh -c` or `dash -c` (also after find's `-exec`) and a quoted word after `eval` (`eval 'rm -rf $X'`) are one word each, never searched for commands, names or assignments; the content of a file the command reads or runs (a script, `source`, `-F <file>`). A word is not searched for other words: `git commit -m "fix -n"` has the word `fix -n` as the message, not the flag `-n`.
- Not in a plain form: an alias, a `PATH=` or a function definition, a parse that gets lost. None of these brings the heredoc bodies, the quoted text or the files back into what is read. What a hook does with a command it cannot cut into words is its build Issue's design.

### 5.2 Per line

| Line | Hook (roles) | What it reads after D | What it no longer reads | Holder that does not read the command |
| --- | --- | --- | --- | --- |
| L-K2 | deny-push (worker, curator) | `git push` and `gh` as a program word with their arguments; a git alias definition that runs a shell or names push | the word gh or push in a heredoc, a quoted message, a grep pattern, a stand-in script; a Python name assigned twice in a heredoc or a `python -c` script | no credential to push or write with, and the strict network list without GitHub's hosts |
| L-K3 | deny-dangerous-git (worker, secretary); deny-no-verify (secretary, curator); deny-no-verify-code-run (worker) | git's subcommand and options as words (`checkout --`, `reset --hard`, `stash`, `add -A`, a force push, the hook-skipping flag, `HUSKY=` and the other switches as leading assignments, `-c core.hooksPath=`) | a word inside a quoted literal that reads like a dangerous git command; a quoted git word in a message or a Rust string; a name assigned twice in a heredoc or quoted script; the commit flag's letters inside a quoted message | origin's history (no credential; makibad pushes only the run's branch), the clone (a repository of its own), git's prepare-commit-msg for the flag in a code run; for a worker's own uncommitted work, makibad's snapshot of the worktree (Issue 1100, below 5.3), which makes the loss undoable rather than refused |
| L-K12 | deny-no-verify, deny-no-verify-code-run (as L-K3) | the same words as for L-K3 | the same text as for L-K3 | git's own prepare-commit-msg in a code run, and the push verb's secret scan |
| L-K6 | deny-workers-delete (worker, secretary, curator) | a recursive `rm` whose operand words name the workers' or documents' folder | the folder's name elsewhere in the call (a `cd`, a heredoc, a quoted string, another command's argument) | the sandbox's write surface, except the worker's own worktree, where makibad's snapshot (Issue 1100) gives the content back |
| L-N2 | deny-base (worker) | the base's command as a program word, a path ending in it, or a word after a wrapper | the name in a grep pattern, a heredoc body or a quoted message; the argument of `bash -c` or `sh -c` and a quoted word after `eval` | the sandbox denies the base's socket and folders |
| L-K9 | merge-gate (secretary) | `gh` and its group, subcommand and options, `gh api` with its method, path and fields, `curl` and `wget` with their URL, as words | the body of a heredoc fed to any program, the inside of quotes, a script that runs code naming gh | makibad lands only through the door's verb merge; against the secretary's own GitHub login only the branch protection the person sets (required checks, not the acceptance gate), see 5.3 |
| S-1, S-2 | full-suite (worker) | `cargo test` or `cargo nextest run` as program words with their arguments | the words in a heredoc body or a quoted text | none: makibad grants, the hook alone refuses |
| S-21 | deny-rm-expansion (worker) | a recursive `rm`'s path words as the shell expands them, in the line's commands and the substitutions the shell runs | the argument of `bash -c`, `sh -c`, `zsh -c` and `dash -c`, also after find's `-exec`, and a quoted word after `eval` (the unquoted words after `eval` stay read, 5.1) | the sandbox's write surface outside the worker's worktree and its temporary folder; inside them none that does not read the command (Claude Code's own check reads it, 5.3) |

deny-rm-expansion already reads a heredoc body as text and cuts the command as a shell does, but it reads the quoted argument of `bash -c`, `sh -c` and `eval` as commands: its test `heredocs_parameter_bodies_wrapper_values_and_find_clauses` refuses `bash -c -e 'rm -rf "$X"'` and `find . -exec sh -c 'rm -rf "$X"' sh {} \;`. D takes those bodies out (the unquoted words after `eval` stay read, 5.1), so it changes too; until Issue 1097's build lands it reads them as above. Every hook above changes.

### 5.3 What D lets through where the hook is the only layer

Under 5.1, a command written inside quotes or a heredoc and run by another program (`bash -c '...'`, `eval '...'`, `sh <<EOF`, `python -c "subprocess..."`, a script file) is not read. Where another holder exists (L-K2, L-N2, L-K6 outside the worker's own worktree) that holder stops it. Four places have no other holder, and there such a command passes after D:

- L-K3 for a worker's own uncommitted work: `bash -c 'git checkout -- src'` drops uncommitted changes.
- L-K6 inside the worker's own worktree: a recursive delete there run through `bash -c`.
- L-K9 for the secretary: `bash -c 'gh pr merge ...'` with the secretary's own login, where only the branch protection the person sets (its required checks, not the acceptance gate) stands behind it.
- S-1 and S-2: `bash -c 'cargo test'` runs the full suite without the grant, at the cost of the machine's time, not of a line.

For S-21, a recursive `rm` with a variable path inside `bash -c` (or `sh -c`, `zsh -c`, `dash -c`, or a quoted word after `eval`) passes deny-rm-expansion. Outside the worker's worktree and its temporary folder the sandbox's write surface stops it (5.2); inside them Claude Code's own check stops it on a permission prompt, the wait the hook was made to spare.

This is the owner's choice as relayed; these four are named so that each build Issue's design, which stops for the person's approval, shows them.

Issue 1100 (the owner's yes to its design, 2026-12-05) holds the first two without reading the command: makibad keeps a snapshot of each open code run's worktree every interval, in a store outside the worker's write surface (`src/daemon/snapshot.rs`, lines L-K3 and L-K6). Such a command still runs, and the hook stays the only layer that refuses it; what it drops since the last snapshot is lost, and the rest is given back from the store. L-K9 and S-1/S-2 are left to that Issue's follow-ups.

## 6. Per task

Kind, hook as the note names it, line and verdict for each task; the note files are under the knowledge folder's `raw/`.

| Task | Note date | Refusals | Notes |
| --- | --- | --- | --- |
| r2-270 | 2026-11-22 | (a) deny-push, L-K2, needless; (f) deny-dangerous-git, L-K3, act | `2026-11-22-aliases-unreadable-scripts-and-subagent-readers.md`, `2026-11-22-git-in-a-worker.md` |
| r2-169 | 2026-11-22 | (d) unnamed, L-N2, needless; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-22-read-surface-row-lifetimes.md` |
| r3-299 | 2026-11-23 | (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-23-a-guard-shares-the-readers-grammar.md` |
| r4-355 | 2026-11-23 | (c) unnamed, L-K2, needless | `archive/2026-11-23-bounded-runner-background-children.md` |
| pr-test-first | 2026-11-23 | (b) unnamed (secretary), L-K3 / L-K9, needless; (a) unnamed (secretary), L-K3 / L-K9, needless | `archive/2026-11-23-guard-irreversible-order-at-the-last-repairable-point.md` |
| belt-ahead-284 | 2026-11-23 | (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-23-pin-the-current-pull-request-once.md` |
| refusal-names | 2026-11-23 | (a) deny-no-verify, L-K3, needless; (b) unnamed, L-K2 / L-K3, needless | `archive/2026-11-23-scripted-edits-under-text-reading-hooks.md` |
| r3-341 | 2026-11-23 | (a) deny-push, L-K2, needless | `archive/2026-11-23-show-a-test-passes-before-committing-only-the-test.md` |
| r6-327 | 2026-11-24 | (c) unnamed, L-K2, needless | `2026-11-24-ci-log-window-by-step-times.md` |
| behind-base-387 | 2026-11-24 | (a) unnamed, L-K2 / L-K3, needless; (c) unnamed, L-K2, needless | `2026-11-24-merge-state-in-memory-ordering.md` |
| r6-409 | 2026-11-24 | (a) deny-dangerous-git, L-K3, needless | `2026-11-24-report-verb-roles-and-heredoc-names.md` |
| r6-407 | 2026-11-24 | (a) deny-push, L-K2, needless | `2026-11-24-status-fields-need-spec-rows.md` |
| r8-418 | 2026-11-24 | (d) deny-base, L-N2, needless | `archive/2026-11-24-base-seam-names-in-comments.md` |
| base-0-1-22 | 2026-11-24 | (g) deny-base, L-N2, justified | `archive/2026-11-24-delegation-base-pin-move.md` |
| r8-417 | 2026-11-24 | (a) deny-push, L-K2, needless | `archive/2026-11-24-grep-every-wording-and-tmpdir-after-restart.md` |
| merge-act-425 | 2026-11-24 | (c) deny-push, L-K2, needless | `archive/2026-11-24-merge-act-ordering.md` |
| rerun-watch-375b | 2026-11-24 | (a) deny-no-verify, L-K3, needless; (c) deny-push, L-K2, needless | `archive/2026-11-24-new-event-kind-and-hook-text.md` |
| r8-419 | 2026-11-24 | (a) deny-push, L-K2, needless; (e) unnamed, L-K6, needless | `archive/2026-11-24-script-tests-copy-alone-and-sed-set-e.md` |
| r5-381 | 2026-11-24 | (d) deny-base, L-N2, needless; (a) deny-no-verify, L-K3, needless | `archive/2026-11-24-worker-381-review-gaps.md` |
| pr-watch-merge-388 | 2026-11-24 | (c) deny-push, L-K2, needless; (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-24-worker-hooks-and-base-comparison.md` |
| r10-435 | 2026-11-25 | (c) unnamed, L-K2, needless; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-25-check-design-quotes-against-landed-code.md` |
| r6-327b | 2026-11-25 | (c) unnamed, L-K2, needless; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-25-diff-the-fix-files-between-bases-first.md` |
| r6-410 | 2026-11-25 | (a) deny-push, L-K2, needless | `archive/2026-11-25-edit-tool-over-inline-scripts.md` |
| r11-506 | 2026-11-25 | (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-25-flaky-notfound-in-local-base.md` |
| r6-405c | 2026-11-25 | (c) unnamed, L-K2, needless; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-25-fold-fact-fields-from-one-source.md` |
| r6-405 | 2026-11-25 | (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-25-memory-only-facts-need-a-ledger-event.md` |
| nextest-485 | 2026-11-25 | (a) deny-push, deny-dangerous-git, L-K2 / L-K3, needless | `archive/2026-11-25-offline-check-of-a-pinned-install.md` |
| scope-480 | 2026-11-25 | (b) deny-push, L-K2, needless | `archive/2026-11-25-patch-out-the-fix-inside-the-worktree.md` |
| r8-430b | 2026-11-25 | (a) deny-push, deny-dangerous-git, L-K2 / L-K3, needless; (c) unnamed, L-K2, needless; (f) deny-dangerous-git, L-K3, act | `archive/2026-11-25-patch-out-the-fix-with-git-apply-reverse.md` |
| r8-419b | 2026-11-25 | (a) deny-no-verify, L-K3, needless | `archive/2026-11-25-patch-round-trip-for-test-first.md` |
| r8-461 | 2026-11-25 | (b) unnamed, L-K2 / L-K3, needless | `archive/2026-11-25-prove-a-declared-test-against-a-throwaway-fix.md` |
| r6-411 | 2026-11-25 | (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-25-read-start-values-from-the-current-dispatcher-row.md` |
| r8-424b | 2026-11-25 | (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-25-compare-failing-name-sets-not-counts.md` |
| r13-248 | 2026-11-26 | (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-26-landers-filter-on-waiting-status.md` |
| r13-513 | 2026-11-26 | (b) deny-push, L-K2, needless | `archive/2026-11-26-stop-key-holds-the-reading.md` |
| r13-330 | 2026-11-26 | (a) deny-no-verify, L-K3, needless | `archive/2026-11-26-walk-each-new-record-through-its-life.md` |
| r25-574 | 2026-11-27 | (b) deny-dangerous-git, L-K3, needless | `archive/2026-11-27-check-commit-before-review.md` |
| r13-415 | 2026-11-27 | (a) unnamed, L-K2 / L-K3, needless; (c) unnamed, L-K2, needless | `archive/2026-11-27-fixture-field-type-feeds-check.md` |
| r34-644 | 2026-11-28 | (a) unnamed, L-K2 / L-K3, needless; (f) deny-dangerous-git, L-K3, act; (e) unnamed, L-K6, needless | `2026-11-28-hold-point-to-test-work-off-the-tick.md` |
| r28-589 | 2026-11-28 | (b) deny-push, L-K2, needless; (e) unnamed, L-K6, needless | `2026-11-28-reclassified-failure-skips-later-guards.md` |
| r33-612 | 2026-11-28 | (f) deny-dangerous-git, L-K3, act; (a) deny-push, L-K2, needless | `archive/2026-11-28-keep-the-fix-as-a-patch-before-the-test-commit.md` |
| r25-575 | 2026-11-28 | (c) unnamed, L-K2, needless; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-28-write-after-wait-depends-on-every-field.md` |
| r40-618 | 2026-11-29 | (f) deny-dangerous-git, L-K3, act; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-29-dedupe-notice-by-stored-first-words.md` |
| doc-issue-sort | 2026-11-29 | (a) deny-push, L-K2, needless | `archive/2026-11-29-document-task-scripts-in-out.md` |
| r36-684 | 2026-11-29 | (a) deny-push, deny-dangerous-git, L-K2 / L-K3, needless | `archive/2026-11-29-edit-tool-over-rewrite-scripts.md` |
| r43-696 | 2026-11-29 | (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-29-fail-output-after-fmt.md` |
| ci-713 | 2026-11-29 | (d) unnamed, L-N2, needless | `archive/2026-11-29-guard-terminal-input-at-delivery.md` |
| r34-593 | 2026-11-29 | (a) deny-no-verify-code-run, L-K3, needless; (f) deny-dangerous-git, L-K3, act | `archive/2026-11-29-set-work-aside-with-a-patch-before-a-clean-push.md` |
| r40-551 | 2026-11-29 | (a) deny-no-verify-code-run, deny-dangerous-git, L-K3, needless | `archive/2026-11-29-worker-hooks-heredoc-and-patch-aside.md` |
| r36-679 | 2026-11-29 | (c) deny-push, L-K2, needless | `archive/2026-11-29-test-only-fix-through-acceptance.md` |
| r44-711 | 2026-11-30 | (f) deny-dangerous-git, L-K3, act | `2026-11-30-keep-range-end-rules-counting-new-left-out-reasons.md` |
| r44-782 | 2026-11-30 | (c) unnamed, L-K2, needless; (a) unnamed, L-K2 / L-K3, needless | `2026-11-30-mark-read-rows-not-struct-field.md` |
| r48-634 | 2026-11-30 | (f) deny-dangerous-git, L-K3, act | `2026-11-30-measure-start-work-before-moving-it-to-the-tick.md` |
| r46-837 | 2026-11-30 | (f) deny-dangerous-git, L-K3, act | `2026-11-30-reverse-saved-patch-for-negative-run.md` |
| r48-743 | 2026-11-30 | (a) unnamed, L-K2 / L-K3, needless | `2026-11-30-scan-before-cut-findings-from-last-message.md` |
| r48-617 | 2026-11-30 | (c) deny-push, L-K2, needless; (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-30-commit-messages-naming-gh-go-in-a-worktree-file.md` |
| r44-794 | 2026-11-30 | (f) deny-dangerous-git, L-K3, act; (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-30-do-not-keep-replaces-to-ended-range.md` |
| r46-855 | 2026-11-30 | (a) deny-push, L-K2, needless | `archive/2026-11-30-inline-heredoc-script-refused-by-push-hook.md` |
| r46-772 | 2026-11-30 | (a) deny-dangerous-git, L-K3, needless; (f) deny-dangerous-git, L-K3, act | `archive/2026-11-30-latch-a-clock-check-as-an-event.md` |
| r48-868 | 2026-11-30 | (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-30-list-the-delimiters-not-the-token-characters.md` |
| b2-locked-tests | 2026-11-30 | (a) deny-push, L-K2, needless; (f) deny-dangerous-git, L-K3, act | `archive/2026-11-30-lock-test-marks-carry-the-measure.md` |
| r44-695 | 2026-11-30 | (a) unnamed, L-K2 / L-K3, needless | `archive/2026-11-30-rm-f-literal-paths-and-script-files.md` |
| r46-828 | 2026-11-30 | (a) deny-push, L-K2, needless; (f) deny-dangerous-git, L-K3, act | `archive/2026-11-30-show-test-fails-with-git-apply-reverse.md` |
| r44-586 | 2026-11-30 | (d) unnamed, L-N2, needless; (a) unnamed, L-K2 / L-K3, needless; (e) deny-workers-delete, L-K6, needless | `archive/2026-11-30-worker-scratch-files-and-rm-in-sandbox.md` |
| r44-803 | 2026-11-30 | (c) deny-push, L-K2, needless; (a) deny-dangerous-git, L-K3, needless | `archive/2026-11-30-write-embedded-scripts-with-write-tool.md` |
