//! Issue 2006, layer 2: makibad's side of the check after a worker's calls
//! (`crate::hooks::tracked_files`).
//!
//! - `TrackedFiles::pass` takes each stop the hook wrote (`stops/<stop id>.json` in the task's
//!   folder) in as the event `tracked_write_stopped` and one pending question of the run, the
//!   abandon question (`door::abandon_question`), answered only by the person
//!   (`door::tracked_write_refusal`). A stop whose file still stands and whose every entry was
//!   withdrawn is asked again, with no second event. The person's no lifts the stop: the hook's
//!   state goes first and the stop file last, then `tracked_write_answered` is recorded. A yes is
//!   recorded only: the stop stays until the secretary's abandon close.
//! - Issue 2453: it takes each undo record (`undone/<undo id>.json`: new files a Bash call made
//!   and only staged, which the hook took out of the index and the worktree without stopping the
//!   run) in as the event `tracked_write_undone` with a notice to the secretary, and removes the
//!   file only once they are committed. No pending entry is made.
//! - `push_refusal` is the push's check of the content leaving the run: while a stop stands, or
//!   its entry is open, nothing goes; else each regular-file blob of every commit the push would
//!   send (Issue 2132: reachable from the head and from no trusted commit: the base, the branch
//!   at origin, a head the ledger records for the task) must be in a trusted tree or let through
//!   by `certified`. The refusal names the first commit and path that hold each such blob.
//!   Issue 2185: `push_check` gives the same judgement with the refused list (path, blob id,
//!   size, first commit), which the push records; a blob the person let through for the task
//!   (`files_admitted`, `daemon::admit`; Issue 2187: `file_transferred`, `daemon::transfer`)
//!   passes as a file tool's would.
//! - `calls_ended` ends the calls in flight of a terminal makibad ended, at the run's next launch.
//! - `remove` ends the folder with the run's close.

use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::hooks::tracked_files as hook;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The stop's line (`pending.context_json` `stop_line`).
pub const LINE: &str = "tracked_write";

/// The folder of the task's check under the hooks folder (`<state>/git-hooks`).
pub const DIR: &str = "tracked-files";

/// How long the pass waits for a task's lock: a hook holding it is judged again next tick.
const PASS_WAIT: Duration = Duration::from_millis(500);

/// `<hooks>/tracked-files/<task>`.
pub fn dir(hooks: &Path, task: &str) -> PathBuf {
    hooks.join(DIR).join(task)
}

/// Whether `task` is a plain file name.
fn plain(task: &str) -> bool {
    !task.is_empty() && !task.starts_with('.') && !task.contains(['/', '\\', '\0'])
}

/// The task's folder removed with its close, under its lock.
pub fn remove(hooks: &Path, task: &str) -> std::result::Result<(), String> {
    if !plain(task) {
        return Err(format!("task id {task:?} is not a plain name"));
    }
    let d = dir(hooks, task);
    if !d.exists() {
        return Ok(());
    }
    // The terminals are ended: a hook still holding the lock is past its own budget.
    let _lock = hook::lock(&d, hook::LOCK_WAIT).ok();
    match std::fs::remove_dir_all(&d) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", d.display())),
        _ => Ok(()),
    }
}

/// Issue 2824: the calls the check of `task` holds as in flight now; none for a task with no check.
pub fn open_calls(hooks: &Path, task: &str) -> BTreeSet<(String, u64)> {
    if !plain(task) {
        return BTreeSet::new();
    }
    hook::open_calls(&dir(hooks, task))
}

/// Issue 2824: the launch ended the terminals of `task` that the calls `ended` ran in
/// (`hook::calls_ended`).
pub fn calls_ended(
    hooks: &Path,
    task: &str,
    ended: &BTreeSet<(String, u64)>,
) -> std::result::Result<(), String> {
    if ended.is_empty() {
        return Ok(());
    }
    let d = dir(hooks, task);
    let _lock = hook::lock(&d, PASS_WAIT)?;
    hook::calls_ended(&d, ended)
}

// --- The pass ---------------------------------------------------------------------------------

pub struct TrackedFiles {
    hooks: PathBuf,
}

impl TrackedFiles {
    /// The pass of the organization whose state folder is `state`.
    pub fn new(state: &Path) -> TrackedFiles {
        TrackedFiles {
            hooks: state.join("git-hooks"),
        }
    }

    pub fn pass(&self, w: &StateWriter) -> Result<()> {
        for f in std::fs::read_dir(self.hooks.join(DIR))
            .into_iter()
            .flatten()
            .flatten()
        {
            let task = f.file_name().to_string_lossy().into_owned();
            if !plain(&task) {
                continue;
            }
            let open: Option<i64> = w
                .conn()
                .query_row(
                    "SELECT id FROM runs WHERE task_id = ?1
                       AND status NOT IN ('completed', 'abandoned')",
                    [&task],
                    |r| r.get(0),
                )
                .optional()?;
            if open.is_none() {
                continue;
            }
            let d = f.path();
            let (stops, undone) = match hook::lock(&d, PASS_WAIT) {
                Ok(_lock) => (hook::stops(&d), hook::undone(&d)),
                Err(_) => continue,
            };
            for (id, read) in undone {
                if !plain(&id) {
                    continue;
                }
                let bytes = match read {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!(
                            "makibad: the undo record {id} of {task} cannot be read ({e}); it is kept"
                        );
                        continue;
                    }
                };
                let record = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                w.transaction(|w| record_undone(w, &task, &id, &record))?;
                let file = d.join(hook::UNDONE).join(format!("{id}.json"));
                if let Err(e) = std::fs::remove_file(&file)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("makibad: the undo record {id} of {task} cannot be removed: {e}");
                }
            }
            for (id, record) in stops {
                if record.is_none() {
                    eprintln!(
                        "makibad: the stop {id} of {task} cannot be read; it stands and is asked"
                    );
                }
                let record = record.unwrap_or_else(|| json!({}));
                w.transaction(|w| ask(w, &task, &id, &record))?;
            }
        }
        self.answers(w)
    }

    /// The answers of the person to a stop that have no `tracked_write_answered` yet: the entry,
    /// its task, the answer and the stop.
    fn unmarked_answers(w: &StateWriter) -> Result<Vec<(i64, String, String, String)>> {
        let rows = w
            .conn()
            .prepare(
                "SELECT p.id, r.task_id, p.answer, json_extract(p.context_json, '$.stop_id')
                   FROM pending p JOIN runs r ON r.id = p.run_id
                  WHERE json_extract(p.context_json, '$.stop_line') = ?1
                    AND p.status = 'answered' AND p.answered_by = ?2
                    AND json_extract(p.context_json, '$.stop_id') IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM events e
                         WHERE e.kind = 'tracked_write_answered'
                           AND json_extract(e.payload_json, '$.pending_id') = p.id)
                  ORDER BY p.id",
            )?
            .query_map(params![LINE, crate::spec::AGENT_PERSON], |r| r.try_into())?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// Acts on each of `unmarked_answers`, which are kept until the ledger changes (Issue 2562).
    fn answers(&self, w: &StateWriter) -> Result<()> {
        let rows = w.kept("tracked_files: answers", || Self::unmarked_answers(w))?;
        for (id, task, answer, stop) in rows {
            if !plain(&task) || !plain(&stop) {
                continue;
            }
            if answer == "no" {
                let d = dir(&self.hooks, &task);
                let Ok(_lock) = hook::lock(&d, PASS_WAIT) else {
                    continue;
                };
                if let Err(e) = lift(&d, &stop) {
                    eprintln!("makibad: the stop {stop} of {task} cannot be lifted: {e}");
                    continue;
                }
            }
            w.transaction(|w| {
                write_event(
                    w,
                    "tracked_write_answered",
                    "makibad",
                    Some(&task),
                    &json!({
                        "task_id": task, "pending_id": id, "stop_id": stop, "answer": answer,
                    }),
                )
                .map(|_| ())
            })?;
        }
        Ok(())
    }
}

/// The person's no: the hook's state removed while the stop file stands, the stop file last.
fn lift(d: &Path, stop: &str) -> std::result::Result<(), String> {
    let file = d.join(hook::STOPS).join(format!("{stop}.json"));
    if !file.exists() {
        // Cut off after its removal: only the event is left to record.
        return Ok(());
    }
    let gone = |r: std::io::Result<()>, what: &str| match r {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{what}: {e}")),
        _ => Ok(()),
    };
    gone(std::fs::remove_file(d.join(hook::STATE)), hook::STATE)?;
    // Issue 2824: the terminal goes on, and with it the calls in flight.
    hook::hold_over(d)?;
    for sub in [hook::BLOBS, hook::DONE] {
        gone(std::fs::remove_dir_all(d.join(sub)), sub)?;
    }
    gone(std::fs::remove_file(&file), "the stop file")
}

/// The stop `id` of `task`: its event and entry when it has no event; a new entry when every entry
/// of it was withdrawn.
fn ask(w: &StateWriter, task: &str, id: &str, record: &Value) -> Result<()> {
    let c = w.conn();
    let known: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'tracked_write_stopped'
                          AND json_extract(payload_json, '$.stop_id') = ?1)",
        [id],
        |r| r.get(0),
    )?;
    let standing: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending
                         WHERE json_extract(context_json, '$.stop_line') = ?1
                           AND json_extract(context_json, '$.stop_id') = ?2
                           AND status <> 'withdrawn')",
        params![LINE, id],
        |r| r.get(0),
    )?;
    if known && standing {
        return Ok(());
    }
    let text = |k: &str| record[k].as_str().unwrap_or_default().to_string();
    let list = |k: &str| -> Vec<String> {
        record[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let cause = match text("cause") {
        c if c.is_empty() => "a stop that cannot be read".to_string(),
        c => c,
    };
    let paths = list("paths");
    if !known {
        write_event(
            w,
            "tracked_write_stopped",
            "makibad",
            Some(task),
            &json!({
                "task_id": task, "stop_id": id, "cause": cause, "paths": paths,
            }),
        )?;
    }
    let shown = if paths.is_empty() {
        "no path named".to_string()
    } else {
        paths.join(", ")
    };
    let why = format!("a Bash call changed what git tracks past the worktree: {cause}; {shown}");
    let context = json!({
        "by": "makibad", "to": crate::spec::AGENT_PERSON, "stop_line": LINE, "stop_id": id,
        "owner": true, "why": why,
        "background": format!(
            "The check after each of {task}'s calls found that a call changed files git tracks in \
             a way it could not only undo ({cause}). What it could put back in the worktree it \
             put back; what is in the run's index or commits it cannot undo. Every call of the \
             worker but a blocked report is refused until this is answered. The calls: {}",
            list("calls").join("; ")
        ),
        "if_yes": "the secretary closes the run as abandoned with --abandon, --reason (this entry's why) and --pending (this entry): its commits stay in the project's repository, its uncommitted work is removed; the secretary then dispatches the task again",
        "if_no": "the run goes on from its state now; makibad lifts the stop; a commit holding the change is still not pushed",
    });
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, 'escalated')",
        params![
            task,
            super::door::abandon_question(task),
            context.to_string()
        ],
    )?;
    let entry = c.last_insert_rowid();
    let body = format!(
        "{task} is stopped by the check after its calls (a Bash call changed what git tracks past \
         the worktree: {cause}), pending entry {entry}: {}. Put it to the person with its link; \
         only the person answers it, and the answer comes back to you. A withdrawn entry is asked \
         again while the stop stands.",
        super::door::abandon_question(task)
    );
    super::door::notice(w, crate::spec::AGENT_SECRETARY, task, &body)?;
    Ok(())
}

/// Issue 2453: the undo `id` of `task` as the event `tracked_write_undone` and a notice to the
/// secretary, unless an event of that undo is there already.
fn record_undone(w: &StateWriter, task: &str, id: &str, record: &Value) -> Result<()> {
    let known: bool = w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'tracked_write_undone'
                          AND json_extract(payload_json, '$.undo_id') = ?1)",
        [id],
        |r| r.get(0),
    )?;
    if known {
        return Ok(());
    }
    let list = |k: &str| -> Vec<String> {
        record[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let paths = list("paths");
    write_event(
        w,
        "tracked_write_undone",
        "makibad",
        Some(task),
        &json!({
            "task_id": task, "undo_id": id, "paths": paths, "calls": list("calls"),
        }),
    )?;
    let shown = if paths.is_empty() {
        "no path named (the record cannot be read)".to_string()
    } else {
        paths.join(", ")
    };
    let body = format!(
        "{task}'s Bash call made and staged new files no file tool wrote: {shown}. The check after \
         the call took them out of the index and the worktree (no commit held them) and refused the \
         call; the run goes on. Nothing is asked of the person or of you."
    );
    super::door::notice(w, crate::spec::AGENT_SECRETARY, task, &body)?;
    Ok(())
}

// --- The push check ---------------------------------------------------------------------------

/// What the push check reads of the ledger when the job starts.
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    /// Every head the ledger records for the task (`branch_pushed`, `branch_updated`,
    /// `branch_found`).
    pub heads: Vec<String>,
    /// An entry of the task's stops is waiting for the person.
    pub open_entry: bool,
    /// Issue 2185: every blob id the person let through for the task (`files_admitted`); Issue
    /// 2187: and every blob of a file the person had handed over to it (`file_transferred`).
    pub approved: BTreeSet<String>,
}

impl Ledger {
    pub fn read(c: &Connection, task: &str) -> rusqlite::Result<Ledger> {
        let heads = c
            .prepare(
                "SELECT DISTINCT h FROM (
                   SELECT json_extract(payload_json, '$.head') AS h FROM events
                    WHERE kind IN ('branch_pushed', 'branch_found')
                      AND json_extract(payload_json, '$.task_id') = ?1
                   UNION ALL SELECT json_extract(payload_json, '$.new') FROM events
                    WHERE kind = 'branch_updated' AND json_extract(payload_json, '$.task_id') = ?1
                   UNION ALL SELECT json_extract(payload_json, '$.old') FROM events
                    WHERE kind = 'branch_updated' AND json_extract(payload_json, '$.task_id') = ?1)
                 WHERE h IS NOT NULL ORDER BY h",
            )?
            .query_map([task], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let open_entry = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM pending p JOIN runs r ON r.id = p.run_id
                             WHERE r.task_id = ?1
                               AND json_extract(p.context_json, '$.stop_line') = ?2
                               AND p.status IN ('open', 'escalated', 'set_aside'))",
            params![task, LINE],
            |r| r.get(0),
        )?;
        let approved = c
            .prepare(
                "SELECT DISTINCT json_extract(f.value, '$.blob')
                   FROM events e, json_each(e.payload_json, '$.files') f
                  WHERE e.kind = 'files_admitted' AND json_valid(e.payload_json)
                    AND json_extract(e.payload_json, '$.task_id') = ?1
                 UNION
                 SELECT json_extract(payload_json, '$.blob') FROM events
                  WHERE kind = 'file_transferred' AND json_valid(payload_json)
                    AND json_extract(payload_json, '$.task_id') = ?1",
            )?
            .query_map([task], |r| r.get::<_, Option<String>>(0))?
            .collect::<rusqlite::Result<Vec<Option<String>>>>()?
            .into_iter()
            .flatten()
            .filter(|b| b.len() == 40 && b.bytes().all(|c| c.is_ascii_hexdigit()))
            .collect();
        Ok(Ledger {
            heads,
            open_entry,
            approved,
        })
    }
}

/// Issue 2185: one blob the push refused, at the first commit and path that hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub path: String,
    pub blob: String,
    pub size: u64,
    pub commit: String,
}

impl Refused {
    /// As `push_content_refused` and `files_admitted` keep it. Issue 2846: a symbolic link has
    /// `link` true too, so that the person is asked about a link and not about a file.
    fn json(&self, link: bool) -> Value {
        let mut v =
            json!({"path": self.path, "blob": self.blob, "size": self.size, "commit": self.commit});
        if link {
            v["link"] = json!(true);
        }
        v
    }
}

/// What the push check found (Issue 2185): nothing to refuse, a stop that holds the run, or
/// content no one wrote, read or approved, with its words and its list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Pass,
    Stopped(String),
    Content { why: String, files: Vec<Refused> },
}

/// git in the project's clone: its output, or why not.
fn git(repo: &Path, args: &[&str]) -> std::result::Result<Vec<u8>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", super::run_repo::HOOKS_OFF])
        .args(args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// (mode, blob, path) of every blob of `commit`'s tree.
fn blobs(repo: &Path, commit: &str) -> std::result::Result<Vec<(String, String, String)>, String> {
    let out = git(repo, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    Ok(out
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty())
        .filter_map(|rec| {
            let rec = String::from_utf8_lossy(rec);
            let (meta, path) = rec.split_once('\t')?;
            let f: Vec<&str> = meta.split_whitespace().collect();
            match f.as_slice() {
                [mode, "blob", blob] => {
                    Some((mode.to_string(), blob.to_string(), path.to_string()))
                }
                _ => None,
            }
        })
        .collect())
}

/// git's mode of a symbolic link.
const LINK: &str = "120000";

/// Issue 2846: whether a commit `trees` reach held `blob` as a link: the base may have moved the
/// link on since the branch left it.
fn was_link(repo: &Path, trees: &[String], blob: &str) -> std::result::Result<bool, String> {
    let find = format!("--find-object={blob}");
    let mut args = vec![
        "-c",
        "log.showRoot=true",
        "log",
        "--format=",
        "--raw",
        "--no-abbrev",
        "--no-color",
        "--no-renames",
        "-m",
        &find,
    ];
    args.extend(trees.iter().map(String::as_str));
    args.push("--");
    // `:<old mode> <new mode> <old id> <new id> <status>`, then the path.
    Ok(String::from_utf8_lossy(&git(repo, &args)?)
        .lines()
        .filter_map(|l| l.strip_prefix(':'))
        .any(|l| {
            let f: Vec<&str> = l.split_whitespace().take(4).collect();
            matches!(f.as_slice(), [om, nm, old, new]
                if (*om == LINK && *old == blob) || (*nm == LINK && *new == blob))
        }))
}

/// Whether `rev` names a commit in the clone.
fn commit(repo: &Path, rev: &str) -> bool {
    git(
        repo,
        &["rev-parse", "-q", "--verify", &format!("{rev}^{{commit}}")],
    )
    .is_ok()
}

/// The tree `git merge-tree --write-tree` writes for `a` and `b`, conflicts included (exit 1);
/// `None` for any other answer.
fn merge_tree(repo: &Path, a: &str, b: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", super::run_repo::HOOKS_OFF])
        .args(["merge-tree", "--write-tree", a, b])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return None;
    }
    let first = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    (first.len() == 40 && first.bytes().all(|c| c.is_ascii_hexdigit())).then_some(first)
}

/// Issue 2145 (B2): what is let through, `certs` over `trusted`, with the files git itself combined
/// in the merge commits of `commits`. A merge's allowance (each blob of it that git's own merge of
/// its two parents writes at that path and neither parent holds there) is granted only once every
/// new blob of both parents and of every merge base is let through without it: built from below,
/// so that no allowance can let through what it was made from.
fn with_merges(
    repo: &Path,
    certs: &[hook::Cert],
    trusted: BTreeSet<String>,
    commits: &str,
    new: &BTreeSet<String>,
) -> std::result::Result<BTreeSet<String>, String> {
    let regular = |c: &str| -> std::result::Result<BTreeMap<String, String>, String> {
        Ok(blobs(repo, c)?
            .into_iter()
            .filter(|(m, ..)| m == "100644" || m == "100755")
            .map(|(_, b, p)| (p, b))
            .collect())
    };
    // (inputs, allowance) of each two-parent commit git can merge again.
    let mut merges: Vec<(BTreeSet<String>, BTreeSet<String>)> = Vec::new();
    for c in commits.lines().filter(|c| !c.is_empty()) {
        let parents = String::from_utf8_lossy(&git(repo, &["show", "-s", "--format=%P", c])?)
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let [p1, p2] = parents.as_slice() else {
            continue;
        };
        let Some(written) = merge_tree(repo, p1, p2) else {
            continue;
        };
        let (t1, t2, w) = (regular(p1)?, regular(p2)?, regular(&written)?);
        let allowance: BTreeSet<String> = regular(c)?
            .into_iter()
            .filter(|(p, b)| w.get(p) == Some(b) && t1.get(p) != Some(b) && t2.get(p) != Some(b))
            .map(|(_, b)| b)
            .collect();
        if allowance.is_empty() {
            continue;
        }
        let mut inputs: BTreeSet<String> = t1.into_values().chain(t2.into_values()).collect();
        let bases = String::from_utf8_lossy(&git(repo, &["merge-base", "--all", p1, p2])?)
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>();
        for base in &bases {
            inputs.extend(regular(base)?.into_values());
        }
        merges.push((inputs, allowance));
    }
    let mut ok = hook::let_through(certs, &trusted);
    let mut granted = vec![false; merges.len()];
    loop {
        let mut more = false;
        for (i, (inputs, allowance)) in merges.iter().enumerate() {
            if !granted[i] && inputs.iter().all(|b| !new.contains(b) || ok.contains(b)) {
                granted[i] = true;
                more = true;
                ok.extend(allowance.iter().cloned());
            }
        }
        if !more {
            return Ok(ok);
        }
        ok = hook::let_through(certs, &ok);
    }
}

/// Why `head` may not leave the run of `task` (Issue 2006), or `None`: `push_check` in words.
pub fn push_refusal(
    hooks: &Path,
    repo: &Path,
    task: &str,
    branch: &str,
    base: &str,
    head: &str,
    ledger: &Ledger,
) -> std::result::Result<Option<String>, String> {
    Ok(
        match push_check(hooks, repo, task, branch, base, head, ledger)? {
            Check::Pass => None,
            Check::Stopped(why) | Check::Content { why, .. } => Some(why),
        },
    )
}

/// Whether `head` may leave the run of `task` (Issue 2006). `hooks` is `<state>/git-hooks`;
/// `repo` the project's clone, where `base` and `head` are; `branch` the run's branch. A task with
/// no folder is not checked (a launch before this check). Issue 2185: a blob the person let
/// through for the task (`ledger.approved`) passes as a file tool's would, and refused content
/// comes with its list. Issue 2846: a symbolic link passes only when a trusted commit held that
/// blob as a link, or the person let the blob through.
pub fn push_check(
    hooks: &Path,
    repo: &Path,
    task: &str,
    branch: &str,
    base: &str,
    head: &str,
    ledger: &Ledger,
) -> std::result::Result<Check, String> {
    Ok(push_judged(hooks, repo, task, branch, base, head, ledger)?.0)
}

/// `push_check`, with the refused files as the refusal's record keeps them (`Refused::json`), in
/// their order: each by the mode it was judged by.
pub fn push_judged(
    hooks: &Path,
    repo: &Path,
    task: &str,
    branch: &str,
    base: &str,
    head: &str,
    ledger: &Ledger,
) -> std::result::Result<(Check, Vec<Value>), String> {
    if !plain(task) {
        return Err(format!("task id {task:?} is not a plain name"));
    }
    let d = dir(hooks, task);
    if !d.is_dir() {
        return Ok((Check::Pass, Vec::new()));
    }
    let (stops, mut certs) = {
        let _lock = hook::lock(&d, hook::LOCK_WAIT).map_err(|e| {
            format!("the check of the content a worker's calls wrote cannot be read: {e}")
        })?;
        (hook::stops(&d), hook::certified(&d))
    };
    certs.extend(ledger.approved.iter().map(|b| hook::Cert {
        raw: b.clone(),
        clean: b.clone(),
        source: None,
    }));
    if !stops.is_empty() || ledger.open_entry {
        let why = format!(
            "the run is stopped by the check after its calls (a Bash call changed what git tracks \
             past the worktree): nothing is pushed until the person answers its pending entry{}",
            stops
                .first()
                .map(|(id, _)| format!(" (stop {id})"))
                .unwrap_or_default()
        );
        return Ok((Check::Stopped(why), Vec::new()));
    }
    let mut trusted = BTreeSet::new();
    let origin = format!("refs/remotes/origin/{branch}");
    let pushed = commit(repo, &origin);
    let mut trees = vec![base.to_string()];
    if pushed {
        trees.push(origin.clone());
    }
    trees.extend(ledger.heads.iter().filter(|h| commit(repo, h)).cloned());
    // Issue 2846: the blobs a trusted tree holds as links.
    let mut links = BTreeSet::new();
    for t in &trees {
        for (mode, b, _) in blobs(repo, t)? {
            if mode == LINK {
                links.insert(b.clone());
            }
            trusted.insert(b);
        }
    }
    // Issue 2145 (B1): an Edit's source is trusted when a trusted commit's history holds it, not
    // only its tree: the base may have moved the file on since the Edit.
    let sources: BTreeSet<&str> = certs
        .iter()
        .filter_map(|c| c.source.as_ref())
        .flat_map(|(r, cl)| [r.as_str(), cl.as_str()])
        .filter(|id| !trusted.contains(*id))
        .collect();
    if !sources.is_empty() {
        let mut args = vec!["rev-list", "--objects"];
        args.extend(trees.iter().map(String::as_str));
        let out = git(repo, &args)?;
        for l in String::from_utf8_lossy(&out).lines() {
            if let Some(id) = l.split(' ').next()
                && sources.contains(id)
            {
                trusted.insert(id.to_string());
            }
        }
    }
    // Issue 2132: every commit of the new history, oldest first, and the objects it brings that no
    // trusted commit reaches; an already pushed commit is not judged again.
    let walk = |how: &[&str]| -> std::result::Result<String, String> {
        let mut args = vec!["rev-list"];
        args.extend(how);
        args.extend([head, "--not"]);
        args.extend(trees.iter().map(String::as_str));
        Ok(String::from_utf8_lossy(&git(repo, &args)?).into_owned())
    };
    let commits = walk(&["--topo-order", "--reverse"])?;
    let new: BTreeSet<String> = walk(&["--objects"])?
        .lines()
        .filter_map(|l| l.split(' ').next())
        .map(str::to_string)
        .collect();
    let ok = with_merges(repo, &certs, trusted, &commits, &new)?;
    // Each refused blob once, as a file and as a link: the first commit and path that hold it.
    let mut seen = BTreeSet::new();
    let mut bad: Vec<Refused> = Vec::new();
    let mut bad_links: Vec<String> = Vec::new();
    let mut record: Vec<Value> = Vec::new();
    for c in commits.lines().filter(|c| !c.is_empty()) {
        for (mode, b, p) in blobs(repo, c)? {
            let refused = match mode.as_str() {
                "100644" | "100755" => {
                    new.contains(&b) && !ok.contains(&b) && seen.insert((false, b.clone()))
                }
                // Issue 2846: no file tool writes a link, so no certificate speaks for one, nor
                // does a regular file with the bytes of its target, which has the same id.
                LINK => {
                    !links.contains(&b)
                        && !ledger.approved.contains(&b)
                        && seen.insert((true, b.clone()))
                        && (new.contains(&b) || !was_link(repo, &trees, &b)?)
                }
                _ => false,
            };
            if refused {
                if mode == LINK {
                    bad_links.push(p.clone());
                }
                let size = String::from_utf8_lossy(&git(repo, &["cat-file", "-s", &b])?)
                    .trim()
                    .parse()
                    .map_err(|e| format!("the size of blob {b} cannot be read: {e}"))?;
                let file = Refused {
                    path: p,
                    blob: b,
                    size,
                    commit: c.to_string(),
                };
                record.push(file.json(mode == LINK));
                bad.push(file);
            }
        }
    }
    if bad.is_empty() {
        return Ok((Check::Pass, Vec::new()));
    }
    let more = if bad.len() > 20 {
        format!(" and {} more", bad.len() - 20)
    } else {
        String::new()
    };
    let named = bad
        .iter()
        .take(20)
        .map(|r| {
            format!(
                "{} in commit {}",
                r.path,
                &r.commit[..r.commit.len().min(12)]
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    // Issue 2920: on a branch never pushed the way back goes to the newest commit that the branch
    // and the base have in common. The base's newest commit may hold changes the index does not,
    // and a commit made on it would take them back out. The push lets through all that the base
    // reaches, so what is refused does not change. Where there is not exactly one such commit (the
    // base and the branch each merged a third branch), or git fails, a reset to any one commit can
    // lose a parent, and with it a change the base took back: none is named, and nothing rebuilt.
    let common = if pushed {
        None
    } else {
        git(repo, &["merge-base", "--all", head, base])
            .ok()
            .and_then(|out| {
                let ids = String::from_utf8_lossy(&out).into_owned();
                let mut ids = ids.lines().map(str::to_string);
                ids.next().filter(|_| ids.next().is_none())
            })
    };
    let leave_out = if pushed || common.is_some() {
        "leave it out of the rebuilt commits, or "
    } else {
        ""
    };
    let links_said = if bad_links.is_empty() {
        String::new()
    } else {
        let shown: Vec<&str> = bad_links.iter().take(20).map(String::as_str).collect();
        let rest = match bad_links.len() - shown.len() {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        format!(
            ". Symbolic links among them: {}{rest}; no trusted commit held them as links, and \
             writing the bytes with the Write tool does not clear a link: {leave_out}report blocked \
             for the person's yes",
            shown.join(", ")
        )
    };
    // The commit refused may be an earlier one than the worker's HEAD, whose index holds more: also
    // what a later merge of the base brought, which the reset would keep and its merge lose. The
    // reset keeps what was staged since the push began, too.
    let back = match &common {
        _ if pushed => Some(format!(
            "for example `git reset --soft` to the last pushed commit (origin/{branch})"
        )),
        Some(c) => Some(format!(
            "where HEAD is still {head} and `git status --short -uno` prints nothing (else report \
             blocked), for example `git reset --soft` to the newest commit these commits and the \
             base have in common ({c}){}",
            if c == base {
                ""
            } else {
                ", not to the base's newest"
            }
        )),
        None => None,
    };
    // Issue 2874: the way back makes plain commits of these. That loses the merge that let its
    // combined files through (`with_merges`), and the base as a parent. These are words only: where
    // git fails here, both are said, and the refusal keeps its files.
    let merges = || -> std::result::Result<(bool, bool), String> {
        let mut found = (false, false);
        for l in walk(&["--merges", "--parents"])?.lines() {
            found.0 = true;
            for parent in l.split_whitespace().skip(2) {
                let ahead = git(
                    repo,
                    &["rev-list", "--max-count=1", parent, "--not", base, "--"],
                )?;
                found.1 |= ahead.is_empty();
            }
        }
        Ok(found)
    };
    let (merged, base_merged) = merges().unwrap_or((true, true));
    let combined = if merged {
        ", and so each file git combined in a merge among these commits"
    } else {
        ""
    };
    // The second merge takes the base's version, with no conflict, of a file that these commits
    // left as it was at the reset's commit: by a resolution, or by a change after the first merge.
    // Issue 2920: a branch never pushed goes back to a commit of the base, which stays a parent.
    let again = if pushed && base_merged {
        format!(
            ", merge the base again after that commit, then read `git diff {head} HEAD`: make each \
             file it shows as it was in {head}, with the Write tool (or remove it), and commit, \
             until it shows only what you left out on purpose and what the base changed since"
        )
    } else {
        String::new()
    };
    let all = if bad.len() > 20 {
        ". `git diff --cached --name-only` after the reset lists every file to look at"
    } else {
        ""
    };
    let rebuild = match back {
        Some(back) => format!(
            "rebuild the unpushed commits so that none holds it: {back}, write each named file you \
             keep with the Write tool (or remove it){combined}, commit again{again}, and push \
             again{links_said}{all}"
        ),
        None => format!(
            "report blocked and rebuild nothing: makibad could not find one newest commit that \
             these commits and the base have in common, so it names none to go back to{links_said}"
        ),
    };
    let refused = Check::Content {
        why: format!(
            "the unpushed commits hold content no file tool wrote in this run and that was not in \
             the base or already pushed: {named}{more}; a later commit that removes or rewrites it \
             does not take it out of the pushed history. A file the secretary handed over with \
             transfer passes as it was copied, at any path; a copy changed since does not. A \
             binary or generated file the project keeps (an image, a build output) passes on \
             the person's yes to its bytes: report \
             blocked naming these files, and the secretary puts them to the person with admit. \
             Anything else: {rebuild}. The next time, take the base in with `git merge --no-edit \
             origin/<base>` alone in its call, not with a rebase or a cherry-pick, which the push \
             refuses where it combined a file; and write a conflicted file whole with the Write \
             tool, never with Edit"
        ),
        files: bad,
    };
    Ok((refused, record))
}
