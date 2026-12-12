//! Issue 1768: a worker's done report that names its test commit, on a run with nothing pushed
//! yet, is pushed by makibad itself, by the same path and checks as the secretary's `push` with
//! `head`, and its pull request is opened and recorded (Issue 1575); the secretary is told once.
//!
//! - The test commit is pushed alone and its pull request recorded with no call of the secretary,
//!   which has one notice that asks nothing (held).
//! - A design-first task with no yes is refused as today: nothing at origin, no POST, the command
//!   failed, and the secretary told why.
//! - A fix commit's report, after the test commit was pushed, is not pushed by this path.
//! - A first report whose head is not the branch's test commit pushes nothing: the push is handed
//!   back to the secretary.
//! - The worktree may be past the reported test commit: that commit alone goes; and a command
//!   left accepted after its head reached origin (makibad stopped between push and finish) ends
//!   done when makibad starts again, with the pull request recorded once.
//!
//! The world is that of tests/push_opens_pr.rs: the project's clone has an origin URL naming the
//! repository, mapped to a local bare origin, and `gh` is a stand-in (`MAKIBA_GH`). `makibad`
//! runs in this process; a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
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

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers"] {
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

fn commit_in(dir: &Path, msg: &str, file: &str, text: &str) -> String {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`, with the keys of its worker and of the secretary.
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
    commits: u32,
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
        commits: 0,
    }
}

impl Org {
    /// A commit of the worker's: a change that a test could cover.
    fn commit(&mut self, msg: &str) -> String {
        self.commits += 1;
        let file = format!("src/file{}.rs", self.commits);
        commit_in(&self.worktree, msg, &file, msg)
    }

    /// The branch's test commit: the declared test alone.
    fn test_commit(&mut self) -> String {
        commit_in(
            &self.worktree,
            "Widgets name their owner (#7)\n\nAcceptance-Test: tests/widgets.rs",
            "tests/widgets.rs",
            "#[test]\nfn widgets() {}\n",
        )
    }

    /// The task was dispatched design-first, and no design entry is answered yes.
    fn design_first(&self) {
        let w = self.write();
        w.append_event(&NewEvent {
            kind: "delegate_sent",
            actor: Some("secretary"),
            payload: Some(
                &json!({"task_id": self.name, "spawn_id": format!("{}-s1", self.name),
                                  "kind": "code", "design_first": true}),
            ),
            run_task_id: Some(&self.name),
            ..Default::default()
        })
        .unwrap();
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

    /// The secretary's push of `head` alone, as today; waits for the command's end.
    fn push_head(&self, head: &str) {
        let finished = "SELECT count(*) FROM commands WHERE verb = 'push' AND status != 'accepted'";
        let before = self.count(finished);
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.name, "head": head}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        wait("the secretary's push", || self.count(finished) > before);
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

    fn assert_pushed_by_makibad(&self, head: &str) {
        assert_eq!(self.at_origin().as_deref(), Some(head));
        assert_eq!(self.posts(), 1);
        assert_eq!(
            self.recorded(),
            vec![("pr_opened".to_string(), head.to_string())]
        );
        assert_eq!(
            self.count("SELECT count(*) FROM pr_watches WHERE pr = 1"),
            1,
            "the pull request is not watched"
        );
        assert_eq!(
            self.count("SELECT count(*) FROM commands WHERE verb = 'push' AND actor != 'makibad'"),
            0,
            "the secretary pushed"
        );
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let (said, held) = &notices[0];
        let start = format!(
            "makibad pushed the test commit {head} of {} on its done report (no push was asked) \
             and opens and records its pull request itself; nothing is asked of you.",
            self.name
        );
        assert!(said.starts_with(&start), "{said}");
        assert!(*held, "the notice asks nothing, so it is held: {said}");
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
fn a_reported_test_commit_is_pushed_and_its_pull_request_recorded() {
    let mut o = org("reported");
    let head = o.test_commit();
    o.opens_at(&head);
    o.report_done(&format!(
        "test commit {head}: the declared test fails without the change."
    ));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    o.wait_recorded();
    o.assert_pushed_by_makibad(&head);
}

#[test]
fn a_design_first_test_commit_with_no_yes_is_refused_and_told() {
    let mut o = org("designfirst");
    o.design_first();
    let head = o.test_commit();
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "failed");
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    assert_eq!(o.posts(), 0);
    assert_eq!(o.recorded(), Vec::<(String, String)>::new());
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let (said, held) = &notices[0];
    assert!(
        said.starts_with(&format!("The push of {} was not done: ", o.name)),
        "{said}"
    );
    assert!(said.contains("design-first"), "{said}");
    assert!(!*held, "a refusal asks the secretary to act: {said}");
}

#[test]
fn a_fix_commit_report_is_not_pushed_by_this_path() {
    let mut o = org("fix");
    let test = o.test_commit();
    o.opens_at(&test);
    o.start();
    // The secretary pushes the test commit as today, and makibad records its pull request.
    o.push_head(&test);
    o.wait_recorded();
    let fix = o.commit("The fix");
    o.report_done(&format!("fix committed at {fix}."));
    // The report is written: a push of makibad's would be in the same transaction.
    assert_eq!(o.own_pushes(), Vec::<(String, Option<String>)>::new());
    assert_eq!(o.at_origin().as_deref(), Some(test.as_str()));
}

#[test]
fn a_first_report_that_is_no_test_commit_is_handed_back() {
    let mut o = org("notest");
    let head = o.commit("A change with no test");
    o.opens_at(&head);
    o.report_done(&format!("committed {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "rejected");
    assert!(o.own_pushes()[0].1.is_some(), "the reason is kept");
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    assert_eq!(o.posts(), 0);
    let notices = o.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let (said, held) = &notices[0];
    assert!(
        said.starts_with(&format!(
            "makibad did not push the head {head} that {} reported done: ",
            o.name
        )),
        "{said}"
    );
    assert!(
        said.ends_with("Nothing was pushed; push it as before when it should go."),
        "{said}"
    );
    assert!(!*held, "the push is handed back: {said}");
}

#[test]
fn the_test_commit_alone_goes_when_the_worktree_is_past_it() {
    let mut o = org("past");
    let head = o.test_commit();
    o.commit("The change, after the report");
    o.opens_at(&head);
    o.report_done(&format!("test commit {head}."));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    o.wait_recorded();
    o.assert_pushed_by_makibad(&head);
}

#[test]
fn a_command_left_accepted_after_its_push_ends_done_on_the_next_start() {
    let mut o = org("replayed");
    let head = o.test_commit();
    o.opens_at(&head);
    // makibad is not running: the report leaves the command accepted.
    o.report_done(&format!("test commit {head}."));
    assert_eq!(o.own_pushes(), vec![("accepted".to_string(), None)]);
    // Its head reached origin before makibad stopped, and the worker went on.
    git(
        &o.worktree,
        &[
            "push",
            "-q",
            &o.origin.to_string_lossy(),
            &format!("{head}:refs/heads/{}", o.branch),
        ],
    );
    o.commit("The change");
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    o.wait_recorded();
    o.assert_pushed_by_makibad(&head);
    assert_eq!(
        o.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'branch_pushed'
               AND json_extract(payload_json, '$.head') = '{head}'"
        )),
        1
    );
}

// Issue 1873: a done report that also names the base in full, after the test commit.

/// The head of the run's worktree: before the worker's first commit, the base.
fn head_of(o: &Org) -> String {
    git(&o.worktree, &["rev-parse", "HEAD"])
}

/// The report's text: the test commit first, then the base in full.
fn naming_the_base(test: &str, base: &str) -> String {
    format!("test commit {test}: fails without the change. Started from {base}.")
}

/// Push `head` from the worktree to the run's branch at `remote`, as a push of makibad's that
/// reached it before makibad stopped.
fn push_to(o: &Org, remote: &Path, head: &str) {
    let to = format!("{head}:refs/heads/{}", o.branch);
    git(&o.worktree, &["push", "-q", &remote.to_string_lossy(), &to]);
}

/// A second bare repository that the project's clone pushes to, while it fetches from `o.origin`.
fn push_destination(o: &Org) -> PathBuf {
    let bare = root().join(format!("push-{}.git", o.name));
    git(root(), &["init", "-q", "--bare", &bare.to_string_lossy()]);
    git(
        &root().join("repos").join(&o.name),
        &[
            "config",
            &format!("url.{}.pushInsteadOf", bare.display()),
            &format!("https://github.com/{}", o.repo),
        ],
    );
    bare
}

/// The run's branch in the bare repository `remote`, if it is there.
fn branch_at(o: &Org, remote: &Path) -> Option<String> {
    let full = format!("refs/heads/{}", o.branch);
    let refs = git(
        root(),
        &["ls-remote", "--heads", &remote.to_string_lossy(), &full],
    );
    refs.split_whitespace().next().map(str::to_string)
}

/// makibad's own push of `o`'s report is handed back, and nothing reaches origin.
fn assert_handed_back(o: &mut Org) {
    o.start();
    assert_eq!(o.own_push_ended(), "rejected");
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    assert_eq!(o.posts(), 0);
}

#[test]
fn a_report_that_names_the_base_after_its_test_commit_pushes_the_test_commit() {
    let mut o = org("namesbase");
    let base = head_of(&o);
    let head = o.test_commit();
    o.opens_at(&head);
    o.report_done(&naming_the_base(&head, &base));
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    o.wait_recorded();
    o.assert_pushed_by_makibad(&head);
}

#[test]
fn a_report_that_names_the_base_ends_done_after_its_push_reached_the_push_destination() {
    let mut o = org("basereplay");
    let destination = push_destination(&o);
    let base = head_of(&o);
    let head = o.test_commit();
    o.report_done(&naming_the_base(&head, &base));
    push_to(&o, &destination, &head);
    o.commit("The change");
    o.start();
    assert_eq!(o.own_push_ended(), "done");
    assert_eq!(branch_at(&o, &destination), Some(head.clone()));
    assert_eq!(
        o.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'branch_pushed'
               AND json_extract(payload_json, '$.head') = '{head}'"
        )),
        1
    );
}

#[test]
fn a_test_commit_at_the_fetch_origin_alone_is_not_taken_for_a_push_that_ran() {
    let mut o = org("fetchonly");
    let destination = push_destination(&o);
    let base = head_of(&o);
    let head = o.test_commit();
    o.report_done(&naming_the_base(&head, &base));
    push_to(&o, &o.origin, &head);
    o.commit("The change");
    o.start();
    assert_eq!(o.own_push_ended(), "rejected");
    assert_eq!(branch_at(&o, &destination), None);
}

#[test]
fn a_commit_before_the_test_commit_does_not_go_on_a_report_that_names_the_base() {
    let mut o = org("beforetest");
    let base = head_of(&o);
    o.commit("A change before the test");
    let head = o.test_commit();
    o.report_done(&naming_the_base(&head, &base));
    assert_handed_back(&mut o);
}

#[test]
fn a_branch_past_its_test_commit_is_handed_back_on_a_report_that_names_the_base() {
    let mut o = org("pastbase");
    let base = head_of(&o);
    let head = o.test_commit();
    o.commit("The change");
    o.report_done(&naming_the_base(&head, &base));
    assert_handed_back(&mut o);
}

#[test]
fn a_named_head_that_is_not_on_the_base_does_not_stand_for_the_test_commit() {
    let mut o = org("otherhead");
    let head = o.test_commit();
    let other = o.commit("A commit the branch no longer holds");
    git(&o.worktree, &["reset", "-q", "--hard", &head]);
    o.report_done(&format!("test commit {head}, once at {other}."));
    assert_handed_back(&mut o);
}
