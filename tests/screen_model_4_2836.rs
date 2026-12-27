//! Declared test of Issue 2836: `makiba screen model --interface 4` gives a first answer that is
//! held to 2,000,000 bytes and does not grow with the record. What it leaves out is read with
//! `makiba screen page --list open`, and an entry too large for a screen with `makiba screen entry`.
//!
//! What is expected of interface 4 is made here from interface 3, by the rules the document gives
//! (`four`, `expected`, `whole`), and compared with what the real program prints on a made ledger;
//! no makibad, no port. Every name and number is made up.

use makiba::db::writer::StateWriter;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const REPO: &str = "example-org/widget";

/// The most bytes of an answer or a page, its line end included, and of all entries together.
const ANSWER_BYTES: usize = 2_000_000;
const ENTRIES_BYTES: usize = 1_900_000;
/// The most bytes of what stands for an entry that is too large.
const TOO_LARGE_BYTES: usize = 4_000;

/// The lists of what is open, in the order they are filled.
const LISTS: [&str; 19] = [
    "answers.entries",
    "merges",
    "hand_merges",
    "setups",
    "requests",
    "band.rows",
    "failures.rows",
    "ranges",
    "one_off",
    "usage.running",
    "pull_requests",
    "projects",
    "settings.main",
    "settings.rest",
    "ready.needs_person",
    "ready.rows",
    "ready.held",
    "ready.not_ready",
    "ready.unranked",
];

const OLD_PAGES: [&str; 10] = [
    "tasks", "rounds", "days", "clauses", "prs", "items", "not_now", "report", "unseen", "history",
];

// ---- the program ---------------------------------------------------------------------------------

fn command(root: &Path, args: &[&str]) -> Output {
    Command::new(MAKIBA)
        .arg("screen")
        .args(args)
        .env("MAKIBA_STATE_DIR", root.join("state"))
        .env("MAKIBA_PERSON_KEY", root.join("config/person.key"))
        .env("MAKIBA_GATE_KEY", root.join("config/gate.key"))
        .env("MAKIBA_APPROVAL_KEY", root.join("config/approval.key"))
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

/// What a call that succeeds prints, and its bytes.
fn printed(root: &Path, args: &[&str]) -> (Value, usize) {
    let out = command(root, args);
    assert!(
        out.status.success(),
        "makiba screen {args:.200?}: {:?} {:.500}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let v = serde_json::from_slice(&out.stdout).unwrap();
    (v, out.stdout.len())
}

/// The exit code of a call that prints nothing on standard output, and a reason on the other.
fn refused(root: &Path, args: &[&str]) -> i32 {
    let out = command(root, args);
    assert!(out.stdout.is_empty(), "{args:.200?} printed something");
    assert!(!out.stderr.is_empty(), "{args:.200?} gives no reason");
    out.status.code().unwrap()
}

/// The model of interface 4, held to what is true of every answer.
fn first(root: &Path, args: &[&str]) -> Value {
    let (mut v, bytes) = printed(root, &[&["model", "--interface", "4"], args].concat());
    assert!(bytes <= ANSWER_BYTES, "the answer has {bytes} bytes");
    assert_eq!(v["interface"], json!(4));
    v["model"].take()
}

fn old(root: &Path, args: &[&str]) -> Value {
    let (mut v, _) = printed(root, &[&["model"], args].concat());
    assert_eq!(v["interface"], json!(3));
    v["model"].take()
}

fn page(root: &Path, list: &str, args: &[&str]) -> Value {
    let all = [&["page", "--list", "open", "--of", list], args].concat();
    let (v, bytes) = printed(root, &all);
    assert!(bytes <= ANSWER_BYTES, "a page of {list} has {bytes} bytes");
    assert_eq!(v["page_interface"], json!(1));
    assert_eq!(v["list"], json!("open"));
    assert!(v["read_at"].as_str().unwrap().ends_with('Z'));
    assert!(v["about"].is_null());
    v
}

/// Every entry of `list` from the cursor `from`, or from its start.
fn paged(root: &Path, list: &str, args: &[&str], from: Option<&str>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut from = from.map(String::from);
    for _ in 0..1000 {
        let mut a = args.to_vec();
        if let Some(f) = &from {
            a.extend(["--from", f]);
        }
        let p = page(root, list, &a);
        out.extend(arr(&p["entries"]).clone());
        from = p["next"].as_str().map(String::from);
        if from.is_none() {
            return out;
        }
        assert!(!arr(&p["entries"]).is_empty(), "{list}: an empty page");
    }
    panic!("{list} has no end");
}

// ---- values --------------------------------------------------------------------------------------

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array()
        .unwrap_or_else(|| panic!("no list: {:.200}", v.to_string()))
}

fn list_at<'a>(v: &'a Value, path: &str) -> &'a [Value] {
    v.pointer(path)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn drop_keys(v: &mut Value, keys: &[&str]) {
    for k in keys {
        v.as_object_mut().unwrap().remove(*k);
    }
}

/// `v` less what moves between two calls: the ages, and the hours a range has run.
fn still(v: &Value) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .filter(|(k, _)| !["age_s", "age_words", "hours", "heartbeat_age_s"].contains(&&***k))
            .map(|(k, v)| (k.clone(), still(v)))
            .collect(),
        Value::Array(a) => a.iter().map(still).collect(),
        _ => v.clone(),
    }
}

/// Where two values differ first, said short: these are large.
fn differs(a: &Value, b: &Value, at: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: HashSet<&String> = x.keys().chain(y.keys()).collect();
            let mut keys: Vec<&String> = keys.into_iter().collect();
            keys.sort();
            keys.into_iter().find_map(|k| match (x.get(k), y.get(k)) {
                (Some(p), Some(q)) => differs(p, q, &format!("{at}/{k:.60}")),
                (p, _) => Some(format!(
                    "{at}/{k:.60} only on the {}",
                    if p.is_some() { "left" } else { "right" }
                )),
            })
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .enumerate()
            .find_map(|(n, (p, q))| differs(p, q, &format!("{at}/{n}"))),
        _ if a == b => None,
        _ => Some(format!(
            "{at}: {:.300} is not {:.300}",
            a.to_string(),
            b.to_string()
        )),
    }
}

fn same(got: &Value, want: &Value, what: &str) {
    if let Some(d) = differs(&still(got), &still(want), "") {
        panic!("{what}: {d}");
    }
}

fn same_lists(got: &[Value], want: &[Value], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: how many");
    same(&json!(got), &json!(want), what);
}

// ---- what interface 4 is made of -----------------------------------------------------------------

/// Beside the model names of every sum, how many there are.
fn count_models(v: &mut Value) {
    if let Some(all) = v["cost_unknown"]["models"].as_array().map(Vec::len) {
        for part in ["cost_unknown", "left_out"] {
            v[part]["models_total"] = json!(all);
        }
    }
    match v {
        Value::Object(o) => o.values_mut().for_each(count_models),
        Value::Array(a) => a.iter_mut().for_each(count_models),
        _ => {}
    }
}

/// The `project` of a group of settings, and of a setting on a page.
fn name_project(v: &mut Value, project: &Value) {
    v["project"] = project.clone();
    if let Some(p) = project.as_str().filter(|p| p.len() > 200) {
        v["project"] = Value::Null;
        v["project_title"] = json!(p.chars().take(200).collect::<String>());
    }
}

/// An entry of interface 3 as interface 4 gives it; `m` is the model it is of.
fn four(list: &str, entry: &Value, m: &Value) -> Value {
    let mut e = entry.clone();
    let unread = |list: &str, key: &str, name: &Value| {
        let mut of = list_at(m, "/pages/unread").iter();
        of.any(|u| u["list"] == list && u[key] == *name)
    };
    if list == "ranges" {
        if arr(&e["items"]).len() > 16 {
            e["row"]["bar"] = Value::Null;
        }
        drop_keys(&mut e, &["items"]);
        for g in e["groups"]["folded"].as_array_mut().unwrap() {
            drop_keys(g, &["issues"]);
        }
        if e["report"].is_object() {
            let r = e["report"].take();
            e["report"] = json!({
                "at": r["at"], "trigger": r["trigger"], "reason": r["reason"],
                "language": r["language"], "waiting_total": list_at(&r, "/waiting").len(),
                "unlanded_total": list_at(&r, "/unlanded").len(),
                "landed_total": list_at(&r, "/landed").len()});
        }
        if e["proposal"].is_object() {
            let left = arr(&e["proposal"]["not_now"]).len();
            drop_keys(&mut e["proposal"], &["not_now"]);
            e["proposal"]["not_now_total"] = json!(left);
        }
        if unread("report", "range", &e["id"]) {
            e["report_unread"] = json!(true);
        }
    }
    if list == "projects" {
        if e["unseen"].is_object() {
            drop_keys(&mut e["unseen"], &["rows", "mark"]);
        }
        if unread("unseen", "project", &e["slug"]) {
            e["unseen_unread"] = json!(true);
        }
    }
    count_models(&mut e);
    e
}

/// The whole list as its pages give it, but for an entry that is too large; `running` are the open
/// runs with a recorded call, in their order.
fn expected(list: &str, m: &Value, running: &[String]) -> Vec<Value> {
    match list {
        "usage.running" => {
            let tasks = list_at(m, "/usage/tasks");
            let of = |id: &String| {
                let mut t = tasks.iter().find(|t| t["task_id"] == **id).unwrap().clone();
                drop_keys(&mut t, &["roles", "rounds", "since_last_round"]);
                count_models(&mut t);
                t
            };
            running.iter().map(of).collect()
        }
        "settings.main" | "settings.rest" => {
            let part = list.rsplit('.').next().unwrap();
            let mut out = Vec::new();
            for g in list_at(m, "/settings/groups") {
                for row in arr(&g[part]) {
                    let mut row = row.clone();
                    name_project(&mut row, &g["project"]);
                    out.push(row);
                }
            }
            out
        }
        _ => list_at(m, &format!("/{}", list.replace('.', "/")))
            .iter()
            .map(|e| four(list, e, m))
            .collect(),
    }
}

/// The list as the answer `m` gives it, a setting with the `project` of its group, and what stands
/// beside it: how many there are, how many are left out, and the cursor.
fn given(m: &Value, list: &str) -> (Vec<Value>, usize, usize, Option<String>) {
    let path = format!("/{}", list.replace('.', "/"));
    let beside = |what: &str| m.pointer(&format!("{path}_{what}")).cloned();
    let number = |what: &str| {
        let v = beside(what).unwrap_or_else(|| panic!("no {path}_{what}"));
        v.as_u64().unwrap() as usize
    };
    let entries = if list.starts_with("settings.") {
        let part = list.rsplit('.').next().unwrap();
        let mut out = Vec::new();
        for g in list_at(m, "/settings/groups") {
            assert!(!arr(&g["main"]).is_empty() || !arr(&g["rest"]).is_empty());
            for row in arr(&g[part]) {
                assert!(row.get("project").is_none());
                let mut row = row.clone();
                row["project"] = g["project"].clone();
                if let Some(t) = g.get("project_title") {
                    row["project_title"] = t.clone();
                }
                out.push(row);
            }
        }
        out
    } else {
        list_at(m, &path).to_vec()
    };
    let next = beside("next").unwrap();
    let next = next.as_str().map(String::from);
    (entries, number("total"), number("left_out"), next)
}

/// The whole model of interface 4 of a record that nothing is left out of, from that of interface
/// 3. `running` as in `expected`; `open`: how many tasks have a recorded call.
fn whole(m: &Value, running: &[String]) -> Value {
    let mut out = m.clone();
    if m["usage"].is_object() {
        let mut overhead = m["usage"]["overhead"].clone();
        count_models(&mut overhead);
        out["usage"] = json!({
            "words": m["usage"]["words"], "period": null, "overhead": overhead,
            "tasks_total": m["usage"]["tasks_total"]});
    }
    for list in LISTS {
        let all = expected(list, m, running);
        let (of, key) = match list.rsplit_once('.') {
            Some((of, key)) => (format!("/{of}"), key),
            None => (String::new(), list),
        };
        let holder = out.pointer_mut(&of).unwrap();
        holder[format!("{key}_total")] = json!(all.len());
        holder[format!("{key}_left_out")] = json!(0);
        holder[format!("{key}_next")] = Value::Null;
        let absent = ["hand_merges", "setups"].contains(&list) && all.is_empty();
        if of != "/settings" && !absent {
            holder[key] = json!(all);
        }
    }
    for part in ["band", "failures"] {
        out[part]["shown"] = json!(arr(&m[part]["shown"]).len());
    }
    let names = [
        ("/top", "needs_you_in"),
        ("/views/pull_requests", "mark_names"),
    ];
    for (of, key) in names.into_iter().chain([("/pages", "unread")]) {
        let holder = out.pointer_mut(of).unwrap();
        holder[format!("{key}_total")] = json!(arr(&holder[key]).len());
    }
    let failed = m["top"]["failed_in"].as_object().unwrap().len();
    out["top"]["failed_in_total"] = json!(failed);
    out["pages"]["lists"]
        .as_array_mut()
        .unwrap()
        .push(json!("open"));
    out
}

/// What `entry` takes of the room, by the rule the document gives: its text and a comma; a setting
/// with a group of its own, a project with a number of landings of 20 digits.
fn size(list: &str, entry: &Value) -> usize {
    let bytes = |v: &Value| v.to_string().len() + 1;
    if list.starts_with("settings.") {
        let mut group = json!({"main": [], "rest": [], "project": entry["project"]});
        if let Some(t) = entry.get("project_title") {
            group["project_title"] = t.clone();
        }
        return bytes(entry) + bytes(&group);
    }
    if list == "projects" && entry["too_large"] != true {
        let longest = "18446744073709551615 to look at later";
        let mut e = entry.clone();
        e["unseen"] = json!({"count": u64::MAX, "words": longest,
            "about": "Changes that landed without you looking at them, in this project's early phase."});
        return bytes(&e);
    }
    bytes(entry)
}

/// The answer and the pages together: each list is the head of the whole one, filled in its order
/// while there is room, and its pages give the rest, none twice. Gives the answer.
fn check(o: &Org, what: &str) -> Value {
    let running = o.running();
    let m3 = old(&o.root, &[]);
    let m4 = first(&o.root, &[]);
    let mut room = ENTRIES_BYTES;
    for list in LISTS {
        let what = format!("{what}, {list}");
        let want = expected(list, &m3, &running);
        let (head, total, left, next) = given(&m4, list);
        assert_eq!(total, want.len(), "{what}: the total");
        assert_eq!(left, total - head.len(), "{what}: left out");
        assert_eq!(next.is_some(), left > 0, "{what}: the cursor");
        let used: usize = head.iter().map(|e| size(list, e)).sum();
        assert!(used <= room, "{what}: {used} bytes in a room of {room}");
        room -= used;
        let mut all = head;
        if let Some(from) = &next {
            let rest = paged(&o.root, list, &[], Some(from));
            let one = size(list, &rest[0]);
            assert!(one > room, "{what}: {one} bytes were left out of {room}");
            all.extend(rest);
        }
        same_lists(&all, &want, &what);
    }
    m4
}

// ---- the ledger ----------------------------------------------------------------------------------

/// Minute `n` of a made-up month, in the form the ledger keeps times.
fn minute(n: i64) -> String {
    format!(
        "2026-11-{:02}T{:02}:{:02}:00.000Z",
        1 + n / 1440,
        n / 60 % 24,
        n % 60
    )
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    /// Project `p`, a range of which is approved under `human`, and prices for the model `m`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        let o = Org { _tmp: tmp, root, w };
        o.project("p", REPO);
        o.set("p", "merge_approval_mode", "human");
        let prices = json!({"m": {"input": 1, "output": 1, "cache_write": 1, "cache_read": 1}});
        o.set("", "usage_prices", &prices.to_string());
        o
    }

    fn project(&self, slug: &str, repo: &str) {
        let url = format!("https://github.com/{repo}");
        self.w.ensure_project(slug, None, Some(&url)).unwrap();
    }

    fn sql(&self, text: &str, p: impl rusqlite::Params) {
        self.w.conn().execute(text, p).unwrap();
    }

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

    fn set(&self, project: &str, key: &str, value: &str) {
        let v = json!({"project": project, "key": key, "value": value});
        self.event("config_set", None, 0, v);
    }

    fn run_of(&self, project: &str, task: &str, title: &str, status: &str) {
        let closed = ["completed", "abandoned"].contains(&status);
        let end = closed.then(|| minute(900));
        self.sql(
            "INSERT INTO runs (task_id, project_id, pattern, title, status, dispatched_at,
                               completed_at)
             VALUES (?1, (SELECT id FROM projects WHERE slug = ?2), 'B', ?3, ?4, ?5, ?6)",
            params![task, project, title, status, minute(1), end],
        );
    }

    fn call(&self, id: &str, task: Option<&str>, model: &str, at: i64) {
        self.sql(
            "INSERT INTO usage_calls (call_id, task_id, role, model, input, output, cache_write,
                                      cache_read, at)
             VALUES (?1, ?2, 'worker', ?3, 1000, 10, 0, 5000, ?4)",
            params![id, task, model, minute(at)],
        );
    }

    /// A makibad that runs, under `human`.
    fn makibad(&self) {
        self.sql(
            "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, subscribed)
             VALUES (1, 4242, '2000-01-01T00:00:00.000Z', '9999-01-01T00:00:00.000Z', 1)",
            [],
        );
        let v = json!({"pid": 4242, "merge_approval_mode": "human"});
        self.event("dispatcher_started", None, 0, v);
    }

    /// The open runs with a recorded call, in the order of the status read.
    fn running(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT task_id FROM runs r WHERE status NOT IN ('completed', 'abandoned')
                   AND EXISTS (SELECT 1 FROM usage_calls u WHERE u.task_id = r.task_id)
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// An entry of `pending`; its id.
    fn pending(&self, kind: &str, status: &str, task: Option<&str>, q: &str, ctx: Value) -> i64 {
        self.sql(
            "INSERT INTO pending (kind, status, run_id, question, context_json, created_at)
             VALUES (?1, ?2, (SELECT id FROM runs WHERE task_id = ?3), ?4, ?5, ?6)",
            params![kind, status, task, q, ctx.to_string(), minute(10)],
        );
        self.w.conn().last_insert_rowid()
    }

    fn question(&self, task: Option<&str>, text: &str) -> i64 {
        let ctx = json!({"background": "Why it is asked.", "if_yes": "It is done.",
                         "if_no": "It is not."});
        self.pending("question", "escalated", task, text, ctx)
    }

    fn merge(&self, pr: i64, reason: &str) -> i64 {
        let ctx = json!({"repo": REPO, "pr": pr, "head": "a".repeat(40), "method": "squash",
                         "reason": reason, "warnings": []});
        self.pending("merge", "open", None, "Merge it?", ctx)
    }

    fn hand_merge(&self, pr: i64, reason: &str) -> i64 {
        let ctx = json!({"repo": REPO, "pr": pr, "head": "b".repeat(40), "hand": true,
                         "cause": "told", "reason": reason, "warnings": []});
        self.pending("merge", "escalated", None, "Merge it by hand?", ctx)
    }

    /// A kept proposal of a setup, one that can be applied unless `more` says otherwise; its read.
    fn setup(&self, name: &str, path: &str, more: Value) -> i64 {
        let mut v = json!({"repo": format!("new-{name}/{name}"), "slug": name, "add_owner": true,
            "owners_read": "", "register": true, "hosts_read": "",
            "hosts": [{"host": "example.com",
                       "sources": [{"kind": "crates", "path": path, "n": 1}]}]});
        for (k, x) in more.as_object().unwrap() {
            v[k] = x.clone();
        }
        self.event("setup_proposed", None, 5, v)
    }

    /// Something that goes wrong, with what it shows as its reason.
    fn anomaly(&self, task: Option<&str>, rule: &str, at: i64, reason: &str) {
        let v = json!({"task_id": task, "rule": rule, "about": {"question": reason}});
        self.event("anomaly_raised", task, at, v);
    }

    fn range(&self, id: i64, status: &str, brief: &str) {
        let approved = status != "proposed";
        self.sql(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 status, approved_by, approved_at, ended_at)
             VALUES (?1, (SELECT id FROM projects WHERE slug = 'p'), 2, 900, ?2, 'secretary', ?3,
                     ?4, ?5, ?6)",
            params![
                id,
                brief,
                status,
                approved.then_some("person"),
                approved.then(|| minute(2)),
                (status == "ended").then(|| minute(3))
            ],
        );
    }

    /// The Issues a range was read with; `left`: left out, and why. The read's id.
    fn read(&self, range: i64, issues: &[i64], left: &[i64]) -> i64 {
        let v = json!({"range_id": range, "complete": true, "through": 0, "repo": REPO});
        let read = self.event("range_read", None, 4, v);
        for (at, issue) in issues.iter().chain(left).enumerate() {
            let taken = at < issues.len();
            self.sql(
                "INSERT INTO range_candidates
                   (range_id, read_id, position, issue, title, body, admitted, left_out_why)
                 VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7)",
                params![
                    range,
                    read,
                    at as i64,
                    issue,
                    format!("Issue {issue}"),
                    taken,
                    (!taken).then_some("closed")
                ],
            );
        }
        read
    }

    /// The run `task` of `range` for `issue`.
    fn item(&self, range: i64, issue: i64, task: &str, status: &str) {
        self.run_of("p", task, "An item", status);
        self.sql(
            "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
            params![task, range],
        );
        let v = json!({"range_id": range, "issue": issue, "task_id": task});
        self.event("belt_dispatched", Some(task), 3, v);
    }

    fn report(&self, range: i64, trigger: &str) {
        let v = json!({"range_id": range, "trigger": trigger, "reason": "budget", "language": "en",
                       "landed": [{"issue": 1, "pr": 11, "text": "One"},
                                  {"issue": 2, "pr": 12, "text": "Two"}],
                       "unlanded": [{"issue": 3, "text": "Three", "why": "not started"}],
                       "waiting": []});
        self.event("range_reported", None, 40, v);
    }

    /// A landing the early phase let through, on a day long past; its mark.
    fn landing(&self, task: &str, pr: Value) -> i64 {
        let v = json!({"repo": REPO, "pr": pr, "head": "a", "task_id": task,
                       "phase_passed": ["tests/a.rs", "tests/b.rs"]});
        let attempt = self.event("merge_attempted", Some(task), 5, v);
        let v = json!({"repo": REPO, "pr": pr, "task_id": task, "attempt": attempt});
        self.event("pr_merged", Some(task), 6, v)
    }

    /// A pull request that landed today.
    fn landed_today(&self, task: &str, pr: i64, title: &str) {
        let v = json!({"repo": REPO, "pr": pr, "task_id": task, "title": title});
        let id = self.event("pr_merged", Some(task), 6, v);
        self.sql(
            "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?1",
            [id],
        );
    }

    fn scan(&self, candidates: Vec<Value>, left_out: Vec<Value>) {
        let v = json!({"trigger": "run_closed", "status": "candidates_found", "error": null,
                       "candidate_count": candidates.len(), "candidates": candidates,
                       "candidates_not_recorded": 0, "left_out": left_out,
                       "left_out_not_recorded": 0});
        self.event("work_discovery_scanned", None, 30, v);
    }

    /// `n` entries in every list, each with a text of about `long` bytes where its kind has one.
    fn fill(&self, n: i64, long: usize) {
        // A quote and a line end are two bytes when printed.
        let text = |what: &str, i: i64| format!("{what} {i} {}", "ab\"\ncd ef".repeat(long / 11));
        let (mut candidates, mut left_out) = (Vec::new(), Vec::new());
        for i in 0..n {
            self.project(&format!("x-{i:03}"), &format!("example-org/x-{i:03}"));
            let task = format!("t-{i:03}");
            self.run_of("p", &task, &text("Task", i), "in_use");
            self.call(&format!("c-{i}"), Some(&task), "m", 100 + i);
            self.question(Some(&task), &text("Shall it?", i));
            self.merge(1000 + i, &text("Allowed:", i));
            self.hand_merge(2000 + i, &text("By hand:", i));
            self.setup(&format!("new-{i:03}"), &text("Cargo", i), json!({}));
            self.anomaly(None, "binary_replaced", 200 + i, &text("Replaced", i));
            self.anomaly(Some(&task), "no_status", 200 + i, &text("Silent", i));
            let status = ["active", "paused"][(i % 2) as usize];
            self.range(100 + i, status, &text("A brief", i));
            self.item(100 + i, 5000 + i, &format!("r-{i:03}"), "completed");
            self.item(100 + i, 6000 + i, &format!("s-{i:03}"), "in_use");
            self.report(100 + i, "paused");
            self.landed_today(&format!("r-{i:03}"), 3000 + i, &text("Landed", i));
            let ready = |issue: i64| {
                json!({"repo": REPO, "issue": issue, "title": text("Ready", i),
                       "clause_id": "G1", "why": "priority", "size": "S"})
            };
            candidates.extend([ready(7000 + i), ready(6000 + i)]);
            left_out.extend([
                json!({"project": "p", "repo": REPO, "issue": 8000 + i, "title": "Waits",
                       "kind": "needs_person", "reason": "waits", "what": text("a word", i)}),
                json!({"project": "p", "repo": REPO, "issue": 9000 + i, "title": "Held",
                       "kind": "blocked", "reason": text("held", i)}),
                json!({"project": format!("x-{i:03}"), "repo": null, "issue": null, "title": null,
                       "kind": "no_repository", "reason": text("none", i)}),
            ]);
        }
        self.scan(candidates, left_out);
        self.call("overhead", None, "m", 50);
    }
}

// ---- the tests -----------------------------------------------------------------------------------

#[test]
fn a_first_answer_and_its_pages_give_every_open_entry_once() {
    // Every list long: the first ones have the room, and one long list does not blank the others.
    let o = Org::new();
    o.at_once(|| o.fill(40, 7_000));
    let m = check(&o, "long texts");
    let (entries, _, left, _) = given(&m, "answers.entries");
    assert_eq!((entries.len(), left), (40, 0));
    let cut = |list: &str| given(&m, list).2 > 0;
    assert!(cut("one_off") && cut("ready.not_ready"));
    assert!(!given(&m, "usage.running").0.is_empty());

    // Very many questions, small ones.
    let o = Org::new();
    o.at_once(|| {
        o.fill(3, 40);
        for i in 0..3000 {
            o.question(None, &format!("Shall it be done, number {i}?"));
        }
    });
    let m = check(&o, "many questions");
    let (entries, total, left, _) = given(&m, "answers.entries");
    assert!(entries.len() > 200 && left > 0);
    assert_eq!(total, 3003);
    // As many as fit where no number is asked, else no more than was asked.
    let all = page(&o.root, "answers.entries", &[]);
    assert!(arr(&all["entries"]).len() > 200);
    assert_eq!(all["total"], json!(3003));
    let few = page(&o.root, "answers.entries", &["--limit", "7"]);
    assert_eq!(arr(&few["entries"]).len(), 7);
    let some = paged(&o.root, "projects", &["--limit", "3"], None);
    assert_eq!(some.len(), 4);
}

#[test]
fn a_short_record_is_given_as_interface_3_has_it() {
    let o = Org::new();
    o.fill(3, 40);
    // Two landings to look at, a proposal with Issues left out, work that ended, and a model with
    // no price.
    o.landing("r-000", json!(41));
    o.landing("r-000", json!(42));
    o.range(200, "proposed", "A proposal.");
    o.read(200, &[21, 22], &[23, 24, 25]);
    o.range(300, "ended", "Ended.");
    o.item(300, 31, "e-1", "completed");
    o.report(300, "ended");
    o.call("no-price", Some("t-000"), "other", 60);
    let m3 = old(&o.root, &[]);
    let m4 = first(&o.root, &[]);
    same(&m4, &whole(&m3, &o.running()), "the made record");
    // What the rules above changed is there to change.
    let r = |id: i64| {
        let mut all = arr(&m4["ranges"]).iter();
        all.find(|r| r["id"] == json!(id)).unwrap()
    };
    assert_eq!(r(200)["proposal"]["not_now_total"], json!(3));
    assert_eq!(r(300)["report"]["landed_total"], json!(2));
    assert_eq!(m4["projects"][0]["unseen"]["count"], json!(2));
    assert_eq!(arr(&m4["usage"]["running"]).len(), 3);
    assert_eq!(m4["usage"]["tasks_total"], json!(3));

    // The sample, which has something of every kind, in both languages and with no state.
    let none = tempfile::tempdir().unwrap();
    let running = ["r1-11", "o-1"].map(String::from);
    for lang in ["en", "ja"] {
        let args = ["--sample", "--lang", lang];
        let m3 = old(none.path(), &args);
        same(&first(none.path(), &args), &whole(&m3, &running), lang);
        for list in LISTS {
            let args = ["--sample", "--lang", lang, "--limit", "2"];
            let got = paged(none.path(), list, &args, None);
            assert!(!got.is_empty());
            same_lists(&got, &expected(list, &m3, &running), list);
        }
    }
    assert!(!none.path().join("state").exists());

    // The plain answer is that of interface 3, and names no page it did not name.
    let m = old(none.path(), &["--sample"]);
    assert_eq!(m["pages"]["lists"], json!(OLD_PAGES));
    for path in [
        "/usage/tasks/0/rounds",
        "/usage/days/0/parts",
        "/usage/clauses/0/prs",
        "/ranges/0/items/0/row",
        "/ranges/0/groups/folded/0/issues",
        "/projects/0/unseen/rows/0/paths",
        "/projects/0/unseen/mark/line",
        "/failures/shown/0/kind",
    ] {
        assert!(m.pointer(path).is_some(), "{path}");
    }
    assert!(m.get("ranges_total").is_none());
}

/// The lists of the answer, a project without its number of landings, which may differ.
fn lists_of(m: &Value) -> Vec<Value> {
    LISTS
        .into_iter()
        .map(|list| {
            let (mut entries, total, left, _) = given(m, list);
            if list == "projects" {
                entries.iter_mut().for_each(|p| drop_keys(p, &["unseen"]));
            }
            json!([list, total, left, entries])
        })
        .collect()
}

#[test]
fn an_older_record_twice_as_long_leaves_the_same_entries() {
    // The older record: tasks that closed, with their calls and clauses; approved work that ended
    // before the newest that did; and landings of days past, looked at and not.
    let older = |o: &Org, from: i64, n: i64| {
        o.at_once(|| {
            for i in from..from + n {
                let task = format!("old-{i:05}");
                o.run_of("p", &task, "An old task", "completed");
                o.call(&format!("old-{i}"), Some(&task), "m", i % 40_000);
                let v = json!({"task_id": task, "goal_clause": 1 + i % 5});
                o.event("delegate_sent", Some(&task), 2, v);
                if i % 5 == 0 {
                    o.range(500 + i, "ended", "Ended long ago.");
                    o.item(500 + i, i, &format!("ended-{i}"), "completed");
                    o.report(500 + i, "ended");
                    o.call(&format!("ended-{i}"), Some(&format!("ended-{i}")), "m", 7);
                }
                let mark = o.landing(&task, json!(20_000 + i));
                if i == from + n / 2 {
                    o.set("p", "phase_seen", &mark.to_string());
                }
            }
        });
    };
    for (long, cut) in [(40, false), (7_000, true)] {
        let o = Org::new();
        o.at_once(|| {
            o.fill(if cut { 40 } else { 3 }, long);
            // Still shown: work that ended with a run that did not, and that of the highest id.
            o.range(50, "ended", "Its last run goes on.");
            o.item(50, 40, "late", "in_use");
            o.call("late", Some("late"), "m", 9);
            o.range(90_000, "ended", "The newest by id.");
            o.item(90_000, 41, "newest", "completed");
            o.sql(
                "UPDATE ranges SET ended_at = ?1 WHERE id = 50",
                [minute(800)],
            );
        });
        older(&o, 0, 300);
        let before = first(&o.root, &[]);
        older(&o, 300, 300);
        let after = first(&o.root, &[]);
        same(
            &json!(lists_of(&after)),
            &json!(lists_of(&before)),
            "twice the older record",
        );
        let left: usize = LISTS.iter().map(|l| given(&after, l).2).sum();
        assert_eq!(left > 0, cut);
        let tasks = |m: &Value| m["usage"]["tasks_total"].as_i64().unwrap();
        assert!(tasks(&before) < tasks(&after));
        if !cut {
            let ranges = given(&after, "ranges").0;
            let ids: Vec<i64> = ranges.iter().map(|r| r["id"].as_i64().unwrap()).collect();
            assert_eq!(ids, [50, 100, 101, 102, 90_000]);
        }
    }
}

#[test]
fn one_digit_more_of_landings_pushes_no_project_out() {
    let o = Org::new();
    let question = o.question(None, "x");
    o.at_once(|| {
        for i in 0..40 {
            o.project(&format!("x-{i:03}"), &format!("example-org/x-{i:03}"));
        }
        o.run_of("p", "old", "An old task", "completed");
        for pr in 1..=9 {
            o.landing("old", json!(pr));
        }
    });
    let projects = |long: usize| {
        let text = "x".repeat(long);
        o.sql(
            "UPDATE pending SET question = ?1 WHERE id = ?2",
            params![text, question],
        );
        let m = first(&o.root, &[]);
        let (entries, _, left, _) = given(&m, "projects");
        assert_eq!(given(&m, "answers.entries").2, 0);
        let count = m["projects"][0]["unseen"]["count"].clone();
        (entries.len(), left, count)
    };
    // The longest question beside which as many projects as in the middle are given.
    let (mut fits, mut over) = (1_860_000, 1_890_000);
    let most = projects(fits).0;
    assert!(most > 1 && projects(over).0 < most);
    while over - fits > 1 {
        let middle = (fits + over) / 2;
        if projects(middle).0 == most {
            fits = middle;
        } else {
            over = middle;
        }
    }
    let nine = [projects(fits), projects(over)];
    assert!(nine[0].0 > nine[1].0 && nine[1].1 > 0);
    assert_eq!(nine[0].2, json!(9));
    o.landing("old", json!(10));
    let ten = [projects(fits), projects(over)];
    assert_eq!(ten[0].2, json!(10));
    for (nine, ten) in nine.iter().zip(&ten) {
        assert_eq!((nine.0, nine.1), (ten.0, ten.1));
    }
}

/// `entry` with each answer line bound to the version it has.
fn bound(entry: &Value) -> Value {
    let mut e = entry.clone();
    let version = e["version"].as_str().unwrap_or_default().to_string();
    let lines = e.get_mut("lines").and_then(Value::as_object_mut);
    for line in lines.into_iter().flatten() {
        if let Some(l) = line.1.as_str().filter(|l| l.starts_with("makiba answer")) {
            *line.1 = json!(format!("{l} --shown {version}"));
        }
    }
    e
}

/// What `words` of a too large entry names, as the arguments of `makiba screen`.
fn command_in(entry: &Value) -> Vec<String> {
    let words = entry["words"].as_str().unwrap();
    let (_, line) = words.split_once("makiba screen ").unwrap();
    line.split(' ').map(String::from).collect()
}

/// Every text of `v` that is an answer line, anywhere in it.
fn answer_lines(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.starts_with("makiba answer") => out.push(s.clone()),
        Value::Object(o) => o.values().for_each(|v| answer_lines(v, out)),
        Value::Array(a) => a.iter().for_each(|v| answer_lines(v, out)),
        _ => {}
    }
}

/// That the entry `at` of `list` is too large in the answer and on the page, that the entries
/// beside it are given, and that `screen entry` prints it whole with `commands`.
fn check_too_large(
    o: &Org,
    m: [&Value; 2],
    list: &str,
    at: usize,
    kind: &str,
    commands: &[String],
) {
    let what = format!("{kind} in {list}");
    let [m3, m4] = m;
    let want = expected(list, m3, &o.running());
    let (entries, _, _, _) = given(m4, list);
    let (e, bytes) = (&entries[at], entries[at].to_string().len());
    assert_eq!(e["too_large"], json!(true), "{what}");
    assert!(bytes < TOO_LARGE_BYTES, "{what}: {bytes} bytes");
    assert_eq!(e["kind"], json!(kind), "{what}");
    let id = e["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    let title = e["title"].as_str().unwrap_or_default();
    assert!(!title.is_empty() && title.chars().count() <= 200, "{what}");
    let keys = e.as_object().unwrap().keys().map(String::as_str);
    let keys: Vec<&str> = keys.filter(|k| !k.starts_with("project")).collect();
    let names = ["id", "kind", "title", "too_large", "words"];
    assert_eq!(keys, names, "{what}");

    let pages = paged(&o.root, list, &[], None);
    same(&pages[at], e, &format!("{what}: the page"));
    assert_eq!(pages.len(), want.len());
    for (n, (got, want)) in pages.iter().zip(&want).enumerate() {
        if got["too_large"] != true {
            same(got, want, &format!("{what}: entry {n} beside it"));
        }
    }

    let asked = command_in(e);
    assert_eq!(asked, ["entry", "--of", list, "--id", id]);
    let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
    let (v, _) = printed(&o.root, &asked);
    assert_eq!((&v["interface"], &v["of"]), (&json!(4), &json!(list)));
    same(&v["entry"], &bound(&want[at]), &format!("{what}: whole"));
    assert_eq!(v["commands"], json!(commands), "{what}: the commands");
    let mut lines = Vec::new();
    answer_lines(&v, &mut lines);
    let version = v["entry"]["version"].as_str().unwrap_or("none");
    let shown = format!(" --shown {version}");
    assert!(lines.iter().all(|l| l.ends_with(&shown)), "{what}");
}

fn place_of(list: &[Value], key: &str, v: Value) -> usize {
    list.iter()
        .position(|e| e[key] == v)
        .unwrap_or_else(|| panic!("no entry with {key} {v}"))
}

#[test]
fn a_question_a_prompt_and_a_step_too_large_to_show_are_read_and_acted_on_by_command() {
    let o = Org::new();
    let big = "x".repeat(ENTRIES_BYTES);
    o.run_of("p", "t-1", "One", "in_use");
    o.range(5, "paused", "A brief.");
    let q = o.question(Some("t-1"), &big);
    let screen = |kind: &str| {
        let id = o.pending(kind, "escalated", Some("t-1"), &big, json!({}));
        o.sql(
            "UPDATE pending SET prompt_text = 'a screen' WHERE id = ?1",
            [id],
        );
        id
    };
    let prompt = screen("prompt");
    let unknown = screen("question");
    // The stored command is not the one its parts give, and is not taken.
    let ctx = json!({"by": "shell_step", "shell": {"step": "setting", "key": "artifact_language",
                     "value": "ja", "project": "p", "command": "echo stored"}});
    let step = o.pending("question", "escalated", None, &big, ctx);
    let small = o.question(Some("t-1"), "A short one?");
    let (m3, m4) = (old(&o.root, &[]), first(&o.root, &[]));
    let all = arr(&m3["answers"]["entries"]);
    let answer = |id: i64, what: &str| {
        let e = &all[place_of(all, "id", json!(id))];
        let version = e["version"].as_str().unwrap();
        format!("makiba answer {id} {what} --shown {version}")
    };
    let set = "makiba config set artifact_language ja --project p".to_string();
    for (id, kind, commands) in [
        (
            q,
            "question",
            ["yes", "no", "explain"].map(|a| answer(q, a)).to_vec(),
        ),
        (
            prompt,
            "question",
            ["yes", "no"].map(|a| answer(prompt, a)).to_vec(),
        ),
        (unknown, "step", vec![]),
        (step, "step", vec![set, answer(step, "explain")]),
    ] {
        let at = place_of(all, "id", json!(id));
        check_too_large(&o, [&m3, &m4], "answers.entries", at, kind, &commands);
    }
    let last = given(&m4, "answers.entries").0;
    assert_eq!(last.last().unwrap()["id"], json!(small));

    // A question that offers to go on with paused work.
    let ctx = json!({"by": "makibad", "stop_line": "pause", "range_id": 5, "key": "pause:5"});
    let why = "the merge gate refused two pull requests of the range in a row";
    let text = format!("makibad paused range 5: {why}. {big}");
    let stop = o.pending("question", "escalated", None, &text, ctx);
    let m3 = old(&o.root, &[]);
    let e = &arr(&m3["answers"]["entries"])[5];
    let shown = e["version"].as_str().unwrap();
    let mut commands: Vec<String> = ["yes", "no", "explain"]
        .iter()
        .map(|a| format!("makiba answer {stop} {a} --shown {shown}"))
        .collect();
    assert!(e["resume"].is_object());
    commands.push("makiba range resume 5".into());
    let m4 = first(&o.root, &[]);
    check_too_large(&o, [&m3, &m4], "answers.entries", 5, "question", &commands);

    // Asked in other words: the same entry, and no line answers the text that is gone.
    let one = |m: &Value| given(m, "answers.entries").0[0].clone();
    let before = one(&m4);
    let version = m3["answers"]["entries"][0]["version"].clone();
    let text = format!("y{big}");
    o.sql(
        "UPDATE pending SET question = ?1 WHERE id = ?2",
        params![text, q],
    );
    let after = one(&first(&o.root, &[]));
    assert_eq!(after["id"], before["id"]);
    let asked = command_in(&before);
    let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
    let (v, _) = printed(&o.root, &asked);
    let mut lines = Vec::new();
    answer_lines(&v, &mut lines);
    // Once in the entry's own lines and once among the commands.
    assert_eq!(lines.len(), 6);
    let now = v["entry"]["version"].as_str().unwrap();
    assert_ne!(json!(now), version);
    let shown = format!(" --shown {now}");
    assert!(lines.iter().all(|l| l.ends_with(&shown)));

    // The command keeps the language of the call that named it, and finds the entry in it.
    for lang in ["en", "ja"] {
        let e = one(&first(&o.root, &["--lang", lang]));
        assert_eq!(e["id"], before["id"]);
        let asked = command_in(&e);
        assert_eq!(asked[5..], ["--lang", lang]);
        let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
        let (v, _) = printed(&o.root, &asked);
        let whole = old(&o.root, &["--lang", lang])["answers"]["entries"][0].take();
        assert_eq!(v["entry"]["heading"], whole["heading"]);
    }
}

#[test]
fn every_other_kind_too_large_to_show_is_read_and_acted_on_by_command() {
    let o = Org::new();
    let big = "x".repeat(ENTRIES_BYTES);
    let line = |s: &str| s.to_string();
    o.makibad();
    let merge = o.merge(7, &big);
    o.merge(8, "Allowed.");
    o.hand_merge(9, &big);
    o.hand_merge(10, "By hand.");
    let read = o.setup("a", &big, json!({}));
    o.setup("b", &big, json!({"owners_read": "someone-else"}));
    o.setup("c", &big, json!({"slug": null}));
    o.setup("d", "Cargo.toml", json!({}));
    o.anomaly(None, "binary_replaced", 7, &big);
    o.range(1, "proposed", &big);
    let shown = o.read(1, &[21], &[22]);
    o.range(2, "active", &big);
    o.range(3, "active", "A brief.");
    o.set("p", "network_hosts", &"h".repeat(ENTRIES_BYTES / 2));
    o.scan(
        vec![],
        vec![
            json!({"project": "p", "repo": null, "issue": null, "title": null,
                   "kind": "unreadable", "reason": big}),
            json!({"project": "p", "repo": null, "issue": null, "title": null,
                   "kind": "unreadable", "reason": "small"}),
        ],
    );
    let (m3, m4) = (old(&o.root, &[]), first(&o.root, &[]));
    let m = [&m3, &m4];

    let version = m3["merges"][0]["version"].as_str().unwrap();
    let commands = [
        format!("makiba merge approve {merge}"),
        format!("makiba answer {merge} explain --shown {version}"),
    ];
    check_too_large(&o, m, "merges", 0, "merge", &commands);
    check_too_large(&o, m, "hand_merges", 0, "hand_merge", &[]);
    let commands = [format!("makiba setup new-a/a --slug a --read {read}")];
    check_too_large(&o, m, "setups", 0, "setup", &commands);
    assert!(m3["setups"][1]["approve"].is_null());
    check_too_large(&o, m, "setups", 1, "setup", &[]);
    check_too_large(&o, m, "setups", 2, "setup", &[]);
    let at = place_of(arr(&m3["band"]["rows"]), "kind", json!("binary_replaced"));
    let look = "makiba send secretary 'Please look at binary_replaced.'";
    check_too_large(&o, m, "band.rows", at, "failure", &[line(look)]);
    let approve = format!("makiba range approve 1 --read {shown} --mode human");
    check_too_large(&o, m, "ranges", 0, "proposal", &[approve]);
    let commands = [line("makiba range pause 2"), line("makiba range end 2")];
    check_too_large(&o, m, "ranges", 1, "range", &commands);
    check_too_large(&o, m, "ready.unranked", 0, "issue", &[]);
    let (list, at) = ["settings.main", "settings.rest"]
        .into_iter()
        .find_map(|list| {
            let all = expected(list, &m3, &[]);
            let of = |e: &Value| e["key"] == "network_hosts" && e["project"] == "p";
            Some((list, all.iter().position(of)?))
        })
        .unwrap();
    let set = "makiba config set network_hosts <value> --project p";
    check_too_large(&o, m, list, at, "setting", &[line(set)]);
}

#[test]
fn a_ready_issue_of_many_projects_gives_a_line_for_each() {
    let o = Org::new();
    // No hex digit in the long part: the mask of keys hashes every window of a run of those.
    let slugs: Vec<String> = (0..20)
        .map(|n| format!("s{n:02}-{}", "x".repeat(25_000)))
        .collect();
    for s in &slugs {
        o.project(s, "example-org/shared");
    }
    let ready = |issue: i64| json!({"repo": "example-org/shared", "issue": issue, "title": "Do it", "size": "S"});
    let mut own = ready(6);
    own["repo"] = json!(REPO);
    o.scan(vec![ready(5), own], vec![]);
    let (m3, m4) = (old(&o.root, &[]), first(&o.root, &[]));
    let commands: Vec<String> = slugs
        .iter()
        .map(|s| {
            format!(
                "makiba send secretary 'Please take up example-org/shared#5 for the project {s}.'"
            )
        })
        .collect();
    check_too_large(&o, [&m3, &m4], "ready.rows", 0, "issue", &commands);
}

#[test]
fn an_entry_of_exactly_the_bound_is_whole_on_its_page() {
    // The value stands twice in its row, so one of two projects gives an even number to fill.
    let mut met = 0;
    for slug in ["q", "qq"] {
        let o = Org::new();
        o.project(slug, "example-org/gadget");
        let measure = |long: usize| {
            o.set(slug, "network_hosts", &"h".repeat(long));
            let find = |all: Vec<Value>| {
                let mut all = all.into_iter();
                all.find(|e| {
                    e["project"] == slug && (e["key"] == "network_hosts" || e["too_large"] == true)
                })
            };
            for list in ["settings.main", "settings.rest"] {
                if let Some(e) = find(paged(&o.root, list, &[], None)) {
                    return (list, e);
                }
            }
            panic!("no such setting");
        };
        let (list, small) = measure(1000);
        let room = ENTRIES_BYTES - size(list, &small);
        if room % 2 == 1 {
            continue;
        }
        met += 1;
        let long = 1000 + room / 2;
        let (_, e) = measure(long);
        assert_eq!(size(list, &e), ENTRIES_BYTES);
        assert_eq!(e["value"].as_str().unwrap().len(), long);
        // No room for it in the answer, beside anything at all: left out, and not too large.
        let m = first(&o.root, &[]);
        let (entries, _, left, next) = given(&m, list);
        assert!(left > 0 && entries.iter().all(|e| e["too_large"] != true));
        let rest = paged(&o.root, list, &[], next.as_deref());
        assert_eq!(rest[0]["value"].as_str().unwrap().len(), long);
        assert_eq!(rest.len(), left);

        let (_, e) = measure(long + 1);
        assert_eq!(e["too_large"], json!(true));
        let (entries, _, left, _) = given(&first(&o.root, &[]), list);
        assert_eq!(left, 0);
        assert!(entries.contains(&e));
    }
    assert!(met > 0);
}

#[test]
fn what_could_not_be_read_is_said_by_the_entry_itself() {
    let o = Org::new();
    o.at_once(|| {
        for n in 0..51 {
            let slug = format!("x-{n:03}");
            o.project(&slug, &format!("example-org/{slug}"));
            o.run_of(&slug, &format!("t-{n}"), "Work", "completed");
            // A pull request that has no number: its row cannot be read.
            o.landing(&format!("t-{n}"), json!("none"));
        }
        o.range(3, "paused", "A brief.");
        o.report(3, "paused");
        o.sql(
            "UPDATE events SET occurred_at = x'FF' WHERE kind = 'range_reported'",
            [],
        );
    });
    let m = first(&o.root, &[]);
    assert_eq!(arr(&m["pages"]["unread"]).len(), 50);
    assert_eq!(m["pages"]["unread_total"], json!(52));
    for all in [
        given(&m, "projects").0,
        paged(&o.root, "projects", &[], None),
    ] {
        assert_eq!(all.len(), 52);
        for p in &all {
            assert!(p["unseen"].is_null());
            let failed = p["slug"] != "p";
            assert_eq!(p.get("unseen_unread"), failed.then_some(&json!(true)));
        }
    }
    for all in [given(&m, "ranges").0, paged(&o.root, "ranges", &[], None)] {
        assert!(all[0]["report"].is_null());
        assert_eq!(all[0]["report_unread"], json!(true));
    }
}

#[test]
fn the_landings_not_looked_at_are_counted_as_interface_3_lists_them() {
    let o = Org::new();
    o.project("q", "example-org/gadget");
    o.run_of("p", "t-1", "One", "completed");
    o.run_of("p", "t-2", "Two", "completed");
    o.landing("t-1", json!(1));
    // Followed by two runs: the first landing stands for both, before the mark and after it.
    let seen = o.landing("t-1", json!(2));
    o.landing("t-2", json!(2));
    for (task, pr) in [("t-1", 3), ("t-1", 4), ("t-2", 4)] {
        o.landing(task, json!(pr));
    }
    let counts = |m: &Value| -> Vec<Value> {
        let of = |p: &Value| p["unseen"].get("count").cloned().unwrap_or_default();
        arr(&m["projects"]).iter().map(of).collect()
    };
    for (mark, count) in [(0, json!(4)), (seen, json!(2)), (i64::MAX, Value::Null)] {
        o.set("p", "phase_seen", &mark.to_string());
        let (m3, m4) = (old(&o.root, &[]), first(&o.root, &[]));
        assert_eq!(counts(&m4), [count, Value::Null]);
        assert_eq!(counts(&m4), counts(&m3));
    }
}

#[test]
fn a_name_of_any_length_leaves_the_bounds_as_they_are() {
    let o = Org::new();
    let name = "n".repeat(300_000);
    o.project(&name, "example-org/gadget");
    o.set(&name, "network_hosts", &"h".repeat(ENTRIES_BYTES / 2));
    o.at_once(|| {
        // Past the fold, three rows by their age: the newest failure is the first.
        for n in 0..3 {
            let task = format!("t-{n}");
            o.run_of("p", &task, "Work", "in_use");
            o.anomaly(Some(&task), "no_status", 500 + n, "Silent.");
        }
        o.run_of(&name, "t-far", "Work", "in_use");
        o.anomaly(Some("t-far"), "no_status", 100, "Silent.");
        o.run_of("p", "t-near", "Work", "in_use");
        o.anomaly(Some("t-near"), "no_status", 99, "Silent.");
    });
    let m = first(&o.root, &[]);
    assert_eq!(m["failures"]["shown"], json!(3));
    let words = &m["failures"]["words"];
    assert_eq!(words["more_stuck"], json!("2 stuck (p, 1 more)"));
    // That makibad does not run is a failure of the organization.
    assert_eq!(m["top"]["failed_in"], json!({"organization": 1, "p": 4}));
    assert_eq!(m["top"]["failed_in_total"], json!(3));
    let rows = ["settings.main", "settings.rest"].map(|list| {
        let rows = paged(&o.root, list, &[], None);
        for e in &rows {
            assert!(e["project"].as_str().is_none_or(|p| p.len() <= 200));
        }
        rows
    });
    let too_large = rows.concat().into_iter().find(|e| e["too_large"] == true);
    let e = too_large.unwrap();
    assert!(e["project"].is_null());
    assert_eq!(e["project_title"], json!("n".repeat(200)));
    let bytes = size("settings.rest", &e);
    assert!(bytes < TOO_LARGE_BYTES, "{bytes} bytes with its group");
}

#[test]
fn names_are_given_up_to_a_number_and_counted_beyond() {
    let o = Org::new();
    o.at_once(|| {
        for n in 0..51 {
            let slug = format!("x-{n:03}");
            o.project(&slug, &format!("example-org/{slug}"));
            let task = format!("t-{n:03}");
            o.run_of(&slug, &task, "Work", "in_use");
            // Of another task: work that waits for the person is not stuck.
            let asks = format!("q-{n:03}");
            o.run_of(&slug, &asks, "Work", "in_use");
            o.question(Some(&asks), "Shall it?");
            // The last ones by name have the most failures.
            for rule in &["no_status", "gone", "error"][..if n >= 49 { n - 47 } else { 1 }] {
                o.anomaly(Some(&task), rule, 100 + n as i64, "Silent.");
            }
        }
        for (range, items) in [(16, 16), (17, 17)] {
            o.range(range, "active", "A brief.");
            for i in 0..items {
                let task = format!("i-{range}-{i}");
                o.item(range, 100 * range + i, &task, "completed");
            }
        }
        for n in 0..6 {
            let model = format!("model-{n}-{}", "k".repeat(80));
            o.call(&format!("c-{n}"), Some("t-000"), &model, 10);
        }
        o.call("c-m", Some("t-001"), "m", 10);
    });
    let (m3, m4) = (old(&o.root, &[]), first(&o.root, &[]));
    let top = &m4["top"];
    assert_eq!(top["needs_you_in_total"], json!(51));
    let some = &arr(&m3["top"]["needs_you_in"])[..50];
    assert_eq!(top["needs_you_in"], json!(some));
    // Beside the projects, the organization, whose makibad does not run.
    assert_eq!(top["failed_in_total"], json!(52));
    let failed = top["failed_in"].as_object().unwrap();
    assert_eq!(failed.len(), 50);
    assert_eq!((&failed["x-049"], &failed["x-050"]), (&json!(2), &json!(3)));
    // Of equal ones the first by name.
    assert!(failed.contains_key("x-046") && !failed.contains_key("x-047"));

    // Three rows are shown: the stuck ones of the others are named by five projects.
    let words = m4["failures"]["words"]["more_stuck"].as_str().unwrap();
    let past = arr(&m3["failures"]["rows"])[3..].iter();
    let stuck: Vec<&Value> = past.filter(|r| r["unattended"] == true).collect();
    let mut names: Vec<&str> = Vec::new();
    for p in stuck.iter().filter_map(|r| r["project"].as_str()) {
        if !names.contains(&p) {
            names.push(p);
        }
    }
    let more = names.len() - 5;
    let named = names[..5].join(", ");
    let want = format!("{} stuck ({named}, {more} more)", stuck.len());
    assert!(more > 40 && words == want, "{words} is not {want}");

    let bar = |n: usize| &m4["ranges"][n]["row"]["bar"];
    assert_eq!(arr(bar(0)).len(), 16);
    assert!(bar(1).is_null());

    let running = arr(&m4["usage"]["running"]);
    assert_eq!(running.len(), 2);
    for part in ["cost_unknown", "left_out"] {
        let models = arr(&running[0][part]["models"]);
        assert_eq!(models.len(), 5);
        let long = |m: &Value| m.as_str().unwrap().chars().count();
        assert!(models.iter().all(|m| long(m) == 60));
        assert_eq!(running[0][part]["models_total"], json!(6));
    }
    assert_eq!(running[1]["cost"], m3["usage"]["tasks"][1]["cost"]);
}

#[test]
fn a_list_that_changed_and_a_call_out_of_form_say_so_by_their_exit_code() {
    let o = Org::new();
    o.fill(3, 40);
    let next = |list: &str| {
        let p = page(&o.root, list, &["--limit", "1"]);
        p["next"].as_str().unwrap().to_string()
    };
    let follow = |list: &str, from: &str| {
        let args = ["page", "--list", "open", "--of", list, "--from", from];
        command(&o.root, &args).status.code().unwrap()
    };
    // A change inside an entry is none of the list; one that came is.
    let from = next("answers.entries");
    o.sql(
        "UPDATE pending SET question = 'Another?' WHERE kind = 'question'",
        [],
    );
    assert_eq!(follow("answers.entries", &from), 0);
    o.question(None, "One more?");
    assert_eq!(follow("answers.entries", &from), 7);
    let args = ["--of", "answers.entries", "--from", &from];
    let args = [&["page", "--list", "open"], &args[..]].concat();
    assert_eq!(refused(&o.root, &args), 7);

    // Two that differ in their reason alone, and change places.
    let left = |reason: &str| {
        json!({"project": "p", "repo": REPO, "issue": 5, "title": "One",
                                      "kind": "blocked", "reason": reason})
    };
    o.scan(vec![], vec![left("first"), left("second")]);
    let from = next("ready.not_ready");
    o.scan(vec![], vec![left("first"), left("second")]);
    assert_eq!(follow("ready.not_ready", &from), 0);
    o.scan(vec![], vec![left("second"), left("first")]);
    assert_eq!(follow("ready.not_ready", &from), 7);

    let from = next("projects");
    let with = ["--from", &from];
    let open = ["page", "--list", "open"];
    let of = |more: &[&'static str]| [&open[..], more].concat();
    let id = "0".repeat(32);
    for args in [
        vec!["model", "--interface", "3"],
        vec!["model", "--interface", "5"],
        vec!["model", "--interface", "four"],
        vec!["model", "--interface", "4", "--limit", "5"],
        vec!["model", "--of", "merges"],
        vec!["history", "--task", "t-000", "--interface", "4"],
        vec!["page", "--list", "tasks", "--interface", "4"],
        vec!["page", "--list", "tasks", "--of", "merges"],
        of(&[]),
        of(&["--of", "nothing"]),
        of(&["--of", "merges", "--project", "p"]),
        of(&["--of", "merges", "--task", "t-000"]),
        of(&["--of", "merges", "--from", "nothing"]),
        [&open[..], &["--of", "merges"], &with[..]].concat(),
        // A cursor of the sample's list is none of the record's, and the other way round.
        [&open[..], &["--of", "projects", "--sample"], &with[..]].concat(),
        vec!["entry", "--of", "merges"],
        vec!["entry", "--id", &id],
        vec!["entry", "--of", "nothing", "--id", &id],
        vec!["entry", "--of", "merges", "--id", &id, "--limit", "5"],
    ] {
        assert_eq!(refused(&o.root, &args), 2, "{args:?}");
    }
    let args = ["entry", "--of", "merges", "--id", &id];
    assert_eq!(refused(&o.root, &args), 3);

    // No record at all is not an empty one.
    let gone = tempfile::tempdir().unwrap();
    assert_eq!(refused(gone.path(), &["model", "--interface", "4"]), 1);
    assert_eq!(refused(gone.path(), &of(&["--of", "merges"])), 1);
    assert!(!gone.path().join("state").exists());
}
