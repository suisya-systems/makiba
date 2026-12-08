//! Issue 1535: a test file whose name says it guards safety is never an everyday test, whatever the
//! project's list of safety tests says, so a new one is covered before anyone lists it.

use makiba::daemon::gate::everyday_only;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, files: &[&str], text: &str) -> String {
    for path in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
    }
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "-q", "-m", "c"]);
    git(dir, &["rev-parse", "HEAD"])
}

const SAFETY: [&str; 10] = [
    "tests/gate_new.rs",
    "tests/acceptance_new.rs",
    "tests/test_acceptance_new.py",
    "tests/merge_words_new.rs",
    "tests/role_settings.rs",
    "tests/secretary_surface_new.json",
    "tests/hook_new.rs",
    "tests/project_hooks.rs",
    // A test target that is a folder is named by the folder.
    "tests/gate_folder/main.rs",
    "crates/x/tests/merge_new.rs",
];

const EVERYDAY: [&str; 4] = [
    "tests/screen_words.rs",
    "tests/test_calc.py",
    "tests/delegate_new.rs",
    "tests/screen/main.rs",
];

#[test]
fn a_test_named_for_what_it_guards_is_never_everyday() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let files: Vec<&str> = SAFETY.iter().chain(&EVERYDAY).copied().collect();
    // A readable list that names none of them.
    commit(repo, &[".github/trust-paths"], "# safety\n");
    let base = commit(repo, &files, "one\n");
    let head = commit(repo, &files, "two\n");
    for path in EVERYDAY {
        assert!(everyday_only(repo, &base, &head, &[path]), "{path}");
    }
    for path in SAFETY {
        assert!(!everyday_only(repo, &base, &head, &[path]), "{path}");
        assert!(
            !everyday_only(repo, &base, &head, &[EVERYDAY[0], path]),
            "with an everyday one: {path}"
        );
    }
}
