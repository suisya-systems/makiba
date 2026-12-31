//! `makiba hook tracked-files` (Issue 2006, layer 2, step S-27): the check after each worker call
//! of what it did to the files git tracks in its worktree.
//!
//! The text check (`hook worker-boundary`, `tracked_write`) refuses the Bash forms it can read
//! before they run. This hook compares the worktree after a call with the last accepted state E,
//! restores a tracked file a Bash call changed, and refuses the call; and it records, in
//! `certified`, the bytes a file tool's own input determines, which the push (`push_refusal` in
//! `crate::daemon::tracked_files`) lets leave the run. What git checks out of a commit is accepted
//! in the worktree, and judged at the push instead: the push is the boundary for content. Since
//! Issue 2364 it also removes a file new since E that no file tool wrote and no git step accepts,
//! and accepts what a kept patch put back forward only as a file tool's bytes. Since Issue 2365 a
//! new file a Bash call the person declared as a project's generator wrote (`MAKIBA_GENERATORS`,
//! its whole line byte for byte) is kept and certified instead, when no other Bash call may have
//! written it and E was complete when it was taken (`State::beside`).
//!
//! Its folder is `MAKIBA_TRACKED_DIR` (`<state>/git-hooks/tracked-files/<task>`, made by makibad,
//! outside the worker's write surface); the run's repository `MAKIBA_RUN_GIT` and its worktree
//! `MAKIBA_RUN_TREE` come with it from the launch settings. A document run carries
//! `MAKIBA_TRACKED=off`; any other launch without the three is refused (fail closed). In the folder:
//!
//! - `lock`: every invocation holds it for its whole read, compare, restore and record write;
//! - `state.json`: E, with `blobs/<raw id>` holding the bytes git's objects cannot give back;
//! - `inflight/` and `done/`: one record per call between its `PreToolUse` and the batch that
//!   judges it; a record older than `STALE_MS` is marked stale and no longer holds judging back;
//!   its `at_seq` and `posted_seq` order the records as the hook ran (Issue 2209: the wall clock
//!   can step back, so its times order nothing);
//! - `certified`: one line per byte string a file tool demonstrably wrote (`raw clean`, and for an
//!   Edit `raw clean source-raw source-clean`), appended only, read by the push;
//! - `stops/<stop id>.json`: one file per stop, written without the lock; while one stands every
//!   call but a blocked report is refused, and makibad asks the person (`daemon::tracked_files`);
//! - `undone/<undo id>.json`: Issue 2453, one file per call whose new files, made by Bash and only
//!   staged (no commit), the hook took out of the index as well as the worktree instead of
//!   stopping the run; makibad records it and tells the secretary, then removes it;
//! - `patched/<call>.json`: what the pre-hook of each patch call saw, by the patch (`keep_patched`),
//!   kept until the run's close, also through a relaunch, a rebuild and a no to a stop;
//! - `uses/<call>` and `refused/<call>`: one line per call the pre-hook was asked of under the id, and
//!   one per refusal, which says what was asked (`own_mark`), both kept until the run's close;
//! - `lost/<random>.json`: the list of the calls whose record went before their end was judged
//!   (`lose`). The judging counts each as one more command that vouches for nothing. It never keeps
//!   a file, finds a call or gives bytes back.
//!
//! Issue 2461: makibad's `place` (`daemon::place`) is the one writer here besides the hook: holding
//! the lock, it writes a posted Write record in `done/` of bytes the person approved with transfer
//! before it puts them at a tracked path (`placed`), so the next batch takes them as a Write's.
//!
//! Issue 2517: a call of Codex's `apply_patch` has one record per path its patch changes
//! (`<call>.<n>`, with the field `call`), registered, posted and replaced together. Its pre-hook
//! works out the bytes it leaves (`leaves`): they are certified when the call succeeded, it wrote
//! the path, the file holds them, and they differ from the bytes before it; an Update's or a Move's
//! with the file it started from as the source, as an Edit's. A patch is refused while another call
//! that changes one of its paths is in flight.
//!
//! Issues 2794 and 2536: an Edit's own bytes are the plain replacement or what Claude Code's Edit
//! was measured to leave (`edit_by_forms`), so such an Edit stays beside a Bash call. A file-tool
//! call that had another on the same file in flight (`beside`) certifies only its own bytes. A
//! refusal names every file-tool call on a path it puts back.
//!
//! Issue 2806: a file-tool call whose record went stale certifies only its own bytes too, since a
//! batch judged while it was in flight may have put its file back; its late post-hook says so. So
//! does a call ended by a post-hook with another input (`input`), which is another call's.
//!
//! Issue 2824: a record in flight stays until its call's post-hook, however old it is, since a call
//! still alive may still write: a later call beside it certifies only its own bytes, and says so.
//! The record of a call that never posts ends when makibad starts the run's next terminal, which it
//! does once the earlier one is ended (`calls_ended`), with a rebuild, or with the run. The person's
//! no to a stop ends no call: the records stay as `held` (`hold_over`).
//!
//! Issue 2846: E holds, for each folder git ignored whole, the ignore file whose rule hid it and
//! what that file was (`IgnoreFiles`). A new path under such a folder, shown because that file, one
//! HEAD does not hold, was taken away or changed, is left as it is and not read: it gets no
//! certificate, and the push refuses it. Only an ignore file among them is read, for what it was
//! when its own loss is judged later. This holds only for a batch that added nothing to git
//! (`added_nothing`); any other is judged as before. One in HEAD's tree, a nested repository and a
//! folder another source hid still stop the run too.
//!
//! Issue 2878: at a path a kept patch taken out with `git apply -R` names, only bytes a file tool
//! wrote, the index's or HEAD's, or those the reversal leaves are accepted: another call's write
//! beside it is put back. What it leaves is worked out (`reversed`) only for a line that is that one
//! step (`lone_reversal`), and only where the check knows what was there before.
//!
//! Issue 2956: a file-tool call that failed (`failed`, from its post-hook's event) vouches for
//! nothing where a command may have written too: what stands at its path is judged as if the call
//! had not been. A call that is refused at its own registration changes no earlier call's record.
//!
//! A Bash call that goes on in the background has a record of its own in `background/`, made at its
//! post-hook, which stays open until the command's end is seen: at a turn's end whose list of
//! background tasks no longer holds it (`turn_end`), or when makibad ends its terminal
//! (`calls_ended`). While one is open a file tool's call beside it certifies only its own bytes, and
//! a declared generator's new files are not kept; `rerun.json` holds the generators' lines, which
//! the agent is told to run again once every such command has ended.
//!
//! Choices of the build, inside the approved design: a forbidden path stops the run when its own
//! index or HEAD-tree entry changed during the batch (the change may have been staged or
//! committed), and is only restored otherwise; a post-hook with no record of the current
//! generation is judged as a call with no grant once no call is in flight, and certifies nothing.

use super::{Refusal, apply_patch};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The step every refusal here names.
const LINE: crate::lines::Id = crate::lines::S_27;

pub const STATE: &str = "state.json";
pub const BLOBS: &str = "blobs";
pub const INFLIGHT: &str = "inflight";
pub const DONE: &str = "done";
/// The folder of the records of the commands that go on in the background after their call's
/// post-hook, one per post-hook, each under a name of its own.
pub const BACKGROUND: &str = "background";
/// The folder of the list of the calls whose record went before their end was judged.
const LOST: &str = "lost";
/// The folder that holds, for each call id, one line per Bash or file-tool call the pre-hook was
/// asked of under it.
const USES: &str = "uses";
/// The record, `rerun.json`, of the generators' lines to run again once every background command
/// has ended, with how often the agent was told.
const RERUN: &str = "rerun";
/// How often a turn's end says one thing between two refusals that keep generators' lines.
const SAID_MOST: u64 = 2;
pub const STOPS: &str = "stops";
/// Issue 2453: the folder of the undo records makibad takes in.
pub const UNDONE: &str = "undone";
pub const CERTIFIED: &str = "certified";
/// Issue 2878: the folder `reversed` works in, gone after each use.
const REVERSAL: &str = "reversal";
pub const LOCK: &str = "lock";

/// Issue 2365: the launch settings' variable that carries the command lines the person declared as
/// the project's generators, a JSON array.
pub const GENERATORS: &str = "MAKIBA_GENERATORS";

/// The report tool, which passes a stop when it reports blocked.
const REPORT: &str = "mcp__makiba__report";

/// A record older than this no longer holds judging back.
const STALE_MS: u64 = 60_000;
/// Issue 2824: past this the record of a call that a mark says never ran is removed, and one whose
/// end was not seen no longer holds back makibad's `place`.
const DAY_MS: u64 = 86_400_000;
/// How long an invocation waits for the lock before it stops the run.
pub const LOCK_WAIT: Duration = Duration::from_secs(10);
/// Past this the watchdog writes a stop, before the frame's budget (`CHECK_BUDGET`, 20 s) refuses.
const WATCHDOG: Duration = Duration::from_secs(19);
/// How long one git may take.
const GIT_DEADLINE: Duration = Duration::from_secs(8);

/// The file tools, whose own input determines the bytes they write. Issue 2517: Codex's too.
const FILE_TOOLS: &[&str] = &[
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    apply_patch::TOOL,
];

/// git's subcommands a git-only line may run.
const GIT_ONLY: &[&str] = &[
    "merge",
    "cherry-pick",
    "checkout",
    "switch",
    "reset",
    "revert",
    "pull",
    "am",
    "rebase",
];

/// Where the hook works, from the launch settings.
pub struct Places {
    pub dir: PathBuf,
    pub git: PathBuf,
    pub tree: PathBuf,
}

/// Why a check fails: a refusal of the call, or a stop of the run.
enum Fail {
    Refuse(Refusal),
    Stop {
        cause: String,
        paths: Vec<String>,
        calls: Vec<String>,
        /// Issue 2794: what the refusal adds for the agent alone (`undone_words`); the stop's
        /// record, which the person's entry is made from, does not hold it.
        undone: String,
    },
}

impl Fail {
    fn stop(cause: String, paths: Vec<String>, calls: Vec<String>) -> Fail {
        Fail::Stop {
            cause,
            paths,
            calls,
            undone: String::new(),
        }
    }
}

impl From<String> for Fail {
    fn from(cause: String) -> Fail {
        Fail::stop(cause, Vec::new(), Vec::new())
    }
}

fn refusal(matched: &str, reason: impl Into<String>) -> Refusal {
    Refusal::new(LINE, matched.to_string(), reason)
}

/// Issue 2006: the check of the call `payload` describes, at its `PreToolUse`, `PostToolUse` or
/// `PostToolUseFailure`.
pub fn check(payload: &Value) -> Result<(), Refusal> {
    if std::env::var("MAKIBA_TRACKED").is_ok_and(|v| v == "off") {
        return Ok(());
    }
    let var = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| Path::new(v).is_absolute())
            .map(PathBuf::from)
    };
    let (Some(dir), Some(git), Some(tree)) = (
        var("MAKIBA_TRACKED_DIR"),
        var("MAKIBA_RUN_GIT"),
        var("MAKIBA_RUN_TREE"),
    ) else {
        return Err(refusal(
            "the hook's environment",
            "MAKIBA_TRACKED_DIR, MAKIBA_RUN_GIT and MAKIBA_RUN_TREE are not all set to absolute paths, so the check after the call cannot run; the launch settings set them",
        ));
    };
    let p = Places { dir, git, tree };
    let call = shown_call(payload);
    // The frame refuses past its budget; the watchdog first stops the run, so that a check that
    // never ended is not taken as a pass of what the call did.
    let ended = Arc::new(AtomicBool::new(false));
    {
        let (ended, dir, call) = (ended.clone(), p.dir.clone(), call.clone());
        std::thread::spawn(move || {
            std::thread::sleep(WATCHDOG);
            if !ended.load(Ordering::SeqCst) {
                let _ = write_stop(&dir, "the check took too long", &[], &[call]);
            }
        });
    }
    let verdict = run(&p, payload, &call);
    ended.store(true, Ordering::SeqCst);
    match verdict {
        Ok(()) => Ok(()),
        Err(Fail::Refuse(r)) => Err(r),
        Err(Fail::Stop {
            cause,
            paths,
            mut calls,
            undone,
        }) => {
            if calls.is_empty() {
                calls.push(call.clone());
            }
            let id = write_stop(&p.dir, &cause, &paths, &calls)
                .unwrap_or_else(|e| format!("(not written: {e})"));
            Err(refusal(
                &call,
                format!(
                    "the run is stopped ({cause}; stop {id}): makibad asks the person; until they answer, every call but a blocked report is refused, so report blocked and wait{undone}"
                ),
            ))
        }
    }
}

fn run(p: &Places, payload: &Value, call: &str) -> Result<(), Fail> {
    std::fs::create_dir_all(&p.dir).map_err(|e| format!("cannot make {}: {e}", p.dir.display()))?;
    if super::field(payload, "/hook_event_name") == "PreToolUse" {
        // Nothing has run yet, so a refusal is enough.
        note_use(p, payload).map_err(|e| Fail::Refuse(refusal(call, e)))?;
        USE_NOTED.store(true, Ordering::SeqCst);
    }
    let _lock = lock(&p.dir, LOCK_WAIT).map_err(Fail::from)?;
    match super::field(payload, "/hook_event_name").as_str() {
        "PreToolUse" => pre(p, payload, call),
        "PostToolUse" => post(p, payload, true),
        "PostToolUseFailure" => post(p, payload, false),
        other => Err(Fail::Refuse(refusal(
            call,
            format!("the hook event {other:?} is not one this hook checks"),
        ))),
    }
}

/// What a refusal shows of the call.
fn shown_call(payload: &Value) -> String {
    let tool = super::field(payload, "/tool_name");
    let what = match tool.as_str() {
        "Bash" => super::command(payload),
        "NotebookEdit" => super::field(payload, "/tool_input/notebook_path"),
        apply_patch::TOOL => apply_patch::targets(payload)
            .map(|ts| {
                let names: Vec<&str> = ts.iter().map(|t| t.name.as_str()).collect();
                names.join(", ")
            })
            .unwrap_or_default(),
        _ => super::field(payload, "/tool_input/file_path"),
    };
    if what.is_empty() {
        tool
    } else {
        format!("{tool}: {what}")
    }
}

// --- The lock ---------------------------------------------------------------------------------

/// The exclusive lock of a tracked-files folder, held until dropped.
pub struct Lock(#[allow(dead_code)] OwnedFd);

/// Takes the lock of `dir`, waiting at most `wait`.
pub fn lock(dir: &Path, wait: Duration) -> Result<Lock, String> {
    let path = c_path(&dir.join(LOCK))?;
    // SAFETY: a plain open of a path this function built.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600,
        )
    };
    if fd < 0 {
        return Err(format!(
            "cannot open the lock {}: {}",
            dir.join(LOCK).display(),
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `fd` was just opened and is owned here.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let until = Instant::now() + wait;
    loop {
        // SAFETY: a lock call on an fd owned here.
        if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock(fd));
        }
        if Instant::now() >= until {
            return Err(format!(
                "the tracked-files lock was not free within {} s",
                wait.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Issue 2312: the saved state of `dir` removed (`STATE`, `BLOBS`, `INFLIGHT`, `DONE`), so the
/// next call takes the worktree's state fresh, in a new generation; `CERTIFIED`, `STOPS` and
/// `PATCHED` stay.
/// The records of the background commands go too: the run's terminals are ended. The caller holds
/// the lock.
pub fn reset_state(dir: &Path) -> Result<(), String> {
    let gone = |r: std::io::Result<()>, what: &str| match r {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{what}: {e}")),
        _ => Ok(()),
    };
    gone(std::fs::remove_file(dir.join(STATE)), STATE)?;
    for sub in [BLOBS, INFLIGHT, DONE, BACKGROUND, LOST] {
        gone(std::fs::remove_dir_all(dir.join(sub)), sub)?;
    }
    gone(std::fs::remove_file(rerun_file(dir)), RERUN)
}

fn c_path(p: &Path) -> Result<CString, String> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| format!("{} holds a NUL", p.display()))
}

// --- Stops ------------------------------------------------------------------------------------

/// A random id of 128 bits, in hex.
pub fn random_id() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_err()
    {
        // No randomness: the time and the process, still unique enough for a file name.
        let n = now_ms();
        b[..8].copy_from_slice(&n.to_le_bytes());
        b[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Writes a stop of its own (a temporary name of its own, then renamed), without the lock; its id.
pub fn write_stop(
    dir: &Path,
    cause: &str,
    paths: &[String],
    calls: &[String],
) -> Result<String, String> {
    write_record(
        dir,
        STOPS,
        json!({"cause": cause, "paths": paths, "calls": calls}),
    )
}

/// Issue 2453: writes the record of an undo of new files a Bash call made and only staged, which
/// makibad takes in as the event `tracked_write_undone` and then removes; its id.
pub fn write_undone(dir: &Path, paths: &[String], calls: &[String]) -> Result<String, String> {
    write_record(dir, UNDONE, json!({"paths": paths, "calls": calls}))
}

/// Writes `body`, with an id and a time of its own, as `<sub>/<id>.json` (a temporary name of its
/// own, then renamed); its id.
fn write_record(dir: &Path, sub: &str, mut body: Value) -> Result<String, String> {
    let folder = dir.join(sub);
    std::fs::create_dir_all(&folder)
        .map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    let id = random_id();
    body["id"] = json!(id);
    body["at_ms"] = json!(now_ms());
    let tmp = folder.join(format!(".{id}.part"));
    std::fs::write(&tmp, body.to_string()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, folder.join(format!("{id}.json")))
        .map_err(|e| format!("cannot write {}/{id}.json: {e}", folder.display()))?;
    Ok(id)
}

/// Issue 2453: the undo records in `dir`: each file's id (its name) and its bytes, or the error
/// that kept them from being read.
pub fn undone(dir: &Path) -> Vec<(String, std::io::Result<Vec<u8>>)> {
    let mut out: Vec<(String, std::io::Result<Vec<u8>>)> = std::fs::read_dir(dir.join(UNDONE))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".json")?.to_string();
            if id.starts_with('.') {
                return None;
            }
            Some((id, std::fs::read(f.path())))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The stops standing in `dir`: each file's id (its name) and its record, `None` when it cannot
/// be read (it stands all the same).
pub fn stops(dir: &Path) -> Vec<(String, Option<Value>)> {
    let mut out: Vec<(String, Option<Value>)> = std::fs::read_dir(dir.join(STOPS))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".json")?.to_string();
            if id.starts_with('.') {
                return None;
            }
            let v = std::fs::read(f.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .filter(|v| v.is_object());
            Some((id, v))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// --- Certified content ------------------------------------------------------------------------

/// One line of `certified`: a byte string's two ids, and for an Edit its source's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cert {
    pub raw: String,
    pub clean: String,
    pub source: Option<(String, String)>,
}

/// The whole lines of `certified` (a torn last line is skipped).
pub fn certified(dir: &Path) -> Vec<Cert> {
    let text = std::fs::read_to_string(dir.join(CERTIFIED)).unwrap_or_default();
    let hex = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let whole = match text.rfind('\n') {
        Some(end) => &text[..end],
        None => "",
    };
    whole
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            match f.as_slice() {
                [r, c] if hex(r) && hex(c) => Some(Cert {
                    raw: r.to_string(),
                    clean: c.to_string(),
                    source: None,
                }),
                [r, c, sr, sc] if [r, c, sr, sc].iter().all(|x| hex(x)) => Some(Cert {
                    raw: r.to_string(),
                    clean: c.to_string(),
                    source: Some((sr.to_string(), sc.to_string())),
                }),
                _ => None,
            }
        })
        .collect()
}

/// The ids let through by `certs` beside `trusted` (blob ids of the trusted trees): every id of a
/// line with no source, and of a line whose source is let through, to a fixed point.
pub fn let_through(certs: &[Cert], trusted: &BTreeSet<String>) -> BTreeSet<String> {
    let mut ok = trusted.clone();
    loop {
        let before = ok.len();
        for c in certs {
            let through = match &c.source {
                None => true,
                Some((r, cl)) => ok.contains(r) || ok.contains(cl),
            };
            if through {
                ok.insert(c.raw.clone());
                ok.insert(c.clean.clone());
            }
        }
        if ok.len() == before {
            return ok;
        }
    }
}

fn append_cert(dir: &Path, c: &Cert) -> Result<(), String> {
    let line = match &c.source {
        None => format!("{} {}\n", c.raw, c.clean),
        Some((r, cl)) => format!("{} {} {r} {cl}\n", c.raw, c.clean),
    };
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(CERTIFIED))
        .map_err(|e| format!("cannot open certified: {e}"))?;
    f.write_all(line.as_bytes())
        .map_err(|e| format!("cannot append to certified: {e}"))
}

// --- git --------------------------------------------------------------------------------------

/// git's blob id of `bytes` (SHA-1 of the object header and the bytes).
pub fn blob_id(bytes: &[u8]) -> String {
    let mut data = format!("blob {}\0", bytes.len()).into_bytes();
    data.extend_from_slice(bytes);
    sha1(&data).iter().map(|b| format!("{b:02x}")).collect()
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// git on the run (`run_repo::git`): its exit code and output, within `GIT_DEADLINE`. `pure`
/// runs it with no configuration but the run's own (no conversion program can run, [r3-1]).
fn git(
    p: &Places,
    args: &[&str],
    stdin: Option<&[u8]>,
    pure: bool,
) -> Result<(i32, Vec<u8>), String> {
    let mut cmd = crate::daemon::run_repo::git(&p.git, &p.tree);
    cmd.args(args);
    if pure {
        // `hash-object --path` reads the attributes of a path relative to where git runs.
        cmd.current_dir(&p.tree);
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", "/nonexistent");
    }
    bounded(cmd, stdin)
}

/// `cmd`'s exit code and standard output, its process group ended past `GIT_DEADLINE`.
fn bounded(mut cmd: Command, stdin: Option<&[u8]>) -> Result<(i32, Vec<u8>), String> {
    cmd.process_group(0)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run git: {e}"))?;
    let group = -(child.id() as i32);
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }
    let mut out = child.stdout.take().expect("stdout is piped");
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        out.read_to_end(&mut v).map(|_| v)
    });
    let until = Instant::now() + GIT_DEADLINE;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                // SAFETY: a signal to the group of a child started here.
                unsafe { libc::kill(group, libc::SIGKILL) };
                std::thread::spawn(move || child.wait());
                return Err("git took too long".into());
            }
        }
    };
    let until = Instant::now() + Duration::from_millis(500);
    while !reader.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    if !reader.is_finished() {
        // SAFETY: as above.
        unsafe { libc::kill(group, libc::SIGKILL) };
        return Err("git's output was not closed".into());
    }
    let out = reader
        .join()
        .map_err(|_| "git's output could not be read".to_string())?
        .map_err(|e| format!("git's output: {e}"))?;
    Ok((status.code().unwrap_or(-1), out))
}

fn git_ok(p: &Places, args: &[&str]) -> Result<Vec<u8>, String> {
    match git(p, args, None, false)? {
        (0, out) => Ok(out),
        (code, _) => Err(format!("git {} exited {code}", args.join(" "))),
    }
}

/// A failure when the run's own configuration defines a filter, a program git would run.
fn no_filter(p: &Places) -> Result<(), String> {
    match git(p, &["config", "--get-regexp", "^filter\\."], None, true)? {
        (1, _) => Ok(()),
        (0, _) => {
            Err("the run's git configuration defines a filter, which the check would run".into())
        }
        (code, _) => Err(format!("git config exited {code}")),
    }
}

/// The id git's `add` would give `bytes` at `rel`, with only the run's own configuration
/// ([r3-1]); a filter in that configuration is a failure.
fn clean_id(p: &Places, rel: &str, bytes: &[u8]) -> Result<String, String> {
    no_filter(p)?;
    let path = format!("--path={rel}");
    match git(p, &["hash-object", &path, "--stdin"], Some(bytes), true)? {
        (0, out) => {
            let id = String::from_utf8_lossy(&out).trim().to_string();
            if id.len() == 40 {
                Ok(id)
            } else {
                Err(format!("git hash-object gave {id:?}"))
            }
        }
        (code, _) => Err(format!("git hash-object exited {code}")),
    }
}

/// The index: per path, its entries (mode, blob, stage).
type Index = BTreeMap<String, Vec<(String, String, u8)>>;

/// The index, and each of its names in git's own bytes (Issue 2867).
fn read_index(p: &Places) -> Result<(Index, BTreeSet<Vec<u8>>), String> {
    let out = git_ok(p, &["ls-files", "-s", "-z"])?;
    let mut idx = Index::new();
    let mut names = BTreeSet::new();
    for rec in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        if let Some(tab) = rec.iter().position(|b| *b == b'\t') {
            names.insert(rec[tab + 1..].to_vec());
        }
        let rec = String::from_utf8_lossy(rec);
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        let f: Vec<&str> = meta.split_whitespace().collect();
        if let [mode, blob, stage] = f.as_slice() {
            idx.entry(path.to_string()).or_default().push((
                mode.to_string(),
                blob.to_string(),
                stage.parse().unwrap_or(0),
            ));
        }
    }
    Ok((idx, names))
}

/// Issue 2867: whether the shown form of `name` may stand for another name too: it holds the
/// character a byte that is not UTF-8 is shown with. Any other name is its own shown form alone.
fn unclear(name: &[u8]) -> bool {
    String::from_utf8_lossy(name).contains(char::REPLACEMENT_CHARACTER)
}

/// What `read_others` tells.
struct Others {
    /// As shown.
    all: BTreeSet<String>,
    /// Those that are not UTF-8, as shown.
    odd: BTreeSet<String>,
    /// Issue 2867: the `unclear` ones, in git's own bytes.
    unclear: BTreeSet<Vec<u8>>,
}

/// Issue 2364: the files git does not track and does not ignore (the run's own excludes, which
/// hide the sandbox's stubs, included), as git lists them.
fn read_others(p: &Places) -> Result<Others, String> {
    let out = git_ok(p, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut others = Others {
        all: BTreeSet::new(),
        odd: BTreeSet::new(),
        unclear: BTreeSet::new(),
    };
    for name in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let shown = String::from_utf8_lossy(name).into_owned();
        // A name that is not UTF-8 cannot be probed or removed by its shown form.
        if std::str::from_utf8(name).is_err() {
            others.odd.insert(shown.clone());
        }
        if unclear(name) {
            others.unclear.insert(name.to_vec());
        }
        others.all.insert(shown);
    }
    Ok(others)
}

/// Issue 2364: the files git ignores, a folder it ignores whole as one entry ending in `/`, so
/// that what was there before a change of the ignore rules is not taken for a new file. Issue 2846:
/// with the folders among them whose rule git can be asked for (`askable`).
fn read_ignored(p: &Places) -> Result<(BTreeSet<String>, Vec<String>), String> {
    let out = git_ok(
        p,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
    )?;
    let names = || out.split(|b| *b == 0).filter(|r| !r.is_empty());
    let all = names().map(|r| String::from_utf8_lossy(r).into_owned());
    let folders = names().filter_map(askable).map(str::to_string);
    Ok((all.collect(), folders.collect()))
}

/// Issue 2846: the ignored folder `name` as git listed it, when its shown form stands for it alone:
/// not a file's name, nor one that is not UTF-8, nor one that holds the character such a name is
/// shown with, which another folder's shown form may equal. Nor one that begins with `:`, which
/// `git check-ignore` reads as a pathspec's magic; it refuses `--literal-pathspecs`.
fn askable(name: &[u8]) -> Option<&str> {
    std::str::from_utf8(name).ok().filter(|n| {
        n.ends_with('/') && !n.starts_with(':') && !n.contains(char::REPLACEMENT_CHARACTER)
    })
}

/// The name of the files that hold ignore rules in the worktree.
const IGNORE_FILE: &str = ".gitignore";

/// Whether `rel` is an ignore file's path in the worktree. Git names `info/exclude` and the
/// person's global file by an absolute path. HEAD may hold one by another name git reads as this
/// one where the filesystem takes both for one file.
fn is_ignore_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or_default();
    // Such a name differs by letter case or by characters the filesystem ignores, none of them
    // ASCII. No accented spelling is the name of an ignore file, which is all ASCII.
    let ascii: String = name.chars().filter(char::is_ascii).collect();
    !rel.starts_with('/') && ascii.eq_ignore_ascii_case(IGNORE_FILE)
}

/// Issue 2846: per folder of `folders`, the ignore file of the worktree whose rule hides it, as
/// git's own precedence decides. A folder another source hides is not in it, nor is any when git
/// cannot tell.
fn rule_files(p: &Places, folders: &[String]) -> BTreeMap<String, String> {
    if folders.is_empty() {
        return BTreeMap::new();
    }
    let mut input = Vec::new();
    for f in folders {
        input.extend_from_slice(f.as_bytes());
        input.push(0);
    }
    let args = ["check-ignore", "-v", "-z", "--stdin"];
    let Ok((0, out)) = git(p, &args, Some(&input), false) else {
        return BTreeMap::new();
    };
    // Four fields a folder: the source, its line, the pattern, the folder.
    let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    fields
        .chunks_exact(4)
        .filter_map(|f| {
            let source = std::str::from_utf8(f[0]).ok()?;
            let folder = std::str::from_utf8(f[3]).ok()?;
            is_ignore_file(source).then(|| (folder.to_string(), source.to_string()))
        })
        .collect()
}

/// Issue 2846: the ignore files of the worktree at a state, by which a later batch tells whose
/// loss showed a folder's files.
#[derive(Clone)]
struct IgnoreFiles {
    /// `rule_files` of the folders git ignored whole.
    rules: BTreeMap<String, String>,
    /// The ignore files in the tree of the state's HEAD.
    committed: BTreeSet<String>,
    /// What each file named above was; one that could not be read is not in it. An ignore file is
    /// read for this, one just shown under a folder too, as git reads it for its rules.
    was: BTreeMap<String, Info>,
}

impl IgnoreFiles {
    /// Those of now, `head` being HEAD's commit; `None` when its tree cannot be read.
    fn take(
        p: &Places,
        root: &Dir,
        prev: Option<&State>,
        head: &Option<String>,
        folders: &[String],
    ) -> Option<IgnoreFiles> {
        let before = prev.and_then(|s| s.ignore_files.as_ref());
        let committed = match (prev, before, head) {
            (Some(s), Some(b), _) if s.head == *head => b.committed.clone(),
            (.., Some(h)) => tree_of(p, h)
                .ok()?
                .into_keys()
                .filter(|rel| is_ignore_file(rel))
                .collect(),
            (.., None) => BTreeSet::new(),
        };
        let rules = rule_files(p, folders);
        let was = rules
            .values()
            .chain(committed.iter())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|rel| {
                let prev = before.and_then(|b| b.was.get(rel));
                Some((rel.clone(), probe(root, rel, prev).ok()?.0))
            })
            .collect();
        Some(IgnoreFiles {
            rules,
            committed,
            was,
        })
    }

    /// The folders whose files are shown now by the loss or change of the ignore file that hid
    /// them, one HEAD did not hold. None once an ignore file HEAD held is not what it was, or
    /// cannot be told to be: it may have shown any of them.
    fn lost(&self, root: &Dir) -> BTreeSet<String> {
        let kept = |rel: &String| -> Option<bool> {
            let was = self.was.get(rel)?;
            Some(probe(root, rel, Some(was)).ok()?.0.same(was))
        };
        if self.committed.iter().any(|rel| kept(rel) != Some(true)) {
            return BTreeSet::new();
        }
        // Each file is looked at once, however many folders it hid.
        let gone: BTreeSet<&String> = self
            .rules
            .values()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|rel| !self.committed.contains(*rel) && kept(rel) == Some(false))
            .collect();
        self.rules
            .iter()
            .filter(|(_, rel)| gone.contains(rel))
            .map(|(folder, _)| folder.clone())
            .collect()
    }

    fn json(&self) -> Value {
        let was: serde_json::Map<String, Value> = self
            .was
            .iter()
            .map(|(rel, i)| (rel.clone(), i.json()))
            .collect();
        json!({"rules": self.rules, "committed": self.committed, "was": was})
    }

    /// `None` for a state an older binary saved.
    fn from_json(v: &Value) -> Option<IgnoreFiles> {
        Some(IgnoreFiles {
            rules: v["rules"]
                .as_object()?
                .iter()
                .filter_map(|(folder, rel)| Some((folder.clone(), rel.as_str()?.to_string())))
                .collect(),
            committed: strings(&v["committed"])?,
            was: v["was"]
                .as_object()?
                .iter()
                .map(|(rel, i)| (rel.clone(), Info::from_json(i)))
                .collect(),
        })
    }
}

/// A saved list of strings, `None` when the state holds none.
fn strings(v: &Value) -> Option<BTreeSet<String>> {
    v.as_array().map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

/// The commit HEAD names, if any.
fn read_head(p: &Places) -> Result<Option<String>, String> {
    match git(
        p,
        &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
        None,
        false,
    )? {
        (0, out) => Ok(Some(String::from_utf8_lossy(&out).trim().to_string())),
        _ => Ok(None),
    }
}

/// Issue 2846: what the index and the local branches hold, a line for each thing, so that anything
/// brought into git is a line that was not there: HEAD's commit and branch, each local branch with
/// its commit, and each index entry twice, as the index lists it and as staged content. Only the
/// second tells a staged empty file from one marked with `git add -N`, which has no line there. A
/// line is git's own bytes, escaped, so that two names never give one line. `None` when git cannot
/// tell.
fn read_in_git(p: &Places) -> Option<BTreeSet<String>> {
    let mut lines = BTreeSet::new();
    let mut add = |what: &str, bytes: &[u8]| {
        lines.insert(format!("{what} {}", bytes.escape_ascii()));
    };
    add("commit", read_head(p).ok()??.as_bytes());
    match git(p, &["symbolic-ref", "-q", "HEAD"], None, false).ok()? {
        (0, out) => add("on", &out),
        (1, _) => add("detached", b""),
        _ => return None,
    }
    let refs = [
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "refs/heads",
    ];
    let refs = git_ok(p, &refs).ok()?;
    for line in refs.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        add("branch", line);
    }
    let index = git_ok(p, &["ls-files", "-s", "-z"]).ok()?;
    for rec in index.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        add("entry", rec);
    }
    // Against the empty tree and not HEAD, where an entry equal to HEAD's would have no line.
    let nothing = match git(p, &["hash-object", "-t", "tree", "--stdin"], None, false).ok()? {
        (0, out) => String::from_utf8(out).ok()?,
        _ => return None,
    };
    let staged = [
        "diff-index",
        "--cached",
        "--ita-invisible-in-index",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "-z",
        nothing.trim(),
    ];
    let staged = git_ok(p, &staged).ok()?;
    let fields: Vec<&[u8]> = staged.split(|b| *b == 0).collect();
    // Two fields an entry: `:<old mode> <new mode> <old id> <new id> <status>`, and the path.
    for f in fields.chunks_exact(2) {
        add("staged", &[f[0], b"\t", f[1]].concat());
    }
    Some(lines)
}

/// path -> (mode, blob) of every blob of `commit`'s tree.
fn tree_of(p: &Places, commit: &str) -> Result<BTreeMap<String, (String, String)>, String> {
    let out = git_ok(p, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let mut t = BTreeMap::new();
    for rec in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rec = String::from_utf8_lossy(rec);
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        let f: Vec<&str> = meta.split_whitespace().collect();
        if let [mode, _, blob] = f.as_slice() {
            t.insert(path.to_string(), (mode.to_string(), blob.to_string()));
        }
    }
    Ok(t)
}

/// Issue 2867: the names in `commit`'s tree, in git's own bytes.
fn tree_names(p: &Places, commit: &str) -> Result<Vec<Vec<u8>>, String> {
    let args = ["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit];
    let out = git_ok(p, &args)?;
    let names = out.split(|b| *b == 0).filter(|r| !r.is_empty());
    Ok(names.map(<[u8]>::to_vec).collect())
}

// --- Files in the worktree --------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Exec,
    Link,
    Absent,
    Other,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Exec => "exec",
            Kind::Link => "link",
            Kind::Absent => "absent",
            Kind::Other => "other",
        }
    }
    fn from(s: &str) -> Kind {
        match s {
            "file" => Kind::File,
            "exec" => Kind::Exec,
            "link" => Kind::Link,
            "absent" => Kind::Absent,
            _ => Kind::Other,
        }
    }
    /// git's mode of the kind.
    fn mode(self) -> &'static str {
        match self {
            Kind::File => "100644",
            Kind::Exec => "100755",
            Kind::Link => "120000",
            _ => "",
        }
    }
}

/// A tracked path as found: its kind, the raw-blob id of its bytes (a link's target), and the
/// lstat tuple that lets an unchanged file skip hashing.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Info {
    kind: Kind,
    raw: Option<String>,
    tuple: Option<[i64; 6]>,
}

impl Info {
    fn absent() -> Info {
        Info {
            kind: Kind::Absent,
            raw: None,
            tuple: None,
        }
    }
    fn same(&self, o: &Info) -> bool {
        self.kind == o.kind && self.raw == o.raw
    }
    fn json(&self) -> Value {
        json!({"kind": self.kind.name(), "raw": self.raw, "tuple": self.tuple})
    }
    fn from_json(v: &Value) -> Info {
        let tuple = v["tuple"].as_array().and_then(|a| {
            let n: Vec<i64> = a.iter().filter_map(Value::as_i64).collect();
            <[i64; 6]>::try_from(n).ok()
        });
        Info {
            kind: Kind::from(v["kind"].as_str().unwrap_or("")),
            raw: v["raw"].as_str().map(str::to_string),
            tuple,
        }
    }
}

/// An open folder, walked from the worktree without following a link at any component.
struct Dir(OwnedFd);

impl Dir {
    fn open_root(tree: &Path) -> Result<Dir, String> {
        let c = c_path(tree)?;
        // SAFETY: a plain open of a path built here.
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!(
                "cannot open the worktree {}: {}",
                tree.display(),
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: just opened, owned here.
        Ok(Dir(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// The folder `name` under this one, never through a link: `Err(errno)` when it is missing
    /// or not a folder.
    fn sub(&self, name: &[u8]) -> Result<Dir, i32> {
        let c = CString::new(name).map_err(|_| libc::EINVAL)?;
        // SAFETY: openat on an fd owned here, with a name built here.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO));
        }
        // SAFETY: just opened, owned here.
        Ok(Dir(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn stat(&self, name: &CString) -> Result<libc::stat, i32> {
        // SAFETY: a zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstatat on an fd owned here.
        let rc = unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO));
        }
        Ok(st)
    }
}

/// The parent folder of `rel` and its last name: `Ok(None)` when a component is missing,
/// `Err(true)` when one is not a folder (a link included), `Err(false)` on another error.
fn parent_of(root: &Dir, rel: &str) -> Result<Option<(Dir, CString)>, bool> {
    let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let Some((last, dirs)) = parts.split_last() else {
        return Err(false);
    };
    if parts.iter().any(|s| *s == "." || *s == "..") {
        return Err(true);
    }
    let mut cur = root.sub(b".").map_err(|_| false)?;
    for d in dirs {
        cur = match cur.sub(d.as_bytes()) {
            Ok(x) => x,
            Err(libc::ENOENT) => return Ok(None),
            Err(libc::ENOTDIR) | Err(libc::ELOOP) => return Err(true),
            Err(_) => return Err(false),
        };
    }
    let name = CString::new(last.as_bytes()).map_err(|_| false)?;
    Ok(Some((cur, name)))
}

/// What is at `rel` now, and its bytes when it is a regular file or a link (read only when
/// `want` or the tuple differs from `prev`'s).
fn probe(root: &Dir, rel: &str, prev: Option<&Info>) -> Result<(Info, Option<Vec<u8>>), String> {
    let (dir, name) = match parent_of(root, rel) {
        Ok(Some(x)) => x,
        Ok(None) => return Ok((Info::absent(), None)),
        Err(true) => {
            return Ok((
                Info {
                    kind: Kind::Other,
                    raw: None,
                    tuple: None,
                },
                None,
            ));
        }
        Err(false) => return Err(format!("cannot read the folders of {rel}")),
    };
    let st = match dir.stat(&name) {
        Ok(st) => st,
        Err(libc::ENOENT) => return Ok((Info::absent(), None)),
        Err(e) => return Err(format!("cannot read {rel}: errno {e}")),
    };
    let tuple = [
        st.st_dev as i64,
        st.st_ino as i64,
        st.st_size,
        st.st_mtime * 1_000_000_000 + st.st_mtime_nsec,
        st.st_ctime * 1_000_000_000 + st.st_ctime_nsec,
        st.st_mode as i64,
    ];
    let fmt = st.st_mode & libc::S_IFMT;
    let kind = match fmt {
        libc::S_IFREG if st.st_mode & 0o100 != 0 => Kind::Exec,
        libc::S_IFREG => Kind::File,
        libc::S_IFLNK => Kind::Link,
        _ => Kind::Other,
    };
    if kind == Kind::Other {
        return Ok((
            Info {
                kind,
                raw: None,
                tuple: Some(tuple),
            },
            None,
        ));
    }
    // A file changed in the last two seconds is read again: a coarse clock can give a rewrite of
    // the same size the same times.
    let settled = (now_ms() as i64) / 1000 - st.st_mtime.max(st.st_ctime) > 2;
    if let Some(prev) = prev
        && settled
        && prev.kind == kind
        && prev.tuple == Some(tuple)
        && prev.raw.is_some()
    {
        return Ok((prev.clone(), None));
    }
    let bytes = if kind == Kind::Link {
        let mut buf = vec![0u8; 4096];
        // SAFETY: readlinkat into a buffer of the length given.
        let n = unsafe {
            libc::readlinkat(
                dir.0.as_raw_fd(),
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(format!("cannot read the link {rel}"));
        }
        buf.truncate(n as usize);
        buf
    } else {
        read_regular(&dir, &name).map_err(|e| format!("cannot read {rel}: {e}"))?
    };
    Ok((
        Info {
            kind,
            raw: Some(blob_id(&bytes)),
            tuple: Some(tuple),
        },
        Some(bytes),
    ))
}

/// The bytes of the regular file `name` in `dir`, opened without following a link and without
/// blocking on a FIFO, checked regular again once open.
fn read_regular(dir: &Dir, name: &CString) -> Result<Vec<u8>, String> {
    // SAFETY: openat on an fd owned here.
    let fd = unsafe {
        libc::openat(
            dir.0.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: just opened, owned here.
    let mut f = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let regular = f.metadata().map(|m| m.is_file()).unwrap_or(false);
    if !regular {
        return Err("not a regular file".into());
    }
    let mut v = Vec::new();
    f.read_to_end(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

/// The bytes of a regular file at `rel` now, with its kind, or `None` when it is not one.
fn regular_bytes(p: &Places, rel: &str) -> Result<Option<(Kind, Vec<u8>)>, String> {
    let root = Dir::open_root(&p.tree)?;
    let (info, bytes) = probe(&root, rel, None)?;
    Ok(match (info.kind, bytes) {
        (Kind::File | Kind::Exec, Some(b)) => Some((info.kind, b)),
        _ => None,
    })
}

// --- The state E ------------------------------------------------------------------------------

struct State {
    generation: String,
    head: Option<String>,
    index: Index,
    files: BTreeMap<String, Info>,
    keep_missing: bool,
    /// Issue 2343: the paths of `files` that git did not track when a file tool wrote them, kept
    /// until the file is gone and not in the index.
    added: BTreeSet<String>,
    /// Issue 2364: the files git neither tracked nor ignored at this state; `None` in a state an
    /// older binary saved, whose next batch only records them.
    others: Option<BTreeSet<String>>,
    /// Issue 2364: the files and whole folders git ignored at this state (`read_ignored`); `None`
    /// as `others`.
    ignored: Option<BTreeSet<String>>,
    /// Issue 2846: whose rules hid the folders of `ignored`; `None` in a state an older binary
    /// saved, or when HEAD's tree could not be read.
    ignore_files: Option<IgnoreFiles>,
    /// Issue 2846: `read_in_git` at this state; `None` in a state an older binary saved, or when git
    /// could not tell.
    in_git: Option<BTreeSet<String>>,
    /// Issue 2364: the names of `others` that are not UTF-8, as shown there; not saved.
    odd: BTreeSet<String>,
    /// Issue 2867: the `unclear` names git listed at this state, tracked or not, each its own
    /// bytes, escaped; empty in a state an older binary saved.
    unclear: BTreeSet<String>,
    /// Issue 2867: the untracked ones of `unclear`, in git's own bytes; not saved.
    unclear_others: BTreeSet<Vec<u8>>,
    /// Issue 2867: the names of `index`, in git's own bytes; not saved.
    index_names: BTreeSet<Vec<u8>>,
    /// Whether this state was complete when it was taken: the names of the run's processes that were
    /// there (`beside`), none when it was. `None` when that is not known, as in a state an older
    /// binary saved.
    beside: Option<Vec<String>>,
}

/// The names of the run's processes now, for `State::beside`: `None` where the system cannot tell,
/// or where the project declares no generator, whose files alone it is read for.
fn beside(p: &Places) -> Option<Vec<String>> {
    generators().filter(|declared| !declared.is_empty())?;
    let found = crate::base::process::in_boundary(&p.tree, &p.git, &p.dir).ok()?;
    let names: BTreeSet<String> = found.into_iter().map(|(_, name)| name).collect();
    Some(names.into_iter().collect())
}

impl State {
    fn load(dir: &Path) -> Result<Option<State>, String> {
        let raw = match std::fs::read(dir.join(STATE)) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read {STATE}: {e}")),
        };
        let v: Value =
            serde_json::from_slice(&raw).map_err(|e| format!("{STATE} cannot be read: {e}"))?;
        let mut index = Index::new();
        for e in v["index"].as_array().into_iter().flatten() {
            index
                .entry(e[0].as_str().unwrap_or("").to_string())
                .or_default()
                .push((
                    e[1].as_str().unwrap_or("").to_string(),
                    e[2].as_str().unwrap_or("").to_string(),
                    e[3].as_u64().unwrap_or(0) as u8,
                ));
        }
        let files = v["files"]
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(k, i)| (k.clone(), Info::from_json(i)))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(State {
            generation: v["gen"].as_str().unwrap_or("").to_string(),
            head: v["head"].as_str().map(str::to_string),
            index,
            files,
            keep_missing: v["keep_missing"].as_bool().unwrap_or(false),
            added: v["added"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            others: strings(&v["others"]),
            ignored: strings(&v["ignored"]),
            ignore_files: IgnoreFiles::from_json(&v["ignore_files"]),
            in_git: strings(&v["in_git"]),
            odd: BTreeSet::new(),
            unclear: strings(&v["unclear"]).unwrap_or_default(),
            unclear_others: BTreeSet::new(),
            index_names: BTreeSet::new(),
            // Anything but a list of names is not known.
            beside: serde_json::from_value(v["beside"].clone()).ok(),
        }))
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        let index: Vec<Value> = self
            .index
            .iter()
            .flat_map(|(p, es)| es.iter().map(move |(m, b, s)| json!([p, m, b, s])))
            .collect();
        let files: serde_json::Map<String, Value> = self
            .files
            .iter()
            .map(|(k, i)| (k.clone(), i.json()))
            .collect();
        let v = json!({
            "gen": self.generation, "head": self.head, "index": index, "files": files,
            "keep_missing": self.keep_missing, "added": self.added, "others": self.others,
            "ignored": self.ignored,
            "ignore_files": self.ignore_files.as_ref().map(IgnoreFiles::json),
            "in_git": self.in_git, "unclear": self.unclear, "beside": self.beside,
        });
        let part = dir.join(format!("{STATE}.part"));
        std::fs::write(&part, v.to_string()).map_err(|e| format!("{}: {e}", part.display()))?;
        std::fs::rename(&part, dir.join(STATE)).map_err(|e| format!("cannot write {STATE}: {e}"))
    }

    /// The state now, hashing only what changed since `prev`; the bytes of each file whose raw
    /// id is not its index blob are kept in `blobs/`, so that they can be restored.
    fn take(
        p: &Places,
        prev: Option<&State>,
        generation: &str,
        also: &[String],
    ) -> Result<State, String> {
        State::take_beside(p, prev, generation, also, || beside(p))
    }

    /// `take`, with what answers `beside`: asked once, before anything else is read.
    fn take_beside(
        p: &Places,
        prev: Option<&State>,
        generation: &str,
        also: &[String],
        beside: impl FnOnce() -> Option<Vec<String>>,
    ) -> Result<State, String> {
        let beside = beside();
        let head = read_head(p)?;
        let (index, index_names) = read_index(p)?;
        let others = read_others(p)?;
        let unclear = index_names
            .iter()
            .filter(|n| unclear(n))
            .chain(&others.unclear)
            .map(|n| n.escape_ascii().to_string())
            .collect();
        let (ignored, folders) = read_ignored(p)?;
        let root = Dir::open_root(&p.tree)?;
        let ignore_files = IgnoreFiles::take(p, &root, prev, &head, &folders);
        let mut files = BTreeMap::new();
        let mut paths: BTreeSet<String> = index
            .iter()
            .filter(|(_, es)| es.iter().all(|(m, ..)| m != "160000"))
            .map(|(k, _)| k.clone())
            .collect();
        paths.extend(also.iter().cloned());
        for rel in paths {
            let before = prev.and_then(|s| s.files.get(&rel));
            let (info, bytes) = probe(&root, &rel, before)?;
            if let (Some(raw), Some(bytes)) = (&info.raw, &bytes) {
                let staged = index
                    .get(&rel)
                    .is_some_and(|es| es.iter().any(|(_, b, s)| *s == 0 && b == raw));
                if !staged {
                    keep_blob(&p.dir, raw, bytes)?;
                }
            }
            files.insert(rel, info);
        }
        let keep_missing =
            std::fs::symlink_metadata(p.tree.join(super::tracked_write::KEEP)).is_err();
        Ok(State {
            generation: generation.to_string(),
            head,
            index,
            files,
            keep_missing,
            added: BTreeSet::new(),
            others: Some(others.all),
            ignored: Some(ignored),
            ignore_files,
            in_git: read_in_git(p),
            odd: others.odd,
            unclear,
            unclear_others: others.unclear,
            index_names,
            beside,
        })
    }

    /// Issue 2343: `added` kept as this state's own, less each path now gone from the disk and
    /// not in the index, which also leaves `files`: a later Bash call that makes it again is a
    /// new file, as before a file tool wrote it.
    fn keep_added(&mut self, added: &BTreeSet<String>) {
        self.added = added
            .iter()
            .filter(|rel| {
                let gone = !self.index.contains_key(*rel)
                    && self.files.get(*rel).is_none_or(|i| i.kind == Kind::Absent);
                if gone {
                    self.files.remove(*rel);
                }
                !gone
            })
            .cloned()
            .collect();
    }
}

/// Issue 2343: E's `added` with the paths the batch's file-tool calls left a file at that git
/// did not track: not in E or its index, not the keep folder or under it, under no gitlink, and
/// not ignored by git. When git cannot tell what it ignores, none is added: the push still judges
/// their bytes, as it did before.
fn added_paths(p: &Places, e: &State, last: &BTreeMap<String, &Rec>) -> BTreeSet<String> {
    let keep = super::tracked_write::KEEP;
    let gitlinks: Vec<&String> = e
        .index
        .iter()
        .filter(|(_, es)| es.iter().any(|(m, ..)| m == "160000"))
        .map(|(k, _)| k)
        .collect();
    let new: Vec<&String> = last
        .iter()
        .filter(|(_, r)| r.v["after"].is_string())
        .map(|(rel, _)| rel)
        .filter(|rel| !e.files.contains_key(*rel) && !e.index.contains_key(*rel))
        .filter(|rel| rel.split('/').next() != Some(keep))
        .filter(|rel| {
            !gitlinks.iter().any(|g| {
                rel.strip_prefix(g.as_str())
                    .is_some_and(|r| r.starts_with('/'))
            })
        })
        .collect();
    let mut out = e.added.clone();
    if new.is_empty() {
        return out;
    }
    let mut input = Vec::new();
    for rel in &new {
        input.extend_from_slice(rel.as_bytes());
        input.push(0);
    }
    let ignored: BTreeSet<Vec<u8>> =
        match git(p, &["check-ignore", "-z", "--stdin"], Some(&input), false) {
            Ok((0, listed)) => listed
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(<[u8]>::to_vec)
                .collect(),
            Ok((1, _)) => BTreeSet::new(),
            _ => return out,
        };
    out.extend(
        new.into_iter()
            .filter(|rel| !ignored.contains(rel.as_bytes()))
            .cloned(),
    );
    out
}

fn keep_blob(dir: &Path, raw: &str, bytes: &[u8]) -> Result<(), String> {
    let blobs = dir.join(BLOBS);
    let path = blobs.join(raw);
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&blobs).map_err(|e| format!("cannot make {BLOBS}: {e}"))?;
    let part = blobs.join(format!(".{raw}.part"));
    std::fs::write(&part, bytes).map_err(|e| format!("cannot keep a copy: {e}"))?;
    std::fs::rename(&part, &path).map_err(|e| format!("cannot keep a copy: {e}"))
}

/// The bytes whose raw id is `raw`: the kept copy, else git's object; checked against the id.
fn bytes_of(p: &Places, raw: &str) -> Result<Vec<u8>, String> {
    let bytes = match std::fs::read(p.dir.join(BLOBS).join(raw)) {
        Ok(b) => b,
        Err(_) => git_ok(p, &["cat-file", "blob", raw])?,
    };
    if blob_id(&bytes) != raw {
        return Err(format!("the bytes kept for {raw} do not match it"));
    }
    Ok(bytes)
}

// --- Records ----------------------------------------------------------------------------------

/// One call's record, in `inflight/` or `done/`.
#[derive(Clone)]
struct Rec {
    name: String,
    v: Value,
}

impl Rec {
    fn s(&self, k: &str) -> &str {
        self.v[k].as_str().unwrap_or("")
    }
    fn b(&self, k: &str) -> bool {
        self.v[k].as_bool().unwrap_or(false)
    }
    fn tool(&self) -> &str {
        self.s("tool")
    }
    /// Issue 2517: the call the record is of (`rec_name` of its id): the field `call` where a call
    /// has several records, else the record's own name.
    fn call(&self) -> &str {
        match self.s("call") {
            "" => &self.name,
            call => call,
        }
    }
    fn is_file_tool(&self) -> bool {
        FILE_TOOLS.contains(&self.tool())
    }
    /// Whether the call is on a file of `touches`: paths, and inodes, which hard links share.
    fn on_file(&self, touches: &[String]) -> bool {
        touches.iter().any(|t| t == self.s("file"))
            || self.v["touches"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| touches.iter().any(|t| x == t)))
    }
    /// Issue 2824: `on_file`, or the file the call's path leads to now is one of `touches`: it may
    /// have been put there after the call began.
    fn on_file_now(&self, p: &Places, touches: &[String]) -> bool {
        self.on_file(touches) || inode_of(p, self.s("file")).is_some_and(|i| touches.contains(&i))
    }
    /// Whether the call began more than `ms` before `now`.
    fn older(&self, now: u64, ms: u64) -> bool {
        now.saturating_sub(self.v["at_ms"].as_u64().unwrap_or(0)) > ms
    }
    /// Issue 2794: how a refusal names a file-tool call, or a Bash call by its first line.
    fn shown(&self) -> String {
        if self.tool() == "Bash" {
            return format!(
                "Bash: {:?}",
                first_line(&json!({"content": self.s("command")}))
            );
        }
        let of = format!("{} of {}", self.tool(), self.s("file"));
        match self.s("what") {
            "" => of,
            what => format!("{of}: {what:?}"),
        }
    }
    /// Issue 2209: when the call was registered, in the order the hook ran.
    fn at_order(&self) -> Option<(u64, u64)> {
        order(&self.v, "at_seq", "at_ms")
    }
    /// Issue 2209: when the call was posted, in the order the hook ran; `None` when it was not.
    fn posted_order(&self) -> Option<(u64, u64)> {
        order(&self.v, "posted_seq", "posted_ms")
    }
}

/// Issue 2209: a record's place in the order the hook ran, `(seq, ms)`, `None` when it has
/// neither. The wall clock can step back, so among records of this hook the counter decides
/// (each value is given once); a record with no counter, written before the counter was, sorts
/// before every record with one, which is when it was written, and among such records its ms.
fn order(v: &Value, seq: &str, ms: &str) -> Option<(u64, u64)> {
    let (s, m) = (v[seq].as_u64(), v[ms].as_u64());
    if s.is_none() && m.is_none() {
        return None;
    }
    Some((s.unwrap_or(0), m.unwrap_or(0)))
}

/// Issue 2209: the next value of the call order, one more than any record in `inflight/` or
/// `done/` holds. Only `pre` and `post` take one, and they hold the lock, so the values grow in the
/// order they ran; only records that are there together are ever compared, so a value need not
/// outlive the records that hold it.
fn next_seq(dir: &Path) -> u64 {
    [INFLIGHT, DONE]
        .iter()
        .flat_map(|sub| read_recs(dir, sub))
        .flat_map(|r| [r.v["at_seq"].as_u64(), r.v["posted_seq"].as_u64()])
        .flatten()
        .max()
        .unwrap_or(0)
        + 1
}

/// The inode the path `rel` of the worktree leads to, as `touches` names it (no relative path
/// starts with `/`).
fn inode_of(p: &Places, rel: &str) -> Option<String> {
    let m = std::fs::metadata(p.tree.join(rel)).ok()?;
    Some(format!("/inode/{}/{}", m.dev(), m.ino()))
}

/// The file at `name` itself, a link not followed, by its device and inode; `None` when nothing is
/// there. Issue 2867: `name` is git's own bytes, and any other failure is no answer.
fn own_inode(p: &Places, name: &[u8]) -> std::io::Result<Option<(u64, u64)>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::symlink_metadata(p.tree.join(std::ffi::OsStr::from_bytes(name))) {
        Ok(m) => Ok(Some((m.dev(), m.ino()))),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The records of `sub` that can be read, in their order.
fn read_recs(dir: &Path, sub: &str) -> Vec<Rec> {
    scan(dir, sub).0
}

/// Issue 2824: the records of `sub` that can be read, and whether those are all: the call of one
/// that cannot be read may be on any file, so nothing is certified on its absence.
fn read_known(dir: &Path, sub: &str) -> (Vec<Rec>, bool) {
    let (recs, unread) = scan(dir, sub);
    (recs, unread.is_empty())
}

/// Issue 2824: the error of a record that cannot be read, of those `scan` gave as `unread`, which
/// counts for a day after the date of its file, as a call whose end was not seen does, so that
/// none holds place or a no to a stop back for good.
fn lately_unread(unread: &[(u64, std::io::Error)], now: u64) -> Option<&std::io::Error> {
    let lately = |at: u64| now.saturating_sub(at) <= DAY_MS;
    unread.iter().find(|(at, _)| lately(*at)).map(|(_, e)| e)
}

/// Issue 2824: the records of `sub`, or the error of one that cannot be read (`lately_unread`).
fn read_every_rec(dir: &Path, sub: &str) -> Result<Vec<Rec>, String> {
    let (recs, unread) = scan(dir, sub);
    match lately_unread(&unread, now_ms()) {
        Some(e) => Err(format!(
            "a record of {sub} cannot be read ({e}); it counts for a day after its file's date"
        )),
        None => Ok(recs),
    }
}

/// The records of `sub` in their order, and for each that cannot be read, or whose file holds none,
/// the date of its file (now, where that is not known) and the error.
fn scan(dir: &Path, sub: &str) -> (Vec<Rec>, Vec<(u64, std::io::Error)>) {
    let (mut recs, mut unread) = (Vec::new(), Vec::new());
    let files = match std::fs::read_dir(dir.join(sub)) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (recs, unread),
        Err(e) => return (recs, vec![(now_ms(), e)]),
    };
    for f in files {
        let f = match f {
            Ok(f) => f,
            Err(e) => {
                unread.push((now_ms(), e));
                continue;
            }
        };
        let name = f.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json").filter(|id| !id.starts_with('.')) else {
            continue;
        };
        match read_object(&f.path()) {
            Ok(v) => recs.push(Rec {
                name: id.to_string(),
                v,
            }),
            Err(e) => {
                let date = f.metadata().and_then(|m| m.modified()).ok();
                let at = date.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                unread.push((at.map_or_else(now_ms, |d| d.as_millis() as u64), e));
            }
        }
    }
    recs.sort_by_key(|r| (r.at_order().unwrap_or((0, 0)), r.name.clone()));
    (recs, unread)
}

fn read_object(file: &Path) -> std::io::Result<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(file)?)?;
    if v.is_object() {
        Ok(v)
    } else {
        Err(std::io::Error::other("it holds no JSON object"))
    }
}

fn write_rec(dir: &Path, sub: &str, r: &Rec) -> Result<(), String> {
    let d = dir.join(sub);
    std::fs::create_dir_all(&d).map_err(|e| format!("cannot make {sub}: {e}"))?;
    let part = d.join(format!(".{}.part", r.name));
    std::fs::write(&part, r.v.to_string()).map_err(|e| format!("{}: {e}", part.display()))?;
    std::fs::rename(&part, d.join(format!("{}.json", r.name)))
        .map_err(|e| format!("cannot write a record: {e}"))
}

fn remove_rec(dir: &Path, sub: &str, name: &str) {
    let _ = std::fs::remove_file(dir.join(sub).join(format!("{name}.json")));
}

/// A file name for the call `id`: the id itself, or a name that no id is kept under as it came
/// (Issue 2824: the `.`).
fn rec_name(id: &str) -> String {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        id.to_string()
    } else {
        format!("x.{}", &blob_id(id.as_bytes())[..32])
    }
}

/// The tracked path a file tool's input names, relative to the worktree, if inside it.
fn tool_rel(p: &Places, payload: &Value) -> Option<String> {
    // Byte for byte, as worker-boundary reads it: a trimmed name could be another file.
    let fp = super::worker_boundary::tool_path(payload).ok()?;
    if fp.is_empty() {
        return None;
    }
    let path = Path::new(&fp);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        p.tree.join(path)
    };
    let resolved = super::worker_boundary::resolve(&path);
    let root = super::worker_boundary::resolve(&p.tree);
    resolved
        .strip_prefix(&root)
        .ok()
        .map(|r| r.to_string_lossy().into_owned())
        .filter(|r| !r.is_empty())
}

/// Whether the Bash line, run in `cwd`, is git only, and the kept patches its `git apply [-R]`
/// names.
fn git_only(command: &str, cwd: &Path, tree: &Path) -> (bool, Vec<String>) {
    let (only, steps) = git_only_steps(command, cwd, tree);
    let mut patches: Vec<String> = Vec::new();
    for (patch, _) in steps {
        if !patches.contains(&patch) {
            patches.push(patch);
        }
    }
    (only, patches)
}

/// Issue 2364: `git_only`, with each kept patch the line applies and whether it applies it forward
/// (with no `-R`); a patch the line applies both ways is listed both ways.
fn git_only_steps(command: &str, cwd: &Path, tree: &Path) -> (bool, Vec<(String, bool)>) {
    use super::words;
    let none = (false, Vec::new());
    if command.contains("$(") || command.contains('`') || command.contains("<(") {
        return none;
    }
    let (Ok(both), Ok(written), Ok((redirs, bodies))) = (
        words::commands_both_ways(command),
        words::commands_as_written(command),
        words::redirections(command),
    ) else {
        return none;
    };
    if !bodies.is_empty() {
        return none;
    }
    for r in &redirs {
        let out = r.op.contains('>');
        let t = r.target.value.as_str();
        let fine = t == "/dev/null"
            || t.starts_with("$TMPDIR/")
            || t.starts_with("${TMPDIR}/")
            || (r.op.ends_with('&') || r.op.starts_with(">&"))
                && t.chars().all(|c| c.is_ascii_digit());
        if out && !fine {
            return none;
        }
    }
    let mut patches = Vec::new();
    let mut any = false;
    for c in both.iter().chain(written.iter()) {
        let ws: Vec<&str> = c.words.iter().map(|w| w.value.as_str()).collect();
        if ws.is_empty() {
            continue;
        }
        if !c.assigns.is_empty() || ws[0] != "git" {
            return none;
        }
        let mut i = 1;
        while let Some(w) = ws.get(i) {
            if !w.starts_with('-') {
                break;
            }
            if *w != "--no-pager" && *w != "-P" {
                return none;
            }
            i += 1;
        }
        let Some(sub) = ws.get(i) else {
            return none;
        };
        if GIT_ONLY.contains(sub) {
            any = true;
            continue;
        }
        if *sub == "apply" {
            // Either way round, as the text check lets it run: applying a kept patch forward
            // writes no more than its reverse could, and the push check judges the bytes.
            let rest = &ws[i + 1..];
            let operands: Vec<&&str> = rest.iter().filter(|w| !w.starts_with('-')).collect();
            let opts_ok = rest
                .iter()
                .filter(|w| w.starts_with('-'))
                .all(|w| ["-R", "--reverse", "-v", "--verbose"].contains(w));
            let kept = match operands.as_slice() {
                [one] => kept_patch(one, cwd, tree),
                _ => None,
            };
            if let (true, Some(kept)) = (opts_ok, kept) {
                // The line is read both ways and as written: each patch and way once.
                let forward = !rest.iter().any(|w| *w == "-R" || *w == "--reverse");
                let step = (kept, forward);
                if !patches.contains(&step) {
                    patches.push(step);
                }
                any = true;
                continue;
            }
        }
        return none;
    }
    (any, patches)
}

/// Issue 2145: the git step of the Bash line that checks files out of commits (a `GIT_ONLY`
/// subcommand, or `apply`), read past git's global options and their arguments; `None` when the
/// line runs none, or cannot be read.
fn history_step(command: &str) -> Option<String> {
    let both = super::words::commands_both_ways(command).ok()?;
    let written = super::words::commands_as_written(command).ok()?;
    for c in both.iter().chain(written.iter()) {
        let ws: Vec<&str> = c.words.iter().map(|w| w.value.as_str()).collect();
        let is_git = ws
            .first()
            .is_some_and(|w| Path::new(w).file_name().is_some_and(|n| n == "git"));
        if !is_git {
            continue;
        }
        let mut i = 1;
        while let Some(w) = ws.get(i) {
            match *w {
                "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
                w if w.starts_with('-') => i += 1,
                _ => break,
            }
        }
        if let Some(sub) = ws.get(i)
            && (GIT_ONLY.contains(sub) || *sub == "apply")
        {
            return Some(sub.to_string());
        }
    }
    None
}

/// The kept patch `word` names, relative to the worktree (`.makiba-keep/...`), read from the
/// call's folder `cwd` with links resolved, as the text check reads it: any spelling of a path
/// inside the keep folder.
fn kept_patch(word: &str, cwd: &Path, tree: &Path) -> Option<String> {
    use super::worker_boundary::resolve;
    let keep = resolve(tree).join(super::tracked_write::KEEP);
    let path = resolve(&cwd.join(word));
    let inside = path.strip_prefix(&keep).ok()?;
    if inside.as_os_str().is_empty() {
        return None;
    }
    Some(
        Path::new(super::tracked_write::KEEP)
            .join(inside)
            .to_string_lossy()
            .into_owned(),
    )
}

/// The paths a patch's headers name.
fn patch_paths(p: &Places, rel: &str) -> BTreeSet<String> {
    patch_bytes(p, rel)
        .map(|bytes| header_paths(&bytes))
        .unwrap_or_default()
}

/// The kept patch `rel`, if it can be read.
fn patch_bytes(p: &Places, rel: &str) -> Option<Vec<u8>> {
    let root = Dir::open_root(&p.tree).ok()?;
    let (dir, name) = parent_of(&root, rel).ok()??;
    read_regular(&dir, &name).ok()
}

/// The paths a patch's headers name, byte for byte: `--- a/` and `+++ b/`, both names of
/// `diff --git` (the only header of a binary, mode-only or empty file's patch), and `rename` or
/// `copy` `from` and `to`. A name git quoted is unquoted; an unquoted one ends at a tab or the
/// line's end with its spaces kept, and `diff --git`'s two unquoted names are read only where
/// they are the same name. Issue 2368: the door's `keep` answers the paths of the patch it wrote
/// with it.
pub fn header_paths(patch: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |name: &[u8]| {
        if !name.is_empty() {
            out.insert(String::from_utf8_lossy(name).into_owned());
        }
    };
    for l in patch.split(|b| *b == b'\n') {
        if let Some(rest) = l.strip_prefix(b"diff --git ") {
            for name in git_line_names(rest) {
                add(&name);
            }
            continue;
        }
        let (rest, side): (&[u8], &[u8]) = if let Some(r) = l.strip_prefix(b"--- ") {
            (r, b"a/")
        } else if let Some(r) = l.strip_prefix(b"+++ ") {
            (r, b"b/")
        } else if let Some(r) = [
            &b"rename from "[..],
            b"rename to ",
            b"copy from ",
            b"copy to ",
        ]
        .iter()
        .find_map(|p| l.strip_prefix(*p))
        {
            (r, b"")
        } else {
            continue;
        };
        let name = if rest.first() == Some(&b'"') {
            match unquote(&rest[1..]) {
                Some((name, _)) => name,
                None => continue,
            }
        } else {
            match rest.split(|b| *b == b'\t').next() {
                Some(name) => name.to_vec(),
                None => continue,
            }
        };
        if let Some(name) = name.strip_prefix(side) {
            add(name);
        }
    }
    out
}

/// The names of a `diff --git` line after its prefix, without their `a/` and `b/`.
fn git_line_names(rest: &[u8]) -> Vec<Vec<u8>> {
    // One quoted name or both: each read whole.
    if rest.first() == Some(&b'"') || rest.last() == Some(&b'"') {
        let (first, after) = if rest.first() == Some(&b'"') {
            let Some((name, used)) = unquote(&rest[1..]) else {
                return Vec::new();
            };
            let Some(after) = rest[1 + used..].strip_prefix(b" ") else {
                return Vec::new();
            };
            (name, after)
        } else {
            let Some(at) = rest.windows(3).position(|w| w == b" \"b") else {
                return Vec::new();
            };
            (rest[..at].to_vec(), &rest[at + 1..])
        };
        let second = if after.first() == Some(&b'"') {
            match unquote(&after[1..]) {
                Some((name, _)) => name,
                None => return Vec::new(),
            }
        } else {
            after.to_vec()
        };
        return match (first.strip_prefix(b"a/"), second.strip_prefix(b"b/")) {
            (Some(a), Some(b)) => vec![a.to_vec(), b.to_vec()],
            _ => Vec::new(),
        };
    }
    // `a/<name> b/<name>`: the same name twice, split where the halves agree.
    let n = rest.len();
    if n < 5 || n.is_multiple_of(2) {
        return Vec::new();
    }
    let half = (n - 1) / 2;
    let (a, b) = (&rest[..half], &rest[half + 1..]);
    match (a.strip_prefix(b"a/"), b.strip_prefix(b"b/")) {
        (Some(x), Some(y)) if x == y && rest[half] == b' ' => vec![x.to_vec()],
        _ => Vec::new(),
    }
}

/// A name git quoted, from after its opening quote to its closing one, with git's C escapes
/// (`\\`, `\"`, `\a`, `\b`, `\t`, `\n`, `\v`, `\f`, `\r` and three octal digits) decoded; with
/// the count of bytes read, the closing quote included.
fn unquote(s: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        match *s.get(i)? {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                let e = *s.get(i + 1)?;
                i += 2;
                out.push(match e {
                    b'\\' => b'\\',
                    b'"' => b'"',
                    b'a' => 7,
                    b'b' => 8,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 11,
                    b'f' => 12,
                    b'r' => b'\r',
                    b'0'..=b'3' => {
                        let d = s.get(i..i + 2)?;
                        if !d.iter().all(|c| (b'0'..=b'7').contains(c)) {
                            return None;
                        }
                        i += 2;
                        (e - b'0') * 64 + (d[0] - b'0') * 8 + (d[1] - b'0')
                    }
                    _ => return None,
                });
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
}

// --- PreToolUse -------------------------------------------------------------------------------

fn pre(p: &Places, payload: &Value, call: &str) -> Result<(), Fail> {
    let tool = super::field(payload, "/tool_name");
    let standing = stops(&p.dir);
    if !standing.is_empty() {
        if tool == REPORT && payload["tool_input"]["state"] == json!("blocked") {
            return Ok(());
        }
        let cause = standing
            .iter()
            .find_map(|(_, v)| {
                v.as_ref()
                    .and_then(|v| v["cause"].as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "a stop that cannot be read".into());
        return Err(Fail::Refuse(refusal(
            call,
            format!(
                "the run is stopped ({cause}; stop {}): only a blocked report passes until the person answers; report blocked and wait",
                standing[0].0
            ),
        )));
    }
    let now = now_ms();
    // 2. Stale marks.
    for mut r in read_recs(&p.dir, INFLIGHT) {
        // Issue 2824: age ends no call. Only the record of one that a mark says never ran goes.
        if r.older(now, DAY_MS) && refused(&p.dir, &r) {
            if !own_mark(&p.dir, &r) {
                lose(&p.dir, &r, false)?;
            }
            remove_rec(&p.dir, INFLIGHT, &r.name);
        } else if !r.b("stale") && r.older(now, STALE_MS) {
            r.v["stale"] = json!(true);
            r.v["judged"] = json!(false);
            write_rec(&p.dir, INFLIGHT, &r)?;
        }
    }
    let e = State::load(&p.dir)?;
    let e = match e {
        // 3. Judged only when no unmarked call is in flight.
        Some(e) => {
            discard_other_generations(&p.dir, &e.generation)?;
            if !busy(&p.dir) {
                judge(p, &e)?;
            }
            State::load(&p.dir)?.unwrap_or(e)
        }
        // 4. No E yet: E is the state now, in a new generation; nothing is certified.
        None => {
            let generation = random_id();
            let s = State::take(p, None, &generation, &[])?;
            s.save(&p.dir)?;
            s
        }
    };
    // 5. The call is registered.
    let is_file = FILE_TOOLS.contains(&tool.as_str());
    if tool != "Bash" && !is_file {
        return Ok(());
    }
    let id = super::field(payload, "/tool_use_id");
    let name = if id.is_empty() {
        format!("x{}", random_id())
    } else {
        rec_name(&id)
    };
    let mut v = json!({
        "tool": tool, "id": id, "gen": e.generation, "at_ms": now, "stale": false, "judged": false,
        "asked": asked_id(payload),
    });
    if is_file {
        v["input"] = json!(input_id(p, payload));
    }
    let (inflight, unread) = scan(&p.dir, INFLIGHT);
    let all = unread.is_empty();
    // The earlier file-tool calls' records as this call changes them, written once nothing but
    // that can refuse it (`register`).
    let mut marks = Vec::new();
    if tool == apply_patch::TOOL {
        let mut recs = patch_recs(p, payload, call, &name, &v, &inflight, &mut marks)?;
        keep_patched(p, call, &name, &mut recs)?;
        return register(p, &name, recs, &marks);
    }
    if tool == "Bash" {
        let tree = p.tree.display().to_string();
        let (only, patches, forward) =
            match super::worker_boundary::payload_cwd("Bash", payload, &tree) {
                Ok(cwd) => {
                    let command = super::command(payload);
                    let (only, patches) = git_only(&command, Path::new(&cwd), &p.tree);
                    // Issue 2364: the patches the line applies forward, whose bytes must be a
                    // file tool's.
                    let forward: Vec<String> = git_only_steps(&command, Path::new(&cwd), &p.tree)
                        .1
                        .into_iter()
                        .filter(|(_, f)| *f)
                        .map(|(p, _)| p)
                        .collect();
                    (only, patches, forward)
                }
                Err(_) => (false, Vec::new(), Vec::new()),
            };
        // Issue 2145: a step that checks files out of commits, joined with anything else, is
        // refused before it runs; run after, its files would be judged as Bash writes and its
        // commit would stop the run.
        if !only && let Some(step) = history_step(&super::command(payload)) {
            // Issue 2874.
            let take_in = match step.as_str() {
                "merge" | "pull" | "rebase" | "cherry-pick" => {
                    ". To take the base in: `git fetch origin` in one call, then `git merge --no-edit origin/<base>` alone in the next, not a rebase: the push refuses a file a rebase or a cherry-pick combined"
                }
                _ => "",
            };
            return Err(Fail::Refuse(refusal(
                call,
                format!(
                    "`git {step}` changes tracked files from commits, and the check after the call accepts that only when the step is alone in its call. Run it in a Bash call of its own, from the worktree: no pipe, no other command, no `cd`, no `-C` or `-c`, output redirected only to $TMPDIR or /dev/null{take_in}"
                ),
            )));
        }
        v["git_only"] = json!(only);
        v["generator"] = json!(generator(p, payload));
        v["patches"] = json!(patches);
        v["forward"] = json!(forward);
        v["reversal"] = if only && forward.is_empty() {
            lone_reversal(p, payload, &patches)
        } else {
            Value::Null
        };
        v["command"] = json!(super::command(payload));
        if only {
            v["found"] = Value::Object(pending_files(p, &e.generation)?);
        }
        // [r6-1] Every file-tool call in flight has a Bash call in its span now.
        for r in inflight.iter().filter(|r| r.is_file_tool()) {
            let mut r = r.clone();
            r.v["bash_seen"] = json!(true);
            write_rec(&p.dir, INFLIGHT, &r)?;
        }
    } else {
        let rel = tool_rel(p, payload);
        v["file"] = json!(rel);
        v["bash_seen"] = json!(
            inflight
                .iter()
                .any(|r| r.tool() == "Bash" && !r.b("judged"))
        );
        // Issue 2204: a Bash call whose registration went stale and was judged may still be
        // running; it keeps a mismatching result of this call from being certified.
        // So does a command that is open in the background.
        let background = open_background(&p.dir, None);
        v["bash_open"] =
            json!(!background.is_empty() || inflight.iter().any(|r| r.tool() == "Bash"));
        v["what"] = json!(first_line(&payload["tool_input"]));
        if let Some(rel) = &rel {
            let mut touches = vec![rel.clone()];
            touches.extend(inode_of(p, rel));
            marks = note_beside(p, &touches, &inflight);
            v["beside"] = json!(!marks.is_empty() || !all);
            // Issue 2824: the calls whose end was not seen that keep bytes other than this call's
            // own from being certified, for `open_words`. Not one of this call's id, whose record
            // `register` replaces (Issue 2811).
            let open: Vec<String> = inflight
                .iter()
                .filter(|r| r.b("stale") && r.call() != name)
                .filter(|r| r.tool() == "Bash" || r.is_file_tool() && r.on_file_now(p, &touches))
                .map(Rec::shown)
                .chain((!all).then(|| "a call whose record cannot be read".to_string()))
                .chain(background)
                .collect();
            v["open"] = json!(open);
            v["touches"] = json!(touches);
        }
        // What a Write keeps of the file it replaces: the mark of its encoding.
        if let (Some(rel), "Write") = (&rel, tool.as_str()) {
            let before = regular_bytes(p, rel)?.map(|(_, bytes)| bytes);
            v["mark"] = json!(match before.as_deref().unwrap_or_default() {
                [0xef, 0xbb, 0xbf, ..] => "utf-8",
                [0xff, 0xfe, ..] => "utf-16le",
                _ => "",
            });
        }
        if let (Some(rel), true) = (&rel, tool == "Edit" || tool == "MultiEdit")
            && let Some((_, bytes)) = regular_bytes(p, rel)?
        {
            let raw = blob_id(&bytes);
            keep_blob(&p.dir, &raw, &bytes)?;
            let clean = clean_id(p, rel, &bytes)?;
            v["source"] = json!({"raw": raw, "clean": clean});
        }
    }
    let rec = Rec {
        name: name.clone(),
        v,
    };
    register(p, &name, vec![rec], &marks)
}

/// Issue 2536: the records of the file-tool calls of `inflight`, registered before the one asking,
/// that are on the file `touches` names, each marked `beside`, on every record it has, so that
/// neither certifies bytes that are not its own input's. A stale call counts, and one marked
/// refused too: the mark is keyed by the call's id alone and outlives its record, so it may be an
/// earlier call's. So does one with the asking call's own id, whose record `register` then
/// replaces. Nothing is written here: the asking call may still be refused.
fn note_beside(p: &Places, touches: &[String], inflight: &[Rec]) -> Vec<Rec> {
    let others: BTreeSet<&str> = inflight
        .iter()
        .filter(|r| r.is_file_tool() && r.on_file_now(p, touches))
        .map(Rec::call)
        .collect();
    let mut marks = Vec::new();
    for r in inflight.iter().filter(|r| others.contains(r.call())) {
        let mut r = r.clone();
        r.v["beside"] = json!(true);
        marks.push(r);
    }
    marks
}

/// Issue 2806: the id of what a file tool's input says it writes and where, by which a post-hook
/// is known to be of the call its record was made for: a call's id alone may have been given again.
/// The names in a patch are read from the call's folder, whose name counts byte for byte.
fn input_id(p: &Places, payload: &Value) -> String {
    let input = &payload["tool_input"];
    let tool = super::field(payload, "/tool_name");
    let from = (tool == apply_patch::TOOL).then(|| &payload["cwd"]);
    let said = json!([
        tool,
        from,
        tool_rel(p, payload),
        input["content"],
        input["old_string"],
        input["new_string"],
        input["replace_all"].as_bool().unwrap_or(false),
        input["edits"],
        input["command"],
    ]);
    blob_id(said.to_string().as_bytes())
}

/// Issue 2794: the first line of a file tool's text (what an Edit replaces, what a Write writes),
/// cut to 60 characters, by which a refusal names the call.
fn first_line(input: &Value) -> String {
    let text = input["old_string"]
        .as_str()
        .or_else(|| input["edits"][0]["old_string"].as_str())
        .or_else(|| input["content"].as_str())
        .unwrap_or_default();
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(60)
        .collect()
}

/// Writes the records of the call `call` to `inflight/`, all with the next place in the order.
/// Issue 2517: they replace every record there of an earlier call of that id, so that none of an
/// earlier patch's paths is left for the call's post-hook to find. Before them go `marks`, the
/// records of earlier calls as this one changes them: nothing refuses the call after this but a
/// stop of the run, past which no record in flight grants its call anything.
fn register(p: &Places, call: &str, recs: Vec<Rec>, marks: &[Rec]) -> Result<(), Fail> {
    for r in marks {
        write_rec(&p.dir, INFLIGHT, r)?;
    }
    let seq = next_seq(&p.dir);
    let there = read_recs(&p.dir, INFLIGHT);
    for old in &there {
        if old.call() == call && !recs.iter().any(|r| r.name == old.name) {
            lose(&p.dir, old, false)?;
            remove_rec(&p.dir, INFLIGHT, &old.name);
        }
    }
    for mut r in recs {
        r.v["at_seq"] = json!(seq);
        write_over(&p.dir, INFLIGHT, &r, &there, false)?;
    }
    Ok(())
}

/// Whether this process has written the line in `uses/` of the call it was asked of.
static USE_NOTED: AtomicBool = AtomicBool::new(false);

/// Adds the line of the call `payload`, a Bash or file-tool call, to its id's file in `uses/`: before
/// the lock is taken and anything can refuse the call, so that no call is left out. A call whose
/// line cannot be written is refused.
fn note_use(p: &Places, payload: &Value) -> Result<(), String> {
    let tool = super::field(payload, "/tool_name");
    let id = super::field(payload, "/tool_use_id");
    if id.is_empty() || tool != "Bash" && !FILE_TOOLS.contains(&tool.as_str()) {
        return Ok(());
    }
    add_line(&p.dir.join(USES), &rec_name(&id), &asked_id(payload))
        .map_err(|e| format!("cannot note the call in {USES}: {e}"))
}

/// Whether `uses/` holds one line at most for the call `name`, and can be read.
fn used_once(dir: &Path, name: &str) -> bool {
    match std::fs::read_to_string(dir.join(USES).join(name)) {
        Ok(text) => text.lines().count() <= 1,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Writes to `patched/` what the pre-hook of the patch call `name` saw: the bytes at each path, the
/// source and the bytes it leaves. A post-hook cannot tell two registrations of one patch under one
/// id apart, so a patch registered again on anything else is known no more, for the rest of the
/// run: `leaves` of its records `recs` is taken away. No patch starts without its place in the
/// file: where it cannot be read or written, the patch is refused, and nothing of it runs. The file
/// is written before the call's records, so a hook cut off between them leaves no record that says
/// more than it.
fn keep_patched(p: &Places, call: &str, name: &str, recs: &mut [Rec]) -> Result<(), Fail> {
    let seen: Vec<Value> = recs
        .iter()
        .map(|r| json!([r.v["file"], r.v["before"], r.v["source"], r.v["leaves"]]))
        .collect();
    let seen = json!(seen);
    let input = recs.first().map(|r| r.s("input")).unwrap_or_default();
    let input = input.to_string();
    let refuse = |e: String| {
        Fail::Refuse(refusal(
            call,
            format!(
                "the check cannot keep what the patch starts from, and nothing of the patch ran: {e}; send it again, and refused so again, report blocked"
            ),
        ))
    };
    let file = p.dir.join(PATCHED).join(format!("{name}.json"));
    let mut v = match read_object(&file) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(refuse(format!("{}: {e}", file.display()))),
    };
    let same = v.get(&input).is_none_or(|before| *before == seen);
    if !same {
        for r in recs {
            r.v["leaves"] = Value::Null;
        }
    }
    v[input] = if same { seen } else { Value::Null };
    let name = name.to_string();
    write_rec(&p.dir, PATCHED, &Rec { name, v }).map_err(refuse)
}

/// Issue 2517: the records of the `apply_patch` call `name`, one per path its patch changes, from
/// the fields `base` every record has. A patch that is not in the accepted form, or that names a
/// path outside the worktree or one that another call in flight changes, is refused. The commands
/// open in the background are noted, so that the agent can be told of them. `marks` gets the records
/// of the earlier calls on its files as the patch changes them once it is registered.
fn patch_recs(
    p: &Places,
    payload: &Value,
    call: &str,
    name: &str,
    base: &Value,
    inflight: &[Rec],
    marks: &mut Vec<Rec>,
) -> Result<Vec<Rec>, Fail> {
    let targets = apply_patch::targets(payload).map_err(|why| {
        Fail::Refuse(refusal(
            call,
            format!(
                "the patch is not in the form this check accepts, and nothing of it ran: {why}"
            ),
        ))
    })?;
    let root = super::worker_boundary::resolve(&p.tree);
    let rel = |path: &Path| {
        path.strip_prefix(&root)
            .ok()
            .map(|r| r.to_string_lossy().into_owned())
            .filter(|r| !r.is_empty())
    };
    let bash_seen = inflight
        .iter()
        .any(|r| r.tool() == "Bash" && !r.b("judged"));
    let background = open_background(&p.dir, Some(now_ms()));
    let bash_open = !background.is_empty() || inflight.iter().any(|r| r.tool() == "Bash");
    let mut out = Vec::new();
    let mut given_up = Vec::new();
    let mut work = apply_patch::WORK;
    for (n, t) in targets.iter().enumerate() {
        let (Some(stands), Some(lands), Some(file)) =
            (rel(&t.stands), rel(&t.lands), rel(t.file()))
        else {
            return Err(Fail::Refuse(refusal(
                call,
                format!(
                    "{} is outside the worktree, and nothing of the patch ran",
                    t.name
                ),
            )));
        };
        // Every way to the file, read or written: where the name stands, where it leads, and the
        // inode, which a hard link shares (no relative path starts with `/`).
        let mut touches = vec![stands, lands];
        if let Some((dev, ino)) = t.inode {
            touches.push(format!("/inode/{dev}/{ino}"));
        }
        // Two calls on one file at once: neither could tell its bytes, or what it started from,
        // from the other's. A stale one, whose end was never seen, gives its claims up instead.
        for r in inflight
            .iter()
            .filter(|r| r.is_file_tool() && r.call() != name && r.on_file_now(p, &touches))
        {
            // One marked refused holds no patch back, but its mark may be of an earlier call of its
            // id, so it gives the file up too.
            if !r.b("stale") && !refused(&p.dir, r) {
                return Err(Fail::Refuse(refusal(
                    call,
                    format!(
                        "another call that changes {} is still running, and nothing of the patch ran; send it again once that call has ended (a call whose end was not seen holds the file for at most a minute)",
                        t.name
                    ),
                )));
            }
            given_up.push(r.call());
        }
        let mut v = base.clone();
        v["call"] = json!(name);
        v["touches"] = json!(touches);
        v["writes"] = json!(t.writes);
        v["derived"] = json!(t.from.is_some());
        v["bash_seen"] = json!(bash_seen);
        v["bash_open"] = json!(bash_open);
        v["open"] = json!(background);
        if let Some((_, bytes)) = regular_bytes(p, &file)? {
            v["before"] = json!(blob_id(&bytes));
        }
        let mut source = None;
        if let Some(from) = t.from.as_deref().and_then(rel)
            && let Some((_, bytes)) = regular_bytes(p, &from)?
        {
            let clean = clean_id(p, &from, &bytes)?;
            v["source"] = json!({"raw": blob_id(&bytes), "clean": clean});
            source = Some(bytes);
        }
        let leaves = t.leaves(source.as_deref(), &mut work);
        v["leaves"] = json!(leaves.map(|bytes| blob_id(&bytes)));
        v["file"] = json!(file);
        out.push(Rec {
            name: format!("{name}.{n}"),
            v,
        });
    }
    // Issue 2536: another tool's call on any of its files, one gone stale or marked refused too, is
    // marked as beside the patch, and the whole patch as beside it. An earlier patch gives its files
    // up instead (2517).
    let touched: Vec<String> = out
        .iter()
        .flat_map(|r| strings(&r.v["touches"]).unwrap_or_default())
        .collect();
    let others: Vec<Rec> = inflight
        .iter()
        .filter(|r| r.tool() != apply_patch::TOOL)
        .cloned()
        .collect();
    *marks = note_beside(p, &touched, &others);
    for r in &mut out {
        r.v["beside"] = json!(!marks.is_empty());
    }
    // The whole call: what it wrote elsewhere may start from the file it gave up. After the marks
    // above, which hold less of a call that is in both.
    for r in inflight.iter().filter(|r| given_up.contains(&r.call())) {
        let mut v = r.v.clone();
        v["given_up"] = json!(true);
        v["beside"] = json!(true);
        let name = r.name.clone();
        marks.push(Rec { name, v });
    }
    Ok(out)
}

/// Issue 2878: the kept patch of a git-only Bash line that is `git apply -R <patch>` word for word,
/// the patch's name of plain characters, run in the foreground from the worktree's root, with the id
/// of its bytes now; null for any other line, whose end may not tell whether git's step failed.
/// `patches` are those the line reverses.
fn lone_reversal(p: &Places, payload: &Value, patches: &[String]) -> Value {
    use super::worker_boundary::{payload_cwd, resolve};
    let tree = p.tree.display().to_string();
    let at_root = payload_cwd("Bash", payload, &tree)
        .is_ok_and(|cwd| resolve(Path::new(&cwd)) == resolve(&p.tree));
    let command = super::command(payload);
    let plain = |name: &str| {
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
    };
    let exact = command
        .trim()
        .strip_prefix("git apply -R ")
        .is_some_and(plain);
    let background = &payload["tool_input"]["run_in_background"];
    let foreground = matches!(background, Value::Null | Value::Bool(false));
    match patches {
        [patch] if at_root && exact && foreground => match patch_bytes(p, patch) {
            Some(bytes) => json!({"patch": patch, "id": blob_id(&bytes)}),
            None => Value::Null,
        },
        _ => Value::Null,
    }
}

/// The lines the person declared as generators; `None` for an unset or ill-formed declaration.
fn generators() -> Option<Vec<String>> {
    let declared = std::env::var(GENERATORS).ok()?;
    serde_json::from_str(&declared).ok()
}

/// Issue 2365: whether the Bash call `payload` describes is one the person declared as a generator:
/// run from the worktree's root, its whole line, trimmed, equal byte for byte to a declared one.
/// An unset or ill-formed declaration declares none.
fn generator(p: &Places, payload: &Value) -> bool {
    let Some(declared) = generators() else {
        return false;
    };
    let tree = p.tree.display().to_string();
    let at_root = super::worker_boundary::payload_cwd("Bash", payload, &tree)
        .is_ok_and(|cwd| Path::new(&cwd) == p.tree);
    let command = super::command(payload);
    let line = command.trim();
    at_root && !line.is_empty() && declared.iter().any(|d| d == line)
}

/// Whether an unmarked call is in flight.
fn busy(dir: &Path) -> bool {
    read_recs(dir, INFLIGHT).iter().any(|r| !r.b("stale"))
}

/// What each patch call's pre-hook saw, one file per call id. Nothing removes one before the run's
/// folder goes with its close.
const PATCHED: &str = "patched";

/// Issue 2200: the folder of the marks of calls a hook or auto mode refused before they ran.
pub const REFUSED: &str = "refused";

/// Issue 2200: marks the call `id` as refused before it ran, in the tracked-files folder of the
/// run whose launch names one; nothing when none is named. A mark is never a grant: it only says
/// that the call's record stands for nothing that ran, so that judging does not take it for a
/// call that may have written beside a git step. The record still holds judging until it is
/// stale, as before. The mark holds one line per refusal, which says what was asked (`asked_id`).
pub fn mark_refused(payload: &Value) {
    keep_refused(payload, REFUSED, &asked_id(payload));
}

/// `mark_refused` for a refusal of this check itself. One given before the use of the id was noted
/// notes the use, and its line names nothing that was asked.
pub fn mark_own_refusal(payload: &Value) {
    if USE_NOTED.load(Ordering::SeqCst) {
        mark_refused(payload);
    } else {
        for sub in [USES, REFUSED] {
            keep_refused(payload, sub, "refused");
        }
    }
}

/// Adds `line` for the call `payload` to its id's file in the folder `sub` of the run.
fn keep_refused(payload: &Value, sub: &str, line: &str) {
    let id = super::field(payload, "/tool_use_id");
    if id.is_empty() || std::env::var("MAKIBA_TRACKED").is_ok_and(|v| v == "off") {
        return;
    }
    let Some(dir) = std::env::var_os("MAKIBA_TRACKED_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
    else {
        return;
    };
    let _ = add_line(&dir.join(sub), &rec_name(&id), line);
}

/// Adds `line` to the file `name` of the folder `dir`, both made where they are missing. An append
/// of one short line is whole.
fn add_line(dir: &Path, name: &str, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(name))?
        .write_all(format!("{line}\n").as_bytes())
}

/// The id of what a call of any tool asks, from its payload alone: of its fields only those that
/// say what it does, so that every event of the call gives the same.
fn asked_id(payload: &Value) -> String {
    let input = &payload["tool_input"];
    let said = json!([
        super::field(payload, "/tool_name"),
        input["file_path"],
        input["notebook_path"],
        input["content"],
        input["old_string"],
        input["new_string"],
        input["replace_all"].as_bool().unwrap_or(false),
        input["edits"],
        input["new_source"],
        input["command"],
    ]);
    blob_id(said.to_string().as_bytes())
}

/// Whether the mark of the record `r` is its own call's: the id was used once, every line of the mark
/// names what the call asked, and it was made about when the call began. Any other mark says nothing
/// of the call. A record that does not say what was asked, of a hook of before, goes by its mark.
fn own_mark(dir: &Path, r: &Rec) -> bool {
    /// How long after its call began a refusal may come: auto mode's waits for a model's answer.
    const MARK_MS: u64 = 600_000;
    let asked = r.s("asked");
    if asked.is_empty() {
        return true;
    }
    let mark = dir.join(REFUSED).join(r.call());
    let Ok(lines) = std::fs::read_to_string(&mark) else {
        return false;
    };
    let made = std::fs::metadata(&mark)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |t| t.as_millis() as u64);
    let began = r.v["at_ms"].as_u64().unwrap_or(0);
    // The hooks of one call run side by side, so a mark may come before the record.
    (began.saturating_sub(STALE_MS)..=began.saturating_add(MARK_MS)).contains(&made)
        && !lines.is_empty()
        && lines.lines().all(|line| line == asked)
        && used_once(dir, r.call())
}

/// Puts the call of the record `r`, which is about to go, on the list `lost/`; `ended` says that it has
/// ended, so that the next judging is the last that counts it. Any other counts until its terminal
/// is ended (`calls_ended`). One that has ended and was counted leaves no line. The caller holds the
/// lock.
fn lose(dir: &Path, r: &Rec, ended: bool) -> Result<(), String> {
    if r.b("synthetic") || r.b("placed") || r.b("counted") {
        return Ok(());
    }
    let mut line = as_lost(r, ended);
    line.name = format!("l{}", random_id());
    write_rec(dir, LOST, &line)
        .map_err(|e| format!("{}: {e}", dir.join(LOST).join(&line.name).display()))
}

/// The call of `r` as the list holds it: a command that vouches for nothing. It does not say what the
/// call was, and has neither a place in the order nor a record's name, so it counts beside every git
/// step. A record that says so itself is of a call that has ended. `call` and `call_ms` are
/// `open_call`'s, only for `calls_ended` to find it by.
fn as_lost(r: &Rec, ended: bool) -> Rec {
    let (call, at) = open_call(r);
    let ended = ended || r.b("ended");
    Rec {
        name: String::new(),
        v: json!({"tool": "Bash", "id": r.v["id"], "ended": ended, "call": call, "call_ms": at}),
    }
}

/// The call of a record that cannot be read: any command.
fn unknown() -> Rec {
    Rec {
        name: String::new(),
        v: json!({"tool": "Bash"}),
    }
}

/// Writes the record `r` to `sub`. What stands in its place goes on the list first, `ended` or not:
/// the one among `there`, the records of `sub` that could be read, that is the same file, else an
/// unknown one. The file system says what stands there, so that it also decides on letter case.
fn write_over(dir: &Path, sub: &str, r: &Rec, there: &[Rec], ended: bool) -> Result<(), String> {
    let stands = |name: &str| {
        let file = dir.join(sub).join(format!("{name}.json"));
        std::fs::symlink_metadata(file).map(|m| (m.dev(), m.ino()))
    };
    let at = stands(&r.name);
    if !matches!(&at, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        let same = |old: &&Rec| {
            old.name == r.name
                || old.name.eq_ignore_ascii_case(&r.name)
                    && matches!((&at, stands(&old.name)), (Ok(at), Ok(old)) if *at == old)
        };
        match there.iter().find(same) {
            Some(old) => lose(dir, old, ended)?,
            None => lose(dir, &unknown(), ended)?,
        }
    }
    write_rec(dir, sub, r)
}

/// Writes the record `r` to `done/`; one in its place goes on the list, as ended.
fn to_done(dir: &Path, r: &Rec) -> Result<(), String> {
    write_over(dir, DONE, r, &read_recs(dir, DONE), true)
}

/// Whether the call the record `r` is of was marked refused.
fn refused(dir: &Path, r: &Rec) -> bool {
    dir.join(REFUSED).join(r.call()).exists()
}

/// Issue 2461: what makibad's `place` puts at a tracked path of the worktree.
pub struct Placing<'a> {
    /// The path, relative to the worktree's root.
    pub rel: &'a str,
    /// The bytes the person approved with transfer, their blob id checked by the caller.
    pub bytes: &'a [u8],
    /// Whether the tracked entry is executable (mode 100755).
    pub exec: bool,
    /// The record's `placed` field: the transfer the bytes come from.
    pub from: Value,
}

/// Issue 2461 (step S-27): makibad's `place` of bytes the person approved with transfer, at the
/// tracked path `rel`, left as a Write call leaves its bytes. The caller holds `lock(dir)` for the
/// whole call, so no hook judges in between.
///
/// Refused, with nothing written, while a stop stands, while the check has no saved state E, when
/// E does not hold `rel`, or while any call's record stands in `inflight/` that no mark names as
/// refused: stale ones too, since such a call may still run, until a day after it began, so that
/// one never seen to end does not hold place back for good (Issue 2824; what it writes over the
/// placed bytes is judged as beside a Write). Else the bytes are kept in `blobs/`
/// and a posted Write record of them is written to `done/`, and only then `write` puts them in
/// place; when `write` fails, the record is removed. An interruption between the two leaves the
/// record, and the next judged batch puts the kept bytes at `rel` itself (`Target::After`).
pub fn placed(
    dir: &Path,
    p: &Placing,
    write: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if let Some((id, _)) = stops(dir).first() {
        return Err(format!(
            "the run is stopped (stop {id}): place writes nothing until the person answers"
        ));
    }
    let Some(e) = State::load(dir)? else {
        return Err(
            "the check after each call has no saved state yet: make any call first, then place again"
                .into(),
        );
    };
    if !e.files.contains_key(p.rel) {
        return Err(format!(
            "the check after each call does not hold {} yet: call place again after your next call, which the check takes in",
            p.rel
        ));
    }
    let now = now_ms();
    // Issue 2824: one that cannot be read may be of a call that runs, on this file.
    let in_flight = read_every_rec(dir, INFLIGHT)?;
    let running: Vec<&Rec> = in_flight
        .iter()
        .filter(|r| !refused(dir, r) && !r.b("ended") && !r.older(now, DAY_MS))
        .collect();
    if !running.is_empty() {
        let stale = running.iter().all(|r| r.b("stale"));
        return Err(if stale {
            "a call whose end the check never saw may still be running, and place runs alone; it holds place back for a day after it began".to_string()
        } else {
            "another call is still running, and place runs alone: call place again when no other call runs".to_string()
        });
    }
    // Issue 2824: a call passed over that is on the file may still write it, from what it read
    // before: the approved bytes go before its own (`note_after`, `judge_batch`). Marked first, so
    // that no interruption leaves placed bytes it may replace; taken back when nothing is placed.
    let over: Vec<&Rec> = in_flight
        .iter()
        .filter(|r| r.is_file_tool() && r.on_file(&[p.rel.to_string()]))
        .collect();
    let marked = over.iter().try_for_each(|r| {
        let mut r = Rec::clone(r);
        r.v["placed_over"] = json!(true);
        r.v["stale"] = json!(true);
        write_rec(dir, INFLIGHT, &r)
    });
    let done = marked.and_then(|()| place_now(dir, p, &e.generation, now, write));
    if done.is_err() {
        for r in &over {
            // One left marked only certifies nothing.
            let _ = write_rec(dir, INFLIGHT, r);
        }
    }
    done
}

/// `placed`, once nothing stands against it: the bytes kept, their record, and the write.
fn place_now(
    dir: &Path,
    p: &Placing,
    generation: &str,
    now: u64,
    write: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let raw = blob_id(p.bytes);
    keep_blob(dir, &raw, p.bytes)?;
    let seq = next_seq(dir);
    let name = format!("place-{}", random_id());
    let rec = Rec {
        name: name.clone(),
        v: json!({
            "tool": "Write", "id": name, "gen": generation, "at_ms": now, "at_seq": seq,
            "posted_ms": now, "posted_seq": seq, "stale": false, "judged": false,
            "file": p.rel, "after": raw, "after_kind": if p.exec { "exec" } else { "file" },
            "matches": true, "bash_seen": false, "bash_open": false, "placed": p.from,
        }),
    };
    write_rec(dir, DONE, &rec)?;
    if let Err(why) = write() {
        remove_rec(dir, DONE, &name);
        return Err(why);
    }
    Ok(())
}

/// Issue 2824: the calls in flight now, each by its record's name and when it began. The commands in
/// the background and those on the list `lost/` too, each by its record's folder and file name alone,
/// so that one that cannot be read is among them. Where such a folder cannot be listed whole, its
/// name and a `/` alone stand for what it holds: no record's, since no record's name is empty or
/// holds a `/`.
pub fn open_calls(dir: &Path) -> BTreeSet<(String, u64)> {
    let recs = read_recs(dir, INFLIGHT);
    let mut open: BTreeSet<(String, u64)> = recs.iter().map(open_call).collect();
    for sub in BY_FILE {
        match names_in(dir, sub) {
            Ok(names) => open.extend(names.iter().map(|id| (format!("{sub}/{id}"), 0))),
            Err(_) => {
                open.insert((format!("{sub}/"), 0));
            }
        }
    }
    open
}

/// The folders whose records `open_calls` names by their files.
const BY_FILE: [&str; 2] = [BACKGROUND, LOST];

/// The names of the records of the folder `sub`, by their files alone.
fn names_in(dir: &Path, sub: &str) -> std::io::Result<Vec<String>> {
    let files = match std::fs::read_dir(dir.join(sub)) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names = Vec::new();
    for f in files {
        let name = f?.file_name().to_string_lossy().into_owned();
        if let Some(id) = name.strip_suffix(".json").filter(|id| !id.starts_with('.')) {
            names.push(id.to_string());
        }
    }
    Ok(names)
}

fn open_call(r: &Rec) -> (String, u64) {
    (r.name.clone(), r.v["at_ms"].as_u64().unwrap_or(0))
}

/// Issue 2824: makibad ended the terminals the calls `ended` ran in, so none of them writes any
/// more. The record of a call that never ran is removed; any other counts in the next check, which
/// judges what the call may have written and removes it (`finish`). One not judged yet is marked
/// `ended`. One judged already goes to `done/`, so that no other call is certified the file it
/// wrote since; a git-only step's accepts nothing a second time. A command in the background is
/// marked `ended`, in a new record where its own cannot be read; so is one whose call was in flight
/// at `open_calls` and posted since, and one on the list `lost/`. An error, once the other calls are
/// done, where `open_calls` could not list a folder: those it holds stay open, for the next launch
/// to end. The caller holds `lock(dir)`.
pub fn calls_ended(dir: &Path, ended: &BTreeSet<(String, u64)>) -> Result<(), String> {
    for sub in BY_FILE {
        let mut names: BTreeSet<String> = ended
            .iter()
            .filter_map(|(n, _)| n.strip_prefix(sub)?.strip_prefix('/'))
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .collect();
        for r in read_recs(dir, sub) {
            let call = r.v["call"].as_str().zip(r.v["call_ms"].as_u64());
            if call.is_some_and(|(n, at)| ended.contains(&(n.to_string(), at))) {
                names.insert(r.name);
            }
        }
        for name in names {
            let file = dir.join(sub).join(format!("{name}.json"));
            // No file can be renamed over a folder in the record's place: the new record gets a name
            // of its own, and is there before the folder goes.
            let folder = file.is_dir();
            let mut r = match read_object(&file) {
                Ok(v) => Rec { name, v },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => Rec {
                    name: if folder { random_id() } else { name },
                    v: json!({}),
                },
            };
            r.v["ended"] = json!(true);
            write_rec(dir, sub, &r)?;
            if folder {
                std::fs::remove_dir_all(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            }
        }
    }
    for mut r in read_recs(dir, INFLIGHT) {
        if !ended.contains(&open_call(&r)) {
            continue;
        }
        if refused(dir, &r) {
            if !own_mark(dir, &r) {
                lose(dir, &r, true)?;
            }
            remove_rec(dir, INFLIGHT, &r.name);
        } else if r.b("judged") {
            r.v["git_only"] = json!(false);
            to_done(dir, &r)?;
            remove_rec(dir, INFLIGHT, &r.name);
        } else {
            r.v["stale"] = json!(true);
            r.v["ended"] = json!(true);
            write_rec(dir, INFLIGHT, &r)?;
        }
    }
    for sub in BY_FILE {
        if ended.contains(&(format!("{sub}/"), 0)) {
            return Err(format!(
                "{sub} could not be listed; the commands it holds stay open until the next launch"
            ));
        }
    }
    Ok(())
}

/// Issue 2824: the person's no takes the state away while the calls in flight go on. Each record
/// is left as `held`: it still says that its call may write, so that a later call certifies only
/// its own bytes, and it grants its own call nothing. An error while a record cannot be read, for a
/// day (`read_every_rec`): left unmarked, it would go with the old state. The records of the
/// background commands, and the list `lost/`, stay as they are, but for those that have ended: the
/// next state takes the worktree as it is. The caller holds `lock(dir)`.
pub fn hold_over(dir: &Path) -> Result<(), String> {
    for mut r in read_every_rec(dir, INFLIGHT)? {
        if r.b("ended") || refused(dir, &r) {
            if !r.b("ended") && !own_mark(dir, &r) {
                lose(dir, &r, false)?;
            }
            remove_rec(dir, INFLIGHT, &r.name);
            continue;
        }
        for (k, v) in [
            ("held", true),
            ("stale", true),
            ("judged", true),
            ("git_only", false),
            ("generator", false),
        ] {
            r.v[k] = json!(v);
        }
        write_rec(dir, INFLIGHT, &r)?;
    }
    // Only when it is empty.
    let _ = std::fs::remove_dir(dir.join(INFLIGHT));
    for sub in BY_FILE {
        remove_ended(dir, sub);
    }
    Ok(())
}

/// Removes the records of `sub` whose calls have ended.
fn remove_ended(dir: &Path, sub: &str) {
    for r in read_recs(dir, sub) {
        if r.b("ended") {
            remove_rec(dir, sub, &r.name);
        }
    }
}

/// Records of another generation are of a state the no answer removed: discarded, but for those
/// `hold_over` left, whose calls may still run. One in flight that it did not leave could not be
/// read then: its call goes on the list.
fn discard_other_generations(dir: &Path, generation: &str) -> Result<(), String> {
    for sub in [INFLIGHT, DONE] {
        for r in read_recs(dir, sub) {
            if r.s("gen") != generation && !r.b("held") {
                if sub == INFLIGHT && !(refused(dir, &r) && own_mark(dir, &r)) {
                    lose(dir, &r, r.b("ended"))?;
                }
                remove_rec(dir, sub, &r.name);
            }
        }
    }
    Ok(())
}

/// Issue 2824: the records `own` a call has in flight removed, where its post-hook judges nothing
/// by them: while a stop stands, and those `hold_over` left (`held`).
fn drop_records(dir: &Path, own: &[Rec], held: bool) {
    for r in own.iter().filter(|r| !held || r.b("held")) {
        remove_rec(dir, INFLIGHT, &r.name);
    }
}

// --- Commands in the background ---------------------------------------------------------------

/// Keeps a record in `background/` of the Bash call the post-hook `payload` is of, where the call
/// goes on: Claude Code gave it a task id (at its launch, or when its time ran out), or its input
/// asked for the background. Under a name of its own, so that no other call's record takes its
/// place. `line` is the declared line of a generator, only to say what to run again; `call` and
/// `call_ms` are the name and the time of the record the call has in flight (`open_call`).
fn keep_background(p: &Places, payload: &Value) -> Result<(), String> {
    if super::field(payload, "/tool_name") != "Bash" {
        return Ok(());
    }
    let task = payload["tool_response"]["backgroundTaskId"]
        .as_str()
        .unwrap_or_default();
    let asked = &payload["tool_input"]["run_in_background"];
    if task.is_empty() && matches!(asked, Value::Null | Value::Bool(false)) {
        return Ok(());
    }
    let command = super::command(payload);
    let line = if generator(p, payload) {
        command.trim()
    } else {
        ""
    };
    let name = rec_name(&super::field(payload, "/tool_use_id"));
    let in_flight = read_recs(&p.dir, INFLIGHT);
    let call = in_flight.iter().find(|r| r.name == name).map(open_call);
    let r = Rec {
        name: random_id(),
        v: json!({
            "call": call.as_ref().map(|c| &c.0), "call_ms": call.as_ref().map(|c| c.1),
            "id": super::field(payload, "/tool_use_id"), "task": task, "command": command,
            "session": super::field(payload, "/session_id"),
            "prompt": super::field(payload, "/prompt_id"),
            "agent": !payload["agent_id"].is_null(), "at_ms": now_ms(), "line": line,
        }),
    };
    write_rec(&p.dir, BACKGROUND, &r)
}

/// How a refusal names a command in the background: by its first line.
fn background_shown(r: &Rec) -> String {
    format!("{:?}", first_line(&json!({"content": r.s("command")})))
}

/// The commands open in the background, as a refusal names them; with `now`, only those of the day
/// before it. One whose record cannot be read is open.
fn open_background(dir: &Path, now: Option<u64>) -> Vec<String> {
    let (recs, unread) = scan(dir, BACKGROUND);
    let unread = match now {
        Some(now) => lately_unread(&unread, now).is_some(),
        None => !unread.is_empty(),
    };
    recs.iter()
        .filter(|r| !r.b("ended") && now.is_none_or(|now| !r.older(now, DAY_MS)))
        .map(background_shown)
        .chain(unread.then(|| "a command whose record cannot be read".to_string()))
        .collect()
}

fn rerun_file(dir: &Path) -> PathBuf {
    dir.join(format!("{RERUN}.json"))
}

/// The record of the lines to run again; one with no lines where there is none.
fn rerun(dir: &Path) -> Rec {
    Rec {
        name: RERUN.into(),
        v: read_object(&rerun_file(dir)).unwrap_or_else(|_| json!({})),
    }
}

/// What a refusal adds where a generator's new files were removed beside the commands `background`
/// (`all`: every record could be read): the generators' `lines` are kept in `rerun.json`, for a
/// turn's end to name.
fn held_back_words(dir: &Path, background: &[Rec], all: bool, lines: BTreeSet<String>) -> String {
    let mut words = if all && background.iter().all(|r| r.b("ended")) {
        let ended: Vec<String> = background.iter().map(background_shown).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        format!(
            "; a command in the background ended since the check before: {}. Run again now, in the foreground: {}",
            ended.join("; "),
            lines.join("; ")
        )
    } else {
        format!(
            "; a command is still open in the background: {}. A generator's new files are kept once every background command has ended: end the turn then, and the check says when to run the generator again, in the foreground",
            open_background(dir, None).join("; ")
        )
    };
    words.push_str(&keep_lines(dir, lines));
    words
}

/// Keeps the generators' `lines` in `rerun.json`; what a refusal adds where they could not be.
fn keep_lines(dir: &Path, lines: BTreeSet<String>) -> String {
    let mut kept = lines;
    kept.extend(strings(&rerun(dir).v["lines"]).unwrap_or_default());
    let r = Rec {
        name: RERUN.into(),
        v: json!({"lines": kept, "told": 0, "looks": 0}),
    };
    match write_rec(dir, "", &r) {
        Ok(()) => String::new(),
        Err(e) => format!(
            ". The check could not keep the generator's line ({e}), so it will not say when"
        ),
    }
}

/// Takes out of `rerun.json` the lines of the generators of `batch` that ran with success. One that
/// cannot be taken out is named again, at most `SAID_MOST` times.
fn ran_again(dir: &Path, batch: &[&Rec]) {
    let mut r = rerun(dir);
    let Some(mut lines) = strings(&r.v["lines"]) else {
        return;
    };
    for ran in batch {
        if ran.b("generator") && ran.b("succeeded") && ran.posted_order().is_some() {
            lines.remove(ran.s("command").trim());
        }
    }
    if lines.is_empty() {
        let _ = std::fs::remove_file(rerun_file(dir));
    } else {
        r.v["lines"] = json!(lines);
        let _ = write_rec(dir, "", &r);
    }
}

/// `makiba hook tracked-files turn-end`: Claude Code's `Stop` hook of a worker, at the end of a
/// turn. It marks the background commands whose end the payload's list of background tasks shows,
/// and may answer that the agent goes on, to run a generator again. It never refuses: it says a
/// failure on standard error and always exits 0. It does nothing where the check is off or its
/// folder is not named.
pub fn turn_end() -> ExitCode {
    let mut raw = Vec::new();
    let dir = std::env::var_os("MAKIBA_TRACKED_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute());
    // Before the payload is read.
    let there = dir.as_ref().map(|dir| read_recs(dir, BACKGROUND));
    let there = there.unwrap_or_default();
    if let Some(dir) = dir
        && !std::env::var("MAKIBA_TRACKED").is_ok_and(|v| v == "off")
        && std::io::stdin().read_to_end(&mut raw).is_ok()
        && let Ok(payload) = super::read_payload(&raw)
    {
        match turn_ended(&dir, &payload, &there) {
            Ok(None) => {}
            Ok(Some(reason)) => {
                let answer = json!({"decision": "block", "reason": reason});
                let _ = writeln!(std::io::stdout(), "{answer}");
            }
            Err(e) => say_failure(&e),
        }
    }
    ExitCode::SUCCESS
}

/// Says on standard error what `turn_end` could not do.
fn say_failure(e: &str) {
    let line = format!("makiba: hook tracked-files turn-end: {e}");
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Whether the list `tasks` of the background tasks that run does not hold the command of `r`. One
/// with no task id cannot be told from the others there, so for it the list is empty.
fn off_the_list(r: &Rec, tasks: &BTreeSet<&str>) -> bool {
    match r.s("task") {
        "" => tasks.is_empty(),
        task => !tasks.contains(task),
    }
}

/// `turn_end` on the `Stop` payload, with the records `there` as this run began: the reason for the
/// agent to go on, if there is one.
///
/// A command that is off the list has ended only where its record is known to be older than the
/// list, and the list to be one that would hold it: an earlier list held it (`listed`); or it is
/// the main session's, of this turn's own prompt, or there at an earlier run of this hook (`seen`).
/// Each of the three is read from `there`, so that a record or a mark made since does not count.
/// Claude Code goes on with a session only once the hooks of its `Stop` have answered, so the lists
/// of one session are made and read in one order.
fn turn_ended(dir: &Path, payload: &Value, there: &[Rec]) -> Result<Option<String>, String> {
    let of = |name: &str| super::field(payload, name);
    if of("/hook_event_name") != "Stop" {
        return Ok(None);
    }
    let Some(tasks) = payload["background_tasks"].as_array().and_then(|tasks| {
        let ids = tasks.iter().map(|t| t["id"].as_str());
        ids.collect::<Option<BTreeSet<&str>>>()
    }) else {
        return Ok(None);
    };
    if !dir.join(BACKGROUND).exists() && !rerun_file(dir).exists() {
        return Ok(None);
    }
    let (session, prompt) = (of("/session_id"), of("/prompt_id"));
    let here = |r: &Rec| !session.is_empty() && r.s("session") == session;
    let main = |r: &Rec| r.v["agent"] == json!(false);
    let _lock = lock(dir, LOCK_WAIT)?;
    for mut r in read_recs(dir, BACKGROUND) {
        if r.b("ended") || !here(&r) {
            continue;
        }
        let before = r.v.clone();
        let of_this_prompt = !prompt.is_empty() && r.s("prompt") == prompt;
        let known = there
            .iter()
            .find(|t| t.name == r.name)
            .is_some_and(|t| t.b("listed") || main(&r) && (of_this_prompt || t.b("seen")));
        if known && off_the_list(&r, &tasks) {
            r.v["ended"] = json!(true);
        } else {
            if !r.s("task").is_empty() && tasks.contains(r.s("task")) {
                r.v["listed"] = json!(true);
            }
            if main(&r) {
                r.v["seen"] = json!(true);
            }
        }
        if r.v == before {
            continue;
        }
        // One that cannot be written stays open, for the next turn's end.
        if let Err(e) = write_rec(dir, BACKGROUND, &r) {
            say_failure(&e);
        }
    }
    // What the folder holds now, whichever run marked it.
    let (recs, all) = read_known(dir, BACKGROUND);
    let open: Vec<&Rec> = recs.iter().filter(|r| !r.b("ended")).collect();
    let mut again = rerun(dir);
    let lines = strings(&again.v["lines"]).unwrap_or_default();
    if !all || lines.is_empty() || !stops(dir).is_empty() {
        return Ok(None);
    }
    // Run now, its files would be removed again: beside a call on the list, and beside one in flight
    // whose mark is not its own (`judge_batch`).
    let (mut lost, all_lost) = read_known(dir, LOST);
    let in_flight = read_recs(dir, INFLIGHT).into_iter();
    lost.extend(in_flight.filter(|r| refused(dir, r) && !own_mark(dir, r)));
    if !all_lost || lost.iter().any(|r| !r.b("ended")) {
        return Ok(None);
    }
    let (count, reason) = if open.is_empty() {
        let lines: Vec<String> = lines.into_iter().collect();
        let lines = lines.join("; ");
        (
            "told",
            format!("The background commands have ended. Run again now: {lines}"),
        )
    } else if open
        .iter()
        .all(|r| main(r) && here(r) && off_the_list(r, &tasks))
    {
        (
            "looks",
            "The check looks once more for the end of the background commands: end the turn again."
                .to_string(),
        )
    } else {
        return Ok(None);
    };
    let said = again.v[count].as_u64().unwrap_or(0);
    if said >= SAID_MOST {
        return Ok(None);
    }
    // Counted before it is said, so that it is never said without end.
    again.v[count] = json!(said + 1);
    write_rec(dir, "", &again)?;
    Ok(Some(reason))
}

// --- PostToolUse ------------------------------------------------------------------------------

/// What a refusal adds where a generator's new files were removed since the state before was not
/// complete: the names of its `beside`, or that it does not say.
fn incomplete_words(beside: Option<&[String]>) -> String {
    match beside {
        Some(names) => format!(
            "; at the last state the check accepted before this, a process of this run was still there: {}. If it has ended, run the generator again now, with no other call beside it; if not, wait for its end, or report blocked naming it",
            names.join(", ")
        ),
        None => "; the check could not tell whether a process of this run was still there: run the generator again once, then report blocked".into(),
    }
}

fn post(p: &Places, payload: &Value, succeeded: bool) -> Result<(), Fail> {
    let id = super::field(payload, "/tool_use_id");
    let name = rec_name(&id);
    keep_background(p, payload)?;
    // The records of the id, read once: only these go below, and one of a call that asked something
    // else goes on the list first.
    let own: Vec<Rec> = read_recs(&p.dir, INFLIGHT)
        .into_iter()
        .filter(|r| r.call() == name)
        .collect();
    let ends = |r: &Rec| {
        r.tool() == super::field(payload, "/tool_name")
            && if r.is_file_tool() {
                r.s("input") == input_id(p, payload)
            } else {
                r.s("command") == super::command(payload)
            }
    };
    for r in &own {
        if !r.s("asked").is_empty() && !ends(r) {
            lose(&p.dir, r, false)?;
        }
    }
    // Nothing is judged while a stop stands: the person's answer decides. The call has ended.
    if !stops(&p.dir).is_empty() {
        drop_records(&p.dir, &own, false);
        return Ok(());
    }
    drop_records(&p.dir, &own, true);
    let Some(e) = State::load(&p.dir)? else {
        let s = State::take(p, None, &random_id(), &[])?;
        s.save(&p.dir)?;
        return Ok(());
    };
    discard_other_generations(&p.dir, &e.generation)?;
    let tool = super::field(payload, "/tool_name");
    // Issue 2517: a patch has a record per path; every other call has one.
    let mut recs: Vec<Rec> = own
        .into_iter()
        .filter(|r| !r.b("held") && r.s("gen") == e.generation)
        .collect();
    if recs.is_empty() {
        // [r6-2] No record of this generation: a call with no grant, which certifies nothing.
        recs.push(Rec {
            name: format!("x{}", random_id()),
            v: json!({"tool": "Bash", "id": id, "gen": e.generation, "at_ms": now_ms(),
                      "git_only": false, "patches": [], "synthetic": true}),
        });
    }
    for rec in &mut recs {
        note_after(p, &e, rec, payload, succeeded, &tool)?;
    }
    let posted = next_seq(&p.dir);
    for rec in &mut recs {
        if rec.b("synthetic") {
            rec.v["at_seq"] = json!(posted);
        }
        rec.v["posted_seq"] = json!(posted);
        rec.v["posted_ms"] = json!(now_ms());
        rec.v["judged"] = json!(false);
        to_done(&p.dir, rec)?;
        remove_rec(&p.dir, INFLIGHT, &rec.name);
    }
    let verdict = if busy(&p.dir) { Ok(()) } else { judge(p, &e) };
    let shown = |told: fn(&Rec) -> bool| -> Vec<String> {
        let told = recs.iter().filter(|r| succeeded && told(r));
        told.map(Rec::shown).collect()
    };
    let (late, beside) = (shown(unsaid), shown(beside_open));
    // A call's own file that was not put back in this answer is told of beside one that was.
    let is_patch = tool == apply_patch::TOOL;
    let stands = |r: &&Rec| {
        let now = regular_bytes(p, r.s("file")).ok().flatten();
        now.is_some_and(|(_, bytes)| r.s("after") == blob_id(&bytes))
    };
    let other: Vec<String> = match &verdict {
        Ok(()) => shown(unlike),
        Err(_) if succeeded => {
            let told = recs.iter().filter(|r| unlike(r)).filter(stands);
            told.map(Rec::shown).collect()
        }
        Err(_) => Vec::new(),
    };
    let named = late.is_empty();
    let (names, words) = if !late.is_empty() {
        let words = late_words(&late, tool == apply_patch::TOOL);
        (late, words)
    } else if !beside.is_empty() {
        let open: BTreeSet<String> = recs
            .iter()
            .flat_map(|r| strings(&r.v["open"]))
            .flatten()
            .collect();
        let open: Vec<String> = open.into_iter().collect();
        let words = if tool == apply_patch::TOOL {
            patch_open_words(&open)
        } else {
            open_words(&open)
        };
        (beside, words)
    } else if !other.is_empty() {
        let words = if is_patch {
            format!("{UNLIKE_PATCH_WORDS}{PATCH_WAYS}")
        } else {
            UNLIKE_WORDS.to_string()
        };
        (other, words)
    } else {
        return verdict;
    };
    // The refusal of what was put back does not say which file is the call's own.
    let words = if named && verdict.is_err() {
        let names = names.join("; ");
        format!(". Nothing is certified as this call's at {names}{words}")
    } else {
        words
    };
    Err(match verdict {
        Ok(()) => Fail::Refuse(refusal(
            &names.join("; "),
            format!("nothing here is certified as this call's{words}"),
        )),
        Err(Fail::Refuse(mut r)) => {
            r.reason.push_str(&words);
            Fail::Refuse(r)
        }
        Err(Fail::Stop {
            cause,
            paths,
            calls,
            undone,
        }) => Fail::Stop {
            cause,
            paths,
            calls,
            undone: undone + &words,
        },
    })
}

/// Issue 2806: whether the posted record `r` is of a file-tool call that went stale, or that another
/// call's post-hook ended, and whose path does not hold the bytes its input gives, so that the
/// agent is told. Not a file a patch only removes and that is gone, nor a patch that gave a file up
/// to a later one.
fn unsaid(r: &Rec) -> bool {
    r.is_file_tool()
        && (r.b("stale") || r.b("other"))
        && r.v["file"].is_string()
        && !r.b("matches")
        && (r.tool() != apply_patch::TOOL
            || !r.b("given_up") && (r.b("writes") || r.v["after"].is_string()))
}

/// Issue 2824: whether the posted record `r` is of a call whose file holds bytes other than its
/// input gives, beside a call whose end was not seen (`open`), so that the agent is told. Not a
/// NotebookEdit, which certifies nothing in any case; a patch's `open` holds only the commands open
/// in the background, and counts at a path it writes.
fn beside_open(r: &Rec) -> bool {
    r.is_file_tool()
        && r.tool() != "NotebookEdit"
        && (r.tool() != apply_patch::TOOL || r.b("writes"))
        && r.v["after"].is_string()
        && !r.b("matches")
        && strings(&r.v["open"]).is_some_and(|open| !open.is_empty())
}

/// Whether the posted record `r` is of a Write or an Edit with no other call near, or of a patch,
/// whose file does not hold the bytes its input gives, so that the agent is told.
fn unlike(r: &Rec) -> bool {
    let counts = match r.tool() {
        "Write" | "Edit" | "MultiEdit" => !r.b("beside") && !r.b("bash_seen"),
        apply_patch::TOOL => r.b("writes") && !r.b("given_up"),
        _ => false,
    };
    counts && r.v["after"].is_string() && !r.b("matches") && !r.b("placed_over")
}

/// What the agent is told of such a call.
const UNLIKE_WORDS: &str = ". Its file does not hold the bytes the check can tell to be its own. Look at the file, then write the whole file, as it is meant to be, with the Write tool, before you commit it: an Edit of it would start from these bytes, and the push refuses them. Told so again for the same file, report blocked naming it";

/// What the agent is told of such a patch, before `PATCH_WAYS`.
const UNLIKE_PATCH_WORDS: &str = ". Its file does not hold the bytes the check can tell to be the patch's own. Look at the file before you commit it. ";

/// The ways to a certificate that need no tool but a patch and git.
const PATCH_WAYS: &str = "Write it whole, as it is meant to be, with one patch (Add File, which replaces the file that is there). An Add that leaves the file as it was does not count: a file that is already as it is meant to be is first removed with a patch of its own (Delete File), and added once it is gone. Not so for a file that is executable or a link, that has a line that must not end in a plain LF, or that is too long for one patch (64 KiB): where HEAD holds it, undo with patches all that `git diff HEAD -- <file>` shows, until it shows nothing, and then make the change again with a patch. Where neither can be done (HEAD does not hold it, or its line ends do not come back), report blocked naming it. Any other patch of the file as it is now would start from these bytes, and the push refuses them. Told so again for the same file, report blocked naming it";

/// Issue 2824: what the agent is told of a call beside the calls `open`. A Write's own bytes are
/// certified whatever is open, so the way out does not wait for them.
fn open_words(open: &[String]) -> String {
    format!(
        ". Its file does not hold the bytes the check can tell to be its own, and an earlier call whose end was not seen may have written them: {}. This check or a later one may put the file back. Look at the file: if the change is missing, make it again; if it is there, write the whole file with the Write tool, which counts also while that call is open, or the push refuses it",
        open.join("; ")
    )
}

/// What the agent is told of a patch beside the background commands `open`. A patch's own bytes are
/// certified whatever is open, so the way out does not wait for their end.
fn patch_open_words(open: &[String]) -> String {
    format!(
        ". Its file does not hold the bytes the check can tell to be the patch's own, and a command still open in the background may have written them: {}. Look at the file before you commit it. {PATCH_WAYS}",
        open.join("; ")
    )
}

/// Issue 2806: what the agent is told of the late calls `names`, with `by_patch` in the ways a patch
/// has.
fn late_words(names: &[String], by_patch: bool) -> String {
    let whole = if by_patch {
        format!("it needs a certificate before you commit it. {PATCH_WAYS}")
    } else {
        "write the whole file with the Write tool, or the push refuses it".to_string()
    };
    format!(
        ". This call ended more than a minute after it began, or not with the input it began with, and its file does not hold the bytes the check can tell to be its own: {}. An earlier check may have undone it. Look at the file: if the change is missing, make it again; if it is there, {whole}",
        names.join("; ")
    )
}

/// Notes in `rec` what its call left: a file tool's bytes at its path, certified when they are its
/// own, or what a git-only step left at the paths of the batch.
fn note_after(
    p: &Places,
    e: &State,
    rec: &mut Rec,
    payload: &Value,
    succeeded: bool,
    tool: &str,
) -> Result<(), Fail> {
    if rec.is_file_tool()
        && !rec.b("synthetic")
        && let Some(rel) = rec.v["file"].as_str().map(str::to_string)
    {
        {
            // Named for the failure: a record that does not say, one of `place` too, did not fail.
            rec.v["failed"] = json!(!succeeded);
            rec.v["other"] = json!(rec.s("input") != input_id(p, payload));
            let now = regular_bytes(p, &rel)?;
            // Issue 2824: nothing is the call's own where `place` put approved bytes since it began.
            let matches = !rec.b("placed_over")
                && !rec.b("other")
                && now.as_ref().is_some_and(|(_, b)| {
                    if rec.tool() == apply_patch::TOOL {
                        rec.v["leaves"].as_str() == Some(blob_id(b).as_str())
                    } else {
                        expected_bytes(p, rec, payload).as_ref() == Some(b)
                    }
                });
            match &now {
                Some((kind, bytes)) => {
                    let raw = blob_id(bytes);
                    keep_blob(&p.dir, &raw, bytes)?;
                    rec.v["after"] = json!(raw);
                    rec.v["after_kind"] = json!(kind.name());
                    // A file tool's own bytes are those its input gives.
                    // Issue 2517: a patch that left a path as it was vouches for nothing there, nor
                    // for what stands where it removed a file, nor for anything once it gave a file
                    // up to a later patch.
                    let by_patch = rec.tool() == apply_patch::TOOL;
                    let untouched = by_patch
                        && (!rec.b("writes") || rec.s("before") == raw || rec.b("given_up"));
                    if succeeded && matches && tool != "NotebookEdit" && !untouched {
                        let clean = clean_id(p, &rel, bytes)?;
                        let is_edit = tool == "Edit" || tool == "MultiEdit" || rec.b("derived");
                        let source = is_edit
                            .then(|| {
                                Some((
                                    rec.v["source"]["raw"].as_str()?.to_string(),
                                    rec.v["source"]["clean"].as_str()?.to_string(),
                                ))
                            })
                            .flatten();
                        // An Edit of no recorded source certifies nothing: its start is unknown.
                        if !is_edit || source.is_some() {
                            append_cert(&p.dir, &Cert { raw, clean, source })?;
                        }
                    }
                }
                None => rec.v["after"] = Value::Null,
            }
            rec.v["matches"] = json!(matches);
        }
    }
    // Issue 2200: a git-only step records what it left at each path a file-tool call of the
    // batch wrote, as it recorded at its start what it found there.
    if rec.b("git_only") && !rec.b("synthetic") {
        rec.v["left"] = Value::Object(pending_files(p, &e.generation)?);
        rec.v["succeeded"] = json!(succeeded);
    }
    // Whether a generator's run is one after which it need not run again (`ran_again`).
    if rec.b("generator") {
        rec.v["succeeded"] = json!(succeeded && is_generators(p, rec, payload));
    }
    Ok(())
}

/// Whether the post-hook `payload` is of the run of a generator the record `r` holds, by its line and
/// the folder it ran in (`generator`): an id may name another call's.
fn is_generators(p: &Places, r: &Rec, payload: &Value) -> bool {
    let tree = p.tree.display().to_string();
    super::field(payload, "/tool_name") == "Bash"
        && super::command(payload) == r.s("command")
        && super::worker_boundary::payload_cwd("Bash", payload, &tree)
            .is_ok_and(|cwd| Path::new(&cwd) == p.tree)
}

/// Issue 2200: what is now at each path a posted file-tool record of `generation`, not judged
/// yet, names (`Info` as JSON), for a git-only step's `found` and `left`.
fn pending_files(p: &Places, generation: &str) -> Result<serde_json::Map<String, Value>, String> {
    let mut out = serde_json::Map::new();
    let recs: Vec<Rec> = read_recs(&p.dir, DONE)
        .into_iter()
        .filter(|f| f.is_file_tool() && f.s("gen") == generation)
        .collect();
    if recs.is_empty() {
        return Ok(out);
    }
    let root = Dir::open_root(&p.tree)?;
    for f in &recs {
        if let Some(rel) = f.v["file"].as_str()
            && !out.contains_key(rel)
        {
            let (info, bytes) = probe(&root, rel, None)?;
            // Issue 2878: a reversal of the batch may start from them (`reversed`).
            if let (Some(raw), Some(bytes)) = (&info.raw, &bytes) {
                keep_blob(&p.dir, raw, bytes)?;
            }
            out.insert(rel.to_string(), info.json());
        }
    }
    Ok(out)
}

/// Issue 2200: whether the git-only records of the batch posted after the file-tool record `r`
/// carry `rel` from `r`'s after-bytes to `now` with no write between them, each finding what the
/// one before left; the record that last changed it, which must accept it, with what it found and
/// what it left.
fn git_chain<'a>(
    r: &Rec,
    git_recs: &[&'a Rec],
    bash: &[&Rec],
    rel: &str,
    now: &Info,
) -> Option<(&'a Rec, Info, Info)> {
    // A regular file's bytes carry the chain; an exec bit alone does not break it, as judging
    // accepts an exec bit alone.
    let same = |a: &Info, b: &Info| {
        a.same(b)
            || matches!(a.kind, Kind::File | Kind::Exec)
                && matches!(b.kind, Kind::File | Kind::Exec)
                && a.raw == b.raw
    };
    let posted = r.posted_order()?;
    let mut prev = Info {
        kind: Kind::from(r.s("after_kind")),
        raw: Some(r.v["after"].as_str()?.to_string()),
        tuple: None,
    };
    let mut later: Vec<&&Rec> = git_recs
        .iter()
        .filter(|g| g.posted_order().is_some_and(|t| t > posted))
        .collect();
    later.sort_by_key(|g| g.posted_order().unwrap_or((0, 0)));
    let mut changed = None;
    for g in later {
        let found = Info::from_json(g.v["found"].get(rel)?);
        let left = Info::from_json(g.v["left"].get(rel)?);
        if !same(&found, &prev) || overlapped(g, bash) {
            return None;
        }
        if !same(&left, &found) {
            changed = Some((*g, found, left.clone()));
        }
        prev = left;
    }
    if same(&prev, now) { changed } else { None }
}

/// Issue 2200: whether another Bash call of the batch may have run while the git step `g` ran,
/// so that what `g` left may be that call's write: one that started before `g` ended and ended
/// after `g` started, or one that started before `g` ended and never posted (a call marked
/// refused is not in the batch).
fn overlapped(g: &Rec, bash: &[&Rec]) -> bool {
    let (Some(start), Some(end)) = (g.at_order(), g.posted_order()) else {
        return true;
    };
    bash.iter().filter(|o| o.name != g.name).any(|o| {
        let at = o.at_order().unwrap_or((0, 0));
        match o.posted_order() {
            Some(posted) => at < end && posted > start,
            None => at < end,
        }
    })
}

/// The bytes the file-tool call's own input determines, if they can be told.
fn expected_bytes(p: &Places, rec: &Rec, payload: &Value) -> Option<Vec<u8>> {
    let input = &payload["tool_input"];
    match rec.tool() {
        "Write" => {
            let content = input["content"].as_str()?;
            match rec.v["mark"].as_str()? {
                "" => Some(content.as_bytes().to_vec()),
                _ if content.starts_with('\u{feff}') => None,
                "utf-8" => Some([&[0xef, 0xbb, 0xbf], content.as_bytes()].concat()),
                "utf-16le" => Some(
                    std::iter::once(0xfeff)
                        .chain(content.encode_utf16())
                        .flat_map(u16::to_le_bytes)
                        .collect(),
                ),
                _ => None,
            }
        }
        "Edit" if rec.v["source"].is_object() => {
            let source = bytes_of(p, rec.v["source"]["raw"].as_str()?).ok()?;
            let source = String::from_utf8(source).ok()?;
            let (old, new) = (input["old_string"].as_str()?, input["new_string"].as_str()?);
            let all = input["replace_all"].as_bool().unwrap_or(false);
            // Where no form tells the bytes, only a replacement that stays inside its line, or in a
            // file with no CR, is the plain one.
            edit_by_forms(&source, old, new, all)
                .or_else(|| {
                    let plain = !old.is_empty()
                        && !new.is_empty()
                        && !format!("{old}{new}").contains(['\r', '\n'])
                        && source.contains(old);
                    plain.then(|| {
                        if all {
                            source.replace(old, new)
                        } else {
                            source.replacen(old, new, 1)
                        }
                    })
                })
                .map(String::into_bytes)
        }
        "Edit" | "MultiEdit" => {
            let edits: Vec<&Value> = if rec.tool() == "Edit" {
                vec![input]
            } else {
                input["edits"].as_array()?.iter().collect()
            };
            let mut text = match rec.v["source"]["raw"].as_str() {
                Some(raw) => String::from_utf8(bytes_of(p, raw).ok()?).ok()?,
                None => String::new(),
            };
            let had_source = rec.v["source"].is_object();
            for (i, e) in edits.iter().enumerate() {
                let old = e["old_string"].as_str()?;
                let new = e["new_string"].as_str()?;
                if old.is_empty() {
                    // Only a first edit of a file that was not there may create it.
                    if had_source || i > 0 {
                        return None;
                    }
                    text = new.to_string();
                    continue;
                }
                if !text.contains(old) {
                    return None;
                }
                text = if e["replace_all"].as_bool().unwrap_or(false) {
                    text.replace(old, new)
                } else {
                    text.replacen(old, new, 1)
                };
            }
            Some(text.into_bytes())
        }
        _ => None,
    }
}

/// `source` edited as Claude Code's Edit does it in the three forms measured for Issue 2794, which
/// combine: a file whose every line ends in CRLF is edited with LF and written back with CRLF;
/// straight quotes stand for the file's curly ones, and those given in `new` are made curly; and
/// a text replaced by nothing takes the newline after it too. `None` where the forms do not tell
/// the bytes (mixed line ends, a text that is there in more than one way): judged as before then.
/// A form computed wrongly gives bytes the file does not hold, so it accepts nothing.
fn edit_by_forms(source: &str, old: &str, new: &str, all: bool) -> Option<String> {
    let ends = source.matches("\r\n").count();
    let crlf = ends > 0;
    if old.is_empty()
        || old.contains('\r')
        || new.contains('\r')
        || source.matches('\r').count() != ends
        || (crlf && source.matches('\n').count() != ends)
    {
        return None;
    }
    let text = if crlf {
        source.replace("\r\n", "\n")
    } else {
        source.to_string()
    };
    let (found, new) = if text.contains(old) {
        (old.to_string(), new.to_string())
    } else {
        let found = curly_match(&text, old, all)?;
        let new = curled(new, &found);
        (found, new)
    };
    let with_newline = format!("{found}\n");
    let taken = if new.is_empty() && !found.ends_with('\n') && text.contains(&with_newline) {
        if !all && text.matches(&found).count() != 1 {
            return None;
        }
        with_newline
    } else {
        found
    };
    let out = if all {
        text.replace(&taken, &new)
    } else {
        text.replacen(&taken, &new, 1)
    };
    Some(if crlf { out.replace('\n', "\r\n") } else { out })
}

/// A curly quote read as its straight one.
fn straight(c: char) -> char {
    match c {
        '\u{201c}' | '\u{201d}' => '"',
        '\u{2018}' | '\u{2019}' => '\'',
        c => c,
    }
}

/// The text of `text` that is `old` once the curly quotes of `text` are read as straight: the one
/// place there is, or with `all` every place, when all hold the same text. An `old` with a curly
/// quote of its own is not one of the forms.
fn curly_match(text: &str, old: &str, all: bool) -> Option<String> {
    if old.chars().any(|c| straight(c) != c) {
        return None;
    }
    // The text with straight quotes, and where each of its bytes stands in `text`.
    let mut plain = String::with_capacity(text.len());
    let mut stands = Vec::with_capacity(text.len() + 1);
    for (at, c) in text.char_indices() {
        plain.push(straight(c));
        stands.resize(plain.len(), at);
    }
    stands.push(text.len());
    let first = old.chars().next()?.len_utf8();
    let mut found: Option<&str> = None;
    for (at, _) in plain.match_indices(old) {
        let here = &text[stands[at]..stands[at + old.len()]];
        // `match_indices` passes over a place that starts inside this one; it would end before
        // `end`, so the search for it stays as long as the text it is in.
        let mut end = plain.len().min(at + 2 * old.len() - 1);
        while !plain.is_char_boundary(end) {
            end -= 1;
        }
        let overlapped = plain[at + first..end].contains(old);
        if overlapped || found.is_some_and(|f| !all || f != here) {
            return None;
        }
        found = Some(here);
    }
    found.map(str::to_string)
}

/// `new` with its straight quotes made curly, of each kind that `found` holds a curly one of: one
/// opens at the start, after white space, or after an opening bracket, and closes otherwise.
fn curled(new: &str, found: &str) -> String {
    let double = found.contains(['\u{201c}', '\u{201d}']);
    let single = found.contains(['\u{2018}', '\u{2019}']);
    let mut before: Option<char> = None;
    new.chars()
        .map(|c| {
            let opens = before.is_none_or(|b| b.is_whitespace() || "([{".contains(b));
            before = Some(c);
            match (c, opens) {
                ('"', true) if double => '\u{201c}',
                ('"', false) if double => '\u{201d}',
                ('\'', true) if single => '\u{2018}',
                ('\'', false) if single => '\u{2019}',
                _ => c,
            }
        })
        .collect()
}

// --- Judging ----------------------------------------------------------------------------------

/// What a forbidden path is put back to.
enum Target {
    /// E's kind and bytes.
    E(Info),
    /// A file tool's after-bytes.
    After(String, Kind),
}

/// `judge_batch`, with the file-tool calls it may have undone said in a stop's refusal too.
fn judge(p: &Places, e: &State) -> Result<(), Fail> {
    let mut undone = String::new();
    judge_batch(p, e, &mut undone).map_err(|fail| match fail {
        Fail::Stop {
            cause,
            paths,
            calls,
            ..
        } => Fail::Stop {
            cause,
            paths,
            calls,
            undone,
        },
        refused => refused,
    })
}

/// Issue 2794: the words that name the file-tool calls `calls` on the paths a check put back, each
/// one it knows: which of them are lost it does not tell, since one name too many costs a look.
fn undone_words(calls: &[String]) -> String {
    if calls.is_empty() {
        return String::new();
    }
    format!(
        ". These file-tool calls may be undone; look at the file and make each missing one again, one at a time: {}",
        calls.join("; ")
    )
}

/// Issue 2874: the form of each step that writes a file past the file tools, named where the check
/// undid such a write. The rules (`roles/worker/rules.md`) do not repeat all of it.
const FORMS: &str = "a formatter runs only in its check form (`cargo fmt --all -- --check`, or the like), and each change it shows is made with the Edit tool; a code generator writes into $TMPDIR, and each file it makes is written in place with the Write tool; a file from .makiba-keep/ is written in place with the Write tool, not copied or moved (a moved one is gone from both places: write it again, or report blocked when you no longer have its text); a file handed over with transfer reaches a tracked path only with `place`";

/// Judges the batch (every record in `done/` and every stale record not judged yet) against E:
/// restores what no rule accepts, and replaces E. `undone` gets the words that name the file-tool
/// calls on the paths put back.
fn judge_batch(p: &Places, e: &State, undone: &mut String) -> Result<(), Fail> {
    let (done, all_done) = read_known(&p.dir, DONE);
    let (in_flight, all_in_flight) = read_known(&p.dir, INFLIGHT);
    let (background, all_background) = read_known(&p.dir, BACKGROUND);
    let stale: Vec<Rec> = in_flight
        .iter()
        .filter(|r| r.b("stale") && !r.b("judged") && !refused(&p.dir, r))
        .cloned()
        .collect();
    let batch: Vec<&Rec> = done.iter().chain(stale.iter()).collect();
    // The last file-tool call of the batch per path, by when its post-hook ran. Issue 2824: not one
    // that began before `place` put approved bytes there, which stay.
    let mut last: BTreeMap<String, &Rec> = BTreeMap::new();
    for r in batch
        .iter()
        .filter(|r| r.is_file_tool() && r.posted_order().is_some() && !r.b("placed_over"))
    {
        if let Some(rel) = r.v["file"].as_str() {
            let newer = last.get(rel).is_none_or(|o| {
                o.posted_order().unwrap_or((0, 0)) <= r.posted_order().unwrap_or((0, 0))
            });
            if newer {
                last.insert(rel.to_string(), r);
            }
        }
    }
    // Issue 2343: a new file a file tool wrote is taken into the next E, so that a later Bash
    // change of it is judged as one of a tracked file; it is judged only from the next batch on.
    // Issue 2956: also where a failed call found no file after an earlier call wrote it.
    let mut wrote = last.clone();
    for (rel, r) in &mut wrote {
        if r.b("failed")
            && !r.v["after"].is_string()
            && let Some((earlier, _)) = left_before(&batch, r, rel, &Info::absent())
        {
            *r = earlier;
        }
    }
    let mut added = added_paths(p, e, &wrote);
    let mut e_paths: Vec<String> = e.files.keys().cloned().collect();
    e_paths.extend(added.iter().filter(|a| !e.files.contains_key(*a)).cloned());
    let mut c = State::take(p, Some(e), &e.generation, &e_paths)?;
    c.keep_added(&added);
    let root = Dir::open_root(&p.tree)?;
    // Issue 2364: the ids a forward kept patch may put back.
    let certs: BTreeSet<String> = certified(&p.dir)
        .into_iter()
        .flat_map(|c| [c.raw, c.clean])
        .collect();
    let git_recs: Vec<&&Rec> = batch.iter().filter(|r| r.b("git_only")).collect();
    let git_recs_flat: Vec<&Rec> = git_recs.iter().map(|r| **r).collect();
    // Every Bash call that may still run counts beside a git step too: an unposted record an
    // earlier batch already judged stale, unless a hook refused the call.
    let running: Vec<&Rec> = in_flight
        .iter()
        .filter(|r| r.tool() == "Bash" && !refused(&p.dir, r))
        .filter(|r| !batch.iter().any(|b| b.name == r.name))
        .collect();
    let bash_recs: Vec<&Rec> = batch
        .iter()
        .filter(|r| r.tool() == "Bash")
        .copied()
        .chain(running)
        .collect();
    // Issue 2956: a file-tool call that failed vouches for nothing where a command may have written
    // too: what stands at its path is judged as if the call had not been. With none near, it is
    // what the call left before it failed, and stays, with no certificate.
    // A record that cannot be read may be a command's, and the mark of a refused command may be of
    // an earlier call of its id.
    // Each call on the list counts as one more command, and so does each in flight whose mark is not
    // its own; one that has ended in one check only (`finish`).
    let (mut lost, all_lost) = read_known(&p.dir, LOST);
    let marked: Vec<Rec> = in_flight
        .iter()
        .filter(|r| !r.b("counted") && refused(&p.dir, r) && !own_mark(&p.dir, r))
        .cloned()
        .collect();
    lost.extend(marked.iter().map(|r| as_lost(r, false)));
    if !all_lost {
        lost.push(unknown());
    }
    let none_lost = lost.is_empty();
    let lost_over = lost.iter().all(|r| r.b("ended"));
    let mut bash_recs = bash_recs;
    bash_recs.extend(&lost);
    let all_read = all_done && all_in_flight && all_background && all_lost;
    let in_flight_bash = in_flight.iter().any(|r| r.tool() == "Bash");
    let command_near =
        in_flight_bash || !bash_recs.is_empty() || !background.is_empty() || !all_read;
    // The call's own record may say so too.
    let failed = |r: &Rec| r.b("failed") && (command_near || r.b("bash_seen") || r.b("bash_open"));
    // Issue 2878: E is what a git step found only when no other git step may have run since E.
    let only_step = none_lost && bash_recs.iter().filter(|r| r.b("git_only")).count() == 1;
    // Issue 2878: whether a step that applies a kept patch may have run, stale ones too. Beside it no
    // new file is a generator's, and a merge conflict vouches for no bytes, at any path: the paths
    // read from a patch may miss one git writes. A call on the list may have been one.
    let patching = !none_lost
        || bash_recs.iter().any(|r| {
            r.b("git_only") && strings(&r.v["patches"]).is_none_or(|patches| !patches.is_empty())
        });
    let mut head_tree: Option<BTreeMap<String, (String, String)>> = None;
    let mut forbidden: Vec<(String, Target)> = Vec::new();
    for (rel, ef) in &e.files {
        let cf = c.files.get(rel).cloned().unwrap_or_else(Info::absent);
        // What stood there before the last call, where that one failed: what an earlier call left,
        // else E's.
        let last_failed = last.get(rel).filter(|r| failed(r));
        let earlier = last_failed.and_then(|r| left_before(&batch, r, rel, ef));
        let stood = earlier.as_ref().and_then(|(_, left)| left.as_ref());
        let stood = stood.unwrap_or(ef);
        // What a refusal puts back: an earlier call's bytes only where they were its own, else E's.
        // Others may be a command's, also of one its record does not tell of. Beside a call on the
        // list a certificate has to name them too.
        let named = |o: &Rec| o.v["after"].as_str().is_none_or(|a| certs.contains(a));
        let own = earlier.as_ref().filter(|(o, _)| gave(o));
        let kept = own.is_some_and(|(o, _)| none_lost || named(o));
        let back = if kept { stood } else { ef };
        // An earlier call that is refused whatever stands there now is refused still.
        if matches!(earlier, Some((_, None))) {
            forbidden.push((rel.clone(), Target::E(ef.clone())));
            continue;
        }
        // So is this one, for bytes that were not its own with a Bash call in its span. An earlier
        // call's own come back.
        if last_failed.is_some_and(|r| !r.b("matches") && r.b("bash_seen")) {
            forbidden.push((rel.clone(), Target::E(back.clone())));
            continue;
        }
        // So do those a failed call that is not refused for them found unchanged: it brings back
        // what it found with no earlier call too. Not beside a call on the list.
        let found = none_lost
            && last_failed.is_some_and(|r| {
                r.v["after"].is_string() && r.v["after"].as_str() == stood.raw.as_deref()
            });
        let back = if found { stood } else { back };
        // What a failed call found at its end keeps nothing there: judged below, as with no call.
        let by_failed = last_failed.is_some_and(|r| {
            matches!(cf.kind, Kind::File | Kind::Exec) && cf.raw.as_deref() == r.v["after"].as_str()
        });
        if let Some(r) = last.get(rel).filter(|_| !by_failed) {
            // [r6-1] Bytes other than the input's, with a Bash call in the call's span.
            if !r.b("matches") && r.b("bash_seen") {
                forbidden.push((rel.clone(), Target::E(ef.clone())));
                continue;
            }
            // [r7-2] A deletion, or an exec bit alone, is accepted first.
            if cf.kind == Kind::Absent {
                continue;
            }
            let target = match r.v["after"].as_str() {
                Some(after)
                    if cf.raw.as_deref() == Some(after)
                        && matches!(cf.kind, Kind::File | Kind::Exec) =>
                {
                    continue;
                }
                Some(_) if last_failed.is_some() => Target::E(back.clone()),
                // Beside a call on the list only the bytes a call's input gives, and a certificate
                // names, are put back.
                Some(_) if !(none_lost || gave(r) && named(r)) => Target::E(ef.clone()),
                Some(after) => Target::After(after.to_string(), Kind::from(r.s("after_kind"))),
                // Issue 2956: an earlier call's bytes made again are refused all the same, so that
                // the index is looked at too: also where E's come back in their place.
                None if cf.same(ef) && (own.is_none() || cf.same(stood)) => continue,
                None => Target::E(back.clone()),
            };
            // Issue 2200: git-only steps after the file tool's call that alone carried the path
            // to what it is now; the last that changed it is asked as in a batch of its own.
            // Asked of what the step left, with the exec bit it left.
            let accepted = match git_chain(r, &git_recs_flat, &bash_recs, rel, &cf) {
                Some((g, found, left)) => {
                    let found = Some(&found);
                    let head = &mut head_tree;
                    git_accepts(p, &root, g, rel, found, &left, &c, head, &certs, patching)?
                }
                None => false,
            };
            if !accepted {
                forbidden.push((rel.clone(), target));
                continue;
            }
            // Issue 2956: a chain that starts from what a failed call found is not enough.
            if last_failed.is_none() {
                continue;
            }
        }
        if cf.same(stood) || cf.kind == Kind::Absent {
            continue;
        }
        let exec_only = matches!(cf.kind, Kind::File | Kind::Exec)
            && matches!(stood.kind, Kind::File | Kind::Exec)
            && cf.raw == stood.raw;
        if exec_only {
            continue;
        }
        let chain = earlier
            .as_ref()
            .and_then(|(o, _)| git_chain(o, &git_recs_flat, &bash_recs, rel, &cf));
        let mut accepted = match chain {
            Some((g, found, left)) => {
                let head = &mut head_tree;
                let found = Some(&found);
                git_accepts(p, &root, g, rel, found, &left, &c, head, &certs, patching)?
            }
            None => false,
        };
        // After an earlier call only that chain counts, as it does with no failed call.
        for r in git_recs.iter().filter(|_| earlier.is_none()) {
            let before = only_step.then_some(ef);
            let head = &mut head_tree;
            if git_accepts(p, &root, r, rel, before, &cf, &c, head, &certs, patching)? {
                accepted = true;
                break;
            }
        }
        if !accepted {
            forbidden.push((rel.clone(), Target::E(back.clone())));
        }
    }
    // Issue 2364: a file new since E that no file-tool call of the batch wrote is kept only when a
    // git step of the batch accepts it, and then held as a file tool's new file is; otherwise it
    // is removed. Issue 2956: nor is one a file tool's where every call on it failed.
    let by_call: BTreeSet<&str> = batch
        .iter()
        .filter(|r| r.is_file_tool() && r.posted_order().is_some() && !failed(r))
        .map(|r| r.s("file"))
        .collect();
    let mut written = last.clone();
    written.retain(|rel, _| by_call.contains(rel.as_str()));
    let mut made: Vec<String> = Vec::new();
    let mut kept_new: Vec<String> = Vec::new();
    // A path under a folder git ignored whole at E is older than the batch unless a Bash call
    // other than a git-only step may have written it; then it cannot be told, and the run stops,
    // as for a new name that is not UTF-8, which cannot be probed or removed. Issue 2846: unless
    // the loss of an ignore file no commit holds showed it: then it is left, unjudged and with no
    // certificate, so that the push still refuses it.
    let any_writer = bash_recs.iter().any(|r| !r.b("git_only"));
    // Only in a batch that added nothing to git: any other may have brought a shown file into the
    // index or a branch by a way this check does not list, and is judged as before Issue 2846.
    let lost = match &e.ignore_files {
        Some(files) if added_nothing(e, &c) => files.lost(&root),
        _ => BTreeSet::new(),
    };
    // The files the paths of the index and of HEAD lead to: a shown file git holds by another
    // name, one the filesystem takes for the same, is one of them. Issue 2867: `None` when one of
    // them cannot be looked up, so that no shown file can be told not to be git's.
    let held: Option<BTreeSet<(u64, u64)>> = if lost.is_empty() {
        None
    } else {
        let head = match &c.head {
            Some(h) => tree_names(p, h)?,
            None => Vec::new(),
        };
        let found: std::io::Result<Vec<_>> = c
            .index_names
            .iter()
            .chain(&head)
            .map(|name| own_inode(p, name))
            .collect();
        found.ok().map(|f| f.into_iter().flatten().collect())
    };
    // The paths a kept patch of a git-only step names.
    let patched: BTreeSet<String> = git_recs
        .iter()
        .filter(|r| !r.b("stale"))
        .flat_map(|r| [strings(&r.v["patches"]), strings(&r.v["forward"])])
        .flatten()
        .flatten()
        .flat_map(|patch| patch_paths(p, &patch))
        .collect();
    // Issue 2365: a new file is a declared generator's only when every Bash call that may have
    // written it is a declared generator or a git-only step that applies no kept patch (Issue 2878),
    // and one is a generator. Issue 2824: one
    // whose end was not seen vouches for a day, though its record stays. None vouches while the
    // record of a background command stands, its own too.
    let no_background = background.is_empty() && all_background;
    let now = now_ms();
    let vouches =
        |r: &&Rec| r.b("generator") && (r.posted_order().is_some() || !r.older(now, DAY_MS));
    let generator_ran = all_done
        && all_in_flight
        && no_background
        && bash_recs.iter().any(vouches)
        && bash_recs
            .iter()
            .all(|r| r.b("generator") || r.b("git_only"));
    // Its new files are told only against a state that was complete when it was taken.
    let complete = e.beside.as_ref().is_some_and(Vec::is_empty);
    let by_generator = generator_ran && !patching && complete;
    // Issue 2824: nor is it the generator's when a file tool's call of the batch, or one whose end
    // was not seen, is on it, by whatever name: the bytes may be that call's.
    let file_recs: Vec<&Rec> = done
        .iter()
        .chain(in_flight.iter().filter(|r| !refused(&p.dir, r)))
        .filter(|r| r.is_file_tool())
        .collect();
    let by_file_tool = |rel: &str| {
        let mut touches = vec![rel.to_string()];
        touches.extend(inode_of(p, rel));
        file_recs.iter().any(|r| r.on_file_now(p, &touches))
    };
    // A path under a folder git listed whole at E as untracked (a nested repository) was there,
    // unseen, before the batch: what a generator shows of it is not what it wrote.
    let under_opaque = |rel: &str| {
        e.others.as_ref().is_some_and(|o| {
            o.iter()
                .any(|d| d.ends_with('/') && rel.starts_with(d.as_str()))
        })
    };
    let mut generated: Vec<String> = Vec::new();
    // Issue 2867: a file shown under a folder git ignored whole at E, whose shown name may be
    // another's: `new_paths`, which compares names as shown, cannot tell it. One whose name is not
    // UTF-8 can never be judged; any other is judged below when no writer ran, as every file under
    // such a folder is.
    let whole = |rel: &str| {
        let ignored = e.ignored.iter().flatten();
        ignored
            .filter(|d| d.ends_with('/'))
            .any(|d| rel.starts_with(d.as_str()))
    };
    let mut untold: BTreeSet<String> = c
        .unclear_others
        .iter()
        .filter(|n| any_writer || std::str::from_utf8(n).is_err())
        .filter(|n| !e.unclear.contains(&n.escape_ascii().to_string()))
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .filter(|rel| whole(rel))
        .collect();
    for (rel, ignored_folder) in new_paths(e, &c, &written) {
        if untold.contains(&rel) {
            continue;
        }
        if c.odd.contains(&rel) {
            untold.insert(rel);
            continue;
        }
        // A nested repository is one entry, ending in `/`.
        let shown_by_loss =
            ignored_folder.as_ref().is_some_and(|f| lost.contains(f)) && !rel.ends_with('/');
        // Whether git is told not to hold the file, by any name.
        let by_loss = shown_by_loss
            && match (&held, own_inode(p, rel.as_bytes())) {
                (_, Ok(None)) => continue,
                (Some(held), Ok(Some(file))) => !held.contains(&file),
                _ => false,
            };
        // Issue 2867: before a git step is asked, which knows nothing of the file's other names.
        if shown_by_loss && !by_loss && any_writer {
            untold.insert(rel);
            continue;
        }
        // Issue 2846: only a patch's name could make a git step accept it, so one that is left is
        // not read: a build folder may be large, and hold files that cannot be opened.
        if by_loss && !patched.contains(&rel) {
            continue;
        }
        let cf = match c.files.get(&rel) {
            Some(i) => i.clone(),
            None => probe(&root, &rel, None)?.0,
        };
        if cf.kind == Kind::Absent {
            continue;
        }
        let mut accepted = false;
        let absent = Info::absent();
        for r in &git_recs {
            let before = only_step.then_some(&absent);
            let head = &mut head_tree;
            if git_accepts(p, &root, r, &rel, before, &cf, &c, head, &certs, patching)? {
                accepted = true;
                break;
            }
        }
        if accepted {
            if !c.index.contains_key(&rel) {
                kept_new.push(rel);
            }
        } else if ignored_folder.is_some() {
            // Its bytes may be older than the batch, shown by a change of the ignore rules: never
            // a generator's (Issue 2365).
            if any_writer && !by_loss {
                untold.insert(rel);
            }
        } else if by_generator
            && matches!(cf.kind, Kind::File | Kind::Exec)
            && !c.index.contains_key(&rel)
            && !under_opaque(&rel)
            && !by_file_tool(&rel)
        {
            kept_new.push(rel.clone());
            generated.push(rel);
        } else {
            made.push(rel.clone());
            forbidden.push((rel, Target::E(Info::absent())));
        }
    }
    if !untold.is_empty() {
        let untold: Vec<String> = untold.into_iter().collect();
        let cause = format!(
            "a new file the check cannot judge: {} (a name that is not UTF-8, or a file under a folder git ignored before, while a Bash call ran and the ignore rules changed)",
            untold.join(", ")
        );
        return Err(Fail::stop(cause, untold, calls_of(&batch)));
    }
    // Issue 2365: a declared generator's new file leaves the run as a file tool's would.
    for rel in &generated {
        if let Some((_, bytes)) = regular_bytes(p, rel)? {
            let raw = blob_id(&bytes);
            let clean = clean_id(p, rel, &bytes)?;
            append_cert(
                &p.dir,
                &Cert {
                    raw,
                    clean,
                    source: None,
                },
            )?;
        }
    }
    if generator_ran && made.is_empty() {
        ran_again(&p.dir, &batch);
    }
    if !kept_new.is_empty() {
        added.extend(kept_new.iter().cloned());
        e_paths.extend(kept_new);
        c = State::take(p, Some(&c), &e.generation, &e_paths)?;
        c.keep_added(&added);
    }
    let keep_made = e.keep_missing && !c.keep_missing;
    if forbidden.is_empty() && !keep_made {
        return finish(p, c, &done, &stale, &background, marked);
    }
    // Restore, then tell whether the change went past the worktree.
    let mut paths: Vec<String> = forbidden.iter().map(|(r, _)| r.clone()).collect();
    // Issue 2794: every file-tool call on those paths that the batch holds or that is still in
    // flight, which an earlier batch may have judged before it wrote. One marked refused is named
    // too: the mark may be an earlier call's of that id, and one name too many costs a look.
    let named: Vec<String> = done
        .iter()
        .chain(in_flight.iter())
        .filter(|r| r.is_file_tool() && paths.iter().any(|rel| rel == r.s("file")))
        .map(Rec::shown)
        .collect();
    *undone = undone_words(&named);
    for (rel, target) in &forbidden {
        restore(p, &root, rel, target)?;
    }
    if keep_made {
        paths.push(format!("{}/", super::tracked_write::KEEP));
        let keep = p.tree.join(super::tracked_write::KEEP);
        if std::fs::remove_dir(&keep).is_err() {
            return Err(Fail::stop(
                "a Bash call made the missing keep folder and put files in it".into(),
                paths,
                calls_of(&batch),
            ));
        }
    }
    let mut past = past_worktree(p, e, &c, &forbidden)?;
    // Issue 2453: new files no file tool wrote that the batch only staged (no commit) are taken
    // out of the index too, and the call is refused as one that made them; the run goes on.
    let staged = if past {
        staged_new(e, &c, &forbidden, &made)
    } else {
        None
    };
    let mut unstage_failed: Option<String> = None;
    if let Some(news) = &staged
        && let Err(why) = unstage(p, news)
    {
        unstage_failed = Some(why);
    }
    let mut after = State::take(p, Some(&c), &e.generation, &e_paths)?;
    after.keep_added(&added);
    if staged.is_some() && unstage_failed.is_none() {
        if after.head != e.head || past_worktree(p, e, &after, &forbidden)? {
            unstage_failed = Some("the index or HEAD still differs from before the call".into());
        } else {
            past = false;
        }
    }
    finish(p, after, &done, &stale, &background, marked)?;
    // Issue 2874: a program may have written, and no declared generator is to be run again: its own
    // words say how, and `FORMS` would contradict them.
    let name_forms = no_background
        && batch.iter().any(|r| r.tool() == "Bash" && !r.b("git_only"))
        && !batch.iter().any(|r| r.b("generator"));
    if past {
        if name_forms {
            undone.push_str(&format!(
                ". Once the run goes on: {FORMS}; and stage or commit nothing in the call that runs such a program"
            ));
        }
        let mut cause = format!(
            "a Bash call changed what git tracks past the worktree (the index or a commit holds {})",
            paths.join(", ")
        );
        if let Some(why) = unstage_failed {
            cause.push_str(&format!(
                "; taking the new files out of the index failed: {why}"
            ));
        }
        return Err(Fail::stop(cause, paths, calls_of(&batch)));
    }
    let calls = calls_of(&batch);
    // Issue 2794: with no Bash call in the batch, no Bash call is blamed, and where a file-tool
    // call is known the write is not said to be outside any.
    let bash = batch.iter().any(|r| r.tool() == "Bash");
    let matched = if bash || named.is_empty() {
        calls.join("; ")
    } else {
        "a write on the path of the file-tool calls named here".to_string()
    };
    let who = if bash {
        "this Bash call changed or made"
    } else {
        "something the check cannot tell to be a file tool's own changed or made"
    };
    let mut why = format!(
        "{who} {}, which git tracks, a file tool wrote, or no file tool wrote; the change is undone (a new file is removed); write such a file only with the Write tool or the Edit tool{undone}",
        paths.join(", ")
    );
    if name_forms {
        why.push_str(&format!(". The form of each such step: {FORMS}"));
    }
    // Issue 2364: what a forward kept patch put back, and what a program may have made.
    let by_patch = |forward: bool| {
        let live = git_recs.iter().filter(|r| !r.b("stale"));
        live.flat_map(|r| {
            let ahead = strings(&r.v["forward"]).unwrap_or_default();
            let all = strings(&r.v["patches"]).unwrap_or_default();
            all.into_iter()
                .filter(move |patch| ahead.contains(patch) == forward)
        })
        .any(|patch| {
            let names = patch_paths(p, &patch);
            forbidden.iter().any(|(rel, _)| names.contains(rel))
        })
    };
    if by_patch(true) {
        why.push_str(". A kept patch put back with `git apply` must give back the bytes a file tool wrote; a file the base changed since the patch was kept cannot get them back this way: edit it again with the file tools; for any other file, make the change again with the Edit tool or the Write tool");
    }
    // Issue 2878.
    if by_patch(false) {
        why.push_str(". A file named here that a kept patch taken out with `git apply -R` names did not hold bytes the check can tell to be what the patch leaves there; it is back at the bytes the check last accepted, or those the last file-tool call left, and may hold the change again: look at it, and take the change out with the Edit tool");
    }
    // The generators' lines to run again, those of the batch and those of the background commands.
    let held_back: BTreeSet<String> = batch
        .iter()
        .filter(|r| r.b("generator"))
        .map(|r| r.s("command").trim().to_string())
        .chain(background.iter().map(|r| r.s("line").to_string()))
        .filter(|line| !no_background && !line.is_empty())
        .collect();
    let may_run = "a call whose end the check did not see may have made them, and may still run: report blocked naming the generator, and run it again once this terminal was started anew";
    if !made.is_empty() && !held_back.is_empty() {
        why.push_str(&format!(". Removed as new files: {}", made.join(", ")));
        // With every background command over, only the call on the list is left to wait for.
        if !lost_over && all_background && background.iter().all(|r| r.b("ended")) {
            why.push_str(&format!("; {may_run}{}", keep_lines(&p.dir, held_back)));
        } else {
            why.push_str(&held_back_words(
                &p.dir,
                &background,
                all_background,
                held_back,
            ));
            if !lost_over {
                why.push_str(&format!(". Also, {may_run}"));
            }
        }
    } else if !made.is_empty() && !none_lost && batch.iter().any(|r| r.b("generator")) {
        let words = if lost_over {
            "a call whose end the check did not see may have made them, and is over now: run the generator again, alone"
        } else {
            may_run
        };
        why.push_str(&format!(
            ". Removed as new files: {}; {words}",
            made.join(", ")
        ));
    } else if !made.is_empty() && generator_ran && patching {
        why.push_str(&format!(
            ". Removed as new files: {}; a kept patch was applied or taken out beside the project's declared generator, so the check cannot tell which of the two made them; run the generator again alone, after the git step has ended",
            made.join(", ")
        ));
    } else if !made.is_empty() && generator_ran && !complete {
        why.push_str(&format!(
            ". Removed as new files: {}{}",
            made.join(", "),
            incomplete_words(e.beside.as_deref())
        ));
    } else if !made.is_empty() {
        let elsewhere = if name_forms {
            " and it cannot write into $TMPDIR instead"
        } else {
            ""
        };
        why.push_str(&format!(
            ". Removed as new files no file tool wrote: {}; if a program you ran made one (a generator, a snapshot test){elsewhere}, report blocked naming it, and do not work around the refusal",
            made.join(", ")
        ));
    }
    if let Some(news) = &staged {
        why.push_str(&format!(
            ". Also taken out of the index: {} (no commit held them); the run goes on. Stage only files the Write tool or the Edit tool wrote",
            news.join(", ")
        ));
        if let Err(e) = write_undone(&p.dir, news, &calls) {
            why.push_str(&format!(
                ". The record of this undo could not be written ({e}); say so in your next report"
            ));
        }
    }
    Err(Fail::Refuse(refusal(&matched, why)))
}

/// Issue 2956: whether the bytes the call `r` left are its own: those its input gives, and for a
/// patch, not ones that stood there before it nor in a file it gave up to a later patch.
fn gave(r: &Rec) -> bool {
    let untouched = r.tool() == apply_patch::TOOL
        && (!r.b("writes") || r.b("given_up") || r.v["before"] == r.v["after"]);
    r.b("matches") && !untouched
}

/// Issue 2956: the last file-tool call of the batch that ended before the failed call `r`, and did
/// not fail, with what is to stand at `rel` after it: what it left, or `ef`, E's, where it left no
/// file, as with no failed call; `None` where a command in its span may have written what it left,
/// which is put back to the state E with no failed call too.
fn left_before<'a>(
    batch: &[&'a Rec],
    r: &Rec,
    rel: &str,
    ef: &Info,
) -> Option<(&'a Rec, Option<Info>)> {
    let earlier: &Rec = batch
        .iter()
        .filter(|o| o.is_file_tool() && o.s("file") == rel && !o.b("failed") && !o.b("placed_over"))
        .filter(|o| o.posted_order().is_some() && o.posted_order() < r.posted_order())
        .max_by_key(|o| o.posted_order())?;
    if !earlier.b("matches") && earlier.b("bash_seen") {
        return Some((earlier, None));
    }
    let left = match earlier.v["after"].as_str() {
        Some(after) => Info {
            kind: Kind::from(earlier.s("after_kind")),
            raw: Some(after.to_string()),
            tuple: None,
        },
        None => ef.clone(),
    };
    Some((earlier, Some(left)))
}

/// Issue 2846: whether nothing came into git between `e` and `c`: no index entry that `e` did not
/// hold, HEAD on the same branch and commit, and no local branch added or moved. What left the
/// index, or a branch deleted, adds nothing. Not when either state does not tell.
fn added_nothing(e: &State, c: &State) -> bool {
    match (&e.in_git, &c.in_git) {
        (Some(before), Some(now)) => now.is_subset(before),
        _ => false,
    }
}

/// Issue 2364: the paths new since E, by the untracked files git lists and the index, that no
/// file-tool call of the batch wrote: not in E's files, index or untracked files, not a file git
/// ignored at E (there before a change of the ignore rules), not the keep folder or under it, not
/// a gitlink nor under one; each with the folder git ignored whole at E that it lies under, if any,
/// so that it may be older than the batch. An older state with no lists of untracked and ignored
/// files judges only the index's.
fn new_paths(e: &State, c: &State, last: &BTreeMap<String, &Rec>) -> Vec<(String, Option<String>)> {
    let keep = super::tracked_write::KEEP;
    let gitlinks: Vec<&String> = c
        .index
        .iter()
        .chain(e.index.iter())
        .filter(|(_, es)| es.iter().any(|(m, ..)| m == "160000"))
        .map(|(k, _)| k)
        .collect();
    let untracked = match (&e.others, &e.ignored, &c.others) {
        (Some(_), Some(_), Some(now)) => now.iter().collect(),
        _ => Vec::new(),
    };
    let ignored_file = |rel: &str| e.ignored.as_ref().is_some_and(|ig| ig.contains(rel));
    let ignored_folder = |rel: &str| {
        e.ignored.as_ref().and_then(|ig| {
            ig.iter()
                .find(|d| d.ends_with('/') && rel.starts_with(d.as_str()))
                .cloned()
        })
    };
    let mut out: Vec<(String, Option<String>)> = untracked
        .into_iter()
        .chain(c.index.keys())
        .filter(|rel| !e.files.contains_key(*rel) && !e.index.contains_key(*rel))
        .filter(|rel| e.others.as_ref().is_none_or(|o| !o.contains(*rel)))
        .filter(|rel| !ignored_file(rel))
        .filter(|rel| !last.contains_key(*rel))
        .filter(|rel| rel.split('/').next() != Some(keep))
        .filter(|rel| {
            !gitlinks.iter().any(|g| {
                *rel == *g
                    || rel
                        .strip_prefix(g.as_str())
                        .is_some_and(|r| r.starts_with('/'))
            })
        })
        .map(|rel| (rel.clone(), ignored_folder(rel)))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The Bash calls of the batch, as shown.
fn calls_of(batch: &[&Rec]) -> Vec<String> {
    let mut v: Vec<String> = batch
        .iter()
        .filter(|r| r.tool() == "Bash")
        .map(|r| {
            let c = r.s("command");
            if c.is_empty() {
                "a call with no record".to_string()
            } else {
                c.to_string()
            }
        })
        .collect();
    if v.is_empty() {
        v.push("a write made outside any recorded call".into());
    }
    v
}

/// E replaced by `s`; the batch's records gone, and those of `background` and of the list that have
/// ended; those of `marked`, in flight with a mark not their own, that have ended noted as counted;
/// copies nothing names removed.
fn finish(
    p: &Places,
    s: State,
    done: &[Rec],
    stale: &[Rec],
    background: &[Rec],
    marked: Vec<Rec>,
) -> Result<(), Fail> {
    s.save(&p.dir)?;
    remove_ended(&p.dir, LOST);
    // The record stays, and says for itself that a command was near.
    for mut r in marked.into_iter().filter(|r| r.b("ended")) {
        r.v["counted"] = json!(true);
        write_rec(&p.dir, INFLIGHT, &r)?;
    }
    for r in background.iter().filter(|r| r.b("ended")) {
        remove_rec(&p.dir, BACKGROUND, &r.name);
    }
    for r in done {
        remove_rec(&p.dir, DONE, &r.name);
    }
    for r in stale {
        // Issue 2824: nothing is left to wait for.
        if r.b("ended") {
            remove_rec(&p.dir, INFLIGHT, &r.name);
            continue;
        }
        let mut r = r.clone();
        r.v["judged"] = json!(true);
        write_rec(&p.dir, INFLIGHT, &r)?;
    }
    let mut named: BTreeSet<String> = s.files.values().filter_map(|i| i.raw.clone()).collect();
    for sub in [INFLIGHT, DONE] {
        for r in read_recs(&p.dir, sub) {
            named.extend(r.v["after"].as_str().map(str::to_string));
            named.extend(r.v["source"]["raw"].as_str().map(str::to_string));
        }
    }
    for f in std::fs::read_dir(p.dir.join(BLOBS))
        .into_iter()
        .flatten()
        .flatten()
    {
        let n = f.file_name().to_string_lossy().into_owned();
        if !named.contains(&n) {
            let _ = std::fs::remove_file(f.path());
        }
    }
    Ok(())
}

/// `tree_of` of the HEAD of `c`, read once and kept in `head_tree`.
fn head_blobs<'a>(
    p: &Places,
    c: &State,
    head_tree: &'a mut Option<BTreeMap<String, (String, String)>>,
) -> Result<&'a BTreeMap<String, (String, String)>, String> {
    if head_tree.is_none() {
        *head_tree = Some(match &c.head {
            Some(h) => tree_of(p, h)?,
            None => BTreeMap::new(),
        });
    }
    Ok(head_tree.as_ref().expect("read above"))
}

/// Whether the git-only record `r` accepts what is at `rel` now, `before` being what was there before
/// the step, where the check knows it. `certs` holds the raw and clean ids of the run's certified lines;
/// `patching` says whether a step that applies a kept patch, this one or another, may have run.
#[allow(clippy::too_many_arguments)]
fn git_accepts(
    p: &Places,
    root: &Dir,
    r: &Rec,
    rel: &str,
    before: Option<&Info>,
    cf: &Info,
    c: &State,
    head_tree: &mut Option<BTreeMap<String, (String, String)>>,
    certs: &BTreeSet<String>,
    patching: bool,
) -> Result<bool, String> {
    let entries = c.index.get(rel).cloned().unwrap_or_default();
    if !patching && entries.iter().any(|(_, _, s)| *s > 0) {
        return Ok(true);
    }
    // An id does not tell a regular file from a link whose target is the same text.
    let regular = |i: &Info| matches!(i.kind, Kind::File | Kind::Exec);
    let mut patches = r.v["patches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    let named = !r.b("stale") && patches.any(|patch| patch_paths(p, patch).contains(rel));
    // Issue 2364, and Issue 2878 for a reversal: a kept patch keeps bytes a file tool wrote; else
    // the index's or HEAD's, or those a lone reversal leaves, below.
    if named && regular(cf) {
        if cf.raw.as_deref().is_some_and(|raw| certs.contains(raw)) {
            return Ok(true);
        }
        if let (_, Some(bytes)) = probe(root, rel, None)?
            && certs.contains(&clean_id(p, rel, &bytes)?)
        {
            return Ok(true);
        }
    }
    if as_git_holds(p, root, rel, cf, c, head_tree)? {
        return Ok(true);
    }
    // Only the patch the pre-hook read, by a call that did not fail.
    let patch = match r.v["reversal"]["patch"].as_str() {
        Some(patch) if named && regular(cf) && r.b("succeeded") => patch_bytes(p, patch)
            .filter(|b| r.v["reversal"]["id"].as_str() == Some(blob_id(b).as_str())),
        _ => None,
    };
    let (Some(before), Some(patch)) = (before, patch) else {
        return Ok(false);
    };
    let left = reversed(p, rel, before, &patch)?;
    Ok(left.is_some_and(|left| regular(&left) && left.raw == cf.raw))
}

/// Issue 2878: what git's own reversal of `patch` leaves at `rel` where `before` was, worked out in
/// a folder of the check's own, so that nothing another call writes in the worktree has a part in
/// it. `None` when that cannot be told.
fn reversed(p: &Places, rel: &str, before: &Info, patch: &[u8]) -> Result<Option<Info>, String> {
    let bytes = match before.kind {
        Kind::File | Kind::Exec => {
            let kept = before.raw.as_deref().and_then(|raw| bytes_of(p, raw).ok());
            let Some(bytes) = kept else {
                return Ok(None);
            };
            Some(bytes)
        }
        Kind::Absent => None,
        Kind::Link | Kind::Other => return Ok(None),
    };
    no_filter(p)?;
    // One name: the check holds its lock, and a folder a killed check left is removed here.
    let at = Places {
        dir: p.dir.clone(),
        git: p.git.clone(),
        tree: p.dir.join(REVERSAL),
    };
    let failed = |e: std::io::Error| format!("{}: {e}", at.tree.display());
    let clear = || match std::fs::remove_dir_all(&at.tree) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(e)),
        _ => Ok(()),
    };
    clear()?;
    let left = reversed_in(&at, rel, bytes, patch);
    clear()?;
    left
}

/// `reversed`, in the empty place `at`, which the caller clears whatever comes of it.
fn reversed_in(
    at: &Places,
    rel: &str,
    bytes: Option<Vec<u8>>,
    patch: &[u8],
) -> Result<Option<Info>, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", at.tree.display());
    let file = at.tree.join(rel);
    std::fs::create_dir_all(file.parent().unwrap_or(&at.tree)).map_err(failed)?;
    if let Some(bytes) = bytes {
        std::fs::write(&file, bytes).map_err(failed)?;
    }
    // `--include` takes a pattern: the name's own characters stand for themselves.
    let mut include = "--include=".to_string();
    for ch in rel.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[') {
            include.push('\\');
        }
        include.push(ch);
    }
    match git(at, &["apply", "-R", &include, "-"], Some(patch), true)? {
        (0, _) => Ok(Some(probe(&Dir::open_root(&at.tree)?, rel, None)?.0)),
        _ => Ok(None),
    }
}

/// Whether what is at `rel` now is what the index or HEAD holds there.
fn as_git_holds(
    p: &Places,
    root: &Dir,
    rel: &str,
    cf: &Info,
    c: &State,
    head_tree: &mut Option<BTreeMap<String, (String, String)>>,
) -> Result<bool, String> {
    let entries = c.index.get(rel).cloned().unwrap_or_default();
    let mut candidates: Vec<(String, String)> = entries
        .iter()
        .filter(|(_, _, s)| *s == 0)
        .map(|(m, b, _)| (m.clone(), b.clone()))
        .collect();
    if let Some(t) = head_blobs(p, c, head_tree)?.get(rel) {
        candidates.push(t.clone());
    }
    let mode = cf.kind.mode();
    let fitting: Vec<&(String, String)> = candidates.iter().filter(|(m, _)| m == mode).collect();
    if fitting.is_empty() {
        return Ok(false);
    }
    if fitting
        .iter()
        .any(|(_, b)| cf.raw.as_deref() == Some(b.as_str()))
    {
        return Ok(true);
    }
    if cf.kind == Kind::Link {
        return Ok(false);
    }
    // [r3-3] What git checked out with its conversions: the clean id of the bytes on disk.
    let (_, bytes) = probe(root, rel, None)?;
    let Some(bytes) = bytes else {
        return Ok(false);
    };
    let clean = clean_id(p, rel, &bytes)?;
    Ok(fitting.iter().any(|(_, b)| *b == clean))
}

/// Whether a forbidden path's own index or HEAD-tree entry changed between E and C: its bytes may
/// be staged or committed, which the hook does not undo.
fn past_worktree(
    p: &Places,
    e: &State,
    c: &State,
    forbidden: &[(String, Target)],
) -> Result<bool, String> {
    let mut e_tree = None;
    let mut c_tree = None;
    for (rel, _) in forbidden {
        if e.index.get(rel) != c.index.get(rel) {
            return Ok(true);
        }
        if e.head != c.head {
            if e_tree.is_none() {
                e_tree = Some(match &e.head {
                    Some(h) => tree_of(p, h)?,
                    None => BTreeMap::new(),
                });
                c_tree = Some(match &c.head {
                    Some(h) => tree_of(p, h)?,
                    None => BTreeMap::new(),
                });
            }
            let (et, ct) = (e_tree.as_ref().unwrap(), c_tree.as_ref().unwrap());
            if et.get(rel) != ct.get(rel) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Issue 2453: the forbidden paths whose index entry changed between E and C, when HEAD did not
/// move and each of them is a new file no file tool wrote (`made`) that E's index did not hold
/// and C's index holds as one stage-0 entry that is not a gitlink: an addition to the index only,
/// which the hook can take back. `None` when any such path is not of that kind, or none is.
fn staged_new(
    e: &State,
    c: &State,
    forbidden: &[(String, Target)],
    made: &[String],
) -> Option<Vec<String>> {
    if e.head != c.head {
        return None;
    }
    let changed: Vec<String> = forbidden
        .iter()
        .map(|(rel, _)| rel)
        .filter(|rel| e.index.get(*rel) != c.index.get(*rel))
        .cloned()
        .collect();
    let only_added = |rel: &String| {
        made.contains(rel)
            && !e.index.contains_key(rel)
            && matches!(c.index.get(rel).map(Vec::as_slice),
                Some([(mode, _, 0)]) if mode != "160000")
    };
    (!changed.is_empty() && changed.iter().all(only_added)).then_some(changed)
}

/// Issue 2453: removes the index entries of `paths`, which `update-index` reads as literal names
/// (not pathspecs), run with no configuration but the run's own.
fn unstage(p: &Places, paths: &[String]) -> Result<(), String> {
    let mut input = Vec::new();
    for rel in paths {
        input.extend_from_slice(rel.as_bytes());
        input.push(0);
    }
    match git(
        p,
        &["update-index", "--force-remove", "-z", "--stdin"],
        Some(&input),
        true,
    )? {
        (0, _) => Ok(()),
        (code, _) => Err(format!("git update-index exited {code}")),
    }
}

/// Puts `rel` back to `target`, through folder handles that follow no link.
fn restore(p: &Places, root: &Dir, rel: &str, target: &Target) -> Result<(), Fail> {
    let fail = |why: String| {
        Fail::stop(
            format!("{rel} cannot be restored: {why}"),
            vec![rel.to_string()],
            Vec::new(),
        )
    };
    let (dir, name) = match parent_of(root, rel) {
        Ok(Some(x)) => x,
        Ok(None) => return Err(fail("a folder above it is missing".into())),
        Err(true) => return Err(fail("a folder above it is not a folder".into())),
        Err(false) => return Err(fail("its folders cannot be read".into())),
    };
    let (kind, raw) = match target {
        Target::E(i) => (i.kind, i.raw.clone()),
        Target::After(raw, kind) => (*kind, Some(raw.clone())),
    };
    let tmp = CString::new(format!(".makiba-restore-{}", random_id())).expect("no NUL");
    let rename = |dir: &Dir| -> Result<(), Fail> {
        // SAFETY: renameat within one folder handle owned here.
        let rc = unsafe {
            libc::renameat(
                dir.0.as_raw_fd(),
                tmp.as_ptr(),
                dir.0.as_raw_fd(),
                name.as_ptr(),
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: as above.
            unsafe { libc::unlinkat(dir.0.as_raw_fd(), tmp.as_ptr(), 0) };
            return Err(fail(format!("cannot put it in place: {err}")));
        }
        Ok(())
    };
    match kind {
        Kind::File | Kind::Exec => {
            let raw = raw.ok_or_else(|| fail("no bytes are known".into()))?;
            let bytes = bytes_of(p, &raw).map_err(fail)?;
            let mode = if kind == Kind::Exec { 0o755 } else { 0o644 };
            // SAFETY: openat creating a new name in a folder handle owned here.
            let fd = unsafe {
                libc::openat(
                    dir.0.as_raw_fd(),
                    tmp.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    mode as libc::c_uint,
                )
            };
            if fd < 0 {
                return Err(fail(std::io::Error::last_os_error().to_string()));
            }
            // SAFETY: just opened, owned here.
            let mut f = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
            f.write_all(&bytes).map_err(|e| fail(e.to_string()))?;
            // SAFETY: fchmod on an fd owned here (the umask may have narrowed the mode).
            unsafe { libc::fchmod(f.as_raw_fd(), mode) };
            drop(f);
            rename(&dir)
        }
        Kind::Link => {
            let raw = raw.ok_or_else(|| fail("no target is known".into()))?;
            let target = bytes_of(p, &raw).map_err(fail)?;
            let t =
                CString::new(target).map_err(|_| fail("the link's target holds a NUL".into()))?;
            // SAFETY: symlinkat in a folder handle owned here.
            if unsafe { libc::symlinkat(t.as_ptr(), dir.0.as_raw_fd(), tmp.as_ptr()) } != 0 {
                return Err(fail(std::io::Error::last_os_error().to_string()));
            }
            rename(&dir)
        }
        Kind::Absent => match dir.stat(&name) {
            Err(libc::ENOENT) => Ok(()),
            Ok(st) if st.st_mode & libc::S_IFMT == libc::S_IFDIR => {
                Err(fail("a folder stands where nothing was".into()))
            }
            _ => {
                // SAFETY: unlinkat of a name in a folder handle owned here.
                if unsafe { libc::unlinkat(dir.0.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                    return Err(fail(std::io::Error::last_os_error().to_string()));
                }
                Ok(())
            }
        },
        Kind::Other => Err(fail("what was there cannot be made again".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record of a background command of the main session `s`, of the prompt `p1`, whose task is
    /// `b1`, with the fields `more`.
    fn background(dir: &Path, at_ms: u64, more: Value) {
        let mut v = json!({
            "task": "b1", "command": "cargo test", "session": "s", "prompt": "p1",
            "agent": false, "at_ms": at_ms, "line": "",
        });
        for (k, m) in more.as_object().unwrap() {
            v[k] = m.clone();
        }
        let name = "one".to_string();
        write_rec(dir, BACKGROUND, &Rec { name, v }).unwrap();
    }

    fn one_of(dir: &Path) -> Rec {
        let recs = read_recs(dir, BACKGROUND);
        assert_eq!(recs.len(), 1);
        recs.into_iter().next().unwrap()
    }

    /// A list counts only against what was there before its own run of the hook began.
    #[test]
    fn a_turns_end_counts_what_was_there_before_it_began() {
        let stop = |tasks: &[&str], prompt: &str| {
            let tasks: Vec<Value> = tasks.iter().map(|t| json!({ "id": t })).collect();
            json!({"hook_event_name": "Stop", "session_id": "s", "prompt_id": prompt,
                   "background_tasks": tasks})
        };
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let sub = json!({"agent": true});
        // A record made since the run began, and a mark made since.
        for (was, now, prompt) in [
            (None, json!({}), "p1"),
            (Some(json!({})), json!({"seen": true}), "p2"),
            (Some(sub), json!({"agent": true, "listed": true}), "p1"),
        ] {
            let there = was.map(|was| {
                background(dir, 1_000, was);
                one_of(dir)
            });
            let there: Vec<Rec> = there.into_iter().collect();
            background(dir, 1_000, now.clone());
            turn_ended(dir, &stop(&[], prompt), &there).unwrap();
            assert!(!one_of(dir).b("ended"), "{now}: since");
            background(dir, 1_000, now.clone());
            turn_ended(dir, &stop(&[], prompt), &[one_of(dir)]).unwrap();
            assert!(one_of(dir).b("ended"), "{now}: before");
        }
    }

    /// Every state has an answer of its own to whether it is complete, asked before the rest of it
    /// is read, and gives it back when it is loaded.
    #[test]
    fn each_state_says_for_itself_whether_it_is_complete() {
        let temp = tempfile::tempdir().unwrap();
        let tree = temp.path().join("tree");
        let dir = temp.path().join("dir");
        let git = temp.path().join("git");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let made = std::process::Command::new("git")
            .args(["init", "-q", "--separate-git-dir"])
            .args([&git, &tree])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status();
        assert!(made.unwrap().success());
        let p = Places { dir, git, tree };
        let mut before: Option<State> = None;
        let answers = [
            Some(vec![]),
            Some(vec!["sh".to_string()]),
            None,
            Some(vec![]),
        ];
        for (n, answer) in answers.into_iter().enumerate() {
            let rel = format!("{n}.txt");
            let state = State::take_beside(&p, before.as_ref(), "g", &[], || {
                std::fs::write(p.tree.join(&rel), "x\n").unwrap();
                answer.clone()
            })
            .unwrap();
            assert_eq!(state.beside, answer);
            assert!(state.others.as_ref().unwrap().contains(&rel), "{rel}");
            state.save(&p.dir).unwrap();
            let loaded = State::load(&p.dir).unwrap().unwrap();
            assert_eq!(loaded.beside, answer);
            before = Some(loaded);
        }
        // What is no list of names is not known, never an empty list.
        let at = p.dir.join(STATE);
        let mut saved = read_object(&at).unwrap();
        for malformed in [
            json!([null]),
            json!(["sh", 1]),
            json!({}),
            json!(""),
            json!(false),
        ] {
            saved["beside"] = malformed.clone();
            std::fs::write(&at, saved.to_string()).unwrap();
            let loaded = State::load(&p.dir).unwrap().unwrap();
            assert_eq!(loaded.beside, None, "{malformed}");
        }
    }

    /// The lines are kept for a turn's end also where every background command has ended.
    #[test]
    fn a_generators_line_is_kept_with_every_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        for ended in [false, true] {
            background(dir, now_ms(), json!({ "ended": ended }));
            let line = format!("./generate {ended}");
            let words = held_back_words(dir, &[one_of(dir)], true, [line.clone()].into());
            assert_eq!(words.contains("Run again now"), ended, "{words}");
            let mut r = rerun(dir);
            assert!(strings(&r.v["lines"]).unwrap().contains(&line));
            assert_eq!((&r.v["told"], &r.v["looks"]), (&json!(0), &json!(0)));
            // What the turns' ends said is counted from the last refusal on.
            r.v["told"] = json!(SAID_MOST);
            r.v["looks"] = json!(SAID_MOST);
            write_rec(dir, "", &r).unwrap();
        }
        assert_eq!(strings(&rerun(dir).v["lines"]).unwrap().len(), 2);
    }

    /// A post-hook is of a generator's record only with the generator's own line.
    #[test]
    fn a_post_hook_counts_for_the_line_it_ran() {
        let temp = tempfile::tempdir().unwrap();
        let tree = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::create_dir(tree.join("sub")).unwrap();
        let p = Places {
            dir: tree.join("dir"),
            git: tree.join("git"),
            tree: tree.clone(),
        };
        let r = Rec {
            name: "one".into(),
            v: json!({"command": "./generate"}),
        };
        let of = |tool: &str, command: &str, cwd: &Path| {
            let input = json!({ "command": command });
            let payload = json!({"tool_name": tool, "tool_input": input, "cwd": cwd});
            is_generators(&p, &r, &payload)
        };
        assert!(of("Bash", "./generate", &tree));
        assert!(!of("Bash", "cargo test", &tree));
        assert!(!of("Read", "./generate", &tree));
        assert!(!of("Bash", "./generate", &tree.join("sub")));
    }

    /// A command whose call was in flight at the list, and posted since, ends with its terminal; one
    /// of another call of that id does not.
    #[test]
    fn a_call_that_posts_after_the_list_ends_with_its_terminal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let in_flight = Rec {
            name: "background".into(),
            v: json!({"id": "background", "tool": "Bash", "at_ms": 1_000}),
        };
        write_rec(dir, INFLIGHT, &in_flight).unwrap();
        let open = open_calls(dir);
        remove_rec(dir, INFLIGHT, "background");
        for (began, ended) in [(1_000, true), (1_001, false)] {
            let of = json!({"call": "background", "call_ms": began});
            background(dir, now_ms(), of);
            calls_ended(dir, &open).unwrap();
            assert_eq!(one_of(dir).b("ended"), ended, "{began}");
        }
        // Another command's record, which cannot be read, is not touched.
        std::fs::write(dir.join(BACKGROUND).join("one.json"), "").unwrap();
        calls_ended(dir, &open).unwrap();
        assert!(read_recs(dir, BACKGROUND).is_empty());
    }

    /// The commands of a folder that could not be listed stay open, and the launch is told.
    #[test]
    fn a_folder_that_cannot_be_listed_ends_no_command() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        // Not a folder: it cannot be listed.
        std::fs::write(dir.join(BACKGROUND), "").unwrap();
        let open = open_calls(dir);
        assert_eq!(open.len(), 1, "{open:?}");
        std::fs::remove_file(dir.join(BACKGROUND)).unwrap();
        background(dir, 1_000, json!({}));
        assert!(calls_ended(dir, &open).is_err());
        assert!(!one_of(dir).b("ended"));
        calls_ended(dir, &open_calls(dir)).unwrap();
        assert!(one_of(dir).b("ended"), "the next launch");
    }

    #[test]
    fn blob_ids_are_gits() {
        assert_eq!(blob_id(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(blob_id(b"a\n"), "78981922613b2afb6025042ff6bd878ac1994e85");
        let long = vec![b'x'; 1000];
        assert_eq!(blob_id(&long).len(), 40);
    }

    #[test]
    fn a_folder_whose_shown_name_may_be_another_s_is_not_asked_for() {
        assert_eq!(askable(b"build/"), Some("build/"));
        assert_eq!(askable("\u{e9}/".as_bytes()), Some("\u{e9}/"));
        assert_eq!(askable(b"build"), None, "a file");
        assert_eq!(askable(b":(top)build/"), None, "read as build/");
        // Both are shown as the second.
        assert_eq!(askable(b"b\xff/"), None);
        assert_eq!(askable("b\u{fffd}/".as_bytes()), None);
    }

    #[test]
    fn git_only_lines() {
        let tree = Path::new("/nonexistent-makiba-tree");
        let only = |line: &str| git_only(line, tree, tree);
        let kept = (true, vec![".makiba-keep/x.patch".to_string()]);
        assert!(only("git merge --ff-only origin/makiba/x").0);
        assert!(only("git checkout HEAD~1 -- src/a.rs").0);
        assert!(!only("git reset --hard x && git status").0);
        assert_eq!(only("git apply -R .makiba-keep/x.patch"), kept);
        assert_eq!(only("git apply .makiba-keep/x.patch"), kept);
        assert_eq!(only("git apply ./.makiba-keep/x.patch"), kept);
        assert_eq!(
            only("git apply /nonexistent-makiba-tree/.makiba-keep/x.patch"),
            kept
        );
        assert_eq!(
            git_only("git apply ../.makiba-keep/x.patch", &tree.join("src"), tree),
            kept
        );
        assert!(!only("git apply .makiba-keep/../x.patch").0);
        assert!(!only("git apply .makiba-keep").0);
        assert!(!only("git apply $TMPDIR/x.patch").0);
        assert!(!only("git apply --index .makiba-keep/x.patch").0);
        assert!(!only("git merge x > src/a.rs").0);
        assert!(only("git merge x > /dev/null 2>&1").0);
        assert!(!only("sed -i s/a/b/ f").0);
        assert!(!only("git -c core.hooksPath=x merge y").0);
    }

    #[test]
    fn patch_headers_are_read_byte_for_byte() {
        let patch = b"diff --git a/x b/x\n--- a/plain\n+++ b/plain\n--- a/t \t\n+++ b/t \t\n\
            --- \"a/n\\n\"\n+++ \"b/n\\n\"\n--- \"a/\\303\\251\"\n+++ /dev/null\n";
        let want: BTreeSet<String> = ["x", "plain", "t ", "n\n", "\u{e9}"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(header_paths(patch), want);
        assert!(header_paths(b"--- \"a/bad\\q\"\n").is_empty());
        let set =
            |names: &[&str]| -> BTreeSet<String> { names.iter().map(|s| s.to_string()).collect() };
        // A binary patch has only its `diff --git` line.
        let binary = b"diff --git a/b in b/b in\nindex 1..2 100644\nGIT binary patch\nliteral 3\n";
        assert_eq!(header_paths(binary), set(&["b in"]));
        assert_eq!(
            header_paths(b"diff --git \"a/n\\n\" \"b/n\\n\"\nGIT binary patch\n"),
            set(&["n\n"])
        );
        assert_eq!(
            header_paths(b"diff --git a/x \"b/y\\n\"\n"),
            set(&["x", "y\n"])
        );
        assert_eq!(
            header_paths(b"diff --git a/o b/p\nrename from o\nrename to p\n"),
            set(&["o", "p"])
        );
        // Two different unquoted names cannot be split; their rename lines name them.
        assert!(header_paths(b"diff --git a/o b/p\n").is_empty());
    }

    #[test]
    fn a_certified_edit_is_let_through_only_from_a_trusted_source() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        let certs = vec![Cert {
            raw: b.clone(),
            clean: b.clone(),
            source: Some((a.clone(), a.clone())),
        }];
        assert!(let_through(&certs, &BTreeSet::new()).is_empty());
        let trusted: BTreeSet<String> = [a.clone()].into();
        assert!(let_through(&certs, &trusted).contains(&b));
        let write = Cert {
            raw: c.clone(),
            clean: c.clone(),
            source: None,
        };
        assert!(let_through(&[write], &BTreeSet::new()).contains(&c));
    }
}
