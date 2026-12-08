//! `docs/design` stops growing while its move out waits (Issue 1632): no new test reads it, and no
//! brief, skill or role asks for a document update there.
//!
//! The finder is a text scan. It counts a quoted path into `docs/design` and the split forms, so a
//! message that only names a document inside a sentence is not counted. A path put together from
//! variables is not seen.

use std::fs;
use std::path::{Path, PathBuf};

/// The reading sites there were when the freeze began, by file. A file may lose sites, never gain.
const FROZEN: &[(&str, usize)] = &[
    // A unit test's fixture in a folder of its own, not a read of the documents.
    ("src/daemon/door.rs", 5),
    ("tests/belt.rs", 1),
    ("tests/belt_read.rs", 1),
    ("tests/candidates_read.rs", 2),
    ("tests/cli_secretary.rs", 2),
    ("tests/commit_flag_git_side.rs", 1),
    ("tests/conveyor_skill.rs", 2),
    ("tests/cut_signals_stated.rs", 1),
    ("tests/design_first_push.rs", 1),
    ("tests/no_terminal_tools.rs", 1),
    ("tests/notes_pass.rs", 3),
    ("tests/premise_check_rule.rs", 1),
    ("tests/pull_request_skill_hold.rs", 1),
    ("tests/read_surface.rs", 2),
    ("tests/recut_after_pr_rule.rs", 1),
    ("tests/review_design_note.rs", 2),
    ("tests/review_design_note_paths.rs", 2),
    ("tests/role_settings.rs", 2),
    ("tests/screen_words_1060.rs", 1),
    ("tests/screen_words_1192.rs", 1),
    ("tests/screen_words_566.rs", 2),
    ("tests/screen_words_712.rs", 1),
    ("tests/screen_words_938.rs", 1),
    ("tests/secret_scan.rs", 1),
    ("tests/self_hosting_ledger_stages.rs", 1),
    ("tests/spec_matches_code.rs", 2),
    ("tests/sql_names_spec.rs", 1),
    ("tests/test_check_incidents.py", 2),
];

/// This file, which holds samples of what it looks for.
const SELF: &str = "tests/docs_design_stops_growing.rs";

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn sites(text: &str) -> usize {
    let quoted = text
        .match_indices("docs/design")
        .filter(|(at, _)| {
            text[..*at]
                .trim_end_matches(['.', '/'])
                .ends_with(['"', '\''])
        })
        .count();
    let packed: String = text.split_whitespace().collect();
    quoted
        + packed.matches(r#"join("docs").join("design"#).count()
        + packed.matches(r#""docs"/"design"#).count()
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path
            .extension()
            .is_some_and(|e| e == "rs" || e == "py" || e == "sh")
        {
            out.push(path);
        }
    }
}

#[test]
fn the_finder_sees_a_read_and_not_a_mention() {
    for read in [
        r#"include_str!("../docs/design/spec.md")"#,
        r#"read("docs/design/screen.md")"#,
        r#"concat!(env!("CARGO_MANIFEST_DIR"), "/docs/design/spec.md")"#,
        r#"ROOT / 'docs/design/incidents.md'"#,
        "root\n    .join(\"docs\")\n    .join(\"design\")",
        r#"ROOT / "docs" / "design""#,
    ] {
        assert_eq!(sites(read), 1, "not seen: {read}");
    }
    for mention in [
        "//! The shapes of `docs/design/spec.md` section 12.",
        r#""refused (line L-K3 in docs/design/lines.md)""#,
        r#"root.join("docs").join(task)"#,
        r#"read("docs/installing.md")"#,
    ] {
        assert_eq!(sites(mention), 0, "counted: {mention}");
    }
}

#[test]
fn no_new_test_reads_the_design_documents() {
    let mut files = Vec::new();
    sources(&root().join("tests"), &mut files);
    sources(&root().join("src"), &mut files);
    let mut new = Vec::new();
    for file in files {
        let name = file.strip_prefix(root()).unwrap().to_str().unwrap();
        if name == SELF {
            continue;
        }
        let found = sites(&fs::read_to_string(&file).unwrap());
        let frozen = FROZEN.iter().find(|(f, _)| *f == name).map_or(0, |f| f.1);
        if found > frozen {
            new.push(format!("{name}: {found} reading sites, {frozen} allowed"));
        }
    }
    new.sort();
    assert!(
        new.is_empty(),
        "docs/design stops growing (Issue 1632): a new test does not read it; assert against the \
         code instead\n{}",
        new.join("\n")
    );
}

fn text(rel: &str) -> String {
    let whole = fs::read_to_string(root().join(rel)).unwrap();
    whole.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_secretary_is_told_to_ask_for_no_update_there() {
    for (skill, what) in [
        ("skills/delegate/SKILL.md", "A brief for a task"),
        ("skills/conveyor/SKILL.md", "A brief head of a range"),
    ] {
        let told = format!(
            "{what} in this repository (makiba) asks for no update of a design document that \
             `tests/docs_design_stops_growing.rs` freezes"
        );
        assert!(text(skill).contains(&told), "{skill} lacks: {told}");
    }
}

#[test]
fn the_path_rule_asks_for_no_prose_there() {
    let rule = text(".claude/rules/sqlite-state-db-changes.md");
    assert!(
        !rule.contains("is described in prose, in a paragraph of the section 5 subsection"),
        "the rule still asks for a paragraph in docs/design/spec.md"
    );
    assert!(
        rule.contains("A migration after v9 gets no new text under `docs/design`"),
        "the rule does not say where a later migration is described"
    );
}
