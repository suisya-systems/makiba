//! Issue 2196: a shell step's `plain.why` is the secretary's reason alone, with no reason prefix
//! of its own, in every language: the card's own word ("Reason: {text}") is drawn beside it.
//! Non-ASCII is written as escapes: tools/check_language.py allows no Japanese under tests/.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-12-15T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_797_292_800_000;

const WHY: &str = "the worker needs it";

fn entry(lang: &str) -> Value {
    let status = json!({
        "makibad": {"pid": 1, "heartbeat_at": "2026-12-15T00:00:00.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [], "runs": [], "terminals": [], "anomalies": [],
        "pr_watches": [], "pull_requests": [], "ranges": [], "belt": [], "next_work": null,
        "pending": [{
            "id": 7, "status": "escalated", "kind": "question", "task_id": null,
            "question": "Run in your own shell", "created_at": "2026-12-15T00:00:00.000Z",
            "context": {"background": null, "if_yes": null, "if_no": null, "recommend": null,
                        "why": WHY},
            "plain": {"fixed": {"case": "shell_step", "step": "setting", "key": "network_hosts",
                                "project": "p", "value": "a.example", "how": null,
                                "after": null, "task": null, "why": WHY},
                      "tests": [], "shown": []},
            "shell": {"step": "setting", "key": "network_hosts", "project": "p",
                      "value": "a.example", "how": null, "after": null, "task": null,
                      "command": "makiba config set network_hosts a.example --project p"},
        }]
    });
    screen::model(&status, NOW_MS, &Words::new(lang))["answers"]["entries"][0].clone()
}

#[test]
fn a_shell_steps_why_carries_no_reason_prefix_in_english_and_japanese() {
    for lang in ["en", "ja"] {
        let e = entry(lang);
        assert_eq!(e["plain"]["why"], json!(WHY), "{lang}: {e}");
    }
}
