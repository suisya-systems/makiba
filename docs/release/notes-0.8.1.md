# makiba 0.8.1

Released after 0.8.0 (2026-12-23). It is mostly for macOS: 0.8.0 stops there at the first steps, because the GitHub CLI cannot check GitHub's certificate inside an agent's sandbox. The secretary now does its GitHub work through makiba itself, on Linux and macOS alike. Your stored data needs no migration, the base and the screen need no update, and there is one thing for you to do: after installing, run `makiba down --secretary` and then `makiba up`, not `makiba restart` alone (the reason is at the end of this page).

The release on GitHub: <https://github.com/suisya-systems/makiba/releases/tag/v0.8.1>

Install and update: see [installing.md](../installing.md). The steps for updating are at the end of this page.

## What you notice

### GitHub steps of the secretary

- The secretary reads and writes Issues, lists, reads, opens and corrects pull requests, reruns a pull request's failed jobs and reads the log of a CI job through `makibad`. None of this merges, approves or marks a pull request ready.
- The Issue tool serves registered projects only. An Issue in a repository that is not registered is no longer covered by the secretary's Issue skill: register the repository, or file it yourself.
- A goal setup or a skill audit reads the repository's files from a clone `makibad` has just fetched.
- With a `gh` that refuses to print a CI job's log because of its colour codes (seen with 2.108.0), 0.8.0 could not read the log, and did not land a change whose acceptance check failed on your signed approval. Both now work.

### Setting up a project

- `makiba setup` proposes PyPI's two hosts for a Python repository whose lockfiles or requirements files show that packages come from PyPI.
- When a project is first registered and none of the usual package hosts of its language is listed, the secretary tells you, with the command that lists them.

### macOS

Read what is measured before you rely on it. It was measured on one Intel Mac (macOS 26.7.5), with code newer than 0.8.0, and not with this release except where it is named. Nothing was measured on a Mac with Apple silicon, and nothing below is said of one.

What changes on a Mac:

- `makiba up` on the desktop no longer stops at "does not carry the environment". `SSH_CONNECTION=local` is not needed any more.
- Agents' shell commands, hooks and connector start without a connection to `launchd`, which closes the gap 0.8.0 named (`launchctl kickstart`). The price: `ssh`, git over ssh and programs that ask the system for the account (Python's `pwd`, node's `os.userInfo()`) fail in agents' commands, also in what you type after `!` to the secretary. Your own terminal is not changed. A `CLAUDE_CODE_SHELL_PREFIX` of your own is not used for agents, and where your organization's managed settings set one, the agents do not start.
- A worker of a Python project reads what `pip install --user` installed with Apple's `python3`, so it can run your pytest. Other tools' folders under `~/Library` are not opened yet ([#2753](https://github.com/suisya-systems/makiba/issues/2753)).
- `gh` run by an agent inside the sandbox still fails there. The secretary's steps above do not use it.

What was seen to work, in separate runs, with a throwaway private Python repository where one was needed:

- `makiba up`, run in the Mac's Terminal without the variable (from a command file, not typed by hand), started makiba.
- A worker ran a test with a pytest from `pip install --user`.
- The secretary listed, opened, read back and closed Issues. A worker was dispatched and committed, `makibad` pushed and opened the pull request, CI failed at the test commit as it should, and the fix passed the diff review by codex and CI.
- With later code, the secretary listed and read a pull request and read the files of `main` through `makibad`.
- `launchctl kickstart` of a job loaded from outside was refused to the commands of the worker, the secretary and the curator.
- With still later code, the secretary read the log of a failed job and of a passed one and searched in a log, and a repository that is not registered was refused.
- The secretary had a pull request's failed jobs rerun, and the notice of the new result came back with an excerpt of the log. It corrected a pull request's body, and the text stayed after a later push. The notice of a failed CI held the failed step and the line of the cause.
- That code was installed with cargo over an earlier build, and makiba was started again with `makiba down --secretary --stop-base` and `makiba up`.
- A whole landing, with makiba built from 41f0fb4c (before this release, not the release itself): `makibad` asked for the merge, the person approved it with `makiba merge approve`, `makibad` landed it by squash, the Issue closed and the task completed.
- With the published 0.8.1, the install line of [installing.md](../installing.md) with `--with-base`, over a build of `main` from between 0.8.0 and 0.8.1, then `makiba down --secretary` and `makiba up`: each ended with exit 0, `makiba --version` said 0.8.1, the base was herdr-core 0.1.22, and four running tasks were suspended and resumed.

Not tried on a Mac:

- A review by the Claude reader in such a run, and sleep and wake.
- Opening a pull request by the secretary is not confirmed: the one call, made in the same turn as the push, was refused by GitHub. `makibad` usually opens it itself, and did then.
- A first install on a Mac that never held makiba, and the update from the release 0.8.0 to this release.

What stays open there (the whole table is in [threat-model.md](../threat-model.md), and `makiba doctor` prints it):

- Whether an agent's command can start an application with `open`, and whether it can read the GitHub CLI's login in the keychain, are not measured.
- An agent whose sandbox cannot start goes on, where on Linux it ends; its command did not run, in the one way this was tried.
- The sandbox of the declared tests holds less than on Linux: a process of the run that leaves its process group outlives it.
- CI runs makiba's tests on a virtual Apple silicon runner; a failure of a test listed in [macos-left-out.txt](../macos-left-out.txt) does not turn that job red.

### Running makiba

- When an upgrade run ends, the upgrade log says how.
- A verb that refuses only because you exported `CLAUDE_CODE_OAUTH_TOKEN` yourself now says to unset it.
- The page for [moving to another machine](../moving-to-another-machine.md) now holds a trial beside a running makiba, and a comparison that does not call an empty result the same.

## What was left out

- macOS: see "Not tried" and "What stays open" above. The walk from the install to a first landed change on a real Mac is [#2534](https://github.com/suisya-systems/makiba/issues/2534).
- Codex as a worker's program is not part of this release.
- makiba makes no copy of your state database; this release does not migrate it.

## Updating

What was checked, from the code between 0.7.0, 0.8.0 and this release (no update from either release was run). It holds from 0.8.0 and from 0.7.0:

- **Stored data.** The schema stays at 16: nothing is migrated.
- **Settings.** No setting of yours was added, renamed or removed.
- **The base.** herdr-core stays at the pinned 0.1.22, so `makiba base upgrade` is not needed.
- **The screen.** The screen model's interface stays 3; makiba-screen needs no update.

**Use `down --secretary` and `up`, from either version, on Linux and on macOS.** `makiba restart` keeps the sessions that run, and `makiba upgrade` (from your shell or the screen) keeps the secretary. A secretary kept from before has the old version's settings and skills: its settings do not allow the new tools for Issues, pull requests and logs, which `makibad`'s notices now name, and on macOS its commands keep their connection to `launchd`, and its `gh` steps go on failing. `makiba down` alone ends the workers but keeps the secretary. Your workers go on with their conversations. The secretary does not keep its conversation: a new one takes over from makiba's records, so ask the old one to write down anything it holds only there first. A curator that runs at that moment is not ended by `down`; `makibad` ends it when it reports or its time limit has passed.

**On a Mac, if you started 0.8.0 with `SSH_CONNECTION=local`:** the base started that way keeps running through `down` and `up`. Add `--stop-base` to `down` this once.

**From 0.7.0 there is more.** Read [the notes of 0.8.0](notes-0.8.0.md) too. Its sessions have their door token on the command line, which the same `down --secretary` and `up` end. If you update from the screen, the 0.7.0 program may say that the upgrade did not start while the run still goes on: look at the log it names and at `makiba --version` before you try again. Right after the update you may be told of a default branch that is already red, a range that had spent its budget may put its question to you, and a done report at a head whose CI failed under 0.7.0 may be refused until CI reports again.

The owner's steps, one command each:

```sh
cargo install --locked --force --git https://github.com/suisya-systems/makiba --tag v0.8.1 --bin makiba --root ~/.local makiba
```

```sh
makiba down --secretary
```

```sh
makiba up
```

If makiba was installed from a release archive instead, run `makiba upgrade --version 0.8.1`, then `makiba down --secretary` and `makiba up`.
