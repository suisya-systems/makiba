//! Declared test of Issue 2832: `makiba screen page` gives one page of each list the screen reads
//! only when it is opened, beside the old fields of `makiba screen model`. Every printed answer
//! stays within its bound however long the record is, a page that cannot be read says so by its
//! exit code with nothing on standard output, and a list that changed is not mixed with the one
//! before.
//!
//! The real program runs on a made ledger; no makibad, no port. Every name and number is made up.

use makiba::db::writer::StateWriter;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const REPO: &str = "example-org/widget";

/// The most bytes of a printed page, its line end included, and of a cursor.
const PAGE_BYTES: usize = 256_000;
const CURSOR_BYTES: usize = 300;

const LISTS: [&str; 10] = [
    "tasks", "rounds", "days", "clauses", "prs", "items", "not_now", "report", "unseen", "history",
];

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

fn command(state: &std::path::Path, args: &[&str]) -> Output {
    Command::new(MAKIBA)
        .arg("screen")
        .args(args)
        .env("MAKIBA_STATE_DIR", state.join("state"))
        .env("MAKIBA_PERSON_KEY", state.join("config/person.key"))
        .env("MAKIBA_GATE_KEY", state.join("config/gate.key"))
        .env("MAKIBA_APPROVAL_KEY", state.join("config/approval.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_BASE", "stub")
        .env("LANG", "C")
        .env("TZ", "UTC")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// What a call that succeeds prints.
fn printed(state: &std::path::Path, args: &[&str]) -> Value {
    let out = command(state, args);
    assert!(
        out.status.success(),
        "makiba screen {args:.200?}: {:?} {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// One page, held to what is true of every page.
fn page(state: &std::path::Path, list: &str, args: &[&str]) -> Value {
    let all = [&["page", "--list", list], args].concat();
    let out = command(state, &all);
    assert!(
        out.status.success(),
        "page {list} {args:.200?}: {:?} {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.len() <= PAGE_BYTES,
        "{list}: {} bytes",
        out.stdout.len()
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "about",
            "entries",
            "list",
            "next",
            "page_interface",
            "read_at",
            "total"
        ]
    );
    assert_eq!(v["page_interface"], json!(1));
    assert_eq!(v["list"], json!(list));
    assert!(v["read_at"].as_str().unwrap().ends_with('Z'), "{list}");
    if let Some(next) = v["next"].as_str() {
        assert!(
            next.len() <= CURSOR_BYTES,
            "{list}: a cursor of {} bytes",
            next.len()
        );
        assert!(!entries(&v).is_empty(), "{list}: an empty page goes on");
    } else {
        assert!(v["next"].is_null());
    }
    v
}

fn entries(v: &Value) -> &Vec<Value> {
    v["entries"].as_array().unwrap()
}

/// Every page of a list, from `from` (the model's cursor) or its start to its end.
fn all_pages(state: &std::path::Path, list: &str, args: &[&str], from: Option<&str>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut from = from.map(String::from);
    for _ in 0..1000 {
        let mut a = args.to_vec();
        if let Some(f) = &from {
            a.extend(["--from", f]);
        }
        let p = page(state, list, &a);
        from = p["next"].as_str().map(String::from);
        out.push(p);
        if from.is_none() {
            let total: usize = out.iter().map(|p| entries(p).len()).sum();
            assert!(
                out.iter().all(|p| p["total"] == json!(total)),
                "{list}: {total} entries, the first page says {}",
                out[0]["total"]
            );
            return out;
        }
    }
    panic!("{list} has no end");
}

fn whole(state: &std::path::Path, list: &str, args: &[&str], from: Option<&str>) -> Vec<Value> {
    all_pages(state, list, args, from)
        .iter()
        .flat_map(|p| entries(p).clone())
        .collect()
}

/// The exit code of a call that prints nothing on standard output, and a reason on the other.
fn refused(state: &std::path::Path, args: &[&str]) -> i32 {
    let out = command(state, args);
    assert!(
        out.stdout.is_empty(),
        "{args:.200?}: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!out.stderr.is_empty(), "{args:.200?} gives no reason");
    out.status.code().unwrap()
}

/// `v` less the ages, which move between two calls, and the counts a page adds to a sum, which
/// are held to the list they count.
fn plain(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            if let Some(n) = o.get("models_total") {
                assert_eq!(*n, json!(o["models"].as_array().unwrap().len()));
            }
            o.iter()
                .filter(|(k, _)| !["age_s", "age_words", "models_total"].contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), plain(v)))
                .collect()
        }
        Value::Array(a) => a.iter().map(plain).collect(),
        _ => v.clone(),
    }
}

/// The entries of an old field as a page gives them: less `gone`.
fn less(old: &[Value], gone: &[&str]) -> Vec<Value> {
    old.iter()
        .map(|e| {
            let mut e = plain(e);
            for k in gone {
                e.as_object_mut().unwrap().remove(*k);
            }
            e
        })
        .collect()
}

fn list<'a>(v: &'a Value, path: &str) -> &'a Vec<Value> {
    v.pointer(path)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("no list {path}"))
}

fn plains(v: &[Value]) -> Vec<Value> {
    v.iter().map(plain).collect()
}

/// Minute `n` of a made-up month, in the form the ledger keeps times.
fn minute(n: i64) -> String {
    format!(
        "2026-11-{:02}T{:02}:{:02}:00.000Z",
        1 + n / 1440,
        n / 60 % 24,
        n % 60
    )
}

impl Org {
    /// Projects `p` and `q`, and prices for the model `m`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        for (slug, repo) in [("p", REPO), ("q", "example-org/gadget")] {
            w.ensure_project(slug, None, Some(&format!("https://github.com/{repo}")))
                .unwrap();
        }
        let o = Org { _tmp: tmp, root, w };
        let prices = json!({"m": {"input": 1, "output": 1, "cache_write": 1, "cache_read": 1}});
        o.event(
            "config_set",
            None,
            0,
            json!({"project": "", "key": "usage_prices", "value": prices.to_string()}),
        );
        o
    }

    fn sql(&self, text: &str, p: impl rusqlite::Params) {
        self.w.conn().execute(text, p).unwrap();
    }

    /// Everything `f` writes, in one transaction.
    fn at_once(&self, f: impl FnOnce()) {
        self.w.begin().unwrap();
        f();
        self.w.commit().unwrap();
    }

    fn event(&self, kind: &str, task: Option<&str>, at: i64, payload: Value) -> i64 {
        self.sql(
            "INSERT INTO events (kind, actor, occurred_at, run_id, payload_json)
             VALUES (?1, 'makibad', ?2, (SELECT id FROM runs WHERE task_id = ?3), ?4)",
            params![kind, minute(at), task, payload.to_string()],
        );
        self.w.conn().last_insert_rowid()
    }

    /// A run of project `p`; a closed one has the time `closed`.
    fn run(&self, task: &str, title: &str, status: &str, closed: Option<i64>) {
        self.sql(
            "INSERT INTO runs (task_id, project_id, pattern, title, status, dispatched_at,
                               completed_at)
             VALUES (?1, (SELECT id FROM projects WHERE slug = 'p'), 'B', ?2, ?3, ?4, ?5)",
            params![task, title, status, minute(1), closed.map(minute)],
        );
    }

    /// One model call of a task at a time as given.
    fn call(&self, id: &str, task: Option<&str>, role: &str, model: &str, at: &str) {
        self.sql(
            "INSERT INTO usage_calls (call_id, task_id, role, model, input, output, cache_write,
                                      cache_read, at)
             VALUES (?1, ?2, ?3, ?4, 1000, 10, 0, 5000, ?5)",
            params![id, task, role, model, at],
        );
    }

    fn range(&self, id: i64, status: &str) {
        self.sql(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 status, approved_by, approved_at)
             VALUES (?1, (SELECT id FROM projects WHERE slug = 'p'), 2, 900, 'A brief.',
                     'secretary', ?2, ?3, ?4)",
            params![
                id,
                status,
                (status != "proposed").then_some("person"),
                (status != "proposed").then(|| minute(2))
            ],
        );
    }

    /// The Issues a range was read with, by their numbers and titles; `left`: left out, and why.
    fn read(&self, range: i64, at: i64, issues: &[(i64, String)], left: Option<&str>) {
        let read = self.event(
            "range_read",
            None,
            at,
            json!({"range_id": range, "complete": true, "through": 0, "repo": REPO}),
        );
        for (n, (issue, title)) in issues.iter().enumerate() {
            self.sql(
                "INSERT OR REPLACE INTO range_candidates
                   (range_id, read_id, position, issue, title, body, admitted, left_out_why)
                 VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7)",
                params![range, read, n as i64, issue, title, left.is_none(), left],
            );
        }
    }

    /// A run of `range` for `issue`.
    fn item(
        &self,
        range: i64,
        issue: i64,
        task: &str,
        title: &str,
        status: &str,
        closed: Option<i64>,
    ) {
        self.run(task, title, status, closed);
        self.sql(
            "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
            params![task, range],
        );
        self.event(
            "belt_dispatched",
            Some(task),
            3,
            json!({"range_id": range, "issue": issue, "task_id": task}),
        );
    }

    fn report(&self, range: i64, trigger: &str, at: i64, text: &str) {
        self.event(
            "range_reported",
            None,
            at,
            json!({"range_id": range, "trigger": trigger, "reason": "budget", "language": "en",
                   "landed": [{"issue": 1, "pr": 11, "text": text},
                              {"issue": 2, "pr": 12, "text": "Two"}],
                   "unlanded": [{"issue": 3, "text": "Three", "why": "not started"}],
                   "waiting": [{"issue": 4, "text": "Four", "ask": "answer it"}]}),
        );
    }

    /// A landing of pull request `pr` by `task` that nobody looked at; the row's mark.
    fn unseen(&self, task: &str, pr: i64, paths: &[String]) -> i64 {
        let attempt = self.event(
            "merge_attempted",
            Some(task),
            5,
            json!({"repo": REPO, "pr": pr, "head": "a", "task_id": task, "phase_passed": paths}),
        );
        self.event(
            "pr_merged",
            Some(task),
            6,
            json!({"repo": REPO, "pr": pr, "task_id": task, "attempt": attempt,
                   "title": format!("Change {pr}")}),
        )
    }

    fn landed(&self, task: &str, pr: i64) {
        self.event(
            "pr_merged",
            Some(task),
            6,
            json!({"repo": REPO, "pr": pr, "task_id": task}),
        );
    }

    fn clause(&self, task: &str, clause: i64) {
        self.event(
            "delegate_sent",
            Some(task),
            2,
            json!({"task_id": task, "goal_clause": clause}),
        );
    }

    fn model(&self) -> Value {
        printed(&self.root, &["model"])["model"].clone()
    }

    fn refused(&self, args: &[&str]) -> i32 {
        refused(&self.root, args)
    }
}

/// The cursor the model gives for the first page of a list of approved work.
fn start(model: &Value, range: i64, list: &str) -> String {
    let r = model["ranges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(range))
        .unwrap();
    r["page_from"][list]
        .as_str()
        .unwrap_or_else(|| panic!("no page_from.{list} of {range}: {}", r["page_from"]))
        .to_string()
}

/// A ledger with something in every list, short enough that the model leaves nothing out.
fn small() -> Org {
    let o = Org::new();
    o.run("t-1", "One", "in_use", None);
    o.run("t-2", "Two", "completed", Some(900));
    o.run("t-3", "Three", "completed", Some(950));
    o.call("a", Some("t-1"), "worker", "m", &minute(100));
    o.call("b", Some("t-2"), "worker", "m", &minute(5000));
    o.call("c", Some("t-3"), "worker", "unpriced", &minute(300));
    o.call("d", Some("t-none"), "worker", "m", "no time");
    o.call("e", None, "secretary", "m", &minute(4000));
    for (n, mode) in [(1, "design"), (1, "diff"), (2, "diff")] {
        let started = o.event(
            "codex_round_started",
            None,
            200 + n,
            json!({"task": "t-1", "mode": mode, "round": n, "ended_recorded": true}),
        );
        o.call(
            &format!("review:{started}:x"),
            Some("t-1"),
            "reviewer",
            "m",
            &minute(210),
        );
        o.event(
            "codex_round_ended",
            None,
            220,
            json!({"task": "t-1", "mode": mode, "started": started, "verdict": "passed"}),
        );
    }
    o.clause("t-1", 2);
    o.clause("t-2", 1);
    o.clause("t-3", 1);
    o.landed("t-2", 21);
    o.landed("t-3", 22);
    // Landed by two tasks of one clause: listed once, under the first.
    o.landed("t-2", 23);
    o.landed("t-3", 23);

    o.range(1, "active");
    let titled = |n: i64| (n, format!("Issue {n}"));
    o.read(1, 4, &[titled(6), titled(5)], None);
    o.item(1, 1, "r-1", "Older", "completed", Some(500));
    o.item(1, 2, "r-2", "Decide: a name", "completed", Some(700));
    o.item(1, 3, "r-3", "At work", "in_use", None);
    o.item(1, 4, "r-4", "Given up", "abandoned", Some(600));
    o.range(2, "proposed");
    o.read(2, 4, &[titled(7)], None);
    o.range(3, "paused");
    o.report(3, "paused", 40, "One");

    let path = |n: i64| vec![format!("tests/case_{n}.rs")];
    for pr in [31, 32, 33] {
        o.unseen("t-2", pr, &path(pr));
    }
    for state in ["start", "blocked", "done"] {
        o.event("worker_reported", Some("t-1"), 50, json!({"state": state}));
    }
    o
}

#[test]
fn every_list_followed_to_its_end_gives_the_entries_of_the_old_fields() {
    let o = small();
    // Two left out of the proposal, beside the one it takes.
    let read: i64 =
        o.w.conn()
            .query_row("SELECT max(read_id) FROM range_candidates", [], |r| {
                r.get(0)
            })
            .unwrap();
    for issue in [8, 9] {
        o.sql(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                           admitted, left_out_why)
             VALUES (2, ?1, ?2, ?2, 'Left out', '', 0, 'closed')",
            [read, issue],
        );
    }
    let m = o.model();
    let root = &o.root;
    let u = &m["usage"];
    assert_eq!(u["tasks_left_out"], json!(0));

    // Newest call first; the one whose time is not known is the last.
    let two = ["--limit", "2"];
    let tasks = whole(root, "tasks", &two, None);
    let ids: Vec<&Value> = tasks.iter().map(|t| &t["task_id"]).collect();
    assert_eq!(ids, ["t-2", "t-3", "t-1", "t-none"]);
    let mut old = less(list(u, "/tasks"), &["rounds", "since_last_round"]);
    old.sort_by_key(|t| ids.iter().position(|i| **i == t["task_id"]));
    assert_eq!(plains(&tasks), old);

    let t1 = list(u, "/tasks")
        .iter()
        .find(|t| t["task_id"] == "t-1")
        .unwrap();
    let mut old = plains(list(t1, "/rounds"));
    assert_eq!(old.len(), 3);
    old.reverse();
    let args = ["--task", "t-1", "--limit", "2"];
    assert_eq!(plains(&whole(root, "rounds", &args, None)), old);
    let about = page(root, "rounds", &args)["about"].clone();
    assert_eq!(
        plain(&about),
        less(std::slice::from_ref(t1), &["rounds"])[0]
    );
    // A task with a run and no recorded call.
    let none = page(root, "rounds", &["--task", "r-3"]);
    assert_eq!((&none["total"], &none["about"]), (&json!(0), &Value::Null));

    // Newest first with the quiet days between, the unknown day last.
    let mut old = plains(list(u, "/days"));
    let unknown = old.pop().unwrap();
    assert!(unknown["day"].is_null());
    old.reverse();
    old.push(unknown);
    assert_eq!(old[0]["day"], "2026-11-04");
    assert_eq!(old.len(), 5);
    assert_eq!(plains(&whole(root, "days", &two, None)), old);

    let clauses = list(u, "/clauses");
    let numbers: Vec<&Value> = clauses.iter().map(|c| &c["clause"]).collect();
    assert_eq!(numbers, [&json!(1), &json!(2), &Value::Null]);
    let got = whole(root, "clauses", &two, None);
    assert_eq!(plains(&got), less(clauses, &["prs", "prs_left_out"]));
    assert_eq!(got[0]["prs_total"], json!(6));

    let first = ["--project", "p", "--clause", "1", "--limit", "2"];
    let mut old = plains(list(&clauses[0], "/prs"));
    old.reverse();
    let prs = whole(root, "prs", &first, None);
    assert_eq!(plains(&prs), old);
    let numbers: Vec<&Value> = prs.iter().map(|p| &p["pr"]).collect();
    assert_eq!(numbers, [33, 32, 31, 23, 22, 21]);
    assert_eq!(prs[3]["task_id"], "t-2");
    assert!(whole(root, "prs", &["--clause", "none"], None).is_empty());

    // Not started ones in their order, then the finished ones, the newest first.
    let r = &m["ranges"][0];
    assert_eq!(list(r, "/items").len(), 6);
    let args = ["--range", "1", "--limit", "2"];
    let from = start(&m, 1, "items");
    let items = whole(root, "items", &args, Some(&from));
    let issues: Vec<&Value> = items.iter().map(|i| &i["issue"]).collect();
    assert_eq!(issues, [6, 5, 2, 4, 1]);
    for i in &items {
        let old = list(r, "/items").iter().find(|o| o["issue"] == i["issue"]);
        assert_eq!(plain(i), plain(old.unwrap()));
    }
    // One folded group at a time, from the same cursor: with it, exactly the model's Issues.
    let mut grouped = 0;
    for g in list(r, "/groups/folded") {
        let key = g["key"].as_str().unwrap();
        let args = ["--range", "1", "--group", key, "--limit", "1"];
        let of = whole(root, "items", &args, Some(&from));
        assert_eq!(json!(of.len()), g["count"], "{key}");
        grouped += of.len();
    }
    assert_eq!(grouped, items.len());

    let proposal = &m["ranges"][1]["proposal"];
    let from = start(&m, 2, "not_now");
    let args = ["--range", "2", "--limit", "1"];
    let not_now = whole(root, "not_now", &args, Some(&from));
    assert_eq!(not_now.len(), 2);
    assert_eq!(plains(&not_now), plains(list(proposal, "/not_now")));

    let from = start(&m, 3, "report");
    let args = ["--range", "3", "--limit", "3"];
    let report = whole(root, "report", &args, Some(&from));
    let line = |part: &str, issue: i64, pr: Value, text: &str, note: Value| {
        json!({"part": part, "issue": issue, "pr": pr, "text": text,
                                 "note": note})
    };
    assert_eq!(
        report,
        [
            line("waiting", 4, Value::Null, "Four", json!("answer it")),
            line("unlanded", 3, Value::Null, "Three", json!("not started")),
            line("landed", 1, json!(11), "One", Value::Null),
            line("landed", 2, json!(12), "Two", Value::Null),
        ]
    );
    let args = [&args[..], &["--from", &from]].concat();
    assert_eq!(
        page(root, "report", &args)["about"],
        json!({"at": minute(40), "trigger": "paused", "reason": "budget", "language": "en",
               "waiting_total": 1, "unlanded_total": 1, "landed_total": 2})
    );
    // Nothing to start where there is nothing.
    assert!(m["ranges"][0]["page_from"]["report"].is_null());
    assert!(m["ranges"][0]["page_from"]["not_now"].is_null());

    let old = &m["projects"][0]["unseen"];
    let mut rows = whole(root, "unseen", &["--project", "p", "--limit", "2"], None);
    for r in &mut rows {
        let total = r.as_object_mut().unwrap().remove("files_total");
        assert_eq!(total, Some(json!(r["files"].as_array().unwrap().len())));
    }
    assert_eq!(plains(&rows), less(list(old, "/rows"), &["paths"]));
    // Read whole, the act and the words are the model's own.
    let about = page(root, "unseen", &["--project", "p"])["about"].clone();
    assert_eq!(about, less(std::slice::from_ref(old), &["rows"])[0]);
    // A project with nothing to look at.
    let none = page(root, "unseen", &["--project", "q"]);
    assert_eq!((&none["total"], &none["about"]), (&json!(0), &Value::Null));

    let mut old = printed(root, &["history", "--task", "t-1"])["history"]
        .as_array()
        .unwrap()
        .clone();
    old.reverse();
    assert_eq!(old.len(), 4);
    let args = ["--task", "t-1", "--limit", "3"];
    assert_eq!(whole(root, "history", &args, None), old);
}

/// `n` tasks, one call each a minute after the one before.
fn tasks(o: &Org, from: i64, n: i64) {
    for i in from..from + n {
        let task = format!("t-{i:05}");
        o.call(&format!("c-{i}"), Some(&task), "worker", "m", &minute(i));
    }
}

#[test]
fn a_long_record_is_given_whole_and_in_order() {
    let o = Org::new();
    o.at_once(|| {
        tasks(&o, 0, 2500);
        for task in ["t-00000", "t-02499", "t-02400"] {
            o.run(task, "Work", "completed", Some(10));
            o.clause(task, 1);
        }
        // Landed first by the oldest task, which the model leaves out, then by the newest.
        o.landed("t-00000", 7);
        o.landed("t-02499", 7);
        for pr in 100..400 {
            o.landed("t-02400", pr);
        }
        for i in 0..250 {
            let start = json!({"state": "start"});
            o.event("worker_reported", Some("t-02400"), i, start);
        }
    });
    let m = o.model();
    assert!(m["usage"]["tasks_left_out"].as_u64().unwrap() > 0);
    let kept = list(&m, "/usage/tasks");
    assert!(kept.iter().all(|t| t["task_id"] != "t-00000"));

    let got = whole(&o.root, "tasks", &["--limit", "200"], None);
    let ids: Vec<String> = got
        .iter()
        .map(|t| t["task_id"].as_str().unwrap().to_string())
        .collect();
    let want: Vec<String> = (0..2500).rev().map(|i| format!("t-{i:05}")).collect();
    assert_eq!(ids, want);
    assert!(got.iter().all(|t| t["calls"] == json!(1)));
    // 50 where nothing is asked, and no more than was asked.
    assert_eq!(entries(&page(&o.root, "tasks", &[])).len(), 50);
    assert_eq!(entries(&page(&o.root, "tasks", &["--limit", "7"])).len(), 7);

    let args = ["--project", "p", "--clause", "1", "--limit", "200"];
    let prs: Vec<(Value, i64)> = whole(&o.root, "prs", &args, None)
        .iter()
        .map(|p| (p["task_id"].clone(), p["pr"].as_i64().unwrap()))
        .collect();
    let mut want: Vec<(Value, i64)> = (100..400).rev().map(|n| (json!("t-02400"), n)).collect();
    want.push((json!("t-00000"), 7));
    assert_eq!(prs, want);

    let args = ["--task", "t-02400", "--limit", "200"];
    let history = whole(&o.root, "history", &args, None);
    let ids: Vec<i64> = history.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    // The landings, the clause's event and the reports.
    assert_eq!(ids.len(), 300 + 1 + 250);
    assert!(ids.windows(2).all(|w| w[0] > w[1]));
}

#[test]
fn a_page_is_bounded_whatever_the_texts_and_names_are() {
    let o = Org::new();
    // A quote and a line end are two bytes when printed, a Japanese character three.
    let long = |n: usize| "\"\n\u{3042}x".repeat(n / 4);
    let tall = "k".repeat(300_000);
    let named = format!("whole-{}", "n".repeat(5000));
    o.at_once(|| {
        tasks(&o, 0, 200);
        for i in 0..200 {
            let task = format!("t-{i:05}");
            for n in 0..12 {
                let model = format!("{n}-{}", long(400));
                let id = format!("x-{i}-{n}");
                o.call(&id, Some(&task), "worker", &model, &minute(i));
            }
        }
        o.call("tall", Some(&tall), "worker", "m", &minute(1010));
        o.call("named", Some(&named), "worker", "m", &minute(1020));
        o.range(1, "active");
        let issues: Vec<(i64, String)> = (1..=300).map(|n| (n, long(1600))).collect();
        o.read(1, 4, &issues, None);
        o.range(2, "proposed");
        o.read(2, 4, &issues, Some(&long(1600)));
        o.range(3, "paused");
        o.report(3, "paused", 40, &long(400_000));
    });

    let pages = all_pages(&o.root, "tasks", &["--limit", "200"], None);
    assert!(pages.len() > 1 && entries(&pages[0]).len() < 200);
    let got: Vec<&Value> = pages.iter().flat_map(entries).collect();
    assert_eq!(got.len(), 202);
    // A name is given whole or its entry is not, and the list goes on.
    assert_eq!(got[0]["task_id"], json!(named));
    assert_eq!(*got[1], json!({"too_large": true}));
    assert_eq!(got[2]["task_id"], "t-00199");
    for part in ["cost_unknown", "left_out"] {
        let models = list(got[2], &format!("/{part}/models"));
        assert_eq!(models.len(), 5);
        assert_eq!(got[2][part]["models_total"], json!(12));
        for m in models {
            let m = m.as_str().unwrap();
            assert_eq!(m.chars().count(), 60);
            assert!(m.ends_with('\u{2026}'));
        }
    }
    let words = got[2]["cost_words"].as_str().unwrap();
    assert!(words.chars().count() < 1000, "{words}");
    // A task's own page, by the longest name that is given.
    let own = page(&o.root, "rounds", &["--task", &named]);
    assert_eq!(own["about"]["task_id"], json!(named));

    let m = o.model();
    for (range, list, text) in [("1", "items", "title"), ("2", "not_now", "why")] {
        let from = start(&m, range.parse().unwrap(), list);
        let args = ["--range", range, "--limit", "200"];
        let got = whole(&o.root, list, &args, Some(&from));
        assert_eq!(got.len(), 300, "{list}");
        for (n, e) in got.iter().enumerate() {
            assert_eq!(e["issue"], json!(n + 1));
            assert_eq!(e[text].as_str().unwrap().chars().count(), 1000);
        }
    }
    let from = start(&m, 3, "report");
    let report = whole(&o.root, "report", &["--range", "3"], Some(&from));
    assert_eq!(report.len(), 4);
    assert_eq!(report[2]["text"].as_str().unwrap().chars().count(), 1000);
}

#[test]
fn twice_the_older_record_leaves_the_first_page_as_it_was() {
    let o = Org::new();
    o.at_once(|| tasks(&o, 1000, 300));
    let before = page(&o.root, "tasks", &[]);
    o.at_once(|| tasks(&o, 0, 600));
    let after = page(&o.root, "tasks", &[]);
    assert_eq!(before["entries"], after["entries"]);
    assert_eq!(before["next"], after["next"]);
    assert_eq!(before["total"], json!(300));
    assert_eq!(after["total"], json!(900));
}

#[test]
fn the_mark_as_seen_reaches_the_last_row_of_its_page_and_no_further() {
    let o = Org::new();
    o.run("t-1", "One", "completed", Some(900));
    let line = |mark: i64| json!(format!("makiba config set phase_seen {mark} --project p"));
    let marks: Vec<i64> = (0..5)
        .map(|n| o.unseen("t-1", 40 + n, &["tests/a.rs".into()]))
        .collect();
    let pages = all_pages(&o.root, "unseen", &["--project", "p", "--limit", "2"], None);
    let lines: Vec<&Value> = pages.iter().map(|p| &p["about"]["mark"]["line"]).collect();
    assert_eq!(lines, [&line(marks[1]), &line(marks[3]), &line(marks[4])]);
    assert!(pages.iter().all(|p| p["about"]["count"] == json!(5)));

    // Shortened by its size and not by its number of rows.
    let o = Org::new();
    o.run("t-1", "One", "completed", Some(900));
    let paths: Vec<String> = (0..400)
        .map(|n| format!("tests/{n}/{}.rs", "long".repeat(50)))
        .collect();
    let marks: Vec<i64> = (0..8).map(|n| o.unseen("t-1", 40 + n, &paths)).collect();
    let pages = all_pages(&o.root, "unseen", &["--project", "p"], None);
    assert!(pages.len() > 1);
    let mut shown = 0;
    for p in &pages {
        for r in entries(p) {
            assert_eq!(r["files_total"], json!(400));
            let files = list(r, "/files");
            assert!(!files.is_empty() && files.len() < 400);
        }
        shown += entries(p).len();
        assert_eq!(p["about"]["mark"]["line"], line(marks[shown - 1]));
    }
    assert_eq!(shown, 8);
}

#[test]
fn a_list_that_changed_is_not_mixed_with_the_one_before() {
    let o = small();
    let issues = [(8, "Eight".to_string()), (9, "Nine".to_string())];
    o.read(2, 60, &issues, Some("closed"));
    let m = o.model();
    for (range, list) in [("1", "items"), ("2", "not_now"), ("3", "report")] {
        let first = start(&m, range.parse().unwrap(), list);
        let args = |from: &str| -> Vec<String> {
            [
                "page", "--list", list, "--range", range, "--limit", "1", "--from", from,
            ]
            .map(String::from)
            .to_vec()
        };
        let call = |from: &str| {
            let a = args(from);
            command(&o.root, &a.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let one: Value = serde_json::from_slice(&call(&first).stdout).unwrap();
        let next = one["next"].as_str().unwrap().to_string();
        assert!(call(&next).status.success());
        match list {
            // An Issue finishes.
            "items" => o.sql(
                "UPDATE runs SET status = 'abandoned', completed_at = ?1 WHERE task_id = 'r-3'",
                [minute(800)],
            ),
            // Read and written again, with the same Issues in the same order.
            "not_now" => o.read(2, 61, &issues, Some("closed")),
            _ => o.report(3, "paused", 41, "One"),
        }
        for from in [&first, &next] {
            let a = args(from);
            let a: Vec<&str> = a.iter().map(String::as_str).collect();
            assert_eq!(o.refused(&a), 7, "{list}");
        }
        // The model read again gives a cursor that holds.
        let again = start(&o.model(), range.parse().unwrap(), list);
        assert!(call(&again).status.success(), "{list}");
    }

    // A task gets a new call between two pages: not given twice, and the first at the next read.
    let two = page(&o.root, "tasks", &["--limit", "2"]);
    assert_eq!(entries(&two)[1]["task_id"], "t-3");
    let next = two["next"].as_str().unwrap();
    o.call("new", Some("t-3"), "worker", "m", &minute(9000));
    o.call("new-1", Some("t-1"), "worker", "m", &minute(9001));
    let rest = page(&o.root, "tasks", &["--from", next]);
    let ids: Vec<&Value> = entries(&rest).iter().map(|t| &t["task_id"]).collect();
    assert_eq!(ids, ["t-none"]);
    let first = page(&o.root, "tasks", &["--limit", "2"]);
    let ids: Vec<&Value> = entries(&first).iter().map(|t| &t["task_id"]).collect();
    assert_eq!(ids, ["t-1", "t-3"]);
}

#[test]
fn a_page_that_cannot_be_given_says_why_by_its_exit_code() {
    let o = small();
    let m = o.model();
    let items = start(&m, 1, "items");
    let report = start(&m, 3, "report");
    let tasks = page(&o.root, "tasks", &["--limit", "1"])["next"]
        .as_str()
        .unwrap()
        .to_string();
    let p = |args: &[&'static str]| [&["page"], args].concat();
    for args in [
        p(&[]),
        p(&["--list", "nothing"]),
        p(&["--list", "rounds"]),
        p(&["--list", "prs", "--clause", "1"]),
        p(&["--list", "prs", "--project", "p", "--clause", "one"]),
        p(&["--list", "unseen"]),
        p(&["--list", "tasks", "--task", "t-1"]),
        p(&["--list", "tasks", "--limit", "0"]),
        p(&["--list", "tasks", "--limit", "201"]),
        p(&["--list", "tasks", "--from", "nothing"]),
        p(&["--list", "tasks", "--typed", "x"]),
        // The lists of approved work start from the model's cursor.
        p(&["--list", "items", "--range", "1"]),
        p(&["--list", "report", "--range", "3"]),
        vec!["model", "--limit", "5"],
        vec!["history", "--task", "t-1", "--list", "tasks"],
    ] {
        assert_eq!(o.refused(&args), 2, "{args:?}");
    }
    // A cursor of another list, of another range, and a group there is none of.
    for args in [
        ["days", "--from", &tasks, "--limit", "5"],
        ["items", "--range", "3", "--from", &items],
        ["items", "--range", "1", "--from", &tasks],
    ] {
        assert_eq!(o.refused(&[&["page", "--list"], &args[..]].concat()), 2);
    }
    let group = ["--range", "1", "--group", "place.nowhere", "--from", &items];
    let args = [&["page", "--list", "items"], &group[..]].concat();
    assert_eq!(o.refused(&args), 2);

    for args in [
        p(&["--list", "rounds", "--task", "t-9"]),
        p(&["--list", "history", "--task", "t-9"]),
        p(&["--list", "unseen", "--project", "nothing"]),
        p(&["--list", "prs", "--project", "p", "--clause", "9"]),
        p(&["--list", "prs", "--project", "q", "--clause", "1"]),
    ] {
        assert_eq!(o.refused(&args), 3, "{args:?}");
    }

    // The queries behind these two fail; everything else reads.
    let broken = small();
    let attempt = broken.event(
        "merge_attempted",
        Some("t-2"),
        5,
        json!({"repo": REPO, "pr": 50, "head": "a", "task_id": "t-2",
               "phase_passed": ["tests/a.rs"], "phase_passed_why": 1}),
    );
    let landed = json!({"pr": 50, "attempt": attempt});
    broken.event("pr_merged", Some("t-2"), 6, landed);
    broken.sql(
        "UPDATE events SET occurred_at = x'FF' WHERE kind = 'range_reported'",
        [],
    );
    let m = broken.model();
    assert_eq!(
        m["pages"]["unread"],
        json!([{"list": "unseen", "project": "p", "range": null},
               {"list": "report", "project": "p", "range": 3}])
    );
    let unseen = ["page", "--list", "unseen", "--project", "p"];
    assert_eq!(broken.refused(&unseen), 1);
    let of = [
        "page", "--list", "report", "--range", "3", "--from", &report,
    ];
    assert_eq!(broken.refused(&of), 1);
    page(&broken.root, "unseen", &["--project", "q"]);
    page(&broken.root, "tasks", &[]);

    // The range is no longer one the screen shows.
    o.sql("UPDATE ranges SET status = 'ended' WHERE id = 3", []);
    o.range(4, "ended");
    assert_eq!(o.refused(&of), 3);

    // No record at all is not an empty one.
    let gone = tempfile::tempdir().unwrap();
    for args in [
        ["--list", "tasks"].to_vec(),
        ["--list", "days"].to_vec(),
        ["--list", "history", "--task", "t-1"].to_vec(),
        ["--list", "unseen", "--project", "p"].to_vec(),
    ] {
        let args = [&["page"], &args[..]].concat();
        assert_eq!(refused(gone.path(), &args), 1, "{args:?}");
    }
    assert!(!gone.path().join("state").exists());
}

#[test]
fn the_model_keeps_its_old_fields_and_names_the_pages() {
    let o = small();
    let m = o.model();
    for path in [
        "/usage/tasks/0/rounds",
        "/usage/tasks/0/roles",
        "/usage/days/0/parts",
        "/usage/clauses/0/prs",
        "/usage/tasks_left_out",
        "/ranges/0/items/0/row",
        "/ranges/0/groups/folded/0/issues",
        "/ranges/0/row/bar",
        "/ranges/1/proposal/not_now",
        "/ranges/2/report/landed",
        "/projects/0/unseen/rows/0/paths",
        "/projects/0/unseen/mark/line",
    ] {
        assert!(m.pointer(path).is_some(), "{path}");
    }
    assert_eq!(printed(&o.root, &["model"])["interface"], json!(3));
    let pages = |sample: bool, unread: Value, words: [&str; 4]| {
        json!({"interface": 1, "sample": sample, "lists": LISTS, "unread": unread,
               "words": {"more": words[0], "reading": words[1], "failed": words[2],
                         "again": words[3]}})
    };
    let en = [
        "Show more",
        "Reading\u{2026}",
        "This could not be read. The rest of the screen is as it was.",
        "Try again",
    ];
    // The Japanese words, as escapes: see roles/locale/screen/ja.tsv for them as they are read.
    let ja = [
        "\u{3082}\u{3063}\u{3068}\u{898b}\u{308b}",
        "\u{8aad}\u{307f}\u{8fbc}\u{307f}\u{4e2d}\u{2026}",
        "\u{3053}\u{3053}\u{306f}\u{8aad}\u{3081}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\
         \u{3002}\u{307b}\u{304b}\u{306e}\u{8868}\u{793a}\u{306f}\u{305d}\u{306e}\u{307e}\u{307e}\
         \u{3067}\u{3059}\u{3002}",
        "\u{3082}\u{3046}\u{4e00}\u{5ea6}\u{8aad}\u{3080}",
    ];
    assert_eq!(m["pages"], pages(false, json!([]), en));
    let model = printed(&o.root, &["model", "--lang", "ja"]);
    assert_eq!(model["model"]["pages"], pages(false, json!([]), ja));

    // The sample is paged where there is no state at all, and is that of the sample model.
    let none = tempfile::tempdir().unwrap();
    let root = none.path();
    let sample = printed(root, &["model", "--sample"])["model"].clone();
    let unread = sample["pages"]["unread"].clone();
    assert!(!unread.as_array().unwrap().is_empty());
    assert_eq!(sample["pages"], pages(true, unread.clone(), en));
    let failed = unread[0]["project"].as_str().unwrap();
    let args = ["page", "--list", "unseen", "--project", failed, "--sample"];
    assert_eq!(refused(root, &args), 1);

    let get = |list: &str, args: &[&str], from: Option<&str>| {
        let args = [args, &["--sample", "--limit", "2"]].concat();
        let got = whole(root, list, &args, from);
        assert!(!got.is_empty(), "{list}");
        got
    };
    let of = |v: &Value, key: &str| -> Vec<String> {
        let mut out: Vec<String> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e[key].to_string())
            .collect();
        out.sort();
        out
    };
    let u = &sample["usage"];
    let same = |got: Vec<Value>, old: &Value, key: &str| {
        assert_eq!(of(&json!(got), key), of(old, key), "{key}");
    };
    same(get("tasks", &[], None), &u["tasks"], "task_id");
    same(get("days", &[], None), &u["days"], "day");
    same(get("clauses", &[], None), &u["clauses"], "clause");
    let reviewed = list(u, "/tasks")
        .iter()
        .find(|t| t["rounds"].as_array().is_some_and(|r| !r.is_empty()))
        .unwrap();
    let task = reviewed["task_id"].as_str().unwrap();
    let rounds = get("rounds", &["--task", task], None);
    same(rounds, &reviewed["rounds"], "mode");
    let clause = &u["clauses"][0];
    let number = clause["clause"].to_string();
    let project = clause["project"].as_str().unwrap();
    let args = ["--clause", number.as_str(), "--project", project];
    same(get("prs", &args, None), &clause["prs"], "pr");
    let landed = list(&sample, "/projects")
        .iter()
        .find(|p| p["unseen"].is_object())
        .unwrap();
    let args = ["--project", landed["slug"].as_str().unwrap()];
    same(get("unseen", &args, None), &landed["unseen"]["rows"], "pr");
    for r in list(&sample, "/ranges") {
        let id = r["id"].to_string();
        for list in ["items", "not_now", "report"] {
            // An empty range starts a page too; the others have something to give.
            let empty = list == "items" && r["items"] == json!([]);
            if let Some(from) = r["page_from"][list].as_str().filter(|_| !empty) {
                get(list, &["--range", &id], Some(from));
            }
        }
    }
    let task = sample["one_off"][0]["task_id"].as_str().unwrap();
    get("history", &["--task", task], None);
}
