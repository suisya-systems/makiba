//! Issue 2932: a triage lane starts an Issue whose stop line is `decision` with its design, and
//! nothing of it is built before the person's own yes.
//!
//! 1. A lane with nothing but such Issues starts the first of them in the ledger's order, marked
//!    design-first, with a brief that says so. One with another stop line, also beside
//!    `decision`, stays out; one with an open dependency waits until that is closed, also when a
//!    merged pull request built the dependency.
//! 2. Nothing of it is pushed before the person's yes: neither its test commit nor a branch of
//!    documents, by `push` or `update`, also after a no and once its run is closed, and its head
//!    does not reach the project's clone.
//! 3. Only the person's own yes opens it: not makibad's, the secretary's or the operator's.
//! 4. At most three such designs are without a yes at a time in a project; the lane goes on with
//!    its other Issues.
//! 5. A lane of the setting whose budget is spent does not wait for the yes: the next one follows
//!    and counts the same designs, and failures of the old lane's tasks pause it.
//! 6. The read surface, the screen in both languages and `makiba range approve` say so.
//!
//! The belt's pass and the door run in this process, `gh` is a stand-in that answers from files,
//! and `origin` is a local bare repository, so no test reaches the network. Only 2 runs makibad
//! itself, whose push job is the subject, with no door of its own, so it opens no port. Each test
//! has a project of its own.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt, SETTING_LANE_BUDGET};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::{DESIGN_WAIT, Places, Prepare};
use makiba::daemon::run_repo;
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(60);
const DECISION: &str = "Stop line: decision";
const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n\n## G2 Keep it safe\n\n- unmet if: a gate is open\n";

/// `gh issue|pr list --repo github.com/<o>/<n> --state <s> ...`: the file `<what>-<state>.json`
/// of the repository's folder, else `[]`; `gh issue|pr view <n> ...`: the file `<what>-<n>.json`,
/// else a failure. Anything else is refused.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
repo=; state=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in */*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
else
  f="$dir/${what%% *}-$state.json"
  if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the stand-in, its answers, the goal ledgers, the clones and the
/// workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in [
            "answers", "goals/o", "repos", "origins", "workers", "docs", "share", "config",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// An open Issue of the stand-in that serves clause G`clause`, with `extra` lines in its body.
fn issue(n: i64, clause: i64, extra: &str) -> Value {
    let body =
        format!("Do {n}.\n\n{extra}\n\n## Goal clause\n\n- G{clause} the clause it serves\n");
    json!({"number": n, "title": format!("Issue {n}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

fn git_out(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    belt: Belt,
    person: String,
    operator: String,
    secretary: String,
}

impl Org {
    /// An organization whose project `slug` has the goal ledger and the open Issues `open`.
    fn new(slug: &str, open: &[Value]) -> Org {
        let root = init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        std::fs::write(root.join(format!("goals/o/{slug}.md")), LEDGER).unwrap();
        let belt = Belt::from_env(tmp.path().join("clones"));
        let org = Org {
            tmp,
            db,
            slug: slug.into(),
            w,
            door,
            belt,
            person,
            operator,
            secretary,
        };
        org.answer("issue-open", json!(open));
        org
    }

    /// What the stand-in answers for the project's `name`.
    fn answer(&self, name: &str, v: Value) {
        let dir = init().join(format!("answers/o_{}", self.slug));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.json")), v.to_string()).unwrap();
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(key), verb, args, None, key == self.secretary)
    }

    fn ok(&self, key: &str, verb: &str, args: Value) -> Value {
        self.call(key, verb, args.clone())
            .unwrap_or_else(|e| panic!("{verb} {args}: {e:?}"))
    }

    fn pass(&mut self) {
        let belt = &mut self.belt;
        self.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    fn fill(&self) {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    /// The belt's passes run until range `id` has a complete read begun after this call, and a
    /// fill after it. The read's id. A proposed range is read once, so its one read is taken.
    fn read(&mut self, id: i64) -> i64 {
        let start = Instant::now();
        let proposed = self.state(id).0 == "proposed";
        let mut after: i64 = if proposed {
            0
        } else {
            self.conn()
                .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
                .unwrap()
        };
        // The first complete read after it may have begun before it; the second has not.
        for _ in 0..if proposed { 1 } else { 2 } {
            loop {
                self.pass();
                let read: Option<i64> = self
                    .conn()
                    .query_row(
                        "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?2
                           AND json_extract(payload_json, '$.range_id') = ?1
                           AND json_extract(payload_json, '$.complete') = 1",
                        params![id, after],
                        |r| r.get(0),
                    )
                    .unwrap();
                if let Some(read) = read {
                    after = read;
                    break;
                }
                assert!(start.elapsed() < WAIT, "watchdog: range {id} was not read");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.fill();
        after
    }

    /// A lane of `budget` tasks, proposed by the person. Its id.
    fn lane(&self, budget: i64) -> i64 {
        self.ok(
            &self.person,
            "range",
            json!({"action": "propose", "project": self.slug, "issues": [], "at_once": 1,
                   "budget_tasks": budget, "brief_head": "The brief head.", "lane": "triage"}),
        )["id"]
            .as_i64()
            .unwrap()
    }

    /// `lane`, approved.
    fn active_lane(&mut self, budget: i64) -> i64 {
        let id = self.lane(budget);
        let read = self.read(id);
        self.ok(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        );
        id
    }

    /// The lane the person's setting starts.
    fn setting_lane(&self) -> i64 {
        self.ok(
            &self.person,
            "config",
            json!({"action": "set", "key": "triage_lane", "value": "on", "project": self.slug}),
        );
        self.live()
    }

    /// The project's one range that has not ended.
    fn live(&self) -> i64 {
        self.conn()
            .query_row("SELECT id FROM ranges WHERE status != 'ended'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// What `makiba range approve <id>` prints before it asks.
    fn approval_list(&self, id: i64) -> String {
        let root = self.tmp.path();
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root)
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env_remove("MAKIBA_DOOR")
            .env_remove("MAKIBA_PERSON_KEY")
            .args(["range", "approve", &id.to_string()])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn state(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn range(&self, id: i64) -> Value {
        belt::read_ranges(&self.conn())
            .unwrap()
            .into_iter()
            .find(|r| r["id"] == json!(id))
            .unwrap()
    }

    fn row(&self, id: i64, list: &str, issue: i64) -> Value {
        let r = self.range(id);
        r[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["issue"] == json!(issue))
            .cloned()
            .unwrap_or_else(|| panic!("no #{issue} in {list} of {r}"))
    }

    fn item(&self, id: i64, issue: i64) -> Value {
        self.row(id, "items", issue)
    }

    /// The Issues dispatched by range `id`, oldest first.
    fn dispatched(&self, id: i64) -> Vec<i64> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.issue') FROM events
                 WHERE kind = 'belt_dispatched' AND json_extract(payload_json, '$.range_id') = ?1
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([id], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The task of `(range, issue)`, once it is dispatched.
    fn task(&mut self, range: i64, issue: i64) -> String {
        let start = Instant::now();
        while !self.dispatched(range).contains(&issue) {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: #{issue} was not dispatched: {}",
                self.range(range)
            );
            self.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
        format!("r{range}-{issue}")
    }

    fn set_run(&self, task: &str, status: &str) {
        let n = self
            .w
            .conn()
            .execute(
                "UPDATE runs SET status = ?2 WHERE task_id = ?1",
                params![task, status],
            )
            .unwrap();
        assert_eq!(n, 1, "{task}");
    }

    /// The design of `task` put to the person by the secretary. The entry's id.
    fn asked(&self, task: &str) -> i64 {
        self.asked_of(task, "design")
    }

    /// `asked`, of `what` of the task: the door refuses the words of a question the person has
    /// answered no (Issue 1775), so a changed design is asked about in other words.
    fn asked_of(&self, task: &str, what: &str) -> i64 {
        let r = self.ok(
            &self.secretary,
            "pending",
            json!({"action": "add", "task": task,
                   "question": format!("Approve the {what} of {task}?"),
                   "background": "b", "if_yes": "it is built", "if_no": "it is changed",
                   "recommend": "yes", "why": "w", "stop_kind": "design",
                   "recommend_answer": "yes"}),
        );
        let id = r["id"].as_i64().unwrap();
        let r = self.ok(
            &self.secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        );
        assert_eq!(r["status"], json!("escalated"), "makibad answered it: {r}");
        id
    }

    fn say(&self, key: &str, entry: i64, answer: &str) -> Result<Value, DoorError> {
        self.call(key, "answer", json!({"id": entry, "answer": answer}))
    }

    /// A launch of `task` that fails: its project has no clone to make a worktree from.
    fn fail_launch(&self, task: &str) {
        let c = self.w.conn();
        self.set_run(task, "queued");
        c.execute(
            "UPDATE run_launch SET stage = 'planned'
             WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            [task],
        )
        .unwrap();
        let spawn: String = c
            .query_row(
                "SELECT l.spawn_id FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [task],
                |r| r.get(0),
            )
            .unwrap();
        self.w
            .append_event(&NewEvent {
                kind: "run_taken",
                actor: Some("makibad"),
                payload: Some(&json!({"task_id": task, "spawn_id": spawn})),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
        Prepare::new(Places::from_env(self.tmp.path()), Default::default())
            .pass(&self.w)
            .unwrap();
        let status: String = c
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "failed", "{task}");
    }
}

/// 1. What a lane starts, and what it leaves out.
#[test]
fn a_lane_starts_a_decision_issue_with_its_design() {
    let mut org = Org::new(
        "start",
        &[
            issue(1, 2, DECISION),
            issue(2, 1, DECISION),
            issue(3, 1, "Stop line: decision, merge-gate"),
            issue(4, 1, "Stop line: irreversible"),
            issue(5, 1, "Stop line: decision\n\nDepends on #6"),
            issue(6, 1, "Test only: the owner decides"),
            issue(7, 1, "Stop line: decision\n\nDepends on #8"),
            issue(8, 1, "Test only: the owner decides"),
        ],
    );
    org.answer(
        "pr-merged",
        json!([{"number": 90, "title": "Built", "body": "Closes #8",
                "mergedAt": "2026-11-03T00:00:00Z", "updatedAt": "2026-11-03T00:00:00Z"}]),
    );
    let l = org.active_lane(5);
    let task = org.task(l, 2);
    assert_eq!(org.dispatched(l), [2], "the ledger's first clause first");

    let (sent, brief): (String, String) = org
        .conn()
        .query_row(
            "SELECT e.payload_json, l.brief FROM events e JOIN runs r ON r.id = e.run_id
             JOIN run_launch l ON l.run_id = r.id
             WHERE e.kind = 'delegate_sent' AND r.task_id = ?1",
            [&task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let sent: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["design_first"], json!(true), "{sent}");
    assert_eq!(sent["stop_line"], json!("decision"), "{sent}");
    for words in [
        "Design first: this Issue's stop line is `decision`",
        "Until the person's own yes is recorded, make no commit",
    ] {
        assert!(brief.contains(words), "{words:?} in {brief}");
    }

    for (n, why) in [
        (3, "lane (ask: stop line decision, merge-gate)"),
        (4, "lane (ask: stop line irreversible)"),
        (5, "waits_for #6"),
        (7, "waits_for #8"),
    ] {
        let c = org.row(l, "candidates", n);
        assert_eq!(c["admitted"], json!(false), "{c}");
        assert_eq!(c["left_out_why"], json!(why), "{c}");
    }

    // An Issue without the line is started as before, with neither mark.
    org.answer("issue-open", json!([issue(9, 1, "")]));
    org.read(l);
    org.asked(&task);
    let plain = org.task(l, 9);
    let marked: i64 = org
        .conn()
        .query_row(
            "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE e.kind = 'delegate_sent' AND r.task_id = ?1
               AND (json_extract(e.payload_json, '$.design_first') IS NOT NULL
                    OR json_extract(e.payload_json, '$.stop_line') IS NOT NULL)",
            [&plain],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(marked, 0);
}

/// A running `makibad`, stopped when dropped.
struct Daemon(Arc<AtomicBool>, Option<JoinHandle<Result<(), String>>>);

impl Drop for Daemon {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        if let Some(d) = self.1.take() {
            let _ = d.join();
        }
    }
}

impl Org {
    /// The project's clone with one commit on `main`, and its `origin`.
    fn clone_and_origin(&self) -> (PathBuf, PathBuf) {
        let root = init();
        let repo = root.join("repos").join(&self.slug);
        let origin = root.join("origins").join(format!("{}.git", self.slug));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let to = origin.to_string_lossy();
        git(&root, &["init", "-q", "--bare", &to]);
        git(&repo, &["remote", "add", "origin", &to]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        (repo, origin)
    }

    /// The worktree of `task`, made from `main` as its launch makes it, and its run at work.
    fn worktree(&self, repo: &Path, task: &str) -> (PathBuf, String) {
        let (worktree, branch): (String, Option<String>) = self
            .conn()
            .query_row(
                "SELECT l.worktree, r.branch FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let branch = branch.unwrap_or_else(|| format!("makiba/{task}"));
        let state = self.tmp.path();
        run_repo::create(
            repo,
            &run_repo::dir(&state.join("settings"), task),
            Path::new(&worktree),
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        self.set_run(task, "in_use");
        self.w
            .conn()
            .execute(
                "UPDATE run_launch SET stage = 'verified'
                 WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                [task],
            )
            .unwrap();
        (worktree.into(), branch)
    }

    fn start(&self) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.tmp.path().to_path_buf(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        let daemon = Daemon(stop, Some(d));
        let until = Instant::now() + WAIT;
        // The first `Resync` handled, so the door's writes cannot race makibad's start writes.
        while self
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            == 0
        {
            assert!(Instant::now() < until, "watchdog: makibad did not start");
            std::thread::sleep(Duration::from_millis(25));
        }
        daemon
    }

    /// `verb` (`push` or `update`) of `task`, as makibad finished it: its status, and the notices
    /// to the secretary about the task since the call. `step` names the call in a failure.
    fn send(&self, step: &str, verb: &str, task: &str, head: Option<&str>) -> (String, String) {
        let before: i64 = self
            .conn()
            .query_row("SELECT coalesce(max(id), 0) FROM messages", [], |r| {
                r.get(0)
            })
            .unwrap();
        let mut args = json!({"task": task});
        if let Some(h) = head {
            args["head"] = json!(h);
        }
        if verb == "update" {
            args["base"] = json!("main");
        }
        if let Err(e) = self.call(&self.secretary, verb, args) {
            panic!("{step}: the door refused the {verb} of {task}: {e:?}");
        }
        let until = Instant::now() + WAIT;
        let status = loop {
            let s: Option<String> = self
                .conn()
                .query_row(
                    "SELECT status FROM commands WHERE verb = ?1
                       AND json_extract(args_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1",
                    [verb, task],
                    |r| r.get(0),
                )
                .optional()
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                break s;
            }
            assert!(
                Instant::now() < until,
                "{step}: watchdog: makibad did not finish the {verb} of {task}"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.recipient = 'secretary' AND r.task_id = ?1
                   AND m.id > ?2 ORDER BY m.id",
            )
            .unwrap();
        let notices: Vec<String> = q
            .query_map(params![task, before], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (status, notices.join("\n"))
    }
}

fn commit(worktree: &Path, name: &str, message: &str) -> String {
    let path = worktree.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "#[test]\nfn t() {}\n").unwrap();
    git(worktree, &["add", name]);
    git(worktree, &["commit", "-q", "-m", message]);
    git(worktree, &["rev-parse", "HEAD"])
}

/// 2. The push: a test commit of one task, a branch of only documents of the other.
#[test]
fn nothing_of_it_is_pushed_before_the_persons_yes() {
    let mut org = Org::new("push", &[issue(1, 1, DECISION), issue(2, 1, DECISION)]);
    let l = org.active_lane(5);
    let tested = org.task(l, 1);
    let test_question = org.asked(&tested);
    let noted = org.task(l, 2);
    let note_question = org.asked(&noted);
    let (repo, origin) = org.clone_and_origin();
    let (tested_in, tested_branch) = org.worktree(&repo, &tested);
    let (noted_in, noted_branch) = org.worktree(&repo, &noted);
    let test = commit(
        &tested_in,
        "tests/x.rs",
        "test\n\nAcceptance-Test: tests/x.rs",
    );
    let note = commit(&noted_in, "docs/note.md", "the design note");
    let _d = org.start();

    // The test commit goes by its id, the branch of documents with none, as the secretary pushes
    // each.
    let test_commit = |org: &Org, step: &str| {
        still_here(
            step,
            org.send(step, "push", &tested, Some(&test)),
            &test,
            [&origin, &repo],
        );
    };
    let documents = |org: &Org, step: &str, verb: &str| {
        still_here(
            step,
            org.send(step, verb, &noted, None),
            &note,
            [&origin, &repo],
        );
    };
    let says = |org: &Org, step: &str, entry: i64, answer: &str| {
        if let Err(e) = org.say(&org.person, entry, answer) {
            panic!("{step}: the door refused the person's {answer}: {e:?}");
        }
    };
    test_commit(&org, "step 1, the test commit before any answer");
    documents(&org, "step 2, the documents before any answer", "push");
    documents(&org, "step 3, their update before any answer", "update");

    // A no opens nothing, and neither does the close of the run.
    says(&org, "step 4, the no to the design", test_question, "no");
    test_commit(&org, "step 5, the test commit after the no");
    org.set_run(&noted, "completed");
    documents(&org, "step 6, the documents of a closed run", "push");
    documents(&org, "step 7, the update of a closed run", "update");
    org.set_run(&noted, "in_use");

    // The person's yes opens each.
    let changed = org.asked_of(&tested, "changed design");
    says(&org, "step 8, the yes to the new one", changed, "yes");
    says(&org, "step 9, the yes to the note", note_question, "yes");
    for (step, task, head, sent, branch) in [
        (
            "step 10, the test commit after the yes",
            &tested,
            &test,
            Some(test.as_str()),
            &tested_branch,
        ),
        (
            "step 11, the documents after the yes",
            &noted,
            &note,
            None,
            &noted_branch,
        ),
    ] {
        let (status, notices) = org.send(step, "push", task, sent);
        assert_eq!(status, "done", "{step}: {notices}");
        let out = git_out(&origin, &["rev-parse", &format!("refs/heads/{branch}")]);
        let there = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert_eq!(&there, head, "{step}: {branch} at origin");
    }
}

/// The call `step` was refused for the missing yes, as `(status, notices)` say, and `head` is in
/// neither `origin` nor the project's clone.
fn still_here(step: &str, (status, notices): (String, String), head: &str, dirs: [&PathBuf; 2]) {
    assert_eq!(status, "failed", "{step}: {notices}");
    for words in ["the person themself answers yes", "nothing was pushed"] {
        assert!(notices.contains(words), "{step}: no {words:?} in {notices}");
    }
    for (dir, what) in dirs.into_iter().zip(["origin", "the project's clone"]) {
        assert!(
            !git_out(dir, &["cat-file", "-e", head]).status.success(),
            "{step}: {head} reached {what}"
        );
    }
}

/// 3. Whose yes counts. While the design waits for it, `items[].design_first` is true and the
///    marker stands that the worker's commit hook reads.
#[test]
fn only_the_persons_own_yes_opens_it() {
    let mut org = Org::new("whose", &[issue(1, 1, DECISION)]);
    let l = org.active_lane(5);
    let task = org.task(l, 1);
    let waits = |org: &Org| {
        let state = org.tmp.path();
        Prepare::new(Places::from_env(state), Default::default())
            .design_markers(&org.w)
            .unwrap();
        let marker = state.join("git-hooks").join(DESIGN_WAIT).join(&task);
        let shown = org.item(l, 1)["design_first"] == json!(true);
        assert_eq!(marker.exists(), shown, "the commit hook's marker");
        shown
    };
    assert!(waits(&org), "before any question");
    let denied = |r: Result<Value, DoorError>| {
        let e = r.expect_err("the operator was not refused");
        assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
        assert!(e.message.contains("the owner's decision"), "{e:?}");
    };
    let withdraw = |id: i64| json!({"action": "withdraw", "id": id});

    // An entry of `pending add`: marked as the person's by makibad, which answers it not either.
    let id = org.asked(&task);
    denied(org.say(&org.operator, id, "yes"));
    denied(org.call(&org.operator, "pending", withdraw(id)));
    assert!(waits(&org));
    org.ok(&org.secretary, "pending", withdraw(id));

    // `merge hold` does not ask for it: its yes would also lift the hold (Issue 2935).
    let e = org
        .call(
            &org.secretary,
            "merge",
            json!({"action": "hold", "task": task, "for_person": true,
                   "reason": "Approve this design?", "background": "b", "if_yes": "y",
                   "if_no": "n", "recommend": "yes", "why": "w", "stop_kind": "design",
                   "recommend_answer": "yes"}),
        )
        .expect_err("the hold asked for the design");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    let held: i64 = org
        .conn()
        .query_row(
            "SELECT count(*) FROM pending WHERE question = 'Approve this design?'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(held, 0, "the refused hold left its question");
    assert!(waits(&org));

    // The secretary's yes, which is refused and leaves the question to the person (Issue 2935), and
    // yeses recorded on entries without the mark.
    let id = org.asked(&task);
    let e = org
        .say(&org.secretary, id, "yes")
        .expect_err("the secretary's yes was taken");
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    let left: (String, Option<String>) = org
        .conn()
        .query_row(
            "SELECT status, answer FROM pending WHERE id = ?1",
            [id],
            |r| r.try_into(),
        )
        .unwrap();
    assert_eq!(left, ("escalated".to_string(), None));
    assert!(waits(&org), "the secretary's yes");
    org.ok(&org.secretary, "pending", withdraw(id));
    for by in ["operator", "makibad"] {
        org.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status, answer,
                                      answered_by, answered_at)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'q',
                         '{\"kind\": \"design\"}', 'answered', 'yes', ?2,
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![task, by],
            )
            .unwrap();
        assert!(waits(&org), "a yes by {by}");
    }

    let id = org.asked(&task);
    org.say(&org.person, id, "yes").unwrap();
    assert!(!waits(&org), "the person's yes");
}

/// 4. The limit of designs without a yes.
#[test]
fn three_designs_are_open_at_a_time() {
    let mut org = Org::new(
        "limit",
        &[
            issue(1, 1, DECISION),
            issue(2, 1, DECISION),
            issue(3, 1, DECISION),
            issue(4, 1, DECISION),
            issue(5, 1, DECISION),
            issue(6, 2, ""),
        ],
    );
    let l = org.active_lane(20);
    let first = org.task(l, 1);
    let entry = org.asked(&first);
    let second = org.task(l, 2);
    org.fail_launch(&second);
    let third = org.task(l, 3);
    org.asked(&third);

    // The fourth is passed over, and the ordinary Issue after it goes in.
    let plain = org.task(l, 6);
    org.set_run(&plain, "completed");
    org.read(l);
    assert_eq!(org.dispatched(l), [1, 2, 3, 6]);
    assert_eq!(org.item(l, 4)["why"], json!("designs_open 3"));

    // The failed one launched again keeps its one place. Its second failure in a row pauses the
    // lane, as before, and the person resumes it.
    org.fail_launch(&second);
    org.ok(&org.person, "range", json!({"action": "resume", "id": l}));
    org.read(l);
    assert_eq!(org.dispatched(l), [1, 2, 3, 6]);
    assert_eq!(org.item(l, 4)["why"], json!("designs_open 3"));

    // The person's yes frees a place, and so does the close of a task.
    org.say(&org.person, entry, "yes").unwrap();
    org.set_run(&first, "completed");
    let fourth = org.task(l, 4);
    org.asked(&fourth);
    org.read(l);
    assert_eq!(org.item(l, 5)["why"], json!("designs_open 3"));
    org.set_run(&third, "abandoned");
    org.task(l, 5);
}

/// The setting's lane L with its budget spent and two designs waiting, and the lane after it:
/// (L, the next lane, the tasks of #1 and #2 of L).
fn spent(org: &mut Org) -> (i64, i64, [String; 2]) {
    let l = org.setting_lane();
    let one = org.task(l, 1);
    org.asked(&one);
    let two = org.task(l, 2);
    org.asked(&two);
    for n in 3..=SETTING_LANE_BUDGET {
        let t = org.task(l, n);
        org.set_run(&t, "completed");
    }
    org.fill();
    assert_eq!(org.state(l), ("ended".into(), Some("budget_tasks".into())));
    let next = org.live();
    assert_ne!(next, l);
    assert_eq!(org.state(next), ("active".into(), None));
    (l, next, [one, two])
}

/// The Issues of `spent`: two decisions, ordinary ones up to the budget, and `more`.
fn issues_of_spent(more: &[Value]) -> Vec<Value> {
    let mut open = vec![issue(1, 1, DECISION), issue(2, 1, DECISION)];
    open.extend((3..=SETTING_LANE_BUDGET).map(|n| issue(n, 1, "")));
    open.extend_from_slice(more);
    open
}

/// 5. The lane of the setting goes on, and answers for the tasks of the one before it.
#[test]
fn a_spent_lane_goes_on_while_designs_wait() {
    let mut org = Org::new(
        "spent",
        &issues_of_spent(&[
            issue(21, 1, DECISION),
            issue(22, 1, DECISION),
            issue(23, 2, ""),
        ]),
    );
    let (_, next, [_, two]) = spent(&mut org);
    // The old lane's two designs count with the new lane's one.
    let t = org.task(next, 21);
    org.asked(&t);
    org.task(next, 23);
    org.read(next);
    assert_eq!(org.dispatched(next), [21, 23]);
    assert_eq!(org.item(next, 22)["why"], json!("designs_open 3"));

    // Two launches of the old lane's task failed in a row pause the lane that goes on.
    org.fail_launch(&two);
    assert_eq!(org.state(next).0, "active");
    org.fail_launch(&two);
    assert_eq!(org.state(next).0, "paused");
}

/// 5. Refusals of the merge gate count the same way.
#[test]
fn refusals_of_the_old_lanes_tasks_pause_the_next_one() {
    let mut org = Org::new("refused", &issues_of_spent(&[]));
    let (_, next, tasks) = spent(&mut org);
    for (task, pr, c) in [(&tasks[0], 201, "a"), (&tasks[1], 202, "b")] {
        assert_eq!(org.state(next).0, "active");
        let head = c.repeat(40);
        let repo = format!("o/{}", org.slug);
        org.answer(
            &format!("pr-{pr}"),
            json!({"number": pr, "url": format!("https://github.com/{repo}/pull/{pr}"),
                   "baseRefName": "main", "headRefOid": head, "state": "OPEN",
                   "mergedAt": null, "title": "A change"}),
        );
        org.ok(
            &org.secretary,
            "pr",
            json!({"state": "opened", "repo": repo, "pr": pr, "head": head, "task": task}),
        );
        let v = org.ok(
            &org.person,
            "gate",
            json!({"repo": repo, "pr": pr, "head": head}),
        );
        assert_eq!(v["allow"], json!(false), "{v}");
    }
    assert_eq!(org.state(next).0, "paused");
}

/// 6. The approval list of a lane that starts every Issue with its design names both rules.
#[test]
fn the_list_of_a_design_first_lane_names_the_stricter_rule_too() {
    let mut org = Org::new("both", &[issue(1, 1, DECISION), issue(2, 1, "")]);
    let l = org.ok(
        &org.person,
        "range",
        json!({"action": "propose", "project": org.slug, "issues": [], "at_once": 1,
               "budget_tasks": 5, "brief_head": "The brief head.", "lane": "triage",
               "design_first": true}),
    )["id"]
        .as_i64()
        .unwrap();
    org.read(l);
    let list = org.approval_list(l);
    let words = "Design first: yes (each task's test commit waits for your yes to its design; of an Issue with the stop line decision nothing at all is pushed before your own yes)";
    assert!(list.contains(words), "{words:?} in:\n{list}");
}

/// The Japanese as escapes: tools/check_language.py allows no Japanese under tests/.
const JA_FIRST: &str = "\u{8a2d}\u{8a08}\u{304b}\u{3089}\u{59cb}\u{307e}\u{308a}\u{3001}\u{3042}\u{306a}\u{305f}\u{306e}\u{627f}\u{8a8d}\u{5f8c}\u{306b}\u{5b9f}\u{88c5}\u{3057}\u{307e}\u{3059}";
const JA_OPEN: &str = "3 \u{4ef6}\u{306e}\u{8a2d}\u{8a08}\u{304c}\u{4f5c}\u{6210}\u{4e2d}\u{307e}\u{305f}\u{306f}\u{3042}\u{306a}\u{305f}\u{306e}\u{627f}\u{8a8d}\u{5f85}\u{3061}\u{306e}\u{305f}\u{3081}\u{3001}\u{5f85}\u{6a5f}\u{3057}\u{3066}\u{3044}\u{307e}\u{3059}";
const JA_ONLY: &str = "\u{5148}\u{306b}\u{8a2d}\u{8a08}\u{3092}\u{4f5c}\u{6210}\u{4e2d}";
const JA_DOES: &str = "\u{3042}\u{306a}\u{305f}\u{304c}\u{627f}\u{8a8d}\u{3057}\u{3066}\u{304b}\u{3089}\u{5b9f}\u{88c5}\u{3057}\u{307e}\u{3059}\u{3002}";
const JA_CONFIRM: &str = "\u{627f}\u{8a8d}\u{524d}\u{306e}\u{8a2d}\u{8a08}\u{306f}\u{540c}\u{6642}\u{306b} 3 \u{4ef6}\u{307e}\u{3067}\u{3067}\u{3059}\u{3002}";

/// 6. What the person reads.
#[test]
fn the_read_surface_the_screen_and_the_approval_list_say_so() {
    let mut org = Org::new(
        "words",
        &[
            issue(1, 1, DECISION),
            issue(2, 1, DECISION),
            issue(3, 1, DECISION),
            issue(4, 1, DECISION),
            issue(5, 2, ""),
            issue(6, 1, "Stop line: irreversible"),
        ],
    );
    let l = org.lane(5);
    let read = org.read(l);
    for (n, first) in [(1, true), (4, true), (5, false), (6, false)] {
        let c = org.row(l, "candidates", n);
        assert_eq!(c["design_first"], json!(first), "{c}");
    }

    let list = org.approval_list(l);
    for words in [
        "admitted, starts with its design: built only after your yes",
        "Design first: for each Issue with the stop line decision: yes (nothing of it is pushed before your own yes to its design); for the others: no",
    ] {
        assert!(list.contains(words), "{words:?} in:\n{list}");
    }

    let model = |org: &Org, lang: &str| {
        let status = makiba::status_local::read(&org.db).unwrap();
        screen::model(&status, 0, &Words::new(lang))
    };
    const EN_FIRST: &str = "starts with its design; built only after your yes";
    for (lang, first) in [("en", EN_FIRST), ("ja", JA_FIRST)] {
        let m = model(&org, lang);
        let would = &m["ranges"][0]["proposal"]["would_start"];
        let detail = |n: i64| {
            would
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["issue"] == json!(n))
                .unwrap_or_else(|| panic!("no #{n}: {would}"))["detail"]
                .to_string()
        };
        assert!(detail(1).contains(first), "{}", detail(1));
        assert!(!detail(5).contains(first), "{}", detail(5));
    }

    org.ok(
        &org.person,
        "range",
        json!({"action": "approve", "id": l, "read": read,
               "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
    );
    let one = org.task(l, 1);
    assert_eq!(org.item(l, 1)["design_first"], json!(true));
    let waiting = org.item(l, 2);
    assert_eq!(waiting["design_first"], json!(true), "{waiting}");
    org.asked(&one);
    for n in [2, 3] {
        let t = org.task(l, n);
        org.asked(&t);
    }
    // The first is at work on its design; the fourth waits for a place.
    org.set_run(&one, "in_use");
    org.w
        .conn()
        .execute(
            "UPDATE pending SET status = 'withdrawn'
             WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            [&one],
        )
        .unwrap();
    org.w
        .conn()
        .execute(
            "UPDATE run_launch SET stage = 'verified'
             WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            [&one],
        )
        .unwrap();
    let detail = |m: &Value, n: i64| -> String {
        m["ranges"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["issue"] == json!(n))
            .unwrap_or_else(|| panic!("no #{n}: {}", m["ranges"]))["detail"]
            .to_string()
    };
    for (lang, only, open, first) in [
        (
            "en",
            "writing its design first",
            "waits: 3 designs are being written or wait for your yes",
            EN_FIRST,
        ),
        ("ja", JA_ONLY, JA_OPEN, JA_FIRST),
    ] {
        let m = model(&org, lang);
        assert!(detail(&m, 1).contains(only), "{}", detail(&m, 1));
        let fourth = detail(&m, 4);
        assert!(fourth.contains(open) && fourth.contains(first), "{fourth}");
    }

    for (lang, does, confirm) in [
        (
            "en",
            "For an Issue that needs your decision it writes the design, and builds only after your yes.",
            "at most 3 such designs are open at a time.",
        ),
        ("ja", JA_DOES, JA_CONFIRM),
    ] {
        let m = model(&org, lang);
        let setting = m["settings"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["project"] == json!(org.slug))
            .flat_map(|g| g["main"].as_array().unwrap())
            .find(|e| e["key"] == "triage_lane")
            .cloned()
            .unwrap();
        assert!(
            setting["does"].as_str().unwrap().ends_with(does),
            "{setting}"
        );
        let on = &setting["choices"][0]["confirm_words"];
        assert!(on.as_str().unwrap().ends_with(confirm), "{setting}");
    }
}
