//! Issue 1453: the triage lists each head whose CI failed and then passed after a rerun.
//!
//! The ledger holds, per head, the results of CI (`ci_completed`) and the reruns (`ci_rerun`).
//! Each scan folds those of the last 7 days into `ci_passed_after_rerun` of its
//! `work_discovery_scanned`; a head not told yet sends the triage notice, also with no candidate,
//! with a line that asks the secretary to file an Issue labelled `triage`.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_left_out_notice.rs`:
//! a close is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that
//! answers every `issue list` / `pr list` with no rows, fails while the file `fail` is in its
//! repository's folder, and refuses any other call, so no test reaches the network. Each test has
//! a project and a state folder of its own. A test waits for the scan that covers its close, and
//! does not count scans, so it does not depend on what else makes one due.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
# gh <issue|pr> list --repo github.com/<owner>/<name> [...]: no rows.
case "$1 $2" in "issue list"|"pr list") ;; *) echo "unexpected call: $1 $2" >&2; exit 2 ;; esac
case "$4" in github.com/*/*) ;; *) echo "unexpected repo: $4" >&2; exit 2 ;; esac
if [ -e "$FAKE_GH_DIR/${4##*/}/fail" ]; then echo "no answer" >&2; exit 1; fi
echo '[]'
"#;

const ASK: &str = "File an Issue for it with the skill makiba:issue, with --label triage.";

const LEDGER: &str =
    "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n";

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The shared folder: the `gh` stand-in and its folders, the goal ledgers, the repositories.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "goals/o", "repos"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path().join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", home.path().join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_DOOR", "none");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Daemon {
    fn start(dir: &Path) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (dir.to_path_buf(), Arc::clone(&stop));
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
            })
        };
        Daemon {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Waits until `ok` gives a value; the 60 s cap is only a hang watchdog.
fn wait<T>(what: &str, mut ok: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        if let Some(v) = ok() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// A head: 40 hex digits, all `c`.
fn head(c: char) -> String {
    c.to_string().repeat(40)
}

/// A project `name` whose repository is `o/<name>`, its state folder, and its `makibad`.
struct Org {
    name: &'static str,
    home: PathBuf,
    w: StateWriter,
    db: Connection,
    daemon: Option<Daemon>,
    dir: tempfile::TempDir,
}

impl Org {
    fn new(name: &'static str) -> Org {
        let home = init();
        std::fs::create_dir_all(home.join("answers").join(name)).unwrap();
        std::fs::write(home.join(format!("goals/o/{name}.md")), LEDGER).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let db = Connection::open(dir.path().join("state.db")).unwrap();
        db.busy_timeout(Duration::from_secs(30)).unwrap();
        Org {
            name,
            home,
            w,
            db,
            daemon: None,
            dir,
        }
    }

    fn repo(&self) -> String {
        format!("o/{}", self.name)
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap()
    }

    /// A result of CI, as the PR watch writes it: 9 checks, `fail` of them failed.
    fn ci(&self, repo: &str, pr: i64, head: &str, fail: i64, attempts: Value) -> i64 {
        let status = if fail > 0 { "failed" } else { "passed" };
        let mut p = json!({"repo": repo, "pr": pr, "head_oid": head, "status": status,
                           "fail_count": fail, "pending_count": 0, "total_checks": 9,
                           "probe_attempts": 1});
        if !attempts.is_null() {
            p["run_attempts"] = attempts;
        }
        self.event("ci_completed", p)
    }

    fn failed(&self, pr: i64, head: &str) -> i64 {
        self.ci(&self.repo(), pr, head, 1, json!({"77": 1}))
    }

    fn passed(&self, pr: i64, head: &str) -> i64 {
        self.ci(&self.repo(), pr, head, 0, Value::Null)
    }

    fn rerun(&self, repo: &str, pr: i64, head: &str) -> i64 {
        self.event(
            "ci_rerun",
            json!({"repo": repo, "pr": pr, "head_oid": head, "watch_id": 1,
                   "started_at": "2026-12-01T00:00:00.000Z"}),
        )
    }

    fn approved(&self, pr: i64, head: &str) {
        self.event(
            "acceptance_approved",
            json!({"repo": self.repo(), "pr": pr, "head": head, "method": "squash"}),
        );
    }

    /// Failed, rerun and passed at `head` of `pr`; the ids of the three events.
    fn wavered(&self, pr: i64, head: &str) -> [i64; 3] {
        [
            self.failed(pr, head),
            self.rerun(&self.repo(), pr, head),
            self.passed(pr, head),
        ]
    }

    /// Dates the events `ids` `days` days back.
    fn age(&self, ids: &[i64], days: i64) {
        for id in ids {
            self.db
                .execute(
                    "UPDATE events SET occurred_at =
                       strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2) WHERE id = ?1",
                    rusqlite::params![id, format!("-{days} days")],
                )
                .unwrap();
        }
    }

    fn at(&self, id: i64) -> String {
        self.db
            .query_row("SELECT occurred_at FROM events WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// Whether the project's repository can be found.
    fn found(&self, yes: bool) {
        let url = yes.then(|| format!("https://github.com/o/{}", self.name));
        self.db
            .execute(
                "UPDATE projects SET origin_url = ?1 WHERE slug = ?2",
                rusqlite::params![url, self.name],
            )
            .unwrap();
    }

    /// Whether `gh` fails for the project's repository.
    fn github_down(&self, yes: bool) {
        let f = self.home.join("answers").join(self.name).join("fail");
        if yes {
            std::fs::write(f, "").unwrap();
        } else {
            std::fs::remove_file(f).unwrap();
        }
    }

    /// The first scan recorded after the event `after` whose payload `ok` takes.
    fn scan_after(&self, what: &str, after: i64, ok: impl Fn(&Value) -> bool) -> Value {
        wait(what, || {
            let mut st = self
                .db
                .prepare(
                    "SELECT payload_json FROM events
                     WHERE kind = 'work_discovery_scanned' AND id > ?1 ORDER BY id",
                )
                .unwrap();
            let all: Vec<String> = st
                .query_map([after], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            all.iter()
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .find(|p| ok(p))
        })
    }

    /// Closes a run and gives the first scan that covers the close and did (not) fail, as
    /// `good` says. The scan started after the close, so it reads what was written before it;
    /// its notice is in its own transaction, so it is there or was not sent.
    fn scan(&mut self, good: bool) -> Value {
        if self.daemon.is_none() {
            self.daemon = Some(Daemon::start(self.dir.path()));
            wait("makibad to start", || {
                let n: i64 = self
                    .db
                    .query_row(
                        "SELECT COUNT(*) FROM events WHERE kind = 'dispatcher_started'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                (n > 0).then_some(())
            });
        }
        let close = self.event("run_closed", json!({"task_id": "t1"}));
        self.scan_after("the scan of the close", close, |p| {
            p["through_close_id"].as_i64() >= Some(close) && (p["status"] != "error") == good
        })
    }

    /// Every notice of makibad to the secretary of the triage, oldest first.
    fn notices(&self) -> Vec<String> {
        let mut st = self
            .db
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' AND body LIKE 'Triage%' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The lines of the notices on these heads, oldest first.
    fn lines(&self) -> Vec<String> {
        self.notices()
            .iter()
            .flat_map(|b| b.lines())
            .filter(|l| l.starts_with("CI failed, then passed after a rerun"))
            .map(str::to_string)
            .collect()
    }

    fn key(&self, pr: i64, head: &str) -> String {
        format!("ci_passed_after_rerun:o/{}#{pr}@{head}", self.name)
    }

    /// The line of `head` of `pr` when its one failed check was of run 77, attempt 1.
    fn line(&self, pr: i64, head: &str) -> String {
        format!(
            "CI failed, then passed after a rerun at the same head: o/{}#{pr} at {} (1 of 9 checks failed; run 77 attempt 1). {ASK}",
            self.name,
            &head[..7]
        )
    }
}

/// The list of a scan; a scan without the field has none.
fn list(p: &Value) -> Vec<Value> {
    p["ci_passed_after_rerun"]
        .as_array()
        .unwrap_or_else(|| panic!("no list ci_passed_after_rerun: {p}"))
        .clone()
}

/// The pull requests of the list, in its order.
fn prs(p: &Value) -> Vec<i64> {
    list(p).iter().map(|f| f["pr"].as_i64().unwrap()).collect()
}

fn diagnostics(p: &Value) -> Vec<String> {
    p["diagnostics"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect()
}

/// A head that failed twice and passed is listed once with the newest failed result as its
/// evidence, and it alone sends a notice. The repository's case does not split it, and a failed
/// result without `run_attempts` is listed without them.
#[test]
fn a_head_that_failed_then_passed_after_a_rerun_is_listed_and_told() {
    let mut o = Org::new("listed");
    let (a, b) = (head('a'), head('b'));
    o.ci(&o.repo(), 12, &a, 3, json!({"77": 1}));
    o.rerun("O/Listed", 12, &a);
    let failed = o.ci("O/Listed", 12, &a, 1, json!({"77": 2, "78": 1}));
    o.rerun(&o.repo(), 12, &a);
    let passed = o.passed(12, &a);
    let failed_b = o.ci(&o.repo(), 13, &b, 2, Value::Null);
    o.rerun(&o.repo(), 13, &b);
    let passed_b = o.passed(13, &b);

    let p = o.scan(true);
    assert_eq!(
        list(&p),
        vec![
            json!({"repo": "o/listed", "pr": 12, "head_oid": a, "fail_count": 1,
                   "total_checks": 9, "run_attempts": {"77": 2, "78": 1},
                   "failed_at": o.at(failed), "passed_at": o.at(passed)}),
            json!({"repo": "o/listed", "pr": 13, "head_oid": b, "fail_count": 2,
                   "total_checks": 9, "run_attempts": null,
                   "failed_at": o.at(failed_b), "passed_at": o.at(passed_b)}),
        ],
        "{p}"
    );
    assert_eq!(diagnostics(&p), vec![o.key(12, &a), o.key(13, &b)], "{p}");
    assert_eq!(p["candidate_refs"], json!(""), "{p}");
    assert_eq!(
        o.lines(),
        vec![
            format!(
                "CI failed, then passed after a rerun at the same head: o/listed#12 at aaaaaaa (1 of 9 checks failed; run 77 attempt 2, run 78 attempt 1). {ASK}"
            ),
            format!(
                "CI failed, then passed after a rerun at the same head: o/listed#13 at bbbbbbb (2 of 9 checks failed). {ASK}"
            ),
        ],
        "{:?}",
        o.notices()
    );
}

/// What is not such a head. Pull request 30 is one, so the list is read and not merely empty.
#[test]
fn other_heads_are_not_listed() {
    let mut o = Org::new("others");
    let (a, b) = (head('a'), head('b'));
    // No rerun between.
    o.failed(21, &a);
    o.passed(21, &a);
    // The rerun came before the failure.
    o.rerun(&o.repo(), 22, &a);
    o.failed(22, &a);
    o.passed(22, &a);
    // Failed and rerun at one head, passed at another.
    o.failed(23, &a);
    o.rerun(&o.repo(), 23, &a);
    o.passed(23, &b);
    // Rerun, and failed again.
    o.failed(24, &a);
    o.rerun(&o.repo(), 24, &a);
    o.failed(24, &a);
    // Passed only.
    o.passed(25, &a);
    // Older than 7 days; and passed within them, failed before them.
    o.age(&o.wavered(26, &a), 8);
    let [failed, rerun, _] = o.wavered(27, &a);
    o.age(&[failed, rerun], 8);
    // A repository of no active project.
    o.ci("o/elsewhere", 28, &a, 1, json!({"77": 1}));
    o.rerun("o/elsewhere", 28, &a);
    o.ci("o/elsewhere", 28, &a, 0, Value::Null);
    // The owner approved an acceptance check that fails by construction.
    o.failed(29, &a);
    o.approved(29, &a);
    o.rerun(&o.repo(), 29, &a);
    o.passed(29, &a);
    // The same, and the rerun failed once more before it passed: that failure is one.
    o.failed(30, &a);
    o.approved(30, &a);
    o.rerun(&o.repo(), 30, &a);
    o.failed(30, &a);
    o.rerun(&o.repo(), 30, &a);
    o.passed(30, &a);

    let p = o.scan(true);
    assert_eq!(prs(&p), vec![30], "{p}");
    assert_eq!(diagnostics(&p), vec![o.key(30, &a)], "{p}");
    assert_eq!(o.lines(), vec![o.line(30, &a)], "{:?}", o.notices());
}

/// A head is told once: not by the next scan, not beside a new head, not after a notice of a scan
/// that could not find its repository; and it leaves the list, its days past, without a notice.
#[test]
fn a_head_is_told_once() {
    let mut o = Org::new("once");
    let (a, b) = (head('a'), head('b'));
    // Another diagnostic, in every scan: a project with no repository.
    o.w.ensure_project("norepo", None, None).unwrap();
    let old = o.wavered(41, &a);
    let p = o.scan(true);
    assert_eq!(prs(&p), vec![41], "{p}");
    let mut told = vec![o.line(41, &a)];
    assert_eq!(o.lines(), told, "{:?}", o.notices());

    // The same list.
    let p = o.scan(true);
    assert_eq!(prs(&p), vec![41], "{p}");
    assert_eq!(o.notices().len(), 1, "{:?}", o.notices());

    // A new head beside it.
    o.wavered(42, &b);
    let p = o.scan(true);
    assert_eq!(prs(&p), vec![41, 42], "{p}");
    told.push(o.line(42, &b));
    assert_eq!(o.lines(), told, "{:?}", o.notices());

    // The repository is not found, which is told; and found again.
    o.found(false);
    let p = o.scan(true);
    assert_eq!(prs(&p), Vec::<i64>::new(), "{p}");
    assert_eq!(p["notified"], json!(true), "{p}");
    o.found(true);
    let p = o.scan(true);
    assert_eq!(prs(&p), vec![41, 42], "{p}");
    assert_eq!(o.lines(), told, "{:?}", o.notices());

    // A first head's days pass.
    let sent = o.notices().len();
    o.age(&old, 8);
    let p = o.scan(true);
    assert_eq!(prs(&p), vec![42], "{p}");
    assert_eq!(
        diagnostics(&p),
        vec![o.key(42, &b), "norepo:norepo".to_string()],
        "{p}"
    );
    assert_eq!(o.notices().len(), sent, "{:?}", o.notices());
}

/// The list is the ledger's: a scan that could not read GitHub records it and tells nothing, and
/// the next one that could tells it.
#[test]
fn a_failed_scan_records_the_list_and_the_next_one_tells_it() {
    let mut o = Org::new("down");
    let a = head('a');
    o.wavered(51, &a);
    o.github_down(true);
    let p = o.scan(false);
    assert_eq!(prs(&p), vec![51], "{p}");
    assert_eq!(p["notified"], json!(false), "{p}");
    assert_eq!(o.notices(), Vec::<String>::new());

    o.github_down(false);
    let p = o.scan(true);
    assert_eq!(prs(&p), vec![51], "{p}");
    assert_eq!(o.lines(), vec![o.line(51, &a)], "{:?}", o.notices());
}
