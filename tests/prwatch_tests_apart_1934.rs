//! Issue 1934: the unit tests of src/daemon/prwatch.rs live in src/daemon/prwatch/tests.rs, so
//! that the merge gate judges an edit of them apart from the production code. prwatch.rs holds
//! one test attribute only, the one over `mod tests;`; an inline test module body, or a test-only
//! wrapper among the production code, makes this check fail.

use std::path::Path;

/// Whether the outer attribute that begins `line` (trimmed) holds the word `test`: `#[test]`,
/// `#[cfg(test)]`, `#[cfg(all(test, ..))]`, `#[tokio::test]` and the like.
fn test_attribute(line: &str) -> bool {
    let Some(inner) = line.strip_prefix("#[") else {
        return false;
    };
    // A string literal is no part of the predicate (`feature = "latest"`).
    let bare: String = inner.split('"').step_by(2).collect();
    bare.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|w| w == "test" || w.ends_with("test") && !w.contains('_'))
}

/// The 1-based lines of `text` that carry a test attribute, other than one whose next line that
/// is not an attribute or a comment is exactly `mod tests;`.
fn stray_test_attributes(text: &str) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if !test_attribute(l) {
            continue;
        }
        let item = lines[i + 1..]
            .iter()
            .find(|n| !(n.starts_with("#[") || n.starts_with("//") || n.is_empty()));
        if item != Some(&"mod tests;") {
            out.push(i + 1);
        }
    }
    out
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn prwatch_keeps_its_unit_tests_in_a_file_of_their_own() {
    let text = std::fs::read_to_string(root().join("src/daemon/prwatch.rs")).unwrap();
    let stray = stray_test_attributes(&text);
    assert!(
        stray.is_empty(),
        "src/daemon/prwatch.rs holds test items outside `mod tests;` (Issue 1934), at lines \
         {stray:?}: move them into src/daemon/prwatch/tests.rs"
    );
    assert!(
        text.lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .windows(2)
            .any(|w| w == ["#[cfg(test)]", "mod tests;"]),
        "src/daemon/prwatch.rs names its tests file with `#[cfg(test)] mod tests;`"
    );
    assert!(
        root().join("src/daemon/prwatch/tests.rs").is_file(),
        "src/daemon/prwatch/tests.rs holds prwatch's unit tests"
    );
}

#[test]
fn an_inline_test_module_put_back_is_found() {
    let text = std::fs::read_to_string(root().join("src/daemon/prwatch.rs")).unwrap();
    let n = text.lines().count();
    // The sample is split so that no scanner of test sources reads it as a module of its own.
    let back = format!(
        "{text}\n#[cfg({})]\nmod tests {{\n    use super::*;\n}}\n",
        "test"
    );
    let stray = stray_test_attributes(&back);
    assert!(
        stray.contains(&(n + 2)),
        "an inline test module at line {} is found: {stray:?}",
        n + 2
    );
    let wrapper = format!("{text}\n#[cfg({})]\nfn apply() {{}}\n", "test");
    assert!(stray_test_attributes(&wrapper).contains(&(n + 2)));
    let other = format!("{text}\n#[tokio::{}]\nasync fn t() {{}}\n", "test");
    assert!(stray_test_attributes(&other).contains(&(n + 2)));
    // The one allowed form: the attribute over `mod tests;`.
    assert!(stray_test_attributes("#[cfg(test)]\nmod tests;\n").is_empty());
    assert!(stray_test_attributes("#[cfg(feature = \"latest\")]\nfn f() {}\n").is_empty());
}
