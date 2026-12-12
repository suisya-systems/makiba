//! Issue 2036: a step a machine does for the agent is deleted from the rules and skills, not
//! rewritten as "makibad does it"; a prohibition a hook or the sandbox stops stays as one short
//! line.
//!
//! The text is read as the agents read it: each role's rules written by `write_rules`, and the
//! skills placed by `place_skills`, into a temporary share folder, with every run of whitespace
//! collapsed to one space so that line wrapping does not matter.

use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};

/// Sentences of a step held by a machine: none of them is left.
const GONE: &[(&str, &[&str])] = &[
    (
        "worker",
        &[
            "makibad or the secretary pushes",
            "`git merge --ff-only origin/<your branch>`",
            "Run the repository's lint, and only the test targets",
            "Your done report carries the answer's `verdict`",
            "Claude Code's auto mode has refused that",
        ],
    ),
    ("secretary", &["`typed` never goes to the secretary"]),
    (
        "curator",
        &["`makibad` ends your terminal when it is recorded"],
    ),
    (
        "conveyor",
        &[
            "goes into a range of `follow_ups` `inside` by itself",
            "`makibad` parks it and wakes it",
            "Read the approval mode with mcp__makiba__status",
            "is written by `makibad` as a stop already",
        ],
    ),
    ("curate", &["`makibad` launches the curator"]),
    (
        "escalation",
        &[
            "The person is asked once:",
            "The merge gate asks the person at the landing",
            "`makibad` writes the person's entry and tells you its id",
            "Its entry is escalated already",
            "`makibad` withdraws the entry once the worker is past it",
        ],
    ),
    (
        "pull-request",
        &[
            "`makibad` pushes the workers' commits",
            "you call nothing",
            "makibad checks this itself",
            "A report that makibad pushes itself is not yours to push",
            "makibad pushes the first test commit itself",
            "this asks nothing of you",
            "at most 3 times",
            "Read it with mcp__makiba__status",
            "the mode read first",
            "for a range task the stop `makibad` writes asks it",
            "`makibad` records the new head itself",
        ],
    ),
    (
        "update-branch",
        &[
            "`makibad` merges the base in, pushes",
            "`makibad` tells it so",
        ],
    ),
];

/// What stays: the one-line prohibitions and the agent's own acts beside the deleted sentences.
const KEPT: &[(&str, &[&str])] = &[
    (
        "worker",
        &[
            // Delivery is at least once (src/daemon/delivery.rs): the same id can come twice.
            "A message with an id you have already seen is the same message: do not act on it twice.",
            "never write to GitHub, and do not look for a login or a token.",
            // CI runs the lint only where there is CI.
            "Run the repository's lint where its default branch has no CI",
            "Do not start a base server",
            // makibad's own push takes the head from the report's text (door.rs reported_head).
            "`report` `done` with \"test commit\", its full id",
            "No diff review yet.",
            "Commit the change only once the secretary tells you that CI failed at the test commit",
        ],
    ),
    (
        "secretary",
        &[
            "A message with an id you have already seen is the same message: do not act on it twice.",
            "Never type into a worker's terminal yourself.",
        ],
    ),
    (
        "curator",
        &[
            "A message with an id you have already seen is the same message: do not act on it twice.",
        ],
    ),
    ("conveyor", &["Never merge another way, never `--admin`."]),
    (
        "curate",
        // The candidate verb writes the reason as given (door.rs decide_entry): the prefix is the
        // secretary's to keep.
        &["one that starts `repair:` or `narrow:` is kept in front of theirs"],
    ),
    (
        "escalation",
        &["An `add` refused with an entry's number: act on that entry."],
    ),
    (
        "pull-request",
        &[
            "You never push from a shell",
            "Push a done report that does not carry makibad's line",
            "The merge approval mode is the person's setting, per project",
            "never `--admin`",
        ],
    ),
    (
        "update-branch",
        &["You never run git in a worker's worktree yourself."],
    ),
];

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn held_steps_are_deleted_and_the_prohibitions_stay() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: this file has one test, and nothing else in its process reads the environment.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    let read = |p: std::path::PathBuf| {
        flat(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p:?}: {e}")))
    };
    let text = |name: &str| -> String {
        let role = match name {
            "worker" => Some(Role::Worker),
            "secretary" => Some(Role::Secretary),
            "curator" => Some(Role::Curator),
            _ => None,
        };
        match role {
            Some(role) => {
                write_rules(role).unwrap();
                read(rules_path(role))
            }
            None => {
                place_skills().unwrap();
                read(plugin_dir().join("skills").join(name).join("SKILL.md"))
            }
        }
    };
    let mut wrong = Vec::new();
    for (name, phrases) in GONE {
        let t = text(name);
        for p in *phrases {
            if t.contains(p) {
                wrong.push(format!("{name} still says {p:?}"));
            }
        }
    }
    for (name, phrases) in KEPT {
        let t = text(name);
        for p in *phrases {
            if !t.contains(p) {
                wrong.push(format!("{name} lacks {p:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
