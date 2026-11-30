//! Issue 699: what the holders cost. `makiba holder-cost --from <id> --to <id> [--json]` reads
//! the events of a span through the read surface of `makiba events --json` and gives, per landed
//! pull request, the requests made with the person key for its task by verb and their median;
//! the runs closed `abandoned` or with a limit whose pull request landed; and the pull requests
//! that landed by a signed approval. A count the events cannot give is unknown, with the record
//! that is missing named; it is never estimated.
//!
//! No `makibad` runs here: the ledger is written with `StateWriter`, and the person's requests go
//! through an in-process door (stub base), so the report reads the door's own `command_received`.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const REPO: &str = "acme/widget";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Org {
    fn new() -> (Org, StateWriter) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("config/gate.key"), "gate-key-699\n").unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        (Org { _tmp: tmp, root }, w)
    }

    fn db(&self) -> PathBuf {
        self.root.join("state/state.db")
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The report over `from..=to`, as JSON, and that it exited 0.
    fn report(&self, from: i64, to: i64) -> Value {
        let (f, t) = (from.to_string(), to.to_string());
        let out = self.cli(&["holder-cost", "--from", &f, "--to", &t, "--json"]);
        assert!(
            out.status.success(),
            "makiba holder-cost failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "makiba holder-cost printed no JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    /// The report over `from..=to` as text, and that it exited 0.
    fn text(&self, from: i64, to: i64) -> String {
        let (f, t) = (from.to_string(), to.to_string());
        let out = self.cli(&["holder-cost", "--from", &f, "--to", &t]);
        assert!(
            out.status.success(),
            "makiba holder-cost failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

fn run(w: &StateWriter, task: &str) -> i64 {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "acme",
        title: Some("Holder cost"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
            r.get(0)
        })
        .unwrap()
}

fn event(w: &StateWriter, kind: &str, actor: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

fn dispatched(w: &StateWriter, task: &str, issue: i64) -> i64 {
    event(
        w,
        "belt_dispatched",
        "makibad",
        Some(task),
        json!({"range_id": 1, "issue": issue, "task_id": task, "design_only": false}),
    )
}

fn merged(w: &StateWriter, task: &str, pr: i64, head: Option<&str>) -> i64 {
    let mut p = json!({"repo": REPO, "pr": pr, "title": "T", "merged_at": "2026-11-30T00:00:00Z",
                       "merge_commit": format!("{pr:0>40}"), "task_id": task,
                       "merged_by": "someone", "merged_via": "gate"});
    if let Some(h) = head {
        p["head_oid"] = json!(h);
    }
    event(w, "pr_merged", "makibad", Some(task), p)
}

fn closed(w: &StateWriter, task: &str, status: &str) -> i64 {
    event(
        w,
        "run_closed",
        "person",
        Some(task),
        json!({"task_id": task, "status": status, "reason": "freed the slot", "limit": null}),
    )
}

/// A request made with the person key through the door; it must reach the door's record (a
/// usage error is not recorded).
fn ask(door: &Door, key: &str, verb: &str, args: Value) {
    if let Err(e) = door.handle(Some(key), verb, args.clone(), None, false) {
        assert!(
            e.kind != ErrorKind::Usage,
            "{verb} {args} was a usage error, which the door does not record: {e:?}"
        );
    }
}

/// Every file under `dir` with its bytes, so that a run that writes anything there shows.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                todo.push(p.clone());
                out.push((p, Vec::new()));
            } else {
                let bytes = std::fs::read(&p).unwrap();
                out.push((p, bytes));
            }
        }
    }
    out.sort();
    out
}

fn landed<'a>(report: &'a Value, task: &str) -> &'a Value {
    report["landed"]
        .as_array()
        .unwrap_or_else(|| panic!("no landed list: {report}"))
        .iter()
        .find(|l| l["task_id"] == task)
        .unwrap_or_else(|| panic!("{task} is not among the landed: {report}"))
}

fn unknowns(report: &Value) -> Vec<String> {
    report["unknown"]
        .as_array()
        .unwrap_or_else(|| panic!("no unknown list: {report}"))
        .iter()
        .map(|u| {
            assert!(
                u["count"].is_string() && u["missing"].is_string(),
                "an unknown names its count and the missing record: {u}"
            );
            format!(
                "{} | {}",
                u["count"].as_str().unwrap(),
                u["missing"].as_str().unwrap()
            )
        })
        .collect()
}

/// The ledger of the main case and the ids its spans need.
struct Main {
    org: Org,
    first: i64,
    after_t1_start: i64,
    last: i64,
}

/// t1 lands (pull request 11) after two person-key requests, one by its task and one by the
/// pending id of its question; t2 lands (pull request 12) after none, by a signed approval, and
/// is closed `abandoned`; t3 is closed `abandoned` with no landing. One person request names no
/// task, and one about t1 comes after its landing.
fn main_case() -> Main {
    let (org, w) = Org::new();
    let t1 = run(&w, "t1");
    run(&w, "t2");
    run(&w, "t3");
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    std::fs::write(org.root.join("config/person.key"), format!("{person}\n")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, status) VALUES (?1, 'question', 'Go on?', 'open')",
            [t1],
        )
        .unwrap();
    let pending: i64 = w.conn().last_insert_rowid();
    let first = dispatched(&w, "t1", 101);
    let after_t1_start = dispatched(&w, "t2", 102);
    dispatched(&w, "t3", 103);
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let w = StateWriter::open(&org.db()).unwrap();
    ask(&door, &person, "peek", json!({"task_id": "t1"}));
    ask(
        &door,
        &person,
        "answer",
        json!({"id": pending, "answer": "yes", "note": null, "typed": false}),
    );
    ask(&door, &person, "status", json!({}));
    merged(&w, "t1", 11, Some(&"1".repeat(40)));
    ask(&door, &person, "peek", json!({"task_id": "t1"}));
    let head2 = "2".repeat(40);
    event(
        &w,
        "acceptance_approved",
        "person",
        Some("t2"),
        json!({"repo": REPO, "github_repo": REPO, "pr": 12, "head": head2, "method": "squash",
               "pending_id": 7, "task_id": "t2"}),
    );
    merged(&w, "t2", 12, Some(&head2));
    closed(&w, "t1", "completed");
    closed(&w, "t2", "abandoned");
    let last = closed(&w, "t3", "abandoned");
    drop(door);
    drop(w);
    Main {
        org,
        first,
        after_t1_start,
        last,
    }
}

#[test]
fn person_key_requests_per_landed_pull_request_by_verb() {
    let m = main_case();
    let r = m.org.report(m.first, m.last);
    let t1 = landed(&r, "t1");
    assert_eq!(t1["pr"], 11, "{r}");
    assert_eq!(t1["repo"], REPO, "{r}");
    assert_eq!(
        t1["person_requests"],
        json!({"total": 2, "by_verb": {"answer": 1, "peek": 1}}),
        "t1 landed after a peek of its task and an answer by its pending id; the peek after the landing is not counted: {r}"
    );
    let t2 = landed(&r, "t2");
    assert_eq!(
        t2["person_requests"],
        json!({"total": 0, "by_verb": {}}),
        "t2 landed after no person-key request: {r}"
    );
    assert_eq!(r["landed"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(
        r["median"]["total"].as_f64(),
        Some(1.0),
        "the median of 2 and 0: {r}"
    );
    assert_eq!(r["median"]["by_verb"]["answer"].as_f64(), Some(0.5), "{r}");
    assert_eq!(r["median"]["by_verb"]["peek"].as_f64(), Some(0.5), "{r}");
    assert_eq!(
        r["unattributed"], 1,
        "the status request names no task: {r}"
    );
    assert_eq!(unknowns(&r), Vec::<String>::new(), "{r}");
    let text = m.org.text(m.first, m.last);
    assert!(
        text.contains("t1") && text.contains("answer=1") && text.contains("peek=1"),
        "the text names t1's requests by verb: {text}"
    );
}

#[test]
fn an_abandoned_run_is_listed_only_when_its_pull_request_landed() {
    let m = main_case();
    let r = m.org.report(m.first, m.last);
    let stopped = r["stopped_landed"]
        .as_array()
        .unwrap_or_else(|| panic!("no stopped_landed list: {r}"));
    let tasks: Vec<&str> = stopped
        .iter()
        .filter_map(|s| s["task_id"].as_str())
        .collect();
    assert_eq!(
        tasks,
        vec!["t2"],
        "t2 was closed abandoned and landed; t3 was closed abandoned with no landing; t1 completed: {r}"
    );
    assert_eq!(stopped[0]["status"], "abandoned", "{r}");
    let approved: Vec<i64> = r["approved_landings"]
        .as_array()
        .unwrap_or_else(|| panic!("no approved_landings list: {r}"))
        .iter()
        .filter_map(|a| a["pr"].as_i64())
        .collect();
    assert_eq!(
        approved,
        vec![12],
        "pull request 12 landed by a signed approval: {r}"
    );
}

#[test]
fn the_report_writes_nothing_and_needs_no_makibad() {
    let m = main_case();
    let before = snapshot(&m.org.root);
    assert!(
        !before
            .iter()
            .any(|(p, _)| p.extension().is_some_and(|e| e == "sock")),
        "no door socket: no makibad runs here"
    );
    m.org.report(m.first, m.last);
    m.org.text(m.first, m.last);
    // A read-only SQLite connection to a WAL ledger may leave the library's own `-wal` and
    // `-shm` beside it; a `-wal` with no frame in it holds no write.
    let sidecar = |p: &Path| {
        p.file_name()
            .is_some_and(|n| n == "state.db-wal" || n == "state.db-shm")
    };
    let after = snapshot(&m.org.root);
    for (p, bytes) in &after {
        if p.file_name().is_some_and(|n| n == "state.db-wal") {
            assert!(
                bytes.is_empty(),
                "the report wrote {} bytes to the WAL",
                bytes.len()
            );
        }
    }
    let keep = |s: Vec<(PathBuf, Vec<u8>)>| -> Vec<(PathBuf, Vec<u8>)> {
        s.into_iter().filter(|(p, _)| !sidecar(p)).collect()
    };
    let (after, before) = (keep(after), keep(before));
    let names = |s: &[(PathBuf, Vec<u8>)]| s.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&after),
        names(&before),
        "the report made or removed a file"
    );
    assert!(
        after == before,
        "the report changed a file of the state or config folder (the ledger included)"
    );
}

#[test]
fn a_task_started_before_the_span_has_an_unknown_count() {
    let m = main_case();
    let r = m.org.report(m.after_t1_start, m.last);
    let t1 = landed(&r, "t1");
    assert!(
        t1["person_requests"].is_null(),
        "t1 started before the span: its requests before it are not read: {r}"
    );
    assert!(
        r["median"].is_null(),
        "a median over an unknown count is unknown: {r}"
    );
    let u = unknowns(&r);
    assert!(
        u.iter().any(|l| l.contains("t1") && l.contains("start")),
        "the unknown names t1's start as the missing record: {u:?}"
    );
    assert!(
        !landed(&r, "t2")["person_requests"].is_null(),
        "t2 started in the span: its count is known: {r}"
    );
}

#[test]
fn a_count_the_events_cannot_give_is_unknown_and_names_the_missing_record() {
    let (org, w) = Org::new();
    run(&w, "t1");
    run(&w, "t2");
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    std::fs::write(org.root.join("config/person.key"), format!("{person}\n")).unwrap();
    let first = dispatched(&w, "t1", 201);
    dispatched(&w, "t2", 202);
    // A request recorded before Issue 699: its payload names no verb and no task.
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status) VALUES ('person', 'peek', '{\"task_id\":\"t1\"}', 'rejected')",
            [],
        )
        .unwrap();
    let command = w.conn().last_insert_rowid();
    let old = event(
        &w,
        "command_received",
        "person",
        None,
        json!({"command_id": command}),
    );
    merged(&w, "t1", 21, Some(&"3".repeat(40)));
    // A landing recorded with no head: whether it landed by a signed approval cannot be read.
    let headless = merged(&w, "t2", 22, None);
    drop(w);
    let r = org.report(first, headless);
    for task in ["t1", "t2"] {
        assert!(
            landed(&r, task)["person_requests"].is_null(),
            "a person request with no verb makes {task}'s count unknown, not 0: {r}"
        );
    }
    assert!(r["median"].is_null(), "{r}");
    let u = unknowns(&r);
    assert!(
        u.iter()
            .any(|l| l.contains("command_received.verb") && l.contains(&old.to_string())),
        "the unknown names command_received.verb of event {old}: {u:?}"
    );
    assert!(
        u.iter()
            .any(|l| l.contains("pr_merged.head_oid") && l.contains(&headless.to_string())),
        "the unknown names pr_merged.head_oid of event {headless}: {u:?}"
    );
    assert!(
        r["approved_landings"]
            .as_array()
            .is_some_and(|a| a.iter().all(|x| x["pr"] != 22)),
        "an approval that cannot be read is not counted: {r}"
    );
    let text = org.text(first, headless);
    assert!(
        text.contains("unknown") && text.contains("command_received.verb"),
        "the text says unknown and names the record: {text}"
    );
}

#[test]
fn a_request_on_a_shared_pull_request_leaves_the_count_unknown() {
    let (org, w) = Org::new();
    run(&w, "t5");
    run(&w, "t6");
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    std::fs::write(org.root.join("config/person.key"), format!("{person}\n")).unwrap();
    let first = dispatched(&w, "t5", 301);
    dispatched(&w, "t6", 302);
    for task in ["t5", "t6"] {
        event(
            &w,
            "pr_opened",
            "secretary",
            Some(task),
            json!({"repo": REPO, "pr": 20, "head_oid": "5".repeat(40)}),
        );
    }
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let w = StateWriter::open(&org.db()).unwrap();
    ask(
        &door,
        &person,
        "merge",
        json!({"action": "order", "repo": REPO, "pr": 20, "after_pr": 21, "reason": "after 21"}),
    );
    let last = merged(&w, "t5", 20, Some(&"5".repeat(40)));
    drop(door);
    drop(w);
    let r = org.report(first, last);
    assert!(
        landed(&r, "t5")["person_requests"].is_null(),
        "the merge request named a pull request t5 and t6 share: its task is not known: {r}"
    );
    let u = unknowns(&r);
    assert!(
        u.iter().any(|l| l.contains("command_received.task_id")
            && l.contains("t5")
            && l.contains("t6")),
        "the unknown names command_received.task_id and the runs sharing the pull request: {u:?}"
    );
}

/// Issue 854: a send to a worker names its task only through `to` (`w-<task>`); a plain and a
/// typed send both count for that task, not as unattributed.
#[test]
fn a_send_to_a_worker_counts_for_its_task() {
    let (org, w) = Org::new();
    run(&w, "t7");
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    std::fs::write(org.root.join("config/person.key"), format!("{person}\n")).unwrap();
    let first = dispatched(&w, "t7", 401);
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let w = StateWriter::open(&org.db()).unwrap();
    let to = makiba::spec::worker_agent_id("t7");
    ask(&door, &person, "send", json!({"to": to, "text": "plain"}));
    ask(
        &door,
        &person,
        "send",
        json!({"to": to, "text": "typed", "typed": true}),
    );
    let last = merged(&w, "t7", 30, Some(&"7".repeat(40)));
    drop(door);
    drop(w);
    let r = org.report(first, last);
    assert_eq!(
        landed(&r, "t7")["person_requests"],
        json!({"total": 2, "by_verb": {"send": 2}}),
        "a plain and a typed send to {to} count for t7: {r}"
    );
    assert_eq!(r["unattributed"], 0, "{r}");
    assert_eq!(unknowns(&r), Vec::<String>::new(), "{r}");
}

/// Issue 828: runs that share a pull request each get a `pr_merged`; the pull request landed
/// once, so it is listed once, with every task that shared it, and weighs once in the median.
#[test]
fn a_shared_pull_request_lands_once() {
    let (org, w) = Org::new();
    for task in ["t5", "t6", "t7"] {
        run(&w, task);
    }
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    std::fs::write(org.root.join("config/person.key"), format!("{person}\n")).unwrap();
    let first = dispatched(&w, "t5", 401);
    dispatched(&w, "t6", 402);
    dispatched(&w, "t7", 403);
    let head = "5".repeat(40);
    for task in ["t5", "t6"] {
        event(
            &w,
            "pr_opened",
            "secretary",
            Some(task),
            json!({"repo": REPO, "pr": 20, "head_oid": head}),
        );
    }
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let w = StateWriter::open(&org.db()).unwrap();
    ask(
        &door,
        &person,
        "merge",
        json!({"action": "order", "repo": REPO, "pr": 20, "after_pr": 21, "reason": "after 21"}),
    );
    merged(&w, "t5", 20, Some(&head));
    merged(&w, "t6", 20, Some(&head));
    let last = merged(&w, "t7", 30, Some(&"7".repeat(40)));
    drop(door);
    drop(w);
    let r = org.report(first, last);
    let shared: Vec<&Value> = r["landed"]
        .as_array()
        .unwrap_or_else(|| panic!("no landed list: {r}"))
        .iter()
        .filter(|l| l["pr"] == 20)
        .collect();
    assert_eq!(
        shared.len(),
        1,
        "pull request 20 landed once, though t5 and t6 each got a pr_merged: {r}"
    );
    assert_eq!(shared[0]["tasks"], json!(["t5", "t6"]), "{r}");
    assert_eq!(
        shared[0]["person_requests"],
        json!({"total": 1, "by_verb": {"merge": 1}}),
        "the merge request named pull request 20, which only t5 and t6 share: {r}"
    );
    assert_eq!(r["landed"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(
        r["median"]["total"].as_f64(),
        Some(0.5),
        "the median of 1 (pull request 20) and 0 (pull request 30): {r}"
    );
    assert_eq!(unknowns(&r), Vec::<String>::new(), "{r}");
}

/// Issue 828: an approval recorded before `--from` is read, so the landing in the span it
/// approved is listed as landed by a signed approval.
#[test]
fn an_approval_before_the_span_is_seen() {
    let (org, w) = Org::new();
    run(&w, "t2");
    let head = "2".repeat(40);
    let approval = event(
        &w,
        "acceptance_approved",
        "person",
        Some("t2"),
        json!({"repo": REPO, "github_repo": REPO, "pr": 12, "head": head, "method": "squash",
               "pending_id": 7, "task_id": "t2"}),
    );
    let first = dispatched(&w, "t2", 501);
    let last = merged(&w, "t2", 12, Some(&head));
    drop(w);
    let r = org.report(first, last);
    let approved: Vec<(i64, i64)> = r["approved_landings"]
        .as_array()
        .unwrap_or_else(|| panic!("no approved_landings list: {r}"))
        .iter()
        .filter_map(|a| Some((a["pr"].as_i64()?, a["approval_event"].as_i64()?)))
        .collect();
    assert_eq!(
        approved,
        vec![(12, approval)],
        "pull request 12 landed by the approval of event {approval}, before the span: {r}"
    );
}
