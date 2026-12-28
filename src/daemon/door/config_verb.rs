//! `config` (spec section 12, Issue 48): the settings the door gets and sets.

use super::*;

/// `config` (spec section 12, Issue 48). A set is a `config_set` event in the command's own
/// transaction. `config` is the person's verb alone, so each set is told to the secretary in the same transaction (Issue
/// 612); a project's artifact language has its own notice, which says what to do with it.
/// `left_out` is `read_paths_left_out`'s: it joins the answer, and the notice names its paths
/// (Issue 2118).
pub(super) fn config(
    w: &StateWriter,
    actor: &str,
    args: &Value,
    left_out: Option<Value>,
) -> Response {
    let mut r = config_value(w, actor, args)?;
    if let Some(left_out) = left_out {
        r["left_out"] = left_out;
    }
    let key = r["key"].as_str().unwrap_or_default();
    let own_notice = super::language::kind_of(key).is_some_and(|(_, per_project)| per_project);
    // Nor is a mark of what the person has looked at news for the secretary.
    let own_notice = own_notice || key == PHASE_SEEN_KEY;
    // The two settings of a level have a notice each (`set_asking`).
    let own_notice = own_notice || key == super::settings::ASKING_KEY;
    if args.get("action").and_then(Value::as_str) == Some("set") && !own_notice {
        let project = r["project"].as_str().filter(|p| !p.is_empty());
        let of = project
            .map(|p| format!(" of project {p}"))
            .unwrap_or_default();
        let value = r["value"].as_str().unwrap_or_default();
        let mut body = format!("The person set {key}{of} to {value:?}.");
        if let Some(applies) = r["applies"].as_str() {
            body.push_str(&format!(" It applies {applies}."));
        }
        let left: Vec<String> = r["left_out"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["path"].as_str())
            .map(|p| format!("{p:?}"))
            .collect();
        if !left.is_empty() {
            body.push_str(&format!(
                " Its launch leaves these out, so its Bash will not get them: {}.",
                left.join(", ")
            ));
        }
        // Issue 2122: the plain words written before the change are not shown until they are
        // added again.
        if key == "conversation_language" {
            let stale: Vec<String> = super::language::stale_entries(w.conn())
                .map_err(internal)?
                .into_iter()
                .map(|(id, about)| format!("#{id} ({about})"))
                .collect();
            if !stale.is_empty() {
                body.push_str(&format!(
                    " Pending entries {} hold plain words in another language, so the person is shown their English question: add plain again in {value:?} with pending add (the same task or request, and question) for each.",
                    stale.join(", ")
                ));
            }
        }
        person_act(w, None, &body).map_err(internal)?;
    }
    Ok(r)
}

/// `config get|set issue_authors --project <slug>` (Issue 2884): the numeric ids of the GitHub
/// accounts the project takes Issues and comments from. Only the person's own key sets it. `get`
/// answers the list in force and the account makibad recorded as its own.
fn issue_authors_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::settings::ISSUE_AUTHORS_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let recorded = super::issue_authors::recorded(w.conn()).map_err(internal)?;
    if action == "get" {
        let ids = super::issue_authors::in_force(w.conn(), project).map_err(internal)?;
        let value = ids.map(|ids| super::issue_authors::shown(&ids));
        return Ok(
            json!({"key": key, "project": project, "value": value, "recorded_account": recorded}),
        );
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let ids = super::issue_authors::value(str_arg(args, "value")?).map_err(usage)?;
    active_project(w, project)?;
    let value = super::issue_authors::shown(&ids);
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    let mut v = json!({"key": key, "project": project, "value": value});
    v["applies"] = json!(
        "at once: nothing starts from the project's ranges until makibad has read them again, which it does by itself"
    );
    if let Some(id) = recorded.filter(|id| !ids.contains(id)) {
        v["warning"] = json!(format!(
            "the list lacks what makibad recorded as its own account ({id}): Issues filed from it are left out, the secretary's too while makibad is signed in with it"
        ));
    }
    Ok(v)
}

fn config_value(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let key = str_arg(args, "key")?;
    if key == super::project::READS_KEY {
        return read_paths(w, args);
    }
    // Issue 2365: a project's declared generators, kept out of the screen's settings (no row yet).
    if key == super::project::GENERATORS_KEY {
        let action = str_arg(args, "action")?;
        if !["get", "set"].contains(&action) {
            return Err(usage(format!("action is get or set, not {action:?}")));
        }
        return generators(w, actor, action, args);
    }
    // Issue 2403: how many runs a project's triage lane keeps, with no screen row yet.
    if key == super::settings::TRIAGE_LANES_KEY {
        let action = str_arg(args, "action")?;
        if !["get", "set"].contains(&action) {
            return Err(usage(format!("action is get or set, not {action:?}")));
        }
        return triage_lanes_setting(w, actor, action, args);
    }
    // Issue 2884: whose Issues and comments a project takes, with no screen row yet.
    if key == super::settings::ISSUE_AUTHORS_KEY {
        let action = str_arg(args, "action")?;
        if !["get", "set"].contains(&action) {
            return Err(usage(format!("action is get or set, not {action:?}")));
        }
        return issue_authors_setting(w, actor, action, args);
    }
    // Issue 2394: one of makiba's four lists, set at the door for a project, with no screen row.
    if super::design_approval::DOOR_KEYS.contains(&key) {
        let action = str_arg(args, "action")?;
        if !["get", "set"].contains(&action) {
            return Err(usage(format!("action is get or set, not {action:?}")));
        }
        return door_list_setting(w, key, actor, action, args);
    }
    // Issue 2482: the person's price table for the cost of the recorded tokens, with no screen row.
    if key == crate::daemon::usage::PRICES_KEY {
        let action = str_arg(args, "action")?;
        if !["get", "set"].contains(&action) {
            return Err(usage(format!("action is get or set, not {action:?}")));
        }
        return usage_prices(w, actor, action, args);
    }
    // Issue 2424: a project's dependency fetch command, with no screen row yet.
    if key == crate::daemon::deps_fetch::KEY {
        let action = str_arg(args, "action")?;
        if !["get", "set"].contains(&action) {
            return Err(usage(format!("action is get or set, not {action:?}")));
        }
        return deps_fetch_setting(w, actor, action, args);
    }
    if super::settings::find(key).is_none() {
        return Err(usage(format!(
            "no setting {key:?}; the settings are {}",
            super::settings::keys().join(", ")
        )));
    }
    let action = str_arg(args, "action")?;
    if !["get", "set"].contains(&action) {
        return Err(usage(format!("action is get or set, not {action:?}")));
    }
    if key == super::project::OWNERS_KEY {
        return allowed_owners(w, actor, action, args);
    }
    if key == super::project::HOSTS_KEY {
        return network_hosts(w, actor, action, args);
    }
    if key == crate::hooks::secretary_reads::PATHS_KEY {
        return secretary_read_paths(w, actor, action, args);
    }
    if key == super::call::KEY {
        return notify_command(w, actor, action, args);
    }
    if key == super::required_checks::KEY {
        return required_checks(w, actor, action, args);
    }
    if key == PHASE_KEY {
        return phase_setting(w, actor, action, args);
    }
    if key == PHASE_SEEN_KEY {
        return phase_seen(w, actor, action, args);
    }
    if key == super::settings::ASKING_KEY {
        return asking_setting(w, actor, action, args);
    }
    if key == super::gate::MODE_KEY {
        return mode_setting(w, actor, action, args);
    }
    if key == super::settings::REPOSITORY_MODE_KEY {
        return repository_mode_setting(w, actor, action, args);
    }
    if key == super::settings::TRIAGE_LANE_KEY {
        return triage_lane_setting(w, actor, action, args);
    }
    if key == super::review::DIFF_MAX_KEY || key == super::review::DESIGN_MAX_KEY {
        return review_max_setting(w, key, actor, action, args);
    }
    if [
        super::settings::CAPACITY_KEY,
        super::settings::RENEW_IDLE_KEY,
        super::settings::IDLE_SECRETARY_KEY,
        super::settings::IDLE_PERSON_KEY,
    ]
    .contains(&key)
    {
        return number_setting(w, key, actor, action, args);
    }
    let Some((kind, per_project)) = super::language::kind_of(key) else {
        return match action {
            "get" => Ok(json!({"key": key, "value": null})),
            _ => Err(internal(format!(
                "config set {key} is not built yet (its environment variable sets it)"
            ))),
        };
    };
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty());
    let project = match (project, per_project) {
        (Some(p), true) => {
            plain_name("project", p)?;
            p
        }
        (None, true) => {
            return Err(usage(format!(
                "{key} is a project's: name it with --project"
            )));
        }
        (Some(_), false) => {
            return Err(usage(format!("{key} is the organization's: no --project")));
        }
        (None, false) => "",
    };
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    if super::language::sentence(kind, value).is_none() {
        return Err(usage(format!(
            "{key} is one of {}, not {value:?}",
            super::language::codes(kind).join(", ")
        )));
    }
    let store = || -> crate::db::Result<()> {
        write_event(
            w,
            "config_set",
            actor,
            None,
            &json!({"project": project, "key": key, "value": value}),
        )?;
        // The secretary opens the project's pull requests and issues (skills makiba:pull-request, makiba:issue).
        if per_project {
            notice_untasked(
                w,
                crate::spec::AGENT_SECRETARY,
                &format!(
                    "The artifact language of project {project} is now {value}: write its pull requests and issues in it."
                ),
            )?;
        }
        Ok(())
    };
    store().map_err(internal)?;
    Ok(shown(Some(value)))
}

/// A set's `expect` (Issue 1426): the value the caller read, `""` for unset. When given, a stored
/// value that differs is refused (`conflict`) and nothing is set: the compare and the append are
/// one transaction under the door's lock, so a set made in between is not replaced unseen.
fn expected(w: &StateWriter, project: &str, key: &str, args: &Value) -> Result<(), DoorError> {
    let Some(expect) = args.get("expect").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let expect = expect
        .as_str()
        .ok_or_else(|| usage("expect is the value read, as text"))?;
    let now = super::language::get(w.conn(), project, key)
        .map_err(internal)?
        .unwrap_or_default();
    if now == expect {
        return Ok(());
    }
    Err(refuse(
        ErrorKind::Conflict,
        format!("{key} changed since it was read: {now:?}; nothing set"),
        "",
    ))
}

/// `config get|set max_concurrent_workers` (Issue 1740) and `renew_idle_minutes` (Issue 1978): the
/// organization's, a number from 1. Stored as `config_set`; the dispatcher, the belt, the triage
/// and the reads take the first at each use (`dispatch::stored_capacity`), the secretary's renewal
/// the second.
fn number_setting(w: &StateWriter, key: &str, actor: &str, action: &str, args: &Value) -> Response {
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    let Some(n) = super::dispatch::capacity_value(value) else {
        return Err(usage(format!(
            "{key} is a whole number from 1, not {value:?}"
        )));
    };
    let value = n.to_string();
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": "", "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(shown(Some(&value)))
}

/// `config get|set review_diff_rounds_max|review_design_rounds_max [--project <slug>]` (Issue
/// 2419): the most review rounds of a task without the person's yes, a whole number from 1; without
/// `--project` the organization's, with it an active project's, which holds over the
/// organization's. Stored as `config_set`; the review door reads it at each use
/// (`review::rounds_max`). Only the person's own key sets it. A get answers the value stored at
/// the scope asked and `effective`, the one that applies there (5 and 3 when none is set).
fn review_max_setting(
    w: &StateWriter,
    key: &str,
    actor: &str,
    action: &str,
    args: &Value,
) -> Response {
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty());
    if let Some(p) = project {
        plain_name("project", p)?;
    }
    let scope = project.unwrap_or("");
    let mode = if key == super::review::DESIGN_MAX_KEY {
        "design"
    } else {
        "diff"
    };
    let shown = |v: Option<&str>| -> Response {
        let effective = super::review::project_max(w.conn(), scope, mode).map_err(internal)?;
        Ok(json!({"key": key, "project": scope, "value": v, "effective": effective}))
    };
    if action == "get" {
        let v = super::language::get(w.conn(), scope, key).map_err(internal)?;
        return shown(v.as_deref());
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = str_arg(args, "value")?;
    let Some(n) = super::dispatch::capacity_value(value) else {
        return Err(usage(format!(
            "{key} is a whole number from 1, not {value:?}"
        )));
    };
    if let Some(p) = project {
        active_project(w, p)?;
    }
    let value = n.to_string();
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": scope, "key": key, "value": value}),
    )
    .map_err(internal)?;
    let mut v = shown(Some(&value))?;
    v["applies"] = json!("to each task's next review call");
    Ok(v)
}

/// `config get|set allowed_repo_owners` (Issue 184): the organization's, a comma list of GitHub
/// owners whose repositories the secretary may have fetched. Stored as `config_set`.
fn allowed_owners(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::project::OWNERS_KEY;
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = str_arg(args, "value")?;
    expected(w, "", key, args)?;
    let Some(value) = super::project::owners_value(value) else {
        return Err(usage(format!(
            "{key} is a comma list of GitHub owners, not {value:?}"
        )));
    };
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": "", "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(shown(Some(&value)))
}

/// `config get|set network_hosts --project <slug>` (Issue 244): the hosts a project's workers may
/// reach, a comma list of host names, never GitHub's. Stored as `config_set`; a launch reads it
/// when its settings are written, so a running worker keeps the list it was launched with.
fn network_hosts(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::project::HOSTS_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = super::project::hosts_value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, project, key, args)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    let mut v = shown(Some(&value));
    v["applies"] = json!(
        "at the next launch of each worker of the project (makiba down, then makiba up, relaunches running ones)"
    );
    Ok(v)
}

/// `config get|set generators --project <slug>` (Issue 2365): the exact Bash command lines the
/// person declares as the project's generators, a JSON array (`project::generators_value`). Stored
/// as `config_set`; a code worker's launch carries it (`MAKIBA_GENERATORS`), so it applies at the
/// next launch. `config` is the person's verb alone: no agent declares a generator.
fn generators(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::project::GENERATORS_KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = super::project::generators_value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, project, key, args)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    let mut v = shown(Some(&value));
    v["applies"] = json!(
        "at the next launch of each worker of the project (makiba down, then makiba up, relaunches running ones)"
    );
    Ok(v)
}

/// `config get|set trust-paths|check-paths|serial-folders|acceptance-check --project <slug>`
/// (Issue 2394): one of makiba's own lists, which the person may also set at the door instead of
/// in `.github/` or `.makiba/` of the repository. Every reader of the list takes it as a third
/// place (`design_approval::Door`). It decides what the person is asked, so only the person's own
/// key sets it: a worker or the secretary is refused. The value is checked as the list's file is
/// read; an empty value removes it.
fn door_list_setting(
    w: &StateWriter,
    key: &str,
    actor: &str,
    action: &str,
    args: &Value,
) -> Response {
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    if action == "get" {
        let v = super::language::get(w.conn(), project, key)
            .map_err(internal)?
            .filter(|v| !v.is_empty());
        return Ok(json!({"key": key, "project": project, "value": v}));
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = str_arg(args, "value")?;
    if !value.is_empty() {
        if key == super::design_approval::DOOR_ACCEPTANCE {
            let names = super::gate::acceptance_names(value);
            if names.len() != 1 {
                return Err(usage(format!(
                    "{key} names exactly one check, not {}: one non-blank line",
                    names.len()
                )));
            }
        } else if matches!(
            super::design_approval::parse_list(value),
            super::design_approval::Place::Unreadable
        ) {
            return Err(usage(format!(
                "{key} is one plain path, or folder ending in /, per line (blank lines and lines starting with # say nothing), not {value:?}"
            )));
        }
    }
    active_project(w, project)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": value}))
}

/// `config get|set usage_prices` (Issue 2482): the price per million tokens of each model and
/// kind, as JSON (`usage::prices_value`); an empty value clears it. Only the person sets it.
fn usage_prices(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = crate::daemon::usage::PRICES_KEY;
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    if action == "get" {
        let v = super::language::get(w.conn(), "", key)
            .map_err(internal)?
            .filter(|v| !v.is_empty());
        return Ok(json!({"key": key, "project": "", "value": v}));
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = crate::daemon::usage::prices_value(str_arg(args, "value")?).map_err(usage)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": "", "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(json!({"key": key, "project": "", "value": value}))
}

/// `config get|set deps_fetch --project <slug>` (Issue 2424): the command makibad runs on the host
/// after a landing changes a lock file, or `off`. Unset, each lock file's default runs
/// (`deps_fetch::LOCKS`), which a get shows. Only the person's own key sets it: makibad runs it
/// outside every sandbox.
fn deps_fetch_setting(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = crate::daemon::deps_fetch::KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(json!({"key": key, "project": project, "value": v,
                         "default": crate::daemon::deps_fetch::defaults()}));
    }
    if actor != crate::spec::AGENT_PERSON {
        return Err(refuse(
            ErrorKind::Denied,
            format!("only the person sets {key}, with the person key"),
            format!("the person runs makiba config set {key} in their own shell"),
        ));
    }
    let value = crate::daemon::deps_fetch::value(str_arg(args, "value")?).map_err(usage)?;
    active_project(w, project)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": value}))
}

/// `config get read_paths --project <slug>` (Issue 1996): the project's kept list of folders under
/// home its workers may read, read by slug whether or not the project is registered yet. No verb
/// sets it: makibad writes it at `setup apply`, from the reviewed tool groups only.
fn read_paths(w: &StateWriter, args: &Value) -> Response {
    let key = super::project::READS_KEY;
    if str_arg(args, "action")? != "get" {
        return Err(refuse(
            ErrorKind::Denied,
            format!("{key} is written by makibad only: makiba setup drafts it"),
            "",
        ));
    }
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let v = super::language::get(w.conn(), project, key).map_err(internal)?;
    Ok(json!({"key": key, "project": project, "value": v}))
}

/// `config get|set secretary_read_paths` (Issue 2011): the folders of the person's the secretary
/// may read, a comma list of absolute paths (`secretary_reads::paths_value`). Stored as
/// `config_set`; the secretary's hook reads the newest at each read, so its file tools take it at
/// once. Its Bash's sandbox reads the paths once, at launch (Issue 2064): an added path reaches
/// Bash at the next launch, and a revoked one renews the secretary at once
/// (`secretary::renew_for_revocation`), in this transaction.
/// `config` is the person's verb alone: the secretary never names a path itself.
fn secretary_read_paths(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = crate::hooks::secretary_reads::PATHS_KEY;
    if args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        return Err(usage(format!("{key} is the organization's: no --project")));
    }
    let shown = |v: Option<&str>| json!({"key": key, "project": "", "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), "", key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value =
        crate::hooks::secretary_reads::paths_value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, "", key, args)?;
    let old = super::language::get(w.conn(), "", key)
        .map_err(internal)?
        .unwrap_or_default();
    let new = crate::hooks::secretary_reads::named(&value);
    let revoked: Vec<String> = crate::hooks::secretary_reads::named(&old)
        .into_iter()
        .filter(|p| !new.contains(p))
        .map(|p| p.display().to_string())
        .collect();
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": "", "key": key, "value": value}),
    )
    .map_err(internal)?;
    if !revoked.is_empty() {
        super::secretary::renew_for_revocation(w).map_err(internal)?;
    }
    let mut v = shown(Some(&value));
    v["applies"] = json!(read_paths_applies(!revoked.is_empty()));
    v["revoked"] = json!(revoked);
    Ok(v)
}

/// Issue 2096: the `left_out` of a request `args` that sets the secretary's read paths: those its
/// next launch leaves out of what its Bash may read, each with why, as that launch decides it
/// (`prepare::secretary_left_out`); `null` when that cannot be told, so the set stands either
/// way, a revocation too. `None` for any other request, or a value the verb refuses.
pub(super) fn read_paths_left_out(w: &StateWriter, base: &dyn Base, args: &Value) -> Option<Value> {
    use crate::hooks::secretary_reads;
    let text = |name: &str| args.get(name).and_then(Value::as_str);
    if text("key") != Some(secretary_reads::PATHS_KEY) || text("action") != Some("set") {
        return None;
    }
    let named = secretary_reads::named(&secretary_reads::paths_value(text("value")?).ok()?);
    let left = w
        .opened()
        .and_then(|db| super::prepare::secretary_left_out(&named, db, &base.worker_denies()));
    let Some(left) = left else {
        return Some(Value::Null);
    };
    Some(
        left.into_iter()
            .map(|l| {
                let mut record = json!({"path": l.path, "why": l.why, "reason": l.reason});
                if let Some(entry) = l.entry {
                    record["entry"] = json!(entry);
                }
                record
            })
            .collect(),
    )
}

/// When a change of `secretary_read_paths` reaches the secretary (Issue 2064): its file tools at
/// once, its Bash at its next launch, which a revocation begins at once.
fn read_paths_applies(revoked: bool) -> &'static str {
    if revoked {
        "at once to the secretary's Read, Grep and Glob; to its Bash when the secretary is renewed, which this change began: makibad ends the running secretary without waiting for it to be idle, and its Bash may read the revoked paths until then"
    } else {
        "at once to the secretary's Read, Grep and Glob; to its Bash at the secretary's next launch (makiba down --secretary and makiba up launch it now)"
    }
}

/// `config get|set required_checks --project <slug>` (Issue 621): the checks the project's
/// default branch is expected to require, a comma list of check names. Stored as `config_set`;
/// the merge verb compares it with the newest read of the branch (`required_checks::refusal`).
fn required_checks(w: &StateWriter, actor: &str, action: &str, args: &Value) -> Response {
    let key = super::required_checks::KEY;
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| usage(format!("{key} is a project's: name it with --project")))?;
    plain_name("project", project)?;
    let shown = |v: Option<&str>| json!({"key": key, "project": project, "value": v});
    if action == "get" {
        let v = super::language::get(w.conn(), project, key).map_err(internal)?;
        return Ok(shown(v.as_deref()));
    }
    let value = super::required_checks::value(str_arg(args, "value")?).map_err(usage)?;
    expected(w, project, key, args)?;
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": key, "value": value}),
    )
    .map_err(internal)?;
    let mut v = shown(Some(&value));
    v["applies"] = json!("to the next merge request, against the newest read of the branch");
    Ok(v)
}

/// Issue 621: the refusal of a merge into a default branch that does not require a check of its
/// project's expected set, in the open transaction.
pub(super) fn required_checks_refusal(
    w: &StateWriter,
    repo: &str,
) -> Result<Option<String>, DoorError> {
    super::required_checks::refusal(w.conn(), repo).map_err(internal)
}
