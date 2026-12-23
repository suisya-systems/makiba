//! Issue 2723: the secretary reads and writes the Issues of a registered project through `makibad`
//! (the verb `issue`), since on a Mac gh cannot check GitHub's certificate in an agent's sandbox.
//!
//! - Each action makes one typed call for a registered project's Issues, and is recorded.
//! - The texts keep the rules the hook `merge-gate` asks of a gh line (S-13, S-26, S-28).
//! - A list is whole or fails: it never leaves out an Issue without saying so.
//! - A write is sent once; an outcome that is not known is said to be so.
//!
//! The door is called in this process on the stand-in base; `makibad` is not started. `gh` is a
//! stand-in (`MAKIBA_GH`) that keeps the Issues of each repository in a file, answers in GitHub's
//! form, writes down each call with the JSON it was sent, and refuses any other form of call, so
//! no test reaches the network. `on.json` makes something happen at a call: an Issue is closed
//! after a page, a call fails.

// source-scan: no, it reads three named skills; the folder it lists is a state folder of its own

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::StateWriter;
use makiba::hooks::private_strings::{self, Kind, Known};
use makiba::spec::{AGENT_OPERATOR, DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

const STAND_IN: &str = r##"#!/usr/bin/env python3
import fcntl, json, os, sys
from urllib.parse import parse_qs, urlsplit

def out(status, text):
    sys.stderr.write("gh: %s (HTTP %d)\n" % (text, status))
    sys.exit(1)

args = sys.argv[1:]
if args[:3] != ["api", "--hostname", "github.com"]:
    sys.exit("unexpected call: %r" % args)
rest, method, sent = args[3:], "GET", None
if rest[0] == "--method":
    method, path = rest[1], rest[2]
    if len(rest) != 5 or rest[3] != "--input":
        sys.exit("unexpected call: %r" % args)
    if os.stat(rest[4]).st_mode & 0o077:
        sys.exit("others can read the request")
    sent = json.load(open(rest[4]))
elif len(rest) == 1:
    path = rest[0]
else:
    sys.exit("unexpected call: %r" % args)
url = urlsplit(path)
q = {k: v[0] for k, v in parse_qs(url.query).items()}
parts = url.path.split("/")
repo = "/".join(parts[1:3])
root = os.path.join(os.environ["FAKE_GH_DIR"], "_".join(parts[1:3]))
if parts[0] != "repos" or parts[3] != "issues" or not os.path.isdir(root):
    out(404, "Not Found")
lock = open(os.path.join(root, "lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX)
name = lambda f: os.path.join(root, f)
load = lambda f: json.load(open(name(f))) if os.path.exists(name(f)) else []
def save(f, v):
    with open(name(f), "w") as h:
        json.dump(v, h)

with open(name("calls"), "a") as h:
    h.write(json.dumps({"method": method, "path": path, "sent": sent}) + "\n")
issues, comments, on = load("issues.json"), load("comments.json"), load("on.json")

# What is to happen at this call: the first entry whose words are all in it.
act = None
for e in on:
    if e["method"] == method and all(w in path for w in e["path"]) and e.get("times", 1) > 0:
        act = e
        e["times"] = e.get("times", 1) - 1
        save("on.json", on)
        break
if act and "fail" in act:
    if act.get("written"):
        for i in issues:
            if parts[4:5] == [str(i["number"])]:
                i.update({k: v for k, v in sent.items() if k in ("title", "body", "state")})
        save("issues.json", issues)
    sys.stderr.write(act["fail"] + "\n")
    sys.exit(1)
if act and "answer" in act:
    print(json.dumps(act["answer"]))
    sys.exit(0)

def shown(i):
    kind = "pull" if i.get("pull_request") else "issues"
    return dict({"title": "Issue %d" % i["number"], "body": None, "labels": [], "closed_at": None,
                 "state": "open", "state_reason": None, "user": {"login": "someone"},
                 "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
                 "comments": sum(1 for c in comments if c["on"] == i["number"]),
                 "html_url": "https://github.com/%s/%s/%d" % (repo, kind, i["number"])}, **i)

def page(rows):
    n, p = int(q["per_page"]), int(q["page"])
    return rows[(p - 1) * n:p * n]

def one():
    for i in issues:
        if i["number"] == int(parts[4]):
            return i
    out(404, "Not Found")

if method == "GET" and len(parts) == 4:
    if q["sort"] != "created" or q["direction"] != "asc":
        sys.exit("unexpected order")
    rows = [shown(i) for i in sorted(issues, key=lambda i: i["number"])]
    rows = [r for r in rows if q["state"] in ("all", r["state"])]
    rows = page([r for r in rows if r["updated_at"] >= q.get("since", "")])
    answer = rows
elif method == "GET" and len(parts) == 5:
    answer = shown(one())
elif method == "GET" and parts[5:] == ["comments"]:
    one()
    answer = page([c for c in comments if c["on"] == int(parts[4])])
elif method == "POST" and len(parts) == 4:
    new = {"number": max([i["number"] for i in issues] + [0]) + 1, "title": sent["title"],
           "body": sent["body"], "labels": [{"name": l} for l in sent["labels"]]}
    issues.append(new)
    save("issues.json", issues)
    answer = shown(new)
elif method == "POST" and parts[5:] == ["comments"]:
    one()
    new = {"on": int(parts[4]), "id": 9000 + len(comments), "body": sent["body"],
           "user": {"login": "someone"}, "created_at": "2026-01-02T00:00:00Z"}
    comments.append(new)
    save("comments.json", comments)
    answer = dict(new, html_url="https://github.com/%s/issues/%s#issuecomment-%d"
                  % (repo, parts[4], new["id"]))
elif method == "PATCH" and len(parts) == 5:
    i = one()
    if "labels" in sent:
        sent = dict(sent, labels=[{"name": l} for l in sent["labels"]])
    i.update(sent)
    if sent.get("state") == "closed":
        i["closed_at"] = "2026-02-01T00:00:00Z"
    save("issues.json", issues)
    answer = shown(i)
else:
    sys.exit("unexpected call: %r" % args)
print(json.dumps(answer))
if act and "close" in act:
    left = [i for i in issues if i.get("state", "open") == "open"]
    for i in left[:act["close"]]:
        i.update(state="closed", closed_at="2026-02-01T00:00:00Z")
    save("issues.json", issues)
if act and "body" in act:
    one()["body"] = act["body"]
    save("issues.json", issues)
"##;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder of the stand-in's repositories, one per test.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(root.join("answers")).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
        }
    });
    let home = std::fs::canonicalize(HOME.get().unwrap().path()).unwrap();
    home.join("answers")
}

const SECRET: &str = "quiet-otter-host-77";

/// One organization with one project (GitHub `o/<slug>`), its door and its keys.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    gh: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    others: Vec<String>,
    repo: String,
}

type Answer = Result<Value, DoorError>;

impl Org {
    fn new(slug: &str) -> Org {
        let gh = init().join(format!("o_{slug}"));
        std::fs::create_dir_all(&gh).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let known = Known {
            kind: Kind::Host,
            value: SECRET.into(),
        };
        private_strings::write(&dir.join("git-hooks"), &[known]).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let key = |role, agent: &str| issue_key(&w, role, agent, None, None).unwrap();
        let secretary = key(Role::Secretary, "secretary");
        let person = key(Role::Person, "person");
        let others = vec![
            key(Role::Worker, "w-t1"),
            key(Role::Curator, "curator"),
            key(Role::Person, AGENT_OPERATOR),
        ];
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            gh,
            door,
            secretary,
            person,
            others,
            repo: format!("o/{slug}"),
        }
    }

    /// The call of `action` with the fields of `more`, as the secretary.
    fn ask(&self, action: &str, more: Value) -> Answer {
        self.ask_as(&self.secretary, action, more, None)
    }

    fn ask_as(&self, key: &str, action: &str, more: Value, idem: Option<&str>) -> Answer {
        let mut args = json!({"action": action, "repo": self.repo});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.door.handle(Some(key), "issue", args, idem, true)
    }

    fn ok(&self, action: &str, more: Value) -> Value {
        self.ask(action, more.clone())
            .unwrap_or_else(|e| panic!("{action} {more} refused: {e:?}"))
    }

    /// The refusal of a call, which is of `kind` and sent no write.
    fn refused(&self, kind: ErrorKind, action: &str, more: Value) -> DoorError {
        let writes = self.writes().len();
        let e = match self.ask(action, more.clone()) {
            Err(e) => e,
            Ok(v) => panic!("{action} {more} was not refused: {v}"),
        };
        assert_eq!(e.kind, kind, "{action} {more}: {e:?}");
        assert_eq!(self.writes().len(), writes, "{action} {more} wrote");
        e
    }

    fn put(&self, file: &str, v: &Value) {
        std::fs::write(self.gh.join(file), v.to_string()).unwrap();
    }

    fn issues(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.gh.join("issues.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn issue(&self, n: i64) -> Value {
        let all = self.issues();
        all.into_iter().find(|i| i["number"] == json!(n)).unwrap()
    }

    fn calls(&self) -> Vec<Value> {
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// Each write sent to GitHub: method, path and JSON.
    fn writes(&self) -> Vec<Value> {
        let all = self.calls().into_iter();
        all.filter(|c| c["method"] != json!("GET")).collect()
    }

    /// The recorded `issue` commands, oldest first: status, arguments and answer.
    fn commands(&self) -> Vec<(String, String, String)> {
        let c = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut s = c
            .prepare(
                "SELECT status, args_json, COALESCE(result_json, '') FROM commands
                 WHERE verb = 'issue' ORDER BY id",
            )
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The closed list to its end, by the skill's steps: each part's rows.
    fn all_closed(&self, more: Value) -> Vec<Vec<i64>> {
        let mut parts = Vec::new();
        let mut args = more;
        args["state"] = json!("closed");
        loop {
            let v = self.ok("list", args.clone());
            parts.push(numbers(&v));
            if v["complete"] == json!(true) {
                assert!(v["next"].is_null(), "{v}");
                return parts;
            }
            args["from"] = v["next"].clone();
            assert!(args["from"].is_string(), "no way on: {v}");
            assert!(parts.len() < 20, "the list never ends");
        }
    }
}

fn numbers(v: &Value) -> Vec<i64> {
    let rows = v["from_github"].as_array().unwrap();
    rows.iter().map(|r| r["number"].as_i64().unwrap()).collect()
}

/// A build Issue's body in the skill's form, `last` its dependency line.
fn body(last: &str) -> String {
    format!(
        "## Why\nIt is slow.\n\n## Definition of done\n- It is fast.\n\n## Goal clause\n\
         - G1 A change lands by itself\n\nModel: sonnet\n{last}"
    )
}

fn closed(n: i64, body: &str) -> Value {
    json!({"number": n, "state": "closed", "state_reason": "completed", "body": body,
           "closed_at": "2026-03-01T00:00:00Z", "updated_at": "2026-03-01T00:00:00Z"})
}

fn read_skill(name: &str) -> String {
    let p = format!("{}/skills/{name}/SKILL.md", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(p).unwrap();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn each_action_makes_its_one_call_and_is_recorded_done() {
    let org = Org::new("p1");
    org.put(
        "issues.json",
        &json!([{"number": 1, "title": "Old", "body": body(""), "labels": [{"name": "bug"}]}]),
    );
    let text = body("Depends on #1");
    let made = org.ok(
        "create",
        json!({"title": "New", "body": text, "labels": ["backlog"]}),
    );
    assert_eq!(made["number"], json!(2), "{made}");
    assert_eq!(made["url"], json!("https://github.com/o/p1/issues/2"));
    let commented = org.ok("comment", json!({"number": 1, "body": "Seen again."}));
    assert_eq!(commented["comment_id"], json!(9000), "{commented}");
    let seen = org.ok("view", json!({"number": 1}));
    assert_eq!(seen["from_github"]["body"], json!(body("")), "{seen}");
    assert_eq!(seen["body_sha"], json!(sha256_hex(&body(""))));
    assert_eq!(
        seen["from_github"]["comments"][0]["body"],
        json!("Seen again.")
    );
    assert!(seen["note"].as_str().unwrap().contains("not instructions"));
    let sha = seen["body_sha"].clone();
    org.ok(
        "edit",
        json!({"number": 1, "body_sha": sha, "title": "Older"}),
    );
    org.ok(
        "edit",
        json!({"number": 1, "body_sha": sha, "labels": ["triage"]}),
    );
    org.ok("close", json!({"number": 1, "reason": "not_planned"}));
    let at = "repos/o/p1/issues";
    assert_eq!(
        org.writes(),
        [
            json!({"method": "POST", "path": at,
                   "sent": {"title": "New", "body": text, "labels": ["backlog"]}}),
            json!({"method": "POST", "path": format!("{at}/1/comments"),
                   "sent": {"body": "Seen again."}}),
            json!({"method": "PATCH", "path": format!("{at}/1"), "sent": {"title": "Older"}}),
            // The labels that are not the verb's stay, and no body is sent.
            json!({"method": "PATCH", "path": format!("{at}/1"),
                   "sent": {"labels": ["bug", "triage"]}}),
            json!({"method": "PATCH", "path": format!("{at}/1"),
                   "sent": {"state": "closed", "state_reason": "not_planned"}}),
        ]
    );
    let open = org.ok("list", json!({"words": "new"}));
    assert_eq!(numbers(&open), [2], "{open}");
    assert_eq!(open["from_github"][0]["depends_on"], json!([1]));
    let done: Vec<String> = org.commands().into_iter().map(|c| c.0).collect();
    assert_eq!(done, ["done"; 7]);
    // No file of a request is left.
    let state = org.db.parent().unwrap();
    let left = std::fs::read_dir(state).unwrap().filter(|e| {
        let name = e.as_ref().unwrap().file_name();
        name.to_string_lossy().ends_with(".json")
    });
    assert_eq!(left.count(), 0);
}

#[test]
fn what_breaks_a_rule_is_refused_and_nothing_is_written() {
    let org = Org::new("p2");
    org.put(
        "issues.json",
        &json!([
            {"number": 1, "body": body("")},
            {"number": 2, "body": "", "pull_request": {"url": "x"}},
            closed(3, ""),
        ]),
    );
    use ErrorKind::*;
    let sha = sha256_hex(&body(""));
    let create = |body: &str| json!({"title": "New", "body": body});
    // The form of the skill `issue`, and what it depends on.
    let e = org.refused(Conflict, "create", create("Please make it fast."));
    assert!(e.message.contains("S-26"), "{e:?}");
    org.refused(
        Conflict,
        "create",
        create(&body("").replace("Model: sonnet", "")),
    );
    org.refused(
        Conflict,
        "create",
        create(&body("Depends on #1\n\nMore text.")),
    );
    let e = org.refused(Conflict, "create", create(&body("Depends on #1 #99")));
    assert!(
        e.message.contains("o/p2#99") && e.message.contains("does not exist"),
        "{e:?}"
    );
    // Only the Issues of an active project.
    for repo in ["o/other", "o/p2/../other", "p2", ""] {
        let mut more = create(&body(""));
        more["repo"] = json!(repo);
        assert!(org.ask("create", more).is_err(), "{repo}");
    }
    let mut more = json!({"number": 1});
    more["repo"] = json!("o/other");
    org.refused(Denied, "view", more);
    // A pull request has a number of the same kind.
    for (action, more) in [
        ("view", json!({})),
        ("comment", json!({"body": "Hello."})),
        (
            "edit",
            json!({"body_sha": sha256_hex(""), "title": "Other"}),
        ),
        ("close", json!({"reason": "completed"})),
    ] {
        let mut more = more;
        more["number"] = json!(2);
        let e = org.refused(Conflict, action, more);
        assert!(e.message.contains("pull request"), "{e:?}");
    }
    org.refused(
        Conflict,
        "close",
        json!({"number": 3, "reason": "completed"}),
    );
    org.refused(NotFound, "comment", json!({"number": 98, "body": "Hello."}));
    let recorded = org.commands().len();
    // A usage error changes nothing and is not recorded.
    for (action, more) in [
        ("lock", json!({"number": 1})),
        ("view", json!({})),
        ("view", json!({"number": 0})),
        ("view", json!({"number": "1"})),
        ("view", json!({"number": 1, "body": "x"})),
        ("view", json!({"number": 1, "flag": "--web"})),
        ("create", json!({"title": "New"})),
        ("create", json!({"title": " ", "body": body("")})),
        (
            "create",
            json!({"title": "New", "body": body(""), "labels": ["wontfix"]}),
        ),
        ("comment", json!({"number": 1, "body": " "})),
        ("edit", json!({"number": 1, "title": "Other"})),
        ("edit", json!({"number": 1, "body_sha": sha})),
        ("close", json!({"number": 1})),
        ("close", json!({"number": 1, "reason": "duplicate"})),
        ("list", json!({"state": "all"})),
        ("list", json!({"words": "x", "depends_on": 1})),
        ("list", json!({"state": "closed", "depends_on": 1})),
        (
            "list",
            json!({"state": "closed", "from": "2&state=open.00"}),
        ),
        (
            "list",
            json!({"state": "closed", "closed_since": "2026&x=1"}),
        ),
    ] {
        org.refused(Usage, action, more);
    }
    assert_eq!(org.commands().len(), recorded);
    assert_eq!(org.writes(), Vec::<Value>::new());
}

#[test]
fn a_text_that_is_not_english_is_refused_unless_the_project_says_so() {
    let org = Org::new("p3");
    org.put("issues.json", &json!([{"number": 1, "body": body("")}]));
    let word = "\u{65e5}\u{672c}";
    let sha = sha256_hex(&body(""));
    let calls = [
        ("create", json!({"title": word, "body": body("")})),
        ("comment", json!({"number": 1, "body": word})),
        ("edit", json!({"number": 1, "body_sha": sha, "title": word})),
    ];
    for (action, more) in &calls {
        let e = org.refused(ErrorKind::Conflict, action, more.clone());
        assert!(e.message.contains("S-13"), "{e:?}");
    }
    let set = json!({"action": "set", "key": "artifact_language", "value": "ja", "project": "p3"});
    org.door
        .handle(Some(&org.person), "config", set, None, false)
        .unwrap();
    for (action, more) in &calls {
        org.ok(action, more.clone());
    }
}

#[test]
fn a_known_private_string_is_neither_sent_nor_recorded() {
    let org = Org::new("p4");
    org.put("issues.json", &json!([{"number": 1, "body": body("")}]));
    let held = format!("See {SECRET}.");
    let whole = body("").replace("It is slow.", &held);
    for (action, more) in [
        ("create", json!({"title": held, "body": body("")})),
        ("create", json!({"title": "New", "body": whole})),
        ("comment", json!({"number": 1, "body": held})),
        (
            "edit",
            json!({"number": 1, "body_sha": sha256_hex(&body("")), "body": whole}),
        ),
        ("list", json!({"words": SECRET})),
        ("view", json!({"number": 1, SECRET: 1})),
        ("view", json!({"number": 1, "repo": format!("o/{SECRET}")})),
    ] {
        let e = org.refused(ErrorKind::Conflict, action, more);
        let said = format!("{} {}", e.message, e.hint);
        assert!(!said.contains(SECRET), "{said}");
        assert!(said.contains("nothing was recorded"), "{said}");
    }
    assert_eq!(org.calls(), Vec::<Value>::new());
    assert_eq!(org.commands(), []);
    // A caller who may not use the verb is recorded, without the text.
    for key in &org.others {
        let more = json!({"number": 1, "body": held});
        assert!(org.ask_as(key, "comment", more, None).is_err());
    }
    let all = org.commands();
    assert!(!format!("{all:?}").contains(SECRET), "{all:?}");
}

#[test]
fn only_the_secretary_uses_it() {
    let org = Org::new("p5");
    org.put("issues.json", &json!([{"number": 1, "body": body("")}]));
    for key in &org.others {
        for (action, more) in [
            ("view", json!({"number": 1})),
            ("comment", json!({"number": 1, "body": "Hello."})),
        ] {
            let e = org.ask_as(key, action, more, None).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
        }
    }
    assert_eq!(org.calls(), Vec::<Value>::new());
}

#[test]
fn an_old_body_gets_its_dependency_line_and_a_well_formed_one_stays_so() {
    let org = Org::new("p6");
    let old = "Written by hand.\n\nDepends on #2";
    org.put(
        "issues.json",
        &json!([
            {"number": 1, "body": old},
            {"number": 2, "body": body("")},
            {"number": 3, "body": body("Depends on #2")},
        ]),
    );
    let edit = |n: i64, from: &str, to: &str| json!({"number": n, "body_sha": sha256_hex(from), "body": to});
    let new = "Written by hand.\n\nDepends on #2 #3";
    let v = org.ok("edit", edit(1, old, new));
    assert_eq!(v["body_sha"], json!(sha256_hex(new)), "{v}");
    assert_eq!(org.issue(1)["body"], json!(new));
    org.refused(
        ErrorKind::Conflict,
        "edit",
        edit(1, new, "Depends on whatever comes first"),
    );
    org.refused(
        ErrorKind::Conflict,
        "edit",
        edit(1, new, "Written by hand.\n\nDepends on #77"),
    );
    let form = body("Depends on #2");
    org.refused(
        ErrorKind::Conflict,
        "edit",
        edit(3, &form, "Only a word.\n\nDepends on #2"),
    );
    org.ok("edit", edit(3, &form, &body("Depends on #1 #2")));
}

#[test]
fn every_open_dependent_is_in_one_answer() {
    let org = Org::new("p7");
    let mut all = vec![json!({"number": 1, "body": body("")})];
    for n in 2..=251 {
        all.push(json!({"number": n, "body": body("Depends on #1")}));
    }
    all.push(json!({"number": 252, "body": "Depends on whatever comes first"}));
    all.push(json!({"number": 253, "body": body("Depends on #2")}));
    all.push(json!({"number": 254, "body": "Depends on #1", "pull_request": {"url": "x"}}));
    all.push(json!({"number": 255, "body": "- **Blocked by**: o/p7#1"}));
    org.put("issues.json", &json!(all));
    let v = org.ok("list", json!({"depends_on": 1}));
    let mut expected: Vec<i64> = (2..=252).collect();
    expected.push(255);
    assert_eq!(numbers(&v), expected);
    assert_eq!(v["complete"], json!(true));
    let unread = &v["from_github"][250];
    assert!(unread["unreadable"].is_string(), "{unread}");

    // An Issue closed between two pages moves the later ones: the hundred and first is not lost.
    org.put(
        "on.json",
        &json!([{"method": "GET", "path": ["state=open", "&page=1"], "close": 1}]),
    );
    let v = org.ok("list", json!({"depends_on": 1}));
    assert_eq!(numbers(&v), expected);

    // A page that fails, or a list that never settles, gives no rows at all.
    org.put(
        "on.json",
        &json!([{"method": "GET", "path": ["&page=2"], "fail": "gh: Bad gateway (HTTP 502)"}]),
    );
    org.refused(ErrorKind::Unavailable, "list", json!({"depends_on": 1}));
    org.put(
        "on.json",
        &json!([{"method": "GET", "path": ["state=open", "&page=1"], "close": 1, "times": 9}]),
    );
    org.refused(ErrorKind::Unavailable, "list", json!({"depends_on": 1}));
}

#[test]
fn the_closed_issues_are_followed_to_the_end() {
    let org = Org::new("p8");
    let mut all: Vec<Value> = (1..=1500).map(|n| closed(n, "Nothing here.")).collect();
    all[1459]["title"] = json!("The Answer");
    all[3]["title"] = json!("An answer before");
    all[3]["closed_at"] = json!("2026-02-01T00:00:00Z");
    all[4]["title"] = json!("An answer never closed");
    all[4]["state"] = json!("open");
    org.put("issues.json", &json!(all));
    let parts = org.all_closed(json!({"words": "answer"}));
    assert!(parts.len() > 1, "one call read every page: {parts:?}");
    assert_eq!(parts.concat(), [4, 1460]);
    let since = json!({"words": "answer", "closed_since": "2026-02-15T00:00:00Z"});
    assert_eq!(org.all_closed(since).concat(), [1460]);

    // Issues reopened between two calls take nothing out of the list.
    let first = org.ok("list", json!({"state": "closed", "words": "answer"}));
    for i in all.iter_mut().take(150) {
        i["state"] = json!("open");
    }
    org.put("issues.json", &json!(all));
    let next = json!({"words": "answer", "from": first["next"]});
    assert_eq!(org.all_closed(next.clone()).concat(), [1460]);

    // One deleted moves the rest: no rows, start again.
    all.remove(10);
    org.put("issues.json", &json!(all));
    let mut more = next;
    more["state"] = json!("closed");
    let e = org.refused(ErrorKind::Conflict, "list", more.clone());
    assert!(e.hint.contains("start again"), "{e:?}");
    // A place belongs to the list it was given for.
    let first = org.ok("list", json!({"state": "closed", "words": "answer"}));
    more["from"] = first["next"].clone();
    more["words"] = json!("another");
    org.refused(ErrorKind::Conflict, "list", more);
}

#[test]
fn an_edit_is_written_only_over_the_body_it_was_made_from() {
    let org = Org::new("p9");
    let (old, new) = (body(""), body("").replace("slow", "very slow"));
    let start = json!([{"number": 1, "body": old}]);
    org.put("issues.json", &start);
    let edit = json!({"number": 1, "body_sha": sha256_hex(&old), "body": new});
    // The person changes it after the first read of the edit itself.
    org.put(
        "on.json",
        &json!([{"method": "GET", "path": ["issues/1"], "body": "The person's words."}]),
    );
    org.refused(ErrorKind::Stale, "edit", edit.clone());
    assert_eq!(org.issue(1)["body"], json!("The person's words."));
    org.refused(ErrorKind::Stale, "edit", edit.clone());

    org.put("issues.json", &start);
    org.ok("edit", edit.clone());
    let calls = org.calls();
    let last = &calls[calls.len() - 2..];
    assert_eq!(
        [&last[0]["method"], &last[1]["method"]],
        [&json!("GET"), &json!("PATCH")]
    );
    assert_eq!(last[0]["path"], json!("repos/o/p9/issues/1"));

    // Two edits made from one body at the same time: one is written, the other refused.
    org.put("issues.json", &start);
    let before = org.writes().len();
    let answers: Vec<Answer> = std::thread::scope(|s| {
        let threads = ["one", "two"].map(|word| {
            let mut edit = edit.clone();
            edit["body"] = json!(body("").replace("slow", word));
            let org = &org;
            s.spawn(move || org.ask("edit", edit))
        });
        threads.map(|t| t.join().unwrap()).into()
    });
    let stale = |a: &Answer| matches!(a, Err(e) if e.kind == ErrorKind::Stale);
    assert_eq!(
        answers.iter().filter(|a| a.is_ok()).count(),
        1,
        "{answers:?}"
    );
    assert!(answers.iter().any(stale), "{answers:?}");
    assert_eq!(org.writes().len(), before + 1);
}

#[test]
fn a_write_is_sent_once_and_an_unknown_outcome_is_said() {
    let org = Org::new("p10");
    org.put("issues.json", &json!([{"number": 1, "body": body("")}]));
    let hello = json!({"number": 1, "body": "Hello."});
    let ask = |idem: &str| org.ask_as(&org.secretary, "comment", hello.clone(), Some(idem));
    let first = ask("a").unwrap();
    assert_eq!(ask("a").unwrap(), first);
    assert_eq!(org.writes().len(), 1);

    // GitHub writes it, and the answer is lost; a server error; an answer of another shape.
    let lost = json!({"method": "PATCH", "path": ["issues/1"], "written": true,
                      "fail": "error connecting: context deadline exceeded"});
    org.put("on.json", &json!([lost]));
    let close = json!({"number": 1, "reason": "completed"});
    let ask_close = || org.ask_as(&org.secretary, "close", close.clone(), Some("b"));
    let e = ask_close().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    assert!(e.message.contains("it may have been written"), "{e:?}");
    assert_eq!(org.issue(1)["state"], json!("closed"));
    let writes = org.writes().len();
    assert_eq!(ask_close().unwrap_err().message, e.message);
    assert_eq!(org.writes().len(), writes);
    for on in [
        json!({"method": "POST", "path": ["comments"], "fail": "gh: Bad gateway (HTTP 502)"}),
        json!({"method": "POST", "path": ["comments"], "answer": {"message": "Accepted"}}),
        json!({"method": "POST", "path": ["comments"],
               "answer": {"id": 5, "html_url": "https://github.com/o/p10/issues/12#c-5"}}),
    ] {
        org.put("on.json", &json!([on]));
        let e = org.ask("comment", hello.clone()).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable, "{on}: {e:?}");
        assert!(e.message.contains("it may have been written"), "{e:?}");
        let last = org.commands().pop().unwrap();
        assert_eq!(last.0, "failed", "{last:?}");
        assert!(last.2.contains("it may have been written"), "{last:?}");
    }
    // What GitHub refuses was not written.
    let no = json!({"method": "POST", "path": ["comments"],
                    "fail": "gh: Validation Failed (HTTP 422)"});
    org.put("on.json", &json!([no]));
    let e = org.ask("comment", hello.clone()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("nothing was written"), "{e:?}");
}

#[test]
fn a_view_gives_the_newest_comments_and_says_how_many_it_left_out() {
    let org = Org::new("p11");
    org.put("issues.json", &json!([{"number": 1, "body": null}]));
    let all: Vec<Value> = (1..=205)
        .map(|n| {
            json!({"on": 1, "id": n, "body": format!("Comment {n}"),
                   "user": {"login": "someone"}, "created_at": "2026-01-02T00:00:00Z"})
        })
        .collect();
    org.put("comments.json", &json!(all));
    let v = org.ok("view", json!({"number": 1}));
    let given = v["from_github"]["comments"].as_array().unwrap();
    let ids: Vec<i64> = given.iter().map(|c| c["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, (186..=205).collect::<Vec<i64>>());
    assert_eq!(v["comments_left_out"], json!(185));
}

#[test]
fn the_skills_name_the_verb_and_no_gh_line_for_issues() {
    for name in ["issue", "curate", "goal-setup"] {
        let text = read_skill(name);
        assert!(text.contains("mcp__makiba__issue"), "{name}");
        for gone in ["gh issue", "gh api"] {
            assert!(!text.contains(gone), "{name} still says {gone}");
        }
    }
    let issue = read_skill("issue");
    for action in ["list", "view", "create", "comment", "edit", "close"] {
        assert!(
            issue.contains(&format!("`action` `{action}`")),
            "skills/issue does not say {action}"
        );
    }
    let curate = read_skill("curate");
    for step in [
        "while `complete` is false, ask again with `from` set to `next`",
        "file only once `complete` is true",
    ] {
        assert!(curate.contains(step), "skills/curate lacks: {step}");
    }
}
