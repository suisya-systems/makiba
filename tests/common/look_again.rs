//! A test of a declared generator starts again, once, when the look at the run's processes did not
//! settle (Issue 2930).
//!
//! On macOS the check after a call cannot tell the run's processes while others start and end
//! beside it without pause, as on a busy CI runner. It refuses then, as it must, and says to run
//! the generator again once. The test is run again whole, on a run of its own, so that each start
//! is a first attempt: a fault that makes the state "not known" every time fails both.

use std::panic::{catch_unwind, resume_unwind};

/// What the refusal says of a state that is not known.
const NOT_KNOWN: &str = "could not tell whether a process of this run was still there";

/// What `answered` leaves a test with: the refusal.
struct NotSettled(String);

/// Takes a generator's answer, its exit code and its standard error, before the test judges it.
/// Leaves the test when it is the refusal of a state that is not known. Elsewhere than on macOS the
/// state is always known, so nothing is let through there.
pub fn answered(code: i32, err: &str) {
    if cfg!(target_os = "macos") && code == 2 && err.contains(NOT_KNOWN) {
        resume_unwind(Box::new(NotSettled(err.to_string())));
    }
}

/// Runs the test `body`, and once more when `answered` left it. `body` makes its own run.
pub fn once_more(body: fn()) {
    let Err(why) = catch_unwind(body) else {
        return;
    };
    match why.downcast::<NotSettled>() {
        Ok(refusal) => eprintln!("the test starts again: {}", refusal.0),
        Err(other) => resume_unwind(other),
    }
    let Err(why) = catch_unwind(body) else {
        return;
    };
    match why.downcast::<NotSettled>() {
        Ok(refusal) => panic!("not known at both starts of the test: {}", refusal.0),
        Err(other) => resume_unwind(other),
    }
}
