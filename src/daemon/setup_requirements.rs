//! Issue 2328: the repository's requirements, one line each, as `makiba setup`, the secretary's
//! `project prepare` and the screen's setup view say them: found, not found or not known, and what
//! is lost without it under the project's `repository_mode` (under both while it is unset).
//!
//! The read keeps only each requirement's state (`record`); the words are built from the rows
//! `setup.req.*` of `roles/locale/screen/<lang>.tsv` where they are shown (`lines`), so no
//! surface has a wording of its own.

use crate::words::Words;
use serde_json::{Value, json};

/// The requirements in the order they are said.
pub(crate) const IDS: [&str; 12] = [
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

/// `found`; `missing` (read, and not there); `unknown` (the read failed or is cut short); `ask`
/// (reading cannot decide it: a question asks the person, with the consequence of "no").
pub(crate) const STATES: [&str; 4] = ["found", "missing", "unknown", "ask"];

/// The kept form of a read: each requirement's state, and the project's `repository_mode` when
/// it is chosen.
pub(super) fn record(states: &[(&str, &str)], mode: Option<&str>) -> Value {
    let items: Vec<Value> = states
        .iter()
        .map(|(id, state)| json!({"id": id, "state": state}))
        .collect();
    json!({"mode": mode, "items": items})
}

/// A kept read as the door accepts it: every requirement once, in order, with a known state and
/// a known mode. None for anything else, which a record kept without it also is.
pub(crate) fn checked(v: &Value) -> Option<Value> {
    let items = v["items"].as_array()?;
    if items.len() != IDS.len() {
        return None;
    }
    let mut states = Vec::new();
    for (item, id) in items.iter().zip(IDS) {
        let state = STATES.iter().find(|s| item["state"] == json!(**s))?;
        (item["id"] == json!(id)).then_some(())?;
        states.push((id, *state));
    }
    let mode = match &v["mode"] {
        Value::Null => None,
        m => Some(
            super::settings::REPOSITORY_MODES
                .iter()
                .find(|k| *m == json!(**k))?,
        ),
    };
    Some(record(&states, mode.copied()))
}

/// What is lost without `id`, under the mode kept: the mode's words, or both modes' while it is
/// unset.
fn loss(id: &str, mode: Option<&str>, w: &Words) -> String {
    let of = |m: &str| w.get(&format!("setup.req.{id}.{m}"));
    match mode {
        Some(m) => of(m),
        // One sentence when both modes lose the same.
        None if of("adapt") == of("limits") => of("adapt"),
        None => w.fill(
            "setup.req.both",
            &[("adapt", of("adapt")), ("limits", of("limits"))],
        ),
    }
}

fn name(id: &str, w: &Words) -> String {
    w.get(&format!("setup.req.{id}.name"))
}

/// The requirement lines of a kept read: `name: state`, and for a state that is a loss the words
/// of what is lost. A requirement asked as a question says so, and its question says the loss.
pub(crate) fn lines(req: &Value, w: &Words) -> Vec<String> {
    let mode = req["mode"].as_str();
    req["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let (id, state) = (item["id"].as_str()?, item["state"].as_str()?);
            let vals = [
                ("name", name(id, w)),
                ("state", w.get(&format!("setup.req.state.{state}"))),
            ];
            Some(match state {
                "missing" | "unknown" | "ask" => {
                    let key = if state == "ask" {
                        "setup.req.line.ask"
                    } else {
                        "setup.req.line.loss"
                    };
                    let [name, state] = vals;
                    w.fill(key, &[name, state, ("loss", loss(id, mode, w))])
                }
                _ => w.fill("setup.req.line", &vals),
            })
        })
        .collect()
}

/// What follows "no" to the question of an `ask` requirement `id`, under the mode kept.
pub(crate) fn consequence(id: &str, mode: Option<&str>, w: &Words) -> String {
    w.fill("setup.req.if_no", &[("loss", loss(id, mode, w))])
}

/// Whether the read left requirement `id` as a question.
pub(crate) fn is_asked(req: &Value, id: &str) -> bool {
    req["items"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["id"] == json!(id) && item["state"] == json!("ask"))
}
