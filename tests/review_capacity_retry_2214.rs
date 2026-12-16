//! Issue 2214: a review round whose reader fails because its model is at capacity (or is
//! reconnecting, or overloaded) is retried with backoff inside the round, before it answers. A
//! reader that answers "at capacity" once and then passes gives a passed round with no stop. When
//! the reader is still unavailable after the retries, the answer is the verdict `unavailable`,
//! distinct from `not-established`, and the round is not counted: not against the allowance, not
//! as a read of its head (Issue 1029), and not as the extra design round (Issue 1760).
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the readers are stand-in scripts this test writes (the shape of
//! tests/design_extra_round_1760.rs). The waits between attempts are cut to a few milliseconds
//! through `Door::with_review_waits`; nothing else waits on a clock.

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
use std::time::Duration;

/// The person key's content.
const PERSON_KEY: &str = "7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";

/// The waits between attempts in this test: three retries, as the default has.
const WAITS: [Duration; 3] = [Duration::from_millis(5); 3];

/// The codex reconnect notice seen in r217-2209.
const AT_CAPACITY: &str =
    "Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)";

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
/// naming `src/guard.rs`, so that a design on another file can get the extra round.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::write(repo.join(".github/trust-paths"), "src/guard.rs\n").unwrap();
        git(&repo, &["add", "file.txt", ".github/trust-paths"]);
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

/// The "other" stand-in (codex). While `<self>.fail` holds a number above 0 it lowers it and
/// fails as codex does at capacity: the reconnect notice as an `error` event, exit 1. With
/// `<self>.broken` there it fails for another cause. Else it reads the diff and the design note
/// and answers with the findings kept beside it, none by default.
const OTHER: &str = r#"n=$(cat "$0.fail" 2>/dev/null || echo 0)
if [ "$n" -gt 0 ]; then
  echo $((n - 1)) > "$0.fail"
  printf '%s\n' '{"type":"turn.started"}'
  printf '%s\n' '{"type":"error","message":"Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)"}'
  exit 1
fi
if [ -e "$0.broken" ]; then echo 'some other failure' >&2; exit 1; fi
printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
found=$(cat "$0.findings" 2>/dev/null || echo 'blocker=0 major=0 minor=0')
printf '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: %s"}}\n' "$found""#;

/// The "same" stand-in (the fresh session). While `<self>.fail` holds a number above 0 it lowers
/// it and fails as claude does when overloaded: with `<self>.how` holding `stderr`, an error result
/// with no text and the capacity message on stderr; else an error result whose text is the API's
/// 529. Else it reads the diff and answers.
const SAME: &str = r#"cat > /dev/null
n=$(cat "$0.fail" 2>/dev/null || echo 0)
if [ "$n" -gt 0 ]; then
  echo $((n - 1)) > "$0.fail"
  if [ "$(cat "$0.how" 2>/dev/null)" = stderr ]; then
    printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"result":""}'
    echo 'Selected model is at capacity. Please try a different model.' >&2
  else
    printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"API Error: 529 {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}"}'
  fi
  exit 1
fi
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// The body every design note here starts with: long enough to be a design.
const BODY: &str = "# Design\nAdd one plain source file that answers the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\n";

/// A design note on `src/plain.rs`, with `fixes` stated under `Fixes:` when there are any.
fn note(fixes: &[&str]) -> String {
    let mut n = BODY.to_string();
    if !fixes.is_empty() {
        n.push_str("Fixes:\n");
        for f in fixes {
            n.push_str(&format!("- {f}\n"));
        }
        n.push('\n');
    }
    n.push_str("Files:\n- src/plain.rs\n");
    n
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

/// A stand-in program at `path`: it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>` and the worker's
/// key. The other reader logs in when `other_logged_in`; the same model's program is there only
/// when `with_same`.
fn org(task: &str, other_logged_in: bool, with_same: bool) -> Org {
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
    stand_in(&other, if other_logged_in { 0 } else { 1 }, OTHER);
    if with_same {
        stand_in(&same, 0, SAME);
    }
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state))
    .with_review_waits(WAITS.to_vec());
    let o = Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
        same,
    };
    o.commit("a.txt");
    o
}

fn denied(r: &Response) -> String {
    match r {
        Err(e) if e.kind == ErrorKind::Conflict => e.message.clone(),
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

    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
    }

    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    fn diff(&self) -> Response {
        self.review(json!({"kind": "diff"}))
    }

    fn design(&self, note: &str) -> Response {
        self.review(json!({"kind": "design", "note": note}))
    }

    /// The next `n` calls of the reader at `path` fail at capacity.
    fn fail(path: &Path, n: u32) {
        std::fs::write(path.with_extension("fail"), format!("{n}\n")).unwrap();
    }

    fn findings(&self, blocker: u32, major: u32) {
        std::fs::write(
            self.other.with_extension("findings"),
            format!("blocker={blocker} major={major} minor=0"),
        )
        .unwrap();
    }

    /// The (id, payload) of the task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT id, payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, self.task.as_str()], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
        .map(|r| {
            let (id, p) = r.unwrap();
            (id, serde_json::from_str(&p).unwrap())
        })
        .collect()
    }
}

/// 1. Codex, the only reader, answers at capacity once and then passes: the round passes, read
///    by codex, in two attempts, with no stop.
#[test]
fn a_reader_at_capacity_once_is_retried_and_passes() {
    let o = org("cr1", true, false);
    Org::fail(&o.other, 1);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(v["attempts"], 2, "{v}");
    assert!(o.events("codex_round_unavailable").is_empty());
}

/// 2. The fresh session, the only reader, is overloaded once and then passes: the overload said
///    in its error result's text, and the capacity said on stderr under an empty error result.
#[test]
fn the_fresh_session_at_capacity_once_is_retried_and_passes() {
    for (task, how) in [("cr2a", "result"), ("cr2b", "stderr")] {
        let o = org(task, false, true);
        std::fs::write(o.same.with_extension("how"), how).unwrap();
        Org::fail(&o.same, 1);
        let v = o.diff().unwrap();
        assert_eq!(v["verdict"], "passed", "{how}: {v}");
        assert_eq!(v["reader"], "fresh-session", "{how}: {v}");
        assert_eq!(v["attempts"], 2, "{how}: {v}");
    }
}

/// 3. A reader still at capacity after the retries: the answer is `unavailable`, not counted, and
///    recorded against its round; the next round, diff or design, has the same number.
#[test]
fn a_reader_still_at_capacity_is_unavailable_and_not_counted() {
    let o = org("cr3", true, false);
    Org::fail(&o.other, 100);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "unavailable", "{v}");
    assert_eq!(v["counted"], false, "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(v["attempts"], WAITS.len() + 1, "{v}");
    assert_eq!(v["reason"], AT_CAPACITY, "{v}");
    let started = o.events("codex_round_started");
    let gone = o.events("codex_round_unavailable");
    assert_eq!(started.len(), 1, "{started:?}");
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert_eq!(gone[0].1["reason"], AT_CAPACITY, "{gone:?}");
    assert_eq!(gone[0].1["started"], started[0].0, "{gone:?}");
    assert_eq!(gone[0].1["mode"], "diff", "{gone:?}");
    Org::fail(&o.other, 0);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert!(v.get("counted").is_none_or(|c| c != false), "{v}");
    // A design round.
    Org::fail(&o.other, 100);
    let v = o.design(&note(&[])).unwrap();
    assert_eq!(v["verdict"], "unavailable", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    Org::fail(&o.other, 0);
    let v = o.design(&note(&[])).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(o.events("codex_round_unavailable").len(), 2);
}

/// 4. A failure that is not the model's capacity is answered as before: not established, in one
///    attempt, and counted.
#[test]
fn an_unread_failure_is_still_not_established() {
    let o = org("cr4", true, false);
    std::fs::write(o.other.with_extension("broken"), "").unwrap();
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["attempts"], 1, "{v}");
    assert!(o.events("codex_round_unavailable").is_empty());
    std::fs::remove_file(o.other.with_extension("broken")).unwrap();
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 2, "{v}");
}

/// 5. Past the allowance, a new head's one round (Issue 1029) that comes back unavailable leaves
///    that head unread: it is run again, and only after a counted round is the next denied.
#[test]
fn an_unavailable_round_past_the_allowance_keeps_the_unread_heads_round() {
    let o = org("cr5", true, false);
    for (round, name) in [(1, "b.txt"), (2, "c.txt"), (3, "d.txt")] {
        if round > 1 {
            o.commit(name);
        }
        let v = o.diff().unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], round, "{v}");
    }
    o.commit("e.txt");
    Org::fail(&o.other, 100);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "unavailable", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    Org::fail(&o.other, 0);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    let m = denied(&o.diff());
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
}

/// 6. An extra design round makibad runs itself (Issue 1760) that comes back unavailable leaves
///    the extra round: the next call runs it again; after that counted round, none runs.
#[test]
fn an_unavailable_extra_design_round_leaves_the_extra_round() {
    let o = org("cr6", true, false);
    o.findings(0, 1);
    for round in 1..=3 {
        let v = o.design(&note(&[])).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], round, "{v}");
    }
    let fixed = note(&["the Major on the missing case: the test adds that case"]);
    o.findings(0, 0);
    Org::fail(&o.other, 100);
    let v = o.design(&fixed).unwrap();
    assert_eq!(v["verdict"], "unavailable", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    assert!(v["extra"].is_string(), "{v}");
    Org::fail(&o.other, 0);
    let v = o.design(&fixed).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    assert!(v["extra"].is_string(), "{v}");
    let m = denied(&o.design(&fixed));
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
}
