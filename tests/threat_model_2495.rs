//! Issue 2495: the threat model `docs/threat-model.md` is linked from README.md, names every role
//! folder that has a settings file in its part 2, and names every line and step id of
//! `src/lines.rs` in its part 3. The role folders and the ids are read from the tree, so a role
//! or an id added later fails here until the document names it.
// source-scan: yes

use std::path::{Path, PathBuf};

const DOC: &str = "docs/threat-model.md";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The text of the part whose heading starts `## <n>.`, up to the next `## ` heading.
fn part(doc: &str, n: u32) -> String {
    let head = format!("## {n}.");
    let mut out = String::new();
    let mut inside = false;
    for line in doc.lines() {
        if line.starts_with("## ") {
            inside = line.starts_with(&head);
            continue;
        }
        if inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    assert!(
        !out.trim().is_empty(),
        "{DOC} has no part `{head}` with text under it"
    );
    out
}

/// Whether `id` stands in `text` as a whole id: `L-K1` is not found in `L-K12`.
fn names_id(text: &str, id: &str) -> bool {
    text.match_indices(id).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + id.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && !after.is_some_and(|c| c.is_ascii_digit())
    })
}

/// Every id of the `ids!` block of `src/lines.rs`, as the documents write it (`L-K3`, `S-21`).
fn line_ids() -> Vec<String> {
    let src = read("src/lines.rs");
    let start = src
        .find("ids! {")
        .expect("src/lines.rs has its `ids! {` block");
    let block = &src[start..];
    let block = &block[..block.find("\n}").expect("the `ids!` block ends")];
    let mut ids = Vec::new();
    for line in block.lines().skip(1) {
        let Some((_, rhs)) = line.split_once('=') else {
            continue;
        };
        let mut words = rhs.trim().trim_end_matches(',').split_whitespace();
        let (Some(series), Some(n), None) = (words.next(), words.next(), words.next()) else {
            panic!("an id line of src/lines.rs not read: {line:?}");
        };
        let prefix = match series {
            "Kept" => "L-K",
            "New" => "L-N",
            "Step" => "S-",
            other => panic!("a series src/lines.rs has and this test does not know: {other}"),
        };
        let n: u32 = n
            .parse()
            .unwrap_or_else(|_| panic!("not a number: {line:?}"));
        ids.push(format!("{prefix}{n}"));
    }
    assert!(
        ids.len() > 40,
        "too few ids read from src/lines.rs: {ids:?}"
    );
    ids
}

/// The folders under roles/ that hold a settings.json.
fn role_folders() -> Vec<String> {
    let mut roles: Vec<String> = std::fs::read_dir(root().join("roles"))
        .expect("roles/ is there")
        .map(|e| e.expect("an entry of roles/").path())
        .filter(|p| p.join("settings.json").is_file())
        .map(|p| file_name(&p))
        .collect();
    roles.sort();
    assert!(!roles.is_empty(), "no role folder with a settings.json");
    roles
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .expect("a named entry")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn the_readme_links_the_threat_model() {
    let readme = read("README.md");
    assert!(
        readme.contains(&format!("]({DOC})")),
        "README.md has no Markdown link to {DOC}"
    );
    assert!(root().join(DOC).is_file(), "{DOC} is not there");
}

#[test]
fn part_2_names_every_role_folder_with_a_settings_file() {
    let doc = read(DOC);
    let roles = part(&doc, 2);
    let missing: Vec<String> = role_folders()
        .into_iter()
        .map(|r| format!("roles/{r}/settings.json"))
        .filter(|path| !roles.contains(path.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "part 2 of {DOC} does not name: {missing:?}"
    );
}

#[test]
fn part_3_names_every_line_and_step_of_the_registry() {
    let doc = read(DOC);
    let boundaries = part(&doc, 3);
    let missing: Vec<String> = line_ids()
        .into_iter()
        .filter(|id| !names_id(&boundaries, id))
        .collect();
    assert!(
        missing.is_empty(),
        "part 3 of {DOC} does not name these ids of src/lines.rs: {missing:?}"
    );
}

#[test]
fn a_whole_id_is_not_found_inside_a_longer_one() {
    assert!(names_id("held (L-K1).", "L-K1"));
    assert!(!names_id("held (L-K12).", "L-K1"));
    assert!(!names_id("S-21", "S-2"));
    assert!(names_id("S-2, S-21", "S-2"));
}
