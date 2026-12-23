//! Issue 1785: makibad itself sees a rerun of the failed jobs of a head it concluded on (the
//! attempt scout), so no rule, skill, or notice makibad writes tells an agent to record the rerun
//! with `pr` state `rerun`. The state stays accepted; only the instruction to use it goes.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

/// The `.rs` files under the folder of the module root `file` (`src/daemon/door.rs`:
/// `src/daemon/door/`), at any depth, but those named `tests.rs`, in path order (Issue 2241).
/// The root file must exist; a missing folder holds none.
fn folder_files(root: &Path, file: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if !dir.is_dir() {
            return;
        }
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs")
                && p.file_name().is_some_and(|n| n != "tests.rs")
            {
                out.push(p);
            }
        }
    }
    assert!(root.join(file).is_file(), "{file} is not there");
    let mut out = Vec::new();
    walk(&root.join(file.strip_suffix(".rs").unwrap()), &mut out);
    out.sort();
    out
}

/// The one call an agent is told to make (Issue 2734): by it makibad reruns the failed jobs.
const RERUNS: &str = "mcp__makiba__pr with `state` `rerun` and `failed_jobs` true";

/// A line that names the step: `rerun` beside the `pr` tool or its `state`, anywhere but in
/// `RERUNS`.
fn names_the_step(line: &str) -> bool {
    let l = line.to_lowercase().replace(RERUNS, "");
    l.contains("rerun")
        && (l.contains("mcp__makiba__pr")
            || l.contains("`state` `rerun`")
            || l.contains("state rerun")
            || l.contains("record the rerun")
            || l.contains("makiba pr rerun"))
}

#[test]
fn only_the_call_that_reruns_the_failed_jobs_is_let_through() {
    let call = format!("To rerun a flaky job, call {RERUNS}.");
    assert!(!names_the_step(&call));
    for line in [
        "After the rerun, call mcp__makiba__pr with `state` `rerun`.",
        "To rerun, call mcp__makiba__pr with `state` `rerun` and `failed_jobs` false.",
        "To rerun, call mcp__makiba__pr with `state` `rerun` and `failed_jobs`.",
        "`failed_jobs` true reruns; without it, `state` `rerun` records one.",
        &format!("{call} Then record the rerun."),
        &format!("{call} Or give `state` `rerun` alone."),
    ] {
        assert!(names_the_step(line), "{line}");
    }
}

#[test]
fn no_rule_or_skill_tells_an_agent_to_record_a_rerun() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all = Vec::new();
    for d in ["roles", "skills"] {
        files(&root.join(d), &mut all);
    }
    let mut bad = Vec::new();
    for f in all {
        for (i, line) in std::fs::read_to_string(&f).unwrap().lines().enumerate() {
            if names_the_step(line) {
                bad.push(format!("{}:{}", f.display(), i + 1));
            }
        }
    }
    assert!(bad.is_empty(), "rules still name the rerun step: {bad:?}");
}

#[test]
fn no_notice_or_tool_text_of_makibad_asks_for_the_rerun_record() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut bad = Vec::new();
    let roots = ["src/daemon/door.rs", "src/daemon/prwatch.rs"];
    // Each module root, then the files its parts moved into (Issue 2241).
    let mut all: Vec<String> = roots.iter().map(|f| f.to_string()).collect();
    for f in roots {
        all.extend(
            folder_files(root, f)
                .iter()
                .map(|p| p.strip_prefix(root).unwrap().display().to_string()),
        );
    }
    for f in &all {
        let text = std::fs::read_to_string(root.join(f)).unwrap();
        for (i, line) in text.lines().enumerate() {
            let t = line.trim_start();
            // Comments and the code that handles the state are not agent text.
            if t.starts_with("//") {
                continue;
            }
            if names_the_step(line) || line.contains("rerun: after `gh run rerun") {
                bad.push(format!("{f}:{}", i + 1));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "agent text still asks for the step: {bad:?}"
    );
}
