//! Issue 2919: one read of a range takes one answer from GitHub for each Issue, its text and who
//! wrote it, and briefs, dependencies and origins all use that one (A). What a trusted text names is
//! recorded also from a read that is not used (B), and an edit records the origins it adds only once
//! GitHub said who opened the Issue (C). `tests/request_mark_2884.rs` declares the hold itself.
//!
//! The door and the belt run in this process on the stand-in base, `gh` is a stand-in script over
//! one file that notes what it answered, and the cases run one at a time. #1 is an ordinary Issue,
//! and #50 stays open until a case lets what waits for it go.

// source-scan: yes

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::StateWriter;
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
/// The account of `gh`, and a stranger's.
const ME: i64 = 1;
const OTHER: i64 = 2;
const REPO: &str = "o/once";
const REQUEST: &str = "Request: (makiba-request-1)\n";
const NEEDS: &str = "Needs the person: a word to start this\n";

/// `state.json` holds the Issues by number, and `no_prs`: the open pull requests cannot be listed;
/// `who_fails_at`: which question of a read who wrote its Issues fails. Of an Issue:
/// - `later`: what its text is from the second time a read asks for it on, and `twice`: the row the
///   open list gives after its own;
/// - `who_later`: who opened it, from the second time a read asks on;
/// - `gone`: GitHub does not know it when asked who wrote it;
/// - `no_comments`: its comments cannot be loaded.
///
/// `asked` gets a line for each answer of a read about Issues: `list`, `view <n>`, `who <n> ...`.
/// While the file `hold` names an Issue, a question who wrote that one waits, and `held` says so.
const STAND_IN: &str = r##"#!/usr/bin/env python3
import json, os, re, sys, time

a = sys.argv[1:]
root = os.environ["FAKE_GH_DIR"]
path = os.path.join(root, "state.json")

def load():
    with open(path) as h:
        return json.load(h)

state = load()
issues = state["issues"]

def fail(why):
    print("gh: " + why, file=sys.stderr)
    sys.exit(1)

def note(line):
    with open(os.path.join(root, "asked"), "a") as h:
        h.write(line + "\n")

def turn(what):
    """How often the read has asked for this, with this time."""
    turns = os.path.join(root, "turns.json")
    seen = {}
    if what is not None:
        with open(turns) as h:
            seen = json.load(h)
        seen[what] = seen.get(what, 0) + 1
    with open(turns, "w") as h:
        json.dump(seen, h)
    return seen.get(what, 0)

if a[0] == "pr":
    if state.get("no_prs") and a[a.index("--state") + 1] == "open":
        fail("no answer")
    print("[]")
elif a[:2] == ["issue", "list"]:
    rows = []
    for i in sorted(issues.values(), key=lambda i: i["number"]):
        if i["state"] == a[a.index("--state") + 1].upper():
            rows += [i] + ([{**i, **i["twice"]}] if "twice" in i else [])
    if "createdAt" in a[a.index("--json") + 1]:
        turn(None)
        note("list")
    print(json.dumps(rows))
elif a[:2] == ["issue", "view"]:
    fields = a[a.index("--json") + 1].split(",")
    if a[2] not in issues or ("comments" in fields and issues[a[2]].get("no_comments")):
        fail("no answer")
    i = issues[a[2]]
    if "body" in fields:
        note("view " + a[2])
        if turn("view " + a[2]) > 1:
            i = {**i, **i.get("later", {})}
    print(json.dumps(i))
elif a == ["api", "--hostname", "github.com", "user"]:
    print(json.dumps({"id": 1, "type": "User"}))
elif a[:2] == ["api", "graphql"]:
    asked = [m.groups() for m in (re.fullmatch(r"n(\d+)=(\d+)", x) for x in a) if m]
    hold = os.path.join(root, "hold")
    if os.path.exists(hold) and open(hold).read() in [n for _, n in asked]:
        open(os.path.join(root, "held"), "w").close()
        while os.path.exists(hold):
            time.sleep(0.02)
        issues = load()["issues"]
    if os.path.exists(os.path.join(root, "turns.json")) and turn("who") == state.get("who_fails_at"):
        fail("no answer")
    for _, n in asked:
        if issues[n].get("gone"):
            fail("Could not resolve to an issue or pull request with the number of %s." % n)
    out = {}
    for k, n in asked:
        who = issues[n]["who"]
        if "who_later" in issues[n] and turn("who " + n) > 1:
            who["author"] = issues[n]["who_later"]
        out["i" + k] = who
    note(" ".join(["who"] + [n for _, n in asked]))
    print(json.dumps({"data": {"repository": out, "nodes": []}}))
else:
    rest, sent = a[3:], None
    if rest[0] == "--method":
        rest, sent = [rest[2]], json.load(open(rest[4]))
    i = issues[rest[0].split("/")[4]]
    if sent is not None:
        i.update({k: sent[k] for k in ("title", "body") if k in sent})
        with open(path + ".new", "w") as h:
            json.dump(state, h)
        os.rename(path + ".new", path)
    print(json.dumps({"number": i["number"], "title": i["title"], "body": i["body"],
        "labels": i["labels"], "state": i["state"].lower(), "comments": 0,
        "user": {"login": "someone"}, "created_at": i["createdAt"], "updated_at": i["createdAt"],
        "html_url": "https://github.com/o/once/issues/%d" % i["number"]}))
"##;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The folder the tests share.
fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "goals", "repos", "workers", "docs"] {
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

/// Why #`n` waits, once it is known to come from the request.
fn from_request(n: i64) -> String {
    format!(
        "from request 1 (sample-dm): only a range that lists #{n}, approved by the person after that, takes it"
    )
}

struct Org {
    _tmp: tempfile::TempDir,
    answers: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    belt: RefCell<Belt>,
    /// The last field: fields drop in order, and `belt` stops before the next case begins.
    _one: MutexGuard<'static, ()>,
}

impl Org {
    /// An organization with one project, request 1 and the open Issues #1 and #50.
    fn new() -> Org {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let root = init();
        let answers = root.join("answers");
        std::fs::remove_dir_all(&answers).unwrap();
        std::fs::create_dir_all(&answers).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("once", None, Some(&format!("https://github.com/{REPO}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let org = Org {
            _one: one,
            answers,
            w: StateWriter::open(&db).unwrap(),
            door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
            person,
            secretary,
            belt: RefCell::new(Belt::from_env(root.join("repos"))),
            _tmp: tmp,
        };
        org.save(&json!({"issues": {}}));
        org.put(1, "");
        org.put(50, NEEDS);
        org.call(
            &org.person,
            "request",
            json!({"key": format!("{:032x}", 1), "from": "sample-dm", "words_by": "person",
                   "text": "Make the page faster."}),
        )
        .unwrap();
        org
    }

    // ---- GitHub ----

    fn state(&self) -> Value {
        let text = std::fs::read_to_string(self.answers.join("state.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn save(&self, v: &Value) {
        let new = self.answers.join("state.json.test");
        std::fs::write(&new, v.to_string()).unwrap();
        std::fs::rename(new, self.answers.join("state.json")).unwrap();
    }

    /// Issue `n` in `state`, written by `ME` and never edited, its text ending in `lines`.
    fn put_as(&self, n: i64, state: &str, lines: &str) {
        let body = format!(
            "## Why\nIt is slow.\n\n## Definition of done\n- It is fast.\n\n## Goal clause\n\n- G1 Ship small\n\nModel: sonnet\n{lines}"
        );
        let at = "2026-11-01T00:00:00Z";
        let whole = json!({"totalCount": 0, "pageInfo": {"hasNextPage": false}, "nodes": []});
        let mut v = self.state();
        v["issues"][n.to_string()] = json!({
            "number": n, "title": format!("Title {n}"), "body": body, "state": state,
            "labels": [{"name": "bug"}], "milestone": null, "comments": [],
            "createdAt": at, "updatedAt": at,
            "who": {"number": n, "author": user(ME), "lastEditedAt": null,
                    "userContentEdits": whole.clone(), "timelineItems": whole,
                    "comments": {"nodes": []}}});
        self.save(&v);
    }

    fn put(&self, n: i64, lines: &str) {
        self.put_as(n, "OPEN", lines);
    }

    fn put_closed(&self, n: i64, lines: &str) {
        self.put_as(n, "CLOSED", lines);
    }

    fn set(&self, key: &str, value: Value) {
        let mut v = self.state();
        v[key] = value;
        self.save(&v);
    }

    fn change(&self, n: i64, key: &str, value: Value) {
        let mut v = self.state();
        v["issues"][n.to_string()][key] = value;
        self.save(&v);
    }

    fn author(&self, n: i64, who: Value) {
        let mut v = self.state();
        v["issues"][n.to_string()]["who"]["author"] = who;
        self.save(&v);
    }

    fn close(&self, n: i64) {
        self.change(n, "state", json!("CLOSED"));
    }

    fn text(&self, n: i64) -> String {
        let v = self.state();
        v["issues"][n.to_string()]["body"].as_str().unwrap().into()
    }

    /// The line that names the request goes out of #`n`, written on GitHub itself.
    fn take_the_line_out(&self, n: i64) {
        let text = self.text(n);
        assert!(text.contains(REQUEST), "{text}");
        self.change(n, "body", json!(text.replace(REQUEST, "")));
    }

    /// From here on a question who wrote #`n` waits, until `let_go`.
    fn hold(&self, n: i64) {
        std::fs::write(self.answers.join("hold"), n.to_string()).unwrap();
    }

    fn held(&self) -> Option<()> {
        self.answers.join("held").exists().then_some(())
    }

    fn let_go(&self) {
        std::fs::remove_file(self.answers.join("hold")).unwrap();
        std::fs::remove_file(self.answers.join("held")).unwrap();
    }

    /// What the newest read was answered about Issues, in order.
    fn asked(&self) -> Vec<String> {
        let all = std::fs::read_to_string(self.answers.join("asked")).unwrap();
        let (_, newest) = all.rsplit_once("list\n").expect("a read");
        std::iter::once("list")
            .chain(newest.lines())
            .map(String::from)
            .collect()
    }

    /// How often the newest read was answered `what` (`view` or `who`) about #`n`.
    fn answers(&self, what: &str, n: i64) -> usize {
        let n = n.to_string();
        self.asked()
            .iter()
            .filter(|l| l.starts_with(what))
            .flat_map(|l| l.split(' ').skip(1))
            .filter(|w| *w == n)
            .count()
    }

    // ---- the door and the belt ----

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(key), verb, args, None, key == self.secretary)
    }

    /// The secretary's edit that writes the line `Request:` into #`n`.
    fn name_the_request(&self, n: i64) -> Result<Value, DoorError> {
        let text = self.text(n);
        let args = json!({"action": "edit", "repo": REPO, "number": n,
                          "body_sha": sha256_hex(&text), "body": format!("{text}{REQUEST}")});
        self.door
            .handle(Some(&self.secretary), "issue", args, None, true)
    }

    fn propose(&self, more: Value) -> i64 {
        let mut args = json!({"action": "propose", "project": "once", "issues": [],
                              "at_once": 4, "budget_tasks": 9, "brief_head": "The brief head."});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.call(&self.secretary, "range", args).unwrap()["id"]
            .as_i64()
            .unwrap()
    }

    /// The belt's passes run until `done` answers.
    fn until<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = done() {
                return v;
            }
            assert!(start.elapsed() < WAIT, "watchdog: {what}");
            self.belt.borrow_mut().pass(&self.w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The belt's passes run until range `id` has a read newer than event `after` that is
    /// `complete`, or failed.
    fn read(&self, id: i64, after: i64, complete: bool) -> i64 {
        self.until(&format!("a read of range {id} ({complete})"), || {
            self.w
                .conn()
                .query_row(
                    "SELECT id FROM events WHERE kind = 'range_read'
                       AND json_extract(payload_json, '$.range_id') = ?1 AND id > ?2
                       AND json_extract(payload_json, '$.complete') = ?3
                     ORDER BY id DESC LIMIT 1",
                    (id, after, complete),
                    |r| r.get(0),
                )
                .optional()
                .unwrap()
        })
    }

    /// Two complete reads more: the second began after everything changed before this call.
    fn read_again(&self, id: i64) {
        let newest = self
            .w
            .conn()
            .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
            .unwrap();
        let first = self.read(id, newest, true);
        self.read(id, first, true);
    }

    /// A range by the label, approved and at work: it dispatched #1 and read on.
    fn at_work(&self) -> i64 {
        let id = self.propose(json!({"takes": "label:bug"}));
        let read = self.read(id, 0, true);
        self.call(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        )
        .unwrap();
        self.dispatched(id, 1);
        self.read_again(id);
        id
    }

    /// The one read of a draft that lists `issues`: its id, and what is recorded of the read.
    fn draft(&self, issues: Value) -> (i64, Value) {
        let id = self.propose(json!({"issues": issues}));
        let read = self.read(id, 0, true);
        let payload: String = self
            .w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE id = ?1",
                [read],
                |r| r.get(0),
            )
            .unwrap();
        (id, serde_json::from_str(&payload).unwrap())
    }

    /// The title of candidate `n` of range `id`, and why it is left out; empty when it is admitted.
    fn candidate(&self, id: i64, n: i64) -> (String, String) {
        self.w
            .conn()
            .query_row(
                "SELECT title, CASE admitted WHEN 1 THEN '' ELSE left_out_why END
                 FROM range_candidates WHERE range_id = ?1 AND issue = ?2",
                [id, n],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn why(&self, id: i64, n: i64) -> String {
        self.candidate(id, n).1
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

    /// #50 closes, so #`n` waits for nothing but its own origin; it is still not started.
    #[track_caller]
    fn still_waits(&self, id: i64, n: i64) {
        self.close(50);
        self.read_again(id);
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .expect("the fill");
        assert!(!self.is_run(id, n), "#{n} was dispatched");
        assert_eq!(self.why(id, n), from_request(n));
    }
}

// ---- A. One answer for each Issue ----------------------------------------------------------------

#[test]
fn what_the_first_answer_of_a_read_named_is_not_lost_to_a_later_one() {
    let org = Org::new();
    org.put_closed(20, REQUEST);
    org.change(20, "who_later", Value::Null);
    org.put(21, "Follow-up of #20\nDepends on #50\n");
    let id = org.at_work();
    assert_eq!(org.why(id, 21), from_request(21));
    org.take_the_line_out(20);
    org.still_waits(id, 21);
}

#[test]
fn brief_dependency_and_origin_use_one_answer_when_github_answers_differently_each_time() {
    let org = Org::new();
    org.put(6, "");
    org.change(6, "twice", json!({"title": "Second 6", "body": "Second."}));
    org.put_closed(20, REQUEST);
    org.change(20, "title", json!("First 20"));
    let later = json!({"title": "Second 20", "body": "Second.", "state": "OPEN"});
    org.change(20, "later", later);
    org.change(20, "who_later", user(OTHER));
    org.put(21, "Follow-up of #20\nDepends on #20\n");
    let (id, read) = org.draft(json!([6, 21]));
    for (what, n) in [("view", 20), ("who", 20), ("who", 6)] {
        assert_eq!(org.answers(what, n), 1, "{what} {n}: {:?}", org.asked());
    }
    assert_eq!(org.candidate(id, 6), ("Title 6".into(), String::new()));
    // The dependency is closed, the text is the first one, and it names the request.
    assert_eq!(org.why(id, 21), "");
    let brief = read["named_text"]["21"].as_str().unwrap();
    assert!(brief.contains("First 20"), "{brief}");
    let marks = read["from_requests"].as_array().unwrap();
    let of = |n: i64| marks.iter().find(|m| m["issue"] == json!(n));
    assert_eq!(of(21).unwrap()["requests"][0]["request"], json!(1));
}

#[test]
fn five_issues_with_a_dependency_and_a_named_issue_each_cost_fourteen_questions() {
    let org = Org::new();
    for n in 1..=5 {
        org.put_closed(10 + n, "");
        org.put_closed(20 + n, "");
        let lines = format!("Depends on #{}\nSee #{}.\n", 10 + n, 20 + n);
        org.put(n, &lines);
    }
    // Only the five and what they name are asked for by a number of their own.
    org.close(50);
    let (id, _) = org.draft(json!([1, 2, 3, 4, 5]));
    assert_eq!(org.why(id, 5), "");
    let asked = org.asked();
    assert_eq!(asked.len(), 14, "{asked:?}");
}

#[test]
fn an_issue_github_does_not_know_costs_the_others_of_its_question_no_second_answer() {
    let org = Org::new();
    org.put_closed(60, "");
    org.change(60, "gone", json!(true));
    org.put_closed(61, "");
    org.put(21, "Depends on #60\nDepends on #61\n");
    let (id, _) = org.draft(json!([21]));
    // Its text was read, so its state is known.
    assert_eq!(org.why(id, 21), "");
    assert_eq!(org.answers("who", 61), 1, "{:?}", org.asked());
}

#[test]
fn comments_that_cannot_be_loaded_cost_only_the_brief_that_issue() {
    let org = Org::new();
    org.put_closed(60, "");
    org.change(60, "no_comments", json!(true));
    org.put_closed(61, "");
    org.put(21, "Depends on #60\nDepends on #61\n");
    let (id, read) = org.draft(json!([21]));
    assert_eq!(org.why(id, 21), "");
    let brief = read["named_text"]["21"].as_str().unwrap();
    assert!(brief.contains("Title 61"), "{brief}");
    let none = "Issue #60: makibad has no text of it (it could not be read)";
    assert!(brief.contains(none), "{brief}");
    for n in [60, 61] {
        assert_eq!(org.answers("who", n), 1, "{n}: {:?}", org.asked());
    }
}

#[test]
fn an_origin_named_by_a_text_read_only_for_a_brief_is_read_too() {
    let org = Org::new();
    org.put(20, NEEDS);
    org.put(21, "Follow-up of #20\nDepends on #50\n");
    let id = org.at_work();
    org.close(20);
    org.read_again(id);
    assert_eq!(org.why(id, 21), "waits_for #50");
    // On GitHub itself, a line in the closed parent names an Issue that was never read.
    org.put_closed(30, REQUEST);
    let text = format!("{}Follow-up of #30\n", org.text(20));
    org.change(20, "body", json!(text));
    org.still_waits(id, 21);
}

// ---- B. A read that is not used ------------------------------------------------------------------

#[test]
fn what_a_read_saw_before_it_failed_is_kept() {
    let org = Org::new();
    org.put(2, &format!("Depends on #50\n{REQUEST}"));
    org.set("no_prs", json!(true));
    let draft = org.propose(json!({"takes": "label:bug"}));
    org.read(draft, 0, false);
    org.take_the_line_out(2);
    org.set("no_prs", json!(false));
    let id = org.at_work();
    org.still_waits(id, 2);
}

#[test]
fn what_was_answered_before_a_later_question_failed_is_kept() {
    let org = Org::new();
    org.put(2, &format!("Depends on #50\n{REQUEST}"));
    // With #1 and #50, 30 open Issues: two questions who wrote them.
    for n in 3..=29 {
        org.put(n, "");
        org.change(n, "labels", json!([]));
    }
    org.set("who_fails_at", json!(2));
    let draft = org.propose(json!({"takes": "label:bug"}));
    org.read(draft, 0, false);
    assert_eq!(org.answers("who", 2), 1, "{:?}", org.asked());
    org.take_the_line_out(2);
    org.set("who_fails_at", Value::Null);
    let id = org.at_work();
    org.still_waits(id, 2);
}

#[test]
fn what_a_read_saw_whose_range_ended_meanwhile_is_kept() {
    let org = Org::new();
    org.put(2, &format!("Depends on #50\n{REQUEST}"));
    org.hold(2);
    let ended = org.propose(json!({"takes": "label:bug"}));
    org.until("a read under way", || org.held());
    let args = json!({"action": "end", "id": ended, "reason": "enough"});
    org.call(&org.person, "range", args).unwrap();
    org.take_the_line_out(2);
    org.let_go();
    // A range at work is read on only once the read of the ended draft has come to its end.
    let id = org.at_work();
    org.still_waits(id, 2);
}

// ---- C. An edit through makibad ------------------------------------------------------------------

#[test]
fn a_line_an_edit_adds_to_a_strangers_issue_holds_nothing() {
    let org = Org::new();
    org.put(20, "");
    org.author(20, user(OTHER));
    org.put(21, "Follow-up of #20\n");
    org.name_the_request(20).unwrap();
    assert!(org.text(20).contains(REQUEST));
    let id = org.at_work();
    org.dispatched(id, 21);
}

#[test]
fn an_edit_that_adds_an_origin_is_not_sent_while_github_does_not_say_who_opened_the_issue() {
    let org = Org::new();
    org.put(20, "");
    org.author(20, Value::Null);
    let before = org.text(20);
    let e = org.name_the_request(20).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    assert!(e.message.contains("nothing was written"), "{e:?}");
    assert_eq!(org.text(20), before);
}

#[test]
fn an_edit_judged_by_accounts_that_changed_meanwhile_is_not_sent() {
    let org = Org::new();
    for (parent, child) in [(20, 21), (30, 31)] {
        org.put(parent, "");
        org.put(child, &format!("Follow-up of #{parent}\n"));
    }
    // No list is set and no account recorded: the edit goes by the account of gh.
    org.name_the_request(30).unwrap();
    let before = org.text(20);
    org.hold(20);
    let e = std::thread::scope(|s| {
        let (door, key) = (&org.door, org.secretary.as_str());
        let args = json!({"action": "edit", "repo": REPO, "number": 20,
                          "body_sha": sha256_hex(&before), "body": format!("{before}{REQUEST}")});
        let edit = s.spawn(move || door.handle(Some(key), "issue", args, None, true));
        // An edit that asks nothing ends without being held.
        org.until("the edit's question", || {
            org.held().or_else(|| edit.is_finished().then_some(()))
        });
        let set = json!({"action": "set", "key": "issue_authors", "project": "once",
                         "value": format!("{ME},{OTHER}")});
        org.call(&org.person, "config", set).unwrap();
        let _ = std::fs::remove_file(org.answers.join("hold"));
        edit.join().unwrap()
    })
    .expect_err("the edit was sent");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("nothing was sent"), "{e:?}");
    assert_eq!(org.text(20), before);
    org.name_the_request(20).unwrap();
    // Both lines hold what follows, though no read ever sees them.
    org.take_the_line_out(20);
    org.take_the_line_out(30);
    let id = org.at_work();
    org.still_waits(id, 21);
    org.still_waits(id, 31);
}

// ---- The words -----------------------------------------------------------------------------------

#[test]
fn the_threat_model_and_the_help_say_what_is_true_and_what_is_left() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/threat-model.md");
    let model = std::fs::read_to_string(path).unwrap();
    let part = model
        .lines()
        .find(|l| l.starts_with("**A request from outside to the secretary.**"))
        .unwrap();
    for words in [
        "One read of a range takes one answer from GitHub for each Issue, its text and who wrote it, and everything makibad decides from that read uses that answer (#2919).",
        "What a text by the project's accounts names is kept also when the read fails after it.",
        "An edit through makibad adds an origin only once GitHub said who opened the Issue; when a stranger opened it, the line holds nothing.",
        "In an Issue makibad had read before and that is closed before its next read, the line is seen only if a later read asks for that Issue again",
        "A line taken out again before a read has recorded it is not seen; a read that makibad's own stop cuts off records nothing.",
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
        "Since makiba#2919 one read of a range takes one answer from GitHub for each Issue, so no second answer hides what the first one said.",
        "Not seen for sure: a line written on GitHub itself into a closed Issue that was read before, and one taken out there again before a read has recorded it.",
    ] {
        assert!(help.contains(words), "not in the help: {words}\n{help}");
    }
}
