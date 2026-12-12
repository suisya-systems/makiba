//! Issue 1801: the person's signed acceptance approval of a head carries to a later head that is
//! that head plus clean merges of the base, and to no other.
//!
//! The door: an approval signed at H0 (PR 7, the declared `tests/answer.rs` edited after the test
//! commit), then makibad's update merges the base cleanly into the branch, once or twice; at the
//! new head, with CI passed (the checker accepts the carried signature there), the next request
//! lands on that one approval with no new pending entry. A head with an own commit after the
//! merge, or a merge that brought a change of the checker, is refused as before. An attempt at a
//! carried head spends the approval for every later head.
//!
//! The gate (`gate::acceptance_carries`, the rule the checker's `carries` holds too), on a local
//! repository: carried over one, two and 64 clean merges of the base; not carried over 65, an own
//! commit, a merge resolved by hand, a merge with an edit of its own, a merge of a branch the base
//! does not hold, or a base that changed a path of the set, only its mode, a file inside a
//! declared folder target, or the checker.
//!
//! The door's fixture is a copy of that of tests/acceptance_approved.rs (a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, the door in process, a stand-in `gh` made through
//! tests/common/exe.rs); each door test runs its body under `MAKIBA_MERGE_APPROVAL_MODE`
//! `acceptance` and then `human`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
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

/// The stand-in for `gh`, as in tests/acceptance_approved.rs.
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

/// Whether `git args` in `dir` succeeds (a merge that may conflict).
fn git_tried(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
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
        .unwrap()
        .status
        .success()
}

// ---- the door ---------------------------------------------------------------------------------------

/// One pull request's world: an origin, the project's clone, `state.db`, the door, the key.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    github: String,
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
    /// PR 7 of task `t1`, as tests/acceptance_approved.rs's `Case::new(name, true)`: the base
    /// names the check `acceptance`; the test commit declares `tests/answer.rs` and
    /// `tests/second.rs`; the fix follows; a last commit edits the declared `tests/answer.rs`, and
    /// at that head `acceptance` (job 501) failed with the record `changed tests/answer.rs` while
    /// `tests` passed. The worker's diff review passed at head.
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
            _tmp: tmp,
            repo: format!("o/{name}"),
            github: format!("o/{up}"),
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

    /// makibad's update: the base merged into the branch, git's clean merge. The new head.
    fn merge_base(&self) -> String {
        self.git(&["merge", "-q", "--no-ff", "--no-edit", "main"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// `h` is PR 7's new head, recorded by `pr pushed`, with CI passed there (the acceptance
    /// check passed, as the checker passes on a carried signature) and a passed diff review.
    fn moved_to(&self, h: &str) {
        self.publish_at(7, h);
        self.ci_at(
            h,
            &[
                ("acceptance", "success", 601, T2),
                ("tests", "success", 602, T2),
            ],
        );
        self.pr_pushed(h);
        self.ci_row("passed", h);
        self.reviewed(h);
    }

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

    fn log(&self, id: i64, records: &[&str]) {
        let mut text = String::from("\u{feff}");
        text.push_str(&format!("{STAMP} running the acceptance check\n"));
        for r in records {
            text.push_str(&format!("{STAMP} acceptance-check: approvable {r}\n"));
        }
        text.push_str(&format!("{STAMP} ACCEPTANCE: fail\n"));
        std::fs::write(self.gh.join(format!("log.{id}")), text).unwrap();
    }

    /// The acceptance check passed on a rerun at the signed head, and CI passed there.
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

    fn request_at(&self, head: &str, method: &str) -> Value {
        self.told_ready(7, head);
        self.tool(
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head, "method": method}),
        )
        .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    fn pr_pushed(&self, head: &str) {
        self.tool(
            "pr",
            json!({"state": "pushed", "repo": self.repo, "pr": 7, "head": head, "task": "t1"}),
        )
        .unwrap_or_else(|e| panic!("pr pushed: {e:?}"));
    }

    fn printed(&self, id: i64) -> String {
        makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"))
    }

    /// The person's approval of entry `id` as printed now, signed with the approval key by the
    /// CLI's own function.
    fn approve_signed(&self, id: i64) -> Value {
        let text = makiba::status_local::merge_entry_approval(&self.db, id)
            .unwrap()
            .unwrap_or_else(|| panic!("entry {id} asks no approval"));
        let sig = makiba::cli::sign_approval(&self.key, &text).unwrap();
        self.door
            .handle(
                Some(&self.person),
                "merge",
                json!({"action": "approve", "id": id,
                       "shown": sha256_hex(&self.printed(id)), "signature": sig}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("approve: {e:?}"))
    }

    /// The secretary's request at the signed head and the person's signed approval of its entry;
    /// then the rerun of acceptance passed there. The entry.
    fn approved(&self) -> i64 {
        let v = self.request_at(&self.head, "squash");
        assert_eq!(v["status"], json!("pending"), "{v}");
        let n = v["pending_id"].as_i64().unwrap();
        let v = self.approve_signed(n);
        assert_eq!(v["status"], json!("approved"), "{v}");
        self.rerun_passed();
        n
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn attempts(&self) -> Vec<(i64, Value)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, payload_json FROM events WHERE kind = 'merge_attempted' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (id, t) = r.unwrap();
                (id, serde_json::from_str(&t).unwrap())
            })
            .collect()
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

    /// The outcome `kind` of attempt `attempt` at `head`, written as the merge pass writes it.
    fn outcome(&self, kind: &str, attempt: i64, head: &str) {
        self.event(
            kind,
            json!({"repo": self.repo, "pr": 7, "head": head, "attempt": attempt}),
        );
    }

    /// The request at `h` landed on the approval of entry `n`, asking the person nothing.
    fn lands_on(&self, h: &str, n: i64) {
        let v = self.request_at(h, "squash");
        assert_eq!(v["status"], json!("accepted"), "{v}");
        let attempts = self.attempts();
        let (_, last) = attempts.last().unwrap();
        assert_eq!(last["head"], json!(h), "{attempts:?}");
        assert_eq!(last["approved_by"], json!("person"), "{attempts:?}");
        assert_eq!(last["pending_id"], json!(n), "{attempts:?}");
        assert_eq!(self.open_entries(), 0);
    }

    /// The request at `h` is refused as before Issue 1801: no approval there, and condition (a)
    /// refuses the edited declared test.
    fn refused_at(&self, h: &str) {
        let v = self.request_at(h, "squash");
        assert_eq!(v["status"], json!("refused"), "{v}");
        let why = v["reason"].as_str().unwrap();
        assert!(
            why.contains("protected paths changed") && why.contains("tests/answer.rs"),
            "{v}"
        );
        assert!(self.attempts().is_empty(), "{:?}", self.attempts());
    }
}

#[test]
fn a_clean_merge_of_the_base_carries_the_signed_approval() {
    both("one", |name| {
        let c = Case::new(name);
        let n = c.approved();
        c.on_base("landing", &[("docs/one.md", "1\n")]);
        let h1 = c.merge_base();
        c.moved_to(&h1);
        c.lands_on(&h1, n);
    });
}

#[test]
fn two_clean_merges_of_the_base_carry_the_signed_approval() {
    both("two", |name| {
        let c = Case::new(name);
        let n = c.approved();
        c.on_base("landing", &[("docs/one.md", "1\n")]);
        let h1 = c.merge_base();
        c.moved_to(&h1);
        c.on_base("landing", &[("docs/two.md", "2\n")]);
        let h2 = c.merge_base();
        c.moved_to(&h2);
        c.lands_on(&h2, n);
    });
}

#[test]
fn an_own_commit_after_the_merge_is_not_carried() {
    both("own", |name| {
        let c = Case::new(name);
        c.approved();
        c.on_base("landing", &[("docs/one.md", "1\n")]);
        c.merge_base();
        let h2 = c.commit(
            "more",
            &[("src/lib.rs", "pub fn answer() -> u32 { 42 } // more\n")],
        );
        c.moved_to(&h2);
        c.refused_at(&h2);
    });
}

#[test]
fn a_merge_that_brings_a_change_of_the_checker_is_not_carried() {
    both("checker", |name| {
        let c = Case::new(name);
        c.approved();
        c.on_base(
            "checker",
            &[("scripts/acceptance-check.sh", "#!/bin/sh\necho base 2\n")],
        );
        let h1 = c.merge_base();
        c.moved_to(&h1);
        c.refused_at(&h1);
    });
}

#[test]
fn an_attempt_at_a_carried_head_spends_the_approval_for_later_heads() {
    both("spent", |name| {
        let c = Case::new(name);
        let n = c.approved();
        c.on_base("landing", &[("docs/one.md", "1\n")]);
        let h1 = c.merge_base();
        c.moved_to(&h1);
        c.lands_on(&h1, n);
        let first = c.attempts()[0].0;
        c.outcome("merge_failed", first, &h1);
        c.on_base("landing", &[("docs/two.md", "2\n")]);
        let h2 = c.merge_base();
        c.moved_to(&h2);
        let v = c.request_at(&h2, "squash");
        assert_ne!(v["status"], json!("accepted"), "{v}");
        assert_eq!(c.attempts().len(), 1, "{:?}", c.attempts());
    });
}

// ---- the gate's rule --------------------------------------------------------------------------------

const PAD: &str = "// 0\n// 1\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\n// 9\n";

/// A local repository: `main` holds `src/lib.rs`, the checker, `tests/answer.rs` (a comment block
/// apart from the branch's change) and the folder target `tests/folder/main.rs`; the branch
/// `feature` changes the end of `tests/answer.rs`. `signed` is the branch's head then.
struct Local {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    signed: String,
    n: usize,
}

const SET: [&str; 2] = ["changed tests/answer.rs", "ignored tests/folder 1"];

impl Local {
    fn new() -> Local {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        git_in(&dir, &["init", "-q", "-b", "main"]);
        let mut l = Local {
            _tmp: tmp,
            dir,
            signed: String::new(),
            n: 0,
        };
        l.write("src/lib.rs", "pub fn answer() -> u32 { 41 }\n");
        l.write(
            "scripts/acceptance-check.sh",
            &format!("#!/bin/sh\n{PAD}echo base\n"),
        );
        l.write("tests/answer.rs", PAD);
        l.write("tests/folder/main.rs", "#[test]\nfn f() {}\n");
        l.commit("base");
        l.g(&["checkout", "-q", "-b", "feature"]);
        l.write("tests/answer.rs", &format!("{PAD}#[test]\nfn a() {{}}\n"));
        l.commit("test");
        l.signed = l.g(&["rev-parse", "HEAD"]);
        l
    }

    fn g(&self, args: &[&str]) -> String {
        git_in(&self.dir, args)
    }

    fn write(&self, rel: &str, text: &str) {
        let f = self.dir.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }

    fn commit(&self, msg: &str) -> String {
        self.g(&["add", "--all"]);
        self.g(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.g(&["rev-parse", "HEAD"])
    }

    /// One commit on `main` made by `change`, then back on `feature`.
    fn on_main(&self, change: impl Fn(&Local)) {
        self.g(&["checkout", "-q", "main"]);
        change(self);
        self.commit("main");
        self.g(&["checkout", "-q", "feature"]);
    }

    /// A landing on `main` apart from the branch's files.
    fn landing(&mut self) {
        self.n += 1;
        let n = self.n;
        self.on_main(|l| l.write(&format!("docs/landing-{n}.md"), &format!("{n}\n")));
    }

    fn merge_main(&self) -> String {
        self.g(&["merge", "-q", "--no-ff", "--no-edit", "main"]);
        self.g(&["rev-parse", "HEAD"])
    }

    fn base(&self) -> String {
        self.g(&["rev-parse", "main"])
    }

    fn carries(&self) -> bool {
        let set: Vec<String> = SET.iter().map(|s| s.to_string()).collect();
        let head = self.g(&["rev-parse", "HEAD"]);
        gate::acceptance_carries(&self.dir, &self.base(), &self.signed, &head, &set)
    }
}

#[test]
fn the_gate_carries_over_clean_merges_of_the_base_only() {
    // The signed head itself is not carried to: it is judged as its own.
    let l = Local::new();
    assert!(!l.carries());

    let mut l = Local::new();
    l.landing();
    l.merge_main();
    assert!(l.carries(), "one clean merge");
    l.landing();
    l.merge_main();
    assert!(l.carries(), "two clean merges");

    let mut l = Local::new();
    l.landing();
    l.merge_main();
    l.write("notes.txt", "own\n");
    l.commit("own");
    assert!(!l.carries(), "an own commit");

    let l = Local::new();
    l.on_main(|l| l.write("src/lib.rs", "pub fn answer() -> u32 { 40 }\n"));
    l.write("src/lib.rs", "pub fn answer() -> u32 { 42 }\n");
    l.commit("fix");
    let signed = l.g(&["rev-parse", "HEAD"]);
    let l = Local { signed, ..l };
    assert!(!git_tried(&l.dir, &["merge", "-q", "--no-edit", "main"]));
    l.write("src/lib.rs", "pub fn answer() -> u32 { 42 }\n");
    l.g(&["add", "src/lib.rs"]);
    l.g(&["commit", "-q", "--no-edit"]);
    assert!(!l.carries(), "a merge resolved by hand");

    let mut l = Local::new();
    l.landing();
    l.g(&["merge", "-q", "--no-ff", "--no-commit", "main"]);
    l.write("notes.txt", "slipped in\n");
    l.g(&["add", "notes.txt"]);
    l.g(&["commit", "-q", "--no-edit"]);
    assert!(!l.carries(), "a merge with an edit of its own");

    let l = Local::new();
    l.g(&["checkout", "-q", "-b", "side", "main"]);
    l.write("docs/side.md", "side\n");
    l.commit("side");
    l.g(&["checkout", "-q", "feature"]);
    l.g(&["merge", "-q", "--no-ff", "--no-edit", "side"]);
    assert!(!l.carries(), "a merge of a branch the base does not hold");
}

#[test]
fn the_gate_does_not_carry_over_a_base_change_of_what_the_approval_covers() {
    let l = Local::new();
    l.on_main(|l| l.write("tests/answer.rs", &PAD.replace("// 0\n", "// zero\n")));
    l.merge_main();
    assert!(!l.carries(), "a path of the set");

    let l = Local::new();
    l.on_main(|l| {
        l.g(&["update-index", "--chmod=+x", "tests/answer.rs"]);
        use std::os::unix::fs::PermissionsExt;
        let f = l.dir.join("tests/answer.rs");
        // not an executable: only the file's mode in git's tree is changed, nothing is run.
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    l.merge_main();
    assert!(!l.carries(), "the mode of a path of the set");

    let l = Local::new();
    l.on_main(|l| l.write("tests/folder/notes.txt", "x\n"));
    l.merge_main();
    assert!(!l.carries(), "a file inside a declared folder target");

    let l = Local::new();
    l.on_main(|l| {
        l.write(
            "scripts/acceptance-check.sh",
            &format!("#!/bin/sh\n// base 2\n{PAD}echo base\n"),
        )
    });
    l.merge_main();
    assert!(!l.carries(), "the checker");
}

#[test]
fn the_gate_carries_over_at_most_sixty_four_merges() {
    let mut l = Local::new();
    for _ in 0..gate::CARRY_STEPS {
        l.landing();
        l.merge_main();
    }
    assert_eq!(gate::CARRY_STEPS, 64);
    assert!(l.carries(), "64 merges");
    l.landing();
    l.merge_main();
    assert!(!l.carries(), "65 merges");
}
