//! Issue 2956, from its diff reviews: what an earlier call leaves, or is refused for, stays also
//! where a command makes the file again, or two calls in a row fail; and a command's staged write
//! beside them stops the run.
//!
//! The harness is a small copy of tests/failed_call_effects_2956.rs's.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PATCH: &str = "apply_patch";
const START: &str = "one\ntwo\n";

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
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    /// Removed when the run is dropped.
    root: tempfile::TempDir,
}

impl Run {
    /// A run whose base holds `START` at a.txt and at b.txt, with a Write of b.txt open, which keeps
    /// every other end from being judged before `last`.
    fn new() -> Run {
        let root = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(root.path()).unwrap();
        let (repo, state, tree) = (at.join("repo"), at.join("state"), at.join("tree"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for name in ["a.txt", "b.txt"] {
            std::fs::write(repo.join(name), START).unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        let r = Run {
            gitdir,
            tree,
            dir,
            root,
        };
        r.pre("Write", &r.write("b.txt", "b\n"), "toolu_other");
        r
    }

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.answer(&self.payload(event, tool, input, id))
    }

    fn answer(&self, payload: &Value) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", self.root.path())
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn passes(&self, event: &str, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook(event, tool, input, id);
        assert_eq!(code, 0, "{event} of {id}: {err}");
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        self.passes("PreToolUse", tool, input, id);
    }

    /// A whole call of `tool` at a.txt that fails, with `left` there at its end.
    fn fails(&self, tool: &str, input: &Value, id: &str, left: Option<&str>) {
        self.pre(tool, input, id);
        self.put(left);
        self.passes("PostToolUseFailure", tool, input, id);
    }

    /// A whole Bash call that puts `text` at a.txt.
    fn command(&self, text: &str, id: &str) {
        self.pre("Bash", &look(), id);
        self.put(Some(text));
        self.passes("PostToolUse", "Bash", &look(), id);
    }

    fn put(&self, text: Option<&str>) {
        let at = self.tree.join("a.txt");
        match text {
            Some(text) => std::fs::write(at, text).unwrap(),
            None => std::fs::remove_file(at).unwrap(),
        }
    }

    fn read(&self) -> Option<String> {
        std::fs::read_to_string(self.tree.join("a.txt")).ok()
    }

    /// The answer at the end of the Write of b.txt, which judges all the calls.
    fn last(&self) -> (i32, String) {
        std::fs::write(self.tree.join("b.txt"), "b\n").unwrap();
        let input = self.write("b.txt", "b\n");
        self.hook("PostToolUse", "Write", &input, "toolu_other")
    }

    /// `last` refuses over a.txt; it stops the run, for what the index holds there, only where the
    /// command staged its write.
    fn refuses(&self, staged: bool, case: &str) {
        let (code, err) = self.last();
        assert_eq!(code, 2, "{case}: {err}");
        assert!(err.contains("a.txt"), "{case}: {err}");
        let index = "past the worktree (the index or a commit holds a.txt)";
        assert_eq!(err.contains(index), staged, "{case}: {err}");
        assert_eq!(!stops(&self.dir).is_empty(), staged, "{case}: {err}");
    }

    /// A patch whose end is not seen gives a.txt up to a later one, which fails; a command writes
    /// `asked`, what the first asks for, and the first's end comes late.
    fn gives_up(&self, patch: &Value, asked: &str) {
        self.pre(PATCH, patch, "toolu_first");
        let file = self.dir.join("inflight/toolu_first.0.json");
        let record =
            || -> Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };
        let mut stale = record();
        stale["stale"] = json!(true);
        std::fs::write(&file, stale.to_string()).unwrap();
        self.pre(PATCH, patch, "toolu_later");
        assert_eq!(record()["given_up"], json!(true));
        self.passes("PostToolUseFailure", PATCH, patch, "toolu_later");
        self.command(asked, "toolu_bash");
        self.hook("PostToolUse", PATCH, patch, "toolu_first");
    }

    /// Makes the one record of a background command two days older.
    fn age_background(&self) {
        let mut files = std::fs::read_dir(self.dir.join("background")).unwrap();
        let file = files.next().unwrap().unwrap().path();
        assert!(files.next().is_none());
        let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 2 * 86_400_000);
        std::fs::write(&file, v.to_string()).unwrap();
    }

    /// A whole Write of `rel` that succeeds.
    fn writes(&self, rel: &str, content: &str, id: &str) {
        let input = self.write(rel, content);
        self.pre("Write", &input, id);
        std::fs::write(self.tree.join(rel), content).unwrap();
        self.passes("PostToolUse", "Write", &input, id);
    }

    /// The inputs of the four tools for a call on n.txt, which holds "new\n".
    fn making(&self) -> [Value; 4] {
        let at = self.tree.join("n.txt");
        let body = "*** Begin Patch\n*** Update File: n.txt\n@@\n-new\n+NEW\n*** End Patch";
        let edit = json!({"old_string": "new", "new_string": "NEW"});
        [
            json!({"command": body}),
            self.write("n.txt", "NEW\n"),
            json!({"file_path": at, "old_string": "new", "new_string": "NEW"}),
            json!({"file_path": at, "edits": [edit]}),
        ]
    }

    fn write(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "content": content})
    }

    /// A call of each tool that changes a.txt.
    fn asking(&self) -> [(&'static str, Value); 4] {
        let at = self.tree.join("a.txt");
        let body = "*** Begin Patch\n*** Update File: a.txt\n@@\n-two\n+TWO\n*** End Patch";
        let edit = json!({"old_string": "two", "new_string": "TWO"});
        [
            (PATCH, json!({"command": body})),
            ("Write", self.write("a.txt", "one\nTWO\n")),
            (
                "Edit",
                json!({"file_path": at, "old_string": "two", "new_string": "TWO"}),
            ),
            ("MultiEdit", json!({"file_path": at, "edits": [edit]})),
        ]
    }
}

fn look() -> Value {
    json!({"command": "true"})
}

/// Runs `case` for each of the four tools with false and with true, all of them also where one
/// fails.
fn each_tool(case: impl Fn(usize, bool) + Sync) {
    std::thread::scope(|s| {
        for n in 0..4 {
            for c in [false, true] {
                let case = &case;
                s.spawn(move || case(n, c));
            }
        }
    });
}

/// A failed call that found no file, and a command that then made it with the bytes from before the
/// calls, cost an earlier call nothing; with no earlier call those bytes are accepted.
#[test]
fn a_file_made_again_as_it_was_costs_an_earlier_call_nothing() {
    each_tool(|n, earlier| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, an earlier call: {earlier}");
        let own = "zero\none\ntwo\n";
        if earlier {
            r.writes("a.txt", own, "toolu_first");
        }
        r.fails(tool, input, "toolu_file", None);
        r.command(START, "toolu_bash");
        let (code, err) = r.last();
        assert_eq!(code, if earlier { 2 } else { 0 }, "{case}: {err}");
        let stands = if earlier { own } else { START };
        assert_eq!(r.read().as_deref(), Some(stands), "{case}: {err}");
    });
}

/// Two failed calls that found an earlier call's bytes, the first with a Bash call in its span, cost
/// it nothing where a command writes over them, also with a patch between that left them as they were.
#[test]
fn two_failed_calls_cost_an_earlier_call_nothing() {
    each_tool(|n, patched| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, a patch between: {patched}");
        let own = "own\n";
        r.writes("a.txt", own, "toolu_first");
        if patched {
            let same = "*** Begin Patch\n*** Add File: a.txt\n+own\n*** End Patch";
            let same = json!({"command": same});
            r.pre(PATCH, &same, "toolu_patch");
            r.hook("PostToolUse", PATCH, &same, "toolu_patch");
        }
        r.pre("Bash", &look(), "toolu_bash");
        r.fails(tool, input, "toolu_file", Some(own));
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        r.fails(tool, input, "toolu_later", Some(own));
        r.command("command\n", "toolu_next");
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some(own), "{case}");
    });
}

/// An earlier call that is refused for the bytes a command left in its span is refused still after a
/// failed call, and the command's staged write stops the run there too.
#[test]
fn a_staged_write_beside_an_earlier_call_stops_the_run_after_a_failed_call() {
    each_tool(|n, staged| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, staged: {staged}");
        let first = r.write("a.txt", "first\n");
        r.pre("Bash", &look(), "toolu_bash");
        r.pre("Write", &first, "toolu_first");
        r.put(Some("command\n"));
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        if staged {
            git(&r.tree, &["add", "a.txt"]);
        }
        r.put(Some(START));
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        r.fails(tool, input, "toolu_file", Some(START));
        r.refuses(staged, &case);
    });
}

/// A command that makes the file again as the earlier call left it, where a failed call found none,
/// is refused all the same, and its staged write stops the run. The earlier call's bytes stand.
#[test]
fn a_file_made_again_as_an_earlier_call_left_it_hides_no_staged_write() {
    each_tool(|n, staged| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, staged: {staged}");
        let own = "zero\none\ntwo\n";
        r.writes("a.txt", own, "toolu_first");
        r.fails(tool, input, "toolu_file", None);
        r.pre("Bash", &look(), "toolu_bash");
        if staged {
            r.put(Some("command\n"));
            git(&r.tree, &["add", "a.txt"]);
        }
        r.put(Some(own));
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        r.refuses(staged, &case);
        assert_eq!(r.read().as_deref(), Some(own), "{case}");
    });
}

/// Bytes a command open in the background left in place of an earlier call's are not put back: the
/// commit's are, where a failed call found no file and the command then wrote them again.
#[test]
fn an_open_commands_bytes_at_an_earlier_calls_end_are_not_put_back() {
    let case = |n: usize, again: bool, old: bool| {
        let r = Run::new();
        let asking = r.asking();
        let (tool, input) = &asking[n];
        let case = format!("{tool}, the same bytes again: {again}, a command of days ago: {old}");
        let away = json!({"command": "true", "run_in_background": true});
        r.pre("Bash", &away, "toolu_bash");
        let mut end = r.payload("PostToolUse", "Bash", &away, "toolu_bash");
        end["tool_response"] = json!({"backgroundTaskId": "b1"});
        let (code, err) = r.answer(&end);
        assert_eq!(code, 0, "{case}: {err}");
        // A patch does not look at a command that began more than a day ago.
        let (kind, first) = &asking[usize::from(!old)];
        if old {
            r.age_background();
        }
        r.pre(kind, first, "toolu_first");
        r.put(Some("command\n"));
        r.hook("PostToolUse", kind, first, "toolu_first");
        r.fails(tool, input, "toolu_file", None);
        r.put(Some(if again { "command\n" } else { "other\n" }));
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some(START), "{case}");
    };
    each_tool(|n, again| case(n, again, false));
    each_tool(|n, again| case(n, again, true));
}

/// Nor are a command's bytes that an earlier patch asked for too and so left as they were.
#[test]
fn a_commands_bytes_an_earlier_patch_left_alone_are_not_put_back() {
    each_tool(|n, again| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, the same bytes again: {again}");
        r.command("command\n", "toolu_bash");
        let same = "*** Begin Patch\n*** Add File: a.txt\n+command\n*** End Patch";
        let same = json!({"command": same});
        r.pre(PATCH, &same, "toolu_first");
        r.hook("PostToolUse", PATCH, &same, "toolu_first");
        r.fails(tool, input, "toolu_file", None);
        r.command(if again { "command\n" } else { "other\n" }, "toolu_next");
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some(START), "{case}");
    });
}

/// Nor are the bytes of an earlier patch that gave the file up to a later one, its end not seen by
/// then: a command wrote them here, before the patch's late end.
#[test]
fn the_bytes_of_an_earlier_patch_that_gave_the_file_up_are_not_put_back() {
    each_tool(|n, again| {
        let r = Run::new();
        let asking = r.asking();
        let (tool, input) = &asking[n];
        let case = format!("{tool}, the same bytes again: {again}");
        let (_, patch) = &asking[0];
        let asked = "one\nTWO\n";
        r.gives_up(patch, asked);
        r.fails(tool, input, "toolu_file", None);
        r.command(if again { asked } else { "other\n" }, "toolu_next");
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some(START), "{case}");
    });
}

/// Nor are they where the failed call found them with a Bash call in its own span, which refuses it.
#[test]
fn a_commands_bytes_a_refused_failed_call_found_are_not_put_back() {
    each_tool(|n, given_up| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, the earlier patch gave the file up: {given_up}");
        if given_up {
            let body = "*** Begin Patch\n*** Update File: a.txt\n@@\n-two\n+THREE\n*** End Patch";
            r.gives_up(&json!({"command": body}), "one\nTHREE\n");
        } else {
            r.command("command\n", "toolu_bash");
            let same = "*** Begin Patch\n*** Add File: a.txt\n+command\n*** End Patch";
            let same = json!({"command": same});
            r.pre(PATCH, &same, "toolu_first");
            r.hook("PostToolUse", PATCH, &same, "toolu_first");
        }
        let found = r.read();
        r.pre("Bash", &look(), "toolu_next");
        r.fails(tool, input, "toolu_file", found.as_deref());
        r.put(Some("other\n"));
        r.passes("PostToolUse", "Bash", &look(), "toolu_next");
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some(START), "{case}");
    });
}

/// What an earlier call left that the check cannot tell beforehand comes back where the failed call
/// found it unchanged and a command wrote over it only then.
#[test]
fn an_earlier_notebook_edit_comes_back_where_a_failed_call_found_it() {
    each_tool(|n, failed| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, a failed call between: {failed}");
        let first = json!({"notebook_path": r.tree.join("a.txt"), "new_source": "cell"});
        r.pre("NotebookEdit", &first, "toolu_first");
        r.put(Some("notebook\n"));
        r.hook("PostToolUse", "NotebookEdit", &first, "toolu_first");
        if failed {
            r.fails(tool, input, "toolu_file", Some("notebook\n"));
        }
        r.command("command\n", "toolu_bash");
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some("notebook\n"), "{case}");
    });
}

/// A new file an earlier call made is watched from the next batch on, also where a failed call then
/// found none and a command made it again.
#[test]
fn a_new_file_of_an_earlier_call_is_watched_after_a_failed_call() {
    each_tool(|n, failed| {
        let r = Run::new();
        let (tool, _) = &r.asking()[n];
        let input = &r.making()[n];
        let case = format!("{tool}, a failed call between: {failed}");
        let new = r.tree.join("n.txt");
        r.writes("n.txt", "new\n", "toolu_first");
        if failed {
            r.pre(tool, input, "toolu_file");
            std::fs::remove_file(&new).unwrap();
            r.passes("PostToolUseFailure", tool, input, "toolu_file");
        }
        r.pre("Bash", &look(), "toolu_bash");
        std::fs::write(&new, "new\n").unwrap();
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        let (code, err) = r.last();
        assert_eq!(code, 0, "{case}: {err}");
        r.pre("Bash", &look(), "toolu_next");
        std::fs::write(&new, "changed\n").unwrap();
        let (code, err) = r.hook("PostToolUse", "Bash", &look(), "toolu_next");
        assert_eq!(code, 2, "{case}: {err}");
        let left = std::fs::read_to_string(&new).ok();
        assert_eq!(left.as_deref(), Some("new\n"), "{case}: {err}");
    });
}

/// Where an earlier call removed the file and a command made it again, what the commit holds comes
/// back, with a failed call between as without.
#[test]
fn a_file_made_again_after_an_earlier_calls_removal_goes_back_to_the_commits() {
    each_tool(|n, failed| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, a failed call between: {failed}");
        let gone = "*** Begin Patch\n*** Delete File: a.txt\n*** End Patch";
        let gone = json!({"command": gone});
        r.pre(PATCH, &gone, "toolu_first");
        r.put(None);
        r.passes("PostToolUse", PATCH, &gone, "toolu_first");
        if failed {
            r.pre(tool, input, "toolu_file");
            r.passes("PostToolUseFailure", tool, input, "toolu_file");
        }
        r.command("made\n", "toolu_bash");
        r.refuses(false, &case);
        assert_eq!(r.read().as_deref(), Some(START), "{case}");
    });
}
