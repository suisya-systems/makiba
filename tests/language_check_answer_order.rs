//! Issue 1521: which answer about the language check is the newest (`language_approval`, the merge
//! gate) is read from the order in which the door recorded the answers, not from their times. A
//! wall clock may step back; an answer given later then carries an earlier `answered_at`, and the
//! person's older yes was taken over their newer no.
//!
//! No case waits on a clock: each sets `answered_at` itself. The merge approval mode does not
//! matter to them. The helpers are those of `tests/language_check_gate.rs`, copied.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b  # fixed\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const ALLOW: &str = "tools/language-allowlist.txt";
const ALLOW_BASE: &str = "docs/old.md\n";
const ALLOW_305: &str = "docs/old.md\ndocs/design/screen-draft.ja.html\n";

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  echo "pr view $3" >> "$dir/calls"
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
echo "api $kind $oid $ep" >> "$dir/calls"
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
    door: Door,
    person: String,
    secretary: String,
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
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            secretary,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (ALLOW, Some(ALLOW_BASE)),
                // An empty trust list: makibad may approve a design that touches none of it.
                (".github/trust-paths", Some("")),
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
        // Without an index git reads every file, instead of trusting times a clock may repeat.
        let _ = std::fs::remove_file(self.origin.join(".git/index"));
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.head()
    }

    /// A new branch for PR `pr` from the base, checked out.
    fn branch(&self, pr: i64) {
        self.git(&["checkout", "-q", "-b", &format!("pr{pr}"), &self.base]);
    }

    /// The test commit (declaring `tests/test_calc.py`) and the fix, with `extra` in the fix.
    fn test_and_fix(&self, extra: &[(&str, Option<&str>)]) -> String {
        self.commit(
            "test: failing test\n\nAcceptance-Test: tests/test_calc.py",
            &[("tests/test_calc.py", Some(TEST))],
        );
        let mut files: Vec<(&str, Option<&str>)> = vec![("calc.py", Some(FIXED))];
        files.extend_from_slice(extra);
        self.commit("fix", &files)
    }

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        head
    }

    fn answer_gh(&self, sha: &str, kind: &str, lines: &[Value]) {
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
            self.answer_gh(
                sha,
                "check-runs",
                &[json!({"app": ACTIONS, "name": "test",
                         "conclusion": if ok { "success" } else { "failure" },
                         "completed_at": T1, "suite": 1})],
            );
            self.answer_gh(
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

    /// A run of task `task` in `review`, with no pull request.
    fn bare_run(&self, task: &str) {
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
    }

    /// The run of task `task` in `review`, its pull request `pr` recorded at `head`.
    fn run(&self, task: &str, pr: i64, head: &str) {
        self.bare_run(task);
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
                "INSERT OR IGNORE INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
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

    /// PR `pr` of task `t<pr>` from the base: its test commit and its fix (with `extra`), CI
    /// failed at the test commit and passed at the head, the head recorded and reviewed. Its head.
    fn pr(&self, pr: i64, extra: &[(&str, Option<&str>)]) -> String {
        self.branch(pr);
        self.test_and_fix(extra);
        self.landable(pr)
    }

    /// The current HEAD as PR `pr`'s head, with CI, the record and a passed review there.
    fn landable(&self, pr: i64) -> String {
        let task = format!("t{pr}");
        let head = self.ci_all(pr);
        self.run(&task, pr, &head);
        self.reviewed(&task, pr, &head);
        head
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), verb, args, None, false)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn gate_at(&self, pr: i64, head: &str) -> Value {
        self.ask(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": pr, "head": head}),
        )
    }

    /// A pending question of `task` added by the secretary; its id.
    fn add_question(&self, task: &str, question: &str) -> i64 {
        let v = self.ask(
            &self.secretary,
            "pending",
            json!({"action": "add", "task": task, "question": question,
                   "background": "the pull request changes the language check",
                   "if_yes": "the change to the language check may land",
                   "if_no": "the worker takes the change out",
                   "recommend": "no", "why": "the language check gets no new exception"}),
        );
        v["id"].as_i64().unwrap_or_else(|| panic!("no id in {v}"))
    }

    /// `key` answers pending entry `id`.
    fn answer(&self, key: &str, id: i64, answer: &str) {
        self.ask(key, "answer", json!({"id": id, "answer": answer}));
    }

    /// `n` entries of the same question of `task`, each escalated so that the next add opens a new
    /// one; all asked before any is answered, as a question the person answered is not asked
    /// again (Issue 1775).
    fn asked(&self, task: &str, question: &str, n: usize) -> Vec<i64> {
        (0..n)
            .map(|_| {
                let id = self.add_question(task, question);
                self.ask(
                    &self.secretary,
                    "pending",
                    json!({"action": "escalate", "id": id}),
                );
                id
            })
            .collect()
    }

    /// `<mode> <oid>` of `path` at `head`, as `git ls-tree` reads it.
    fn entry(&self, head: &str, path: &str) -> String {
        let line = self.git(&["ls-tree", head, "--", path]);
        let mut words = line.split_whitespace();
        let mode = words
            .next()
            .unwrap_or_else(|| panic!("{path} not at {head}"));
        let _kind = words.next().unwrap();
        let oid = words.next().unwrap();
        assert_eq!(oid.len(), 40, "{line}");
        format!("{mode} {oid}")
    }

    /// The payload of the newest `acceptance_gate`.
    fn last_gate(&self) -> Value {
        let t: String = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&t).unwrap()
    }
}

/// The question the gate asks, word for word, for the changed files `entries` (each
/// `<path> at <mode> <oid>` or `<path> deleted`) of `repo`#`pr`.
fn question(repo: &str, pr: i64, entries: &[String]) -> String {
    format!(
        "Approve the change to the language check of {repo}#{pr}: {}",
        entries.join(", ")
    )
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap_or_default()
}

fn assert_allowed(v: &Value) {
    assert_eq!(v["verdict"], json!("passed"), "{v}");
    assert_eq!(v["allow"], json!(true), "{v}");
}

/// Refused as a change to the language check, the reason naming `question` word for word.
fn assert_refused(v: &Value, question: &str) {
    assert_eq!(v["verdict"], json!("language_check"), "{v}");
    assert_eq!(v["allow"], json!(false), "{v}");
    assert!(
        reason(v).contains(question),
        "the reason does not ask {question:?}: {v}"
    );
}

/// The #305 case: PR 305 adds an entry to the allowlist; its head and the gate's question.
fn the_305_case(c: &Case) -> (String, String) {
    let head = c.pr(305, &[(ALLOW, Some(ALLOW_305))]);
    let q = question(
        &c.repo,
        305,
        &[format!("{ALLOW} at {}", c.entry(&head, ALLOW))],
    );
    (head, q)
}

/// Two times an hour apart.
const EARLY: &str = "2026-11-05T02:00:00.000Z";
const LATE: &str = "2026-11-05T03:00:00.000Z";

impl Case {
    /// Pending entry `id`, answered already, was answered at `at` by the wall clock.
    fn stamp(&self, id: i64, at: &str) {
        let n = Connection::open(&self.db)
            .unwrap()
            .execute(
                "UPDATE pending SET answered_at = ?1 WHERE id = ?2 AND status = 'answered'",
                rusqlite::params![at, id],
            )
            .unwrap();
        assert_eq!(n, 1, "entry {id} is answered");
    }

    /// The status of pending entry `id`, its answer and who gave it.
    fn answered(&self, id: i64) -> (String, Option<String>, Option<String>) {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT status, answer, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    /// The entry that approved the change, by the newest `acceptance_gate`.
    fn approved(&self) -> Value {
        self.last_gate()["language_check"]["approved"].clone()
    }
}

#[test]
fn a_newer_no_decides_though_the_clock_stepped_back() {
    let c = Case::new("o1");
    let (head, q) = the_305_case(&c);
    let [yes, no] = c.asked("t305", &q, 2)[..] else {
        unreachable!()
    };
    c.answer(&c.person, yes, "yes");
    c.answer(&c.person, no, "no");
    c.stamp(yes, LATE);
    c.stamp(no, EARLY);
    assert_refused(&c.gate_at(305, &head), &q);
    assert_eq!(c.approved(), Value::Null);
}

#[test]
fn a_newer_yes_decides_though_the_clock_stepped_back() {
    let c = Case::new("o2");
    let (head, q) = the_305_case(&c);
    let [no, yes] = c.asked("t305", &q, 2)[..] else {
        unreachable!()
    };
    c.answer(&c.person, no, "no");
    c.answer(&c.person, yes, "yes");
    c.stamp(no, LATE);
    c.stamp(yes, EARLY);
    assert_allowed(&c.gate_at(305, &head));
    assert_eq!(c.approved(), json!(yes));
}

/// Not the order of the entries either: an escalated entry and a newer one of the same question
/// stand at once, and the older is answered last. A repeated answer that is refused is no answer.
#[test]
fn the_older_entry_answered_last_decides_and_a_refused_repeat_does_not() {
    let c = Case::new("o3");
    let (head, q) = the_305_case(&c);
    let older = c.add_question("t305", &q);
    c.ask(
        &c.secretary,
        "pending",
        json!({"action": "escalate", "id": older}),
    );
    let newer = c.add_question("t305", &q);
    assert!(newer > older, "{newer} is a new entry after {older}");
    c.answer(&c.person, newer, "yes");
    c.answer(&c.person, older, "no");
    for (o, n) in [(LATE, EARLY), (EARLY, LATE), (EARLY, EARLY)] {
        c.stamp(older, o);
        c.stamp(newer, n);
        assert_refused(&c.gate_at(305, &head), &q);
    }

    let repeat = c.door.handle(
        Some(&c.person),
        "answer",
        json!({"id": newer, "answer": "yes"}),
        None,
        false,
    );
    assert!(repeat.is_err(), "{repeat:?}");
    c.stamp(older, EARLY);
    c.stamp(newer, LATE);
    assert_refused(&c.gate_at(305, &head), &q);
}

/// An entry makibad answered itself (a design it approves, Issue 1422) has no `answer` request:
/// its escalation is its place. It is not the person's yes, so it approves nothing when newest.
#[test]
fn an_entry_makibad_answered_itself_is_placed_by_its_escalation() {
    let c = Case::new("o4");
    let (head, q) = the_305_case(&c);
    let [yes, again] = c.asked("t305", &q, 2)[..] else {
        unreachable!()
    };
    let own = c.ask(
        &c.secretary,
        "pending",
        json!({"action": "add", "task": "t305", "question": q, "background": "b", "if_yes": "y",
               "if_no": "n", "recommend": "r", "why": "w", "stop_kind": "design",
               "recommend_answer": "yes"}),
    )["id"]
        .as_i64()
        .unwrap();
    c.answer(&c.person, yes, "yes");
    let round = json!({"verdict": "passed", "kind": "design", "reader": "codex", "round": 1,
                       "allowed": 1, "head": c.base, "base": c.base,
                       "findings": {"blocker": 0, "major": 0, "minor": 0}});
    StateWriter::open(&c.db)
        .unwrap()
        .conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json)
             VALUES (?1, 'review', ?2, 'done', ?3)",
            rusqlite::params![
                makiba::spec::worker_agent_id("t305"),
                json!({"kind": "design", "note": "Files:\n- calc.py\n"}).to_string(),
                json!({"result": round}).to_string()
            ],
        )
        .unwrap();
    c.ask(
        &c.secretary,
        "pending",
        json!({"action": "escalate", "id": own}),
    );
    assert_eq!(
        c.answered(own),
        (
            "answered".into(),
            Some("yes".into()),
            Some("makibad".into())
        )
    );
    for (y, o) in [(EARLY, LATE), (LATE, EARLY)] {
        c.stamp(yes, y);
        c.stamp(own, o);
        assert_refused(&c.gate_at(305, &head), &q);
    }

    // The person's yes after it is the newest again.
    c.answer(&c.person, again, "yes");
    c.stamp(again, EARLY);
    c.stamp(own, LATE);
    assert_allowed(&c.gate_at(305, &head));
    assert_eq!(c.approved(), json!(again));
}
