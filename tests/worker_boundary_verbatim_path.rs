//! Issue 1086: `worker-boundary` judges the path the file tool will open, byte for byte. A name
//! that ends in a newline is another file than the name without it, so a link named `escape\n`
//! in the worker's folder that points outside is refused, and a `file_path` or `notebook_path`
//! that is not a string is refused rather than read as its JSON text.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The exit code of `makiba hook worker-boundary` for `payload`, run in `cwd` with the worker's
/// folder `root`.
fn boundary(payload: &serde_json::Value, root: &Path, cwd: &Path) -> i32 {
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("CLAUDE_PROJECT_DIR", root)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    // The hook may refuse before it has read everything.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    child.wait().expect("wait for makiba").code().unwrap_or(-1)
}

#[test]
fn a_link_whose_name_ends_in_a_newline_is_judged_by_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = tempfile::tempdir().unwrap();
    // `escape\n` points outside the folder; `escape` (the trimmed name) does not exist, so it
    // would resolve inside the folder.
    let link = root.join("escape\n");
    std::os::unix::fs::symlink(outside.path().join("new.txt"), &link).unwrap();
    for key in ["file_path", "notebook_path"] {
        let payload = serde_json::json!({"tool_name": "Write", "tool_input": {
            key: link.to_str().unwrap(), "content": "x"}});
        assert_eq!(boundary(&payload, &root, &root), 2, "{key}");
    }
    // A name inside the folder still passes, also one that ends in a newline: the name is kept,
    // not refused for its newline.
    for name in ["escape", "inside\n"] {
        for key in ["file_path", "notebook_path"] {
            let payload = serde_json::json!({"tool_name": "Write", "tool_input": {
                key: root.join(name).to_str().unwrap(), "content": "x"}});
            assert_eq!(boundary(&payload, &root, &root), 0, "{key}: {name:?}");
        }
    }
}

#[test]
fn a_path_that_is_not_a_string_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // Run inside the folder, so a value read as its JSON text (`5`, `true`, `["a"]`) would be a
    // relative name inside it.
    for value in [
        serde_json::json!(5),
        serde_json::json!(true),
        serde_json::json!(["a"]),
        serde_json::json!({"a": 1}),
    ] {
        for key in ["file_path", "notebook_path"] {
            let payload = serde_json::json!({"tool_name": "Write", "tool_input": {
                key: value.clone(), "content": "x"}});
            assert_eq!(boundary(&payload, &root, &root), 2, "{key}: {value}");
        }
    }
}
