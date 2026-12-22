//! Issue 1995, slice 1: a worker or the curator reads only what its task needs. The settings
//! `makibad` writes for its launch deny the home folder and `/mnt` as a whole (`denyRead`, every
//! entry it held before kept) and reopen (`allowRead`) only the task's own places and the build
//! tools found under home, credential files left out; no `allowRead` entry is, holds or lies inside
//! another `denyRead` entry. The hook `worker-boundary` holds the Read, Grep and Glob tools, which
//! run outside the sandbox, to the same lists. The secretary does not get a worker's scope (its
//! own is Issue 2032's).
//!
//! What CI cannot show, Claude Code's own sandbox applying the lists to Bash, is probe P-1995
//! (`read_scope::FLOOR`).
//!
//! One organization per test process: `makibad` runs in this process (`MAKIBA_DOOR=none`) on the
//! stand-in base with the `fake` agent, with `HOME` set to a folder of the test's own. It prepares
//! a code run `t1` of a project `p` (its hooks the clone's `.git/hooks`), a code run `t3` of a
//! project `q` (cloned with a separate git folder, its `core.hooksPath` relative), the curator and
//! the secretary.

mod common;

use common::makibad;
use makiba::agents::read_scope::{self, Scope};
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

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

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "x").unwrap();
}

/// A `denyRead` spelling as a path, `~` in `home`.
fn spelled(entry: &str, home: &Path) -> PathBuf {
    match entry.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if entry == "~" => home.to_path_buf(),
        None => PathBuf::from(entry),
    }
}

/// The test's organization.
struct Org {
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    /// The settings file names of the secretary's and the curator's launches.
    secretary: String,
    curator: String,
}

impl Org {
    fn settings(&self, name: &str) -> Value {
        let file = self.state.join("settings").join(name);
        let text =
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        serde_json::from_str(&text).unwrap()
    }

    /// The exit code and standard error of `makiba hook worker-boundary` on a `tool` call with
    /// `input`, in the worktree `project` with the read scope `scope` (none: unset), run from the
    /// organization's root folder (not the worktree).
    fn hook(&self, project: &Path, scope: Option<&str>, tool: &str, input: Value) -> (i32, String) {
        let payload = json!({"tool_name": tool, "tool_input": input});
        self.hook_with(project, scope, payload, Some(self.home.as_os_str()))
    }

    /// As `hook`, with the whole `payload` given and `HOME` set to `home` (none: unset).
    fn hook_with(
        &self,
        project: &Path,
        scope: Option<&str>,
        payload: Value,
        home: Option<&OsStr>,
    ) -> (i32, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "worker-boundary"]);
        match home {
            Some(h) => c.env("HOME", h),
            None => c.env_remove("HOME"),
        };
        c.env("MAKIBA_WORKERS_DIR", self.root.join("workers"))
            .env("MAKIBA_DOCS_DIR", self.root.join("docs"))
            .env("CLAUDE_PROJECT_DIR", project)
            .env_remove(read_scope::VAR)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(s) = scope {
            c.env(read_scope::VAR, s);
        }
        let mut child = c.spawn().expect("spawn makiba");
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

/// Make the organization, start `makibad` and wait until every launch is launched (its settings
/// are written before).
fn launched() -> (Org, makibad::Knowledge) {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let home = root.join("home");
    let state = root.join("state");
    for f in [
        "state",
        "tmp",
        "share",
        "knowledge",
        "secretary",
        "curator",
        "workers",
        "docs",
        "home",
    ] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    // The home folder: build tools, credential files beside them, a folder of the person's own,
    // and a tool link whose target lies in a folder of its own. No `.volta`.
    for d in [".cargo/bin", ".rustup", ".claude/shell-snapshots"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    for f in [
        ".cargo/registry/x",
        ".rustup/settings.toml",
        ".cargo/credentials.toml",
        ".npmrc",
        ".gitconfig",
        "elsewhere/secret",
        "tools/real-tool",
        "q-hooks/pre-commit",
    ] {
        touch(&home.join(f));
    }
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    std::os::unix::fs::symlink(home.join("tools/real-tool"), home.join(".local/bin/tool")).unwrap();

    // Project p: an ordinary clone. Project q: its git folder elsewhere, its hooks relative.
    let origins = root.join("origins");
    std::fs::create_dir_all(&origins).unwrap();
    let p = root.join("repos/p");
    let q = root.join("repos/q");
    std::fs::create_dir_all(&p).unwrap();
    git(&p, &["init", "-q", "-b", "main"]);
    // Issue 1996: p's files show the rust tool group, whose folders its worker reads.
    std::fs::write(p.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    git(&p, &["add", "Cargo.toml"]);
    std::fs::create_dir_all(&q).unwrap();
    git(
        &q,
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            &root.join("q-git").to_string_lossy(),
        ],
    );
    git(&q, &["config", "core.hooksPath", "../../home/q-hooks"]);
    for (name, repo) in [("p", &p), ("q", &q)] {
        git(repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let origin = origins.join(format!("{name}.git"));
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(repo, &["push", "-q", "origin", "main"]);
        git(repo, &["fetch", "-q", "origin"]);
    }

    let held_knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: this file starts one organization, before any thread of it runs.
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

    let (secretary_spawn, curator_spawn) = {
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        for (task, project) in [("t1", "p"), ("t3", "q")] {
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
        let s = add_launch(
            &w,
            Role::Secretary,
            &root.join("secretary"),
            "the brief",
            None,
            "fake",
        )
        .unwrap();
        let c = add_launch(
            &w,
            Role::Curator,
            &root.join("curator"),
            "the brief",
            None,
            "fake",
        )
        .unwrap();
        (s, c)
    };

    let base = Shared::default();
    {
        let (dir, base) = (state.clone(), base.clone());
        let stop = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop));
    }
    let names = ["w-t1", "w-t3", "secretary", "curator"];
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
    let org = Org {
        root,
        home,
        state,
        secretary: format!("secretary-{secretary_spawn}.json"),
        curator: format!("curator-{curator_spawn}.json"),
    };
    (org, held_knowledge)
}

/// The asserts every worker or curator launch's settings meet; returns its `allowRead`.
fn assert_narrowed(org: &Org, name: &str, v: &Value, role_file: &str) -> Vec<PathBuf> {
    let fs = &v["sandbox"]["filesystem"];
    let deny = strings(&fs["denyRead"]);
    let home = org.home.to_string_lossy().into_owned();
    // (1) The home folder and `/mnt` (on macOS `/Volumes`, Issue 2617) are denied, and every entry
    //     the role denied still is.
    let mount = read_scope::MOUNT_ROOT;
    for broad in [home.as_str(), mount] {
        assert!(
            deny.iter().any(|d| d == broad),
            "{name}: denyRead does not name {broad}: {v}"
        );
    }
    let role: Value = serde_json::from_str(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(role_file)).unwrap(),
    )
    .unwrap();
    for entry in strings(&role["sandbox"]["filesystem"]["denyRead"]) {
        assert!(deny.contains(&entry), "{name}: denyRead lost {entry}: {v}");
    }
    // (2) No `allowRead` entry is, holds or lies inside a denied place other than the two broad
    //     ones, holds either broad one, or lies under `/mnt`.
    let allow: Vec<PathBuf> = strings(&fs["allowRead"])
        .iter()
        .map(PathBuf::from)
        .collect();
    assert!(!allow.is_empty(), "{name}: no allowRead: {v}");
    for a in &allow {
        assert!(
            a.is_absolute(),
            "{name}: allowRead {} is not absolute",
            a.display()
        );
        assert!(
            !org.home.starts_with(a) && !Path::new(mount).starts_with(a),
            "{name}: allowRead {} reopens a broad deny: {v}",
            a.display()
        );
        assert!(
            !a.starts_with(mount),
            "{name}: allowRead {} under {mount}",
            a.display()
        );
        for d in &deny {
            if *d == home || d == mount {
                continue;
            }
            let d = spelled(d, &org.home);
            assert!(
                !a.starts_with(&d) && !d.starts_with(a),
                "{name}: allowRead {} meets denyRead {}: {v}",
                a.display(),
                d.display()
            );
        }
    }
    // (3) The hook is told where the lists are.
    let file = org.state.join("settings").join(name);
    assert_eq!(
        v["env"][read_scope::VAR].as_str().map(PathBuf::from),
        Some(file),
        "{name}: env.{} does not name its settings file: {v}",
        read_scope::VAR
    );
    allow
}

fn holds(allow: &[PathBuf], path: &Path) -> bool {
    allow.iter().any(|a| a == path)
}

#[test]
fn a_worker_reads_only_its_own_places_and_the_build_tools() {
    let (org, _knowledge) = launched();
    let home = &org.home;
    let exe = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();

    // The code run of p.
    let t1 = org.settings("t1.json");
    let allow = assert_narrowed(&org, "t1.json", &t1, "roles/worker/settings.json");
    let workplace = org.root.join("workers/p/t1");
    let tmp_dirs: Vec<PathBuf> = std::fs::read_dir(org.state.join("tmp"))
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    let want = [
        workplace.clone(),
        org.state.join("git/t1"),
        org.root.join("repos/p/.git/objects"),
        org.state.join("git-hooks"),
        org.root.join("repos/p/.git/hooks"),
        org.root.join("share"),
        org.root.join("knowledge"),
        exe.clone(),
        home.join(".cargo/bin"),
        home.join(".cargo/registry"),
        home.join(".rustup/settings.toml"),
        home.join(".gitconfig"),
        home.join(".local/bin"),
        home.join(".claude/shell-snapshots"),
    ];
    for w in &want {
        assert!(
            holds(&allow, w),
            "t1: allowRead lacks {}: {t1}",
            w.display()
        );
    }
    assert!(
        tmp_dirs.iter().any(|t| holds(&allow, t)),
        "t1: allowRead lacks its temporary folder (one of {tmp_dirs:?}): {t1}"
    );
    for not in [
        home.join(".cargo"),
        home.join(".cargo/credentials.toml"),
        home.join(".npmrc"),
        home.join(".volta"),
        home.join("elsewhere"),
        home.join("q-hooks"),
        // A tool link's target outside the TOOLS entries reopens nothing (Issue 2025).
        home.join("tools"),
    ] {
        assert!(
            !holds(&allow, &not),
            "t1: allowRead holds {}: {t1}",
            not.display()
        );
    }
    // Nothing else under home than the places asked for.
    for a in allow.iter().filter(|a| a.starts_with(home)) {
        assert!(
            want.contains(a),
            "t1: allowRead holds {} under home: {t1}",
            a.display()
        );
    }

    // The code run of q: its objects in the separate git folder, its hooks folder as its run
    // names it (relative, read in the workplace).
    let t3 = org.settings("t3.json");
    let allow3 = assert_narrowed(&org, "t3.json", &t3, "roles/worker/settings.json");
    let workplace3 = org.root.join("workers/q/t3");
    for w in [
        workplace3.clone(),
        org.root.join("q-git/objects"),
        org.root.join("workers/home/q-hooks"),
    ] {
        assert!(
            holds(&allow3, &w),
            "t3: allowRead lacks {}: {t3}",
            w.display()
        );
    }

    // The curator: the same denies, its workplace readable.
    let curator = org.settings(&org.curator);
    let allow_c = assert_narrowed(&org, &org.curator, &curator, "roles/curator/settings.json");
    assert!(
        holds(&allow_c, &org.root.join("curator")),
        "the curator's workplace is not readable: {curator}"
    );

    // The secretary does not get a worker's scope: no run's git folder, no scanner's hooks
    // (its own scope is Issue 2032's, tests/secretary_bash_reads_2032.rs).
    let secretary = org.settings(&org.secretary);
    let secretary_allow: Vec<PathBuf> = strings(&secretary["sandbox"]["filesystem"]["allowRead"])
        .iter()
        .map(PathBuf::from)
        .collect();
    for not in [
        org.state.join("git/t1"),
        org.state.join("git/t3"),
        org.state.join("git-hooks"),
    ] {
        assert!(
            !holds(&secretary_allow, &not),
            "the secretary's allowRead holds {}: {secretary}",
            not.display()
        );
    }

    // The hook, on the file tools that read, with t1's lists.
    let scope = t1["env"][read_scope::VAR].as_str().unwrap().to_string();
    std::fs::create_dir_all(workplace.join("src")).unwrap();
    std::os::unix::fs::symlink(home.join("elsewhere/secret"), workplace.join("link")).unwrap();
    let h = |tool: &str, input: Value| org.hook(&workplace, Some(&scope), tool, input);
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mount = |rel: &str| format!("{}/{rel}", read_scope::MOUNT_ROOT);
    let refused: Vec<(&str, Value)> = vec![
        (
            "Read",
            json!({"file_path": mount("c/Users/u/.ssh/id_ed25519")}),
        ),
        (
            "Read",
            json!({"file_path": path(&home.join("elsewhere/secret"))}),
        ),
        (
            "Read",
            json!({"file_path": path(&home.join(".cargo/credentials.toml"))}),
        ),
        ("Read", json!({"file_path": path(&home.join(".npmrc"))})),
        ("Read", json!({"file_path": path(&workplace.join("link"))})),
        (
            "Read",
            json!({"file_path": path(&workplace.join("../../../home/elsewhere/secret"))}),
        ),
        ("Read", json!({"file_path": "~/.config/herdr-core/x"})),
        (
            "Read",
            json!({"file_path": path(&home.join(".config/herdr-core/x"))}),
        ),
        (
            "Read",
            json!({"file_path": "../../../home/elsewhere/secret"}),
        ),
        ("Grep", json!({"pattern": "x", "path": mount("c")})),
        ("Grep", json!({"pattern": "x", "path": "/"})),
        // The folder that holds the home (the account's own: read_scope_home_folder_2556).
        (
            "Grep",
            json!({"pattern": "x", "path": path(home.parent().unwrap())}),
        ),
        ("Grep", json!({"pattern": "x", "path": path(home)})),
        (
            "Grep",
            json!({"pattern": "x", "path": path(&workplace), "glob": "../../*"}),
        ),
        ("Glob", json!({"pattern": mount("c/**")})),
        ("Glob", json!({"pattern": "**/*", "path": "/"})),
        (
            "Glob",
            json!({"pattern": "*/../../elsewhere/*", "path": path(&workplace)}),
        ),
        ("Glob", json!({"pattern": "~/elsewhere/*"})),
    ];
    for (tool, input) in &refused {
        let (code, err) = h(tool, input.clone());
        assert_eq!(code, 2, "{tool} {input} was not refused: {err}");
    }
    let allowed: Vec<(&str, Value)> = vec![
        ("Read", json!({"file_path": path(&workplace.join("src/x"))})),
        ("Read", json!({"file_path": "src/x"})),
        (
            "Read",
            json!({"file_path": path(&home.join(".cargo/registry/x"))}),
        ),
        ("Grep", json!({"pattern": "x", "path": path(&workplace)})),
        ("Grep", json!({"pattern": "x"})),
        ("Grep", json!({"pattern": "x", "path": "/usr"})),
        ("Glob", json!({"pattern": "src/**/*.rs"})),
        (
            "Edit",
            json!({"file_path": path(&workplace.join("src/x")), "old_string": "a", "new_string": "b"}),
        ),
        (
            "Write",
            json!({"file_path": path(&workplace.join("src/y")), "content": "y"}),
        ),
    ];
    for (tool, input) in &allowed {
        let (code, err) = h(tool, input.clone());
        assert_eq!(code, 0, "{tool} {input} was refused: {err}");
    }
    // Edit and Write are held as before: outside the worktree refused.
    let (code, _) = h(
        "Write",
        json!({"file_path": path(&home.join("x")), "content": "y"}),
    );
    assert_eq!(code, 2, "a Write outside the worktree passed");
    // Without the lists, a read is refused.
    let (code, err) = org.hook(
        &workplace,
        None,
        "Read",
        json!({"file_path": path(&workplace.join("src/x"))}),
    );
    assert_eq!(code, 2, "a Read without {} passed: {err}", read_scope::VAR);

    // A relative input and a search without a folder are read in the payload's `cwd`, which
    // follows the session's changes of folder: a cwd moved to home reaches nothing outside the
    // lists, and a cwd moved inside the worktree still reads there.
    let with = |cwd: Value, tool: &str, input: Value| {
        org.hook_with(
            &workplace,
            Some(&scope),
            json!({"tool_name": tool, "tool_input": input, "cwd": cwd}),
            Some(home.as_os_str()),
        )
    };
    let at_home = json!(path(home));
    for (tool, input) in [
        ("Read", json!({"file_path": "elsewhere/secret"})),
        ("Read", json!({"file_path": "./elsewhere/secret"})),
        ("Grep", json!({"pattern": "x"})),
        ("Grep", json!({"pattern": "x", "path": "elsewhere"})),
        ("Glob", json!({"pattern": "**/*"})),
        ("Glob", json!({"pattern": "*", "path": "elsewhere"})),
    ] {
        let (code, err) = with(at_home.clone(), tool, input.clone());
        assert_eq!(
            code, 2,
            "{tool} {input} in cwd {at_home} was not refused: {err}"
        );
    }
    let in_src = json!(path(&workplace.join("src")));
    for (tool, input) in [
        ("Read", json!({"file_path": "x"})),
        ("Grep", json!({"pattern": "x"})),
        ("Glob", json!({"pattern": "*.rs"})),
    ] {
        let (code, err) = with(in_src.clone(), tool, input.clone());
        assert_eq!(code, 0, "{tool} {input} in cwd {in_src} was refused: {err}");
    }
    // A cwd that is not an absolute path is refused, whatever the input names.
    for cwd in [json!("src"), json!(""), json!(5), json!(["/"]), json!({})] {
        for (tool, input) in [
            ("Read", json!({"file_path": "x"})),
            ("Read", json!({"file_path": path(&workplace.join("src/x"))})),
            ("Grep", json!({"pattern": "x"})),
            ("Glob", json!({"pattern": "*"})),
        ] {
            let (code, err) = with(cwd.clone(), tool, input.clone());
            assert_eq!(
                code, 2,
                "{tool} {input} in cwd {cwd} was not refused: {err}"
            );
        }
    }

    // With `HOME` unset or empty the hook still reads its lists (the account's home in its
    // place): the worktree reads, and `/mnt` and the test's home stay refused.
    for home_var in [None, Some(OsStr::new(""))] {
        let run = |input: Value| {
            org.hook_with(
                &workplace,
                Some(&scope),
                json!({"tool_name": "Read", "tool_input": input}),
                home_var,
            )
        };
        let (code, err) = run(json!({"file_path": path(&workplace.join("src/x"))}));
        assert_eq!(
            code, 0,
            "a Read in the worktree with HOME {home_var:?} was refused: {err}"
        );
        for input in [
            json!({"file_path": mount("c/Users/u/.ssh/id_ed25519")}),
            json!({"file_path": path(&home.join("elsewhere/secret"))}),
        ] {
            let (code, err) = run(input.clone());
            assert_eq!(
                code, 2,
                "Read {input} with HOME {home_var:?} was not refused: {err}"
            );
        }
    }
}

#[test]
fn the_list_keeps_own_places_under_the_mount_root_and_never_reopens_a_deny() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let mount = root.join("mnt");
    let deny = vec![
        "~/.config/herdr-core".to_string(),
        root.join("state/state.db").to_string_lossy().into_owned(),
        home.to_string_lossy().into_owned(),
        mount.to_string_lossy().into_owned(),
    ];
    let own = vec![
        mount.join("d/workers/t1"),
        root.join("state"),
        root.join("elsewhere"),
        root.clone(),
    ];
    let tools = vec![
        home.join(".cargo/bin"),
        mount.join("c/tools"),
        home.join(".config/herdr-core/bin"),
        home.join(".config"),
    ];
    let Scope { kept, left } = read_scope::allowed(&own, &tools, &deny, &home, &mount);
    assert_eq!(
        kept,
        vec![
            mount.join("d/workers/t1"),
            root.join("elsewhere"),
            home.join(".cargo/bin")
        ]
    );
    let left: Vec<PathBuf> = left.into_iter().map(|(e, _)| e).collect();
    assert_eq!(
        left,
        vec![
            root.join("state"),
            root.clone(),
            mount.join("c/tools"),
            home.join(".config/herdr-core/bin"),
            home.join(".config"),
        ]
    );
}

#[test]
fn the_floor_is_the_measured_version() {
    let (a, b, c) = read_scope::FLOOR;
    assert_eq!((a, b, c), (2, 1, 346));
    assert!(read_scope::floor_refusal(&format!("{a}.{b}.{c}")).is_none());
    assert!(read_scope::floor_refusal("2.1.346 (Claude Code)").is_none());
    assert!(read_scope::floor_refusal("2.2.0 (Claude Code)").is_none());
    assert!(read_scope::floor_refusal("2.1.336 (Claude Code)").is_some());
    assert!(read_scope::floor_refusal("not a version").is_some());
    assert!(read_scope::floor_refusal("").is_some());
}
