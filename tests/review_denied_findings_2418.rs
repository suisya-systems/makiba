//! Issue 2418 (slice D of Issue 2414): at the review-round maximum, the person's entry carries the
//! open finding. A `REVIEW_ROUND_DENIED` answer and its `codex_round_denied` record carry the
//! `[Blocker]` and `[Major]` lines of the task's last counted round of that kind (and each finding
//! an extension carried that its reader did not answer); a `pending add` with `review_rounds`, and
//! the escalate of such an entry, is refused unless the question or the background holds them.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the reader is a stand-in script this test writes, which answers
//! what the test put in its reply file (the same shape as tests/review_extension_2414.rs). Each
//! test has its own run, worktree and state folder; nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const PERSON_KEY: &str = "6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f";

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
        root
    })
}

/// The "other" stand-in: it prints the reply the test wrote.
const OTHER: &str = r#"cat "$0.reply""#;

/// The "same" stand-in, which no round here should reach.
const SAME: &str = r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

fn stand_in(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    secretary: String,
    other: PathBuf,
}

fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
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
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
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
    stand_in(&other, OTHER);
    stand_in(&same, SAME);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    let o = Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        secretary,
        other,
    };
    o.reply(CLEAN);
    o
}

const CLEAN: &str = "FINDINGS: blocker=0 major=0 minor=0";
const OLD: &str = "[Blocker] file.txt:1 - an old finding - mend it";
const B4: &str = "[Blocker] b.txt:1 - round four's finding - mend it";
const M5: &str = "[Major] c.txt:1 - round five's finding - mend it";
const D3: &str = "[Blocker] MAKIBA_DESIGN.md:1 - the design's finding - mend it";

/// A design note (at least 200 bytes) that names no file outside the committed head.
const DESIGN: &str = "# A design\n\nThe change rewrites the one line of file.txt so that it says what the \
                      task asks for, and nothing else changes. The reader sees the committed head and \
                      this note; no other file is added or read.\n\nFiles:\n- file.txt\n";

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

    /// What the reader answers next: `text` as its final message, after a read of the diff.
    fn reply(&self, text: &str) {
        let mut out = String::new();
        for item in [
            json!({"type": "item.completed", "item": {"type": "command_execution",
                   "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}}),
            json!({"type": "item.completed", "item": {"type": "command_execution",
                   "command": "cat MAKIBA_DESIGN.md", "exit_code": 0, "status": "completed"}}),
            json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}}),
        ] {
            out.push_str(&item.to_string());
            out.push('\n');
        }
        std::fs::write(self.other.with_extension("reply"), out).unwrap();
    }

    fn diff(&self) -> Response {
        self.call(&self.worker, "review", json!({"kind": "diff"}))
    }

    fn design(&self) -> Response {
        self.call(
            &self.worker,
            "review",
            json!({"kind": "design", "note": DESIGN}),
        )
    }

    /// A round that must run, answering `text`; its answer.
    fn round(&self, text: &str) -> Value {
        self.reply(text);
        let r = self
            .diff()
            .unwrap_or_else(|e| panic!("round refused: {e:?}"));
        assert_eq!(r["verdict"], "passed", "{r}");
        r
    }

    /// A commit in the worktree changing `name`.
    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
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

    fn denied(&self) -> Value {
        self.events("codex_round_denied")
            .pop()
            .expect("a codex_round_denied")
    }

    /// The message of a refusal that must be REVIEW_ROUND_DENIED.
    fn denial(r: Response) -> String {
        match r {
            Err(e)
                if e.kind == ErrorKind::Conflict && e.message.contains("REVIEW_ROUND_DENIED") =>
            {
                e.message
            }
            other => panic!("expected REVIEW_ROUND_DENIED, got {other:?}"),
        }
    }

    /// `pending add` by the secretary of a question of this task, with `more` arguments.
    fn add(&self, question: &str, more: Value) -> Response {
        let mut args = json!({
            "action": "add", "task": self.task, "question": question,
            "if_yes": "the worker goes on", "if_no": "it lands with its limits",
            "recommend": "yes", "why": "the findings look mendable",
        });
        for (name, v) in more.as_object().unwrap() {
            args[name] = v.clone();
        }
        self.call(&self.secretary, "pending", args)
    }

    fn escalate(&self, id: i64) -> Response {
        self.call(
            &self.secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        )
    }

    fn withdraw(&self, id: i64) {
        self.call(
            &self.secretary,
            "pending",
            json!({"action": "withdraw", "id": id}),
        )
        .unwrap_or_else(|e| panic!("withdraw {id}: {e:?}"));
    }

    fn entries(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn status(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// Five diff rounds to the cap: round 1 answers OLD, round 3 is clean, round 4 (an extension
    /// on an unread head) answers B4, round 5 (an extension carrying B4 as F1) leaves it open and
    /// adds M5. Then a sixth call on a new head, which is denied; its message.
    fn to_the_cap(&self) -> String {
        self.commit("a.txt");
        self.round(&format!("{OLD}\nFINDINGS: blocker=1 major=0 minor=0"));
        self.round(&format!("FIX F1: answered\n{CLEAN}"));
        self.round(CLEAN);
        self.commit("b.txt");
        let r = self.round(&format!("{B4}\nFINDINGS: blocker=1 major=0 minor=0"));
        assert_eq!(r["round"], 4, "{r}");
        self.commit("c.txt");
        let r = self.round(&format!(
            "FIX F1: open - still wrong\n{M5}\nFINDINGS: blocker=0 major=1 minor=0"
        ));
        assert_eq!(r["round"], 5, "{r}");
        assert_eq!(r["extension"]["carried"][0]["verdict"], "open", "{r}");
        self.commit("d.txt");
        Self::denial(self.diff())
    }
}

fn error(r: Response) -> makiba::spec::DoorError {
    match r {
        Err(e) => e,
        Ok(v) => panic!("expected a refusal, got {v}"),
    }
}

#[test]
fn diff_denial_at_the_maximum_carries_the_open_findings() {
    let o = org("rd1");
    let message = o.to_the_cap();
    assert!(message.contains(M5), "{message}");
    assert!(message.contains(B4), "{message}");
    assert!(!message.contains(OLD), "{message}");
    let d = o.denied();
    assert_eq!(d["open"], json!([M5, B4]), "{d}");
    assert_eq!(d["open_round"], 5, "{d}");
}

#[test]
fn pending_add_with_review_rounds_needs_the_open_findings() {
    let o = org("rd2");
    o.to_the_cap();
    let question = "Allow 8 diff rounds in all for this task?";
    let e = error(o.add(
        question,
        json!({"review_rounds": 8, "background": format!("Two findings are left: {B4}")}),
    ));
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert!(e.message.contains(M5), "{e:?}");
    assert_eq!(o.entries(), 0, "a refused add writes no entry");

    let id = o
        .add(
            question,
            json!({"review_rounds": 8, "background": format!("Left:\n{M5}\n{B4}")}),
        )
        .unwrap_or_else(|e| panic!("add with the lines in the background: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    o.withdraw(id);

    let in_question = format!("Allow 8 diff rounds in all for this task?\n{M5}\n{B4}");
    o.add(
        &in_question,
        json!({"review_rounds": 8, "background": "Two findings are left."}),
    )
    .unwrap_or_else(|e| panic!("add with the lines in the question: {e:?}"));
}

#[test]
fn escalate_checks_an_entry_added_before_the_denial() {
    let o = org("rd3");
    let question = "Allow 8 diff rounds in all for this task?";
    let id = o
        .add(
            question,
            json!({"review_rounds": 8, "background": "More rounds may be needed."}),
        )
        .unwrap_or_else(|e| panic!("add before any denial: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    o.to_the_cap();
    let e = error(o.escalate(id));
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert_eq!(o.status(id), "open");

    let filled = o
        .add(
            question,
            json!({"review_rounds": 8, "background": format!("Left:\n{M5}\n{B4}")}),
        )
        .unwrap_or_else(|e| panic!("fill in the open entry: {e:?}"));
    assert_eq!(filled["id"], id, "{filled}");
    o.escalate(id)
        .unwrap_or_else(|e| panic!("escalate with the lines: {e:?}"));
    assert_eq!(o.status(id), "escalated");
}

#[test]
fn a_clean_last_round_asks_for_nothing() {
    let o = org("rd4");
    o.commit("a.txt");
    o.round(&format!("{OLD}\nFINDINGS: blocker=1 major=0 minor=0"));
    o.round(&format!("FIX F1: answered\n{CLEAN}"));
    o.round("[Minor] a.txt:1 - small - leave\nFINDINGS: blocker=0 major=0 minor=1");
    let message = Org::denial(o.diff());
    assert!(!message.contains(OLD), "{message}");
    let d = o.denied();
    assert_eq!(d["open"], json!([]), "{d}");
    o.add(
        "Allow 8 diff rounds in all for this task?",
        json!({"review_rounds": 8, "background": "Nothing is left open."}),
    )
    .unwrap_or_else(|e| panic!("add after a clean last round: {e:?}"));
}

#[test]
fn a_round_after_the_denial_makes_it_stale() {
    let o = org("rd5");
    o.commit("a.txt");
    o.round(CLEAN);
    o.round(CLEAN);
    o.round(&format!("{B4}\nFINDINGS: blocker=1 major=0 minor=0"));
    let message = Org::denial(o.diff());
    assert!(message.contains(B4), "{message}");
    assert_eq!(o.denied()["open"], json!([B4]));
    o.call(
        &o.secretary,
        "review",
        json!({"task": o.task, "kind": "diff", "allowed": 5, "reason": "a fix to read"}),
    )
    .unwrap();
    o.commit("b.txt");
    o.round(CLEAN);
    o.add(
        "Allow 8 diff rounds in all for this task?",
        json!({"review_rounds": 8, "background": "Rounds went on after the denial."}),
    )
    .unwrap_or_else(|e| panic!("add after a round past the denial: {e:?}"));
}

#[test]
fn design_denial_carries_the_open_findings() {
    let o = org("rd6");
    for _ in 0..2 {
        o.reply(CLEAN);
        o.design().unwrap();
    }
    o.reply(&format!("{D3}\nFINDINGS: blocker=1 major=0 minor=0"));
    let r = o.design().unwrap();
    assert_eq!(r["round"], 3, "{r}");
    let message = Org::denial(o.design());
    assert!(message.contains(D3), "{message}");
    let d = o.denied();
    assert_eq!(d["mode"], "design", "{d}");
    assert_eq!(d["open"], json!([D3]), "{d}");
    assert_eq!(d["open_round"], 3, "{d}");

    // A diff entry is not bound by the design denial.
    let diff_id = o
        .add(
            "Allow 8 diff rounds in all for this task?",
            json!({"review_rounds": 8, "background": "Diff rounds."}),
        )
        .unwrap_or_else(|e| panic!("a diff entry: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    o.withdraw(diff_id);

    let question = "Allow 5 design rounds in all for this task?";
    let e = error(o.add(
        question,
        json!({"review_rounds": 5, "review_kind": "design", "stop_kind": "other",
               "background": "One finding is left."}),
    ));
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert!(e.message.contains(D3), "{e:?}");
    o.add(
        question,
        json!({"review_rounds": 5, "review_kind": "design", "stop_kind": "other",
               "background": format!("Left: {D3}")}),
    )
    .unwrap_or_else(|e| panic!("a design entry with the line: {e:?}"));
}
