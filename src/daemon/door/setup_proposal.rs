//! The kept proposal of `setup` (Issue 1580) and the `setup` verb.

use super::*;

// ---- the kept proposal (Issue 1580) ------------------------------------------------------------

/// The kinds of note a proposal may hold.
const SETUP_NOTES: &[&str] = &[
    "other_name",
    "taken",
    "invalid",
    "refused",
    "unread",
    "cut",
    "more",
];

/// The newest proposal of each repository (compared ignoring case) that no `setup_applied` names,
/// oldest first. Each is its record with `read`, its event's id.
fn setup_kept(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut q = conn.prepare(
        "SELECT id, payload_json, actor FROM events WHERE kind = 'setup_proposed' ORDER BY id",
    )?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut newest: std::collections::BTreeMap<String, (i64, Value)> =
        std::collections::BTreeMap::new();
    for row in rows {
        let (id, payload, actor) = row?;
        let mut record: Value = serde_json::from_str(&payload).unwrap_or_default();
        record["read"] = id.into();
        // Issue 1584: the secretary asked for this read, so no shell showed it.
        if actor.as_deref() == Some(AGENT_SECRETARY) {
            record["asked_by"] = AGENT_SECRETARY.into();
        }
        newest.insert(
            super::setup::text(&record, "repo").to_ascii_lowercase(),
            (id, record),
        );
    }
    let mut out: Vec<(i64, Value)> = Vec::new();
    for (id, record) in newest.into_values() {
        let applied: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'setup_applied'
                              AND json_extract(payload_json, '$.read') = ?1)",
            [id],
            |r| r.get(0),
        )?;
        if !applied {
            out.push((id, record));
        }
    }
    out.sort_by_key(|(id, _)| *id);
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// The newest value of the setting, `""` when unset.
fn setup_setting(conn: &Connection, project: &str, key: &str) -> rusqlite::Result<String> {
    Ok(super::language::get(conn, project, key)?.unwrap_or_default())
}

/// Why the kept proposal can no longer be applied as it shows: `changed` (a setting it sets, or
/// the registration it was built on, is another now) or `fetching` (its project is being
/// fetched). The screen, its confirmation and the door's apply all ask this.
pub(super) fn setup_blocked(
    conn: &Connection,
    record: &Value,
) -> rusqlite::Result<Option<&'static str>> {
    let repo = super::setup::text(record, "repo").to_ascii_lowercase();
    let slug = super::setup::text(record, "slug");
    let owners = setup_setting(conn, "", super::project::OWNERS_KEY)?;
    let owners_differ = if record["add_owner"] == json!(true) {
        owners != super::setup::text(record, "owners_read")
    } else {
        !super::setup::parts(&owners).contains(&super::setup::owner_of(record).as_str())
    };
    let hosts_differ = !super::setup::new_hosts(record).is_empty()
        && setup_setting(conn, slug, super::project::HOSTS_KEY)?
            != super::setup::text(record, "hosts_read");
    // Issue 1996: as for hosts, the kept list must still be the one the proposal was read with.
    let reads_differ = !super::setup::new_reads(record).is_empty()
        && setup_setting(conn, slug, super::project::READS_KEY)?
            != super::setup::text(record, "reads_read");
    if owners_differ || hosts_differ || reads_differ {
        return Ok(Some("changed"));
    }
    if slug.is_empty() {
        return Ok(None);
    }
    let register = record["register"] == json!(true);
    let fetching: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'project' AND status = 'accepted'
                          AND json_extract(args_json, '$.slug') = ?1)",
        [slug],
        |r| r.get(0),
    )?;
    if fetching {
        return Ok(Some("fetching"));
    }
    let mut q = conn.prepare(
        "SELECT slug, origin_url FROM projects WHERE status = 'active' AND origin_url IS NOT NULL",
    )?;
    let projects = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let of_repo = |url: &str| super::triage::owner_repo_from_url(url).as_deref() == Some(&repo);
    // Two slugs may hold one repository, so the question is about the record's own pair. A
    // proposal to register waits for neither the repository nor the slug to be held.
    let differs = if register {
        projects.iter().any(|(s, url)| s == slug || of_repo(url))
    } else {
        !projects.iter().any(|(s, url)| s == slug && of_repo(url))
    };
    Ok(differs.then_some("changed"))
}

/// What the screen lists: each kept proposal that has something to apply, or a project name still
/// to be chosen, with `blocked` ([`setup_blocked`], null when it can be applied).
pub fn setups(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut out = Vec::new();
    for mut record in setup_kept(conn)? {
        if super::setup::item_lines(&record).is_empty()
            && super::setup::after_lines(&record).is_empty()
            && !record["slug"].is_null()
        {
            continue;
        }
        record["blocked"] = json!(setup_blocked(conn, &record)?);
        out.push(record);
    }
    Ok(out)
}

/// The record a `propose` keeps, built from the fields it knows, each checked: what `apply` writes
/// comes from it alone, and repository text in it is escaped.
pub(in crate::daemon) fn setup_checked(args: &Value) -> Result<Value, DoorError> {
    let bad = |what: &str| usage(format!("setup propose: {what}"));
    let repo = super::setup::text(args, "repo");
    if super::project::parse_repo(repo).is_none() {
        return Err(bad("repo is OWNER/NAME of a GitHub repository"));
    }
    let slug = args["slug"].as_str();
    if let Some(s) = slug {
        plain_name("slug", s)?;
    }
    let flag = |k: &str| args[k].as_bool().ok_or_else(|| bad("a flag is missing"));
    let (register, add_owner) = (flag("register")?, flag("add_owner")?);
    let list = |k: &str| args[k].as_array().ok_or_else(|| bad("a list is missing"));
    let mut hosts = Vec::new();
    for h in list("hosts")? {
        let host = super::setup::text(h, "host");
        super::project::host_ok(host).map_err(usage)?;
        let sources: Vec<Value> = h["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let mut kept = super::setup::source(
                    &super::setup::shown(super::setup::text(s, "kind")),
                    &super::setup::shown(super::setup::text(s, "path")),
                );
                if let Some(n) = s["n"].as_u64() {
                    kept["n"] = n.into();
                }
                kept
            })
            .collect();
        hosts.push(json!({"host": host, "sources": sources}));
    }
    if slug.is_none() && (register || !hosts.is_empty()) {
        return Err(bad("a project and its hosts need a slug"));
    }
    // Issue 1996: the tool groups makibad drafted, by name only; the door maps each to its paths
    // at the apply. A record without them (kept before, or by an older setup) drafts nothing.
    let mut reads = Vec::new();
    for r in args["reads"].as_array().into_iter().flatten() {
        let group = super::setup::text(r, "group");
        if crate::agents::read_scope::paths_of(group).is_none() {
            return Err(bad("an unknown tool group"));
        }
        let sources: Vec<String> = r["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(16)
            .map(super::setup::shown)
            .collect();
        reads.push(json!({"group": group, "sources": sources}));
    }
    if slug.is_none() && !reads.is_empty() {
        return Err(bad("a project's tool groups need a slug"));
    }
    let mut notes = Vec::new();
    for n in list("notes")? {
        let kind = super::setup::text(n, "kind");
        if !SETUP_NOTES.contains(&kind) {
            return Err(bad("an unknown note"));
        }
        let mut note = json!({"kind": kind});
        for k in ["x", "path"] {
            if let Some(v) = n[k].as_str() {
                note[k] = super::setup::shown(v).into();
            }
        }
        notes.push(note);
    }
    let mut record = json!({
        "repo": repo,
        "slug": slug,
        "slug_why": args["slug_why"].as_str().map(super::setup::shown),
        "register": register,
        "ci_reported": args["ci_reported"] == json!(true),
        "add_owner": add_owner,
        "owners_read": super::setup::shown(super::setup::text(args, "owners_read")),
        "hosts_read": super::setup::shown(super::setup::text(args, "hosts_read")),
        "hosts": hosts,
        "notes": notes,
    });
    if !reads.is_empty() {
        record["reads"] = reads.into();
        record["reads_read"] = super::setup::shown(super::setup::text(args, "reads_read")).into();
    }
    // Issue 2328: the requirements as read, each state once; a record without them says none.
    if let Some(req) = crate::daemon::setup_requirements::checked(&args["requirements"]) {
        record["requirements"] = req;
    }
    if let Some(w @ ("no_ci" | "publish_only")) = args["ci_words"].as_str() {
        record["ci_words"] = w.into();
    }
    setup_after_checked(args, &mut record)?;
    Ok(record)
}

/// Issue 1865: the fields of a proposal that [`super::setup::after_lines`] reads, each checked:
/// the default branch as read, the checks it requires, the missing history rules, and the pull
/// request with the commit it is made from. A proposal without the branch keeps none of them.
fn setup_after_checked(args: &Value, record: &mut Value) -> Result<(), DoorError> {
    let bad = |what: &str| usage(format!("setup propose: {what}"));
    let Some(branch) = args["branch"].as_str() else {
        return Ok(());
    };
    // Diff review round 1: what git refuses in a branch name is refused, nothing else (`+` and
    // letters beyond ASCII are names GitHub's default branch may have); it is shown escaped and
    // sent in a path escaped.
    let ref_char = |c: char| !c.is_control() && !c.is_whitespace() && !"~^:?*[\\".contains(c);
    if branch.is_empty()
        || branch.len() > 255
        || branch.starts_with('-')
        || !branch.chars().all(ref_char)
    {
        return Err(bad("the branch is not a plain branch name"));
    }
    record["branch"] = branch.into();
    if let Some(why) = args["pull_unread"].as_str() {
        let why: String = super::setup::shown(why).chars().take(512).collect();
        record["pull_unread"] = why.into();
    }
    let checks = &args["checks"];
    if !checks.is_null() {
        let value = super::setup::text(checks, "value");
        let kept =
            |n: &&str| !n.contains(',') && super::required_checks::value(n).as_deref() == Ok(*n);
        let names = super::setup::parts(value);
        if names.is_empty() || !names.iter().all(kept) || !checks["had"].is_string() {
            return Err(bad("the checks are not names required_checks keeps"));
        }
        record["checks"] = json!({"value": value, "had": super::setup::text(checks, "had")});
    }
    if args["ruleset"] == json!(true) {
        record["ruleset"] = true.into();
    }
    let pull = &args["pull"];
    if pull.is_null() {
        return Ok(());
    }
    let token =
        |v: &str, ok: &dyn Fn(char) -> bool| !v.is_empty() && v.len() <= 128 && v.chars().all(ok);
    let commit = super::setup::text(args, "commit");
    let commit_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if !token(commit, &commit_char) {
        return Err(bad("the commit is not a plain id"));
    }
    let signers = match &pull["signers"] {
        Value::Null => Value::Null,
        Value::String(id) if token(id, &|c: char| c.is_ascii_graphic()) => json!(id),
        _ => return Err(bad("the signers file's id is not a plain id")),
    };
    let trust_list = match &pull["trust_list"] {
        Value::Null => Value::Null,
        Value::Array(list) => {
            let mut paths = Vec::new();
            for p in list {
                match p.as_str() {
                    Some(p) if super::design_approval::plain(p) && !p.starts_with('#') => {
                        paths.push(p)
                    }
                    _ => return Err(bad("a trust path is not a plain path")),
                }
            }
            json!(paths)
        }
        _ => return Err(bad("the trust list is not a list")),
    };
    // Issue 2396: where the trust list is put; a record with none says `.github/`.
    let trust_file = match &pull["trust_file"] {
        Value::Null => Value::Null,
        Value::String(p) if super::design_approval::TRUST_FILES.contains(&p.as_str()) => json!(p),
        _ => return Err(bad("the trust list's place is not one of makiba's")),
    };
    let line = match super::setup::text(pull, "line") {
        l @ ("missing" | "unknown" | "present") => l,
        _ => return Err(bad("the signers line is missing, unknown or present")),
    };
    record["commit"] = commit.into();
    record["pull"] = json!({"trust_list": trust_list, "trust_file": trust_file, "signers": signers, "line": line});
    Ok(())
}

/// Issue 1584: the door's half of the secretary's `project` with `prepare`: refuse at once, or
/// record the command `setup`, `accepted`, which `makibad`'s project pass carries out. The
/// `project` request itself is recorded `done`: nothing here is a registration.
pub(super) fn setup_request(w: &StateWriter, role: Role, actor: &str, args: &Value) -> Response {
    if role != Role::Secretary {
        return Err(refuse(
            ErrorKind::Denied,
            "only the secretary asks for a preparation",
            "the person prepares a repository with makiba setup",
        ));
    }
    let repo = str_arg(args, "repo")?;
    if super::project::parse_repo(repo).is_none() {
        return Err(usage(format!(
            "repo is OWNER/NAME of a GitHub repository, not {repo:?}"
        )));
    }
    if !args["hosts"].is_null() {
        return Err(usage("a preparation takes no hosts: makibad reads them"));
    }
    let slug = match &args["slug"] {
        Value::Null => None,
        _ => Some(str_arg(args, "slug")?),
    };
    if let Some(s) = slug {
        plain_name("slug", s)?;
    }
    let under_way: bool = w
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'setup' AND status = 'accepted'
                              AND lower(json_extract(args_json, '$.repo')) = lower(?1))",
            [repo],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if under_way {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("{repo} is being prepared already"),
            "wait for the notice that it is ready",
        ));
    }
    let answer = json!({"repo": repo, "slug": slug, "status": "accepted"});
    let request = json!({"repo": repo, "slug": slug});
    let accepted: Response = Ok(answer.clone());
    insert_command(w, actor, "setup", &request, None, "accepted", &accepted)
        .ok_or_else(|| internal("the setup command was not recorded"))?;
    Ok(answer)
}

/// Keep the checked proposal `record` that `makibad` read at the secretary's request: its read
/// number.
pub(in crate::daemon) fn keep_asked_setup(
    w: &StateWriter,
    record: &Value,
) -> crate::db::Result<i64> {
    write_event(w, "setup_proposed", AGENT_SECRETARY, None, record)
}

/// The kept proposal `read` of the request's repository: `stale` when it is not the current one,
/// `conflict` when the request names another slug or it can no longer be applied as it shows.
fn setup_asked_read(w: &StateWriter, args: &Value) -> Result<Value, DoorError> {
    let repo = super::setup::text(args, "repo");
    let read = args["read"]
        .as_i64()
        .ok_or_else(|| usage("the argument read (a number) is missing"))?;
    let word = crate::shell::word(&super::setup::shown(repo));
    let again = format!("run makiba setup {word} again");
    let record = setup_kept(w.conn())
        .map_err(internal)?
        .into_iter()
        .find(|r| {
            r["read"] == json!(read) && super::setup::text(r, "repo").eq_ignore_ascii_case(repo)
        })
        .ok_or_else(|| {
            let repo = super::setup::shown(repo);
            let why = format!("setup read {read} of {repo} is not current: {again}");
            refuse(ErrorKind::Stale, why, "")
        })?;
    let conflict = |why: String| refuse(ErrorKind::Conflict, format!("{why}: {again}"), "");
    if let Some(slug) = args["slug"].as_str()
        && record["slug"] != json!(slug)
    {
        let slug = super::setup::shown(slug);
        return Err(conflict(format!(
            "setup read {read} is not of the slug {slug}"
        )));
    }
    match setup_blocked(w.conn(), &record).map_err(internal)? {
        Some("fetching") => Err(conflict(format!(
            "project {} is being fetched already",
            super::setup::text(&record, "slug")
        ))),
        Some(_) => Err(conflict(format!(
            "settings changed since setup read {read} was made; nothing set"
        ))),
        None => Ok(record),
    }
}

/// The answer `v` names to how much the person is asked (Issue 1726), as `setup::ASKING` holds it.
pub(super) fn asking_of(v: &Value) -> Option<(&'static str, &'static str, &'static str)> {
    super::setup::ASKING
        .into_iter()
        .find(|(name, ..)| *v == json!(name))
}

/// Set the project's `settings`, what an answer stands for, as `config set` does.
pub(super) fn set_asking(
    w: &StateWriter,
    actor: &str,
    project: &str,
    settings: &[(&str, &str)],
) -> crate::db::Result<()> {
    for (key, value) in settings {
        write_event(
            w,
            "config_set",
            actor,
            None,
            &json!({"project": project, "key": key, "value": value}),
        )?;
        let body = format!("The person set {key} of project {project} to {value:?}.");
        person_act(w, None, &body)?;
    }
    Ok(())
}

/// At the registration of `repo` as project `slug`: while its `merge_approval_mode` was never set,
/// set what the person last answered in `setup` for this repository under this name. The answer is
/// in the `project` command `setup` recorded; only one the person's key sent and the door took counts, whatever
/// another's request holds. A fetch that failed keeps it for the next. A phase the person set since
/// the answer stays.
pub(in crate::daemon) fn set_kept_asking(
    w: &StateWriter,
    slug: &str,
    repo: &str,
) -> crate::db::Result<()> {
    if super::language::get(w.conn(), slug, super::gate::MODE_KEY)?.is_some() {
        return Ok(());
    }
    let person = crate::spec::AGENT_PERSON;
    let sent: Vec<(i64, String)> = {
        let mut q = w.conn().prepare(
            "SELECT id, args_json FROM commands WHERE verb = 'project' AND actor = ?1
             ORDER BY id DESC",
        )?;
        q.query_map([person], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut answer = None;
    for (id, args) in sent {
        let a: Value = serde_json::from_str(&args).unwrap_or_default();
        let here =
            a["slug"] == json!(slug) && super::setup::text(&a, "repo").eq_ignore_ascii_case(repo);
        let Some(found) = asking_of(&a["asking"]).filter(|_| here) else {
            continue;
        };
        // Both a request the door refused and a fetch that failed end `failed`: only the event of
        // its receipt tells them apart.
        let accepted: bool = w.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'command_received'
               AND json_extract(payload_json, '$.command_id') = ?1
               AND json_extract(payload_json, '$.status') = 'accepted')",
            [id],
            |r| r.get(0),
        )?;
        if accepted {
            answer = Some((found, a["read"].clone()));
            break;
        }
    }
    let Some(((_, mode, phase), read)) = answer else {
        return Ok(());
    };
    let mut settings = vec![(super::gate::MODE_KEY, mode)];
    if !phase_set_since(w.conn(), slug, &read)? {
        settings.push((PHASE_KEY, phase));
    }
    set_asking(w, person, slug, &settings)
}

/// Whether the phase of `project` was set after the setup read `read` was kept; with no read, at
/// any time.
fn phase_set_since(conn: &Connection, project: &str, read: &Value) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'config_set' AND id > ?1
           AND json_extract(payload_json, '$.project') = ?2
           AND json_extract(payload_json, '$.key') = ?3)",
        params![read.as_i64().unwrap_or_default(), project, PHASE_KEY],
        |r| r.get(0),
    )
}

/// Whether the person set how much they are asked on `project` while `setup` asked: its mode, or
/// its phase since the read `read` was kept.
fn asking_changed(conn: &Connection, project: &str, read: &Value) -> rusqlite::Result<bool> {
    Ok(
        super::language::get(conn, project, super::gate::MODE_KEY)?.is_some()
            || phase_set_since(conn, project, read)?,
    )
}

/// Issue 1996: the `read_paths` value a kept read sets, `None` when it drafts no new group: the
/// spellings it was read with, then each entry of its groups (`read_scope::GROUPS`) not already
/// there. A group no table names, or an entry `read_scope::crossing` refuses in makibad's home as
/// it stands now, refuses the whole read.
fn setup_reads(record: &Value) -> Result<Option<String>, DoorError> {
    use crate::agents::read_scope;
    let groups = super::setup::new_reads(record);
    if groups.is_empty() {
        return Ok(None);
    }
    let home = read_scope::home().ok_or_else(|| {
        refuse(
            ErrorKind::Unavailable,
            "no home folder is known: the tool groups' folders are read in it; nothing set",
            "",
        )
    })?;
    let mut value: Vec<String> = super::setup::parts(super::setup::text(record, "reads_read"))
        .into_iter()
        .map(String::from)
        .collect();
    for g in groups {
        let entries = read_scope::paths_of(g).ok_or_else(|| {
            refuse(
                ErrorKind::Conflict,
                format!("{g:?} is no tool group; nothing set"),
                "",
            )
        })?;
        for e in entries {
            let s = read_scope::spelled(e);
            if let Some(why) = read_scope::crossing(&s, &home) {
                return Err(refuse(
                    ErrorKind::Conflict,
                    format!("{why}; nothing set"),
                    "",
                ));
            }
            if !value.contains(&s) {
                value.push(s);
            }
        }
    }
    Ok(Some(value.join(",")))
}

/// The door's `setup` (the person's alone: no other role lists the verb), in its transaction:
/// `propose` keeps a record and answers its read number, `show` answers a current one, `apply`
/// sets what it holds. An error rolls all of it back.
pub(super) fn setup_verb(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let event =
        |kind: &str, payload: &Value| write_event(w, kind, actor, None, payload).map_err(internal);
    match super::setup::text(args, "action") {
        "propose" => {
            let read = event("setup_proposed", &setup_checked(args)?)?;
            // Issue 1726: this door takes `asking` at `apply`. A command asks only a door that does.
            // Issue 1868: its `required_checks` set compares `expect`; a command proposes the
            // checks only to a door that does.
            // Issue 2327: and `repository_mode`, likewise.
            Ok(json!({"read": read, "asking": true, "checks_expect": true,
                      "repository_mode": true}))
        }
        "show" => setup_asked_read(w, args),
        "apply" => {
            let record = setup_asked_read(w, args)?;
            let (repo, slug) = (
                super::setup::text(&record, "repo"),
                super::setup::text(&record, "slug"),
            );
            let asking = match &args["asking"] {
                Value::Null => None,
                v => Some(asking_of(v).ok_or_else(|| usage("no such asking"))?),
            };
            // Issue 2327: asked once; one set since this setup began is not replaced.
            let mode = match &args["repository_mode"] {
                Value::Null => None,
                v => Some(
                    super::settings::REPOSITORY_MODES
                        .into_iter()
                        .find(|m| *v == json!(m))
                        .ok_or_else(|| usage("no such repository_mode"))?,
                ),
            };
            if mode.is_some()
                && super::language::get(w.conn(), slug, super::settings::REPOSITORY_MODE_KEY)
                    .map_err(internal)?
                    .is_some()
            {
                let why = "the repository mode was set since this setup began; nothing set";
                return Err(refuse(ErrorKind::Conflict, why, ""));
            }
            if asking.is_some()
                && asking_changed(w.conn(), slug, &record["read"]).map_err(internal)?
            {
                let why = "how much you are asked was set since this setup began; nothing set";
                return Err(refuse(ErrorKind::Conflict, why, ""));
            }
            // A project name still to be chosen has nothing to set it on.
            // Issue 1865: a read whose items are all applied after the door's (`setup::after_lines`)
            // is applied here with nothing set.
            if super::setup::item_lines(&record).is_empty()
                && super::setup::after_lines(&record).is_empty()
                && ((asking.is_none() && mode.is_none()) || slug.is_empty())
            {
                return Err(refuse(ErrorKind::Conflict, "nothing to apply", ""));
            }
            // Issue 1996: the tool groups' paths, each asked against the lines in makibad's home
            // as it stands now, before anything is set: one that crosses refuses the whole read.
            let reads = setup_reads(&record)?;
            let set = |key: &str, project: Option<&str>, value: String, had: &str| {
                let mut args = json!({"action": "set", "key": key, "value": value, "expect": had});
                if let Some(p) = project {
                    args["project"] = p.into();
                }
                config(w, actor, &args, None)
            };
            if record["add_owner"] == json!(true) {
                let had = super::setup::text(&record, "owners_read");
                let value = super::setup::with(had, &[&super::setup::owner_of(&record)]);
                set(super::project::OWNERS_KEY, None, value, had)?;
            }
            if record["register"] == json!(true) {
                let accepted: Response = Ok(super::project::accept(
                    w,
                    Role::Person,
                    actor,
                    slug,
                    repo,
                    None,
                    &[],
                )?);
                // The `project` command `makibad`'s fetch pass carries out.
                let ci_reported = record["ci_reported"] == json!(true);
                let mut request = json!({"slug": slug, "repo": repo, "ci_reported": ci_reported});
                // Issue 1726: set once the project is registered (`set_kept_asking`).
                if let Some((name, ..)) = asking {
                    request["asking"] = name.into();
                    request["read"] = record["read"].clone();
                }
                insert_command(w, actor, "project", &request, None, "accepted", &accepted)
                    .ok_or_else(|| internal("the project command was not recorded"))?;
            } else if let Some((_, mode, phase)) = asking {
                let settings = [(super::gate::MODE_KEY, mode), (PHASE_KEY, phase)];
                set_asking(w, actor, slug, &settings).map_err(internal)?;
            }
            if let Some(m) = mode {
                // Stored by slug, as the person's `config set` does, also before the project is
                // fetched: the setting is read by name.
                let settings = [(super::settings::REPOSITORY_MODE_KEY, m)];
                set_asking(w, actor, slug, &settings).map_err(internal)?;
            }
            let new = super::setup::new_hosts(&record);
            if !new.is_empty() {
                let had = super::setup::text(&record, "hosts_read");
                set(
                    super::project::HOSTS_KEY,
                    Some(slug),
                    super::setup::with(had, &new),
                    had,
                )?;
            }
            if let Some(value) = reads {
                let had = super::setup::text(&record, "reads_read");
                if setup_setting(w.conn(), slug, super::project::READS_KEY).map_err(internal)?
                    != had
                {
                    let why = format!(
                        "{} of {slug} changed since this setup read it; nothing set",
                        super::project::READS_KEY
                    );
                    return Err(refuse(ErrorKind::Conflict, why, ""));
                }
                super::project::set_reads(w, actor, slug, &value).map_err(internal)?;
            }
            let read = &record["read"];
            event("setup_applied", &json!({"repo": repo, "read": read}))?;
            Ok(json!({"repo": repo, "read": read}))
        }
        other => Err(usage(format!(
            "action is propose, show or apply, not {other:?}"
        ))),
    }
}
