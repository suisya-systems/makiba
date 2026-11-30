//! Issue 648 (docs/design/acceptance-approval.md 4.4 (1)): a stamped column-0 line of the
//! acceptance job's log that starts with `acceptance-check: approvable` and is not exactly
//! `approvable changed <t>` or `approvable ignored <t> <digits>` refuses the log as malformed,
//! the bare form included, instead of being skipped as display text.
//!
//! The gate's functions run on a real git repository; `gh` is a stand-in script (made through
//! tests/common/exe.rs) answering from files of the test's folder. The log has the form of a
//! downloaded Actions job log: a byte order mark, then every line after a runner timestamp.

mod common;

use makiba::daemon::gate::{self, Ci, Reject, Verdict};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-28T03:00:00Z";
const ACTIONS: i64 = 15368;
const STAMP: &str = "2026-11-28T03:04:23.8170690Z";
const HUMAN: &str = "acceptance-check: tests/answer.rs changed after the test commit (declared tests, paths the test commit changed, test infrastructure by file name anywhere, test files outside tests/common/ and tests/fixtures/, .github/ and this script are protected)";
const APPROVABLE: &str = "acceptance-check: approvable changed tests/answer.rs";

/// The stand-in for `gh`, answering from the folder `@DIR@`: a job's log from `log.<id>`, every
/// other call from `<sha>.<kind>`, the lines `--jq` prints.
const STAND_IN: &str = r#"#!/bin/sh
d='@DIR@'
if [ "$2" = "--paginate" ]; then ep=$3; else ep=$2; fi
case "$ep" in
  */actions/jobs/*/logs)
    id=${ep#*/actions/jobs/}; id=${id%%/*}
    cat "$d/log.$id"; exit 0 ;;
  *check-runs?filter=all*) kind=checks ;;
  *check-runs*) kind=surface ;;
  */status*) kind=status ;;
  *event=pull_request*) kind=runs ;;
  */actions/runs*) kind=going ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
case "$ep" in
  */commits/*) sha=${ep#*/commits/}; sha=${sha%%/*} ;;
  *) sha=${ep#*head_sha=}; sha=${sha%%&*} ;;
esac
if [ -e "$d/$sha.$kind" ]; then cat "$d/$sha.$kind"; fi
exit 0
"#;

static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        // SAFETY: set once, before this file's tests read the environment.
        unsafe { std::env::set_var(gate::READ_WAIT_ENV, "0") };
    });
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One pull request: the repository, the stand-in's folder and program, the base, and a head
/// that edits the declared `tests/answer.rs` after the test commit, its acceptance check failed.
struct World {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    gh: PathBuf,
    program: String,
    base: String,
    head: String,
}

impl World {
    fn new() -> World {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        let gh = tmp.path().join("gh");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&gh).unwrap();
        let program = tmp.path().join("gh-stand-in");
        common::exe::write(&program, STAND_IN.replace("@DIR@", gh.to_str().unwrap()));
        git(&dir, &["init", "-q", "-b", "main"]);
        let mut w = World {
            _tmp: tmp,
            dir,
            gh,
            program: program.to_str().unwrap().to_string(),
            base: String::new(),
            head: String::new(),
        };
        w.base = w.commit(
            "base",
            &[
                ("src/lib.rs", "pub fn answer() -> u32 { 41 }\n"),
                (".github/acceptance-check", "acceptance\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
                ("scripts/acceptance-check.sh", "#!/bin/sh\necho base\n"),
            ],
        );
        git(&w.dir, &["checkout", "-q", "-b", "feature"]);
        w.commit(
            "test\n\nAcceptance-Test: tests/answer.rs\nCo-Authored-By: t <t@example.com>",
            &[("tests/answer.rs", "#[test]\nfn a() {}\n")],
        );
        w.commit("fix", &[("src/lib.rs", "pub fn answer() -> u32 { 42 }\n")]);
        w.head = w.commit(
            "edit the declared test",
            &[("tests/answer.rs", "#[test]\nfn a() { assert!(true) }\n")],
        );
        w.failed_acceptance();
        w
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (p, text) in files {
            let path = self.dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            git(&self.dir, &["add", p]);
        }
        git(&self.dir, &["commit", "-q", "-m", msg]);
        git(&self.dir, &["rev-parse", "HEAD"])
    }

    /// The stand-in's answer of one call at the head: the lines `--jq` would print.
    fn answer(&self, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{}.{kind}", self.head)), text).unwrap();
    }

    /// CI at the head: `acceptance` (job 501) failed, `tests` succeeded.
    fn failed_acceptance(&self) {
        let runs = [("acceptance", "failure", 501), ("tests", "success", 502)];
        let checks: Vec<Value> = runs
            .iter()
            .map(|(name, c, id)| {
                json!({"app": ACTIONS, "name": name, "conclusion": c, "completed_at": T1,
                       "suite": 1, "id": id})
            })
            .collect();
        self.answer("checks", &checks);
        let surface: Vec<Value> = runs
            .iter()
            .map(|(name, c, id)| {
                json!({"name": name, "status": "completed", "conclusion": c, "id": id,
                       "app": "github-actions"})
            })
            .collect();
        self.answer("surface", &surface);
        self.answer(
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
        self.answer("going", &[json!({"status": "completed"})]);
        self.answer("status", &[]);
    }

    /// Job 501's log: the given lines, after a byte order mark, each after a runner timestamp.
    fn log(&self, lines: &[&str]) {
        let mut text = String::from("\u{feff}");
        for l in lines {
            text.push_str(&format!("{STAMP} {l}\n"));
        }
        std::fs::write(self.gh.join("log.501"), text).unwrap();
    }

    /// `evaluate_failed` at the head.
    fn judge(&self) -> (Result<(), Reject>, Verdict) {
        let mut ci = Ci::new(&self.program);
        let mut v = Verdict {
            base: self.base.clone(),
            head: self.head.clone(),
            ..Default::default()
        };
        let r = gate::evaluate_failed(
            &self.dir, &self.base, &self.head, "o/r", None, &mut ci, &mut v,
        );
        (r, v)
    }
}

fn refused_malformed(r: &Result<(), Reject>) {
    match r {
        Ok(()) => panic!("allowed, expected a refusal as malformed"),
        Err(Reject(why)) => assert!(why.contains("malformed"), "{why}"),
    }
}

#[test]
fn a_bare_approvable_line_refuses_the_log_as_malformed() {
    let w = World::new();
    w.log(&[
        HUMAN,
        APPROVABLE,
        "acceptance-check: approvable",
        "ACCEPTANCE: fail",
    ]);
    refused_malformed(&w.judge().0);
}

#[test]
fn an_approvable_line_without_its_space_refuses_the_log_as_malformed() {
    let w = World::new();
    w.log(&[
        HUMAN,
        APPROVABLE,
        "acceptance-check: approvablechanged tests/answer.rs",
        "ACCEPTANCE: fail",
    ]);
    refused_malformed(&w.judge().0);
}

#[test]
fn the_valid_record_alone_is_still_allowed() {
    let w = World::new();
    w.log(&[HUMAN, APPROVABLE, "ACCEPTANCE: fail"]);
    let (r, v) = w.judge();
    assert_eq!(r, Ok(()), "{}", v.reason);
    assert_eq!(v.result, "passed");
    assert_eq!(
        v.acceptance_failures,
        vec!["changed tests/answer.rs".to_string()]
    );
}
