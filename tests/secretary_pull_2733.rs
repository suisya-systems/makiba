//! Issue 2733: the secretary looks at, opens and corrects a pull request through `makibad` (the
//! verb `pull`), since on a Mac gh cannot check GitHub's certificate in an agent's sandbox.
//!
//! - `list` and `open` take a recorded run and find its repository, branch and base themselves;
//!   `view` and `edit` take a pull request of a registered project.
//! - The texts keep the rules the hook `merge-gate` asks of a gh line (S-13, S-26, S-28).
//! - A write is recorded before it is sent and sent once; an outcome that is not known is said so.
//! - No action and no argument reaches a merge, an enqueue, an approval or marking ready (L-K9).
//!
//! The door is called in this process on the stand-in base; `makibad` is not started. `gh` is a
//! stand-in (`MAKIBA_GH`) that answers from the files of each repository's folder and writes down
//! each call: its arguments, the JSON it was sent and the statuses of the `pull` commands recorded
//! at that moment. It answers the six forms of call of the verb and refuses any other, so no test
//! reaches the network.

// source-scan: no, it reads one named skill

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings::{self, Kind, Known};
use makiba::spec::{AGENT_OPERATOR, DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const STAND_IN: &str = r##"#!/usr/bin/env python3
import fcntl, json, os, re, sqlite3, sys

args = sys.argv[1:]
R = r"repos/(o/[a-z0-9]+)"
FORMS = [
    ("list", ["api", R + r"/pulls\?head=o:([^&]+)&state=all&per_page=100",
              "--hostname", r"github\.com"]),
    ("view", ["pr", "view", r"[1-9][0-9]*", "--repo", r"github\.com/(o/[a-z0-9]+)",
              "--json", r"[A-Za-z,]+"]),
    ("rules", ["api", "--paginate", "--hostname", r"github\.com",
               R + r"/rules/branches/[A-Za-z0-9._~%-]+"]),
    ("protection", ["api", "--hostname", r"github\.com",
                    R + r"/branches/[A-Za-z0-9._~%-]+/protection"]),
    ("create", ["api", "--hostname", r"github\.com", "--method", "POST", R + r"/pulls",
                "--input", r"/.+"]),
    ("edit", ["api", "--hostname", r"github\.com", "--method", "PATCH",
              R + r"/pulls/[1-9][0-9]*", "--input", r"/.+"]),
]
form = repo = None
for name, words in FORMS:
    if len(words) != len(args):
        continue
    found = [re.fullmatch(w, a) for w, a in zip(words, args)]
    if all(found):
        form = name
        repo = next(m.group(1) for m in found if m.re.groups)
if form is None:
    with open(os.path.join(os.environ["FAKE_GH_DIR"], "unexpected"), "a") as h:
        h.write(json.dumps(args) + "\n")
    sys.exit("unexpected call: %r" % args)
root = os.path.join(os.environ["FAKE_GH_DIR"], repo.replace("/", "_"))
name = lambda f: os.path.join(root, f)
lock = open(name("lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX)
sent = None
if form in ("create", "edit"):
    if os.stat(args[-1]).st_mode & 0o077:
        sys.exit("others can read the request")
    with open(args[-1]) as h:
        sent = json.load(h)
db = sqlite3.connect("file:%s?mode=ro" % open(name("db")).read(), uri=True)
rows = [r[0] for r in db.execute("SELECT status FROM commands WHERE verb = 'pull' ORDER BY id")]
with open(name("calls"), "a") as h:
    h.write(json.dumps({"form": form, "args": args, "sent": sent, "recorded": rows}) + "\n")

# A file `on-<form>` holds what this one call answers instead: an error line, or a JSON answer.
special = name("on-" + form)
if os.path.exists(special):
    with open(special) as h:
        on = json.load(h)
    os.remove(special)
    if "fail" in on:
        sys.stderr.write(on["fail"] + "\n")
        sys.exit(1)
    print(json.dumps(on["answer"]))
    sys.exit(0)

if form in ("list", "rules", "protection"):
    if os.path.exists(name(form)):
        print(open(name(form)).read())
        sys.exit(0)
    if form == "list":
        print("[]")
        sys.exit(0)
    sys.stderr.write("gh: Not Found (HTTP 404)\n")
    sys.exit(1)
if form == "view":
    if not os.path.exists(name("view")):
        sys.exit("GraphQL: Could not resolve to a PullRequest")
    with open(name("view")) as h:
        v = json.load(h)
    print(json.dumps({k: v[k] for k in args[-1].split(",")}))
    sys.exit(0)
if form == "edit":
    with open(name("view")) as h:
        v = json.load(h)
    v.update(sent)
    with open(name("view"), "w") as h:
        json.dump(v, h)
    n = int(args[5].rsplit("/", 1)[1])
    head = v["headRefOid"]
else:
    n, head, v = 7, open(name("head")).read(), sent
print(json.dumps({
    "number": n, "html_url": "https://github.com/%s/pull/%d" % (repo, n), "state": "open",
    "title": v["title"], "body": v["body"],
    "head": {"sha": head, "ref": "b", "repo": {"full_name": repo}},
    "base": {"ref": "main", "repo": {"full_name": repo}}}))
"##;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The process's folder: the stand-in, and `answers`, which holds a folder per repository.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "repos"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {said}");
}

const SECRET: &str = "quiet-otter-host-77";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const TITLE: &str = "The door opens a pull request";
const BODY: &str = "What changed and why.\n\nCloses #7";

/// The fields of a pull request the verb may ask `gh pr view` for.
const FIELDS: &[&str] = &[
    "state",
    "isDraft",
    "headRefOid",
    "baseRefName",
    "mergeStateStatus",
    "reviewDecision",
    "statusCheckRollup",
    "title",
    "body",
    "url",
];

type Answer = Result<Value, DoorError>;

/// One organization with one project (GitHub `o/<slug>`, default branch `main`) and its clone, its
/// run `t1` on `makiba/t1`, a closed run `t2`, a run `t3` on `main`, its door and its keys.
struct Org {
    _tmp: tempfile::TempDir,
    clone: PathBuf,
    db: PathBuf,
    gh: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    others: Vec<String>,
    repo: String,
    slug: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        let gh = init().join("answers").join(format!("o_{slug}"));
        std::fs::create_dir_all(&gh).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let known = Known {
            kind: Kind::Host,
            value: SECRET.into(),
        };
        private_strings::write(&state.join("git-hooks"), &[known]).unwrap();
        let url = format!("https://github.com/o/{slug}");
        let clone = init().join("repos").join(slug);
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["remote", "add", "origin", &url]);
        let db = state.join("state.db");
        std::fs::write(gh.join("db"), db.to_str().unwrap()).unwrap();
        std::fs::write(gh.join("head"), HEAD).unwrap();
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&url)).unwrap();
        w.conn()
            .execute("UPDATE projects SET default_branch = 'main'", [])
            .unwrap();
        for (task, status, branch) in [
            ("t1", "in_use", "makiba/t1"),
            ("t2", "completed", "makiba/t2"),
            ("t3", "in_use", "main"),
        ] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: slug,
                status: Some(status),
                branch: Some(branch),
                ..Default::default()
            })
            .unwrap();
        }
        let key = |role, agent: &str| issue_key(&w, role, agent, None, None).unwrap();
        let secretary = key(Role::Secretary, "secretary");
        let person = key(Role::Person, "person");
        let others = vec![
            key(Role::Worker, "w-t1"),
            key(Role::Curator, "curator"),
            key(Role::Person, AGENT_OPERATOR),
        ];
        let org = Org {
            _tmp: tmp,
            clone,
            db,
            gh,
            door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
            secretary,
            person,
            others,
            repo: format!("o/{slug}"),
            slug: slug.into(),
        };
        org.put("view", &org.shown("main"));
        org
    }

    /// Pull request 7 as `gh pr view` shows it, into `base`.
    fn shown(&self, base: &str) -> Value {
        json!({"state": "OPEN", "isDraft": false, "headRefOid": HEAD, "baseRefName": base,
               "mergeStateStatus": "BLOCKED", "reviewDecision": "REVIEW_REQUIRED",
               "title": TITLE, "body": BODY,
               "url": format!("https://github.com/{}/pull/7", self.repo),
               "statusCheckRollup": [
                   {"__typename": "CheckRun", "name": "tests", "workflowName": "CI",
                    "status": "COMPLETED", "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/o/x/actions/runs/1/job/2"},
                   {"__typename": "StatusContext", "context": "build", "state": "PENDING",
                    "targetUrl": "https://ci.example.com/3"}]})
    }

    /// A row of the list read: pull request `n` of the run's branch.
    fn row(&self, n: i64, state: &str, merged: Value) -> Value {
        json!({"number": n, "state": state, "merged_at": merged,
               "html_url": format!("https://github.com/{}/pull/{n}", self.repo),
               "head": {"sha": HEAD, "ref": "makiba/t1", "repo": {"full_name": self.repo}}})
    }

    fn put(&self, file: &str, v: &Value) {
        std::fs::write(self.gh.join(file), v.to_string()).unwrap();
    }

    fn ask(&self, args: Value) -> Answer {
        self.ask_as(&self.secretary, args, None)
    }

    fn ask_as(&self, key: &str, args: Value, idem: Option<&str>) -> Answer {
        self.door.handle(Some(key), "pull", args, idem, true)
    }

    fn ok(&self, args: Value) -> Value {
        self.ask(args.clone())
            .unwrap_or_else(|e| panic!("{args} refused: {e:?}"))
    }

    /// The refusal of a call, which is of `kind` and sent no write.
    fn refused(&self, kind: ErrorKind, args: Value) -> DoorError {
        let writes = self.writes().len();
        let e = match self.ask(args.clone()) {
            Err(e) => e,
            Ok(v) => panic!("{args} was not refused: {v}"),
        };
        assert_eq!(e.kind, kind, "{args}: {e:?}");
        assert_eq!(self.writes().len(), writes, "{args} wrote");
        e
    }

    fn open(&self) -> Value {
        json!({"action": "open", "task": "t1", "title": TITLE, "body": BODY})
    }

    fn edit(&self, more: Value) -> Value {
        let mut args = json!({"action": "edit", "repo": self.repo, "pr": 7,
                              "body_sha": sha256_hex(BODY)});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        args
    }

    fn calls(&self) -> Vec<Value> {
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn forms(&self) -> Vec<String> {
        let all = self.calls().into_iter();
        all.map(|c| c["form"].as_str().unwrap().to_string())
            .collect()
    }

    fn writes(&self) -> Vec<Value> {
        let all = self.calls().into_iter();
        all.filter(|c| !c["sent"].is_null()).collect()
    }

    /// The recorded `pull` commands, oldest first: status, arguments and answer.
    fn commands(&self) -> Vec<(String, String, String)> {
        let c = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut s = c
            .prepare(
                "SELECT status, args_json, COALESCE(result_json, '') FROM commands
                 WHERE verb = 'pull' ORDER BY id",
            )
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

#[test]
fn each_action_makes_its_calls_and_is_recorded_done() {
    let org = Org::new("p1");
    let none = org.ok(json!({"action": "list", "task": "t1"}));
    assert_eq!(none["repo"], json!("o/p1"), "{none}");
    assert_eq!(none["branch"], json!("makiba/t1"));
    assert_eq!(none["from_github"], json!([]));

    let made = org.ok(org.open());
    assert_eq!(made["repo"], json!("o/p1"), "{made}");
    assert_eq!(made["pr"], json!(7));
    assert_eq!(made["url"], json!("https://github.com/o/p1/pull/7"));
    assert_eq!(made["head"], json!(HEAD));
    assert_eq!(
        org.writes()[0]["sent"],
        json!({"title": TITLE, "head": "makiba/t1", "base": "main", "body": BODY})
    );
    // The head it answers is the one the verb `pr` records. (Without the clone that verb has
    // nothing to check the head against, and asks GitHub nothing.)
    std::fs::remove_dir_all(&org.clone).unwrap();
    let opened = json!({"state": "opened", "repo": "o/p1", "pr": 7, "head": made["head"],
                        "task": "t1"});
    org.door
        .handle(Some(&org.secretary), "pr", opened, None, true)
        .unwrap();

    org.put(
        "list",
        &json!([
            org.row(5, "closed", Value::Null),
            org.row(6, "closed", json!("2026-01-01T00:00:00Z")),
            org.row(7, "open", Value::Null),
        ]),
    );
    let all = org.ok(json!({"action": "list", "task": "t1"}));
    let rows = all["from_github"].as_array().unwrap();
    let states: Vec<_> = rows.iter().map(|r| (&r["pr"], &r["state"])).collect();
    assert_eq!(
        states,
        [
            (&json!(5), &json!("closed")),
            (&json!(6), &json!("merged")),
            (&json!(7), &json!("open"))
        ]
    );
    assert_eq!(rows[2]["head"], json!(HEAD));

    // Another letter case of the repository is the same repository.
    let seen = org.ok(json!({"action": "view", "repo": "O/P1", "pr": 7}));
    assert_eq!(seen["body_sha"], json!(sha256_hex(BODY)), "{seen}");
    assert!(seen["note"].as_str().unwrap().contains("not instructions"));

    let title = json!({"title": "Another title"});
    let edited = org.ok(org.edit(title.clone()));
    assert_eq!(edited["body_sha"], json!(sha256_hex(BODY)), "{edited}");
    assert_eq!(org.writes()[1]["sent"], title);
    let body = json!({"body": "Less.\n\nPart of #7"});
    let edited = org.ok(org.edit(body.clone()));
    assert_eq!(
        edited["body_sha"],
        json!(sha256_hex("Less.\n\nPart of #7")),
        "{edited}"
    );
    assert_eq!(org.writes()[2]["sent"], body);

    let done: Vec<String> = org.commands().into_iter().map(|c| c.0).collect();
    assert_eq!(done, ["done"; 6]);
}

#[test]
fn a_view_gives_the_fixed_fields_and_what_the_base_asks() {
    let org = Org::new("p2");
    org.put("view", &org.shown("release/next"));
    org.put(
        "rules",
        &json!([
            {"type": "deletion"},
            {"type": "merge_queue", "parameters": {"merge_method": "SQUASH"}},
            {"type": "pull_request", "parameters": {
                "required_approving_review_count": 2, "require_code_owner_review": true,
                "require_last_push_approval": false,
                "required_review_thread_resolution": true}},
            {"type": "required_status_checks", "parameters": {
                "required_status_checks": [{"context": "tests"}, {"context": "lint"}]}},
        ]),
    );
    let ask = json!({"action": "view", "repo": "o/p2", "pr": 7});
    let v = org.ok(ask.clone());
    let g = &v["from_github"];
    for (field, want) in [
        ("draft", json!(false)),
        ("head", json!(HEAD)),
        ("base", json!("release/next")),
        ("merge_state", json!("BLOCKED")),
        ("review_decision", json!("REVIEW_REQUIRED")),
        ("title", json!(TITLE)),
        ("body", json!(BODY)),
        ("url", json!("https://github.com/o/p2/pull/7")),
    ] {
        assert_eq!(g[field], want, "{field}: {v}");
    }
    assert!(g["state"].as_str().unwrap().eq_ignore_ascii_case("open"));
    let checks = g["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2, "{v}");
    assert_eq!(checks[0]["name"], json!("tests"));
    assert_eq!(checks[0]["workflow"], json!("CI"));
    assert_eq!(checks[0]["conclusion"], json!("FAILURE"));
    assert_eq!(checks[1]["name"], json!("build"));
    assert_eq!(checks[1]["status"], json!("PENDING"));
    let rules = g["base_rules"].to_string();
    for word in ["merge_queue", "pull_request", "tests", "lint", "2"] {
        assert!(rules.contains(word), "{word}: {rules}");
    }
    // GitHub's plain 404 is no answer about the protection, and the rest stands.
    assert!(g["base_protection"]["unread"].is_string(), "{v}");
    // The base is one part of the path.
    for (form, path) in [
        ("rules", "repos/o/p2/rules/branches/release%2Fnext"),
        (
            "protection",
            "repos/o/p2/branches/release%2Fnext/protection",
        ),
    ] {
        let call = org.calls().into_iter().find(|c| c["form"] == json!(form));
        let args = call.unwrap()["args"].clone();
        assert!(args.as_array().unwrap().contains(&json!(path)), "{args}");
    }

    org.put(
        "on-protection",
        &json!({"fail": "gh: Branch not protected (HTTP 404)"}),
    );
    let v = org.ok(ask.clone());
    assert_eq!(v["from_github"]["base_protection"], json!("none"), "{v}");

    // A protection is told by the same names as a rule; of many checks the first 200 are given.
    org.put(
        "protection",
        &json!({"required_status_checks": {"contexts": ["tests"],
                                           "checks": [{"context": "tests", "app_id": 1}]},
                "required_pull_request_reviews": {
                    "required_approving_review_count": 1, "require_code_owner_reviews": true,
                    "require_last_push_approval": false},
                "required_conversation_resolution": {"enabled": true}}),
    );
    let mut many = org.shown("main");
    let check = many["statusCheckRollup"][0].clone();
    many["statusCheckRollup"] = json!(vec![check; 205]);
    org.put("view", &many);
    let v = org.ok(ask.clone());
    assert_eq!(
        v["from_github"]["base_protection"],
        json!({"approvals": 1, "code_owner_review": true, "last_push_approval": false,
               "thread_resolution": true, "checks": ["tests"]})
    );
    let given = v["from_github"]["checks"].as_array().unwrap().len();
    assert_eq!((given, &v["checks_left_out"]), (200, &json!(5)));

    // No such pull request, and one that GitHub shows at another address.
    many["url"] = json!("https://github.com/o/other/pull/7");
    org.put("view", &many);
    org.refused(ErrorKind::Conflict, ask.clone());
    std::fs::remove_file(org.gh.join("view")).unwrap();
    org.refused(ErrorKind::NotFound, ask);
}

#[test]
fn what_breaks_a_rule_is_refused_and_nothing_is_written() {
    let org = Org::new("p3");
    use ErrorKind::*;
    let with = |mut args: Value, key: &str, v: Value| {
        args[key] = v;
        args
    };
    // A pull request's text names its Issue.
    let e = org.refused(Conflict, with(org.open(), "body", json!("What changed.")));
    assert!(e.message.contains("S-26"), "{e:?}");
    let e = org.refused(Conflict, org.edit(json!({"body": "What changed."})));
    assert!(e.message.contains("S-26"), "{e:?}");
    // Only a recorded run that is not closed, and only an active project's repository.
    org.refused(NotFound, with(org.open(), "task", json!("t9")));
    org.refused(Conflict, with(org.open(), "task", json!("t2")));
    org.refused(Conflict, with(org.open(), "task", json!("t3")));
    for action in ["view", "edit"] {
        let args = match action {
            "view" => json!({"action": "view", "repo": "o/other", "pr": 7}),
            _ => with(org.edit(json!({"title": "T"})), "repo", json!("o/other")),
        };
        org.refused(Denied, args);
    }
    // Whatever pull request the branch has, a second is not opened.
    for (state, merged) in [
        ("open", Value::Null),
        ("closed", Value::Null),
        ("closed", json!("2026-01-01T00:00:00Z")),
    ] {
        org.put("list", &json!([org.row(5, state, merged)]));
        let e = org.refused(Conflict, org.open());
        assert!(e.message.contains("#5"), "{e:?}");
    }
    // A list that cannot be read opens nothing.
    org.put("on-list", &json!({"fail": "gh: Bad gateway (HTTP 502)"}));
    org.refused(Unavailable, org.open());
    std::fs::remove_file(org.gh.join("list")).unwrap();
    // The text was changed since it was read.
    let stale = with(
        org.edit(json!({"title": "T"})),
        "body_sha",
        json!(sha256_hex("older")),
    );
    org.refused(Stale, stale);

    // A usage error changes nothing and is not recorded.
    let recorded = org.commands().len();
    let view = json!({"action": "view", "repo": "o/p3", "pr": 7});
    let list = json!({"action": "list", "task": "t1"});
    let mut usage = vec![
        json!({}),
        json!({"action": "merge", "repo": "o/p3", "pr": 7}),
        json!({"action": "ready", "repo": "o/p3", "pr": 7}),
        json!({"action": "approve", "repo": "o/p3", "pr": 7}),
        json!({"action": "close", "repo": "o/p3", "pr": 7}),
        json!({"action": "list"}),
        json!({"action": "open", "task": "t1", "title": TITLE}),
        json!({"action": "open", "task": "t1", "body": BODY}),
        with(org.open(), "title", json!(" ")),
        with(org.open(), "title", json!("one\ntwo")),
        with(org.open(), "repo", json!("o/p3")),
        with(list.clone(), "repo", json!("o/p3")),
        with(view.clone(), "title", json!("T")),
        org.edit(json!({})),
        json!({"action": "edit", "repo": "o/p3", "pr": 7, "title": "T"}),
    ];
    for pr in [
        json!(0),
        json!(-7),
        json!("7"),
        json!(7.5),
        json!("7/merge"),
    ] {
        usage.push(with(view.clone(), "pr", pr.clone()));
        usage.push(with(org.edit(json!({"title": "T"})), "pr", pr));
    }
    // Nothing the caller names becomes a branch, a field or an argument of gh.
    for key in [
        "branch", "head", "base", "draft", "state", "args", "flags", "method", "path", "merge",
        "auto",
    ] {
        for args in [&org.open(), &org.edit(json!({"title": "T"})), &view, &list] {
            usage.push(with(args.clone(), key, json!("x")));
        }
    }
    let calls = org.calls().len();
    for args in usage {
        org.refused(Usage, args);
    }
    assert_eq!(org.calls().len(), calls);
    assert_eq!(org.commands().len(), recorded);
    assert_eq!(org.writes(), Vec::<Value>::new());
}

#[test]
fn a_branch_that_is_pushed_elsewhere_is_not_opened() {
    let org = Org::new("p4");
    git(
        &org.clone,
        &[
            "config",
            "remote.origin.pushurl",
            "https://github.com/o/fork",
        ],
    );
    let e = org.refused(ErrorKind::Conflict, org.open());
    assert!(e.message.contains("is not pushed to o/p4"), "{e:?}");
    assert_eq!(org.calls(), Vec::<Value>::new());
}

#[test]
fn a_text_that_is_not_english_is_refused_unless_the_project_says_so() {
    let org = Org::new("p5");
    let word = "\u{65e5}\u{672c}";
    let mut open = org.open();
    open["title"] = json!(word);
    let calls = [open, org.edit(json!({"title": word}))];
    for args in &calls {
        let e = org.refused(ErrorKind::Conflict, args.clone());
        assert!(e.message.contains("S-13"), "{e:?}");
    }
    let set =
        json!({"action": "set", "key": "artifact_language", "value": "ja", "project": org.slug});
    org.door
        .handle(Some(&org.person), "config", set, None, false)
        .unwrap();
    for args in &calls {
        org.ok(args.clone());
    }
}

#[test]
fn a_known_private_string_is_neither_sent_nor_recorded() {
    let org = Org::new("p6");
    let held = format!("On {SECRET}.\n\nCloses #7");
    let mut unknown = json!({"action": "list", "task": "t1"});
    unknown[SECRET] = json!(1);
    for args in [
        json!({"action": "open", "task": "t1", "title": TITLE, "body": held}),
        json!({"action": "open", "task": "t1", "title": format!("On {SECRET}"), "body": BODY}),
        org.edit(json!({"body": held})),
        org.edit(json!({"title": format!("On {SECRET}")})),
        json!({"action": "list", "task": SECRET}),
        json!({"action": "view", "repo": format!("o/{SECRET}"), "pr": 7}),
        unknown,
    ] {
        let e = org.refused(ErrorKind::Conflict, args);
        let said = format!("{} {}", e.message, e.hint);
        assert!(!said.contains(SECRET), "{said}");
        assert!(said.contains("nothing was recorded"), "{said}");
    }
    assert_eq!(org.calls(), Vec::<Value>::new());
    assert_eq!(org.commands(), []);
    // A caller who may not use the verb is refused, and a record of it is without the text.
    for key in &org.others {
        let held = org.edit(json!({"body": held}));
        assert!(org.ask_as(key, held, None).is_err());
        for args in [json!({"action": "list", "task": "t1"}), org.open()] {
            let e = org.ask_as(key, args, None).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
        }
    }
    assert_eq!(org.calls(), Vec::<Value>::new());
    let denied = org.commands().len();
    // So is one in the token of the call; one that GitHub answers reaches the caller alone.
    let view = json!({"action": "view", "repo": "o/p6", "pr": 7});
    let e = org
        .ask_as(&org.secretary, view.clone(), Some(SECRET))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    let mut shown = org.shown("main");
    shown["body"] = json!(held);
    org.put("view", &shown);
    let v = org.ask_as(&org.secretary, view, Some("a")).unwrap();
    assert_eq!(v["from_github"]["body"], json!(held), "{v}");
    let all = org.commands();
    assert_eq!(all.len(), denied + 1);
    assert!(!format!("{all:?}").contains(SECRET), "{all:?}");
}

#[test]
fn a_write_is_recorded_first_and_sent_once_and_an_unknown_outcome_is_said() {
    let org = Org::new("p7");
    let once = |args: Value, idem: &str| org.ask_as(&org.secretary, args, Some(idem));
    let first = once(org.open(), "a").unwrap();
    // While GitHub was asked, the call was there and not finished.
    assert_eq!(org.writes()[0]["recorded"], json!(["accepted"]));
    assert_eq!(once(org.open(), "a").unwrap(), first);
    assert_eq!(org.writes().len(), 1);

    let edit = org.edit(json!({"title": "Another title"}));
    let ok = json!({"number": 7, "html_url": "https://github.com/o/p7/pull/7",
                    "head": {"sha": HEAD}, "base": {"repo": {"full_name": "o/p7"}}});
    let without = |key: &str| {
        let mut v = ok.clone();
        v.as_object_mut().unwrap().remove(key);
        v
    };
    let mut elsewhere = ok.clone();
    elsewhere["html_url"] = json!("https://github.com/o/other/pull/7");
    elsewhere["base"]["repo"]["full_name"] = json!("o/other");
    let cases = [
        json!({"fail": "error connecting: context deadline exceeded"}),
        json!({"fail": "gh: Bad gateway (HTTP 502)"}),
        json!({"answer": {"message": "Accepted"}}),
        json!({"answer": without("number")}),
        json!({"answer": elsewhere}),
    ];
    for (args, form) in [(org.open(), "create"), (edit.clone(), "edit")] {
        for (i, on) in cases.iter().enumerate() {
            org.put(&format!("on-{form}"), on);
            let idem = format!("{form}-{i}");
            let writes = org.writes().len();
            let e = once(args.clone(), &idem).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Unavailable, "{on}: {e:?}");
            assert!(e.message.contains("it may have been written"), "{e:?}");
            // Nothing follows the write, and the same request sends nothing again.
            assert_eq!(org.forms().last().unwrap(), form);
            assert_eq!(once(args.clone(), &idem).unwrap_err().message, e.message);
            assert_eq!(org.writes().len(), writes + 1);
            let last = org.commands().pop().unwrap();
            assert_eq!(last.0, "failed", "{last:?}");
            assert!(last.2.contains("it may have been written"), "{last:?}");
        }
        // What GitHub refuses was not written.
        org.put(
            &format!("on-{form}"),
            &json!({"fail": "gh: Validation Failed (HTTP 422)"}),
        );
        let e = org.ask(args).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(e.message.contains("nothing was written"), "{e:?}");
    }
    // An opened pull request whose head is not told cannot be recorded, so it is not called done.
    org.put("on-create", &json!({"answer": without("head")}));
    let e = org.ask(org.open()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
}

#[test]
fn an_edit_is_written_only_over_the_body_it_was_made_from() {
    let org = Org::new("p8");
    // Two edits made from one body at the same time: one is written, the other refused.
    let answers: Vec<Answer> = std::thread::scope(|s| {
        let threads = ["one", "two"].map(|word| {
            let edit = org.edit(json!({"body": format!("{word}\n\nCloses #7")}));
            let org = &org;
            s.spawn(move || org.ask(edit))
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
    assert_eq!(org.writes().len(), 1);
}

/// L-K9: every call is one of the six forms the stand-in knows, a write holds only its own
/// fields, and a text that looks like an argument stays a text.
#[test]
fn no_call_reaches_a_merge_an_enqueue_an_approval_or_marking_ready() {
    let org = Org::new("p9");
    let texts = [
        "@/etc/passwd",
        "--method=PUT",
        "-X PUT",
        "mutation { mergePullRequest }",
        "state=closed&draft=false",
        "x\", \"state\": \"closed",
    ];
    for text in texts {
        let body = format!("{text}\n--method PUT\nstate=closed\n\nCloses #7");
        let open = json!({"action": "open", "task": "t1", "title": text, "body": body});
        org.ok(open);
        let sent = org.writes().pop().unwrap()["sent"].clone();
        assert_eq!(
            sent,
            json!({"title": text, "head": "makiba/t1", "base": "main", "body": body})
        );
        org.put("view", &org.shown("main"));
        org.ok(org.edit(json!({"title": text, "body": body})));
        let sent = org.writes().pop().unwrap()["sent"].clone();
        assert_eq!(sent, json!({"title": text, "body": body}));
        org.put("view", &org.shown("main"));
        org.ok(json!({"action": "view", "repo": "o/p9", "pr": 7}));
        org.ok(json!({"action": "list", "task": "t1"}));
    }
    let calls = org.calls();
    let forms: std::collections::BTreeSet<_> = org.forms().into_iter().collect();
    assert_eq!(
        forms.iter().map(String::as_str).collect::<Vec<_>>(),
        ["create", "edit", "list", "protection", "rules", "view"]
    );
    for c in &calls {
        let args: Vec<&str> = c["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        for a in &args {
            for text in texts {
                assert!(!a.contains(text), "{args:?}");
            }
            for part in a.split(['/', '?', '&']) {
                for gone in ["merge", "graphql", "reviews", "PUT", "DELETE", "ready"] {
                    assert_ne!(part, gone, "{args:?}");
                }
            }
        }
        if c["form"] == json!("view") {
            for f in args.last().unwrap().split(',') {
                assert!(FIELDS.contains(&f), "{f}");
            }
        }
    }
    // The stand-in keeps any call of another form, from every test of this file.
    let other = std::fs::read_to_string(init().join("answers").join("unexpected"));
    assert!(other.is_err(), "calls of another form: {other:?}");
}

#[test]
fn the_skill_names_the_verb_and_no_gh_line_it_replaces() {
    let p = format!(
        "{}/skills/pull-request/SKILL.md",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(p).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(text.contains("mcp__makiba__pull"));
    for action in ["list", "view", "open", "edit"] {
        assert!(
            text.contains(&format!("`action` `{action}`")),
            "skills/pull-request does not say {action}"
        );
    }
    for gone in ["gh pr list", "gh pr view", "gh pr create", "gh pr edit"] {
        assert!(
            !text.contains(gone),
            "skills/pull-request still says {gone}"
        );
    }
}
