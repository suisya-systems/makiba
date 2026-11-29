//! `makiba holder-cost` (Issue 699, spec section 12): what the holders cost over a span of event
//! ids, read from the read surface of `makiba events --json` only. It writes nothing and needs
//! no `makibad`. A count the events cannot give is null, with an entry of `unknown` naming the
//! record that is missing; nothing is estimated.

use crate::spec::ErrorKind;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

/// How many events one read of the span asks for (the read surface's own bound).
const PAGE: u32 = 1000;

/// The events of `from..=to`, oldest first, through `status_local::events`.
pub fn span(path: &Path, from: i64, to: i64) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut after = from - 1;
    loop {
        let page = crate::status_local::events(path, after, Some(PAGE), None)?;
        let events = page["events"].as_array().cloned().unwrap_or_default();
        let Some(last) = events.last().and_then(|e| e["id"].as_i64()) else {
            break;
        };
        let full = events.len() as u32 == PAGE;
        out.extend(
            events
                .into_iter()
                .filter(|e| e["id"].as_i64().is_some_and(|id| id <= to)),
        );
        if last >= to || !full {
            break;
        }
        after = last;
    }
    Ok(out)
}

fn id(e: &Value) -> i64 {
    e["id"].as_i64().unwrap_or(0)
}

/// The task an event is of: its payload's `task_id`, else the event's own.
fn task_of(e: &Value) -> Option<&str> {
    e["payload"]["task_id"]
        .as_str()
        .or_else(|| e["task_id"].as_str())
}

fn is_kind(e: &Value, kind: &str) -> bool {
    e["kind"] == kind
}

fn person_request(e: &Value) -> bool {
    is_kind(e, "command_received") && e["actor"] == "person"
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn ids(es: &[&Value]) -> String {
    es.iter()
        .map(|e| id(e).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The report over `events` (the events of the span `from..=to`, oldest first).
pub fn report(events: &[Value], from: i64, to: i64) -> Value {
    let mut unknown: Vec<Value> = Vec::new();
    let mut note = |count: String, missing: String| {
        unknown.push(json!({"count": count, "missing": missing}));
    };
    let requests: Vec<&Value> = events.iter().filter(|e| person_request(e)).collect();
    let old: Vec<&Value> = requests
        .iter()
        .copied()
        .filter(|e| e["payload"].get("verb").is_none())
        .collect();
    // Which task an old request was for cannot be read, so none of them is "naming no task".
    let unattributed = if old.is_empty() {
        json!(
            requests
                .iter()
                .filter(|e| {
                    let p = &e["payload"];
                    p["task_id"].is_null() && p["tasks"].is_null()
                })
                .count()
        )
    } else {
        note(
            "the person-key requests naming no task".into(),
            format!(
                "command_received.verb and task_id (events {}: recorded before Issue 699)",
                ids(&old)
            ),
        );
        Value::Null
    };
    // A task's start: its first accepted `dispatch` request or `belt_dispatched` in the span. A
    // refused dispatch (of a task that exists already, say) starts nothing.
    let mut starts: BTreeMap<&str, i64> = BTreeMap::new();
    for e in events {
        let start = (is_kind(e, "command_received")
            && e["payload"]["verb"] == "dispatch"
            && e["payload"]["status"] == "accepted")
            || is_kind(e, "belt_dispatched");
        if let (true, Some(t)) = (start, task_of(e)) {
            starts.entry(t).or_insert(id(e));
        }
    }
    let merges: Vec<&Value> = events.iter().filter(|e| is_kind(e, "pr_merged")).collect();
    let mut landed = Vec::new();
    let mut counts: Vec<Option<BTreeMap<String, u64>>> = Vec::new();
    let mut approved = Vec::new();
    for m in &merges {
        let p = &m["payload"];
        let task = task_of(m);
        let what = format!(
            "person-key requests of {}#{} (event {})",
            p["repo"].as_str().unwrap_or("-"),
            p["pr"],
            id(m)
        );
        let count = match task {
            None => {
                note(what, format!("pr_merged.task_id (event {})", id(m)));
                None
            }
            Some(t) => {
                let start = starts.get(t).copied().filter(|s| *s < id(m));
                // The requests between the task's start and its landing.
                let between = |e: &&Value| start.is_some_and(|s| id(e) >= s && id(e) < id(m));
                let legacy: Vec<&Value> = old.iter().copied().filter(between).collect();
                if !legacy.is_empty() {
                    note(
                        what.clone(),
                        format!(
                            "command_received.verb and task_id (events {}: recorded before Issue 699)",
                            ids(&legacy)
                        ),
                    );
                }
                let shared: Vec<&Value> = requests
                    .iter()
                    .copied()
                    .filter(between)
                    .filter(|e| {
                        e["payload"]["tasks"]
                            .as_array()
                            .is_some_and(|ts| ts.iter().any(|x| x == t))
                    })
                    .collect();
                if start.is_none() {
                    note(
                        what.clone(),
                        format!(
                            "the start of {t} in the span (its dispatch command_received or belt_dispatched; requests before event {from} are not read)"
                        ),
                    );
                }
                for s in &shared {
                    let tasks: Vec<&str> = s["payload"]["tasks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    note(
                        what.clone(),
                        format!(
                            "command_received.task_id (event {} names a pull request shared by {})",
                            id(s),
                            tasks.join(", ")
                        ),
                    );
                }
                match start {
                    Some(start) if legacy.is_empty() && shared.is_empty() => {
                        let mut by: BTreeMap<String, u64> = BTreeMap::new();
                        for e in &requests {
                            if id(e) >= start && id(e) < id(m) && e["payload"]["task_id"] == t {
                                let verb = e["payload"]["verb"].as_str().unwrap_or("-");
                                *by.entry(verb.to_string()).or_default() += 1;
                            }
                        }
                        Some(by)
                    }
                    _ => None,
                }
            }
        };
        let person_requests = count.as_ref().map_or(
            Value::Null,
            |by| json!({"total": by.values().sum::<u64>(), "by_verb": by}),
        );
        landed.push(json!({"event_id": id(m), "repo": p["repo"], "pr": p["pr"],
                           "task_id": task, "person_requests": person_requests}));
        counts.push(count);
        match p["head_oid"].as_str() {
            None => note(
                format!(
                    "whether {}#{} landed by a signed approval",
                    p["repo"].as_str().unwrap_or("-"),
                    p["pr"]
                ),
                format!("pr_merged.head_oid (event {})", id(m)),
            ),
            Some(head) => {
                let repo = p["repo"].as_str().unwrap_or("");
                let found = events.iter().filter(|a| id(a) < id(m)).find(|a| {
                    let q = &a["payload"];
                    is_kind(a, "acceptance_approved")
                        && q["pr"] == p["pr"]
                        && q["head"] == head
                        && ["repo", "github_repo"]
                            .iter()
                            .any(|k| q[k].as_str().is_some_and(|r| r.eq_ignore_ascii_case(repo)))
                });
                if let Some(a) = found {
                    approved.push(json!({"event_id": id(m), "repo": p["repo"], "pr": p["pr"],
                                         "head": head, "task_id": task,
                                         "approval_event": id(a)}));
                }
            }
        }
    }
    let median = if counts.is_empty() {
        note(
            "the median of person-key requests".into(),
            "pr_merged (none in the span)".into(),
        );
        Value::Null
    } else if counts.iter().all(Option::is_some) {
        let counts: Vec<BTreeMap<String, u64>> = counts.into_iter().flatten().collect();
        let verbs: BTreeSet<&String> = counts.iter().flat_map(|c| c.keys()).collect();
        let by: Map<String, Value> = verbs
            .iter()
            .map(|v| {
                let xs = counts
                    .iter()
                    .map(|c| c.get(*v).copied().unwrap_or(0) as f64)
                    .collect();
                ((*v).clone(), json!(median(xs)))
            })
            .collect();
        let total = median(
            counts
                .iter()
                .map(|c| c.values().sum::<u64>() as f64)
                .collect(),
        );
        json!({"total": total, "by_verb": by})
    } else {
        Value::Null
    };
    let mut stopped = Vec::new();
    for c in events.iter().filter(|e| is_kind(e, "run_closed")) {
        let Some(t) = task_of(c) else { continue };
        let landings: Vec<i64> = merges
            .iter()
            .filter(|m| task_of(m) == Some(t))
            .map(|m| id(m))
            .collect();
        if landings.is_empty() {
            continue;
        }
        let p = &c["payload"];
        let limit = !p["limit"].is_null();
        match p["status"].as_str() {
            None => note(
                format!(
                    "whether run {t}, which landed, was stopped (event {})",
                    id(c)
                ),
                format!("run_closed.status (event {})", id(c)),
            ),
            Some(status) if status == "abandoned" || limit => stopped.push(
                json!({"task_id": t, "close_event": id(c), "status": status, "limit": limit,
                       "merges": landings}),
            ),
            Some(_) => {}
        }
    }
    json!({
        "span": {"from": from, "to": to},
        "landed": landed,
        "median": median,
        "unattributed": unattributed,
        "stopped_landed": stopped,
        "approved_landings": approved,
        "unknown": unknown,
    })
}

fn by_verb(v: &Value) -> String {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, n)| format!("{k}={n}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The report as lines of text.
pub fn text(r: &Value) -> String {
    let mut out = format!(
        "holder cost, events {} to {}\nlanded pull requests:\n",
        r["span"]["from"], r["span"]["to"]
    );
    for l in r["landed"].as_array().into_iter().flatten() {
        let count = match &l["person_requests"] {
            Value::Null => "unknown (see below)".to_string(),
            c => format!("{} ({})", c["total"], by_verb(&c["by_verb"])),
        };
        out += &format!(
            "  {}#{} {} (event {}): person-key requests {count}\n",
            l["repo"].as_str().unwrap_or("-"),
            l["pr"],
            l["task_id"].as_str().unwrap_or("-"),
            l["event_id"]
        );
    }
    out += &match &r["median"] {
        Value::Null => "median: unknown\n".to_string(),
        m => format!("median: {} ({})\n", m["total"], by_verb(&m["by_verb"])),
    };
    out += &match &r["unattributed"] {
        Value::Null => "person-key requests naming no task: unknown (see below)\n".to_string(),
        n => format!("person-key requests naming no task: {n}\n"),
    };
    out += "runs stopped whose pull request landed:\n";
    for s in r["stopped_landed"].as_array().into_iter().flatten() {
        out += &format!(
            "  {} {}{} (close event {}, merges {})\n",
            s["task_id"].as_str().unwrap_or("-"),
            s["status"].as_str().unwrap_or("-"),
            if s["limit"] == true {
                ", with a limit"
            } else {
                ""
            },
            s["close_event"],
            s["merges"]
        );
    }
    out += "landed by a signed approval:\n";
    for a in r["approved_landings"].as_array().into_iter().flatten() {
        out += &format!(
            "  {}#{} {} (approval event {})\n",
            a["repo"].as_str().unwrap_or("-"),
            a["pr"],
            a["task_id"].as_str().unwrap_or("-"),
            a["approval_event"]
        );
    }
    out += "unknown:\n";
    for u in r["unknown"].as_array().into_iter().flatten() {
        out += &format!(
            "  {}: missing {}\n",
            u["count"].as_str().unwrap_or("-"),
            u["missing"].as_str().unwrap_or("-")
        );
    }
    out
}

/// `makiba holder-cost`: the report of `from..=to`, as one object (`--json`) or text.
pub fn main(from: i64, to: i64, as_json: bool) -> ExitCode {
    if to < from {
        eprintln!("makiba holder-cost: --to ({to}) is before --from ({from})");
        return crate::cli::exit(ErrorKind::Usage.exit_code());
    }
    let path = crate::daemon::state_dir().join("state.db");
    match span(&path, from, to) {
        Ok(events) => {
            let r = report(&events, from, to);
            if as_json {
                println!("{r}");
            } else {
                print!("{}", text(&r));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("makiba holder-cost: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: i64, kind: &str, actor: &str, task: Option<&str>, payload: Value) -> Value {
        json!({"id": id, "kind": kind, "actor": actor, "task_id": task, "payload": payload})
    }

    fn ask(id: i64, verb: &str, status: &str, task: &str) -> Value {
        ev(
            id,
            "command_received",
            "person",
            None,
            json!({"command_id": id, "verb": verb, "status": status, "task_id": task}),
        )
    }

    fn merged(id: i64, task: &str) -> Value {
        ev(
            id,
            "pr_merged",
            "makibad",
            Some(task),
            json!({"repo": "o/r", "pr": id, "task_id": task, "head_oid": "a".repeat(40)}),
        )
    }

    #[test]
    fn a_refused_dispatch_starts_nothing() {
        // t1 was dispatched before the span; a second dispatch of it in the span was refused.
        let events = [
            ask(10, "dispatch", "rejected", "t1"),
            ask(11, "peek", "rejected", "t1"),
            merged(12, "t1"),
        ];
        let r = report(&events, 10, 12);
        assert!(r["landed"][0]["person_requests"].is_null(), "{r}");
        assert!(r["median"].is_null(), "{r}");
        let accepted = [
            ask(10, "dispatch", "accepted", "t1"),
            ask(11, "peek", "rejected", "t1"),
            merged(12, "t1"),
        ];
        let r = report(&accepted, 10, 12);
        assert_eq!(r["landed"][0]["person_requests"]["total"], 2, "{r}");
    }

    #[test]
    fn an_old_request_counts_only_against_the_tasks_it_falls_within() {
        let old = ev(
            1,
            "command_received",
            "person",
            None,
            json!({"command_id": 1}),
        );
        let events = [
            old,
            ask(2, "dispatch", "accepted", "t2"),
            ask(3, "peek", "rejected", "t2"),
            merged(4, "t2"),
        ];
        let r = report(&events, 1, 4);
        assert_eq!(
            r["landed"][0]["person_requests"],
            json!({"total": 2, "by_verb": {"dispatch": 1, "peek": 1}}),
            "the old request is before t2's start: {r}"
        );
        assert!(
            r["unattributed"].is_null(),
            "an old request's task cannot be read: {r}"
        );
        assert!(
            r["unknown"].as_array().unwrap().iter().any(|u| u["count"]
                .as_str()
                .is_some_and(|c| c.contains("naming no task"))),
            "{r}"
        );
    }
}
