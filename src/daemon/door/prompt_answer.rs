//! The answer of a prompt read before its reopen: pressing, reopening and the kept reopens.

use super::*;

/// What the answer of a prompt read before its reservation: the entry, its episode and the key.
struct Pressing {
    id: i64,
    task: String,
    sum: String,
    created: String,
    spawn: String,
    answer: String,
    terminal: crate::base::TerminalRef,
    key: &'static str,
}

/// Whether a key press that failed with `e` may still have reached the terminal: the request was
/// written, or may have been, and no reply was read (`write`, `read`, `closed`, or a reply that
/// could not be read). A refusal the base answered, and a failure before anything was written
/// (`connect`, `socket`, `organization`), pressed nothing (Issue 578). The same holds for the
/// text of a typed send (Issue 630, `delivery::send_typed`).
pub(in crate::daemon) fn key_may_have_gone(e: &crate::base::BaseError) -> bool {
    use crate::base::BaseError;
    match e {
        BaseError::Unavailable(d) | BaseError::Other(d) => {
            matches!(d.kind.as_str(), "write" | "read" | "closed" | "reply")
        }
        _ => false,
    }
}

/// How many times the reopening of an entry whose key the base refused is tried (Issue 578).
const UNDO_TRIES: usize = 3;

/// A prompt entry reserved as answered whose key the base refused, with no key pressed, and
/// what the reservation wrote: put back by `reopen`.
#[derive(Debug, Clone)]
pub(super) struct Reopen {
    pending: i64,
    /// The entry's status before the reservation: `open` or `escalated`.
    was: String,
    /// The reservation's `prompt_answered`.
    event: i64,
    /// The `commands` row of the answer, finished with `refusal`.
    command: i64,
    /// That row's `received_at`: with the ids, what tells this answer from another state.db's.
    received: String,
    refusal: Response,
}

impl Reopen {
    /// The record as kept in the file beside state.db (Issue 1067).
    fn to_json(&self) -> Value {
        json!({
            "pending": self.pending,
            "was": self.was,
            "event": self.event,
            "command": self.command,
            "received": self.received,
            "message": self.refusal.as_ref().err().map_or("", |e| e.message.as_str()),
        })
    }

    /// A record read back from the file: its refusal is the one the answer made.
    fn from_json(v: &Value) -> Option<Reopen> {
        Some(Reopen {
            pending: v.get("pending")?.as_i64()?,
            was: v.get("was")?.as_str()?.to_string(),
            event: v.get("event")?.as_i64()?,
            command: v.get("command")?.as_i64()?,
            received: v.get("received")?.as_str()?.to_string(),
            refusal: Err(refuse(
                ErrorKind::Unavailable,
                v.get("message")?.as_str()?,
                "",
            )),
        })
    }
}

/// The reservation undone, in one transaction: the entry back to what it was, its event gone, and
/// the command finished with the refusal. Only while the answer's command (by id and
/// `received_at`) is still `accepted` and its `prompt_answered` of that entry is still there: a
/// record whose undo already landed (kept in the file by a stop before its rewrite, Issue 1067),
/// or one that outlived its state.db, writes nothing. Returns whether it wrote.
fn reopen(w: &StateWriter, r: &Reopen) -> crate::db::Result<bool> {
    w.transaction(|w| {
        let ours: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE id = ?1 AND verb = 'answer'
                              AND status = 'accepted' AND received_at = ?4)
                AND EXISTS (SELECT 1 FROM events WHERE id = ?2 AND kind = 'prompt_answered'
                              AND json_extract(payload_json, '$.pending_id') = ?3)",
            params![r.command, r.event, r.pending, r.received],
            |row| row.get(0),
        )?;
        if !ours {
            return Ok(false);
        }
        w.conn().execute(
            // Issue 2398: the answer kept on the entry goes with it; it pressed nothing.
            "UPDATE pending SET status = ?1, answer = NULL, answered_by = NULL,
               answered_at = NULL,
               context_json = CASE WHEN json_valid(context_json)
                                   THEN json_remove(context_json, '$.answers[#-1]')
                                   ELSE context_json END
             WHERE id = ?2 AND status = 'answered'",
            params![r.was, r.pending],
        )?;
        w.conn()
            .execute("DELETE FROM events WHERE id = ?1", [r.event])?;
        finish_command(w, r.command, &r.refusal)?;
        Ok(true)
    })
}

/// The file beside state.db that keeps the entries to reopen across a restart (Issue 1067).
const REOPENS_FILE: &str = "prompt-reopens.json";

/// The kept entries and the file that holds them; `file` is `None` when they live in memory only.
#[derive(Default)]
struct Kept {
    list: Vec<Reopen>,
    file: Option<PathBuf>,
}

impl Kept {
    /// The file written anew with what is kept (removed when nothing is): written beside it,
    /// synced, then renamed over it. A failure is logged; memory still holds the entries.
    fn save(&self) {
        let Some(file) = &self.file else { return };
        let done = if self.list.is_empty() {
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            let text = Value::Array(self.list.iter().map(Reopen::to_json).collect()).to_string();
            let tmp = file.with_extension("json.tmp");
            (|| {
                let mut f = std::fs::File::create(&tmp)?;
                f.write_all(text.as_bytes())?;
                f.sync_all()?;
                std::fs::rename(&tmp, file)?;
                if let Some(dir) = file.parent() {
                    std::fs::File::open(dir)?.sync_all()?;
                }
                Ok(())
            })()
        };
        if let Err(e) = done {
            eprintln!("makibad: cannot write {}: {e}", file.display());
        }
    }
}

/// The entries whose key the base refused and whose reopening did not land in the answer's tries
/// (Issue 629): the write lock was held each time. The tick's `pass` reopens them once it gets
/// the lock.
///
/// The ledger cannot be written while the lock is held, so they are kept in makibad's memory and
/// in `prompt-reopens.json` beside state.db (Issue 1067). Restart rule: the next makibad reads the
/// file when its door is made, and its first pass that gets the lock reopens them; no key is
/// pressed again for them. One lock covers the list, the pass's transactions and the file, so an
/// answer kept during a pass is never written over. A file that cannot be read is left as it is,
/// and the entries are then kept in memory only.
#[derive(Clone, Default)]
pub struct Reopens(Arc<Mutex<Kept>>);

impl Reopens {
    /// The entries kept in the state folder `state` by an earlier makibad. With no folder (a
    /// database in memory), they are kept in memory only.
    pub(super) fn load(state: &Path) -> Reopens {
        if state.as_os_str().is_empty() {
            return Reopens::default();
        }
        let file = state.join(REOPENS_FILE);
        let read = match std::fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .map_err(|e| e.to_string())
                .and_then(|v| {
                    v.as_array()
                        .ok_or("not a list".to_string())?
                        .iter()
                        .map(|r| Reopen::from_json(r).ok_or(format!("not a record: {r}")))
                        .collect::<Result<Vec<_>, _>>()
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        };
        match read {
            Ok(list) => Reopens(Arc::new(Mutex::new(Kept {
                list,
                file: Some(file),
            }))),
            Err(e) => {
                eprintln!(
                    "makibad: cannot read {}: {e}; the prompt entries to reopen are kept in memory only",
                    file.display()
                );
                Reopens::default()
            }
        }
    }

    pub(super) fn push(&self, r: Reopen) {
        let mut k = self.0.lock().unwrap_or_else(|p| p.into_inner());
        k.list.push(r);
        k.save();
    }

    /// Reopen every entry kept, each in its own transaction; one that fails stays for the next
    /// pass. With none kept, nothing is written. Returns how many were reopened.
    pub fn pass(&self, w: &StateWriter) -> crate::db::Result<usize> {
        let mut k = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if k.list.is_empty() {
            return Ok(0);
        }
        let mut done = 0;
        let mut first = None;
        let mut left = Vec::new();
        for r in std::mem::take(&mut k.list) {
            match reopen(w, &r) {
                Ok(true) => done += 1,
                Ok(false) => {}
                Err(e) => {
                    first.get_or_insert(e);
                    left.push(r);
                }
            }
        }
        k.list = left;
        k.save();
        match first {
            Some(e) => Err(e),
            None => Ok(done),
        }
    }
}

fn prompt_stale(id: i64, why: String) -> DoorError {
    refuse(
        ErrorKind::Stale,
        format!("pending entry {id}: {why}; nothing was typed"),
        "list the pending entries again (an entry whose prompt changed can be withdrawn; \
         makibad then records the prompt shown now)",
    )
}

/// The reads of a prompt's answer (M6-8), with no transaction open: the entry, the same episode
/// (the launch recorded, no status since the entry), the terminal blocked on that prompt and the
/// prompt on a fresh read of its screen. Any difference is `stale`.
fn prompt_read(w: &StateWriter, base: &dyn Base, args: &Value) -> Result<Pressing, DoorError> {
    let id = id_arg(args)?;
    let answer = str_arg(args, "answer")?;
    let (task, sum, created): (String, Option<String>, String) = w
        .conn()
        .query_row(
            "SELECT r.task_id, p.prompt_sum, p.created_at FROM pending p
             JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
            [id],
            |r| r.try_into(),
        )
        .map_err(internal)?;
    let base_err =
        |e: crate::base::BaseError| refuse(ErrorKind::Unavailable, format!("the base: {e}"), "");
    let Some(sum) = sum else {
        return Err(prompt_stale(id, "it holds no recognized prompt".into()));
    };
    let scene = super::prompts::scene(w, &task).map_err(internal)?;
    let Some(scene) = scene.filter(|s| s.blocked_since.as_ref().is_some_and(|at| *at <= created))
    else {
        return Err(prompt_stale(
            id,
            format!("{task} is no longer blocked on that prompt"),
        ));
    };
    let t = match super::delivery::find_terminal(base, &worker_agent_id(&task)) {
        Ok(Some(t)) if super::prompts::blocked_terminal(&t, &scene.spawn) => t,
        Ok(_) => {
            return Err(prompt_stale(
                id,
                format!("{task}'s terminal is not blocked on that prompt"),
            ));
        }
        Err(e) => return Err(base_err(e)),
    };
    let screen = base.read(&t.id, 0).map_err(base_err)?;
    let agent = crate::agents::by_name(&scene.agent)
        .ok_or_else(|| internal(format!("no agent module {:?}", scene.agent)))?;
    let Some(view) = agent
        .recognize_prompt(&screen)
        .filter(|v| sha256_hex(&v.text) == sum)
    else {
        return Err(prompt_stale(
            id,
            format!("the prompt on {task}'s screen is not the one recorded"),
        ));
    };
    let key = if answer == "yes" {
        view.yes_key
    } else {
        view.no_key
    };
    Ok(Pressing {
        id,
        task,
        sum,
        created,
        spawn: scene.spawn,
        answer: answer.to_string(),
        terminal: t.id,
        key,
    })
}

/// `request` and its record in one transaction of its own: a refusal of a request whose reads ran
/// with no transaction open.
#[track_caller]
fn record_alone(
    w: &StateWriter,
    actor: &str,
    verb: &str,
    args: &Value,
    idem: Option<&str>,
    r: Response,
) -> Response {
    if let Err(e) = begin_as(w, &format!("door {verb}")) {
        return Err(internal(e));
    }
    if !record(w, actor, verb, args, idem, &r) || w.conn().is_autocommit() {
        let _ = w.rollback();
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    r
}

/// The `commands` row `id`, recorded `accepted`, finished with `r` (as a typed send's is).
fn finish_command(w: &StateWriter, id: i64, r: &Response) -> rusqlite::Result<usize> {
    let status = status_of(r).unwrap_or("failed");
    w.conn().execute(
        "UPDATE commands SET status = ?1, result_json = ?2, error_kind = ?3,
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?4",
        params![
            status,
            line(r).to_string(),
            r.as_ref().err().map(|e| e.kind.as_str()),
            id
        ],
    )
}

/// `answer` of a prompt (M6-8, Issue 578): exactly one key, and only while the same episode's
/// prompt is on a fresh read of the screen. The base is read and the key pressed with no
/// transaction open, so its waits never hold the write lock:
///
/// 1. the reads (`prompt_read`); a refusal is recorded alone;
/// 2. the reservation, in one transaction: the entry still open or escalated with the same prompt
///    and episode, then `answered`, its `prompt_answered`, and the command `accepted` with an
///    outcome not known (so a retry of the same idem after a crash never presses again). The
///    prompts pass withdraws only open or escalated entries, so it leaves a reserved one alone;
/// 3. the key;
/// 4. the command finished: `done`; or, when the base refused and nothing was pressed, the entry
///    back to what it was and its event gone, in one transaction (tried `UNDO_TRIES` times, then
///    left to the tick's `Reopens::pass`, Issue 629); or, when the outcome of the press is not
///    known, the entry answered and the command `failed`.
pub(super) fn answer_prompt(
    w: &StateWriter,
    base: &dyn Base,
    reopens: &Reopens,
    actor: &str,
    role: Role,
    args: &Value,
    idem: Option<&str>,
) -> Response {
    const VERB: &str = "answer";
    let p = match prompt_read(w, base, args) {
        Ok(p) => p,
        Err(e) => return record_alone(w, actor, VERB, args, idem, Err(e)),
    };
    let unknown: Response = Err(internal(
        "the outcome of an earlier answer with this idem is not known; no key is pressed again",
    ));
    if let Err(e) = begin_as(w, "door answer") {
        return Err(internal(e));
    }
    let reserved = (|| -> Result<(String, i64, i64, String), DoorError> {
        let was: Option<String> = w
            .conn()
            .query_row(
                "SELECT status FROM pending WHERE id = ?1 AND prompt_sum = ?2
                   AND status IN ('open','escalated')",
                params![p.id, p.sum],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        let same = super::prompts::scene(w, &p.task)
            .map_err(internal)?
            .is_some_and(|s| {
                s.spawn == p.spawn && s.blocked_since.as_ref().is_some_and(|at| *at <= p.created)
            });
        let Some(was) = was.filter(|_| same) else {
            return Err(prompt_stale(
                p.id,
                format!("the entry or {}'s prompt changed while it was read", p.task),
            ));
        };
        // Issue 2390: in the reservation, before the key is pressed.
        version_open(w, p.id, args)?;
        w.conn()
            .execute(
                "UPDATE pending SET status = 'answered', answer = ?1, answered_by = ?2,
                   answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                   context_json = json_patch(context_json, json_object('decided_by', ?4))
                 WHERE id = ?3",
                params![
                    p.answer,
                    actor,
                    p.id,
                    decided(actor, decided_by_arg(args)?.as_deref())
                ],
            )
            .map_err(internal)?;
        // Issue 2398: the path and control the answer came by, kept on the entry.
        let (via, control) = trace_arg(args)?;
        let item = json!({"answer": p.answer, "by": actor, "via": via, "control": control,
                          "key": p.key});
        answer_kept(w, p.id, &item, None).map_err(internal)?;
        let payload = json!({"pending_id": p.id, "prompt_sum": p.sum, "key": p.key});
        let event =
            write_event(w, "prompt_answered", actor, Some(&p.task), &payload).map_err(internal)?;
        let command = insert_command(w, actor, VERB, args, idem, "accepted", &unknown)
            .ok_or_else(|| internal("cannot record the request"))?;
        let received: String = w
            .conn()
            .query_row(
                "SELECT received_at FROM commands WHERE id = ?1",
                [command],
                |row| row.get(0),
            )
            .map_err(internal)?;
        Ok((was, event, command, received))
    })();
    let (was, event, command, received) = match reserved {
        Ok(r) => r,
        Err(e) => {
            let _ = w.rollback();
            return record_alone(w, actor, VERB, args, idem, Err(e));
        }
    };
    if w.conn().is_autocommit() {
        return Err(internal(
            "the request could not be recorded; nothing was done",
        ));
    }
    if let Err(e) = w.commit() {
        let _ = w.rollback();
        return Err(internal(e));
    }
    let r: Response = match base.keys(&p.terminal, &[p.key]) {
        Ok(()) => Ok(json!({"id": p.id, "status": "answered", "key": p.key})),
        // Nothing was pressed (the base refused, or the request never reached it), so the entry
        // is open again for another answer.
        Err(e) if !key_may_have_gone(&e) => {
            let r = Err(refuse(
                ErrorKind::Unavailable,
                format!("the base: {e}; no key was pressed"),
                "",
            ));
            // Tried again while the lock is held elsewhere (each try waits the busy timeout); an
            // entry left answered with no key pressed is the tick's to reopen (Issue 629).
            let undo = Reopen {
                pending: p.id,
                was,
                event,
                command,
                received,
                refusal: r.clone(),
            };
            let mut undone = reopen(w, &undo);
            for _ in 1..UNDO_TRIES {
                if undone.is_ok() {
                    break;
                }
                undone = reopen(w, &undo);
            }
            if let Err(e) = undone {
                eprintln!("makibad: cannot reopen pending entry {} yet: {e}", p.id);
                reopens.push(undo);
                return Err(internal(format!(
                    "pending entry {}: no key was pressed (the base: {}), but the entry could not be \
                     reopened yet ({e}); it stays answered until makibad's next pass reopens it, \
                     and the prompt is still on the worker's screen",
                    p.id,
                    r.as_ref().err().map_or("", |e| e.message.as_str())
                )));
            }
            return r;
        }
        Err(e) => Err(internal(format!(
            "pending entry {}: the outcome of the key press is not known: {e}",
            p.id
        ))),
    };
    // The person's answer is told to the secretary once its key was pressed (Issue 612), in one
    // transaction with the command's finish: a press that did not happen is told nothing.
    let finished = w.transaction(|w| {
        if role == Role::Person && r.is_ok() {
            person_act(
                w,
                Some(&p.task),
                &format!(
                    "{} answered the permission prompt of pending entry {} of task {}: {} (key {} pressed).",
                    who(actor),
                    p.id,
                    p.task,
                    p.answer,
                    p.key
                ),
            )?;
        }
        finish_command(w, command, &r)?;
        Ok(())
    });
    if let Err(e) = finished {
        eprintln!("makibad: cannot finish command {command}: {e}");
    }
    r
}
