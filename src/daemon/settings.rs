//! The settings (Issue 1729): the one list of what `config` takes, and what the screen shows of
//! each. A key `config` knows is an entry here, and every entry that is not [`Kind::Hidden`] is a
//! row of the screen's settings, so a new setting appears there by itself; its words are the rows
//! `setting.<key>` and `setting.<key>.does` of `roles/locale/screen/` (and `.confirm`, when it
//! loosens what the person is asked).

use rusqlite::Connection;
use serde_json::{Value, json};

/// How much the person is asked about a project's work: `setup::ASKING`, over the project's
/// `merge_approval_mode` and `phase`.
pub const ASKING_KEY: &str = "asking";
/// How many workers run at once.
pub const CAPACITY_KEY: &str = "max_concurrent_workers";
/// How many minutes the person must have been idle before a renewal of the secretary goes on
/// (Issue 1978).
pub const RENEW_IDLE_KEY: &str = "renew_idle_minutes";
/// The minutes when the person set none.
pub const RENEW_IDLE_DEFAULT: u32 = 5;
/// After how many minutes in which an approved range started nothing the secretary is told (Issue
/// 2933), and after how many more the person is asked: 60 and 180 when never set.
pub const IDLE_SECRETARY_KEY: &str = "range_idle_minutes";
pub const IDLE_PERSON_KEY: &str = "range_idle_person_minutes";
/// Whether makibad keeps a triage lane of the project running (Issue 2151): `on` or `off`, off
/// when never set. Setting it `on` is the person's approval of the lane (`belt::keep_setting_lanes`).
pub const TRIAGE_LANE_KEY: &str = "triage_lane";
/// Its value when never set.
pub const TRIAGE_LANE_DEFAULT: &str = "off";

/// How many runs of a project's triage lane count at once (Issue 2403): a whole number from 1 to
/// `max_concurrent_workers`, 1 when never set. The person's alone; the lane the setting
/// `triage_lane` keeps runs with that `at_once`. `config` takes it before the list below, as it
/// does a project's generators: it has no screen row yet.
pub const TRIAGE_LANES_KEY: &str = "triage_lanes";
/// Its value when never set.
pub const TRIAGE_LANES_DEFAULT: i64 = 1;

/// The GitHub accounts a project takes Issues and comments from (Issue 2884): numeric ids joined
/// by commas. Never set, it is the one account makibad recorded as its own
/// (`issue_authors::in_force`). The person's alone; no screen row yet.
pub const ISSUE_AUTHORS_KEY: &str = "issue_authors";

/// Issue 2327: whether makiba proposes changes to a project's repository settings (`adapt`) or
/// works within what they are (`limits`). Never inferred: unset until the person chooses.
pub const REPOSITORY_MODE_KEY: &str = "repository_mode";

/// The values of [`REPOSITORY_MODE_KEY`], in the order setup asks them.
pub const REPOSITORY_MODES: [&str; 2] = ["adapt", "limits"];

pub enum Kind {
    /// One of these values; the words of a value are the row of this prefix and the value.
    Choice(fn() -> Vec<&'static str>, &'static str),
    /// A comma list; the row that says how to type it.
    List(&'static str),
    /// The path of a program; the row that says how to type it.
    Path(&'static str),
    /// A whole number from 1; the row that says how to type it.
    Number(&'static str),
    /// `config` takes it, the screen shows no row of it.
    Hidden,
}

/// What of a setting loosens what the person is asked.
pub enum Loosens {
    Nothing,
    Any,
    Values(&'static [&'static str]),
}

pub struct Setting {
    pub key: &'static str,
    /// A project's, else the organization's.
    pub per_project: bool,
    /// Issue 2419: a project's that the organization also sets, as the default of the projects
    /// that set none: a row of the organization's and a row per project.
    pub org_default: bool,
    pub kind: Kind,
    /// One a person really changes, apart from the rest.
    pub main: bool,
    pub loosens: Loosens,
}

const fn setting(key: &'static str, per_project: bool, kind: Kind, main: bool) -> Setting {
    Setting {
        key,
        per_project,
        org_default: false,
        kind,
        main,
        loosens: Loosens::Nothing,
    }
}

/// Issue 2419: a setting of each project with the organization's as its default.
const fn with_org_default(mut s: Setting) -> Setting {
    s.per_project = true;
    s.org_default = true;
    s
}

const fn loosening(mut s: Setting, loosens: Loosens) -> Setting {
    s.loosens = loosens;
    s
}

fn conversation() -> Vec<&'static str> {
    super::language::codes(super::language::CONVERSATION)
}

fn artifact() -> Vec<&'static str> {
    super::language::codes(super::language::ARTIFACT)
}

fn asking() -> Vec<&'static str> {
    super::setup::ASKING
        .iter()
        .map(|(name, ..)| *name)
        .collect()
}

fn repository_modes() -> Vec<&'static str> {
    REPOSITORY_MODES.to_vec()
}

fn on_off() -> Vec<&'static str> {
    vec!["on", "off"]
}

const LANG: &str = "settings.lang.";

/// Every setting `config` knows (spec section 12).
pub static SETTINGS: [Setting; 19] = [
    setting(
        CAPACITY_KEY,
        false,
        Kind::Number("settings.hint.number"),
        true,
    ),
    setting(
        RENEW_IDLE_KEY,
        false,
        Kind::Number("settings.hint.number"),
        false,
    ),
    setting(
        IDLE_SECRETARY_KEY,
        false,
        Kind::Number("settings.hint.number"),
        false,
    ),
    setting(
        IDLE_PERSON_KEY,
        false,
        Kind::Number("settings.hint.number"),
        false,
    ),
    // The screen shows it and the phase as the one setting `asking`.
    setting(super::gate::MODE_KEY, true, Kind::Hidden, false),
    setting(
        "conversation_language",
        false,
        Kind::Choice(conversation, LANG),
        true,
    ),
    setting(
        "artifact_language",
        true,
        Kind::Choice(artifact, LANG),
        true,
    ),
    loosening(
        setting(
            super::project::OWNERS_KEY,
            false,
            Kind::List("settings.hint.list"),
            false,
        ),
        Loosens::Any,
    ),
    loosening(
        setting(
            super::project::HOSTS_KEY,
            true,
            Kind::List("settings.hint.list"),
            false,
        ),
        Loosens::Any,
    ),
    setting(
        super::call::KEY,
        false,
        Kind::Path("settings.hint.path"),
        true,
    ),
    loosening(
        setting(
            super::required_checks::KEY,
            true,
            Kind::List("settings.hint.checks"),
            false,
        ),
        Loosens::Any,
    ),
    setting(super::door::PHASE_KEY, true, Kind::Hidden, false),
    // A mark of what the person has looked at, not a setting.
    setting(super::door::PHASE_SEEN_KEY, true, Kind::Hidden, false),
    loosening(
        setting(ASKING_KEY, true, Kind::Choice(asking, "asking."), true),
        Loosens::Values(&["flagged", "fewest"]),
    ),
    setting(
        REPOSITORY_MODE_KEY,
        true,
        Kind::Choice(repository_modes, "setting.repository_mode."),
        true,
    ),
    // Issue 2151: `on` starts work with no range approval of the person's.
    loosening(
        setting(
            TRIAGE_LANE_KEY,
            true,
            Kind::Choice(on_off, "setting.triage_lane."),
            true,
        ),
        Loosens::Values(&["on"]),
    ),
    // Issue 2419: the most review rounds of a task without the person's yes; raising one asks
    // the person less.
    loosening(
        with_org_default(setting(
            super::review::DIFF_MAX_KEY,
            true,
            Kind::Number("settings.hint.number"),
            false,
        )),
        Loosens::Any,
    ),
    loosening(
        with_org_default(setting(
            super::review::DESIGN_MAX_KEY,
            true,
            Kind::Number("settings.hint.number"),
            false,
        )),
        Loosens::Any,
    ),
    // The paths the person named for the secretary to read (Issue 2011); no screen row yet.
    setting(
        crate::hooks::secretary_reads::PATHS_KEY,
        false,
        Kind::Hidden,
        false,
    ),
];

pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// The keys, as `config` names them.
pub fn keys() -> Vec<&'static str> {
    SETTINGS.iter().map(|s| s.key).collect()
}

/// The level of `setup::ASKING` that `mode` and the phase of `project` come to. Under `human` the
/// phase changes nothing.
pub fn asking_level(c: &Connection, project: &str, mode: &str) -> rusqlite::Result<&'static str> {
    let phase = super::door::project_phase(c, project)?;
    let of_mode = || super::setup::ASKING.iter().filter(|(_, m, _)| *m == mode);
    Ok(of_mode()
        .find(|(_, _, p)| *p == phase)
        .or_else(|| of_mode().next())
        .unwrap_or(&super::setup::ASKING[0])
        .0)
}

/// `settings[]` of the status read: each setting the screen shows, of the organization
/// and of each of `projects`, with its value now (null when not set or not known) and whether one
/// is stored. `mode` is the one `makibad` recorded, and `running` whether it runs: what only
/// `makibad` knows is null when it does not, never this process's own environment.
pub fn read(
    c: &Connection,
    projects: &[String],
    mode: Option<&str>,
    running: bool,
) -> rusqlite::Result<Vec<Value>> {
    let mut out = Vec::new();
    let shown = |s: &&Setting| !matches!(s.kind, Kind::Hidden);
    for s in SETTINGS.iter().filter(shown).filter(|s| s.org_default) {
        let stored = super::language::get(c, "", s.key)?;
        let set = stored.is_some();
        out.push(json!({"project": null, "key": s.key, "value": stored, "set": set}));
    }
    for s in SETTINGS.iter().filter(shown).filter(|s| !s.per_project) {
        let stored = super::language::get(c, "", s.key)?;
        let set = stored.is_some();
        let value = match stored {
            // A number the person set is known whether or not makibad runs.
            _ if s.key == CAPACITY_KEY && !set && !running => Value::Null,
            _ if s.key == CAPACITY_KEY => json!(super::belt::recorded_capacity(c)?),
            v => json!(v),
        };
        out.push(json!({"project": null, "key": s.key, "value": value, "set": set}));
    }
    for p in projects {
        for s in SETTINGS.iter().filter(shown).filter(|s| s.per_project) {
            let (value, set) = if s.key == ASKING_KEY {
                let own = super::gate::set_mode(c, p)?;
                let level = own.or(mode).map(|m| asking_level(c, p, m)).transpose()?;
                (json!(level), own.is_some())
            } else if s.org_default {
                // The project's own, else the organization's, which it does not set by itself.
                let own = super::language::get(c, p, s.key)?;
                let set = own.is_some();
                let value = match own {
                    Some(v) => Some(v),
                    None => super::language::get(c, "", s.key)?,
                };
                (json!(value), set)
            } else {
                let stored = super::language::get(c, p, s.key)?;
                let set = stored.is_some();
                let unset = match s.key {
                    "artifact_language" => Some("en".to_string()),
                    TRIAGE_LANE_KEY => Some(TRIAGE_LANE_DEFAULT.to_string()),
                    _ => None,
                };
                (json!(stored.or(unset)), set)
            };
            out.push(json!({"project": p, "key": s.key, "value": value, "set": set}));
        }
    }
    Ok(out)
}
