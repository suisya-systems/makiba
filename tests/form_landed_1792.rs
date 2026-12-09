//! Issue 1792: makibad writes the landing record of an approved skill candidate.
//!
//! - The dispatch of a candidate's task records its `pattern` and `form` (`delegate_sent`); one
//!   without the other, or an unknown form, is refused.
//! - When the task's pull request merges (`pr_merged`), makibad saves the raw note `form-landed`
//!   with the four headings, once, from the two records alone; a run without a pattern, or one
//!   not merged, has none, and a note the secretary saved by hand is not saved again.
//! - The secretary's skill and the rules no longer tell an agent to save it.

mod common;

use common::makibad;
use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};
use makiba::daemon::form_landed;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SECRETARY_KEY: &str = "5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5";

/// The tests of this file share the process's environment.
static ENV: Mutex<()> = Mutex::new(());

fn sha256(text: &str) -> String {
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout).unwrap()[..64].to_string()
}

fn event(w: &StateWriter, task: &str, kind: &str, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
}

/// A run, its dispatch (with the pattern and the form when `candidate`), and its merged pull
/// request `pr` when `merged`.
fn run(w: &StateWriter, task: &str, candidate: bool, merged: Option<i64>) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    let mut sent = json!({"task_id": task, "spawn_id": "s", "kind": "code"});
    if candidate {
        sent["pattern"] = json!("keep-the-arm");
        sent["form"] = json!("role-item");
    }
    event(w, task, "delegate_sent", sent);
    if let Some(pr) = merged {
        event(
            w,
            task,
            "pr_merged",
            json!({"repo": "o/p", "pr": pr, "merged_at": "2026-12-03T10:11:12Z",
                   "merge_commit": "m", "task_id": task}),
        );
    }
}

fn landing_notes(knowledge: &Path) -> Vec<(String, String)> {
    let Ok(dir) = std::fs::read_dir(knowledge.join("raw")) else {
        return Vec::new();
    };
    let mut found: Vec<(String, String)> = dir
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("-form-landed"))
        .map(|n| {
            let text = std::fs::read_to_string(knowledge.join("raw").join(&n)).unwrap();
            (n, text)
        })
        .collect();
    found.sort();
    found
}

#[test]
fn the_pass_saves_the_landing_record_once_from_the_records() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let knowledge = makibad::use_knowledge(&tmp.path().join("knowledge"));
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    run(&w, "merged", true, Some(77));
    run(&w, "open", true, None);
    run(&w, "plain", false, Some(78));

    form_landed::pass(&w).unwrap();
    let notes = landing_notes(knowledge.path());
    assert_eq!(notes.len(), 1, "{notes:?}");
    let (name, text) = &notes[0];
    assert!(name.ends_with("-form-landed.md"), "{name}");
    assert_eq!(text.lines().next(), Some("Task: merged"), "{text}");
    for line in [
        "## Facts",
        "pattern: keep-the-arm",
        "form: role-item",
        "pull request: o/p#77",
        "merged: 2026-12-03",
        "## Judgment",
        "## Grounds",
        "## Where it applies",
    ] {
        assert!(text.lines().any(|l| l == line), "no {line:?} in {text}");
    }

    // Again, and with the record already saved: nothing more.
    form_landed::pass(&w).unwrap();
    assert_eq!(landing_notes(knowledge.path()).len(), 1);

    // The open run's pull request merges: its record, and the first one stays.
    event(
        &w,
        "open",
        "pr_merged",
        json!({"repo": "o/p", "pr": 79, "merged_at": "2026-12-04T00:00:00Z", "task_id": "open"}),
    );
    form_landed::pass(&w).unwrap();
    form_landed::pass(&w).unwrap();
    let notes = landing_notes(knowledge.path());
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes.iter().any(|n| n.1.contains("pull request: o/p#79")),
        "{notes:?}"
    );
}

#[test]
fn a_record_the_secretary_saved_by_hand_is_not_saved_again() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let knowledge = makibad::use_knowledge(&tmp.path().join("knowledge"));
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    run(&w, "by-hand", true, Some(80));
    event(
        &w,
        "by-hand",
        "raw_note_saved",
        json!({"task_id": "by-hand", "file": "raw/2026-12-03-form-landed.md"}),
    );
    form_landed::pass(&w).unwrap();
    assert!(landing_notes(knowledge.path()).is_empty());
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn call(addr: &str, token: &str, tool: &str, args: Value) -> (bool, Value) {
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": tool, "arguments": args}})
    .to_string();
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let r: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"));
    let result = &r["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result: {r}"));
    (
        result["isError"] == json!(true),
        serde_json::from_str(text).unwrap(),
    )
}

fn door_port(log: &Path, child: &mut Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .lines()
            .find_map(|l| l.strip_prefix(SAID))
            .and_then(|p| p.trim().parse().ok())
        {
            return port;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) without naming its port: {text}");
        }
        assert!(Instant::now() < until, "watchdog: no port: {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_dispatch_records_the_pattern_and_makibad_saves_the_record_at_the_landing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let knowledge = root.join("knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    let db = root.join("state/state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    // A task dispatched earlier whose pull request merged before makibad starts.
    run(&w, "landed", true, Some(91));
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, run_id, key_sha256) VALUES ('secretary', 'secretary', NULL, ?1)",
            [sha256(SECRETARY_KEY)],
        )
        .unwrap();
    drop(w);

    let log = root.join("makibad.stderr");
    let mut daemon = Daemon(
        makibad::daemon(root)
            .env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_KNOWLEDGE_DIR", &knowledge)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env_remove("MAKIBA_PERSON_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let port = door_port(&log, &mut daemon.0);
    let addr = format!("127.0.0.1:{port}");
    let dispatch = |task: &str, extra: Value| {
        let mut args = json!({"kind": "document", "task_id": task, "title": "t", "brief": "b"});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        call(&addr, SECRETARY_KEY, "dispatch", args)
    };

    let (is_error, answer) = dispatch("cand", json!({"pattern": "keep-the-arm", "form": "rule"}));
    assert!(!is_error, "{answer}");
    let sent = |task: &str| -> Value {
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let text: String = c
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'delegate_sent'
                   AND json_extract(payload_json, '$.task_id') = ?1",
                [task],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    };
    assert_eq!(sent("cand")["pattern"], json!("keep-the-arm"));
    assert_eq!(sent("cand")["form"], json!("rule"));

    // A dispatch without them records neither.
    let (is_error, answer) = dispatch("plain", json!({}));
    assert!(!is_error, "{answer}");
    assert!(sent("plain").get("pattern").is_none() && sent("plain").get("form").is_none());

    // One without the other, an unknown form and a pattern that is not kebab-case: usage errors.
    for (task, extra) in [
        ("only-pattern", json!({"pattern": "a-b"})),
        ("only-form", json!({"form": "rule"})),
        ("odd-form", json!({"pattern": "a-b", "form": "habit"})),
        ("odd-pattern", json!({"pattern": "A B", "form": "rule"})),
    ] {
        let (is_error, refused) = dispatch(task, extra);
        assert!(is_error, "{task}: {refused}");
        assert_eq!(refused["kind"], json!("usage"), "{task}: {refused}");
    }

    // The landing of the earlier task: its record appears without any call.
    let until = Instant::now() + Duration::from_secs(60);
    let notes = loop {
        let notes = landing_notes(&knowledge);
        if !notes.is_empty() {
            break notes;
        }
        assert!(Instant::now() < until, "watchdog: no landing record");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].1.contains("pull request: o/p#91"), "{notes:?}");
    assert!(notes[0].1.contains("Task: landed"), "{notes:?}");
}

#[test]
fn the_secretary_is_not_told_to_save_the_landing_record() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the tests of this file that read the environment hold ENV.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    for role in [Role::Secretary, Role::Worker, Role::Curator] {
        write_rules(role).unwrap();
    }
    place_skills().unwrap();
    let words = |p: &Path| {
        std::fs::read_to_string(p)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut texts = vec![];
    for role in [Role::Secretary, Role::Worker, Role::Curator] {
        texts.push(words(&rules_path(role)));
    }
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
    let mut files = vec![];
    walk(&plugin_dir().join("skills"), &mut files);
    for f in &files {
        texts.push(words(f));
    }
    for text in &texts {
        assert!(
            !text.contains("`idem` `form-landed") && !text.contains("save a landing record"),
            "a rule or skill still tells an agent to save the landing record: {text}"
        );
    }
    let curate = words(&plugin_dir().join("skills/curate/SKILL.md"));
    assert!(
        curate.contains("`pattern` and `form`"),
        "the curate skill does not say to dispatch with the pattern and the form"
    );
    // The curator still reads the record.
    assert!(words(&rules_path(Role::Curator)).contains("A landing record"));
}
