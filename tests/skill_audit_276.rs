//! Issue 276: a skill candidate carries the curator's eligibility judgment with its reason, and the
//! secretary has a skill that audits a repository's skills and lists those to retire or merge.
//!
//! The text is read as makibad places it (the curator's and the secretary's rules, the secretary's
//! skills), with whitespace collapsed, so the test does not depend on line wrapping.

use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};

fn words(p: std::path::PathBuf) -> String {
    std::fs::read_to_string(&p)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_candidate_carries_its_judgment_and_the_secretary_audits_the_skills() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file's only test; it reads no other environment variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Curator).unwrap();
    write_rules(Role::Secretary).unwrap();
    place_skills().unwrap();

    // The eligibility judgment is a rule of the curator: written once with its reason, and never
    // replaced by the person's decision.
    let curator = words(rules_path(Role::Curator));
    for part in [
        "## The eligibility judgment",
        "on one line `judgment: <reason>`",
        "the different Issues whose lesson notes name the pattern, by count and by Issue",
        "the trigger, in one sentence",
        "for each form above it in the list why it does not fit",
        "You write it once, when you append the entry",
        "The person's decision fills `reason`, never `judgment`",
        "`judgment` (The eligibility judgment), `status: pending`",
        "You never change an entry's `judgment`, `status`, `decided` or `reason`",
    ] {
        assert!(curator.contains(part), "the curator's rules lack {part:?}");
    }

    // The secretary puts the judgment to the person, and a long queue starts the audit.
    let curate = words(plugin_dir().join("skills/curate/SKILL.md"));
    for part in [
        "its `judgment` (the curator's reason for proposing it",
        "A batch of 5 or more also starts an audit of the skills (`makiba:skill-audit`)",
    ] {
        assert!(curate.contains(part), "the curate skill lacks {part:?}");
    }

    // The audit is a skill of the secretary, placed with the others, named in its rules.
    let audit = words(plugin_dir().join("skills/skill-audit/SKILL.md"));
    for part in [
        "name: skill-audit",
        "A repository holds 20 or more skills under `skills/`",
        "a batch of 5 or more pending candidates",
        "all of its steps, with each verb, tool and file they name checked against that branch",
        "judge it by its trigger and its steps without them",
        "its latest line `landed: skill, <owner>/<name>#<n>, <date>` for that repository",
        "the curator's report gives counts over all time, not since a landing",
        "keep those dated after the landing",
        "Keep only the records of that repository: those whose `Issue:` line names `<owner>/<name>`",
        "another repository's records say nothing of this one's skill",
        "the use is unknown, not none",
        "Unknown use alone retires nothing",
        "`retire`:",
        "`merge into <skill>`:",
        "one is kept as the destination",
        "a destination is itself never to retire or to merge",
        "`keep`: neither",
        "Each judgment carries its reason on one line",
        "the skills to retire, then those to merge, each with its reason",
        "Nothing changes without their yes",
        "file a followup with `makiba:issue`",
    ] {
        assert!(audit.contains(part), "the skill-audit skill lacks {part:?}");
    }
    // Its frontmatter is plain YAML scalars: a ": " inside a value would make the line a nested
    // mapping, which YAML refuses, and the skill would not load.
    let placed = std::fs::read_to_string(plugin_dir().join("skills/skill-audit/SKILL.md")).unwrap();
    let front = placed
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(front, _)| front)
        .expect("the skill-audit skill has no frontmatter");
    for line in front.lines() {
        let (key, value) = line
            .split_once(": ")
            .unwrap_or_else(|| panic!("frontmatter line without a key: {line:?}"));
        assert!(
            ["name", "description", "when_to_use"].contains(&key),
            "unexpected frontmatter key {key:?}"
        );
        assert!(
            !value.contains(": ") && !value.ends_with(':') && !value.contains(" #"),
            "the frontmatter value of {key} is not a plain YAML scalar: {value:?}"
        );
    }

    let secretary = words(rules_path(Role::Secretary));
    assert!(
        secretary.contains(
            "| A repository holds 20 or more skills; you put a batch of 5 or more pending candidates; the person asks for an audit of the skills | `makiba:skill-audit` |"
        ),
        "the secretary's rules do not name makiba:skill-audit"
    );
}
