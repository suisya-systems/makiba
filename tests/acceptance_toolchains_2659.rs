//! Issue 2659: in macOS's boundary the local judgement of declared tests is given Apple's python3
//! and a node reached through a link, no wider than each needs, and says where it looked for one it
//! could not use.
//!
//! - The profile lets a run look at `/Library` and `/Library/Developer`, the folders above Apple's
//!   command line tools, without which their python3 does not start; it lists neither.
//! - `node` that is a lone link on `PATH` to the official archive unpacked elsewhere: the link and
//!   the archive's folder are readable, less what is credential-named in it. Nothing beside either
//!   is.
//! - A version manager's shim, a link to a node in a prefix it shares with other programs, and a
//!   link that leads through a denied place or a credential-named folder are not followed.
//! - Where the checker could not ask pytest, or found no node, the secretary is told where each was
//!   looked for, in makibad's own words: nothing the run printed is kept.
//!
//! The world is that of tests/acceptance_seatbelt_2533.rs, whose `mod real` judges a Python and a
//! Node fix in the real boundary on a Mac. Here the boundary is a stand-in named `sandbox-exec`: it
//! keeps the profile and answers in the checker's place, so that neither pytest nor node is needed.
//! It shows what makibad asks for, not what macOS does with it. A case waits on a record.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

/// What a run prints and nothing may keep.
const MARK: &str = "printed-inside-2659";

/// The stand-in `sandbox-exec`: it keeps the profile, and says what the file `answer` beside it
/// holds, as a checker that could not judge.
const BOUNDARY: &str = r#"#!/bin/sh
[ "$1" = -p ] || { echo "sandbox-exec: usage" >&2; exit 64; }
printf '%s' "$2" > "$0.profile"
cat "$0.answer"
echo "ACCEPTANCE: unjudged"
exit 3
"#;

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn link(to: &Path, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(to, at).unwrap();
}

/// Node's official archive as it is unpacked: its program (another program's bytes), its headers,
/// npm with the `.npmrc` it carries and, where `whole`, the licence at its top.
fn archive(at: &Path, whole: bool) {
    std::fs::create_dir_all(at.join("bin")).unwrap();
    let program = ["/usr/bin/true", "/bin/true"].map(Path::new);
    let program = program.into_iter().find(|p| p.exists()).unwrap();
    common::exe::copy(program, &at.join("bin/node"));
    put(&at.join("include/node/node_version.h"), "");
    put(&at.join("lib/node_modules/npm/.npmrc"), "decoy\n");
    put(&at.join("lib/node_modules/npm/index.js"), "\n");
    if whole {
        put(&at.join("LICENSE"), "\n");
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_in(dir: &Path, msg: &str, file: &str, text: &str) -> String {
    put(&dir.join(file), text);
    git(dir, &["add", "-f", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The folders of one case, the environment of the process set to them. The person's own `PATH` is
/// kept but for each folder that holds a node. One case at a time in a process.
struct World {
    root: PathBuf,
    path: Vec<PathBuf>,
    _one: MutexGuard<'static, ()>,
}

fn world() -> World {
    static ONE: Mutex<()> = Mutex::new(());
    static PATH: OnceLock<std::ffi::OsString> = OnceLock::new();
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    makibad::process_knowledge();
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for d in ["repos", "workers", "docs", "answers", "boundary", "home"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    common::exe::write(&root.join("gh"), "#!/bin/sh\necho '[]'\n");
    common::exe::write(&root.join("boundary/sandbox-exec"), BOUNDARY);
    std::fs::create_dir_all(root.join("home/python/lib")).unwrap();
    // Each program of the machine's that a run asks for, without the folder it lies in: a folder
    // that holds a node holds the others too on some machines.
    let tools = root.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let own = PATH.get_or_init(|| std::env::var_os("PATH").unwrap());
    let own: Vec<PathBuf> = std::env::split_paths(own).collect();
    for tool in ["bash", "git", "python3"] {
        if let Some(at) = own.iter().map(|d| d.join(tool)).find(|p| p.is_file()) {
            link(&at, &tools.join(tool));
        }
    }
    let mut path = vec![tools];
    path.extend(own.into_iter().filter(|d| !d.join("node").exists()));
    // SAFETY: `one` is held, and no makibad of a case outlives its `push`.
    unsafe {
        for (k, v) in [
            ("HOME", "home"),
            ("PYTHONUSERBASE", "home/python"),
            ("CARGO_HOME", "home/cargo"),
            ("RUSTUP_HOME", "home/rustup"),
            ("MAKIBA_GH", "gh"),
            ("MAKIBA_REPOS_DIR", "repos"),
            ("MAKIBA_WORKERS_DIR", "workers"),
            ("MAKIBA_DOCS_DIR", "docs"),
            ("MAKIBA_PERSON_KEY", "config/makiba/person.key"),
            ("MAKIBA_ACCEPTANCE_BOUNDARY", "boundary/sandbox-exec"),
        ] {
            std::env::set_var(k, root.join(v));
        }
        std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
        for v in [
            "MAKIBA_GATE_KEY",
            "MAKIBA_APPROVAL_KEY",
            "MAKIBA_OPERATOR_KEY",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "HOMEBREW_PREFIX",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ] {
            std::env::remove_var(v);
        }
    }
    World {
        root,
        path,
        _one: one,
    }
}

/// What one push of the fix of a declared test left: the boundary's profile, and what the secretary
/// was told of a push that was not judged.
struct Pushed {
    profile: String,
    told: String,
}

impl World {
    /// The push of a run named `name` whose declared test is `test`. `node` is the folder put on
    /// `PATH` for it, and `says` what the checker prints.
    fn push(&self, name: &str, test: &str, node: Option<&Path>, says: &str) -> Pushed {
        let root = &self.root;
        let boundary = root.join("boundary/sandbox-exec");
        put(&boundary.with_extension("answer"), says);
        let path = node.into_iter().chain(self.path.iter().map(|p| &**p));
        // SAFETY: no makibad runs: `push` ends its own before it returns.
        unsafe { std::env::set_var("PATH", std::env::join_paths(path).unwrap()) };

        let origin = root.join(format!("origin-{name}.git"));
        git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        let url = format!("https://github.com/o/{name}");
        let clone = root.join("repos").join(name);
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        commit_in(&clone, "first", ".github/acceptance-check", "acceptance\n");
        git(&clone, &["remote", "add", "origin", &url]);
        let instead = format!("url.{}.insteadOf", origin.display());
        git(&clone, &["config", &instead, &url]);
        git(&clone, &["push", "-q", "origin", "main"]);
        git(&clone, &["fetch", "-q", "origin"]);
        let state = root.join(format!("state-{name}"));
        std::fs::create_dir_all(&state).unwrap();
        let branch = format!("makiba/{name}");
        let worktree = root.join("workers").join(name);
        makiba::daemon::run_repo::create(
            &clone,
            &makiba::daemon::run_repo::dir(&state.join("settings"), name),
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();

        let declares = format!("A flag (#7)\n\nAcceptance-Test: {test}");
        let m = commit_in(&worktree, &declares, test, "\n");
        let at_origin = format!("{m}:refs/heads/{branch}");
        git(
            &worktree,
            &["push", "-q", &origin.to_string_lossy(), &at_origin],
        );
        let fix = commit_in(&worktree, "The fix", "flag.txt", "fixed\n");

        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let issue = format!("{name}#7");
        let run = w
            .upsert_run(&RunUpsert {
                task_id: name,
                project_slug: name,
                status: Some("in_use"),
                branch: Some(&branch),
                issue_refs: Some(&[issue.as_str()]),
                ..Default::default()
            })
            .unwrap();
        let c = w.conn();
        c.execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
        let spawn = format!("{name}-s1");
        c.execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
        // CI failed at the test commit.
        let repo = format!("o/{name}");
        c.execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
             VALUES (?1, 1, ?2, ?3, 'completed', 'failure', '2026-12-01T00:00:00.000Z')",
            rusqlite::params![repo, m, run],
        )
        .unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": repo, "pr": 1, "head_oid": m, "status": "failed",
                        "fail_count": 1, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let agent = worker_agent_id(name);
        let worker = issue_key(&w, Role::Worker, &agent, Some(run), Some(&spawn)).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let handle = |key: &str, verb: &str, args: Value| {
            let r = door.handle(Some(key), verb, args, None, true);
            assert!(r.is_ok(), "{verb}: {r:?}");
        };
        handle(
            &worker,
            "report",
            json!({"state": "done", "task": name, "text": format!("fix committed at {fix}."),
                   "lessons": "Lessons: none matched"}),
        );

        let read = |sql: &str| -> Option<String> {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
            let c = Connection::open_with_flags(state.join("state.db"), flags).ok()?;
            c.query_row(sql, [], |r| r.get(0)).ok()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (state.clone(), stop.clone());
        let daemon =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        wait("makibad's first Resync", || {
            read("SELECT 'yes' FROM events WHERE kind = 'base_resynced' LIMIT 1").is_some()
        });
        handle(&secretary, "push", json!({"task": name}));
        let unjudged = "SELECT body FROM messages WHERE sender = 'makibad'
                          AND recipient = 'secretary'
                          AND instr(body, 'could not judge the declared tests') > 0";
        wait("the notice of a push that was not judged", || {
            read(unjudged).is_some()
        });
        stop.store(true, Ordering::SeqCst);
        daemon.join().unwrap().unwrap();
        keeps_no_mark(&state.join("state.db"));
        Pushed {
            profile: std::fs::read_to_string(boundary.with_extension("profile")).unwrap(),
            told: read(unjudged).unwrap(),
        }
    }
}

/// No table of `state.db` holds what the run printed.
fn keeps_no_mark(db: &Path) {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut q = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap();
    let tables = q.query_map([], |r| r.get(0)).unwrap();
    let tables: Vec<String> = tables.map(Result::unwrap).collect();
    assert!(tables.iter().any(|t| t == "messages"), "{tables:?}");
    for t in tables {
        let mut q = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = q.column_count();
        let mut rows = q.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..n {
                if let Sql::Text(s) = row.get::<_, Sql>(i).unwrap() {
                    assert!(!s.contains(MARK), "{t}: {s}");
                }
            }
        }
    }
}

/// What the profile answers for `verb` on `path`: its last rule for it that matches.
fn allows(profile: &str, verb: &str, path: &Path) -> bool {
    let mut answer = false;
    for line in profile.lines() {
        let allow = line.starts_with("(allow ");
        // Reading a file is also looking at it.
        let of_verb = line.contains(" file-read*")
            || line.contains(&format!(" {verb} "))
            || line.contains("(deny file-read*");
        if !of_verb {
            continue;
        }
        for (kind, whole) in [("(subpath \"", true), ("(literal \"", false)] {
            for rest in line.split(kind).skip(1) {
                let named = Path::new(rest.split('"').next().unwrap());
                if path == named || (whole && path.starts_with(named)) {
                    answer = allow;
                }
            }
        }
    }
    answer
}

fn readable(profile: &str, path: &Path) -> bool {
    allows(profile, "file-read-data", path)
}

fn looked_at(profile: &str, path: &Path) -> bool {
    allows(profile, "file-read-metadata", path)
}

const PY: &str = "tests/test_flag.py";
const JS: &str = "tests/flag.test.js";

/// What the checker says where it finds no node, with more that nothing may keep.
fn no_node() -> String {
    format!("acceptance-check: could not run {JS} at head {MARK}: node is not on PATH\n  {MARK}\n")
}

#[test]
fn apples_python_and_a_linked_node_are_given_and_what_is_missing_is_named() {
    let w = world();
    let home = w.root.join("home");

    // The official archive, with a link to its node in a folder of `PATH`.
    let node = home.join(".local/lib/node-v26");
    archive(&node, true);
    let bin = home.join(".local/bin");
    link(&node.join("bin/node"), &bin.join("node"));
    put(&bin.join("other"), "decoy\n");
    put(&home.join(".local/lib/beside/file"), "decoy\n");
    put(&home.join(".local/share/rows"), "decoy\n");
    let no_pytest = format!("acceptance-check: cannot ask pytest {MARK}\n");
    let got = w.push("linked", PY, Some(&bin), &no_pytest);
    let p = &got.profile;
    // The folders above Apple's tools: looked at, neither read nor listed, and no other of theirs.
    for d in ["/Library", "/Library/Developer"].map(Path::new) {
        assert!(looked_at(p, d), "{} may not be looked at", d.display());
        assert!(!readable(p, d), "{} may be listed", d.display());
    }
    for d in ["/Library/Preferences", "/Library/Developer/Other"].map(Path::new) {
        assert!(!looked_at(p, d), "{} may be looked at", d.display());
    }
    // The link and the archive.
    for f in [
        bin.join("node"),
        node.join("bin/node"),
        node.join("lib/node_modules/npm/index.js"),
    ] {
        assert!(readable(p, &f), "{} is not readable", f.display());
    }
    assert!(looked_at(p, &bin) && looked_at(p, &node.join("bin")));
    // Nothing beside them, and no credential in it.
    for f in [
        bin.clone(),
        bin.join("other"),
        home.join(".local"),
        home.join(".local/lib"),
        home.join(".local/lib/beside/file"),
        home.join(".local/share/rows"),
        node.join("lib/node_modules/npm/.npmrc"),
    ] {
        assert!(!readable(p, &f), "{} is readable", f.display());
    }
    // pytest could not be asked: where python3 and the person's packages were looked for.
    let python = w.root.join("tools/python3");
    if python.exists() {
        let place = format!(
            "cannot ask pytest (python3 was found at {}, with your own packages in ~/python/lib)",
            python.display()
        );
        assert!(got.told.contains(&place), "{}", got.told);
    }
    assert!(!got.told.contains("node was"), "{}", got.told);

    // No node at all; and a package.json that python3 could not read.
    let got = w.push("none", JS, None, &no_node());
    let place = "node is not on PATH (node was looked for on makibad's PATH and not found)";
    assert!(got.told.contains(place), "{}", got.told);
    let left =
        format!("acceptance-check: not a test place this checker knows, left to CI: {MARK}\n");
    let got = w.push("left", JS, None, &left);
    assert!(
        got.told.contains("left to CI (python3 was "),
        "{}",
        got.told
    );
}

/// Issue 2686: of a prefix that node shares with other programs, as `/usr/local` can be, only what
/// is node's own is given, and the rest is not even read. Reading all of it for credential-named
/// files took minutes on a CI runner.
#[test]
fn a_node_in_a_shared_prefix_is_given_by_its_own_parts() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    let home = w.root.join("home");

    let at = home.join("one");
    archive(&at, false);
    for f in [
        "include/node/.netrc",
        ".npmrc",
        "etc/credentials",
        "etc/credentials.d/libx.dylib",
        "lib/credentials.dylib",
        "lib/libuv.1.dylib",
        "lib/libhidden.dylib",
        "lib/libpassed.dylib",
        "bin/other",
        "share/rows",
        "lib/android/file",
    ] {
        put(&at.join(f), "x\n");
    }
    for (to, from) in [
        ("../lib/node_modules/npm/index.js", "bin/npm"),
        ("../etc/credentials", "bin/tool"),
        ("libuv.1.dylib", "lib/libuv.dylib"),
        ("../etc/credentials", "lib/libkey.dylib"),
        ("../etc/credentials.d/libx.dylib", "lib/libdir.dylib"),
        ("../share/rows", "lib/librows.dylib"),
        ("../lib/libpassed.dylib", "etc/credentials-link"),
        ("../etc/credentials-link", "lib/libchain.dylib"),
        (
            "../../libhidden.dylib",
            "lib/node_modules/pkg/credentials.json",
        ),
    ] {
        link(Path::new(to), &at.join(from));
    }
    let got = w.push("one", JS, Some(&at.join("bin")), &no_node());
    for f in [
        "bin/node",
        "bin/npm",
        "lib/node_modules/npm/index.js",
        "include/node/node_version.h",
        "lib/libuv.1.dylib",
        "lib/libuv.dylib",
    ] {
        assert!(readable(&got.profile, &at.join(f)), "{f} is not readable");
    }
    for f in [
        // Credential-named, in each place of the prefix.
        "lib/node_modules/npm/.npmrc",
        "include/node/.netrc",
        ".npmrc",
        "etc/credentials",
        "lib/credentials.dylib",
        // Where a credential-named link in a part that is given leads.
        "lib/libhidden.dylib",
        // Where a link of `bin` or `lib` leads, or what it passes.
        "etc/credentials.d/libx.dylib",
        "etc/credentials-link",
        // What is not node's.
        "bin/other",
        "share/rows",
        "lib/android/file",
    ] {
        assert!(!readable(&got.profile, &at.join(f)), "{f} is readable");
    }
    let given = "node was found at ~/one/bin/node and given to the sandbox";
    assert!(got.told.contains(given), "{}", got.told);

    // A folder of the rest that nobody may open, which only a read of the whole prefix would meet;
    // and headers that are a link to another place.
    let at = home.join("two");
    archive(&at, false);
    let outside = home.join("headers");
    std::fs::rename(at.join("include/node"), &outside).unwrap();
    link(&outside, &at.join("include/node"));
    let closed = at.join("lib/android/closed");
    std::fs::create_dir_all(&closed).unwrap();
    let mode = std::fs::Permissions::from_mode;
    std::fs::set_permissions(&closed, mode(0o000)).unwrap(); // not an executable: a folder
    let got = w.push("two", JS, Some(&at.join("bin")), &no_node());
    std::fs::set_permissions(&closed, mode(0o700)).unwrap(); // not an executable: a folder
    let npm = at.join("lib/node_modules/npm/index.js");
    assert!(readable(&got.profile, &npm), "npm is not readable");
    let header = outside.join("node_version.h");
    assert!(!readable(&got.profile, &header), "a linked folder is given");
}

/// Nothing of such a link is shown, and it is named.
#[test]
fn a_link_to_anything_but_an_unpacked_node_is_not_followed() {
    let w = world();
    let home = w.root.join("home");
    let node = home.join("unpacked/node-v26");
    archive(&node, true);
    let manager = home.join("manager/bin/manager");
    archive(&home.join("manager"), true);
    common::exe::copy(&home.join("manager/bin/node"), &manager);
    archive(&home.join("shared"), false);
    archive(&home.join(".aws/node"), true);
    link(&node.join("bin/node"), &home.join("credentials-a/node"));
    for (name, to, why) in [
        ("shim", manager, "it is not node's own program"),
        (
            "shared",
            home.join("shared/bin/node"),
            "it is not node's own program",
        ),
        (
            "denied",
            home.join(".aws/node/bin/node"),
            "a place that is not shown",
        ),
        (
            "through",
            home.join("credentials-a/node"),
            "a place that is not shown",
        ),
    ] {
        let bin = home.join(name).join("on-path");
        link(&to, &bin.join("node"));
        let got = w.push(name, JS, Some(&bin), &no_node());
        let real = std::fs::canonicalize(&to).unwrap();
        for f in [bin.join("node"), to, real] {
            assert!(!readable(&got.profile, &f), "{name}: {}", f.display());
        }
        let place =
            format!("(node was found at ~/{name}/on-path/node and not given to the sandbox: ");
        assert!(got.told.contains(&place), "{name}: {}", got.told);
        assert!(got.told.contains(why), "{name}: {}", got.told);
    }
}
