//! Issue 2745: a project whose workers cannot fetch its language's packages is told so once, at
//! the registration.
//!
//! `makiba daemon` runs as a child process on the stand-in base. The repositories are bare ones
//! under a scratch folder that `MAKIBA_GIT_URL` points at, so nothing reaches the network. The
//! settings are written before `makibad` starts; while it runs, this test only calls the agents'
//! port and reads `state.db` read-only, waiting on the rows `makibad` wrote.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The port `makibad`'s standard error says its agents' door listens on. The cap only stops a
/// hang.
fn door_port(log: &Path, child: &mut Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .lines()
            .find_map(|l| l.strip_prefix(SAID))
            .and_then(|p| p.trim().parse().ok())
        {
            return port;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) without naming its port: {text}");
        }
        assert!(
            Instant::now() < until,
            "watchdog: makibad never named its port: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The repositories of `acme`, each with its files.
const REPOS: &[(&str, &[(&str, &str)])] = &[
    (
        "locked",
        &[
            ("pyproject.toml", "[project]\nname = \"a\"\n"),
            (
                "uv.lock",
                "[[package]]\nname = \"b\"\nsource = { registry = \"https://pypi.org/simple\" }\n",
            ),
        ],
    ),
    (
        "mirrored",
        &[(
            "requirements.txt",
            "--index-url https://mirror.example.com/simple\nrequests\n",
        )],
    ),
    ("plain", &[("app.py", "print(1)\n")]),
    ("bare", &[("README", "one\n")]),
    (
        "mixed",
        &[("Cargo.toml", "[package]\n"), ("app.py", "print(1)\n")],
    ),
    ("yarny", &[("package.json", "{}\n"), ("yarn.lock", "\n")]),
];

struct Org {
    root: PathBuf,
    port: u16,
    secretary: String,
    daemon: Child,
    _tmp: tempfile::TempDir,
}

impl Drop for Org {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

impl Org {
    /// The repositories of [`REPOS`], the person's `settings` (key, project, value) after the
    /// allowed owner `acme`, and a running `makibad`.
    fn start(settings: &[(&str, Option<&str>, &str)]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "bin", "home", "remote/acme"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        common::exe::write(&root.join("bin/claude"), "#!/bin/sh\nexit 1\n");
        let path = std::env::join_paths(std::iter::once(root.join("bin")).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .unwrap();
        for (name, files) in REPOS {
            let work = root.join("work").join(name);
            std::fs::create_dir_all(&work).unwrap();
            git(&work, &["init", "-q", "-b", "main"]);
            for (file, text) in *files {
                std::fs::write(work.join(file), text).unwrap();
            }
            git(&work, &["add", "."]);
            git(&work, &["commit", "-q", "-m", "one"]);
            let bare = root.join(format!("remote/acme/{name}.git"));
            let bare = bare.to_str().unwrap();
            git(&root, &["init", "-q", "--bare", "-b", "main", bare]);
            git(&work, &["push", "-q", bare, "main"]);
        }

        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let owners = [("allowed_repo_owners", None, "acme")];
        for (key, project, value) in owners.iter().chain(settings) {
            let mut set = json!({"action": "set", "key": key, "value": value});
            if let Some(p) = project {
                set["project"] = json!(p);
            }
            let r = door.handle(Some(&person), "config", set, None, false);
            assert!(r.is_ok(), "config set {key}: {r:?}");
        }
        drop(door);

        let mut c = makibad::daemon(&root);
        c.env("PATH", &path)
            .env("HOME", root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_SHARE_DIR", root.join("share"))
            .env("MAKIBA_PERSON_KEY", root.join("elsewhere/person.key"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"))
            .env(
                "MAKIBA_GIT_URL",
                format!("file://{}", root.join("remote").display()),
            )
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_BASE", "stub");
        for v in [
            "MAKIBA_FAKE_AGENT",
            "MAKIBA_LAUNCH_AGENT",
            "MAKIBA_SECRETARY",
            "MAKIBA_SECRETARY_REMOTE_CONTROL",
            "MAKIBA_GH",
        ] {
            c.env_remove(v);
        }
        let log = root.join("makibad.stderr");
        let daemon = c
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        // The org owns makibad before the wait, so a failed start still stops it.
        let mut org = Org {
            root,
            port: 0,
            secretary,
            daemon,
            _tmp: tmp,
        };
        org.port = door_port(&log, &mut org.daemon);
        org
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.root.join("state/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The secretary's `project` of `acme/<repo>` as `slug`; waits until `makibad` finished it
    /// and returns the notice it wrote to the secretary with that.
    fn register(&self, slug: &str, repo: &str, groups: &[&str]) -> String {
        let last = |sql: &str| -> i64 { self.db().query_row(sql, [], |r| r.get(0)).unwrap() };
        let before = last("SELECT COALESCE(MAX(id), 0) FROM commands");
        let said = last("SELECT COALESCE(MAX(rowid), 0) FROM messages");
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "project", "arguments":
                {"slug": slug, "repo": format!("acme/{repo}"), "groups": groups}}})
        .to_string();
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.secretary,
            body.len()
        )
        .unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let reply: Value = serde_json::from_str(all.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_ne!(reply["result"]["isError"], json!(true), "{reply}");

        let until = Instant::now() + Duration::from_secs(120);
        loop {
            let status: Option<String> = self
                .db()
                .query_row(
                    "SELECT status FROM commands WHERE verb = 'project' AND id > ?1
                       AND status IN ('done', 'failed')",
                    [before],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            if let Some(status) = status {
                assert_eq!(status, "done", "{slug}");
                return self
                    .db()
                    .query_row(
                        "SELECT body FROM messages WHERE rowid > ?1 AND recipient = 'secretary'
                           AND instr(body, 'Project ' || ?2 || ' (') = 1",
                        rusqlite::params![said, slug],
                        |r| r.get(0),
                    )
                    .unwrap();
            }
            assert!(Instant::now() < until, "project {slug} did not finish");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

const PYPI: &str = "python: pypi.org, files.pythonhosted.org";

fn command(slug: &str, hosts: &str) -> String {
    format!("makiba config set network_hosts --project {slug} '{hosts}'")
}

#[test]
fn a_registration_without_setup_says_that_the_packages_cannot_be_fetched() {
    let org = Org::start(&[]);
    // Whatever the repository's lockfile says, and with none.
    for slug in ["locked", "mirrored", "plain"] {
        let body = org.register(slug, slug, &[]);
        for part in [
            "Tell the person once, in these words:",
            PYPI,
            &command(slug, "pypi.org,files.pythonhosted.org"),
            "Tools installed on this machine beforehand work without this",
            "You may dispatch into it.",
        ] {
            assert!(body.contains(part), "{slug}: missing {part:?} in {body}");
        }
    }
    // Once: not again when it is fetched.
    let body = org.register("locked", "locked", &[]);
    assert!(!body.contains("network_hosts"), "{body}");
    // A group named at the registration, in a repository whose files show none.
    let body = org.register("named", "bare", &["python"]);
    assert!(body.contains(PYPI), "{body}");
    // Every language group, each with its own hosts; a node package manager's host, not npm's.
    let body = org.register("yarny", "yarny", &[]);
    assert!(body.contains("yarn: registry.yarnpkg.com"), "{body}");
    assert!(!body.contains("registry.npmjs.org"), "{body}");
    // No group, no word.
    let body = org.register("bare", "bare", &[]);
    assert!(!body.contains("network_hosts"), "{body}");
}

#[test]
fn a_listed_host_of_the_language_stops_the_word_and_the_command_drops_nothing() {
    let org = Org::start(&[
        ("network_hosts", Some("listed"), "pypi.org"),
        ("network_hosts", Some("wild"), "*.pythonhosted.org"),
        ("network_hosts", Some("mixed"), "index.crates.io"),
    ]);
    for slug in ["listed", "wild"] {
        let body = org.register(slug, "locked", &[]);
        assert!(!body.contains("network_hosts"), "{slug}: {body}");
    }
    let body = org.register("mixed", "mixed", &[]);
    assert!(body.contains(PYPI), "{body}");
    assert!(!body.contains("rust:"), "{body}");
    let wanted = command("mixed", "index.crates.io,pypi.org,files.pythonhosted.org");
    assert!(body.contains(&wanted), "{body}");
}

#[test]
fn the_word_comes_in_the_persons_language() {
    let org = Org::start(&[("conversation_language", None, "ja")]);
    let body = org.register("plain", "plain", &[]);
    for part in [
        // "The workers of project plain may not be able to fetch packages."
        "\u{30d7}\u{30ed}\u{30b8}\u{30a7}\u{30af}\u{30c8} plain \u{306e}\u{30ef}\u{30fc}\u{30ab}\u{30fc}\u{306f}\u{3001}\u{30d1}\u{30c3}\u{30b1}\u{30fc}\u{30b8}\u{3092}\u{53d6}\u{5f97}\u{3067}\u{304d}\u{306a}\u{3044}\u{53ef}\u{80fd}\u{6027}\u{304c}\u{3042}\u{308a}\u{307e}\u{3059}\u{3002}",
        PYPI,
        &command("plain", "pypi.org,files.pythonhosted.org"),
    ] {
        assert!(body.contains(part), "missing {part:?} in {body}");
    }
}
