//! Issue 135, the secretary's request after commit 1: a code task's done report carries the state
//! of its review for the reported head, recorded by the door (not the worker's words), in a
//! `worker_reported` event on the read surface and in the line the secretary is told.
//!
//! Also the regressions of the diff review's round 1: a committed link cannot make makibad write
//! outside the snapshot, a secret in a reader's error is withheld, and a review no reader could
//! run is not reported stale. Round 2: the reader sees every committed file as recorded, whatever
//! the project's export attributes say.
//!
//! The helpers are those of `tests/review_gate.rs` (the declared test, not changed after its
//! commit).
//!
//! The door runs in this process on the stand-in base and is called as a tool (`tool` true), as a
//! worker's MCP call is. No model is called: the readers are stand-in scripts this test writes,
//! named to the door with `Door::with_review_programs`. The "other" stand-in answers as
//! `codex exec --json` does (JSON lines), the "same" stand-in as `claude -p --output-format
//! stream-json` does. The project `p` is a git repository whose `main` is at a local bare origin;
//! each test has its own run, worktree and state folder.

// Some copied helpers are not used here.
#![allow(dead_code)]

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::merge;
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The person key's content, which no answer may carry back.
const PERSON_KEY: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        // Issue 2007: a done report's `lessons` is saved as a note, and one test lands a task.
        common::makibad::process_knowledge();
        let gh = root.join("gh");
        common::exe::write(&gh, LANDED_GH);
        // SAFETY: as above.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
            std::env::set_var("MAKIBA_LANDING_RETRY_MS", "0");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
        root
    })
}

/// A stand-in `gh` that answers that any pull request is merged, at `LANDED_HEAD`.
const LANDED_GH: &str = r#"#!/bin/sh
case "$*" in
  *timelineItems*)
    echo '{"data":{"repository":{"pullRequest":{"state":"MERGED","mergedAt":"2026-12-08T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}}}}' ;;
  "pr view"*)
    echo '{"state":"MERGED","mergedAt":"2026-12-08T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}' ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;
const LANDED_HEAD: &str = "1111111111111111111111111111111111111111";
const LANDED_MERGE: &str = "2222222222222222222222222222222222222222";

/// Issue 909: the rest of a design note, so that a short one clears the floor of 200 bytes; it
/// names no file (no slash, no dot), so the door's path check finds nothing in it.
const REST: &str = "The reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it";

/// What the "other" stand-in does when asked to review.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"[Major] file.txt:1 - a finding - a fix\nFINDINGS: blocker=0 major=1 minor=0"}}'"#;

/// What the "same" stand-in does: one successful read, then its result.
const SAME_OK: &str = r#"cat > "$0.stdin"
prev=; for a in "$@"; do [ "$prev" = --settings ] && cp "$a" "$0.settings"; prev=$a; done
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// A stand-in boundary (Issue 262) that runs what follows `--`, so that the stand-in readers
/// here keep writing their records beside themselves.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: it appends its arguments (one per line, then a line `--`) to
/// `<path>.args` and its folder to `<path>.cwd`, answers `login status` with `login`, and else
/// runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" -- >> \"$0.args\"\npwd >> \"$0.cwd\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// The calls a stand-in received: each its list of arguments.
fn calls(path: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(path.with_extension("args")).unwrap_or_default();
    let mut out = vec![];
    let mut one = vec![];
    for l in text.lines() {
        if l == "--" {
            out.push(std::mem::take(&mut one));
        } else {
            one.push(l.to_string());
        }
    }
    out
}

/// The review calls (not `login status`) a stand-in received.
fn reviews(path: &Path) -> Vec<Vec<String>> {
    calls(path)
        .into_iter()
        .filter(|c| c.first().map(String::as_str) != Some("login"))
        .collect()
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` run of `task` of `kind` (`code` with its own repository on `makiba/<task>`, or
/// `document`), the keys of the secretary and the worker, and the stand-ins: the other reader
/// logged in and answering `OTHER_OK`, the same model answering `SAME_OK`.
fn org(task: &str, kind: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = if kind == "code" {
        let worktree = root.join("workers/p").join(task);
        makiba::daemon::run_repo::create(
            &root.join("repos/p"),
            &makiba::daemon::run_repo::dir(&state.join("settings"), task),
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        worktree
    } else {
        let d = root.join("docs").join(task);
        std::fs::create_dir_all(d.join("out")).unwrap();
        d
    };
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, ?3, 'fake', 'the brief', ?4, 'verified')",
            rusqlite::params![run, spawn, kind, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, OTHER_OK);
    stand_in(&same, 0, SAME_OK);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        secretary,
        worker,
        other,
        same,
    }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn diff(&self) -> Response {
        self.call(&self.worker, "review", json!({"kind": "diff"}))
    }

    fn design(&self) -> Response {
        self.call(
            &self.worker,
            "review",
            json!({"kind": "design", "note": format!("# Design\nChange file.txt.\n\n{REST}")}),
        )
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// The payloads of this task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, &self.task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect()
    }

    fn started(&self, mode: &str) -> usize {
        self.events("codex_round_started")
            .iter()
            .filter(|p| p["mode"] == json!(mode))
            .count()
    }
}

impl Org {
    fn done(&self) -> Response {
        let mut args = json!({"state": "done", "task": self.task, "text": "all done"});
        if self.is_code() {
            args["lessons"] = json!("Lessons: none matched");
        }
        self.call(&self.worker, "report", args)
    }

    /// Whether this is a code run: its work tree is a worker's.
    fn is_code(&self) -> bool {
        self.worktree.starts_with(root().join("workers"))
    }

    /// The `review` of this task's last `worker_reported` event.
    fn recorded(&self) -> Value {
        let mut e = self.events("worker_reported");
        e.pop().expect("no worker_reported event")["review"].clone()
    }

    /// The body of the last done report the secretary got.
    fn told(&self) -> String {
        self.conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'report_done' AND recipient = 'secretary'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[test]
fn a_done_report_after_a_passed_review_records_passed_and_the_reader() {
    let o = org("rr1", "code");
    let head = o.commit("a.txt");
    assert_eq!(o.diff().unwrap()["verdict"], "passed");
    o.done().unwrap();
    let r = o.recorded();
    assert_eq!(r["state"], "passed", "{r}");
    assert_eq!(r["reader"], "codex", "{r}");
    assert_eq!(r["head"], head, "{r}");
    let told = o.told();
    assert!(told.starts_with("all done"), "{told}");
    assert!(told.contains("[makiba] review of"), "{told}");
    assert!(told.contains("passed by codex"), "{told}");
}

#[test]
fn a_done_report_after_a_later_commit_records_the_review_stale() {
    let o = org("rr2", "code");
    o.commit("a.txt");
    o.diff().unwrap();
    let head = o.commit("b.txt");
    o.done().unwrap();
    let r = o.recorded();
    assert_eq!(r["state"], "stale", "{r}");
    assert_eq!(r["head"], head, "{r}");
    assert!(o.told().contains("stale"), "{}", o.told());
}

#[test]
fn a_done_report_without_a_review_records_none() {
    let o = org("rr3", "code");
    o.commit("a.txt");
    o.done().unwrap();
    assert_eq!(o.recorded()["state"], "none");
    assert!(o.told().contains("none"), "{}", o.told());
}

#[test]
fn a_done_report_after_a_review_without_a_verdict_records_not_established() {
    let o = org("rr4", "code");
    o.commit("a.txt");
    stand_in(&o.other, 0, "exit 0");
    assert_eq!(o.diff().unwrap()["verdict"], "not-established");
    o.done().unwrap();
    let r = o.recorded();
    assert_eq!(r["state"], "not-established", "{r}");
    assert!(!r["reason"].as_str().unwrap_or_default().is_empty(), "{r}");
}

/// Issue 409: a document task's done report writes `worker_reported` with a null review.
#[test]
fn a_document_tasks_done_report_records_a_null_review() {
    let o = org("rr5", "document");
    o.done().unwrap();
    let e = o.events("worker_reported");
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["state"], "done", "{e:?}");
    assert!(e[0].get("review").is_some_and(Value::is_null), "{e:?}");
    assert_eq!(o.told(), "all done");
}

impl Org {
    fn report(&self, key: &str, state: &str) -> Response {
        let mut args =
            json!({"state": state, "task": self.task, "text": format!("a {state} report")});
        if self.is_code() && state == "start" {
            args["text"] = json!(format!("a {state} report at {}", self.head()));
        }
        if self.is_code() && state == "done" {
            args["lessons"] = json!("Lessons: none matched");
        }
        self.call(key, "report", args)
    }

    fn head(&self) -> String {
        git(&self.worktree, &["rev-parse", "HEAD"])
    }
}

/// Issue 409: every worker report (start, blocked, done) writes `worker_reported`, its review
/// null when there is none.
#[test]
fn every_worker_report_writes_worker_reported() {
    let o = org("rr10", "document");
    for state in ["start", "blocked", "done"] {
        o.report(&o.worker, state).unwrap();
    }
    let e = o.events("worker_reported");
    assert_eq!(e.len(), 3, "{e:?}");
    let states: Vec<&str> = e.iter().map(|p| p["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["start", "blocked", "done"], "{e:?}");
    for p in &e {
        assert_eq!(p["task"], json!(o.task), "{p}");
        assert!(p.get("review").is_some_and(Value::is_null), "{p}");
    }
}

/// Issue 409: a code task's plan report has a null review; its done report keeps its review.
#[test]
fn a_code_tasks_plan_has_a_null_review_and_its_done_its_review() {
    let o = org("rr11", "code");
    o.report(&o.worker, "start").unwrap();
    let head = o.commit("a.txt");
    o.report(&o.worker, "done").unwrap();
    let e = o.events("worker_reported");
    assert_eq!(e.len(), 2, "{e:?}");
    assert_eq!(e[0]["state"], "start", "{e:?}");
    assert!(e[0].get("review").is_some_and(Value::is_null), "{e:?}");
    assert_eq!(e[1]["state"], "done", "{e:?}");
    assert_eq!(e[1]["review"]["state"], "none", "{e:?}");
    assert_eq!(e[1]["review"]["head"], json!(head), "{e:?}");
}

/// Issue 409: only a worker's report is a `worker_reported`; the person's is not.
#[test]
fn a_persons_report_writes_no_worker_reported() {
    let o = org("rr12", "document");
    let person = issue_key(
        &StateWriter::open(&o.state.join("state.db")).unwrap(),
        Role::Person,
        "person",
        None,
        None,
    )
    .unwrap();
    o.report(&person, "done").unwrap();
    assert!(o.events("worker_reported").is_empty());
}

/// Review round 1, P1: a link committed under the snapshot's file names is not written through.
#[test]
fn a_committed_link_under_a_snapshot_name_is_not_written_through() {
    let o = org("rr6", "code");
    let outside = o.state.join("outside.txt");
    std::fs::write(&outside, "untouched\n").unwrap();
    for name in ["MAKIBA_REVIEW.diff", "MAKIBA_DESIGN.md"] {
        std::os::unix::fs::symlink(&outside, o.worktree.join(name)).unwrap();
        git(&o.worktree, &["add", name]);
    }
    git(&o.worktree, &["commit", "-q", "-m", "links"]);
    assert_eq!(o.diff().unwrap()["verdict"], "passed");
    assert_eq!(o.design().unwrap()["verdict"], "passed");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched\n");
}

/// Review round 1, P2: a secret in a reader's error output does not come back in the reasons.
#[test]
fn a_secret_in_a_readers_error_is_withheld() {
    let o = org("rr7", "code");
    o.commit("a.txt");
    stand_in(&o.other, 0, r#"cat "$MAKIBA_PERSON_KEY" >&2; exit 1"#);
    let v = o.diff().unwrap();
    assert_eq!(v["reader"], "fresh-session", "{v}");
    assert!(!v.to_string().contains(PERSON_KEY), "{v}");
}

/// Review round 1, P2: a review no reader could run keeps its verdict at the done report.
#[test]
fn a_review_no_reader_could_run_is_not_reported_stale() {
    let o = org("rr8", "code");
    o.commit("a.txt");
    let door = Door::new(
        StateWriter::open(&o.state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(
        o.state.join("bin/nowhere/codex"),
        o.state.join("bin/nowhere/claude"),
    )
    .with_review_boundary(pass_through(&o.state));
    let v = door
        .handle(
            Some(&o.worker),
            "review",
            json!({"kind": "diff"}),
            None,
            true,
        )
        .unwrap();
    assert_eq!(v["reader"], "none", "{v}");
    o.done().unwrap();
    let r = o.recorded();
    assert_eq!(r["state"], "not-established", "{r}");
    assert!(!r["reason"].as_str().unwrap_or_default().is_empty(), "{r}");
}

/// Review round 2, P2: an `export-ignore` or `export-subst` file is still in the snapshot, as committed.
#[test]
fn the_snapshot_keeps_files_the_export_attributes_would_drop() {
    let o = org("rr9", "code");
    std::fs::write(
        o.worktree.join(".gitattributes"),
        "hidden.txt export-ignore\nsubst.txt export-subst\n",
    )
    .unwrap();
    std::fs::write(o.worktree.join("hidden.txt"), "hidden\n").unwrap();
    std::fs::write(o.worktree.join("subst.txt"), "$Format:%H$\n").unwrap();
    git(
        &o.worktree,
        &["add", ".gitattributes", "hidden.txt", "subst.txt"],
    );
    git(&o.worktree, &["commit", "-q", "-m", "attributes"]);
    stand_in(
        &o.other,
        0,
        r#"cp hidden.txt "$0.hidden"; cp subst.txt "$0.subst"
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#,
    );
    assert_eq!(o.diff().unwrap()["verdict"], "passed");
    let seen = |ext: &str| std::fs::read_to_string(o.other.with_extension(ext)).unwrap();
    assert_eq!(seen("hidden"), "hidden\n");
    assert_eq!(seen("subst"), "$Format:%H$\n");
}

impl Org {
    /// A report of the worker's, `more` added to its arguments.
    fn say(&self, state: &str, text: &str, more: Value) -> Response {
        let mut args = json!({"state": state, "task": self.task, "text": text});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.call(&self.worker, "report", args)
    }

    /// What preparation records of the commit the run was dispatched from.
    fn record_start(&self, start: &str) {
        StateWriter::open(&self.state.join("state.db"))
            .unwrap()
            .append_event(&NewEvent {
                kind: "run_worktree_made",
                actor: Some("makibad"),
                payload: Some(&json!({"start": start})),
                run_task_id: Some(&self.task),
                ..Default::default()
            })
            .unwrap();
    }

    /// The report messages stored so far.
    fn reports(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE kind LIKE 'report_%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The words of a refusal.
fn refused(r: Response) -> String {
    r.expect_err("the report was taken").message
}

/// What `lessons` is when no lesson matched.
fn none_matched() -> Value {
    json!({"lessons": "Lessons: none matched"})
}

/// Issue 2007: a code run's start report names, in full, the commit its work tree is at.
#[test]
fn a_code_runs_start_report_names_the_head_of_its_work_tree() {
    let o = org("rr20", "code");
    let base = o.head();
    o.record_start(&base);
    let head = o.commit("a.txt");
    for text in ["I start.".to_string(), format!("I start at {base}.")] {
        let m = refused(o.say("start", &text, json!({})));
        assert!(m.contains(&head), "{m}");
    }
    assert_eq!(o.reports(), 0);
    o.say("start", &format!("I start at `{head}`."), json!({}))
        .unwrap();
    assert_eq!(o.reports(), 1);
}

/// Issue 2007: a start report is refused when the work tree does not hold the commit the run was
/// dispatched from, and the refusal names that commit.
#[test]
fn a_start_report_is_refused_when_the_head_does_not_hold_the_dispatch_base() {
    let o = org("rr21", "code");
    let first = o.head();
    let base = o.commit("dispatched.txt");
    o.record_start(&base);
    git(&o.worktree, &["reset", "-q", "--hard", &first]);
    let m = refused(o.say("start", &format!("I start at {first}."), json!({})));
    assert!(
        m.contains(&base) && m.contains(&format!("merge {base}")),
        "{m}"
    );
    assert_eq!(o.reports(), 0);
}

/// Issue 2007: a code run's done report passes its `Lessons:` line as `lessons`; only the
/// one-line fast-forward report goes without.
#[test]
fn a_code_runs_done_report_passes_its_lessons_line_as_lessons() {
    let o = org("rr22", "code");
    let head = o.commit("a.txt");
    let m = refused(o.say("done", "all done", json!({})));
    assert!(m.contains("lessons"), "{m}");
    let m = refused(o.say("done", "all done\nLessons: none matched", json!({})));
    assert!(m.contains("Lessons: none matched"), "{m}");
    let m = refused(o.say(
        "done",
        "all done\nLessons: a-note (index): used",
        none_matched(),
    ));
    assert!(m.contains("a-note"), "{m}");
    let line = format!("fast-forwarded to {head}, nothing committed");
    let m = refused(o.say("done", &format!("{line}; and one thing more"), json!({})));
    assert!(m.contains("lessons"), "{m}");
    assert_eq!(o.reports(), 0);
    o.say("done", &line, json!({})).unwrap();
    o.say("done", "all done", none_matched()).unwrap();
    assert_eq!(o.reports(), 2);
}

/// Issue 2007: `lessons` follows the grammar of the worker rules; a refusal quotes the entry that
/// does not, and says which part of it.
#[test]
fn lessons_is_parsed_and_the_failing_part_is_named() {
    let o = org("rr23", "code");
    o.commit("a.txt");
    for (entry, part) in [
        ("a-note#e1 used", "(<source>)"),
        ("a-note#e1 (memory): used", "source"),
        ("A Note (index): used", "note's name"),
        ("a-note#e1, e2 (index): used", "entry id"),
        ("a-note (index): used (a remark)", "outcome"),
        ("a-note (index): not applicable", "outcome"),
    ] {
        for line in [
            format!("Lessons: {entry}"),
            format!("Lessons: b-note (rule): used; {entry}"),
        ] {
            let m = refused(o.say("done", "all done", json!({"lessons": line})));
            assert!(m.contains(entry) && m.contains(part), "{line}: {m}");
        }
    }
    assert_eq!(o.reports(), 0);
    for line in [
        "Lessons: none matched",
        "Lessons: none matched (no index)",
        "Lessons: a-note#e1 (index): used",
        "Lessons: a-note (brief): not applicable (no file is read); b-note#e2.1 (rule): wrong (the \
         code says otherwise; see it); c#x_y (role): used;",
    ] {
        let r = o.say("done", "all done", json!({"lessons": line}));
        assert!(r.is_ok(), "{line}: {r:?}");
    }
}

/// Issue 2007: a follow-up in a report's text says `now` or `backlog`.
#[test]
fn a_follow_up_without_now_or_backlog_is_refused() {
    let o = org("rr24", "code");
    let head = o.commit("a.txt");
    let start = format!("I start at {head}.");
    for (state, text, line) in [
        (
            "blocked",
            "Follow-up: widen the check.",
            "Follow-up: widen the check.",
        ),
        (
            "done",
            "Done.\n\n## Proposed follow-ups\n\n- widen the check\n",
            "- widen the check",
        ),
        (
            "done",
            "Follow-ups:\n- now: one thing\n- another thing\n",
            "- another thing",
        ),
        (
            "start",
            &format!("{start}\nFollow up: a name is read twice."),
            "Follow up: a name is read twice.",
        ),
    ] {
        let more = if state == "done" {
            none_matched()
        } else {
            json!({})
        };
        let m = refused(o.say(state, text, more));
        assert!(
            m.contains(line) && m.contains("now") && m.contains("backlog"),
            "{text}: {m}"
        );
    }
    assert_eq!(o.reports(), 0);
    for text in [
        "Follow-up (now): widen the check, seen in this run.",
        "Follow-ups:\n- now: one thing\n- backlog: another, when it shows up\n",
        "Follow-ups: none",
        "Follow-up of #2002.",
        "A draft:\n```\nFollow-up: of the draft\n```\n",
    ] {
        let r = o.say("done", text, none_matched());
        assert!(r.is_ok(), "{text}: {r:?}");
    }
}

/// Issue 2007: `nothing_open` is refused once any report of the task proposed a follow-up.
#[test]
fn nothing_open_is_refused_after_a_follow_up_was_proposed() {
    let closing = || json!({"lessons": "Lessons: none matched", "nothing_open": true});
    let proposal = "Follow-up (backlog): widen the check, when a second case shows.";

    let o = org("rr25", "code");
    o.commit("a.txt");
    o.say("blocked", proposal, json!({})).unwrap();
    let m = refused(o.say("done", "all done", closing()));
    assert!(m.contains("nothing_open"), "{m}");
    assert_eq!(o.reports(), 1);
    o.say("done", "all done", none_matched()).unwrap();

    let o = org("rr26", "code");
    o.commit("a.txt");
    let m = refused(o.say("done", proposal, closing()));
    assert!(m.contains("nothing_open"), "{m}");
    assert_eq!(o.reports(), 0);
    o.say("done", "all done\nFollow-ups: none", closing())
        .unwrap();
}

/// Issue 2007: a follow-up proposed after a done report that declared nothing open keeps the task
/// open at its landing, also behind a fast-forward report.
#[test]
fn a_task_with_a_proposed_follow_up_is_left_open_at_its_landing() {
    root();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("landed", None, Some("https://github.com/o/landed"))
        .unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let mut watch = PrWatch::from_env();
    let tasks = [
        ("rr27", 1, "I start."),
        ("rr28", 2, "I start.\nFollow-up (now): the next check."),
    ];
    for (task, pr, start) in tasks {
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "landed",
                title: Some(task),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        // A code run whose work tree does not exist: nothing is left unsaved in it.
        let place = tmp.path().join("work").join(task);
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', '', ?3, 'verified')",
                rusqlite::params![run, format!("{task}-s1"), place.to_string_lossy()],
            )
            .unwrap();
        let key = issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        let line = format!("fast-forwarded to {LANDED_MERGE}, nothing committed");
        for args in [
            json!({"state": "done", "task": task, "text": "finished", "nothing_open": true,
                   "lessons": "Lessons: none matched"}),
            json!({"state": "start", "task": task, "text": start}),
            json!({"state": "done", "task": task, "text": line}),
        ] {
            door.handle(Some(&key), "report", args, None, true).unwrap();
        }
        prwatch::register(&w, "pr_opened", task, "o/landed", pr, LANDED_HEAD).unwrap();
        let event = |kind: &str, payload: Value| {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
        };
        let attempt = event(
            "merge_attempted",
            json!({"repo": "o/landed", "pr": pr, "head": LANDED_HEAD, "method": "squash",
                   "task_id": task, "boot": merge::boot()}),
        );
        event(
            "merge_done",
            json!({"attempt": attempt, "merge_commit": LANDED_MERGE}),
        );
    }
    let count = |sql: &str| -> i64 { w.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    let until = Instant::now() + Duration::from_secs(60);
    while count("SELECT count(*) FROM events WHERE kind = 'pr_merged'") < 2 {
        watch.pass(&w).unwrap();
        assert!(Instant::now() < until, "no landing");
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = |task: &str| -> String {
        w.conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(status("rr27"), "completed");
    assert_eq!(status("rr28"), "review");
}
