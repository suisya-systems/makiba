//! Issue 1996, slice A: makibad drafts the folders under home a project's workers may read.
//!
//! - `makiba setup` recognises the tool groups a repository's files show and, on the person's
//!   yes, keeps their folders as the project's `read_paths` (read by slug with `config get`; no
//!   verb sets it).
//! - Each worker launch reopens git's configuration and `~/bin`, `~/.local/bin` (`ALWAYS`), the
//!   groups its own worktree's files show and its project's `read_paths`, not every `TOOLS` entry:
//!   another project's tool folders stay closed.
//! - The screen's card of a kept proposal shows the draft before the approval.
//! - No route of the draft crosses a line (`read_scope::crossing`): `/mnt`, `~/.ssh`, `~/.aws`,
//!   `~/.docker` and credential files are refused at the proposal, at the apply and at the launch.
//!
//! One home and one set of makiba folders per test process (`world`), set before any test reads
//! the environment; the launch test runs `makibad` in this process on the stand-in base with the
//! `fake` agent, as tests/read_scope_1995.rs does.

mod common;

use common::makibad;
use makiba::agents::read_scope;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// The test process's folders: `root` holds `home` and makiba's folders.
struct World {
    root: PathBuf,
    home: PathBuf,
}

/// Make the home and makiba's folders once and point the environment at them, before any test
/// reads it (every test calls this first). The home holds the node and rust tool folders, git's
/// configuration, `~/.ssh`, a `~/.npmrc`, and `~/.cache/deno` as a link to `~/.ssh`.
fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in [
            "state",
            "tmp",
            "share",
            "knowledge",
            "workers",
            "docs",
            "repos",
            "origins",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in [
            ".nvm",
            ".npm",
            ".cargo/bin",
            ".rustup",
            ".ssh",
            ".cache",
            ".local/bin",
            ".claude/shell-snapshots",
        ] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        for f in [
            ".gitconfig",
            ".npmrc",
            ".ssh/id_ed25519",
            ".nvm/nvm.sh",
            ".rustup/settings.toml",
        ] {
            std::fs::write(home.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(home.join(".ssh"), home.join(".cache/deno")).unwrap();
        // SAFETY: set once, before any test of this process reads the environment: each test
        // waits on this initialiser first.
        unsafe {
            std::env::set_var("HOME", &home);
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
        World { root, home }
    })
}

/// The `~/`-spellings of the tool group `group`.
fn group(name: &str) -> Vec<String> {
    read_scope::paths_of(name)
        .unwrap_or_else(|| panic!("no group {name}"))
        .iter()
        .map(|e| read_scope::spelled(e))
        .collect()
}

// ---- the door in this process, with a stand-in gh (as tests/setup_repo.rs) --------------------

struct DoorOrg {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl DoorOrg {
    fn new() -> DoorOrg {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("reads-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let org = DoorOrg {
            _tmp: tmp,
            dir,
            door,
            person,
            gh,
            answers,
            _ghdir: ghdir,
        };
        org.answer(
            "repos/acme/shop",
            r#"{"full_name": "acme/shop", "default_branch": "main"}"#,
        );
        org.answer(
            "repos/acme/shop/git/trees/main?recursive=1",
            &json!({"truncated": false, "tree": [
                {"path": "package.json", "type": "blob"},
                {"path": "pnpm-lock.yaml", "type": "blob"},
                {"path": "pyproject.toml", "type": "blob"},
                {"path": "Cargo.toml", "type": "blob"},
                {"path": "web", "type": "tree"},
                {"path": "web/go.sum", "type": "blob"},
                {"path": "node_modules/x/go.mod", "type": "blob"},
                {"path": "README.md", "type": "blob"}
            ]})
            .to_string(),
        );
        org
    }

    fn answer(&self, path: &str, body: &str) {
        let name: String = path
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.dir.join("state.db")).unwrap()
    }

    fn call(&self, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    }

    fn get(&self, key: &str, project: Option<&str>) -> Value {
        let mut args = json!({"action": "get", "key": key});
        if let Some(p) = project {
            args["project"] = p.into();
        }
        self.call("config", args).unwrap()["value"].clone()
    }

    /// `makiba setup acme/shop` answered `y`: its result and what it printed.
    fn setup_yes(&self) -> (Result<(), (ErrorKind, String)>, String) {
        let mut door = |verb: &str, args: Value| self.call(verb, args);
        let mut out = Vec::new();
        let mut input = std::io::Cursor::new(b"y\n".to_vec());
        let r = setup::run(
            "acme/shop",
            None,
            &self.gh.display().to_string(),
            &mut door,
            &mut input,
            &mut out,
        );
        (r, String::from_utf8(out).unwrap())
    }
}

/// The parts of a comma list.
fn parts(v: &Value) -> Vec<String> {
    v.as_str()
        .unwrap_or_default()
        .split(',')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

#[test]
fn setup_drafts_the_tool_folders_of_the_repository_files() {
    world();
    let org = DoorOrg::new();
    let (r, out) = org.setup_yes();
    assert!(r.is_ok(), "{r:?}\n{out}");
    assert!(out.contains("read_paths of shop: "), "{out}");
    assert!(out.contains("   - node: package.json\n"), "{out}");
    assert!(out.contains("   - rust: Cargo.toml\n"), "{out}");

    let kept = parts(&org.get("read_paths", Some("shop")));
    for g in ["node", "pnpm", "python", "rust"] {
        for s in group(g) {
            assert!(kept.contains(&s), "{s} ({g}) not kept: {kept:?}");
        }
    }
    for g in ["yarn", "bun", "go", "deno"] {
        for s in group(g) {
            assert!(!kept.contains(&s), "{s} ({g}) kept: {kept:?}");
        }
    }

    // The first fetch failed (no clone is served): a second setup of the same slug reads the
    // kept list by slug, proposes none of it again, and is not refused as changed.
    let n = org
        .writer()
        .conn()
        .execute(
            "UPDATE commands SET status = 'failed' WHERE verb = 'project' AND status = 'accepted'",
            [],
        )
        .unwrap();
    assert_eq!(n, 1, "the first setup recorded no project command");
    let (again, out2) = org.setup_yes();
    assert!(again.is_ok(), "{again:?}\n{out2}");
    assert!(!out2.contains("read_paths of"), "{out2}");
    assert_eq!(parts(&org.get("read_paths", Some("shop"))), kept, "{out2}");

    // No verb sets it.
    let set = org.call(
        "config",
        json!({"action": "set", "key": "read_paths", "project": "shop", "value": "~/.ssh"}),
    );
    assert!(set.is_err(), "config set read_paths was taken: {set:?}");
    assert_eq!(parts(&org.get("read_paths", Some("shop"))), kept);
}

#[test]
fn the_screen_shows_the_draft_before_approval() {
    world();
    let card = |reads: Option<Value>| {
        let mut s = json!({"repo": "acme/shop", "slug": "shop", "slug_why": null, "read": 7,
            "register": true, "ci_reported": false, "add_owner": false, "owners_read": "acme",
            "hosts_read": "", "hosts": [], "notes": [], "blocked": null});
        if let Some(r) = reads {
            s["reads"] = r;
            s["reads_read"] = json!("");
        }
        let status = json!({
            "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:00:00.000Z",
                        "subscribed": true, "running": true},
            "organization": "makiba", "projects": [], "runs": [], "terminals": [],
            "anomalies": [], "pull_requests": [], "ranges": [], "pending": [],
            "next_work": null, "setups": [s],
        });
        let notes = |lang: &str| -> Vec<String> {
            let m = screen::model(&status, 1_795_514_400_000, &Words::new(lang));
            m["setups"][0]["notes"]
                .as_array()
                .unwrap_or_else(|| panic!("no card notes: {m}"))
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        };
        (notes("en"), notes("ja"))
    };
    let (en, ja) = card(Some(
        json!([{"group": "node", "sources": ["package.json"]}]),
    ));
    for (lang, notes) in [("en", &en), ("ja", &ja)] {
        assert!(
            notes
                .iter()
                .any(|n| n.contains("~/.nvm") && n.contains("package.json")),
            "{lang}: no note of the draft: {notes:?}"
        );
    }
    let draft = |notes: &[String]| notes.iter().find(|n| n.contains("~/.nvm")).cloned();
    assert_ne!(draft(&en), draft(&ja), "the ja note reads as the en one");

    let (en, ja) = card(None);
    for notes in [&en, &ja] {
        assert!(!notes.iter().any(|n| n.contains("~/.nvm")), "{notes:?}");
    }
}

#[test]
fn no_route_of_the_draft_crosses_a_line_at_the_proposal_or_the_apply() {
    let home = &world().home;
    let mut table: Vec<&str> = read_scope::ALWAYS.to_vec();
    for (_, entries) in read_scope::GROUPS {
        table.extend_from_slice(entries);
    }
    let mut sorted = table.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        table.len(),
        "an entry in two places: {table:?}"
    );
    let mut tools = read_scope::TOOLS.to_vec();
    tools.sort();
    assert_eq!(sorted, tools, "ALWAYS and GROUPS are not TOOLS");

    // Every entry of the table but the one this home made a link into ~/.ssh passes.
    for e in &table {
        let s = read_scope::spelled(e);
        let crossed = read_scope::crossing(&s, home);
        assert_eq!(crossed.is_some(), *e == ".cache/deno", "{s}: {crossed:?}");
    }
    let mounted = format!("{}/c/x", read_scope::MOUNT_ROOT);
    for s in [
        read_scope::MOUNT_ROOT,
        mounted.as_str(),
        "~/.ssh",
        "~/.ssh/id_ed25519",
        "~/.aws",
        "~/.docker/config.json",
        "~",
        "/",
        "~/.npmrc",
        "~/.cargo/credentials.toml",
        "~/.config/x/.netrc",
        "~/.yarnrc.yml",
        "~/.pypirc",
        "~/.bunfig.toml",
        "~/.cache/deno",
        "~/.cache/deno/id_ed25519",
    ] {
        assert!(
            read_scope::crossing(s, home).is_some(),
            "{s} crosses no line"
        );
    }

    let org = DoorOrg::new();
    let proposal = |reads: Value| {
        json!({"action": "propose", "repo": "acme/shop", "slug": "shop", "slug_why": "given",
            "register": false, "ci_reported": false, "add_owner": true, "owners_read": "",
            "hosts_read": "", "hosts": [{"host": "registry.example.com", "sources": []}],
            "notes": [], "reads_read": "", "reads": reads})
    };
    let events = |org: &DoorOrg| -> i64 {
        org.writer()
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind IN ('config_set', 'setup_applied')",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    // A group no table names is refused at the proposal.
    let unknown = org.call(
        "setup",
        proposal(json!([{"group": "ssh", "sources": ["x"]}])),
    );
    assert!(unknown.is_err(), "an unknown group was kept: {unknown:?}");

    // A valid group whose folder this home made a link into ~/.ssh is refused at the apply, and
    // nothing of the read is set: not the owner, not the host, not the list.
    let before = events(&org);
    let kept = org
        .call(
            "setup",
            proposal(json!([{"group": "deno", "sources": ["deno.json"]}])),
        )
        .unwrap_or_else(|e| panic!("the proposal was refused: {e:?}"));
    let read = kept["read"].clone();
    let applied = org.call(
        "setup",
        json!({"action": "apply", "repo": "acme/shop", "slug": "shop", "read": read}),
    );
    assert!(
        applied.is_err(),
        "a group into ~/.ssh was applied: {applied:?}"
    );
    assert_eq!(events(&org), before, "the refused apply set something");
    assert!(org.get("read_paths", Some("shop")).is_null());
    assert!(org.get("network_hosts", Some("shop")).is_null());
    assert!(org.get("allowed_repo_owners", None).is_null());
}

// ---- makibad in this process (as tests/read_scope_1995.rs) -------------------------------------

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

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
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

/// The `allowRead` entries of the settings makibad wrote for `task`.
fn allow_read(state: &Path, task: &str) -> Vec<PathBuf> {
    let file = state.join("settings").join(format!("{task}.json"));
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let v: Value = serde_json::from_str(&text).unwrap();
    v["sandbox"]["filesystem"]["allowRead"]
        .as_array()
        .unwrap_or_else(|| panic!("{task}: no allowRead: {v}"))
        .iter()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .collect()
}

/// Code runs `tp`, `tq`, `tr`, `ts` of projects p, q, r, s:
/// - p: its kept list is the node group (as the apply writes it); its files show no group;
/// - q: nothing kept; its repository has a `Cargo.toml`;
/// - r: nothing kept, no manifest;
/// - s: a forged kept list `~/.ssh,~/.npmrc,/mnt/c,~/.nvm`; no manifest.
#[test]
fn a_launch_reads_its_projects_tools_and_not_another_projects() {
    let World { root, home } = world();
    let state = root.join("state");
    let repos = root.join("repos");
    let origins = root.join("origins");
    for (name, manifest) in [
        ("p", None),
        ("q", Some("Cargo.toml")),
        ("r", None),
        ("s", None),
    ] {
        let repo = repos.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "x").unwrap();
        if let Some(m) = manifest {
            std::fs::write(repo.join(m), "[package]\nname = \"q\"\n").unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = origins.join(format!("{name}.git"));
        git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
    }
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    {
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        for (task, project) in [("tp", "p"), ("tq", "q"), ("tr", "r"), ("ts", "s")] {
            w.ensure_project(project, None, None).unwrap();
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: project,
                status: Some("queued"),
                ..Default::default()
            })
            .unwrap();
            let workplace = root.join("workers").join(project).join(task);
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'code', 'fake',
                             'the brief', ?3)",
                    rusqlite::params![task, format!("spawn-{task}"), workplace.to_string_lossy()],
                )
                .unwrap();
        }
        for (project, value) in [
            ("p", group("node").join(",")),
            (
                "s",
                format!("~/.ssh,~/.npmrc,{}/c,~/.nvm", read_scope::MOUNT_ROOT),
            ),
        ] {
            w.append_event(&NewEvent {
                kind: "config_set",
                actor: Some("person"),
                payload: Some(&json!({"project": project, "key": "read_paths", "value": value})),
                ..Default::default()
            })
            .unwrap();
        }
    }

    let base = Shared::default();
    {
        let (dir, base) = (state.clone(), base.clone());
        let stop = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop));
    }
    let names = ["w-tp", "w-tq", "w-tr", "w-ts"];
    wait(|| {
        let launched = base.0.launched.lock().unwrap();
        names
            .iter()
            .all(|n| launched.iter().any(|s| s.name == *n))
            .then_some(())
    })
    .unwrap_or_else(|| {
        let launched = base.0.launched.lock().unwrap();
        panic!(
            "not every launch was started within {WAIT:?}; launched: {:?}",
            launched.iter().map(|s| &s.name).collect::<Vec<_>>()
        )
    });

    let node = [home.join(".nvm/nvm.sh"), home.join(".npm")];
    let rust = [home.join(".cargo/bin"), home.join(".rustup/settings.toml")];
    let always = home.join(".gitconfig");
    let holds = |allow: &[PathBuf], p: &Path| allow.iter().any(|a| p.starts_with(a));

    let p = allow_read(&state, "tp");
    let q = allow_read(&state, "tq");
    let r = allow_read(&state, "tr");
    let s = allow_read(&state, "ts");
    for (task, allow) in [("tp", &p), ("tq", &q), ("tr", &r), ("ts", &s)] {
        assert!(holds(allow, &always), "{task}: no ~/.gitconfig: {allow:?}");
    }
    for n in &node {
        assert!(holds(&p, n), "tp lacks {}: {p:?}", n.display());
        assert!(!holds(&q, n), "tq holds {}: {q:?}", n.display());
        assert!(!holds(&r, n), "tr holds {}: {r:?}", n.display());
    }
    for n in &rust {
        assert!(holds(&q, n), "tq lacks {}: {q:?}", n.display());
        assert!(!holds(&p, n), "tp holds {}: {p:?}", n.display());
        assert!(!holds(&r, n), "tr holds {}: {r:?}", n.display());
    }
    // The forged list: only ~/.nvm of it.
    assert!(
        holds(&s, &home.join(".nvm/nvm.sh")),
        "ts lacks ~/.nvm/nvm.sh: {s:?}"
    );
    for not in [
        home.join(".ssh"),
        home.join(".npmrc"),
        Path::new(read_scope::MOUNT_ROOT).join("c"),
    ] {
        assert!(!holds(&s, &not), "ts holds {}: {s:?}", not.display());
    }

    // `status` shows each project's kept list.
    let status = makiba::status_local::read(&state.join("state.db"))
        .unwrap_or_else(|e| panic!("status: {e}"));
    let kept = |slug: &str| {
        status["projects"]
            .as_array()
            .unwrap_or_else(|| panic!("no projects: {status}"))
            .iter()
            .find(|x| x["slug"] == json!(slug))
            .unwrap_or_else(|| panic!("no project {slug}: {status}"))["read_paths"]
            .clone()
    };
    assert_eq!(kept("p"), json!(group("node").join(",")), "{status}");
    assert_eq!(kept("q"), json!(""), "{status}");
}
