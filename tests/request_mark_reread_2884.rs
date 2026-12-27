//! Issue 2884: an Issue that a read had given once is read again as an origin when its text is not
//! trusted any more (A), the origins an edit adds are recorded before it is sent and withdrawn only
//! when GitHub refused it (B), and a draft is shown again when an origin of any Issue of it was
//! found since (C). `tests/request_mark_2884.rs` declares the hold itself.
//!
//! The door and the belt run in this process on the stand-in base, `gh` is a stand-in script over
//! one file, and the cases run one at a time, as there. In the cases of A and B #21, a follow-up of
//! #20, waits for #50 until everything about #20 has happened, and #1 is the control.

// source-scan: yes

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event or a file.
const WAIT: Duration = Duration::from_secs(90);
/// The account of `gh`, and a stranger's.
const ME: i64 = 1;
const OTHER: i64 = 2;
const REPO: &str = "o/again";
const REQUEST: &str = "Request: (makiba-request-1)\n";
const NEEDS: &str = "Needs the person: a word to start this\n";
/// Why #21 is left out while #20 does not count as read.
const NOT_READ: &str = "origin not known (#20 could not be read): only a range that lists #21, approved by the person after that, takes it";

/// `state.json` holds the Issues by number, and `refuse`: a write is refused. Of an Issue,
/// `no_view`: its text cannot be read by itself; `no_answer`: a question who wrote it fails;
/// `every_other`: each second such question gets no author. While the file `hold` is there, an answer on who wrote the texts
/// waits, and `held` says that one does; `hold_write` and `held_write` do the same for a write.
const STAND_IN: &str = r##"#!/usr/bin/env python3
import json, os, re, sys, time

a = sys.argv[1:]
root = os.environ["FAKE_GH_DIR"]
path = os.path.join(root, "state.json")
with open(path) as h:
    state = json.load(h)
issues = state["issues"]

def fail(why):
    print("gh: " + why, file=sys.stderr)
    sys.exit(1)

def wait(name):
    hold = os.path.join(root, "hold" + name)
    if os.path.exists(hold):
        open(os.path.join(root, "held" + name), "w").close()
        while os.path.exists(hold):
            time.sleep(0.02)
    with open(path) as h:
        return json.load(h)

if a[0] == "pr":
    print("[]")
elif a[:2] == ["issue", "list"]:
    of = a[a.index("--state") + 1].upper()
    print(json.dumps([i for i in issues.values() if i["state"] == of]))
elif a[:2] == ["issue", "view"]:
    if a[2] not in issues or issues[a[2]].get("no_view"):
        fail("no answer")
    print(json.dumps(issues[a[2]]))
elif a == ["api", "--hostname", "github.com", "user"]:
    print(json.dumps({"id": 1, "type": "User"}))
elif a[:2] == ["api", "graphql"]:
    issues = wait("")["issues"]
    out = {}
    for x in a:
        m = re.fullmatch(r"n(\d+)=(\d+)", x)
        if m:
            i = issues[m[2]]
            if i.get("no_answer"):
                fail("no answer")
            if i.get("every_other"):
                asked = os.path.join(root, "asked")
                if os.path.exists(asked):
                    os.remove(asked)
                    i["who"]["author"] = None
                else:
                    open(asked, "w").close()
            out["i" + m[1]] = i["who"]
    print(json.dumps({"data": {"repository": out, "nodes": []}}))
else:
    rest, sent = a[3:], None
    if rest[0] == "--method":
        rest, sent = [rest[2]], json.load(open(rest[4]))
    if sent is not None:
        state = wait("_write")
    i = state["issues"][rest[0].split("/")[4]]
    if sent is not None:
        if state["refuse"]:
            fail("Validation Failed (HTTP 422)")
        i.update({k: sent[k] for k in ("title", "body") if k in sent})
        with open(path + ".new", "w") as h:
            json.dump(state, h)
        os.rename(path + ".new", path)
    print(json.dumps({"number": i["number"], "title": i["title"], "body": i["body"],
        "labels": i["labels"], "state": i["state"].lower(), "comments": 0,
        "user": {"login": "someone"}, "created_at": i["createdAt"], "updated_at": i["createdAt"],
        "html_url": "https://github.com/o/again/issues/%d" % i["number"]}))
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

/// A history that came whole.
fn whole(nodes: Vec<Value>) -> Value {
    json!({"totalCount": nodes.len(), "pageInfo": {"hasNextPage": false}, "nodes": nodes})
}

fn user(id: i64) -> Value {
    json!({"__typename": "User", "databaseId": id})
}

fn waits_for_approval(n: i64) -> String {
    format!(
        "from request 1 (sample-dm): only a range that lists #{n}, approved by the person after that, takes it"
    )
}

struct Org {
    tmp: tempfile::TempDir,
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
    /// An organization with one project, request 1 and the ordinary Issue #1.
    fn new() -> Org {
        let org = Org::without_a_request();
        org.request();
        org
    }

    fn without_a_request() -> Org {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let root = init();
        let answers = root.join("answers");
        std::fs::remove_dir_all(&answers).unwrap();
        std::fs::create_dir_all(&answers).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("again", None, Some(&format!("https://github.com/{REPO}")))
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
            tmp,
        };
        org.save(&json!({"issues": {}, "refuse": false}));
        org.put(1, "");
        org
    }

    /// Request 1 is handed over.
    fn request(&self) {
        self.call(
            &self.person,
            "request",
            json!({"key": format!("{:032x}", 1), "from": "sample-dm", "words_by": "person",
                   "text": "Make the page faster."}),
        )
        .unwrap();
    }

    /// #20 and its follow-up #21, both read by an active range; #21 waits for #50.
    fn with_a_parent_read() -> (Org, i64) {
        let org = Org::new();
        let id = org.reads_a_parent();
        (org, id)
    }

    fn reads_a_parent(&self) -> i64 {
        self.put(50, NEEDS);
        self.put(20, NEEDS);
        self.put(21, "Follow-up of #20\nDepends on #50\n");
        let id = self.propose(json!({"takes": "label:bug"}));
        let read = self.read(id, 0);
        self.approve(id, read).unwrap();
        self.dispatched(id, 1);
        self.read_again(id);
        assert_eq!(self.why(id, 21), "waits_for #50");
        id
    }

    /// The same, but the range, which also lists `listed`, dispatched #20, and #20 is closed.
    fn with_a_dispatched_parent(listed: Value) -> (Org, i64) {
        let org = Org::new();
        org.put(50, NEEDS);
        org.put(20, "");
        org.put(21, "Follow-up of #20\nDepends on #50\n");
        let id =
            org.propose(json!({"issues": listed, "takes": "label:bug", "follow_ups": "inside"}));
        let read = org.read(id, 0);
        org.approve(id, read).unwrap();
        org.dispatched(id, 20);
        org.close(20);
        org.read_again(id);
        assert_eq!(org.why(id, 21), "waits_for #50");
        (org, id)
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

    /// Open Issue `n`, written by `ME` and never edited, its text ending in `lines`.
    fn put(&self, n: i64, lines: &str) {
        let mut v = self.state();
        let body = format!(
            "## Why\nIt is slow.\n\n## Definition of done\n- It is fast.\n\n## Goal clause\n\n- G1 Ship small\n\nModel: sonnet\n{lines}"
        );
        let at = "2026-11-01T00:00:00Z";
        v["issues"][n.to_string()] = json!({
            "number": n, "title": format!("Title {n}"), "body": body, "state": "OPEN",
            "labels": [{"name": "bug"}], "milestone": null, "comments": [],
            "createdAt": at, "updatedAt": at,
            "who": {"number": n, "author": user(ME), "lastEditedAt": null,
                    "userContentEdits": whole(vec![]), "timelineItems": whole(vec![]),
                    "comments": {"nodes": []}}});
        self.save(&v);
    }

    fn change(&self, n: i64, f: impl FnOnce(&mut Value)) {
        let mut v = self.state();
        f(&mut v["issues"][n.to_string()]);
        self.save(&v);
    }

    fn close(&self, n: i64) {
        self.change(n, |i| i["state"] = json!("CLOSED"));
    }

    // ---- the door and the belt ----

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(key), verb, args, None, key == self.secretary)
    }

    /// The text of #20 on GitHub.
    fn text(&self) -> String {
        let v = self.state();
        v["issues"]["20"]["body"].as_str().unwrap().to_string()
    }

    /// The secretary's edit that writes the line `Request:` into #20.
    fn name_the_request(&self) -> Result<Value, DoorError> {
        let text = self.text();
        let args = json!({"action": "edit", "repo": REPO, "number": 20,
                          "body_sha": sha256_hex(&text), "body": format!("{text}{REQUEST}")});
        self.door
            .handle(Some(&self.secretary), "issue", args, None, true)
    }

    /// The same edit; `meanwhile` runs after makibad sent it and before it reaches GitHub.
    fn name_the_request_slowly(&self, meanwhile: impl FnOnce()) -> Result<Value, DoorError> {
        std::fs::write(self.answers.join("hold_write"), "").unwrap();
        let text = self.text();
        let args = json!({"action": "edit", "repo": REPO, "number": 20,
                          "body_sha": sha256_hex(&text), "body": format!("{text}{REQUEST}")});
        let (door, key) = (&self.door, self.secretary.as_str());
        std::thread::scope(|s| {
            let edit = s.spawn(move || door.handle(Some(key), "issue", args, None, true));
            self.until("an edit on its way", || {
                self.answers.join("held_write").exists().then_some(())
            });
            meanwhile();
            std::fs::remove_file(self.answers.join("hold_write")).unwrap();
            edit.join().unwrap()
        })
    }

    fn refuse_writes(&self) {
        let mut v = self.state();
        v["refuse"] = json!(true);
        self.save(&v);
    }

    fn sql(&self, s: &str) {
        self.w.conn().execute_batch(s).unwrap();
    }

    /// From here on no record of an origin can be written, until `records_kept`.
    fn records_lost(&self) {
        self.sql(
            "CREATE TRIGGER lost BEFORE INSERT ON events
             WHEN NEW.kind = 'issue_origin_recorded'
             BEGIN SELECT RAISE(ABORT, 'lost'); END",
        );
    }

    fn records_kept(&self) {
        self.sql("DROP TRIGGER lost");
    }

    fn propose(&self, more: Value) -> i64 {
        let mut args = json!({"action": "propose", "project": "again", "issues": [],
                              "at_once": 4, "budget_tasks": 9, "brief_head": "The brief head."});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.call(&self.secretary, "range", args).unwrap()["id"]
            .as_i64()
            .unwrap()
    }

    fn approve(&self, id: i64, read: i64) -> Result<Value, DoorError> {
        self.call(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        )
    }

    fn pass(&self) {
        self.belt.borrow_mut().pass(&self.w).unwrap();
    }

    /// The belt's passes run until `done` answers.
    fn until<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = done() {
                return v;
            }
            assert!(start.elapsed() < WAIT, "watchdog: {what}");
            self.pass();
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

    fn newest(&self) -> i64 {
        self.w
            .conn()
            .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    /// Two complete reads more: the second began after everything changed before this call.
    fn read_again(&self, id: i64) {
        let first = self.read(id, self.newest());
        self.read(id, first);
    }

    /// Why range `id`'s newest read leaves Issue `n` out; empty when it is admitted.
    fn why(&self, id: i64, n: i64) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT CASE admitted WHEN 1 THEN '' ELSE left_out_why END
                 FROM range_candidates WHERE range_id = ?1 AND issue = ?2",
                [id, n],
                |r| r.get(0),
            )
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

    /// #50 closes, so #21 waits for nothing but its own origin; it is still not started.
    #[track_caller]
    fn still_waits(&self, id: i64, why: &str) {
        self.close(50);
        self.read_again(id);
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .expect("the fill");
        assert!(!self.is_run(id, 21), "#21 was dispatched");
        assert_eq!(self.why(id, 21), why);
    }

    /// What `makiba status --json` says of candidate `n` of range `id`.
    fn candidate(&self, id: i64, n: i64) -> Value {
        let status = makiba::status_local::read(&self.tmp.path().join("state.db")).unwrap();
        let of = |list: &Value, key: &str, n: i64| {
            let all = list.as_array().unwrap();
            all.iter().find(|e| e[key] == json!(n)).cloned().unwrap()
        };
        of(&of(&status["ranges"], "id", id)["candidates"], "issue", n)
    }

    /// Draft `id` was read, by `old`, before #2 was known to come from the request: its approval is
    /// refused, it is read again by itself, once, and the new read shows it.
    #[track_caller]
    fn shown_again(&self, id: i64, old: i64) -> i64 {
        match self.approve(id, old) {
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
                let why = "before makibad knew where #2 came from";
                assert!(e.message.contains(why), "{e:?}");
            }
            Ok(v) => panic!("approved on a read that does not show the origin of #2: {v}"),
        }
        let read = self.read(id, old);
        let entry = self.candidate(id, 2);
        assert_eq!(
            entry["from_requests"],
            json!([{"request": 1, "source": "sample-dm"}]),
            "{entry}"
        );
        assert_eq!(entry["left_out_why"], json!(waits_for_approval(2)));
        for _ in 0..20 {
            self.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            self.read(id, old),
            read,
            "the draft is read again and again"
        );
        read
    }
}

// ---- A. The text is not trusted any more --------------------------------------------------------

#[test]
fn a_parent_read_before_and_then_renamed_by_a_stranger_holds_its_follow_up() {
    let (org, id) = Org::with_a_parent_read();
    org.put(20, &format!("{NEEDS}{REQUEST}"));
    org.change(20, |i| {
        i["who"]["timelineItems"] = whole(vec![json!({"actor": user(OTHER)})]);
    });
    org.still_waits(id, NOT_READ);
    // Trusted again, its text says where the follow-up came from.
    org.change(20, |i| i["who"]["timelineItems"] = whole(vec![]));
    org.read_again(id);
    assert_eq!(org.why(id, 21), waits_for_approval(21));
}

#[test]
fn a_parent_whose_author_is_not_known_any_more_holds_its_follow_up_until_it_is() {
    let (org, id) = Org::with_a_parent_read();
    org.change(20, |i| i["who"]["author"] = Value::Null);
    org.still_waits(id, NOT_READ);
    // It names no request after all.
    org.change(20, |i| i["who"]["author"] = user(ME));
    org.dispatched(id, 21);
}

#[test]
fn a_closed_parent_read_only_for_the_brief_and_not_trusted_holds_its_follow_up() {
    let (org, id) = Org::with_a_parent_read();
    org.close(20);
    org.read_again(id);
    org.change(20, |i| i["who"]["author"] = Value::Null);
    org.still_waits(id, NOT_READ);
}

#[test]
fn a_closed_parent_the_range_dispatched_holds_its_follow_up_when_only_its_author_is_read() {
    let (org, id) = Org::with_a_dispatched_parent(json!([]));
    org.change(20, |i| {
        i["who"]["author"] = Value::Null;
        i["no_view"] = json!(true);
    });
    org.still_waits(id, NOT_READ);
}

#[test]
fn a_text_that_cannot_be_read_does_not_hide_that_its_author_is_not_known() {
    // Listed too, so the read also asks for the text of #20 by itself, and gets none.
    let (org, id) = Org::with_a_dispatched_parent(json!([20]));
    org.change(20, |i| {
        i["who"]["author"] = Value::Null;
        i["no_view"] = json!(true);
    });
    org.still_waits(id, NOT_READ);
}

#[test]
fn a_trusted_answer_does_not_hide_a_doubt_later_in_the_same_read() {
    // Each read asks for #20 at least twice: for the brief of #21, and as a parent.
    let (org, id) = Org::with_a_dispatched_parent(json!([]));
    org.change(20, |i| i["every_other"] = json!(true));
    org.still_waits(id, NOT_READ);
}

#[test]
fn a_failed_question_who_wrote_a_closed_parent_holds_its_follow_up() {
    let (org, id) = Org::with_a_parent_read();
    org.close(20);
    org.read_again(id);
    org.change(20, |i| i["no_answer"] = json!(true));
    org.still_waits(id, NOT_READ);
    // GitHub answers again, and nothing was wrong.
    org.change(20, |i| i["no_answer"] = json!(false));
    org.dispatched(id, 21);
}

// ---- B. The origins an edit adds ----------------------------------------------------------------

#[test]
fn an_edit_whose_origins_cannot_be_recorded_is_not_sent() {
    let (org, _) = Org::with_a_parent_read();
    let before = org.text();
    org.records_lost();
    let e = org.name_the_request().unwrap_err();
    org.records_kept();
    assert!(e.message.contains("nothing was sent"), "{e:?}");
    assert_eq!(org.text(), before);
}

#[test]
fn a_read_while_the_edit_is_on_its_way_and_a_record_lost_after_it_let_nothing_through() {
    let (org, id) = Org::with_a_parent_read();
    org.name_the_request_slowly(|| {
        org.read_again(id);
        org.records_lost();
    })
    .unwrap();
    org.records_kept();
    org.close(20);
    org.still_waits(id, &waits_for_approval(21));
}

#[test]
fn a_read_that_began_before_the_edit_does_not_settle_a_parent_never_read_before() {
    let org = Org::new();
    org.put(50, NEEDS);
    org.put(20, NEEDS);
    org.change(20, |i| i["who"]["author"] = Value::Null);
    org.put(21, "Follow-up of #20\nDepends on #50\n");
    let id = org.propose(json!({"takes": "label:bug"}));
    let read = org.read(id, 0);
    org.approve(id, read).unwrap();
    org.dispatched(id, 1);
    // A read has the old text of #20, and waits for who wrote it.
    std::fs::write(org.answers.join("hold"), "").unwrap();
    org.until("a read under way", || {
        org.answers.join("held").exists().then_some(())
    });
    org.change(20, |i| i["who"]["author"] = user(ME));
    org.name_the_request().unwrap();
    org.close(20);
    std::fs::remove_file(org.answers.join("hold")).unwrap();
    org.still_waits(id, &waits_for_approval(21));
}

#[test]
fn a_read_that_began_before_the_first_request_does_not_answer_for_an_edit_after_it() {
    let org = Org::without_a_request();
    let id = org.reads_a_parent();
    std::fs::write(org.answers.join("hold"), "").unwrap();
    org.until("a read under way", || {
        org.answers.join("held").exists().then_some(())
    });
    org.request();
    org.name_the_request().unwrap();
    org.close(20);
    std::fs::remove_file(org.answers.join("hold")).unwrap();
    org.still_waits(id, &waits_for_approval(21));
}

#[test]
fn an_edit_github_refused_holds_nothing_after_it() {
    let (org, id) = Org::with_a_parent_read();
    org.refuse_writes();
    let e = org
        .name_the_request_slowly(|| {
            org.read_again(id);
            assert_eq!(org.why(id, 21), waits_for_approval(21));
        })
        .unwrap_err();
    assert!(e.message.contains("nothing was written"), "{e:?}");
    org.close(50);
    org.dispatched(id, 21);
}

#[test]
fn a_refused_edit_takes_back_nothing_a_read_saw_meanwhile() {
    let (org, id) = Org::with_a_parent_read();
    org.refuse_writes();
    org.name_the_request_slowly(|| {
        let text = format!("{}{REQUEST}", org.text());
        org.change(20, |i| i["body"] = json!(text));
        org.read_again(id);
    })
    .unwrap_err();
    org.close(20);
    org.still_waits(id, &waits_for_approval(21));
}

#[test]
fn a_refused_edit_whose_withdrawal_is_lost_leaves_the_issue_held() {
    let (org, id) = Org::with_a_parent_read();
    org.refuse_writes();
    org.name_the_request_slowly(|| org.records_lost())
        .unwrap_err();
    org.records_kept();
    org.still_waits(id, &waits_for_approval(21));
}

// ---- C. A draft that lists nothing --------------------------------------------------------------

#[test]
fn a_draft_by_a_condition_is_shown_again_when_an_origin_was_found_since() {
    let org = Org::new();
    org.put(2, "");
    let id = org.propose(json!({"takes": "label:bug"}));
    let read = org.read(id, 0);
    let named = json!({"id": 1, "issues": [format!("{REPO}#2")]});
    org.call(&org.secretary, "request_end", named).unwrap();
    let read = org.shown_again(id, read);
    // The same for a read of a makibad that did not look for origins yet.
    let payload = json!({"range_id": id, "complete": true, "through": org.newest(),
                         "authors": true, "activation": null, "repo": REPO});
    let old = org
        .w
        .append_event(&NewEvent {
            kind: "range_read",
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap();
    let moved = "UPDATE range_candidates SET read_id = ?1 WHERE range_id = ?2 AND read_id = ?3";
    let n = org.w.conn().execute(moved, params![old, id, read]).unwrap();
    assert_eq!(n, 2);
    let e = org.approve(id, old).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
    let read = org.read(id, old);
    org.approve(id, read).unwrap();
    org.dispatched(id, 1);
    org.read_again(id);
    assert!(!org.is_run(id, 2), "#2 was dispatched");
}
