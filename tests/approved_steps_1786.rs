//! Issue 1786 (slice 1): after the person's signed acceptance approval, makibad posts the
//! approval's comment and reruns the failed jobs of the head itself, and records the rerun as
//! `pr` state `rerun` does; the secretary's rules no longer tell it to.
//!
//! - The comment is posted once, exactly as `acceptance_approved` holds it, on the pull request of
//!   the repository as GitHub spells it; not when the pull request already has it (a larger
//!   comment that contains it does not count).
//! - Each failed workflow run of the head (any failed conclusion) is rerun once; the rerun is
//!   recorded through `prwatch::rerun`: a completed watch is taken up again (`ci_rerun`), a watch
//!   still active is left as it is. A run still going keeps the step open.
//! - A failed rerun call is tried again for that run only; a rerun asked before a restart and
//!   taken up by GitHub is not asked again.
//! - As today: a new head (of any task), or a merge attempt after the approval, stops the steps;
//!   so does a new head recorded while a read is held. A step that fails its tries is recorded
//!   `failed` and told to the secretary once; a post GitHub applied although its answer failed
//!   counts as posted.
//! - The approval notice and the pull-request skill no longer ask the secretary to post or rerun.
//! - The pass costs the same SQLite VM steps whatever the number of other events.
//!
//! The pass is driven through the library (`ApprovedSteps::pass`, `settle`) over a `state.db` the
//! test writes, with a stand-in `gh` made through tests/common/exe.rs; nothing reaches GitHub.

mod common;

use makiba::daemon::approved_steps::{self, ApprovedSteps};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

const H: &str = "1111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222";

/// The stand-in for `gh`. Its folder is named by the repository in the endpoint
/// (`repos/o/<name>/...`). Every call is logged in `calls`, one line each, the body left out. While
/// `hold` is there and `release` is not, a call waits. A POST to the comments writes its body to a
/// file `posted.<pid>` and fails when `fail_post` is there; a read of the comments prints
/// `comments` (one JSON string a line, as the jq filter gives them); a read of the runs prints
/// `runs`; a rerun of run <id> fails when `fail_rerun.<id>` is there.
const STAND_IN: &str = r#"#!/bin/sh
ep=""; post=""; body=""; prev=""; log=""
for a in "$@"; do
  case "$a" in repos/*) ep=$a ;; esac
  if [ "$prev" = "-f" ]; then body=$a; else log="$log $a"; fi
  if [ "$a" = "POST" ]; then post=1; fi
  prev=$a
done
r=${ep#repos/}; r=${r#*/}; name=${r%%/*}
dir="$FAKE_GH_DIR/$name"
echo "$log" >> "$dir/calls"
while [ -e "$dir/hold" ] && [ ! -e "$dir/release" ]; do sleep 0.05; done
case "$ep" in
  */issues/*/comments)
    if [ -n "$post" ]; then
      printf '%s' "${body#body=}" > "$dir/posted.$$"
      if [ -e "$dir/fail_post" ]; then echo "HTTP 502" >&2; exit 1; fi
      exit 0
    fi
    cat "$dir/comments" 2>/dev/null; exit 0 ;;
  */rerun-failed-jobs)
    id=${ep%/rerun-failed-jobs}; id=${id##*/}
    if [ -e "$dir/fail_rerun.$id" ]; then echo "HTTP 403" >&2; exit 1; fi
    exit 0 ;;
  */actions/runs*)
    cat "$dir/runs" 2>/dev/null; exit 0 ;;
esac
echo "unexpected call" >> "$dir/calls"; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// The comment the approval holds: the approval text, `---`, a signature.
fn comment_of(name: &str) -> String {
    format!(
        "makiba acceptance approval\nrepository: o/{name}\npull request: 7\nhead: {H}\n---\n-----BEGIN SSH SIGNATURE-----\nU1NIU0lH\n-----END SSH SIGNATURE-----\n"
    )
}

/// PR 7 of task `t1` at head `H`, with the person's approval of it (by `merge`). makiba names the
/// repository `o/<name>`; GitHub spells it `o/<Name>`, and the stand-in's folder is that one.
struct Case {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    repo: String,
    gh: PathBuf,
    comment: String,
    approval: i64,
}

impl Case {
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let mut up = name.to_string();
        up[..1].make_ascii_uppercase();
        let gh = home.join(&up);
        assert!(!gh.exists(), "the case name {name} is used twice");
        std::fs::create_dir_all(&gh).unwrap();
        let repo = format!("o/{name}");
        let w = StateWriter::open(&db).unwrap();
        for task in ["t1", "t2"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        prwatch::register(&w, "pr_opened", "t1", &repo, 7, H).unwrap();
        // CI failed at H: the watch ended.
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'failed'",
                [],
            )
            .unwrap();
        let comment = comment_of(name);
        let approval = w
            .append_event(&NewEvent {
                kind: "acceptance_approved",
                actor: Some("door"),
                payload: Some(&json!({
                    "repo": repo, "github_repo": format!("o/{up}"), "pr": 7, "head": H,
                    "method": "merge", "failures": "x", "set": ["changed tests/answer.rs"],
                    "warnings": [], "pending_id": 41, "comment": comment, "gate_event": 1,
                    "task_id": "t1"})),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
        Case {
            _tmp: tmp,
            db,
            repo,
            gh,
            comment,
            approval,
        }
    }

    fn w(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.gh.join(name), text).unwrap();
    }

    fn remove(&self, name: &str) {
        let p = self.gh.join(name);
        std::fs::remove_file(&p).unwrap();
        assert!(!p.exists());
    }

    /// The comments on the pull request, as the read's jq filter prints them.
    fn comments(&self, bodies: &[&str]) {
        let text: String = bodies
            .iter()
            .map(|b| format!("{}\n", serde_json::to_string(b).unwrap()))
            .collect();
        self.file("comments", &text);
    }

    /// The workflow runs of the head: `(id, attempt, status, conclusion)`.
    fn runs(&self, runs: &[(i64, i64, &str, Option<&str>)]) {
        let text: String = runs
            .iter()
            .map(|(id, at, st, c)| {
                format!(
                    "{}\n",
                    json!({"id": id, "run_attempt": at, "status": st, "conclusion": c})
                )
            })
            .collect();
        self.file("runs", &text);
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn count_calls(&self, needle: &str) -> usize {
        self.calls().iter().filter(|c| c.contains(needle)).count()
    }

    fn posted(&self) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(&self.gh)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("posted."))
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect();
        out.sort();
        out
    }

    /// The `acceptance_step` payloads of the approval, in order.
    fn steps(&self) -> Vec<Value> {
        let w = self.w();
        let mut q = w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = 'acceptance_step' ORDER BY id")
            .unwrap();
        let rows: Vec<String> = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.iter()
            .map(|p| serde_json::from_str::<Value>(p).unwrap())
            .filter(|p| p["approval"] == json!(self.approval))
            .collect()
    }

    fn step(&self, step: &str) -> Vec<Value> {
        self.steps()
            .into_iter()
            .filter(|p| p["step"] == json!(step))
            .collect()
    }

    fn count(&self, kind: &str) -> i64 {
        self.w()
            .conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn notices(&self) -> Vec<String> {
        let w = self.w();
        let mut q = w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE recipient = ?1 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        q.query_map([makiba::spec::AGENT_SECRETARY], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn event(&self, kind: &str, payload: Value) {
        self.w()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
    }

    fn seed_step(&self, payload: Value) {
        let mut p = payload;
        p["approval"] = json!(self.approval);
        p["repo"] = json!(self.repo);
        p["pr"] = json!(7);
        p["head"] = json!(H);
        self.event(approved_steps::KIND, p);
    }

    /// `n` passes, each followed by the end of the call it started.
    fn drive(&self, s: &mut ApprovedSteps, n: usize) {
        let w = self.w();
        for _ in 0..n {
            s.pass(&w).unwrap();
            s.settle();
        }
    }

    /// Passes until `done` holds (at most 40).
    fn drive_until(&self, s: &mut ApprovedSteps, done: impl Fn() -> bool) {
        let w = self.w();
        for _ in 0..40 {
            if done() {
                return;
            }
            s.pass(&w).unwrap();
            s.settle();
        }
        assert!(done(), "not reached; calls: {:?}", self.calls());
    }
}

fn steps() -> ApprovedSteps {
    init();
    ApprovedSteps::new().again(Duration::ZERO)
}

#[test]
fn the_comment_is_posted_once_exactly_on_the_pull_request_github_names() {
    let c = Case::new("post");
    c.comments(&["an earlier comment\nof two lines"]);
    c.runs(&[]);
    let mut s = steps();
    c.drive(&mut s, 12);
    assert_eq!(c.posted(), vec![c.comment.clone()]);
    assert_eq!(
        c.count_calls("repos/o/Post/issues/7/comments"),
        2,
        "{:?}",
        c.calls()
    );
    assert_eq!(c.step("comment").len(), 1);
    assert_eq!(c.step("comment")[0]["outcome"], json!("posted"));
    assert!(!c.calls().iter().any(|l| l.contains("unexpected call")));
    // Nothing more, however many passes.
    let before = c.calls().len();
    c.drive(&mut s, 5);
    assert_eq!(c.calls().len(), before);
    assert_eq!(c.posted().len(), 1);
}

#[test]
fn a_comment_already_on_the_pull_request_is_not_posted_again() {
    let c = Case::new("present");
    // GitHub keeps the body without its last newline.
    c.comments(&["first", c.comment.trim_end_matches('\n')]);
    c.runs(&[]);
    let mut s = steps();
    c.drive(&mut s, 12);
    assert!(c.posted().is_empty(), "{:?}", c.posted());
    assert_eq!(c.step("comment")[0]["outcome"], json!("present"));
}

#[test]
fn a_larger_comment_that_contains_it_does_not_count() {
    let c = Case::new("larger");
    let larger = format!("Quoted:\n{}\nend", c.comment);
    c.comments(&[&larger, "a\nb\nc"]);
    c.runs(&[]);
    let mut s = steps();
    c.drive(&mut s, 12);
    assert_eq!(c.posted(), vec![c.comment.clone()]);
}

#[test]
fn each_failed_run_is_rerun_once_and_the_rerun_is_recorded() {
    let c = Case::new("rerun");
    c.comments(&[]);
    c.runs(&[
        (11, 1, "completed", Some("failure")),
        (12, 1, "completed", Some("success")),
        (13, 1, "completed", Some("cancelled")),
        (14, 2, "completed", Some("timed_out")),
        (15, 1, "completed", Some("skipped")),
    ]);
    let mut s = steps();
    c.drive(&mut s, 30);
    for run in [11, 13, 14] {
        assert_eq!(
            c.count_calls(&format!(
                "--method POST repos/o/Rerun/actions/runs/{run}/rerun-failed-jobs"
            )),
            1,
            "run {run}: {:?}",
            c.calls()
        );
    }
    for run in [12, 15] {
        assert_eq!(c.count_calls(&format!("runs/{run}/rerun")), 0);
    }
    let done = c.step("rerun");
    assert_eq!(done.len(), 1, "{:?}", c.steps());
    assert_eq!(done[0]["watch"], json!("taken_up"));
    assert_eq!(done[0]["runs"], json!([11, 13, 14]));
    assert_eq!(c.count("ci_rerun"), 1);
    let status: String = c
        .w()
        .conn()
        .query_row("SELECT status FROM pr_watches", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "watching");
    // The comment came first.
    let first_rerun = c
        .calls()
        .iter()
        .position(|l| l.contains("rerun-failed-jobs"))
        .unwrap();
    let post = c
        .calls()
        .iter()
        .position(|l| l.contains("POST repos/o/Rerun/issues/7/comments"))
        .unwrap();
    assert!(post < first_rerun);
    let before = c.calls().len();
    c.drive(&mut s, 5);
    assert_eq!(c.calls().len(), before);
}

#[test]
fn a_watch_still_active_is_left_as_it_is() {
    let c = Case::new("watching");
    c.w()
        .conn()
        .execute(
            "UPDATE pr_watches SET status = 'watching', conclusion = NULL",
            [],
        )
        .unwrap();
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    let mut s = steps();
    c.drive(&mut s, 20);
    assert_eq!(c.count_calls("runs/11/rerun-failed-jobs"), 1);
    let done = c.step("rerun");
    assert_eq!(done.len(), 1, "{:?}", c.steps());
    assert_eq!(done[0]["watch"], json!("watching"));
    assert_eq!(c.count("ci_rerun"), 0);
}

#[test]
fn a_run_still_going_keeps_the_step_open_and_is_rerun_when_it_fails() {
    let c = Case::new("going");
    c.comments(&[]);
    c.runs(&[(21, 2, "in_progress", None)]);
    let mut s = steps();
    c.drive(&mut s, 12);
    assert!(c.step("rerun").is_empty(), "{:?}", c.steps());
    assert_eq!(c.count_calls("rerun-failed-jobs"), 0);
    // It ends failed, after the comment was posted.
    c.runs(&[(21, 2, "completed", Some("failure"))]);
    c.drive(&mut s, 12);
    assert_eq!(c.count_calls("runs/21/rerun-failed-jobs"), 1);
    assert_eq!(c.step("rerun").len(), 1);
}

#[test]
fn a_failed_rerun_call_is_tried_again_for_that_run_only() {
    let c = Case::new("partial");
    c.comments(&[]);
    c.runs(&[
        (11, 1, "completed", Some("failure")),
        (12, 1, "completed", Some("failure")),
    ]);
    c.file("fail_rerun.12", "");
    let mut s = steps();
    c.drive_until(&mut s, || c.count_calls("runs/12/rerun-failed-jobs") == 1);
    c.drive(&mut s, 1);
    c.remove("fail_rerun.12");
    c.drive(&mut s, 20);
    assert_eq!(
        c.count_calls("runs/11/rerun-failed-jobs"),
        1,
        "{:?}",
        c.calls()
    );
    assert_eq!(
        c.count_calls("runs/12/rerun-failed-jobs"),
        2,
        "{:?}",
        c.calls()
    );
    assert_eq!(c.step("rerun").len(), 1);
    assert!(c.step("rerun")[0]["outcome"].is_null());
}

#[test]
fn a_rerun_asked_before_a_restart_and_taken_up_is_not_asked_again() {
    let c = Case::new("restart");
    c.seed_step(json!({"step": "comment", "outcome": "posted"}));
    c.seed_step(json!({"step": "rerun_asked", "run": 11, "attempt": 1}));
    c.runs(&[(11, 2, "in_progress", None)]);
    let mut s = steps();
    c.drive(&mut s, 10);
    assert_eq!(c.count_calls("rerun-failed-jobs"), 0, "{:?}", c.calls());
    assert_eq!(c.count_calls("/comments"), 0);
    let done = c.step("rerun");
    assert_eq!(done.len(), 1, "{:?}", c.steps());
    assert_eq!(done[0]["runs"], json!([11]));
}

/// The steps of an approval that is no longer due: none, and its end recorded.
fn assert_withdrawn(c: &Case) {
    assert!(c.posted().is_empty(), "{:?}", c.posted());
    assert_eq!(c.count_calls("rerun-failed-jobs"), 0);
    let end = c.step("end");
    assert_eq!(end.len(), 1, "{:?}", c.steps());
    assert_eq!(end[0]["outcome"], json!("withdrawn"));
}

#[test]
fn a_new_head_of_the_same_task_stops_the_steps() {
    let c = Case::new("newhead");
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    prwatch::register(&c.w(), "fix_pushed", "t1", &c.repo, 7, H2).unwrap();
    let mut s = steps();
    c.drive(&mut s, 12);
    assert!(c.calls().is_empty(), "{:?}", c.calls());
    assert_withdrawn(&c);
}

#[test]
fn a_new_head_of_another_task_on_the_pull_request_stops_the_steps() {
    let c = Case::new("other");
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    prwatch::register(&c.w(), "fix_pushed", "t2", &c.repo, 7, H2).unwrap();
    let mut s = steps();
    c.drive(&mut s, 12);
    assert!(c.calls().is_empty(), "{:?}", c.calls());
    assert_withdrawn(&c);
}

#[test]
fn a_merge_attempt_after_the_approval_stops_the_steps() {
    let c = Case::new("attempt");
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    c.event(
        "merge_attempted",
        json!({"repo": c.repo, "pr": 7, "head": H, "method": "merge"}),
    );
    let mut s = steps();
    c.drive(&mut s, 12);
    assert!(c.calls().is_empty(), "{:?}", c.calls());
    assert_withdrawn(&c);
}

#[test]
fn a_new_head_recorded_while_the_read_is_held_posts_nothing() {
    let c = Case::new("held");
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    c.file("hold", "");
    let mut s = steps();
    let w = c.w();
    s.pass(&w).unwrap();
    assert_eq!(s.in_flight(), 1);
    prwatch::register(&w, "fix_pushed", "t1", &c.repo, 7, H2).unwrap();
    c.file("release", "");
    s.settle();
    c.drive(&mut s, 10);
    assert_eq!(c.count_calls("/comments"), 1, "{:?}", c.calls());
    assert_withdrawn(&c);
}

#[test]
fn a_post_that_fails_its_tries_is_recorded_and_told_once() {
    let c = Case::new("fails");
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    c.file("fail_post", "");
    let mut s = steps();
    c.drive(&mut s, 30);
    assert_eq!(c.posted().len(), 3, "{:?}", c.calls());
    let failed = c.step("comment");
    assert_eq!(failed.len(), 1, "{:?}", c.steps());
    assert_eq!(failed[0]["outcome"], json!("failed"));
    assert_eq!(c.count_calls("rerun-failed-jobs"), 0);
    let told: Vec<String> = c
        .notices()
        .into_iter()
        .filter(|n| n.contains("could not post the approval comment"))
        .collect();
    assert_eq!(told.len(), 1, "{:?}", c.notices());
    assert!(told[0].contains("pending entry 41"), "{}", told[0]);
    assert!(told[0].contains("Tell the person"), "{}", told[0]);
    let before = c.calls().len();
    c.drive(&mut s, 5);
    assert_eq!(c.calls().len(), before);
}

#[test]
fn a_post_applied_although_its_answer_failed_counts_as_posted() {
    let c = Case::new("applied");
    c.comments(&[]);
    c.runs(&[(11, 1, "completed", Some("failure"))]);
    c.file("fail_post", "");
    let mut s = steps();
    c.drive_until(&mut s, || c.posted().len() == 1);
    c.drive(&mut s, 1);
    // GitHub applied it.
    c.comments(&[c.comment.trim_end_matches('\n')]);
    c.drive(&mut s, 20);
    assert_eq!(c.posted().len(), 1, "{:?}", c.calls());
    assert_eq!(c.step("comment")[0]["outcome"], json!("posted"));
    assert_eq!(c.count_calls("runs/11/rerun-failed-jobs"), 1);
}

#[test]
fn a_failed_run_github_will_not_rerun_ends_failed_not_none_failed() {
    let c = Case::new("refused");
    c.comments(&[]);
    c.runs(&[(31, 1, "completed", Some("action_required"))]);
    c.file("fail_rerun.31", "");
    let mut s = steps();
    c.drive(&mut s, 40);
    let failed = c.step("rerun");
    assert_eq!(failed.len(), 1, "{:?}", c.steps());
    assert_eq!(failed[0]["outcome"], json!("failed"));
    assert!(
        c.notices()
            .iter()
            .any(|n| n.contains("could not rerun the failed jobs"))
    );
    assert_eq!(c.count("ci_rerun"), 0);
}

#[test]
fn the_secretary_is_no_longer_told_to_post_or_rerun() {
    let comment = comment_of("words");
    let notice = approved_steps::approval_notice(
        41,
        ("o/words", 7, H, "merge"),
        &["changed tests/answer.rs".to_string()],
        &comment,
    );
    assert!(notice.contains(&comment));
    assert!(notice.contains("rerun"));
    assert!(notice.contains("method merge"));
    assert!(!notice.contains("Post this comment"), "{notice}");
    let skill = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md"),
    )
    .unwrap();
    let start = skill.find("## An acceptance approval notice").unwrap();
    let rest = &skill[start + 3..];
    let section = &rest[..rest.find("\n## ").unwrap_or(rest.len())];
    for words in [
        "gh pr comment",
        "Post this comment",
        "rerun the failed acceptance job",
        "Rerun the failed acceptance job",
    ] {
        assert!(!section.contains(words), "{words:?} is still in: {section}");
    }
    assert!(section.contains("makibad"), "{section}");
}

/// The VM steps of one pass over a ledger with an open approval and `others` events of no run.
fn pass_steps(name: &str, others: usize) -> u64 {
    let c = Case::new(name);
    c.comments(&[]);
    c.runs(&[]);
    let mut w = c.w();
    w.conn().execute_batch("BEGIN").unwrap();
    for i in 0..others {
        w.conn()
            .execute(
                "INSERT INTO events (kind, actor, payload_json) VALUES ('tick_slow', 'makibad', ?1)",
                [json!({"n": i}).to_string()],
            )
            .unwrap();
    }
    w.conn().execute_batch("COMMIT").unwrap();
    let mut s = steps();
    let count = Arc::new(AtomicU64::new(0));
    let n = Arc::clone(&count);
    w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                n.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    s.pass(&w).unwrap();
    w.conn_mut()
        .progress_handler(1, None::<fn() -> bool>)
        .unwrap();
    s.settle();
    count.load(Ordering::Relaxed)
}

#[test]
fn a_pass_costs_the_same_whatever_the_other_events() {
    assert_eq!(
        pass_steps("costsmall", 100),
        pass_steps("costlarge", 10_000)
    );
}
