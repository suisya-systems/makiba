//! Issue 750: the worker's settings, as makibad writes them at dispatch, hold a `PreToolUse` hook
//! on Bash that refuses at once, with no permission prompt, a recursive `rm` whose path holds a
//! variable, a command substitution, a glob, a brace expansion or a `~` (Issue 788), and says
//! what to do instead. A recursive `rm` of literal paths passes, and so do the forms whose paths
//! come from outside the command (`xargs rm -rf` with no path, `find -delete`). With the refusing entry taken out of the settings, the same commands
//! pass every hook left: the refusal is held by the settings.
//!
//! A hook that exits 2 refuses the call before Claude Code's permission step, so no prompt is
//! shown; a hook asks for a prompt only by printing a decision on standard output with exit 0.

use makiba::agents::{self, Role, TaskSettings};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// The recursive rm forms the hook refuses.
const REFUSED: &[&str] = &[
    "rm -rf \"$TMPDIR\"/*",
    "rm -rf $TMPDIR/build",
    "rm -rf ${TMPDIR}/x",
    "rm -r $(mktemp -d)",
    "rm -R `pwd`/x",
    "rm --recursive /tmp/a*",
    "rm -fr /tmp/a?",
    "rm -rf /tmp/[ab]",
    "rm -f -r \"$X\"",
    "/bin/rm -rf $X",
    "for d in a b; do rm -rf \"$d\"; done",
    "rm -rf \"\n$X\"",
    "echo \"$(rm -rf \"$X\")\"",
    "rm -rf>/dev/null \"$X\"",
    "rm -rf /tmp/{a,b}",
    "rm -rf /tmp/a{1..3}",
    "rm -rf ~/x",
    "rm -rf ~",
    // Issue 792: a find clause's shell body, a wrapper's valued long option, and an outer
    // expansion that the body reads inside single quotes.
    "find . -exec sh -c 'rm -rf \"$X\"' sh {} \\;",
    "env --unset FOO rm -rf \"$X\"",
    "bash -c \"rm -rf '$TMPDIR/build'\"",
];

/// Recursive rm forms of literal paths, commands that only name rm, and the deletes whose paths
/// come from outside the command, which the hook cannot see (Issue 788).
const PASSED: &[&str] = &[
    "rm -rf /tmp/a/build target/debug",
    "rm -rf /tmp/\\$X",
    "echo rm -rf \"$X\"",
    "rm -rf '/tmp/{a,b}' \\~/x",
    "rm -rf /tmp/a~ /tmp/{} /tmp/{foo..bar} ~\"root\"/x",
    "find . -name x -exec rm -rf {} +",
    "xargs rm -rf",
    "find . -delete",
];

/// The worker's settings file as the Claude Code module writes it for a launch.
fn worker_settings() -> Value {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    let task = TaskSettings {
        role: Some(Role::Worker),
        write_dirs: vec!["/org/workplace".into(), "/org/tmp".into()],
        deny_dirs: vec!["/org/base".into()],
        deny_files: vec!["/org/state.db".into()],
        deny_write_dirs: vec!["/org/share".into()],
        deny_write_files: vec![],
        allowed_hosts: Some(vec![]),
    };
    agents::by_name("claude_code")
        .unwrap()
        .write_task_settings(&file, &task)
        .unwrap();
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The hook names (`makiba hook <name>`) of the settings' `PreToolUse` groups for Bash, in order.
fn bash_hooks(settings: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for group in settings["hooks"]["PreToolUse"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if group["matcher"].as_str() != Some("Bash") {
            continue;
        }
        for h in group["hooks"].as_array().into_iter().flatten() {
            let command = h["command"].as_str().unwrap_or_default();
            let name = command
                .split_once(" hook ")
                .map(|(_, n)| n.trim().to_string())
                .unwrap_or_else(|| panic!("not a makiba hook: {command}"));
            names.push(name);
        }
    }
    names
}

/// The settings without the hook entries named in `names`.
fn without(settings: &Value, names: &[String]) -> Value {
    let mut s = settings.clone();
    for group in s["hooks"]["PreToolUse"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        if let Some(hooks) = group["hooks"].as_array_mut() {
            hooks.retain(|h| {
                let command = h["command"].as_str().unwrap_or_default();
                !names
                    .iter()
                    .any(|n| command.ends_with(&format!(" hook {n}")))
            });
        }
    }
    s
}

/// The folders a hook run sees: a home, the agent's folder, and the worker and document folders.
struct Place {
    _dir: tempfile::TempDir,
    home: PathBuf,
    worktree: PathBuf,
    workers: PathBuf,
    docs: PathBuf,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let p = Place {
            home: base.join("home"),
            worktree: base.join("worktree"),
            workers: base.join("workers"),
            docs: base.join("docs"),
            _dir: dir,
        };
        for d in [&p.home, &p.worktree, &p.workers, &p.docs] {
            std::fs::create_dir_all(d).unwrap();
        }
        p
    }

    /// The exit code, standard output and standard error of `makiba hook <name>` on a Bash call
    /// of `command`.
    fn hook(&self, name: &str, command: &str) -> (i32, String, String) {
        let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}});
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
            .env("HOME", &self.home)
            .env("MAKIBA_WORKERS_DIR", &self.workers)
            .env("MAKIBA_DOCS_DIR", &self.docs)
            .env("CLAUDE_PROJECT_DIR", &self.worktree)
            .current_dir(&self.worktree)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn makiba");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait for makiba");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The hooks of `settings` that refuse `command` (exit 2), with their standard output and
    /// error; panics on a hook that exits with any code but 0 or 2.
    fn refusals(&self, settings: &Value, command: &str) -> Vec<(String, String, String)> {
        let mut refused = Vec::new();
        for name in bash_hooks(settings) {
            let (code, stdout, stderr) = self.hook(&name, command);
            match code {
                0 => {}
                2 => refused.push((name, stdout, stderr)),
                _ => panic!("hook {name} on {command:?} exited {code}: {stderr}"),
            }
        }
        refused
    }
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn a_recursive_rm_with_a_variable_a_substitution_or_a_glob_is_refused_at_once() {
    let place = Place::new();
    let settings = worker_settings();
    let mut held_by = Vec::new();
    let mut wrong = Vec::new();
    for command in REFUSED {
        let refusals = place.refusals(&settings, command);
        if refusals.is_empty() {
            wrong.push(format!(
                "{command:?}: no hook of the worker's settings refused it"
            ));
        }
        if !refusals
            .iter()
            .any(|(_, _, stderr)| stderr.contains(INSTEAD))
        {
            wrong.push(format!(
                "{command:?}: no refusal says {INSTEAD:?}: {refusals:?}"
            ));
        }
        for (name, stdout, _) in &refusals {
            if !stdout.trim().is_empty() {
                wrong.push(format!(
                    "{command:?}: hook {name} printed a decision, which may ask: {stdout}"
                ));
            }
            if !held_by.contains(name) {
                held_by.push(name.clone());
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // Taken out of the settings, the refusing entries leave every form to pass.
    let bare = without(&settings, &held_by);
    for command in REFUSED {
        let refusals = place.refusals(&bare, command);
        assert!(
            refusals.is_empty(),
            "{command:?} is still refused without {held_by:?}: {refusals:?}"
        );
    }
}

#[test]
fn a_recursive_rm_of_literal_paths_passes() {
    let place = Place::new();
    let settings = worker_settings();
    for command in PASSED {
        let refusals = place.refusals(&settings, command);
        assert!(refusals.is_empty(), "{command:?} was refused: {refusals:?}");
    }
}

#[test]
fn the_worker_rules_and_the_brief_say_what_to_do_instead() {
    for file in ["roles/worker/rules.md", "skills/delegate/SKILL.md"] {
        let text = std::fs::read_to_string(root().join(file)).unwrap();
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.to_lowercase().contains(INSTEAD))
            .collect();
        assert_eq!(lines.len(), 1, "{file} has not one line saying {INSTEAD:?}");
    }
}

/// Issue 855: an outer expansion keeps its mark where the body reads it: in a here-document's
/// body line, after a tilde prefix closed by `/`, and in every brace expansion of a word, not
/// only its first.
const MARKED_IN_BODY: &[&str] = &[
    "bash -c \"cat <<EOF\n\\$(rm -rf '$X')\nEOF\"",
    "eval \"rm -rf '\" ~/x \"'\"",
    "bash -c \"echo \"{1,2}\"; rm -rf '/tmp/\"{a,b}\"'\"",
];

#[test]
fn an_outer_expansion_read_in_a_heredoc_after_a_tilde_or_in_a_later_brace_is_refused() {
    let place = Place::new();
    let settings = worker_settings();
    let mut wrong = Vec::new();
    for command in MARKED_IN_BODY {
        let refusals = place.refusals(&settings, command);
        if !refusals
            .iter()
            .any(|(_, stdout, stderr)| stdout.trim().is_empty() && stderr.contains(INSTEAD))
        {
            wrong.push(format!(
                "{command:?}: no hook refused it saying {INSTEAD:?}: {refusals:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
