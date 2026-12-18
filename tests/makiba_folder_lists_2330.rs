//! Issue 2330 (slice A): makibad reads its four lists (`trust-paths`, `check-paths`,
//! `serial-folders`, `acceptance-check`) from `.makiba/` at the base as well as from `.github/`.
//!
//! - Each list read from `.makiba/` gives the same verdicts as from `.github/`.
//! - Where both places hold a list: trust-paths, check-paths and serial-folders are the union; one
//!   place that is there but cannot be read (a line that is not a path, a symlink) closes the list;
//!   two different acceptance check names are refused, and so is an acceptance-check file that is
//!   there but cannot be read, whatever the other place names.
//! - `.makiba/` is a built-in trust boundary and check path, and the everyday-test rule, the
//!   Refactor-Only rule and the readiness rule treat it as they treat `.github/`.
//!
//! Each repository is a local one, git only: no network, no socket, no makibad.

use makiba::daemon::design_approval::{self, touches, trust_list, trust_list_changed};
use makiba::daemon::gate;
use makiba::daemon::landing::{CHECKS, CheckPaths};
use makiba::daemon::ready::RULE_TEXT;
use makiba::daemon::serial::Folders;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The two places a list may live.
const PLACES: [&str; 2] = [".github", ".makiba"];

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One file of a commit: its text, or a symlink to a target.
enum Entry<'a> {
    Text(&'a str),
    Link(&'a str),
}

/// Write `files` in `dir`, commit them and give the commit.
fn commit(dir: &Path, files: &[(&str, Entry)]) -> String {
    for (path, entry) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&dest);
        match entry {
            Entry::Text(t) => std::fs::write(&dest, t).unwrap(),
            Entry::Link(target) => std::os::unix::fs::symlink(target, &dest).unwrap(),
        }
        git(dir, &["add", "--", path]);
    }
    git(dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository whose first commit holds `files` (and a readme): (folder, repository, base).
fn repo(files: &[(&str, Entry)]) -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("r");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    std::fs::write(r.join("README.md"), "r\n").unwrap();
    git(&r, &["add", "README.md"]);
    let base = commit(&r, files);
    (dir, r, base)
}

/// The path of list `name` at `place`.
fn at(place: &str, name: &str) -> String {
    format!("{place}/{name}")
}

/// The other place.
fn other(place: &str) -> &'static str {
    if place == PLACES[0] {
        PLACES[1]
    } else {
        PLACES[0]
    }
}

fn no_test(_: &str) -> bool {
    false
}

// ---- each list, from either place -------------------------------------------------------------

#[test]
fn the_trust_list_gives_the_same_verdicts_from_either_place() {
    for place in PLACES {
        let list = at(place, "trust-paths");
        let tests = [
            (
                "tests/test_other.py",
                Entry::Text("def test_a():\n    assert True\n"),
            ),
            (
                "tests/test_listed.py",
                Entry::Text("def test_b():\n    assert True\n"),
            ),
        ];
        let mut files = vec![(
            list.as_str(),
            Entry::Text("# a comment\nsrc/x.rs\ntests/test_listed.py\n"),
        )];
        files.extend(tests);
        let (_d, r, base) = repo(&files);
        let got = trust_list(&r, &base).unwrap_or_else(|| panic!("{place}: no list"));
        assert!(got.contains(&"src/x.rs".to_string()), "{place}: {got:?}");
        assert!(touches("src/x.rs", &got, &no_test), "{place}");
        assert!(!touches("src/y.rs", &got, &no_test), "{place}");

        let everyday = commit(
            &r,
            &[(
                "tests/test_other.py",
                Entry::Text("def test_a():\n    assert 1\n"),
            )],
        );
        assert!(
            gate::everyday_only(&r, &base, &everyday, &["tests/test_other.py"]),
            "{place}: a test the list does not name is everyday"
        );
        git(&r, &["reset", "-q", "--hard", &base]);
        let listed = commit(
            &r,
            &[(
                "tests/test_listed.py",
                Entry::Text("def test_b():\n    assert 1\n"),
            )],
        );
        assert!(
            !gate::everyday_only(&r, &base, &listed, &["tests/test_listed.py"]),
            "{place}: a test the list names is not everyday"
        );

        // A line that is not a path closes the list.
        let (_d, r, base) = repo(&[
            (list.as_str(), Entry::Text("a*\n")),
            (
                "tests/test_other.py",
                Entry::Text("def test_a():\n    assert True\n"),
            ),
        ]);
        assert_eq!(trust_list(&r, &base), None, "{place}");
        let head = commit(
            &r,
            &[(
                "tests/test_other.py",
                Entry::Text("def test_a():\n    assert 1\n"),
            )],
        );
        assert!(
            !gate::everyday_only(&r, &base, &head, &["tests/test_other.py"]),
            "{place}: no readable list, nothing is everyday"
        );

        // A symlink whose target text is a plain path is not read as a list, alone or beside a
        // readable list in the other place.
        let (_d, r, base) = repo(&[(list.as_str(), Entry::Link("src/x.rs"))]);
        assert_eq!(trust_list(&r, &base), None, "{place}: a symlink alone");
        let beside = at(other(place), "trust-paths");
        let (_d, r, base) = repo(&[
            (list.as_str(), Entry::Link("src/x.rs")),
            (beside.as_str(), Entry::Text("src/y.rs\n")),
        ]);
        assert_eq!(
            trust_list(&r, &base),
            None,
            "{place}: a symlink beside a list"
        );
    }
}

#[test]
fn the_check_paths_give_the_same_verdicts_from_either_place() {
    for place in PLACES {
        let list = at(place, "check-paths");
        let (_d, r, base) = repo(&[(list.as_str(), Entry::Text("# own\ninternal/\n"))]);
        let paths = CheckPaths::at(&r, &base);
        assert!(!paths.unreadable(), "{place}");
        assert!(paths.covers("internal/h.go"), "{place}");
        assert!(!paths.covers("other/x.go"), "{place}");

        let (_d, r, base) = repo(&[(list.as_str(), Entry::Text("a*\n"))]);
        let paths = CheckPaths::at(&r, &base);
        assert!(paths.unreadable(), "{place}");
        assert!(paths.covers("other/x.go"), "{place}");

        let (_d, r, base) = repo(&[(list.as_str(), Entry::Link("internal/"))]);
        assert!(
            CheckPaths::at(&r, &base).covers("other/x.go"),
            "{place}: a symlink"
        );
    }
}

#[test]
fn the_serial_folders_give_the_same_verdicts_from_either_place() {
    for place in PLACES {
        let list = at(place, "serial-folders");
        let (_d, r, base) = repo(&[(list.as_str(), Entry::Text("skills/\n"))]);
        let folders = Folders::at(&r, &base);
        assert!(folders.covers("skills/a.md"), "{place}");
        assert!(!folders.covers("src/a.rs"), "{place}");
        assert_eq!(
            folders.file_of("skills/a.md"),
            Some(list.clone()),
            "{place}"
        );

        let (_d, r, base) = repo(&[(list.as_str(), Entry::Text("a*\n"))]);
        let folders = Folders::at(&r, &base);
        assert!(folders.covers("src/a.rs"), "{place}");
        assert_eq!(folders.file_of("src/a.rs"), Some(list.clone()), "{place}");

        let (_d, r, base) = repo(&[(list.as_str(), Entry::Link("skills/"))]);
        assert!(
            Folders::at(&r, &base).covers("src/a.rs"),
            "{place}: a symlink"
        );
    }
}

#[test]
fn the_acceptance_check_gives_the_same_verdicts_from_either_place() {
    for place in PLACES {
        let file = at(place, "acceptance-check");
        let (_d, r, base) = repo(&[(file.as_str(), Entry::Text("acceptance\n"))]);
        assert_eq!(
            gate::repo_check(&r, &base).unwrap(),
            Some("acceptance".to_string()),
            "{place}"
        );
        assert_eq!(
            gate::repo_check_from(&r, &base).unwrap(),
            Some(("acceptance".to_string(), file.clone())),
            "{place}: the check comes with the file that named it"
        );

        let (_d, r, base) = repo(&[(file.as_str(), Entry::Text("one\ntwo\n"))]);
        assert!(gate::repo_check(&r, &base).is_err(), "{place}: two lines");

        // The round-3 fix: a file there that cannot be read is refused, not read as "no check",
        // and the other place's name does not go through.
        let beside = at(other(place), "acceptance-check");
        let (_d, r, base) = repo(&[
            (file.as_str(), Entry::Link("acceptance")),
            (beside.as_str(), Entry::Text("acceptance\n")),
        ]);
        assert!(
            gate::repo_check(&r, &base).is_err(),
            "{place}: an unreadable file beside a readable one"
        );
        let (_d, r, base) = repo(&[(file.as_str(), Entry::Link("acceptance"))]);
        assert!(
            gate::repo_check(&r, &base).is_err(),
            "{place}: a symlink alone"
        );
    }
}

// ---- both places, neither, and a base git cannot read -----------------------------------------

#[test]
fn both_places_are_the_union_and_one_unreadable_place_closes_the_list() {
    let (_d, r, base) = repo(&[
        (".github/trust-paths", Entry::Text("a.rs\n")),
        (".makiba/trust-paths", Entry::Text("b.rs\n")),
        (".github/check-paths", Entry::Text("one/\n")),
        (".makiba/check-paths", Entry::Text("two/\n")),
        (".github/serial-folders", Entry::Text("skills/\n")),
        (".makiba/serial-folders", Entry::Text("roles/\n")),
        (".github/acceptance-check", Entry::Text("acceptance\n")),
        (".makiba/acceptance-check", Entry::Text("acceptance\n")),
    ]);
    let list = trust_list(&r, &base).unwrap();
    assert!(list.contains(&"a.rs".to_string()) && list.contains(&"b.rs".to_string()));
    let paths = CheckPaths::at(&r, &base);
    assert!(paths.covers("one/x") && paths.covers("two/x") && !paths.covers("three/x"));
    let folders = Folders::at(&r, &base);
    assert!(folders.covers("skills/a") && folders.covers("roles/a") && !folders.covers("src/a"));
    assert_eq!(
        folders.file_of("roles/a"),
        Some(".makiba/serial-folders".into())
    );
    assert_eq!(
        folders.file_of("skills/a"),
        Some(".github/serial-folders".into())
    );
    assert_eq!(
        gate::repo_check_from(&r, &base).unwrap(),
        Some((
            "acceptance".to_string(),
            ".github/acceptance-check and .makiba/acceptance-check".to_string()
        )),
        "one name in both places is that one check"
    );

    let (_d, r, base) = repo(&[
        (".github/acceptance-check", Entry::Text("acceptance\n")),
        (".makiba/acceptance-check", Entry::Text("other\n")),
    ]);
    assert!(gate::repo_check(&r, &base).is_err(), "two different names");

    for bad in PLACES {
        let good = other(bad);
        let (_d, r, base) = repo(&[
            (at(bad, "trust-paths").as_str(), Entry::Text("a*\n")),
            (at(good, "trust-paths").as_str(), Entry::Text("b.rs\n")),
            (at(bad, "check-paths").as_str(), Entry::Text("a*\n")),
            (at(good, "check-paths").as_str(), Entry::Text("two/\n")),
            (at(bad, "serial-folders").as_str(), Entry::Text("a*\n")),
            (at(good, "serial-folders").as_str(), Entry::Text("roles/\n")),
        ]);
        assert_eq!(trust_list(&r, &base), None, "{bad} unreadable");
        assert!(
            CheckPaths::at(&r, &base).covers("three/x"),
            "{bad} unreadable"
        );
        assert!(Folders::at(&r, &base).covers("src/a"), "{bad} unreadable");
    }
}

#[test]
fn neither_place_and_a_base_git_cannot_read() {
    let (_d, r, base) = repo(&[]);
    assert_eq!(trust_list(&r, &base), None, "no trust list at all");
    assert_eq!(CheckPaths::at(&r, &base), CheckPaths::built_in());
    assert!(!Folders::at(&r, &base).covers("src/a"));
    assert_eq!(gate::repo_check(&r, &base).unwrap(), None);

    let bad = "0123456789012345678901234567890123456789";
    assert_eq!(trust_list(&r, bad), None);
    assert!(CheckPaths::at(&r, bad).covers("src/a"));
    assert!(Folders::at(&r, bad).covers("src/a"));
    assert!(gate::repo_check(&r, bad).is_err(), "never read as no check");
}

// ---- `.makiba/` protected as `.github/` is ----------------------------------------------------

#[test]
fn the_makiba_folder_is_a_trust_boundary_and_a_check_path() {
    assert!(touches(".makiba/check-paths", &[], &no_test));
    assert!(touches(".makiba/", &[], &no_test));
    assert!(touches(".makiba/anything/else", &[], &no_test));
    assert!(CHECKS.contains(&".makiba/"));
    assert!(CheckPaths::built_in().covers(".makiba/serial-folders"));
    assert_eq!(
        trust_list_changed(&[".makiba/trust-paths".to_string()]),
        Some(".makiba/trust-paths")
    );
    assert_eq!(
        trust_list_changed(&[".github/trust-paths".to_string()]),
        Some(design_approval::TRUST_FILE)
    );
    assert_eq!(
        trust_list_changed(&[".makiba/check-paths".to_string()]),
        None
    );
    assert!(RULE_TEXT.contains(".makiba/"), "{RULE_TEXT}");
    assert!(RULE_TEXT.contains(".makiba/check-paths"), "{RULE_TEXT}");
}

#[test]
fn a_pull_request_that_changes_the_makiba_folder_is_no_everyday_or_refactor_change() {
    let (_d, r, base) = repo(&[
        (".github/trust-paths", Entry::Text("src/x.rs\n")),
        (
            "tests/test_other.py",
            Entry::Text("def test_a():\n    assert True\n"),
        ),
        ("src/a.rs", Entry::Text("fn a() {}\n")),
    ]);
    let head = commit(
        &r,
        &[
            (
                "tests/test_other.py",
                Entry::Text("def test_a():\n    assert 1\n"),
            ),
            (".makiba/serial-folders", Entry::Text("skills/\n")),
        ],
    );
    assert!(!gate::everyday_only(
        &r,
        &base,
        &head,
        &["tests/test_other.py"]
    ));

    git(&r, &["reset", "-q", "--hard", &base]);
    let head = commit(&r, &[(".makiba/check-paths", Entry::Text("src/\n"))]);
    assert!(!gate::leaves_github(&r, &base, &head));
    git(&r, &["reset", "-q", "--hard", &base]);
    let head = commit(&r, &[("src/a.rs", Entry::Text("fn a() { }\n"))]);
    assert!(
        gate::leaves_github(&r, &base, &head),
        "a code change alone leaves both"
    );
}

#[test]
fn the_briefs_state_the_two_place_rule() {
    let words = gate::same_checks_words();
    assert!(words.contains(".github/trust-paths"), "{words}");
    assert!(words.contains(".makiba/trust-paths"), "{words}");
    assert!(words.contains("every line of it can be read"), "{words}");
    assert!(words.contains("`.makiba/`"), "{words}");
    assert!(
        words.contains("changes nothing under `.github/` or `.makiba/`"),
        "{words}"
    );
}
