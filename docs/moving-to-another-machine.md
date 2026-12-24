# Moving makiba to another machine

This page takes your organization from one machine to another, with its history: what `makiba metrics`, `makiba holder-cost` and `makiba status` count on the old machine they count on the new one, and the work you do there adds to it. Linux to Linux and Linux to macOS take the same steps. The move was made from Linux (WSL2) to an Intel Mac, both on v0.8.1, with the steps of this page put into scripts: the counts and all three comparisons were the same on both machines. It was not tried on Apple silicon.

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

## A trial, without moving

You can try the move and go on with the old machine. A trial is steps 2 to 4, with these differences:

- On the new machine, `move in` and everything that reads the moved history work in a state folder of the trial's own, `MAKIBA_STATE_DIR="$HOME/makiba-trial"` in front of each command (step 4 shows how). A makiba that already runs there keeps its own ledger and goes on.
- Of step 1, only install makiba, of the same version as on the old machine or a newer one, and only if it is not there yet. Set the same time zone, or expect the days of the usage to differ. Do not make an approval key: it is not kept in the state folder.
- Do not copy the knowledge folder, the goal ledgers or the secretary's memory, and never run `makiba up` with the trial's folder.
- At the end, **delete the copies and the trial's folder** (end of step 4). Each holds every message of your organization. The rules of a makiba that runs on the new machine do not name them, so its agents are not denied them: do not leave them there longer than the trial takes.

## How long the old machine stops, and the disk

The old machine is stopped from `makiba down` in step 3: in a trial, until you run `makiba up` there again, which you can do as soon as the files are copied and deleted there; in a real move, for good, and nothing works until the new one is up.

No stop time is promised. In a rehearsal on Linux with a made-up ledger of 578 MB, `move out` took 7 s, `move in` 4 s and `holder-cost` 85 s. The rehearsal did not time `makiba down`, `makiba up` or the copy between machines.

In the real move, from Linux to an Intel Mac, with a ledger of 575 MB, 37 s passed from the stop on the old machine to the end of the copying (`move out` about 5 s, the copy about 18 s), and 19 s on the new machine from the start of the move in to `makiba up`. These were measured once and are not promised.

Count on the disk for about twice the ledger on each machine: on the old one the ledger and `moved.db`, on the new one `moved.db` and the `state.db` made from it. `ls -lh ~/.local/state/makiba/state.db*` shows the ledger's size.

## 1. Prepare the new machine

1. Install makiba and its base ([installing.md](installing.md)), of the same version as on the old machine or a newer one. Log in to `gh` and Claude Code. Set the same time zone as on the old machine: the days of the usage are cut in the machine's own zone.
2. Do not run `makiba up` there yet: it makes an empty `state.db`, and `makiba move in` never writes over one.
3. If a repository of yours is under the merge approval mode `acceptance`, make the new machine's approval key now, with a scratch folder as the state folder:

   ```sh
   MAKIBA_STATE_DIR="$HOME/makiba-scratch" makiba approval-key --make
   ```

   It prints the key's public line for `.github/acceptance-approvers`. Land that line through the old machine, **beside** the old one, in each such repository. Then remove the scratch folder. The old line goes once the old machine is no longer used. Two lines side by side were tried with throwaway keys: a signature of each key was accepted, and one of a third key was refused.

## 2. Finish what is open on the old machine

`makiba move out` refuses while a run or a range is open, because its folder and its branch stay on this machine. It names them all at once and changes nothing, so you can ask it early, while makiba runs:

```sh
mkdir -m 700 "$HOME/makiba-move"
makiba move out "$HOME/makiba-move/moved.db"
```

The folder must be on a disk of the machine, and not one an agent may write (a temporary folder is one).

- A run: land it, or close it (`makiba close <task_id>`, with `--abandon` if it did not land). A failed or parked run is open too.
- An active range: `makiba range pause <id>`. You resume it on the machine that goes on.

## 3. Move out

On the old machine:

```sh
makiba down --secretary --stop-base
makiba move out "$HOME/makiba-move/moved.db"
```

`makiba down` without those two options leaves the secretary and the base running, and `move out` refuses then: an agent that runs could read the copy, and its last tokens would be missing from it.

`move out` only reads `state.db`, also what SQLite still holds beside it. It reads the sessions' last tokens into the copy, since the new machine does not have their files, and closes there what a new makiba would act on: every key is revoked, and a launch or a request under way is failed. It checks the copy before it gives it its name; when it fails, it leaves no copy. If it was killed, a `moved.db.partial` may be left: delete it and run it again.

It prints how many events, runs, launches, pending entries, model calls and tokens the copy holds, and the settings whose value names an absolute path. Keep that text.

**The file holds every message of your organization.** Carry it in a way you would carry a password file.

### The numbers to compare

Still on the old machine, choose a period before the move, and get the first and the last event id in it. This reads `state.db` without writing to it:

```sh
FROM=2026-11-01 TO=2026-12-01 python3 - <<'EOF'
import os, pathlib, sqlite3
home = os.environ.get("XDG_STATE_HOME") or os.path.expanduser("~/.local/state")
state = os.environ.get("MAKIBA_STATE_DIR") or os.path.join(home, "makiba")
db = sqlite3.connect(pathlib.Path(state, "state.db").resolve().as_uri() + "?mode=ro", uri=True)
period = (os.environ["FROM"], os.environ["TO"])
first, last = db.execute("SELECT min(id), max(id) FROM events WHERE occurred_at >= ? AND occurred_at < ?", period).fetchone()
print(f"FROM={period[0]} TO={period[1]} FIRST={first} LAST={last}")
EOF
```

It prints one line. Run that line, and type it again on the new machine: both are asked about the same ids. The new ledger's newest event is the move itself, which the old one does not have, so "up to the newest" would not be the same span. If it says `None`, the period holds no event: choose another.

Then write the three sets of numbers into files:

```sh
ledger_makiba() { makiba "$@"; }
cd "$HOME/makiba-move"
ledger_makiba metrics --from "$FROM" --to "$TO" > metrics.txt
ledger_makiba holder-cost --from "$FIRST" --to "$LAST" > holder-cost.txt
ledger_makiba status --json --usage-from "$FROM" --usage-to "$TO" | python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["usage"], indent=1, sort_keys=True))' > usage.txt
wc -l metrics.txt holder-cost.txt usage.txt
```

None of these needs makibad. `status --json` ends with exit status 1 while no makibad runs; that is expected, and only its `usage` is kept. **A file of 0 lines means its command failed**: the message is above it, and there is nothing to compare until it is mended.

### Copy to the new machine

On the new machine, make the folders the files are copied into:

```sh
mkdir -m 700 "$HOME/makiba-move" "$HOME/makiba-move/old"
```

Then, on the old machine, for instance with `scp` between your own two machines (put your login and the new machine's name in the first line):

```sh
NEW=user@new-machine
scp "$HOME/makiba-move/moved.db" "$NEW:makiba-move/"
scp "$HOME/makiba-move/metrics.txt" "$HOME/makiba-move/holder-cost.txt" "$HOME/makiba-move/usage.txt" "$NEW:makiba-move/old/"
```

From WSL, `scp` can be very slow: in a trial it ran at about 0.5 MB/s straight from WSL, while the `scp` of Windows was fast.

Copy the folders of the table above the same way (not in a trial).

## 4. Move in

On the new machine, in a real move:

```sh
makiba move in "$HOME/makiba-move/moved.db"
```

In a trial, with the trial's own state folder instead:

```sh
MAKIBA_STATE_DIR="$HOME/makiba-trial" makiba move in "$HOME/makiba-move/moved.db"
```

It checks the file, compares its counts with those `move out` wrote into it, and puts it in place as `state.db` in one step, so a move cut short leaves nothing that `makiba up` takes for a ledger; run it again. It prints the same counts, and the folder of the secretary's memory. It refuses a file that was cut short, changed or used since, one of a newer makiba, and a state folder that already has a `state.db`. Two histories are never merged.

For the last refusal, its advice is to stop makiba and move the state folder aside if that ledger holds nothing you need. **Do not follow it on a machine whose makiba is to go on**: it would take that makiba's ledger away. For a trial, use `MAKIBA_STATE_DIR` as above. A real move onto such a machine gives up the history it has there.

Then compare. Run the `FROM=... LAST=...` line from step 3, and write the same three files here. In a real move:

```sh
ledger_makiba() { makiba "$@"; }
```

In a trial:

```sh
ledger_makiba() { MAKIBA_STATE_DIR="$HOME/makiba-trial" makiba "$@"; }
```

Then, in both:

```sh
cd "$HOME/makiba-move"
ledger_makiba metrics --from "$FROM" --to "$TO" > metrics.txt
ledger_makiba holder-cost --from "$FIRST" --to "$LAST" > holder-cost.txt
ledger_makiba status --json --usage-from "$FROM" --usage-to "$TO" | python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["usage"], indent=1, sort_keys=True))' > usage.txt
for f in metrics.txt holder-cost.txt usage.txt; do
  if [ ! -s "$f" ] || [ ! -s "old/$f" ]; then echo "$f: NOT COMPARED, one side is empty"
  elif diff "old/$f" "$f"; then echo "$f: same"
  else echo "$f: DIFFERS"
  fi
done
```

The move is right when all three say `same`, except that the tokens of the last sessions can be more on the new machine: `move out` read them to their end.

### The end of a trial

Do not run `makiba up` on the new machine with the trial's data. Delete the files and the trial's folder, on the new machine:

```sh
cd "$HOME"
rm -rf "$HOME/makiba-move"
rm -rf "$HOME/makiba-trial"
```

and on the old machine, before it runs again:

```sh
cd "$HOME"
rm -rf "$HOME/makiba-move"
makiba up
```

The `cd` matters: your shell stands in `makiba-move` after the steps above, and programs started from a deleted folder can fail.

Then resume your ranges (`makiba range resume <id>`). The trial ends here.

## 5. Start on the new machine

1. Delete the folder `makiba-move` on both machines (`cd "$HOME" && rm -rf "$HOME/makiba-move"`). An agent's file tools are not denied a copy they are not told of.
2. **Never run `makiba up` on the old machine again.** Nothing stops you: two makibas would act on the same repositories. Remove the old approval line from `.github/acceptance-approvers` when you are sure.
3. Put the knowledge folder, the goal ledgers and the secretary's memory in their places.
4. Run `makiba up`.
5. For each project, clone it again: `makiba project <slug> <OWNER/NAME>`.
6. Look at the settings `move out` named (`makiba config get <key>`, with `--project <slug>` where it names a project). `notify_command` is a program on the old machine: until you set it again, each call to you fails, and says so. A read path or a generator that is not there is left out of a launch.

   A project's `read_paths` is not set by hand: `makiba config set read_paths` is refused, since makibad alone writes it, and no command takes an entry out. An entry of the old machine can stay. A launch leaves out a listed path that is not there, and a worker's launch opens the tool folders that the files of its repository call for (`Cargo.toml` opens the Rust ones), whether or not the list names them. A listed path that is there on the new machine, or appears there later, is opened to that project's workers at a launch. makibad leaves out some names and places that can hold a credential, but it does not search the folders it opens whole, so look at what the listed folders hold before you give the project work or resume its range: `makiba config get read_paths --project <slug>` shows the list. `move out` names the setting only when an entry is an absolute path.
7. If `max_concurrent_workers` was set for the old machine, set what this one can carry.
8. If your projects fetch their dependencies ahead of a launch, the first workers find an empty cache, because the history says the fetch was made. Fetch once by hand in the new clone (for Rust, `cargo fetch`).
9. Resume your ranges: `makiba range resume <id>`.

From here on a period across the move counts both sides, each event once.
