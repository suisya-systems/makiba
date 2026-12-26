-- Migration v17: a request for new work, handed over by a program that holds the person's key
-- (Issue 2882). `messages.kind` takes `request`, the kind the secretary gets such a request in. A
-- CHECK cannot be changed in place, so `messages` is made again with every column of v4 and its
-- rows copied by name (SQLite's own procedure, as v10, v13 and v16 did: foreign keys off around the
-- transaction). Every row and its id, the index `idx_messages_recipient` and the counter of
-- AUTOINCREMENT are kept, so no id is given a second time. Only v4 makes the table (one shape, in
-- a ledger of any age), no trigger is on it, and no table of v16 refers to it.
-- `person_requests` and `person_request_issues` are new. They are made only where they are not
-- there, so a ledger that holds them without this version's record is brought through too.
-- Nothing deletes a row of `person_requests`: a key is remembered for good. The script leaves its
-- transaction open: `db::migrate` reads `foreign_key_check` inside it and commits only when it
-- finds nothing, else rolls back (`checked_rebuild`). Checked by the versions `is_current`
-- requires and by tests/person_request_2882.rs (a v16 ledger with messages, a half-migrated one,
-- a message whose event is gone).
PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE messages_v17 (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id    INTEGER NOT NULL UNIQUE REFERENCES events(id) ON DELETE CASCADE,
  sender      TEXT NOT NULL,
  recipient   TEXT NOT NULL,
  kind        TEXT NOT NULL CHECK (kind IN ('message','report_start','report_done','report_blocked','notice','request')),
  run_id      INTEGER REFERENCES runs(id) ON DELETE SET NULL,
  body        TEXT NOT NULL
);
INSERT INTO messages_v17 (id, event_id, sender, recipient, kind, run_id, body)
SELECT id, event_id, sender, recipient, kind, run_id, body FROM messages;
DELETE FROM sqlite_sequence WHERE name = 'messages_v17';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'messages_v17', seq FROM sqlite_sequence WHERE name = 'messages';
DROP TABLE messages;
ALTER TABLE messages_v17 RENAME TO messages;
CREATE INDEX idx_messages_recipient ON messages(recipient);

CREATE TABLE IF NOT EXISTS person_requests (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  request_key TEXT NOT NULL UNIQUE        -- the caller's own name of the request
              CHECK (length(request_key) = 32 AND request_key NOT GLOB '*[^0-9a-f]*'),
  received_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  source      TEXT NOT NULL,              -- the program that handed it over, as it named itself
  words_by    TEXT NOT NULL CHECK (words_by IN ('person','ai')),
  text        TEXT NOT NULL,              -- the bytes as they came
  message_id  INTEGER NOT NULL UNIQUE REFERENCES messages(id),
  ended_at    TEXT,                       -- null: open
  why         TEXT,                       -- why it came to no Issue
  language    TEXT,                       -- the conversation language `why` was written under
  CHECK (ended_at IS NOT NULL OR (why IS NULL AND language IS NULL)),
  CHECK (why IS NOT NULL OR language IS NULL)
);
CREATE TABLE IF NOT EXISTS person_request_issues (
  request_id  INTEGER NOT NULL REFERENCES person_requests(id),
  repo        TEXT NOT NULL,              -- OWNER/NAME
  number      INTEGER NOT NULL,
  PRIMARY KEY (request_id, repo, number)
);
CREATE INDEX IF NOT EXISTS idx_person_request_issues_issue ON person_request_issues(repo, number);

INSERT INTO schema_migrations (version, description)
VALUES (17, 'makiba: messages.kind request, person_requests, person_request_issues (Issue 2882)');
