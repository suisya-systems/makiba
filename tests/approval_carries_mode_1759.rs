//! Issue 1759: a merge of the base that changes the mode of a file the branch edits changes the
//! branch's own patch, so the person's approval does not carry over it (`gate::approval_carries`),
//! while the same merge without the mode change does carry. Only the blob ids of git's `index`
//! lines may differ between the two patches.

use makiba::daemon::gate::approval_carries;
use std::os::unix::fs::PermissionsExt;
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

/// A branch that edits line 2 of `f.sh`, approved at H0; the base then edits line 8 and, when
/// `chmod`, makes the file executable; the branch merges the base. `(base, H0, H1)`.
fn case(dir: &Path, chmod: bool) -> (String, String, String) {
    git(dir, &["init", "-q", "-b", "main"]);
    let file = dir.join("f.sh");
    std::fs::write(&file, "a\nb\nc\nd\ne\nf\ng\nh\n").unwrap();
    git(dir, &["add", "f.sh"]);
    git(dir, &["commit", "-qm", "base"]);
    git(dir, &["checkout", "-qb", "feature"]);
    std::fs::write(&file, "a\nB\nc\nd\ne\nf\ng\nh\n").unwrap();
    git(dir, &["commit", "-qam", "fix"]);
    let h0 = git(dir, &["rev-parse", "HEAD"]);
    git(dir, &["checkout", "-q", "main"]);
    std::fs::write(&file, "a\nb\nc\nd\ne\nf\ng\nH\n").unwrap();
    if chmod {
        // not an executable: only the mode git records changes, nothing runs the file
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(dir, &["commit", "-qam", "the base moves"]);
    let base = git(dir, &["rev-parse", "HEAD"]);
    git(dir, &["checkout", "-q", "feature"]);
    git(dir, &["merge", "-q", "--no-edit", "main"]);
    let h1 = git(dir, &["rev-parse", "HEAD"]);
    (base, h0, h1)
}

#[test]
fn a_mode_the_base_changed_on_an_edited_file_does_not_carry() {
    let same = tempfile::tempdir().unwrap();
    let (base, h0, h1) = case(same.path(), false);
    assert!(
        approval_carries(same.path(), &base, &h0, &h1),
        "the same patch with other blob ids carries"
    );

    let moded = tempfile::tempdir().unwrap();
    let (base, h0, h1) = case(moded.path(), true);
    assert!(
        !approval_carries(moded.path(), &base, &h0, &h1),
        "a new mode of an edited file does not carry"
    );
}
