//! A full-suite marker makibad cannot remove shows as an anomaly (Issue 2797).
//!
//! While the marker of a run that does not hold the full-suite grant is there, no run is given the
//! grant (`suite::InTheWay`). makibad tries to remove it on every tick
//! (`Prepare::mend_suite_markers`); this pass reads only what came of that, and touches no file:
//!
//! - a path that failed starts its time, and one that fails again `WAIT` or more later is raised
//!   as `suite_marker_stuck`, with a notice to the secretary;
//! - a path that no longer fails ends its time, and its anomaly is cleared with another notice.
//!   While the folder itself cannot be listed, nothing is known of the files in it;
//! - a repair that could not look (`Mended::Unknown`) changes nothing.
//!
//! What was judged is kept until it is written, and written in order before anything more is
//! judged. What an earlier makibad left open is read from the ledger, so a restart neither raises
//! it again nor forgets it.

use crate::db::writer::NewEvent;
use crate::db::{Result, StateWriter};
use crate::spec::AGENT_SECRETARY;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The anomaly's rule name. It is not one of `anomalies::Rule`, so the anomaly pass leaves it.
pub const RULE: &str = "suite_marker_stuck";
/// How long a path keeps failing before it is an anomaly (a stated choice, not measured).
pub const WAIT: Duration = Duration::from_secs(10);

/// What came of one repair of the markers (`Prepare::mend_suite_markers`).
pub enum Mended {
    /// The ledger or its write lock could not be had, so no marker was looked at.
    Unknown(String),
    Known {
        dir: PathBuf,
        /// Why the folder could not be listed to its end.
        unlisted: Option<String>,
        /// The markers of no holder that could not be removed, and why.
        stuck: Vec<(PathBuf, String)>,
        /// The holders' markers that could not be written. They keep no grant back.
        unwritten: Vec<String>,
    },
}

impl Mended {
    /// Every failure, for the log.
    pub fn result(&self) -> std::result::Result<(), String> {
        let (dir, unlisted, stuck, unwritten) = match self {
            Mended::Unknown(e) => return Err(e.clone()),
            Mended::Known {
                dir,
                unlisted,
                stuck,
                unwritten,
            } => (dir, unlisted, stuck, unwritten),
        };
        let failed: Vec<String> = unlisted
            .iter()
            .map(|e| format!("{}: {e}", dir.display()))
            .chain(stuck.iter().map(|(p, e)| format!("{}: {e}", p.display())))
            .chain(unwritten.iter().cloned())
            .collect();
        match failed.is_empty() {
            true => Ok(()),
            false => Err(failed.join("; ")),
        }
    }
}

enum What {
    /// Why it fails, and whether it is the folder.
    Raised(String, bool),
    Cleared,
}

/// A raise or a clear not written yet.
struct Owed {
    what: What,
    path: String,
    /// When it was seen, and since when the path failed: seconds since the epoch.
    at: f64,
    since: f64,
    /// Every path that kept grants back when this was seen, raised or not yet.
    left: Vec<String>,
}

pub struct SuiteStuck {
    wait: Duration,
    /// Since when each path has failed.
    since: HashMap<String, (Instant, f64)>,
    /// The paths raised and not cleared, once what is owed is written; none until the ledger's are
    /// read.
    open: Option<BTreeSet<String>>,
    owed: VecDeque<Owed>,
}

impl SuiteStuck {
    pub fn new(wait: Duration) -> SuiteStuck {
        SuiteStuck {
            wait,
            since: HashMap::new(),
            open: None,
            owed: VecDeque::new(),
        }
    }

    /// Judges the repair `mended`, done at `now`. While something cannot be read or written, it
    /// goes no further.
    pub fn pass(&mut self, w: &StateWriter, mended: &Mended, now: Instant) -> Result<()> {
        self.write_owed(w)?;
        let mut open = match self.open.take() {
            Some(open) => open,
            None => load_open(w)?,
        };
        if let Mended::Known {
            dir,
            unlisted,
            stuck,
            ..
        } = mended
        {
            let folder = written(dir);
            let failing: Vec<(String, &str, bool)> = unlisted
                .iter()
                .map(|e| (folder.clone(), e.as_str(), true))
                .chain(stuck.iter().map(|(p, e)| (written(p), e.as_str(), false)))
                .collect();
            let over: BTreeSet<String> = open
                .iter()
                .chain(self.since.keys())
                .filter(|p| unlisted.is_none() || **p == folder)
                .filter(|p| !failing.iter().any(|(f, _, _)| f == *p))
                .cloned()
                .collect();
            // What keeps grants back after this repair, whether it is raised yet or not: every
            // notice of this pass names it whole.
            let left: BTreeSet<String> = open
                .iter()
                .filter(|p| !over.contains(*p))
                .chain(failing.iter().map(|(p, _, _)| p))
                .cloned()
                .collect();
            // While something in the way is not raised yet, no clear is written: were that to go
            // before it is raised, nothing would tell that the grant is given again. The ledger
            // holds what waits as raised, so a restart does not lose it.
            let waits = failing.iter().any(|(p, _, _)| {
                !open.contains(p)
                    && self
                        .since
                        .get(p)
                        .is_none_or(|s| now.duration_since(s.0) < self.wait)
            });
            // The raises are written before the clears: a makibad that ends between the two leaves
            // one open in the ledger, whose clear tells of the end.
            for (path, why, is_folder) in failing {
                let since = *self
                    .since
                    .entry(path.clone())
                    .or_insert_with(|| (now, epoch()));
                if now.duration_since(since.0) >= self.wait && open.insert(path.clone()) {
                    let what = What::Raised(why.to_string(), is_folder);
                    self.owe(what, path, Some(since), &left);
                }
            }
            for path in over {
                if waits && open.contains(&path) {
                    continue;
                }
                let since = self.since.remove(&path);
                if open.remove(&path) {
                    self.owe(What::Cleared, path, since, &left);
                }
            }
        }
        self.open = Some(open);
        self.write_owed(w)
    }

    /// Keep `what` until it is written, and say it in the log at once.
    fn owe(
        &mut self,
        what: What,
        path: String,
        since: Option<(Instant, f64)>,
        left: &BTreeSet<String>,
    ) {
        match &what {
            What::Raised(why, _) => eprintln!("makibad: anomaly {RULE}: {path}: {why}"),
            What::Cleared => eprintln!("makibad: anomaly {RULE}, over: {path}"),
        }
        let at = epoch();
        self.owed.push_back(Owed {
            what,
            path,
            at,
            since: since.map_or(at, |s| s.1),
            left: left.iter().cloned().collect(),
        });
    }

    /// Write what is owed, the oldest first, each in a transaction of its own.
    fn write_owed(&mut self, w: &StateWriter) -> Result<()> {
        while let Some(o) = self.owed.front() {
            w.transaction(|w| write(w, o))?;
            self.owed.pop_front();
        }
        Ok(())
    }
}

fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// `path` as the ledger and the notices write it: each byte that is no UTF-8 as `\xNN` and each
/// backslash doubled, so that two paths are never written the same.
fn written(path: &Path) -> String {
    let mut out = String::new();
    for chunk in path.as_os_str().as_bytes().utf8_chunks() {
        out.push_str(&chunk.valid().replace('\\', "\\\\"));
        for byte in chunk.invalid() {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

/// The paths of the rule raised in the ledger with no later clear.
fn load_open(w: &StateWriter) -> Result<BTreeSet<String>> {
    let mut q = w.conn().prepare(
        "SELECT kind, json_extract(payload_json, '$.path') FROM events
         WHERE kind IN ('anomaly_raised', 'anomaly_cleared')
           AND json_extract(payload_json, '$.rule') = ?1 ORDER BY id",
    )?;
    let mut open = BTreeSet::new();
    for row in q.query_map([RULE], |r| <(String, Option<String>)>::try_from(r))? {
        let (kind, Some(path)) = row? else {
            continue;
        };
        if kind == "anomaly_raised" {
            open.insert(path);
        } else {
            open.remove(&path);
        }
    }
    Ok(open)
}

/// The event of `o` and its notice. The caller wraps it in a transaction.
fn write(w: &StateWriter, o: &Owed) -> Result<()> {
    let time = |s: f64| -> rusqlite::Result<String> {
        w.conn().query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'unixepoch')",
            [s],
            |r| r.get(0),
        )
    };
    let (at, since) = (time(o.at)?, time(o.since)?);
    let path = &o.path;
    // The same for the raise and its clear: readers match the two by it.
    let payload: Value = json!({"task_id": null, "rule": RULE, "path": path});
    w.append_event(&NewEvent {
        kind: match o.what {
            What::Raised(..) => "anomaly_raised",
            What::Cleared => "anomaly_cleared",
        },
        actor: Some("makibad"),
        payload: Some(&payload),
        occurred_at: Some(&at),
        ..Default::default()
    })?;
    if !super::notify_gate::decide(RULE).send {
        return Ok(());
    }
    let left = o.left.join(", ");
    const AGAIN: &str =
        "makibad tries again on every tick, with no restart, and tells you when it is over.";
    let body = match &o.what {
        What::Raised(why, false) => format!(
            "Anomaly {RULE}: {path} lets a run start the full suite though its grant is over, and \
             makibad has not been able to remove it since {since}: {why}. Stuck now: {left}. No \
             run is given the full-suite grant while one is there; the runs that asked keep their \
             places. Tell the person: give the folder it lies in back to the user makibad runs \
             as, with read, write and search permission; where that is right already, move what \
             is at that path, that path only, to a place outside the folder. makibad did not make \
             it as it is now and does not know whether it is needed, so nothing is to be deleted. \
             {AGAIN}"
        ),
        What::Raised(why, true) => format!(
            "Anomaly {RULE}: makibad has not been able to list {path}, which holds the permits \
             for full test runs, since {since}: {why}. It cannot tell whether a permit that is \
             over is still there. Stuck now: {left}. No run is given the full-suite grant until \
             that is over; the runs that asked keep their places. Tell the person: keep what is in it, for a permit there may be in \
             use, and make it a folder again that the user makibad runs as owns and can read, \
             write and search. {AGAIN}"
        ),
        What::Cleared if o.left.is_empty() => format!(
            "Anomaly {RULE}, over: {path} is no longer in the way, seen at {at}. The full-suite \
             grant is given again; nobody has to do anything else."
        ),
        What::Cleared => format!(
            "Anomaly {RULE}, over for {path}, seen at {at}. Still stuck: {left}. No run is given \
             the full-suite grant until that is over too."
        ),
    };
    super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::prepare::{Places, Prepare};
    use super::super::suite;
    use super::*;
    use crate::base::BaseDenies;
    use crate::db::writer::RunUpsert;
    use std::ffi::OsStr;

    fn known(stuck: &[&Path]) -> Mended {
        Mended::Known {
            dir: "/s".into(),
            unlisted: None,
            stuck: stuck
                .iter()
                .map(|p| (p.to_path_buf(), "refused".to_string()))
                .collect(),
            unwritten: Vec::new(),
        }
    }

    fn ledger() -> (tempfile::TempDir, StateWriter) {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        (tmp, w)
    }

    /// The events of the rule, as `<kind> <path>`.
    fn events(w: &StateWriter) -> Vec<String> {
        let mut q = w
            .conn()
            .prepare(
                "SELECT kind || ' ' || json_extract(payload_json, '$.path') FROM events
                 WHERE json_extract(payload_json, '$.rule') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([RULE], |r| r.get(0))
            .unwrap()
            .map(std::result::Result::unwrap)
            .collect()
    }

    fn refuse(w: &StateWriter) {
        w.conn()
            .execute_batch(
                "CREATE TRIGGER refuse_event BEFORE INSERT ON events
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
            )
            .unwrap();
    }

    fn allow(w: &StateWriter) {
        w.conn().execute_batch("DROP TRIGGER refuse_event").unwrap();
    }

    const RAISED: &str = "anomaly_raised /s/a";
    const CLEARED: &str = "anomaly_cleared /s/a";

    #[test]
    fn a_raise_or_a_clear_that_could_not_be_written_is_written_later_in_order() {
        let (_tmp, w) = ledger();
        let mut s = SuiteStuck::new(WAIT);
        let (start, a) = (Instant::now(), Path::new("/s/a"));
        let at = |n: u64| start + Duration::from_secs(n);
        s.pass(&w, &known(&[a]), at(0)).unwrap();
        s.pass(&w, &known(&[a]), at(9)).unwrap();
        assert_eq!(events(&w), [""; 0]);
        // The raise fails to be written, and by the next pass the marker is gone.
        refuse(&w);
        assert!(s.pass(&w, &known(&[a]), at(10)).is_err());
        assert!(s.pass(&w, &known(&[]), at(11)).is_err());
        allow(&w);
        s.pass(&w, &known(&[]), at(12)).unwrap();
        assert_eq!(events(&w), [RAISED, CLEARED]);
        // The clear fails to be written, and then the path is stuck again.
        s.pass(&w, &known(&[a]), at(20)).unwrap();
        s.pass(&w, &known(&[a]), at(30)).unwrap();
        refuse(&w);
        assert!(s.pass(&w, &known(&[]), at(31)).is_err());
        allow(&w);
        s.pass(&w, &known(&[a]), at(32)).unwrap();
        s.pass(&w, &known(&[a]), at(42)).unwrap();
        assert_eq!(events(&w), [RAISED, CLEARED, RAISED, CLEARED, RAISED]);
    }

    #[test]
    fn only_a_repair_that_looked_says_that_a_path_is_over() {
        let (_tmp, w) = ledger();
        let mut s = SuiteStuck::new(WAIT);
        let (start, a) = (Instant::now(), Path::new("/s/a"));
        let at = |n: u64| start + Duration::from_secs(n);
        s.pass(&w, &known(&[a]), at(0)).unwrap();
        s.pass(&w, &Mended::Unknown("locked".into()), at(10))
            .unwrap();
        assert_eq!(events(&w), [""; 0], "raised with no failure seen");
        s.pass(&w, &known(&[a]), at(11)).unwrap();
        let unlisted = Mended::Known {
            dir: "/s".into(),
            unlisted: Some("refused".into()),
            stuck: Vec::new(),
            unwritten: Vec::new(),
        };
        s.pass(&w, &unlisted, at(12)).unwrap();
        s.pass(&w, &Mended::Unknown("locked".into()), at(13))
            .unwrap();
        assert_eq!(events(&w), [RAISED]);
        s.pass(&w, &unlisted, at(22)).unwrap();
        assert_eq!(events(&w), [RAISED, "anomaly_raised /s"]);
        let n = notices(&w);
        assert!(n[1].contains("Stuck now: /s, /s/a."), "{}", n[1]);
        s.pass(&w, &known(&[]), at(23)).unwrap();
        assert_eq!(
            events(&w)[2..],
            ["anomaly_cleared /s".to_string(), CLEARED.to_string()]
        );
    }

    fn notices(w: &StateWriter) -> Vec<String> {
        let mut q = w
            .conn()
            .prepare("SELECT body FROM messages WHERE kind = 'notice' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(std::result::Result::unwrap)
            .collect()
    }

    #[test]
    fn each_notice_names_every_path_that_keeps_grants_back() {
        let (_tmp, w) = ledger();
        let mut s = SuiteStuck::new(WAIT);
        let start = Instant::now();
        let at = |n: u64| start + Duration::from_secs(n);
        let (a, b, c) = (Path::new("/s/a"), Path::new("/s/b"), Path::new("/s/c"));
        s.pass(&w, &known(&[a, b]), at(0)).unwrap();
        // Raised together: the first names the second too.
        s.pass(&w, &known(&[a, b]), at(10)).unwrap();
        // The raised ones go while a new one, not raised yet, is in the way.
        s.pass(&w, &known(&[c]), at(11)).unwrap();
        assert_eq!(notices(&w).len(), 2, "a clear before the new one is raised");
        s.pass(&w, &known(&[c]), at(21)).unwrap();
        s.pass(&w, &known(&[]), at(22)).unwrap();
        let n = notices(&w);
        assert_eq!(n.len(), 6, "{n:?}");
        for raised in &n[..2] {
            assert!(raised.contains("Stuck now: /s/a, /s/b."), "{raised}");
        }
        assert!(n[2].contains("Stuck now: /s/c."), "{}", n[2]);
        for over in &n[3..5] {
            assert!(over.contains("Still stuck: /s/c."), "{over}");
            assert!(!over.contains("given again"), "{over}");
        }
        assert!(n[5].contains("given again"), "{}", n[5]);

        // One that is raised is left: its own clear tells of the end.
        s.pass(&w, &known(&[a, b]), at(30)).unwrap();
        s.pass(&w, &known(&[a, b]), at(40)).unwrap();
        s.pass(&w, &known(&[b]), at(41)).unwrap();
        let n = notices(&w);
        assert_eq!(n.len(), 9, "{n:?}");
        assert!(n[8].contains("Still stuck: /s/b."), "{}", n[8]);
        assert!(!n[8].contains("given again"), "{}", n[8]);
    }

    /// A raised one goes while a new one is in the way, which goes before it is raised: the end is
    /// told once nothing is in the way, over a restart and repairs that could not look too.
    #[test]
    fn the_end_is_told_when_the_last_in_the_way_was_never_raised() {
        let (_tmp, w) = ledger();
        let start = Instant::now();
        let at = |n: u64| start + Duration::from_secs(n);
        let (a, c) = (Path::new("/s/a"), Path::new("/s/c"));
        let mut s = SuiteStuck::new(WAIT);
        s.pass(&w, &known(&[a]), at(0)).unwrap();
        s.pass(&w, &known(&[a]), at(10)).unwrap();
        s.pass(&w, &known(&[c]), at(11)).unwrap();
        let mut s = SuiteStuck::new(WAIT);
        s.pass(&w, &known(&[c]), at(15)).unwrap();
        for n in 16..90 {
            s.pass(&w, &Mended::Unknown("locked".into()), at(n))
                .unwrap();
        }
        assert_eq!(events(&w), [RAISED], "over while one is in the way");
        s.pass(&w, &known(&[]), at(90)).unwrap();
        assert_eq!(events(&w), [RAISED, CLEARED]);
        let n = notices(&w);
        assert!(n[1].contains("given again"), "{}", n[1]);
    }

    /// makibad ends in the pass that raises the new one and clears the old, before the first or
    /// the second of the two is written, and the new one is gone by the restart.
    #[test]
    fn the_end_is_told_over_a_stop_between_a_raise_and_a_clear() {
        let raise = "CREATE TRIGGER refuse_event BEFORE INSERT ON events
                     WHEN NEW.kind = 'anomaly_raised'
                     BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;";
        let clear = "CREATE TRIGGER refuse_event BEFORE INSERT ON events
                     WHEN NEW.kind = 'anomaly_cleared'
                     BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;";
        for refused in [raise, clear] {
            let (_tmp, w) = ledger();
            let start = Instant::now();
            let at = |n: u64| start + Duration::from_secs(n);
            let (a, c) = (Path::new("/s/a"), Path::new("/s/c"));
            let mut s = SuiteStuck::new(WAIT);
            s.pass(&w, &known(&[a]), at(0)).unwrap();
            s.pass(&w, &known(&[a]), at(10)).unwrap();
            s.pass(&w, &known(&[c]), at(11)).unwrap();
            w.conn().execute_batch(refused).unwrap();
            assert!(s.pass(&w, &known(&[c]), at(21)).is_err());
            allow(&w);
            let mut s = SuiteStuck::new(WAIT);
            s.pass(&w, &known(&[]), at(22)).unwrap();
            assert!(load_open(&w).unwrap().is_empty(), "{refused}");
            let last = notices(&w).pop().unwrap();
            assert!(last.contains("given again"), "{refused}: {last}");
        }
    }

    fn prepare(state: &Path) -> Prepare {
        Prepare::new(
            Places {
                workers: state.join("workers"),
                docs: state.join("docs"),
                repos: state.join("repos"),
                settings: state.join("settings"),
                state_db: state.join("state.db"),
            },
            BaseDenies::default(),
        )
    }

    /// The run `task` in `w`, holding the grant.
    fn holder(w: &StateWriter, task: &str) {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "suite_granted",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": task})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }

    /// A link in the place of the marker folder, or of the folder it lies in: nothing in the
    /// folder it leads to is touched, by the repair or by the door, and no grant is decided.
    #[test]
    fn a_linked_marker_folder_is_not_followed() {
        linked(|dir| dir.to_path_buf());
        linked(|dir| dir.parent().unwrap().to_path_buf());
    }

    fn linked(link: fn(&Path) -> std::path::PathBuf) {
        let (tmp, w) = ledger();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        let dir = suite::marker_dir(&state);
        let link = link(&dir);
        let target = state.join("other");
        let other = target.join(dir.strip_prefix(&link).unwrap());
        std::fs::create_dir_all(&other).unwrap();
        for file in ["mine", "h"] {
            std::fs::write(other.join(file), "kept").unwrap();
        }
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let look = || suite::Folders::read(w.conn()).unwrap().look();
        let r = suite::ask(w.conn(), "x", &look()).unwrap();
        assert!(
            matches!(r, suite::Ask::Kept(suite::InTheWay::Unlisted)),
            "{r:?}"
        );
        assert!(suite::remove_marker(&dir, "h").is_err());
        holder(&w, "h");
        let mended = prepare(&state).mend_suite_markers(&w);
        assert!(
            matches!(&mended, Mended::Known { unlisted: Some(_), stuck, .. } if stuck.is_empty()),
            "{:?}",
            mended.result()
        );
        suite::markers_agree(&w, "h");
        for file in ["mine", "h"] {
            let text = std::fs::read_to_string(other.join(file)).unwrap();
            assert_eq!(text, "kept", "{file}");
        }
    }

    /// One of the two folders is swapped for a link once the repair has listed the markers: what
    /// it removes and writes stays in the folder it listed, and the other folder keeps its files.
    #[cfg(debug_assertions)] // `crash::hold` does nothing in a release build.
    #[test]
    fn a_folder_swapped_during_a_repair_leads_it_nowhere_else() {
        swapped(|dir| dir.to_path_buf());
        swapped(|dir| dir.parent().unwrap().to_path_buf());
    }

    #[cfg(debug_assertions)]
    fn swapped(swap: fn(&Path) -> std::path::PathBuf) {
        let (tmp, w) = ledger();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        holder(&w, "h");
        drop(w);
        let dir = suite::marker_dir(&state);
        let swap = swap(&dir);
        let below = dir.strip_prefix(&swap).unwrap().to_path_buf();
        let (aside, target) = (state.join("aside"), state.join("other"));
        for (folder, text) in [(&dir, "1\n"), (&target.join(&below), "kept")] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("stray"), text).unwrap();
        }
        std::fs::write(target.join(&below).join("h"), "kept").unwrap();
        std::fs::write(state.join("makibad.hold-at"), "suite_markers_listed").unwrap();

        let repair = std::thread::spawn({
            let state = state.clone();
            move || {
                super::super::crash::arm(&state);
                let w = StateWriter::open(&state.join("state.db")).unwrap();
                let first = prepare(&state).mend_suite_markers(&w).result();
                let second = prepare(&state).mend_suite_markers(&w);
                (
                    first,
                    matches!(
                        second,
                        Mended::Known {
                            unlisted: Some(_),
                            ..
                        }
                    ),
                )
            }
        });
        let held = state.join("makibad.held");
        let start = Instant::now();
        while !held.exists() {
            assert!(!repair.is_finished(), "the repair did not hold");
            assert!(start.elapsed() < Duration::from_secs(60), "never held");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::rename(&swap, &aside).unwrap();
        std::os::unix::fs::symlink(&target, &swap).unwrap();
        std::fs::remove_file(&held).unwrap();
        let (first, second_unlisted) = repair.join().unwrap();

        assert_eq!(first, Ok(()));
        for file in ["stray", "h"] {
            let text = std::fs::read_to_string(target.join(&below).join(file));
            assert_eq!(text.unwrap(), "kept", "{file}");
        }
        assert!(!aside.join(&below).join("stray").exists());
        assert!(aside.join(&below).join("h").exists());
        assert!(second_unlisted, "the link was followed by the next repair");
    }

    /// A pipe or a link at a holder's marker path neither blocks nor is written through. The pipe
    /// has no other end, so a plain open of it would wait for good.
    #[test]
    fn a_holders_marker_that_is_no_regular_file_is_left_and_does_not_block() {
        use std::os::unix::fs::FileTypeExt;
        let (tmp, w) = ledger();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        for task in ["pipe", "link"] {
            holder(&w, task);
        }
        let dir = suite::marker_dir(&state);
        std::fs::create_dir_all(&dir).unwrap();
        let pipe = dir.join("pipe");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a C string that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let target = state.join("target");
        std::fs::write(&target, "kept").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("link")).unwrap();

        let mended = prepare(&state).mend_suite_markers(&w);
        assert!(
            matches!(&mended, Mended::Known { unwritten, .. } if unwritten.len() == 2),
            "{:?}",
            mended.result()
        );
        suite::markers_agree(&w, "pipe");
        let kind = std::fs::symlink_metadata(&pipe).unwrap().file_type();
        assert!(kind.is_fifo());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
    }

    /// A holder's marker that is a second name of another file: the other file keeps its text.
    #[test]
    fn a_holders_marker_with_a_second_name_is_made_anew() {
        let (tmp, w) = ledger();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        holder(&w, "h");
        let dir = suite::marker_dir(&state);
        std::fs::create_dir_all(&dir).unwrap();
        let other = state.join("other");
        std::fs::write(&other, "kept").unwrap();
        std::fs::hard_link(&other, dir.join("h")).unwrap();
        prepare(&state).mend_suite_markers(&w).result().unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "kept");
        let event = suite::granted(w.conn()).unwrap()[0].event;
        assert!(suite::marker_names(&dir, "h", event));
    }

    /// A look that did not list the markers gives no grant.
    #[test]
    fn a_look_for_the_suites_alone_gives_no_grant() {
        let (_tmp, w) = ledger();
        let read = || suite::Folders::read(w.conn()).unwrap();
        let look = read().look_by(&[], &mut |p| Ok(p.into()), &mut |_| Ok(Vec::new()));
        let r = suite::ask(w.conn(), "x", &look).unwrap();
        assert!(matches!(r, suite::Ask::Kept(_)), "{r:?}");
        let r = suite::ask(w.conn(), "x", &read().look()).unwrap();
        assert!(matches!(r, suite::Ask::Grant), "{r:?}");
    }

    #[test]
    fn two_names_that_are_no_utf8_are_two_anomalies() {
        let (_tmp, w) = ledger();
        let mut s = SuiteStuck::new(Duration::ZERO);
        let name = |b: &'static [u8]| Path::new("/s").join(OsStr::from_bytes(b));
        let (one, two, text) = (name(b"a\xff"), name(b"a\xfe"), name(b"a\\xff"));
        s.pass(&w, &known(&[&one, &two, &text]), Instant::now())
            .unwrap();
        assert_eq!(
            events(&w),
            [
                r"anomaly_raised /s/a\xff",
                r"anomaly_raised /s/a\xfe",
                r"anomaly_raised /s/a\\xff",
            ]
        );
    }
}
