//! Issue 2864: the worker's rules keep to a word limit. Every worker reads the whole file at its
//! start, and it grew back after each cut.
//!
//! A change that goes over the limit takes something out in the same change, or raises `LIMIT` and
//! says why in its pull request. Each later cut lowers it. The bullet a worker on macOS reads
//! besides (`rules_for`) is not counted.

use makiba::agents::{Role, rules_for};

/// The most words of `roles/worker/rules.md`, counted as `wc -w` counts them. The aim of the Issue
/// is 2,900.
const LIMIT: usize = 4390;

#[test]
fn the_worker_rules_keep_to_the_word_limit() {
    let words = rules_for(Role::Worker, false)
        .unwrap()
        .split_whitespace()
        .count();
    assert!(
        words <= LIMIT,
        "roles/worker/rules.md has {words} words, more than {LIMIT}: take something out in the \
         same change, or raise LIMIT and say why in the pull request"
    );
}
