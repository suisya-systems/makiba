//! Issue 2900: a pull request whose own change touches `.github/design-hold` or
//! `.makiba/design-hold` lands only on the person's `makiba merge approve`, whatever else it
//! changes, with a warning that names each such file once, under both modes and in either phase. A
//! change of these lists alone (with Markdown or `docs/`) is such an entry too; beside a test with
//! no test commit, or beside a workflow, it stays refused.
//!
//! The world is that of `tests/phase_setting_1535.rs`, copied (that file keeps its own). Its base
//! names no acceptance check.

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
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

/// Each file, with a word for the names of its cases.
const LISTS: [(&str, &str); 2] = [(".github/design-hold", "gh"), (".makiba/design-hold", "mk")];
const HELD: &str = "src/gate/\n";
const DECLARED: &str = "tests/test_calc.py";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";

/// The warning of makiba's own lists, as the gate words it.
fn warning(file: &str) -> String {
    format!("the pull request changes makiba's own list {file}, which no CI runs")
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

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder and the repositories folder. The environment is set once.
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

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok(mode),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{test} in mode {mode} failed:\n{text}"
    );
    assert!(
        text.contains("1 passed"),
        "{test} did not run in the child:\n{text}"
    );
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

/// A commit of a pull request: its message and the files it writes.
type Commit<'a> = (&'a str, &'a [(&'a str, &'a str)]);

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
}

impl Case {
    fn new(name: &str) -> Case {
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
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
        };
        c.commit(&(
            "base",
            &[
                ("calc.py", "def add(a, b):\n    return a - b\n"),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/workflows/ci.yml", "on: push\n"),
                (".github/trust-paths", "# safety\n"),
            ],
        ));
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
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, (msg, files): &Commit) -> String {
        for (path, text) in *files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, text).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", msg]);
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

    /// PR 7 of `commits`, whose head a diff review passed with no finding.
    fn pull_request(&self, commits: &[Commit]) -> String {
        let shas: Vec<String> = commits.iter().map(|c| self.commit(c)).collect();
        let head = self.open(&shas);
        self.reviewed(&head);
        head
    }

    /// PR 7 of the own commits `shas`, tied to the code task `t1`: CI failed at each but the last,
    /// the head, where it passed. No diff review ran.
    fn open(&self, shas: &[String]) -> String {
        let head = shas.last().unwrap().clone();
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        for sha in shas {
            let ok = *sha == head;
            self.answer_gh(
                sha,
                "check-runs",
                &json!({"app": ACTIONS, "name": "test",
                        "conclusion": if ok { "success" } else { "failure" },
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
        head
    }

    /// A diff review of `head` passed with no finding.
    fn reviewed(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let review = json!({"result": {"verdict": "passed", "kind": "diff", "reader": "codex",
            "round": 1, "allowed": 3, "head": head,
            "findings": {"blocker": 0, "major": 0, "minor": 0}}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [makiba::spec::worker_agent_id("t1"), review.to_string()],
            )
            .unwrap();
    }

    /// `t1` is a task of a range of this project approved under `acceptance`.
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
                "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = 't1'",
                [],
            )
            .unwrap();
    }

    /// The one text column `sql` selects, of every row.
    fn texts(&self, sql: &str) -> Vec<String> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db.prepare(sql).unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// A command; the secretary's merge request alone comes as a tool call.
    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    /// The person sets the project's phase.
    fn set_phase(&self, phase: &str) {
        self.call(
            &self.person,
            "config",
            json!({"action": "set", "key": "phase", "project": self.name, "value": phase}),
        )
        .unwrap_or_else(|e| panic!("config set phase: {e:?}"));
    }

    /// The secretary's merge request of `head`, which the PR watch read as ready.
    fn request(&self, head: &str) -> Value {
        self.event(
            "queue_readiness",
            &json!({"repo": self.repo, "pr": 7, "head_oid": head, "verdict": "ready"}),
        );
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The person's `merge approve` of the entry `v` names, as they were shown it.
    fn approve(&self, v: &Value) -> Value {
        let id = v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"));
        let sum: String = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT json_extract(context_json, '$.text_sum') FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        self.call(
            &self.person,
            "merge",
            json!({"action": "approve", "id": id, "shown": sum}),
        )
        .unwrap_or_else(|e| panic!("merge approve: {e:?}"))
    }

    /// The number of `merge_attempted` events.
    fn attempts(&self) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'merge_attempted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The request of `head` waits for the person with one warning for each of `files`, nothing
    /// is attempted before their approval, and one merge is after it.
    fn lands_only_on_the_approval(&self, head: &str, files: &[&str]) {
        let v = self.request(head);
        let case = &self.name;
        assert_eq!(v["status"], json!("pending"), "{case}: {v}");
        let warnings = v["warnings"].as_array().unwrap_or_else(|| panic!("{v}"));
        for file in files {
            let named = warnings
                .iter()
                .filter(|w| w.as_str().is_some_and(|w| w.contains(file)))
                .collect::<Vec<_>>();
            assert_eq!(named, [&json!(warning(file))], "{case}: {v}");
        }
        assert_eq!(self.attempts(), 0, "{case}: {v}");
        let v = self.approve(&v);
        assert_eq!(v["status"], json!("accepted"), "{case}: {v}");
        assert_eq!(self.attempts(), 1, "{case}: {v}");
    }
}

/// The message of a test commit that declares `paths`.
fn declaring(paths: &[&str]) -> String {
    let lines: Vec<String> = paths
        .iter()
        .map(|p| format!("Acceptance-Test: {p}"))
        .collect();
    format!("test: failing test\n\n{}", lines.join("\n"))
}

#[test]
fn a_list_changed_after_a_passed_test_commit_is_the_persons_entry() {
    if !in_mode(
        "acceptance",
        "a_list_changed_after_a_passed_test_commit_is_the_persons_entry",
    ) {
        return;
    }
    for (file, word) in LISTS {
        for phase in ["stable", "early"] {
            let c = Case::new(&format!("dhafter{word}{phase}"));
            c.set_phase(phase);
            let head = c.pull_request(&[
                (&declaring(&[DECLARED]), &[(DECLARED, TEST)]),
                ("fix", &[("calc.py", FIXED), (file, HELD)]),
            ]);
            c.lands_only_on_the_approval(&head, &[file]);
        }
    }
}

#[test]
fn a_list_declared_in_the_test_commit_is_the_persons_entry() {
    if !in_mode(
        "acceptance",
        "a_list_declared_in_the_test_commit_is_the_persons_entry",
    ) {
        return;
    }
    for (file, word) in LISTS {
        let c = Case::new(&format!("dhin{word}"));
        let head = c.pull_request(&[
            (
                &declaring(&[DECLARED, file]),
                &[(DECLARED, TEST), (file, HELD)],
            ),
            ("fix", &[("calc.py", FIXED)]),
        ]);
        c.lands_only_on_the_approval(&head, &[file]);
    }
}

#[test]
fn a_change_of_the_lists_alone_is_the_persons_entry() {
    if !in_mode(
        "acceptance",
        "a_change_of_the_lists_alone_is_the_persons_entry",
    ) {
        return;
    }
    for (file, word) in LISTS {
        let c = Case::new(&format!("dhalone{word}"));
        let head = c.pull_request(&[("list", &[(file, HELD), ("docs/hold.md", "the list\n")])]);
        c.lands_only_on_the_approval(&head, &[file]);
    }
    // Both at once: each is named, once.
    let c = Case::new("dhaloneboth");
    let [(github, _), (makiba, _)] = LISTS;
    let head = c.pull_request(&[("lists", &[(github, HELD), (makiba, HELD)])]);
    c.lands_only_on_the_approval(&head, &[github, makiba]);
}

#[test]
fn a_list_beside_a_test_or_a_workflow_with_no_test_commit_stays_refused() {
    if !in_mode(
        "acceptance",
        "a_list_beside_a_test_or_a_workflow_with_no_test_commit_stays_refused",
    ) {
        return;
    }
    for (file, word) in LISTS {
        for (other, text, beside) in [
            (DECLARED, TEST, "test"),
            (".github/workflows/ci.yml", "on: pull_request\n", "workflow"),
        ] {
            let c = Case::new(&format!("dhbeside{word}{beside}"));
            let head = c.pull_request(&[("list", &[(file, HELD), (other, text)])]);
            let v = c.request(&head);
            assert_eq!(
                (&v["status"], &v["verdict"]),
                (&json!("refused"), &json!("no_manifest")),
                "{file} beside {other}: {v}"
            );
            // The refusal names the list too.
            assert!(
                v["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains(&warning(file))),
                "{file} beside {other}: {v}"
            );
            assert_eq!(c.attempts(), 0, "{file} beside {other}: {v}");
        }
    }
}

#[test]
fn a_list_one_of_two_merge_bases_lacks_is_named_when_it_is_deleted() {
    if !in_mode(
        "acceptance",
        "a_list_one_of_two_merge_bases_lacks_is_named_when_it_is_deleted",
    ) {
        return;
    }
    let c = Case::new("dhcross");
    let [(github, _), (makiba, _)] = LISTS;
    // The base and the branch each hold a merge of the other's first commit, so both commits are
    // merge bases, and each holds one of the two lists. The head deletes both.
    let ours = c.commit(&("ours", &[(makiba, HELD)]));
    c.git(&["checkout", "-q", "main"]);
    let theirs = c.commit(&("theirs", &[(github, HELD)]));
    c.git(&["merge", "-q", "--no-ff", "-m", "main takes ours", &ours]);
    c.git(&["checkout", "-q", "feature"]);
    let test = c.commit(&(&declaring(&[DECLARED]), &[(DECLARED, TEST)]));
    c.git(&["merge", "-q", "--no-ff", "-m", "take the base", &theirs]);
    let merge = c.git(&["rev-parse", "HEAD"]);
    c.git(&["rm", "-q", github, makiba]);
    let head = c.commit(&("fix", &[("calc.py", FIXED)]));
    let bases = c.git(&["merge-base", "--all", "main", &head]);
    assert_eq!(bases.lines().count(), 2, "{bases}");
    c.open(&[test, merge, head.clone()]);
    c.reviewed(&head);
    c.lands_only_on_the_approval(&head, &[github, makiba]);
}

#[test]
fn an_unread_head_that_changes_a_list_is_the_persons_stop() {
    if !in_mode(
        "acceptance",
        "an_unread_head_that_changes_a_list_is_the_persons_stop",
    ) {
        return;
    }
    for (file, word) in LISTS {
        let c = Case::new(&format!("dhunread{word}"));
        c.in_range();
        let shas = [
            c.commit(&(&declaring(&[DECLARED]), &[(DECLARED, TEST)])),
            c.commit(&("fix", &[("calc.py", FIXED), (file, HELD)])),
        ];
        let head = c.open(&shas);
        let v = c.request(&head);
        assert_eq!(
            (&v["status"], &v["verdict"]),
            (&json!("refused"), &json!("review_missing")),
            "{v}"
        );
        assert_eq!(c.attempts(), 0, "{v}");
        // The person has one stop, which names the list; the worker is not sent back for a round.
        let stops = c.texts(
            "SELECT context_json FROM pending
             WHERE json_extract(context_json, '$.stop_line') = 'gate'",
        );
        assert_eq!(stops.len(), 1, "{stops:?}");
        assert!(stops[0].contains(&warning(file)), "{stops:?}");
        let told = c.texts("SELECT body FROM messages WHERE recipient = 'w-t1'");
        assert!(told.is_empty(), "{told:?}");
    }
}

#[test]
fn under_human_the_entry_names_the_list_too() {
    if !in_mode("human", "under_human_the_entry_names_the_list_too") {
        return;
    }
    for (file, word) in LISTS {
        let c = Case::new(&format!("dhhuman{word}"));
        let head = c.pull_request(&[
            (&declaring(&[DECLARED]), &[(DECLARED, TEST)]),
            ("fix", &[("calc.py", FIXED), (file, HELD)]),
        ]);
        c.lands_only_on_the_approval(&head, &[file]);
        let c = Case::new(&format!("dhhumanalone{word}"));
        let head = c.pull_request(&[("list", &[(file, HELD)])]);
        c.lands_only_on_the_approval(&head, &[file]);
    }
}
