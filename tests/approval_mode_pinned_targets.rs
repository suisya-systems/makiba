//! Issue 656: every test target that runs `makibad` in its own process (tests/common/makibad.rs
//! `run`, `run_with`, `run_until`) or re-runs its cases per mode (the `in_mode` pattern) passes
//! whatever `MAKIBA_MERGE_APPROVAL_MODE` the environment it is run from holds. On a machine that
//! runs `makibad` that environment holds the person's mode; each target pins the mode it needs
//! itself.
//!
//! One case per such target that also names the mode (the list at the end): it builds the target
//! (a nested `cargo test --no-run`, fresh under the suite) and runs its executable twice, once with the decoy `acceptance` and once with the decoy
//! `human` in the child's environment, and asserts both runs pass. The children use the stand-in
//! base (`MAKIBA_TEST_REAL_BASE` removed): the mode a target reads does not depend on the base.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MODE_ENV: &str = makiba::daemon::gate::MODE_ENV;
/// The decoys the environment a target is run from may hold.
const DECOYS: [&str; 2] = ["acceptance", "human"];
/// Test threads in a child: the suite runs many of these cases at once.
const THREADS: &str = "--test-threads=2";
/// Lines of a failed child's output kept in the failure message.
const TAIL: usize = 60;

/// The executable of test target `target`, built by a nested `cargo test --no-run`.
fn executable(target: &str) -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args([
            "test",
            "--locked",
            "--no-run",
            "--message-format=json",
            "--test",
            target,
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "building {target} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|m| {
            m["reason"] == "compiler-artifact"
                && m["target"]["name"] == target
                && m["target"]["kind"] == serde_json::json!(["test"])
        })
        .and_then(|m| m["executable"].as_str().map(PathBuf::from))
        .unwrap_or_else(|| panic!("cargo named no executable for {target}"))
}

/// The last `TAIL` lines of `text`.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(TAIL)..].join("\n")
}

/// Run `target`'s executable with each decoy in its environment; every run passes.
fn passes_with_either_mode(target: &str) {
    let exe = executable(target);
    let failed: Vec<String> = DECOYS
        .iter()
        .filter_map(|decoy| run(&exe, decoy).err().map(|t| format!("-- {decoy}:\n{t}")))
        .collect();
    assert!(
        failed.is_empty(),
        "{target} fails with {MODE_ENV} inherited from the environment it is run from:\n{}",
        failed.join("\n")
    );
}

/// One run of `exe` with `decoy` inherited; its output's tail when it fails.
fn run(exe: &Path, decoy: &str) -> Result<(), String> {
    let out = Command::new(exe)
        .arg(THREADS)
        .env(MODE_ENV, decoy)
        .env_remove("MAKIBA_TEST_REAL_BASE")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    if out.status.success() {
        return Ok(());
    }
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    Err(tail(&text))
}

macro_rules! targets {
    ($($t:ident),* $(,)?) => {
        $(
            #[test]
            fn $t() {
                passes_with_either_mode(stringify!($t));
            }
        )*
    };
}

// The targets that run `makibad` in process or use `in_mode` and also name the merge approval
// mode (`MODE_ENV` or `MAKIBA_MERGE_APPROVAL_MODE`): the ones whose result can depend on it. The
// other in-process targets gave the same result under both decoys as with the mode unset at
// 7bec798 (Issue 656) and are left out, so that this file does not re-run most of the suite on
// every pull request.
targets!(
    acceptance_gate,
    belt,
    belt_ahead,
    belt_ahead_lands_elsewhere,
    belt_dependency_words,
    belt_gate,
    belt_landed_base,
    belt_read,
    belt_read_why,
    belt_stops,
    belt_tests_carry,
    belt_tests_helper_land,
    belt_tests_land,
    dependency_refs_by_space,
    gate_helper_change,
    gate_review_code_noread,
    gate_review_docs,
    gate_review_docs_noread,
    gate_review_head,
    gate_review_state,
    gate_unit_test_edits,
    language_check_gate,
    merge_order,
    merge_order_other_base,
    merge_order_person,
    status_approval_mode,
);
