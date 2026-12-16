//! Issue 2248: a release's notes list what changed since the previous release tag.

use std::fs;
use std::path::PathBuf;

fn read(rel: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[test]
fn the_release_is_created_with_generated_notes_under_the_install_line() {
    for file in ["docs/release/release.yml", ".github/workflows/release.yml"] {
        let wf = read(file);
        assert_eq!(wf.matches("release create").count(), 1, "{file}");
        let create = &wf[wf.find("release create").unwrap()..];
        // The command runs to the end of its continued lines.
        let cmd: String = create
            .split_inclusive('\n')
            .scan(true, |go, l| {
                if !*go {
                    return None;
                }
                *go = l.trim_end().ends_with('\\');
                Some(l)
            })
            .collect();
        assert!(cmd.contains("--generate-notes"), "{file}: {cmd}");
        assert!(
            cmd.contains("--notes \"Install: see docs/installing.md\""),
            "{file}: the install line stays"
        );
        // The rest of the call is as it was.
        assert!(cmd.contains("dist/*.tar.gz dist/manifest.json scripts/install.sh"));
        assert!(cmd.contains("--verify-tag --title \"makiba $VERSION\""));
    }
}
