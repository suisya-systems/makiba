-- Migration v18: indexes for the messages of a run, the launches under way and the entries of a run
-- (Issue 2963). No table, column, row or trigger changes. Each is made only where it is not there,
-- so a ledger that holds one without this version's record is brought through too, and a second
-- process that waited here for the first finds everything done. IMMEDIATE, so that such a wait is
-- the busy timeout's and no stale read is refused at once. Checked by the versions `is_current`
-- requires and by tests/message_indexes_2963.rs.
BEGIN IMMEDIATE;

CREATE INDEX IF NOT EXISTS idx_messages_run ON messages(run_id, kind);
CREATE INDEX IF NOT EXISTS idx_run_launch_stage ON run_launch(stage);
CREATE INDEX IF NOT EXISTS idx_pending_run ON pending(run_id);

INSERT OR IGNORE INTO schema_migrations (version, description)
VALUES (18, 'makiba: indexes on messages(run_id, kind), run_launch(stage), pending(run_id) (Issue 2963)');

COMMIT;
