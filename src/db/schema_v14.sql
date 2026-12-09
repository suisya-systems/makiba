-- Migration v14: the pending status `set_aside` (Issue 1637): the secretary's own refused-step
-- entry that the secretary set aside with a reason. It is not on the person's needs-answer list,
-- is neither answered nor withdrawn, and the person can still answer or withdraw it. SQLite cannot
-- change a CHECK, so the table is made again; it keeps every column, every row as it is, and the
-- index `idx_pending_status`. No foreign key or trigger refers to `pending`, and every older shape
-- of the table was made again by v12 first. Checked by `db::migrate` (the versions `is_current`
-- requires) and by tests/set_aside_1637.rs.
BEGIN;
CREATE TABLE pending_v14 (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  run_id        INTEGER REFERENCES runs(id) ON DELETE SET NULL,
  kind          TEXT NOT NULL CHECK (kind IN ('question','prompt','merge')),
  question      TEXT NOT NULL,
  context_json  TEXT NOT NULL DEFAULT '{}',   -- background, if_yes, if_no, recommend, why; a merge's reading
  prompt_text   TEXT,                         -- kind = 'prompt': the screen lines recorded
  prompt_sum    TEXT,                         -- SHA-256 of prompt_text, normalized
  status        TEXT NOT NULL DEFAULT 'open'
                CHECK (status IN ('open','escalated','answered','withdrawn','set_aside')),
  answer        TEXT,
  answered_by   TEXT,
  answered_at   TEXT
);
INSERT INTO pending_v14 (id, created_at, run_id, kind, question, context_json, prompt_text,
                         prompt_sum, status, answer, answered_by, answered_at)
SELECT id, created_at, run_id, kind, question, context_json, prompt_text,
       prompt_sum, status, answer, answered_by, answered_at FROM pending;
DROP TABLE pending;
ALTER TABLE pending_v14 RENAME TO pending;
CREATE INDEX idx_pending_status ON pending(status);
INSERT INTO schema_migrations (version, description)
VALUES (14, 'makiba: pending.status set_aside, a refused step of the secretary the secretary set aside (Issue 1637)');
COMMIT;
