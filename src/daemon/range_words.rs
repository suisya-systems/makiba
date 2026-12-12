//! Issue 1970: what a range will change, said when it is proposed (`ranges[].statement`), and what
//! it changed, said when it stops (`ranges[].report`, the event `range_reported`).
//!
//! No model is called: both are composed from the words makibad already keeps for an Issue (the
//! summary of its newest `issue_words_set`, for the title it was written for, in the conversation
//! language), else the Issue's title as read. Every text is one line.

use super::language;
use super::owner_repo_from_url;
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};

const EN: &str = include_str!("../../roles/locale/report/en.tsv");
const JA: &str = include_str!("../../roles/locale/report/ja.tsv");

/// The sentence of `key` in `lang` (`ja`, else English).
fn word(lang: &str, key: &str) -> String {
    let find = |t: &'static str| {
        t.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
            l.split_once('\t')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v)
        })
    };
    let chosen = if lang == "ja" { find(JA) } else { None };
    chosen.or_else(|| find(EN)).unwrap_or(key).to_string()
}

/// One line: whitespace runs, newlines included, are one space; trimmed.
fn one_line(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn language_of(c: &Connection) -> rusqlite::Result<String> {
    Ok(language::conversation_language(c)?.unwrap_or_else(|| "en".to_string()))
}

/// The repository (`OWNER/NAME`) of range `id`'s project.
fn repo_of(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    let origin: Option<String> = c.query_row(
        "SELECT p.origin_url FROM ranges g JOIN projects p ON p.id = g.project_id WHERE g.id = ?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(origin.as_deref().and_then(owner_repo_from_url))
}

/// The text of one Issue and where it came from: (text, "words" | "title").
fn text_of(
    words: &[Value],
    lang: &str,
    repo: Option<&str>,
    issue: i64,
    title: &str,
) -> (String, &'static str) {
    let summary = repo
        .and_then(|r| language::issue_words(words, lang, r, issue, title))
        .and_then(|w| w["summary"].as_str())
        .map(one_line)
        .filter(|s| !s.is_empty());
    match summary {
        Some(s) => (s, "words"),
        // A candidate an unreadable read left with no title: the Issue's number, never a blank.
        None => match one_line(title) {
            t if t.is_empty() => (format!("#{issue}"), "title"),
            t => (t, "title"),
        },
    }
}

/// `statement` of range `id` of status `status`: null unless it is proposed and has an admitted
/// candidate.
pub fn statement(
    c: &Connection,
    id: i64,
    status: &str,
    words: &[Value],
) -> rusqlite::Result<Value> {
    if status != "proposed" {
        return Ok(Value::Null);
    }
    let lang = language_of(c)?;
    let repo = repo_of(c, id)?;
    let mut q = c.prepare(
        "SELECT issue, title FROM range_candidates WHERE range_id = ?1 AND admitted = 1
         ORDER BY position",
    )?;
    let rows: Vec<(i64, String)> = q
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if rows.is_empty() {
        return Ok(Value::Null);
    }
    let lines: Vec<Value> = rows
        .iter()
        .map(|(issue, title)| {
            let (text, from) = text_of(words, &lang, repo.as_deref(), *issue, title);
            json!({"issue": issue, "text": text, "from": from})
        })
        .collect();
    Ok(json!({"language": lang, "lines": lines}))
}

/// `report` of range `id` of status `status`: the newest `range_reported` event of the range, when
/// its trigger is the status; else null.
pub fn report(c: &Connection, id: i64, status: &str) -> rusqlite::Result<Value> {
    if status != "paused" && status != "ended" {
        return Ok(Value::Null);
    }
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT occurred_at, payload_json FROM events WHERE kind = 'range_reported'
               AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let Some((at, payload)) = row else {
        return Ok(Value::Null);
    };
    let mut p: Value = serde_json::from_str(&payload).unwrap_or_default();
    if p["trigger"] != json!(status) {
        return Ok(Value::Null);
    }
    if let Some(o) = p.as_object_mut() {
        o.remove("range_id");
        o.insert("at".into(), json!(at));
    }
    Ok(p)
}

/// Make the report of range `id` that is now `trigger` (`paused` or `ended`) for `reason`, store
/// it as `range_reported`, and return its plain lines for the notice the caller already sends.
/// None for a range never approved and for a range with nothing to report.
pub fn write_report(
    w: &StateWriter,
    id: i64,
    trigger: &str,
    reason: Option<&str>,
) -> Result<Option<String>> {
    let c = w.conn();
    let approved: bool = c.query_row(
        "SELECT approved_at IS NOT NULL FROM ranges WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if !approved {
        return Ok(None);
    }
    let range = super::belt::one_range(c, id)?;
    let lang = language_of(c)?;
    let repo = repo_of(c, id)?;
    let words = language::all_issue_words(c)?;
    let mut candidates = std::collections::HashMap::new();
    let mut q =
        c.prepare("SELECT issue, title, admitted FROM range_candidates WHERE range_id = ?1")?;
    for row in q.query_map([id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? == 1,
        ))
    })? {
        let (issue, title, admitted) = row?;
        candidates.insert(issue, (title, admitted));
    }
    let (mut landed, mut unlanded, mut waiting) = (vec![], vec![], vec![]);
    for it in range["items"].as_array().into_iter().flatten() {
        let issue = it["issue"].as_i64().unwrap_or_default();
        let own = it["title"].as_str().unwrap_or_default().to_string();
        // The candidate's title; where a refresh left none (or dropped the candidate), the run's.
        let (title, admitted) = match candidates.get(&issue) {
            Some((t, a)) if !t.trim().is_empty() => (t.clone(), *a),
            Some((_, a)) => (own, *a),
            None => (own, true),
        };
        let (text, _) = text_of(&words, &lang, repo.as_deref(), issue, &title);
        match it["place"].as_str().unwrap_or_default() {
            "landed" => landed.push(json!({"issue": issue, "pr": it["pr"], "text": text})),
            "waiting_person" => waiting
                .push(json!({"issue": issue, "text": text, "ask": word(&lang, "ask.answer")})),
            place => {
                let key = match place {
                    "closed" => "why.closed",
                    "skipped" => "why.skipped",
                    "in_work" | "review" => "why.running",
                    _ if !admitted => "why.left_out",
                    _ => "why.not_started",
                };
                unlanded.push(json!({"issue": issue, "text": text, "why": word(&lang, key)}));
            }
        }
    }
    if landed.is_empty() && unlanded.is_empty() && waiting.is_empty() {
        return Ok(None);
    }
    let lines = lines_of(&lang, id, &landed, &unlanded, &waiting);
    w.append_event(&NewEvent {
        kind: "range_reported",
        actor: Some("makibad"),
        payload: Some(
            &json!({"range_id": id, "trigger": trigger, "reason": reason,
            "language": lang, "landed": landed, "unlanded": unlanded, "waiting": waiting}),
        ),
        ..Default::default()
    })?;
    Ok(Some(lines))
}

/// The report as a few plain lines for a notice or a question.
fn lines_of(
    lang: &str,
    id: i64,
    landed: &[Value],
    unlanded: &[Value],
    waiting: &[Value],
) -> String {
    let part = |key: &str, items: &[Value], extra: &str| -> Option<String> {
        (!items.is_empty()).then(|| {
            let each: Vec<String> = items
                .iter()
                .map(|i| {
                    let more = i[extra]
                        .as_str()
                        .map(|e| format!(" ({e})"))
                        .unwrap_or_default();
                    format!("{}{more}", i["text"].as_str().unwrap_or_default())
                })
                .collect();
            format!("{}: {}", word(lang, key), each.join("; "))
        })
    };
    let parts: Vec<String> = [
        part("line.landed", landed, ""),
        part("line.unlanded", unlanded, "why"),
        part("line.waiting", waiting, "ask"),
    ]
    .into_iter()
    .flatten()
    .collect();
    format!("{} {id}: {}.", word(lang, "line.report"), parts.join(" / "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::belt::tests::{active_range, org, run_of};

    #[test]
    fn a_blank_title_is_the_issue_number_and_text_is_one_line() {
        assert_eq!(text_of(&[], "en", None, 7, " \n ").0, "#7");
        assert_eq!(text_of(&[], "en", None, 7, "a\n b").0, "a b");
    }

    /// A refresh left a candidate with no title, and dropped another: the report still has text.
    #[test]
    fn a_report_after_a_candidate_refresh_has_no_blank_text() {
        let (_dir, w) = org();
        let id = active_range(&w, None);
        run_of(&w, id, "t1");
        w.conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = 't1'",
                [],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "belt_dispatched",
            actor: Some("makibad"),
            payload: Some(&json!({"range_id": id, "issue": 1, "task_id": "t1"})),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "belt_skipped",
            actor: Some("secretary"),
            payload: Some(&json!({"range_id": id, "issue": 8, "reason": "r"})),
            ..Default::default()
        })
        .unwrap();
        let read = w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": id, "complete": true})),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted) VALUES (?1, ?2, 0, 1, '', 'b', 1)",
                rusqlite::params![id, read],
            )
            .unwrap();
        write_report(&w, id, "ended", Some("person"))
            .unwrap()
            .unwrap();
        let r = report_of_last(w.conn(), id);
        for list in ["landed", "unlanded"] {
            for i in r[list].as_array().unwrap() {
                assert!(!i["text"].as_str().unwrap().trim().is_empty(), "{r}");
            }
        }
        // Issue 1's candidate has no title: the run's; Issue 8 has no candidate and no title.
        assert_eq!(r["unlanded"][0]["text"], json!("T"), "{r}");
        assert_eq!(r["unlanded"][1]["text"], json!("#8"), "{r}");
    }

    fn report_of_last(c: &Connection, id: i64) -> Value {
        let p: String = c
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'range_reported'
                   AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&p).unwrap()
    }
}
