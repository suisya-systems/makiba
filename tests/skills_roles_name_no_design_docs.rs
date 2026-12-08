//! Issue 1135: the text agents read (every file under `skills/` and `roles/`) names no design
//! document; it states the rule or names the code that holds it.

use makiba::daemon::ready::RULE_TEXT;
use std::fs;
use std::path::{Path, PathBuf};

/// Put together here, so that tests/docs_design_stops_growing.rs does not count this test, which
/// reads no design document, as a reading site.
const FOLDER: &str = concat!("docs/", "design");

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The file's text with every run of white space as one space.
fn text(rel: &str) -> String {
    let whole = fs::read_to_string(root().join(rel)).unwrap();
    whole.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn no_skill_or_role_file_names_a_design_document() {
    let mut named = Vec::new();
    for top in ["skills", "roles"] {
        let mut found = Vec::new();
        files(&root().join(top), &mut found);
        assert!(!found.is_empty(), "no file under {top}/");
        for file in found {
            let whole = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
            for (n, line) in whole.lines().enumerate() {
                if line.contains(FOLDER) {
                    let rel = file.strip_prefix(root()).unwrap().display();
                    named.push(format!("{rel}:{}", n + 1));
                }
            }
        }
    }
    named.sort();
    assert!(
        named.is_empty(),
        "state the rule or name the code instead of {FOLDER}:\n{}",
        named.join("\n")
    );
}

#[test]
fn the_pull_request_skill_quotes_the_readiness_rule() {
    let skill = text("skills/pull-request/SKILL.md");
    assert!(
        skill.contains(RULE_TEXT),
        "skills/pull-request/SKILL.md does not quote ready::RULE_TEXT: {RULE_TEXT}"
    );
}

#[test]
fn the_roles_say_where_the_lines_are() {
    for rel in ["roles/README.md", "roles/secretary/rules.md"] {
        assert!(
            text(rel).contains("src/lines.rs"),
            "{rel} does not name src/lines.rs"
        );
    }
}
