//! Issue 2006: a worker's Bash call that writes a file git tracks in its worktree is refused by
//! `makiba hook worker-boundary`, naming the Edit or Write tool (step S-27); where the keep folder
//! `.makiba-keep/` is missing, making it (Bash `mkdir`, a redirection, a file-tool write under
//! it) is refused, naming `$TMPDIR`. Plain reads, git's reading commands and writes under
//! `$TMPDIR` pass.
//!
//! The test runs the built hook as Claude Code would, with a Bash or Write payload, in a git
//! repository of its own whose tracked files are `src/a.rs`, `tests/t.rs`, `docs/d.md`,
//! `tools/x.sed`, `tools/x.py` and `x.json`. `HOME` and `TMPDIR` are folders outside it.

use makiba::lines;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A worker's folder (a git repository with tracked files), its home and its `$TMPDIR`.
struct World {
    _dirs: Vec<tempfile::TempDir>,
    root: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
}

const TRACKED: [&str; 6] = [
    "src/a.rs",
    "tests/t.rs",
    "docs/d.md",
    "tools/x.sed",
    "tools/x.py",
    "x.json",
];

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// The world, with the keep folder made when `keep`.
fn world(keep: bool) -> World {
    let dirs: Vec<tempfile::TempDir> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let canon = |d: &tempfile::TempDir| d.path().canonicalize().unwrap();
    let (root, home, tmp) = (canon(&dirs[0]), canon(&dirs[1]), canon(&dirs[2]));
    git(&root, &["init", "-q"]);
    for f in TRACKED {
        let p = root.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "a\n").unwrap();
    }
    git(&root, &["add", "--", "."]);
    if keep {
        std::fs::create_dir(root.join(".makiba-keep")).unwrap();
        std::fs::write(root.join(".makiba-keep/x.patch"), "").unwrap();
    }
    std::fs::write(tmp.join("a"), "a\n").unwrap();
    std::fs::write(tmp.join("x.patch"), "").unwrap();
    // A link in $TMPDIR that points at a tracked file.
    std::os::unix::fs::symlink(root.join("src/a.rs"), tmp.join("link")).unwrap();
    World {
        _dirs: dirs,
        root,
        home,
        tmp,
    }
}

impl World {
    /// The exit code and standard error of the hook for `payload`.
    fn hook(&self, payload: &Value) -> (i32, String) {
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

    fn bash(&self, command: &str) -> (i32, String) {
        self.hook(&json!({
            "tool_name": "Bash",
            "cwd": self.root.to_str().unwrap(),
            "tool_input": {"command": command},
        }))
    }

    fn write(&self, rel: &str) -> (i32, String) {
        self.hook(&json!({
            "tool_name": "Write",
            "cwd": self.root.to_str().unwrap(),
            "tool_input": {"file_path": self.root.join(rel).to_str().unwrap(), "content": "x"},
        }))
    }
}

/// Asserts that `got` is a refusal under S-27 whose text names `names`.
fn refused(what: &str, got: (i32, String), names: &str) {
    let (code, err) = got;
    assert_eq!(code, 2, "{what} must be refused; stderr: {err}");
    assert!(
        err.contains("refused by hook worker-boundary (line S-27"),
        "{what}: the refusal names worker-boundary and S-27: {err}"
    );
    assert!(
        err.contains(names),
        "{what}: the refusal names {names}: {err}"
    );
}

fn passes(what: &str, got: (i32, String)) {
    let (code, err) = got;
    assert_eq!(code, 0, "{what} must pass; stderr: {err}");
}

/// Each form of the Issue, and the spellings the design names, writing a tracked file.
const REFUSED: &[&str] = &[
    // sed and perl in place.
    "sed -i s/a/b/ src/a.rs",
    "sed -i.bak -e s/a/b/ tests/t.rs",
    "sed --in-place s/a/b/ src/a.rs",
    "perl -i -pe s/a/b/ src/a.rs",
    "perl -pi -e s/a/b/ src/a.rs",
    // Redirections.
    "echo x > src/a.rs",
    "echo x >> src/a.rs",
    "echo x >| src/a.rs",
    "echo x &> src/a.rs",
    "echo x > ./src/../src/a.rs",
    "cd src && echo x > a.rs",
    "echo x > docs",
    // tee.
    "echo x | tee src/a.rs",
    "echo x | tee -a $TMPDIR/log src/a.rs",
    // cp and mv onto a tracked file.
    "cp $TMPDIR/a src/a.rs",
    "mv $TMPDIR/a src/a.rs",
    "cp $TMPDIR/a src/",
    "cp -t src $TMPDIR/a",
    // A heredoc fed to cat.
    "cat > src/a.rs <<'EOF'\nfn main() {}\nEOF",
    "cat <<EOF > src/a.rs\nx\nEOF",
    // Inline code.
    "python3 -c 'open(\"src/a.rs\", \"w\").write(\"x\")'",
    "python -c \"import pathlib; pathlib.Path('tests/t.rs').write_text('x')\"",
    "node -e 'require(\"fs\").writeFileSync(\"src/a.rs\", \"x\")'",
    "python3 - <<'EOF'\nopen('src/a.rs', 'w').write('x')\nEOF",
    // patch and git apply onto tracked files.
    "patch -p1 < $TMPDIR/x.patch",
    "patch src/a.rs $TMPDIR/x.patch",
    "git apply $TMPDIR/x.patch",
    "git apply -R $TMPDIR/x.patch",
    // Wrappers and shell bodies.
    "eval 'echo x > src/a.rs'",
    "printf 'src/a.rs\\n' | xargs tee",
    "env -C src tee a.rs",
    "bash -c 'sed -i s/a/b/ src/a.rs'",
    "'bash' -c 'echo x > src/a.rs'",
    "'env' -C src tee a.rs",
    "printf x | 'xargs' tee",
    "env -S \"bash -c 'echo x > src/a.rs'\"",
    "bash <<'EOF'\necho x > src/a.rs\nEOF",
    // Code read from standard input.
    "echo 'sed -i s/a/b/ src/a.rs' | bash",
    "printf '%s\\n' 'echo x > src/a.rs' | bash -s ignored",
    // A path the hook cannot read.
    "echo x > $TMPDIR/link",
    "TMPDIR=src; echo x > $TMPDIR/a.rs",
    "echo x > '$TMPDIR/a.rs'",
    "echo x > '~/a'",
    "echo x > \"$F\"",
    "cp --target-directory=\"$D\" $TMPDIR/a",
    "cp -t\"$D\" $TMPDIR/a",
    "find src -name a.rs -execdir sed -i s/a/b/ a.rs ';'",
    "$(which tee) src/a.rs",
    // git: an alias may run anything; apply's read-only forms only alone.
    "git -c alias.x='!sed -i s/a/b/ src/a.rs' x",
    "git apply --stat --no-stat $TMPDIR/x.patch",
    // A path built in inline code still names the tracked file.
    "python3 -c 'open(f\"{r}/src/a.rs\",\"w\")'",
];

#[test]
fn each_bash_write_of_a_tracked_file_is_refused_naming_the_file_tools() {
    let w = world(true);
    for command in REFUSED {
        refused(command, w.bash(command), "Edit or Write");
    }
    // The tracked files are unchanged: the hook only reads.
    for f in TRACKED {
        assert_eq!(
            std::fs::read_to_string(w.root.join(f)).unwrap(),
            "a\n",
            "{f}"
        );
    }
}

/// Reads, git's reading commands, writes under `$TMPDIR` or to untracked files, and the kept
/// patch's round trip.
const PASSES: &[&str] = &[
    "cat src/a.rs",
    "grep -n a src/a.rs tests/t.rs",
    "head -n 3 src/a.rs",
    "sed -n 1p src/a.rs",
    "sed s/a/b/ src/a.rs",
    "ls src docs",
    "wc -l < src/a.rs",
    "git status",
    "git diff",
    "git log --oneline -3",
    "git show HEAD:src/a.rs",
    "git diff -- src/a.rs > .makiba-keep/x.patch",
    "git apply -R .makiba-keep/x.patch",
    "git apply .makiba-keep/x.patch",
    "git apply --check $TMPDIR/x.patch",
    "git apply --stat .makiba-keep/x.patch",
    "echo x > $TMPDIR/y",
    "echo x > \"$TMPDIR/y\"",
    "echo x > ${TMPDIR}/y",
    "cargo build 2>&1 | tee $TMPDIR/log",
    "ls 2>/dev/null",
    "cargo test >/dev/null 2>&1",
    "cp $TMPDIR/a $TMPDIR/b",
    "cat src/a.rs > $TMPDIR/a.rs",
    "cat $TMPDIR/a > $TMPDIR/b",
    "mkdir -p $TMPDIR/d",
    "python3 tools/x.py src/a.rs",
    "sed -i s/a/b/ $TMPDIR/a",
    "sed -i -f tools/x.sed $TMPDIR/a",
    "cat x.json | python3 -m json.tool",
    "echo x > target/out.txt",
    "python3 -c 'print(1)'",
    "bash -c 'cat src/a.rs'",
];

#[test]
fn reads_git_commands_and_writes_under_tmpdir_pass() {
    let w = world(true);
    for command in PASSES {
        passes(command, w.bash(command));
    }
}

#[test]
fn making_the_missing_keep_folder_is_refused_naming_tmpdir() {
    let missing = world(false);
    for command in [
        "mkdir .makiba-keep",
        "mkdir -p .makiba-keep/x",
        "git diff -- src/a.rs > .makiba-keep/x.patch",
        "cp $TMPDIR/a .makiba-keep/a",
    ] {
        refused(command, missing.bash(command), "$TMPDIR");
    }
    refused(
        "a Write under the missing keep folder",
        missing.write(".makiba-keep/design.md"),
        "$TMPDIR",
    );
    // Where makibad made it, both pass.
    let present = world(true);
    passes(
        "mkdir -p .makiba-keep",
        present.bash("mkdir -p .makiba-keep"),
    );
    passes(
        "a Write under the keep folder",
        present.write(".makiba-keep/design.md"),
    );
    // A Write of a tracked file is the way, and passes.
    passes("a Write of a tracked file", present.write("src/a.rs"));
}

#[test]
fn the_worker_settings_run_the_hook_on_bash_and_the_registry_names_it() {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/worker/settings.json"),
    )
    .unwrap();
    let settings: Value = serde_json::from_str(&text).unwrap();
    let matcher = settings["hooks"]["PreToolUse"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            e["hooks"].as_array().unwrap().iter().any(|h| {
                h["command"]
                    .as_str()
                    .is_some_and(|c| c.ends_with("hook worker-boundary"))
            })
        })
        .expect("the worker-boundary entry")["matcher"]
        .as_str()
        .unwrap()
        .to_string();
    let tools = matcher
        .trim_start_matches("^(")
        .trim_end_matches(")$")
        .split('|')
        .collect::<Vec<_>>();
    assert!(tools.contains(&"Bash"), "matcher {matcher}");

    let hook = lines::Holder::Hook("worker-boundary");
    assert!(lines::entry(lines::S_27).holders.contains(&hook));
    assert!(
        lines::entry(lines::S_9).holders.contains(&hook),
        "S-9's existing-test part is held by worker-boundary"
    );
    assert!(makiba::hooks::lines_named(Some("worker-boundary")).contains(&lines::S_27));
}
