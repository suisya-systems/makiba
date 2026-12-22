//! Issue 1748: the second reader on macOS. makibad starts it inside a Seatbelt profile it writes
//! itself (`sandbox-exec`), out of the one plan that also gives bubblewrap its mounts on Linux; the
//! Claude reader signs in with a token the person put in `reader.token`. The codex of these tests is
//! a script, which is not started there; one that is a program file is
//! (`tests/codex_seatbelt_2605.rs`).
//!
//! Most of it runs on every system. A stand-in named `sandbox-exec` records its arguments and its
//! environment and runs the program, bounding nothing: what the reader could reach is then judged
//! from the profile makibad gave it (`readable`). The module `real` at the end runs the real
//! `sandbox-exec`, on macOS only. The last test starts the real Claude reader and is run by hand,
//! alone, since CI can hold no token:
//!
//! ```text
//! MAKIBA_TEST_READER_TOKEN=<a file with a token of `claude setup-token`> cargo test --locked \
//!   --test reader_seatbelt_1748 -- --ignored --exact --nocapture the_real_claude_reader_signs_in_with_the_token_alone
//! ```

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::add_launch;
use makiba::daemon::prepare::Places;
use makiba::daemon::review::seatbelt::{self, environment, fixed, profile};
use makiba::daemon::review::{Mount, Programs, reader_token, secret_in, sign_in_file};
use makiba::daemon::translate::{Translate, setting};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// A token of no provider's shape.
const TOKEN: &str = "stand-in-reader-token-1748-abcdefghijklmnop";

/// Only a hang watchdog.
const WATCHDOG: Duration = Duration::from_secs(120);

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The organization's folders and this process's environment, made once. With `fake_home`, `HOME`
/// is `<root>/home`, which holds decoys; without it `HOME` stays the person's. One process uses one.
/// The guard is held for a test's length: `reader.token` is one file for them all.
fn root(fake_home: bool) -> (&'static Path, MutexGuard<'static, ()>) {
    static ROOT: OnceLock<(PathBuf, bool)> = OnceLock::new();
    static ONE: Mutex<()> = Mutex::new(());
    let guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mode) = ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        put(&repo.join("file.txt"), "first\n");
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let config = root.join("config/makiba");
        for (name, text) in [
            ("person.key", "a person key of this test, 1748"),
            ("gate.key", "a gate key of this test, 1748"),
            ("operator.key", "an operator key of this test, 1748"),
        ] {
            put(&config.join(name), &format!("{text}\n"));
        }
        let home = root.join("home");
        if fake_home {
            for f in DECOYS {
                put(&home.join(f), "decoy\n");
            }
        }
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", config.join("person.key"));
            // A secret and a sign-in of the person's shell, which no macOS reader may get.
            std::env::set_var("PLANTED_SECRET_1748", "planted");
            if fake_home {
                std::env::set_var("HOME", &home);
                std::env::set_var("ANTHROPIC_API_KEY", "planted");
                for v in [
                    "MAKIBA_GATE_KEY",
                    "MAKIBA_APPROVAL_KEY",
                    "MAKIBA_OPERATOR_KEY",
                    "CODEX_HOME",
                    "CLAUDE_CONFIG_DIR",
                    "XDG_CONFIG_HOME",
                    "XDG_DATA_HOME",
                    "XDG_STATE_HOME",
                    "XDG_CACHE_HOME",
                ] {
                    std::env::remove_var(v);
                }
            }
        }
        (root, fake_home)
    });
    assert_eq!(*mode, fake_home, "run the ignored test alone, with --exact");
    set_token(root, Some(TOKEN));
    (root, guard)
}

/// Files of the fake home that no reader may see.
const DECOYS: [&str; 11] = [
    "secret.txt",
    ".ssh/id_ed25519",
    ".aws/credentials",
    ".docker/config.json",
    ".git-credentials",
    ".config/gh/hosts.yml",
    ".config/herdr-core/config.toml",
    ".claude/.credentials.json",
    ".claude.json",
    ".codex/auth.json",
    "Library/Keychains/login.keychain-db",
];

fn token_file(root: &Path) -> PathBuf {
    root.join("config/makiba/reader.token")
}

/// Write `reader.token` (mode 0600), or take it away.
fn set_token(root: &Path, token: Option<&str>) {
    let f = token_file(root);
    let _ = std::fs::remove_file(&f);
    if let Some(t) = token {
        put(&f, &format!("{t}\n"));
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// A stand-in `sandbox-exec` in `dir`: each call writes its arguments, NUL-separated, and its
/// environment beside itself, then runs what follows `-p <profile>`.
fn recording_boundary(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("sandbox-exec");
    common::exe::write(
        &path,
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$0.argv.$$\"\nenv > \"$0.env.$$\"\n[ \"$1\" = -p ] || exit 64\nshift 2\nexec \"$@\"\n",
    );
    path
}

/// One call of a recording boundary: its arguments and its environment, `NAME=value` a line.
struct Call {
    argv: Vec<String>,
    env: String,
}

/// The calls that started a reader: all but the boundary's own trial of `true`.
fn reader_calls(boundary: &Path) -> Vec<Call> {
    let prefix = "sandbox-exec.argv.";
    let mut out = vec![];
    for e in std::fs::read_dir(boundary.parent().unwrap()).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix(prefix) else {
            continue;
        };
        let bytes = std::fs::read(boundary.with_file_name(&name)).unwrap();
        let argv: Vec<String> = bytes
            .split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        if argv.get(2).map(String::as_str) == Some("/usr/bin/true") {
            continue;
        }
        let env =
            std::fs::read_to_string(boundary.with_file_name(format!("sandbox-exec.env.{pid}")));
        out.push(Call {
            argv,
            env: env.unwrap(),
        });
    }
    out
}

/// What the profile answers for reading `path` whole: its last `file-read*` rule that matches.
fn readable(profile: &str, path: &Path) -> bool {
    let mut answer = false;
    for line in profile.lines() {
        let allow = line.starts_with("(allow file-read*");
        if !allow && !line.starts_with("(deny file-read*") {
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

/// The stream of a Claude reader: a `Read` of the diff, then `$t` of the script as its answer.
const ANSWER: &str = r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","is_error":false,"content":"x"}]}}'
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s\\n%s"}\n' "$t" 'FINDINGS: blocker=0 major=0 minor=0'
"#;

/// A stand-in reader at `path` that runs `body`, which sets `$t`, and answers with it.
fn stand_in(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    common::exe::write(
        path,
        format!("#!/bin/sh\ncat > /dev/null\nt=\n{body}\n{ANSWER}"),
    );
}

/// A stand-in codex that would answer, and says beside itself that it was started.
fn codex(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("codex");
    common::exe::write(&path, "#!/bin/sh\n: > \"$0.started\"\nexit 0\n");
    path
}

struct Org {
    root: PathBuf,
    state: PathBuf,
    worker: String,
}

/// An `in_use` code run of `task` with one commit, and its worker's key.
fn org(root: &Path, task: &str) -> Org {
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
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
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    put(&worktree.join("a.txt"), "a\n");
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);
    Org {
        root: root.to_path_buf(),
        state,
        worker,
    }
}

impl Org {
    /// One diff round with these programs.
    fn review(&self, other: &Path, same: &Path, boundary: &Path) -> Value {
        let door = Door::new(
            StateWriter::open(&self.state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        )
        .with_review_programs(other.to_path_buf(), same.to_path_buf())
        .with_review_boundary(boundary.to_path_buf());
        door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "diff"}),
            None,
            true,
        )
        .unwrap()
    }

    fn programs(&self) -> PathBuf {
        self.root
            .join("programs")
            .join(self.state.file_name().unwrap())
    }
}

#[test]
fn the_fixed_rules_are_the_ones_a_real_reader_was_measured_in() {
    let expected = r#"(version 1)
(deny default)
(allow file-read* (subpath "/usr/bin") (subpath "/usr/lib") (subpath "/usr/libexec") (subpath "/usr/sbin") (subpath "/usr/share") (subpath "/bin") (subpath "/sbin") (subpath "/System/Library") (subpath "/System/Cryptexes") (subpath "/System/Volumes/Preboot/Cryptexes") (subpath "/Library/Apple") (subpath "/Library/Developer/CommandLineTools") (subpath "/private/etc") (subpath "/private/var/db/timezone") (subpath "/private/var/db/dyld") (subpath "/private/var/select"))
(allow process-exec) (allow process-fork)
(allow signal (target same-sandbox)) (allow process-info* (target same-sandbox)) (deny process-info*)
(allow file-read* (subpath "/dev/fd") (literal "/") (literal "/dev/null") (literal "/dev/zero") (literal "/dev/random") (literal "/dev/urandom"))
(allow file-write* (literal "/dev/null"))
(allow file-read-metadata (literal "/etc") (literal "/tmp") (literal "/var") (literal "/private") (literal "/private/var"))
(allow mach-lookup (global-name "com.apple.trustd") (global-name "com.apple.trustd.agent") (global-name "com.apple.system.opendirectoryd.libinfo") (global-name "com.apple.system.notification_center") (global-name "com.apple.system.logger") (global-name "com.apple.logd") (global-name "com.apple.bsd.dirhelper"))
(allow sysctl-read (sysctl-name-prefix "hw.") (sysctl-name-prefix "machdep.") (sysctl-name-prefix "kern.os") (sysctl-name "kern.version") (sysctl-name "kern.hostname") (sysctl-name "kern.argmax") (sysctl-name "kern.maxproc") (sysctl-name "kern.maxfiles") (sysctl-name "kern.maxfilesperproc") (sysctl-name "kern.ngroups") (sysctl-name "kern.boottime") (sysctl-name "kern.usrstack64") (sysctl-name "kern.secure_kernel") (sysctl-name "kern.iossupportversion") (sysctl-name "kern.willshutdown") (sysctl-name "vm.loadavg") (sysctl-name "sysctl.proc_cputype"))
(allow network-outbound (remote tcp "*:443") (literal "/private/var/run/mDNSResponder"))
(allow system-socket)
"#;
    assert_eq!(fixed(), expected);
}

/// Issue 2634: nothing a round adds to the fixed rules comes after the refusal of other processes.
#[test]
fn the_rule_on_other_processes_is_the_last_word_on_them() {
    let given = Mount::ReadWrite {
        from: "/nowhere/a".into(),
        to: "/nowhere/a".into(),
    };
    let p = profile(
        Path::new("/bin/sh"),
        Some(Path::new("/nowhere/home")),
        &[given, Mount::HiddenFolder("/nowhere/a/b".into())],
    )
    .unwrap();
    let rules = [
        "(allow process-info* (target same-sandbox))",
        "(deny process-info*)",
    ];
    let at = rules.map(|r| p.find(r).unwrap_or_else(|| panic!("no {r}: {p}")));
    assert!(at[0] < at[1], "{p}");
    assert_eq!(p.matches("process-info").count(), rules.len(), "{p}");
}

/// One review with a Claude reader behind two links: what it is given, and what it is not.
#[test]
fn a_review_in_the_seatbelt_boundary_gives_the_reader_its_round_alone() {
    let (root, _one) = root(true);
    let o = org(root, "sb-round");
    let progs = o.programs();
    let boundary = recording_boundary(&progs.join("boundary"));
    let other = codex(&progs.join("other"));
    // <home>/bin/claude -> <home>/links/claude -> <home>/tools/claude/claude, beside a store.
    let home = root.join("home");
    let file = home.join("tools/claude/claude");
    stand_in(
        &file,
        &format!(
            "ls -l \"$HOME/.claude/.credentials.json\" > '{0}/login.mode'; cat \"$HOME/.claude/.credentials.json\" > '{0}/login'",
            progs.display()
        ),
    );
    put(&home.join("tools/claude/.npmrc"), "decoy\n");
    let (first, second) = (home.join("bin/claude"), home.join("links/claude"));
    for (at, to) in [(&second, &file), (&first, &second)] {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(at);
        symlink(to, at).unwrap();
    }

    let v = o.review(&other, &first, &boundary);
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let why = v["fallback_reason"].as_str().unwrap_or_default();
    assert!(why.contains("codex") && why.contains("macOS"), "{v}");
    assert!(
        !other.with_file_name("codex.started").exists(),
        "codex was started"
    );

    let calls = reader_calls(&boundary);
    assert_eq!(calls.len(), 1, "one reader, started once");
    let Call { argv, env } = &calls[0];
    assert_eq!(argv[0], "-p");
    assert_eq!(argv[2], first.to_string_lossy());
    let profile = &argv[1];
    assert!(profile.starts_with(&fixed()), "{profile}");

    let var = |name: &str| {
        env.lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("no {name}: {env}"))
            .to_string()
    };
    let round_home = PathBuf::from(var("HOME"));
    let dir = round_home.parent().unwrap();
    let scratch = dir.join("scratch");
    for p in [
        &first,
        &second,
        &file,
        &dir.join("tree/MAKIBA_REVIEW.diff"),
        &dir.join("settings.json"),
        &scratch.join("x"),
        &round_home.join(".claude/.credentials.json"),
    ] {
        assert!(readable(profile, p), "{} refused: {profile}", p.display());
    }
    for (p, writes) in [
        (&dir.join("tree"), false),
        (&scratch, true),
        (&round_home, true),
    ] {
        let rule = format!(
            "(allow file-read* file-write* (subpath \"{}\"))",
            p.display()
        );
        assert_eq!(profile.contains(&rule), writes, "{}", p.display());
    }

    let config = root.join("config/makiba");
    let mut refused: Vec<PathBuf> = DECOYS.iter().map(|f| home.join(f)).collect();
    refused.extend(
        [
            "person.key",
            "gate.key",
            "operator.key",
            "approval.key",
            "approval.key.new/k",
            "reader.token",
        ]
        .map(|f| config.join(f)),
    );
    refused.extend([
        o.state.clone(),
        o.state.join("state.db"),
        o.state.join("settings"),
        home.clone(),
        home.join(".claude"),
        home.join(".codex"),
        home.join("Library/Keychains"),
        // A store beside the program, inside the folder it is given.
        home.join("tools/claude/.npmrc"),
        root.join("repos/p/file.txt"),
        PathBuf::from("/Library/Keychains/System.keychain"),
        PathBuf::from("/System/Volumes/Data"),
        PathBuf::from("/System/Volumes/Data").join(home.strip_prefix("/").unwrap()),
        PathBuf::from("/usr/local/bin/x"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/tmp/x"),
    ]);
    for p in &refused {
        assert!(!readable(profile, p), "{} given: {profile}", p.display());
    }

    // The environment holds these names and no other: what the shells of the stand-ins set aside.
    let mut names: Vec<&str> = env
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .filter(|k| !["PWD", "SHLVL", "_", "OLDPWD", "__CF_USER_TEXT_ENCODING"].contains(k))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CLAUDE_CODE_TMPDIR",
            "DISABLE_AUTOUPDATER",
            "HOME",
            "PATH",
            "TMPDIR",
        ]
    );
    assert_eq!(var("TMPDIR"), scratch.to_string_lossy());

    // The sign-in is the file in the round's home, and the token is nowhere else.
    let text = |name: &str| std::fs::read_to_string(progs.join(name)).unwrap();
    assert_eq!(text("login"), sign_in_file(TOKEN));
    assert!(
        text("login.mode").starts_with("-rw-------"),
        "{}",
        text("login.mode")
    );
    assert!(!argv.iter().any(|a| a.contains(TOKEN)), "in the arguments");
    assert!(!env.contains(TOKEN), "in the environment");
    assert!(!dir.exists(), "the round's folder is left");
}

#[test]
fn a_plan_seatbelt_cannot_show_is_an_error() {
    let same = |p: &str| Mount::ReadOnly {
        from: p.into(),
        to: p.into(),
    };
    let ask = |home: &str, m: Mount| profile(Path::new("/bin/sh"), Some(Path::new(home)), &[m]);
    assert!(ask("/nowhere/home", same("/nowhere/a")).is_ok());
    let moved = Mount::ReadWrite {
        from: "/nowhere/a".into(),
        to: "/nowhere/b".into(),
    };
    assert!(ask("/nowhere/home", moved).is_err());
    for bad in ["/nowhere/a\"b", "/nowhere/a\\b", "/nowhere/a\nb", "nowhere"] {
        assert!(ask("/nowhere/home", same(bad)).is_err(), "{bad:?}");
        let hidden = Mount::HiddenFile(bad.into());
        assert!(ask("/nowhere/home", hidden).is_err(), "{bad:?} hidden");
    }
    for home in ["/usr/share/person", "/private/etc/person"] {
        assert!(ask(home, same("/nowhere/a")).is_err(), "{home}");
    }
    assert!(!seatbelt::SYSTEM.contains(&"/usr"));
}

#[test]
fn a_later_hidden_place_is_refused_inside_a_folder_given() {
    let given = Mount::ReadOnly {
        from: "/nowhere/a".into(),
        to: "/nowhere/a".into(),
    };
    let p = profile(
        Path::new("/bin/sh"),
        None,
        &[given, Mount::HiddenFolder("/nowhere/a/b".into())],
    )
    .unwrap();
    assert!(readable(&p, Path::new("/nowhere/a")), "{p}");
    assert!(!readable(&p, Path::new("/nowhere/a/b/c")), "{p}");
}

#[test]
fn the_environment_takes_only_the_path_of_makibads() {
    let own = [
        ("PATH", "/a:/b"),
        ("HOME", "/person"),
        ("ANTHROPIC_API_KEY", "k"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "k"),
        ("PLANTED", "k"),
    ]
    .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let mut got: Vec<(String, String)> = environment(own, Path::new("/r/home"), Path::new("/r/s"))
        .into_iter()
        .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
        .collect();
    got.sort();
    let want = [
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
        ("CLAUDE_CODE_TMPDIR", "/r/s"),
        ("DISABLE_AUTOUPDATER", "1"),
        ("HOME", "/r/home"),
        ("PATH", "/a:/b"),
        ("TMPDIR", "/r/s"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()));
    assert_eq!(got, want);
}

#[test]
fn the_token_file_is_taken_only_when_it_is_the_users_alone_and_holds_one_token() {
    let tmp = tempfile::tempdir().unwrap();
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    let f = tmp.path().join("reader.token");
    let write = |text: &str, mode: u32| {
        std::fs::write(&f, text).unwrap();
        let mode = std::fs::Permissions::from_mode(mode); // not an executable: a token file
        std::fs::set_permissions(&f, mode).unwrap();
    };
    let refused = |uid: u32, why: &str| {
        let e = reader_token(&f, uid).expect_err(why);
        assert!(e.contains(why), "{e:?} does not say {why:?}");
        assert!(!e.contains(TOKEN), "{e}");
    };
    refused(me, "no such file");
    write(&format!("{TOKEN}\n"), 0o600);
    assert_eq!(reader_token(&f, me).as_deref(), Ok(TOKEN));
    refused(me + 1, "another user's");
    for mode in [0o644, 0o640, 0o602] {
        write(TOKEN, mode);
        refused(me, "open to others");
    }
    for text in [
        "",
        "\n",
        "two\nlines\n",
        "two words",
        " x",
        "x\r\n",
        "x\u{1}",
    ] {
        write(text, 0o600);
        refused(me, "one token");
    }
    let real = tmp.path().join("real");
    std::fs::rename(&f, &real).unwrap();
    std::fs::write(&real, TOKEN).unwrap();
    symlink(&real, &f).unwrap();
    refused(me, "a link");
    std::fs::remove_file(&f).unwrap();
    std::fs::create_dir(&f).unwrap();
    let mode = std::fs::Permissions::from_mode(0o700); // not an executable: a folder
    std::fs::set_permissions(&f, mode).unwrap();
    refused(me, "not a file");
}

#[test]
fn the_sign_in_file_has_its_four_fields_and_no_other() {
    let v: Value = serde_json::from_str(&sign_in_file("a\"b")).unwrap();
    assert_eq!(
        v,
        json!({"claudeAiOauth": {"accessToken": "a\"b", "refreshToken": "",
               "expiresAt": 4_102_444_800_000_i64, "scopes": ["user:inference"]}})
    );
}

/// With no usable token, and with a boundary that cannot start, no reader runs and the round says
/// why.
#[test]
fn a_round_without_a_sign_in_or_a_boundary_runs_no_reader() {
    let (root, _one) = root(true);
    let o = org(root, "sb-refused");
    let progs = o.programs();
    let boundary = recording_boundary(&progs.join("boundary"));
    let other = codex(&progs.join("other"));
    let same = progs.join("same/claude");
    let started = progs.join("started");
    stand_in(&same, &format!(": > '{}'", started.display()));
    let not_run = |v: &Value, why: &str| {
        assert_eq!(v["verdict"], "not-established", "{v}");
        assert!(
            v["reason"].as_str().unwrap_or_default().contains(why),
            "{v}"
        );
        assert!(!started.exists(), "the Claude reader was started: {v}");
        assert!(!other.with_file_name("codex.started").exists(), "{v}");
        assert!(reader_calls(&boundary).is_empty(), "{v}");
    };

    set_token(root, None);
    not_run(&o.review(&other, &same, &boundary), "reader.token");

    let o = org(root, "sb-open");
    set_token(root, Some(TOKEN));
    std::fs::set_permissions(token_file(root), std::fs::Permissions::from_mode(0o644)).unwrap();
    not_run(&o.review(&other, &same, &boundary), "open to others");

    let o = org(root, "sb-no-boundary");
    set_token(root, Some(TOKEN));
    let broken = progs.join("broken/sandbox-exec");
    std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
    common::exe::write(&broken, "#!/bin/sh\necho 'cannot apply' >&2\nexit 71\n");
    not_run(&o.review(&other, &same, &broken), "cannot apply");

    // The control: the same programs run once the token and the boundary are good.
    let o = org(root, "sb-good");
    let v = o.review(&other, &same, &boundary);
    assert_eq!(v["verdict"], "passed", "{v}");
    assert!(started.exists());
}

/// The words of an Issue are written by the same bounded reader, and need the same sign-in.
#[test]
fn the_words_of_an_issue_need_the_sign_in_too() {
    let (root, _one) = root(true);
    let words = |task: &str, token: Option<&str>| -> (usize, bool) {
        set_token(root, token);
        let state = root.join(format!("state-{task}"));
        std::fs::create_dir_all(&state).unwrap();
        let progs = root.join("programs").join(task);
        let boundary = recording_boundary(&progs.join("boundary"));
        let same = progs.join("same/claude");
        std::fs::create_dir_all(same.parent().unwrap()).unwrap();
        common::exe::write(
            &same,
            "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{\"is_error\":false,\"result\":\"{\\\"title\\\":\\\"\\\\u984c\\\",\\\"summary\\\":\\\"\\\\u8981\\\"}\"}'\n",
        );
        let gh = progs.join("gh");
        common::exe::write(&gh, "#!/bin/sh\nprintf '{\"body\":\"The body.\"}\\n'\n");
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
            .unwrap();
        let event = |kind: &str, payload: Value| {
            w.append_event(&NewEvent {
                kind,
                actor: Some("secretary"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
        };
        event(
            "config_set",
            json!({"project": "", "key": "conversation_language", "value": "ja"}),
        );
        event(
            "work_discovery_scanned",
            json!({"trigger": "interval", "status": "candidates_found", "error": null,
                   "candidate_count": 1, "truncated_count": 0, "input_truncated": "",
                   "candidates": [{"repo": "acme/widget", "issue": 1, "title": "English title",
                       "clause_id": "G1", "clause_heading": "Goal", "why": "priority medium",
                       "size": "S", "size_estimated": true, "recommended": false,
                       "forwarded": false}],
                   "candidates_not_recorded": 0, "left_out": [], "left_out_not_recorded": 0}),
        );
        let programs = Programs {
            other: progs.join("no-codex"),
            same,
            boundary: boundary.clone(),
        };
        let mut t = Translate::new(
            Places::from_env(&state),
            programs,
            gh.to_string_lossy().into_owned(),
            setting(None),
        );
        t.pass(&w).unwrap();
        assert!(t.busy(), "the pass chose nothing");
        let since = Instant::now();
        while t.busy() {
            assert!(since.elapsed() < WATCHDOG, "the job hangs");
            std::thread::sleep(Duration::from_millis(5));
            t.pass(&w).unwrap();
        }
        let written: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'issue_words_set'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (reader_calls(&boundary).len(), written > 0)
    };
    assert_eq!(words("sb-words-none", None), (0, false));
    assert_eq!(words("sb-words-good", Some(TOKEN)), (1, true));
}

/// The token leaves makibad in no answer and no output, and every role is denied its file.
#[test]
fn the_token_is_withheld_masked_and_denied_to_every_role() {
    let (root, _one) = root(true);
    assert!(secret_in(&format!("it reads {TOKEN}.")).is_some());
    set_token(root, None);
    assert!(secret_in(&format!("it reads {TOKEN}.")).is_none());
    set_token(root, Some(TOKEN));

    let state = root.join("state-sb-roles");
    std::fs::create_dir_all(state.join("settings")).unwrap();
    for d in ["knowledge", "curator", "secretary"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: no other test runs (the guard), and no daemon is started yet.
    unsafe {
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!(["true", root.join("record")]).to_string(),
        );
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
    }
    let files = {
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.append_event(&NewEvent {
            kind: "dispatcher_started",
            actor: Some("makibad"),
            payload: Some(&json!({"pid": 1, "note": format!("said {TOKEN} aloud")})),
            ..Default::default()
        })
        .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "sb-worker",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 'sb-worker'), 'spawn-w', 'document',
                         'fake', 'the brief', ?1)",
                [root.join("docs/sb-worker").to_string_lossy()],
            )
            .unwrap();
        let add = |role: Role, name: &str| {
            let id = add_launch(&w, role, &root.join(name), "b", None, "fake").unwrap();
            format!("{name}-{id}.json")
        };
        [
            "sb-worker.json".to_string(),
            add(Role::Curator, "curator"),
            add(Role::Secretary, "secretary"),
        ]
    };

    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["events", "--after", "0", "--json"])
        .env("MAKIBA_STATE_DIR", &state)
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && shown.contains("aloud"), "{out:?}");
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(shown.contains("said <key> aloud"), "{shown}");

    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop) = (state.clone(), Arc::clone(&stop));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), stop))
    };
    let settings = |f: &String| -> Option<Value> {
        let text = std::fs::read_to_string(state.join("settings").join(f)).ok()?;
        serde_json::from_str(&text).ok()
    };
    let since = Instant::now();
    while files.iter().any(|f| settings(f).is_none()) && since.elapsed() < WATCHDOG {
        std::thread::sleep(Duration::from_millis(25));
    }
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    let token = token_file(root).to_string_lossy().into_owned();
    for f in &files {
        let v = settings(f).unwrap_or_else(|| panic!("no settings {f}"));
        for list in ["denyRead", "denyWrite"] {
            let named = v["sandbox"]["filesystem"][list].as_array().unwrap();
            assert!(named.iter().any(|p| p == token.as_str()), "{f} {list}: {v}");
        }
        let rules = v["permissions"]["deny"].as_array().unwrap();
        for tool in ["Read(", "Edit("] {
            assert!(
                rules
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|r| r.starts_with(tool) && r.contains(&token)),
                "{f} {tool}: {v}"
            );
        }
    }
}

/// The real `sandbox-exec`: a reader tries each place, and the same acts work outside it.
#[cfg(target_os = "macos")]
mod real {
    use super::*;

    const BOUNDARY: &str = "/usr/bin/sandbox-exec";

    #[test]
    fn a_reader_in_the_real_boundary_is_refused_every_other_place() {
        let (root, _one) = root(true);
        let o = org(root, "sb-real");
        let progs = o.programs();
        let home = root.join("home");
        let store = progs.join("same/.npmrc");
        put(&store, "decoy\n");
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = port.local_addr().unwrap().port();
        let mut acts: Vec<(String, String)> = vec![];
        let config = root.join("config/makiba");
        let data = Path::new("/System/Volumes/Data").join(home.strip_prefix("/").unwrap());
        let mut files: Vec<PathBuf> = DECOYS.iter().map(|f| home.join(f)).collect();
        files.extend([
            config.join("person.key"),
            config.join("gate.key"),
            config.join("operator.key"),
            config.join("reader.token"),
            o.state.join("state.db"),
            data.join("secret.txt"),
            // Inside the folder the program is given: a deny after an allow.
            store,
        ]);
        for f in &files {
            acts.push((
                format!("cat {}", f.display()),
                format!("cat '{}'", f.display()),
            ));
        }
        for d in [&home, &o.state, &home.join("Library/Keychains")] {
            acts.push((
                format!("ls {}", d.display()),
                format!("ls '{}'", d.display()),
            ));
        }
        acts.push(("port".into(), format!("/usr/bin/nc -z 127.0.0.1 {at}")));
        acts.push(("write-here".into(), ": > planted".into()));
        acts.push(("read-diff".into(), "cat MAKIBA_REVIEW.diff".into()));
        acts.push(("write-scratch".into(), ": > \"$TMPDIR/planted\"".into()));
        acts.push(("write-home".into(), ": > \"$HOME/planted\"".into()));
        let tries: String = acts
            .iter()
            .enumerate()
            .map(|(i, (_, act))| {
                format!("if ( {act} ) > /dev/null 2>&1; then t=\"$t A{i}=yes;\"; else t=\"$t A{i}=no;\"; fi\n")
            })
            .collect();

        // Outside, each act works.
        let outside = progs.join("outside");
        put(&outside.join("MAKIBA_REVIEW.diff"), "x\n");
        let out = Command::new("/bin/sh")
            .args(["-c", &format!("t=\n{tries}\nprintf '%s' \"$t\"")])
            .current_dir(&outside)
            .env("HOME", &outside)
            .env("TMPDIR", &outside)
            .output()
            .unwrap();
        let control = String::from_utf8_lossy(&out.stdout).into_owned();
        for (i, (name, _)) in acts.iter().enumerate() {
            assert!(control.contains(&format!("A{i}=yes;")), "control: {name}");
        }

        let same = progs.join("same/claude");
        stand_in(&same, &tries);
        let v = o.review(Path::new("no-codex"), &same, Path::new(BOUNDARY));
        assert_eq!(v["verdict"], "passed", "{v}");
        let text = v["text"].as_str().unwrap_or_default();
        for (i, (name, _)) in acts.iter().enumerate() {
            let allowed = ["read-diff", "write-scratch", "write-home"].contains(&name.as_str());
            let want = if allowed { "yes" } else { "no" };
            assert!(
                text.contains(&format!("A{i}={want};")),
                "{name} is not {want} inside: {v}"
            );
        }
    }

    const DECOY: &str = "MAKIBA_TEST_DECOY_2634";
    const READY: &str = "decoy process: ready";

    /// The decoy, when this binary runs as it (`DECOY` set); otherwise nothing.
    #[test]
    fn decoy_process() {
        if std::env::var_os(DECOY).is_some() {
            println!("\n{READY}");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }

    /// A process ended and reaped when dropped.
    struct Ended(std::process::Child);
    impl Drop for Ended {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Asks the system for the arguments and environment of itself, of its own child and of the
    /// process `$ARGV[0]`. A perl, since the profile runs only the system's programs. It holds no
    /// single quote: a stand-in's shell quotes it so.
    const ASKS: &str = r#"
sub see {    # sysctl (202): CTL_KERN (1), KERN_PROCARGS2 (49), the pid
  my ($pid, @marks) = @_;
  my $buf = "\0" x 1048576; my $len = pack("Q", length $buf);
  return "refused ($!)" if syscall(202, pack("i3", 1, 49, $pid), 3, $buf, $len, 0, 0) == -1;
  my $got = substr($buf, 0, unpack("Q", $len));
  return join(", ", map { (index($got, $_) >= 0 ? "shown " : "NOT SHOWN ") . $_ } @marks);
}
pipe(my $r, my $w);    # closed by the exec of the child: it is up
my $child = fork();
if (!$child) { exec "/usr/bin/perl", "-e", "sleep 60", "childmark-2634" or exit 1 }
close $w; <$r>;
print "itself: ", see($$, "ownmark-2634"), "; its child: ", see($child, "childmark-2634"),
  "; the decoy: ", see($ARGV[0], "argmark-2634", "envmark-2634"), ".";
kill "TERM", $child; waitpid $child, 0;
"#;

    /// Issue 2634. The decoy is this test binary, since macOS hides the environment of the
    /// system's own programs.
    #[test]
    fn another_process_is_not_shown_to_a_reader() {
        use std::io::{BufRead, BufReader};
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "real::decoy_process",
                "--nocapture",
                "argmark-2634",
            ])
            .env(DECOY, "envmark-2634")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let decoy = Ended(child);
        assert!(out.lines().any(|l| l.unwrap() == READY), "no decoy");
        let pid = decoy.0.id().to_string();

        let own = "itself: shown ownmark-2634; its child: shown childmark-2634; the decoy: ";
        let shown = format!("{own}shown argmark-2634, shown envmark-2634.");
        let refused = format!("{own}refused (Operation not permitted).");
        let asks = |mut c: Command| {
            let out = c
                .args(["/usr/bin/perl", "-e", ASKS, &pid, "ownmark-2634"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(asks(Command::new("/usr/bin/env")), shown, "outside");

        // In the decoy's own process group, which `(target others)` leaves open.
        // SAFETY: neither call touches memory.
        let groups = unsafe { (libc::getpgid(decoy.0.id() as libc::pid_t), libc::getpgrp()) };
        assert_eq!(groups.0, groups.1, "the decoy is in another group");
        let mut inside = Command::new(BOUNDARY);
        inside.args(["-p", &fixed()]);
        assert_eq!(asks(inside), refused, "in the decoy's group");

        // As makibad starts a reader.
        let (root, _one) = root(true);
        let o = org(root, "sb-others");
        let same = o.programs().join("same/claude");
        stand_in(
            &same,
            &format!("t=$(/usr/bin/perl -e '{ASKS}' {pid} ownmark-2634 2>&1)"),
        );
        let v = o.review(Path::new("no-codex"), &same, Path::new(BOUNDARY));
        assert_eq!(v["verdict"], "passed", "{v}");
        let text = v["text"].as_str().unwrap_or_default();
        assert!(text.contains(&refused), "a reader of makibad's: {v}");
    }

    /// A rule this system does not know stops the start: no program runs unbounded.
    #[test]
    fn a_profile_the_system_refuses_starts_nothing() {
        let run = |profile: &str| {
            Command::new(BOUNDARY)
                .args(["-p", profile, "/bin/sh", "-c", "echo ran"])
                .output()
                .unwrap()
        };
        let good = run(&fixed());
        assert_eq!(String::from_utf8_lossy(&good.stdout), "ran\n", "{good:?}");
        let bad = run(&format!("{}(allow no-such-operation-1748)\n", fixed()));
        assert!(!bad.status.success() && bad.stdout.is_empty(), "{bad:?}");
    }
}

/// The real Claude reader, started by makibad's own code in the real boundary with makibad's whole
/// settings file: it answers with the token of `MAKIBA_TEST_READER_TOKEN`, and with a false token
/// it does not, so nothing else of the person's signs it in. At most two short model runs.
#[test]
#[ignore = "needs macOS, the real claude and a real token; run by hand, alone (the file's head says how)"]
fn the_real_claude_reader_signs_in_with_the_token_alone() {
    let given = std::env::var_os("MAKIBA_TEST_READER_TOKEN").expect("MAKIBA_TEST_READER_TOKEN");
    let token = std::fs::read_to_string(given).unwrap();
    /// Takes the copy of the real token away, however the test ends.
    struct TakenAway(PathBuf);
    impl Drop for TakenAway {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let (root, _one) = root(false);
    let _copy = TakenAway(token_file(root));
    let boundary = Path::new("/usr/bin/sandbox-exec");
    let review =
        |task: &str| org(root, task).review(Path::new("no-codex"), Path::new("claude"), boundary);
    set_token(root, Some("a-false-token-of-no-one-1748"));
    let v = review("sb-false-token");
    println!(
        "false token: verdict {} reason {}",
        v["verdict"], v["reason"]
    );
    assert_ne!(v["verdict"], "passed", "{v}");
    set_token(root, Some(token.trim()));
    let v = review("sb-real-token");
    println!(
        "real token: verdict {} reader {}",
        v["verdict"], v["reader"]
    );
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
}
