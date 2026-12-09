//! Issue 1637: the secretary may set aside its own refused-step entry with a one-line reason. It
//! leaves the person's list, is neither answered nor withdrawn, stays listed with the reason, the
//! person can still answer or withdraw it, and it raises no duty. Silence leaves the entry asked,
//! and an entry that is not the secretary's own cannot be set aside.
//!
//! No daemon: the secretary's refusal is given to the real `makiba hook auto-refused secretary`,
//! the answers go through a `Door` in this process, and `makiba status` reads `state.db` by itself.

use makiba::base::stub::Stub;
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

const STEP: &str = "gh issue comment 5 --body done";
const REASON: &str = "the comment was not needed";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    w: StateWriter,
    door: Door,
    secretary: String,
    person: String,
    pass: AutoRefused,
}

fn hook(cwd: &Path, state: &Path, id: &str, command: &str) {
    let payload = json!({
        "session_id": "c1", "transcript_path": "/t.jsonl", "cwd": cwd,
        "permission_mode": "auto", "hook_event_name": "PermissionDenied",
        "tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id,
        "reason": "[External System Writes]",
    })
    .to_string();
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "auto-refused", "secretary"])
        .current_dir(cwd)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env("MAKIBA_STATE_DIR", state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    assert!(c.wait_with_output().unwrap().status.success());
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(state.join("secretary")).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let key = |role, id: &str| issue_key(&w, role, id, None, None).unwrap();
        let secretary = key(Role::Secretary, "secretary");
        let person = key(Role::Person, "person");
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let pass = AutoRefused::new(&state);
        Org {
            _tmp: tmp,
            root,
            state,
            w,
            door,
            secretary,
            person,
            pass,
        }
    }

    /// One refusal of `command`, taken in.
    fn refused(&mut self, id: &str, command: &str) {
        hook(&self.state.join("secretary"), &self.state, id, command);
        self.pass.pass(&self.w).unwrap();
    }

    /// One refusal of `STEP`, taken in: the entry's id.
    fn stopped() -> (Org, i64) {
        let mut org = Org::new();
        org.refused("toolu_1", STEP);
        let id = org.status_of_entries()[0].0;
        (org, id)
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Result<Value, ErrorKind> {
        self.door
            .handle(Some(key), verb, args, None, true)
            .map_err(|e| e.kind)
    }

    fn aside(&self, key: &str, id: i64, reason: &str) -> Result<Value, ErrorKind> {
        self.ask(
            key,
            "pending",
            json!({"action": "set_aside", "id": id, "reason": reason}),
        )
    }

    /// The pending entries, oldest first: id and status.
    fn status_of_entries(&self) -> Vec<(i64, String)> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT id, status FROM pending ORDER BY id")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn told(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT body FROM messages WHERE recipient = 'secretary' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn cli(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(args)
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn status(&self) -> Value {
        serde_json::from_str(&self.cli(&["status", "--json"])).unwrap()
    }
}

#[test]
fn a_set_aside_entry_leaves_the_list_and_stays_listed_with_its_reason() {
    let (org, id) = Org::stopped();
    // Asked: on the person's list, as today.
    let before = org.status();
    assert_eq!(before["pending"].as_array().unwrap().len(), 1, "{before}");

    let done = org.aside(&org.secretary, id, REASON).unwrap();
    assert_eq!(done["status"], "set_aside", "{done}");
    // Neither answered nor withdrawn.
    assert_eq!(org.status_of_entries(), [(id, "set_aside".to_string())]);
    let (answered, answer): (Option<String>, Option<String>) = org
        .w
        .conn()
        .query_row(
            "SELECT answered_by, answer FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((answered, answer), (None, None));

    // Off the needs-answer list, and no duty or alarm for the secretary.
    let after = org.status();
    assert_eq!(after["pending"], json!([]), "{after}");
    assert!(after["duties"].is_null(), "{after}");
    // Listed with the reason: for the person in their status text, for the secretary in its list.
    let text = org.cli(&["status"]);
    assert!(text.contains("set aside by the secretary"), "{text}");
    assert!(text.contains(&format!("reason: {REASON}")), "{text}");
    let list = org
        .ask(&org.secretary, "pending", json!({"action": "list"}))
        .unwrap();
    assert_eq!(list["entries"], json!([]), "{list}");
    assert_eq!(list["set_aside"][0]["id"], id, "{list}");
    assert_eq!(list["set_aside"][0]["reason"], REASON, "{list}");
}

#[test]
fn silence_leaves_the_entry_asked() {
    let (org, id) = Org::stopped();
    assert_eq!(org.status_of_entries(), [(id, "escalated".to_string())]);
    assert_eq!(org.status()["pending"].as_array().unwrap().len(), 1);
    assert!(!org.cli(&["status"]).contains("set aside by the secretary"));
}

#[test]
fn only_the_secretary_sets_aside_its_own_entry_with_one_line_reason() {
    let (org, id) = Org::stopped();
    assert_eq!(
        org.aside(&org.person, id, REASON),
        Err(ErrorKind::Denied),
        "the person has the answer and the withdrawal, not this"
    );
    for bad in ["", "   ", "two\nlines", &"x".repeat(201)] {
        assert_eq!(org.aside(&org.secretary, id, bad), Err(ErrorKind::Usage));
    }
    assert_eq!(
        org.ask(
            &org.secretary,
            "pending",
            json!({"action": "set_aside", "id": id})
        ),
        Err(ErrorKind::Usage)
    );
    assert_eq!(
        org.aside(&org.secretary, id + 99, REASON),
        Err(ErrorKind::NotFound)
    );
    assert_eq!(org.status_of_entries(), [(id, "escalated".to_string())]);

    // An entry that is not of a step auto mode refused for the secretary is refused: a worker's
    // (it has a run and no subject), and any other.
    for context in [
        json!({"by": "makibad", "stop_line": "auto_mode"}),
        json!({"by": "makibad", "stop_line": "budget", "subject": "secretary"}),
        json!({}),
    ] {
        org.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (NULL, 'question', 'q', ?1, 'escalated')",
                [context.to_string()],
            )
            .unwrap();
        let other = org.w.conn().last_insert_rowid();
        assert_eq!(
            org.aside(&org.secretary, other, REASON),
            Err(ErrorKind::Denied),
            "{context}"
        );
    }
    // Once set aside, again is a conflict; an answered entry is one too.
    org.aside(&org.secretary, id, REASON).unwrap();
    assert_eq!(
        org.aside(&org.secretary, id, REASON),
        Err(ErrorKind::Conflict)
    );
}

#[test]
fn the_person_can_still_answer_or_withdraw_a_set_aside_entry() {
    // Answered: yes goes to the secretary as for any entry of its own.
    let (org, id) = Org::stopped();
    org.aside(&org.secretary, id, REASON).unwrap();
    let before = org.told().len();
    org.ask(&org.person, "answer", json!({"id": id, "answer": "yes"}))
        .unwrap();
    assert_eq!(org.status_of_entries(), [(id, "answered".to_string())]);
    let told = org.told();
    assert_eq!(told.len(), before + 1, "{told:?}");
    assert!(
        told[before].starts_with(&format!(
            "Answer to pending entry {id} (quoted below): yes\n"
        )),
        "{told:?}"
    );

    // Withdrawn.
    let (org, id) = Org::stopped();
    org.aside(&org.secretary, id, REASON).unwrap();
    org.ask(
        &org.person,
        "pending",
        json!({"action": "withdraw", "id": id}),
    )
    .unwrap();
    assert_eq!(org.status_of_entries(), [(id, "withdrawn".to_string())]);

    // Neither the secretary nor anyone but the person answers or withdraws it.
    let (org, id) = Org::stopped();
    org.aside(&org.secretary, id, REASON).unwrap();
    assert_eq!(
        org.ask(&org.secretary, "answer", json!({"id": id, "answer": "no"})),
        Err(ErrorKind::Denied)
    );
    assert_eq!(
        org.ask(
            &org.secretary,
            "pending",
            json!({"action": "withdraw", "id": id})
        ),
        Err(ErrorKind::Denied)
    );
    assert_eq!(org.status_of_entries(), [(id, "set_aside".to_string())]);
}

#[test]
fn the_same_step_refused_again_asks_nothing_while_it_stands_set_aside() {
    let (mut org, id) = Org::stopped();
    org.aside(&org.secretary, id, REASON).unwrap();
    let told = org.told().len();
    org.refused("toolu_2", STEP);
    assert_eq!(org.status_of_entries(), [(id, "set_aside".to_string())]);
    assert_eq!(org.told().len(), told);
    assert_eq!(org.status()["pending"], json!([]));
    // Another step is another question.
    org.refused("toolu_3", "gh issue close 5");
    assert_eq!(org.status_of_entries().len(), 2);
}
