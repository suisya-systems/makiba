//! Issue 1445: where the merge gate cannot read which of the test files the base changed after the
//! test commit (Issue 513, `base_helpers`) the declared test loads, it says that the base moved
//! and how many test files changed, in place of their list, and asks the person as before.
//!
//! - The warning is that one line, in the gate's answer and in the pending merge entry; neither
//!   names a path, and the entry's diff stat is its two commits and its sum. The
//!   `acceptance_gate` row keeps the paths. One file is `1 test file`.
//! - The line ends in a sum of the contents: the same files changed again make another line, and
//!   an approval shown the first is refused. A base that moves without them leaves it as it was.
//! - A Rust declared test the gate can read keeps the list Issue 1137 narrows, by path.
//!
//! The fixture is that of `tests/gate_base_helper_shown.rs` (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, a stand-in `gh`, the door with the person's and the
//! secretary's keys), with a JavaScript declared test. What is asserted is the same under either
//! way of approving a landing, so the cases set none.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const T1: &str = "2026-11-30T01:00:00Z";
const ACTIONS: i64 = 15368;
/// The id of the acceptance job at head, whose log the gate reads.
const JOB: i64 = 501;

const BUGGY: &str = "export const add = (a, b) => a - b;\n";
const FIXED: &str = "export const add = (a, b) => a + b;\n";

/// The stand-in for `gh`: the case's folder is named by the repository in the arguments.
/// `pr view <n>` prints `view.<n>`; a job's log is empty; the check runs and workflow runs of a
/// commit print `<sha>.check-runs` / `<sha>.runs`; a GraphQL call prints `read.json`.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
    id=PR_*) name=${a#id=PR_} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  */actions/jobs/*/logs*) exit 0 ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
        }
    });
    HOME.get().unwrap().path().to_path_buf()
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

/// One pull request's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    /// The base the branch started from.
    base: String,
}

impl Case {
    /// The base holds the bug, a workflow, the acceptance check's name and `files`; the branch
    /// `feature` starts from it with the test commit (declaring `path`, holding `test`) and the
    /// fix. The task `t1` is open.
    fn new(name: &str, (path, test): (&str, &str), files: &[(&str, Option<&str>)]) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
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
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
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
            person,
            secretary,
            base: String::new(),
        };
        c.commit(
            "base",
            &[
                ("calc.js", Some(BUGGY)),
                (".github/acceptance-check", Some("acceptance\n")),
                (".github/workflows/ci.yml", Some("name: CI\n")),
            ],
        );
        c.base = c.commit("helpers", files);
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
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
        c.commit(
            &format!("test: failing test\n\nAcceptance-Test: {path}"),
            &[(path, Some(test))],
        );
        c.commit("fix", &[("calc.js", Some(FIXED))]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            match content {
                None => std::fs::remove_file(&dest).unwrap(),
                Some(text) => {
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    std::fs::write(&dest, text).unwrap();
                }
            }
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// A landing on the base (`main`) with `files`; the branch stays where it was. Its id.
    fn land_on_base(&self, files: &[(&str, Option<&str>)]) -> String {
        self.git(&["checkout", "-q", "main"]);
        let id = self.commit("a landing", files);
        self.git(&["checkout", "-q", "feature"]);
        id
    }

    /// Publish the branch as PR 7: the test commit failed `test` and `acceptance`, the head passed
    /// both (the acceptance job at head prints no log); the worker's diff review passed at the head,
    /// and a watch ties the task to the PR. Its head.
    fn publish(&self) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let base_now = self.git(&["rev-parse", "main"]);
        let range = format!("{}..{head}", self.base);
        for (n, sha) in self
            .git(&["rev-list", "--reverse", &range])
            .lines()
            .enumerate()
        {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            let id = if ok { JOB } else { 100 + n as i64 };
            self.answer(
                sha,
                "check-runs",
                &[
                    json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1, "id": id + 1000}),
                    json!({"app": ACTIONS, "name": "acceptance", "conclusion": conclusion, "completed_at": T1, "suite": 1, "id": id}),
                ],
            );
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [base_now]})],
            );
            if !ok {
                self.ci("failed", sha);
            }
        }
        self.ci("passed", &head);
        self.reviewed(&head);
        let read = json!({"data": {"repository": {"pullRequest": {
            "id": format!("PR_{}", self.name), "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null,
        }}}});
        std::fs::write(self.gh.join("read.json"), read.to_string()).unwrap();
        head
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    fn ci(&self, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                                   "fail_count": 0, "pending_count": 0, "total_checks": 2,
                                   "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR 7.
    fn reviewed(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        let t = |sql: &str, p: &[&dyn rusqlite::ToSql]| w.conn().execute(sql, p).unwrap();
        t(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
            &[&run],
        );
        t(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, 7, ?2, ?3)",
            &[&self.repo, &head, &run],
        );
        t(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            &[
                &makiba::spec::worker_agent_id("t1"),
                &json!({"result": answer}).to_string(),
            ],
        );
    }

    /// The door's answer to `gate` for PR 7 at `head`.
    fn gate_at(&self, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": 7, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// The secretary's request to land PR 7 at `head`: the pending entry it waits in.
    fn request(&self, head: &str) -> i64 {
        let v = self
            .door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge request: {e:?}"));
        assert_eq!(v["status"], json!("pending"), "{v}");
        v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"))
    }

    /// What `makiba merge approve <id>` prints, read as the CLI reads it.
    fn printed(&self, id: i64) -> String {
        makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"))
    }

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn last_gate(&self) -> Value {
        self.events("acceptance_gate")
            .pop()
            .expect("no acceptance_gate")
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

const JS: (&str, &str) = (
    "tests/calc.test.js",
    "import { add } from \"../calc.js\";\nif (add(2, 2) !== 4) throw 1;\n",
);
/// Test files the base holds when the test commit is made.
const THREE: [&str; 3] = [
    "tests/a.test.js",
    "tests/data.json",
    "tests/stand-in/host.mjs",
];

const WORDS: &str = "test helpers the base changed after the test commit was made";

/// Each of `paths` holding `text`.
fn holding<'a>(paths: &[&'a str], text: &'a str) -> Vec<(&'a str, Option<&'a str>)> {
    paths.iter().map(|p| (*p, Some(text))).collect()
}

/// PR 7 with a JavaScript declared test; the base changed `paths` after its test commit.
fn after_base_change(name: &str, paths: &[&str]) -> (Case, String) {
    let c = Case::new(name, JS, &holding(&THREE, "1;\n"));
    c.land_on_base(&holding(paths, "2;\n"));
    let head = c.publish();
    (c, head)
}

/// The gate allows with a warning and records `paths`; its answer.
fn asks(c: &Case, head: &str, paths: &[&str]) -> Value {
    let v = c.gate_at(head);
    assert_eq!(
        (&v["verdict"], &v["allow"], &v["warn"]),
        (&json!("passed"), &json!(true), &json!(true)),
        "{v}"
    );
    let e = c.last_gate();
    assert_eq!(e["base_helpers"], json!(paths), "{e}");
    v
}

/// The one warning line about the base's helpers in the text of a merge entry.
fn warning(text: &str) -> String {
    let found: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("Warning: "))
        .filter(|l| l.contains(WORDS))
        .collect();
    assert_eq!(found.len(), 1, "{text}");
    found[0].to_string()
}

/// `line` is the one line for `files` ("3 test files"), whole; the sum it ends in.
fn sum_of(line: &str, files: &str) -> String {
    let start = format!(
        "{WORDS}: the base moved since then and changed {files}, which the declared test may load and was never shown failing with (contents "
    );
    let sum = line
        .strip_prefix(&start)
        .and_then(|l| l.strip_suffix(')'))
        .unwrap_or_else(|| panic!("not the line for {files}: {line}"));
    assert!(
        sum.len() == 32 && sum.chars().all(|c| c.is_ascii_hexdigit()),
        "{line}"
    );
    sum.to_string()
}

#[test]
fn the_number_of_changed_test_files_stands_for_their_list() {
    let (c, head) = after_base_change("bmthree", &THREE);
    let v = asks(&c, &head, &THREE);
    let text = c.printed(c.request(&head));
    let line = warning(&text);
    sum_of(&line, "3 test files");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(&line), "{v}");
    for p in THREE {
        assert!(!v.to_string().contains(p), "{p} in {v}");
        assert!(!text.contains(p), "{p} in {text}");
    }
    // The diff stat: the test commit's parent and the base, and the sum.
    let short = |rev: &str| c.git(&["rev-parse", rev])[..12].to_string();
    let diff: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("Diff: "))
        .collect();
    assert_eq!(
        diff,
        [
            format!("git diff --stat {}..{}:", short(&c.base), short("main")),
            " 3 files changed, 3 insertions(+), 3 deletions(-)".to_string(),
        ],
        "{text}"
    );
}

#[test]
fn one_changed_test_file_is_counted_as_one() {
    let (c, head) = after_base_change("bmone", &THREE[..1]);
    asks(&c, &head, &THREE[..1]);
    let text = c.printed(c.request(&head));
    sum_of(&warning(&text), "1 test file");
    assert!(!text.contains(THREE[0]), "{text}");
}

#[test]
fn the_same_files_changed_again_make_an_approval_stale() {
    let (c, head) = after_base_change("bmagain", &THREE);
    let id = c.request(&head);
    let shown = c.printed(id);
    let first = sum_of(&warning(&shown), "3 test files");

    c.land_on_base(&holding(&THREE[..1], "3;\n"));
    let e = c
        .door
        .handle(
            Some(&c.person),
            "merge",
            json!({"action": "approve", "id": id, "shown": sha256_hex(&shown)}),
            None,
            false,
        )
        .expect_err("an approval of other contents is refused");
    assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
    let now = c.printed(c.request(&head));
    assert_ne!(sum_of(&warning(&now), "3 test files"), first, "{now}");
}

#[test]
fn a_base_that_moves_without_the_files_leaves_the_line() {
    let (c, head) = after_base_change("bmaside", &THREE);
    let reason = |v: &Value| v["reason"].as_str().unwrap().to_string();
    let first = asks(&c, &head, &THREE);
    let line = warning(&c.printed(c.request(&head)));
    sum_of(&line, "3 test files");
    c.land_on_base(&[("README", Some("x\n"))]);
    let second = asks(&c, &head, &THREE);
    assert!(reason(&first).contains(&line), "{first}");
    assert!(reason(&second).contains(&line), "{second}");
}

#[test]
fn a_rust_test_the_gate_can_read_keeps_its_narrowed_list() {
    let (helper, cases) = ("tests/common/mod.rs", "tests/cases.json");
    let c = Case::new(
        "bmrust",
        ("tests/declared.rs", "mod common;\n"),
        &holding(&[helper, cases], "// 1\n"),
    );
    c.land_on_base(&holding(&[helper, cases], "// 2\n"));
    let head = c.publish();
    let v = asks(&c, &head, &[helper]);
    let reason = v["reason"].as_str().unwrap();
    let id = c.git(&["rev-parse", &format!("main:{helper}")]);
    assert!(
        reason.contains(WORDS) && reason.contains(helper) && reason.contains(&id),
        "{v}"
    );
    assert!(!reason.contains("the base moved"), "{v}");
    assert!(!reason.contains(cases), "{v}");
}
