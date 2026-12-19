# Runbook: seeing the organization in herdr-app (Issue 196)

herdr-app shows a terminal when two things hold (measured, [probes.md](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/probes.md) P12, result [probes/p12.md](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/probes/p12.md)):

1. The app dials the base's session. `makiba up` starts a core of its own session (`makiba`, or `MAKIBA_BASE_SESSION`). The app's machine for WSL is bound to WSL's default session and never dials it, so the session is registered on the app's side once.
2. The terminal carries the labels `herdr.space`, `herdr.tab` and `where`. Every terminal `makibad` launches carries them (spec section 6.3): one space per organization, one tab per terminal.

## 1. Register the session (once per session name)

In a WSL shell (`WSL_DISTRO_NAME` or `WSL_INTEROP` set), `makiba up` prints the line, with the session's name, after it starts the base:

```
app: to see this organization in the app, run on the app's machine: hc.exe machine add wsl --name <session> --session <session>
```

Run that command on the machine where herdr-app runs (for herdr-app on Windows with the base in WSL, in a Windows shell). `makiba up` never runs it and never writes the app's machine list: that list is the person's. `makiba status` does not show whether the session is registered: the list is on the app's side, and makiba cannot read it without running a program there.

Check on the app's machine:

```
hc.exe machine ls
```

The machine named after the session is listed and `connected`. `hc.exe ls` lists the organization's terminals as `<session>/<terminal>`.

To undo: `hc.exe machine rm <session>`.

## 2. Terminals started before the labels

A terminal launched by a `makibad` older than Issue 196 carries no labels and stays out of the app. Relaunch it: `makiba down --secretary`, then `makiba up`. The secretary and the suspended workers are launched again, with the labels.

## 3. What the app shows

Under the machine named after the session, one space for the organization (the app names it after a terminal's working folder), one tab per terminal (named after the program the terminal reports), and each agent's state in its Agents list.

## 4. The screen: the mod of `suisya-systems/makiba-screen`

The person's screen is a herdr-app mod (the owner's decision of 2026-11-30, [screen.md](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/screen.md) section 5). Its code and its install notes are in its own repository, **`suisya-systems/makiba-screen`**; makiba holds the model and its words. The mod runs one `makiba` on the base's machine, the read-only verb `makiba screen model|history|confirm` of Issue 939 ([spec/verbs/screen.md](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/spec/verbs/screen.md)), and draws the JSON it returns. No agent may run herdr-app or touch its folder (`roles/worker/settings.json`; lines L-N1 and L-N9), so only the person installs and checks the mod, and, for now, lands its pull requests by hand after trying them.

### 4.1 The makiba the mod runs

The running organization takes a new makiba through the `switch` stage of the self-hosting runbook ([self-hosting.md](self-hosting.md) section 11), not through the release route of [installing.md](../installing.md). In section 11.1, step 3 fast-forwards the checkout and runs `cargo build`, which puts the binary at `<checkout>/target/debug/makiba`. When the stage was given `MK=<path>`, it builds nothing and uses that binary as it is, so that binary must already hold the verb `makiba screen` (Issue 939). Step 4 runs `makiba up` with the new binary.

The mod is given the absolute path of its `makiba` program in its "makiba program" field, as in P17's trial (`scripts/probes/p17-addition/README.md`, "Reaching the base"). herdr runs it without the person's login `PATH`, so a name alone is not found. That path must be the binary the stage used: `<checkout>/target/debug/makiba`, or the `MK=` path. A `makiba` elsewhere on the person's `PATH` is a different binary and may lack `makiba screen`. After each `switch`, the mod runs the new build at the same path.

### 4.2 Install and check (the person, on the app's machine)

1. Copy the mod's folder from `suisya-systems/makiba-screen` into `<app home>/mods/<mod>/` on the machine where the app runs. The app home is `~/.config/herdr-app`, or `$HERDR_APP_HOME` when that is set; on Windows it is the app's home on Windows. The folder's name and any other step are in that repository's install notes.
2. Check it: `herdr-app check <app home>/mods/<mod>`. It must exit 0.
3. Set the mod's makiba program to the path of 4.1, and the way to the base, as the mod's install notes say.
4. Open it beside the secretary's terminal and check that it shows the organization, and that the binary of 4.1 answers `<path> screen model` with the interface version the mod expects: today makiba sends `"interface": 3` (`screen::INTERFACE`; 3 since Issue 2386, which added each not-ready and held row's `blocked_by`). The version is there so that a mod older or newer than the `makiba` it runs says so instead of drawing wrong ([screen-home.md](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/screen-home.md) section 3, option C).
5. For a pull request of `suisya-systems/makiba-screen`: install its head by steps 1 to 4, try it, and merge it by hand when it works.

To remove it, close its pane and delete `<app home>/mods/<mod>/`.

## 5. Host record

The check that the app shows a real organization (a secretary, a worker and the curator) is run once on a host after Issue 196 lands, by the secretary with the person watching the app. Record it here:

| Date | `hc --version` | herdr-app version | Session | Seen in the app | Notes |
| --- | --- | --- | --- | --- | --- |
| | | | | not yet run | |
