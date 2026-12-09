//! Issue 1789: makibad escalates a permission-prompt entry itself, so no rule or skill tells an
//! agent to escalate it. The step stays out of the agents' text.

use std::path::Path;

fn read(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The files of `dir` below the crate, recursively.
fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

#[test]
fn the_permission_prompt_section_does_not_tell_the_secretary_to_escalate() {
    let text = read("skills/escalation/SKILL.md");
    let at = text
        .find("## A worker's permission prompt")
        .expect("the permission prompt section");
    let rest = &text[at..];
    let section = rest[3..].find("\n## ").map_or(rest, |n| &rest[..n + 3]);
    assert!(
        !section.contains("`escalate`") && !section.contains("escalate it"),
        "the section still names escalating the entry:\n{section}"
    );
    assert!(section.contains("escalated"), "{section}");
}

#[test]
fn no_rule_or_skill_line_tells_an_agent_to_escalate_a_prompt_entry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all = Vec::new();
    files(&root.join("roles"), &mut all);
    files(&root.join("skills"), &mut all);
    for f in all {
        let text = std::fs::read_to_string(&f).unwrap();
        for (n, line) in text.lines().enumerate() {
            let l = line.to_lowercase();
            if l.contains("permission prompt") && l.contains("escalate") && !l.contains("escalated")
            {
                panic!(
                    "{}:{} tells an agent to escalate a prompt: {line}",
                    f.display(),
                    n + 1
                );
            }
        }
    }
}
