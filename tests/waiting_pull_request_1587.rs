//! Issue 1587: a pull request whose checks passed and that nothing moves is shown as waiting, with
//! what it waits for where known. `status` gives such a `pull_requests[]` entry a `waiting` object
//! (absent otherwise), `makiba status` lists it, and the screen row says so. The line goes when
//! something moves again.
//!
//! No `makibad` runs here: the ledger is written with `StateWriter` and read back.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const REPO: &str = "acme/widget";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        Org { _tmp: tmp, root, w }
    }

    /// A run in `review` whose pull request `pr` has passed its checks at `head(pr)`.
    fn passed(&self, pr: i64) {
        self.run(pr, "review");
        self.event(
            pr,
            "pr_opened",
            json!({"repo": REPO, "pr": pr, "head_oid": head(pr)}),
        );
        self.ci(pr, "passed");
    }

    fn run(&self, pr: i64, status: &str) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: &task(pr),
                project_slug: "acme",
                title: Some("A change"),
                status: Some(status),
                ..Default::default()
            })
            .unwrap();
    }

    fn event(&self, pr: i64, kind: &str, payload: Value) {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(&task(pr)),
                ..Default::default()
            })
            .unwrap();
    }

    fn ci(&self, pr: i64, status: &str) {
        self.event(
            pr,
            "ci_completed",
            json!({"repo": REPO, "pr": pr, "head_oid": head(pr), "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1}),
        );
    }

    fn command(&self, actor: &str, verb: &str, args: Value, status: &str, result: Value) {
        self.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                [actor, verb, &args.to_string(), status, &result.to_string()],
            )
            .unwrap();
    }

    /// A merge request of the head that was refused.
    fn refused(&self, pr: i64) {
        self.command(
            "secretary",
            "merge",
            json!({"action": "request", "repo": REPO, "pr": pr, "head": head(pr),
                   "method": "squash"}),
            "rejected",
            json!({}),
        );
    }

    /// The gate's record of the head, with the keys of `more`.
    fn gate(&self, pr: i64, more: Value) {
        let mut payload = json!({"repo": REPO, "pr": pr, "head": head(pr), "task": task(pr),
                                 "allow": false});
        for (k, v) in more.as_object().unwrap() {
            payload[k] = v.clone();
        }
        self.event(pr, "acceptance_gate", payload);
    }

    fn diff_review(&self, pr: i64) {
        self.command(
            &makiba::spec::worker_agent_id(&task(pr)),
            "review",
            json!({"kind": "diff"}),
            "done",
            json!({"result": {"kind": "diff", "verdict": "passed", "head": head(pr)}}),
        );
    }

    fn readiness(&self, pr: i64, verdict: &str, waiting: bool) {
        self.event(
            pr,
            "queue_readiness",
            json!({"repo": REPO, "pr": pr, "head_oid": head(pr), "verdict": verdict,
                   "waiting": waiting}),
        );
    }

    fn pending(&self, pr: i64, status: &str, context: Value) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', 'Merge it?', ?2, ?3)",
                [&task(pr), &context.to_string(), status],
            )
            .unwrap();
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.root.join("state/state.db")).unwrap()
    }

    /// The `waiting` of the entry of `pr` in `pull_requests[]`, if it has the key.
    fn waiting(&self, pr: i64) -> Option<Value> {
        let s = self.status();
        entry(&s["pull_requests"], pr).get("waiting").cloned()
    }

    /// What the entry of `pr` waits for, each as its `what`.
    fn waits_for(&self, pr: i64) -> Vec<String> {
        let w = self
            .waiting(pr)
            .unwrap_or_else(|| panic!("pull request {pr} is not shown as waiting"));
        w["for"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["what"].as_str().unwrap().to_string())
            .collect()
    }

    /// The screen's row of `pr` in `lang`.
    fn row(&self, pr: i64, lang: &str) -> Value {
        let model = screen::model(&self.status(), 0, &Words::new(lang));
        entry(&model["pull_requests"], pr).clone()
    }

    /// What `makiba status` prints.
    fn printed(&self) -> String {
        let out = Command::new(MAKIBA)
            .arg("status")
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

fn task(pr: i64) -> String {
    format!("t-{pr}")
}

fn head(pr: i64) -> String {
    format!("{pr:040}")
}

fn entry(list: &Value, pr: i64) -> &Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|p| p["pr"] == json!(pr))
        .unwrap_or_else(|| panic!("no pull request {pr}: {list}"))
}

#[test]
fn a_refused_request_under_a_merge_order_is_shown_with_what_goes_first() {
    let org = Org::new();
    org.passed(7);
    org.event(
        7,
        "merge_order_set",
        json!({"repo": REPO, "pr": 7, "after": "pr", "number": 3, "reason": "first",
               "by": "person"}),
    );
    org.refused(7);
    assert_eq!(
        org.waiting(7),
        Some(json!({
            "words": "checks passed \u{b7} waiting",
            "for": [{"what": "pr", "number": 3, "words": "after pull request #3"}]
        }))
    );
    for (lang, said) in [
        ("en", "checks passed \u{b7} waiting"),
        ("ja", "CI \u{901a}\u{904e}\u{30fb}\u{5f85}\u{6a5f}\u{4e2d}"),
    ] {
        let r = org.row(7, lang);
        assert_eq!(r["words"], said, "{r}");
        assert_eq!(r["row"]["state_words"], said, "{r}");
        assert_eq!(r["row"]["state"], "checks_passed", "{r}");
        let order = Words::new(lang).fill("pr.order.pr", &[("n", "3".to_string())]);
        let detail = r["row"]["detail"].as_str().unwrap();
        assert!(detail.contains(&order), "{detail}");
    }
    let text = org.printed();
    assert!(
        text.contains(
            "  acme/widget#7 (task t-7): checks passed \u{b7} waiting, after pull request #3\n"
        ),
        "{text}"
    );
}

/// The pull request the gate's own order waited for is named while makiba follows it open.
#[test]
fn the_gates_order_names_a_pull_request_only_while_it_is_open() {
    let org = Org::new();
    org.passed(3);
    org.passed(7);
    org.refused(7);
    org.gate(
        7,
        json!({"merge_order": {"waits_for": [{"pr": 3}], "not_read": []}}),
    );
    assert_eq!(org.waits_for(7), ["pr"]);
    org.event(
        3,
        "pr_merged",
        json!({"repo": REPO, "pr": 3, "head_oid": head(3), "merged_via": "gate"}),
    );
    assert_eq!(org.waits_for(7), Vec::<String>::new());
}

#[test]
fn a_missing_review_is_named_until_a_review_of_the_head_passes() {
    let org = Org::new();
    org.passed(7);
    org.refused(7);
    org.gate(7, json!({"review": {"state": "none"}}));
    assert_eq!(
        org.waiting(7).unwrap()["for"],
        json!([{"what": "review", "state": "none", "words": "no review"}])
    );
    org.diff_review(7);
    assert_eq!(org.waits_for(7), Vec::<String>::new());
    // A later request refused before the gate ran brings no old reason back.
    org.refused(7);
    assert_eq!(org.waits_for(7), Vec::<String>::new());
}

#[test]
fn what_only_the_web_can_land_a_hold_and_a_conflict_are_named() {
    let org = Org::new();
    org.passed(7);
    org.refused(7);
    org.gate(
        7,
        json!({"language_check": {"paths": ["tools/check_language.py"], "question": null,
                                  "approved": null}}),
    );
    assert_eq!(
        org.waiting(7).unwrap()["for"],
        json!([{"what": "web", "words": "Merge on GitHub"}])
    );

    org.passed(8);
    org.event(
        8,
        "merge_held",
        json!({"keep": true, "task_id": "t-8", "repo": REPO, "pr": 8, "head": head(8)}),
    );
    assert_eq!(
        org.waiting(8).unwrap()["for"],
        json!([{"what": "hold", "words": "on hold"}])
    );

    org.passed(9);
    org.event(
        9,
        "pr_read",
        json!({"repo": REPO, "pr": 9, "head_oid": head(9), "merge_state": "conflict"}),
    );
    org.readiness(9, "update", false);
    assert_eq!(org.waits_for(9), ["merge_state"]);
    // The merge state is in the screen row once.
    let detail = org.row(9, "en")["row"]["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        detail.matches("conflicts with its base").count(),
        1,
        "{detail}"
    );

    org.passed(10);
    org.readiness(10, "unknown", false);
    assert_eq!(org.waits_for(10), Vec::<String>::new());
}

#[test]
fn a_pull_request_something_still_moves_is_not_shown_as_waiting() {
    let org = Org::new();
    // makibad has not judged it yet.
    org.passed(1);
    // makibad is about to ask for it.
    org.passed(2);
    org.readiness(2, "ready", false);
    // A worker is on it.
    org.passed(3);
    org.refused(3);
    org.run(3, "in_use");
    // The person has a card for it.
    org.passed(4);
    org.refused(4);
    org.pending(4, "open", json!({"repo": REPO, "pr": 4, "head": head(4)}));
    org.passed(5);
    org.refused(5);
    org.pending(
        5,
        "escalated",
        json!({"hand": true, "repo": REPO, "pr": 5, "head": head(5)}),
    );
    // A merge is under way.
    org.passed(6);
    org.refused(6);
    org.event(
        6,
        "merge_attempted",
        json!({"repo": REPO, "pr": 6, "head": head(6)}),
    );
    // An update runs.
    org.passed(7);
    org.refused(7);
    org.command(
        "makibad",
        "update",
        json!({"task": "t-7"}),
        "accepted",
        json!({}),
    );
    // The watch moves it itself.
    org.passed(8);
    org.refused(8);
    org.readiness(8, "hold", false);
    org.passed(9);
    org.refused(9);
    org.readiness(9, "update", true);
    // Its checks did not pass.
    org.passed(10);
    org.refused(10);
    org.ci(10, "failed");
    for pr in 1..=10 {
        assert_eq!(org.waiting(pr), None, "pull request {pr}");
    }
    let text = org.printed();
    assert!(!text.contains("waiting"), "{text}");
}

#[test]
fn the_line_goes_when_the_wait_is_over() {
    let org = Org::new();
    for pr in [1, 2, 3] {
        org.passed(pr);
        org.refused(pr);
        assert!(org.waiting(pr).is_some(), "pull request {pr}");
    }
    org.event(
        1,
        "merge_attempted",
        json!({"repo": REPO, "pr": 1, "head": head(1)}),
    );
    assert_eq!(org.waiting(1), None);
    org.event(
        2,
        "fix_pushed",
        json!({"repo": REPO, "pr": 2, "head_oid": head(20)}),
    );
    assert_eq!(org.waiting(2), None);
    org.event(
        3,
        "pr_merged",
        json!({"repo": REPO, "pr": 3, "head_oid": head(3), "merged_via": "hand"}),
    );
    assert_eq!(org.waiting(3), None);
}
