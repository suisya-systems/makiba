//! Issue 1774: a question put to the person without a pending entry, caught outside the secretary.
//!
//! A question reaches the person only as a pending entry; one asked in the secretary's prose alone
//! shows on neither the screen nor the phone. This pass reads, once per secretary turn, the final
//! words of that turn from its conversation and records what it found as one
//! `secretary_turn_read` event; the rule `unasked_question` (anomalies.rs) is computed from those
//! events and the secretary's `pending` calls.
//!
//! The turn: each `terminal_turn` of the newest secretary terminal (its `spawn_id`), taken once
//! per `(spawn_id, turn)` (the monitor writes the current turn again after a restart). Its final
//! words are a run of the agent's own text lines, written at or before the recorded end, that the
//! end of those lines or a next prompt closes: the newest such run, and the one the turn's own
//! next prompt closes, for an end recorded late (`final_replies`); the turn runs from the last
//! prompt before them to the last of them, by the conversation's own times, so the next turn's
//! prompt or calls are not counted.
//! The secretary's final words are what its terminal shows the person: workers are written to
//! through `send`. They ask when a question mark, outside code, ends a sentence, or when they
//! offer the person a choice in prose, with no question mark (Issue 2392) (`question`).
//!
//! The cursor is the highest `events.id` this pass has looked at: each pass reads only the turn
//! ends recorded since, whoever wrote them. At start it is the turn of the newest read, or, with
//! none ever, just below the newest secretary turn end: an upgrade reads only that turn.

use super::prwatch::parse_time;
use crate::agents::{Said, TurnLine};
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::spec::AGENT_SECRETARY;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// How much of a question's line is kept.
const QUESTION_CHARS: usize = 200;

/// Reads the main chain of a conversation: the folder it runs in, and its session id.
pub type Reader = Box<dyn Fn(&Path, &str) -> Option<Vec<TurnLine>> + Send>;

pub struct SecretaryTurns {
    folder: PathBuf,
    read: Reader,
    cursor: Option<i64>,
}

/// The final words of a turn, and the times that bound the turn.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// When the prompt that started the turn was written, if it is in the lines read.
    pub prompt_at: Option<String>,
    /// When the last of the final words was written.
    pub final_at: String,
}

impl SecretaryTurns {
    /// For the secretary of the state folder `state`, with the agent module `agent`.
    pub fn new(state: &Path, agent: &str) -> SecretaryTurns {
        let agent = agent.to_string();
        SecretaryTurns::with_reader(
            state.join("secretary"),
            Box::new(move |folder, session| {
                crate::agents::by_name(&agent)?.turn_lines(folder, session)
            }),
        )
    }

    /// For the secretary that runs in `folder`, whose conversations `read` reads.
    pub fn with_reader(folder: PathBuf, read: Reader) -> SecretaryTurns {
        SecretaryTurns {
            folder,
            read,
            cursor: None,
        }
    }

    /// Read each secretary turn ended since the last pass, once.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let c = w.conn();
        let newest: Option<(Option<String>, String)> = c
            .query_row(
                "SELECT spawn_id, created_at FROM agents WHERE agent_id = ?1
                 ORDER BY id DESC LIMIT 1",
                [AGENT_SECRETARY],
                |r| r.try_into(),
            )
            .optional()?;
        let Some((Some(spawn), launched)) = newest else {
            return Ok(());
        };
        let cursor = match self.cursor {
            Some(c) => c,
            None => start_cursor(w)?,
        };
        let rows: Vec<(i64, String, String)> = c
            .prepare(
                "SELECT id, occurred_at, payload_json FROM events
                 WHERE id > ?1 AND kind = 'terminal_turn' ORDER BY id",
            )?
            .query_map([cursor], |r| r.try_into())?
            .collect::<std::result::Result<_, _>>()?;
        self.cursor = Some(cursor);
        for (id, at, payload) in rows {
            let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            if let (true, Some(turn)) = (
                p["role"] == AGENT_SECRETARY && p["spawn_id"] == spawn.as_str(),
                p["turn"].as_i64(),
            ) {
                self.read_turn(w, id, &at, &spawn, turn, &launched)?;
            }
            self.cursor = Some(id);
        }
        Ok(())
    }

    /// Record what turn `turn` of `spawn`, whose end is the event `id` at `at`, asked.
    fn read_turn(
        &self,
        w: &StateWriter,
        id: i64,
        at: &str,
        spawn: &str,
        turn: i64,
        launched: &str,
    ) -> Result<()> {
        let c = w.conn();
        let read: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'secretary_turn_read'
               AND json_extract(payload_json, '$.spawn_id') = ?1
               AND json_extract(payload_json, '$.turn') = ?2)",
            params![spawn, turn],
            |r| r.get(0),
        )?;
        if read {
            return Ok(());
        }
        // The end of the turn before, read or not: its first record, so a record of it written
        // again after a restart, during this turn, does not move it.
        let before: Option<String> = c.query_row(
            "SELECT MIN(occurred_at) FROM events
             WHERE kind = 'terminal_turn' AND json_extract(payload_json, '$.role') = ?3
               AND json_extract(payload_json, '$.spawn_id') = ?1
               AND json_extract(payload_json, '$.turn') =
                   (SELECT MAX(json_extract(payload_json, '$.turn')) FROM events
                    WHERE kind = 'terminal_turn' AND json_extract(payload_json, '$.role') = ?3
                      AND json_extract(payload_json, '$.spawn_id') = ?1
                      AND json_extract(payload_json, '$.turn') < ?2)",
            params![spawn, turn, AGENT_SECRETARY],
            |r| r.get(0),
        )?;
        let started_after = before.unwrap_or_else(|| launched.to_string());
        let through: i64 = c.query_row("SELECT COALESCE(MAX(id), 0) FROM commands", [], |r| {
            r.get(0)
        })?;
        let mut payload = json!({
            "turn_event_id": id, "spawn_id": spawn, "turn": turn,
            "started_at": started_after, "ended_at": at, "question": null,
            "commands_through": through,
        });
        let session = crate::agents::session_id(spawn);
        match (self.read)(&self.folder, &session) {
            None => payload["unreadable"] = json!(true),
            Some(lines) => {
                let until = parse_time(at).unwrap_or(i64::MAX);
                let after = parse_time(&started_after);
                let mut asking = Vec::new();
                for r in final_replies(&lines, after, until) {
                    let start = r.prompt_at.as_deref().and_then(parse_time).or(after);
                    if let (Some(q), Some(start), Some(end)) =
                        (question(&r.text), start, parse_time(&r.final_at))
                    {
                        // Issue 2029: the turn's calls run from the previous turn's end: a
                        // message that reaches the secretary during its turn is a prompt line
                        // too, and the calls before it are still the turn's. Not so when an
                        // earlier turn's words are in that span (its end recorded late).
                        let from = match after {
                            Some(a) if !words_closed_between(&lines, a, end) => a.min(start),
                            _ => start,
                        };
                        let covered = pending_in_turn(w, from, end)?;
                        asking.push((q, start, end, covered));
                    }
                }
                if let Some((q, start, end, covered)) = pick(asking) {
                    payload["started_at"] = json!(db_time(w, start)?);
                    payload["ended_at"] = json!(db_time(w, end)?);
                    payload["question"] = json!(q);
                    payload["pending_in_turn"] = json!(covered);
                }
            }
        }
        write_event(w, "secretary_turn_read", "makibad", None, &payload)?;
        Ok(())
    }
}

/// The cursor at start: the turn end of the newest read, else just below the newest secretary
/// turn end, else the newest event.
fn start_cursor(w: &StateWriter) -> Result<i64> {
    let c = w.conn();
    let read: Option<i64> = c.query_row(
        "SELECT MAX(json_extract(payload_json, '$.turn_event_id')) FROM events
         WHERE kind = 'secretary_turn_read'",
        [],
        |r| r.get(0),
    )?;
    if let Some(id) = read {
        return Ok(id);
    }
    let turn: Option<i64> = c.query_row(
        "SELECT MAX(id) FROM events WHERE kind = 'terminal_turn'
           AND json_extract(payload_json, '$.role') = ?1",
        [AGENT_SECRETARY],
        |r| r.get(0),
    )?;
    if let Some(id) = turn {
        return Ok(id - 1);
    }
    Ok(c.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0))?)
}

/// `ms` (milliseconds since 1970) as the database writes a time.
fn db_time(w: &StateWriter, ms: i64) -> Result<String> {
    Ok(w.conn().query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%S', ?1 / 1000, 'unixepoch') || printf('.%03dZ', ?1 % 1000)",
        [ms],
        |r| r.get(0),
    )?)
}

/// Whether the secretary added or escalated a pending entry, or recorded a step for the person's
/// own shell (Issue 2176), from `start` to `end` (milliseconds):
/// a done `pending` call of its own, received in that span. By the time of its
/// `command_received` event, through the time index; a row whose arguments are not JSON counts as
/// no call.
fn pending_in_turn(w: &StateWriter, start: i64, end: i64) -> Result<bool> {
    let (from, to) = (db_time(w, start)?, db_time(w, end)?);
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events e
           JOIN commands c ON c.id = json_extract(e.payload_json, '$.command_id')
           WHERE +e.kind = 'command_received' AND e.occurred_at >= ?1 AND e.occurred_at <= ?2
             AND c.actor = ?3 AND c.verb = 'pending' AND c.status = 'done'
             AND CASE WHEN json_valid(c.args_json)
                   THEN COALESCE(json_extract(c.args_json, '$.action')
                                 IN ('add', 'escalate', 'shell_step'), 0)
                   ELSE 0 END)
         -- Issue 1789: makibad escalates a permission prompt itself, so the secretary relays it
         -- with no pending call of its own.
         OR EXISTS (SELECT 1 FROM pending p WHERE p.status IN ('open', 'escalated')
                    AND p.created_at <= ?2
                    AND (p.kind = 'prompt' OR p.prompt_text IS NOT NULL))",
        params![from, to, AGENT_SECRETARY],
        |r| r.get(0),
    )?)
}

/// Whether a prompt written after `after` and at or before `end` (milliseconds) follows words
/// written after `after`: an earlier turn's final words, then the next turn's prompt. A message
/// that reaches the agent during a turn follows a tool's line instead.
fn words_closed_between(lines: &[TurnLine], after: i64, end: i64) -> bool {
    let later = |l: &TurnLine| parse_time(&l.at).is_some_and(|t| t > after && t <= end);
    lines.windows(2).any(|w| {
        matches!(w[0].what, Said::Text(_))
            && w[1].what == Said::Prompt
            && later(&w[0])
            && later(&w[1])
    })
}

/// What may be the final words of the turn that ended at `until` (milliseconds), among the lines
/// written at or before it, most likely first; the caller reads each and takes the first that
/// asks, leaning to alarm. A turn's words end where the lines written by then end, or just before
/// a prompt. Two places are read:
/// - the newest run of text so closed: the turn's own final words when its end was recorded in
///   time, and also when a message reached it mid-turn;
/// - the run closed by the first prompt after the turn's own prompt (its first prompt after
///   `after`) that follows no tool's line: the turn's words when its end was recorded late, after
///   the next turn had begun (a restart dates it at the resync), whose own words are then the
///   newest.
///
/// A run written at or before `after` is a turn before and is left out.
pub fn final_replies(lines: &[TurnLine], after: Option<i64>, until: i64) -> Vec<Reply> {
    let upto: Vec<&TurnLine> = lines
        .iter()
        .filter(|l| parse_time(&l.at).is_some_and(|t| t <= until))
        .collect();
    let text_before = |e: usize| e > 0 && matches!(upto[e - 1].what, Said::Text(_));
    let newest = (0..=upto.len())
        .rev()
        .filter(|&e| e == upto.len() || upto[e].what == Said::Prompt)
        .find(|&e| text_before(e));
    let own = after.and_then(|a| {
        let start = upto
            .iter()
            .position(|l| l.what == Said::Prompt && parse_time(&l.at).is_some_and(|t| t > a))?;
        // A prompt after a tool's line reached the turn while it ran: it closes nothing.
        let next = (start + 1..upto.len())
            .find(|&e| upto[e].what == Said::Prompt && upto[e - 1].what != Said::Other)?;
        text_before(next).then_some(next)
    });
    let mut out: Vec<Reply> = Vec::new();
    for closed in [newest, own].into_iter().flatten() {
        if let Some(r) = run_before(&upto, closed, after)
            && !out.contains(&r)
        {
            out.push(r);
        }
    }
    out
}

/// Of the readings that ask (question, start, end, whether a pending call was in their span),
/// most likely first: the first that no pending call covers, else the first. A covered reading
/// (another turn's, read for a late end) never hides an uncovered one (diff review round 3).
pub fn pick<T>(asking: Vec<(String, T, T, bool)>) -> Option<(String, T, T, bool)> {
    let uncovered = asking.iter().position(|a| !a.3);
    let mut asking = asking;
    match uncovered {
        Some(i) => Some(asking.swap_remove(i)),
        None => asking.into_iter().next(),
    }
}

/// The run of text lines written after `after` that ends just before `closed`, with the last
/// prompt before it; `None` when there is none.
fn run_before(upto: &[&TurnLine], closed: usize, after: Option<i64>) -> Option<Reply> {
    // Issue 2038: the run stops at `after`, so it never takes in the words of the turn before,
    // whatever stands between them.
    let own = |l: &TurnLine| {
        matches!(l.what, Said::Text(_))
            && after.is_none_or(|a| parse_time(&l.at).is_some_and(|t| t > a))
    };
    let mut start = closed;
    while start > 0 && own(upto[start - 1]) {
        start -= 1;
    }
    let run = &upto[start..closed];
    let last = run.last()?;
    let text = run
        .iter()
        .filter_map(|l| match &l.what {
            Said::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let prompt_at = upto[..start]
        .iter()
        .rev()
        .find(|l| l.what == Said::Prompt)
        .map(|l| l.at.clone());
    Some(Reply {
        text,
        prompt_at,
        final_at: last.at.clone(),
    })
}

/// The first line of `text` that asks, trimmed and cut to `QUESTION_CHARS`: a line where a
/// question mark (`?` or `？`) is followed by white space, a closing or ending mark, or the end of
/// the line, or a line that offers the person a choice in prose (`offers`, Issue 2392); code
/// (fenced blocks and inline spans) is not read. A question mark followed by anything else (a
/// URL's query) does not ask.
pub fn question(text: &str) -> Option<String> {
    // Each line outside a fenced block, with the words of it outside inline code.
    let mut fenced = false;
    let mut prose: Vec<(&str, String)> = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut in_code = false;
        let words: String = line
            .chars()
            .filter(|ch| {
                if *ch == '`' {
                    in_code = !in_code;
                    return false;
                }
                !in_code
            })
            .collect();
        prose.push((line, words));
    }
    for (n, (line, words)) in prose.iter().enumerate() {
        let next = prose.get(n + 1).map(|(_, w)| w.as_str());
        let chars: Vec<char> = words.chars().collect();
        let asks = chars.iter().enumerate().any(|(i, ch)| {
            matches!(ch, '?' | '？')
                && chars.get(i + 1).is_none_or(|n| {
                    n.is_whitespace()
                        || matches!(
                            n,
                            '?' | '？'
                                | ')'
                                | '）'
                                | '」'
                                | '』'
                                | '"'
                                | '\''
                                | '*'
                                | '_'
                                | '.'
                                | ','
                                | ';'
                                | ':'
                                | '!'
                                | '。'
                                | '、'
                        )
                })
        });
        if asks || offers(words, next) {
            return Some(line.trim().chars().take(QUESTION_CHARS).collect());
        }
    }
    None
}

/// Words that put a choice to the person wherever they stand in a line (Issue 2392).
const CHOICE_WORDS: &[&str] = &[
    "shall i ",
    "shall we ",
    "should i ",
    "should we ",
    "would you like",
    "do you want",
    "if you want",
    "if you'd like",
    "if you prefer",
    "let me know",
    "tell me which",
    "tell me whether",
    "tell me if",
    "your call",
    "up to you",
    "which one",
    "which of ",
    "which do you",
    "which would you",
    "which you prefer",
    "whichever you",
    "\u{3057}\u{307e}\u{3057}\u{3087}\u{3046}\u{304b}", // shimashouka
    "\u{3069}\u{3061}\u{3089}\u{306b}",                 // dochira ni
    "\u{3069}\u{3061}\u{3089}\u{3092}",                 // dochira wo
    "\u{3069}\u{3061}\u{3089}\u{304c}",                 // dochira ga
];

/// Words that offer what the agent may do; with a later " or " on the line, they offer a choice
/// ("I can draft X or put Y on screen"). Alone, they may only report ("I can see #13 merged").
/// "Either" counts only before the agent itself ("either I draft X or ..."): "either CI passes or
/// fails" only reports.
const OFFER_WORDS: &[&str] = &[
    "i can ",
    "i could ",
    "we can ",
    "we could ",
    "either i ",
    "either we ",
];

/// Whether a line, its code already left out, offers the person a choice in prose, with or
/// without a question mark (Issue 2392): one of `CHOICE_WORDS`, or one of `OFFER_WORDS` with
/// " or " after it, on the line or where the line meets the next line of prose (`next`: a
/// choice wrapped just before or just after its "or"). It leans to alarm: a report worded like
/// an offer ("I can see CI passed or failed") flags too, and the secretary clears it with
/// not_pending; a lost choice costs the person a decision. An English phrase counts only as
/// whole words ("your call", not "your callback"); words of a language written without spaces
/// count anywhere. Words a report also uses ("your choice of backend", "Supported options:")
/// are not choice words.
fn offers(words: &str, next: Option<&str>) -> bool {
    let line = words.to_lowercase().replace('\u{2019}', "'");
    let wrapped = next.is_some_and(|n| {
        let n = n.trim_start().to_lowercase();
        let end = line.trim_end();
        n == "or" || n.starts_with("or ") || end == "or" || end.ends_with(" or")
    });
    let at = |w: &str| -> Option<usize> {
        line.match_indices(w)
            .find(|(i, _)| {
                !w.is_ascii()
                    || (line[..*i]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !c.is_alphanumeric())
                        && (!w.ends_with(|c: char| c.is_alphanumeric())
                            || line[*i + w.len()..]
                                .chars()
                                .next()
                                .is_none_or(|c| !c.is_alphanumeric())))
            })
            .map(|(i, _)| i + w.len())
    };
    CHOICE_WORDS.iter().any(|w| at(w).is_some())
        || OFFER_WORDS
            .iter()
            .filter_map(|w| at(w))
            .any(|end| wrapped || line[end..].contains(" or "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(at: &str, what: Said) -> TurnLine {
        TurnLine {
            at: format!("2026-12-09T10:00:{at}.000Z"),
            what,
        }
    }

    /// Diff review round 1 (Issue 2392): a report that says "either ... or", or a word that only
    /// begins like a choice phrase, offers nothing.
    #[test]
    fn a_report_with_either_or_or_a_longer_word_offers_nothing() {
        assert_eq!(question("Either CI passes or fails within the hour."), None);
        assert_eq!(question("Fixed your callback in #12."), None);
        assert_eq!(question("Merged #12, which only adds options."), None);
        // Diff review round 2: words a report uses too, and a choice wrapped before its "or".
        assert_eq!(question("Implemented your choice of backend."), None);
        assert_eq!(question("Supported options: JSON and YAML."), None);
        assert_eq!(
            question("Filed #1.\nI can draft the range,\nor turn the lane on.").as_deref(),
            Some("I can draft the range,")
        );
        assert_eq!(question("I can see #13 merged.\nOrders run."), None);
        // Diff review round 3: a wrap just after "or".
        assert_eq!(
            question("I can draft the range or\nturn the lane on.").as_deref(),
            Some("I can draft the range or")
        );
        for offer in [
            "Either I draft the range or I turn the lane on.",
            "It is your call.",
            "Your call: merge or wait.",
        ] {
            assert_eq!(question(offer).as_deref(), Some(offer), "{offer}");
        }
    }

    /// Issue 2392, the person's choice of leaning to alarm: an offer word with a later "or"
    /// flags whatever word follows it, a report worded like an offer included.
    #[test]
    fn an_offer_word_with_a_later_or_flags_whatever_follows_it() {
        for offer in [
            "I can verify the fix or draft the release notes.",
            "I can now draft the range or turn the lane on.",
            "I can see CI passed or failed in the dashboard.",
        ] {
            assert_eq!(question(offer).as_deref(), Some(offer), "{offer}");
        }
    }

    /// Issue 2392: each Japanese form, with a sentence it flags and a near one it does not.
    #[test]
    fn each_japanese_form_flags_its_sentence_and_not_a_near_one() {
        // "maaji shimashouka." / "maaji shimashita."
        let pairs = [
            (
                "\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3057}\u{3087}\u{3046}\u{304b}\u{3002}",
                "\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}",
            ),
            // "dochira ni shimasuka." / "dochira mo maaji shimashita."
            (
                "\u{3069}\u{3061}\u{3089}\u{306b}\u{3057}\u{307e}\u{3059}\u{304b}\u{3002}",
                "\u{3069}\u{3061}\u{3089}\u{3082}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}",
            ),
            // "dochira wo maaji shimasuka." / "dochiraka wo maaji shimashita."
            (
                "\u{3069}\u{3061}\u{3089}\u{3092}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3059}\u{304b}\u{3002}",
                "\u{3069}\u{3061}\u{3089}\u{304b}\u{3092}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}",
            ),
            // "dochira ga yoi desuka." / "dochiraka ga ochimashita."
            (
                "\u{3069}\u{3061}\u{3089}\u{304c}\u{3088}\u{3044}\u{3067}\u{3059}\u{304b}\u{3002}",
                "\u{3069}\u{3061}\u{3089}\u{304b}\u{304c}\u{843d}\u{3061}\u{307e}\u{3057}\u{305f}\u{3002}",
            ),
        ];
        for (flags, near) in pairs {
            assert_eq!(question(flags).as_deref(), Some(flags), "{flags}");
            assert_eq!(question(near), None, "{near}");
        }
    }

    #[test]
    fn a_question_mark_that_ends_a_sentence_asks() {
        assert_eq!(
            question("Shall I merge #12?").as_deref(),
            Some("Shall I merge #12?")
        );
        assert_eq!(
            question("Done.\n**Merge it?**").as_deref(),
            Some("**Merge it?**")
        );
        // A full-width question mark, after words of another language.
        let asks = "\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3059}\u{304b}\u{ff1f}";
        assert_eq!(question(asks).as_deref(), Some(asks));
        assert_eq!(
            question("Which one? I wait.").as_deref(),
            Some("Which one? I wait.")
        );
        assert_eq!(question("(ok?)").as_deref(), Some("(ok?)"));
    }

    #[test]
    fn code_and_a_urls_query_do_not_ask() {
        assert_eq!(question("Merged #12. See https://x.example/a?b=1"), None);
        assert_eq!(question("Run `a?` now."), None);
        assert_eq!(question("```\nwhy?\n```\nDone."), None);
        assert_eq!(question("Merged."), None);
    }

    #[test]
    fn the_final_words_are_the_trailing_text_before_the_end() {
        let lines = vec![
            line("01", Said::Prompt),
            line("02", Said::Text("Looking.".into())),
            line("03", Said::Other),
            line("04", Said::Text("Shall I merge?".into())),
            line("05", Said::Text("Or wait?".into())),
            line("09", Said::Prompt),
            line("10", Said::Text("Next turn.".into())),
        ];
        let until = parse_time("2026-12-09T10:00:06.000Z").unwrap();
        let r = first(&lines, None, until).unwrap();
        assert_eq!(r.text, "Shall I merge?\nOr wait?");
        assert_eq!(r.prompt_at.as_deref(), Some("2026-12-09T10:00:01.000Z"));
        assert_eq!(r.final_at, "2026-12-09T10:00:05.000Z");
        // Words written before the turn's start are a turn before.
        let after = parse_time("2026-12-09T10:00:05.000Z");
        assert_eq!(final_replies(&lines, after, until), vec![]);
        // A turn that ends on a tool call has no final words.
        let until = parse_time("2026-12-09T10:00:03.000Z").unwrap();
        assert_eq!(final_replies(&lines, None, until), vec![]);
    }

    /// Diff review round 3: turn 2 asks and covers its own question; turn 1's end, recorded late,
    /// reads turn 2's words first. Turn 1's uncovered question is the one kept.
    #[test]
    fn a_covered_reading_does_not_hide_an_uncovered_one() {
        let r = |q: &str, covered| (q.to_string(), 0, 0, covered);
        let picked = pick(vec![r("Turn 2?", true), r("Turn 1?", false)]);
        assert_eq!(picked, Some(r("Turn 1?", false)));
        let picked = pick(vec![r("Turn 2?", true), r("Turn 1?", true)]);
        assert_eq!(picked, Some(r("Turn 2?", true)));
        let picked = pick(vec![r("Turn 2?", false), r("Turn 1?", false)]);
        assert_eq!(picked, Some(r("Turn 2?", false)));
        assert_eq!(pick::<i64>(vec![]), None);
    }

    /// Issue 2157: a notice that reached the turn after a tool's line does not close it: a late
    /// end still reads the words the next turn's prompt closed.
    #[test]
    fn a_late_turn_end_reads_past_a_notice_that_reached_the_turn() {
        let lines = vec![
            line("01", Said::Prompt),
            line("02", Said::Other),
            line("03", Said::Prompt),
            line("04", Said::Text("Shall I merge?".into())),
            line("09", Said::Prompt),
            line("10", Said::Text("Next turn.".into())),
        ];
        let after = parse_time("2026-12-09T10:00:00.500Z");
        let until = parse_time("2026-12-09T10:00:11.000Z").unwrap();
        let replies = final_replies(&lines, after, until);
        let texts: Vec<&str> = replies.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["Next turn.", "Shall I merge?"]);
    }

    fn first(lines: &[TurnLine], after: Option<i64>, until: i64) -> Option<Reply> {
        final_replies(lines, after, until).into_iter().next()
    }

    /// Diff review round 2: the end of turn 1 recorded after turn 2 had begun and written words.
    /// The newest words are turn 2's; turn 1's own, closed by turn 2's prompt, are read too, so
    /// its question is not lost.
    #[test]
    fn a_late_turn_end_after_the_next_turns_words_still_reads_its_own() {
        let lines = vec![
            line("01", Said::Prompt),
            line("05", Said::Text("Shall I merge?".into())),
            line("09", Said::Prompt),
            line("10", Said::Text("Looking.".into())),
        ];
        let after = parse_time("2026-12-09T10:00:00.500Z");
        let until = parse_time("2026-12-09T10:00:11.000Z").unwrap();
        let replies = final_replies(&lines, after, until);
        let texts: Vec<&str> = replies.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["Looking.", "Shall I merge?"]);
        let asking = replies
            .iter()
            .find(|r| question(&r.text).is_some())
            .unwrap();
        assert_eq!(
            asking.prompt_at.as_deref(),
            Some("2026-12-09T10:00:01.000Z")
        );
        assert_eq!(asking.final_at, "2026-12-09T10:00:05.000Z");
    }

    /// The monitor may record a turn's end after the next prompt was written (a restart dates it
    /// at its resync): the completed turn's words are still found, not lost behind that prompt.
    #[test]
    fn a_late_turn_end_still_finds_the_words_the_next_prompt_closed() {
        let lines = vec![
            line("01", Said::Prompt),
            line("04", Said::Text("Shall I merge?".into())),
            line("05", Said::Text("Or wait?".into())),
            line("09", Said::Prompt),
            line("10", Said::Other),
        ];
        let until = parse_time("2026-12-09T10:00:11.000Z").unwrap();
        let r = first(&lines, None, until).unwrap();
        assert_eq!(r.text, "Shall I merge?\nOr wait?");
        assert_eq!(r.prompt_at.as_deref(), Some("2026-12-09T10:00:01.000Z"));
        assert_eq!(r.final_at, "2026-12-09T10:00:05.000Z");
        // A turn that ended on a tool call, then the next prompt: no final words.
        let lines = vec![
            line("01", Said::Prompt),
            line("02", Said::Text("Looking.".into())),
            line("03", Said::Other),
            line("09", Said::Prompt),
        ];
        assert_eq!(final_replies(&lines, None, until), vec![]);
    }
}
