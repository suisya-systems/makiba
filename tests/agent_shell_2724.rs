//! Issue 2724: on macOS every shell command, hook and connector of an agent starts through a small
//! makiba program that gives up the connection to `launchd` and then runs it.
//!
//! - The settings of the three roles name the program: when a launch is prepared, and at its start,
//!   so that one an older makibad prepared is held too. Elsewhere nothing changes.
//! - The program runs nothing where the connection cannot be given up, and says why.
//! - Only a link to makibad's own program is right at its path, at a launch and while agents run.
//! - A prefix of the person's own is named, and a managed one, which outranks makiba's, refuses the
//!   launch.
//! - What fails without the connection is said where a person on macOS reads it.
//!
//! The system is handed in, so all but the last test run on Linux, where the program can give
//! nothing up. The last one runs on macOS alone. No test runs `claude`.

mod common;

use makiba::agents::agent_shell::{self, AgentShell, NAME, PREFIX};
use makiba::agents::{Role as AgentRole, rules_for};
use makiba::base::BaseDenies;
use makiba::base::stub::Stub;
use makiba::daemon::dispatch::Dispatch;
use makiba::daemon::door::issue_key;
use makiba::daemon::hooks_program::{HooksProgram, RULE};
use makiba::daemon::launch::{Launch, add_launch};
use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::doctor::mac_agent_shell;
use makiba::spec::Role;
use makiba::words::Words;
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The words of `ssh` and of the account lookups, in each text that names the price.
const PRICE: [&str; 3] = ["ssh", "Python", "pwd"];

/// This process's home and share folder, set once, before a test reads them.
fn process() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        // Git's identity is read when the curator's private strings are derived.
        std::fs::write(
            root.join("home/.gitconfig"),
            "[user]\n\tname = Somebody Else\n\temail = somebody@example.com\n",
        )
        .unwrap();
        // SAFETY: every test calls this first, before it starts a thread.
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
            std::env::remove_var("CLAUDE_CONFIG_DIR");
            std::env::remove_var(PREFIX);
        }
        root
    })
}

/// A folder of a test's own, with a ledger, a program that stands for makibad's own and a link's
/// place.
struct Scene {
    root: PathBuf,
    w: StateWriter,
    own: PathBuf,
    link: PathBuf,
    _tmp: tempfile::TempDir,
}

fn scene() -> Scene {
    process();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state/settings", "share", "bin", "managed", "work"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let own = root.join("bin/makiba");
    common::exe::write(&own, "#!/bin/sh\nexit 0\n");
    Scene {
        w: StateWriter::open(&root.join("state/state.db")).unwrap(),
        link: root.join("share").join(NAME),
        own,
        root,
        _tmp: tmp,
    }
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn page(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

/// A program at `path` that runs the command it is given, its connection kept, as the person's
/// own might.
fn runs_anything(path: &Path) -> String {
    let text = "#!/bin/sh\nexec /bin/sh -c \"$1\"\n".to_string();
    common::exe::write(path, &text);
    text
}

impl Scene {
    fn shell(&self) -> AgentShell {
        AgentShell::of(
            self.link.clone(),
            Some(self.own.clone()),
            self.root.join("managed"),
        )
    }

    /// A launch of `role` at `settings_ready` whose settings name no prefix, as an older makibad
    /// left it: its spawn id and its settings file.
    fn older(&self, role: Role, agent: &str) -> (String, PathBuf) {
        let settings = self.root.join("state/settings");
        let work = self.root.join("work");
        let (spawn, file) = if role == Role::Worker {
            self.w
                .upsert_run(&RunUpsert {
                    task_id: "t1",
                    project_slug: "p",
                    status: Some("queued"),
                    ..Default::default()
                })
                .unwrap();
            self.w
                .conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree)
                     VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 's-t1', ?1, 'b', ?2)",
                    [agent, &*work.to_string_lossy()],
                )
                .unwrap();
            ("s-t1".to_string(), settings.join("t1.json"))
        } else {
            let spawn = add_launch(&self.w, role, &work, "b", None, agent).unwrap();
            let name = if role == Role::Secretary {
                "secretary"
            } else {
                "curator"
            };
            let file = settings.join(format!("{name}-{spawn}.json"));
            (spawn, file)
        };
        self.w
            .conn()
            .execute(
                "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1",
                [&spawn],
            )
            .unwrap();
        std::fs::write(&file, json!({"env": {"KEPT": "yes"}}).to_string()).unwrap();
        (spawn, file)
    }

    /// One pass of the launch step, on macOS: how many terminals there are after it.
    fn start(&self) -> usize {
        let base = Stub::new();
        Launch::new(&self.root.join("state"), "127.0.0.1:1".into())
            .with_agent_shell(Some(self.shell()))
            .with_sandbox(makiba::agents::SandboxTrial::of(Path::new(TRUE)))
            .pass(&self.w, &base)
            .unwrap();
        makiba::base::Base::list(&base).unwrap().len()
    }

    fn reason(&self, spawn: &str) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT stage || ': ' || COALESCE(failed_reason, '') FROM run_launch
                 WHERE spawn_id = ?1",
                [spawn],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// A program that succeeds whatever it is given: a sandbox starts here.
#[cfg(target_os = "macos")]
const TRUE: &str = "/usr/bin/true";
#[cfg(not(target_os = "macos"))]
const TRUE: &str = "/bin/true";

// ---- the settings ---------------------------------------------------------------------------

/// The three roles' settings as `Prepare` writes them for launches of the test agent, which is how
/// the sandbox's probe has them made.
fn prepared(macos: bool) -> Vec<Value> {
    let root = process();
    // The same folder each time, new: names made from its path are in the settings.
    let at = root.join("org");
    let _ = std::fs::remove_dir_all(&at);
    std::fs::create_dir_all(&at).unwrap();
    let w = StateWriter::open(&at.join("state.db")).unwrap();
    let places = Places {
        workers: at.join("workers"),
        docs: at.join("docs"),
        repos: at.join("repos"),
        settings: at.join("settings"),
        state_db: at.join("state.db"),
    };
    let prepare = Prepare::new(places, BaseDenies::default()).for_macos(macos);
    std::fs::create_dir_all(at.join("git-hooks")).unwrap();
    let mut private = makiba::hooks::private_repos::PrivateRepos::from_env(at.join("git-hooks"));
    if let Some(machine) = private.machine() {
        prepare.private_strings_machine(machine);
    }
    prepare.private_strings_refreshed(private.publish(&w));
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'w', 'document', 'fake', 'b', ?1)",
            [&*at.join("docs/t1").to_string_lossy()],
        )
        .unwrap();
    Dispatch::new(4).pass(&w).unwrap();
    for (role, folder) in [("secretary", "secretary"), ("curator", "knowledge")] {
        std::fs::create_dir_all(at.join(folder)).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (role, spawn_id, kind, agent, brief, worktree)
                 VALUES (?1, ?1, 'document', 'fake', 'b', ?2)",
                [role, &*at.join(folder).to_string_lossy()],
            )
            .unwrap();
    }
    prepare.pass(&w).unwrap();
    ["t1", "secretary-secretary", "curator-curator"]
        .into_iter()
        .map(|name| {
            let file = at.join("settings").join(format!("{name}.json"));
            let text = std::fs::read_to_string(&file).unwrap_or_else(|e| {
                let why: Vec<String> = w
                    .conn()
                    .prepare("SELECT COALESCE(failed_reason, stage) FROM run_launch")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                panic!("{name}: {e}; the launches: {why:?}")
            });
            serde_json::from_str(&text.replace(&*root.to_string_lossy(), "<root>")).unwrap()
        })
        .collect()
}

#[test]
fn what_is_prepared_for_the_three_roles_names_the_program_on_macos_alone() {
    let (mac, other) = (prepared(true), prepared(false));
    for (mut mac, other) in mac.into_iter().zip(other) {
        assert_eq!(other["env"].get(PREFIX), None);
        let named = mac["env"].as_object_mut().unwrap().remove(PREFIX);
        assert_eq!(named, Some(json!(format!("<root>/share/{NAME}"))));
        // Nothing else differs.
        assert_eq!(mac, other);
    }
}

#[test]
fn a_launch_an_older_makibad_prepared_names_the_program_before_its_terminal() {
    for role in [Role::Worker, Role::Secretary, Role::Curator] {
        let s = scene();
        let (spawn, file) = s.older(role, "claude_code");
        assert_eq!(s.start(), 1, "{role:?}: {}", s.reason(&spawn));
        let env = &read(&file)["env"];
        assert_eq!(env[PREFIX], json!(s.link), "{role:?}");
        assert_eq!(env["KEPT"], "yes", "{role:?}");
        assert_eq!(std::fs::read_link(&s.link).unwrap(), s.own, "{role:?}");
    }
}

#[test]
fn a_launch_whose_settings_cannot_name_the_program_starts_no_terminal() {
    let s = scene();
    let (gone, file) = s.older(Role::Curator, "claude_code");
    std::fs::remove_file(&file).unwrap();
    assert_eq!(s.start(), 0);
    let why = s.reason(&gone);
    assert!(why.starts_with("failed: "), "{why}");
    assert!(why.contains("connection to launchd"), "{why}");
    assert!(why.contains(&*file.to_string_lossy()), "{why}");
}

#[test]
fn a_launch_of_the_test_agent_leaves_the_share_folder_alone() {
    let s = scene();
    // Its module is there only when it is asked for; without it the launch fails either way.
    s.older(Role::Curator, "fake");
    s.start();
    assert!(std::fs::symlink_metadata(&s.link).is_err());
}

// ---- the program ----------------------------------------------------------------------------

/// The real binary, started by the program's name.
fn through(link: &Path, args: &[&str]) -> Output {
    Command::new(link)
        .args(args)
        .env_remove("CLAUDE_PROJECT_DIR")
        .output()
        .unwrap()
}

#[test]
fn where_the_connection_cannot_be_given_up_the_command_does_not_run() {
    let s = scene();
    symlink(MAKIBA, &s.link).unwrap();
    let marker = s.root.join("ran");
    let command = format!("echo x > '{}'", marker.display());
    let mut asked = vec![vec![], vec![command.as_str(), command.as_str()]];
    if cfg!(not(target_os = "macos")) {
        asked.push(vec![command.as_str()]);
    }
    for args in asked {
        let out = through(&s.link, &args);
        let said = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(126), "{args:?}: {said}");
        assert!(said.contains("the command was not run"), "{said}");
        let why = if args.len() == 1 {
            "the connection to launchd could not be given up"
        } else {
            "takes one argument"
        };
        assert!(said.contains(why), "{said}");
        assert!(!marker.exists(), "{args:?}: the command ran");
    }
}

#[test]
fn only_the_programs_own_name_starts_it() {
    for (name, is) in [
        (NAME, true),
        ("/some/share/makiba-agent-shell", true),
        ("makiba", false),
        ("/makiba-agent-shell/makiba", false),
        ("makiba-agent-shell-2", false),
        ("", false),
    ] {
        assert_eq!(agent_shell::called(Some(OsStr::new(name))), is, "{name}");
    }
    assert!(!agent_shell::called(None));
}

#[test]
fn a_connection_that_is_not_seen_to_be_gone_is_a_refusal() {
    assert_eq!(agent_shell::given_up(0, 0, 0, 0), Ok(()));
    for (answers, says) in [
        ((5, 0, 0, 0), "task_set_special_port answered 5"),
        ((0, 4, 0, 0), "mach_ports_register answered 4"),
        ((0, 0, 3, 0), "task_get_special_port answered 3"),
        ((0, 0, 0, 1799), "still there"),
    ] {
        let (set, registered, asked, port) = answers;
        let why = agent_shell::given_up(set, registered, asked, port).unwrap_err();
        assert!(why.contains(says), "{answers:?}: {why}");
    }

    let args = [OsString::from("true")];
    assert_eq!(
        agent_shell::command(&args, || Ok(())),
        Ok(OsStr::new("true"))
    );
    let why = agent_shell::command(&args, || Err("a reason".into())).unwrap_err();
    assert!(why.contains("(a reason)"), "{why}");
    // What cannot be run is said before anything is given up.
    let asked = std::cell::Cell::new(false);
    let refused = agent_shell::command(&[], || {
        asked.set(true);
        Ok(())
    });
    assert!(refused.is_err() && !asked.get());
}

#[test]
fn a_command_is_given_to_the_shell_it_was_written_for() {
    let all: &[&str] = &["/bin/zsh", "/bin/bash", "/opt/bin/bash", "/opt/bin/fish"];
    let bash: &[&str] = &["/bin/bash"];
    /// The variables, the programs that are there, and the shell chosen.
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str], Option<&'a str>);
    #[rustfmt::skip]
    let table: &[Case] = &[
        // A hook, whatever the person's shell is.
        (&[("CLAUDE_PROJECT_DIR", "/w"), ("SHELL", "/bin/zsh")], all, Some("/bin/sh")),
        (&[("CLAUDE_PROJECT_DIR", ""), ("SHELL", "/bin/bash")], all, Some("/bin/bash")),
        (&[("CLAUDE_CODE_SHELL", "/opt/bin/bash"), ("SHELL", "/bin/zsh")], all, Some("/opt/bin/bash")),
        (&[("CLAUDE_CODE_SHELL", "/opt/bin/fish"), ("SHELL", "/bin/bash")], all, Some("/bin/bash")),
        (&[("CLAUDE_CODE_SHELL", "/gone/zsh"), ("SHELL", "/bin/bash")], all, Some("/bin/bash")),
        (&[("SHELL", "/bin/zsh")], all, Some("/bin/zsh")),
        (&[("SHELL", "/bin/bash")], all, Some("/bin/bash")),
        (&[("SHELL", "/opt/bin/fish")], all, Some("/bin/zsh")),
        (&[("SHELL", "zsh")], all, Some("/bin/zsh")),
        (&[], all, Some("/bin/zsh")),
        (&[], bash, Some("/bin/bash")),
        (&[("SHELL", "/bin/zsh")], &[], None),
    ];
    for (vars, there, want) in table {
        let var = |name: &str| {
            let found = vars.iter().find(|(k, _)| *k == name);
            found.map(|(_, v)| OsString::from(v))
        };
        let runs = |p: &Path| there.iter().any(|t| Path::new(t) == p);
        let got = agent_shell::shell(var, runs);
        assert_eq!(got.as_deref(), want.map(Path::new), "{vars:?} {there:?}");
    }
}

// ---- what is at its path --------------------------------------------------------------------

#[test]
fn a_program_of_the_persons_at_the_path_refuses_the_launch_and_is_kept() {
    let s = scene();
    let (spawn, file) = s.older(Role::Curator, "claude_code");
    let text = runs_anything(&s.link);
    assert_eq!(s.start(), 0);
    let why = s.reason(&spawn);
    assert!(why.starts_with("failed: "), "{why}");
    assert!(why.contains(&*s.link.to_string_lossy()), "{why}");
    assert_eq!(std::fs::read_to_string(&s.link).unwrap(), text);
    assert_eq!(read(&file)["env"].get(PREFIX), None);
}

#[test]
fn a_link_that_leads_elsewhere_is_pointed_at_makiba_before_the_launch_goes_on() {
    let s = scene();
    let (spawn, _) = s.older(Role::Curator, "claude_code");
    let other = s.root.join("bin/other");
    runs_anything(&other);
    symlink(&other, &s.link).unwrap();
    assert!(agent_shell::leads_to(&s.link, &s.own).is_err());
    assert_eq!(s.start(), 1, "{}", s.reason(&spawn));
    assert_eq!(std::fs::read_link(&s.link).unwrap(), s.own);
    assert_eq!(agent_shell::leads_to(&s.link, &s.own), Ok(()));
    // A link to a program that is gone, or that cannot be executed, is not right either.
    std::fs::set_permissions(&s.own, std::fs::Permissions::from_mode(0o644)).unwrap(); // not an executable: only looked at
    assert!(agent_shell::leads_to(&s.link, &s.own).is_err());
    std::fs::remove_file(&s.own).unwrap();
    assert!(agent_shell::leads_to(&s.link, &s.own).is_err());
}

/// The kinds of the rule's events, oldest first, and the notices to the secretary.
fn written(w: &StateWriter) -> (Vec<String>, Vec<String>) {
    let all = |sql: &str| -> Vec<String> {
        w.conn()
            .prepare(sql)
            .unwrap()
            .query_map([RULE], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    (
        all("SELECT kind FROM events WHERE json_extract(payload_json, '$.rule') = ?1 ORDER BY id"),
        all(
            "SELECT body FROM messages WHERE kind = 'notice' AND recipient = 'secretary'
             AND instr(body, ?1) ORDER BY id",
        ),
    )
}

#[test]
fn while_agents_run_the_link_is_put_back_and_another_program_is_said() {
    let s = scene();
    let (spawn, _) = s.older(Role::Curator, "claude_code");
    issue_key(&s.w, Role::Curator, "curator", None, Some(&spawn)).unwrap();
    let t0 = Instant::now();
    let wait = Duration::from_secs(10);
    let mut pass = HooksProgram::new(s.link.clone(), Some(s.own.clone()), wait).of_agent_shell();
    let mut look = |at: u64| pass.look(&s.w, t0 + Duration::from_secs(at)).unwrap();

    look(0);
    assert_eq!(std::fs::read_link(&s.link).unwrap(), s.own);
    let other = s.root.join("bin/other");
    let text = runs_anything(&other);
    std::fs::remove_file(&s.link).unwrap();
    symlink(&other, &s.link).unwrap();
    look(1);
    assert_eq!(std::fs::read_link(&s.link).unwrap(), s.own);
    look(2);
    let (kinds, notices) = written(&s.w);
    assert_eq!(kinds, ["anomaly_raised", "anomaly_cleared"].repeat(2));
    assert_eq!(notices.len(), 2, "{notices:?}");

    // The person's own file can run, and is not right all the same.
    std::fs::remove_file(&s.link).unwrap();
    runs_anything(&s.link);
    look(3);
    look(12);
    assert_eq!(written(&s.w).0.len(), 4);
    look(13);
    look(20);
    assert_eq!(std::fs::read_to_string(&s.link).unwrap(), text);
    let (kinds, notices) = written(&s.w);
    assert_eq!(kinds[4..], ["anomaly_raised"]);
    let said = notices.last().unwrap();
    assert!(said.contains(&*s.link.to_string_lossy()), "{said}");
    assert!(said.contains("connection to launchd"), "{said}");

    std::fs::remove_file(&s.link).unwrap();
    look(21);
    assert_eq!(std::fs::read_link(&s.link).unwrap(), s.own);
    assert_eq!(written(&s.w).0[5..], ["anomaly_cleared"]);
}

// ---- a prefix of the person's own -------------------------------------------------------------

#[test]
fn a_prefix_of_the_persons_own_is_named_by_its_place_and_not_told() {
    let s = scene();
    let with = |name: &str, body: String| {
        let file = s.root.join(name);
        std::fs::write(&file, body).unwrap();
        file
    };
    let mine = json!({"env": {PREFIX: "/my/logger"}}).to_string();
    let person = with("settings.json", format!("\u{feff}{mine}"));
    let project = with("settings.local.json", mine);
    let empty = with("empty.json", json!({"env": {PREFIX: ""}}).to_string());
    let none = with("none.json", json!({"env": {"A": "b"}}).to_string());
    let broken = with("broken.json", "{".into());
    let gone = s.root.join("gone.json");
    let files = [
        person.clone(),
        empty,
        none.clone(),
        broken,
        project.clone(),
        gone,
    ];
    let named = agent_shell::passed_over(Some(OsStr::new("/my/other")), &files);
    let at = |p: &Path| p.display().to_string();
    assert_eq!(
        named,
        ["the environment".to_string(), at(&person), at(&project)]
    );
    assert!(agent_shell::passed_over(None, &[none]).is_empty());
    assert!(agent_shell::passed_over(Some(OsStr::new("")), &[]).is_empty());

    // `makiba doctor` names each place, in both languages.
    for lang in ["en", "ja"] {
        let said = mac_agent_shell(&Words::doctor(lang), &named);
        assert_eq!(said.len(), 1 + named.len(), "{said:?}");
        for (line, place) in said[1..].iter().zip(&named) {
            assert!(line.contains(place) && line.contains(PREFIX), "{line}");
        }
    }
}

#[test]
fn a_managed_prefix_refuses_the_launch() {
    let named = json!({"env": {PREFIX: "/their/logger"}}).to_string();
    let empty = json!({"env": {PREFIX: ""}}).to_string();
    for (file, body, refused) in [
        ("managed-settings.json", &*named, true),
        ("managed-settings.d/10-log.json", &*named, true),
        // It would take makiba's away.
        ("managed-settings.json", &*empty, true),
        // What it holds cannot be told.
        ("managed-settings.json", "{", true),
        ("managed-settings.json", r#"{"env": {"A": "b"}}"#, false),
        ("managed-settings.d/notes.txt", &*named, false),
    ] {
        let s = scene();
        let (spawn, _) = s.older(Role::Curator, "claude_code");
        let at = s.root.join("managed").join(file);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, body).unwrap();
        assert_eq!(s.start(), usize::from(!refused), "{file} {body}");
        if refused {
            let why = s.reason(&spawn);
            assert!(why.contains(&*at.to_string_lossy()), "{why}");
            assert!(why.contains(PREFIX), "{why}");
        }
    }
}

// ---- where the price is named -----------------------------------------------------------------

#[test]
fn what_fails_without_the_connection_is_said_where_a_person_on_macos_reads_it() {
    let names = |what: &str, text: &str| {
        for word in PRICE {
            assert!(text.contains(word), "{what} does not name {word}: {text}");
        }
        assert!(text.contains("launchd"), "{what}: {text}");
    };
    for lang in ["en", "ja"] {
        names(lang, &mac_agent_shell(&Words::doctor(lang), &[])[0]);
    }
    let start = page("docs/start-on-your-own-repository.md");
    let (_, mac) = start.split_once("### On a Mac, before section 2").unwrap();
    names("the start page", mac.split("\n## ").next().unwrap());
    let model = page("docs/threat-model.md");
    let (_, mac) = model.split_once("### The sandbox on macOS").unwrap();
    names("the threat model", mac.split("\n### ").next().unwrap());
}

#[test]
fn a_worker_on_macos_is_told_and_one_on_linux_reads_its_rules_as_they_were() {
    let mac = rules_for(AgentRole::Worker, true).unwrap();
    let linux = rules_for(AgentRole::Worker, false).unwrap();
    let line = mac
        .lines()
        .find(|l| l.contains("no connection to launchd"))
        .expect("the worker's rules on macOS do not say it");
    for word in PRICE {
        assert!(line.contains(word), "{word}: {line}");
    }
    assert!(!linux.contains("no connection to launchd"));
}

// ---- on a Mac ---------------------------------------------------------------------------------

/// Not a measurement of an agent: the program alone, outside any sandbox, on the runner of CI.
#[cfg(target_os = "macos")]
#[test]
fn on_macos_the_command_runs_as_given_and_without_its_connection() {
    use std::io::Write;
    use std::process::Stdio;
    let s = scene();
    symlink(MAKIBA, &s.link).unwrap();
    for shell in ["/bin/zsh", "/bin/bash"] {
        let mut child = Command::new(&s.link)
            .arg("read -r got; printf '%s|%s' \"$got\" \"${ZSH_VERSION:+zsh}\"; exit 7")
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("CLAUDE_CODE_SHELL")
            .env("SHELL", shell)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut to = child.stdin.take().unwrap();
        to.write_all(b"from standard input\n").unwrap();
        drop(to);
        let out = child.wait_with_output().unwrap();
        let zsh = if shell.ends_with("zsh") { "zsh" } else { "" };
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("from standard input|{zsh}"),
            "{shell}"
        );
        assert_eq!(out.status.code(), Some(7), "{shell}");
    }
    let ask = "/bin/launchctl print \"user/$(/usr/bin/id -u)\" > /dev/null 2>&1";
    let with = Command::new("/bin/sh").args(["-c", ask]).status().unwrap();
    assert!(with.success(), "launchctl does not answer here at all");
    assert!(!through(&s.link, &[ask]).status.success());
    // What the command starts has none either.
    let child = format!("/bin/sh -c '{ask}'");
    assert!(!through(&s.link, &[&child]).status.success());
}
