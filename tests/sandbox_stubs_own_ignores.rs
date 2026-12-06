//! Issue 1428: hiding the sandbox's stubs from a run's git takes back nothing that an ignore file of
//! the person's, or a git template's, already hides: a folder at a stub's path stays ignored.

use makiba::daemon::run_repo;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_folder_the_persons_own_ignore_files_hide_stays_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir_all(root.join("template/info")).unwrap();
    std::fs::write(root.join("template/info/exclude"), ".idea/\n").unwrap();
    std::fs::write(root.join("ignore"), ".vscode/\n**/.claude/settings.json\n").unwrap();
    std::fs::write(
        root.join("gitconfig"),
        format!(
            "[core]\n\texcludesFile = {}\n",
            root.join("ignore").display()
        ),
    )
    .unwrap();
    // SAFETY: the only test of this process, before any thread of its own.
    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", root.join("gitconfig"));
        std::env::set_var("GIT_CONFIG_SYSTEM", "/dev/null");
        std::env::set_var("GIT_TEMPLATE_DIR", root.join("template"));
    }
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let (gitdir, wt) = (root.join("git"), root.join("work"));
    run_repo::create_for_worker(&repo, &gitdir, &wt, "b", "main", &root.join("hooks")).unwrap();
    for name in [".idea/a", ".vscode/a", ".claude/skills/a"] {
        std::fs::create_dir_all(wt.join(name).parent().unwrap()).unwrap();
        std::fs::write(wt.join(name), "x").unwrap();
    }
    for name in [".claude/settings.json", ".mcp.json"] {
        std::fs::write(wt.join(name), "{}").unwrap();
    }
    assert_eq!(
        git(&wt, &["status", "--porcelain", "--untracked-files=all"]),
        "?? .claude/skills/a"
    );
    // The close's read: past the run's own exclude file, but not past the person's ignore file.
    let found = run_repo::untracked_at_masks(&gitdir, &wt).unwrap();
    assert!(found.contains(&".mcp.json".to_string()), "{found:?}");
    for hidden in [".vscode/a", ".claude/settings.json"] {
        assert!(!found.contains(&hidden.to_string()), "{found:?}");
    }
}
