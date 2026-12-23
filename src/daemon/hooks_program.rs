//! The program the role hooks run, `<share>/makiba`, is watched and put back (Issue 2585).
//!
//! The role settings refuse a tool call whose hook cannot run, so an agent whose entry point is
//! gone can do nothing a hook looks at. This pass looks at the entry point once a second. While it
//! can run, nothing is asked or written. When it cannot, and a live agent's hooks run it:
//!
//! - a name that is missing, or a link, is linked again to the file `makibad` was started from,
//!   when that file can run. It counts as put back only once the entry point itself can run:
//!   `anomaly_raised` and `anomaly_cleared` of the rule `hooks_program_missing` in one transaction,
//!   with a notice to the secretary;
//! - a file that is not a link is the person's and is kept;
//! - one that stays unusable for `WAIT` is raised once, with a notice, and cleared with another
//!   when it can run again, whoever put it right.
//!
//! The file is put right before the ledger is written, so what is to be written is kept in memory
//! until its transaction succeeded. `makibad`'s next start clears what is left open
//! (`exe::clear_at_start`), and it is raised again if it still holds.
//!
//! On macOS a second pass looks the same way at the link every command of an agent starts through
//! (`agents::agent_shell`, Issue 2724). There it is not enough that something can run: another
//! program would run the commands with their connection to `launchd`, so only a link to `makibad`'s
//! own program is right.

use crate::agents::agent_shell::{self, AgentShell};
use crate::agents::{self, can_run};
use crate::db::writer::NewEvent;
use crate::db::{Result, StateWriter};
use crate::spec::AGENT_SECRETARY;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The anomaly's rule name. It is not one of `anomalies::Rule`, so the anomaly pass leaves it.
pub const RULE: &str = "hooks_program_missing";
/// How often the pass looks at the entry point.
const LOOK: Duration = Duration::from_secs(1);
/// How long the entry point is unusable, without a break, before it is an anomaly: a build or an
/// install replaces the file in less (a stated choice, not measured).
pub const WAIT: Duration = Duration::from_secs(10);

/// What the pass saw and has not written yet.
enum What {
    PutBack,
    Raised(String),
    Cleared,
}

struct Owed {
    what: What,
    /// When it was seen, and since when the program could not run: seconds since the epoch.
    at: f64,
    since: f64,
}

pub struct HooksProgram {
    entry: PathBuf,
    own: Option<PathBuf>,
    /// Whether the entry is the agents' shell, which must be a link to `own`.
    shell: bool,
    wait: Duration,
    next: Option<Instant>,
    /// Since when the entry point has been unusable without a break.
    since: Option<(Instant, f64)>,
    /// Whether the anomaly is open, once what is owed is written.
    open: bool,
    owed: VecDeque<Owed>,
}

impl HooksProgram {
    /// The pass over the entry point at `entry`, linked to `own` when it has to be put back, and
    /// raised once unusable for `wait`.
    pub fn new(entry: PathBuf, own: Option<PathBuf>, wait: Duration) -> HooksProgram {
        HooksProgram {
            entry,
            own,
            shell: false,
            wait,
            next: None,
            since: None,
            open: false,
            owed: VecDeque::new(),
        }
    }

    /// The same over the agents' shell: the entry is right only as a link to `own`.
    pub fn of_agent_shell(mut self) -> HooksProgram {
        self.shell = true;
        self
    }

    /// The pass over the agents' shell `shell`.
    pub fn of_shell(shell: &AgentShell) -> HooksProgram {
        let own = shell.own().map(Path::to_path_buf);
        HooksProgram::new(shell.link().to_path_buf(), own, WAIT).of_agent_shell()
    }

    /// The pass over this organization's agents' shell; `None` where agents have none.
    pub fn of_this_agent_shell(w: &StateWriter) -> Option<HooksProgram> {
        Some(HooksProgram::of_shell(&AgentShell::here()?).at_start(w))
    }

    /// At `makibad`'s start: a link that is not there at all is made with no anomaly, for an
    /// earlier `makibad` may never have made it, and nothing runs through a name that is missing.
    /// Whatever else is there is left to the pass, which writes it down: commands may have run
    /// through it with their connection to `launchd`.
    pub fn at_start(self, w: &StateWriter) -> HooksProgram {
        let gone = std::fs::symlink_metadata(&self.entry)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if gone && runs_for_an_agent(w).unwrap_or(false) && self.put_back().is_ok() {
            eprintln!(
                "makibad: {} was not there and is made",
                self.entry.display()
            );
        }
        self
    }

    /// Whether what is at the entry is what the agents need there.
    fn right(&self) -> bool {
        match &self.own {
            _ if !self.shell => can_run(&self.entry),
            Some(own) => agent_shell::leads_to(&self.entry, own).is_ok(),
            None => false,
        }
    }

    /// The pass over this organization's entry point.
    pub fn of_this_makibad() -> HooksProgram {
        let own = super::exe::started_path().map(Path::to_path_buf);
        HooksProgram::new(agents::entry_point(), own, WAIT)
    }

    /// `look`, at most once every `LOOK`.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let now = Instant::now();
        if self.next.is_some_and(|n| now < n) {
            return Ok(());
        }
        self.next = Some(now + LOOK);
        self.look(w, now)
    }

    /// One look at `now`. While something is owed and cannot be written, it goes no further.
    pub fn look(&mut self, w: &StateWriter, now: Instant) -> Result<()> {
        self.write_owed(w)?;
        if self.right() {
            let since = self.since.take();
            if self.open {
                self.open = false;
                self.owe(What::Cleared, since);
            }
            return self.write_owed(w);
        }
        if !runs_for_an_agent(w)? {
            self.since = None;
            return Ok(());
        }
        let since = *self.since.get_or_insert_with(|| (now, epoch()));
        match self.put_back() {
            Ok(()) => {
                self.since = None;
                let what = if self.open {
                    What::Cleared
                } else {
                    What::PutBack
                };
                self.open = false;
                self.owe(what, Some(since));
            }
            Err(why) if !self.open && now.duration_since(since.0) >= self.wait => {
                self.open = true;
                self.owe(What::Raised(why), Some(since));
            }
            Err(_) => {}
        }
        self.write_owed(w)
    }

    /// Link the entry point to `makibad`'s own program and look through it again; or why it still
    /// cannot run, and what the person does about it.
    fn put_back(&self) -> std::result::Result<(), String> {
        let entry = self.entry.display();
        if std::fs::symlink_metadata(&self.entry).is_ok_and(|m| !m.file_type().is_symlink()) {
            if self.shell {
                return Err(format!(
                    "What is at {entry} is not a link makibad made; makibad leaves it alone. The \
                     person moves it away: makibad then links its own program there"
                ));
            }
            return Err(format!(
                "What is at {entry} is not a link makibad made and cannot be executed; makibad \
                 leaves it alone. The person makes it executable, or removes it: makibad then \
                 links the program again"
            ));
        }
        let Some(own) = self.own.as_deref() else {
            return Err(
                "makibad cannot tell the path of its own program, to link it there. The person \
                 runs makiba down and makiba up"
                    .into(),
            );
        };
        if !can_run(own) {
            return Err(format!(
                "makibad's own program, {}, is gone or cannot be executed either. The person puts \
                 makiba back at that path with the installer or a build",
                own.display()
            ));
        }
        if let Err(e) = agents::link_program(own, &self.entry) {
            return Err(format!(
                "makibad could not link it to {}: {e}. The person puts that right",
                own.display()
            ));
        }
        if self.right() {
            return Ok(());
        }
        Err(format!(
            "It leads to {}, which can be executed there but not through {entry}. The person puts \
             that right",
            own.display()
        ))
    }

    /// Keep `what` until it is written, and say it in the log at once.
    fn owe(&mut self, what: What, since: Option<(Instant, f64)>) {
        let entry = self.entry.display();
        let which = if self.shell {
            "which the agents' commands start through"
        } else {
            "which the hooks run"
        };
        match &what {
            What::PutBack => eprintln!("makibad: {entry}, {which}, was put back"),
            What::Raised(why) if self.shell => {
                eprintln!("makibad: anomaly {RULE}: {entry}, {which}, is not right: {why}")
            }
            What::Raised(why) => {
                eprintln!("makibad: anomaly {RULE}: {entry}, {which}, cannot run: {why}")
            }
            What::Cleared => eprintln!("makibad: {entry}, {which}, can run again"),
        }
        let at = epoch();
        self.owed.push_back(Owed {
            what,
            at,
            since: since.map_or(at, |s| s.1),
        });
    }

    /// Write what is owed, the oldest first, each in a transaction of its own.
    fn write_owed(&mut self, w: &StateWriter) -> Result<()> {
        while let Some(o) = self.owed.front() {
            w.transaction(|w| write(w, &self.entry, self.shell, o))?;
            self.owed.pop_front();
        }
        Ok(())
    }
}

/// Whether an agent whose hooks run the entry point is live. The test agent has no hooks.
fn runs_for_an_agent(w: &StateWriter) -> Result<bool> {
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM agents a JOIN run_launch l ON l.spawn_id = a.spawn_id
                         WHERE a.revoked_at IS NULL AND l.agent <> 'fake')",
        [],
        |r| r.get(0),
    )?)
}

fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The events of `o` and its notice. The caller wraps it in a transaction.
fn write(w: &StateWriter, entry: &Path, shell: bool, o: &Owed) -> Result<()> {
    let time = |s: f64| -> rusqlite::Result<String> {
        w.conn().query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'unixepoch')",
            [s],
            |r| r.get(0),
        )
    };
    let (at, since) = (time(o.at)?, time(o.since)?);
    let entry = entry.display().to_string();
    // The same for the raise and its clear: readers match the two by it.
    let payload: Value = json!({"task_id": null, "rule": RULE, "path": entry});
    for (kind, written) in [
        ("anomaly_raised", !matches!(o.what, What::Cleared)),
        ("anomaly_cleared", !matches!(o.what, What::Raised(_))),
    ] {
        if !written {
            continue;
        }
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            occurred_at: Some(&at),
            ..Default::default()
        })?;
    }
    if !super::notify_gate::decide(RULE).send {
        return Ok(());
    }
    let program = if shell {
        "the program every command, hook and connector of an agent starts through on macOS"
    } else {
        "the program every role hook runs"
    };
    let body = match &o.what {
        What::PutBack if shell => format!(
            "Anomaly {RULE}, over: {entry}, {program}, was gone or led elsewhere, seen at {since}. \
             makibad has put it back. Where it was gone, the agents' commands were refused, with an \
             error that names that path: they can be made again. Where it led to another program, \
             commands may have run with the connection to launchd that makiba takes from them: \
             tell the person."
        ),
        What::Raised(why) if shell => format!(
            "Anomaly {RULE}: {entry}, {program}, has not been makiba's own since {since}. Where \
             nothing can run there, the agents' commands are refused; where another program does, \
             they may run with the connection to launchd that makiba takes from them. {why}. \
             makibad looks again every second, with no restart, and tells you when it is right."
        ),
        What::PutBack => format!(
            "Anomaly {RULE}, over: {entry}, {program}, could not run, seen \
             at {since}. makibad has put it back. Tool calls refused meanwhile, with an error that \
             names that path, can be made again; nobody has to do anything else."
        ),
        What::Raised(why) => format!(
            "Anomaly {RULE}: {entry}, {program}, has been unable to run \
             since {since}, so the agents' tool calls that a hook looks at are refused. {why}. \
             makibad looks again every second, with no restart, and tells you when it can run."
        ),
        What::Cleared => format!(
            "Anomaly {RULE}, over: {entry}, {program}, can run again, seen \
             at {at}. Tool calls refused meanwhile can be made again: tell the workers that wrote \
             to you about it to go on."
        ),
    };
    super::door::notice_untasked(w, AGENT_SECRETARY, &body)?;
    Ok(())
}
