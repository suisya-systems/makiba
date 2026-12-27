//! Issue 2906: a refusal the merge gate made before it checked what the pull request changes cannot
//! be passed. Such a refusal names no changed list and no edited test, because none was looked for:
//! a pass of it would land a change the person was never told of.
//!
//! A task of a range approved under `acceptance`; its pull request changes `.github/trust-paths`,
//! and CI passed at its head. For each kind of such a refusal: the stop says that the gate has not
//! checked the change and offers no `makiba pass`, and the next merge request sends nothing. Once
//! the cause is gone, the gate names the list in a merge entry, and the person's approval lands it.
//! The stop is drawn in place of a merge entry that was open before it, and leaves once the gate
//! reads the pull request and stops only for an edited test.
//!
//! The world is that of `tests/gate_left_behind_2848.rs`, cut down, with the merge act's answers.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::merge::Merge;
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, Role};
use makiba::status_local;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
/// 2030-01-01T00:00:00Z in milliseconds: when the screen is drawn.
const NOW_MS: i64 = 1_893_456_000_000;
const ACTIONS: i64 = 15368;
const MERGE_SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdef0123";
const LIST: &str = ".github/trust-paths";
/// A test the base holds.
const OLD_TEST: &str = "tests/test_calc.py";
/// What the refusal, and so the question put to the person, says.
const UNREAD: &str = "the gate stopped before it checked what the pull request changes";

const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
  *"-X PUT"*) cat "$dir/put.out"; exit 0 ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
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

/// The numbers of the entries in a list of the screen's model.
fn ids(list: &Value) -> Vec<i64> {
    let list = list.as_array().unwrap();
    list.iter().map(|e| e["id"].as_i64().unwrap()).collect()
}

/// Pull request 7 of task `p`: one commit that changes one file, told ready with CI and a diff
/// review passed. Nothing refuses it but what a test puts in the gate's way.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    clone: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    head: String,
}

impl Case {
    /// The pull request adds `LIST`.
    fn new(name: &str) -> Case {
        Case::changing(name, LIST, "src/gate/\n")
    }

    fn changing(name: &str, file: &str, content: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let db = tmp.path().join("state/state.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "p",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = 'p';
                 INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 SELECT project_id, '[1]', 1, 5, 'h', 'secretary', 'active', 'acceptance',
                        'person', strftime('%Y-%m-%dT%H:%M:%fZ','now')
                   FROM runs WHERE task_id = 'p';
                 UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = 'p';",
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            clone: home.join("repos").join(name),
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            head: String::new(),
        };
        c.commit("calc", "calc.py", "A = 1\n");
        c.commit("a test", OLD_TEST, "def test_a():\n    assert 1 == 1\n");
        c.base = c.commit("ci", ".github/workflows/ci.yml", "on: push\n");
        let repos = home.join("repos");
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        c.clone_origin(&url);
        let instead = format!("url.{}.insteadOf", c.origin.display());
        git_in(&c.clone, &["config", &instead, &url]);
        git_in(&c.origin, &["checkout", "-q", "-b", "feature", "main"]);
        c.head = c.commit("The change", file, content);
        c.publish();
        c
    }

    fn commit(&self, msg: &str, path: &str, content: &str) -> String {
        let dest = self.origin.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, content).unwrap();
        git_in(&self.origin, &["add", "--all"]);
        git_in(&self.origin, &["commit", "-q", "-m", msg]);
        git_in(&self.origin, &["rev-parse", "HEAD"])
    }

    /// The URL the project's clone has as its origin.
    fn clone_origin(&self, url: &str) {
        git_in(&self.clone, &["remote", "set-url", "origin", url]);
    }

    /// The URL makibad recorded for the project.
    fn project_url(&self, url: &str) {
        self.conn()
            .execute("UPDATE projects SET origin_url = ?1", [url])
            .unwrap();
    }

    fn pull_ref(&self, at: &str) {
        git_in(&self.origin, &["update-ref", "refs/pull/7/head", at]);
    }

    /// GitHub names `head`, of the head branch `branch`, as pull request 7's.
    fn view(&self, head: &str, branch: &str) {
        let view = json!({"number": 7, "url": format!("https://github.com/{}/pull/7", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": branch});
        self.view_text(&view.to_string());
    }

    fn view_text(&self, text: &str) {
        std::fs::write(self.gh.join("view.7"), text).unwrap();
    }

    /// The head as pull request 7's: recorded, its CI and its diff review passed, told ready, and
    /// GitHub's answers to the merge act.
    fn publish(&self) {
        let head = &self.head;
        self.pull_ref(head);
        self.view(head, "feature");
        let w = StateWriter::open(&self.db).unwrap();
        prwatch::register(&w, "pr_opened", "p", &self.repo, 7, head).unwrap();
        drop(w);
        let run = json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                         "completed_at": T1, "suite": 1});
        let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
        for (kind, line) in [("check-runs", run), ("runs", made)] {
            std::fs::write(self.gh.join(format!("{head}.{kind}")), format!("{line}\n")).unwrap();
        }
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": "passed",
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "p",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id("p"),
                    json!({"result": answer}).to_string(),
                ],
            )
            .unwrap();
        let read = json!({"data": {"repository": {"pullRequest": {
            "id": "PR_7", "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null,
        }}}});
        std::fs::write(self.gh.join("read.json"), read.to_string()).unwrap();
        let body = json!({"sha": MERGE_SHA, "merged": true, "message": "merged"});
        std::fs::write(
            self.gh.join("put.out"),
            format!("HTTP/2.0 200 OK\nContent-Type: application/json\n\n{body}\n"),
        )
        .unwrap();
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("p"),
                ..Default::default()
            })
            .unwrap();
    }

    fn count(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn person(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    /// The secretary's merge request at the head.
    fn request(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn context(&self, id: i64) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// makibad's stops of the pull request that are the person's to answer: number and question.
    fn stops(&self) -> Vec<(i64, String)> {
        let c = self.conn();
        let mut st = c
            .prepare(
                "SELECT id, question FROM pending WHERE status = 'escalated'
                   AND json_extract(context_json, '$.stop_line') IN ('gate', 'tests')
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The one such stop.
    fn stop(&self) -> (i64, String) {
        let mut all = self.stops();
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    /// The case of the entry `id`, and the numbers of the questions and of the merges the screen
    /// draws.
    fn drawn(&self, id: i64) -> (Value, Vec<i64>, Vec<i64>) {
        let status = status_local::read(&self.db).unwrap();
        let entries = status["pending"].as_array().unwrap();
        let entry = entries.iter().find(|e| e["id"] == json!(id)).unwrap();
        let model = screen::model(&status, NOW_MS, &Words::new("en"));
        (
            entry["plain"]["fixed"]["case"].clone(),
            ids(&model["answers"]["entries"]),
            ids(&model["merges"]),
        )
    }

    /// The entry `id` has the words of its own case in the conversation language `lang`.
    fn in_words(&self, id: i64, lang: &str) {
        self.append(
            "config_set",
            json!({"project": "", "key": "conversation_language", "value": lang}),
        );
        let status = status_local::read(&self.db).unwrap();
        let entries = status["pending"].as_array().unwrap();
        let entry = entries.iter().find(|e| e["id"] == json!(id)).unwrap();
        let plain = &entry["plain"];
        assert_eq!(plain["fixed"]["case"], json!("gate_unread"), "{entry}");
        let pr = format!("{}#7", self.repo);
        let values = [("id", id.to_string()), ("pr", pr)];
        for part in ["question", "if_yes", "if_no"] {
            let text = Words::new(lang).fill(&format!("own.gate_unread.{part}"), &values);
            assert!(!text.starts_with("own."), "{text}");
            assert_eq!(plain[part], json!(text), "{lang} {part}");
        }
    }

    /// makibad's merge pass, until every attempt has its outcome.
    fn run_passes(&self) {
        let mut m = Merge::new();
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let ended = || {
            [
                "merge_done",
                "merge_failed",
                "merge_unknown",
                "merge_enqueued",
            ]
            .iter()
            .map(|k| self.count(k))
            .sum::<i64>()
        };
        loop {
            m.pass(&w).unwrap();
            if ended() >= self.count("merge_attempted") {
                break;
            }
            assert!(Instant::now() < deadline, "no outcome within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The gate refuses the head for `why` before it checked the change; the person's `makiba pass`,
/// where the stop takes one, lands nothing. Then `mend` takes the cause away, and the person is told
/// of the list before the head lands.
fn no_pass(c: &Case, why: &str, mend: impl Fn(&Case)) {
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(why), "{v}");
    assert!(!reason.contains(LIST), "{v}");

    let (id, question) = c.stop();
    let context = c.context(id);
    let shown = context["pass"]["case_sum"].clone();
    let shown = if shown.is_null() { json!("") } else { shown };
    let passed = c.person("pass", json!({"id": id, "shown": shown}));
    let again = c.request();
    c.run_passes();
    assert_eq!(
        (c.count("merge_attempted"), c.count("merge_done")),
        (0, 0),
        "attempts and landings of a change the person was not told of; {question} -> {again}"
    );
    assert_eq!(again["status"], json!("refused"), "{again}");
    assert!(passed.is_err(), "{passed:?}");
    assert_eq!(c.count("stop_passed"), 0);

    assert!(question.contains(UNREAD), "{question}");
    assert!(question.contains(why), "{question}");
    assert!(context["pass"].is_null(), "{context}");
    assert!(
        !context["if_yes"].as_str().unwrap().contains("makiba pass"),
        "{context}"
    );
    assert_eq!(c.stop().0, id, "the same question stands");
    for lang in ["en", "ja"] {
        c.in_words(id, lang);
    }

    mend(c);
    let v = c.request();
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert_eq!(c.count("merge_attempted"), 0);
    let entry = v["pending_id"].as_i64().unwrap();
    let context = c.context(entry);
    let warnings = context["warnings"].to_string();
    assert!(warnings.contains(LIST), "{context}");
    let v = c
        .person(
            "merge",
            json!({"action": "approve", "id": entry, "shown": context["text_sum"]}),
        )
        .unwrap();
    assert_eq!(v["status"], json!("accepted"), "{v}");
    c.run_passes();
    assert_eq!(c.count("merge_done"), 1);
}

fn mend_view(c: &Case) {
    c.view(&c.head, "feature");
}

#[test]
fn githubs_view_that_is_no_json_takes_no_pass() {
    let c = Case::new("unp-nojson");
    c.view_text("not json\n");
    no_pass(&c, "gh pr view answered no JSON", mend_view);
}

#[test]
fn githubs_view_that_lacks_a_field_takes_no_pass() {
    let c = Case::new("unp-field");
    c.view_text("{\"number\": 7}\n");
    no_pass(&c, "gh pr view answered {", mend_view);
}

#[test]
fn a_moved_head_takes_no_pass() {
    let c = Case::new("unp-moved");
    c.view(C, "feature");
    no_pass(&c, "the PR head is", mend_view);
}

#[test]
fn a_repository_no_project_holds_takes_no_pass() {
    let c = Case::new("unp-noclone");
    let other = "https://github.com/o/other";
    c.project_url(other);
    c.clone_origin(other);
    no_pass(&c, "no project's repository in", |c| {
        let url = format!("https://github.com/{}", c.repo);
        c.project_url(&url);
        c.clone_origin(&url);
    });
}

#[test]
fn a_clone_of_another_repository_takes_no_pass() {
    let c = Case::new("unp-origin");
    c.clone_origin("https://github.com/o/other");
    no_pass(&c, "the gate fetches only through an origin", |c| {
        c.clone_origin(&format!("https://github.com/{}", c.repo));
    });
}

/// The pull ref lags, and the head branch is not at origin (a fork's), so nothing confirms the head.
#[test]
fn a_lagging_pull_ref_takes_no_pass() {
    let c = Case::new("unp-lag");
    c.pull_ref(&c.base);
    c.view(&c.head, "elsewhere");
    no_pass(&c, "at origin's pull ref", |c| {
        c.pull_ref(&c.head);
        mend_view(c);
    });
}

/// The merge entry was open before the refusal: the person sees the refusal, not the entry.
#[test]
fn the_refusal_is_drawn_in_place_of_an_open_merge_entry() {
    let c = Case::new("unp-rank");
    let v = c.request();
    assert_eq!(v["status"], json!("pending"), "{v}");
    let entry = v["pending_id"].as_i64().unwrap();
    assert_eq!(c.drawn(entry).2, [entry]);

    c.view_text("not json\n");
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let (id, _) = c.stop();
    let context = c.context(id);
    assert!(context["pass"].is_null(), "{context}");
    assert_eq!(c.drawn(id), (json!("gate_unread"), vec![id], vec![]));
}

/// Once the gate reads the pull request and stops only for the edited test, that is the question
/// the person sees.
#[test]
fn a_stop_for_an_edited_test_takes_the_refusals_place() {
    let c = Case::changing("unp-tests", OLD_TEST, "def test_a():\n    assert 2 == 2\n");
    c.view_text("not json\n");
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let (unread, _) = c.stop();

    mend_view(&c);
    let v = c.request();
    assert_eq!(v["status"], json!("refused"), "{v}");
    let stops = c.stops();
    let (tests, question) = stops.last().unwrap();
    assert!(question.contains(OLD_TEST), "{question}");
    assert_eq!(stops.len(), 1, "the refusal still stands: {stops:?}");
    assert_eq!(c.context(unread)["withdrawn_by"], json!("makibad"));
    assert_eq!(c.drawn(*tests), (json!("tests"), vec![*tests], vec![]));
}
