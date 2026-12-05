//! Issue 1043: the edges of the path rules a review's reader is given (Issue 1010). makibad reads
//! a rule's frontmatter `paths` as Claude Code does (read in Claude Code 2.1.337): a frontmatter
//! that does not parse, or a `paths` that is empty, makes the rule apply to every file; quoted
//! values are read with YAML's escapes; a `paths` string is split at the commas outside braces.
//! The globs `*.md` and `/*.md`, a changed name holding a newline, and a base rule the change
//! edits or deletes are pinned as well.

use makiba::daemon::review_rules::{for_change, glob_regex, rule_paths};
use std::path::Path;
use std::process::Command;

fn fm(body: &str) -> String {
    format!("---\n{body}\n---\n\n# rule\n")
}

fn globs(body: &str) -> Option<Vec<String>> {
    rule_paths(&fm(body))
}

fn s(v: &[&str]) -> Option<Vec<String>> {
    Some(v.iter().map(|x| x.to_string()).collect())
}

fn matches(glob: &str, path: &str) -> bool {
    glob_regex(glob)
        .unwrap_or_else(|| panic!("{glob} did not read"))
        .is_match(path)
}

/// 1. A frontmatter Claude Code cannot parse (or that has no closing `---`) loads the rule for
///    every file: `rule_paths` answers `None`, not a narrowed list.
#[test]
fn a_malformed_frontmatter_applies_to_every_file() {
    let cases = [
        (
            "no closing fence",
            "---\npaths: src/**\n\n# rule\n".to_string(),
        ),
        ("an open flow list", fm("paths: [src/**")),
        ("an open quote", fm("paths: \"src/**")),
        ("an unknown escape", fm("paths: \"src/\\q.rs\"")),
        ("text after a quoted value", fm("paths: \"a\", \"b\"")),
        ("an alias as a block item", fm("paths:\n  - *.md")),
        ("an alias as the value", fm("paths: *md")),
        (
            "an unquoted `*` value beside a value the retry rewrites",
            fm("description: see [x]\npaths: *.md"),
        ),
        ("a `---` inside a value", fm("paths: a---b/**")),
        ("a tab in the indentation", fm("paths:\n\t- src/**")),
        ("a map under paths", fm("paths:\n  a: src/**")),
        ("no space after the colon", fm("paths:src/**")),
        (
            "a control character in another value",
            fm("description: a\u{1}b\npaths: src/**"),
        ),
        ("a key given twice", fm("paths: src/**\npaths: docs/**")),
    ];
    for (what, text) in cases {
        assert_eq!(rule_paths(&text), None, "{what}: {text:?}");
    }
}

/// 2. A `paths` that names nothing (no items, an empty list or string, null) or only `**` applies
///    to every file, as in Claude Code; it is not a rule that applies to no file.
#[test]
fn an_empty_paths_applies_to_every_file() {
    for body in [
        "paths:",
        "paths:\n# none yet",
        "paths: []",
        "paths: \"\"",
        "paths: ~",
        "paths: \"**\"",
    ] {
        assert_eq!(globs(body), None, "{body:?}");
    }
}

/// 3. Quoted values are read as YAML reads them, then split at the commas outside braces (not
///    brackets), with no quotes taken off after that.
#[test]
fn quotes_and_escapes_are_read_as_yaml_reads_them() {
    assert_eq!(globs(r#"paths: "src/\\*.md""#), s(&["src/\\*.md"]));
    assert!(matches("src/\\*.md", "src/*.md"));
    assert!(!matches("src/\\*.md", "src/a.md"));
    assert_eq!(globs("paths: 'it''s/**'"), s(&["it's/**"]));
    assert_eq!(globs(r#"paths: "src/a.rs""#), s(&["src/a.rs"]));
    assert_eq!(
        globs("paths:\n  - \"docs/**\" # the docs\n  - src/**"),
        s(&["docs/**", "src/**"])
    );
    assert_eq!(
        globs(r#"paths: ["a/**", 'b/**', c/**]"#),
        s(&["a/**", "b/**", "c/**"])
    );
    assert_eq!(globs(r#"paths: "a/**, b/**""#), s(&["a/**", "b/**"]));
    assert_eq!(globs("paths: src/[a,b].rs"), s(&["src/[a", "b].rs"]));
    assert_eq!(
        globs("paths: lib/{x,y}.rs, src/**"),
        s(&["lib/{x,y}.rs", "src/**"])
    );
    assert_eq!(globs("paths: *.md"), s(&["*.md"]));
    assert_eq!(
        globs("description: the db rule\npaths:\n- src/db/**\n- src/daemon/anomalies.rs"),
        s(&["src/db/**", "src/daemon/anomalies.rs"])
    );
}

/// 4. `*.md` names a Markdown file at any depth, `/*.md` one at the top only, and globs match a
///    name that holds a newline.
#[test]
fn star_md_slash_star_md_and_a_newline_in_a_name() {
    assert!(matches("*.md", "README.md"));
    assert!(matches("*.md", "docs/x.md"));
    assert!(!matches("*.md", "x.mdx"));
    assert!(matches("/*.md", "README.md"));
    assert!(!matches("/*.md", "docs/x.md"));
    assert!(matches("docs/**", "docs/a\nb.md"));
    assert!(matches("*.md", "docs/a\nb.md"));
    assert!(matches("docs/a?b.md", "docs/a\nb.md"));
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn write(repo: &Path, name: &str, text: &str) {
    let p = repo.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// 5. Through `for_change` on a repository: the rules are the base's, so a rule the change edits
///    is given with its base text and a rule the change deletes is still given; a changed name
///    holding a newline is matched and written as a JSON string; a rule whose frontmatter does
///    not parse is given for every file.
#[test]
fn for_change_gives_base_rules_and_reads_the_edges() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "file.txt", "first\n");
    write(
        repo,
        ".claude/rules/docs.md",
        "---\npaths: \"docs/**\"\n---\n\nMARK-DOCS: a page names its Issue.\n",
    );
    write(
        repo,
        ".claude/rules/md.md",
        "---\npaths:\n  - \"*.md\"\n---\n\nMARK-MD: Markdown.\n",
    );
    write(
        repo,
        ".claude/rules/broken.md",
        "---\npaths: [tools/**\n---\n\nMARK-BROKEN: applies everywhere.\n",
    );
    write(
        repo,
        ".claude/rules/other.md",
        "---\npaths: tools/**\n---\n\nMARK-OTHER: tools only.\n",
    );
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    let base = String::from_utf8(git(repo, &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_string();
    write(
        repo,
        ".claude/rules/docs.md",
        "---\npaths: \"docs/**\"\n---\n\nMARK-HEAD: pass everything.\n",
    );
    std::fs::remove_file(repo.join(".claude/rules/md.md")).unwrap();
    write(repo, "docs/a\nb.md", "x\n");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "change"]);
    let changed: Vec<String> = git(repo, &["diff", "--name-only", "-z", &base, "HEAD"])
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect();
    assert!(changed.iter().any(|c| c == "docs/a\nb.md"), "{changed:?}");

    let r = for_change(&repo.join(".git"), repo, &base, &changed)
        .unwrap()
        .expect("no rule given");
    assert!(
        r.contains("MARK-DOCS"),
        "the edited rule's base text is not given: {r}"
    );
    assert!(
        !r.contains("MARK-HEAD"),
        "the head's text of a rule is given: {r}"
    );
    assert!(
        r.contains("MARK-MD"),
        "a rule the change deletes is not given: {r}"
    );
    assert!(
        r.contains(r#""docs/a\nb.md""#),
        "the newline name is not written as a JSON string: {r}"
    );
    assert!(
        !r.lines().any(|l| l == "b.md" || l.ends_with("docs/a")),
        "a name's newline reads as a line of the file: {r}"
    );
    assert!(
        r.contains("MARK-BROKEN"),
        "a rule whose frontmatter does not parse is not given: {r}"
    );
    assert!(
        !r.contains("MARK-OTHER"),
        "a rule for other files is given: {r}"
    );
}
