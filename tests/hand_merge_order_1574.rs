//! Issue 1574: a hand-merge request is written also while another pull request must land first, and
//! says what it waits for while that is so.
//!
//! - Outside a range, a refusal that only the person's own merge on GitHub passes writes the
//!   request although a merge order holds; its context names the pull requests waited for
//!   (`after_prs`).
//! - `status` (`pending[].merge.after`), the text of `makiba status` and the row of the screen
//!   model name what has not landed or closed yet, in the screen's words for a merge order; they go
//!   when it has, and the request stays.
//! - An order the person set is named too, once for each pull request or Issue.
//! - A later reading of the same head replaces or clears the list, and so does `merge hand`.
//! - With a pull request the gate could not read, no request is written; a range task keeps its
//!   question.
//!
//! The world is that of `tests/hand_merge_request_1447.rs`, copied here. The mode is `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for the GitHub CLI, as in `tests/hand_merge_request_1447.rs`.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a##*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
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

/// What a pull request of a case holds.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A test commit and its fix: an open pull request with a test commit.
    Plain,
    /// No test commit, and a change of a file under `.github/`: refused as `no_manifest`, and a
    /// check path, which waits for the open pull requests' test commits.
    Check,
}

/// One pending entry.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    id: i64,
    kind: String,
    status: String,
    question: String,
    context: Value,
}

/// One repository's world: an origin, the project's clone, `state.db`, the door, and a range of
/// this project approved under `acceptance`. PR `n` belongs to task `t<n - 6>`.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    state: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    base: String,
    range: i64,
}

fn task(pr: i64) -> String {
    format!("t{}", pr - 6)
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
        w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1, 2]', 2, 5, 'h',
                         'secretary', 'active', 'acceptance', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [name],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            state,
            db,
            door,
            secretary,
            base: String::new(),
            range,
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", BUGGY),
                (".github/workflows/ci.yml", "on: push\n"),
            ],
        );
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

    fn secretary(&self, verb: &str, args: Value) -> Value {
        let r: Result<Value, DoorError> =
            self.door
                .handle(Some(&self.secretary), verb, args, None, false);
        r.unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    /// PR `pr` holding `kind` (of the range when `ranged`), on a branch of its own from the base,
    /// published, at a head whose CI and diff review passed.
    fn pr(&self, pr: i64, kind: Kind, ranged: bool) -> String {
        let task = task(pr);
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        match kind {
            Kind::Plain => {
                self.commit(
                    &format!("test: failing test{TRAILER}"),
                    &[("tests/test_calc.py", TEST)],
                );
                self.commit("fix", &[("calc.py", FIXED)]);
            }
            Kind::Check => {
                // Issue 2331: a change of makiba's lists alone is the person's entry; beside
                // another file under `.github/` it is still refused as `no_manifest`.
                self.commit(
                    "list",
                    &[
                        (".github/trust-paths", "calc.py\n"),
                        (".github/CODEOWNERS", "# owners\n"),
                    ],
                );
            }
        }
        {
            let w = StateWriter::open(&self.db).unwrap();
            w.upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: &self.name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
            let run: i64 = w
                .conn()
                .query_row("SELECT id FROM runs WHERE task_id = ?1", [&task], |r| {
                    r.get(0)
                })
                .unwrap();
            if ranged {
                w.conn()
                    .execute(
                        "UPDATE runs SET range_id = ?1 WHERE id = ?2",
                        [self.range, run],
                    )
                    .unwrap();
            }
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                     VALUES (?1, ?2, 'code', 'fake', 'b', '/nonexistent', 'verified')",
                    rusqlite::params![run, format!("{task}-s1")],
                )
                .unwrap();
        }
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({
            "number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
            "baseRefName": "main", "headRefOid": head, "headRefName": format!("makiba/{task}"),
            "state": "OPEN", "title": "Add a thing", "mergedAt": null, "mergedBy": null,
            "mergeCommit": null,
        });
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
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
            self.append(
                None,
                "ci_completed",
                json!({"repo": self.repo, "pr": pr, "head_oid": sha,
                       "status": if ok { "passed" } else { "failed" },
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        {
            let w = StateWriter::open(&self.db).unwrap();
            prwatch::register(&w, "pr_opened", &task, &self.repo, pr, &head).unwrap();
        }
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id(&task),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
        head
    }

    fn answer(&self, sha: &str, kind: &str, line: Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn append(&self, task: Option<&str>, kind: &str, payload: Value) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: task,
                ..Default::default()
            })
            .unwrap();
    }

    fn landed(&self, pr: i64) {
        self.append(
            Some(&task(pr)),
            "pr_merged",
            json!({"repo": self.repo, "pr": pr, "merge_commit": C}),
        );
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

    /// The secretary's `merge` request for PR `pr` at `head`, refused for no declared test.
    fn refused(&self, pr: i64, head: &str) {
        self.told_ready(pr, head);
        let v = self.secretary(
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": pr, "head": head}),
        );
        assert_eq!(v["allow"], json!(false), "{v}");
        assert_eq!(v["verdict"], json!("no_manifest"), "{v}");
    }

    /// The secretary records the person's order: PR `pr` merges only after `number`.
    fn order(&self, pr: i64, after: &str, number: i64) {
        let mut args = json!({"action": "order", "repo": self.repo, "pr": pr, "reason": "The person said so."});
        args[after] = json!(number);
        self.secretary("merge", args);
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.db).unwrap();
        c.busy_timeout(Duration::from_secs(30)).unwrap();
        c
    }

    fn entries(&self) -> Vec<Entry> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT id, kind, status, question, context_json FROM pending ORDER BY id")
            .unwrap();
        st.query_map([], |r| {
            Ok(Entry {
                id: r.get(0)?,
                kind: r.get(1)?,
                status: r.get(2)?,
                question: r.get(3)?,
                context: serde_json::from_str(&r.get::<_, String>(4)?).unwrap(),
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn hands(&self) -> Vec<Entry> {
        self.entries()
            .into_iter()
            .filter(|e| e.context["hand"] == true)
            .collect()
    }

    /// The one hand-merge request there is, waiting for the person.
    fn one(&self) -> Entry {
        let all = self.hands();
        assert_eq!(all.len(), 1, "{:#?}", self.entries());
        let e = all[0].clone();
        assert_eq!(
            (e.kind.as_str(), e.status.as_str()),
            ("merge", "escalated"),
            "{e:?}"
        );
        e
    }

    /// The pull requests the request's context names, sorted; empty when it names none.
    fn after_prs(&self) -> Vec<i64> {
        let mut prs: Vec<i64> = self.one().context["after_prs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        prs.sort();
        prs
    }

    /// `pending[].merge.after` of the request in `status`, as (after, number, words), sorted; none
    /// when the key is absent.
    fn status_after(&self) -> Option<Vec<(String, i64, String)>> {
        let id = self.one().id;
        let status = makiba::status_local::read(&self.db).unwrap();
        let p = status["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == json!(id))
            .unwrap_or_else(|| panic!("{status}"))
            .clone();
        let mut out: Vec<(String, i64, String)> = p["merge"]
            .get("after")?
            .as_array()
            .expect("a list")
            .iter()
            .map(|a| {
                (
                    a["after"].as_str().unwrap().to_string(),
                    a["number"].as_i64().unwrap(),
                    a["words"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        out.sort();
        Some(out)
    }

    /// What `makiba status` prints.
    fn status_text(&self) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .arg("status")
            .env("MAKIBA_STATE_DIR", &self.state)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The screen model's one row of `hand_merges`, its detail.
    fn detail(&self, lang: &str) -> String {
        let status = makiba::status_local::read(&self.db).unwrap();
        // 2030-01-01: after every time of the case.
        let m = screen::model(&status, 1_893_456_000_000, &Words::new(lang));
        let rows = m["hand_merges"].as_array().expect("hand_merges");
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(m["top"]["needs_you"], json!(1), "{m}");
        rows[0]["row"]["detail"].as_str().unwrap().to_string()
    }

    /// The bodies of the notices to the secretary that name a hand-merge request.
    fn notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT body FROM messages WHERE kind = 'notice' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.starts_with("A hand-merge request"))
            .collect()
    }
}

fn words(lang: &str, key: &str, n: i64) -> String {
    Words::new(lang).get(key).replace("{n}", &n.to_string())
}

fn pr_words(n: i64) -> (String, i64, String) {
    ("pr".to_string(), n, words("en", "pr.order.pr", n))
}

#[test]
fn it_is_written_while_another_pull_request_must_land_first_and_says_so_until_then() {
    let c = Case::new("order-shown");
    c.pr(8, Kind::Plain, false);
    let head = c.pr(7, Kind::Check, false);
    c.refused(7, &head);
    let e = c.one();
    assert_eq!(e.context["cause"], json!("no_test"), "{e:?}");
    assert_eq!(e.context["pr"], json!(7), "{e:?}");
    assert_eq!(c.after_prs(), vec![8]);
    let notices = c.notices();
    assert_eq!(notices.len(), 1, "{notices:#?}");
    assert!(
        notices[0].contains("Not before pull request #8 has landed or closed."),
        "{notices:#?}"
    );

    assert_eq!(c.status_after(), Some(vec![pr_words(8)]));
    let line = format!("    {}\n", words("en", "pr.order.pr", 8));
    let text = c.status_text();
    assert!(text.contains(&line), "{text}");
    for lang in ["en", "ja"] {
        let d = c.detail(lang);
        assert!(d.contains(&words(lang, "pr.order.pr", 8)), "{d}");
    }

    c.landed(8);
    assert_eq!(c.status_after(), None);
    let text = c.status_text();
    assert!(text.contains(&e.question), "{text}");
    assert!(!text.contains(&line), "{text}");
    for lang in ["en", "ja"] {
        let d = c.detail(lang);
        assert!(!d.contains(&words(lang, "pr.order.pr", 8)), "{d}");
    }
    // The request stays: the merge is what closes it.
    assert_eq!(c.one().id, e.id);
}

#[test]
fn an_order_the_person_set_later_is_named_once_until_it_lands() {
    let c = Case::new("order-person");
    c.pr(8, Kind::Plain, false);
    let head = c.pr(7, Kind::Check, false);
    c.refused(7, &head);
    c.order(7, "after_pr", 8);
    c.order(7, "after_pr", 50);
    c.order(7, "after_issue", 332);
    let issue = ("issue".to_string(), 332, words("en", "pr.order.issue", 332));
    assert_eq!(
        c.status_after(),
        Some(vec![issue.clone(), pr_words(8), pr_words(50)])
    );
    let d = c.detail("ja");
    for w in [
        words("ja", "pr.order.pr", 8),
        words("ja", "pr.order.pr", 50),
        words("ja", "pr.order.issue", 332),
    ] {
        assert_eq!(d.matches(&w).count(), 1, "{d}");
    }
    c.append(None, "pr_merged", json!({"repo": c.repo, "pr": 50}));
    assert_eq!(c.status_after(), Some(vec![issue, pr_words(8)]));
}

#[test]
fn a_later_reading_of_the_head_replaces_or_clears_what_it_waits_for() {
    let c = Case::new("order-reread");
    c.pr(8, Kind::Plain, false);
    c.pr(9, Kind::Plain, false);
    let head = c.pr(7, Kind::Check, false);
    c.refused(7, &head);
    let id = c.one().id;
    assert_eq!(c.after_prs(), vec![8, 9]);

    c.landed(9);
    c.refused(7, &head);
    assert_eq!((c.one().id, c.after_prs()), (id, vec![8]));

    c.landed(8);
    c.refused(7, &head);
    assert_eq!((c.one().id, c.after_prs()), (id, vec![]));
    assert!(c.one().context.get("after_prs").is_none());

    c.pr(10, Kind::Plain, false);
    c.refused(7, &head);
    assert_eq!((c.one().id, c.after_prs()), (id, vec![10]));
    c.secretary(
        "merge",
        json!({"action": "hand", "repo": c.repo, "pr": 7, "reason": "Merge it now."}),
    );
    assert_eq!((c.one().id, c.after_prs()), (id, vec![]));
    assert_eq!(c.status_after(), None);
}

#[test]
fn a_pull_request_the_gate_cannot_read_writes_no_request() {
    let c = Case::new("order-unread");
    c.pr(8, Kind::Plain, false);
    // Its head is not published any more: the gate cannot fetch it.
    c.git(&["update-ref", "-d", "refs/pull/8/head"]);
    let head = c.pr(7, Kind::Check, false);
    c.refused(7, &head);
    assert_eq!(c.hands(), vec![], "{:#?}", c.entries());
}

#[test]
fn a_range_task_keeps_its_question() {
    let c = Case::new("order-range");
    c.pr(8, Kind::Plain, false);
    let head = c.pr(7, Kind::Check, true);
    c.refused(7, &head);
    assert_eq!(c.hands(), vec![], "{:#?}", c.entries());
    let lines: Vec<(String, Value)> = c
        .entries()
        .into_iter()
        .map(|e| (e.kind, e.context["stop_line"].clone()))
        .collect();
    assert_eq!(lines, vec![("question".to_string(), json!("gate"))]);
}
