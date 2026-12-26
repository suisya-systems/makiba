//! Issue 1160: a dependency of another repository is read by its state.
//!
//! On 2026-12-01 range 65 left out an Issue as `dependency_unreadable (<owner>/<name>#713 is of
//! another repository)` although that Issue was closed. Now the range's read and the triage scan
//! look up such a dependency with `gh issue view`: closed is met, open holds the Issue, and a
//! lookup that fails leaves it out as `dependency_unreadable`, naming the ref and saying it could
//! not be read. An admitted candidate is not held by a run of its own project that names the same
//! number as its dependency of another repository, while a dependency naming the project's own
//! repository keeps its landing hold.
//!
//! The scaffolding is that of `tests/belt_dependency_words.rs`: the daemon runs in this process on
//! the stand-in base, `gh` is a stand-in script answering from files per repository (a view with
//! no file fails), and no test reaches the network.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const HEAD: &str = "Brief head of the range: design first, then code; stop and ask before anything outside the issue.";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue|pr list --repo github.com/<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo github.com/<o>/<n> ...: the file <what>-<n>.json, else a failure.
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
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
echo "$what $num $state" >> "$dir/calls"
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

/// The folder the tests share: the `gh` stand-in and its answers, the repositories, the
/// workplaces. Each test uses a project of its own in it.
fn init() -> PathBuf {
    INIT.call_once(|| {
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
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
            std::env::remove_var("MAKIBA_FAKE_AGENT");
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "1000");
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "200");
            // An active range is read again every 300 ms, so the test sees reads after approval.
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "300");
            std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "init.defaultBranch=main",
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

fn issue(number: i64, title: &str, body: &str, comment: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [], "milestone": null,
           "createdAt": "2026-11-01T00:00:00Z", "updatedAt": "2026-11-01T00:00:00Z",
           "comments": [{"id": "C1", "author": {"login": "someone"}, "body": comment,
                         "createdAt": "2026-11-02T00:00:00Z"}]})
}

/// One organization with one project `slug` (GitHub `o/<slug>`), its door and its daemon.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    answers: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// `issues`: the open Issues the stand-in answers. The daemon is started when `run` is true.
    fn new(slug: &str, issues: &[Value], run: bool) -> Org {
        let home = init();
        // A clone with a GitHub name (`projects.origin_url`) and a local origin for git.
        let repo = home.join("repos").join(slug);
        let origin = home.join("origins").join(format!("{slug}.git"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&home, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let answers = home.join("answers").join(format!("o_{slug}"));
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(
            answers.join("issue-open.json"),
            Value::Array(issues.to_vec()).to_string(),
        )
        .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let stop = Arc::new(AtomicBool::new(false));
        let daemon = run.then(|| {
            let (dir, flag) = (dir.clone(), Arc::clone(&stop));
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag))
        });
        Org {
            _tmp: tmp,
            db,
            answers,
            door,
            person,
            secretary,
            slug: slug.into(),
            stop,
            daemon,
        }
    }

    fn handle(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        self.handle(key, verb, args.clone())
            .unwrap_or_else(|e| panic!("{verb} {args} refused: {e:?}"))
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn run_exists(&self, task: &str) -> bool {
        self.conn()
            .query_row("SELECT 1 FROM runs WHERE task_id = ?1", [task], |_| Ok(()))
            .optional()
            .unwrap()
            .is_some()
    }

    /// The payloads of the events of `kind`, oldest first, with their actor.
    fn events(&self, kind: &str) -> Vec<(Option<String>, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT actor, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            let p: String = r.get(1)?;
            Ok((r.get(0)?, serde_json::from_str(&p).unwrap()))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The person's `status --json`, through the door.
    fn status(&self) -> Value {
        self.call(&self.person, "status", json!({}))
    }

    /// The range `id` on the read surface.
    fn range(&self, id: i64) -> Value {
        let s = self.status();
        s["ranges"]
            .as_array()
            .unwrap_or_else(|| panic!("status has no ranges[]: {s}"))
            .iter()
            .find(|r| r["id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("range {id} not listed: {s}"))
    }

    /// The read of range `id` has been recorded, complete.
    fn read_done(&self, id: i64) -> bool {
        self.events("range_read")
            .iter()
            .any(|(_, p)| p["range_id"] == json!(id) && p["complete"] == json!(true))
    }

    /// Propose a range of `issues` with `at_once` 1 and `budget_tasks` `budget` as the secretary;
    /// returns its id.
    fn propose(&self, issues: &[i64], budget: i64) -> i64 {
        let r = self.call(
            &self.secretary,
            "range",
            json!({"action": "propose", "project": self.slug, "issues": issues, "at_once": 1,
                   "budget_tasks": budget, "brief_head": HEAD}),
        );
        r["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("no range id: {r}"))
    }

    /// Approve range `id` with the person key, on the read the read surface shows.
    fn approve(&self, id: i64) {
        wait("the read of the draft", || self.read_done(id));
        let range = self.range(id);
        // The mode the read surface shows is the one the approval binds (Issue 326).
        let (read, mode) = (range["read_id"].clone(), range["approves_under"].clone());
        self.call(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read, "approval_mode": mode}),
        );
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn candidate(range: &Value, n: i64) -> Value {
    range["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no candidates[]: {range}"))
        .iter()
        .find(|c| c["issue"] == json!(n))
        .cloned()
        .unwrap_or_else(|| panic!("no candidate {n}: {range}"))
}

/// The Issues of the cases: 1 depends on a closed home Issue and a closed one of another
/// repository, 2 on an open one of another repository, 4 on one whose repository cannot be read.
fn three_issues() -> Vec<Value> {
    vec![
        issue(
            1,
            "One",
            "Builds on others.\n\nDepends on #3 and x/other#713\n",
            "-",
        ),
        issue(
            2,
            "Two",
            "Waits elsewhere.\n\nDepends on x/other#714\n",
            "-",
        ),
        issue(4, "Four", "Out of reach.\n\nDepends on gone/repo#5\n", "-"),
    ]
}

/// The answers of the other repository: #713 closed, #714 open; `gone/repo` has none.
fn answer_other(home: &Path) {
    let other = home.join("answers").join("x_other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("issue-713.json"),
        json!({"number": 713, "state": "CLOSED"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        other.join("issue-714.json"),
        json!({"number": 714, "state": "OPEN"}).to_string(),
    )
    .unwrap();
}

fn answer_view(org: &Org, n: i64, state: &str) {
    std::fs::write(
        org.answers.join(format!("issue-{n}.json")),
        json!({"number": n, "title": format!("Issue {n}"), "state": state}).to_string(),
    )
    .unwrap();
}

fn why(c: &Value) -> String {
    c["left_out_why"].as_str().unwrap_or("").to_string()
}

/// The range's read: a closed dependency of another repository is met, an open one holds its
/// Issue as `waits_for <owner>/<name>#<n>`, and one whose lookup fails is `dependency_unreadable`
/// naming the ref and that it could not be read.
#[test]
fn the_range_reads_a_dependency_of_another_repository_by_its_state() {
    let home = init();
    answer_other(&home);
    let org = Org::new("xrange", &three_issues(), true);
    answer_view(&org, 3, "CLOSED");
    let id = org.propose(&[1, 2, 4], 3);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);

    let one = candidate(&draft, 1);
    assert_eq!(one["admitted"], json!(true), "#1 is admitted: {draft}");
    assert!(one["left_out_why"].is_null(), "{draft}");

    let two = candidate(&draft, 2);
    assert_eq!(two["admitted"], json!(false), "{draft}");
    assert_eq!(why(&two), "waits_for x/other#714", "{draft}");

    let four = candidate(&draft, 4);
    assert_eq!(four["admitted"], json!(false), "{draft}");
    assert!(
        why(&four).starts_with("dependency_unreadable (gone/repo#5 could not be read"),
        "{draft}"
    );
}

/// A finished run of the project with a merge its clone does not hold yet, naming `<slug>#<n>`.
fn unlanded_run(org: &Org, task: &str, n: i64, pr: i64) {
    let w = StateWriter::open(&org.db).unwrap();
    let refs = [format!("{}#{n}", org.slug)];
    let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: &org.slug,
        title: Some(task),
        status: Some("completed"),
        issue_refs: Some(&refs),
        ..Default::default()
    })
    .unwrap();
    let repo = format!("o/{}", org.slug);
    for (kind, payload) in [
        (
            "pr_opened",
            json!({"repo": repo, "pr": pr, "head_oid": "a".repeat(40), "task_id": task}),
        ),
        (
            "pr_merged",
            json!({"repo": repo, "pr": pr, "merge_commit": "f".repeat(40),
                   "title": task, "task_id": task}),
        ),
    ] {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }
}

/// An approved range: #1's closed dependency `x/other#713` is not held by the project's run
/// naming its own #713, so #1 is dispatched; #6's `o/<slug>#20` names the project's own
/// repository, so #6 stays held for #20's landing although it is listed first.
#[test]
fn an_admitted_dependency_of_another_repository_is_not_held_by_a_home_run_of_its_number() {
    let home = init();
    answer_other(&home);
    let slug = "xland";
    let org = Org::new(
        slug,
        &[
            issue(
                6,
                "Six",
                &format!("On top.\n\nDepends on o/{slug}#20\n"),
                "-",
            ),
            issue(1, "One", "Elsewhere.\n\nDepends on x/other#713\n", "-"),
        ],
        true,
    );
    answer_view(&org, 20, "CLOSED");
    unlanded_run(&org, "t20", 20, 8);
    unlanded_run(&org, "t713", 713, 9);
    let id = org.propose(&[6, 1], 3);
    org.approve(id);
    let task = format!("r{id}-1");
    wait("the task of #1", || org.run_exists(&task));
    let range = org.range(id);
    assert_eq!(candidate(&range, 6)["admitted"], json!(true), "{range}");
    assert!(!org.run_exists(&format!("r{id}-6")), "#6 went in: {range}");
}

/// The triage after a close: #1 is a candidate with no "treated resolved" signal, #2 is held by
/// its open dependency of another repository, #4 is left out as `dependency_unreadable` naming
/// the ref, and the notice says the dependency of another repository was not read.
#[test]
fn the_triage_reads_a_dependency_of_another_repository_by_its_state() {
    let home = init();
    answer_other(&home);
    let slug = "xtriage";
    std::fs::write(
        home.join("goals").join("o").join(format!("{slug}.md")),
        "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n",
    )
    .unwrap();
    let org = Org::new(slug, &three_issues(), true);
    answer_view(&org, 3, "CLOSED");
    {
        let w = StateWriter::open(&org.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: slug,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "run_closed",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": "t1"})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    }
    wait("the scan", || {
        !org.events("work_discovery_scanned").is_empty()
    });
    let (_, scan) = org.events("work_discovery_scanned").remove(0);
    let repo = format!("o/{slug}");
    let candidates = scan["candidates"].as_array().cloned().unwrap_or_default();
    let one = candidates
        .iter()
        .find(|c| c["issue"] == json!(1))
        .unwrap_or_else(|| panic!("#1 is no candidate: {scan}"));
    assert!(
        !one["why"]
            .as_str()
            .unwrap_or("")
            .contains("treated resolved"),
        "{scan}"
    );
    for n in [2, 4] {
        assert!(
            !candidates.iter().any(|c| c["issue"] == json!(n)),
            "#{n} is a candidate: {scan}"
        );
    }
    let left = |n: i64| -> Value {
        scan["left_out"]
            .as_array()
            .unwrap_or_else(|| panic!("no left_out[]: {scan}"))
            .iter()
            .find(|l| l["issue"] == json!(n))
            .cloned()
            .unwrap_or_else(|| panic!("#{n} not left out: {scan}"))
    };
    let two = left(2);
    assert_eq!(two["kind"], json!("blocked"), "{scan}");
    assert!(
        two["reason"].as_str().unwrap_or("").contains("x/other#714"),
        "{scan}"
    );
    let four = left(4);
    assert_eq!(four["kind"], json!("dependency_unreadable"), "{scan}");
    let reason = four["reason"].as_str().unwrap_or("");
    assert!(
        reason.starts_with("a dependency of another repository could not be read: gone/repo#5"),
        "{scan}"
    );
    let notice: String = org
        .conn()
        .query_row(
            "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
               AND recipient = 'secretary' AND body LIKE 'Triage after a close%'
             ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
        .unwrap_or_else(|| panic!("no triage notice: {scan}"));
    assert!(
        notice.contains(&format!(
            "Dependency of another repository not read: {repo}#4 Four: gone/repo#5"
        )),
        "{notice}"
    );
}
