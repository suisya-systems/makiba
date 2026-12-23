# makiba 0.8.0

Released after 0.7.0 (2026-12-21). About 90 changes landed since. The ones you notice are below. The main one is that makiba now holds the work for macOS, which 0.7.0 did not. Read what stays open there before you use it: on macOS an agent can start a job that the system already holds, outside its sandbox. Your stored data needs no migration (the schema stays at 16), the base and the screen need no update, and there is one thing for you to do: after installing, run `makiba down --secretary` and then `makiba up`, not `makiba restart` alone (the reason is at the end of this page).

The release on GitHub: <https://github.com/suisya-systems/makiba/releases/tag/v0.8.0>

Install and update: see [installing.md](../installing.md). The steps for updating from 0.7.0 are at the end of this page.

## What you notice

### macOS

makiba 0.8.0 is the first release that holds the work for macOS. It is not yet tried from the install to a landed change on any Mac. What was measured was measured on one Intel Mac (macOS 26.7.5, Claude Code 2.1.354), single parts by hand, with scripts and with code newer than 0.7.0, not with this release. Nothing was measured on a Mac with Apple silicon, and nothing below is said of one.

What the code now does on a Mac:

- `makiba up` and `makiba doctor` name what is missing (the Command Line Tools, Homebrew, or Homebrew off your `PATH`), and `up` and the upgrades refuse before they start or stop anything where no sandbox starts.
- A second reader can run there: a fresh Claude session, with a token of `claude setup-token` in `reader.token` beside the person key (by default `~/.config/makiba/reader.token`, readable by you alone), or codex when it is one program file (not installed by npm) signed in with `auth.json`. `makiba doctor` says which applies.
- Declared tests are judged there before a push.
- Agents are denied the other disks under `/Volumes` and the per-user temporary and cache folders. Keep your repositories and makiba's folders on the internal disk. Apple's `git`, `cc`, `make` and `xcrun` may then print "couldn't create cache file" and go on.

What was measured on that Intel Mac:

- The shell commands of the worker, the secretary and the curator were refused the person key, the approval key and `state.db`, the rest of the home, other workers' folders (the secretary may read them), an outside host that is not listed, the arguments and environment of processes outside, the per-user folders, the listing of `/Volumes`, the login keychain's items, `launchctl submit`, and `launchctl print` of a job loaded from outside. The keychain was asked in earlier runs than the rest.
- They were not refused `launchctl kickstart` of such a job (below).
- The second reader's sandbox refused what its rules say, and the real reader reviewed a change there with a token. A review that lands, by a running makibad on a Mac, is not measured.
- The declared tests' sandbox refused decoys of the keys and of the home, and a Rust, a Python and a Node fix were judged.

What stays open on that Intel Mac (the whole table is in [threat-model.md](../threat-model.md), and `makiba doctor` prints it on a Mac). With it, every line of the table is weaker there than on Linux:

- **An agent's command can start a job that launchd already holds, outside the sandbox** (`launchctl kickstart`). The job runs with your rights, under none of the sandbox's lists. This was seen with a job that the test itself had loaded: the agent chose only that it starts, and when. That an agent can choose what such a job runs was not seen. What this is worth to an agent rests on the jobs your Mac holds, which makiba does not look at. **This gap is open in this release.** The owner has chosen how to close it ([#2724](https://github.com/suisya-systems/makiba/issues/2724)); that is not in 0.8.0.
- Whether an agent's command can start an application with `open` is not measured: the one call tried failed for another reason than a refusal.
- **`gh` run by an agent inside the sandbox failed its certificate check** there ([#2723](https://github.com/suisya-systems/makiba/issues/2723)), so expect the secretary's own `gh` steps to fail on a Mac. makibad's own `gh` runs outside the sandbox. Whether other calls to GitHub's hosts fail alike was not measured.
- An agent whose sandbox cannot start goes on, where on Linux it ends; its command did not run, in the one way this was tried.
- Whether an agent can read the GitHub CLI's login in the keychain is not measured.
- The sandbox of the declared tests holds less than on Linux: a process of the run that leaves its process group outlives it.

And beside it:

- On Apple silicon every line of the table is not measured, and neither the second reader's sandbox nor the tests' sandbox is known to hide your other processes.
- Untried on any Mac: the install line, `makiba up` and `makiba down` as a whole, a task from request to landing, and the screen. CI runs makiba's tests on a virtual Apple silicon runner; a failure of a test listed in [macos-left-out.txt](../macos-left-out.txt) does not turn that job red.

The steps for a Mac are in [start-on-your-own-repository.md](../start-on-your-own-repository.md). Work in a terminal on the Mac itself, not over SSH.

### Questions, merges and CI

- When a range's spent budget keeps out an Issue that an open task of the range waits for, you are asked at once; a yes starts it outside the budget.
- A range task's head that no diff review read goes back to the worker for one round, not to you.
- A design that lists a `.github/` step beside code is refused before you are asked.
- A merge the gate refuses while checks still run asks you nothing yet; makibad asks the gate again, and asks you after an hour.
- A pull request under a merge hold no longer keeps others out of the queue.
- A done report is taken when its pull request has merged, or when only checks that are not required are red.
- The secretary is told when CI on a default branch is red after a landing, and when it is green again.
- A CI failure notice keeps the last error lines of a failed step.

### Cost and usage

- `makiba status --json` can sum usage and cost over a period: `--usage-week`, or `--usage-from` and `--usage-to`. The screen has no period choice.
- A cost that holds unpriced calls also shows the cost of the priced ones, and what was left out.

### Safety

- A door token is no longer on any process's command line or in its environment (see the update steps for sessions started before).
- A role hook that cannot run now refuses the tool call, and makibad puts its program back when it is missing.
- A commit that still holds conflict marks is refused.
- A launch's settings file is written once and whole. This closes a window in 0.6.0 and 0.7.0 in which a relaunched worker's earlier process could read outside its scope; no such read was seen or looked for.
- The codex reader starts with its account's apps and plugins and every configured tool server off. Where the servers cannot be confirmed off, the Claude reader is used. A codex too old to know the two features ends before it asks the model, and the other reader takes the round (tried: 0.178.0 and 0.179.0).

### Running makiba

- `makiba move out <file>` and `makiba move in <file>` take your history to another machine ([moving-to-another-machine.md](../moving-to-another-machine.md)). Not tried on a Mac.
- `makiba upgrade` asked from the screen says that a run did not start only once the run has ended; until then it says that it still waits, and names the log.
- `makiba up` and `makiba base upgrade` refuse a socket path longer than the system allows, and suggest a shorter `XDG_RUNTIME_DIR`.
- Where the path of a launch's temporary folder under the state folder is too long, the folder is now made under `mk-<uid>/` in the shared temporary folder, or in the folder `MAKIBA_SHORT_TMP` names.
- Pushes work with git 2.38 to 2.41 (from git's release notes; no such git was run).

## What was left out

- macOS: see "What stays open" above. The walk from the install to a first landed change on a real Mac is [#2534](https://github.com/suisya-systems/makiba/issues/2534).
- Codex as a worker's program is not part of this release: only trial work and the hooks for it have landed.
- makiba makes no copy of your state database; this release does not migrate it.

## Updating from 0.7.0

What was checked, from the code between v0.7.0 and this release (no update was run):

- **Stored data.** The schema stays at 16: nothing is migrated.
- **Settings.** Nothing was added, renamed or removed. `MAKIBA_SHORT_TMP` is a new environment variable that you need only if the usual short folder cannot be used.
- **The base.** herdr-core stays at the pinned 0.1.22, so `makiba base upgrade` is not needed.
- **The screen.** The screen model's interface stays 3; the new fields are additions. makiba-screen needs no update for this release.
- **Door tokens: use `down` and `up`, not `restart` alone.** Sessions started by 0.7.0 have their token on the command line, and their settings do not deny the new folder that holds the tokens of newer launches. `makiba restart` keeps those sessions as they are, and so does `makiba upgrade` (from your shell or the screen), which restarts makibad. `makiba down` alone ends the workers but keeps the secretary. `makiba down --secretary`, then `makiba up`, launches your workers and the secretary anew. It does not end a curator (the short-lived session that tidies the lesson notes) that runs at that moment: makibad ends it and revokes its key when it reports, or once its time limit (30 minutes by default, counted from when its launch was verified) has passed. That happens only while makibad runs, and an end that fails is tried again, so there is no fixed latest time; until it is ended it is an old session like those above. Your workers go on with their conversations. The secretary does not keep its conversation: a new one takes over from makiba's records, so ask the old one to write down anything it holds only there first.
- **If you update from the screen.** The 0.7.0 program may say that the upgrade did not start after 30 seconds while the run still goes on. Look at the log it names and at `makiba --version` before you try again.
- **Right after the update** the secretary may be told at once that a default branch is already red, and a range that had already spent its budget with a task waiting may now put its question to you. A done report at a head whose CI failure 0.7.0 recorded may be refused until CI reports again.

The owner's steps, one command each:

```sh
cargo install --locked --force --git https://github.com/suisya-systems/makiba --tag v0.8.0 --bin makiba --root ~/.local makiba
```

```sh
makiba down --secretary
```

```sh
makiba up
```

If makiba was installed from a release archive instead, run `makiba upgrade --version 0.8.0`, then `makiba down --secretary` and `makiba up`.
