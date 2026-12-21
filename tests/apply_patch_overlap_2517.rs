//! Issue 2517, diff review round 1: two `apply_patch` calls whose spans overlap never change one
//! path. An Add that saw an Update's bytes at its end would certify them with no source, and the
//! push would let content through that starts from a file it does not trust.
//!
//! The built hook is driven with the payloads Codex sends, the calls' pre- and post-hooks
//! interleaved as two calls running side by side would have them.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{blob_id, certified};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
}

/// A patch of the given lines, between its markers.
fn patch(lines: &[&str]) -> Value {
    json!({"command": format!("*** Begin Patch\n{}\n*** End Patch", lines.join("\n"))})
}

fn add() -> Value {
    patch(&["*** Add File: a.txt", "+added"])
}

fn update() -> Value {
    patch(&["*** Update File: a.txt", "@@", "+more"])
}

impl Run {
    fn new() -> Run {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join("b.txt"), "beta\n").unwrap();
        git(&repo, &["add", "a.txt", "b.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Run {
            gitdir,
            tree,
            dir,
            home,
        }
    }

    /// The tracked-files hook on one event of the patch call `id`.
    fn hook(&self, event: &str, input: &Value, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": "apply_patch", "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn passes(&self, event: &str, input: &Value, id: &str) {
        let (code, err) = self.hook(event, input, id);
        assert_eq!(code, 0, "{event} of {id}: {err}");
    }

    fn put(&self, text: &str) {
        std::fs::write(self.tree.join("a.txt"), text).unwrap();
    }

    /// The certified raw ids, each with its source's.
    fn certs(&self) -> Vec<(String, Option<String>)> {
        certified(&self.dir)
            .into_iter()
            .map(|c| (c.raw, c.source.map(|(raw, _)| raw)))
            .collect()
    }

    fn inflight(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.dir.join("inflight"))
            .unwrap()
            .map(|f| f.unwrap().path())
            .collect()
    }

    /// Every record in flight made older than the stale limit.
    fn age(&self) {
        for f in self.inflight() {
            let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }
}

fn id_of(text: &str) -> String {
    blob_id(text.as_bytes())
}

/// The reader's order: an Add and an Update of one path are registered, both write, and the Add's
/// post-hook sees the Update's bytes.
#[test]
fn a_patch_never_certifies_what_an_overlapping_patch_wrote() {
    let r = Run::new();
    r.passes("PreToolUse", &add(), "toolu_add");
    let (code, err) = r.hook("PreToolUse", &update(), "toolu_update");
    r.put("added\n");
    if code == 0 {
        r.put("alpha\nmore\n");
    }
    r.passes("PostToolUse", &add(), "toolu_add");
    assert!(
        !r.certs().contains(&(id_of("alpha\nmore\n"), None)),
        "the Add certified the Update's bytes with no source"
    );
    assert!(
        code == 2 && err.contains("(line S-27: ") && err.contains("a.txt"),
        "{code} {err}"
    );
    // Once the first call has ended the second goes through, from what the first left.
    r.passes("PreToolUse", &update(), "toolu_again");
    r.put("added\nmore\n");
    r.passes("PostToolUse", &update(), "toolu_again");
    assert_eq!(
        r.certs(),
        [
            (id_of("added\n"), None),
            (id_of("added\nmore\n"), Some(id_of("added\n"))),
        ]
    );
}

#[test]
fn only_a_patch_in_flight_on_the_same_path_holds_another_back() {
    let r = Run::new();
    std::os::unix::fs::symlink("a.txt", r.tree.join("ln")).unwrap();
    r.passes("PreToolUse", &update(), "toolu_first");
    for (n, lines) in [
        vec!["*** Delete File: a.txt"],
        vec!["*** Update File: ln", "@@", "+more"],
        vec!["*** Update File: a.txt", "*** Move to: m.txt", "@@", "+m"],
        vec!["*** Update File: b.txt", "*** Move to: a.txt", "@@", "+m"],
        vec!["*** Add File: n.txt", "+n", "*** Delete File: a.txt"],
    ]
    .iter()
    .enumerate()
    {
        let (code, err) = r.hook("PreToolUse", &patch(lines), &format!("toolu_same{n}"));
        assert!(
            code == 2 && err.contains("still"),
            "{lines:?}: {code} {err}"
        );
        assert_eq!(r.inflight().len(), 1, "{lines:?} left a record");
    }
    let other = patch(&["*** Delete File: b.txt", "*** Add File: n.txt", "+n"]);
    r.passes("PreToolUse", &other, "toolu_other");
}

/// Diff review round 2: a Move from a link reads the file the link leads to, so that file is the
/// call's too, though the call removes only the link.
#[test]
fn a_move_from_a_link_holds_the_file_it_reads() {
    let r = Run::new();
    std::os::unix::fs::symlink("a.txt", r.tree.join("ln")).unwrap();
    let from_link = patch(&["*** Update File: ln", "*** Move to: m.txt", "@@", "+m"]);
    r.passes("PreToolUse", &from_link, "toolu_move");
    for lines in [
        vec!["*** Update File: a.txt", "@@", "+more"],
        vec!["*** Add File: a.txt", "+added"],
        vec!["*** Delete File: a.txt"],
        vec!["*** Delete File: ln"],
        vec!["*** Add File: m.txt", "+n"],
    ] {
        let (code, err) = r.hook("PreToolUse", &patch(&lines), "toolu_other");
        assert!(
            code == 2 && err.contains("still"),
            "{lines:?}: {code} {err}"
        );
    }
    std::fs::write(r.tree.join("m.txt"), "alpha\nm\n").unwrap();
    std::fs::remove_file(r.tree.join("ln")).unwrap();
    r.passes("PostToolUse", &from_link, "toolu_move");
    assert_eq!(r.certs(), [(id_of("alpha\nm\n"), Some(id_of("alpha\n")))]);
    r.passes("PreToolUse", &update(), "toolu_after");
}

/// A stale Move that gave its source up vouches for nothing at its target either.
#[test]
fn a_stale_move_that_gave_its_source_up_certifies_nothing() {
    let r = Run::new();
    let lines = ["*** Update File: a.txt", "*** Move to: m.txt", "@@", "+m"];
    r.passes("PreToolUse", &patch(&lines), "toolu_move");
    r.age();
    r.passes("PreToolUse", &update(), "toolu_next");
    std::fs::write(r.tree.join("m.txt"), "alpha\nmore\nm\n").unwrap();
    r.passes("PostToolUse", &patch(&lines), "toolu_move");
    assert_eq!(r.certs(), []);
}

/// Two hard links are one file, in one patch and in two.
#[test]
fn a_hard_link_is_the_same_file() {
    let r = Run::new();
    std::fs::hard_link(r.tree.join("a.txt"), r.tree.join("hard")).unwrap();
    let hard = ["*** Update File: hard", "@@", "+more"];
    let both = [&["*** Add File: a.txt", "+added"], &hard[..]].concat();
    let (code, err) = r.hook("PreToolUse", &patch(&both), "toolu_both");
    assert!(code == 2 && err.contains("same file"), "{code} {err}");
    r.passes("PreToolUse", &add(), "toolu_add");
    let (code, err) = r.hook("PreToolUse", &patch(&hard), "toolu_hard");
    assert!(code == 2 && err.contains("still"), "{code} {err}");
}

/// A call another hook refused never ran, so the corrected patch need not wait for it.
#[test]
fn a_refused_patch_holds_no_other_back() {
    let r = Run::new();
    r.passes("PreToolUse", &add(), "toolu_refused");
    std::fs::create_dir_all(r.dir.join("refused")).unwrap();
    std::fs::write(r.dir.join("refused/toolu_refused"), "").unwrap();
    r.passes("PreToolUse", &update(), "toolu_next");
    r.put("alpha\nmore\n");
    r.passes("PostToolUse", &update(), "toolu_next");
    assert_eq!(
        r.certs(),
        [(id_of("alpha\nmore\n"), Some(id_of("alpha\n")))]
    );
}

/// A patch whose end was never seen lets the path go once it is stale, and vouches for nothing
/// there should its end come after all.
#[test]
fn a_stale_patch_gives_its_path_up() {
    let r = Run::new();
    r.passes("PreToolUse", &add(), "toolu_lost");
    r.age();
    r.passes("PreToolUse", &update(), "toolu_next");
    r.put("alpha\nmore\n");
    r.passes("PostToolUse", &add(), "toolu_lost");
    assert_eq!(r.certs(), []);
    r.passes("PostToolUse", &update(), "toolu_next");
    assert_eq!(
        r.certs(),
        [(id_of("alpha\nmore\n"), Some(id_of("alpha\n")))]
    );
}
