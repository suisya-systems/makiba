//! Claude Code: the startup-dialog policy list (spec section 7, Issue M3-5) and the `Agent` for
//! the interactive `claude` program (spec section 9, Issue 114).

use super::{Agent, AgentLaunch, Composer, DialogPolicy, PromptView, Role, TaskSettings};
use std::io;
use std::path::{Path, PathBuf};

/// The channel server's name in the MCP configuration; P10 recorded the flag naming it.
const CHANNEL_SERVER: &str = "makiba-channel";

/// The policy list of spec section 7, as P10 recorded the dialogs on Claude Code 2.1.326 and the
/// statuses shown with them on 2.1.327 (its second run). Changed only by a reviewed commit.
pub const DIALOGS: [DialogPolicy; 2] = [
    DialogPolicy {
        name: "folder-trust",
        options: &["No, exit", "Yes, I trust this folder"],
        choose: "Yes, I trust this folder",
        status: Some("trust this folder"),
    },
    DialogPolicy {
        name: "dev-channel",
        options: &["I am using this for local development", "Exit"],
        choose: "I am using this for local development",
        status: None,
    },
];

/// How long `CLAUDE_CODE_TMPDIR` may be for a sandboxed command to work with it (Issue 2663), on
/// macOS or elsewhere, for the user id `uid`. Claude Code's documentation says only that a command
/// gets a short fallback "when your override is a long path". Measured 2026-12-22:
/// - One Intel Mac (macOS 26.7.5, claude 2.1.354), user id 501: a path of 33 bytes gave the
///   command `<path>/claude-501`, one of 34 the shared `/tmp/claude-501`. That the limit is on the
///   whole, 44 bytes, is inferred; were it on the path alone, this rule is still not over it for
///   a user id of three digits or more. Not measured on Apple silicon.
/// - Linux (x86_64, claude 2.1.355): at 74 bytes commands ran, at 75 none did and claude ended with
///   exit 0. The socket Claude Code keeps in the folder then has 108 bytes, the size of
///   `sun_path`: inferred.
///
/// A Claude Code upgrade may move both: docs/upgrading-claude-code.md.
pub fn tmp_limit(macos: bool, uid: u32) -> super::TmpLimit {
    if macos {
        super::TmpLimit {
            max: 44,
            added: format!("/claude-{uid}").len(),
        }
    } else {
        super::TmpLimit { max: 74, added: 0 }
    }
}

/// `tmp_limit` on this system, for this user.
pub fn own_tmp_limit() -> super::TmpLimit {
    // SAFETY: geteuid has no preconditions.
    tmp_limit(cfg!(target_os = "macos"), unsafe { libc::geteuid() })
}

pub struct ClaudeCode {
    program: PathBuf,
    /// The `makiba` binary, run as `makiba channel` for the channel server.
    makiba: PathBuf,
    /// `secretary.remote_control`: only the secretary's argv ever carries the option.
    remote_control: bool,
}

impl ClaudeCode {
    pub fn new(program: &Path, makiba: &Path, remote_control: bool) -> ClaudeCode {
        ClaudeCode {
            program: program.to_path_buf(),
            makiba: makiba.to_path_buf(),
            remote_control,
        }
    }
}

impl Agent for ClaudeCode {
    fn tmp_limit(&self) -> Option<super::TmpLimit> {
        Some(own_tmp_limit())
    }

    fn memory_dir(&self, state: &Path, folder: &Path) -> io::Result<PathBuf> {
        memory_dir(state, folder)
    }

    fn default_memory_dir(&self, folder: &Path) -> Option<PathBuf> {
        default_memory_dir(folder)
    }

    fn shell_snapshots(&self, home: &Path) -> Option<PathBuf> {
        Some(home.join(super::read_scope::SHELL_SNAPSHOTS))
    }

    fn config_shell_snapshots(&self) -> Option<PathBuf> {
        config_dir().map(|c| c.join("shell-snapshots"))
    }

    fn project_dir(&self, folder: &Path) -> Option<PathBuf> {
        config_dir().map(|c| c.join("projects").join(project_slug(folder)))
    }

    fn name(&self) -> &'static str {
        "claude_code"
    }

    /// The options are ordered so that the task is the last argument (P5): `--mcp-config` takes
    /// several values and `--remote-control` an optional one, so neither stands just before it.
    fn argv(&self, launch: &AgentLaunch) -> Vec<String> {
        // The configuration, with the token, is a file only its owner reads (Issue 2509): no
        // argument of `claude` or of its channel server holds a token.
        let mut argv = vec![
            self.program.display().to_string(),
            "--mcp-config".into(),
            super::door_config_path(launch.settings_file)
                .display()
                .to_string(),
            "--dangerously-load-development-channels".into(),
            format!("server:{CHANNEL_SERVER}"),
        ];
        // The secretary's skills (Issue 182), placed there before the launch.
        if launch.role == Role::Secretary {
            argv.extend([
                "--plugin-dir".into(),
                super::plugin_dir().display().to_string(),
            ]);
        }
        if launch.role == Role::Secretary && self.remote_control {
            argv.push("--remote-control".into());
        }
        // P7: nothing of the person's own settings reaches a worker or the curator. The
        // secretary keeps them (M6-2): it is the person's own session, as in paddock.
        // Workers and the curator start in auto permission mode (M4-3, paddock's templates), so
        // most permission prompts never appear. The mode is an option because Claude Code ignores
        // `defaultMode: "auto"` in a project settings file (paddock inventory, PRM-2).
        if matches!(launch.role, Role::Worker | Role::Curator) {
            argv.extend(["--setting-sources".into(), "project,local".into()]);
            argv.extend(["--permission-mode".into(), "auto".into()]);
        }
        argv.extend([
            "--append-system-prompt-file".into(),
            launch.rules_file.display().to_string(),
        ]);
        if let Some(model) = launch.model {
            argv.extend(["--model".into(), model.into()]);
        }
        if let Some(id) = launch.resume {
            argv.extend(["--resume".into(), id.into()]);
        }
        argv.extend([
            "--settings".into(),
            launch.settings_file.display().to_string(),
        ]);
        argv.extend(launch.brief.map(String::from));
        argv
    }

    /// The door's tools, and the channel server, which is given the path of the file this
    /// configuration is written to and reads the token there: neither its arguments (Issue 2509)
    /// nor its environment (Issue 2604) hold it.
    fn mcp_config(&self, launch: &AgentLaunch) -> String {
        let door = launch.door;
        let mut config: serde_json::Value =
            serde_json::from_str(&super::mcp_config(door)).expect("mcp_config is JSON");
        let file = super::door_config_path(launch.settings_file);
        config["mcpServers"][CHANNEL_SERVER] = serde_json::json!({
            "command": self.makiba.display().to_string(),
            "args": ["channel", "--door", door.address, "--door-file", file.display().to_string()],
        });
        config.to_string()
    }

    /// A first launch names its conversation with `--session-id` (Issue 41); a resume already
    /// names it with `--resume`. Put right after the program, never just before the task.
    fn argv_with_session(&self, launch: &AgentLaunch, session: Option<&str>) -> Vec<String> {
        let mut argv = self.argv(launch);
        if let (None, Some(id)) = (launch.resume, session) {
            argv.splice(1..1, ["--session-id".to_string(), id.to_string()]);
        }
        argv
    }

    fn startup_dialogs(&self) -> &[DialogPolicy] {
        &DIALOGS
    }

    /// paddock's rule, measured on a host (inventory row L-N3, probe of 2026-11-14: relay yes and
    /// no PASS): the dialog is the non-empty rows from the last rule row (only U+2500) to the end,
    /// or the whole screen with none; it is a prompt only when it has exactly one cursor row and
    /// that row is the one-time `1. Yes` as a whole (never "Yes, and don't ask again"). Yes is
    /// Enter, no is Escape. (ponytail: not measured by a makiba probe yet; a screen that does
    /// not match is a question and gets no key.)
    fn recognize_prompt(&self, screen: &[String]) -> Option<PromptView> {
        let rows: Vec<&str> = screen
            .iter()
            .map(|l| l.trim_end())
            .filter(|l| !l.is_empty())
            .collect();
        let rule = |l: &&str| {
            let t = l.trim();
            !t.is_empty() && t.chars().all(|c| c == '\u{2500}')
        };
        let block = &rows[rows.iter().rposition(rule).unwrap_or(0)..];
        let mut cursors = block
            .iter()
            .filter_map(|l| l.trim_start().strip_prefix('\u{276f}'));
        let one = cursors.next()?;
        (cursors.next().is_none() && one.trim() == "1. Yes").then(|| PromptView {
            text: block.join("\n"),
            yes_key: "enter",
            no_key: "esc",
        })
    }

    fn composer(&self, _screen: &[String]) -> Composer {
        Composer::Unknown
    }

    fn write_task_settings(&self, path: &Path, task: &TaskSettings) -> io::Result<()> {
        super::write_sandbox_settings(path, task)
    }

    /// The session id makiba gave it at launch (`--session-id`).
    fn conversation_id(&self, _worktree: &Path, session: &str) -> Option<String> {
        Some(session.to_string())
    }

    fn wraps_delivery(&self) -> bool {
        true
    }

    fn has_channel(&self) -> bool {
        true
    }

    /// From the conversation's transcript: the usage of its newest model call.
    fn context_tokens(&self, folder: &Path, session: &str) -> Option<u64> {
        last_usage(&tail(&transcript_path(folder, session)?, TRANSCRIPT_TAIL).ok()?)
    }

    /// From the conversation's transcript, its last `TRANSCRIPT_TAIL` bytes (Issue 1774).
    fn turn_lines(&self, folder: &Path, session: &str) -> Option<Vec<super::TurnLine>> {
        transcript_lines(&transcript_path(folder, session)?)
    }

    fn person_input(&self, folder: &Path, session: &str) -> super::PersonInput {
        match transcript_path(folder, session) {
            Some(path) => person_input_at(&path),
            None => super::PersonInput::Unreadable,
        }
    }

    /// From the conversation's transcript, its last `TRANSCRIPT_TAIL` bytes (Issue 2298).
    fn message_ids_seen(&self, folder: &Path, session: &str) -> Option<Vec<super::Seen>> {
        message_ids_at(&transcript_path(folder, session)?)
    }

    /// Every transcript of the folder's project and its subagents' (Issue 2407).
    fn usage_files(&self, folder: &Path) -> Option<io::Result<Vec<PathBuf>>> {
        Some(match config_dir() {
            Some(config) => usage_files_in(&config.join("projects").join(project_slug(folder))),
            None => Err(io::Error::other(
                "Claude Code's configuration folder is not known",
            )),
        })
    }

    fn usage_calls(&self, text: &str) -> Vec<super::UsageCall> {
        usage_calls(text)
    }
}

/// The transcripts Claude Code keeps in `project` (its folder under `<config>/projects`): every
/// `*.jsonl` in it, and in `<session>/subagents/` for a subagent's own file (Issue 2407). A
/// folder that is missing has none; one that cannot be listed is an error. Sorted, so a pass
/// reads them in the same order each time.
pub fn usage_files_in(project: &Path) -> io::Result<Vec<PathBuf>> {
    // The entries of `dir`, none when it does not exist.
    let entries = |dir: &Path| -> io::Result<Vec<PathBuf>> {
        match std::fs::read_dir(dir) {
            Ok(rd) => rd.map(|e| e.map(|e| e.path())).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    };
    let jsonl = |p: &PathBuf| p.extension().is_some_and(|x| x == "jsonl") && p.is_file();
    let top = entries(project)?;
    let mut out: Vec<PathBuf> = top.iter().filter(|p| jsonl(p)).cloned().collect();
    for dir in top.iter().filter(|p| p.is_dir()) {
        out.extend(entries(&dir.join("subagents"))?.into_iter().filter(jsonl));
    }
    out.sort();
    Ok(out)
}

/// The model calls of Claude Code transcript lines `text` (Issue 2407): each `assistant` line
/// with a `message.usage`, side chains included. Claude Code writes one call on several lines
/// (one per content block) with the same `message.id` and the same usage; the id is the call's.
/// A count the usage does not give is `None`; a `<synthetic>` line with no tokens is no call.
/// A copy of a conversation written under new ids would show its calls twice: not measured.
pub fn usage_calls(text: &str) -> Vec<super::UsageCall> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] != "assistant" {
            continue;
        }
        let message = &v["message"];
        let Some(usage) = message["usage"].as_object() else {
            continue;
        };
        let n = |k: &str| usage.get(k).and_then(serde_json::Value::as_i64);
        let model = message["model"].as_str().unwrap_or("unknown");
        let counts = [
            n("input_tokens"),
            n("output_tokens"),
            n("cache_creation_input_tokens"),
            n("cache_read_input_tokens"),
        ];
        if model == "<synthetic>" && counts.iter().all(|c| c.unwrap_or(0) == 0) {
            continue;
        }
        let Some(id) = message["id"]
            .as_str()
            .or_else(|| v["requestId"].as_str())
            .or_else(|| v["uuid"].as_str())
        else {
            continue;
        };
        out.push(super::UsageCall {
            id: id.to_string(),
            model: model.to_string(),
            input: counts[0],
            output: counts[1],
            cache_write: counts[2],
            cache_read: counts[3],
            at: v["timestamp"].as_str().unwrap_or("").to_string(),
        });
    }
    out
}

/// The model calls of what `claude -p --output-format stream-json` printed, `out` (Issue 2481):
/// its `assistant` lines carry the same `message` (id, model, usage) as a transcript's, so they
/// are read as `usage_calls` reads a transcript. One message printed on several lines keeps one
/// id. The `result` line's total is not read, so nothing is counted twice. The stream gives no
/// time: `at` is empty. A stream cut short gives the calls it printed before the cut.
pub fn print_usage(out: &str) -> Vec<super::UsageCall> {
    usage_calls(out)
}

/// The model calls of the one result object that `claude -p --output-format json` printed, `out`
/// (Issue 2489): one call for each model of its `modelUsage`, else one for its top-level `usage`
/// under the model `unknown`. A call's id is the result's `session_id` (else `uuid`) and the
/// model, so two results never share one; a result with neither id, or with no counts, or text
/// that is not such an object (a call cut short), gives none. The result gives no time: `at` is
/// empty.
pub fn result_usage(out: &str) -> Vec<super::UsageCall> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(out.trim()) else {
        return Vec::new();
    };
    let Some(base) = v["session_id"].as_str().or_else(|| v["uuid"].as_str()) else {
        return Vec::new();
    };
    let call = |model: &str, u: &serde_json::Value, keys: [&str; 4]| {
        let n = |k: &str| u.get(k).and_then(serde_json::Value::as_i64);
        let counts = keys.map(n);
        counts
            .iter()
            .any(Option::is_some)
            .then(|| super::UsageCall {
                id: format!("{base}:{model}"),
                model: model.to_string(),
                input: counts[0],
                output: counts[1],
                cache_write: counts[2],
                cache_read: counts[3],
                at: String::new(),
            })
    };
    if let Some(models) = v["modelUsage"].as_object() {
        let keys = [
            "inputTokens",
            "outputTokens",
            "cacheCreationInputTokens",
            "cacheReadInputTokens",
        ];
        return models
            .iter()
            .filter_map(|(model, u)| call(model, u, keys))
            .collect();
    }
    let keys = [
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ];
    call("unknown", &v["usage"], keys).into_iter().collect()
}

/// The message ids the channel notices of the last `TRANSCRIPT_TAIL` bytes of the transcript at
/// `path` open, each with its line's time, oldest first (Issue 2298); `None` when it cannot be
/// read. A channel notice is a main-chain `user` line with `isMeta` true and `origin.kind`
/// `channel`: a typed line, a tool's result, a side chain or another meta line is not one. In its
/// text only the leading run of message wrappers counts, after one `<channel ...>` opening tag: a
/// body cannot close its wrapper or open another (`delivery::wrap`), and the open duties that come
/// after a push's messages (Issue 1782) are a wrapper with no id, which ends the run.
pub fn message_ids_at(path: &Path) -> Option<Vec<super::Seen>> {
    let text = tail(path, TRANSCRIPT_TAIL).ok()?;
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] != "user"
            || v["isSidechain"] == true
            || v["isMeta"] != true
            || v.pointer("/origin/kind").and_then(|k| k.as_str()) != Some("channel")
        {
            continue;
        }
        let Some(at) = v["timestamp"].as_str() else {
            continue;
        };
        let content = &v["message"]["content"];
        let words = match content {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(blocks) => {
                if blocks.iter().any(|b| b["type"] == "tool_result") {
                    continue;
                }
                blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => continue,
        };
        out.extend(notice_ids(&words).into_iter().map(|id| super::Seen {
            id,
            at: at.to_string(),
        }));
    }
    Some(out)
}

/// The ids of the leading run of message wrappers of a channel notice's text.
fn notice_ids(text: &str) -> Vec<i64> {
    static OPEN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let open = OPEN.get_or_init(|| {
        regex::Regex::new(r#"^<makiba from="[^"]*" kind="[^"]*" id="(\d+)">"#).unwrap()
    });
    let mut rest = text;
    if rest.starts_with("<channel ") {
        let Some(end) = rest.find('>') else {
            return Vec::new();
        };
        rest = &rest[end + 1..];
        rest = rest.strip_prefix('\n').unwrap_or(rest);
    }
    let mut ids = Vec::new();
    while let Some(c) = open.captures(rest) {
        let Ok(id) = c[1].parse() else {
            break;
        };
        ids.push(id);
        let after = &rest[c[0].len()..];
        let Some(close) = after.find("</makiba>") else {
            break;
        };
        rest = &after[close + "</makiba>".len()..];
        match rest.strip_prefix('\n') {
            Some(next) => rest = next,
            None => break,
        }
    }
    ids
}

/// How much of the end of a transcript is read for the person's last typed prompt (Issue 1978).
const PERSON_READ: u64 = 16 * 1024 * 1024;

/// The words a message wrapped for the agent carries: not the person's own (the skip list of
/// `hooks::premise_check`).
const WRAPPED: [&str; 3] = ["<makiba ", "<channel source=", "<task-notification>"];

/// The person's last typed prompt in the transcript at `path`: the newest main-chain `user` line,
/// in file order, with no tool result and no wrapped message. The first line of a read that
/// starts inside the file may be cut and is skipped.
pub fn person_input_at(path: &Path) -> super::PersonInput {
    use super::PersonInput;
    let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else {
        return PersonInput::Unreadable;
    };
    let Ok(text) = tail(path, PERSON_READ) else {
        return PersonInput::Unreadable;
    };
    let typed = text.lines().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v["type"] != "user" || v["isSidechain"] == true || v["isMeta"] == true {
            return None;
        }
        let at = v["timestamp"].as_str()?;
        let content = &v["message"]["content"];
        let words = match content {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(blocks) => {
                if blocks.iter().any(|b| b["type"] == "tool_result") {
                    return None;
                }
                blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => return None,
        };
        (!WRAPPED.iter().any(|w| words.contains(w))).then(|| at.to_string())
    });
    match typed {
        Some(at) => PersonInput::Typed(at),
        None if len > PERSON_READ => PersonInput::Unknown,
        None => PersonInput::Quiet,
    }
}

/// Where Claude Code keeps the transcript of the conversation `session` run in `folder`.
pub fn transcript_path(folder: &Path, session: &str) -> Option<PathBuf> {
    Some(
        config_dir()?
            .join("projects")
            .join(project_slug(folder))
            .join(format!("{session}.jsonl")),
    )
}

/// The main-chain lines of the last `TRANSCRIPT_TAIL` bytes of the transcript at `path`, oldest
/// first (Issue 1774); `None` when it cannot be read. A user line is a prompt unless it carries a
/// tool's result; an assistant line is its text when it holds text and no tool call, a tool call
/// otherwise, and is left out when it holds neither (thinking alone). Side chains, lines of other
/// types and lines with no time are left out.
///
/// A meta user line with no tool's result (a channel notice) is a prompt too: it starts a turn
/// with no typed prompt (Issue 2157). One written directly after a prompt is part of that prompt
/// and is left out.
pub fn transcript_lines(path: &Path) -> Option<Vec<super::TurnLine>> {
    use super::{Said, TurnLine};
    let text = tail(path, TRANSCRIPT_TAIL).ok()?;
    let mut out: Vec<TurnLine> = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let meta = v["isMeta"] == true;
        if v["isSidechain"] == true || meta && v["type"] != "user" {
            continue;
        }
        let Some(at) = v["timestamp"].as_str() else {
            continue;
        };
        let content = &v["message"]["content"];
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
        let has = |kind: &str| blocks.iter().any(|b| b["type"] == kind);
        let what = match v["type"].as_str() {
            Some("user") if content.is_string() => Said::Prompt,
            Some("user") if has("tool_result") => Said::Other,
            Some("user") => Said::Prompt,
            Some("assistant") if has("tool_use") => Said::Other,
            Some("assistant") => {
                let words: Vec<&str> = blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect();
                if words.is_empty() {
                    continue;
                }
                Said::Text(words.join("\n"))
            }
            _ => continue,
        };
        if meta && what == Said::Prompt && out.last().is_some_and(|l| l.what == Said::Prompt) {
            continue;
        }
        out.push(TurnLine {
            at: at.to_string(),
            what,
        });
    }
    Some(out)
}

/// Claude Code's configuration folder: `CLAUDE_CONFIG_DIR` when set and not empty, else
/// `$HOME/.claude`, made absolute.
pub fn config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))?;
    std::path::absolute(config).ok()
}

/// The secretary's own memory folder (Issues 930, 1056): `<state>/memory/<slug of its working
/// folder>` under makibad's state folder `state`, made absolute. Not Claude Code's default
/// place under `<config>/projects`: its sandbox denies writing `<config>/projects` itself, and
/// that deny wins over a nested `allowWrite`, so Bash could not write a memory folder there.
pub fn memory_dir(state: &Path, folder: &Path) -> io::Result<PathBuf> {
    std::path::absolute(state.join("memory").join(project_slug(folder)))
}

/// The folder Claude Code keeps a project's memory in by default, `<config>/projects/<slug of
/// its working folder>/memory`: where the secretary's memory was before Issue 1056.
pub fn default_memory_dir(folder: &Path) -> Option<PathBuf> {
    Some(
        config_dir()?
            .join("projects")
            .join(project_slug(folder))
            .join("memory"),
    )
}

/// How much of the end of a transcript is read for its newest usage.
const TRANSCRIPT_TAIL: u64 = 256 * 1024;

/// The folder name Claude Code keeps a project's transcripts under: the absolute path with every
/// character that is not an ASCII letter or digit replaced by `-`.
pub fn project_slug(folder: &Path) -> String {
    let abs = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
    abs.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The last `max` bytes of `path`, as text (a line cut at the start does not parse and is skipped).
fn tail(path: &Path, max: u64) -> io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(max)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// The context of the newest assistant line with a usage: its input, cache-creation and
/// cache-read tokens, which is what the model saw on that call.
pub fn last_usage(transcript: &str) -> Option<u64> {
    transcript.lines().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v["type"] != "assistant" || v["isSidechain"] == true {
            return None;
        }
        let u = v["message"]["usage"].as_object()?;
        let n = |k: &str| u.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
        Some(n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 2663: macOS with user id 501, and Linux.
    #[test]
    fn the_longest_temporary_folder_seen_to_work_fits_and_one_byte_more_does_not() {
        for (macos, longest) in [(true, 33), (false, 74)] {
            let limit = tmp_limit(macos, 501);
            let path = |n: usize| PathBuf::from(format!("/{}", "p".repeat(n - 1)));
            assert!(limit.fits(&path(longest)), "{macos}");
            assert!(!limit.fits(&path(longest + 1)), "{macos}");
            assert_eq!(limit.longest(), longest);
        }
    }

    /// Issue 275: the newest main-chain assistant line counts, as input plus both cache parts.
    #[test]
    fn the_context_is_the_newest_usage_of_the_main_chain() {
        let t = [
            r#"{"type":"assistant","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":10}}}"#,
            r#"{"type":"assistant","message":{"usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":100,"output_tokens":7}}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":9999}}}"#,
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"cut line"#,
        ]
        .join("\n");
        assert_eq!(last_usage(&t), Some(105));
        assert_eq!(last_usage(r#"{"type":"user"}"#), None);
        assert_eq!(last_usage(""), None);
    }

    /// Issue 2407: every assistant line with a usage is a call, side chains included, with its
    /// id, model, time and the four counts; a missing count is none, a synthetic line with no
    /// tokens, a user line and a cut line are no call.
    #[test]
    fn usage_calls_read_each_assistant_line_with_a_usage() {
        let t = [
            r#"{"type":"assistant","timestamp":"T1","message":{"id":"m1","model":"opus","usage":{"input_tokens":1,"output_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":4}}}"#,
            r#"{"type":"assistant","isSidechain":true,"timestamp":"T2","message":{"id":"m2","model":"haiku","usage":{"input_tokens":5}}}"#,
            r#"{"type":"assistant","message":{"id":"m3","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}"#,
            r#"{"type":"assistant","requestId":"req","message":{"model":"opus","usage":{"output_tokens":6}}}"#,
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"assistant","message":{"id":"m4"}}"#,
            r#"cut line"#,
        ]
        .join("\n");
        let calls = usage_calls(&t);
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0],
            crate::agents::UsageCall {
                id: "m1".into(),
                model: "opus".into(),
                input: Some(1),
                output: Some(2),
                cache_write: Some(3),
                cache_read: Some(4),
                at: "T1".into(),
            }
        );
        assert_eq!(
            (calls[1].id.as_str(), calls[1].input, calls[1].output),
            ("m2", Some(5), None)
        );
        assert_eq!(
            (calls[2].id.as_str(), calls[2].output, calls[2].at.as_str()),
            ("req", Some(6), "")
        );
    }

    /// Issue 2481: the stream of `claude -p`: each assistant line with a usage is a call by its
    /// message id; one message on two lines gives one id twice; the result's total is not a call.
    #[test]
    fn print_usage_reads_the_assistant_lines_of_the_stream_and_not_the_result() {
        let out = [
            r#"{"type":"system","subtype":"init","model":"opus"}"#,
            r#"{"type":"assistant","message":{"id":"m1","model":"opus","usage":{"input_tokens":1,"output_tokens":3,"cache_creation_input_tokens":2,"cache_read_input_tokens":4}},"session_id":"s"}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m1","model":"opus","usage":{"input_tokens":1,"output_tokens":5,"cache_creation_input_tokens":2,"cache_read_input_tokens":4}},"session_id":"s"}"#,
            r#"{"type":"result","subtype":"success","usage":{"input_tokens":100,"output_tokens":100}}"#,
        ]
        .join("\n");
        let calls = print_usage(&out);
        let ids: Vec<(&str, Option<i64>)> =
            calls.iter().map(|c| (c.id.as_str(), c.output)).collect();
        assert_eq!(ids, [("m1", Some(3)), ("m1", Some(5))]);
        assert!(calls.iter().all(|c| c.model == "opus" && c.at.is_empty()));
    }

    /// Issue 2407: a project's transcripts and its subagents' files, sorted; nothing else.
    #[test]
    fn usage_files_are_the_projects_transcripts_and_its_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("s1/subagents")).unwrap();
        std::fs::create_dir_all(p.join("memory")).unwrap();
        for f in [
            "s1.jsonl",
            "s2.jsonl",
            "notes.md",
            "s1/subagents/a.jsonl",
            "memory/x.jsonl",
        ] {
            std::fs::write(p.join(f), "").unwrap();
        }
        let got: Vec<PathBuf> = usage_files_in(p)
            .unwrap()
            .into_iter()
            .map(|f| f.strip_prefix(p).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            got,
            ["s1/subagents/a.jsonl", "s1.jsonl", "s2.jsonl"].map(PathBuf::from)
        );
        assert!(usage_files_in(&p.join("missing")).unwrap().is_empty());
    }

    /// The transcripts' folder, as Claude Code names it.
    #[test]
    fn the_project_slug_replaces_every_other_character() {
        assert_eq!(
            project_slug(Path::new("/home/a_b/x.y/secretary")),
            "-home-a-b-x-y-secretary"
        );
    }

    fn cc() -> ClaudeCode {
        ClaudeCode::new(Path::new("claude"), Path::new("makiba"), false)
    }

    /// A Bash prompt as paddock's probe saw it, under a transcript that has a sent message.
    fn screen(cursor_on: usize) -> Vec<String> {
        let options = [
            "1. Yes",
            "2. Yes, and don't ask again for touch commands",
            "3. No",
        ];
        let mut s: Vec<String> = ["\u{276f} Run touch a.txt", "", &"\u{2500}".repeat(40)]
            .map(String::from)
            .into();
        s.extend(
            [
                " Bash command",
                "",
                "   touch a.txt",
                "",
                " Do you want to proceed?",
            ]
            .map(String::from),
        );
        for (i, o) in options.iter().enumerate() {
            let mark = if i == cursor_on { "\u{276f}" } else { " " };
            s.push(format!(" {mark} {o}"));
        }
        s.push(String::new());
        s
    }

    #[test]
    fn a_prompt_with_the_cursor_on_the_one_time_yes_is_recognized_below_its_rule() {
        let v = cc().recognize_prompt(&screen(0)).unwrap();
        assert!(v.text.starts_with('\u{2500}'), "{:?}", v.text);
        assert!(v.text.contains("Do you want to proceed?") && !v.text.contains("Run touch"));
        assert_eq!((v.yes_key, v.no_key), ("enter", "esc"));
    }

    #[test]
    fn a_cursor_on_another_option_or_two_cursor_rows_is_not_recognized() {
        assert_eq!(cc().recognize_prompt(&screen(1)), None);
        assert_eq!(cc().recognize_prompt(&screen(2)), None);
        // No rule row: the whole screen, where the transcript's sent message is a second cursor.
        let no_rule: Vec<String> = screen(0)
            .into_iter()
            .filter(|l| !l.contains('\u{2500}'))
            .collect();
        assert_eq!(cc().recognize_prompt(&no_rule), None);
        // The folder-trust dialog's first option is not the one-time yes.
        let trust: Vec<String> = ["\u{276f} 1. Yes, I trust this folder", "  2. No, exit"]
            .map(String::from)
            .into();
        assert_eq!(cc().recognize_prompt(&trust), None);
    }
}
