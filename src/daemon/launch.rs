//! Launching a prepared run (Issue M3-4): the step where a worker's environment is decided.
//!
//! A launch at `settings_ready` (M3-2) gets a key, whose hash goes into `agents` (M3-3); the agent
//! module builds `argv`, which carries the door's address and the token (spec section 4). The base
//! is asked for a terminal named `w-<task_id>` with the four tags of spec section 6.3, an `env`
//! that carries no key, and the unset list of spec section 6.4. Then `worker_spawned` and stage
//! `launched` are written in one transaction.
//!
//! A launch without a run (Issue 166, `add_launch`) takes the same steps from its row and role:
//! its role's rules and settings, a terminal named `curator` or `secretary` without the
//! `makiba.task_id` tag, and a key of its role with no run.
//!
//! A launch the base refused, once settled, fails by the path of M3-6 (Issue 124), as does one
//! that cannot be prepared (prepare.rs): the run `failed` and the secretary told.
//!
//! A launch whose record could not be written is not launched again by this process: only the
//! record is retried. A launch the base refused is looked for by its `makiba.spawn` tag before it
//! is failed, since an error does not prove that no terminal exists.
//!
//! Before a key is issued the base is asked for a terminal carrying the launch's `makiba.spawn`
//! (Issue M3-7): one that exists was launched by a process that died before its record, and is
//! adopted (recorded, no key, no second launch). Two or more fail the launch and its run as
//! resume.rs does.
//!
//! A process killed while `Base::launch` was in flight (Issue 122) may leave a terminal that
//! appears late. The base refuses a second live terminal of the same name (`name_taken`) before it
//! starts the child, and a worker's terminal is named `w-<task_id>`: of the dead process's request
//! and this one's, exactly one child runs. With none seen, this process launches with a new key and
//! settles the keys by the outcome: a launch that returns revokes the keys the dead process left; a
//! refusal while a terminal carries the `makiba.spawn` tag adopts that terminal: it may carry this
//! attempt's key (only the reply was lost) or a left one. A refusal with none listed fails the
//! launch; the request the dead process left may still be carried out afterwards, so for
//! `SWEEP_FOR` the passes end any terminal that carries a failed launch's tag (Issue 2297).
//!
//! Every terminal carries the hash of its key in the `makiba.key` tag (Issue 131), so an adoption
//! keeps that key and revokes every other key of the launch. A terminal without the tag (started
//! before it existed) revokes none.
//!
//! A worker's launch carries the organization's priority for worker programs (Issue 626,
//! `WorkerPriority`): `nice -n <n>` in front of its argv and `CARGO_BUILD_JOBS` in its `env`, so
//! that parallel builds leave `makibad` its share of the machine. Its `worker_spawned` records the
//! values as `priority`. No other role gets it.
//!
//! Every launch's `worker_spawned` records as `rules` the version of the rules as placed when its
//! terminal was started (Issue 1634, `agents::rules_version`).
//!
//! On macOS every launch first asks whether a sandbox starts (Issue 2616, `agents::SandboxTrial`),
//! and fails with the reason when none does. It also fails when its agent's shell commands could not
//! be started without a connection to `launchd` (Issue 2724, `agents::agent_shell`).
//!
//! A Claude Code worker's launch fails too when its heavy builds and tests could not be made to take
//! turns (Issue 2793, `agents::turn`).

use super::hooks_program::HooksProgram;
use crate::agents::agent_shell::{self, AgentShell};
use crate::agents::turn::{self, Turn};
use crate::agents::{self, Agent, AgentLaunch, DoorAccess, Role};
use crate::base::Terminal;
use crate::base::{Base, LaunchSpec};
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::spec::{self, TAG_KEY, TAG_ORG, TAG_ROLE, TAG_SPAWN, TAG_TASK_ID};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Spec section 6.4: removed for every agent (carried from paddock); `unset` adds the base's own.
const AGENT_UNSET: &[&str] = &[
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_PID",
    "CLAUDE_TMPDIR",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    // Bare mode turns skills off (Issue 182).
    "CLAUDE_CODE_SIMPLE",
];

/// Every variable removed for every agent, then the base's own (`base::TERMINAL_VARS`).
pub fn unset() -> impl Iterator<Item = &'static str> {
    AGENT_UNSET
        .iter()
        .chain(crate::base::TERMINAL_VARS)
        .copied()
}

/// Spec section 6.4: given to the secretary as `makibad` has them, removed when it has none, so
/// the base's configuration folder its terminals inherit does not reach it (Issue 295).
pub const PERSON_CONFIG: &[&str] = &["XDG_CONFIG_HOME", "GH_CONFIG_DIR"];

/// `makibad`'s home folder, absolute, which the secretary is given too (Issue 1085): `HOME`, or
/// the account's own when that is unset or empty.
fn home() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|h| !h.as_os_str().is_empty())?;
    std::path::absolute(home).ok()
}

/// The `CLAUDE_CONFIG_DIR` the secretary is given: `makibad`'s, absolute, when it has one.
fn claude_config() -> Option<PathBuf> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty())?;
    std::path::absolute(dir).ok()
}

/// What a resumed worker is given in place of its brief (Issue 41): the conversation already holds
/// the task, and the brief again reads as a second request.
pub const RESUME_PROMPT: &str = "The organization was restarted. Go on with the task you were working on in this conversation. If it is already done and reported, do nothing and do not report again.";

/// What a worker woken from parking is given in place of its brief (Issue 283): its terminal was
/// let go while it waited for the person, and what woke it is delivered as a message.
pub const UNPARK_PROMPT: &str = "Your terminal was let go while you waited for the person, and you are back in this conversation. Read your messages: what brought you back is there. Then go on with the task.";

/// Issue 626: the organization's priority for worker programs, read once when `makibad` starts.
/// Each value is absent when its variable is unset, empty or not valid.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerPriority {
    /// The nice level (1 to 19) and the absolute path of `nice`.
    pub nice: Option<(u8, PathBuf)>,
    /// `CARGO_BUILD_JOBS` in the launch's environment.
    pub build_jobs: Option<u32>,
}

/// The nice level of worker programs, 1 to 19.
pub const NICE_ENV: &str = "MAKIBA_WORKER_NICE";
/// `CARGO_BUILD_JOBS` for worker programs, 1 or more.
pub const BUILD_JOBS_ENV: &str = "MAKIBA_WORKER_BUILD_JOBS";

impl WorkerPriority {
    /// From this process's environment. A value that is not valid, or a `nice` that `PATH` does
    /// not find, is not applied and is logged.
    pub fn from_env() -> WorkerPriority {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let nice = match parse_nice(&var(NICE_ENV)) {
            Ok(Some(n)) => match agents::on_path("nice") {
                Some(path) => Some((n, path)),
                None => {
                    eprintln!("makibad: {NICE_ENV}={n}, but PATH finds no nice; not applied");
                    None
                }
            },
            Ok(None) => None,
            Err(v) => {
                eprintln!("makibad: {NICE_ENV}={v:?} is not a nice level 1-19; not applied");
                None
            }
        };
        let build_jobs = match parse_jobs(&var(BUILD_JOBS_ENV)) {
            Ok(j) => j,
            Err(v) => {
                eprintln!("makibad: {BUILD_JOBS_ENV}={v:?} is not a number of jobs; not applied");
                None
            }
        };
        WorkerPriority { nice, build_jobs }
    }

    /// What goes in front of a worker's argv.
    fn prefix(&self) -> Vec<String> {
        match &self.nice {
            Some((n, path)) => vec![path.display().to_string(), "-n".into(), n.to_string()],
            None => Vec::new(),
        }
    }

    /// The `priority` of a worker's `worker_spawned`: `None` when nothing is applied.
    fn payload(&self) -> Option<serde_json::Value> {
        (self.nice.is_some() || self.build_jobs.is_some()).then(|| {
            json!({
                "nice": self.nice.as_ref().map(|(n, _)| n),
                "build_jobs": self.build_jobs,
            })
        })
    }
}

/// `Ok(None)` for an empty value, `Err` with the value for one that is not 1 to 19.
fn parse_nice(v: &str) -> std::result::Result<Option<u8>, String> {
    let t = v.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<u8>() {
        Ok(n) if (1..=19).contains(&n) => Ok(Some(n)),
        _ => Err(v.to_string()),
    }
}

/// `Ok(None)` for an empty value, `Err` with the value for one that is not a number above 0.
fn parse_jobs(v: &str) -> std::result::Result<Option<u32>, String> {
    let t = v.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<u32>() {
        Ok(n) if n > 0 => Ok(Some(n)),
        _ => Err(v.to_string()),
    }
}

pub struct Launch {
    org: String,
    settings: PathBuf,
    door: String,
    priority: WorkerPriority,
    /// Asked before each launch (Issue 2616); `None` where the agent program ends an agent whose
    /// sandbox cannot start.
    sandbox: Option<agents::SandboxTrial>,
    /// The program each launch's shell commands start through (Issue 2724); `None` where they start
    /// as they are, and until `makibad` hands it in.
    agent_shell: Option<AgentShell>,
    /// The watch over that program's link: one for the launches and for `makibad`'s own look, since
    /// it keeps what it could not write yet.
    shell_watch: Option<Mutex<HooksProgram>>,
    /// What makes a worker's heavy commands take turns (Issue 2793); `None` until `makibad` hands
    /// it in.
    turn: Option<Turn>,
    /// Launches this process started whose record is not written yet, by spawn id.
    pending: Mutex<BTreeMap<String, Pending>>,
    /// Launches this process failed after the base refused them, by spawn id, with when they
    /// stop being watched (Issue 2297): a request a stopped process left in flight may still be
    /// carried out, and its terminal is ended by the passes of `SWEEP_FOR`.
    failed: Mutex<BTreeMap<String, std::time::Instant>>,
}

/// How long the terminals of a launch this process failed are looked for and ended.
const SWEEP_FOR: std::time::Duration = std::time::Duration::from_secs(120);

/// A launch this process asked the base for and has not recorded.
#[derive(Clone)]
enum Pending {
    /// The terminal exists; only the record is left.
    Up,
    /// The base refused and could not be asked whether the terminal exists after all: the key
    /// (by its hash) is kept until a `list` answers.
    Unsure { hash: String, refused: String },
}

enum Outcome {
    Up,
    Down(String),
    Unsure {
        hash: String,
        refused: String,
    },
    /// The base cannot list yet: nothing was issued or launched; the next pass tries again.
    Later,
    /// More than one terminal carries the launch's spawn id: failed as in resume.rs.
    Several(String),
}

#[derive(Clone)]
struct Row {
    id: i64,
    /// `None` for a launch without a run (Issue 166), and `task` with it.
    run_id: Option<i64>,
    task: Option<String>,
    role: String,
    spawn: String,
    agent: String,
    model: Option<String>,
    brief: String,
    worktree: String,
    /// The run's project, for its artifact language (Issue 48).
    project: Option<String>,
    /// Set on a launch that resumes a conversation (`makiba up`, Issue 41).
    resume: Option<String>,
    /// Whether the run had an earlier launch: a relaunch first ends the run's old terminals.
    relaunch: bool,
    /// Whether the launch wakes a parked run (a `run_unparked` names its spawn id, Issue 283).
    unpark: bool,
}

impl Launch {
    /// `state` is the state folder (the `makiba.org` tag, and `settings/`); `door` the address
    /// agents reach the door at.
    pub fn new(state: &Path, door: String) -> Launch {
        let org = std::fs::canonicalize(state).unwrap_or_else(|_| state.to_path_buf());
        Launch {
            org: org.to_string_lossy().into_owned(),
            settings: state.join("settings"),
            door,
            priority: WorkerPriority::default(),
            sandbox: agents::SandboxTrial::here(),
            agent_shell: None,
            shell_watch: None,
            turn: None,
            pending: Mutex::new(BTreeMap::new()),
            failed: Mutex::new(BTreeMap::new()),
        }
    }

    /// The priority every worker launch of this process carries (Issue 626).
    pub fn with_priority(mut self, priority: WorkerPriority) -> Launch {
        self.priority = priority;
        self
    }

    /// `trial` in place of this system's own, for a test (Issue 2616).
    pub fn with_sandbox(mut self, trial: agents::SandboxTrial) -> Launch {
        self.sandbox = Some(trial);
        self
    }

    /// The program the agents' shell commands start through (Issue 2724).
    pub fn with_agent_shell(mut self, shell: Option<AgentShell>) -> Launch {
        self.shell_watch = shell
            .as_ref()
            .map(|s| Mutex::new(HooksProgram::of_shell(s)));
        self.agent_shell = shell;
        self
    }

    /// What makes a worker's heavy commands take turns (Issue 2793).
    pub fn with_turn(mut self, turn: Option<Turn>) -> Launch {
        self.turn = turn;
        self
    }

    /// The turns of a launch of `agent` as `role`: a Claude Code worker's alone, since the other
    /// agent programs do not read the variable.
    fn turn(&self, agent: &dyn Agent, role: Role) -> Option<&Turn> {
        self.turn
            .as_ref()
            .filter(|_| role == Role::Worker && agent.name() == "claude_code")
    }

    /// Say in the log where a file of the person's own is, which `turn`'s takes the place of, and
    /// which managed settings take the place of `turn`'s: the launch goes on, since what is lost is
    /// load and the person may not be able to change those.
    fn say_env_files(row: &Row, turn: &Turn) {
        let project = Path::new(&row.worktree).join(".claude");
        let files = [
            project.join("settings.local.json"),
            project.join("settings.json"),
        ];
        let env = std::env::var_os(turn::ENV_FILE);
        for place in agent_shell::set_at(turn::ENV_FILE, env.as_deref(), &files) {
            eprintln!(
                "makibad: {}: {} in {place} is passed over: a worker's commands read {}",
                row.name(),
                turn::ENV_FILE,
                turn.env_file().display()
            );
        }
        for place in turn.managed() {
            eprintln!(
                "makibad: {}: the managed settings may set {} ({place}), which outranks makiba's: \
                 this worker's heavy builds and tests may start without waiting for a turn",
                row.name(),
                turn::ENV_FILE,
            );
        }
    }

    /// `f` of the watch over the agents' shell; nothing where agents have none.
    fn shell_watch(&self, f: impl FnOnce(&mut HooksProgram) -> Result<()>) -> Result<()> {
        match &self.shell_watch {
            Some(watch) => f(&mut watch.lock().unwrap_or_else(|e| e.into_inner())),
            None => Ok(()),
        }
    }

    /// `HooksProgram::at_start` for the agents' shell, once, at `makibad`'s start.
    pub fn agent_shell_at_start(&self, w: &StateWriter) {
        let _ = self.shell_watch(|watch| {
            watch.at_start(w);
            Ok(())
        });
    }

    /// `makibad`'s regular look at the agents' shell.
    pub fn watch_agent_shell(&self, w: &StateWriter) -> Result<()> {
        self.shell_watch(|watch| watch.pass(w))
    }

    /// The agents' shell of a launch of `agent`. The test agent runs no command through its
    /// settings, and its tests leave the share folder at its default.
    fn agent_shell(&self, agent: &dyn Agent) -> Option<&AgentShell> {
        self.agent_shell.as_ref().filter(|_| agent.name() != "fake")
    }

    /// Say in the log where a prefix of the person's own is, which `shell` takes the place of.
    fn say_passed_over(row: &Row, role: Role, shell: &AgentShell) {
        let project = Path::new(&row.worktree).join(".claude");
        let mut files = vec![
            project.join("settings.local.json"),
            project.join("settings.json"),
        ];
        if role == Role::Secretary {
            let config = claude_config().or_else(|| Some(home()?.join(".claude")));
            files.extend(config.map(|c| c.join("settings.json")));
        }
        let env = std::env::var_os(agent_shell::PREFIX);
        for place in agent_shell::passed_over(env.as_deref(), &files) {
            eprintln!(
                "makibad: {}: {} in {place} is passed over: on macOS its commands start through {}",
                row.name(),
                agent_shell::PREFIX,
                shell.link().display()
            );
        }
    }

    /// The launches at `settings_ready`.
    fn prepared(w: &StateWriter) -> Result<Vec<Row>> {
        let mut st = w.conn().prepare(
            "SELECT l.id, r.id, r.task_id, l.role, l.spawn_id, l.agent, l.model, l.brief,
                    l.worktree, l.conversation_id,
                    EXISTS (SELECT 1 FROM run_launch e WHERE e.run_id = l.run_id AND e.id < l.id),
                    p.slug,
                    EXISTS (SELECT 1 FROM events u WHERE u.kind = 'run_unparked'
                            AND u.run_id = l.run_id
                            AND json_valid(u.payload_json)
                            AND json_extract(u.payload_json, '$.spawn_id') = +l.spawn_id)
             FROM run_launch l LEFT JOIN runs r ON r.id = l.run_id
             LEFT JOIN projects p ON p.id = r.project_id
             WHERE l.stage = 'settings_ready' ORDER BY l.id",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(Row {
                    id: r.get(0)?,
                    run_id: r.get(1)?,
                    task: r.get(2)?,
                    role: r.get(3)?,
                    spawn: r.get(4)?,
                    agent: r.get(5)?,
                    model: r.get(6)?,
                    brief: r.get(7)?,
                    worktree: r.get(8)?,
                    resume: r.get(9)?,
                    relaunch: r.get(10)?,
                    project: r.get(11)?,
                    unpark: r.get(12)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// One pass: launches every launch at `settings_ready`. Returns the task ids launched.
    pub fn pass(&self, w: &StateWriter, base: &dyn Base) -> Result<Vec<String>> {
        // Kept until the ledger changes (Issue 2562).
        let rows = w.kept("launch: launches", || Self::prepared(w))?;
        // A launch this process started and has not recorded, failed meanwhile by somebody else
        // (Issue 163): its terminal is ended once the base can list.
        let gone: Vec<String> = self
            .lock()
            .keys()
            .filter(|s| !rows.iter().any(|r| &r.spawn == *s))
            .cloned()
            .collect();
        for spawn in gone {
            if super::resume::end_terminals(base, &spawn) {
                self.lock().remove(&spawn);
            }
        }
        // A terminal that appears for a launch this process failed (Issue 2297): ended, for a
        // while after the failure.
        let watched: Vec<String> = {
            let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            failed.retain(|_, until| *until > now);
            failed.keys().cloned().collect()
        };
        for spawn in watched {
            super::resume::end_terminals(base, &spawn);
        }
        let mut launched = Vec::new();
        for mut row in rows {
            // The language sentences are read at each first launch, so a change reaches the next
            // conversation; a resume keeps the one it had (Issue 48).
            if row.resume.is_none() {
                row.brief = super::language::task_text(
                    w.conn(),
                    &row.role,
                    row.project.as_deref(),
                    &row.brief,
                )?;
            }
            let pending = self.lock().get(&row.spawn).cloned();
            let outcome = match pending {
                Some(Pending::Up) => Outcome::Up,
                Some(Pending::Unsure { hash, refused }) => settle(w, base, &row, hash, refused),
                None if !agents::launchable(&row.agent) => continue,
                None => self.start(w, base, &row),
            };
            match outcome {
                Outcome::Up => {
                    self.lock().insert(row.spawn.clone(), Pending::Up);
                    let mut more = serde_json::Map::new();
                    if row.role == "worker"
                        && let Some(p) = self.priority.payload()
                    {
                        more.insert("priority".into(), p);
                    }
                    if let Some(v) = self.started_rules(w, &row)? {
                        more.insert("rules".into(), v.into());
                    }
                    if record_with(w, &row, Some(more.into()))? {
                        super::crash::point("launched");
                        self.lock().remove(&row.spawn);
                        launched.push(row.name());
                    } else {
                        // Failed meanwhile by somebody else (Issue 163): nothing runs for it,
                        // and the key this pass issued for it is revoked.
                        super::resume::revoke_keys(w, &row.spawn)?;
                        if super::resume::end_terminals(base, &row.spawn) {
                            self.lock().remove(&row.spawn);
                        }
                    }
                }
                Outcome::Down(why) => {
                    self.lock().remove(&row.spawn);
                    self.failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(row.spawn.clone(), std::time::Instant::now() + SWEEP_FOR);
                    let task = row.task.as_deref();
                    super::resume::fail(w, base, row.id, task, &row.spawn, "settings_ready", &why)?;
                }
                Outcome::Unsure { hash, refused } => {
                    self.lock()
                        .insert(row.spawn.clone(), Pending::Unsure { hash, refused });
                }
                Outcome::Later => {}
                Outcome::Several(why) => {
                    let task = row.task.as_deref();
                    super::resume::fail(w, base, row.id, task, &row.spawn, "settings_ready", &why)?;
                }
            }
        }
        Ok(launched)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Pending>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Add the version of the rules as placed, for the attempt about to start `row` with the key
    /// hashed `key`, to the file beside its settings, outside every agent's write surface (Issue
    /// 1634). One line per attempt, so none replaces another's. A failure records no version and
    /// holds no launch.
    fn keep_rules(&self, row: &Row, prepared: std::io::Result<()>, key: &str) {
        let settings = settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn);
        let kept = prepared
            .and_then(|()| agents::rules_version())
            .and_then(|v| {
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(settings.with_extension("rules"))?
                    // The newline first: a line cut short before does not take this one with it.
                    .write_all(format!("\n{key} {v}").as_bytes())
            });
        if let Err(e) = kept {
            let name = row.name();
            eprintln!("makibad: the version of the rules of {name} is not recorded: {e}");
        }
    }

    /// The version kept by the attempt that started the terminal of `row`, found by its key, the
    /// one of the launch not revoked: also when a process that died made it. `None` when that
    /// attempt kept none, or the key is not one.
    fn started_rules(&self, w: &StateWriter, row: &Row) -> Result<Option<String>> {
        let keys: Vec<String> = w
            .conn()
            .prepare("SELECT key_sha256 FROM agents WHERE spawn_id = ?1 AND revoked_at IS NULL")?
            .query_map([&row.spawn], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let [key] = &keys[..] else { return Ok(None) };
        let path = settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn)
            .with_extension("rules");
        let kept = std::fs::read_to_string(path).unwrap_or_default();
        Ok(kept
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(k, v)| k == key && v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|(_, v)| v.to_string()))
    }

    /// Write the MCP configuration of `row`'s launch, with `token`, to its door file, readable by
    /// its owner alone, and deny every agent the doors folder in the launch's settings (Issue
    /// 2509): the agent program is given the file's path, so no token is ever an argument.
    fn write_door(
        &self,
        row: &Row,
        role: Role,
        agent: &dyn Agent,
        token: &str,
    ) -> std::result::Result<(), String> {
        let settings = settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn);
        let rules = agents::rules_path(role);
        let door = DoorAccess {
            address: self.door.clone(),
            token: token.to_string(),
        };
        let text = agent.mcp_config(&AgentLaunch {
            role,
            brief: None,
            rules_file: &rules,
            settings_file: &settings,
            model: row.model.as_deref(),
            resume: row.resume.as_deref(),
            door: &door,
        });
        let path = agents::door_config_path(&settings);
        agents::write_door_config(&path, &text)
            .map_err(|e| format!("the door file {}: {e}", path.display()))?;
        agents::deny_door_files(&settings, &agents::doors_dir(&settings))
            .map_err(|e| format!("the settings' door folder: {e}"))
    }

    /// The launch spec of `row` with `token` in its argv (spec sections 4, 6.3, 6.4).
    fn spec(&self, row: &Row, role: Role, agent: &dyn Agent, token: String) -> LaunchSpec {
        let key_hash = super::door::sha256_hex(&token);
        let door = DoorAccess {
            address: self.door.clone(),
            token,
        };
        let settings = settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn);
        let rules = agents::rules_path(role);
        // A first launch names its conversation (Issue 41); a resume names the stored one.
        let session = row.resume.is_none().then(|| agents::session_id(&row.spawn));
        let mut argv = agent.argv_with_session(
            &AgentLaunch {
                role,
                brief: Some(match prompt_of(row) {
                    "unpark" => UNPARK_PROMPT,
                    "resume" => RESUME_PROMPT,
                    _ => &row.brief,
                }),
                rules_file: &rules,
                settings_file: &settings,
                model: row.model.as_deref(),
                resume: row.resume.as_deref(),
                door: &door,
            },
            session.as_deref(),
        );
        let mut tags = BTreeMap::from([
            (TAG_ROLE.to_string(), row.role.clone()),
            (TAG_SPAWN.to_string(), row.spawn.clone()),
            (TAG_ORG.to_string(), self.org.clone()),
            (TAG_KEY.to_string(), key_hash),
        ]);
        if let Some(task) = &row.task {
            tags.insert(TAG_TASK_ID.to_string(), task.clone());
        }
        // Where the person's app shows the terminal (Issue 196).
        tags.extend(crate::base::app_labels(&self.org, &row.name()));
        // No key goes into the environment. The role hooks find the entry point by
        // MAKIBA_SHARE_DIR, as this process resolved it.
        let mut env = BTreeMap::from([(
            "MAKIBA_SHARE_DIR".to_string(),
            crate::cli::share_dir().display().to_string(),
        )]);
        let mut unset: Vec<String> = unset().map(str::to_string).collect();
        // Only the settings name the agents' shell (Issue 2724), not what the terminal inherits.
        if self.agent_shell(agent).is_some() {
            unset.push(agent_shell::PREFIX.to_string());
        }
        // Nor is what the base was started with a worker's: a build it was started by holds no
        // place for the worker's (Issue 2793).
        if self.turn(agent, role).is_some() {
            unset.extend(
                [
                    turn::ENV_FILE,
                    turn::HELD_ENV,
                    turn::DIR_ENV,
                    turn::SECONDS_ENV,
                ]
                .map(str::to_string),
            );
        }
        // The secretary's conversation-language hook (Issue 1018) reads the setting from this
        // organization's state.db: the folder this process uses, absolute, since the terminal
        // inherits the base's environment and its own working folder.
        // Its fallback is makibad's environment language, as `status` gives it, not the
        // terminal's locale.
        if role == Role::Secretary {
            env.insert("MAKIBA_STATE_DIR".to_string(), self.org.clone());
            match super::language::environment_language() {
                Some(code) => {
                    env.insert(super::language::FALLBACK_ENV.to_string(), code);
                }
                None => unset.push(super::language::FALLBACK_ENV.to_string()),
            }
        }
        // Workers and the curator (spec section 6.4, Issue 297): a GitHub CLI folder of the
        // launch, never empty (the CLI reads an empty value as unset); and the person's
        // XDG_CONFIG_HOME, as makibad has it, only when the settings prepared for the launch deny
        // every credential file under it; otherwise the base's, as inherited.
        if role != Role::Secretary {
            let gh = super::prepare::launch_tmp(&self.settings, row.id).join("gh");
            env.insert("GH_CONFIG_DIR".to_string(), gh.display().to_string());
            if denies_credentials(&settings) {
                match person_xdg() {
                    Some(v) => {
                        env.insert("XDG_CONFIG_HOME".to_string(), v);
                    }
                    None => unset.push("XDG_CONFIG_HOME".to_string()),
                }
            }
        }
        // The secretary finds the door where this process put it (spec section 3). The merge gate
        // hook's key is retired (Issue 433): no path to it is given.
        if role == Role::Secretary {
            // The person's own configuration folders, as makibad has them, over the base's that
            // its terminals inherit (Issue 295): set when makibad has one, removed when not.
            for var in PERSON_CONFIG {
                match std::env::var(var).ok().filter(|v| !v.is_empty()) {
                    Some(v) => {
                        env.insert(var.to_string(), v);
                    }
                    None => unset.push(var.to_string()),
                }
            }
            let abs = |p: PathBuf| std::path::absolute(&p).unwrap_or(p).display().to_string();
            // The configuration folder whose write grants were denied to it (Issue 1085). The
            // default is never named: Claude Code keeps its login elsewhere when the variable is
            // set.
            match claude_config() {
                Some(v) => {
                    env.insert("CLAUDE_CONFIG_DIR".to_string(), v.display().to_string());
                }
                None => unset.push("CLAUDE_CONFIG_DIR".to_string()),
            }
            if let Some(h) = home() {
                env.insert("HOME".to_string(), h.display().to_string());
            }
            if let Some(door) = crate::cli::door_path().filter(|_| !crate::cli::door_off()) {
                env.insert("MAKIBA_DOOR".to_string(), abs(door));
            }
        }
        // A worker's program runs below makibad's priority (Issue 626): `nice` in front of the
        // argv (the base puts its own `env -u` in front of both), and a bound on cargo's jobs.
        if role == Role::Worker {
            argv.splice(0..0, self.priority.prefix());
            if let Some(j) = self.priority.build_jobs {
                env.insert("CARGO_BUILD_JOBS".to_string(), j.to_string());
            }
        }
        // The launch's own temporary folder (Issue 243), when its preparation made one: a launch
        // prepared before it keeps the shared one its settings name. A short one (Issue 2663) is
        // named also when the system cleaned it away since: never the shared one instead.
        let own = super::prepare::tmp_dir(&self.settings, row.id);
        if own.is_dir() || own.is_symlink() {
            let tmp = super::prepare::launch_tmp(&self.settings, row.id);
            for var in agents::TMP_VARS {
                env.insert(var.to_string(), tmp.display().to_string());
            }
        }
        LaunchSpec {
            argv,
            cwd: PathBuf::from(&row.worktree),
            name: row.name(),
            tags,
            env,
            unset,
        }
    }

    /// Adopt the launch's terminal if it exists; otherwise issue the key and ask the base. A
    /// refusal is settled by looking for the terminal.
    fn start(&self, w: &StateWriter, base: &dyn Base, row: &Row) -> Outcome {
        let Some(agent) = agents::by_name(&row.agent) else {
            return Outcome::Down(format!("no agent module named {:?}", row.agent));
        };
        let Some((role, agent_role)) = roles(&row.role) else {
            return Outcome::Down(format!("no launch role named {:?}", row.role));
        };
        // Issue 2824: read before the list, so that the terminal of each is in it, or gone. A
        // terminal a dead process asked for may start after the list, and its calls go on.
        let hooks = self.settings.with_file_name("git-hooks");
        let open = match &row.task {
            Some(task) if row.relaunch => super::tracked_files::open_calls(&hooks, task),
            _ => Default::default(),
        };
        let Ok(terminals) = base.list() else {
            return Outcome::Later;
        };
        let ours: Vec<&Terminal> = terminals
            .iter()
            .filter(|t| t.tags.get(TAG_SPAWN) == Some(&row.spawn))
            .collect();
        match ours.len() {
            0 => {}
            1 => return adopt(w, row, ours[0]),
            n => return Outcome::Several(format!("{n} terminals carry {TAG_SPAWN}={}", row.spawn)),
        }
        // Issue 2616: before anything is changed for this launch.
        if let Some(why) = self.sandbox.as_ref().and_then(|s| s.refused()) {
            return Outcome::Down(why);
        }
        // A relaunch ends the run's earlier terminals of this organization first: the shell a core
        // stop left in place of a kept one, or a failed resume's (both hold the name).
        if row.relaunch
            && let Some(task) = &row.task
        {
            for t in terminals.iter().filter(|t| {
                t.tags.get(TAG_ORG) == Some(&self.org)
                    && t.tags.get(TAG_TASK_ID) == Some(task)
                    && t.tags.get(TAG_SPAWN) != Some(&row.spawn)
            }) {
                // Two workers in one workplace would be worse than a wait: the launch is tried
                // again on the next pass (Issue 283).
                if let Err(e) = base.end(&t.id) {
                    eprintln!(
                        "makibad: cannot end the earlier terminal {} of {task}, the launch waits: {e}",
                        t.id.0
                    );
                    return Outcome::Later;
                }
            }
            // Issue 2824: with them the calls they had in flight. Records left by a failure here
            // only keep later calls careful, so the launch goes on.
            if let Err(e) = super::tracked_files::calls_ended(&hooks, task, &open) {
                eprintln!("makibad: the calls the earlier terminal of {task} left open: {e}");
            }
        }
        // The secretary's skills, on every launch of it, before its terminal exists (Issue 182).
        // The test agent's tests leave the share folder at its default.
        if agent_role == Role::Secretary
            && agent.name() != "fake"
            && let Err(e) = agents::place_skills()
        {
            return Outcome::Down(format!("the secretary's skills: {e}"));
        }
        // Asked before the settings gain the denies below (Issue 1634).
        let prepared = agents::prepared_here(
            &settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn),
            agent_role,
        );
        // Every agent is denied the private places (Issue 1999): here, so that a launch prepared
        // before they were added, by an older `makibad`, is denied them too.
        if let Err(e) = agents::deny_private_places(&settings_file(
            &self.settings,
            row.task.as_deref(),
            &row.role,
            &row.spawn,
        )) {
            return Outcome::Down(format!("the settings' private places: {e}"));
        }
        // What the person's own settings open for writing is denied to the secretary (Issue 1085):
        // here, not when the launch is prepared, so that the configuration folder read is the one
        // `spec` gives it, also by a `makibad` started in between.
        if agent_role == Role::Secretary {
            let denied = match home() {
                Some(home) => agents::person_grants::deny(
                    &settings_file(&self.settings, None, &row.role, &row.spawn),
                    &claude_config().unwrap_or_else(|| home.join(".claude")),
                    &home,
                    Path::new(&row.worktree),
                ),
                None => Err(std::io::Error::other("no home folder is known")),
            };
            if let Err(e) = denied {
                return Outcome::Down(format!("the secretary's settings: {e}"));
            }
        }
        // Issue 2724: here, so that a launch prepared by an older `makibad` is held too.
        if let Some(shell) = self.agent_shell(&*agent) {
            let settings =
                settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn);
            // A wrong link that agents alive now may have used is put right by the watch, which
            // writes it down; `ready` alone would leave no trace of it.
            if let Err(e) = self.shell_watch(|watch| watch.look(w, std::time::Instant::now())) {
                eprintln!("makibad: {}: the agents' shell: {e}", row.name());
                return Outcome::Later;
            }
            if let Err(why) = shell.ready(&settings) {
                return Outcome::Down(format!(
                    "the agent's commands cannot be started without a connection to launchd: {why}"
                ));
            }
            Self::say_passed_over(row, agent_role, shell);
            // Issue 2775: on macOS, no local port for the commands of a worker and the curator; the
            // secretary keeps the person's own settings. The worker's rules say so, and are written
            // again for the same reason as above.
            if agent_role != Role::Secretary
                && let Err(e) = agents::close_local_ports(&settings)
            {
                return Outcome::Down(format!("the settings' local ports: {e}"));
            }
            if agent_role == Role::Worker
                && let Err(e) = agents::write_rules_for(agent_role, true)
            {
                return Outcome::Down(format!("the rules file: {e}"));
            }
        }
        // Issue 2793: here for the same reason, a launch prepared by an older `makibad`.
        if let Some(turn) = self.turn(&*agent, agent_role) {
            let settings =
                settings_file(&self.settings, row.task.as_deref(), &row.role, &row.spawn);
            if let Err(why) = turn.ready(&settings) {
                return Outcome::Down(format!(
                    "the worker's heavy builds and tests cannot be made to take turns: {why}"
                ));
            }
            Self::say_env_files(row, turn);
        }
        let token = match super::door::issue_key(w, role, &row.name(), row.run_id, Some(&row.spawn))
        {
            Ok(t) => t,
            Err(why) => return Outcome::Down(why),
        };
        let hash = super::door::sha256_hex(&token);
        // No launch starts without its door file; the key issued for it dies with it.
        if let Err(why) = self.write_door(row, agent_role, &*agent, &token) {
            let _ = super::resume::revoke_keys(w, &row.spawn);
            return Outcome::Down(why);
        }
        // After the skills are placed and before the terminal exists.
        self.keep_rules(row, prepared, &hash);
        match base.launch(&self.spec(row, agent_role, &*agent, token)) {
            Ok(_) => {
                // The child carries this key: the ones a dead process left are dead keys.
                let _ = w.write(|| {
                    w.conn().execute(
                        "UPDATE agents SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                         WHERE spawn_id = ?1 AND key_sha256 != ?2 AND revoked_at IS NULL",
                        [&row.spawn, &hash],
                    )
                });
                super::crash::point("launch_returned");
                Outcome::Up
            }
            Err(e) => settle(w, base, row, hash, e.to_string()),
        }
    }
}

/// A refused launch: up, adopting the terminal, when one carries the launch's `makiba.spawn`; down,
/// with every key of the launch revoked, when the base lists none; unsure while the base cannot
/// list.
fn settle(w: &StateWriter, base: &dyn Base, row: &Row, hash: String, refused: String) -> Outcome {
    match base.list() {
        Ok(ts) => match ts
            .iter()
            .find(|t| t.tags.get(TAG_SPAWN) == Some(&row.spawn))
        {
            Some(t) => adopt(w, row, t),
            None => {
                let _ = super::resume::revoke_keys(w, &row.spawn);
                Outcome::Down(refused)
            }
        },
        Err(_) => Outcome::Unsure { hash, refused },
    }
}

/// The launch's terminal exists: keep the key it was started with (its `makiba.key` tag) and revoke
/// every other key of the launch. No tag, no key is revoked.
fn adopt(w: &StateWriter, row: &Row, t: &Terminal) -> Outcome {
    if let Some(carried) = t.tags.get(TAG_KEY) {
        let _ = w.write(|| {
            w.conn().execute(
                "UPDATE agents SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE spawn_id = ?1 AND key_sha256 != ?2 AND revoked_at IS NULL",
                [&row.spawn, carried],
            )
        });
    }
    Outcome::Up
}

/// A new launch of the run of launch `from`, by `makiba up` or after a resume that was not
/// verified (Issue 41): the same kind, agent, model, brief and workplace, a new spawn id, at
/// `worktree_ready` (the workplace is used as it is), resuming `conversation` when given, and taken
/// (`run_taken`, written with `actor`: `person` for `makiba up`, which runs before `makibad` starts,
/// Issue 385; `makibad` for its own passes). Returns its spawn id.
pub fn add_relaunch(
    w: &StateWriter,
    from: i64,
    conversation: Option<&str>,
    actor: &str,
) -> Result<String> {
    w.conn().execute(
        "INSERT INTO run_launch (run_id, spawn_id, kind, agent, model, brief, worktree,
                                 conversation_id, stage)
         SELECT run_id, lower(hex(randomblob(16))), kind, agent, model, brief, worktree, ?2,
                'worktree_ready'
         FROM run_launch WHERE id = ?1",
        rusqlite::params![from, conversation],
    )?;
    let (spawn, task): (String, String) = w.conn().query_row(
        "SELECT l.spawn_id, r.task_id FROM run_launch l JOIN runs r ON r.id = l.run_id
         WHERE l.id = last_insert_rowid()",
        [],
        |r| r.try_into(),
    )?;
    write_event(
        w,
        "run_taken",
        actor,
        Some(&task),
        &json!({"task_id": task, "spawn_id": spawn}),
    )?;
    Ok(spawn)
}

/// `record_with` and no priority.
#[cfg(test)]
fn record(w: &StateWriter, row: &Row) -> Result<bool> {
    record_with(w, row, None)
}

/// `worker_spawned` and stage `launched`, together, only over `settings_ready` (Issue 163):
/// `false`, and nothing written, when the launch was moved meanwhile. The fields of `more`, when
/// given, are the payload's too: `priority` (Issue 626) and `rules` (Issue 1634).
fn record_with(w: &StateWriter, row: &Row, more: Option<serde_json::Value>) -> Result<bool> {
    super::crash::hold("launched");
    w.transaction(|w| {
        let n = w.conn().execute(
            "UPDATE run_launch SET stage = 'launched' WHERE id = ?1 AND stage = 'settings_ready'",
            [row.id],
        )?;
        if n == 0 {
            return Ok(false);
        }
        let mut payload = json!({
            "task_id": row.task,
            "spawn_id": row.spawn,
            "prompt": prompt_of(row),
        });
        for (k, v) in more
            .iter()
            .filter_map(serde_json::Value::as_object)
            .flatten()
        {
            payload[k] = v.clone();
        }
        write_event(
            w,
            "worker_spawned",
            "makibad",
            row.task.as_deref(),
            &payload,
        )?;
        Ok(true)
    })
}

/// Which line the launch of `row` gives the agent: `unpark` (`UNPARK_PROMPT`) for a resume that
/// wakes a parked run, `resume` (`RESUME_PROMPT`) for any other resume, `brief` for a fresh launch.
/// The argv and the `prompt` of `worker_spawned` both come from here (Issue 426).
fn prompt_of(row: &Row) -> &'static str {
    match row.resume {
        Some(_) if row.unpark => "unpark",
        Some(_) => "resume",
        None => "brief",
    }
}

impl Row {
    /// The terminal's name and the agent id (spec section 4): `w-<task_id>`, `curator`, `secretary`.
    fn name(&self) -> String {
        match &self.task {
            Some(task) => spec::worker_agent_id(task),
            None => self.role.clone(),
        }
    }
}

/// A launch's role as stored, as the door knows it and as the agent module does. `None` for a
/// value the table does not allow.
pub(super) fn roles(role: &str) -> Option<(spec::Role, Role)> {
    match role {
        "worker" => Some((spec::Role::Worker, Role::Worker)),
        "curator" => Some((spec::Role::Curator, Role::Curator)),
        "secretary" => Some((spec::Role::Secretary, Role::Secretary)),
        _ => None,
    }
}

/// `XDG_CONFIG_HOME` as this process has it, when set and not empty.
fn person_xdg() -> Option<String> {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|v| !v.is_empty())
}

/// Whether the settings file `path` denies reading every credential file `prepare::credentials`
/// names now (its sandbox's `denyRead`). An unreadable file denies none.
fn denies_credentials(path: &Path) -> bool {
    let Some(v) = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return false;
    };
    let named: Vec<&str> = v
        .pointer("/sandbox/filesystem/denyRead")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    // The folders (`~/.ssh`) do not follow XDG_CONFIG_HOME; the files do.
    let (_, files) = super::prepare::credentials();
    files
        .iter()
        .all(|p| named.contains(&p.display().to_string().as_str()))
}

/// The settings file of a launch (spec section 9): `<task_id>.json` for a run's, one per launch
/// (`<role>-<spawn_id>.json`) for a launch without a run, so two of one role never share it.
pub(super) fn settings_file(dir: &Path, task: Option<&str>, role: &str, spawn: &str) -> PathBuf {
    match task {
        Some(task) => dir.join(format!("{task}.json")),
        None => dir.join(format!("{role}-{spawn}.json")),
    }
}

/// A launch that belongs to no run (Issue 166), for `makibad`'s own code: the curator or the
/// secretary, started in `folder` with `brief`, by the agent module `agent`. The row is `planned`;
/// the passes take it on without a `run_taken` and outside `max_concurrent_workers`. Returns its
/// spawn id.
pub fn add_launch(
    w: &StateWriter,
    role: spec::Role,
    folder: &Path,
    brief: &str,
    model: Option<&str>,
    agent: &str,
) -> std::result::Result<String, String> {
    if !matches!(role, spec::Role::Curator | spec::Role::Secretary) {
        return Err(format!("a {} launch belongs to a run", role.as_str()));
    }
    // The terminal starts there, whatever this process's own folder is.
    let folder = std::path::absolute(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let spawn = super::door::random_key().map_err(|e| e.to_string())?[..32].to_string();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, role, spawn_id, agent, model, brief, worktree)
             VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                role.as_str(),
                spawn,
                agent,
                model,
                brief,
                folder.display().to_string()
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(spawn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::TerminalRef;
    use crate::base::stub::Stub;
    use crate::db::writer::RunUpsert;

    fn org() -> (tempfile::TempDir, StateWriter, Row) {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 's1', 'fake', 'b', '/w',
                         'settings_ready')",
                [],
            )
            .unwrap();
        let row = Row {
            id: 1,
            run_id: Some(1),
            task: Some("t1".into()),
            role: "worker".into(),
            spawn: "s1".into(),
            agent: "fake".into(),
            model: None,
            brief: "b".into(),
            worktree: "/w".into(),
            project: None,
            resume: None,
            relaunch: false,
            unpark: false,
        };
        (dir, w, row)
    }

    fn revoked(w: &StateWriter) -> Vec<bool> {
        let mut q = w
            .conn()
            .prepare("SELECT revoked_at IS NOT NULL FROM agents ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    /// One `worker_spawned`, linked to the run, with the launch's spawn id; stage `launched`.
    #[test]
    fn a_started_launch_is_recorded_once_with_its_spawn_id() {
        let (dir, w, row) = org();
        let stub = Stub::new();
        let l = Launch::new(dir.path(), "127.0.0.1:1".into());
        assert!(matches!(l.start(&w, &stub, &row), Outcome::Up));
        record(&w, &row).unwrap();
        let got = stub.get(&TerminalRef("w-t1".into())).unwrap();
        assert_eq!(got.tags["makiba.spawn"], "s1");
        let (n, payload, run): (i64, String, i64) = w
            .conn()
            .query_row(
                "SELECT count(*), payload_json, run_id FROM events WHERE kind = 'worker_spawned'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            json!({"task_id": "t1", "spawn_id": "s1", "prompt": "brief"})
        );
        assert_eq!(run, 1);
        let stage: String = w
            .conn()
            .query_row("SELECT stage FROM run_launch", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stage, "launched");
        assert_eq!(revoked(&w), [false]);
    }

    /// A refusal fails the launch and revokes its key; a refusal while a terminal with the
    /// launch's spawn id exists does neither.
    #[test]
    fn a_refused_launch_revokes_its_key_unless_its_terminal_exists() {
        let (dir, w, row) = org();
        let l = Launch::new(dir.path(), "127.0.0.1:1".into());
        let taken = |spawn: &str| {
            let stub = Stub::new();
            stub.launch(&LaunchSpec {
                argv: vec![],
                cwd: "/".into(),
                name: "w-t1".into(),
                tags: BTreeMap::from([(TAG_SPAWN.to_string(), spawn.to_string())]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
            stub
        };
        // The name is taken by another launch's terminal: refused.
        assert!(matches!(
            l.start(&w, &taken("other"), &row),
            Outcome::Down(_)
        ));
        assert_eq!(revoked(&w), [true]);
        // The name is taken by this launch's own terminal: it exists, and is adopted without a
        // key (Issue M3-7).
        assert!(matches!(l.start(&w, &taken("s1"), &row), Outcome::Up));
        assert_eq!(revoked(&w), [true]);
    }

    /// A terminal of the launch left by a process that died before its record is adopted: no key,
    /// no second launch. Keys left by a process that died before its terminal existed are revoked
    /// before a new one is issued. Two terminals of the launch fail it.
    #[test]
    fn a_launch_looks_for_its_terminal_before_it_issues_a_key() {
        let (dir, w, row) = org();
        let l = Launch::new(dir.path(), "127.0.0.1:1".into());
        let stub = Stub::new();
        let left =
            super::super::door::issue_key(&w, spec::Role::Worker, "w-t1", Some(1), Some("s1"))
                .unwrap();
        assert!(!left.is_empty());
        assert!(matches!(l.start(&w, &stub, &row), Outcome::Up));
        assert_eq!(revoked(&w), [true, false], "the left key is revoked first");
        assert!(matches!(l.start(&w, &stub, &row), Outcome::Up));
        assert_eq!(revoked(&w), [true, false], "adopted: no key");
        stub.launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: "w-t1-again".into(),
            tags: BTreeMap::from([(TAG_SPAWN.to_string(), "s1".to_string())]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
        assert!(matches!(l.start(&w, &stub, &row), Outcome::Several(_)));
        // `pass` fails it by resume::fail (tested in resume.rs), with the run.
        assert_eq!(stub.list().unwrap().len(), 2, "no terminal is ended");
    }

    /// A refusal from a base that cannot list either keeps the launch and its key: the next pass
    /// asks again, and fails the launch only once the base lists no terminal for it.
    #[test]
    fn a_refusal_the_base_cannot_settle_waits_for_a_list() {
        let (dir, w, row) = org();
        let l = Launch::new(dir.path(), "127.0.0.1:1".into());
        let gone = crate::base::connect_as(
            &dir.path().join("none.sock"),
            std::time::Duration::from_secs(1),
            "org",
        );
        // A base that cannot list is not asked to launch: no key is issued.
        assert!(matches!(l.start(&w, &*gone, &row), Outcome::Later));
        assert!(revoked(&w).is_empty());
        // A launch refused and then not settled (the list after the refusal failed).
        let token =
            super::super::door::issue_key(&w, spec::Role::Worker, "w-t1", Some(1), Some("s1"))
                .unwrap();
        let hash = super::super::door::sha256_hex(&token);
        let Outcome::Unsure { hash, refused } = settle(&w, &*gone, &row, hash, "refused".into())
        else {
            panic!("a base that cannot list settles nothing");
        };
        assert_eq!(revoked(&w), [false]);
        l.lock()
            .insert("s1".into(), Pending::Unsure { hash, refused });
        assert!(l.pass(&w, &*gone).unwrap().is_empty());
        assert_eq!(revoked(&w), [false], "still unsure: the key stays");
        assert!(l.pass(&w, &Stub::new()).unwrap().is_empty());
        assert_eq!(revoked(&w), [true]);
        let stage: String = w
            .conn()
            .query_row("SELECT stage FROM run_launch", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stage, "failed");
    }

    /// An unknown agent module fails the launch with a reason and issues no key.
    #[test]
    fn an_unknown_agent_fails_the_launch_without_a_key() {
        let (dir, w, _) = org();
        w.conn()
            .execute("UPDATE run_launch SET agent = 'nope'", [])
            .unwrap();
        let l = Launch::new(dir.path(), "127.0.0.1:1".into());
        assert!(l.pass(&w, &Stub::new()).unwrap().is_empty());
        let (stage, why): (String, String) = w
            .conn()
            .query_row("SELECT stage, failed_reason FROM run_launch", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(stage, "failed");
        assert!(why.contains("nope"), "{why}");
        assert!(revoked(&w).is_empty());
    }

    /// Issue 626: the setting's values, and what is not one.
    #[test]
    fn the_worker_priority_reads_its_values_and_refuses_the_rest() {
        assert_eq!(parse_nice(""), Ok(None));
        assert_eq!(parse_nice(" 10 "), Ok(Some(10)));
        assert_eq!(parse_nice("19"), Ok(Some(19)));
        for bad in ["0", "20", "-5", "ten", "300"] {
            assert_eq!(parse_nice(bad), Err(bad.to_string()), "{bad}");
        }
        assert_eq!(parse_jobs(""), Ok(None));
        assert_eq!(parse_jobs("2"), Ok(Some(2)));
        for bad in ["0", "-1", "two"] {
            assert_eq!(parse_jobs(bad), Err(bad.to_string()), "{bad}");
        }
        assert_eq!(WorkerPriority::default().payload(), None);
    }

    /// Issue 2975: a `spawn_id` of the other JSON type names no launch, though its digits are the
    /// launch's. makibad writes the text.
    #[test]
    fn a_launch_is_named_by_a_text_not_by_a_number_of_the_same_digits() {
        let (_dir, w, _) = org();
        w.conn()
            .execute("UPDATE run_launch SET spawn_id = '5'", [])
            .unwrap();
        for (payload, unpark) in [
            (json!({"spawn_id": 5}), false),
            (json!({"spawn_id": "5"}), true),
        ] {
            w.conn()
                .execute(
                    "INSERT INTO events (kind, run_id, payload_json) VALUES ('run_unparked', 1, ?1)",
                    [payload.to_string()],
                )
                .unwrap();
            assert_eq!(Launch::prepared(&w).unwrap()[0].unpark, unpark, "{payload}");
        }
    }

    /// Issue 626: a worker's launch carries nice and the jobs; the secretary's does not.
    #[test]
    fn only_a_worker_launch_carries_the_priority() {
        let (dir, _w, row) = org();
        let l = Launch::new(dir.path(), "127.0.0.1:1".into()).with_priority(WorkerPriority {
            nice: Some((10, PathBuf::from("/usr/bin/nice"))),
            build_jobs: Some(2),
        });
        let agent = agents::by_name("fake").unwrap();
        let worker = l.spec(&row, Role::Worker, &*agent, "k".into());
        assert_eq!(worker.argv[..3], ["/usr/bin/nice", "-n", "10"]);
        assert_eq!(
            worker.env.get("CARGO_BUILD_JOBS").map(String::as_str),
            Some("2")
        );
        let secretary = l.spec(&row, Role::Secretary, &*agent, "k".into());
        assert!(!secretary.argv.iter().any(|a| a == "/usr/bin/nice"));
        assert!(!secretary.env.contains_key("CARGO_BUILD_JOBS"));
        assert_eq!(
            l.priority.payload(),
            Some(json!({"nice": 10, "build_jobs": 2}))
        );
    }
}
