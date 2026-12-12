//! Issue 1373 (docs/design/stop-pass.md section 6): the signed acceptance approval of Issue 592
//! writes the stop pass record, holder `acceptance`.
//!
//! `merge approve` with a signature writes `stop_passed` (actor `person`, the entry; case: repo in
//! lower case, pr, head, method and the SHA-256 of the signed approval text) before its
//! `acceptance_approved`, in the same transaction. The request that approval authorizes writes one
//! `stop_pass_used` naming it after its `merge_attempted`. A request with no signed approval writes
//! neither.
//!
//! The fixture is a copy of that of tests/merge_approve_pass_signed.rs, itself a copy of that of
//! tests/acceptance_approved.rs (a local origin, the project's clone, the door in process, a
//! stand-in `gh` made through tests/common/exe.rs). The body runs under
//! `MAKIBA_MERGE_APPROVAL_MODE` `acceptance` and then `human`.

#![allow(dead_code)]

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-28T03:00:00Z";
const T2: &str = "2026-11-28T04:00:00Z";
const ACTIONS: i64 = 15368;
const STAMP: &str = "2026-11-28T03:04:23.8170690Z";
const ANSWER: &str = "changed tests/answer.rs";
const SECOND: &str = "ignored tests/second.rs 1";

/// The stand-in for `gh`. The case's folder is named by the repository in the arguments
/// (`--repo o/<name>`, `repos/o/<name>/...`). Every call is logged in `calls`. `pr view <n>`
/// prints `view.<n>`; a job's log prints `log.<id>`; the check runs of the pull request's
/// workflow runs, the check surface, the commit statuses, the pull request's workflow runs and
/// all workflow runs of a commit print `<sha>.checks`, `.surface`, `.status`, `.runs` and
/// `.going`. Any other call, a landing among them, is logged `unexpected call` and fails.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""; ep=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) ep=$a; r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *"-X PUT"*|*enqueuePullRequest*|*graphql*) echo "unexpected call" >> "$dir/calls"; exit 2 ;;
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

/// One pull request's world: an origin, the project's clone, `state.db`, the door, the key.
struct Case {
    tmp: tempfile::TempDir,
    /// The repository as makiba names it (`o/<case name>`, lower case).
    repo: String,
    /// The repository as GitHub spells it in the pull request's url (an upper-case letter).
    github: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    key: PathBuf,
    test_commit: String,
    head: String,
}

impl Case {
    /// PR 7 of task `t1`. The base names the check `acceptance`; the test commit declares
    /// `tests/answer.rs` and `tests/second.rs` and failed CI; the fix follows. With `edit`, a last
    /// commit edits the declared `tests/answer.rs`, and at that head `acceptance` (job 501) failed
    /// with the record `changed tests/answer.rs` while `tests` passed, CI failed there. Without it,
    /// the head is the fix and every check passed there. The worker's diff review passed at head.
    fn new(name: &str, edit: bool) -> Case {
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
        let mut up = name.to_string();
        up[..1].make_ascii_uppercase();
        let key = tmp.path().join("approval.key");
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
            .arg(&key)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let mut c = Case {
            tmp,
            repo: format!("o/{name}"),
            github: format!("o/{up}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            key,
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
            "test\n\nAcceptance-Test: tests/answer.rs\nAcceptance-Test: tests/second.rs",
            &[
                (
                    "tests/answer.rs",
                    "#[test]\nfn a() { assert_eq!(x(), 42); }\n",
                ),
                ("tests/second.rs", "#[test]\nfn b() {}\n"),
            ],
        );
        c.ci_at(
            &c.test_commit.clone(),
            &[
                ("acceptance", "failure", 401, T1),
                ("tests", "failure", 402, T1),
            ],
        );
        c.ci_row("failed", &c.test_commit.clone());
        c.commit("fix", &[("src/lib.rs", "pub fn answer() -> u32 { 42 }\n")]);
        if edit {
            c.commit(
                "fix the declared test",
                &[(
                    "tests/answer.rs",
                    "#[test]\nfn a() { assert_eq!(answer() + x() * 0, 42); }\n",
                )],
            );
        }
        c.head = c.git(&["rev-parse", "HEAD"]);
        c.publish_at(7, &c.head.clone());
        if edit {
            c.ci_at(
                &c.head.clone(),
                &[
                    ("acceptance", "failure", 501, T1),
                    ("tests", "success", 502, T1),
                ],
            );
            c.log(501, &[ANSWER]);
            c.ci_row("failed", &c.head.clone());
        } else {
            c.ci_at(
                &c.head.clone(),
                &[
                    ("acceptance", "success", 501, T1),
                    ("tests", "success", 502, T1),
                ],
            );
            c.ci_row("passed", &c.head.clone());
        }
        c.watched(7, &c.head.clone());
        c.reviewed(&c.head.clone());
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

    /// A commit on the base branch `main` (the pull request's branch is left as it is).
    fn on_base(&self, msg: &str, files: &[(&str, &str)]) {
        self.git(&["checkout", "-q", "main"]);
        self.commit(msg, files);
        self.git(&["checkout", "-q", "feature"]);
    }

    /// Publish `head` as PR `pr`'s head; `gh pr view` names the repository as GitHub spells it,
    /// and t1's branch `makiba/t1`.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("https://github.com/{}/pull/{pr}", self.github),
                          "baseRefName": "main", "headRefOid": head, "headRefName": "makiba/t1"});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// CI at `sha`: each `(name, conclusion, id, completed_at)` a completed check run of the pull
    /// request's workflow run (workflow 1, suite 1, base C). The check surface shows the latest
    /// run of each name.
    fn ci_at(&self, sha: &str, runs: &[(&str, &str, i64, &str)]) {
        let checks: Vec<Value> = runs
            .iter()
            .map(|(name, c, id, at)| {
                json!({"app": ACTIONS, "name": name, "conclusion": c, "completed_at": at,
                       "suite": 1, "id": id})
            })
            .collect();
        self.answer(sha, "checks", &checks);
        let mut latest: std::collections::BTreeMap<&str, (&str, &str, i64)> = Default::default();
        for (name, c, id, at) in runs {
            if latest.get(name).is_none_or(|(t, _, _)| at > t) {
                latest.insert(name, (at, c, *id));
            }
        }
        let surface: Vec<Value> = latest
            .iter()
            .map(|(name, (_, c, id))| {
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

    /// Job `id`'s log in downloaded form: a byte order mark, each line after a runner timestamp,
    /// the checker's canonical lines for `records`.
    fn log(&self, id: i64, records: &[&str]) {
        let mut text = String::from("\u{feff}");
        text.push_str(&format!("{STAMP} running the acceptance check\n"));
        for r in records {
            text.push_str(&format!("{STAMP} acceptance-check: approvable {r}\n"));
        }
        text.push_str(&format!("{STAMP} ACCEPTANCE: fail\n"));
        std::fs::write(self.gh.join(format!("log.{id}")), text).unwrap();
    }

    /// The acceptance check passed on a rerun at head (a later run), and CI passed there.
    fn rerun_passed(&self) {
        self.ci_at(
            &self.head,
            &[
                ("acceptance", "failure", 501, T1),
                ("acceptance", "success", 503, T2),
                ("tests", "success", 502, T1),
            ],
        );
        self.ci_row("passed", &self.head);
    }

    /// A `ci_completed` row of PR 7, written as the PR watch writes it.
    fn ci_row(&self, status: &str, head: &str) {
        self.event(
            "ci_completed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 2, "probe_attempts": 1}),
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

    fn tool(&self, name: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), name, args, None, true)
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

    /// The secretary's `merge` request for PR 7 at `head` by `method`.
    fn request_at(&self, head: &str, method: &str) -> Result<Value, DoorError> {
        self.told_ready(7, head);
        self.tool(
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head, "method": method}),
        )
    }

    fn request(&self, method: &str) -> Result<Value, DoorError> {
        self.request_at(&self.head, method)
    }

    fn person(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), "merge", args, None, false)
    }

    /// What `makiba merge approve <id>` prints, read as the CLI reads it.
    fn printed(&self, id: i64) -> String {
        makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"))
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

    /// `(status, answer, answered_by)` of pending entry `id`.
    fn entry(&self, id: i64) -> (String, Option<String>, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answer, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    fn open_entries(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM pending WHERE kind = 'merge' AND status = 'open'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The signature `makiba merge approve <id>` sends: the entry's approval text, which the
    /// printed text shows, signed with the approval key by the CLI's own function.
    fn signature(&self, id: i64) -> String {
        let text = makiba::status_local::merge_entry_approval(&self.db, id)
            .unwrap()
            .unwrap_or_else(|| panic!("entry {id} asks no approval"));
        assert!(self.printed(id).contains(&text), "{}", self.printed(id));
        makiba::cli::sign_approval(&self.key, &text).unwrap()
    }

    /// The person's approval of entry `id` as printed now, signed.
    fn approve_signed(&self, id: i64) -> Result<Value, DoorError> {
        let sig = self.signature(id);
        self.person(json!({"action": "approve", "id": id,
                           "shown": sha256_hex(&self.printed(id)), "signature": sig}))
    }

    /// The person's approval of entry `id` as printed now, with no signature.
    fn approve_plain(&self, id: i64) -> Result<Value, DoorError> {
        self.person(json!({"action": "approve", "id": id, "shown": sha256_hex(&self.printed(id))}))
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

    /// The approval text of note section 4.2 for entry `id` and `records`, built here.
    fn expected(&self, id: i64, records: &[&str]) -> String {
        let set: String = records.iter().map(|r| format!("{r}\n")).collect();
        format!(
            "makiba-acceptance-approval v1\nrepo {}\npr 7\nhead {}\nfailures {}\npending {id}\n{set}",
            self.github,
            self.head,
            sha256_hex(&set)
        )
    }

    /// The first ask: the secretary's request, then the person's signed approval. The entry.
    fn approved(&self) -> i64 {
        let n = pending_id(self.request("squash"));
        let v = self
            .approve_signed(n)
            .unwrap_or_else(|e| panic!("approve: {e:?}"));
        assert_eq!(v["status"], json!("approved"), "{v}");
        n
    }
}

fn pending_id(r: Result<Value, DoorError>) -> i64 {
    let v = r.unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(v["status"], json!("pending"), "{v}");
    v["pending_id"]
        .as_i64()
        .unwrap_or_else(|| panic!("no pending_id: {v}"))
}

fn refused_as(r: Result<Value, DoorError>, kind: ErrorKind) -> DoorError {
    match r {
        Err(e) if e.kind == kind => e,
        other => panic!("not {kind:?}: {other:?}"),
    }
}

fn warnings(v: &Value) -> Vec<String> {
    v["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(String::from))
        .collect()
}

fn approved_in(id: i64, records: &[&str]) -> String {
    format!(
        "acceptance failed by construction, approved in pending {id}: {}",
        records.join("; ")
    )
}

/// The actor of event `id`.
fn actor(c: &Case, id: i64) -> Option<String> {
    c.conn()
        .query_row("SELECT actor FROM events WHERE id = ?1", [id], |r| r.get(0))
        .unwrap()
}

/// The case the signed approval of entry `n` binds, with its case text and the case text's sum,
/// built here from the approval text the entry showed: one `name: value` line per field in the
/// order repo, pr, head, method, text_sum, then `text:` and the text.
fn expected_case(c: &Case, n: i64) -> (Value, String) {
    let text = c.context(n)["approval"]
        .as_str()
        .unwrap_or_else(|| panic!("entry {n} shows no approval"))
        .to_string();
    let case = json!({"repo": c.repo.to_lowercase(), "pr": 7, "head": c.head,
                      "method": "squash", "text_sum": sha256_hex(&text)});
    let shown = format!(
        "repo: {}\npr: 7\nhead: {}\nmethod: squash\ntext_sum: {}\ntext:\n{text}\n",
        c.repo.to_lowercase(),
        c.head,
        sha256_hex(&text)
    );
    (case, sha256_hex(&shown))
}

#[test]
fn a_signed_approval_writes_a_pass_of_holder_acceptance() {
    both("acc-pass", |name| {
        let c = Case::new(name, true);
        let n = c.approved();
        let approvals = c.events("acceptance_approved");
        assert_eq!(approvals.len(), 1, "{approvals:?}");
        let passes = c.events("stop_passed");
        assert_eq!(passes.len(), 1, "{passes:?}");
        let (pass, p) = &passes[0];
        assert_eq!(actor(&c, *pass).as_deref(), Some("person"));
        assert_eq!(p["holder"], json!("acceptance"), "{p}");
        assert_eq!(p["pending_id"], json!(n), "{p}");
        let (case, sum) = expected_case(&c, n);
        assert_eq!(p["case"], case, "{p}");
        assert_eq!(p["case_sum"], json!(sum), "{p}");
        assert_eq!(p["note"], Value::Null, "{p}");
        assert!(
            *pass < approvals[0].0,
            "the pass {pass} is written before acceptance_approved {}",
            approvals[0].0
        );
        assert_eq!(c.count("stop_pass_used"), 0);
        assert_eq!(c.count("merge_attempted"), 0);
    });
}

#[test]
fn the_request_a_signed_approval_authorizes_claims_its_pass() {
    both("acc-claim", |name| {
        let c = Case::new(name, true);
        let n = c.approved();
        let (case, sum) = expected_case(&c, n);
        c.rerun_passed();
        let v = c
            .request("squash")
            .unwrap_or_else(|e| panic!("merge: {e:?}"));
        assert_eq!(v["status"], json!("accepted"), "{v}");
        let attempts = c.events("merge_attempted");
        assert_eq!(attempts.len(), 1, "{attempts:?}");
        let (attempt, a) = &attempts[0];
        assert_eq!(a["approved_by"], json!("person"));
        assert_eq!(a["pending_id"], json!(n));
        let passes = c.events("stop_passed");
        assert_eq!(passes.len(), 1, "{passes:?}");
        assert_eq!(passes[0].1["case"], case);
        let used = c.events("stop_pass_used");
        assert_eq!(used.len(), 1, "{used:?}");
        let (claim, u) = &used[0];
        assert_eq!(actor(&c, *claim).as_deref(), Some("makibad"));
        assert_eq!(u["pass_event"], json!(passes[0].0), "{u}");
        assert_eq!(u["holder"], json!("acceptance"), "{u}");
        assert_eq!(u["case_sum"], json!(sum), "{u}");
        assert_eq!(u["where"], json!({"merge_attempted": attempt}), "{u}");
        assert!(
            claim > attempt,
            "the claim {claim} follows the attempt {attempt}"
        );
    });
}

#[test]
fn a_request_with_no_signed_approval_writes_no_pass() {
    both("acc-none", |name| {
        let c = Case::new(name, false);
        let v = c
            .request("squash")
            .unwrap_or_else(|e| panic!("merge: {e:?}"));
        if name.ends_with("-a") {
            assert_eq!(v["status"], json!("accepted"), "{v}");
            assert_eq!(c.count("merge_attempted"), 1);
        } else {
            assert_eq!(v["status"], json!("pending"), "{v}");
            assert_eq!(c.count("merge_attempted"), 0);
        }
        assert_eq!(c.count("acceptance_approved"), 0);
        assert_eq!(c.count("stop_passed"), 0, "{:?}", c.events("stop_passed"));
        assert_eq!(c.count("stop_pass_used"), 0);
    });
}
