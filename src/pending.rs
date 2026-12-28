//! A pending entry's `context_json`, read through one type (Issue 962, docs/design/record-names.md
//! section 4 step 3).
//!
//! Rust that reads the `context_json` column takes a [`PendingContext`] and its getters, not a
//! `serde_json::Value` indexed by a string, so each field it reads is named once here and listed
//! in `crate::spec::PENDING_CONTEXT_FIELDS`. Writers (the `json!` objects, `json_set`,
//! `json_patch`) are not changed.

use rusqlite::types::{FromSql, FromSqlResult, ValueRef};
use serde_json::Value;

/// The texts of an entry's plain words (Issue 1529): the question as the person reads it.
pub const PLAIN_PARTS: [&str; 5] = ["question", "if_yes", "if_no", "recommend", "why"];

/// Why `makibad` paused a range, as its stop's question says it (Issue 1665): the writer
/// (`daemon::belt`) and the reader of the card's words share these.
pub(crate) const PAUSED_BY_REFUSALS: &str =
    "the merge gate refused two pull requests of the range in a row";
pub(crate) const PAUSED_BY_LAUNCHES: &str = "two launches of the range failed in a row";

/// What the merge gate says of a refusal made before it read the pull request (Issue 2906): the
/// writer (`daemon::door`) and the reader of the card's words share it.
pub(crate) const GATE_UNREAD: &str =
    "the gate stopped before it checked what the pull request changes";

/// The `by` of a shell step's entry (`daemon::shell_step::BY`).
const BY_SHELL: &str = crate::daemon::shell_step::BY;

/// The parsed `context_json` of a pending entry. What it holds is what `serde_json` read; an
/// unreadable text read with [`PendingContext::lossy`] holds `null`, and every getter of a field
/// it does not hold, or holds with another type, gives `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PendingContext(Value);

impl PendingContext {
    /// The fields the getters read.
    pub const FIELDS: &'static [&'static str] = &[
        "accepts_limit",
        "admit",
        "after_prs",
        "again",
        "ahead_issue",
        "approval",
        "approval_follows",
        "background",
        "by",
        "cause",
        "command",
        "done_at",
        "edits_tests",
        "found_later",
        "hand",
        "head",
        "helpers",
        "idle",
        "if_no",
        "if_yes",
        "key",
        "local_proof",
        "method",
        "output",
        "pass",
        "plain",
        "pr",
        "project",
        "push_gate",
        "range_id",
        "read_path",
        "reason",
        "recommend",
        "recommend_answer",
        "repo",
        "request",
        "request_start",
        "requested_by",
        "set_aside",
        "shell",
        "stop_line",
        "subject",
        "tests",
        "text",
        "text_sum",
        "to",
        "transfer",
        "unavailable",
        "waits_issue",
        "waits_task",
        "warning_parts",
        "warnings",
        "why",
    ];

    /// What a transfer's entry asks to copy (Issue 2139): `task`, `name`, `size`, `sha256`,
    /// `reason`, `launch`, `worktree`, and since Issue 2187 `blob` (the git blob id the push then
    /// lets through), as `daemon::transfer::ask` wrote them.
    pub fn transfer(&self) -> Option<&Value> {
        Some(&self.0["transfer"]).filter(|t| t.is_object())
    }

    /// What an admit's entry lets through (Issue 2185): `task`, `refusal` (the
    /// `push_content_refused` event), `head`, `files` (each `path`, `blob`, `size`, `commit`, and
    /// `link` true for a symbolic link) and `reason`, as `daemon::admit::ask` wrote them.
    pub fn admit(&self) -> Option<&Value> {
        Some(&self.0["admit"]).filter(|t| t.is_object())
    }

    /// What an entry that accepts a known limit for one head binds (Issue 2491): `task`, `finding`
    /// and `head` (40 hexadecimal digits), as `pending add` wrote them; `None` for any other entry
    /// and for one whose field is not whole. Issue 1835: one that accepts every finding a diff
    /// review of that head left open holds `findings` too, the lines as written and never empty,
    /// and `review`, the id of the `review` command that listed them.
    pub fn accepts_limit(&self) -> Option<&Value> {
        let l = &self.0["accepts_limit"];
        let findings = match &l["findings"] {
            Value::Null => true,
            Value::Array(f) => {
                !f.is_empty() && f.iter().all(Value::is_string) && l["review"].is_i64()
            }
            _ => false,
        };
        let whole = findings
            && l["task"].is_string()
            && l["finding"].is_string()
            && l["head"]
                .as_str()
                .is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        Some(l).filter(|_| whole)
    }

    /// What a push gate's entry asks the person to let go under `repository_mode` `limits`
    /// (Issue 2402): `task`, `branch`, `head`, `base`, `repo`, `verb`, `args`, `command`,
    /// `commits` and `evidence`, as `daemon::push_gate::wait` wrote them.
    pub fn push_gate(&self) -> Option<&Value> {
        Some(&self.0["push_gate"]).filter(|t| t.is_object())
    }

    /// What a local proof's entry asks the person under `repository_mode` `limits` (Issue 2479):
    /// `task`, `branch`, `test_commit`, `base` and `evidence`, as `daemon::push_gate::ask_proof`
    /// wrote them.
    pub fn local_proof(&self) -> Option<&Value> {
        Some(&self.0["local_proof"]).filter(|t| t.is_object())
    }

    /// The step a shell step's entry asks the person to run in their own shell (Issue 2176):
    /// `step`, `key`, `project`, `value`, `how`, `after`, `task` and `command`, as
    /// `door::shell_step` wrote them; `None` for any other entry.
    pub fn shell(&self) -> Option<&Value> {
        Some(&self.0["shell"]).filter(|s| s.is_object() && self.str("by") == Some(BY_SHELL))
    }

    /// The request for new work the entry asks about (Issue 2882), by its id, as `pending add`
    /// with `request` wrote it; `None` for any other entry.
    pub fn request(&self) -> Option<i64> {
        self.0["request"].as_i64()
    }

    /// The direct start the entry asks about (Issue 2908): `repo`, `issue`, `title`, `requests`
    /// (each `request` and `source`), `unread` (the origins not read) and `found`, as
    /// `daemon::request_start` wrote them; `None` for any other entry.
    pub fn request_start(&self) -> Option<&Value> {
        let own = self.str("by") == Some("makibad")
            && self.str("stop_line") == Some(crate::daemon::request_start::LINE);
        Some(&self.0["request_start"]).filter(|s| own && s.is_object())
    }

    /// What later direct starts found that this entry decided (Issue 2908), in the form of
    /// `request_start`'s `found`. It stands beside the question, which stays as the person was
    /// shown it.
    pub fn found_later(&self) -> Option<&Value> {
        Some(&self.0["found_later"]).filter(|f| f.is_array())
    }

    /// When makibad saw a shell step done (Issue 2176): the time of what showed it.
    pub fn done_at(&self) -> Option<&str> {
        self.str("done_at")
    }

    /// `text` parsed, or the error of an unreadable text.
    pub fn parse(text: &str) -> Result<PendingContext, serde_json::Error> {
        serde_json::from_str(text).map(PendingContext)
    }

    /// `text` parsed; `null` when it is unreadable.
    pub fn lossy(text: &str) -> PendingContext {
        PendingContext::parse(text).unwrap_or_default()
    }

    /// The version of an entry as the person is shown it (Issues 2387, 2390): the first 16 hex
    /// digits of the SHA-256 of its `question` and of this context without the fields of
    /// [`PendingContext::NOT_IN_VERSION`]. So it changes with the question, its background, its
    /// plain words, what yes and no lead to and what a yes grants, and a field added later counts
    /// until it is listed there.
    pub fn version(&self, question: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut shown = self.0.clone();
        if let Value::Object(fields) = &mut shown {
            fields.retain(|name, _| !Self::NOT_IN_VERSION.contains(&name.as_str()));
        }
        let digest = Sha256::digest(serde_json::json!([question, shown]).to_string().as_bytes());
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    /// The fields that [`PendingContext::version`] leaves out: what makiba notes on an entry
    /// beside its question (who may answer it, its answers, when it was written, how it left the
    /// list, what later starts found), none of which the person decides from; and `after_prs`, what
    /// a hand merge waited for, of which the person is shown what is still open now. `gate_event` is
    /// not here: a merge entry shows the reading of the event it names.
    pub const NOT_IN_VERSION: &'static [&'static str] = &[
        "after_prs",
        "answer_message",
        "answers",
        "approved_on",
        "decided_by",
        "done",
        "done_at",
        "found_later",
        "kept",
        "lines_at",
        "owner",
        "set_aside",
        "withdrawn_by",
    ];

    /// A context already read as JSON.
    pub fn of(value: Value) -> PendingContext {
        PendingContext(value)
    }

    /// The whole context, for a reader that compares or keeps it as it is.
    pub fn value(&self) -> &Value {
        &self.0
    }

    fn str(&self, field: &str) -> Option<&str> {
        self.0[field].as_str()
    }

    fn list(&self, field: &str) -> Option<Vec<String>> {
        self.0[field]
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(String::from))
            .collect()
    }

    /// One of the five parts of a question's context (`door::CONTEXT_PARTS`): `background`,
    /// `if_yes`, `if_no`, `recommend`, `why`. `None` for another name.
    pub fn part(&self, part: &str) -> Option<&str> {
        match part {
            "background" | "if_yes" | "if_no" | "recommend" | "why" => self.str(part),
            _ => None,
        }
    }

    /// The plain words (Issue 1529), each of `PLAIN_PARTS`, and `tests`, the existing tests a yes
    /// lets the design edit (`edits_tests`): a view that shows the plain words in place of the
    /// question still names them (Issue 843). `None` unless every part is a text. `background`
    /// (Issue 2148) is there only where the words hold one.
    pub fn plain(&self) -> Option<Value> {
        let stored = &self.0["plain"];
        let mut out = serde_json::Map::new();
        for part in PLAIN_PARTS {
            out.insert(part.into(), stored[part].as_str()?.into());
        }
        if let Some(background) = stored["background"].as_str() {
            out.insert("background".into(), background.into());
        }
        let tests = self.list("edits_tests").unwrap_or_default();
        out.insert("tests".into(), tests.into());
        Some(Value::Object(out))
    }

    /// The language the plain words were written in (Issue 2122); `None` for words recorded
    /// without one, and for an entry with none.
    pub fn plain_language(&self) -> Option<&str> {
        self.0["plain"]["language"].as_str()
    }

    /// What the views need to word, in the person's language, a question `makibad` or `makiba up`
    /// wrote itself (Issue 1533): `fixed`, the case of its words (`own.<case>.<part>` of the
    /// wording files) and what fills them (`n`, `pr`, `id`, the entry's own id, which the context
    /// does not hold, `path` and `project` of a read-path question, and `task`, `name` and `size`
    /// of a transfer); `tests`, the existing tests a yes lets in; and `shown`, the other lines a
    /// yes is about, which stay in view. `None` for any other entry, and for one that lacks what
    /// its words need: it is shown as it was asked. `pending add` and `pending escalate` write
    /// neither `by` nor `key`, so an agent's question is never one, but for one that accepts a
    /// known limit (Issue 2491), whose words are makibad's alone.
    pub fn own(&self, id: i64, kind: &str, question: &str) -> Option<Value> {
        if kind == "merge" {
            return self.own_merge(id);
        }
        if kind == "question"
            && let Some(l) = self.accepts_limit()
        {
            let head = l["head"].as_str()?;
            let mut shown = vec![l["finding"].as_str()?, head];
            // Issue 1835: every finding the yes accepts, whole.
            let findings = l["findings"].as_array();
            shown.extend(findings.into_iter().flatten().filter_map(Value::as_str));
            let case = match findings {
                Some(_) => "landed_limit_findings",
                None => "landed_limit",
            };
            return Some(serde_json::json!({
                "fixed": {"case": case, "task": l["task"].as_str()?,
                          "head": &head[..7], "n": null, "pr": null, "id": id},
                "tests": [],
                "shown": shown,
            }));
        }
        let case = match self.str("by")? {
            crate::daemon::door::UP_BY => match self.str("subject")? {
                "up" => "up",
                "approval_key" => "up_key",
                _ => return None,
            },
            "makibad" => self.stop_case(question)?,
            // Issue 2176: a step for the person's own shell, which the secretary recorded.
            BY_SHELL => "shell_step",
            _ => return None,
        };
        let n = match case {
            "ended" | "spent_tasks" | "spent_hours" | "pause_gate" | "pause_launch" | "idle" => {
                Some(self.0["range_id"].as_i64()?)
            }
            "ahead" => Some(self.0["ahead_issue"].as_i64()?),
            "spent_waits" => Some(self.0["waits_issue"].as_i64()?),
            "request_start" | "request_start_unknown" => {
                Some(self.request_start()?["issue"].as_i64()?)
            }
            _ => None,
        };
        let pr = match case {
            "fixes" | "gate_read" | "gate" | "gate_unread" | "gate_pass" | "gate_pass_asks"
            | "language" | "tests" | "test_files" => Some(self.str("pr")?),
            _ => None,
        };
        let tests = match case {
            "tests" => self.list("tests").filter(|t| !t.is_empty())?,
            "test_files" => self.list("tests").unwrap_or_default(),
            _ => Vec::new(),
        };
        let shown = match case {
            "test_files" => self.list("helpers")?,
            // The approval is of the question word for word, and a refused step is in it.
            // Issue 1665: the gate's reason is in the question, and the card says it in place.
            "gate"
            | "gate_unread"
            | "gate_pass"
            | "gate_pass_asks"
            | "language"
            | "auto"
            | "auto_again"
            | "auto_secretary"
            | "auto_secretary_again" => question.lines().map(String::from).collect(),
            // Issue 2138: what changed, which the question does not name.
            "tracked_write" => vec![self.str("why")?.to_string()],
            // Issue 2399: the open Issues of the project by reason.
            "starved" => vec![self.str("counts")?.to_string()],
            // Issue 2424: the command and the last lines of its output.
            "deps_fetch" => std::iter::once(self.str("command")?.to_string())
                .chain(
                    self.str("output")
                        .unwrap_or_default()
                        .lines()
                        .rev()
                        .take(5)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .map(String::from),
                )
                .collect(),
            // Issue 2185: every file the yes lets through, and the secretary's reason.
            "admit" => {
                let a = self.admit()?;
                crate::daemon::admit::shown(a["files"].as_array()?, a["reason"].as_str()?)
            }
            // Issue 2402: the head in full, what the local judgement found there, and the
            // commits that go.
            "push_gate" => {
                let g = self.push_gate()?;
                let mut lines = vec![
                    g["head"].as_str()?.to_string(),
                    crate::daemon::push_gate::evidence_words(&g["evidence"]),
                ];
                for c in g["commits"].as_array()? {
                    lines.push(format!("- {}", c.as_str()?));
                }
                lines
            }
            // Issue 2479: the test commit in full, and what the local judgement found there.
            "local_proof" => {
                let p = self.local_proof()?;
                vec![
                    p["test_commit"].as_str()?.to_string(),
                    crate::daemon::push_gate::evidence_words(&p["evidence"]),
                ]
            }
            // Issue 2908: the Issue, and everything the yes covers.
            "request_start" | "request_start_unknown" => {
                crate::daemon::request_start::shown(self.request_start()?)
            }
            _ => Vec::new(),
        };
        let mut fixed = serde_json::json!({"case": case, "n": n, "pr": pr, "id": id});
        if case == "read_path" {
            fixed["path"] = self.str("read_path")?.into();
            fixed["project"] = self.str("project")?.into();
        }
        if matches!(
            case,
            "starved" | "deps_fetch" | "deps_unscanned" | "request_start" | "request_start_unknown"
        ) {
            fixed["project"] = self.str("project")?.into();
        }
        // Issue 2933: since when, and the Issues by the class of what holds them, which the reader
        // words in its own language.
        if case == "idle" {
            let idle = &self.0["idle"];
            fixed["project"] = self.str("project")?.into();
            fixed["since"] = idle["since"].as_str()?.into();
            fixed["reasons"] = idle["reasons"].as_array()?.clone().into();
        }
        // Issue 2139: what a transfer copies, and to which task.
        if matches!(case, "transfer" | "transfer_push") {
            let t = self.transfer()?;
            fixed["task"] = serde_json::json!(t["task"].as_str()?);
            fixed["name"] = serde_json::json!(t["name"].as_str()?);
            fixed["size"] = serde_json::json!(t["size"].as_u64()?);
        }
        // Issue 2185: whose files, and how many.
        if case == "admit" {
            let a = self.admit()?;
            fixed["task"] = serde_json::json!(a["task"].as_str()?);
            fixed["n"] = serde_json::json!(a["files"].as_array()?.len());
        }
        // Issue 2496: the task that waits for the Issue.
        if case == "spent_waits" {
            fixed["task"] = serde_json::json!(self.str("waits_task")?);
        }
        // Issue 2402: whose head; the head itself is the first shown line.
        if case == "push_gate" {
            fixed["task"] = serde_json::json!(self.push_gate()?["task"].as_str()?);
        }
        // Issue 2479: whose test commit; the commit itself is the first shown line.
        if case == "local_proof" {
            fixed["task"] = serde_json::json!(self.local_proof()?["task"].as_str()?);
        }
        // Issue 2176: the parts the command is built from again (`shell_step::line_of`).
        if case == "shell_step" {
            let s = self.shell()?;
            crate::daemon::shell_step::line_of(s)?;
            for part in [
                "step", "key", "project", "value", "how", "after", "task", "version", "repo",
            ] {
                fixed[part] = s[part].clone();
            }
            // Why the person runs it, in the secretary's words (the conversation language).
            fixed["why"] = self.str("why")?.into();
        }
        Some(serde_json::json!({
            "fixed": fixed,
            "tests": tests,
            "shown": shown,
        }))
    }

    /// `own` of a merge entry (Issue 1552): a hand-merge request, which is never read as a merge
    /// to approve, or a merge the door printed a text for, `merge_sign` when it asks the person to
    /// sign an approval. Its `pr` is `owner/name#number`; `shown` is filled by the reader, from
    /// what the entry's `merge` object holds.
    fn own_merge(&self, id: i64) -> Option<Value> {
        let pr = format!("{}#{}", self.repo()?, self.pr()?);
        let case = if self.hand() {
            match self.cause()? {
                // Issue 2865: one the person may pass instead, where their approval follows.
                "no_test" | "protected_path" | "approved_changed" if self.pass_asks() => {
                    "hand_pass_asks"
                }
                "no_test" | "tests_edited" | "protected_path" | "approved_changed" => "hand",
                "told" => self.reason().map(|_| "hand")?,
                _ => return None,
            }
        } else {
            self.text()?;
            // Issue 2395: under `limits` makibad checks the signature itself.
            match self.approval() {
                Some(_) if self.0["limits"] == true => "merge_sign_limits",
                Some(_) => "merge_sign",
                None => "merge",
            }
        };
        Some(serde_json::json!({
            "fixed": {"case": case, "n": null, "pr": pr, "id": id},
            "tests": [],
            "shown": [],
        }))
    }

    /// Issue 2865: whether the entry carries a case the person may pass, and the merge request
    /// after that pass waits for their approval, unless one they gave before covers it.
    fn pass_asks(&self) -> bool {
        self.pass().is_some() && self.0["approval_follows"] == true
    }

    /// The case of a stop `makibad` wrote (`belt::stop`), from its line and what its writer keeps.
    fn stop_case(&self, question: &str) -> Option<&'static str> {
        use crate::daemon::auto_refused::LINE as AUTO;
        let key = self.str("key").unwrap_or_default();
        Some(match self.str("stop_line")? {
            "ended" => "ended",
            "budget" if key.starts_with("fixes:") => "fixes",
            "budget" if key.starts_with("budget_tasks:") => "spent_tasks",
            "budget" if key.starts_with("budget_hours:") => "spent_hours",
            // Issue 2496: an Issue a spent budget keeps out, which a task of the range waits for.
            "budget" if key.starts_with("budget_waits:") => "spent_waits",
            // Issue 1665: why makibad paused, which only the question keeps.
            "pause" if question.contains(PAUSED_BY_REFUSALS) => "pause_gate",
            "pause" if question.contains(PAUSED_BY_LAUNCHES) => "pause_launch",
            "gate" if self.0["unavailable"] == true => "gate_read",
            "gate" if key.starts_with("language:") => "language",
            "gate" if self.pass_asks() => "gate_pass_asks",
            "gate" if self.pass().is_some() => "gate_pass",
            // Issue 2906: refused before the gate read the pull request, which the question says.
            "gate" if key.starts_with("gate:") && question.contains(GATE_UNREAD) => "gate_unread",
            "gate" if key.starts_with("gate:") => "gate",
            "tests" if self.list("helpers").is_some_and(|h| !h.is_empty()) => "test_files",
            "tests" => "tests",
            "decision" if self.0["ahead_issue"].is_i64() => "ahead",
            // Issue 2139: a file the secretary asks makibad to copy into a run's kept folder.
            // Issue 2187: one whose blob the entry keeps, which the push then sends; an entry
            // asked before the blob was kept says only that the file is copied.
            "transfer"
                if self.transfer().is_some_and(|t| {
                    t["blob"]
                        .as_str()
                        .is_some_and(|b| b.len() == 40 && b.bytes().all(|c| c.is_ascii_hexdigit()))
                }) =>
            {
                "transfer_push"
            }
            "transfer" => "transfer",
            // Issue 2185: files the push refused, which the secretary asks to let through.
            "admit" => "admit",
            // Issue 2402: a head that waits for the person's yes under repository_mode limits.
            crate::daemon::push_gate::LINE => "push_gate",
            // Issue 2479: a test commit the local judgement could not prove under limits.
            crate::daemon::push_gate::PROOF => "local_proof",
            // Issue 1586: of the secretary, which has no task to hold or end.
            AUTO if self.str("subject") == Some("secretary") && self.0["again"] == true => {
                "auto_secretary_again"
            }
            AUTO if self.str("subject") == Some("secretary") => "auto_secretary",
            AUTO if self.0["again"] == true => "auto_again",
            AUTO => "auto",
            // Issue 2138: the stops of a task with a range and with none.
            crate::daemon::read_extend::LINE => "read_path",
            crate::daemon::tracked_files::LINE => "tracked_write",
            // Issue 2399: a project with nothing to start and no run open.
            "starved_project" => "starved",
            // Issue 2933: a range that starts nothing while nothing of it runs.
            "idle" => "idle",
            // Issue 2424: a failed dependency fetch, and a landing not scanned yet.
            crate::daemon::deps_fetch::LINE if self.str("reason") == Some("unscanned") => {
                "deps_unscanned"
            }
            crate::daemon::deps_fetch::LINE => "deps_fetch",
            // Issue 2908: a direct start of work that came from a request, or may have.
            crate::daemon::request_start::LINE => {
                match self.request_start()?["requests"].as_array()?.is_empty() {
                    true => "request_start_unknown",
                    false => "request_start",
                }
            }
            _ => return None,
        })
    }

    /// The recommendation as an answer, as `pending add` stored it (Issue 257 for a range's stop,
    /// Issue 1416 for every entry): `yes`, `no` or `none`; `None` when not set or another value.
    pub fn recommend_answer(&self) -> Option<&str> {
        self.str("recommend_answer")
            .filter(|a| ["yes", "no", "none"].contains(a))
    }

    /// The reason the secretary gave when it set the entry aside (Issue 1637).
    pub fn set_aside(&self) -> Option<&str> {
        self.str("set_aside")
    }

    /// The hold (its `merge_held` event) whose question for the person this entry is (Issue 1754).
    pub fn hold(&self) -> Option<i64> {
        self.0["hold"].as_i64()
    }

    /// Whether a merge entry asks the person to merge the pull request by hand (Issue 1447).
    pub fn hand(&self) -> bool {
        self.0["hand"] == true
    }

    /// Why the person must merge it: the cause of a hand-merge request.
    pub fn cause(&self) -> Option<&str> {
        self.str("cause")
    }

    /// The pull requests a hand-merge request waited for when the gate wrote it (Issue 1574).
    pub fn after_prs(&self) -> Vec<i64> {
        self.0["after_prs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect()
    }

    /// The refusal of an answer to, or an approval of, the hand-merge request `id`.
    pub fn hand_refusal(&self, id: i64) -> String {
        format!(
            "pending entry {id} asks you to merge {}#{} yourself on GitHub; it has no answer",
            self.repo().unwrap_or_default(),
            self.pr_text()
        )
    }

    /// A merge entry's repository (`owner/name`).
    pub fn repo(&self) -> Option<&str> {
        self.str("repo")
    }

    /// The pull request's number of a merge entry.
    pub fn pr(&self) -> Option<i64> {
        self.0["pr"].as_i64()
    }

    /// The pull request's number as a notice writes it: the JSON it holds as it is (`null` when
    /// the entry holds none).
    pub fn pr_text(&self) -> String {
        self.0["pr"].to_string()
    }

    /// The head a merge entry or a `tests` stop names.
    pub fn head(&self) -> Option<&str> {
        self.str("head")
    }

    /// A merge entry's merge method.
    pub fn method(&self) -> Option<&str> {
        self.str("method")
    }

    /// Who asked for a merge entry.
    pub fn requested_by(&self) -> Option<&str> {
        self.str("requested_by")
    }

    /// The text of a merge entry that `makiba merge approve` prints.
    pub fn text(&self) -> Option<&str> {
        self.str("text")
    }

    /// The SHA-256 of a merge entry's `text`.
    pub fn text_sum(&self) -> Option<&str> {
        self.str("text_sum")
    }

    /// The gate's reason a merge entry shows (its text's `Gate:` line).
    pub fn reason(&self) -> Option<&str> {
        self.str("reason")
    }

    /// The acceptance approval text a merge entry asks the person to sign.
    pub fn approval(&self) -> Option<&str> {
        self.str("approval")
    }

    /// The approval field as the entry holds it, of whatever type (`null` when absent), for a
    /// reader that compares it with a new reading.
    pub fn approval_raw(&self) -> &Value {
        &self.0["approval"]
    }

    /// The gate's warnings a merge entry showed; a warning that is not a string is left out.
    pub fn warnings(&self) -> Vec<String> {
        self.0["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect()
    }

    /// The parts each of a merge entry's `warnings` was made of, in their order (Issue 1603,
    /// `crate::warning_words`); `None` for an entry that keeps none.
    pub fn warning_parts(&self) -> Option<&Value> {
        self.0.get("warning_parts").filter(|v| v.is_array())
    }

    /// The test files a `tests` stop names; `None` unless every one is a string.
    pub fn tests(&self) -> Option<Vec<String>> {
        self.list("tests")
    }

    /// The helper files a `tests` stop names; `None` unless every one is a string.
    pub fn helpers(&self) -> Option<Vec<String>> {
        self.list("helpers")
    }

    /// The case a stop lets `makiba pass` past (Issue 948, `crate::stop_pass`); `None` when the
    /// entry holds no object there.
    pub fn pass(&self) -> Option<&Value> {
        self.0.get("pass").filter(|v| v.is_object())
    }

    /// `stop_line`, `range_id` or `to` as `makiba status` prints them: a string or a number, else
    /// `None`. `None` for another name.
    pub fn shown(&self, field: &str) -> Option<&Value> {
        match field {
            "stop_line" | "range_id" | "to" => match &self.0[field] {
                v @ (Value::String(_) | Value::Number(_)) => Some(v),
                _ => None,
            },
            _ => None,
        }
    }
}

/// A `context_json` column read as [`PendingContext::lossy`] reads it; a NULL reads as `null`.
impl FromSql for PendingContext {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Null => Ok(PendingContext::default()),
            other => Ok(PendingContext::lossy(other.as_str()?)),
        }
    }
}
