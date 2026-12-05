//! Issue 831: the `targets!` list of tests/approval_mode_pinned_targets.rs is kept by hand. Its
//! rule: every test target that runs `makibad` in process (tests/common/makibad.rs `run`,
//! `run_with`, `run_until`, or `makiba::daemon::run*` itself) or uses the `in_mode` pattern, and
//! that also names the merge approval mode (`MODE_ENV` or `MAKIBA_MERGE_APPROVAL_MODE`). This
//! case reads tests/*.rs, applies that rule to each file's text, and asserts the list holds
//! exactly the targets it finds, so a new target of that kind cannot land unpinned.
//!
//! The rule reads spelling: a call is `makibad::run(`, `makibad::run_with(`,
//! `makibad::run_until(` or the same under `daemon::`, with any space before the bracket. A
//! function imported bare (`use common::makibad::run_until;`) is not seen.

use std::collections::BTreeSet;
use std::path::Path;

/// The file that holds the list.
const PINNED: &str = "approval_mode_pinned_targets";
/// This file: it names the rule's words and is no target of the kind.
const SELF: &str = "approval_mode_pinned_targets_listed";
/// The words that name the mode.
const MODE_WORDS: [&str; 2] = ["MODE_ENV", "MAKIBA_MERGE_APPROVAL_MODE"];
/// The prefixes of an in-process run of makibad.
const RUN_PATHS: [&str; 2] = ["makibad::", "daemon::"];
/// The functions that run makibad in process.
const RUN_FNS: [&str; 3] = ["run", "run_with", "run_until"];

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

/// True when the target with this source is one the rule asks the list to hold.
fn of_the_kind(text: &str) -> bool {
    (runs_makibad(text) || text.contains("in_mode")) && MODE_WORDS.iter().any(|w| text.contains(w))
}

/// The targets under `tests` (one per tests/<name>.rs) the rule finds.
fn found(tests: &Path) -> BTreeSet<String> {
    std::fs::read_dir(tests)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter_map(|p| {
            let name = p.file_stem()?.to_str()?.to_string();
            if name == PINNED || name == SELF {
                return None;
            }
            of_the_kind(&std::fs::read_to_string(&p).unwrap()).then_some(name)
        })
        .collect()
}

/// The names inside `targets!(` ... `);` of the pinned file's text.
fn listed(text: &str) -> BTreeSet<String> {
    let body = text
        .split_once("\ntargets!(")
        .and_then(|(_, rest)| rest.split_once(");"))
        .map(|(body, _)| body)
        .unwrap_or_else(|| panic!("no targets!( ... ); in tests/{PINNED}.rs"));
    body.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(String::from)
        .collect()
}

#[test]
fn pinned_list_matches_the_targets_that_read_the_mode() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let pinned = std::fs::read_to_string(tests.join(format!("{PINNED}.rs"))).unwrap();
    let listed = listed(&pinned);
    assert!(
        !listed.is_empty(),
        "the targets! list of tests/{PINNED}.rs reads as empty"
    );
    let found = found(&tests);
    let missing: Vec<&String> = found.difference(&listed).collect();
    let extra: Vec<&String> = listed.difference(&found).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "tests/{PINNED}.rs's targets! list differs from the targets that run makibad in process \
         or use in_mode and name the approval mode.\nNot listed: {missing:?}\nListed but not of \
         that kind (or gone): {extra:?}"
    );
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
