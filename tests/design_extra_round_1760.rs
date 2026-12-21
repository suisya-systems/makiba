//! Issue 1760: when the third design round left no Blocker, the design states a fix for each Major
//! left (under `Fixes:`), and its `Files:` touch no trust boundary and no existing test, makibad
//! runs one more design round itself, past the cap of 3, and records why. A Blocker, a Major with
//! no stated fix, or a second extra round is asked as today: the round is refused with
//! REVIEW_ROUND_DENIED and the design goes to the person. A file on a trust path or an existing
//! test, or a Major the extra round left, with each fix stated, gets no round either: the call
//! answers `fix-unread` (Issue 2417), and the design still goes to the person for its approval.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the readers are stand-in scripts this test writes (the same shape
//! as tests/design_rounds_1651.rs). Each test has its own run, worktree and state folder; nothing
//! waits on a clock.

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key's content.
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

/// The root of the organization's folders, made once per process. The base holds a trust list
/// naming `src/guard.rs` and one existing test, `tests/old.rs`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::write(repo.join(".github/trust-paths"), "src/guard.rs\n").unwrap();
        std::fs::write(repo.join("tests/old.rs"), "#[test]\nfn old() {}\n").unwrap();
        git(
            &repo,
            &["add", "file.txt", ".github/trust-paths", "tests/old.rs"],
        );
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// The "other" stand-in reads the diff and the design note and answers with the findings kept
/// beside it (`Org::findings`), none by default.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
found=$(cat "$0.findings" 2>/dev/null || echo 'blocker=0 major=0 minor=0')
printf '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: %s"}}\n' "$found""#;

/// The "same" stand-in: one successful read, then its result.
const SAME_OK: &str = r#"cat > "$0.stdin"
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// The body every design note here starts with: long enough to be a design.
const BODY: &str = "# Design\nAdd one plain source file that answers the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\n";

/// A design note on `files`, with `fixes` stated under `Fixes:` when there are any.
fn note(files: &[&str], fixes: &[&str]) -> String {
    let mut n = BODY.to_string();
    if !fixes.is_empty() {
        n.push_str("Fixes:\n");
        for f in fixes {
            n.push_str(&format!("- {f}\n"));
        }
        n.push('\n');
    }
    n.push_str("Files:\n");
    for f in files {
        n.push_str(&format!("- {f}\n"));
    }
    n
}

/// The plain design, with no fix stated.
fn plain() -> String {
    note(&["src/plain.rs"], &[])
}

/// The same design with the fix of the one Major stated.
fn fixed() -> String {
    note(
        &["src/plain.rs"],
        &["the Major on the missing case: the test adds that case"],
    )
}

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" -- >> \"$0.args\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// The review calls (not `login status`) a stand-in received.
fn reviews(path: &Path) -> usize {
    let text = std::fs::read_to_string(path.with_extension("args")).unwrap_or_default();
    let mut n = 0;
    let mut first: Option<String> = None;
    for l in text.lines() {
        if l == "--" {
            if first.as_deref() != Some("login") {
                n += 1;
            }
            first = None;
        } else if first.is_none() {
            first = Some(l.to_string());
        }
    }
    n
}

struct Org {
    task: String,
    state: PathBuf,
    door: Door,
    worker: String,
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
        door,
        worker,
        other,
    }
}

fn denied(r: &Response) -> (String, String) {
    match r {
        Err(e) if e.kind == ErrorKind::Conflict => (e.message.clone(), e.hint.clone()),
        other => panic!("expected a refused round, got {other:?}"),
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

    fn design(&self, note: &str) -> Response {
        self.call(
            &self.worker,
            "review",
            json!({"kind": "design", "note": note}),
        )
    }

    fn findings(&self, blocker: u32, major: u32) {
        std::fs::write(
            self.other.with_extension("findings"),
            format!("blocker={blocker} major={major} minor=0"),
        )
        .unwrap();
    }

    fn started(&self) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'codex_round_started'
                 AND json_extract(payload_json, '$.task') = ?1
                 AND json_extract(payload_json, '$.mode') = 'design' ORDER BY id",
            )
            .unwrap();
        q.query_map([&self.task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect()
    }

    fn pending_count(&self) -> i64 {
        self.conn()
            .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }

    /// Three design rounds of the plain design, each answered with the findings set now.
    fn three_rounds(&self, blocker: u32, major: u32) {
        self.findings(blocker, major);
        for round in 1..=3 {
            let v = self.design(&plain()).unwrap();
            assert_eq!(v["verdict"], "passed", "{v}");
            assert_eq!(v["round"], round, "{v}");
        }
    }

    /// A fourth round refused as today: no round started, no reader called.
    fn refused_as_today(&self, note: &str) {
        let before = reviews(&self.other);
        let (m, h) = denied(&self.design(note));
        assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
        assert!(h.contains("person's yes"), "{h}");
        assert_eq!(self.started().len(), 3);
        assert_eq!(reviews(&self.other), before);
    }

    /// The design question of the task, added and escalated by the secretary.
    fn escalate_design(&self) -> Value {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let id = self
            .call(
                &secretary,
                "pending",
                json!({
                    "action": "add", "task": self.task, "question": "Approve the design?",
                    "background": "the design is written and reviewed",
                    "if_yes": "the worker makes the test commit",
                    "if_no": "the worker changes the design",
                    "recommend": "yes", "why": "it is small",
                    "stop_kind": "design", "recommend_answer": "yes",
                }),
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        self.call(
            &secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        )
        .unwrap_or_else(|e| panic!("escalate {id}: {e:?}"))
    }

    /// The extra round, admitted and answered with `blocker`/`major`; returns its answer.
    fn extra(&self, note: &str, blocker: u32, major: u32) -> Value {
        let pending = self.pending_count();
        self.findings(blocker, major);
        let v = self.design(note).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], 4, "{v}");
        let why = v["extra"].as_str().unwrap_or_else(|| panic!("{v}"));
        assert!(why.contains("Fixes:"), "{why}");
        assert!(why.contains("trust"), "{why}");
        let started = self.started();
        assert_eq!(started.len(), 4);
        let last = started.last().unwrap();
        assert_eq!(last["round"], 4, "{last}");
        assert_eq!(last["extra"], v["extra"], "{last}");
        assert!(last["extra_after"].as_i64().is_some(), "{last}");
        assert_eq!(reviews(&self.other), 4);
        assert_eq!(self.pending_count(), pending, "no question was asked");
        v
    }
}

#[test]
fn a_blocker_left_after_the_third_round_is_put_to_the_person() {
    let o = org("x1");
    o.three_rounds(1, 1);
    o.refused_as_today(&fixed());
    let v = o.escalate_design();
    assert_eq!(v["status"], "escalated", "{v}");
}

#[test]
fn a_major_without_a_stated_fix_is_put_to_the_person() {
    let o = org("x2");
    o.three_rounds(0, 1);
    o.refused_as_today(&plain());
    let v = o.escalate_design();
    assert_eq!(v["status"], "escalated", "{v}");

    // A fix not in the strict form: `*` lines, an empty line, or two `Fixes:` heads.
    for bad in [
        "* the test adds that case\n",
        "- \n",
        "- the test adds that case\nFixes:\n- again\n",
    ] {
        o.refused_as_today(&format!("{BODY}Fixes:\n{bad}\nFiles:\n- src/plain.rs\n"));
    }

    // Two Majors and only one fix stated.
    let o = org("x3");
    o.three_rounds(0, 2);
    o.refused_as_today(&fixed());
}

#[test]
fn the_same_design_with_each_fix_stated_gets_one_extra_round_without_a_question() {
    let o = org("x4");
    o.three_rounds(0, 1);
    o.extra(&fixed(), 0, 0);
    let v = o.escalate_design();
    assert_eq!(v["status"], "answered", "{v}");
    assert_eq!(v["answered_by"], "makibad", "{v}");
    assert_eq!(v["approved_on"]["round"], 4, "{v}");
    // A second extra round is asked as today.
    let (m, h) = denied(&o.design(&fixed()));
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
    assert!(h.contains("person's yes"), "{h}");
    assert_eq!(o.started().len(), 4);
}

#[test]
fn an_extra_round_that_leaves_a_major_is_put_to_the_person() {
    let o = org("x5");
    o.three_rounds(0, 1);
    o.extra(&fixed(), 0, 1);
    let v = o.escalate_design();
    assert_eq!(v["status"], "escalated", "{v}");
    // Issue 2417: with the Major's fix stated, the call answers `fix-unread`; no round runs.
    let v = o.design(&fixed()).unwrap();
    assert_eq!(v["verdict"], "fix-unread", "{v}");
    assert_eq!(o.started().len(), 4);
    assert_eq!(reviews(&o.other), 4);
}

#[test]
fn a_design_on_a_trust_path_or_an_existing_test_is_put_to_the_person() {
    // Issue 2504: a .github/ path beside code is refused at escalate, so the .github/ case lists
    // that path alone, the form that still goes to the person.
    for (task, files) in [
        ("x6", &["src/plain.rs", "src/guard.rs"][..]),
        ("x7", &["src/plain.rs", "tests/old.rs"][..]),
        ("x8", &[".github/x.yml"][..]),
    ] {
        let o = org(task);
        o.three_rounds(0, 1);
        let n = note(
            files,
            &["the Major on the missing case: the test adds that case"],
        );
        // Issue 2417: no extra round runs; the call answers `fix-unread` once, and the design
        // goes to the person for its approval.
        let v = o.design(&n).unwrap();
        assert_eq!(v["verdict"], "fix-unread", "{v}");
        assert_eq!(o.started().len(), 3);
        assert_eq!(reviews(&o.other), 3);
        let v = o.escalate_design();
        assert_eq!(v["status"], "escalated", "{v}");
        o.refused_as_today(&n);
    }
}

#[test]
fn an_allowance_of_three_set_by_the_secretary_still_gets_the_extra_round() {
    let o = org("x9");
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    o.call(
        &secretary,
        "review",
        json!({"task": o.task, "kind": "design", "allowed": 3, "reason": "the usual three"}),
    )
    .unwrap();
    o.three_rounds(0, 1);
    o.extra(&fixed(), 0, 0);
}

#[test]
fn the_installed_worker_rules_say_the_extra_round() {
    root();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "each Major's fix as a line under `Fixes:`",
        "makibad runs one extra design round itself",
        "no further design round runs without the person's yes",
    ] {
        assert!(text.contains(phrase), "{phrase:?} is missing");
    }
}
