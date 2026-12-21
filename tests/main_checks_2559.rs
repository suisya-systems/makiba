//! Issue 2559: after a landing makibad reads the checks of the default branch's new tip until they
//! have ended, and tells the secretary once when one is red and once when it is green again.
//!
//! Until now a job that fails only on the default branch was told to nobody: the watch of a pull
//! request ends at its landing. Here the test calls the pass `MainChecks::pass` itself. The ledger
//! holds the rows `landing.rs` and the watch write (`landing_scanned`, `pr_merged`), the project's
//! clone is a local repository, and `gh` is a stand-in that answers from files and refuses, in a
//! file the test reads at its end, every call that is not one of the pass's reads: so the pass
//! reruns nothing and merges nothing. No `makibad` runs, and no network.
//!
//! The pass reads a commit again at once here (`MAKIBA_MAIN_CHECKS_INTERVAL_MS` is 0), so "no
//! second notice" is asserted after more readings, counted in the stand-in's log. The ages of the
//! rules (10 minutes, 24 hours) are given to a landing by the time of its scan.

// source-scan: no, reads only temporary folders

mod common;

use makiba::daemon::main_checks::MainChecks;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only.
const HANG: Duration = Duration::from_secs(60);

/// `gh api [--paginate] <path> --jq <filter> --hostname github.com`, answered from the folder of
/// the repository's name: `<commit>.runs`, `<commit>.checks`, `<commit>.status`, `<id>.notes` and
/// `<id>.job`. A missing file is an empty answer; a file `<that name>.fail` fails the call.
const STAND_IN: &str = r#"#!/bin/sh
all="$*"
path=
for a in "$@"; do case "$a" in repos/*) path=$a ;; esac; done
name=${path#repos/o/}; name=${name%%/*}
dir="$FAKE_GH_DIR/$name"
refuse() { echo "$all" >> "$dir/refused"; echo "unexpected call: $all" >&2; exit 2; }
case "$all" in *--method*|*POST*) refuse ;; esac
case "$path" in
  */actions/runs\?head_sha=*) f=${path#*head_sha=}; f=${f%%&*}.runs ;;
  */commits/*/check-runs*) f=${path#*/commits/}; f=${f%%/*}.checks ;;
  */commits/*/status*) f=${path#*/commits/}; f=${f%%/*}.status ;;
  */check-runs/*/annotations) f=${path#*/check-runs/}; f=${f%%/*}.notes ;;
  */actions/jobs/*) f=${path##*/}.job ;;
  *) refuse ;;
esac
echo "$f" >> "$dir/calls"
if [ -e "$dir/$f.fail" ]; then echo "gh: Server Error (HTTP 500)" >&2; exit 1; fi
if [ -e "$dir/$f" ]; then cat "$dir/$f"; fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();

/// The folder of the stand-in and of the clones. The environment is set once.
fn home() -> PathBuf {
    HOME.get_or_init(|| {
        let home = common::exe::private_folder("main-checks-");
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_MAIN_CHECKS_INTERVAL_MS", "0");
        }
        home
    })
    .path()
    .to_path_buf()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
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

/// A project's ledger, clone and GitHub answers.
struct World {
    _tmp: tempfile::TempDir,
    name: String,
    clone: PathBuf,
    gh: PathBuf,
    w: StateWriter,
    pass: MainChecks,
    tip: String,
}

impl World {
    fn new(name: &str) -> World {
        let home = home();
        let gh = home.join(name);
        let clone = home.join("repos").join(name);
        std::fs::create_dir_all(&gh).unwrap();
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let tip = git(&clone, &["rev-parse", "HEAD"]);
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        World {
            _tmp: tmp,
            name: name.into(),
            clone,
            gh,
            w,
            pass: MainChecks::from_env(home.join("repos")),
            tip,
        }
    }

    /// A new start of makibad: nothing but the ledger is kept.
    fn restart(&mut self) {
        self.pass = MainChecks::from_env(home().join("repos"));
    }

    fn event(&self, kind: &str, task: Option<&str>, at: Option<&str>, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                occurred_at: at,
                run_task_id: task,
                project_slug: Some(&self.name),
                ..Default::default()
            })
            .unwrap()
    }

    /// The pull requests `prs` land, each of the run `t<pr>` and as one commit, and the landing
    /// scan records the new tip as `minutes` ago. The tip.
    fn land_ago(&mut self, prs: &[i64], minutes: i64) -> String {
        let from = self.tip.clone();
        for pr in prs {
            git(
                &self.clone,
                &["commit", "-q", "--allow-empty", "-m", &format!("pr {pr}")],
            );
            self.tip = git(&self.clone, &["rev-parse", "HEAD"]);
            let task = format!("t{pr}");
            self.w
                .upsert_run(&RunUpsert {
                    task_id: &task,
                    project_slug: &self.name,
                    title: Some("T"),
                    status: Some("review"),
                    ..Default::default()
                })
                .unwrap();
            self.event(
                "pr_merged",
                Some(&task),
                None,
                json!({"repo": self.repo(), "pr": pr, "merge_commit": self.tip}),
            );
        }
        let at: String = self
            .w
            .conn()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [format!("-{minutes} minutes")],
                |r| r.get(0),
            )
            .unwrap();
        let last = format!("t{}", prs[prs.len() - 1]);
        self.event(
            "landing_scanned",
            Some(&last),
            Some(&at),
            json!({"repo": self.repo(), "pr": prs[prs.len() - 1], "merge_commit": self.tip,
                   "landed_event": 1, "base": "main", "base_head": self.tip, "from": from}),
        );
        self.tip.clone()
    }

    fn land(&mut self, prs: &[i64]) -> String {
        self.land_ago(prs, 0)
    }

    fn repo(&self) -> String {
        format!("o/{}", self.name)
    }

    fn put(&self, file: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        // In one step: the stand-in may read the file at any moment.
        let new = self.gh.join("new");
        std::fs::write(&new, text).unwrap();
        std::fs::rename(&new, self.gh.join(file)).unwrap();
    }

    fn fail(&self, file: &str, fails: bool) {
        let f = self.gh.join(format!("{file}.fail"));
        if fails {
            std::fs::write(f, "").unwrap();
        } else {
            std::fs::remove_file(f).unwrap();
        }
    }

    /// The push run of `commit` (suite 1, workflow 7) in `status`, with the checks `(name, id,
    /// conclusion)`; no conclusion: still going.
    fn ci(&self, commit: &str, status: &str, checks: &[(&str, i64, Option<&str>)]) {
        let checks: Vec<Value> = checks
            .iter()
            .map(|(name, id, conclusion)| check(name, *id, *conclusion, 1))
            .collect();
        self.put(&format!("{commit}.checks"), &checks);
        self.put(
            &format!("{commit}.runs"),
            &[json!({"suite": 1, "event": "push", "status": status, "workflow": 7})],
        );
    }

    /// How often `commit` was read to the last of its three calls.
    fn reads(&self, commit: &str) -> usize {
        let last = format!("{commit}.status");
        std::fs::read_to_string(self.gh.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| **l == last)
            .count()
    }

    /// Passes until `done`.
    fn until(&mut self, what: &str, done: impl Fn(&World) -> bool) {
        let start = Instant::now();
        loop {
            self.pass.pass(&self.w).unwrap();
            if done(self) {
                return;
            }
            assert!(
                start.elapsed() < HANG,
                "{what}: records {:?}; notices {:?}",
                self.records(),
                self.notices()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Passes until `commit` was read `n` times more and what those readings found is written: the
    /// reading after the n-th starts only once the n-th was taken in.
    fn read_more(&mut self, commit: &str, n: usize) {
        let want = self.reads(commit) + n + 1;
        self.until("more readings", |c| c.reads(commit) >= want);
    }

    /// The `main_checks_read` payloads, oldest first.
    fn records(&self) -> Vec<Value> {
        self.w
            .conn()
            .prepare("SELECT payload_json FROM events WHERE kind = 'main_checks_read' ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    fn record(&self, commit: &str) -> Value {
        self.records()
            .into_iter()
            .rfind(|p| p["commit"] == json!(commit))
            .unwrap_or(Value::Null)
    }

    fn ended(&self, commit: &str) -> bool {
        self.record(commit)["ended"] == json!(true)
    }

    fn until_ended(&mut self, commit: &str) {
        self.until("the commit ends", |c| c.ended(commit));
    }

    /// The secretary's notices, oldest first: the text, and whether it is held.
    fn notices(&self) -> Vec<(String, bool)> {
        self.w
            .conn()
            .prepare(
                "SELECT m.body, coalesce(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.recipient = 'secretary' ORDER BY m.id",
            )
            .unwrap()
            .query_map([], |r| r.try_into())
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn until_notices(&mut self, n: usize) -> (String, bool) {
        self.until("a notice", |c| c.notices().len() >= n);
        let all = self.notices();
        assert_eq!(all.len(), n, "{all:?}");
        all[n - 1].clone()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let refused = std::fs::read_to_string(self.gh.join("refused")).unwrap_or_default();
            assert_eq!(refused, "", "a call that is not one of the pass's reads");
        }
    }
}

fn check(name: &str, id: i64, conclusion: Option<&str>, suite: i64) -> Value {
    let status = if conclusion.is_some() {
        "completed"
    } else {
        "in_progress"
    };
    json!({"name": name, "status": status, "conclusion": conclusion, "id": id,
           "app": "github-actions", "url": format!("https://example.com/job/{id}"), "suite": suite})
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "{p:?} not in: {text}");
    }
}

#[test]
fn a_red_check_is_told_once_with_what_landed_since_it_was_green() {
    let mut c = World::new("red");
    let a = c.land(&[10]);
    c.ci(
        &a,
        "completed",
        &[("mac", 1, Some("success")), ("lint", 2, Some("success"))],
    );
    c.until_ended(&a);
    assert_eq!(c.notices(), vec![]);

    let b = c.land(&[11, 12]);
    c.ci(
        &b,
        "completed",
        &[("mac", 3, Some("failure")), ("lint", 4, Some("success"))],
    );
    let (text, held) = c.until_notices(1);
    assert!(!held, "the first red wakes the secretary: {text}");
    has(
        &text,
        &[
            "mac is red",
            &b,
            &a[..7],
            "#11 (task t11)",
            "#12 (task t12)",
            "https://example.com/job/3",
            "File an Issue",
            "No merge is held",
        ],
    );
    assert!(!text.contains("#10"), "it landed before the green: {text}");
    assert!(!text.contains("lint"), "it passed: {text}");
    c.until_ended(&b);
    c.read_more(&b, 2);
    c.restart();
    c.read_more(&b, 2);
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());
}

#[test]
fn a_red_that_stays_is_held_and_its_green_is_told_once() {
    let mut c = World::new("again");
    let b = c.land(&[1]);
    c.ci(&b, "completed", &[("mac", 1, Some("failure"))]);
    let (text, held) = c.until_notices(1);
    assert!(!held);
    has(
        &text,
        &["no commit on record where it was green", "#1 (task t1)"],
    );
    c.until_ended(&b);

    let still = c.land(&[2]);
    c.ci(&still, "completed", &[("mac", 2, Some("failure"))]);
    let (text, held) = c.until_notices(2);
    assert!(held, "a repeat wakes nobody: {text}");
    has(&text, &["mac is red", &still]);
    c.until_ended(&still);

    let green = c.land(&[3]);
    c.ci(&green, "completed", &[("mac", 3, Some("success"))]);
    let (text, held) = c.until_notices(3);
    assert!(held, "a green asks nothing: {text}");
    has(&text, &["mac is green again", &green, &still[..7]]);
    c.until_ended(&green);

    c.restart();
    let next = c.land(&[4]);
    c.ci(&next, "completed", &[("mac", 4, Some("success"))]);
    c.until_ended(&next);
    assert_eq!(c.notices().len(), 3, "{:?}", c.notices());
}

#[test]
fn a_job_github_never_started_is_not_told_as_a_failure() {
    let mut c = World::new("never");
    let a = c.land(&[1]);
    c.ci(&a, "completed", &[("mac", 5, Some("failure"))]);
    c.put(
        "5.notes",
        &[json!("The job was not acquired by Runner of type hosted")],
    );
    c.put(
        "5.job",
        &[json!({"run_id": 9, "run_attempt": 1, "runner_name": "", "steps": []})],
    );
    c.fail("5.notes", true);
    c.read_more(&a, 3);
    assert_eq!(c.notices(), vec![], "the job could not be read");
    assert!(!c.ended(&a));

    c.fail("5.notes", false);
    let (text, held) = c.until_notices(1);
    assert!(!held);
    has(
        &text,
        &[
            "GitHub never started mac",
            "not a failure",
            "https://example.com/job/5",
        ],
    );
    assert!(!text.contains("is red"), "{text}");
    c.until_ended(&a);

    // Rerun by hand, it runs and fails: that is news.
    c.ci(&a, "completed", &[("mac", 6, Some("failure"))]);
    let (text, held) = c.until_notices(2);
    assert!(!held);
    has(&text, &["mac is red"]);
}

#[test]
fn a_commit_is_read_until_the_branchs_own_checks_have_ended() {
    let mut c = World::new("pending");
    let a = c.land(&[1]);
    // The merge queue's run of the same commit has finished; the push run is not there yet.
    c.put(
        &format!("{a}.checks"),
        &[check("queue", 1, Some("failure"), 8)],
    );
    let queue = json!({"suite": 8, "event": "merge_group", "status": "completed", "workflow": 7});
    c.put(&format!("{a}.runs"), std::slice::from_ref(&queue));
    c.read_more(&a, 3);
    assert!(!c.ended(&a));
    assert_eq!(c.notices(), vec![]);

    // One check of the push run is red, the other still going.
    c.put(
        &format!("{a}.runs"),
        &[
            queue,
            json!({"suite": 1, "event": "push", "status": "in_progress", "workflow": 7}),
        ],
    );
    c.put(
        &format!("{a}.checks"),
        &[
            check("queue", 1, Some("failure"), 8),
            check("tests", 2, Some("failure"), 1),
            check("mac", 3, None, 1),
        ],
    );
    let (text, _) = c.until_notices(1);
    has(&text, &["tests is red"]);
    assert!(!text.contains("queue"), "{text}");

    // A newer landing does not end the reading of this one.
    let b = c.land(&[2]);
    c.ci(
        &b,
        "completed",
        &[("tests", 4, Some("success")), ("mac", 5, Some("success"))],
    );
    c.until_ended(&b);
    assert!(!c.ended(&a));
    c.ci(
        &a,
        "completed",
        &[("tests", 2, Some("failure")), ("mac", 3, Some("failure"))],
    );
    c.until_ended(&a);
    let all = c.notices();
    let last = all.last().unwrap();
    has(&last.0, &["mac is red", &a, "The newer commit", &b[..7]]);
    assert!(last.1, "a newer commit passed it already: {}", last.0);
}

#[test]
fn a_rerun_by_hand_on_the_newest_commit_is_seen() {
    let mut c = World::new("rerun");
    let a = c.land(&[1]);
    c.ci(&a, "completed", &[("mac", 1, Some("failure"))]);
    c.until_notices(1);
    c.until_ended(&a);
    c.ci(&a, "in_progress", &[("mac", 2, None)]);
    c.until("the rerun is seen", |c| {
        c.record(&a)["checks"]["mac"] == json!("pending")
    });
    c.restart();
    c.ci(&a, "completed", &[("mac", 2, Some("success"))]);
    let (text, _) = c.until_notices(2);
    has(&text, &["mac is green again"]);
}

#[test]
fn a_run_that_waits_with_no_check_keeps_the_commit_read() {
    let mut c = World::new("queued");
    let a = c.land_ago(&[1], 30);
    c.ci(&a, "queued", &[]);
    c.read_more(&a, 3);
    assert!(!c.ended(&a), "its run is not over");
    c.ci(&a, "completed", &[("mac", 1, Some("failure"))]);
    c.until_notices(1);

    // No run and no check at all: over after ten minutes, and nothing is told.
    let mut c = World::new("empty");
    let young = c.land(&[1]);
    c.read_more(&young, 3);
    assert!(!c.ended(&young));
    let old = c.land_ago(&[2], 11);
    c.until_ended(&old);
    assert_eq!(c.notices(), vec![]);
}

#[test]
fn a_long_history_loses_no_open_commit_and_repeats_nothing() {
    let mut c = World::new("history");
    let a = c.land(&[1]);
    c.ci(
        &a,
        "in_progress",
        &[("tests", 1, Some("failure")), ("mac", 2, None)],
    );
    c.until_notices(1);
    c.w.transaction(|_| {
        for n in 0..500 {
            c.event(
                "main_checks_read",
                None,
                None,
                json!({"project": c.name, "repo": c.repo(), "branch": "main",
                       "commit": format!("{n:040}"), "scan": 0, "from": "", "checks": {},
                       "ended": true, "told": []}),
            );
        }
        Ok(())
    })
    .unwrap();
    c.restart();
    c.read_more(&a, 2);
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());
    c.ci(
        &a,
        "completed",
        &[("tests", 1, Some("failure")), ("mac", 2, Some("failure"))],
    );
    let (text, _) = c.until_notices(2);
    has(&text, &["mac is red"]);
    assert!(!text.contains("tests"), "told before: {text}");
    c.until_ended(&a);
}

#[test]
fn the_last_green_is_the_newest_commit_that_passed_whenever_it_was_recorded() {
    let mut c = World::new("order");
    let a = c.land(&[1]);
    c.ci(&a, "in_progress", &[("mac", 1, None)]);
    c.read_more(&a, 1);
    // B passes `mac` while another check of it is still going.
    let b = c.land(&[2]);
    c.ci(
        &b,
        "in_progress",
        &[("mac", 2, Some("success")), ("slow", 3, None)],
    );
    c.until("B's pass", |c| {
        c.record(&b)["checks"]["mac"] == json!("passed")
    });
    c.ci(&a, "completed", &[("mac", 1, Some("success"))]);
    c.until_ended(&a);
    c.restart();
    let red = c.land(&[3]);
    c.ci(&red, "completed", &[("mac", 4, Some("failure"))]);
    let (text, _) = c.until_notices(1);
    has(&text, &["mac is red", &b[..7], "#3 (task t3)"]);
    assert!(!text.contains("#2"), "B holds it, and B was green: {text}");
    assert!(!c.ended(&b));
}

#[test]
fn a_pending_check_under_a_failed_name_keeps_the_commit_read() {
    let mut c = World::new("names");
    let other = |conclusion: Option<&str>| {
        let mut e = check("tests", 2, conclusion, 5);
        e["app"] = json!("another-ci");
        e
    };
    let a = c.land(&[1]);
    c.ci(&a, "completed", &[]);
    c.put(
        &format!("{a}.checks"),
        &[check("tests", 1, Some("failure"), 1), other(None)],
    );
    c.until_notices(1);
    let b = c.land(&[2]);
    c.ci(&b, "completed", &[("tests", 3, Some("success"))]);
    c.until_ended(&b);
    c.read_more(&a, 3);
    assert!(!c.ended(&a), "the other producer's check is not over");
    c.put(
        &format!("{a}.checks"),
        &[
            check("tests", 1, Some("failure"), 1),
            other(Some("success")),
        ],
    );
    c.until_ended(&a);
}

#[test]
fn an_unread_answer_concludes_nothing_and_a_day_ends_the_reading() {
    let mut c = World::new("unread");
    let a = c.land(&[1]);
    c.ci(&a, "completed", &[("mac", 1, Some("failure"))]);
    c.fail(&format!("{a}.status"), true);
    c.read_more(&a, 3);
    assert_eq!(c.notices(), vec![]);
    assert!(!c.ended(&a));

    let old = c.land_ago(&[2], 24 * 60 + 1);
    c.ci(
        &old,
        "in_progress",
        &[("mac", 2, None), ("lint", 3, Some("success"))],
    );
    let (text, held) = c.until_notices(1);
    assert!(!held);
    has(&text, &["not ended a day after the landing", "mac", &old]);
    assert!(!text.contains("lint"), "{text}");
    assert!(c.ended(&old));
    c.read_more(&old, 2);
    c.restart();
    c.read_more(&old, 2);
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());
}

/// The SQLite virtual machine steps of one pass.
fn steps(c: &mut World) -> u64 {
    let count = Arc::new(AtomicU64::new(0));
    let n = Arc::clone(&count);
    c.w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                n.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    c.pass.pass(&c.w).unwrap();
    c.w.conn_mut()
        .progress_handler(1, None::<fn() -> bool>)
        .unwrap();
    count.load(Ordering::Relaxed)
}

/// A tick with nothing to read costs one lookup in an index, however long the history is.
#[test]
fn an_idle_tick_costs_one_indexed_read() {
    let mut idle = Vec::new();
    for (name, history) in [("idle-short", 0), ("idle-long", 2000)] {
        let mut c = World::new(name);
        c.w.ensure_project(name, None, None).unwrap();
        // One transaction: thousands of commits to the disk would only make the test slow.
        c.w.transaction(|_| {
            for n in 0..history {
                for kind in ["main_checks_read", "landing_scanned", "pr_merged"] {
                    let payload =
                        json!({"project": name, "commit": format!("{n:040}"), "ended": true});
                    c.event(kind, None, None, payload);
                }
            }
            Ok(())
        })
        .unwrap();
        let a = c.land(&[1]);
        c.ci(&a, "completed", &[("mac", 1, Some("success"))]);
        c.until_ended(&a);
        let reads = c.reads(&a);
        idle.push(steps(&mut c));
        assert_eq!(c.reads(&a), reads, "nothing is read");
    }
    assert_eq!(idle[0], idle[1], "the history's length changes the cost");
    assert!((1..=20).contains(&idle[0]), "{idle:?}");
}
