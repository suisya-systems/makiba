//! Issue 2050 (line L-K15): the curator's file tools add no string makibad knows to be private to
//! the person's machine (Issue 2010's list and kinds) to its curated notes or to
//! `skill-candidates.md`.
//!
//! The hook cases run `makiba hook worker-boundary` with a stand-in knowledge folder as
//! `CLAUDE_PROJECT_DIR`, a stand-in home path and e-mail written as the list, and the variable
//! makibad puts in the curator's hook command. The launch case runs `makibad` in this process on
//! the stand-in base with the `fake` agent (as tests/read_scope_1995.rs does) and reads what it
//! prepared for the curator: its sandbox denies its commands the two places (what Claude Code's
//! sandbox does with that is not measured here), its hook command names the list, and a launch
//! with an alias into those places, or whose own refresh of the list fails, is refused.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The stand-in values: a home path, git's user.name and user.email.
const HOME: &str = "/home/standin-person";
const NAME: &str = "Standin Person";
const EMAIL: &str = "standin@example.com";

/// The variable of the curator's hook command that names the list's folder.
const VAR: &str = "MAKIBA_PRIVATE_STRINGS_DIR";

const WAIT: Duration = Duration::from_secs(30);

/// A knowledge folder and a hooks folder that holds the list (or not).
struct Place {
    _dir: tempfile::TempDir,
    knowledge: PathBuf,
    hooks: PathBuf,
}

impl Place {
    fn new(with_list: bool) -> Place {
        let dir = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(dir.path()).unwrap();
        let knowledge = top.join("knowledge");
        let hooks = top.join("git-hooks");
        for d in ["curated", "raw/archive"] {
            std::fs::create_dir_all(knowledge.join(d)).unwrap();
        }
        std::fs::create_dir_all(&hooks).unwrap();
        if with_list {
            let list = private_strings::derive(
                Some(Path::new(HOME)),
                Some(NAME.into()),
                Some(EMAIL.into()),
                None,
            );
            assert_eq!(list.len(), 3, "the stand-in list: {list:?}");
            private_strings::write(&hooks, &list).unwrap();
        }
        Place {
            _dir: dir,
            knowledge,
            hooks,
        }
    }

    fn put(&self, rel: &str, text: &str) {
        let path = self.knowledge.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn at(&self, rel: &str) -> String {
        self.knowledge.join(rel).display().to_string()
    }

    /// The exit code and standard error of the curator's hook on a `tool` call with `input`.
    fn curator(&self, tool: &str, input: Value) -> (i32, String) {
        self.hook(tool, input, true)
    }

    /// As `curator`, the hook's command naming the list's folder only when `named`.
    fn hook(&self, tool: &str, input: Value, named: bool) -> (i32, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "worker-boundary"])
            .env_clear()
            .env("HOME", self.knowledge.parent().unwrap())
            .env("CLAUDE_PROJECT_DIR", &self.knowledge)
            .current_dir(&self.knowledge)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if named {
            c.env(VAR, &self.hooks);
        }
        let mut child = c.spawn().expect("spawn makiba");
        let payload = json!({"tool_name": tool, "tool_input": input});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait for makiba");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

/// A refusal of hook worker-boundary under L-K15 naming `words`, and no stand-in value.
fn assert_refused(what: &str, (code, err): (i32, String), words: &str) {
    assert_eq!(code, 2, "{what}: not refused: {err}");
    assert!(
        err.contains("refused by hook worker-boundary (line L-K15"),
        "{what}: not refused under L-K15: {err}"
    );
    assert!(
        err.contains(words),
        "{what}: does not name {words:?}: {err}"
    );
    for value in [HOME, NAME, EMAIL] {
        assert!(!err.contains(value), "{what}: shows {value:?}: {err}");
    }
}

fn assert_allowed(what: &str, (code, err): (i32, String)) {
    assert_eq!(code, 0, "{what}: refused: {err}");
}

#[test]
fn a_write_adding_the_home_path_to_a_curated_note_is_refused_naming_the_kind() {
    let p = Place::new(true);
    let file = p.at("curated/new-note.md");
    assert_refused(
        "a new curated note holding the home path",
        p.curator(
            "Write",
            json!({"file_path": file, "content": format!("see {HOME}/notes\n")}),
        ),
        "the home folder path",
    );
    assert!(!Path::new(&file).exists());
}

#[test]
fn every_file_tool_is_checked_on_skill_candidates_and_curated() {
    let p = Place::new(true);
    p.put("curated/note.md", "# Note\nplain line\n");
    p.put("skill-candidates.md", "pattern: x\n");
    p.put("curated/book.ipynb", "{}\n");
    assert_refused(
        "an Edit of a curated note",
        p.curator(
            "Edit",
            json!({"file_path": p.at("curated/note.md"), "old_string": "plain line",
                   "new_string": format!("mail {EMAIL}")}),
        ),
        "git's user.email",
    );
    assert_refused(
        "a MultiEdit of skill-candidates.md",
        p.curator(
            "MultiEdit",
            json!({"file_path": p.at("skill-candidates.md"), "edits": [
                {"old_string": "pattern: x", "new_string": format!("pattern: x\nwho: {EMAIL}")}
            ]}),
        ),
        "git's user.email",
    );
    assert_refused(
        "a NotebookEdit under curated/",
        p.curator(
            "NotebookEdit",
            json!({"notebook_path": p.at("curated/book.ipynb"), "new_source": EMAIL}),
        ),
        "git's user.email",
    );
    assert_refused(
        "a Write of skill-candidates.md",
        p.curator(
            "Write",
            json!({"file_path": p.at("skill-candidates.md"),
                   "content": format!("pattern: x\nname: {NAME}\n")}),
        ),
        "git's user.name",
    );
}

#[test]
fn a_write_that_raises_no_count_passes() {
    let p = Place::new(true);
    p.put("curated/held.md", &format!("mail {EMAIL}\nplain\n"));
    p.put("curated/clean.md", "plain\n");
    assert_allowed(
        "an Edit elsewhere in a note that already holds the e-mail",
        p.curator(
            "Edit",
            json!({"file_path": p.at("curated/held.md"), "old_string": "plain",
                   "new_string": "clean"}),
        ),
    );
    assert_allowed(
        "a Write keeping its one occurrence",
        p.curator(
            "Write",
            json!({"file_path": p.at("curated/held.md"),
                   "content": format!("mail {EMAIL}\nother\n")}),
        ),
    );
    assert_allowed(
        "a clean Write of a new curated note",
        p.curator(
            "Write",
            json!({"file_path": p.at("curated/fresh.md"), "content": "a lesson\n"}),
        ),
    );
    assert_allowed(
        "a clean Edit of a curated note",
        p.curator(
            "Edit",
            json!({"file_path": p.at("curated/clean.md"), "old_string": "plain",
                   "new_string": "kept"}),
        ),
    );
    assert_allowed(
        "a Write under raw/archive/ holding the e-mail",
        p.curator(
            "Write",
            json!({"file_path": p.at("raw/archive/n.md"), "content": EMAIL}),
        ),
    );
}

#[test]
fn a_missing_list_refuses_a_curated_write_only() {
    let p = Place::new(false);
    assert_refused(
        "a curated write without the list",
        p.curator(
            "Write",
            json!({"file_path": p.at("curated/x.md"), "content": "plain\n"}),
        ),
        "the list of known private strings",
    );
    assert_allowed(
        "a write under raw/archive/ without the list",
        p.curator(
            "Write",
            json!({"file_path": p.at("raw/archive/x.md"), "content": "plain\n"}),
        ),
    );
}

#[test]
fn a_worker_without_the_variable_is_not_checked() {
    let p = Place::new(true);
    assert_allowed(
        "a write holding the home path, the hook's command naming no list",
        p.hook(
            "Write",
            json!({"file_path": p.at("curated/x.md"), "content": HOME}),
            false,
        ),
    );
}

#[test]
fn a_write_through_a_link_is_refused() {
    let p = Place::new(true);
    p.put("raw/archive/n.md", "plain\n");
    p.put("curated/x.md", "plain\n");
    std::os::unix::fs::symlink("../raw/archive/n.md", p.knowledge.join("curated/n.md")).unwrap();
    std::os::unix::fs::symlink("../../curated/x.md", p.knowledge.join("raw/archive/l.md")).unwrap();
    assert_refused(
        "a clean Write through a curated link to raw/archive/",
        p.curator(
            "Write",
            json!({"file_path": p.at("curated/n.md"), "content": "clean\n"}),
        ),
        "symbolic link",
    );
    assert_refused(
        "a Write through a raw/archive/ link into curated/",
        p.curator(
            "Write",
            json!({"file_path": p.at("raw/archive/l.md"), "content": EMAIL}),
        ),
        "symbolic link",
    );
}

#[derive(Default)]
struct Recording {
    stub: Stub,
}

#[derive(Clone, Default)]
struct Shared(Arc<Recording>);

impl Base for Shared {
    fn name(&self) -> &'static str {
        self.0.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.0.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.0.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.0.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.0.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.0.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.0.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.0.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.0.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.0.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.0.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.0.stub.worker_denies()
    }
}

fn wait<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if let Some(v) = f() {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// The commands of the settings' `PreToolUse` hooks.
fn commands(v: &Value) -> Vec<String> {
    v["hooks"]["PreToolUse"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
        .filter_map(|h| h["command"].as_str().map(String::from))
        .collect()
}

/// The launch's stage and its failure reason, from `state.db`.
fn stage(db: &Path, spawn: &str) -> Option<(String, Option<String>)> {
    let c = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()?;
    c.query_row(
        "SELECT stage, failed_reason FROM run_launch WHERE spawn_id = ?1",
        [spawn],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .ok()
}

fn failed(db: &Path, spawn: &str) -> String {
    wait(|| match stage(db, spawn) {
        Some((s, why)) if s == "failed" => Some(why.unwrap_or_default()),
        _ => None,
    })
    .unwrap_or_else(|| panic!("the launch {spawn} did not fail: {:?}", stage(db, spawn)))
}

#[test]
fn the_curators_launch_names_the_list_denies_its_commands_and_refuses_aliases() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    let state = root.join("state");
    for f in [
        "state",
        "tmp",
        "share",
        "knowledge",
        "secretary",
        "docs",
        "workers",
        "home",
        "k-ok",
        "k-link",
        "k-hard",
        "k-f1",
    ] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    let gitconfig = root.join("gitconfig");
    std::fs::write(
        &gitconfig,
        format!("[user]\n\tname = {NAME}\n\temail = {EMAIL}\n"),
    )
    .unwrap();
    // An alias out of curated/: a symbolic link to a note under raw/archive/.
    for d in ["k-link/curated", "k-link/raw/archive"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("k-link/raw/archive/n.md"), "plain\n").unwrap();
    std::os::unix::fs::symlink("../raw/archive/n.md", root.join("k-link/curated/n.md")).unwrap();
    // An alias by a hard link: raw/archive/h.md is the same file as curated/h.md.
    for d in ["k-hard/curated", "k-hard/raw/archive"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("k-hard/curated/h.md"), "plain\n").unwrap();
    std::fs::hard_link(
        root.join("k-hard/curated/h.md"),
        root.join("k-hard/raw/archive/h.md"),
    )
    .unwrap();

    let _held = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: this file starts one organization, before any thread of it runs; the hook cases
    // clear their children's environment.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("GIT_CONFIG_GLOBAL", &gitconfig);
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!(["true", root.join("record")]).to_string(),
        );
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("TMPDIR", root.join("tmp"));
    }
    let db = state.join("state.db");
    let curator = |w: &StateWriter, folder: &str| {
        add_launch(
            w,
            Role::Curator,
            &root.join(folder),
            "the brief",
            None,
            "fake",
        )
        .unwrap()
    };
    let (ok, link, hard) = {
        let w = StateWriter::open(&db).unwrap();
        // A document run: a worker's launch without a repository.
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t2",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't2'), 'spawn-t2', 'document',
                         'fake', 'the brief', ?1)",
                [root.join("docs/t2").to_string_lossy()],
            )
            .unwrap();
        (
            curator(&w, "k-ok"),
            curator(&w, "k-link"),
            curator(&w, "k-hard"),
        )
    };
    let base = Shared::default();
    {
        let (dir, base) = (state.clone(), base.clone());
        let stop = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop));
    }
    let settings = |name: String| -> Option<Value> {
        let text = std::fs::read_to_string(state.join("settings").join(name)).ok()?;
        serde_json::from_str(&text).ok()
    };
    let curator_settings = wait(|| {
        matches!(stage(&db, &ok), Some((s, _)) if s != "planned" && s != "worktree_ready")
            .then(|| settings(format!("curator-{ok}.json")))
            .flatten()
    })
    .unwrap_or_else(|| panic!("the curator's settings: {:?}", stage(&db, &ok)));
    let worker_settings = wait(|| settings("t2.json".into())).expect("the document run's settings");

    // The curator's commands are denied the two places, which exist; its file tools are not.
    let k = root.join("k-ok");
    let deny_write = strings(&curator_settings["sandbox"]["filesystem"]["denyWrite"]);
    for place in [k.join("curated"), k.join("skill-candidates.md")] {
        let shown = place.display().to_string();
        assert!(
            deny_write.contains(&shown),
            "the curator's denyWrite lacks {shown}: {deny_write:?}"
        );
        assert!(place.exists(), "{shown} was not made before the launch");
    }
    assert!(k.join("curated").is_dir() && k.join("skill-candidates.md").is_file());
    let rules = strings(&curator_settings["permissions"]["deny"]);
    let named: Vec<&String> = rules
        .iter()
        .filter(|r| r.contains("curated") || r.contains("skill-candidates.md"))
        .collect();
    assert!(
        named.is_empty(),
        "a permission rule denies the curator's file tools a protected place: {named:?}"
    );
    // Its boundary hook names the list's folder in its own command; a worker's does not.
    let hooks = state.join("git-hooks");
    let want = format!("{VAR}='{}' ", hooks.display());
    let boundary: Vec<String> = commands(&curator_settings)
        .into_iter()
        .filter(|c| c.ends_with(" hook worker-boundary"))
        .collect();
    assert!(
        !boundary.is_empty() && boundary.iter().all(|c| c.starts_with(&want)),
        "the curator's worker-boundary command does not name the list: {boundary:?}"
    );
    let worker_boundary: Vec<String> = commands(&worker_settings)
        .into_iter()
        .filter(|c| c.contains("hook worker-boundary"))
        .collect();
    assert!(!worker_boundary.is_empty(), "{worker_settings}");
    assert!(
        worker_boundary.iter().all(|c| !c.contains(VAR)),
        "a worker's hook names the list: {worker_boundary:?}"
    );
    assert!(
        hooks.join(private_strings::FILE).is_file(),
        "no list in the hooks folder"
    );

    // A launch with an alias into the protected places is refused, naming it relative only.
    for (spawn, folder, rel) in [
        (&link, "k-link", "curated/n.md"),
        (&hard, "k-hard", "curated/h.md"),
    ] {
        let why = failed(&db, spawn);
        assert!(
            why.contains(rel),
            "{folder}: the reason does not name {rel}: {why}"
        );
        assert!(
            !why.contains(&root.join(folder).display().to_string()),
            "{folder}: the reason names the absolute folder: {why}"
        );
        assert!(
            settings(format!("curator-{spawn}.json")).is_none(),
            "{folder}: settings were written"
        );
    }

    // F1: a curator launch whose own refresh of the list fails is refused, though a list from
    // makibad's start is still there to read.
    std::fs::write(&gitconfig, "[[[ not a config\n").unwrap();
    assert!(hooks.join(private_strings::FILE).is_file());
    let f1 = {
        let w = StateWriter::open(&db).unwrap();
        curator(&w, "k-f1")
    };
    let why = failed(&db, &f1);
    assert!(
        why.contains("known private strings"),
        "the reason does not name the list: {why}"
    );
    assert!(
        settings(format!("curator-{f1}.json")).is_none(),
        "settings were written for a launch whose refresh failed"
    );

    // The rules the curator reads say what the hook and its sandbox refuse.
    makiba::agents::write_rules(makiba::agents::Role::Curator).unwrap();
    let placed = std::fs::read_to_string(makiba::agents::rules_path(makiba::agents::Role::Curator))
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for part in [
        "Change files under `curated/`, and `skill-candidates.md`, only with the Write and Edit tools",
        "your sandbox refuses your commands' writes there",
        "The boundary hook refuses a Write or Edit under `curated/` or of `skill-candidates.md` that adds a string makibad knows to be private",
        "naming its kind: take the string out, and never write it another way",
    ] {
        assert!(placed.contains(part), "the curator's rules lack {part:?}");
    }
}
