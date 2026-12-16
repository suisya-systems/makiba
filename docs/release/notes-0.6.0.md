# makiba 0.6.0

Released after 0.5.6 (2026-12-11). About 130 changes landed since. The ones you notice are below. Nothing in your stored data, your settings or your base has to be migrated by hand.

The release on GitHub: <https://github.com/suisya-systems/makiba/releases/tag/v0.6.0>

Install and update: see [installing.md](../installing.md). The steps for updating from 0.5.6 are at the end of this page.

## What you notice

### On the screen and when you answer

- A step you must do in your own shell now shows on the screen with its command and the reason for it, and has a button that copies the command.
- You can answer a waiting question with "explain" instead of yes or no. The entry stays open, the secretary explains it more plainly (you can say what is unclear), and the walk (`makiba answer` with no arguments) shows the explanation once it is recorded.
- Every question makiba writes for you now carries plain words, in your conversation language. Words in another language than the one set are refused. When you change the conversation language, the questions still open follow it. A task with no Issue shows its title in your language too.
- A pull request held until you lift the hold shows the hold's reason, and what ends it, on the screen. A merge that left the merge queue says why in the closed task's account.
- A line saying how far the running makiba is behind its default branch shows on your screen, in place of a reminder sent to the secretary.
- A command makiba prints for you to copy now quotes a path or name that holds a space or another special character, so it can be pasted as it is.
- The screen model gained rows for the above; its interface number stays 2.

### Approving

- A file the push refuses can now go through once you approve its bytes (`makiba admit`), and the secretary can ask you to hand a task a file of its own (`makiba transfer`). Both wait for your yes; neither widens what an agent can read.
- Approving a range leaves out Issues that are already closed, and a range says what it will change when it is proposed and what it changed when it stops.
- The secretary cannot abandon a task without your recorded yes. A task whose pull request was closed unmerged is not completed by a close.
- Your yes to more review rounds raises the allowance by itself.
- A triage lane is now a setting you switch on and off per project: `makiba config set triage_lane on --project <slug>`. Setting it is your approval of the lane. It is off unless you set it.

### Safety of what the agents can reach

- The agents read less than before. Every agent is denied `/mnt` and your home's `.ssh`, `.aws` and `.docker`. The secretary's shell reads only its own places, and a worker and the curator read only their task's places and the build tools. A tool folder is reopened only for the parts the tool reads, and a credential-named file inside a folder that is listed entry by entry stays closed, as does a link that leads to such a path. A known limit: a tool folder that has to be reopened whole (a library tree, a cache) is not searched, so a credential-named file inside it stays readable to that agent's shell.
- When a worker is stopped by a refused read, it reports the path. Your yes opens an ordinary path. The one exception is a path inside a place of a known build tool (a toolchain's folder, say): makiba adds that place to the project's `read_paths` itself, without asking you, and relaunches the worker, so later workers of the project read it too. Setup now drafts, for each project, the tool folders its repository's files show (Rust, node and others) and keeps them on your yes as the project's `read_paths`.
- `makiba config set secretary_read_paths` names the extra paths the secretary may read, and says which of them its next launch leaves out.
- Names of your private repositories and other private strings are refused where makiba writes text outward: at the push, in the commits of a run's own repository, in the secretary's GitHub issues, pull requests and comments, in the briefs it sends, and in refusal messages of the merge gate and hooks.
- A worker's shell call that writes a tracked file of its worktree is refused; the forms the hooks accept are written in the worker rules.
- The push judges every new file of the unpushed history, not only the last state, and a worker's branch is judged against its declared tests before it is pushed.

### Running makiba

- The secretary's renewal waits until you have been idle for a set time: `makiba config set renew_idle_minutes <n>` (5 when never set).
- `makiba up` keeps a notice it could not write and delivers it at the next start.
- The door refuses an argument it does not know and says which; a done or start report of a worker is checked for its shape; a done report at a head whose latest CI failed, or whose head is not on the branch any more, is refused or skipped as it should be.
- A hold on a pull request refuses every merge request, and a merge request refused for an update or a hold does not stop makiba from asking again.
- The base's sockets are found in the state folder when `XDG_RUNTIME_DIR` is not set, as the base does.
- A project that runs on node without a `package.json` gets the node tool group.

## What was left out

- No change to the stored data: the schema stays at version 14.
- No change to the pinned base: herdr-core stays at 0.1.22.
- The screen's setting row for `secretary_read_paths` is not there yet; set it with `makiba config set` in your shell.
- The install steps of the screen for Linux and macOS are still untried on a real host (the Windows plus WSL steps are tried).

## Updating from 0.5.6

What was checked, from the code and the migrations between v0.5.6 and this release:

- **Stored data.** The schema version is 14 in both, and no migration file was added or changed between them (one SQL comment was reworded). Your state database opens as it is. Pending entries you left open carry on; the new "explain" answer is a new value of the answer, not a new shape of the entry.
- **Settings.** Added: `renew_idle_minutes` (a number, 5 when unset), `triage_lane` (`on` or `off`, off when unset) and `secretary_read_paths` (a list, empty when unset). Nothing was renamed or removed, and a value you set keeps working. Nothing sets a new key for you.
- **The base.** herdr-core stays at the pinned 0.1.22, so `makiba base upgrade` is not needed. What changed is where makiba looks for the base's sockets when `XDG_RUNTIME_DIR` is not set: it now also looks in the state folder, as the base puts them there. `makiba restart` restarts makibad onto the installed binary and keeps the runs and terminals.
- **The agents' read places.** The agent settings are written when an agent is launched, so the narrower read places apply to each agent launched after the restart; one already running keeps the places it started with until it is launched again. A project registered before 0.6.0 has no drafted `read_paths` yet: run `makiba setup <OWNER/NAME>` once, which proposes only what is missing, and answer it. If a worker is stopped by a refused read, it reports the path; answer yes to open it.
- **The screen.** The screen is a mod of herdr-app in its own repository, makiba-screen, and it reads makiba's screen model by name. The model's interface number is 2 in both releases and every change in it is an added field, so the screen you have keeps working with 0.6.0. It does not show the new rows (the copy button of a shell step, "explain more", the hold's reason, the "behind" line) until the mod is updated. Update the mod from makiba-screen as its README says for an update of the mod, then restart herdr-app. The screen's own README was not read for this page: its update steps are not repeated here.

The owner's steps, one command each:

```sh
cargo install --locked --force --git https://github.com/suisya-systems/makiba --tag v0.6.0 --bin makiba --root ~/.local makiba
```

```sh
makiba restart
```

Then, once for each project registered before 0.6.0:

```sh
makiba setup <OWNER/NAME>
```

If makiba was installed from a release archive instead, `makiba upgrade --version 0.6.0` does the install and the restart in one command.
