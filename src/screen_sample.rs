//! Issue 2388: the sample `makiba screen model --sample` prints. It is the model of a made-up
//! status (`status`, one entry of every list the model has, no name of anyone's work) built by
//! `screen::model`, the builder of the live model, so a frame can be tested against a model of
//! the real shape without a live makiba. `tests/screen_sample_2388.rs` fails when a field or list
//! the live model sends is missing from it.
//!
//! `makiba screen page --sample` (Issue 2832) pages the same status, and `events` as a history.

use crate::screen::{self, Words};
use serde_json::{Value, json};

/// `NOW_MS` as a text.
pub(crate) const NOW: &str = "2026-11-24T10:00:00.000Z";

/// 2026-11-24T10:00:00Z in milliseconds: the time every moment of `status` is counted from, so
/// the sample is the same each time it is printed.
pub const NOW_MS: i64 = 1_795_514_400_000;

fn at(min_before: i64) -> String {
    let total = 10 * 60 - min_before;
    format!("2026-11-24T{:02}:{:02}:00.000Z", total / 60, total % 60)
}

fn project(slug: &str, repo: Option<&str>) -> Value {
    json!({"slug": slug, "repo": repo, "default_branch": "main", "network_hosts": "",
           "goal_ledger": {"state": "ok", "clauses": 3, "placed_at": null, "placed_by": null}})
}

fn run(task: &str, project: &str, status: &str, stage: &str, range_id: Option<i64>) -> Value {
    json!({"task_id": task, "kind": "code", "project": project, "status": status,
           "stage": stage, "failed_reason": null, "waiting": null, "unparked": null,
           "notice": null, "secretary_acted_at": null, "secretary_acted_verb": null,
           "title": format!("Sample task {task}"), "since": at(300), "issue": null,
           "range_id": range_id})
}

fn item(issue: i64, place: &str, task: Option<&str>, stage: Option<&str>) -> Value {
    json!({"issue": issue, "title": format!("Sample issue {issue}"), "place": place,
           "why": null, "stage": stage, "since": at(60), "task_id": task, "pr": null,
           "pr_title": null})
}

fn range(id: i64, project: &str, status: &str, items: Vec<Value>) -> Value {
    let issues: Vec<Value> = items.iter().map(|i| i["issue"].clone()).collect();
    json!({"id": id, "project": project, "status": status, "ended_reason": null,
           "issues": issues, "takes": null, "brief_head": format!("Sample brief {id}."),
           "at_once": 2, "approval_mode": "human", "approves_under": null, "replaces": null,
           "follow_ups": "inside", "design_ahead": false,
           "budget": {"tasks": 10, "hours": null, "fixes": 3},
           "used": {"tasks": 5, "counted": 3, "hours": 5.0}, "approved_by": "person",
           "approved_at": format!("2026-11-2{}T08:00:00.000Z", id.clamp(0, 3)),
           "approved_read_at": null, "read_id": 70 + id, "read_at": at(30),
           "read_complete": true, "skipped": [], "candidates": [], "items": items,
           "places": {}, "stops": [], "stops_taken": {}})
}

fn pending(id: i64, task: Option<&str>, status: &str, created: i64) -> Value {
    json!({"id": id, "task_id": task, "kind": "question",
           "question": format!("Sample question {id}?"),
           "status": status, "created_at": at(created),
           "context": {"background": null, "if_yes": null, "if_no": null, "recommend": null,
                       "why": null},
           "stop_line": null, "range_id": null, "to": null})
}

fn pull_request(repo: &str, pr: i64, task: &str, ci: Value, state: &str) -> Value {
    json!({"repo": repo, "pr": pr, "task_id": task,
           "title": format!("Sample pull request {pr}"),
           "head_oid": "a".repeat(40), "ci": ci, "state": state, "merged_via": null,
           "merged_by": null, "merge_state": null, "merge_order": []})
}

/// A status as `makiba status --json` prints it, made up: four ranges (active, proposed,
/// paused, ended) and an empty one, the active one with an item of every place, failures of each
/// kind, one-off runs in each state, pull requests in each state, candidates and a secretary.
/// Every project is `sample-…`, every repository `sample-org/…`.
pub fn status() -> Value {
    let mut r1 = range(
        1,
        "sample-a",
        "active",
        vec![
            item(10, "landed", Some("r1-10"), None),
            item(11, "in_work", Some("r1-11"), Some("at_work")),
            item(12, "review", Some("r1-12"), Some("ci")),
            item(13, "in_work", Some("r1-13"), Some("launch_failed")),
            item(14, "waiting_person", Some("r1-14"), None),
            item(15, "in_work", Some("r1-15"), Some("at_work")),
            item(16, "not_in", None, None),
            item(17, "skipped", None, None),
            item(18, "closed", Some("r1-18"), None),
        ],
    );
    r1["stops"] = json!([{"id": 21, "task_id": "r1-14", "question": "Sample question 21?",
                          "kind": "design", "recommend_answer": "yes", "answer": null,
                          "status": "escalated"}]);
    let mut r2 = range(2, "sample-b", "proposed", vec![]);
    r2["candidates"] = json!([
        {"issue": 50, "title": "Sample issue 50", "admitted": true,
         "design_only_waits": [9], "left_out_why": null},
        {"issue": 51, "title": "Sample issue 51", "admitted": false,
         "design_only_waits": [], "left_out_why": "Sample reason."}]);
    r2["statement"] = json!({"language": "en", "lines": [
        {"issue": 50, "text": "Sample issue 50", "from": "title"}]});
    let mut r3 = range(
        3,
        "sample-a",
        "paused",
        vec![item(19, "not_in", None, None)],
    );
    r3["report"] = range_report("paused");
    let mut r4 = range(
        4,
        "sample-b",
        "ended",
        vec![item(20, "landed", Some("r4-20"), None)],
    );
    r4["report"] = range_report("ended");
    let r5 = range(5, "sample-d", "active", vec![]);

    let mut r1_13 = run("r1-13", "sample-a", "failed", "failed", Some(1));
    r1_13["notice"] = json!({"state": "delivered", "delivered_at": at(5), "written_at": at(6)});
    let mut o1 = run("o-1", "sample-b", "in_use", "verified", None);
    o1["issue"] = json!(7);
    let mut o3 = run("o-3", "sample-c", "failed", "failed", None);
    o3["notice"] = json!({"state": "pending", "delivered_at": null, "written_at": at(8)});
    let runs = vec![
        run("r1-11", "sample-a", "in_use", "verified", Some(1)),
        run("r1-12", "sample-a", "review", "verified", Some(1)),
        r1_13,
        run("r1-14", "sample-a", "in_use", "verified", Some(1)),
        run("r1-15", "sample-a", "in_use", "verified", Some(1)),
        o1,
        run("o-2", "sample-b", "suspended", "verified", None),
        o3,
        run("o-4", "sample-c", "in_use", "verified", None),
        run("o-5", "sample-b", "in_use", "verified", None),
        run("o-6", "sample-d", "in_use", "verified", None),
    ];

    let mut p21 = pending(21, Some("r1-14"), "escalated", 30);
    p21["range_id"] = json!(1);
    let mut p24 = pending(24, None, "escalated", 10);
    p24["range_id"] = json!(3);
    // A merge to approve, and a pull request the person is asked to merge by hand.
    let mut p25 = pending(25, Some("o-6"), "open", 12);
    p25["kind"] = json!("merge");
    p25["merge"] = json!({
        "repo": "sample-org/sample-d", "pr": 107, "head": "c".repeat(40), "method": "squash",
        "reason": "Sample reason.", "warnings": ["Sample warning."], "approval": null,
        "verdict": "allow", "title": "Sample pull request 107", "test_commit": "b".repeat(40),
        "ci_test_commit": "passed", "ci_head": "passed",
        "review": {"state": "passed", "findings": {"blocker": 0, "major": 0, "minor": 1}}});
    let mut p26 = pending(26, Some("o-4"), "escalated", 8);
    p26["merge"] = json!({
        "repo": "sample-org/sample-c", "pr": 108, "head": "d".repeat(40), "hand": true,
        "cause": "told", "reason": "Sample reason.",
        "after": [{"after": "pr", "number": 104, "words": "after 104"}]});
    // An entry of each list whose work came from a request (Issue 2907).
    let mut p22 = pending(22, Some("o-5"), "escalated", 20);
    for p in [&mut p22, &mut p25, &mut p26] {
        p["from_requests"] = json!([{"request": 2, "source": "sample-program",
            "words": "This work came from a request sent through sample-program."}]);
    }
    let pendings = vec![
        p21,
        p22,
        pending(23, Some("o-1"), "open", 15),
        p24,
        p25,
        p26,
    ];

    let mut pr102 = pull_request("sample-org/sample-a", 102, "r1-11", json!("failed"), "open");
    pr102["merge_state"] = json!("blocked");
    pr102["merge_order"] = json!([{"event_id": 1, "after": "pr", "number": 101,
                                   "reason": "Sample reason.", "by": "person",
                                   "landed": false}]);
    let mut pr105 = pull_request(
        "sample-org/sample-a",
        105,
        "r1-10",
        json!("passed"),
        "merged",
    );
    pr105["merged_via"] = json!("gate");
    let prs = vec![
        pull_request(
            "sample-org/sample-a",
            101,
            "r1-12",
            json!("running"),
            "open",
        ),
        pr102,
        pull_request("sample-org/sample-a", 103, "r1-14", json!("passed"), "open"),
        pull_request("sample-org/sample-b", 104, "o-1", Value::Null, "open"),
        pr105,
        pull_request("sample-org/sample-a", 106, "r1-18", Value::Null, "closed"),
    ];

    let mut sample_a = project("sample-a", Some("sample-org/sample-a"));
    sample_a["unseen"] = json!([
        {"repo": "sample-org/sample-a", "pr": 90, "mark": 300,
         "pr_title": "Sample pull request 90", "paths": ["tests/sample_90.rs"],
         "why": {"tests/sample_90.rs": "test_edited"}},
        {"repo": "sample-org/sample-a", "pr": 105, "mark": 305,
         "pr_title": "Sample pull request 105",
         "paths": ["tests/common/sample.rs", "tests/sample_105.rs"],
         "why": {"tests/common/sample.rs": "helper_changed"}}]);
    // What a project looks like whose landings could not be read (`pages.unread`).
    let mut sample_e = project("sample-e", None);
    sample_e["unseen_unread"] = json!(true);

    json!({
        "sample": true,
        "usage": usage(),
        "makibad": {"pid": 4242,"heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human",
        "merge_approval_mode_here": "human",
        "organization": "sample-organization",
        "conversation_language": "en",
        "projects": [sample_a,
                     project("sample-b", Some("sample-org/sample-b")),
                     project("sample-c", Some("sample-org/sample-c")),
                     project("sample-d", Some("sample-org/sample-d")),
                     sample_e,
                     project("sample-f", Some("sample-org/sample-b"))],
        "runs": runs,
        "terminals": [{"role": "secretary", "name": "secretary", "state": "working",
                       "since": at(2)},
                      {"role": "worker", "name": "w-o-1", "state": "working", "since": at(3)},
                      {"role": "worker", "name": "w-o-6", "state": "idle", "since": at(4)}],
        "anomalies": [{"task_id": "r1-15", "rule": "no_status", "since": at(25), "notice": null},
                      {"task_id": "o-4", "rule": "gone", "since": at(26), "notice": null},
                      {"task_id": null, "rule": "binary_replaced", "since": at(27),
                       "notice": null}],
        "pending": pendings,
        "pr_watches": [],
        "pull_requests": prs,
        "ranges": [r1, r2, r3, r4, r5],
        "belt": [],
        "next_work": next_work(),
        "setups": [setup()],
        "requests": requests(),
        "settings": settings(&["sample-a", "sample-b", "sample-c", "sample-d", "sample-e",
                               "sample-f"]),
    })
}

/// `calls` model calls of one role; `partly`: of a model with no price, and with one kind not
/// reported.
fn calls(role: &str, calls: i64, partly: bool, newest_at: String) -> Value {
    let (model, unknown) = match partly {
        true => ("sample-model-b", json!(["cache_write"])),
        false => ("sample-model-a", json!([])),
    };
    json!({"role": role, "model": model, "input": 1000 * calls, "output": 200 * calls,
           "cache_write": 0, "cache_read": 9000 * calls, "calls": calls, "unknown": unknown,
           "newest_at": newest_at})
}

/// The recorded tokens: tasks of two clauses and of none, one of them with review rounds, a task
/// no other part names, the secretary's calls and two days with a quiet one between them. Every
/// kind of sum has a complete one and one with calls that cannot be priced.
fn usage() -> Value {
    let task = |id: &str, by_role: Vec<Value>| json!({"task_id": id, "by_role": by_role});
    let mut t10 = task(
        "r1-10",
        vec![
            calls("worker", 8, false, at(200)),
            calls("worker", 2, true, at(190)),
            calls("reviewer", 3, false, at(180)),
            calls("reviewer", 1, true, at(180)),
            calls("secretary", 1, true, at(170)),
        ],
    );
    let round = |mode: &str, verdict: Value, before: i64| {
        json!({"mode": mode, "round": 1, "verdict": verdict, "running": verdict.is_null(),
               "worker": [calls("worker", 3, false, at(before)),
                          calls("worker", 1, true, at(before))],
               "reviewer": [calls("reviewer", 2, false, at(before - 5)),
                            calls("reviewer", 1, true, at(before - 5))]})
    };
    t10["rounds"] = json!([
        round("design", json!("passed"), 240),
        round("diff", json!("passed"), 210),
        round("diff", Value::Null, 200),
    ]);
    t10["since_rounds"] = json!([calls("worker", 1, true, at(190))]);
    let day = |day: &str| {
        let newest = || format!("{day}T09:00:00.000Z");
        let rows = |model: &str, partly: bool| {
            let mut v = calls("", 6, partly, newest());
            v["day"] = json!(day);
            v["model"] = json!(model);
            v["by_role"] = json!(
                [
                    "worker",
                    "reviewer",
                    "secretary",
                    "curator",
                    "words",
                    "sample"
                ]
                .map(|role| calls(role, 1, partly, newest()))
            );
            v
        };
        [rows("sample-model-a", false), rows("sample-model-b", true)]
    };
    let days = [day("2026-11-22"), day("2026-11-24")].concat();
    let landing =
        |task: &str, repo: &str, pr: i64| json!({"task_id": task, "repo": repo, "pr": pr});
    json!({
        "tasks": [
            task("o-1", vec![calls("worker", 4, false, at(3))]),
            t10,
            task("r1-11", vec![calls("worker", 5, false, at(20))]),
            task("r4-20", vec![calls("worker", 7, true, at(400))]),
            task("sample-old", vec![calls("worker", 9, false, at(500))]),
        ],
        "overhead": {"by_role": [calls("secretary", 6, false, at(2)),
                                 calls("curator", 1, true, at(90))]},
        "prices": {"sample-model-a": {"input": 1.0, "output": 5.0, "cache_write": 1.25,
                                      "cache_read": 0.1}},
        "days": days,
        "period": null,
        "task_clauses": {"r1-10": 1, "r1-11": 1, "r4-20": 2},
        "task_projects": {"r1-10": "sample-a", "r1-11": "sample-a", "r4-20": "sample-b",
                          "o-1": "sample-b", "sample-old": "sample-c"},
        // The second task of a clause that landed one pull request does not list it again.
        "landed": [landing("sample-old", "sample-org/sample-c", 70),
                   landing("r4-20", "sample-org/sample-b", 80),
                   landing("r1-10", "sample-org/sample-a", 90),
                   landing("r1-10", "sample-org/sample-a", 105),
                   landing("r1-11", "sample-org/sample-a", 105)],
    })
}

/// The events of a made-up task, as `makiba events` gives them.
pub(crate) fn events() -> Value {
    let event = |id: i64, kind: &str, payload: Value| {
        json!({"id": id, "occurred_at": at(400 - id), "actor": "secretary", "kind": kind,
               "task_id": "sample", "payload": payload})
    };
    json!([
        event(201, "delegate_sent", json!({})),
        event(202, "worker_reported", json!({"state": "start"})),
        event(203, "pr_opened", json!({"pr": 104})),
        event(204, "ci_completed", json!({"status": "passed"})),
        event(
            205,
            "worker_reported",
            json!({"state": "done", "review": {"state": "found",
                   "findings": {"blocker": 0, "major": 0, "minor": 1}}})
        ),
    ])
}

/// What a range reports when it pauses or ends: an Issue landed, one not, one waiting.
fn range_report(trigger: &str) -> Value {
    json!({"trigger": trigger, "at": at(40), "reason": "Sample reason.", "language": "en",
           "landed": [{"issue": 20, "pr": 105, "text": "Sample issue 20"}],
           "unlanded": [{"issue": 19, "text": "Sample issue 19", "why": "not started"}],
           "waiting": [{"issue": 14, "text": "Sample issue 14", "ask": "answer it"}]})
}

/// A kept setup proposal that waits for the person: a repository that is not a project yet.
fn setup() -> Value {
    json!({"repo": "sample-org/sample-g", "slug": "sample-g", "read": 1, "blocked": null,
           "add_owner": true, "register": true, "asked_by": "secretary",
           "hosts": [{"host": "example.com",
                      "sources": [{"kind": "crates", "path": "Cargo.toml", "n": 1}]}],
           "hosts_read": "example.org",
           "reads": [{"group": "cargo", "sources": ["Cargo.toml"]}],
           "notes": [{"kind": "cut", "x": "", "path": ""}],
           "checks": {"value": "ci"}, "ruleset": true,
           "pull": {"line": "unknown", "trust_list": []}})
}

/// The requests a program handed over, newest first: one of each state, and both ways of ending.
fn requests() -> Value {
    let row = |n: u32, state: &str, received: i64, taken: Value, ended: Value| {
        json!({"key": format!("{n:032x}"), "received_at": at(received), "state": state,
               "taken_at": taken, "ended_at": ended, "issues": [], "words": null})
    };
    let mut filed = row(2, "ended", 300, json!(at(290)), json!(at(280)));
    filed["issues"] = json!(["sample-org/sample-b#30"]);
    let mut none = row(1, "ended", 500, json!(at(490)), json!(at(480)));
    none["words"] = json!("Sample reason: nothing to file.");
    json!([
        row(4, "waiting", 5, Value::Null, Value::Null),
        row(3, "taken", 60, json!(at(55)), Value::Null),
        filed,
        none,
    ])
}

/// The settings the screen shows, as `daemon::settings::read` gives them for a state where none
/// is set: each of the organization's, and each per-project one of every project in `slugs`.
fn settings(slugs: &[&str]) -> Value {
    use crate::daemon::settings::{Kind, SETTINGS};
    let entry = |project: Option<&str>, key: &str| json!({"project": project, "key": key, "value": null, "set": false});
    let shown = || SETTINGS.iter().filter(|s| !matches!(s.kind, Kind::Hidden));
    let mut out = Vec::new();
    for s in shown().filter(|s| s.org_default || !s.per_project) {
        out.push(entry(None, s.key));
    }
    for p in slugs {
        for s in shown().filter(|s| s.per_project) {
            out.push(entry(Some(p), s.key));
        }
    }
    json!(out)
}

/// The newest scan: a candidate an active range holds, two ready ones (one shared by two
/// projects), and an Issue left out of each kind.
fn next_work() -> Value {
    let candidate = |issue: i64, clause: &str, size: Value, estimated: bool| {
        json!({"repo": "sample-org/sample-b", "issue": issue,
               "title": format!("Sample candidate {issue}"), "clause_id": clause,
               "clause_heading": "Sample goal", "why": "priority", "size": size,
               "size_estimated": estimated, "recommended": false, "forwarded": false})
    };
    let mut held = candidate(11, "G1", json!("S"), false);
    held["repo"] = json!("sample-org/sample-a");
    held["blocked_by"] =
        json!([{"repo": "sample-org/sample-a", "issue": 9, "open": true, "alone": true}]);
    json!({"scan_id": 900, "scanned_at": at(19), "trigger": "run_closed",
           "status": "candidates_found", "error": null, "candidate_count": 3,
           "input_truncated": "issues",
           "candidates": [held, candidate(30, "G2", json!("M"), true),
                          candidate(31, "G1", Value::Null, false)],
           "candidates_not_recorded": 0,
           "left_out": [
               {"project": "sample-a", "repo": "sample-org/sample-a", "issue": 40,
                "title": "Sample issue 40", "kind": "needs_person",
                "reason": "waits for the person: a sample decision",
                "what": "a sample decision"},
               {"project": "sample-a", "repo": "sample-org/sample-a", "issue": 41,
                "title": "Sample issue 41", "kind": "blocked", "reason": "held by #9",
                "blocked_by": [{"repo": "sample-org/sample-a", "issue": 9,
                                "open": true, "alone": true}]},
               {"project": "sample-a", "repo": null, "issue": null, "title": null,
                "kind": "no_repository", "reason": "no repository recorded"}],
           "left_out_not_recorded": 0})
}

/// The sample model in `words`' language, at `NOW_MS`.
pub fn model(words: &Words) -> Value {
    screen::model(&status(), NOW_MS, words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The places of every list in `v`, an entry of a list under `[]`, split by whether one
    /// holds an entry.
    fn lists(v: &Value, at: &str, full: &mut BTreeSet<String>, all: &mut BTreeSet<String>) {
        match v {
            Value::Array(a) => {
                all.insert(at.to_string());
                if !a.is_empty() {
                    full.insert(at.to_string());
                }
                a.iter()
                    .for_each(|e| lists(e, &format!("{at}[]"), full, all));
            }
            Value::Object(o) => o
                .iter()
                .for_each(|(k, e)| lists(e, &format!("{at}/{k}"), full, all)),
            _ => {}
        }
    }

    /// Issue 2388: a list of the sample model that no entry holds is a list a frame cannot be
    /// tested on, and a surface taken out of the sample status leaves one.
    #[test]
    fn every_list_of_the_sample_model_holds_an_entry_somewhere() {
        let (mut full, mut all) = (BTreeSet::new(), BTreeSet::new());
        lists(&model(&Words::new("en")), "", &mut full, &mut all);
        let empty: Vec<_> = all.difference(&full).collect();
        assert!(empty.is_empty(), "lists with no entry: {empty:?}");
        for part in [
            "/settings/groups",
            "/setups",
            "/hand_merges",
            "/merges",
            "/ready/needs_person",
            "/ranges[]/proposal/would_start",
            "/ranges[]/items",
            "/ranges[]/statement/lines",
            "/ranges[]/report/landed",
            "/ranges[]/report/unlanded",
            "/ranges[]/report/waiting",
        ] {
            assert!(full.contains(part), "no entry under {part}");
        }
        let m = model(&Words::new("en"));
        let ranges = m["ranges"].as_array().unwrap();
        assert!(ranges.iter().any(|r| r["statement"].is_object()));
        assert!(ranges.iter().any(|r| r["report"].is_object()));
    }
}
