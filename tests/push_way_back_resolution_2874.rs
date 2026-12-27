//! Issue 2874: the push's way back that merges the base a second time can lose what the first
//! merge, or a commit after it, kept. A file that ends as it was at the last push is unchanged in
//! the rebuilt commit, so git takes the base's version with no conflict. The refusal therefore
//! names the commit to compare with.

use makiba::daemon::tracked_files::{Ledger, dir, push_refusal};
use std::path::Path;
use std::process::Command;

const BRANCH: &str = "makiba/t";

/// A git call in `at` that must exit `code`: its standard output.
fn git(at: &Path, args: &[&str], code: i32) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(at)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Commits `files` in `repo`: the commit.
fn commit(repo: &Path, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        std::fs::write(repo.join(path), content).unwrap();
    }
    git(repo, &["add", "-A"], 0);
    git(repo, &["commit", "-q", "-m", "c"], 0);
    git(repo, &["rev-parse", "HEAD"], 0)
}

#[test]
fn the_way_back_that_merges_again_names_the_commit_to_compare_with() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let hooks = temp.path().join("git-hooks");
    for d in [&repo, &dir(&hooks, "t")] {
        std::fs::create_dir_all(d).unwrap();
    }
    git(&repo, &["init", "-q", "-b", "main"], 0);
    commit(
        &repo,
        &[
            ("kept.txt", "old\n"),
            ("gone.txt", "old too\n"),
            ("back.txt", "old as well\n"),
            ("conf.txt", "conf\n"),
        ],
    );
    git(&repo, &["switch", "-q", "-c", BRANCH], 0);
    let pushed = commit(&repo, &[("mine.txt", "mine\n")]);
    let origin = format!("refs/remotes/origin/{BRANCH}");
    git(&repo, &["update-ref", &origin, &pushed], 0);
    commit(
        &repo,
        &[
            ("kept.txt", "mine\n"),
            ("gone.txt", "mine too\n"),
            ("conf.txt", "conf mine\n"),
        ],
    );
    git(&repo, &["switch", "-q", "main"], 0);
    std::fs::remove_file(repo.join("gone.txt")).unwrap();
    let base = commit(
        &repo,
        &[
            ("kept.txt", "main\n"),
            ("back.txt", "main as well\n"),
            ("conf.txt", "conf main\n"),
        ],
    );
    git(&repo, &["switch", "-q", BRANCH], 0);
    // Three files conflict; the resolution of two is what the branch held when it was pushed. A
    // commit after the merge takes the base's change of a fourth back, which had merged cleanly.
    git(&repo, &["merge", "-q", &base], 1);
    let kept = [
        ("kept.txt", "old\n"),
        ("gone.txt", "old too\n"),
        ("back.txt", "old as well\n"),
    ];
    commit(&repo, &[kept[0], kept[1], ("conf.txt", "conf both\n")]);
    let merged = std::fs::read_to_string(repo.join("back.txt")).unwrap();
    assert_eq!(merged, "main as well\n");
    let head = commit(&repo, &[kept[2]]);

    // No call of the run is on record, so what its commits hold is refused.
    let ledger = Ledger::default();
    let why = push_refusal(&hooks, &repo, "t", BRANCH, &base, &head, &ledger)
        .unwrap()
        .expect("content no file tool wrote is refused");
    let compare = format!(
        "merge the base again after that commit, then read `git diff {head} HEAD`: make each file \
         it shows as it was in {head}, with the Write tool (or remove it), and commit, until it \
         shows only what you left out on purpose and what the base changed since"
    );
    assert!(why.contains(&compare), "{why}");

    // The way back as it is worded: the second merge takes the base's side of the three files
    // without a conflict, and the named comparison of the commits shows it until they are
    // written and committed again.
    git(&repo, &["reset", "-q", "--soft", &origin], 0);
    git(&repo, &["commit", "-q", "-m", "again"], 0);
    git(&repo, &["merge", "-q", &base], 1);
    assert_eq!(
        git(&repo, &["diff", "--name-only", "--diff-filter=U"], 0),
        "conf.txt",
        "only the other file conflicts again"
    );
    commit(&repo, &[("conf.txt", "conf both\n")]);
    let lost = std::fs::read_to_string(repo.join("kept.txt")).unwrap();
    assert_eq!(lost, "main\n", "the earlier resolution is gone");
    assert!(!repo.join("gone.txt").exists());
    let compared = || git(&repo, &["diff", "--name-only", &head, "HEAD"], 0);
    assert_eq!(compared(), "back.txt\ngone.txt\nkept.txt");
    for (path, content) in kept {
        std::fs::write(repo.join(path), content).unwrap();
    }
    let shown = "back.txt\ngone.txt\nkept.txt";
    assert_eq!(compared(), shown, "not committed yet");
    commit(&repo, &kept);
    assert_eq!(compared(), "");
    git(&repo, &["merge-base", "--is-ancestor", &base, "HEAD"], 0);
}
