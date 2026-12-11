//! Issue 1438: `makiba setup <OWNER/NAME>` also reports the repository's readiness, read only: the
//! default branch's rulesets and protection, the CI workflows, `.github/acceptance-check` and the
//! goal ledger, each with what makiba does without it. A read that fails is a question, never
//! "none", and setup goes on.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` path from a file, or fails with the error line in `<file>.err`. Each case has a
//! repository of its own, so one goals folder serves them all.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const HEADING: &str = "Readiness (read only, nothing here is applied):";
const NONE_CHECK: &str = "- .github/acceptance-check: none (optional). A test-first pull request needs a CI job that failed at its test commit and passes at its newest commit";
const NONE_CI: &str = "- CI workflows: none";
const SAID: &str = "- makiba found no CI in this repository, so each change waits for your yes. A second reader reads each change to code; a change to documents only need not be read. A code change no reader passed comes to you with a warning, or under the merge mode acceptance you merge it on GitHub yourself. You can ask makiba to add CI.";
const NONE_GOALS: &str = "- goal ledger: none (optional). Without it work discovery proposes no Issue and a triage lane is refused";
const HELD: &str = "- history rules of main: \"Restrict deletions\" and \"Block force pushes\" are active (whether your login may bypass them is not read)";
const LIFTED: &str =
    "makibad refuses to merge when one is lifted only if the project's required_checks names it";

/// The goals folder of every case.
fn goals() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before this file's tests read it.
        unsafe { std::env::set_var("MAKIBA_GOALS_DIR", dir.path()) };
        dir
    })
    .path()
}

struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    repo: String,
    _ghdir: tempfile::TempDir,
}

impl Org {
    /// The repository `acme/<name>` on main, its files `paths`; nothing else of it answers.
    fn new(name: &str, paths: &[&str]) -> Org {
        goals();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("setup-readiness-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f.err\" ]; then cat \"$f.err\" >&2; exit 1; fi\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            person,
            gh,
            answers,
            repo: format!("acme/{name}"),
            _ghdir: ghdir,
        };
        org.answer("", r#"{"default_branch": "main"}"#);
        org.tree(false, paths);
        org
    }

    /// The stand-in's file for the API path `repos/<repo><path>`.
    fn file(&self, path: &str) -> PathBuf {
        let name: String = format!("repos/{}{path}", self.repo)
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        self.answers.join(name)
    }

    fn answer(&self, path: &str, body: &str) {
        std::fs::write(self.file(path), body).unwrap();
    }

    /// The API path fails with the error line `error`.
    fn fail(&self, path: &str, error: &str) {
        let f = self.file(path);
        std::fs::write(f.with_file_name(format!("{}.err", name_of(&f))), error).unwrap();
    }

    fn tree(&self, truncated: bool, paths: &[&str]) {
        let tree: Vec<Value> = paths
            .iter()
            .map(|p| json!({"path": p, "type": "blob"}))
            .collect();
        self.answer(
            "/git/trees/main?recursive=1",
            &json!({"truncated": truncated, "tree": tree}).to_string(),
        );
    }

    fn rules(&self, pages: &[Value]) {
        let text: String = pages.iter().map(|p| format!("{p}\n")).collect();
        self.answer("/rules/branches/main", &text);
    }

    fn check_file(&self, text: &str) {
        self.answer("/contents/.github/acceptance-check?ref=main", text);
    }

    /// The repository's goal ledger.
    fn ledger(&self, text: &str) {
        let f = goals().join(format!("{}.md", self.repo));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }

    /// The person's conversation language English, whatever the runner's locale.
    fn english(&self) {
        self.door
            .handle(
                Some(&self.person),
                "config",
                json!({"action": "set", "key": "conversation_language", "value": "en"}),
                None,
                false,
            )
            .map_err(|e| e.message)
            .unwrap();
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.dir.join("state.db")).unwrap()
    }

    /// Settings set and projects registered so far.
    fn applied(&self) -> (i64, i64) {
        let w = self.writer();
        let n = |sql: &str| w.conn().query_row(sql, [], |r| r.get(0)).unwrap();
        (
            n("SELECT count(*) FROM events WHERE kind = 'config_set'"),
            n("SELECT count(*) FROM commands WHERE verb = 'project'"),
        )
    }

    /// `makiba setup`, answered no; `goal` false: the door refuses `goal`. What it printed.
    fn setup(&self, goal: bool) -> String {
        let before = self.applied();
        let mut door = |verb: &str, args: Value| {
            if verb == "goal" && !goal {
                return Err((ErrorKind::Unavailable, "no\u{1b}[2Janswer".to_string()));
            }
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(b"n\n".to_vec());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run(&self.repo, None, &gh, &mut door, &mut input, &mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        assert_eq!(self.applied(), before, "something was applied:\n{out}");
        out
    }
}

fn name_of(f: &Path) -> String {
    f.file_name().unwrap().to_str().unwrap().to_string()
}

const PROTECTION: &str = "/branches/main/protection/required_status_checks";
const RULES: &str = "/rules/branches/main";
const CHECK_FILE: &str = ".github/acceptance-check";

#[track_caller]
fn has_lines(out: &str, lines: &[&str]) {
    for l in lines {
        assert!(out.lines().any(|o| o == *l), "missing {l:?} in:\n{out}");
    }
}

#[track_caller]
fn has_none(out: &str, parts: &[&str]) {
    for p in parts {
        assert!(!out.contains(p), "{p:?} in:\n{out}");
    }
}

/// The line of `out` that starts with `start` and holds each of `parts`.
#[track_caller]
fn has_question(out: &str, start: &str, parts: &[&str]) {
    let questions = out
        .split_once("Questions for you (not guessed):\n")
        .unwrap_or_else(|| panic!("no questions in:\n{out}"))
        .1;
    assert!(
        questions
            .lines()
            .any(|l| l.starts_with(start) && parts.iter().all(|p| l.contains(p))),
        "no question {start:?} with {parts:?} in:\n{out}"
    );
}

/// R1: everything there; the section stands before the questions, and no sets nothing.
#[test]
fn what_is_there_is_reported() {
    let org = Org::new(
        "full",
        &[
            ".github/workflows/lint.yaml",
            ".github/workflows/ci.yml",
            ".github/workflows/README.md",
            ".github/workflows/old/x.yml",
            CHECK_FILE,
        ],
    );
    org.rules(&[
        json!([{"type": "deletion"},
               {"type": "required_status_checks", "parameters": {
                   "required_status_checks": [{"context": "lint"}]}}]),
        json!([{"type": "non_fast_forward"}]),
    ]);
    org.answer(
        PROTECTION,
        r#"{"contexts": ["tests"], "checks": [{"context": "tests"}]}"#,
    );
    org.check_file("\n  acceptance \n");
    org.ledger("## G1 One\n\n- unmet if: it is not\n\n## G2 Two\n\n- unmet if: it is not\n");
    let out = org.setup(true);
    let check = "- .github/acceptance-check: acceptance. That check must pass at a test-first pull request's newest commit. If it did not run there, or .github/workflows/ differs from the base, the pull request needs a CI job that failed at its test commit and passes at its newest commit";
    let checks = format!(
        "- required checks of main: lint, tests (branch protection: tests; rulesets: lint). {LIFTED}"
    );
    has_lines(
        &out,
        &[
            HEADING,
            HELD,
            &checks,
            "- CI workflows: .github/workflows/ci.yml, .github/workflows/lint.yaml. makibad merges only a head whose CI passed: one of them must run the tests on pull_request, and on merge_group with a merge queue",
            check,
            "- goal ledger: 2 clauses",
        ],
    );
    has_question(
        &out,
        "- Does a workflow run the repository's tests on pull_request? makiba does not read what workflows do.",
        &[],
    );
    let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("no {s:?} in:\n{out}"));
    assert!(at("Proposed, applied") < at(HEADING), "{out}");
    assert!(at(HEADING) < at("Questions for you"), "{out}");
    has_none(&out, &["cannot read", "cannot be read"]);
}

/// R2: nothing there, read as such: each says what makiba does without it, and none is a question.
#[test]
fn what_is_not_there_says_what_makiba_does_without_it() {
    let org = Org::new("bare", &["README.md"]);
    org.english();
    org.rules(&[json!([])]);
    org.fail(PROTECTION, "gh: Branch not protected (HTTP 404)\n");
    let out = org.setup(true);
    let checks = "- required checks of main: none (branch protection: not set; rulesets: none)";
    has_lines(
        &out,
        &[
            HEADING,
            "- history rules of main: no active ruleset rule \"Restrict deletions\" and \"Block force pushes\"; the person adds a ruleset with \"Restrict deletions\" and \"Block force pushes\". Without it makibad still works on the project, tells the secretary and shows it in makiba status",
            checks,
            NONE_CI,
            SAID,
            NONE_CHECK,
            NONE_GOALS,
        ],
    );
    has_none(&out, &["cannot read", "cannot be read", "Does a workflow"]);

    // One of the two rules.
    org.rules(&[json!([{"type": "deletion"}])]);
    let out = org.setup(true);
    has_lines(
        &out,
        &[
            "- history rules of main: no active ruleset rule \"Block force pushes\"; the person adds a ruleset with \"Block force pushes\". Without it makibad still works on the project, tells the secretary and shows it in makiba status",
        ],
    );
}

/// R3: a read that fails is a question with its error, never "none", and setup goes on.
#[test]
fn a_read_that_fails_is_a_question() {
    let org = Org::new("broken", &[CHECK_FILE]);
    org.fail(
        RULES,
        "gh: Upgrade to GitHub Pro or make this repository public (HTTP 403)\n",
    );
    org.fail(
        PROTECTION,
        "gh: Resource not accessible by personal access token (HTTP 403)\n",
    );
    org.fail(
        "/contents/.github/acceptance-check?ref=main",
        "gh: Server Error (HTTP 500)\n",
    );
    let out = org.setup(false);
    has_lines(&out, &[HEADING]);
    has_question(
        &out,
        "- main: cannot read its rulesets (",
        &[
            "Upgrade to GitHub Pro",
            "); are \"Restrict deletions\" and \"Block force pushes\" active, and which checks are required?",
        ],
    );
    has_question(
        &out,
        "- main: cannot read its branch protection (",
        &["HTTP 403", "); which checks does it require?"],
    );
    has_question(
        &out,
        "- .github/acceptance-check: cannot read it from GitHub (",
        &["HTTP 500", "); which check does it name?"],
    );
    has_question(
        &out,
        "- The goal ledger cannot be read (no\\u{1b}[2Janswer); is it as you placed it?",
        &[],
    );
    has_none(
        &out,
        &[
            "- history rules of",
            "- required checks of",
            "- .github/acceptance-check: none",
            "- goal ledger:",
        ],
    );
    assert!(out.contains("Apply 1 to 2? [y/N] "), "{out}");
}

/// R3: a plain 404 of the protection may hide it from this login: it is not "not set".
#[test]
fn a_protection_that_may_be_hidden_is_a_question() {
    let org = Org::new("hidden", &[]);
    org.rules(&[json!([{"type": "deletion"}, {"type": "non_fast_forward"}])]);
    org.fail(PROTECTION, "gh: Not Found (HTTP 404)\n");
    let out = org.setup(true);
    has_lines(&out, &[HELD]);
    has_question(
        &out,
        "- main: cannot read its branch protection (",
        &["HTTP 404", "); which checks does it require?"],
    );
    has_none(&out, &["- required checks of", "not set"]);
}

/// R3: a ledger that is there and not valid is a question with the parser's reason.
#[test]
fn a_ledger_that_is_not_valid_is_a_question() {
    let org = Org::new("badledger", &[]);
    org.ledger("## G1 One\n\nNo line says when it is unmet.\n");
    let out = org.setup(true);
    has_question(
        &out,
        "- The goal ledger cannot be read (",
        &["G1: no 'unmet if:' line", "); is it as you placed it?"],
    );
    has_none(&out, &["- goal ledger:"]);
}

/// R4: what a file list GitHub cut short does not name is a question.
#[test]
fn a_file_list_cut_short_is_not_none() {
    let org = Org::new("cut", &[]);
    org.tree(true, &["README.md"]);
    let out = org.setup(true);
    has_question(
        &out,
        "- GitHub's file list is cut short: is there a CI workflow under .github/workflows/?",
        &[],
    );
    has_question(
        &out,
        "- GitHub's file list is cut short: is there a .github/acceptance-check?",
        &[],
    );
    has_none(
        &out,
        &["- CI workflows:", "- .github/acceptance-check: none"],
    );
}

/// R5: protected with no required checks is not "not set"; a check file naming two is said.
#[test]
fn a_protection_without_checks_and_a_check_file_naming_two() {
    let org = Org::new("partial", &[CHECK_FILE]);
    org.english();
    org.rules(&[json!([])]);
    org.fail(
        PROTECTION,
        "gh: Required status checks not enabled (HTTP 404)\n",
    );
    org.check_file("one\ntwo\n");
    let out = org.setup(true);
    let checks =
        "- required checks of main: none (branch protection: no required checks; rulesets: none)";
    has_lines(
        &out,
        &[
            checks,
            "- .github/acceptance-check: must name exactly one check, found 2. No test-first pull request passes until it does",
        ],
    );
}

/// R6: with nothing to apply the section is printed and nothing is asked.
#[test]
fn it_is_reported_with_nothing_to_apply() {
    let org = Org::new("known", &[]);
    org.writer()
        .ensure_project("known", None, Some("https://github.com/acme/known"))
        .unwrap();
    org.door
        .handle(
            Some(&org.person),
            "config",
            json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"}),
            None,
            false,
        )
        .map_err(|e| e.message)
        .unwrap();
    org.ledger("## G1 One\n\n- unmet if: it is not\n");
    let out = org.setup(true);
    has_lines(
        &out,
        &["Nothing to apply.", HEADING, "- goal ledger: 1 clause"],
    );
    has_none(&out, &["Apply "]);
}

/// R7: what the repository and GitHub say is shown with its control characters escaped.
#[test]
fn what_is_read_is_shown_escaped() {
    let org = Org::new("odd", &[".github/workflows/a\u{1b}[2J\nb.yml", CHECK_FILE]);
    org.check_file("te\u{9b}2Ksts\n");
    org.fail(RULES, "gh: bad\u{1b}]0;x\u{7} (HTTP 500)\n");
    let out = org.setup(true);
    for c in ['\u{1b}', '\u{7}', '\u{9b}', '\r'] {
        assert!(!out.contains(c), "{c:?} reached the terminal: {out:?}");
    }
    for shown in [
        "- CI workflows: .github/workflows/a\\u{1b}[2J\\nb.yml. makibad",
        "- .github/acceptance-check: te\\u{9b}2Ksts. That check",
        "bad\\u{1b}]0;x\\u{7} (HTTP 500)",
    ] {
        assert!(out.contains(shown), "missing {shown:?} in:\n{out}");
    }
}
