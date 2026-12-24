//! Declared test of Issue 2788: the screen model gives what a task has cost by role (`roles`:
//! worker, reviews, other) and by review round (`rounds`: mode, round, verdict, the readers' sum
//! and the worker's sum before the round; `since_last_round`: the worker's since the last one),
//! also while the task runs. Each sum says the time of the newest call it counts (`newest_at`), a
//! running round has no readers' sum and says so, and unpriced calls are left out and counted.
//! The numbers are made up.

use makiba::daemon::usage::{PeriodAsk, read_json_in};
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use rusqlite::params;
use serde_json::{Value, json};

const NOW_MS: i64 = 1_795_514_400_000;
const M: i64 = 1_000_000;

struct Org {
    _dir: tempfile::TempDir,
    db: std::path::PathBuf,
    w: StateWriter,
}

fn at(hhmm: &str) -> String {
    format!("2026-12-01T{hhmm}:00.000Z")
}

impl Org {
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute_batch(&format!(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
                 INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, subscribed)
                 VALUES (1, 1, '{}', '{}', 1);",
                at("08:00"),
                at("08:00")
            ))
            .unwrap();
        Org { _dir: dir, db, w }
    }

    fn run(&self, task: &str, status: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status)
                 VALUES (?1, 1, 'B', ?1, ?2)",
                params![task, status],
            )
            .unwrap();
    }

    fn event(&self, kind: &str, time: &str, payload: Value) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO events (kind, actor, occurred_at, payload_json)
                 VALUES (?1, 'makibad', ?2, ?3)",
                params![kind, at(time), payload.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// The start of a round, as the door records it.
    fn start(&self, task: &str, mode: &str, round: i64, time: &str) -> i64 {
        self.event(
            "codex_round_started",
            time,
            json!({"task": task, "mode": mode, "round": round, "ended_recorded": true}),
        )
    }

    fn end(&self, task: &str, mode: &str, started: i64, verdict: &str, time: &str) {
        self.event(
            "codex_round_ended",
            time,
            json!({"task": task, "mode": mode, "started": started, "verdict": verdict,
                   "counted": true}),
        );
    }

    /// One call of `input` tokens; `id` of a reader's call is `review:<start>:<call>`.
    fn call(&self, id: &str, task: &str, role: &str, model: &str, input: i64, time: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO usage_calls (call_id, task_id, role, model, input, output,
                                          cache_write, cache_read, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, ?6)",
                params![id, task, role, model, input, at(time)],
            )
            .unwrap();
    }

    fn model(&self) -> Value {
        let mut status = makiba::status_local::read(&self.db).unwrap();
        status["usage"]["prices"] =
            json!({"m": {"input": 1, "output": 1, "cache_write": 1, "cache_read": 1}});
        screen::model(&status, NOW_MS, &Words::new("en"))["usage"].clone()
    }
}

fn task<'a>(usage: &'a Value, id: &str) -> &'a Value {
    usage["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == id)
        .unwrap_or_else(|| panic!("no task {id} in {usage}"))
}

/// A sum of priced calls: its input tokens, cost and newest call.
fn check(sum: &Value, millions: i64, newest: &str) {
    assert_eq!(sum["input"], json!(millions * M), "{sum}");
    assert_eq!(sum["cost"].as_f64(), Some(millions as f64), "{sum}");
    assert_eq!(sum["newest_at"], json!(at(newest)), "{sum}");
    let words = sum["cost_words"].as_str().unwrap();
    assert!(words.contains("at API prices"), "{words}");
}

/// A running task with a passed design round, a diff round with an unpriced reader and a diff
/// round under way.
fn running() -> Org {
    let o = Org::new();
    o.run("t1", "in_use");
    o.call("w1", "t1", "worker", "m", M, "09:00");
    o.call("s1", "t1", "secretary", "m", 13 * M, "09:30");
    let a = o.start("t1", "design", 1, "10:00");
    o.call(
        &format!("review:{a}:x"),
        "t1",
        "reviewer",
        "m",
        2 * M,
        "10:04",
    );
    o.end("t1", "design", a, "passed", "10:05");
    o.call("w2", "t1", "worker", "m", 3 * M, "10:30");
    let b = o.start("t1", "diff", 1, "11:00");
    // A call the worker makes while a round runs counts before the next one.
    o.call("w3", "t1", "worker", "m", 4 * M, "11:05");
    o.call(
        &format!("review:{b}:x"),
        "t1",
        "reviewer",
        "unpriced",
        5,
        "11:08",
    );
    o.end("t1", "diff", b, "not-established", "11:09");
    o.call("w4", "t1", "worker", "m", 7 * M, "11:30");
    o.start("t1", "diff", 2, "12:00");
    o.call("w5", "t1", "worker", "m", 11 * M, "12:30");
    o
}

#[test]
fn a_running_task_is_split_by_role_and_the_parts_add_up() {
    let u = running().model();
    let t = task(&u, "t1");
    let roles = &t["roles"];
    check(&roles["worker"], 26, "12:30");
    check(&roles["other"], 13, "09:30");
    let reviews = &roles["reviews"];
    assert!(reviews["cost"].is_null(), "{reviews}");
    assert_eq!(reviews["cost_priced"].as_f64(), Some(2.0), "{reviews}");
    assert_eq!(reviews["left_out"]["calls"], json!(1), "{reviews}");
    assert_eq!(reviews["left_out"]["input"], json!(5), "{reviews}");
    assert_eq!(reviews["newest_at"], json!(at("11:08")), "{reviews}");
    for k in ["input", "calls"] {
        let parts: i64 = ["worker", "reviews", "other"]
            .iter()
            .map(|r| roles[r][k].as_i64().unwrap())
            .sum();
        assert_eq!(t[k].as_i64(), Some(parts), "{t}");
    }
    assert_eq!(t["newest_at"], json!(at("12:30")), "{t}");
}

#[test]
fn each_round_gives_the_readers_and_the_worker_before_it() {
    let u = running().model();
    let t = task(&u, "t1");
    let rounds = t["rounds"].as_array().unwrap();
    let head: Vec<_> = rounds
        .iter()
        .map(|r| json!([r["mode"], r["round"], r["verdict"], r["running"]]))
        .collect();
    assert_eq!(
        head,
        [
            json!(["design", 1, "passed", false]),
            json!(["diff", 1, "not-established", false]),
            json!(["diff", 2, null, true]),
        ],
        "{t}"
    );
    check(&rounds[0]["worker"], 1, "09:00");
    check(&rounds[0]["reviews"], 2, "10:04");
    check(&rounds[1]["worker"], 3, "10:30");
    assert!(rounds[1]["reviews"]["cost"].is_null(), "{t}");
    assert_eq!(rounds[1]["reviews"]["left_out"]["calls"], json!(1), "{t}");
    check(&rounds[2]["worker"], 11, "11:30");
    assert!(rounds[2]["reviews"].is_null(), "no sum, not zero: {t}");
    check(&t["since_last_round"], 11, "12:30");
}

#[test]
fn an_open_round_of_a_closed_run_or_of_an_earlier_makibad_is_not_running() {
    let o = Org::new();
    o.run("done", "completed");
    o.call("a", "done", "worker", "m", M, "09:00");
    o.start("done", "diff", 1, "10:00");
    o.run("cut", "in_use");
    o.call("b", "cut", "worker", "m", M, "06:00");
    o.start("cut", "diff", 1, "07:00");
    o.run("plain", "completed");
    o.call("c", "plain", "worker", "m", 2 * M, "09:00");
    let u = o.model();
    for id in ["done", "cut"] {
        let r = &task(&u, id)["rounds"][0];
        assert_eq!(r["running"], json!(false), "{r}");
        assert!(r["reviews"].is_null() && r["verdict"].is_null(), "{r}");
        assert!(task(&u, id)["since_last_round"].is_null(), "{u}");
    }
    let plain = task(&u, "plain");
    assert_eq!(plain["rounds"], json!([]), "{plain}");
    check(&plain["since_last_round"], 2, "09:00");
    assert!(plain["roles"]["reviews"].is_null(), "{plain}");
}

#[test]
fn a_period_lists_the_rounds_it_has_a_call_of_or_that_start_in_it() {
    let o = running();
    let ask = PeriodAsk {
        from: Some(at("11:00")),
        to: Some(at("11:20")),
    };
    let u = read_json_in(o.w.conn(), Some(&ask)).unwrap().unwrap();
    let rounds = u["tasks"][0]["rounds"].as_array().unwrap();
    let listed: Vec<_> = rounds
        .iter()
        .map(|r| json!([r["mode"], r["round"]]))
        .collect();
    // The second diff round started later, but the worker's call before it is of the period.
    assert_eq!(listed, [json!(["diff", 1]), json!(["diff", 2])], "{u}");
}
