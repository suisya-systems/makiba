# makiba 0.7.0

Released after 0.6.0 (2026-12-15). About 130 changes landed since. The ones you notice are below. Your stored data is migrated by makiba itself the first time makibad opens it (version 14 to 16), and there are two things for you to do: update the screen in the same sitting, and, if you want it, set your price table.

The release on GitHub: <https://github.com/suisya-systems/makiba/releases/tag/v0.7.0>

Install and update: see [installing.md](../installing.md). The steps for updating from 0.6.0 are at the end of this page.

## What you notice

### Tokens and what they cost

- makiba now records the tokens each task's agent sessions used, by role and model (input, output, cache write, cache read), and the tokens of each review round's readers and of makibad's own words model (shown as overhead). `makiba status --json` carries the sums.
- The screen model shows, for each task, each range and each day, the four sums, the share served from cache and the cost. The cost is labelled "at API prices": under a subscription it is not what you paid.
- The cost uses a price table that you set. It is the setting `usage_prices`, for the whole organization (no `--project`), and only you can set it, in your own shell. Its value is JSON: for each model, a price per million tokens for each of `input`, `output`, `cache_write` and `cache_read`. For example: `makiba config set usage_prices '{"<model>": {"input": 3, "output": 15, "cache_write": 3.75, "cache_read": 0.3}}'` (the numbers are only an illustration: use your own prices). A table with a missing kind, a negative price or an unknown key is refused with the reason. An empty value clears the table.
- When the table is not set, or a model has no price in it, the tokens are still recorded and shown, and the cost is shown as unknown (never as zero), with the model named. A cost is also unknown where a session did not report one of the kinds.
- The screen model also shows, for each clause of a project's goal ledger, what the tasks that served it have cost (the four sums, the share from cache and the cost, as for a task) and the pull requests of those tasks that landed, in the order they landed. makibad records the clause an Issue names when it dispatches the task. A clause number belongs to one project, so two projects' G1 are two rows. Tasks dispatched before this release have no recorded clause, and so do tasks whose Issue names none: they are summed together under "no clause". A task is not moved to a clause afterwards.

### Questions that keep a pull request from landing

- While a question of a task to you waits (asked and not answered, or answered other than yes with no new head since), makibad does not ask for the merge of that task's pull request, and the merge gate refuses every merge request of it, naming the question. Once you answer yes, or the question is withdrawn or set aside, makibad asks again by itself. Questions that do not concern the change (the gate's and the tests' stops, a read path, a screen prompt, questions of no task) hold nothing.
- A question put to you in plain prose, with or without a question mark, is raised as an unasked question and does not slip past.
- When a task reaches its review-round maximum, the question you see carries the open finding. The review round maximums are now your settings: `review_diff_rounds_max` and `review_design_rounds_max`, per project, with an organization default.

### Settings

New settings, all set with `makiba config set <key> <value>` (add `--project <slug>` for a project's):

- `repository_mode` (per project, `adapt` or `limits`; on the screen too). It says whether makiba proposes changes to the repository's settings (`adapt`) or works within what they are (`limits`). It is never inferred: until you choose, makiba behaves as it did in 0.6.0, and setup asks you. Under `limits`, makibad also checks a signed acceptance approval against your approval key, pushes a head only after your yes to it, and tells once, not on every status, that a history rule is missing.
- `triage_lanes` (per project, a number): how many runs of the triage lane run at once; 1 when never set. Set only in your shell: the screen has no row for it yet.
- `deps_fetch` (per project): the command makibad runs on the host after a landing changes a lock file, or `off`. When never set, a default for each known lock file runs. Set only in your shell.
- `usage_prices`, above.
- makiba's own lists of paths may be set at the door by you alone, and may live in `.makiba/` as well as `.github/`.

### On the screen and when you answer

- The screen model's interface is now 3: each not-ready and held row says which Issues it waits for. Because of that, the screen has to be updated with makiba (see below).
- The screen names the Issues that wait for you and what each needs, in your language; each waiting question carries when it was asked.
- `makiba screen model --sample` prints a made-up model of the real shape, with no names in it. The page `docs/screen-model-fields.md` lists the fields an outside reader may rely on.
- Setup lists every requirement of a repository at once, with what each mode loses, and proposes makiba's lists in `.makiba/` under `limits`.
- A second, different answer to the same question replaces a first that nothing has acted on yet.

### Limits, and closing after your own merge

- Under `repository_mode` `limits`, makibad no longer sends a branch's test commit alone to origin, and you are not asked about it. It runs the local acceptance check at the test commit. If the declared tests fail there, that is the test-first proof, and the worker goes on to the fix; you are asked once, about the head that holds the fix. If the check cannot show it, you are asked, in an entry of its own, whether the task goes on without the proof; after a no nothing is pushed and the task waits. Either way the merge gate gives the pull request the verdict `ci_not_failed`, which only your key lands, unless CI failed at the test commit. Under `adapt` nothing changes. See [start-on-your-own-repository.md](../start-on-your-own-repository.md).
- When you accept a review finding as a known limit of a task for one head, the question names that head. If you answer yes and that very head then lands by your own merge, the run closes as completed on that one yes, without a second question. Another head, or a merge that was makibad's, still needs the usual question.

### Running makiba

- The secretary is not renewed in the middle of a multi-step task it marked, up to a hard limit. A starved project you left idle is not asked about again while its open Issues stay the same.
- makibad reruns a CI job GitHub never started up to four times per head, with a growing wait, and does not tell a worker that CI failed for it.
- A file that makibad itself placed (from `transfer`) reaches its path only through makibad, and a test commit may change the build files it declares.
- makibad passes its own folders to git as native paths, and `makiba up` refuses a state folder that is not valid UTF-8.

## What was left out

- The settings `usage_prices`, `triage_lanes`, `deps_fetch` and makiba's lists have no row on the screen: set them with `makiba config` in your shell.
- The install steps of the screen for Linux and macOS are still untried on a real host (the Windows plus WSL steps are tried).
- makiba makes no copy of your state database before migrating it (see below).

## Updating from 0.6.0

What was checked, from the code between v0.6.0 and this release:

- **Stored data.** The schema goes from version 14 to 16, and makibad does it by itself when it opens the database. Version 15 adds three tables (`usage_calls`, `usage_folders`, `usage_reads`) that hold the recorded tokens; no existing table, column or row is changed. Version 16 makes `usage_calls` again so that a call of no launched session (a review round's reader) may be stored: it copies every row of that table, by name, into a new table inside one transaction, and rolls back, leaving the database as it was, if any row would break a foreign key. makiba makes no file copy of your state database before it migrates. If you want a copy to go back to (to return to 0.6.0, say), copy the state database yourself while makiba is down (`makiba down`), before the update. Pending entries you left open carry on.
- **Settings.** Added: `repository_mode`, `triage_lanes`, `deps_fetch`, `usage_prices`, `review_diff_rounds_max`, `review_design_rounds_max` and makiba's lists. Nothing was renamed or removed, and a value you set keeps working. Nothing sets a new key for you; until you set `repository_mode`, makiba works as in 0.6.0.
- **The three late changes** (the limits test-first proof, closing after your own merge, the cost by clause). No migration, no new setting and no changed default: the schema stays at 16, and the clause is stored in the record makibad already keeps of a dispatch. The limits change reaches only a project whose `repository_mode` you set to `limits`, which does not exist in 0.6.0, so nothing changes for you until you choose it.
- **The base.** herdr-core stays at the pinned 0.1.22, so `makiba base upgrade` is not needed. `makiba restart` restarts makibad onto the installed binary and keeps the runs and terminals.
- **The screen.** The screen model's interface is 3 (it was 2). Every change in it is an added field, but the screen mod of makiba-screen reads only interface 3 now: a screen older than that shows a message that it reads another interface instead of drawing, and a new screen with makiba 0.6.0 does not draw either. makiba-screen has no releases: update it from its main in the same sitting, as its README says ("To update": `git pull`, then `sh install.sh`), then restart herdr-app.

The owner's steps, one command each:

```sh
cargo install --locked --force --git https://github.com/suisya-systems/makiba --tag v0.7.0 --bin makiba --root ~/.local makiba
```

```sh
makiba restart
```

Then update makiba-screen from its main (`git pull`, then `sh install.sh`) and restart herdr-app.

If makiba was installed from a release archive instead, `makiba upgrade --version 0.7.0` does the install and the restart in one command.
