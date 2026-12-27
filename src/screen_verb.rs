//! `makiba screen` (Issue 939, spec section 12): the screen's three entry points of
//! `src/screen.rs` for a frame outside the binary (docs/design/screen-home.md, section 3 C), each
//! as one JSON object that carries `interface` (`screen::INTERFACE`), read by name:
//!
//! - `model`: `{"interface", "model"}`, `screen::model` of what `makiba status --json` prints, at
//!   this process's clock.
//!   `model --sample` (Issue 2388) is `screen::model` of the made-up status of
//!   `screen_sample`, read from no `state.db`.
//!   `model --interface 4` (Issue 2836) is the model whose answer has a bound, in `screen_first`.
//! - `page --list <list>` (Issue 2832): one page of a list of the model, in `screen_page`.
//! - `entry --of <name> --id <id>` (Issue 2836): one entry of a list whole, for the person's shell,
//!   in `screen_first`.
//! - `history --task <t>`: `{"interface", "task", "history"}`, `screen::history` of every event of
//!   the task, read through `makiba events --json` page by page.
//! - `confirm --control <json> --typed <text>`: `{"interface", "line"}`, `screen::confirmed` of
//!   the control the frame showed and the text typed: the line, or null. It reads no file.
//!   A `setup` control (Issue 1580) takes no `--typed`: `screen::setup_line` reads the kept
//!   proposals and gives its line only while that read can still be applied.
//!
//! The language of `model` and `history` is `--lang`, the frame's switch, passed with each call
//! and read as makibad reads its environment's language (`ja_JP.UTF-8`, `JA` and `ja-JP` are `ja`);
//! without it, the `conversation_language` the status read resolves (screen.md section 6, row F).
//! `confirm` takes `--lang` and ignores it (a confirmation has no words), so a frame may pass it
//! with every call (Issue 980). It reads `state.db` read-only through `status_local`, writes nothing, needs no key, works when
//! `makibad` is down, and acts on nothing: no line carries `--via` (P17 outcome B).

use crate::cli::PageFlags;
use crate::screen::{self, INTERFACE, Words};
use crate::screen_first;
use crate::spec::ErrorKind;
use serde_json::{Value, json};
use std::path::Path;
use std::process::ExitCode;

/// How many events one read asks for (the read surface's own bound).
const PAGE: u32 = 1000;

/// What a call asks for, its arguments checked.
#[derive(Debug, PartialEq)]
pub enum Ask {
    Model {
        lang: Option<String>,
        /// The model of `screen_sample::status` (Issue 2388), read from no `state.db`.
        sample: bool,
    },
    History {
        task: String,
        lang: Option<String>,
    },
    /// `typed` is none only for a `setup` control, which waits for no typed text (Issue 1580).
    Confirm {
        control: Value,
        typed: Option<String>,
    },
}

/// `--lang` read as makibad reads its environment's language, a tag's `-` cut as well (Issue 986).
fn code_of(lang: String) -> String {
    crate::daemon::language::code(lang.split('-').next().unwrap_or(""))
}

/// The call of `part` (`page` is `screen_page`'s) with its flags, or why it is a usage error.
pub fn ask(
    part: &str,
    task: Option<String>,
    control: Option<String>,
    typed: Option<String>,
    lang: Option<String>,
    sample: bool,
) -> Result<Ask, String> {
    let not_for = |flag: &str| format!("{part} takes no {flag}");
    if sample && part != "model" {
        return Err(not_for("--sample"));
    }
    let lang = lang.map(code_of);
    match part {
        "model" => {
            if task.is_some() {
                return Err(not_for("--task"));
            }
            if control.is_some() || typed.is_some() {
                return Err(not_for("--control or --typed"));
            }
            Ok(Ask::Model { lang, sample })
        }
        "history" => {
            if control.is_some() || typed.is_some() {
                return Err(not_for("--control or --typed"));
            }
            let task = task.ok_or("history names a task with --task")?;
            Ok(Ask::History { task, lang })
        }
        "confirm" => {
            if task.is_some() {
                return Err(not_for("--task"));
            }
            let control = control.ok_or("confirm names the control shown with --control")?;
            let parsed: Result<Value, _> = serde_json::from_str(&control);
            let setup = parsed
                .as_ref()
                .is_ok_and(|c| c["confirm"]["act"] == "setup");
            if setup && typed.is_some() {
                return Err("a setup confirmation takes no --typed".into());
            }
            if !setup && typed.is_none() {
                return Err("confirm names the text typed with --typed".into());
            }
            let control = parsed.map_err(|e| format!("--control is not JSON: {e}"))?;
            if !control.is_object() {
                return Err("--control is not a JSON object".into());
            }
            Ok(Ask::Confirm { control, typed })
        }
        other => Err(format!(
            "no part {other:?}: model, page, entry, history or confirm"
        )),
    }
}

/// Every event of `task`, oldest first, through `status_local::events`.
pub(crate) fn events_of(path: &Path, task: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut after = 0;
    loop {
        let page = crate::status_local::events(path, after, Some(PAGE), Some(task))?;
        let events = page["events"].as_array().cloned().unwrap_or_default();
        let Some(last) = events.last().and_then(|e| e["id"].as_i64()) else {
            break;
        };
        let full = events.len() as u32 == PAGE;
        out.extend(events);
        if !full {
            break;
        }
        after = last;
    }
    Ok(out)
}

/// The words of `lang`, else of the conversation language the status read resolves.
fn words(path: &Path, lang: Option<String>) -> Result<Words, String> {
    let lang = match lang {
        Some(l) => l,
        None => crate::status_local::language_and_now(path)?.0,
    };
    Ok(Words::new(&lang))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The object a checked call prints.
pub fn answer(path: &Path, a: Ask) -> Result<Value, String> {
    Ok(match a {
        Ask::Model { lang, sample: true } => {
            let w = Words::new(lang.as_deref().unwrap_or("en"));
            json!({"interface": INTERFACE, "model": crate::screen_sample::model(&w)})
        }
        Ask::Model {
            lang,
            sample: false,
        } => {
            let mut status = crate::status_local::read(path)?;
            status["setups"] = crate::status_local::setups(path)?.into();
            status["requests"] = crate::status_local::requests(path)?.into();
            let w = match lang {
                Some(l) => Words::new(&l),
                None => Words::new(status["conversation_language"].as_str().unwrap_or("en")),
            };
            json!({"interface": INTERFACE, "model": screen::model(&status, now_ms(), &w)})
        }
        Ask::History { task, lang } => {
            let events = events_of(path, &task)?;
            let w = words(path, lang)?;
            json!({"interface": INTERFACE, "task": task, "history": screen::history(&events, &w)})
        }
        Ask::Confirm { control, typed } => {
            let line = match typed {
                Some(typed) => screen::confirmed(&control, &typed),
                None => screen::setup_line(&control, &crate::status_local::setups(path)?),
            };
            json!({"interface": INTERFACE, "line": line})
        }
    })
}

/// `makiba screen`: usage is exit 2; a `state.db` that cannot be read is exit 1. `page` has more
/// (`screen_page`).
pub fn main(
    part: &str,
    task: Option<String>,
    control: Option<String>,
    typed: Option<String>,
    lang: Option<String>,
    sample: bool,
    page: PageFlags,
) -> ExitCode {
    // Issue 2836: the model that is asked for by its interface.
    let first = part == "model" && page.interface.is_some();
    let asked = if part == "page" {
        if control.is_none() && typed.is_none() {
            return crate::screen_page::main(task, lang.map(code_of), sample, page);
        }
        Err("page takes no --control or --typed".into())
    } else if part == "entry" || first {
        let only = PageFlags {
            interface: Some(screen_first::INTERFACE),
            ..Default::default()
        };
        if task.is_some() || control.is_some() || typed.is_some() {
            Err(format!("{part} takes no --task, --control or --typed"))
        } else if !first {
            let made = screen_first::entry(lang.map(code_of), sample, &page);
            return crate::screen_page::finish(made);
        } else if page == only {
            let made = screen_first::answer(lang.map(code_of), sample);
            return crate::screen_page::finish(made);
        } else {
            Err("model takes --interface 4 and no flag of page".into())
        }
    } else if page != PageFlags::default() {
        Err(format!("{part} takes no flag of page"))
    } else {
        ask(part, task, control, typed, lang, sample)
    };
    let a = match asked {
        Ok(a) => a,
        Err(e) => {
            eprintln!("makiba screen: usage: {e}");
            return crate::cli::exit(ErrorKind::Usage.exit_code());
        }
    };
    let path = crate::daemon::state_dir().join("state.db");
    match answer(&path, a) {
        Ok(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("makiba screen: {e}");
            ExitCode::FAILURE
        }
    }
}
