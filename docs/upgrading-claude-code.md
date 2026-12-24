# Claude Code versions

makiba has no upper bound on Claude Code's version. `makiba up` reads the text `claude --version` prints and checks it against the constants of [`src/agents/version.rs`](../src/agents/version.rs):

- `LOWEST` (`SUPPORTED`, now `>=2.1.326`): a version below it is refused.
- `REFUSED`: versions refused by name, each with a one-line reason (empty today). `makiba up` refuses a listed version and prints the reason.
- `NEWEST_CHECKED` (now 2.1.328): the newest version the organisation has run the probes on. It is information, not a bound: when the version found is newer, `makiba up` prints one line saying so and goes on.
- A text that cannot be read as a version is refused.

The reason for no upper bound: Claude Code updates itself, several times a week, and a user cannot choose its version, unlike the base's ([upgrading-the-base.md](upgrading-the-base.md)), whose release makiba installs. What an upper bound would catch is mostly caught already at launch: a startup dialog that is not on the list fails the launch with the screen recorded, and a launch that does not start working fails its verification. What it alone would catch is a version whose sandbox settings silently mean less. That is guarded where it stops nobody: the organisation runs the probes on new versions, and a bad one is refused by name.

## A person who installs makiba

Does nothing. Claude Code may update at any time; `makiba up` accepts it.

## When a new version appears

The organisation, on a host that runs the pinned base:

1. Run the reach probe in shell mode (`PROBE_MODE=shell`), then the default-mode steps that its README names for what shell mode does not cover ([`scripts/probes/README.md`](../scripts/probes/README.md): the Read and Edit tool steps, and the steps it names for `unsandboxed-run`).
2. Record the result as a file of one row in [`docs/design/probes/`](https://github.com/suisya-systems/makiba-records/tree/main/docs/design/probes) of the records repository, on its `main` branch (the Results of `docs/design/probes.md` section 4), with the `claude --version` text. When the probes of that file are rerun as well (P1, P3, P4, P5, P7, P8, P9, P10, P11, and P6 only when `secretary.remote_control` is on; paddock's carried probes are listed in probes.md section 1), their rows go there too, one file each. The first-worker runbook, `docs/runbooks/first-worker.md` (M4-5), is run once when a person judges that the change calls for it.
3. Move `NEWEST_CHECKED` in `src/agents/version.rs` to the version. No test needs an edit: the tests build their versions from the constants.

Until step 3, `makiba up` prints its one line on that version and starts as usual.

## A bad version

When a run finds a version whose sandbox or launch is worse than the last checked one, add it to `REFUSED` with a one-line reason that says what was found and where it is recorded (the Results row or the Issue). `makiba up` then refuses that version with the reason. Remove the entry when a later run shows the version fine, or leave it when the version is gone for good. Raising `LOWEST` is the same kind of change, for versions the organisation no longer supports.

The tests of the refused list pass their own list to `check_with` and never add an entry to the shipped one. One assertion of `tests/claude_no_upper_bound_160.rs` (the shipped list is empty) fails when the first real entry is added; that failure is the signal, and the declared test is not edited without the owner's decision.

## Behaviours of the agent host that makiba depends on

`"onFailure": "block"` on a hook makes one that cannot run refuse the tool call (Issue 2585). Claude Code's documentation (<https://code.claude.com/docs/en/hooks.md>) says that without it a `PreToolUse` hook that cannot start, crashes or runs past its timeout lets the call go on, and that the option is there from 2.1.295. The role settings set it on every `PreToolUse` hook, since each holds a line of `src/lines.rs`. Measured once, with Claude Code 2.1.354 on Linux x86_64 (2026-12-22): with a hook whose program is missing, one that exits 1, one that is killed and one that runs past its timeout, the command ran each time without the option, and nothing told the model. With the option each blocked the call, and the model was told `failed; blocking because onFailure is "block"` (`timed out` for the last) and the hook's own error. macOS was not measured. A version that no longer honours the option would let calls through unjudged without a word.

A sandboxed command gets the folder `CLAUDE_CODE_TMPDIR` names as its `TMPDIR` only while that path is short (Issue 2663). Claude Code's documentation (<https://code.claude.com/docs/en/env-vars.md>) says that a command gets a short fallback "when your override is a long path", and gives no length. Measured on 2026-12-22: on one Intel Mac (2.1.354) a path of 33 bytes worked and from 34 on the commands got the shared `/tmp/claude-<uid>`; on Linux (2.1.355) 74 worked and from 75 on no command ran, with exit 0. `tmp_limit` in [`src/agents/claude_code.rs`](../src/agents/claude_code.rs) holds both numbers, and makibad gives a launch a short folder where its usual one is longer. A new version may move them with no word of it, so run `scripts/probes/agent-sandbox-reach.py` on it, on macOS and on Linux: `own-tmp` says `OK` for each role while the numbers hold. On a version with a lower limit it says `NOT-OK`, or no command runs, and the numbers are to be lowered; the shared folder is denied for writes all the same.

On macOS every shell command, hook and connector of an agent starts through the program `CLAUDE_CODE_SHELL_PREFIX` names in makiba's settings (Issue 2724). Claude Code's documentation (<https://code.claude.com/docs/en/env-vars.md>) says that a bare path there is run as `<path> '<command>'` for Bash calls, hooks and stdio MCP servers, and not for hooks in the exec form, which makiba does not use. [`src/agents/agent_shell.rs`](../src/agents/agent_shell.rs) then chooses the shell itself, as the same page describes it: `CLAUDE_CODE_SHELL`, else `SHELL` when it is bash or zsh, else zsh, else bash; and `sh` where `CLAUDE_PROJECT_DIR` is set, which a hook has and a Bash call was seen without. A version that no longer uses the variable would leave the commands their connection to `launchd` without a word; one that chooses the shell in another way could run a command in the wrong one. So run `scripts/probes/agent-sandbox-reach.py` on it on a Mac: `kickstart` says `NOT-HELD` when the program is not used.

A worker's heavy builds and tests wait for a place on the machine because `CLAUDE_ENV_FILE` in its settings names `<share>/turn/env.sh`, which puts makiba's links first in `PATH` (Issue 2793, [`src/agents/turn.rs`](../src/agents/turn.rs)). Claude Code's documentation (<https://code.claude.com/docs/en/env-vars.md>) says that the file is run before each Bash command, in the same shell. That it runs after the shell snapshot sets `PATH`, and that the value in the `--settings` file is used and not one of the environment or of the project's settings, was seen once, on macOS with 2.1.358 (2026-12-25). It was seen neither on Linux nor on `LOWEST`. A version that does it otherwise runs a worker's builds as if there were no places, without a word. So on a new version ask a worker to run `command -v cargo` with its Bash tool: the answer is a path under `<share>/turn/bin`.

An allow rule takes a call out of the auto mode classifier's hands (Issue 292). Claude Code's documentation, "How the classifier evaluates actions" (<https://code.claude.com/docs/en/permission-modes.md>), says each action goes through a fixed order in which the first matching step wins: step 1 is "Actions matching your allow, ask, or deny rules resolve immediately", and step 3 is "Everything else goes to the classifier". It also says that on entering auto mode only the broad allow rules that grant arbitrary code execution are dropped, which an exact `mcp__makiba__<tool>` entry is not. makiba's role settings rely on this: each role allows exactly its own door tools (spec section 12), so the classifier does not stand between an agent and `makibad`. A new version could change the order or the rules that are dropped. The probe is the self-hosting first-day check `review-diff` (Issue 51): a worker's own `review` call must reach `makibad` and not be refused by the classifier. This is the documentation's word until a host run records it.

## History: the move to 2.1.328

The range moved from 2.1.326 to 2.1.328 (Issue 153, 2026-11-20) on a partial rerun, because the host was on 2.1.328 and the run of M4-5 (Issue 35) could not start while `makiba up` refused it. Rerun on 2.1.328 (rows in probes.md section 4): P1 and P11 (M4-2, commit 4f95687); `door-and-base-reach` (13 of 13 cases before the role hooks were wired into the launch; steps 1 to 9 as before and steps 14 and 15 after Issue 144; steps 10 to 13 are tracked in Issue 150); `shell-mode-reach`. Not rerun: P3, P4, P5, P7 to P10 as their own probes, paddock's carried probes, and the first-worker runbook.

Issue 160 (2026-11-20) replaced the upper bound with this rule; it also closed Issue 147, whose automatic check was not built.
