//! The person's command (spec section 12), defined with clap. The verbs other than `up`, `down`,
//! `doctor`, `status`, `events`, `holder-cost`, `screen` and `approval-key` (run locally by `main.rs`; `approval-key --make` in
//! `up.rs`, which writes the ledger) talk to
//! `makibad` over the person's socket only, with the content of the person key file as its key;
//! with no file it sends no key. It never opens `state.db` (only `src/status_local.rs` does, for
//! `status` and `events`), so it uses no database module.
//!
//! The places on disk the person's command and `makibad` share (spec section 2) are here, so the
//! daemon takes them from this module and not the other way round.

use crate::spec::{EXIT_OK, ErrorKind};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

/// The agents' port when `$MAKIBA_PORT` is not set (spec section 2).
pub const DEFAULT_PORT: u16 = 47317;

/// A request or a response line is at most this long (spec section 3).
pub const LINE_MAX: usize = 1 << 20;

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `MAKIBA_DOOR=none`: the test seam that leaves the socket off (spec section 2).
pub fn door_off() -> bool {
    std::env::var("MAKIBA_DOOR").as_deref() == Ok("none")
}

/// `$MAKIBA_DOOR`, default `${XDG_RUNTIME_DIR}/makiba/door.sock`; `None` when neither is set.
pub fn door_path() -> Option<PathBuf> {
    env_path("MAKIBA_DOOR")
        .or_else(|| env_path("XDG_RUNTIME_DIR").map(|d| d.join("makiba").join("door.sock")))
}

/// `$MAKIBA_SHARE_DIR`, default `${XDG_DATA_HOME:-~/.local/share}/makiba`: the role files.
/// Made absolute, since an agent reads it from its own folder.
pub fn share_dir() -> PathBuf {
    let dir = env_path("MAKIBA_SHARE_DIR").unwrap_or_else(|| {
        env_path("XDG_DATA_HOME")
            .or_else(|| env_path("HOME").map(|h| h.join(".local/share")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("makiba")
    });
    std::path::absolute(&dir).unwrap_or(dir)
}

/// `$MAKIBA_PERSON_KEY`, default `${XDG_CONFIG_HOME:-~/.config}/makiba/person.key`.
pub fn person_key_path() -> PathBuf {
    env_path("MAKIBA_PERSON_KEY").unwrap_or_else(|| {
        env_path("XDG_CONFIG_HOME")
            .or_else(|| env_path("HOME").map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("makiba")
            .join("person.key")
    })
}

/// How long `makiba gate` and `makiba merge` wait for the door's acceptance gate, which reads
/// GitHub and git.
const GATE_WAIT: Duration = Duration::from_secs(840);

/// `$MAKIBA_GATE_KEY`, default `gate.key` beside the person key (by default
/// `${XDG_CONFIG_HOME:-~/.config}/makiba/gate.key`): where a makibad before Issue 433 wrote the merge
/// gate hook's key. The key is retired (no door accepts it, nothing writes it); the path stays so
/// the redactions and deny rules still cover an old file on disk (docs/design/merge-act.md section 8).
pub fn gate_key_path() -> PathBuf {
    env_path("MAKIBA_GATE_KEY").unwrap_or_else(|| person_key_path().with_file_name("gate.key"))
}

/// `$MAKIBA_APPROVAL_KEY`, default `approval.key` beside the person key (by default
/// `${XDG_CONFIG_HOME:-~/.config}/makiba/approval.key`): the ed25519 key the person's
/// `makiba merge approve` signs an acceptance approval with (docs/design/acceptance-approval.md
/// section 3). Every agent role's settings deny it, with its staging folder.
pub fn approval_key_path() -> PathBuf {
    env_path("MAKIBA_APPROVAL_KEY")
        .unwrap_or_else(|| person_key_path().with_file_name("approval.key"))
}

/// The folder `makiba up` makes the approval key in before it puts it in place: `<key>.new`.
pub fn approval_staging_path() -> PathBuf {
    let mut staged = approval_key_path().into_os_string();
    staged.push(".new");
    PathBuf::from(staged)
}

/// `reader.token` beside the person key: where the person puts the token of `claude setup-token` on
/// macOS, for the Claude reader's sign-in (Issue 1748). No variable of its own moves it. Every agent
/// role's settings deny it, no reader sees it, and no output shows it, on every system.
pub fn reader_token_path() -> PathBuf {
    person_key_path().with_file_name("reader.token")
}

/// The namespace an acceptance approval is signed in, and the head of the allowed-signers line.
pub const APPROVAL_NAMESPACE: &str = "makiba-acceptance-approval";

/// The approval key's line for `.github/acceptance-approvers`, from the private key itself
/// (`ssh-keygen -y`): `makiba-owner namespaces="makiba-acceptance-approval" <type> <base64>`.
/// Here, not in `daemon::person_key`, so that the person's command reaches no database module.
pub fn approval_signer_line(path: &Path) -> Result<String, String> {
    let out = std::process::Command::new("ssh-keygen")
        .arg("-y")
        .arg("-f")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run ssh-keygen: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ssh-keygen cannot read {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let fields: Vec<&str> = text.split_whitespace().take(2).collect();
    if fields.len() < 2 {
        return Err(format!(
            "ssh-keygen printed no public key for {}",
            path.display()
        ));
    }
    Ok(format!(
        "makiba-owner namespaces=\"{APPROVAL_NAMESPACE}\" {}",
        fields.join(" ")
    ))
}

/// The armored signature of `text` by the approval key at `key` (Issue 592): `ssh-keygen -Y sign`
/// in the namespace `makiba-acceptance-approval`, the text on standard input. It runs in the
/// person's own process; only the signature leaves it.
pub fn sign_approval(key: &Path, text: &str) -> Result<String, String> {
    use std::io::Write as _;
    let mut child = std::process::Command::new("ssh-keygen")
        .args(["-Y", "sign", "-n", APPROVAL_NAMESPACE, "-f"])
        .arg(key)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run ssh-keygen: {e}"))?;
    let written = child.stdin.take().map(|mut i| i.write_all(text.as_bytes()));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cannot run ssh-keygen: {e}"))?;
    if !out.status.success() || !matches!(written, Some(Ok(()))) {
        return Err(format!(
            "ssh-keygen cannot sign with {}: {}",
            key.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| "ssh-keygen printed no text signature".into())
}

/// The person's signature of the acceptance approval the merge entry `id` asks for, when it asks
/// one (Issue 592): the text must be one `printed` shows, and the approval key signs it. A
/// `state.db` this second read cannot open or read is `unavailable` (Issue 1020); the rest is
/// `conflict`.
fn merge_signature(id: i64, printed: &str) -> Result<Option<String>, Refusal> {
    let conflict = |e: String| (ErrorKind::Conflict, e);
    let Some(text) = crate::status_local::merge_approval_here(id).map_err(entry_refusal)? else {
        return Ok(None);
    };
    if !printed.contains(&text) {
        return Err(conflict(format!(
            "pending merge entry {id} asks to sign an approval its printed text does not show; nothing approved"
        )));
    }
    let key = approval_key_path();
    if !key.exists() {
        return Err(conflict(format!(
            "no approval key at {}: makiba up makes it; nothing approved",
            key.display()
        )));
    }
    sign_approval(&key, &text)
        .map(Some)
        .map_err(|e| conflict(format!("{e}; nothing approved")))
}

/// A read of a pending merge entry that gave no answer, as `merge approve` exits with it (Issue
/// 1020): a `state.db` it cannot open or read is `unavailable`, the entry's own state `conflict`.
fn entry_refusal(e: crate::status_local::EntryError) -> Refusal {
    use crate::status_local::EntryError;
    match e {
        EntryError::Unreadable(e) => (ErrorKind::Unavailable, e),
        EntryError::Refused(e) => (ErrorKind::Conflict, e),
    }
}

/// `makiba approval-key`: the approval key's line for `.github/acceptance-approvers`, read from
/// the key; it makes, changes and removes nothing.
pub fn approval_key_main() -> ExitCode {
    let path = approval_key_path();
    if !path.exists() {
        eprintln!(
            "makiba approval-key: no approval key at {}: makiba up makes it",
            path.display()
        );
        return exit(ErrorKind::NotFound.exit_code());
    }
    match approval_signer_line(&path) {
        Ok(line) => {
            println!("{line}");
            exit(EXIT_OK)
        }
        Err(e) => {
            eprintln!("makiba approval-key: {e}");
            exit(ErrorKind::Unavailable.exit_code())
        }
    }
}

/// `makiba setup <OWNER/NAME> [--slug <slug>]` (Issue 1426): read in this process, the door
/// called with the sender's key, the answer read from the terminal. With `--read` (Issue 1580)
/// that kept read is applied instead, and nothing is read from GitHub.
pub fn setup_main(repo: &str, slug: Option<&str>, read: Option<i64>, yes: bool) -> ExitCode {
    if let Err(e) = sender_key() {
        eprintln!("makiba: usage: {e}");
        return exit(ErrorKind::Usage.exit_code());
    }
    let mut door = |verb: &str, args: Value| -> Result<Value, (ErrorKind, String)> {
        let answer = ask(verb, args)?;
        if answer["ok"] == json!(true) {
            return Ok(answer["result"].clone());
        }
        let e = &answer["error"];
        let kind = e["kind"].as_str().unwrap_or("internal");
        let kind = ErrorKind::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == kind)
            .unwrap_or(ErrorKind::Internal);
        Err((kind, e["message"].as_str().unwrap_or_default().to_string()))
    };
    let gh = crate::daemon::gh::program();
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    // Issue 1869: the approval key's line for the pull request setup offers, read as
    // `makiba approval-key` reads it, in this process.
    let offer = crate::daemon::setup::Offer {
        signer: approval_signer_line(&approval_key_path()),
    };
    // Issue 1913: the app line is for a WSL shell only.
    let app = crate::base::app::on_wsl();
    let done = match (read, slug) {
        (Some(read), Some(slug)) => {
            // Issue 1865: a kept read applies what `setup` would apply after the door's items too,
            // and the app line is written last, as `setup` writes it.
            let done = crate::daemon::setup::apply_read_offering(
                repo, slug, read, yes, &gh, &offer, &mut door, &mut input, &mut out,
            )
            .inspect_err(|(kind, e)| eprintln!("makiba: {}: {e}", kind.as_str()));
            if app {
                crate::daemon::setup::write_app_line(&mut out);
            }
            done
        }
        _ => {
            // Issue 1868: the error, then the app line, are written by the wrapper.
            crate::daemon::setup::run_offering_then_app(
                repo,
                slug,
                &gh,
                Some(offer),
                app,
                &mut door,
                &mut input,
                &mut out,
                &mut std::io::stderr(),
            )
        }
    };
    match done {
        Ok(()) => exit(EXIT_OK),
        Err((kind, _)) => exit(kind.exit_code()),
    }
}

/// `$MAKIBA_GOALS_DIR`, default `${XDG_CONFIG_HOME:-~/.config}/makiba/goals`: the goal ledgers,
/// `<owner>/<repo>.md` each (`docs/goals.md`).
pub fn goals_dir() -> PathBuf {
    env_path("MAKIBA_GOALS_DIR").unwrap_or_else(|| {
        env_path("XDG_CONFIG_HOME")
            .or_else(|| env_path("HOME").map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("makiba")
            .join("goals")
    })
}

/// The configuration folder `makiba up` gives the base's core as its `XDG_CONFIG_HOME`:
/// `${XDG_CONFIG_HOME:-~/.config}/makiba/base`. The person's own configuration of the base is
/// never written.
pub fn base_config_home() -> PathBuf {
    env_path("XDG_CONFIG_HOME")
        .or_else(|| env_path("HOME").map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("makiba")
        .join("base")
}

/// `$MAKIBA_PORT`, default `DEFAULT_PORT`; `0` lets the system choose (tests).
pub fn port() -> Result<u16, String> {
    match std::env::var("MAKIBA_PORT") {
        Ok(v) if !v.is_empty() => v
            .parse()
            .map_err(|_| format!("MAKIBA_PORT is not a port: {v:?}")),
        _ => Ok(DEFAULT_PORT),
    }
}

/// The person key, or none when the file is absent or empty.
pub(crate) fn person_key() -> Option<String> {
    let key = std::fs::read_to_string(person_key_path()).ok()?;
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_string())
}

/// `$MAKIBA_OPERATOR_KEY`, default `operator.key` beside the person key (by default
/// `${XDG_CONFIG_HOME:-~/.config}/makiba/operator.key`): the operator's key (Issue 1201), which
/// `makiba approval-key --operator` makes. Every agent role's settings deny it.
pub fn operator_key_path() -> PathBuf {
    env_path("MAKIBA_OPERATOR_KEY")
        .unwrap_or_else(|| person_key_path().with_file_name("operator.key"))
}

/// Whether the person's command acts as the operator (Issue 1201): `MAKIBA_ACTOR=operator`. Unset,
/// empty or `person` is the person; any other value is refused, so a typo never acts as the
/// person.
pub fn acting_operator() -> Result<bool, String> {
    match std::env::var("MAKIBA_ACTOR") {
        Err(std::env::VarError::NotPresent) => Ok(false),
        Ok(v) if v.is_empty() || v == crate::spec::AGENT_PERSON => Ok(false),
        Ok(v) if v == crate::spec::AGENT_OPERATOR => Ok(true),
        Ok(v) => Err(format!("MAKIBA_ACTOR is operator or person, not {v:?}")),
        Err(e) => Err(format!("MAKIBA_ACTOR: {e}")),
    }
}

/// The person's local verb `c` that the operator may not run (Issue 1201), by its name: these run
/// without the door, so the command itself refuses them. It holds only against an operator that
/// leaves `MAKIBA_ACTOR` set; what holds is the operator's own setup denying the person's files.
pub fn operator_refused_local(c: &Command) -> Option<&'static str> {
    match c {
        Command::Up { .. } => Some("up"),
        Command::Down { .. } => Some("down"),
        Command::Upgrade { .. } => Some("upgrade"),
        Command::Base { .. } => Some("base"),
        Command::ApprovalKey { .. } => Some("approval-key"),
        Command::Setup { .. } => Some("setup"),
        Command::Move { .. } => Some("move"),
        _ => None,
    }
}

/// The key a request carries: the operator key when acting as the operator, which must be there
/// (never the person key in its place), else the person key or none.
fn sender_key() -> Result<Option<String>, String> {
    if !acting_operator()? {
        return Ok(person_key());
    }
    let path = operator_key_path();
    let key = std::fs::read_to_string(&path).unwrap_or_default();
    let key = key.trim();
    if key.is_empty() {
        return Err(format!(
            "MAKIBA_ACTOR=operator but no operator key at {}: the person makes it with makiba approval-key --operator",
            path.display()
        ));
    }
    Ok(Some(key.to_string()))
}

/// The person's command: one subcommand per verb of `spec::VERBS` that has a command.
/// `makiba --help` and each verb's help come from here; `tests/cli_secretary.rs` compares it with
/// `spec::VERBS`. `daemon`, `channel` and `hook` are not the person's verbs and are matched by
/// `main.rs` before this parser.
#[derive(Parser, Debug)]
#[command(
    name = "makiba",
    version,
    about = "An organization where the person talks to one secretary.",
    arg_required_else_help = true,
    disable_help_subcommand = true
)]
pub struct Makiba {
    #[command(subcommand)]
    pub verb: Command,
}

/// The flags of `makiba screen page` (Issue 2832, `src/screen_page.rs`), and those that ask for
/// interface 4 of the model and for one entry of it (Issue 2836, `src/screen_first.rs`).
#[derive(clap::Args, Debug, Clone, Default, PartialEq)]
pub struct PageFlags {
    /// The list a page is read of (`page`): one of the model's `pages.lists`, or `open`.
    #[arg(long)]
    pub list: Option<String>,
    /// The approved work whose list is read (`page`).
    #[arg(long)]
    pub range: Option<i64>,
    /// The project whose list is read (`page`).
    #[arg(long)]
    pub project: Option<String>,
    /// The goal clause whose pull requests are read, or `none` (`page`).
    #[arg(long)]
    pub clause: Option<String>,
    /// The folded group whose Issues are read (`page`).
    #[arg(long)]
    pub group: Option<String>,
    /// At most this many entries, 1 to 200; when absent 50, or all that fit for `open` (`page`).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=200))]
    pub limit: Option<u32>,
    /// The cursor the page before, or the model, gave (`page`).
    #[arg(long)]
    pub from: Option<String>,
    /// The list of what is open that is read, such as `answers.entries` (`page` of `open`,
    /// `entry`).
    #[arg(long)]
    pub of: Option<String>,
    /// The entry that is read whole, by the id an entry too large to show names (`entry`).
    #[arg(long)]
    pub id: Option<String>,
    /// 4 asks for the model whose answer is held to 2,000,000 bytes; without it, the model is
    /// that of interface 3 (`model`).
    #[arg(long)]
    pub interface: Option<i64>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Start the base if needed, makibad and the secretary. From a login shell.
    Up {
        #[arg(long)]
        no_secretary: bool,
    },
    /// Record the state and end the worker and curator terminals; the secretary and the base only
    /// when asked.
    Down {
        #[arg(long)]
        secretary: bool,
        #[arg(long)]
        stop_base: bool,
    },
    /// Take the latest makiba release (or --version): check it, stop makiba, replace this file,
    /// start makiba. From a login shell, or from a program the base starts with the person key:
    /// the running makibad then does it.
    Upgrade {
        /// X.Y.Z: this release instead of the latest.
        #[arg(long = "version", value_name = "X.Y.Z")]
        release: Option<String>,
    },
    /// `upgrade`: take the base release this makiba pins, asking once before the base's
    /// terminals end. From a login shell. `installer`: print the installer of that release.
    Base {
        action: String,
        #[arg(long)]
        no_secretary: bool,
    },
    /// Say what is wrong on this machine and how to mend it. Changes nothing.
    Doctor,
    /// Runs, terminals, anomalies, pending entries, PR watches and the heartbeat, from state.db.
    Status {
        #[arg(long)]
        json: bool,
        /// With --json: `usage` of the calls in a period only, a week ending now unless a bound
        /// is given by --usage-from and --usage-to; all time without any of the three.
        #[arg(long, requires = "json")]
        usage_week: bool,
        /// With --json: the calls at or after this time (as 2026-12-14T00:00:00Z).
        #[arg(long, requires = "json")]
        usage_from: Option<String>,
        /// With --json: the calls before this time (now if omitted); the start is a week before it if omitted.
        #[arg(long, requires = "json")]
        usage_to: Option<String>,
    },
    /// The events after an id, in order, read from state.db without makibad.
    Events {
        #[arg(long)]
        after: i64,
        #[arg(long)]
        limit: Option<u32>,
        /// Only the events of this task.
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// What the holders cost over the events `--from` to `--to` (Issue 699): the person-key
    /// requests per landed pull request, stopped runs that landed, landings by a signed approval.
    /// Read from state.db without makibad.
    HolderCost {
        #[arg(long)]
        from: i64,
        #[arg(long)]
        to: i64,
        #[arg(long)]
        json: bool,
    },
    /// Counts of runs, pull requests, CI and stops over a period (Issue 273).
    /// Read from state.db without makibad.
    Metrics {
        /// From this time (a date, or a date and time; UTC unless it says).
        #[arg(long)]
        from: Option<String>,
        /// Before this time.
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Take this organization's history to another machine: `out` writes it to a new file, from a
    /// ledger it only reads; `in` puts that file in place where there is no ledger yet. With
    /// makibad and the base stopped, from a login shell (docs/moving-to-another-machine.md).
    Move {
        #[arg(value_parser = ["out", "in"])]
        action: String,
        file: PathBuf,
    },
    /// The screen's model, one page of a list of it, one entry of it whole, one task's history, or
    /// the line of a typed confirmation, as JSON with an interface version (Issue 939). Read from
    /// state.db without makibad; acts on nothing.
    Screen {
        #[arg(value_parser = ["model", "page", "entry", "history", "confirm"])]
        part: String,
        /// The task whose history or rounds are read (`history`, `page`).
        #[arg(long)]
        task: Option<String>,
        /// The control the frame showed, as JSON (`confirm`).
        #[arg(long, allow_hyphen_values = true)]
        control: Option<String>,
        /// The text the person typed (`confirm`).
        #[arg(long, allow_hyphen_values = true)]
        typed: Option<String>,
        /// The display language (`model`, `page`, `entry`, `history`); else the conversation
        /// language.
        #[arg(long)]
        lang: Option<String>,
        /// Print the model, a page or an entry of a made-up status with no name of anyone's work,
        /// read from no state (`model`, `page`, `entry`; Issue 2388).
        #[arg(long)]
        sample: bool,
        #[command(flatten)]
        page: PageFlags,
    },
    /// Create a queued run and its first launch. --project is required for code.
    Dispatch {
        #[arg(long, value_parser = ["code", "document"])]
        kind: String,
        #[arg(long)]
        task_id: String,
        #[arg(long)]
        title: String,
        /// Read here; its content travels over the door.
        #[arg(long)]
        brief_file: PathBuf,
        #[arg(long, required_if_eq("kind", "code"))]
        project: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        /// The Issue number the task works on, so that a range does not dispatch it again.
        #[arg(long)]
        issue: Option<i64>,
        /// The task's test commit waits for the person's yes to its design (Issue 337).
        #[arg(long)]
        design_first: bool,
    },
    /// Close a task's run; refused before its done report unless --abandon, or --limit for a
    /// merged run with a known limit the person accepted. The secretary's --abandon names the
    /// person's yes with --pending and --reason.
    Close {
        task_id: String,
        #[arg(long)]
        abandon: bool,
        /// Why the run is abandoned, or why the limit is accepted (one line).
        #[arg(long)]
        reason: Option<String>,
        /// The review finding the person accepted as a known limit (one line).
        #[arg(long)]
        limit: Option<String>,
        /// The pending entry the person answered yes for the limit, or for the abandon.
        #[arg(long)]
        pending: Option<i64>,
    },
    /// The last lines of a worker's screen, read by makibad.
    Peek {
        task_id: String,
        #[arg(long)]
        lines: Option<u32>,
    },
    /// Queue a message; with --typed, type it into the recipient.
    Send {
        to: String,
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        typed: bool,
    },
    /// Report on a task to the secretary.
    Report {
        #[arg(value_parser = ["start", "done", "blocked"])]
        state: String,
        #[arg(long)]
        task: String,
        text: String,
    },
    /// A message's full body.
    Show { message_id: i64 },
    /// Keep the pending table of questions: add (--task, --question and the context), escalate,
    /// withdraw, list; or count the answers by who decided and who entered them. An entry is
    /// escalated only with all five parts of its context.
    Pending {
        #[arg(value_parser = ["add", "escalate", "withdraw", "list", "count"])]
        action: String,
        pending_id: Option<i64>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        question: Option<String>,
        /// Why the question is asked.
        #[arg(long)]
        background: Option<String>,
        /// What yes leads to.
        #[arg(long)]
        if_yes: Option<String>,
        /// What no leads to.
        #[arg(long)]
        if_no: Option<String>,
        /// The recommendation; it may say there is none.
        #[arg(long)]
        recommend: Option<String>,
        /// The reason for the recommendation.
        #[arg(long)]
        why: Option<String>,
        /// An existing test file the design edits (repository-relative, also named on the
        /// question's first line); give it once per file (Issue 862).
        #[arg(long = "edits-tests", value_name = "PATH")]
        edits_tests: Vec<String>,
        /// count: from this time (a date, or a date and time; UTC unless it says).
        #[arg(long)]
        from: Option<String>,
        /// count: before this time.
        #[arg(long)]
        to: Option<String>,
    },
    /// Answer a pending entry yes or no, or ask for more explanation of it with explain (Issue
    /// 2173: the entry stays open and the secretary explains it; --note says what is unclear).
    /// With no arguments (Issue 1764): list what waits for the person and go through it,
    /// answering or approving each in turn.
    Answer {
        pending_id: Option<i64>,
        #[arg(value_parser = ["yes", "no", "explain"])]
        answer: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        typed: bool,
        /// Who decided the answer: person, operator or secretary. A claim: it opens nothing.
        #[arg(long)]
        decided_by: Option<String>,
        /// The path the answer came by (Issue 2398): a line typed in a shell, the walk, the
        /// screen or the phone. Kept with the answer to trace it; it opens nothing.
        #[arg(long, value_parser = crate::spec::ANSWER_PATHS)]
        via: Option<String>,
        /// The control pressed on that path (a key, a button), kept with the answer.
        #[arg(long)]
        control: Option<String>,
        /// The version of the entry that was shown (Issue 2390), as `makiba screen model` gives
        /// it: the answer is refused as stale, and nothing recorded, when the entry has another.
        #[arg(long, value_name = "VERSION")]
        shown: Option<String>,
    },
    /// Record that a pull request was opened or a fix pushed, and watch its CI; `rerun` watches
    /// the same head again after a rerun of its failed CI jobs.
    Pr {
        #[arg(value_parser = ["opened", "pushed", "rerun"])]
        state: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        pr: i64,
        #[arg(long)]
        head: String,
        #[arg(long)]
        task: String,
    },
    /// Have makibad push a worker's branch, never forced.
    Push {
        #[arg(long)]
        task: String,
        /// The branch's test commit (full id), pushed alone before the rest (Issue 307).
        #[arg(long)]
        head: Option<String>,
    },
    /// Have makibad merge the base into a pushed worker branch and push it, never forced.
    Update {
        #[arg(long)]
        task: String,
        #[arg(long)]
        base: String,
    },
    /// Ask for a fresh secretary that resumes from the handover.
    Renew {
        /// Read here; its content travels over the door.
        #[arg(long)]
        handover_file: PathBuf,
    },
    /// Ask the person to let makibad copy a file of the secretary's folder into one task's kept
    /// folder.
    Transfer {
        #[arg(long)]
        task: String,
        /// A path under the secretary's folder; makibad opens it, not this command.
        #[arg(long)]
        file: String,
        #[arg(long)]
        reason: String,
    },
    /// Ask the person to let the push send the files it refused for one task, by their bytes.
    Admit {
        #[arg(long)]
        task: String,
        #[arg(long)]
        reason: String,
    },
    /// Mark the secretary as in a multi-step task until it ends, or end the mark.
    Mark {
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        end: bool,
    },
    /// Store a handover without replacing the secretary: the one `makiba up` launches next
    /// resumes from it.
    Handover {
        /// Read here; its content travels over the door.
        #[arg(long)]
        handover_file: PathBuf,
    },
    /// Set a task's diff or design review allowance (a number, or unlimited), with a reason.
    Review {
        #[arg(long)]
        task: String,
        /// Which allowance: diff (the default) or design.
        #[arg(long, value_parser = ["diff", "design"])]
        kind: Option<String>,
        #[arg(long)]
        allowed: String,
        #[arg(long)]
        reason: String,
    },
    /// Release a run's full-suite grant (Issue 667), with a reason.
    Suite {
        task_id: String,
        #[arg(long)]
        reason: String,
    },
    /// Save a raw note for the curator, with the four headings.
    Note {
        #[arg(long)]
        task: String,
        #[arg(long)]
        topic: String,
        text: String,
    },
    /// Record the person's decision on a skill candidate.
    Candidate {
        pattern: String,
        /// approved, rejected, deferred or into-<skill>.
        decision: String,
        #[arg(long)]
        reason: String,
    },
    /// Show, check or place a project's goal ledger (docs/goals.md).
    Goal {
        #[arg(value_parser = ["show", "check", "place"])]
        action: String,
        /// OWNER/NAME of the project's GitHub repository.
        repo: String,
        /// The draft for check and place: a file, or - for standard input.
        file: Option<String>,
    },
    /// Register a project and have makibad clone or fetch its GitHub repository.
    Project {
        slug: String,
        /// OWNER/NAME of a GitHub repository.
        repo: String,
        /// The network hosts its workers may reach, comma-separated (the person only; never
        /// github.com). Unset: the list stays as it is.
        #[arg(long)]
        hosts: Option<String>,
        /// A tool group (rust, node, ...) whose folders under home its workers may read, so a
        /// repository with no manifest yet still has its toolchain; repeatable.
        #[arg(long = "group")]
        groups: Vec<String>,
    },
    /// Organization and project settings (`notify_command`: the absolute path of the person's command
    /// that calls the person back when something waits for them; empty is off).
    Config {
        #[arg(value_parser = ["get", "set"])]
        action: String,
        key: String,
        value: Option<String>,
        /// The project of a project's setting (`artifact_language`, `network_hosts`).
        #[arg(long)]
        project: Option<String>,
    },
    /// A range of work approved once; makibad dispatches its next Issue when a slot frees.
    /// approve shows the draft and makibad's newest read of it, and asks before it approves;
    /// resume shows what it will replace and asks before it resumes.
    Range {
        #[arg(value_parser = ["propose", "approve", "pause", "resume", "end", "skip"])]
        action: String,
        range_id: Option<i64>,
        /// The Issue a skip takes out of the range.
        issue: Option<i64>,
        #[arg(long)]
        project: Option<String>,
        /// Issue numbers, comma-separated.
        #[arg(long)]
        issues: Option<String>,
        /// A condition joined by AND: label:<l> no-label:<l> milestone:<m> clause:<=G<n>.
        #[arg(long)]
        takes: Option<String>,
        #[arg(long)]
        at_once: Option<i64>,
        #[arg(long)]
        budget_tasks: Option<i64>,
        /// Wall-clock hours from approval after which nothing new goes in (none: no limit).
        #[arg(long)]
        budget_hours: Option<f64>,
        /// Fixes pushed to a task's pull request after its first head before it is a stop (default 3);
        /// a merge commit of the base onto the head recorded before is no fix.
        #[arg(long)]
        budget_fixes: Option<i64>,
        /// Follow-ups found on the way: inside (the default of a proposal) or ask.
        #[arg(long, value_parser = ["inside", "ask"])]
        follow_ups: Option<String>,
        /// A candidate waiting only for range tasks with a pull request goes in for its design.
        #[arg(long)]
        design_ahead: bool,
        /// Each task's test commit waits for the person's yes to its design (Issue 337).
        #[arg(long)]
        design_first: bool,
        /// The Claude Code model every task of the range runs on (Issue 1258), unless the Issue has
        /// a line `Model: opus` or `Model: sonnet`; none: its default.
        #[arg(long)]
        model: Option<String>,
        /// triage (the one lane): a triage lane beside the project's range, one worker on top of
        /// max_concurrent_workers, taking what serves the goal ledger (Issue 1430); the person's.
        /// The door refuses any other value.
        #[arg(long)]
        lane: Option<String>,
        /// Read here; its content travels over the door.
        #[arg(long)]
        brief_head_file: Option<PathBuf>,
        #[arg(long)]
        replaces: Option<i64>,
        #[arg(long)]
        reason: Option<String>,
        /// end only: end the range only while it is still proposed; otherwise refuse and change
        /// nothing.
        #[arg(long)]
        if_proposed: bool,
        /// approve or resume without asking (the draft and its read, or what a resume replaces,
        /// are still printed).
        #[arg(long)]
        yes: bool,
        /// approve: the read the person looked at, sent instead of the newest read printed; a read
        /// that is not the newest is refused (`stale`).
        #[arg(long)]
        read: Option<i64>,
        /// approve: the merge approval mode the person looked at, sent instead of the one printed;
        /// a mode that is not makibad's is refused (`stale`).
        #[arg(long, value_parser = ["human", "acceptance"])]
        mode: Option<String>,
    },
    /// Read a GitHub repository and propose the owner, project and network hosts makiba needs;
    /// apply them on one answer (Issue 1426), or the kept read `--read` (Issue 1580).
    Setup {
        /// OWNER/NAME of a GitHub repository.
        repo: String,
        /// The project's slug (default: the registered one, else the repository's name).
        #[arg(long)]
        slug: Option<String>,
        /// Apply this kept read of the proposal, and nothing else; nothing is read from GitHub.
        #[arg(long, requires = "slug")]
        read: Option<i64>,
        /// Apply the read without asking (its items are still printed).
        #[arg(long, requires = "read")]
        yes: bool,
    },
    /// Print the approval key's line for `.github/acceptance-approvers`; changes nothing.
    ApprovalKey {
        /// Make the key even when `makiba up`'s scan would not, and record it (Issue 673).
        #[arg(long)]
        make: bool,
        /// Make the operator key instead (Issue 1201), only when `makiba up`'s scan for the
        /// approval key would make it, and record its hash.
        #[arg(long, conflicts_with = "make")]
        operator: bool,
    },
    /// Run the acceptance gate for a pull request at a head; merges nothing.
    Gate {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        pr: i64,
        #[arg(long)]
        head: String,
    },
    /// A pending merge (Issue 432): approve prints the entry (the pull request, head and method,
    /// the gate's reason and each warning) and asks before the person's key lets it land; refuse
    /// ends it. hold and lift (Issue 871) keep makibad from asking for a pull request's merge
    /// itself, and end that hold.
    Merge {
        #[arg(value_parser = ["approve", "refuse", "hold", "lift"])]
        action: String,
        /// approve and refuse: the pending entry's id (`makiba status` lists it).
        pending_id: Option<i64>,
        /// hold and lift: the pull request's repository, `owner/name`.
        #[arg(long)]
        repo: Option<String>,
        /// hold and lift: the pull request's number.
        #[arg(long)]
        pr: Option<i64>,
        /// refuse and hold: why, for the secretary (hold needs it); lift: optional.
        #[arg(long)]
        reason: Option<String>,
        /// approve without asking (the entry is still printed).
        #[arg(long)]
        yes: bool,
    },
    /// Let one stopped case past its holder, once (Issue 948, docs/design/stop-pass.md): prints
    /// the stop's case, checks that its texts give its sums, and asks before the person's key
    /// passes it.
    Pass {
        /// The stop's pending id (`makiba status` lists it).
        pending_id: i64,
        /// pass without asking (the case is still printed).
        #[arg(long)]
        yes: bool,
    },
    /// Restart makibad onto the installed binary; the runs and terminals are kept. Needs the
    /// person key (Issue 1228).
    Restart,
    /// Hand the secretary a request for new work, with the person's key. The text comes by standard
    /// input: UTF-8, 1 to 16384 bytes. It is a wish and no approval: the secretary files Issues for
    /// it or ends it with why there is none, and starts no task on it.
    ///
    /// Exit 0, with a line {"at", "key", "new"}: the request is held under this key; `new` says
    /// whether by this call. 2: the call is malformed. 4: the caller is not the person. 5: another
    /// text, --from or --words-by is held under this key, and stays. After 2, 4 and 5 this call
    /// wrote no request. Any other end (6 when makibad does not answer in 30 seconds) says nothing:
    /// call again with the same key and the same request. 2 and 4 speak of this call alone: after
    /// a call that ended not known, only 0 or 5 says what became of it.
    ///
    /// Since makiba#2884 makibad itself keeps an Issue filed for a request, and each follow-up of
    /// it, out of every range and lane until the person approved a range that lists it by its
    /// number. Since makiba#2919 one read of a range takes one answer from GitHub for each Issue,
    /// so no second answer hides what the first one said. Not seen for sure: a line written on
    /// GitHub itself into a closed Issue that was read before, and one taken out there again before
    /// a read has recorded it. Since makiba#2908 the secretary's own start of such an Issue waits
    /// for the person's yes to an entry about it. The secretary's rules alone hold that it files the
    /// Issue under the request's name, and a follow-up with its origin, and that it starts no such
    /// task with `dispatch` under no Issue number or another Issue's.
    Request {
        /// The caller's own name of the request, 32 characters 0-9a-f: the same request again
        /// takes the same key.
        #[arg(long)]
        key: String,
        /// The program that hands it over: 1 to 32 characters a-z, 0-9 and -, the first a letter.
        #[arg(long)]
        from: String,
        /// Who wrote the words: the person, or an AI whose draft the person pressed.
        #[arg(long, value_parser = ["person", "ai"])]
        words_by: String,
    },
}

/// The longest text of a request, in bytes (`daemon::door::request_verb`, which checks it again).
const REQUEST_TEXT_MAX: u64 = 16 * 1024;

/// The text of a `makiba request`, as it stands on `input`: no more than the most a request holds
/// is read, and one byte that shows an excess.
fn request_text(input: impl std::io::Read) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    input
        .take(REQUEST_TEXT_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read standard input: {e}"))?;
    if bytes.len() as u64 > REQUEST_TEXT_MAX {
        return Err(format!(
            "the text of a request is at most {REQUEST_TEXT_MAX} bytes; nothing was sent"
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| "the text of a request is UTF-8; nothing was sent".to_string())
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// The door's verb and arguments of a verb that goes over the door. Files named by the person
/// are read here (spec section 12), so `makibad` opens no path.
pub fn request(c: Command) -> Result<(&'static str, Value), String> {
    let none = |v: Option<String>| v.map_or(Value::Null, Value::String);
    Ok(match c {
        Command::Up { .. }
        | Command::Down { .. }
        | Command::Upgrade { .. }
        | Command::Base { .. }
        | Command::Doctor
        | Command::Status { .. }
        | Command::Events { .. }
        | Command::HolderCost { .. }
        | Command::Metrics { .. }
        | Command::Move { .. }
        | Command::Screen { .. }
        | Command::Setup { .. }
        | Command::ApprovalKey { .. } => {
            return Err("this verb runs locally, not over the door".into());
        }
        Command::Dispatch {
            kind,
            task_id,
            title,
            brief_file,
            project,
            model,
            branch,
            issue,
            design_first,
        } => {
            let mut args = json!({"kind": kind, "task_id": task_id, "title": title,
                                  "brief": read(&brief_file)?});
            if design_first {
                args["design_first"] = true.into();
            }
            for (k, v) in [("project", project), ("model", model), ("branch", branch)] {
                if let Some(v) = v {
                    args[k] = v.into();
                }
            }
            if let Some(n) = issue {
                args["issue"] = n.into();
            }
            ("dispatch", args)
        }
        Command::Range {
            action,
            range_id,
            issue,
            project,
            issues,
            takes,
            at_once,
            budget_tasks,
            budget_hours,
            budget_fixes,
            follow_ups,
            design_ahead,
            design_first,
            model,
            lane,
            brief_head_file,
            replaces,
            reason,
            if_proposed,
            yes: _,
            read: shown_read,
            mode: shown_mode,
        } => {
            // Issue 1933: the condition travels as an action of its own (belt::range).
            let action = if if_proposed && action == "end" {
                "end_proposed".to_string()
            } else {
                action
            };
            let mut args = json!({"action": action});
            if design_ahead {
                args["design_ahead"] = true.into();
            }
            if design_first {
                args["design_first"] = true.into();
            }
            if let Some(id) = range_id {
                args["id"] = id.into();
            }
            if let Some(n) = issue {
                args["issue"] = n.into();
            }
            if let Some(list) = issues {
                let numbers: Vec<i64> = list
                    .split(',')
                    .map(|n| n.trim().trim_start_matches('#').parse())
                    .collect::<Result<_, _>>()
                    .map_err(|_| format!("--issues is Issue numbers, comma-separated: {list:?}"))?;
                args["issues"] = json!(numbers);
            }
            if let Some(f) = brief_head_file {
                args["brief_head"] = read(&f)?.into();
            }
            for (k, v) in [
                ("project", project),
                ("takes", takes),
                ("reason", reason),
                ("follow_ups", follow_ups),
                ("model", model),
                ("lane", lane),
                ("approval_mode", shown_mode),
            ] {
                if let Some(v) = v {
                    args[k] = v.into();
                }
            }
            for (k, v) in [
                ("at_once", at_once),
                ("budget_tasks", budget_tasks),
                ("budget_fixes", budget_fixes),
                ("replaces", replaces),
                ("read", shown_read),
            ] {
                if let Some(v) = v {
                    args[k] = v.into();
                }
            }
            if let Some(h) = budget_hours {
                // NaN and infinity have no JSON form: sent as null they would read as "no limit".
                if !h.is_finite() || h <= 0.0 {
                    return Err(format!(
                        "--budget-hours is a number of hours above 0, not {h}"
                    ));
                }
                args["budget_hours"] = h.into();
            }
            ("range", args)
        }
        Command::Close {
            task_id,
            abandon,
            reason,
            limit,
            pending,
        } => {
            let mut args = json!({"task_id": task_id, "abandon": abandon});
            for (name, value) in [("reason", reason), ("limit", limit)] {
                if let Some(v) = value {
                    args[name] = v.into();
                }
            }
            if let Some(p) = pending {
                args["pending"] = p.into();
            }
            ("close", args)
        }
        Command::Peek { task_id, lines } => {
            let mut args = json!({"task_id": task_id});
            if let Some(n) = lines {
                args["lines"] = n.into();
            }
            ("peek", args)
        }
        Command::Send {
            to,
            text,
            file,
            typed,
        } => {
            let text = match (text, file) {
                (_, Some(f)) => read(&f)?,
                (Some(t), None) => t,
                (None, None) => return Err("send needs a text or --file".into()),
            };
            ("send", json!({"to": to, "text": text, "typed": typed}))
        }
        Command::Report { state, task, text } => (
            "report",
            json!({"state": state, "task": task, "text": text}),
        ),
        Command::Show { message_id } => ("show", json!({"id": message_id})),
        Command::Pending {
            action,
            pending_id,
            task,
            question,
            background,
            if_yes,
            if_no,
            recommend,
            why,
            edits_tests,
            from,
            to,
        } => {
            let mut args = json!({"action": action});
            if !edits_tests.is_empty() {
                args["edits_tests"] = json!(edits_tests);
            }
            if let Some(id) = pending_id {
                args["id"] = id.into();
            }
            for (k, v) in [
                ("task", task),
                ("question", question),
                ("background", background),
                ("if_yes", if_yes),
                ("if_no", if_no),
                ("recommend", recommend),
                ("why", why),
                ("from", from),
                ("to", to),
            ] {
                if let Some(v) = v {
                    args[k] = v.into();
                }
            }
            ("pending", args)
        }
        Command::Answer {
            pending_id,
            answer,
            note,
            typed,
            decided_by,
            via,
            control,
            shown,
        } => {
            // Issue 1764: with no arguments it is the person's walk, which runs locally.
            let (Some(pending_id), Some(answer)) = (pending_id, answer) else {
                return Err(
                    "answer names a pending id and yes, no or explain; with no arguments at all it lists what waits"
                        .into(),
                );
            };
            let mut args =
                json!({"id": pending_id, "answer": answer, "note": none(note), "typed": typed});
            if let Some(d) = decided_by {
                args["decided_by"] = d.into();
            }
            // Issue 2398: sent only when named, so a bare line's request stays as it was.
            if let Some(v) = via {
                args["via"] = v.into();
            }
            if let Some(c) = control {
                args["control"] = c.into();
            }
            if let Some(v) = shown {
                args["shown"] = v.into();
            }
            ("answer", args)
        }
        Command::Pr {
            state,
            repo,
            pr,
            head,
            task,
        } => (
            "pr",
            json!({"state": state, "repo": repo, "pr": pr, "head": head, "task": task}),
        ),
        Command::Transfer { task, file, reason } => (
            "transfer",
            json!({"task": task, "file": file, "reason": reason}),
        ),
        Command::Admit { task, reason } => ("admit", json!({"task": task, "reason": reason})),
        Command::Push { task, head: None } => ("push", json!({"task": task})),
        Command::Push {
            task,
            head: Some(head),
        } => ("push", json!({"task": task, "head": head})),
        Command::Review {
            task,
            kind,
            allowed,
            reason,
        } => {
            let allowed = allowed
                .parse::<i64>()
                .map_or_else(|_| json!(allowed), |n| json!(n));
            let mut args = json!({"task": task, "allowed": allowed, "reason": reason});
            if let Some(kind) = kind {
                args["kind"] = json!(kind);
            }
            ("review", args)
        }
        Command::Suite { task_id, reason } => (
            "suite",
            json!({"state": "release", "task": task_id, "reason": reason}),
        ),
        Command::Project {
            slug,
            repo,
            hosts,
            groups,
        } => {
            let mut args = json!({"slug": slug, "repo": repo});
            if let Some(h) = hosts {
                args["hosts"] = h.into();
            }
            if !groups.is_empty() {
                args["groups"] = json!(groups);
            }
            ("project", args)
        }
        Command::Update { task, base } => ("update", json!({"task": task, "base": base})),
        Command::Renew { handover_file } => ("renew", json!({"handover": read(&handover_file)?})),
        Command::Mark { label, end } => {
            let mut args = json!({});
            if let Some(label) = label {
                args["label"] = label.into();
            }
            if end {
                args["end"] = true.into();
            }
            ("mark", args)
        }
        Command::Handover { handover_file } => {
            ("handover", json!({"handover": read(&handover_file)?}))
        }
        Command::Note { task, topic, text } => {
            ("note", json!({"task": task, "topic": topic, "text": text}))
        }
        Command::Candidate {
            pattern,
            decision,
            reason,
        } => (
            "candidate",
            json!({"pattern": pattern, "decision": decision, "reason": reason}),
        ),
        Command::Goal { action, repo, file } => {
            let mut args = json!({"action": action, "repo": repo});
            if let Some(f) = file {
                args["text"] = if f == "-" {
                    let mut t = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
                        .map_err(|e| format!("cannot read standard input: {e}"))?;
                    t
                } else {
                    read(Path::new(&f))?
                }
                .into();
            } else if action != "show" {
                return Err(format!(
                    "{action} needs the draft: a file, or - for standard input"
                ));
            }
            ("goal", args)
        }
        Command::Config {
            action,
            key,
            value,
            project,
        } => (
            "config",
            json!({"action": action, "key": key, "value": none(value), "project": none(project)}),
        ),
        Command::Gate { repo, pr, head } => ("gate", json!({"repo": repo, "pr": pr, "head": head})),
        Command::Merge {
            action,
            pending_id,
            repo,
            pr,
            reason,
            ..
        } => {
            let mut args = match (action.as_str(), pending_id, repo, pr) {
                ("hold" | "lift", None, Some(repo), Some(pr)) => {
                    json!({"action": action, "repo": repo, "pr": pr})
                }
                ("hold" | "lift", ..) => {
                    return Err(format!(
                        "merge {action} takes --repo <owner/name> and --pr <n>, and no pending id"
                    ));
                }
                (_, Some(id), None, None) => json!({"action": action, "id": id}),
                _ => {
                    return Err(format!(
                        "merge {action} takes a pending id, and neither --repo nor --pr"
                    ));
                }
            };
            if let Some(r) = reason {
                args["reason"] = r.into();
            }
            ("merge", args)
        }
        // `shown` is put in by `main`, from the case it printed.
        Command::Pass { pending_id, .. } => ("pass", json!({"id": pending_id})),
        Command::Restart => ("restart", json!({})),
        Command::Request {
            key,
            from,
            words_by,
        } => {
            let text = request_text(std::io::stdin().lock())?;
            (
                "request",
                json!({"key": key, "from": from, "words_by": words_by, "text": text}),
            )
        }
    })
}

/// How long a request waits for the door's answer. The gate reads GitHub and git, trying a failed
/// read again (Issue 512): it may take minutes, and `merge` (the person's `merge approve`) runs it.
fn wait_for(verb: &str) -> Duration {
    if verb == "gate" || verb == "merge" {
        GATE_WAIT
    } else {
        Duration::from_secs(30)
    }
}

/// Send one request to the door and read its answer line.
fn ask(verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
    ask_idem(verb, args, None).map_err(|(kind, message, _)| (kind, message))
}

/// As `ask`, with one deadline for the whole exchange (Issue 2882): the socket's own time runs
/// anew at each read, so a door that answers byte by byte would hold the caller without end. Past
/// it the outcome is not known.
fn ask_by(verb: &'static str, args: Value, limit: Duration) -> Result<Value, (ErrorKind, String)> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ask(verb, args));
    });
    rx.recv_timeout(limit).unwrap_or_else(|_| {
        Err((
            ErrorKind::Unavailable,
            format!(
                "makibad gave no answer in {} seconds: whether it holds the request is not known",
                limit.as_secs()
            ),
        ))
    })
}

/// As `ask`, with the request's `idem` when given. The third part of a failure says whether the
/// request was written to the door (its answer was then lost, not refused).
pub(crate) fn ask_idem(
    verb: &str,
    args: Value,
    idem: Option<&str>,
) -> Result<Value, (ErrorKind, String, bool)> {
    let mut written = false;
    ask_written(verb, args, idem, &mut written).map_err(|(kind, message)| (kind, message, written))
}

fn ask_written(
    verb: &str,
    args: Value,
    idem: Option<&str>,
    written: &mut bool,
) -> Result<Value, (ErrorKind, String)> {
    let unavailable = |e: String| (ErrorKind::Unavailable, e);
    if door_off() {
        return Err(unavailable(
            "MAKIBA_DOOR=none: the door's socket is off, so there is nothing to call".into(),
        ));
    }
    let path = door_path().ok_or_else(|| {
        unavailable("neither MAKIBA_DOOR nor XDG_RUNTIME_DIR is set: no door to call".into())
    })?;
    let mut req = json!({"v": 1, "verb": verb, "args": args});
    if let Some(key) = sender_key().map_err(|e| (ErrorKind::Usage, e))? {
        req["key"] = Value::String(key);
    }
    if let Some(idem) = idem {
        req["idem"] = Value::String(idem.to_string());
    }
    let mut s = crate::transport::connect(&path)
        .map_err(|e| unavailable(format!("makibad is not running ({}: {e})", path.display())))?;
    let io = |e: std::io::Error| unavailable(format!("the door: {e}"));
    s.set_read_timeout(Some(wait_for(verb))).map_err(io)?;
    writeln!(s, "{req}").map_err(io)?;
    *written = true;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(io)?;
    serde_json::from_str(&line).map_err(|e| {
        (
            ErrorKind::Internal,
            format!("the door answered {line:?}: {e}"),
        )
    })
}

pub fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// A preview's refusal: the kind it exits with and what it says.
type Refusal = (ErrorKind, String);

/// Stored text as an approval preview prints it (Issue 1773): every control character but the
/// newline and the tab, and every bidirectional or other format mark, as `\u{..}`, so text an agent
/// wrote or GitHub held cannot move the cursor, clear the screen or reorder what the person reads
/// before the question. Only what reaches the terminal is escaped: the text the approval's sum and
/// signature bind is the stored one.
pub(crate) fn terminal_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            // Unicode 15's format characters (Cf), with the line and paragraph separators and
            // the unassigned code points beside them.
            let format = matches!(c,
                '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
                | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}'
                | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e007f}');
            if (c.is_control() && c != '\n' && c != '\t') || format {
                format!("\\u{{{:x}}}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// `println!` through [`terminal_safe`]. An approval preview names it `println` inside its own
/// body, so every line it prints, one added later included, reaches the terminal escaped.
macro_rules! safe_println {
    ($($t:tt)*) => {
        std::println!("{}", terminal_safe(&format!($($t)*)))
    };
}

/// Before `range approve`: print the draft and `makibad`'s newest complete read of it, read from
/// `state.db` as `status` reads it, with its id, and ask on the terminal unless `yes`. The read's
/// id goes with the approval (or the read named with `--read`, Issue 408), so a read made since is
/// refused (`stale`) instead of approved unseen. So does the merge approval mode printed, the one
/// the approval fixes (the range's `approves_under`, Issue 326): a mode `makibad` no longer has is
/// refused (`stale`); with none known, nothing is sent. Returns the read and the mode, or why the
/// mode is not known (Issue 638). A `state.db` that cannot be opened or read is `unavailable`; the
/// draft's own state (no such range, no complete read, the person's no) is `conflict`.
fn approve_preview(id: i64, yes: bool) -> Result<(i64, Result<String, &'static str>), Refusal> {
    // Issue 1773: the draft's text, Issue titles and every other line printed, escaped.
    macro_rules! println { ($($t:tt)*) => { safe_println!($($t)*) }; }
    let status = crate::status_local::read_here().map_err(|e| (ErrorKind::Unavailable, e))?;
    let conflict = |e: String| (ErrorKind::Conflict, e);
    let range = status["ranges"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["id"] == json!(id)))
        .ok_or_else(|| conflict(format!("no range {id} in state.db")))?;
    let read = range["read_id"].as_i64().ok_or_else(|| {
        conflict(format!(
            "range {id} has no complete read yet; wait for makibad to read it"
        ))
    })?;
    let text = |k: &str| range[k].as_str().unwrap_or("-").to_string();
    println!("Range {id} of {} ({})", text("project"), text("status"));
    println!("Issues: {}", range["issues"]);
    // Issue 1970: what running the range will change for the person.
    if let Some(lines) = range["statement"]["lines"].as_array() {
        println!("What running it changes:");
        for l in lines {
            println!("  - {}", l["text"].as_str().unwrap_or("-"));
        }
    }
    println!("Takes: {}", text("takes"));
    println!(
        "At once: {}; tasks in all: {}",
        range["at_once"], range["budget"]["tasks"]
    );
    println!(
        "Hours from approval: {}; fixes of a task's pull request before it asks: {}",
        range["budget"]["hours"]
            .as_f64()
            .map_or("no limit".to_string(), |h| h.to_string()),
        range["budget"]["fixes"]
    );
    println!(
        "Follow-ups found on the way: {}",
        match range["follow_ups"].as_str() {
            Some("inside") =>
                "inside (taken from the budget, unless they need a host, name a stop line or come from a request)",
            Some("ask") => "ask (each one is a new range)",
            _ => "-",
        }
    );
    // Issue 2932: a triage lane starts an Issue with the stop line `decision` with its design.
    let lane = range["lane"] == json!("triage");
    println!(
        "Design ahead: {}",
        if range["design_ahead"] == json!(true) {
            if lane {
                "yes (a candidate waiting for range tasks with a pull request goes in for its design only; an Issue with the stop line decision waits until its dependencies are closed)"
            } else {
                "yes (a candidate waiting for range tasks with a pull request goes in for its design only)"
            }
        } else {
            "no"
        }
    );
    println!(
        "Design first: {}",
        if range["design_first"] == json!(true) {
            if lane {
                "yes (each task's test commit waits for your yes to its design; of an Issue with the stop line decision nothing at all is pushed before your own yes)"
            } else {
                "yes (each task's test commit waits for your yes to its design)"
            }
        } else if lane {
            "for each Issue with the stop line decision: yes (nothing of it is pushed before your own yes to its design); for the others: no"
        } else {
            "no"
        }
    );
    // Issue 1258: the model the range's tasks run on, which the approval fixes; a candidate whose
    // Issue chooses its own says so below (Issue 1513).
    println!("Model: {}", range["model"].as_str().unwrap_or("default"));
    // Issue 1430: a triage lane says so, and names the goals it works toward.
    if lane {
        // makibad's recorded capacity; else this shell's setting, read as the dispatcher reads it
        // (`MAKIBA_MAX_CONCURRENT_WORKERS`, default 4), without the dispatcher's database code.
        let cap = range["slots"]["max_concurrent_workers"]
            .as_i64()
            .unwrap_or_else(|| {
                std::env::var("MAKIBA_MAX_CONCURRENT_WORKERS")
                    .ok()
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(4)
            });
        println!(
            "lane: triage (beside the project's range; one worker on top of max_concurrent_workers {cap})"
        );
        println!("works toward: {}", works_toward(&status, range));
    }
    println!("On approval: {}", on_approval(&status, range, id));
    // Issue 383: makibad's mode, the one the gate reads; this shell's only beside it. Issue 326:
    // the mode approving this draft fixes, as status shows it for the range.
    let mode = range["approves_under"].as_str().unwrap_or("unknown");
    // Issue 638: makibad records its mode only once subscribed, after its heartbeat and its door.
    let fixes = range["approves_under"].as_str().map(str::to_string).ok_or(
        if status["makibad"]["running"] != json!(true) {
            "makibad is not running"
        } else if status["makibad"]["subscribed"] != json!(true) {
            "makibad is starting and has not recorded it yet"
        } else {
            "makibad has not recorded it"
        },
    );
    let here = status["merge_approval_mode_here"].as_str().unwrap_or("-");
    // Issue 1547: a project's own setting decides, whatever this shell says.
    if let Some(slug) = set_for(&status, &range["project"]) {
        println!("Merge approval mode: {mode} (project {slug}'s setting)");
    } else if mode == here {
        println!("Merge approval mode: {mode} (makibad's)");
    } else {
        println!("Merge approval mode: {mode} (makibad's); this shell says {here}");
    }
    println!("Brief head:\n{}", text("brief_head"));
    println!(
        "Read {read} at {} - in the order they would go in:",
        text("read_at")
    );
    let repo = status["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["slug"] == range["project"])
        .and_then(|p| p["repo"].as_str())
        .unwrap_or("");
    for c in range["candidates"].as_array().into_iter().flatten() {
        let waits: Vec<String> = c["design_only_waits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| format!("#{n}"))
            .collect();
        let what = if c["admitted"] == json!(true) && !waits.is_empty() {
            format!(
                "admitted for its design only, waits for {}",
                waits.join(", ")
            )
        } else if c["design_first"] == json!(true) {
            "admitted, starts with its design: built only after your yes".to_string()
        } else if c["admitted"] == json!(true) {
            "admitted".to_string()
        } else {
            format!("left out: {}", c["left_out_why"].as_str().unwrap_or("-"))
        };
        // Issue 1513: the model an admitted Issue's own line chooses, over the range's.
        let model = match c["model"].as_str() {
            Some(m) if c["admitted"] == json!(true) => format!(", Model: {m}"),
            _ => String::new(),
        };
        // Issue 1532: the person's own title of it, with the title on GitHub under it.
        let title = c["title"].as_str().unwrap_or("");
        let own = crate::status_local::issue_words(
            status["issue_words"].as_array().map_or(&[], Vec::as_slice),
            status["conversation_language"].as_str().unwrap_or(""),
            repo,
            c["issue"].as_i64().unwrap_or_default(),
            title,
        )
        .and_then(|w| w["title"].as_str());
        // Issue 2884: what the approval fixes of where it came from.
        let sources: std::collections::BTreeSet<&str> = c["from_requests"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| r["source"].as_str().unwrap_or("-"))
            .collect();
        let mut origin: String = sources
            .iter()
            .map(|s| format!(", from a request sent through {s}"))
            .collect();
        if c["origin_unread"].as_array().is_some_and(|u| !u.is_empty()) {
            origin.push_str(", origin not known");
        }
        println!(
            "  #{} {} - {what}{model}{origin}",
            c["issue"],
            own.unwrap_or(title)
        );
        if own.is_some() {
            println!("      {title}");
        }
    }
    if yes {
        return Ok((read, fixes));
    }
    print!("Approve range {id}? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| conflict(format!("cannot read the answer: {e}")))?;
    if answer.trim().eq_ignore_ascii_case("y") {
        Ok((read, fixes))
    } else {
        Err(conflict("not approved".into()))
    }
}

/// What approving draft `id` does to the project's other ranges (Issue 764), from the same read
/// as the rest of the preview; the door decides it again in the approval's transaction. A
/// `replaces` naming a range `active` or `paused` replaces it; one naming a range that has ended
/// (or that `status` no longer lists) is ignored. The project's other active and paused ranges
/// are replaced (Issue 798); its older drafts end.
fn set_for<'a>(status: &'a Value, project: &Value) -> Option<&'a str> {
    status["projects"]
        .as_array()?
        .iter()
        .find(|p| p["slug"] == *project && p["merge_approval_mode_set"].is_string())?["slug"]
        .as_str()
}

fn on_approval(status: &Value, range: &Value, id: i64) -> String {
    let all: Vec<&Value> = status["ranges"].as_array().into_iter().flatten().collect();
    let project = &range["project"];
    // Issue 1430: a lane and an ordinary range replace only their own kind.
    let of_project = |r: &&&Value| {
        r["project"] == *project && r["id"] != json!(id) && r["lane"] == range["lane"]
    };
    let state = |n: i64| {
        all.iter()
            .find(|r| r["id"] == json!(n))
            .and_then(|r| r["status"].as_str())
            .unwrap_or("ended")
    };
    let mut said = Vec::new();
    let mut replaced = Vec::new();
    if let Some(old) = range["replaces"].as_i64() {
        if ["active", "paused"].contains(&state(old)) {
            replaced.push(old);
        } else {
            said.push(format!(
                "range {old}, which it names to replace, has ended: ignored"
            ));
        }
    }
    // Issue 798: the project's other active range and its paused ones, as the door replaces them.
    for r in all.iter().filter(of_project) {
        if (r["status"] == "active" || r["status"] == "paused")
            && let Some(n) = r["id"].as_i64()
            && !replaced.contains(&n)
        {
            replaced.push(n);
        }
    }
    for old in &replaced {
        said.push(ends_as_replaced(*old, state(*old)));
    }
    let drafts: Vec<String> = all
        .iter()
        .filter(of_project)
        .filter(|r| r["status"] == "proposed" && r["id"].as_i64().is_some_and(|n| n < id))
        .map(|r| format!("range {}", r["id"]))
        .collect();
    if !drafts.is_empty() {
        said.push(format!(
            "the older drafts {} end as replaced",
            drafts.join(", ")
        ));
    }
    if said.is_empty() {
        "no other range of the project changes".to_string()
    } else {
        said.join("; ")
    }
}

/// The goal ledger's clauses a triage lane works toward (Issue 1430), headings only, in the
/// ledger's order: `G1 <heading>; G2 <heading>`; or why there are none.
fn works_toward(status: &Value, range: &Value) -> String {
    use crate::work_discovery::goals::{GoalStatus, load_goals};
    let repo = status["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["slug"] == range["project"])
        .and_then(|p| p["repo"].as_str());
    let Some(repo) = repo else {
        return "no goal ledger (the project has no GitHub repository)".into();
    };
    let g = load_goals(&goals_dir(), repo);
    match g.status {
        GoalStatus::Ok => g
            .clauses
            .iter()
            .map(|c| format!("{} {}", c.id, c.heading))
            .collect::<Vec<_>>()
            .join("; "),
        GoalStatus::Unset => "no goal ledger".into(),
        GoalStatus::Error => format!(
            "the goal ledger cannot be read: {}",
            g.error.unwrap_or_default()
        ),
    }
}

/// How the preview of an approval or a resume says that range `old`, now `state`, is replaced.
fn ends_as_replaced(old: i64, state: &str) -> String {
    format!("range {old} ({state}) ends as replaced; its running tasks go on to their own end")
}

/// Before `range resume` (Issue 840): print the range and what resuming it replaces, read from
/// `state.db` as `status` reads it, and ask on the terminal unless `yes`. The door decides the
/// replaced ranges again in the resume's transaction (Issues 794, 1081); this preview is not bound
/// to it, as approve's "On approval" line is not. A `state.db` that cannot be opened or read is
/// `unavailable`; no such range, or the person's no, is `conflict`, and nothing is sent.
fn resume_preview(id: i64, yes: bool) -> Result<(), Refusal> {
    let status = crate::status_local::read_here().map_err(|e| (ErrorKind::Unavailable, e))?;
    let conflict = |e: String| (ErrorKind::Conflict, e);
    let range = status["ranges"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["id"] == json!(id)))
        .ok_or_else(|| conflict(format!("no range {id} in state.db")))?;
    let text = |k: &str| range[k].as_str().unwrap_or("-").to_string();
    println!("Range {id} of {} ({})", text("project"), text("status"));
    println!("On resume: {}", on_resume(&status, range));
    if yes {
        return Ok(());
    }
    print!("Resume range {id}? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| conflict(format!("cannot read the answer: {e}")))?;
    if answer.trim().eq_ignore_ascii_case("y") {
        Ok(())
    } else {
        Err(conflict("not resumed".into()))
    }
}

/// What resuming `range` does to the project's other ranges (`replaced_by_resume`).
fn on_resume(status: &Value, range: &Value) -> String {
    let live = crate::status_local::replaced_by_resume(status, range);
    if live.is_empty() {
        return "no other range of the project changes".to_string();
    }
    live.iter()
        .map(|(n, state)| ends_as_replaced(*n, state))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Before `merge approve` (Issue 432): print the pending merge entry's text as `makibad` wrote it,
/// read from `state.db`, and `makibad`'s mode beside it, and ask on the terminal unless `yes`. The
/// SHA-256 of the text printed goes with the approval, so an entry changed since is refused
/// (`stale`) instead of approved unseen. A `state.db` that cannot be opened or read is
/// `unavailable` (Issue 658, as Issue 638 for `range approve`), also in the entry's own read
/// (Issue 1020); the entry's own state (no such
/// entry, not a merge, not open, the person's no) is `conflict`. Issue 1603: before the question,
/// the warnings once more in the conversation language, from fixed sentences; they are no part
/// of the text and its sum.
fn merge_preview(id: i64, yes: bool) -> Result<(String, String), Refusal> {
    // Issue 1773: the entry's text and warning lines printed escaped; `text`, which the sum and
    // the signature bind, is returned as stored.
    macro_rules! println { ($($t:tt)*) => { safe_println!($($t)*) }; }
    let status = crate::status_local::read_here().map_err(|e| (ErrorKind::Unavailable, e))?;
    let conflict = |e: String| (ErrorKind::Conflict, e);
    let lang = status["conversation_language"].as_str().unwrap_or("en");
    let (text, shown, warnings) =
        crate::status_local::merge_entry_here(id, lang).map_err(entry_refusal)?;
    print!("{}", terminal_safe(&text));
    // Issue 1547: the mode of the project of the entry's task.
    let row = |key: &str, field: &str, value: &Value| {
        status[key]
            .as_array()
            .and_then(|a| a.iter().find(|v| v[field] == *value))
    };
    let project = row("pending", "id", &json!(id))
        .and_then(|p| row("runs", "task_id", &p["task_id"]))
        .map_or(Value::Null, |r| r["project"].clone());
    match set_for(&status, &project) {
        Some(slug) => {
            let mode = row("projects", "slug", &project)
                .and_then(|p| p["merge_approval_mode"].as_str())
                .unwrap_or("unknown");
            println!("Merge approval mode: {mode} (project {slug}'s setting)");
        }
        None => {
            let mode = status["merge_approval_mode"].as_str().unwrap_or("unknown");
            println!("Merge approval mode: {mode} (makibad's)");
        }
    }
    // Issue 2907: that the work came from a request, which is no part of the text either.
    if let Some(p) = row("pending", "id", &json!(id)) {
        for line in crate::status_local::request_lines(p) {
            println!("{line}");
        }
    }
    if !warnings.is_empty() {
        println!(
            "{}",
            crate::words::Words::new(lang).get("merge.confirm.warnings")
        );
        for line in &warnings {
            println!("  {line}");
        }
    }
    if yes {
        return Ok((text, shown));
    }
    print!("Approve the merge of entry {id}? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| conflict(format!("cannot read the answer: {e}")))?;
    if answer.trim().eq_ignore_ascii_case("y") {
        Ok((text, shown))
    } else {
        Err(conflict("not approved".into()))
    }
}

/// Before `pass` (Issue 948, docs/design/stop-pass.md sections 2 and 3.1): read the stop from
/// `state.db`, check that its texts give its sums before anything is printed, print its case and
/// sum, and ask on the terminal unless `yes`. The sum goes with the pass, so an entry changed
/// since is refused (`stale`). A `state.db` that cannot be read is `unavailable`; the entry's own
/// state (no such entry, no case, not open, sums its texts do not give, the person's no) is
/// `conflict`, and nothing is sent.
fn pass_preview(id: i64, yes: bool) -> Result<String, Refusal> {
    let conflict = |e: String| (ErrorKind::Conflict, e);
    let pass = crate::status_local::pass_entry_here(id).map_err(|(unreadable, e)| {
        if unreadable {
            (ErrorKind::Unavailable, e)
        } else {
            conflict(e)
        }
    })?;
    crate::stop_pass::check(&pass).map_err(|e| {
        conflict(format!(
            "pending entry {id}: its texts do not give its sums ({e}); nothing shown, nothing passed"
        ))
    })?;
    let sum = pass["case_sum"].as_str().unwrap_or_default().to_string();
    print!("{}", pass["case_text"].as_str().unwrap_or_default());
    println!("case sum: {sum}");
    if yes {
        return Ok(sum);
    }
    print!("Pass the stop of entry {id} once? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| conflict(format!("cannot read the answer: {e}")))?;
    if answer.trim().eq_ignore_ascii_case("y") {
        Ok(sum)
    } else {
        Err(conflict("not passed".into()))
    }
}

/// A verb that goes over the door: send it and print the answer.
pub fn main(c: Command) -> ExitCode {
    // Issue 1764: `answer` with no argument at all is the person's walk over what waits.
    if let Command::Answer {
        pending_id: None,
        answer: None,
        note: None,
        typed: false,
        decided_by: None,
        via: None,
        control: None,
        shown: None,
    } = &c
    {
        return crate::answer_walk::main();
    }
    // Issue 1201: no key for the operator is refused before any preview or local read.
    if let Err(e) = sender_key() {
        eprintln!("makiba: usage: {e}");
        return exit(ErrorKind::Usage.exit_code());
    }
    let pass_preview_of = match &c {
        Command::Pass { pending_id, yes } => Some((*pending_id, *yes)),
        _ => None,
    };
    let merge_preview_of = match &c {
        // With no id, `request` refuses it as usage before any preview.
        Command::Merge {
            action,
            pending_id: Some(pending_id),
            yes,
            ..
        } if action == "approve" => Some((*pending_id, *yes)),
        _ => None,
    };
    // Issue 840: a resume shows what it replaces first. Not for the operator, whose resume the
    // door refuses (`denied`) as it always has; a resume with no id goes to the door as before.
    let resume_preview_of = match &c {
        Command::Range {
            action,
            range_id: Some(range_id),
            yes,
            ..
        } if action == "resume" && !acting_operator().unwrap_or(false) => Some((*range_id, *yes)),
        _ => None,
    };
    let preview = match &c {
        Command::Range {
            action,
            range_id,
            yes,
            ..
        } if action == "approve" => Some(((*range_id).ok_or("approve names a range id"), *yes)),
        _ => None,
    };
    let (verb, mut request) = match request(c) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("makiba: usage: {e}");
            return exit(ErrorKind::Usage.exit_code());
        }
    };
    if let Some((id, yes)) = pass_preview_of {
        match pass_preview(id, yes) {
            Ok(shown) => request["shown"] = shown.into(),
            Err((kind, e)) => {
                eprintln!("makiba: {e}");
                return exit(kind.exit_code());
            }
        }
    }
    if let Some((id, yes)) = resume_preview_of
        && let Err((kind, e)) = resume_preview(id, yes)
    {
        eprintln!("makiba: {e}");
        return exit(kind.exit_code());
    }
    if let Some((id, yes)) = merge_preview_of {
        match merge_preview(id, yes).and_then(|(text, shown)| {
            merge_signature(id, &text).map(|signature| (shown, signature))
        }) {
            Ok((shown, signature)) => {
                request["shown"] = shown.into();
                if let Some(s) = signature {
                    request["signature"] = s.into();
                }
            }
            Err((kind, e)) => {
                eprintln!("makiba: {e}");
                return exit(kind.exit_code());
            }
        }
    }
    if let Some((id, yes)) = preview {
        match id
            .map_err(|e| (ErrorKind::Conflict, String::from(e)))
            .and_then(|id| approve_preview(id, yes))
        {
            Ok((read, mode)) => {
                // A read named with `--read` goes as named; else the newest read printed.
                if request["read"].is_null() {
                    request["read"] = read.into();
                }
                // A mode named with `--mode` goes as named; else the mode printed (Issue 326).
                if request["approval_mode"].is_null() {
                    let mode = match mode {
                        Ok(mode) => mode,
                        Err(why) => {
                            eprintln!(
                                "makiba: makibad's merge approval mode is not known ({why}); nothing approved; run this again once makiba status shows makibad's merge approval mode"
                            );
                            return exit(ErrorKind::Conflict.exit_code());
                        }
                    };
                    request["approval_mode"] = mode.into();
                }
            }
            Err((kind, e)) => {
                eprintln!("makiba: {e}");
                return exit(kind.exit_code());
            }
        }
    }
    let answer = match verb {
        "request" => ask_by(verb, request, wait_for(verb)),
        _ => ask(verb, request),
    };
    match answer {
        Ok(answer) if answer["ok"] == json!(true) => {
            println!("{}", answer["result"]);
            exit(EXIT_OK)
        }
        Ok(answer) => {
            let e = &answer["error"];
            let kind = e["kind"].as_str().unwrap_or("internal");
            eprintln!(
                "makiba: {kind}: {}",
                e["message"].as_str().unwrap_or_default()
            );
            if let Some(hint) = e["hint"].as_str().filter(|h| !h.is_empty()) {
                eprintln!("{hint}");
            }
            // Issue 340: a makibad of another build may not know what this makiba asks.
            if let Some(other) = crate::build::other_build_line(&answer) {
                eprintln!("{other}");
            }
            let code = ErrorKind::ALL
                .iter()
                .find(|k| k.as_str() == kind)
                .map_or(ErrorKind::Internal.exit_code(), |k| k.exit_code());
            exit(code)
        }
        Err((kind, message)) => {
            eprintln!("makiba: {}: {message}", kind.as_str());
            exit(kind.exit_code())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(a: &[&str]) -> Result<(&'static str, Value), String> {
        let m = Makiba::try_parse_from(std::iter::once("makiba").chain(a.iter().copied()))
            .map_err(|e| e.to_string())?;
        request(m.verb)
    }

    /// Issue 798: the preview before an approval names every active and paused range of the
    /// project as replaced, as the door does, and no range of another project.
    #[test]
    fn on_approval_names_the_paused_ranges_of_the_project() {
        let status = json!({"ranges": [
            {"id": 1, "project": "p", "status": "active"},
            {"id": 2, "project": "p", "status": "paused"},
            {"id": 3, "project": "q", "status": "paused"},
            {"id": 4, "project": "p", "status": "proposed"},
        ]});
        let range = json!({"id": 4, "project": "p", "replaces": null});
        let said = on_approval(&status, &range, 4);
        assert!(said.contains("range 1 (active) ends as replaced"), "{said}");
        assert!(said.contains("range 2 (paused) ends as replaced"), "{said}");
        assert!(!said.contains("range 3"), "{said}");
    }

    /// Issue 516: `review` sends `kind` when it is given (diff or design), and none otherwise.
    #[test]
    fn review_sends_the_allowance_kind_when_given() {
        let base = ["review", "--task", "t", "--allowed", "2", "--reason", "r"];
        let (verb, v) = req(&base).unwrap();
        assert_eq!(verb, "review");
        assert_eq!(v, json!({"task": "t", "allowed": 2, "reason": "r"}));
        let with = [&base[..], &["--kind", "design"]].concat();
        let (_, v) = req(&with).unwrap();
        assert_eq!(
            v,
            json!({"task": "t", "kind": "design", "allowed": 2, "reason": "r"})
        );
        let bad = [&base[..], &["--kind", "ci"]].concat();
        assert!(req(&bad).is_err());
    }

    /// Issue 512: `merge` runs the gate, which tries a failed read of GitHub again, so the
    /// person's `merge approve` waits as long as `gate` does; other verbs keep the short wait.
    #[test]
    fn merge_waits_as_long_as_the_gate() {
        assert_eq!(wait_for("merge"), GATE_WAIT);
        assert_eq!(wait_for("gate"), GATE_WAIT);
        assert_eq!(wait_for("status"), Duration::from_secs(30));
    }

    /// `dispatch` reads the brief file itself and sends its content as `brief`.
    #[test]
    fn dispatch_sends_the_files_content_and_needs_its_four_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("b.md");
        std::fs::write(&f, "do it\n").unwrap();
        let f = f.to_str().unwrap();
        let (verb, v) = req(&[
            "dispatch",
            "--kind",
            "code",
            "--task-id",
            "t",
            "--title",
            "T",
            "--brief-file",
            f,
            "--project",
            "p",
            "--model",
            "m",
            "--branch",
            "b",
        ])
        .unwrap();
        assert_eq!(verb, "dispatch");
        assert_eq!(
            v,
            json!({"kind": "code", "task_id": "t", "title": "T", "brief": "do it\n",
                   "project": "p", "model": "m", "branch": "b"})
        );
        assert!(req(&["dispatch", "--kind", "code", "--task-id", "t"]).is_err());
        assert!(req(&["dispatch", "--kind"]).is_err());
        assert!(req(&["dispatch", "--bogus", "x"]).is_err());
    }

    /// `pr` sends its four flags, the PR number as a number, and refuses what is missing.
    #[test]
    fn pr_sends_its_flags_and_needs_all_four() {
        let head = "a".repeat(40);
        let (verb, v) = req(&[
            "pr", "pushed", "--repo", "o/n", "--pr", "7", "--head", &head, "--task", "t",
        ])
        .unwrap();
        assert_eq!(verb, "pr");
        assert_eq!(
            v,
            json!({"state": "pushed", "repo": "o/n", "pr": 7, "head": head, "task": "t"})
        );
        assert!(req(&["pr", "opened", "--repo", "o/n"]).is_err());
        assert!(req(&["pr", "bogus", "--repo", "o/n"]).is_err());
        assert!(req(&["pr", "opened", "--pr", "x"]).is_err());
    }

    /// `range propose` sends the budgets; hours that are no finite number above 0 are refused
    /// here, since NaN and infinity would travel as null and read as "no limit".
    #[test]
    fn range_propose_sends_the_budgets_and_refuses_hours_that_are_no_number() {
        let propose = |more: &[&str]| {
            let mut a = vec!["range", "propose", "--project", "p", "--issues", "1,2"];
            a.extend_from_slice(more);
            req(&a)
        };
        let (verb, v) = propose(&["--budget-hours", "1.5", "--budget-fixes", "2"]).unwrap();
        assert_eq!(verb, "range");
        assert_eq!(v["budget_hours"], json!(1.5));
        assert_eq!(v["budget_fixes"], json!(2));
        let (_, v) = propose(&[]).unwrap();
        assert!(v.get("budget_hours").is_none() && v.get("budget_fixes").is_none());
        // Neither follow_ups nor design_ahead unless named: makibad's defaults hold (Issue 284).
        assert!(v.get("follow_ups").is_none() && v.get("design_ahead").is_none());
        let (_, v) = propose(&["--follow-ups", "ask", "--design-ahead"]).unwrap();
        assert_eq!(v["follow_ups"], json!("ask"));
        assert_eq!(v["design_ahead"], json!(true));
        // Issue 337: design_first only when named.
        assert!(v.get("design_first").is_none());
        let (_, v) = propose(&["--design-first"]).unwrap();
        assert_eq!(v["design_first"], json!(true));
        for bad in ["NaN", "inf", "-inf", "0", "-1"] {
            let flag = format!("--budget-hours={bad}");
            assert!(propose(&[&flag]).is_err(), "{bad}");
        }
    }

    /// `merge` (Issue 432) sends the action and the entry's id, and refuse its reason; an action
    /// other than approve and refuse, or no id, is refused here.
    #[test]
    fn merge_sends_its_action_and_the_entrys_id() {
        assert_eq!(
            req(&["merge", "approve", "4", "--yes"]).unwrap(),
            ("merge", json!({"action": "approve", "id": 4}))
        );
        assert_eq!(
            req(&["merge", "refuse", "4", "--reason", "not now"]).unwrap(),
            (
                "merge",
                json!({"action": "refuse", "id": 4, "reason": "not now"})
            )
        );
        assert!(req(&["merge", "request", "4"]).is_err());
        assert!(req(&["merge", "approve"]).is_err());
    }
}
