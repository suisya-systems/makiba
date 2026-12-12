//! Issue 1780: a worker's done report that names a head whose diff review passed with no Blocker
//! and no Major (the review record, not the worker's words) is pushed by makibad as a fix of the
//! run's open pull request and recorded, as Issue 1768 does for the first test commit; the
//! secretary is only told.
//!
//! - A reviewed fix head is pushed and recorded with no push of the secretary's, one held notice.
//! - A Blocker (the done report refused, or a passed round with one), a Major, no review record and
//!   a yes awaited (a design entry, a design-first task, a test-edit entry added before the push
//!   starts) are not pushed, and the secretary is told why; so is a push of the task under way.
//! - A clean merge of the moved base into the reviewed head is pushed, and so is one that only
//!   resolved its conflict (Issue 1849); a merge that holds more than its resolution, and a commit
//!   after the review, are not.
//! - The push is never forced: a branch that moved at origin keeps its head.
//! - The prompts no longer tell the secretary to push what the worker reports done.
//!
//! The world is that of tests/push_records_pr.rs: the project's clone has an origin URL naming the
//! repository, mapped to a local bare origin, and `gh` is a stand-in (`MAKIBA_GH`) that answers
//! `pr view` from a file and moves the pull ref when the `pr` check reads it. `makibad` runs in
//! this process; a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

/// `pr view <n> --repo o/<name> --json <fields>` prints `<answers>/<name>/view`; for the fields
/// the `pr` check asks it first runs `<answers>/<name>/on-check`, if there. Other calls fail.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ "$7" = "number,url,baseRefName,headRefOid,headRefName" ] && [ -e "$d/on-check" ]; then
    sh "$d/on-check" >/dev/null 2>&1
  fi
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "share", "others"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_out(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn commit_in(dir: &Path, msg: &str, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`), its worktree on
/// `makiba/<name>`, with the keys of its worker and of the secretary.
struct Org {
    name: String,
    repo: String,
    branch: String,
    origin: PathBuf,
    clone: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    answers: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    run: i64,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "first", "file.txt", "first\n");
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &worker_agent_id(name),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
    Org {
        name: name.into(),
        repo: format!("o/{name}"),
        branch,
        origin,
        clone,
        state,
        worktree,
        answers,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        worker,
        run,
        daemon: None,
    }
}

impl Org {
    /// A commit of the worker's to `file`.
    fn commit(&self, file: &str, text: &str) -> String {
        commit_in(&self.worktree, text.trim(), file, text)
    }

    /// The branch at `head` at origin, with pull request 1 there at it, recorded as opened.
    fn opened(&self, head: &str) {
        let origin = self.origin.to_string_lossy().into_owned();
        let to = format!("{head}:refs/heads/{}", self.branch);
        git(&self.worktree, &["push", "-q", &origin, &to]);
        git(&self.origin, &["update-ref", "refs/pull/1/head", head]);
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": self.branch});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
        let r = self.door.handle(
            Some(&self.secretary),
            "pr",
            json!({"state": "opened", "repo": self.repo, "pr": 1, "head": head, "task": self.name}),
            None,
            false,
        );
        assert!(r.is_ok(), "pr opened at {head}: {r:?}");
    }

    /// The `pr` check finds pull request 1 at `head`.
    fn pull_ref_moves_to(&self, head: &str) {
        std::fs::write(
            self.answers.join("on-check"),
            format!(
                "git --git-dir '{}' update-ref refs/pull/1/head {head}\n",
                self.origin.display()
            ),
        )
        .unwrap();
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    /// A diff review round of the worker's, as the review verb records it.
    fn review(&self, result: Value) {
        self.write()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    worker_agent_id(&self.name),
                    json!({"result": result}).to_string()
                ],
            )
            .unwrap();
    }

    /// A passed diff review of `head` with these findings.
    fn reviewed(&self, head: &str, blocker: i64, major: i64) {
        self.review(
            json!({"kind": "diff", "verdict": "passed", "head": head, "reader": "codex",
                           "round": 1, "allowed": 3,
                           "findings": {"blocker": blocker, "major": major, "minor": 1}}),
        );
    }

    /// A pending entry of the task, for the person, with this context.
    fn pending(&self, context: Value) -> i64 {
        let w = self.write();
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (?1, 'question', 'Approve it?', ?2, 'escalated')",
                rusqlite::params![self.run, context.to_string()],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    fn design_first(&self) {
        self.write()
            .append_event(&NewEvent {
                kind: "delegate_sent",
                actor: Some("secretary"),
                payload: Some(&json!({"task_id": self.name,
                                      "spawn_id": format!("{}-s1", self.name),
                                      "kind": "code", "design_first": true})),
                run_task_id: Some(&self.name),
                ..Default::default()
            })
            .unwrap();
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    fn stop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }

    /// The worker's done report.
    fn report(&self, text: &str) -> Result<Value, makiba::spec::DoorError> {
        self.door.handle(
            Some(&self.worker),
            "report",
            json!({"state": "done", "task": self.name, "text": text,
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        )
    }

    fn report_done(&self, text: &str) {
        let r = self.report(text);
        assert!(r.is_ok(), "report: {r:?}");
    }

    /// The body of the worker's last done report, as the secretary reads it.
    fn report_body(&self) -> String {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'report_done' AND run_id = ?1
                 ORDER BY id DESC LIMIT 1",
                [self.run],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
            .unwrap_or(0)
    }

    /// makibad's own push commands: (status, skipped).
    fn own_pushes(&self) -> Vec<(String, Option<String>)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT status, json_extract(result_json, '$.skipped') FROM commands
                 WHERE verb = 'push' AND actor = 'makibad' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Wait for makibad's one own push to end, and return its status.
    fn own_push_ended(&self) -> String {
        wait("makibad's own push", || {
            self.own_pushes().iter().any(|(s, _)| s != "accepted")
        });
        let pushes = self.own_pushes();
        assert_eq!(pushes.len(), 1, "{pushes:?}");
        pushes[0].0.clone()
    }

    /// makibad's notices to the secretary about this task: (body, held).
    fn notices(&self) -> Vec<(String, bool)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body, COALESCE(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
                   AND m.run_id = ?1
                 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([self.run], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The one notice to the secretary.
    fn one_notice(&self) -> (String, bool) {
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        notices[0].clone()
    }

    /// Every branch at origin with its head.
    fn origin_heads(&self) -> String {
        git(
            &self.origin,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
            ],
        )
    }

    /// The branch's head at origin.
    fn at_origin(&self) -> String {
        git(
            &self.origin,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}", self.branch),
            ],
        )
    }

    /// The heads recorded for the run's pull request, in order.
    fn recorded(&self) -> Vec<(String, String)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT kind, json_extract(payload_json, '$.head_oid') FROM events
                 WHERE kind IN ('pr_opened', 'fix_pushed') ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// No push of the secretary's was recorded.
    fn assert_no_secretary_push(&self) {
        assert_eq!(
            self.count("SELECT count(*) FROM commands WHERE verb = 'push' AND actor != 'makibad'"),
            0,
            "the secretary pushed"
        );
    }

    /// `head` went to origin as a fix of pull request 1 and was recorded, by makibad alone, and
    /// the secretary is told once, asking nothing.
    fn assert_pushed_by_makibad(&self, first: &str, head: &str) {
        assert_eq!(self.at_origin(), head);
        assert_eq!(
            self.recorded(),
            vec![
                ("pr_opened".to_string(), first.to_string()),
                ("fix_pushed".to_string(), head.to_string())
            ],
            "{:?}",
            self.notices()
        );
        assert_eq!(
            self.count(&format!(
                "SELECT count(*) FROM pr_watches WHERE pr = 1 AND head_oid = '{head}'"
            )),
            1,
            "the head is not watched"
        );
        self.assert_no_secretary_push();
        let (said, held) = self.one_notice();
        let start = format!(
            "makibad pushed the head {head} of {} on its done report (its diff review passed \
             with no blocker and no major) and recorded it on {}#1; nothing is asked of you.",
            self.name, self.repo
        );
        assert!(said.starts_with(&start), "{said}");
        assert!(held, "the notice asks nothing, so it is held: {said}");
    }

    /// Nothing of makibad's was made for the report, nothing moved at origin, and the report
    /// itself tells the secretary why, with `words`.
    fn assert_not_pushed_and_told(&self, head: &str, before: &str, words: &[&str]) {
        assert_eq!(self.own_pushes(), Vec::<(String, Option<String>)>::new());
        assert_eq!(self.origin_heads(), before);
        let body = self.report_body();
        let line = format!("[makiba] makibad does not push the head {head} this report names: ");
        assert!(body.contains(&line), "{body}");
        assert!(
            body.contains("Push it as before when it should go."),
            "{body}"
        );
        for w in words {
            assert!(body.contains(w), "{w:?} is not said: {body}");
        }
    }

    /// makibad's own push was made, ended `rejected`, moved nothing, and the secretary is told
    /// why, with `words`, in a notice that is not held.
    fn assert_rejected_and_told(&self, head: &str, before: &str, words: &[&str]) {
        assert_eq!(self.own_push_ended(), "rejected");
        assert!(self.own_pushes()[0].1.is_some(), "the reason is kept");
        assert_eq!(self.origin_heads(), before);
        let (said, held) = self.one_notice();
        assert!(
            said.starts_with(&format!(
                "makibad did not push the head {head} that {} reported done: ",
                self.name
            )),
            "{said}"
        );
        for w in words {
            assert!(said.contains(w), "{w:?} is not said: {said}");
        }
        assert!(!held, "the push is handed back: {said}");
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_reviewed_fix_head_is_pushed_and_recorded_with_no_secretary_push() {
    let mut o = org("fix");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let main_before = git(&o.origin, &["rev-parse", "refs/heads/main"]);
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    o.pull_ref_moves_to(&b);
    o.report_done(&format!("fix committed at {b}."));
    assert!(
        o.report_body()
            .contains("[makiba] makibad pushes the head this report names itself"),
        "{}",
        o.report_body()
    );
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    wait("the fix recorded", || o.recorded().len() == 2);
    o.assert_pushed_by_makibad(&a, &b);
    assert_eq!(
        git(&o.origin, &["rev-parse", "refs/heads/main"]),
        main_before,
        "only the run's own branch moves"
    );
}

#[test]
fn a_blocker_is_not_pushed() {
    // The last round found a blocker: the done report itself is refused, as today.
    let o = org("blocker");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 1, 0);
    assert!(o.report(&format!("fix committed at {b}.")).is_err());
    assert_eq!(o.own_pushes(), Vec::<(String, Option<String>)>::new());
    assert_eq!(o.origin_heads(), before);

    // The newest passed round found one, and a later round established nothing.
    let o = org("blockerlater");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 1, 0);
    o.review(
        json!({"kind": "diff", "verdict": "not-established", "head": b,
                    "reason": "no reader could start"}),
    );
    o.report_done(&format!("fix committed at {b}; the review passed."));
    o.assert_not_pushed_and_told(&b, &before, &["blocker 1"]);
}

#[test]
fn a_major_is_not_pushed() {
    let o = org("major");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 2);
    o.report_done(&format!("fix committed at {b}."));
    o.assert_not_pushed_and_told(&b, &before, &["major 2"]);
}

#[test]
fn a_head_with_no_review_record_is_not_pushed() {
    let o = org("noreview");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.report_done(&format!(
        "fix committed at {b}; diff review passed, blocker 0 major 0."
    ));
    o.assert_not_pushed_and_told(&b, &before, &["no passed diff review"]);
}

#[test]
fn a_head_with_a_yes_awaited_is_not_pushed() {
    // An escalated design entry of the task.
    let o = org("design");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    let id = o.pending(json!({"kind": "design"}));
    o.report_done(&format!("fix committed at {b}."));
    o.assert_not_pushed_and_told(&b, &before, &[&format!("pending entry {id}")]);

    // A design-first task with no design entry.
    let o = org("designfirst");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    o.design_first();
    o.report_done(&format!("fix committed at {b}."));
    o.assert_not_pushed_and_told(&b, &before, &["design-first"]);
}

#[test]
fn a_test_edit_asked_after_the_report_stops_the_push_when_it_starts() {
    let mut o = org("asklater");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    o.pull_ref_moves_to(&b);
    // makibad is not running: the report leaves its push accepted.
    o.report_done(&format!("fix committed at {b}."));
    assert_eq!(o.own_pushes(), vec![("accepted".to_string(), None)]);
    let id = o.pending(json!({"kind": "design", "edits_tests": ["tests/old.rs"]}));
    o.start();
    o.assert_rejected_and_told(&b, &before, &[&format!("pending entry {id}")]);
    assert_eq!(o.recorded().len(), 1);
}

#[test]
fn a_push_under_way_is_said_and_nothing_more_is_made() {
    let o = org("underway");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    // The secretary's push, left accepted: makibad is not running.
    let r = o.door.handle(
        Some(&o.secretary),
        "push",
        json!({"task": o.name}),
        None,
        true,
    );
    assert!(r.is_ok(), "push: {r:?}");
    o.report_done(&format!("fix committed at {b}."));
    o.assert_not_pushed_and_told(&b, &before, &["under way"]);
}

#[test]
fn a_clean_merge_of_the_base_into_the_reviewed_head_is_pushed() {
    let mut o = org("basemerge");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    // The base moves at origin, in a file the branch does not change.
    commit_in(&o.clone, "main moves", "other.txt", "main\n");
    git(&o.clone, &["push", "-q", "origin", "main"]);
    let origin = o.origin.to_string_lossy().into_owned();
    git(&o.worktree, &["fetch", "-q", &origin, "main"]);
    git(&o.worktree, &["merge", "-q", "--no-edit", "FETCH_HEAD"]);
    let c = git(&o.worktree, &["rev-parse", "HEAD"]);
    o.pull_ref_moves_to(&c);
    o.report_done(&format!("merged origin/main, nothing else: {c}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    wait("the fix recorded", || o.recorded().len() == 2);
    o.assert_pushed_by_makibad(&a, &c);
}

/// Issue 1849: a merge of the base that resolves its conflict and holds nothing else keeps the
/// review, so makibad pushes it as it pushes a clean merge.
#[test]
fn a_conflict_resolved_alone_is_pushed() {
    let mut o = org("resolved");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    // The base changes the same file.
    commit_in(&o.clone, "main moves", "file.txt", "main\n");
    git(&o.clone, &["push", "-q", "origin", "main"]);
    let origin = o.origin.to_string_lossy().into_owned();
    git(&o.worktree, &["fetch", "-q", &origin, "main"]);
    let out = git_out(&o.worktree, &["merge", "-q", "--no-edit", "FETCH_HEAD"]);
    assert!(!out.status.success(), "the merge conflicts");
    std::fs::write(o.worktree.join("file.txt"), "resolved\n").unwrap();
    git(&o.worktree, &["add", "file.txt"]);
    git(&o.worktree, &["commit", "-q", "--no-edit"]);
    let c = git(&o.worktree, &["rev-parse", "HEAD"]);
    o.pull_ref_moves_to(&c);
    o.report_done(&format!("merged origin/main and resolved: {c}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    wait("the fix recorded", || o.recorded().len() == 2);
    o.assert_pushed_by_makibad(&a, &c);
}

#[test]
fn a_conflict_resolved_with_new_content_is_not_pushed() {
    let mut o = org("conflict");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    // The base changes the same file.
    commit_in(&o.clone, "main moves", "file.txt", "main\n");
    git(&o.clone, &["push", "-q", "origin", "main"]);
    let before = o.origin_heads();
    let origin = o.origin.to_string_lossy().into_owned();
    git(&o.worktree, &["fetch", "-q", &origin, "main"]);
    let out = git_out(&o.worktree, &["merge", "-q", "--no-edit", "FETCH_HEAD"]);
    assert!(!out.status.success(), "the merge conflicts");
    std::fs::write(o.worktree.join("file.txt"), "resolved\n").unwrap();
    git(&o.worktree, &["add", "file.txt"]);
    // Issue 1849: beside the resolution, the merge adds a file of its own.
    std::fs::write(o.worktree.join("new.txt"), "new\n").unwrap();
    git(&o.worktree, &["add", "new.txt"]);
    git(&o.worktree, &["commit", "-q", "--no-edit"]);
    let c = git(&o.worktree, &["rev-parse", "HEAD"]);
    o.pull_ref_moves_to(&c);
    o.report_done(&format!("merged origin/main and resolved: {c}."));
    o.start();
    o.assert_rejected_and_told(&c, &before, &[&b]);
}

#[test]
fn a_commit_after_the_review_is_not_pushed() {
    let mut o = org("unread");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    let c = o.commit("file.txt", "three\n");
    o.pull_ref_moves_to(&c);
    o.report_done(&format!("one more fix at {c}."));
    o.start();
    o.assert_rejected_and_told(&c, &before, &[&b]);
}

#[test]
fn a_branch_moved_at_origin_is_never_forced() {
    let mut o = org("diverged");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    // Somebody else pushes x, made on a, to the branch at origin.
    let other = root().join("others").join(&o.name);
    let origin = o.origin.to_string_lossy().into_owned();
    git(
        root(),
        &[
            "clone",
            "-q",
            "-b",
            &o.branch,
            &origin,
            &other.to_string_lossy(),
        ],
    );
    let x = commit_in(&other, "someone else", "else.txt", "else\n");
    git(&other, &["push", "-q", "origin", &o.branch]);
    assert_eq!(o.at_origin(), x);
    o.pull_ref_moves_to(&b);
    o.report_done(&format!("fix committed at {b}."));
    o.start();
    assert_eq!(o.own_push_ended(), "failed");
    assert_eq!(o.at_origin(), x, "the push was forced");
    let (said, held) = o.one_notice();
    assert!(
        said.starts_with(&format!("The push of {} was not done: ", o.name)),
        "{said}"
    );
    assert!(said.contains("Nothing was forced."), "{said}");
    assert!(!held, "a failed push asks the secretary to act: {said}");
}

/// What the secretary and the worker read no longer tells them to push what a worker reports
/// done: makibad does that for a reviewed head and says so in the report.
#[test]
fn the_prompts_leave_a_reviewed_fix_head_to_makibad() {
    root();
    makiba::agents::place_skills().unwrap();
    makiba::agents::write_rules(makiba::agents::Role::Worker).unwrap();
    let skills = makiba::agents::plugin_dir().join("skills");
    let read = |p: PathBuf| std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p:?}: {e}"));
    let flat = |t: String| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let pull_request = flat(read(skills.join("pull-request/SKILL.md")));
    let update_branch = flat(read(skills.join("update-branch/SKILL.md")));
    let rules = flat(read(makiba::agents::rules_path(
        makiba::agents::Role::Worker,
    )));
    let moved = [
        "When it reports done again, push",
        "you push what it reports done",
        "When it reports done, push with mcp__makiba__push",
        "and then push with mcp__makiba__push",
        "The secretary pushes.",
    ];
    for (name, text) in [
        ("pull-request", &pull_request),
        ("update-branch", &update_branch),
        ("worker rules", &rules),
    ] {
        for m in moved {
            assert!(!text.contains(m), "{name} still says {m:?}");
        }
    }
    assert!(
        pull_request.contains("makibad pushes the head this report names itself"),
        "the pull-request skill does not name makibad's push of a reviewed head"
    );
    let notices = flat(include_str!("../src/daemon/push.rs").to_string());
    let sync = makiba::daemon::sync_request("b");
    for m in ["you push again", "and you push.", "reports done, call push"] {
        assert!(!notices.contains(m), "a notice of push.rs still says {m:?}");
        assert!(!sync.contains(m), "sync_request still says {m:?}");
    }
    assert!(
        sync.contains("When its report says makibad pushes the head itself, do not push it"),
        "{sync}"
    );
}

// Issue 1902: a done report that names other full ids after its head.

/// The head the run's newest report event records, the one `unpushed_head` reads.
fn recorded_report_head(o: &Org) -> String {
    o.conn()
        .unwrap()
        .query_row(
            "SELECT json_extract(payload_json, '$.head') FROM events
             WHERE kind = 'worker_reported' AND run_id = ?1 ORDER BY id DESC LIMIT 1",
            [o.run],
            |r| r.get(0),
        )
        .unwrap()
}

/// A pushed first commit and a reviewed fix on it, reported done in the words of `report`, given
/// the fix, the first commit and the base; the fix is pushed and recorded as the report's head.
fn assert_names_the_fix(name: &str, report: impl Fn(&str, &str, &str) -> String) {
    let mut o = org(name);
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    o.reviewed(&b, 0, 0);
    o.pull_ref_moves_to(&b);
    o.report_done(&report(&b, &a, &base));
    assert_eq!(recorded_report_head(&o), b);
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    wait("the fix recorded", || o.recorded().len() == 2);
    o.assert_pushed_by_makibad(&a, &b);
}

#[test]
fn a_head_named_before_its_test_commit_and_base_is_the_head() {
    assert_names_the_fix("headfirst", |head, test, base| {
        format!("Head {head} (test commit {test}, base {base}).")
    });
}

#[test]
fn a_head_named_before_the_base_branch_is_the_head() {
    assert_names_the_fix("donefirst", |head, test, base| {
        format!(
            "Done: {head} (test commit {test}, CI failed there as expected), on origin/main {base}."
        )
    });
}

#[test]
fn a_tree_named_after_the_head_is_not_the_head() {
    let tree = "d454b862d454b862d454b862d454b862d454b862";
    assert_names_the_fix("treeafter", |head, _, _| {
        format!("Head {head}. Its tree {tree} equals the one the review read.")
    });
}

#[test]
fn a_test_commit_named_before_the_base_with_the_change_not_committed_is_the_head() {
    let o = org("onbase");
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    std::fs::write(o.worktree.join("file.txt"), "not committed\n").unwrap();
    o.report_done(&format!(
        "test commit {b} (on {base}; the change is not committed)."
    ));
    assert_eq!(recorded_report_head(&o), b);
}

/// The line that hands a push back, and the event `unpushed_head` reads, name the same head.
#[test]
fn a_report_handed_back_names_its_head_and_not_the_base() {
    let o = org("handedbase");
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let before = o.origin_heads();
    let b = o.commit("file.txt", "two\n");
    o.report_done(&format!("Head {b}, on origin/main {base}."));
    o.assert_not_pushed_and_told(&b, &before, &["no passed diff review"]);
    assert_eq!(recorded_report_head(&o), b);
}

/// A commit that descends from the worktree's is named too: the last full id, as before.
#[test]
fn a_later_commit_named_after_the_worktrees_head_is_read_as_before() {
    let o = org("later");
    let a = o.commit("file.txt", "one\n");
    o.opened(&a);
    let b = o.commit("file.txt", "two\n");
    let c = o.commit("file.txt", "three\n");
    git(&o.worktree, &["reset", "-q", "--hard", &b]);
    o.report_done(&format!("Head {b}, once at {c}."));
    assert_eq!(recorded_report_head(&o), c);
}
