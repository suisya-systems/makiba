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

/// A line that names the step: `rerun` beside the `pr` tool or its `state`.
fn names_the_step(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("rerun")
        && (l.contains("mcp__makiba__pr")
            || l.contains("`state` `rerun`")
            || l.contains("state rerun")
            || l.contains("record the rerun")
            || l.contains("makiba pr rerun"))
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
    for f in ["src/daemon/door.rs", "src/daemon/prwatch.rs"] {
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
