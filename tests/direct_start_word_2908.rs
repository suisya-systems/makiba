//! Issue 2908: the secretary's direct start (`dispatch`) of an Issue that came from a request for
//! new work, or may have, waits for the person's yes, held by makibad. The numbers of the sections
//! are the design's cases.
//!
//! The door and the belt run in this process on the stand-in base. `gh` is a stand-in script that
//! keeps the Issues of one repository in a file, so no test reaches the network, opens a port or a
//! socket. The cases run one at a time: they share that file.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event or a file.
const WAIT: Duration = Duration::from_secs(90);
const LONG_AGO: &str = "2026-11-01T00:00:00Z";
/// The account of `gh`, and a stranger's.
const ME: i64 = 1;
const OTHER: i64 = 2;
const REQUEST: &str = "Request: (makiba-request-1)\n";
const UNKNOWN: &str = "follows from work makibad could not read";

/// The Issues are `issues` of `state.json`, each by its number: what `gh issue` answers, and `who`
/// wrote it as GraphQL answers. One with `fail` is not given by `gh issue view`, one with `hang`
/// never answers, and of one with `nowho` GitHub does not say who wrote it. Every call but a write
/// is a line of `calls`: its kind and its numbers. A file `hold-<kind>-<n>` holds the first such
/// call about Issue n: it becomes `held-<kind>-<n>`, and the call goes on once that is gone.
const STAND_IN: &str = r##"#!/usr/bin/env python3
import json, os, re, sys, time

a = sys.argv[1:]
root = os.environ["FAKE_GH_DIR"]
path = os.path.join(root, "state.json")

def load():
    return json.load(open(path))

def fail(why):
    sys.stderr.write("gh: %s\n" % why)
    sys.exit(1)

def called(kind, numbers):
    with open(os.path.join(root, "calls"), "a") as h:
        h.write(" ".join([kind] + numbers) + "\n")

def hold(kind, n):
    held = os.path.join(root, "held-%s-%s" % (kind, n))
    try:
        os.rename(os.path.join(root, "hold-%s-%s" % (kind, n)), held)
    except FileNotFoundError:
        return
    for _ in range(1200):
        if not os.path.exists(held):
            return
        time.sleep(0.05)

if a[0] == "pr":
    print("[]")
    sys.exit(0)
if a[:2] == ["issue", "list"]:
    of = a[a.index("--state") + 1].upper()
    print(json.dumps([i for i in load()["issues"].values() if i["state"] == of]))
    sys.exit(0)
if a[:2] == ["issue", "view"]:
    called("view", [a[2]])
    i = load()["issues"].get(a[2])
    if i is None or i.get("fail"):
        fail("no answer")
    if i.get("hang"):
        time.sleep(120)
    hold("view", a[2])
    print(json.dumps(i))
    sys.exit(0)
if a == ["api", "--hostname", "github.com", "user"]:
    called("user", [])
    print(json.dumps({"id": 1, "type": "User"}))
    sys.exit(0)
if a[:2] == ["api", "graphql"]:
    asked = {}
    for x in a:
        m = re.fullmatch(r"n(\d+)=(\d+)", x)
        if m:
            asked["i" + m[1]] = m[2]
    called("who", list(asked.values()))
    out = {}
    for k, n in asked.items():
        i = load()["issues"].get(n)
        if i is None:
            fail("Could not resolve to an issue or pull request with the number of " + n)
        out[k] = None if i.get("nowho") else i["who"]
    for n in asked.values():
        hold("who", n)
    print(json.dumps({"data": {"repository": out, "nodes": []}}))
    sys.exit(0)
if a[:3] != ["api", "--hostname", "github.com"]:
    sys.exit("unexpected call: %r" % a)
rest = a[3:]
sent = None
if rest[0] == "--method":
    rest, sent = [rest[2]], json.load(open(rest[4]))
parts = rest[0].split("/")
state = load()
issues = state["issues"]

def shown(i):
    return {"number": i["number"], "title": i["title"], "body": i["body"], "labels": i["labels"],
            "state": i["state"].lower(), "comments": 0, "user": {"login": "someone"},
            "created_at": i["createdAt"], "updated_at": i["createdAt"],
            "html_url": "https://github.com/%s/issues/%d" % ("/".join(parts[1:3]), i["number"])}

if sent is None:
    if len(parts) != 5 or parts[4] not in issues:
        fail("Not Found (HTTP 404)")
    print(json.dumps(shown(issues[parts[4]])))
    sys.exit(0)
if len(parts) == 4:
    n = str(state["next"])
    state["next"] += 1
    empty = {"totalCount": 0, "pageInfo": {"hasNextPage": False}, "nodes": []}
    issues[n] = {"number": int(n), "title": "", "body": "", "state": "OPEN", "milestone": None,
                 "labels": [{"name": "bug"}], "comments": [],
                 "createdAt": "2026-11-01T00:00:00Z", "updatedAt": "2026-11-01T00:00:00Z",
                 "who": {"number": int(n), "author": {"__typename": "User", "databaseId": 1},
                         "lastEditedAt": None, "userContentEdits": empty, "timelineItems": empty,
                         "comments": {"nodes": []}}}
else:
    n = parts[4]
for k in ("title", "body"):
    if k in sent:
        issues[n][k] = sent[k]
with open(path + ".new", "w") as h:
    json.dump(state, h)
os.rename(path + ".new", path)
print(json.dumps(shown(issues[n])))
"##;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The folder the tests share: the stand-in, its file, the goal ledgers and the workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "goals/o", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "20");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn user(id: i64) -> Value {
    json!({"__typename": "User", "databaseId": id})
}

/// An Issue's text in the form `makibad` takes, with `lines` at its end.
fn body(lines: &str) -> String {
    format!(
        "## Why\nIt is slow.\n\n## Definition of done\n- It is fast.\n\n## Goal clause\n\n- G1 Ship small\n\nModel: sonnet\n{lines}"
    )
}

fn dispatch_args(slug: &str, task: &str, issue: Option<i64>) -> Value {
    let mut args = json!({"kind": "code", "task_id": task, "title": "fix", "project": slug,
                          "brief": "Secretary brief."});
    if let Some(n) = issue {
        args["issue"] = json!(n);
    }
    args
}

/// An entry about a direct start.
#[derive(Debug, Clone)]
struct Entry {
    id: i64,
    status: String,
    context: Value,
}

struct Org {
    tmp: tempfile::TempDir,
    root: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
    belt: RefCell<Belt>,
    /// The last field: fields drop in order, and `belt` stops before the next case begins.
    _one: MutexGuard<'static, ()>,
}

impl Org {
    /// An organization with one project of the repository `o/<slug>`, and no request.
    fn bare(slug: &str) -> Org {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let root = init();
        std::fs::remove_dir_all(root.join("answers")).unwrap();
        std::fs::create_dir_all(root.join("answers")).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let org = Org {
            _one: one,
            slug: slug.into(),
            w: StateWriter::open(&db).unwrap(),
            door,
            person,
            operator,
            secretary,
            belt: RefCell::new(Belt::from_env(root.join("repos"))),
            root,
            tmp,
        };
        org.save(&json!({"issues": {}, "next": 101}));
        org
    }

    /// The same with request 1.
    fn new(slug: &str) -> Org {
        let org = Org::bare(slug);
        org.request(1);
        org
    }

    // ---- GitHub ----

    fn state(&self) -> Value {
        let text = std::fs::read_to_string(self.root.join("answers/state.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn save(&self, v: &Value) {
        let new = self.root.join("answers/state.json.test");
        std::fs::write(&new, v.to_string()).unwrap();
        std::fs::rename(new, self.root.join("answers/state.json")).unwrap();
    }

    /// Open Issue `n`, written by `ME` and never edited, its text ending in `lines`.
    fn put(&self, n: i64, lines: &str) {
        let whole = json!({"totalCount": 0, "pageInfo": {"hasNextPage": false}, "nodes": []});
        let mut v = self.state();
        v["issues"][n.to_string()] = json!({
            "number": n, "title": format!("Title {n}"), "body": body(lines), "state": "OPEN",
            "labels": [{"name": "bug"}], "milestone": null, "comments": [],
            "createdAt": LONG_AGO, "updatedAt": LONG_AGO,
            "who": {"number": n, "author": user(ME), "lastEditedAt": null,
                    "userContentEdits": whole, "timelineItems": whole,
                    "comments": {"nodes": []}}});
        self.save(&v);
    }

    /// Change what GitHub has of Issue `n`, not through the door.
    fn change(&self, n: i64, f: impl FnOnce(&mut Value)) {
        let mut v = self.state();
        f(&mut v["issues"][n.to_string()]);
        self.save(&v);
    }

    fn set(&self, n: i64, what: &str, on: bool) {
        self.change(n, |i| i[what] = json!(on));
    }

    fn rewrite(&self, n: i64, lines: &str) {
        self.change(n, |i| i["body"] = json!(body(lines)));
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("answers/calls"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    // ---- the door ----

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(key), verb, args, None, key == self.secretary)
    }

    fn ok(&self, key: &str, verb: &str, args: Value) -> Value {
        self.call(key, verb, args.clone())
            .unwrap_or_else(|e| panic!("{verb} {args}: {e:?}"))
    }

    /// Request `n`, handed over by the program sample-dm, or by other-dm from the second on.
    fn request(&self, n: u32) {
        let from = if n == 1 { "sample-dm" } else { "other-dm" };
        self.ok(
            &self.person,
            "request",
            json!({"key": format!("{n:032x}"), "from": from, "words_by": "person",
                   "text": "Make the page faster."}),
        );
    }

    fn request_end(&self, id: i64, n: i64) {
        self.ok(
            &self.secretary,
            "request_end",
            json!({"id": id, "issues": [format!("o/{}#{n}", self.slug)]}),
        );
    }

    /// The secretary files an Issue whose text ends in `lines`, under the name `idem`.
    fn filed(&self, idem: &str, lines: &str) -> i64 {
        let args = json!({"action": "create", "repo": format!("o/{}", self.slug),
                          "title": "Make it faster", "body": body(lines)});
        self.door
            .handle(Some(&self.secretary), "issue", args, Some(idem), true)
            .unwrap_or_else(|e| panic!("create: {e:?}"))["number"]
            .as_i64()
            .unwrap()
    }

    /// The secretary's edit of Issue `n` through makibad: its text then ends in `lines`.
    fn edit(&self, n: i64, lines: &str) {
        let text = self.state()["issues"][n.to_string()]["body"]
            .as_str()
            .unwrap()
            .to_string();
        self.ok(
            &self.secretary,
            "issue",
            json!({"action": "edit", "repo": format!("o/{}", self.slug), "number": n,
                   "body_sha": sha256_hex(&text), "body": body(lines)}),
        );
    }

    fn authors(&self, ids: &str) {
        self.ok(
            &self.person,
            "config",
            json!({"action": "set", "key": "issue_authors", "project": self.slug, "value": ids}),
        );
    }

    fn start_by(&self, key: &str, task: &str, issue: Option<i64>) -> Result<Value, DoorError> {
        self.call(key, "dispatch", dispatch_args(&self.slug, task, issue))
    }

    fn start(&self, task: &str, n: i64) -> Result<Value, DoorError> {
        self.start_by(&self.secretary, task, Some(n))
    }

    /// The secretary's start of Issue `n` as task `task` goes, and asks nothing new.
    #[track_caller]
    fn goes(&self, task: &str, n: i64) {
        let before = self.entries().len();
        if let Err(e) = self.start(task, n) {
            panic!("#{n} did not start: {e:?}");
        }
        assert!(self.is_run(task), "no run {task}");
        assert_eq!(self.entries().len(), before, "an entry was written");
    }

    /// The secretary's start of Issue `n` is refused, with no run, in the words `words`; the one
    /// entry that waits about it, which the refusal names.
    #[track_caller]
    fn held(&self, task: &str, n: i64, words: &str) -> Entry {
        let e = refused(self.start(task, n), ErrorKind::Conflict, words);
        assert!(!self.is_run(task), "a run {task}");
        let mut waits = self.waiting(n);
        assert_eq!(waits.len(), 1, "{waits:?}");
        let entry = waits.remove(0);
        assert!(
            e.message.contains(&format!("pending entry {}", entry.id)),
            "{e:?}"
        );
        entry
    }

    /// The secretary's start of Issue `n` is refused in the words `words`, and no entry is written.
    #[track_caller]
    fn not_asked(&self, task: &str, n: i64, words: &str) {
        let before = self.entries().len();
        refused(self.start(task, n), ErrorKind::Conflict, words);
        assert!(!self.is_run(task), "a run {task}");
        assert_eq!(self.entries().len(), before, "an entry was written");
    }

    fn answer(&self, key: &str, id: i64, answer: &str) -> Result<Value, DoorError> {
        self.call(key, "answer", json!({"id": id, "answer": answer}))
    }

    #[track_caller]
    fn says(&self, id: i64, answer: &str) {
        self.answer(&self.person, id, answer)
            .unwrap_or_else(|e| panic!("answer {id} {answer}: {e:?}"));
    }

    /// A start of Issue `n` whose call `what` (`<kind>-<n>`) waits while `meanwhile` runs.
    fn while_asked(
        &self,
        task: &str,
        n: i64,
        what: &str,
        meanwhile: impl FnOnce(),
    ) -> Result<Value, DoorError> {
        std::fs::write(self.root.join(format!("answers/hold-{what}")), "").unwrap();
        let held = self.root.join(format!("answers/held-{what}"));
        std::thread::scope(|s| {
            let (door, key) = (&self.door, self.secretary.clone());
            let args = dispatch_args(&self.slug, task, Some(n));
            let asked = s.spawn(move || door.handle(Some(&key), "dispatch", args, None, true));
            let start = Instant::now();
            while !held.exists() && !asked.is_finished() {
                assert!(start.elapsed() < WAIT, "watchdog: {what} was never asked");
                std::thread::sleep(Duration::from_millis(20));
            }
            if held.exists() {
                meanwhile();
                std::fs::remove_file(&held).unwrap();
            }
            asked.join().unwrap()
        })
    }

    // ---- the ledger ----

    fn entries(&self) -> Vec<Entry> {
        self.w
            .conn()
            .prepare(
                "SELECT id, status, context_json FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'request_start' ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| {
                let context: String = r.get(2)?;
                Ok(Entry {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    context: serde_json::from_str(&context).unwrap(),
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn waiting(&self, n: i64) -> Vec<Entry> {
        let mut all = self.entries();
        all.retain(|e| e.status == "escalated" && e.context["request_start"]["issue"] == json!(n));
        all
    }

    #[track_caller]
    fn is_withdrawn(&self, id: i64) {
        let all = self.entries();
        let e = all.iter().find(|e| e.id == id).unwrap();
        assert_eq!(e.status, "withdrawn", "{e:?}");
        assert_eq!(e.context["withdrawn_by"], "makibad", "{e:?}");
    }

    fn is_run(&self, task: &str) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1)",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn number(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn origins_recorded(&self) -> i64 {
        self.number("SELECT count(*) FROM events WHERE kind = 'issue_origin_recorded'")
    }

    fn told(&self, words: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary'
                   AND instr(body, ?1) > 0",
                [words],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.tmp.path().join("state.db")).unwrap()
    }

    // ---- ranges ----

    fn propose(&self, issues: &[i64]) -> i64 {
        self.ok(
            &self.secretary,
            "range",
            json!({"action": "propose", "project": self.slug, "issues": issues, "at_once": 4,
                   "budget_tasks": 9, "brief_head": "The brief head."}),
        )["id"]
            .as_i64()
            .unwrap()
    }

    /// A range the secretary drafts and the person approves on its first read: that read has seen
    /// every open Issue of the repository and those above them.
    fn range(&self, issues: &[i64]) -> i64 {
        let id = self.propose(issues);
        let read = self.read(id, 0);
        self.ok(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        );
        id
    }

    /// The belt's passes run until `done` answers.
    fn until<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = done() {
                return v;
            }
            assert!(
                start.elapsed() < WAIT,
                "watchdog: {what}: {}",
                self.status()["ranges"]
            );
            self.belt
                .borrow_mut()
                .pass(&self.w)
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The belt's passes run until range `id` has a complete read newer than event `after`.
    fn read(&self, id: i64, after: i64) -> i64 {
        self.until(&format!("a complete read of range {id}"), || {
            self.w
                .conn()
                .query_row(
                    "SELECT id FROM events WHERE kind = 'range_read'
                       AND json_extract(payload_json, '$.range_id') = ?1 AND id > ?2
                       AND json_extract(payload_json, '$.complete') = 1
                     ORDER BY id DESC LIMIT 1",
                    [id, after],
                    |r| r.get(0),
                )
                .optional()
                .unwrap()
        })
    }

    /// Two complete reads more: the second began after everything changed before this call.
    fn read_again(&self, id: i64) {
        let newest = self.number("SELECT max(id) FROM events");
        let first = self.read(id, newest);
        self.read(id, first);
    }

    fn dispatched(&self, id: i64, n: i64) {
        self.until(&format!("r{id}-{n} dispatched"), || {
            self.is_run(&format!("r{id}-{n}")).then_some(())
        });
    }
}

#[track_caller]
fn refused(r: Result<Value, DoorError>, kind: ErrorKind, words: &str) -> DoorError {
    match r {
        Err(e) => {
            assert_eq!(e.kind, kind, "{e:?}");
            assert!(e.message.contains(words), "{words:?}: {e:?}");
            e
        }
        Ok(v) => panic!("not refused ({words}): {v}"),
    }
}

/// What an entry shows of where the work came from: its requests, and the origins not read.
fn origins(e: &Entry) -> (Vec<i64>, Vec<String>) {
    let of = &e.context["request_start"];
    let requests = of["requests"].as_array().unwrap();
    let unread = of["unread"].as_array().unwrap();
    (
        requests
            .iter()
            .map(|r| r["request"].as_i64().unwrap())
            .collect(),
        unread
            .iter()
            .map(|u| u.as_str().unwrap().to_string())
            .collect(),
    )
}

/// The text of a file of the repository.
fn file(path: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

// ---- 1. An Issue filed for a request ------------------------------------------------------------

#[test]
fn an_issue_filed_for_a_request_starts_only_after_the_persons_yes() {
    let org = Org::new("filed");
    let n = org.filed("makiba-request-1-1", REQUEST);
    let start = |task: &str, idem: &str| {
        let args = dispatch_args("filed", task, Some(n));
        org.door
            .handle(Some(&org.secretary), "dispatch", args, Some(idem), true)
    };
    let first = refused(start("one", "a"), ErrorKind::Conflict, "from request 1");
    let entry = org.waiting(n).remove(0);
    assert!(
        first
            .message
            .contains(&format!("pending entry {}", entry.id)),
        "{first:?}"
    );
    assert!(first.hint.contains("new idem"), "{first:?}");
    assert!(!org.is_run("one"));
    assert_eq!(org.number("SELECT count(*) FROM run_launch"), 0);
    assert_eq!(origins(&entry), (vec![1], vec![]));
    org.says(entry.id, "yes");
    assert!(!org.is_run("one"), "the yes alone started it");
    // A repeat gets the first answer.
    let same = refused(start("one", "a"), ErrorKind::Conflict, "from request 1");
    assert_eq!(same.message, first.message);
    start("one", "b").unwrap_or_else(|e| panic!("after the yes: {e:?}"));
    assert!(org.is_run("one"));
    assert_eq!(org.entries().len(), 1);
}

// ---- 2. and 3. What is as before ----------------------------------------------------------------

#[test]
fn ordinary_work_and_a_start_with_no_issue_go_as_before() {
    let org = Org::new("plain");
    org.put(1, "");
    org.goes("one", 1);
    org.start_by(&org.secretary, "two", None).unwrap();
    assert!(org.is_run("two"));
    assert_eq!(org.entries().len(), 0);
}

#[test]
fn with_no_request_held_a_start_asks_github_what_it_asked_before() {
    let org = Org::bare("none");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #2\nFollow-up of x/other#5\n");
    org.goes("one", 3);
    assert_eq!(org.calls(), ["user", "view 3", "who 3", "view 2", "who 2"]);
    assert_eq!(org.origins_recorded(), 0);
}

// ---- 4. and 5. Follow-ups -----------------------------------------------------------------------

#[test]
fn a_follow_up_two_levels_down_is_held_by_a_question_of_its_own() {
    let org = Org::new("below");
    let n = org.filed("makiba-request-1-1", REQUEST);
    org.put(5, &format!("Follow-up of #{n}\n"));
    org.put(6, "Follow-up of #5\n");
    let below = org.held("six", 6, "from request 1");
    let above = org.held("top", n, "from request 1");
    org.says(above.id, "yes");
    org.goes("top", n);
    assert_eq!(org.held("six", 6, "from request 1").id, below.id);
    org.says(below.id, "yes");
    org.goes("six", 6);
    org.held("five", 5, "from request 1");
}

#[test]
fn an_ordinary_follow_up_starts_with_no_question() {
    let org = Org::new("follows");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #2\n");
    org.goes("one", 3);
    let views = |n: i64| {
        let view = format!("view {n}");
        org.calls().iter().filter(|c| **c == view).count()
    };
    assert_eq!([views(3), views(2), views(1)], [1, 1, 1]);
    assert_eq!(org.origins_recorded(), 0);
}

// ---- 6. and 7. What cannot be read --------------------------------------------------------------

#[test]
fn an_origin_that_cannot_be_read_holds_until_it_can() {
    let org = Org::new("unread");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #2\n");
    org.set(1, "fail", true);
    let entry = org.held("one", 3, UNKNOWN);
    assert_eq!(origins(&entry), (vec![], vec!["o/unread#1".to_string()]));
    org.set(1, "fail", false);
    org.goes("one", 3);
    org.is_withdrawn(entry.id);
}

#[test]
fn an_issue_whose_own_text_does_not_come_is_not_asked_about() {
    let org = Org::new("own");
    org.put(1, "");
    org.set(1, "fail", true);
    org.not_asked("one", 1, "could not read its text now");
    org.set(1, "fail", false);
    org.goes("one", 1);
}

// ---- 8. Who answers -----------------------------------------------------------------------------

#[test]
fn only_the_persons_own_untyped_answer_counts() {
    let org = Org::new("who");
    org.put(1, REQUEST);
    org.put(2, REQUEST);
    let entry = org.held("one", 1, "from request 1");
    for (key, args) in [
        (&org.secretary, json!({"id": entry.id, "answer": "yes"})),
        (&org.operator, json!({"id": entry.id, "answer": "yes"})),
        (
            &org.person,
            json!({"id": entry.id, "answer": "yes", "typed": true}),
        ),
    ] {
        refused(org.call(key, "answer", args), ErrorKind::Denied, "");
        assert_eq!(org.held("one", 1, "from request 1").id, entry.id);
    }
    let other = org.held("two", 2, "from request 1");
    org.says(entry.id, "yes");
    org.says(other.id, "no");
    let said = |id: i64, answer: &str| {
        org.told(&format!(
            "Answer to pending entry {id} (quoted below): {answer}"
        ))
    };
    assert_eq!((said(entry.id, "yes"), said(other.id, "no")), (1, 1));
    org.goes("one", 1);
    org.not_asked("two", 2, "said no");
}

// ---- 9. A no ------------------------------------------------------------------------------------

#[test]
fn a_no_stands_until_a_later_answer() {
    let org = Org::new("no");
    org.put(4, "");
    org.put(6, "");
    org.put(5, "Follow-up of #4\n");
    org.set(4, "fail", true);
    let first = org.held("one", 5, UNKNOWN);
    assert_eq!(
        org.held("one", 5, UNKNOWN).id,
        first.id,
        "asked a second time"
    );
    org.says(first.id, "no");
    org.not_asked("one", 5, &format!("pending entry {}", first.id));
    org.set(4, "fail", false);
    org.not_asked("one", 5, "said no");

    // A second question about more, not answered, does not lift it.
    org.set(4, "fail", true);
    org.set(6, "fail", true);
    org.rewrite(5, "Follow-up of #4\nFollow-up of #6\n");
    let second = org.held("one", 5, UNKNOWN);
    assert_ne!(second.id, first.id);
    org.set(4, "fail", false);
    org.set(6, "fail", false);
    org.not_asked("one", 5, &format!("pending entry {}", first.id));
    org.is_withdrawn(second.id);

    // A later yes does.
    org.set(6, "fail", true);
    let third = org.held("one", 5, UNKNOWN);
    org.says(third.id, "yes");
    org.goes("one", 5);
}

// ---- 10. An origin found later ------------------------------------------------------------------

#[test]
fn an_origin_the_entry_did_not_show_is_asked_about() {
    let org = Org::new("more");
    org.request(2);
    org.put(1, REQUEST);
    org.put(2, "Follow-up of #1\n");
    let first = org.held("one", 2, "from request 1 (sample-dm)");
    org.says(first.id, "yes");
    org.rewrite(1, "Request: (makiba-request-1) (makiba-request-2)\n");
    let second = org.held("one", 2, "request 2 (other-dm)");
    assert_eq!(origins(&second).0, [1, 2]);
    // Found while the second waits: it is replaced.
    org.rewrite(2, "Follow-up of #1\nFollow-up of #9\n");
    let third = org.held("one", 2, "could not read (o/more#9)");
    assert_ne!(third.id, second.id);
    org.is_withdrawn(second.id);
    org.says(third.id, "yes");
    org.goes("one", 2);
}

// ---- 11. A second start -------------------------------------------------------------------------

#[test]
fn a_second_start_after_a_failed_one_goes_on_the_same_yes() {
    let org = Org::new("second");
    org.put(1, REQUEST);
    let entry = org.held("one", 1, "from request 1");
    org.says(entry.id, "yes");
    org.goes("one", 1);
    let failed = "UPDATE runs SET status = 'failed' WHERE task_id = 'one'";
    assert_eq!(org.w.conn().execute(failed, []).unwrap(), 1);
    org.goes("two", 1);
}

// ---- 12. The person's own dispatch --------------------------------------------------------------

#[test]
fn the_persons_own_dispatch_is_their_word_for_that_start() {
    let org = Org::new("person");
    org.put(1, REQUEST);
    org.put(2, REQUEST);
    let entry = org.held("one", 1, "from request 1");
    org.start_by(&org.person, "mine", Some(1)).unwrap();
    assert!(org.is_run("mine"));
    org.is_withdrawn(entry.id);
    assert_eq!(org.entries().len(), 1);

    let entry = org.held("two", 2, "from request 1");
    org.says(entry.id, "no");
    org.start_by(&org.person, "again", Some(2)).unwrap();
    org.not_asked("two", 2, "said no");
}

// ---- 13. What is not a dispatch -----------------------------------------------------------------

#[test]
fn a_run_from_before_and_an_approved_range_go_on() {
    let org = Org::bare("before");
    org.put(1, REQUEST);
    org.put(2, REQUEST);
    org.goes("old", 1);
    org.request(1);
    org.request_end(1, 1);
    let id = org.range(&[2]);
    org.dispatched(id, 2);
    let old = "SELECT count(*) FROM runs r JOIN run_launch l ON l.run_id = r.id
               WHERE r.task_id = 'old' AND r.status = 'queued'";
    assert_eq!(org.number(old), 1);
    assert_eq!(org.entries().len(), 0);
}

// ---- 14. What the person sees -------------------------------------------------------------------

/// The object of the screen's model that is entry `id` with its question.
fn card(v: &Value, id: i64) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if m.get("id") == Some(&json!(id)) && m.contains_key("if_yes") {
                return Some(v.clone());
            }
            m.values().find_map(|v| card(v, id))
        }
        Value::Array(a) => a.iter().find_map(|v| card(v, id)),
        _ => None,
    }
}

#[test]
fn the_entry_says_what_it_asks_in_the_persons_language() {
    let org = Org::new("seen");
    org.put(1, REQUEST);
    org.put(2, "Follow-up of #9\n");
    let known = org.held("one", 1, "from request 1");
    let unknown = org.held("two", 2, UNKNOWN);
    let status = org.status();
    for (entry, case, n, lines) in [
        (
            &known,
            "request_start",
            1,
            "#1 \"Title 1\"\nrequest 1 (sample-dm)",
        ),
        (
            &unknown,
            "request_start_unknown",
            2,
            "#2 \"Title 2\"\nnot read: o/seen#9",
        ),
    ] {
        let pending = status["pending"].as_array().unwrap();
        let shown = pending.iter().find(|p| p["id"] == json!(entry.id)).unwrap();
        assert_eq!(shown["plain"]["fixed"]["case"], case, "{shown}");
        for lang in ["en", "ja"] {
            let w = Words::new(lang);
            let fills = [("n", n.to_string()), ("project", "seen".to_string())];
            let word = |part: &str| w.fill(&format!("own.{case}.{part}"), &fills);
            let model = screen::model(&status, 0, &w);
            let card = card(&model, entry.id).unwrap_or_else(|| panic!("no card: {model}"));
            let question = card["question"].as_str().unwrap();
            assert_eq!(question, format!("{}\n{lines}", word("question")), "{lang}");
            assert!(question.contains("seen") && question.contains(&format!("#{n}")));
            for part in ["if_yes", "if_no", "recommend", "why"] {
                assert_eq!(card[part], json!(word(part)), "{lang} {part}");
                assert!(!word(part).starts_with("own."), "{lang} {part}");
            }
        }
    }
}

// ---- 15. The words ------------------------------------------------------------------------------

#[test]
fn the_threat_model_the_help_and_the_skills_say_it() {
    let model = file("docs/threat-model.md");
    let part = model
        .lines()
        .find(|l| l.starts_with("**A request from outside to the secretary.**"))
        .unwrap();
    for words in [
        "Since makiba#2908 the secretary's own start of such an Issue, `dispatch`, waits too",
        "The yes names the Issue, not the brief",
        "that it starts no such task with `dispatch` under no Issue number or another Issue's",
    ] {
        assert!(part.contains(words), "not in the threat model: {words}");
    }
    let help = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["request", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for words in [
        "Since makiba#2908 the secretary's own start of such an Issue waits for the person's yes to an entry about it.",
        "that it starts no such task with `dispatch` under no Issue number or another Issue's.",
    ] {
        assert!(help.contains(words), "not in the help: {words}\n{help}");
    }
    assert!(file("skills/issue/SKILL.md").contains(
        "When `dispatch` refuses such an Issue, or a follow-up of one, and names an entry, put that entry to the person with its link; you cannot answer it. After their yes dispatch again with a new `idem`"
    ));
    assert!(file("skills/delegate/SKILL.md").contains(
        "Refused because the Issue came from a request, or may have: do what `makiba:issue` says under \"A request\"."
    ));
}

// ---- 16. An earlier read does not stand in ------------------------------------------------------

#[test]
fn an_origin_read_well_before_is_not_known_when_github_does_not_give_it_now() {
    let org = Org::new("earlier");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(7, "");
    org.put(8, REQUEST);
    org.change(8, |i| i["who"]["author"] = user(OTHER));
    org.put(9, "Follow-up of #8\n");
    let id = org.range(&[7]);
    org.dispatched(id, 7);
    org.goes("control", 2);
    let one = vec!["o/earlier#1".to_string()];
    org.set(1, "nowho", true);
    let entry = org.held("two", 2, UNKNOWN);
    assert_eq!(origins(&entry), (vec![], one.clone()));
    org.set(1, "nowho", false);
    org.goes("two", 2);
    org.set(1, "fail", true);
    assert_eq!(
        origins(&org.held("three", 2, UNKNOWN)),
        (vec![], one),
        "its text does not come"
    );

    // Read while its author was a stranger, when its line counted for nothing.
    org.goes("stranger", 9);
    org.authors("1,2");
    for what in ["nowho", "fail"] {
        org.set(8, what, true);
        let entry = org.held("nine", 9, UNKNOWN);
        assert_eq!(origins(&entry).1, ["o/earlier#8"], "{what}");
        org.set(8, what, false);
    }
    org.held("nine", 9, "from request 1");
}

#[test]
fn an_origin_in_another_repository_is_asked_about_once() {
    let org = Org::new("away");
    org.put(1, "Follow-up of x/other#5\n");
    org.put(2, "Follow-up of x/other#6\n");
    // As a range of a project of that repository records what it read.
    let read = json!({"repo": "x/other", "number": 6, "requests": [], "follows": [],
                      "whole": true});
    org.w
        .append_event(&NewEvent {
            kind: "issue_origin_recorded",
            actor: Some("makibad"),
            payload: Some(&read),
            ..Default::default()
        })
        .unwrap();
    for (task, n, origin) in [("one", 1, "x/other#5"), ("two", 2, "x/other#6")] {
        let entry = org.held(task, n, UNKNOWN);
        assert_eq!(origins(&entry), (vec![], vec![origin.to_string()]));
        org.says(entry.id, "yes");
        org.goes(task, n);
        org.goes(&format!("{task}-again"), n);
    }
}

// ---- 17. What changes while GitHub is asked -----------------------------------------------------

const CHANGED: &str = "where it came from changed meanwhile";

#[test]
fn the_first_request_that_arrives_meanwhile_refuses_the_start() {
    let org = Org::bare("arrives");
    org.put(1, "");
    let r = org.while_asked("one", 1, "who-1", || {
        org.request(1);
        org.request_end(1, 1);
    });
    refused(r, ErrorKind::Conflict, CHANGED);
    assert!(!org.is_run("one"));
    assert_eq!(org.entries().len(), 0);
    org.held("one", 1, "from request 1");
}

#[test]
fn an_edit_that_adds_an_origin_meanwhile_refuses_the_start() {
    let org = Org::new("edited");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, REQUEST);
    let r = org.while_asked("one", 2, "view-1", || {
        org.edit(2, "Follow-up of #1\nFollow-up of #3\n");
    });
    refused(r, ErrorKind::Conflict, CHANGED);
    assert!(!org.is_run("one"));
    assert_eq!(org.entries().len(), 0);
    org.held("one", 2, "from request 1");
}

#[test]
fn a_doubt_another_read_records_meanwhile_refuses_the_start() {
    let org = Org::new("doubt");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #2\n");
    org.put(7, "");
    let id = org.range(&[7]);
    org.dispatched(id, 7);
    let r = org.while_asked("one", 3, "view-1", || {
        let before = org.origins_recorded();
        org.set(2, "nowho", true);
        org.read_again(id);
        assert!(org.origins_recorded() > before, "no doubt was recorded");
    });
    refused(r, ErrorKind::Conflict, CHANGED);
    assert!(!org.is_run("one"));
    assert_eq!(org.entries().len(), 0);
    let entry = org.held("one", 3, UNKNOWN);
    assert_eq!(origins(&entry).1, ["o/doubt#2"]);
}

// ---- 18. and 19. Origins the read does not reach, or no longer finds in a text ------------------

#[test]
fn an_origin_not_looked_at_in_time_holds_the_start() {
    let org = Org::new("late");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #2\n");
    org.put(7, "");
    let id = org.range(&[7]);
    org.dispatched(id, 7);
    org.set(2, "hang", true);
    let before = org.calls().len();
    let entry = org.held("one", 3, UNKNOWN);
    assert_eq!(
        origins(&entry),
        (vec![], vec!["o/late#1".to_string(), "o/late#2".to_string()])
    );
    let calls = org.calls();
    assert!(
        !calls[before..].contains(&"view 1".to_string()),
        "{calls:?}"
    );
}

#[test]
fn an_origin_a_text_no_longer_names_is_read_again() {
    let org = Org::new("ledger");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(7, "");
    let id = org.range(&[7]);
    org.dispatched(id, 7);
    org.rewrite(2, "");
    org.put(3, "Follow-up of #2\n");
    org.goes("control", 3);
    org.set(1, "fail", true);
    let entry = org.held("one", 3, UNKNOWN);
    assert_eq!(origins(&entry), (vec![], vec!["o/ledger#1".to_string()]));
    org.set(1, "fail", false);
    org.rewrite(1, REQUEST);
    let next = org.held("one", 3, "from request 1");
    assert_ne!(next.id, entry.id);
    org.is_withdrawn(entry.id);
}

// ---- 20. A range is not touched -----------------------------------------------------------------

#[test]
fn a_held_start_changes_nothing_of_what_a_range_starts() {
    let org = Org::new("range");
    org.put(1, "");
    org.put(2, "");
    org.put(3, "Follow-up of #2\n");
    let id = org.range(&[1, 3]);
    let before = org.origins_recorded();
    org.set(2, "nowho", true);
    let entry = org.held("one", 3, UNKNOWN);
    assert_eq!(origins(&entry).1, ["o/range#2"]);
    assert_eq!(org.origins_recorded(), before, "a dispatch recorded");
    org.set(2, "nowho", false);
    org.w.transaction(|w| belt::fill(w, "fake")).unwrap();
    org.dispatched(id, 1);
    org.dispatched(id, 3);
}

// ---- 21. What a dispatch found is kept ----------------------------------------------------------

#[test]
fn a_request_only_a_dispatch_found_stays_known() {
    let org = Org::new("found");
    org.put(1, "");
    org.authors("1,2");
    org.put(2, REQUEST);
    org.change(2, |i| i["who"]["author"] = user(OTHER));
    org.put(3, "Follow-up of #2\n");
    org.put(4, "Follow-up of #2\n");
    let entry = org.held("three", 3, "from request 1");
    assert_eq!(org.origins_recorded(), 0);
    org.authors("1");
    assert_eq!(org.held("three", 3, "from request 1").id, entry.id);
    let other = org.held("four", 4, "from request 1");
    assert_ne!(other.id, entry.id);
    // Also when the entry is answered, and the line is gone.
    org.authors("1,2");
    org.rewrite(2, "");
    org.says(entry.id, "yes");
    org.goes("three", 3);
    org.put(5, "Follow-up of #2\n");
    org.held("five", 5, "from request 1");
}

// ---- 22. Two starts at once ---------------------------------------------------------------------

#[test]
fn an_older_read_does_not_start_past_a_newer_question() {
    let org = Org::new("overlap");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    let newer = RefCell::new(None);
    let r = org.while_asked("older", 2, "who-1", || {
        org.rewrite(1, REQUEST);
        *newer.borrow_mut() = Some(org.held("newer", 2, "from request 1"));
    });
    refused(r, ErrorKind::Conflict, CHANGED);
    assert!(!org.is_run("older"));
    let newer = newer.into_inner().unwrap();
    let all = org.entries();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!((all[0].id, all[0].status.as_str()), (newer.id, "escalated"));
}

// ---- 23. A request that was never held ----------------------------------------------------------

#[test]
fn a_number_no_request_has_counts_for_nothing() {
    let org = Org::new("number");
    org.put(1, "Request: (makiba-request-99)\n");
    org.put(2, "Follow-up of #1\n");
    org.goes("one", 1);
    org.goes("two", 2);
    assert_eq!(org.entries().len(), 0);
}
