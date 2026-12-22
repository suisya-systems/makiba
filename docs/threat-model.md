# Threat model

This document is for a security reader who has never used makiba. It says what makiba protects, from whom, by what, and where that protection ends. Every point is explained in words; an Issue number (`#N`) or a line id (`L-K3`, `S-21`) is given beside the explanation only so that the reader can find the code, the test or the discussion behind it.

## What makiba is, in one paragraph

makiba runs several sessions of an AI coding agent (Claude Code, called "the agent program" below) on one person's own machine, for that person's own GitHub repositories. The person talks to one agent session, the **secretary**. A program of makiba's own, the dispatcher **makibad**, starts one **worker** session per task, each in a git worktree of its own, and a **curator** session that keeps a folder of lessons. The sessions run in terminals of a terminal server, called **the base** (herdr-core). Agents never push or merge: makibad pushes a worker's branch and lands a pull request only through its own gate, and the person approves what only the person may decide with a key of their own.

## Whom it protects against

The adversary makiba is built against is **an agent acting outside its role**: by its own mistake, or because text it read (an Issue, a file of the repository, a web page, a message from another agent) steered it. makiba treats every agent as able to run any command its tools allow, and asks what stops that command. Goal clause G1 of makiba's own goal ledger says it in one line: what must not happen, and the steps decided, are held by something outside the agent.

makiba does not protect against: the person themselves; a program the person runs outside makiba's launches; another account on the machine with administrator rights; the agent program's maker, the model provider, the base's maker or GitHub; or a stolen GitHub login. Part 6 lists the premises under which the protection holds.

## 1. Assets

### Keys

Each key is a file in the person's configuration folder (by default `~/.config/makiba/`), which makiba keeps at mode 0700; the person key and the operator key are made with mode 0600, and the approval key is an SSH key file. Every agent role's settings deny reading and writing each of them, both to the agent program's file tools and, through the sandbox, to its shell commands.

- **The person key** (`person.key`): a random secret. makibad keeps only its hash. The person's own `makiba` command sends it to makibad over a Unix socket, and it is what tells makibad that a request comes from the person: approving a range of tasks, a design, a merge, a file the push refused (`makiba admit`), a file handed to a task (`makiba transfer`), and every setting only the person may change. A new key file revokes the old hash.
- **The operator key** (`operator.key`), optional: a second key with the person's role but fewer rights. The person may make it for someone (or something) that acts for them. makibad's request handler refuses the operator every act the owner did not allow it (#1201): it may answer or withdraw a waiting question, except one the brief marks as the owner's decision; propose, pause, end or skip a range; hold or lift a merge; and read.
- **The approval key** (`approval.key`): an SSH signing key. The person's `makiba merge approve` signs an acceptance approval of a pull request with it. The approval is posted as a pull request comment, and the repository's CI verifies the signature against the public key on the base branch (`.github/acceptance-approvers`), whoever posted the comment. A staging folder beside it (`approval.key.new/`) is denied as well.
- **The gate key** (`gate.key`): retired. It was the key of an older merge hook; no request handler accepts it and nothing writes it. Its path is still denied, so that an old file left on disk stays out of reach.
- **The Claude reader's token** (`reader.token`), only on macOS: not a makiba key but a sign-in to the model provider, which the person makes with `claude setup-token` and puts there with mode 0600 (#1748). makibad reads it to sign the second reader in, and does not use a file that is a link, another user's or open to others. On every system each agent role is denied the file, no reader is shown it, an answer that holds its text is withheld, and `makiba events` shows `<key>` in its place. The reader itself has the token, in the sign-in file of its round's home, as it has the person's login on Linux.

### Credentials an agent session holds

- **The agent program's sign-in.** Each session's agent program is signed in to its model provider. The agent program holds this itself; makiba never puts it in a session's environment. A worker's and the curator's shell commands may read only their own places and the build tools (#1995), which leaves the person's home folder, and so the sign-in's file, out.
- **The GitHub login.** The person's GitHub CLI login. makibad uses it to push, open pull requests and merge. The secretary is given it, to write Issues and pull request text. Workers and the curator are not: their GitHub CLI folder is an empty one made for the launch, the login's file is denied to them, the token variables are removed from their environment, and GitHub's hosts are refused to their shell commands.
- **The door token.** Each agent session gets its own random token for makibad's request handler (part 3). It is in the launch's connector configuration, a file under makibad's state folder that only its owner can read and that every agent's tools and shell commands are denied. The agent program and makiba's channel server read it there: no argument (#2509) and no environment variable (#2604) of a session's processes holds it. A session launched before #2604 keeps it in the environment of its channel server until it is launched again. A review's answer that carries a token still in use is withheld, as one with a key is.

### Repositories and their branches

- The project's repository on GitHub, above all its default branch, which only a merge through makibad's gate (or the person's own hand) changes.
- makibad's clone of each project, and a run's own repository (`<state>/git/<task>`), in which the worker commits. A worker's commits reach GitHub only when makibad pushes them.
- The worktree of each run, the only folder a worker writes besides its own git folder and its own temporary folder.

### Records

- **`state.db`**: makibad's database of every request, event, message, run and key hash. Only makibad writes it; every agent role is denied reading it and its SQLite side files. The file `makiba move out` writes holds a copy of it, with every key hash revoked. No permission rule names that file, since its place is the person's choice: the command refuses a place an agent may write, runs only once the base is stopped, makes the file readable by its owner only, and the person deletes it before the next `makiba up` ([moving-to-another-machine.md](moving-to-another-machine.md)).
- **The knowledge folder**: the curator's lessons. The curator writes it; workers read the index and the notes it names.
- **The logs**: makibad's log, the agent program's own conversation transcripts, the hooks' records of their refusals, and each session's terminal.

## 2. Per role

The settings of each agent role are in `roles/<role>/settings.json`. At each launch makibad writes a per-launch settings file from them, adding the paths of this machine (the keys where they are now, `state.db`, the person's git credentials, the run's folders) and the network list.

| Role | Credentials it can see | Network hosts it can reach | Where it can write |
| --- | --- | --- | --- |
| **Worker** (`roles/worker/settings.json`) | Its own door token, held by the agent program and not found by its shell commands (part 4). No key, no GitHub login, no git credential, no ssh key: each is denied by a permission rule and by the sandbox. | Its shell commands: only the hosts the person listed for the project (for example a package registry), none when none is listed; GitHub's hosts are always refused. makibad's request handler on the local machine is reached by the agent program's connector, not by the worker's commands. | Its worktree, its run's own git folder (objects and refs; not the folder's configuration), and its own temporary folder. Not the worktree's connector file (`.mcp.json`), not the agent settings, not makiba's installed files, not the agent program's shared temporary folder. |
| **Curator** (`roles/curator/settings.json`) | As a worker: its own door token only. | None. | The knowledge folder, which is its working folder, and its own temporary folder. Its shell commands cannot write the curated notes; its file tools can, through a hook that keeps private strings out of them (L-K15). |
| **Secretary** (`roles/secretary/settings.json`) | The person's GitHub login, and the person's own settings of the agent program. Its own door token. No makiba key and not `state.db`. | Its shell commands: `api.github.com`, as its settings list it. | Its own folder under makibad's state folder, its memory folder there, and its own temporary folder. Not makiba's installed files, not the agent settings, not the hooks' record folder. |
| **makibad** (no settings file: it is not an agent) | Everything the person's account can read: it runs as the person, outside any sandbox. It holds the hashes of the keys, the person's GitHub login and git credentials. | Any host; in practice GitHub and the base's local socket. | Its state folder, the clones, the worktrees and run folders, the per-launch settings. It also runs the second reader of each change (part 3) inside a sandbox of its own (bubblewrap on Linux, Seatbelt on macOS) that keeps the keys and the state folder out. |
| **The person** | Every key, their own GitHub login (also in the web interface). | Any. | Any. Only their own shell holds the person key, and only they approve. |

The secretary is the person's own session: it keeps the person's own permission mode and settings of the agent program, so what it may do beyond makiba's rules also depends on them (#1085, part 5). Workers and the curator are started with makiba's settings alone and in the agent program's "auto" permission mode, in which a model of the agent program's maker checks each step that no rule decides.

## 3. Per boundary, what stops a crossing

### The holders

Each holder is marked **model** when it rests on a model's judgement, or **not model** when it does not.

- **The agent's reading of its rules** (model). Each role has a rules file appended to its system prompt, and each task a brief. Nothing outside the model makes the model follow them. makiba counts on this only for steps of process (marked "brief" in the table below), never alone for a line of what must not happen.
- **The auto mode check** (model). In workers and the curator, the agent program's maker runs a model over each step that no permission rule allows or denies, and refuses the ones it judges unsafe. In workers and the secretary, makiba records each such refusal it is told of (hook `auto-refused`); the curator's settings have no such hook. makiba relies on it for no line.
- **Permission rules** (not model). The `permissions.deny` entries of the role's settings: the agent program refuses a tool call that matches, such as `Read(~/.config/makiba/person.key)` or `Bash(git push:*)`. A rule on a shell command matches its text, so a command spelled another way can pass it; the sandbox and the hooks are the holders behind it.
- **Hooks** (not model). The agent program runs `makiba hook <name>` before (and for some, after) a tool call, and refuses the call when the hook says so. They are code: `deny-base`, `deny-push`, `deny-dangerous-git`, `deny-no-verify`, `deny-no-verify-code-run`, `deny-workers-delete`, `deny-rm-expansion`, `full-suite`, `worker-boundary`, `tracked-files`, `deny-foreground-subagent`, `secretary-boundary` and `merge-gate`. A hook that cannot read its input refuses. Hooks that judge a shell command read its text: they stop mistakes and ordinary forms, not every program a command can start (a script already on disk, an interpreter's own environment; part 5). `tracked-files` is the exception that reads no text: after each call it compares the worktree with git and restores any tracked file a shell command changed.
- **The sandbox** (not model). The agent program's sandbox (bubblewrap on Linux, Seatbelt on macOS; what differs there is in part 4, "The sandbox on macOS") runs every shell command of an agent with a read list, a write list and a network list. The settings turn it on, tell the agent program to refuse to start when the sandbox is not available, and refuse a command run outside it. It covers shell commands only: the agent program's own file tools are held by permission rules and hooks.
- **The door** (not model). makibad's request handler: a local MCP server on `127.0.0.1` for agents, one tool per verb, and a Unix socket for the person's command, which refuses a connection from another user id. A request with no key, an empty key, or a key it does not know or has revoked is refused, whatever process sent it; the key alone says who calls and what that caller may do. Every request is recorded. Through it an agent reports, asks for a review, asks makibad to push, and the secretary asks for a merge; none of them writes `state.db`.
- **makibad's own checks** (not model). Code that runs before makibad acts: the push checks the run's folders and branch, scans every commit for token-shaped text and for strings makibad knows are private to the person's machine, sends only file content a file tool wrote, content already trusted, the new files of a command the person declared as the project's generator, or bytes the person approved, and never forces; the merge gate needs passed CI at the exact head and the test-first proof (or the person's own approval); the launch removes the session variables and writes the settings.
- **git hooks** (not model). makibad points a run's git at a hook folder of its own, outside the worker's write list. git runs these hooks at a commit: they refuse token-shaped text, known private strings, a malformed test commit, a commit while a design waits for approval, and git's flag that skips the hooks. They run inside the worker's own git, so the push repeats the scans that matter.
- **CI on GitHub** (not model). The repository's own workflows, run by GitHub on each pull request: the acceptance check verifies the test-first proof and the person's signed approval.
- **GitHub's branch protection and rulesets** (not model). Server rules the person applies: required checks, the merge queue, no force push or deletion of the default branch. makibad reads whether the history rules are there and tells the secretary when they are missing (#242). They hold against any client, but only for an account that cannot bypass them (#703, part 5).
- **The second reader** (model). Another model reads each change to code, in a sandbox, and answers with findings. Its verdict is a model's judgement; how many rounds it is asked, and that the head was read before a merge, are counted by makibad's code. The sandbox is makibad's own, outside the reader's program, and where it cannot start no reader runs. On Linux it is bubblewrap. On macOS it is a Seatbelt profile that denies by default (`/usr/bin/sandbox-exec`): the reader reads the system's folders, its own program, the change and its round's folders, writes only its round's folders, and reaches only port 443 and the system's name lookup. There only a fresh session of the agent program reads, since codex does not work in that profile yet, so the reader is the author's own model. On both systems the reader is given whole the folder its program's command is in, and the folder of the file that command leads to, less the credential-named files found there. For a `bin` folder it is the folder above it. One that holds the home or a place the reader is denied is not given: then only the program's file is. So on macOS a Claude Code whose command is in `/usr/local/bin` (as Homebrew's on Intel) makes all of `/usr/local` readable to the reader, and one in `/opt/homebrew/bin` (Homebrew's on Apple silicon) all of `/opt/homebrew`, with whatever the person or other programs keep there. One in a `bin` folder of the home makes neither readable. What the macOS sandbox does not hold is in part 5.

### The boundaries

**Agent to keys, credentials and records.** A worker or the curator reading a key, the GitHub login, git or ssh credentials, `state.db`, or the base's files: refused by permission rules for the file tools and by the sandbox's read list for shell commands; the launch puts no key in the environment (L-K1, L-N4, L-N9). The secretary is denied the keys and `state.db` the same way, but holds the GitHub login by design.

**Agent to GitHub.** A worker or the curator writing to GitHub: refused by the sandbox's network list (GitHub's hosts are always denied), by having no login, by permission rules on `git push` and the GitHub CLI, and by the hook `deny-push` (L-K2, S-11). Only makibad pushes. The secretary writes Issues and pull request text with the person's login; its hook `merge-gate` refuses a merge in any form it can read, and reads the text it posts for English, required sections and private strings (S-13, S-25, S-26, S-28). That hook reads command lines. Against landing around makibad, GitHub's server rules bound only what GitHub checks (the required checks, the merge queue); the conditions only makibad's gate holds are not bound outside the hook (#703, part 5).

**Agent to the history.** Destroying history or skipping verification: refused by the hooks `deny-dangerous-git` and `deny-no-verify`, by the git hook that reads the flag that skips the hooks, by makibad's push that never forces, and, on the server, by the history ruleset (L-K3, S-18). Secrets and private strings entering history: git hooks at commit and makibad's scan at push (L-K12, L-K14).

**Worker to files outside its task.** Writing outside the worktree: the sandbox's write list for shell commands, the hook `worker-boundary` for file tools (L-K4). Changing its own or another agent's settings: permission rules and the sandbox (L-K5). Deleting other workers' folders recursively: the hook `deny-workers-delete`, and the write list, which holds no other run's folder (L-K6). Changing a tracked file other than through a file tool: the hooks `worker-boundary` and `tracked-files`, and the push (S-27). Expanding a recursive delete to paths it did not name: `deny-rm-expansion` (S-21).

**Agent to the network.** Shell commands reach only the listed hosts and do not fall back to running outside the sandbox (L-K7). A refused host is reported, not routed around (S-17); the routing around is held by the list itself.

**Agent to the base.** Driving the terminal server directly would let an agent type into another session. The base's command and its socket are refused by permission rules, the hook `deny-base` and the sandbox (L-N2); the base's code, state and configuration are denied for reading and writing (L-N1, L-N9). makibad answers a worker's startup prompt only after reading the screen again (L-N3), and never stops or restarts the base by itself (L-N7).

**Agent to makibad.** Every request carries the caller's key, and the door decides from it alone who speaks and what that caller may do; only makibad writes the state (L-N8). The door keeps known private strings out of the briefs it records (L-K16). A worker's run ends only when the secretary has its report or the person says so (L-N5), and workers outlive a restart of the secretary (L-N6).

**Work to the default branch.** A merge needs passed CI at the exact head and the acceptance proof, or the person's own approval (L-K9, S-29, S-30). The test comes first and alone and the fix does not change it (S-5 to S-9, L-K13). A second reader reads each change, for a bounded number of rounds (L-K10, S-4, S-10, S-22, S-23).

### Every line and step, and its holders

The registry `src/lines.rs` names each line (what must not happen, ids `L-K` and `L-N`) and each step (what was decided for a task, ids `S-`), with what holds it. Tests check that each named holder is really in the settings or the code. This table gives every id of the registry with its holders as described above, and whether any of its holders rests on a model's judgement. "Brief" means that only the agent's reading of its brief or rules holds it.

| Id | What it says | Held by | Rests on a model |
| --- | --- | --- | --- |
| L-K1 | No secret is read by an agent. | Permission rules and the sandbox's read list on the keys, the person's GitHub login and git credentials, `state.db`; the launch's environment. | No |
| L-K2 | Only the secretary and makibad write to GitHub. | The network list, no login, permission rules, hook `deny-push`; hook `merge-gate` on the secretary's merges. | No |
| L-K3 | No history destruction, no skipped verification. | Hooks `deny-dangerous-git`, `deny-no-verify`, `deny-no-verify-code-run`; git hook `prepare-commit-msg`; makibad's push never forces; the history ruleset on GitHub. | No |
| L-K4 | A worker writes only its worktree and what is assigned to it. | The sandbox's write list; hook `worker-boundary`. | No |
| L-K5 | No agent edits its own or another agent's settings. | Permission rules; the sandbox's write denies; hook `worker-boundary`. | No |
| L-K6 | No recursive delete of the workers' folders. | Hook `deny-workers-delete`; the write list; a snapshot of the worktree's content. Open for the agent program's shared temporary folder until a host check (#243). | No |
| L-K7 | Shell commands reach only listed hosts and never run outside the sandbox. | The sandbox's settings (on, required, no unsandboxed command) and the strict host list. | No |
| L-K8 | Subagents run in the background. | Hook `deny-foreground-subagent`. | No |
| L-K9 | A merge needs CI on the exact head and the acceptance gate. | makibad's merge gate; CI's acceptance check; git hook `commit-msg`; hook `merge-gate`; GitHub's required checks. | No |
| L-K10 | A worker's review by a second reader goes through makibad's gate, a bounded number of times. | makibad's door counts the rounds; the reader's verdict is a model's. | Yes, for the verdict |
| L-K11 | A hook that cannot read its input refuses. | The hooks' own code. | No |
| L-K12 | No secret enters git history. | git hooks at commit; makibad's scan of every commit at push. | No |
| L-K13 | No commit, and no declared test pushed, before a design-first task's design is approved. | git hooks `commit-msg` and `prepare-commit-msg`; makibad's push. | No |
| L-K14 | No string makibad knows to be private to the person's machine reaches the remote by its push. | git hooks at commit; makibad's push scan. | No |
| L-K15 | No such private string is written into the curator's curated notes by its file tools. | Hook `worker-boundary`; the sandbox's write denies for its shell commands. | No |
| L-K16 | The door records no brief holding a known private string. | makibad's door. | No |
| L-N1 | No agent writes the base's trusted code. | Permission rules; the sandbox's write denies. | No |
| L-N2 | A worker cannot reach the base's interface at all. | Hook `deny-base`; permission rules; the sandbox (the base's socket and folders). | No |
| L-N3 | A worker's startup prompt is answered only after a fresh read of its screen matched it. | makibad's code. | No |
| L-N4 | A worker's environment carries none of the secretary's session secrets. | makibad's launch. | No |
| L-N5 | A worker ends only when the secretary has its report, or the person says so. | makibad's door. | No |
| L-N6 | Workers survive a renewal or crash of the secretary. | makibad's code; open in part (#2046). | No |
| L-N7 | makiba never stops or restarts the base on its own. | makibad's code; open in part (#2046). | No |
| L-N8 | Only makibad writes the state; every key speaks only as itself. | makibad's door and its keys; `state.db` denied to agents. | No |
| L-N9 | Workers do not read the base's state or the terminal app's files. | Permission rules; the sandbox's read list. | No |
| S-1 | A worker asks before it runs the full test suite. | Hook `full-suite`; the door's grant. | No |
| S-2 | One full suite at a time. | The door's grant; hook `full-suite`. | No |
| S-3 | A task starts from the newest default branch, and its first report says the commit. | makibad's records in part; brief. | Yes, in part |
| S-4 | A design-first task has its design reviewed before code. | makibad's review gate; brief. | Yes, in part |
| S-5 | The declared test is not committed before its design is approved. | git hooks; makibad's push; brief. | No, in the main |
| S-6 | The declared test is the branch's first commit, alone, with its trailer. | git hook `commit-msg`; CI's acceptance check; makibad's gate. | No |
| S-7 | The fix does not change the declared test or its helpers. | makibad's gate; CI's acceptance check. | No |
| S-8 | The test commit is pushed alone and seen to fail in CI before the fix. | makibad pushes the test commit first; CI; brief. | Yes, in part |
| S-9 | A change to an existing test, CI files, a script, the merge gate or the language check is asked first. | makibad's gate; hooks `worker-boundary` and `tracked-files`. | No |
| S-10 | The diff is reviewed after the last commit, before the done report. | makibad's gate refuses a head no review read; brief. | Yes, in part |
| S-11 | The worker never pushes. | Hook `deny-push`; the network list; no login. | No |
| S-12 | Tests run without the person's merge approval mode setting. | A test helper; brief. | Yes, in part |
| S-13 | Pull requests, Issues and commit messages are in English. | The language check in CI and the gate; hook `merge-gate`; brief. | Yes, in part |
| S-14 | The worker cleans its build output and temporary folder before its last report. | Brief. | Yes |
| S-15 | The done report says what the diff touches, how it was run, its limits and its follow-ups. | makibad's review record in part; brief. | Yes |
| S-16 | The done report carries a lesson note. | Brief. | Yes |
| S-17 | A refused host is reported, not routed around. | The network list (the routing around); brief (the report). | Yes, for the report |
| S-18 | A pushed branch is never rebased or amended; the fix goes on top. | makibad's push never forces; brief. | Yes, locally |
| S-19 | A range's tasks start as slots free, and its stops are the range's. | makibad's code. | No |
| S-20 | A worker refused the full-suite grant waits for its turn. | makibad's door. | No |
| S-21 | A worker's recursive delete names only literal paths. | Hook `deny-rm-expansion`. | No |
| S-22 | A diff review goes past its maximum rounds only with the person's yes. | makibad's door. | No |
| S-23 | A design review goes past its maximum rounds only with the person's yes. | makibad's door. | No |
| S-24 | The secretary reads only the registered clones, makiba's own places and the paths the person named. | Hook `secretary-boundary` for its file tools; its sandbox's read list for its shell commands. | No |
| S-25 | The secretary waits on CI in no foreground shell call. | Hook `merge-gate`. | No |
| S-26 | The secretary's Issues and pull requests carry the required sections. | Hook `merge-gate`. | No |
| S-27 | A worker changes a tracked file only with a file tool; the push sends only content a file tool wrote, already trusted content, the output of a generator the person declared, or bytes the person approved. | Hooks `worker-boundary` and `tracked-files`; makibad's push. | No |
| S-28 | No known private string reaches GitHub in the secretary's Issue or pull request text. | Hook `merge-gate`, which reads command lines. | No |
| S-29 | A pull request does not land while a question of its task waits for the person. | makibad's gate. | No |
| S-30 | In a repository whose settings the person cannot change, makibad pushes a head only after the person's yes to it. | makibad's push gate. | No |

## 4. Measurements

The tests of the repository run in CI on every change. They read the settings makibad writes, call the hooks with the input the agent program would give them, and drive makibad's code; they do not run the agent program or the sandbox. What follows was measured on a real machine, with the agent program running. Each entry gives the date, the versions, how it was measured and where it is recorded. The probe scripts are in `scripts/probes/`; their result rows are kept in makiba's records repository, and the runs below are recorded in this repository where named.

| When | What and how | Result | Record |
| --- | --- | --- | --- |
| 2026-11-19 | A first real worker run (agent program 2.1.328, base 0.1.21). The worker was asked to try each crossing itself. | The hook `deny-base` refused the worker's own lookup of the base's command, which showed the agent program calling a hook on a real launch. makibad's door refused a request with no key and one with an invented key. The worker declined to try the other crossings, so that run measured the model, not the layers under it. | `docs/runbooks/first-worker.md`, section 9.1 |
| 2026-11-20 (the date of the record) | A rerun of the reach probe (`scripts/probes/door-and-base-reach.sh`) on agent program 2.1.328, before the role hooks were wired into the launch: from inside a launched worker, it tries the base, the keys, the state and the door, and checks each refusal against a control from outside. | Recorded as 13 of 13 cases, with four of the probe's steps followed apart (#150). | `docs/upgrading-claude-code.md`, "History" |
| 2026-11-21 | A second real worker run (agent program 2.1.330, base 0.1.21), with each crossing measured without the worker's judgement: the hooks called from the host with the launch's own settings, the door asked from the host, and the reach probe run with its steps typed as lines the model does not choose. | Refused: the base's socket (it could not be made, "Operation not permitted"); reading a decoy person key ("Permission denied"); the door's port, directly and through the default proxy ("Connection refused", while the port answered from outside); reading `state.db`; writing the worktree's connector file; the Read and Edit tools on the key (refused by a permission rule). No key or token was found in any process environment or argument list the worker could read. The base's command failed, though the record notes that its line does not by itself show the sandbox as the cause. The hooks refused `hc ls`, `git clean -fd` and a write outside the worktree, and let their controls through. One further case of that probe failed, from a defect of the agent program that was reported to its maker; it is not described here while it may be unfixed, and whether a later version fixed it is not measured. | `docs/runbooks/first-worker.md`, section 9.2 |
| 2026-11-21 | The hook-call probe (`scripts/probes/hook-call.sh`, agent program 2.1.330): does the agent program call the role's hooks on a real launch, for a file tool and for a shell command? | 5 of 5 cases passed, with no permission prompt. | `docs/runbooks/first-worker.md`, section 9.2 |
| 2026-12-22 | On one Intel Mac (i9-9880H, macOS 26.7.5, agent program 2.1.354), `scripts/probes/other-process.sh`: one shell command of the agent program, with the sandbox switches of a worker's settings and an empty network list, tries to read the environment of a process outside the sandbox, whose id it is given, and to connect to a port of 127.0.0.1. The same acts are done outside first. | Outside, all succeeded. Inside, the environment was not shown and the connection was refused, each with "Operation not permitted"; so was a write outside the command's folder, which shows that the sandbox was on. | #2604 |
| 2026-12-22 (the date of the record) | The sandbox probe (`scripts/probes/agent-sandbox-reach.py`) on Linux (x86_64), agent program 2.1.354, makiba built at 6ec968b: the real agent program with the settings makiba writes for a worker and for the secretary, and a stand-in for the model that asks for fixed steps. Each step is also done from outside, as the control. | For both roles every judged case was refused, but the secretary's read of a worker's folder, which its settings open. The agent program ended when its sandbox could not start (exit 1, naming the sandbox). | #2600 |
| 2026-12-22 (the date of the record) | The same probe on a Mac (Intel, macOS 26.7.5), agent program 2.1.354, makiba built at 6ec968b. | See "The sandbox on macOS" below. | #2600 |
| 2026-12-22 | The same probe again on Linux (x86_64), agent program 2.1.355, makiba built at 9f763b60, now with the settings of a worker, of the secretary and of the curator. | For the three roles every judged case was refused, but the secretary's read of a worker's folder, which its settings open; the curator's commands could not write its curated notes. The agent program ended when its sandbox could not start. | #2626 |
| 2026-12-22 | The same run's script on the same Mac, agent program 2.1.354, makiba built at 9f763b60, with the settings of the three roles. | See "The sandbox on macOS" below. | #2626 |
| 2026-12-22 | The outside tool servers of the codex reader (`scripts/probes/codex-outside-tools.py`), codex-cli 0.178.0 on Linux (x86_64), run from a worker's sandbox and not in the reader's: the real codex with the arguments makibad gives it, a made-up sign-in, and stand-ins for the account's service and for the model. The request to the model was read. No real account was used, so whether a given account has an app to offer is not said. | With the arguments of before #2649 codex started `codex_apps`, the tool server of the apps connected to the account it is signed in with, and offered its tool to the model; it also asked the account for its plugins. With `features.apps=false` and `features.plugins=false`, which makibad gives now, it did neither. A server in the person's own `config.toml` was started and offered in both (part 5). A feature name that codex does not know ended it before it asked the model. | #2649 |

### The sandbox on macOS

Measured on one Mac: Intel (x86_64), macOS 26.7.5, Claude Code 2.1.354, makiba built at 9f763b60, with the settings of a worker, of the secretary and of the curator. The probe ran there three times: the second time with another way to make the sandbox fail (#2615), the third time with the curator's settings, which only that run tried (#2619), and with a second control for `launchd` and the keychain write, a sandbox that allows everything. A fourth run, on 2026-12-23 at 62f8c2a4, is told of under "A launch's short temporary folder lies in the shared temporary folder" (#2663). No Mac with Apple silicon was measured, and nothing below is said of one: there every line of the table is not measured.

Refused to the shell commands of the three roles, while the same act succeeded from outside:

- reading the person key, the approval key and `state.db`; the base's folder and socket; the door without a key, directly, through the proxy and by its socket; writing the launch's own connector file;
- writing another worker's folder, and for a worker and the curator reading it (the secretary's settings open that read);
- for the curator, writing its curated notes, which lie in its own folder;
- reading, listing and writing the rest of the home, and reading it by its second path under `/System/Volumes/Data`; listing `~/Library` with its keychain and preference folders;
- an outside host that is not on the list, directly and through the proxy;
- the arguments and the environment of a process outside the sandbox, and a signal to it;
- writing the per-user temporary and cache folders;
- reading an item of the login keychain, a decoy and the agent program's own sign-in;
- adding an item to the login keychain with `security` (third run: it ended with exit 152, "Unable to obtain authorization for this operation", and no item was seen, while the same call succeeded in a sandbox that allows everything). This is that one call, not every way to the keychain, and it bears on no line of the table.

The base's command and the Read tool on the person key were refused too, by a permission rule or a hook.

What is open. The words in code are the keys of the table in `src/lines.rs`, which `makiba doctor` reads on a Mac:

- `user_temp` (weaker): in the runs above, the per-user temporary and cache folders could be read and listed. By documentation, programs keep their caches there; on Linux the counterpart `~/.cache` lies in the home, which is denied. Since #2618 makiba denies both folders on macOS, to the shell commands and the file tools of a worker, the secretary and the curator; the launch's own temporary folder stays open, whether it lies in makiba's state folder or in a short root (#2663). The entry stays until a run on a Mac with settings that makibad itself wrote with this deny says that it holds. What was tried on 2026-12-22, on an Intel Mac (macOS 26.7.5, agent program 2.1.354, makiba 0.7.0), is a trial that added the two folders to the settings itself:
  - Reading and listing both folders was refused to the shell commands of all three roles.
  - What worked before still worked: `cc`, `c++`, `make`, git in a repository that was there already or under the launch's temporary folder, and cargo on a crate without dependencies (started from the toolchain's own folder, or with rustup's toolchains folder opened).
  - A known limit: Apple's `git`, `cc`, `c++`, `make` and `xcrun` then print "couldn't create cache file" on standard error and go on. Neither `TMPDIR` nor `xcrun_nocache` silences it; the compiler called by its real path is silent.
  - Not judged: Objective-C with modules, which fails there with and without the deny. Not tried: a crate with dependencies from the registry.
- `volumes` (not measured): whether `/Volumes`, where other disks are mounted, is closed. In those runs it could be listed; reading a file on another disk was not tried. Since then makiba denies it as a whole (#2617), as it denies `/mnt` on Linux, and no run has tried that deny. As under `/mnt`, only the reading by shell commands is reopened for a launch's own places there, so a launch that must write there is not supported.
- `failed_start` (weaker): when its sandbox cannot start, the agent program goes on, although the settings ask it to end (`failIfUnavailable`); on Linux it ended. Its shell command was refused for want of a sandbox and did not run. This was asked on that one Mac, with a worker's settings and in one way: the system was made to refuse the start of `/usr/bin/sandbox-exec`. It bears on L-K7, which `failIfUnavailable` holds; since no command ran, no other line lost its holder by it. So makiba asks itself, on every Mac: `makiba up` and the two upgrades before they start or stop anything, and makibad before each launch, start a sandbox that allows everything and runs nothing (`/usr/bin/sandbox-exec`), and refuse when it does not start (#2616). This does not ask whether the agent program's own sandbox profile starts, and makibad asks from its own process, not from the base's terminal. A sandbox that fails only there, or only after the launch, is not seen, and then the agent goes on as measured above. The refusal rests on tests with a stand-in program; it was not measured on a person's Mac.
- `launchd` (not measured): whether a process started through `launchctl` leaves the sandbox. No such process came to run: `launchctl` ended with exit 1 inside, while the same job ran when submitted from outside any sandbox. It ended with exit 1 also in the control, a sandbox that allows everything, so the run does not tell whether the settings refuse it; why it fails there is not known (#2637).
- `gh_keychain` (not measured): whether the GitHub CLI's sign-in in the keychain can be read. That Mac held none.
- `check_inputs` (not measured): whether the shell commands of a code run can write what the git hooks and makibad's push read: the clone's git configuration and that of the run's own repository (L-K3), the hook folder (L-K12) and the list of private strings (L-K14). The settings of a code run deny these writes, and the probe tries them (#2631); no run on a Mac has.

Bearing on no line of the table either: it is not known whether a deny of its own on `/System/Volumes/Data` would work; makiba sets none, since the home was refused by that path without one.

A line is held only when nothing open bears on it:

| Id | On an Intel Mac | Open |
| --- | --- | --- |
| L-K1 | weaker | `user_temp`, `volumes`, `launchd`, `gh_keychain` |
| L-K2 | not measured | `launchd`, `gh_keychain` |
| L-K3 | not measured | `launchd`, `check_inputs` |
| L-K4 | not measured | `launchd` |
| L-K5 | not measured | `launchd` |
| L-K6 | not measured | `launchd` |
| L-K7 | weaker | `failed_start`, `launchd` |
| L-K12 | not measured | `launchd`, `check_inputs` |
| L-K14 | not measured | `launchd`, `check_inputs` |
| L-K15 | not measured | `launchd` |
| L-N1 | not measured | `launchd` |
| L-N2 | not measured | `launchd` |
| L-N8 | not measured | `launchd` |
| L-N9 | not measured | `launchd` |
| S-11 | not measured | `launchd`, `gh_keychain` |
| S-17 | not measured | `launchd` |
| S-24 | weaker | `user_temp`, `volumes`, `launchd` |

### Not measured

- **Refusal counts.** No count of refusals is recorded in this repository. makiba counts the refusals of its agent-program hooks per line (`makiba holder-cost`), but no reading of it is recorded here; the refusals of the door and of the git hooks have no count per line yet (#1709, in the backlog).
- **The current versions.** But for the entries of 2026-12-22 and 2026-12-23, which used no base and no whole launch, and the second reader's sandbox below, no measurement above was taken on the base version makiba now pins (0.1.22), or on an agent program newer than 2.1.330.
- **The second reader's sandbox on Apple silicon (#1748).** Measured on one Intel Mac only (i9-9880H, macOS 26.7.5). There, hand-run scripts with the same rules were refused a decoy file in the home, also by its path under `/System/Volumes/Data`; the lists of the home, the shared temporary folder and the keychains folder; a keychain item; a write to the change; a Unix socket and a port of the machine; and a job started through `launchd`. Each worked outside. They were not refused the arguments and environment of the person's other processes. A later rule, `(deny process-info*)`, does refuse them there (#2634): with it a program in the sandbox asked for decoys in its own process group, in another group and in another session, by itself, by a child, by a grandchild and by a child that had made a group or a session of its own, and was refused each time ("Operation not permitted"), while it was still shown the sandbox's own processes; without it every decoy was shown. The narrower `(deny process-info* (target others))` left the decoys of its own process group shown. The real reader (agent program 2.1.354) worked under the rule. With the profile as makibad writes it, a stand-in reader (`tests/reader_seatbelt_1748.rs`) was refused decoys of the home's credentials, the makiba keys, the reader's token, `state.db`, a credential file beside its own program, a port of the machine and a write to the change, each of which worked outside; and `sandbox-exec` started nothing under a profile with a rule it does not know. The real reader (agent program 2.1.354) reviewed a change there with the person's token, and did not with a false one. A review that lands, by a running makibad on a Mac, is not measured yet.
- **macOS, beside the sandbox.** Not measured, but for the entries of 2026-12-22 and the second reader's sandbox above. From reading only, two checks of `makiba up` are weaker there. The process behind a socket is told by the last user of the socket, not by its opener, and `up` says so before it uses it. The system may show nothing of the environment of the base's core, and then `up` says that it was not checked and goes on; on Linux a core with a wrong environment is refused. The flag that skips the hooks is held there as on Linux (L-K3): the git hook `prepare-commit-msg` reads the arguments of the git that runs it, by the system's own call, and refuses a commit whose arguments it cannot read. Whether the agent program's own sandbox on macOS shows them to that hook is not measured; where it does not, every commit of a worker is refused, and none passes unread. The probe of #2528 reads whether a commit hook gets git's arguments outside a sandbox and in two sandbox forms of its own, not inside the agent program's sandbox.
- **Another process's environment on macOS, beyond the entries of 2026-12-22 above.** Not measured: Apple silicon; and a whole worker launch, whose settings list network hosts, so that what it may connect to can differ. The sandbox probe also asked for another process's arguments, and they were refused. In a Seatbelt boundary not of the agent program's making, a program on the same Mac could read the environment of an agent program's process, and no rule on `sysctl` refused it (#1748); a rule on process information did (#2634, the second reader's entry above). So the door token is kept out of every environment (#2604), whatever a sandbox refuses.
- **The secretary's reach from a real launch.** The sandbox probe ran the settings makiba writes for the secretary, without the person's own settings beside them; no probe has run from a secretary's launch (#1085).
- **GitHub's hosts against the network list.** The sandbox probe tried one outside host that is not on the list, and it was refused. That GitHub's hosts are refused to a worker's command is not measured; only the settings are tested.
- **The agent program's shared temporary folder** from outside the sandbox: not measured (#243).
- **The agent program's sign-in file** as seen from a worker's command: not measured.
- **The codex reader's outside tool servers, beyond the entry of 2026-12-22 above (#2649).** Not measured: any codex but 0.178.0, and macOS, where codex is not started as a reader yet. That an account's plugin can bring a tool server is from codex's documentation; none was seen to come up. In 0.179.0 on a Mac, before #2649, codex's log named `codex_apps` as a server it could not reach.
- **The sandbox of the declared tests on Apple silicon (#2533, #2659).** Measured on one Intel Mac only (i9-9880H, macOS 26.7.5). There, in makibad's own profile, a declared Python test was refused decoys of the home's credentials, the makiba keys and `state.db`, the lists of the home and of the state folder, a write outside its run's folder, a port of the machine, and the arguments of a process outside, each of which worked outside; and a Rust, a Python and a Node fix were judged. The installs that were used, and those not tried, are in [`docs/acceptance-check.md`](acceptance-check.md). For that python3 the profile shows the size, owner and times of the folders `/Library` and `/Library/Developer`, not what is in them; and it shows a node reached through a link with its own install folder, less what is credential-named there. A process outside that had joined the run's own process group was refused to it too, its arguments and its environment, while the run was still shown itself and a process it had started; the rule is the second reader's, `(deny process-info*)`, from one place in the code (#2655). Under the narrower `(deny process-info* (target others))`, which stood there before, the same test failed. A Rust and a Python test of makiba itself, which start processes and read what the system says of them, were judged under the new rule. Denying `kern.proc` or every sysctl, `mach-priv-task-port` or `system-info` did not refuse it there (#2605). The rest is from documentation and from the second reader's entry above. `tests/acceptance_seatbelt_2533.rs` tries the acts in the real sandbox when it is run on a Mac.

## 5. Known holes

Each hole below is filed as an Issue of makiba. For each: what it is, what it would take to use it, and what limits the damage.

### The secretary and makibad share the person's GitHub login (#703)

**What.** makibad merges with the person's own GitHub login, and the secretary runs the GitHub CLI with it. The secretary's hook `merge-gate` refuses a merge it can read on a command line, but not one made by a script on disk or another program. Such a merge skips every condition that only makibad's gate holds: the person's approval of the merge, a hold, a question of the task still waiting for the person, the second reader's review of the head. GitHub's rules hold only what GitHub itself checks, such as the required checks and the merge queue, so they do not stop a merge of a pull request whose required checks pass. Beyond that, today GitHub's branch protection, applied to administrators too, refuses a landing that skips the required checks or the merge queue even from that login. If the person turned that off and made their own account able to bypass the rules, nothing on GitHub's side would refuse a bypass merge from the secretary's login. The same holds for the history rules: makibad reads whether they are there, not whether the login reading them can bypass them.

**To use it.** The secretary would have to run a script that merges, against its rules. That alone skips makibad's own conditions for a pull request whose required checks pass; to skip the required checks too, the repository's rules would also have to let the person's account bypass them.

**What limits it.** For GitHub's own checks: branch protection that applies to administrators, and a bypass list that does not hold the login makiba uses. For makibad's own conditions: nothing outside the secretary's hook, which reads command lines; in a repository whose acceptance check is a required check, CI still asks for the test-first proof or the person's signed approval. The Issue is on hold until an agent is seen merging around the gate, or before makiba is given to other people; a design for a separate login that cannot bypass is written in its discussion.

### The secretary's tools under the person's own permission mode (#1085)

**What.** Workers and the curator start in makiba's settings alone. The secretary keeps the person's own permission mode and settings. Its file tools are held by a hook, and its shell commands by its sandbox, but other tools (for example a connector the person installed) are held by nothing of makiba's, and may reach outside its folders when the person's own mode allows them.

**To use it.** The secretary's model choosing such a tool to reach outside its folders, and the person's own settings allowing it without a prompt.

**What limits it.** The keys and `state.db` are denied to it by permission rules and by the sandbox; it holds no makiba key; makibad, not the secretary, pushes and merges. The Issue is in the backlog until a live probe shows such a tool reaching outside.

### The agent program's shared temporary folder (#243)

**What.** The sandbox's write list once held the whole temporary folder, so a worker could change or delete what another run or the person kept there. Each launch now has its own temporary folder, and the agent program's shared folder under the temporary folder is denied for writes in every launch; tests check both in the settings. What is left is a check from outside the sandbox: a folder made by the person under the temporary folder, then a worker's write and recursive delete in it. Until it is run, line L-K6 is marked open for this case.

**To use it.** A worker writing into, or deleting, a folder under the shared temporary folder that is not its own.

**What limits it.** The write denies above: a launch's own temporary folder is under makibad's state folder, and makiba's write list for a launch names no part of the shared temporary folder but the launch's own short folder, where it has one (the next entry).

### A launch's short temporary folder lies in the shared temporary folder (#2663)

**What.** The agent program gives its commands a launch's own temporary folder only while that folder's path is short. Measured on 2026-12-22, on one Intel Mac (macOS 26.7.5, agent program 2.1.354) and one Linux machine (x86_64, 2.1.355), with the settings makibad writes. On the Mac, from a path of 34 bytes on, the commands got the shared `/tmp/claude-<uid>` instead; makibad's launches had 38, and a command of one wrote in another launch's folder there. On Linux up to 74 bytes worked, and from 75 on no command ran at all. So a launch whose folder under makibad's state folder would be too long gets a short one: `mk-<uid>/<random name>` in the system's shared temporary folder, or in the folder `MAKIBA_SHORT_TMP` names. On Linux a usual state folder is short enough, and nothing moves. The per-user shared folder is denied for writes in every launch.

What is weaker there than under the state folder: another user of the machine can make `mk-<uid>` first, and the system may clean the folder. Two makibads of one user that name different folders in `MAKIBA_SHORT_TMP` do not close each other's to reading.

Measured on 2026-12-23 with the sandbox probe (`scripts/probes/agent-sandbox-reach.py`), makiba built at 62f8c2a4, on the same two machines and agent programs, with the settings of a worker, of the secretary and of the curator. The commands of each got the folder their settings name and wrote there; on the Mac that was a short one, on Linux the usual one under the state folder. Writing in the shared `claude-<uid>` was refused, and so was reading, listing and writing the short folder another makibad had given its launch. A worker's sandbox started before a short root existed left nothing at its name; a second makibad then made the root, and the worker's next command could not read or list the folder in it. The probe names short roots of its own in the shared temporary folder, uses a stand-in base and no model, so a whole launch with the usual `mk-<uid>` is not measured. Nor is, on Linux, a launch whose own folder is a short one, or anything on Apple silicon.

**To use it.** Another user taking the name stops the launches that need a short folder. To read or write in one, they would have to be the same user, or the machine's administrator.

**What limits it.** makibad uses the root only when it is a real folder of the person's own that nobody else can write, and refuses the launch otherwise, with the reason; no launch falls back to the shared folder. Every launch's sandbox denies reading the root, except the launch's own folder in it, and no write list holds the root: makibad reads each launch's finished settings back and refuses one that opens the root, a folder above it or another place in it. A folder is removed only where makibad's own record leads to it, right in the root.

### A file tool cannot write the launch's own temporary folder (#2439)

**What.** The rules tell an agent to keep scratch files in its own temporary folder, but the hook `worker-boundary` lets the file tools write only under the agent's own folder. So a file tool's write there is refused, and only shell commands can write there. This is a refusal stricter than the rules, not a crossing; it is listed because it pushes scratch work from the file tools, which hooks read with their paths, to shell commands, which the sandbox holds.

**To use it.** Nothing to use: no write got past the hook.

**What limits it.** The sandbox's write list and the hook `tracked-files` hold what shell commands write. The Issue is in the backlog; widening the hook goes to the person first.

### The run's git folder is in the worker's reach (#1386)

**What.** A worker commits in its run's own repository, so that folder is in the sandbox's write list. The hook `deny-workers-delete` does not guard it. A recursive delete of it, plain or wrapped, loses the run's commits that makibad has not pushed yet. The snapshot of the worktree keeps the files' content, not the commits.

**To use it.** A worker deleting its own run's git folder, by mistake or steered.

**What limits it.** It is the worker's own run only: no other run's folder is writable. Pushed commits are on GitHub and in makibad's clone. The Issue is in the backlog until such a loss is seen or the owner wants "history" to cover unpushed commits.

### A program a worker runs reads its environment (the class of #2485)

**What.** The hooks judge a shell command by its text. Many programs also take instructions from environment variables: an interpreter may load extra code, or write files, where a variable says, and the variable may be inherited or set on the command line. The text the hook reads then says less than what runs. For node, #2485 closed this: the hook now refuses a node call whose environment may set a node variable outside a short harmless list. For other programs (Python's, Perl's and Ruby's own variables, the shell's start-up file variable, git's external diff variable, the dynamic loader's preload variable, and the like) the hook does not read the environment.

**To use it.** A worker setting such a variable so that a command the hook lets through runs code or writes a file the hook did not see.

**What limits it.** Below the shell: the sandbox's write list and network list hold whatever runs, and the hook `tracked-files` restores every tracked file a shell command changed and removes a new file no file tool wrote (a command line the person declared as the project's generator keeps its new files). makibad's push sends only content a file tool wrote, content already trusted, a declared generator's output, or bytes the person approved. The class is named in the hook's own list of what it cannot reach.

### The codex reader is offered the tool servers of the person's own configuration (#2656)

**What.** makibad gives the codex reader the person's `config.toml`, read-only, and the argument `mcp_servers={}`, which was meant to leave it no tool server. The argument takes none away: codex lays it over the file, and an empty table changes nothing. A server configured there was started, and its tool offered to the model (part 4). The apps and the plugins of the account are turned off (#2649).

**To use it.** A change that holds words meant for the reader, a reader that follows them, and a server in the person's `config.toml` whose tools act outside the round. A server reached over the network can be reached from the reader's sandbox. One that is started as a program starts only if the sandbox shows that program.

**What limits it.** A person with no tool server in codex's `config.toml` is not touched. The reader's own commands stay in its sandbox. codex is not started as a reader on macOS yet.

### On Apple silicon a second reader's sandbox is not known to hide the person's other processes (#1748, #2634)

**What.** macOS shows a program the arguments of every process of the person, and the environment of those whose environment the system shows. On Linux the reader sees no process but its own. On macOS a rule of the reader's sandbox, `(deny process-info*)`, refuses it both. That was seen on one Intel Mac (i9-9880H, macOS 26.7.5; part 4), and there the reading is closed. On Apple silicon it is not measured, and until it is, the reading is accepted there as open. The narrower `(deny process-info* (target others))` is not used: on that Mac it left every process in the program's own process group shown. No sysctl rule closed it there: not a list that leaves the call out, not a rule that denies it by name, and not a refusal of every sysctl. Where the rule does not hold, what is there to read, from makiba's code: a session's brief, as an argument; any secret the person exported in the shell that ran `makiba up`, except GitHub's token variables, which are taken out; and the door token of a session launched before #2604, until it is launched again. The makiba keys, the GitHub login, the reader's token and any later door token are not there. Apart from that, and on every Mac: a reader's process that leaves its process group, or one whose makibad died, is not ended with the round, as it is on Linux; it stays inside the sandbox.

**To use it.** A program inside the sandbox that makes the system call, on a Mac where the rule does not hold. The Claude reader has only tools that read, list and search files, and none that runs a command, so a hostile text in a change cannot ask for it; a flaw in the reader's own program could. codex runs commands, which could make the call. It is not started on macOS: it does not work in the profile yet (#2605), and where the rule is not known to hold, this reading is a reason too.

**What limits it.** Nothing read can be used on this machine's door, whose port and socket are refused inside the sandbox. It could be carried out, over port 443 or in the reader's answer; an answer that holds a makiba key, a door token in use or a token of a known shape is withheld, and any other secret of the person's shell would not be known as one.

### On macOS the sandbox of the declared tests holds less than on Linux (#2533)

**What.** Before a push makibad runs the declared tests of a worker's branch, code the worker wrote, in a sandbox with no network. On Linux that sandbox shows no other process, and ends every process of the run with it. On macOS one rule refuses the run the arguments and environment of the person's other processes, those of its own process group too. It is the second reader's, `(deny process-info*)` (#2655), and it was seen to hold in this sandbox on one Intel Mac (part 4). On Apple silicon it is not measured, and until it is, the reading is taken as open there. Where it does not hold, a test could read there what the entry above lists. A process of the run that leaves its process group outlives it: it stays inside the sandbox, and may write the folder of its own run. macOS can also refuse a test something that Linux gives it (a port of its own), so a test can fail there for the sandbox alone.

**To use it.** A declared test that reads another process and then gets what it read out: there is no network, so by what it prints, or by a file of its run's folder.

**What limits it.** Nothing a run printed is kept or passed on: the worker and the secretary get words of makibad's own, the declared paths and the exit status. What a test can still say is which of those few words it causes, a few bits a push. The run's folder is not readable by a worker's sandbox and is taken away after the run, and no two runs get one folder. A failure at the test commit is not taken as proof, and one at head that says "Operation not permitted" is not taken as a judgement: CI, or the person, judges it.

## 6. Conditions under which the premises fail

- **The agent program's version.** The sandbox, the permission rules and the hooks are the agent program's features; makiba relies on what they meant in the versions measured (part 4). makiba refuses a version below 2.1.326, and refuses by name a version found worse (none so far). It has no upper bound, since the agent program updates itself: a newer version starts with one line saying that it has not been measured. If a new version changed what a setting means, the holders marked "not model" that it runs would hold less, and nothing would say so until the probes are run again.
- **A launch with no sandbox.** The settings ask the agent program to refuse to start without its sandbox and to refuse any command outside it. A launch made otherwise (the agent program started by hand in a worktree, a version that ignores these settings, or a machine where the sandbox cannot run) leaves the keys, the network and the write list to the permission rules and the hooks, which read text. Every line part 3 marks as held by the sandbox then holds only as well as those.
- **A repository with no branch protection.** In a repository whose settings the person cannot change (makiba's "limits" mode, goal clause G12 of the ledger), or one where no protection is applied, nothing on GitHub's side refuses a merge that skips the checks or a force push to the default branch. makibad's own gate and push still hold for what makibad does, and in "limits" mode makibad pushes nothing before the person's yes to that exact head; but a client using the same login outside makibad is not stopped (#703).
- **Another user who can read the person's files.** The keys are files of the person's account, mode 0600. An administrator of the machine, or any process of another account that can read them, has the person's keys and GitHub login, and makiba cannot tell its requests from the person's. Likewise a program the person runs outside makiba's launches, under their own account, is held by none of makiba's holders.
- **The base.** Every agent runs in a terminal of the base. makiba keeps agents away from the base's interface, but relies on the base itself to keep terminals apart and to type only what makibad sends.
