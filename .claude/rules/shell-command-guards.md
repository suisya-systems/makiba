---
paths:
  - "src/hooks/**"
---

# shell-command-guards

When: a design or a change adds a hook under `src/hooks/`, or changes how one reads a Bash command.

A guard that decides by reading a shell command string is an allowlist of exact known forms, where
anything else is refused or asks; or it is enforced below the shell (the sandbox, file permissions,
OS calls, git's own argv or hooks) instead of by parsing. A deny-list reading (a list of the
spellings to refuse, letting every other spelling through) does not converge: each review round
finds the next spelling the shell accepts and the list does not hold (Issue 2321: the runs that
needed their review-round cap raised were mostly this kind; r114-852 took 32 rounds, and the
full-suite hook of Issue 2306 settled only once its narrowing became an allowlist).

The design of a new or changed hook that reads a command answers this question, and a design reader
asks it too:

> Is this guard an allowlist of exact known forms, where anything else is refused or asks, or is it enforced below the shell? If neither, which section of this rule lists it?

A newly designed or widened deny-list reading is a Major. A change that only makes a listed
deny-list parser refuse one more spelling is not, but its design says so and names the line below.

What a check holds and what only a design review holds: `tests/shell_command_guards_rule_2321.rs`
fails when a `.rs` file under `src/hooks/` is not listed exactly once in the sections below, when a
line is not in their form, when the refusal counts of the first section rise down the list, or when
a module listed as reading no command holds a command-reading marker. Whether a module listed as an
allowlist really is one is a reading of its design, held by the question above, not by the check.
A module goes in the second section only when both what it detects (which commands it looks at) and
what it decides are an allowlist or held below the shell.

Below the shell already: the sandbox's read list (`src/agents/read_scope.rs`) holds the credential
files of Issues 2025 and 2044; git's own argv (`src/hooks/git_hook.rs`) holds the flag that skips
git's hooks (Issue 300).

## Deny-list parsers to convert

Ordered by refusals, highest first: `hook_refused` events counted by their `hook`, over all time
(which equals 2026-12-03 to 2026-12-17, as the first was recorded on 2026-12-03), read on
2026-12-17. A file counts the sum of the hooks it implements; files of one hook share its count.
The review rounds of the runs that changed a file stand beside the count, because the two rank
differently. Converting each is an Issue of its own, in this order unless rounds argue otherwise. A
new candidate with no record yet is listed with 0 refusals, at the end.

- `src/hooks/deny_dangerous_git.rs` — hook `deny-dangerous-git`, 184 refusals: reads each git call's words for history-destroying forms. Route: git's argv in a git hook, or an allowlist of the git subcommands and options a worker uses.
- `src/hooks/tracked_write.rs` — hook `worker-boundary`, 181 refusals (the count includes the hook's path refusals of the file tools, which read no command), 21 review rounds (n2006b 10, n2006c 11): reads Bash forms that may write a tracked file. Route: `tracked_files.rs` below already holds the worktree after the call; narrow this to an allowlist of the command shapes a worker needs.
- `src/hooks/deny_no_verify.rs` — hooks `deny-no-verify` 63 and `deny-no-verify-code-run` 62, 125 refusals: reads git calls for options and variables that skip git's hooks. Route: git's argv in `prepare-commit-msg`, as the code run already does for `commit -n`.
- `src/hooks/deny_push.rs` — hook `deny-push`, 124 refusals: reads `git push`, `gh` subcommands and `gh api` methods. Route: the sandbox's network (no route to the forge) for the act; the reading of `gh` is already a list of reading subcommands, so what is left is its detection of git and gh calls.
- `src/hooks/merge_gate.rs` — hook `merge-gate`, 121 refusals (shared with the three lines below): reads the secretary's gh, curl and wget calls for a landing. Route: no forge credential with merge rights in the secretary's environment.
- `src/hooks/merge_gate/carried.rs` — hook `merge-gate`, 121 refusals: reads the code a line carries. For the API's host it is an allowlist (text programs, a script on disk, documents; any other program with the name is refused); for gh in code it looks for the pair gh and merge. Route: the same as the line above.
- `src/hooks/ci_watch.rs` — hook `merge-gate`, 121 refusals: reads sleep, watch and loop forms. Route: an allowlist of the waiting forms the secretary may write.
- `src/hooks/gh_body.rs` — hook `merge-gate`, 121 refusals: the texts of a recognised gh call are checked in a strict form, but which commands are gh calls is found by reading, and a line it cannot read passes unless its `SEEMS_ANY` pattern matches; scripts, aliases and wrappers are outside it. Route: create Issues and pull requests through a makibad verb that reads the text itself.
- `src/hooks/full_suite.rs` — hook `full-suite`, 60 refusals, 11 review rounds (r224-2306): reads cargo calls for a run not narrowed to a target; a spelling it does not read passes. Route: an allowlist of narrowed forms, as `languages.rs` decides, with any other test run taken as full.
- `src/hooks/full_suite/languages.rs` — hook `full-suite`, 60 refusals: since Issue 2306 a run is narrowed only in listed forms, but which program is a test run is found by a list, and a spelling it does not know passes. Route: the same as the line above.
- `src/hooks/deny_rm_expansion.rs` — hook `deny-rm-expansion`, 31 refusals, 53 review rounds (r114-852 32, r114-1383 11, r114-1393 10): reads a recursive `rm` whose path expands. Route: the sandbox's write list already bounds what it can remove; an allowlist of literal `rm` forms.
- `src/hooks/deny_base.rs` — hook `deny-base`, 4 refusals: reads program words for the base's commands. Route: drop it; the sandbox already refuses the base's socket and folders below the shell.
- `src/hooks/deny_workers_delete.rs` — hook `deny-workers-delete`, 4 refusals: reads a recursive `rm` naming the workers or docs folder. Route: the sandbox's write list, which leaves other tasks' worktrees out.

## Allowlists or enforced below the shell

- `src/hooks/apply_patch.rs` — hooks `worker-boundary` and `tracked-files`: reads the patch of Codex's `apply_patch` (not a shell command) for the files its header lines name; a patch with any line outside the listed forms is refused whole.
- `src/hooks/tracked_files.rs` — hook `tracked-files`: compares the worktree after each call with the last accepted state and restores what a Bash call changed; its `git_only` lets a call through only in one exact git-only form, and anything else is judged by the comparison.

## Read a command, refuse nothing by parsing it

- `src/hooks/mod.rs` — the frame: reads the command for its length cap and for the text of a refusal.
- `src/hooks/words.rs` — the shared word reader the hooks above call.
- `src/hooks/shell.rs` — the shared shell text helpers the hooks above call.
- `src/hooks/auto_refused.rs` — records the step auto mode refused; never refuses.

## Read no command string

- `src/hooks/conversation_language.rs`
- `src/hooks/deny_foreground_subagent.rs`
- `src/hooks/git_hook.rs` — git's resolved argv and git's own hooks: below the shell.
- `src/hooks/premise_check.rs`
- `src/hooks/private_repos.rs`
- `src/hooks/private_strings.rs`
- `src/hooks/private_writes.rs`
- `src/hooks/re.rs`
- `src/hooks/refusal_record.rs`
- `src/hooks/secretary_boundary.rs`
- `src/hooks/secretary_reads.rs`
- `src/hooks/test_commit.rs`
- `src/hooks/worker_boundary.rs` — hands a Bash call to `tracked_write.rs`, listed above.
