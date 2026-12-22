# Moving makiba to another machine

This page takes your organization from one machine to another, with its history: what `makiba metrics`, `makiba holder-cost` and `makiba status` count on the old machine they count on the new one, and the work you do there adds to it. Linux to Linux and Linux to macOS take the same steps. No step was tried on a Mac yet: what this page says of macOS comes from reading the code and the documents, not from a run.

The history is one file, `state.db`. `makiba move out` makes a copy of it that is ready to be used elsewhere, and `makiba move in` puts that copy in place. The rest is copied by hand or made anew, as below. No key is copied by makiba, and none needs to be.

Type every command in your own login shell, the one you type `makiba up` in, on both machines.

## What goes and what does not

| What | How |
|---|---|
| The history: events, messages, runs, pending entries, ranges, settings, the tokens of each task | `makiba move out` and `makiba move in` |
| The knowledge folder (`~/makiba-knowledge`, or `MAKIBA_KNOWLEDGE_DIR`) | copy the folder |
| The goal ledgers (`~/.config/makiba/goals/`) | copy the folder |
| The secretary's memory (a folder under `~/.local/state/makiba/memory/`) | copy its files into the folder `makiba move in` names: the name is made from a path, so it is another one |
| The person key and the operator key | made anew: `makiba up` makes the first, `makiba approval-key --operator` the second if you use it |
| The approval key | made anew, before the move (step 1) |
| The logins of `gh`, git and Claude Code, and your git name and address | log in and set them again |
| The clones in `~/makiba-repos` | made anew (step 5). A branch that was never pushed is only in the old clone |
| The base, and what else is in `~/.local/state/makiba` | made anew by `makiba up` |
| The variables you set where you type `makiba up` | set them again |
| `~/makiba-workers`, `~/makiba-docs` | left behind; copy a document you still want by hand |

## 1. Prepare the new machine

1. Install makiba and its base ([installing.md](installing.md)), of the same version as on the old machine or a newer one. Log in to `gh` and Claude Code. Set the same time zone as on the old machine: the days of the usage are cut in the machine's own zone.
2. Do not run `makiba up` there yet: it makes an empty `state.db`, and `makiba move in` never writes over one.
3. If a repository of yours is under the merge approval mode `acceptance`, make the new machine's approval key now, with a scratch folder as the state folder:

   ```sh
   MAKIBA_STATE_DIR="$HOME/makiba-scratch" makiba approval-key --make
   ```

   It prints the key's public line for `.github/acceptance-approvers`. Land that line through the old machine, **beside** the old one, in each such repository. Then remove the scratch folder. The old line goes once the old machine is no longer used. That two lines work side by side is read from the checker and was not tried.

## 2. Finish what is open on the old machine

`makiba move out` refuses while a run or a range is open, because its folder and its branch stay on this machine. It names them all at once and changes nothing, so you can ask it early, while makiba runs:

```sh
mkdir -m 700 "$HOME/makiba-move"
makiba move out "$HOME/makiba-move/moved.db"
```

The folder must be on a disk of the machine, and not one an agent may write (a temporary folder is one).

- A run: land it, or close it (`makiba close <task_id>`, with `--abandon` if it did not land). A failed or parked run is open too.
- An active range: `makiba range pause <id>`. You resume it on the new machine.

## 3. Move out

```sh
makiba down --secretary --stop-base
makiba move out "$HOME/makiba-move/moved.db"
```

`makiba down` without those two options leaves the secretary and the base running, and `move out` refuses then: an agent that runs could read the copy, and its last tokens would be missing from it.

`move out` only reads `state.db`, also what SQLite still holds beside it. It reads the sessions' last tokens into the copy, since the new machine does not have their files, and closes there what a new makiba would act on: every key is revoked, and a launch or a request under way is failed. It checks the copy before it gives it its name; when it fails, it leaves no copy. If it was killed, a `moved.db.partial` may be left: delete it and run it again.

It prints how many events, runs, launches, pending entries, model calls and tokens the copy holds, and the settings whose value names an absolute path. Keep that text.

**The file holds every message of your organization.** Carry it in a way you would carry a password file, for instance with `scp` between your own two machines, and copy the folders of the table above the same way.

## 4. Move in

On the new machine:

```sh
makiba move in "$HOME/makiba-move/moved.db"
```

It checks the file, compares its counts with those `move out` wrote into it, and puts it in place as `state.db` in one step, so a move cut short leaves nothing that `makiba up` takes for a ledger; run it again. It prints the same counts, and the folder of the secretary's memory. It refuses a file that was cut short, changed or used since, one of a newer makiba, and a machine that already has a `state.db`. For the last, if that ledger holds nothing you need, stop makiba, move the state folder aside and run it again. Two histories are never merged.

Then compare the two machines, for a period before the move. None of these needs makibad:

```sh
makiba metrics --from 2026-11-01 --to 2026-12-01
makiba holder-cost --from <first event id> --to <last event id>
makiba status --usage-from 2026-11-01 --usage-to 2026-12-01
```

The output is the same, except that the tokens of the last sessions can be more on the new machine: `move out` read them to their end.

**For a trial, stop here**: do not run `makiba up` on the new machine, and go on with the old one. Before the real move, move the trial's state folder on the new machine aside.

## 5. Start on the new machine

1. Delete `moved.db` on both machines. An agent's file tools are not denied a copy they are not told of.
2. **Never run `makiba up` on the old machine again.** Nothing stops you: two makibas would act on the same repositories. Remove the old approval line from `.github/acceptance-approvers` when you are sure.
3. Put the knowledge folder, the goal ledgers and the secretary's memory in their places.
4. Run `makiba up`.
5. For each project, clone it again: `makiba project <slug> <OWNER/NAME>`.
6. Look at the settings `move out` named (`makiba config get <key>`, with `--project <slug>` where it names a project). `notify_command` is a program on the old machine: until you set it again, each call to you fails, and says so. A read path or a generator that is not there is left out of a launch.
7. If `max_concurrent_workers` was set for the old machine, set what this one can carry.
8. If your projects fetch their dependencies ahead of a launch, the first workers find an empty cache, because the history says the fetch was made. Fetch once by hand in the new clone (for Rust, `cargo fetch`).
9. Resume your ranges: `makiba range resume <id>`.

From here on a period across the move counts both sides, each event once.
