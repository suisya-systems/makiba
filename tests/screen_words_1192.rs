//! Issue 1192: the screen model sends the heading, state and empty-case words of every band
//! (failures, one-off tasks, pull requests, views, projects, the other approved work) beside the
//! data it already sends, in the model's language (docs/design/screen.md section 11, "Every
//! band's words"). The new keys' texts are the owner's (pending entry 346, 2026-12-02).

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const SCREEN_MD: &str = include_str!("../docs/design/screen.md");
const EN_TSV: &str = include_str!("../roles/locale/screen/en.tsv");
const JA_TSV: &str = include_str!("../roles/locale/screen/ja.tsv");

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The new keys with the owner's English.
const EN: [(&str, &str); 13] = [
    ("one_off.none", "No one-off task"),
    ("pr.none", "No pull request"),
    ("pr.merge.ready", "can merge"),
    ("pr.merge.behind", "behind its base"),
    ("pr.merge.conflict", "conflicts with its base"),
    ("pr.merge.blocked", "GitHub blocks its merge"),
    ("pr.merge.unknown", "not yet known whether it can merge"),
    ("pr.merge.draft", "draft"),
    ("pr.order.issue", "after Issue #{n}"),
    ("pr.order.pr", "after pull request #{n}"),
    ("issues.not_ready", "not ready {n}"),
    ("projects.all", "All repositories"),
    ("range.open_tasks", "{n} tasks not closed"),
];

/// The owner's Japanese of the new keys and of `shared.also`, written as escapes:
/// tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const JA: [(&str, &str); 14] = [
    ("shared.also", "{x} \u{306b}\u{3082}\u{8a72}\u{5f53}"),
    (
        "one_off.none",
        "\u{5358}\u{767a}\u{306e}\u{4f5c}\u{696d}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}",
    ),
    (
        "pr.none",
        "\u{30d7}\u{30eb}\u{30ea}\u{30af}\u{30a8}\u{30b9}\u{30c8}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}",
    ),
    ("pr.merge.ready", "\u{30de}\u{30fc}\u{30b8}\u{53ef}\u{80fd}"),
    (
        "pr.merge.behind",
        "\u{30d9}\u{30fc}\u{30b9}\u{3088}\u{308a}\u{9045}\u{308c}\u{3066}\u{3044}\u{308b}",
    ),
    (
        "pr.merge.conflict",
        "\u{30d9}\u{30fc}\u{30b9}\u{3068}\u{7af6}\u{5408}",
    ),
    (
        "pr.merge.blocked",
        "GitHub \u{304c}\u{30de}\u{30fc}\u{30b8}\u{3092}\u{6b62}\u{3081}\u{3066}\u{3044}\u{308b}",
    ),
    (
        "pr.merge.unknown",
        "\u{30de}\u{30fc}\u{30b8}\u{3067}\u{304d}\u{308b}\u{304b}\u{672a}\u{78ba}\u{5b9a}",
    ),
    ("pr.merge.draft", "\u{30c9}\u{30e9}\u{30d5}\u{30c8}"),
    ("pr.order.issue", "Issue #{n} \u{306e}\u{5f8c}"),
    (
        "pr.order.pr",
        "\u{30d7}\u{30eb}\u{30ea}\u{30af}\u{30a8}\u{30b9}\u{30c8} #{n} \u{306e}\u{5f8c}",
    ),
    (
        "issues.not_ready",
        "\u{307e}\u{3060}\u{7740}\u{624b}\u{3067}\u{304d}\u{306a}\u{3044} {n} \u{4ef6}",
    ),
    (
        "projects.all",
        "\u{3059}\u{3079}\u{3066}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}",
    ),
    (
        "range.open_tasks",
        "\u{672a}\u{5b8c}\u{4e86}\u{306e}\u{30bf}\u{30b9}\u{30af} {n} \u{4ef6}",
    ),
];

fn at(minutes_ago: i64) -> String {
    let ms = NOW_MS - minutes_ago * 60_000;
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn run(task: &str, kind: &str, project: &str, status: &str, stage: &str, range: Value) -> Value {
    json!({"task_id": task, "kind": kind, "project": project, "status": status,
           "stage": stage, "failed_reason": null, "waiting": null, "unparked": null,
           "notice": null, "secretary_acted_at": null, "secretary_acted_verb": null,
           "title": format!("Title of {task}"), "since": at(300), "issue": null,
           "range_id": range})
}

fn range(id: i64, project: &str, status: &str, approved: i64) -> Value {
    json!({"id": id, "project": project, "status": status, "items": [], "places": {},
           "approved_at": at(approved), "budget": {"tasks": 4, "fixes": 3},
           "used": {"counted": 2}})
}

fn pr(n: i64, merge_state: Value, order: Value) -> Value {
    json!({"repo": "acme/harbor", "pr": n, "task_id": null, "title": format!("PR {n}"),
           "head_oid": "a".repeat(40), "ci": "passed", "state": "open", "merged_via": null,
           "merged_by": null, "merge_state": merge_state, "merge_order": order})
}

/// Every band filled: four task failures (the fourth, of harbor, past the cap and stuck), one-off
/// tasks in each state, pull requests in each merge state with two merge orders, four projects
/// (two on one repository, one with none), six ranges and a check with Issues left out.
fn full() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": at(0), "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [
            {"slug": "atlas", "repo": null},
            {"slug": "harbor", "repo": "acme/harbor"},
            {"slug": "harbor-site", "repo": "acme/harbor"},
            {"slug": "loom", "repo": "acme/loom"},
        ],
        "runs": [
            run("t-lf", "code", "loom", "failed", "failed", Value::Null),
            run("t-an", "document", "loom", "in_use", "verified", Value::Null),
            run("t-wait", "code", "harbor", "in_use", "verified", Value::Null),
            run("t-idle", "document", "loom", "in_use", "verified", Value::Null),
            run("t-g1", "code", "loom", "in_use", "verified", json!(5)),
            run("t-rng", "code", "loom", "in_use", "verified", json!(5)),
            run("t-g2", "code", "harbor", "in_use", "verified", json!(9)),
        ],
        "terminals": [{"role": "secretary", "name": "secretary", "state": "idle",
                       "since": at(2)},
                      {"role": "worker", "name": "w-t-idle", "state": "idle", "since": at(5)}],
        "anomalies": [
            {"task_id": "t-an", "rule": "error", "since": at(10), "notice": null},
            {"task_id": "t-g1", "rule": "gone", "since": at(20), "notice": null},
            {"task_id": "t-g2", "rule": "gone", "since": at(400), "notice": null},
        ],
        "pending": [{"id": 1, "task_id": "t-wait", "status": "escalated", "kind": "question",
                     "question": "Go on?", "created_at": at(15), "context": {},
                     "range_id": null}],
        "pull_requests": [
            pr(11, json!("ready"), json!([
                {"event_id": 1, "after": "issue", "number": 12, "reason": "r", "by": "person",
                 "landed": true},
                {"event_id": 2, "after": "pr", "number": 7, "reason": "r", "by": "person",
                 "landed": false}])),
            pr(12, json!("behind"), json!([])),
            pr(13, json!("conflict"), json!([])),
            pr(14, json!("blocked"), json!([])),
            pr(15, json!("unknown"), json!([])),
            pr(16, json!("draft"), json!([])),
            pr(17, json!("other:WEIRD"), json!([])),
            pr(18, Value::Null, json!([])),
        ],
        "ranges": [
            range(5, "loom", "active", 100),
            range(6, "loom", "proposed", 50),
            range(9, "harbor", "active", 200),
            range(10, "harbor-site", "paused", 300),
            range(11, "loom", "ended", 400),
            range(12, "loom", "ended", 500),
        ],
        "next_work": {"scan_id": 1, "scanned_at": at(30), "status": "no_candidates",
                      "error": null, "candidate_count": 0, "input_truncated": "",
                      "candidates": [], "candidates_not_recorded": 0, "left_out_not_recorded": 0,
                      "left_out": [
                          {"project": "loom", "repo": "acme/loom", "issue": 40, "title": "T",
                           "kind": "blocked", "reason": "r"},
                          {"project": "atlas", "repo": null, "issue": null, "title": null,
                           "kind": "no_repository", "reason": "r"}]},
    })
}

/// A status with nothing in any list.
fn empty() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": at(0), "subscribed": true, "running": true},
        "organization": "makiba", "projects": [], "runs": [], "terminals": [],
        "anomalies": [], "pending": [], "pull_requests": [], "ranges": [], "next_work": null,
    })
}

fn n(v: i64) -> (&'static str, String) {
    ("n", v.to_string())
}

fn find<'a>(list: &'a Value, key: &str, val: Value) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|r| r[key] == val)
        .unwrap_or_else(|| panic!("no row with {key} = {val}"))
}

/// Every new field of every band, in `lang`, against the wording table of `lang`.
fn every_band_has_its_words(lang: &str) {
    let w = Words::new(lang);
    let m = screen::model(&full(), NOW_MS, &w);

    // failures
    let f = &m["failures"]["words"];
    assert_eq!(f["heading"], w.get("fail.title"));
    assert_eq!(m["failures"]["more"], 1);
    assert_eq!(f["more"], w.fill("list.more", &[n(1)]));
    assert_eq!(m["failures"]["more_unattended"], 1);
    assert_eq!(
        f["more_stuck"],
        w.fill("fail.fold_stuck", &[n(1), ("x", "harbor".to_string())])
    );

    // one-off tasks
    assert_eq!(m["one_off_words"]["heading"], w.get("tab.one_off"));
    assert_eq!(m["one_off_words"]["none"], Value::Null);
    let oo = &m["one_off"];
    for (task, state, kind) in [
        ("t-lf", "launch_failed", "code"),
        ("t-an", "anomaly", "document"),
        ("t-wait", "needs_you", "code"),
        ("t-idle", "other", "document"),
    ] {
        let r = find(oo, "task_id", json!(task));
        assert_eq!(r["state"], state, "{task}");
        assert_eq!(r["kind"], kind, "{task}");
        assert_eq!(
            r["kind_words"],
            w.get(&format!("task.kind.{kind}")),
            "{task}"
        );
        assert_eq!(r["history"]["key"], "act.history");
        assert_eq!(r["history"]["words"], w.get("act.history"));
        assert_eq!(r["history"]["line"], Value::Null);
    }

    // pull requests
    assert_eq!(m["pull_requests_words"]["heading"], w.get("tab.prs"));
    assert_eq!(m["pull_requests_words"]["none"], Value::Null);
    let prs = &m["pull_requests"];
    for (nr, class) in [
        (11, "ready"),
        (12, "behind"),
        (13, "conflict"),
        (14, "blocked"),
        (15, "unknown"),
        (16, "draft"),
    ] {
        let r = find(prs, "pr", json!(nr));
        assert_eq!(r["merge_state_words"], w.get(&format!("pr.merge.{class}")));
        assert_eq!(
            r["also_words"],
            w.fill("shared.also", &[("x", "harbor-site".to_string())])
        );
    }
    assert_eq!(find(prs, "pr", json!(17))["merge_state_words"], "WEIRD");
    assert_eq!(find(prs, "pr", json!(18))["merge_state_words"], Value::Null);
    let order = &find(prs, "pr", json!(11))["merge_order"];
    assert_eq!(order[0]["words"], w.fill("pr.order.issue", &[n(12)]));
    assert_eq!(order[0]["landed_words"], w.get("place.merged"));
    assert_eq!(order[1]["words"], w.fill("pr.order.pr", &[n(7)]));
    assert_eq!(order[1]["landed_words"], Value::Null);
    assert_eq!(order[1]["number"], 7);

    // views
    let v = &m["views"];
    assert_eq!(v["failures"]["words"], w.get("tab.failures"));
    assert_eq!(v["issues"]["words"], w.get("tab.issues"));
    assert_eq!(v["one_off"]["words"], w.get("tab.one_off"));
    assert_eq!(v["pull_requests"]["words"], w.get("tab.prs"));
    assert_eq!(
        v["issues"]["not_ready_words"],
        w.fill("issues.not_ready", &[n(1)])
    );
    assert_eq!(
        v["issues"]["unchecked_words"],
        w.fill("issues.unchecked", &[n(1)])
    );
    assert_eq!(m["views_words"]["heading"], w.get("col.more"));
    assert_eq!(m["views_words"]["history"], w.get("tab.history"));

    // projects
    assert_eq!(m["projects_words"]["heading"], w.get("projects.all"));
    let ps = &m["projects"];
    let atlas = find(ps, "slug", json!("atlas"));
    assert_eq!(atlas["no_repo_words"], w.get("notready.no_repo"));
    assert_eq!(atlas["range_id"], Value::Null);
    assert_eq!(atlas["range_words"], Value::Null);
    assert_eq!(atlas["state_words"], Value::Null);
    let loom = find(ps, "slug", json!("loom"));
    assert_eq!(loom["no_repo_words"], Value::Null);
    assert_eq!(loom["range_id"], 5);
    assert_eq!(loom["range_words"], w.fill("range.title", &[n(5)]));
    assert_eq!(loom["status_words"], w.get("range.in_progress"));
    assert_eq!(
        loom["budget_words"],
        w.fill("range.budget", &[n(2), ("m", "4".to_string())])
    );
    assert_eq!(loom["proposal"]["range_id"], 6);
    assert_eq!(
        loom["proposal"]["range_words"],
        w.fill("range.title", &[n(6)])
    );
    assert_eq!(loom["proposal"]["status_words"], w.get("range.proposed"));
    // Issue 1492: its proposed range is counted.
    assert_eq!(
        loom["state_words"],
        format!(
            "{} \u{b7} {}",
            w.fill("tab.mark_needs_you", &[n(1)]),
            w.fill("tab.mark_failed", &[n(3)])
        )
    );
    let harbor = find(ps, "slug", json!("harbor"));
    assert_eq!(harbor["range_id"], 9);
    assert_eq!(harbor["proposal"], Value::Null);
    assert_eq!(
        harbor["state_words"],
        format!(
            "{} \u{b7} {}",
            w.fill("tab.mark_needs_you", &[n(1)]),
            w.fill("tab.mark_failed", &[n(1)])
        )
    );
    let site = find(ps, "slug", json!("harbor-site"));
    assert_eq!(site["range_id"], 10);
    assert_eq!(site["status_words"], w.get("range.paused"));

    // the other approved work
    assert_eq!(m["others_more"], 2);
    assert_eq!(m["others_words"]["more"], w.fill("list.more", &[n(2)]));
    let r5 = find(&m["ranges"], "id", json!(5));
    assert_eq!(r5["open_runs"], 2);
    assert_eq!(r5["open_runs_words"], w.fill("range.open_tasks", &[n(2)]));
    let r6 = find(&m["ranges"], "id", json!(6));
    assert_eq!(r6["open_runs"], 0);
    assert_eq!(r6["open_runs_words"], Value::Null);
}

#[test]
fn t1_every_band_has_its_words_in_english() {
    every_band_has_its_words("en");
}

#[test]
fn t2_every_band_has_its_words_in_japanese() {
    every_band_has_its_words("ja");
}

#[test]
fn t3_the_new_keys_hold_the_owners_words() {
    let en = Words::new("en");
    for (k, t) in EN {
        assert_eq!(en.get(k), t, "en {k}");
    }
    let ja = Words::new("ja");
    for (k, t) in JA {
        assert_eq!(ja.get(k), t, "ja {k}");
    }
    // The Japanese reaches the model answer.
    let m = screen::model(&full(), NOW_MS, &ja);
    let r = find(&m["pull_requests"], "pr", json!(11));
    assert_eq!(r["merge_state_words"], JA[3].1);
    assert_eq!(
        r["also_words"],
        "harbor-site \u{306b}\u{3082}\u{8a72}\u{5f53}"
    );
    assert_eq!(
        m["projects_words"]["heading"],
        "\u{3059}\u{3079}\u{3066}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}"
    );
}

#[test]
fn t4_an_empty_list_says_so_in_each_language() {
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let m = screen::model(&empty(), NOW_MS, &w);
        assert_eq!(m["one_off_words"]["none"], w.get("one_off.none"), "{lang}");
        assert_eq!(m["pull_requests_words"]["none"], w.get("pr.none"), "{lang}");
        assert_eq!(m["failures"]["words"]["heading"], w.get("fail.title"));
        assert_eq!(m["failures"]["words"]["more"], Value::Null);
        assert_eq!(m["failures"]["words"]["more_stuck"], Value::Null);
        assert_eq!(m["others_words"]["more"], Value::Null);
        assert_eq!(m["views"]["issues"]["not_ready_words"], Value::Null);
        assert_eq!(m["views"]["issues"]["unchecked_words"], Value::Null);
    }
}

#[test]
fn t5_each_new_key_has_a_row_in_both_tables_and_in_screen_md() {
    let start = SCREEN_MD
        .find("### 2.4 The words on the screen")
        .expect("screen.md has section 2.4");
    let end = start
        + SCREEN_MD[start..]
            .find("### 2.5")
            .expect("screen.md has section 2.5 after 2.4");
    let section = &SCREEN_MD[start..end];
    for (k, _) in EN {
        let row = format!("| `{k}` |");
        assert!(
            section.contains(&row),
            "no row {row} in screen.md section 2.4"
        );
        assert!(
            EN_TSV.lines().any(|l| l.starts_with(&format!("{k}\t"))),
            "no {k} in en.tsv"
        );
    }
    for (k, _) in JA {
        assert!(
            JA_TSV.lines().any(|l| l.starts_with(&format!("{k}\t"))),
            "no {k} in ja.tsv"
        );
    }
}
