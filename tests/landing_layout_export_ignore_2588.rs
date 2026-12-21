//! Issue 2588: the line the landing notice names to lay out the base and the declared files
//! (`daemon::landing::layout_command`) fails loudly when `git archive` leaves a declared file out
//! (`export-ignore`) or changes its bytes (`export-subst`), and succeeds in an ordinary repository.

use makiba::daemon::landing::layout_command;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

/// A repository with `attrs` as its .gitattributes, committing `tests/a.txt` and `s.txt`; the
/// exit code of the layout line for those two files and what the folder then holds.
fn lay(attrs: &str) -> (bool, bool) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let tmp = dir.path().join("tmp");
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("tests/a.txt"), "test\n").unwrap();
    std::fs::write(repo.join("s.txt"), "v $Format:%h$\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), attrs).unwrap();
    git(&repo, &["add", "tests/a.txt", "s.txt", ".gitattributes"]);
    git(&repo, &["commit", "-q", "-m", "c"]);
    let line = layout_command(
        "x",
        "HEAD",
        "HEAD",
        &["tests/a.txt".to_string(), "s.txt".to_string()],
    );
    let out = Command::new("bash")
        .args(["-c", &line])
        .current_dir(&repo)
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();
    (out.status.success(), tmp.join("at-x/tests/a.txt").exists())
}

/// A repository with a declared file whose name holds `$` and a quote; the line is run twice.
#[test]
fn an_odd_name_is_compared_as_it_is_and_a_second_run_fails() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let tmp = dir.path().join("tmp");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    let odd = "a$b'c.txt";
    std::fs::write(repo.join(odd), "x\n").unwrap();
    git(&repo, &["add", odd]);
    git(&repo, &["commit", "-q", "-m", "c"]);
    let line = layout_command("x", "HEAD", "HEAD", &[odd.to_string()]);
    let run = || {
        Command::new("bash")
            .args(["-c", &line])
            .current_dir(&repo)
            .env("TMPDIR", &tmp)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(run());
    assert!(!run(), "a folder that is there already is not reused");
}

/// A declared folder is laid out and compared file by file; with `export-ignore` on it the line
/// fails.
#[test]
fn a_declared_folder_is_compared_by_its_files() {
    for (attrs, want) in [("*.rs text\n", true), ("tests export-ignore\n", false)] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let tmp = dir.path().join("tmp");
        std::fs::create_dir_all(repo.join("tests/sub")).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("tests/a.txt"), "a\n").unwrap();
        std::fs::write(repo.join("tests/sub/b.txt"), "b\n").unwrap();
        std::fs::write(repo.join(".gitattributes"), attrs).unwrap();
        git(
            &repo,
            &["add", "tests/a.txt", "tests/sub/b.txt", ".gitattributes"],
        );
        git(&repo, &["commit", "-q", "-m", "c"]);
        let line = layout_command("x", "HEAD", "HEAD", &["tests".to_string()]);
        let ok = Command::new("bash")
            .args(["-c", &line])
            .current_dir(&repo)
            .env("TMPDIR", &tmp)
            .output()
            .unwrap()
            .status
            .success();
        assert_eq!(ok, want, "{attrs:?}");
    }
}

#[test]
fn an_ordinary_repository_is_laid_out() {
    assert_eq!(lay("*.rs text\n"), (true, true));
}

#[test]
fn an_export_ignored_declared_file_fails_the_line() {
    let (ok, _) = lay("tests export-ignore\n");
    assert!(!ok);
}

#[test]
fn an_export_subst_declared_file_fails_the_line() {
    let (ok, _) = lay("s.txt export-subst\n");
    assert!(!ok);
}
