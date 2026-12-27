//! Issue 2908: how a direct start (`dispatch`) reads the Issues above its own when GitHub answers in
//! part, or the ledger changes meanwhile. The cases beside `direct_start_word_2908`, which holds
//! what the start decides.
//!
//! The door runs in this process on the stand-in base. `gh` is a stand-in script that keeps the
//! Issues of one repository in a file, so no test reaches the network, opens a port or a socket.
//! The cases run one at a time: they share that file.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::pending::PendingContext;
use makiba::spec::{DoorError, ErrorKind, Role};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a file.
const WAIT: Duration = Duration::from_secs(90);
/// The account of `gh`, and a stranger's.
const ME: i64 = 1;
const OTHER: i64 = 2;
const REQUEST: &str = "Request: (makiba-request-1)\n";
const FROM_REQUEST: &str = "from request 1";
const UNKNOWN: &str = "follows from work makibad could not read";
const CHANGED: &str = "where it came from changed meanwhile";

/// The Issues are `issues` of `state.json`, each by its number: what `gh issue view` answers, and
/// `who` wrote it as GraphQL answers. One with `fail` is not given, one with `hang` never answers,
/// and of one with `nowho` GitHub does not say who wrote it. For one with `raw` that is the whole
/// answer to `gh issue view`. The history of an edited comment is never given. With a file
/// `one-account` the account is told once and then no more. A file `hold-<kind>-<n>` holds the first such call about Issue n: it becomes
/// `held-<kind>-<n>`, and the call goes on once that is gone.
const STAND_IN: &str = r##"#!/usr/bin/env python3
import json, os, re, sys, time

a = sys.argv[1:]
root = os.environ["FAKE_GH_DIR"]
issues = json.load(open(os.path.join(root, "state.json")))["issues"]

def fail(why):
    sys.stderr.write("gh: %s\n" % why)
    sys.exit(1)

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

if a[:2] == ["issue", "view"]:
    i = issues.get(a[2])
    if i is None or i.get("fail"):
        fail("no answer")
    hold("view", a[2])
    if i.get("hang"):
        time.sleep(120)
    print(json.dumps(i.get("raw", i)))
    sys.exit(0)
if a == ["api", "--hostname", "github.com", "user"]:
    once, told = (os.path.join(root, f) for f in ("one-account", "account-told"))
    if os.path.exists(told):
        fail("no answer")
    if os.path.exists(once):
        os.rename(once, told)
    print(json.dumps({"id": 1, "type": "User"}))
    sys.exit(0)
if a[:2] == ["api", "graphql"]:
    if any(x.startswith("ids[]=") for x in a):
        fail("the history of a comment does not come")
    asked = {}
    for x in a:
        m = re.fullmatch(r"n(\d+)=(\d+)", x)
        if m:
            asked["i" + m[1]] = m[2]
    out = {k: None if issues[n].get("nowho") else issues[n]["who"] for k, n in asked.items()}
    for n in asked.values():
        hold("who", n)
    print(json.dumps({"data": {"repository": out}}))
    sys.exit(0)
sys.exit("unexpected call: %r" % a)
"##;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The folder the tests share: the stand-in, its file and the clones.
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
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn user(id: i64) -> Value {
    json!({"__typename": "User", "databaseId": id})
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    _one: MutexGuard<'static, ()>,
}

impl Org {
    /// An organization that holds request 1, with one project of the repository `o/<slug>`, whose
    /// address makibad has recorded.
    fn new(slug: &str) -> Org {
        Org::with(slug, Some(&format!("https://github.com/o/{slug}")))
    }

    fn with(slug: &str, url: Option<&str>) -> Org {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let root = init();
        std::fs::remove_dir_all(root.join("answers")).unwrap();
        std::fs::create_dir_all(root.join("answers")).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, url).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let org = Org {
            _one: one,
            slug: slug.into(),
            w: StateWriter::open(&db).unwrap(),
            door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
            person,
            secretary,
            root,
            _tmp: tmp,
        };
        org.save(&json!({"issues": {}}));
        org.ok(
            &org.person,
            "request",
            json!({"key": format!("{:032x}", 1), "from": "sample-dm", "words_by": "person",
                   "text": "Make the page faster."}),
        );
        org
    }

    // ---- GitHub ----

    fn save(&self, v: &Value) {
        let new = self.root.join("answers/state.json.test");
        std::fs::write(&new, v.to_string()).unwrap();
        std::fs::rename(new, self.root.join("answers/state.json")).unwrap();
    }

    /// Change what GitHub has of Issue `n`.
    fn change(&self, n: i64, f: impl FnOnce(&mut Value)) {
        let text = std::fs::read_to_string(self.root.join("answers/state.json")).unwrap();
        let mut v: Value = serde_json::from_str(&text).unwrap();
        f(&mut v["issues"][n.to_string()]);
        self.save(&v);
    }

    /// Issue `n` with the body `body`, written by `ME` and never edited.
    fn put(&self, n: i64, body: &str) {
        let whole = json!({"totalCount": 0, "pageInfo": {"hasNextPage": false}, "nodes": []});
        self.change(n, |i| {
            *i = json!({
                "title": format!("Title {n}"), "body": body, "comments": [],
                "who": {"number": n, "author": user(ME), "lastEditedAt": null,
                        "userContentEdits": whole, "timelineItems": whole,
                        "comments": {"nodes": []}}});
        });
    }

    fn set(&self, n: i64, what: &str, on: bool) {
        self.change(n, |i| i[what] = json!(on));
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

    fn authors(&self, ids: &str) {
        self.ok(
            &self.person,
            "config",
            json!({"action": "set", "key": "issue_authors", "project": self.slug, "value": ids}),
        );
    }

    fn start_by(&self, key: &str, task: &str, n: i64) -> Result<Value, DoorError> {
        self.call(
            key,
            "dispatch",
            json!({"kind": "code", "task_id": task, "title": "fix", "project": self.slug,
                   "brief": "The brief.", "issue": n}),
        )
    }

    #[track_caller]
    fn goes(&self, task: &str, n: i64) {
        if let Err(e) = self.start_by(&self.secretary, task, n) {
            panic!("#{n} did not start: {e:?}");
        }
        assert!(self.is_run(task), "no run {task}");
    }

    /// The secretary's start of Issue `n` is refused in the words `words`, which name a new entry;
    /// its id and the origins it shows as not read.
    #[track_caller]
    fn held(&self, task: &str, n: i64, words: &str) -> (i64, Vec<String>) {
        let before = self.entries().len();
        refused(self.start_by(&self.secretary, task, n), words);
        assert!(!self.is_run(task), "a run {task}");
        let entries = self.entries();
        assert_eq!(entries.len(), before + 1, "{entries:?}");
        let (id, status, start) = entries.last().unwrap();
        assert_eq!(status, "escalated");
        let unread = start["unread"].as_array().unwrap();
        let unread = unread.iter().map(|u| u.as_str().unwrap().to_string());
        (*id, unread.collect())
    }

    /// The start `r` of `task` was refused in the words `words`, which name no entry.
    #[track_caller]
    fn not_asked(&self, task: &str, r: Result<Value, DoorError>, words: &str) {
        refused(r, words);
        assert!(!self.is_run(task), "a run {task}");
    }

    fn says_yes(&self, id: i64) {
        self.ok(&self.person, "answer", json!({"id": id, "answer": "yes"}));
    }

    /// The secretary's start of Issue `n`, whose call `what` (`<kind>-<n>`) waits while `meanwhile`
    /// runs.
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
            let args = json!({"kind": "code", "task_id": task, "title": "fix",
                              "project": self.slug, "brief": "The brief.", "issue": n});
            let asked = s.spawn(move || door.handle(Some(&key), "dispatch", args, None, true));
            let start = Instant::now();
            while !held.exists() && !asked.is_finished() {
                assert!(start.elapsed() < WAIT, "watchdog: {what} was never asked");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(held.exists(), "{what} was never asked");
            meanwhile();
            std::fs::remove_file(&held).unwrap();
            asked.join().unwrap()
        })
    }

    // ---- the ledger ----

    /// What another read records of Issue `n`.
    fn recorded(&self, n: i64, follows: &[&str], what: &str) {
        let mut payload = json!({"repo": format!("o/{}", self.slug), "number": n, "requests": [],
                                 "follows": follows});
        payload[what] = json!(true);
        self.w
            .append_event(&NewEvent {
                kind: "issue_origin_recorded",
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    /// The entries about direct starts: id, status and what each asks about.
    fn entries(&self) -> Vec<(i64, String, Value)> {
        self.w
            .conn()
            .prepare(
                "SELECT id, status, json_extract(context_json, '$.request_start') FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'request_start' ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| {
                let start: String = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&start).unwrap()))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The version of entry `id` the person was shown, and what later starts added to it.
    fn shown(&self, id: i64) -> (String, Value) {
        let (question, context): (String, String) = self
            .w
            .conn()
            .query_row(
                "SELECT question, context_json FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let context = PendingContext::parse(&context).unwrap();
        let later = context.value()["found_later"].clone();
        (context.version(&question), later)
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
}

#[track_caller]
fn refused(r: Result<Value, DoorError>, words: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
            assert!(e.message.contains(words), "{words:?}: {e:?}");
        }
        Ok(v) => panic!("not refused ({words}): {v}"),
    }
}

// ---- An answer that comes in part ---------------------------------------------------------------

/// GitHub says who wrote the Issue above, and then fails on the history of one of its comments. The
/// request its text names is new to the person, who had said yes while it was not read. Issue 2 has
/// it read for its brief, Issue 3 above that.
#[test]
fn a_request_seen_before_a_later_answer_fails_is_asked_about() {
    let org = Org::new("part");
    org.put(1, REQUEST);
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #2\n");
    org.set(1, "nowho", true);
    let not_read = vec!["o/part#1".to_string()];
    for (task, n) in [("two", 2), ("three", 3)] {
        let (id, unread) = org.held(task, n, UNKNOWN);
        assert_eq!(unread, not_read);
        org.says_yes(id);
    }
    org.set(1, "nowho", false);
    org.change(1, |i| {
        i["who"]["comments"]["nodes"] =
            json!([{"id": "C1", "author": user(ME), "lastEditedAt": "2026-11-02T00:00:00Z"}]);
    });
    for (task, n) in [("two", 2), ("three", 3)] {
        let (_, unread) = org.held(task, n, FROM_REQUEST);
        assert!(unread.is_empty(), "{unread:?}");
    }
}

// ---- An answer without the text -----------------------------------------------------------------

#[test]
fn a_text_github_leaves_out_is_not_an_empty_one() {
    let org = Org::new("text");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.goes("control", 2);
    org.goes("empty", 1);
    org.change(1, |i| i["body"] = Value::Null);
    let (_, unread) = org.held("null", 2, UNKNOWN);
    assert_eq!(unread, ["o/text#1"]);
    let own = "could not read its text now";
    org.not_asked("own-null", org.start_by(&org.secretary, "own-null", 1), own);
    org.change(1, |i| {
        i.as_object_mut().unwrap().remove("body");
    });
    refused(org.start_by(&org.secretary, "none", 2), UNKNOWN);
    org.not_asked("own-none", org.start_by(&org.secretary, "own-none", 1), own);
    assert_eq!(org.entries().len(), 1, "an entry about an unread text");
}

/// JSON of another kind than an Issue's is an answer that did not come.
#[test]
fn json_that_is_no_object_is_no_issue() {
    let org = Org::new("raw");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.set(1, "nowho", true);
    let (id, _) = org.held("two", 2, UNKNOWN);
    org.set(1, "nowho", false);
    for raw in [json!([1]), json!(7), json!("text"), Value::Null] {
        org.change(1, |i| i["raw"] = raw.clone());
        refused(org.start_by(&org.secretary, "two", 2), UNKNOWN);
        let own = "could not read its text now";
        org.not_asked("own", org.start_by(&org.secretary, "own", 1), own);
    }
    let entries = org.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!((entries[0].0, entries[0].1.as_str()), (id, "escalated"));
}

/// The project has no list of authors and makibad no account on record: the account that this
/// dispatch asked for is the one a stranger's text is judged by too.
#[test]
fn the_account_of_a_first_dispatch_is_asked_for_once() {
    let org = Org::new("account");
    org.put(1, REQUEST);
    org.change(1, |i| i["who"]["author"] = user(OTHER));
    org.put(2, "Follow-up of #1\n");
    std::fs::write(org.root.join("answers/one-account"), "").unwrap();
    org.goes("two", 2);
    assert!(org.root.join("answers/account-told").exists());
}

// ---- What an entry already there takes in -------------------------------------------------------

/// Issue 3 names the request and follows Issue 2, which could not be read when the question was
/// written.
fn asked_with_issue_2_unread(org: &Org) -> i64 {
    org.authors("1,2");
    org.put(2, REQUEST);
    org.change(2, |i| i["who"]["author"] = user(OTHER));
    org.set(2, "nowho", true);
    org.put(3, &format!("{REQUEST}Follow-up of #2\n"));
    let (id, unread) = org.held("three", 3, FROM_REQUEST);
    assert_eq!(unread, [format!("o/{}#2", org.slug)]);
    org.set(2, "nowho", false);
    id
}

/// A later start reads Issue 2, and the entry decides it, as it waits or by its answer. What was
/// found stays known when the project no longer takes the text of Issue 2, whatever became of the
/// entry.
#[test]
fn an_entry_that_decides_a_later_start_keeps_what_that_start_found() {
    for (slug, answer) in [
        ("waits", None),
        ("withdrawn", None),
        ("yes", Some("yes")),
        ("no", Some("no")),
    ] {
        let org = Org::new(slug);
        let id = asked_with_issue_2_unread(&org);
        if let Some(answer) = answer {
            org.ok(&org.person, "answer", json!({"id": id, "answer": answer}));
        }
        let (version, later) = org.shown(id);
        assert_eq!(later, Value::Null);
        for task in ["three", "again"] {
            match answer {
                None => refused(org.start_by(&org.secretary, task, 3), &id.to_string()),
                Some("no") => refused(org.start_by(&org.secretary, task, 3), "said no"),
                Some(_) => org.goes(task, 3),
            }
            // Only once: the second start finds nothing new.
            let found = json!([{"issue": format!("o/{slug}#2"), "requests": [1], "follows": []}]);
            assert_eq!(org.shown(id), (version.clone(), found), "{slug}");
        }
        assert_eq!(org.entries().len(), 1);
        if slug == "withdrawn" {
            let withdraw = json!({"action": "withdraw", "id": id});
            org.ok(&org.secretary, "pending", withdraw);
            assert_eq!(org.entries()[0].1, "withdrawn");
        }
        org.authors("1");
        org.put(4, "Follow-up of #2\n");
        let (_, unread) = org.held("four", 4, FROM_REQUEST);
        assert!(unread.is_empty(), "{unread:?}");
    }
}

/// The person answers the question as it was on their screen before a later start added to it. The
/// yes covers what the question showed, and not a request it did not show.
#[test]
fn a_question_on_the_screen_takes_its_answer_after_a_later_find() {
    let org = Org::new("screen");
    let id = asked_with_issue_2_unread(&org);
    let (shown, _) = org.shown(id);
    refused(org.start_by(&org.secretary, "three", 3), FROM_REQUEST);
    assert!(org.shown(id).1.is_array(), "nothing was added");
    let yes = json!({"id": id, "answer": "yes", "shown": shown});
    org.ok(&org.person, "answer", yes);
    org.goes("three", 3);
    org.ok(
        &org.person,
        "request",
        json!({"key": format!("{:032x}", 2), "from": "sample-dm", "words_by": "person",
               "text": "Make it blue."}),
    );
    org.put(2, "Request: (makiba-request-2)\n");
    let (new, _) = org.held("again", 3, "request 2");
    assert_ne!(new, id);
}

#[test]
fn what_an_entry_took_in_meanwhile_refuses_the_older_read() {
    let org = Org::new("adds");
    asked_with_issue_2_unread(&org);
    org.put(5, "");
    org.put(6, "Follow-up of #5\n");
    let r = org.while_asked("older", 6, "who-5", || {
        refused(org.start_by(&org.secretary, "three", 3), FROM_REQUEST);
    });
    org.not_asked("older", r, CHANGED);
    assert_eq!(org.entries().len(), 1);
    org.goes("older", 6);
}

// ---- What changes meanwhile about an Issue that did not come whole ------------------------------

#[test]
fn a_record_about_an_issue_asked_for_in_vain_refuses_the_older_read() {
    let org = Org::new("vain");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.set(1, "nowho", true);
    let (id, unread) = org.held("one", 2, UNKNOWN);
    assert_eq!(unread, ["o/vain#1"]);
    org.says_yes(id);
    let r = org.while_asked("one", 2, "who-1", || org.recorded(1, &[], "reread"));
    org.not_asked("one", r, CHANGED);
    assert_eq!(org.entries().len(), 1);
    org.goes("one", 2);
}

/// Issue 1 is above Issue 2 by the ledger alone, and Issue 2 takes all the time there is. What is
/// recorded of Issue 1 meanwhile is no reason to try again: it is an origin not read.
#[test]
fn a_record_about_an_issue_not_asked_for_in_time_does_not() {
    let org = Org::new("time");
    org.put(1, "");
    org.put(2, "");
    org.put(3, "Follow-up of #2\n");
    org.recorded(2, &["o/time#1"], "whole");
    org.set(2, "hang", true);
    let r = org.while_asked("one", 3, "view-2", || org.recorded(1, &[], "whole"));
    refused(r, UNKNOWN);
    let entries = org.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].2["unread"], json!(["o/time#1", "o/time#2"]));
}

// ---- The person's own start ---------------------------------------------------------------------

/// The project's repository is known from its clone alone, and GitHub does not give the Issue.
#[test]
fn the_persons_start_withdraws_the_question_of_a_project_known_by_its_clone() {
    let org = Org::with("clone", None);
    let git = org.root.join("repos/clone/.git");
    for d in ["objects", "refs"] {
        std::fs::create_dir_all(git.join(d)).unwrap();
    }
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git.join("config"),
        "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = https://github.com/o/clone.git\n",
    )
    .unwrap();
    org.put(1, REQUEST);
    let (id, _) = org.held("one", 1, FROM_REQUEST);
    org.set(1, "fail", true);
    org.start_by(&org.person, "own", 1).unwrap();
    assert!(org.is_run("own"));
    let entries = org.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!((entries[0].0, entries[0].1.as_str()), (id, "withdrawn"));
}

// ---- What entries of other Issues do ------------------------------------------------------------

/// The one entry that keeps the request is withdrawn, and the project no longer takes the text.
#[test]
fn a_withdrawn_entry_alone_keeps_what_was_found() {
    let org = Org::new("kept");
    org.authors("1,2");
    org.put(1, REQUEST);
    org.change(1, |i| i["who"]["author"] = user(OTHER));
    org.put(2, "Follow-up of #1\n");
    org.put(3, "Follow-up of #1\n");
    let (id, _) = org.held("two", 2, FROM_REQUEST);
    org.ok(
        &org.secretary,
        "pending",
        json!({"action": "withdraw", "id": id}),
    );
    assert_eq!(org.entries()[0].1, "withdrawn");
    org.authors("1");
    org.held("three", 3, FROM_REQUEST);
}

#[test]
fn a_newer_question_about_another_issue_refuses_the_older_read() {
    let org = Org::new("other");
    org.put(1, "");
    org.put(2, "Follow-up of #1\n");
    org.put(3, REQUEST);
    let r = org.while_asked("older", 2, "who-1", || {
        org.held("newer", 3, FROM_REQUEST);
    });
    org.not_asked("older", r, CHANGED);
    assert_eq!(org.entries().len(), 1);
    org.goes("older", 2);
}
