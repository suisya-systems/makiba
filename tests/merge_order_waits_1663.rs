//! Issue 1663: a `merge_order` refusal that passes by itself once the other pull requests land is
//! not asked of the person and does not count toward the two refusals that pause a range; makibad
//! asks for the merge again. Pull requests that hold each other are still the person's, and a
//! change that only deletes a check is not read as one that may add a check.
//!
//! The world is that of `tests/merge_order.rs` (its helpers copied here): the door and makibad's
//! own merge request (`AutoMerge`) run in this process on real git repositories, `gh` is a
//! stand-in script, under `merge_approval_mode` `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`. While the repository's folder
/// holds `down`, every call fails as GitHub does.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  if [ -e "$dir/down" ]; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
if [ -e "$dir/down" ]; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "10");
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

/// One repository's world: an origin with a branch per pull request, the project's clone,
/// `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    person: String,
    base: String,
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
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                ("tools/old_check.py", Some("raise SystemExit(0)\n")),
                ("tests/common/helper.rs", Some("// a helper\n")),
                // makiba's own check paths (Issue 2275).
                (".github/check-paths", Some("tools/\n")),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        git_in(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://github.com/o/{name}"),
            ],
        );
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &format!("https://github.com/o/{name}"),
            ],
        );
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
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
        self.head()
    }

    /// A new branch for PR `pr` from the base, checked out.
    fn branch(&self, pr: i64) {
        self.git(&["checkout", "-q", "-b", &format!("pr{pr}"), &self.base]);
    }

    /// A test commit declaring `declared`, which writes those files and `extra`.
    fn test_commit(&self, declared: &[&str], extra: &[(&str, &str)]) -> String {
        let trailers: Vec<String> = declared
            .iter()
            .map(|d| format!("Acceptance-Test: {d}"))
            .collect();
        let mut files: Vec<(&str, Option<&str>)> =
            declared.iter().map(|d| (*d, Some("// a test\n"))).collect();
        files.extend(extra.iter().map(|(p, t)| (*p, Some(*t))));
        self.commit(
            &format!("test: failing test\n\n{}", trailers.join("\n")),
            &files,
        )
    }

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        self.view(pr, &head);
        head
    }

    fn view(&self, pr: i64, head: &str) {
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap();
    }

    /// CI as the secretary's procedure leaves it: every own commit but the head failed (job
    /// `test`), the head passed; all on base C.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.publish(pr);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            self.answer(
                sha,
                "check-runs",
                &[json!({"app": ACTIONS, "name": "test",
                         "conclusion": if ok { "success" } else { "failure" },
                         "completed_at": T1, "suite": 1})],
            );
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
            );
            if !ok {
                self.ci(pr, "failed", sha);
            }
        }
        self.ci(pr, "passed", &head);
        head
    }

    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.event(
            "ci_completed",
            None,
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// The run of task `task` in `review`, its pull request `pr` recorded at `head`.
    fn run(&self, task: &str, pr: i64, head: &str) {
        let slug = self.repo.trim_start_matches("o/").to_string();
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &slug,
            title: Some("T"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        drop(w);
        self.registered(task, pr, head);
    }

    /// A `pr_opened` of `task`'s run at `head`.
    fn registered(&self, task: &str, pr: i64, head: &str) {
        self.event(
            "pr_opened",
            Some(task),
            json!({"repo": self.repo, "pr": pr, "head_oid": head}),
        );
    }

    /// The code task `task` tied by a watch to PR `pr` at `head`, its last diff review passed at
    /// `head` with no blocker.
    fn reviewed(&self, task: &str, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run, format!("{task}-s1")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id(task),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// A pull request `pr` of task `t<pr>` whose test commit declares `tests/pr<pr>.rs` and whose
    /// fix changes `files` too; CI and the diff review passed at its head. Its head.
    fn pr(&self, pr: i64, files: &[(&str, Option<&str>)]) -> String {
        self.branch(pr);
        self.test_commit(&[&format!("tests/pr{pr}.rs")], &[]);
        let mut fix = vec![("calc.py", Some(FIXED))];
        fix.extend_from_slice(files);
        self.commit("fix", &fix);
        let head = self.ci_all(pr);
        let task = format!("t{pr}");
        self.run(&task, pr, &head);
        self.reviewed(&task, pr, &head);
        self.git(&["update-ref", &format!("refs/heads/makiba/{task}"), &head]);
        head
    }

    /// `pr` whose fix adds a check under `tools/`.
    fn check_pr(&self, pr: i64) -> String {
        self.pr(pr, &[(&format!("tools/check_{pr}.py"), Some("print()\n"))])
    }

    fn merge_at(&self, pr: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "merge",
                json!({"repo": self.repo, "pr": pr, "head": head, "method": "squash"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The person's order: `pr` merges only after `after`.
    fn order(&self, pr: i64, after: i64) {
        self.door
            .handle(
                Some(&self.person),
                "merge",
                json!({"action": "order", "repo": self.repo, "pr": pr, "after_pr": after,
                       "reason": "the person decided that one lands first"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("merge order: {e:?}"));
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn events(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn landed(&self, pr: i64) {
        self.event(
            "pr_merged",
            Some(&format!("t{pr}")),
            json!({"repo": self.repo, "pr": pr, "merge_commit": C}),
        );
    }

    /// A range approved under acceptance that holds `tasks`; its id.
    fn range(&self, tasks: &[i64]) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 5, 9, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.repo.trim_start_matches("o/")],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        for pr in tasks {
            w.conn()
                .execute(
                    "UPDATE runs SET range_id = ?1 WHERE task_id = ?2",
                    rusqlite::params![id, format!("t{pr}")],
                )
                .unwrap();
        }
        id
    }

    fn range_status(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The gate stops makibad wrote that still ask the person.
    fn asked(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM pending WHERE status = 'escalated'
               AND json_extract(context_json, '$.stop_line') = 'gate'",
        )
    }

    /// The PR watch's `queue_readiness` `ready` of `head`.
    fn ready(&self, pr: i64, head: &str) {
        self.event(
            "queue_readiness",
            Some(&format!("t{pr}")),
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "task_id": format!("t{pr}"),
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    /// Issue 2078: the check of the other open tasks' declared tests on the tree `head` of `pr`
    /// would land has ended (`crosscheck_ended`), current through the landings recorded so far
    /// and every other open run's newest head, each passing; makibad asks only after it.
    fn crosscheck_ended(&self, pr: i64, head: &str) {
        let c = self.conn();
        let waits_on: i64 = c
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'queue_readiness'
                   AND json_extract(payload_json, '$.pr') = ?1",
                [pr],
                |r| r.get(0),
            )
            .unwrap();
        let landed = self.count("SELECT coalesce(max(id), 0) FROM events WHERE kind = 'pr_merged'");
        let mut q = c
            .prepare(
                "SELECT r.task_id,
                        (SELECT json_extract(e.payload_json, '$.head_oid') FROM events e
                         WHERE e.run_id = r.id AND e.kind IN ('pr_opened', 'fix_pushed')
                         ORDER BY e.id DESC LIMIT 1)
                 FROM runs r WHERE r.task_id != ?1",
            )
            .unwrap();
        let others: Vec<(String, Option<String>)> = q
            .query_map([format!("t{pr}")], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let checked: Vec<Value> = others
            .iter()
            .filter_map(|(t, h)| Some(json!({"task_id": t, "head": h.as_deref()?})))
            .collect();
        let tasks: Vec<Value> = checked
            .iter()
            .map(|x| json!({"task_id": x["task_id"], "head": x["head"], "outcome": "passes"}))
            .collect();
        self.event(
            "crosscheck_ended",
            Some(&format!("t{pr}")),
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "waits_on": waits_on,
                   "landed_through": landed, "base": "main", "base_tip": self.base,
                   "merged": Value::Null, "checked": checked, "tasks": tasks, "took_ms": 0}),
        );
    }

    /// A pass of makibad's own merge request, then passes until its requests ended.
    fn pass(&self, m: &mut AutoMerge) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        let hang = Instant::now() + Duration::from_secs(120);
        while m.in_flight() > 0 {
            assert!(Instant::now() < hang, "a request did not end");
            std::thread::sleep(Duration::from_millis(10));
            m.pass(&w).unwrap();
        }
    }

    fn auto_merge(&self) -> AutoMerge {
        AutoMerge::new(Arc::clone(&self.door), Duration::ZERO)
    }

    /// PR 314 adds a check and was refused while PR 315 is open; it is ready for the queue. Its
    /// head, with makibad having asked nothing while 315 is open.
    fn waiting(&self) -> String {
        self.pr(315, &[]);
        let head = self.check_pr(314);
        assert_waits(&self.merge_at(314, &head));
        self.ready(314, &head);
        self.pass(&mut self.auto_merge());
        assert_eq!(self.events("merge_auto_requested"), 0, "315 is still open");
        head
    }
}

fn assert_refused(v: &Value) {
    assert_eq!(v["verdict"], json!("merge_order"), "{v}");
    assert_eq!(v["allow"], json!(false), "{v}");
}

fn assert_waits(v: &Value) {
    assert_refused(v);
    assert_eq!(v["waits"], json!(true), "{v}");
}

// ---- 1. a wait that passes by itself is asked of nobody --------------------------------------

#[test]
fn a_wait_that_passes_by_itself_asks_nobody_and_does_not_pause_the_range() {
    let c = Case::new("quiet");
    c.pr(315, &[]);
    let checking = c.check_pr(314);
    let ordered = c.pr(317, &[]);
    c.order(317, 315);
    let range = c.range(&[314, 317]);
    assert_waits(&c.merge_at(314, &checking));
    assert_waits(&c.merge_at(317, &ordered));
    assert_eq!(c.asked(), 0, "neither is asked of the person");
    assert_eq!(c.range_status(range), "active");
}

// ---- 2 to 4. makibad asks again ---------------------------------------------------------------

#[test]
fn makibad_asks_again_once_the_awaited_pull_request_landed() {
    let c = Case::new("again");
    let head = c.waiting();
    c.landed(315);
    c.crosscheck_ended(314, &head);
    let mut m = c.auto_merge();
    c.pass(&mut m);
    assert_eq!(c.events("merge_attempted"), 1);
    c.pass(&mut m);
    assert_eq!(c.events("merge_auto_requested"), 1, "once");
}

#[test]
fn a_head_a_landed_test_has_made_stale_is_not_asked_for_again() {
    let c = Case::new("stale");
    c.waiting();
    c.git(&["checkout", "-q", "main"]);
    c.commit("a test lands", &[("tests/landed.rs", Some("// landed\n"))]);
    c.landed(315);
    c.pass(&mut c.auto_merge());
    assert_eq!(c.events("merge_attempted"), 0);
    assert_eq!(c.events("merge_auto_requested"), 0);
}

#[test]
fn a_failed_read_at_the_second_request_records_nothing_and_is_tried_again() {
    let c = Case::new("down");
    let head = c.waiting();
    c.landed(315);
    c.crosscheck_ended(314, &head);
    let gates = c.events("acceptance_gate");
    std::fs::write(c.gh.join("down"), "").unwrap();
    c.pass(&mut c.auto_merge());
    assert_eq!(c.events("acceptance_gate"), gates);
    assert_eq!(c.events("merge_auto_requested"), 0);
    std::fs::remove_file(c.gh.join("down")).unwrap();
    c.pass(&mut c.auto_merge());
    assert_eq!(c.events("merge_attempted"), 1);
}

// ---- 5 and 6. pull requests that hold each other are the person's ------------------------------

#[test]
fn two_that_may_each_add_a_check_are_asked_of_the_person() {
    let c = Case::new("mutual");
    let one = c.check_pr(314);
    let two = c.check_pr(316);
    let range = c.range(&[314, 316]);
    for (pr, head) in [(314, one), (316, two)] {
        let v = c.merge_at(pr, &head);
        assert_refused(&v);
        assert!(v.get("waits").is_none(), "{v}");
    }
    assert_eq!(c.asked(), 2);
    assert_eq!(c.range_status(range), "paused");
}

#[test]
fn orders_in_a_circle_are_asked_of_the_person() {
    let c = Case::new("circle");
    let one = c.pr(318, &[]);
    c.pr(319, &[]);
    c.pr(320, &[]);
    c.order(318, 319);
    c.order(319, 320);
    c.order(320, 318);
    c.range(&[318]);
    let v = c.merge_at(318, &one);
    assert_refused(&v);
    assert!(v.get("waits").is_none(), "{v}");
    assert_eq!(c.asked(), 1);
}

// ---- 7. a deleted check adds none --------------------------------------------------------------

#[test]
fn a_change_that_only_deletes_a_check_does_not_wait() {
    let c = Case::new("deletes");
    c.pr(315, &[]);
    let head = c.pr(321, &[("tools/old_check.py", None)]);
    let v = c.merge_at(321, &head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
}

#[test]
fn a_change_that_deletes_a_test_helper_still_waits() {
    let c = Case::new("deleteshelper");
    c.pr(315, &[]);
    let head = c.pr(322, &[("tests/common/helper.rs", None)]);
    assert_refused(&c.merge_at(322, &head));
}
