//! `pull` (Issue 2733): the secretary looks at, opens and corrects the pull requests of a
//! registered project through `makibad`, which runs gh outside the agents' sandbox.
//!
//! - It never lands one (L-K9). Its calls of gh are the list of `pr_open`, the three of `Read` and
//!   the two writes of `Write`, each with fixed arguments: none merges, enqueues, approves or marks
//!   ready, and no argument of the caller but the number `pr` stands among them.
//! - `list` and `open` take a recorded run: its repository, branch and base are the ledger's.
//!   `open` opens only where the branch has no pull request, and records none: `pr` does.
//! - The texts keep the rules the hook `merge-gate` asks of a gh line, by the same functions: S-13
//!   and S-26 here, S-28 in `private_issue`, before anything is recorded.
//! - A call is recorded, and a write sent once, as those of the verb `issue` are.

use super::issue_verb::{DATA, LOOK, Reads, TEXT, Target, UNKNOWN, send_once, target, unread};
use super::*;
use crate::daemon::pr_open;
use crate::hooks::gh_body;
use gh::GhError;

/// The most checks a `view` gives.
const CHECKS: usize = 200;
/// What `view` and `edit` ask `gh pr view` for.
const FIELDS: &str = "url,state,isDraft,headRefOid,baseRefName,mergeStateStatus,reviewDecision,statusCheckRollup,title,body";

/// What a call asks, read from its arguments.
enum Act {
    List(String),
    View(i64),
    Open {
        task: String,
        title: String,
        body: String,
    },
    Edit(i64, Change),
}

/// What an edit changes, and the SHA-256 of the body it was made from.
struct Change {
    body_sha: String,
    title: Option<String>,
    body: Option<String>,
}

/// The run a `list` or an `open` names, and its project, as the ledger has them.
struct Run {
    project: String,
    branch: String,
    base: String,
    url: Option<String>,
    closed: bool,
}

/// The reads of one pull request and of its base.
enum Read<'a> {
    Pull(i64),
    Rules(&'a str),
    Protection(&'a str),
}

/// The two writes. What each sends is `Write::payload`, and nothing else.
enum Write {
    Open {
        branch: String,
        base: String,
        title: String,
        body: String,
    },
    Edit {
        pr: i64,
        title: Option<String>,
        body: Option<String>,
    },
}

/// What the reads of a call come to: its answer, or the one write it sends.
enum Next {
    Answer(Value),
    Send(Write),
}

impl Door {
    pub(super) fn pull(
        &self,
        w: MutexGuard<'_, StateWriter>,
        actor: &str,
        args: &Value,
        idem: Option<&str>,
    ) -> Response {
        let verb = Verb::Pull.as_str();
        let act = act(args)?;
        let (target, run) = match judge(&w, &act, args) {
            Ok(judged) => judged,
            Err(e) => {
                let r = Err(e);
                let _ = record(&w, actor, verb, args, idem, &r);
                return r;
            }
        };
        drop(w);
        let reads = Reads::new();
        // One edit at a time, from its read to GitHub's answer: two edits made from one body do
        // not overwrite each other.
        let mut turn = None;
        let next = match &act {
            Act::Edit(..) => self.edit_turn(&reads).and_then(|t| {
                turn = Some(t);
                self.next(&act, &target, run.as_ref(), &reads)
            }),
            _ => self.next(&act, &target, run.as_ref(), &reads),
        };
        let w = self.writer();
        // The same request may have been recorded while the lock was released, or the run closed.
        if let Some(idem) = idem
            && let Some(first) = replay(&w, actor, idem).map_err(internal)?
        {
            return first;
        }
        let next = next.and_then(|n| match (&n, &act) {
            (Next::Send(_), Act::Open { task, .. }) => open_run(&w, task).map(|_| n),
            _ => Ok(n),
        });
        let write = match next {
            Ok(Next::Send(write)) => write,
            Ok(Next::Answer(v)) => {
                let r = Ok(v);
                let kept = self.kept(&w, &r, &target.repo);
                if !record(&w, actor, verb, args, idem, &kept) {
                    return Err(internal("the request could not be recorded"));
                }
                return r;
            }
            Err(e) => {
                let r = Err(e);
                let kept = self.kept(&w, &r, &target.repo);
                let _ = record(&w, actor, verb, args, idem, &kept);
                return r;
            }
        };
        let unknown: Response = Err(refuse(ErrorKind::Unavailable, UNKNOWN, LOOK));
        let Some(id) = insert_command(&w, actor, verb, args, idem, "accepted", &unknown) else {
            return Err(internal("cannot record the request; nothing was sent"));
        };
        drop(w);
        let (method, path, payload) = write.call(&target.repo);
        let r = send_once(&self.state, id, method, &path, &payload, |v| {
            write.shown(v, &target.repo)
        });
        let w = self.writer();
        finish_command(&w, id, &self.kept(&w, &r, &target.repo));
        drop(turn);
        r
    }

    /// The reads of a call, with the door's lock released.
    fn next(
        &self,
        act: &Act,
        t: &Target,
        run: Option<&Run>,
        reads: &Reads,
    ) -> Result<Next, DoorError> {
        let repo = t.repo.as_str();
        let run = || run.ok_or_else(|| internal("a run's call without its run"));
        match act {
            Act::List(_) => {
                let run = run()?;
                let rows: Vec<Value> = found(repo, &run.branch, reads)?
                    .into_iter()
                    .map(
                        |p| json!({"pr": p.number, "state": p.state, "head": p.head, "url": p.url}),
                    )
                    .collect();
                Ok(Next::Answer(json!({
                    "repo": repo, "branch": run.branch, "note": DATA, "from_github": rows,
                })))
            }
            Act::View(pr) => view(repo, *pr, reads).map(Next::Answer),
            Act::Open { task, title, body } => {
                let run = run()?;
                // makibad pushes the branch from the project's clone.
                let clone = prepare::Places::from_env(&self.state)
                    .repos
                    .join(&run.project);
                if push::opens_in(&clone, run.url.as_deref()).is_none() {
                    return Err(refuse(
                        ErrorKind::Conflict,
                        format!(
                            "the branch of {task} is not pushed to {repo}, or it cannot be told where it is; nothing was written"
                        ),
                        "origin of the project's clone, and its push URL, name the project's repository",
                    ));
                }
                if let Some(p) = found(repo, &run.branch, reads)?.first() {
                    return Err(refuse(
                        ErrorKind::Conflict,
                        format!(
                            "{repo}#{} is there for the branch {} ({}); nothing was written",
                            p.number, run.branch, p.state
                        ),
                        "record an open one with pr, or correct it with action edit",
                    ));
                }
                Ok(Next::Send(Write::Open {
                    branch: run.branch.clone(),
                    base: run.base.clone(),
                    title: title.clone(),
                    body: body.clone(),
                }))
            }
            Act::Edit(pr, change) => {
                let v = own(repo, *pr, reads)?;
                if sha256_hex(v["body"].as_str().unwrap_or("")) != change.body_sha {
                    return Err(refuse(
                        ErrorKind::Stale,
                        "the body is not the one body_sha names; nothing was written",
                        "view the pull request again and make the edit from what it says now",
                    ));
                }
                Ok(Next::Send(Write::Edit {
                    pr: *pr,
                    title: change.title.clone(),
                    body: change.body.clone(),
                }))
            }
        }
    }
}

// ---- the arguments ------------------------------------------------------------------------------

fn act(args: &Value) -> Result<Act, DoorError> {
    let action = str_arg(args, "action")?;
    let takes: &[&str] = match action {
        "list" => &["task"],
        "view" => &["repo", "pr"],
        "open" => &["task", "title", "body"],
        "edit" => &["repo", "pr", "body_sha", "title", "body"],
        _ => return Err(usage("action is list, view, open or edit")),
    };
    if let Some(k) = args.as_object().into_iter().flatten().find_map(|(k, v)| {
        let known = k == "action" || takes.contains(&k.as_str());
        (!v.is_null() && !known).then_some(k)
    }) {
        return Err(usage(format!(
            "action {action} takes no argument {k}; nothing was done"
        )));
    }
    let written = |name: &str| -> Result<Option<String>, DoorError> {
        let Some(v) = args.get(name).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let t = v.as_str().ok_or_else(|| usage(format!("{name} is text")))?;
        if t.trim().is_empty() {
            return Err(usage(format!("the {name} is not empty")));
        }
        if t.chars().count() > TEXT {
            return Err(usage(format!("the {name} is at most {TEXT} characters")));
        }
        Ok(Some(t.to_string()))
    };
    let title = || -> Result<Option<String>, DoorError> {
        // GitHub keeps a title without the blanks around it.
        let t = written("title")?.map(|t| t.trim().to_string());
        match t {
            Some(t) if t.contains(['\n', '\r']) => Err(usage("the title is one line")),
            t => Ok(t),
        }
    };
    let need = |name: &str| usage(format!("action {action} needs {name}"));
    let pr = || {
        args.get("pr")
            .and_then(Value::as_i64)
            .filter(|n| *n > 0)
            .ok_or_else(|| usage("pr is a pull request's number"))
    };
    if takes.contains(&"repo") {
        str_arg(args, "repo")?;
    }
    Ok(match action {
        "list" => Act::List(str_arg(args, "task")?.to_string()),
        "view" => Act::View(pr()?),
        "open" => Act::Open {
            task: str_arg(args, "task")?.to_string(),
            title: title()?.ok_or_else(|| need("title"))?,
            body: written("body")?.ok_or_else(|| need("body"))?,
        },
        _ => {
            let change = Change {
                body_sha: written("body_sha")?.ok_or_else(|| need("body_sha, of view"))?,
                title: title()?,
                body: written("body")?,
            };
            if change.title.is_none() && change.body.is_none() {
                return Err(need("title or body"));
            }
            Act::Edit(pr()?, change)
        }
    })
}

/// What the ledger and the rules of the texts say of a call, before anything is asked of GitHub.
fn judge(w: &StateWriter, act: &Act, args: &Value) -> Result<(Target, Option<Run>), DoorError> {
    let run = match act {
        Act::List(task) => Some(named_run(w, task)?),
        Act::Open { task, .. } => Some(open_run(w, task)?),
        Act::View(_) | Act::Edit(..) => None,
    };
    let t = match &run {
        Some(run) => {
            let repo = run.url.as_deref().and_then(triage::owner_repo_from_url);
            target(w, &repo.unwrap_or_default())?
        }
        None => target(w, str_arg(args, "repo")?)?,
    };
    let (title, body) = match act {
        Act::Open { title, body, .. } => (Some(title), Some(body)),
        Act::Edit(_, change) => (change.title.as_ref(), change.body.as_ref()),
        Act::List(_) | Act::View(_) => (None, None),
    };
    if let Some(body) = body {
        gh_body::pull_body_rules(body).map_err(broken)?;
    }
    let texts: Vec<(&str, &str)> = [("title", title), ("body", body)]
        .into_iter()
        .filter_map(|(what, s)| Some((what, s?.as_str())))
        .collect();
    gh_body::english(&texts, || t.language.clone()).map_err(broken)?;
    Ok((t, run))
}

/// A broken rule of the hook's as the door's refusal, naming its step.
fn broken((line, _, why): gh_body::Broken) -> DoorError {
    refuse(
        ErrorKind::Conflict,
        format!("{why} (step {line}); nothing was written"),
        "the rules are those of the skill pull-request",
    )
}

fn named_run(w: &StateWriter, task: &str) -> Result<Run, DoorError> {
    w.conn()
        .query_row(
            "SELECT COALESCE(r.branch, 'makiba/' || r.task_id), COALESCE(p.default_branch, 'main'),
                    p.origin_url, r.status IN ('completed', 'abandoned'), p.slug
             FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
            [task],
            |r| {
                Ok(Run {
                    branch: r.get(0)?,
                    base: r.get(1)?,
                    url: r.get(2)?,
                    closed: r.get(3)?,
                    project: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| {
            refuse(
                ErrorKind::NotFound,
                format!("no run of {task} is recorded"),
                "",
            )
        })
}

/// The run `task` when a pull request of it may be opened.
fn open_run(w: &StateWriter, task: &str) -> Result<Run, DoorError> {
    let run = named_run(w, task)?;
    let why = if run.closed {
        format!("{task} is closed")
    } else if run.branch == run.base {
        format!("the branch of {task} is its project's default branch")
    } else {
        return Ok(run);
    };
    Err(refuse(
        ErrorKind::Conflict,
        format!("{why}; nothing was written"),
        "",
    ))
}

// ---- the reads ----------------------------------------------------------------------------------

impl Read<'_> {
    /// The read's arguments of gh. A branch is one part of the path, `/` in it encoded too.
    fn args(&self, repo: &str) -> Vec<String> {
        let part = |s: &str| pr_open::query(s).replace('/', "%2F");
        let all: &[&str] = match self {
            Read::Pull(n) => &[
                "pr",
                "view",
                &n.to_string(),
                "--repo",
                &format!("github.com/{repo}"),
                "--json",
                FIELDS,
            ],
            Read::Rules(base) => &[
                "api",
                "--paginate",
                "--hostname",
                "github.com",
                &format!("repos/{repo}/rules/branches/{}", part(base)),
            ],
            Read::Protection(base) => &[
                "api",
                "--hostname",
                "github.com",
                &format!("repos/{repo}/branches/{}/protection", part(base)),
            ],
        };
        all.iter().map(|a| a.to_string()).collect()
    }

    fn run(&self, repo: &str, reads: &Reads) -> Result<String, GhError> {
        let args = self.args(repo);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        reads.run(&args, reads.left())
    }
}

/// Every pull request of `branch`, whatever its state.
fn found(repo: &str, branch: &str, reads: &Reads) -> Result<Vec<pr_open::Found>, DoorError> {
    pr_open::list_for(repo, branch, reads.left()).map_err(|why| unread(&why))
}

fn address(repo: &str, pr: i64) -> String {
    format!("https://github.com/{repo}/pull/{pr}")
}

/// Pull request `pr` of `repo` itself, and not one GitHub moved elsewhere.
fn own(repo: &str, pr: i64, reads: &Reads) -> Result<Value, DoorError> {
    let text = Read::Pull(pr).run(repo, reads).map_err(|e| {
        let why = gh::error_text(e);
        if why.contains("Could not resolve to a PullRequest") {
            return refuse(
                ErrorKind::NotFound,
                format!("{repo} has no pull request {pr}; nothing was written"),
                "",
            );
        }
        unread(&why)
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|_| unread("gh wrote no JSON"))?;
    if !v["url"]
        .as_str()
        .is_some_and(|u| u.eq_ignore_ascii_case(&address(repo, pr)))
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "GitHub answers {repo}#{pr} with another address: the repository was moved; nothing was written"
            ),
            "a repository that was renamed is registered again under its new name",
        ));
    }
    Ok(v)
}

fn view(repo: &str, pr: i64, reads: &Reads) -> Result<Value, DoorError> {
    let v = own(repo, pr, reads)?;
    let lower = |v: &Value| v.as_str().map(str::to_lowercase);
    let all = v["statusCheckRollup"].as_array().map_or(&[][..], |a| a);
    let checks: Vec<Value> = all
        .iter()
        .take(CHECKS)
        .map(|c| {
            // A commit status has other names for the same things than a check run.
            let either = |run: &str, status: &str| match &c[run] {
                Value::Null => c[status].clone(),
                is => is.clone(),
            };
            json!({"name": either("name", "context"), "workflow": c["workflowName"],
                   "status": either("status", "state"), "conclusion": c["conclusion"],
                   "link": either("detailsUrl", "targetUrl")})
        })
        .collect();
    let base = v["baseRefName"].as_str().unwrap_or("");
    let body = v["body"].as_str().unwrap_or("");
    Ok(json!({
        "repo": repo, "pr": pr, "body_sha": sha256_hex(body), "note": DATA,
        "checks_left_out": all.len().saturating_sub(CHECKS),
        "from_github": {
            "state": lower(&v["state"]), "draft": v["isDraft"], "head": v["headRefOid"],
            "base": base, "merge_state": v["mergeStateStatus"],
            "review_decision": v["reviewDecision"], "checks": checks,
            "base_rules": told(base_rules(repo, base, reads)),
            "base_protection": told(base_protection(repo, base, reads)),
            "title": v["title"], "body": body, "url": v["url"],
        },
    }))
}

/// What was read of the base, or why it was not: the rest of a view stands without it.
fn told(read: Result<Value, String>) -> Value {
    read.unwrap_or_else(|why| json!({"unread": why}))
}

/// Every rule of the rulesets that apply to the base: its type and what it asks.
fn base_rules(repo: &str, base: &str, reads: &Reads) -> Result<Value, String> {
    let out = Read::Rules(base).run(repo, reads).map_err(gh::error_text)?;
    let mut rules = Vec::new();
    // `--paginate` may write one JSON array per page.
    for page in serde_json::Deserializer::from_str(&out).into_iter::<Value>() {
        let page = page.map_err(|e| format!("the rules' answer is not JSON: {e}"))?;
        let page = page.as_array().ok_or("the rules' answer is not a list")?;
        rules.extend(page.iter().map(|r| {
            let p = &r["parameters"];
            let mut rule = json!({"type": r["type"]});
            if r["type"] == json!("pull_request") {
                rule["approvals"] = p["required_approving_review_count"].clone();
                rule["code_owner_review"] = p["require_code_owner_review"].clone();
                rule["last_push_approval"] = p["require_last_push_approval"].clone();
                rule["thread_resolution"] = p["required_review_thread_resolution"].clone();
            }
            if r["type"] == json!("required_status_checks") {
                rule["checks"] = json!(contexts(&p["required_status_checks"]));
            }
            rule
        }));
    }
    Ok(json!(rules))
}

/// What the branch protection of the base asks; `none` where GitHub says there is none.
fn base_protection(repo: &str, base: &str, reads: &Reads) -> Result<Value, String> {
    let out = match Read::Protection(base).run(repo, reads) {
        Ok(out) => out,
        // Another 404 may hide a protection the login cannot see.
        Err(GhError::Failed(f)) if f.stderr.trim() == "gh: Branch not protected (HTTP 404)" => {
            return Ok(json!("none"));
        }
        Err(e) => return Err(gh::error_text(e)),
    };
    let v: Value = serde_json::from_str(&out)
        .ok()
        .filter(Value::is_object)
        .ok_or("the protection's answer is not in GitHub's form")?;
    let reviews = &v["required_pull_request_reviews"];
    Ok(json!({
        "approvals": reviews["required_approving_review_count"],
        "code_owner_review": reviews["require_code_owner_reviews"],
        "last_push_approval": reviews["require_last_push_approval"],
        "thread_resolution": v["required_conversation_resolution"]["enabled"],
        "checks": contexts(&v["required_status_checks"]["checks"]),
    }))
}

/// The names of a list of required checks.
fn contexts(checks: &Value) -> Vec<&str> {
    let all = checks.as_array().into_iter().flatten();
    all.filter_map(|c| c["context"].as_str()).collect()
}

// ---- the writes ---------------------------------------------------------------------------------

impl Write {
    /// The method, the path and what is sent.
    fn call(&self, repo: &str) -> (&'static str, String, Value) {
        match self {
            Write::Open {
                branch,
                base,
                title,
                body,
            } => (
                "POST",
                format!("repos/{repo}/pulls"),
                json!({"title": title, "head": branch, "base": base, "body": body}),
            ),
            Write::Edit { pr, title, body } => {
                let mut payload = json!({});
                if let Some(t) = title {
                    payload["title"] = json!(t);
                }
                if let Some(b) = body {
                    payload["body"] = json!(b);
                }
                ("PATCH", format!("repos/{repo}/pulls/{pr}"), payload)
            }
        }
    }

    /// The verb's answer when GitHub's shows what was sent; none when it does not.
    fn shown(&self, v: &Value, repo: &str) -> Option<Value> {
        let pr = v["number"].as_i64().filter(|n| *n > 0)?;
        let url = v["html_url"].as_str()?;
        if !url.eq_ignore_ascii_case(&address(repo, pr)) {
            return None;
        }
        let mut answer = json!({"repo": repo, "pr": pr, "url": url});
        match self {
            Write::Open { .. } => {
                // The head to record: without it the pull request is there, and is to be looked at.
                let head = v["head"]["sha"].as_str().filter(|h| {
                    h.len() == 40 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })?;
                answer["head"] = json!(head);
            }
            Write::Edit {
                pr: of,
                title,
                body,
            } => {
                let same = |name: &str, sent: &Option<String>| {
                    let is = v[name].as_str().unwrap_or("").replace("\r\n", "\n");
                    sent.as_ref().is_none_or(|s| s.replace("\r\n", "\n") == is)
                };
                if pr != *of || !same("title", title) || !same("body", body) {
                    return None;
                }
                answer["body_sha"] = json!(sha256_hex(v["body"].as_str().unwrap_or("")));
            }
        }
        Some(answer)
    }
}
