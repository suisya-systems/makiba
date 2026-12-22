//! Issue 2609: the design reader is asked whether each declared test would fail without the change
//! on the system where CI judges the test commit. A design that changed behaviour on macOS only
//! passed its design rounds and was approved before its worker found that no test of it could fail
//! first: CI judges a test commit on Linux, where the test passed.
//!
//! What a reader answers is its own judgement; this test holds that it is asked, whatever else the
//! round asks, and that a diff round is not.

use makiba::daemon::review::{design_prompt, diff_prompt};

/// The question, its weight and the three ways out.
const ASKED: [&str; 6] = [
    "would each test the design declares as its acceptance test fail without the change",
    "on the system where CI judges the test commit",
    "is a [Major] finding that names the test and that system",
    "make the change on every system",
    "move the decision to where that system can run it",
    "report blocked",
];

#[test]
fn a_design_round_asks_where_each_declared_test_fails_first() {
    for rules in [false, true] {
        for held in [None, Some(vec!["tests/a.rs".to_string()])] {
            let prompt = design_prompt(rules, held.clone());
            for words in ASKED {
                assert!(
                    prompt.contains(words),
                    "rules {rules}, held {held:?}: {words:?} is missing in {prompt}"
                );
            }
        }
    }
}

#[test]
fn a_diff_round_does_not_ask_it() {
    for refactor in [None, Some("a move")] {
        let prompt = diff_prompt(Some("is it whole?"), true, refactor, true);
        for words in ASKED {
            assert!(
                !prompt.contains(words),
                "refactor {refactor:?}: {words:?} is in {prompt}"
            );
        }
    }
}
