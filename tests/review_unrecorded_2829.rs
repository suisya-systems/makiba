//! Issue 2829: a review round whose answer could not be recorded is not answered as passed, and no
//! earlier round of the task lets a head land after it, until a later diff round is answered as
//! passed.
//!
//! The round and the merge gate run on one ledger. The door runs in this process on the stand-in
//! base; the reader is a stand-in script that answers what the test put beside it; pull request 7
//! is the worker's branch in a local origin, and `gh` is a stand-in script. A record fails by a
//! trigger on the ledger. The merge approval mode is `acceptance`, unless a case sets the
//! project's own.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PERSON_KEY: &str = "7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

const CLEAN: &str = "FINDINGS: blocker=0 major=0 minor=0";
const MAJOR_LINE: &str = "[Major] calc.py:1 - a finding - a fix";
const MAJOR: &str = "[Major] calc.py:1 - a finding - a fix\nFINDINGS: blocker=0 major=1 minor=0";
const BLOCKER_LINE: &str = "[Blocker] calc.py:1 - it is wrong - a fix";
const BLOCKER: &str =
    "[Blocker] calc.py:1 - it is wrong - a fix\nFINDINGS: blocker=1 major=0 minor=0";
/// The reader ends with no findings line: the round is not established.
const UNFINISHED: &str = "I could not finish.";

/// The record of every `review` call fails.
const NO_ANSWER: &str = "CREATE TRIGGER t_answer BEFORE INSERT ON commands
    WHEN NEW.verb = 'review' BEGIN SELECT RAISE(ABORT, 'test: no answer'); END;";
/// The record of every round's end fails.
const NO_END: &str = "CREATE TRIGGER t_end BEFORE INSERT ON events
    WHEN NEW.kind = 'codex_round_ended' BEGIN SELECT RAISE(ABORT, 'test: no end'); END;";
const MENDED: &str = "DROP TRIGGER IF EXISTS t_answer; DROP TRIGGER IF EXISTS t_end;
    DROP TRIGGER IF EXISTS t_other;";

/// The reader. `login` and a run each wait while told to (`Org::hold`). A run then does as the
/// files beside it say: `.kill`, it ends itself by a signal; `.full`, its model is at capacity;
/// `.auth`, its login fails; else it answers with `.reply`.
const READER: &str = r#"#!/bin/sh
held() {
  if [ -e "$0.hold-$1" ] && rm "$0.hold-$1"; then
    : > "$0.waiting-$1"
    i=0
    while [ ! -e "$0.go-$1" ] && [ "$i" -lt 1200 ]; do sleep 0.02; i=$((i + 1)); done
  fi
}
if [ "$1" = login ]; then held login; exit 0; fi
echo run >> "$0.runs"
held run
if [ -e "$0.kill" ]; then kill -9 $$; fi
if [ -e "$0.full" ]; then
  echo '{"type":"error","message":"Selected model is at capacity. Please try a different model."}'
  exit 1
fi
if [ -e "$0.auth" ]; then
  echo '{"type":"error","message":"token refresh failed: refresh token was revoked (401)"}'
  exit 1
fi
cat "$0.reply"
"#;

/// The fresh session: with `.reads` beside it, it reads the diff and ends with no findings line;
/// else it fails.
const FRESH: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
if [ ! -e "$0.reads" ]; then exit 1; fi
cat > /dev/null
echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"I could not finish the review"}'
"#;

const GH: &str = r#"#!/bin/sh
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        std::fs::create_dir_all(root.join("repos")).unwrap();
        let key = root.join("config/makiba/person.key");
        write(&key, &format!("{PERSON_KEY}\n"));
        let gh = root.join("gh/gh");
        std::fs::create_dir_all(gh.parent().unwrap()).unwrap();
        common::exe::write(&gh, GH);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("gh"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
        }
        root
    })
}

fn program(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    common::exe::write(path, text);
}

/// One code run `name` of the project `name`, whose branch is pull request 7.
struct Org {
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    secretary: String,
    person: String,
    reader: PathBuf,
    fresh: PathBuf,
    base: String,
}

/// Lets a held reader go when dropped, also when an assertion before it fails.
struct Go(PathBuf);

impl Drop for Go {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "");
    }
}

/// The branch holds a test commit and its fix, both published.
fn org(name: &str) -> Org {
    let o = bare(name);
    o.commit(
        "test: add\n\nAcceptance-Test: tests/test_calc.py",
        "tests/test_calc.py",
        "def test_add():\n    assert True\n",
    );
    o.commit("The fix", "calc.py", "A = 2\n");
    o.publish();
    o
}

/// The branch holds nothing beyond the base.
fn bare(name: &str) -> Org {
    let root = root();
    let origin = root.join("origins").join(name);
    for (path, text) in [
        ("calc.py", "A = 1\n"),
        ("words/en.tsv", "key\thello\n"),
        (".makiba/word-paths", "words/\n"),
        (".github/trust-paths", "# trust\ntrusted/\n"),
        (".github/acceptance-check", "acceptance\n"),
        (".github/workflows/ci.yml", "on: push\n"),
    ] {
        write(&origin.join(path), text);
    }
    git(&origin, &["init", "-q", "-b", "main"]);
    git(&origin, &["add", "--all"]);
    git(&origin, &["commit", "-q", "-m", "base"]);
    let base = git(&origin, &["rev-parse", "HEAD"]);
    let url = format!("https://github.com/o/{name}");
    let repos = root.join("repos");
    git(&repos, &["clone", "-q", origin.to_str().unwrap(), name]);
    let clone = repos.join(name);
    git(&clone, &["remote", "set-url", "origin", &url]);
    let instead = format!("url.{}.insteadOf", origin.display());
    git(&clone, &["config", &instead, &url]);

    let state = root.join("states").join(name);
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name).join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{name}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let reader = state.join("bin/other/codex");
    let fresh = state.join("bin/same/claude");
    program(&reader, READER);
    program(&fresh, FRESH);
    // The boundary drops its own arguments and runs the reader as its child, as bubblewrap does.
    program(
        &state.join("bin/boundary/bwrap"),
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\n\"$@\"\nexit $?\n",
    );
    let gh = root.join("gh").join(name);
    std::fs::create_dir_all(&gh).unwrap();
    let door = door_on(&state);
    let o = Org {
        name: name.into(),
        repo: format!("o/{name}"),
        origin,
        gh,
        state,
        worktree,
        door,
        worker,
        secretary,
        person,
        reader,
        fresh,
        base,
    };
    o.allow(3);
    o
}

/// A door on `state`'s ledger: a second one stands for makibad after a restart.
fn door_on(state: &Path) -> Door {
    Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(state.join("bin/other/codex"), state.join("bin/same/claude"))
    .with_review_boundary(state.join("bin/boundary/bwrap"))
    .with_review_waits(vec![Duration::from_millis(5)])
}

/// A diff round's start, as the ledger holds it.
struct Start {
    id: i64,
    round: i64,
    head: String,
}

impl Start {
    /// The gate's words for a round whose answer was lost.
    fn lost(&self) -> String {
        format!(
            "diff round {} of {} (start {}) was not recorded; a later diff round must pass",
            self.round,
            &self.head[..12],
            self.id
        )
    }
}

impl Org {
    fn conn(&self) -> Connection {
        let c = Connection::open(self.state.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(30)).unwrap();
        c
    }

    fn sql(&self, sql: &str) {
        self.conn().execute_batch(sql).unwrap();
    }

    fn append(&self, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.state.join("state.db"))
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(&self.name),
                ..Default::default()
            })
            .unwrap()
    }

    /// The project's own setting `key`.
    fn set(&self, key: &str, value: &str) {
        self.append(
            "config_set",
            json!({"project": self.name, "key": key, "value": value}),
        );
    }

    fn allow(&self, rounds: i64) {
        let args = json!({"task": self.name, "kind": "diff", "allowed": rounds, "reason": "test"});
        self.door
            .handle(Some(&self.secretary), "review", args, None, true)
            .unwrap();
    }

    fn head(&self) -> String {
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    fn commit(&self, msg: &str, path: &str, text: &str) {
        write(&self.worktree.join(path), text);
        git(&self.worktree, &["add", "--all"]);
        git(&self.worktree, &["commit", "-q", "-m", msg]);
    }

    /// GitHub names `head` as pull request 7's.
    fn view(&self, head: &str) {
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        write(&self.gh.join("view.7"), &view.to_string());
    }

    /// The branch's head is pull request 7's: CI passed there and failed at each commit before.
    fn publish(&self) {
        let head = self.head();
        let tree = self.worktree.to_str().unwrap();
        git(&self.origin, &["fetch", "-q", tree, "HEAD"]);
        git(&self.origin, &["update-ref", "refs/pull/7/head", &head]);
        self.view(&head);
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        prwatch::register(&w, "pr_opened", &self.name, &self.repo, 7, &head).unwrap();
        drop(w);
        let range = format!("{}..{head}", self.base);
        for sha in git(&self.origin, &["rev-list", "--reverse", &range]).lines() {
            let (conclusion, status) = if sha == head {
                ("success", "passed")
            } else {
                ("failure", "failed")
            };
            let run = json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                             "completed_at": T1, "suite": 1});
            let made = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
            write(
                &self.gh.join(format!("{sha}.check-runs")),
                &format!("{run}\n"),
            );
            write(&self.gh.join(format!("{sha}.runs")), &format!("{made}\n"));
            self.append(
                "ci_completed",
                json!({"repo": self.repo, "pr": 7, "head_oid": sha, "status": status,
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        self.sql("UPDATE pr_watches SET status = 'completed'");
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": self.name,
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    /// What the reader answers next, after it read the diff.
    fn says(&self, text: &str) {
        let read = json!({"type": "item.completed", "item": {"type": "command_execution",
            "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}});
        let said = json!({"type": "item.completed",
                          "item": {"type": "agent_message", "text": text}});
        write(
            &self.reader.with_extension("reply"),
            &format!("{read}\n{said}\n"),
        );
    }

    fn diff_as(&self, door: &Door, idem: Option<&str>) -> Response {
        door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "diff"}),
            idem,
            true,
        )
    }

    fn diff(&self, text: &str) -> Response {
        self.says(text);
        self.diff_as(&self.door, None)
    }

    fn round(&self, text: &str) -> Value {
        self.diff(text)
            .unwrap_or_else(|e| panic!("round refused: {e:?}"))
    }

    fn clean(&self) {
        let v = self.round(CLEAN);
        assert_eq!(v["verdict"], "passed", "{v}");
    }

    /// A round whose reader says `text` and whose record fails by `triggers`, which are gone
    /// after it: its error's words and its start.
    fn lose(&self, text: &str, triggers: &str) -> (String, Start) {
        self.sql(triggers);
        let r = self.diff(text);
        self.sql(MENDED);
        (not_recorded(&r), self.start())
    }

    /// The reader waits at `at` (`login`, before the round is admitted, or `run`) until the
    /// answer is dropped.
    fn hold(&self, at: &str) -> Go {
        for old in ["waiting", "go"] {
            let _ = std::fs::remove_file(self.reader.with_extension(format!("{old}-{at}")));
        }
        write(&self.reader.with_extension(format!("hold-{at}")), "");
        Go(self.reader.with_extension(format!("go-{at}")))
    }

    fn wait_held(&self, at: &str) {
        let mark = self.reader.with_extension(format!("waiting-{at}"));
        let since = Instant::now();
        while !mark.exists() {
            assert!(since.elapsed() < WAIT, "the reader never waited at {at}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn mark(&self, name: &str) {
        write(&self.reader.with_extension(name), "");
    }

    fn unmark(&self, name: &str) {
        std::fs::remove_file(self.reader.with_extension(name)).unwrap();
    }

    fn reader_runs(&self) -> usize {
        std::fs::read_to_string(self.reader.with_extension("runs"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// The task's newest diff start.
    fn start(&self) -> Start {
        let (id, p) = self.events("codex_round_started").pop().unwrap();
        Start {
            id,
            round: p["round"].as_i64().unwrap(),
            head: p["head"].as_str().unwrap().into(),
        }
    }

    /// The (id, payload) of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (id, p) = r.unwrap();
                (id, serde_json::from_str(&p).unwrap())
            })
            .collect()
    }

    /// The ends of the round `s`.
    fn ends(&self, s: &Start) -> Vec<Value> {
        self.events("codex_round_ended")
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| p["started"] == s.id)
            .collect()
    }

    /// The newest recorded diff answer, with its command's id.
    fn answer(&self) -> (i64, Value) {
        self.conn()
            .query_row(
                "SELECT id, json_extract(result_json, '$.result') FROM commands
                 WHERE verb = 'review' AND status = 'done' AND actor = ?1 ORDER BY id DESC LIMIT 1",
                [format!("w-{}", self.name)],
                |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
            )
            .map(|(id, t)| (id, serde_json::from_str(&t).unwrap()))
            .unwrap()
    }

    fn gate_of(&self, door: &Door) -> Value {
        let args = json!({"repo": self.repo, "pr": 7, "head": self.head()});
        door.handle(Some(&self.person), "gate", args, None, false)
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    fn passes(&self) {
        let v = self.gate_of(&self.door);
        assert_eq!(v["verdict"], "passed", "{v}");
    }

    /// The gate of `door` refuses the head because `s` was lost.
    fn refuses_at(&self, door: &Door, s: &Start) {
        let v = self.gate_of(door);
        assert_eq!(v["verdict"], "review_missing", "{v}");
        assert_eq!(v["review"]["state"], "not-established", "{v}");
        assert!(v["reason"].as_str().unwrap().contains(&s.lost()), "{v}");
    }

    fn refuses(&self, s: &Start) {
        self.refuses_at(&self.door, s);
    }

    /// The secretary asks for the landing of the head.
    fn request(&self) -> Value {
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head()});
        self.door
            .handle(Some(&self.secretary), "merge", args, None, false)
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn context(&self, id: &Value) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id.as_i64().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Make the run one of a range approved under `acceptance`: a refusal is the person's stop.
    fn in_range(&self) {
        self.sql(&format!(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = '{0}'), '[1]', 1, 5, 'h', 'secretary',
                     'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'));
             UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = '{0}';",
            self.name
        ));
    }

    /// The person passes the newest stop of the gate.
    fn pass(&self) {
        let id: i64 = self
            .conn()
            .query_row(
                "SELECT max(id) FROM pending WHERE status = 'escalated'
                   AND json_extract(context_json, '$.stop_line') = 'gate'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let shown = self.context(&json!(id))["pass"]["case_sum"].clone();
        let args = json!({"id": id, "shown": shown});
        let v = self
            .door
            .handle(Some(&self.person), "pass", args, None, false)
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        assert_eq!(v["status"], "passed", "{v}");
    }

    fn refused(&self, s: &Start) {
        let v = self.request();
        assert_eq!(v["status"], "refused", "{v}");
        assert!(v["reason"].as_str().unwrap().contains(&s.lost()), "{v}");
    }

    /// The request waits for the person: the context of its entry.
    fn waits(&self) -> Value {
        let v = self.request();
        assert_eq!(v["status"], "pending", "{v}");
        assert!(self.events("merge_attempted").is_empty(), "{v}");
        self.context(&v["pending_id"])
    }
}

/// The words of the error a round with no record is answered with.
fn not_recorded(r: &Response) -> String {
    match r {
        Err(e) if e.message.contains("REVIEW_ROUND_NOT_RECORDED") => {
            assert!(e.hint.contains("call review once more"), "{e:?}");
            assert!(e.hint.contains("report blocked"), "{e:?}");
            e.message.clone()
        }
        other => panic!("a round with no record was answered: {other:?}"),
    }
}

/// The gate's line of what the round recorded as `(id, answer)` left, one finding.
fn left_line((id, answer): &(i64, Value), finding: &str) -> String {
    format!(
        "review of {}: passed by codex but it left 1 finding(s) to fix (review {id}): {finding}",
        &answer["head"].as_str().unwrap()[..12]
    )
}

fn warned(context: &Value, line: &str) {
    let warnings = context["warnings"].as_array().unwrap();
    assert!(warnings.contains(&json!(line)), "no {line:?}: {context}");
}

/// 1. The record of the answer fails. The worker is not told `passed` but what the reader found
///    and what to do; the gate refuses the head the round before it had cleared, until a later
///    round passes. While the round ran, the gate judged as before it.
#[test]
fn a_round_whose_answer_was_not_recorded_is_not_passed_and_holds_the_head() {
    let o = org("un-row");
    o.clean();
    o.passes();
    o.says(MAJOR);
    let go = o.hold("run");
    let r = std::thread::scope(|s| {
        let go = go;
        let round = s.spawn(|| o.diff_as(&o.door, None));
        o.wait_held("run");
        o.passes();
        o.sql(NO_ANSWER);
        drop(go);
        round.join().unwrap()
    });
    o.sql(MENDED);
    let words = not_recorded(&r);
    assert!(
        words.contains("is not passed and is not counted"),
        "{words}"
    );
    assert!(words.contains("until a later diff round passes"), "{words}");
    assert!(words.contains(MAJOR_LINE), "{words}");
    let lost = o.start();
    let ends = o.ends(&lost);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0]["verdict"], "not-established", "{ends:?}");
    assert_eq!(ends[0]["cause"], "unrecorded", "{ends:?}");
    assert_eq!(ends[0]["counted"], false, "{ends:?}");
    o.refuses(&lost);
    let v = o.round(CLEAN);
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], lost.round, "{v}");
    o.passes();
}

/// 2. The end cannot be written either. The start alone holds the head: at once, after a restart,
///    while the next round is prepared and while it runs. A next round that is not established
///    does not free the head; one that passes does.
#[test]
fn a_round_with_no_end_either_holds_the_head_until_a_round_passes() {
    let o = org("un-end");
    o.clean();
    let (words, lost) = o.lose(MAJOR, &format!("{NO_ANSWER}{NO_END}"));
    assert!(!words.contains("is not counted"), "{words}");
    assert!(o.ends(&lost).is_empty());
    o.refuses(&lost);
    o.refuses_at(&door_on(&o.state), &lost);

    o.says(UNFINISHED);
    let (login, run) = (o.hold("login"), o.hold("run"));
    let v = std::thread::scope(|s| {
        let (login, run) = (login, run);
        let round = s.spawn(|| o.diff_as(&o.door, None));
        o.wait_held("login");
        o.refuses(&lost);
        drop(login);
        o.wait_held("run");
        o.refuses(&lost);
        drop(run);
        round.join().unwrap().unwrap()
    });
    assert_eq!(v["verdict"], "not-established", "{v}");
    let ends = o.ends(&lost);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0]["cause"], "stopped", "{ends:?}");
    o.refuses(&lost);
    o.clean();
    o.passes();
}

/// 3. The person let a refusal go before the round was lost, one for a round that was not
///    established. That pass holds for no refusal after the loss, nor does a pass of one lost round
///    for another's.
#[test]
fn a_pass_from_before_the_loss_or_of_another_loss_lets_nothing_through() {
    let o = org("un-pass");
    o.in_range();
    let v = o.round(UNFINISHED);
    assert_eq!(v["verdict"], "not-established", "{v}");
    let v = o.request();
    assert_eq!(v["status"], "refused", "{v}");
    assert_eq!(v["review"]["state"], "not-established", "{v}");
    o.pass();
    let (_, first) = o.lose(CLEAN, NO_ANSWER);
    o.refused(&first);
    o.pass();
    let (_, second) = o.lose(CLEAN, NO_ANSWER);
    assert_ne!(first.id, second.id);
    o.refused(&second);
    assert!(o.events("merge_attempted").is_empty());
}

/// 4. A recorded round left a Major. Neither a lost round nor one that is not established hides
///    it: the refusal names it, and with the person's pass the head waits for the approval of the
///    entry that lists it, by the head, the reader and the record of the round that found it.
#[test]
fn a_finding_left_before_the_loss_still_needs_the_persons_approval() {
    let o = org("un-left");
    o.in_range();
    let v = o.round(MAJOR);
    assert_eq!(v["verdict"], "passed", "{v}");
    let line = left_line(&o.answer(), MAJOR_LINE);
    let (_, lost) = o.lose(CLEAN, NO_ANSWER);
    let v = o.round(UNFINISHED);
    assert_eq!(v["verdict"], "not-established", "{v}");
    o.refused(&lost);
    o.pass();
    let entry = o.waits();
    warned(&entry, &line);

    // A new head no round has read: refused as stale, and the finding is still named.
    o.commit("More", "calc.py", "A = 3\n");
    o.publish();
    let v = o.gate_of(&o.door);
    assert_eq!(v["review"]["state"], "stale", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(&line), "{v}");
    assert!(reason.contains(&lost.lost()), "{v}");
}

/// 4, for a round that left only a Blocker, which the state `blockers` said until the loss: the
/// refusal names it under `acceptance`, and the person's entry does under `human`.
#[test]
fn a_blocker_left_before_the_loss_is_shown_in_both_modes() {
    let o = org("un-blocker");
    let v = o.round(BLOCKER);
    assert_eq!(v["findings"]["blocker"], 1, "{v}");
    let line = left_line(&o.answer(), BLOCKER_LINE);
    let (_, lost) = o.lose(CLEAN, NO_ANSWER);
    let v = o.gate_of(&o.door);
    assert_eq!(v["verdict"], "review_missing", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains(&line), "{v}");
    assert!(reason.contains(&lost.lost()), "{v}");
    o.set("merge_approval_mode", "human");
    let entry = o.waits();
    warned(&entry, &line);
    warned(
        &entry,
        &format!("review of {}: {}", &lost.head[..12], lost.lost()),
    );
}

/// 5. A change of words alone gets a short round past the maximum when the last counted round is
///    clear. A lost round is not counted, and what it found no one knows: no short round runs.
#[test]
fn no_short_round_runs_while_a_round_is_lost() {
    let words_past_the_maximum = |o: &Org| {
        o.allow(1);
        o.set("review_diff_rounds_max", "1");
        o.commit("Words", "words/en.tsv", "key\thello there\n");
        o.diff(CLEAN)
    };
    let o = org("un-short-none-lost");
    o.clean();
    let v = words_past_the_maximum(&o).unwrap();
    assert_eq!(v["extension"]["form"], "words-only", "{v}");

    let o = org("un-short");
    o.clean();
    let (_, lost) = o.lose(MAJOR, NO_ANSWER);
    assert_eq!(o.ends(&lost)[0]["counted"], false);
    match words_past_the_maximum(&o) {
        Err(e) if e.kind == ErrorKind::Conflict => {
            assert!(e.message.contains("REVIEW_ROUND_DENIED"), "{e:?}")
        }
        other => panic!("a round ran past the maximum: {other:?}"),
    }
}

/// 6. Three lost rounds of a task are not counted; the fourth is, so a ledger that takes no answer
///    does not run readers without end.
#[test]
fn three_lost_rounds_are_not_counted_and_the_fourth_is() {
    let o = org("un-count");
    for n in 1..=4 {
        let (words, lost) = o.lose(CLEAN, NO_ANSWER);
        let ends = o.ends(&lost);
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0]["cause"], "unrecorded", "{ends:?}");
        assert_eq!(ends[0]["counted"], n == 4, "round {n}: {ends:?}");
        assert_eq!(words.contains("is not counted"), n < 4, "{words}");
        assert_eq!(lost.round, 1);
    }
    assert_eq!(o.round(CLEAN)["round"], 2);
}

/// 7. The words the person and the secretary read: the entry for a change of makiba's lists alone
///    has the warning in both languages, and the done report's review line says it.
#[test]
fn the_entry_and_the_done_report_name_the_lost_round() {
    let o = bare("un-words");
    o.commit("lists", ".makiba/serial-folders", "src/\n");
    o.publish();
    o.clean();
    let (_, lost) = o.lose(CLEAN, NO_ANSWER);
    let entry = o.waits();
    let head = &lost.head[..12];
    let en = format!("review of {head}: {}", lost.lost());
    warned(&entry, &en);
    let lines = |lang| makiba::warning_words::lines(lang, &[en.as_str()], &json!([part(&entry)]));
    assert_eq!(lines("en"), [en.as_str()]);
    let ja = format!(
        "{head} \u{306e}\u{30ec}\u{30d3}\u{30e5}\u{30fc}: {head} \u{3092}\u{8aad}\u{3093}\u{3060} \
         {} \u{56de}\u{76ee}\u{306e}\u{5dee}\u{5206}\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{ff08}\
         \u{958b}\u{59cb}\u{306e}\u{8a18}\u{9332} {}\u{ff09}\u{306f}\u{3001}\u{7d50}\u{679c}\
         \u{3092}\u{8a18}\u{9332}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\
         \u{3002}\u{3053}\u{306e}\u{5f8c}\u{306e}\u{5dee}\u{5206}\u{30ec}\u{30d3}\u{30e5}\u{30fc}\
         \u{304c}\u{901a}\u{308b}\u{5fc5}\u{8981}\u{304c}\u{3042}\u{308a}\u{307e}\u{3059}",
        lost.round, lost.id
    );
    assert_eq!(lines("ja"), [ja]);

    let args = json!({"state": "done", "task": o.name, "text": "all done",
                      "lessons": "Lessons: none matched"});
    o.door
        .handle(Some(&o.worker), "report", args, None, true)
        .unwrap();
    let body: String = o
        .conn()
        .query_row(
            "SELECT body FROM messages WHERE kind = 'report_done' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let said = format!("review of {head}: not established ({})", lost.lost());
    assert!(body.contains(&said), "{body}");
}

/// The part of the entry's warning of a lost round.
fn part(entry: &Value) -> &Value {
    entry["warning_parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["key"] == "review_lost")
        .unwrap_or_else(|| panic!("no such part: {entry}"))
}

/// 8. A round cut short with no answer whose record fails: the error says why there is none, and
///    claims no answer of a reader.
#[test]
fn a_cut_round_that_is_lost_gives_its_reason() {
    let o = org("un-cut");
    o.mark("kill");
    let (words, _) = o.lose(CLEAN, NO_ANSWER);
    assert!(words.contains("Its reader gave no answer: "), "{words}");
    assert!(!words.contains("no reason is known"), "{words}");
    assert!(!words.contains("What its reader said"), "{words}");
}

/// 9. No answer is given that the ledger does not hold, however a write fails: with the whole
///    transaction rolled back, or passed over with no error at all.
#[test]
fn no_answer_is_given_that_the_ledger_does_not_hold() {
    let o = org("un-forms");
    let on = |table: &str, when: &str, raise: &str| {
        format!(
            "CREATE TRIGGER t_other BEFORE INSERT ON {table} WHEN {when}
             BEGIN SELECT RAISE({raise}); END;"
        )
    };
    let end = "NEW.kind = 'codex_round_ended'";
    let row = "NEW.verb = 'review'";
    o.lose(CLEAN, &on("events", end, "ROLLBACK, 'test: rolled back'"));
    o.lose(CLEAN, &on("events", end, "IGNORE"));
    o.lose(CLEAN, &on("commands", row, "IGNORE"));
    o.mark("full");
    let unavailable = "NEW.kind = 'codex_round_unavailable'";
    o.lose(
        CLEAN,
        &on("events", unavailable, "ROLLBACK, 'test: rolled back'"),
    );
    o.unmark("full");

    // The notice of a login trouble is no part of the answer.
    o.mark("auth");
    write(&o.fresh.with_extension("reads"), "");
    let notice = "NEW.kind = 'notice'";
    o.sql(&on("messages", notice, "ROLLBACK, 'test: rolled back'"));
    let v = o.round(CLEAN);
    o.sql(MENDED);
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let (_, held) = o.answer();
    assert_eq!(held["round"], v["round"], "{held}");
    assert_eq!(held["reader"], v["reader"], "{held}");
    let ends = o.ends(&o.start());
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0]["verdict"], v["verdict"], "{ends:?}");
    o.unmark("auth");

    // A start that is not there: no reader runs.
    let (runs, starts) = (o.reader_runs(), o.events("codex_round_started").len());
    o.sql(&on("events", "NEW.kind = 'codex_round_started'", "IGNORE"));
    let r = o.diff(CLEAN);
    o.sql(MENDED);
    assert!(r.is_err(), "{r:?}");
    assert_eq!(o.reader_runs(), runs);
    assert_eq!(o.events("codex_round_started").len(), starts);
}

/// 10. The ledger of a makibad from before this rule, whose rows name no start: a round it cut off
///     by its stop holds the head, and so does one it answered as passed with no row. With the row
///     there, the round is answered.
#[test]
fn a_round_an_older_makibad_lost_holds_the_head() {
    let o = org("un-older");
    o.clean();
    o.sql(
        "UPDATE commands SET result_json = json_remove(result_json, '$.result.started')
          WHERE verb = 'review'",
    );
    o.passes();
    let (_, first) = o.answer();
    let start = |round: i64| {
        o.append(
            "codex_round_started",
            json!({"task": o.name, "mode": "diff", "round": round, "allowed": 3,
                   "base": first["base"], "head": first["head"], "ended_recorded": true}),
        );
        o.start()
    };
    let end = |s: &Start, verdict: Value, counted: bool, cause: Value| {
        let mut p = json!({"task": o.name, "mode": "diff", "round": s.round, "head": s.head,
                           "started": s.id, "counted": counted});
        if !verdict.is_null() {
            p["verdict"] = verdict;
        }
        if !cause.is_null() {
            p["cause"] = cause;
        }
        o.append("codex_round_ended", p);
    };
    let row = |s: &Start| {
        let mut a = first.clone();
        a["round"] = json!(s.round);
        o.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [format!("w-{}", o.name), json!({"result": a}).to_string()],
            )
            .unwrap();
    };
    let stopped = start(2);
    end(&stopped, Value::Null, false, json!("stopped"));
    o.refuses(&stopped);
    let unwritten = start(2);
    end(&unwritten, json!("passed"), true, Value::Null);
    o.refuses(&unwritten);
    row(&unwritten);
    o.passes();
}

/// 11. The worker's call is made again with the same idem while its round runs. The refusal of the
///     second does not take the key, so the round's answer is recorded and given again; and after
///     a lost round the same idem runs a new one.
#[test]
fn a_call_repeated_while_its_round_runs_does_not_lose_the_answer() {
    let o = org("un-idem");
    o.says(CLEAN);
    let go = o.hold("run");
    let r = std::thread::scope(|s| {
        let go = go;
        let round = s.spawn(|| o.diff_as(&o.door, Some("i1")));
        o.wait_held("run");
        match o.diff_as(&o.door, Some("i1")) {
            Err(e) if e.kind == ErrorKind::Conflict => {
                assert!(e.message.contains("is running"), "{e:?}")
            }
            other => panic!("two rounds at once: {other:?}"),
        }
        drop(go);
        round.join().unwrap().unwrap()
    });
    assert_eq!(r["verdict"], "passed", "{r}");
    let (_, held) = o.answer();
    assert_eq!(held["head"], r["head"], "{held}");
    assert_eq!(held["verdict"], "passed", "{held}");
    assert_eq!(o.diff_as(&o.door, Some("i1")).unwrap(), r);
    assert_eq!(o.events("codex_round_started").len(), 1);

    o.sql(NO_ANSWER);
    not_recorded(&o.diff_as(&o.door, Some("i2")));
    o.sql(MENDED);
    let v = o.diff_as(&o.door, Some("i2")).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(o.events("codex_round_started").len(), 3);
    o.passes();
}
