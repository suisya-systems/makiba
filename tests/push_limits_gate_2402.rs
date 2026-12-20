//! Issue 2402: under `repository_mode` `limits` nothing leaves under the person's name before the
//! person's gate. makibad sends no head of a run's branch, so it opens no pull request, until the
//! person said yes to that exact head.
//!
//! - Under `limits`, a head is not pushed and no pull request is opened: makibad records
//!   `push_gate_waits` and puts one entry (line `push_gate`) to the person, which names the head
//!   and what the local acceptance judgement found there. Since Issue 2479 the test commit alone
//!   is judged locally and never pushed, so the head asked about is the one after it. Only the person answers it, never
//!   typed. On the yes, `push_gate_passed` is recorded and that head goes, and the pull request
//!   is opened once.
//! - Under `adapt`, and with no mode chosen, the push goes as today, with no entry.
//! - A new head while an entry waits withdraws that entry and waits again under a new id; a yes to
//!   the withdrawn entry is refused.
//! - An update's merge the person said yes to is the one pushed, also for an update makibad
//!   judged for the queue whose worktree is behind the head it merges.
//! - A head the private-string scan refuses puts no entry to the person.
//! - While a push of the project is under way, its `repository_mode` does not change.
//!
//! The world is that of tests/push_acceptance_local_2001.rs: the project's clone has an origin URL
//! naming the repository, mapped to a local bare origin, `gh` is a stand-in (`MAKIBA_GH`), and the
//! acceptance check's boundary is a stand-in (`MAKIBA_ACCEPTANCE_BOUNDARY`) that runs the checker
//! as it is. `makibad` runs in this process; a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings;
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
const WAIT: Duration = Duration::from_secs(120);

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

/// The stand-in boundary: bubblewrap's arguments up to `--` are dropped and the rest is run as it
/// is, in the scratch clone.
const BOUNDARY: &str = r#"#!/bin/sh
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

/// The declared test of the branch: it passes once flag.txt says "fixed".
const TEST_FLAG: &str = "def test_flag():\n    with open(\"flag.txt\") as f:\n        \
                         assert f.read().strip() == \"fixed\"\n";

/// The stand-in e-mail the private-string scan knows.
const EMAIL: &str = "person@example.com";

/// The organization's folders and the stand-ins, made once per process.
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
        let boundary = root.join("boundary");
        common::exe::write(&boundary, BOUNDARY);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_ACCEPTANCE_BOUNDARY", &boundary);
            std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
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
/// worktree on `makiba/<name>`, with the keys of its worker, of the secretary and of the person.
/// The base holds flag.txt ("broken") and, when `check`, names an acceptance check.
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
    person: String,
    daemon: Option<Daemon>,
    commits: u32,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str, check: bool) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![("file.txt", "first\n"), ("flag.txt", "broken\n")];
    if check {
        files.push((".github/acceptance-check", "acceptance\n"));
    }
    commit_in(&clone, "first", &files);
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
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("list"), "[]").unwrap();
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
        person,
        daemon: None,
        commits: 0,
    }
}

impl Org {
    /// The person's own `config set repository_mode <mode>` for this project.
    fn repository_mode(&self, mode: &str) -> Result<Value, String> {
        let args = json!({"action": "set", "key": "repository_mode", "value": mode,
                          "project": self.name});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .map_err(|e| format!("{e:?}"))
    }

    /// A plain commit of the worker's.
    fn commit(&mut self, msg: &str) -> String {
        self.commits += 1;
        let file = format!("file{}.txt", self.commits);
        commit_in(&self.worktree, msg, &[(&file, msg)])
    }

    /// The branch's test commit, declaring tests/test_flag.py.
    fn test_commit(&self) -> String {
        commit_in(
            &self.worktree,
            "Flags are fixed (#7)\n\nAcceptance-Test: tests/test_flag.py",
            &[("tests/test_flag.py", TEST_FLAG)],
        )
    }

    /// A new commit of the base at origin.
    fn base_moves(&self, file: &str) -> String {
        let head = commit_in(&self.clone, "base moves", &[(file, file)]);
        git(&self.clone, &["push", "-q", "origin", "main"]);
        head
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

    fn posts(&self) -> usize {
        std::fs::read_to_string(self.answers.join("posts")).map_or(0, |t| t.lines().count())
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

    /// The secretary's `verb` (`push` or `update`); waits for its end and returns its status.
    fn secretary(&self, verb: &str, args: Value) -> String {
        let r = self
            .door
            .handle(Some(&self.secretary), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let sql = format!(
            "SELECT status FROM commands WHERE verb = '{verb}' AND actor != 'makibad'
             ORDER BY id DESC LIMIT 1"
        );
        wait(&format!("the secretary's {verb}"), || {
            self.text(&sql).is_some_and(|s| s != "accepted")
        });
        self.text(&sql).unwrap()
    }

    /// The person's answer to entry `id`.
    fn answer(&self, key: &str, id: i64, args: Value) -> Result<Value, String> {
        let mut args = args;
        args["id"] = json!(id);
        self.door
            .handle(Some(key), "answer", args, None, false)
            .map_err(|e| format!("{e:?}"))
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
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

    fn text(&self, sql: &str) -> Option<String> {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
    }

    /// The payloads of the events of `kind`, in order.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// The entries of line `push_gate`: (id, status, context), in order.
    fn gate_entries(&self) -> Vec<(i64, String, Value)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT id, status, context_json FROM pending
                 WHERE json_valid(context_json)
                   AND json_extract(context_json, '$.stop_line') = 'push_gate' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .map(|r| {
            let (id, status, context) = r.unwrap();
            (id, status, serde_json::from_str(&context).unwrap())
        })
        .collect()
    }

    /// The one open entry of line `push_gate`, which names `head`: its id and context.
    fn waits_for(&self, head: &str) -> (i64, Value) {
        let open: Vec<(i64, String, Value)> = self
            .gate_entries()
            .into_iter()
            .filter(|(_, s, _)| s == "escalated" || s == "open")
            .collect();
        assert_eq!(open.len(), 1, "one entry waits: {open:?}");
        let (id, _, context) = open.into_iter().next().unwrap();
        assert_eq!(
            context["push_gate"]["head"],
            json!(head),
            "the entry names the head: {context}"
        );
        assert_eq!(context["push_gate"]["branch"], json!(self.branch));
        (id, context)
    }

    /// The branch's head at origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let full = format!("refs/heads/{}", self.branch);
        let refs = git(
            root(),
            &[
                "ls-remote",
                "--heads",
                &self.origin.to_string_lossy(),
                &full,
            ],
        );
        refs.split_whitespace().next().map(str::to_string)
    }

    /// Wait until origin's branch is `head`.
    fn reaches(&self, head: &str) {
        wait(&format!("{head} at origin"), || {
            self.at_origin().as_deref() == Some(head)
        });
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether the checker can judge a Python test here (it asks pytest's own discovery).
fn pytest_here() -> bool {
    let here = Command::new("python3")
        .args(["-c", "import _pytest.config.findpaths"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        eprintln!("the local judgement is unjudged here: pytest is not installed");
    }
    here
}

#[test]
fn under_limits_nothing_leaves_before_the_persons_yes_to_that_head() {
    let mut o = org("limits", true);
    o.repository_mode("limits").unwrap();
    // Issue 2479: the test commit alone is judged locally and never pushed; the gate is asked at
    // the head that follows it.
    let test = o.test_commit();
    o.report_done(&format!(
        "test commit {test}: the test fails without the change."
    ));
    o.start();
    let own = "SELECT status FROM commands WHERE verb = 'push' AND actor = 'makibad'
               ORDER BY id LIMIT 1";
    wait("makibad's own push", || {
        o.text(own).is_some_and(|s| s != "accepted")
    });
    assert_eq!(o.text(own).as_deref(), Some("done"));
    let judged = o.events("test_commit_judged_locally");
    assert_eq!(judged.len(), 1, "{judged:?}");
    assert_eq!(judged[0]["test_commit"], json!(test));
    if judged[0]["outcome"] != json!("proved") {
        let id = judged[0]["pending"].as_i64().unwrap();
        o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    }
    assert_eq!(o.at_origin(), None, "the test commit does not go alone");
    assert!(o.events("push_gate_waits").is_empty());
    let head = commit_in(&o.worktree, "Fix the flag", &[("flag.txt", "fixed\n")]);
    o.opens_at(&head);
    assert_eq!(o.secretary("push", json!({"task": o.name})), "rejected");
    assert_eq!(o.at_origin(), None, "nothing goes to origin");
    assert_eq!(o.posts(), 0, "no pull request is opened");
    let waits = o.events("push_gate_waits");
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert_eq!(waits[0]["head"], json!(head));
    let (id, context) = o.waits_for(&head);
    // What the local judgement found at this head, no wider.
    let evidence = &context["push_gate"]["evidence"];
    if pytest_here() {
        assert_eq!(evidence["kind"], json!("judged"), "{evidence}");
        assert_eq!(evidence["side"], json!("head"), "{evidence}");
    } else {
        assert_eq!(evidence["kind"], json!("unjudged"), "{evidence}");
    }
    // Nobody but the person, and never typed.
    assert!(
        o.answer(&o.secretary, id, json!({"answer": "yes"}))
            .is_err()
    );
    assert!(
        o.answer(&o.person, id, json!({"answer": "yes", "typed": true}))
            .is_err()
    );
    assert!(o.events("push_gate_passed").is_empty());
    assert_eq!(o.at_origin(), None);
    let a = o.answer(&o.person, id, json!({"answer": "yes"}));
    assert!(a.is_ok(), "{a:?}");
    let passed = o.events("push_gate_passed");
    assert_eq!(passed.len(), 1, "{passed:?}");
    assert_eq!(passed[0]["head"], json!(head));
    assert_eq!(passed[0]["pending_id"], json!(id));
    o.reaches(&head);
    wait("the pull request", || o.posts() > 0);
    wait("the end of the attempt to open", || {
        o.count("SELECT count(*) FROM events WHERE kind = 'pr_open_ended'") > 0
    });
    assert_eq!(o.posts(), 1, "the pull request is opened once");
    assert_eq!(o.events("push_gate_waits").len(), 1, "asked once");
}

#[test]
fn under_adapt_or_with_no_mode_the_push_goes_as_today() {
    for (name, mode) in [("adapt", Some("adapt")), ("unset", None)] {
        let mut o = org(name, true);
        if let Some(mode) = mode {
            o.repository_mode(mode).unwrap();
        }
        let head = o.commit("A change");
        o.opens_at(&head);
        o.start();
        assert_eq!(o.secretary("push", json!({"task": o.name})), "done");
        assert_eq!(o.at_origin().as_deref(), Some(head.as_str()));
        wait("the pull request", || o.posts() > 0);
        assert!(o.gate_entries().is_empty(), "{name}: no entry");
        assert!(o.events("push_gate_waits").is_empty(), "{name}");
    }
}

#[test]
fn a_new_head_withdraws_the_waiting_entry_and_waits_again() {
    let mut o = org("newhead", false);
    o.repository_mode("limits").unwrap();
    let a = o.commit("First");
    o.opens_at(&a);
    o.start();
    assert_eq!(o.secretary("push", json!({"task": o.name})), "rejected");
    let (first, context) = o.waits_for(&a);
    assert_eq!(
        context["push_gate"]["evidence"]["kind"],
        json!("no_check"),
        "no acceptance check is named: {context}"
    );
    let b = o.commit("Second");
    o.opens_at(&b);
    assert_eq!(o.secretary("push", json!({"task": o.name})), "rejected");
    let (second, _) = o.waits_for(&b);
    assert_ne!(second, first, "a new entry, with a new id");
    let entries = o.gate_entries();
    let withdrawn = entries.iter().find(|(id, _, _)| *id == first).unwrap();
    assert_eq!(withdrawn.1, "withdrawn", "{entries:?}");
    assert!(
        o.answer(&o.person, first, json!({"answer": "yes"}))
            .is_err(),
        "a yes to the withdrawn entry is refused"
    );
    assert_eq!(o.at_origin(), None);
    // The same head again while its entry waits writes nothing new.
    assert_eq!(o.secretary("push", json!({"task": o.name})), "rejected");
    assert_eq!(o.gate_entries().len(), 2);
    assert_eq!(o.events("push_gate_waits").len(), 2);
    let r = o.answer(&o.person, second, json!({"answer": "yes"}));
    assert!(r.is_ok(), "{r:?}");
    o.reaches(&b);
    // A new head after the yes waits again.
    let c = o.commit("Third");
    assert_eq!(o.secretary("push", json!({"task": o.name})), "rejected");
    o.waits_for(&c);
    assert_eq!(o.at_origin().as_deref(), Some(b.as_str()));
}

#[test]
fn an_update_pushes_the_merge_the_person_said_yes_to() {
    let mut o = org("update", false);
    o.repository_mode("limits").unwrap();
    let a = o.commit("A change");
    o.opens_at(&a);
    o.start();
    assert_eq!(o.secretary("push", json!({"task": o.name})), "rejected");
    let (id, _) = o.waits_for(&a);
    o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    o.reaches(&a);
    wait("the pull request", || {
        o.count("SELECT count(*) FROM pr_watches WHERE pr = 1") > 0
    });

    // The secretary's update: its merge waits, and the merge the entry names is the one that goes.
    let base1 = o.base_moves("base1.txt");
    assert_eq!(
        o.secretary("update", json!({"task": o.name, "base": "main"})),
        "rejected"
    );
    assert_eq!(o.at_origin().as_deref(), Some(a.as_str()));
    let open = o.gate_entries();
    let (id, _, context) = open.last().unwrap().clone();
    let merged = context["push_gate"]["head"].as_str().unwrap().to_string();
    assert_ne!(merged, a);
    assert_eq!(
        git(
            &o.clone,
            &["rev-parse", &format!("{merged}^1"), &format!("{merged}^2")]
        ),
        format!("{a}\n{base1}")
    );
    // A merge made again would carry another time, and so another id.
    std::thread::sleep(Duration::from_millis(1100));
    o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    o.reaches(&merged);

    // An update makibad judged for the queue: the worktree is still at `a`, behind the head it
    // merges (`merged`, at origin).
    let base2 = o.base_moves("base2.txt");
    let w = o.write();
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, args_json)
             VALUES ('makibad', 'update', 'accepted', ?1)",
            [
                json!({"task": o.name, "base": "main", "readiness": 1, "repo": o.repo, "pr": 1,
                    "head": merged})
                .to_string(),
            ],
        )
        .unwrap();
    let judged = format!(
        "SELECT status FROM commands WHERE id = {}",
        w.conn().last_insert_rowid()
    );
    let judged = judged.as_str();
    wait("the update judged for the queue", || {
        o.text(judged).is_some_and(|s| s != "accepted")
    });
    assert_eq!(o.text(judged).as_deref(), Some("rejected"));
    let (id, context) = {
        let open: Vec<_> = o
            .gate_entries()
            .into_iter()
            .filter(|(_, s, _)| s == "escalated")
            .collect();
        assert_eq!(open.len(), 1, "{open:?}");
        let (id, _, context) = open.into_iter().next().unwrap();
        (id, context)
    };
    let again = context["push_gate"]["head"].as_str().unwrap().to_string();
    assert_eq!(
        git(
            &o.clone,
            &["rev-parse", &format!("{again}^1"), &format!("{again}^2")]
        ),
        format!("{merged}\n{base2}")
    );
    std::thread::sleep(Duration::from_millis(1100));
    o.answer(&o.person, id, json!({"answer": "yes"})).unwrap();
    o.reaches(&again);
}

#[test]
fn a_head_the_private_string_scan_refuses_puts_no_entry() {
    let mut o = org("private", false);
    o.repository_mode("limits").unwrap();
    o.commit(&format!("Mail {EMAIL}"));
    o.start();
    let known = private_strings::derive(None, None, Some(EMAIL.into()), None);
    private_strings::write(&o.state.join("git-hooks"), &known).unwrap();
    assert_eq!(o.secretary("push", json!({"task": o.name})), "failed");
    assert_eq!(o.at_origin(), None);
    assert!(o.gate_entries().is_empty(), "{:?}", o.gate_entries());
    assert!(o.events("push_gate_waits").is_empty());
}

#[test]
fn the_mode_does_not_change_while_a_push_of_the_project_is_under_way() {
    let o = org("modelock", false);
    let w = o.write();
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, args_json)
             VALUES ('secretary', 'push', 'accepted', ?1)",
            [json!({"task": o.name}).to_string()],
        )
        .unwrap();
    let push = w.conn().last_insert_rowid();
    let sets = "SELECT count(*) FROM events WHERE kind = 'config_set'
                AND json_extract(payload_json, '$.key') = 'repository_mode'";
    let r = o.repository_mode("limits");
    assert!(r.is_err(), "{r:?}");
    let said = r.unwrap_err();
    assert!(said.contains("is under way"), "{said}");
    assert!(said.contains(&format!("command {push}")), "{said}");
    assert_eq!(o.count(sets), 0, "nothing is written");
    w.conn()
        .execute("UPDATE commands SET status = 'done' WHERE id = ?1", [push])
        .unwrap();
    o.repository_mode("limits").unwrap();
    assert_eq!(o.count(sets), 1);
}
