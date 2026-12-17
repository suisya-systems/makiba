//! Issue 2342: a review round whose reader ends with no answer uses no round. A reader run cut
//! short (its connection dropped, or the program ended by a signal) with no FINDINGS line is run
//! again once inside the round; cut again, the round is answered not established and is not
//! counted (`counted: false`, `cut: true`). A round makibad's own stop left with no answer is not
//! counted at the next admission. At most 3 such uncounted rounds a task and kind; past that a cut
//! round counts as before (line L_K10: a bounded number of times).
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the readers are stand-in scripts this test writes (the shape of
//! tests/review_capacity_retry_2214.rs). The boundary stand-in runs the reader as its child and
//! exits with its status, so a reader killed by a signal gives 128 + N, as bubblewrap reports it.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The person key's content.
const PERSON_KEY: &str = "5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c";

/// The waits between capacity attempts: short, as the 2214 test's.
const WAITS: [Duration; 3] = [Duration::from_millis(5); 3];

/// A hang watchdog for the one wait on a mark below.
const WATCHDOG: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process. The base holds a trust list
/// naming `src/guard.rs`, so that a design on another file can get the extra round.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::write(repo.join(".github/trust-paths"), "src/guard.rs\n").unwrap();
        git(&repo, &["add", "file.txt", ".github/trust-paths"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// The "other" stand-in (codex). While `<self>.cut` holds a number above 0 it lowers it, reads
/// the files under review and is cut as `<self>.how` says: `conn` (default), an `error` event of a
/// dropped stream and exit 1; `conn0`, a failed turn of a dropped stream and exit 0; `kill`, it
/// kills itself with SIGKILL. With `<self>.hold` there it takes the hold (removes it, writes
/// `<self>.waiting`) and waits for `<self>.go` before it answers (a minute at most, a hang
/// watchdog). With `<self>.broken` there it
/// fails for another cause. Else it answers with the findings kept beside it, none by default.
const OTHER: &str = r#"if [ -e "$0.hold" ] && rm "$0.hold" 2>/dev/null; then
  : > "$0.waiting"
  i=0
  while [ ! -e "$0.go" ] && [ "$i" -lt 1200 ]; do sleep 0.05; i=$((i + 1)); done
fi
n=$(cat "$0.cut" 2>/dev/null || echo 0)
if [ "$n" -gt 0 ]; then
  echo $((n - 1)) > "$0.cut"
  printf '%s\n' '{"type":"turn.started"}'
  printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
  printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
  case "$(cat "$0.how" 2>/dev/null)" in
    kill) kill -9 $$ ;;
    conn0)
      printf '%s\n' '{"type":"turn.failed","error":{"message":"stream disconnected before completion"}}'
      exit 0 ;;
    *)
      printf '%s\n' '{"type":"error","message":"stream disconnected before completion: error sending request for url"}'
      exit 1 ;;
  esac
fi
if [ -e "$0.broken" ]; then echo 'some other failure' >&2; exit 1; fi
printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
found=$(cat "$0.findings" 2>/dev/null || echo 'blocker=0 major=0 minor=0')
printf '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: %s"}}\n' "$found""#;

/// The body every design note here starts with: long enough to be a design.
const BODY: &str = "# Design\nAdd one plain source file that answers the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\n";

/// A design note on `src/plain.rs`, with `fixes` stated under `Fixes:` when there are any.
fn note(fixes: &[&str]) -> String {
    let mut n = BODY.to_string();
    if !fixes.is_empty() {
        n.push_str("Fixes:\n");
        for f in fixes {
            n.push_str(&format!("- {f}\n"));
        }
        n.push('\n');
    }
    n.push_str("Files:\n- src/plain.rs\n");
    n
}

/// The boundary stand-in: it drops the boundary's own arguments, runs the reader as its child and
/// exits with the child's status, as bubblewrap does (128 + N for a reader killed by signal N).
fn boundary(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\n\"$@\"\nexit $?\n",
    );
    p
}

/// A stand-in program at `path`: it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>` and the worker's
/// key. Codex is the only reader: no fresh-session program is there.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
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
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, OTHER);
    let door = door_on(&state, &other, &same);
    let o = Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
        same,
    };
    o.commit("a.txt");
    o
}

/// A door on `state`'s ledger with the readers of this test: a second one stands for makibad after
/// a restart.
fn door_on(state: &Path, other: &Path, same: &Path) -> Door {
    Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.to_path_buf(), same.to_path_buf())
    .with_review_boundary(boundary(state))
    .with_review_waits(WAITS.to_vec())
}

fn denied(r: &Response) -> String {
    match r {
        Err(e) if e.kind == ErrorKind::Conflict => e.message.clone(),
        other => panic!("expected a refused round, got {other:?}"),
    }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
    }

    fn review_at(&self, door: &Door, args: Value) -> Response {
        door.handle(Some(&self.worker), "review", args, None, true)
    }

    fn diff(&self) -> Response {
        self.review_at(&self.door, json!({"kind": "diff"}))
    }

    fn design(&self, note: &str) -> Response {
        self.design_at(&self.door, note)
    }

    fn design_at(&self, door: &Door, note: &str) -> Response {
        self.review_at(door, json!({"kind": "design", "note": note}))
    }

    /// The next `n` runs of the reader are cut, as `how` says.
    fn cut(&self, n: u32, how: &str) {
        std::fs::write(self.other.with_extension("cut"), format!("{n}\n")).unwrap();
        std::fs::write(self.other.with_extension("how"), how).unwrap();
    }

    fn findings(&self, blocker: u32, major: u32) {
        std::fs::write(
            self.other.with_extension("findings"),
            format!("blocker={blocker} major={major} minor=0"),
        )
        .unwrap();
    }

    /// The (id, payload) of the task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT id, payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, self.task.as_str()], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
        .map(|r| {
            let (id, p) = r.unwrap();
            (id, serde_json::from_str(&p).unwrap())
        })
        .collect()
    }

    /// The `codex_round_ended` payloads that name the start `started`.
    fn ends_of(&self, started: i64) -> Vec<Value> {
        self.events("codex_round_ended")
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| p["started"] == started)
            .collect()
    }
}

/// Writes its mark file when dropped: the release of a held reader.
struct Release(PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "");
    }
}

fn uncounted(v: &Value) -> bool {
    v["counted"] == false
}

/// 1. A reader cut once, by a dropped stream with exit 1 or by a failed turn of a dropped stream
///    with exit 0, is run again inside the round and passes: round 1, two attempts, counted.
#[test]
fn a_reader_cut_once_is_run_again_and_passes() {
    for (task, how) in [("cu1a", "conn"), ("cu1b", "conn0")] {
        let o = org(task);
        o.cut(1, how);
        let v = o.design(&note(&[])).unwrap();
        assert_eq!(v["verdict"], "passed", "{how}: {v}");
        assert_eq!(v["round"], 1, "{how}: {v}");
        assert_eq!(v["attempts"], 2, "{how}: {v}");
        assert!(!uncounted(&v), "{how}: {v}");
        let started = o.events("codex_round_started");
        assert_eq!(started.len(), 1, "{how}: {started:?}");
        let ends = o.ends_of(started[0].0);
        assert_eq!(ends.len(), 1, "{how}: {ends:?}");
        assert_eq!(ends[0]["counted"], true, "{how}: {ends:?}");
        let v = o.design(&note(&[])).unwrap();
        assert_eq!(v["round"], 2, "{how}: {v}");
    }
}

/// 2. The Issue's case: the reader's connection is cut in the middle of design round 3, and its
///    retry is cut too. The round counter does not move and the next round is not refused
///    REVIEW_ROUND_DENIED: it runs as round 3. Only after that counted round is one refused.
#[test]
fn a_design_round_cut_twice_uses_no_round() {
    let o = org("cu2");
    for round in 1..=2 {
        let v = o.design(&note(&[])).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], round, "{v}");
    }
    o.cut(2, "conn");
    let v = o.design(&note(&[])).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["round"], 3, "{v}");
    assert_eq!(v["attempts"], 2, "{v}");
    assert!(uncounted(&v), "{v}");
    assert_eq!(v["cut"], true, "{v}");
    let started = o.events("codex_round_started");
    assert_eq!(started.len(), 3, "{started:?}");
    let ends = o.ends_of(started[2].0);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0]["counted"], false, "{ends:?}");
    assert_eq!(ends[0]["cause"], "cut", "{ends:?}");
    let v = o.design(&note(&[])).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 3, "{v}");
    let m = denied(&o.design(&note(&[])));
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
}

/// 3. A reader that ends its own program by a signal after reading, on every run: the diff round
///    is not established and not counted; the next diff round has the same number.
#[test]
fn a_reader_ended_by_a_signal_is_cut() {
    let o = org("cu3");
    o.cut(2, "kill");
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(v["attempts"], 2, "{v}");
    assert!(uncounted(&v), "{v}");
    assert_eq!(v["cut"], true, "{v}");
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 1, "{v}");
}

/// 4. makibad stops while a design round runs: the round has a start and no answer. The next
///    makibad (a second door on the same ledger) does not count it: its round is round 1, and the
///    ledger ends the first start as stopped, once. The first door's late answer, when its reader
///    is let go, writes no second end and says it was not counted.
#[test]
fn a_round_cut_by_makibads_stop_is_not_counted() {
    let o = org("cu4");
    std::fs::write(o.other.with_extension("hold"), "").unwrap();
    let after = door_on(&o.state, &o.other, &o.same);
    std::thread::scope(|s| {
        // The held reader is let go also when an assertion below fails, so that the scope's join
        // does not wait for it.
        let _release = Release(o.other.with_extension("go"));
        let first = s.spawn(|| o.design(&note(&[])));
        let waiting = o.other.with_extension("waiting");
        let until = Instant::now() + WATCHDOG;
        while !waiting.exists() {
            assert!(
                Instant::now() < until,
                "the first reader never took the hold"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let started = o.events("codex_round_started");
        assert_eq!(started.len(), 1, "{started:?}");
        let v = o.design_at(&after, &note(&[])).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], 1, "{v}");
        let ends = o.ends_of(started[0].0);
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0]["counted"], false, "{ends:?}");
        assert_eq!(ends[0]["cause"], "stopped", "{ends:?}");
        std::fs::write(o.other.with_extension("go"), "").unwrap();
        let late = first.join().unwrap().unwrap();
        assert!(uncounted(&late), "{late}");
        let ends = o.ends_of(started[0].0);
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0]["cause"], "stopped", "{ends:?}");
    });
    let v = o.design_at(&after, &note(&[])).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 2, "{v}");
}

/// 5. Cut rounds are free only up to 3 a task and kind: the fourth cut design round is counted.
#[test]
fn cut_rounds_are_free_only_up_to_the_cap() {
    let o = org("cu5");
    o.cut(8, "conn");
    for _ in 0..3 {
        let v = o.design(&note(&[])).unwrap();
        assert_eq!(v["verdict"], "not-established", "{v}");
        assert_eq!(v["round"], 1, "{v}");
        assert!(uncounted(&v), "{v}");
    }
    let v = o.design(&note(&[])).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert!(!uncounted(&v), "{v}");
    let v = o.design(&note(&[])).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 2, "{v}");
}

/// 6. The extra design round makibad runs itself (Issue 1760), cut twice, is not used up: the next
///    call runs it again; after that counted round, none runs.
#[test]
fn a_cut_extra_design_round_leaves_the_extra_round() {
    let o = org("cu6");
    o.findings(0, 1);
    for round in 1..=3 {
        let v = o.design(&note(&[])).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], round, "{v}");
    }
    let fixed = note(&["the Major on the missing case: the test adds that case"]);
    o.findings(0, 0);
    o.cut(2, "conn");
    let v = o.design(&fixed).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    assert!(uncounted(&v), "{v}");
    assert!(v["extra"].is_string(), "{v}");
    let v = o.design(&fixed).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    assert!(v["extra"].is_string(), "{v}");
    let m = denied(&o.design(&fixed));
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
}

/// 7. A reader that fails for another cause is answered as before: not established, in one
///    attempt, and counted.
#[test]
fn a_plain_failure_still_counts() {
    let o = org("cu7");
    std::fs::write(o.other.with_extension("broken"), "").unwrap();
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["attempts"], 1, "{v}");
    assert!(!uncounted(&v), "{v}");
    std::fs::remove_file(o.other.with_extension("broken")).unwrap();
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 2, "{v}");
}
