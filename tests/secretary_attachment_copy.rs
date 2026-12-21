//! Issue 1440: the secretary reads the files the person attaches for it. The base keeps an
//! attachment beside the receiving terminal, under `<state home>/herdr-core/<session>/files/<T>/`
//! (`T` the terminal's id), where the secretary's settings deny every tool. `makibad`, outside any
//! sandbox, copies each regular file found directly in the folder of a live secretary terminal to
//! `<state>/attachments/<T>/<name>`, which the secretary can read, and names that folder to the
//! secretary as `MAKIBA_ATTACHMENTS` in its launch settings. The secretary's settings keep their
//! denies on the base's state folder and gain no allowRead of the base's folder and no exception
//! rule.
//!
//! What is checked: a regular file is copied byte for byte, a name ending in `.part` included; a
//! link, a subfolder, another terminal's folder and a file beside `files/` are not; nothing under
//! the base's folder changes; what a stopped copy left in `attachments/.incoming/` is removed; the
//! settings name the folder and keep the denies; a session that is not one plain path part names no
//! folder; the secretary's rules name `$MAKIBA_ATTACHMENTS` and no default path.
//!
//! `makibad` runs in this process (`daemon::run_until`, `MAKIBA_DOOR=none`) on a recording wrapper
//! of the stand-in base, with the `fake` agent and `XDG_STATE_HOME` set to a scratch folder. The
//! test waits on the copy appearing; the time cap is only a hang watchdog.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: the test waits on the launch the base records and on the copy.
const WAIT: Duration = Duration::from_secs(60);

const SHOT: &[u8] = b"\x89PNG\r\n\x1a\n the person's screenshot";
const PART: &[u8] = b"a file whose own name ends in .part";
const SECRET: &[u8] = b"a file outside the attachments folder";

#[derive(Default)]
struct Recording {
    stub: Stub,
    launched: Mutex<Vec<LaunchSpec>>,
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
        self.0.launched.lock().unwrap().push(spec.clone());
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

/// The organization once the copy has been made.
struct Org {
    root: PathBuf,
    state: PathBuf,
    /// `<XDG_STATE_HOME>/herdr-core/<session>`.
    session_dir: PathBuf,
    /// The secretary terminal's id.
    terminal: String,
    settings: Value,
    text: String,
    /// The base's folder as laid out, before `makibad` copied anything.
    laid_out: BTreeMap<PathBuf, Option<Vec<u8>>>,
    _knowledge: makibad::Knowledge,
}

/// Every path under `dir`, relative, with a file's bytes (`None` for a folder or a link, whose
/// target is kept in the name).
fn tree(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(dir).unwrap().to_path_buf();
            let meta = std::fs::symlink_metadata(&p).unwrap();
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&p).unwrap();
                out.insert(rel.join(format!("-> {}", target.display())), None);
            } else if meta.is_dir() {
                out.insert(rel, None);
                stack.push(p);
            } else {
                out.insert(rel, Some(std::fs::read(&p).unwrap()));
            }
        }
    }
    out
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let until = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < until, "{what} within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn org() -> &'static Org {
    static ORG: OnceLock<Org> = OnceLock::new();
    ORG.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let state = root.join("state");
        for f in [
            "state",
            "tmp",
            "share",
            "knowledge",
            "secretary",
            "claude",
            "workers",
            "docs",
            "repos",
            "xdg-state",
        ] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        // What a copy stopped half way left behind.
        let incoming = state.join("attachments").join(".incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        std::fs::write(incoming.join("left-over"), b"half a file").unwrap();
        let secretary = root.join("secretary");
        let knowledge = makibad::use_knowledge(&root.join("knowledge"));
        // SAFETY: set once, by the first test to get here, before this process starts its
        // daemon thread; every other test waits on this initialisation.
        unsafe {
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
            std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
            std::env::set_var("XDG_STATE_HOME", root.join("xdg-state"));
        }
        let session = makiba::daemon::base_session();
        let session_dir = root.join("xdg-state").join("herdr-core").join(&session);
        let spawn = {
            let w = StateWriter::open(&state.join("state.db")).unwrap();
            add_launch(&w, Role::Secretary, &secretary, "the brief", None, "fake").unwrap()
        };
        let base = Shared::default();
        {
            let (dir, base) = (state.clone(), base.clone());
            let stop = Arc::new(AtomicBool::new(false));
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop));
        }
        // Wait on the list itself: the stand-in records a launch before it makes the terminal.
        let found = Mutex::new(None);
        wait_for("the stand-in lists the secretary's terminal", || {
            let listed = base.list().unwrap();
            let t = listed.into_iter().find(|t| t.name == "secretary");
            *found.lock().unwrap() = t.map(|t| t.id.0);
            found.lock().unwrap().is_some()
        });
        let terminal = found
            .into_inner()
            .unwrap()
            .expect("the wait saw the terminal");
        // The base's folder: the secretary terminal's attachments and what must not be copied.
        let files = session_dir.join("files");
        let own = files.join(&terminal);
        std::fs::create_dir_all(own.join("sub")).unwrap();
        std::fs::create_dir_all(files.join("t-other")).unwrap();
        std::fs::write(root.join("secret.txt"), SECRET).unwrap();
        std::fs::write(session_dir.join("peers.json"), b"{}").unwrap();
        std::fs::write(own.join("sub").join("deep.png"), SHOT).unwrap();
        std::fs::write(files.join("t-other").join("theirs.png"), SHOT).unwrap();
        std::os::unix::fs::symlink(root.join("secret.txt"), own.join("link.png")).unwrap();
        std::fs::write(own.join("shot.png.part"), PART).unwrap();
        std::fs::write(own.join("shot.png"), SHOT).unwrap();
        let laid_out = tree(&session_dir);
        let copies = state.join("attachments").join(&terminal);
        wait_for("makibad copied the attachments", || {
            copies.join("shot.png").is_file() && copies.join("shot.png.part").is_file()
        });
        let path = state.join(format!("settings/secretary-{spawn}.json"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Org {
            settings: serde_json::from_str(&text).unwrap(),
            text,
            root,
            state,
            session_dir,
            terminal,
            laid_out,
            _knowledge: knowledge,
        }
    })
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_regular_file_of_the_secretarys_terminal_is_copied_byte_for_byte() {
    let org = org();
    let copies = org.state.join("attachments").join(&org.terminal);
    assert_eq!(std::fs::read(copies.join("shot.png")).unwrap(), SHOT);
    assert_eq!(std::fs::read(copies.join("shot.png.part")).unwrap(), PART);
}

#[test]
fn no_link_subfolder_other_terminal_or_file_beside_the_folder_is_copied() {
    let org = org();
    let copied = tree(&org.state.join("attachments"));
    let names: Vec<String> = copied.keys().map(|p| p.display().to_string()).collect();
    let mut expected = vec![
        ".incoming".to_string(),
        org.terminal.clone(),
        format!("{}/shot.png", org.terminal),
        format!("{}/shot.png.part", org.terminal),
    ];
    expected.sort();
    let mut found = names.clone();
    found.sort();
    assert_eq!(
        found, expected,
        "the attachments folder holds more or less than the two regular files"
    );
    for (path, bytes) in &copied {
        assert_ne!(
            bytes.as_deref(),
            Some(SECRET),
            "{} holds the file the link points to",
            path.display()
        );
    }
}

#[test]
fn nothing_under_the_bases_folder_changes() {
    let org = org();
    assert_eq!(
        tree(&org.session_dir),
        org.laid_out,
        "makibad changed the base's folder"
    );
    assert!(org.root.join("secret.txt").is_file());
}

#[test]
fn what_a_stopped_copy_left_is_removed() {
    let org = org();
    let incoming = org.state.join("attachments").join(".incoming");
    let left: Vec<_> = std::fs::read_dir(&incoming)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "left in {}: {left:?}", incoming.display());
}

#[test]
fn the_secretarys_settings_name_the_folder_and_keep_the_denies() {
    let org = org();
    let s = &org.settings;
    assert_eq!(
        s["env"]["MAKIBA_ATTACHMENTS"].as_str(),
        Some(org.state.join("attachments").to_str().unwrap()),
        "{}",
        org.text
    );
    // The secretary's sandbox reopens its own places (Issue 2032), never the base's folder.
    let base_state = org.root.join("xdg-state").join("herdr-core");
    for entry in strings(&s["sandbox"]["filesystem"]["allowRead"]) {
        let entry = Path::new(&entry);
        assert!(
            !entry.starts_with(&base_state) && !base_state.starts_with(entry),
            "the sandbox re-allows reading the base's folder with {}: {}",
            entry.display(),
            org.text
        );
    }
    let deny = strings(&s["permissions"]["deny"]);
    for rule in [
        "Read(~/.local/state/herdr-core/**)",
        "Edit(~/.local/state/herdr-core/**)",
    ] {
        assert!(deny.iter().any(|d| d == rule), "no {rule}: {}", org.text);
    }
    for list in ["deny", "ask", "allow"] {
        for rule in strings(&s["permissions"][list]) {
            assert!(
                !rule.starts_with("Read(!") && !rule.starts_with("Edit(!"),
                "an exception rule in {list}: {rule}"
            );
            assert!(
                list != "allow" || !rule.contains("herdr-core"),
                "an allow names the base's folder: {rule}"
            );
        }
    }
    let deny_read = strings(&s["sandbox"]["filesystem"]["denyRead"]);
    let deny_write = strings(&s["sandbox"]["filesystem"]["denyWrite"]);
    for list in [&deny_read, &deny_write] {
        assert!(
            list.iter().any(|d| d == "~/.local/state/herdr-core"),
            "{}",
            org.text
        );
    }
}

#[test]
fn a_session_that_is_not_one_plain_path_part_names_no_folder() {
    let org = org();
    for bad in ["", ".", "..", "a/b", "../x", "/abs"] {
        assert_eq!(makiba::base::attachments_root(bad), None, "{bad:?}");
    }
    assert_eq!(
        makiba::base::attachments_root("makiba"),
        Some(
            org.root
                .join("xdg-state")
                .join("herdr-core")
                .join("makiba")
                .join("files")
        )
    );
}

#[test]
fn the_secretarys_rules_name_the_variable_and_no_default_path() {
    let _ = org();
    makiba::agents::write_rules(makiba::agents::Role::Secretary).unwrap();
    let text = std::fs::read_to_string(makiba::agents::rules_path(makiba::agents::Role::Secretary))
        .unwrap();
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("$MAKIBA_ATTACHMENTS/<T>/<name>"),
        "the rules do not name the copy's place"
    );
    assert!(
        !flat.contains("makiba/attachments"),
        "the rules name a default path"
    );
}
