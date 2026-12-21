# Report: a trial of Codex as a worker's agent program (Issue 2487)

makiba runs its workers on Claude Code. Issue 2487 asks whether a worker can also run on Codex without weakening a rule that keeps harm away. This report holds what a trial measured, before any code was written. No Codex worker has taken a task.

## 1. The answer in short

- **Hooks**: a Codex hook can refuse a shell command, a file edit and an MCP call before it happens. A hook that fails in any other way than exit 2 lets the call pass, as in Claude Code.
- **Sandbox**: Codex's `workspace-write` sandbox held writes and the network. It did not hold reads.
- **Startup**: a start with no dialog is possible, with a trust record written beforehand and a flag for the hooks.
- **Messages**: Codex's app-server takes a new turn on an idle thread at once.
- **Usage**: the session files give the tokens of each model call.
- **Open**: section 8 lists what was not measured. The most important item is how to keep the worker's commands from reading Codex's own sign-in file.

## 2. How it was measured

- Program: codex-cli 0.178.0, the native Linux binary, on WSL2 with bubblewrap 0.9.0.
- Three runs on 2026-12-21, each from a script that the operator read first and ran on the host, outside any sandbox. So Codex's own sandbox was measured alone; how it behaves inside another one was not measured (section 8).
- Each command was a harmless one in a scratch repository. A marker file showed whether it ran.
- Signed-in runs used the user's own sign-in in place. It was never copied, because a token refresh in a copy could end the original sign-in. The dialog cases of run 3 used a scratch `CODEX_HOME` with a made-up key and called no model.

### What changed in the user's own Codex folder

- **Run 2**: the terminal program wrote a folder-trust record into the user's `config.toml`. The script put the original back from a copy taken before the run.
- **Run 3**: 18 paths under the user's `~/.codex` changed while it ran: caches, the log database, helper files and files of the app daemon. Two other Codex processes ran at the same time, so not every change is the trial's. `config.toml` and `auth.json` were byte for byte as before.

## 3. Hooks that refuse, fail or time out

The hook ran before one shell command (`PreToolUse`), with a timeout of 3 seconds.

| The hook | The command ran |
|---|---|
| exits 0 | yes |
| answers with a well-formed deny | **no** |
| exits 2 | **no**, and its reason reaches the model |
| exits 1 | yes |
| prints something that is not JSON | yes |
| answers with an unknown decision | yes |
| runs past its timeout | yes |
| is killed by a signal | yes |
| names a program that does not exist | yes |
| is not trusted | yes, and nothing says so |

- makiba's hooks answer for this only once they run: each ends its check within 20 seconds and refuses with exit 2 by itself. One that is missing, killed or timed out does not (section 8, `onFailure`). For Codex, each hook's timeout must therefore be above 20 seconds.
- Hooks given on the command line ran only with `--dangerously-bypass-hook-trust`.
- Hooks in a project's own `.codex/hooks.json` did not run, because the project was not trusted.

### Which calls a hook sees

| Case | It happened | Before-hook | After-hook |
|---|---|---|---|
| shell command that fails | - | ran | ran, with the output and no exit code |
| shell command, refused | no | ran | did not run |
| file edit (`apply_patch`) | yes | ran | ran |
| file edit, refused | no | ran | did not run |
| MCP call, not refused by the hook | no, see below | ran | did not run |
| MCP call, refused | no | ran | did not run |

- The shell tool's name in the payload is `Bash`, and the command is in `tool_input.command`, as in Claude Code.
- A file edit arrives as `apply_patch`, with the whole patch text in `tool_input.command`.
- A matcher `Bash` kept the hook off file edits.
- Codex refused the MCP call by itself: "MCP tool call requires approval, but approval policy is never". A worker needs a setting for this before it can report to makiba.

## 4. Codex's own sandbox

With `--sandbox workspace-write`:

- a write outside the workspace failed ("Read-only file system");
- `curl https://example.com` failed ("Could not resolve host");
- a file outside the workspace **was read**.

One permission profile was tried to limit reads. It also hid Codex's own program, so every command failed. A working read limit was not found.

## 5. Startup dialogs

Screens were read for up to 25 seconds, with no key pressed.

| Start | Screen |
|---|---|
| no sign-in | a sign-in menu |
| no trust record | "Trust this folder?" |
| trust given by `-c` only | "Trust this folder?" |
| trust record in `config.toml` | the prompt line, no dialog |
| the same, with a hook nobody reviewed | "Hooks need review" |
| the same, with `--dangerously-bypass-hook-trust` | the prompt line, no dialog |
| trust record, update check on | the prompt line under a banner, no dialog |

- In one start the prompt line showed first and the trust dialog came later. A first prompt line does not prove that the start is over.
- The terminal program writes to `config.toml` by itself.
- Codex starts the MCP servers that its configuration declares. The one the user's configuration declares started in run 2.
- The start screen lists the other conversations of the same `CODEX_HOME`.

The last three points are why a worker should not run on the user's own Codex folder.

## 6. Messages to a worker that waits

Measured with `codex app-server`:

- After 30 seconds idle, a new turn was accepted in 0.012 seconds, and its answer came after 1.4 seconds.
- A message sent into a running turn reached it in 0.015 seconds, and the final answer took it into account.

Typing into the terminal program was not measured: in the one attempt the keys reached the trust dialog.

## 7. Token usage

- Session files are `sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl` under `CODEX_HOME`. The first line names the working folder.
- Each model call has one `token_usage_record`, with its own `response_id`, the model and the tokens.
- `input_tokens` includes the cached tokens.
- `token_count` lines hold running totals, so adding them up counts tokens twice.
- The first line also holds an account id, so a session file must be cleaned before it is shared.

## 8. Not measured

- A setting that hides Codex's sign-in file from the worker's commands and still lets them run.
- Codex's sandbox inside an outer one.
- The approval setting that lets MCP calls run, and the after-hook of an MCP call that succeeds.
- The after-hook of a file edit that fails.
- Whether hooks see text typed into a shell that is already running.
- Whether makiba's terminal base reports a Codex terminal as idle, and whether a line typed there is taken as one prompt.
- The option that is said to make a failed hook refuse (`onFailure`). makiba's hooks refuse by themselves only once they run: one that could not start, crashed or was timed out let the call go on. makiba's settings for Claude Code now set the option on every hook that goes before a tool call (Issue 2585); whether Codex does what it says is not measured.

## 9. What makiba's worker hooks would need

- **As they are**: the hooks that read shell commands, and git's own hooks.
- **To be taught the file edit**: `worker-boundary` and `tracked-files`, which know only Claude Code's file tools.
- **Nothing to watch**: the hook on subagents and the one that records what Claude Code's auto mode refused. Codex has no counterpart to that automatic check, so its protection would be missing.

## 10. The work that follows

The rest of Issue 2487 is cut into four slices, each a follow-up Issue:

- **A**: the code outside `src/agents` reaches Claude Code's own folders and dialogs only through the `Agent` trait.
- **B**: the token usage of a Codex conversation, and nothing else: `usage_files` and `usage_calls`.
- **C**: `apply_patch` in the hooks `worker-boundary` and `tracked-files`.
- **D**: the launch of a Codex worker. It also holds the readers that only a launch uses: the conversation id with the hook `codex-session` that records it, the prompt line, and the startup dialogs.

D waits for A, B and C, for measurements of the first six points in section 8, and for a sign-in of makiba's own. Each safety line that the measurements leave weaker is the person's decision.
