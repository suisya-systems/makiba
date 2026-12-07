//! Declared test of Issue 1262: `makiba screen model` sends, beside the words it sends today,
//! each row's `title`, `detail`, state key and its words (`row`), each left-column entry's
//! `line` with its count, each part's heading words (`headings`) and the large numbers
//! (`top.tiles`), the field list of makiba-screen#65's approved design; and the words sent
//! today stay unchanged (the model at the base, recorded in `screen_model_1262_base_en.json`).

use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::Path;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The state keys the screen draws (makiba-screen#65, its one table of looks).
const STATES: [&str; 12] = [
    "needs_you",
    "in_progress",
    "in_review",
    "failed",
    "unattended",
    "checks_failed",
    "checks_passed",
    "merged",
    "ended",
    "not_started",
    "proposed",
    "paused",
];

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
           "title": format!("Title of task {task}"), "since": at(300), "issue": null,
           "range_id": range_id})
}

fn item(issue: i64, place: &str, task: Option<&str>, stage: Option<&str>) -> Value {
    json!({"issue": issue, "title": format!("Issue {issue} title"), "place": place,
           "why": null, "stage": stage, "since": at(60), "task_id": task, "pr": null,
           "pr_title": null})
}

fn range(id: i64, project: &str, status: &str, items: Vec<Value>) -> Value {
    let issues: Vec<Value> = items.iter().map(|i| i["issue"].clone()).collect();
    json!({"id": id, "project": project, "status": status, "ended_reason": null,
           "issues": issues, "takes": null, "brief_head": format!("Brief of range {id}."),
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
    json!({"id": id, "task_id": task, "kind": "question", "question": format!("Question {id}?"),
           "status": status, "created_at": at(created),
           "context": {"background": null, "if_yes": null, "if_no": null, "recommend": null,
                       "why": null},
           "stop_line": null, "range_id": null, "to": null})
}

fn pull_request(repo: &str, pr: i64, task: &str, ci: Value, state: &str) -> Value {
    json!({"repo": repo, "pr": pr, "task_id": task, "title": format!("PR {pr}"),
           "head_oid": "a".repeat(40), "ci": ci, "state": state, "merged_via": null,
           "merged_by": null, "merge_state": null, "merge_order": []})
}

/// One status with every part filled: four ranges (active, proposed, paused, ended), the
/// active one with an item of every place and one that did not start, failures of each kind
/// of who, one-off runs in each state, pull requests in each state, and a secretary.
pub fn fixture() -> Value {
    let mut r1 = range(
        1,
        "loom",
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
    r1["stops"] = json!([{"id": 21, "task_id": "r1-14", "question": "Question 21?",
                          "kind": "design", "recommend_answer": "yes", "answer": null,
                          "status": "escalated"}]);
    let r2 = range(2, "weft", "proposed", vec![]);
    let r3 = range(3, "loom", "paused", vec![item(19, "not_in", None, None)]);
    let r4 = range(
        4,
        "weft",
        "ended",
        vec![item(20, "landed", Some("r4-20"), None)],
    );
    let r5 = range(5, "warp", "active", vec![]);

    let mut r1_13 = run("r1-13", "loom", "failed", "failed", Some(1));
    r1_13["notice"] = json!({"state": "delivered", "delivered_at": at(5), "written_at": at(6)});
    let mut o1 = run("o-1", "weft", "in_use", "verified", None);
    o1["issue"] = json!(7);
    let mut o3 = run("o-3", "felt", "failed", "failed", None);
    o3["notice"] = json!({"state": "pending", "delivered_at": null, "written_at": at(8)});
    let runs = vec![
        run("r1-11", "loom", "in_use", "verified", Some(1)),
        run("r1-12", "loom", "review", "verified", Some(1)),
        r1_13,
        run("r1-14", "loom", "in_use", "verified", Some(1)),
        run("r1-15", "loom", "in_use", "verified", Some(1)),
        o1,
        run("o-2", "weft", "suspended", "verified", None),
        o3,
        run("o-4", "felt", "in_use", "verified", None),
        run("o-5", "weft", "in_use", "verified", None),
        run("o-6", "warp", "in_use", "verified", None),
    ];

    let mut p21 = pending(21, Some("r1-14"), "escalated", 30);
    p21["range_id"] = json!(1);
    let mut p24 = pending(24, None, "escalated", 10);
    p24["range_id"] = json!(3);
    let pendings = vec![
        p21,
        pending(22, Some("o-5"), "escalated", 20),
        pending(23, Some("o-1"), "open", 15),
        p24,
    ];

    let mut pr102 = pull_request("example-org/loom", 102, "r1-11", json!("failed"), "open");
    pr102["merge_state"] = json!("blocked");
    let mut pr105 = pull_request("example-org/loom", 105, "r1-10", json!("passed"), "merged");
    pr105["merged_via"] = json!("gate");
    let prs = vec![
        pull_request("example-org/loom", 101, "r1-12", json!("running"), "open"),
        pr102,
        pull_request("example-org/loom", 103, "r1-14", json!("passed"), "open"),
        pull_request("example-org/weft", 104, "o-1", Value::Null, "open"),
        pr105,
        pull_request("example-org/loom", 106, "r1-18", Value::Null, "closed"),
    ];

    let mut c31 = json!({"repo": "example-org/weft", "issue": 31, "title": null,
                         "clause_id": "G1", "clause_heading": "Goal one", "why": "priority",
                         "size": null, "size_estimated": false, "recommended": false,
                         "forwarded": false});
    c31["title"] = Value::Null;
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human",
        "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [project("loom", Some("example-org/loom")),
                     project("weft", Some("example-org/weft")),
                     project("felt", Some("example-org/felt")),
                     project("warp", Some("example-org/warp")),
                     project("bare", None)],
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
        "next_work": {"scan_id": 900, "scanned_at": at(19), "trigger": "run_closed",
                      "status": "candidates_found", "error": null, "candidate_count": 2,
                      "input_truncated": "",
                      "candidates": [{"repo": "example-org/weft", "issue": 30,
                                      "title": "Candidate 30", "clause_id": "G2",
                                      "clause_heading": "Goal two", "why": "priority",
                                      "size": "M", "size_estimated": true,
                                      "recommended": false, "forwarded": false},
                                     c31],
                      "candidates_not_recorded": 0, "left_out": [],
                      "left_out_not_recorded": 0}
    })
}

fn model_in(status: &Value, lang: &str) -> Value {
    screen::model(status, NOW_MS, &Words::new(lang))
}

fn en(key: &str) -> String {
    Words::new("en").get(key)
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("not a list: {v}"))
}

fn find<'a>(rows: &'a Value, key: &str, want: &Value) -> &'a Value {
    arr(rows)
        .iter()
        .find(|r| &r[key] == want)
        .unwrap_or_else(|| panic!("no row with {key} = {want} in {rows}"))
}

/// The model with the fields of Issue 1262 removed at their declared places only, so every
/// other field (the `line` of a control or of a ready row among them) is compared.
fn strip(m: &Value) -> Value {
    let mut m = m.clone();
    let o = m.as_object_mut().unwrap();
    o.remove("headings");
    o.remove("merges");
    o.remove("merges_words");
    let top = o.get_mut("top").unwrap().as_object_mut().unwrap();
    top.remove("tiles");
    top.remove("updated_words");
    let drop_row = |v: &mut Value| {
        if let Some(o) = v.as_object_mut() {
            o.remove("row");
        }
    };
    for path in [
        "/answers/entries",
        "/failures/rows",
        "/failures/shown",
        "/band/rows",
        "/band/shown",
        "/ready/rows",
        "/one_off",
        "/pull_requests",
    ] {
        for e in m.pointer_mut(path).unwrap().as_array_mut().unwrap() {
            drop_row(e);
        }
    }
    drop_row(&mut m["conv"]);
    for r in m["ranges"].as_array_mut().unwrap() {
        let o = r.as_object_mut().unwrap();
        o.remove("row");
        o.remove("line");
        // Issue 1464: a field added to a proposed range's proposal.
        if let Some(p) = o.get_mut("proposal").and_then(Value::as_object_mut) {
            p.remove("would_start_words");
        }
        for list in ["items", "active"] {
            for e in r[list].as_array_mut().unwrap() {
                drop_row(e);
            }
        }
    }
    for p in m["projects"].as_array_mut().unwrap() {
        p.as_object_mut().unwrap().remove("line");
    }
    m
}

/// The screen's reading rules of a row (makiba-screen structure.js `readRow`).
fn assert_readable_row(row: &Value, at: &str) {
    assert!(row.is_object(), "{at}: no row: {row}");
    let title = row["title"].as_str().unwrap_or("");
    assert!(!title.is_empty(), "{at}: title {row}");
    assert!(
        row["detail"].is_null() || row["detail"].is_string(),
        "{at}: detail {row}"
    );
    match &row["state"] {
        Value::Null => {}
        Value::String(s) => {
            assert!(STATES.contains(&s.as_str()), "{at}: state {s:?}");
            assert!(
                row["state_words"].as_str().is_some_and(|w| !w.is_empty()),
                "{at}: state_words {row}"
            );
        }
        other => panic!("{at}: state {other}"),
    }
    assert!(
        row["age_words"].is_null() || row["age_words"].is_string(),
        "{at}: age_words {row}"
    );
    match &row["bar"] {
        Value::Null => {}
        Value::Array(cells) => {
            for c in cells {
                assert!(
                    c.is_null() || c.as_str().is_some_and(|s| STATES.contains(&s)),
                    "{at}: bar cell {c}"
                );
            }
        }
        other => panic!("{at}: bar {other}"),
    }
}

fn assert_readable_line(line: &Value, at: &str) {
    assert!(
        line["name"].as_str().is_some_and(|s| !s.is_empty()),
        "{at}: name {line}"
    );
    assert!(line["count"].is_u64(), "{at}: count {line}");
    match &line["state"] {
        Value::Null => {}
        Value::String(s) => {
            assert!(STATES.contains(&s.as_str()), "{at}: state {s:?}");
            assert!(
                line["state_words"].as_str().is_some_and(|w| !w.is_empty()),
                "{at}: state_words {line}"
            );
        }
        other => panic!("{at}: state {other}"),
    }
}

/// A row's title, detail, state and state words, as one value to compare.
fn shape(row: &Value) -> Value {
    json!([
        row["title"],
        row["detail"],
        row["state"],
        row["state_words"]
    ])
}

#[test]
fn a1_the_words_sent_today_are_unchanged() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/screen_model_1262_base_en.json");
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut base: Value = serde_json::from_str(&text).unwrap();
    // Issue 1464: the fixture's proposed range is counted in the top number, 3 at the base.
    base["top"]["needs_you"] = json!(4);
    base["top"]["words"]["needs_you"] = json!("Needs you 4");
    // Issue 1492: and in its project's count, 1 at the base.
    let projects = base["projects"].as_array_mut().unwrap();
    let weft = projects.iter_mut().find(|p| p["slug"] == "weft").unwrap();
    weft["state_words"] = json!("2 need you");
    let mut now = strip(&model_in(&fixture(), "en"));
    // Issue 1446 rewords these on purpose (tests/screen_conv_size_words_1446.rs pins them).
    // Issue 1522 adds the last four (tests/screen_conv_failure_words_1522.rs pins them).
    for m in [&mut base, &mut now] {
        let words = m["conv"]["words"].as_object_mut().unwrap();
        for k in [
            "close",
            "size_quarter",
            "size_half",
            "size_whole",
            "open_failed",
            "press_failed",
            "size_max",
            "several",
        ] {
            words.remove(k);
        }
    }
    assert_eq!(
        now, base,
        "the model, without the fields of Issue 1262, differs from the base"
    );
    // The interface stays 2: the fields are additions an installed screen may ignore.
    assert_eq!(screen::INTERFACE, 2);
}

#[test]
fn a2_every_entry_of_every_part_carries_a_readable_row() {
    let m = model_in(&fixture(), "en");
    let mut seen = 0;
    for path in [
        "/answers/entries",
        "/failures/rows",
        "/failures/shown",
        "/band/rows",
        "/band/shown",
        "/ready/rows",
        "/one_off",
        "/pull_requests",
        "/ranges",
    ] {
        let list = arr(m.pointer(path).unwrap());
        assert!(!list.is_empty(), "{path} is empty in the fixture");
        for (i, e) in list.iter().enumerate() {
            assert_readable_row(&e["row"], &format!("{path}[{i}]"));
            seen += 1;
        }
    }
    for r in arr(&m["ranges"]) {
        for list in ["items", "active"] {
            for (i, e) in arr(&r[list]).iter().enumerate() {
                assert_readable_row(&e["row"], &format!("ranges[{}].{list}[{i}]", r["id"]));
                seen += 1;
            }
        }
    }
    assert_readable_row(&m["conv"]["row"], "conv");
    assert!(seen > 30, "{seen}");
    // The ages that need words of their own are not sent yet.
    assert_eq!(m["answers"]["entries"][0]["row"]["age_words"], Value::Null);
}

#[test]
fn a2_answers_failures_and_the_secretary() {
    let m = model_in(&fixture(), "en");
    let a = &m["answers"]["entries"];
    assert_eq!(
        shape(&find(a, "id", &json!(21))["row"]),
        json!([
            "Issue 14 title",
            format!("loom \u{b7} r1-14 \u{b7} {}", en("answer.kind_decision")),
            "needs_you",
            en("place.needs_you")
        ])
    );
    // A stop of a whole range: no task, so no title of its own.
    assert_eq!(
        shape(&find(a, "id", &json!(24))["row"]),
        json!([
            en("answer.kind_question"),
            "loom",
            "needs_you",
            en("place.needs_you")
        ])
    );
    assert_eq!(find(a, "id", &json!(21))["row"]["bar"], Value::Null);

    let f = &m["failures"]["rows"];
    // Told: someone is on it, so failed, not unattended.
    let told = en("who.told").replace("{n}", "5");
    assert_eq!(
        shape(&find(f, "task_id", &json!("r1-13"))["row"]),
        json!([
            "Issue 13 title",
            format!("loom#13 \u{b7} {} \u{b7} {told}", en("who.secretary")),
            "failed",
            en("fail.did_not_start")
        ])
    );
    assert_eq!(
        shape(&find(f, "task_id", &json!("o-4"))["row"]),
        json!([
            "Title of task o-4",
            en("who.no_sign"),
            "unattended",
            en("fail.gone")
        ])
    );
    let b = &m["band"]["rows"];
    assert_eq!(
        shape(&find(b, "kind", &json!("binary_replaced"))["row"]),
        json!([
            en("fail.replaced"),
            en("who.no_sign"),
            "unattended",
            en("fail.replaced")
        ])
    );

    let c = &m["conv"]["row"];
    assert_eq!(
        shape(c),
        json!([
            en("conv.secretary"),
            format!(
                "{} \u{b7} {}",
                en("conv.where").replace("{x}", "secretary"),
                en("conv.with_secretary").replace("{n}", "1")
            ),
            "in_progress",
            en("term.working")
        ])
    );
}

#[test]
fn a2_the_secretarys_row_in_each_of_its_states() {
    let cases: [(Option<&str>, Value, Option<&str>); 4] = [
        (None, json!("failed"), Some("conv.no_secretary")),
        (
            Some("blocked"),
            json!("needs_you"),
            Some("conv.waiting_input"),
        ),
        (Some("working"), json!("in_progress"), Some("term.working")),
        (Some("idle"), Value::Null, None),
    ];
    for (term, state, words) in cases {
        let mut s = fixture();
        let terms = s["terminals"].as_array_mut().unwrap();
        terms.retain(|t| t["role"] != "secretary");
        if let Some(st) = term {
            terms.push(
                json!({"role": "secretary", "name": "secretary", "state": st,
                              "since": at(2)}),
            );
        }
        let m = model_in(&s, "en");
        let row = &m["conv"]["row"];
        assert_readable_row(row, &format!("conv ({term:?})"));
        assert_eq!(row["title"], en("conv.secretary"), "{term:?}");
        assert_eq!(row["state"], state, "{term:?}");
        assert_eq!(
            row["state_words"],
            words.map_or(Value::Null, |k| json!(en(k))),
            "{term:?}"
        );
    }
}

#[test]
fn a2_ranges_and_their_items() {
    let m = model_in(&fixture(), "en");
    let r = find(&m["ranges"], "id", &json!(1));
    assert_eq!(
        shape(&r["row"]),
        json!([
            en("range.title").replace("{n}", "1"),
            format!(
                "loom \u{b7} {} \u{b7} {}",
                en("range.budget").replace("{n}", "3").replace("{m}", "10"),
                en("range.total").replace("{n}", "5")
            ),
            "in_progress",
            en("range.in_progress")
        ])
    );
    assert_eq!(
        r["row"]["bar"],
        json!([
            "merged",
            "in_progress",
            "in_review",
            "failed",
            "needs_you",
            "in_progress",
            "not_started",
            "ended",
            "ended"
        ])
    );
    for (id, state, key) in [
        (2, "proposed", "range.proposed"),
        (3, "paused", "range.paused"),
        (4, "ended", "range.ended"),
        (5, "in_progress", "range.in_progress"),
    ] {
        let row = &find(&m["ranges"], "id", &json!(id))["row"];
        assert_eq!(row["state"], state, "range {id}");
        assert_eq!(row["state_words"], en(key), "range {id}");
    }
    assert_eq!(find(&m["ranges"], "id", &json!(2))["row"]["bar"], json!([]));
    let items = &r["items"];
    let it = |issue: i64| shape(&find(items, "issue", &json!(issue))["row"]);
    assert_eq!(
        it(10),
        json!(["Issue 10 title", "loom#10", "merged", en("place.merged")])
    );
    assert_eq!(
        it(12),
        json!([
            "Issue 12 title",
            format!("loom#12 \u{b7} {}", en("stage.checks_running")),
            "in_review",
            en("place.in_review")
        ])
    );
    assert_eq!(
        it(13),
        json!([
            "Issue 13 title",
            "loom#13",
            "failed",
            en("fail.did_not_start")
        ])
    );
    assert_eq!(
        it(14),
        json!([
            "Issue 14 title",
            "loom#14",
            "needs_you",
            en("place.needs_you")
        ])
    );
    assert_eq!(
        it(15),
        json!(["Issue 15 title", "loom#15", "failed", en("fail.silent")])
    );
    assert_eq!(
        it(11),
        json!([
            "Issue 11 title",
            "loom#11",
            "in_progress",
            en("place.working.long")
        ])
    );
    assert_eq!(
        it(16),
        json!([
            "Issue 16 title",
            "loom#16",
            "not_started",
            en("place.not_started")
        ])
    );
    assert_eq!(
        it(17),
        json!(["Issue 17 title", "loom#17", "ended", en("place.skipped")])
    );
    assert_eq!(
        it(18),
        json!(["Issue 18 title", "loom#18", "ended", en("place.closed")])
    );
}

#[test]
fn a2_ready_one_off_and_pull_requests() {
    let m = model_in(&fixture(), "en");
    let ready = &m["ready"]["rows"];
    assert_eq!(
        shape(&find(ready, "issue", &json!(30))["row"]),
        json!([
            "Candidate 30",
            format!(
                "weft#30 \u{b7} {}",
                en("ready.size_estimated").replace("{x}", "M")
            ),
            "not_started",
            en("place.not_started")
        ])
    );
    assert_eq!(
        shape(&find(ready, "issue", &json!(31))["row"]),
        json!(["weft#31", "weft#31", "not_started", en("place.not_started")])
    );

    let oo = &m["one_off"];
    let o = |t: &str| shape(&find(oo, "task_id", &json!(t))["row"]);
    let code = en("task.kind.code");
    assert_eq!(
        o("o-1"),
        json!([
            "Title of task o-1",
            format!("weft#7 \u{b7} {code}"),
            "in_progress",
            en("term.working")
        ])
    );
    assert_eq!(
        o("o-2"),
        json!([
            "Title of task o-2",
            format!("o-2 \u{b7} {code}"),
            "paused",
            en("term.suspended")
        ])
    );
    assert_eq!(
        o("o-3"),
        json!([
            "Title of task o-3",
            format!("o-3 \u{b7} {code}"),
            "failed",
            en("fail.did_not_start")
        ])
    );
    assert_eq!(
        o("o-4"),
        json!([
            "Title of task o-4",
            format!("o-4 \u{b7} {code}"),
            "failed",
            en("fail.gone")
        ])
    );
    assert_eq!(
        o("o-5"),
        json!([
            "Title of task o-5",
            format!("o-5 \u{b7} {code}"),
            "needs_you",
            en("place.needs_you")
        ])
    );
    assert_eq!(
        o("o-6"),
        json!([
            "Title of task o-6",
            format!("o-6 \u{b7} {code}"),
            "in_progress",
            en("term.idle")
        ])
    );

    let prs = &m["pull_requests"];
    let p = |nr: i64| &find(prs, "pr", &json!(nr))["row"];
    assert_eq!(
        shape(p(102)),
        json!([
            "PR 102",
            format!("loom#102 \u{b7} {}", en("pr.merge.blocked")),
            "checks_failed",
            en("stage.checks_failed")
        ])
    );
    assert_eq!(p(102)["bar"], json!(["checks_failed"]));
    assert_eq!(
        shape(p(101)),
        json!([
            "PR 101",
            "loom#101",
            "in_progress",
            en("stage.checks_running")
        ])
    );
    assert_eq!(p(101)["bar"], json!(["in_progress"]));
    assert_eq!(
        shape(p(103)),
        json!([
            "PR 103",
            "loom#103",
            "checks_passed",
            en("pr.checks_passed")
        ])
    );
    assert_eq!(p(103)["bar"], json!(["checks_passed"]));
    assert_eq!(
        shape(p(104)),
        json!(["PR 104", "weft#104", "in_review", en("pr.open")])
    );
    assert_eq!(p(104)["bar"], json!([null]));
    assert_eq!(
        shape(p(105)),
        json!(["PR 105", "loom#105", "merged", en("pr.merged_gate")])
    );
    assert_eq!(p(105)["bar"], Value::Null);
    assert_eq!(
        shape(p(106)),
        json!(["PR 106", "loom#106", "ended", en("pr.closed_outside")])
    );
    assert_eq!(p(106)["bar"], Value::Null);
}

#[test]
fn a3_left_column_lines_carry_their_counts_as_numbers() {
    let m = model_in(&fixture(), "en");
    for p in arr(&m["projects"]) {
        assert_readable_line(&p["line"], &format!("projects[{}]", p["slug"]));
    }
    for r in arr(&m["ranges"]) {
        assert_readable_line(&r["line"], &format!("ranges[{}]", r["id"]));
    }
    let line = |l: &Value| json!([l["name"], l["count"], l["state"], l["state_words"]]);
    let pl = |slug: &str| line(&find(&m["projects"], "slug", &json!(slug))["line"]);
    assert_eq!(
        pl("loom"),
        json!([
            "loom",
            2,
            "failed",
            en("tab.mark_failed").replace("{n}", "2")
        ])
    );
    assert_eq!(
        pl("weft"),
        json!([
            "weft",
            2,
            "needs_you",
            en("tab.mark_needs_you").replace("{n}", "2")
        ])
    );
    assert_eq!(
        pl("felt"),
        json!([
            "felt",
            2,
            "failed",
            en("tab.mark_failed").replace("{n}", "2")
        ])
    );
    assert_eq!(
        pl("warp"),
        json!(["warp", 1, "in_progress", en("range.in_progress")])
    );
    assert_eq!(pl("bare"), json!(["bare", 0, null, null]));

    let rl = |id: i64| line(&find(&m["ranges"], "id", &json!(id))["line"]);
    let title = |id: i64| en("range.title").replace("{n}", &id.to_string());
    assert_eq!(
        rl(1),
        json!([
            title(1),
            2,
            "failed",
            en("tab.mark_failed").replace("{n}", "2")
        ])
    );
    assert_eq!(
        rl(2),
        json!([title(2), 0, "proposed", en("range.proposed")])
    );
    assert_eq!(
        rl(3),
        json!([
            title(3),
            1,
            "needs_you",
            en("tab.mark_needs_you").replace("{n}", "1")
        ])
    );
    assert_eq!(rl(4), json!([title(4), 0, "ended", en("range.ended")]));
    assert_eq!(
        rl(5),
        json!([title(5), 0, "in_progress", en("range.in_progress")])
    );
}

#[test]
fn a4_headings_and_the_large_numbers() {
    let m = model_in(&fixture(), "en");
    let h = &m["headings"];
    for (part, key) in [
        ("answers", "answer.title"),
        ("failures", "fail.title"),
        ("ranges", "tab.approved_items"),
        ("ready", "ready.title"),
        ("one_off", "tab.one_off"),
        ("pull_requests", "tab.prs"),
    ] {
        assert_eq!(h[part]["words"], en(key), "heading {part}");
    }
    assert_eq!(
        m["top"]["tiles"],
        json!([
            {"key": "needs_you", "count": 4, "words": en("answer.title")},
            {"key": "failed", "count": 5, "words": en("tab.failures")},
            {"key": "in_progress", "count": 8, "words": en("place.working.long")},
            {"key": "merged", "count": 1, "words": en("place.merged")},
        ])
    );
    // The tiles agree with the top line's own numbers.
    assert_eq!(m["top"]["tiles"][0]["count"], m["top"]["needs_you"]);
    assert_eq!(m["top"]["tiles"][1]["count"], m["top"]["failed"]);
    assert_eq!(m["top"]["updated_words"], Value::Null);
}

#[test]
fn a5_the_words_are_in_the_persons_language_and_the_keys_are_not() {
    let s = fixture();
    let m_en = model_in(&s, "en");
    let m_ja = model_in(&s, "ja");
    let ja = Words::new("ja");
    assert_ne!(ja.get("range.in_progress"), en("range.in_progress"));
    // The same state keys, the words of the same keys.
    let r_en = find(&m_en["ranges"], "id", &json!(1));
    let r_ja = find(&m_ja["ranges"], "id", &json!(1));
    assert_eq!(r_ja["row"]["state"], r_en["row"]["state"]);
    assert_eq!(r_ja["row"]["bar"], r_en["row"]["bar"]);
    assert_eq!(r_ja["row"]["state_words"], ja.get("range.in_progress"));
    let pr_ja = &find(&m_ja["pull_requests"], "pr", &json!(102))["row"];
    assert_eq!(pr_ja["state"], "checks_failed");
    assert_eq!(pr_ja["state_words"], ja.get("stage.checks_failed"));
    let a_ja = &find(&m_ja["answers"]["entries"], "id", &json!(21))["row"];
    assert_eq!(a_ja["state_words"], ja.get("place.needs_you"));
    assert_eq!(m_ja["headings"]["ready"]["words"], ja.get("ready.title"));
    assert_eq!(m_ja["top"]["tiles"][0]["words"], ja.get("answer.title"));
    assert_eq!(m_ja["top"]["tiles"][0]["key"], "needs_you");
    let loom = &find(&m_ja["projects"], "slug", &json!("loom"))["line"];
    assert_eq!(loom["state"], "failed");
    assert_eq!(
        loom["state_words"],
        ja.fill("tab.mark_failed", &[("n", "2".to_string())])
    );
}

/// The en.tsv templates as whole-string patterns.
fn templates() -> Vec<regex::Regex> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/locale/screen/en.tsv");
    let text = std::fs::read_to_string(&p).unwrap();
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .map(|(_, t)| {
            let parts: Vec<String> = regex::Regex::new(r"\{[a-z]+\}")
                .unwrap()
                .split(t)
                .map(regex::escape)
                .collect();
            regex::Regex::new(&format!("^{}$", parts.join(".+"))).unwrap()
        })
        .collect()
}

#[test]
fn a6_no_state_heading_or_tile_word_is_new() {
    let m = model_in(&fixture(), "en");
    let t = templates();
    let mut words: Vec<String> = Vec::new();
    fn collect(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => {
                for (k, e) in o {
                    if (k == "row" || k == "line")
                        && let Some(s) = e["state_words"].as_str()
                    {
                        out.push(s.to_string());
                    }
                    collect(e, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|e| collect(e, out)),
            _ => {}
        }
    }
    collect(&m, &mut words);
    for h in m["headings"].as_object().unwrap().values() {
        words.push(h["words"].as_str().unwrap().to_string());
    }
    for tile in arr(&m["top"]["tiles"]) {
        words.push(tile["words"].as_str().unwrap().to_string());
    }
    assert!(words.len() > 30, "{}", words.len());
    for w in &words {
        assert!(t.iter().any(|r| r.is_match(w)), "not from en.tsv: {w:?}");
    }
}
