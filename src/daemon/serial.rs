//! Issue 1845: tasks that edit `skills/` or `roles/` go to origin one at a time.
//!
//! A branch is **shared** by its newest `branch_pushed`, `branch_updated` or `branch_found` (an
//! update that found its head at origin) that says so
//! (`shared`, judged on the head sent: `shared`). A **holder** of a branch is another branch of
//! the same project that is shared, with a run neither completed nor abandoned, whose pull
//! request is neither merged nor read closed, and that has been shared since before this one (or
//! this one is not). So of two, the one that has held its place longer always goes on.
//!
//! A push or update of a shared head that finds a holder stays `accepted` with one `push_waits`
//! (push.rs); once no holder stands, `push_resumes` is written and it starts again. A command
//! waits while it is `accepted` and the newest of the two events of it is `push_waits`
//! (`push_waits_sql`), the one condition every reader uses.

use super::design_approval::files_of;
use super::gate;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// SQL: an `accepted` command of the run `$run` waits, and `$more` holds of its `push_waits`
/// (alias `pw`).
macro_rules! push_waits_sql {
    ($run:literal, $more:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM events pw
               JOIN commands pc ON pc.status = 'accepted'
                AND pc.id = CASE WHEN json_valid(pw.payload_json)
                                 THEN json_extract(pw.payload_json, '$.command') END
              WHERE pw.run_id = ",
            $run,
            " AND pw.kind = 'push_waits'
                AND NOT EXISTS (SELECT 1 FROM events px
                      WHERE px.run_id = pw.run_id AND px.kind = 'push_resumes' AND px.id > pw.id
                        AND CASE WHEN json_valid(px.payload_json)
                                 THEN json_extract(px.payload_json, '$.command') END = pc.id)",
            $more,
            ")"
        )
    };
}
pub(crate) use push_waits_sql;

/// Whether the command `command` waits (see `push_waits_sql`); its status is the caller's to know.
pub(crate) fn command_waits(c: &Connection, command: i64) -> rusqlite::Result<bool> {
    let newest: Option<String> = c
        .query_row(
            "SELECT e.kind FROM events e
             WHERE e.run_id = (SELECT r.id FROM runs r JOIN commands m ON m.id = ?1
                     WHERE r.task_id = json_extract(m.args_json, '$.task'))
               AND e.kind IN ('push_waits', 'push_resumes')
               AND CASE WHEN json_valid(e.payload_json)
                        THEN json_extract(e.payload_json, '$.command') END = ?1
             ORDER BY e.id DESC LIMIT 1",
            [command],
            |r| r.get(0),
        )
        .optional()?;
    Ok(newest.as_deref() == Some("push_waits"))
}

/// The newest `shared` the records of `task`'s branch say; false where none does.
pub(crate) fn recorded_shared(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    let newest: Option<bool> = c
        .query_row(
            "SELECT json_extract(e.payload_json, '$.shared')
             FROM runs me JOIN runs r ON r.project_id = me.project_id
                  AND COALESCE(r.branch, 'makiba/' || r.task_id)
                      = COALESCE(me.branch, 'makiba/' || me.task_id)
             JOIN events e ON e.run_id = r.id
             WHERE me.task_id = ?1 AND e.kind IN ('branch_pushed', 'branch_updated', 'branch_found')
               AND json_valid(e.payload_json)
               AND json_extract(e.payload_json, '$.shared') IS NOT NULL
             ORDER BY e.id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    Ok(newest == Some(true))
}

/// Whether a newer head of `task`'s branch may be held back from origin by the order: makibad asks
/// for no merge meanwhile.
pub(crate) fn push_held(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    Ok(has_waited(c, task)? || may_wait(c, task)?)
}

/// Issue 1867: whether a command of a run of `task`'s branch has waited and not yet ended. Unlike
/// `push_waits_sql`, this still holds after `push_resumes`, while the push runs.
fn has_waited(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1
         FROM runs me JOIN runs r ON r.project_id = me.project_id
              AND COALESCE(r.branch, 'makiba/' || r.task_id)
                  = COALESCE(me.branch, 'makiba/' || me.task_id)
         JOIN events e ON e.run_id = r.id AND e.kind = 'push_waits'
         JOIN commands m ON m.status = 'accepted'
              AND m.id = CASE WHEN json_valid(e.payload_json)
                              THEN json_extract(e.payload_json, '$.command') END
         WHERE me.task_id = ?1)",
        [task],
        |r| r.get(0),
    )
}

/// Issue 1876: whether a push or update of `task`'s branch is `accepted` and may still come to
/// wait: it has no `push_waits` yet, and its job decides that from what holds when it starts
/// (push.rs), which the records do not keep. So it may wait while a holder stands, when a branch
/// has been released since it was accepted (the job may have started before that), and while a
/// push of another branch is ahead of it and its own branch holds no place yet.
fn may_wait(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    // The branch's `accepted` commands: the newest id and the oldest time.
    let (newest, since): (Option<i64>, Option<String>) = c.query_row(
        "SELECT max(m.id), min(m.received_at)
         FROM commands m
         JOIN runs r ON r.task_id = CASE WHEN json_valid(m.args_json)
                                         THEN json_extract(m.args_json, '$.task') END
         JOIN runs me ON me.project_id = r.project_id
              AND COALESCE(me.branch, 'makiba/' || me.task_id)
                  = COALESCE(r.branch, 'makiba/' || r.task_id)
         WHERE me.task_id = ?1 AND m.verb IN ('push', 'update') AND m.status = 'accepted'",
        [task],
        |r| r.try_into(),
    )?;
    let (Some(newest), Some(since)) = (newest, since) else {
        return Ok(false);
    };
    if holder(c, task)?.is_some() {
        return Ok(true);
    }
    let released: bool = c.query_row(
        "SELECT EXISTS (SELECT 1
         FROM runs me JOIN runs r ON r.project_id = me.project_id
              AND COALESCE(r.branch, 'makiba/' || r.task_id)
                  <> COALESCE(me.branch, 'makiba/' || me.task_id)
         JOIN events e ON e.run_id = r.id
              AND e.kind IN ('pr_merged', 'pr_closed', 'run_closed')
         WHERE me.task_id = ?1 AND e.occurred_at >= ?2)",
        [task, &since],
        |r| r.get(0),
    )?;
    if released {
        return Ok(true);
    }
    if recorded_shared(c, task)? {
        return Ok(false);
    }
    // One push of a project runs at a time, oldest first: only an older one can take a place
    // before this one is judged.
    c.query_row(
        "SELECT EXISTS (SELECT 1
         FROM commands m
         JOIN runs r ON r.task_id = CASE WHEN json_valid(m.args_json)
                                         THEN json_extract(m.args_json, '$.task') END
         JOIN runs me ON me.project_id = r.project_id
              AND COALESCE(me.branch, 'makiba/' || me.task_id)
                  <> COALESCE(r.branch, 'makiba/' || r.task_id)
         WHERE me.task_id = ?1 AND m.verb IN ('push', 'update') AND m.status = 'accepted'
           AND m.id < ?2)",
        rusqlite::params![task, newest],
        |r| r.get(0),
    )
}

/// Issue 2277: the project's list of folders whose tasks go one at a time, read at a base.
pub(crate) const FOLDERS_FILE: &str = ".github/serial-folders";

/// Issue 2330: the places of the list; it is their union.
pub const FOLDERS_FILES: [&str; 2] = [FOLDERS_FILE, ".makiba/serial-folders"];

/// The folders of a project whose tasks go one at a time.
pub enum Folders {
    /// The entries of the base's `FOLDERS_FILES`, each with the file that holds it; none where no
    /// place holds the file.
    Listed(Vec<(String, &'static str)>),
    /// The file of one place, named, is there but cannot be read (not a regular file, bytes git
    /// cannot give or that are not text, or a line that is neither a plain path or folder, a `#`
    /// line nor blank): every changed path counts as shared.
    Closed(&'static str),
}

impl Folders {
    /// The list at `base`, from each place of `FOLDERS_FILES`. A file the tree does not hold is
    /// no list; one place whose file cannot be read closes it.
    pub fn at(repo: &Path, base: &str) -> Folders {
        Folders::at_with(repo, base, &super::design_approval::Door::none())
    }

    /// `at` with the folders set at the door (Issue 2394) as a third place, named
    /// `door:serial-folders`.
    pub fn at_with(repo: &Path, base: &str, door: &super::design_approval::Door) -> Folders {
        let door = door.serial.as_deref().map(|t| {
            (
                super::design_approval::door_place(super::design_approval::DOOR_SERIAL),
                t,
            )
        });
        match super::design_approval::places_with(repo, base, &FOLDERS_FILES, door) {
            Ok(list) => Folders::Listed(list.unwrap_or_default()),
            Err(file) => Folders::Closed(file),
        }
    }

    /// Whether `path` (a file, or a design's folder ending in `/`) is of a folder whose tasks go
    /// one at a time.
    pub fn covers(&self, path: &str) -> bool {
        self.file_of(path).is_some()
    }

    /// The file that makes `path` one of these folders: the first place whose entry covers it,
    /// or the place that closed the list; `None` when `path` is not covered.
    pub fn file_of(&self, path: &str) -> Option<String> {
        match self {
            Folders::Closed(file) => Some(file.to_string()),
            Folders::Listed(list) => list
                .iter()
                .find(|(e, _)| super::design_approval::overlaps(e, path))
                .map(|(_, file)| file.to_string()),
        }
    }
}

/// The `Files:` list of the task's newest design review note, empty where there is none: the
/// record of what a task will change while its branch holds only a test.
pub(crate) fn design_files(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    let note: Option<String> = c
        .query_row(
            "SELECT json_extract(args_json, '$.note') FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_valid(args_json) AND json_valid(result_json)
               AND json_extract(result_json, '$.result.kind') = 'design'
             ORDER BY id DESC LIMIT 1",
            [crate::spec::worker_agent_id(task)],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(note.as_deref().and_then(files_of).unwrap_or_default())
}

/// Whether `head` is shared: its own changes against `base` touch a folder the project's
/// `FOLDERS_FILE` at `base` names, or they are only tests and the design's files (`design`) name
/// one.
pub(crate) fn shared_with(
    repo: &Path,
    base: &str,
    head: &str,
    design: &[String],
    door: &super::design_approval::Door,
) -> Result<bool, String> {
    let own = gate::own_paths(repo, base, head)
        .map_err(|e| format!("its changed files cannot be read ({})", e.0))?;
    let folders = Folders::at_with(repo, base, door);
    Ok(own.iter().any(|p| folders.covers(p))
        || (design.iter().any(|p| folders.covers(p)) && gate::test_only(repo, base, head)))
}

/// One branch of a project, as its records say.
#[derive(Default)]
struct Branch {
    /// The id of the record since which it has been shared with nothing releasing it.
    since: Option<i64>,
    /// Its newest `shared`.
    shared: bool,
    /// A run of it neither completed nor abandoned.
    open: Option<String>,
}

/// The task of the branch that holds back `task`'s shared push, or `None`.
pub(crate) fn holder(c: &Connection, task: &str) -> rusqlite::Result<Option<String>> {
    let mine: Option<(i64, String)> = c
        .query_row(
            "SELECT project_id, COALESCE(branch, 'makiba/' || task_id) FROM runs
             WHERE task_id = ?1",
            [task],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((project, mine)) = mine else {
        return Ok(None);
    };
    let mut branches: BTreeMap<String, Branch> = BTreeMap::new();
    let mut records = c.prepare(
        "SELECT COALESCE(r.branch, 'makiba/' || r.task_id), e.id, e.kind,
                CASE WHEN json_valid(e.payload_json)
                     THEN json_extract(e.payload_json, '$.shared') END
         FROM events e JOIN runs r ON r.id = e.run_id
         WHERE r.project_id = ?1
           AND e.kind IN ('branch_pushed', 'branch_updated', 'branch_found', 'pr_merged',
                          'pr_closed',
                          'pr_reopened', 'pr_opened', 'fix_pushed')
         ORDER BY e.id",
    )?;
    let mut rows = records.query([project])?;
    while let Some(row) = rows.next()? {
        let (name, id, kind): (String, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let said: Option<bool> = row.get(3)?;
        let b = branches.entry(name).or_default();
        match (kind.as_str(), said) {
            ("pr_merged", _) => (b.since, b.shared) = (None, false),
            ("pr_closed", _) => b.since = None,
            // Open again, as `belt::pr_closed_sql` reads a close undone.
            ("pr_reopened" | "pr_opened" | "fix_pushed", _) if b.shared => {
                b.since = b.since.or(Some(id));
            }
            ("branch_pushed" | "branch_updated" | "branch_found", Some(true)) => {
                (b.since, b.shared) = (b.since.or(Some(id)), true);
            }
            ("branch_pushed" | "branch_updated" | "branch_found", Some(false)) => {
                (b.since, b.shared) = (None, false);
            }
            _ => {}
        }
    }
    let mut open = c.prepare(
        "SELECT COALESCE(branch, 'makiba/' || task_id), task_id FROM runs
         WHERE project_id = ?1 AND status NOT IN ('completed', 'abandoned') ORDER BY id",
    )?;
    let mut rows = open.query([project])?;
    while let Some(row) = rows.next()? {
        if let Some(b) = branches.get_mut(&row.get::<_, String>(0)?) {
            b.open = Some(row.get(1)?);
        }
    }
    let own = branches.remove(&mine).and_then(|b| b.since);
    Ok(branches
        .into_values()
        .filter_map(|b| Some((b.since?, b.open?)))
        .filter(|(since, _)| own.is_none_or(|own| *since < own))
        .min()
        .map(|(_, task)| task))
}

/// The pull request `task`'s waiting push waits for: the holder's, or `None` where nothing of the
/// task waits, or the holder has no pull request recorded yet.
pub(crate) fn waits_for_pr(c: &Connection, task: &str) -> rusqlite::Result<Option<i64>> {
    let waits: bool = c.query_row(
        concat!(
            "SELECT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?1 AND ",
            push_waits_sql!("r.id", ""),
            ")"
        ),
        [task],
        |r| r.get(0),
    )?;
    if !waits {
        return Ok(None);
    }
    let Some(holder) = holder(c, task)? else {
        return Ok(None);
    };
    let open = super::push::open_pr(c, &holder)
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    Ok(open.map(|(_, pr)| pr))
}

/// `runs[].waiting` of a run whose push waits for `pr`.
pub(crate) fn waiting_field(pr: i64) -> Value {
    json!({"for": "landing", "pr": pr, "why": format!("waits for #{pr} to land")})
}
