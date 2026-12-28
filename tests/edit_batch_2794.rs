//! Issues 2794 and 2536: what the tracked-files hook takes for a file tool's own bytes.
//!
//! The built hook is driven with the payloads Claude Code sends. An Edit that leaves the bytes
//! Claude Code's Edit was measured to leave stays, also with a Bash call near, and one that is
//! undone is named (2794); a call never certifies, as its own, bytes that a call beside it on the
//! same file wrote (2536).

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{blob_id, certified, let_through, stops};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const START: &str = "one\ntwo\nthree\n";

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

/// An Edit as Claude Code's tool was measured to do it: what the file held, the input, what it left.
struct Form {
    name: &'static str,
    start: &'static str,
    old: &'static str,
    new: &'static str,
    all: bool,
    left: &'static str,
}

const FORMS: [Form; 8] = [
    Form {
        name: "the newline after a text taken out goes too",
        start: "one\ntwo\nthree\n",
        old: "two",
        new: "",
        all: false,
        left: "one\nthree\n",
    },
    Form {
        name: "with replace_all, only the places before a newline go",
        start: "one\nbeta x\nbeta\nmid beta\nend beta",
        old: "beta",
        new: "",
        all: true,
        left: "one\nbeta x\nmid end beta",
    },
    Form {
        name: "straight quotes stand for curly double ones",
        start: "one\na “beta” z\n",
        old: "\"beta\"",
        new: "(\"x\" \"y\") don't 'q' \"beta\"",
        all: false,
        left: "one\na (“x” “y”) don't 'q' “beta” z\n",
    },
    Form {
        name: "straight quotes stand for curly single ones",
        start: "one\na ‘beta’ z\n",
        old: "'beta'",
        new: "('x' 'y') don't \"q\" 'beta'",
        all: false,
        left: "one\na (‘x’ ‘y’) don’t \"q\" ‘beta’ z\n",
    },
    Form {
        name: "a quoted text taken out",
        start: "one\n“beta”\ngamma\n",
        old: "\"beta\"",
        new: "",
        all: false,
        left: "one\ngamma\n",
    },
    Form {
        name: "a CRLF file keeps its line ends",
        start: "one\r\nbeta\r\nc\r\n",
        old: "one\nbeta",
        new: "one\nnew\ntwo",
        all: false,
        left: "one\r\nnew\r\ntwo\r\nc\r\n",
    },
    Form {
        name: "a line taken out of a CRLF file",
        start: "one\r\nbeta\r\nc\r\n",
        old: "beta",
        new: "",
        all: false,
        left: "one\r\nc\r\n",
    },
    Form {
        name: "curly quotes in a CRLF file",
        start: "one\r\n“beta”\r\nc\r\n",
        old: "\"beta\"",
        new: "\"new\"",
        all: false,
        left: "one\r\n“new”\r\nc\r\n",
    },
];

impl Run {
    fn new(start: &str) -> Run {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), start).unwrap();
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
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

    /// The hook `name` on one event of the call `id`: its exit code and what it said.
    fn hook(&self, name: &str, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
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

    fn passes(&self, event: &str, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook("tracked-files", event, tool, input, id);
        assert_eq!(code, 0, "{event} of {id}: {err}");
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        self.passes("PreToolUse", tool, input, id);
    }

    fn post(&self, tool: &str, input: &Value, id: &str) {
        self.passes("PostToolUse", tool, input, id);
    }

    fn edit(&self, old: &str, new: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "old_string": old, "new_string": new})
    }

    fn write(&self, content: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "content": content})
    }

    fn put(&self, text: &str) {
        std::fs::write(self.tree.join("a.txt"), text).unwrap();
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.tree.join("a.txt")).unwrap()
    }

    /// A whole Edit call that leaves `left`.
    fn edits(&self, input: &Value, left: &str, id: &str) {
        self.pre("Edit", input, id);
        self.put(left);
        self.post("Edit", input, id);
    }

    /// The certified raw ids, each with its source's.
    fn certs(&self) -> Vec<(String, Option<String>)> {
        certified(&self.dir)
            .into_iter()
            .map(|c| (c.raw, c.source.map(|(raw, _)| raw)))
            .collect()
    }

    fn certifies(&self, text: &str) -> bool {
        self.certs().iter().any(|(raw, _)| *raw == id_of(text))
    }

    /// The record of the call `id` in flight made older than the stale limit.
    fn age(&self, id: &str) {
        let f = self.dir.join("inflight").join(format!("{id}.json"));
        let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// A Bash call another hook refuses: it never runs, and it has no post-hook.
    fn refused_bash(&self) {
        let input = json!({"command": "git reset --hard origin/main"});
        let (code, _) = self.hook(
            "deny-dangerous-git",
            "PreToolUse",
            "Bash",
            &input,
            "toolu_no",
        );
        assert_eq!(code, 2);
        self.pre("Bash", &input, "toolu_no");
    }

    /// The pre-hook of a harmless next call, where a held batch is judged.
    fn next(&self) -> (i32, String) {
        self.hook(
            "tracked-files",
            "PreToolUse",
            "Bash",
            &json!({"command": "git status"}),
            "toolu_next",
        )
    }
}

fn id_of(text: &str) -> String {
    blob_id(text.as_bytes())
}

/// Issue 2794 as it was seen: a Bash call that a hook refused holds the batch. An Edit whose bytes
/// are not the plain replacement stays, with the Edit before it, certified from its own source.
#[test]
fn an_edit_of_each_form_stays_beside_a_refused_bash_call() {
    for f in &FORMS {
        let r = Run::new(f.start);
        r.refused_bash();
        let before = f.start.replacen("one", "ONE", 1);
        r.edits(&r.edit("one", "ONE"), &before, "toolu_a");
        // The second Edit's strings are of the file as the first left it.
        let mut input = r.edit(
            &f.old.replacen("one", "ONE", 1),
            &f.new.replacen("one", "ONE", 1),
        );
        input["replace_all"] = json!(f.all);
        let left = f.left.replacen("one", "ONE", 1);
        r.edits(&input, &left, "toolu_b");
        r.age("toolu_no");
        let (code, err) = r.next();
        assert_eq!((code, r.read()), (0, left.clone()), "{}: {err}", f.name);
        assert_eq!(
            r.certs(),
            [
                (id_of(&before), Some(id_of(f.start))),
                (id_of(&left), Some(id_of(&before))),
            ],
            "{}",
            f.name
        );
    }
}

/// A Bash write after an Edit of each form is still undone, certified by nothing, and the Edit it
/// took with it is named.
#[test]
fn a_bash_write_beside_an_edit_of_each_form_is_undone() {
    for f in &FORMS {
        let r = Run::new(f.start);
        let bash = json!({"command": "sh gen.sh"});
        r.pre("Bash", &bash, "toolu_bash");
        let mut input = r.edit(f.old, f.new);
        input["replace_all"] = json!(f.all);
        let both = format!("{}from bash\n", f.left);
        r.edits(&input, &both, "toolu_a");
        let (code, err) = r.hook("tracked-files", "PostToolUse", "Bash", &bash, "toolu_bash");
        assert_eq!((code, r.read().as_str()), (2, f.start), "{}: {err}", f.name);
        assert!(r.certs().is_empty(), "{}", f.name);
        assert!(
            err.contains("sh gen.sh") && err.contains("Edit of a.txt: "),
            "{}: {err}",
            f.name
        );
    }
}

/// What an Edit of a form starts from is still the push's to trust: a Bash write before it is in
/// its source, and gives nothing a way out.
#[test]
fn an_edit_of_a_form_does_not_launder_the_bash_write_it_starts_from() {
    let r = Run::new(START);
    r.refused_bash();
    let bash = json!({"command": "sh gen.sh"});
    r.pre("Bash", &bash, "toolu_bash");
    r.put("one\ntwo\nbash\n");
    r.post("Bash", &bash, "toolu_bash");
    r.edits(&r.edit("two", ""), "one\nbash\n", "toolu_a");
    assert_eq!(
        r.certs(),
        [(id_of("one\nbash\n"), Some(id_of("one\ntwo\nbash\n")))]
    );
    let trusted = BTreeSet::from([id_of(START)]);
    assert!(!let_through(&certified(&r.dir), &trusted).contains(&id_of("one\nbash\n")));
}

/// An Edit of a form the hook does not compute (mixed line ends) is undone as before, and every
/// Edit of the file is named, past the 200 characters the matched text shows.
#[test]
fn every_edit_on_a_path_put_back_is_named() {
    let lines: Vec<String> = (0..12)
        .map(|n| format!("line {n} of the file that is edited"))
        .collect();
    let start = format!("{}\nmixed\r\nlast\n", lines.join("\n"));
    let r = Run::new(&start);
    r.refused_bash();
    let mut text = start.clone();
    for (n, line) in lines.iter().enumerate() {
        text = text.replacen(line.as_str(), "new", 1);
        r.edits(&r.edit(line, "new"), &text, &format!("toolu_{n}"));
    }
    let left = text.replacen("last\n", "", 1);
    r.edits(&r.edit("last", ""), &left, "toolu_last");
    r.age("toolu_no");
    let (code, err) = r.next();
    assert_eq!((code, r.read()), (2, start), "{err}");
    for line in lines.iter().map(String::as_str).chain(["last"]) {
        assert!(err.contains(&format!("Edit of a.txt: {line:?}")), "{err}");
    }
    assert!(err.contains("one at a time"), "{err}");
    assert!(!err.contains("outside any recorded call"), "{err}");
    assert!(!err.contains("this Bash call"), "{err}");
}

/// An Edit whose post-hook had not run a minute after it began is undone when another call is
/// judged, and named; so is one that writes only after an earlier batch judged it.
#[test]
fn an_edit_whose_end_was_not_seen_is_named_when_undone() {
    for judged_before in [false, true] {
        let r = Run::new(START);
        r.pre("Edit", &r.edit("two", "TWO"), "toolu_a");
        r.age("toolu_a");
        if judged_before {
            assert_eq!(r.next().0, 0);
            let status = json!({"command": "git status"});
            r.post("Bash", &status, "toolu_next");
        }
        r.put("one\nTWO\nthree\n");
        let (code, err) = r.next();
        assert_eq!((code, r.read().as_str()), (2, START), "{err}");
        assert!(err.contains("Edit of a.txt: \"two\""), "{err}");
        assert!(!err.contains("outside any recorded call"), "{err}");
    }
}

/// When the run is stopped, the agent is told the Edit's name; the stop's record, which the
/// person's entry is made from, holds the calls it held before.
#[test]
fn a_stop_names_the_edit_to_the_agent_alone() {
    let r = Run::new(START);
    let bash = json!({"command": "sh gen.sh"});
    r.pre("Bash", &bash, "toolu_bash");
    r.edits(&r.edit("two", "TWO"), "one\nTWO\nthree\nbash\n", "toolu_a");
    git(&r.tree, &["add", "a.txt"]);
    let (code, err) = r.hook("tracked-files", "PostToolUse", "Bash", &bash, "toolu_bash");
    assert_eq!(code, 2);
    assert!(err.contains("the run is stopped"), "{err}");
    assert!(err.contains("Edit of a.txt: \"two\""), "{err}");
    let stops = stops(&r.dir);
    assert_eq!(stops.len(), 1);
    let record = stops[0].1.as_ref().unwrap();
    assert_eq!(record["calls"], json!(["sh gen.sh"]));
    assert!(!record.to_string().contains("Edit of"), "{record}");
}

/// Issue 2536: a Write whose span meets an Edit's sees the Edit's bytes at its end. The Edit read
/// the file before the Write, so its bytes start from content the Write did not give.
#[test]
fn a_write_never_certifies_what_an_edit_beside_it_wrote() {
    for write_first in [true, false] {
        let r = Run::new(START);
        let (write, edit) = (r.write("mine\n"), r.edit("two", "TWO"));
        if write_first {
            r.pre("Write", &write, "toolu_write");
            r.pre("Edit", &edit, "toolu_edit");
        } else {
            r.pre("Edit", &edit, "toolu_edit");
            r.pre("Write", &write, "toolu_write");
        }
        r.put("mine\n");
        r.put("one\nTWO\nthree\n");
        r.post("Write", &write, "toolu_write");
        assert!(r.certs().is_empty(), "write first {write_first}");
        // The Edit's bytes are its own: certified, from what it read.
        r.post("Edit", &edit, "toolu_edit");
        assert_eq!(
            r.certs(),
            [(id_of("one\nTWO\nthree\n"), Some(id_of(START)))],
            "write first {write_first}"
        );
    }
}

/// The same through a hard link of the file, and with an Edit whose id a refused call had before
/// it: neither hides the Edit from the Write.
#[test]
fn a_hard_link_or_an_old_refusal_mark_hides_no_call() {
    for link in [true, false] {
        let r = Run::new(START);
        let (write, mut edit) = (r.write("mine\n"), r.edit("two", "TWO"));
        if link {
            std::fs::hard_link(r.tree.join("a.txt"), r.tree.join("hard")).unwrap();
            edit["file_path"] = json!(r.tree.join("hard"));
        } else {
            std::fs::create_dir_all(r.dir.join("refused")).unwrap();
            std::fs::write(r.dir.join("refused/toolu_edit"), "").unwrap();
        }
        r.pre("Edit", &edit, "toolu_edit");
        r.pre("Write", &write, "toolu_write");
        r.put("one\nTWO\nthree\n");
        r.post("Write", &write, "toolu_write");
        assert!(!r.certifies("one\nTWO\nthree\n"), "link {link}");
    }
}

/// A patch's Move in flight, then an Edit of the file it moves: the Move's target may hold the
/// Edit's bytes, so it is not certified, and the agent is told.
#[test]
fn a_move_certifies_nothing_once_an_edit_is_beside_it() {
    let r = Run::new(START);
    let lines = "*** Update File: a.txt\n*** Move to: m.txt\n@@\n+m";
    let patch = json!({"command": format!("*** Begin Patch\n{lines}\n*** End Patch")});
    r.pre("apply_patch", &patch, "toolu_move");
    r.pre("Edit", &r.edit("two", "TWO"), "toolu_edit");
    std::fs::write(r.tree.join("m.txt"), "one\nTWO\nthree\nm\n").unwrap();
    std::fs::remove_file(r.tree.join("a.txt")).unwrap();
    let (code, err) = r.hook(
        "tracked-files",
        "PostToolUse",
        "apply_patch",
        &patch,
        "toolu_move",
    );
    assert!(code == 2 && err.contains("m.txt"), "{code} {err}");
    assert_eq!(r.certs(), []);
}

/// Two Edits side by side, their hooks in each order that can happen: both stay on the disk, and
/// neither certifies the bytes they made together.
#[test]
fn edits_side_by_side_stay_in_each_order_of_their_hooks() {
    let orders = [[0, 1], [1, 0]];
    for (writes, posts) in orders
        .iter()
        .flat_map(|w| orders.iter().map(move |p| (w, p)))
    {
        let r = Run::new(START);
        let edits = [("one", "ONE"), ("two", "TWO")];
        let ids = ["toolu_a", "toolu_b"];
        for (id, (old, new)) in ids.iter().zip(edits) {
            r.pre("Edit", &r.edit(old, new), id);
        }
        for i in writes {
            r.put(&r.read().replacen(edits[*i].0, edits[*i].1, 1));
        }
        for i in posts {
            r.post("Edit", &r.edit(edits[*i].0, edits[*i].1), ids[*i]);
        }
        let (code, err) = r.next();
        assert_eq!(code, 0, "{writes:?} {posts:?}: {err}");
        assert_eq!(r.read(), "ONE\nTWO\nthree\n", "{writes:?} {posts:?}");
        assert!(!r.certifies("ONE\nTWO\nthree\n"), "{writes:?} {posts:?}");
    }
}
