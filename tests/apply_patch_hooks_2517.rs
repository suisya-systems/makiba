//! Issue 2517: the hooks `worker-boundary` and `tracked-files` understand Codex's file tool,
//! `apply_patch`, by the header lines of its patch (lines L-K4 and L-K5, step S-27).
//!
//! The harness is a small copy of tests/file_tool_chain_push_2204.rs's: the built hooks are driven
//! with the payloads Codex sends (the whole patch in `tool_input.command`), this test writes what
//! the patch would leave, a Bash line runs by `bash -c` in the worktree, and the push check runs in
//! this process.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::{blob_id, certified};
use makiba::lines::{self, Holder};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const PATCH: &str = "apply_patch";

fn git_in(dir: &Path, args: &[&str], stdin: &str) -> String {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    git_in(dir, args, "")
}

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git(&root, &["init", "-q", "-b", "main", "repos/p"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join("b.txt"), "beta\n").unwrap();
        std::fs::write(repo.join("sub/c.txt"), "gamma\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

struct Run {
    task: String,
    branch: String,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    ids: AtomicU64,
}

fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &tree,
        &branch,
        "main",
        &hooks,
    )
    .unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"]);
    Run {
        task: task.into(),
        branch,
        hooks,
        gitdir,
        tree,
        dir,
        home,
        base,
        ids: AtomicU64::new(0),
    }
}

/// A patch of the given lines, between its markers.
fn patch(lines: &[&str]) -> Value {
    json!({"command": format!("*** Begin Patch\n{}\n*** End Patch", lines.join("\n"))})
}

impl Run {
    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    fn put(&self, rel: &str, text: &str) {
        let path = self.tree.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.tree.join(rel)).unwrap()
    }

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    /// The built `makiba hook <name>`: its exit code and standard error.
    fn hook_with(&self, name: &str, payload: &Value, env: &[(&str, &Path)]) -> (i32, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", name])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("CLAUDE_PROJECT_DIR", &self.tree)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_PRIVATE_STRINGS_DIR")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        for (k, v) in env {
            c.env(k, v);
        }
        let mut child = c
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

    /// `worker-boundary` on a patch.
    fn boundary(&self, input: &Value) -> (i32, String) {
        let payload = self.payload("PreToolUse", PATCH, input, "toolu_b");
        self.hook_with("worker-boundary", &payload, &[])
    }

    /// `worker-boundary` refuses the patch under `line`, with `words` in its reason.
    fn boundary_refuses(&self, input: &Value, line: &str, words: &str) {
        let (code, err) = self.boundary(input);
        assert_eq!(code, 2, "{input} passed");
        assert!(
            err.contains(&format!("(line {line}: ")) && err.contains(words),
            "{input}: not {line} with {words:?}: {err}"
        );
    }

    /// `tracked-files` on one event of the call `id`.
    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook_with("tracked-files", &self.payload(event, tool, input, id), &[])
    }

    fn passes(&self, event: &str, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook(event, tool, input, id);
        assert_eq!(code, 0, "{event} of {tool} {input}: {err}");
    }

    /// A whole call: its pre-hook, which must pass, `act`, and its post-hook's answer.
    fn call(&self, tool: &str, input: &Value, act: impl FnOnce()) -> (i32, String) {
        let id = self.id();
        self.passes("PreToolUse", tool, input, &id);
        act();
        self.hook("PostToolUse", tool, input, &id)
    }

    /// A whole call of the patch `lines`, whose post-hook must pass.
    fn patched(&self, lines: &[&str], act: impl FnOnce()) {
        let (code, err) = self.call(PATCH, &patch(lines), act);
        assert_eq!(code, 0, "the post-hook of {lines:?}: {err}");
    }

    fn sh(&self, command: &str) {
        let ok = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "{command:?} failed");
    }

    /// A whole Bash call.
    fn bash(&self, command: &str) -> (i32, String) {
        self.call("Bash", &json!({"command": command}), || self.sh(command))
    }

    fn bash_passes(&self, command: &str) {
        let (code, err) = self.bash(command);
        assert_eq!(code, 0, "{command:?}: {err}");
    }

    fn push(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            &git(&self.tree, &["rev-parse", "HEAD"]),
            &Ledger::default(),
        )
        .unwrap()
    }

    /// The certified raw ids, each with its source's.
    fn certs(&self) -> Vec<(String, Option<String>)> {
        certified(&self.dir)
            .into_iter()
            .map(|c| (c.raw, c.source.map(|(raw, _)| raw)))
            .collect()
    }

    /// The names of the records in `sub` (`inflight` or `done`).
    fn records(&self, sub: &str) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(self.dir.join(sub))
            .into_iter()
            .flatten()
            .flatten()
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    /// A commit no trusted tree holds, whose a.txt is `text`.
    fn stray_commit(&self, text: &str) -> String {
        let blob = git_in(&self.tree, &["hash-object", "-w", "--stdin"], text);
        let tree = git_in(
            &self.tree,
            &["mktree"],
            &format!("100644 blob {blob}\ta.txt\n"),
        );
        git(&self.tree, &["commit-tree", "-m", "stray", &tree])
    }
}

fn id_of(text: &str) -> String {
    blob_id(text.as_bytes())
}

// --- worker-boundary --------------------------------------------------------------------------

#[test]
fn a_patch_inside_the_worktree_passes() {
    let r = run("b1");
    let abs = |rel: &str| r.tree.join(rel).display().to_string();
    let lines = |f: &dyn Fn(&str) -> String| {
        json!({"command": format!(
            "*** Begin Patch\n*** Add File: {}\n+one\n+\n*** Update File: {}\n@@ fn x()\n one\n\
             -two\n+TWO\n\n@@\n+end\n*** End of File\n*** Delete File: {}\n*** Update File: {}\n\
             *** Move to: {}\n@@\n-gamma\n+GAMMA\n*** End Patch\n",
            f("new/n.txt"), f("a.txt"), f("b.txt"), f("sub/c.txt"), f("sub/d.txt")
        )})
    };
    for input in [lines(&|n| n.to_string()), lines(&abs)] {
        let (code, err) = r.boundary(&input);
        assert_eq!(code, 0, "{input}: {err}");
    }
    // A header's words in a body name nothing.
    let input = patch(&[
        "*** Add File: n.txt",
        "+*** Add File: /etc/x",
        "+*** End Patch",
        "*** Update File: a.txt",
        "@@",
        " *** Delete File: /etc/x",
        "-*** Move to: /etc/x",
        "+*** Update File: /etc/x",
    ]);
    let (code, err) = r.boundary(&input);
    assert_eq!(code, 0, "{input}: {err}");
}

#[test]
fn a_patch_that_names_one_path_outside_the_worktree_is_refused_whole() {
    let r = run("b2");
    let away = root().join("away");
    std::fs::create_dir_all(&away).unwrap();
    std::fs::write(away.join("f.txt"), "f\n").unwrap();
    std::os::unix::fs::symlink(&away, r.tree.join("out")).unwrap();
    std::os::unix::fs::symlink(away.join("f.txt"), r.tree.join("ln.txt")).unwrap();
    let abs = away.join("f.txt").display().to_string();
    let plans = r.home.join(".claude/plans/p.md").display().to_string();
    for name in [abs.as_str(), "out/f.txt", "ln.txt", plans.as_str()] {
        let sections = [
            format!("*** Add File: {name}\n+x"),
            format!("*** Update File: {name}\n@@\n-f\n+F"),
            format!("*** Delete File: {name}"),
            format!("*** Update File: {name}\n*** Move to: in.txt\n@@\n-f\n+F"),
            format!("*** Update File: sub/c.txt\n*** Move to: {name}\n@@\n-gamma\n+G"),
        ];
        for bad in &sections {
            // First, last, and between two that are fine.
            for lines in [
                vec![bad.as_str(), "*** Add File: n.txt", "+n"],
                vec!["*** Add File: n.txt", "+n", bad.as_str()],
                vec![
                    "*** Update File: a.txt",
                    "@@",
                    "-alpha",
                    "+A",
                    bad.as_str(),
                    "*** Delete File: b.txt",
                ],
            ] {
                r.boundary_refuses(&patch(&lines), "L-K4", name);
            }
        }
    }
    // A relative name is read in the payload's folder.
    let mut payload = r.payload(
        "PreToolUse",
        PATCH,
        &patch(&["*** Delete File: f.txt"]),
        "t",
    );
    payload["cwd"] = json!(away);
    let (code, err) = r.hook_with("worker-boundary", &payload, &[]);
    assert!(code == 2 && err.contains("(line L-K4: "), "{code} {err}");
    payload["cwd"] = json!(r.tree.join("sub"));
    let (code, err) = r.hook_with("worker-boundary", &payload, &[]);
    assert_eq!(code, 0, "{err}");
    // Without the agent's folder nothing passes.
    let payload = r.payload(
        "PreToolUse",
        PATCH,
        &patch(&["*** Delete File: a.txt"]),
        "t",
    );
    let (code, err) = r.hook_with(
        "worker-boundary",
        &payload,
        &[("CLAUDE_PROJECT_DIR", Path::new(""))],
    );
    assert!(code == 2 && err.contains("(line L-K4: "), "{code} {err}");
}

#[test]
fn a_patch_that_names_a_locked_file_or_the_missing_keep_folder_is_refused_whole() {
    let r = run("b3");
    std::fs::create_dir_all(r.tree.join(".claude")).unwrap();
    std::os::unix::fs::symlink(".mcp.json", r.tree.join("alias.json")).unwrap();
    r.put("real.json", "{}\n");
    std::os::unix::fs::symlink("../real.json", r.tree.join(".claude/settings.local.json")).unwrap();
    for name in [
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".mcp.json",
        "alias.json",
        "real.json",
    ] {
        for bad in [
            format!("*** Add File: {name}\n+x"),
            format!("*** Update File: {name}\n@@\n-f\n+F"),
            format!("*** Delete File: {name}"),
            format!("*** Update File: {name}\n*** Move to: in.txt\n@@\n-f\n+F"),
            format!("*** Update File: sub/c.txt\n*** Move to: {name}\n@@\n-gamma\n+G"),
        ] {
            r.boundary_refuses(
                &patch(&["*** Add File: n.txt", "+n", &bad]),
                "L-K5",
                "configures this agent",
            );
        }
    }
    let keep = r.tree.join(".makiba-keep");
    let in_keep = patch(&[
        "*** Add File: n.txt",
        "+n",
        "*** Add File: .makiba-keep/d.md",
        "+d",
    ]);
    if keep.exists() {
        std::fs::remove_dir(&keep).unwrap();
    }
    r.boundary_refuses(&in_keep, "S-27", ".makiba-keep");
    std::fs::create_dir(&keep).unwrap();
    let (code, err) = r.boundary(&in_keep);
    assert_eq!(code, 0, "{err}");
}

/// Each form outside the accepted one, with words of its refusal.
fn malformed() -> Vec<(String, &'static str)> {
    let whole = |body: &str| format!("*** Begin Patch\n{body}\n*** End Patch");
    let add = "*** Add File: n.txt\n+n";
    let up = "*** Update File: a.txt\n@@\n-alpha\n+A";
    let header = "accepted headers";
    let many: Vec<String> = (0..101).map(|n| format!("*** Delete File: f{n}")).collect();
    vec![
        (whole(&format!("{add}\n*** Copy File: b.txt")), header),
        (whole(&format!("{up}\n*** Copy File: b.txt")), header),
        (whole(&format!("*** Environment ID: main\n{add}")), header),
        (whole(&format!("{add}\n *** Delete File: b.txt")), header),
        (whole(&format!("{add}\n\t*** Delete File: b.txt")), header),
        (
            whole(&format!("{add}\n\u{a0}*** Delete File: b.txt")),
            header,
        ),
        (whole("  *** Delete File: b.txt"), header),
        (whole(&format!("{add}\n\n*** Delete File: b.txt")), header),
        (whole(&format!("{up}\n\t*** Delete File: b.txt")), header),
        (whole(&format!("{add}\njunk")), header),
        (whole("*** delete file: b.txt"), header),
        (whole("*** Delete File:b.txt"), header),
        (whole(&format!("{add}\n*** End Patch\n{up}")), header),
        (whole(&format!("{add}\n*** Move to: m.txt")), header),
        (whole("*** Delete File: b.txt\n*** Move to: m.txt"), header),
        (whole(&format!("{up}\n*** Move to: m.txt")), header),
        (
            whole("*** Update File: a.txt\n*** Move to: m.txt\n*** Move to: o.txt\n@@\n+x"),
            header,
        ),
        (format!("text\n{}", whole(add)), "first line"),
        (format!("\n{}", whole(add)), "first line"),
        (format!(" {}", whole(add)), "first line"),
        (format!("<<'EOF'\n{}\nEOF", whole(add)), "first line"),
        (whole(add).replace('\n', "\r\n"), "first line"),
        (String::new(), "first line"),
        (format!("{}\ntext", whole(add)), "last line"),
        (format!("{}\n\n", whole(add)), "last line"),
        (format!("*** Begin Patch\n{add}"), "last line"),
        ("*** Begin Patch".into(), "last line"),
        ("*** Begin Patch\n*** End Patch".into(), "names no file"),
        (whole("*** Add File: \n+n"), "names no file"),
        (whole("*** Delete File: b.txt\r"), "white space"),
        (whole("*** Delete File: b.txt "), "white space"),
        (whole("*** Delete File:  b.txt"), "white space"),
        (whole("*** Delete File: b.txt\u{a0}"), "white space"),
        (whole("*** Delete File: b\t.txt"), "control character"),
        (whole("*** Delete File: b\u{85}.txt"), "control character"),
        (whole("*** Delete File: ../b.txt"), "part"),
        (whole("*** Delete File: sub/../b.txt"), "part"),
        (whole("*** Delete File: ./b.txt"), "part"),
        (whole("*** Delete File: sub//c.txt"), "part"),
        (whole("*** Delete File: sub/"), "part"),
        (whole("*** Delete File: /"), "part"),
        (whole(&format!("{up}\n{up}")), "same file"),
        (
            whole("*** Add File: a.txt\n+a\n*** Delete File: a.txt"),
            "same file",
        ),
        (
            whole("*** Update File: a.txt\n*** Move to: a.txt\n@@\n+x"),
            "same file",
        ),
        (whole(&many.join("\n")), "more than 100 files"),
    ]
}

#[test]
fn a_malformed_patch_is_refused_by_the_boundary() {
    let r = run("b4");
    for (text, words) in malformed() {
        r.boundary_refuses(&json!({"command": text}), "L-K11", words);
    }
    let hundred: Vec<String> = (0..100).map(|n| format!("*** Delete File: f{n}")).collect();
    let hundred: Vec<&str> = hundred.iter().map(String::as_str).collect();
    let (code, err) = r.boundary(&patch(&hundred));
    assert_eq!(code, 0, "100 files: {err}");
    r.boundary_refuses(&json!({}), "L-K11", "no patch text");
    r.boundary_refuses(&json!({"command": ["x"]}), "L-K11", "no patch text");
    let fine = patch(&["*** Delete File: a.txt"]);
    for (key, value, words) in [
        ("cwd", json!("sub"), "cwd"),
        ("cwd", Value::Null, "cwd"),
        ("tool_target_is_remote", json!(true), "not on this machine"),
        ("tool_target_is_remote", json!("no"), "not on this machine"),
    ] {
        let mut payload = r.payload("PreToolUse", PATCH, &fine, "t");
        payload[key] = value;
        for (hook, line) in [("worker-boundary", "L-K11"), ("tracked-files", "S-27")] {
            let (code, err) = r.hook_with(hook, &payload, &[]);
            assert!(
                code == 2 && err.contains(&format!("(line {line}: ")) && err.contains(words),
                "{hook} {key}: {code} {err}"
            );
        }
    }
    let mut payload = r.payload("PreToolUse", PATCH, &fine, "t");
    payload["tool_target_is_remote"] = json!(false);
    let (code, err) = r.hook_with("worker-boundary", &payload, &[]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_patch_is_refused_where_known_private_strings_are_checked() {
    let r = run("b5");
    let payload = r.payload(
        "PreToolUse",
        PATCH,
        &patch(&["*** Delete File: a.txt"]),
        "t",
    );
    let env = [("MAKIBA_PRIVATE_STRINGS_DIR", r.home.as_path())];
    let (code, err) = r.hook_with("worker-boundary", &payload, &env);
    assert!(code == 2 && err.contains("(line L-K15: "), "{code} {err}");
}

// --- tracked-files and the push ---------------------------------------------------------------

/// The bytes a patch left stay, every path it wrote is recorded, and the push lets them through.
#[test]
fn a_patch_of_several_files_is_accepted_recorded_and_pushes() {
    let r = run("t1");
    std::os::unix::fs::symlink("b.txt", r.tree.join("ln")).unwrap();
    r.patched(
        &[
            "*** Add File: new/n.txt",
            "+new",
            "*** Update File: a.txt",
            "@@",
            "-alpha",
            "+ALPHA",
            "*** Update File: ln",
            "@@",
            "-beta",
            "+BETA",
            "*** Update File: sub/c.txt",
            "*** Move to: sub/d.txt",
            "@@",
            "-gamma",
            "+GAMMA",
        ],
        || {
            r.put("new/n.txt", "new\n");
            r.put("a.txt", "ALPHA\n");
            r.put("ln", "BETA\n");
            r.put("sub/d.txt", "GAMMA\n");
            std::fs::remove_file(r.tree.join("sub/c.txt")).unwrap();
        },
    );
    assert_eq!(
        r.certs(),
        [
            (id_of("new\n"), None),
            (id_of("ALPHA\n"), Some(id_of("alpha\n"))),
            (id_of("BETA\n"), Some(id_of("beta\n"))),
            (id_of("GAMMA\n"), Some(id_of("gamma\n"))),
        ]
    );
    assert!(r.records("inflight").is_empty() && r.records("done").is_empty());
    r.bash_passes("git add -A a.txt b.txt new sub && git commit -qm one");
    assert_eq!(r.read("new/n.txt"), "new\n");
    assert_eq!(r.read("a.txt"), "ALPHA\n");
    assert_eq!(r.read("b.txt"), "BETA\n");
    assert_eq!(r.read("sub/d.txt"), "GAMMA\n");
    assert!(!r.tree.join("sub/c.txt").exists());
    assert_eq!(r.push(), None);
    // A later patch goes on from what an earlier one left, and a deletion stays.
    r.patched(
        &[
            "*** Delete File: b.txt",
            "*** Update File: a.txt",
            "@@",
            "-ALPHA",
            "+Alpha",
        ],
        || {
            std::fs::remove_file(r.tree.join("b.txt")).unwrap();
            r.put("a.txt", "Alpha\n");
        },
    );
    r.bash_passes("git add -A a.txt b.txt && git commit -qm two");
    assert!(!r.tree.join("b.txt").exists());
    assert_eq!(r.push(), None);
}

#[test]
fn a_bash_change_of_a_tracked_file_is_still_put_back() {
    let r = run("t2");
    let (code, err) = r.bash("printf x > a.txt");
    assert!(code == 2 && err.contains("a.txt"), "{code} {err}");
    assert_eq!(r.read("a.txt"), "alpha\n");
    // Also what a patch wrote just before, a new file of its own included.
    r.patched(
        &[
            "*** Update File: a.txt",
            "@@",
            "-alpha",
            "+ALPHA",
            "*** Add File: n.txt",
            "+n",
        ],
        || {
            r.put("a.txt", "ALPHA\n");
            r.put("n.txt", "n\n");
        },
    );
    let (code, err) = r.bash("printf x > a.txt; printf y > n.txt");
    assert!(
        code == 2 && err.contains("a.txt") && err.contains("n.txt"),
        "{code} {err}"
    );
    assert_eq!(r.read("a.txt"), "ALPHA\n");
    assert_eq!(r.read("n.txt"), "n\n");
    assert_eq!(r.certs().len(), 2);
}

/// A patch typed in a shell command is a call inside that Bash call. The bytes the patch gives are
/// certified and stay; what it removes is put back, as nothing vouches for a removal there.
#[test]
fn a_patch_with_a_bash_call_in_flight_certifies_its_own_bytes_alone() {
    let outer = json!({"command": "apply_patch <<'EOF'\nx\nEOF"});
    let inner = patch(&[
        "*** Update File: a.txt",
        "@@",
        "-alpha",
        "+ALPHA",
        "*** Delete File: b.txt",
    ]);
    // A Bash call that starts while the patch runs counts too.
    for (task, bash_first) in [("t3", true), ("t3-later", false)] {
        let r = run(task);
        let mut calls = [
            ("Bash", &outer, "toolu_outer"),
            (PATCH, &inner, "toolu_inner"),
        ];
        if !bash_first {
            calls.reverse();
        }
        for (tool, input, id) in calls {
            r.passes("PreToolUse", tool, input, id);
        }
        r.put("a.txt", "ALPHA\n");
        std::fs::remove_file(r.tree.join("b.txt")).unwrap();
        r.passes("PostToolUse", PATCH, &inner, "toolu_inner");
        let (code, err) = r.hook("PostToolUse", "Bash", &outer, "toolu_outer");
        assert!(code == 2 && err.contains("b.txt"), "{task}: {code} {err}");
        assert_eq!(r.read("a.txt"), "ALPHA\n", "{task}");
        assert_eq!(r.read("b.txt"), "beta\n", "{task}");
        assert_eq!(
            r.certs(),
            [(id_of("ALPHA\n"), Some(id_of("alpha\n")))],
            "{task}"
        );
    }
}

#[test]
fn a_patch_that_failed_or_changed_nothing_certifies_nothing() {
    let r = run("t4");
    let up = patch(&["*** Update File: a.txt", "@@", "-alpha", "+ALPHA"]);
    r.passes("PreToolUse", PATCH, &up, "toolu_failed");
    r.put("a.txt", "ALPHA\n");
    r.passes("PostToolUseFailure", PATCH, &up, "toolu_failed");
    assert_eq!(r.certs(), []);
    // Bytes no file tool wrote, which a git step brought: an Add that leaves them, and one that
    // removes another file and leaves it, vouch for nothing.
    let stray = r.stray_commit("stray\n");
    r.bash_passes(&format!("git checkout {stray} -- a.txt"));
    r.patched(&["*** Add File: a.txt", "+stray"], || {});
    r.patched(&["*** Delete File: a.txt"], || {});
    assert_eq!(r.certs(), []);
    r.bash_passes("git add a.txt && git commit -qm stray");
    let why = r.push().expect("the push let stray bytes through");
    assert!(why.contains("a.txt"), "{why}");
}

#[test]
fn an_update_of_content_the_push_does_not_trust_does_not_push() {
    let r = run("t5");
    let stray = r.stray_commit("stray\n");
    r.bash_passes(&format!("git checkout {stray} -- a.txt"));
    r.patched(
        &[
            "*** Update File: a.txt",
            "*** Move to: m.txt",
            "@@",
            "+more",
        ],
        || {
            r.put("m.txt", "stray\nmore\n");
            std::fs::remove_file(r.tree.join("a.txt")).unwrap();
        },
    );
    assert_eq!(
        r.certs(),
        [(id_of("stray\nmore\n"), Some(id_of("stray\n")))]
    );
    r.bash_passes("git add -A a.txt m.txt && git commit -qm moved");
    let why = r.push().expect("the push let a stray source through");
    assert!(why.contains("m.txt"), "{why}");
}

#[test]
fn a_malformed_or_outside_patch_is_refused_and_registers_nothing() {
    let r = run("t6");
    let mut refused: Vec<(Value, &str)> = malformed()
        .into_iter()
        .map(|(text, words)| (json!({"command": text}), words))
        .collect();
    refused.push((
        patch(&["*** Add File: n.txt", "+n", "*** Add File: /etc/x", "+x"]),
        "outside the worktree",
    ));
    for (input, words) in refused {
        let (code, err) = r.hook("PreToolUse", PATCH, &input, &r.id());
        assert!(
            code == 2 && err.contains("(line S-27: ") && err.contains(words),
            "{input}: {code} {err}"
        );
        assert!(r.records("inflight").is_empty(), "{input}");
    }
    // Nothing holds judging: a git step right after is judged and accepted at once.
    let stray = r.stray_commit("stray\n");
    r.bash_passes(&format!("git checkout {stray} -- a.txt"));
    assert!(r.records("done").is_empty());
    assert_eq!(r.read("a.txt"), "stray\n");
}

/// A patch another hook refused is marked once, and the mark covers all its records.
#[test]
fn a_refused_patch_holds_judging_until_stale_and_never_counts() {
    let r = run("t7");
    let input = patch(&["*** Delete File: b.txt", "*** Add File: .mcp.json", "+{}"]);
    r.passes("PreToolUse", PATCH, &input, "toolu_locked");
    assert_eq!(r.records("inflight").len(), 2);
    let payload = r.payload("PreToolUse", PATCH, &input, "toolu_locked");
    let (code, err) = r.hook_with("worker-boundary", &payload, &[]);
    assert!(code == 2 && err.contains("(line L-K5: "), "{code} {err}");
    assert!(r.dir.join("refused/toolu_locked").exists());
    let stray = r.stray_commit("stray\n");
    r.bash_passes(&format!("git checkout {stray} -- a.txt"));
    assert_eq!(r.records("done").len(), 1, "judged beside a fresh record");
    let inflight = r.records("inflight");
    assert_eq!(inflight.len(), 2);
    let record = |f: &str| r.dir.join("inflight").join(f);
    for f in &inflight {
        let mut v: Value = serde_json::from_slice(&std::fs::read(record(f)).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
        std::fs::write(record(f), v.to_string()).unwrap();
    }
    r.bash_passes("git status");
    assert!(r.records("done").is_empty());
    assert_eq!(r.read("a.txt"), "stray\n");
    for f in &inflight {
        let v: Value = serde_json::from_slice(&std::fs::read(record(f)).unwrap()).unwrap();
        assert_eq!(
            v["judged"],
            json!(false),
            "{f} was judged as a call that ran"
        );
    }
}

/// The records in flight: one of the call `current` where it names one, and beside it nothing, or
/// for each id of `twice` the two records of its first patch, replaced and granted nothing.
fn holds_only(r: &Run, twice: &[&str], current: Option<&str>) {
    let read = |f: &String| -> Value {
        serde_json::from_slice(&std::fs::read(r.dir.join("inflight").join(f)).unwrap()).unwrap()
    };
    let all: Vec<Value> = r.records("inflight").iter().map(read).collect();
    let (kept, live): (Vec<&Value>, Vec<&Value>) =
        all.iter().partition(|v| v["replaced"] == json!(true));
    let live: Vec<&str> = live.iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(live, Vec::from_iter(current), "{all:?}");
    if kept.is_empty() {
        return;
    }
    let mut first: Vec<(&str, &str)> = kept
        .iter()
        .map(|v| (v["id"].as_str().unwrap(), v["file"].as_str().unwrap()))
        .collect();
    first.sort();
    let mut wanted: Vec<(&str, &str)> = twice
        .iter()
        .flat_map(|id| [(*id, "a.txt"), (*id, "b.txt")])
        .collect();
    wanted.sort();
    assert_eq!(first, wanted, "{all:?}");
    for v in kept {
        assert_eq!(v["stale"], json!(true), "{v}");
        for grant in ["git_only", "generator"] {
            assert_ne!(v[grant], json!(true), "{v}");
        }
    }
}

/// The second registration of a call id takes the place of the whole first one.
#[test]
fn a_call_id_registered_again_keeps_nothing_of_the_first_patch() {
    let r = run("t8");
    let mut twice = Vec::new();
    let up = |names: &[&str]| {
        let sections: Vec<String> = names
            .iter()
            .map(|n| format!("*** Update File: {n}\n@@\n+more"))
            .collect();
        patch(&sections.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let two = up(&["a.txt", "b.txt"]);
    // One of the two again, then one that is neither.
    for (id, name) in [("toolu_fewer", "a.txt"), ("toolu_other", "sub/c.txt")] {
        let (a, b, own) = (r.read("a.txt"), r.read("b.txt"), r.read(name));
        let before = r.certs().len();
        let second = up(&[name]);
        r.passes("PreToolUse", PATCH, &two, id);
        r.passes("PreToolUse", PATCH, &second, id);
        twice.push(id);
        holds_only(&r, &twice, Some(id));
        r.put("a.txt", "changed\n");
        r.put("b.txt", "changed\n");
        let new = format!("{own}more\n");
        r.put(name, &new);
        let (code, err) = r.hook("PostToolUse", PATCH, &second, id);
        assert!(code == 2 && err.contains("b.txt"), "{id}: {code} {err}");
        assert_eq!(r.read(name), new, "{id}");
        assert_eq!(r.read("b.txt"), b, "{id}");
        if name != "a.txt" {
            assert_eq!(r.read("a.txt"), a, "{id}");
        }
        assert_eq!(
            r.certs()[before..],
            [(id_of(&new), Some(id_of(&own)))],
            "{id}"
        );
        holds_only(&r, &twice, None);
    }
    // A Bash call as the second registration.
    let (a, before) = (r.read("a.txt"), r.certs());
    let line = json!({"command": "true"});
    r.passes("PreToolUse", PATCH, &two, "toolu_bash");
    r.passes("PreToolUse", "Bash", &line, "toolu_bash");
    r.put("a.txt", "changed\n");
    let (code, err) = r.hook("PostToolUse", "Bash", &line, "toolu_bash");
    assert!(code == 2 && err.contains("a.txt"), "{code} {err}");
    assert_eq!(r.read("a.txt"), a);
    assert_eq!(r.certs(), before);
    twice.push("toolu_bash");
    holds_only(&r, &twice, None);
}

#[test]
fn s27_names_apply_patch_and_this_test_holds_it_and_lk4() {
    let e = lines::entry(lines::S_27);
    assert!(e.statement.contains("apply_patch"), "{}", e.statement);
    let this = "tests/apply_patch_hooks_2517.rs";
    let here = |h: &Holder| matches!(h, Holder::Test { file, .. } if *file == this);
    assert!(e.holders.iter().any(here), "S-27's holders");
    assert!(
        lines::entry(lines::L_K4).holders.iter().any(here),
        "L-K4's holders"
    );
}
