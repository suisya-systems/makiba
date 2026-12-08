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
    // Issue 829: at i64::MIN there is no `from - 1`; every event is after i64::MIN.
    let mut after = from.saturating_sub(1);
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

/// The runs sharing the pull request a request names (its payload's `tasks`), if any.
fn shared_by(e: &Value) -> Vec<&str> {
    e["payload"]["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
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

/// What was counted under one version of the rules.
#[derive(Default)]
struct Version<'a> {
    rules: Option<&'a str>,
    tasks: Vec<&'a str>,
    questions: u64,
    review_rounds: u64,
    fixes: u64,
}

/// The row of `rules`, `task` added to it; made at its first appearance.
fn version<'v, 'a>(
    versions: &'v mut Vec<Version<'a>>,
    rules: Option<&'a str>,
    task: &'a str,
) -> &'v mut Version<'a> {
    let i = match versions.iter().position(|v| v.rules == rules) {
        Some(i) => i,
        None => {
            versions.push(Version {
                rules,
                ..Default::default()
            });
            versions.len() - 1
        }
    };
    let v = &mut versions[i];
    if !v.tasks.contains(&task) {
        v.tasks.push(task);
    }
    v
}

/// Per version of the rules (Issue 1634): the blocked reports, the review rounds and the fixes of
/// the events from `from` on, each under the `rules` of its task's newest `worker_spawned` before
/// it. Earlier events only say which launch was in force and which heads were recorded. A fix is
/// what a range's `budget_fixes` counts, at the head's first record.
fn by_rules(events: &[Value], from: i64) -> Value {
    let head = |e: &'_ Value| e["payload"]["head_oid"].as_str().map(str::to_string);
    let merges: BTreeSet<(&str, String)> = events
        .iter()
        .filter(|e| is_kind(e, "fix_pushed") && e["payload"]["base_merge"] == true)
        .filter_map(|e| Some((task_of(e)?, head(e)?)))
        .collect();
    let mut launched: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    let mut heads: BTreeSet<(&str, String)> = BTreeSet::new();
    let mut versions: Vec<Version> = Vec::new();
    for e in events {
        let Some(task) = task_of(e) else { continue };
        let counted = id(e) >= from;
        let rules = launched.get(task).copied().flatten();
        match e["kind"].as_str() {
            Some("worker_spawned") => {
                let rules = e["payload"]["rules"].as_str();
                launched.insert(task, rules);
                if counted {
                    version(&mut versions, rules, task);
                }
            }
            Some("worker_reported") if counted && e["payload"]["state"] == "blocked" => {
                version(&mut versions, rules, task).questions += 1;
            }
            Some("codex_round_started") if counted => {
                version(&mut versions, rules, task).review_rounds += 1;
            }
            Some("fix_pushed") => {
                let Some(h) = head(e) else { continue };
                let key = (task, h);
                if !merges.contains(&key) && heads.insert(key) && counted {
                    version(&mut versions, rules, task).fixes += 1;
                }
            }
            _ => {}
        }
    }
    versions
        .iter()
        .map(|v| {
            json!({"rules": v.rules, "tasks": v.tasks, "questions": v.questions,
                   "review_rounds": v.review_rounds, "fixes": v.fixes})
        })
        .collect()
}

/// Per line and step of `crate::lines` (Issue 274): the refusals of the Claude Code hooks in the
/// events from `from` on, each under the line it names, so none is counted twice. `count` is null
/// for a line no recorded refusal can name, so that a line held another way is not read as one
/// that never refused; `counted_under` then gives the lines its recording hooks name instead.
fn hook_refusals(events: &[Value], from: i64) -> Value {
    use crate::hooks::lines_named;
    use crate::lines::Holder;
    let mut by: BTreeMap<&str, BTreeMap<&str, u64>> = BTreeMap::new();
    for e in events {
        let p = &e["payload"];
        if id(e) >= from
            && is_kind(e, "hook_refused")
            && let (Some(line), Some(hook)) = (p["line"].as_str(), p["hook"].as_str())
        {
            *by.entry(line).or_default().entry(hook).or_default() += 1;
        }
    }
    let named = lines_named(None);
    crate::lines::ENTRIES
        .iter()
        .map(|entry| {
            let line = entry.id.to_string();
            let hooks = by.get(line.as_str());
            let count = (named.contains(&entry.id) || hooks.is_some())
                .then(|| hooks.map_or(0, |h| h.values().sum::<u64>()));
            let mut row =
                json!({"line": line, "count": count, "by_hook": hooks.cloned().unwrap_or_default()});
            let under: BTreeSet<String> = entry
                .holders
                .iter()
                .filter_map(|h| match h {
                    Holder::Hook(name) => Some(lines_named(Some(name))),
                    _ => None,
                })
                .flatten()
                .map(|id| id.to_string())
                .collect();
            if count.is_none() && !under.is_empty() {
                row["counted_under"] = json!(under);
            }
            row
        })
        .collect()
}

/// The report over `events` (the events of the span `from..=to`, oldest first, after any earlier
/// ones read for it).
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
    // Issue 828: runs that share a pull request each get a `pr_merged`; the pull request landed
    // once, at the first of them.
    let key = |e: &Value| {
        (
            e["payload"]["repo"].as_str().map(str::to_lowercase),
            e["payload"]["pr"].clone(),
        )
    };
    let mut landings: Vec<Vec<&Value>> = Vec::new();
    for m in &merges {
        match landings.iter_mut().find(|g| key(g[0]) == key(m)) {
            Some(g) => g.push(m),
            None => landings.push(vec![m]),
        }
    }
    let mut landed = Vec::new();
    let mut counts: Vec<Option<BTreeMap<String, u64>>> = Vec::new();
    let mut approved = Vec::new();
    for group in &landings {
        let m = group[0];
        let p = &m["payload"];
        let mut tasks: Vec<&str> = Vec::new();
        for t in group.iter().filter_map(|e| task_of(e)) {
            if !tasks.contains(&t) {
                tasks.push(t);
            }
        }
        let what = format!(
            "person-key requests of {}#{} (event {})",
            p["repo"].as_str().unwrap_or("-"),
            p["pr"],
            id(m)
        );
        let untasked: Vec<&Value> = group
            .iter()
            .copied()
            .filter(|e| task_of(e).is_none())
            .collect();
        let count = if !untasked.is_empty() {
            for e in &untasked {
                note(what.clone(), format!("pr_merged.task_id (event {})", id(e)));
            }
            None
        } else {
            // The landing's start: the earliest start of its tasks; each must start in the span.
            let mut start: Option<i64> = None;
            let mut all_started = true;
            for t in &tasks {
                match starts.get(t).copied().filter(|s| *s < id(m)) {
                    Some(s) => start = Some(start.map_or(s, |x| x.min(s))),
                    None => {
                        all_started = false;
                        note(
                            what.clone(),
                            format!(
                                "the start of {t} in the span (its dispatch command_received or belt_dispatched; requests before event {from} are not read)"
                            ),
                        );
                    }
                }
            }
            let start = start.filter(|_| all_started);
            // The requests between the landing's start and the landing.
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
            // A request on a pull request several runs share is this landing's when every run
            // sharing it is among the landing's tasks; when only some are, its task is not known.
            let mut foreign = false;
            for e in requests.iter().copied().filter(between) {
                let by = shared_by(e);
                if by.iter().any(|x| tasks.contains(x)) && !by.iter().all(|x| tasks.contains(x)) {
                    foreign = true;
                    note(
                        what.clone(),
                        format!(
                            "command_received.task_id (event {} names a pull request shared by {})",
                            id(e),
                            by.join(", ")
                        ),
                    );
                }
            }
            match start {
                Some(_) if legacy.is_empty() && !foreign => {
                    let mut by: BTreeMap<String, u64> = BTreeMap::new();
                    for e in requests.iter().copied().filter(between) {
                        let q = &e["payload"];
                        let shared = shared_by(e);
                        let mine = q["task_id"].as_str().is_some_and(|t| tasks.contains(&t))
                            || (!shared.is_empty() && shared.iter().all(|x| tasks.contains(x)));
                        if mine {
                            let verb = q["verb"].as_str().unwrap_or("-");
                            *by.entry(verb.to_string()).or_default() += 1;
                        }
                    }
                    Some(by)
                }
                _ => None,
            }
        };
        let task = tasks.first().copied();
        let person_requests = count.as_ref().map_or(
            Value::Null,
            |by| json!({"total": by.values().sum::<u64>(), "by_verb": by}),
        );
        landed.push(json!({"event_id": id(m), "repo": p["repo"], "pr": p["pr"],
                           "task_id": task, "tasks": tasks, "person_requests": person_requests}));
        counts.push(count);
        match group.iter().find_map(|e| e["payload"]["head_oid"].as_str()) {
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
                                         "head": head, "task_id": task, "tasks": tasks,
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
        "by_rules": by_rules(events, from),
        "hook_refusals": hook_refusals(events, from),
        "unknown": unknown,
    })
}

/// The tasks of a landing, joined by ","; `-` when none.
fn tasks_text(l: &Value) -> String {
    let ts: Vec<&str> = l["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if ts.is_empty() {
        "-".into()
    } else {
        ts.join(",")
    }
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
            tasks_text(l),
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
            tasks_text(a),
            a["approval_event"]
        );
    }
    out += "by rules version:\n";
    for v in r["by_rules"].as_array().into_iter().flatten() {
        let rules = v["rules"].as_str();
        out += &format!(
            "  {} ({} tasks): blocked reports {}, review rounds {}, fixes {}\n",
            rules.map_or("not recorded", |h| h.get(..12).unwrap_or(h)),
            v["tasks"].as_array().map_or(0, Vec::len),
            v["questions"],
            v["review_rounds"],
            v["fixes"]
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
    match span(&path, from, to).and_then(|events| {
        // Issue 828: an approval recorded before the span may be of a landing in it. Issue 1634:
        // a launch before it may be the one in force, and a head recorded before it is no new fix.
        if from <= 1 {
            return Ok(events);
        }
        let mut all: Vec<Value> = span(&path, 1, from - 1)?
            .into_iter()
            .filter(|e| {
                ["acceptance_approved", "worker_spawned", "fix_pushed"]
                    .iter()
                    .any(|k| is_kind(e, k))
            })
            .collect();
        all.extend(events);
        Ok(all)
    }) {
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
