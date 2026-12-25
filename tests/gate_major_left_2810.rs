//! Issue 2810: under `merge_approval_mode` `acceptance`, a head whose judged diff review left a
//! Major does not land by makibad's request alone. The request makes the person's pending merge
//! entry for that head, whose warning says how many findings are left; the person's one approval of
//! it lands the head, and holds for no other head. A review with only Minors lands as before. The
//! notice of a landing that touches another open task's declared test (Issue 2078) says what
//! makibad will really do with the head.
//!
//! The world is that of `tests/landing_crosscheck_2078.rs`, cut down: a local origin, the
//! project's clone, `gh` a stand-in script, the passes called by the test itself. The other task
//! has only its test commit, so the check names it without running any test.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::crosscheck::Crosscheck;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::Places;
use makiba::daemon::prwatch;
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
/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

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

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One project: pull request 7 of task `p`, told ready with CI passed, and task `c1`'s pull
/// request 11 with its test commit alone.
struct Case {
    tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    head: String,
}

impl Case {
    /// The last diff review of pull request 7's head found `blocker`, `major` and `minor`.
    fn new(name: &str, findings: (i64, i64, i64)) -> Case {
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
        for task in ["p", "c1"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        let url = format!("https://github.com/o/{name}");
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'p-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = 'p'",
                [],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", "A = 1\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: push\n"),
            ],
        );
        let repos = home.join("repos");
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        let clone = repos.join(name);
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let instead = format!("url.{}.insteadOf", c.origin.display());
        git_in(&clone, &["config", &instead, &url]);
        c.git(&["checkout", "-q", "-b", "c1"]);
        let other = c.commit(
            "test: c1\n\nAcceptance-Test: tests/test_c1.py",
            &[("tests/test_c1.py", "def test_c1():\n    assert False\n")],
        );
        c.git(&["update-ref", "refs/pull/11/head", &other]);
        prwatch::register(&c.writer(), "pr_opened", "c1", &c.repo, 11, &other).unwrap();
        c.git(&["checkout", "-q", "-b", "feature", "main"]);
        c.commit(
            "test: p\n\nAcceptance-Test: tests/test_p.py",
            &[("tests/test_p.py", "def test_p():\n    assert True\n")],
        );
        c.commit("The fix", &[("calc.py", "A = 2\n")]);
        c.head = c.publish("pr_opened");
        c.review(findings);
        c.ready();
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn append(&self, kind: &str, payload: Value) {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("p"),
                ..Default::default()
            })
            .unwrap();
    }

    /// HEAD is pull request 7's head: every commit before it failed CI, it passed. Its id.
    fn publish(&self, kind: &str) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        prwatch::register(&self.writer(), kind, "p", &self.repo, 7, &head).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let (conclusion, status) = if sha == head {
                ("success", "passed")
            } else {
                ("failure", "failed")
            };
            let run = json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                             "completed_at": T1, "suite": 1});
            let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
            std::fs::write(
                self.gh.join(format!("{sha}.check-runs")),
                format!("{run}\n"),
            )
            .unwrap();
            std::fs::write(self.gh.join(format!("{sha}.runs")), format!("{made}\n")).unwrap();
            self.append(
                "ci_completed",
                json!({"repo": self.repo, "pr": 7, "head_oid": sha, "status": status,
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        head
    }

    /// A passed diff review of the head with these findings; its text has a line for each Major.
    fn review(&self, findings: (i64, i64, i64)) {
        self.review_in("calc.py", findings);
    }

    fn review_in(&self, file: &str, findings: (i64, i64, i64)) {
        let text: String = (1..=findings.1)
            .map(|i| format!("- [Major] {file}:{i} - wrong - mend\n"))
            .collect();
        self.answer(&format!("[Minor] a word\n{text}"), findings, Value::Null);
    }

    /// The recorded answer of a passed diff review of the head, of an extension's form when
    /// `carried` is not null.
    fn answer(&self, text: &str, (blocker, major, minor): (i64, i64, i64), carried: Value) {
        let mut answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex",
                                "round": 1, "allowed": 3, "head": self.head, "text": text,
                                "findings": {"blocker": blocker, "major": major,
                                             "minor": minor}});
        if !carried.is_null() {
            answer["extension"] = json!({"form": "carried-findings", "carried": carried});
        }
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
    }

    fn ready(&self) {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": self.head, "task_id": "p",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    /// A question of task `p` put to the person. Its id.
    fn question(&self) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             SELECT id, 'question', 'Go on?', '{}', 'escalated' FROM runs WHERE task_id = 'p'",
            [],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// The check of the other task's declared test, run to its end; its one notice.
    fn notice(&self) -> String {
        self.notice_with(|| ())
    }

    /// The same, `during` called while the check runs: after the pass that started it, before the
    /// one that writes its end.
    fn notice_with(&self, during: impl FnOnce()) -> String {
        let places = Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: init().join("repos"),
            settings: self.tmp.path().join("state/settings"),
            state_db: self.db.clone(),
        };
        let mut check = Crosscheck::new(places).every(Duration::ZERO);
        let w = self.writer();
        check.pass(&w).unwrap();
        assert_eq!(self.count("crosscheck_ended"), 0);
        during();
        wait("the check's end", || {
            check.pass(&w).unwrap();
            self.count("crosscheck_ended") > 0
        });
        let landing = format!("Landing {}#7", self.repo);
        let told: Vec<String> = self
            .conn()
            .prepare("SELECT body FROM messages WHERE recipient = 'secretary' ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.contains(&landing))
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        told.into_iter().next().unwrap()
    }

    fn count(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// makibad asks for the head by itself; its request's recorded answer.
    fn makibad_asks(&self) -> Value {
        self.notice();
        let mut m = AutoMerge::new(Arc::clone(&self.door), Duration::ZERO);
        let w = self.writer();
        let sql = "SELECT result_json FROM commands WHERE verb = 'merge' AND actor = 'makibad'";
        let mut answer = None;
        wait("makibad's request", || {
            m.pass(&w).unwrap();
            answer = self
                .conn()
                .query_row(sql, [], |r| r.get::<_, String>(0))
                .ok();
            m.in_flight() == 0 && answer.is_some()
        });
        let answer: Value = serde_json::from_str(&answer.unwrap()).unwrap();
        answer["result"].clone()
    }

    fn merge(&self, key: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn secretary_asks(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        self.merge(&self.secretary, args)
    }

    /// The context and status of pending entry `id`.
    fn entry(&self, id: &Value) -> (Value, String) {
        let (context, status): (String, String) = self
            .conn()
            .query_row(
                "SELECT context_json, status FROM pending WHERE id = ?1 AND kind = 'merge'",
                [id.as_i64().unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        (serde_json::from_str(&context).unwrap(), status)
    }

    /// `v` is a request held for the person: nothing was sent, and its entry for the head says
    /// that `n` Majors are left, and each of them.
    fn assert_held(&self, v: &Value, n: i64) {
        let findings: Vec<String> = (1..=n)
            .map(|i| format!("[Major] calc.py:{i} - wrong - mend"))
            .collect();
        self.assert_left(v, n, &format!(": {}", findings.join("; ")));
    }

    fn assert_left(&self, v: &Value, n: i64, findings: &str) {
        assert_eq!(v["status"], json!("pending"), "{v}");
        assert_eq!(self.count("merge_attempted"), 0, "{v}");
        let (context, status) = self.entry(&v["pending_id"]);
        assert_eq!(status, "open");
        assert_eq!(context["head"], json!(self.head));
        let review: i64 = self
            .conn()
            .query_row(
                "SELECT max(id) FROM commands WHERE verb = 'review'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let line = format!(
            "review of {}: passed by codex but it left {n} finding(s) to fix (review {review}){findings}",
            &self.head[..12]
        );
        assert_eq!(context["warnings"], json!([line]), "{context}");
        assert!(context["text"].as_str().unwrap().contains(&line));
    }
}

#[test]
fn a_major_left_is_held_until_the_persons_one_approval_of_that_head() {
    let c = Case::new("ml-held", (0, 3, 1));
    let v = c.makibad_asks();
    c.assert_held(&v, 3);
    // Asked again, it is the same one entry.
    let again = c.secretary_asks();
    assert_eq!(again["pending_id"], v["pending_id"], "{again}");
    let (context, _) = c.entry(&v["pending_id"]);
    let landed = c.merge(
        &c.person,
        json!({"action": "approve", "id": v["pending_id"], "shown": context["text_sum"]}),
    );
    assert_eq!(landed["status"], json!("accepted"), "{landed}");
    assert_eq!(c.count("merge_attempted"), 1);
    assert_eq!(c.entry(&v["pending_id"]).1, "answered");
}

/// The person approves the entry `v` as first shown, after another answer of the same head was
/// recorded: nothing lands, and the entry, still open, now shows `text`.
fn approved_too_late(c: &Case, v: &Value, answer: impl FnOnce(), text: &str) {
    let shown = c.entry(&v["pending_id"]).0["text_sum"].clone();
    answer();
    let args = json!({"action": "approve", "id": v["pending_id"], "shown": shown});
    let r = c.door.handle(Some(&c.person), "merge", args, None, false);
    assert!(r.is_err(), "{r:?}");
    assert_eq!(c.count("merge_attempted"), 0);
    let (context, status) = c.entry(&v["pending_id"]);
    assert_eq!(status, "open");
    let now = context["text"].as_str().unwrap();
    assert!(now.contains(text), "{now}");
}

#[test]
fn an_approval_of_other_findings_of_the_same_number_lands_nothing() {
    let c = Case::new("ml-other", (0, 1, 0));
    let v = c.secretary_asks();
    c.assert_held(&v, 1);
    let other = || c.review_in("other.py", (0, 1, 0));
    approved_too_late(&c, &v, other, "other.py:1");
}

#[test]
fn an_approval_holds_for_the_whole_answer_however_long_or_unlisted_its_findings() {
    let c = Case::new("ml-long", (0, 0, 0));
    let long = |end: &str| format!("[Major] calc.py:31 - {}{end}", "x".repeat(900));
    let thirty: String = (1..=30)
        .map(|i| format!("[Major] calc.py:{i} - y\n"))
        .collect();
    let many = |end: &str| format!("{thirty}{}\n", long(end));
    c.answer(&many("a"), (0, 31, 0), Value::Null);
    let v = c.secretary_asks();
    let other = || c.answer(&many("b"), (0, 31, 0), Value::Null);
    approved_too_late(&c, &v, other, &long("b"));
    // An answer that counts a Major and lists none.
    let unlisted = || c.answer("One is wrong.", (0, 1, 0), Value::Null);
    unlisted();
    let v = c.secretary_asks();
    let not_listed = ", which its answer does not list";
    c.assert_left(&v, 1, not_listed);
    approved_too_late(&c, &v, unlisted, not_listed);
}

#[test]
fn a_request_asked_again_shows_what_the_newest_review_left() {
    let c = Case::new("ml-again", (0, 1, 0));
    let first = c.secretary_asks();
    c.assert_held(&first, 1);
    c.review((0, 2, 0));
    let again = c.secretary_asks();
    assert_eq!(again["pending_id"], first["pending_id"], "{again}");
    c.assert_held(&again, 2);
}

#[test]
fn a_finding_an_extension_left_unanswered_is_held_and_an_answered_one_is_not() {
    let c = Case::new("ml-open", (0, 0, 0));
    let carried = |verdicts: [&str; 3]| {
        let findings = [
            "[Blocker] a - b - c",
            "[Major] d - e - f",
            "[Major] g - h - i",
        ];
        let of = |i: usize| {
            json!({"name": format!("F{}", i + 1), "finding": findings[i],
                              "verdict": verdicts[i]})
        };
        json!([of(0), of(1), of(2)])
    };
    // An open one the answer repeats is counted once.
    let text = "[Major] d - e - f, still\nFINDINGS: blocker=0 major=1 minor=0";
    c.answer(text, (0, 1, 0), carried(["open", "open", "answered"]));
    let v = c.secretary_asks();
    c.assert_left(&v, 2, ": [Major] d - e - f, still; [Blocker] a - b - c");
    // One with no verdict is held too, and one the answer lists but does not count.
    c.answer("none", (0, 0, 0), carried(["answered", "answered", "none"]));
    c.assert_left(&c.secretary_asks(), 1, ": [Major] g - h - i");
    c.answer(text, (0, 0, 0), carried(["answered", "open", "answered"]));
    c.assert_left(&c.secretary_asks(), 1, ": [Major] d - e - f, still");
    c.answer("all", (0, 0, 0), carried(["answered"; 3]));
    let v = c.secretary_asks();
    assert_eq!(v["status"], json!("accepted"), "{v}");
}

#[test]
fn an_entry_of_one_head_does_not_stand_for_the_next() {
    let mut c = Case::new("ml-next", (0, 1, 0));
    let first = c.secretary_asks();
    c.assert_held(&first, 1);
    c.commit("More", &[("calc.py", "A = 3\n")]);
    c.head = c.publish("fix_pushed");
    c.review((0, 2, 0));
    c.ready();
    let next = c.secretary_asks();
    c.assert_held(&next, 2);
    assert_ne!(next["pending_id"], first["pending_id"]);
    assert_ne!(c.entry(&first["pending_id"]).1, "open");
}

#[test]
fn a_review_carried_over_a_merge_of_the_base_still_holds_the_head() {
    let mut c = Case::new("ml-carried", (0, 1, 0));
    c.git(&["checkout", "-q", "main"]);
    c.base = c.commit("base moves", &[("README", "x\n")]);
    c.git(&["checkout", "-q", "feature"]);
    c.git(&["merge", "-q", "--no-edit", "main"]);
    c.head = c.publish("fix_pushed");
    c.ready();
    let v = c.secretary_asks();
    c.assert_held(&v, 1);
}

#[test]
fn a_review_with_only_minors_lands_as_before() {
    let c = Case::new("ml-minors", (0, 0, 4));
    let v = c.makibad_asks();
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.count("merge_attempted"), 1);
}

const ASKS: &str = "makibad asks for its merge now, unless you hold it (merge action hold)";

#[test]
fn the_notice_says_that_makibad_asks() {
    let told = Case::new("ml-asks", (0, 0, 1)).notice();
    assert!(told.ends_with(&format!("{ASKS}.")), "{told}");
}

#[test]
fn the_notice_names_the_question_that_keeps_makibad_from_asking() {
    let c = Case::new("ml-question", (0, 0, 0));
    let id = c.question();
    let told = c.notice();
    assert!(
        told.ends_with(&format!(
            "makibad does not ask for its merge now, because pending entry {id} of p waits for \
             the person's answer."
        )),
        "{told}"
    );
}

#[test]
fn the_notice_says_that_the_gate_will_refuse_a_blocker_left() {
    let c = Case::new("ml-blocker", (2, 0, 0));
    let told = c.notice();
    assert!(
        told.ends_with(&format!(
            "{ASKS}, and the merge gate will refuse it: review of {}: passed by codex but with 2 \
             blocker(s) found.",
            &c.head[..12]
        )),
        "{told}"
    );
}

#[test]
fn the_notice_says_that_a_major_left_waits_for_the_person() {
    let c = Case::new("ml-major", (0, 2, 0));
    let told = c.notice();
    assert!(
        told.ends_with(&format!(
            "{ASKS}, and it lands only once the person approves its merge entry (makiba merge \
             approve <id>): its diff review left 2 finding(s) to fix."
        )),
        "{told}"
    );
}

/// As the gate judges it: a change of makiba's lists alone, whatever its review, is the person's.
#[test]
fn the_notice_says_that_a_change_of_the_lists_alone_waits_for_the_person() {
    let mut c = Case::new("ml-lists", (0, 0, 0));
    c.git(&["checkout", "-q", "-B", "feature", "main"]);
    c.commit("lists", &[(".makiba/trust-paths", "src/\n")]);
    c.head = c.publish("fix_pushed");
    c.review((1, 0, 0));
    c.ready();
    let told = c.notice();
    assert!(
        told.ends_with(&format!(
            "{ASKS}, and it lands only once the person approves its merge entry (makiba merge \
             approve <id>): review of {}: passed by codex but with 1 blocker(s) found.",
            &c.head[..12]
        )),
        "{told}"
    );
}

#[test]
fn the_notice_says_that_makibad_does_not_ask_under_a_hold() {
    let c = Case::new("ml-hold", (0, 0, 0));
    c.merge(
        &c.secretary,
        json!({"action": "hold", "task": "p", "reason": "another change goes first"}),
    );
    let told = c.notice();
    assert!(
        told.contains("makibad does not ask for its merge now (a hold"),
        "{told}"
    );
}

/// The ask waits for a check of the newest base: another task landed while this one ran.
#[test]
fn the_notice_says_that_the_check_is_due_again_after_a_landing_meanwhile() {
    let c = Case::new("ml-due", (0, 0, 0));
    let told = c.notice_with(|| {
        let w = c.writer();
        w.upsert_run(&RunUpsert {
            task_id: "x",
            project_slug: "ml-due",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "pr_merged",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": c.repo, "pr": 5, "merge_commit": c.base})),
            run_task_id: Some("x"),
            ..Default::default()
        })
        .unwrap();
    });
    assert!(
        told.ends_with("makibad does not ask for its merge now: this check is due again first."),
        "{told}"
    );
}

/// A request that could not be run is made again only after a pause.
#[test]
fn the_notice_says_that_makibad_asks_again_later_for_a_head_asked_for_before() {
    let c = Case::new("ml-retry", (0, 0, 0));
    let args = json!({"action": "request", "repo": c.repo, "pr": 7, "head": c.head});
    let result = json!({"result": {"status": "unavailable"}});
    c.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
             VALUES ('makibad', 'merge', ?1, 'done', ?2,
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [args.to_string(), result.to_string()],
        )
        .unwrap();
    let told = c.notice();
    assert!(
        told.ends_with(
            "makibad asks for its merge again by itself (after a pause, or once its CI has \
             ended), unless you hold it (merge action hold)."
        ),
        "{told}"
    );
}

#[test]
fn the_warnings_have_their_words_in_both_languages() {
    let start =
        "review of 0123456789ab: passed by codex but it left 3 finding(s) to fix (review 57)";
    let listed = format!("{start}: [Major] a {{n}} b");
    let unlisted = format!("{start}, which its answer does not list");
    let lines = [listed.as_str(), unlisted.as_str()];
    let mut parts = json!([{"key": "review_left", "head": "0123456789ab", "reader": "codex",
                            "n": "3", "review": "57", "findings": "[Major] a {n} b"}]);
    let mut second = parts[0].clone();
    second["key"] = json!("review_left_unlisted");
    parts.as_array_mut().unwrap().push(second);
    let ja = makiba::warning_words::lines("ja", &lines, &parts);
    for (ja, en) in ja.iter().zip(lines) {
        assert_ne!(ja, en);
        for v in ["0123456789ab", "codex", "3", "57"] {
            assert!(ja.contains(v), "{v} is not in {ja}");
        }
    }
    assert!(ja[0].contains("[Major] a {n} b"), "{}", ja[0]);
    assert_eq!(makiba::warning_words::lines("en", &lines, &parts), lines);
}
