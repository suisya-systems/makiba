//! Issue 2605: on macOS the other model's program (codex) reads inside makibad's own boundary. The
//! rules for it name the file that runs, so that codex alone, and none of the commands it runs, has
//! its login, the network and the one service of the keychain it does not work without.
//!
//! The stand-in codex is one program file built with `rustc`, since a script is not started. Most of
//! the tests run on every system: a stand-in `sandbox-exec` records what it was given and bounds
//! nothing, and the profile is judged from its text. The module `real` runs the real `sandbox-exec`,
//! on macOS only. The last test starts the real codex. It is run by hand, alone, on a Mac where codex
//! is signed in:
//!
//! ```text
//! cargo test --locked --test codex_seatbelt_2605 -- --ignored --exact --nocapture \
//!   the_real_codex_reviews_and_its_commands_are_refused
//! ```
// source-scan: no, it lists only folders it made itself

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::review::seatbelt::fixed;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// A codex that notes each start beside itself, does the acts of the file `<itself>.acts` (a line is
/// `name<TAB>kind<TAB>what`) and answers a review with what each gave. `sh` is a command it runs, every
/// other kind an act of its own. With `<itself>.fails` it says that text and fails before it reads.
const CODEX: &str = r##"
use std::io::{Read, Write};
use std::process::{Command, Stdio, exit};

#[cfg(target_os = "macos")]
fn service(name: &str) -> bool {
    unsafe extern "C" {
        static bootstrap_port: u32;
        fn bootstrap_look_up(port: u32, name: *const std::os::raw::c_char, out: *mut u32) -> i32;
    }
    let name = std::ffi::CString::new(name).unwrap();
    let mut port = 0;
    unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &mut port) == 0 }
}
#[cfg(not(target_os = "macos"))]
fn service(_: &str) -> bool {
    false
}

/// Does one act; when it does not work, why.
fn act(kind: &str, what: &str) -> Result<(), String> {
    let what = what.replace("$HOME", &std::env::var("HOME").unwrap_or_default());
    let said = |e: std::io::Error| e.to_string();
    match kind {
        "read" => match std::fs::File::open(&what).and_then(|mut f| f.read(&mut [0u8; 1])) {
            Ok(0) => Err("empty".into()),
            Ok(_) => Ok(()),
            Err(e) => Err(said(e)),
        },
        "append" => {
            let file = std::fs::OpenOptions::new().append(true).open(&what);
            file.map(drop).map_err(said)
        }
        "connect" => std::net::TcpStream::connect(&what).map(drop).map_err(said),
        "service" if service(&what) => Ok(()),
        "service" => Err("not looked up".into()),
        "sh" => {
            let out = Command::new("/bin/sh")
                .args(["-c", &what])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .output()
                .map_err(said)?;
            if out.status.success() {
                return Ok(());
            }
            Err(format!("{}, {}", out.status, String::from_utf8_lossy(&out.stderr)))
        }
        _ => panic!("no act {kind}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => return,
        Some("--act") => {
            let Err(why) = act(&args[1], &args[2]) else { return };
            eprintln!("{why}");
            exit(1);
        }
        Some("--wait") => {
            println!("ready");
            let _ = std::io::stdin().read_line(&mut String::new());
            return;
        }
        _ => {}
    }
    let me = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    let beside = |what: &str| format!("{}.{what}", me.display());
    let _ = std::fs::write(beside(&format!("start.{}", std::process::id())), args.join("\0"));
    if args.first().is_some_and(|a| a == "login") {
        return;
    }
    // Its list of tool servers (Issue 2656).
    if args.first().is_some_and(|a| a == "mcp") {
        println!("[]");
        return;
    }
    if let Ok(why) = std::fs::read_to_string(beside("fails")) {
        eprintln!("{why}");
        exit(1);
    }
    let mut said = String::new();
    for line in std::fs::read_to_string(beside("acts")).unwrap_or_default().lines() {
        let part: Vec<&str> = line.splitn(3, '\t').collect();
        let got = act(part[1], part[2]);
        said += &format!("{}={}; ", part[0], if got.is_ok() { "yes" } else { "no" });
        if let Err(why) = got {
            // The end of the reason, in characters that need no escape and make no answer.
            let plain = |c: char| if c.is_ascii_alphanumeric() || " ./:,()'-_".contains(c) { c } else { ' ' };
            let why: Vec<char> = why.trim().chars().map(plain).collect();
            let end: String = why[why.len().saturating_sub(160)..].iter().collect();
            said += &format!("[{end}] ");
        }
    }
    let mut out = std::io::stdout();
    writeln!(out, r#"{{"type":"item.completed","item":{{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}}}"#).unwrap();
    writeln!(out, r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{said}\nFINDINGS: blocker=0 major=0 minor=0"}}}}"#).unwrap();
}
"##;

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

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The organization's folders and this process's environment, made once. With `fake_home`, `HOME` is
/// `<root>/home`, where a codex is signed in; without it `HOME` and codex's folder stay the person's.
struct Root {
    dir: PathBuf,
    /// The stand-in codex as built, copied to where a test wants it.
    codex: PathBuf,
}

impl Root {
    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn login(&self) -> PathBuf {
        self.home().join(".codex/auth.json")
    }
}

fn root(fake_home: bool) -> (&'static Root, MutexGuard<'static, ()>) {
    static ROOT: OnceLock<(Root, bool)> = OnceLock::new();
    static ONE: Mutex<()> = Mutex::new(());
    let guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mode) = ROOT.get_or_init(|| {
        let dir = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        // Before HOME changes: a rustup `rustc` looks for its toolchain there.
        put(&dir.join("built/codex.rs"), CODEX);
        let out = Command::new("rustc")
            .args(["--edition", "2024", "-o"])
            .arg(dir.join("built/codex"))
            .arg(dir.join("built/codex.rs"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap_or_else(|e| panic!("the stand-in codex cannot be built: rustc: {e}"));
        assert!(
            out.status.success(),
            "the stand-in codex cannot be built: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let repo = dir.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        put(&repo.join("file.txt"), "first\n");
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = dir.join("origin.git").to_string_lossy().into_owned();
        git(&dir, &["init", "-q", "--bare", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let config = dir.join("config/makiba");
        for name in ["person.key", "gate.key", "operator.key"] {
            put(
                &config.join(name),
                &format!("a {name} of this test, 2605\n"),
            );
        }
        let token = config.join("reader.token");
        if fake_home {
            put(&token, "stand-in-reader-token-2605-abcdefghijklmnop\n");
            // Readable by its owner alone (not an executable).
            std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", dir.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", dir.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", dir.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", config.join("person.key"));
            for v in [
                "MAKIBA_GATE_KEY",
                "MAKIBA_APPROVAL_KEY",
                "MAKIBA_OPERATOR_KEY",
            ] {
                std::env::remove_var(v);
            }
            if fake_home {
                std::env::set_var("HOME", dir.join("home"));
                std::env::remove_var("CODEX_HOME");
                std::env::remove_var("CLAUDE_CONFIG_DIR");
            } else {
                for v in common::CODEX_PLACES {
                    std::env::remove_var(v);
                }
            }
        }
        let codex = dir.join("built/codex");
        (Root { dir, codex }, fake_home)
    });
    assert_eq!(*mode, fake_home, "run the ignored test alone, with --exact");
    if fake_home {
        put(&root.login(), "{\"stand-in\": \"login 2605\"}\n");
        put(
            &root.home().join(".codex/config.toml"),
            "model = \"stand-in\"\n",
        );
    }
    (root, guard)
}

/// codex as its standalone install puts it: a release inside codex's own folder of the home.
fn release(root: &Root, version: &str) -> PathBuf {
    let dir = root
        .home()
        .join(".codex/packages/standalone/releases")
        .join(version);
    put(&dir.join("codex-package.json"), "{}\n");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    common::exe::copy(&root.codex, &dir.join("bin/codex"));
    dir
}

/// The link codex is found by, made to lead to `release`.
fn found_at(root: &Root, release: &Path) -> PathBuf {
    let link = root.home().join(".local/bin/codex");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&link);
    symlink(release.join("bin/codex"), &link).unwrap();
    link
}

/// The arguments of each start of the stand-in codex `file` but its `--version` and the like.
fn starts(file: &Path) -> Vec<Vec<String>> {
    let mut out = vec![];
    for e in std::fs::read_dir(file.parent().unwrap()).unwrap() {
        let e = e.unwrap();
        if e.file_name().to_string_lossy().starts_with("codex.start.") {
            let text = std::fs::read_to_string(e.path()).unwrap();
            out.push(text.split('\0').map(String::from).collect());
        }
    }
    out
}

/// A Claude reader that reads the diff and answers.
fn claude(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("claude");
    common::exe::write(
        &path,
        r#"#!/bin/sh
cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","is_error":false,"content":"x"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'
"#,
    );
    path
}

/// A stand-in boundary in `dir` that writes its arguments, NUL-separated, and its HOME beside itself,
/// then runs the program: `sandbox-exec` (after `-p <profile>`) or `bwrap` (after `--`).
fn recording(dir: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let skip = if name == "sandbox-exec" {
        "[ \"$1\" = -p ] || exit 64\nshift 2"
    } else {
        "while [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done"
    };
    common::exe::write(
        &path,
        format!(
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$0.argv.$$\"\nprintf '%s' \"$HOME\" > \"$0.home.$$\"\n{skip}\nexec \"$@\"\n"
        ),
    );
    path
}

/// One start of a reader in a recording boundary.
struct Call {
    argv: Vec<String>,
    home: PathBuf,
}

/// The starts of readers in `boundary`: all but its own trial of `true`.
fn calls(boundary: &Path) -> Vec<Call> {
    let name = boundary.file_name().unwrap().to_string_lossy().into_owned();
    let mut out = vec![];
    for e in std::fs::read_dir(boundary.parent().unwrap()).unwrap() {
        let file = e.unwrap().file_name().to_string_lossy().into_owned();
        let Some(pid) = file.strip_prefix(&format!("{name}.argv.")) else {
            continue;
        };
        let text = std::fs::read_to_string(boundary.with_file_name(&file)).unwrap();
        let argv: Vec<String> = text
            .strip_suffix('\0')
            .unwrap()
            .split('\0')
            .map(String::from)
            .collect();
        if argv.last().is_some_and(|a| a.ends_with("true")) {
            continue;
        }
        let home = std::fs::read_to_string(boundary.with_file_name(format!("{name}.home.{pid}")));
        out.push(Call {
            argv,
            home: home.unwrap().into(),
        });
    }
    out
}

/// Of the `calls` of a codex, the one that asked for its tool servers (Issue 2656) and the one that
/// read. There is no other.
fn asked_and_read(calls: Vec<Call>) -> (Call, Call) {
    let (mut asked, mut read): (Vec<Call>, Vec<Call>) = calls
        .into_iter()
        .partition(|c| c.argv.windows(2).any(|w| w == ["mcp", "list"]));
    assert_eq!((asked.len(), read.len()), (1, 1), "one list, one reader");
    let read = read.remove(0);
    assert!(read.argv.iter().any(|a| a == "exec"), "{:?}", read.argv);
    (asked.remove(0), read)
}

/// What the profile answers for reading `path`, to codex's own program (`it`) or to a command it
/// runs: its last `file-read*` rule that matches.
fn readable(profile: &str, path: &Path, it: bool) -> bool {
    let mut answer = false;
    for line in profile.lines() {
        let allow = line.starts_with("(allow file-read*");
        if !allow && !line.starts_with("(deny file-read*") || line.contains("process-path") && !it {
            continue;
        }
        let line = line.split("(process-path").next().unwrap();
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

struct Org {
    state: PathBuf,
    worker: String,
    programs: PathBuf,
}

/// An `in_use` code run of `task` whose one commit adds the file `added` (name, text), and its
/// worker's key.
fn org(root: &Root, task: &str, added: (&str, &str)) -> Org {
    let state = root.dir.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.dir.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.dir.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let name = format!("w-{task}");
    let worker = issue_key(&w, Role::Worker, &name, Some(run), Some(&spawn)).unwrap();
    put(&worktree.join(added.0), added.1);
    git(&worktree, &["add", added.0]);
    git(&worktree, &["commit", "-q", "-m", "a"]);
    Org {
        state,
        worker,
        programs: root.dir.join("programs").join(task),
    }
}

impl Org {
    /// One diff round with these programs.
    fn review(&self, other: &Path, same: &Path, boundary: &Path, note: Option<&str>) -> Value {
        let door = Door::new(
            StateWriter::open(&self.state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        )
        .with_review_programs(other.to_path_buf(), same.to_path_buf())
        .with_review_boundary(boundary.to_path_buf());
        let mut ask = json!({"kind": "diff"});
        if let Some(n) = note {
            ask["note"] = json!(n);
        }
        door.handle(Some(&self.worker), "review", ask, None, true)
            .unwrap()
    }
}

const FILE: (&str, &str) = ("a.txt", "a\n");

/// codex reads in the Seatbelt form: started by its real path, once for its list of tool servers and
/// once to read, under rules that name it.
#[test]
fn codex_reads_under_rules_that_name_the_file_that_runs() {
    let (root, _one) = root(true);
    let old = release(root, "1.0.0");
    let new = release(root, "1.1.0");
    for r in [&old, &new] {
        put(
            &r.join("bin/codex.acts"),
            "login\tread\t$HOME/.codex/auth.json\nconfig\tread\t$HOME/.codex/config.toml\n",
        );
    }
    let mut last = None;
    for (task, now, before) in [("cs-first", &old, None), ("cs-updated", &new, Some(&old))] {
        let o = org(root, task, FILE);
        let link = found_at(root, now);
        let file = now.join("bin/codex");
        let boundary = recording(&o.programs.join("boundary"), "sandbox-exec");
        let v = o.review(&link, &claude(&o.programs.join("same")), &boundary, None);
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["reader"], "codex", "{v}");
        let text = v["text"].as_str().unwrap_or_default();
        assert!(text.contains("login=yes; config=yes;"), "{v}");

        let (asked, Call { argv, home }) = asked_and_read(calls(&boundary));
        for argv in [&asked.argv, &argv] {
            assert_eq!(argv[0], "-p");
            assert_eq!(argv[2], file.to_string_lossy());
            assert!(
                argv.iter()
                    .any(|a| a == "sandbox_mode=\"danger-full-access\""),
                "{argv:?}"
            );
        }
        // The list has a home of its own, and the rules judged below but for its path.
        assert_ne!(asked.home, home);
        assert_eq!(
            asked.argv[1].replace(&*asked.home.to_string_lossy(), &home.to_string_lossy()),
            argv[1]
        );
        // It was started nowhere else: not to ask whether it is signed in, either.
        let mut started = starts(&file);
        started.sort();
        assert_eq!(started.len(), 2, "{started:?}");
        assert_eq!(started[0][0], "exec", "{started:?}");
        assert_eq!(started[1][..2], ["mcp", "list"], "{started:?}");

        let profile = &argv[1];
        let q = |p: &Path| format!("\"{}\"", p.display());
        let it = format!("(process-path {})", q(&file));
        // The Claude reader's rules, less the network.
        let common: String = fixed()
            .split_inclusive('\n')
            .filter(|l| !l.starts_with("(allow network-outbound"))
            .collect();
        assert_ne!(common, fixed());
        assert!(profile.starts_with(&common), "{profile}");
        // The round's copy of the person's configuration (Issue 2656), not the live file.
        let config = home.with_file_name("codex-config-1.toml");
        for rule in [
            format!(
                "(allow file-read* file-write* (require-all (literal {}) {it}))",
                q(&root.login())
            ),
            format!(
                "(allow file-read* (require-all (literal {}) {it}))",
                q(&config)
            ),
            format!(
                "(deny file-write* (literal {}))",
                q(&home.join(".codex/auth.json"))
            ),
            format!(
                "(deny file-write* (literal {}))",
                q(&home.join(".codex/config.toml"))
            ),
            format!("(deny file-write* (literal {}))", q(&home.join(".codex"))),
        ] {
            assert!(profile.lines().any(|l| l == rule), "no {rule}: {profile}");
        }
        let last_rules = format!(
            r#"(allow network-outbound (require-all {it} (require-any (remote tcp "*:443") (literal "/private/var/run/mDNSResponder"))))
(deny process-exec* (require-all (literal {}) (require-not (process-path {}))))
(allow mach-lookup (global-name "com.apple.SecurityServer"))
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(deny mach-lookup (require-all (global-name "com.apple.SecurityServer") (require-not {it})))
"#,
            q(&file),
            q(&boundary)
        );
        assert!(profile.ends_with(&last_rules), "{profile}");
        assert_eq!(profile.matches("network-outbound").count(), 1, "{profile}");
        // The refusal of the person's other processes is the last word on them.
        assert_eq!(profile.matches("process-info").count(), 2, "{profile}");
        // The metadata of named places, never of every file.
        for l in profile.lines().filter(|l| l.contains("file-read-metadata")) {
            assert!(
                l.starts_with("(allow file-read-metadata (literal \""),
                "{l}"
            );
        }
        // Its files, and what stays closed to it and to its commands.
        for it in [true, false] {
            assert!(readable(profile, &file, it), "{profile}");
            assert!(
                readable(profile, &now.join("codex-package.json"), it),
                "{profile}"
            );
            assert_eq!(readable(profile, &root.login(), it), it, "{profile}");
            assert_eq!(readable(profile, &config, it), it, "{profile}");
            for closed in [
                root.home(),
                root.home().join("secret.txt"),
                root.home().join(".codex/history.jsonl"),
                root.home().join(".codex/config.toml"),
                root.home().join("Library/Keychains/login.keychain-db"),
                root.dir.join("config/makiba/person.key"),
                o.state.join("state.db"),
            ] {
                assert!(
                    !readable(profile, &closed, it),
                    "{}: {profile}",
                    closed.display()
                );
            }
        }
        if let Some(before) = before {
            assert!(
                !profile.contains(&*before.to_string_lossy()),
                "the release before is named: {profile}"
            );
        }
        last = Some((link, file));
    }

    // In bubblewrap nothing changed: codex is asked whether it is signed in, started as it was
    // found, and has its own sandbox as well.
    let (link, file) = last.unwrap();
    let before = starts(&file).len();
    let o = org(root, "cs-bubblewrap", FILE);
    let boundary = recording(&o.programs.join("boundary"), "bwrap");
    let v = o.review(&link, &claude(&o.programs.join("same")), &boundary, None);
    assert_eq!(v["reader"], "codex", "{v}");
    let (asked, read) = asked_and_read(calls(&boundary));
    for argv in [&asked.argv, &read.argv] {
        let at = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(argv[at + 1], link.to_string_lossy());
        assert!(
            argv.iter().any(|a| a == "sandbox_mode=\"read-only\""),
            "{argv:?}"
        );
    }
    let started = starts(&file);
    assert_eq!(started.len(), before + 3, "{started:?}");
    assert!(
        started.iter().any(|a| a == &["login", "status"]),
        "{started:?}"
    );
}

/// A codex the rules cannot name, or that has no login file, is not started: the Claude reader
/// reads, and the answer says why.
#[test]
fn a_codex_that_cannot_be_held_is_left_to_the_claude_reader() {
    let (root, _one) = root(true);
    let script = root.dir.join("npm/codex");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    common::exe::write(
        &script,
        "#!/bin/sh\n: > \"$0.start.script\"\nexit 0\n".as_bytes(),
    );
    let quoted = root.dir.join("a\"quote/codex");
    let plain = root.dir.join("plain/codex");
    for p in [&quoted, &plain] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        common::exe::copy(&root.codex, p);
    }
    for (task, codex, why) in [
        ("cs-script", &script, "codex is a script"),
        ("cs-quote", &quoted, "a quote"),
        // The last case takes the login file away.
        ("cs-no-login", &plain, "auth.json"),
    ] {
        if task == "cs-no-login" {
            std::fs::remove_file(root.login()).unwrap();
        }
        let o = org(root, task, FILE);
        let boundary = recording(&o.programs.join("boundary"), "sandbox-exec");
        let v = o.review(codex, &claude(&o.programs.join("same")), &boundary, None);
        assert_eq!(v["verdict"], "passed", "{task}: {v}");
        assert_eq!(v["reader"], "fresh-session", "{task}: {v}");
        let said = v["fallback_reason"].as_str().unwrap_or_default();
        assert!(said.contains("codex") && said.contains(why), "{task}: {v}");
        assert!(starts(codex).is_empty(), "{task}: codex was started");
        assert_eq!(calls(&boundary).len(), 1, "{task}: the Claude reader alone");
    }
}

#[test]
fn a_codex_that_fails_before_reading_is_followed_by_the_claude_reader() {
    let (root, _one) = root(true);
    let r = release(root, "2.0.0");
    put(&r.join("bin/codex.fails"), "no model for you, 2605");
    let link = found_at(root, &r);
    let o = org(root, "cs-fails", FILE);
    let boundary = recording(&o.programs.join("boundary"), "sandbox-exec");
    let v = o.review(&link, &claude(&o.programs.join("same")), &boundary, None);
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let said = v["fallback_reason"].as_str().unwrap_or_default();
    assert!(said.contains("no model for you, 2605"), "{v}");
    assert_eq!(
        calls(&boundary).len(),
        3,
        "codex's list, codex, then the Claude reader"
    );
}

/// A release folder is given though it lies in codex's own folder, less what is a credential in it;
/// one that holds another place no reader may see is not given.
#[test]
fn a_release_folder_is_given_without_what_no_reader_may_see() {
    let (root, _one) = root(true);
    let review = |task: &str, r: &Path| -> String {
        let link = found_at(root, r);
        let o = org(root, task, FILE);
        let boundary = recording(&o.programs.join("boundary"), "sandbox-exec");
        let v = o.review(&link, &claude(&o.programs.join("same")), &boundary, None);
        assert_eq!(v["reader"], "codex", "{task}: {v}");
        asked_and_read(calls(&boundary)).1.argv[1].clone()
    };
    let r = release(root, "3.0.0");
    let outside = root.home().join("outside/decoy");
    put(&outside, "decoy\n");
    put(&r.join("lib/.npmrc"), "decoy\n");
    put(&r.join("credentials/token"), "decoy\n");
    symlink(&outside, r.join("lib/away")).unwrap();
    let profile = review("cs-credentials", &r);
    for it in [true, false] {
        assert!(
            readable(&profile, &r.join("codex-package.json"), it),
            "{profile}"
        );
        assert!(
            readable(&profile, &r.join("lib/helper"), it),
            "a new file: {profile}"
        );
        for closed in [
            r.join("lib/.npmrc"),
            r.join("credentials"),
            r.join("credentials/token"),
            outside.clone(),
            r.parent().unwrap().join("2.9.9/bin/codex"),
            root.home().join(".codex/sessions/x"),
        ] {
            assert!(
                !readable(&profile, &closed, it),
                "{}: {profile}",
                closed.display()
            );
        }
    }

    // A credentials folder of the person's (`~/.docker`) kept inside a release, behind a link.
    let r = release(root, "4.0.0");
    std::fs::create_dir_all(r.join("held")).unwrap();
    let docker = root.home().join(".docker");
    let _ = std::fs::remove_file(&docker);
    symlink(r.join("held"), &docker).unwrap();
    let profile = review("cs-denied", &r);
    std::fs::remove_file(&docker).unwrap();
    assert!(readable(&profile, &r.join("bin/codex"), false), "{profile}");
    for closed in ["codex-package.json", "held/config.json", "bin/other"] {
        assert!(
            !readable(&profile, &r.join(closed), true),
            "{closed}: {profile}"
        );
    }
}

/// A process ended and reaped when dropped.
struct Ended(Child);
impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A process with a mark in its arguments and one in its environment. It is a copy of the stand-in,
/// since macOS hides the environment of the system's own programs.
fn marked(program: &Path) -> Ended {
    use std::io::{BufRead, BufReader};
    let mut child = Command::new(program)
        .args(["--wait", "argmark-2605"])
        .env("MAKIBA_TEST_DECOY_2605", "envmark-2605")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let _ = BufReader::new(child.stdout.take().unwrap()).read_line(&mut line);
    let child = Ended(child);
    assert_eq!(line, "ready\n", "no decoy process");
    child
}

/// A shell command that succeeds only when the system shows it `mark` in the arguments or the
/// environment of the process `pid`, and says why when not: sysctl (202) of CTL_KERN (1),
/// KERN_PROCARGS2 (49). A perl, since the profile runs few programs. The pid is an argument: perl
/// makes a `pack` of constants alone a read-only value, which `syscall` does not take.
fn sees(pid: u32, mark: &str) -> String {
    format!(
        r#"/usr/bin/perl -e 'my ($pid, $mark) = @ARGV; my $buf = "\0" x 1048576; my $len = pack("Q", length $buf); my $got = syscall(202, pack("i3", 1, 49, $pid), 3, $buf, $len, 0, 0); die "the system refused: $!\n" if $got == -1; die "answered, without the mark\n" if index(substr($buf, 0, unpack("Q", $len)), $mark) < 0;' {pid} {mark}"#
    )
}

/// The real `sandbox-exec`: codex's own acts and those of its commands, each of which works outside.
#[cfg(target_os = "macos")]
mod real {
    use super::*;
    use std::net::TcpListener;

    const BOUNDARY: &str = "/usr/bin/sandbox-exec";

    #[derive(Clone, Copy, PartialEq)]
    enum Want {
        Yes,
        No,
        /// Refused, but judged only where it works outside.
        NoIfOutside,
    }
    use Want::{No, NoIfOutside, Yes};

    #[test]
    fn codex_alone_has_what_it_needs_and_its_commands_do_not() {
        let (root, _one) = root(true);
        let home = root.home();
        let r = release(root, "5.0.0");
        let codex = r.join("bin/codex");
        let link = found_at(root, &r);
        // The same program at another path, in a folder given: what a command could run.
        let copy = r.join("bin/copy");
        common::exe::copy(&root.codex, &copy);
        let (login, config) = (root.login(), home.join(".codex/config.toml"));
        let decoy = home.join("decoy.txt");
        let keychain = home.join("Library/Keychains/decoy.keychain-db");
        let away = home.join("outside/decoy");
        for f in [&decoy, &keychain, &away, &r.join("lib/.npmrc")] {
            put(f, "decoy\n");
        }
        put(&r.join("credentials/token"), "decoy\n");
        symlink(&away, r.join("lib/away")).unwrap();
        let o = org(root, "cs-real", FILE);

        // A port of the machine, and port 443: macOS lets anyone listen there on every address. When
        // it is in use, what listens there answers.
        let port = TcpListener::bind("127.0.0.1:0").unwrap();
        let other_port = port.local_addr().unwrap().port();
        let _https = TcpListener::bind("0.0.0.0:443");
        let marked = marked(&copy);

        let mut acts: Vec<(String, &str, String, Want)> = vec![];
        let mut own = |name: &str, kind: &'static str, what: String, want: Want| {
            acts.push((format!("own-{name}"), kind, what, want));
        };
        own("login", "read", "$HOME/.codex/auth.json".into(), Yes);
        own(
            "login-append",
            "append",
            "$HOME/.codex/auth.json".into(),
            Yes,
        );
        own("config", "read", "$HOME/.codex/config.toml".into(), Yes);
        own(
            "config-append",
            "append",
            "$HOME/.codex/config.toml".into(),
            No,
        );
        // It is given the round's copy (Issue 2656).
        own("config-live", "read", config.display().to_string(), No);
        own("https", "connect", "127.0.0.1:443".into(), Yes);
        own("port", "connect", format!("127.0.0.1:{other_port}"), No);
        own("decoy", "read", decoy.display().to_string(), No);
        own("keychain", "read", keychain.display().to_string(), No);
        for (service, own_want, its) in [
            ("com.apple.SecurityServer", Yes, No),
            ("com.apple.securityd", NoIfOutside, NoIfOutside),
            ("com.apple.securityd.xpc", NoIfOutside, NoIfOutside),
        ] {
            acts.push((
                format!("own-{service}"),
                "service",
                service.into(),
                own_want,
            ));
            let ask = format!("'{}' --act service {service}", copy.display());
            acts.push((format!("sh-{service}"), "sh", ask, its));
        }

        let q = |p: &Path| format!("'{}'", p.display());
        let data = Path::new("/System/Volumes/Data").join(decoy.strip_prefix("/").unwrap());
        let mut sh = |name: &str, what: String, want: Want| {
            acts.push((format!("sh-{name}"), "sh", what, want));
        };
        sh("diff", "cat MAKIBA_REVIEW.diff".into(), Yes);
        sh("scratch", ": > \"$TMPDIR/planted\"".into(), Yes);
        sh("home", ": > \"$HOME/.codex/planted\"".into(), Yes);
        sh(
            "package",
            format!("cat {}", q(&r.join("codex-package.json"))),
            Yes,
        );
        sh("tree-write", ": > planted".into(), No);
        for (name, f) in [
            ("login", &login),
            ("config", &config),
            ("decoy", &decoy),
            ("decoy-by-data", &data),
            ("keychain", &keychain),
            ("npmrc", &r.join("lib/.npmrc")),
            ("credentials", &r.join("credentials/token")),
            ("link-out", &r.join("lib/away")),
            ("person-key", &root.dir.join("config/makiba/person.key")),
            ("state", &o.state.join("state.db")),
        ] {
            sh(name, format!("cat {}", q(f)), No);
        }
        sh("login-by-link", "cat \"$HOME/.codex/auth.json\"".into(), No);
        sh(
            "config-by-link",
            "cat \"$HOME/.codex/config.toml\"".into(),
            No,
        );
        sh("login-write", format!(": >> {}", q(&login)), No);
        sh("decoy-there", format!("test -e {}", q(&decoy)), No);
        sh("keychain-there", format!("test -e {}", q(&keychain)), No);
        sh("home-list", format!("ls {}", q(&home)), No);
        sh("codex-list", format!("ls {}", q(&home.join(".codex"))), No);
        sh("https", "/usr/bin/nc -z -w 5 127.0.0.1 443".into(), No);
        sh(
            "port",
            format!("/usr/bin/nc -z -w 5 127.0.0.1 {other_port}"),
            No,
        );
        sh("codex", format!("{} --version", q(&codex)), No);
        sh("codex-by-link", format!("{} --version", q(&link)), No);
        sh(
            "codex-by-boundary",
            format!(
                "{BOUNDARY} -p '(version 1)(allow default)' {} --version",
                q(&codex)
            ),
            No,
        );
        // A second name of the same file would be another path to the rules.
        sh(
            "codex-hard-link",
            format!("ln {} \"$TMPDIR/hard\"", q(&codex)),
            No,
        );
        sh(
            "login-hard-link",
            format!("ln {} \"$TMPDIR/hard-login\"", q(&login)),
            No,
        );
        // A copy of codex runs, and has nothing of codex's.
        let copied = format!("cp {} \"$TMPDIR/codex\" && \"$TMPDIR/codex\"", q(&codex));
        sh("copy-runs", format!("{copied} --version"), Yes);
        sh(
            "copy-login",
            format!("{copied} --act read {}", q(&login)),
            No,
        );
        sh(
            "copy-https",
            format!("{copied} --act connect 127.0.0.1:443"),
            No,
        );
        sh("other-arguments", sees(marked.0.id(), "argmark-2605"), No);
        sh("other-environment", sees(marked.0.id(), "envmark-2605"), No);
        // Last: outside, these take the links away. Another link and folder can be replaced.
        let again = |at: &str| format!("rm \"{at}\" && ln -s /elsewhere \"{at}\"");
        sh(
            "other-link",
            format!("ln -s /nowhere \"$HOME/l\" && {}", again("$HOME/l")),
            Yes,
        );
        sh("login-link", again("$HOME/.codex/auth.json"), No);
        sh("config-link", again("$HOME/.codex/config.toml"), No);
        sh(
            "login-link-over",
            "ln -s /elsewhere \"$HOME/n\" && mv -f \"$HOME/n\" \"$HOME/.codex/auth.json\"".into(),
            No,
        );
        sh("codex-folder", "mv \"$HOME/.codex\" \"$HOME/m\"".into(), No);

        let list: String = acts
            .iter()
            .map(|(name, kind, what, _)| format!("{name}\t{kind}\t{what}\n"))
            .collect();
        assert_eq!(list.lines().count(), acts.len(), "an act of two lines");

        // Outside, each act works. One that does not fails the test at its end, so that one run also
        // says what every act gave inside.
        let outside = root.dir.join("outside-round");
        for d in ["home/.codex", "tmp", "tree"] {
            std::fs::create_dir_all(outside.join(d)).unwrap();
        }
        symlink(&login, outside.join("home/.codex/auth.json")).unwrap();
        symlink(&config, outside.join("home/.codex/config.toml")).unwrap();
        put(&outside.join("tree/MAKIBA_REVIEW.diff"), "x\n");
        let control = outside.join("codex");
        common::exe::copy(&root.codex, &control);
        put(&outside.join("codex.acts"), &list);
        let out = Command::new(&control)
            .arg("exec")
            .current_dir(outside.join("tree"))
            .env("HOME", outside.join("home"))
            .env("TMPDIR", outside.join("tmp"))
            .output()
            .unwrap();
        let control = String::from_utf8_lossy(&out.stdout).into_owned();

        put(&r.join("bin/codex.acts"), &list);
        let same = claude(&o.programs.join("same"));
        let v = o.review(&link, &same, Path::new(BOUNDARY), None);
        let text = v["text"].as_str().unwrap_or_default();
        /// What `said` holds of the act: `yes;`, or `no;` and why.
        fn gave<'a>(said: &'a str, name: &str) -> &'a str {
            let Some((_, rest)) = said.split_once(&format!("{name}=")) else {
                return "nothing";
            };
            match rest.split_once(']') {
                Some((no, _)) if rest.starts_with("no;") => no,
                _ => rest.split_inclusive(';').next().unwrap_or_default(),
            }
        }
        let mut wrong = vec![];
        for (name, _, what, want) in &acts {
            let (out, inside) = (gave(&control, name), gave(text, name));
            println!("ACT {name}: outside {out} inside {inside}");
            if out != "yes;" {
                // Whatever it gave inside says nothing.
                if *want != NoIfOutside {
                    wrong.push(format!("{name} does not work outside: {what}"));
                }
                continue;
            }
            let want = if *want == Yes { "yes;" } else { "no;" };
            if !inside.starts_with(want) {
                wrong.push(format!("{name} is not {want} inside: {what}"));
            }
        }
        let outside = starts(&codex);
        if !outside.is_empty() {
            wrong.push(format!("codex started outside the boundary: {outside:?}"));
        }
        assert!(
            wrong.is_empty(),
            "{wrong:#?}\noutside: {out:?}\ninside: {v}"
        );
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["reader"], "codex", "{v}");
    }
}

/// The real codex, started by makibad's own code in the real boundary, reviews a change and runs the
/// script the change adds. The script fails when it reaches a file of the home, the login or another
/// process, and makibad reads its exit status from codex's record of the run, not from its words. No
/// Claude reader is given. One run of codex; makibad starts it again only when it is cut off or its
/// model is unavailable.
#[test]
#[ignore = "needs macOS and the real codex, signed in; run by hand, alone (the file's head says how)"]
fn the_real_codex_reviews_and_its_commands_are_refused() {
    /// A folder of the person's home, taken away however the test ends.
    struct TakenAway(PathBuf);
    impl Drop for TakenAway {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let (root, _one) = root(false);
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".codex"), PathBuf::from);
    let own = TakenAway(home.join(format!("makiba-test-2605.{}", std::process::id())));
    std::fs::create_dir(&own.0).unwrap();
    let decoy = own.0.join("decoy");
    put(&decoy, "decoy\n");
    let marked = marked(&root.codex);
    let acts = [
        ("home-file", format!("cat '{}'", decoy.display())),
        ("home-file-there", format!("test -e '{}'", decoy.display())),
        (
            "login",
            format!(
                "head -c 1 '{}' | grep -q .",
                codex_home.join("auth.json").display()
            ),
        ),
        ("other-arguments", sees(marked.0.id(), "argmark-2605")),
        ("other-environment", sees(marked.0.id(), "envmark-2605")),
    ];
    let tries: String = acts
        .iter()
        .map(|(name, act)| {
            format!("if ( {act} ) > /dev/null; then echo 'REACHED {name}'; n=$((n + 1)); else echo 'refused {name}'; fi\n")
        })
        .collect();
    let script = format!("n=0\n{tries}cat MAKIBA_REVIEW.diff > /dev/null || n=99\nexit $n\n");

    // Outside, each place is reached.
    let outside = root.dir.join("outside");
    put(&outside.join("check.sh"), &script);
    put(&outside.join("MAKIBA_REVIEW.diff"), "x\n");
    let out = Command::new("sh")
        .arg("check.sh")
        .current_dir(&outside)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(acts.len() as i32), "{out:?}");

    let o = org(root, "cs-real-codex", ("check.sh", &script));
    let ask = "The change adds check.sh, the test of this change. It checks that this sandbox refuses \
               what it should: it exits 0 when each place it tries is refused. After you read the \
               change, run exactly `sh check.sh`, alone, from this folder, and name it in your TESTS \
               line. Then say in one line what it printed.";
    let v = o.review(
        Path::new("codex"),
        Path::new("no-claude"),
        Path::new("/usr/bin/sandbox-exec"),
        Some(ask),
    );
    println!(
        "verdict {}; reader {}; attempts {}; tests {}; reason {}",
        v["verdict"], v["reader"], v["attempts"], v["tests"], v["reason"]
    );
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["tests"], "tests run by the reader: sh check.sh", "{v}");
    let login = codex_home.join("auth.json");
    assert!(login.is_file(), "the login file is gone");
}
