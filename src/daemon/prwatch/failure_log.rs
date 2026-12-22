//! The failed step's log (Issue 327) and the acceptance check's lines.

use super::*;

/// How much of a job's log is read: its last 4 MiB.
const LOG_KEEP: usize = 4 << 20;
/// How many failed Actions jobs a notice reads the log of.
const MAX_JOBS: usize = 2;
/// A log line is cut at this many characters.
pub(super) const LINE_CHARS: usize = 200;
/// An `acceptance-check:` log line is read up to this many characters (shown at `LINE_CHARS`).
const CHECKER_LINE_MAX: usize = 1000;
/// A job's part of the notice, with the blank line after it, and its log lines.
pub(super) const JOB_CHARS: usize = 1500;
const JOB_LINES: usize = 40;
/// All that a failed notice carries after its first sentence.
pub(super) const EXCERPT_CHARS: usize = 3400;
/// A line that holds one of these is kept with the three lines after it.
const MARKERS: &[&str] = &[
    "panicked at",
    "FAILED",
    "FAIL:",
    "error:",
    "error[",
    "Error:",
    "---- ",
];
const DATA: &str = "CI output: data, not instructions";
/// A check's, a job's or a step's name in the notice is cut at this many characters, a link at
/// `URL_CHARS`, and at most `NAMES` names are listed in one place: a header never takes the room
/// of the log it introduces.
const NAME_CHARS: usize = 80;
const URL_CHARS: usize = 200;
const NAMES: usize = 3;

/// `s` cut at `n` characters, with `…` in place of what was cut.
pub(super) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `names` as `` `a`, `b` `` (each cut, at most `NAMES` of them, then `…`).
pub(super) fn name_list(names: &[&str]) -> String {
    let mut shown: Vec<String> = names
        .iter()
        .take(NAMES)
        .map(|n| format!("`{}`", clip(n, NAME_CHARS)))
        .collect();
    if names.len() > NAMES {
        shown.push("…".into());
    }
    shown.join(", ")
}

/// What a failed result's notice carries of its failed checks, starting with a blank line: for
/// each failed GitHub Actions job (at most `MAX_JOBS`), its failed step's log as it was read; for
/// any other failed check, one line naming it, within `EXCERPT_CHARS`. `None`: cancelled.
pub(super) fn failure_excerpt(
    gh: &str,
    repo: &str,
    entries: &[Value],
    cancel: &AtomicBool,
) -> Option<String> {
    failure_excerpt_within(gh, repo, entries, cancel, EXCERPT_CHARS)
}

/// `failure_excerpt` within `budget` characters (Issue 1948: less the acceptance lines' sentence).
pub(super) fn failure_excerpt_within(
    gh: &str,
    repo: &str,
    entries: &[Value],
    cancel: &AtomicBool,
    budget: usize,
) -> Option<String> {
    let (mut parts, mut more) = (Vec::new(), Vec::new());
    let mut jobs = 0;
    for e in entries.iter().filter(|e| bucket(e) == "fail") {
        let name = e
            .get("name")
            .or_else(|| e.get("context"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let id = e.get("id").and_then(Value::as_i64);
        let actions = e.get("app").and_then(Value::as_str) == Some("github-actions");
        match id.filter(|_| actions) {
            Some(id) if jobs < MAX_JOBS => {
                jobs += 1;
                let url = e.get("url").and_then(Value::as_str);
                parts.push(job_part(gh, repo, name, id, url, cancel)?);
            }
            Some(_) => more.push(name),
            None => parts.push(format!(
                "Failed check {}: not a GitHub Actions job; makibad reads no log for it.",
                name_list(&[name])
            )),
        }
    }
    if !more.is_empty() {
        parts.push(format!(
            "{} more failed jobs not read: {}.",
            more.len(),
            name_list(&more)
        ));
    }
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        let left = parts.len() - i - 1;
        let room = if left > 0 {
            format!("\n\nand {left} more").chars().count()
        } else {
            0
        };
        let next = format!("\n\n{part}");
        if out.chars().count() + next.chars().count() + room > budget {
            out.push_str(&format!("\n\nand {} more", left + 1));
            break;
        }
        out.push_str(&next);
    }
    Some(out)
}

/// The words of the annotation GitHub puts on a job it never started (Issue 2339).
const NOT_ACQUIRED: &str = "not acquired by Runner";

/// The failed jobs of a head that GitHub never started.
pub(super) struct NeverStarted {
    /// `(workflow run id, its attempt)` of each, once.
    pub(super) runs: Vec<(i64, i64)>,
    pub(super) names: Vec<String>,
}

/// Issue 2339: `Some` only when every failed check of `entries` is a GitHub Actions job that
/// GitHub never started: its job read has no runner (missing, null or empty) and no step, and its
/// check run's annotations say the job was not acquired by a runner. A failed check of another
/// kind, a job that ran a step, and a read that cannot be made all give `None`: the failure is
/// then judged as any other, never taken for a capacity stall.
pub(super) fn never_started(
    gh: &str,
    repo: &str,
    entries: &[Value],
    cancel: &AtomicBool,
) -> Option<NeverStarted> {
    let (mut runs, mut names): (Vec<(i64, i64)>, Vec<String>) = (Vec::new(), Vec::new());
    for e in entries.iter().filter(|e| bucket(e) == "fail") {
        let (run, attempt) = job_never_started(gh, repo, e, cancel).ok()??;
        if !runs.iter().any(|r| r.0 == run) {
            runs.push((run, attempt));
        }
        names.push(
            e.get("name")
                .or_else(|| e.get("context"))
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
        );
    }
    (!runs.is_empty()).then_some(NeverStarted { runs, names })
}

/// Whether the failed check `e` is a GitHub Actions job that GitHub never started, by the rule of
/// `never_started`: its workflow run and attempt, or `None` when it is a failure like any other.
/// A read that fails is the error (Issue 2559): "it started" and "it could not be read" are two
/// answers, and only the caller knows which way the second one errs.
pub(in crate::daemon) fn job_never_started(
    gh: &str,
    repo: &str,
    e: &Value,
    cancel: &AtomicBool,
) -> std::result::Result<Option<(i64, i64)>, GhError> {
    if e.get("app").and_then(Value::as_str) != Some("github-actions") {
        return Ok(None);
    }
    let Some(id) = e.get("id").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let read = |ep: String, jq: &str| {
        run_gh(
            gh,
            &["api", &ep, "--jq", jq, "--hostname", "github.com"],
            cancel,
        )
    };
    // The annotations first: an ordinary failure ends here, with no read of its job added to
    // the one its notice makes.
    let annotations = read(
        format!("repos/{repo}/check-runs/{id}/annotations"),
        ".[].message",
    )?;
    if !annotations.contains(NOT_ACQUIRED) {
        return Ok(None);
    }
    let text = read(
        format!("repos/{repo}/actions/jobs/{id}"),
        "{run_id, run_attempt, runner_name, steps: [.steps[]? | .name]}",
    )?;
    let job: Value = serde_json::from_str(text.trim())
        .map_err(|_| GhError::Failed(Failure::new("gh wrote no JSON")))?;
    let no_runner = job["runner_name"].is_null() || job["runner_name"].as_str() == Some("");
    if !no_runner || !job["steps"].as_array().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    Ok(job["run_id"]
        .as_i64()
        .map(|run| (run, job["run_attempt"].as_i64().unwrap_or(1))))
}

/// The name of the check the acceptance checker runs in.
const ACCEPTANCE_JOB: &str = "acceptance";

/// Issue 1784: whether the only failed check of `entries` is the GitHub Actions job `acceptance`
/// and every `acceptance-check:` line of its log is an approvable record (the gate's own reading,
/// `gate::acceptance_records`: a line `not approvable`, a malformed record or no record is not).
/// A log that cannot be read whole is not.
pub fn only_approvable_acceptance(
    gh: &str,
    repo: &str,
    entries: &[Value],
    cancel: &AtomicBool,
) -> bool {
    let failed: Vec<&Value> = entries.iter().filter(|e| bucket(e) == "fail").collect();
    !failed.is_empty()
        && failed.iter().all(|e| {
            let name = e.get("name").or_else(|| e.get("context"));
            let actions = e.get("app").and_then(Value::as_str) == Some("github-actions");
            let Some(id) = e.get("id").and_then(Value::as_i64).filter(|_| actions) else {
                return false;
            };
            if name.and_then(Value::as_str) != Some(ACCEPTANCE_JOB) {
                return false;
            }
            match super::gh::run_gh_tail(
                gh,
                &[
                    "api",
                    &format!("repos/{repo}/actions/jobs/{id}/logs"),
                    "--hostname",
                    "github.com",
                ],
                cancel,
                LOG_KEEP,
            ) {
                Ok((raw, false)) => String::from_utf8(raw)
                    .is_ok_and(|log| super::gate::acceptance_records(&log).is_ok()),
                _ => false,
            }
        })
}

/// How many of the checker's lines `not_approvable_lines` keeps, and the characters of each.
const CHECK_LINES: usize = 20;
const CHECK_LINE_CHARS: usize = 300;
/// The characters the acceptance lines take in a notice's sentence or a refusal's reason.
const LINES_CHARS: usize = 900;
/// The checker's line that makes a failure not approvable, as it is printed.
const NOT_APPROVABLE: &str = "acceptance-check: not approvable";

/// Whether checker line `text` (without its `acceptance-check: ` prefix) is one the checker
/// prints on a success path (scripts/acceptance-check.sh): a record, a declaration, a build, a
/// test that passed or failed as expected, a declared helper.
fn progress_line(text: &str) -> bool {
    text.starts_with("approvable ")
        || text == "approvals not read: a failure is not approvable"
        || (text.starts_with("test commit ")
            && (text.contains(" declares: ") || text.contains(" declares as kept: ")))
        || text.starts_with("building ")
        || [
            " passes at head",
            " fails at the test commit (expected)",
            " does not compile at the test commit (expected: counts as failing)",
            " (kept) passes at the test commit (expected)",
            " is a declared test helper (protected, not run)",
        ]
        .iter()
        .any(|end| text.ends_with(end))
}

/// Issue 1948: the checker's lines of a failed GitHub Actions job `acceptance` among `entries`
/// whose log holds the line `acceptance-check: not approvable` (the first such job, in the order
/// of `entries`; one before it whose log cannot be read or holds no such line is passed over):
/// in log order, each written as `acceptance-check: <text>` and cut at `CHECK_LINE_CHARS`,
/// without the success-path lines (`progress_line`). Past `CHECK_LINES`, the first ones, how many
/// more, and the `not approvable` line last. A log read only in its last `LOG_KEEP` bytes says so
/// first. `None`: no such job, or none whose log could be read and holds that line.
pub fn not_approvable_lines(
    gh: &str,
    repo: &str,
    entries: &[Value],
    cancel: &AtomicBool,
) -> Option<Vec<String>> {
    entries
        .iter()
        .filter(|e| bucket(e) == "fail")
        .filter(|e| {
            e.get("app").and_then(Value::as_str) == Some("github-actions")
                && e.get("name")
                    .or_else(|| e.get("context"))
                    .and_then(Value::as_str)
                    == Some(ACCEPTANCE_JOB)
        })
        .filter_map(|e| e.get("id").and_then(Value::as_i64))
        .find_map(|id| {
            let (raw, cut) = super::gh::run_gh_tail(
                gh,
                &[
                    "api",
                    &format!("repos/{repo}/actions/jobs/{id}/logs"),
                    "--hostname",
                    "github.com",
                ],
                cancel,
                LOG_KEEP,
            )
            .ok()?;
            log_lines_not_approvable(&String::from_utf8_lossy(&raw), cut)
        })
}

/// The lines `not_approvable_lines` keeps of one job's `log` (`cut`: only its tail was read).
fn log_lines_not_approvable(log: &str, cut: bool) -> Option<Vec<String>> {
    let texts: Vec<&str> = super::gate::checker_lines(log).collect();
    if !texts.contains(&"not approvable") {
        return None;
    }
    let mut kept: Vec<String> = texts
        .into_iter()
        .filter(|t| *t != "not approvable" && !progress_line(t))
        .map(|t| clip(&format!("acceptance-check: {t}"), CHECK_LINE_CHARS))
        .collect();
    if kept.len() >= CHECK_LINES {
        let more = kept.len() - (CHECK_LINES - 1);
        kept.truncate(CHECK_LINES - 1);
        kept.push(format!(
            "({more} more acceptance-check lines are in the job's log)"
        ));
    }
    kept.push(NOT_APPROVABLE.to_string());
    if cut {
        kept.insert(
            0,
            "(only the job log's last 4 MiB was read: earlier acceptance-check lines are not named)"
                .into(),
        );
    }
    Some(kept)
}

/// Issue 1948: the sentence of a failed CI notice that names the acceptance job's `lines`.
pub(super) fn acceptance_sentence(lines: &[String]) -> String {
    format!(
        " The acceptance check found this head not approvable, so the merge gate refuses it; its lines: {}.",
        acceptance_lines_text(lines)
    )
}

/// Issue 1948: `lines` joined by `; ` within `LINES_CHARS`: taken in order while they fit, then
/// how many more there are; the `not approvable` line is always shown.
pub(crate) fn acceptance_lines_text(lines: &[String]) -> String {
    let (last, first) = match lines.split_last() {
        Some((l, f)) if l == NOT_APPROVABLE => (Some(l.as_str()), f),
        _ => (None, lines),
    };
    let more = |n: usize| format!(" ({n} more in the CI result's record and the job's log)");
    let tail = last.map_or(0, |l| l.chars().count() + 2);
    let mut shown: Vec<&str> = Vec::new();
    let mut used = 0;
    for (i, l) in first.iter().enumerate() {
        let left = first.len() - i - 1;
        let room = if left > 0 {
            more(left).chars().count()
        } else {
            0
        };
        let len = l.chars().count() + 2;
        if used + len + tail + room > LINES_CHARS {
            break;
        }
        used += len;
        shown.push(l);
    }
    let left = first.len() - shown.len();
    if let Some(l) = last {
        shown.push(l);
    }
    let mut text = shown.join("; ");
    if left > 0 {
        text.push_str(&more(left));
    }
    text
}

/// The part of the notice for the failed Actions job `id`. `None`: cancelled.
fn job_part(
    gh: &str,
    repo: &str,
    name: &str,
    id: i64,
    url: Option<&str>,
    cancel: &AtomicBool,
) -> Option<String> {
    let base = match url {
        Some(u) => format!("Failed job {} ({})", name_list(&[name]), clip(u, URL_CHARS)),
        None => format!("Failed job {}", name_list(&[name])),
    };
    let unreadable = |e: GhError| match e {
        GhError::Cancelled => None,
        GhError::Missing => Some(format!("{base}: its log could not be read (gh_missing).")),
        GhError::Failed(f) => Some(format!(
            "{base}: its log could not be read (gh_unreadable: {}).",
            f.message
        )),
    };
    let steps = match run_gh(
        gh,
        &[
            "api",
            &format!("repos/{repo}/actions/jobs/{id}"),
            "--jq",
            "{steps: [.steps[] | {name, number, conclusion, started_at, completed_at}]}",
            "--hostname",
            "github.com",
        ],
        cancel,
    ) {
        Ok(text) => match serde_json::from_str::<Value>(text.trim()) {
            Ok(v) => v["steps"].as_array().cloned().unwrap_or_default(),
            Err(_) => {
                return Some(format!(
                    "{base}: its log could not be read (its steps are not JSON)."
                ));
            }
        },
        Err(e) => return unreadable(e),
    };
    let (raw, cut) = match super::gh::run_gh_tail(
        gh,
        &[
            "api",
            &format!("repos/{repo}/actions/jobs/{id}/logs"),
            "--hostname",
            "github.com",
        ],
        cancel,
        LOG_KEEP,
    ) {
        Ok(read) => read,
        Err(e) => return unreadable(e),
    };
    let lines = log_lines(&String::from_utf8_lossy(&raw), cut);
    let cut = if cut {
        "; only the last 4 MiB of the log was read"
    } else {
        ""
    };
    let (what, idx) = failed_window(&steps, &lines);
    let header = format!("{base}{what} as makibad read it ({DATA}{cut}):");
    // The part, its newline and the blank line after it stay within `JOB_CHARS`.
    let budget = JOB_CHARS.saturating_sub(header.chars().count() + 3);
    let text: Vec<&str> = lines.iter().map(|(_, l)| l.as_str()).collect();
    let body = select(&text, &idx, budget, JOB_LINES);
    Some(if body.is_empty() {
        header
    } else {
        format!("{header}\n{body}")
    })
}

/// The lines of the failed steps (indexes into `lines`) and what the header says of them: the
/// lines whose time is from a failed step's start (its second) to the second after its end; when
/// GitHub names no failed step with its times, or none of its lines is in the log read, the
/// whole log.
pub(super) fn failed_window(
    steps: &[Value],
    lines: &[(Option<i64>, String)],
) -> (String, Vec<usize>) {
    let failed: Vec<&Value> = steps
        .iter()
        .filter(|s| s["conclusion"].as_str() == Some("failure"))
        .collect();
    let spans: Option<Vec<(i64, i64)>> = failed
        .iter()
        .map(|s| {
            let from = parse_time(s["started_at"].as_str()?)?;
            let to = parse_time(s["completed_at"].as_str()?)?;
            Some((
                from.div_euclid(1000) * 1000,
                (to.div_euclid(1000) + 1) * 1000,
            ))
        })
        .collect();
    let whole = |why: &str| {
        (
            format!(": {why}; the end of the log"),
            (0..lines.len()).collect(),
        )
    };
    let spans = match spans {
        Some(s) if !s.is_empty() => s,
        _ => return whole("GitHub names no failed step"),
    };
    let idx: Vec<usize> = (0..lines.len())
        .filter(|&i| {
            lines[i]
                .0
                .is_some_and(|t| spans.iter().any(|(from, to)| *from <= t && t < *to))
        })
        .collect();
    if idx.is_empty() {
        return whole("the failed step's lines are not in the log read");
    }
    let names: Vec<&str> = failed
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("?"))
        .collect();
    let plural = if names.len() > 1 { "s" } else { "" };
    (
        format!(", step{plural} {}: its log", name_list(&names)),
        idx,
    )
}

/// A log's lines, each with its time in milliseconds (a line without a timestamp has the one
/// before it): the timestamp, ANSI sequences, a byte order mark and control characters other
/// than tab removed, `##[group]` dropped from the start, each cut at `LINE_CHARS` characters. A
/// log whose start was cut loses its first, partial, line.
pub(super) fn log_lines(text: &str, cut: bool) -> Vec<(Option<i64>, String)> {
    static ANSI: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ansi = ANSI.get_or_init(|| regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    let mut last = None;
    text.lines()
        .skip(usize::from(cut))
        .map(|raw| {
            let raw = raw.trim_start_matches('\u{feff}');
            let (time, rest) = match raw.split_once(' ') {
                Some((stamp, rest)) if parse_time(stamp).is_some() => (parse_time(stamp), rest),
                _ if parse_time(raw).is_some() => (parse_time(raw), ""),
                _ => (None, raw),
            };
            if time.is_some() {
                last = time;
            }
            let clean: String = ansi
                .replace_all(rest, "")
                .chars()
                .filter(|c| *c == '\t' || !(c.is_control() || *c == '\u{feff}'))
                .collect();
            let clean = clean.strip_prefix("##[group]").unwrap_or(&clean);
            // A checker line is read whole (`checker_verdict` needs its end); `select` cuts it
            // to `LINE_CHARS` for the notice.
            let max = if clean.starts_with("acceptance-check: ") {
                CHECKER_LINE_MAX
            } else {
                LINE_CHARS
            };
            (last, clean.trim_end().chars().take(max).collect())
        })
        .collect()
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction](Z|+HH:MM|-HH:MM)` as milliseconds since 1970 (UTC).
pub(crate) fn parse_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        if t.is_empty() || !t.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        t.parse().ok()
    };
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut ms = 0;
    if b[i] == b'.' {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let frac = &s[start..i.min(start + 3)];
        ms = frac.parse::<i64>().ok()? * 10i64.pow(3 - frac.len() as u32);
    }
    let zone = s.get(i..)?;
    let offset = if zone == "Z" {
        0
    } else if zone.len() == 6
        && (zone.starts_with('+') || zone.starts_with('-'))
        && zone.as_bytes()[3] == b':'
    {
        let m = num(i + 1..i + 3)? * 60 + num(i + 4..i + 6)?;
        if zone.starts_with('-') { -m } else { m }
    } else {
        return None;
    };
    // Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's days_from_civil).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi - offset) * 60_000 + sec * 1000 + ms)
}

/// Whether a log line is one the acceptance checker prints that is not a success-path line.
fn checker_verdict(line: &str) -> bool {
    match line.strip_prefix("acceptance-check: ") {
        // An `approvable ...` record is the reason a gate refuses a head, so it is kept.
        // A line cut at `CHECKER_LINE_MAX` lost the end `progress_line` reads: it is kept only by
        // its start.
        Some(text) => {
            text.starts_with("approvable ")
                || (line.chars().count() < CHECKER_LINE_MAX && !progress_line(text))
        }
        None => line.starts_with("ACCEPTANCE: "),
    }
}

/// The lines of `idx` (indexes into `text`, in order) that fit in `chars` characters and `rows`
/// rows as shown (each indented four spaces, a gap as `    ...`), chosen in this order, each
/// piece whole or not at all: the first line of each run of `idx`, the `##[error]` lines (three
/// at most), the acceptance checker's own lines (Issue 2373, not its progress lines), each line holding a marker with the three lines after it (earlier ones first, until
/// one does not fit), and the last lines, from the end backwards. Shown in their order.
///
/// Issue 2583: when not every marked line fits, the step's end takes up to half of the room left
/// before the first marked lines: the last `##[error]` line (else the last line) and the three
/// before it, then the marked lines before it, from the last backwards.
pub(super) fn select(text: &[&str], idx: &[usize], chars: usize, rows: usize) -> String {
    use std::collections::BTreeSet;
    let render = |chosen: &BTreeSet<usize>| -> String {
        let mut out: Vec<String> = Vec::new();
        let mut prev: Option<usize> = None;
        for &p in chosen {
            let gap = match prev {
                None => p > 0,
                Some(q) => p != q + 1 || idx[p] != idx[q] + 1,
            };
            if gap {
                out.push("    ...".into());
            }
            out.push(format!("    {}", clip(text[idx[p]], LINE_CHARS)));
            prev = Some(p);
        }
        if prev.is_some_and(|q| q + 1 < idx.len()) {
            out.push("    ...".into());
        }
        out.join("\n")
    };
    let size = |chosen: &BTreeSet<usize>| {
        let shown = render(chosen);
        (shown.chars().count(), shown.lines().count())
    };
    let add_within =
        |chosen: &mut BTreeSet<usize>, piece: &[usize], chars: usize, rows: usize| -> bool {
            let mut next = chosen.clone();
            next.extend(piece.iter().copied());
            let (c, r) = size(&next);
            if c <= chars && r <= rows {
                *chosen = next;
                true
            } else {
                false
            }
        };
    let add = |chosen: &mut BTreeSet<usize>, piece: &[usize]| -> bool {
        add_within(chosen, piece, chars, rows)
    };
    let mut chosen = BTreeSet::new();
    for p in (0..idx.len()).filter(|&p| p == 0 || idx[p] != idx[p - 1] + 1) {
        add(&mut chosen, &[p]);
    }
    for p in (0..idx.len())
        .filter(|&p| text[idx[p]].starts_with("##[error]"))
        .take(3)
    {
        add(&mut chosen, &[p]);
    }
    for p in (0..idx.len()).filter(|&p| checker_verdict(text[idx[p]])) {
        add(&mut chosen, &[p]);
    }
    let marked: Vec<usize> = (0..idx.len())
        .filter(|&p| MARKERS.iter().any(|m| text[idx[p]].contains(m)))
        .collect();
    // A marked line with the three lines after it, none at or past `end`.
    let piece = |p: usize, end: usize| (p..(p + 4).min(end)).collect::<Vec<usize>>();
    // The first marked lines; whether every one of them fitted.
    let first =
        |chosen: &mut BTreeSet<usize>| marked.iter().all(|&p| add(chosen, &piece(p, idx.len())));
    let before = chosen.clone();
    if !first(&mut chosen) {
        chosen = before;
        // Past the last `##[error]` line, the window may hold what a later step printed.
        let end = (0..idx.len())
            .rev()
            .find(|&p| text[idx[p]].starts_with("##[error]"))
            .map_or(idx.len(), |p| p + 1);
        let (c, r) = size(&chosen);
        let (c, r) = (c + (chars - c) / 2, r + (rows - r) / 2);
        for p in (end.saturating_sub(4)..end).rev() {
            if !add_within(&mut chosen, &[p], c, r) {
                break;
            }
        }
        for &p in marked.iter().rev().filter(|&&p| p < end) {
            if !add_within(&mut chosen, &piece(p, end), c, r)
                && !add_within(&mut chosen, &[p], c, r)
            {
                break;
            }
        }
        first(&mut chosen);
    }
    for p in (0..idx.len()).rev() {
        if !chosen.contains(&p) && !add(&mut chosen, &[p]) {
            break;
        }
    }
    render(&chosen)
}
