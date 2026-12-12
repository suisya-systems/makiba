//! Issue 2022: no entry of src/lines.rs is held Open by a closed Issue.
//!
//! `STILL_OPEN` is kept by hand and nothing here reads GitHub: an Issue closed while an entry
//! still holds it leaves these tests passing.

use makiba::lines::{self, Holder, Id};

/// The Issues an `Open` holder may name.
const STILL_OPEN: [u32; 2] = [243, 2046];

#[test]
fn every_open_holder_names_an_issue_that_is_still_open() {
    let stale: Vec<String> = lines::ENTRIES
        .iter()
        .flat_map(|e| e.holders.iter().map(move |h| (e.id, h)))
        .filter(|(_, h)| matches!(h, Holder::Open(Some(n)) if !STILL_OPEN.contains(n)))
        .map(|(id, h)| format!("{id}: {h}"))
        .collect();
    assert!(
        stale.is_empty(),
        "held Open by an Issue not in STILL_OPEN: {stale:?}"
    );
}

/// The entry of `id` names each of `named`, written as the documents write a holder.
fn names(id: Id, named: &[&str]) {
    let held: Vec<String> = lines::entry(id)
        .holders
        .iter()
        .map(ToString::to_string)
        .collect();
    for name in named {
        assert!(
            held.iter().any(|h| h == name),
            "{id} does not name {name}: {held:?}"
        );
    }
}

#[test]
fn a_prompt_line_names_the_relays_tests() {
    names(
        lines::L_N3,
        &[
            "tests/prompt_relay.rs::a_prompt_answered_yes_receives_exactly_one_key_and_the_agent_continues",
            "tests/prompt_relay.rs::a_prompt_whose_text_changed_since_it_was_recorded_is_stale_and_gets_no_key",
            "tests/prompt_relay.rs::a_prompt_the_module_does_not_recognize_is_a_question_with_the_screen_and_gets_no_key",
        ],
    );
}

#[test]
fn a_workers_end_line_names_the_close_gate_and_what_is_left() {
    names(
        lines::L_N5,
        &[
            "tests/close_gate.rs::close_before_any_report_is_a_conflict_and_nothing_is_ended",
            "tests/close_gate.rs::close_abandon_before_a_report_is_accepted_and_the_run_becomes_abandoned",
            "tests/close_accepted_limit.rs::a_merged_run_with_an_accepted_blocker_closes_completed_and_shows_the_limit",
            "tests/close_accepted_limit.rs::without_the_persons_acceptance_the_close_is_refused",
            "tests/close_abandon_yes_2045.rs::the_secretarys_abandon_without_the_persons_yes_is_refused_and_nothing_is_ended",
            "tests/close_abandon_yes_2045.rs::the_secretarys_abandon_with_the_persons_recorded_yes_closes_the_run_abandoned",
            "tests/close_abandon_yes_2045.rs::the_abandon_question_is_answered_by_the_person_alone_and_wakes_no_worker",
        ],
    );
}

#[test]
fn the_renewal_and_base_lines_name_their_tests_and_what_is_left() {
    names(
        lines::L_N6,
        &[
            "tests/renew.rs::a_renewal_replaces_the_secretary_and_nothing_else",
            "Open: #2046",
        ],
    );
    names(
        lines::L_N7,
        &[
            "tests/down_cli.rs::down_refuses_inside_an_agent_and_bad_arguments",
            "tests/base_upgrade.rs::no_at_s2_stops_nothing",
            "tests/up_core_environment.rs::a_core_started_without_makibas_environment_is_refused",
            "tests/up_replace_empty_core.rs::a_core_listing_a_terminal_is_refused_and_kept",
            "Open: #2046",
        ],
    );
}
