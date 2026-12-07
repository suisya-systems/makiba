//! Issue 656: every test target that runs `makibad` in its own process (tests/common/makibad.rs
//! `run`, `run_with`, `run_until`) or re-runs its cases per mode (the `in_mode` pattern) passes
//! whatever `MAKIBA_MERGE_APPROVAL_MODE` the environment it is run from holds. On a machine that
//! runs `makibad` that environment holds the person's mode; each target pins the mode it needs
//! itself.
//!
//! The targets are found, not listed (Issues 831 and 1514): every tests/<name>.rs that runs
//! `makibad` in process (those functions, or `makiba::daemon::run*` itself) or uses `in_mode`,
//! and that also names the mode (`MODE_ENV` or `MAKIBA_MERGE_APPROVAL_MODE`): the ones whose
//! result can depend on it. A new target of that kind needs no line anywhere. The other
//! in-process targets gave the same result under both decoys as with the mode unset at 7bec798
//! (Issue 656) and are left out, so that this file does not re-run most of the suite on every pull
//! request.
//!
//! The rule reads spelling: a call is `makibad::run(`, `makibad::run_with(`,
//! `makibad::run_until(` or the same under `daemon::`, with any space before the bracket. A
//! function imported bare (`use common::makibad::run_until;`) is not seen.
//!
//! The cases are a fixed grid of `SLOTS` numbered ones, so that they run beside each other: case
//! `i` takes the found targets at `i`, `i + SLOTS`, ... in name order (one target, or none, while
//! there are at most `SLOTS`). For each it builds the target (a nested `cargo test --no-run`,
//! fresh under the suite) and runs its executable twice, once with the decoy `acceptance` and once
//! with the decoy `human` in the child's environment, and asserts both runs pass. The children use
//! the stand-in base (`MAKIBA_TEST_REAL_BASE` removed): the mode a target reads does not depend on
//! the base.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MODE_ENV: &str = makiba::daemon::gate::MODE_ENV;
/// The decoys the environment a target is run from may hold.
const DECOYS: [&str; 2] = ["acceptance", "human"];
/// Test threads in a child: the suite runs many of these cases at once.
const THREADS: &str = "--test-threads=2";
/// Lines of a failed child's output kept in the failure message.
const TAIL: usize = 60;

/// This file: it names the rule's words and is no target of the kind.
const SELF: &str = "approval_mode_pinned_targets";
/// The words that name the mode.
const MODE_WORDS: [&str; 2] = ["MODE_ENV", "MAKIBA_MERGE_APPROVAL_MODE"];
/// The prefixes of an in-process run of makibad.
const RUN_PATHS: [&str; 2] = ["makibad::", "daemon::"];
/// The functions that run makibad in process.
const RUN_FNS: [&str; 3] = ["run", "run_with", "run_until"];

/// The cases in one row of the grid.
const PER_ROW: usize = 16;
/// The cases of the grid: its eight rows.
const SLOTS: usize = 8 * PER_ROW;

/// True when `text` calls one of `RUN_FNS` under one of `RUN_PATHS`.
fn runs_makibad(text: &str) -> bool {
    RUN_PATHS.iter().any(|path| {
        text.match_indices(path).any(|(at, _)| {
            let rest = &text[at + path.len()..];
            RUN_FNS.iter().any(|f| {
                rest.strip_prefix(f)
                    .is_some_and(|after| after.trim_start().starts_with('('))
            })
        })
    })
}

/// True when the target with this source is one whose result can depend on the mode.
fn of_the_kind(text: &str) -> bool {
    (runs_makibad(text) || text.contains("in_mode")) && MODE_WORDS.iter().any(|w| text.contains(w))
}

/// The targets (one per tests/<name>.rs) the rule finds, in name order.
fn found() -> Vec<String> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let names: BTreeSet<String> = std::fs::read_dir(tests)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter_map(|p| {
            let name = p.file_stem()?.to_str()?.to_string();
            if name == SELF {
                return None;
            }
            of_the_kind(&std::fs::read_to_string(&p).unwrap()).then_some(name)
        })
        .collect();
    names.into_iter().collect()
}

/// The names of `found` that case `slot` runs.
fn share(found: &[String], slot: usize) -> impl Iterator<Item = &String> {
    found.iter().skip(slot).step_by(SLOTS)
}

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

/// Run `target`'s executable with each decoy in its environment; what failed, when a run did.
fn passes_with_either_mode(target: &str) -> Result<(), String> {
    let exe = executable(target);
    let failed: Vec<String> = DECOYS
        .iter()
        .filter_map(|decoy| run(&exe, decoy).err().map(|t| format!("-- {decoy}:\n{t}")))
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{target} fails with {MODE_ENV} inherited from the environment it is run from:\n{}",
        failed.join("\n")
    ))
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

/// The case `slot`: every target of its share passes with either mode.
fn runs_its_share(slot: usize) {
    let found = found();
    let failed: Vec<String> = share(&found, slot)
        .filter_map(|target| passes_with_either_mode(target).err())
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// One row of the grid: a module of `PER_ROW` cases, and the slots they run.
macro_rules! row {
    ($row:ident, $r:literal) => {
        mod $row {
            row!(@cases $r;
                c00 0, c01 1, c02 2, c03 3, c04 4, c05 5, c06 6, c07 7,
                c08 8, c09 9, c10 10, c11 11, c12 12, c13 13, c14 14, c15 15
            );
        }
    };
    (@cases $r:literal; $($case:ident $c:literal),*) => {
        pub const RUNS: &[usize] = &[$($r * super::PER_ROW + $c),*];
        $(
            #[test]
            fn $case() {
                super::runs_its_share($r * super::PER_ROW + $c);
            }
        )*
    };
}

/// The rows, and `GRID`: the slots each row's cases run.
macro_rules! grid {
    ($($row:ident $r:literal),*) => {
        $(row!($row, $r);)*
        const GRID: &[&[usize]] = &[$($row::RUNS),*];
    };
}

grid!(r0 0, r1 1, r2 2, r3 3, r4 4, r5 5, r6 6, r7 7);

#[test]
fn every_target_found_has_a_case_that_runs_it() {
    let mut slots = GRID.concat();
    slots.sort_unstable();
    assert_eq!(
        slots,
        (0..SLOTS).collect::<Vec<_>>(),
        "the grid's cases are not the slots 0..{SLOTS}, each once"
    );
    // More names than twice the grid, so that a case takes more than one.
    let many: Vec<String> = (0..2 * SLOTS + 3).map(|n| format!("t{n:04}")).collect();
    let mut taken: Vec<String> = slots
        .iter()
        .flat_map(|&slot| share(&many, slot))
        .cloned()
        .collect();
    taken.sort();
    assert_eq!(taken, many, "the cases' shares are not each name once");
    // With nothing found, every case would pass having run nothing.
    assert!(!found().is_empty(), "the rule finds no target under tests/");
}

#[test]
fn the_rule_reads_each_form() {
    let mode = "const M: &str = MODE_ENV;\n";
    assert!(of_the_kind(&format!(
        "{mode}makibad::run_until(&dir, &c, stop)"
    )));
    assert!(of_the_kind(&format!(
        "{mode}makibad::run_until (&dir, &c, stop)"
    )));
    // Split so that knowledge_isolation's scan of direct starts does not read it as one.
    assert!(of_the_kind(&format!(
        "{mode}makiba::{}{}::run(&dir, &c)",
        "dae", "mon"
    )));
    assert!(of_the_kind(&format!(
        "{mode}makibad::run_with(&dir, &c, d)"
    )));
    assert!(of_the_kind(&format!("{mode}fn in_mode(mode: &str) {{}}")));
    assert!(of_the_kind(
        "std::env::set_var(\"MAKIBA_MERGE_APPROVAL_MODE\", \"human\"); makibad::run(&d, &c)"
    ));
    // Not the kind: no mode named, or no in-process run.
    assert!(!of_the_kind("makibad::run_until(&dir, &c, stop)"));
    assert!(!of_the_kind(&format!("{mode}makibad::daemon(root)")));
    assert!(!of_the_kind(&format!("{mode}makibad::runner()")));
}
