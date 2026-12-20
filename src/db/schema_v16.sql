-- Migration v16: a model call of no launched session (Issue 2481). A review round's reader runs
-- under no launch, so `usage_calls.launch_id` may be null: null is "a call of no launched
-- session", recorded at a round's end by the door. A NOT NULL cannot be dropped in place, so
-- `usage_calls` is made again with every column of v15 and its rows copied by name (SQLite's own
-- procedure, as v10 and v13 did: foreign keys off around the transaction). Every row, every column
-- and the index `idx_usage_calls_task` are kept; only v15 makes the table (one shape), no table
-- refers to it and no trigger is on it. `usage_folders` and `usage_reads` are not changed. The
-- script leaves its transaction open: `db::migrate` reads `foreign_key_check` inside it and
-- commits only when it finds nothing, else rolls back (`checked_rebuild`). Checked by the
-- versions `is_current` requires and by tests/review_usage_2481.rs (a v15 ledger with a row, a
-- v14 ledger, a row whose launch is gone).
PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE usage_calls_v16 (
  call_id     TEXT PRIMARY KEY,          -- the model call's id, as the agent's reader gives it
  launch_id   INTEGER REFERENCES run_launch(id) ON DELETE CASCADE,  -- null: no launched session
  task_id     TEXT,                      -- the run's task; null for a call of no task
  role        TEXT NOT NULL,             -- run_launch.role, or `reviewer` for a review round
  model       TEXT NOT NULL,             -- the call's model, or 'unknown'
  input       INTEGER,                   -- null: not reported
  output      INTEGER,
  cache_write INTEGER,
  cache_read  INTEGER,
  at          TEXT NOT NULL              -- the call's time, as the agent wrote it, or its record's
);
INSERT INTO usage_calls_v16 (call_id, launch_id, task_id, role, model, input, output,
                             cache_write, cache_read, at)
SELECT call_id, launch_id, task_id, role, model, input, output, cache_write, cache_read, at
FROM usage_calls;
DROP TABLE usage_calls;
ALTER TABLE usage_calls_v16 RENAME TO usage_calls;
CREATE INDEX idx_usage_calls_task ON usage_calls(task_id);

INSERT INTO schema_migrations (version, description)
VALUES (16, 'makiba: usage_calls.launch_id nullable, a call of no launched session (Issue 2481)');
