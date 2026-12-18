//! Issue 2328: `makiba setup` lists every requirement of the repository once, each saying found,
//! not found or not known, and what is lost without it under both modes while `repository_mode`
//! is unset. A repository with none of them gets every line with its loss words; one with all of
//! them gets no loss line, the two that only a question can decide excepted.
//!
//! The door runs in this process; `gh` is a stand-in script that answers each `api` path from a
//! file (as tests/setup_readiness.rs does).

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use makiba::words::Words;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const IDS: [&str; 12] = [
    "history_rules",
    "required_checks",
    "merge_queue",
    "ci_on_pull_requests",
    "ci_fails_at_test_commit",
    "acceptance_check",
    "acceptance_approvers",
    "trust_list",
    "check_paths",
    "serial_folders",
    "github_changes",
    "github_reads",
];

fn goals() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before this file's tests read it.
        unsafe { std::env::set_var("MAKIBA_GOALS_DIR", dir.path()) };
        dir
    });
}

struct Org {
    _tmp: tempfile::TempDir,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    repo: String,
    _ghdir: tempfile::TempDir,
}

impl Org {
    fn new(name: &str, info: &str, paths: &[&str]) -> Org {
        goals();
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("setup-requirements-gh");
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
            door,
            person,
            gh,
            answers,
            repo: format!("acme/{name}"),
            _ghdir: ghdir,
        };
        org.answer("", info);
        let tree: Vec<Value> = paths
            .iter()
            .map(|p| json!({"path": p, "type": "blob"}))
            .collect();
        org.answer(
            "/git/trees/main?recursive=1",
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        org.door
            .handle(
                Some(&org.person),
                "config",
                json!({"action": "set", "key": "conversation_language", "value": "en"}),
                None,
                false,
            )
            .map_err(|e| e.message)
            .unwrap();
        org
    }

    fn answer(&self, path: &str, body: &str) {
        let name: String = format!("repos/{}{path}", self.repo)
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    fn fail(&self, path: &str, error: &str) {
        let name: String = format!("repos/{}{path}", self.repo)
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(format!("{name}.err")), error).unwrap();
    }

    /// `makiba setup`, answered no. What it printed.
    fn setup(&self) -> String {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(b"n\n".to_vec());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r: Result<(), (ErrorKind, String)> =
            setup::run(&self.repo, None, &gh, &mut door, &mut input, &mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        out
    }
}

/// The lines of `out` that start with `- <name>: `.
fn lines_of<'a>(out: &'a str, id: &str, w: &Words) -> Vec<&'a str> {
    let start = format!("- {}: ", w.get(&format!("setup.req.{id}.name")));
    out.lines().filter(|l| l.starts_with(&start)).collect()
}

/// The loss words of `id` under both modes, as the line says them.
fn loss(id: &str, w: &Words) -> String {
    let of = |m: &str| w.get(&format!("setup.req.{id}.{m}"));
    if of("adapt") == of("limits") {
        of("adapt")
    } else {
        w.fill(
            "setup.req.both",
            &[("adapt", of("adapt")), ("limits", of("limits"))],
        )
    }
}

#[test]
fn a_repository_with_none_of_them_gets_every_line_once_with_what_it_loses() {
    let org = Org::new("bare", r#"{"default_branch": "main"}"#, &["README.md"]);
    org.answer("/rules/branches/main", "[]\n");
    org.fail(
        "/branches/main/protection/required_status_checks",
        "gh: Branch not protected (HTTP 404)\n",
    );
    let out = org.setup();
    let w = Words::new("en");
    let state = |s: &str| w.get(&format!("setup.req.state.{s}"));
    // What the read can tell: not found; the push right is not said by GitHub: not known.
    let expected = [
        ("history_rules", "missing"),
        ("required_checks", "missing"),
        ("merge_queue", "missing"),
        ("ci_on_pull_requests", "missing"),
        ("ci_fails_at_test_commit", "missing"),
        ("acceptance_check", "missing"),
        ("acceptance_approvers", "missing"),
        ("trust_list", "missing"),
        ("check_paths", "missing"),
        ("serial_folders", "missing"),
        ("github_changes", "unknown"),
        // "Branch not protected" is an answer, so the protection reads.
        ("github_reads", "found"),
    ];
    for (id, st) in expected {
        let found = lines_of(&out, id, &w);
        assert_eq!(found.len(), 1, "{id} once in:\n{out}");
        let name = w.get(&format!("setup.req.{id}.name"));
        let line = if st == "found" {
            format!("- {name}: {}", state(st))
        } else {
            format!(
                "- {}",
                w.fill(
                    "setup.req.line.loss",
                    &[("name", name), ("state", state(st)), ("loss", loss(id, &w))],
                )
            )
        };
        assert_eq!(found[0], line, "{id} in:\n{out}");
    }
    // A requirement the files cannot show, with no CI at all, is not a question.
    assert!(!out.contains(&w.get("setup.req.ci_fails_at_test_commit.question")));
}

#[test]
fn a_repository_with_all_of_them_has_no_loss_line() {
    let org = Org::new(
        "full",
        r#"{"default_branch": "main", "permissions": {"push": true}}"#,
        &[
            ".github/workflows/ci.yml",
            ".github/acceptance-check",
            ".github/acceptance-approvers",
            ".github/trust-paths",
            ".github/check-paths",
            ".github/serial-folders",
        ],
    );
    org.answer(
        "/rules/branches/main",
        &format!(
            "{}\n",
            json!([{"type": "deletion"}, {"type": "non_fast_forward"}, {"type": "merge_queue"}])
        ),
    );
    org.answer(
        "/branches/main/protection/required_status_checks",
        r#"{"contexts": ["tests"]}"#,
    );
    org.answer(
        "/contents/.github/acceptance-check?ref=main",
        "acceptance\n",
    );
    let out = org.setup();
    let w = Words::new("en");
    assert!(!out.contains("Lost without it"), "{out}");
    for id in IDS {
        assert_eq!(lines_of(&out, id, &w).len(), 1, "{id} once in:\n{out}");
    }
    // The two that only the person can say are asked, each with what "no" loses.
    for id in ["ci_on_pull_requests", "ci_fails_at_test_commit"] {
        let line = lines_of(&out, id, &w)[0];
        assert!(line.contains(&w.get("setup.req.state.ask")), "{line}");
        assert!(line.contains(&loss(id, &w)), "{line}");
    }
    let question = w.get("setup.req.ci_fails_at_test_commit.question");
    assert!(
        out.lines().any(|l| l.starts_with(&format!("- {question}"))
            && l.contains(&loss("ci_fails_at_test_commit", &w))),
        "no question in:\n{out}"
    );
    for id in IDS {
        if !["ci_on_pull_requests", "ci_fails_at_test_commit"].contains(&id) {
            let line = lines_of(&out, id, &w)[0];
            assert!(line.ends_with(&w.get("setup.req.state.found")), "{line}");
        }
    }
}

#[test]
fn every_requirement_has_its_words_in_both_languages() {
    let keys = Words::keys("ja");
    let mut wanted: Vec<String> = ["line", "line.loss", "line.ask", "both", "if_no"]
        .iter()
        .map(|k| format!("setup.req.{k}"))
        .collect();
    wanted.extend(
        ["found", "missing", "unknown", "ask"]
            .iter()
            .map(|k| format!("setup.req.state.{k}")),
    );
    for id in IDS {
        for part in ["name", "adapt", "limits"] {
            wanted.push(format!("setup.req.{id}.{part}"));
        }
    }
    wanted.push("setup.req.ci_fails_at_test_commit.question".into());
    for key in wanted {
        assert!(keys.contains(&key.as_str()), "{key} has no Japanese row");
    }
}
