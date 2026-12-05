---
paths:
  - "src/db/**"
  - "src/daemon/anomalies.rs"
---

# sqlite-state-db-changes

When: before changing makiba's state.db schema, a migration, a trigger, a JSON column, the open path, code that writes inside a transaction, or a query of `src/daemon/anomalies.rs`.

This rule is loaded because you read or edited one of the files above (docs/design/lessons.md section 5.1, form 2; Issue 547). Check each point against the code before you use it.

- A migration that rebuilds a table handles every older shape of it the code still migrates: `tests/db_writer.rs` migrates minimal M1 and pre-ledger databases. Read the table's `sqlite_master.sql` and decide per shape; do not copy by a fixed column list. Test from a pre-change, a half-migrated and a bad-old-row database, not only an empty one.
- In a rebuild: foreign keys off around the transaction, drop a referring trigger first, re-create triggers in their original order. "Add a column, then backfill" goes in one transaction.
- spec.md section 5 repeats the statements of migrations v4 to v9 in its `sql` blocks, and `tests/spec_matches_code.rs` (`section_5_sql_is_migration_v4`) compares those blocks with the v4 to v9 scripts only. A migration after v9 is described in prose, in a paragraph of the section 5 subsection of the table it changes (v10 and v13 in 5.8, v12 in 5.5), with no `sql` block: what it changes, what it keeps (columns, rows, indexes, triggers), and how it is checked (for a rebuild with foreign keys off, `migrate` reads `PRAGMA foreign_key_check` inside the open transaction; the versions `is_current` requires). A `sql` block of a later script in section 5 fails that test.
- `INSERT OR REPLACE` fires no `BEFORE DELETE` or `BEFORE UPDATE` trigger; a `BEFORE INSERT` trigger refuses before the CHECK, with another error. Test an append-only claim with UPDATE, DELETE, upsert and `INSERT OR REPLACE`.
- `json_extract` raises on malformed JSON. A new JSON column gets the `json_valid` CHECK; a query over an unchecked column adds `AND json_valid(col)`.
- A scalar subquery that finds no row, and a predicate over a missing optional JSON field, are NULL: wrap the predicate in `COALESCE(..., 0)`. In `anomalies::pass_at` a NULL read as bool stops the pass for every run. Test with a scene where the row or field is missing beside a run that must still raise.
- `StateWriter::transaction` joins an open transaction: an error inside it reaches the opener unchanged, or the caller returns an error itself.
- The open path takes no write lock when it has nothing to write. In WAL mode a read transaction that upgrades to a write succeeds when the write lock is free and no other connection has committed since its read began; otherwise it is refused at once, without the busy timeout: with SQLITE_BUSY while another connection holds the write lock, and with SQLITE_BUSY_SNAPSHOT when another connection committed after the read (its snapshot is stale). A write that changes no row still takes the lock. "database is locked" names the waiter, not the holder.
- A cost test counts VM steps (`progress_handler`) and asserts the count stays equal across history sizes; it is not a time bound.

The curated note `curated/sqlite-state-db-changes.md` in the knowledge folder holds the facts and grounds. The folder is the one makibad's curator uses: `$MAKIBA_KNOWLEDGE_DIR` in makibad's environment, else `~/makiba-knowledge` (`src/daemon/curator.rs`). A worker's environment does not carry the variable: look in the default, and when it is not there, ask the secretary for the path. Read the raw notes it names for how each earlier failure was found; each is found by its file name in `raw/` or `raw/archive/` of that folder:

- 2026-11-22-sqlite-triggers-constraints-and-migrations.md
- 2026-11-23-acceptance-trailer-paragraph-and-keyed-records.md
- 2026-11-23-sqlite-open-takes-write-lock.md
- 2026-11-23-table-rebuild-must-handle-every-old-shape.md
- 2026-11-25-coalesce-a-scalar-subquery-predicate.md
- 2026-11-27-hold-the-lock-until-refused.md
- 2026-11-28-locked-lines-name-the-waiter.md
- 2026-11-29-sql-predicates-over-optional-json.md
- 2026-11-30-read-only-sqlite-open-leaves-sidecars.md
- 2026-11-30-sql-cost-test-by-vm-steps.md

When your report carries a `Lessons:` line, name this note there with the source `rule`.
