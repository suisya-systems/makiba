//! Issue 2407 (slice A): makibad records the tokens of the sessions it launches, one row per model
//! call, read through the launch's agent (`Agent::usage_files`, `Agent::usage_calls`), and
//! `makiba status --json` carries the sums per task by role and model, with the secretary's and
//! the curator's under `overhead`. The fake agent keeps its calls in `<folder>/.fake-usage/`, in
//! Claude Code's transcript shape.

use makiba::daemon::usage::Pass;
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

struct Org {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    w: StateWriter,
}

fn org() -> Org {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let db = root.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.conn()
        .execute(
            "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p')",
            [],
        )
        .unwrap();
    Org {
        _dir: dir,
        root,
        db,
        w,
    }
}

impl Org {
    /// A run of task `task` in `status`, its id.
    fn run(&self, task: &str, status: &str) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES (?1, 1, 'B', ?1, ?2)",
                rusqlite::params![task, status],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    fn set_status(&self, run: i64, status: &str) {
        self.w
            .conn()
            .execute(
                "UPDATE runs SET status = ?2 WHERE id = ?1",
                rusqlite::params![run, status],
            )
            .unwrap();
    }

    /// A launch of `role` (of `run`, or none) with `agent`, in the folder `name` under the root.
    fn launch(&self, run: Option<i64>, role: &str, agent: &str, name: &str) -> PathBuf {
        let folder = self.root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let spawn = format!("{name}-{}", self.count("SELECT COUNT(*) FROM run_launch"));
        self.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage)
                 VALUES (?1, ?2, ?3, ?4, 'b', ?5, 'verified')",
                rusqlite::params![run, role, spawn, agent, folder.display().to_string()],
            )
            .unwrap();
        folder
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn settled(&self, folder: &Path) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT settled_at IS NOT NULL FROM usage_folders WHERE worktree = ?1",
                [folder.display().to_string()],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn usage(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()["usage"].clone()
    }
}

/// A pass with no wait between passes, no quiet time, and the default caps.
fn pass() -> Pass {
    Pass::new().every_zero()
}

/// One assistant line of a call, as Claude Code writes it; a `None` count is left out.
fn call(id: &str, model: &str, counts: [Option<u64>; 4], side: bool) -> String {
    let mut usage = serde_json::Map::new();
    for (key, n) in [
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .iter()
    .zip(counts)
    {
        if let Some(n) = n {
            usage.insert(key.to_string(), json!(n));
        }
    }
    json!({
        "type": "assistant",
        "isSidechain": side,
        "timestamp": "2026-12-20T10:00:00.000Z",
        "message": {"id": id, "model": model, "usage": usage, "content": []},
    })
    .to_string()
}

fn all(i: u64, o: u64, w: u64, r: u64) -> [Option<u64>; 4] {
    [Some(i), Some(o), Some(w), Some(r)]
}

/// Append `lines` to the fake agent's file `name` of `folder`, each ending in a newline.
fn append(folder: &Path, name: &str, lines: &[String]) {
    let path = folder.join(".fake-usage").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

fn append_raw(folder: &Path, name: &str, bytes: &str) {
    let path = folder.join(".fake-usage").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    f.write_all(bytes.as_bytes()).unwrap();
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
        .unwrap()
        .iter()
        .find(|r| r["role"] == role && r["model"] == model)
        .unwrap_or_else(|| panic!("no {role} {model} row in {part}"))
}

fn sums(v: &Value) -> [Value; 5] {
    [
        v["input"].clone(),
        v["output"].clone(),
        v["cache_write"].clone(),
        v["cache_read"].clone(),
        v["calls"].clone(),
    ]
}

#[test]
fn a_tasks_four_sums_are_kept_by_role_and_model() {
    let o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s1.jsonl",
        &[
            call("a", "m-one", all(10, 20, 30, 40), false),
            call("b", "m-two", all(1, 2, 3, 4), false),
            call("c", "m-one", all(5, 5, 5, 5), false),
        ],
    );
    pass().run(&o.w).unwrap();
    let usage = o.usage();
    let t = task(&usage, "t1");
    assert_eq!(
        sums(row(t, "worker", "m-one")),
        [json!(15), json!(25), json!(35), json!(45), json!(2)]
    );
    assert_eq!(
        sums(row(t, "worker", "m-two")),
        [json!(1), json!(2), json!(3), json!(4), json!(1)]
    );
    assert_eq!(
        sums(t),
        [json!(16), json!(27), json!(38), json!(49), json!(3)]
    );
    assert_eq!(t["unknown"], json!([]));
}

#[test]
fn a_call_written_on_several_lines_counts_once_with_its_larger_counts() {
    let o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s1.jsonl",
        &[
            call("d", "m", all(1, 1, 0, 7), false),
            call("d", "m", all(1, 9, 0, 7), false),
            // A count missing on one line and reported on another keeps the reported one,
            // either way round.
            call("e", "m", [Some(2), Some(2), Some(0), None], false),
            call("e", "m", all(2, 2, 0, 5), false),
            call("f", "m", all(3, 3, 0, 6), false),
            call("f", "m", [Some(3), Some(3), Some(0), None], false),
        ],
    );
    pass().run(&o.w).unwrap();
    let usage = o.usage();
    let t = task(&usage, "t1");
    assert_eq!(
        sums(row(t, "worker", "m")),
        [json!(6), json!(14), json!(0), json!(18), json!(3)]
    );
    assert_eq!(t["unknown"], json!([]));
}

#[test]
fn a_side_chain_call_also_in_a_subagent_file_counts_once() {
    let o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s1.jsonl",
        &[
            call("main", "m", all(1, 1, 1, 1), false),
            call("sub", "m", all(2, 2, 2, 2), true),
        ],
    );
    append(
        &folder,
        "s1/subagents/agent-x.jsonl",
        &[
            call("sub", "m", all(2, 2, 2, 2), true),
            call("sub2", "m", all(4, 4, 4, 4), true),
        ],
    );
    pass().run(&o.w).unwrap();
    let usage = o.usage();
    assert_eq!(
        sums(row(task(&usage, "t1"), "worker", "m")),
        [json!(7), json!(7), json!(7), json!(7), json!(3)]
    );
}

#[test]
fn the_secretarys_and_the_curators_calls_are_overhead_under_their_own_key() {
    let o = org();
    let run = o.run("t1", "in_use");
    let worker = o.launch(Some(run), "worker", "fake", "w1");
    let secretary = o.launch(None, "secretary", "fake", "secretary");
    let curator = o.launch(None, "curator", "fake", "curator");
    append(
        &worker,
        "s.jsonl",
        &[call("w", "m", all(1, 0, 0, 0), false)],
    );
    append(
        &secretary,
        "s.jsonl",
        &[call("s", "m", all(10, 0, 0, 0), false)],
    );
    append(
        &curator,
        "s.jsonl",
        &[call("c", "m", all(100, 0, 0, 0), false)],
    );
    pass().run(&o.w).unwrap();
    let usage = o.usage();
    let overhead = &usage["overhead"];
    assert_eq!(row(overhead, "secretary", "m")["input"], json!(10));
    assert_eq!(row(overhead, "curator", "m")["input"], json!(100));
    assert_eq!(overhead["input"], json!(110));
    let tasks = usage["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "only the worker's task: {usage}");
    assert_eq!(task(&usage, "t1")["input"], json!(1));
}

#[test]
fn a_later_pass_reads_on_where_the_last_one_stopped() {
    let o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s.jsonl",
        &[call("a", "m", all(1, 1, 1, 1), false)],
    );
    let mut p = pass();
    p.run(&o.w).unwrap();
    append(
        &folder,
        "s.jsonl",
        &[call("b", "m", all(2, 2, 2, 2), false)],
    );
    // A line cut at the end is not read until it is whole.
    let cut = call("c", "m", all(4, 4, 4, 4), false);
    append_raw(&folder, "s.jsonl", &cut[..cut.len() / 2]);
    p.run(&o.w).unwrap();
    assert_eq!(
        sums(task(&o.usage(), "t1")),
        [json!(3), json!(3), json!(3), json!(3), json!(2)]
    );
    p.run(&o.w).unwrap();
    assert_eq!(task(&o.usage(), "t1")["calls"], json!(2));
    append_raw(&folder, "s.jsonl", &format!("{}\n", &cut[cut.len() / 2..]));
    p.run(&o.w).unwrap();
    assert_eq!(
        sums(task(&o.usage(), "t1")),
        [json!(7), json!(7), json!(7), json!(7), json!(3)]
    );
}

#[test]
fn a_kind_no_call_reported_is_named_unknown() {
    let o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s.jsonl",
        &[
            call("a", "m", [Some(1), Some(1), None, Some(1)], false),
            call("b", "m", all(1, 1, 1, 1), false),
        ],
    );
    pass().run(&o.w).unwrap();
    let usage = o.usage();
    let t = task(&usage, "t1");
    assert_eq!(t["unknown"], json!(["cache_write"]));
    assert_eq!(row(t, "worker", "m")["unknown"], json!(["cache_write"]));
    assert_eq!(t["cache_write"], json!(1));
}

#[test]
fn an_agent_with_no_usage_reader_records_nothing() {
    let o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "no-such-agent", "w1");
    append(
        &folder,
        "s.jsonl",
        &[call("a", "m", all(1, 1, 1, 1), false)],
    );
    pass().run(&o.w).unwrap();
    assert_eq!(o.count("SELECT COUNT(*) FROM usage_calls"), 0);
    assert_eq!(
        o.usage(),
        Value::Null,
        "usage is absent when nothing is recorded"
    );
}

#[test]
fn a_folder_settles_after_its_run_closes_and_is_read_again_when_launched_again() {
    let o = org();
    // A run that closed before any pass is still read, then settles.
    let early = o.run("t-early", "completed");
    let early_folder = o.launch(Some(early), "worker", "fake", "w-early");
    append(
        &early_folder,
        "s.jsonl",
        &[call("e", "m", all(1, 1, 1, 1), false)],
    );
    // A run read while open settles at a pass after its close where nothing grew.
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s.jsonl",
        &[call("a", "m", all(1, 1, 1, 1), false)],
    );
    let mut p = pass();
    p.run(&o.w).unwrap();
    assert_eq!(task(&o.usage(), "t-early")["calls"], json!(1));
    assert!(o.settled(&early_folder));
    assert!(!o.settled(&folder));
    o.set_status(run, "completed");
    p.run(&o.w).unwrap();
    assert!(o.settled(&folder));
    // A settled folder's later lines are not read...
    append(
        &folder,
        "s.jsonl",
        &[call("b", "m", all(2, 2, 2, 2), false)],
    );
    p.run(&o.w).unwrap();
    assert_eq!(task(&o.usage(), "t1")["calls"], json!(1));
    // ...until its run is launched again.
    o.set_status(run, "in_use");
    o.launch(Some(run), "worker", "fake", "w1");
    p.run(&o.w).unwrap();
    assert!(!o.settled(&folder));
    assert_eq!(task(&o.usage(), "t1")["calls"], json!(2));
}

#[test]
fn a_file_over_the_budgets_and_an_over_long_line_are_read_across_passes() {
    let o = org();
    let run = o.run("t1", "completed");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    let first = call("a", "m", all(1, 1, 1, 1), false);
    let long = json!({"type": "user", "pad": "x".repeat(3000)}).to_string();
    let after = call("b", "m", all(2, 2, 2, 2), false);
    append(&folder, "s.jsonl", &[first.clone(), long, after.clone()]);
    // The line cap and the per-file budget are far below the file; each pass reads one chunk.
    let line_cap = first.len() + 100;
    let mut p = pass().caps(line_cap, line_cap + 50, 100_000);
    p.run(&o.w).unwrap();
    assert_eq!(task(&o.usage(), "t1")["calls"], json!(1));
    assert!(!o.settled(&folder));
    for _ in 0..20 {
        p.run(&o.w).unwrap();
    }
    assert_eq!(
        sums(task(&o.usage(), "t1")),
        [json!(3), json!(3), json!(3), json!(3), json!(2)]
    );
    assert_eq!(o.count("SELECT skipped FROM usage_reads"), 1);
    assert!(
        o.settled(&folder),
        "the whole file was read, then it settled"
    );
}

/// The SQLite virtual machine steps of one pass.
fn steps(o: &mut Org, p: &mut Pass) -> u64 {
    let count = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&count);
    o.w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    p.run(&o.w).unwrap();
    o.w.conn_mut()
        .progress_handler(1, None::<fn() -> bool>)
        .unwrap();
    count.load(Ordering::Relaxed)
}

fn closed_runs(o: &Org, from: usize, to: usize) {
    for i in from..to {
        let run = o.run(&format!("old-{i}"), "completed");
        o.launch(Some(run), "worker", "fake", &format!("old-{i}"));
    }
}

#[test]
fn a_pass_costs_the_same_whatever_the_settled_history() {
    let mut o = org();
    let run = o.run("t1", "in_use");
    let folder = o.launch(Some(run), "worker", "fake", "w1");
    append(
        &folder,
        "s.jsonl",
        &[call("a", "m", all(1, 1, 1, 1), false)],
    );
    let mut p = pass();
    closed_runs(&o, 0, 10);
    p.run(&o.w).unwrap();
    let small = steps(&mut o, &mut p);
    closed_runs(&o, 10, 1000);
    p.run(&o.w).unwrap();
    assert_eq!(
        o.count("SELECT COUNT(*) FROM usage_folders WHERE settled_at IS NOT NULL"),
        1000
    );
    let large = steps(&mut o, &mut p);
    assert_eq!(small, large, "a pass's steps grew with the settled history");
}

#[test]
fn a_v14_ledger_is_brought_to_v15_with_its_rows_kept() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    {
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
                 DROP TABLE usage_reads;
                 DROP TABLE usage_calls;
                 DROP TABLE usage_folders;
                 DELETE FROM schema_migrations WHERE version >= 15;",
            )
            .unwrap();
    }
    let w = StateWriter::open(&db).unwrap();
    let n = |sql: &str| -> i64 { w.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT MAX(version) FROM schema_migrations"), 16);
    assert_eq!(n("SELECT COUNT(*) FROM projects"), 1);
    for table in ["usage_calls", "usage_folders", "usage_reads"] {
        assert_eq!(
            n(&format!(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '{table}'"
            )),
            1,
            "{table}"
        );
    }
}
