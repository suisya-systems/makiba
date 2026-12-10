//! Issue 1904: words written for a task's title are not shown when the Issue is given words for
//! another title (`runs[].issue_title`), as after a rename of the Issue.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

const OLD: &str = "Widgets lose their color";
const WORDS_TITLE: &str = "The person's words for the widgets";

/// A status with one one-off task titled `OLD` on Issue 42 and words written for `OLD`.
fn model(issue_title: Value) -> Value {
    let status = json!({
        "projects": [{"slug": "acme", "repo": "Acme/Widget"}],
        "runs": [{"task_id": "s-109", "project": "acme", "kind": "code", "status": "in_use",
                  "stage": "verified", "title": OLD, "issue": 42, "issue_title": issue_title,
                  "range_id": null}],
        "issue_words": [{"repo": "Acme/Widget", "issue": 42, "language": "ja", "for_title": OLD,
                         "title": WORDS_TITLE, "summary": "A summary."}],
    });
    screen::model(&status, 0, &Words::new("ja"))
}

#[test]
fn words_for_the_old_title_are_not_shown_after_a_rename() {
    let m = model(json!("Widgets lose their colour"));
    assert_eq!(m["one_off"][0]["title"], json!(OLD), "{m}");
    assert_eq!(m["one_off"][0].get("summary"), None, "{m}");
}

#[test]
fn a_status_with_no_issue_title_matches_the_tasks_title() {
    let m = model(Value::Null);
    assert_eq!(m["one_off"][0]["title"], json!(WORDS_TITLE), "{m}");
}
