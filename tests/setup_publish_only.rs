//! Issue 1577: `makiba setup` of a repository whose workflows only publish says how a change of
//! it is checked, in the person's language, and neither says that only a head whose CI passed is
//! merged nor asks whether a workflow runs the tests on `pull_request`. It judges each workflow by
//! the merge gate's one accepted form (Issue 1539), read by the object id the file list gave.
//! Anything else is reported as before.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` path from a file, and 404 without one.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const EN: &str = "makiba found only automation that starts once a change is in. So a change that leaves it as it is, and that nothing else checks, waits for your yes, and a yes also says the automation only publishes. A second reader reads each change to code; a change to documents only need not be read. A code change no reader passed comes to you with a warning, or under the merge mode acceptance you merge it on GitHub yourself. You can ask makiba to add CI.";
const JA: &str = "\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{3067}\u{898b}\u{3064}\u{304b}\u{3063}\u{305f}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{3001}\u{5909}\u{66f4}\u{3092}\u{53d6}\u{308a}\u{8fbc}\u{3093}\u{3060}\u{5f8c}\u{306b}\u{52d5}\u{304f}\u{3082}\u{306e}\u{3060}\u{3051}\u{3067}\u{3057}\u{305f}\u{3002}\u{307b}\u{304b}\u{306b}\u{78ba}\u{8a8d}\u{3059}\u{308b}\u{3082}\u{306e}\u{304c}\u{306a}\u{3044}\u{9593}\u{306f}\u{3001}\u{5909}\u{66f4}\u{306f}\u{6bce}\u{56de}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{3066}\u{304b}\u{3089}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{308b}\u{3068}\u{3001}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{516c}\u{958b}\u{3060}\u{3051}\u{3092}\u{884c}\u{3046}\u{3068}\u{8a8d}\u{3081}\u{305f}\u{3053}\u{3068}\u{306b}\u{3082}\u{306a}\u{308a}\u{307e}\u{3059}\u{3002}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{5225}\u{306e} AI \u{304c}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{3059}\u{304c}\u{3001}\u{6587}\u{66f8}\u{3060}\u{3051}\u{306e}\u{5909}\u{66f4}\u{306b}\u{306f}\u{3001}\u{3053}\u{306e}\u{78ba}\u{8a8d}\u{306f}\u{5fc5}\u{9808}\u{3067}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{78ba}\u{8a8d}\u{3092}\u{901a}\u{3063}\u{3066}\u{3044}\u{306a}\u{3044}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{3001}\u{8b66}\u{544a}\u{3092}\u{4ed8}\u{3051}\u{3066}\u{3042}\u{306a}\u{305f}\u{306b}\u{5c4a}\u{304d}\u{307e}\u{3059}\u{3002}\u{30de}\u{30fc}\u{30b8}\u{627f}\u{8a8d}\u{30e2}\u{30fc}\u{30c9}\u{304c} acceptance \u{306a}\u{3089}\u{3001}GitHub \u{3067}\u{3042}\u{306a}\u{305f}\u{304c}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{3092}\u{66f8}\u{304d}\u{63db}\u{3048}\u{308b}\u{5909}\u{66f4}\u{306f}\u{3001}\u{3053}\u{306e}\u{65b9}\u{6cd5}\u{3067}\u{306f}\u{53d6}\u{308a}\u{8fbc}\u{3081}\u{307e}\u{305b}\u{3093}\u{3002}CI \u{306e}\u{8ffd}\u{52a0}\u{306f} makiba \u{306b}\u{983c}\u{3081}\u{307e}\u{3059}\u{3002}";

const DEPLOY: &str = ".github/workflows/deploy.yml";
const OTHER: &str = ".github/workflows/other.yml";
const PUBLISHES: &str = "name: deploy\non:\n  push:\n    branches: [main]\n  workflow_dispatch:\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n";
const CHECKS: &str = "name: ci\non:\n  pull_request:\njobs:\n  test:\n    runs-on: ubuntu-latest\n";

const LINE: &str = "- CI workflows: .github/workflows/deploy.yml";
const UNCHECKED: &str =
    "- required checks of main: none (branch protection: not set; rulesets: none)";
const TAIL: &str =
    "makibad still merges only a head whose CI passed, but a merge by hand can land without it";
const PASSED_ONLY: &str = "makibad merges only a head whose CI passed: one of them must run the tests on pull_request, and on merge_group with a merge queue";
const QUESTION: &str = "- Does a workflow run the repository's tests on pull_request? makiba does not read what workflows do.";
const PROTECTION: &str = "repos_acme_shop_branches_main_protection_required_status_checks";

/// The goals folder of every case.
fn goals() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before this file's tests read it.
        unsafe { std::env::set_var("MAKIBA_GOALS_DIR", dir.path()) };
        dir
    });
}

/// A file of the tree: its path, its mode, and the content of its blob when GitHub answers it.
type Entry = (&'static str, &'static str, Option<&'static str>);

const DEPLOY_ONLY: &[Entry] = &[(DEPLOY, "100644", Some(PUBLISHES))];

/// The repository `acme/shop` on main as GitHub answers for it, and an organization.
struct Shop {
    tmp: tempfile::TempDir,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Shop {
    /// No ruleset, no branch protection, and the files `entries`.
    fn new(lang: &str, entries: &[Entry]) -> Shop {
        goals();
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let args = json!({"action": "set", "key": "conversation_language", "value": lang});
        let r = door.handle(Some(&person), "config", args, None, false);
        assert!(r.is_ok(), "config set: {r:?}");
        let ghdir = common::exe::private_folder("publish-only-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f.err\" ]; then cat \"$f.err\" >&2; exit 1; fi\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let shop = Shop {
            tmp,
            door,
            person,
            gh,
            answers,
            _ghdir: ghdir,
        };
        let tree: Vec<Value> = entries
            .iter()
            .enumerate()
            .map(|(i, (path, mode, _))| {
                json!({"path": path, "type": "blob", "mode": mode, "sha": format!("b10b{i}")})
            })
            .collect();
        for (i, (_, _, content)) in entries.iter().enumerate() {
            if let Some(c) = content {
                shop.answer(&format!("repos_acme_shop_git_blobs_b10b{i}"), c);
            }
        }
        shop.answer("repos_acme_shop", r#"{"default_branch": "main"}"#);
        shop.answer(
            "repos_acme_shop_git_trees_main_recursive_1",
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        shop.answer("repos_acme_shop_rules_branches_main", "[]\n");
        shop.answer(
            &format!("{PROTECTION}.err"),
            "gh: Branch not protected (HTTP 404)\n",
        );
        shop
    }

    fn answer(&self, name: &str, body: &str) {
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    /// `makiba setup acme/shop`, answered no; what it printed.
    fn setup(&self) -> String {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(b"n\n".to_vec());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run("acme/shop", None, &gh, &mut door, &mut input, &mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        out
    }
}

fn lines_of(out: &str, line: &str) -> usize {
    out.lines().filter(|l| *l == line).count()
}

/// The report of a repository that only publishes, apart from the word.
#[track_caller]
fn reported_as_publishing(out: &str) {
    assert_eq!(lines_of(out, LINE), 1, "{out}");
    assert_eq!(lines_of(out, UNCHECKED), 1, "{out}");
    assert!(!out.contains("merges only a head whose CI passed"), "{out}");
    assert!(!out.contains("Does a workflow"), "{out}");
}

#[test]
fn a_publishing_repository_is_told_how_a_change_is_checked() {
    for (lang, words, other) in [("en", EN, JA), ("ja", JA, EN)] {
        let out = Shop::new(lang, DEPLOY_ONLY).setup();
        reported_as_publishing(&out);
        assert_eq!(lines_of(&out, &format!("- {words}")), 1, "{out}");
        assert_eq!(out.matches(words).count(), 1, "{out}");
        assert!(!out.contains(other), "{out}");
    }
}

/// The branch may have moved since the file list: what is read is what the list named.
#[test]
fn a_workflow_is_read_by_the_listed_object_id_not_by_the_branch() {
    let shop = Shop::new("en", DEPLOY_ONLY);
    shop.answer(
        "repos_acme_shop_contents_.github_workflows_deploy.yml_ref_main",
        CHECKS,
    );
    let out = shop.setup();
    reported_as_publishing(&out);
    assert_eq!(lines_of(&out, &format!("- {EN}")), 1, "{out}");
}

#[test]
fn a_registered_publishing_repository_is_not_told_again() {
    let shop = Shop::new("en", DEPLOY_ONLY);
    StateWriter::open(&shop.tmp.path().join("state.db"))
        .unwrap()
        .ensure_project("shop", None, Some("https://github.com/acme/shop"))
        .unwrap();
    let out = shop.setup();
    reported_as_publishing(&out);
    assert!(!out.contains(EN), "{out}");
}

#[test]
fn anything_else_is_reported_as_before() {
    let cases: &[(&str, &[Entry])] = &[
        (
            "a workflow on pull_request",
            &[(DEPLOY, "100644", Some(CHECKS))],
        ),
        (
            "one that publishes and one that does not",
            &[
                (DEPLOY, "100644", Some(PUBLISHES)),
                (OTHER, "100644", Some(CHECKS)),
            ],
        ),
        (
            "a file in the folder that is no workflow",
            &[
                (DEPLOY, "100644", Some(PUBLISHES)),
                (".github/workflows/README.md", "100644", Some(PUBLISHES)),
            ],
        ),
        ("a symlink", &[(DEPLOY, "120000", Some(PUBLISHES))]),
        (
            "another CI service beside",
            &[
                (DEPLOY, "100644", Some(PUBLISHES)),
                (".gitlab-ci.yml", "100644", None),
            ],
        ),
        (
            "a workflow that cannot be read",
            &[(DEPLOY, "100644", None)],
        ),
    ];
    for (case, entries) in cases {
        let out = Shop::new("en", entries).setup();
        assert!(out.contains(PASSED_ONLY), "{case}: {out}");
        assert_eq!(
            lines_of(&out, &format!("{UNCHECKED}. {TAIL}")),
            1,
            "{case}: {out}"
        );
        assert_eq!(lines_of(&out, QUESTION), 1, "{case}: {out}");
        assert!(!out.contains(EN), "{case}: {out}");
    }
}

#[test]
fn a_required_check_keeps_the_rules_for_ci() {
    let shop = Shop::new("en", DEPLOY_ONLY);
    std::fs::remove_file(shop.answers.join(format!("{PROTECTION}.err"))).unwrap();
    shop.answer(PROTECTION, r#"{"contexts": ["tests"]}"#);
    let out = shop.setup();
    assert!(out.contains(PASSED_ONLY), "{out}");
    assert_eq!(lines_of(&out, QUESTION), 1, "{out}");
    assert!(!out.contains(EN), "{out}");
}
