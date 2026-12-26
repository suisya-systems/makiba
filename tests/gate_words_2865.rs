//! Issue 2865: what a refusal of the merge gate asks the person, and what its question says.
//!
//! - A refusal that is only to be asked again (the state changed while the gate judged) asks
//!   nobody: no entry, an open question withdrawn, no count toward the pause of the range. The
//!   answer, its record and the notices say to ask again, and name what the newest review left.
//! - A refusal the person may pass says whether their approval follows the pass, in its reason,
//!   which the pass is bound to, and in its words; a hand-merge request says so too.
//! - The question of a refusal no pass lets by follows the gate's newest reason.
//!
//! The world is that of `tests/gate_left_race_2848.rs`, for more than one pull request and kind of
//! change, with the CI answers of `tests/unfinished_run_asks_nobody_2657.rs`. While `hook` is in
//! the case's folder, the stand-in's `pr view` first runs this binary's helper mode, which records
//! a review round: it ends while the gate runs.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::{gate, prwatch};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::pending::PendingContext;
use makiba::screen::{self, Words};
use makiba::spec::Role;
use makiba::{status_local, stop_pass};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// 2030-01-01T00:00:00Z in milliseconds: after every time of a case.
const NOW_MS: i64 = 1_893_456_000_000;

const MAJOR: &str = "[Major] a:1 - a finding - a fix";
const BLOCKER: &str = "[Blocker] b:2 - it is wrong - another fix";
const CHANGED: &str = "the PR's task or its reviews changed while the gate ran; ask again";
/// What the reason of a refusal the person may pass says of the step after the pass.
const APPROVAL: &str = "if the person passes this refusal, the head waits for their approval of \
                        its merge entry, unless an approval they gave before covers it";
const THROUGH: &str =
    "if the person passes this refusal, the next merge request at this head goes through";
const AGAIN: &str = "The state changed while the gate judged it, so nothing is settled";

/// Names the hook file in the helper mode's environment.
const HELPER: &str = "GATE_WORDS_HELPER";

const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""; ep=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) ep=$a; r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
d="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if [ -e "$d/hook" ]; then
    mv -f "$d/hook" "$d/hooked"
    GATE_WORDS_HELPER="$d/hooked" "$GATE_WORDS_SELF" helper_mode_records_an_answer --exact --test-threads=1 >> "$d/helper.log" 2>&1
  fi
  cat "$d/view.$3"; exit 0
fi
case "$ep" in
  */actions/jobs/*/logs) id=${ep#*/actions/jobs/}; cat "$d/log.${id%%/*}"; exit 0 ;;
  *check-runs?filter=all*) kind=checks ;;
  *check-runs*) kind=surface ;;
  */status*) kind=status ;;
  *event=pull_request*) kind=runs ;;
  */actions/runs*) kind=going ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
case "$ep" in
  */commits/*) sha=${ep#*/commits/}; sha=${sha%%/*} ;;
  *) sha=${ep#*head_sha=}; sha=${sha%%&*} ;;
esac
if [ -e "$d/$sha.$kind" ]; then cat "$d/$sha.$kind"; fi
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
            std::env::set_var("GATE_WORDS_SELF", std::env::current_exe().unwrap());
            std::env::set_var(gate::READ_WAIT_ENV, "0");
            std::env::remove_var(auto_merge::AFTER_ENV);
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

fn append(db: &Path, task: &str, kind: &str, payload: &Value) -> i64 {
    StateWriter::open(db)
        .unwrap()
        .append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap()
}

/// A diff round of `head` with its start and its end: passed when it has `lines`, the findings it
/// left, and not established without.
fn record(db: &Path, task: &str, base: &str, head: &str, lines: Option<&[&str]>) {
    let verdict = lines.map_or("not-established", |_| "passed");
    let start = append(
        db,
        task,
        "codex_round_started",
        &json!({"task": task, "mode": "diff", "round": 1, "allowed": 3, "base": base,
                "head": head, "ended_recorded": true}),
    );
    append(
        db,
        task,
        "codex_round_ended",
        &json!({"task": task, "mode": "diff", "round": 1, "head": head, "started": start,
                "verdict": verdict, "counted": true}),
    );
    let mut answer = json!({"result": {
        "verdict": verdict, "kind": "diff", "reader": "codex", "round": 1, "allowed": 3,
        "head": head, "started": start}});
    if let Some(lines) = lines {
        let count = |k: &str| lines.iter().filter(|l| l.starts_with(k)).count();
        answer["result"]["text"] = json!(lines.join("\n"));
        answer["result"]["findings"] =
            json!({"blocker": count("[Blocker]"), "major": count("[Major]"), "minor": 0});
    } else {
        answer["result"]["reason"] = json!("the reader stopped");
    }
    Connection::open(db)
        .unwrap()
        .execute(
            "INSERT INTO commands (actor, verb, status, result_json)
             VALUES (?1, 'review', 'done', ?2)",
            [makiba::spec::worker_agent_id(task), answer.to_string()],
        )
        .unwrap();
}

/// The helper mode the stand-in runs: with `GATE_WORDS_HELPER` naming the hook file, it records
/// the round that file tells of. Without, it is no test of its own.
#[test]
fn helper_mode_records_an_answer() {
    let Some(file) = std::env::var_os(HELPER) else {
        return;
    };
    let hook: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let text = |k: &str| hook[k].as_str().unwrap().to_string();
    let lines: Vec<&str> = hook["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    record(
        Path::new(&text("db")),
        &text("task"),
        &text("base"),
        &text("head"),
        Some(&lines),
    );
}

/// What a pull request changes.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Tests alone, which need no test commit: only the review can refuse it.
    Tests,
    /// Code with no declared test.
    NoTest,
    /// Code with its declared test, and a protected path.
    Protected,
    /// Code, and an edit of its declared test: the acceptance check alone failed, approvably.
    EditsDeclared,
}

/// One project and its range approved under `acceptance`; the mode is `acceptance` too.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
}

/// Pull request `pr` of task `t<pr>` at `head`.
struct Pr {
    pr: i64,
    task: String,
    head: String,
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
        let db = tmp.path().join("state/state.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let url = format!("https://github.com/o/{name}");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(name, None, Some(&url)).unwrap();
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
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            name: name.to_string(),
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
                ("calc.py", "A = 1\n"),
                ("notes.txt", "one\n"),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
            ],
        );
        let repos = home.join("repos");
        assert!(
            !repos.join(name).exists(),
            "the case name {name} is used twice"
        );
        git_in(&repos, &["clone", "-q", c.origin.to_str().unwrap(), name]);
        let clone = repos.join(name);
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        let instead = format!("url.{}.insteadOf", c.origin.display());
        git_in(&clone, &["config", &instead, &url]);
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
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Pull request `pr` of a new task of the range, told ready, its CI at the head ended.
    fn pr(&self, pr: i64, kind: Kind) -> Pr {
        self.git(&["checkout", "-q", "-B", &format!("b{pr}"), &self.base]);
        let test = format!("tests/test_{pr}.py");
        let declared = || {
            let msg = format!("test\n\nAcceptance-Test: {test}");
            self.commit(&msg, &[(&test, "def test_a():\n    assert False\n")]);
        };
        let content = format!("A = {pr}\n");
        match kind {
            Kind::Tests => {
                self.commit("a test", &[(&test, "def test_a():\n    assert True\n")]);
            }
            Kind::NoTest => {
                self.commit("the change", &[("calc.py", &content)]);
            }
            Kind::Protected => {
                declared();
                let toml = "[project]\nname = 'y'\n";
                self.commit(
                    "the change",
                    &[("calc.py", &content), ("pyproject.toml", toml)],
                );
            }
            Kind::EditsDeclared => {
                declared();
                let edited = "def test_a():\n    assert True\n";
                self.commit("the change", &[("calc.py", &content), (&test, edited)]);
            }
        }
        let task = format!("t{pr}");
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: &self.name,
            title: Some("T"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = ?1",
                [&task],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, ?1 || '-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
                   FROM runs WHERE task_id = ?1",
                [&task],
            )
            .unwrap();
        drop(w);
        self.publish(pr, &task, kind == Kind::EditsDeclared)
    }

    /// The checked-out commit is the head of pull request `pr`: its CI ended there, passed, or
    /// failed in the acceptance check alone.
    fn publish(&self, pr: i64, task: &str, acceptance_failed: bool) -> Pr {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head,
                          "headRefName": format!("makiba/{task}")});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        let w = StateWriter::open(&self.db).unwrap();
        prwatch::register(&w, "pr_opened", task, &self.repo, pr, &head).unwrap();
        drop(w);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head && !acceptance_failed;
            let conclusion = if ok { "success" } else { "failure" };
            self.gh_line(
                sha,
                "checks",
                json!({"app": ACTIONS, "name": "acceptance", "conclusion": conclusion,
                       "completed_at": T1, "suite": 1, "id": 501}),
            );
            self.gh_line(
                sha,
                "surface",
                json!({"name": "acceptance", "status": "completed", "conclusion": conclusion,
                       "id": 501, "app": "github-actions"}),
            );
            self.gh_line(
                sha,
                "runs",
                json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
            );
            self.gh_line(sha, "going", json!({"status": "completed"}));
            let p = Pr {
                pr,
                task: task.to_string(),
                head: sha.to_string(),
            };
            self.ci(&p, if ok { "passed" } else { "failed" });
        }
        let log = format!(
            "2026-11-05T01:00:00.0000000Z acceptance-check: approvable changed tests/test_{pr}.py\n"
        );
        std::fs::write(self.gh.join("log.501"), log).unwrap();
        self.conn()
            .execute("UPDATE pr_watches SET status = 'completed'", [])
            .unwrap();
        if acceptance_failed {
            append(
                &self.db,
                task,
                "acceptance_approvable",
                &json!({"repo": self.repo, "pr": pr, "head_oid": head}),
            );
        }
        append(
            &self.db,
            task,
            "queue_readiness",
            &json!({"repo": self.repo, "pr": pr, "head_oid": head, "task_id": task,
                    "base": "main", "base_tip": self.base, "ci_base": self.base,
                    "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                    "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
        Pr {
            pr,
            task: task.to_string(),
            head,
        }
    }

    fn gh_line(&self, sha: &str, kind: &str, line: Value) {
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
    }

    fn ci(&self, p: &Pr, status: &str) {
        append(
            &self.db,
            &p.task,
            "ci_completed",
            &json!({"repo": self.repo, "pr": p.pr, "head_oid": p.head, "status": status,
                    "fail_count": i32::from(status == "failed"), "pending_count": 0,
                    "total_checks": 1, "probe_attempts": 1}),
        );
    }

    fn approval_mode(&self, mode: &str) {
        self.set("merge_approval_mode", &self.name, mode);
    }

    fn set(&self, key: &str, project: &str, value: &str) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind: "config_set",
                actor: Some("person"),
                payload: Some(&json!({"project": project, "key": key, "value": value})),
                ..Default::default()
            })
            .unwrap();
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// A passed round of the head that found `lines`.
    fn round(&self, p: &Pr, lines: &[&str]) {
        record(&self.db, &p.task, &self.base, &p.head, Some(lines));
    }

    /// A round of the head whose reader gave no answer.
    fn not_established(&self, p: &Pr) {
        record(&self.db, &p.task, &self.base, &p.head, None);
    }

    /// A round of the head that finds `lines` ends while the gate runs next.
    fn ends_during(&self, p: &Pr, lines: &[&str]) {
        let hook = json!({"db": self.db, "task": p.task, "base": self.base, "head": p.head,
                          "lines": lines});
        std::fs::write(self.gh.join("hook"), hook.to_string()).unwrap();
    }

    fn request(&self, p: &Pr) -> Value {
        self.request_by(p, "squash")
    }

    fn request_by(&self, p: &Pr, method: &str) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": p.pr, "head": p.head,
                          "method": method});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The secretary's request, which the gate refuses: its reason. The answer and the record say
    /// to ask again only when `again`, and then the record's reason is the whole one.
    fn refused(&self, p: &Pr, again: bool) -> String {
        let v = self.request(p);
        assert_eq!(v["status"], json!("refused"), "{v}");
        let recorded = self.events("acceptance_gate").pop().unwrap();
        for of in [&v, &recorded] {
            assert_eq!(of["ask_again"] == json!(true), again, "{of}");
        }
        let reason = v["reason"].as_str().unwrap().to_string();
        assert_eq!(reason.contains(CHANGED), again, "{reason}");
        if again {
            assert_eq!(recorded["reason"], v["reason"]);
        }
        reason
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The entries that wait for the person: `(id, question, context)`, oldest first.
    fn open(&self) -> Vec<(i64, String, Value)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, question, context_json FROM pending
                 WHERE status IN ('open', 'escalated') ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))
            .unwrap()
            .map(|r| {
                let (id, question, context) = r.unwrap();
                (id, question, serde_json::from_str(&context).unwrap())
            })
            .collect()
    }

    /// The one entry that waits for the person.
    fn one(&self) -> (i64, String, Value) {
        let mut all = self.open();
        assert_eq!(all.len(), 1, "{all:#?}");
        all.remove(0)
    }

    fn status_of(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The person passes the entry `id`.
    fn pass(&self, id: i64, context: &Value) {
        let args = json!({"id": id, "shown": context["pass"]["case_sum"]});
        let v = self
            .door
            .handle(Some(&self.person), "pass", args, None, false)
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        assert_eq!(v["status"], json!("passed"), "{v}");
    }

    /// The person approves the merge entry `id` as `makiba merge approve` prints it.
    fn approve(&self, id: i64) -> Value {
        let printed = status_local::merge_entry_text(&self.db, id).unwrap();
        let args = json!({"action": "approve", "id": id, "shown": sha256_hex(&printed)});
        self.door
            .handle(Some(&self.person), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("approve: {e:?}"))
    }

    fn attempts(&self) -> usize {
        self.events("merge_attempted").len()
    }

    fn range_status(&self) -> String {
        self.conn()
            .query_row("SELECT status FROM ranges", [], |r| r.get(0))
            .unwrap()
    }

    /// The newest message to the secretary.
    fn told(&self) -> String {
        self.conn()
            .query_row(
                "SELECT body FROM messages WHERE recipient = 'secretary' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// makibad's own request, made and recorded.
    fn makibad_asks(&self) {
        let mut m = AutoMerge::new(Arc::clone(&self.door), Duration::ZERO);
        let w = StateWriter::open(&self.db).unwrap();
        // A hang watchdog only: the pass reports the request's end itself.
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.events("merge_auto_requested").is_empty() {
            assert!(Instant::now() < deadline, "makibad made no request");
            m.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The case of the entry `id` in words: `makiba status` gives them in the conversation
    /// language and the screen in its own, each with `{id}` and `{pr}` filled in. What stays in
    /// view, and the entry the screen draws in `list` of its model, in `lang`.
    fn shown(&self, p: &Pr, id: i64, case: &str, list: &str, lang: &str) -> (Value, Value) {
        self.set("conversation_language", "", lang);
        let status = status_local::read(&self.db).unwrap();
        let entry = status["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == json!(id))
            .unwrap_or_else(|| panic!("no entry {id}: {status}"));
        assert_eq!(entry["plain"]["fixed"]["case"], json!(case), "{entry}");
        let words = Words::new(lang);
        let values = [
            ("id", id.to_string()),
            ("pr", format!("{}#{}", self.repo, p.pr)),
        ];
        let part = |part: &str| {
            let text = words.fill(&format!("own.{case}.{part}"), &values);
            assert!(!text.starts_with("own.") && !text.contains('{'), "{text}");
            text
        };
        let model = screen::model(&status, NOW_MS, &words);
        let cards = match list {
            "answers" => &model["answers"]["entries"],
            _ => &model[list],
        };
        let card = cards[0].clone();
        assert_eq!(card["id"], json!(id), "{cards}");
        for name in ["question", "if_yes", "if_no"] {
            assert_eq!(entry["plain"][name], json!(part(name)), "{lang} {name}");
        }
        let yes = match list {
            "answers" => &card["if_yes"],
            _ => &card["if_yes_words"],
        };
        assert_eq!(yes, &json!(part("if_yes")), "{lang}: {card}");
        (entry["plain"].clone(), card)
    }
}

fn is_case(question: &str, context: &Value) -> String {
    let own = PendingContext::of(context.clone())
        .own(1, "question", question)
        .unwrap();
    own["fixed"]["case"].as_str().unwrap().to_string()
}

/// Two changes in a row at one head: neither asks the person, the second names the newest review,
/// and the request after them asks with the Blocker's own words.
#[test]
fn a_refusal_to_be_asked_again_asks_nobody_and_names_the_newest_review() {
    let c = Case::new("gw-twice");
    let p = c.pr(7, Kind::Tests);
    c.round(&p, &[]);
    c.ends_during(&p, &[MAJOR]);
    let reason = c.refused(&p, true);
    assert!(reason.contains(MAJOR), "{reason}");
    assert_eq!(c.open(), []);

    c.ends_during(&p, &[BLOCKER]);
    let reason = c.refused(&p, true);
    assert!(reason.contains(BLOCKER), "{reason}");
    assert!(!reason.contains(MAJOR), "{reason}");
    assert_eq!(c.open(), []);

    let reason = c.refused(&p, false);
    let (_, question, context) = c.one();
    // The Blocker is all that is left: its own line, not only how many there are.
    for text in [
        reason.as_str(),
        question.as_str(),
        context["pass"]["texts"]["reason"].as_str().unwrap(),
    ] {
        assert!(text.contains(BLOCKER), "{text}: {context}");
    }
    assert_eq!(c.attempts(), 0);
}

/// An open question of the gate goes with such a refusal, whose reason it no longer gives. When
/// nobody asks again, the head is among those the status shows as moved by nothing.
#[test]
fn it_withdraws_the_open_question_and_the_head_is_shown_as_waiting() {
    let c = Case::new("gw-withdrawn");
    let p = c.pr(7, Kind::Tests);
    c.round(&p, &[BLOCKER]);
    c.refused(&p, false);
    let (id, _, _) = c.one();
    c.ends_during(&p, &[]);
    c.refused(&p, true);
    assert_eq!(c.open(), []);
    assert_eq!(c.status_of(id), "withdrawn");
    assert_eq!(c.attempts(), 0);
    let status = status_local::read(&c.db).unwrap();
    let row = &status["pull_requests"][0];
    assert_eq!(row["pr"], json!(7), "{status}");
    assert!(row["waiting"].is_object(), "{row}");
}

#[test]
fn makibads_own_request_refused_so_tells_the_secretary_to_ask_again() {
    let c = Case::new("gw-auto");
    let p = c.pr(7, Kind::Tests);
    c.round(&p, &[]);
    c.ends_during(&p, &[MAJOR]);
    c.makibad_asks();
    let told = c.told();
    for words in [
        AGAIN,
        "call merge again for that head",
        "There is nothing to ask the person",
        MAJOR,
    ] {
        assert!(told.contains(words), "{told}");
    }
    assert!(!told.contains("Nothing runs"), "{told}");
    assert_eq!(c.open(), []);
}

/// A refusal that waits for unfinished CI as well stays that wait: makibad asks again itself.
#[test]
fn one_that_also_waits_for_ci_is_that_wait() {
    let c = Case::new("gw-ci");
    let p = c.pr(7, Kind::EditsDeclared);
    c.gh_line(&p.head, "going", json!({"status": "in_progress"}));
    c.round(&p, &[]);
    c.ends_during(&p, &[MAJOR]);
    c.makibad_asks();
    let recorded = c.events("acceptance_gate").pop().unwrap();
    assert_eq!(recorded["waits_for_ci"], json!(true), "{recorded}");
    assert!(recorded["ask_again"].is_null(), "{recorded}");
    let told = c.told();
    assert!(
        told.contains("asks again once they have finished"),
        "{told}"
    );
    assert!(!told.contains(AGAIN), "{told}");
    assert_eq!(c.open(), []);
}

/// The person's own approval refused so leaves the entry open and says what may come next. Here an
/// approval they gave at an earlier head covers the next request, which goes through.
#[test]
fn an_approval_refused_so_leaves_its_entry_open() {
    let c = Case::new("gw-approve");
    c.approval_mode("human");
    let first = c.pr(7, Kind::Tests);
    c.round(&first, &[]);
    let v = c.request(&first);
    assert_eq!(v["status"], json!("pending"), "{v}");
    let v = c.approve(v["pending_id"].as_i64().unwrap());
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let attempt: i64 = c
        .conn()
        .query_row(
            "SELECT id FROM events WHERE kind = 'merge_attempted'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    append(
        &c.db,
        &first.task,
        "merge_failed",
        &json!({"attempt": attempt, "repo": c.repo, "pr": 7, "head": first.head,
                "reason": "GitHub refused it"}),
    );
    // The base moves another file, and the branch takes it in.
    c.git(&["checkout", "-q", "main"]);
    c.commit("the base moves", &[("notes.txt", "one\ntwo\n")]);
    c.git(&["checkout", "-q", "b7"]);
    c.git(&["merge", "-q", "--no-edit", "main"]);
    let p = c.publish(7, &first.task, false);

    // By another method the earlier approval does not cover it: the person is asked.
    let v = c.request_by(&p, "merge");
    assert_eq!(v["status"], json!("pending"), "{v}");
    let id = v["pending_id"].as_i64().unwrap();
    c.ends_during(&p, &[]);
    let v = c.approve(id);
    assert_eq!(v["status"], json!("refused"), "{v}");
    assert_eq!(v["ask_again"], json!(true), "{v}");
    assert_eq!(c.status_of(id), "open");
    let told = c.told();
    for words in [
        AGAIN,
        "The entry stays open: call merge again for that head",
        "if an approval they gave before covers it, merges",
    ] {
        assert!(told.contains(words), "{told}");
    }
    assert!(!told.contains("deal with the cause"), "{told}");
    assert_eq!(c.attempts(), 1);

    let v = c.request(&p);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.attempts(), 2);
    assert_eq!(c.open(), []);
}

#[test]
fn it_does_not_count_toward_the_pause_of_the_range() {
    let c = Case::new("gw-pause");
    let (seven, eight) = (c.pr(7, Kind::Tests), c.pr(8, Kind::Tests));
    c.round(&seven, &[]);
    c.round(&eight, &[BLOCKER]);
    c.ends_during(&seven, &[BLOCKER]);
    c.refused(&seven, true);
    c.refused(&eight, false);
    assert_eq!(c.range_status(), "active");
    c.refused(&seven, false);
    assert_eq!(c.range_status(), "paused");
}

/// A finding is left, or the mode is `human`: after the pass the person's approval follows, and
/// the question and the reason say so.
#[test]
fn a_question_whose_pass_an_approval_follows_says_so() {
    for (name, mode, lines) in [
        ("gw-left", "acceptance", &[MAJOR][..]),
        ("gw-human", "human", &[][..]),
    ] {
        let c = Case::new(name);
        c.approval_mode(mode);
        let first = c.pr(7, Kind::Tests);
        c.round(&first, lines);
        // A head no round read: refused under either mode.
        c.commit("more", &[("tests/test_7.py", "def test_b():\n    pass\n")]);
        let p = c.publish(7, &first.task, false);
        c.not_established(&p);
        let reason = c.refused(&p, false);
        assert!(reason.contains(APPROVAL), "{reason}");
        let (id, question, context) = c.one();
        assert!(question.contains(APPROVAL), "{question}");
        for lang in ["en", "ja"] {
            let (plain, card) = c.shown(&p, id, "gate_pass_asks", "answers", lang);
            assert!(plain["shown"].to_string().contains(APPROVAL), "{plain}");
            assert!(card.to_string().contains(APPROVAL), "{card}");
            let yes = plain["if_yes"].as_str().unwrap();
            assert!(yes.contains(&format!("makiba pass {id}")), "{yes}");
            if lang == "en" {
                assert_eq!(
                    yes,
                    format!(
                        "Answering alone lets nothing through: use the command makiba pass {id} \
                         yourself. The secretary then asks for the merge again, and makiba asks \
                         you to approve it, listing any warnings from the check (it does not ask \
                         if an approval you already gave covers this). Nothing is merged without \
                         your approval."
                    )
                );
            }
        }
        c.pass(id, &context);
        let v = c.request(&p);
        assert_eq!(v["status"], json!("pending"), "{v}");
        assert_eq!(c.attempts(), 0);
    }
}

#[test]
fn a_question_whose_pass_lets_the_merge_through_keeps_its_words() {
    let c = Case::new("gw-through");
    let p = c.pr(7, Kind::Tests);
    c.round(&p, &[]);
    c.not_established(&p);
    let reason = c.refused(&p, false);
    assert!(reason.contains(THROUGH), "{reason}");
    assert!(!reason.contains(APPROVAL), "{reason}");
    let (id, _, context) = c.one();
    for lang in ["en", "ja"] {
        c.shown(&p, id, "gate_pass", "answers", lang);
    }
    c.pass(id, &context);
    let v = c.request(&p);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.attempts(), 1);
}

/// A pass given under `human`, where the person was told of an approval, lets nothing through once
/// the mode is `acceptance`; nor does one of before this Issue, whose reason spoke of none.
#[test]
fn a_pass_is_spent_on_no_merge_it_did_not_speak_of() {
    for (name, older) in [("gw-mode", false), ("gw-mode-older", true)] {
        let c = Case::new(name);
        c.approval_mode("human");
        let first = c.pr(7, Kind::Tests);
        c.round(&first, &[]);
        c.commit("more", &[("tests/test_7.py", "def test_b():\n    pass\n")]);
        let p = c.publish(7, &first.task, false);
        c.not_established(&p);
        c.refused(&p, false);
        let (id, _, context) = c.one();
        c.pass(id, &context);
        if older {
            let pass = &context["pass"];
            let reason = pass["texts"]["reason"].as_str().unwrap();
            let before = reason
                .strip_suffix(&format!("; {APPROVAL}"))
                .unwrap_or_else(|| panic!("{reason}"));
            let verdict = pass["case"]["verdict"].as_str().unwrap();
            let old = stop_pass::gate_case(&c.repo, 7, &p.head, verdict, before);
            let n = c
                .conn()
                .execute(
                    "INSERT INTO events (kind, actor, run_id, payload_json)
                     SELECT kind, actor, run_id, json_set(payload_json, '$.case_sum', ?1)
                       FROM events WHERE kind = 'stop_passed'",
                    [old["case_sum"].as_str().unwrap()],
                )
                .unwrap();
            assert_eq!(n, 1);
        }
        c.approval_mode("acceptance");
        let reason = c.refused(&p, false);
        assert!(reason.contains(THROUGH), "{reason}");
        assert_eq!(c.attempts(), 0);
        let (new, question, context) = c.one();
        assert_ne!(new, id);
        assert_eq!(is_case(&question, &context), "gate_pass");
    }
}

/// A hand-merge request that can be passed instead says what follows the pass, and gives its cause
/// without saying that makiba cannot land it.
#[test]
fn a_hand_merge_request_says_that_an_approval_follows_its_pass() {
    for (name, kind, cause, english) in [
        (
            "gw-hand-test",
            Kind::NoTest,
            "no_test",
            "It declares no acceptance test, so makiba does not land it unless you say so.",
        ),
        (
            "gw-hand-path",
            Kind::Protected,
            "protected_path",
            "It changes a protected path, so makiba does not land it unless you say so.",
        ),
    ] {
        let c = Case::new(name);
        let p = c.pr(7, kind);
        c.round(&p, &[]);
        c.refused(&p, false);
        let (id, question, _) = c.one();
        assert!(question.contains("makiba cannot land it"), "{question}");
        for lang in ["en", "ja"] {
            let (_, card) = c.shown(&p, id, "hand", "hand_merges", lang);
            let why = Words::new(lang).get(&format!("hand.{cause}"));
            assert_eq!(card["reason"], json!(why));
        }

        // The same request at that head, once a review left something.
        c.round(&p, &[MAJOR]);
        c.refused(&p, false);
        let (same, question, _) = c.one();
        assert_eq!(same, id);
        assert!(question.contains(english), "{question}");
        assert!(!question.contains("cannot land"), "{question}");
        for lang in ["en", "ja"] {
            let (plain, card) = c.shown(&p, id, "hand_pass_asks", "hand_merges", lang);
            let why = Words::new(lang).get(&format!("hand.pass.{cause}"));
            assert_eq!(why == english, lang == "en", "{why}");
            assert_eq!(card["reason"], json!(why), "{card}");
            assert!(plain["shown"].to_string().contains(&why), "{plain}");
            assert!(plain["recommend"].is_null(), "{plain}");
            let yes = plain["if_yes"].as_str().unwrap();
            assert!(yes.contains(&format!("makiba pass {id}")), "{yes}");
            if lang == "en" {
                assert_eq!(
                    yes,
                    format!(
                        "Once merged, work goes on by itself. Instead of merging it yourself, you \
                         can use the command makiba pass {id}: the secretary then asks for the \
                         merge again, and makiba asks you to approve it, listing any warnings \
                         from the check (it does not ask if an approval you already gave covers \
                         this). That way too, nothing is merged without your approval."
                    )
                );
            }
        }
        // Nothing left any more: the words of before.
        c.round(&p, &[]);
        c.refused(&p, false);
        let (_, _, now) = c.one();
        assert!(now["approval_follows"].is_null(), "{now}");
        c.shown(&p, id, "hand", "hand_merges", "en");

        c.round(&p, &[MAJOR]);
        c.refused(&p, false);
        let (_, _, now) = c.one();
        c.pass(id, &now);
        let v = c.request(&p);
        assert_eq!(v["status"], json!("pending"), "{v}");
        assert_eq!(c.attempts(), 0);
    }
}

/// A refusal no pass lets by has one question for each head: it says the newest reason.
#[test]
fn the_question_no_pass_answers_follows_the_newest_reason() {
    let c = Case::new("gw-general");
    let p = c.pr(7, Kind::Tests);
    c.round(&p, &[MAJOR]);
    // CI at the head is not known to have passed, so there is no case to pass.
    c.ci(&p, "failed");
    c.gh_line(
        &p.head,
        "checks",
        json!({"app": ACTIONS, "name": "acceptance", "conclusion": "failure",
               "completed_at": T1, "suite": 1, "id": 501}),
    );
    c.refused(&p, false);
    let (id, question, context) = c.one();
    assert_eq!(is_case(&question, &context), "gate");
    assert!(question.contains(MAJOR), "{question}");
    let version = PendingContext::of(context).version(&question);

    c.round(&p, &[BLOCKER]);
    c.refused(&p, false);
    let (same, question, context) = c.one();
    assert_eq!(same, id);
    assert!(question.contains(BLOCKER), "{question}");
    assert!(!question.contains(MAJOR), "{question}");
    assert!(
        context["background"].as_str().unwrap().contains(BLOCKER),
        "{context}"
    );
    assert_ne!(PendingContext::of(context).version(&question), version);
}
