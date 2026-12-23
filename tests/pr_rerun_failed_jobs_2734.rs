//! Issue 2734: `pr` state `rerun` with `failed_jobs` true has makibad rerun the failed jobs of a
//! recorded pull request itself, since on a Mac the secretary's own `gh` cannot.
//!
//! - Each completed, failed run of the newest recorded head is rerun once, recorded before it is
//!   sent, and the head is watched again.
//! - Another head, an unrecorded pull request, another task's branch, a run still going, a passed
//!   or watched head: refused, and nothing is rerun.
//! - An outcome that is not known is said to be so, and makibad does not send again by itself.
//! - The verb and the acceptance approval's steps never both rerun one attempt.
//! - `failed_jobs` absent or false records as before; any other value but true is refused.
//!
//! The door is called in this process on the stand-in base; no makibad runs. `gh` is a stand-in
//! (`MAKIBA_GH`) that answers from the files of the repository's folder and logs each call. A call
//! of a kind waits while the file `hold.<kind>` is there, after it logged itself, so a test waits
//! on that mark and never on a time.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::approved_steps::ApprovedSteps;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const H: &str = "1111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222";
const FAILED: Option<&str> = Some("failure");

/// `view`: `pr view`; `runs`: the list of the head's runs; `post`: a rerun of a run's failed jobs,
/// which fails with the text of `fail.<run>` when that file is there; `comments`: the pull
/// request's comments. Each call is one line of `calls`: its kind, and the run of a rerun.
const STAND_IN: &str = r#"#!/bin/sh
ep=""; repo=""; id=""
for a in "$@"; do
  case "$a" in repos/*) ep=$a ;; o/*) repo=$a ;; esac
done
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  kind=view; name=${repo#o/}
else
  r=${ep#repos/o/}; name=${r%%/*}
  case "$ep" in
    */rerun-failed-jobs) kind=post; id=${ep%/rerun-failed-jobs}; id=${id##*/} ;;
    */actions/runs*) kind=runs ;;
    */comments) kind=comments ;;
    *) kind=unexpected ;;
  esac
fi
dir="$FAKE_GH_DIR/$name"
echo "$kind $id" >> "$dir/calls"
while [ -e "$dir/hold.$kind" ]; do sleep 0.02; done
case "$kind" in
  post) if [ -e "$dir/fail.$id" ]; then cat "$dir/fail.$id" >&2; exit 1; fi; exit 0 ;;
  view|runs|comments) cat "$dir/$kind" 2>/dev/null; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

/// The folders of the organization and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !ok() {
        assert!(Instant::now() < end, "hang: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Pull request 7 of `t1` (branch `feature`), recorded at `H`, whose CI failed there; `t2` is on
/// the branch `other`.
struct Case {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    repo: String,
    gh: PathBuf,
    door: Door,
    secretary: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let root = root();
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("https://github.com/o/{name}");
        let clone = root.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["remote", "add", "origin", &url]);
        let gh = root.join("answers").join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for (task, branch) in [("t1", "feature"), ("t2", "other")] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                branch: Some(branch),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let c = Case {
            _tmp: tmp,
            db,
            repo: format!("o/{name}"),
            gh,
            door,
            secretary,
        };
        prwatch::register(&c.w(), "pr_opened", "t1", &c.repo, 7, H).unwrap();
        c.decided("completed", "failed");
        c.branch("feature");
        c
    }

    fn w(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    /// The watch of the head ended as `row`, with the CI result `ci` (`-`: none).
    fn decided(&self, row: &str, ci: &str) {
        self.w()
            .conn()
            .execute(
                "UPDATE pr_watches SET status = ?1,
                   finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                [row],
            )
            .unwrap();
        if ci != "-" {
            self.event(
                "ci_completed",
                json!({"repo": self.repo, "pr": 7, "head_oid": H, "status": ci}),
            );
        }
    }

    fn event(&self, kind: &str, payload: Value) {
        self.event_of("t1", kind, payload);
    }

    fn event_of(&self, task: &str, kind: &str, payload: Value) {
        self.w()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
    }

    /// The person's acceptance approval of the head.
    fn approve(&self) {
        self.event(
            "acceptance_approved",
            json!({"repo": self.repo, "github_repo": self.repo, "pr": 7, "head": H,
                   "method": "squash", "pending_id": 41, "comment": "approved", "task_id": "t1"}),
        );
        self.put("comments", "\"approved\"\n");
    }

    fn put(&self, file: &str, text: &str) {
        std::fs::write(self.gh.join(file), text).unwrap();
    }

    fn remove(&self, file: &str) {
        std::fs::remove_file(self.gh.join(file)).unwrap();
    }

    /// Every call of `kind` waits until the answer is dropped, also by a failed assertion.
    fn hold(&self, kind: &str) -> Hold {
        let file = format!("hold.{kind}");
        self.put(&file, "");
        Hold(self.gh.join(file))
    }

    /// The pull request's head branch at GitHub.
    fn branch(&self, branch: &str) {
        let v = json!({"number": 7, "url": format!("https://github.com/{}/pull/7", self.repo),
                       "baseRefName": "main", "headRefOid": H, "headRefName": branch});
        self.put("view", &v.to_string());
    }

    /// The runs GitHub lists: (id, attempt, status, conclusion).
    fn runs(&self, runs: &[(i64, i64, &str, Option<&str>)]) {
        let rows: Vec<Value> = runs
            .iter()
            .map(|(id, at, status, end)| {
                json!({"id": id, "run_attempt": at, "status": status, "conclusion": end,
                       "event": "push", "head_sha": H})
            })
            .collect();
        self.rows(&rows);
    }

    fn rows(&self, rows: &[Value]) {
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        self.put("runs", &text);
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .collect()
    }

    /// The runs whose failed jobs were rerun, in order.
    fn posts(&self) -> Vec<i64> {
        self.calls()
            .iter()
            .filter_map(|c| c.strip_prefix("post ")?.parse().ok())
            .collect()
    }

    fn seen(&self, kind: &str) -> usize {
        let calls = self.calls();
        calls.iter().filter(|c| c.starts_with(kind)).count()
    }

    fn ask(&self, args: Value, idem: Option<&str>) -> Response {
        self.door
            .handle(Some(&self.secretary), "pr", args, idem, true)
    }

    fn args(&self) -> Value {
        json!({"state": "rerun", "repo": self.repo, "pr": 7, "head": H, "task": "t1",
               "failed_jobs": true})
    }

    fn rerun(&self) -> Response {
        self.ask(self.args(), None)
    }

    /// The request with `more` in place is refused as `kind`, and reruns nothing.
    fn refused(&self, kind: ErrorKind, more: Value) -> String {
        let mut args = self.args();
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        let before = (self.posts(), self.payloads("ci_rerun").len());
        let e = self.ask(args.clone(), None).expect_err(&args.to_string());
        assert_eq!(e.kind, kind, "{args}: {e:?}");
        let after = (self.posts(), self.payloads("ci_rerun").len());
        assert_eq!(after, before, "{args}: {e:?}");
        e.message
    }

    fn payloads(&self, kind: &str) -> Vec<Value> {
        let w = self.w();
        let mut st = w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        let rows: Vec<String> = st
            .query_map([kind], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.iter()
            .map(|p| serde_json::from_str(p).unwrap())
            .collect()
    }

    fn row(&self) -> String {
        self.w()
            .conn()
            .query_row(
                "SELECT status FROM pr_watches WHERE head_oid = ?1",
                [H],
                |r| r.get(0),
            )
            .unwrap()
    }
}

struct Hold(PathBuf);

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `run` of each entry of `v["runs"]` with its `field`.
fn of_runs(v: &Value, field: &str) -> Vec<(i64, Value)> {
    let rows = v["runs"].as_array().unwrap_or_else(|| panic!("{v}"));
    rows.iter()
        .map(|r| (r["run_id"].as_i64().unwrap(), r[field].clone()))
        .collect()
}

#[test]
fn each_failed_run_of_the_head_is_rerun_once_and_the_head_is_watched_again() {
    let c = Case::new("once");
    let run = |id: i64, event: &str, sha: &str, status: &str, end: Option<&str>| {
        json!({"id": id, "run_attempt": 1, "status": status, "conclusion": end,
               "event": event, "head_sha": sha})
    };
    c.rows(&[
        run(12, "pull_request", H, "completed", Some("timed_out")),
        run(11, "push", H, "completed", FAILED),
        run(13, "push", H, "completed", Some("success")),
        run(14, "workflow_dispatch", H, "in_progress", None),
        run(15, "push", H2, "completed", FAILED),
    ]);
    std::thread::scope(|s| {
        let hold = c.hold("post");
        let first = s.spawn(|| c.rerun());
        wait("the first rerun is sent", || {
            c.seen("post") == 1 || first.is_finished()
        });
        // Recorded before it is sent, and not answered yet.
        let asked = c.payloads("ci_rerun_asked");
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0]["head_oid"], json!(H));
        assert_eq!(
            of_runs(&asked[0], "run_attempt"),
            [(11, json!(1)), (12, json!(1))]
        );
        assert!(c.payloads("ci_rerun_answered").is_empty());
        // Requests meanwhile send nothing, and one refused does not let the next one in.
        for _ in 0..2 {
            let e = c.rerun().unwrap_err();
            assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        }
        assert_eq!(c.posts(), [11]);
        drop(hold);
        let v = first.join().unwrap().unwrap();
        assert_eq!(v["status"], json!("watching"), "{v}");
        assert_eq!(
            of_runs(&v, "outcome"),
            [(11, json!("called")), (12, json!("called"))]
        );
    });
    assert_eq!(c.posts(), [11, 12]);
    assert_eq!(c.row(), "watching");
    assert_eq!(c.payloads("ci_rerun").len(), 1);
    assert_eq!(c.payloads("ci_rerun_answered").len(), 1);
    // The head is watched now: its notice comes first.
    c.refused(ErrorKind::Conflict, json!({}));
    assert_eq!(c.posts(), [11, 12]);
}

#[test]
fn what_is_not_the_newest_recorded_head_of_the_task_is_refused_with_no_call() {
    let c = Case::new("ledger");
    c.runs(&[(11, 1, "completed", FAILED)]);
    c.refused(ErrorKind::NotFound, json!({"pr": 8}));
    c.refused(ErrorKind::NotFound, json!({"head": H2}));
    c.refused(ErrorKind::NotFound, json!({"task": "t9"}));
    // makibad pushed the head on the branch of t2 only.
    c.event_of("t2", "branch_pushed", json!({"branch": "other", "head": H}));
    c.refused(ErrorKind::Conflict, json!({}));
    c.event("branch_pushed", json!({"branch": "feature", "head": H}));
    // A newer head was recorded: the older one is refused.
    prwatch::register(&c.w(), "fix_pushed", "t1", &c.repo, 7, H2).unwrap();
    let said = c.refused(ErrorKind::Conflict, json!({}));
    assert!(said.contains(&H2[..12]), "{said}");
    assert_eq!(c.calls(), Vec::<String>::new());
}

#[test]
fn a_head_whose_ci_is_not_failed_and_ended_is_refused() {
    let c = Case::new("going");
    c.runs(&[(11, 1, "completed", FAILED), (12, 1, "in_progress", None)]);
    let said = c.refused(ErrorKind::Conflict, json!({}));
    assert!(said.contains("run 12"), "{said}");
    c.runs(&[(11, 1, "completed", Some("success"))]);
    c.refused(ErrorKind::Conflict, json!({}));
    assert!(c.payloads("ci_rerun_asked").is_empty());

    c.runs(&[(11, 1, "completed", FAILED)]);
    c.branch("other");
    c.refused(ErrorKind::Conflict, json!({}));
    c.branch("feature");
    let calls = c.calls().len();
    c.decided("watching", "-");
    c.refused(ErrorKind::Conflict, json!({}));
    c.decided("completed", "passed");
    c.refused(ErrorKind::Conflict, json!({}));
    assert_eq!(c.calls().len(), calls, "the ledger alone refuses these");

    // A repository of no active project of makiba is never acted on.
    let c = Case::new("foreign");
    c.runs(&[(11, 1, "completed", FAILED)]);
    c.w()
        .conn()
        .execute("UPDATE projects SET status = 'archived'", [])
        .unwrap();
    c.refused(ErrorKind::Conflict, json!({}));
}

#[test]
fn a_head_recorded_while_the_runs_are_read_stops_the_rerun() {
    let c = Case::new("moved");
    c.runs(&[(11, 1, "completed", FAILED)]);
    std::thread::scope(|s| {
        let hold = c.hold("runs");
        let asked = s.spawn(|| c.rerun());
        wait("the runs are read", || {
            c.seen("runs") == 1 || asked.is_finished()
        });
        assert_eq!(c.seen("runs"), 1, "refused before the runs were read");
        prwatch::register(&c.w(), "fix_pushed", "t1", &c.repo, 7, H2).unwrap();
        drop(hold);
        let e = asked.join().unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    });
    assert_eq!(c.posts(), Vec::<i64>::new());
    assert!(c.payloads("ci_rerun_asked").is_empty());
}

#[test]
fn an_unknown_outcome_is_said_and_never_sent_again_by_itself() {
    let c = Case::new("unknown");
    c.runs(&[(11, 1, "completed", FAILED), (12, 1, "completed", FAILED)]);
    c.put("fail.11", "gh: Bad gateway (HTTP 502)\n");
    let ask = || c.ask(c.args(), Some("a"));
    let e = ask().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    assert!(e.message.contains("it may have been rerun"), "{e:?}");
    let answered = c.payloads("ci_rerun_answered");
    assert_eq!(
        of_runs(&answered[0], "outcome"),
        [(11, json!("not_known")), (12, json!("not_sent"))]
    );
    // The attempt scout watches this head: the watch is not taken up on a guess.
    assert_eq!(c.row(), "completed");
    assert_eq!(ask().unwrap_err().message, e.message);
    assert_eq!(c.posts(), [11]);
    // GitHub had applied it: the run goes, and a new request is refused.
    c.runs(&[(11, 2, "queued", None), (12, 1, "completed", FAILED)]);
    c.refused(ErrorKind::Conflict, json!({}));
    // It had not: a new request is a new act.
    c.remove("fail.11");
    c.runs(&[(11, 1, "completed", FAILED)]);
    c.rerun().unwrap();
    assert_eq!(c.posts(), [11, 11]);

    // No failed result, so no scout: the head is watched again by the verb.
    let c = Case::new("unreadable");
    let gone = "DELETE FROM events WHERE kind = 'ci_completed'";
    c.w().conn().execute(gone, []).unwrap();
    c.decided("failed", "-");
    c.runs(&[(11, 1, "completed", FAILED)]);
    c.put("fail.11", "error connecting: context deadline exceeded\n");
    let e = c.rerun().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    assert_eq!(c.row(), "watching");
}

#[test]
fn what_github_refuses_is_told_in_its_words() {
    let c = Case::new("no");
    c.runs(&[(11, 1, "completed", FAILED)]);
    c.put("fail.11", "gh: This run is too old (HTTP 403)\n");
    let e = c.rerun().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("nothing was rerun"), "{e:?}");
    assert!(e.message.contains("too old"), "{e:?}");
    assert_eq!(c.row(), "completed");
    assert!(c.payloads("ci_rerun").is_empty());
}

#[test]
fn only_true_reruns_and_absent_or_false_records_as_before() {
    let c = Case::new("values");
    c.runs(&[(11, 1, "completed", FAILED)]);
    for v in [json!(null), json!("true"), json!(1)] {
        c.refused(ErrorKind::Usage, json!({"failed_jobs": v}));
    }
    for state in ["opened", "pushed"] {
        c.refused(ErrorKind::Usage, json!({"state": state}));
    }
    assert_eq!(c.calls(), Vec::<String>::new());
    for (n, more) in [json!({"failed_jobs": false}), json!({})]
        .iter()
        .enumerate()
    {
        c.decided("completed", "-");
        let mut args = c.args();
        args.as_object_mut().unwrap().remove("failed_jobs");
        if let Some(v) = more.get("failed_jobs") {
            args["failed_jobs"] = v.clone();
        }
        let v = c.ask(args, None).unwrap();
        assert_eq!(v["status"], json!("watching"), "{v}");
        assert_eq!(c.payloads("ci_rerun").len(), n + 1);
    }
    assert_eq!(c.posts(), Vec::<i64>::new());
    assert!(c.payloads("ci_rerun_asked").is_empty());
}

#[test]
fn the_verb_and_the_approvals_steps_never_rerun_one_attempt_twice() {
    // An open approval: its steps rerun the head, and the verb is refused all the while.
    let c = Case::new("approved");
    c.runs(&[(11, 1, "completed", FAILED)]);
    c.approve();
    let (w, mut steps) = (c.w(), ApprovedSteps::new().again(Duration::ZERO));
    let hold = c.hold("post");
    wait("the approval's rerun is sent", || {
        steps.pass(&w).unwrap();
        // Also between the read of the list and the rerun.
        let e = c.rerun().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        c.seen("post") == 1
    });
    c.refused(ErrorKind::Conflict, json!({}));
    drop(hold);
    steps.settle();
    assert_eq!(c.posts(), [11]);

    // An approval that arrives while the verb sends: its steps wait, then read a new list.
    let c = Case::new("arrives");
    c.runs(&[(11, 1, "completed", FAILED)]);
    let (w, mut steps) = (c.w(), ApprovedSteps::new().again(Duration::ZERO));
    std::thread::scope(|s| {
        let hold = c.hold("post");
        let asked = s.spawn(|| c.rerun());
        wait("the verb's rerun is sent", || {
            c.seen("post") == 1 || asked.is_finished()
        });
        c.approve();
        for _ in 0..6 {
            steps.pass(&w).unwrap();
            steps.settle();
        }
        assert_eq!(c.seen("comments"), 1, "{:?}", c.calls());
        assert_eq!(c.seen("runs"), 1, "only the verb's: {:?}", c.calls());
        c.runs(&[(11, 2, "in_progress", None)]);
        drop(hold);
        asked.join().unwrap().unwrap();
    });
    for _ in 0..6 {
        steps.pass(&w).unwrap();
        steps.settle();
    }
    assert!(c.seen("runs") > 1, "{:?}", c.calls());
    assert_eq!(c.posts(), [11]);
}

#[test]
fn the_skill_and_the_notice_name_the_verb() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap();
    let skill = read("skills/pull-request/SKILL.md");
    let section = skill
        .split("\n## ")
        .find(|s| s.starts_with("A rerun of failed jobs"))
        .unwrap();
    for word in ["mcp__makiba__pr", "`state` `rerun`", "`failed_jobs` true"] {
        assert!(section.contains(word), "the skill lacks {word}");
    }
    let notice = read("src/daemon/prwatch/result.rs");
    assert!(notice.contains("`failed_jobs` true"));
    for (text, name) in [(&skill, "the skill"), (&notice, "the notice")] {
        assert!(!text.contains("gh run rerun"), "{name} names gh run rerun");
    }
}
