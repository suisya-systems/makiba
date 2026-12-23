//! Issue 2585: a role hook that cannot run refuses the tool call, and the program the hooks run
//! comes back by itself.
//!
//! - The settings: every `PreToolUse` hook of every role says `"onFailure": "block"`, also after the
//!   later edits of a settings file; no other hook does, and the fallback review reader, whose
//!   boundary does not hold the hooks' program, is given none.
//! - `makibad`'s pass over `<share>/makiba` (`daemon::hooks_program`), called here with looks at
//!   chosen times on a ledger of its own, and once in a real `makibad`.
//! - What an agent's rules and the person's screen say of it.
//!
//! That Claude Code refuses the call by that option is not shown here: no test runs `claude`.

mod common;

use common::makibad;
use makiba::agents::{self, Role as AgentRole, TaskSettings};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::exe;
use makiba::daemon::hooks_program::{HooksProgram, RULE};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen;
use makiba::spec::Role;
use makiba::words::Words;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const ROLES: [AgentRole; 3] = [AgentRole::Worker, AgentRole::Curator, AgentRole::Secretary];
/// The wait of the pass before an entry point that cannot run is an anomaly, as `makibad` has it.
const WAIT: Duration = Duration::from_secs(10);

fn git(dir: &Path, args: &[&str]) {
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
}

/// The root of this process's folders, with a repository `repos/p`. Every test calls it first, so
/// that the variables are set once, before any thread of a test reads them.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        std::fs::create_dir_all(root.join("home")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
        }
        root
    })
}

// ---- the settings ---------------------------------------------------------------------------

/// Every hook of the settings, with its event's name.
fn hooks(settings: &Value) -> Vec<(String, Value)> {
    let mut out = vec![];
    for (event, groups) in settings["hooks"].as_object().unwrap() {
        for group in groups.as_array().unwrap() {
            for hook in group["hooks"].as_array().unwrap() {
                out.push((event.clone(), hook.clone()));
            }
        }
    }
    out
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn every_hook_that_goes_before_a_tool_call_refuses_when_it_cannot_run() {
    root();
    for role in ROLES {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let task = TaskSettings {
            role: Some(role),
            write_dirs: vec![dir.path().to_path_buf()],
            deny_dirs: vec![],
            deny_files: vec![],
            deny_write_dirs: vec![],
            deny_write_files: vec![],
            allowed_hosts: None,
        };
        agents::by_name("claude_code")
            .unwrap()
            .write_task_settings(&file, &task)
            .unwrap();
        // The two later edits that write a hook's command anew.
        agents::set_memory_dir(&file, &dir.path().join("memory")).unwrap();
        agents::set_private_strings_dir(&file, &dir.path().join("private")).unwrap();
        let all = hooks(&read_json(&file));
        assert!(all.iter().any(|(e, _)| e == "PreToolUse"), "{role:?}");
        for (event, hook) in all {
            let want = if event == "PreToolUse" {
                json!("block")
            } else {
                Value::Null
            };
            assert_eq!(hook["onFailure"], want, "{role:?}, {event}: {hook}");
        }
    }
}

/// The reader's boundary holds its reads; its hooks cannot start there, and must not stop them.
#[test]
fn the_fallback_reader_is_not_stopped_by_hooks_that_cannot_start() {
    let root = root();
    let task = "hf1";
    let state = root.join("state-hf1");
    std::fs::create_dir_all(&state).unwrap();
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        "makiba/hf1",
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let key = live_worker(&w, task, "fake", &worktree);
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);

    let same = state.join("bin/same/claude");
    let boundary = state.join("bin/boundary/bwrap");
    for p in [&same, &boundary] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    }
    let lines = [
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1",
            "name": "Read", "input": {"file_path": "MAKIBA_REVIEW.diff"}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "u1",
            "is_error": false, "content": "x"}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false,
            "result": "FINDINGS: blocker=0 major=0 minor=0"}),
    ];
    let out: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(same.with_extension("out"), out).unwrap();
    common::exe::write(
        &same,
        "#!/bin/sh\nprev=; for a in \"$@\"; do [ \"$prev\" = --settings ] && cp \"$a\" \"$0.settings\"; prev=$a; done\ncat > /dev/null; cat \"$0.out\"\n",
    );
    common::exe::write(
        &boundary,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into())
        .with_review_programs(state.join("bin/nowhere/codex"), same.clone())
        .with_review_boundary(boundary);
    let v = door
        .handle(Some(&key), "review", json!({"kind": "diff"}), None, true)
        .unwrap();
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let settings = read_json(&same.with_extension("settings"));
    let all = hooks(&settings);
    assert!(all.iter().any(|(e, _)| e == "PreToolUse"), "{settings}");
    for (event, hook) in all {
        assert_eq!(hook.get("onFailure"), None, "{event}: {hook}");
    }
}

// ---- the pass -------------------------------------------------------------------------------

/// An `in_use` run of `task` launched as `agent`, with a live key; the key.
fn live_worker(w: &StateWriter, task: &str, agent: &str, worktree: &Path) -> String {
    let branch = format!("makiba/{task}");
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
             VALUES (?1, ?2, 'code', ?3, 'the brief', ?4, 'verified')",
            rusqlite::params![run, spawn, agent, worktree.to_string_lossy()],
        )
        .unwrap();
    issue_key(
        w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap()
}

/// The kinds of the events of the rule, oldest first, after a check of each payload.
fn kinds(c: &Connection, entry: &Path) -> Vec<String> {
    let mut q = c
        .prepare(
            "SELECT kind, payload_json FROM events
             WHERE kind IN ('anomaly_raised', 'anomaly_cleared') ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .filter_map(|(kind, payload): (String, String)| {
            let p: Value = serde_json::from_str(&payload).unwrap();
            if p["rule"] != RULE {
                return None;
            }
            let want = json!({"task_id": null, "rule": RULE, "path": entry.to_string_lossy()});
            assert_eq!(p, want, "{kind}");
            Some(kind)
        })
        .collect()
}

/// The notices to the secretary that name the rule, each with a delivery of its own.
fn notices(c: &Connection) -> Vec<String> {
    let mut q = c
        .prepare(
            "SELECT m.body FROM messages m JOIN event_deliveries d ON d.source_event_id = m.event_id
             WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
               AND d.recipient = 'secretary' ORDER BY m.id",
        )
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .filter(|b| b.contains(RULE))
        .collect()
}

/// A share folder, the file `makibad` was started from, and a ledger with one live worker.
struct Scene {
    _tmp: tempfile::TempDir,
    entry: PathBuf,
    own: PathBuf,
    db: PathBuf,
    w: StateWriter,
    pass: HooksProgram,
    t0: Instant,
}

impl Scene {
    fn new(agent: &str) -> Scene {
        root();
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap();
        let (entry, own) = (dir.join("share/makiba"), dir.join("bin/makiba"));
        for p in [&entry, &own] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        }
        common::exe::write(&own, "#!/bin/sh\nexit 0\n");
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        live_worker(&w, "t1", agent, &dir.join("workplace"));
        Scene {
            pass: HooksProgram::new(entry.clone(), Some(own.clone()), WAIT),
            _tmp: tmp,
            entry,
            own,
            db,
            w,
            t0: Instant::now(),
        }
    }

    /// One look, `s` seconds after the scene began.
    fn look(&mut self, s: u64) {
        self.pass
            .look(&self.w, self.t0 + Duration::from_secs(s))
            .unwrap();
    }

    fn kinds(&self) -> Vec<String> {
        kinds(self.w.conn(), &self.entry)
    }

    fn notices(&self) -> Vec<String> {
        notices(self.w.conn())
    }

    #[track_caller]
    fn assert_written(&self, want: &[&str], count: usize) {
        assert_eq!(self.kinds(), want);
        let n = self.notices();
        assert_eq!(n.len(), count, "{n:?}");
    }
}

fn mode(path: &Path, mode: u32) {
    // not an executable: only looked at by the pass, never run
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

const RAISED: &str = "anomaly_raised";
const CLEARED: &str = "anomaly_cleared";

#[test]
fn a_missing_entry_point_is_put_back_at_once_and_said_once() {
    let mut s = Scene::new("claude_code");
    s.look(0);
    assert_eq!(std::fs::read_link(&s.entry).unwrap(), s.own);
    s.assert_written(&[RAISED, CLEARED], 1);
    assert!(
        s.notices()[0].contains(&s.entry.display().to_string()),
        "{:?}",
        s.notices()
    );
    s.look(1);
    s.look(60);
    s.assert_written(&[RAISED, CLEARED], 1);
}

#[test]
fn a_link_to_a_file_that_is_gone_is_pointed_at_makibads_own_program() {
    let mut s = Scene::new("claude_code");
    symlink(s.own.with_file_name("gone"), &s.entry).unwrap();
    s.look(0);
    assert_eq!(std::fs::read_link(&s.entry).unwrap(), s.own);
    s.assert_written(&[RAISED, CLEARED], 1);
}

#[test]
fn an_entry_point_that_can_run_leaves_no_trace() {
    let mut s = Scene::new("claude_code");
    symlink(&s.own, &s.entry).unwrap();
    for at in [0, 1, 30] {
        s.look(at);
    }
    s.assert_written(&[], 0);
}

#[test]
fn with_no_live_agent_that_has_hooks_nothing_is_done() {
    let mut fake = Scene::new("fake");
    fake.look(0);
    fake.look(30);
    fake.assert_written(&[], 0);
    assert!(std::fs::symlink_metadata(&fake.entry).is_err());

    let mut ended = Scene::new("claude_code");
    ended
        .w
        .conn()
        .execute(
            "UPDATE agents SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [],
        )
        .unwrap();
    ended.look(0);
    ended.look(30);
    ended.assert_written(&[], 0);
    assert!(std::fs::symlink_metadata(&ended.entry).is_err());
}

#[test]
fn a_file_of_the_persons_is_kept_and_said_until_it_can_run() {
    let mut s = Scene::new("claude_code");
    std::fs::write(&s.entry, "the person's own\n").unwrap();
    mode(&s.entry, 0o644);
    s.look(0);
    s.look(9);
    s.assert_written(&[], 0);
    s.look(10);
    s.look(11);
    s.look(40);
    s.assert_written(&[RAISED], 1);
    assert_eq!(
        std::fs::read_to_string(&s.entry).unwrap(),
        "the person's own\n"
    );

    mode(&s.entry, 0o755);
    s.look(41);
    s.look(42);
    s.assert_written(&[RAISED, CLEARED], 2);
    assert_eq!(
        std::fs::read_to_string(&s.entry).unwrap(),
        "the person's own\n"
    );
}

#[test]
fn a_break_in_the_time_it_cannot_run_starts_the_wait_again() {
    let mut s = Scene::new("claude_code");
    std::fs::write(&s.entry, "x").unwrap();
    mode(&s.entry, 0o644);
    s.look(0);
    s.look(8);
    mode(&s.entry, 0o755);
    s.look(9);
    mode(&s.entry, 0o644);
    s.look(10);
    s.look(19);
    s.assert_written(&[], 0);
    s.look(20);
    s.assert_written(&[RAISED], 1);
}

/// The mode bits have an execute bit, of another class than this user's.
#[test]
fn a_file_only_others_may_execute_cannot_run() {
    let mut s = Scene::new("claude_code");
    std::fs::write(&s.entry, "x").unwrap();
    mode(&s.entry, 0o641);
    s.look(0);
    s.look(10);
    s.look(30);
    s.assert_written(&[RAISED], 1);
    mode(&s.entry, 0o741);
    s.look(31);
    s.assert_written(&[RAISED, CLEARED], 2);
}

/// `link_entry_point` answers `Ok` for such a link: it leads where it should.
#[test]
fn a_link_to_an_own_program_that_cannot_run_is_not_said_to_be_put_back() {
    let mut s = Scene::new("claude_code");
    symlink(&s.own, &s.entry).unwrap();
    mode(&s.own, 0o644);
    s.look(0);
    s.look(5);
    s.assert_written(&[], 0);
    s.look(10);
    s.look(11);
    s.assert_written(&[RAISED], 1);
    assert!(
        s.notices()[0].contains(&s.own.display().to_string()),
        "{:?}",
        s.notices()
    );
    mode(&s.own, 0o755);
    s.look(12);
    s.assert_written(&[RAISED, CLEARED], 2);
}

/// The program is gone as well, then installed again: the link comes back, with no second raise.
#[test]
fn an_entry_point_raised_first_and_put_back_later_is_raised_once() {
    let mut s = Scene::new("claude_code");
    std::fs::remove_file(&s.own).unwrap();
    s.look(0);
    s.look(10);
    s.assert_written(&[RAISED], 1);
    common::exe::write(&s.own, "#!/bin/sh\nexit 0\n");
    s.look(11);
    assert_eq!(std::fs::read_link(&s.entry).unwrap(), s.own);
    s.assert_written(&[RAISED, CLEARED], 2);
}

#[test]
fn a_repair_the_ledger_refused_is_written_on_a_later_look() {
    let mut s = Scene::new("claude_code");
    s.w.conn().busy_timeout(Duration::ZERO).unwrap();
    let other = Connection::open(&s.db).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    for at in [0, 1] {
        let refused = s.pass.look(&s.w, s.t0 + Duration::from_secs(at));
        assert!(refused.is_err(), "the ledger was locked");
        // The program is back all the same.
        assert_eq!(std::fs::read_link(&s.entry).unwrap(), s.own);
    }
    s.assert_written(&[], 0);
    other.execute_batch("ROLLBACK").unwrap();
    s.look(2);
    s.look(3);
    s.assert_written(&[RAISED, CLEARED], 1);
}

#[test]
fn one_left_open_is_cleared_at_the_next_start_and_no_other_rule_is() {
    let mut s = Scene::new("claude_code");
    std::fs::remove_file(&s.own).unwrap();
    s.look(0);
    s.look(10);
    exe::clear_at_start(&s.w, exe::RULE).unwrap();
    assert_eq!(s.kinds(), [RAISED]);
    exe::clear_at_start(&s.w, RULE).unwrap();
    assert_eq!(s.kinds(), [RAISED, CLEARED]);
}

// ---- a real makibad -------------------------------------------------------------------------

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait<T>(what: &str, log: &Path, mut f: impl FnMut() -> Option<T>) -> T {
    // Only a hang's bound: the wait itself is on what makibad records.
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let log = std::fs::read_to_string(log).unwrap_or_default();
    panic!("timed out waiting for {what}; makibad's log:\n{log}");
}

#[test]
fn a_running_makibad_puts_a_removed_entry_point_back() {
    root();
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap();
    for d in [
        "home",
        "state",
        "config",
        "data",
        "run",
        "xdg-state",
        "share",
    ] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    // not an executable: the run folder, kept to its owner
    std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let db = dir.join("state/state.db");
    let w = StateWriter::open(&db).unwrap();
    let entry = dir.join("share/makiba");
    symlink(MAKIBA, &entry).unwrap();
    // On macOS makibad watches the agents' shell under the same rule (Issue 2724). It is right from
    // the start, so that what is written of the rule is the hooks' entry point's alone.
    symlink(MAKIBA, dir.join("share").join(agents::agent_shell::NAME)).unwrap();

    let log = dir.join("makibad.err");
    let mut c = makibad::daemon(&dir);
    c.with(|c| {
        c.env("HOME", dir.join("home"))
            .env("MAKIBA_STATE_DIR", dir.join("state"))
            .env("MAKIBA_SHARE_DIR", dir.join("share"))
            .env("XDG_STATE_HOME", dir.join("xdg-state"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_DATA_HOME", dir.join("data"))
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            .env("MAKIBA_PERSON_KEY", dir.join("config/person.key"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env("MAKIBA_DOOR", "none")
            .env_remove("MAKIBA_WORKERS_DIR")
            .env_remove("MAKIBA_DOCS_DIR")
            .env_remove("MAKIBA_REPOS_DIR");
    });
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let d = Daemon(child);
    let read = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let pid = i64::from(d.0.id());
    wait("makibad to run", &log, || {
        read.query_row(
            "SELECT 1 FROM dispatcher WHERE id = 1 AND pid = ?1 AND subscribed = 1",
            [pid],
            |_| Ok(()),
        )
        .ok()
    });
    assert_eq!(kinds(&read, &entry), Vec::<String>::new());

    std::fs::remove_file(&entry).unwrap();
    live_worker(&w, "t1", "claude_code", &dir.join("workplace"));
    wait("the repair in the ledger", &log, || {
        (kinds(&read, &entry) == [RAISED, CLEARED]).then_some(())
    });
    assert_eq!(notices(&read).len(), 1);
    assert_eq!(
        std::fs::canonicalize(&entry).unwrap(),
        std::fs::canonicalize(MAKIBA).unwrap()
    );
}

// ---- what is said ---------------------------------------------------------------------------

/// The rules file as the role's agent reads it, white space made one.
fn rules(role: AgentRole) -> String {
    agents::write_rules(role).unwrap();
    let text = std::fs::read_to_string(agents::rules_path(role)).unwrap();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn each_roles_rules_say_what_such_a_refusal_means_and_what_to_do() {
    root();
    for role in ROLES {
        let text = rules(role);
        for part in [
            "failed; blocking because onFailure is \"block\"",
            "`timed out`",
            "once more after a minute",
            "do not do the step with another tool",
        ] {
            assert!(text.contains(part), "{role:?} lacks {part:?}");
        }
    }
    for role in [AgentRole::Worker, AgentRole::Curator] {
        let text = rules(role);
        for part in ["the refusal's own words", "makibad puts it back"] {
            assert!(text.contains(part), "{role:?} lacks {part:?}");
        }
    }
    // A missing program, which makibad tells of, and a hook that itself failed, which it does not.
    let text = rules(AgentRole::Secretary);
    let with = text
        .find(&format!("With a notice of makibad's, `{RULE}`"))
        .expect("what to do with a notice");
    let without = text
        .find("With no such notice")
        .expect("what to do with none");
    assert!(with < without);
    assert!(text[with..without].contains("tell the person what the notice says"));
    let end = &text[without..];
    let end = &end[..end.find(" ## ").unwrap_or(end.len())];
    for part in [
        "the hook itself crashed or timed out",
        "the refusal's own words",
        "makibad has no notice of it",
        "a failure that touched a safety line",
    ] {
        assert!(end.contains(part), "the secretary's rules lack {part:?}");
    }
}

#[test]
fn the_screen_says_it_in_words_in_both_languages() {
    root();
    let now_ms = 1_795_514_400_000; // 2026-11-24T10:00:00Z
    let status = json!({
        "makibad": {"running": true, "heartbeat_at": "2026-11-24T09:59:57.000Z"},
        "projects": [], "runs": [], "terminals": [], "pending": [], "pull_requests": [],
        "ranges": [], "next_work": null,
        "anomalies": [{"task_id": null, "rule": RULE, "since": "2026-11-24T09:50:00.000Z",
                       "notice": null}],
    });
    for (lang, want) in [
        (
            "en",
            "The program that checks the agents' commands does not work",
        ),
        (
            "ja",
            "\u{30a8}\u{30fc}\u{30b8}\u{30a7}\u{30f3}\u{30c8}\u{306e}\u{30b3}\u{30de}\u{30f3}\u{30c9}\u{3092}\u{78ba}\u{8a8d}\u{3059}\u{308b}\u{30d7}\u{30ed}\u{30b0}\u{30e9}\u{30e0}\u{304c}\u{52d5}\u{304b}\u{306a}\u{3044}",
        ),
    ] {
        let m = screen::model(&status, now_ms, &Words::new(lang));
        let rows = m["band"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{lang}: {rows:?}");
        assert_eq!(rows[0]["words"], want, "{lang}");
    }
}
