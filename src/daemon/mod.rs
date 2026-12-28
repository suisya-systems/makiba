//! `makibad`, run as `makiba daemon` (spec sections 5.7 and 14): one instance per state folder,
//! a heartbeat, a clean stop. It says it is subscribed only once the base's event stream has
//! yielded its first `Resync`, and only then writes `dispatcher_started`. Its loop times itself:
//! every pass and the heartbeat, and a tick longer than `tick::SLOW_TICK` is said in one line and
//! recorded as `tick_slow` (Issue 624).

pub mod admit;
pub mod ahead;
pub mod anomalies;
pub mod approval_key_log;
pub mod approved_steps;
pub mod attachments;
pub mod auto_merge;
pub mod auto_refused;
pub mod behind;
pub mod belt;
pub(crate) mod call;
mod close;
pub(crate) mod crash;
pub mod crosscheck;
pub mod curator;
pub mod delivery;
pub mod deps_fetch;
pub mod design_approval;
mod design_form;
mod dialogs;
pub mod dispatch;
pub mod door;
pub mod duties;
pub mod exe;
pub mod form_landed;
pub mod gate;
pub mod gh;
pub mod hook_refused;
pub mod hooks_program;
pub mod inbox;
mod issue_authors;
mod keep;
pub mod landing;
pub mod language;
pub mod launch;
pub mod main_checks;
pub mod merge;
mod monitor;
pub mod notify_gate;
mod overlap;
pub mod park;
pub mod person_key;
mod place;
mod pr_open;
pub mod prepare;
mod project;
mod prompts;
pub mod prwatch;
mod push;
pub mod push_gate;
pub mod range_words;
pub mod read_extend;
pub mod ready;
pub mod rebuild;
mod recover;
mod release;
pub(crate) mod request_mark;
pub(crate) mod request_start;
pub mod required_checks;
mod resume;
pub mod review;
pub mod review_rules;
pub mod run_repo;
pub mod secretary;
pub mod serial;
pub mod settings;
pub mod setup;
pub(crate) mod setup_requirements;
pub mod shell_step;
pub mod snapshot;
pub mod suite;
pub mod suite_stuck;
mod test_first;
mod tick;
pub mod tracked_files;
pub mod transfer;
pub mod translate;
pub(crate) mod triage;
pub mod unasked;
pub mod usage;
pub use project::{hosts_of, reads_of};
pub use push::sync_request;
pub use triage::owner_repo_from_url;
mod verify;
pub mod words_only;

use self::anomalies::Anomalies;
use self::delivery::Delivery;
use self::dispatch::Dispatch;
use self::monitor::Monitor;
use self::prepare::{Places, Prepare};
use crate::base::stub::Stub;
use crate::base::{Base, BaseEvent};
use crate::db::writer::{StateWriter, write_event};
use serde_json::json;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Issue 1223: the subscription thread's stamps and the intake's cutoff are taken under one lock,
/// which holds the latest of them (the floor). An event is stamped and sent while the lock is
/// held, and a tick's intake takes its cutoff while it is held: every event stamped before the
/// cutoff is in the channel before the intake begins, and every event sent after it is stamped no
/// earlier than the cutoff, even after a step back of the wall clock.
#[derive(Clone, Default)]
struct Stamps(Arc<Mutex<Option<SystemTime>>>);

impl Stamps {
    /// The lock and the next stamp: now, or the floor when the wall clock stepped back below it;
    /// the floor becomes that stamp.
    fn next(&self) -> (MutexGuard<'_, Option<SystemTime>>, SystemTime) {
        let mut floor = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now();
        let at = floor.map_or(now, |f| f.max(now));
        *floor = Some(at);
        (floor, at)
    }
}

/// How often `dispatcher.heartbeat_at` is written.
pub const HEARTBEAT: Duration = Duration::from_secs(10);
/// How often the stop flag is looked at.
const TICK: Duration = Duration::from_millis(100);

/// `$MAKIBA_STATE_DIR`, default `${XDG_STATE_HOME:-~/.local/state}/makiba` (spec section 2).
pub fn state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MAKIBA_STATE_DIR") {
        return d.into();
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("makiba")
}

/// Issue 2432: the refusal for a state folder whose path is not UTF-8. Much of what makibad
/// hands on (agent settings, environment values, sandbox lists) is text, so under such a folder
/// it cannot run whole; it is said once, at the start, and nothing is started.
pub fn state_dir_refusal(dir: &Path) -> Option<String> {
    refusal_from(dir, std::env::current_dir().ok().as_deref())
}

/// `state_dir_refusal` for a folder read from the working folder `cwd`: a relative path is
/// judged where it resolves, so `state` under a working folder that is not UTF-8 is refused too.
fn refusal_from(dir: &Path, cwd: Option<&Path>) -> Option<String> {
    let whole = match cwd {
        Some(c) if dir.is_relative() => c.join(dir),
        _ => dir.to_path_buf(),
    };
    whole.to_str().is_none().then(|| {
        format!(
            "the state folder {whole:?} is not UTF-8 text, and makiba cannot run under it: nothing was started. \
             Use a folder whose path is UTF-8: set MAKIBA_STATE_DIR to one, then run it again"
        )
    })
}

/// The base session this process connects to (`MAKIBA_BASE_SESSION`, default `makiba`): the
/// organization's name in `makiba status` (Issue 411).
pub fn base_session() -> String {
    std::env::var("MAKIBA_BASE_SESSION").unwrap_or_else(|_| "makiba".into())
}

/// The base this process uses: the stand-in when `MAKIBA_BASE=stub` (tests; its first `Resync`
/// comes after `MAKIBA_STUB_SUBSCRIBE_DELAY_MS`, and each launch's argv goes to the file
/// `MAKIBA_STUB_LAUNCHES` names, Issue 352), otherwise the real one, scoped to this state
/// folder so two organizations on one base do not adopt each other's terminals.
pub(crate) fn connect_base(state: &Path) -> Box<dyn Base> {
    if std::env::var("MAKIBA_BASE").as_deref() == Ok("stub") {
        let ms = std::env::var("MAKIBA_STUB_SUBSCRIBE_DELAY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut stub = Stub::new().with_subscribe_delay(Duration::from_millis(ms));
        if let Some(f) = std::env::var_os("MAKIBA_STUB_LAUNCHES").filter(|f| !f.is_empty()) {
            stub = stub.with_launch_record(Path::new(&f));
        }
        return Box::new(stub);
    }
    let session = base_session();
    let org = std::fs::canonicalize(state).unwrap_or_else(|_| state.to_path_buf());
    crate::base::connect_session_as(&session, Duration::from_secs(10), &org.to_string_lossy())
}

/// The reader of the secretary's conversation that confirms a push to it (Issue 2298): the launch
/// agent's `message_ids_seen` of the conversation of a launch, run in `<state>/secretary` as
/// `unasked::SecretaryTurns` reads it. A launch with no identity has no conversation to read.
fn secretary_seen(state: &Path) -> delivery::SeenReader {
    let agent = crate::agents::by_name(
        &std::env::var(door::LAUNCH_AGENT_ENV)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "claude_code".into()),
    );
    let folder = state.join("secretary");
    Box::new(move |spawn| {
        agent
            .as_ref()?
            .message_ids_seen(&folder, &crate::agents::session_id(spawn?))
    })
}

pub fn main() -> ExitCode {
    let dir = state_dir();
    if let Some(why) = state_dir_refusal(&dir) {
        eprintln!("makibad: {why}");
        return ExitCode::FAILURE;
    }
    let door = match door::Config::from_env() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("makibad: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The channel servers reach the door's port; delivery pushes through their held requests.
    let db = dir.join("state.db");
    let beat_db = db.clone();
    // Issue 563: the secretary's channel server watches makibad by the heartbeat's age.
    let hub = crate::channel::Hub::new(move |token| door::agent_of(&db, token))
        .with_beat(move || crate::status_local::heartbeat_age_at(&beat_db));
    let delivery = Delivery::new(Box::new(hub.clone())).with_seen(secretary_seen(&dir));
    let mut lock = None;
    let served = serve(
        &dir,
        &|| connect_base(&dir),
        delivery,
        Some((door, hub)),
        &mut lock,
    );
    // Issue 2954: the lock is this process's until it has ended (or `restart` execs: the file is
    // close-on-exec), so a second `down` waits for it.
    std::mem::forget(lock);
    match served {
        Ok(Stopped::Signal) => ExitCode::SUCCESS,
        Ok(Stopped::Restart) => restart_exec(),
        Err(e) => {
            eprintln!("makibad: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Why the loop ended: a signal (or a test's stop), or the person's `restart` (Issue 1228).
enum Stopped {
    Signal,
    Restart,
}

/// Issue 1228: the person's `restart`, after the stop: this process becomes the file at the path
/// it was started from, run as `makiba daemon` with the same environment. Every file and socket
/// makibad opened is close-on-exec, so the new image takes the lock and opens the door as any
/// start does. Returns only when the exec failed.
fn restart_exec() -> ExitCode {
    use std::os::unix::process::CommandExt;
    let Some(path) = exe::started_path() else {
        eprintln!("makibad: cannot restart: the path it was started from is not known");
        return ExitCode::FAILURE;
    };
    eprintln!("makibad: restarting onto {}", path.display());
    let e = std::process::Command::new(path).arg("daemon").exec();
    eprintln!("makibad: cannot restart onto {}: {e}", path.display());
    ExitCode::FAILURE
}

/// The `restart` command the person asked for and no stop has carried out, if any (Issue 1228).
/// `commands.status` is indexed, and `accepted` rows are few.
fn restart_asked(w: &StateWriter) -> Option<i64> {
    w.conn()
        .query_row(
            "SELECT id FROM commands WHERE status = 'accepted' AND verb = 'restart'
             ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok()
}

/// Mark every `restart` still `accepted` done: the stop for it is recorded, or this start is the
/// restart (an image that died between the request and its stop).
fn restart_done(w: &StateWriter) -> crate::db::Result<()> {
    w.write(|| {
        w.conn().execute(
            "UPDATE commands SET status = 'done',
               finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE status = 'accepted' AND verb = 'restart'",
            [],
        )
    })?;
    Ok(())
}

/// Mark every `restart` still `accepted` failed: makibad stops on a signal (`makiba down`, a
/// kill) before its loop took the restart up, so nothing restarts; the person's command, waiting
/// on the row, says so.
fn restart_failed(w: &StateWriter) -> crate::db::Result<()> {
    w.write(|| {
        w.conn().execute(
            "UPDATE commands SET status = 'failed', error_kind = 'unavailable',
               finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE status = 'accepted' AND verb = 'restart'",
            [],
        )
    })?;
    Ok(())
}

/// Take `makibad.lock` or say who holds it. The holder's pid is the file's content; it is emptied
/// on a clean stop, so a stale pid is only ever left by a process that was killed.
fn take_lock(dir: &Path) -> Result<File, String> {
    let path = dir.join("makibad.lock");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {
            file.set_len(0).map_err(|e| e.to_string())?;
            file.rewind().map_err(|e| e.to_string())?;
            write!(file, "{}", std::process::id()).map_err(|e| e.to_string())?;
            file.flush().map_err(|e| e.to_string())?;
            Ok(file)
        }
        Err(TryLockError::WouldBlock) => {
            // The winner writes its pid right after locking; wait for it a moment.
            let until = Instant::now() + Duration::from_secs(1);
            let mut pid = String::new();
            while Instant::now() < until {
                pid.clear();
                let _ = file.rewind();
                let _ = file.read_to_string(&mut pid);
                if !pid.trim().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(format!(
                "makibad is already running on {} (pid {})",
                dir.display(),
                if pid.trim().is_empty() {
                    "unknown"
                } else {
                    pid.trim()
                }
            ))
        }
        Err(TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

/// The heartbeat, a timed autocommit write (Issue 625): one of 1 s or more is logged with this site.
fn beat(w: &StateWriter) -> Result<(), String> {
    w.write(|| -> crate::db::Result<()> {
        w.conn().execute(
            "UPDATE dispatcher SET heartbeat_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = 1",
            [],
        )?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Whether the door of this `makibad` can upgrade it (Issue 1583).
fn can_upgrade() -> bool {
    exe::started_path().is_some_and(|p| crate::upgrade::installed_bin(p).is_some())
        && crate::up::agent_variable().is_none()
}

fn event(w: &StateWriter, kind: &str, base: &str, version: &str) -> crate::db::Result<()> {
    // The mode the gate reads (Issue 383): makibad's environment is fixed at exec and makibad never
    // sets the variable, so the value at start is the one of this process's life; the person's
    // `status` reads it from here. So is the base session, the organization's name (Issue 411).
    let payload = json!({"pid": std::process::id(), "base": base, "base_version": version,
                         "merge_approval_mode": gate::merge_approval_mode(),
                         "base_session": base_session(),
                         // The commit this build is of (Issue 735), which `status` reads.
                         "build_commit": crate::build::commit(),
                         // The version, and whether the door can upgrade this build (Issue 1583),
                         // which `status` and the screen read.
                         "version": env!("CARGO_PKG_VERSION"),
                         "can_upgrade": can_upgrade(),
                         // The capacity the fill holds runs against, which the person's read of
                         // a range compares (Issue 613: `ranges[].slots`).
                         "max_concurrent_workers": dispatch::capacity_from_env()});
    write_event(w, kind, "makibad", None, &payload).map(|_| ())
}

/// Run until SIGTERM or SIGINT. `connect` makes the base once the lock and the database are held.
/// No door is opened and no channel server can connect, so nothing is pushed (`main` opens both).
pub fn run(dir: &Path, connect: &dyn Fn() -> Box<dyn Base>) -> Result<(), String> {
    run_with(dir, connect, Delivery::new(Box::new(delivery::NoChannel)))
}

/// As `run`, with the channel `delivery` pushes through. No door is opened.
pub fn run_with(
    dir: &Path,
    connect: &dyn Fn() -> Box<dyn Base>,
    delivery: Delivery,
) -> Result<(), String> {
    serve(dir, connect, delivery, None, &mut None).map(|_| ())
}

/// As `run`, until `stop` is set as well as on a signal (a daemon in a test's own process).
pub fn run_until(
    dir: &Path,
    connect: &dyn Fn() -> Box<dyn Base>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let delivery = Delivery::new(Box::new(delivery::NoChannel));
    serve_until(dir, connect, delivery, None, stop, &mut None).map(|_| ())
}

/// As `run_with`, and with `door`, the door opened once the base has answered.
fn serve(
    dir: &Path,
    connect: &dyn Fn() -> Box<dyn Base>,
    delivery: Delivery,
    door: Option<(door::Config, crate::channel::Hub)>,
    held: &mut Option<File>,
) -> Result<Stopped, String> {
    serve_until(
        dir,
        connect,
        delivery,
        door,
        Arc::new(AtomicBool::new(false)),
        held,
    )
}

/// Open `state.db`. Another process opening it at the same moment (the door's request, a test)
/// can make the open itself answer "database is locked" before the busy timeout applies, so a
/// busy answer is tried again for a few seconds.
fn open_state(path: &Path) -> Result<StateWriter, String> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match StateWriter::open(path) {
            Err(crate::db::Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) && Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other.map_err(|e| e.to_string()),
        }
    }
}

/// The full-suite markers made to agree with the ledger, and one that cannot be removed raised as
/// an anomaly (Issue 2797).
fn mend_suite_markers(w: &StateWriter, prepare: &Prepare, stuck: &mut suite_stuck::SuiteStuck) {
    let mended = prepare.mend_suite_markers(w);
    if let Err(e) = mended.result() {
        eprintln!("makibad: suite markers: {e}");
    }
    if let Err(e) = stuck.pass(w, &mended, Instant::now()) {
        eprintln!("makibad: a stuck suite marker: {e}");
    }
}

fn serve_until(
    dir: &Path,
    connect: &dyn Fn() -> Box<dyn Base>,
    mut delivery: Delivery,
    door: Option<(door::Config, crate::channel::Hub)>,
    stop: Arc<AtomicBool>,
    held: &mut Option<File>,
) -> Result<Stopped, String> {
    // Issue 352: the path this process was started from, recorded before any launch can ask.
    exe::started_path();
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    // The caller's, so that it decides when the lock is let go (Issue 2954).
    let lock = held.insert(take_lock(dir)?);
    crash::arm(dir);
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, Arc::clone(&stop)).map_err(|e| e.to_string())?;
    }
    let w = open_state(&dir.join("state.db"))?;
    // Issue 340: this start runs the file on disk, so a replacement an earlier makibad saw is over.
    // Issue 2585: the hooks' program is looked at anew, so an earlier makibad's word on it is over.
    for rule in [exe::RULE, hooks_program::RULE] {
        if let Err(e) = exe::clear_at_start(&w, rule) {
            eprintln!("makibad: cannot clear the earlier {rule}: {e}");
        }
    }
    // Issue 701: the acts of `approval-key --make` kept only beside the ledger are taken in now;
    // the file keeps its lines, and one already taken is not taken again.
    match approval_key_log::take_in(&w, dir) {
        Ok(0) => {}
        Ok(n) => eprintln!("makibad: {n} line(s) of approval-key.log taken into the ledger"),
        Err(e) => eprintln!(
            "makibad: approval-key.log was not taken into the ledger: {e}; it stays for the next \
             start"
        ),
    }
    let mut exe_watch = exe::Watch::start(Arc::clone(&stop));
    let mut hooks_program = hooks_program::HooksProgram::of_this_makibad();
    // Issue 272: calling the person back; its seams are read now.
    let mut person_call = call::Call::new(dir);
    let base = connect();
    // Not subscribed yet: the row says so, and the heartbeat already runs. Issue 563: the row of
    // a makibad that stopped without recording it is kept as `dispatcher_stop_unrecorded` in the
    // same transaction that overwrites it, so its last heartbeat is never lost unrecorded.
    crash::point("dispatcher_row");
    w.transaction(|w| {
        if let Some(u) =
            crate::status_local::unrecorded_stop(w.conn()).map_err(crate::db::Error::from)?
        {
            let payload = json!({"pid": u.pid, "started_at": u.started_at,
                                 "heartbeat_at": u.heartbeat_at});
            write_event(w, "dispatcher_stop_unrecorded", "makibad", None, &payload)?;
        }
        w.conn()
            .execute(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, base, base_version, subscribed)
                 VALUES (1, ?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?2, NULL, 0)
                 ON CONFLICT(id) DO UPDATE SET pid = ?1, started_at = excluded.started_at,
                   heartbeat_at = excluded.heartbeat_at, base = ?2, base_version = NULL, subscribed = 0",
                rusqlite::params![std::process::id(), base.name()],
            )
            .map_err(crate::db::Error::from)?;
        // Issue 1228: a restart the earlier image did not mark is carried out by this start.
        restart_done(w)?;
        // Issue 2884: before the door opens and before any pass.
        issue_authors::hold_old_reads(w)?;
        Ok(())
    })
    .map_err(|e| e.to_string())?;

    let info = base
        .hello()
        .map_err(|e| format!("the base refused: {e:?}"))?;
    // The subscription is established on its own thread: `events()` may block, and a
    // real stream never ends, so that thread is left to die with the process.
    // What the thread passes on: whether the subscription exists, then every event of it.
    enum Msg {
        Subscribed(Result<(), String>),
        /// An event and the time it was received, before the loop (which a lock may hold) sees it:
        /// the wall clock's (its records' `occurred_at`) and the monotonic one's (the cutoff of a
        /// tick's intake, which a step of the wall clock must not move).
        Event(BaseEvent, std::time::SystemTime, Instant),
    }
    let (tx, rx) = channel();
    let events_base = Arc::<dyn Base>::from(base);
    let prepare = Prepare::new(Places::from_env(dir), events_base.worker_denies());
    let mut suite_stuck = suite_stuck::SuiteStuck::new(suite_stuck::WAIT);
    // Issue 2797: before the door answers, so that the marker of a run that ended while makibad
    // was stopped keeps no first ask waiting.
    mend_suite_markers(&w, &prepare, &mut suite_stuck);
    let _door = match door {
        Some((cfg, hub)) => Some(door::start(
            &cfg,
            &dir.join("state.db"),
            Arc::clone(&events_base),
            hub,
        )?),
        None => None,
    };
    // Agents reach the door where it listens; without one (`run`), at the configured port.
    let door_addr = _door.as_ref().map_or_else(
        || {
            format!(
                "127.0.0.1:{}",
                crate::cli::port().unwrap_or(crate::cli::DEFAULT_PORT)
            )
        },
        |d| d.addr.to_string(),
    );
    let thread_base = Arc::clone(&events_base);
    let stamps = Stamps::default();
    let thread_stamps = stamps.clone();
    std::thread::spawn(move || match thread_base.events() {
        Err(e) => {
            let _ = tx.send(Msg::Subscribed(Err(format!(
                "cannot subscribe to the base: {e:?}"
            ))));
        }
        Ok(mut stream) => {
            let first = stream.next();
            let ok = matches!(first, Some(BaseEvent::Resync(_)));
            let _ = tx.send(Msg::Subscribed(if ok {
                Ok(())
            } else {
                Err(format!("the first event was not a Resync: {first:?}"))
            }));
            if let (true, Some(first)) = (ok, first) {
                // The blocking read stays on this thread; the monitor gets what it yields.
                // Stamped and sent under the stamp lock (Issue 1223); the blocking read is not.
                for event in std::iter::once(first).chain(stream) {
                    let (_lock, seen) = thread_stamps.next();
                    if tx.send(Msg::Event(event, seen, Instant::now())).is_err() {
                        return;
                    }
                }
            }
        }
    });

    let org = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut monitor = Monitor::new(&org.to_string_lossy());
    // Issue 726: the emptier publishes the holding folders it cannot read or list; the pass raises.
    let failing: run_repo::Failing = Default::default();
    let mut anomalies = Anomalies::new().with_holding(Arc::clone(&failing));
    let dispatch =
        Dispatch::new(dispatch::capacity_from_env()).with_repos(Places::from_env(dir).repos);
    if let Err(e) = prepare.sweep(&w) {
        eprintln!("makibad: the temporary folders of launches that are over: {e}");
    }
    // Issue 644: what a close or the sweep took out is removed off the tick, also what a stop or
    // a crash left; the guard stops the emptier on any return or unwind.
    let _emptier = {
        let places = Places::from_env(dir);
        let mut folders = vec![
            run_repo::holding(&places.workers),
            run_repo::holding(&places.docs),
            run_repo::holding(&run_repo::root(&places.settings)),
            run_repo::holding(&prepare::tmp_root(&places.settings)),
        ];
        // Issue 2663: where the launches' short temporary folders are taken out to.
        folders.extend(prepare::short_holdings());
        run_repo::empty_holding(dir, folders, failing)
    };
    // Issue 1100: the snapshot of each open code run's worktree, off the tick; stopped and joined
    // at the stop, before the lock is released.
    let snapshots = snapshot::Snapshots::start(
        Places::from_env(dir),
        snapshot::interval_from_env(),
        snapshot::timeout_from_env(),
    );
    // Issue 1440: the files the person attaches for the secretary, copied off the tick; stopped
    // and joined at the stop.
    let attachments = attachments::Attachments::start(
        dir,
        &org.to_string_lossy(),
        &base_session(),
        Arc::clone(&events_base),
    );
    // Issue 2793: the places for heavy builds and tests. A failure is each worker launch's to
    // report, which makes what is missing again.
    let turn = crate::agents::turn::Turn::here();
    if let Err(e) = turn.make() {
        eprintln!("makibad: the places for heavy builds and tests: {e}");
    }
    let launch = launch::Launch::new(dir, door_addr)
        .with_priority(launch::WorkerPriority::from_env())
        .with_agent_shell(crate::agents::agent_shell::AgentShell::here())
        .with_turn(Some(turn));
    launch.agent_shell_at_start(&w);
    let mut curator = curator::Curator::from_env(dir);
    // `makiba up` asks for the secretary (Issue 43), read once, at start; renewals and relaunches
    // (Issue 46) run whatever it says.
    let mut secretary = secretary::Secretary::from_env(dir);
    // Issue 1774: each secretary turn's final words, read once, for `unasked_question`.
    let mut secretary_turns = unasked::SecretaryTurns::new(
        dir,
        &std::env::var(door::LAUNCH_AGENT_ENV)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "claude_code".into()),
    );
    let mut dialogs = dialogs::Dialogs::new();
    let mut prompts = prompts::Prompts::new();
    // Issue 1223: no launch is failed before the loop has said what is written.
    let mut verify = verify::Verify::new(verify::timeout_from_env()).with_marks();
    let mut prwatch = prwatch::PrWatch::from_env();
    let mut belt = belt::Belt::from_env(Places::from_env(dir).repos);
    let mut landing = landing::Landing::from_env(Places::from_env(dir).repos);
    // Issue 2559: the checks of the default branch's tip after a landing.
    let mut main_checks = main_checks::MainChecks::from_env(Places::from_env(dir).repos);
    // Issue 2424: a landed lock file's dependencies fetched on the host before the next launch.
    let mut deps = deps_fetch::DepsFetch::new(Places::from_env(dir).repos, dir.join("deps-fetch"));
    // Issue 2078: the other open tasks' declared tests on the tree a waiting head would land.
    let mut crosscheck = crosscheck::Crosscheck::new(Places::from_env(dir));
    let mut behind = behind::Behind::from_env(Places::from_env(dir).repos);
    // Issue 1588: the newest release, which the screen names before the person updates.
    let mut release = release::Release::from_env(can_upgrade());
    let mut required_checks = required_checks::RequiredChecks::from_env();
    let mut triage =
        triage::Triage::from_env(Places::from_env(dir).repos, dispatch::capacity_from_env());
    let mut projects = project::Projects::from_env(Places::from_env(dir).repos);
    // Issue 1569: the words of Issues in the person's language, written off the tick.
    let mut translate = translate::Translate::from_env(dir);
    // Issue 2407: the tokens of each launched session, read through its agent.
    let mut usage = usage::Pass::new();
    // Issue 2312: the rebuild of a branch; the close waits for a job of its run.
    let mut rebuild =
        rebuild::Rebuild::new(Places::from_env(dir), org.to_string_lossy().into_owned());
    let close = close::Close::new(Places::from_env(dir), org.to_string_lossy().into_owned())
        .waiting_for(rebuild.running());
    let mut push = push::Push::new(Places::from_env(dir));
    // Issues 2010 and 2051: the known private strings, the machine's derived once per start and
    // the private repositories' names kept up to date, in the hooks folder; the push keeps how the
    // last write went and refuses every job while it failed; so does the curator's launch (Issue
    // 2050). No value is printed.
    let mut private_repos = crate::hooks::private_repos::PrivateRepos::from_env(
        Places::from_env(dir).settings.with_file_name("git-hooks"),
    );
    if let Some(machine) = private_repos.machine() {
        prepare.private_strings_machine(machine);
    }
    let written = private_repos.publish(&w);
    prepare.private_strings_refreshed(written.clone());
    push.private_strings_refreshed(written);
    let mut merge = merge::Merge::new();
    // Issue 844: makibad's own merge request of a ready head nobody asked for, through a door of
    // its own on the same state.db (the merge verb serialises on the write transaction).
    // Issue 2829: the review rounds run in the agents' door; its gate knows them from there.
    let own_door = Arc::new(
        door::Door::new(
            open_state(&dir.join("state.db"))?,
            Arc::clone(&events_base),
            std::env::var(door::LAUNCH_AGENT_ENV)
                .ok()
                .filter(|a| a == "fake")
                .unwrap_or_else(|| "claude_code".into()),
        )
        .with_rounds(_door.as_ref().map(|d| d.rounds.clone()).unwrap_or_default()),
    );
    // Issue 1611: the PR watch asks the gate through it before a landing-driven update.
    prwatch.judge_through(Arc::clone(&own_door));
    let mut auto_merge = auto_merge::AutoMerge::new(own_door, auto_merge::after_from_env())
        // Issue 919: a `ready` record counts only once this process's PR watch wrote or covered it.
        .counting(prwatch.counted());
    // Issue 1786: the comment and the rerun of the person's acceptance approval.
    let mut approved_steps = approved_steps::ApprovedSteps::new();
    let mut next_beat = Instant::now() + HEARTBEAT;
    let mut subscribed = false;
    // The subscription is recorded once; a refused write is tried again on the next tick.
    let mut started_recorded = false;
    let mut resumed = false;
    let mut park = park::Park::new(&org.to_string_lossy(), park::after_from_env());
    let mut auto_refused = auto_refused::AutoRefused::new(dir);
    let hook_refused = hook_refused::HookRefused::new(dir);
    let tracked_files = tracked_files::TrackedFiles::new(dir);
    let mut restart = false;
    while !stop.load(Ordering::SeqCst) {
        // A test's stop of the tick while the process lives (Issue 563; debug builds only).
        crash::hold("tick");
        // Issue 1228: the person's `restart` ends the loop as a signal does.
        if restart_asked(&w).is_some() {
            restart = true;
            break;
        }
        let got = rx.recv_timeout(TICK);
        // The wait of an ended subscription is idle time, as the receive's is: not counted.
        if matches!(got, Err(RecvTimeoutError::Disconnected)) && subscribed {
            std::thread::sleep(TICK);
        }
        // Issue 624: every pass and the heartbeat are timed; a slow tick is said at its end.
        let mut clock = tick::Clock::start();
        match got {
            Ok(Msg::Subscribed(Ok(()))) => subscribed = true,
            Ok(Msg::Subscribed(Err(e))) => return Err(e),
            // Queued with its arrival time; written below, and again on later ticks if refused.
            Ok(Msg::Event(e, seen, _)) => clock.time("event", || monitor.push(&w, e, seen)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) if !subscribed => {
                return Err("the subscription thread ended before it subscribed".into());
            }
            Err(RecvTimeoutError::Disconnected) => {}
        }
        // When this tick's work began: verification counts a tick held longer than its stall.
        let tick = Instant::now();
        // Needs only state.db: not held back by the reconcile.
        clock.time("exe_watch", || {
            if let Err(e) = exe_watch.pass(&w) {
                eprintln!("makibad: the executable's watch: {e}");
            }
        });
        // Issue 2585: the program the role hooks run is put back when it is gone. Needs only
        // state.db as well.
        clock.time("hooks_program", || {
            if let Err(e) = hooks_program.pass(&w) {
                eprintln!("makibad: the hooks' program: {e}");
            }
            // Issue 2724: and the program the agents' commands start through, on macOS.
            if let Err(e) = launch.watch_agent_shell(&w) {
                eprintln!("makibad: the agents' shell: {e}");
            }
        });
        // Needs only state.db and the folder of the markers (Issue 2797): the door answers asks
        // before the reconcile too, and a marker left there keeps every grant back.
        clock.time("suite_markers", || {
            mend_suite_markers(&w, &prepare, &mut suite_stuck);
        });
        // Needs only state.db as well (Issue 629): an answer's entry left answered with no key
        // pressed is reopened on the first tick that gets the write lock.
        if let Some(d) = &_door {
            clock.time("reopen", || {
                if let Err(e) = d.reopens.pass(&w) {
                    eprintln!("makibad: cannot reopen an answered prompt entry yet: {e}");
                }
            });
        }
        // Needs only state.db as well: the person is called without waiting for the base's records.
        clock.time("person_call", || {
            if let Err(e) = person_call.pass(&w) {
                eprintln!("makibad: the call to the person: {e}");
            }
        });
        // Issue 1197: what the subscription has handed over by now is taken before the subscription
        // is recorded and the monitor's pass, not one message per tick, so its records are written
        // on this tick. The batch ends at the first event received after it began: a subscription
        // that keeps sending cannot hold the tick here.
        // Issue 1223: the cutoff is taken under the stamp lock, with the batch's start: every event
        // stamped before it is taken in by this batch.
        let mut ended = None;
        let mut cutoff = SystemTime::now();
        clock.time("event", || {
            let began = {
                let (_lock, at) = stamps.next();
                cutoff = at;
                Instant::now()
            };
            for msg in rx.try_iter() {
                match msg {
                    Msg::Subscribed(Ok(())) => subscribed = true,
                    Msg::Subscribed(Err(e)) => {
                        ended = Some(e);
                        break;
                    }
                    Msg::Event(e, seen, received) => {
                        monitor.push(&w, e, seen);
                        if received > began {
                            break;
                        }
                    }
                }
            }
        });
        if let Some(e) = ended {
            return Err(e);
        }
        if subscribed && !started_recorded {
            clock.time("subscription", || {
                match w.transaction(|w| {
                    w.conn()
                        .execute(
                            "UPDATE dispatcher SET subscribed = 1, base_version = ?1 WHERE id = 1",
                            [&info.version],
                        )
                        .map_err(crate::db::Error::from)?;
                    event(w, "dispatcher_started", &info.name, &info.version)
                }) {
                    Ok(()) => {
                        started_recorded = true;
                        // Issue 1202: what the launches' terminals did before now is recorded by
                        // the start Resync, dated now; it is not charged to their clocks.
                        match verify::now_text(&w) {
                            Ok(at) => verify.subscribed_at(at),
                            Err(e) => eprintln!("makibad: verify: the subscription's time: {e}"),
                        }
                    }
                    Err(e) => eprintln!("makibad: cannot record the subscription: {e}"),
                }
            });
        }
        // Not before the subscription is recorded: the first Resync's records come after it.
        if started_recorded {
            clock.time("monitor", || {
                monitor.drain(&w);
                // Issue 1223: what is written by now, for verification's failing step.
                // A time that cannot be formatted keeps the last mark, which is not later; with
                // none yet, no launch is failed on its timeout.
                match monitor::time_text(&w, cutoff).and_then(|at| monitor.written_through(&w, &at))
                {
                    Some(at) => verify.written_through(at),
                    None => eprintln!("makibad: verify: what is written by now could not be read"),
                }
            });
        }
        // The rules and the delivery read what is committed: not before the first Resync is
        // reconciled. Order: recover, monitor, then anomalies and delivery.
        if monitor.reconciled() {
            // First: a close accepted while a pass of the last tick was mid-step is finished only
            // after that pass is (they share this thread), and before any pass starts more work.
            clock.time("close", || {
                if let Err(e) = close.pass(&w, &*events_base) {
                    eprintln!("makibad: close: {e}");
                }
            });
            // Issue 2051: before the push, so the list a job reads names every registered
            // repository that is not known to be public.
            clock.time("private_repos", || {
                let written = private_repos.pass(&w);
                prepare.private_strings_refreshed(written.clone());
                push.private_strings_refreshed(written);
            });
            clock.time("push", || {
                if let Err(e) = push.pass(&w) {
                    eprintln!("makibad: push: {e}");
                }
            });
            // Issue 431: the merge act, the only writer of its attempts' outcomes.
            clock.time("merge", || {
                if let Err(e) = merge.pass(&w) {
                    eprintln!("makibad: merge: {e}");
                }
            });
            clock.time("secretary_turns", || {
                if let Err(e) = secretary_turns.pass(&w) {
                    eprintln!("makibad: secretary turns: {e}");
                }
            });
            clock.time("anomalies", || {
                if let Err(e) = anomalies.pass(&w) {
                    eprintln!("makibad: anomaly pass failed: {e}");
                }
            });
            // Issue 1473: before the belt, which fills the slot such a stop frees.
            clock.time("auto_refused", || {
                if let Err(e) = auto_refused.pass(&w) {
                    eprintln!("makibad: auto refused: {e}");
                }
            });
            clock.time("hook_refused", || {
                if let Err(e) = hook_refused.pass(&w) {
                    eprintln!("makibad: hook refused: {e}");
                }
            });
            // Issue 2006: the stops of the check after a worker's calls, and their answers.
            clock.time("tracked_files", || {
                if let Err(e) = tracked_files.pass(&w) {
                    eprintln!("makibad: tracked files: {e}");
                }
            });
            // Before the dispatch pass: a task the belt puts in is taken on the same tick.
            clock.time("belt", || {
                if let Err(e) = belt.pass(&w) {
                    eprintln!("makibad: belt: {e}");
                }
            });
            clock.time("landing", || {
                if let Err(e) = landing.pass(&w) {
                    eprintln!("makibad: landing: {e}");
                }
            });
            // Right after the landing scan, whose tip it reads (Issue 2559).
            clock.time("main_checks", || {
                if let Err(e) = main_checks.pass(&w) {
                    eprintln!("makibad: the default branch's checks: {e}");
                }
            });
            clock.time("deps_fetch", || {
                if let Err(e) = deps.pass(&w) {
                    eprintln!("makibad: deps fetch: {e}");
                }
            });
            clock.time("crosscheck", || {
                if let Err(e) = crosscheck.pass(&w) {
                    eprintln!("makibad: crosscheck: {e}");
                }
            });
            // Issue 1792: the landing record of an approved skill candidate's pull request.
            clock.time("form_landed", || {
                if let Err(e) = form_landed::pass(&w) {
                    eprintln!("makibad: form landed: {e}");
                }
            });
            // Issue 621: the default branch's required checks against the expected set.
            clock.time("required_checks", || {
                if let Err(e) = required_checks.pass(&w) {
                    eprintln!("makibad: required checks: {e}");
                }
            });
            // Issue 735: the running build against the default branch.
            clock.time("behind", || {
                if let Err(e) = behind.pass(&w) {
                    eprintln!("makibad: build behind: {e}");
                }
            });
            clock.time("release", || {
                if let Err(e) = release.pass(&w) {
                    eprintln!("makibad: newest release: {e}");
                }
            });
            clock.time("dispatch", || {
                if let Err(e) = dispatch.pass(&w) {
                    eprintln!("makibad: dispatch: {e}");
                }
            });
            clock.time("prepare", || {
                if let Err(e) = prepare.pass(&w) {
                    eprintln!("makibad: prepare: {e}");
                }
            });
            clock.time("design_markers", || {
                if let Err(e) = prepare.design_markers(&w) {
                    eprintln!("makibad: design markers: {e}");
                }
            });
            // Issue 749: the full-suite grant handed to the first queued run once no run holds
            // it (a holder's close, a suite that ended); the write lock only while a run waits,
            // and only once the running suites were looked for (Issue 2795).
            clock.time("suite_hand_off", || {
                let waits = suite::queued(w.conn()).map(|q| !q.is_empty());
                let r = match waits {
                    Ok(true) => suite::Folders::read(w.conn())
                        .map(suite::Folders::look)
                        .map_err(Into::into)
                        .and_then(|look| w.transaction(|w| door::suite_hand_off(w, &look))),
                    Ok(false) => Ok(None),
                    Err(e) => Err(e.into()),
                };
                // Issue 1244: the handed run's marker once its hand-off is committed.
                let r = r.map(|handed| {
                    if let Some(task) = handed {
                        suite::markers_agree(&w, &task);
                    }
                });
                if let Err(e) = r {
                    eprintln!("makibad: suite hand-off: {e}");
                }
            });
            // No launch step runs until the start pass has looked for every launch's terminal.
            if !resumed {
                clock.time("resume", || match resume::pass(&w, &*events_base) {
                    Ok(done) => resumed = done,
                    Err(e) => eprintln!("makibad: resume: {e}"),
                });
            }
            if resumed {
                clock.time("launch", || {
                    if let Err(e) = launch.pass(&w, &*events_base) {
                        eprintln!("makibad: launch: {e}");
                    }
                });
                clock.time("curator", || {
                    if let Err(e) = curator.pass(&w, &*events_base) {
                        eprintln!("makibad: curator: {e}");
                    }
                });
                clock.time("secretary", || {
                    if let Err(e) = secretary.pass(&w, &*events_base) {
                        eprintln!("makibad: secretary: {e}");
                    }
                });
                // The dialogs before verification (Issue 333): after a stall of this loop a known
                // dialog on the screen is answered before its launch's time is looked at, and a
                // launch they move on is looked at on the same tick.
                clock.time("dialogs", || {
                    if let Err(e) = dialogs.pass(&w, &*events_base) {
                        eprintln!("makibad: dialogs: {e}");
                    }
                });
                clock.time("verify", || {
                    if let Err(e) = verify.pass(&w, &*events_base, dialogs.keyed(), tick) {
                        eprintln!("makibad: verify: {e}");
                    }
                });
                clock.time("prompts", || {
                    if let Err(e) = prompts.pass(&w, &*events_base) {
                        eprintln!("makibad: prompts: {e}");
                    }
                });
                // After the prompts: a prompt recorded on this tick keeps its terminal.
                clock.time("park", || {
                    if let Err(e) = park.pass(&w, &*events_base) {
                        eprintln!("makibad: park: {e}");
                    }
                });
                // After the park: a run it parked and whose terminal it ended is rebuilt.
                clock.time("rebuild", || {
                    if let Err(e) = rebuild.pass(&w, &*events_base) {
                        eprintln!("makibad: rebuild: {e}");
                    }
                });
            }
            clock.time("prwatch", || {
                if let Err(e) = prwatch.pass(&w) {
                    eprintln!("makibad: pr watch: {e}");
                }
            });
            clock.time("auto_merge", || {
                if let Err(e) = auto_merge.pass(&w) {
                    eprintln!("makibad: auto merge: {e}");
                }
            });
            clock.time("approved_steps", || {
                if let Err(e) = approved_steps.pass(&w) {
                    eprintln!("makibad: approved steps: {e}");
                }
            });
            clock.time("projects", || {
                if let Err(e) = projects.pass(&w) {
                    eprintln!("makibad: project: {e}");
                }
            });
            clock.time("words", || {
                if let Err(e) = translate.pass(&w) {
                    eprintln!("makibad: words: {e}");
                }
            });
            clock.time("usage", || {
                if let Err(e) = usage.run(&w) {
                    eprintln!("makibad: usage: {e}");
                }
            });
            clock.time("triage", || {
                if let Err(e) = triage.pass(&w) {
                    eprintln!("makibad: triage: {e}");
                }
            });
            // Issue 2176: the steps for the person's own shell that are done leave the person's
            // list; before the delivery, which takes their notices on the same tick.
            clock.time("shell_steps", || {
                if let Err(e) = shell_step::settle(&w) {
                    eprintln!("makibad: shell steps: {e}");
                }
            });
            clock.time("delivery", || {
                if let Err(e) = delivery.pass(&w) {
                    eprintln!("makibad: delivery: {e}");
                }
            });
            clock.time("wake", || {
                if let Err(e) = delivery.wake_pass(&w, &*events_base) {
                    eprintln!("makibad: wake: {e}");
                }
            });
        }
        // A refused heartbeat is said and tried again on the next tick: a lock must not end the watch.
        if Instant::now() >= next_beat {
            clock.time("heartbeat", || match w.unmarked(|| beat(&w)) {
                Ok(()) => next_beat = Instant::now() + HEARTBEAT,
                Err(e) => eprintln!("makibad: cannot write the heartbeat: {e}"),
            });
        }
        clock.finish(&w);
    }

    // Issue 1204: what the subscription has handed over is taken into the monitor's queue, bounded
    // as a tick's intake is (Issue 1197); then what the monitor holds is written, or recorded as
    // lost, before the stop is recorded. A subscription's answer met here changes nothing.
    let began = Instant::now();
    for msg in rx.try_iter() {
        if let Msg::Event(e, seen, received) = msg {
            monitor.push(&w, e, seen);
            if received > began {
                break;
            }
        }
    }
    monitor.stop(&w, started_recorded);
    // A stop: end the pollers (their `gh` children too), say so, leave no pid behind.
    person_call.stop(&w);
    drop(prwatch);
    // Issue 1786: its GitHub calls end before the stop is recorded.
    drop(approved_steps);
    drop(snapshots);
    drop(attachments);
    drop(triage);
    drop(translate);
    drop(belt);
    drop(landing);
    drop(main_checks);
    drop(required_checks);
    drop(release);
    drop(projects);
    event(&w, "dispatcher_stopped", &info.name, &info.version).map_err(|e| e.to_string())?;
    w.write(|| {
        w.conn()
            .execute("UPDATE dispatcher SET subscribed = 0 WHERE id = 1", [])
    })
    .map_err(|e| e.to_string())?;
    // Issue 1228: after `dispatcher_stopped`, so a `dispatcher_started` newer than it is the
    // restarted image's.
    // A restart accepted after the loop's last look, while a signal stopped it, is not carried out.
    if restart {
        restart_done(&w).map_err(|e| e.to_string())?;
    } else {
        restart_failed(&w).map_err(|e| e.to_string())?;
    }
    lock.set_len(0).map_err(|e| e.to_string())?;
    Ok(if restart {
        Stopped::Restart
    } else {
        Stopped::Signal
    })
}

#[cfg(test)]
mod state_dir_refusal_tests {
    use super::refusal_from;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    /// Issue 2432: a folder is judged by the path it resolves to, not only as it was written.
    #[test]
    fn a_relative_folder_is_judged_under_the_working_folder() {
        let odd = Path::new(OsStr::from_bytes(b"/work/odd-\xff-folder"));
        assert!(refusal_from(Path::new("state"), Some(odd)).is_some());
        assert!(refusal_from(Path::new("state"), Some(Path::new("/work/fine"))).is_none());
        assert!(refusal_from(Path::new("/abs/state"), Some(odd)).is_none());
        let bad = Path::new(OsStr::from_bytes(b"/abs/odd-\xff"));
        assert!(refusal_from(bad, Some(Path::new("/work/fine"))).is_some());
    }
}
