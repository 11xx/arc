use super::*;

pub(super) fn parse_line_range(raw: &str) -> Result<(u64, u64), String> {
    let (from, to) = raw
        .split_once('-')
        .ok_or_else(|| format!("{raw:?} is not <from>-<to>"))?;
    let from: u64 = from
        .parse()
        .map_err(|_| format!("{from:?} is not a line number"))?;
    let to: u64 = to
        .parse()
        .map_err(|_| format!("{to:?} is not a line number"))?;
    if from == 0 || to < from {
        return Err(format!("{raw:?} is not a one-based, ascending range"));
    }
    Ok((from, to))
}

pub(super) fn nested_subcommand_path(typed: Option<&str>) -> Option<&'static str> {
    match typed {
        Some("dir") => Some("journal dir"),
        Some("note") => Some("journal note"),
        Some("append") => Some("journal append"),
        Some("open") => Some("journal open"),
        Some("consume") => Some("journal consume"),
        Some("reopen") => Some("journal reopen"),
        Some("archive") => Some("journal archive"),
        Some("stamp") => Some("journal stamp"),
        Some("lane") => Some("journal lane"),
        Some("discussion") => Some("journal discussion"),
        // Every kind is a verb under `arc journal`, so typing the kind at the
        // top level is the likeliest miss a cold session makes. The set is
        // closed, which makes this a lookup rather than a guess. Names that
        // are already top-level commands — `review`, `log`, `list`, `show` —
        // are deliberately absent: they resolve, and redirecting them would
        // be wrong.
        Some("feature-request") => Some("journal feature-request"),
        Some("todo") => Some("journal todo"),
        Some("handoff") => Some("journal handoff"),
        Some("plan") => Some("journal plan"),
        Some("conclusion") => Some("journal conclusion"),
        Some("decision") => Some("journal decision"),
        Some("memory") => Some("journal memory"),
        Some("question") => Some("journal question"),
        Some("questions") => Some("journal questions"),
        Some("answer") => Some("journal answer"),
        Some("suggest") => Some("journal suggest"),
        Some("position") => Some("journal position"),
        Some("evidence") => Some("journal evidence"),
        Some("pin") => Some("journal pin"),
        Some("unpin") => Some("journal unpin"),
        Some("pins") => Some("journal pins"),
        Some("render") => Some("journal render"),
        Some("published") => Some("journal published"),
        Some("source") => Some("journal source"),
        Some("source-attach") => Some("journal source-attach"),
        Some("install") => Some("hooks install"),
        Some("uninstall") => Some("hooks uninstall"),
        _ => None,
    }
}

pub(super) fn command_path(matches: &clap::ArgMatches) -> String {
    let mut names = Vec::new();
    let mut current = matches;
    while let Some((name, child)) = current.subcommand() {
        names.push(name);
        current = child;
    }
    names.join(" ")
}

pub(super) const SHORT_HELP_FOOTER: &str = "Identity/session options (--actor, --harness, --session, ...) and JSON selectors (--get, --fields): pass --help or see `arc guide identity-options`.";

/// The command tree. `--version` prints the release and, on a second line,
/// the build; `-V` prints the release alone.
pub(super) fn cli_command() -> clap::Command {
    let command = Cli::command();
    // The track-add leaf owns `--role`. Reuse the global execution-role
    // argument under a distinct flag there, preserving its id and environment.
    let execution_role = command
        .get_arguments()
        .find(|arg| arg.get_id() == "role")
        .expect("global execution role")
        .clone()
        .long("execution-role")
        .hide_short_help(false);
    let command = command.mut_subcommand("milestone", |milestone| {
        milestone.mut_subcommand("track", |track| {
            track.mut_subcommand("add", |add| add.arg(execution_role))
        })
    });
    instruction_help(command).long_version(format!(
        "{}\nbuild: {}",
        env!("CARGO_PKG_VERSION"),
        context::build_revision().label()
    ))
}

/// Summaries belong to listings; long help retains the complete contract.
pub(super) fn instruction_help(mut command: clap::Command) -> clap::Command {
    if let Some(about) = command.get_about().cloned() {
        if command.get_long_about().is_none() {
            command = command.long_about(about.clone());
        }
        let text = about.to_string();
        let summary = text
            .split(". ")
            .next()
            .unwrap_or(&text)
            .trim_end_matches('.');
        command = command.about(summary.to_string());
    }
    let existing_after = command.get_after_help().cloned();
    if command.get_after_long_help().is_none() {
        command = command.after_long_help(existing_after.clone().unwrap_or_default());
    }
    let short_after = match existing_after {
        Some(existing) if !existing.to_string().is_empty() => {
            format!("{existing}\n\n{SHORT_HELP_FOOTER}")
        }
        _ => SHORT_HELP_FOOTER.to_string(),
    };
    command = command.after_help(short_after);
    command = command.mut_args(|arg| arg.hide_env_values(true));
    command = command.mut_subcommands(instruction_help);
    command
}

/// A positive whole number of seconds, minutes or hours, `90s`, `45m` or
/// `2h`, in milliseconds.
pub(super) fn parse_idle(value: &str) -> std::result::Result<u64, String> {
    let refuse = || format!("{value:?} is not a duration such as 90s, 45m or 2h");
    let unit = value.chars().next_back().ok_or_else(refuse)?;
    let number: u64 = value[..value.len() - unit.len_utf8()]
        .parse()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(refuse)?;
    let seconds = match unit {
        's' => Some(number),
        'm' => number.checked_mul(60),
        'h' => number.checked_mul(3600),
        _ => None,
    }
    .and_then(|seconds| seconds.checked_mul(1000))
    .ok_or_else(refuse)?;
    Ok(seconds)
}

pub(super) struct ParsedCli {
    pub(super) cli: Cli,
    pub(super) reads_only: bool,
    pub(super) json_requested: bool,
}

pub(super) fn any_subcommand_flag(matches: &ArgMatches, name: &str) -> bool {
    let here = matches
        .try_get_one::<bool>(name)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false);
    here || matches
        .subcommand()
        .is_some_and(|(_, child)| any_subcommand_flag(child, name))
}

/// Identity flags such as `--actor` and `--harness` are global and read the
/// environment, so every command records who is acting without being told. A
/// command that also filters on one of those names gets a single argument for
/// both meanings, because clap allows one argument per name. Filters are
/// explicit: a read narrows only on a value the caller typed, never on the
/// ambient identity.
///
/// Whether the command is read-only is answered here, from the complete
/// subcommand path, so the table the guide prints is the one dispatch obeys.
pub(super) fn parse_cli() -> Result<ParsedCli, clap::Error> {
    let matches = match cli_command().try_get_matches() {
        Ok(matches) => matches,
        Err(error) => {
            if error.kind() == clap::error::ErrorKind::MissingRequiredArgument {
                let partial = cli_command().ignore_errors(true).try_get_matches()?;
                refuse_change_role_values(&partial)?;
            }
            return Err(error);
        }
    };
    refuse_change_role_values(&matches)?;
    let path = command_path(&matches);
    perf::command(&path);
    let json_requested = any_subcommand_flag(&matches, "json");
    let concurrent_measurement = matches
        .subcommand_matches("gates")
        .and_then(|gates| gates.subcommand_matches("measure"))
        .is_some_and(|measure| measure.get_flag("concurrent"));
    let forge_observe_example = matches
        .subcommand_matches("forge")
        .and_then(|forge| forge.subcommand_matches("observe"))
        .is_some_and(|observe| observe.get_flag("example"));
    let feedback_list = matches
        .subcommand_matches("feedback")
        .is_some_and(|feedback| feedback.get_flag("list"));
    let progress_add_dry_run = matches
        .subcommand_matches("progress")
        .and_then(|progress| progress.subcommand_matches("add"))
        .is_some_and(|add| add.get_flag("dry_run"));
    let verify_dry_run = matches
        .subcommand_matches("verify")
        .is_some_and(|verify| verify.get_flag("dry_run"));
    let roles_show = matches
        .subcommand_matches("roles")
        .is_some_and(|roles| roles.get_flag("show"));
    let journal_discussion_read = matches
        .subcommand_matches("journal")
        .and_then(|journal| journal.subcommand_matches("discussion"))
        .and_then(|discussion| discussion.get_one::<String>("topic"))
        .is_some_and(|topic| topic.ends_with(".md"));
    let message_list = matches
        .subcommand_matches("message")
        .is_some_and(|message| message.get_flag("list"));
    let reads_only = (commands::READ_ONLY_COMMANDS.contains(&path.as_str())
        && !concurrent_measurement)
        || path == "journal workbench show"
        || forge_observe_example
        || feedback_list
        || progress_add_dry_run
        || verify_dry_run
        || roles_show
        || journal_discussion_read
        || message_list;
    if reads_only && commands::SHARED_READ_COMMANDS.contains(&path.as_str()) {
        store::share_reads();
    }
    let mut cli = Cli::from_arg_matches(&matches)?;
    // A host entering a new context can inherit all three declarations
    // from the previous caller. Only a complete set of flags is a fresh
    // comparison input for exact subject inspection or a prior view.
    if let Some((subcommand, subject_only, comparison)) = match &cli.cmd {
        Some(Cmd::Catchup {
            subject_only,
            comparison,
            ..
        }) => Some(("catchup", *subject_only, comparison)),
        _ => None,
    } {
        if subject_only || comparison.requested() {
            let sub = matches.subcommand_matches(subcommand);
            if !typed_on_command_line(sub, "harness")
                || !typed_on_command_line(sub, "session")
                || cli
                    .actor
                    .as_deref()
                    .is_none_or(|actor| actor.trim().is_empty())
            {
                cli.harness = None;
                cli.session = None;
            }
        }
    }
    if let Some(Cmd::List {
        actor,
        harness,
        debt,
        ..
    }) = cli.cmd.as_mut()
    {
        let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let list = matches.subcommand_matches("list");
        for (id, flag, filter, global) in [
            ("actor", "--actor", actor, &mut cli.actor),
            ("harness", "--harness", harness, &mut cli.harness),
        ] {
            let typed_after = typed_on_command_line(list, id)
                && flag_typed_after_subcommand(&raw_args, "list", flag);
            if *debt || !typed_after {
                if global.is_none() {
                    if let Some(value) = filter.take() {
                        *global = Some(value);
                    }
                } else {
                    *filter = None;
                }
            }
        }
    }
    if let Some(Cmd::Catchup {
        startup,
        journal,
        session,
        thread,
        target_harness,
        ..
    }) = cli.cmd.as_mut()
    {
        if !*startup && journal.as_deref().is_some_and(|file| !file.is_empty()) {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "--journal <FILE> requires --startup",
            ));
        }
        if *startup && journal.as_deref().is_some_and(str::is_empty) {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                "--journal requires a <FILE> value with --startup",
            ));
        }
        let catchup = matches.subcommand_matches("catchup");
        if !typed_on_command_line(catchup, "thread") {
            *thread = None;
        }
        if !typed_on_command_line(catchup, "session") {
            *session = None;
        } else if !*startup {
            if typed_on_command_line(catchup, "harness") {
                *target_harness = cli.harness.clone();
                cli.harness = std::env::var("ARC_HARNESS")
                    .ok()
                    .filter(|value| !value.trim().is_empty());
            }
            cli.session = std::env::var("ARC_SESSION")
                .ok()
                .filter(|value| !value.trim().is_empty());
        }
    }
    if let Some(Cmd::Journal {
        cmd: Some(journal::JournalCmd::List { session, .. }),
        ..
    }) = cli.cmd.as_mut()
    {
        let list = matches
            .subcommand_matches("journal")
            .and_then(|journal| journal.subcommand_matches("list"));
        if !typed_on_command_line(list, "session") {
            *session = None;
        }
    }
    if let Some(Cmd::Journal {
        cmd: Some(journal::JournalCmd::Reopen { session, .. }),
        ..
    }) = cli.cmd.as_mut()
    {
        let (actor_session, filter_session) =
            split_reopen_sessions(&cli_command(), std::env::args().skip(1));
        *session = filter_session;
        cli.session = actor_session.or_else(|| {
            std::env::var("ARC_SESSION")
                .ok()
                .filter(|value| !value.trim().is_empty())
        });
    }
    Ok(ParsedCli {
        cli,
        reads_only,
        json_requested,
    })
}

/// Separate an explicit acting `--session` (typed before `reopen`) from
/// `journal reopen`'s filter `--session` (typed after `reopen`), walking the
/// command grammar so option values (such as `--actor reopen`) are never
/// mistaken for subcommands.
pub(super) fn split_reopen_sessions<I, S>(
    command: &clap::Command,
    args: I,
) -> (Option<String>, Option<String>)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let journal_cmd = command.find_subcommand("journal");
    let reopen_cmd = journal_cmd.and_then(|cmd| cmd.find_subcommand("reopen"));
    let option_takes_value = |stage: u8, long: &str| -> bool {
        let cmds = [
            Some(command),
            (stage >= 1).then_some(journal_cmd).flatten(),
            (stage >= 2).then_some(reopen_cmd).flatten(),
        ];
        cmds.into_iter().flatten().any(|cmd| {
            cmd.get_arguments()
                .any(|arg| arg.get_long() == Some(long) && arg.get_action().takes_values())
        })
    };
    let short_takes_value = |stage: u8, short: char| -> bool {
        let cmds = [
            Some(command),
            (stage >= 1).then_some(journal_cmd).flatten(),
            (stage >= 2).then_some(reopen_cmd).flatten(),
        ];
        cmds.into_iter().flatten().any(|cmd| {
            cmd.get_arguments()
                .any(|arg| arg.get_short() == Some(short) && arg.get_action().takes_values())
        })
    };

    let mut stage: u8 = 0;
    let mut actor_session: Option<String> = None;
    let mut filter_session: Option<String> = None;
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        if arg == "--" {
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, attached) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (rest, None),
            };
            if name == "session" {
                let value = attached.or_else(|| iter.next().map(|v| v.as_ref().to_string()));
                if stage >= 2 {
                    filter_session = value;
                } else {
                    actor_session = value;
                }
            } else if attached.is_none() && option_takes_value(stage, name) {
                let _ = iter.next();
            }
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let mut chars = arg[1..].chars();
            while let Some(ch) = chars.next() {
                if short_takes_value(stage, ch) {
                    if chars.as_str().is_empty() {
                        let _ = iter.next();
                    }
                    break;
                }
            }
            continue;
        }
        match stage {
            0 if arg == "journal" => stage = 1,
            1 if arg == "reopen" => stage = 2,
            _ => {}
        }
    }
    (actor_session, filter_session)
}

/// Name the attached form when the unknown argument was meant as the value of
/// the long option typed before it.
///
/// A value that starts with `-` reads as the next option, so `--evidence
/// "--at ..."` leaves `--at ...` unknown, and clap's tips (a similarly spelled
/// option, or `-- --at ...`) pass it as something else. Attached with `=`, it
/// is the option's value.
pub(super) fn hyphenated_value_tip(
    args: &[String],
    invalid: &str,
    root: &clap::Command,
) -> Option<String> {
    let position = args.iter().position(|arg| arg == invalid)?;
    let (option, before) = args[..position].split_last()?;
    let long = option
        .strip_prefix("--")
        .filter(|name| !name.is_empty() && !name.contains('='))?;
    let mut command = root.clone();
    command.build();
    for arg in before {
        if let Some(subcommand) = command.find_subcommand(arg).cloned() {
            command = subcommand;
        }
    }
    let takes_value = command
        .get_arguments()
        .any(|arg| arg.get_long() == Some(long) && arg.get_action().takes_values());
    if !takes_value {
        return None;
    }
    Some(format!(
        "'{option}' takes a value; to pass one that starts with '-', attach it: '{option}={invalid}'"
    ))
}

/// Walk `args` against a built clap command tree to locate the invoked
/// subcommand path, honoring flags that consume the next argument.
pub(super) fn resolve_invoked_subcommand<'a>(
    root: &'a clap::Command,
    args: &[String],
) -> (Vec<&'a str>, &'a clap::Command) {
    let mut path = vec!["arc"];
    let mut current = root;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, attached) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (rest, None),
            };
            let found = current
                .get_arguments()
                .find(|opt| opt.get_long() == Some(name));
            match found {
                Some(opt) => {
                    if attached.is_none() && opt.get_action().takes_values() {
                        let _ = iter.next();
                    }
                    continue;
                }
                None => break,
            }
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let mut known = true;
            let mut chars = arg[1..].chars();
            while let Some(ch) = chars.next() {
                match current
                    .get_arguments()
                    .find(|opt| opt.get_short() == Some(ch))
                {
                    Some(opt) => {
                        if opt.get_action().takes_values() {
                            if chars.as_str().is_empty() {
                                let _ = iter.next();
                            }
                            break;
                        }
                    }
                    None => {
                        known = false;
                        break;
                    }
                }
            }
            if known {
                continue;
            }
            break;
        }
        if let Some(child) = current
            .get_subcommands()
            .find(|sub| sub.get_name() == arg || sub.get_all_aliases().any(|alias| alias == arg))
        {
            path.push(child.get_name());
            current = child;
        } else if !current.has_subcommands() {
            continue;
        } else {
            break;
        }
    }
    (path, current)
}

pub(super) fn suggest_nearest<'a>(
    needle: &str,
    candidates: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let needle = needle.trim();
    if needle.len() < 2 {
        return None;
    }
    let max_dist = if needle.len() >= 7 { 3 } else { 2 };
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        if candidate.is_empty() || candidate == needle {
            continue;
        }
        let dist = strsim::damerau_levenshtein(needle, candidate);
        if dist == 0 || dist > max_dist {
            continue;
        }
        if best.is_none_or(|(best_dist, best_name)| {
            dist < best_dist || (dist == best_dist && candidate < best_name)
        }) {
            best = Some((dist, candidate));
        }
    }
    best.map(|(_, name)| name)
}

pub(super) fn is_misleading_dash_tip(line: &str) -> bool {
    line.contains("to pass '") && line.contains("as a value, use '-- ")
}

pub(super) fn canonical_usage_line(command: &clap::Command) -> String {
    let usage = command.clone().render_usage().to_string();
    usage.trim_end().to_string()
}

pub(super) fn help_hint_for_path(path: &[&str]) -> String {
    format!("Run `{} --help` or `arc guide`.", path.join(" "))
}

/// Format clap usage errors without misleading `-- --flag` tips, adding a
/// nearest-match suggestion on the invoked subcommand, canonical usage, and an
/// exact help pointer.
pub(super) fn format_usage_error(
    error: &clap::Error,
    args: &[String],
    root: &clap::Command,
) -> Option<String> {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let mut built = root.clone();
    built.build();
    let kind = error.kind();
    let (path, subcmd) = resolve_invoked_subcommand(&built, args);
    match kind {
        ErrorKind::InvalidSubcommand => {
            let invalid = match error.get(ContextKind::InvalidSubcommand) {
                Some(ContextValue::String(name)) => name.as_str(),
                _ => return None,
            };
            if path.len() == 1 {
                if let Some(redirect) = nested_subcommand_path(Some(invalid)) {
                    let mut target = &built;
                    for segment in redirect.split_whitespace() {
                        if let Some(child) = target.find_subcommand(segment) {
                            target = child;
                        }
                    }
                    let usage = canonical_usage_line(target);
                    return Some(format!(
                        "error: unrecognized subcommand '{invalid}'\n\n  tip: it lives under another command: 'arc {redirect}'\n\n{usage}\n\nRun `arc {redirect} --help` or `arc guide`.\n"
                    ));
                }
            }
            let candidates = subcmd
                .get_subcommands()
                .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
                .flat_map(|sub| std::iter::once(sub.get_name()).chain(sub.get_visible_aliases()));
            let mut out = format!("error: unrecognized subcommand '{invalid}'\n");
            if let Some(suggestion) = suggest_nearest(invalid, candidates) {
                out.push_str(&format!(
                    "\n  tip: a similar subcommand exists: '{suggestion}'\n"
                ));
            }
            out.push_str(&format!(
                "\n{}\n\n{}\n",
                canonical_usage_line(subcmd),
                help_hint_for_path(&path)
            ));
            Some(out)
        }
        ErrorKind::UnknownArgument => {
            let invalid = match error.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(name)) => name.as_str(),
                _ => return None,
            };
            let mut out = format!("error: unexpected argument '{invalid}' found\n");
            if invalid.starts_with('-') {
                if let Some(tip) = hyphenated_value_tip(args, invalid, &built) {
                    out.push_str(&format!("\n  tip: {tip}\n"));
                } else if let Some(raw_long) = invalid.strip_prefix("--") {
                    let flag_name = raw_long.split('=').next().unwrap_or(raw_long);
                    if path.as_slice() == ["arc", "land"] {
                        let land_tip = match flag_name {
                            "onto" => Some("'--onto' is not an arc flag; use '--into <BRANCH>'"),
                            "keep-branch" => {
                                Some("'--keep-branch' is not an arc flag; use '--no-cleanup'")
                            }
                            "squash" => Some(
                                "'--squash' is not an arc flag; run 'arc snapshot <CHANGE> --squash -m <MSG>' first",
                            ),
                            _ => None,
                        };
                        if let Some(tip) = land_tip {
                            out.push_str(&format!("\n  tip: {tip}\n"));
                            out.push_str(&format!(
                                "\n{}\n\n{}\n",
                                canonical_usage_line(subcmd),
                                help_hint_for_path(&path)
                            ));
                            return Some(out);
                        }
                    }
                    let candidates = subcmd
                        .get_arguments()
                        .filter(|arg| !arg.is_hide_set())
                        .filter_map(|arg| arg.get_long())
                        .chain(
                            subcmd
                                .get_arguments()
                                .filter(|arg| !arg.is_hide_set())
                                .filter_map(|arg| arg.get_visible_aliases())
                                .flatten(),
                        );
                    if let Some(suggestion) = suggest_nearest(flag_name, candidates) {
                        out.push_str(&format!(
                            "\n  tip: a similar argument exists: '--{suggestion}'\n"
                        ));
                    }
                }
            }
            out.push_str(&format!(
                "\n{}\n\n{}\n",
                canonical_usage_line(subcmd),
                help_hint_for_path(&path)
            ));
            Some(out)
        }
        ErrorKind::MissingRequiredArgument => {
            let rendered = error.render().to_string();
            let mut header_lines = Vec::new();
            for line in rendered.lines() {
                if line.starts_with("Usage:") || line.starts_with("For more information") {
                    break;
                }
                if is_misleading_dash_tip(line) {
                    continue;
                }
                header_lines.push(line);
            }
            while header_lines
                .last()
                .is_some_and(|line| line.trim().is_empty())
            {
                header_lines.pop();
            }
            let mut out = header_lines.join("\n");
            out.push_str(&format!(
                "\n\n{}\n\n{}\n",
                canonical_usage_line(subcmd),
                help_hint_for_path(&path)
            ));
            Some(out)
        }
        _ => {
            let rendered = error.render().to_string();
            if rendered.lines().any(is_misleading_dash_tip) {
                let filtered: Vec<&str> = rendered
                    .lines()
                    .filter(|line| !is_misleading_dash_tip(line))
                    .collect();
                Some(format!("{}\n", filtered.join("\n")))
            } else {
                None
            }
        }
    }
}

pub(super) fn bare_group_name(cmd: &Cmd) -> Option<&'static str> {
    match cmd {
        Cmd::Replica { cmd: None } => Some("replica"),
        Cmd::Replica {
            cmd: Some(ReplicaCmd::Bundle { cmd: None }),
        } => Some("replica bundle"),
        Cmd::Receipt { cmd: None } => Some("receipt"),
        Cmd::Slots { command: None } => Some("slots"),
        Cmd::Fork { command: None } => Some("fork"),
        Cmd::History { cmd: None } => Some("history"),
        Cmd::Candidate { cmd: None } => Some("candidate"),
        Cmd::Context { cmd: None } => Some("context"),
        Cmd::Checkpoint { cmd: None } => Some("checkpoint"),
        Cmd::Run { cmd: None } => Some("run"),
        Cmd::Run {
            cmd: Some(RunCmd::Cost { cmd: None }),
        } => Some("run cost"),
        Cmd::Rounds { cmd: None } => Some("rounds"),
        Cmd::Rounds {
            cmd: Some(RoundsCmd::Ladder { cmd: None }),
        } => Some("rounds ladder"),
        Cmd::Rounds {
            cmd: Some(RoundsCmd::External { cmd: None }),
        } => Some("rounds external"),
        Cmd::Rounds {
            cmd: Some(RoundsCmd::Pass { cmd: None }),
        } => Some("rounds pass"),
        Cmd::Policy { cmd: None } => Some("policy"),
        Cmd::Forge { cmd: None } => Some("forge"),
        Cmd::Sandbox { cmd: None } => Some("sandbox"),
        Cmd::Ledger { cmd: None } => Some("ledger"),
        Cmd::Hooks { cmd: None } => Some("hooks"),
        Cmd::Instructions { cmd: None } => Some("instructions"),
        Cmd::Workspace { cmd: None } => Some("workspace"),
        Cmd::Journal { cmd: None, .. } => Some("journal"),
        _ => None,
    }
}

pub(super) fn render_group_map(group: &str) -> String {
    if group == "journal" {
        return [
            "arc journal: cross-harness project and operator journals over plain Markdown",
            "  Scope: pass --global for the operator journal from any directory.",
            "",
            "  Setup        dir, bind, doctor, stamp, scaffolds",
            "  Write        note, feature-request, todo, handoff, link-handoff, plan,",
            "               conclusion, decision, memory, feedback, log, spool",
            "  Read         open, list, show, events, render",
            "  Questions    discussion, question, questions, answer, suggest, position, delivered",
            "  Evidence     source, source-attach, evidence, verified, published, checkpoint, reconcile",
            "  Pins         pin, unpin, pins",
            "  Lifecycle    consume, reopen, park, unpark, transition, promote,",
            "               archive, unarchive, relocate, redact",
            "  Amendments   correct, retract, reattribute, rebind, export, import",
            "  Spaces       lane, workbench",
            "",
            "Run `arc journal <command> -h` for usage.",
        ]
        .join("\n");
    }
    let mut root = cli_command();
    root.build();
    let mut subcmd = &root;
    for segment in group.split_whitespace() {
        let Some(next) = subcmd.find_subcommand(segment) else {
            return format!("Run `arc {group} -h` for usage.");
        };
        subcmd = next;
    }
    let heading = subcmd
        .get_about()
        .map(|about| format!("arc {group}: {about}"))
        .unwrap_or_else(|| format!("arc {group}"));
    let children: Vec<_> = subcmd
        .get_subcommands()
        .filter(|child| !child.is_hide_set() && child.get_name() != "help")
        .collect();
    let width = children
        .iter()
        .map(|child| child.get_name().len())
        .max()
        .unwrap_or(0)
        .max(8);
    let mut lines = vec![heading, String::new()];
    for child in children {
        let name = child.get_name();
        let desc = child
            .get_about()
            .map(|about| about.to_string())
            .unwrap_or_default();
        let max_desc = 96usize.saturating_sub(width + 4);
        let desc = truncate_at_word(&desc, max_desc);
        if desc.is_empty() {
            lines.push(format!("  {name}"));
        } else {
            lines.push(format!("  {name:<width$}  {desc}"));
        }
    }
    lines.push(String::new());
    lines.push(format!("Run `arc {group} <command> -h` for usage."));
    lines.join("\n")
}

pub(super) fn truncate_at_word(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars || max_chars <= 3 {
        return text.to_string();
    }
    let slice: String = text.chars().take(max_chars - 3).collect();
    let trimmed = match slice.rfind(' ') {
        Some(idx) if idx > max_chars / 3 => &slice[..idx],
        _ => slice.as_str(),
    };
    format!(
        "{}...",
        trimmed
            .trim_end_matches(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';' || ch == ':')
    )
}

pub(super) fn is_allow_ndjson(cmd: &Option<Cmd>) -> bool {
    matches!(
        cmd,
        Some(Cmd::Events {
            follow: false,
            event_id: None,
            ..
        }) | Some(Cmd::Journal {
            cmd: Some(journal::JournalCmd::Events { .. }),
            ..
        })
    )
}

pub(super) fn is_json_by_default(cmd: &Option<Cmd>) -> bool {
    matches!(
        cmd,
        Some(Cmd::Status { line: false, .. })
            | Some(Cmd::Config {
                check_writable: false,
                ..
            })
            | Some(Cmd::Receipt {
                cmd: Some(ReceiptCmd::Template { .. }),
            })
            | Some(Cmd::Forge {
                cmd: Some(ForgeCmd::Observe { example: true, .. }),
            })
            | Some(Cmd::Events { follow: false, .. })
            | Some(Cmd::Journal {
                cmd: Some(journal::JournalCmd::Events { .. }),
                ..
            })
    )
}

pub(super) fn selector_refusal(
    cmd: &Option<Cmd>,
    get_path: Option<&str>,
    field_list: Option<&str>,
    reads_only: bool,
    json_requested: bool,
) -> Option<String> {
    let flag = match (get_path, field_list) {
        (Some(_), _) => "--get",
        (_, Some(_)) => "--fields",
        (None, None) => return None,
    };
    let streaming = matches!(
        cmd,
        Some(Cmd::Watch { .. })
            | Some(Cmd::Workspace {
                cmd: Some(WorkspaceCmd::Watch { .. }),
            })
            | Some(Cmd::Events { follow: true, .. })
    );
    if streaming {
        return Some(format!("{flag} does not support streaming output"));
    }
    if cmd.as_ref().and_then(bare_group_name).is_some() {
        return Some(format!("{flag} requires JSON output (pass --json)"));
    }
    if matches!(cmd, Some(Cmd::Status { line: true, .. })) {
        return Some(format!("{flag} requires JSON output (not --line)"));
    }
    if !reads_only && !is_json_by_default(cmd) && !json_requested {
        return Some(format!("{flag} requires JSON output (pass --json)"));
    }
    None
}

pub(super) fn capture_stdout<T>(f: impl FnOnce() -> T) -> Result<(T, Vec<u8>)> {
    use std::io::{Read, Write};
    use std::os::unix::io::FromRawFd;

    struct StdoutGuard {
        saved_fd: libc::c_int,
    }
    impl Drop for StdoutGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::dup2(self.saved_fd, libc::STDOUT_FILENO);
                let _ = libc::close(self.saved_fd);
            }
        }
    }

    let _ = std::io::stdout().flush();
    // Set O_CLOEXEC on both the saved stdout copy and the pipe ends so child
    // processes spawned during a command never inherit the caller's real stdout
    // or the capture pipe's read end (which would otherwise hang command
    // substitution if a detached grandchild outlives the child).
    let saved_fd = unsafe { libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 0) };
    if saved_fd < 0 {
        anyhow::bail!("cannot duplicate stdout for JSON selection");
    }
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        unsafe {
            let _ = libc::close(saved_fd);
        }
        anyhow::bail!("cannot open pipe for JSON selection");
    }
    if unsafe { libc::dup2(fds[1], libc::STDOUT_FILENO) } < 0 {
        unsafe {
            let _ = libc::close(fds[0]);
            let _ = libc::close(fds[1]);
            let _ = libc::close(saved_fd);
        }
        anyhow::bail!("cannot redirect stdout for JSON selection");
    }
    unsafe {
        let _ = libc::close(fds[1]);
    }
    let mut reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    });
    let outcome = {
        let _guard = StdoutGuard { saved_fd };
        let value = f();
        let _ = std::io::stdout().flush();
        value
    };
    let captured = handle.join().unwrap_or_default();
    Ok((outcome, captured))
}

/// A contribution flag must not consume a repository change reference as
/// its identity value, including when that leaves a required positional empty.
pub(super) fn refuse_change_role_values(matches: &ArgMatches) -> Result<(), clap::Error> {
    let Some((command, options)) = matches.subcommand() else {
        return Ok(());
    };
    if !matches!(command, "begin" | "roles" | "brief") {
        return Ok(());
    }
    let names: &[&str] = if command == "brief" {
        &["planned_by"]
    } else {
        &["planned_by", "orchestrated_by"]
    };
    let values: Vec<_> = names
        .iter()
        .flat_map(|name| {
            options
                .get_many::<String>(name)
                .into_iter()
                .flatten()
                .map(move |value| (*name, value))
        })
        .filter(|(_, value)| ids::validate_id_component(value.trim()).is_ok())
        .collect();
    if values.is_empty() {
        return Ok(());
    }
    if let Some(prefix) = matches
        .get_one::<String>("sandbox")
        .filter(|p| !p.is_empty())
    {
        std::env::set_var(config::SANDBOX_VAR, prefix);
    }
    let store = std::env::current_dir()
        .ok()
        .and_then(|cwd| store::Store::resolve_root(&cwd).ok())
        .and_then(|root| store::Store::open_at(&root).ok().flatten());
    let Some(store) = store else {
        return Ok(());
    };
    for (name, value) in values {
        if store.resolve_change(value.trim()).is_ok() {
            let flag = name.replace('_', "-");
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                format!(
                    "--{flag} value {value:?} names a change of this repository; \
                     put the change first, or write --{flag}=<value> with a contribution coordinate"
                ),
            ));
        }
    }
    Ok(())
}

pub(super) fn typed_on_command_line(matches: Option<&ArgMatches>, id: &str) -> bool {
    matches.and_then(|matches| matches.value_source(id)) == Some(ValueSource::CommandLine)
}

/// Whether `flag` (as `--name` or `--name=...`) was typed after the first
/// positional `subcommand` token in `args` (before any `--` terminator).
/// Distinguishes global identity flags passed before a subcommand from local
/// filter flags sharing the same name after it.
pub(super) fn flag_typed_after_subcommand(
    args: &[std::ffi::OsString],
    subcommand: &str,
    flag: &str,
) -> bool {
    const GLOBAL_VALUE_FLAGS: &[&str] = &[
        "--actor",
        "--harness",
        "--session",
        "--session-link",
        "--model",
        "--on-behalf-of",
        "--role",
        "--change",
        "--sandbox",
        "--get",
        "--fields",
    ];
    let prefix = format!("{flag}=");
    let mut i = 1;
    let mut after_subcommand = false;
    while i < args.len() {
        let Some(token) = args[i].to_str() else {
            i += 1;
            continue;
        };
        if token == "--" {
            break;
        }
        if !after_subcommand {
            if GLOBAL_VALUE_FLAGS.contains(&token) {
                i += 2;
                continue;
            }
            if token.starts_with('-') {
                i += 1;
                continue;
            }
            if token == subcommand {
                after_subcommand = true;
            }
            i += 1;
            continue;
        }
        if token == flag || token.starts_with(&prefix) {
            return true;
        }
        i += 1;
    }
    false
}

/// Teaching refusals for retired top-level verbs and `arc journal`
/// subcommands, evaluated before clap parsing, repository discovery, locks,
/// or actor checks so retired names fail immediately with exit status 2.
pub(super) fn retired_verb_refusal(args: &[std::ffi::OsString]) -> Option<String> {
    const GLOBAL_VALUE_FLAGS: &[&str] = &[
        "--actor",
        "--harness",
        "--session",
        "--session-link",
        "--model",
        "--on-behalf-of",
        "--role",
        "--change",
        "--sandbox",
        "--get",
        "--fields",
    ];
    const TOP_LEVEL: &[(&str, &str)] = &[
        (
            "resume",
            "use `arc catchup [CHANGE]` (or `arc catchup --startup` for bounded startup context) (see `arc catchup -h`)",
        ),
        (
            "rescue",
            "use `arc catchup --session [ID] [--transcript]` or `arc catchup <CHANGE|ARTIFACT.md> --transcript`; use `arc claim <TARGET> --take` to take over a claim (see `arc catchup -h`)",
        ),
        (
            "inbox",
            "use `arc catchup` (`arc catchup --all` for full lists or `arc catchup --assigned-to <HARNESS>`) (see `arc catchup -h`)",
        ),
        (
            "prompt",
            "use `arc status [CHANGE] --line` (see `arc status -h`)",
        ),
        (
            "blocker-status",
            "use `arc is-blocked <CHANGE> --json` (or `arc check <CHANGE>`) (see `arc is-blocked -h`)",
        ),
        ("debt-list", "use `arc list --debt` (see `arc list -h`)"),
        (
            "query",
            "use `arc list` (use `arc list --debt` for owed review debt) (see `arc list -h`)",
        ),
        (
            "messages",
            "use `arc message [CHANGE] --list` (see `arc message -h`)",
        ),
        (
            "release-claim",
            "use `arc claim <TARGET> --release` (see `arc claim -h`)",
        ),
        (
            "release-hold",
            "use `arc hold <CHANGE> --release <HOLD>` (see `arc hold -h`)",
        ),
        (
            "export",
            "use `arc replica bundle export` (see `arc replica bundle export -h`)",
        ),
        (
            "import",
            "use `arc replica bundle import` (see `arc replica bundle import -h`)",
        ),
        (
            "accept",
            "use `arc replica accept` (see `arc replica accept -h`)",
        ),
        (
            "rewrite",
            "use `arc history rewrite` (see `arc history rewrite -h`)",
        ),
        ("cost", "use `arc run cost` (see `arc run cost -h`)"),
        (
            "integrate",
            "use `arc land` (or `arc land --together` for atomic multi-change landing) (see `arc land -h`)",
        ),
        (
            "squash",
            "use `arc snapshot <CHANGE> --squash -m <MSG>` (see `arc snapshot -h`)",
        ),
        (
            "review-rounds",
            "use `arc rounds limit` (see `arc rounds limit -h`)",
        ),
        (
            "review-ladder",
            "use `arc rounds ladder` (see `arc rounds ladder -h`)",
        ),
        (
            "guard-decision",
            "use `arc rounds guard` (see `arc rounds guard -h`)",
        ),
        (
            "external",
            "use `arc rounds external` (see `arc rounds external -h`)",
        ),
        (
            "finding",
            "use `arc rounds finding` (see `arc rounds finding -h`)",
        ),
        (
            "comment",
            "use `arc rounds comment` (see `arc rounds comment -h`)",
        ),
        ("reply", "use `arc rounds reply` (see `arc rounds reply -h`)"),
        ("pass", "use `arc rounds pass` (see `arc rounds pass -h`)"),
    ];
    const JOURNAL_SUBCOMMANDS: &[(&str, &str)] = &[
        (
            "catchup",
            "use `arc catchup --journal` (or `arc catchup`) (see `arc catchup -h`)",
        ),
        (
            "later",
            "use `arc journal note --kind later` (see `arc journal note -h`)",
        ),
        (
            "incident",
            "use `arc journal note --kind incident` (see `arc journal note -h`)",
        ),
        (
            "review",
            "use `arc journal note --kind review` (see `arc journal note -h`)",
        ),
        (
            "latest",
            "use `arc journal show --latest <TOPIC>` (see `arc journal show -h`)",
        ),
        (
            "memories",
            "use `arc journal list --kind memory --active` (see `arc journal list -h`)",
        ),
        (
            "filed",
            "use `arc journal list --filed` (see `arc journal list -h`)",
        ),
        (
            "inventory",
            "use `arc journal list --inventory` (see `arc journal list -h`)",
        ),
    ];

    fn next_positional(args: &[std::ffi::OsString], mut idx: usize) -> Option<(usize, &str)> {
        while idx < args.len() {
            let arg = args[idx].to_str()?;
            if arg == "--" {
                return None;
            }
            if arg == "--global" {
                idx += 1;
                continue;
            }
            if GLOBAL_VALUE_FLAGS.contains(&arg) {
                idx += 2;
                continue;
            }
            if let Some((flag, _)) = arg.split_once('=') {
                if GLOBAL_VALUE_FLAGS.contains(&flag) {
                    idx += 1;
                    continue;
                }
            }
            if arg.starts_with('-') {
                return None;
            }
            return Some((idx, arg));
        }
        None
    }

    let (idx, top) = next_positional(args, 0)?;
    if top == "journal" {
        let (_, sub) = next_positional(args, idx + 1)?;
        let (_, guidance) = JOURNAL_SUBCOMMANDS.iter().find(|(name, _)| *name == sub)?;
        return Some(format!("`arc journal {sub}` was retired; {guidance}"));
    }
    let (_, guidance) = TOP_LEVEL.iter().find(|(name, _)| *name == top)?;
    Some(format!("`arc {top}` was retired; {guidance}"))
}
