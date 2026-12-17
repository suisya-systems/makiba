//! Issue 1640: a worker's done report on a code run with nothing pushed yet, whose head is not the
//! branch's test commit alone, is pushed by makibad itself when the records let it go: the task's
//! newest passed diff review found no blocker and no major and carries to that exact head, no yes
//! of the person is awaited, a test is placed first wherever one could cover the change (judged
//! as under `acceptance`, whatever the project's mode), no hold of the task stands, and the head
//! changes nothing under skills/ or roles/ (tasks that edit those go one at a time, Issue 1845, an
//! order the secretary keeps). Every check of any push still runs. No hold is made.
//!
//! - A reviewed docs-only, test-only or refactor-only first head is pushed and its pull request
//!   opened and recorded, with no secretary push, no hold, and one notice that asks nothing.
//! - Where makibad cannot open the pull request, the push stands and the notice asks for it.
//! - Exactly the reported head goes, not a later commit of the worktree.
//! - Refused, and handed back with the existing notice: no review, a review with a major, a
//!   commit after the review, a code change with no test placed first (also under `human`), a
//!   refactor claim the review was not asked to check or that changes .github/, a hold of the
//!   task, a change under skills/.
//! - A head past its test commit with no failed CI there is refused by the check before CI, as
//!   any push; a lone test commit is pushed as Issue 1768 pushes it.
//! - The pull-request skill no longer asks for a hold before the push.
//!
//! The world is that of tests/auto_push_1768.rs: the project's clone has an origin URL naming the
//! repository, mapped to a local bare origin, and `gh` is a stand-in (`MAKIBA_GH`). `makibad`
//! runs in this process; a case waits on a record. No network and no socket.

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

const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
if [ "$1" = "api" ]; then
  post=
  path=
  for a in "$@"; do
    case "$a" in
      POST) post=1 ;;
      repos/*) path=${a#repos/o/} ;;
    esac
  done
  d="$FAKE_GH_DIR/${path%%/*}"
  if [ -n "$post" ]; then
    echo post >> "$d/posts"
    if [ -e "$d/on-post" ]; then sh "$d/on-post" >/dev/null 2>&1; fi
    if [ -e "$d/post-answer" ]; then cat "$d/post-answer"; exit 0; fi
    echo "the answer was lost" >&2; exit 1
  fi
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

const REFACTOR: &str =
    "Tidy the widget code\n\nRefactor-Only: the widget code is written otherwise";

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "share"] {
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
    let out = Command::new("git")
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
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`, with the keys of its worker and of the secretary, and the
/// project's merge approval mode set to `mode`.
struct Org {
    name: String,
    repo: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    answers: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

fn org(name: &str, mode: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[
            ("file.txt", "first\n"),
            ("src/lib.rs", "pub fn f() {}\n"),
            (".github/serial-folders", "skills/\nroles/\n"),
        ],
    );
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
    let issue = format!("{name}#7");
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": name, "key": "merge_approval_mode", "value": mode})),
        ..Default::default()
    })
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
    std::fs::write(answers.join("list"), "[]").unwrap();
    Org {
        name: name.into(),
        repo: format!("o/{name}"),
        branch,
        origin,
        state,
        worktree,
        answers,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        worker,
        daemon: None,
    }
}

impl Org {
    /// A commit of the worker's that writes `files`.
    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        commit_in(&self.worktree, msg, files)
    }

    /// A commit of the worker's that changes only a document.
    fn docs(&self, text: &str) -> String {
        self.commit("Say how widgets are named", &[("README.md", text)])
    }

    /// The branch's test commit: the declared test alone.
    fn test_commit(&self) -> String {
        self.commit(
            "Widgets name their owner (#7)\n\nAcceptance-Test: tests/widgets.rs",
            &[("tests/widgets.rs", "#[test]\nfn widgets() {}\n")],
        )
    }

    /// What the POST makes at the stand-in: pull request 1 at `head`, its pull ref at origin.
    fn opens_at(&self, head: &str) {
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": self.branch});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
        std::fs::write(
            self.answers.join("on-post"),
            format!(
                "git --git-dir '{}' update-ref refs/pull/1/head {head}\n",
                self.origin.display()
            ),
        )
        .unwrap();
        let answer = json!({"number": 1, "base": {"repo": {"full_name": self.repo}}});
        std::fs::write(self.answers.join("post-answer"), answer.to_string()).unwrap();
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

    /// A clean passed diff review of `head` that was asked to check a refactor-only claim.
    fn reviewed_refactor(&self, head: &str) {
        self.review(
            json!({"kind": "diff", "verdict": "passed", "head": head, "reader": "codex",
                   "round": 1, "allowed": 3, "refactor_claimed": true,
                   "findings": {"blocker": 0, "major": 0, "minor": 0}}),
        );
    }

    /// The secretary holds the task's merge, as the pull-request skill says.
    fn hold(&self) {
        let r = self.door.handle(
            Some(&self.secretary),
            "merge",
            json!({"action": "hold", "task": self.name,
                   "reason": "another change to the same rules lands first"}),
            None,
            true,
        );
        assert!(r.is_ok(), "hold: {r:?}");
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
    fn report_done(&self, text: &str) {
        let r = self.door.handle(
            Some(&self.worker),
            "report",
            json!({"state": "done", "task": self.name, "text": text,
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
    }

    /// The body of the worker's last done report, as the secretary reads it.
    fn report_body(&self) -> String {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'report_done' AND r.task_id = ?1 ORDER BY m.id DESC LIMIT 1",
                [&self.name],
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

    /// Wait for makibad's own push to end, and return its status.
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
                   AND m.run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.name], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn one_notice(&self) -> (String, bool) {
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        notices[0].clone()
    }

    /// The branch's head at origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.origin)
            .args(["rev-parse", "--verify", "-q"])
            .arg(format!("refs/heads/{}", self.branch))
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn posts(&self) -> usize {
        std::fs::read_to_string(self.answers.join("posts")).map_or(0, |t| t.lines().count())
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

    /// Wait for the attempt to open the pull request to end recorded.
    fn wait_recorded(&self) {
        wait("the pull request recorded", || {
            self.count(
                "SELECT count(*) FROM events WHERE kind = 'pr_open_ended'
                   AND json_extract(payload_json, '$.outcome') = 'recorded'",
            ) > 0
        });
    }

    fn assert_no_secretary_push_and_no_hold(&self) {
        assert_eq!(
            self.count("SELECT count(*) FROM commands WHERE verb = 'push' AND actor != 'makibad'"),
            0,
            "the secretary pushed"
        );
        assert_eq!(
            self.count("SELECT count(*) FROM events WHERE kind = 'merge_held'"),
            0,
            "makibad made a hold"
        );
    }

    /// `head` went to origin by makibad's own push, its pull request opened and recorded, and the
    /// secretary was told once, with a notice that asks nothing.
    fn assert_pushed_by_makibad(&self, head: &str) {
        assert_eq!(self.own_push_ended(), "done");
        self.wait_recorded();
        assert_eq!(self.at_origin().as_deref(), Some(head));
        assert_eq!(self.posts(), 1);
        assert_eq!(
            self.recorded(),
            vec![("pr_opened".to_string(), head.to_string())]
        );
        self.assert_no_secretary_push_and_no_hold();
        let (said, held) = self.one_notice();
        let start = format!(
            "makibad pushed the head {head} of {} on its done report (its diff review passed with \
             no blocker and no major) and opens and records its pull request itself; nothing is \
             asked of you.",
            self.name
        );
        assert!(said.starts_with(&start), "{said}");
        assert!(held, "the notice asks nothing, so it is held: {said}");
    }

    /// The reported `head` was handed back: nothing at origin, the reason kept and told with the
    /// existing words, and each of `words` in it.
    fn assert_handed_back(&self, head: &str, words: &[&str]) {
        assert_eq!(self.own_push_ended(), "rejected");
        assert_eq!(self.at_origin(), None, "nothing goes to origin");
        assert_eq!(self.posts(), 0);
        let why = self.own_pushes()[0].1.clone().expect("the reason is kept");
        for w in words {
            assert!(why.contains(w), "{w:?} is not in {why:?}");
        }
        let (said, held) = self.one_notice();
        assert!(
            said.starts_with(&format!(
                "makibad did not push the head {head} that {} reported done: ",
                self.name
            )),
            "{said}"
        );
        assert!(
            said.ends_with("Nothing was pushed; push it as before when it should go."),
            "{said}"
        );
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
fn a_reviewed_docs_only_first_head_is_pushed_with_no_secretary_push_and_no_hold() {
    let mut o = org("docs", "acceptance");
    let head = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&head, 0, 0);
    o.opens_at(&head);
    o.report_done(&format!("committed {head}; review passed."));
    let body = o.report_body();
    assert!(
        body.contains("its passed diff review carries to it"),
        "the report does not say makibad pushes a reviewed head: {body}"
    );
    o.start();
    o.assert_pushed_by_makibad(&head);
}

#[test]
fn a_reviewed_test_only_first_head_is_pushed() {
    let mut o = org("testsonly", "acceptance");
    let head = o.commit(
        "Cover the widget names",
        &[("tests/names.rs", "#[test]\nfn names() {}\n")],
    );
    o.reviewed(&head, 0, 0);
    o.opens_at(&head);
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_pushed_by_makibad(&head);
}

#[test]
fn a_reviewed_refactor_only_first_head_is_pushed_under_either_mode() {
    for mode in ["acceptance", "human"] {
        let mut o = org(&format!("refactor-{mode}"), mode);
        let head = o.commit(REFACTOR, &[("src/lib.rs", "pub fn f() {\n}\n")]);
        o.reviewed_refactor(&head);
        o.opens_at(&head);
        o.report_done(&format!("committed {head}."));
        o.start();
        o.assert_pushed_by_makibad(&head);
    }
}

#[test]
fn a_refactor_claim_the_review_did_not_check_or_that_changes_github_is_handed_back() {
    for mode in ["acceptance", "human"] {
        let mut o = org(&format!("unchecked-{mode}"), mode);
        let head = o.commit(REFACTOR, &[("src/lib.rs", "pub fn f() {\n}\n")]);
        o.reviewed(&head, 0, 0);
        o.report_done(&format!("committed {head}."));
        o.start();
        o.assert_handed_back(&head, &["declares no acceptance test", "src/lib.rs"]);

        let mut o = org(&format!("github-{mode}"), mode);
        let head = o.commit(
            REFACTOR,
            &[
                ("src/lib.rs", "pub fn f() {\n}\n"),
                (".github/workflows/x.yml", "on: push\n"),
            ],
        );
        o.reviewed_refactor(&head);
        o.report_done(&format!("committed {head}."));
        o.start();
        o.assert_handed_back(&head, &["declares no acceptance test", "src/lib.rs"]);
    }
}

#[test]
fn where_github_cannot_be_read_the_push_stands_and_the_notice_asks_for_the_pull_request() {
    let mut o = org("nolist", "acceptance");
    let head = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&head, 0, 0);
    std::fs::remove_file(o.answers.join("list")).unwrap();
    o.report_done(&format!("committed {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    assert_eq!(o.posts(), 0);
    o.assert_no_secretary_push_and_no_hold();
    let (said, held) = o.one_notice();
    assert!(
        said.starts_with(&format!(
            "The branch {} of {} is pushed to origin at {head}. Record it with pr",
            o.branch, o.name
        )),
        "{said}"
    );
    assert!(!held, "the notice asks for the pull request: {said}");
}

#[test]
fn exactly_the_reported_head_goes_not_a_later_commit_of_the_worktree() {
    let mut o = org("exact", "acceptance");
    let head = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&head, 0, 0);
    o.commit("Name widgets", &[("src/lib.rs", "pub fn named() {}\n")]);
    o.opens_at(&head);
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_pushed_by_makibad(&head);
}

#[test]
fn a_reviewed_code_change_with_no_test_placed_first_is_handed_back_under_human_too() {
    for mode in ["acceptance", "human"] {
        let mut o = org(&format!("code-{mode}"), mode);
        let head = o.commit("Name widgets", &[("src/lib.rs", "pub fn named() {}\n")]);
        o.reviewed(&head, 0, 0);
        o.report_done(&format!("committed {head}."));
        o.start();
        o.assert_handed_back(&head, &["declares no acceptance test", "src/lib.rs"]);
    }
}

#[test]
fn a_major_no_review_or_a_commit_after_the_review_is_handed_back() {
    let mut o = org("major", "acceptance");
    let head = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&head, 0, 1);
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_handed_back(&head, &["major 1"]);

    let mut o = org("unreviewed", "acceptance");
    let head = o.docs("Widgets are named by their owner.\n");
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_handed_back(&head, &["no passed diff review"]);

    let mut o = org("after", "acceptance");
    let read = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&read, 0, 0);
    let head = o.docs("Widgets are named by their owner, in full.\n");
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_handed_back(&head, &["not clean merges of the base"]);
}

#[test]
fn a_held_task_is_handed_back() {
    let mut o = org("held", "acceptance");
    o.hold();
    let head = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&head, 0, 0);
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_handed_back(&head, &["hold"]);
}

#[test]
fn a_change_under_skills_is_handed_back_for_the_order_of_issue_1845() {
    let mut o = org("skills", "acceptance");
    let head = o.commit(
        "Say how widgets are named in the skill",
        &[(
            "skills/widgets/SKILL.md",
            "Widgets are named by their owner.\n",
        )],
    );
    o.reviewed(&head, 0, 0);
    o.report_done(&format!("committed {head}."));
    o.start();
    o.assert_handed_back(&head, &["skills/widgets/SKILL.md", "1845"]);
}

#[test]
fn a_head_past_its_test_commit_with_no_failed_ci_there_is_refused_before_ci() {
    let mut o = org("pastci", "acceptance");
    o.test_commit();
    let head = o.commit("Name widgets", &[("src/lib.rs", "pub fn named() {}\n")]);
    o.reviewed(&head, 0, 0);
    o.report_done(&format!("committed {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "failed");
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    let (said, held) = o.one_notice();
    assert!(
        said.starts_with(&format!("The push of {} was not done: ", o.name)),
        "{said}"
    );
    assert!(said.contains("no failed CI run is recorded"), "{said}");
    assert!(!held, "a failed push asks the secretary to act: {said}");
}

#[test]
fn a_lone_test_commit_is_pushed_as_issue_1768_pushes_it() {
    let mut o = org("lone", "acceptance");
    let head = o.test_commit();
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    o.wait_recorded();
    assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
    let (said, held) = o.one_notice();
    assert!(
        said.starts_with(&format!(
            "makibad pushed the test commit {head} of {} on its done report (no push was asked)",
            o.name
        )),
        "{said}"
    );
    assert!(held, "{said}");
}

/// Issue 1902: a tree named after a test commit nobody reviewed gets it no push with no review.
#[test]
fn a_test_commit_named_before_a_tree_is_handed_back() {
    let mut o = org("tree", "acceptance");
    let head = o.test_commit();
    let tree = git(&o.worktree, &["rev-parse", "HEAD^{tree}"]);
    o.report_done(&format!(
        "test commit {head}. Its tree {tree} is the one measured."
    ));
    o.start();
    o.assert_handed_back(&head, &["no passed diff review"]);
}

/// The pull-request skill no longer asks the secretary to decide a hold from the report before
/// the push, and no longer describes makibad's push of a reviewed first head (Issue 2036: a step
/// makibad does is not written as "makibad does it").
#[test]
fn the_pull_request_skill_leaves_a_reviewed_first_head_to_makibad() {
    root();
    makiba::agents::place_skills().unwrap();
    let skills = makiba::agents::plugin_dir().join("skills");
    let read = |p: PathBuf| std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p:?}: {e}"));
    let flat = |t: String| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let pull_request = flat(read(skills.join("pull-request/SKILL.md")));
    for moved in [
        "hold the task before the push",
        "at the latest before you push it",
        "Before the first push of a code task, see that",
    ] {
        assert!(
            !pull_request.contains(moved),
            "the pull-request skill still says {moved:?}"
        );
    }
    assert!(
        !pull_request.contains("a first head whose passed diff review carries to it"),
        "the pull-request skill still describes makibad's push of a reviewed first head"
    );
}

/// Issue 1902: the head is named first and the base after it.
#[test]
fn a_reviewed_first_head_named_before_its_base_is_pushed() {
    let mut o = org("namesbase", "acceptance");
    let base = git(&o.worktree, &["rev-parse", "HEAD"]);
    let head = o.docs("Widgets are named by their owner.\n");
    o.reviewed(&head, 0, 0);
    o.opens_at(&head);
    o.report_done(&format!("Head {head}, on origin/main {base}."));
    o.start();
    o.assert_pushed_by_makibad(&head);
}
