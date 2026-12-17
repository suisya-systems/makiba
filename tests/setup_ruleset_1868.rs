//! Issue 1868: `makiba setup <OWNER/NAME>` proposes, on its one `[y/N]` question, the required
//! checks the default branch requires as the project's `required_checks`, and a ruleset for the
//! default branch with "Restrict deletions" and "Block force pushes" where one is missing. Both
//! are applied after the kept items, each on its own; a no writes nothing. `run_then_app` prints
//! the app line once, last, whatever was answered.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers each
//! `api` read from a file, and for `-X POST` logs its arguments and the body it was given.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const RULESET: &str = "ruleset of main on GitHub: \"Restrict deletions\" and \"Block force pushes\", enforcement active, no bypass list (created with your gh login, which can also remove it)";
const APP: &str = "app: to see this organization in the app, run on the app's machine: hc.exe machine add wsl --name org1868 --session org1868";

/// The goals folder and the base session of every case, set once.
fn env() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before this file's tests read them.
        unsafe {
            std::env::set_var("MAKIBA_GOALS_DIR", dir.path());
            std::env::set_var("MAKIBA_BASE_SESSION", "org1868");
        }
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
    log: PathBuf,
    name: String,
    _ghdir: tempfile::TempDir,
}

impl Org {
    /// The repository `acme/<name>` on main: no file, rules with neither history rule and a ruleset
    /// that requires `lint`, a branch protection that requires `tests`.
    fn new(name: &str) -> Org {
        env();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("setup-ruleset-gh");
        let answers = ghdir.path().join("answers");
        let log = ghdir.path().join("log");
        std::fs::create_dir(&answers).unwrap();
        std::fs::create_dir(&log).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\n\
             case \" $* \" in *' -X POST '*)\n\
               printf '%s\\n' \"$*\" >> '{log}/posts'\n\
               prev=\n\
               for a; do if [ \"$prev\" = --input ]; then cat \"$a\" > '{log}/body'; fi; prev=$a; done\n\
               if [ -f '{log}/post.err' ]; then cat '{log}/post.err' >&2; exit 1; fi\n\
               echo '{{\"id\": 42}}'; exit 0;;\n\
             esac\n\
             for a; do last=$a; done\n\
             f='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\n\
             if [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\n\
             echo 'gh: Not Found (HTTP 404)' >&2\n\
             exit 1\n",
            answers = answers.display(),
            log = log.display()
        );
        common::exe::write(&gh, script);
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            person,
            gh,
            answers,
            log,
            name: name.to_string(),
            _ghdir: ghdir,
        };
        org.answer("", r#"{"default_branch": "main"}"#);
        org.answer(
            "/git/trees/main?recursive=1",
            &json!({"truncated": false, "tree": []}).to_string(),
        );
        org.rules(json!([{"type": "required_status_checks", "parameters": {
            "required_status_checks": [{"context": "lint"}]}}]));
        org.answer(
            "/branches/main/protection/required_status_checks",
            r#"{"contexts": ["tests"]}"#,
        );
        org.set("conversation_language", "en", None);
        org
    }

    fn repo(&self) -> String {
        format!("acme/{}", self.name)
    }

    fn answer(&self, path: &str, body: &str) {
        let name: String = format!("repos/{}{path}", self.repo())
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    fn rules(&self, page: Value) {
        self.answer("/rules/branches/main", &format!("{page}\n"));
    }

    /// The ruleset POST fails with the error line `error`.
    fn post_fails(&self, error: &str) {
        std::fs::write(self.log.join("post.err"), error).unwrap();
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set {key}: {r:?}");
    }

    /// The project is registered with nothing of the kept proposal left to apply.
    fn registered(&self) {
        self.set("allowed_repo_owners", "acme", None);
        self.writer()
            .ensure_project(
                &self.name,
                None,
                Some(&format!("https://github.com/{}", self.repo())),
            )
            .unwrap();
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.dir.join("state.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.writer()
            .conn()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    /// The project's `required_checks`, as the door gives it.
    fn checks(&self) -> Value {
        let args = json!({"action": "get", "key": "required_checks", "project": self.name});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .map_err(|e| e.message)
            .unwrap()["value"]
            .clone()
    }

    fn checks_set(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM events WHERE kind = 'config_set'
             AND json_extract(payload_json, '$.key') = 'required_checks'",
        )
    }

    fn posts(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.join("posts"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn body(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.log.join("body")).unwrap()).unwrap()
    }

    /// `makiba setup`, the terminal being `typed`, through `door`: its result and what it printed.
    fn run_with(
        &self,
        typed: &str,
        door: &mut dyn FnMut(&str, Value) -> Result<Value, setup::Failure>,
    ) -> (Result<(), setup::Failure>, String) {
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run(&self.repo(), None, &gh, door, &mut input, &mut out);
        (r, String::from_utf8(out).unwrap())
    }

    fn door_fn(&self) -> impl FnMut(&str, Value) -> Result<Value, setup::Failure> + '_ {
        |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        }
    }

    fn setup(&self, typed: &str) -> String {
        let mut door = self.door_fn();
        let (r, out) = self.run_with(typed, &mut door);
        assert_eq!(r, Ok(()), "{out}");
        out
    }
}

#[track_caller]
fn has_line(out: &str, line: &str) {
    assert!(
        out.lines().any(|l| l == line),
        "missing {line:?} in:\n{out}"
    );
}

/// Both sides: on no nothing is written anywhere; on yes the required checks are set and the
/// ruleset is created, after the kept items.
#[test]
fn no_writes_nothing_and_yes_sets_the_checks_and_creates_the_ruleset() {
    let org = Org::new("shop");
    let out = org.setup("n\n");
    has_line(
        &out,
        "3. required_checks of shop: lint,tests (what main requires; now not set)",
    );
    has_line(&out, &format!("4. {RULESET}"));
    has_line(
        &out,
        "Items 3 to 4 are applied after the rest, each on its own: one that fails is said and changes nothing else.",
    );
    assert!(out.contains("Apply 1 to 4? [y/N] "), "{out}");
    assert!(org.posts().is_empty(), "{:?}", org.posts());
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'config_set'"),
        1,
        "only the test's own language setting"
    );
    assert_eq!(
        org.count("SELECT count(*) FROM commands WHERE verb = 'project'"),
        0
    );
    assert_eq!(org.checks(), Value::Null);

    let out = org.setup("y\n");
    for i in 1..=4 {
        has_line(&out, &format!("Applied {i}."));
    }
    assert_eq!(org.checks(), json!("lint,tests"));
    let posts = org.posts();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert!(
        posts[0].starts_with("api -X POST repos/acme/shop/rulesets --input "),
        "{posts:?}"
    );
    let file = posts[0].rsplit(' ').next().unwrap();
    assert!(!Path::new(file).exists(), "the body file {file} is left");
    let body = org.body();
    assert_eq!(body["target"], "branch");
    assert_eq!(body["enforcement"], "active");
    assert_eq!(body["bypass_actors"], json!([]));
    assert_eq!(
        body["conditions"]["ref_name"]["include"],
        json!(["~DEFAULT_BRANCH"])
    );
    assert_eq!(
        body["rules"],
        json!([{"type": "deletion"}, {"type": "non_fast_forward"}])
    );
    // The kept items first, then the checks, then the ruleset.
    let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("no {s:?} in:\n{out}"));
    assert!(at("Applied 2.") < at("Applied 3."), "{out}");
    assert!(at("Applied 3.") < at("Applied 4."), "{out}");
}

/// GitHub refuses the ruleset: it is said, and what was applied before stays.
#[test]
fn a_refused_ruleset_is_said_and_changes_nothing_else() {
    let org = Org::new("refused");
    org.post_fails("gh: Validation Failed (HTTP 422)\n");
    let out = org.setup("y\n");
    for i in 1..=3 {
        has_line(&out, &format!("Applied {i}."));
    }
    assert!(
        out.lines().any(|l| l.starts_with("Not applied 4: ")
            && l.contains("HTTP 422")
            && l.ends_with("Nothing else changed by it.")),
        "{out}"
    );
    assert!(!out.contains("Applied 4."), "{out}");
    assert_eq!(org.checks(), json!("lint,tests"));
    assert_eq!(
        org.count("SELECT count(*) FROM commands WHERE verb = 'project'"),
        1
    );
}

/// A failure that does not show GitHub's refusal may still have made the ruleset: not known.
#[test]
fn a_ruleset_call_that_ends_without_an_answer_is_not_known() {
    let org = Org::new("unknown");
    org.post_fails("gh: connection reset\n");
    let out = org.setup("y\n");
    assert!(
        out.lines()
            .any(|l| l.starts_with("Not known whether 4 was applied: ")
                && l.contains("connection reset")
                && l.ends_with(
                    "Look at the repository's rulesets before you run makiba setup again."
                )),
        "{out}"
    );
    assert_eq!(org.posts().len(), 1);
}

/// The kept items refused: neither extra item is tried.
#[test]
fn a_refused_apply_tries_neither_extra_item() {
    let org = Org::new("stopped");
    let mut inner = org.door_fn();
    let mut door = |verb: &str, args: Value| {
        if verb == "setup" && args["action"] == "apply" {
            return Err((ErrorKind::Conflict, "no apply here".to_string()));
        }
        inner(verb, args)
    };
    let (r, out) = org.run_with("y\n", &mut door);
    assert_eq!(
        r,
        Err((ErrorKind::Conflict, "no apply here".to_string())),
        "{out}"
    );
    assert!(org.posts().is_empty(), "{:?}", org.posts());
    assert_eq!(org.checks_set(), 0);
}

/// A check added in between is not replaced unseen; the ruleset is still made.
#[test]
fn checks_set_in_between_are_kept() {
    let org = Org::new("between");
    let mut inner = org.door_fn();
    let mut door = |verb: &str, args: Value| {
        if verb == "config" && args["key"] == "required_checks" && args["action"] == "set" {
            inner(
                "config",
                json!({"action": "set", "key": "required_checks", "value": "extra,lint",
                       "project": "between"}),
            )?;
        }
        inner(verb, args)
    };
    let (r, out) = org.run_with("y\n", &mut door);
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("Not applied 3: conflict: ")
                && l.ends_with("Nothing else changed by it.")),
        "{out}"
    );
    assert_eq!(org.checks(), json!("extra,lint"));
    has_line(&out, "Applied 4.");
    assert_eq!(org.posts().len(), 1);
}

/// The door alone: a set of `required_checks` with `expect` is refused when the stored value
/// differs, and appends nothing; without `expect` it sets as before.
#[test]
fn the_door_compares_an_expected_required_checks() {
    let org = Org::new("door");
    let set = |args: Value| {
        org.door
            .handle(Some(&org.person), "config", args, None, false)
            .map_err(|e| e.kind)
    };
    let r = set(
        json!({"action": "set", "key": "required_checks", "value": "tests",
                       "project": "door", "expect": "lint"}),
    );
    assert_eq!(r.err(), Some(ErrorKind::Conflict));
    assert_eq!(org.checks_set(), 0);
    let r = set(
        json!({"action": "set", "key": "required_checks", "value": "tests",
                       "project": "door", "expect": ""}),
    );
    assert!(r.is_ok(), "{r:?}");
    let r = set(
        json!({"action": "set", "key": "required_checks", "value": "lint",
                       "project": "door"}),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.checks(), json!("lint"));
}

/// Only the ruleset left: the door's apply is not asked, and the ruleset is made.
#[test]
fn a_ruleset_alone_is_made_without_the_doors_apply() {
    let org = Org::new("alone");
    org.registered();
    org.set("required_checks", "lint,tests", Some("alone"));
    org.set("merge_approval_mode", "human", Some("alone"));
    org.set("repository_mode", "adapt", Some("alone"));
    let out = org.setup("y\n");
    has_line(&out, &format!("1. {RULESET}"));
    // The answer is not echoed, so the result follows the question on its line.
    has_line(&out, "Apply 1? [y/N] Applied 1.");
    assert_eq!(org.posts().len(), 1);
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'setup_applied'"),
        0
    );
}

/// The history rules there and the checks as the project expects: neither item.
#[test]
fn nothing_extra_when_github_holds_both() {
    let org = Org::new("held");
    org.registered();
    org.set("required_checks", "tests,lint", Some("held"));
    org.set("merge_approval_mode", "human", Some("held"));
    org.rules(json!([{"type": "deletion"}, {"type": "non_fast_forward"},
                     {"type": "required_status_checks", "parameters": {
                         "required_status_checks": [{"context": "lint"}]}}]));
    let out = org.setup("y\n");
    assert!(out.contains("Nothing to apply."), "{out}");
    assert!(!out.contains("ruleset of main on GitHub"), "{out}");
    assert!(!out.contains("required_checks of"), "{out}");
    assert!(org.posts().is_empty());
}

/// A check the project expects that GitHub no longer requires is never dropped by setup.
#[test]
fn an_expected_check_is_never_dropped() {
    let org = Org::new("lifted");
    org.registered();
    org.set("required_checks", "acceptance,tests", Some("lifted"));
    let out = org.setup("n\n");
    assert!(!out.contains("required_checks of"), "{out}");
}

/// A name that the setting would not keep as it is (here a leading space) is not proposed.
#[test]
fn a_name_the_setting_would_change_is_not_proposed() {
    let org = Org::new("spaced");
    org.answer(
        "/branches/main/protection/required_status_checks",
        r#"{"contexts": [" tests"]}"#,
    );
    let out = org.setup("n\n");
    assert!(!out.contains("required_checks of"), "{out}");
    has_line(&out, &format!("3. {RULESET}"));
}

/// The app line: once and last, on yes, on no, and when setup ends with an error.
#[test]
fn the_app_line_comes_once_and_last() {
    let org = Org::new("app");
    let gh = org.gh.display().to_string();
    for typed in ["n\n", "y\n"] {
        let mut door = org.door_fn();
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = setup::run_then_app(
            &org.repo(),
            None,
            &gh,
            &mut door,
            &mut input,
            &mut out,
            &mut err,
        );
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        assert_eq!(out.matches(APP).count(), 1, "{out}");
        assert_eq!(out.trim_end().lines().last(), Some(APP), "{out}");
        assert!(err.is_empty());
    }
    let mut inner = org.door_fn();
    let mut door = |verb: &str, args: Value| {
        if verb == "setup" && args["action"] == "apply" {
            return Err((ErrorKind::Conflict, "no apply here".to_string()));
        }
        inner(verb, args)
    };
    let mut input = std::io::Cursor::new(b"y\n".to_vec());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let r = setup::run_then_app(
        &org.repo(),
        None,
        &gh,
        &mut door,
        &mut input,
        &mut out,
        &mut err,
    );
    assert!(r.is_err());
    let out = String::from_utf8(out).unwrap();
    assert_eq!(out.matches(APP).count(), 1, "{out}");
    assert_eq!(out.trim_end().lines().last(), Some(APP), "{out}");
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "makiba: conflict: no apply here\n"
    );
}
