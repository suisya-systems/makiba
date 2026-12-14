//! Issue 1985: a hold shows on the person's screen, with what ends it.
//!
//! `status --json` `pull_requests[].hold` is null, or the hold that stands on an open pull
//! request (as `auto_merge::standing_hold` reads it): its event id, by, reason and what ends it
//! (`ends`: `lift`; `pr` or `issue` with the number it waits for; `answer` with the pending entry
//! while the person has not answered; `answered_no` with that entry once the person said no). The
//! screen model's pull-request row says what ends it in its detail, in English and Japanese
//! (`pr.hold.*`), and says nothing of a hold after its end. Where a stalled head's `waiting` names
//! the hold, its "on hold" is not shown beside the hold's own words.
//!
//! The harness is `tests/hold_until_landed_1810.rs`'s: the door is called in process on a fresh
//! state.db, and the PR watch runs its pass in this process against a stand-in `gh` that answers
//! pull request 2 as merged and the held pull request 5 as open. No makibad loop runs.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, Role};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(60);
const SLUG: &str = "p1985";
const REPO: &str = "o/p1985";
/// The pull request that lands: it builds Issue 7.
const LANDS: i64 = 2;
const HEAD2: &str = "2222222222222222222222222222222222222222";
/// The held pull request: it stays open.
const HELD: i64 = 5;
const HEAD5: &str = "5555555555555555555555555555555555555555";
const NOW: i64 = 1_797_000_000_000;

/// The PR watch's read: pull request 2 merged, any other open at head 5; CI still running.
const STAND_IN: &str = r#"#!/bin/sh
merged='{"state":"MERGED","mergedAt":"2026-12-10T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"2222222222222222222222222222222222222222","mergeCommit":{"oid":"3333333333333333333333333333333333333333"},"title":"T"}'
open='{"state":"OPEN","mergedAt":null,"mergedBy":null,"headRefOid":"5555555555555555555555555555555555555555","mergeCommit":null,"title":"T","mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","isDraft":false,"isInMergeQueue":false,"mergeQueueEntry":null,"timelineItems":{"nodes":[]}}'
case "$*" in
  *timelineItems*number=2\ *|*timelineItems*number=2)
    echo "{\"data\":{\"repository\":{\"pullRequest\":$merged}}}" ;;
  *timelineItems*)
    echo "{\"data\":{\"repository\":{\"pullRequest\":$open}}}" ;;
  "pr view 2"*) echo "$merged" ;;
  "pr view"*) echo "$open" ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in `gh` and the environment, once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
            std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    watch: PrWatch,
    secretary: String,
    person: String,
}

impl Org {
    /// Project `p1985` with runs `lands` (pull request 2, which builds Issue 7) and `a` (pull
    /// request 5, open).
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/{REPO}")))
            .unwrap();
        for task in ["lands", "a"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: SLUG,
                title: Some(task),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "UPDATE runs SET issue_refs = ?1 WHERE task_id = 'lands'",
                [json!([format!("{SLUG}#7")]).to_string()],
            )
            .unwrap();
        prwatch::register(&w, "pr_opened", "lands", REPO, LANDS, HEAD2).unwrap();
        prwatch::register(&w, "pr_opened", "a", REPO, HELD, HEAD5).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            std::sync::Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            watch: PrWatch::from_env(),
            secretary,
            person,
        }
    }

    fn merge(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "merge", args, None, true)
    }

    fn hold(&self, more: Value) -> Value {
        let mut args = json!({"action": "hold", "task": "a", "reason": "B lands first"});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.merge(args)
            .unwrap_or_else(|e| panic!("hold refused: {e:?}"))
    }

    fn hold_for_person(&self, question: &str) -> Value {
        self.hold(json!({"for_person": true, "reason": question,
               "background": "The pull request is ready.",
               "if_yes": "makibad asks for its merge.", "if_no": "It stays held.",
               "recommend": "Yes.", "why": "The check passed."}))
    }

    fn answer(&self, id: i64, answer: &str) {
        self.door
            .handle(
                Some(&self.person),
                "answer",
                json!({"id": id, "answer": answer}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("answer refused: {e:?}"));
    }

    /// Run the PR watch until the landing of pull request 2 is recorded.
    fn land(&mut self) {
        let until = Instant::now() + WATCHDOG;
        while self.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'
               AND json_extract(payload_json, '$.pr') = {LANDS}"
        )) == 0
        {
            self.watch.pass(&self.w).unwrap();
            assert!(Instant::now() < until, "no landing recorded");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }

    /// The held pull request's entry of `pull_requests[]`.
    fn entry(&self) -> Value {
        let status = self.status();
        status["pull_requests"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["pr"] == json!(HELD))
            .cloned()
            .unwrap_or_else(|| panic!("no entry of pull request {HELD}: {status}"))
    }

    /// The detail of the held pull request's row in the screen model, in `language`.
    fn detail(&self, language: &str) -> String {
        detail_of(&self.status(), language)
    }

    /// The held pull request's lift by makibad, as `lift_holds_landed` writes it.
    fn lifted_by_makibad(&self, hold: i64) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'merge_hold_lifted' AND actor = 'makibad'
               AND json_extract(payload_json, '$.hold') = {hold}"
        ))
    }
}

/// The detail of pull request 5's row in the screen model of `status`, in `language`.
fn detail_of(status: &Value, language: &str) -> String {
    let m = screen::model(status, NOW, &Words::new(language));
    let row = m["pull_requests"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["pr"] == json!(HELD))
        .unwrap_or_else(|| panic!("no row of pull request {HELD}: {m}"));
    row["row"]["detail"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// No hold's words in either language: nothing held, and no "on hold".
fn assert_no_hold_words(org: &Org) {
    let en = org.detail("en");
    assert!(!en.contains("held"), "no hold words in English: {en}");
    let ja = org.detail("ja");
    assert!(
        !ja.contains("\u{4fdd}\u{7559}\u{4e2d}"),
        "no hold words in Japanese: {ja}"
    );
}

fn hold_id(answer: &Value) -> i64 {
    answer["hold"]
        .as_i64()
        .unwrap_or_else(|| panic!("no hold in {answer}"))
}

#[test]
fn an_ordinary_hold_shows_until_it_is_lifted() {
    let org = Org::new();
    assert_eq!(org.entry()["hold"], Value::Null, "{}", org.entry());
    assert_no_hold_words(&org);

    let hold = hold_id(&org.hold(json!({})));
    assert_eq!(
        org.entry()["hold"],
        json!({"event_id": hold, "by": "secretary", "reason": "B lands first",
               "ends": {"kind": "lift"}})
    );
    let en = org.detail("en");
    assert!(en.contains("held until lifted"), "{en}");
    let ja = org.detail("ja");
    assert!(
        ja.contains("\u{89e3}\u{9664}\u{307e}\u{3067}\u{4fdd}\u{7559}\u{4e2d}"),
        "{ja}"
    );

    org.merge(json!({"action": "lift", "task": "a"})).unwrap();
    assert_eq!(org.entry()["hold"], Value::Null, "{}", org.entry());
    assert_no_hold_words(&org);
}

#[test]
fn a_hold_until_a_pull_request_lands_shows_until_that_landing_lifts_it() {
    let mut org = Org::new();
    let hold = hold_id(&org.hold(json!({"after_pr": LANDS})));
    assert_eq!(
        org.entry()["hold"],
        json!({"event_id": hold, "by": "secretary", "reason": "B lands first",
               "ends": {"kind": "pr", "number": LANDS}})
    );
    let en = org.detail("en");
    assert!(en.contains("held until pull request #2 lands"), "{en}");
    let ja = org.detail("ja");
    assert!(
        ja.contains(
            "\u{30d7}\u{30eb}\u{30ea}\u{30af}\u{30a8}\u{30b9}\u{30c8} #2 \u{306e}\u{30de}\u{30fc}\u{30b8}\u{307e}\u{3067}\u{4fdd}\u{7559}\u{4e2d}"
        ),
        "{ja}"
    );

    org.land();
    // The words leave because the hold was lifted, not because the held pull request merged.
    assert_eq!(org.lifted_by_makibad(hold), 1);
    assert_eq!(
        org.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'
               AND json_extract(payload_json, '$.pr') = {HELD}"
        )),
        0
    );
    let entry = org.entry();
    assert_eq!(entry["state"], "open", "{entry}");
    assert_eq!(entry["hold"], Value::Null, "{entry}");
    assert_no_hold_words(&org);
}

#[test]
fn a_hold_until_an_issue_lands_shows_until_that_landing_lifts_it() {
    let mut org = Org::new();
    let hold = hold_id(&org.hold(json!({"after_issue": 7})));
    assert_eq!(
        org.entry()["hold"],
        json!({"event_id": hold, "by": "secretary", "reason": "B lands first",
               "ends": {"kind": "issue", "number": 7}})
    );
    let en = org.detail("en");
    assert!(en.contains("held until Issue #7 lands"), "{en}");
    let ja = org.detail("ja");
    assert!(
        ja.contains(
            "Issue #7 \u{306e}\u{30de}\u{30fc}\u{30b8}\u{307e}\u{3067}\u{4fdd}\u{7559}\u{4e2d}"
        ),
        "{ja}"
    );

    org.land();
    assert_eq!(org.lifted_by_makibad(hold), 1);
    let entry = org.entry();
    assert_eq!(entry["state"], "open", "{entry}");
    assert_eq!(entry["hold"], Value::Null, "{entry}");
    assert_no_hold_words(&org);
}

#[test]
fn a_hold_for_the_person_shows_the_entry_its_no_and_ends_at_a_yes() {
    let org = Org::new();
    let asked = org.hold_for_person("Land PR 5 once you checked it?");
    let (hold, first) = (hold_id(&asked), asked["pending_id"].as_i64().unwrap());
    assert_eq!(
        org.entry()["hold"],
        json!({"event_id": hold, "by": "secretary", "reason": "Land PR 5 once you checked it?",
               "ends": {"kind": "answer", "number": first}})
    );
    let en = org.detail("en");
    assert!(
        en.contains(&format!("held for your answer to entry {first}")),
        "{en}"
    );
    let ja = org.detail("ja");
    assert!(
        ja.contains(&format!(
            "\u{5224}\u{65ad}\u{5f85}\u{3061} {first} \u{3078}\u{306e}\u{56de}\u{7b54}\u{306e}\u{305f}\u{3081}\u{4fdd}\u{7559}\u{4e2d}"
        )),
        "{ja}"
    );

    // The person's no keeps the hold: its words say so, not that the answer is awaited.
    org.answer(first, "no");
    assert_eq!(
        org.entry()["hold"],
        json!({"event_id": hold, "by": "secretary", "reason": "Land PR 5 once you checked it?",
               "ends": {"kind": "answered_no", "number": first}})
    );
    let en = org.detail("en");
    assert!(
        en.contains(&format!("held: you answered no to entry {first}")),
        "{en}"
    );
    assert!(!en.contains("held for your answer"), "{en}");
    let ja = org.detail("ja");
    assert!(
        ja.contains(&format!(
            "\u{5224}\u{65ad}\u{5f85}\u{3061} {first} \u{306b}\u{300c}\u{3044}\u{3044}\u{3048}\u{300d}\u{3068}\u{56de}\u{7b54}\u{3057}\u{305f}\u{305f}\u{3081}\u{4fdd}\u{7559}\u{4e2d}"
        )),
        "{ja}"
    );

    // A new question: its own entry, until the person's yes ends the hold.
    let again = org.hold_for_person("Land PR 5 now that the host check passed?");
    let (hold2, second) = (hold_id(&again), again["pending_id"].as_i64().unwrap());
    assert_ne!(second, first);
    assert_eq!(
        org.entry()["hold"],
        json!({"event_id": hold2, "by": "secretary",
               "reason": "Land PR 5 now that the host check passed?",
               "ends": {"kind": "answer", "number": second}})
    );
    let en = org.detail("en");
    assert!(
        en.contains(&format!("held for your answer to entry {second}")),
        "{en}"
    );

    org.answer(second, "yes");
    assert_eq!(org.entry()["hold"], Value::Null, "{}", org.entry());
    assert_no_hold_words(&org);
}

#[test]
fn a_stalled_head_with_a_hold_shows_the_holds_words_not_on_hold() {
    let entry = |hold: Value| {
        json!({"repo": REPO, "pr": HELD, "task_id": "a", "title": "T", "head_oid": HEAD5,
               "ci": "passed", "state": "open", "merged_via": null, "merged_by": null,
               "merge_state": "blocked", "merge_order": [], "at_test_commit": false,
               "waiting": {"words": "checks passed \u{b7} waiting", "for": [{"what": "hold"}]},
               "hold": hold})
    };
    let status = |hold: Value| {
        json!({"makibad": {"running": true, "heartbeat_at": "2026-12-13T00:00:00.000Z"},
               "projects": [{"slug": SLUG, "repo": REPO}],
               "runs": [], "terminals": [], "anomalies": [], "pending": [],
               "pull_requests": [entry(hold)], "next_work": null, "ranges": []})
    };
    let lift = json!({"event_id": 9, "by": "secretary", "reason": "B lands first",
                      "ends": {"kind": "lift"}});
    let held = status(lift);
    let en = detail_of(&held, "en");
    assert!(en.contains("held until lifted"), "{en}");
    assert!(!en.contains("on hold"), "one word group for the hold: {en}");
    let ja = detail_of(&held, "ja");
    assert_eq!(
        ja.matches("\u{4fdd}\u{7559}\u{4e2d}").count(),
        1,
        "one word group for the hold: {ja}"
    );

    // A status with no hold read (null) keeps the stalled head's "on hold".
    let before = status(Value::Null);
    let en = detail_of(&before, "en");
    assert!(en.contains("on hold"), "{en}");
    assert!(!en.contains("held"), "{en}");
}
