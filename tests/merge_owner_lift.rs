//! Issue 682 (docs/design/merge-act.md section 13): the owner's lift goes through `makiba merge
//! approve`. A pull request whose only failed check is `acceptance`, failed only because the pull
//! request changed `.github/` after its test commit, gives a pending merge entry that names the
//! lift; the person's approval, checked again, takes `acceptance` off the branch's required checks,
//! lands the pull request bound to its head, and always puts back exactly the list it read, with
//! the act recorded (`merge_lift_ended`).
//!
//! - The verdict raises one entry under both modes, and holds only when every other required check
//!   passed at head from the app it names, the acceptance job's log has only the checker's own lines
//!   for such a failure, the checker itself did not change, and a diff review passed at head.
//! - `approve` takes the check off, enqueues (or lands) bound to the head, puts the list back and
//!   records it; makibad's other attempts in the repository wait meanwhile.
//! - A moved head or a changed verdict refuses and changes nothing; so does a merge queue that is
//!   not empty, or another open attempt of the repository.
//! - A landing that fails still puts the list back; so does a stop after the check was taken off,
//!   and so does the next start after a lift an earlier start left open.
//! - A restore that fails, or a list someone else changed, is told loudly, asks the person, and
//!   holds makibad's merges in the repository until a read shows the check required again.
//! - An entry of another kind is approved as before: no branch protection is read or written.
//!
//! The fixture is that of tests/acceptance_approved.rs (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, the door in process), with a stand-in `gh` (made
//! through tests/common/exe.rs) that also keeps branch protection in a file, serves the merge
//! queue and the pull request's GraphQL read, and logs every call. makibad's merge pass runs in
//! process (`Merge::pass`, `Merge::stop`), as in tests/merge_act.rs. Nothing reaches GitHub.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::merge::{self, Merge};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-29T03:00:00Z";
const ACTIONS: i64 = 15368;
const STAMP: &str = "2026-11-29T03:04:23.8170690Z";
const MERGE_SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdef0123";
const RULE4: &str = " changed after the test commit (declared tests, paths the test commit changed, test infrastructure by file name anywhere, test files outside tests/common/ and tests/fixtures/, .github/ and this script are protected)";

/// The stand-in for `gh`. The case's folder is named by the repository in the arguments
/// (`--repo o/<name>`, `repos/o/<name>/...`, `name=<name>`, or the node id `id=PR_<name>`). Every
/// call is logged in `calls`, one line each.
/// - `pr view <n>` prints `view.<n>`; the CI reads print `<sha>.checks`, `.surface`, `.status`,
///   `.runs`, `.going`; a job's log prints `log.<id>`.
/// - Branch protection: a GET of `.../protection/required_status_checks` prints `protection.json`;
///   a PATCH with `--input <file>` logs the file's text (`patch <text>`), waits while `hold.patch`
///   exists (having made `at.patch`), and, when the text names `acceptance` (a restore) while
///   `patch.fail` holds a number above 0, counts it down and fails; otherwise the text becomes
///   `protection.json`.
/// - GraphQL: the merge queue read prints `queue.json`; the enqueue waits while `hold.enqueue`
///   exists (having made `at.enqueue`), copies `on.enqueue` over `protection.json` when there is
///   one, prints `enqueue.out` and exits with `enqueue.exit`; any other query prints `read.json`.
/// - The REST merge prints `put.out` and exits with `put.exit`.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""; ep=""; input=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  if [ "$prev" = "--input" ]; then input=$a; fi
  case "$a" in
    repos/*) ep=$a; r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
    id=PR_*) name=${a#id=PR_} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *"-X PATCH"*protection/required_status_checks*)
    body=$(cat "$input"); echo "patch $body" >> "$dir/calls"
    touch "$dir/at.patch"
    while [ -e "$dir/hold.patch" ]; do sleep 0.02; done
    case "$body" in
      *'"acceptance"'*)
        n=$(cat "$dir/patch.fail" 2>/dev/null || echo 0)
        if [ "$n" -gt 0 ]; then echo $((n - 1)) > "$dir/patch.fail"; echo "HTTP 500" >&2; exit 1; fi ;;
    esac
    printf '%s' "$body" > "$dir/protection.json"; cat "$dir/protection.json"; exit 0 ;;
  *protection/required_status_checks*) cat "$dir/protection.json"; exit 0 ;;
  *enqueuePullRequest*)
    touch "$dir/at.enqueue"
    while [ -e "$dir/hold.enqueue" ]; do sleep 0.02; done
    if [ -e "$dir/on.enqueue" ]; then cp "$dir/on.enqueue" "$dir/protection.json"; fi
    cat "$dir/enqueue.out"; exit "$(cat "$dir/enqueue.exit")" ;;
  *"mergeQueue(branch"*) cat "$dir/queue.json"; exit 0 ;;
  *"-X PUT"*) cat "$dir/put.out"; exit "$(cat "$dir/put.exit")" ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
esac
case "$ep" in
  */actions/jobs/*/logs) id=${ep#*/actions/jobs/}; id=${id%%/*}; cat "$dir/log.$id"; exit 0 ;;
  *check-runs?filter=all*) kind=checks ;;
  *check-runs*) kind=surface ;;
  */status*) kind=status ;;
  *event=pull_request*) kind=runs ;;
  */actions/runs*) kind=going ;;
  *) echo "unexpected call" >> "$dir/calls"; exit 2 ;;
esac
case "$ep" in
  */commits/*) sha=${ep#*/commits/}; sha=${sha%%/*} ;;
  *) sha=${ep#*head_sha=}; sha=${sha%%&*} ;;
esac
if [ -e "$dir/$sha.$kind" ]; then cat "$dir/$sha.$kind"; fi
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
/// The mode is this process's environment: one test body at a time.
static MODE: Mutex<()> = Mutex::new(());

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
            std::env::set_var(makiba::daemon::gate::READ_WAIT_ENV, "0");
            std::env::set_var(merge::LIFT_RETRY_ENV, "50");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// `body` once under each merge approval mode, with a case name of its own for each.
fn both(name: &str, body: impl Fn(&str)) {
    let _held = MODE.lock().unwrap_or_else(|e| e.into_inner());
    init();
    for (mode, tag) in [("acceptance", "a"), ("human", "h")] {
        // SAFETY: every test body runs under the lock `MODE`.
        unsafe { std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", mode) };
        body(&format!("{name}-{tag}"));
    }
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

/// Branch protection's required checks as GitHub answers them (and as they must come back).
fn served() -> Value {
    json!({"strict": false, "checks": [
        {"context": "acceptance", "app_id": ACTIONS},
        {"context": "lint", "app_id": ACTIONS},
        {"context": "real-base", "app_id": ACTIONS},
        {"context": "tests", "app_id": ACTIONS},
    ]})
}

/// `served()` without `acceptance`: what the lift sets while it lands.
fn dropped() -> Value {
    json!({"strict": false, "checks": [
        {"context": "lint", "app_id": ACTIONS},
        {"context": "real-base", "app_id": ACTIONS},
        {"context": "tests", "app_id": ACTIONS},
    ]})
}

/// One pull request's world: an origin, the project's clone, `state.db`, the door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    test_commit: String,
    head: String,
}

impl Case {
    /// PR 7 of task `t1` into `main`. The base names the check `acceptance`; the test commit
    /// declares `tests/answer.rs` and its CI failed (`acceptance` and `tests`); the fix follows with
    /// a change of `.github/workflows/ci.yml`. At head `acceptance` (job 501) failed with the
    /// checker's lines for that change alone, and `tests`, `lint` and `real-base` passed (app
    /// 15368); CI failed there. The worker's diff review passed at head. Branch protection requires
    /// `served()`; the queue is empty; `queue` says whether the branch requires the merge queue.
    fn new(name: &str, queue: bool) -> Case {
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
            test_commit: String::new(),
            head: String::new(),
        };
        c.commit(
            "base",
            &[
                ("src/lib.rs", "pub fn answer() -> u32 { 41 }\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
                ("scripts/acceptance-check.sh", "#!/bin/sh\necho base\n"),
                ("tests/common/x.rs", "pub fn x() {}\n"),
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
        c.git(&["checkout", "-q", "-b", "feature"]);
        c.test_commit = c.commit(
            "test\n\nAcceptance-Test: tests/answer.rs",
            &[(
                "tests/answer.rs",
                "#[test]\nfn a() { assert_eq!(makiba_answer(), 42); }\n",
            )],
        );
        let m = c.test_commit.clone();
        c.ci_at(
            &m,
            &[
                ("acceptance", "failure", 401),
                ("tests", "failure", 402),
                ("lint", "success", 403),
                ("real-base", "failure", 404),
            ],
        );
        c.ci_row("failed", &m);
        c.head = c.commit(
            "fix, and the workflow",
            &[
                ("src/lib.rs", "pub fn answer() -> u32 { 42 }\n"),
                (
                    ".github/workflows/ci.yml",
                    "on: pull_request\npermissions: {}\n",
                ),
            ],
        );
        let h = c.head.clone();
        c.publish_at(7, &h);
        c.passed_but_acceptance(&h);
        c.log(501, &c.lift_log());
        c.ci_row("failed", &h);
        c.watched(7, &h);
        c.reviewed(&h);
        c.protection(&served());
        c.queue(&[]);
        c.read(&h, queue);
        c.enqueue_answer(
            &json!({"data": {"enqueuePullRequest": {"mergeQueueEntry": {"id": "MQE_1", "state": "QUEUED", "position": 1}}}}),
            0,
        );
        let body = json!({"sha": MERGE_SHA, "merged": true, "message": "Pull Request successfully merged"});
        c.file(
            "put.out",
            &format!("HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n{body}\n"),
        );
        c.file("put.exit", "0");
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
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.gh.join(name), text).unwrap();
    }

    fn remove(&self, name: &str) {
        let _ = std::fs::remove_file(self.gh.join(name));
    }

    /// Publish `head` as PR `pr`'s head into `main`.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("https://github.com/{}/pull/{pr}", self.repo),
                          "baseRefName": "main", "headRefOid": head});
        self.file(&format!("view.{pr}"), &view.to_string());
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.file(&format!("{sha}.{kind}"), &text);
    }

    /// CI at `sha`: each `(name, conclusion, id)` a completed check run of the pull request's
    /// workflow run (workflow 1, suite 1, base C) by the app 15368; the surface shows each.
    fn ci_at(&self, sha: &str, runs: &[(&str, &str, i64)]) {
        self.ci_by(sha, runs, ACTIONS);
    }

    fn ci_by(&self, sha: &str, runs: &[(&str, &str, i64)], app: i64) {
        let checks: Vec<Value> = runs
            .iter()
            .map(|(name, c, id)| {
                json!({"app": app, "name": name, "conclusion": c, "completed_at": T1,
                       "suite": 1, "id": id})
            })
            .collect();
        self.answer(sha, "checks", &checks);
        let surface: Vec<Value> = runs
            .iter()
            .map(|(name, c, id)| {
                json!({"name": name, "status": "completed", "conclusion": c, "id": id,
                       "app": "github-actions"})
            })
            .collect();
        self.answer(sha, "surface", &surface);
        self.answer(
            sha,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
        self.answer(sha, "going", &[json!({"status": "completed"})]);
        self.answer(sha, "status", &[]);
    }

    /// At `head`: `acceptance` failed, `tests`, `lint` and `real-base` passed.
    fn passed_but_acceptance(&self, head: &str) {
        self.ci_at(
            head,
            &[
                ("acceptance", "failure", 501),
                ("tests", "success", 502),
                ("lint", "success", 503),
                ("real-base", "success", 504),
            ],
        );
    }

    /// The checker's lines for a run whose only failure is the change of ci.yml after M.
    fn lift_log(&self) -> Vec<String> {
        vec![
            format!(
                "acceptance-check: test commit {} declares: tests/answer.rs",
                self.test_commit
            ),
            "acceptance-check: building answer at the test commit in target folder /w/t/target"
                .into(),
            "acceptance-check: tests/answer.rs fails at the test commit (expected)".into(),
            "acceptance-check: tests/answer.rs passes at head".into(),
            format!("acceptance-check: .github/workflows/ci.yml{RULE4}"),
            "acceptance-check: approvals not read: a failure is not approvable".into(),
            "acceptance-check: not approvable".into(),
        ]
    }

    /// Job `id`'s log in downloaded form: each line after a runner timestamp.
    fn log(&self, id: i64, lines: &[String]) {
        let mut text = String::from("\u{feff}");
        text.push_str(&format!("{STAMP} running the acceptance check\n"));
        for l in lines {
            text.push_str(&format!("{STAMP} {l}\n"));
        }
        text.push_str(&format!("{STAMP}   indented test output: anything\n"));
        text.push_str(&format!("{STAMP} ACCEPTANCE: fail\n"));
        self.file(&format!("log.{id}"), &text);
    }

    fn protection(&self, v: &Value) {
        self.file("protection.json", &v.to_string());
    }

    fn protection_now(&self) -> Value {
        let text = std::fs::read_to_string(self.gh.join("protection.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// The merge queue of `main`: the pull requests in it.
    fn queue(&self, prs: &[i64]) {
        let nodes: Vec<Value> = prs
            .iter()
            .enumerate()
            .map(|(i, n)| json!({"position": i + 1, "pullRequest": {"number": n}}))
            .collect();
        let v = json!({"data": {"repository": {"mergeQueue": {"entries": {
            "pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": nodes}}}}});
        self.file("queue.json", &v.to_string());
    }

    /// The act's GraphQL read of PR 7: open at `head` into `main`.
    fn read(&self, head: &str, queue: bool) {
        let name = self.repo.split('/').nth(1).unwrap();
        let v = json!({"data": {"repository": {"pullRequest": {
            "id": format!("PR_{name}"), "state": "OPEN", "headRefOid": head, "baseRefName": "main",
            "isMergeQueueEnabled": queue, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null}}}});
        self.file("read.json", &v.to_string());
    }

    fn enqueue_answer(&self, v: &Value, exit: i32) {
        self.file("enqueue.out", &v.to_string());
        self.file("enqueue.exit", &exit.to_string());
    }

    /// A `ci_completed` row of PR 7, written as the PR watch writes it.
    fn ci_row(&self, status: &str, head: &str) {
        self.event(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                   "fail_count": 1, "pending_count": 0, "total_checks": 4, "probe_attempts": 1}),
        );
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap()
    }

    /// The code task `t1` and a watch tying it to PR `pr` at `head`.
    fn watched(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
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
    }

    /// A passed diff review of `head` by t1's worker.
    fn reviewed(&self, head: &str) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    fn unreview(&self) {
        self.conn()
            .execute("DELETE FROM commands WHERE verb = 'review'", [])
            .unwrap();
    }

    /// The secretary's `merge` request for PR 7 at head by squash.
    fn request(&self) -> Result<Value, DoorError> {
        self.door.handle(
            Some(&self.secretary),
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head, "method": "squash"}),
            None,
            true,
        )
    }

    /// A request that must answer `pending`: the entry's id.
    fn pending(&self) -> i64 {
        let v = self.request().unwrap_or_else(|e| panic!("merge: {e:?}"));
        assert_eq!(v["status"], json!("pending"), "{v}");
        v["pending_id"].as_i64().unwrap()
    }

    /// What `makiba merge approve <id>` prints, read as the CLI reads it.
    fn printed(&self, id: i64) -> String {
        makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"))
    }

    /// The person's approval of entry `id` as printed now (the CLI sends no signature: the entry
    /// asks none).
    fn approve(&self, id: i64) -> Result<Value, DoorError> {
        assert!(
            makiba::status_local::merge_entry_approval(&self.db, id)
                .unwrap()
                .is_none(),
            "a lift entry asks no signature"
        );
        self.door.handle(
            Some(&self.person),
            "merge",
            json!({"action": "approve", "id": id, "shown": sha256_hex(&self.printed(id))}),
            None,
            false,
        )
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

    fn status_of(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn open_merge_entries(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM pending WHERE kind = 'merge' AND status = 'open'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The open pending questions: (id, question).
    fn questions(&self) -> Vec<(i64, String)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, question FROM pending WHERE kind = 'question' AND status = 'open' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
        .map(|r| {
            let (id, t) = r.unwrap();
            (id, serde_json::from_str(&t).unwrap())
        })
        .collect()
    }

    fn count(&self, kind: &str) -> usize {
        self.events(kind).len()
    }

    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.gh.join("calls")).unwrap_or_default()
    }

    /// The calls that write to GitHub: a PATCH (its logged text follows as `patch <text>`), a
    /// REST merge or an enqueue.
    fn writes(&self) -> Vec<String> {
        self.calls()
            .lines()
            .filter(|l| {
                l.starts_with("patch ") || l.contains("-X PUT") || l.contains("enqueuePullRequest")
            })
            .map(String::from)
            .collect()
    }

    /// The texts of the PATCHes that put `acceptance` back.
    fn restoring_patches(&self) -> usize {
        self.calls()
            .lines()
            .filter(|l| l.starts_with("patch ") && l.contains("\"acceptance\""))
            .count()
    }

    /// Whether any call so far names PR `n` in a GraphQL read (`number=<n>`).
    fn read_pr(&self, n: i64) -> bool {
        self.calls()
            .lines()
            .any(|l| l.contains(&format!("number={n}")))
    }

    /// A `merge_attempted` of PR `pr` of this start, outside the door, as the door writes one.
    fn attempt_of(&self, pr: i64, head: &str, boot: &str, lift: Option<Value>) -> i64 {
        let mut payload = json!({"repo": self.repo, "pr": pr, "head": head, "method": "squash",
                                 "gate_event": 0, "command": null, "approved_by": "person",
                                 "boot": boot, "task_id": "t1", "pending_id": 99});
        if let Some(l) = lift {
            payload["lift"] = l;
        }
        self.event("merge_attempted", payload)
    }

    /// Passes of `m` until `done` holds, at most 30 s.
    fn until(&self, m: &mut Merge, what: &str, done: impl Fn(&Case) -> bool) {
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "not {what} within 30 s; calls:\n{}",
                self.calls()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A few more passes, a little apart.
    fn more_passes(&self, m: &mut Merge, n: usize) {
        let w = StateWriter::open(&self.db).unwrap();
        for _ in 0..n {
            m.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait until the stand-in has made `name` (a call reached its hold).
    fn wait_for(&self, name: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.gh.join(name).exists() {
            assert!(
                Instant::now() < deadline,
                "no {name}; calls:\n{}",
                self.calls()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn the_lift_ended(c: &Case) -> bool {
    c.count("merge_lift_ended") > 0
}

fn refused_or_not_accepted(r: &Result<Value, DoorError>) -> String {
    match r {
        Ok(v) => {
            assert_ne!(v["status"], json!("accepted"), "{v}");
            v.to_string()
        }
        Err(e) => format!("{e:?}"),
    }
}

// ---- 1. the verdict raises an entry that names the lift ----------------------------------------

#[test]
fn an_owners_lift_verdict_raises_a_merge_entry_naming_the_lift() {
    both("verdict", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        let ctx = c.context(id);
        assert_eq!(ctx["lift"]["check"], json!("acceptance"), "{ctx}");
        assert_eq!(ctx["lift"]["branch"], json!("main"), "{ctx}");
        assert_eq!(ctx["lift"]["before"], served(), "{ctx}");
        let text = c.printed(id);
        assert!(text.contains(&c.head), "{text}");
        assert!(text.contains("Lift:"), "{text}");
        assert!(text.contains(".github/workflows/ci.yml"), "{text}");
        let sum = makiba::daemon::gate::snapshot_sum(&served());
        assert!(text.contains(&sum), "{text}");
        let warnings: Vec<&str> = ctx["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .filter(|w| w.starts_with("the owner's lift:"))
            .collect();
        assert_eq!(warnings.len(), 1, "{ctx}");
        assert!(c.writes().is_empty(), "{}", c.calls());
    });

    // Each of these refuses and leaves no open merge entry.
    type Break = fn(&Case);
    let cases: [(&str, Break); 6] = [
        ("realfail", |c| {
            c.ci_at(
                &c.head,
                &[
                    ("acceptance", "failure", 501),
                    ("tests", "success", 502),
                    ("lint", "success", 503),
                    ("real-base", "failure", 504),
                ],
            )
        }),
        ("realgone", |c| {
            c.ci_at(
                &c.head,
                &[
                    ("acceptance", "failure", 501),
                    ("tests", "success", 502),
                    ("lint", "success", 503),
                ],
            )
        }),
        ("otherapp", |c| {
            c.protection(&json!({"strict": false, "checks": [
                {"context": "acceptance", "app_id": ACTIONS},
                {"context": "real-base", "app_id": 4242},
            ]}))
        }),
        ("strayline", |c| {
            let mut lines = c.lift_log();
            lines.push("acceptance-check: tests/answer.rs fails at head deadbeef:".into());
            c.log(501, &lines);
        }),
        ("checker", |c| {
            let h = c.commit(
                "the checker too",
                &[("scripts/acceptance-check.sh", "#!/bin/sh\necho head\n")],
            );
            c.publish_at(7, &h);
            c.passed_but_acceptance(&h);
            c.log(501, &c.lift_log());
            c.ci_row("failed", &h);
            c.reviewed(&h);
        }),
        ("noreview", |c| c.unreview()),
    ];
    for (tag, breaks) in cases {
        both(&format!("refuse-{tag}"), |name| {
            let mut c = Case::new(name, true);
            breaks(&c);
            if tag == "checker" {
                c.head = c.git(&["rev-parse", "HEAD"]);
            }
            let v = c
                .request()
                .unwrap_or_else(|e| panic!("{tag}: merge: {e:?}"));
            assert_eq!(v["status"], json!("refused"), "{tag}: {v}");
            let needle = match tag {
                "realfail" => "another check than the acceptance check failed",
                "realgone" => "\"real-base\" (app 15368) has no passed run",
                "otherapp" => "\"real-base\" (app 4242) has no passed run",
                "strayline" => "not the checker's own",
                "checker" => "scripts/acceptance-check.sh changed after the test commit",
                _ => "review",
            };
            let reason = v["reason"].as_str().unwrap_or_default();
            assert!(reason.contains(needle), "{tag}: {needle:?} not in {reason}");
            assert_eq!(c.open_merge_entries(), 0, "{tag}");
            assert!(c.writes().is_empty(), "{tag}: {}", c.calls());
        });
    }
}

// ---- 2. approve takes the check off, lands bound to the head, and puts the list back -----------

#[test]
fn approve_lifts_lands_bound_to_the_head_and_restores_exactly() {
    both("lands", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.file("hold.enqueue", "");
        let v = c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
        assert_eq!(v["status"], json!("accepted"), "{v}");
        assert_eq!(v["lift"]["queue"]["entries"], json!(0), "{v}");
        let attempts = c.events("merge_attempted");
        assert_eq!(attempts.len(), 1, "{attempts:?}");
        let (attempt, a) = &attempts[0];
        assert_eq!(a["lift"]["before"], served(), "{a}");
        assert_eq!(a["approved_by"], json!("person"), "{a}");
        assert_eq!(a["pending_id"], json!(id), "{a}");

        let mut m = Merge::new();
        let w = StateWriter::open(&c.db).unwrap();
        m.pass(&w).unwrap();
        c.wait_for("at.enqueue");
        // Held in the enqueue: the check is off, and another attempt of the repository waits.
        assert_eq!(c.protection_now(), dropped());
        let other = c.attempt_of(8, &"8".repeat(40), merge::boot(), None);
        c.more_passes(&mut m, 5);
        assert!(!c.read_pr(8), "{}", c.calls());
        c.remove("hold.enqueue");
        c.until(&mut m, "the lift ended", the_lift_ended);

        let writes = c.writes();
        assert_eq!(writes.len(), 3, "{writes:?}");
        assert!(
            writes[0].starts_with("patch ") && !writes[0].contains("\"acceptance\""),
            "{writes:?}"
        );
        assert!(writes[1].contains("enqueuePullRequest"), "{writes:?}");
        assert!(
            writes[1].contains(&format!("head={}", c.head)),
            "{writes:?}"
        );
        assert!(
            writes[2].starts_with("patch ") && writes[2].contains("\"acceptance\""),
            "{writes:?}"
        );
        let after_restore = c
            .calls()
            .rsplit("\"acceptance\"")
            .next()
            .unwrap()
            .to_string();
        assert!(
            after_restore.contains("protection/required_status_checks"),
            "a read back follows the restore: {after_restore}"
        );
        assert!(after_restore.contains("mergeQueue"), "{after_restore}");
        assert_eq!(c.protection_now(), served());

        let enq = c.events("merge_enqueued");
        let ended = c.events("merge_lift_ended");
        assert_eq!((enq.len(), ended.len()), (1, 1), "{enq:?} {ended:?}");
        assert_eq!(enq[0].1["attempt"], json!(attempt));
        // One transaction, the outcome first: only its notice's record comes between them.
        let between: Vec<String> = {
            let db = c.conn();
            let mut st = db
                .prepare("SELECT kind FROM events WHERE id > ?1 AND id < ?2 ORDER BY id")
                .unwrap();
            st.query_map([enq[0].0, ended[0].0], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert!(ended[0].0 > enq[0].0, "{enq:?} {ended:?}");
        assert!(between.iter().all(|k| k == "message_sent"), "{between:?}");
        let e = &ended[0].1;
        assert_eq!(e["attempt"], json!(attempt), "{e}");
        assert_eq!(e["restored"], json!(true), "{e}");
        assert_eq!(e["dropped"], json!(true), "{e}");
        assert_eq!(e["before"], served(), "{e}");
        assert_eq!(e["after"], served(), "{e}");
        assert_eq!(e["landing"]["kind"], json!("enqueued"), "{e}");
        assert_eq!(e["by"], json!("person"), "{e}");
        assert_eq!(e["pending_id"], json!(id), "{e}");
        assert_eq!(e["interrupted"], Value::Null, "{e}");
        assert_eq!(e["others_in_window"], json!([]), "{e}");

        c.until(&mut m, "the other attempt read", |c| c.read_pr(8));
        let _ = other;
    });

    // A branch without the merge queue: the REST landing bound to the head.
    both("rest", |name| {
        let c = Case::new(name, false);
        let id = c.pending();
        let v = c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
        assert_eq!(v["status"], json!("accepted"), "{v}");
        let mut m = Merge::new();
        c.until(&mut m, "the lift ended", the_lift_ended);
        let writes = c.writes();
        assert_eq!(writes.len(), 3, "{writes:?}");
        assert!(writes[1].contains("-X PUT"), "{writes:?}");
        assert!(writes[1].contains(&format!("sha={}", c.head)), "{writes:?}");
        assert_eq!(c.count("merge_done"), 1);
        let e = &c.events("merge_lift_ended")[0].1;
        assert_eq!(e["landing"]["kind"], json!("merged"), "{e}");
        assert_eq!(e["landing"]["merge_commit"], json!(MERGE_SHA), "{e}");
        assert_eq!(e["restored"], json!(true), "{e}");
        assert_eq!(c.protection_now(), served());
    });
}

// ---- 3. a moved head or a changed verdict refuses and changes nothing --------------------------

#[test]
fn a_moved_head_or_changed_verdict_refuses_and_changes_nothing() {
    both("moved", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        // A new commit on the branch is the pull request's head now.
        let moved = c.commit("one more", &[("src/more.rs", "\n")]);
        c.publish_at(7, &moved);
        let r = c.approve(id);
        refused_or_not_accepted(&r);
        assert_eq!(c.count("merge_attempted"), 0);
        assert!(c.writes().is_empty(), "{}", c.calls());
        assert_eq!(c.protection_now(), served());
    });
    both("lintnow", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.ci_at(
            &c.head,
            &[
                ("acceptance", "failure", 501),
                ("tests", "success", 502),
                ("lint", "failure", 503),
                ("real-base", "success", 504),
            ],
        );
        let r = c.approve(id);
        refused_or_not_accepted(&r);
        assert_eq!(c.count("merge_attempted"), 0);
        assert!(c.writes().is_empty(), "{}", c.calls());
        assert_eq!(c.protection_now(), served());
    });
    both("nolift", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        // CI passed at the head meanwhile: the reading has no lift any more.
        c.ci_at(
            &c.head,
            &[
                ("acceptance", "success", 505),
                ("tests", "success", 502),
                ("lint", "success", 503),
                ("real-base", "success", 504),
            ],
        );
        c.ci_row("passed", &c.head);
        let r = c.approve(id);
        refused_or_not_accepted(&r);
        assert_eq!(c.count("merge_attempted"), 0);
        assert!(c.writes().is_empty(), "{}", c.calls());
        assert_eq!(c.protection_now(), served());
    });
}

// ---- 4. a merge queue that is not empty refuses ------------------------------------------------

#[test]
fn a_non_empty_queue_refuses() {
    both("queued", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.queue(&[99]);
        let e = c
            .approve(id)
            .expect_err("a queue that is not empty refuses");
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(e.message.contains("#99"), "{e:?}");
        assert!(e.message.contains("main"), "{e:?}");
        assert!(e.message.contains("mergeQueue"), "{e:?}");
        assert_eq!(c.count("merge_attempted"), 0);
        assert!(c.writes().is_empty(), "{}", c.calls());
        assert_eq!(c.status_of(id), "open");
    });
    both("busy", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.attempt_of(8, &"8".repeat(40), "an-earlier-start", None);
        let e = c.approve(id).expect_err("another open attempt refuses");
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert_eq!(c.count("merge_attempted"), 1);
        assert!(c.writes().is_empty(), "{}", c.calls());
        assert_eq!(c.status_of(id), "open");
    });
}

// ---- 5. a landing that fails still puts the list back ------------------------------------------

#[test]
fn a_merge_that_fails_still_restores() {
    both("fails", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.enqueue_answer(
            &json!({"data": {"enqueuePullRequest": null},
                    "errors": [{"type": "UNPROCESSABLE", "message": "not mergeable"}]}),
            1,
        );
        c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
        let mut m = Merge::new();
        c.until(&mut m, "the lift ended", the_lift_ended);
        let failed = c.events("merge_failed");
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].1["sent"], json!(true), "{failed:?}");
        let e = &c.events("merge_lift_ended")[0].1;
        assert_eq!(e["restored"], json!(true), "{e}");
        assert_eq!(e["landing"]["kind"], json!("refused"), "{e}");
        assert_eq!(c.protection_now(), served());
    });
}

// ---- 6. an interrupt after the check was taken off still puts it back --------------------------

#[test]
fn an_interrupt_after_the_drop_still_restores() {
    // (a) makibad stops while the dropping PATCH is on its way.
    both("stop", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.file("hold.patch", "");
        c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
        let mut m = Merge::new();
        let w = StateWriter::open(&c.db).unwrap();
        m.pass(&w).unwrap();
        c.wait_for("at.patch");
        let gh = c.gh.clone();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = std::fs::remove_file(gh.join("hold.patch"));
        });
        m.stop(&w);
        release.join().unwrap();
        assert!(!c.calls().contains("enqueuePullRequest"), "{}", c.calls());
        let failed = c.events("merge_failed");
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].1["sent"], json!(false), "{failed:?}");
        let ended = c.events("merge_lift_ended");
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0].1["interrupted"], json!("stop"), "{ended:?}");
        assert_eq!(ended[0].1["restored"], json!(true), "{ended:?}");
        assert_eq!(c.protection_now(), served());
    });
    // (b) a lift an earlier start left open, with the check off: the next start puts it back.
    both("restart", |name| {
        let c = Case::new(name, true);
        c.protection(&dropped());
        let lift =
            json!({"check": "acceptance", "branch": "main", "before": served(), "paths": []});
        c.attempt_of(7, &c.head, "an-earlier-start", Some(lift));
        let mut m = Merge::new();
        c.until(&mut m, "the lift ended", the_lift_ended);
        assert_eq!(c.restoring_patches(), 1, "{}", c.calls());
        assert!(
            !c.calls().contains("enqueuePullRequest") && !c.calls().contains("-X PUT"),
            "{}",
            c.calls()
        );
        assert_eq!(c.count("merge_unknown"), 1);
        let e = &c.events("merge_lift_ended")[0].1;
        assert_eq!(e["interrupted"], json!("restart"), "{e}");
        assert_eq!(e["restored"], json!(true), "{e}");
        assert_eq!(c.protection_now(), served());
    });
    // (c) the same when the earlier start stopped before it took the check off.
    both("restart-untouched", |name| {
        let c = Case::new(name, true);
        let lift =
            json!({"check": "acceptance", "branch": "main", "before": served(), "paths": []});
        c.attempt_of(7, &c.head, "an-earlier-start", Some(lift));
        let mut m = Merge::new();
        c.until(&mut m, "the lift ended", the_lift_ended);
        assert!(!c.calls().contains("-X PATCH"), "{}", c.calls());
        let e = &c.events("merge_lift_ended")[0].1;
        assert_eq!(e["dropped"], json!(false), "{e}");
        assert_eq!(e["restored"], json!(true), "{e}");
        assert_eq!(c.protection_now(), served());
    });
}

// ---- 7. a restore that fails, or another change of the list, is told and holds -----------------

#[test]
fn a_restore_that_fails_or_finds_another_change_is_reported_and_holds() {
    both("restorefails", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        c.file("patch.fail", "100");
        c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
        let mut m = Merge::new();
        c.until(&mut m, "the lift ended", the_lift_ended);
        assert_eq!(c.restoring_patches(), 3, "{}", c.calls());
        let e = &c.events("merge_lift_ended")[0].1;
        assert_eq!(e["restored"], json!(false), "{e}");
        assert_eq!(e["tries"], json!(3), "{e}");
        assert!(
            c.notices()
                .iter()
                .any(|n| n.starts_with("THE REQUIRED CHECKS OF")),
            "{:?}",
            c.notices()
        );
        let q = c.questions();
        assert_eq!(q.len(), 1, "{q:?}");
        assert!(q[0].1.contains("\"acceptance\""), "{q:?}");
        assert!(q[0].1.contains("\"real-base\""), "{q:?}");
        c.attempt_of(8, &"8".repeat(40), merge::boot(), None);
        c.more_passes(&mut m, 5);
        assert!(!c.read_pr(8), "{}", c.calls());
        c.file("patch.fail", "0");
        c.until(&mut m, "the checks read back", |c| {
            c.count("merge_lift_restored") == 1
        });
        assert_eq!(c.protection_now(), served());
        assert!(c.questions().is_empty(), "{:?}", c.questions());
        c.until(&mut m, "the other attempt read", |c| c.read_pr(8));
    });
    both("changedmeanwhile", |name| {
        let c = Case::new(name, true);
        let id = c.pending();
        let other = json!({"strict": false, "checks": [
            {"context": "extra", "app_id": ACTIONS},
            {"context": "lint", "app_id": ACTIONS},
        ]});
        c.file("on.enqueue", &other.to_string());
        c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
        let mut m = Merge::new();
        c.until(&mut m, "the lift ended", the_lift_ended);
        assert_eq!(c.restoring_patches(), 0, "{}", c.calls());
        assert_eq!(c.protection_now(), other);
        let e = &c.events("merge_lift_ended")[0].1;
        assert_eq!(e["restored"], json!(false), "{e}");
        assert_eq!(c.questions().len(), 1, "{:?}", c.questions());
        c.attempt_of(8, &"8".repeat(40), merge::boot(), None);
        c.more_passes(&mut m, 5);
        assert!(!c.read_pr(8), "{}", c.calls());
        let mut back = other.clone();
        back["checks"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"context": "acceptance", "app_id": ACTIONS}));
        c.protection(&back);
        c.until(&mut m, "the check read back", |c| {
            c.count("merge_lift_restored") == 1
        });
        assert_eq!(c.restoring_patches(), 0, "{}", c.calls());
        assert!(c.questions().is_empty(), "{:?}", c.questions());
        c.until(&mut m, "the other attempt read", |c| c.read_pr(8));
    });
}

// ---- 8. an entry of another kind is unchanged ---------------------------------------------------

#[test]
fn an_entry_of_another_kind_is_unchanged() {
    let _held = MODE.lock().unwrap_or_else(|e| e.into_inner());
    init();
    // SAFETY: under the lock `MODE`.
    unsafe { std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human") };
    let mut c = Case::new("plain", true);
    // A head whose CI passed, with no change under .github/: under human the secretary's request
    // makes an entry without a lift.
    let h = c.commit(
        "the workflow as the base has it",
        &[(".github/workflows/ci.yml", "on: pull_request\n")],
    );
    c.head = h.clone();
    c.publish_at(7, &h);
    c.ci_at(
        &h,
        &[
            ("acceptance", "success", 601),
            ("tests", "success", 602),
            ("lint", "success", 603),
            ("real-base", "success", 604),
        ],
    );
    c.ci_row("passed", &h);
    c.reviewed(&h);
    c.read(&h, true);
    let id = c.pending();
    assert!(c.context(id)["lift"].is_null(), "{}", c.context(id));
    let v = c.approve(id).unwrap_or_else(|e| panic!("approve: {e:?}"));
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert!(v["lift"].is_null(), "{v}");
    let a = &c.events("merge_attempted")[0].1;
    assert!(a["lift"].is_null(), "{a}");
    let mut m = Merge::new();
    c.until(&mut m, "the enqueue", |c| c.count("merge_enqueued") == 1);
    assert!(c.calls().contains("enqueuePullRequest"), "{}", c.calls());
    assert!(!c.calls().contains("protection"), "{}", c.calls());
    assert_eq!(c.count("merge_lift_ended"), 0);
}
