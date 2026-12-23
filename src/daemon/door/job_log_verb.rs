//! `job_log` (Issue 2763): the secretary reads the log of one GitHub Actions job of a registered
//! project through `makibad`, which runs gh outside the agents' sandbox.
//!
//! - It only reads: its calls of gh are the job and the job's log. Of what the caller gives, only
//!   the job's number stands among gh's arguments; the repository is that of an active project.
//! - A job counts only when GitHub's answer names itself as that job of that repository.
//! - An answer gives a part of the log: the end of the failed step or of the log, the lines from
//!   one on, or those that hold some words. What is cut is said.
//! - The log is text from outside: it stands under `from_github`, without escape sequences and
//!   control characters, and invisible characters are written out.
//! - The log is kept nowhere: each call reads it again. The record of a call holds its arguments
//!   and, of an answer, only numbers; of a refusal, its words: what gh said, or the job's status,
//!   conclusion and end as GitHub names them, never a line of the log or a name.
//! - The door's lock is held during no call of gh.

use super::issue_verb::{DATA, status, target};
use super::*;
use gh::GhError;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

/// The time of all calls of gh of one request: under the 30 s a client waits for the door.
const TIME: Duration = Duration::from_secs(25);
/// The most lines of an answer, and the most characters of them together.
const LINES: usize = 200;
const CHARS: usize = 16_000;
/// A line is shown to this many characters.
const LINE_CHARS: usize = 1_000;
/// The most steps an answer names, and the most characters of a name.
const STEPS: usize = 100;
const NAME_CHARS: usize = 200;

/// What a call asks, read from its arguments.
struct Ask {
    job: i64,
    from: Option<usize>,
    words: Vec<String>,
}

impl Door {
    pub(super) fn job_log(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let verb = Verb::JobLog.as_str();
        let ask = ask(args)?;
        let repo = match target(&w, str_arg(args, "repo")?) {
            Ok(t) => t.repo,
            Err(e) => {
                let r = Err(e);
                let _ = record(&w, actor, verb, args, idem, &r);
                return r;
            }
        };
        drop(w);
        let r = read(&ask, &repo);
        let w = self.writer();
        // The same request may have been recorded while the lock was released.
        if let Some(idem) = idem
            && let Some(first) = replay(&w, actor, idem).map_err(internal)?
        {
            return first;
        }
        let kept = match &r {
            Ok(v) => Ok(numbers(v)),
            Err(_) => self.kept(&w, &r, &repo),
        };
        if !record(&w, actor, verb, args, idem, &kept) && r.is_ok() {
            return Err(internal("the request could not be recorded"));
        }
        r
    }
}

fn ask(args: &Value) -> Result<Ask, DoorError> {
    let given = |name: &str| args.get(name).filter(|v| !v.is_null());
    let positive = |name: &str, what: &str| -> Result<Option<i64>, DoorError> {
        given(name)
            .map(|v| {
                v.as_i64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| usage(format!("{name} is {what}")))
            })
            .transpose()
    };
    const JOB: &str = "the job's number, at the end of its link (.../job/<number>)";
    let job = positive("job", JOB)?.ok_or_else(|| usage(format!("job is missing: {JOB}")))?;
    let from = positive("from", "a line's number, 1 or more")?
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX));
    let words: Vec<String> = match given("words") {
        None => Vec::new(),
        Some(v) => v
            .as_str()
            .map(|s| s.split_whitespace().map(str::to_lowercase).collect())
            .filter(|words: &Vec<String>| !words.is_empty())
            .ok_or_else(|| usage("words is text with at least one word"))?,
    };
    Ok(Ask { job, from, words })
}

/// What the record of an answer keeps: nothing others wrote.
fn numbers(v: &Value) -> Value {
    let mut few = json!({"not_kept":
        "the log's lines and names are not kept: ask again without this idem to read them"});
    for name in [
        "repo",
        "job",
        "lines",
        "start_missing",
        "first",
        "last",
        "next",
        "matches",
    ] {
        if let Some(is) = v.get(name) {
            few[name] = is.clone();
        }
    }
    few
}

// ---- the calls of gh ----------------------------------------------------------------------------

/// The HTTP status of a failed call: as `status` reads it, or gh's line for an answer that is not
/// JSON, `gh: HTTP <status>`, when it is there once.
fn http(e: &GhError) -> Option<u16> {
    status(e).or_else(|| {
        let GhError::Failed(f) = e else { return None };
        if f.stderr.len() >= gh::KEPT_STDERR {
            return None;
        }
        let mut all = f
            .stderr
            .lines()
            .filter_map(|l| l.trim_end().strip_prefix("gh: HTTP ")?.parse::<u16>().ok());
        all.next().filter(|_| all.next().is_none())
    })
}

/// Text others wrote as an answer may show it: no escape sequence or control character but a tab,
/// and every invisible or direction-changing character written out.
fn shown(s: &str) -> String {
    crate::cli::terminal_safe(&prwatch::plain(s))
}

fn name(v: &Value) -> Value {
    match v.as_str() {
        Some(s) => json!(prwatch::clip(&shown(s), NAME_CHARS)),
        None => Value::Null,
    }
}

/// The refusal of a call that failed, in gh's words. GitHub sends the reader of a log to a signed
/// address, which gh may name: what follows its `?` is left out.
fn failed(e: GhError) -> DoorError {
    static QUERY: OnceLock<regex::Regex> = OnceLock::new();
    let query =
        QUERY.get_or_init(|| regex::Regex::new(r#"(https?://[^\s?"']*)\?[^\s"']*"#).unwrap());
    let said = gh::error_text(e).replace(['\n', '\r'], " ");
    let said = shown(&query.replace_all(&said, "$1?…"));
    refuse(
        ErrorKind::Unavailable,
        format!("the log could not be read ({said})"),
        "a call that failed says nothing of the job: ask again",
    )
}

fn odd(why: &str) -> DoorError {
    failed(GhError::Failed(gh::Failure::new(why)))
}

/// The job itself, by its own number and address: not another's, nor one of a repository that was
/// moved.
fn job(program: &str, repo: &str, n: i64, never: &AtomicBool) -> Result<Value, DoorError> {
    let path = format!("repos/{repo}/actions/jobs/{n}");
    let text = gh::run_gh_for(
        program,
        &["api", "--hostname", "github.com", &path],
        never,
        TIME,
    )
    .map_err(|e| match http(&e) {
        Some(404 | 410) => refuse(
            ErrorKind::NotFound,
            format!("{repo} has no job {n}"),
            "the number is the one after /job/ in the job's link, not the run's",
        ),
        _ => failed(e),
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|_| odd("gh wrote no JSON"))?;
    let own = v["id"].as_i64() == Some(n)
        && v["url"]
            .as_str()
            .is_some_and(|u| u.eq_ignore_ascii_case(&format!("https://api.github.com/{path}")));
    if !own {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "GitHub answers job {n} of {repo} with another job or address; its log was not asked for"
            ),
            "a repository that was renamed is registered again under its new name",
        ));
    }
    Ok(v)
}

/// The refusal of a `from` after the last line, which says so when the lines are not the whole log.
fn past_the_end(n: i64, repo: &str, from: usize, lines: usize, start_missing: bool) -> DoorError {
    let (what, hint) = if start_missing {
        (
            "what was read of the log",
            "only the last 4 MiB of this log were read, and the lines are counted from there: its start is missing",
        )
    } else {
        ("the log", "")
    };
    refuse(
        ErrorKind::NotFound,
        format!("{what} of job {n} of {repo} has {lines} lines: none from {from} on"),
        hint,
    )
}

fn read(ask: &Ask, repo: &str) -> Response {
    let since = Instant::now();
    let (program, never) = (gh::program(), AtomicBool::new(false));
    let n = ask.job;
    let v = job(&program, repo, n, &never)?;
    let state = v["status"].as_str().unwrap_or("not known");
    if state != "completed" {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "job {n} of {repo} has not ended (its status: {})",
                shown(state)
            ),
            "GitHub gives the log of a job once it ended: ask again then",
        ));
    }
    let steps = v["steps"].as_array().map_or(&[][..], |s| s);
    let left = TIME.saturating_sub(since.elapsed());
    let (raw, start_missing) =
        gh::job_log_tail_within(&program, repo, n, &never, prwatch::LOG_KEEP, left).map_err(
            |e| match http(&e) {
                Some(404 | 410) => refuse(
                    ErrorKind::NotFound,
                    format!(
                        "GitHub has no log of job {n} of {repo} (conclusion {}, ended {}, {} steps): it expired, was deleted or was never written",
                        shown(v["conclusion"].as_str().unwrap_or("not known")),
                        shown(v["completed_at"].as_str().unwrap_or("at a time not known")),
                        steps.len()
                    ),
                    "GitHub keeps logs for a limited time; a job that ran no step has none",
                ),
                _ => failed(e),
            },
        )?;
    let rows = prwatch::log_rows(&String::from_utf8_lossy(&raw), start_missing);
    drop(raw);
    if let Some(from) = ask.from
        && from > rows.len()
    {
        return Err(past_the_end(n, repo, from, rows.len(), start_missing));
    }

    let mut answer = json!({
        "repo": repo, "job": n, "run": v["run_id"], "head": v["head_sha"], "status": state,
        "conclusion": v["conclusion"], "started_at": v["started_at"],
        "completed_at": v["completed_at"], "lines": rows.len(), "start_missing": start_missing,
        "note": DATA,
    });
    let start = ask.from.map_or(0, |from| from - 1);
    let mut part = Part::default();
    let what = if !ask.words.is_empty() {
        let found: Vec<usize> = (start..rows.len())
            .filter(|&i| {
                let line = rows[i].1.to_lowercase();
                ask.words.iter().all(|w| line.contains(w.as_str()))
            })
            .collect();
        answer["matches"] = json!(found.len());
        part.take(&rows, found.iter().copied());
        "the lines that hold the words".to_string()
    } else if ask.from.is_some() {
        part.take(&rows, start..rows.len());
        format!("the lines from {} on", start + 1)
    } else {
        let (what, of) = if v["conclusion"].as_str() == Some("failure") {
            prwatch::failed_window(steps, &rows)
        } else {
            ("the end of the log".into(), (0..rows.len()).collect())
        };
        part.take(&rows, of.iter().rev().copied());
        part.lines.reverse();
        part.cut.reverse();
        // What comes before these lines is not a place to go on from.
        part.next = None;
        shown(what.trim_start_matches([',', ':', ' ']))
    };
    answer["first"] = json!(part.lines.first().map(|l| l.0));
    answer["last"] = json!(part.lines.last().map(|l| l.0));
    if let Some(next) = part.next {
        answer["next"] = json!(next);
    }
    answer["cut"] = json!(part.cut);
    let steps_named: Vec<Value> = steps
        .iter()
        .take(STEPS)
        .map(|s| {
            json!({"number": s["number"], "name": name(&s["name"]),
                   "conclusion": name(&s["conclusion"])})
        })
        .collect();
    if steps.len() > STEPS {
        answer["steps_left_out"] = json!(steps.len() - STEPS);
    }
    let lines: Vec<&String> = part.lines.iter().map(|l| &l.1).collect();
    answer["from_github"] = json!({
        "name": name(&v["name"]), "branch": name(&v["head_branch"]), "steps": steps_named,
        "part": what, "lines": lines,
    });
    Ok(answer)
}

/// The lines an answer gives, each with its number, as many as `LINES` and `CHARS` allow.
#[derive(Default)]
struct Part {
    lines: Vec<(usize, String)>,
    /// The lines longer than what is shown of them, with their whole length.
    cut: Vec<Value>,
    /// The first line that did not fit.
    next: Option<usize>,
}

impl Part {
    /// Take the rows at `places` in their order until one does not fit. The first always does.
    fn take(&mut self, rows: &[(Option<i64>, String)], places: impl Iterator<Item = usize>) {
        let mut room = CHARS;
        for i in places {
            let text = &rows[i].1;
            let start: String = text.chars().take(LINE_CHARS).collect();
            let line = format!("{}: {}", i + 1, shown(&start));
            let size = line.chars().count();
            if self.lines.len() == LINES || size > room {
                self.next = Some(i + 1);
                return;
            }
            room -= size;
            let all = text.chars().count();
            if all > LINE_CHARS {
                self.cut.push(json!({"line": i + 1, "characters": all}));
            }
            self.lines.push((i + 1, line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_from_past_the_end_says_when_the_start_of_the_log_is_missing() {
        let whole = past_the_end(5, "o/r", 9, 8, false);
        assert_eq!(
            whole.message,
            "the log of job 5 of o/r has 8 lines: none from 9 on"
        );
        assert_eq!(whole.hint, "");
        let tail = past_the_end(5, "o/r", 9, 8, true);
        assert_eq!(tail.kind, ErrorKind::NotFound);
        assert!(
            tail.message.starts_with("what was read of the log"),
            "{tail:?}"
        );
        assert!(tail.hint.contains("its start is missing"), "{tail:?}");
    }
}
