//! `makiba metrics` (Issue 273): counts of runs, pull requests, CI and stops over a period, from
//! the events of the read surface. What a stop was answered is in no event: it is read from the
//! stop's pending entry, as it stands now. It writes nothing and needs no `makibad`.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

type Counts = BTreeMap<String, u64>;

fn add(counts: &mut Counts, key: Option<&str>) {
    *counts.entry(key.unwrap_or("-").to_string()).or_default() += 1;
}

fn total(counts: &Counts) -> u64 {
    counts.values().sum()
}

/// The report over `events` (the whole ledger, oldest first) of what was recorded from `from`
/// on and before `to`. A pull request or a stop counts once, at its first record. `answers`
/// gives, for each pending entry of the ids, what it was answered.
pub fn report(
    events: &[Value],
    from: Option<&str>,
    to: Option<&str>,
    answers: impl FnOnce(&[i64]) -> Result<BTreeMap<i64, String>, String>,
) -> Result<Value, String> {
    let (mut dispatched, mut failed_launches, mut watch_failed) = (0u64, 0u64, 0u64);
    let (mut closed, mut ci, mut lines) = (Counts::new(), Counts::new(), Counts::new());
    // The pull requests seen, per kind of record, and those first seen in the period.
    let mut seen: BTreeSet<(&str, String, i64)> = BTreeSet::new();
    let mut pulls: BTreeMap<&str, u64> = BTreeMap::new();
    let mut stops_seen: BTreeSet<i64> = BTreeSet::new();
    let mut stops: Vec<i64> = Vec::new();
    for e in events {
        let (Some(kind), Some(at)) = (e["kind"].as_str(), e["occurred_at"].as_str()) else {
            continue;
        };
        let counted = from.is_none_or(|f| at >= f) && to.is_none_or(|t| at < t);
        let p = &e["payload"];
        match kind {
            "pr_opened" | "pr_merged" | "pr_closed" => {
                let repo = p["repo"].as_str().unwrap_or("-").to_lowercase();
                let pr = p["pr"].as_i64().unwrap_or(0);
                if seen.insert((kind, repo, pr)) && counted {
                    *pulls.entry(kind).or_default() += 1;
                }
            }
            "belt_stopped" => {
                if let Some(id) = p["pending_id"].as_i64()
                    && stops_seen.insert(id)
                    && counted
                {
                    stops.push(id);
                    add(&mut lines, p["line"].as_str());
                }
            }
            _ if !counted => {}
            "delegate_sent" => dispatched += 1,
            "run_closed" => add(&mut closed, p["status"].as_str()),
            "worker_spawn_failed" => failed_launches += 1,
            "ci_completed" => add(&mut ci, p["status"].as_str()),
            "ci_watch_failed" => watch_failed += 1,
            _ => {}
        }
    }
    let found = answers(&stops)?;
    let mut answered = Counts::new();
    for id in &stops {
        add(&mut answered, found.get(id).map(String::as_str));
    }
    let pull = |kind: &str| pulls.get(kind).copied().unwrap_or(0);
    Ok(json!({
        "period": {"from": from, "to": to},
        "runs": {"dispatched": dispatched,
                 "closed": {"total": total(&closed), "by_status": closed}},
        "failed_launches": failed_launches,
        "pull_requests": {"opened": pull("pr_opened"), "landed": pull("pr_merged"),
                          "closed": pull("pr_closed")},
        "ci": {"completed": {"total": total(&ci), "by_status": ci},
               "watch_failed": watch_failed},
        "stops": {"total": stops.len(), "by_line": lines, "answers": answered},
    }))
}

/// `name=n` of each count, in brackets; nothing when there is none.
fn parts(v: &Value) -> String {
    let all: Vec<String> = v
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, n)| format!("{k}={n}"))
        .collect();
    if all.is_empty() {
        String::new()
    } else {
        format!(" ({})", all.join(" "))
    }
}

/// The report as lines of text.
pub fn text(r: &Value) -> String {
    let (runs, prs, ci, stops) = (&r["runs"], &r["pull_requests"], &r["ci"], &r["stops"]);
    format!(
        "metrics, from {} to {}\n\
         runs dispatched: {}\n\
         runs closed: {}{}\n\
         failed launches: {}\n\
         pull requests opened: {}\n\
         pull requests landed: {}\n\
         pull requests closed without a merge: {}\n\
         CI results: {}{}\n\
         CI watches failed: {}\n\
         stops: {}{}\n\
         answers to those stops:{}\n",
        r["period"]["from"].as_str().unwrap_or("the first event"),
        r["period"]["to"].as_str().unwrap_or("now"),
        runs["dispatched"],
        runs["closed"]["total"],
        parts(&runs["closed"]["by_status"]),
        r["failed_launches"],
        prs["opened"],
        prs["landed"],
        prs["closed"],
        ci["completed"]["total"],
        parts(&ci["completed"]["by_status"]),
        ci["watch_failed"],
        stops["total"],
        parts(&stops["by_line"]),
        match parts(&stops["answers"]) {
            p if p.is_empty() => " none".to_string(),
            p => p,
        },
    )
}

/// `makiba metrics`: the report of the period, as one object (`--json`) or text.
pub fn main(from: Option<&str>, to: Option<&str>, as_json: bool) -> ExitCode {
    let path = crate::daemon::state_dir().join("state.db");
    let bound = |name: &str, t: Option<&str>| -> Result<Option<String>, String> {
        t.map(|t| {
            crate::status_local::period_bound(&path, t)?
                .ok_or_else(|| format!("{name} is a date or a date and time, not {t}"))
        })
        .transpose()
    };
    let read = || -> Result<Value, String> {
        let (from, to) = (bound("from", from)?, bound("to", to)?);
        let events = crate::holder_cost::span(&path, 1, i64::MAX)?;
        report(&events, from.as_deref(), to.as_deref(), |ids| {
            crate::status_local::stop_answers(&path, ids)
        })
    };
    match read() {
        Ok(r) => {
            if as_json {
                println!("{r}");
            } else {
                print!("{}", text(&r));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("makiba metrics: {e}");
            ExitCode::FAILURE
        }
    }
}
