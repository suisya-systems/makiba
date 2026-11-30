# The names a ledger record's SQL may use (Issue 698)

## 1. The question and the answer

Issue 698 asked which ledger records get one typed place that writes and reads their whole life, in what form, and in what order. The owner answered on 2026-11-29: option B. The SQL stays where it is. makiba adds constants for event kinds, typed accessors for payload fields, and a test that fails when SQL in `src/` names a kind or a payload path that `src/spec.rs` does not have.

Options A (one module per record), C (one view per record) and D (leave it) are not built.

## 2. What the code holds today

Read on origin/main 007d348.

- `src/spec.rs` lists 57 event kinds: `EVENT_KINDS_CARRIED` (14) and `EVENT_KINDS_NEW` (43). `tests/spec_matches_code.rs` holds them equal to spec.md section 10's first line and the files of `docs/design/spec/events/`.
- The SQL of `src/` (`.rs` and `.sql` files) compares a `kind` column with 81 different literals (`kind =`, `IN`, `NOT IN`, `<>`, `!=`). 71 are event kinds. 26 of them are in neither list of `src/spec.rs`: `acceptance_approved`, `ahead_released`, `ahead_settled`, `build_behind`, `design_reported`, `landed_in_clone`, `landing_scanned`, the merge act's and makibad's merge request's eight kinds, `pr_closed`, `pr_read`, `pr_reopened`, `queue_dequeue_ended`, `queue_dequeue_requested`, `queue_readiness`, `range_hours_past`, `run_parked`, `run_unparked` and the suite grant's three kinds. Every one of the 26 is named in spec.md section 10's prose, which keeps them "out of the folder spec/events/" on purpose. The other 10 literals are the `kind` values of other tables: `messages` (`message`, `report_start`, `report_done`, `report_blocked`, `notice`), `pending` (`question`, `prompt`, `merge`) and `run_launch` (`code`, `document`).
- SQL reads or writes 92 different JSON paths of `events.payload_json` (`json_extract`, `json_type`, `json_each`, `json_set`, with or without a table alias). `src/spec.rs` lists none of them. Three sites build a path with `format!`: two put a field into a path (`'$.{field}'`, in `belt::current_pr_sql` and in the `newest` closure of `src/daemon/prwatch.rs`), and the values their callers pass give `$.repo`, `$.pr`, `$.head_oid`, `$.merge_state` and `$.title`; the third puts the whole path in (`'{path}'`, in `dequeue_outcomes` of `src/daemon/prwatch.rs`, the path from `DequeueKey::column()`), which gives `$.attempt` and `$.stay`. An earlier version of this note counted 91 and two sites: it missed the third site, and so `$.stay`, which no other SQL names (Issue 969).
- `commands.args_json`, `commands.result_json` and `pending.context_json` are read with `json_extract` too (about 120 calls). They are not event payloads; section 4 orders them.

Where the Issue's text and the code differ: the Issue counts "about 80 event kinds" in SQL; 81 is the count of `kind` literals, of which 71 are event kinds. The Issue reads the base dd64f5a; this note reads 007d348.

## 3. The first build: the check (pull request 964)

A new test target, `tests/sql_names_spec.rs`, reads every `.rs` and `.sql` file under `src/` as text and finds:

- each literal compared with a `kind` column: `kind` (a whole word, so `error_kind` is not one) followed by `=`, `==`, `<>`, `!=`, `IN` or `NOT IN`, then one literal or a parenthesised list of literals in single quotes. SQL keywords and the column and function names are matched in any case. Rust's line continuation (`\` at a line's end) and new lines between the parts are read through.
- a kind list or a path put into a query with `format!` (`kind IN ({kinds})`, `'$.{field}'`): read from what fills the placeholder: for `{}` the `format!`'s argument at that position; a `const` of that name (`door::MERGE_OUTCOMES`); the argument at that position of each call of the nearest closure or function before it that takes the name as a parameter (`newest("'pr_read'", "head_oid")`, `current_pr_sql("r", "repo")`); else the string literals of a `let` of that name. An argument that is neither a string literal nor a `const`, a placeholder with no value found, and a kind list with no literal are reported, and fail the test. A kind list made of `?` marks only (bound parameters, `vec!["?"; n].join(",")`) is accepted: it names no kind, and is not reported. Every such placeholder in `src/` resolves today. Step 1's reader reads a placeholder only inside a literal that starts with `$`; a placeholder that stands for the whole path (`'{path}'`) is read, and fails the test when it cannot be resolved, by step 2's check, `tests/sql_names_close.rs` (section 4).
- each JSON path literal (`'$...'`) inside the parentheses of a `json_*` call whose first argument is `payload_json`, with or without an alias (`e.payload_json`, `NEW.payload_json`). A path is kept up to its first `[` (an array index is not a name). A path holding a `format!` placeholder is read as above.

It fails when a kind is in none of the lists of `src/spec.rs`, or a path is not in `spec::EVENT_PAYLOAD_PATHS`, and names the file of each. It also checks its reader on short texts of its own (a kind or path it must find, a kind it must not take for one), so a reader that finds nothing cannot pass.

`src/spec.rs` gains:

- `EVENT_KINDS_OUT_OF_FOLDER`: every event kind spec.md section 10 names in its prose and keeps out of `docs/design/spec/events/`: the 26 above and `merge_done`, `merge_failed`, `merge_unknown`, `required_checks_read` and `run_in_review`, which SQL names through a `format!` list or a bound parameter, 31 in all. The test checks that each is written in backticks in section 10, is named as a string by a file of `src/` other than `src/spec.rs`, is listed once and is not a payload field. That the list holds every kind the prose names is not checked: the prose has no mark that tells a kind from a payload field. `tests/spec_matches_code.rs` is not changed: it reads the two existing lists only.
- `MESSAGE_KINDS`, `PENDING_KINDS`, `LAUNCH_KINDS`: the `kind` values of those tables, as their `CHECK` constraints in `src/db/` hold them.
- `EVENT_PAYLOAD_PATHS`: every payload path SQL uses, as written (`$.pr`, `$.review.state`). It held 93 when step 1 landed (6d596c3; two paths came after the reading of section 2); step 2 adds `$.stay`, 94. `$.stay` was missed because step 1's check read only a literal that starts with `$`, and `src/daemon/prwatch.rs` puts the whole path in with `format!` (`json_extract(r.payload_json, '{path}')`, the path from `DequeueKey::column()`).

What it catches: a kind or a path misspelt in a query, and a new kind or path added in SQL with no line in `src/spec.rs`, at `cargo test` and not at a review round. What it does not catch: a kind written by a Rust writer (`NewEvent.kind`) that no SQL names; a kind bound as a parameter (`kind = ?1` with a Rust string, as `newest_event_at(c, run, "run_in_review")` in `src/daemon/belt.rs` or `required_checks::EVENT`); a kind compared through a subquery (`(SELECT m.kind ...) IN ('report_done', 'report_blocked')` in `src/daemon/anomalies.rs`); a kind compared as `CASE kind WHEN 'x'`, as `'x' = kind`, or in a list that mixes a bound parameter and literals (`kind IN (?1, 'x')`), none of which `src/` holds today; a call written with a space before its parenthesis, which `cargo fmt --check` keeps out of `src/`; a path that is valid for one kind but read under another; and the JSON of other columns. Those are the later steps.

## 4. The order of the rest

Each step is one build Issue. The first records are the two the Issue names.

1. **The check** (section 3). It holds every record at once, at the level of names.
2. **A run's close** (built, Issue 961). `close` in `src/daemon/door.rs` (and the close step in `src/daemon/close.rs`, which reads the same `close` commands by `args_json` `$.task_id`) derives a run's state from `events` (`run_closed`), `messages` (`report_done`) and `commands` (`verb = 'close'`, `json_extract` of `args_json` `$.task_id` and `result_json` `$.result.closed`). The build: named constants in `src/spec.rs` for the kinds this derivation reads, used in place of the literals there (the SQL text built with `concat!` or `format!` from the constants, or bound as parameters); a typed accessor for the `close` command's `args_json` and `result_json` fields; and the check of section 3 extended to `commands.args_json` and `commands.result_json` paths, listed per verb.

   As built: `spec::KIND_RUN_CLOSED` and `spec::KIND_REPORT_DONE`, and `spec::close_command` (its `VERB`, and the accessors `task_id`, `abandon` and `closed`, which give the SQL expression of each field for an alias of the `commands` row); `close` of `src/daemon/door.rs` and `Close::pass` of `src/daemon/close.rs` build their SQL with `format!` from them. `spec::COMMAND_ARGS_PATHS` (14) and `spec::COMMAND_RESULT_PATHS` (10) list the paths per column, not per verb: a text check cannot tell which verb a query reads (`src/status_local.rs` reads one path across several verbs), as it cannot tell a payload path's kind. The check is a new test, `tests/sql_names_close.rs` (`tests/sql_names_spec.rs` is left as it is): it reads a `json_*` call on `payload_json`, `args_json` or `result_json` (the alias may be a `format!` placeholder, `{alias}.args_json`); it reads any literal of the call that holds a placeholder, so a placeholder that stands for a whole path (`'{path}'`) is resolved too, also from a tuple `let` of a function's result (`let (path, id) = key.column();`), and a value that is not a path is reported; and it reads a kind compared through a placeholder (`kind = '{KIND_RUN_CLOSED}'`) from the `const` that fills it. A call whose first argument is an expression (`json_set(COALESCE(result_json, '{}'), '$.error', ...)`) is not read, as in step 1.
3. **A pending entry.** The `pending` table's life (`question`, `prompt`, `merge`; `open`, `escalated`, answered) is written by `src/daemon/door.rs`, `src/daemon/prompts.rs` and the merge act, and read by `status_local.rs` and the person's call. The build: named constants for its kinds and states, a typed accessor for `context_json`, and the check extended to `pending.context_json` paths.
4. **The writers' and the parameters' kinds.** `NewEvent.kind` and the kinds bound as SQL parameters take the constants of `src/spec.rs`, and the check reads Rust writers' kinds too, so a kind written and never listed fails. Taken up after step 3, when a kind written by a writer and read by SQL is found misspelt, or when the step-2 and step-3 constants have landed.

A later step by kind of payload (a path checked against the kind its query names) is not ordered: it needs a reading of each query's `kind` and its `json_extract` together, which a text check reads poorly. It is taken up only if a path read under the wrong kind is found by a review or an incident.

## 5. How the effect is read

From makiba's own records, for the tasks whose diff touches the SQL of a run's close or of `pending` (the files of section 4, steps 2 and 3):

- the diff review rounds of each task: the `codex_round_started` rows of `makiba events --after 0 --json` (the command has no kind filter), counted per `task` where `mode` is `diff` or absent (the door counts a row with no `mode` as a diff round); and the findings of each round that name a kind, a payload path or a JSON field (the review answers the worker puts in its done report).
- before: the tasks of this kind merged in the 30 days before step 1 landed; after: the next 5 such tasks after each step lands.

The effect is there when the after tasks have no review finding about a misnamed kind or path, and their median diff rounds are not above the before median. A test failure of `tests/sql_names_spec.rs` at a worker's own run (in its done report) counts as a round saved.

## 6. The build Issues

Steps 2, 3 and 4 of section 4 are Issues 961, 962 and 963 (backlog), in that order.
