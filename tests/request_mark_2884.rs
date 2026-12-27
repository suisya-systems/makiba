//! Issue 2884, the part "work born from a request waits for an approval that names it": makibad
//! keeps an Issue filed for a request for new work, and each follow-up of it, out of every range
//! and lane until the person approved a range that lists it by its number, on a read that showed
//! where it came from. The numbers of the sections are the design's cases.
//!
//! The door and the belt run in this process on the stand-in base. `gh` is a stand-in script that
//! keeps the Issues of one repository in a file, so no test reaches the network, opens a port or a
//! socket. The cases run one at a time: they share that file. In most of them the range also takes
//! an ordinary Issue, the control: once it is dispatched, the other Issue had its chance.

// source-scan: yes

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(90);
const LONG_AGO: &str = "2026-11-01T00:00:00Z";
/// After every approval of these tests.
const LATER: &str = "2099-01-01T00:00:00Z";
/// The account of `gh`, and a stranger's.
const ME: i64 = 1;
const OTHER: i64 = 2;
const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n";
const REQUEST: &str = "Request: (makiba-request-1)\n";
const NEEDS: &str = "Needs the person: a word to start this\n";

/// The Issues are `issues` of `state.json`, each by its number: what `gh issue` answers, and `who`
/// wrote it as GraphQL answers. One with `fail` is not given by `gh issue view`. `mode` of the
/// writes: `lose` does the write and loses the answer, `refuse` refuses it. Each write that reached
/// it is a line of `writes`.
const STAND_IN: &str = r##"#!/usr/bin/env python3
import json, os, re, sys

a = sys.argv[1:]
root = os.environ["FAKE_GH_DIR"]
path = os.path.join(root, "state.json")
state = json.load(open(path))
issues = state["issues"]

def fail(why):
    sys.stderr.write("gh: %s\n" % why)
    sys.exit(1)

if a[0] == "pr":
    print("[]")
    sys.exit(0)
if a[:2] == ["issue", "list"]:
    of = a[a.index("--state") + 1].upper()
    print(json.dumps([i for i in issues.values() if i["state"] == of]))
    sys.exit(0)
if a[:2] == ["issue", "view"]:
    if a[2] not in issues or issues[a[2]].get("fail"):
        fail("no answer")
    print(json.dumps(issues[a[2]]))
    sys.exit(0)
if a == ["api", "--hostname", "github.com", "user"]:
    print(json.dumps({"id": 1, "type": "User"}))
    sys.exit(0)
if a[:2] == ["api", "graphql"]:
    out = {}
    for x in a:
        m = re.fullmatch(r"n(\d+)=(\d+)", x)
        if m:
            if m[2] not in issues:
                fail("Could not resolve to an issue or pull request with the number of " + m[2])
            out["i" + m[1]] = issues[m[2]]["who"]
    print(json.dumps({"data": {"repository": out, "nodes": []}}))
    sys.exit(0)
if a[:3] != ["api", "--hostname", "github.com"]:
    sys.exit("unexpected call: %r" % a)
rest = a[3:]
sent = None
if rest[0] == "--method":
    rest, sent = [rest[2]], json.load(open(rest[4]))
parts = rest[0].split("/")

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
if state["mode"] == "refuse":
    fail("Validation Failed (HTTP 422)")
with open(os.path.join(root, "writes"), "a") as h:
    h.write(json.dumps(sent) + "\n")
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
if state["mode"] == "lose":
    fail("Gateway Timeout (HTTP 504)")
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

/// A history that came whole.
fn whole(nodes: Vec<Value>) -> Value {
    json!({"totalCount": nodes.len(), "pageInfo": {"hasNextPage": false}, "nodes": nodes})
}

/// An Issue's text in the form `makibad` takes, with `lines` at its end.
fn body(lines: &str) -> String {
    format!(
        "## Why\nIt is slow.\n\n## Definition of done\n- It is fast.\n\n## Goal clause\n\n- G1 Ship small\n\nModel: sonnet\n{lines}"
    )
}

fn from_request(n: i64) -> Option<String> {
    Some(format!(
        "from request 1 (sample-dm): only a range that lists #{n}, approved by the person after that, takes it"
    ))
}

fn not_known(n: i64, origin: &str) -> Option<String> {
    Some(format!(
        "origin not known ({origin} could not be read): only a range that lists #{n}, approved by the person after that, takes it"
    ))
}

fn admitted() -> Option<String> {
    Some(String::new())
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
    /// An organization with one project of the repository `o/<slug>` and request 1.
    fn new(slug: &str) -> Org {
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
        org.save(&json!({"issues": {}, "next": 101, "mode": ""}));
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

    fn gh_will(&self, what: &str) {
        let mut v = self.state();
        v["mode"] = json!(what);
        self.save(&v);
    }

    /// Open Issue `n`, written by `ME` and never edited, its text ending in `lines`.
    fn put(&self, n: i64, lines: &str) {
        let mut v = self.state();
        v["issues"][n.to_string()] = json!({
            "number": n, "title": format!("Title {n}"), "body": body(lines), "state": "OPEN",
            "labels": [{"name": "bug"}], "milestone": null, "comments": [],
            "createdAt": LONG_AGO, "updatedAt": LONG_AGO,
            "who": {"number": n, "author": user(ME), "lastEditedAt": null,
                    "userContentEdits": whole(vec![]), "timelineItems": whole(vec![]),
                    "comments": {"nodes": []}}});
        self.save(&v);
    }

    /// Change what GitHub has of Issue `n`, not through the door.
    fn change(&self, n: i64, f: impl FnOnce(&mut Value)) {
        let mut v = self.state();
        f(&mut v["issues"][n.to_string()]);
        self.save(&v);
    }

    fn close(&self, n: i64) {
        self.change(n, |i| i["state"] = json!("CLOSED"));
    }

    fn text(&self, n: i64) -> String {
        self.state()["issues"][n.to_string()]["body"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn writes(&self) -> usize {
        std::fs::read_to_string(self.root.join("answers/writes"))
            .unwrap_or_default()
            .lines()
            .count()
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

    fn request_end(&self, id: i64, issues: &[i64]) {
        let named: Vec<String> = issues
            .iter()
            .map(|n| format!("o/{}#{n}", self.slug))
            .collect();
        self.ok(
            &self.secretary,
            "request_end",
            json!({"id": id, "issues": named}),
        );
    }

    /// The secretary files an Issue whose text ends in `lines`, under the name `idem`.
    fn file(&self, idem: &str, lines: &str) -> Result<Value, DoorError> {
        let args = json!({"action": "create", "repo": format!("o/{}", self.slug),
                          "title": "Make it faster", "body": body(lines)});
        self.door
            .handle(Some(&self.secretary), "issue", args, Some(idem), true)
    }

    fn filed(&self, idem: &str, lines: &str) -> i64 {
        self.file(idem, lines)
            .unwrap_or_else(|e| panic!("create: {e:?}"))["number"]
            .as_i64()
            .unwrap()
    }

    /// The secretary's edit of Issue `n`: `old` in its text becomes `new`.
    fn edit(&self, n: i64, old: &str, new: &str) -> Result<Value, DoorError> {
        let text = self.text(n);
        assert!(text.contains(old), "{old:?} is not in {text}");
        self.call(
            &self.secretary,
            "issue",
            json!({"action": "edit", "repo": format!("o/{}", self.slug), "number": n,
                   "body_sha": sha256_hex(&text), "body": text.replace(old, new)}),
        )
    }

    fn edited(&self, n: i64, old: &str, new: &str) {
        self.edit(n, old, new)
            .unwrap_or_else(|e| panic!("edit #{n}: {e:?}"));
    }

    // ---- ranges ----

    fn propose(&self, key: &str, more: Value) -> i64 {
        let mut args = json!({"action": "propose", "project": self.slug, "issues": [],
                              "at_once": 4, "budget_tasks": 9, "brief_head": "The brief head."});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.ok(key, "range", args)["id"].as_i64().unwrap()
    }

    fn approve_on(&self, key: &str, id: i64, read: i64) -> Result<Value, DoorError> {
        self.call(
            key,
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        )
    }

    /// A range the secretary drafts and the person approves on its first read.
    fn range(&self, more: Value) -> i64 {
        let id = self.propose(&self.secretary, more);
        self.approve(id);
        id
    }

    fn approve(&self, id: i64) {
        let read = self.read(id, 0);
        self.approve_on(&self.person, id, read)
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"));
    }

    fn pass(&self) {
        self.belt
            .borrow_mut()
            .pass(&self.w)
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    fn fill(&self) -> Vec<String> {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"))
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
            self.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn number(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn newest(&self) -> i64 {
        self.number("SELECT coalesce(max(id), 0) FROM events")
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
    fn read_again(&self, id: i64) -> i64 {
        let first = self.read(id, self.newest());
        self.read(id, first)
    }

    /// Why range `id`'s newest read leaves Issue `n` out; `Some("")` when it is admitted, `None`
    /// when it is not in the range.
    fn why(&self, id: i64, n: i64) -> Option<String> {
        self.w
            .conn()
            .query_row(
                "SELECT CASE admitted WHEN 1 THEN '' ELSE left_out_why END
                 FROM range_candidates WHERE range_id = ?1 AND issue = ?2",
                [id, n],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    fn is_run(&self, id: i64, n: i64) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1)",
                [format!("r{id}-{n}")],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn dispatched(&self, id: i64, n: i64) {
        self.until(&format!("r{id}-{n} dispatched"), || {
            self.is_run(id, n).then_some(())
        });
    }

    fn complete(&self, id: i64, n: i64) {
        let task = format!("r{id}-{n}");
        let done = "UPDATE runs SET status = 'completed' WHERE task_id = ?1";
        assert_eq!(self.w.conn().execute(done, [task]).unwrap(), 1);
    }

    fn ended(&self, id: i64) -> Option<String> {
        self.w
            .conn()
            .query_row("SELECT ended_reason FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// Range `id` dispatched `control`, and after two reads more it has not dispatched `n`, which
    /// it leaves out for `why`.
    #[track_caller]
    fn waits(&self, id: i64, control: i64, n: i64, why: Option<String>) {
        self.dispatched(id, control);
        self.read_again(id);
        self.fill();
        assert!(!self.is_run(id, n), "#{n} was dispatched");
        assert_eq!(self.why(id, n), why, "#{n}");
    }

    /// A complete read of range `id` as a makibad from before this change wrote it, with Issues
    /// `ns` admitted.
    fn old_read(&self, id: i64, ns: &[i64]) -> i64 {
        let c = self.w.conn();
        let activation: Option<i64> = c
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_approved'
                   AND json_extract(payload_json, '$.range_id') = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let payload = json!({"range_id": id, "complete": true, "through": self.newest(),
                             "authors": true, "activation": activation,
                             "repo": format!("o/{}", self.slug)});
        let read = self
            .w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
        c.execute("DELETE FROM range_candidates WHERE range_id = ?1", [id])
            .unwrap();
        for (pos, n) in ns.iter().enumerate() {
            c.execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted)
                 VALUES (?1, ?2, ?3, ?4, 'Old title', 'Old text.', 1)",
                params![id, read, pos as i64, n],
            )
            .unwrap();
        }
        read
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.tmp.path().join("state.db")).unwrap()
    }

    /// The entry of candidate `n` of range `id` in `makiba status --json`.
    fn candidate(&self, id: i64, n: i64) -> Value {
        let status = self.status();
        let ranges = status["ranges"].as_array().unwrap();
        let range = ranges.iter().find(|r| r["id"] == json!(id)).unwrap();
        let all = range["candidates"].as_array().unwrap();
        all.iter()
            .find(|c| c["issue"] == json!(n))
            .cloned()
            .unwrap_or_else(|| panic!("no #{n} in {range}"))
    }

    fn ledger(&self) {
        let path = self.root.join(format!("goals/o/{}.md", self.slug));
        std::fs::write(path, LEDGER).unwrap();
    }
}

#[track_caller]
fn refused(r: Result<Value, DoorError>, kind: ErrorKind, words: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, kind, "{e:?}");
            assert!(e.message.contains(words), "{words:?}: {e:?}");
        }
        Ok(v) => panic!("not refused ({words}): {v}"),
    }
}

// ---- 1. A range that lists the Issue ------------------------------------------------------------

#[test]
fn a_number_approved_before_its_issue_exists_does_not_take_it() {
    let org = Org::new("early");
    org.request_end(1, &[9]);
    org.request(2);
    org.put(1, "");
    let id = org.range(json!({"issues": [1, 8, 9]}));
    org.put(8, REQUEST);
    org.put(9, "");
    org.waits(id, 1, 8, from_request(8));
    org.waits(id, 1, 9, from_request(9));
}

/// The skill's steps, with no other Issue: filed, the person's line taken out, drafted, approved.
/// Without the approval that lists it, a condition does not take the same Issue.
#[test]
fn filed_first_then_listed_and_approved_it_starts() {
    let org = Org::new("listed");
    let n = org.filed("makiba-request-1-1", &format!("{REQUEST}{NEEDS}"));
    org.edited(n, NEEDS, "");
    org.put(1, "");
    let id = org.range(json!({"takes": "label:bug"}));
    org.waits(id, 1, n, from_request(n));
    let id = org.range(json!({"issues": [n]}));
    assert_eq!(
        org.candidate(id, n)["from_requests"],
        json!([{"request": 1, "source": "sample-dm"}])
    );
    org.dispatched(id, n);
}

// ---- 2. A condition -----------------------------------------------------------------------------

#[test]
fn a_condition_does_not_take_it() {
    let org = Org::new("takes");
    org.put(1, "");
    org.put(2, REQUEST);
    let id = org.range(json!({"takes": "label:bug"}));
    org.waits(id, 1, 2, from_request(2));
}

// ---- 3. The lane of the setting -----------------------------------------------------------------

#[test]
fn the_settings_lane_and_the_one_after_it_do_not_take_it() {
    let org = Org::new("lane");
    org.ledger();
    // Ordinary Issues for one budget and one task more; the marked one stands among the first.
    let budget = belt::SETTING_LANE_BUDGET;
    let ordinary: Vec<i64> = std::iter::once(1).chain(3..=budget + 2).collect();
    for n in &ordinary {
        org.put(*n, "");
    }
    org.put(2, REQUEST);
    org.ok(
        &org.person,
        "config",
        json!({"action": "set", "key": "triage_lane", "project": org.slug, "value": "on"}),
    );
    let live = || org.number("SELECT max(id) FROM ranges WHERE status = 'active'");
    let first = live();
    org.dispatched(first, 1);
    org.complete(first, 1);
    org.read_again(first);
    org.fill();
    assert!(!org.is_run(first, 2), "#2 was dispatched");
    assert_eq!(org.why(first, 2), from_request(2));
    for n in &ordinary[1..budget as usize] {
        org.dispatched(first, *n);
        org.complete(first, *n);
        org.fill();
    }
    let next = live();
    assert!(next > first, "the lane was not followed");
    let last = ordinary[budget as usize];
    org.dispatched(next, last);
    org.complete(next, last);
    org.read_again(next);
    org.fill();
    assert!(!org.is_run(next, 2), "#2 was dispatched");
    assert_eq!(org.why(next, 2), from_request(2));
}

// ---- 4. Follow-ups taken inside -----------------------------------------------------------------

#[test]
fn a_follow_up_waits_for_the_next_approved_range() {
    let org = Org::new("inside");
    org.put(1, "");
    org.put(2, REQUEST);
    let id = org.range(json!({"issues": [1, 2], "follow_ups": "inside"}));
    org.dispatched(id, 1);
    org.dispatched(id, 2);
    for (n, of) in [(3, 1), (4, 2), (5, 4)] {
        org.put(n, &format!("Follow-up of #{of}\n"));
        org.change(n, |i| i["createdAt"] = json!(LATER));
    }
    org.waits(id, 3, 4, from_request(4));
    assert!(!org.is_run(id, 5), "#5 was dispatched");
    assert_eq!(org.why(id, 5), from_request(5));
    for n in 1..=3 {
        org.complete(id, n);
        org.close(n);
    }
    org.put(6, "");
    let id = org.range(json!({"takes": "label:bug"}));
    org.waits(id, 6, 5, from_request(5));
    let id = org.range(json!({"issues": [4, 5]}));
    org.dispatched(id, 4);
    org.dispatched(id, 5);
}

// ---- 5. Edits after the approval ----------------------------------------------------------------

#[test]
fn no_edit_after_the_approval_frees_it() {
    let org = Org::new("edits");
    org.put(1, "");
    org.put(7, "");
    org.close(7);
    org.put(50, "Needs the person: a decision\n");
    let lines = [
        NEEDS,
        "Stop line: deploy\n",
        "Follow-up of #7\n",
        REQUEST,
        "Depends on #50\n",
    ];
    let n = org.filed("makiba-request-1-1", &lines.concat());
    // Filed so too, and its line gone from GitHub before makibad ever read it.
    let gone = org.filed("makiba-request-1-2", REQUEST);
    org.change(gone, |i| i["body"] = json!(body("")));
    let id = org.range(json!({"takes": "label:bug", "budget_tasks": 20}));
    org.waits(id, 1, gone, from_request(gone));
    for line in lines {
        org.edited(n, line, "");
        org.read_again(id);
        org.fill();
        assert!(!org.is_run(id, n), "dispatched without {line:?}");
        assert_eq!(org.why(id, n), from_request(n), "without {line:?}");
    }
}

#[test]
fn a_follow_up_line_taken_out_before_its_parent_was_named_still_holds() {
    let org = Org::new("late");
    org.put(1, "");
    org.put(20, "");
    org.put(21, "Follow-up of #20\n");
    org.edited(21, "Follow-up of #20\n", "");
    org.request_end(1, &[20]);
    let id = org.range(json!({"takes": "label:bug"}));
    org.waits(id, 1, 21, from_request(21));
    assert!(!org.is_run(id, 20), "#20 was dispatched");
}

// ---- 6. What makibad does not know --------------------------------------------------------------

#[test]
fn a_filing_whose_answer_was_lost_is_held() {
    let org = Org::new("lost");
    org.put(1, "");
    org.gh_will("lose");
    for i in 1..=3 {
        let r = org.file(&format!("makiba-request-1-{i}"), REQUEST);
        refused(r, ErrorKind::Unavailable, "it may have been written");
    }
    org.gh_will("");
    let (found, edited, closed) = (101, 102, 103);
    org.edited(edited, REQUEST, "");
    // Closed before any read, after an edit that added another line.
    org.edited(closed, REQUEST, &format!("{REQUEST}Follow-up of #1\n"));
    org.close(closed);
    org.put(4, &format!("Follow-up of #{closed}\n"));
    let id = org.range(json!({"takes": "label:bug"}));
    org.waits(id, 1, found, from_request(found));
    assert_eq!(org.why(id, edited), from_request(edited));
    assert_eq!(org.why(id, 4), from_request(4));
    assert!(!org.is_run(id, edited) && !org.is_run(id, 4));
}

#[test]
fn an_origin_that_cannot_be_read_holds_until_it_is_approved_by_name() {
    let org = Org::new("unread");
    org.put(1, "");
    for n in [41, 42, 43] {
        org.put(n, REQUEST);
        org.close(n);
    }
    org.change(41, |i| i["fail"] = json!(true));
    org.change(42, |i| i["who"]["author"] = Value::Null);
    // A filing of makibad's that a stranger renamed: its text is not trusted, and not a stranger's.
    org.change(43, |i| {
        i["who"]["timelineItems"] = whole(vec![json!({"actor": user(OTHER)})]);
    });
    let elsewhere = "x/other#5";
    let origins = ["#41", "#42", "#43", elsewhere];
    for (n, origin) in (31..).zip(origins) {
        org.put(n, &format!("Follow-up of {origin}\n"));
    }
    let id = org.range(json!({"takes": "label:bug", "at_once": 9}));
    org.waits(id, 1, 31, not_known(31, "#41"));
    for (n, origin) in (31..).zip(origins) {
        assert!(!org.is_run(id, n), "#{n} was dispatched");
        assert_eq!(org.why(id, n), not_known(n, origin), "#{n}");
    }
    // Approved by name they start, but for one that waits for another Issue meanwhile.
    org.put(50, NEEDS);
    org.put(35, &format!("Follow-up of {elsewhere}\nDepends on #50\n"));
    let id = org.range(json!({"issues": [31, 32, 33, 34, 35], "at_once": 9}));
    assert_eq!(org.candidate(id, 34)["origin_unread"], json!([elsewhere]));
    for n in 31..=34 {
        org.dispatched(id, n);
    }
    // An origin it did not have at the approval holds it again.
    org.edited(35, "Depends on", "Follow-up of x/other#6\nDepends on");
    org.close(50);
    org.read_again(id);
    org.fill();
    assert!(!org.is_run(id, 35), "#35 was dispatched");
    assert_eq!(org.why(id, 35), not_known(35, "x/other#5, x/other#6"));
}

#[test]
fn what_would_lose_an_origin_is_refused_before_it_is_sent() {
    let org = Org::new("refused");
    let named = |r| refused(r, ErrorKind::Conflict, "nothing was sent");
    named(org.file("makiba-request-1-1", ""));
    named(org.file("makiba-request-1-2", "Request: (makiba-request-7)\n"));
    named(org.file("makiba-request-7-1", "Request: (makiba-request-7)\n"));
    org.put(3, REQUEST);
    org.change(3, |i| i["who"]["author"] = Value::Null);
    let r = org.edit(3, REQUEST, "");
    refused(r, ErrorKind::Unavailable, "nothing was written");
    assert_eq!(org.writes(), 0);
    // An edit that takes no origin out asks nothing of who wrote it.
    org.edited(3, "It is slow.", "It is very slow.");
    assert_eq!(org.writes(), 1);
}

// ---- 7. An origin found out after a read --------------------------------------------------------

/// The virtual machine steps of one fill.
fn steps(org: &mut Org) -> u64 {
    let count = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&count);
    let every = move || {
        c.fetch_add(1, Ordering::Relaxed);
        false
    };
    let conn = org.w.conn_mut();
    conn.progress_handler(1, Some(every)).unwrap();
    assert!(org.fill().is_empty());
    let conn = org.w.conn_mut();
    conn.progress_handler(1, None::<fn() -> bool>).unwrap();
    count.load(Ordering::Relaxed)
}

#[test]
fn an_issue_named_for_a_request_after_the_read_that_admitted_it_waits() {
    let mut org = Org::new("named");
    org.put(1, "");
    org.put(2, "");
    org.put(3, "Follow-up of #2\n");
    let id = org.range(json!({"takes": "label:bug", "at_once": 1}));
    org.dispatched(id, 1);
    assert_eq!((org.why(id, 2), org.why(id, 3)), (admitted(), admitted()));
    org.request_end(1, &[2]);
    org.complete(id, 1);
    // A slot is free, and no read came since.
    assert!(org.fill().is_empty(), "dispatched what a request named");
    assert_eq!(org.ended(id), None, "ended before its next read");
    let before = steps(&mut org);
    for _ in 0..400 {
        org.w
            .append_event(&NewEvent {
                kind: "secretary_turn_read",
                actor: Some("makibad"),
                payload: Some(&json!({})),
                ..Default::default()
            })
            .unwrap();
    }
    assert_eq!(steps(&mut org), before, "the fill walks the history");
    org.until("the next read", || {
        (org.why(id, 2) != admitted()).then_some(())
    });
    assert_eq!(org.why(id, 2), from_request(2));
    assert_eq!(org.why(id, 3), from_request(3));
    assert!(!org.is_run(id, 2) && !org.is_run(id, 3));
}

#[test]
fn a_draft_read_before_the_origin_was_known_is_not_approved_but_read_again() {
    let org = Org::new("stale");
    org.put(1, "");
    org.put(2, "");
    let approvable = |id: i64, old: i64| {
        let r = org.approve_on(&org.person, id, old);
        refused(
            r,
            ErrorKind::Stale,
            "before makibad knew where #2 came from",
        );
        // makibad reads the draft again by itself, once.
        let read = org.read(id, old);
        assert_eq!(
            org.candidate(id, 2)["from_requests"],
            json!([{"request": 1, "source": "sample-dm"}])
        );
        for _ in 0..20 {
            org.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(org.read(id, old), read, "the draft is read again and again");
        org.approve_on(&org.person, id, read)
            .unwrap_or_else(|e| panic!("approve: {e:?}"));
    };
    // Named between the read shown and the approval.
    let id = org.propose(&org.secretary, json!({"issues": [1, 2]}));
    let read = org.read(id, 0);
    org.request_end(1, &[2]);
    approvable(id, read);
    org.dispatched(id, 2);
    org.complete(id, 1);
    org.complete(id, 2);
    // A draft whose read is of a makibad from before this change.
    let id = org.propose(&org.secretary, json!({"issues": [2]}));
    org.read(id, 0);
    let read = org.old_read(id, &[2]);
    approvable(id, read);
}

#[test]
fn an_approval_covers_only_the_requests_it_was_shown() {
    let org = Org::new("second");
    org.put(1, "");
    org.put(50, NEEDS);
    org.put(2, &format!("{REQUEST}Depends on #50\n"));
    let id = org.range(json!({"issues": [1, 2]}));
    org.request(2);
    org.request_end(2, &[2]);
    org.close(50);
    let why = "from request 1 (sample-dm), 2 (other-dm): only a range that lists #2, approved by the person after that, takes it";
    org.waits(id, 1, 2, Some(why.into()));
}

#[test]
fn nothing_starts_from_a_read_that_did_not_look_for_origins() {
    let org = Org::new("upgrade");
    org.put(1, "");
    org.put(2, REQUEST);
    let id = org.propose(&org.secretary, json!({"takes": "label:bug"}));
    let read = org.read(id, 0);
    org.approve_on(&org.person, id, read).unwrap();
    org.old_read(id, &[1, 2]);
    assert!(org.fill().is_empty(), "dispatched from an old read");
    assert_eq!(org.ended(id), None);
    org.waits(id, 1, 2, from_request(2));
}

// ---- 8. Whose approval --------------------------------------------------------------------------

#[test]
fn only_the_persons_approval_of_a_range_or_lane_that_lists_it_counts() {
    let org = Org::new("whose");
    org.ledger();
    org.put(1, "");
    org.put(50, NEEDS);
    org.put(2, &format!("{REQUEST}Depends on #50\n"));
    org.put(3, REQUEST);
    let id = org.propose(&org.secretary, json!({"issues": [1, 2]}));
    let read = org.read(id, 0);
    let r = org.approve_on(&org.operator, id, read);
    assert!(r.is_err(), "the operator approved a range: {r:?}");
    org.approve_on(&org.person, id, read).unwrap();
    org.dispatched(id, 1);
    assert!(!org.is_run(id, 2));
    org.close(50);
    org.dispatched(id, 2);
    // A lane by hand takes the one it lists, and one without a list takes none.
    let lane = |issues: Value| {
        org.propose(
            &org.person,
            json!({"lane": "triage", "at_once": 1, "issues": issues}),
        )
    };
    let id = lane(json!([3]));
    org.approve(id);
    org.dispatched(id, 3);
    org.complete(id, 3);
    org.put(4, REQUEST);
    org.put(5, "");
    let id = lane(json!([]));
    org.approve(id);
    // Read before #5 is waited for: #4 would take the lane's one place.
    org.read_again(id);
    org.fill();
    assert!(!org.is_run(id, 4), "#4 was dispatched");
    org.dispatched(id, 5);
    org.complete(id, 5);
    org.read_again(id);
    org.fill();
    assert!(!org.is_run(id, 4), "#4 was dispatched");
    assert_eq!(org.why(id, 4), from_request(4));
}

// ---- 9. What is not marked ----------------------------------------------------------------------

#[test]
fn ordinary_work_and_a_strangers_words_are_as_before() {
    let org = Org::new("ordinary");
    org.put(1, "");
    org.put(2, REQUEST);
    // A stranger's Issue: its words mark nothing, also when an edit takes them out.
    org.put(3, REQUEST);
    org.change(3, |i| i["who"]["author"] = user(OTHER));
    org.edited(3, REQUEST, "");
    org.put(4, REQUEST);
    org.change(4, |i| i["who"]["author"] = user(OTHER));
    org.put(5, "Follow-up of #3\n");
    org.put(6, "Follow-up of #4\n");
    // An edit GitHub refused added nothing.
    org.put(7, "");
    org.gh_will("refuse");
    let r = org.edit(7, "Model: sonnet\n", &format!("Model: sonnet\n{REQUEST}"));
    refused(r, ErrorKind::Conflict, "nothing was written");
    org.gh_will("");
    org.put(8, "Follow-up of #1\n");
    let id = org.range(json!({"takes": "label:bug", "at_once": 9}));
    for n in [1, 5, 6, 7, 8] {
        org.dispatched(id, n);
    }
    org.waits(id, 1, 2, from_request(2));
    assert!(org.why(id, 3).unwrap().starts_with("author ("));
}

// ---- 10. What the person sees -------------------------------------------------------------------

#[test]
fn the_range_to_approve_says_where_the_work_came_from() {
    let org = Org::new("shown");
    org.put(1, "");
    org.put(50, NEEDS);
    org.put(2, REQUEST);
    org.put(3, &format!("{REQUEST}Depends on #50\n"));
    org.put(4, "Follow-up of x/other#5\n");
    org.request_end(1, &[2]);
    let again = json!({"id": 1, "issues": [format!("o/{}#3", org.slug)]});
    let e = org
        .call(&org.secretary, "request_end", again)
        .expect_err("ended twice");
    assert!(e.message.ends_with("already (o/shown#2)"), "{e:?}");
    let id = org.propose(
        &org.secretary,
        json!({"issues": [1, 2, 3, 4], "follow_ups": "inside"}),
    );
    org.read(id, 0);
    let entry = org.candidate(id, 1);
    assert_eq!(entry["from_requests"], json!([]), "{entry}");
    assert_eq!(entry["origin_unread"], json!([]), "{entry}");
    for (lang, sent, unknown) in [
        (
            "en",
            "This work came from a request sent through sample-dm.",
            "Where this work came from is not known.",
        ),
        (
            "ja",
            "\u{3053}\u{306e}\u{4f5c}\u{696d}\u{306f}\u{3001}sample-dm \
             \u{304b}\u{3089}\u{5c4a}\u{3044}\u{305f}\u{4f9d}\u{983c}\u{304c}\u{3082}\u{3068}\
             \u{306b}\u{306a}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}\u{3002}",
            "\u{3053}\u{306e}\u{4f5c}\u{696d}\u{306e}\u{3082}\u{3068}\u{306b}\u{306a}\u{3063}\
             \u{305f}\u{4f9d}\u{983c}\u{304c}\u{3042}\u{308b}\u{304b}\u{3069}\u{3046}\u{304b}\
             \u{306f}\u{3001}\u{78ba}\u{304b}\u{3081}\u{3089}\u{308c}\u{3066}\u{3044}\u{307e}\
             \u{305b}\u{3093}\u{3002}",
        ),
    ] {
        let model = screen::model(&org.status(), 0, &Words::new(lang));
        let of = |list: &str, field: &str, n: i64| -> String {
            entries(&model, list)
                .into_iter()
                .find(|e| e["issue"] == json!(n))
                .unwrap_or_else(|| panic!("no #{n} in {list}"))[field]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(of("would_start", "detail", 1), "", "{lang}");
        assert_eq!(of("would_start", "detail", 2), sent, "{lang}");
        assert_eq!(of("would_start", "detail", 4), unknown, "{lang}");
        let why = of("not_now", "why", 3);
        assert!(why.starts_with("waits_for #50"), "{lang}: {why}");
        assert!(why.ends_with(sent), "{lang}: {why}");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["range", "approve", &id.to_string()])
        .env("MAKIBA_STATE_DIR", org.tmp.path())
        .env("MAKIBA_PERSON_KEY", org.tmp.path().join("person.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_BASE", "stub")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let line = |n: i64| {
        said.lines()
            .find(|l| l.starts_with(&format!("  #{n} ")))
            .unwrap_or_else(|| panic!("no line of #{n}: {said}"))
    };
    let sent = ", from a request sent through sample-dm";
    assert!(!line(1).contains("request"), "{said}");
    assert!(line(2).ends_with(sent), "{said}");
    assert!(line(3).ends_with(sent), "{said}");
    assert!(line(4).ends_with(", origin not known"), "{said}");
    assert!(
        said.contains("inside (taken from the budget, unless they need a host, name a stop line or come from a request)"),
        "{said}"
    );
}

/// Every entry of the lists named `list` anywhere in the screen's model.
fn entries(v: &Value, list: &str) -> Vec<Value> {
    match v {
        Value::Object(m) => m
            .iter()
            .flat_map(|(k, v)| match v {
                Value::Array(all) if k == list => all.clone(),
                _ => entries(v, list),
            })
            .collect(),
        Value::Array(all) => all.iter().flat_map(|v| entries(v, list)).collect(),
        _ => Vec::new(),
    }
}

// ---- 11. The words ------------------------------------------------------------------------------

#[test]
fn the_skills_the_help_and_the_threat_model_say_it() {
    let file = |path: &str| {
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
    };
    let skill = file("skills/issue/SKILL.md");
    for words in [
        "`makibad` keeps where an Issue came from: the name it was filed under, its `Request:` line, its `Follow-up of` line. No edit takes that away.",
        "So every Issue you file out of work on such an Issue carries `Follow-up of #N`, whatever its form, and goes to the person in the next range you draft.",
        "For a range that lists the Issue, take the line out before you draft the range",
    ] {
        assert!(skill.contains(words), "not in the skill: {words}");
    }
    assert!(file("skills/conveyor/SKILL.md").contains(
        "with no new approval, but for a slice of an Issue made from a request, which waits for a range that lists it"
    ));
    let model = file("docs/threat-model.md");
    let part = model
        .lines()
        .find(|l| l.starts_with("**A request from outside to the secretary.**"))
        .unwrap();
    for words in [
        "makibad itself keeps an Issue filed for a request, and each follow-up of it, out of every range and lane until the person approved a range that lists it by its number",
        "that it starts no such task with `dispatch`",
    ] {
        assert!(part.contains(words), "not in the threat model: {words}");
    }
    assert!(!part.contains("stays off until"), "{part}");
    let help = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["request", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains("Since makiba#2884 makibad itself keeps an Issue filed for a request"),
        "{help}"
    );
    assert!(!help.contains("one press waits until"), "{help}");
}
