-- Migration v15: the tokens of each launched session (Issue 2407). Three tables are added; no
-- table is made again, and every existing table, column, row, index and trigger is kept as it is.
-- `usage_calls` holds one row per model call an agent's own record of a conversation shows,
-- `usage_folders` the launch folders whose records are read (outstanding while `settled_at` is
-- null), `usage_reads` how far each file of them is read. One writer, `daemon::usage`, writes all
-- three; `status_local` sums `usage_calls`. Checked by `db::migrate` (the versions `is_current`
-- requires) and by tests/task_usage_2407.rs (a v14 ledger brought to v15).
BEGIN;
CREATE TABLE usage_calls (
  call_id     TEXT PRIMARY KEY,          -- the model call's id, as the agent's reader gives it
  launch_id   INTEGER NOT NULL REFERENCES run_launch(id) ON DELETE CASCADE,
  task_id     TEXT,                      -- the run's task; null for a launch without a run
  role        TEXT NOT NULL,             -- run_launch.role
  model       TEXT NOT NULL,             -- the call's model, or 'unknown'
  input       INTEGER,                   -- null: not reported
  output      INTEGER,
  cache_write INTEGER,
  cache_read  INTEGER,
  at          TEXT NOT NULL              -- the call's time, as the agent wrote it
);
CREATE INDEX idx_usage_calls_task ON usage_calls(task_id);
CREATE TABLE usage_folders (
  worktree    TEXT PRIMARY KEY,          -- a launch's folder (run_launch.worktree)
  launch_id   INTEGER NOT NULL REFERENCES run_launch(id) ON DELETE CASCADE,  -- its newest launch
  task_id     TEXT,                      -- that launch's run's task; null without a run
  role        TEXT NOT NULL,
  settled_at  TEXT                       -- set once its records are read for good
);
CREATE INDEX idx_usage_folders_open ON usage_folders(worktree) WHERE settled_at IS NULL;
CREATE INDEX idx_usage_folders_launch ON usage_folders(launch_id);
CREATE TABLE usage_reads (
  path        TEXT PRIMARY KEY,          -- a file of an agent's record
  worktree    TEXT NOT NULL REFERENCES usage_folders(worktree) ON DELETE CASCADE,
  offset      INTEGER NOT NULL DEFAULT 0, -- bytes taken: whole lines, or a skipped line's chunks
  skipping    INTEGER NOT NULL DEFAULT 0, -- 1 while inside a line longer than the line cap
  seen_size   INTEGER NOT NULL DEFAULT 0, -- the file's size at the last read
  skipped     INTEGER NOT NULL DEFAULT 0  -- how many over-long lines were skipped
);
CREATE INDEX idx_usage_reads_worktree ON usage_reads(worktree);
INSERT INTO schema_migrations (version, description)
VALUES (15, 'makiba: usage_calls, usage_folders, usage_reads, the tokens of each launched session (Issue 2407)');
COMMIT;
