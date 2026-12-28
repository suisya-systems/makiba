//! Issue 1792: the landing record of an approved skill candidate. The dispatch of the candidate's
//! task records its pattern and form (`delegate_sent`); when the task's pull request merges
//! (`pr_merged`), makibad saves the raw note `form-landed` with the four headings, from those two
//! records alone. The checks before the person is told the form is in stay the secretary's.
//!
//! A run is due when it has a pattern and a form, its newest `pr_merged` exists, and the run has
//! no `form-landed` raw note saved yet (`raw_note_saved`, whoever saved it): the pull request's
//! record is saved once, as the idem `form-landed-<owner/name>#<n>` it had when the secretary
//! saved it by hand.

use crate::db::Result;
use crate::db::writer::StateWriter;
use serde_json::json;

/// What a due landing record is made of.
struct Due {
    task: String,
    pattern: String,
    form: String,
    repo: String,
    pr: i64,
    merged: String,
}

/// Whether no landing record is due, kept until the ledger changes. Only this answer is: a due row
/// may hold a date in local time.
fn none_due(w: &StateWriter) -> Result<bool> {
    w.kept("form_landed: none due", || Ok(due(w)?.is_empty()))
}

/// The runs whose landing record is not saved yet.
fn due(w: &StateWriter) -> Result<Vec<Due>> {
    let mut st = w.conn().prepare(
        "SELECT r.task_id, json_extract(d.payload_json, '$.pattern'),
                json_extract(d.payload_json, '$.form'),
                json_extract(m.payload_json, '$.repo'), json_extract(m.payload_json, '$.pr'),
                coalesce(substr(json_extract(m.payload_json, '$.merged_at'), 1, 10),
                         date(m.occurred_at, 'localtime'))
           FROM runs r
           JOIN events d ON d.id = (SELECT min(id) FROM events
                                     WHERE run_id = r.id AND kind = 'delegate_sent')
           JOIN events m ON m.id = (SELECT max(id) FROM events
                                     WHERE run_id = r.id AND kind = 'pr_merged')
          WHERE json_valid(d.payload_json) AND json_valid(m.payload_json)
            AND json_extract(d.payload_json, '$.pattern') IS NOT NULL
            AND json_extract(d.payload_json, '$.form') IS NOT NULL
            AND json_extract(m.payload_json, '$.repo') IS NOT NULL
            AND json_extract(m.payload_json, '$.pr') IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM events s
                             WHERE s.run_id = r.id AND s.kind = 'raw_note_saved'
                               AND json_valid(s.payload_json)
                               AND (json_extract(s.payload_json, '$.file')
                                      GLOB 'raw/[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]-form-landed.md'
                                 OR json_extract(s.payload_json, '$.file')
                                      GLOB 'raw/[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]-form-landed-[0-9]*.md'
                                      AND substr(json_extract(s.payload_json, '$.file'), 28,
                                                 length(json_extract(s.payload_json, '$.file')) - 30)
                                          NOT GLOB '*[^0-9]*'))
          ORDER BY m.id",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok(Due {
                task: r.get(0)?,
                pattern: r.get(1)?,
                form: r.get(2)?,
                repo: r.get(3)?,
                pr: r.get(4)?,
                merged: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The text of the record: the four headings, the lines of the first one from the records.
fn text(d: &Due) -> String {
    let kept = "a landing record (Issue 330)";
    format!(
        "## Facts\npattern: {}\nform: {}\npull request: {}#{}\nmerged: {}\n\n## Judgment\n{kept}\n\n## Grounds\n{kept}\n\n## Where it applies\n{kept}\n",
        d.pattern, d.form, d.repo, d.pr, d.merged
    )
}

/// One pass: save the landing record of each due run. A record that cannot be saved is tried
/// again at the next tick.
pub fn pass(w: &StateWriter) -> Result<()> {
    if none_due(w)? {
        return Ok(());
    }
    for d in due(w)? {
        // The save and its `raw_note_saved` event are one transaction, and the due check is read
        // again inside it.
        let saved = w.transaction(|w| {
            if !due(w)?.iter().any(|x| x.task == d.task) {
                return Ok(None);
            }
            let args = json!({"task": d.task, "topic": "form-landed", "text": text(&d)});
            Ok(Some(super::door::note(w, "makibad", &args)))
        })?;
        if let Some(Err(e)) = saved {
            eprintln!("makibad: the form-landed note of {}: {e:?}", d.task);
        }
    }
    Ok(())
}
