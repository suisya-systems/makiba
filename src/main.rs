use clap::Parser;
use makiba::cli::{Command, Makiba};
use std::process::ExitCode;

fn main() -> ExitCode {
    // Started by an agent's Claude Code, by the name of a link (Issue 2724). Before the arguments
    // are read as text: a command need not be UTF-8.
    let mut given = std::env::args_os();
    let name = given.next();
    if makiba::agents::agent_shell::called(name.as_deref()) {
        return makiba::agents::agent_shell::main(&given.collect::<Vec<_>>());
    }
    // Started by a worker's shell under the name of a build or test program (Issue 2793).
    if let Some(program) = makiba::agents::turn::called(name.as_deref()) {
        return makiba::agents::turn::main(program, &given.collect::<Vec<_>>());
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Not the person's verbs: started by makiba itself and by Claude Code (spec section 14).
    match args.first().map(String::as_str) {
        Some("daemon") => return makiba::daemon::main(),
        Some("channel") => return makiba::channel::main(&args[1..]),
        Some("hook") => return makiba::hooks::main(&args[1..]),
        _ => {}
    }
    // Nor is the run `makibad` starts for an upgrade, nor a release's check of itself.
    if let Some(code) = makiba::upgrade::internal(&args) {
        return code;
    }
    // Issue 1895: `makiba` alone names `up` before the help until makibad has made its ledger. A
    // ledger that cannot be looked for is not called missing.
    if args.is_empty()
        && matches!(
            makiba::daemon::state_dir().join("state.db").try_exists(),
            Ok(false)
        )
    {
        eprintln!("makiba: next, in your own login shell, run: makiba up");
    }
    let parsed = match Makiba::try_parse_from(std::env::args()) {
        Ok(m) => m,
        Err(e) => {
            let _ = e.print();
            return makiba::cli::exit(e.exit_code());
        }
    };
    // Issue 1201: the operator's command refuses the person's local verbs itself.
    match makiba::cli::acting_operator() {
        Err(e) => {
            eprintln!("makiba: usage: {e}");
            return makiba::cli::exit(makiba::spec::ErrorKind::Usage.exit_code());
        }
        Ok(true) => {
            if let Some(verb) = makiba::cli::operator_refused_local(&parsed.verb) {
                eprintln!("makiba: denied: the operator may not {verb}: the person keeps it");
                eprintln!("the person runs it in their own shell");
                return makiba::cli::exit(makiba::spec::ErrorKind::Denied.exit_code());
            }
        }
        Ok(false) => {}
    }
    match parsed.verb {
        Command::Up { .. } => makiba::up::main(&args[1..]),
        Command::Down { .. } => makiba::down::main(&args[1..]),
        Command::Upgrade { release } => makiba::upgrade::main(release.as_deref()),
        Command::Base { .. } => makiba::base::upgrade::main(&args[1..]),
        Command::Doctor => makiba::doctor::main(),
        Command::Status {
            json,
            usage_week,
            usage_from,
            usage_to,
        } => {
            let asked = usage_week || usage_from.is_some() || usage_to.is_some();
            let period = asked.then_some(makiba::daemon::usage::PeriodAsk {
                from: usage_from,
                to: usage_to,
            });
            makiba::status_local::main(json, period)
        }
        Command::Events {
            after,
            limit,
            task,
            json,
        } => makiba::status_local::events_main(after, limit, task.as_deref(), json),
        Command::HolderCost { from, to, json } => makiba::holder_cost::main(from, to, json),
        Command::Metrics { from, to, json } => {
            makiba::metrics::main(from.as_deref(), to.as_deref(), json)
        }
        Command::Move { action, file } => makiba::move_org::main(&action, &file),
        Command::Screen {
            part,
            task,
            control,
            typed,
            lang,
            sample,
            page,
        } => makiba::screen_verb::main(&part, task, control, typed, lang, sample, page),
        Command::ApprovalKey { operator: true, .. } => makiba::up::operator_key_make_main(),
        Command::ApprovalKey { make: true, .. } => makiba::up::approval_key_make_main(),
        Command::ApprovalKey { make: false, .. } => makiba::cli::approval_key_main(),
        Command::Restart => makiba::restart::main(),
        Command::Setup {
            repo,
            slug,
            read,
            yes,
        } => makiba::cli::setup_main(&repo, slug.as_deref(), read, yes),
        other => makiba::cli::main(other),
    }
}
