//! Issue 2824: the record of a call whose end was not seen stays while the call may still write.
//!
//! A record in flight went a day after its call began, ended or not, and with the person's no to a
//! stop. A call still alive then wrote between a later call's write and its post-hook, and the
//! later call certified those bytes with no source, so that the push let them through (line S-27).
//! The record now stays until the call's post-hook, or until makibad starts the run's next
//! terminal, which it does only once the earlier one is ended. A later call that may hold an older
//! call's bytes is told so, and what gives its file a certificate; and an old record keeps nothing
//! blocked for good.

use makiba::agents::SandboxTrial;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::Launch;
use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, TrackedFiles, push_refusal};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::{
    Placing, blob_id, certified, let_through, placed, stops, write_stop,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Stands for a sandbox that starts.
#[cfg(target_os = "macos")]
const TRUE: &str = "/usr/bin/true";
#[cfg(not(target_os = "macos"))]
const TRUE: &str = "/bin/true";
const START: &str = "one\ntwo\nthree\n";
/// Bytes no file tool wrote, which a git step brought in: the push refuses them.
const STRAY: &str = "stray two\n";
/// What an Edit of `STRAY` leaves: certified from a source the push refuses.
const LAUNDERED: &str = "stray TWO\n";
const MINUTES: u64 = 120_000;
const TWO_DAYS: u64 = 2 * 86_400_000;
const WAY_OUT: &str = "write the whole file with the Write tool";
/// The command line the person declared as a generator.
const GENERATOR: &str = "./generate";

fn git(dir: &Path, args: &[&str], input: &str) -> String {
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
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn id_of(text: &str) -> String {
    blob_id(text.as_bytes())
}

struct Run {
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    hooks: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    /// Removed when the run is dropped.
    _root: tempfile::TempDir,
}

impl Run {
    /// A run whose last accepted state holds `STRAY` at a.txt: a git step alone in its call
    /// checked it out of a commit that no file tool's bytes went into.
    fn new() -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], "");
        std::fs::write(repo.join("a.txt"), START).unwrap();
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "a.txt", "b.txt"], "");
        git(&repo, &["commit", "-q", "-m", "first"], "");
        let base = git(&repo, &["rev-parse", "HEAD"], "");
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(dir.join("refused")).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let r = Run {
            state,
            gitdir,
            tree,
            hooks,
            dir,
            home,
            base,
            _root: temp,
        };
        let blob = git(&r.tree, &["hash-object", "-w", "--stdin"], STRAY);
        let made = git(
            &r.tree,
            &["mktree"],
            &format!("100644 blob {blob}\ta.txt\n"),
        );
        let commit = git(&r.tree, &["commit-tree", "-m", "stray", &made], "");
        r.bash(&["checkout", &commit, "--", "a.txt"], "toolu_checkout");
        assert_eq!(r.read(), STRAY);
        r
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook_named("tracked-files", event, tool, input, id)
    }

    fn hook_named(
        &self,
        name: &str,
        event: &str,
        tool: &str,
        input: &Value,
        id: &str,
    ) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("MAKIBA_GENERATORS", json!([GENERATOR]).to_string())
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

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook("PreToolUse", tool, input, id);
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook("PostToolUse", tool, input, id)
    }

    /// A whole Bash call that runs git with `args`.
    fn bash(&self, args: &[&str], id: &str) {
        let input = json!({"command": format!("git {}", args.join(" "))});
        self.pre("Bash", &input, id);
        git(&self.tree, args, "");
        let (code, err) = self.post("Bash", &input, id);
        assert_eq!(code, 0, "post of {id}: {err}");
    }

    /// The pre-hook of a harmless next call, where the calls gone stale are judged.
    fn judged(&self) -> (i32, String) {
        self.hook("PreToolUse", "Read", &json!({}), "toolu_next")
    }

    /// `judged`, with nothing to say.
    fn next(&self) {
        let (code, err) = self.judged();
        assert_eq!(code, 0, "{err}");
    }

    /// A Bash call that began `ms` ago, and whose end was not seen.
    fn open_bash(&self, command: &str, id: &str, ms: u64) {
        self.pre("Bash", &json!({"command": command}), id);
        self.age(id, ms);
        self.next();
    }

    fn write(&self, content: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "content": content})
    }

    fn edit(&self, old: &str, new: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "old_string": old, "new_string": new})
    }

    /// A whole call of `tool`, at whose post-hook a.txt holds `left`.
    fn call(&self, tool: &str, input: &Value, id: &str, left: &str) -> (i32, String) {
        self.pre(tool, input, id);
        self.put(left);
        self.post(tool, input, id)
    }

    fn put(&self, text: &str) {
        std::fs::write(self.tree.join("a.txt"), text).unwrap();
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.tree.join("a.txt")).unwrap()
    }

    fn record(&self, id: &str) -> PathBuf {
        self.dir.join("inflight").join(format!("{id}.json"))
    }

    /// The calls in flight, each of whose records says that it was held over a stop.
    fn held(&self) -> Vec<String> {
        let mut ids: Vec<String> = std::fs::read_dir(self.dir.join("inflight"))
            .into_iter()
            .flatten()
            .map(|f| f.unwrap().path())
            .map(|f| {
                let v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
                assert_eq!(v["held"], true, "{v}");
                f.file_stem().unwrap().to_string_lossy().into_owned()
            })
            .collect();
        ids.sort();
        ids
    }

    /// The record in flight of the call `id` made older by `ms`.
    fn age(&self, id: &str, ms: u64) {
        let f = self.record(id);
        let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - ms);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// Whether the push would let `text` through, with the base's content trusted.
    fn pushable(&self, text: &str) -> bool {
        let trusted: BTreeSet<String> = [id_of(START), id_of("b\n")].into();
        let_through(&certified(&self.dir), &trusted).contains(&id_of(text))
    }

    /// Why the push of a commit of a.txt as it is now is refused, if it is.
    fn push(&self) -> Option<String> {
        self.bash(&["add", "a.txt"], "toolu_add");
        self.bash(&["commit", "-q", "-m", "work"], "toolu_commit");
        let head = git(&self.tree, &["rev-parse", "HEAD"], "");
        push_refusal(
            &self.hooks,
            &self.gitdir,
            "t",
            "makiba/t",
            &self.base,
            &head,
            &Ledger::default(),
        )
        .unwrap()
    }

    /// makibad's `place` of `bytes` at a.txt.
    fn place(&self, bytes: &str) -> Result<(), String> {
        let placing = Placing {
            rel: "a.txt",
            bytes: bytes.as_bytes(),
            exec: false,
            from: json!({}),
        };
        placed(&self.dir, &placing, || {
            self.put(bytes);
            Ok(())
        })
    }

    /// The ledger, with the run in it.
    fn ledger(&self) -> StateWriter {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w
    }

    /// The person's no to the stop that stands, asked and carried out by makibad's pass.
    fn answered_no(&self) {
        let w = self.ledger();
        let pass = TrackedFiles::new(&self.state);
        pass.pass(&w).unwrap();
        let n = w
            .conn()
            .execute(
                "UPDATE pending SET status = 'answered', answer = 'no', answered_by = ?1",
                [makiba::spec::AGENT_PERSON],
            )
            .unwrap();
        assert_eq!(n, 1);
        pass.pass(&w).unwrap();
        assert!(stops(&self.dir).is_empty());
    }

    /// What a terminal of the run's launch `spawn` is started with.
    fn terminal(&self, spawn: &str) -> LaunchSpec {
        LaunchSpec {
            argv: vec!["sleep".into(), "1".into()],
            cwd: self.tree.clone(),
            name: "w-t".into(),
            tags: BTreeMap::from([
                ("makiba.role".into(), "worker".into()),
                ("makiba.spawn".into(), spawn.into()),
                ("makiba.org".into(), self.state.display().to_string()),
                ("makiba.task_id".into(), "t".into()),
            ]),
            env: BTreeMap::new(),
            unset: Vec::new(),
        }
    }

    /// makibad's launch pass over a run that had a terminal, still listed when `listed`, and is
    /// given its next one.
    fn relaunch(&self, listed: bool) {
        let base = Stub::new();
        if listed {
            base.launch(&self.terminal("s-old")).unwrap();
        }
        self.relaunch_on(&base);
    }

    fn relaunch_on(&self, base: &dyn Base) {
        let w = self.ledger();
        let tree = self.tree.to_string_lossy().into_owned();
        for (spawn, stage) in [("s-old", "failed"), ("s-new", "settings_ready")] {
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                     VALUES ((SELECT id FROM runs WHERE task_id = 't'), ?1, 'claude_code', 'b', ?2, ?3)",
                    [spawn, &tree, stage],
                )
                .unwrap();
        }
        let launch = Launch::new(&self.state, "127.0.0.1:1".into())
            .with_sandbox(SandboxTrial::of(Path::new(TRUE)));
        assert_eq!(launch.pass(&w, base).unwrap(), ["w-t"]);
        let spawns: Vec<String> = base
            .list()
            .unwrap()
            .into_iter()
            .map(|t| t.tags["makiba.spawn"].clone())
            .collect();
        assert_eq!(spawns, ["s-new"]);
    }
}

/// A base where the terminal a dead makibad asked for starts right after the first list, which
/// does not show it, and begins a Bash call.
struct Late<'a> {
    stub: Stub,
    run: &'a Run,
    started: AtomicBool,
}

impl Base for Late<'_> {
    fn name(&self) -> &'static str {
        self.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        let listed = self.stub.list();
        if !self.started.swap(true, Ordering::SeqCst) {
            self.stub.launch(&self.run.terminal("s-new")).unwrap();
            let live = json!({"command": "sleep 1000000"});
            self.run.pre("Bash", &live, "toolu_live");
        }
        listed
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

/// The case the Issue reproduces: an Edit two days old, still alive, writes between a Write's write
/// and its post-hook. The Write does not certify the Edit's bytes, which came from a source the
/// push refuses; it says whose they may be; and what it says to do gives the file a certificate
/// while the Edit, and a Bash call older still, are open.
#[test]
fn a_write_does_not_certify_what_a_day_old_edit_wrote() {
    let r = Run::new();
    r.open_bash("sleep 1000000", "toolu_bash", TWO_DAYS);
    let edit = r.edit("two", "TWO");
    r.pre("Edit", &edit, "toolu_edit");
    r.age("toolu_edit", TWO_DAYS);
    r.next();
    // The Write writes its own content, and then the Edit writes.
    let write = r.write("mine\n");
    let (code, err) = r.call("Write", &write, "toolu_write", LAUNDERED);
    assert!(!r.pushable(LAUNDERED), "the Write certified the Edit's");
    assert_eq!((code, r.read().as_str()), (2, LAUNDERED), "{err}");
    assert!(err.contains("(line S-27: "), "{err}");
    assert!(err.contains("Edit of a.txt: \"two\""), "{err}");
    assert!(err.contains(WAY_OUT), "{err}");
    // The advice followed.
    let (code, err) = r.call("Write", &write, "toolu_whole", "mine\n");
    assert_eq!((code, r.read().as_str()), (0, "mine\n"), "{err}");
    assert_eq!(r.push(), None);
    assert!(r.record("toolu_edit").exists() && r.record("toolu_bash").exists());
}

/// The Edit's own post-hook, two days late, ends its record and certifies its bytes from their own
/// source, which the push still judges.
#[test]
fn a_day_old_edits_own_post_hook_ends_its_record() {
    let r = Run::new();
    let edit = r.edit("two", "TWO");
    r.pre("Edit", &edit, "toolu_edit");
    r.age("toolu_edit", TWO_DAYS);
    r.next();
    r.put(LAUNDERED);
    let (code, err) = r.post("Edit", &edit, "toolu_edit");
    assert_eq!((code, r.read().as_str()), (0, LAUNDERED), "{err}");
    let certs = certified(&r.dir);
    assert!(certs.iter().any(|c| c.raw == id_of(LAUNDERED)));
    assert!(!r.pushable(LAUNDERED));
    assert!(!r.record("toolu_edit").exists());
}

/// A Bash call two days old may still write any file: an Edit and a Write that end with bytes not
/// their own certify nothing and say so. An Edit's own bytes are certified as ever.
#[test]
fn a_day_old_bash_call_keeps_bytes_not_a_calls_own_uncertified() {
    let r = Run::new();
    r.open_bash("sleep 1000000", "toolu_bash", TWO_DAYS);
    let (code, err) = r.call("Write", &r.write(START), "toolu_start", START);
    assert_eq!(code, 0, "{err}");
    for (tool, input) in [("Edit", r.edit("two", "TWO")), ("Write", r.write("mine\n"))] {
        let left = format!("program's, beside {tool}\n");
        let (code, err) = r.call(tool, &input, "toolu_beside", &left);
        assert!(!r.pushable(&left), "{tool}");
        assert_eq!((code, r.read()), (2, left), "{tool}: {err}");
        assert!(err.contains("Bash: \"sleep 1000000\""), "{tool}: {err}");
        assert!(err.contains(WAY_OUT), "{tool}: {err}");
        assert_eq!(r.call("Write", &r.write(START), "toolu_back", START).0, 0);
    }
    let left = "one\nTWO\nthree\n";
    let (code, err) = r.call("Edit", &r.edit("two", "TWO"), "toolu_own", left);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.push(), None);
}

/// Where the open Bash call was not judged before the Write began, the check puts the Write's file
/// back: in the Write's own post-hook, or later when another call holds the batch. The Write says
/// in both that this may happen, and the check that does it names the Write.
#[test]
fn a_write_whose_file_is_put_back_says_so() {
    for held in [false, true] {
        let r = Run::new();
        let other = json!({"file_path": r.tree.join("b.txt"), "content": "b\n"});
        r.pre("Write", &other, "toolu_hold");
        r.pre("Bash", &json!({"command": "program"}), "toolu_bash");
        r.age("toolu_bash", MINUTES);
        let write = r.write("mine\n");
        r.pre("Write", &write, "toolu_write");
        r.put("program's\n");
        if !held {
            assert_eq!(r.post("Write", &other, "toolu_hold").0, 0);
        }
        let (code, err) = r.post("Write", &write, "toolu_write");
        assert_eq!(code, 2, "{held}: {err}");
        assert!(err.contains("may put the file back"), "{held}: {err}");
        assert!(err.contains(WAY_OUT), "{held}: {err}");
        let mut said = err;
        if held {
            assert_eq!(r.read(), "program's\n");
            said = r.post("Write", &other, "toolu_hold").1;
        }
        assert_eq!(r.read(), STRAY, "{held}: {said}");
        assert!(said.contains("the change is undone"), "{held}: {said}");
        assert!(said.contains("Write of a.txt: \"mine\""), "{held}: {said}");
        assert!(!r.pushable("program's\n"), "{held}");
        let (code, err) = r.call("Write", &write, "toolu_again", "mine\n");
        assert_eq!((code, r.read().as_str()), (0, "mine\n"), "{held}: {err}");
        assert!(r.pushable("mine\n"), "{held}");
    }
}

/// makibad starts a run's next terminal once the earlier one is ended, and with it every call the
/// earlier one had in flight: from the next terminal's first call on their records are gone,
/// however old they are, and hold back neither a certificate nor makibad's `place`.
#[test]
fn a_relaunch_ends_the_records_of_the_terminal_before_it() {
    // The age of the calls, whether a check judged them, and whether the base still lists the
    // earlier terminal.
    for (age, judged, listed) in [
        (TWO_DAYS, true, true),
        (MINUTES, true, false),
        (0, false, true),
    ] {
        let case = format!("{age} {judged} {listed}");
        let r = Run::new();
        for (tool, input, id) in [
            ("Bash", json!({"command": "sleep 1000000"}), "toolu_bash"),
            ("Edit", r.edit("two", "TWO"), "toolu_edit"),
        ] {
            r.pre(tool, &input, id);
            r.age(id, age);
        }
        if judged {
            r.next();
        }
        r.relaunch(listed);
        assert_eq!(r.place("placed\n"), Ok(()), "{case}");
        r.next();
        for id in ["toolu_bash", "toolu_edit"] {
            assert!(!r.record(id).exists(), "{case}: {id}");
        }
        // Mixed line ends: bytes the check does not compute, so an Edit of them is not certified.
        let mixed = "one\r\ntwo\nthree\n";
        let (code, err) = r.call("Write", &r.write(mixed), "toolu_mixed", mixed);
        assert_eq!(code, 0, "{case}: {err}");
        let left = "one\r\nthree\n";
        let (code, err) = r.call("Edit", &r.edit("two", ""), "toolu_new", left);
        assert_eq!(code, 2, "{case}: {err}");
        assert!(!r.pushable(left), "{case}");
        let (code, err) = r.call("Write", &r.write(left), "toolu_whole", left);
        assert_eq!(code, 0, "{case}: {err}");
        // The ended records hold back no certificate of a patch either.
        let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n-three\n+THREE\n*** End Patch";
        let patch = json!({ "command": patch });
        let left = "one\r\nTHREE\n";
        let (code, err) = r.call("apply_patch", &patch, "toolu_patch", left);
        assert_eq!(code, 0, "{case}: {err}");
        assert!(r.pushable(left), "{case}");
    }
}

/// What the ended terminal's Bash call left is still judged, at the next terminal's first call.
#[test]
fn a_relaunch_does_not_accept_what_the_ended_call_wrote() {
    let r = Run::new();
    r.pre("Bash", &json!({"command": "program"}), "toolu_bash");
    r.put("program's\n");
    r.relaunch(true);
    let (code, err) = r.judged();
    assert_eq!((code, r.read().as_str()), (2, STRAY), "{err}");
    assert!(!r.record("toolu_bash").exists());
}

/// A terminal that a makibad which died had asked for may start after the launch listed the
/// terminals, and is then the run's: the launch ends the calls of the terminal before it, and not
/// the late one's, whose bytes a Write does not certify.
#[test]
fn a_relaunch_keeps_the_calls_of_a_terminal_that_starts_late() {
    let r = Run::new();
    r.open_bash("sleep 1", "toolu_old", MINUTES);
    let late = Late {
        stub: Stub::new(),
        run: &r,
        started: AtomicBool::new(false),
    };
    r.relaunch_on(&late);
    assert!(!r.record("toolu_old").exists(), "the earlier call's");
    assert!(r.record("toolu_live").exists(), "the late terminal's");
    r.age("toolu_live", MINUTES);
    r.next();
    let (code, err) = r.call("Write", &r.write("mine\n"), "toolu_write", "program's\n");
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("Bash: \"sleep 1000000\""), "{err}");
    assert!(!r.pushable("program's\n"));
}

/// The person's no to a stop goes on in the same terminal, so a call in flight may still write: its
/// record stays through the reset of the state, and goes at the call's post-hook, which certifies
/// nothing. A call that ended while the stop stood leaves none.
#[test]
fn the_persons_no_to_a_stop_ends_no_call() {
    let r = Run::new();
    let edit = r.edit("two", "TWO");
    let ended = json!({"command": "true"});
    r.pre("Edit", &edit, "toolu_edit");
    r.pre("Bash", &ended, "toolu_ended");
    let late = json!({"file_path": r.tree.join("b.txt"), "content": "late\n"});
    r.pre("Write", &late, "toolu_late");
    std::fs::write(r.tree.join("b.txt"), "late\n").unwrap();
    write_stop(&r.dir, "a test's stop", &[], &[]).unwrap();
    assert_eq!(r.post("Bash", &ended, "toolu_ended").0, 0);
    r.answered_no();
    assert_eq!(r.held(), ["toolu_edit", "toolu_late"]);
    // The first event after the no, before any state is saved.
    assert_eq!(r.post("Write", &late, "toolu_late").0, 0);
    assert!(!r.pushable("late\n"));
    r.next();
    assert_eq!(r.held(), ["toolu_edit"]);
    let write = r.write("mine\n");
    let (code, err) = r.call("Write", &write, "toolu_write", LAUNDERED);
    assert!(!r.pushable(LAUNDERED), "the Write certified the Edit's");
    assert!(code == 2 && err.contains("Edit of a.txt: \"two\""), "{err}");
    let (code, err) = r.call("Write", &write, "toolu_whole", "mine\n");
    assert_eq!((code, r.read().as_str()), (0, "mine\n"), "{err}");
    let before = certified(&r.dir).len();
    let (code, err) = r.post("Edit", &edit, "toolu_edit");
    assert_eq!((code, r.read().as_str()), (0, "mine\n"), "{err}");
    assert!(!r.record("toolu_edit").exists());
    assert_eq!(certified(&r.dir).len(), before);
    assert_eq!(r.push(), None);
}

/// `place` waits for a call whose end was not seen for a day after the call began, as before, and
/// then goes on beside its record. The bytes it placed stay when the old call writes over them: a
/// Bash call, and an Edit whose post-hook then runs, before the placing is judged or after.
#[test]
fn place_goes_on_beside_a_day_old_record_and_its_bytes_stay() {
    let r = Run::new();
    r.open_bash("sleep 1000000", "toolu_bash", MINUTES);
    let why = r.place("placed\n").unwrap_err();
    assert!(why.contains("may still be running"), "{why}");
    assert_eq!(r.read(), STRAY);
    r.age("toolu_bash", TWO_DAYS);
    r.next();
    assert_eq!(r.place("placed\n"), Ok(()));
    assert!(r.record("toolu_bash").exists());
    r.put("old call's\n");
    let (code, err) = r.judged();
    assert_eq!((code, r.read().as_str()), (2, "placed\n"), "{err}");
    for judged in [false, true] {
        let r = Run::new();
        let edit = r.edit("two", "TWO");
        r.pre("Edit", &edit, "toolu_edit");
        r.age("toolu_edit", TWO_DAYS);
        r.next();
        assert_eq!(r.place("placed\n"), Ok(()), "{judged}");
        if judged {
            r.next();
        }
        r.put(LAUNDERED);
        let (code, err) = r.post("Edit", &edit, "toolu_edit");
        assert_eq!((code, r.read().as_str()), (2, "placed\n"), "{judged}");
        assert!(err.contains("Edit of a.txt: \"two\""), "{judged}: {err}");
        assert!(certified(&r.dir).iter().all(|c| c.raw != id_of(LAUNDERED)));
    }
}

/// `place` that writes nothing takes nothing from an old Edit: its own post-hook still certifies
/// what it wrote. One cut off before its write leaves the approved bytes to the check, which puts
/// them in place, also after the old Edit wrote and posted.
#[test]
fn a_place_that_fails_or_is_cut_off_leaves_one_owner_of_the_file() {
    for cut_off in [false, true] {
        let r = Run::new();
        let edit = r.edit("two", "TWO");
        r.pre("Edit", &edit, "toolu_edit");
        r.age("toolu_edit", TWO_DAYS);
        r.next();
        let placing = Placing {
            rel: "a.txt",
            bytes: b"placed\n",
            exec: false,
            from: json!({}),
        };
        let before = std::fs::read(r.record("toolu_edit")).ok();
        assert!(before.is_some(), "the old Edit's record is gone");
        let run = || {
            placed(&r.dir, &placing, || {
                assert!(!cut_off, "cut off");
                Err("no space".to_string())
            })
        };
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        assert_eq!(ended.is_err(), cut_off);
        if !cut_off {
            assert_eq!(ended.unwrap(), Err("no space".to_string()));
            assert_eq!(std::fs::read(r.record("toolu_edit")).ok(), before);
        }
        r.put(LAUNDERED);
        let (code, err) = r.post("Edit", &edit, "toolu_edit");
        let (want, left) = if cut_off {
            (2, "placed\n")
        } else {
            (0, LAUNDERED)
        };
        assert_eq!((code, r.read().as_str()), (want, left), "{cut_off}: {err}");
        let certs = certified(&r.dir);
        assert_eq!(certs.iter().any(|c| c.raw == id_of(LAUNDERED)), !cut_off);
    }
}

/// Once the worker writes a placed path again, the placing no longer says what it holds: an old
/// Bash call's bytes over that Write stay, as over any other, certified by nobody, and the Write
/// is told so.
#[test]
fn a_later_write_takes_a_placed_path_over() {
    let r = Run::new();
    r.open_bash("sleep 1000000", "toolu_bash", TWO_DAYS);
    assert_eq!(r.place("placed\n"), Ok(()));
    r.next();
    let write = r.write("mine\n");
    let (code, err) = r.call("Write", &write, "toolu_write", "program's\n");
    assert_eq!((code, r.read().as_str()), (2, "program's\n"), "{err}");
    assert!(err.contains(WAY_OUT), "{err}");
    assert!(!r.pushable("program's\n"));
    let (code, err) = r.call("Write", &write, "toolu_whole", "mine\n");
    assert_eq!((code, r.read().as_str()), (0, "mine\n"), "{err}");
    assert_eq!(r.push(), None);
}

/// A declared generator whose end was not seen vouches for new files for a day, as before, though
/// its record stays; and no longer once it was held over the person's no to a stop.
#[test]
fn an_old_or_held_generator_vouches_for_no_new_file() {
    for held in [false, true] {
        let r = Run::new();
        r.open_bash(
            GENERATOR,
            "toolu_generator",
            if held { MINUTES } else { TWO_DAYS },
        );
        if held {
            write_stop(&r.dir, "a test's stop", &[], &[]).unwrap();
            r.answered_no();
            r.next();
            assert_eq!(r.held(), ["toolu_generator"]);
        }
        let new = r.tree.join("new.txt");
        std::fs::write(&new, "whose\n").unwrap();
        let (code, err) = r.judged();
        assert!(code == 2 && !new.exists(), "{held}: {code} {err}");
        assert!(!r.pushable("whose\n"), "{held}");
    }
}

/// Auto mode's refusal of one call says nothing of another whose id differs only in characters a
/// file name does not take: that one's record stays, and the refused one's goes.
#[test]
fn a_refusal_marks_only_the_call_it_names() {
    let r = Run::new();
    let input = json!({"command": "sleep 1"});
    r.pre("Bash", &input, "toolu.x");
    r.pre("Bash", &input, "toolux");
    let denied = "PermissionDenied";
    r.hook_named("auto-refused", denied, "Bash", &input, "toolu.x");
    let records = || std::fs::read_dir(r.dir.join("inflight")).unwrap().count();
    assert_eq!(records(), 2);
    for f in std::fs::read_dir(r.dir.join("inflight")).unwrap() {
        let name = f.unwrap().path().file_stem().unwrap().to_owned();
        r.age(&name.to_string_lossy(), TWO_DAYS);
    }
    r.next();
    assert!(r.record("toolux").exists(), "the call that runs");
    assert_eq!(records(), 1, "the refused call's record is left");
}

/// A call a hook refused never ran, so there is no end to wait for: its record goes after a day.
#[test]
fn the_record_of_a_refused_call_goes_after_a_day() {
    let r = Run::new();
    r.pre("Bash", &json!({"command": "sleep 1"}), "toolu_refused");
    std::fs::write(r.dir.join("refused/toolu_refused"), "").unwrap();
    r.age("toolu_refused", MINUTES);
    r.next();
    assert!(r.record("toolu_refused").exists());
    r.age("toolu_refused", TWO_DAYS);
    r.next();
    assert!(!r.record("toolu_refused").exists());
}
