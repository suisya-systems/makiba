//! Issue 1596: the first registration of a repository whose workflows only publish puts in its
//! notice the words the secretary tells the person, judged as the merge gate and `setup` judge it,
//! unless `setup` has told them. A `setup` that could not read a workflow has told nothing.
//!
//! The registration is `makibad`'s, a child process on the stand-in base, whose repositories are
//! bare ones that `MAKIBA_GIT_URL` points at; the test waits for the rows of its `project`
//! commands, and the time limit only stops a hang. `setup` runs in this process: the door with the
//! person's key. `gh` is a stand-in script that answers each `api` path from a file, and 404
//! without one.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const EN: &str = "makiba found only automation that starts once a change is in. So a change that leaves it as it is, and that nothing else checks, waits for your yes, and a yes also says the automation only publishes. A second reader reads each change to code; a change to documents only need not be read. A code change no reader passed comes to you with a warning, or under the merge mode acceptance you merge it on GitHub yourself. You can ask makiba to add CI.";
const JA: &str = "\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{3067}\u{898b}\u{3064}\u{304b}\u{3063}\u{305f}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{3001}\u{5909}\u{66f4}\u{3092}\u{53d6}\u{308a}\u{8fbc}\u{3093}\u{3060}\u{5f8c}\u{306b}\u{52d5}\u{304f}\u{3082}\u{306e}\u{3060}\u{3051}\u{3067}\u{3057}\u{305f}\u{3002}\u{307b}\u{304b}\u{306b}\u{78ba}\u{8a8d}\u{3059}\u{308b}\u{3082}\u{306e}\u{304c}\u{306a}\u{3044}\u{9593}\u{306f}\u{3001}\u{5909}\u{66f4}\u{306f}\u{6bce}\u{56de}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{3066}\u{304b}\u{3089}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{308b}\u{3068}\u{3001}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{516c}\u{958b}\u{3060}\u{3051}\u{3092}\u{884c}\u{3046}\u{3068}\u{8a8d}\u{3081}\u{305f}\u{3053}\u{3068}\u{306b}\u{3082}\u{306a}\u{308a}\u{307e}\u{3059}\u{3002}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{5225}\u{306e} AI \u{304c}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{3059}\u{304c}\u{3001}\u{6587}\u{66f8}\u{3060}\u{3051}\u{306e}\u{5909}\u{66f4}\u{306b}\u{306f}\u{3001}\u{3053}\u{306e}\u{78ba}\u{8a8d}\u{306f}\u{5fc5}\u{9808}\u{3067}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{78ba}\u{8a8d}\u{3092}\u{901a}\u{3063}\u{3066}\u{3044}\u{306a}\u{3044}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{3001}\u{8b66}\u{544a}\u{3092}\u{4ed8}\u{3051}\u{3066}\u{3042}\u{306a}\u{305f}\u{306b}\u{5c4a}\u{304d}\u{307e}\u{3059}\u{3002}\u{30de}\u{30fc}\u{30b8}\u{627f}\u{8a8d}\u{30e2}\u{30fc}\u{30c9}\u{304c} acceptance \u{306a}\u{3089}\u{3001}GitHub \u{3067}\u{3042}\u{306a}\u{305f}\u{304c}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{3092}\u{66f8}\u{304d}\u{63db}\u{3048}\u{308b}\u{5909}\u{66f4}\u{306f}\u{3001}\u{3053}\u{306e}\u{65b9}\u{6cd5}\u{3067}\u{306f}\u{53d6}\u{308a}\u{8fbc}\u{3081}\u{307e}\u{305b}\u{3093}\u{3002}CI \u{306e}\u{8ffd}\u{52a0}\u{306f} makiba \u{306b}\u{983c}\u{3081}\u{307e}\u{3059}\u{3002}";
/// How the notice hands the secretary any words for the person.
const TELL: &str = "Tell the person once";

const DEPLOY: &str = ".github/workflows/deploy.yml";
const PUBLISHES: &str = "name: deploy\non:\n  push:\n    branches: [main]\n  workflow_dispatch:\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n";
const CHECKS: &str = "name: ci\non:\n  pull_request:\njobs:\n  test:\n    runs-on: ubuntu-latest\n";
/// Accepted only if the text is trimmed before it is judged.
const INDENTED: &str = "  on:\n  push:\n    branches: [main]\n";

/// A stand-in `gh` in `folder`, answering `api <path>` from a file of `folder/answers`.
fn stand_in_gh(folder: &Path) -> (PathBuf, PathBuf) {
    let answers = folder.join("answers");
    std::fs::create_dir(&answers).unwrap();
    let gh = folder.join("gh");
    let script = format!(
        "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f.err\" ]; then cat \"$f.err\" >&2; exit 1; fi\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
        answers = answers.display()
    );
    common::exe::write(&gh, script);
    (gh, answers)
}

/// No ruleset and no branch protection on main of `acme/<name>`.
fn unprotected(answers: &Path, name: &str) {
    std::fs::write(
        answers.join(format!("repos_acme_{name}_rules_branches_main")),
        "[]\n",
    )
    .unwrap();
    std::fs::write(
        answers.join(format!(
            "repos_acme_{name}_branches_main_protection_required_status_checks.err"
        )),
        "gh: Branch not protected (HTTP 404)\n",
    )
    .unwrap();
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

/// The bare repository `acme/<name>` under `root/remote` with `files` on main; `link`, when
/// given, is a symlink to the first file.
fn remote(root: &Path, name: &str, files: &[(&str, &str)], link: Option<&str>) {
    let work = root.join(format!("work-{name}"));
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    for (path, text) in files {
        std::fs::create_dir_all(work.join(path).parent().unwrap()).unwrap();
        std::fs::write(work.join(path), text).unwrap();
        git(&work, &["add", path]);
    }
    if let Some(link) = link {
        std::fs::create_dir_all(work.join(link).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(work.join(files[0].0), work.join(link)).unwrap();
        git(&work, &["add", link]);
    }
    git(&work, &["commit", "-q", "-m", "one"]);
    let bare = root.join(format!("remote/acme/{name}.git"));
    git(
        root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
}

/// The person's `project` commands, recorded while `makibad` does not run, with a key of this
/// moment (a start of `makibad` replaces the person key).
fn ask(root: &Path, requests: &[Value]) {
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    for args in requests {
        let r = door.handle(Some(&person), "project", args.clone(), None, false);
        assert!(r.is_ok(), "project {args}: {r:?}");
    }
}

/// Run `makibad` until no `project` command is left to carry out, then stop it.
fn carry_out(root: &Path, gh: &Path) {
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.env("HOME", root.join("home"))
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
        .env(
            "MAKIBA_GIT_URL",
            format!("file://{}", root.join("remote").display()),
        )
        .env("MAKIBA_GH", gh)
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_BASE", "stub");
    for v in [
        "MAKIBA_FAKE_AGENT",
        "MAKIBA_LAUNCH_AGENT",
        "MAKIBA_SECRETARY",
        "MAKIBA_SECRETARY_REMOTE_CONTROL",
    ] {
        c.env_remove(v);
    }
    let mut daemon = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let db = Connection::open_with_flags(
        root.join("state/state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(120);
    let left = loop {
        let left: i64 = db
            .query_row(
                "SELECT count(*) FROM commands WHERE verb = 'project' AND status = 'accepted'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        let ended = daemon.try_wait().unwrap().is_some();
        if left == 0 || ended || Instant::now() >= until {
            break left;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = daemon.kill();
    let _ = daemon.wait();
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(left, 0, "the fetches did not finish: {said}");
}

/// The notices of the registration of `slug`, oldest first.
fn notices(root: &Path, slug: &str) -> Vec<String> {
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let mut st = w
        .conn()
        .prepare("SELECT body FROM messages WHERE body LIKE ?1 ORDER BY id")
        .unwrap();
    st.query_map([format!("Project {slug} (%")], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn the_first_registration_of_a_publishing_repository_hands_over_the_words_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "home", "remote/acme"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let ghdir = common::exe::private_folder("registration-publish-gh");
    let (gh, answers) = stand_in_gh(ghdir.path());

    let deploy: &[(&str, &str)] = &[(DEPLOY, PUBLISHES)];
    remote(&root, "pub", deploy, None);
    remote(&root, "told", deploy, None);
    remote(&root, "checks", &[(DEPLOY, CHECKS)], None);
    let mixed = [(DEPLOY, PUBLISHES), (".github/workflows/ci.yml", CHECKS)];
    remote(&root, "mixed", &mixed, None);
    let extra = [
        (DEPLOY, PUBLISHES),
        (".github/workflows/README.md", PUBLISHES),
    ];
    remote(&root, "extra", &extra, None);
    remote(&root, "linked", &[("deploy.yml", PUBLISHES)], Some(DEPLOY));
    let beside = [(DEPLOY, PUBLISHES), (".gitlab-ci.yml", "test: {}\n")];
    remote(&root, "beside", &beside, None);
    remote(&root, "indented", &[(DEPLOY, INDENTED)], None);
    remote(&root, "protected", deploy, None);
    remote(&root, "ruled", deploy, None);
    let silent = [
        "told",
        "checks",
        "mixed",
        "extra",
        "linked",
        "beside",
        "indented",
        "protected",
        "ruled",
    ];
    for name in silent.iter().chain(&["pub"]) {
        unprotected(&answers, name);
    }
    // A required check, in the branch protection and in a ruleset.
    let protection = "repos_acme_protected_branches_main_protection_required_status_checks";
    std::fs::remove_file(answers.join(format!("{protection}.err"))).unwrap();
    std::fs::write(answers.join(protection), r#"{"contexts": ["tests"]}"#).unwrap();
    std::fs::write(
        answers.join("repos_acme_ruled_rules_branches_main"),
        r#"[{"type": "required_status_checks", "parameters": {"required_status_checks": [{"context": "tests"}]}}]"#,
    )
    .unwrap();

    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let args = json!({"action": "set", "key": "conversation_language", "value": "ja"});
    let r = door.handle(Some(&person), "config", args, None, false);
    assert!(r.is_ok(), "config set: {r:?}");
    drop(door);

    let requests: Vec<Value> = ["pub"]
        .iter()
        .chain(&silent)
        .map(|n| {
            let mut args = json!({"slug": n, "repo": format!("acme/{n}")});
            if *n == "told" {
                args["ci_reported"] = json!(true);
            }
            args
        })
        .collect();
    ask(&root, &requests);
    carry_out(&root, &gh);

    let all = notices(&root, "pub");
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].contains("is cloned"), "{all:?}");
    assert_eq!(all[0].matches(JA).count(), 1, "{all:?}");
    assert_eq!(all[0].matches(TELL).count(), 1, "{all:?}");
    assert!(!all[0].contains(EN), "{all:?}");
    for slug in silent {
        let all = notices(&root, slug);
        assert_eq!(all.len(), 1, "{slug}: {all:?}");
        assert!(all[0].contains("is cloned"), "{slug}: {all:?}");
        assert!(!all[0].contains(TELL), "{slug}: {all:?}");
    }

    // Fetched again, it is not the first registration.
    ask(&root, &[json!({"slug": "pub", "repo": "acme/pub"})]);
    carry_out(&root, &gh);
    let all = notices(&root, "pub");
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all[1].contains("is fetched"), "{all:?}");
    assert!(!all[1].contains(TELL), "{all:?}");
}

/// The goals folder of every `setup`.
fn goals() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before this file's `setup` reads it.
        unsafe { std::env::set_var("MAKIBA_GOALS_DIR", dir.path()) };
        dir
    });
}

/// `makiba setup acme/shop`, answered yes, of a repository with the one workflow, whose content
/// GitHub answers with `content` or not at all. Whether the `project` it applied says that the
/// person has been told.
fn setup_told(content: Option<&str>) -> bool {
    goals();
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("registration-publish-setup-gh");
    let (gh, answers) = stand_in_gh(ghdir.path());
    unprotected(&answers, "shop");
    let answer = |name: &str, body: &str| std::fs::write(answers.join(name), body).unwrap();
    answer("repos_acme_shop", r#"{"default_branch": "main"}"#);
    let tree = json!([{"path": DEPLOY, "type": "blob", "mode": "100644", "sha": "b10b"}]);
    answer(
        "repos_acme_shop_git_trees_main_recursive_1",
        &json!({"truncated": false, "tree": tree}).to_string(),
    );
    if let Some(c) = content {
        answer("repos_acme_shop_git_blobs_b10b", c);
    }
    let mut call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut input = std::io::Cursor::new(b"y\n".to_vec());
    let mut out = Vec::new();
    let gh = gh.display().to_string();
    let r = setup::run("acme/shop", None, &gh, &mut call, &mut input, &mut out);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    let db = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let (applied, told): (i64, i64) = db
        .conn()
        .query_row(
            "SELECT count(*), count(*) FILTER (WHERE json_extract(args_json, '$.ci_reported') = 1)
             FROM commands WHERE verb = 'project'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(applied, 1, "{out}");
    told == 1
}

#[test]
fn setup_that_could_not_read_a_workflow_has_not_told_the_person() {
    assert!(setup_told(Some(PUBLISHES)));
    assert!(setup_told(Some(CHECKS)));
    assert!(!setup_told(None));
}
