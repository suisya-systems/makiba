//! Issue 1586: a step of the secretary that Claude Code's auto mode refused is on the person's
//! list by itself, and nothing goes round the refusal.
//!
//! No daemon: the refusal is given to the real `makiba hook auto-refused secretary` as Claude Code
//! gives a `PermissionDenied` hook its payload, the answers go through a `Door` in this process,
//! and the pass and the launch's preparation are called by the test. `makiba status` reads
//! `state.db` by itself. No assertion waits on time.

use makiba::agents::{self, TaskSettings};
use makiba::base::BaseDenies;
use makiba::base::stub::Stub;
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::add_launch;
use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, LazyLock};

const STEP: &str = "gh issue comment 5 --body done";
const REASON: &str = "[External System Writes]";
/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;

/// The folders a preparation may write or read, this test's own, set once for every test.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (var, d) in [
        ("MAKIBA_REPOS_DIR", "repos"),
        ("MAKIBA_WORKERS_DIR", "workers"),
        ("MAKIBA_DOCS_DIR", "docs"),
        ("MAKIBA_SHARE_DIR", "share"),
        ("CLAUDE_CONFIG_DIR", "claude"),
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
        // SAFETY: every test of this file waits for this before it does anything else.
        unsafe { std::env::set_var(var, root.join(d)) };
    }
    tmp
});

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    w: StateWriter,
    door: Door,
    secretary: String,
    person: String,
    operator: String,
    pass: AutoRefused,
}

/// `makiba hook auto-refused secretary` on `stdin`, in `cwd`, with `state` as its state folder.
fn hook(cwd: &Path, state: Option<&Path>, stdin: &[u8]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
    c.args(["hook", "auto-refused", "secretary"])
        .current_dir(cwd)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("MAKIBA_STATE_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(state) = state {
        c.env("MAKIBA_STATE_DIR", state);
    }
    let mut c = c.spawn().unwrap();
    c.stdin.take().unwrap().write_all(stdin).unwrap();
    c.wait_with_output().unwrap()
}

/// The refusal of `command`, as Claude Code gives it to a `PermissionDenied` hook.
fn payload(cwd: &Path, id: &str, command: &str) -> Vec<u8> {
    json!({
        "session_id": "c1", "transcript_path": "/t.jsonl", "cwd": cwd,
        "permission_mode": "auto", "hook_event_name": "PermissionDenied",
        "tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id,
        "reason": REASON,
    })
    .to_string()
    .into_bytes()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

impl Org {
    fn new() -> Org {
        LazyLock::force(&PLACES);
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(state.join("secretary")).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let key = |role, id: &str| issue_key(&w, role, id, None, None).unwrap();
        let secretary = key(Role::Secretary, "secretary");
        let person = key(Role::Person, "person");
        let operator = key(Role::Person, "operator");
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
            operator,
            pass,
        }
    }

    /// The hook's run for a refusal of `command`; its record is left for the next pass.
    fn refused(&self, id: &str, command: &str) {
        let cwd = self.state.join("secretary");
        let out = hook(&cwd, Some(&self.state), &payload(&cwd, id, command));
        // Nothing on its output: the event's `retry` is never sent.
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }

    fn records(&self) -> usize {
        std::fs::read_dir(self.state.join("git-hooks/auto-refused-secretary"))
            .map(|d| d.count())
            .unwrap_or_default()
    }

    fn pass(&mut self) {
        self.pass.pass(&self.w).unwrap();
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Result<Value, ErrorKind> {
        self.door
            .handle(Some(key), verb, args, None, true)
            .map_err(|e| e.kind)
    }

    fn answer(&self, key: &str, id: i64, answer: &str) -> Result<Value, ErrorKind> {
        self.ask(key, "answer", json!({"id": id, "answer": answer}))
    }

    /// The pending entries, oldest first: id, status, question, context; none has a task.
    fn entries(&self) -> Vec<(i64, String, String, Value)> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT id, status, question, context_json, run_id FROM pending ORDER BY id")
            .unwrap();
        q.query_map([], |r| {
            let context: String = r.get(3)?;
            assert_eq!(r.get::<_, Option<i64>>(4)?, None);
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                serde_json::from_str(&context).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// What reached the secretary, of any kind.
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

    fn cli_status(&self) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// One refusal of `STEP`, taken in: the entry's id.
    fn stopped() -> (Org, i64) {
        let mut org = Org::new();
        org.refused("toolu_1", STEP);
        org.pass();
        let id = org.entries()[0].0;
        (org, id)
    }
}

#[test]
fn the_secretarys_settings_record_every_refusal_and_allow_nothing_more() {
    LazyLock::force(&PLACES);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    let task = TaskSettings {
        role: Some(agents::Role::Secretary),
        write_dirs: vec!["/w".into()],
        ..Default::default()
    };
    agents::by_name("claude_code")
        .unwrap()
        .write_task_settings(&file, &task)
        .unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let group = &v["hooks"]["PermissionDenied"][0];
    // Every tool: no matcher.
    assert!(group["matcher"].is_null(), "{v}");
    let command = group["hooks"][0]["command"].as_str().unwrap_or_default();
    assert!(command.ends_with(" hook auto-refused secretary"), "{group}");
    for allow in strings(&v["permissions"]["allow"]) {
        assert!(allow.starts_with("mcp__makiba__"), "{allow}");
    }
}

#[test]
fn the_hook_only_records_under_the_state_folder() {
    let org = Org::new();
    org.refused("toolu_1", STEP);
    let file = org
        .state
        .join("git-hooks/auto-refused-secretary/toolu_1.json");
    let record: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(
        (&record["tool"], &record["step"], &record["reason"]),
        (&json!("Bash"), &json!(STEP), &json!(REASON))
    );
    let cwd = org.state.join("secretary");
    for stdin in ["", "not json", "{}"] {
        let out = hook(&cwd, Some(&org.state), stdin.as_bytes());
        assert!(out.status.success(), "{stdin:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{stdin:?}: {out:?}");
    }
    // With no state folder named it writes nothing, and still refuses nothing.
    let out = hook(&cwd, None, &payload(&cwd, "toolu_2", STEP));
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert_eq!(org.records(), 1);
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
}

#[test]
fn a_prepared_secretary_cannot_write_where_the_records_are() {
    let org = Org::new();
    let folder = org.state.join("secretary");
    let spawn = add_launch(&org.w, Role::Secretary, &folder, "b", None, "fake").unwrap();
    Prepare::new(Places::from_env(&org.state), BaseDenies::default())
        .pass(&org.w)
        .unwrap();
    let path = org.state.join(format!("settings/secretary-{spawn}.json"));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let hooks = org.state.join("git-hooks");
    assert!(hooks.is_dir());
    let deny_write = strings(&v["sandbox"]["filesystem"]["denyWrite"]);
    assert!(
        deny_write.contains(&hooks.display().to_string()),
        "{deny_write:?}"
    );
    let rule = format!("Edit(/{}/**)", hooks.display());
    let deny = strings(&v["permissions"]["deny"]);
    assert!(deny.contains(&rule), "{deny:?}");
}

#[test]
fn a_refusal_is_one_entry_for_the_person_with_no_report_from_anyone() {
    let (mut org, id) = Org::stopped();
    assert_eq!(org.records(), 0, "taken in");
    let entries = org.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (_, status, question, c) = &entries[0];
    assert_eq!(status, "escalated");
    assert_eq!(
        question,
        &format!(
            "Auto mode refused a step of the secretary: Bash: {STEP}. Should the secretary try the same step once more?"
        )
    );
    for (field, want) in [
        ("by", "makibad".to_string()),
        ("stop_line", "auto_mode".into()),
        ("subject", "secretary".into()),
        (
            "background",
            format!(
                "Claude Code's auto mode refused it with the reason {REASON}; makiba does not know more. Nothing waits for this answer."
            ),
        ),
        (
            "if_yes",
            "The secretary runs the same step once; auto mode judges it again and may refuse it again."
                .into(),
        ),
        ("if_no", "The secretary does not run it.".into()),
        (
            "recommend",
            "None: makiba cannot tell why it was refused.".into(),
        ),
        ("why", "The refusal names only its kind.".into()),
        ("recommend_answer", "none".into()),
    ] {
        assert_eq!(c[field], json!(want), "{field}: {c}");
    }
    assert_eq!(c["owner"], true, "{c}");
    assert!(c["again"].is_null(), "{c}");
    let told = org.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(&format!("pending entry {id}")), "{told:?}");
    assert!(told[0].contains("Do not run it again"), "{told:?}");

    // The same step while the entry waits: recorded, asked once.
    org.refused("toolu_2", STEP);
    org.pass();
    assert_eq!(org.entries().len(), 1);
    assert_eq!(org.told().len(), 1);
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'auto_mode_refused'"),
        2
    );
    // Another step is another question.
    org.refused("toolu_3", "gh issue close 5");
    org.pass();
    assert_eq!(org.entries().len(), 2);
}

#[test]
fn only_the_person_answers_or_withdraws_it_and_never_typed() {
    let (mut org, id) = Org::stopped();
    for key in [&org.secretary, &org.operator] {
        for answer in ["yes", "no"] {
            assert_eq!(org.answer(key, id, answer), Err(ErrorKind::Denied));
        }
        let withdraw = json!({"action": "withdraw", "id": id});
        assert_eq!(org.ask(key, "pending", withdraw), Err(ErrorKind::Denied));
    }
    let typed = json!({"id": id, "answer": "yes", "typed": true});
    assert_eq!(
        org.ask(&org.person, "answer", typed),
        Err(ErrorKind::Denied)
    );
    assert_eq!(org.entries()[0].1, "escalated");
    let before = org.told().len();

    org.answer(&org.person, id, "yes").unwrap();
    org.pass();
    let told = org.told();
    assert_eq!(told.len(), before + 1, "{told:?}");
    assert!(
        told[before].starts_with(&format!(
            "Answer to pending entry {id} (quoted below): yes\n"
        )),
        "{told:?}"
    );
    assert_eq!(org.entries().len(), 1);
    assert_eq!(org.entries()[0].1, "answered");
}

#[test]
fn a_step_refused_again_gets_no_second_retry() {
    let (mut org, first) = Org::stopped();
    // A second refusal happens before the yes, and is taken in only after it.
    org.refused("toolu_2", STEP);
    org.answer(&org.person, first, "yes").unwrap();
    org.pass();
    assert_eq!(org.entries().len(), 1, "{:?}", org.entries());

    // The retry is refused.
    org.refused("toolu_3", STEP);
    org.pass();
    let entries = org.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    let (again, status, question, c) = entries[1].clone();
    assert_eq!(status, "escalated");
    assert_eq!(
        question,
        format!(
            "Auto mode refused a step of the secretary again after your yes: Bash: {STEP}. It is not tried again. Will you do it yourself?"
        )
    );
    assert_eq!(c["again"], true, "{c}");
    assert_eq!(
        c["if_yes"],
        "The secretary leaves it to you and does not run it. No permission changes."
    );
    assert_eq!(c["if_no"], "The step is not done.");
    let told = org.told();
    assert!(
        told.last()
            .unwrap()
            .ends_with("Never run it, whatever the answer."),
        "{told:?}"
    );
    org.answer(&org.person, again, "no").unwrap();
    assert!(org.told().last().unwrap().starts_with(&format!(
        "Answer to pending entry {again} (quoted below): no\n"
    )));
    // The next one offers no retry either.
    org.refused("toolu_4", STEP);
    org.pass();
    let entries = org.entries();
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert_eq!(entries[2].3["again"], true);
    let third = entries[2].0;
    org.answer(&org.person, third, "yes").unwrap();
    assert!(org.told().last().unwrap().starts_with(&format!(
        "Answer to pending entry {third} (quoted below): yes\n"
    )));
}

#[test]
fn a_no_is_not_turned_into_a_yes_and_the_next_refusal_asks_anew() {
    let (mut org, first) = Org::stopped();
    org.answer(&org.person, first, "no").unwrap();
    assert_eq!(
        org.answer(&org.person, first, "yes"),
        Err(ErrorKind::Conflict)
    );
    org.refused("toolu_2", STEP);
    org.pass();
    let entries = org.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(entries[1].3["again"].is_null(), "{entries:?}");
}

#[test]
fn the_person_reads_both_questions_in_plain_words_in_their_language() {
    let (mut org, first) = Org::stopped();
    let shown = |org: &Org, id: i64, lang: &str| -> Value {
        let m = screen::model(&org.cli_status(), NOW_MS, &Words::new(lang));
        m["answers"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("no entry {id}: {m}"))
            .clone()
    };
    let check = |org: &Org, id: i64, case: &str, en: [&str; 3]| {
        let asked = org.entries().iter().find(|e| e.0 == id).unwrap().2.clone();
        let e = shown(org, id, "en");
        // The question in plain words, then the step whole.
        assert_eq!(
            e["question"],
            json!(format!("{}\n{asked}", en[0])),
            "{case}: {e}"
        );
        assert_eq!(e["if_yes"], json!(en[1]), "{case}: {e}");
        assert_eq!(e["if_no"], json!(en[2]), "{case}: {e}");
        let ja = shown(org, id, "ja");
        for part in ["question", "if_yes", "if_no"] {
            let word = Words::new("ja").get(&format!("own.{case}.{part}"));
            assert_ne!(word, Words::new("en").get(&format!("own.{case}.{part}")));
            let got = ja[part].as_str().unwrap();
            assert_eq!(got.lines().next(), Some(word.as_str()), "{case}: {ja}");
        }
    };
    check(
        &org,
        first,
        "auto_secretary",
        [
            "Claude Code's safety check refused a step of the secretary (shown whole below). Should the same step be tried once more?",
            "The same step is tried once. The safety check judges it again and may stop it again.",
            "The secretary does not try this step.",
        ],
    );
    org.answer(&org.person, first, "yes").unwrap();
    org.refused("toolu_2", STEP);
    org.pass();
    let again = org.entries()[1].0;
    check(
        &org,
        again,
        "auto_secretary_again",
        [
            "Claude Code's safety check refused the same step of the secretary again (shown whole below). It is not tried again. Will you do it yourself?",
            "The secretary leaves it to you and does not do it. No permission changes.",
            "The step is not done.",
        ],
    );
}
