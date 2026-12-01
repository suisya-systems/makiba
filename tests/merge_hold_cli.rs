//! Issue 871: the person holds and lifts makibad's own merge request from the shell.
//!
//! The door's `merge` verb takes `action` `hold` and `lift` from the secretary or the person
//! (Issue 844, docs/design/auto-merge.md section 4). `makiba merge hold --repo <r> --pr <n>
//! --reason <t>` and `makiba merge lift --repo <r> --pr <n>` send them as the person; an action
//! named with the wrong arguments (no `--repo`, or a pending id) is refused as usage before
//! anything reaches the door.
//!
//! The real `makiba` binary runs as the person against a `Door` served in this process on the
//! test transport (`MAKIBA_TEST_TRANSPORT=tcp`, as `tests/stop_pass.rs` does), so no Unix socket
//! and no `makibad` loop is needed. PR 7 of run `t1` is followed through a `pr_watches` row at
//! head `H`.
//!
//! 1. `merge hold`: exit 0, `held` at `H`, one `merge_held` by the person with its reason, and one
//!    notice to the secretary.
//! 2. `merge lift` after it: exit 0, `lifted`, one `merge_hold_lifted` naming the hold.
//! 3. `merge hold` with no `--repo`, or with a pending id: the command's own usage refusal (exit 2),
//!    and no command reaches the door.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const H: &str = "1111111111111111111111111111111111111111";

/// One `state.db` with run `t1` following PR 7 of `o/<name>` at `H`, the door served on the
/// test transport, and the person's key.
struct Case {
    tmp: tempfile::TempDir,
    repo: String,
    db: PathBuf,
    door_path: PathBuf,
    person: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let tmp = tempfile::tempdir().unwrap();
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
        let repo = format!("o/{name}");
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, 7, ?2, ?3)",
                rusqlite::params![repo, H, run],
            )
            .unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let door_path = serve(tmp.path(), door);
        Case {
            tmp,
            repo,
            db,
            door_path,
            person,
        }
    }

    /// The `makiba` binary as the person, with this case's door.
    fn makiba(&self, args: &[&str]) -> Output {
        let key = self.tmp.path().join("person.key");
        std::fs::write(&key, &self.person).unwrap();
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.db.parent().unwrap())
            .env("MAKIBA_PERSON_KEY", &key)
            .env("MAKIBA_DOOR", &self.door_path)
            .env("MAKIBA_TEST_TRANSPORT", "tcp")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// The payloads and actors of every event of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value, Option<String>)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT id, payload_json, actor FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// The bodies of makibad's notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                   AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// How many `merge` commands the door recorded.
    fn merge_commands(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM commands WHERE verb = 'merge'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The door served on a test endpoint at a path under `dir`: one JSON line in, one out.
fn serve(dir: &Path, door: Arc<Door>) -> PathBuf {
    let path = dir.join("door.sock");
    let listener = makiba::transport::listen(&path).unwrap();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                return;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            let answer = match door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ) {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => json!({"ok": false, "error": {"kind": e.kind.as_str(),
                                 "message": e.message, "hint": e.hint}}),
            };
            let mut s = s;
            let _ = writeln!(s, "{answer}");
        })
    });
    path
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The JSON the command printed on its last line of standard output.
fn answer(o: &Output) -> Value {
    let out = String::from_utf8_lossy(&o.stdout);
    let last = out.lines().last().unwrap_or_default();
    serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {}", text(o)))
}

/// Cases 1 and 2: the person holds PR 7 from the shell, then lifts the hold.
#[test]
fn the_person_holds_and_lifts_from_the_shell() {
    let c = Case::new("hold-lift");
    let o = c.makiba(&[
        "merge",
        "hold",
        "--repo",
        &c.repo,
        "--pr",
        "7",
        "--reason",
        "land another first",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let a = answer(&o);
    assert_eq!(a["status"], "held", "{a}");
    assert_eq!(a["head"], H, "{a}");
    let held = c.events("merge_held");
    assert_eq!(held.len(), 1, "{held:?}");
    let (hold_id, p, actor) = &held[0];
    assert_eq!(a["hold"], json!(hold_id), "{a}");
    assert_eq!(p["repo"], json!(c.repo), "{p}");
    assert_eq!(p["pr"], 7, "{p}");
    assert_eq!(p["head"], H, "{p}");
    assert_eq!(p["reason"], "land another first", "{p}");
    assert_eq!(p["by"], json!(actor), "{p}");
    assert_eq!(actor.as_deref(), Some("person"), "{p}");
    let notices = c.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("The person held"), "{notices:?}");

    let o = c.makiba(&["merge", "lift", "--repo", &c.repo, "--pr", "7"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let a = answer(&o);
    assert_eq!(a["status"], "lifted", "{a}");
    assert_eq!(a["hold"], json!(hold_id), "{a}");
    let lifted = c.events("merge_hold_lifted");
    assert_eq!(lifted.len(), 1, "{lifted:?}");
    assert_eq!(lifted[0].1["hold"], json!(hold_id), "{lifted:?}");
    assert_eq!(lifted[0].2.as_deref(), Some("person"), "{lifted:?}");
    let notices = c.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[1].contains("The person lifted"), "{notices:?}");
}

/// Case 3: hold with no `--repo`, or with a pending id: the command refuses it as usage, and the
/// door records nothing.
#[test]
fn a_hold_with_the_wrong_arguments_is_refused_before_the_door() {
    let c = Case::new("usage");
    for args in [
        &["merge", "hold", "--pr", "7", "--reason", "r"][..],
        &[
            "merge", "hold", "4", "--repo", &c.repo, "--pr", "7", "--reason", "r",
        ][..],
    ] {
        let o = c.makiba(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", text(&o));
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("makiba: usage:"),
            "{args:?}: {}",
            text(&o)
        );
    }
    assert_eq!(c.merge_commands(), 0);
    assert!(c.events("merge_held").is_empty());
}
