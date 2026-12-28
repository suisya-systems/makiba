//! Issue 2877: a hook's refusal of a Bash call says what the agent does next, and the worker's
//! rules do not repeat it.
//!
//! - Before the call runs, every refusal of a Bash call says that nothing in it ran. A worker's
//!   hooks that read the command's text say besides that a text which only names what the hook
//!   guards goes into a file.
//! - A script's edit of a kept note is told the Edit or Write tool.
//! - The rules lose what those refusals say, and keep what no refusal can say in time.
//!
//! The built hook is driven with the payloads Claude Code sends. Which hooks a role runs on Bash is
//! read from its settings, so that a hook added there needs a case here.

use makiba::agents::{Role, rules_for};
use makiba::daemon::run_repo;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const NOTHING_RAN: &str = "Nothing in this call ran, what is chained in it included.";
const ONLY_NAMED: &str = "When the refused text only names what the hook guards (a commit message, \
                          a search pattern), write it to a file inside your worktree with the \
                          Write tool and pass the file (`git commit -F <file>`): that is not a way \
                          around the hook.";
const KEPT_NOTE: &str = "; a note under .makiba-keep/ is written with the Edit or Write tool";

/// The worker's hooks on Bash that read the command's text.
const TEXT_HOOKS: [&str; 8] = [
    "deny-base",
    "deny-dangerous-git",
    "deny-no-verify-code-run",
    "deny-push",
    "deny-rm-expansion",
    "deny-workers-delete",
    "full-suite",
    "worker-boundary",
];

/// A program that reads its code from a pipe, which worker-boundary refuses.
const STDIN_CODE: &str = "printf 'open(\".makiba-keep/n.md\", \"w\").write(\"x\")\\n' | python3 -";
const JOINED_MERGE: &str = "git fetch -q origin && git merge --no-edit origin/main";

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

/// Whose launch the hook runs in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Launch {
    CodeRun,
    DocumentRun,
    /// The secretary's or the curator's: neither variable of a worker is set.
    Other,
}

/// What the hook said: its exit code and standard error.
type Out = (i32, String);

/// A code run's worktree over a main that tracks `a.txt` and `src/a.rs`, with its kept folder.
struct Place {
    root: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    /// Removed when the place is dropped.
    _temp: tempfile::TempDir,
}

impl Place {
    fn new() -> Place {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        for d in [&repo.join("src"), &root.join("home"), &root.join("tmp")] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join("src/a.rs"), "// a\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git").to_string_lossy().into_owned();
        git(&root, &["init", "-q", "--bare", "-b", "main", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);

        let tree = root.join("workers/t");
        let gitdir = run_repo::dir(&root.join("settings"), "t");
        let hooks = root.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        for d in [&dir, &tree.join(".makiba-keep")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
        Place {
            root,
            gitdir,
            tree,
            dir,
            _temp: temp,
        }
    }

    fn hook(
        &self,
        launch: Launch,
        name: &str,
        event: &str,
        tool: &str,
        input: &Value,
        id: &str,
    ) -> Out {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", name])
            .current_dir(&self.tree)
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("CLAUDE_PROJECT_DIR", &self.tree)
            .env("MAKIBA_WORKERS_DIR", self.root.join("workers"))
            .env("MAKIBA_DOCS_DIR", self.root.join("docs"));
        for var in [
            "CLAUDE_CODE_TMPDIR",
            "GIT_CONFIG_GLOBAL",
            "MAKIBA_GENERATORS",
            "MAKIBA_REFUSAL_RECORD",
            "MAKIBA_RUN_GIT",
            "MAKIBA_RUN_TREE",
            "MAKIBA_TRACKED",
            "MAKIBA_TRACKED_DIR",
            "XDG_CONFIG_HOME",
        ] {
            c.env_remove(var);
        }
        match launch {
            Launch::CodeRun => {
                c.env("MAKIBA_TRACKED_DIR", &self.dir)
                    .env("MAKIBA_RUN_GIT", &self.gitdir)
                    .env("MAKIBA_RUN_TREE", &self.tree);
            }
            Launch::DocumentRun => {
                c.env("MAKIBA_TRACKED", "off");
            }
            Launch::Other => {}
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that reads no input may have closed it.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes());
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The answer of hook `name` to the Bash call `command`, before it runs.
    fn pre(&self, launch: Launch, name: &str, command: &str) -> Out {
        let input = json!({"command": command});
        self.hook(launch, name, "PreToolUse", "Bash", &input, "toolu_pre")
    }

    /// A command hook `name` refuses.
    fn refused_command(&self, name: &str) -> String {
        match name {
            "deny-base" => "hc list".into(),
            "deny-dangerous-git" => "git reset --hard HEAD~1".into(),
            "deny-no-verify" => "git commit -n -m x".into(),
            "deny-no-verify-code-run" => "git push --no-verify origin x".into(),
            "deny-push" => "git push origin main".into(),
            "deny-rm-expansion" => "rm -rf \"$X\"".into(),
            "deny-workers-delete" => format!("rm -rf {}/t2", self.root.join("workers").display()),
            "full-suite" => "cargo test".into(),
            "merge-gate" => "gh pr merge 5 --squash".into(),
            "tracked-files" => JOINED_MERGE.into(),
            "worker-boundary" => STDIN_CODE.into(),
            other => panic!("the hook {other} runs on Bash and has no case here"),
        }
    }
}

/// The hooks a role's settings run before a Bash call.
fn bash_hooks(role: &str) -> Vec<String> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/{role}/settings.json"));
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let mut names: Vec<String> = settings["hooks"]["PreToolUse"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|group| {
            let matcher = group["matcher"].as_str().unwrap();
            matcher
                .trim_start_matches("^(")
                .trim_end_matches(")$")
                .split('|')
                .any(|tool| tool == "Bash")
        })
        .flat_map(|group| group["hooks"].as_array().unwrap())
        .map(|hook| {
            let command = hook["command"].as_str().unwrap();
            command.rsplit_once(" hook ").unwrap().1.to_string()
        })
        .collect();
    names.sort();
    names
}

/// The call was refused by hook `name`, and the refusal's last line is `next`, whole.
fn says(what: &str, name: &str, (code, err): &Out, next: &str) {
    assert_eq!(*code, 2, "{what}: {err}");
    assert!(
        err.starts_with(&format!("makiba: refused by hook {name} (line ")),
        "{what}: {err}"
    );
    assert_eq!(err.trim_end().lines().last(), Some(next), "{what}: {err}");
}

/// The call was refused, with no word of the next step of a refused Bash call.
fn says_neither(what: &str, (code, err): &Out) {
    assert_eq!(*code, 2, "{what}: {err}");
    assert!(!err.contains("Nothing in this call ran"), "{what}: {err}");
    assert!(
        !err.contains("only names what the hook guards"),
        "{what}: {err}"
    );
}

#[test]
fn a_code_runs_refusals_say_the_next_step() {
    let p = Place::new();
    let hooks = bash_hooks("worker");
    let mut known: Vec<&str> = TEXT_HOOKS.to_vec();
    known.push("tracked-files");
    known.sort();
    assert_eq!(hooks, known, "the hooks a worker runs on Bash");
    let both = format!("{NOTHING_RAN} {ONLY_NAMED}");
    for name in &hooks {
        let next = if name == "tracked-files" {
            NOTHING_RAN
        } else {
            &both
        };
        let out = p.pre(Launch::CodeRun, name, &p.refused_command(name));
        says(name, name, &out, next);
    }
}

/// A background job's write is judged, and undone, at the next call, which is refused: the first
/// sentence tells that call, which did not run, from the earlier one.
#[test]
fn a_call_refused_for_an_earlier_write_is_told_it_did_not_run() {
    let p = Place::new();
    let input = json!({"command": "(sleep 1; printf 'late\\n' > a.txt) &"});
    for event in ["PreToolUse", "PostToolUse"] {
        let (code, err) = p.hook(
            Launch::CodeRun,
            "tracked-files",
            event,
            "Bash",
            &input,
            "toolu_1",
        );
        assert_eq!(code, 0, "{event}: {err}");
    }
    // What the job writes once its call has ended.
    std::fs::write(p.tree.join("a.txt"), "late\n").unwrap();
    let out = p.pre(Launch::CodeRun, "tracked-files", "true");
    says("the next call", "tracked-files", &out, NOTHING_RAN);
    assert_eq!(
        std::fs::read_to_string(p.tree.join("a.txt")).unwrap(),
        "alpha\n"
    );
}

#[test]
fn a_document_runs_refusals_say_the_next_step() {
    let p = Place::new();
    let both = format!("{NOTHING_RAN} {ONLY_NAMED}");
    for name in ["deny-push", "worker-boundary"] {
        let out = p.pre(Launch::DocumentRun, name, &p.refused_command(name));
        says(name, name, &out, &both);
    }
    // Nothing is tracked there, and the joined step passes as before.
    let out = p.pre(Launch::DocumentRun, "tracked-files", JOINED_MERGE);
    assert_eq!(out, (0, String::new()));
}

/// The secretary and the curator are told that nothing ran, and not of a file: the curator writes
/// no scratch file.
#[test]
fn the_other_roles_are_told_that_nothing_ran() {
    let p = Place::new();
    for role in ["secretary", "curator"] {
        let hooks = bash_hooks(role);
        assert!(!hooks.is_empty(), "{role}");
        for name in &hooks {
            let out = p.pre(Launch::Other, name, &p.refused_command(name));
            says(&format!("{role}: {name}"), name, &out, NOTHING_RAN);
        }
    }
    assert!(bash_hooks("secretary").contains(&"merge-gate".to_string()));
}

/// A refused call of another tool, and a Bash call refused after it ran, say neither sentence.
#[test]
fn a_file_tool_and_a_call_that_ran_are_told_neither() {
    let p = Place::new();
    let outside = json!({"file_path": p.root.join("x.txt"), "content": "x"});
    let out = p.hook(
        Launch::CodeRun,
        "worker-boundary",
        "PreToolUse",
        "Write",
        &outside,
        "toolu_w",
    );
    says_neither("a Write outside the worktree", &out);

    let input = json!({"command": "sh gen.sh"});
    let tracked = |event| {
        p.hook(
            Launch::CodeRun,
            "tracked-files",
            event,
            "Bash",
            &input,
            "toolu_b",
        )
    };
    let (code, err) = tracked("PreToolUse");
    assert_eq!(code, 0, "{err}");
    std::fs::write(p.tree.join("a.txt"), "by a program\n").unwrap();
    let out = tracked("PostToolUse");
    says_neither("a Bash call that ran", &out);
    assert!(out.1.contains("the change is undone"), "{}", out.1);
}

/// A script's edit of a kept note, in each of the three ways it is refused.
#[test]
fn a_scripts_edit_of_a_kept_note_is_told_the_file_tools() {
    let p = Place::new();
    let note = p.tree.join(".makiba-keep/n.md");
    std::fs::write(&note, "a note\n").unwrap();
    let edits = [
        (
            "python3 -c \"open('.makiba-keep/n.md', 'w').write('see src/a.rs')\"",
            "the inline code names src/a.rs, which git tracks",
        ),
        (STDIN_CODE, "cannot read where "),
        (
            "sed -i '' 's/note/word/' .makiba-keep/n.md",
            ", which git tracks; change a tracked file only with",
        ),
    ];
    let both = format!("{NOTHING_RAN} {ONLY_NAMED}");
    for (command, why) in edits {
        let out = p.pre(Launch::CodeRun, "worker-boundary", command);
        says(command, "worker-boundary", &out, &both);
        assert!(out.1.contains(why), "{command}: {}", out.1);
        assert!(
            out.1.contains(&format!("{KEPT_NOTE}. Matched: ")),
            "{command}: {}",
            out.1
        );
    }
    // What passed still passes.
    let plain = "printf 'x\\n' > .makiba-keep/n.md";
    let out = p.pre(Launch::CodeRun, "worker-boundary", plain);
    assert_eq!(out, (0, String::new()));

    // Where makibad made no kept folder, no refusal sends a note there.
    std::fs::remove_dir_all(p.tree.join(".makiba-keep")).unwrap();
    for (command, _) in edits {
        let out = p.pre(Launch::CodeRun, "worker-boundary", command);
        says(command, "worker-boundary", &out, &both);
        assert!(!out.1.contains("a note under"), "{command}: {}", out.1);
    }
}

/// The rules lose what the refusals say, and keep what none can say in time: at an auto mode
/// refusal, a refused host and a hook that did not run no program of makiba's speaks, and a worker
/// whose run was held gets no notice of a rebuild.
#[test]
fn the_rules_keep_only_what_no_refusal_says() {
    for macos in [false, true] {
        let rules = rules_for(Role::Worker, macos).unwrap();
        for gone in [
            "A hook reads a command as text",
            "nothing chained in it happened",
            "When the text only names what a hook guards",
            "that is not a way around the hook",
        ] {
            assert!(!rules.contains(gone), "the rules still say: {gone}");
        }
        for said in [
            "`report` `blocked` with a text that begins `Auto mode refused:` and then the whole \
             step, word for word as you called it, in a code fence of more backticks than it holds",
            "Only a message that the person answered that entry yes lets you run it, once, as it \
             was",
            "For a refused network host, name the host and the command that needed it.",
            "A refusal is an answer: do not retry it another way",
            "the program the hooks run is missing, and makibad puts it back within seconds",
            "Afterwards those paths are in `.makiba-keep/rebuilt/<id>/`",
            "Where the base changed a path you named, makibad refuses the whole rebuild and moves \
             nothing",
        ] {
            assert!(rules.contains(said), "the rules do not say: {said}");
        }
    }
}
