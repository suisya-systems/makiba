//! Issue 2395: under `repository_mode` `limits` makibad checks a signed acceptance approval
//! against the person's approval key itself, so `.github/acceptance-approvers` is not needed.
//!
//! - Under `limits`, a head whose only failed check is `acceptance`, failed by construction, asks
//!   for a signature in words of its own (`merge_sign_limits`); once the person signed it with the
//!   approval key, the next request at that head and method lands on it while CI still fails
//!   there, with no `.github/acceptance-approvers` at the base.
//! - A signature by another key is not taken: the person is asked again, and the gate says why.
//! - A missing or unreadable approval key takes nothing either, and its path is never shown.
//! - Under `adapt`, and with the mode never set, nothing changes: the ask is `merge_sign`, and no
//!   landing comes before the acceptance check itself passes.
//!
//! The fixture is that of tests/acceptance_approved.rs (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, the door in process), with a stand-in `gh` (made
//! through tests/common/exe.rs) that serves the job log and the head's check surface. Each test
//! runs its body under `MAKIBA_MERGE_APPROVAL_MODE` `acceptance` and then `human`, with
//! `MAKIBA_APPROVAL_KEY` naming the case's own key; one lock serializes the tests, as both are this
//! process's environment. Nothing is sent to GitHub.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::pending::PendingContext;
use makiba::screen::Words;
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-28T03:00:00Z";
const ACTIONS: i64 = 15368;
const STAMP: &str = "2026-11-28T03:04:23.8170690Z";
const ANSWER: &str = "changed tests/answer.rs";
/// The folder name that holds a key path the gate must never show.
const MARKER: &str = "keyplace-marker-2395";
const TAKEN: &str = "against the person's approval key (repository_mode limits)";
const NOT_TAKEN: &str = "is not taken under repository_mode limits";

/// The stand-in for `gh`, as in tests/acceptance_approved.rs. The case's folder is named by the
/// repository in the arguments. Every call is logged in `calls`. `pr view <n>` prints `view.<n>`;
/// a job's log prints `log.<id>`; the check runs of the pull request's workflow runs, the check
/// surface, the commit statuses, the pull request's workflow runs and all workflow runs of a
/// commit print `<sha>.checks`, `.surface`, `.status`, `.runs` and `.going`. Any other call, a
/// landing among them, is logged `unexpected call` and fails.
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
/// The merge approval mode and the approval key's path are this process's environment: one test
/// body at a time.
static ENV: Mutex<()> = Mutex::new(());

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
    let _held = ENV.lock().unwrap_or_else(|e| e.into_inner());
    init();
    for (mode, tag) in [("acceptance", "a"), ("human", "h")] {
        // SAFETY: every test body runs under the lock `ENV`.
        unsafe { std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", mode) };
        body(&format!("{name}-{tag}"));
    }
}

/// The approval key makibad reads is `path` (under the lock `ENV`).
fn approval_key_at(path: &Path) {
    // SAFETY: every test body runs under the lock `ENV`.
    unsafe { std::env::set_var("MAKIBA_APPROVAL_KEY", path) };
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

fn new_key(path: &Path) {
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
        .arg(path)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// One pull request's world: an origin, the project's clone, `state.db`, the door, the key.
struct Case {
    tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    key: PathBuf,
    head: String,
}

impl Case {
    /// PR 7 of task `t1`. The base names the check `acceptance` and holds no
    /// `.github/acceptance-approvers`; the test commit declares `tests/answer.rs` and failed CI;
    /// the fix follows, then a commit that edits the declared test. At that head `acceptance`
    /// (job 501) failed with the record `changed tests/answer.rs` while `tests` passed: CI failed
    /// there, and no rerun ever passes. The worker's diff review passed at head. makibad's
    /// approval key is the case's own key.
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
        let key = tmp.path().join("approval.key");
        new_key(&key);
        approval_key_at(&key);
        let mut c = Case {
            tmp,
            name: name.to_string(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            key,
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
        let test_commit = c.commit(
            "test\n\nAcceptance-Test: tests/answer.rs",
            &[(
                "tests/answer.rs",
                "#[test]\nfn a() { assert_eq!(x(), 42); }\n",
            )],
        );
        c.ci_at(
            &test_commit,
            &[
                ("acceptance", "failure", 401, T1),
                ("tests", "failure", 402, T1),
            ],
        );
        c.ci_row("failed", &test_commit);
        c.commit("fix", &[("src/lib.rs", "pub fn answer() -> u32 { 42 }\n")]);
        c.commit(
            "fix the declared test",
            &[(
                "tests/answer.rs",
                "#[test]\nfn a() { assert_eq!(answer() + x() * 0, 42); }\n",
            )],
        );
        c.head = c.git(&["rev-parse", "HEAD"]);
        c.publish_at(7, &c.head.clone());
        c.ci_at(
            &c.head.clone(),
            &[
                ("acceptance", "failure", 501, T1),
                ("tests", "success", 502, T1),
            ],
        );
        c.log(501, &[ANSWER]);
        c.ci_row("failed", &c.head.clone());
        c.watched(7, &c.head.clone());
        c.reviewed(&c.head.clone());
        assert!(
            c.git(&["ls-tree", "-r", "--name-only", "main"])
                .lines()
                .all(|p| p != ".github/acceptance-approvers"),
            "the base holds no signers file"
        );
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

    /// Publish `head` as PR `pr`'s head; `gh pr view` names the repository with an upper-case
    /// first letter, as GitHub may spell it.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let mut up = self.name.clone();
        up[..1].make_ascii_uppercase();
        let view = json!({"number": pr, "url": format!("https://github.com/o/{up}/pull/{pr}"),
                          "baseRefName": "main", "headRefOid": head, "headRefName": "makiba/t1"});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// CI at `sha`: each `(name, conclusion, id, completed_at)` a completed check run of the pull
    /// request's workflow run (workflow 1, suite 1, base C).
    fn ci_at(&self, sha: &str, runs: &[(&str, &str, i64, &str)]) {
        let checks: Vec<Value> = runs
            .iter()
            .map(|(name, c, id, at)| {
                json!({"app": ACTIONS, "name": name, "conclusion": c, "completed_at": at,
                       "suite": 1, "id": id})
            })
            .collect();
        self.answer(sha, "checks", &checks);
        let surface: Vec<Value> = runs
            .iter()
            .map(|(name, c, id, _)| {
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

    /// Job `id`'s log in downloaded form, with the checker's canonical lines for `records`.
    fn log(&self, id: i64, records: &[&str]) {
        let mut text = String::from("\u{feff}");
        text.push_str(&format!("{STAMP} running the acceptance check\n"));
        for r in records {
            text.push_str(&format!("{STAMP} acceptance-check: approvable {r}\n"));
        }
        text.push_str(&format!("{STAMP} ACCEPTANCE: fail\n"));
        std::fs::write(self.gh.join(format!("log.{id}")), text).unwrap();
    }

    fn ci_row(&self, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 7, "head_oid": head, "status": status,
                         "fail_count": 0, "pending_count": 0, "total_checks": 2,
                         "probe_attempts": 1}),
            ),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    }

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

    /// The person's own `config set repository_mode <mode>` for this project.
    fn repository_mode(&self, mode: &str) {
        let args = json!({"action": "set", "key": "repository_mode", "value": mode,
                          "project": self.name});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set repository_mode {mode}: {r:?}");
    }

    /// The secretary's `merge` request for PR 7 at the head by squash.
    fn request(&self) -> Value {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 7, "head_oid": self.head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head,
                       "method": "squash"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn person(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), "merge", args, None, false)
    }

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

    /// The person's approval of entry `id` as printed now, its approval text signed with `key` by
    /// the CLI's own function.
    fn approve_with(&self, id: i64, key: &Path) {
        let text = makiba::status_local::merge_entry_approval(&self.db, id)
            .unwrap()
            .unwrap_or_else(|| panic!("entry {id} asks no approval"));
        let sig = makiba::cli::sign_approval(key, &text).unwrap();
        let v = self
            .person(json!({"action": "approve", "id": id,
                           "shown": sha256_hex(&self.printed(id)), "signature": sig}))
            .unwrap_or_else(|e| panic!("approve: {e:?}"));
        assert_eq!(v["status"], json!("approved"), "{v}");
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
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

    /// The reason of the newest verdict of the gate.
    fn reason(&self) -> String {
        let gates = self.events("acceptance_gate");
        gates.last().unwrap()["reason"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn open_entries(&self) -> Vec<i64> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT id FROM pending WHERE kind = 'merge' AND status = 'open' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.gh.join("calls")).unwrap_or_default()
    }

    /// The first ask: the secretary's request gives one pending entry asking a signature.
    fn ask(&self) -> i64 {
        let v = self.request();
        assert_eq!(v["status"], json!("pending"), "{v}");
        v["pending_id"].as_i64().unwrap()
    }

    /// The case of the plain words of pending entry `id`, as the readers make them.
    fn case_of(&self, id: i64) -> Value {
        let own = PendingContext::of(self.context(id))
            .own(id, "merge", "asked")
            .unwrap_or_else(|| panic!("entry {id} has no plain words"));
        own["fixed"]["case"].clone()
    }
}

// ---- 1. limits lands on the person's own signature ------------------------------------------------

#[test]
fn limits_lands_on_an_approval_signed_by_the_persons_key() {
    both("lands", |name| {
        let c = Case::new(name);
        c.repository_mode("limits");
        let n = c.ask();
        assert_eq!(c.context(n)["limits"], json!(true), "{}", c.context(n));
        assert_eq!(c.case_of(n), json!("merge_sign_limits"));
        let if_yes = Words::new("en").get("own.merge_sign_limits.if_yes");
        assert!(
            if_yes.contains("makiba checks your signature with your approval key itself"),
            "{if_yes}"
        );
        assert!(
            !Words::new("ja")
                .get("own.merge_sign_limits.if_yes")
                .is_empty()
        );

        c.approve_with(n, &c.key);
        assert_eq!(c.events("acceptance_approved").len(), 1);
        // CI still failed at head: no rerun passed, and none will.
        let v = c.request();
        assert_eq!(v["status"], json!("accepted"), "{v}");
        let attempts = c.events("merge_attempted");
        assert_eq!(attempts.len(), 1, "{attempts:?}");
        assert_eq!(attempts[0]["approved_by"], json!("person"));
        assert_eq!(attempts[0]["pending_id"], json!(n));
        assert!(c.reason().contains(TAKEN), "{}", c.reason());
        assert!(c.open_entries().is_empty(), "{:?}", c.open_entries());
        assert!(!c.calls().contains("unexpected call"), "{}", c.calls());
    });
}

// ---- 2. another key -------------------------------------------------------------------------------

#[test]
fn limits_refuses_an_approval_signed_by_another_key() {
    both("other", |name| {
        let c = Case::new(name);
        c.repository_mode("limits");
        let n = c.ask();
        let other = c.tmp.path().join("other.key");
        new_key(&other);
        c.approve_with(n, &other);
        assert_eq!(c.events("acceptance_approved").len(), 1);

        let v = c.request();
        assert_eq!(v["status"], json!("pending"), "{v}");
        assert_ne!(v["pending_id"], json!(n), "{v}");
        assert!(c.events("merge_attempted").is_empty());
        let reason = c.reason();
        assert!(
            reason.contains(&format!(
                "the acceptance approval in pending {n} is not taken under repository_mode limits: its signature is not by the person's approval key"
            )),
            "{reason}"
        );
        assert!(!reason.contains(TAKEN), "{reason}");
    });
}

// ---- 3. no key: closed, and its path is never shown ------------------------------------------------

#[test]
fn limits_with_no_approval_key_is_closed() {
    both("nokey", |name| {
        let c = Case::new(name);
        c.repository_mode("limits");
        let n = c.ask();
        c.approve_with(n, &c.key);
        let place = c.tmp.path().join(MARKER);
        std::fs::create_dir_all(&place).unwrap();
        let gone = place.join("approval.key");
        approval_key_at(&gone);

        let shown = |want: &str| {
            let v = c.request();
            assert_eq!(v["status"], json!("pending"), "{v}");
            assert!(c.events("merge_attempted").is_empty());
            let reason = c.reason();
            assert!(
                reason.contains(&format!(
                    "the acceptance approval in pending {n} is not taken under repository_mode limits: {want}"
                )),
                "{reason}"
            );
            assert!(!reason.contains(MARKER), "{reason}");
            for id in c.open_entries() {
                let ctx = c.context(id).to_string();
                assert!(!ctx.contains(MARKER), "{ctx}");
                assert!(!c.printed(id).contains(MARKER), "{}", c.printed(id));
            }
            assert!(!v.to_string().contains(MARKER), "{v}");
        };
        shown("the person's approval key is missing");
        std::fs::write(&gone, "not a key\n").unwrap();
        shown("the person's approval key cannot be read");
        approval_key_at(&c.key);
    });
}

// ---- 4. adapt and unset are as today ---------------------------------------------------------------

#[test]
fn adapt_is_as_today() {
    for (tag, mode) in [("adapt", Some("adapt")), ("unset", None)] {
        both(tag, |name| {
            let c = Case::new(name);
            if let Some(m) = mode {
                c.repository_mode(m);
            }
            let n = c.ask();
            assert!(c.context(n).get("limits").is_none(), "{}", c.context(n));
            assert_eq!(c.case_of(n), json!("merge_sign"));
            c.approve_with(n, &c.key);

            let v = c.request();
            assert_eq!(v["status"], json!("pending"), "{v}");
            assert_ne!(v["pending_id"], json!(n), "{v}");
            assert!(c.events("merge_attempted").is_empty());
            let reason = c.reason();
            assert!(
                !reason.contains(TAKEN) && !reason.contains(NOT_TAKEN),
                "{reason}"
            );
        });
    }
}
