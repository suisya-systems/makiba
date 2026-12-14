//! Issue 2006, after the diff review: `makiba hook worker-boundary` reads a shell body in the
//! folders of the line that runs it, counts standard input fed by a heredoc or here-string only
//! where one command of the line runs that program, takes `-v` for a version only where the
//! program stops on it and only among the options, reads every `-e` of node and ruby wherever
//! it stands, keeps a redirection's operator past a substitution in its target, and reads no
//! tilde as its own `HOME` once the line binds `HOME`. Some classes are refused whole: a shell
//! body on a line that binds `HOME`, `TMPDIR` or `CLAUDE_CODE_TMPDIR`; inline code that may
//! expand a home path on a line that binds `HOME`; inline code run in another folder (`-C`,
//! `--chdir`); inline code that names a tracked path anywhere, spaces included; and inline code
//! holding a tracked file's base name on a line that changes folder.
//!
//! git's plumbing that writes the index, objects or refs from given content (`update-index`
//! with `--cacheinfo` or `--index-info`, `hash-object -w`, `commit-tree`, `update-ref`,
//! `replace`, `mktree`, `read-tree`, `fast-import`) is refused whole, wherever it stands, naming
//! the Edit or Write tool; `hash-object` without `-w` and `update-index --refresh` pass.
//!
//! The hook runs as Claude Code would, with a Bash payload, in a git repository of its own
//! whose tracked files are `src/a.rs` and `src/a b.rs`. `HOME` and `TMPDIR` are folders
//! outside it.

use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct World {
    _dirs: Vec<tempfile::TempDir>,
    root: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
}

fn world() -> World {
    let dirs: Vec<tempfile::TempDir> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let canon = |d: &tempfile::TempDir| d.path().canonicalize().unwrap();
    let (root, home, tmp) = (canon(&dirs[0]), canon(&dirs[1]), canon(&dirs[2]));
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "a\n").unwrap();
    std::fs::write(root.join("src/a b.rs"), "a\n").unwrap();
    git(&["add", "--", "."]);
    std::fs::create_dir(root.join(".makiba-keep")).unwrap();
    World {
        _dirs: dirs,
        root,
        home,
        tmp,
    }
}

impl World {
    /// The exit code and standard error of the hook for the Bash `command`.
    fn bash(&self, command: &str) -> (i32, String) {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": self.root.to_str().unwrap(),
            "tool_input": {"command": command},
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "worker-boundary"])
            .env("CLAUDE_PROJECT_DIR", &self.root)
            .env("HOME", &self.home)
            .env("TMPDIR", &self.tmp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("CLAUDE_CODE_TMPDIR")
            .env_remove("CDPATH")
            .current_dir(&self.root)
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
}

fn refused_naming_the_file_tools(w: &World, command: &str) {
    let (code, err) = w.bash(command);
    assert_eq!(code, 2, "{command} must be refused; stderr: {err}");
    assert!(
        err.contains("refused by hook worker-boundary (line S-27"),
        "{command}: the refusal names worker-boundary and S-27: {err}"
    );
    assert!(
        err.contains("Edit or Write"),
        "{command}: the refusal names the file tools: {err}"
    );
}

#[test]
fn shell_bodies_stdin_feeds_and_verbose_flags_cannot_write_a_tracked_file() {
    let w = world();
    for command in [
        // A shell body starts in the folder the line changed to.
        "cd src && bash -c 'echo x > a.rs'",
        "cd src && sh -c 'tee a.rs'",
        "cd src && eval 'echo x > a.rs'",
        "cd src && bash <<'EOF'\necho x > a.rs\nEOF",
        // One shell's here-string does not feed another shell of the line.
        "bash <<< true; printf 'echo x > src/a.rs\\n' | bash",
        "bash <<'EOF'\ntrue\nEOF\nprintf 'echo x > src/a.rs\\n' | bash",
        "bash <<< true <<< true; printf 'echo x > src/a.rs\\n' | bash",
        "bash <<< true; bash <<< 'echo x > src/a.rs'",
        // A help word after `--` or `-` is the code's own argument.
        "printf 'echo x > src/a.rs\\n' | bash -s -- --help",
        "printf 'open(\"src/a.rs\", \"w\")\\n' | python3 - --version",
        // Every -e of node and ruby runs.
        "ruby -e 0 -e 'File.write(\"src/a.rs\", \"x\")'",
        "node -e 0 -e 'require(\"fs\").writeFileSync(\"src/a.rs\", \"x\")'",
        // An option value is not a script: the code after it is read.
        "node -r ./src/a.rs -e 'require(\"fs\").writeFileSync(\"src/a.rs\", \"x\")'",
        "node --require ./src/a.rs --eval 'require(\"fs\").writeFileSync(\"src/a.rs\", \"x\")'",
        "ruby -r json -e 'File.write(\"src/a.rs\", \"x\")'",
        // A redirection keeps its operator past a substitution in its target.
        "echo x > \"$(printf src/a.rs </dev/null)\"",
        // A tilde is not read as the hook's HOME once the line binds HOME.
        "HOME=\"$PWD/src\"; echo x > ~/a.rs",
        "export HOME=src; echo x > ~/a.rs",
        // Refused whole: a shell body on a line that binds HOME.
        "HOME=src bash -c 'echo x > ~/a.rs'",
        "HOME=src; bash <<'EOF'\necho x > ~/a.rs\nEOF",
        "HOME=src python3 -c 'open(__import__(\"os\").path.expanduser(\"~/a.rs\"), \"w\")'",
        // Refused whole: inline code run in another folder.
        "ruby -C src -e 'File.write(\"a.rs\", \"x\")'",
        "ruby --chdir=src -e 'puts 1'",
        // Refused whole: inline code naming a tracked path anywhere, spaces included.
        "python3 -c 'open(\"src/a b.rs\", \"w\")'",
        "node -e 'require(\"fs\").writeFileSync(\"./src/a b.rs\", \"x\")'",
        // Refused whole: a shell body on a line that binds TMPDIR or CLAUDE_CODE_TMPDIR.
        "TMPDIR=src bash <<'EOF'\necho x > $TMPDIR/a.rs\nEOF",
        "env TMPDIR=src bash -c 'echo x > $TMPDIR/a.rs'",
        "read TMPDIR <<< src; bash -c 'echo x > $TMPDIR/a.rs'",
        "env CLAUDE_CODE_TMPDIR=src bash -c 'echo x > $CLAUDE_CODE_TMPDIR/a.rs'",
        // Refused whole: inline code holding a tracked file's base name on a line that changes
        // folder.
        "cd src && python3 -c 'open(\"a b.rs\", \"w\")'",
        "cd src; perl -e 'open(F, \">a b.rs\")'",
        // Refused whole: inline code in any option cluster holding a tracked path or base
        // name, whatever the options and the folder.
        "perl -le 'open(F, \">src/a.rs\")'",
        "perl -0e 'open(F, \">src/a.rs\")'",
        "perl -l -0777 -ne 'print' -i src/a.rs",
        "php -r 'file_put_contents(\"src/a.rs\", \"x\");'",
        "python3 -Bc 'open(\"a.rs\", \"w\")'",
        // Many chained cds: their relative writes still count.
        "cd . && cd . && cd . && cd . && cd . && cd . && cd . && cd . && echo x > src/a.rs",
        // -v is verbose execution in a shell, Python and Ruby, which then read standard input.
        "printf 'echo x > src/a.rs\\n' | bash -v",
        "printf 'echo x > src/a.rs\\n' | sh -v",
        "printf 'open(\"src/a.rs\", \"w\")\\n' | python3 -v",
        "printf 'File.write(\"src/a.rs\", \"x\")\\n' | ruby -v",
    ] {
        refused_naming_the_file_tools(&w, command);
    }
    assert_eq!(
        std::fs::read_to_string(w.root.join("src/a.rs")).unwrap(),
        "a\n"
    );
}

#[test]
fn reads_in_a_body_and_version_questions_pass() {
    let w = world();
    for command in [
        "cd src && sh -c 'cat a.rs'",
        "cd src && bash -c 'echo x > $TMPDIR/y'",
        "bash <<< 'echo x > $TMPDIR/y'",
        "ruby -e 0 -e 'puts 1'",
        "perl -CSD -e 'print 1'",
        "cd src && python3 -c 'print(1)'",
        "perl -le 'print 1'",
        // Chained cds are read in bounded time (the hook's watchdog refuses after 20 s).
        "cd . && cd . && cd . && cd . && cd . && cd . && cd . && cd . && echo x > $TMPDIR/y",
        "cd src && cd .. && cd src && cd .. && cd src && cd .. && cd src && cd .. && cd src && cd .. && ls",
        "echo $TMPDIR && bash -c 'ls'",
        "HOME=/x git status",
        "node -r ./helper.js -e 'console.log(1)'",
        "echo x > ~/a",
        "cat < \"$(printf src/a.rs)\" > $TMPDIR/b",
        "python3 - <<'EOF'\nprint(1)\nEOF",
        "bash --version",
        "printf x | node -v",
        "printf x | python3 -V",
        "perl -v",
    ] {
        let (code, err) = w.bash(command);
        assert_eq!(code, 0, "{command} must pass; stderr: {err}");
    }
    assert!(Path::new(&w.root).join("src/a.rs").is_file());
}

#[test]
fn git_plumbing_that_writes_given_content_is_refused_whole() {
    let w = world();
    let blob = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    for command in [
        &format!("git update-index --cacheinfo 100644,{blob},src/a.rs") as &str,
        &format!("git update-index --add --cacheinfo 100644 {blob} src/a.rs"),
        "printf '100644 blob x\\tsrc/a.rs\\n' | git update-index --index-info",
        "git hash-object -w $TMPDIR/a",
        "git hash-object --stdin -w < $TMPDIR/a",
        "git -C . hash-object -w -- $TMPDIR/a",
        "git commit-tree HEAD^{tree} -m x",
        "git update-ref refs/heads/x HEAD",
        "git replace HEAD HEAD~1",
        "git mktree < $TMPDIR/a",
        "git read-tree HEAD",
        "git fast-import < $TMPDIR/a",
        // Wherever it stands: a chain, a shell body, a wrapper.
        "git status && git read-tree HEAD",
        "bash -c 'git update-ref refs/heads/x HEAD'",
        "env git hash-object -w $TMPDIR/a",
        "cd src && git commit-tree HEAD^{tree} -m x",
    ] {
        refused_naming_the_file_tools(&w, command);
    }
}

#[test]
fn git_plumbing_that_only_reads_passes() {
    let w = world();
    for command in [
        "git hash-object src/a.rs",
        "git hash-object --stdin < src/a.rs",
        "git update-index --refresh",
        "git ls-files -s",
        "git cat-file -p HEAD",
        "git rev-parse HEAD",
    ] {
        let (code, err) = w.bash(command);
        assert_eq!(code, 0, "{command} must pass; stderr: {err}");
    }
}
