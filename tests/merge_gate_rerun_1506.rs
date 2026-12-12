//! Issue 1506: when only the list of the repository's other open pull requests changed while the
//! gate of a merge ran, makibad runs the gate again itself, at most three runs in all, before it
//! refuses. The run that decides judges the new list whole: a refusal or a warning the person was
//! not shown is answered as ever, and a change of anything else is refused at once.
//!
//! The fixture is that of tests/merge_approve.rs (a local origin publishing `refs/pull/<n>/head`,
//! the project's clone, a stand-in `gh` answering from the case's folder, this binary's environment
//! under `human`), with PR 7 of task `t1` as the candidate. The list changes at a moment of the
//! gate's own: while `hook` is in the case's folder, the stand-in's `pr view 7` (one a gate run)
//! first runs this binary's helper mode, which records PR 8 of task `t8`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const OTHER: &str = "dddddddddddddddddddddddddddddddddddddddd";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";

/// A path whose change may add a check over tests/ (the merge order rule).
const CHECK_PATH: &str = "tests/common/check.py";
/// What the gate answers when the list changed under it.
const CHANGED: &str = "the open pull requests of the repository changed while the gate ran";

/// Names the hook file in the helper mode's environment.
const HELPER: &str = "MERGE_RERUN_HELPER";

/// The stand-in for `gh`. The case's folder is named by the repository in the arguments. `pr view
/// <n>` runs the helper mode when `n` is 7 and `hook` is there, prints `view.<n>`, and then lets
/// `next.<n>` (when there is one) be the next answer; the check runs and workflow runs of a commit
/// print `<sha>.check-runs` / `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if [ "$3" = 7 ] && [ -e "$dir/hook" ]; then
    MERGE_RERUN_HELPER="$dir/hook" "$MERGE_RERUN_SELF" helper_mode_records_a_pull_request --exact --test-threads=1 >> "$dir/helper.log" 2>&1
  fi
  cat "$dir/view.$3"
  if [ -e "$dir/next.$3" ]; then mv -f "$dir/next.$3" "$dir/view.$3"; fi
  exit 0
fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            std::env::set_var("MERGE_RERUN_SELF", std::env::current_exe().unwrap());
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

/// One repository's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    base: String,
    /// PR 7's head, which the gate allows.
    head: String,
    /// PR 8's head, published and not yet recorded: its only commit is a test commit.
    head8: String,
}

impl Case {
    fn new(name: &str) -> Case {
        Case::declaring(name, &["tests/test_calc.py"])
    }

    /// PR 7 of task `t1`: a test commit that declares `declared`, which failed CI, then the fix,
    /// which passed it and the diff review. Task `t8` runs; its PR 8 is at the origin and no list
    /// holds it yet.
    fn declaring(name: &str, declared: &[&str]) -> Case {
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
        for task in ["t1", "t8"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            head: String::new(),
            head8: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", BUGGY),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/workflows/ci.yml", "on: push\n"),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "pr8"]);
        c.head8 = c.test_commit(&["tests/test_eight.py"]);
        c.publish(8, &c.head8);
        c.git(&["checkout", "-q", "-b", "pr7", &c.base]);
        c.test_commit(declared);
        c.commit("fix", &[("calc.py", FIXED)]);
        c.head = c.ci_all(7);
        c.reviewed(7, &c.head);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, text).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn test_commit(&self, declared: &[&str]) -> String {
        let trailers: Vec<String> = declared
            .iter()
            .map(|d| format!("Acceptance-Test: {d}"))
            .collect();
        let files: Vec<(&str, &str)> = declared.iter().map(|d| (*d, TEST)).collect();
        self.commit(
            &format!("test: failing test\n\n{}", trailers.join("\n")),
            &files,
        )
    }

    fn view(&self, pr: i64, head: &str) -> String {
        json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
               "baseRefName": "main", "headRefOid": head, "headRefName": format!("pr{pr}")})
        .to_string()
    }

    /// Publish `head` as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        std::fs::write(self.gh.join(format!("view.{pr}")), self.view(pr, head)).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, line: Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) {
        append(&self.db, kind, task, &payload);
    }

    /// Publish HEAD as PR `pr`: every commit of it but its head failed the job `test`, the head
    /// passed it, all on base C. Its head.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.publish(pr, &head);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                       "completed_at": T1, "suite": 1}),
            );
            self.answer(
                sha,
                "runs",
                json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            self.event(
                "ci_completed",
                None,
                json!({"repo": self.repo, "pr": pr, "head_oid": sha,
                       "status": if ok { "passed" } else { "failed" }, "fail_count": 0,
                       "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
            );
        }
        head
    }

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR `pr`.
    fn reviewed(&self, pr: i64, head: &str) {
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
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
            &[&self.repo, &pr, &head, &run],
        );
        t(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            &[
                &makiba::spec::worker_agent_id("t1"),
                &json!({"result": answer}).to_string(),
            ],
        );
    }

    /// In each of the next `times` gate runs, PR 8 is recorded (the first time opened, then at a
    /// newer registration), and `also` (an event kind) is written for PR 7.
    fn change_during(&self, times: u32, also: Option<&str>) {
        let hook = json!({"db": self.db, "repo": self.repo, "head": self.head8, "left": times,
                          "also": also});
        std::fs::write(self.gh.join("hook"), hook.to_string()).unwrap();
    }

    /// The changes `change_during` asked for that are still to come.
    fn changes_left(&self) -> u64 {
        let text = std::fs::read_to_string(self.gh.join("hook")).unwrap();
        let hook: Value = serde_json::from_str(&text).unwrap();
        hook["left"].as_u64().unwrap()
    }

    /// The gate runs since `f` began: the stand-in's `pr view 7` calls.
    fn runs<T>(&self, f: impl FnOnce() -> T) -> (usize, T) {
        let views = || {
            std::fs::read_to_string(self.gh.join("calls"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.starts_with("pr view 7 "))
                .count()
        };
        let before = views();
        let r = f();
        (views() - before, r)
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

    /// The `merge` request of PR 7 by the holder of `key`.
    fn request(&self, key: &str) -> Result<Value, DoorError> {
        self.told_ready(7, &self.head);
        self.door.handle(
            Some(key),
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head}),
            None,
            false,
        )
    }

    /// The open merge entry of PR 7, asked for by the secretary.
    fn pending(&self) -> i64 {
        pending_id(&ok(self.request(&self.secretary)))
    }

    /// What `makiba merge approve <id>` prints, read as the CLI reads it.
    fn printed(&self, id: i64) -> String {
        makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"))
    }

    /// The person's approval of entry `id` with the sum of `printed`.
    fn approve(&self, id: i64, printed: &str) -> Result<Value, DoorError> {
        self.door.handle(
            Some(&self.person),
            "merge",
            json!({"action": "approve", "id": id, "shown": sha256_hex(printed)}),
            None,
            false,
        )
    }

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

    fn attempts(&self) -> Vec<Value> {
        self.events("merge_attempted")
    }

    /// `(status, answered_by)` of pending entry `id`.
    fn entry(&self, id: i64) -> (String, Option<String>) {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT status, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The approval did not land: no attempt, and the entry is still open.
    fn assert_not_landed(&self, id: i64) {
        assert_eq!(self.attempts(), Vec::<Value>::new());
        assert_eq!(self.entry(id).0, "open");
    }

    /// The approval landed: one attempt, by the person, from the entry.
    fn assert_landed(&self, id: i64) {
        let a = self.attempts();
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[0]["pending_id"], json!(id), "{a:?}");
        assert_eq!(a[0]["approved_by"], json!("person"), "{a:?}");
        assert_eq!(
            self.entry(id),
            ("answered".to_string(), Some("person".to_string()))
        );
    }
}

fn append(db: &Path, kind: &str, task: Option<&str>, payload: &Value) {
    let w = StateWriter::open(db).unwrap();
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
}

fn ok(r: Result<Value, DoorError>) -> Value {
    r.unwrap_or_else(|e| panic!("merge: {e:?}"))
}

fn pending_id(v: &Value) -> i64 {
    assert_eq!(v["status"], json!("pending"), "{v}");
    v["pending_id"]
        .as_i64()
        .unwrap_or_else(|| panic!("no pending_id: {v}"))
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap_or_default()
}

/// The helper mode the stand-in runs: with `MERGE_RERUN_HELPER` naming the hook file, it makes one
/// of the changes the file still asks for; without it, it does nothing.
#[test]
fn helper_mode_records_a_pull_request() {
    let Ok(path) = std::env::var(HELPER) else {
        return;
    };
    let mut h: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let left = h["left"].as_u64().unwrap();
    if left == 0 {
        return;
    }
    let db = PathBuf::from(h["db"].as_str().unwrap());
    append(
        &db,
        "pr_opened",
        Some("t8"),
        &json!({"repo": h["repo"], "pr": 8, "head_oid": h["head"]}),
    );
    if let Some(kind) = h["also"].as_str() {
        append(
            &db,
            kind,
            Some("t1"),
            &json!({"repo": h["repo"], "pr": 7, "head": OTHER}),
        );
    }
    h["left"] = json!(left - 1);
    std::fs::write(&path, h.to_string()).unwrap();
}

// ---- the person's approval ---------------------------------------------------------------------

#[test]
fn an_approval_lands_when_the_list_changes_once() {
    let c = Case::new("rerun-once");
    let id = c.pending();
    let text = c.printed(id);
    let gates = c.events("acceptance_gate").len();
    c.change_during(1, None);
    let (runs, r) = c.runs(|| c.approve(id, &text));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(runs, 2);
    c.assert_landed(id);
    // The run that was dropped left no verdict.
    assert_eq!(c.events("acceptance_gate").len(), gates + 1);
}

#[test]
fn an_approval_lands_at_the_third_run_when_the_list_changes_twice() {
    let c = Case::new("rerun-twice");
    let id = c.pending();
    let text = c.printed(id);
    c.change_during(2, None);
    let (runs, r) = c.runs(|| c.approve(id, &text));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(runs, 3);
    c.assert_landed(id);
}

#[test]
fn an_approval_is_refused_after_three_runs_when_the_list_keeps_changing() {
    let c = Case::new("rerun-always");
    let id = c.pending();
    let text = c.printed(id);
    let gates = c.events("acceptance_gate").len();
    c.change_during(50, None);
    let (runs, r) = c.runs(|| c.approve(id, &text));
    let v = ok(r);
    assert_eq!(v["status"], json!("refused"), "{v}");
    assert!(reason(&v).contains(CHANGED), "{v}");
    assert_eq!(runs, 3);
    c.assert_not_landed(id);
    assert_eq!(c.events("acceptance_gate").len(), gates + 1);
}

#[test]
fn a_warning_the_new_list_brings_is_shown_before_the_approval_lands() {
    let c = Case::declaring("rerun-warned", &["tests/test_calc.py", CHECK_PATH]);
    let id = c.pending();
    let text = c.printed(id);
    assert!(!text.contains("#8"), "{text}");
    c.change_during(1, None);
    let (runs, r) = c.runs(|| c.approve(id, &text));
    match r {
        Err(e) if e.kind == ErrorKind::Stale => {}
        other => panic!("not stale: {other:?}"),
    }
    assert_eq!(c.changes_left(), 0);
    assert_eq!(runs, 2);
    c.assert_not_landed(id);
    // The entry shows it now, and the person approves what it shows.
    let now = c.printed(id);
    assert!(now.contains("#8"), "{now}");
    let v = ok(c.approve(id, &now));
    assert_eq!(v["status"], json!("accepted"), "{v}");
    c.assert_landed(id);
}

#[test]
fn a_refusal_of_the_new_run_is_the_answer() {
    let c = Case::new("rerun-refused");
    let id = c.pending();
    let text = c.printed(id);
    // The first run reads PR 7 at its head; the next one reads another head.
    std::fs::write(c.gh.join("next.7"), c.view(7, OTHER)).unwrap();
    c.change_during(1, None);
    let (runs, r) = c.runs(|| c.approve(id, &text));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(v["status"], json!("refused"), "{v}");
    assert!(reason(&v).contains("the PR head is"), "{v}");
    assert_eq!(runs, 2);
    c.assert_not_landed(id);
}

#[test]
fn a_change_of_more_than_the_list_is_refused_at_once() {
    let c = Case::new("rerun-more");
    let id = c.pending();
    let text = c.printed(id);
    c.change_during(1, Some("acceptance_approved"));
    let (runs, r) = c.runs(|| c.approve(id, &text));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(c.events("acceptance_approved").len(), 1);
    assert_eq!(v["status"], json!("refused"), "{v}");
    assert!(reason(&v).contains("changed while the gate ran"), "{v}");
    assert_eq!(runs, 1);
    c.assert_not_landed(id);
}

// ---- the requests ------------------------------------------------------------------------------

#[test]
fn the_persons_request_lands_when_the_list_changes_once() {
    let c = Case::new("rerun-person");
    c.change_during(1, None);
    let (runs, r) = c.runs(|| c.request(&c.person));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(runs, 2);
    assert_eq!(c.attempts().len(), 1);
}

#[test]
fn the_secretarys_request_is_an_entry_when_the_list_changes_once() {
    let c = Case::new("rerun-secretary");
    c.change_during(1, None);
    let (runs, r) = c.runs(|| c.request(&c.secretary));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(c.entry(pending_id(&v)).0, "open");
    assert_eq!(v["warnings"], json!([]), "{v}");
    assert_eq!(runs, 2);
}

#[test]
fn the_secretarys_request_is_judged_on_the_new_list() {
    let c = Case::declaring("rerun-judged", &["tests/test_calc.py", CHECK_PATH]);
    c.change_during(1, None);
    let (runs, r) = c.runs(|| c.request(&c.secretary));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    let text = c.printed(pending_id(&v));
    assert!(text.contains("#8"), "{text}");
    assert!(v["warnings"].to_string().contains("#8"), "{v}");
    assert_eq!(runs, 2);
}

#[test]
fn makibads_own_request_is_an_entry_when_the_list_changes_once() {
    let c = Case::new("rerun-makibad");
    c.event(
        "pr_opened",
        Some("t1"),
        json!({"repo": c.repo, "pr": 7, "head_oid": c.head}),
    );
    c.event(
        "queue_readiness",
        Some("t1"),
        json!({"repo": c.repo, "pr": 7, "head_oid": c.head, "task_id": "t1", "base": "main",
               "base_tip": c.base, "ci_base": c.base, "merge_state": "clean", "verdict": "ready",
               "reason": Value::Null, "own_checks": [], "landings": [], "watched": false,
               "command": Value::Null}),
    );
    // Issue 2078: makibad asks only once the check of the other open tasks' declared tests on
    // the merged tree has ended; here it has, with t8 at PR 8's head (its test commit alone)
    // named unchecked, as that check records it.
    let readiness: i64 = Connection::open(&c.db)
        .unwrap()
        .query_row(
            "SELECT max(id) FROM events WHERE kind = 'queue_readiness'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    c.event(
        "crosscheck_ended",
        Some("t1"),
        json!({"repo": c.repo, "pr": 7, "head_oid": c.head, "waits_on": readiness,
               "landed_through": 0, "base": "main", "base_tip": c.base, "merged": Value::Null,
               "checked": [{"task_id": "t8", "head": c.head8}],
               "tasks": [{"task_id": "t8", "repo": c.repo, "pr": 8, "head": c.head8,
                          "outcome": "unchecked", "why": "only its test commit is pushed"}],
               "took_ms": 0}),
    );
    c.change_during(1, None);
    let auto = json!({"task": "t1", "readiness": Value::Null, "since": T1, "after_ms": 0,
                      "waited_ms": 0});
    let (runs, r) = c.runs(|| c.door.merge_by_makibad(&c.repo, 7, &c.head, auto));
    let v = ok(r);
    assert_eq!(c.changes_left(), 0);
    assert_eq!(c.entry(pending_id(&v)).0, "open");
    assert_eq!(runs, 2);
}
