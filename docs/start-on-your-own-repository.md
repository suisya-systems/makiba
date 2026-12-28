# Start on your own repository

This page takes you from nothing to makiba working on a GitHub repository of yours: install, first launch, preparing the repository, its goals, your first request, and what you will be asked. It is written for makiba 0.8.1. Words in angle brackets are yours to fill in: `<OWNER/NAME>` is your repository, `<slug>` the short name makiba gives it.

Type every command in your own login shell, not inside Claude Code: `makiba up`, `makiba down` and `makiba base upgrade` refuse to run when a `CLAUDE*` variable or a base terminal's `HC_*` variable is set.

## 1. What you need

- Linux (x86_64 or aarch64, glibc 2.35 or newer) or macOS (Apple silicon or Intel). Under Windows, use WSL.
- Claude Code, logged in.
- For the install line below: `curl`, `tar` and `sha256sum` (or `shasum`), and for its base `bash` and `python3`.
- A GitHub repository with a default branch, which you can administer.

`makiba up` checks the rest of what makiba needs on this machine and prints one list of what is missing, each with the line that installs or mends it here. For `gh` on Debian and Ubuntu, whose own packages are too old to log in, that line adds GitHub's apt repository and its signing key to this machine; `gh` older than 2.87 is listed with the same line.

Some `gh` refuse to print the log of a CI job, because it holds colour codes: `the response contains terminal escape sequences; pass --allow-escape-sequences to output it anyway`. This was seen with `gh` 2.108.0 on a Mac on 2026-12-23; `gh` 2.96.0 on Linux read the same log. makiba 0.8.1 or newer reads the log with both. With such a `gh`, makiba 0.8.0 says in its notice of a failed CI that the job's log could not be read, and does not land a change whose acceptance check failed on your signed approval.

`makiba up` also needs `XDG_RUNTIME_DIR`, a folder only you can read, for its sockets. macOS sets none, and some Linux logins set none. Where it is not set, `makiba up` asks once whether to make `~/.makiba-run` and add these two lines to your login profile (`~/.zprofile` for zsh); after a yes, open a new terminal and run `makiba up` again. To do it yourself, add them:

```sh
export XDG_RUNTIME_DIR="$HOME/.makiba-run"
mkdir -p -m 700 "$XDG_RUNTIME_DIR"
```

### On a Mac, before section 2

These steps were written from documentation and from makiba's code; section 10 says what has been tried on a Mac. On a Mac this page needs makiba 0.8.1 or newer: in 0.8.0 the secretary's GitHub steps fail there, and the releases before it do not hold the work for macOS. Only 0.8.0 or newer has a second reader there (section 5), says in `makiba up` and `makiba doctor` that the Command Line Tools or Homebrew are missing, and has git's own hook refuse a worker's commit that skips the hooks.

1. Work in a terminal on the Mac itself, not over SSH: Claude Code keeps its login in your login keychain, which an SSH session may not be able to use.
2. Install Apple's Command Line Tools, and wait until their installer has finished: `xcode-select --install`. Until then `git` and `python3` in `/usr/bin` only start that installer, and the install line below needs `python3` for the base.
3. Install [Homebrew](https://brew.sh) as its page says, also the lines it prints at its end, which put `brew` on your `PATH`. The lines `makiba up` prints for a missing program use it (makiba 0.8.0 or newer also says when Homebrew itself is missing or not on your `PATH`). Then `brew install gh` and `gh auth login`.
4. Put `~/.local/bin` on your `PATH`, then open a new terminal:

   ```sh
   echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zprofile
   ```

5. Keep your repositories and makiba's folders on the Mac's own disk. The agents are denied `/Volumes`, where macOS mounts other disks, so they cannot work on a repository there (read from the code, not tried).
6. Know what the agents' commands cannot do on a Mac. In makiba 0.8.1 or newer they have no connection to `launchd`, so that they cannot start a job outside their sandbox. The price is that some programs fail in them: `ssh`, git over ssh, and programs that ask the system for the account, such as Python's `pwd` and node's `os.userInfo()`. This also holds for what you type after `!` in the secretary's session; your own terminal is not changed. If you set `CLAUDE_CODE_SHELL_PREFIX` for Claude Code yourself, the agents do not use it, and `makiba doctor` says so; where your organization's managed settings set it, the agents do not start.
7. For a Python repository, install pytest for yourself with `python3 -m pip install --user pytest`. In makiba 0.8.1 or newer the workers may read what Apple's `python3` installs that way (the `lib` and `bin` folders in `~/Library/Python/<version>`), and `makibad` judges a declared test before a push with the same pytest.

## 2. Install makiba and its base

One command installs both (see [installing.md](installing.md) for the options, updates and the checks):

```sh
curl -fsSL -o install.sh https://github.com/suisya-systems/makiba/releases/latest/download/install.sh && sh install.sh --with-base
makiba --version
```

It installs `~/.local/bin/makiba` and the base, `~/.local/bin/herdr-core` and `~/.local/bin/hc`, after checking the SHA-256 of both downloads; if a check fails, it places neither. If it says `~/.local/bin` is not in your `PATH`, add it.

The base, herdr-core, runs the agents' terminals. makiba runs only against the one version it pins, which the command picks for you. It exits 10 if another `herdr-core` or `hc` comes first in your `PATH` (or in `HC_BIN`), and names it; remove that one or put `~/.local/bin` first. Later moves of the pin are in [upgrading-the-base.md](upgrading-the-base.md).

## 3. First launch

```sh
makiba up
makiba status
```

`makiba up` starts the base, `makibad` and the secretary. It also makes your person key and your approval key (`~/.config/makiba/`), and prints the approval key's line for `.github/acceptance-approvers`.

`makiba status` shows the organization. Its `secretary:` line ends with `attach with <command>`. Type that command to open the secretary's terminal. That terminal is where you talk to makiba from now on. Leave it running, and use another shell for the `makiba` commands below.

### The screen

makiba also has a screen for you: [makiba-screen](https://github.com/suisya-systems/makiba-screen), a mod of [herdr-app](https://github.com/herdrdev/herdr-app). It is optional. It shows, among other things:

- what waits for your answer, and the merges that wait for you;
- your ranges, and the Issues ready to start;
- a task's history, and each project's phase and the landings you have not seen;
- the secretary, with a panel under the screen that shows its terminal.

![The screen on made-up data: counts at the top; projects and views on the left; two questions, a range waiting for approval and the tasks of a range in the middle; Issues ready to start on the right](https://raw.githubusercontent.com/suisya-systems/makiba-screen/main/docs/screenshot/screen.png)

It acts only on your press. You can then answer a pending entry yes or no, with a note if you like; approve a proposed range or a pending merge, by typing its id; register a proposed repository (section 4); ask the secretary to look, to discuss, to change a range or to start an Issue; resume a paused range; restart makiba or update it to the latest release; and mark a project's landings as seen. For a merge you do by hand, it opens the pull request's page on GitHub.

Its README holds the install steps. They have been tried for herdr-app on Windows with makiba in WSL. The steps for Linux and macOS have not been tried on a real host, and how to set up the conversation panel there is not established. The rest of this page does not need the screen: it gives the commands for your shell.

## 4. Prepare and register your repository

You can ask the secretary to prepare it: `makibad` reads the repository and the proposal appears on your screen, with a line saying the secretary asked, and you approve it there. Preparing changes nothing, and only you can approve. The screen shows what is proposed and what to know about it, not the readiness report below. Or prepare it yourself:

```sh
makiba setup <OWNER/NAME>
```

`setup` first asks `makibad` what it already holds: the allowed owners, the projects, the project's network hosts and the repository's goal ledger. Then it reads GitHub with your `gh` login: the default branch, its file list, its npm and Cargo lockfiles, its Python lockfiles (`uv.lock`, `poetry.lock`, `Pipfile.lock`) and requirements files (`requirements*.txt`), the branch's rulesets and protection, and `.github/acceptance-check`. It changes no setting and registers nothing until you answer. It proposes what is missing of these, each with its reason:

- adding the owner to `allowed_repo_owners`, so that the secretary may register and fetch the owner's repositories. This allows every repository of that owner.
- registering the project `<slug>` (the repository's name in lower case, or `--slug <slug>`). `makibad` then clones it under `~/makiba-repos/<slug>`.
- the network hosts the project's workers may reach (`network_hosts`), read from its npm and Cargo lockfiles and `rust-toolchain`, each with its source. For Python it proposes `pypi.org` and `files.pythonhosted.org` where `uv.lock`, `poetry.lock`, `Pipfile.lock` or a `requirements*.txt` shows that packages come from PyPI. Another index, or a form it does not read, is a question and never a host. `pyproject.toml` is not read: with no lockfile beside it, it is a question too. A requirements file proposes nothing, and is a question, when a `uv.toml` or a `pip.conf` is in its folder or above, or a `pyproject.toml` there holds `tool.uv` or cannot be read.
- last, a pull request from the branch `makiba-setup` that adds what the default branch lacks of `.github/trust-paths` (a proposed list: `.github/`, `.claude/`, `.mcp.json` and the test folders it found) and your approval key's line in `.github/acceptance-approvers`. It is opened with your `gh` login, after the other items are applied: by `makiba setup` in your shell, or when you approve a preparation the secretary asked for. Land it as soon as you have read it: until the default branch has the trust list, every design that waits for approval and every edit of an existing test comes to you, and a CI check of your signed approvals cannot pass one without the key's line. makiba will not merge it or remind you. While a pull request from `makiba-setup` is open, it is not proposed again.

Under `Readiness (read only, nothing here is applied)` it also prints what it found of the default branch's history rules and required checks, the CI workflows, `.github/acceptance-check` and the goal ledger (section 6), with what makiba does where one is missing. Nothing there is changed for you, apart from the two items described next, which are proposed with the question.

What it cannot read is printed under `Questions for you (not guessed)`: another lockfile, a fetch no file shows. For a repository where no CI is found it also says, once and in your language, that a second reader reads each change to code, that a change to documents only need not be read, and that you say yes (section 5); a repository registered without `setup` gets the same words from the secretary. To see when your workflows start, `setup` reads them; for a repository whose workflows only publish (section 5) it says instead, once and in your language, how a change is checked there; a repository registered without `setup`, or one whose workflows `setup` could not read, gets those words from the secretary. It then asks `Apply 1 to <n>? [y/N]` once (`Apply 1? [y/N]` for a single item); with nothing to propose it prints `Nothing to apply.` and asks nothing. Only `y` or `yes` applies, and nothing is applied otherwise; what is applied is applied all together or not at all. Two items come after the rest and each on its own: the required checks the default branch requires, set as the project's `required_checks`, and a ruleset for the default branch with "Restrict deletions" and "Block force pushes", created on GitHub with your `gh` login, which can also remove it. One that fails is said and changes nothing else. The pull request is opened after the rest is applied, and if opening it fails, the rest stays applied. The proposal is also kept: a screen that shows it can approve exactly what it shows, until you prepare the repository again or a setting it sets changes. A preparation the secretary asked for keeps the two items and the pull request too, and your approval applies them, on your screen or with `makiba setup <OWNER/NAME> --slug <slug> --read <n>` in your shell. A proposal kept by `makiba setup` keeps none of the three: if you approve it on your screen, run `makiba setup <OWNER/NAME>` afterwards. Run it again after a no or a failure too. Run it again at any time: it proposes only what is missing. In a WSL shell, at the end it prints the line that adds this organization to the app. To add a host it did not find, set the project's whole list again: `makiba config get network_hosts --project <slug>` prints the current list. Then type `makiba config set network_hosts --project <slug> <hosts>`, with `<hosts>` the current list plus the new host, comma-separated.

**Packages.** When a project is first registered, with `setup` or without, and none of the usual package hosts of one of its tool groups is in `network_hosts`, the secretary tells you: its workers cannot fetch those packages, which hosts they usually need, and the command that lists them. Tools installed on this machine beforehand work without that, and a repository that needs no packages needs nothing.

**Files your tools generate.** A worker writes a file only with its file tools: a new file a Bash call makes in its worktree, which git does not ignore, is removed and the call refused, naming the file. A file git ignores (a build folder, `__pycache__` in a repository that ignores it) is not touched. If your repository keeps files a tool generates (a code generator, a snapshot test writing new snapshots), declare the exact command lines that generate them: `makiba config set generators --project <slug> '["make gen", "cargo insta test --accept"]'`. A worker's Bash call whose whole line is one of them, run from the worktree's root, keeps the new files it writes, and the push lets them through. A line that differs in any byte, or a call made while another Bash call may also be writing, is refused as before, and a file it changes that git already tracks is put back. It applies at each worker's next launch; `makiba config get generators --project <slug>` prints the list, and `'[]'` declares none.

**How much you want to be asked.** `makiba setup` then asks this once for the project, in your language. Type one number:

1. About every change: nothing lands until you say yes.
2. Only when makiba needs you (recommended): a change that passes CI and makiba's checks lands by itself. You are asked about the rest, and some of it you merge in the GitHub web UI, such as most edits of existing tests.
3. As little as possible: as 2, and more edits of everyday tests land by themselves. makiba lists them for you to look at later.

With each of them you still approve every range and answer what waits for you (section 8), and in a repository without CI every change comes to you (section 5). Anything but 1, 2 or 3 chooses nothing, and the next `makiba setup` asks again. For a new project the choice takes effect when the first fetch is done. A proposal you approve on your screen does not ask it: run `makiba setup <OWNER/NAME>` afterwards.

To change it later, set both lines; choice 1 is `human` and `stable`, 2 is `acceptance` and `stable`, 3 is `acceptance` and `early`:

```sh
makiba config set merge_approval_mode <human or acceptance> --project <slug>
makiba config set phase <stable or early> --project <slug>
```

Choices 2 and 3 ask you less once the repository has the file `.github/trust-paths`: without it, every design that waits for approval and every edit of an existing test still comes to you. In that file, list the paths you always want to be asked about, one on each line, a folder ending with `/`; a line that starts with `#` is a comment. You can add the file by hand at any time.

`makibad` reads each of its four lists (`trust-paths`, `check-paths`, `serial-folders`, `acceptance-check`) from `.github/`, from `.makiba/` and from the project's settings at the door, and a list is the union of the places that hold it (two different names in `acceptance-check` are refused; a place that cannot be read closes the list). The settings are for a repository whose folders you do not want makiba's files in: `makiba config set trust-paths --project <slug> "<one entry per line>"` (the same for the other three; `acceptance-check` takes exactly one line), `makiba config get trust-paths --project <slug>` to read what is set, and an empty value removes it. Only your own shell sets them, because a list there decides what you are asked: the secretary and the workers are refused, and no pull request can change it. Nothing else shows a stored list: `config get` does, the secretary is told of each set, and a verdict that came from it names the place as `door:<list>` (for example `door:trust-paths`).

A fifth list, `.github/design-hold` or `.makiba/design-hold` in the same form, names the files whose change needs an approved design first, whoever started the task. When a task's real changes touch one of them, its design needs a yes: yours, or `makibad`'s own where it may approve it (a file that is also in `trust-paths` always comes to you). Until then `makibad` does not send the commits that touch the list to GitHub. Once it has seen such a change among the worker's files, it does not send the task's declared test (the test that goes first, to fail without the change) either; a test sent before that may already be on GitHub. `.github/`, `.claude/`, `.mcp.json` and `.makiba/` are always held, and tests outside them never are. A repository without this list is held to its `trust-paths` in its place, which usually stops more tasks. A change of `trust-paths` or `design-hold` alone, with tests or documents beside it, needs no design, since it never lands without you. A test or document that is itself on the hold list, or in one of those four places, does not count as one beside it. This list is read from the two files only, not from the settings.

**Wait for the first fetch.** After your yes, `makibad` clones the repository in the background, and registers the project only once the clone is done. Until then `makiba status` has no line for it (`projects: none registered`, if it is your first), and `makiba project <slug> <OWNER/NAME>` is refused with `conflict: project <slug> is being fetched already`, which says that the fetch is still under way. Wait before you go on. The fetch is done when `makiba status` shows, under `projects:`, a line that starts with `<slug>: <OWNER/NAME> (default branch`. If it fails, that line does not come and `makibad` tells the secretary why. Ask the secretary, mend the cause, and type `makiba project <slug> <OWNER/NAME>` to fetch again.

`setup` leaves one thing to you.

**CI, if you have it.** CI is optional, and it is the stronger proof. See section 5.

## 5. CI: optional, and the stronger proof

**On macOS give the second reader a token, and use makiba 0.8.0 or newer.** A second reader reviews each worker's change in a sandbox that keeps your files from it. In 0.7.0 it cannot start on macOS, with or without a token. In 0.8.0 or newer codex reads there when it is installed as one program file and signed in with its login file (`auth.json` in `~/.codex`). A codex installed by npm is a script and is not used. This was tried on one Intel Mac, not on Apple silicon. When codex cannot read, a fresh Claude Code session does. The sandbox keeps your keychain, and so your Claude login, from that session, so it needs a token of its own. Run `claude setup-token`, put the token it prints alone on one line in `~/.config/makiba/reader.token` (beside `person.key`, if you moved that), and run `chmod 600` on the file. If your terminal broke the token over two lines, join them: a file with a space or a second line in it is not used. With neither codex nor the token no review runs: under the merge approval mode `human` each such merge comes to you with a warning, and under `acceptance` you merge it in the GitHub web UI. On Linux the file is not needed.

With CI, `makibad` merges a pull request only when CI passed at its exact head, and its proof is a run apart from the worker.

**Without CI**, a pull request still lands from makiba, on your key alone:

- The worker makes no test commit. Where a test fits, it goes with the change, and the worker's report says how the change was tried.
- A second reader reads a change to code, as for any code task; a change of only Markdown or files under `docs/` need not be read. Under `human` a code change no diff review passed is not held back: its entry carries that warning too. Under `acceptance` it is refused and you merge it in the GitHub web UI. A head the last diff review did not read is refused under both modes, docs-only or not, unless that review carries to it over merges of the base.
- `makibad` watches the head for checks and, after about five minutes with none, tells the secretary. The secretary then asks for the merge.
- A request the rest of the gate (below) lets through always comes to you as an entry, also under `acceptance`, with the warning `this repository has no CI: nothing but the worker has run this change`. Only `makiba merge approve <id>`, typed by you, lands it.

The merge gate reads this again at each request. It takes a repository as one without CI only when all of these hold: the watch of this head found no check; makiba has never recorded a CI result for the repository; the pull request goes into the default branch; neither that branch nor the head has a file under `.github/workflows/` (but see below for a repository that only publishes); GitHub shows no check, status or unfinished workflow run at either; no required check is set with `required_checks` or read on the branch; and the branch declares no test. Otherwise it refuses, says which did not hold, and you merge the pull request in the GitHub web UI. The rest of the gate stays: a head the second reader did not read is refused, and under `acceptance` so is a code change with no review and an edit of an existing test.

**A repository that only publishes**, such as a site with a deploy workflow, goes the same way when every file under `.github/workflows/` starts only on a push to the default branch, and by hand if you like:

```yaml
on:
  push:
    branches: [main]
  workflow_dispatch:
```

The `on:` block must be written like this (the branch may also be a `- main` item); another trigger or filter, such as `pull_request`, `paths`, `tags` or `schedule`, keeps the rules for CI. The pull request must leave those files as the default branch has them, GitHub may show nothing at the pull request's newest commit, and at the default branch's newest commit only runs of those files. makiba cannot tell publishing from testing that runs after a merge, so the warning names each file and says that your approval also says this automation only publishes. If it tests, do not approve: merge in the GitHub web UI. GitHub Pages' built-in publishing from a branch, and a hosting service that reports on commits, are not covered yet.

Limits of this way: `makibad` neither asks for the merge nor updates the branch by itself, and each new head waits about five minutes. A pull request that declares a test does not land this way. A repository whose CI makiba has seen once keeps the rules for CI, also after the CI is removed. A CI service set up only outside the repository is not noticed until it shows a check.

If you want the stronger proof, add CI before the first request:

- Add a GitHub Actions workflow that runs the repository's tests `on: pull_request`, and on `merge_group` too if you use GitHub's merge queue.
- Open a pull request by hand that adds it, see its checks run and pass, and merge it into the default branch in the GitHub web UI.
- Type `makiba project <slug> <OWNER/NAME>`, which brings makiba's clone up to date: a worker's branch starts from the default branch as that clone last fetched it.

The workflow must be on the default branch before you approve a range. makiba does not check that for you, but a worker's pull request has no workflow to run without it, and the worker cannot add one first, since its first commit is the test alone.

In a repository with CI, a code task is test-first: its first commit is the test alone, and `makibad` pushes that commit by itself first. It pushes the fix only after CI has failed there. The gate then lands the pull request when either of these holds:

- The repository names its own acceptance check in `.github/acceptance-check`, the head leaves `.github/workflows/` as the base has it, and every run of that check at the head succeeded.
- Or the same CI job (the same app, check name and workflow) concluded `failure` at the test commit and `success` at the head, and both runs were made against the same base.

The second rule judges the CI job, not the test inside it: it does not prove that the declared test itself ran. So keep the tests in one job whose failure means a test failed. makiba's own repository runs an acceptance check as a job. How it works is in [acceptance-check.md](acceptance-check.md).

In a project whose `repository_mode` is `limits`, nothing goes to origin under your name before your yes. `makibad` runs every check of the push as usual, then asks you about that exact head in an entry of its own. The entry shows:

- the head;
- what the local acceptance check found there (the side it judged and its last line), or why it judged nothing;
- the commits that would go.

Only your own yes lets the head go, and the pull request opens only after that push. A later head, a fix or a merge of the base is asked about again. While a push of the project is under way, `makiba config set repository_mode` is refused; set it again once the push has ended.

Under `limits` the test commit is never pushed alone, so you are not asked about it. Instead, `makibad` runs the local acceptance check at the test commit:

- If the check shows that the declared tests fail there, that is the test-first proof. The worker is told to go on to the fix, and you are asked once, about the head that holds the fix.
- If the check cannot show it (no acceptance check is named, the branch changes a build manifest, or the check could not run), you are asked in an entry of its own whether the task goes on without the test-first proof. After a no, nothing is pushed and the task waits.

Either way, the merge gate gives the pull request the verdict `ci_not_failed`, which only your key lands, unless CI failed at the test commit.

## 6. The goal ledger

The goal ledger says what the project aims at, as a few clauses `G1..Gn`, the first served first. makiba orders the work it picks by the clause each Issue names.

In the secretary's terminal, ask: "Set up the goal ledger of `<OWNER/NAME>` with me."

The secretary does the following:
1. It tells you what it reads (the README and the open Issues) is sent to the model's provider, and waits for your yes.
2. It proposes three to five clauses.
3. It asks you, one clause at a time, what is aimed at and what would show it unmet.
4. It checks the draft and shows it whole.

It places the ledger only when you say so in your own words. To see what is placed:

```sh
makiba goal show <OWNER/NAME>
```

The format is in [goals.md](goals.md), which is makiba's own ledger.

## 7. Your first request

Tell the secretary in plain words what you want done in `<OWNER/NAME>`. It writes the Issues on GitHub and proposes a range of them: which Issues, how many at once, and a budget. The secretary records the proposal; nothing starts until you approve it, in your own shell:

```sh
makiba range approve <id>
```

It prints the range and `makibad`'s newest reading of it: each Issue, admitted or left out with the reason, in the order they would go in. It also prints the merge approval mode, then asks `Approve range <id>? [y/N]`. It also prints whether the range was proposed with `--design-first` (section 8). The mode is `human` unless `makibad` was started with `MAKIBA_MERGE_APPROVAL_MODE=acceptance`. A mode set for the project wins over that: `makiba config set merge_approval_mode human|acceptance --project <slug>`, or your answer in `makiba setup` (section 4). Under `human` you approve every merge (section 8). Under `acceptance` a pull request the gate passes without a warning lands without you.

From then on `makibad` starts a worker for each Issue as a slot frees. Each worker is told to have a second reader review its pull request, which may be missing (section 5 says what the gate does then); the pull request is pushed and landed through the gate, and the secretary tells you what landed.

`makibad` takes Issues and comments only from GitHub accounts you trust. Until you set a list, that is one account, the first that `makibad` recorded your `gh` as signed in with; the secretary tells you its number. An Issue written, edited or renamed by any other account is left out of a range with the reason `author`, and a comment by one is left out of the worker's brief, which says how many were. To take work from others too, set the whole list of numeric account ids in your own shell: `makiba config set issue_authors <id>,<id> --project <slug>`. Keep your own account in it, or the Issues the secretary files are left out. `makiba config get issue_authors --project <slug>` shows the list in force; `gh api users/<login> --jq .id` prints an account's id. A new list holds at once: `makibad` reads each range again before it starts anything from it.

A triage lane is off unless you turn it on. It is a second range beside the first, with one worker of its own, that takes only the Issues serving a clause of your goal ledger (section 6), in the ledger's order. The simplest way is the setting, in your own shell or in the screen's Settings: `makiba config set triage_lane on --project <slug>`. Setting it is your approval of the lane: `makibad` starts it with a brief head of its own, 5 tasks at a time, starts the next one when those are spent, and keeps to the merge approval mode the project had when you set it. `makiba config set triage_lane off --project <slug>` ends it; a task already running finishes. If you end the lane by hand, the setting starts no new one until you set it on again. The lane has one worker unless you set more: `makiba config set triage_lanes <n> --project <slug>` (1 up to `max_concurrent_workers`) lets it keep up to that many runs at once, each taking the next Issue in the ledger's order that no other has taken; an Issue that names another open Issue in a dependency line waits for it. An Issue with the line `Stop line: decision` is started with its design first: you are asked to approve the design, only your own answer counts, and nothing of it is pushed before your yes. At most 3 such designs are open at once in a project; the lane goes on with its other Issues meanwhile. An Issue with any other stop line is left out. A running lane takes a new number at once; runs above a lowered number finish and are not replaced. You can still propose a lane by hand, in your own shell: `makiba range propose --lane triage --project <slug> --at-once 1 --budget-tasks <n> --brief-head-file <file>`, then `makiba range approve <id>`. The secretary can write the brief head file for you; how the lane works is in [design/belt.md](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/belt.md), section 12.

## 8. What you are asked

- **Pending entries.** When the secretary or `makibad` needs your decision, it records a pending entry. The secretary tells you about it, and `makiba status` lists the entries. Answer in your own shell:

  ```sh
  makiba answer <id> yes
  makiba answer <id> no --note "<why>"
  ```

  `makiba answer` alone lists everything that waits for you, numbered, and goes through it in turn: you answer each entry yes or no with an optional note, approve a range or a merge (each still shows makiba's own confirmation first), see the link of a pull request to merge yourself, leave one for later, or quit.

- **Ranges.** Every range, as in section 7.
- **Designs.** A task stops after its design when its range was proposed with `--design-first`, or when the range's brief tells it to. It waits there for your yes to its entry. In a `--design-first` range every design comes to you, and until your yes the worker's git refuses every commit of its task, so a design document you are to read comes with the entry, not as a commit. Otherwise `makibad` approves a design by itself only when its review passed and it touches no trust boundary. A trust boundary is `.github/`, `.claude/`, `.mcp.json`, an existing test, or a path the repository lists in `.github/trust-paths`. There is one exception: when the only boundaries a design touches are edits of everyday tests (existing test files that `.github/trust-paths` does not cover, apart from some kinds `makibad` always keeps for you), and the review also says that the edits keep what those tests check and add no word you read, `makibad` approves it too. It approves at most one design of a task by itself. A repository without `.github/trust-paths` gets no approval from `makibad`, so every design comes to you.
- **Merges.** Each merge the secretary or `makibad` asks for comes to you under `human`. Under `acceptance`, only those where the gate warns come to you. Such an entry is not answered with `makiba answer <id> yes|no`, which refuses it, but with the lines below; `makiba answer` alone offers it and runs `makiba merge approve` for it:

  ```sh
  makiba merge approve <id>
  makiba merge refuse <id> --reason "<why>"
  ```

  `approve` prints the pull request, its head, the gate's reason and each warning, and asks before your key lets it land.

  `makibad` asks for a merge by itself as soon as a pull request is ready, unless somebody has already asked for its merge or you or the secretary hold it. A hold stays until it is lifted or the pull request lands. Ready means that CI passed at its newest commit, that it does not conflict with its base branch, and that nothing landed since that calls for running its checks again. `makibad` asks once for each such commit, through the same gate, and tells the secretary the gate's answer. Under `human`, a request the gate allows becomes an entry for you as above, and nothing lands until you approve it. Under `acceptance`, `makibad` merges it (or puts it in the merge queue) without asking you when the gate passes it without a warning, and makes an entry for you when the gate warns. If the gate or GitHub refuses the merge, the secretary is told and takes it from there. To have `makibad` wait before it asks, set `MAKIBA_AUTO_MERGE_AFTER_MS` (in milliseconds) in the shell whose `makiba up` starts `makibad`.
- **The goal ledger**, which is placed only on your word.

To be called when something waits for you, name a command of yours that `makibad` runs then:

```sh
makiba config set notify_command "<absolute path of your command>"
```

## 9. Stopping, starting and updating

```sh
makiba down
makiba up
```

`makiba down` records the state and ends the workers' terminals; `makiba up` brings the work back. It also ends a curator (the short-lived session that tidies the lesson notes) that runs at that moment, and a later curator takes up the notes of the cycle it cut off. `makiba down --secretary` also ends the secretary, and `--stop-base` the base. To update makiba, run `makiba upgrade` ([installing.md](installing.md), "Update"). To go on with your history on another machine, see [moving-to-another-machine.md](moving-to-another-machine.md).

When something seems wrong, run `makiba doctor`. It says, in your language, what is wrong on this machine and how to mend it, also when makibad is not running. It changes nothing. What is missing on a Mac in particular (Apple's Command Line Tools, Homebrew, a sandbox that cannot start), and that the second reader needs a token there, is said only by makiba 0.8.0 or newer.

## 10. What was tried on a Mac

This page has not yet been followed from its start to a landed change on any Mac. What was seen on one processor is not said of the other.

**Intel**, one Mac with macOS 26.7.5, single parts by hand, with scripts and with code newer than 0.7.0, not with a release where none is named:

- the sandbox of the second reader, and one review by the real reader with a token (no landing);
- what the sandbox of a worker, of the secretary and of the curator refuses there ([scripts/probes/README.md](../scripts/probes/README.md));
- `makiba up` of the release 0.8.0: refused when typed on the desktop, and started with `SSH_CONNECTION=local` before it (Issue 2737);
- the landing of a pull request in a throwaway private repository, with makiba built from 41f0fb4c, before the release 0.8.1 and not that release: `makibad` asked for the merge, the person approved it with `makiba merge approve`, `makibad` landed it by squash, the Issue closed and the task completed (Issue 2534);
- the install line of section 2 with the published 0.8.1, over an earlier build of makiba, then `makiba down --secretary` and `makiba up`: it installed 0.8.1 and herdr-core 0.1.22, and the running tasks were suspended and resumed.

There the GitHub CLI cannot check GitHub's certificate inside the sandbox of an agent (`x509: OSStatus -26276`), while makibad, which runs outside it, can. So the secretary reads and writes Issues and pull requests, reruns failed jobs and reads the log of a CI job through makibad. On Apple silicon this was not tried.

**Apple silicon**, only GitHub's virtual `macos-15` runner, never a real Mac. makiba's CI job there installs the base for `macos-aarch64` with its installer and runs makiba's tests on it; the tests that cannot pass there yet are in [macos-left-out.txt](macos-left-out.txt). The release workflow builds the `macos-aarch64` archive on the same kind of runner and starts the program once before it is packed. That shows nothing of an install by this page, of a signed-in agent or of a review.

**Untried on Apple silicon:**

- the install in a native shell, and in a shell under Rosetta (there `uname -m` says `x86_64`, so the installer takes the Intel programs);
- Homebrew at its prefix there, `/opt/homebrew`;
- the release archive `macos-aarch64`, downloaded and started;
- the base for `macos-aarch64` on a real Mac;
- the second reader in its sandbox;
- a signed-in agent in its sandbox;
- a task from request to landing;
- the screen in herdr-app.

**Untried on both:** a first install on a Mac that never held makiba, `makiba up` on the desktop with a release of 0.8.1 or newer, `makiba down` and `makiba up` as section 9 gives them, and the screen.
