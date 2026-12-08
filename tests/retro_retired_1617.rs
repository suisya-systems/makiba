//! Issue 1617: the curator is given every closed task, whoever closed it, and the per-task retro
//! is gone from what is placed, with a first-time rule for a safety line or lost work in its place.
//!
//! In process: a state database and a knowledge folder of its own and the stub base. One fresh
//! `Curator` and one pass, so nothing waits on a clock.

use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::curator::{ACCOUNT_FILE, Curator, TIMEOUT};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[test]
fn a_task_the_secretary_or_the_person_closed_is_in_the_account() {
    let knowledge = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(knowledge.path().join("raw")).unwrap();
    for i in 0..5 {
        std::fs::write(knowledge.path().join(format!("raw/n{i}.md")), "note").unwrap();
    }
    let db = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&db.path().join("state.db")).unwrap();
    w.ensure_project("p1617", None, Some("https://github.com/o/p1617"))
        .unwrap();
    let run = |task: &str| {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p1617",
            title: Some(task),
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
    };
    let event = |task: &str, kind: &str, actor: &str, payload: Value| -> i64 {
        w.append_event(&NewEvent {
            kind,
            actor: Some(actor),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap()
    };
    run("landed");
    run("given-up");
    event(
        "given-up",
        "auto_mode_refused",
        "makibad",
        json!({"task_id": "given-up", "tool": "Bash", "step": "the-refused-step",
               "reason": "the-refusal-reason", "tool_use_id": "u1"}),
    );
    event(
        "landed",
        "run_closed",
        "secretary",
        json!({"task_id": "landed", "status": "completed", "reason": null, "limit": null}),
    );
    let newest = event(
        "given-up",
        "run_closed",
        "person",
        json!({"task_id": "given-up", "status": "abandoned",
               "reason": "the-abandon-reason", "limit": null}),
    );

    Curator::new("org", knowledge.path().into(), TIMEOUT, "fake".into())
        .pass(&w, &Stub::new())
        .unwrap();

    let counted: String = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'curator_counted'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let counted: Value = serde_json::from_str(&counted).unwrap();
    assert_eq!(counted["closed_through"].as_i64(), Some(newest));
    let account = std::fs::read_to_string(knowledge.path().join(ACCOUNT_FILE)).expect("account");
    let (landed, given_up) = account
        .split_once("## given-up")
        .unwrap_or_else(|| panic!("the person's close is not there:\n{account}"));
    assert!(landed.contains("## landed"), "{account}");
    assert!(landed.contains("Ended: completed"), "{account}");
    for part in [
        "Ended: abandoned",
        "      the-abandon-reason",
        "      the-refused-step",
        "      the-refusal-reason",
    ] {
        assert!(given_up.contains(part), "{part} is missing:\n{account}");
    }
}

/// Every file under `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn nothing_placed_names_the_retro_and_a_serious_failure_is_filed_the_first_time() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the other test of this file reads no environment variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    // What an earlier binary placed.
    let retired = plugin_dir().join("skills/retro");
    let old = retired.join("SKILL.md");
    std::fs::create_dir_all(&retired).unwrap();
    std::fs::write(&old, "# retro\n").unwrap();

    place_skills().unwrap();
    assert!(!retired.exists(), "the retired skill is still placed");

    // A file the person put beside it stays.
    std::fs::create_dir_all(&retired).unwrap();
    std::fs::write(&old, "# retro\n").unwrap();
    let persons = retired.join("mine.md");
    std::fs::write(&persons, "the person's own\n").unwrap();
    place_skills().unwrap();
    assert!(!old.exists(), "the retired skill is still placed");
    assert!(persons.is_file(), "the person's file is gone");

    for role in [Role::Secretary, Role::Worker, Role::Curator] {
        write_rules(role).unwrap();
    }
    let placed = files(share.path());
    assert!(placed.len() > 3, "{placed:?}");
    for path in placed {
        let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
        assert!(
            !text.contains("retro"),
            "{} names the retro",
            path.display()
        );
    }

    let words = |role: Role| {
        std::fs::read_to_string(rules_path(role))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let curator = words(Role::Curator);
    let rule = "touched a safety line or lost work gets a proposed Issue at its first sighting";
    assert!(curator.contains(rule), "the curator's rules lack {rule:?}");
    let secretary = words(Role::Secretary);
    for part in [
        "A failure touched a safety line or lost work | `makiba:issue`",
        "File such a failure at once, the first time you see it",
    ] {
        assert!(
            secretary.contains(part),
            "the secretary's rules lack {part:?}"
        );
    }
}
