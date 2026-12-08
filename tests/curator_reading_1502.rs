//! Issue 1502: a curation cycle reads what fits one session, however large the pile of notes
//! grows. The curator's rules say what is read and within which sizes, how a pattern spread over
//! old notes is still found and what is reported as unread; the secretary's curate skill says the
//! same; and the command the rules give for the new lesson notes lists them.

use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};

#[test]
fn the_placed_rules_and_skill_say_what_a_cycle_reads() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the other tests of this file read no environment variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Curator).unwrap();
    place_skills().unwrap();
    let words = |p: std::path::PathBuf| {
        std::fs::read_to_string(p)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let rules = words(rules_path(Role::Curator));
    let curate = words(plugin_dir().join("skills/curate/SKILL.md"));
    for gone in [
        "Read every note",
        "reads the whole pile",
        "the whole pile is",
    ] {
        assert!(!rules.contains(gone), "the curator's rules say {gone:?}");
        assert!(!curate.contains(gone), "the curate skill says {gone:?}");
    }
    for part in [
        "you never read them all",
        "`curated/INDEX.md`, whole",
        "at most 100 KB",
        "A lesson note is new while no file under `curated/` names it",
        "at most 100 KB of them in a cycle",
        "at most 200 KB together",
        "A pattern spread over several old notes",
        "what you did not read",
    ] {
        assert!(rules.contains(part), "the curator's rules lack {part:?}");
    }
    for part in [
        "A cycle does not read every kept note",
        "what it did not read",
    ] {
        assert!(curate.contains(part), "the curate skill lacks {part:?}");
    }
}

/// The new lesson notes as the one fenced shell command of the curator's rules lists them, run in
/// `knowledge`.
#[cfg(unix)]
fn listed(knowledge: &std::path::Path) -> Vec<String> {
    let rules = include_str!("../roles/curator/rules.md");
    let (_, rest) = rules
        .split_once("```sh\n")
        .expect("the curator's rules give no command for the new notes");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(rest.split_once("```").unwrap().0)
        .current_dir(knowledge)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[cfg(unix)]
fn put(knowledge: &std::path::Path, rel: &str, text: &str) {
    let path = knowledge.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[cfg(unix)]
#[test]
fn the_rules_command_lists_the_lesson_notes_no_curated_note_names() {
    let knowledge = tempfile::tempdir().unwrap();
    let put = |rel: &str, text: &str| put(knowledge.path(), rel, text);
    // Named by a curated note, in a `sources:` line or by an older path: old.
    put("raw/2026-01-01-named-here.md", "x");
    put("raw/archive/2026-01-02-named-archived.md", "x");
    put("raw/2026-01-03-same-topic.md", "x");
    put(
        "curated/a-pattern.md",
        "When: x (since 2026-01-03)\n\n- raw/archive/2026-01-02-named-archived.md\n\n### e1\n\n\
         sources: 2026-01-01-named-here.md, 2026-01-03-same-topic.md\n",
    );
    put("curated/INDEX.md", "- x: `curated/a-pattern.md`\n");
    // Named by none: new, in either folder. A second note of a named topic and day is its own.
    put("raw/2026-01-03-same-topic-2.md", "x");
    put("raw/2026-01-04-not-read.md", "x");
    put("raw/archive/2026-01-05-not-read-either.md", "x");
    put("raw/2026-01-06-check-the-lesson-use.md", "x");
    // Not lesson notes.
    put("raw/2026-01-07-lesson-use.md", "x");
    put("raw/archive/2026-01-07-lesson-use-2.md", "x");
    put("raw/2026-01-08-form-landed.md", "x");

    assert_eq!(
        listed(knowledge.path()),
        [
            "2026-01-06-check-the-lesson-use.md",
            "2026-01-05-not-read-either.md",
            "2026-01-04-not-read.md",
            "2026-01-03-same-topic-2.md",
        ]
    );
}

#[cfg(unix)]
#[test]
fn with_no_curated_note_yet_every_lesson_note_is_new() {
    let knowledge = tempfile::tempdir().unwrap();
    put(knowledge.path(), "raw/2026-01-01-first.md", "x");
    assert_eq!(listed(knowledge.path()), ["2026-01-01-first.md"]);
}
