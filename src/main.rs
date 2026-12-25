#![cfg_attr(test, allow(clippy::disallowed_methods))]

mod approval;
mod artifacts;
mod base_pass;
mod blockers;
mod bundle;
mod candidate;
mod chain;
mod changelog_render;
mod check_timings;
mod child_command;
mod commands;
mod config;
mod confinement;
mod context;
mod coordinate;
mod correspondence;
mod custody;
mod declarations;
mod delivery_closure;
mod exclusive;
mod explain;
mod extent;
mod feed;
mod forge;
mod forge_ingest;
mod forge_observation;
mod forge_round_trip;
mod forge_view;
mod gate_budget;
mod gate_concurrency;
mod gate_diagnostics;
mod gate_overruns;
mod gate_raise;
mod gate_suspension;
mod gate_trailers;
mod gate_work;
mod gates;
mod git_health;
mod gitio;
mod guide;
#[cfg(test)]
mod harness_entry;
mod host;
mod ids;
mod import_authorization;
mod inbox;
mod instruction_counter;
mod intake;
mod integration;
mod interruption;
mod journal;
mod journal_exchange;
mod landing;
mod model;
mod operation_output;
mod operator_corrections;
mod perf;
mod policy;
mod process_group;
mod project;
mod project_command;
mod provisional;
mod received_evidence;
mod registry;
mod relations;
mod render;
mod replica;
mod retention;
mod review_authors;
mod review_clearance;
mod review_context;
mod review_guards;
mod review_independence;
mod review_ladder;
mod rewrite;
mod scope_drift;
mod selection;
mod session_store;
mod siblings;
mod slots;
mod state;
mod status;
mod store;
mod style;
mod terminal;
mod trailers;
mod verification_output;
mod verification_timing;
mod warm_worktree;
mod workspace_cli;
mod worktree_usage;
use workspace_cli::WorkspaceCmd;

use anyhow::{bail, Context, Result};
use clap::parser::ValueSource;
use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand};
use commands::{fork, AnchorArgs, Ctx, ListFormat, QueryArgs};
use model::{
    ActorSource, DebtImportance, DebtMissing, DispositionStatus, ExternalVerdict, GateEvent,
    MessageSeverity, MessageType, ProbePhase, ReviewCause, ReviewQualifier, RunOutcome, Severity,
    Side, Verdict, VerdictRelationKind, VerifyResult,
};
use std::path::{Path, PathBuf};

mod cli;
mod cli_parse;
mod cli_subcommands;
mod dispatch;
mod role_refusal;
pub(crate) use cli::*;
use cli_parse::*;
use cli_subcommands::*;
use dispatch::*;
use role_refusal::*;

fn main() {
    // Rust ignores SIGPIPE by default, so a downstream reader closing the
    // pipe (`arc list --format compact | head`) surfaces as a panic on the
    // next write instead of a clean exit. arc is a pipeline citizen and must
    // die silently like git or cat, so restore the default SIGPIPE
    // disposition before any output can be produced.
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    unsafe {
        signal(SIGPIPE, SIG_DFL);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(slots::HOLDER)) {
        slots::holder_main();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(exclusive::WAITER)) {
        exclusive::waiter_main();
    }
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(message) = retired_verb_refusal(&raw_args) {
        eprintln!("error: {message}");
        std::process::exit(2);
    }
    gate_work::begin_invocation();
    perf::start();
    let invocation = (|| -> Result<()> {
        let cwd = gitio::invocation_directory(&std::env::current_dir()?)?;
        std::env::set_current_dir(cwd)?;
        Ok(())
    })();
    if let Err(error) = invocation {
        eprintln!("error: {error:#}");
        perf::emit(perf::Outcome::Error, Some(1));
        std::process::exit(1);
    }

    let parsed = match parse_cli() {
        Ok(parsed) => parsed,
        Err(error) => {
            let args: Vec<String> = std::env::args_os()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            match format_usage_error(&error, &args, &cli_command()) {
                Some(message) => {
                    eprint!("{message}");
                }
                None => {
                    error.print().ok();
                }
            }
            let code = error.exit_code();
            perf::emit(
                if code == 0 {
                    perf::Outcome::Exited
                } else {
                    perf::Outcome::Usage
                },
                Some(code),
            );
            std::process::exit(code);
        }
    };
    let ParsedCli {
        cli,
        reads_only,
        json_requested,
    } = parsed;
    let get_selector = cli.get.clone();
    let fields_selector = cli.fields.clone();
    if let Some(reason) = selector_refusal(
        &cli.cmd,
        get_selector.as_deref(),
        fields_selector.as_deref(),
        reads_only,
        json_requested,
    ) {
        eprintln!("error: {reason}");
        perf::emit(perf::Outcome::Usage, Some(2));
        std::process::exit(2);
    }
    let allow_ndjson = is_allow_ndjson(&cli.cmd);
    let result = if get_selector.is_some() || fields_selector.is_some() {
        match capture_stdout(|| run(cli, reads_only)) {
            Ok((outcome, captured)) => outcome.and_then(|code| {
                match project::select_bytes(
                    &captured,
                    get_selector.as_deref(),
                    fields_selector.as_deref(),
                    allow_ndjson,
                    code,
                )? {
                    project::SelectedBytes::Lines(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                        Ok(code)
                    }
                    project::SelectedBytes::EmptyNonZero => Ok(code),
                    project::SelectedBytes::NotJson(reason) => {
                        eprintln!("error: {reason}");
                        Ok(if code != 0 { code } else { 2 })
                    }
                }
            }),
            Err(error) => Err(error),
        }
    } else {
        run(cli, reads_only)
    };
    gitio::close_object_readers();
    store::write_read_counts();
    // A command may have reported an interrupted child as one failure among
    // others and gone on; the signal still ends arc.
    let result = result.and_then(|code| interruption::check().map(|()| code).map_err(Into::into));
    match result {
        Ok(code) => {
            perf::emit(perf::Outcome::Exited, Some(code));
            std::process::exit(code)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            if let Some(interrupted) = e.downcast_ref::<interruption::Interrupted>() {
                perf::emit(perf::Outcome::Interrupted, Some(interrupted.exit_code()));
                interrupted.end_process();
            }
            let refused = e.downcast_ref::<import_authorization::Refusal>().is_some();
            if refused {
                eprintln!("Read: arc guide replicas");
            }
            let code = if refused { 18 } else { 1 };
            perf::emit(perf::Outcome::Error, Some(code));
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
