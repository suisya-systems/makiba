-- Migration v19: indexes for the reads makibad's loop makes of a run's events by kind, of a kind's
-- events by the pull request, range or launch their payload names, and of the merge commands and the
-- watches of a pull request (Issue 2975). No table, column, row or trigger changes.
--
-- Each index is made in a transaction of its own, so the write lock is held for one at a time, and
-- the version is recorded last: a build that stopped half way is taken up where it stood by the next
-- open. No step of `migrate` makes `events`, `commands` or `pr_watches` again, so none drops these
-- indexes and `is_current` asks for the version alone; a step that does make one of them again must also make
-- its indexes again and have `is_current` count them, as v18's are. Checked by
-- tests/tick_reads_2975.rs.
--
-- `json_valid` stands first in each condition: the `events` of an M1 ledger and `commands.args_json`
-- have no CHECK, and `json_extract` ends with an error on a row that is no JSON. Such a row is left
-- out of the index. A query finds one of these indexes only when it says `json_valid(<column>)`
-- itself and compares the same expression with a value that brings no column's affinity:
-- `= +l.spawn_id`, not `= l.spawn_id`.
--
-- Going back to v18, with makibad stopped and a copy of the ledger made (the test runs these lines):
-- back: DROP INDEX IF EXISTS idx_events_run_kind;
-- back: DROP INDEX IF EXISTS idx_events_pr;
-- back: DROP INDEX IF EXISTS idx_events_range_id;
-- back: DROP INDEX IF EXISTS idx_events_spawn_id;
-- back: DROP INDEX IF EXISTS idx_commands_merge_pr;
-- back: DROP INDEX IF EXISTS idx_pr_watches_pr;
-- back: DELETE FROM schema_migrations WHERE version = 19;

CREATE INDEX IF NOT EXISTS idx_events_run_kind ON events(run_id, kind);
CREATE INDEX IF NOT EXISTS idx_events_pr ON events(kind, json_extract(payload_json, '$.pr'))
  WHERE json_valid(payload_json) AND json_extract(payload_json, '$.pr') IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_events_range_id ON events(kind, json_extract(payload_json, '$.range_id'))
  WHERE json_valid(payload_json) AND json_extract(payload_json, '$.range_id') IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_events_spawn_id ON events(kind, json_extract(payload_json, '$.spawn_id'))
  WHERE json_valid(payload_json) AND json_extract(payload_json, '$.spawn_id') IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_commands_merge_pr ON commands(json_extract(args_json, '$.pr'))
  WHERE verb = 'merge' AND json_valid(args_json);
CREATE INDEX IF NOT EXISTS idx_pr_watches_pr ON pr_watches(pr);

INSERT OR IGNORE INTO schema_migrations (version, description)
VALUES (19, 'makiba: indexes on events by run and kind and by what a payload names, on merge commands and on pr_watches(pr) (Issue 2975)');
