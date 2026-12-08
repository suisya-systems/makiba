# The screen: where the person puts work in, watches it and answers

Status: design note for Issue 169, 2026-11-22; redrawn twice on 2026-11-23 after the owner's readings (what each place does when it is full, 2.1; the language and light or dark, 2.2; what is always seen and what is behind a tab, 2; the centre as a judgement of the present, 2.3; the words on the screen, 2.4; who is handling what went wrong and what can be done, 4.1). Refined on 2026-11-24 for Issue 394 against what the read surface gives today: a visual system (2.5), an inventory of every part against `makiba status --json` and `makiba events --json` (3.5), a fixture of the read surface ([screen-fixture/](screen-fixture/)), the drawing redrawn from that fixture only, the gaps of section 6 brought up to date, and the questions left to the owner (section 9). Nothing is built. The drawing is [screen-draft.html](screen-draft.html): a static page with no script, no request and no font fetched, every value read off the fixture, a missing field drawn as a dashed box that names it; open it in a browser 1440 px wide or wider. Redrawn three times the same day (rounds 2, 3 and 4, section 2) after the owner's readings. It holds the fixture's day with four repositories: light at 1440 × 900 with all repositories shown, dark with the repository loom selected (the screen filtered to it), the narrow width (1024 × 720), nine panels (the views "Pull requests" and "Failures" over every repository, "Issues to start" filtered to loom, "Issues to start" filtered to harbor-site, a project that shares its repository with harbor, a proposal to approve, "One-off tasks", "Task history", the third question, and the empty, loading, error and stale states), and the visual system in both themes. The owner agrees to the drawing before any code (the Issue). Read beside [belt.md](belt.md) (sections 1 and 7), [spec.md](spec.md) (section 12, the read surface) and the runbook [herdr-app.md](../runbooks/herdr-app.md). A design review (one round) was folded in: the repository in every match and request (3.1, 4), the brief head in the approval (3.1), a failed run told from a suspended one (3.3), concluded pull request watches (3.3), approving the read that was shown (4), the language (2) and the truncated scan (3.1). Extended on 2026-11-26 for Issue 415: a repository registered by several projects (section 2, "After Issue 415"; 3.1; 3.5; section 4), with a fifth project `harbor-site` on the repository of `harbor` in the fixture and a panel of the drawing filtered to it.

Two things are not decided here and stop the code: the drawing needs the owner's agreement, and where the screen runs needs a measurement on the owner's machine (section 5). A third is a boundary: the screen acting with the person key (section 4). Where the screen runs was decided on 2026-11-30: in herdr-app, as a mod of its own repository (section 5); the frame reads the model through the read-only verb `makiba screen` of Issue 939, which is built.

**The owner's agreement (2026-11-27, through the secretary).** The person agreed to the drawing as [screen-draft.html](screen-draft.html) stands after Issue 415 (draft 7), after reading a Japanese rendering of it. Nine words the drawing uses that this note does not define go to Issue 566. With the agreement the person approved step 1 of section 7, the model only (no page, no acting); it is built (section 11).

**The conversation region (2026-11-29, Issue 713).** The owner decided the conversation region in one place, section 3.4, and three further points (section 2, round 5): the top line shows totals only, the whole organization's faults go in a band at the top, and the secretary's line is stronger. The statements of sections 1, 2 and 2.1 that it replaces are marked "replaced 2026-11-29". The drawing is redrawn as draft 8. Its three pictures carry the band, the totals-only top line and the stronger line. Pictures 4 and 5 show the conversation open at half and at the whole column. A panel shows the line in each of its states: ordinary, waiting for your input, sent, with no terminal, and with no secretary recorded. The owner agrees to draft 8 before it is built.

## 1. What the owner decided (2026-11-22)

Taken from the Issue's comments; they replace the first list in its body.

| Decision | In this note |
| --- | --- |
| The screen is where work is put in, watched and answered, in that order of weight. The conversation with the secretary is at its centre. | Section 2: three columns, the conversation in the middle and the widest. Replaced 2026-11-29 (3.4): the centre column is the widest and leads, and the conversation is a panel at its foot, folded to one line until the person opens it. |
| Put in: the conversation; a range handed to the belt (start, pause, end); the next candidates with "ask for this"; every Issue that could go in now, and for the others why not. | Left column. |
| Watch: the belt (what flows, what stopped and why, the budget); the whole range as one list in a stable order; what went wrong; the runs, stopped ones first. One step further in: pull requests, the trail of one run. | Right column. |
| Answer: what waits for the person with its background, what each answer does and the recommendation; one entry large, several as a list. | Over the conversation. Since 2026-11-29: at the top of the centre, over the selected view and the conversation's line (3.4). |
| Not in the first version: a notification that calls the person; the organization's own state (capacity, versions). | Left out. The dispatcher's heartbeat stays: a silent dispatcher is "what went wrong", not the organization's description. |
| herdr-app is the first candidate for where it runs, fixed only after a measurement. | Section 5. |
| 2026-11-23: not everything on one screen. Always seen: the counts and whether `makibad` is alive, the questions waiting, what failed, the conversation (since 2026-11-29 its line, folded, 3.4), the range's band with its counts and the runs in work, the first few candidates. Behind tabs: what cannot go in yet, the range's brief whole, the range's every item, the runs outside the range, the pull requests, the progress of one task. A tab's heading shows its count and turns amber or red with what is behind it. | Section 2. |
| 2026-11-23: the conversation in the centre is a judgement of the present; each part is built as a region of its own so that rearranging stays cheap, and no mechanism to rearrange is built. | Section 2.3. |

## 2. The layout

One screen, but not everything on it at once (the owner, 2026-11-23): what changes little or need not always be seen is one step in, behind tabs. A top line and three columns.

**Round 2 of the layout (Issue 394, the owner's reading of 2026-11-24).** The first drawing of Issue 394 was read and sent back: the black terminal box took the best place while showing nothing; there was so much red that what is really urgent could not be told; the shelf "More" was a pile of buttons in which a switch could not be told from a state; the text was small and cut in many places, and the three columns had one density, so nothing led; boxes inside boxes, rounded badges and coloured tags made it look dated. The owner asked for structure shown by whitespace and the weight of the type, in the direction of today's issue trackers and code hosts (a direction, not a copy). Where this paragraph and the tables below differ, this paragraph holds; the regions themselves (2.3) and what they read (section 3) do not change.

- **Left: a sidebar that only navigates** (248 px, on `bg`). Under "Approved work", one entry per range of `ranges[]` (the selected one first, then those with something waiting or failed); under "Views", the former tabs: Failures, Issues to start, One-off tasks, Pull requests, Task history. Every entry has one look: its name, its count on the right in plain figures, and, only when there is something, a second line of words in the state's colour ("3 unattended", "1 needs you · 1 did not start"). The selected entry is a white strip. A switch is therefore always a name in the sidebar, and a state always a sentence under it. "All approved items" and "Instructions" are no longer tabs: selecting a range shows its items, and its instructions are a link in its heading.
- **Centre: what leads.** At the top, what waits for the person: the question itself as the largest text on the screen (20 px), the kind and the task over it in one quiet line, if yes and if no side by side, the recommended one marked by a green rule and the word "recommended", the buttons under them. Under it, the view the sidebar selected, by default the selected range: its heading, its progress as a thin bar of twelve cells with its budget in words beside it, and its items grouped by what they need (needs you, did not start, in review, being worked on), each group a small heading with its count; the finished groups (merged, closed, not started, skipped) are folded into one line of links. This replaces the band and "Active now" of the right column, and the shelf: a view is one step in, as a tab was, but it opens where there is room to read it.
- **The conversation, folded.** Replaced 2026-11-29 by section 3.4, which states the region whole: folded, open at a quarter, half or whole, what gives way, and what opens and closes it. What this bullet said before: one line at the foot of the centre, with the secretary's state and age, how many questions are still with it, and "Open the conversation". The read surface holds no conversation, so the place shows nothing until the screen runs beside the secretary's terminal (section 5); there, opening it gives the terminal the lower half of the centre. This changes the judgement of 2.3 only in size: the conversation stays in the centre, folded until it can show something.
- **Right: watch, narrow** (360 px). "Failures" by degree (4.1 and 2.5): the rows that stopped with nobody on them first, at most two, then a fold line that says what the rest are ("1 waits for your answer · 1 probably ended"); then "Ready to start", three Issues with "Ask to start", and a fold line.
- **Top line.** Plain words with the number in the state's colour and the mark before it ("2 need you", "4 failed · 3 unattended"), no pills; the display switches are words, the chosen one in bold.
- **Narrow (1024 px).** The right column goes; "Failures" and "Issues to start" are reached from the sidebar, whose entries keep their counts and their red or amber words, and the top line keeps both counts.

The question Q4 of section 9 (room for an open tab) is answered by this layout: a view opens in the centre, not under the candidates.

**Round 3 of the layout (Issue 394, the owner's reading of 2026-11-24, entry 38): several repositories at once.** A project has at most one active range (belt.md), so with several projects registered several ranges run at the same time, and Issue and pull-request numbers repeat across repositories. The fixture now holds four projects (three with a range in progress, one with a proposal) and two collisions on purpose (`loom#56` and `quill#56`; the pull requests `loom#127` and `harbor#127`). What changes:

- **References: always `project#N`.** Every Issue and pull request on the screen is written with its project's slug: `loom#56`, `harbor#127`, `atlas#7`, in mono, the slug in ink and the number in grey, whatever the number of projects and whatever the filter. The slug is the name the person gave the project with `makiba project`; it is unique in the organization, short, and exists for a project with no repository recorded too, so one form covers every case (the form `<project>#N` of 3.1 becomes the only form). Two projects may share one repository (Issue 415); the slug still tells them apart, and a row that belongs to both is written as "After Issue 415" below says. `OWNER/NAME` is shown in the heading of a project's view and on hover; a line to type and a message to the secretary still carry `OWNER/NAME#N` (section 4), since GitHub knows no slug. This replaces the rule of 2.1 (`#N` with one project, `OWNER/NAME#N` on a line of its own with more) and withdraws the recommendation of Q2.
- **The sidebar lists repositories first.** "All repositories", then one entry per project in a fixed order by name (an order that never moves under the hand), each with its range's number and status, its tasks used of its budget, and, only when there is something, a line of words: "1 needs you · 3 failed", "needs your approval". Under it, "Views", whose counts are those of the selected repository.
- **Choosing a repository filters the screen.** An entry of the sidebar is a project, so the filter is a project's: a row of a repository shared with another project is under both ("After Issue 415"). Its range is the centre's view, and every list (failures, ready to start, the views of the sidebar) shows that repository only; the region's heading says so ("3 in loom") and one click goes back to all. The top line never filters.
- **"All repositories" is the default view.** One block per repository, in the sidebar's order: its slug, its range's status and progress, at most the two rows that need a look (needs you, did not start, an error), and one quiet line for the rest with "Open". A proposal is a block whose row is "Review the proposal".
- **The top line names where.** Replaced 2026-11-29 (round 5 below): the top line shows the totals only. What this bullet said before: the totals stay, followed by where they are: "3 need you in atlas, loom, quill", "6 failed · loom 3 · harbor 2 · atlas 1 · 5 unattended"; each name filters to that repository. The display switches fold into "Display: English · Light" to leave the line its room (2.1).
- **A failure of the whole organization is never filtered out.** Where it is shown is replaced 2026-11-29 (round 5 below): the band at the top of the screen, not the rows of "Failures" in the right column. That it is never filtered out still holds. What this bullet said before: a row with no project (makibad silent or running an older program than the one installed, the secretary gone or still, a failed scan) is headed "Whole organization" instead of a reference, comes first in "Failures", is counted as "organization N" in the top line, and is shown under every repository's filter ("3 in loom, 1 for all").
- **A failure row has one coloured line.** The kind and who is on it are one sentence: "Did not start · no sign that anyone is on it", in red; the detail and the actions under it are grey or links ("Abandon and close…" is no longer red: the confirmation says what it does).

**After the diff review (round 2 of the review, 2026-11-24).** Three gaps in the layout of rounds 2 to 4, fixed:

- **A repository with two ranges.** A project has at most one active range, but a proposed range may wait beside it, replacing it once approved (`range_proposed.replaces`; a replacing approval ends the old range). The sidebar entry stays one per repository and says so in its state line ("#7 proposed", "needs your approval"); the repository's block in "All repositories" shows the proposal as its first row with "Review the proposal" and "approving it ends #6"; selecting the repository shows the active range, with the proposal as a row above its groups. The fixture holds it: range 7 of `harbor`, proposed to replace range 6.
- **The order things went in is kept.** "All approved items" was a tab with the range's every item in a fixed order (belt.md 7.1); rounds 2 to 4 left only the grouping by need. A range's view now has a switch, "By need · In order": "In order" lists every item in the order it went in, each row changing its mark, never its position (the drawing's panel "In order"). By need stays the default, since it is what calls for the person.
- **What the read surface cannot say is not said.** A notice to the secretary is shown as written ("a notice was written to the secretary", from a `message_sent` of `makibad` on the task), never as told or delivered, which is D of section 6.

**Round 4 (the owner's reading of 2026-11-24, entry 39): no word alone on a line.** The round-3 drawing broke text in odd places: titles in the right column dropped only their last word to a second line ("Keep the last five / releases"), the state lines of the sidebar broke inside a phrase ("1 needs / you"), and the last row of the centre went under the secretary's line. What changes:

- **In the right column the reference is a line of its own** (`harbor#15`, mono), and the title is the next line, whole, at the column's full width; the title, the coloured line and the meta are set with the browser's balanced wrapping (`text-wrap: balance` for titles, `pretty` for running text), so a short last line is avoided where a line must break. The column keeps its 360 px: the centre leads, and the titles of the fixture fit on one line at that width once the reference is off it.
- **A state line under a sidebar entry wraps only between its phrases** ("needs your approval", "1 needs you", "1 failed" are each kept whole; the separator goes with the phrase after it, never at the end of a line).
- **The centre draws only whole rows, above the secretary's line, never under it.** A row or a repository's block that does not fit whole is not drawn in part: the list ends with a fixed strip that names what is below with its state ("Below: quill 1 needs you"; in a repository's view, its groups as links: "In review 3 · Being worked on 1 · Merged 2 …"). The right column does the same: a failure or a candidate that does not fit whole goes into the fold line under it. Nothing is hidden without being named (2.1).
- **A fold line and a coloured line wrap only between phrases** ("1 stuck (loom, 17 h)", "1 waits for you", "1 probably ended"; "Its terminal is gone", "no sign that anyone is on it"), the separator going with the phrase after it.
- **A reference and the word before it stay together** where a sentence ends on one ("pull request loom#131", "Depends on #<n>").
- **Checked on the rendered page, not by eye.** A check run over the drawing as Chromium lays it out finds, for every block of text, its lines from the position of each word, and reports any block of two lines or more with a line that holds a single word. Run on the round-3 drawing it reports 21 such lines, the two titles the owner named among them; on this drawing, over 722 blocks (every value of the fixture that is drawn, in all three pictures and every panel), it reports none. The same run also reports any row, block heading, summary or fold line that crosses the bottom of its list or of the right column, or is drawn under the strip: none. The check is a script run on a copy of the page; the drawing itself still has no script.

**After Issue 415 (2026-11-26): a repository registered by several projects.** A slug names one repository, but nothing stops a second slug on a repository already registered (`src/daemon/project.rs`), for example to work it from another base branch (`projects[].default_branch`). Then a row that knows only its repository could be given the wrong `project#N`, or vanish under the other project's filter. The fixture holds the case: `harbor` and `harbor-site` both register `example-org/harbor`. The rules, computed from each read and kept nowhere else (3.5, "The project of a row"):

- **A row with a task is its task's project's.** A run, an item of a range, a failure of a run, a question with a task, a pull request of a task: the project of the run or of its range, never one found from the repository. Under the other project's filter it is not shown.
- **A row with only a repository is under every project of that repository, and says so.** A ready Issue (`next_work.candidates[]` carries only `repo`) and a pull request of a closed one-off task. Over every repository it is one row, counted once, written with the first of its projects in the sidebar's order and ending its quiet line with "also under harbor-site". Under the filter of one of its projects it is shown, written with that project's slug ("harbor-site#31", "also under harbor"), and counted in that project's numbers. It never vanishes under a filter.
- **A held Issue is one row.** makiba writes a left-out entry once per project of its repository (`src/daemon/triage.rs`); the screen merges entries that have a repository and are equal in repository (case aside), number, kind and reason into one row, so a held Issue is listed once in a view, and a reason of the whole repository ("no goals written") is one row naming both projects. The row's projects are those its entries name together with every project whose `projects[].repo` is that repository: the list keeps at most 100 entries and may cut between two twins, and the row must not vanish under the filter of the project whose entry was cut. An entry with no repository (`no_repository`) is never merged: it is its own row, named by its project.
- **The heading of a project's view names the sharing:** "harbor-site · example-org/harbor, shared with harbor". The sidebar entry itself is unchanged: its second line is only for something to do (round 2).
- **"Ask to start" names the project.** Under a project's filter the fixed sentence is "Please take up OWNER/NAME#N for the project <slug>."; over every repository a shared row offers one choice per project ("Ask to start: for harbor · for harbor-site"). Which base the work starts from stays the secretary's decision (G1).

**Round 5 (the owner's decision of 2026-11-29, Issue 713).** The conversation region is decided in section 3.4. In the same redrawing the owner agreed three more points:

- **The top line shows only the totals: "4 need you", "7 failed · 6 unattended".** No repository names follow them, and nothing in the line is a filter. The breakdown by repository is left to the line under each repository's name in the sidebar ("1 needs you · 3 failed") and to the right column, which counts within the filter ("3 in loom"). One failure was named three times (the top line, the sidebar and the right column), and so much red meant that what is urgent could not be seen. The totals count every row, those of the whole organization included. The two counts stay links to their regions (2.5).
- **Faults of the whole organization go in a band at the top of the screen.** These are the rows headed "Whole organization" (round 3): `makibad` silent or running a program other than the one installed, the secretary gone or still, a failed scan. They are not put in the same rows as the task failures of "Failures" in the right column. The band runs across the whole width under the top line, over the three columns, with one line per fault: the red mark, the heading "Whole organization" (`band.whole`), what it is in the words of `fail.*`, who is on it (4.1) and its actions ("Show the lines to type", "Ask the secretary to look"). It shows at most two lines; more fold into "and N more", which opens the view "Failures". There they are listed first, under their own heading "Whole organization". The band is never filtered out and is shown under every repository's filter. A silent `makibad` keeps the solid red band of the stale state (2.5), which this band then holds. With no fault of the whole organization there is no band, and the columns take its height. The right column's "Failures" then counts task failures only ("6 · 5 unattended"; "3 in loom · 3 unattended").
- **The secretary's line is stronger**: ink on `surface-2` under a strong rule, never faint, and amber while the secretary waits for the person's input (3.4, "Folded").

**Always seen**

| Region | What it holds | Where, and why there |
| --- | --- | --- |
| Top line | The organization's name; "Needs you N"; "Failed N" with "unattended N"; whether `makibad` is alive and the age of the read; the two switches of 2.2. | The two counts are the only things that call for the person. |
| The range | The selected range: its terms in one line, the budget used, pause and end; a proposed range with the read to approve. Every other range of `ranges[]` as a line under it (2.1). | Left, "Put in": putting in is the most frequent act, and reading starts at the left. |
| The first candidates | The first three Issues that could go in now, with "Ask to start", and a line that counts the rest and names the tab that holds them. | Left, under the range. |
| What waits for the person | One entry at a time: a one-line heading, the question once, the background folded (2.1). | Centre, over the conversation: a question arrives in the conversation too (belt.md section 1, "Answer"), so the entry and the conversation it came from are seen together. With nothing waiting, the conversation takes the whole column. Replaced 2026-11-29 (3.4): at the top of the centre. With nothing waiting, the selected view takes its place, and the conversation is its line until it is opened. |
| The conversation | The secretary's terminal, as it is. Since 2026-11-29: the secretary's line, folded; the panel at a quarter, half or whole once the person opens it (3.4). | The foot of the centre (3.4). |
| The band of the whole organization | Only when there is something: each fault of the whole organization, with who is on it and its actions (round 5). | Across the top, under the top line. |
| Failures | Only when there is something. Each row says who is handling it and carries what can be done about it (4.1). Since 2026-11-29 the task failures only; the whole organization's are in the band (round 5). | Right, "Watch", at the top. |
| The range's band | The strip and the count per place (the budget is with the range, on the left). | Right, under "Failures". |
| Active now | The range's items that are neither finished nor waiting to go in: failed to start, waiting for the person, at work, in review; stopped ones first. | Right, the rest of the column. The person decides nothing here (the owner: its purpose is reassurance), so it sits at the side and asks for no click. |

**One step in: the shelf of tabs**, at the lower left, under the first candidates. One tab is open at a time, or none; which one is the screen's own memory.

| Tab | What it holds | Its heading shows |
| --- | --- | --- |
| All approved items | Every item of the range in the order it went in (belt.md 7.1), landed and not yet in included. | The number of items. |
| Issues to start | Every Issue that could go in, in the scan's order, then every one that cannot, with why; then the projects the scan could not rank (3.1). | Both numbers of Issues ("14 · not ready 5"), and the projects apart ("· 1 project unchecked"). |
| One-off tasks | The runs outside any range, stopped ones first. | Their number. |
| Pull requests | Every pull request of a run not closed, failed ones first. | Their number. |
| Task history | The progress of one task from dispatch to now, from the events; opened from any row that names a task, and the tab keeps the last one. | Nothing until a task was opened; then its id. |
| Instructions | The range's brief, whole, as it was approved. | Nothing. |
| Failures | Every row of "Failures" with its state and controls (4.1); it is where "and N more" leads. Not on the shelf while nothing went wrong. | Their number, always red, and how many have nobody acting ("6 · unattended 2"). |

Nothing is hidden silently behind a tab. Each heading carries its count, and it changes colour with what is behind it: **red** when something there failed (a launch, an anomaly, a failed CI), else **amber** when something there waits for the person, else plain; beside the count it says how many, in words ("1 failed", "2 need you"), never as a sign that needs a legend. What waits for the person and what failed are also always seen in their own regions; the heading's colour says where the row is, it is never the only sign.

Rules of the look, which the drawing follows:

- A state is never colour alone: each place has a mark, a word and a colour (`✓ merged`, `□ closed, not merged`, `? needs you`, `● being worked on`, `◆ in review`, `○ not started`, `– skipped`; the words are those of 2.4): the seven places of `ranges[].places`, each drawn, none merged into another. "Did not start" (`!`, red) is not a place: it is an item in work whose stage is `launch_failed`, marked inside the in-work part (3.3).
- Amber means "waits for the person" and nothing else. Red means "went wrong" and nothing else. Green is work that moves or landed. Everything else is ink on paper.
- An empty list says why it is empty (the panel "nothing could go in"): the scan found nothing, failed, or has not run.
- A list of the range never reorders what has been admitted (belt.md 7.1); a row changes its mark, not its position. "Active now" is the one list ordered by need (stopped first); the fixed order is in the tab "All approved items".
- Every time is an age ("6 min") beside the newest read's age in the top line, so an old screen cannot pass for a fresh one. When the heartbeat is old the screen says so over everything and greys what it last read (the panel "the dispatcher is silent").
- Words are the person's, not the record's: "needs you" for `waiting_person`, "not started" for `not_in`; every one of them is in the table of 2.4.

### 2.1 When a place is full

The owner drew the first draft with larger counts and it broke (2026-11-23): with twelve candidates a whole section vanished, and of a range of twenty only eight items showed. The rule since: the frame is fixed, and nothing that does not fit may vanish without a mark. With the tabs, the long lists live behind them, so the always-seen regions are capped and the tabs scroll.

- **Capped, ending in a line "and N more"**: an always-seen region. The line says what the rest is and where it is (which tab, or how old and of which kind).
- **Scrolling in its own place**: an open tab, and the two regions whose whole content is their point. The heading carries the full count, and the bar is drawn whenever the content is longer than its place.

| Place | When full | Why |
| --- | --- | --- |
| The range (left) | Never folded. Every other range of `ranges[]` is one line under it (id, project, status, budget used, runs not closed) that selects it; at most three such lines, those with something failed or waiting first, then "and N more ranges", which opens a list of them all that scrolls in the place of the first candidates until one is selected. The lines are for: a range of another project, a proposed one, and an ended or replaced one that still has runs not closed (a replaced range keeps its runs, belt.md section 11, and they are not "One-off tasks"). The selected range is the one the card, the band, "Active now" and the tabs "All approved items" and "Instructions" show; its id is in each of their headings. Selected at first: the active range with something waiting for the person or failed, else the active one approved last. A line of a range not selected turns amber or red as a tab's heading does. | One card, and no run that can only be reached through a range the screen does not offer. |
| The first candidates | Three; one when a tab is open and the rows are three lines each (more than one project). Then "and N more, in the tab "Issues to start", with M that cannot go in yet". | The top of the scan's ranking is what is asked for most; the owner asked to see every one, and every one is one step in. |
| The top line | One line. The two counts ("Needs you N", "Failed N · unattended N") are two words and a number each, never shortened, never cut and never off the first line. What gives way, in this order: the organization's name is cut with an ellipsis, then dropped; the two switches fold into one control, "Display"; "Running · updated 3 s ago" becomes "Running · 3 s"; the name "makiba" is dropped. If the line still does not fit, it wraps: the two counts on the first line, the rest on the second. "unattended N" is shown only when N is above 0. | The counts are what calls the person; everything else in the line can be found again. |
| The shelf's headings | Wrap onto a second and third line; never scroll, never fold. | A heading that is not seen cannot turn amber or red. |
| An open tab | Scrolls in the shelf. It is given at least half of the column under the range; the first candidates give way. | A tab is opened to be read. |
| Tab "All approved items" | Scrolls; it opens at the first item that has not landed, the landed ones above it. | Its order is fixed, so it cannot be cut by importance. |
| Tab "Issues to start" | One scroll with two headings that stay at the top while their part is in view: could go in, cannot go in yet. | "Why not that one" is looked up now and then; its count is in the heading always. |
| Tabs One-off tasks, Pull requests, Task history, Instructions, Failures | Scroll. The brief is never cut. | They are read through, not glanced at. |
| Answer: the entry | Replaced 2026-11-29 (3.4): the card at most 45% of the centre column, leaving the conversation more than half. Now: open, it takes a quarter (or half, or the whole column); the card always keeps its question and buttons. Its heading is one line and never more: what kind of entry it is and the task's title ("A decision · A screen for the person"), cut with an ellipsis. The question is written exactly once, whole, under the heading; nothing repeats it. The background is folded by default to one line ("Background, 3 paragraphs") and opens in place on demand; what each answer does and the recommendation with its reason are shown. The heading and the answer buttons stay; everything between them scrolls inside the card when it is longer than its room, with the background open or a long question. While the conversation is open, the card folds to its heading, its question and its buttons (3.4). | The owner's reading of the second draft (2026-11-23): the question was shown twice (cut in the heading, whole under it) and the card took half the column from the conversation. The buttons must never scroll away. |
| Answer: several entries | One at a time, "1 of 3" and "next"; the list of them is capped at four rows and scrolls. | One is answered at a time. |
| The conversation | Replaced 2026-11-29 (3.4): never less than a quarter of the column. Now: folded, one line; open, it takes a quarter (or half, or the whole column); the card always keeps its question and buttons. | It is opened by the person only, and never by itself (3.4). |
| Failures | Since 2026-11-29 the rows of the whole organization (a silent dispatcher among them) are in the band at the top (section 2, round 5), not among these three, and "a silent dispatcher first" below no longer applies to the right column; the band holds at most two lines, then "and N more". Capped at three, a silent dispatcher first, then the rows with nobody on them, then the others, newest first within each; then "and N more" with how many of them have nobody acting and the oldest's age. That line opens the tab "Failures" on the shelf: every row, the three included, each with its state and its controls (4.1), scrolling; a row with no task (a failed scan, a silent dispatcher) is there as any other. The count in the top line is always the full count. | A long list of failures must not push the range out of view, and no row with something to do about it may be out of reach. |
| The range's band | One mark per Issue up to twelve items. Above twelve, one piece per place, as wide as its share, with its number written in it; the in-work piece is drawn as two when some of its items failed to start, the moving ones and the failed ones in red. The counts in words stay under it in both forms. | Twenty marks of a few pixels say less than seven numbers. |
| Active now | Scrolls; it takes the height the column has left, never less than three rows. Stopped ones are first, so what is under the fold is moving. | It is bounded by how many run at once, and its top is what needs a look. |

Widths follow the same rule: nothing is cut without a mark, and nothing wraps over its neighbour.

- A reference is never wrapped and never given a fixed width: its cell is as wide as its text. A title beside it keeps at least sixteen characters before it is cut with an ellipsis, and a cut title shows whole on hover.
- Superseded by round 3 (section 2): every reference is `project#N`, in its own column before the title. What follows was the rule before it. With one project registered a reference is `#N`, in a cell before the title. With more than one it is `OWNER/NAME#N`, too long to sit before a title in a column of this width: it goes on a line of its own under the title, whole, in every list; one longer than the row is cut at its start, never its end, so the number always stays, and shows whole on hover. The form is chosen by the number of projects, not row by row, so the rows of one list have one shape.
- A state at the right of a row ("needs you · 6 min") is never cut; the title gives way first.
- A label longer than the drawing's English (another language) wraps inside its own cell or is cut with an ellipsis; no layout depends on a label's length. The section headings, the buttons and the top line are one line each and cut the least important part first (the explanation after a heading, then the organization's name).

### 2.2 Language and light or dark

- **Language.** The screen's wording switches with the display-language setting, from the top line. All wording is kept in one place: one table per language, keyed by what is said (a place, a stage, a reason, an event kind, a button, a heading), as `roles/locale/` does for the sentences of spec section 13; no view holds a sentence of its own, so a language is added by adding a table and the layout is tested with the longest of them. A key with no wording in the chosen language is shown in English, and one with none at all by its record name, never dropped. What comes from the records is shown as written: titles, questions, reasons, the secretary's terminal. The setting starts from `conversation_language` (spec section 13), which `status --json` carries since Issue 770 (section 6, F): the organization's setting, else the environment of the process that reads, read as spec section 13 reads it (for the person's read that runs the screen, the screen's own process; through the door, `makibad`'s), and null when that environment names no language. The choice is the screen's own and changes nothing in the organization. The drawing is in English only: the repository's language check allows no other text under `docs/`, and the owner checks a long Japanese wording against the layout on their side.
- **Light or dark.** Three choices in the top line: follow the system (the default), light, dark. Every colour is a named value with one light and one dark figure; no part has a colour of its own. The meanings do not change: amber waits for the person, red went wrong, green moves or landed. The conversation is dark in both.
- Both switches are drawn in the drawing and not wired, as the tabs are: it carries no script. The dark variant is its second picture, and the visual system is drawn in both themes at its end.

### 2.3 The centre is a judgement of the present

The conversation is in the centre because today asking the secretary is what the person does most (the owner, 2026-11-22). That is a judgement of the present, not a property of the screen: as makiba runs more of its own work (the belt, the stops it answers as recommended), the person may talk less and watch more, and the weight of the centre may go to the range or to what waits (the owner, 2026-11-23).

So each part is built as a region of its own: the top line, the range, the first candidates, the answer, the conversation, "Failures", the range's band, "Active now", the shelf and each of its tabs. A region reads its own part of the model (section 3), draws itself at whatever width and height it is given, and knows nothing of its neighbours: no region reaches into another, and none assumes its column. Which region sits where is written in one place, the layout, and nowhere else. Moving the conversation to the side, or the range to the centre, is then a change to that one place.

The centre is the place of decisions, not the person's workbench, and the panel below it is only the conversation with the secretary: it borrows the look of an agent IDE, but the person writes no code (the owner, 2026-11-29; 3.4).

No mechanism to rearrange is built: no dragging, no setting for the order, no saved layouts. The layout is code, changed by a commit when the judgement changes.

### 2.4 The words on the screen

A name on the screen says what happens when it is pressed, or what the list under it holds (the owner, 2026-11-23: "Open the task" did not say that it shows a task's progress, "Give up…" did not say that it abandons and closes, and "range" and "runs outside the range" said nothing at a glance). Three rules:

- A button is a verb with its object and, where it matters, its effect: "Show its history", "Abandon and close…", "Hold new tasks", "End after running tasks", "Ask the secretary to look". A button that sends something to the secretary says so; one that only moves inside the screen starts with "Show".
- A heading names what is listed in the person's words, with its count.
- makiba's own terms stay off the screen: range, run, place, stage, scan, belt, read, anomaly, dispatch, launch, brief, candidate, pending entry, `makibad`. This note keeps them, because the records are named so; the table below is the one place that ties each word on the screen to the record it shows. What comes from the records is shown as written and is not translated: titles, questions, reasons, a condition such as `no-label:backlog`, the secretary's own words in its terminal.

The table is the English column of the wording table of 2.2: one key per thing said, one row per key, and no view holds a word that is not in it. The Japanese column is the owner's. It is the wording file `roles/locale/screen/ja.tsv` (Issue 169 built it beside `en.tsv`): the language check allows no Japanese under `docs/`, so a key's Japanese is the line of that key in `ja.tsv`, not a cell here, and a key missing there is shown in English. The owner's rules for the Japanese words (Issue 566): "version" is the katakana loanword, never the one-character kanji word; "goal" is the katakana loanword too; a loanword established in Japanese as katakana is written in katakana.

**Two kinds of stop** (Issue 566). The screen says "stuck" for a failure nobody acts on: a row of "Failures" whose `unattended` is true, that is whose `who` is `nobody` or `no_sign` (4.1; `src/screen.rs`, `failures`). It says "Stopped to ask you" only for a stop `makibad` writes to ask the person: `belt_stopped`, with a pending entry escalated at once (`src/daemon/belt.rs`: a refusal of the merge gate, a task's fixes reaching the range's budget, the range's budget spent, with or without a task). "stopped at a question", "stopped at a login", "stopped at a permission prompt" and "stopped at a prompt" say where a terminal stands, and are neither.

**A turn** (Issue 566). A turn is one reply of an agent in its terminal: from reading what it was given to waiting again. A launch counts as begun at its first: the monitor's record of a `working` status or a turn of that terminal (spec 5.3, `src/daemon/verify.rs`). A reason such as the launch's `failed_reason` is a record, shown as written inside `fail.reason`; `verify.rs` writes "no working status or turn of its terminal within N ms of the launch" (the timeout is 180 s), and the fixture's "no first turn within 120 s" is invented text.

| Key | English | What it means (the record) | Where shown | Japanese: the key's line in `roles/locale/screen/ja.tsv` |
| --- | --- | --- | --- | --- |
| `top.needs_you` | Needs you N | Questions escalated to the person (`pending[]`, `escalated`) and, since Issue 1464, ranges that wait for approval (`ranges[].status` `proposed`) and, since Issue 1474, merges to approve (`pending[]`, kind `merge`, `open`) and, since Issue 1629, kept `setup` proposals that can be approved (an entry of `model.setups` with `approve`) | Top line | |
| `top.failed` | Failed N | Rows of "Failures" (open `anomalies[]`, failed launches, a failed scan, a silent `makibad`) | Top line | |
| `top.unattended` | unattended N | Failures with nobody on them (4.1) | Top line, tab "Failures" | |
| `top.running` | Running · updated N s ago | `makibad.running`, and the age of the screen's newest read | Top line | |
| `top.stopped` | makiba has not responded for N min | `makibad.heartbeat_at` older than 30 s | Top line, banner | |
| `top.display` | Display | The language and light-or-dark switches, folded into one control when the line is short | Top line | |
| `col.hand_over` | Hand over work | The role "put in" | Left column | |
| `col.progress` | Progress | The role "watch" | Right column | |
| `col.more` | Views | The sidebar's list of views (formerly the shelf of tabs, section 2, round 2) | Sidebar | |
| `range.title` | Approved work #N | A range (`ranges[].id`) | Range card, band, tabs | |
| `range.in_progress` | in progress | `ranges[].status` `active` | Range card | |
| `range.proposed` | needs your approval | `ranges[].status` `proposed` | Range card | |
| `range.paused` | on hold | `ranges[].status` `paused` | Range card | |
| `range.ended` | ended | `ranges[].status` `ended`, with `ended_reason` | Range card | |
| `range.at_a_time` | N at a time | `ranges[].at_once` | Range card | |
| `range.budget` | budget: N of M used | `ranges[].used.counted`, `.budget.tasks`: the tasks that count toward the budget, of the budget (Issue 1216; until then "N of M tasks started") | Range card, project entry | |
| `range.total` | N tasks in all | `ranges[].used.tasks`: every task of the range, follow-ups and a task whose start failed included (Issue 1216); the model's `total_words`, null at 0 | Range card, project entry | |
| `range.hold` | Hold new tasks | `range pause`: nothing new starts, running tasks go on | Range card | |
| `range.resume` | Start new tasks again | `range resume` | Range card | |
| `range.end` | End after running tasks | `range end`: nothing new starts, running tasks finish | Range card | |
| `range.approve` | Approve exactly this | `range approve` with the read shown | Proposal | |
| `range.change` | Ask to change it | On every range that has not ended (Issue 1180). A press sends the fixed line `range.change_input` to the secretary through `makiba send secretary` (the owner, 2026-12-01, makiba-screen#17; 3.4). Until then it opened the conversation and sent nothing | Approved work, every range that has not ended | |
| `range.change_input` | About approved work #N: | The fixed line "Ask to change it" sends to the secretary through `makiba send secretary` since 2026-12-01 (3.4): `ranges[].id` only | The line sent to the secretary | |
| `range.would_start` | It would start, in this order | `ranges[].candidates[]` admitted, of the read shown | Proposal | |
| `range.would_start_count` | Issues it would start: N | How many of `ranges[].candidates[]` are admitted (Issue 1464); the model's `proposal.would_start_words`, null before the first complete read | Proposal | |
| `range.not_now` | not now | `ranges[].candidates[].left_out_why` | Proposal | |
| `range.may_let_in` | It may let in | `ranges[].issues` and `ranges[].takes` (`range propose --issues`, `--takes`): the Issues and the condition the range's read turns into candidates | Proposal, tab "Instructions" | |
| `range.fixes` | asks you after every N fixes of a task | `ranges[].budget.fixes` (`ranges.budget_fixes`, `--budget-fixes`, default 3). `belt.rs` (`head_recorded`) counts the task's `fix_pushed` after its first head (`pr_opened`), merges of the base not counted, and writes a stop of line `budget` at each multiple: the fixes are never capped, the person is asked | Range card, tab "Instructions" | |
| `range.follow_ups` | New Issues found on the way | `ranges[].follow_ups`: what the range does with a follow-up a task finds | Tab "Instructions" | |
| `range.follow_ups.inside` | let in without asking, from the same budget | `follow_ups` `inside` (the default): a follow-up is a candidate of the range (`belt.rs`), unless it needs a host or names a stop line | Tab "Instructions" | |
| `range.follow_ups.ask` | asked of you first, as new approved work | `follow_ups` `ask`: each follow-up is a new proposal | Tab "Instructions" | |
| `range.brief_head` | Every task starts from | `ranges[].brief_head` (`--brief-head-file`): the dispatch puts it first in each task's brief, before `Issue #<n>: <title>`, its body and its comments (spec 5.8); its text is shown as written | Proposal, tab "Instructions" | |
| `ready.title` | Ready to start | `next_work.candidates[]` | Left column, tab "Issues to start" | |
| `ready.not_approved` | N Issues, not yet approved | Candidates outside every range | Left column | |
| `ready.ask` | Ask to start | `send secretary` with the fixed sentence naming the repository and the number | Each ready Issue | |
| `ready.suggested` | suggested first | `next_work.candidates[].recommended` | Each ready Issue | |
| `ready.no_goal` | no goal | `clause_id` null | Each ready Issue | |
| `ready.goal` | goal ID | `next_work.candidates[].clause_id`, the id of the goal clause as written in the project's goal ledger (`src/daemon/triage.rs`), shown as written ("goal G1") | Each ready Issue | |
| `ready.size` | size S / M / L (estimate) | `size`, `size_estimated` | Each ready Issue | |
| `ready.why.priority_high` | priority high | `next_work.candidates[].why_facts.priority` `high` (Issue 1540). The reason beside a ready Issue is these parts and the size joined with a middle dot; without readable facts it is `why` as recorded | Each ready Issue | |
| `ready.why.priority_medium` | priority medium | `why_facts.priority` `medium` | Each ready Issue | |
| `ready.why.priority_low` | priority low | `why_facts.priority` `low` | Each ready Issue | |
| `ready.why.recent_merge` | follows a recent merge | `why_facts.recent_merge` | Each ready Issue | |
| `ready.why.line_not_read` | a line about what it waits for was not read: LINE | `why_facts.lines_not_read[]`, the line shown as written | Each ready Issue | |
| `ready.none` | No Issue is ready to start | `next_work.status` `no_candidates` | Left column | |
| `ready.check_failed` | The last check of GitHub failed | `next_work.status` `error` | Left column, "Failures" | |
| `ready.no_check` | No check has been made yet | `next_work` null | Left column | |
| `notready.title` | Not ready yet | `next_work.left_out[]` with an Issue | Tab "Issues to start" | |
| `notready.waits` | Waits for another Issue | `kind` `blocked` | Tab "Issues to start" | |
| `notready.set_aside` | Set aside by a label | `kind` `put_aside` | Tab "Issues to start" | |
| `notready.no_goals` | No goals written for this project | `kind` `no_goal_ledger` | Tab "Issues to start" | |
| `notready.goals_error` | The project's goals cannot be read | `kind` `goal_ledger_error` | Tab "Issues to start" | |
| `notready.no_repo` | No repository recorded for this project | `kind` `no_repository` | Tab "Issues to start" | |
| `notready.unreadable` | A line naming what it waits for names no Issue | `kind` `dependency_unreadable` | Tab "Issues to start" | |
| `notready.goal_unreadable` | Its goal line is not written in a form that can be read | `kind` `goal_clause_unreadable` (Issue 684); the owner's words of Issue 712 | Tab "Issues to start" | |
| `notready.built` | Looks done, but left open | `kind` `built_by_merged_pr` (Issue 745); the owner's words of Issue 938 | Tab "Issues to start" | |
| `issues.unchecked` | projects not checked: N | `next_work.left_out[]` entries with no Issue (`kind` `no_goal_ledger`, `goal_ledger_error`, `no_repository`): projects the check could not rank; the model's `issues.unchecked` | Sidebar entry "Issues to start", tab "Issues to start" | |
| `tab.failures` | Failures | Every row of "Failures" | Shelf | |
| `tab.approved_items` | All approved items | `ranges[].items[]` of the selected range | Shelf | |
| `tab.issues` | Issues to start | `next_work.candidates[]` and `.left_out[]` | Shelf | |
| `tab.one_off` | One-off tasks | `runs[]` with no range | Shelf | |
| `tab.prs` | Pull requests | Pull requests of runs not closed | Shelf | |
| `tab.history` | Task history | The events of one task | Shelf | |
| `tab.instructions` | Instructions | `ranges[].brief_head` | Shelf | |
| `tab.mark_failed` | N failed | Failed rows behind the view | Sidebar entry, second line | |
| `tab.mark_needs_you` | N need you | Rows behind the view that wait for the person; on a project's entry, since Issue 1492, what `top.needs_you` counts in that project | Sidebar entry, second line | |
| `tab.mark_checks_failed` | checks failed: N | Open pull requests whose CI failed at their head, leaving out a head that is its branch's test commit (`pull_requests[].at_test_commit`: the failure before the fix is expected); the owner's words of Issue 1206, apart from the top line's "Failed" | Sidebar entry "Pull requests", second line | |
| `answer.title` | Needs your answer | An escalated entry of `pending[]` | Answer card, "Failures" | |
| `answer.kind_decision` | A decision | A stop of kind `design`, `scope`, `order`, `naming`, `other` | Answer card heading | |
| `answer.kind_question` | A question | An entry outside a range | Answer card heading | |
| `answer.kind_permission` | A permission request | An entry made from a worker's prompt: kind `prompt`, or one makiba does not recognize (`plain.fixed.case` `permission_unknown`, Issue 1553) | Answer card heading | |
| `answer.background` | Show the background | `pending[].context.background` | Answer card | |
| `answer.if_yes` | If yes | `context.if_yes` | Answer card | |
| `answer.if_no` | If no | `context.if_no` | Answer card | |
| `answer.recommended` | recommended | `context.recommend`, `recommend_answer` | Answer card | |
| `answer.why` | Why | `context.why` | Answer card | |
| `answer.yes` | Answer yes | `answer <id> yes` | Answer card | |
| `answer.no` | Answer no | `answer <id> no` | Answer card | |
| `answer.discuss` | Discuss it first | Opens the conversation at a quarter, moves the input to the secretary's terminal and marks the card; sends nothing (3.4) | Answer card | |
| `answer.discussing` | Discussing | The card's mark after "Discuss it first", from the screen's own memory, until the entry is no longer `escalated` or the conversation is closed (3.4) | Answer card heading | |
| `answer.discuss_input` | Question N: | The text "Discuss it first" will put, unsent, into the secretary's terminal's input once herdr has an input that guards the prompt and the draft as it delivers; not put by the first build (3.4): `pending[].id` only, never the question | The secretary's terminal | |
| `hand.title` | Merge on GitHub | A row of `hand_merges` (Issue 1447): `pending[].merge.hand` | Its row's detail | |
| `hand.no_test` | It declares no acceptance test, so makiba cannot land it. | `pending[].merge.cause` `no_test` | Its reason | |
| `hand.tests_edited` | It edits existing tests, so makiba cannot land it. | `cause` `tests_edited` | Its reason | |
| `hand.protected_path` | It changes a protected path, so makiba cannot land it. | `cause` `protected_path` | Its reason | |
| `hand.approved_changed` | It no longer matches what you approved, so makiba cannot land it. | `cause` `approved_changed` | Its reason | |
| `conv.secretary` | Secretary | The secretary's line: `terminals[]` with `role` `secretary` | The conversation's line | |
| `conv.with_secretary` | N questions with the secretary | `pending[]` entries `open`, not yet escalated (3.2) | The conversation's line | |
| `conv.open` | Open the conversation | Opens the conversation panel at a quarter (3.4) | The conversation's line | |
| `conv.close` | Close | Closes the panel; so do the pane's own controls in herdr-app. Escape does not: it goes to the terminal (3.4) | The conversation's line, open | |
| `conv.size_quarter` | Quarter | The panel at the lower quarter of the centre column (3.4) | The panel's top strip | |
| `conv.size_half` | Half | The panel at the lower half of the centre column (3.4) | The panel's top strip | |
| `conv.size_whole` | Whole | The panel at the whole centre column, under the card's kept lines and the view's heading line (3.4) | The panel's top strip | |
| `conv.waiting_input` | The secretary is waiting for your input | `terminals[].state` `blocked` of the secretary; the line is amber (3.4) | The conversation's line | |
| `conv.sent_only` | Sent | From "Ask the secretary to look" or "Ask to start" until a read after the send shows the secretary `working`; stays while it is never seen working (3.4) | The conversation's line | |
| `conv.sent` | Sent · the secretary is working | After `conv.sent_only`, while a read after the send shows the secretary `working`; it ends when a read shows its `since` newer than the send and its state other than `working`, which does not mean the message was handled (3.4) | The conversation's line | |
| `conv.sent_text` | Sent: {text} | After the screen sent a line to the secretary; `{text}` is the line, filled by the screen from its own memory of the send (the owner, 2026-12-01, Issue 1175) | The conversation's line | |
| `conv.send_failed` | Not sent: {text} | When that send failed; `{text}` is the line, filled by the screen (the owner, 2026-12-01, Issue 1175) | The conversation's line | |
| `conv.in_terminal` | The conversation is in the terminal | In place of "Open the conversation" where the screen has no terminal beside it (3.4, section 5) | The conversation's line | |
| `conv.where` | terminal NAME | `terminals[].name` of the secretary, as written (3.4, section 10) | The conversation's line, after `conv.in_terminal` | |
| `conv.no_secretary` | No terminal of the secretary is recorded | No row of `role` `secretary` in `terminals[]` (3.4) | The conversation's line | |
| `conv.open_failed` | The conversation didn't open here. Try again, or use the secretary's terminal. | The panel did not open; the screen decides when (Issue 1522, the person's words) | The conversation's panel | |
| `conv.press_failed` | That didn't work. Try again. | A press in the panel failed; the screen decides when (Issue 1522) | The conversation's panel | |
| `conv.size_max` | The conversation can't get any bigger. | The panel cannot grow further; the screen decides when (Issue 1522) | The conversation's panel | |
| `conv.several` | Other terminals have the secretary's name. Close them to open the conversation here. | Other terminals carry the secretary's name; the screen decides when (Issue 1522) | The conversation's panel | |
| `band.whole` | Whole organization | A fault with no project: `makibad` silent or running another program, `secretary_gone`, `secretary_still`, a failed scan (section 2, round 5) | The band at the top, view "Failures" | |
| `fail.title` | Failures | The region "what went wrong" | Right column | |
| `fail.fold_stuck` | N stuck (WHERE) | `failures.more_unattended`: the rows under the cap that are stuck ("Two kinds of stop" above), with their projects or their task and age | "Failures" fold line | |
| `fail.degree_stuck` | stuck, nobody on it | The red degree of 2.5: a row whose `unattended` is true | Legend, "Failures" | |
| `fail.reason` | makiba's record: “REASON” | A record's reason (`failed_reason`, an anomaly's reason), shown as written inside the frame | "Failures" | |
| `fail.did_not_start` | did not start | A run `failed` whose newest launch is `failed` | "Failures", "Active now" | |
| `fail.silent` | silent since it started | Anomaly `no_status` | "Failures" | |
| `fail.gone` | its terminal is gone | Anomaly `gone` | "Failures" | |
| `fail.error` | reports an error | Anomaly `error` | "Failures" | |
| `fail.stuck_question` | stopped at a question | Anomaly `blocked_question` | "Failures" | |
| `fail.stuck_login` | stopped at a login | Anomaly `blocked_auth` | "Failures" | |
| `fail.no_report` | finished without a report | Anomaly `done_no_report` | "Failures" | |
| `fail.secretary_gone` | The secretary's terminal is gone | Anomaly `secretary_gone` | "Failures" | |
| `fail.secretary_still` | The secretary has not moved | Anomaly `secretary_still` | "Failures" | |
| `fail.replaced` | runs a copy other than the one installed | Anomaly `binary_replaced` (`src/daemon/exe.rs`): the running `makibad`'s executable differs in content (SHA-256) from the file now at its path; raised once per process, cleared at the next start. The digest tells different, not older | "Failures" | |
| `fail.unreadable_folder` | cannot read a folder of files it is deleting | Anomaly `holding_unreadable` (`src/daemon/anomalies.rs`, Issue 726): a holding folder that `makibad` has not read or listed through for the set wait (600 s); its `task_id` is null, so it is a row of the whole organization. The Japanese is the owner's (Issue 1060) | "Failures" (the band of the whole organization) | |
| `who.nobody` | Nobody is on it | 4.1, "nobody is acting" | "Failures" | |
| `who.no_sign` | No sign that anyone is on it | 4.1, no record of handling | "Failures" | |
| `who.secretary` | With the secretary | 4.1 | "Failures" | |
| `who.told` | told N min ago | The row's notice is delivered | "Failures" | |
| `who.looking` | looking | An act of the secretary on the task since | "Failures" | |
| `who.you` | Needs your answer | An escalated entry of the row's task | "Failures" | |
| `act.ask_look` | Ask the secretary to look | `send secretary` with the fixed sentence of the kind and the task id | "Failures" | |
| `act.history` | Show its history | Opens the tab "Task history" on that task | Any row naming a task | |
| `act.abandon` | Abandon and close… | `close <task> --abandon`, behind a confirmation | "Failures" | |
| `act.show_question` | Show the question | Shows that entry in the answer card | "Failures" | |
| `act.in_shell` | In your shell: | The line to type | Read-only controls | |
| `act.type_id` | Type N to show its line. | The id the person types before the line of approve or abandon is shown (Issue 570) | "Approve exactly this", "Abandon and close…" | |
| `shared.also` | also under SLUGS | The other projects of a row's repository, for a row with no task (section 2, "After Issue 415") | Ready Issues, held Issues, pull requests of closed one-off tasks | |
| `shared.heading` | OWNER/NAME, shared with SLUGS | The other projects whose `projects[].repo` is the same repository | The heading of a project's view | |
| `shared.ask_for` | for SLUG | One "Ask to start" per project of a shared repository, over every repository | Each ready Issue of a shared repository | |
| `list.not_recorded` | N more entries not listed | `candidates_not_recorded`, `left_out_not_recorded`: entries, not Issues (a held Issue of a shared repository is one entry per project) | Tab "Issues to start" | |
| `place.merged` | merged | Place `landed` | Band, lists | |
| `place.closed` | closed, not merged | Place `closed` | Band, lists | |
| `place.needs_you` | needs you | Place `waiting_person` | Band, lists | |
| `place.in_review` | in review | Place `review` | Band, lists | |
| `place.working` | being worked on / working | Place `in_work` | Band, lists | |
| `place.not_started` | not started | Place `not_in` | Band, lists | |
| `place.skipped` | skipped | Place `skipped` | Band, lists | |
| `stage.checks_running` | checks running | Stage `ci` and a watch `watching` of the task in `pr_watches[]`. Stage `ci` alone is not enough: the range's read gives it to every head whose newest watch is not a passed one, a failed CI and an ended watch included (3.5) | Lists, pull requests | |
| `stage.checks_failed` | checks failed | Stage `ci`, no watch `watching`, and the newest `ci_completed` of the task's head `failed` | Lists, pull requests | |
| `pr.closed_outside` | closed outside makiba | `pr_closed` (Issue 388) newer than the task's newest `pr_reopened` | Lists, pull requests, trail | |
| `pr.reopened` | reopened · checks not watched | `pr_reopened` with no `ci_watch_started` of the pull request after it | Lists, pull requests, trail | |
| `pr.merged_gate` | through the gate | `pr_merged.merged_via` `gate` | Pull requests, trail | |
| `pr.merged_hand` | by hand, outside the gate | `pr_merged.merged_via` `hand`, with `merged_by` | Pull requests, trail | |
| `gap.missing` | missing: FIELD | A field the read surface does not give (section 6); drawn as the gap of 2.5, never filled | Any part | |
| `stage.ready_to_merge` | checks passed · ready to merge | Stage `to_land` | Lists | |
| `stage.no_pr` | no pull request yet | Stage `no_pr` | Lists | |
| `stage.free_place` | waits for a free place | `why` `at_once`, `max_concurrent_workers` or `no_slot` | Lists | |
| `stage.budget` | the budget is used up | `why` `budget` | Lists | |
| `stage.waits_for` | waits for #N | `why` `waits_for #N` | Lists | |
| `active.title` | Active now | Items failed to start, waiting, at work or in review | Right column | |
| `active.stuck_first` | stuck ones first | The order "stopped first" | Right column, tab "One-off tasks" | |
| `list.more` | N more | Rows under a cap | Any capped list | |
| `list.close` | close | Closes the open tab | Shelf | |
| `hist.started` | Started by makiba / by the secretary | `belt_dispatched`, `delegate_sent` | Tab "Task history" | |
| `hist.began` | Began working | `worker_spawn_verified` | Tab "Task history" | |
| `hist.plan` | Reported its plan | `worker_reported` (start) | Tab "Task history" | |
| `hist.done` | Reported done | `worker_reported` (done) | Tab "Task history" | |
| `hist.review` | Review passed / found N | The review rounds' events | Tab "Task history" | |
| `hist.asked` | Stopped to ask you | `belt_stopped`: a stop `makibad` writes to ask the person ("Two kinds of stop" above); the only "stopped" that is not where a terminal stands | Tab "Task history" | |
| `hist.pr` | Pull request opened / updated | `pr` events | Tab "Task history" | |
| `hist.checks` | Checks passed / failed | `ci_completed` | Tab "Task history" | |
| `hist.merged` | Merged | `pr_merged` | Tab "Task history" | |
| `hist.closed` | Closed / Abandoned | `run_closed` | Tab "Task history" | |
| `task.kind.document` | document task | `runs[].kind` `document` (`delegate --kind`): it works in a folder of its own named by its task id (`prepare.rs`, `workplace`), not in a repository | One-off tasks, "Failures" | |
| `task.kind.code` | code task | `runs[].kind` `code`: it works in a worktree of its project's repository | One-off tasks, "Failures" | |
| `one_off.none` | No one-off task | `runs[]` holds no run outside a range (Issue 1192, the owner's words) | View "One-off tasks" | |
| `pr.none` | No pull request | `pull_requests[]` is empty (Issue 1192, the owner's words) | View "Pull requests" | |
| `pr.merge.ready` | can merge | `pull_requests[].merge_state` `ready` (`merge_class`, `src/daemon/prwatch.rs`: GitHub's `CLEAN`, `HAS_HOOKS`, `UNSTABLE`) | Pull requests | |
| `pr.merge.behind` | behind its base | `merge_state` `behind` (`BEHIND`) | Pull requests | |
| `pr.merge.conflict` | conflicts with its base | `merge_state` `conflict` (`DIRTY`) | Pull requests | |
| `pr.merge.blocked` | GitHub blocks its merge | `merge_state` `blocked` (`BLOCKED`) | Pull requests | |
| `pr.merge.unknown` | not yet known whether it can merge | `merge_state` `unknown` (`UNKNOWN`, not computed yet) | Pull requests | |
| `pr.merge.draft` | draft | `merge_state` `draft` | Pull requests | |
| `pr.order.issue` | after Issue #N | A merge order the person set (`merge_order[]`, `after` `issue`): the pull request merges only after Issue N has landed | Pull requests | |
| `pr.order.pr` | after pull request #N | `merge_order[]` with `after` `pr`: after pull request N has merged | Pull requests | |
| `pr.waiting` | checks passed · waiting | `pull_requests[].waiting` is there (Issue 1587, auto-merge.md section 11): CI passed and nothing moves it. The row's detail adds what it waits for, from `waiting.for[]`, in existing words (`pr.order.*`, `range.paused`, `merge.review.*`, `hand.title`; its merge state is there already). The row's `state` stays `checks_passed`; no count or mark changes | Pull requests | |
| `merge.ask` | Merge #N? | `merges[].card.ask_words`: the pull request's number (Issue 1469, the owner's words, as all `merge.*`) | Merge card | |
| `merge.approve` | Approve the merge | `merges[].approve.words`; the control's key stays `range.approve` | Merge card | |
| `merge.reason` | The gate's full text | `merges[].card.reason_words`, over `merges[].reason` | Merge card | |
| `merge.warnings.one`, `.many` | N warning, N warnings | `merges[].warnings`, counted; null with none | Merge card | |
| `merge.ci.test` | CI {a} at the test commit, {b} at the head | `pending[].merge.ci_test_commit` and `.ci_head`, when the pull request declares a test commit | Merge card | |
| `merge.ci.head` | CI {b} at the head | `pending[].merge.ci_head`, with no test commit | Merge card | |
| `merge.ci.failed`, `.passed`, `.running`, `.not_read` | failed, passed, still running, not read | The CI result at a commit; "not read" when none is recorded | Merge card | |
| `merge.ci.none` | no CI: only the worker has tried this | `pending[].merge.verdict` `no_ci`, in place of the CI line (Issue 1530) | Merge card | |
| `merge.ci.publish` | no CI: only the worker has tried this; a yes also says the automation only publishes | `pending[].merge.verdict` `no_ci_publish`, in place of the CI line (Issue 1539) | Merge card | |
| `setup.no_ci` | makiba found no CI in this repository, so a second reader reads each change and you say yes. You can ask makiba to add CI. | No CI found (no CI file in the default branch; `setup` also: no required check read): `setup` while no project names the repository, else the first registration's notice, once (Issue 1537) | `makiba setup`, the secretary's notice | |
| `setup.publish_only` | makiba found only automation that starts once a change is in. So while a change leaves it as it is and nothing else checks it, a second reader reads it and you say yes. A yes also says the automation only publishes. You can ask makiba to add CI. | Every file under `.github/workflows/` starts only on a push to the default branch and by hand, no other CI file and no required check read: `setup` while no project names the repository (Issue 1577), else the first registration's notice, once (Issue 1596) | `makiba setup`, the secretary's notice | |
| `merge.review.passed` | review passed: {a}, {b}, {c} | `pending[].merge.review` `passed`, with its findings | Merge card | |
| `merge.review.found` | review found: {a}, {b}, {c} | `blockers`, with its findings | Merge card | |
| `merge.review.passed_only` | review passed | `passed`, its findings not recorded | Merge card | |
| `merge.review.not_required` | no review needed | `not-required`: only Markdown or `docs/` changed | Merge card | |
| `merge.review.none` | no review | `none`: no diff review was run | Merge card | |
| `merge.review.stale` | review is of an older commit | `stale` | Merge card | |
| `merge.review.not_established` | review gave no result | `not-established` | Merge card | |
| `merge.review.not_read` | review not read | The gate's event holds no review | Merge card | |
| `merge.blocker.one`, `.many`; `merge.major.*`; `merge.minor.*` | N blocker, N blockers; N major, N majors; N minor, N minors | The findings of the review | Merge card | |
| `merge.confirm.pull_request`, `.head`, `.method`, `.verdict`, `.warnings`, `.no_warnings` | Pull request, Head, Method, Gate's verdict, Warnings, none | `merges_words`: the labels of an entry of `merges`, and what stands under the last when it has no warning (Issue 1508, the owner's words) | Merge confirmation | |
| `merge.confirm.cancel`, `merge.confirm.send` | Cancel, Send approval | `merges_words`: the confirmation's buttons | Merge confirmation | |
| `merge.confirm.if_yes`, `merge.confirm.if_no` | If you approve, If you refuse | `merges_words`: the labels of a card's `if_yes_words` and `if_no_words` (Issue 1602, the owner's words) | Merge confirmation | |
| `issues.not_ready` | not ready N | `ready.not_ready`: Issues the check left out, counted apart from the ready count (3.1) | Sidebar entry "Issues to start" | |
| `projects.all` | All repositories | The sidebar's first entry, every project at once (section 2, round 3) | Sidebar | |
| `range.open_tasks` | N tasks not closed | The runs of `runs[]` (runs not closed) whose `range_id` is the range's (2.1, "runs not closed") | The line of another range | |
| `own.up.*`, `own.up_key.*` | `.question`, `.if_yes`, `.if_no`, `.recommend`, `.why` of each case, as `en.tsv` has them (Issue 1533, the owner's words, as all `own.*`) | An entry of `makiba up`: `context.subject` `up`, `approval_key` | Answer card, `makiba status` | |
| `own.ended.*` | the same five | A stop of line `ended`; `{n}` is `range_id` | Answer card, `makiba status` | |
| `own.spent_tasks.*`, `own.spent_hours.*` | the same five | A stop of line `budget` whose `key` begins `budget_tasks:`, `budget_hours:` | Answer card, `makiba status` | |
| `own.pause.*` | the same five | A stop of line `pause`; `{n}` is `range_id`, `{cmd}` is `makiba range resume {n}`, built by the code | Answer card, `makiba status` | |
| `own.fixes.*` | the same five | A stop of line `budget` whose `key` begins `fixes:`; `{pr}` is `context.pr` | Answer card, `makiba status` | |
| `own.gate_read.*` | the same five | A stop of line `gate` with `unavailable` | Answer card, `makiba status` | |
| `own.gate.*`, `own.gate_pass.*` | the same five | A refusal of line `gate`; `gate_pass` has a `pass`, and `{id}` is the entry's id | Answer card, `makiba status` | |
| `own.language.*` | the same five | A stop of line `gate` whose `key` begins `language:`; the question as asked stays in view | Answer card, `makiba status` | |
| `own.tests.*`, `own.test_files.*` | the same five | A stop of line `tests`; `test_files` has `helpers`; the files stay in view | Answer card, `makiba status` | |
| `own.ahead.*` | the same five | A stop of line `decision` with `ahead_issue`, which is `{n}` | Answer card, `makiba status` | |
| `own.auto.*`, `own.auto_again.*` | the same five | A stop of line `auto_mode`; `auto_again` has `again`; the question as asked, with the whole step, stays in view | Answer card, `makiba status` | |
| `own.auto_secretary.*`, `own.auto_secretary_again.*` | the same five | A stop of line `auto_mode` whose `subject` is `secretary` (Issue 1586); `auto_secretary_again` has `again`; the question as asked, with the whole step, stays in view | Answer card, `makiba status` | |
| `own.permission.*` | the same five | An entry made from a worker's recognized prompt (kind `prompt`, Issue 1553); `{task}` is its task. Nothing of the worker's screen is added | Answer card, `makiba status` | |
| `own.permission_unknown.*` | the same five | An entry of a prompt makiba does not recognize (kind `question` with `prompt_text`, Issue 1553), whose yes and no press no key; `{task}` is its task | Answer card, `makiba status` | |
| `setup.approve` | Approve this repository | The control of a kept `setup` proposal (`model.setups`, Issue 1580): one press, no typed text, and the frame sends the line `screen confirm` gives | Repository card | |
| `setup.owner` | The secretary may then register and fetch every repository of X | The owner the apply adds to `allowed_repo_owners` | Repository card | |
| `setup.host.*` | why an address is needed | The sources of a host the apply adds to `network_hosts`: `npm`, `crates`, `git`, `rustup` | Repository card | |
| `setup.note.*` | what else to know | The registration, the addresses that stay, what was not added or not read, and why there is no approval. On a card the secretary asked for (Issue 1584), `setup.note.secretary` comes first, then `setup.no_ci` or `setup.publish_only` where `setup` would print it. The frame draws every note before its approval can be pressed, and sends the line bound to the card's read | Repository card | |
| `own.merge.*`, `own.merge_sign.*` | `.question`, `.if_yes`, `.if_no`, `.if_no_screen` of each case, as `en.tsv` has them (Issue 1552) | A merge entry that is not by hand and holds its printed `text`; `merge_sign` has `approval`; `{pr}` is `owner/name#number`, `{cmd}` is `makiba merge refuse <id>`, built by the code. `.if_no_screen` is `.if_no` without the command: the model gives no merge command before the typed id | `makiba status`; `merges[].card` has `.if_yes` and `.if_no_screen` | |
| `own.hand.*` | the same three | A hand-merge request with a known `cause` | `makiba status`; `.if_yes`, `.if_no` also `hand_merges[]` | |

### 2.5 The visual system

The owner asked (Issue 394) for a screen on a level with today's developer tools: the polish of current issue trackers, CI dashboards and deploy consoles. That is taken as a quality bar, not as something to copy: no other product's name, logo, colours or distinctive layout. The system below is small on purpose; every part of the drawing uses it and nothing else. Its values are the custom properties at the top of the drawing's style, and the drawing's last two panels show it whole. Round 2 (the owner's reading of 2026-11-24, section 2) changed its tone: structure comes from whitespace, rules and the weight of the type, not from boxes.

**Principles.** One surface per column, no card inside a card: a list is rows divided by hairlines, a section is a heading and whitespace. No pills and no coloured tags: a state is a mark and a word; a size or a goal clause is a word in the meta line ("G2 · size M, estimated"). Colour is spent where it carries meaning, and red least of all. One region leads (the centre, with the largest type); the sidebar and the right column are quieter and smaller.

**Type.** System fonts only; nothing is fetched when the screen is viewed. Sans: `system-ui, -apple-system, "Segoe UI", "Noto Sans", "Hiragino Sans", "Noto Sans JP", "Liberation Sans", sans-serif` (the Japanese faces are there for the display language of 2.2). Mono, for references, task ids, heads and lines to type: `ui-monospace, "SF Mono", "Cascadia Mono", Menlo, Consolas, "DejaVu Sans Mono", "Liberation Mono", monospace`. Numbers are tabular everywhere, so counts and ages do not jitter. The body is 14 px (it was 13): the owner found the text small.

| Step | Size / weight | Used for |
| --- | --- | --- |
| xl | 20 / 650 | The question waiting for the person: the largest text on the screen |
| lg | 16 / 650 | The heading of the view (the selected range, "Pull requests") |
| md | 14 / 400 (500 to 650 for titles) | Body: rows, the sidebar's names, the region headings of the right column |
| sm | 13 / 400 | Meta: ages, reasons, the second line of a row, links and buttons |
| xs | 12 / 600 | Group headings in a list, the sidebar's section names, the state line under a sidebar entry |

Line height 1.5. A title is not cut where the column is wide enough to hold it (the centre); where it is cut, it keeps 16 characters and shows whole on hover.

**Colour.** One token per role, each with a light and a dark value; no part has a colour of its own (2.2). Neutrals: `bg` (the sidebar, the top line), `surface-2` under a `border-strong` rule for the folded conversation (since 2026-11-29, 3.4; it was `bg`), `surface` (the centre and the right column), `surface-2`, `border`, `border-strong`, `text`, `text-2`, `text-3`, and `accent` (links and focus only). Four state families, each with a word colour and a mark colour: `ok` (green: work that moves or landed), `wait` (amber: waits for the person, nothing else), `fail` (red: went wrong, nothing else), `info` (blue: in review and pull requests in flight); `idle-mark` (grey) for not started, skipped, closed, and a failure that probably ended. The state tints and row tints of round 1 are kept as tokens (the stale band uses the red solid) but no longer fill badges or rows. The primary button is ink (`primary`, the text colour), so that green means only "moves or landed".

| Token | Light | Dark |
| --- | --- | --- |
| `bg` / `surface` / `surface-2` | `#f4f5f7` / `#ffffff` / `#f0f2f5` | `#0e1013` / `#15181d` / `#1b1f26` |
| `text` / `text-2` / `text-3` | `#16191d` / `#434a55` / `#5d6572` | `#e7eaef` / `#b8bfca` / `#959eac` |
| `accent` | `#2754c5` | `#86a6ff` |
| `ok` word / mark | `#18703a` / `#24944b` | `#5fca83` / `#4fb873` |
| `wait` word / mark | `#8a4b00` / `#b26a00` | `#f1b650` / `#e0a33a` |
| `fail` word / mark | `#b3241b` / `#d0291d` | `#ff887c` / `#f2695d` |
| `info` word / mark | `#2c52a3` / `#3b66c4` | `#95b3ff` / `#7f9ff0` |

Contrast was computed for every pair the drawing uses, from the drawing's own values (the WCAG 2 relative-luminance formula): each text colour, state word and link on `bg`, `surface` and `surface-2`; white or ink on each solid and on the primary button; the gap's text; and the pairs round 1 used, which are kept as tokens. Every text pair passes AA (4.5:1); the lowest is `text-3` on `surface-2`, 5.25 in light and 6.11 in dark. Marks and the focus ring are non-text and need 3:1; the lowest is the green mark, 3.88 on `surface` (light). No text is faded with opacity: a greyed region takes `text-3`.

**Red by degree.** Red is for what went wrong, and within that, for what is stopped with nobody on it. A failure row has one of three degrees, taken from its kind and from who is on it (4.1): *stuck, nobody on it* (did not start, terminal gone, error, silent, with no sign of handling): the red mark, the title in bold, and one red line "No sign that anyone is on it"; *waits for you* (an escalated question of its task): the amber mark and one amber line; *probably ended or handled* (finished without a report, or with the secretary): the grey mark, the title in regular weight, the handling in grey. The kind and who is on it are one sentence in one line, the only coloured line of the row ("Did not start · no sign that anyone is on it"). Rows are ordered by degree, then newest first. The right column shows the first degree only, at most three rows, and a fold line that names what the others are. Nothing else on the screen is red: not the card, not the border, not the row's background, not the column's heading; the sidebar says "3 unattended" in red words, and the top line colours only the figure.

**State is never colour alone.** Each place has a mark of its own shape, a word, and a colour: merged (a filled circle with a check, green), closed, not merged (a square outline, grey), needs you (a filled circle with a question mark, amber), in review (a filled diamond, blue), being worked on (a ring with a centre, green), not started (a dashed ring, grey), skipped (a ring struck through, grey), did not start or failed (a triangle with an exclamation mark: red when stopped with nobody on it, grey when it probably ended). Two pull-request states have their own: reopened (a diamond outline, blue) and merged by hand (a diamond outline with an exclamation mark, amber). The shapes differ in silhouette, so they read in grey too and with any colour vision. The marks are inline SVG; none is an emoji or a font glyph.

**Spacing and density.** A 4 px grid: 4, 8, 12, 16, 24, 32, 40. The centre is padded 32 at the sides and leads; the right column 24; the sidebar 12. Sections are separated by 24 to 32 of whitespace and, between the answer and the view, by one hairline. Controls are 32 px high (28 when small) with a 6 px radius. A row is 40 px for one line and grows by a line for its explanation. Action links in a row are text, not buttons; only the answer, "Ask to start" and the approval have buttons.

**References.** `project#N` everywhere (section 2, round 3): mono 13 px, the project's slug in ink and semibold, `#N` in `text-3`, so the repository is read first and down a column. Never `#N` alone; `OWNER/NAME` only in a repository's heading and on hover.

**Rows.** A row is a grid: the mark (18 px), the reference (`project#N`, mono, in a column of 104 px so that the projects line up), the title with its explanation on a second line in `text-3`, and the state with its age at the right (never cut; the state word takes the state's colour only for "needs you" and "did not start"). Rows are divided by hairlines, never boxed; a group of rows has a 12 px heading with its count. A capped list ends with a fold line: the link names how many more, the words after it say what they are.

**The age at the right of a row** is the age of the state the row shows, taken from the same record as the state, never from another. In the rows of a run outside a range ("One-off tasks"), the state word says which record that is:

| State at the right | Its age is counted from |
|---|---|
| needs you | `pending[].created_at` of the entry the state names |
| An anomaly's words (no report, its terminal is gone, reports an error, stopped at a login) | `anomalies[].since` |
| did not start | `occurred_at` of the `worker_spawn_failed` of the run's newest launch, tied as in 3.5; with no such event the age is left out, not borrowed |
| checks failed, "N of M failed" | `occurred_at` of the newest `ci_completed` of the head |
| checks running | `pr_watches[].started_at` |
| The terminal's own state only (working, idle, blocked, done) | `terminals[].since` of `w-<task_id>` |

The other lists already name their sources: a range's item takes `items[].since` (3.5, "The range, whole"), a review item the newest pull-request event (gap J, section 6), and a row of "Failures" the time of the failure. A run's own start is missing (`runs[].since`, gap A), so no row says how long a run has existed. When the terminal's time adds something to a row whose state comes from another record, it goes into the explanation line as a clock time ("terminal done since 09:44"), not into the age.

**Missing fields.** A field the read surface does not give is drawn as a gap: a dashed, hatched box in mono that names the field ("missing: runs[].title"), never an invented value and never an empty space. A null the record holds on purpose is not a gap: it is said in words ("The secretary wrote no if yes"). The conversation, which the read surface leaves out by design, is folded to its one line (section 2) instead of being drawn as an empty box.

**Empty, loading, error and stale.** Every region has the four, in the same form (the drawing's panel of the states):

- Empty: a sentence that says why it is empty and what will change it ("No Issue is ready to start. The check of 09:41 found none. The next check runs after a task closes."), with the not-started mark. Never a blank area.
- Loading: the region's heading with "Reading…" and grey bars the shape of its rows, so the layout does not move when the rows arrive. No spinner alone.
- Error: a red rule at the left of the region's top, with the error as recorded, whole, and what is still shown under it (the last good list with its age).
- Stale: when the heartbeat is old, a red band across the top of the screen ("makiba has not responded for 4 min", with the line `makiba up`) and every region greyed: its marks lose their colour and its text takes `text-3`, so it stays readable at AA (2, rules of the look).

**Focus and keys.** Every control is reachable by the keyboard. The focus ring is 2 px of `accent` with a 2 px gap, in both themes, and is never removed. Tab moves within a region in reading order; F6 moves to the next region, in the order of what calls for the person first: the top line, the answer, the view, "Failures", "Ready to start", the sidebar, the conversation line (Shift+F6 goes back). The two counts of the top line are links to their regions. In the sidebar the arrow keys move between entries and Enter selects one; Escape in a view goes back to the selected range. No single-letter shortcut: the conversation, once open, is a terminal that takes every key, Escape included; it is closed by its button on the line or the pane's own controls (3.4). Each region is a landmark with its name ("Needs your answer", "Failures", "Approved work 3"), so a screen reader can jump to it.

**Widths.** 1440 px is the size the screen is designed at (248, the rest, 360); the top line never widens the grid, it gives way in the order of 2.1. The narrow width is 1024 px (the drawing's third picture, 1024 × 720): the sidebar (216) and the centre; the right column's two regions are views of the sidebar there (section 2). Below 1024 px nothing is designed (section 8).

## 3. Each part and its read field

The screen opens no table and no file. It reads `makiba status --json` on an interval and `makiba events --json --after <id>` for the trail (spec section 12). "Today" means the field is on the read surface now; "missing" means the part cannot be drawn until the field exists, and section 6 lists those.

The tables below are by role; where a part is drawn is section 2. "Ready to start" feeds the first candidates and the tab "Issues to start", which also holds "Not ready yet"; the range's rows feed "Active now" and the tab "All approved items"; "Runs outside a range" is the tab One-off tasks; "The trail of one run" is the tab Task history; the brief head is in the approval and in the tab "Instructions". A tab's count and colour are computed from the same rows as its content, never kept apart from it.

### 3.1 Put in

| Part | Read field | State |
| --- | --- | --- |
| The range: id, project, status, terms | `ranges[].id`, `.project`, `.status`, `.issues`, `.takes`, `.at_once`, `.approval_mode` | Today |
| Budget used | `ranges[].budget.tasks`, `.used.counted` | Today (hours and fixes are belt step 2) |
| Approved when | `ranges[].approved_at` | Today |
| A proposed range and its read | `ranges[].candidates[]` (`issue`, `title`, `admitted`, `left_out_why`), `.read_id`, `.read_at`, `.read_complete` | Today |
| What the approval lets in | `ranges[].issues` (every number, never "and N more") and `ranges[].takes` (the condition as written), both whole, over the read and before the button: the read says what the range admits now, the list and the condition say what it may admit later. With `at_once`, `budget.tasks` and `approval_mode` | Today |
| What every task of the range starts from | `ranges[].brief_head`, whole, never cut: the approval covers it (belt.md section 1, "Approve"), so a proposed range shows it in full, scrolling inside its box, before the button can be pressed | Today |
| Could go in now | `next_work.candidates[]`: `repo`, `issue`, `title`, `clause_id`, `size`, `size_estimated`, `why`, `recommended` | Today |
| Cannot go in yet | `next_work.left_out[]` with an `issue`: `repo`, `issue`, `kind`, `reason`; `candidates_not_recorded` and `left_out_not_recorded`, both numbers, shown as "and N more entries not listed": they count entries, and a held Issue of a shared repository is one entry per project, so the number of Issues not listed is not known | Today (a left-out entry has no title: missing) |
| Projects the scan could not rank | `next_work.left_out[]` with a null `issue`: `project`, `repo`, `kind`, `reason`. A whole repository (`no_goal_ledger`, `goal_ledger_error`) is named by its project and repository; `no_repository` has a null `repo` too and is named by its project alone; an entry with no project is named by its repository. They are listed under their own heading in the tab "Issues to start", "Projects not ranked", after the Issues, and are not counted as held Issues: the tab's heading reads "14 · not ready 5" for Issues and adds "· 1 project unchecked". A reason of a whole repository registered by two projects is written once per project; it is one row naming both and one in the count ("· 1 repository unchecked (harbor, harbor-site)"), section 2, "After Issue 415" | Today |
| The scan read only part | `next_work.input_truncated`, a list of the reads cut short (`open_issues`, `open_prs`, `base_merges`), not a count: shown as its own warning, "the scan did not read every open Issue", naming the reads | Today |
| Why the list is empty | `next_work` null (no scan yet), `.status` (`no_candidates`, `error`), `.error`, `.scanned_at`, `.trigger` | Today |
| A scan recorded before the lists were kept | `next_work.candidates` and `.left_out` null while `.candidate_count` is above 0 (a scan older than Issue 256): shown as "N found; their details were not recorded, the next scan will list them", never as "nothing could go in" | Today |

While a range is active the list is headed "outside the range" (belt.md 7.1). An Issue that an item of a range not ended (proposed, active or paused) names is shown once, in that range, under the range's project; an item of an ended range does not hide it. Under the filter of another project of the same repository it does not vanish either: it is listed with the held Issues, "in harbor's approved work #6", with no "Ask to start", since starting it twice from one repository would do the work twice. Two such ranges of two projects on one repository that both name it: it is shown in each, each under its own project, and the screen does not judge between them. The match is by repository and number, never by number alone: a range's repository is `projects[].repo` of its `ranges[].project`, and a candidate carries `next_work.candidates[].repo`. A candidate belongs to every project whose `projects[].repo` is its repository, case aside, and to every project a `next_work.left_out[]` entry of that repository names (section 2, "After Issue 415"). `projects[].repo` is null when the repository is not recorded, though the belt works such a project from its clone's origin: then the match is by the project's slug (`next_work.left_out[].project`, which the scan writes from the clone's origin; a candidate of that repository is matched once `ranges[].repo` exists, section 6). Every reference on the screen is written `project#N` (section 2, round 3); a line to type and a message carry `OWNER/NAME#N`.

One point where the owner's words and the record differ: the owner lists "matching no goal clause" among the reasons an Issue cannot go in. The scan does not leave such an Issue out: it is a candidate with `clause_id` null, ranked after the ones that name a clause. The drawing follows the record (a candidate tagged "no clause", ranked last). If the owner wants it under "cannot go in yet", that is a change to the scan, not to the screen.

### 3.2 Answer

| Part | Read field | State |
| --- | --- | --- |
| The entry: number, task, age, question | `pending[].id`, `.task_id`, `.created_at`, `.question`, `.status` | Today |
| The card's one-line heading | The kind of entry and the task's title: for a range's stop, `ranges[].stops[].kind` ("A decision on design", "on scope", ...) and `ranges[].items[].title` by the entry's `task_id`; for another question, "A question" and the task id; for a permission prompt, "A permission prompt" and the task id. Never a cut copy of the question | Today (a title for a task outside a range is missing, section 6: `runs[].title`) |
| Background, what each answer does, the recommendation and why | `pending[].context.background`, `.if_yes`, `.if_no`, `.recommend`, `.why` | Today |
| Which answer is the recommended one (the highlighted box) | `ranges[].stops[].recommend_answer`, by the entry's id; for another entry its own `pending[].recommend_answer` (Issue 1416) | Today, for every entry that was added with one |
| Its range and stop line | `pending[].stop_line`, `.range_id`, `.to` | Today (belt step 5, Issue 248) |
| A permission prompt | `pending[].kind`; of the worker's screen, the question's first line only and no context (the read surface shows no more); `pending[].plain` holds fixed words of what is asked and what yes and no do (Issue 1553) | Today |

One entry is shown large. Several are a list, oldest first, and the one opened is shown large. Entries `open` (the secretary has not escalated them) are not the person's yet: the screen shows only `escalated` ones as waiting, and counts the open ones in one quiet line ("2 with the secretary").

### 3.3 Watch

| Part | Read field | State |
| --- | --- | --- |
| The range, whole: one row per Issue with its place, stage, reason, age, pull request | `ranges[].items[]`: `issue`, `title`, `place`, `stage`, `why`, `since`, `task_id`, `pr`, `pr_title` | Today |
| The strip and the counts | `ranges[].places`, as it is: one count per place, all seven (`landed`, `closed`, `waiting_person`, `review`, `in_work`, `not_in`, `skipped`), in that order. `closed` (completed with no merge recorded) is shown apart from `landed`, with the mark `□`, the word "closed" and "no merge recorded" in its row: a close is not a landing (belt.md 7.1) | Today |
| "Did not start" inside the count of those being worked on | Not a place and not in `places`. An item counts as "did not start" by the same cross-check as a row of "Failures" (the row above on a failed launch): `place` `in_work`, the run of its `task_id` in `runs[]` has `status` `failed`, **and** that run's `stage` (its newest launch) is `failed`. The item's own `stage` `launch_failed` is not enough: the range's read gives it to every failed run, a worker that was verified and whose terminal later disappeared included. Such an item is shown in the band and in "Active now" by its anomaly's words ("its terminal is gone"), red, and is not counted as "did not start". Shown as "3 being worked on (1 did not start)", the red part of that piece of the strip and a red `!` on the row; the same run is in "Failures" | Today |
| Skipped, and why | `ranges[].skipped[]` | Today |
| An ended range | `ranges[].status`, `.ended_reason`; its list stays while it is the project's newest (belt.md 7.1) | Today |
| Failures: an open anomaly | `anomalies[]`: `task_id`, `rule`, `since` | Today |
| Failures: a failed launch | A run whose `runs[].status` is `failed` **and** whose `runs[].stage` (its newest launch) is `failed`: the launch never reached `verified`. Neither alone says it. The status alone does not: the anomaly `gone` also sets a run `failed` when a worker that had launched well loses its terminal; its newest launch is then `verified`, and the run is shown once, as that anomaly, never also as "launch failed". The stage alone does not: `makiba down` sets a launch's stage to `failed` while it suspends the run, and writes no `worker_spawn_failed`; a run `suspended` is shown as "suspended" under the runs, not as gone wrong. The reason is shown only from a `worker_spawn_failed` event whose `spawn_id` is the run's newest launch; an older launch's failure is never attached | The status and the stage today. The reason is derivable from the events (3.5): `worker_spawn_failed` carries the task (through its run) and the `spawn_id`, and the newest launch's `spawn_id` is that of the task's newest `run_taken` or `worker_spawned`. A launch that wrote neither cannot be tied, and the row then says "launch failed" with no reason; `runs[].launch_failed_reason` (section 6) would make it sure |
| Failures: the dispatcher is silent | `makibad.running`, `.heartbeat_at` | Today |
| Failures: the last scan failed | `next_work.status` `error`, `.error` | Today |
| Runs outside a range, stopped first | `runs[]`: `task_id`, `kind`, `project`, `status`, `stage`; the worker's state from `terminals[]` by the name `w-<task_id>`; the row's age is that of the state shown (2.5, Rows) | Today, without a title and without "since" for the run itself: missing |
| Order "stopped first" | Failed launch, then an anomaly, then `waiting_person`, then a terminal `blocked` or `idle`, then the rest by age (the age of 2.5, Rows) | Computed by the screen from the fields above |
| Closed today | Events `run_closed` since local midnight | Today, from the events |
| Pull requests: the heads CI is running on | `pr_watches[]`: `repo`, `pr`, `head_oid`, `task_id`, `started_at`. Only watches still `watching` are listed: a watch leaves the list the moment CI concludes | Today |
| Pull requests: what CI concluded | Not on `status`. The panel keeps its own list from the events: a `pr` event (`opened`, `pushed`) adds or replaces a row by `repo` and `pr`; `ci_completed` of the same `head_oid` sets its conclusion (`status`, `fail_count`, `total_checks`); `pr_merged` marks it merged; `run_closed` of its task with no merge removes it | Today from the events, as a stopgap; missing as a field (section 6), and built into the first version only with that field |
| The trail of one run | Events with that `task_id`, oldest first | Today; the screen keeps the events it has read, since `events` has no filter by task (section 6) |

The trail names each event in the person's words (`belt_dispatched`: "Dispatched by makibad"; `worker_spawn_verified`: "Launch verified"; `belt_stopped`: "Stopped for you"). A kind with no wording is shown by its name, never dropped.

### 3.4 The conversation

Decided by the owner on 2026-11-29 (Issue 713). This section is the one place that says what the conversation region is. It replaces the statements of sections 1, 2 and 2.1 that said otherwise; each of those is marked "replaced 2026-11-29" where it stands. Of the Issue's options, the owner took a variant of A. B, a floating window over the centre, and C, a region of its own at the side, are not taken.

**What it is.** A conversation panel attached to the foot of the centre column. It shows the secretary's terminal and nothing else: never a worker's terminal, and no control chooses another one (goal G1, one contact; section 8, the person is never called to a worker's terminal). The terminal is shown as it is (probe P12). The screen adds nothing to it and reads nothing from it. Every state the region shows comes from `terminals[]`, the row whose `role` is `secretary` (`state`, `since`), from `pending[]` and from the screen's own memory of its sends.

**Folded.** This is the default, and the region stays folded until the person opens it. It is one line, 44 px high, at the foot of the centre, under the selected view and over nothing. It holds, in this order:

- the word "Secretary" (`conv.secretary`), the secretary's state in the words of `term.*` and its age, counted from `terminals[].since` (2.5, the age at the right of a row);
- how many questions are with the secretary: the entries of `pending[]` that are `open`, not yet escalated (3.2; `conv.with_secretary`), left out when there are none;
- at the right, the button "Open the conversation" (`conv.open`).

The line is not drawn faint. It is a region's line like any other: ink text (`text`) on `surface-2`, a top rule in `border-strong`, and the state word in its colour. Two states change the whole line:

- **Waiting for your input.** While the secretary's `terminals[].state` is `blocked`, the line is amber (`wait` words on `wait-bg`, the amber mark) and reads "The secretary is waiting for your input" (`conv.waiting_input`) with the age. Amber is the colour of what waits for the person (section 2, rules of the look). This state wins over every other state of the line.
- **Sent.** After "Ask the secretary to look" (`act.ask_look`) or "Ask to start" (`ready.ask`), which send and do not open the panel, the line goes through two forms (the person, 2026-11-29). From the send it reads "Sent" (`conv.sent_only`). Once a read made after the send shows the secretary `working`, it reads "Sent · the secretary is working" (`conv.sent`), so those words are shown only while the work is seen. A read after that, with the secretary's `since` newer than the send and its state other than `working`, brings the line back to its ordinary form. If the secretary is never seen working (the message not taken, the secretary idle with an unchanged `since`), the line stays at "Sent" and never claims work. Its end says only that the secretary's terminal stopped working after the send. It does not say that the message was delivered, read or handled: the turn that ended may have been about something else, and the read surface ties no turn and no delivery to a message the person sent (it holds no message body, section 5; the delivery of a notice is D of section 6). So the line never says that the secretary answered, and the words stay "Sent", not "Done". It comes from the screen's own memory of the send, as "asked by you N min ago" does (4.1), and is lost when the screen restarts.

With no row of `role` `secretary` in `terminals[]`, the line says "No terminal of the secretary is recorded" (`conv.no_secretary`) and has no button. The fault itself, `secretary_gone` or `secretary_still`, is in the band of the whole organization (section 2, round 5).

**Open.** It has three sizes and nothing between them: the lower quarter of the centre column, the lower half of it, or the whole of it. There is no dragging to resize. A control in the panel's own top strip reaches each size from each other ("Quarter", `conv.size_quarter`; "Half", `conv.size_half`; "Whole", `conv.size_whole`). Opening always gives the quarter (the person, 2026-12-06, makiba-screen#120; until then there were two sizes and opening gave the half). While the panel is open:

- the selected view (the list of ranges, or any view the sidebar chose) shrinks to its one heading line;
- the answer card folds its background and what lies between its question and its buttons (the background, what each answer does, why), but it always keeps its one-line heading, its question and its buttons;
- "Failures" in the right column does not move, and neither does anything else outside the centre column (the sidebar, the top line, the band of the whole organization);
- at a quarter, the panel takes the lower quarter of the centre column and the card and the view's heading line share the rest, with the same scroll rule as at half;
- at half, the panel takes the lower half of the centre column and the card and the view's heading line share the upper half. If the folded card is still taller than its part, the question scrolls inside the card, and its heading and buttons stay (2.1);
- at whole, the panel takes every height of the centre column that the card's kept lines and the view's heading line leave. With nothing waiting there is no card, and the panel goes up to the view's heading line.

**What opens it**, and nothing else:

| Act | What it does |
| --- | --- |
| "Open the conversation" (`conv.open`) | Opens the panel at a quarter and moves the input to the terminal. |
| "Discuss it first" (`answer.discuss`) | Opens the panel at a quarter, moves the input to the terminal, and marks the card "Discussing" (`answer.discussing`). It sends nothing (2.4 as it was). The first build puts nothing into the input. The pending entry's number ("Question 27: ", `answer.discuss_input`) waits for a guarded input (below). The mark stays until the entry is no longer `escalated` or the panel is closed. The answer still goes through `answer` (section 4): the card's buttons are the one way to answer from the screen. |
| "Ask to change it" (`range.change`) | On every range that has not ended, proposed, active or paused (Issue 1180): its main use is to change the scope of a range in progress. Since 2026-12-01 (the owner's decision, makiba-screen#17) a press sends a fixed line to the secretary through `makiba send secretary`: "About approved work #36:" (`range.change_input`), built from the range's number only (section 4: no record text). Until then it worked as "Discuss it first" does (the owner, 2026-11-29) and sent no sentence. The range's proposal stays where it is, and approving still goes through "Approve exactly this" (section 4). |

**The number in the input** ("Discuss it first"; "Ask to change it" until 2026-12-01, since when it sends its line and puts nothing into the input). The first build puts nothing into the input (the person, 2026-11-29). The act only opens the panel and moves the input. Nothing that herdr offers today can put the text safely (`terminal.send` and `terminal.keys` in [hc.openrpc.json](../base/hc.openrpc.json)): the paste presses Enter, so it would send the text, and the keys are delivered after a few seconds of quiet without refusing a waiting dialog. A permission prompt or the person's own typing could take them. Probe P3 found that typing into a terminal the person also types in joins their draft (screen-acts.md section 3, outcome C). When herdr has an input that does not press Enter and checks, as it delivers, that the terminal is at its text prompt with no draft, the number is put then. The text is built from the number only (section 4: no record text) and is never followed by Enter.

**What does not open it.** "Ask the secretary to look" (`act.ask_look`) and "Ask to start" (`ready.ask`) send their fixed sentence and leave the region folded; the line shows "Sent", then "Sent · the secretary is working" once the work is seen.

**It never opens by itself.** An answer from the secretary, a new question, a new escalation, the secretary stopping at a prompt: none of them opens the panel. The terminal takes every key once it is open (section 9, Q7), so a panel that opened by itself would take the keys the person was typing elsewhere. New activity is told by the folded line instead: its colour (amber while the secretary waits for input), its state and age, and its count of questions.

**What closes it.** The same button on the line, which reads "Close" (`conv.close`) while the panel is open, and, where the panel is a herdr-app pane, the pane's own controls. Escape does not close it (the owner, 2026-11-29). Inside the panel every key goes to the terminal as it is, Escape included, so Escape interrupts the secretary's turn there as it does in any terminal. Closing gives every region back the height it had and keeps the input where it was before the panel opened. Selecting another view in the sidebar does not close it.

**Where there is no terminal** (the page on 127.0.0.1 of section 5, with no terminal beside it in the frame). The line looks the same and shows the same states. In place of the button it says "The conversation is in the terminal" (`conv.in_terminal`), followed by where that terminal is (section 10): the terminal's name as `terminals[].name` gives it ("terminal secretary", `conv.where`). Nothing more is on the read surface, and nothing more is invented. There is no input that only sends (it would give no answer back, since the read surface holds no message body) and no empty panel. "Discuss it first" sets the card's mark "Discussing" and sends nothing. "Ask to change it" sends its fixed line there too, since `makiba send secretary` needs no terminal beside the screen (since 2026-12-01; until then it did nothing there but the line).

**What the screen holds: only the line.** The screen draws the folded line and its states, the "Discussing" mark and the folds of the card and the view. The panel itself, the terminal at a quarter, half or whole, can be left to the frame: in herdr-app, a pane of the app that shows the secretary's terminal under the screen's region. The screen asks the frame to open, resize or close it, and is told when the frame closed it. The note is written so that either the screen or the frame may draw the panel, and the sizes above hold for both.

**Keys.** F6 reaches the line as the last region (2.5). Enter on "Open the conversation" opens the panel, and the input goes to the terminal. From then on the terminal takes every key, Escape included; the panel is closed by the line's button or the pane's own controls. The way back out by keyboard is the frame's, not a key the screen takes from the terminal. In herdr-app it is the pane's own keys for moving the focus between panes, which reach the line's button, the answer's buttons and the size control again. A frame that has no such key cannot hold the panel, since a keyboard-only person would be shut in the terminal. This is a check of the frame's build: open, go back to the screen, close, all without a pointer.

### 3.5 The inventory: every part against the read surface of 2026-11-24

Read against the code at the base of Issue 394 (`src/status_local.rs`, `src/daemon/belt.rs` `read_ranges`, `src/daemon/triage.rs`, `src/daemon/prwatch.rs`) and spec sections 10 and 12. **Given**: a field prints it as the part shows it. **Derivable**: the screen computes it from given fields, by the rule written. **Missing**: neither output carries it; the letter names the addition proposed in section 6 (each its own Issue), or the Issue that already holds it. The fixture of [screen-fixture/](screen-fixture/) has every given field, and the drawing shows every missing one as a gap.

The fixture: `status.json` is one object of `makiba status --json` and `events.json` one page of `makiba events --json`, with the field names and the nesting the code prints, in its order. Every value is invented: the projects `loom` (repository `example-org/loom`) and `atlas` (no repository recorded), the account `example-maintainer`, the titles, the heads and the times. It was written from the code and the spec, not exported from a running organization: the sandbox of this task cannot open a `state.db`. It is read as at 2026-11-24T10:00:00Z; every age in the drawing is counted from that time. What it holds (round 3, and Issue 415): five projects, `atlas` (no repository recorded), `harbor`, `loom` and `quill` (`example-org/...`), and `harbor-site`, which registers `example-org/harbor` a second time with the base branch `site`; range 3 of `loom` active with twelve items in all seven places (a launch failed, a merge through the gate, a merge by hand, a pull request closed and reopened outside makiba, one under watch, one passed), range 5 of `quill` and range 6 of `harbor` active, range 7 of `harbor` proposed to replace range 6 (a launch failed and an error in harbor, a question in quill), range 4 of `atlas` proposed with its read, range 2 of `loom` ended and replaced with one run left whose terminal is gone; four one-off runs (one of them, `site-search`, of `harbor-site`, in review with its pull request 129 of `example-org/harbor` under watch), five pending entries (four escalated, one of them a stop of range 5 as a whole, with no task, written by `makibad` when its `budget_tasks` was spent; one permission prompt still with the secretary), five open anomalies (one of the whole organization, with no task: `binary_replaced`), two watches, a scan with nine candidates over three repositories and seven left out (the held `#33` of `example-org/harbor` once for `harbor` and once for `harbor-site`, as `triage.rs` writes it; `loom#72` as `goal_clause_unreadable`, Issue 959), recorded whole in its event as `status_local::next_work` reads it back, and seventy-four events (the notice written after the merge by hand among them), among them the whole trail of one task. Numbers collide across repositories on purpose: `loom#56` and `quill#56`, and the pull requests `loom#127` and `harbor#127`.

**Top line**

| Part | Field | State |
| --- | --- | --- |
| The organization's name | none | Missing (E). Drawn as a gap |
| "Needs you N" | `pending[]` with `status` `escalated` | Given (a count) |
| "Failed N" | `anomalies[]`, plus each run with `status` `failed` and `stage` `failed`, plus `next_work.status` `error`, plus `makibad.running` false | Derivable (3.3: a run `failed` whose newest launch is `verified` is its anomaly, counted once) |
| "unattended N" | The handling state of 4.1 | Derivable only in part: whether a notice was delivered and whether the secretary looked are missing (D), so every row with no other sign counts here, 3 of 4 in the fixture (question 6) |
| "Running · updated N s ago" | `makibad.running`, `.heartbeat_at`; the age of the screen's own read | Given |

**Hand over work**

| Part | Field | State |
| --- | --- | --- |
| The selected range: id, project, status, terms | `ranges[].id`, `.project`, `.status`, `.issues`, `.takes`, `.at_once`, `.budget.fixes` | Given |
| Tasks and hours used | `ranges[].used.counted` of `.budget.tasks`; `.used.hours` of `.budget.hours` (null: no hour budget, the meter is not drawn) | Given |
| Approved when, by whom, merges approved by whom, new Issues let in or asked | `ranges[].approved_at`, `.approved_by`, `.approval_mode`, `.follow_ups` | Given |
| Which range is selected | `ranges[].status`, `.places`, the runs of its items | Derivable (2.1) |
| The other ranges' lines | `ranges[]` other than the selected one: id, project, status, `ended_reason`; "1 task left" is its items with a `task_id` whose run is in `runs[]` | Derivable |
| A proposal: what it may let in, the read, the brief | `ranges[].issues`, `.takes`, `.candidates[]` (`issue`, `title`, `admitted`, `left_out_why`, `design_only_waits`), `.read_id`, `.read_at`, `.read_complete`, `.brief_head` | Given |
| A reference of a project with no repository | `projects[].repo` null: `<project>#N` | Derivable; the repository the belt resolved is missing (H) |
| Ready to start | `next_work.candidates[]`: `repo`, `issue`, `title`, `clause_id`, `clause_heading`, `size`, `size_estimated`, `why`, `recommended`; `.scanned_at` | Given |
| Ready, minus what a range already holds | A candidate whose `repo` and `issue` match an item of an active or proposed range is shown there only (#60 in the fixture) | Derivable (3.1) |
| Not ready yet: the reason | `next_work.left_out[]` with an `issue`: `kind`, `reason` | Given |
| Not ready yet: the title | none | Missing (B). Drawn as a gap |
| Projects not ranked | `next_work.left_out[]` with a null `issue` | Given |
| Why the list is empty, the scan cut short | `next_work` null, `.status`, `.error`, `.input_truncated`, `.candidates_not_recorded`, `.left_out_not_recorded` | Given |

**Answer**

| Part | Field | State |
| --- | --- | --- |
| The entry: id, task, age, question whole | `pending[].id`, `.task_id`, `.created_at`, `.question` (only its first line for a permission prompt) | Given |
| The kind in the heading | `ranges[].stops[].kind` by the entry's id ("A decision on design"); "A question" otherwise; "A permission request" for `pending[].kind` `prompt` or `pending[].plain.fixed.case` `permission_unknown` | Given |
| The title in the heading | A range's task: `ranges[].items[].title` by `task_id`. A one-off task: none | Given for a range; missing for a one-off task (A), drawn as a gap |
| Background, if yes, if no, recommendation, why | `pending[].context.*`; a null part is said in words, it is not a gap | Given |
| Which answer is recommended | `ranges[].stops[].recommend_answer` | Given for a range's stop; for another entry only `context.recommend`, as text |
| "1 more question is with the secretary" | `pending[]` with `status` `open` | Given |

**The conversation**

| Part | Field | State |
| --- | --- | --- |
| The bar: state and age | `terminals[]` with `role` `secretary`: `state`, `since` | Given |
| What is said | none, by design | Not on the read surface; in herdr-app the terminal itself (3.4). Drawn as one gap |

**Progress**

| Part | Field | State |
| --- | --- | --- |
| A failure: an anomaly | `anomalies[]`: `task_id`, `rule`, `since` | Given |
| A failure: a launch that failed | `runs[].status` `failed` and `.stage` `failed` | Given |
| Its reason | The newest `worker_spawn_failed` of the task whose `spawn_id` is that of the task's newest `run_taken` or `worker_spawned` | Derivable from the events ("no first turn within 120 s" in the fixture); sure only with G |
| Its title | A range's task: `ranges[].items[].title`. A one-off task: none | Missing for a one-off task (A) |
| Who is on it: needs your answer | An escalated `pending[]` of the row's task | Given |
| Who is on it: nobody (the two anomalies of the secretary) | `anomalies[]` `secretary_gone`, `secretary_still` | Given |
| Who is on it: with the secretary, told N min ago | The delivery of the row's notice | Missing (D) |
| Who is on it: looking | The secretary's last act on the task | Missing (D); today only from the secretary's events with that task id |
| The band and its counts | `ranges[].places`, `.items[].place` | Given |
| "(1 did not start)" in the band | An item `in_work` whose run is `failed` with `stage` `failed` | Derivable (3.3) |
| Active now: place, stage, reason | `ranges[].items[]`: `place`, `stage`, `why`, `task_id`, `issue`, `title` | Given |
| Active now: how long in review | `items[].since` of a review item is its dispatch, not when it went into review | Missing (J); the drawing shows the age of the newest pull-request event instead, from the events |
| "checks running", "checks failed", "reopened · checks not watched" | Stage `ci` covers all three: the read gives `ci` to every head whose newest watch has not passed (running, failed, or ended because the pull request closed). Told apart by `pr_watches[]` (watching), the newest `ci_completed` (failed) and `pr_closed` / `pr_reopened` / `ci_watch_failed` (closed, reopened) | Derivable from the events; a field per pull request is missing (C). The wording of 2.4 was corrected: `ci` alone is not "checks running" |
| "checks passed · ready to merge" | Stage `to_land` | Given |
| Merged, through the gate or by hand | `pr_merged`: `merged_via` (`gate` or `hand`), `merged_by`, `head_oid`, `merge_commit` (Issue 388); a merge recorded before Issue 388 has none of the first three | Given, in the events only; on `status` only `items[].pr` and `.pr_title` |
| A pull request closed outside makiba, reopened | `pr_closed` (`repo`, `pr`, `title`, `task_id`), `pr_reopened` (`repo`, `pr`, `task_id`) (Issue 388) | Given, in the events only |
| The secretary was told of a hand merge, a close, a reopen | A `message_sent` of `makibad` with the task, right after; the body is not on the read surface | Derivable that a notice was written; whether it was delivered is missing (D) |
| The merge state: mergeable, behind, in conflict | none (Issue 387 reads `mergeable` and `mergeStateStatus` in the same state read; not yet merged) | Missing (Issue 387, then C). Drawn as a gap on each open pull request |

**Several repositories (round 3)**

| Part | Field | State |
| --- | --- | --- |
| The project of a row | **A row with a task is its task's project's**, never one found from its repository (Issue 415). A range's item: `ranges[].project`. A run: `runs[].project`. A failure: the project of its run (`anomalies[].task_id`, or the failed run). A question: `pending[].task_id` to `runs[].project`; a question with no task (a stop of a whole range: `budget_tasks` or `budget_hours` spent, written by `makibad` with `task` null) through the `belt_stopped` whose `pending_id` is its id, to that event's `range_id` and the range's `project`. A pull request: its task's run in `runs[]`; a closed task through its `belt_dispatched` to `range_id` and the range's `project`, and, when that range is no longer in `ranges[]` (an ended range whose runs are all closed and which is not its project's newest), the `project` of that range's `range_proposed` in the events read. **A row with only a repository is under every project of it**: a candidate (`next_work.candidates[].repo`, to every project whose `projects[].repo` it is, case aside, and every project a `left_out[]` entry of that repository names); a pull request of a closed one-off task, or of a range task whose `range_proposed` is older than the pages read (`repo` of its event, the same way, and it says that its project is not known). A left-out entry carries its own `project`; entries with a repository equal in repository (case aside), number, `kind` and `reason` are one row, under the projects they name and every project whose `projects[].repo` is that repository (an entry cut at the bound of 100 does not take its project away); an entry with a null `repo` is never merged | Derivable for every row; given for ranges, runs and left-out entries |
| A repository registered by several projects | `projects[]` with the same `repo`, case aside. A row with only a repository is one row over every repository, counted once, written with the first of its projects by name and "also under" the others; under one of its projects' filters it is written with that slug and counted in that project's numbers. A project's view heading names the others ("shared with harbor") | Derivable (section 2, "After Issue 415") |
| `project#N` | The slug (`projects[].slug`) and the number | Derivable; the slug is unique in the organization |
| The per-repository counts of the top line and the sidebar | The same rows as the totals, grouped by their project | Derivable |
| A failure of the whole organization | A row with no project: an anomaly with a null `task_id` (`binary_replaced`, `holding_unreadable`), `secretary_gone`, `secretary_still`, a silent `makibad` (`makibad.running`), a failed scan (`next_work.status` `error`, which spans every repository) | Given; it is counted as "organization" in the top line, comes first in "Failures", and is shown under every filter, never hidden by one |
| A row of a closed run (a pull request merged today) | `task_id` of `pr_merged` to its range's project, as "The project of a row" says; for a one-off task, `repo` of `pr_merged` to every project of that repository; the run itself is no longer in `runs[]` | Derivable from the events |

**Behind the tabs**

| Part | Field | State |
| --- | --- | --- |
| All approved items | `ranges[].items[]` in its order | Given |
| One-off tasks: id, kind, project, status, the state and its age (2.5, Rows) | `runs[]` with no range item naming its `task_id`; `terminals[]` by `w-<task_id>`; `pending[]`, `anomalies[]`, `pr_watches[]` and the events for the age of the state shown | Derivable (no `range_id` on a run: a run is a range's when an item of a range names it) |
| One-off tasks: title, start, Issue, range | none | Missing (A). Drawn as a gap |
| One-off tasks: waiting for you, woken | `runs[].waiting`, `.unparked` | Given |
| Pull requests: the open ones of runs not closed | The `pr_opened` and `fix_pushed` of tasks in `runs[]`, with what the events say of each head (above) | Derivable from the events; missing as a field (C) |
| Pull requests: the title | Only `pr_merged` and `pr_closed` carry one; for a range's task the item's title stands in | Missing for an open pull request of a one-off task (C). Drawn as a gap |
| Pull requests: merged today | `pr_merged` since local midnight | Derivable from the events |
| Task history | Every event with that `task_id`, oldest first; the review rounds (`codex_round_started`), the report (`worker_reported`, written for every worker report, its `review` null when there is none, Issue 409), the gate (`acceptance_gate`) | Given in the events; a filter by task is missing (I) |
| Instructions | `ranges[].brief_head` | Given |

What the inventory changed in this note: the launch-failure reason moves from missing to derivable (3.3); the wording `stage.checks_running` was wrong for stage `ci` and is corrected (2.4); a review item's age is not its time in review (J); the organization's name has no field (E); the merge state is Issue 387's.

## 4. Acting from the screen

Reading needs no key. Every act is a verb of the door, sent as the person's `makiba` sends it; the screen adds no verb and no way around one.

| Control | Verb | Key | Note |
| --- | --- | --- | --- |
| Answer yes / Answer no, with a note | `answer <pending id> yes\|no [--note]` | Person | `stale` or `conflict` is shown in the entry; nothing is retried. |
| Discuss it first | none | none | Opens the conversation at a quarter, moves the input to the secretary's terminal, and marks the card "Discussing". The first build puts nothing into the input (3.4). |
| Ask to change it | `send secretary` with the fixed line "About approved work #N:" (`range.change_input`), built from the range's number only | Person | On every range that has not ended (Issue 1180). Since 2026-12-01 (the owner, makiba-screen#17; 3.4). Until then: as "Discuss it first", without the card's mark, and no sentence was sent. As a line: `makiba send secretary 'About approved work #36:'` |
| Open the conversation, Close, Quarter, Half, Whole | none | none | Inside the screen, or asked of the frame that draws the panel (3.4). Escape is not one of them: inside the panel it goes to the terminal. |
| Approve exactly this | The door's `range` `approve` with `read` set to the `ranges[].read_id` the screen showed | Person | A newer read is `stale`: the screen shows the new read and asks again. The person's command names the read and the mode it approves: `makiba range approve <id> --read <read id> --mode <mode>` (`--read` since Issue 408, `--mode human\|acceptance` since Issue 326), a read that is not the newest or a mode that is not `makibad`'s being `stale`. The read-only screen's line to type is that line, with the read and the merge approval mode the screen showed, and without `--yes`: the command prints the draft and its read and asks. It is shown only after the person has typed the range id shown into the screen (Issue 570; screen-acts.md section 5), and a range whose mode is not known has no line. |
| Hold new tasks | `range pause <id> --reason` | Person | The reason is asked for; "paused from the screen" when left empty. |
| Start new tasks again | `range resume <id>` | Person | |
| End after running tasks | `range end <id>` | Person | Asks once: work already running goes on to its end. |
| Ask for this | `send secretary <text>` | Person | A fixed sentence naming the repository and the number only: "Please take up OWNER/NAME#N." For a repository that several projects register, it also names the project: "Please take up OWNER/NAME#N for the project <slug>.", the slug of the filter, or of the choice the person made among the row's projects (section 2, "After Issue 415"); a slug outside the characters makiba allows in one (letters, digits, `.`, `_`, `-`, not starting with `.` or `-`) gives no sentence. No title: the secretary reads the Issue. The secretary decides how; the screen dispatches nothing. |

"Ask to start" is a message and not a `dispatch` so that the secretary stays the one contact (goal G1) and the brief stays the secretary's work. A new range is drafted in the conversation (belt.md section 1); the screen has no form for one.

This is a trust boundary, and it is designed separately before any of it is built: a program other than the person's shell would send requests with the person key. The questions that design must answer: who holds the key (the screen's own process reading `person.key` as `makiba` does, or the screen running the `makiba` binary); how a page's requests are told from another local program's (a page on 127.0.0.1 can be asked by anything on the machine, an agent included, unless its sandbox has no route there); and that a click is recorded as the person's act through the screen (`commands.actor`). Until that design is agreed, the screen is read-only and each control shows the line to type instead (`makiba answer 14 yes`), which the person runs in their shell.

A line to type is an output that ends in the person's shell, so it never carries record text: no title, no question, no reason, nothing that came from GitHub or from an agent. It is built from the verb, numbers (a pending id, a range id, an Issue number) and the repository as `OWNER/NAME`, taken from `projects[].repo` and shown only when it matches the characters GitHub allows in an owner and a name (letters, digits, `-`, `_`, `.`); a repository that does not match gets no line, and the control says so. Any value that must appear is one single-quoted shell word, with a single quote inside it written as `'\''`. The note of an answer is typed by the person in their shell, not carried by the line. The same rule holds for a door request once the screen acts: the fixed sentence of "Ask to start" carries the repository and the number, never the title.

### 4.1 "Failures": who is handling it, and what can be done

A row that only shows leaves the person asking whether anyone is on it (the owner, 2026-11-23). Each row says who is handling it, and carries its actions in place.

**Who is handling it**, the first that holds:

| State | Shown as | Read from | State of the field |
| --- | --- | --- | --- |
| Waiting for your decision | Amber, "Needs your answer", and the action "Show the question", which shows that entry in the answer card. | An `escalated` entry of `pending[]` with the row's `task_id`. | Today |
| Nobody is acting | A filled red mark, "Nobody is on it": the only filled mark in the list, so it cannot be taken for the others. The top line counts these apart ("Failed 6 · unattended 2"), and the fold line of a capped list says how many of the hidden rows are in this state. | Any of: the row is one the secretary cannot handle (`makibad` silent); `secretary_gone` or `secretary_still` is open in `anomalies[]` (spec section 11: the secretary's status has not changed while a worker's anomaly is open); or there is no act by the secretary on the task since the row began (the sign "looking" of the next state) and the notice of the row was not delivered. An act by the secretary since the row began always wins over an undelivered notice: the row is then "With the secretary". | The two anomalies today. Whether the notice was delivered: missing (section 6). |
| With the secretary | Plain outline, "With the secretary", then what is known: "told N min ago", and "looking" when the secretary has acted on the task since. | Told: the row's notice to the secretary is `delivered` (spec section 11, "Told to"; the delivery ledger). Looking: an act by the secretary on the row's task after the row's `since`. The events give this only in part: an event whose actor is `secretary` and whose `task_id` is the row's (a message sent to the worker, a close). They do not give it for the commonest act: a `pending add` or `escalate` by the secretary leaves `command_received` with no task id, and the `belt_stopped` of an escalation is written by `makibad`. An entry of `pending[]` is no sign by itself either: `makibad` makes one for a permission prompt with no act of the secretary. | "Told": missing (section 6). "Looking": today only from the secretary's task-linked events; for the rest it needs a record of the secretary's last act on a task (section 6). Until both exist, a row with no readable sign, a secretary working through a pending question included, is shown as "No sign that anyone is on it", in the red of "Nobody is on it": the wording says that the screen sees no sign, not that nobody acts. |

**What can be done**, per kind of row. Each control is a verb of the door or a move inside the screen; in the read-only version each verb is shown as the line to type, built by the rule above (the verb, numbers, a task id and a kind; never record text).

| Row | Controls | Verb or line |
| --- | --- | --- |
| Every kind | "Ask the secretary to look" | `send secretary` with a fixed sentence that carries only the kind and the task id: "Please look at <kind> on task <task id>." The kind is one of the screen's own fixed words (`launch_failed`, the anomaly's rule name from spec section 11, `scan_failed`), never text from a record. The task id is shown only when it matches letters, digits, `.`, `_` and `-`; otherwise the sentence names no task and the control says so. As a line: `makiba send secretary 'Please look at launch_failed on task r2-301.'` |
| `makibad` silent | The line `makiba up`, always as a line to type, also once the screen acts: `up` runs from the person's login shell, never over the door (spec section 12). | `makiba up` |
| A failed launch | "Ask the secretary to look"; "Show its history" (the tab Task history, on that task); "Abandon and close…". | "Abandon and close…" is `makiba close <task id> --abandon` behind a confirmation that says what it does: the run is abandoned, its work is not landed, and who abandoned it is recorded. In the read-only version the confirmation is the line with that sentence over it, and the line is shown only after the person has typed the task id shown into the screen (Issue 570; screen-acts.md section 5): the command itself asks nothing more. |
| Relaunching | No control. Nothing retries a failed run today: `makiba up` brings back suspended runs only, never a failed one. | The screen asks the secretary ("Ask the secretary to look" with the kind `launch_failed`); it never dispatches. |
| An anomaly of a worker | "Ask the secretary to look"; "Show its history". | As above. |
| A failed scan | "Ask the secretary to look" with the kind `scan_failed` and no task. | As above. |
| A row waiting for your decision | "Show the question". | A move inside the screen. |

After "Ask the secretary to look" the row says "asked by you N min ago" from the screen's own memory of the send (the read surface shows no message body, so a `message_sent` cannot be tied to a row); the control stays, so the person may ask again. Each control of a row is a button of one line; a row with its mark and its buttons is three lines, and the cap of three rows (2.1) holds.

## 5. Where it runs

**Decided (the owner, 2026-11-30, answering the study of Issue 52, [screen-home.md](screen-home.md), PR 937): the frame is herdr-app** (question L2). Probe P17 gave outcome B ([probes.md](probes.md) P17, result [probes/p17-issue-404.md](probes/p17-issue-404.md)): M1 yes, M2 yes by `extension`, M3 no, since a mod of herdr-app has no web view. So the screen is built for the app and the page on 127.0.0.1 is not built.

- **The model and its words stay in makiba**: `src/screen.rs` and `roles/locale/screen/*.tsv` (section 11), with the read surface and their tests.
- **The frame is a herdr-app mod in a repository of its own, `suisya-systems/makiba-screen`** (option C of screen-home.md, question W4): its `mod.json`, `main.js` and install notes.
- **The frame reaches the model only through the read-only verb `makiba screen` of Issue 939** ([spec/verbs/screen.md](spec/verbs/screen.md), `src/screen_verb.rs`): `makiba screen model` gives the model of the current status, `makiba screen history --task <task_id>` one task's history and `makiba screen confirm --control <json> --typed <text>` the gated line of a typed confirmation, each as one JSON object that carries `interface`, the version of its shape (`screen::INTERFACE`, 2 since Issue 721; a field added beside the others does not raise it). The mod runs that verb with the `makiba` on the base's machine and draws what it returns; it holds no copy of the model, the history or the confirmation rule.
- **The screen stays read-only** (the person's decision on outcome B, [screen-acts.md](screen-acts.md) section 3): each control shows a line for the person to type.
- **The frame's pull requests land, for now, by the person's hand**, after the person has installed and tried them (question G1): no worker can run herdr-app or install a mod. How the person does it is in the runbook [herdr-app.md](../runbooks/herdr-app.md), section 4.

The comparison and the measurement below are the record of how this was decided. The table is as it stood before P17. The measurement has since answered the herdr-app column: reading `status --json`, yes (M1: the mod runs `makiba` on the base); acting with the person key, yes by `extension` (M2), not used, since the screen is read-only; and makiba ships nothing into the app (the mod lives in `suisya-systems/makiba-screen` and runs the `makiba` on the base).

| | In herdr-app | A page on 127.0.0.1 |
| --- | --- | --- |
| The conversation at the centre | The terminal itself (P12), as a panel at the foot of the centre (3.4). | Not there. A text box that sends to the secretary gives no answer back, since no message body is on the read surface; the person keeps a terminal beside the page. The line says "The conversation is in the terminal" and where it is, with no input and no empty panel (3.4). |
| Reading `status --json` and `events --json` | Not measured (M1 below). | A process the person starts (`makiba screen`) reads them as `makiba status` does and serves the page. |
| Acting with the person key | Not measured (M2). | The process holds the key; the questions of section 4. |
| What makiba ships | Whatever the app loads; not known. | Part of the one binary (goal G10). |
| Works when the app is not installed | No. | Yes. |

The measurement, to be run by the owner on the machine where the app runs, with a real organization up. Each row is a yes or no with the version of `hc` and of the app, recorded in [probes.md](probes.md) as probe P17 (script `scripts/probes/p17-screen-place.sh`, Issue 404):

| # | Question | Passes when |
| --- | --- | --- |
| M1 | Can something the app shows, on the machine registered for makiba's session, obtain the output of `makiba status --json`? By which way: running the command on that machine, or a request to 127.0.0.1 of the base's host. | The JSON of a running organization is displayed inside the app, refreshed without the person's hand. |
| M2 | Can it run `makiba answer <id> yes` as the person, outside any agent's sandbox, and show the result? | The entry becomes `answered` and `commands` records the person as the actor. |
| M3 | Can the app show a page served on 127.0.0.1 of the base's host beside a terminal? | The page is displayed beside the secretary's terminal and refreshes. |
| M4 | What an addition to the app is made of and how it is installed, in one paragraph. | Written down. |

What follows from it:

- M3 passes: one thing is built, the page; the app frames it beside the terminal. This is the recommended outcome, since the page also works without the app.
- M1 passes and M3 does not: the screen is built for the app; the page is not built.
- Neither passes: the page, with the person's terminal beside it, and the centre column is given to "what waits for you" and the range.

Either way the parts and their read fields (section 3) are the same, so the model under the screen is built once: a function from the two JSON outputs to what each part shows (the order "stopped first", the wording of each event, the reason a list is empty). It is plain code with no place attached and is what the declared test covers.

## 6. What the read surface lacks

Since then the read surface has come to give A, B, C (with the merge state), D, E, F, G, I and J, and `makiba range approve` takes `--read` and `--mode`; section 11 says what the model reads in their place. The table below is kept as the design record.

Each is a small addition to `status --json` (or `events`) with a row in the table `Status field` and in `tests/read_surface.rs`; each would be its own Issue, before or with the code of the screen. None blocks the drawing, which draws each as a gap. The letters are those of the inventory (3.5); brought up to date on 2026-11-24 (Issue 394): E, J and the merge state are new, G is now a convenience (the reason is derivable), and C takes in what Issue 388 added to the events.

| | Field | For | Without it |
| --- | --- | --- | --- |
| A | `runs[].title`, `runs[].since`, `runs[].issue`, `runs[].range_id` | "One-off tasks", the heading of a one-off task's question or failure, the trail's heading | A run outside a range is shown by its task id only, with the age of its state (2.5, Rows), and its title is a gap. Whether a run is a range's is read from the ranges' items. |
| B | `next_work.left_out[].title` | "Not ready yet" | The row shows the number and the reason; the title is a gap. |
| C | `pull_requests[]`: every pull request of a run not closed, with `repo`, `pr`, `title`, `head_oid`, `task_id`, `ci` (`running`, or the newest conclusion at that head, or `not_watched` after a reopen), `state` (`open`, `closed`, `merged`, with `merged_via` and `merged_by`), and the merge state once Issue 387 reads it | Pull requests; telling "checks running" from "checks failed" and "reopened" in "Active now" | `pr_watches[]` lists only watches under way and `items[].stage` `ci` covers three states, so the screen folds `pr_opened`, `fix_pushed`, `ci_watch_started`, `ci_completed`, `ci_watch_failed`, `pr_closed`, `pr_reopened` and `pr_merged` itself. An open pull request of a one-off task has no title. |
| Issue 387 | The merge state of a pull request (`mergeable`, `mergeStateStatus`: in conflict, behind the base, blocked), read in the same `gh pr view` as Issue 388's state | Pull requests: whether a passed one can be merged as it is | Not shown; a gap on each open pull request. |
| D | `anomalies[].notice` and the same for a failed launch: to whom the row was told and whether that notice is `queued` or `delivered`, with the time; `runs[].secretary_acted_at`: when the secretary last acted on the task through the door, and by which verb (or a `task_id` on `command_received`) | "Failures": who is handling a row (4.1); the top line's "unattended N" | A row with no other sign is "No sign that anyone is on it", and counted as unattended. |
| E | The organization's name (the base's session, or a name the person sets) | The top line | A gap; the screen could name itself after the one project when there is one. |
| F | `conversation_language`, as resolved | Where the display language starts (2.2) | Built (Issue 770): `status --json` carries `conversation_language`, the organization's setting, else the reading process's environment (spec section 13), null when that names none. The display language starts from it; the switch in the top line overrides it. |
| G | `runs[].launch_failed_reason` (the newest launch's `failed_reason`) | Failures | Derived from the events (3.3); a launch that wrote neither `run_taken` nor `worker_spawned` has no reason. |
| H | `ranges[].repo`: the repository the belt resolved for the range | The match of a range's items with `next_work`, and `OWNER/NAME#N` | With a null repository the screen matches by the project's slug and the number, and writes `<project>#N`. |
| I | `events --task <task_id>` | The trail of an old run | The screen keeps what it has read; a run older than its memory is read again from event 0. |
| J | `ranges[].items[].since` of a review item as the time it went into review (today it is the dispatch) | "Active now": how long a task has been in review | The age of the task's newest pull-request event, from the events. |
| - | `pending[].stop_line`, `.range_id`, `.to`, and the `belt[]` rows (belt.md section 7, step 5) | The entry's range; what stopped and why, per task | Built (Issue 248, belt.md 11.5). |
| - | `closed_today[]`, or runs closed since a time | "Closed today", "Merged today" | Folded from `run_closed` and `pr_merged`. |

The rule behind the list: the screen states nothing `makibad` could state. Folding events in the screen is accepted for the trail, which is the events, and is a stopgap everywhere else.

## 7. The order of building

Nothing starts before the owner agrees to the drawing.

| Step | What | Needs | Declared test |
| --- | --- | --- | --- |
| 0 | The drawing agreed; the measurement of section 5 run and recorded. | The owner | none (documents) |
| 1 | The model: from `status --json` and `events --json` to the parts of section 3. Read-only. | Step 0; the read surface as it is | `tests/screen_model.rs`: from a recorded status with one escalated entry, one failed launch and a range of mixed places, the model gives the entry with its context, "went wrong" with the failed launch, the range's rows in the read's order, and the runs with the stopped ones first; from a status with `next_work` null, in error, with no candidates, and with a positive count but null lists, four different lines for the empty list; a failed run shown as "launch failed" with no reason (the reason is asserted only once `runs[].launch_failed_reason` exists, section 6) and a suspended run not shown as gone wrong; with two projects, every reference as `project#N` and every line to type and message as `OWNER/NAME#N`; with two projects on one repository (Issue 415): a candidate one row over every repository, counted once and "also under" the other, and one row under each project's filter, counted in each; two left-out entries of one Issue one row naming both, and a list cut between them still showing the row under both projects; two `no_repository` entries of two projects two rows; a project whose `repo` is null keeping its left-out rows through their `project`; the second project's run and its pull request under that project only; an "Ask to start" over every repository giving one sentence per project, each naming its slug; a merged pull request of a closed one-off task under both projects; a merged pull request whose range is not in `ranges[]` given its project through `range_proposed`; an unfinished item of an ended range not hiding its Issue from "Ready to start"; an Issue of a shared repository in one project's range shown in that range, and under the other project's filter as held by that range, with no "Ask to start"; `left_out_not_recorded` above 0 shown as "N more entries not listed"; a range whose `places` holds a `closed` item and an in-work item of stage `launch_failed`: the counts are those of `places` with `closed` on its own, and the in-work count carries "1 failed to start" without leaving the in-work total; the headings of the tabs (each with its count; red when something behind it failed, else amber when something behind it waits for the person, else plain, with how many); "Active now" as the range's items that are failed to start, waiting, at work or in review, stopped first; every line to type, built from fixtures whose Issue titles, questions and reasons hold a double quote, a single quote, a backtick and `$(touch <a file>)`: no line contains any of that text, and each line, run by `sh` with a `makiba` that only records its arguments, creates no file and passes exactly the verb, the numbers and the repository; a repository name outside the allowed characters gives no line; a replaced range that still has a run not closed: it is offered, selecting it gives its band, its items and its brief, and its run is not among "One-off tasks"; `left_out` entries with a null `issue` (a whole repository, and `no_repository` with a null `repo`): named by project, listed apart, and absent from the count of held Issues; an entry's heading (one line from the kind and the task's title, never from the question) and its question present once; a proposed range whose approval shows every number of `issues` and `takes` whole; five ranges, of which three lines are shown and "2 more ranges"; for "Failures", a row in each handling state: an escalated entry of its task (waiting for your decision), `secretary_still` open (nobody is acting), an event of the secretary on its task after it began (with the secretary, looking), the same with its notice still not delivered (with the secretary all the same), an open entry that `makibad` made for a permission prompt with no event of the secretary after it (no sign that anyone is acting), and none of these (no sign that anyone is acting); a worker verified and then gone: one row, the anomaly `gone`, and no "launch failed" row, and in its range the band counts it among those being worked on with no "did not start" and "Active now" shows it by the anomaly's words; a real sequence in which the secretary adds a pending question on a failing task and escalates it, recorded as `makibad` writes it (a `command_received` with no task id, a `belt_stopped` by `makibad`): the model gives "No sign that anyone is on it" before the escalation and "Needs your answer" after it, and never "With the secretary, looking" from the entry alone; a run `failed` with its newest launch `failed`: one "launch failed" row; six rows gone wrong, one of them a failed scan with no task: three shown, "3 more", and the tab "Failures" holding all six with their controls; the top line's count of rows with nobody acting; the line of "Ask the secretary to look" holding only the fixed kind and the task id, with a task id outside the allowed characters left out; `makiba up` for a silent dispatcher; `close <task> --abandon` only behind its confirmation; no control that dispatches or relaunches; a range of a project whose `repo` is null, referenced as `<project>#N`; every word the model gives to a view found in the wording table of 2.4, and none of makiba's own terms (range, run, place, stage, scan, belt, anomaly, dispatch, launch, brief) in any of them; the top line at four widths (whole; the name dropped; "Display" and "Running · 3 s"; wrapped), the two counts whole in each; the caps of 2.1 (three of six things gone wrong and "3 more", the strip as numbers above twelve items); and every wording read from the one table of 2.2, with a missing key shown by its record name. |
| 2 | The frame: the herdr-app mod of `suisya-systems/makiba-screen` (section 5), read-only, each control showing the line to type. It reaches the model only through `makiba screen model\|history\|confirm` and draws only the interface version it was written for. | Step 1; the verb `makiba screen` (Issue 939, built) | In makiba, `tests/screen_verb.rs` (Issue 939): the verb's three parts give the model, a task's history and the gated line as JSON with `interface`, and it writes nothing. The mod's own checks are in its repository; no agent runs herdr-app, so the person installs and tries each of its pull requests ([herdr-app.md](../runbooks/herdr-app.md) section 4.2). |
| 3 | The missing read fields of section 6, each its own Issue. | - | `tests/read_surface.rs` grows. |
| 4 | Acting from the screen (section 4), after its own design and the owner's agreement. | M6-1; the boundary design | Its own. |

## 8. Not in the first version

A notification that calls the person (Issue 272). The organization's own state: capacity, the base, the versions (the owner, 2026-11-22). The screens of workers (the person is never called to a terminal; `peek` stays the secretary's). Several organizations or several people on one screen (belt.md section 10: the fields allow it, the layout does not try). A phone-sized layout.

## 9. Questions for the owner (Issue 394)

Each with a recommendation; the drawing follows the recommendation where it had to choose. The owner's answer (2026-11-24, through the secretary): Q1 to Q9 as recommended, and a redraw before any commit, which became round 2 of the layout (section 2) and of the visual system (2.5). Q4 is answered by that layout (a view opens in the centre); Q7's order of regions follows the new layout (2.5). Q9: the Issues to propose now are A, C and D of section 6. The owner's reading of round 2 (entry 38) withdrew the answer to Q2: with ranges running in several repositories at once, `#N` alone collides; round 3 writes every reference `project#N` (section 2).

| # | Question | Recommendation |
| --- | --- | --- |
| Q1 | Running and landed share green (2.2), told apart by the mark (a ring with a centre, a check); in review is blue. Keep one green for both? | Keep. A second hue for "running" would be a fifth state colour; the marks already part them, in grey too. |
| Q2 (withdrawn, round 3) | With two projects registered, every reference is `OWNER/NAME#N` on a line of its own (2.1). Inside a region tied to one range (its card, its band, "Active now", "All approved items") the drawing writes `#N` and names the project once in the heading. Allow that exception? | Allow it. A range has one project, so `#N` cannot be misread there, and it saves a line on every row. Lists that mix projects (ready, pull requests, failures) keep the long form. |
| Q3 | The narrow width is 1024 × 720: two columns, with "Progress" and "Hand over work" behind a switch whose labels carry their counts (2.5). Agreed as the one narrow layout, with nothing designed below it? | Agree. It is the width of herdr-app beside another window; below it the conversation becomes too narrow to use. |
| Q4 | With a tab open, the left column leaves the tab about two rows at 900 px (the first picture). Should "Ready to start" fold to its one-line count while a tab is open, instead of keeping one row? | Fold it. The tab was opened to be read, and the count with its fold line still says what is there. |
| Q5 | The primary button is ink, not green (2.5). Agreed? | Agree. Green then means only "moves or landed", as 2.2 says of every colour. |
| Q6 | Until the delivery of a notice and the secretary's acts are on the read surface (D), every failure with no other sign counts as "unattended" in the top line: 3 of 4 in the fixture. Count them, or show them apart ("no sign 3")? | Count them as unattended. The wording "No sign that anyone is on it" in the row already says it is the screen that sees no sign; under-alarming is the worse error. Revisit when D lands. |
| Q7 | Keys: Tab within a region, F6 between regions in the order of what calls for the person, arrows in the shelf, Escape to close a tab; no single-letter shortcut (2.5). Agreed? | Agree. The terminal in the centre takes every key, so a letter shortcut would type into it. |
| Q8 | The fixture in `screen-fixture/` becomes the recorded status and events of the model's test in step 1 of section 7. Keep it as that? | Keep it, and grow it there; a change to the read surface then shows up as a change to one fixture. |
| Q9 | Which of the missing fields A to J of section 6 become Issues now, before the code of the screen? | A, C and D now: they are where the drawing shows the most gaps and where the screen would otherwise fold the most events (one-off tasks, pull requests, who is handling a failure). B, E, H and J are small and can go with the code; F, G and I can wait. |

## 10. Feasibility: what today's makiba can give each part of the drawing

The owner's request (2026-11-24): for every element and every button of the drawing, whether makiba gives it today, what is missing, whether and where it can be built, and whether to keep it. Each source was checked in the code at the base of Issue 394: the read surface in `src/status_local.rs` (`read`, `events`), the ranges in `src/daemon/belt.rs` (`read_ranges`, `range`), the scan in `src/daemon/triage.rs` (`shown`), the pull requests in `src/daemon/prwatch.rs`, the verbs and roles in `src/spec.rs` (`Role::verbs`: the person may use every verb) and `src/daemon/door.rs`, the person's command in `src/cli.rs`. "Today" means the field is printed or the verb accepts the person's key now; "derived" means the screen computes it from fields printed today (3.5). The letters A to J are those of section 6.

One condition holds for every button: **today the screen can only show the line to type**, since no program but the person's `makiba` holds the person key (section 4). A click that acts needs the boundary design of section 4 first. That design is the first build Issue below (P1); every button row assumes it, and is otherwise "today" when the verb exists for the person.

**Top line**

| Feature | Today: source | Missing | Build: where, size, why | Keep or remove |
| --- | --- | --- | --- | --- |
| "N need you" (with the repositories until 2026-11-29; since then the total only, section 2, round 5) | `pending[]` `escalated`; the project through `runs[].project`, or for a stop of a whole range (no task) through its `belt_stopped` (`pending_id`, `range_id`) | - | - | Keep |
| "N failed · N unattended" (with "organization 1 · loom 3 …" until 2026-11-29; since then the totals only, and the whole organization in the band, section 2, round 5) | `anomalies[]`, `runs[]` (`failed` with stage `failed`), `next_work.status`, `makibad.running` | - | - | Keep |
| "N unattended" | derived (4.1) | Whether a notice was delivered, whether the secretary acted (D) | `status_local.rs` from `event_deliveries` and `commands`, M: two fields and their tests, read across three tables | Keep; until D it counts rows with no sign (Q6) |
| "Running · updated 3 s ago" | `makibad.running`, `.heartbeat_at` | - | - | Keep |
| The organization's name | none | E | `status_local.rs`, S: print the base's session name, which `makibad` holds | Keep as a gap until built, or drop the place: nothing else needs it |
| Display: language | `status --json` `conversation_language` (F, built by Issue 770: the setting, else the reading process's environment); the setting alone by `makiba config get conversation_language` (verb `config`, person only; the key is in `door.rs`) | - | none needed | Keep |
| Display: light or dark | the screen's own setting | - | - | Keep |

**Sidebar: repositories and views**

| Feature | Today: source | Missing | Build | Keep or remove |
| --- | --- | --- | --- | --- |
| One entry per repository, its range, tasks of budget | `projects[]`, `ranges[]` (`id`, `status`, `used.counted`, `budget.tasks`) | - | - | Keep |
| The state line ("1 needs you · 3 failed") | derived per project from the rows of the top line | - | - | Keep |
| Filter by repository | the screen's own, over rows that all carry a project or are the whole organization's (3.5) | - | - | Keep |
| A proposed replacement beside an active range | `ranges[]` prints both; `range_proposed.replaces` in the events | - | - (layout only) | Keep: the entry lists its ranges when it has two |
| The views' counts | derived from the rows of each view | Pull requests as a field (C) | see C | Keep |
| "Checked GitHub 09:41 · read 10:00" | `next_work.scanned_at`; the screen's own read | - | - | Keep |

**The answer**

| Feature | Today: source | Missing | Build | Keep or remove |
| --- | --- | --- | --- | --- |
| The question, its kind and task, its age | `pending[]` (`id`, `task_id`, `question`, `created_at`, `kind`); `ranges[].stops[].kind` | - | - | Keep |
| The task's title in the heading | `ranges[].items[].title` for a range's task | A one-off task's title (A) | `status_local.rs` `runs`, S: `runs.title` is a column already | Keep; a gap until A |
| Background, if yes, if no, recommended, why | `pending[].context` (five parts); `ranges[].stops[].recommend_answer` | For a question outside a range the recommendation is text only | - | Keep |
| "1 of 3 · Next" | `pending[]` `escalated` | - | - | Keep |
| Answer yes / no, with a note | `makiba answer <id> yes\|no --note` (verb `answer`, person) | - | P1 for a click | Keep |
| Discuss it first | none needed: opens the conversation and marks the card (3.4) | The conversation inside the screen (section 5: M1 to M3 not measured) | the app of section 5; size unknown until the measurement | Keep; it degrades to "go to your terminal" |
| "1 question is with the secretary" | `pending[]` `open` | - | - | Keep |

**Centre: all repositories, a repository's approved work**

| Feature | Today: source | Missing | Build | Keep or remove |
| --- | --- | --- | --- | --- |
| A block per repository: range status, progress cells, tasks and hours | `ranges[].status`, `.items[].place`, `.used`, `.budget` | - | - | Keep |
| Rows that need a look (needs you, did not start, an error) | `ranges[].items[]` with `runs[]` and `anomalies[]` | - | - | Keep |
| Groups by need; the "Below: …" strip | derived from `items[].place`, `.stage` | - | - | Keep |
| "reopened, checks not watched", "checks running / failed / passed" | `pr_closed`, `pr_reopened`, `ci_watch_started`, `ci_completed` (events) and `pr_watches[]` | One field per pull request (C): `items[].stage` `ci` covers three states | `status_local.rs` with `prwatch.rs`, M: a new array folded from `pr_watches` and the merge events, with its tests | Keep |
| Age in review | the newest pull-request event of the task | `items[].since` is the dispatch (J) | `belt.rs` `items`, S: the time the run moved to review | Keep |
| Every item in the order it went in (belt.md 7.1) | `ranges[].items[]` in its order | - | - | Keep: a switch "By need · In order" in the view |
| Instructions | `ranges[].brief_head` | - | - | Keep |
| Hold new tasks | `makiba range pause <id> --reason` (secretary and person) | - | P1 | Keep |
| Start new tasks again | `makiba range resume <id>` (person only, `belt.rs` `range`) | - | P1 | Keep |
| End after running tasks | `makiba range end <id>` | - | P1 | Keep |
| Review the proposal: its read, its brief | `ranges[]` `proposed`: `issues`, `takes`, `candidates[]`, `read_id`, `read_at`, `brief_head` | - | - | Keep |
| Approve exactly this | the door's `range` `approve` takes `read` (`belt.rs`: `int_arg(args, "read")`) | The person's command has no `--read`: `makiba range approve <id>` shows and approves the newest read itself (`cli.rs`, `approve_preview`) | `cli.rs`, S: one argument passed through to the door | Keep; until then the line to type is `makiba range approve <id>` without `--yes`. Since done: `range approve` takes `--read` (Issue 408) and `--mode` (Issue 326), and the line to type is `makiba range approve <id> --read <read id> --mode <mode>` (section 11) |
| Ask to change it | `makiba send secretary` until 2026-11-29; then none: it opened the conversation and sent nothing; since 2026-12-01 `makiba send secretary` with the fixed line again (makiba-screen#17, 3.4) | - | P1 until 2026-11-29; since then the frame's panel (3.4) | Keep |

**Right column**

| Feature | Today: source | Missing | Build | Keep or remove |
| --- | --- | --- | --- | --- |
| A failure: what, where, since | `anomalies[]`, `runs[]`; the project through the run, none for the whole organization | - | - | Keep |
| The reason a launch failed | `worker_spawn_failed.reason`, tied by `spawn_id` to the task's newest `run_taken` or `worker_spawned` | Sure only with G | `status_local.rs`, S: the newest launch's `failed_reason` | Keep |
| Who is on it: waits for your answer | `pending[]` `escalated` of the task | - | - | Keep |
| Who is on it: told, looking | none | D | as above, M | Keep; reads "no sign" until D |
| Ask the secretary to look | `makiba send secretary '<fixed sentence>'` (verb `send`, person) | - | P1 | Keep |
| History | `makiba events --json`, filtered by `task_id` in the screen | `events --task` (I) | `status_local.rs` `events` with `cli.rs`, S: one condition and one flag | Keep |
| Abandon and close… | `makiba close <task> --abandon` (verb `close`, person) | - | P1 | Keep |
| Show the question | the screen's own | - | - | Keep |
| A failure of the whole organization: the lines to type | `makiba down`, then `makiba up`, from the person's login shell, never over the door (spec section 12) | - | none: a line to type by design | Keep |
| Ready to start: Issue, goal clause, size, why, suggested first | `next_work.candidates[]` (`repo`, `issue`, `title`, `clause_id`, `size`, `size_estimated`, `why`, `recommended`) | - | - | Keep |
| Ask to start | `makiba send secretary 'Please take up OWNER/NAME#N.'` | - | P1 | Keep |

**Views behind the sidebar**

| Feature | Today: source | Missing | Build | Keep or remove |
| --- | --- | --- | --- | --- |
| Pull requests: open, failed first, merged today, by hand or through the gate | events `pr_opened`, `fix_pushed`, `ci_watch_started`, `ci_completed`, `pr_closed`, `pr_reopened`, `pr_merged` (`merged_by`, `merged_via`) | A field (C); an open pull request's title (C) | see C | Keep |
| Pull requests: merge state (in conflict, behind) | none | Issue 387 (`mergeable`, `mergeStateStatus`; not merged) | Issue 387, then into C | Keep as a gap |
| "a notice was written to the secretary" (a hand merge, a close) | a `message_sent` by `makibad` with the task, right after the event | Whether it was delivered (D) | see D | Keep, worded as written, not as delivered, until D |
| Issues to start: not ready, and why | `next_work.left_out[]` (`kind`, `reason`) | The title (B) | `triage.rs` `shown`, S: the scan reads the title already | Keep |
| Projects not ranked | `next_work.left_out[]` with a null `issue` | - | - | Keep |
| One-off tasks | `runs[]` not named by a range's item; the age from the record of the state shown (2.5, Rows) | Title, start, Issue (A) | S, as above | Keep |
| Task history: started, began, review rounds, pull request, checks, gate, merged, closed | events `belt_dispatched`, `worker_spawned`, `worker_spawn_verified`, `codex_round_started`, `pr_opened`, `ci_completed`, `acceptance_gate`, `pr_merged`, `run_closed` | "Reported its plan" and "Reported done" when no review answered: `worker_reported` is written only with a review (`door.rs`, `report`); otherwise only a `message_sent` whose kind is not shown | `door.rs` `report`, S: write `worker_reported` for every report, with `review` null when there is none | Keep |

**The conversation, display, keys**

| Feature | Today: source | Missing | Build | Keep or remove |
| --- | --- | --- | --- | --- |
| The secretary's line: state and age | `terminals[]` with `role` `secretary` | - | - | Keep |
| Open the conversation | none: what is said is not on the read surface, by design; the panel may be the frame's (3.4) | The secretary's terminal shown inside the screen | the app of section 5; size unknown until M1 to M3 are measured | Keep folded; in a plain page it says where the terminal is |
| Empty, loading, error, stale | `next_work` null or `error`, `makibad.running` false, the screen's own read | - | - | Keep |
| Keys, focus, filters, the narrow width | the screen's own | - | - | Keep |

**Counts.** 55 rows. **33 are given or derived today** (four of them would be surer or simpler with a small field: G, I, C, F, none needed to draw them). **8 are buttons whose verb the person has today** (answer, range pause, resume and end, send for "Ask the secretary to look", "Ask to start" and "Ask to change it", close with `--abandon`): each is a line to type now and waits only for P1 to be a click. **7 need a small build (S)** before they show without a gap: the organization's name (E), a one-off task's title in the answer and in "One-off tasks" (A), the age in review (J), "Approve exactly this" on the person's command (`--read`), the title of an Issue not ready (B), and the plan and done reports in the history (`worker_reported` for every report). **4 need a medium build (M)**: "unattended", "told" and "looking", and "the notice was delivered" (D, three rows), and an open pull request's title of a one-off task (C). **1 waits for Issue 387** (the merge state). **2 wait for the measurement of section 5** ("Open the conversation", "Discuss it first" inside the screen; both degrade to the person's own terminal). **None is recommended for removal**; the organization's name is the one part that could go without loss, if E is not wanted. (Since these counts: "Approve exactly this" on the person's command is no longer a gap, `range approve` taking `--read` since Issue 408 and `--mode` since Issue 326. "Ask to change it" sent nothing from 2026-11-29, 3.4, and sends its fixed line through `makiba send secretary` since 2026-12-01, makiba-screen#17.)

**Build Issues proposed for the "keep" rows**, in the order they unblock the most:

1. **P1. The screen acts as the person** (section 4). **Design first; the Issue opens with the owner's decisions listed first**, each with its options, before any code:
   - *Who holds the person key*: (a) the screen runs the person's `makiba` binary for each act, the key staying where `makiba` reads it (recommended: no new holder); (b) the screen's own process reads `person.key` and speaks to the door itself; (c) a new key of its own for the screen, with its own role and verbs.
   - *How a page's request is told from another local program's*: (a) no page: the screen runs inside the app of section 5 and acts through its terminal only; (b) a page on 127.0.0.1 with a secret the serving process gives the page at load and checks on every request, plus an Origin check; (c) a Unix socket or a named pipe instead of TCP, readable by the person only. Every option must also hold against an agent of the organization, whose sandbox may reach the loopback.
   - *The actor recorded*: (a) `person`, as today, the screen leaving no trace; (b) `person` with a mark that the act came through the screen (`commands.actor` or a field of the request); (c) an actor of its own, `screen`.
   - *Which acts the screen may do at all*: all the person's verbs of section 4, or a subset (answer, range pause, resume, end and approve, send, close with `--abandon`); and whether `close --abandon` and `range approve` need a second step (a confirmation typed, not clicked).
   - *Confirmation and undo*: which acts are confirmed (abandon, approve, end), and whether any can be undone from the screen.
   - *Where it runs* (section 5): decided by the measurement M1 to M4, which the owner runs; P1 waits for it.
   Then M to L.
2. **C. `pull_requests[]` on `status --json`**: every pull request of a run not closed and those merged today, with `ci`, `state`, `merged_via`, `merged_by` and the title (and Issue 387's merge state once it lands). M.
3. **D. Who is on a failure**: `anomalies[].notice` (to whom, queued or delivered, when) and `runs[].secretary_acted_at`. M.
4. **A. `runs[].title`, `.since`, `.issue`, `.range_id`.** S.
5. **`makiba range approve --read <id>`.** S. Done by Issue 408, with `--mode` by Issue 326.
6. **`worker_reported` for every report**, so the history shows a plan and a done without a review. S.
7. **B, E, G, I, J**: the left-out title, the organization's name, the launch's failure reason, `events --task`, the time an item went into review. S each; one Issue or five.

## 11. Step 1 as built: the model (Issue 169)

Built: `src/screen.rs`, `screen::model(status, now_ms, words)` and `screen::history(events, words)`, with the wording tables `roles/locale/screen/en.tsv` and `ja.tsv` (the owner's Japanese of the comment on Issue 169), carried in the binary. Declared test: `tests/screen_model.rs`. The model is a pure function of what `makiba status --json` prints: it opens no table and no file, holds nothing between calls and reads no clock; `status_local` stays the one reader of `state.db`. `makiba screen model|history|confirm` (Issue 939, spec/verbs/screen.md; `src/screen_verb.rs`) prints its three entry points as JSON with an interface version for a frame outside the binary; it reads `state.db` only through `status_local`. The frame (step 2) is the herdr-app mod of `suisya-systems/makiba-screen` (section 5), which calls the model through that verb, and acting from the screen (step 4) is Issue 404. Every control is a line to type.

What it gives: `top` (the counts and where they are, whether `makibad` answers), `answers` (escalated entries oldest first, the heading from the kind and the task's title, never the question; since Issue 1175 its `words` give "Discuss it first" and "Discussing"), `band` (since Issue 721: the rows with no project, the band of the whole organization of section 2, round 5, never filtered, the first two, the rest counted), `failures` (the task failures, the first three, the rest counted; the top line and the view "Failures" still count both lists), `conv` (since Issue 721: the secretary's line of 3.4 from `terminals[]` and the open entries of `pending[]`, `waiting_input` while it is blocked, `no_secretary` with no row; "Sent" is the frame's memory, not the model's, and since Issue 1175 the model gives the words of "Sent", "Sent · the secretary is working", "Sent: {text}" and "Not sent: {text}", the frame filling `{text}` with the line), `ranges` (each with its terms whole for every status, the band, the groups by need, "Active now", the proposal and its lines; since Issue 1175 a proposed range's `change`, "Ask to change it", a control with no line, and since Issue 1180 on every range that has not ended), `others`, `ready` (the rows, the held Issues, the Issues not ready, the projects not ranked, the counts not listed), `one_off`, `pull_requests`, `views` and `projects`.

Since Issue 1262 (the field list of makiba-screen#65's approved design), beside those words and without changing them, at interface 2: each entry of `answers.entries`, `band` and `failures` (`rows`, `shown`), `ranges` and their `items` and `active`, `ready.rows`, `one_off`, `pull_requests`, and `conv` carries a `row` of three layers: `title` (the entry's short name), `detail` (its data joined by " · ", or null), `state` (one fixed key: `needs_you`, `in_progress`, `in_review`, `failed`, `unattended`, `checks_failed`, `checks_passed`, `merged`, `ended`, `not_started`, `proposed`, `paused`, or null for no tag), `state_words` (the words the entry already sends for that state, in the person's language), `age_words` (null: an age has no words yet; `age_s` stays the number) and `bar` (a range's Issues' places as state keys in item order, an open pull request's checks as one cell, else null). Each of `projects` and `ranges` carries a left-column `line` (`name`, `count` as a number: the failed entries, else those waiting for the person, else the tasks not closed; `state`, `state_words`). `headings.<part>.words` names each part (its count is the frame's: the entries it draws after its project filter). `top.tiles` gives the large numbers, organization-wide: needs you, failed, in progress (runs in use or in review) and merged (pull requests listed merged), each `{key, count, words}`; `top.updated_words` is null until it has words. Every word is an existing key of the wording tables. Declared test: `tests/screen_rows_1262.rs`, which also compares the model without these fields with its recording at the base.

Since Issue 1464, at interface 2, a proposed range's `proposal` also sends `would_start_words` (`range.would_start_count` with the length of `would_start`, null before the first complete read), and `top.needs_you`, its words, its tile and `needs_you_in` count every proposed range beside the escalated entries. Declared test: `tests/screen_proposed_range_1464.rs`.

Since Issue 1437, at interface 2: an entry of `answers.entries` or `merges` whose task works on an Issue carries `issue`: `{"repo", "number", "title"}`, copied from `pending[].issue` (spec/status/pending.issue.md): the repository as `OWNER/NAME` and the Issue's title as makiba recorded it at dispatch, each null when not recorded. An entry without an Issue has no such key. In `merges`, `repo` beside it stays the pull request's. Declared test: `tests/screen_pending_issue_1437.rs`.

Since Issue 1447, at interface 2: `hand_merges`, the pull requests the person must merge on GitHub (the escalated entries of `pending[]` whose `merge.hand` is true), oldest first; the key is absent when there is none. Each has `row`, `id`, `task_id`, `project`, `repo`, `pr`, `title` (null when none was read), `head`, `link`, `cause`, `reason` (one line in the model's language, or the secretary's own for `told`) and `age_s`, and no line or control: the merge closes it. Such an entry is in neither `answers.entries` nor `merges`; `top.needs_you` counts it. The detail of its `row` also names what has to land first, from `pending[].merge.after` in the model's language (Issue 1574). Since Issue 1585, while its pull request is with GitHub (a merge act of makibad awaiting its landing, or an open stay in the merge queue) it is not in `pending[]`, so it is not in `hand_merges` and nothing counts it.

Since Issue 1469, at interface 2 too, each entry of `merges` carries a `card` in the model's language: `title` (the pull request's, or null), `ask_words`, `gate_words` (the CI and the diff review in one line of fixed phrases and counts), `warnings_words` (null with none) and `reason_words`. Its `approve.words` name the merge; `approve.key` stays `range.approve`. Declared test: `tests/screen_merge_card_1469.rs`.

Since Issue 1474, at interface 2, `top.needs_you`, its words, its tile and `needs_you_in` also count the entries of `merges`. A pull request in both `merges` and `hand_merges` is counted once. Declared test: `tests/screen_merge_count_1474.rs`.

Since Issue 1492, at interface 2, an entry of `projects` counts what needs the person (`state_words`, `line`) by the rule of `top.needs_you`, within its project: the escalated entries, the merges to approve and the proposed ranges, each pull request once. A pull request that tasks of two projects follow is one in each. A failure still leads `line`, and a range's own `line` is unchanged. Declared test: `tests/screen_project_count_1492.rs`.

Since Issue 1508, at interface 2, `merges_words` stands beside `merges`, also when that list is empty: the words of the merge confirmation in the model's language, eight strings under `pull_request`, `head`, `method`, `verdict`, `warnings`, `no_warnings`, `cancel` and `send`, each from the key `merge.confirm.<name>`. Declared test: `tests/screen_merge_confirm_words_1508.rs`.

Since Issue 1522, at interface 2, `conv.words` also sends the words of the panel's failures, `open_failed`, `press_failed`, `size_max` and `several`, each from the key `conv.<name>`, fixed strings in both forms of the secretary's line. Declared test: `tests/screen_conv_failure_words_1522.rs`.

Since Issue 1552, at interface 2, `merges[].card` and each entry of `hand_merges` also send `if_yes_words` and `if_no_words`: what approving and refusing (by hand: merging and not merging) do, in the model's language, from the keys `own.merge.*`, `own.merge_sign.*` and `own.hand.*`; both null when the entry has no plain words (`pending[].plain`). A merge's `if_no_words` is `.if_no_screen`, without the refuse command that `makiba status` shows. They are words only: no control and no line is added, and no approval binds them. Declared test: `tests/merge_words_1552.rs`.

Since Issue 1602, at interface 2, `merges_words` also sends `if_yes` and `if_no`, from the keys `merge.confirm.if_yes` and `merge.confirm.if_no`: the labels of what approving and refusing do, strings in the model's language, sent like the other words of `merges_words` also when `merges` is empty. Declared test: `tests/screen_merge_if_words_1602.rs`.

Since Issue 1603, at interface 2, an entry of `merges` whose context keeps its warnings' parts also has `warning_lines`: the warnings in the model's language, as many and in the same order as `warnings`, from the fixed sentences of `roles/locale/warnings/` (not the screen's wording files: the English rows are the gate's own wording). `warnings` stays the English the approval is bound to, and a warning that cannot be worded from its part is the English line. An entry without parts has no such key. Declared test: `tests/merge_warning_words_1603.rs`.

Since Issue 1532, at interface 2, where `issue_words` of the status read has words for an Issue, in the model's language and for the title the place would show, that place's `title` and `row.title` (an answer's `heading` too) are the person's own, and the entry carries `original` (the title it stands for) and `summary`. A pull request and a merge's `card` show the words for the Issue of their task. An admitted candidate of a `proposal` also has the original title in `detail`. An entry without words has neither key. The model also gives `summary_words.open` (`summary.open`, Issue 1594), the word of the button that folds an entry's `summary` and `original`; it is a field added beside the others, so `interface` stays 2.

Since Issue 1629, at interface 2, a kept `setup` proposal that can be approved (its entry of `setups` has `approve`) is counted in `top.needs_you`, its words, its tile and `needs_you_in`, and in its project's entry of `projects`; one of a repository not registered yet is in `needs_you_in` under its proposed name and adds no entry to `projects`. Each entry of `setups` also carries a `row` (`title` the repository, `detail` its project name or null, `state` `needs_you` with `place.needs_you` while it can be approved, else both null). A proposal answered no stays kept, and so counted, until it is applied or can no longer be. Declared test: `tests/screen_setup_count_1629.rs`.

Departures from the sections above, decided with the design review and the secretary's answers of 2026-11-26 and 2026-11-27:

- **Fields in place of folded events.** The model reads `runs[].title`, `.since`, `.issue`, `.range_id` (A), `left_out[].title` (B), `pull_requests[]` (C), `anomalies[].notice`, `runs[].notice` and `runs[].secretary_acted_at` (D), `organization` (E), `runs[].failed_reason` (G) and the review `items[].since` (J). It folds no event except one task's history, which the caller gathers with `makiba events --json --after <id> --task <task>` from `--after 0`, page by page.
- **Who is on a failure** (4.1), the first that holds: an escalated entry of its task (`you`); the row of a silent `makibad`, or any row while `secretary_gone` or `secretary_still` is open (`nobody`); `secretary_acted_at` after the row began (`looking`); its notice `delivered` (`told`); else `no_sign`. "unattended" counts `nobody` and `no_sign`.
- **Held Issues are shown, not dropped.** A candidate that an item of a range not ended (proposed, active or paused) names is in `ready.held`, with its range, and gets no "Ask to start". When every recorded candidate is held and none went unrecorded, the list says so (`ready.all_held`). A list cut at its bound says how many entries are not listed (`list.not_recorded`); it is never shown as empty.
- **Approve exactly this** is `makiba range approve <id> --read <read_id> --mode <approves_under>`, never `--yes`; a range whose `approves_under` is not `human` or `acceptance` has no approve control.
- **The lines behind a typed confirmation** (Issue 570, P1a of [screen-acts.md](screen-acts.md)): the model gives no line for "Approve exactly this" (`ranges[].approve`) or "Abandon and close…" (the control `act.abandon`). Their `confirm` holds the id to type, its words (`act.type_id`) and what the line is built from, and `screen::confirmed(control, typed)` gives the line only when the typed text equals the id, exactly. It checks the syntax of what it builds from, not that the control came from the model, so the frame passes the control it showed. No line carries `--via` (the screen stays read-only, screen-acts.md section 3).
- **A task id or slug that could be read as an option** (a leading `-` or `.`) gives no line.
- **Words added to 2.4**, in English only until the owner gives their Japanese: `fail.stuck_permission`, `fail.replaced`, `pr.open`, `pr.checks_passed`, `hist.blocked`, `ready.size_estimated`, `ready.not_recorded`, `ready.all_held`, `notready.unreadable`, `stage.starting`, `stage.design_only`, `stage.waits_landing`, `term.*`, `act.abandon_confirm`. Issue 566 later gave `fail.replaced` its owner's Japanese and new English ("runs a copy other than the one installed"). The owner's cells that hold two wordings are split into sub-keys (`hist.started.makiba` and `.secretary`, `hist.review.passed` and `.found`, `hist.pr.opened` and `.updated`, `hist.checks.passed` and `.failed`, `hist.closed.completed` and `.abandoned`, `place.working.long` and `.short`). `stage.free_place` reads "waits for a free slot", since "place" is one of makiba's own words that stay off the screen; the Japanese is unchanged. Issue 712 gave `notready.unreadable` the owner's Japanese and added `notready.goal_unreadable` in both languages.
- **An item's checks** ("checks running", "checks failed") come from the row of `pull_requests[]` of the item's current pull request (`items[].current_repo`, `.current_pr`, Issue 569), else the row whose `task_id` is the item's task, else the row of the item's own `pr` in its project's repository. `pull_requests[]` lists one row per pull request, at its newest registered head; a second run on a shared open pull request finds it by the link, and its stage is read from the watch of that pull request of any run, so both runs show the same checks.
- **A row that shows an open anomaly** (an item being worked on or in review) names the anomaly in its words and takes the anomaly's age.
- **The view "Issues to start"** carries its ready count with the Issues not ready (`not_ready`) and the projects not checked (`unchecked`) counted apart (3.1).
- **Every band's words** (Issue 1192): the model gives, in its language, the heading, state and empty-case words of every band beside its data, so the frame draws no mark "not in the model" for them. `failures.words`: `heading` (`fail.title`), `more` (`list.more`, null when `more` is 0), `more_stuck` (`fail.fold_stuck`, its `{x}` the projects of the stuck rows past the cap, each once; null when `more_unattended` is 0). `one_off_words`: `heading` (`tab.one_off`), `none` (`one_off.none` when the list is empty, else null); each row of `one_off` adds `state` (`launch_failed`, `anomaly`, `needs_you` or `other`, the rank it is sorted by), `kind` (`runs[].kind`), `kind_words` (`task.kind.*`, null for another kind) and `history` (the control `act.history`, with no line). `pull_requests_words`: `heading` (`tab.prs`), `none` (`pr.none`); each row adds `merge_state_words` (`pr.merge.*` for the six classes; for `other:<status>` GitHub's status as written; null for null), `also_words` (`shared.also` with the row's other projects, as on the ready rows) and, in each entry of `merge_order`, `words` (`pr.order.issue` or `pr.order.pr`) and `landed_words` (`place.merged` once it landed, else null). `views.<name>.words` names each view (`tab.failures`, `tab.issues`, `tab.one_off`, `tab.prs`); `views.issues` adds `not_ready_words` (`issues.not_ready`) and `unchecked_words` (`issues.unchecked`), each null at 0; `views.pull_requests.mark_words` is `tab.mark_checks_failed` (Issue 1206), counting the open pull requests of `pull_requests[]` whose `ci` is `failed` and whose `at_test_commit` is not true (the other views' failed marks stay `tab.mark_failed`); `views_words`: `heading` (`col.more`) and `history` (`tab.history`, the entry "Task history", which has no count). `projects_words.heading` (`projects.all`); each row of `projects` adds `no_repo_words` (`notready.no_repo` when `repo` is null), the range its entry shows (the first of its ranges not ended, active before paused before proposed, the newest id first): `range_id`, `range_words` (`range.title`), `status_words`, `budget_words`, `total_words` (Issue 1216), all null with none; `proposal` (a proposed range waiting beside an active or paused one: `range_id`, `range_words`, `status_words`; else null); and `state_words` ("N need you · N failed" from `tab.mark_needs_you` and `tab.mark_failed`, the parts above 0, null when both are 0). `others_words.more` (`list.more` with `others_more`, null at 0; no word "ranges", which stays off the screen); each entry of `ranges` adds `open_runs` (its runs not closed) and `open_runs_words` (`range.open_tasks`, null at 0), and (Issue 1216) `total_words` (`range.total` with `used.tasks`, every task of the range, null at 0) beside `budget_words`. Every one is a field added beside the others, so `interface` stays 2.
- **Not in the model:** the layout, the top line's widths, the filter by project, the selected view and "asked by you N min ago". These belong to the frame.
