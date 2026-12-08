//! Issue 1129: the verbs, the roles that may use them and the exit codes are defined in
//! `src/spec.rs`.
//!
//! `spec::VERBS` holds one entry per verb, and what is derived from it says the same: the roles'
//! verbs and the tools a launch's settings allow. `spec::EXIT_CODES` holds every exit code. The
//! command line and the codes the binary returns are compared with them in
//! `tests/cli_secretary.rs`, and the names the skills use in `tests/conveyor_skill.rs` and
//! `tests/no_terminal_tools.rs`.

use makiba::agents::{self, TaskSettings};
use makiba::spec::{self, EXIT_CODES, EXIT_OK, ErrorKind, VERBS, Verb};
use serde_json::Value;
use std::collections::BTreeSet;

#[test]
fn each_verb_has_one_entry_with_a_one_line_meaning() {
    let listed: Vec<Verb> = VERBS.iter().map(|e| e.verb).collect();
    assert_eq!(listed, Verb::ALL);
    for e in VERBS {
        let m = e.meaning;
        assert!(
            !m.trim().is_empty() && !m.contains('\n'),
            "{:?}: {m:?}",
            e.verb
        );
    }
}

/// The verbs `VERBS` gives `role`, those with a tool only if `tools`.
fn of(role: spec::Role, tools: bool) -> BTreeSet<&'static str> {
    VERBS
        .iter()
        .filter(|e| e.roles.contains(&role) && (!tools || e.tool))
        .map(|e| e.verb.as_str())
        .collect()
}

#[test]
fn the_verbs_of_a_role_are_the_entries_that_name_it() {
    for role in [
        spec::Role::Secretary,
        spec::Role::Worker,
        spec::Role::Curator,
    ] {
        let verbs: Vec<&str> = role.verbs().iter().map(|v| v.as_str()).collect();
        let set: BTreeSet<&str> = verbs.iter().copied().collect();
        assert_eq!(set.len(), verbs.len(), "{role:?}: {verbs:?}");
        assert_eq!(set, of(role, false), "{role:?}");
        assert!(!set.is_empty(), "{role:?}");
    }
    assert_eq!(spec::Role::Person.verbs(), Verb::ALL);
    // The person is not listed per entry.
    assert!(VERBS.iter().all(|e| !e.roles.contains(&spec::Role::Person)));
}

#[test]
fn every_tool_a_roles_settings_allow_is_a_verb_of_the_table_for_that_role() {
    for (role, spec_role) in [
        (agents::Role::Secretary, spec::Role::Secretary),
        (agents::Role::Worker, spec::Role::Worker),
        (agents::Role::Curator, spec::Role::Curator),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let task = TaskSettings {
            role: Some(role),
            write_dirs: vec!["/org/workplace".into()],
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
        let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let allowed: BTreeSet<&str> = v["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let e = e.as_str().unwrap();
                e.strip_prefix("mcp__makiba__")
                    .unwrap_or_else(|| panic!("{spec_role:?}: {e} is no door tool"))
            })
            .collect();
        assert_eq!(allowed, of(spec_role, true), "{spec_role:?}");
        assert!(!allowed.is_empty(), "{spec_role:?}");
    }
}

#[test]
fn the_exit_codes_are_done_and_one_per_error_kind() {
    let listed: BTreeSet<i32> = EXIT_CODES.iter().copied().collect();
    assert_eq!(listed.len(), EXIT_CODES.len(), "{EXIT_CODES:?}");
    let mut codes = BTreeSet::from([EXIT_OK]);
    codes.extend(ErrorKind::ALL.iter().map(|k| k.exit_code()));
    assert_eq!(listed, codes);
}
