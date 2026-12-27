# Screen-model fields an outside reader may rely on

`makiba screen model` prints one JSON object, `{"interface": N, "model": {...}}`
(`src/screen.rs`, `screen::INTERFACE`). A reader outside makiba, such as the screen mod
(makiba-screen) or kureha, may rely on the fields listed here, and on no others: the model holds
more (the words, the rows' look, the controls' lines), and those may change without notice.

Interface: 3

## The promise

- Every field in the table below is sent, under that name and place, for as long as
  `interface` is the number above. A field may be added beside the others without a bump.
- A field of the table is removed or renamed only together with a raise of `screen::INTERFACE`
  and a change of this page (its `Interface:` line and its table).
- A list's entries (`[]` in a path) may be few or none; where a field is named, the entries that
  exist carry it. A value may be `null` where nothing is known; its being sent is the promise.
- The test `tests/screen_model_fields_doc_2389.rs` reads this page. It fails when a listed field is
  no longer sent by at least one entry of a fixture's list (it does not check every entry), and
  when the `Interface:` line is not `screen::INTERFACE`.

## Left out on purpose

The model's words (every `*_words` and `words` field but `requests[].words`, in the person's language), its controls and
typed-confirmation lines (`controls`, `lines`, `line`, `confirm`, `approve`), the rows' look
beyond the state key (`row.bar`, `row.detail`, `age_words`), and the parts of the screen's own
layout (`headings`, `views`, `conv`, `band.shown`, `others`, `settings`, `update`, `setups`,
`hand_merges`, `ranges[].terms`, `ranges[].proposal`, `ranges[].groups`) are not promised: they
serve the screen's drawing and may change without a bump. An outside reader that needs one of them
asks for it to be listed here.

## The size of the answer

The record only grows, and a reader gets the whole model in one answer, so the lists of `usage`
that grow with it are held to a number of bytes each (Issue 2830), the newest kept. An answer that
is cut says so beside the list: a reader never takes a sum of the entries given for the whole.
Every sum (day, range, clause, overhead) still counts every task.

- `usage.tasks`: at most 1,400,000 bytes. A running task, and a task the model names elsewhere (a
  range's item, a pull request, a question, a failure and so on), keeps its entry whatever that
  takes; then come the tasks with the newest calls. `tasks_total` and `tasks_left_out` count them.
- `usage.days`: the newest days within 400,000 bytes and what `usage.tasks` leaves of its
  1,400,000, at least one; `days_total`, `days_left_out`.
- `usage.clauses[].prs`: of all clauses together, the newest landed within 150,000 bytes, and only
  a pull request whose task's entry is in `usage.tasks` or has no recorded call. Each clause has
  `prs_total` and `prs_left_out`, and `words.more` where some are left out.

The older entries are read page by page with `makiba screen page` (below), with `makiba status
--json`, which has the recorded usage whole, or with `--usage-from` and `--usage-to`, of a period.

Still not bounded here, but in interface 4 (below): the items of a range and what is made from them (`row.bar`,
`groups[].issues`, `report`), `projects[].unseen.rows`, the rows of `usage.clauses`, and the lists
of model names in a sum. What is open or listed now (questions, running tasks and the like) is
given whole.

## One page of a list

A list that is read only when the person opens it is read by a call of its own (Issue 2832), so that
no answer grows with the record:

    makiba screen page --list <list> [--task <id>] [--range <id>] [--project <slug>]
                       [--clause <n>|none] [--group <key>] [--limit <1..200>] [--from <cursor>]
                       [--lang <code>] [--sample]
    makiba screen page --list open --of <name> [--limit <1..200>] [--from <cursor>]
                       [--lang <code>] [--sample]

It prints one JSON object. It works with makibad down and writes nothing; `--sample` pages the
made-up status of `makiba screen model --sample` and reads no state.

    {"page_interface": 1, "list": "tasks", "read_at": "2026-11-24T10:00:00.000Z",
     "total": 1650, "entries": [], "next": "<cursor>", "about": null}

`total` counts the whole list, `entries` is this page of it, at most `--limit` (50 when absent).
`next` is null on the last page; else it is given back as `--from`, unread, with the same other
arguments, for the page after. A call that needs a flag or takes none is refused with exit 2.

| | `--list` | Needs | Order | An entry | `about` |
|---|---|---|---|---|---|
| 1 | `tasks` | | the newest call first, a task with no known time last | `usage.tasks[]` without `rounds` and `since_last_round` | null |
| 2 | `rounds` | `--task` | the newest first | `usage.tasks[].rounds[]` | the task's entry without `rounds`; null where no call is recorded |
| 3 | `days` | | the newest first, the unknown day last | `usage.days[]` | null |
| 4 | `clauses` | | by number, then project; "no clause" last | `usage.clauses[]` without `prs` and `prs_left_out` | null |
| 5 | `prs` | `--clause`, and `--project` unless it is `none` | the newest landed first | `{task_id, repo, pr}`, one that several tasks landed once, under the first of them | null |
| 6 | `items` | `--range`, `--from`; `--group` takes one group, by its key in `groups.folded` | not started ones, then finished, the newest first | `ranges[].items[]`; not those at work, in review or waiting for the person | null |
| 7 | `not_now` | `--range`, `--from` | as in the proposal | `ranges[].proposal.not_now[]` | null |
| 8 | `report` | `--range`, `--from` | waiting, not landed, landed | `{part, issue, pr, text, note}`: `part` is `waiting`, `unlanded` or `landed`; `note` is what is asked or why it did not land, else null | `{at, trigger, reason, language, waiting_total, unlanded_total, landed_total}` |
| 9 | `unseen` | `--project` | the oldest first | `projects[].unseen.rows[]` without `paths`, with `files_total` | `{count, words, about, mark}`: the line of `mark` marks the landings up to the last one of this page, no later one |
| 10 | `history` | `--task` | the newest first | an entry of `makiba screen history` | null |
| 11 | `open` | `--of` | that of the list it names | an entry of that list of interface 4, whole; `pages.lists` names it in interface 4 alone, and "Page `open`" below says how it differs | null |

**The size.** What is printed is at most 256,000 bytes, so a page may hold fewer entries than
`--limit`. In a page a sum names at most 5 models, of at most 60 characters (`models_total` beside
them), the `files` of a landing stop at 60,000 bytes, and a text that is read (a title, a reason)
stops at 1,000 characters, with `…`. An id, a name or a command line is never shortened: an entry
that does not fit is `{"too_large": true}` in its place, and the list goes on; an `about` that does
not fit is the same. No `mark` of `unseen` reaches a landing that was too large to be shown: from
that one on it is null.

**A list that moves.** Where a new record only puts an entry nearer the first page, no entry is
given twice. One can be missed: a task not yet given that gets a new call while `tasks` is read page
by page moves ahead of the cursor, and is missing until the list is read again from its start. One
already given stays given once, and one that is still behind the cursor after its call is given in
its place. The lists of approved work (`items`, `not_now`, `report`) can change their order or be
written anew: the model gives each entry of `ranges` the cursors of their first pages, in
`page_from`, and a cursor of a list that changed since is refused with exit 7. `not_now` and
`report` count as changed whenever the proposal was read again or the report written again, also with
the same Issues; `items` when anything recorded of them changed (work under way is read again each
ten minutes, and a read that found the same leaves the cursor good). Another language is a change of
`items` and `not_now` too, where a page shows another text; an age that went on is none.

**In the model**, `pages` is `{interface, sample, lists, words, unread}`: the lists this makiba
reads by page, the words of a place that does (`more`, `reading`, `failed`, `again`), and in
`unread` each list whose own read failed in this model, as `{list, project, range}`: it is not
empty but unknown. `sample` is true in the sample model, whose pages are asked with `--sample`.

A failure prints nothing on standard output and its reason on standard error:

| Exit | When |
|---|---|
| 1 | the record, or the part of it the list is made from, cannot be read |
| 2 | the call is out of form, or this makiba has no `page` |
| 3 | there is no such task, approved work, project or clause in this read |
| 7 | the list changed since the cursor: read the model again, then the first page |

## Interface 4: a first answer with a bound

    makiba screen model --interface 4 [--lang <code>] [--sample]

It prints `{"interface": 4, "model": {...}}`, at most 2,000,000 bytes with its line end (Issue
2836, `src/screen_first.rs`). Without the option the answer is interface 3, as this page describes
it. Any other number is refused with exit 2, and so is the option on another part. The model is
that of interface 3 but for what this section says.

**What a page gives instead.** No part of the answer grows with the closed tasks, the past days or
the landings:

| | Place | In interface 4 |
|---|---|---|
| 1 | `usage` | `{words, period, overhead, tasks_total, running}`: `period` is null; `running` has the runs not closed that have a recorded call, each a sum as `usage.tasks[]` without `roles`, `rounds` and `since_last_round`. No `tasks`, `days` or `clauses`: pages `tasks`, `rounds`, `days`, `clauses`, `prs` |
| 2 | `ranges[]` | no `items`, and no `issues` in `groups.folded[]`, whose `count` stays: page `items`; `row.bar` is null above 16 items |
| 3 | `ranges[].report` | what page `report` gives as `about`, or null; `report_unread` is true where it could not be read, absent elsewhere |
| 4 | `ranges[].proposal` | `not_now_total` in place of `not_now`: page `not_now` |
| 5 | `projects[].unseen` | `{count, words, about}`, or null: page `unseen` gives the landings and their mark; `unseen_unread` is true where they could not be read, absent elsewhere |
| 6 | `band.shown`, `failures.shown` | how many of the first `rows` are drawn before the fold |
| 7 | `failures.words.more_stuck` | names at most five projects, then how many more |
| 8 | `top.needs_you_in`, `top.failed_in`, `views.pull_requests.mark_names`, `pages.unread` | at most 50, with `<name>_total` beside it; `failed_in` has the projects with the most failures. A name of more than 200 bytes is counted and not given |
| 9 | every sum | names at most five models, of at most 60 characters, with `models_total` |
| 10 | `pages.lists` | has `open` too |
| 11 | `top.organization` | null where the name has more than 200 bytes, with its first 200 characters in `organization_title` |
| 12 | `ready.truncated` | as row 8, but `truncated_total` is there only where a name is not given |
| 13 | any other text outside the lists | at most 2,000 characters, the last one then `…` |

**The lists of what is open** are given from their first entry as far as there is room. Beside the
list `<name>` stand `<name>_total`, `<name>_left_out` and `<name>_next`: how many it has, how many of
them are not given, and the cursor of the page of `open` that goes on after the last one given,
null when nothing is left out. All entries of all lists together have 1,900,000 bytes. The lists are
filled in this order, and each stops at its first entry that does not fit:

`answers.entries`, `merges`, `hand_merges`, `setups`, `requests`, `band.rows`, `failures.rows`,
`ranges`, `one_off`, `usage.running`, `pull_requests`, `projects`, `settings.main`, `settings.rest`,
`ready.needs_person`, `ready.rows`, `ready.held`, `ready.not_ready`, `ready.unranked`.

`settings.main` is the `main` rows of all of `settings.groups` one after the other, and
`settings.rest` the `rest` rows; their totals stand in `settings`, and a group is there once one of
its rows is. The `project` of a group is null where the name has more than 200 bytes, with its first
200 characters in `project_title`. `hand_merges`, `setups` and `settings` are absent where interface
3 has none.

**An entry that is too large** is one that takes more than those 1,900,000 bytes alone. A setting
is counted with a group of its own, and a project with its number of landings at 20 digits, so that
no older record makes an entry too large or pushes one out. In its place stands

    {"too_large": true, "kind": "question", "title": "...", "id": "...", "words": "..."}

in the answer and on the page alike, under 4,000 bytes and with no control, line or version.
`title` has at most 200 characters; `id` is the same in every read and language while the entry is
the same one; `words` names the command that prints it whole. `kind` is `question`, `step`,
`merge`, `hand_merge`, `setup`, `request`, `failure`, `proposal`, `range`, `task`, `pull_request`, `project`,
`setting` or `issue`.

**Page `open`** (`makiba screen page --list open --of <name>`, `<name>` one of the lists above)
gives the entries of one list whole, with their controls, or `too_large` by the same rule. It
prints at most 2,000,000 bytes, gives what fits when `--limit` is absent, and cuts no text. The row
of a setting carries its `project`, as a group does. An entry that came, went or moved since the
cursor is a changed list: exit 7. A change inside an entry is none.

An Issue in a list of `ready` has no id of its own. What makes it the same entry there is its
repository and number with those of these facts that the entry has: its title as recorded, its
projects, its range, its goal clause, the kind and the reason it is left out for, and what it needs
of the person. With another one of these it is another entry, with another `id`. Everything else a
new scan may give it (its size, its priority and `why`, whether it is suggested, its blockers) is a
change inside the entry: the cursor and the `id` stay good, and the next read shows the new facts.

**One entry whole**, for the person's shell; a screen never calls it, as it has no bound:

    makiba screen entry --of <name> --id <id> [--lang <code>] [--sample]

It prints `{"interface": 4, "of", "entry", "commands"}` as indented JSON. `commands` are the lines
that act on what was printed, those the entry's own controls give; it is empty where the model
offers no act. A setting's line has `<value>` where the value is to be typed. Every `makiba answer`
line in `entry.lines` and in `commands` carries `--shown` with the version printed, so it answers no
text that was not read. Where there is no such entry it exits 3.

## Answering the version that was shown

`makiba answer <id> yes|no|explain --shown <version>` (Issue 2390) binds an answer to what the
person saw: `<version>` is the `version` the model gave with the entry, an opaque text compared
whole. makibad compares it with the entry's version in the transaction that records the answer.
Without `--shown` an answer goes to the entry as it stands.

The version covers the entry's question and its stored context: the background, what yes and no
lead to, the recommendation, the plain words, and what a yes grants as far as the entry stores it
(such as review rounds, a file, or the head of a push that waits for a yes); and, of a merge, the
gate's reading the entry was written from. It leaves out what makiba notes beside them
(`PendingContext::NOT_IN_VERSION`), the time that passed, an explanation given without new plain
words, a switch of the conversation language, and what is read live beside the entry: titles, a
merge's CI, what must land before a pull request the person merges by hand, that the work came from
a request (`from_requests` and its sentence, Issue 2907), and the
head of the pull request in a question about the language check. That question names files and no
head: the pass that a yes to it writes names the newest head makibad has on record for the pull
request when the answer comes. So a push in between changes no version, one makibad has not
recorded is not seen, and with no head on record the yes is taken and no pass is written. The
version may differ after an upgrade of makiba though nothing was asked anew.

The model leaves out some entries (one still open with the secretary, all but one of those about
one pull request). `pending[]` of `makiba status --json` lists every open and escalated entry with
the same `version`, but for a hand merge whose pull request is with GitHub. An entry in neither has
nothing to show again: it was set aside or closed.

The exit code says what became of the answer. A refusal's first line on standard error is
`makiba: <kind>: <message>`, but for a call the command line itself cannot read (`--shown` with no
value, an argument it does not know, as an older makiba given `--shown`), which exits 2 with a text
that starts with `error: `. An exit of 2, 3, 4, 5 or 7 changed nothing
on the entry.

| Exit | Kind | When |
|---|---|---|
| 0 | | taken: `status` in the printed JSON is `answered`, or `explain_asked` |
| 2 | `usage` | the call is out of form, or this makiba or its makibad does not know `--shown` |
| 3 | `not_found` | there is no such entry |
| 4 | `denied` | this key gives no such answer, or an entry of this kind takes no yes or no (a merge, a prompt makiba does not recognize) |
| 5 | `conflict` | the entry is answered or withdrawn already; or it takes no explain (a permission prompt, a question still with the secretary); or it belongs to no task that could be answered; or what the yes grants can no longer be granted. The message says which: a 5 alone does not say that the entry is closed |
| 6 | `unavailable` | makibad is not running or did not answer; or, of a permission prompt, the base pressed no key |
| 7 | `stale` | the message starts with `ANSWER_VERSION_NOT_OPEN: `: the entry has another version; read it again. Without that word: the permission prompt is no longer on the worker's screen |
| 70 | `internal` | anything else |

Whether this key may give this answer to this kind of entry is judged first: a yes or no to a merge
answers 4, open or closed. Any other entry that is closed answers 5 whatever version is named, but
where an answered entry takes a further answer without `--shown` too (the person's change of an
answer nothing acted on, a yes after a no to a step auto mode refused): there the version is
compared as on an open one. After a 6 whose answer was lost, or a 70, the answer may have been
recorded: read the model again before another try.

## The fields

Paths are from `model`; `[]` stands for each entry of a list.

| Path | What it holds |
|---|---|
| `top.organization` | the organization's name |
| `top.running` | whether makibad runs |
| `top.needs_you` | how many things wait for the person |
| `top.failed` | how many tasks failed |
| `top.unattended` | how many failed or stuck tasks nobody attends to |
| `top.heartbeat_age_s` | seconds since makibad's last heartbeat |
| `top.tiles` | the large numbers |
| `top.tiles[].key` | the tile's key |
| `top.tiles[].count` | the tile's count |
| `answers.entries` | the questions that wait for the person |
| `answers.entries[].id` | the pending entry's id |
| `answers.entries[].task_id` | its task, or null |
| `answers.entries[].project` | its project |
| `answers.entries[].question` | the question, as asked; under it, for each program in `from_requests`, a line in the person's language that the work came from a request sent through it (Issue 2907) |
| `answers.entries[].from_requests` | the requests the Issue of its task came from, also through a line `Follow-up of`, each `{request, source}`: makibad's number of the request, which is not its `requests[].key`, and the name of the program that handed it over. Also a request that `requests` lists no more. Empty where none is known (Issue 2907) |
| `answers.entries[].asked_at` | when it was asked (Issue 2387) |
| `answers.entries[].version` | a version that changes when the question changes (Issue 2387) or any other of the words the person decides from, or what a yes grants (Issue 2390), but not with `from_requests` and its line: see "Answering the version that was shown" |
| `answers.entries[].age_s` | seconds since it was asked |
| `answers.entries[].row` | the entry's row (title, detail, state, bar) |
| `answers.entries[].row.title` | the row's title |
| `answers.entries[].row.state` | the row's state key |
| `merges` | the merges that wait for the person's approval |
| `merges[].id` | the pending entry's id |
| `merges[].repo` | the repository |
| `merges[].pr` | the pull request's number |
| `merges[].head` | the head commit the approval is bound to |
| `merges[].method` | the merge method |
| `merges[].verdict` | the gate's verdict |
| `merges[].warnings` | the warnings, in English |
| `merges[].from_requests` | as `answers.entries[].from_requests` (Issue 2907) |
| `merges[].asked_at` | when it was asked (Issue 2387) |
| `merges[].version` | its version, as `answers.entries[].version` (Issue 2387) |
| `requests` | the requests a program handed over with the person's key that are open or ended within the last 30 days, the newest first; empty with none (Issue 2883). The text of a request is not in the model |
| `requests[].key` | the key the program gave it: its receipt |
| `requests[].received_at` | when makibad took it |
| `requests[].state` | `waiting`, `taken` (the secretary had it) or `ended` |
| `requests[].taken_at` | the first record that shows the secretary had it: its message confirmed, an Issue filed for it, a question about it, or its end; null while `waiting` |
| `requests[].ended_at` | when the secretary ended it, or null |
| `requests[].issues` | the Issues makibad holds as come from it, each `owner/name#n`: filed for it, named at its end, or with its line `Request:`, also a line an edit set out to write before GitHub took it; not their follow-ups. Empty until there is one |
| `requests[].words` | the secretary's sentences on why there is no Issue, as written, or null. Promised, unlike the model's other `words` fields |
| `band.rows` | the tasks that need attention now |
| `failures.rows` | the failed tasks |
| `failures.rows[].task_id` | the task |
| `failures.rows[].project` | its project |
| `failures.rows[].kind` | what kind of failure |
| `failures.rows[].row.state` | the row's state key |
| `ranges` | the ranges of work |
| `ranges[].id` | the range's id |
| `ranges[].project` | its project |
| `ranges[].status` | its status |
| `ranges[].items` | its Issues |
| `ranges[].items[].issue` | the Issue's number |
| `ranges[].items[].place` | where the Issue is (landed, closed, waiting_person, review, in_work, not_in, skipped) |
| `ranges[].items[].task_id` | the task working on it, or null |
| `ranges[].items[].pr` | its pull request, or null |
| `ranges[].items[].row.state` | the row's state key |
| `ranges[].usage` | the sums of the range's tasks, as the entries of `usage.tasks` without `task_id`; absent where none of its tasks has a recorded call (Issue 2482) |
| `usage` | the tokens makibad recorded and their cost; absent where no call is recorded (Issue 2482) |
| `usage.tasks` | one entry per task; the oldest may be left out (see "The size of the answer", Issue 2830) |
| `usage.tasks_total` | how many tasks have a recorded call (Issue 2830) |
| `usage.tasks_left_out` | how many of them have no entry in `usage.tasks` (Issue 2830) |
| `usage.days_total` | how many days `usage.days` would have whole (Issue 2830) |
| `usage.days_left_out` | how many of the oldest are left out (Issue 2830) |
| `usage.clauses[].prs_total` | how many pull requests the clause has landed (Issue 2830) |
| `usage.clauses[].prs_left_out` | how many of them are not in `prs` (Issue 2830) |
| `usage.tasks[].task_id` | the task |
| `usage.tasks[].input` | input tokens |
| `usage.tasks[].output` | output tokens |
| `usage.tasks[].cache_write` | cache write tokens |
| `usage.tasks[].cache_read` | cache read tokens |
| `usage.tasks[].cost` | tokens times the price table the person set with `config set usage_prices` (price per million tokens, per model and kind), at API prices, not what a subscription charged; null, never zero, where a model has no price or a kind is unknown |
| `usage.tasks[].cost_unknown` | `{models, kinds}`: the models with no price and the unreported kinds that make `cost` null |
| `usage.tasks[].cost_priced` | the cost of the calls that can be priced, beside a `cost` that is null; equal to `cost` where nothing is left out; null, never zero, where no call can be priced. Every sum that has `cost` (tasks, overhead, days, clauses, ranges' `usage`) has it (Issue 2520) |
| `usage.tasks[].left_out` | what `cost_priced` leaves out: `{calls, input, output, cache_write, cache_read, models, kinds}`, the calls and tokens of the rows with an unpriced model or an unknown kind, and the models and kinds as `cost_unknown` names them; `calls` is 0 where `cost` is complete |
| `usage.tasks[].cost_priced_words` | the words that say the priced cost leaves calls out and how many; null where `cost` is complete or no call is priced |
| `usage.tasks[].cache_share` | cache read / (input + cache write + cache read), or null |
| `usage.tasks[].newest_at` | the time of the newest call the sum counts, so up to when it holds; every sum has it, null where no time is known (Issue 2788) |
| `usage.tasks[].roles` | the task's sum in parts, which add up to it; each a sum as `usage.tasks[]` has it (cost, `cost_priced`, `left_out`, `newest_at` and the words), or null where the part has no recorded call (Issue 2788) |
| `usage.tasks[].roles.worker` | the worker's sum |
| `usage.tasks[].roles.reviews` | the sum of the review rounds' readers |
| `usage.tasks[].roles.other` | the sum of every other role |
| `usage.tasks[].rounds` | the task's review rounds in the order they started, design and diff; empty where it has had none. In a period (`usage.period`), a task is listed only with a call in it, and its entry holds the rounds that started in the period or count a call of it (Issue 2788) |
| `usage.tasks[].rounds[].mode` | `design` or `diff` |
| `usage.tasks[].rounds[].round` | the round's number among the task's rounds of its mode; a round that was not counted leaves its number to the next one |
| `usage.tasks[].rounds[].verdict` | `passed`, `not-established` or `unavailable`, as recorded at the round's end; null for a round under way, one a stop of makibad cut off, and one older than the record. A round whose answer could not be recorded is `not-established`, or null when its end could not be recorded either (Issue 2829) |
| `usage.tasks[].rounds[].running` | true while the round is under way: its readers' sum is not yet known. A round whose end could not be recorded reads as under way until the task's next round, a restart of makibad or the task's close |
| `usage.tasks[].rounds[].reviews` | the sum of the round's readers; null, never zero, for a round under way and where no call of its readers is recorded |
| `usage.tasks[].rounds[].worker` | the worker's sum from the start of the round before (from the task's start for the first) to this round's start, so calls made while the round before ran are in it; null where no call is recorded |
| `usage.tasks[].since_last_round` | the worker's sum since the last round started (all of it where the task has had none), or null. Where the task has rounds, a call whose time cannot be read is in neither this nor a round's `worker`, only in `roles.worker` |
| `usage.overhead` | the same sums for what belongs to no task (the secretary, the curator), or null |
| `usage.period` | `{from, to}` (UTC) when `makiba status --json --usage-week`, `--usage-from` or `--usage-to` asked for a period: every sum above is then of the calls at or after `from` and before `to`, a task spanning the bound split by its calls' times; a week ending now is the period when only the week is asked; null for all time, the default (Issue 2506). `usage.clauses` and their `prs` then hold only the tasks with a call in the period |
| `usage.days` | the same sums per day of the calls' times, in the host's local time zone, the oldest first. A day with no recorded call between two days that have some is an entry with no calls, unless more than 3660 such days lie between them (a call's time that is far off). In a period (`usage.period`) only that period's calls make days (Issue 2789) |
| `usage.days[].day` | the day, `YYYY-MM-DD`, or null for a time that could not be read (last) |
| `usage.days[].calls` | the day's calls; 0 on a day with no recorded call |
| `usage.days[].cost` | the day's cost, as `usage.tasks[].cost`; null also on a day with no recorded call |
| `usage.days[].cost_priced` | as `usage.tasks[].cost_priced`, of the day. A day is added from its rows of one role and model, so where one role's call lacks a count, the day keeps the other roles' calls of that model (Issue 2789) |
| `usage.days[].left_out` | as `usage.tasks[].left_out`, of the day |
| `usage.days[].cost_words` | the day's cost in words; on a day with no recorded call, that there is none |
| `usage.days[].price_basis_words` | the words "at API prices, not what was paid"; every sum has it |
| `usage.days[].parts` | the day's sum in parts, one per group and always all of them, in one fixed order: `worker`, `reviews`, `secretary`, `curator`, `makibad`, `other`. Each is a sum as the day is, and they add up to it (Issue 2789). Tokens and calls add up exactly; each cost is rounded to 6 decimals on its own, so the parts' costs add up to the day's within that rounding |
| `usage.days[].parts[].group` | the group's key: `worker`; `reviews` (the review rounds' readers); `secretary`; `curator`; `makibad` (makibad's own model calls); `other` (every other role, and a call whose role is not known) |
| `usage.days[].parts[].words.label` | the group's name in the person's language |
| `usage.days[].parts[].calls` | the part's calls; 0 where the group has none that day |
| `usage.days[].parts[].cost` | as `usage.days[].cost`, of the part; null where the group has no call that day |
| `usage.days[].parts[].cost_priced` | as `usage.tasks[].cost_priced`, of the part |
| `usage.days[].parts[].left_out` | as `usage.tasks[].left_out`, of the part: how many calls it leaves out, and which models and kinds |
| `usage.days[].parts[].cost_priced_words` | as `usage.tasks[].cost_priced_words`, of the part |
| `usage.days[].parts[].cost_words` | as `usage.days[].cost_words`, of the part |
| `usage.days[].parts[].price_basis_words` | as `usage.days[].price_basis_words` |
| `usage.clauses` | what each goal-ledger clause has cost so far, one entry per clause its tasks' Issues named at dispatch, by number, and a last one with `clause` null for tasks whose Issue named none (Issue 2483) |
| `usage.clauses[].clause` | the clause's number (`G<n>`), or null for "no clause"; a clause the ledger no longer has still shows under its number |
| `usage.clauses[].project` | the project whose ledger the clause is of (a clause number is per project, so one clause per project is one entry), or null for "no clause" |
| `usage.clauses[].input` | the four token sums of the clause's tasks (`output`, `cache_write` and `cache_read` likewise), with `cost`, `cost_unknown` and `cache_share` as `usage.tasks[]` has them |
| `usage.clauses[].prs` | the landed pull requests of the clause's tasks, in the order they landed, each `{task_id, repo, pr}` |
| `usage.clauses[].words.label` | the clause's name in the person's language |
| `ready.rows` | the Issues makiba could start next |
| `ready.rows[].ref` | the Issue as `<project slug>#N`, or `<repo>#N` where it has no project |
| `ready.rows[].issue` | the Issue's number |
| `ready.rows[].repo` | the repository |
| `ready.not_ready` | the Issues the scan left out |
| `ready.not_ready[].ref` | the Issue as `<project slug>#N`, or `<repo>#N` where it has no project |
| `ready.not_ready[].kind` | why it was left out, as a key |
| `ready.not_ready[].reason` | the reason, as recorded |
| `ready.not_ready[].blocked_by` | the Issues it waits for, as `{repo, issue, open, alone}`, or null (interface 3, Issue 2386) |
| `one_off` | the tasks that belong to no range |
| `one_off[].task_id` | the task |
| `one_off[].project` | its project |
| `one_off[].status` | its status |
| `pull_requests` | the pull requests makiba watches |
| `pull_requests[].repo` | the repository |
| `pull_requests[].pr` | the number |
| `pull_requests[].task_id` | the task |
| `pull_requests[].ci` | the CI result, or null |
| `pull_requests[].state` | open, merged or closed |
| `projects` | the projects |
| `projects[].slug` | the project's slug |
| `projects[].repo` | its repository, or null |
