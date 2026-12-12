//! Issue 2026: a test commit whose design lists files that another open run's design lists too.
//!
//! A declared test cannot change once its test commit is at origin. When another run of the same
//! project plans to change the same files and has not landed, its landing may change what the
//! test asserts, and the work is remade (Issue 1995). So makibad's own first push of a reported
//! test commit alone does not go while such a run stands (push.rs): it is handed to the secretary,
//! whose own push sends it.
//!
//! The files are each task's `Files:` list of its newest answered design review
//! (`serial::design_files`). Another run counts while it is neither completed nor abandoned, is on
//! another branch of the project, and no run of the project on that branch has a `pr_merged`.

use super::design_approval::overlaps;
use super::serial;
use rusqlite::Connection;

/// Another open, unlanded run whose design lists some of the same files.
#[derive(Clone, Debug)]
pub(crate) struct Other {
    pub task: String,
    /// The entries of this task's design that meet an entry of the other's.
    pub shared: Vec<String>,
    /// The other's open pull request, when one is recorded.
    pub pr: Option<i64>,
}

/// The other open, unlanded runs of `task`'s project whose design files meet `task`'s, in the
/// order of their runs; empty when `task`'s design lists nothing.
pub(crate) fn others(c: &Connection, task: &str) -> rusqlite::Result<Vec<Other>> {
    let mine = serial::design_files(c, task)?;
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    let mut st = c.prepare(
        "SELECT r.task_id FROM runs me JOIN runs r ON r.project_id = me.project_id
           AND COALESCE(r.branch, 'makiba/' || r.task_id)
               <> COALESCE(me.branch, 'makiba/' || me.task_id)
         WHERE me.task_id = ?1 AND r.status NOT IN ('completed', 'abandoned')
           AND NOT EXISTS (SELECT 1 FROM events e JOIN runs o ON o.id = e.run_id
                 WHERE e.kind = 'pr_merged' AND o.project_id = r.project_id
                   AND COALESCE(o.branch, 'makiba/' || o.task_id)
                       = COALESCE(r.branch, 'makiba/' || r.task_id))
         ORDER BY r.id",
    )?;
    let tasks: Vec<String> = st
        .query_map([task], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for other in tasks {
        let theirs = serial::design_files(c, &other)?;
        let mut shared: Vec<String> = mine
            .iter()
            .filter(|m| theirs.iter().any(|t| overlaps(m, t)))
            .cloned()
            .collect();
        shared.sort();
        shared.dedup();
        if shared.is_empty() {
            continue;
        }
        let pr = super::push::open_pr(c, &other)
            .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?
            .map(|(_, pr)| pr);
        out.push(Other {
            task: other,
            shared,
            pr,
        });
    }
    Ok(out)
}

/// Why makibad's own push of a test commit does not go, for the secretary's notice.
pub(crate) fn why(others: &[Other]) -> String {
    let clauses: Vec<String> = others
        .iter()
        .map(|o| {
            let pr = match o.pr {
                Some(pr) => format!("its pull request #{pr}"),
                None => "no pull request recorded".to_string(),
            };
            format!(
                "its design lists {} as the design of {} does ({pr}), and {} has not landed",
                o.shared.join(", "),
                o.task,
                o.task
            )
        })
        .collect();
    format!(
        "{}; a declared test cannot change once its test commit is pushed, so see first whether \
         that change alters what this test asserts",
        clauses.join("; ")
    )
}
