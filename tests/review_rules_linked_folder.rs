//! Issue 1044: the path rules a review's reader is given (Issue 1010) follow a link under
//! `.claude/rules/` to a folder inside the repository, as Claude Code does (read in 2.1.337): the
//! rules of a linked folder are given under their path through the link, a link inside a linked
//! folder is resolved where it lies, a cycle of links ends, a rule reached twice is given once, a
//! link out of the repository is still left out, and a link target is read as a path, not as a
//! pathspec. A rule under a linked folder is scoped by its `paths` as any other.

use makiba::daemon::review_rules::for_change;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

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

fn link(repo: &Path, name: &str, target: &str) {
    let p = repo.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    symlink(target, p).unwrap();
}

/// Commit everything in `repo` and return the commit's id.
fn commit(repo: &Path) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    String::from_utf8(git(repo, &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_string()
}

fn rule(mark: &str) -> String {
    format!("# rule\n\n{mark}: a rule.\n")
}

/// A base whose rules folder holds a folder link, a cycle, a link to a folder already walked, a
/// file link to a rule already listed, links out of the repository and a link to a folder whose
/// name reads as pathspec magic.
#[test]
fn a_linked_rule_folder_inside_the_repository_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let abs = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo = repo.as_path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "file.txt", "first\n");

    // A folder link (its name has no `.md`) to a folder of the repository.
    link(repo, ".claude/rules/shared", "../../shared-rules");
    write(
        repo,
        "shared-rules/a.md",
        "---\npaths: \"docs/**\"\n---\n\nMARK-A1: docs.\n",
    );
    write(repo, "shared-rules/sub/b.md", &rule("MARK-B1"));
    // A file link inside the linked folder, resolved from where it lies.
    link(repo, "shared-rules/c.md", "../other/c-rule.md");
    write(repo, "other/c-rule.md", &rule("MARK-C1"));
    // Cycles: the linked folder itself, and the rules folder.
    link(repo, "shared-rules/loop", ".");
    link(repo, "shared-rules/up", "../.claude/rules");

    // A rule of the rules folder, a link to its folder and a file link to it.
    write(repo, ".claude/rules/real/r.md", &rule("MARK-R1"));
    link(repo, ".claude/rules/alias", "real");
    link(repo, ".claude/rules/dup.md", "real/r.md");

    // Links out of the repository, each to a folder holding a rule.
    write(dir.path(), "outside/o.md", &rule("MARK-OUT1"));
    link(repo, ".claude/rules/out", "../../../outside");
    write(abs.path(), "x.md", &rule("MARK-ABS1"));
    link(repo, ".claude/rules/abs", abs.path().to_str().unwrap());

    // A folder whose name is pathspec magic for `g1`.
    write(repo, ":(top)g1/x.md", &rule("MARK-G1"));
    write(repo, "g1/y.md", &rule("MARK-SIB1"));
    link(repo, ".claude/rules/pm", "../../:(top)g1");

    let base = commit(repo);
    let changed = vec!["docs/page.md".to_string()];
    let r = for_change(&repo.join(".git"), repo, &base, &changed)
        .unwrap()
        .expect("no rule given");

    for mark in ["MARK-A1", "MARK-B1", "MARK-C1", "MARK-R1", "MARK-G1"] {
        assert_eq!(
            r.matches(mark).count(),
            1,
            "{mark} is not given exactly once: {r}"
        );
    }
    for heading in [
        "## .claude/rules/shared/a.md\n",
        "## .claude/rules/shared/sub/b.md\n",
        "## .claude/rules/shared/c.md\n",
    ] {
        assert!(
            r.contains(heading),
            "a rule of the linked folder is not shown by its path through the link ({heading:?}): {r}"
        );
    }
    for mark in ["MARK-OUT1", "MARK-ABS1", "MARK-SIB1"] {
        assert!(!r.contains(mark), "{mark} is given: {r}");
    }
}

/// A rule under a linked folder applies by its `paths` as any other rule.
#[test]
fn a_rule_under_a_linked_folder_is_scoped_by_its_paths() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "file.txt", "first\n");
    link(repo, ".claude/rules/l", "../../lr");
    write(
        repo,
        "lr/t.md",
        "---\npaths: \"tools/**\"\n---\n\nMARK-T1: tools.\n",
    );
    let base = commit(repo);

    let none = for_change(
        &repo.join(".git"),
        repo,
        &base,
        &["docs/page.md".to_string()],
    )
    .unwrap();
    assert!(none.is_none(), "a rule for other files is given: {none:?}");

    let r = for_change(&repo.join(".git"), repo, &base, &["tools/x.py".to_string()])
        .unwrap()
        .expect("the rule of the linked folder is not given");
    assert!(
        r.contains("## .claude/rules/l/t.md\n") && r.contains("MARK-T1"),
        "the rule of the linked folder is not given: {r}"
    );
}
