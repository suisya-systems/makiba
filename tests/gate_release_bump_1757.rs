//! Issue 1757: a release pull request that moves the release-version test to the next release,
//! and does nothing else to it, lands under `merge_approval_mode` `acceptance` without the person:
//! RELEASE is the version of Cargo.toml at head, PREVIOUS the RELEASE the test pinned before, the
//! versions move in the test's head block of `//!` lines and its two const lines, and every other
//! line stays byte for byte. Any other change to that file, a version Cargo.toml does not say, or
//! another edited test is asked as before (`tests_edited`).
//!
//! No daemon: the door is called in this process on the stand-in base; `gh` is a stand-in script.
//! The helpers are those of `tests/gate_same_checks_1694.rs`, copied.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const TRAILER: &str = "\n\nAcceptance-Test: tests/release_version.rs";
const ONE: &str = "def test_it():\n    assert True\n";
const TWO: &str = "def test_it():\n    assert 1 == 1\n";

/// An existing everyday test.
const EVERYDAY: &str = "tests/test_other.py";
const LIST: &str = ".github/trust-paths";

/// Cargo.toml at `version`.
fn cargo(version: &str) -> String {
    format!(
        "[package]\nname = \"makiba\"\nversion = \"{version}\"\nedition = \"2024\"\n\n\
         [dependencies]\nserde = {{ version = \"1\" }}\n"
    )
}

/// The release-version test as it stands at release `r` with `p` released before.
fn release(r: &str, p: &str) -> String {
    format!(
        r#"//! The release is v{r}. This pins that version: the crate's and the tag check's answer for
//! v{r} and for the v{p} released before. The next release moves the two constants below.

use std::process::Command;

const RELEASE: &str = "{r}";
const PREVIOUS: &str = "{p}";

#[test]
fn the_crate_says_the_release_version() {{
    assert_eq!(env!("CARGO_PKG_VERSION"), RELEASE);
}}

#[test]
fn the_tag_check_accepts_the_release_and_refuses_the_previous_one() {{
    let check = |tag: &str| Command::new("sh").args(["check-tag.sh", tag]).output().unwrap();
    assert_eq!(check(&format!("v{{RELEASE}}")).status.code(), Some(0));
    assert_eq!(check(&format!("v{{PREVIOUS}}")).status.code(), Some(1));
}}
"#
    )
}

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
    if std::env::var("BUMP_TEST_CHILD").is_ok() {
        assert_eq!(std::env::var(gate::MODE_ENV).as_deref(), Ok(mode));
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("BUMP_TEST_CHILD", "1")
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
                ("Cargo.toml", Some(&cargo("0.5.1"))),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (EVERYDAY, Some(ONE)),
                (gate::RELEASE_TEST, Some(&release("0.5.1", "0.5.0"))),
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

    /// The test commit that declares the release test at `test`, then a commit of `files`; PR 7
    /// whose test commit failed CI and whose head passed, tied to the code task `t1`. No review yet.
    fn pull_request(&self, test: &str, files: &[(&str, Option<&str>)]) -> String {
        self.commit(
            &format!("test: the release moves{TRAILER}"),
            &[(gate::RELEASE_TEST, Some(test))],
        );
        let head = self.commit("bump", files);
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

    /// The request is accepted, nothing is asked and no `tests` stop is written.
    fn assert_lands(&self, head: &str) {
        let v = self.request(head);
        assert_eq!(v["status"], json!("accepted"), "{}: {v}", self.name);
        assert_eq!(self.attempts().len(), 1, "{}: {v}", self.name);
        assert!(self.tests_stops().is_empty(), "{}", self.name);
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

/// A release pull request of `test` and `files` in a range, its head reviewed by another model's
/// reader with no finding and no `same_checks` verdict, in a project not in phase early.
fn release_pr(name: &str, test: &str, files: &[(&str, Option<&str>)]) -> (Case, String) {
    let c = Case::new(name);
    c.in_range();
    let head = c.pull_request(test, files);
    c.review(&head, json!({}));
    (c, head)
}

#[test]
fn the_exact_bump_lands_and_any_other_edit_is_asked() {
    if !in_mode(
        "acceptance",
        "the_exact_bump_lands_and_any_other_edit_is_asked",
    ) {
        return;
    }
    let bump = release("0.5.2", "0.5.1");
    let next = cargo("0.5.2");
    let (c, head) = release_pr("bumpexact", &bump, &[("Cargo.toml", Some(&next))]);
    assert!(gate::release_bump(&c.origin, &c.base, &head));
    let v = c.gate(&head);
    assert_eq!(v["allow"], json!(true), "{v}");
    c.assert_lands(&head);

    // Another existing test edited beside the bump: the person is asked as before.
    let (c, head) = release_pr(
        "bumpother",
        &bump,
        &[("Cargo.toml", Some(&next)), (EVERYDAY, Some(TWO))],
    );
    c.assert_refused(&head, "tests_edited");

    // One assertion changed beside the bump.
    let changed = bump.replace("Some(1));", "Some(2));");
    assert_ne!(changed, bump);
    let (c, head) = release_pr("bumpassert", &changed, &[("Cargo.toml", Some(&next))]);
    c.assert_refused(&head, "tests_edited");

    // RELEASE is not the version of Cargo.toml.
    let (c, head) = release_pr("bumpcargo", &bump, &[("Cargo.toml", Some(&cargo("0.5.3")))]);
    c.assert_refused(&head, "tests_edited");
}

/// Whether `test` at head, with Cargo.toml at `version`, is a release bump of the base's test.
fn bumps(name: &str, test: Option<&str>, version: &str) -> bool {
    let c = Case::new(name);
    let test_file = test.map(|t| (gate::RELEASE_TEST, Some(t)));
    let mut files = vec![("Cargo.toml", Some(cargo(version)))];
    if let Some((p, t)) = test_file {
        files.push((p, t.map(str::to_string)));
    } else {
        files.push((gate::RELEASE_TEST, None));
    }
    let files: Vec<(&str, Option<&str>)> = files.iter().map(|(p, t)| (*p, t.as_deref())).collect();
    let head = c.commit("bump", &files);
    gate::release_bump(&c.origin, &c.base, &head)
}

#[test]
fn only_the_versions_may_move() {
    let bump = release("0.5.2", "0.5.1");
    assert!(bumps("fnexact", Some(&bump), "0.5.2"));
    // PREVIOUS is not the RELEASE pinned before.
    assert!(!bumps("fnkept", Some(&release("0.5.2", "0.5.0")), "0.5.2"));
    assert!(!bumps("fnold", Some(&release("0.5.2", "0.4.0")), "0.5.2"));
    // Nothing moves, or Cargo.toml says another version.
    assert!(!bumps("fnsame", Some(&release("0.5.1", "0.5.0")), "0.5.1"));
    assert!(!bumps("fncargo", Some(&bump), "0.5.3"));
    // A version literal in an assertion moved with the consts.
    let literal = bump.replace(
        "    assert_eq!(env!(\"CARGO_PKG_VERSION\"), RELEASE);",
        "    assert_eq!(env!(\"CARGO_PKG_VERSION\"), \"0.5.2\");",
    );
    assert_ne!(literal, bump);
    assert!(!bumps("fnliteral", Some(&literal), "0.5.2"));
    // Another word of the head block, or a line added.
    assert!(!bumps(
        "fnword",
        Some(&bump.replace("This pins", "This keeps")),
        "0.5.2"
    ));
    assert!(!bumps(
        "fnadded",
        Some(&format!("{bump}// more\n")),
        "0.5.2"
    ));
    // The file deleted at head.
    assert!(!bumps("fndeleted", None, "0.5.2"));
}

#[test]
fn a_version_inside_a_string_or_a_const_after_one_is_no_bump() {
    // A multiline string holding a line `// 0.5.1`, moved with the consts.
    let with_string = |r: &str, p: &str, inner: &str| {
        release(r, p).replace(
            "#[test]\nfn the_crate",
            &format!("const TEXT: &str = \"\n// {inner}\n\";\n\n#[test]\nfn the_crate"),
        )
    };
    let c = Case::new("strbase");
    let base = c.commit(
        "with a string",
        &[(
            gate::RELEASE_TEST,
            Some(&with_string("0.5.1", "0.5.0", "0.5.1")),
        )],
    );
    let head = c.commit(
        "bump",
        &[
            ("Cargo.toml", Some(&cargo("0.5.2"))),
            (
                gate::RELEASE_TEST,
                Some(&with_string("0.5.2", "0.5.1", "0.5.2")),
            ),
        ],
    );
    assert!(!gate::release_bump(&c.origin, &base, &head));
    // The same file with the string left alone is a bump.
    let head = c.commit(
        "bump only",
        &[(
            gate::RELEASE_TEST,
            Some(&with_string("0.5.2", "0.5.1", "0.5.1")),
        )],
    );
    assert!(gate::release_bump(&c.origin, &base, &head));

    // The const lines placed inside a string opened before them.
    let hidden = |r: &str, p: &str| {
        format!(
            "//! v{r}\n\nconst RELEASE: &str= \"{r}\";\nconst PREVIOUS: &str= \"{p}\";\nconst T: &str = \"\nconst RELEASE: &str = \"{r}\";\nconst PREVIOUS: &str = \"{p}\";\n\";\n"
        )
    };
    let c = Case::new("strhidden");
    let base = c.commit(
        "hidden",
        &[(gate::RELEASE_TEST, Some(&hidden("0.5.1", "0.5.0")))],
    );
    let head = c.commit(
        "bump",
        &[
            ("Cargo.toml", Some(&cargo("0.5.2"))),
            (gate::RELEASE_TEST, Some(&hidden("0.5.2", "0.5.1"))),
        ],
    );
    assert!(!gate::release_bump(&c.origin, &base, &head));
}

#[test]
fn a_release_test_turned_into_a_link_is_no_bump() {
    let c = Case::new("lnbase");
    std::fs::write(c.origin.join("target.rs"), release("0.5.2", "0.5.1")).unwrap();
    std::fs::write(c.origin.join("Cargo.toml"), cargo("0.5.2")).unwrap();
    std::fs::remove_file(c.origin.join(gate::RELEASE_TEST)).unwrap();
    std::os::unix::fs::symlink("../target.rs", c.origin.join(gate::RELEASE_TEST)).unwrap();
    c.git(&["add", "--all"]);
    c.git(&["commit", "-q", "-m", "link"]);
    let head = c.git(&["rev-parse", "HEAD"]);
    assert!(!gate::release_bump(&c.origin, &c.base, &head));
}
