//! Issue 306: a refusal names the rule that stopped the command.
//!
//! - Every refusal by a makiba hook names the hook, the line it holds (its id and its statement
//!   from src/lines.rs, Issue 1128) and the part of the command or input that matched, in the form
//!   `makiba: refused by hook <name> (line <id>: <statement>): <reason>. Matched: "<text>"`.
//!   It names no path under docs/. A refusal of every hook that can refuse is checked.
//! - The secret scanner's refusal names the file, line and shape, never the token itself.
//! - src/lines.rs (`SILENT_DENY_RULES`) lists every `permissions.deny` rule of the roles' settings,
//!   which Claude Code refuses with no reason, and says why it stays; no role keeps a rule on
//!   `git commit` text (Issue 300: git's own prepare-commit-msg and the no-verify hooks hold
//!   the flag, and name their rule).

use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ROLES: [&str; 3] = ["worker", "secretary", "curator"];

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
}

/// The folders a hook run sees.
struct Place {
    _dir: tempfile::TempDir,
    home: PathBuf,
    worktree: PathBuf,
    workers: PathBuf,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let p = Place {
            home: base.join("home"),
            worktree: base.join("workers/t1"),
            workers: base.join("workers"),
            _dir: dir,
        };
        for d in [&p.home, &p.worktree] {
            std::fs::create_dir_all(d).unwrap();
        }
        p
    }

    /// The exit code and standard error of `makiba hook <args>` on `stdin`.
    fn run(&self, args: &[&str], stdin: &[u8]) -> (i32, String) {
        self.run_with(args, stdin, &[])
    }

    /// [`Place::run`] with `env` added to the hook's environment.
    fn run_with(&self, args: &[&str], stdin: &[u8], env: &[(&str, &Path)]) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .arg("hook")
            .args(args)
            .envs(env.iter().copied())
            .env("HOME", &self.home)
            .env("MAKIBA_WORKERS_DIR", &self.workers)
            .env("MAKIBA_DOCS_DIR", self.home.join("docs"))
            .env("CLAUDE_PROJECT_DIR", &self.worktree)
            // The place lies in the temporary folder, which the secretary's boundary lets through.
            .env_remove("TMPDIR")
            .env_remove("MAKIBA_SECRETARY_MEMORY")
            .env_remove("MAKIBA_TRACKED")
            .current_dir(&self.worktree)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn makiba");
        let _ = child.stdin.take().unwrap().write_all(stdin);
        let out = child.wait_with_output().expect("wait for makiba");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// `git <args>` in the worktree.
    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.worktree)
            .stdout(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }
}

/// The hooks `makiba hook` lists that can refuse: all but the three that only print or record,
/// and, off Linux, the one that reads git's argv.
fn refusing_hooks(p: &Place) -> BTreeSet<String> {
    let (_, usage) = p.run(&["no-such-hook"], b"");
    let list = usage
        .split_once('<')
        .and_then(|(_, rest)| rest.split_once('>'))
        .unwrap_or_else(|| panic!("no list of hooks: {usage}"))
        .0;
    list.split('|')
        .filter(|n| !["premise-check", "conversation-language", "auto-refused"].contains(n))
        .filter(|n| cfg!(target_os = "linux") || *n != "prepare-commit-msg")
        .map(str::to_string)
        .collect()
}

/// The answer of `hook tracked-files` after the Bash call `command`, which changed the tracked
/// `a.txt` of a run repository of its own (its git folder outside the worktree, as makibad makes
/// it); the call's pre-hook must pass.
fn tracked_files_refusal(p: &Place, command: &str) -> (i32, String) {
    let tree = p.home.join("run-tree");
    let gitdir = p.home.join("run-git");
    std::fs::create_dir_all(&tree).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@e"])
            .args(args)
            .env("HOME", &p.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&tree)
            .stdout(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "--separate-git-dir", gitdir.to_str().unwrap()]);
    std::fs::write(tree.join("a.txt"), "a\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "a"]);
    let dir = p.home.join("tracked");
    let env = [
        ("MAKIBA_TRACKED_DIR", dir.as_path()),
        ("MAKIBA_RUN_GIT", gitdir.as_path()),
        ("MAKIBA_RUN_TREE", tree.as_path()),
    ];
    let payload = |event: &str| {
        json!({
            "hook_event_name": event, "tool_name": "Bash", "tool_input": {"command": command},
            "tool_use_id": "toolu_1", "cwd": tree, "session_id": "s",
        })
        .to_string()
        .into_bytes()
    };
    let pre = p.run_with(&["tracked-files"], &payload("PreToolUse"), &env);
    assert_eq!(pre.0, 0, "the pre-hook of {command:?}: {}", pre.1);
    std::fs::write(tree.join("a.txt"), "b\n").unwrap();
    p.run_with(&["tracked-files"], &payload("PostToolUse"), &env)
}

fn bash(command: &str) -> Vec<u8> {
    json!({"tool_name": "Bash", "tool_input": {"command": command}})
        .to_string()
        .into_bytes()
}

/// The statement of line or step `id`, kept in src/lines.rs (Issue 1127).
fn statement(id: &str) -> Option<&'static str> {
    makiba::lines::ENTRIES
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.statement)
}

/// The text after `Matched: "` up to the last quote of the refusal, or `None`.
fn matched(err: &str) -> Option<&str> {
    let at = err.find("Matched: \"")? + "Matched: \"".len();
    let rest = &err[at..];
    Some(&rest[..rest.rfind('"')?])
}

/// Checks one refusal; returns what is wrong with it.
fn check(
    what: &str,
    (code, err): (i32, String),
    hook: &str,
    line: &str,
    expect_matched: &str,
) -> Vec<String> {
    let mut wrong = Vec::new();
    if code == 0 {
        wrong.push(format!("{what}: not refused"));
        return wrong;
    }
    if !err.contains("makiba: refused") {
        wrong.push(format!("{what}: no \"makiba: refused\": {err}"));
    }
    if !err.contains(&format!("by hook {hook} ")) {
        wrong.push(format!("{what}: does not name the hook {hook}: {err}"));
    }
    match statement(line) {
        None => wrong.push(format!("{what}: {line} is not an entry of src/lines.rs")),
        Some(s) if !err.contains(&format!("(line {line}: {s})")) => wrong.push(format!(
            "{what}: does not name the line {line} with its statement: {err}"
        )),
        Some(_) => {}
    }
    if err.contains("docs/") {
        wrong.push(format!("{what}: names a path under docs/: {err}"));
    }
    match matched(&err) {
        Some(m) if m.contains(expect_matched) => {}
        _ => wrong.push(format!(
            "{what}: the matched text does not hold {expect_matched:?}: {err}"
        )),
    }
    wrong
}

#[test]
fn each_hooks_refusal_names_the_hook_the_line_and_what_matched() {
    let p = Place::new();
    let mut wrong = Vec::new();
    // The secretary's and the curator's no-verify hook reads the commit flag in the text; the
    // worker's (Issue 300) leaves it to git's prepare-commit-msg and still refuses the others.
    let bash_cases: [(&str, &str, &str, &str); 7] = [
        ("deny-base", "hc list", "L-N2", "hc"),
        ("deny-push", "git push origin main", "L-K2", "git push"),
        (
            "deny-dangerous-git",
            "git reset --hard HEAD~1",
            "L-K3",
            "reset --hard",
        ),
        ("deny-no-verify", "git commit -n -m x", "L-K3", "-n"),
        (
            "deny-no-verify-code-run",
            "git push --no-verify origin x",
            "L-K3",
            "--no-verify",
        ),
        (
            "merge-gate",
            "gh pr merge 5 --squash",
            "L-K9",
            "gh pr merge",
        ),
        (
            "deny-push",
            "gh issue create --title x --body y",
            "L-K2",
            "issue",
        ),
    ];
    let mut covered = BTreeSet::new();
    for (hook, command, line, m) in bash_cases {
        covered.insert(hook.to_string());
        wrong.extend(check(
            command,
            p.run(&[hook], &bash(command)),
            hook,
            line,
            m,
        ));
    }
    // A recursive delete naming the folder of worktrees.
    let workers = p.workers.display().to_string();
    let delete = format!("rm -rf {workers}/t2");
    wrong.extend(check(
        &delete,
        p.run(&["deny-workers-delete"], &bash(&delete)),
        "deny-workers-delete",
        "L-K6",
        &workers,
    ));
    // A write outside the agent's folder, and a write of its settings.
    let outside = p.home.join("x.txt").display().to_string();
    let write = |path: &str| {
        json!({"tool_name": "Write", "tool_input": {"file_path": path, "content": "x"}})
            .to_string()
            .into_bytes()
    };
    wrong.extend(check(
        "a write outside",
        p.run(&["worker-boundary"], &write(&outside)),
        "worker-boundary",
        "L-K4",
        &outside,
    ));
    let own = p
        .worktree
        .join(".claude/settings.json")
        .display()
        .to_string();
    wrong.extend(check(
        "a write of the settings",
        p.run(&["worker-boundary"], &write(&own)),
        "worker-boundary",
        "L-K5",
        ".claude/settings.json",
    ));
    // A subagent in the foreground.
    let task = json!({"tool_name": "Task", "tool_input": {"prompt": "x"}})
        .to_string()
        .into_bytes();
    wrong.extend(check(
        "a foreground Task",
        p.run(&["deny-foreground-subagent"], &task),
        "deny-foreground-subagent",
        "L-K8",
        "run_in_background",
    ));
    // A payload a hook cannot read.
    wrong.extend(check(
        "a broken payload",
        p.run(&["deny-push"], b"not json{"),
        "deny-push",
        "L-K11",
        "payload",
    ));
    covered.extend(
        [
            "deny-workers-delete",
            "worker-boundary",
            "deny-foreground-subagent",
        ]
        .map(String::from),
    );
    // A write outside the secretary's folders.
    covered.insert("secretary-boundary".into());
    wrong.extend(check(
        "the secretary's write outside",
        p.run(&["secretary-boundary"], &write(&outside)),
        "secretary-boundary",
        "L-K5",
        &outside,
    ));
    // A recursive rm of an expanded path.
    covered.insert("deny-rm-expansion".into());
    wrong.extend(check(
        "an expanding rm",
        p.run(&["deny-rm-expansion"], &bash("rm -rf \"$X\"")),
        "deny-rm-expansion",
        "S-21",
        "rm -rf",
    ));
    // The full suite without makibad's grant, then, with it, twice in one command.
    covered.insert("full-suite".into());
    let hooks = p.home.join("githooks");
    p.git(&["init", "-q"]);
    p.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    wrong.extend(check(
        "the full suite without the grant",
        p.run(&["full-suite"], &bash("cargo test")),
        "full-suite",
        "S-1",
        "cargo test",
    ));
    std::fs::create_dir_all(hooks.join("suite-grant")).unwrap();
    std::fs::write(hooks.join("suite-grant/.git"), "").unwrap();
    wrong.extend(check(
        "the full suite twice",
        p.run(&["full-suite"], &bash("cargo test; cargo test")),
        "full-suite",
        "S-2",
        "cargo test",
    ));
    // The scanner's git hooks: a staged token, and a token in a message git names. The token is
    // built at run time, so that no token-shaped line is in this file.
    let token = format!("{}{}", "AKIA", "Q".repeat(16));
    std::fs::write(p.worktree.join("key.txt"), format!("{token}\n")).unwrap();
    p.git(&["add", "key.txt"]);
    let message = p.home.join("MSG");
    std::fs::write(&message, format!("key {token}\n")).unwrap();
    let message = message.to_str().unwrap();
    for (hook, args) in [
        ("pre-commit", &[][..]),
        ("pre-merge-commit", &[]),
        ("pre-applypatch", &[]),
        ("commit-msg", &[message]),
        ("applypatch-msg", &[message]),
    ] {
        covered.insert(hook.into());
        let args: Vec<&str> = std::iter::once(hook).chain(args.iter().copied()).collect();
        wrong.extend(check(hook, p.run(&args, b""), hook, "L-K12", "line 1"));
    }
    // The check after a worker's call (Issue 2006): a Bash call that changed a file git tracks, in
    // a run repository whose git folder is outside its worktree, as makibad makes it.
    covered.insert("tracked-files".into());
    let command = "echo b > a.txt";
    wrong.extend(check(
        "a Bash change of a tracked file",
        tracked_files_refusal(&p, command),
        "tracked-files",
        "S-27",
        command,
    ));
    // git's flag hook, given an id it cannot read the argv of.
    if cfg!(target_os = "linux") {
        covered.insert("prepare-commit-msg".into());
        wrong.extend(check(
            "an unreadable argv",
            p.run(&["prepare-commit-msg", "x"], b""),
            "prepare-commit-msg",
            "L-K3",
            "the argv of git",
        ));
    }
    // The refusal an installed script writes itself, when its makiba is missing.
    let installed = p.home.join("installed");
    let missing = p.home.join("no-makiba");
    makiba::hooks::git_hook::install(&installed, &missing).unwrap();
    let out = Command::new("sh")
        .arg(installed.join("pre-commit"))
        .output()
        .expect("run sh");
    wrong.extend(check(
        "an installed script without makiba",
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        "pre-commit",
        "L-K12",
        "no-makiba",
    ));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(
        covered,
        refusing_hooks(&p),
        "a hook that can refuse has no case here"
    );
}

#[test]
fn the_secret_scanners_refusal_names_the_hook_the_line_and_where_but_not_the_token() {
    let p = Place::new();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("COMMIT_EDITMSG");
    // Built at run time, so that no token-shaped line is in this file.
    let token = format!("{}{}", "AKIA", "Q".repeat(16));
    std::fs::write(&file, format!("fix: a thing\n\nkey {token}\n")).unwrap();
    let (code, err) = p.run(&["commit-msg", file.to_str().unwrap()], b"");
    let wrong = check(
        "a token in a commit message",
        (code, err.clone()),
        "commit-msg",
        "L-K12",
        "line 3",
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(!err.contains(&token), "the refusal prints the token: {err}");
}

/// The rules of the three roles' `permissions.deny`.
fn deny_rules() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for role in ROLES {
        let s: Value = serde_json::from_str(&read(&format!("roles/{role}/settings.json"))).unwrap();
        for r in s["permissions"]["deny"].as_array().into_iter().flatten() {
            let r = r.as_str().unwrap().to_string();
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

#[test]
fn lines_md_says_why_each_silent_deny_rule_stays() {
    // The reasons are kept in src/lines.rs (Issue 1127).
    let named: Vec<&str> = makiba::lines::SILENT_DENY_RULES
        .iter()
        .filter(|(_, why)| !why.trim().is_empty())
        .map(|(rule, _)| *rule)
        .collect();
    let rules = deny_rules();
    let missing: Vec<&String> = rules
        .iter()
        .filter(|r| !named.contains(&r.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "src/lines.rs does not say why these deny rules stay: {missing:?}"
    );
    // Each rule it names that looks like a rule is one of the roles' rules.
    let stale: Vec<&&str> = named
        .iter()
        .filter(|n| ["Bash(", "Read(", "Edit("].iter().any(|p| n.starts_with(p)))
        .filter(|n| !rules.iter().any(|r| r == **n))
        .collect();
    assert!(
        stale.is_empty(),
        "src/lines.rs names deny rules no role holds: {stale:?}"
    );
    // No role keeps a rule on git commit text (Issue 300): such a rule matches a message too.
    let on_commit: Vec<&String> = rules
        .iter()
        .filter(|r| r.starts_with("Bash(git commit"))
        .collect();
    assert!(
        on_commit.is_empty(),
        "a role still denies git commit text, which refuses a message holding its letters: {on_commit:?}"
    );
}
