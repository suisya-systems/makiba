//! The secretary: launched at `makiba up` (Issue 43, M6-2), renewed and relaunched (Issue 46,
//! M6-5, carried from paddock's `org-start.sh` and `secretary-handover`).
//!
//! The start decision. `makiba up` starts `makibad` with `MAKIBA_SECRETARY=1`, or, when `makibad`
//! already runs, writes a `commands` row (actor `person`, verb `up`, `accepted`) that this pass
//! takes up; either way `makibad` decides whether to launch one: the base is the truth for
//! "already runs". A live terminal of this organization named `secretary`, whose launch is not
//! `failed`, means none is launched; a launch of the secretary still under way is waited for. A
//! finished one, or one whose launch was failed, has its keys revoked and is ended. Then one
//! launch without a run is added (`launch::add_launch`, Issue 166) in `<state>/secretary/`.
//!
//! A renewal is a `renew` row of `commands` that is `accepted`: the secretary's own request (its
//! handover in `args_json`), or `makibad`'s after the secretary was gone (actor `makibad`). Its
//! progress is in the row's `result_json` (`old`, then `new`), so every step is read back from
//! state and a restart of `makibad` goes on where it stopped (spec section 5.3).

use crate::agents::PersonInput;
use crate::base::{Base, State, Terminal};
use crate::db::Result;
use crate::db::writer::{NewEvent, StateWriter, write_event};
use crate::spec::{self, TAG_ORG, TAG_SPAWN};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Set to `1` by `makiba up` on the `makibad` it starts, unless `--no-secretary`.
pub const SECRETARY_ENV: &str = "MAKIBA_SECRETARY";

/// The largest handover `renew` takes, and the largest brief a renewal launches with: it goes
/// into the launch arguments (paddock's limit).
pub const HANDOVER_MAX: usize = 32 * 1024;

/// How long a renewal waits for the secretary to be `idle` or `done` (a first proposal).
const IDLE_WAIT_S: f64 = 600.0;
/// The relaunch window after `secretary_gone`, and how many relaunches it holds (first proposals).
const RELAUNCH_WINDOW_S: f64 = 600.0;
const RELAUNCHES: i64 = 2;
/// How long before the renewal a message delivered to the secretary is still named in the new
/// secretary's records part (Issue 202, a first proposal).
const DELIVERED_WINDOW_S: f64 = 600.0;
/// At or above this many tokens of context the secretary is asked to renew itself (Issue 275; Issue
/// 818: the owner runs the secretary's model with a 1M-token window, and this is the owner's first
/// trial value).
const CONTEXT_LIMIT: u64 = 300_000;
/// Issue 2393: while the secretary marks a multi-step task as under way, makibad does not ask it
/// to renew below this many tokens, even when it is idle; from it on the ask goes ahead and names
/// the task. A first guess above `CONTEXT_LIMIT`, for the 1M-token window of Issue 818: makibad
/// does not know the secretary's window, and a smaller one starts its own compaction first.
const HARD_CONTEXT_LIMIT: u64 = 500_000;
/// The longest label of a mark, in bytes.
pub const MARK_LABEL_MAX: usize = 120;
/// How often the secretary's context is read, so its transcript is not read on every tick.
const CONTEXT_EVERY: Duration = Duration::from_secs(5);

const BRIEF: &str = "You are the secretary of this makiba organization: the one agent the person talks to. Your rules are appended to your system prompt. Wait for the person's first request.";

const RESUME: &str = "You are the secretary of this makiba organization, launched to take over from the secretary before you. Your rules are appended to your system prompt. First call the inbox tool: messages that waited for the secretary are there. Workers keep running; do not dispatch their tasks again. Then resume from what follows and tell the person you are back.";

const CUT: &str =
    "\n[cut: call the pending tool with action list, and the status tool, for the rest]";

/// The head of the records part (Issue 202): it tells the records from the handover.
const RECORDS: &str =
    "--- Read from the records (state.db) at this launch, not from the handover ---";

const RECORDS_CUT: &str = "\n[cut: call the pending tool with action list, the inbox tool, and the show tool with a message id, for the rest]";

pub struct Secretary {
    org: String,
    folder: PathBuf,
    agent: String,
    /// `makiba up` asked for the secretary at this start.
    start: bool,
    decided: bool,
    /// When the secretary's context was last read.
    context_read: Option<Instant>,
    /// What the secretary's conversation last showed of the person's typing, and when it was read
    /// (Issue 1978): read at most once per `CONTEXT_EVERY`.
    person_read: Option<(Instant, PersonInput)>,
}

/// The renewal under way: its row, who asked, and its progress.
struct Renewal {
    id: i64,
    actor: String,
    /// None for a relaunch of `makibad` that found no handover left.
    handover: Option<String>,
    old: Option<String>,
    /// `old` was recorded (it may be null: no secretary ran): the ending has begun.
    ending: bool,
    /// When the person's current idle stretch began (Issue 1978), before the ending.
    person_idle_at: Option<String>,
    /// The first terminal's end was begun: the renewal goes on to its launch whatever the person
    /// does.
    ended: bool,
    new: Option<String>,
    /// A revocation of a read path hurried it (Issue 2064): it waits for nobody to be idle.
    now: bool,
    /// makibad's renewal for a revoked read path (Issue 2064).
    revocation: bool,
}

impl Secretary {
    /// For the organization of `state`, with the agent module `dispatch` uses; `start` is whether
    /// `makiba up` asked for the secretary at this start (`MAKIBA_SECRETARY=1`).
    pub fn from_env(state: &Path) -> Secretary {
        let org = std::fs::canonicalize(state).unwrap_or_else(|_| state.to_path_buf());
        let agent = std::env::var(super::door::LAUNCH_AGENT_ENV)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "claude_code".into());
        Secretary {
            org: org.to_string_lossy().into_owned(),
            folder: state.join("secretary"),
            agent,
            start: std::env::var(SECRETARY_ENV).as_deref() == Ok("1"),
            decided: false,
            context_read: None,
            person_read: None,
        }
    }

    /// A renewal under way first; then the start decision when `makiba up` asked; then the
    /// relaunch of a secretary that is gone, and the ask to renew a secretary whose context is
    /// large.
    pub fn pass(&mut self, w: &StateWriter, base: &dyn Base) -> Result<()> {
        if let Some(r) = renewal(w)? {
            return self.renew(w, base, r);
        }
        let up: Option<i64> = w
            .conn()
            .query_row(
                "SELECT id FROM commands WHERE verb = 'up' AND status = 'accepted'
                 ORDER BY id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if (self.start && !self.decided) || up.is_some() {
            if self.decide(w, base)? {
                self.decided = true;
                if let Some(id) = up {
                    finish(w, id, Ok(json!({"secretary": "decided"})), None)?;
                }
            }
            return Ok(());
        }
        self.relaunch(w)?;
        self.ask_to_renew(w, base)
    }

    /// Issue 275: the secretary of the newest launch, verified and running, whose context is at
    /// or above `CONTEXT_LIMIT`, is asked once to write a handover and call `renew`, by a notice
    /// sent while every secretary terminal is idle or done. The renewal it asks for waits for
    /// idle again before anything is ended (spec section 5.3).
    fn ask_to_renew(&mut self, w: &StateWriter, base: &dyn Base) -> Result<()> {
        if self
            .context_read
            .is_some_and(|t| t.elapsed() < CONTEXT_EVERY)
            || in_flight(w)?
        {
            return Ok(());
        }
        let newest: Option<(String, String)> = w
            .conn()
            .query_row(
                "SELECT spawn_id, stage FROM run_launch WHERE role = 'secretary'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.try_into(),
            )
            .optional()?;
        let Some((spawn, stage)) = newest else {
            return Ok(());
        };
        let asked: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'message_sent'
                              AND json_extract(payload_json, '$.renew_ask.spawn') = ?1)",
            [&spawn],
            |r| r.get(0),
        )?;
        if stage != "verified" || asked {
            return Ok(());
        }
        let Ok(terminals) = base.list() else {
            return Ok(());
        };
        let ours: Vec<&Terminal> = terminals
            .iter()
            .filter(|t| self.is_ours(t) && t.alive)
            .collect();
        if !ours.iter().any(|t| t.tags.get(TAG_SPAWN) == Some(&spawn)) {
            return Ok(());
        }
        self.context_read = Some(Instant::now());
        let Some(agent) = crate::agents::by_name(&self.agent) else {
            return Ok(());
        };
        let session = crate::agents::session_id(&spawn);
        let Some(tokens) = agent.context_tokens(&self.folder, &session) else {
            return Ok(());
        };
        if tokens < CONTEXT_LIMIT {
            return Ok(());
        }
        // Issue 2393: a task the secretary marked is waited for, up to the hard limit.
        let mark = standing_mark(w.conn())?.map(|(label, _)| label);
        if mark.is_some() && tokens < HARD_CONTEXT_LIMIT {
            return Ok(());
        }
        for t in &ours {
            let state = base.get(&t.id).ok().and_then(|t| t.status).map(|s| s.state);
            if !matches!(state, Some(State::Idle | State::Done)) {
                return Ok(());
            }
        }
        let mut body = format!(
            "Your context is large ({tokens} tokens, limit {CONTEXT_LIMIT}). Write a handover of the work in progress and of what the person is waiting for, and call renew with it now; makibad replaces you once you are idle."
        );
        if let Some(label) = &mark {
            body.push_str(&format!(
                " You marked a task as under way: \"{label}\". It was waited for until the hard limit of {HARD_CONTEXT_LIMIT} tokens; the handover must name that task and say how far it got (what is done, with the ids of what you made, and what is left)."
            ));
        }
        w.transaction(|w| {
            // The notice (spec section 5.4): the event, the message, the pending delivery.
            let event = w.append_event(&NewEvent {
                kind: "message_sent",
                actor: Some("makibad"),
                ..Default::default()
            })?;
            w.conn().execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, body)
                 VALUES (?1, 'makibad', ?2, 'notice', ?3)",
                params![event, spec::AGENT_SECRETARY, body],
            )?;
            let message = w.conn().last_insert_rowid();
            let mut payload = json!({
                "message_id": message,
                "renew_ask": {"spawn": spawn, "tokens": tokens, "limit": CONTEXT_LIMIT},
            });
            if let Some(label) = &mark {
                payload["renew_ask"]["mark"] = label.as_str().into();
            }
            w.conn().execute(
                "UPDATE events SET payload_json = ?1 WHERE id = ?2",
                params![payload.to_string(), event],
            )?;
            w.conn().execute(
                "INSERT INTO event_deliveries (source_event_id, recipient) VALUES (?1, ?2)",
                params![event, spec::AGENT_SECRETARY],
            )?;
            Ok(())
        })
    }

    /// The start decision of Issue 43. True once it is made (one runs, or a launch was added).
    fn decide(&self, w: &StateWriter, base: &dyn Base) -> Result<bool> {
        if in_flight(w)? {
            return Ok(false);
        }
        let Ok(terminals) = base.list() else {
            return Ok(false);
        };
        for t in terminals.iter().filter(|t| self.is_ours(t)) {
            let spawn = t.tags.get(TAG_SPAWN).cloned().unwrap_or_default();
            let failed = w
                .conn()
                .query_row(
                    "SELECT stage = 'failed' FROM run_launch WHERE spawn_id = ?1",
                    [&spawn],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            if t.alive && !failed {
                return Ok(true);
            }
            // Keys first: a failed end is tried again by the next pass.
            revoke_all(w)?;
            if let Err(e) = base.end(&t.id) {
                eprintln!(
                    "makibad: cannot end the old secretary terminal {}: {e}",
                    t.id.0
                );
                return Ok(false);
            }
        }
        // No secretary runs: every secretary key left, its terminal gone or not, dies before a new
        // one is issued. A secretary that ran before resumes from what it left.
        revoke_all(w)?;
        // The records are read in the transaction that adds the launch: one snapshot.
        w.transaction(|w| {
            let before: bool = w.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM run_launch WHERE role = 'secretary')",
                [],
                |r| r.get(0),
            )?;
            // A stored handover no verified launch carried yet is given (Issue 502), also to the
            // first secretary: the person may store one after `makiba up --no-secretary`.
            let given = unused_handover(w)?;
            drop_asks(w)?;
            let brief = match (&given, before) {
                (Some((_, text)), _) => launch_brief(w, Some(text), None)?,
                (None, true) => launch_brief(w, None, None)?,
                (None, false) => match super::duties::text(w.conn())? {
                    Some(duties) => format!("{BRIEF}\n\n{duties}"),
                    None => BRIEF.to_string(),
                },
            };
            let spawn = match super::launch::add_launch(
                w,
                spec::Role::Secretary,
                &self.folder,
                &brief,
                None,
                &self.agent,
            ) {
                Ok(spawn) => spawn,
                Err(e) => {
                    eprintln!("makibad: cannot add the secretary launch: {e}");
                    return Ok(false);
                }
            };
            // The launch that carries it, in the transaction that adds that launch.
            if let Some((id, _)) = given {
                w.conn().execute(
                    "UPDATE commands SET result_json = json_set(result_json, '$.result.launch', ?1)
                     WHERE id = ?2",
                    params![spawn, id],
                )?;
            }
            Ok(true)
        })
    }

    /// One step of the renewal `r` (spec section 5.3).
    fn renew(&mut self, w: &StateWriter, base: &dyn Base, r: Renewal) -> Result<()> {
        if let Some(new) = &r.new {
            let stage: Option<(String, Option<String>)> = w
                .conn()
                .query_row(
                    "SELECT stage, failed_reason FROM run_launch WHERE spawn_id = ?1",
                    [new],
                    |r| r.try_into(),
                )
                .optional()?;
            match stage {
                Some((s, _)) if s == "verified" => w.transaction(|w| {
                    let payload = json!({"old": r.old, "new": new});
                    write_event(w, "secretary_renewed", "makibad", None, &payload)?;
                    give_open_questions_again(w)?;
                    finish(w, r.id, Ok(json!({"old": r.old, "new": new})), None)
                }),
                Some((s, reason)) if s == "failed" => {
                    let why = format!(
                        "the new secretary was not verified: {}",
                        reason.unwrap_or_default()
                    );
                    eprintln!("makibad: renewal of the secretary failed: {why}");
                    // The launch stays named, so its handover is still the last one stored.
                    let launch = json!({"old": r.old, "new": new});
                    finish(w, r.id, Err(why), Some(launch))
                }
                Some(_) => Ok(()),
                None => finish(
                    w,
                    r.id,
                    Err("the new secretary's launch is gone".into()),
                    None,
                ),
            }?;
            return Ok(());
        }
        let Ok(terminals) = base.list() else {
            return Ok(());
        };
        let ours: Vec<&Terminal> = terminals.iter().filter(|t| self.is_ours(t)).collect();
        if !r.ending {
            // Issue 2064: a renewal for a revoked read path replaces a secretary that runs, once
            // a launch under way is settled; with none running there is nothing to replace, and
            // the next launch reads the new paths. Only here, before `old` is recorded: from then
            // on it goes on to its launch, across restarts.
            if r.revocation {
                if in_flight(w)? {
                    return Ok(());
                }
                if !ours.iter().any(|t| t.alive) {
                    return finish(w, r.id, Ok(json!({"secretary": "none running"})), None);
                }
            }
            // The secretary's own request waits for it to be idle or done; makibad's relaunch,
            // and a renewal a revocation hurried (`now`), have nothing to wait for.
            if r.actor != "makibad" && !r.now {
                // The person first (Issue 1978): while they type, nothing else counts.
                if self.person_active(w)? {
                    if r.person_idle_at.is_some() {
                        progress(w, r.id, &json!({}))?;
                    }
                    return Ok(());
                }
                let Some(idle_at) = &r.person_idle_at else {
                    return progress(w, r.id, &json!({"person_idle_at": now_iso(w)?}));
                };
                if idle_age_s(w, idle_at)? > IDLE_WAIT_S {
                    let why =
                        "the secretary was not idle or done within 10 minutes; nothing was ended";
                    eprintln!("makibad: renewal of the secretary failed: {why}");
                    return finish(w, r.id, Err(why.into()), None);
                }
                for t in ours.iter().filter(|t| t.alive) {
                    let state = base.get(&t.id).ok().and_then(|t| t.status).map(|s| s.state);
                    if !matches!(state, Some(State::Idle | State::Done)) {
                        return Ok(());
                    }
                }
            }
            let old = ours
                .iter()
                .find(|t| t.alive)
                .or(ours.first())
                .and_then(|t| t.tags.get(TAG_SPAWN).cloned());
            let old = match old {
                Some(o) => Some(o),
                None => w
                    .conn()
                    .query_row(
                        "SELECT spawn_id FROM run_launch WHERE role = 'secretary'
                         ORDER BY id DESC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?,
            };
            // Recorded before anything is ended: from here the renewal goes on across restarts.
            return progress(w, r.id, &json!({"old": old}));
        }
        // Before the first terminal is ended the person is looked at again: they may have typed
        // since `old` was recorded. From the first end on the renewal only goes on.
        if r.actor != "makibad" && !r.ended {
            self.person_read = None;
            if !r.now && self.person_active(w)? {
                // Back before the ending: once they are idle again the secretary's own state is
                // looked at again too, as it may be at work on what they typed.
                return progress(w, r.id, &json!({}));
            }
            progress(w, r.id, &json!({"old": r.old, "ended": true}))?;
        }
        for t in &ours {
            if let Err(e) = base.end(&t.id) {
                eprintln!(
                    "makibad: cannot end the old secretary terminal {}: {e}",
                    t.id.0
                );
                return Ok(());
            }
        }
        let folder = self.folder.clone();
        let agent = self.agent.clone();
        // The launch, the records its brief holds and the progress that names it are one
        // transaction.
        w.transaction(|w| {
            revoke_all(w)?;
            drop_asks(w)?;
            // Issue 2064: the secretary a revocation ends left no handover; its brief holds what
            // state.db holds open and the records part, as it was ended mid-turn.
            let open = match (&r.handover, r.revocation) {
                (None, true) => Some(state_text(w)?),
                _ => r.handover.clone(),
            };
            let brief = launch_brief(w, open.as_deref(), Some(r.id))?;
            match super::launch::add_launch(w, spec::Role::Secretary, &folder, &brief, None, &agent)
            {
                Ok(new) => progress(w, r.id, &json!({"old": r.old, "new": new})),
                Err(e) => {
                    eprintln!("makibad: cannot add the secretary launch: {e}");
                    Ok(())
                }
            }
        })
    }

    /// The person typed to the secretary less than `renew_idle_minutes` ago, or may have (Issue
    /// 1978): read from the newest secretary launch's conversation, at most once per
    /// `CONTEXT_EVERY`. A conversation that cannot be read, or holds no typed prompt, is idle.
    fn person_active(&mut self, w: &StateWriter) -> Result<bool> {
        if self
            .person_read
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= CONTEXT_EVERY)
        {
            let spawn: Option<String> = w
                .conn()
                .query_row(
                    "SELECT spawn_id FROM run_launch WHERE role = 'secretary'
                     ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let read = match (spawn, crate::agents::by_name(&self.agent)) {
                (Some(spawn), Some(agent)) => {
                    agent.person_input(&self.folder, &crate::agents::session_id(&spawn))
                }
                _ => PersonInput::Unreadable,
            };
            self.person_read = Some((Instant::now(), read));
        }
        let minutes = super::language::get(w.conn(), "", super::settings::RENEW_IDLE_KEY)?
            .and_then(|v| super::dispatch::capacity_value(&v))
            .map_or(super::settings::RENEW_IDLE_DEFAULT as usize, |n| n);
        let Some((_, read)) = &self.person_read else {
            return Ok(false);
        };
        Ok(match read {
            PersonInput::Typed(at) => {
                let cutoff: String = w.conn().query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                    [format!("-{minutes} minutes")],
                    |r| r.get(0),
                )?;
                *at > cutoff
            }
            PersonInput::Unknown => true,
            PersonInput::Quiet | PersonInput::Unreadable => false,
        })
    }

    /// After `secretary_gone`, or a secretary launch that failed: one relaunch, by the path of a
    /// renewal, at most twice in ten minutes; then a stop that only a new launch lifts.
    fn relaunch(&self, w: &StateWriter) -> Result<()> {
        if stopped(w)? || in_flight(w)? || !down(w)? {
            return Ok(());
        }
        let recent: i64 = w.conn().query_row(
            "SELECT count(*) FROM commands WHERE actor = 'makibad' AND verb = 'renew'
               AND status != 'rejected'
               AND coalesce(json_extract(args_json, '$.reason'), '') != 'read_paths_revoked'
               AND (julianday('now') - julianday(received_at)) * 86400.0 < ?1",
            [RELAUNCH_WINDOW_S],
            |r| r.get(0),
        )?;
        if recent >= RELAUNCHES {
            eprintln!(
                "makibad: the secretary is gone and was relaunched twice in 10 minutes; no more until makiba up"
            );
            let why = "relaunch limit reached: twice in 10 minutes; run makiba up";
            return insert(w, json!({"reason": "secretary_gone"}), "rejected", Err(why));
        }
        // With no handover left, the launch builds what state.db holds open (`launch_brief`).
        // `from` names the row the handover came from: once this launch is verified, `makiba up`
        // does not give it again (Issue 502).
        let args = match last_handover(w)? {
            Some((id, h)) => json!({"handover": h, "from": id, "reason": "secretary_gone"}),
            None => json!({"reason": "secretary_gone"}),
        };
        eprintln!("makibad: the secretary is gone; relaunching it");
        insert(w, args, "accepted", Ok(()))
    }

    fn is_ours(&self, t: &Terminal) -> bool {
        t.name == spec::AGENT_SECRETARY && t.tags.get(TAG_ORG) == Some(&self.org)
    }
}

/// Issue 2393: the task the newest secretary launch marked as under way, as (label, since), or
/// none. Read from the newest `secretary_task_marked` or `secretary_task_ended`: a mark stands
/// only when that one is a mark and the launch that set it is still the newest secretary launch,
/// so a renewal, a relaunch or a crash ends it without a record of its own. Made by `mark set`
/// (`door::mark`), withdrawn by `mark end`, by a second `set` (which replaces the label) and by
/// the next secretary launch; listed by `status` (`secretary_task`) and read by the ask to renew.
pub fn standing_mark(c: &rusqlite::Connection) -> rusqlite::Result<Option<(String, String)>> {
    let newest: Option<(String, String, String)> = c
        .query_row(
            "SELECT kind, payload_json, occurred_at FROM events
             WHERE kind IN ('secretary_task_marked', 'secretary_task_ended')
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((kind, payload, at)) = newest else {
        return Ok(None);
    };
    if kind != "secretary_task_marked" {
        return Ok(None);
    }
    let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
    let launch: Option<String> = c
        .query_row(
            "SELECT spawn_id FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    match (payload["label"].as_str(), payload["spawn"].as_str(), launch) {
        (Some(label), Some(spawn), Some(launch)) if spawn == launch => {
            Ok(Some((label.to_string(), at)))
        }
        _ => Ok(None),
    }
}

/// Now, as the ledger writes a time.
fn now_iso(w: &StateWriter) -> Result<String> {
    Ok(w.conn()
        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
            r.get(0)
        })?)
}

/// Seconds since `at`, a time of the ledger's form.
fn idle_age_s(w: &StateWriter, at: &str) -> Result<f64> {
    Ok(w.conn().query_row(
        "SELECT (julianday('now') - julianday(?1)) * 86400.0",
        [at],
        |r| r.get(0),
    )?)
}

/// The oldest `renew` row that is `accepted`.
fn renewal(w: &StateWriter) -> Result<Option<Renewal>> {
    let row: Option<(i64, String, String, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT id, actor, args_json, result_json
             FROM commands WHERE verb = 'renew' AND status = 'accepted' ORDER BY id LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(row.map(|(id, actor, args, result)| {
        let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
        let result: Value = result
            .and_then(|r| serde_json::from_str(&r).ok())
            .unwrap_or(Value::Null);
        let text = |v: &Value| v.as_str().map(String::from);
        Renewal {
            id,
            actor,
            handover: args["handover"].as_str().map(String::from),
            old: text(&result["result"]["old"]),
            ending: result["result"].get("old").is_some(),
            person_idle_at: text(&result["result"]["person_idle_at"]),
            ended: result["result"]["ended"] == true,
            new: text(&result["result"]["new"]),
            now: args["now"] == true,
            revocation: args["reason"] == REVOKED_REASON,
        }
    }))
}

/// The reason of makibad's renewal for a revoked read path (Issue 2064).
const REVOKED_REASON: &str = "read_paths_revoked";

/// Issue 2064: a path was taken out of `secretary_read_paths`, which the secretary's Bash sandbox
/// read at launch, so the secretary is renewed now. Every renewal under way is hurried (`now`): it
/// no longer waits for the secretary or the person to be idle, and its launch, prepared after its
/// ending, reads the new paths. When none is under way, or the oldest has already ended its
/// terminals (its launch may have read the old paths), makibad's own renewal is added after it,
/// carrying the oldest's handover: the secretary that oldest launches is ended at once, so the
/// handover must reach the one launched after it. In the caller's transaction.
pub(crate) fn renew_for_revocation(w: &StateWriter) -> Result<()> {
    w.transaction(|w| {
        let oldest: Option<(i64, Option<String>, Option<String>)> = w
            .conn()
            .query_row(
                "SELECT coalesce(json_extract(args_json, '$.from'), id), result_json,
                        json_extract(args_json, '$.handover') FROM commands
                 WHERE verb = 'renew' AND status = 'accepted'
                 ORDER BY id LIMIT 1",
                [],
                |r| r.try_into(),
            )
            .optional()?;
        w.conn().execute(
            "UPDATE commands SET args_json = json_set(coalesce(args_json, '{}'), '$.now', json('true'))
             WHERE verb = 'renew' AND status = 'accepted'",
            [],
        )?;
        let begun = |result: &Option<String>| {
            let result: Value = result
                .as_deref()
                .and_then(|r| serde_json::from_str(r).ok())
                .unwrap_or(Value::Null);
            result["result"]["ended"] == true || result["result"]["new"].is_string()
        };
        if oldest.as_ref().is_none_or(|(_, result, _)| begun(result)) {
            let mut args = json!({"reason": REVOKED_REASON, "now": true});
            if let Some((id, _, Some(handover))) = &oldest {
                args["handover"] = handover.as_str().into();
                args["from"] = (*id).into();
            }
            let line = json!({"ok": true, "result": {"renewal": "accepted"}});
            w.conn().execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES ('makibad', 'renew', ?1, 'accepted', ?2)",
                params![args.to_string(), line.to_string()],
            )?;
        }
        Ok(())
    })
}

/// Write the renewal's progress into its row, which stays `accepted`; the result keeps the shape
/// of a response line, so a retry of the same `idem` is answered from it.
fn progress(w: &StateWriter, id: i64, result: &Value) -> Result<()> {
    let mut result = result.clone();
    result["renewal"] = "accepted".into();
    w.write(|| {
        w.conn().execute(
            "UPDATE commands SET result_json = ?1 WHERE id = ?2",
            params![json!({"ok": true, "result": result}).to_string(), id],
        )
    })?;
    Ok(())
}

/// Finish a command: `done` with `result`, or `failed` (kind `internal`) with the reason; a failed
/// renewal keeps its `launch` beside the error.
fn finish(
    w: &StateWriter,
    id: i64,
    r: std::result::Result<Value, String>,
    launch: Option<Value>,
) -> Result<()> {
    let (status, line, kind) = match r {
        Ok(v) => ("done", json!({"ok": true, "result": v}), None),
        Err(m) => {
            let mut line =
                json!({"ok": false, "error": {"kind": "internal", "message": m, "hint": ""}});
            if let Some(l) = launch {
                line["result"] = l;
            }
            ("failed", line, Some("internal"))
        }
    };
    w.write(|| {
        w.conn().execute(
            "UPDATE commands SET status = ?1, result_json = ?2, error_kind = ?3,
               finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?4",
            params![status, line.to_string(), kind, id],
        )
    })?;
    Ok(())
}

/// A `renew` row of `makibad`: `accepted` (a relaunch), or `rejected` with `why` (the stop).
fn insert(
    w: &StateWriter,
    args: Value,
    status: &str,
    r: std::result::Result<(), &str>,
) -> Result<()> {
    let (line, kind) = match r {
        Ok(()) => (json!({"ok": true, "result": {"renewal": "accepted"}}), None),
        Err(m) => (
            json!({"ok": false, "error": {"kind": "conflict", "message": m, "hint": ""}}),
            Some("conflict"),
        ),
    };
    // One statement, so a renewal the door accepted meanwhile is seen: one at a time.
    w.write(|| {
        w.conn().execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json, error_kind, finished_at)
             SELECT 'makibad', 'renew', ?1, ?2, ?3, ?4,
                    CASE WHEN ?2 != 'accepted' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END
             WHERE NOT EXISTS (SELECT 1 FROM commands WHERE verb = 'renew' AND status = 'accepted')",
            params![args.to_string(), status, line.to_string(), kind],
        )
    })?;
    Ok(())
}

/// The asks to renew (Issue 275) still pending are for the secretary being replaced: they are
/// `failed`, so neither a push nor `inbox` gives them to the next one.
fn drop_asks(w: &StateWriter) -> Result<()> {
    w.conn().execute(
        "UPDATE event_deliveries SET status = 'failed',
           last_error = 'the secretary it was for was replaced'
         WHERE status = 'pending' AND recipient = ?1
           AND source_event_id IN (
             SELECT id FROM events WHERE kind = 'message_sent'
               AND json_extract(payload_json, '$.renew_ask') IS NOT NULL)",
        [spec::AGENT_SECRETARY],
    )?;
    Ok(())
}

/// The workers' questions still open are given to the new secretary again (Issue 1728): the
/// delivery of each goes back to `pending`, never pushed, so it is pushed and is in the box as a
/// new message is. A question is a run's newest report when that is `blocked`, the run is at work
/// or in review, no message was sent to its worker since, and no `pending` entry of the run is
/// waiting or was answered since. Times are kept to the millisecond: an answer in the report's own
/// millisecond counts only for an entry not older than the report, so a tie gives the question
/// again. A push still unconfirmed is reset too: the turn that would confirm it is the replaced
/// secretary's, and `Delivery` forgets a push whose row is at `attempt` 0.
fn give_open_questions_again(w: &StateWriter) -> Result<()> {
    w.conn().execute(
        &format!(
            "UPDATE event_deliveries SET status = 'pending', attempt = 0, delivered_at = NULL
             WHERE recipient = ?1 AND status IN ('pending', 'delivered') AND source_event_id IN (
               SELECT q.event_id {OPEN_QUESTIONS} AND r.status IN ('in_use', 'review'))"
        ),
        params![spec::AGENT_SECRETARY, spec::WORKER_AGENT_PREFIX],
    )?;
    Ok(())
}

/// The workers' questions still open, of runs of any status: `r` the run, `q` its blocked report
/// and `e` that report's event. `?1` is the secretary, `?2` the prefix of a worker's name.
pub(crate) const OPEN_QUESTIONS: &str = "FROM runs r
           JOIN messages q ON q.id = (SELECT max(m.id) FROM messages m
                                      WHERE m.recipient = ?1 AND m.run_id = r.id
                                        AND m.sender = ?2 || r.task_id
                                        AND m.kind IN ('report_start', 'report_done',
                                                       'report_blocked'))
           JOIN events e ON e.id = q.event_id
           WHERE q.kind = 'report_blocked'
             AND NOT EXISTS (SELECT 1 FROM messages a
                             WHERE a.recipient = ?2 || r.task_id AND a.kind = 'message'
                               AND a.id > q.id)
             AND NOT EXISTS (SELECT 1 FROM pending p
                             WHERE p.run_id = r.id
                               AND (p.status IN ('open', 'escalated')
                                    OR julianday(p.answered_at) > julianday(e.occurred_at)
                                    OR (julianday(p.answered_at) = julianday(e.occurred_at)
                                        AND julianday(p.created_at)
                                            >= julianday(e.occurred_at))))";

/// A secretary launch neither `verified` nor `failed`. The other stages are named, since a
/// `NOT IN` reads every launch there was on each tick (Issue 2963).
fn in_flight(w: &StateWriter) -> Result<bool> {
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM run_launch
                        WHERE role = 'secretary'
                          AND stage IN ('planned', 'worktree_ready', 'settings_ready', 'launched',
                                        'dialog_passed'))",
        [],
        |r| r.get(0),
    )?)
}

/// The relaunch was stopped (a `rejected` renew row of `makibad`) and no secretary launch was
/// added since.
pub(crate) fn stopped(w: &StateWriter) -> Result<bool> {
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM commands c
           WHERE c.actor = 'makibad' AND c.verb = 'renew' AND c.status = 'rejected'
             AND NOT EXISTS (SELECT 1 FROM run_launch l WHERE l.role = 'secretary'
                               AND julianday(l.created_at) > julianday(c.received_at)))",
        [],
        |r| r.get(0),
    )?)
}

/// The current secretary is down: `secretary_gone` is open for the newest secretary terminal, or
/// the newest secretary launch failed. A launch `makiba up` failed after a stop of the base is not:
/// whether a secretary comes back is then `up`'s decision (`--no-secretary`).
pub(crate) fn down(w: &StateWriter) -> Result<bool> {
    let gone = w
        .conn()
        .query_row(
            "SELECT kind = 'anomaly_raised' FROM events
             WHERE kind IN ('anomaly_raised', 'anomaly_cleared')
               AND json_extract(payload_json, '$.rule') = 'secretary_gone'
               AND json_extract(payload_json, '$.generation') =
                   (SELECT max(id) FROM agents WHERE agent_id = 'secretary')
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    let failed = w
        .conn()
        .query_row(
            "SELECT stage = 'failed' AND failed_reason IS NOT 'the base was stopped'
             FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    Ok(gone || failed)
}

/// The row id and handover of the last stored handover: the newest `handover` row (Issue 502), or
/// renewal that launched a secretary at the secretary's or the person's request.
fn last_handover(w: &StateWriter) -> Result<Option<(i64, String)>> {
    let row: Option<(i64, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT id, json_extract(args_json, '$.handover') FROM commands
             WHERE (verb = 'handover' AND status = 'done')
                OR (verb = 'renew' AND actor != 'makibad'
                    AND json_extract(result_json, '$.result.new') IS NOT NULL)
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(row.and_then(|(id, h)| h.map(|h| (id, h))))
}

/// For the decision of `makiba up` (Issue 502): the newest stored handover (a `handover` row, or a
/// renewal of the secretary or the person that launched a secretary), with its row id, unless a
/// launch that carried it is verified: the renewal's own (`new`), the one `up` gave it to
/// (`launch`), or a relaunch of `makibad` that took it (`from`). `verified_at` stays when `up`
/// fails the launches after a stop of the base, so it is read rather than the stage.
fn unused_handover(w: &StateWriter) -> Result<Option<(i64, String)>> {
    let row: Option<(i64, Option<String>, bool)> = w
        .conn()
        .query_row(
            "SELECT c.id, json_extract(c.args_json, '$.handover'),
                    EXISTS (SELECT 1 FROM run_launch l
                            WHERE l.role = 'secretary' AND l.verified_at IS NOT NULL
                              AND (l.spawn_id = json_extract(c.result_json, '$.result.new')
                                   OR l.spawn_id = json_extract(c.result_json, '$.result.launch')
                                   OR l.spawn_id IN (
                                       SELECT json_extract(m.result_json, '$.result.new')
                                       FROM commands m
                                       WHERE m.actor = 'makibad' AND m.verb = 'renew'
                                         AND json_extract(m.args_json, '$.from') = c.id)))
             FROM commands c
             WHERE (c.verb = 'handover' AND c.status = 'done')
                OR (c.verb = 'renew' AND c.actor != 'makibad'
                    AND json_extract(c.result_json, '$.result.new') IS NOT NULL)
             ORDER BY c.id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(match row {
        Some((id, Some(text), false)) => Some((id, text)),
        _ => None,
    })
}

/// What `state.db` holds open, for a secretary with no handover: the open pending entries and
/// the running tasks.
fn state_text(w: &StateWriter) -> Result<String> {
    let mut text = String::from("No handover was left. What state.db holds open:\n\n");
    // Issue 1782: the duties first, so that a cut of the tail keeps them.
    if let Some(duties) = super::duties::text(w.conn())? {
        text.push_str(&format!("{duties}\n\n"));
    }
    text.push_str("Open pending entries:\n");
    let mut q = w.conn().prepare(
        "SELECT p.id, p.status, r.task_id, p.question FROM pending p
         LEFT JOIN runs r ON r.id = p.run_id
         WHERE p.status IN ('open', 'escalated') ORDER BY p.id",
    )?;
    let rows = q.query_map([], |r| {
        Ok(format!(
            "- #{} ({}, task {}): {}\n",
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?.unwrap_or_else(|| "-".into()),
            r.get::<_, String>(3)?
        ))
    })?;
    for row in rows {
        text.push_str(&row?);
    }
    text.push_str("\nRunning tasks:\n");
    let mut q = w.conn().prepare(
        "SELECT task_id, title FROM runs WHERE status IN ('in_use', 'review') ORDER BY id",
    )?;
    let rows = q.query_map([], |r| {
        Ok(format!(
            "- {}: {}\n",
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?
        ))
    })?;
    for row in rows {
        text.push_str(&row?);
    }
    Ok(text)
}

/// The brief of a secretary that resumes: with a handover, the handover and then the records part
/// (Issue 202); with none, what state.db holds open, as before. `renewal` is the `renew` row whose
/// `received_at` the message window counts back from; none counts back from now.
fn launch_brief(w: &StateWriter, handover: Option<&str>, renewal: Option<i64>) -> Result<String> {
    // The ranges in force go first after the fixed line, so that no cut of the tail removes
    // them (Issue 257); with none, the brief is as before.
    let ranges = super::belt::in_force_line(w)?;
    let first = |text: &str| match &ranges {
        Some(line) => format!("{line}\n\n{text}"),
        None => text.to_string(),
    };
    Ok(match handover {
        Some(h) => {
            let brief = resume_brief_with(&first(h), &records(w, renewal)?);
            // Issue 1782: the duties last, with room kept for them, so that the cut of a long
            // handover and its records never takes them.
            match super::duties::text(w.conn())? {
                Some(duties) => with_duties(brief, &format!("\n\n{duties}")),
                None => brief,
            }
        }
        None => resume_brief(&first(&state_text(w)?)),
    })
}

/// `brief` cut, when it must be, so that `tail` follows it within `HANDOVER_MAX` bytes.
fn with_duties(mut brief: String, tail: &str) -> String {
    if brief.len() + tail.len() > HANDOVER_MAX {
        if let Some(cut) = brief.strip_suffix(RECORDS_CUT) {
            brief.truncate(cut.len());
        }
        let mut end = HANDOVER_MAX.saturating_sub(tail.len() + RECORDS_CUT.len());
        while !brief.is_char_boundary(end) {
            end -= 1;
        }
        brief.truncate(end);
        brief.push_str(RECORDS_CUT);
    }
    brief.push_str(tail);
    brief
}

/// What the records say now: the messages delivered to the secretary since `DELIVERED_WINDOW_S`
/// before the renewal (read them with `show`), the runs at `review`, the open pending entries and
/// the `in_use` runs.
fn records(w: &StateWriter, renewal: Option<i64>) -> Result<String> {
    let c = w.conn();
    let list =
        |text: &mut String, head: &str, sql: &str, p: &[&dyn rusqlite::ToSql]| -> Result<()> {
            text.push_str(head);
            let mut q = c.prepare(sql)?;
            let rows = q.query_map(p, |r| r.get::<_, String>(0))?;
            let before = text.len();
            for row in rows {
                text.push_str(&row?);
                text.push('\n');
            }
            if text.len() == before {
                text.push_str("- none\n");
            }
            Ok(())
        };
    let mut text = format!("{RECORDS}\n");
    list(
        &mut text,
        "Messages delivered to the secretary just before this launch (read them with the show tool):\n",
        "SELECT printf('- #%d %s from %s (task %s)', m.id, m.kind, m.sender, coalesce(r.task_id, '-'))
         FROM messages m
         JOIN event_deliveries d ON d.source_event_id = m.event_id AND d.recipient = m.recipient
         LEFT JOIN runs r ON r.id = m.run_id
         WHERE m.recipient = 'secretary' AND d.status = 'delivered'
           AND julianday(d.delivered_at) >= julianday(coalesce(
                 (SELECT received_at FROM commands WHERE id = ?1), 'now')) - ?2 / 86400.0
         ORDER BY m.id",
        &[&renewal, &DELIVERED_WINDOW_S],
    )?;
    list(
        &mut text,
        "Runs waiting for review:\n",
        "SELECT printf('- %s: %s', task_id, title) FROM runs WHERE status = 'review' ORDER BY id",
        &[],
    )?;
    list(
        &mut text,
        "Open pending entries:\n",
        "SELECT printf('- #%d (%s, task %s): %s', p.id, p.status, coalesce(r.task_id, '-'), p.question)
         FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         WHERE p.status IN ('open', 'escalated') ORDER BY p.id",
        &[],
    )?;
    list(
        &mut text,
        "Running tasks:\n",
        "SELECT printf('- %s: %s', task_id, title) FROM runs WHERE status = 'in_use' ORDER BY id",
        &[],
    )?;
    Ok(text)
}

/// The resume line, the handover and the records, at most `HANDOVER_MAX` bytes in all: the tail
/// is cut, so the records go first and the handover only once they are all gone.
fn resume_brief_with(handover: &str, records: &str) -> String {
    let mut brief = format!("{RESUME}\n\n{handover}\n\n{records}");
    if brief.len() > HANDOVER_MAX {
        let mut end = HANDOVER_MAX - RECORDS_CUT.len();
        while !brief.is_char_boundary(end) {
            end -= 1;
        }
        brief.truncate(end);
        brief.push_str(RECORDS_CUT);
    }
    brief
}

/// The resume line and `text`, at most `HANDOVER_MAX` bytes in all.
fn resume_brief(text: &str) -> String {
    let mut brief = format!("{RESUME}\n\n{text}");
    if brief.len() > HANDOVER_MAX {
        let mut end = HANDOVER_MAX - CUT.len();
        while !brief.is_char_boundary(end) {
            end -= 1;
        }
        brief.truncate(end);
        brief.push_str(CUT);
    }
    brief
}

/// Revoke every secretary key not yet revoked.
fn revoke_all(w: &StateWriter) -> Result<()> {
    w.write(|| {
        w.conn().execute(
            "UPDATE agents SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE role = 'secretary' AND revoked_at IS NULL",
            [],
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::stub::Stub;

    /// A secretary key whose terminal is gone is revoked before a new launch is added.
    #[test]
    fn a_left_secretary_key_is_revoked_before_a_new_launch() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        super::super::door::issue_key(&w, spec::Role::Secretary, "secretary", None, Some("old"))
            .unwrap();
        let mut s = Secretary::from_env(dir.path());
        s.start = true;
        s.pass(&w, &Stub::new()).unwrap();
        let (revoked, launches): (i64, i64) = w
            .conn()
            .query_row(
                "SELECT (SELECT count(*) FROM agents WHERE revoked_at IS NOT NULL),
                        (SELECT count(*) FROM run_launch WHERE role = 'secretary')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((revoked, launches), (1, 1));
    }

    /// The person typed after `old` was recorded and before a terminal was ended: the renewal goes
    /// back to waiting (no `old`, nothing ended), so the secretary's state is checked again.
    #[test]
    fn a_prompt_after_old_was_recorded_sends_the_renewal_back_to_waiting() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("secretary")).unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let now = now_iso(&w).unwrap();
        std::fs::write(dir.path().join("secretary/.fake-person-input"), &now).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree)
                 VALUES (NULL, 'secretary', 'spawn-old', 'fake', 'b', '/w')",
                [],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES ('secretary', 'renew', ?1, 'accepted', ?2)",
                [
                    json!({"handover": "the state"}).to_string(),
                    json!({"ok": true, "result": {"old": "spawn-old", "renewal": "accepted"}})
                        .to_string(),
                ],
            )
            .unwrap();
        let mut s = Secretary::from_env(dir.path());
        s.agent = "fake".into();
        s.pass(&w, &Stub::new()).unwrap();
        let r = renewal(&w).unwrap().expect("the renewal was finished");
        assert!(!r.ending, "the ending went on while the person typed");
        assert!(!r.ended);
    }

    /// Issue 2064: a revocation over a renewal whose replacement was already prepared adds
    /// makibad's renewal, which carries that renewal's handover to the secretary launched after.
    #[test]
    fn a_revocation_renewal_carries_the_handover_of_a_begun_renewal() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES ('secretary', 'renew', ?1, 'accepted', ?2)",
                [
                    json!({"handover": "the state"}).to_string(),
                    json!({"ok": true, "result": {"old": "s", "ended": true, "new": "n"}})
                        .to_string(),
                ],
            )
            .unwrap();
        let first = w.conn().last_insert_rowid();
        renew_for_revocation(&w).unwrap();
        let args: String = w
            .conn()
            .query_row(
                "SELECT args_json FROM commands WHERE actor = 'makibad' AND verb = 'renew'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let args: Value = serde_json::from_str(&args).unwrap();
        assert_eq!(args["handover"], "the state");
        assert_eq!(args["from"], first);
        assert_eq!(args["reason"], REVOKED_REASON);
    }

    /// A renewal with no secretary before it (`old` null) goes on to the launch, and a failed
    /// launch keeps its handover as the last one stored.
    #[test]
    fn a_renewal_with_no_secretary_launches_one_and_a_failure_keeps_its_handover() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json) VALUES ('person', 'renew', ?1)",
                [json!({"handover": "the state"}).to_string()],
            )
            .unwrap();
        let mut s = Secretary::from_env(dir.path());
        let base = Stub::new();
        for _ in 0..3 {
            s.pass(&w, &base).unwrap();
        }
        let new = renewal(&w)
            .unwrap()
            .unwrap()
            .new
            .expect("no launch was added");
        w.conn()
            .execute(
                "UPDATE run_launch SET stage = 'failed', failed_reason = 'x' WHERE spawn_id = ?1",
                [&new],
            )
            .unwrap();
        s.pass(&w, &base).unwrap();
        assert!(renewal(&w).unwrap().is_none());
        assert_eq!(
            last_handover(&w).unwrap().map(|(_, h)| h).as_deref(),
            Some("the state")
        );
    }

    /// A stored `handover` row (Issue 502).
    fn store(w: &StateWriter, text: &str) -> i64 {
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES ('secretary', 'handover', ?1, 'done', ?2)",
                [
                    json!({"handover": text}).to_string(),
                    json!({"ok": true, "result": {"handover": "stored"}}).to_string(),
                ],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    /// An `up` launch that carried a stored handover and failed: makibad's relaunch carries the
    /// same handover and names its row, and once that relaunch is verified `up` gives it no more.
    #[test]
    fn a_relaunch_after_a_failed_up_launch_carries_the_stored_handover() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage, verified_at)
                 VALUES (NULL, 'secretary', 'first', 'fake', 'b', 'f', 'verified', '2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
        let id = store(&w, "the state");
        let mut s = Secretary::from_env(dir.path());
        s.start = true;
        let base = Stub::new();
        s.pass(&w, &base).unwrap();
        let launch: String = w
            .conn()
            .query_row(
                "SELECT json_extract(result_json, '$.result.launch') FROM commands WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE run_launch SET stage = 'failed', failed_reason = 'x' WHERE spawn_id = ?1",
                [&launch],
            )
            .unwrap();
        for _ in 0..4 {
            s.pass(&w, &base).unwrap();
        }
        let relaunch = renewal(&w).unwrap().expect("no relaunch");
        assert_eq!(relaunch.actor, "makibad");
        assert_eq!(relaunch.handover.as_deref(), Some("the state"));
        let from: i64 = w
            .conn()
            .query_row(
                "SELECT json_extract(args_json, '$.from') FROM commands WHERE id = ?1",
                [relaunch.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(from, id);
        let new = relaunch.new.expect("the relaunch added no launch");
        w.conn()
            .execute(
                "UPDATE run_launch SET stage = 'verified',
                   verified_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE spawn_id = ?1",
                [&new],
            )
            .unwrap();
        assert!(unused_handover(&w).unwrap().is_none());
    }

    /// A handover stored before any secretary was launched (`makiba up --no-secretary`) is given
    /// to the first one.
    #[test]
    fn the_first_secretary_gets_a_handover_stored_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        store(&w, "the state");
        let mut s = Secretary::from_env(dir.path());
        s.start = true;
        s.pass(&w, &Stub::new()).unwrap();
        let brief: String = w
            .conn()
            .query_row(
                "SELECT brief FROM run_launch WHERE role = 'secretary'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            brief.starts_with(&format!("{RESUME}\n\nthe state")),
            "{brief}"
        );
    }

    /// A brief over the limit is cut on a character boundary and says where the rest is.
    #[test]
    fn a_long_brief_is_cut_within_the_limit() {
        let brief = resume_brief(&"\u{e9}".repeat(HANDOVER_MAX));
        assert!(brief.len() <= HANDOVER_MAX);
        assert!(brief.ends_with(CUT));
        assert_eq!(resume_brief("short"), format!("{RESUME}\n\nshort"));
    }

    /// Over the limit, the records are cut before the handover, and the cut is always said.
    #[test]
    fn the_records_are_cut_before_the_handover() {
        let handover = "h".repeat(HANDOVER_MAX / 2);
        let brief = resume_brief_with(&handover, &"r".repeat(HANDOVER_MAX));
        assert_eq!(brief.len(), HANDOVER_MAX);
        assert!(brief.contains(&handover) && brief.ends_with(RECORDS_CUT));
        let brief = resume_brief_with(&"\u{e9}".repeat(HANDOVER_MAX / 2), "records");
        assert!(brief.len() <= HANDOVER_MAX && brief.ends_with(RECORDS_CUT));
        assert!(!brief.contains("records"));
    }
}
