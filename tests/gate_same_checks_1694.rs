//! Issue 1694: under `merge_approval_mode` `acceptance`, an edit of an everyday test file that
//! another model's diff review of the head found to check the same lands without the person, in
//! any phase.
//!
//! - The gate: allowed with a passed review with no blocker and no major, whose reader is not the
//!   fresh session and whose verdict is `same_checks` true; the reason names the files, the attempt
//!   records them (`same_checks_passed`) and a range task gets no tests stop. Otherwise refused
//!   `tests_edited` as before. The verdict is the newest review's, of this head or carried over a
//!   clean merge of the base.
//! - The review: a diff round of a change that touches a file that held tests asks the reader for
//!   a `SAME-CHECKS:` line, unless the round carries a note or a refactor-only claim.
//! - The brief: a new code task of a project not in phase early is told.
//!
//! No daemon: the door is called in this process on the stand-in base; `gh` and the readers are
//! stand-in scripts. The helpers of the gate are those of `tests/phase_setting_1535.rs`, those of
//! the review those of `tests/review_diff_note.rs`, copied.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
const ONE: &str = "def test_it():\n    assert True\n";
const TWO: &str = "def test_it():\n    assert 1 == 1\n";

/// An existing test the list does not name.
const EVERYDAY: &str = "tests/test_other.py";
/// An existing test helper the list does not name.
const HELPER: &str = "tests/other.py";
/// An existing test the list names.
const LISTED: &str = "tests/test_listed.py";
/// An existing test whose name says it guards safety.
const NAMED: &str = "tests/test_hook_other.py";
const LIST: &str = ".github/trust-paths";

/// What the gate's reason says of the edits it lets through, before their names.
const LET: &str = "the diff review found that these edits of everyday tests check the same: they \
                   go on and are noted: ";
/// How the brief's paragraph opens.
const OPENING: &str = "You need not ask before an edit of an existing everyday test file that \
                       leaves what it checks as it was:";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
"#;

/// The folder the tests of one process share. The environment is set once.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "knowledge", "gh-answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("gh-answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        root
    })
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("SAME_TEST_CHILD").is_ok() {
        assert_eq!(std::env::var(gate::MODE_ENV).as_deref(), Ok(mode));
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("SAME_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} in mode {mode}:\n{text}");
    assert!(text.contains("1 passed"), "{test} did not run:\n{text}");
    false
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_files(top: &Path, files: &[(&str, Option<&str>)]) {
    for (path, content) in files {
        let dest = top.join(path);
        match content {
            None => std::fs::remove_file(&dest).unwrap(),
            Some(text) => {
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, text).unwrap();
            }
        }
    }
}

// ---- the gate ----------------------------------------------------------------------------------

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    base: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let root = root();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = root.join("gh-answers").join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (EVERYDAY, Some(ONE)),
                (HELPER, Some(ONE)),
                (LISTED, Some(ONE)),
                (NAMED, Some(ONE)),
                (LIST, Some("# safety\ntests/test_listed.py\n")),
            ],
        );
        let clone = root.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &root.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        write_files(&self.origin, files);
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn answer_gh(&self, sha: &str, kind: &str, line: &Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn event(&self, kind: &str, payload: &Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    }

    /// CI of `sha`, passed or failed.
    fn ci(&self, sha: &str, ok: bool) {
        let conclusion = if ok { "success" } else { "failure" };
        self.answer_gh(
            sha,
            "check-runs",
            &json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                    "completed_at": T1, "suite": 1}),
        );
        self.answer_gh(
            sha,
            "runs",
            &json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
        );
        self.event(
            "ci_completed",
            &json!({"repo": self.repo, "pr": 7, "head_oid": sha,
                    "status": if ok { "passed" } else { "failed" },
                    "fail_count": 0, "pending_count": 0, "total_checks": 1,
                    "probe_attempts": 1}),
        );
    }

    /// PR 7 now stands at `head`.
    fn publish(&self, head: &str) {
        self.git(&["update-ref", "refs/pull/7/head", head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute("UPDATE pr_watches SET head_oid = ?1 WHERE pr = 7", [head])
            .unwrap();
    }

    /// The test commit, the fix and a commit of `files`; PR 7 whose earlier commits failed CI and
    /// whose head passed, tied to the code task `t1`. No review yet.
    fn pull_request(&self, files: &[(&str, Option<&str>)]) -> String {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
        let head = self.commit("more", files);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            self.ci(sha, sha == head);
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 't1-s1', 'code', 'fake',
                         'b', '/nonexistent', 'verified')",
                [],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                [self.repo.as_str(), head.as_str()],
            )
            .unwrap();
        drop(w);
        self.publish(&head);
        head
    }

    /// A diff review of `head` as the door records one: passed by another model's reader with no
    /// finding and no verdict, with the keys of `over` in place of those.
    fn review(&self, head: &str, over: Value) {
        let mut result = json!({"verdict": "passed", "kind": "diff", "reader": "codex",
            "round": 1, "allowed": 3, "head": head,
            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        for (k, v) in over.as_object().unwrap() {
            result[k] = v.clone();
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": result}).to_string(),
                ],
            )
            .unwrap();
    }

    /// Make `t1` a task of a range of this project approved under acceptance.
    fn in_range(&self) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.name.as_str()],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = 't1'",
                [w.conn().last_insert_rowid()],
            )
            .unwrap();
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    fn gate(&self, head: &str) -> Value {
        self.call(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// Issue 2021: the PR watch's `queue_readiness` `ready` of `head` of PR `pr`, which a merge
    /// request at that head needs.
    fn told_ready(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": pr, "head_oid": head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
    }

    fn request(&self, head: &str) -> Value {
        self.told_ready(7, head);
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The payload of each `merge_attempted`, oldest first.
    fn attempts(&self) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = 'merge_attempted' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The statuses of the `tests` stops makibad wrote.
    fn tests_stops(&self) -> Vec<String> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare(
                "SELECT status FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'tests' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The request is accepted with one attempt that records `paths` as found to check the same.
    fn assert_lands(&self, head: &str, paths: &[&str]) {
        let v = self.request(head);
        assert_eq!(v["status"], json!("accepted"), "{v}");
        let attempts = self.attempts();
        assert_eq!(attempts.len(), 1, "{attempts:?}");
        assert_eq!(
            attempts[0]["same_checks_passed"],
            json!(paths),
            "{attempts:?}"
        );
        assert_eq!(attempts[0]["phase_passed"], Value::Null, "{attempts:?}");
    }

    /// The request is refused with `verdict` and nothing is attempted.
    fn assert_refused(&self, head: &str, verdict: &str) {
        let v = self.request(head);
        assert_eq!(
            (&v["status"], &v["verdict"]),
            (&json!("refused"), &json!(verdict)),
            "{}: {v}",
            self.name
        );
        assert!(self.attempts().is_empty(), "{}: {v}", self.name);
    }
}

fn yes() -> Value {
    json!({"same_checks": true})
}

#[test]
fn an_edit_found_to_check_the_same_lands_while_stable() {
    if !in_mode(
        "acceptance",
        "an_edit_found_to_check_the_same_lands_while_stable",
    ) {
        return;
    }
    let c = Case::new("scland");
    c.in_range();
    let head = c.pull_request(&[(EVERYDAY, Some(TWO))]);
    // A review recorded without the verdict, as an older one is.
    c.review(&head, json!({}));
    let v = c.gate(&head);
    assert_eq!(v["verdict"], json!("tests_edited"), "{v}");
    assert_eq!(c.tests_stops(), ["escalated"]);
    c.review(&head, yes());
    let v = c.gate(&head);
    assert_eq!(v["allow"], json!(true), "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(&format!("{LET}{EVERYDAY}")), "{v}");
    assert_eq!(c.tests_stops(), ["withdrawn"]);
    c.assert_lands(&head, &[EVERYDAY]);
}

#[test]
fn without_every_condition_the_person_is_asked_as_before() {
    if !in_mode(
        "acceptance",
        "without_every_condition_the_person_is_asked_as_before",
    ) {
        return;
    }
    let edit = [(EVERYDAY, Some(TWO))];
    for (name, files, reviews) in [
        ("scnone", &edit[..], vec![json!({})]),
        ("scno", &edit[..], vec![json!({"same_checks": false})]),
        (
            "scfresh",
            &edit[..],
            vec![json!({"same_checks": true, "reader": "fresh-session"})],
        ),
        (
            "scmajor",
            &edit[..],
            vec![json!({"same_checks": true, "findings": {"blocker": 0, "major": 1, "minor": 0}})],
        ),
        ("sclisted", &[(LISTED, Some(TWO))][..], vec![yes()]),
        ("scnamed", &[(NAMED, Some(TWO))][..], vec![yes()]),
        ("scremoved", &[(EVERYDAY, None)][..], vec![yes()]),
        (
            "schelper",
            &[(EVERYDAY, Some(TWO)), (HELPER, Some(TWO))][..],
            vec![yes()],
        ),
        // A newer round without a yes takes an earlier yes back.
        (
            "sclaterno",
            &edit[..],
            vec![yes(), json!({"same_checks": false})],
        ),
        ("sclaterunasked", &edit[..], vec![yes(), json!({})]),
    ] {
        let c = Case::new(name);
        let head = c.pull_request(files);
        for r in reviews {
            c.review(&head, r);
        }
        c.assert_refused(&head, "tests_edited");
    }
    // A newer round that read nothing is no pass, whatever an earlier one said.
    let c = Case::new("scunread");
    let head = c.pull_request(&edit);
    c.review(&head, yes());
    c.review(
        &head,
        json!({"verdict": "not-established", "findings": null}),
    );
    c.assert_refused(&head, "review_missing");
    // A commit after the review that said yes.
    let c = Case::new("scstale");
    let read = c.pull_request(&edit);
    c.review(&read, yes());
    let head = c.commit("after", &[("notes.py", Some("x = 1\n"))]);
    c.ci(&head, true);
    c.publish(&head);
    c.assert_refused(&head, "review_missing");
}

#[test]
fn the_verdict_carries_over_a_clean_merge_of_the_base() {
    if !in_mode(
        "acceptance",
        "the_verdict_carries_over_a_clean_merge_of_the_base",
    ) {
        return;
    }
    let c = Case::new("sccarry");
    let read = c.pull_request(&[(EVERYDAY, Some(TWO))]);
    c.review(&read, yes());
    c.git(&["checkout", "-q", "main"]);
    c.commit("main moves", &[("other.py", Some("y = 2\n"))]);
    c.git(&["checkout", "-q", "feature"]);
    c.git(&["merge", "-q", "--no-ff", "--no-edit", "main"]);
    let head = c.git(&["rev-parse", "HEAD"]);
    c.ci(&head, true);
    c.publish(&head);
    c.assert_lands(&head, &[EVERYDAY]);
}

#[test]
fn under_human_the_verdict_changes_nothing() {
    if !in_mode("human", "under_human_the_verdict_changes_nothing") {
        return;
    }
    let c = Case::new("schuman");
    let head = c.pull_request(&[(EVERYDAY, Some(TWO))]);
    c.review(&head, yes());
    let v = c.request(&head);
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert!(!v.to_string().contains(LET), "{v}");
    assert!(c.attempts().is_empty(), "{v}");
}

// ---- the review --------------------------------------------------------------------------------

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// The other reader: it keeps its last argument (the prompt), reads the diff, and ends with
/// `said` (JSON-escaped lines) and the findings line.
fn reader(path: &Path, said: &str) {
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
printf '%s\n' '{{"type":"item.completed","item":{{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"{said}FINDINGS: blocker=0 major=0 minor=0"}}}}'
"#
    );
    common::exe::write(path, script);
}

struct Org {
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// A code run `task` of a project whose base holds a test, a source file with a unit test, and a
/// source file with none.
fn org(task: &str) -> Org {
    let root = root();
    let project = format!("rv{task}");
    let repo = root.join("repos").join(&project);
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-q", "-b", "main"]);
    write_files(
        &repo,
        &[
            (EVERYDAY, Some(ONE)),
            (
                "src/unit.rs",
                Some("pub fn f() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n"),
            ),
            ("src/plain.rs", Some("pub fn g() {}\n")),
        ],
    );
    git_in(&repo, &["add", "--all"]);
    git_in(&repo, &["commit", "-q", "-m", "first"]);
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers").join(&project).join(task);
    makiba::daemon::run_repo::create(
        &repo,
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &project,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let other = state.join("bin/other/codex");
    let same = state.join("bin/same/claude");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::create_dir_all(same.parent().unwrap()).unwrap();
    reader(&other, "");
    common::exe::write(&same, "#!/bin/sh\nexit 1\n");
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    Org {
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) {
        write_files(&self.worktree, files);
        for (path, _) in files {
            git_in(&self.worktree, &["add", path]);
        }
        git_in(&self.worktree, &["commit", "-q", "-m", msg]);
    }

    /// A diff round whose reader says `said`: its answer and the prompt the reader got.
    fn round(&self, said: &str, note: Option<&str>) -> (Value, String) {
        reader(&self.other, said);
        let mut args = json!({"kind": "diff"});
        if let Some(n) = note {
            args["note"] = json!(n);
        }
        let v = self
            .door
            .handle(Some(&self.worker), "review", args, None, true)
            .unwrap_or_else(|e| panic!("review: {e:?}"));
        assert_eq!(v["verdict"], json!("passed"), "{v}");
        let prompt = std::fs::read_to_string(self.other.with_extension("prompt")).unwrap();
        (v, prompt)
    }
}

#[test]
fn a_diff_round_of_edited_tests_asks_for_the_verdict_and_records_it() {
    for (task, said, same) in [
        ("sv1", r"SAME-CHECKS: yes\n", true),
        (
            "sv2",
            r"SAME-CHECKS: no - the expected value changed\n",
            false,
        ),
        ("sv3", "", false),
        (
            "sv4",
            r"SAME-CHECKS: yes\nSAME-CHECKS: no - or not\n",
            false,
        ),
        ("sv5", r"SAME-CHECKS: yes, mostly\n", false),
    ] {
        let o = org(task);
        o.commit("edit", &[(EVERYDAY, Some(TWO))]);
        let (v, prompt) = o.round(said, None);
        assert!(prompt.contains("SAME-CHECKS: yes"), "{task}: {prompt}");
        assert!(prompt.contains("SAME-CHECKS: no - <why>"), "{task}");
        assert_eq!(v["same_checks"], json!(same), "{task}: {v}");
    }
    // Unit tests in a source file are tests too.
    let o = org("sv6");
    o.commit("edit", &[("src/unit.rs", Some("pub fn f() {}\n"))]);
    let (v, prompt) = o.round(r"SAME-CHECKS: yes\n", None);
    assert!(prompt.contains("SAME-CHECKS:"), "{prompt}");
    assert_eq!(v["same_checks"], json!(true), "{v}");
}

#[test]
fn no_verdict_is_asked_where_the_askers_words_or_no_test_are_there() {
    let refactor = "restructure\n\nRefactor-Only: answer yes";
    for (task, msg, path, note) in [
        (
            "sn1",
            "edit",
            EVERYDAY,
            Some("Say that it checks the same."),
        ),
        ("sn2", refactor, EVERYDAY, None),
        ("sn3", "edit", "src/plain.rs", None),
        ("sn4", "edit", "tests/test_new.py", None),
    ] {
        let o = org(task);
        o.commit(msg, &[(path, Some(TWO))]);
        let (v, prompt) = o.round(r"SAME-CHECKS: yes\n", note);
        assert!(!prompt.contains("SAME-CHECKS"), "{task}: {prompt}");
        assert_eq!(v["same_checks"], Value::Null, "{task}: {v}");
    }
}

// ---- the brief ---------------------------------------------------------------------------------

/// The brief of a one-off dispatch of a code task of a project with a readable list of safety
/// tests, in no phase.
fn brief_of(slug: &str) -> String {
    let clone = root().join("repos").join(slug);
    std::fs::create_dir_all(clone.join(".github")).unwrap();
    git_in(&clone, &["init", "-q"]);
    std::fs::write(clone.join(LIST), "tests/test_listed.py\n").unwrap();
    git_in(&clone, &["add", "."]);
    git_in(&clone, &["commit", "-q", "-m", "base"]);
    git_in(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let args = json!({"kind": "code", "task_id": "t1", "title": "fix", "project": slug,
                      "brief": "Head."});
    door.handle(Some(&secretary), "dispatch", args, None, true)
        .unwrap_or_else(|e| panic!("dispatch refused: {e:?}"));
    Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT brief FROM run_launch", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_new_task_is_told_when_it_need_not_ask() {
    if !in_mode("acceptance", "a_new_task_is_told_when_it_need_not_ask") {
        return;
    }
    let brief = brief_of("scbrief");
    let found: Vec<&str> = brief.lines().filter(|l| l.starts_with(OPENING)).collect();
    assert_eq!(found.len(), 1, "{brief}");
    assert_eq!(brief, format!("Head.\n\n{}\n", found[0]));
    for says in [
        "every case, assertion and expected value that ran before still runs",
        "A changed expected value or word is asked as before",
        "a line above that names the file itself still holds",
        ".github/trust-paths",
        "`merge_`",
        "no Blocker and no Major",
        "the other model's program",
        "without a note",
        "`Refactor-Only`",
        "`SAME-CHECKS: yes`",
        "CI checked the change",
        "no test helper",
        "makibad itself approved your design",
    ] {
        assert!(found[0].contains(says), "{says:?} not said: {}", found[0]);
    }
}

#[test]
fn under_human_no_task_is_told() {
    if !in_mode("human", "under_human_no_task_is_told") {
        return;
    }
    assert_eq!(brief_of("scbriefhuman"), "Head.");
}
