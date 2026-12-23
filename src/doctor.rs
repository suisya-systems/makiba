//! `makiba doctor` (Issue 1747), run by the person: what is wrong on this machine and how to mend
//! it, in the conversation language. It reads only, and answers with no `makibad` and no
//! `state.db`. The words are `roles/locale/doctor/<lang>.tsv`. Exit 0 with nothing
//! wrong, else 1.
//!
//! `makibad` runs when its heartbeat is fresh, as `makiba status` judges it: taking its lock, as
//! `up` does, could make a `makibad` that starts just then fail. Claude Code's login is not
//! checked: asking Claude Code writes its files.

use crate::base::{BaseError, version as base_version};
use crate::daemon::gh::{self, GhError};
use crate::prereq::Problem;
use crate::words::Words;
use serde_json::Value;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The longest any one program or the base is waited for.
const WAIT: Duration = Duration::from_secs(15);

const PAGE: &str =
    "https://github.com/suisya-systems/makiba/blob/main/docs/start-on-your-own-repository.md";

/// The start page's check that bubblewrap may make namespaces.
const BWRAP: [&str; 9] = [
    "--ro-bind",
    "/",
    "/",
    "--proc",
    "/proc",
    "--dev",
    "/dev",
    "--unshare-pid",
    "--",
];

type Vals<'a> = &'a [(&'a str, String)];

/// What was found: each problem with its mending, and the lines of what is as it should be.
struct Report {
    words: Words,
    wrong: Vec<(String, String)>,
    state: Vec<String>,
}

impl Report {
    fn word(&self, key: &str, vals: Vals) -> String {
        // One line, whatever a value holds.
        let text = self.words.fill(key, vals);
        text.split(char::is_control).collect::<Vec<_>>().join(" ")
    }

    /// The problem `key`, mended as `<fix>.fix` says.
    fn wrong(&mut self, key: &str, fix: &str, vals: Vals) {
        let line = (self.word(key, vals), self.word(&format!("{fix}.fix"), vals));
        self.wrong.push(line);
    }

    fn state(&mut self, key: &str, vals: Vals) {
        let line = self.word(key, vals);
        self.state.push(line);
    }
}

/// What `program args` prints, or why it did not succeed.
fn run(program: &str, args: &[&str]) -> Result<String, GhError> {
    gh::run_bounded(program, args, None, &AtomicBool::new(false), WAIT, program)
        .map(|out| String::from_utf8_lossy(&out).trim().to_string())
}

fn message(e: GhError) -> String {
    match e {
        GhError::Failed(f) => f.message,
        GhError::Missing | GhError::Cancelled => "-".into(),
    }
}

fn found(name: &str) -> bool {
    crate::agents::on_path(name).is_some()
}

/// The variable `name`, when it is set and not empty.
fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// A directory of this user's.
fn mine(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    std::fs::metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == me)
}

/// A folder of this user's that nobody else may read.
fn private(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    std::fs::metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == me && m.mode() & 0o077 == 0)
}

/// Section 1 of the start page: what is wrong, in the order the page names it (Issue 1865: `up`
/// lists the same).
pub(crate) fn problems() -> Vec<Problem> {
    let mut found = Vec::new();
    match run("claude", &["--version"]) {
        Err(GhError::Missing) => found.push(Problem::ClaudeMissing),
        Err(e) => found.push(Problem::ClaudeVersion(message(e))),
        Ok(text) if crate::agents::version::check(&text).is_err() => {
            found.push(Problem::ClaudeVersion(text))
        }
        Ok(_) => {}
    }
    // macOS (Issue 2531, unmeasured): git and python3 in /usr/bin are stubs until the Command Line
    // Tools are installed, and running git could open Apple's installer: it is not run then.
    let tools = if cfg!(target_os = "macos") {
        let stubs: Vec<(&str, PathBuf)> = ["git", "python3"]
            .into_iter()
            .filter_map(|n| Some((n, crate::agents::on_path(n)?)))
            .collect();
        let in_usr = stubs.iter().any(|(_, p)| p.starts_with("/usr/bin"));
        crate::prereq::command_line_tools_problem(
            &stubs,
            !in_usr || crate::prereq::tools_installed(),
        )
    } else {
        None
    };
    let git_stub =
        matches!(&tools, Some(Problem::CommandLineTools(n)) if n.iter().any(|n| n == "git"));
    if !git_stub {
        let git = run("git", &["--version"]).unwrap_or_else(message);
        if crate::daemon::run_repo::git_new_enough(&git) != Some(true) {
            found.push(Problem::Git(git));
        }
    }
    let auth = run(
        &gh::program(),
        &["auth", "status", "--hostname", "github.com"],
    );
    if !matches!(auth, Err(GhError::Missing))
        && let Ok(said) = run(&gh::program(), &["--version"])
        && crate::prereq::gh_new_enough(&said) == Some(false)
    {
        let first = said.lines().next().unwrap_or_default();
        found.push(Problem::GhOld(first.to_string()));
    }
    match auth {
        Err(GhError::Missing) => found.push(Problem::GhMissing),
        Err(_) => found.push(Problem::GhLogin),
        Ok(_) => {}
    }
    let missing = crate::prereq::programs_missing(&|p| self::found(p));
    if !missing.is_empty() {
        found.push(Problem::Programs(missing));
    }
    found.extend(tools);
    // Start-only (Issue 2531): the sandbox of Claude Code on macOS is Seatbelt; whether it holds is
    // not asked.
    if let Some(trial) = crate::agents::SandboxTrial::here()
        && trial.refused().is_some()
    {
        found.push(Problem::Seatbelt(trial.line()));
    }
    if cfg!(target_os = "macos") {
        // Homebrew is asked when a line below mends with `brew install`.
        let needs_brew = found.iter().any(|p| {
            matches!(
                p,
                Problem::Programs(_) | Problem::GhMissing | Problem::GhOld(_) | Problem::Git(_)
            )
        });
        if needs_brew
            && let Some(p) =
                crate::prereq::brew_problem(self::found("brew"), crate::prereq::brew_prefix())
        {
            found.insert(0, p);
        }
    }
    if cfg!(target_os = "linux") {
        let missing: Vec<String> = ["bwrap", "socat"]
            .into_iter()
            .filter(|p| !self::found(p))
            .map(String::from)
            .collect();
        if !missing.is_empty() {
            found.push(Problem::Sandbox(missing));
        }
        let mut args = BWRAP.to_vec();
        args.push("true");
        if self::found("bwrap") && run("bwrap", &args).is_err() {
            found.push(Problem::Bwrap(format!("bwrap {}", args.join(" "))));
        }
    }
    match var("XDG_RUNTIME_DIR") {
        None if var("MAKIBA_DOOR").is_none() => found.push(Problem::Runtime),
        Some(dir) if !private(&dir) => {
            let mine = mine(&dir);
            found.push(Problem::RuntimeOpen(dir, mine));
        }
        _ => {}
    }
    found
}

/// Section 1 of the start page, said as `makiba doctor` says it.
fn requirements(r: &mut Report) {
    let want = ("want", crate::agents::version::SUPPORTED.to_string());
    let url = ("url", PAGE.to_string());
    let found = problems();
    let gh_old = found.iter().any(|p| matches!(p, Problem::GhOld(_)));
    for p in found {
        match p {
            Problem::ClaudeMissing => r.wrong("claude_missing", "claude_missing", &[]),
            Problem::ClaudeVersion(found) => r.wrong(
                "claude_version",
                "claude_version",
                &[want.clone(), ("found", found)],
            ),
            Problem::Git(found) => {
                let (a, b) = crate::daemon::run_repo::GIT_LOWEST;
                let vals = [("want", format!("{a}.{b}")), ("found", found)];
                r.wrong("git", "git", &vals);
            }
            Problem::GhMissing => r.wrong("gh_missing", "gh_missing", &[]),
            Problem::GhOld(found) => {
                let (a, b) = crate::prereq::GH_LOWEST;
                let vals = [("want", format!("{a}.{b}")), ("found", found)];
                r.wrong("gh_old", "gh_old", &vals);
            }
            // The old gh is the item to mend; its line is followed by the login.
            Problem::GhLogin if gh_old => {}
            Problem::GhLogin => r.wrong("gh_login", "gh_login", &[]),
            Problem::Programs(names) => r.wrong("programs", "programs", &[("x", names.join(", "))]),
            Problem::Sandbox(names) => {
                let named: Vec<&str> = names
                    .iter()
                    .map(|n| {
                        if n == "bwrap" {
                            "bwrap (bubblewrap)"
                        } else {
                            n.as_str()
                        }
                    })
                    .collect();
                r.wrong("sandbox", "sandbox", &[("x", named.join(", "))]);
            }
            Problem::Bwrap(line) => r.wrong("bwrap", "bwrap", &[("x", line)]),
            Problem::BrewMissing => r.wrong("brew_missing", "brew_missing", &[]),
            Problem::BrewOffPath(prefix) => {
                let vals = [("x", prefix.display().to_string())];
                r.wrong("brew_off_path", "brew_off_path", &vals);
            }
            Problem::CommandLineTools(names) => {
                let vals = [("x", names.join(" and "))];
                r.wrong("command_line_tools", "command_line_tools", &vals);
            }
            Problem::Seatbelt(line) => r.wrong("seatbelt", "seatbelt", &[("x", line)]),
            Problem::Runtime => r.wrong("runtime", "runtime", std::slice::from_ref(&url)),
            Problem::RuntimeOpen(dir, _) => {
                let vals = [url.clone(), ("x", dir.display().to_string())];
                r.wrong("runtime_open", "runtime", &vals);
            }
            // `up`'s own items (`prereq::add_identity`): `problems` never holds them.
            Problem::Identity { .. } | Problem::IdentityRefused(_) => {}
        }
    }
    // Not a problem to mend and never "ok": what each reader needs on macOS, codex (Issue 2605) and
    // the Claude reader (Issue 1748), and where codex was not measured.
    if cfg!(target_os = "macos") {
        r.state("reader_boundary_mac", &[]);
        let brand = run("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]).ok();
        let lines = mac_sandbox(&r.words, mac_cpu(brand.as_deref()));
        r.state.extend(lines);
        let config = var("CLAUDE_CONFIG_DIR").or_else(|| Some(var("HOME")?.join(".claude")));
        let file = config.map(|c| c.join("settings.json"));
        let env = std::env::var_os(crate::agents::agent_shell::PREFIX);
        let places = crate::agents::agent_shell::passed_over(env.as_deref(), file.as_slice());
        let lines = mac_agent_shell(&r.words, &places);
        r.state.extend(lines);
    }
}

/// What agents' commands on a Mac do without since they start with no connection to `launchd`
/// (Issue 2724), and each of `places` where a prefix of the person's own is passed over.
pub fn mac_agent_shell(words: &Words, places: &[String]) -> Vec<String> {
    let mut out = vec![words.get("mac_agent_shell")];
    for place in places {
        out.push(words.fill("mac_agent_shell_prefix", &[("x", place.clone())]));
    }
    out
}

/// The processor of this Mac by `brand`, what `sysctl` answered (`None`: it did not): the one
/// `lines::MAC_RUN` ran on, only on a positive answer. The processor this program was built for
/// does not tell it: an Intel build runs on Apple silicon too. The spellings rest on documentation
/// (Issue 2600); one that is not known errs to "not measured".
pub fn mac_cpu(brand: Option<&str>) -> Option<&'static str> {
    brand?.starts_with("Intel").then_some("x86_64")
}

/// What the agents' sandbox does not hold on a Mac with the processor `cpu`, or was not measured to
/// hold, with the lines each bears on (`lines::mac_gaps`, Issue 2600). Nothing to mend, so no
/// problem.
pub fn mac_sandbox(words: &Words, cpu: Option<&str>) -> Vec<String> {
    use crate::lines::{MAC_RUN, OnMac, mac_gaps};
    let ran = [
        ("macos", MAC_RUN.macos.to_string()),
        ("claude", MAC_RUN.claude.to_string()),
        ("makiba", MAC_RUN.makiba.to_string()),
    ];
    let mut out = vec![words.fill("mac_sandbox", &ran)];
    for gap in mac_gaps(cpu) {
        let key = match gap.state {
            OnMac::Weaker => "mac_weaker",
            _ => "mac_not_measured",
        };
        let ids: Vec<String> = gap.lines.iter().map(|id| id.to_string()).collect();
        let vals = [
            ("what", words.get(&format!("mac_gap_{}", gap.key))),
            ("lines", ids.join(", ")),
        ];
        out.push(words.fill(key, &vals));
    }
    out
}

fn the_base(r: &mut Report) {
    let url = ("url", PAGE.to_string());
    if !crate::base::program_found() {
        r.wrong("base_missing", "base_missing", std::slice::from_ref(&url));
    }
    match crate::base::connect_session(&crate::daemon::base_session(), WAIT).hello() {
        Ok(info) => r.state("base_ok", &[("found", info.version)]),
        Err(BaseError::UnsupportedVersion { found, .. }) => {
            let fix = match base_version::compare_with_pinned(&found) {
                Some(Ordering::Less) => "base_old",
                Some(Ordering::Greater) => "base_new",
                _ => "base_missing",
            };
            let want = ("want", base_version::PINNED.to_string());
            r.wrong("base_version", fix, &[url, want, ("found", found)]);
        }
        Err(BaseError::Unavailable(d)) if d.kind == "connect" => {
            r.wrong("base_stopped", "up", &[]);
        }
        Err(e) => r.wrong("base_error", "up_says", &[("x", e.to_string())]),
    }
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Whether `makibad` runs, said.
fn makibad(r: &mut Report, status: &Value) -> bool {
    let m = &status["makibad"];
    if m["running"] != true {
        r.wrong("makibad_down", "up", &[]);
        return false;
    }
    if m["subscribed"] == true {
        r.state("makibad_ok", &[]);
    } else {
        r.wrong("makibad_apart", "makibad_apart", &[]);
    }
    true
}

/// `line` is what the `secretary:` line of `makiba status` says.
fn secretary(r: &mut Report, status: &Value, line: &str) {
    let attach =
        crate::base::attach_command(&crate::daemon::base_session(), crate::spec::AGENT_SECRETARY);
    let attach = [("attach", attach)];
    let waits = list(&status["terminals"])
        .iter()
        .any(|t| t["role"] == "secretary" && t["state"] == "blocked");
    let still = list(&status["anomalies"])
        .iter()
        .any(|a| a["rule"] == "secretary_still");
    if line.starts_with("gone:") {
        r.wrong("secretary_stopped", "up", &[]);
    } else if line.starts_with("gone") {
        r.wrong("secretary_gone", "secretary_gone", &[]);
    } else if line.starts_with("not launched") || line.starts_with("failed") {
        r.wrong("secretary_none", "up", &[]);
    } else if !line.starts_with("verified") && !waits {
        r.state("secretary_starting", &[]);
    } else if waits {
        r.wrong("secretary_waits", "attach", &attach);
    } else if still {
        r.wrong("secretary_still", "attach", &attach);
    } else {
        r.state("secretary_ok", &[]);
    }
}

/// The workers' questions nobody answered: the entries of a task, the blocked reports with no
/// entry and no answer (`reports`), and the prompts with no entry.
fn questions(r: &mut Report, status: &Value, reports: &[(String, String)]) {
    let mut said: Vec<String> = Vec::new();
    for p in list(&status["pending"]) {
        let Some(task) = p["task_id"].as_str().filter(|_| p["kind"] != "merge") else {
            continue;
        };
        let asked = p["plain"]["question"].as_str().or(p["question"].as_str());
        let first = asked.unwrap_or_default().lines().next().unwrap_or_default();
        let vals = [
            ("id", p["id"].to_string()),
            ("task", task.to_string()),
            ("text", first.to_string()),
        ];
        r.wrong("question", "question", &vals);
        said.push(task.to_string());
    }
    for (task, at) in reports {
        r.wrong(
            "report",
            "ask",
            &[("task", task.clone()), ("at", at.clone())],
        );
        said.push(task.clone());
    }
    for a in list(&status["anomalies"]) {
        let rule = a["rule"].as_str().unwrap_or_default();
        if let Some(task) = a["task_id"].as_str()
            && rule.starts_with("blocked_")
            && !said.iter().any(|t| t == task)
        {
            r.wrong("prompt", "ask", &[("task", task.to_string())]);
            said.push(task.to_string());
        }
    }
}

/// The lines of the model the workers will run on, and where it comes from.
fn models(r: &Report, status: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for g in list(&status["ranges"]) {
        if g["status"] != "active" && g["status"] != "paused" {
            continue;
        }
        let id = ("id", g["id"].to_string());
        let model = g["model"].as_str().unwrap_or_default().to_string();
        let key = match model.as_str() {
            "" => "model_range_none",
            _ => "model_range",
        };
        let vals = [
            id.clone(),
            ("project", text(&g["project"])),
            ("model", model),
        ];
        out.push(r.word(key, &vals));
        // The Issues still to start whose own line names one.
        for c in list(&g["candidates"]) {
            let started = list(&g["items"])
                .iter()
                .any(|i| i["issue"] == c["issue"] && i["place"] != "not_in");
            if let Some(m) = c["model"].as_str()
                && c["admitted"] == true
                && !started
            {
                let vals = [
                    id.clone(),
                    ("issue", c["issue"].to_string()),
                    ("model", m.into()),
                ];
                out.push(r.word("model_issue", &vals));
            }
        }
    }
    out.push(r.word("model_other", &[]));
    out
}

pub fn main() -> ExitCode {
    let path = crate::daemon::state_dir().join("state.db");
    let _held = crate::status_local::leave_wal(&path);
    let there = path.try_exists();
    let read = match &there {
        Ok(true) => crate::status_local::read(&path)
            .and_then(|s| Ok((s, crate::status_local::doctor(&path)?)))
            .map_err(Some),
        Ok(false) => Err(None),
        Err(e) => Err(Some(format!("{}: {e}", path.display()))),
    };
    let lang = match &read {
        Ok((status, _)) => status["conversation_language"].as_str().map(String::from),
        Err(_) => crate::daemon::language::environment_language(),
    };
    let mut r = Report {
        words: Words::doctor(lang.as_deref().unwrap_or("en")),
        wrong: Vec::new(),
        state: Vec::new(),
    };
    requirements(&mut r);
    the_base(&mut r);
    let mut status = &Value::Null;
    match &read {
        Ok((s, (line, reports))) => {
            status = s;
            if makibad(&mut r, s) {
                secretary(&mut r, s, line);
            } else {
                r.state("secretary_unknown", &[]);
            }
            questions(&mut r, s, reports);
        }
        Err(None) => r.wrong("never", "up", &[]),
        Err(Some(e)) => r.wrong("records", "up_says", &[("x", e.clone())]),
    }

    let mut out = match r.wrong.len() {
        0 => r.word("none", &[]),
        n => r.word("found", &[("n", n.to_string())]),
    };
    out.push('\n');
    for (what, fix) in &r.wrong {
        out.push_str(&format!("- {what}\n  -> {fix}\n"));
    }
    out.push('\n');
    for line in &r.state {
        out.push_str(&format!("{line}\n"));
    }
    out.push_str(&format!("{}\n", r.word("model", &[])));
    for line in models(&r, status) {
        out.push_str(&format!("- {line}\n"));
    }
    out.push_str(&format!("  {}\n", r.word("model_default", &[])));
    out.push_str(&format!("{}\n", r.word("login", &[])));
    print!("{out}");
    match r.wrong.is_empty() {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}
