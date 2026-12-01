# Where the screen's code lives (Issue 52)

Status: a study for Issue 52, 2026-11-30. A proposal for the owner. Nothing is decided here, and nothing is built or moved.

Readers: the person and the owner. Every fact carries its source next to it, as a path with its line, or a document and its section. A sentence marked *(judgment)* is the writer's reading, with no source behind it. A point marked **not established** needs something this repository does not hold, mostly herdr-app's own code. herdr-app is not a repository registered with makiba, and this study did not read its code (the secretary's brief of 2026-11-30; this repository holds no copy of it). Facts that come from that brief and not from a file are marked *(brief)*: they are the secretary's relay, not checked here.

## 1. The question

Issue 52 moves the projects the Japanese organization serves. Its title in the repository's Issue table is "Move the projects claude-org-ja serves" (`issues/M7-3.md`, line 1; `issues/index.md`, line 98). That `M7-3` is GitHub's Issue 52 is taken from the request; this repository does not record GitHub numbers for the `M*` files (**not established** here). The owner named the screen as its first subject (Issues 712, 721, 722 and the design of 713) and sees the screen as, in a sense, a project outside makiba: the mod side of herdr-app (the owner's decision of 2026-11-30, relayed by the person through the secretary; no record of it is in this repository *(brief)*).

Three things are asked:

1. Does the screen's code belong in the makiba repository or in a repository of its own?
2. For each answer, the steps: which Issues move or stay, what is registered, where the goal ledger goes, and which steps need the owner's key, the owner's GitHub settings or the person's screen.
3. What about the screen's words or layout the owner must decide.

## 2. The facts

### 2.1 The screen has two parts today, and only one is built

- **The model is built, in makiba's binary.** `src/screen.rs` holds `screen::model(status, now_ms, words)` and `screen::history(events, words)`. It is a pure function of what `makiba status --json` prints, with no table, no file and no clock (screen.md section 11, line 860). It is a module of the makiba crate (`src/lib.rs`, line 14). Its declared test is `tests/screen_model.rs` (screen.md line 860).
- **The words are carried in the binary.** The wording tables are `roles/locale/screen/en.tsv` and `ja.tsv`, "carried in the binary" (screen.md line 860). A key missing from the chosen language falls back to English, and a key missing from both is shown by its own name (`src/screen.rs`, lines 80 to 86).
- **Nothing calls the model yet.** "Nothing calls it yet: the frame (step 2) waits for probe P17" (screen.md line 860). That line is out of date on P17, which ran on 2026-11-26 (2.3); the frame now waits, in the writer's reading, on the owner's word of where it runs (question L2) *(judgment: P17's outcome is recorded; that the owner must still confirm it is this note's proposal)*. The model has three entry points: `screen::model`, `screen::history(events, words)` for one task's history, gathered with `makiba events --json --after <id> --task <task>` (screen.md line 866), and `screen::confirmed(control, typed)`, which gives a gated line only when the typed id matches (screen.md line 870). No verb prints the model: `src/cli.rs` has no `screen` verb (grep for `screen` in `src/cli.rs` finds only a comment at line 348 about a worker's terminal).
- **The model leaves the layout to the frame.** "Not in the model: the layout, the top line's widths, the filter by project, the selected view and 'asked by you N min ago'. These belong to the frame" (screen.md line 876).
- **The frame is step 2 of the build order**: "The frame chosen in step 0 (the page behind `makiba screen`, or the app's), read-only" (screen.md section 7, line 719).

### 2.2 What the decision of Issue 713 says about the frame

- The conversation region is a panel at the foot of the centre column; it shows the secretary's terminal and nothing else (screen.md section 3.4, line 463).
- "What the screen holds: only the line. [...] The panel itself, the terminal at half or whole, can be left to the frame: in herdr-app, a pane of the app that shows the secretary's terminal under the screen's region. The screen asks the frame to open, resize or close it, and is told when the frame closed it. The note is written so that either the screen or the frame may draw the panel" (screen.md line 504).
- The way back from the terminal by keyboard is the frame's: "In herdr-app it is the pane's own keys for moving the focus between panes [...] A frame that has no such key cannot hold the panel" (screen.md line 506).
- Opening the panel moves nothing outside the centre column: "'Failures' in the right column does not move, and neither does anything else outside the centre column (the sidebar, the top line, the band of the whole organization)" (screen.md section 3.4, "Open", line 482).

### 2.3 What makiba's record says about herdr-app's mods

- **Where the screen runs is still written as not decided** (screen.md section 5, line 660), and "What makiba ships" in herdr-app is "Whatever the app loads; not known" (screen.md line 667).
- **Probe P17 measured it on 2026-11-26** (probes.md P17, line 434; result `docs/design/probes/p17-issue-404.md`): M1 yes (an addition of herdr-app ran `makiba status --json` on the base and showed it refreshed), M2 yes by `extension` (the addition ran a person's verb, recorded as actor `person`), M3 no ("an addition of herdr-app has no web view").
- **By the rule of screen.md section 5**, "M1 passes and M3 does not: the screen is built for the app; the page is not built" (screen.md line 682). screen-acts.md names this outcome B and records the person's decision of 2026-11-27 that the screen stays read-only (screen-acts.md section 3, "The measured outcome: B", lines 47 to 53).
- **What a mod is** (probes.md line 434, M4): "an addition is a folder of `mod.json` and `main.js` in the app's `mods/` folder, checked with `herdr-app check`". It is started by a click, the command palette or `keys.json`, and also by another local program through `herdr-app do` (`docs/design/probes/p17-issue-404.md`, line 3).
- **The one mod makiba holds is P17's trial**, kept as a probe tool: `scripts/probes/p17-addition/makiba-p17/` with `mod.json` and `main.js`, "a probe tool, not part of makiba" (`scripts/probes/p17-addition/README.md`, line 3). It is installed by copying the folder into `<app home>/mods/` and checking it with `herdr-app check` (README lines 12 and 13). Its `main.js` is JavaScript that imports `gpui-kit`, `gpui-base` and `herdr` (`main.js`, lines 7 to 9) and runs `makiba` through `exec` (README line 20). Its `mod.json` declares a dock place, a size and a palette command that opens it with `pane.split` (`mod.json`, lines 1 to 7). It was checked in this repository "for syntax only (`node --check`)" (README line 40).
- **A mod cannot read makiba's records directly**: "a herdr mod cannot read the records, so a screen over them [...] is built on `makiba status` or its own reader" (plan.md section 7 table, line 264).
- **makiba pins herdr-core, not herdr-app**: the base's version is "pinned to one patch release" (plan.md line 244). P17 ran on herdr-app 0.1.18 (probes.md line 434). makiba's record states no pin or supported range for herdr-app (grep over `docs/`; **not established** whether one is needed).
- **No agent may run herdr-app or touch its folder.** The worker's settings deny `Bash(herdr-app:*)` and `Read`/`Edit` of `~/.config/herdr-app/**`, and the sandbox denies reading that folder (`roles/worker/settings.json`, lines 6, 9, 10 and 96). This is line L-N1, "No agent writes the base's trusted code" (`docs/design/lines/L-N1.md`, line 3), and L-N9 (`docs/design/lines/L-N9.md`, line 3). So a worker can write a mod's files in a repository, but cannot run `herdr-app check`, install it or see it run; only the person can.
- **The earlier herdr-app mod notes were not carried** from claude-org-ja: "drop as features (they were notes, with no code); keep as history" (not-carried.md N29, lines 244 to 249).
- **Not established from makiba's record**: whether a mod can split a pane *inside* its own region (under a chosen column of its own layout) or only beside or under the whole mod; which `pane.split` directions exist (P17's mod uses `"direction": "right"`, `mod.json` line 5); whether a mod can be told that the person closed a pane; and how herdr-app versions its mod API. Each needs herdr-app's own code or documentation.

### 2.4 The three Issues as makiba's record shows them

The Issue bodies of 712, 721 and 722 are on GitHub and could not be read here. What each Issue asks is taken from the secretary's brief *(brief)*: 712 asks for a screen word for `goal_clause_unreadable` in `roles/locale/screen/*.tsv`, with the owner's wording; 721 and 722 are the screen model's band and the conversation panel frame, follow-ups of 713. The placement of each below (model, words or frame) is therefore provisional *(judgment)*, and the choice of section 4 is to be checked against the bodies before any Issue moves (5.1, step 12). What the repository shows:

- **712, a screen word for `goal_clause_unreadable`.** The model maps six `left_out` kinds to words and returns the record name for any other kind (`src/screen.rs`, `notready_words`, lines 999 to 1009). `goal_clause_unreadable` is a `left_out` kind (spec.md line 862), so today the screen would show the bare record name, against the rule that none of makiba's own terms reach a view (screen.md section 7, step 1, line 718). If the brief is right, the work is a key in `roles/locale/screen/*.tsv` and one arm in `notready_words`: makiba code *(judgment)*.
- **A second kind with no word: `built_by_merged_pr`.** The triage writes the `left_out` kind `built_by_merged_pr` (`src/daemon/triage.rs`, line 748), and `notready_words` has no arm for it either (`src/screen.rs`, lines 999 to 1009), so it too would reach the screen as its record name. Whether Issue 712 covers it is **not established** (its body); question W5 asks for its word so that both can go in one change *(judgment)*.
- **721, the screen model's band.** The band of the whole organization is decided (screen.md section 2, round 5, line 74 and the bullet after it; the region table, line 89). Its word `band.whole` is in the wording table of 2.4 (screen.md line 262) but in neither `.tsv` file (grep for `^band` in `roles/locale/screen/`). If the brief is right, the band is the model's work (which rows it holds, at most two lines, "and N more"): makiba code *(judgment)*.
- **722, the conversation panel frame.** By screen.md line 504, the line and its states are the screen's, and the panel can be the frame's pane. The words `conv.*` of the line are in the table of 2.4 (screen.md lines 250 to 261) and in neither `.tsv` file (grep for `^conv` in `roles/locale/screen/`). Whether Issue 722's body asks for the model's line, the frame's pane or both is **not established**: it needs the Issue's body.
- **Cross-repository dependencies are read by their state** (Issue 1160; this limit stood until then). A dependency line naming an Issue of another repository is looked up with `gh issue view` (spec.md section 5.8): closed is met, open holds the candidate, and only a failed lookup leaves it out as `dependency_unreadable`. So an Issue in a screen repository can write `Depends on suisya-systems/makiba#N` and be taken by a range once that Issue is closed.

### 2.5 What registering a repository takes (makiba's docs)

- `makiba project <slug> <OWNER/NAME> [--hosts <hosts>]` registers a project and has `makibad` clone it. The secretary may name only a repository whose owner is in `allowed_repo_owners`; the person may name any. Only the person may give `--hosts` (`docs/design/spec/verbs/project.md`, line 3).
- `allowed_repo_owners` is the organization's comma list, set by the person with `makiba config set` (`docs/design/spec/verbs/config.md`, line 3). The self-hosting run allowed the owner `suisya-systems` at its `register` stage (`docs/runbooks/self-hosting.md`, line 45). A `set` stores the list as given, so adding an owner means typing the whole list (config.md line 3: "a comma list [...] stored as a `config_set` event") *(judgment: read as a replacement, not an append)*.
- A project's `network_hosts`, `required_checks` and `artifact_language` are set by the person with `makiba config set <key> --project <slug> ...` (config.md line 3; `artifact_language` defaults to `en`, spec.md line 960).
- The goal ledger is the operator's file at `<goals>/<owner>/<repo>.md`, placed with the verb `goal` (`docs/design/spec/verbs/goal.md`, line 3); "no repository holds a copy (Issue 706)" (`docs/runbooks/self-hosting.md`, line 33). The secretary drafts it with the skill `goal-setup` and places it "only when the person, in their own terminal line, says to place this draft" (`skills/goal-setup/SKILL.md`, lines 50 and 52).
- An Issue names its clause in a `## Goal clause` section as one list line `- G<number> <heading>` from its project's ledger; a `## Goal clause` section without that line leaves the Issue out as `goal_clause_unreadable` (`skills/issue/SKILL.md`, line 22). An Issue with no such section at all stays a candidate, ordered as naming none (`src/work_discovery/goals.rs`, lines 279 and 369 to 370).
- **makibad's merge gate is the organization's, not a project's.** `merge_approval_mode` is set once, from `makibad`'s environment (config.md line 3: "not stored [...] their environment variables set them"). Under `acceptance`, a pull request with no test commit is `no_manifest`, "allowed under `merge_approval_mode` `human`, and under `acceptance` only when every changed path is Markdown or under `docs/`" (`docs/design/spec/verbs/gate.md`, line 3). A range's approval names the mode it was shown, and a mode `makibad` no longer has is `stale` (screen-acts.md section 5, the paragraph after the table).
- A range is proposed with `makiba range propose --project <slug> --issues <n,n> ...` and approved by the person's key only, with `--read` and `--mode` (`docs/design/spec/verbs/range.md`, line 3).
- No verb unregisters a project (`docs/runbooks/self-hosting.md`, line 11).
- One repository can be registered by several projects (Issue 415; screen.md line 3, "After Issue 415"); the goal ledger is per repository, not per project (goal.md line 3, `<goals>/<owner>/<repo>.md`).

## 3. The options

### A. Everything in the makiba repository

The model and words stay where they are; the frame, a herdr-app mod, is a folder in the makiba repository (for example `herdr-app/makiba-screen/`, as P17's trial sits under `scripts/probes/`).

- For: one pull request can change the model and the frame together; makiba's ledger and gate already serve it; there is a precedent (P17's mod).
- Against: the mod is not part of the one binary that goal G10 names ("It installs as one binary", `tools/build_issues.py`, line 21), so makiba would ship two things from one repository *(judgment)*, and it is installed by the person by hand either way (2.3). makiba's checks are a Rust test suite; the mod would have no test of its own there beyond a syntax check (README line 40) *(judgment)*. It ties a herdr-app version, which makiba does not pin, to makiba's release *(judgment)*. It is the opposite of the owner's reading of the screen as the mod side of herdr-app.

### B. Everything in a repository of its own

The model, the words and the frame all leave makiba.

- Against, and decisive *(judgment)*: the model is a Rust module of the makiba crate with its test there (2.1), and the mod is JavaScript that can reach makiba only by running `makiba` (2.3). Moving the model out would mean rewriting it in the mod's language or shipping a second binary, and the screen's read rules ("the screen states nothing `makibad` could state", screen.md section 6, line 709) would then be held in two languages. Issues 712 and 721 are model and word work (2.4), so they would move with nothing to build on.

### C. Split: the model and words stay in makiba; the frame is a repository of its own (recommended)

- makiba keeps `src/screen.rs`, `roles/locale/screen/*.tsv`, the read surface and their tests. Issues 712 and 721 stay in makiba.
- A new repository holds the herdr-app mod: `mod.json`, `main.js`, its install notes, and the pane of the conversation panel (the frame's half of Issue 722).
- The contract between them is a makiba verb (for example `makiba screen`) that gives, as JSON, each of the model's three entry points (2.1): the model of the current status, one task's history, and the gated line of a typed confirmation (the frame passes the control it showed and the typed text, and gets the line or nothing). The screen's language is chosen by the frame's switch (screen.md section 6, row F) and passed with each call *(judgment)*. No such verb exists (2.1); it is a new makiba Issue *(judgment: without it the mod would re-implement the model, the history and the confirmation rule in its own language, and the screen's rules would be held twice)*.
- The JSON shape is the interface between two repositories that cannot name each other's Issues as dependencies (2.4). It needs a version the mod checks, so that a mod older or newer than the installed `makiba` says so instead of drawing wrong *(judgment; how it is versioned is **not established** and is part of the verb's Issue)*.
- The contract stays read-only. Under P17's outcome B the person decided that the screen does not act (screen-acts.md section 3, "The measured outcome: B", line 51): each control shows a line for the person to type, and no line carries `--via` (screen.md line 870). The argument vectors and the mark `--via screen` of screen-acts.md sections 2 and 4 belong to outcome A only and are not part of this contract.

### D. A second project on the makiba repository

Register a project `screen` on `suisya-systems/makiba` beside `makiba` (Issue 415 allows it, 2.5). It gives the screen its own filter, network hosts and ranges, but shares the repository's Issues and its one goal ledger (2.5), so it separates nothing the owner asked to separate *(judgment)*. Not recommended; listed because it is the one form makiba already supports with no new repository.

## 4. The recommendation

**Option C.** Reasons:

1. The decision of Issue 713 already draws the line at the same place: the screen holds the line, and the panel can be the frame's pane (screen.md line 504). The frame side is the part that is specific to herdr-app.
2. The two halves differ in language, runtime, install and check: the model is Rust in the one binary with a declared test (2.1); a mod is a folder of `mod.json` and `main.js` installed into the app's `mods/` and checked with `herdr-app check` on the person's machine (2.3).
3. Workers cannot run or install a mod (`roles/worker/settings.json`, lines 6, 9, 10 and 96), so the mod's repository needs the person's hand for every real check in any option; keeping it apart keeps makiba's own gate free of a check only the person can run *(judgment)*.
4. It matches the owner's reading that the screen's frame is the mod side of herdr-app.

What C costs: one more repository to register, a ledger to place, and an order between two repositories that the range reader did not follow when this was written (2.4: a cross-repository dependency was `dependency_unreadable`), so the order was held by the order of ranges, not by `Depends on` lines *(judgment)*. Since Issue 1160 the range reader follows it: a `Depends on <owner>/<name>#<n>` line holds the order.

## 5. The steps

Legend: every step carries one mark, the one who does it. **owner** (a decision of the owner, given in words), **owner-GitHub** (the owner's GitHub account or settings), **owner-key** (the owner's approval key, used through `makiba` in the person's login shell: `approval-key` is "Person only; runs locally", `docs/design/spec/verbs/approval-key.md`, line 3), **person** (typed in the person's login shell with the person key), **person-screen** (on the machine where herdr-app runs), **secretary** (through the door's tools), **worker** (a task of a range, ending in a pull request).

### 5.1 Under option C (recommended)

1. **owner**: decide the repository's name and owner (question W4), the frame (question L2) and the merge question G1 below.
2. **owner-GitHub**: create the repository with a default branch, and the branch protection and required checks the owner wants. A grep of `docs/` for a procedure that sets up a new repository's GitHub settings finds none *(judgment from that search)*; makiba's own `main` requires `tests`, `lint`, `real-base` and `acceptance` (acceptance-approval.md section 1.1).
3. **owner-key**, only if the answer to G1 puts makiba's `acceptance` job in the new repository: `makiba approval-key` prints the line for `.github/acceptance-approvers` (`--make` first creates the key; approval-key.md line 3).
4. **owner-GitHub**, same condition: commit that line as `.github/acceptance-approvers` on the new repository's default branch, since the signers are read from the base (`docs/acceptance-check.md`, line 55), and wire the job as "In CI" says (`docs/acceptance-check.md`, line 65). What the job would check in a repository with no Rust suite is **not established**.
5. **person**: `makiba config get allowed_repo_owners`, and check that the owner of step 1 is listed (config.md line 3).
6. **person**, only if it is not: `makiba config set allowed_repo_owners <every owner already listed>,<the new owner>` (config.md line 3).
7. **person**: `makiba project <slug> <OWNER/NAME> [--hosts <hosts>]` (project.md line 3; the secretary may run it through its tool once the owner is allowed, without `--hosts`). `makiba status` then lists the project (`docs/design/spec/verbs/status.md`, line 3). A mod imports what the app provides (`main.js`, lines 7 to 9), so it may need no network host *(judgment; not established until the first task)*.
8. **person**, optional: `makiba config set required_checks --project <slug> <checks>` to match step 2, and `makiba config set artifact_language --project <slug> <code>` if not `en` (config.md line 3; spec.md line 960).
9. **secretary**: run the `goal-setup` skill with the person for `<OWNER/NAME>`: three to five clauses proposed as states, asked one at a time, checked with the `goal` tool (SKILL.md sections 4 to 7). A clause such as "the person reads the organization's state and answers from herdr-app without a terminal command" is a candidate *(judgment; the clauses are the person's)*.
10. **person**: say, in their own terminal line, to place the checked draft (SKILL.md line 50). The secretary's `goal` tool then writes `<goals>/<owner>/<repo>.md` (goal.md line 3).
11. **secretary**: open the makiba Issue for the verb of section 3, C (the model, the history, the confirmation, as JSON with a version). Issues 712 and 721 stay in makiba, each naming a clause of makiba's ledger under `## Goal clause` (SKILL.md line 22).
12. **secretary**: read the bodies of Issues 712, 721 and 722 before any Issue moves or is put in a range, and check this note's placement of each (2.4) against them: whether 712 and 721 are model and word work, whether 712 covers `built_by_merged_pr` (W5; if not, open its own Issue in makiba), and what 722 asks. If 722 holds model work (the line's states from `terminals[]` and `pending[]`, screen.md line 465 onward) and frame work (the pane), write the split: the model half as a makiba Issue, the frame half as an Issue for the new repository, with `suisya-systems/makiba#N` for every makiba reference, a `## Goal clause` line of the new ledger, and no `Depends on` line naming a makiba Issue (spec.md line 509).
13. **owner-GitHub**: move the frame half, either by GitHub's Issue transfer (a GitHub feature; makiba's docs say nothing of it, and what it keeps and needs is **not established** here) or by closing it in makiba with a link while the secretary opens it anew in the new repository.
14. **secretary**: propose makiba's range first: `makiba range propose --project makiba --issues <712>,<721>,<the verb's Issue>[,<722's model half>] ...` (range.md line 3).
15. **person**: `makiba range approve <id> --read <read id> --mode <mode>`, with the mode `makibad` runs under (range.md line 3; screen-acts.md section 5).
16. **worker**: each task of the range ends in a pull request through makibad's gate (2.5, the gate).
17. **person**, after makiba's range has landed: install the `makiba` that holds the new verb on the base's machine, the one the mod runs (P17's mod runs `makiba` by its absolute path there, README line 20), and check with that binary that the verb answers with the interface version the frame expects. Landing a pull request installs nothing; how makiba is installed is in `docs/installing.md` *(judgment: the check's form comes with the verb's Issue)*.
18. **secretary**: propose the new repository's range, `makiba range propose --project <slug> --issues <its Issues> ...` (range.md line 3).
19. **person**: approve it as in step 15.
20. **person-screen**: for each mod pull request, copy the mod's folder into `<app home>/mods/<mod>/`, run `herdr-app check <app home>/mods/<mod>` (it must exit 0), and try it, as P17's README says for its trial (README lines 12 to 14 and 40). No worker can do this step (2.3).
21. **worker** (a document task in makiba): once the owner decides L2, record in screen.md section 5 that the frame is herdr-app (P17 outcome B), and add to `docs/runbooks/herdr-app.md` the mod's repository and how it is installed.

### 5.2 Under option A

1. **owner**: decide L2 and G1.
2. **secretary**: keep Issues 712, 721 and 722 in makiba, each naming a clause of makiba's ledger under `## Goal clause` (SKILL.md line 22), and open the verb's Issue as in 5.1, step 11. Nothing is registered and no ledger is placed.
3. **secretary**: `makiba range propose --project makiba --issues 712,721,<the verb's Issue>,722 ...` (range.md line 3).
4. **person**: `makiba range approve <id> --read <read id> --mode <mode>` (range.md line 3).
5. **person-screen**: the check of each mod change, as 5.1, step 20.
6. **worker**: the documents, as 5.1, step 21, naming the mod's folder in this repository.

### 5.3 Under option B (all three Issues in the new repository)

Not recommended (section 3, B), but the route, if the owner takes it:

1. Steps 1 to 10 of 5.1, each with its mark: the repository, the owner allowed, the project registered, its ledger placed.
2. **owner**: decide how the model reaches the mod: written again in the mod's language, or carried by a second program. Both are new design work outside today's record *(judgment)*. `src/screen.rs`, `tests/screen_model.rs` and `roles/locale/screen/*.tsv` would then leave makiba (2.1), by a makiba Issue of its own.
3. **secretary**: write the three Issues for the new repository, with new numbers, `suisya-systems/makiba#N` for every makiba reference, a `## Goal clause` line of the new ledger (SKILL.md line 22), and no `Depends on` line naming a makiba Issue (spec.md line 509).
4. **owner-GitHub**: move 712, 721 and 722, by transfer or by close and open anew, as 5.1, step 13.
5. **secretary**: `makiba range propose --project <slug> --issues <the new numbers> ...` (range.md line 3).
6. **person**: `makiba range approve <id> --read <read id> --mode <mode>` (range.md line 3).
7. **person-screen**: as 5.1, step 20.
8. **worker**: as 5.1, step 21, and screen.md section 11 rewritten to say the model left.

### 5.4 Under option D

1. **person**: `makiba project screen suisya-systems/makiba` (project.md line 3). No ledger is placed: the repository's one ledger serves both projects (goal.md line 3).
2. Then 5.2, steps 2 to 6, with `--project screen` in the ranges.

## 6. Questions for the owner on words and layout

Each with options and a recommendation. Words W1 to W3 and W5 go into `roles/locale/screen/en.tsv` and `ja.tsv`; the owner gives the Japanese, as for the earlier words (screen.md line 872: "in English only until the owner gives their Japanese").

**W1. The word for `goal_clause_unreadable` (Issue 712).** It sits in "Not ready yet" beside "A line naming what it waits for names no Issue" (`notready.unreadable`, `en.tsv` line 52). None of makiba's own terms (range, run, place, stage, scan, belt, anomaly, dispatch, launch, brief) may appear (screen.md line 718). What the kind means: the Issue's `Goal clause` section holds no list line `- G<n> ...` whose number can be read (`src/work_discovery/goals.rs`, lines 271 to 279). It is not the case of a readable clause the ledger does not have: that Issue stays a candidate, ordered as naming none, with a signal (`goals.rs`, lines 369 to 379). The word must not suggest the second case.

| Option | English |
| --- | --- |
| a | Its goal line is not written in a form that can be read |
| b | It names its goal in a line that cannot be read |
| c | No goal line can be read |

The Japanese is the owner's to give, as for the earlier words. This note cannot propose it: `tools/check_language.py` refuses Japanese text under `docs/`, and of the screen's files only `roles/locale/` is allowed (`tools/language-allowlist.txt`).

Recommendation: **a**. It says what is wrong with the Issue and where (its goal line is malformed or missing), as `notready.unreadable` does for its dependency line; it does not claim the goal is unknown to the ledger; and it is not confused with `notready.goals_error` ("The project's goals cannot be read", `en.tsv` line 49), which is about the ledger *(judgment)*. Key: `notready.goal_unreadable`.

**W2. The Japanese of `notready.unreadable`.** It is in `en.tsv` (line 52) and not in `ja.tsv` (lines 43 to 48 hold the other `notready.*` keys), so a Japanese screen shows it in English (`src/screen.rs`, lines 80 to 86). Options: (a) the owner gives a Japanese that renders the English literally (the line naming what it waits for names no Issue); (b) a shorter Japanese saying only that the dependency is not written in a form that can be read; (c) leave it in English. Recommendation: **a**, which keeps W1 and this word parallel *(judgment)*.

**W5. The word for `built_by_merged_pr`.** The kind is written when a merged pull request of the repository (one of its last 100, or one found by a search by the Issue's number, Issues 783 and 1071) names the Issue as built, in its title or with a closing keyword, "for the secretary to close" (belt.md line 28; `src/daemon/triage.rs`, line 748). It is a reading of names, not a proof that the work is done *(judgment)*. Options: (a) "A merged pull request names it as built"; (b) "Already built; waits to be closed"; (c) "Looks finished". Recommendation: **a**: it says what was seen and claims no more, as the line of `conv.sent` claims no more than what the read shows (screen.md line 465 onward) *(judgment)*. Key: `notready.built`.

**G1. How the frame's pull requests land.** Not a word or a layout, but 5.1, steps 3, 4 and 16 depend on it. makibad's gate and its mode are the organization's (2.5). Under `acceptance`, a mod pull request with no test commit is refused unless it changes only Markdown or `docs/` (gate.md line 3); under `human`, the person approves each merge. Which mode the organization runs today is not in this repository (**not established**). Options: (a) the frame's pull requests carry a test commit and an acceptance check of their own, which needs a design for a JavaScript mod (5.1, step 4); (b) the person merges the frame's pull requests by hand after trying them (5.1, step 20), which makibad records as a merge by hand outside its gate (spec.md section 5.8, line 397); (c) the organization runs under `human`. Recommendation: **b** for the first frame, since no worker can run the mod and the person tries every change anyway; then (a) once a check that runs without herdr-app exists *(judgment)*.

**W3. The Japanese of the band and the conversation line (Issues 721, 722).** `band.whole` and the `conv.*` keys (screen.md lines 250 to 262) are in neither `.tsv`. Options: (a) the owner gives them in one pass before Issues 721 and 722 are dispatched; (b) they ship in English and the owner gives the Japanese afterwards, as for section 11's list. Recommendation: **a**: the conversation's line is always seen (screen.md line 23, "the conversation (since 2026-11-29 its line, folded, 3.4)"), and the band is shown under every filter whenever a fault of the whole organization exists, with no band otherwise (screen.md line 77), so English words there would be seen at once on a Japanese screen in exactly the moments that matter *(judgment)*.

**W4. The name of the frame's repository and of the mod.** The person meets the mod by the title of its palette entry, which is free text in `mod.json` (P17's reads "makiba P17: open beside the focused terminal", `mod.json` line 5); the folder's name is the mod's name in `herdr-app check` and `pane.split` (README line 13; `mod.json` line 5, `"mod": "makiba-p17"`). Keeping the repository, the folder and the title on one name is the writer's proposal *(judgment)*. Options: (a) `makiba-screen` for both; (b) `makiba-herdr-app`, naming the frame; (c) another name. Recommendation: **a**: the person sees "the screen", and the herdr-app part is where it runs, which may change (screen.md section 5 kept the page as an alternative) *(judgment)*.

**L1. Where the conversation pane goes if herdr-app cannot put it inside the centre column.** The decision puts the panel at the foot of the centre column and moves nothing outside it (screen.md line 482). Whether a mod can split a pane under one column of its own layout is **not established** (2.3). Options:

| Option | What the person sees | What it gives up |
| --- | --- | --- |
| a | The pane under the whole screen, full width, at the two sizes of 3.4 | The sidebar and the right column shrink with the centre, against "nothing outside the centre column moves" |
| b | The screen as three mod panels (left, centre, right) with the pane under the centre one | Depends on herdr-app placing panels side by side and keeping them aligned; **not established** |
| c | The screen draws the panel itself, holding the terminal in its own region | Needs a terminal view inside a mod; **not established**, and screen.md line 504 allows it |

Recommendation: measure first, with a short probe on the person's machine in the form of P17 (which pane directions exist, whether a pane can sit under a mod's column, whether the mod is told the pane was closed, and the keys back out of the pane, screen.md line 506). If only a works, take a and record it as a change of section 3.4, since a and the decided layout differ only in the side columns' height *(judgment)*. b and c are taken only if the probe shows them.

**L2. Where the screen runs, written down.** screen.md section 5 still says "Not decided" (line 660), though P17's outcome B gives "the screen is built for the app" by section 5's own rule (line 682). Options: (a) the owner records herdr-app as the frame now, and section 5 is updated; (b) keep the page of 127.0.0.1 open as a second frame. Recommendation: **a**. Option C builds the frame for herdr-app, so it rests on this word *(judgment)*; and the page would need a listener, while screen-acts.md section 3 says "Under every outcome no new listener is built".

## 7. What is not established

- That `M7-3` in `issues/` is GitHub's Issue 52 (section 1).
- The bodies of Issues 712, 721 and 722, in particular whether 722 is model work, frame work or both (2.4).
- herdr-app's mod API beyond what P17 used: pane directions, a pane inside a mod's layout, a close notice from the app to the mod, a terminal view inside a mod, versioning of the API (2.3).
- Whether makiba needs a supported range for herdr-app's version, as it has a pin for herdr-core (2.3).
- What an `acceptance` check would hold in a repository with no Rust suite, and which `merge_approval_mode` the organization runs today (5.1, steps 3 and 4; G1).
- How the JSON given by the model's verb is versioned between makiba and the frame's repository (section 3, C).
- Whether the new repository's workers need any network host (5.1, step 7).
- What GitHub's Issue transfer keeps and requires (5.1, step 13).
- Whether Issue 712 covers `built_by_merged_pr` too (2.4, W5).
- The owner's decision of 2026-11-30 and the content of Issues 712, 721 and 722 are known here only from the secretary's brief (sections 1 and 2.4).
