//! Issue 2672: a hook reads the `$TMPDIR` of the command it judges as the folder the command
//! really uses, or refuses. A hook sees `TMPDIR=<own>`, the folder the launch names; a sandboxed
//! command sees `<own>/claude-<uid>` or the `/tmp/claude-<uid>` all launches of the user share.
//!
//! The built hooks are run as Claude Code runs them, with `TMPDIR` a scratch folder. The shared
//! folder is a scratch one too, given to the functions the hook uses: a test does not write in the
//! real one, which other programs of the user hold and a sandbox may refuse.
//!
//! source-scan: yes

use makiba::hooks::gh_body::{in_a_place, tmp_file};
use makiba::hooks::{CommandTmp, command_tmp};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const GOOD: &str = "What changed and why.\n\nCloses #5\n";
const BAD: &str = "What changed and why.\n";

/// The agent's folder and its launch's temporary folder `own`, with the command's folder in it.
struct World {
    _dir: tempfile::TempDir,
    agent: PathBuf,
    own: PathBuf,
    command: PathBuf,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // The user's id as the owner of a folder this process made.
    let uid = std::fs::metadata(&root).unwrap().uid();
    let (agent, own) = (root.join("agent"), root.join("own"));
    let command = own.join(format!("claude-{uid}"));
    std::fs::create_dir(&agent).unwrap();
    std::fs::create_dir_all(&command).unwrap();
    World {
        _dir: dir,
        agent,
        own,
        command,
    }
}

impl World {
    /// The exit code and standard error of the hook `name` for `payload`.
    fn hook(&self, name: &str, payload: &Value) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
            .current_dir(&self.agent)
            .env("CLAUDE_PROJECT_DIR", &self.agent)
            .env("TMPDIR", &self.own)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("CLAUDE_CODE_TMPDIR")
            .env_remove("CDPATH")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_SECRETARY_MEMORY")
            .env_remove("MAKIBA_SECRETARY_READS")
            .env_remove("MAKIBA_STATE_DIR")
            .env_remove("MAKIBA_TRACKED")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn makiba");
        // The hook may refuse before it has read everything.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes());
        let out = child.wait_with_output().expect("wait for makiba");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn bash(&self, name: &str, command: &str) -> (i32, String) {
        self.hook(
            name,
            &json!({
                "tool_name": "Bash",
                "cwd": self.agent.to_str().unwrap(),
                "tool_input": {"command": command},
            }),
        )
    }

    /// The merge-gate hook's answer to a pull request edit with the body file `file`.
    fn edit(&self, file: &str) -> (i32, String) {
        self.bash(
            "merge-gate",
            &format!("gh pr edit 7 --repo o/r --body-file {file}"),
        )
    }
}

fn passes(what: &str, got: (i32, String)) {
    assert_eq!(got.0, 0, "{what} must pass: {}", got.1);
}

fn refused(what: &str, got: (i32, String), word: &str) {
    assert_eq!(got.0, 2, "{what} must be refused: {}", got.1);
    assert!(
        got.1.contains(word),
        "{what}: the refusal says {word:?}: {}",
        got.1
    );
}

#[test]
fn the_one_body_file_in_the_launchs_own_folders_is_the_one_judged() {
    for in_command in [true, false] {
        let w = world();
        let dir = if in_command { &w.command } else { &w.own };
        std::fs::write(dir.join("2672-good.md"), GOOD).unwrap();
        std::fs::write(dir.join("2672-bad.md"), BAD).unwrap();
        for (good, bad) in [
            ("$TMPDIR/2672-good.md", "$TMPDIR/2672-bad.md"),
            ("\"${TMPDIR}/2672-good.md\"", "\"${TMPDIR}/2672-bad.md\""),
        ] {
            passes(&format!("{good} in {}", dir.display()), w.edit(good));
            // Refused for what it says, so this file was read.
            let at = format!("{bad} in {}", dir.display());
            refused(&at, w.edit(bad), "Closes #N");
        }
    }
}

#[test]
fn a_body_file_in_two_folders_is_refused_and_its_full_path_passes() {
    let w = world();
    std::fs::write(w.command.join("2672-b.md"), GOOD).unwrap();
    std::fs::write(w.own.join("2672-b.md"), GOOD).unwrap();
    refused("two files", w.edit("$TMPDIR/2672-b.md"), "full path");
    for dir in [&w.command, &w.own] {
        let full = dir.join("2672-b.md").display().to_string();
        passes(&full, w.edit(&full));
    }
    // The file the command would send is read by its full path, not the other of that name.
    std::fs::write(w.command.join("2672-b.md"), BAD).unwrap();
    let full = w.command.join("2672-b.md").display().to_string();
    refused(&full, w.edit(&full), "Closes #N");

    refused("no file", w.edit("$TMPDIR/2672-absent.md"), "not there");

    // A link that leads nowhere counts as a file of that name.
    std::fs::write(w.own.join("2672-link.md"), GOOD).unwrap();
    symlink(w.own.join("gone"), w.command.join("2672-link.md")).unwrap();
    refused(
        "a dangling link",
        w.edit("$TMPDIR/2672-link.md"),
        "full path",
    );
}

#[test]
fn a_body_file_in_the_shared_folder_is_refused() {
    let w = world();
    let shared = w.agent.parent().unwrap().join("shared");
    std::fs::create_dir(&shared).unwrap();
    let tmp = CommandTmp {
        own: vec![w.command.clone(), w.own.clone()],
        shared: shared.clone(),
    };
    std::fs::write(shared.join("s.md"), GOOD).unwrap();
    std::fs::write(shared.join("both.md"), GOOD).unwrap();
    std::fs::write(w.command.join("both.md"), GOOD).unwrap();
    std::fs::write(w.command.join("c.md"), GOOD).unwrap();
    std::fs::write(w.own.join("o.md"), GOOD).unwrap();

    let only_shared = tmp_file(&tmp, "s.md").unwrap_err();
    assert!(
        only_shared.contains("shared temporary folder") && only_shared.contains("full path"),
        "{only_shared}"
    );
    let both = tmp_file(&tmp, "both.md").unwrap_err();
    assert!(both.contains("full path"), "{both}");
    assert_eq!(tmp_file(&tmp, "c.md"), Ok(w.command.join("c.md")));
    assert_eq!(tmp_file(&tmp, "o.md"), Ok(w.own.join("o.md")));
    assert!(tmp_file(&tmp, "absent.md").is_err());

    // By its full path: outside the launch's folders.
    assert!(in_a_place(&shared.join("s.md"), Some(&tmp), Some(&w.agent)).is_err());
    assert_eq!(
        in_a_place(&w.command.join("c.md"), Some(&tmp), Some(&w.agent)),
        Ok(())
    );
}

/// `TMPDIR=/tmp`: the launch's folder is right above the shared one, whose files are refused
/// however they are written. A place that lies inside the shared folder is still read.
#[test]
fn the_shared_folder_inside_the_named_one_is_still_the_shared_one() {
    let w = world();
    let above = CommandTmp {
        own: vec![w.command.clone(), w.own.clone()],
        shared: w.command.clone(),
    };
    std::fs::write(w.command.join("s.md"), GOOD).unwrap();
    std::fs::write(w.own.join("o.md"), GOOD).unwrap();
    let says_shared = |got: Result<(), String>| {
        let why = got.unwrap_err();
        assert!(why.contains("shared temporary folder"), "{why}");
    };
    says_shared(tmp_file(&above, "s.md").map(|_| ()));
    says_shared(in_a_place(
        &w.command.join("s.md"),
        Some(&above),
        Some(&w.agent),
    ));
    assert_eq!(tmp_file(&above, "o.md"), Ok(w.own.join("o.md")));
    assert_eq!(
        in_a_place(&w.own.join("o.md"), Some(&above), Some(&w.agent)),
        Ok(())
    );

    let inner = w.command.join("launch");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(inner.join("i.md"), GOOD).unwrap();
    let inside = CommandTmp {
        own: vec![inner.join("claude"), inner.clone()],
        shared: w.command.clone(),
    };
    for (tmp, secretary) in [(&inside, &w.agent), (&above, &inner)] {
        assert_eq!(
            in_a_place(&inner.join("i.md"), Some(tmp), Some(secretary)),
            Ok(())
        );
    }
}

/// The user's id is the system's on Linux and macOS alike: no hook reads it from `/proc`, which
/// macOS does not have. On macOS the last case below is the one that needs it (from reading the
/// code: without the id the hook left the command's folder out).
#[test]
fn the_folders_carry_the_users_id_without_proc() {
    let w = world();
    let uid = std::fs::metadata(&w.own).unwrap().uid();
    assert_eq!(
        command_tmp(&w.own),
        CommandTmp {
            own: vec![w.command.clone(), w.own.clone()],
            shared: PathBuf::from(format!("/tmp/claude-{uid}")),
        }
    );

    let mut left = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src/hooks")];
    let mut read = 0;
    while let Some(p) = left.pop() {
        if p.is_dir() {
            left.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
        } else if p.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&p).unwrap();
            assert!(!text.contains("/proc/self"), "{}", p.display());
            read += 1;
        }
    }
    assert!(read > 20, "the hooks' sources were read: {read}");

    // A link in the command's folder that leads to a tracked file.
    for args in [&["init", "-q"][..], &["add", "--", "a.rs"][..]] {
        std::fs::write(w.agent.join("a.rs"), "a\n").unwrap();
        let out = Command::new("git")
            .arg("-C")
            .arg(&w.agent)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    symlink(w.agent.join("a.rs"), w.command.join("link")).unwrap();
    refused(
        "a write through the link",
        w.bash("worker-boundary", "echo x > $TMPDIR/link"),
        "a.rs",
    );
    passes(
        "a write beside it",
        w.bash("worker-boundary", "echo x > $TMPDIR/y"),
    );
}

#[test]
fn the_secretary_writes_in_the_commands_folder_and_not_in_the_shared_one() {
    let w = world();
    let write = |p: PathBuf| {
        w.hook(
            "secretary-boundary",
            &json!({
                "tool_name": "Write",
                "cwd": w.agent.to_str().unwrap(),
                "tool_input": {"file_path": p.to_str().unwrap(), "content": "x"},
            }),
        )
    };
    passes("the command's folder", write(w.command.join("x.md")));
    refused(
        "the shared folder",
        write(command_tmp(&w.own).shared.join("x.md")),
        "outside the secretary's own folders",
    );
}
