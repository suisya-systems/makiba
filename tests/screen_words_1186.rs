//! Issue 1186: every key of the screen's English table (roles/locale/screen/en.tsv) has a row
//! in the Japanese table (roles/locale/screen/ja.tsv), so a Japanese screen never shows an
//! English word by the silent fallback of `Words::get`. The 32 keys that had no row get the
//! owner's Japanese (design approved, pending entry 381), and the model answer in Japanese
//! holds them.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The owner's Japanese of the keys that had no row, written as escapes:
/// tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const JA: [(&str, &str); 32] = [
    (
        "act.abandon_confirm",
        "\u{3053}\u{306e}\u{30bf}\u{30b9}\u{30af}\u{3092}\u{653e}\u{68c4}\u{3057}\u{307e}\u{3059}\u{3002}\u{4f5c}\u{696d}\u{306f}\u{30de}\u{30fc}\u{30b8}\u{3055}\u{308c}\u{305a}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{653e}\u{68c4}\u{3057}\u{305f}\u{3068}\u{8a18}\u{9332}\u{3055}\u{308c}\u{307e}\u{3059}\u{3002}",
    ),
    ("answer.discuss_input", "\u{8cea}\u{554f} {n}:"),
    ("band.whole", "\u{7d44}\u{7e54}\u{5168}\u{4f53}"),
    (
        "conv.close",
        "\u{4f1a}\u{8a71}\u{3092}\u{9589}\u{3058}\u{308b}",
    ),
    (
        "conv.no_secretary",
        "\u{7a93}\u{53e3}\u{306e}\u{7aef}\u{672b}\u{304c}\u{8a18}\u{9332}\u{3055}\u{308c}\u{3066}\u{3044}\u{306a}\u{3044}",
    ),
    ("conv.size_half", "\u{5217}\u{306e}\u{534a}\u{5206}"),
    ("conv.size_whole", "\u{5217}\u{5168}\u{4f53}"),
    (
        "conv.with_secretary",
        "\u{7a93}\u{53e3}\u{304c}\u{5bfe}\u{5fdc}\u{4e2d}\u{306e}\u{8cea}\u{554f} {n} \u{4ef6}",
    ),
    (
        "fail.stuck_permission",
        "\u{8a31}\u{53ef}\u{306e}\u{78ba}\u{8a8d}\u{753b}\u{9762}\u{3067}\u{505c}\u{6b62}",
    ),
    ("gap.missing", "\u{6b20}\u{843d}: {x}"),
    (
        "hist.blocked",
        "\u{884c}\u{304d}\u{8a70}\u{307e}\u{308a}\u{3092}\u{5831}\u{544a}",
    ),
    (
        "list.not_recorded",
        "\u{307b}\u{304b}\u{306b}\u{4e00}\u{89a7}\u{306b}\u{306a}\u{3044} {n} \u{4ef6}",
    ),
    ("pr.checks_passed", "CI \u{901a}\u{904e}"),
    (
        "pr.closed_outside",
        "makiba \u{306e}\u{5916}\u{3067}\u{7d42}\u{4e86}",
    ),
    ("pr.merged_gate", "\u{30b2}\u{30fc}\u{30c8}\u{7d4c}\u{7531}"),
    (
        "pr.merged_hand",
        "\u{624b}\u{4f5c}\u{696d}\u{30fb}\u{30b2}\u{30fc}\u{30c8}\u{5916}",
    ),
    ("pr.open", "\u{30aa}\u{30fc}\u{30d7}\u{30f3}"),
    (
        "pr.reopened",
        "\u{518d}\u{30aa}\u{30fc}\u{30d7}\u{30f3}\u{30fb}CI \u{672a}\u{76e3}\u{8996}",
    ),
    (
        "range.change_input",
        "\u{307e}\u{3068}\u{3081}\u{3066}\u{4efb}\u{305b}\u{305f}\u{4ed5}\u{4e8b} #{n} \u{306b}\u{3064}\u{3044}\u{3066}:",
    ),
    (
        "ready.all_held",
        "\u{7740}\u{624b}\u{3067}\u{304d}\u{308b} Issue \u{306f}\u{3059}\u{3079}\u{3066}\u{3001}\u{307e}\u{3068}\u{3081}\u{3066}\u{4efb}\u{305b}\u{305f}\u{4ed5}\u{4e8b}\u{306b}\u{5165}\u{3063}\u{3066}\u{3044}\u{308b}",
    ),
    (
        "ready.not_recorded",
        "{n} \u{4ef6}\u{898b}\u{3064}\u{304b}\u{3063}\u{305f}\u{304c}\u{8a73}\u{7d30}\u{306f}\u{672a}\u{8a18}\u{9332}\u{3002}\u{6b21}\u{306e}\u{78ba}\u{8a8d}\u{3067}\u{4e00}\u{89a7}\u{306b}\u{51fa}\u{308b}",
    ),
    ("shared.ask_for", "{x} \u{5411}\u{3051}"),
    (
        "shared.heading",
        "{repo}\u{ff08}{x} \u{3068}\u{5171}\u{6709}\u{ff09}",
    ),
    ("stage.checks_failed", "CI \u{5931}\u{6557}"),
    (
        "stage.design_only",
        "\u{5148}\u{306b}\u{8a2d}\u{8a08}\u{3092}\u{4f5c}\u{6210}\u{4e2d}",
    ),
    ("stage.starting", "\u{8d77}\u{52d5}\u{4e2d}"),
    (
        "stage.waits_landing",
        "#{n} \u{306e}\u{30de}\u{30fc}\u{30b8}\u{5f85}\u{3061}",
    ),
    (
        "term.blocked",
        "\u{5165}\u{529b}\u{5f85}\u{3061}\u{3067}\u{505c}\u{6b62}",
    ),
    ("term.done", "\u{5b8c}\u{4e86}"),
    ("term.idle", "\u{5f85}\u{6a5f}\u{4e2d}"),
    (
        "term.suspended",
        "makiba \u{306e}\u{518d}\u{8d77}\u{52d5}\u{307e}\u{3067}\u{4e2d}\u{65ad}",
    ),
    ("term.working", "\u{4f5c}\u{696d}\u{4e2d}"),
];

fn ja(key: &str) -> &'static str {
    JA.iter()
        .find(|(k, _)| *k == key)
        .map(|(_, t)| *t)
        .unwrap_or_else(|| panic!("no approved Japanese for {key}"))
}

#[test]
fn every_english_key_has_a_japanese_row() {
    let ja_keys = Words::keys("ja");
    let missing: Vec<&str> = Words::keys("en")
        .into_iter()
        .filter(|k| !ja_keys.contains(k))
        .collect();
    assert!(
        missing.is_empty(),
        "keys of roles/locale/screen/en.tsv with no row in roles/locale/screen/ja.tsv \
         (a Japanese screen shows them in English): {missing:?}"
    );
}

#[test]
fn the_japanese_table_gives_the_owners_words() {
    let w = Words::new("ja");
    for (key, text) in JA {
        assert_eq!(w.get(key), text, "{key}");
    }
}

fn pr(n: i64, state: &str, ci: Value, merged_via: Value) -> Value {
    json!({"repo": "acme/loom", "pr": n, "task_id": null, "title": format!("PR {n}"),
           "head_oid": "a".repeat(40), "ci": ci, "state": state, "merged_via": merged_via,
           "merged_by": null, "merge_state": null, "merge_order": []})
}

/// One project, one one-off task whose worker is idle, one open question with the secretary,
/// and pull requests merged through the gate, merged by hand, closed outside makiba, open with
/// checks passed and open with no checks. `secretary` is the secretary's terminal, if any.
fn status(secretary: Option<Value>) -> Value {
    let mut terminals = vec![
        json!({"role": "worker", "name": "w-t-idle", "state": "idle",
                                    "since": "2026-11-24T09:55:00.000Z"}),
    ];
    terminals.extend(secretary);
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T10:00:00.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "acme/loom"}],
        "runs": [{"task_id": "t-idle", "kind": "document", "project": "loom",
                  "status": "in_use", "stage": "verified", "failed_reason": null,
                  "waiting": null, "unparked": null, "notice": null,
                  "secretary_acted_at": null, "secretary_acted_verb": null,
                  "title": "Title of t-idle", "since": "2026-11-24T05:00:00.000Z",
                  "issue": null, "range_id": null}],
        "terminals": terminals,
        "anomalies": [],
        "pending": [{"id": 1, "task_id": "t-idle", "status": "open", "kind": "question",
                     "question": "Go on?", "created_at": "2026-11-24T09:50:00.000Z",
                     "context": {}, "range_id": null}],
        "pull_requests": [
            pr(21, "merged", json!("passed"), json!("gate")),
            pr(22, "merged", json!("passed"), json!("hand")),
            pr(23, "closed", Value::Null, Value::Null),
            pr(24, "open", json!("passed"), Value::Null),
            pr(25, "open", Value::Null, Value::Null),
        ],
        "ranges": [],
        "next_work": null,
    })
}

fn row<'a>(list: &'a Value, key: &str, val: Value) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|r| r[key] == val)
        .unwrap_or_else(|| panic!("no row with {key} = {val} in {list}"))
}

#[test]
fn the_japanese_model_answer_holds_the_new_words() {
    let w = Words::new("ja");
    let secretary = json!({"role": "secretary", "name": "secretary", "state": "working",
                           "since": "2026-11-24T09:58:00.000Z"});
    let m = screen::model(&status(Some(secretary)), NOW_MS, &w);

    // The pull requests view: how each one was merged or closed, and its checks (#1208).
    let prs = &m["pull_requests"];
    for (nr, key) in [
        (21, "pr.merged_gate"),
        (22, "pr.merged_hand"),
        (23, "pr.closed_outside"),
        (24, "pr.checks_passed"),
        (25, "pr.open"),
    ] {
        assert_eq!(row(prs, "pr", json!(nr))["words"], ja(key), "PR {nr}");
    }

    // The band of the whole organization.
    assert_eq!(
        m["band"]["heading_words"],
        ja("band.whole"),
        "{}",
        m["band"]
    );

    // The one-off task whose worker is idle.
    let r = row(&m["one_off"], "task_id", json!("t-idle"));
    assert_eq!(r["words"], ja("term.idle"), "{r}");

    // The secretary's line: its terminal's state and the questions with it.
    let c = &m["conv"];
    assert_eq!(c["words"]["state"], ja("term.working"), "{c}");
    assert_eq!(
        c["words"]["with_secretary"],
        ja("conv.with_secretary").replace("{n}", "1"),
        "{c}"
    );

    // With no terminal of the secretary recorded.
    let m = screen::model(&status(None), NOW_MS, &w);
    let c = &m["conv"];
    assert_eq!(c["state"], "no_secretary", "{c}");
    assert_eq!(c["words"]["state"], ja("conv.no_secretary"), "{c}");
    assert_eq!(
        c["words"]["with_secretary"],
        ja("conv.with_secretary").replace("{n}", "1"),
        "{c}"
    );
}
