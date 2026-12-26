//! Issue 2481 (slice 1 of its cut): each review round records the model calls of its readers in
//! the usage record of Issue 2407 (`usage_calls`), under the round's task, role `reviewer`, by
//! model, and `makiba status --json` `usage.tasks[]` shows them beside the worker's. Each
//! reader's output is read by its own reader in the agent module (`agents::claude_code::
//! print_usage`, `agents::codex::exec_usage`); the round's recording names no format.
//!
//! Built like tests/review_answer_cut.rs: the door in this process on the stand-in base, the
//! readers stand-in scripts named to the door with `Door::with_review_programs`, a stand-in
//! boundary that runs what follows `--`. The worker's own calls come through the usage pass over
//! the fake agent's `.fake-usage/`, as tests/task_usage_2407.rs has them.
//!
//! The Codex line is the one measured on codex-cli 0.178.0 (two runs of one prompt on the
//! person's host, both the same): `input_tokens` 14040 holds the `cached_input_tokens` 10240, so
//! the record's input is 3800; the line gives `cache_write_input_tokens`, which is kept.
//!
//! Migration v16 makes `usage_calls.launch_id` nullable, a call of no launched session: a v15
//! ledger keeps its rows, a v14 one goes through v15 and v16, and a row whose launch is gone
//! leaves the ledger at v15 as it was.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::usage::Pass;
use makiba::db;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key of this process's organization.
const PERSON_KEY: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";

/// The measured `turn.completed` line of codex-cli 0.178.0.
const CODEX_TURN: &str = r#"{"type":"turn.completed","usage":{"input_tokens":14040,"cached_input_tokens":10240,"cache_write_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":0}}"#;

/// A codex stand-in that reads the diff, answers, and reports the measured turn.
const OTHER_READS: &str = r#"printf '%s\n' '{"type":"thread.started","thread_id":"t"}'
printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
printf '%s\n' 'CODEX_TURN'"#;

/// A codex stand-in that fails before it reads anything: the fresh session reads instead.
const OTHER_FAILS: &str = "exit 1";

/// A fresh session that reads the diff and answers in two messages: `m1` is printed on two lines
/// (output 3, then 5), `m2` on one; the result line's total is no call.
const SAME_READS: &str = r#"cat > /dev/null
printf '%s\n' '{"type":"system","subtype":"init","model":"claude-test"}'
printf '%s\n' '{"type":"assistant","message":{"id":"m1","model":"claude-test","usage":{"input_tokens":10,"output_tokens":3,"cache_creation_input_tokens":20,"cache_read_input_tokens":30},"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"assistant","message":{"id":"m1","model":"claude-test","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":20,"cache_read_input_tokens":30},"content":[{"type":"text","text":"Read it."}]}}'
printf '%s\n' '{"type":"assistant","message":{"id":"m2","model":"claude-test","usage":{"input_tokens":1,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":40},"content":[{"type":"text","text":"FINDINGS: blocker=0 major=0 minor=0"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0","usage":{"input_tokens":999,"output_tokens":999}}'"#;

/// A fresh session cut short: it prints one call, then ends by a signal before it answers.
const SAME_CUT: &str = r#"cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"id":"m9","model":"claude-test","usage":{"input_tokens":4,"output_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":8},"content":[{"type":"text","text":"Looking."}]}}'
kill -9 $$"#;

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
        git(
            root.as_path(),
            &["init", "-q", "--bare", &origin.to_string_lossy()],
        );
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

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: it answers `login status` with 0, and else runs `body`.
fn stand_in(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    db: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, its worker launched
/// with the fake agent, the worker's key, and the stand-in readers.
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
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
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
            "INSERT INTO run_launch (run_id, role, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 'worker', ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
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
    stand_in(&other, OTHER_FAILS);
    stand_in(&same, SAME_READS);
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        db,
        worktree,
        door,
        worker,
        other,
        same,
    }
}

impl Org {
    /// One diff round on a new commit of `file`: its answer.
    fn round(&self, file: &str) -> Value {
        std::fs::write(self.worktree.join(file), format!("{file}\n")).unwrap();
        git(&self.worktree, &["add", file]);
        git(&self.worktree, &["commit", "-q", "-m", file]);
        let r: Response = self.door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "diff"}),
            None,
            true,
        );
        r.unwrap_or_else(|e| panic!("the round was refused: {e:?}"))
    }

    /// The worker's own call `w1` (input 100, output 1, cache write 0, cache read 0), recorded by
    /// the usage pass through the fake agent.
    fn worker_call(&self) {
        let dir = self.worktree.join(".fake-usage");
        std::fs::create_dir_all(&dir).unwrap();
        let line = json!({
            "type": "assistant",
            "timestamp": "2026-12-20T10:00:00.000Z",
            "message": {"id": "w1", "model": "worker-model", "content": [],
                        "usage": {"input_tokens": 100, "output_tokens": 1,
                                  "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}},
        });
        std::fs::write(dir.join("s.jsonl"), format!("{line}\n")).unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        Pass::new().every_zero().run(&w).unwrap();
    }

    fn usage(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()["usage"].clone()
    }
}

fn task<'a>(usage: &'a Value, task: &str) -> &'a Value {
    usage["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no usage.tasks in {usage}"))
        .iter()
        .find(|t| t["task_id"] == task)
        .unwrap_or_else(|| panic!("no task {task} in {usage}"))
}

fn row<'a>(part: &'a Value, role: &str, model: &str) -> &'a Value {
    part["by_role"]
        .as_array()
        .unwrap_or_else(|| panic!("no by_role in {part}"))
        .iter()
        .find(|r| r["role"] == role && r["model"] == model)
        .unwrap_or_else(|| panic!("no {role} {model} row in {part}"))
}

/// input, output, cache write, cache read, calls.
fn sums(v: &Value) -> [Value; 5] {
    [
        v["input"].clone(),
        v["output"].clone(),
        v["cache_write"].clone(),
        v["cache_read"].clone(),
        v["calls"].clone(),
    ]
}

/// 1. A round read by the fresh session records its calls under the task, role `reviewer`, by the
///    stream's model, beside the worker's: one message printed twice counts once with its larger
///    counts, and the result's total is not counted.
#[test]
fn a_same_model_rounds_calls_are_kept_beside_the_workers() {
    let o = org("u1");
    let v = o.round("a.txt");
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    o.worker_call();
    let usage = o.usage();
    let t = task(&usage, "u1");
    assert_eq!(
        sums(row(t, "reviewer", "claude-test")),
        [json!(11), json!(7), json!(20), json!(70), json!(2)]
    );
    assert_eq!(row(t, "reviewer", "claude-test")["unknown"], json!([]));
    assert_eq!(
        sums(row(t, "worker", "worker-model")),
        [json!(100), json!(1), json!(0), json!(0), json!(1)]
    );
    assert_eq!(
        sums(t),
        [json!(111), json!(8), json!(20), json!(70), json!(3)]
    );
    assert_eq!(
        usage["overhead"],
        Value::Null,
        "nothing is overhead: {usage}"
    );
}

/// 2. A round read by Codex records its completed turn: the cached part out of the input, the
///    cache write the line gives, the model unknown (the stream and the run name none).
#[test]
fn a_codex_rounds_turn_is_kept_with_the_cached_part_out_of_its_input() {
    let o = org("u2");
    stand_in(&o.other, &OTHER_READS.replace("CODEX_TURN", CODEX_TURN));
    let v = o.round("a.txt");
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    let usage = o.usage();
    let t = task(&usage, "u2");
    let r = row(t, "reviewer", "unknown");
    assert_eq!(
        sums(r),
        [json!(3800), json!(5), json!(0), json!(10240), json!(1)]
    );
    assert_eq!(r["unknown"], json!([]));
}

/// 3. A round whose reader is cut short records what its stream printed before the cut: the cut
///    pass is run once more, and each run's call is kept.
#[test]
fn a_cut_round_keeps_what_its_reader_printed_before_the_cut() {
    let o = org("u3");
    stand_in(&o.same, SAME_CUT);
    let v = o.round("a.txt");
    assert_eq!(v["cut"], json!(true), "{v}");
    assert_eq!(v["attempts"], json!(2), "{v}");
    let usage = o.usage();
    assert_eq!(
        sums(row(task(&usage, "u3"), "reviewer", "claude-test")),
        [json!(8), json!(2), json!(4), json!(16), json!(2)]
    );
}

/// 4. Two rounds of one task are two rounds' calls: the same message id in each counts in each.
#[test]
fn each_round_of_a_task_adds_its_own_calls() {
    let o = org("u4");
    o.round("a.txt");
    o.round("b.txt");
    let usage = o.usage();
    assert_eq!(
        row(task(&usage, "u4"), "reviewer", "claude-test")["calls"],
        json!(4)
    );
}

/// The v15 shape of `usage_calls`, as migration v15 made it.
const V15_USAGE_CALLS: &str = "CREATE TABLE usage_calls (
  call_id     TEXT PRIMARY KEY,
  launch_id   INTEGER NOT NULL REFERENCES run_launch(id) ON DELETE CASCADE,
  task_id     TEXT,
  role        TEXT NOT NULL,
  model       TEXT NOT NULL,
  input       INTEGER,
  output      INTEGER,
  cache_write INTEGER,
  cache_read  INTEGER,
  at          TEXT NOT NULL
);
CREATE INDEX idx_usage_calls_task ON usage_calls(task_id);";

/// A ledger brought to the newest version, then taken back to v15: `usage_calls` in its v15 shape,
/// version 16 not recorded, one project, run and launch.
fn v15_ledger() -> Connection {
    let mut conn = db::open_in_memory().unwrap();
    db::migrate(&mut conn).unwrap();
    conn.execute_batch(&format!(
        "DROP TABLE usage_calls;
         {V15_USAGE_CALLS}
         DELETE FROM schema_migrations WHERE version >= 16;
         INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
         INSERT INTO runs (id, task_id, project_id, pattern, title) VALUES (1, 't1', 1, 'B', 't');
         INSERT INTO run_launch (id, run_id, role, spawn_id, agent, brief, worktree, stage)
         VALUES (1, 1, 'worker', 's1', 'fake', 'b', '/w', 'verified');"
    ))
    .unwrap();
    conn
}

fn n(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// 5. A v15 ledger is brought to v16 with its rows kept, and then takes a call of no launch.
#[test]
fn a_v15_ledger_keeps_its_calls_and_takes_a_call_of_no_launch() {
    let mut conn = v15_ledger();
    conn.execute_batch(
        "INSERT INTO usage_calls (call_id, launch_id, task_id, role, model, input, output,
                                  cache_write, cache_read, at)
         VALUES ('c1', 1, 't1', 'worker', 'm', 1, 2, NULL, 4, 'T');",
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO usage_calls (call_id, task_id, role, model, at)
             VALUES ('x', 't1', 'reviewer', 'm', 'T')",
            [],
        )
        .is_err(),
        "v15 takes no call of no launch"
    );
    db::migrate(&mut conn).unwrap();
    assert_eq!(n(&conn, "SELECT MAX(version) FROM schema_migrations"), 17);
    let kept: (
        String,
        i64,
        String,
        String,
        String,
        i64,
        i64,
        Option<i64>,
        i64,
        String,
    ) = conn
        .query_row(
            "SELECT call_id, launch_id, task_id, role, model, input, output, cache_write,
                    cache_read, at FROM usage_calls",
            [],
            |r| r.try_into(),
        )
        .unwrap();
    assert_eq!(
        kept,
        (
            "c1".into(),
            1,
            "t1".into(),
            "worker".into(),
            "m".into(),
            1,
            2,
            None,
            4,
            "T".into()
        )
    );
    conn.execute(
        "INSERT INTO usage_calls (call_id, task_id, role, model, at)
         VALUES ('r1', 't1', 'reviewer', 'm', 'T')",
        [],
    )
    .unwrap();
    assert_eq!(
        n(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_usage_calls_task'"
        ),
        1
    );
    assert_eq!(n(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(n(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    // A launch's calls still go with it; a call of no launch stays.
    conn.execute("DELETE FROM run_launch WHERE id = 1", [])
        .unwrap();
    assert_eq!(n(&conn, "SELECT COUNT(*) FROM usage_calls"), 1);
    assert_eq!(
        n(
            &conn,
            "SELECT COUNT(*) FROM usage_calls WHERE call_id = 'r1'"
        ),
        1
    );
}

/// 6. A v14 ledger (v15 not yet applied) is brought through v15 and v16.
#[test]
fn a_v14_ledger_is_brought_through_v15_and_v16() {
    let mut conn = v15_ledger();
    conn.execute_batch(
        "DROP TABLE usage_reads;
         DROP TABLE usage_calls;
         DROP TABLE usage_folders;
         DELETE FROM schema_migrations WHERE version >= 15;",
    )
    .unwrap();
    db::migrate(&mut conn).unwrap();
    assert_eq!(n(&conn, "SELECT MAX(version) FROM schema_migrations"), 17);
    conn.execute(
        "INSERT INTO usage_calls (call_id, task_id, role, model, at)
         VALUES ('r1', 't1', 'reviewer', 'm', 'T')",
        [],
    )
    .unwrap();
    assert_eq!(n(&conn, "SELECT COUNT(*) FROM runs"), 1);
}

/// 7. A v15 ledger with a call whose launch is gone is left at v15 as it was: nothing changed, no
///    transaction open, foreign keys on.
#[test]
fn a_call_whose_launch_is_gone_leaves_the_ledger_at_v15() {
    let mut conn = v15_ledger();
    conn.pragma_update(None, "foreign_keys", false).unwrap();
    conn.execute_batch(
        "INSERT INTO usage_calls (call_id, launch_id, task_id, role, model, at)
         VALUES ('gone', 99, 't1', 'worker', 'm', 'T');",
    )
    .unwrap();
    assert!(db::migrate(&mut conn).is_err());
    assert!(conn.is_autocommit());
    assert_eq!(n(&conn, "SELECT MAX(version) FROM schema_migrations"), 15);
    assert_eq!(n(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(
        n(
            &conn,
            "SELECT COUNT(*) FROM usage_calls WHERE call_id = 'gone'"
        ),
        1
    );
    assert!(
        conn.execute(
            "INSERT INTO usage_calls (call_id, task_id, role, model, at)
             VALUES ('x', 't1', 'reviewer', 'm', 'T')",
            [],
        )
        .is_err(),
        "still the v15 table"
    );
}
