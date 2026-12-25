use super::*;

/// Resolve the shared workspace scope flags into the one selection the scoped
/// workspace projections read, so `--under` and `--here` mean the same thing
/// in `inbox` and `backlog`.
pub(super) fn workspace_scope(
    under: Option<PathBuf>,
    here: bool,
) -> Result<commands::WorkspaceScope> {
    match (under, here) {
        (Some(path), false) => Ok(commands::WorkspaceScope::Under(path)),
        (None, true) => Ok(commands::WorkspaceScope::Under(std::env::current_dir()?)),
        (None, false) => Ok(commands::WorkspaceScope::Global),
        (Some(_), true) => unreachable!("clap rejects conflicting scopes"),
    }
}

pub(super) fn run(cli: Cli, reads_only: bool) -> Result<i32> {
    // Export the prefix before anything resolves a path, so the flag and the
    // variable are one input and every command arc runs inherits the sandbox.
    if let Some(prefix) = cli.sandbox.as_deref().filter(|value| !value.is_empty()) {
        std::env::set_var(config::SANDBOX_VAR, prefix);
    }
    let role = ExecutionRole::parse(cli.role.as_deref())?;
    // No subcommand is not an error: it is the request to be oriented.
    let Some(cmd) = cli.cmd else {
        guide::print();
        return Ok(0);
    };
    // An implementer cannot resolve even one finding. Refuse before opening input.
    let batch = match &cmd {
        Cmd::Resolve {
            batch_json: Some(source),
            ..
        } if role != ExecutionRole::Implementer => commands::review::read_resolutions(source)?,
        _ => Vec::new(),
    };
    if let Some((command, required)) = role_refusal(role, &cmd, &batch) {
        if let Cmd::Replica {
            cmd: Some(ReplicaCmd::Accept(args)),
        } = &cmd
        {
            return commands::accept_role_refusal(
                &args.publisher,
                &args.received_sha256,
                args.json,
                role.as_str(),
            );
        }
        eprintln!(
            "role refusal: {} may not {command} (requires {required})",
            role.as_str()
        );
        eprintln!("Read: arc guide identity");
        return Ok(9);
    }

    if let Cmd::Guide { topic, all, search } = &cmd {
        guide::show(topic.as_deref(), *all, search.as_deref(), cli_command())?;
        return Ok(0);
    }
    if let Some(group) = bare_group_name(&cmd) {
        println!("{}", render_group_map(group));
        return Ok(0);
    }
    let json_selected = cli.get.is_some() || cli.fields.is_some();
    let cwd = std::env::current_dir()?;
    // The environment is read here rather than through clap's `env`, so that
    // the flag and the variable stay distinguishable even when they carry the
    // same value.
    let from_env = std::env::var("ARC_ACTOR")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let git_user = || {
        gitio::git(&cwd, &["config", "user.name"])
            .ok()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    };
    let needs_git_actor_fallback = !matches!(
        &cmd,
        Cmd::List { .. } | Cmd::Catchup { .. } | Cmd::Ledger { .. } | Cmd::Events { .. }
    );
    let (mut actor, mut actor_source) =
        match (cli.actor.filter(|value| !value.trim().is_empty()), from_env) {
            (Some(declared), _) => (declared, ActorSource::Flag),
            (None, Some(declared)) => (declared, ActorSource::Env),
            (None, None) if needs_git_actor_fallback => match git_user() {
                Some(name) => (name, ActorSource::GitFallback),
                None => (String::new(), ActorSource::Absent),
            },
            (None, None) => (String::new(), ActorSource::Absent),
        };
    let mut harness = cli.harness;
    let mut session = cli.session;
    // An empty --model is the same as absent.
    let from_env = std::env::var("ARC_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let (model, model_source) = match (cli.model.filter(|value| !value.trim().is_empty()), from_env)
    {
        (Some(model), _) => (Some(model), Some(model::ModelSource::Flag)),
        (None, Some(model)) => (Some(model), Some(model::ModelSource::Env)),
        _ => (None, None),
    };
    let invoker_attribution = std::sync::Arc::new(std::sync::OnceLock::new());
    let subagent_diagnostic = std::sync::Arc::new(std::sync::OnceLock::new());
    // `arc env` detects for itself. Startup uses only supplied identity so
    // an automatic read never opens recordings or prints detection errors.
    // Other commands report configuration failures and leave detection off.
    let detect = (harness.is_none() || session.is_none())
        && !matches!(
            cmd,
            Cmd::Env | Cmd::Catchup { startup: true, .. } | Cmd::Ledger { .. }
        )
        && match config::load() {
            Ok(config) => config.identity_detect,
            Err(error) => {
                eprintln!(
                    "warning: identity detection is off: cannot load the arc configuration: {error:#}"
                );
                false
            }
        };
    if detect {
        // A process carrying several harnesses' session variables and no
        // ancestry that names the owner records no identity at all: picking
        // one by list position is how work gets attributed to a thread that
        // was only supervising.
        if let context::Detection::Resolved(detected) = context::detect_identity() {
            if harness
                .as_deref()
                .is_none_or(|explicit| explicit == detected.harness)
            {
                harness.get_or_insert(detected.harness.clone());
                // A harness recognized without its cooperation carries no
                // session id; recording the harness alone is the honest half
                // of the detection, not a partial failure.
                if let Some(detected_session) = &detected.session {
                    if session.is_none() {
                        session = Some(detected_session.id.clone());
                    }
                    // Detection's store answer, verdict included, is this
                    // recorder's attribution when it is about the session
                    // the invocation records. A declared session that differs
                    // gets its own store answer at the first write.
                    if session.as_deref() == Some(detected_session.id.as_str()) {
                        let _ = subagent_diagnostic.set(detected.subagent_diagnostic.clone());
                        let _ = invoker_attribution.set(context::model_attribution(
                            model.as_deref(),
                            model_source,
                            Some(*detected),
                        ));
                    }
                }
            }
        }
    }
    // The session a command runs in names the acting agent better than the
    // checkout's Git identity does, which is kept as the operator instead.
    let mut operator = None;
    if matches!(actor_source, ActorSource::GitFallback | ActorSource::Absent) {
        let known = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
        if let (Some(harness), Some(session)) = (known(&harness), known(&session)) {
            actor = format!("{harness}:{session}");
            actor_source = ActorSource::Derived;
            operator = git_user();
        }
    }
    let ctx = Ctx {
        cwd,
        reads_only,
        actor,
        actor_source,
        operator,
        fallback_announced: std::sync::atomic::AtomicBool::new(false),
        harness,
        session,
        session_link: cli.session_link.filter(|value| !value.trim().is_empty()),
        model,
        model_source,
        invoker_attribution,
        subagent_diagnostic,
        subagent_warning_announced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        model_attribution: Default::default(),
        model_unavailable_announced: Default::default(),
        // An empty --on-behalf-of is the same as absent: today's behavior.
        on_behalf_of: cli.on_behalf_of.filter(|value| !value.trim().is_empty()),
        for_partner_repo: false,
        ignored_cross_repo_lands_with: std::collections::BTreeSet::new(),
    };

    // Neighbouring commands take the change as a flag, so `--change` works
    // wherever the positional is optional rather than being guessed at against
    // clap's nearest-option suggestion.
    let flag_change = cli.change;
    // The change a command was pointed at, however it was spelled. Two
    // spellings naming different changes is a mistake, not a precedence
    // question — but a slug, an ID, and a unique prefix of one change are one
    // reference, so they are compared after resolution.
    let select = |positional: Option<String>| -> Result<Option<String>> {
        let (Some(positional), Some(flag)) = (&positional, &flag_change) else {
            return Ok(positional.or_else(|| flag_change.clone()));
        };
        let store = ctx.store()?;
        let (left, right) = (
            store.resolve_change(positional)?,
            store.resolve_change(flag)?,
        );
        if left != right {
            bail!("change given twice and they disagree: {positional:?} as an argument, {flag:?} as --change");
        }
        Ok(Some(left))
    };
    let infer = |change: Option<&str>| -> Result<String> {
        let selected = select(change.map(str::to_string))?;
        let store = ctx.store()?;
        context::resolve_change_or_infer(&store, &ctx.cwd, selected.as_deref())
    };
    // Which store a subject positional addresses. Only an explicit name can
    // be an artifact: an omitted subject is inferred from the branch, and a
    // branch names a change.
    let artifact = |ctx: &Ctx, subject: Option<&str>| -> Result<Option<String>> {
        subject
            .map(|subject| journal::artifact_subject(&ctx.cwd, subject))
            .transpose()
            .map(Option::flatten)
    };
    // A hook records no identity and never fails a commit, so it is the one
    // writer the placeholder refusal leaves alone.
    if !reads_only && !matches!(cmd, Cmd::HookRun { .. }) {
        ctx.ensure_fresh_identity()?;
    }

    match cmd {
        Cmd::Begin {
            planned_by,
            orchestrated_by,
            slug,
            title,
            profile,
            target,
            base,
            branch,
            worktree,
            no_worktree,
            slot,
            adopt,
            blocked_by,
            tag,
            from_journal,
            plan,
            items,
            from_fork,
            dangerous,
            iterating,
            review_rounds,
            final_round_max_lines,
        } => {
            commands::begin(
                &ctx,
                &slug,
                title,
                &profile,
                target,
                base,
                branch,
                worktree,
                no_worktree,
                slot,
                adopt,
                blocked_by,
                tag,
                from_journal,
                plan,
                items,
                from_fork,
                dangerous,
                iterating,
                review_rounds,
                final_round_max_lines,
                cli.role.as_deref(),
                planned_by,
                orchestrated_by,
            )?;
            Ok(0)
        }
        Cmd::Roles {
            change,
            planned_by,
            orchestrated_by,
            withdraw,
            after_integration,
            commit,
            range,
            withdraw_correction,
            reason,
            show,
            json,
        } => {
            commands::roles::record(
                &ctx,
                commands::roles::RolesArgs {
                    change,
                    planned_by,
                    orchestrated_by,
                    withdraw,
                    after_integration,
                    commit,
                    range,
                    withdraw_correction,
                    reason,
                    show,
                    json,
                },
            )?;
            Ok(0)
        }
        Cmd::Trailers {
            change,
            commit,
            json,
        } => {
            commands::roles::print(&ctx, &change, commit.as_deref(), json)?;
            Ok(0)
        }
        Cmd::List {
            open,
            status,
            target,
            tag,
            verdict,
            actor,
            harness,
            commit,
            forge,
            debt,
            importance,
            min_importance,
            kind,
            production_session,
            author,
            since,
            packet,
            provisional,
            json,
            format,
        } => {
            let want_json = json || matches!(format, ListFormat::Json);
            let has_debt_only = !kind.is_empty()
                || !production_session.is_empty()
                || !author.is_empty()
                || since.is_some()
                || packet;
            let has_query_filters = status.is_some()
                || target.is_some()
                || !tag.is_empty()
                || verdict.is_some()
                || actor.is_some()
                || harness.is_some()
                || forge.is_some()
                || provisional;
            if let Some(commit) = commit {
                if open
                    || debt
                    || has_debt_only
                    || has_query_filters
                    || !importance.is_empty()
                    || min_importance.is_some()
                {
                    bail!("--commit cannot be combined with other list filters");
                }
                commands::query_commit(&ctx, &commit, want_json)?;
            } else if debt && !has_query_filters && !open {
                use clap::{Args as _, FromArgMatches as _};
                let mut argv = vec!["debt-list".to_string()];
                for rank in &importance {
                    argv.push(format!("--importance={}", rank.as_str()));
                }
                if let Some(rank) = min_importance {
                    argv.push(format!("--min-importance={}", rank.as_str()));
                }
                for item in &kind {
                    argv.push(format!("--kind={}", item.as_str()));
                }
                for id in &production_session {
                    argv.push(format!("--production-session={id}"));
                }
                for model in &author {
                    argv.push(format!("--author={model}"));
                }
                if let Some(ts) = since {
                    argv.push(format!("--since={}", ts.to_rfc3339()));
                }
                if want_json {
                    argv.push("--json".to_string());
                }
                if packet {
                    argv.push("--packet".to_string());
                }
                let debt_cmd =
                    commands::debt_list::Args::augment_args(clap::Command::new("debt-list"));
                let debt_matches = debt_cmd.try_get_matches_from(argv)?;
                let debt_args = commands::debt_list::Args::from_arg_matches(&debt_matches)?;
                commands::debt_list::run(&ctx, debt_args)?;
            } else if has_query_filters || debt {
                if has_debt_only {
                    bail!(
                        "--kind, --production-session, --author, --since, and --packet apply to --debt list mode without other change-query filters"
                    );
                }
                if open && status.as_deref().is_some_and(|s| s != "open") {
                    bail!(
                        "--open conflicts with --status {}",
                        status.unwrap_or_default()
                    );
                }
                commands::query(
                    &ctx,
                    QueryArgs {
                        forge,
                        status: status.or_else(|| open.then(|| "open".to_string())),
                        target,
                        tags: tag,
                        verdict,
                        actor,
                        harness,
                        debt,
                        debt_importance: importance,
                        debt_min_importance: min_importance,
                        provisional,
                        json: want_json,
                    },
                )?;
            } else {
                commands::list(&ctx, open, json, format)?;
            }
            Ok(0)
        }
        Cmd::Show {
            change,
            tag,
            json,
            at,
        } => {
            let change = if tag.is_empty() {
                Some(infer(change.as_deref())?)
            } else {
                // With --tag the command refuses a change; the flag has to
                // reach it to be refused.
                select(change)?
            };
            commands::show_selection(&ctx, role, change.as_deref(), tag, json, at.as_deref())?;
            Ok(0)
        }
        Cmd::Explain { change, at, json } => {
            let change = infer(change.as_deref())?;
            explain::explain(&ctx, &change, at.as_deref(), json)?;
            Ok(0)
        }
        Cmd::Log {
            change,
            reverse,
            oneline,
        } => {
            if oneline {
                eprintln!(
                    "tip: arc log already prints one line per ledger fact; \
                     for commits, use git log --oneline"
                );
            }
            let change = infer(change.as_deref())?;
            commands::log(&ctx, &change, reverse)?;
            Ok(0)
        }
        Cmd::Gates {
            cmd,
            since,
            gate,
            json,
        } => {
            if cmd.is_some() && (since.is_some() || gate.is_some()) {
                anyhow::bail!(
                    "--since and --gate apply to `arc gates` report, not its subcommands"
                );
            }
            match cmd {
                None => commands::gate_report(&ctx, json, since.as_deref(), gate.as_deref()),
                Some(GatesCmd::Admission {
                    action:
                        Some(AdmissionCmd::Cancel {
                            name,
                            request_id,
                            token,
                            project,
                            reason,
                            wait,
                            json: local,
                        }),
                    ..
                }) => commands::gate_admission_cancel(
                    &ctx,
                    &name,
                    &request_id,
                    &token,
                    project.as_deref(),
                    reason.as_deref(),
                    wait,
                    json || local,
                ),
                Some(GatesCmd::Admission {
                    action: None,
                    name,
                    json: local,
                }) => commands::gate_admission(name.as_deref(), json || local),
                Some(GatesCmd::Pair {
                    change,
                    gate,
                    preview: _,
                    execute,
                    checks,
                    check,
                    after,
                    seconds,
                    json: local,
                }) => commands::gate_pair(
                    &ctx,
                    commands::PairSelection {
                        change,
                        gate,
                        checks,
                        check,
                        after,
                        seconds,
                    },
                    execute.as_deref(),
                    json || local,
                ),
                Some(GatesCmd::Compare {
                    base,
                    head,
                    base_checks,
                    head_checks,
                    json: local,
                }) => commands::compare_gates(
                    &ctx,
                    &base,
                    &head,
                    [base_checks.as_deref(), head_checks.as_deref()],
                    json || local,
                ),
                Some(GatesCmd::Paths { json: paths_json }) => {
                    commands::gate_paths(&ctx, json || paths_json)
                }
                Some(GatesCmd::Raise {
                    gate,
                    total,
                    reason,
                }) => {
                    anyhow::ensure!(!json, "gates raise does not accept --json");
                    let reference = infer(None)?;
                    commands::raise_budget(&ctx, &reference, gate, total, &reason)
                }
                Some(GatesCmd::Suspend {
                    duration,
                    until,
                    reason,
                    gates,
                }) => {
                    anyhow::ensure!(!json, "gates suspend does not accept --json");
                    commands::suspend_budgets(
                        &ctx,
                        duration.as_deref(),
                        until.as_deref(),
                        &reason,
                        gates,
                    )
                }
                Some(GatesCmd::Resume) => {
                    anyhow::ensure!(!json, "gates resume does not accept --json");
                    commands::resume_budgets(&ctx)
                }
                Some(GatesCmd::Init { runs, publication }) => {
                    anyhow::ensure!(!json, "gates init does not accept --json");
                    commands::init_budgets(&ctx, runs, publication)
                }
                Some(GatesCmd::Over { change, gate }) => {
                    anyhow::ensure!(!json, "gates over does not accept --json");
                    commands::over_budgets(&ctx, change.as_deref(), gate.as_deref())
                }
                Some(GatesCmd::Measure {
                    runs,
                    gate,
                    concurrent,
                }) => {
                    anyhow::ensure!(!json, "gates measure does not accept --json");
                    commands::measure_gates(&ctx, runs, gate.as_deref(), concurrent)
                }
            }
        }
        Cmd::Stats {
            change,
            tag,
            all,
            by_model,
            reviews,
            since,
            until,
            provenance,
            round_trip,
            json,
        } => {
            // clap rejects the pair on the subcommand, but a global `--change`
            // placed before it never reaches that check.
            if all && (change.is_some() || tag.is_some()) {
                bail!("--all reports every change; it cannot be combined with --change or --tag");
            }
            let selection = match (change, tag) {
                (Some(change), None) => commands::StatsSelection::Change(change),
                (None, Some(tag)) => commands::StatsSelection::Tag(tag),
                (None, None) => commands::StatsSelection::All,
                // clap rejects the pair on the subcommand, but a global
                // `--change` placed before it never reaches that check.
                (Some(_), Some(_)) => bail!("--change and --tag are mutually exclusive"),
            };
            let view = match (by_model, reviews, provenance, round_trip) {
                (true, _, _, _) => commands::StatsView::ByModel { since, until },
                (_, true, _, _) => commands::StatsView::Reviews { since, until },
                (_, _, true, _) => commands::StatsView::Provenance,
                (_, _, _, true) => commands::StatsView::RoundTrip { since, until },
                _ => commands::StatsView::Changes { since, until },
            };
            commands::stats(&ctx, selection, json, view)?;
            Ok(0)
        }
        Cmd::Diff {
            change,
            patchset,
            stat,
            findings,
            between,
            since_approved,
            integrated,
            base,
            paths,
        } => {
            let change = infer(change.as_deref())?;
            commands::diff(
                &ctx,
                &change,
                commands::DiffArgs {
                    patchset,
                    stat,
                    findings,
                    between,
                    since_approved,
                    integrated,
                    base,
                    paths,
                },
            )?;
            Ok(0)
        }
        Cmd::Findings {
            change,
            format,
            json,
            audit,
        } => {
            let change = infer(change.as_deref())?;
            let format = if json {
                commands::FindingsFormat::Json
            } else {
                format
            };
            commands::findings(&ctx, &change, format, audit)?;
            Ok(0)
        }
        Cmd::Brief {
            planned_by,
            change,
            body,
            body_file,
            title,
            base,
            version,
            scaffold,
            plan_ref,
            plan,
            plan_slice,
            probes_json,
            probe,
            withdraw_probe,
            probe_budget,
            probe_timeout,
            probe_for,
            probe_overlay,
            caused_by,
            cause_note,
            must_read,
            json,
        } => {
            let change = infer(change.as_deref())?;
            commands::brief(
                &ctx,
                role,
                &change,
                body,
                body_file,
                title,
                base,
                version,
                scaffold,
                plan_ref,
                plan,
                plan_slice,
                probes_json,
                probe,
                withdraw_probe,
                probe_budget,
                probe_timeout,
                probe_for,
                probe_overlay,
                caused_by,
                cause_note,
                must_read,
                json,
                planned_by,
            )
        }
        Cmd::Changelog {
            change,
            category,
            body_file,
            none: _,
            reason,
            json,
            provenance,
            since,
            write,
            keep_unrecorded,
        } => commands::changelog(
            &ctx,
            role,
            select(change)?.as_deref(),
            category,
            body_file,
            reason,
            json,
            provenance,
            since,
            write,
            keep_unrecorded,
        ),
        Cmd::Message {
            change,
            list,
            message_type,
            summary,
            detail,
            json,
            severity,
            since,
            delivery_file,
        } => {
            if list {
                let list_json = match json.as_deref() {
                    None => false,
                    Some("") => true,
                    Some(_) => bail!("--json takes no value with --list"),
                };
                commands::messages(
                    &ctx,
                    change.as_deref(),
                    message_type,
                    severity,
                    since,
                    list_json || json_selected,
                )?;
                return Ok(0);
            }
            let change = change.context("missing change")?;
            let metadata = match json {
                None => None,
                Some(raw) if raw.is_empty() => {
                    bail!("--json requires a JSON object when recording a message")
                }
                Some(raw) => Some(raw),
            };
            commands::message(
                &ctx,
                &change,
                message_type.context("missing --type")?,
                summary.context("missing --summary")?,
                detail,
                metadata,
                severity.unwrap_or(MessageSeverity::Info),
                delivery_file,
            )?;
            Ok(0)
        }
        Cmd::Chain { tag, json, review } => {
            commands::chain(&ctx, tag, json, review)?;
            Ok(0)
        }
        Cmd::Take { tag, ttl, json } => commands::take(&ctx, tag, ttl, json),
        Cmd::Metadata {
            change,
            blocked_by,
            remove_blocked_by,
            lands_with,
            remove_lands_with,
            reason,
            tag,
            remove_tag,
            assign,
            priority,
            json,
        } => {
            if !lands_with.is_empty() || !remove_lands_with.is_empty() || reason.is_some() {
                if json
                    || !blocked_by.is_empty()
                    || !remove_blocked_by.is_empty()
                    || !tag.is_empty()
                    || !remove_tag.is_empty()
                    || assign.is_some()
                    || priority.is_some()
                {
                    anyhow::bail!(
                        "--lands-with and --remove-lands-with record a repository relation and \
                         combine with no other metadata flag"
                    );
                }
                commands::land::lands_with(&ctx, &change, lands_with, remove_lands_with, reason)?;
                return Ok(0);
            }
            let has_mutation = !blocked_by.is_empty()
                || !remove_blocked_by.is_empty()
                || !tag.is_empty()
                || !remove_tag.is_empty()
                || assign.is_some()
                || priority.is_some();
            if json && has_mutation {
                anyhow::bail!("--json cannot be combined with metadata mutation flags");
            }
            if has_mutation {
                commands::metadata(
                    &ctx,
                    &change,
                    blocked_by,
                    remove_blocked_by,
                    tag,
                    remove_tag,
                    assign,
                    priority,
                )?;
            } else {
                commands::read_metadata(&ctx, &change, json)?;
            }
            Ok(0)
        }
        Cmd::Iterating { change, off } => {
            commands::iterating(&ctx, &change, off)?;
            Ok(0)
        }
        Cmd::Status {
            change,
            json: _,
            line,
            at,
        } => {
            if line {
                context::prompt(&ctx, select(change)?.as_deref())?;
            } else {
                let change = infer(change.as_deref())?;
                commands::status_cmd(&ctx, &change, None, None, at.as_deref())?;
            }
            Ok(0)
        }
        Cmd::IsBlocked { change, json } => {
            match infer(change.as_deref())
                .and_then(|change| commands::is_blocked(&ctx, &change, json))
            {
                Ok(code) => Ok(code),
                Err(error) => {
                    eprintln!("error: {error:#}");
                    Ok(2)
                }
            }
        }
        Cmd::Events {
            follow,
            event_id,
            change,
            tag,
            repository,
            event_type,
            since,
            exec_command,
        } => {
            commands::events(
                &ctx,
                commands::EventsArgs {
                    follow,
                    event_id: event_id.as_deref(),
                    change: change.as_deref(),
                    tags: &tag,
                    repository_scope: repository,
                    event_type: event_type.as_deref(),
                    since,
                    exec_command: exec_command.as_deref(),
                },
            )?;
            Ok(0)
        }
        Cmd::Watch {
            change,
            tag,
            any,
            all,
            until,
            wave,
            timeout,
            exec_command,
            json,
        } => {
            let quorum = match (any, all) {
                (true, false) => Some(commands::WatchQuorum::Any),
                (false, true) => Some(commands::WatchQuorum::All),
                _ => None,
            };
            commands::watch(
                &ctx,
                select(change)?.as_deref(),
                commands::WatchArgs {
                    tags: &tag,
                    quorum,
                    until: &until,
                    wave: wave.as_deref(),
                    timeout_secs: timeout,
                    exec_command: exec_command.as_deref(),
                    json,
                },
            )
        }
        Cmd::Replica { cmd } => match cmd.expect("bare group returned earlier") {
            ReplicaCmd::Provisional {
                cmd:
                    ReplicaProvisionalCmd::Resolve {
                        change,
                        integration,
                        provisional,
                        because,
                    },
            } => commands::resolve_provisional(&ctx, &change, &integration, &provisional, &because),
            ReplicaCmd::Id { json } => {
                commands::replica_id(&ctx, json)?;
                Ok(0)
            }
            ReplicaCmd::Init { name } => {
                commands::replica_init(&ctx, &name)?;
                Ok(0)
            }
            ReplicaCmd::Pair {
                name,
                repository_id,
            } => {
                commands::replica_pair(&ctx, &name, &repository_id)?;
                Ok(0)
            }
            ReplicaCmd::Export { output } => {
                commands::replica_export(&ctx, &output)?;
                Ok(0)
            }
            ReplicaCmd::Import {
                input,
                dry_run,
                publisher,
                received_sha256,
            } => commands::replica_import(
                &ctx,
                &input,
                dry_run,
                publisher.as_deref(),
                received_sha256.as_deref(),
            )
            .map(|result| result.exit_code),
            ReplicaCmd::Bundle { cmd } => match cmd.expect("bare group returned earlier") {
                ReplicaBundleCmd::Export(args) => dispatch_export(&ctx, args),
                ReplicaBundleCmd::Import(args) => dispatch_import(&ctx, args),
            },
            ReplicaCmd::Accept(args) => dispatch_accept(&ctx, args),
            ReplicaCmd::Status { json } => {
                commands::replica_status(&ctx, json)?;
                Ok(0)
            }
            ReplicaCmd::Authority { cmd } => match cmd {
                ReplicaAuthorityCmd::Offer { to } => {
                    commands::replica_offer(&ctx, &to)?;
                    Ok(0)
                }
                ReplicaAuthorityCmd::Reclaim { because } => {
                    commands::replica_reclaim(&ctx, &because)?;
                    Ok(0)
                }
                ReplicaAuthorityCmd::ConfirmReturn => {
                    commands::replica_confirm_return(&ctx)?;
                    Ok(0)
                }
            },
        },
        Cmd::Check {
            provisional,
            into,
            change,
            tag,
            explain,
            json,
            shape,
        } => {
            let change = if tag.is_empty() {
                Some(infer(change.as_deref())?)
            } else {
                // With --tag the command refuses a change; the flag has to
                // reach it to be refused.
                select(change)?
            };
            if provisional {
                commands::check_provisional(
                    &ctx,
                    change.as_deref().context("provide one change")?,
                    into,
                    explain,
                    json,
                    shape,
                )
            } else {
                commands::check_selection(&ctx, change.as_deref(), tag, explain, json, shape)
            }
        }
        Cmd::Claim {
            change,
            ttl,
            stage_budget,
            takeover,
            because,
            take,
            json,
            release,
            outcome,
        } => {
            if release {
                return match artifact(&ctx, change.as_deref())? {
                    Some(file) => journal::release_artifact_claim(
                        &ctx,
                        &file,
                        outcome.as_deref().unwrap_or("paused"),
                    ),
                    None => {
                        if outcome.is_some() {
                            bail!(
                                "--outcome applies to a journal artifact; a change claim is \
                                 released without one because the change records its own lifecycle"
                            );
                        }
                        let change = infer(change.as_deref())?;
                        commands::release_claim(&ctx, &change)
                    }
                };
            }
            if take {
                return match artifact(&ctx, change.as_deref())? {
                    Some(file) => journal::rescue_artifact(&ctx, &file, json, true),
                    None => {
                        let change = infer(change.as_deref())?;
                        commands::rescue(
                            &ctx,
                            Some(&change),
                            None,
                            None,
                            None,
                            json,
                            true,
                            false,
                            0,
                        )
                    }
                };
            }
            if because.is_some() && !takeover {
                bail!(
                    "--because records why a takeover cut a lease short; it applies \
                     only with --takeover"
                );
            }
            match artifact(&ctx, change.as_deref())? {
                Some(file) => {
                    if !stage_budget.is_empty() {
                        bail!(
                            "--stage-budget applies to a change; an artifact's lease is the \
                             whole of what expires"
                        );
                    }
                    journal::claim_artifact(
                        &ctx,
                        &file,
                        ttl.as_deref(),
                        takeover,
                        because.as_deref(),
                    )
                }
                None => {
                    let change = infer(change.as_deref())?;
                    commands::claim(&ctx, &change, ttl, stage_budget, takeover, because)
                }
            }
        }
        Cmd::Stage {
            change,
            stage,
            claim,
            note,
            note_file,
            blocker,
        } => {
            let note = match (note, note_file) {
                (None, None) => None,
                (note, note_file) => Some(commands::read_body(note, note_file)?),
            };
            match artifact(&ctx, change.as_deref())? {
                Some(file) => {
                    journal::stage_artifact(&ctx, &file, stage.into(), note, blocker, claim)
                }
                None => {
                    let change = infer(change.as_deref())?;
                    commands::stage(&ctx, &change, stage, note, blocker, claim)
                }
            }
        }
        Cmd::Snapshot {
            change,
            base,
            brief_version,
            verify,
            gate,
            all,
            rerun,
            attribution: AttributionOpts { contributors, solo },
            amend,
            squash,
            message,
            links,
        } => {
            let change = infer(change.as_deref())?;
            if let Some(patchset) = amend {
                commands::review::amend_attribution(&ctx, &change, patchset, contributors, solo)?;
                Ok(0)
            } else {
                commands::snapshot_with_verify(
                    &ctx,
                    &change,
                    base,
                    brief_version,
                    verify,
                    gate,
                    all,
                    rerun,
                    contributors,
                    solo,
                    links.journal_ref,
                    links.thread,
                    squash,
                    message,
                )
            }
        }
        Cmd::Keep {
            kind,
            change,
            body,
            evidence,
            cites,
        } => {
            let change = infer(change.as_deref())?;
            let text = commands::read_body(body.body, body.body_file)?;
            commands::keep(&ctx, &change, kind.into(), text, evidence, cites)?;
            Ok(0)
        }
        Cmd::Resolve {
            mut change,
            finding,
            batch_json,
            status,
            to,
            override_data_safety,
            commit,
            evidence,
            evidence_event,
        } => {
            let items = if batch_json.is_some() {
                batch
            } else {
                // With one positional, the change is inferred.
                let finding = finding.or_else(|| change.take()).expect("required by clap");
                vec![commands::review::Resolution {
                    finding,
                    status: status.expect("required by clap"),
                    to,
                    override_data_safety,
                    commit,
                    evidence,
                    evidence_event,
                }]
            };
            commands::resolve(&ctx, &infer(change.as_deref())?, items)?;
            Ok(0)
        }
        Cmd::Review {
            change,
            verdict,
            start,
            relation,
            json,
            body,
            snapshot,
            attribution,
            patchset,
            cause,
            forge_source,
            findings_json,
            provisional,
            receipt,
        } => {
            if let Some(receipt) = receipt {
                return commands::ingest_receipt(
                    &ctx,
                    commands::ReceiptItemKind::Verdict,
                    &receipt,
                    json,
                );
            }
            let change = infer(change.as_deref())?;
            if start {
                commands::review_start(&ctx, &change, patchset)?;
            } else if let Some(verdict) = verdict {
                let body = match (&body.body, &body.body_file) {
                    (None, None) => None,
                    _ => Some(commands::read_body(body.body, body.body_file)?),
                };
                commands::review(
                    &ctx,
                    &change,
                    commands::ReviewArgs {
                        forge_source,
                        verdict,
                        relation,
                        body,
                        patchset,
                        causes: cause,
                        findings_json,
                        snapshot_first: snapshot,
                        contributors: attribution.contributors,
                        solo: attribution.solo,
                        provisional,
                        findings: Vec::new(),
                    },
                )?;
            } else {
                if body.body.is_some()
                    || body.body_file.is_some()
                    || snapshot
                    || patchset.is_some()
                    || !cause.is_empty()
                    || !forge_source.is_empty()
                    || findings_json.is_some()
                    || provisional.is_some()
                {
                    anyhow::bail!("--verdict is required for the review write path");
                }
                commands::read_review(&ctx, &change, json)?;
            }
            Ok(0)
        }
        Cmd::Receipt {
            cmd: Some(ReceiptCmd::Template { verdict, audit }),
        } => {
            if verdict.is_empty() {
                commands::receipt_template(&ctx, commands::ReceiptItemKind::Audit, &audit)?;
            } else {
                commands::receipt_template(&ctx, commands::ReceiptItemKind::Verdict, &verdict)?;
            }
            Ok(0)
        }
        Cmd::Receipt { cmd: None } => unreachable!("bare group returned earlier"),
        Cmd::Publication {
            target,
            revision,
            profile,
            skip_green,
        } => commands::publication(
            &ctx,
            &target,
            &profile,
            skip_green,
            revision.as_deref(),
            flag_change.as_deref(),
        ),
        Cmd::Verify {
            change,
            all,
            parallel,
            rerun,
            skip_green: _,
            event,
            gate,
            command,
            probe,
            brief_version,
            probe_phase,
            attest,
            after_integration,
            result,
            tested_revision,
            execution_host,
            runner,
            environment,
            note,
            waive_dirty,
            falsified_by,
            predicted,
            against,
            dry_run,
            json,
            bypass,
        } => {
            if bypass.is_some() {
                bail!("{}", gates::BYPASS_RETIRED);
            }
            let change = infer(change.as_deref())?;
            commands::verify(
                &ctx,
                &change,
                commands::VerifyArgs {
                    all,
                    parallel,
                    rerun,
                    event,
                    gate,
                    command,
                    probe,
                    brief_version,
                    probe_phase,
                    attest,
                    after_integration,
                    result,
                    tested_revision,
                    execution_host,
                    runner,
                    environment,
                    note,
                    waive_dirty,
                    falsified_by,
                    predicted,
                    against,
                    dry_run,
                    json,
                    bypass,
                    landing: None,
                },
            )
        }
        Cmd::Done {
            change,
            attribution,
            links,
        } => {
            let change = infer(change.as_deref())?;
            commands::done(
                &ctx,
                &change,
                attribution.contributors,
                attribution.solo,
                links.journal_ref,
                links.thread,
            )
        }
        Cmd::Rebase {
            change,
            parent,
            continue_rebase,
            abort,
            verify,
            attribution,
        } => {
            let change = infer(change.as_deref())?;
            commands::rebase(
                &ctx,
                &change,
                commands::RebaseOptions {
                    parent,
                    continue_rebase,
                    abort,
                    verify,
                    contributors: attribution.contributors,
                    solo: attribution.solo,
                },
            )
        }
        Cmd::Env => Ok(context::print_env()),
        Cmd::Guide { .. } => unreachable!("guide reads precede identity resolution"),
        Cmd::Completions { shell } => {
            let mut command = cli_command();
            clap_complete::generate(shell, &mut command, "arc", &mut std::io::stdout());
            Ok(0)
        }
        Cmd::Mangen { out_dir } => {
            std::fs::create_dir_all(&out_dir)
                .with_context(|| format!("cannot create {}", out_dir.display()))?;
            let mut buffer = Vec::new();
            clap_mangen::Man::new(cli_command()).render(&mut buffer)?;
            let path = out_dir.join("arc.1");
            std::fs::write(&path, buffer)
                .with_context(|| format!("cannot write {}", path.display()))?;
            println!("{}", path.display());
            Ok(0)
        }
        Cmd::Slots { command } => {
            match command.expect("bare group returned earlier") {
                SlotsCmd::Status { json } => commands::slots::status(&ctx, json)?,
                SlotsCmd::Release { slot, token } => commands::slots::release(&ctx, &slot, &token)?,
                SlotsCmd::Recover { slot, token } => commands::slots::recover(&ctx, &slot, &token)?,
                SlotsCmd::Warm { target, limit } => {
                    commands::slots::warm(&ctx, target.as_deref(), limit)?
                }
            }
            Ok(0)
        }
        Cmd::Fork { command } => match command.expect("bare group returned earlier") {
            ForkCmd::Begin { slug, from } => fork::begin(&ctx, &slug, from.as_deref()),
            ForkCmd::Adopt {
                slug,
                branch,
                intent,
            } => fork::adopt(&ctx, &slug, branch.as_deref(), intent.as_deref()),
            ForkCmd::Retire {
                slug,
                outcome,
                keep_worktree,
                force,
            } => fork::retire(&ctx, &slug, &outcome, keep_worktree, force),
            ForkCmd::List { json } => fork::list(&ctx, json),
            ForkCmd::Thread { slug } => fork::thread(&ctx, &slug),
        },
        Cmd::Hold {
            change,
            hold_positional,
            release,
            hold,
            reason,
            reason_file,
        } => {
            if release {
                let hold_id = hold
                    .or(hold_positional)
                    .context("--release requires a hold event ID (positional or --hold <ID>)")?;
                let reason = match (reason, reason_file) {
                    (None, None) => None,
                    (reason, reason_file) => Some(commands::read_body(reason, reason_file)?),
                };
                commands::release_hold(&ctx, &change, &hold_id, reason)?;
            } else {
                let reason = commands::read_body(reason, reason_file)?;
                commands::hold(&ctx, &change, reason)?;
            }
            Ok(0)
        }
        Cmd::Land {
            together,
            preview,
            diagnose,
            max_comparisons,
            evidence,
            recover,
            abandon,
            reason,
            max_attempts,
            provisional,
            for_replica,
            for_forge,
            change,
            tag,
            into,
            message,
            cleanup,
            discard,
            no_cleanup,
            dry_run,
            json,
            expect_basis,
            shape,
            debt,
            debt_importance,
            debt_kind,
            read,
            qualifiers,
            no_trailers,
        } => {
            let recovery_mode = recover.is_some() || abandon.is_some();
            if recovery_mode {
                if recover.is_some() && abandon.is_some() {
                    eprintln!("error: --recover cannot be combined with --abandon");
                    return Ok(2);
                }
                if abandon.is_some() && reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
                    eprintln!("error: --abandon requires --reason");
                    return Ok(2);
                }
                if recover.is_some() && reason.is_some() {
                    eprintln!("error: --reason requires --abandon");
                    return Ok(2);
                }
                if !change.is_empty() || flag_change.is_some() {
                    eprintln!("error: --recover and --abandon take no change arguments");
                    return Ok(2);
                }
                let mut incompatible = Vec::new();
                if provisional {
                    incompatible.push("--provisional");
                }
                if for_replica.is_some() {
                    incompatible.push("--for-replica");
                }
                if for_forge.is_some() {
                    incompatible.push("--for-forge");
                }
                if shape.is_some() {
                    incompatible.push("--shape");
                }
                if message.is_some() {
                    incompatible.push("--message");
                }
                if expect_basis.is_some() {
                    incompatible.push("--expect-basis");
                }
                if !tag.is_empty() {
                    incompatible.push("--tag");
                }
                if debt.is_some() {
                    incompatible.push("--debt");
                }
                if debt_importance.is_some() {
                    incompatible.push("--importance");
                }
                if debt_kind.is_some() {
                    incompatible.push("--kind");
                }
                if read.is_some() {
                    incompatible.push("--read");
                }
                if !qualifiers.is_empty() {
                    incompatible.push("--qualifier");
                }
                if into.is_some() {
                    incompatible.push("--into");
                }
                if dry_run {
                    incompatible.push("--dry-run");
                }
                if preview {
                    incompatible.push("--preview");
                }
                if diagnose.is_some() {
                    incompatible.push("--diagnose");
                }
                if max_comparisons.is_some() {
                    incompatible.push("--max-comparisons");
                }
                if !evidence.is_empty() {
                    incompatible.push("--evidence");
                }
                if json {
                    incompatible.push("--json");
                }
                if max_attempts.is_some() {
                    incompatible.push("--max-attempts");
                }
                if cleanup {
                    incompatible.push("--cleanup");
                }
                if discard.is_some() {
                    incompatible.push("--discard");
                }
                if no_cleanup {
                    incompatible.push("--no-cleanup");
                }
                if no_trailers {
                    incompatible.push("--no-trailers");
                }
                if !incompatible.is_empty() {
                    eprintln!(
                        "error: {} cannot be used with --recover/--abandon",
                        incompatible.join(", ")
                    );
                    return Ok(2);
                }
                return commands::land::land(
                    &ctx,
                    commands::land::LandArgs {
                        changes: Vec::new(),
                        target: None,
                        debt: None,
                        dry_run: false,
                        preview: false,
                        diagnose: None,
                        max_comparisons: None,
                        evidence: Vec::new(),
                        json: false,
                        recover,
                        abandon,
                        reason,
                        max_attempts: 1,
                        no_trailers: false,
                        cleanup: None,
                        discard: None,
                    },
                );
            }
            if reason.is_some() {
                eprintln!("error: --reason requires --abandon");
                return Ok(2);
            }
            if together {
                let mut queue_only = Vec::new();
                if provisional {
                    queue_only.push("--provisional");
                }
                if for_replica.is_some() {
                    queue_only.push("--for-replica");
                }
                if for_forge.is_some() {
                    queue_only.push("--for-forge");
                }
                if shape.is_some() {
                    queue_only.push("--shape");
                }
                if message.is_some() {
                    queue_only.push("--message");
                }
                if expect_basis.is_some() {
                    queue_only.push("--expect-basis");
                }
                if !tag.is_empty() {
                    queue_only.push("--tag");
                }
                if debt_importance.is_some() {
                    queue_only.push("--importance");
                }
                if debt_kind.is_some() {
                    queue_only.push("--kind");
                }
                if read.is_some() {
                    queue_only.push("--read");
                }
                if !qualifiers.is_empty() {
                    queue_only.push("--qualifier");
                }
                if !queue_only.is_empty() {
                    eprintln!(
                        "error: {} cannot be used with --together",
                        queue_only.join(", ")
                    );
                    return Ok(2);
                }
                if dry_run && preview {
                    eprintln!("error: --dry-run cannot be combined with --preview");
                    return Ok(2);
                }
                if preview && max_attempts.is_some() {
                    eprintln!("error: --max-attempts cannot be used with --preview");
                    return Ok(2);
                }
                if diagnose.is_some() && (!preview || max_comparisons.is_none()) {
                    eprintln!("error: --diagnose requires --preview and --max-comparisons");
                    return Ok(2);
                }
                if max_comparisons.is_some() && diagnose.is_none() {
                    eprintln!("error: --max-comparisons requires --diagnose");
                    return Ok(2);
                }
                if !evidence.is_empty() && diagnose.is_none() {
                    eprintln!("error: --evidence requires --diagnose");
                    return Ok(2);
                }
                if json && !dry_run && !preview {
                    eprintln!("error: --json requires --dry-run or --preview with --together");
                    return Ok(2);
                }
                let changes = match change.as_slice() {
                    [] => match select(None)? {
                        Some(selected) => vec![selected],
                        None => {
                            eprintln!(
                                "error: --together requires named change arguments (bare worktree inference is only for queue mode)"
                            );
                            return Ok(2);
                        }
                    },
                    [one] => select(Some(one.clone()))?.into_iter().collect(),
                    many if flag_change.is_some() => {
                        eprintln!(
                            "error: {} changes were named as arguments and one more as --change; name them all the same way",
                            many.len()
                        );
                        return Ok(2);
                    }
                    many => many.to_vec(),
                };
                return commands::land::land(
                    &ctx,
                    commands::land::LandArgs {
                        changes,
                        target: into,
                        debt,
                        dry_run,
                        preview,
                        diagnose,
                        max_comparisons,
                        evidence,
                        json,
                        recover: None,
                        abandon: None,
                        reason: None,
                        max_attempts: max_attempts.unwrap_or(1),
                        no_trailers,
                        cleanup: if cleanup || discard.is_some() {
                            Some(true)
                        } else if no_cleanup {
                            Some(false)
                        } else {
                            None
                        },
                        discard,
                    },
                );
            }
            let mut together_only = Vec::new();
            if preview {
                together_only.push("--preview");
            }
            if diagnose.is_some() {
                together_only.push("--diagnose");
            }
            if max_comparisons.is_some() {
                together_only.push("--max-comparisons");
            }
            if !evidence.is_empty() {
                together_only.push("--evidence");
            }
            if max_attempts.is_some() {
                together_only.push("--max-attempts");
            }
            if !together_only.is_empty() {
                eprintln!("error: {} requires --together", together_only.join(", "));
                return Ok(2);
            }
            // A list names its own members; `--change` names one, and mixing
            // the two spellings leaves no reading of what the run was asked
            // to land.
            let changes = match change.as_slice() {
                [] => match select(None)? {
                    Some(selected) => vec![selected],
                    None if tag.is_empty() => {
                        let store = ctx.store()?;
                        context::infer_change(&store, &ctx.cwd)?
                            .into_iter()
                            .collect()
                    }
                    None => Vec::new(),
                },
                [one] => select(Some(one.clone()))?.into_iter().collect(),
                many if flag_change.is_some() => {
                    bail!(
                        "{} changes were named as arguments and one more as --change; \
                         name them all the same way",
                        many.len()
                    )
                }
                many => many.to_vec(),
            };
            commands::integrate(
                &ctx,
                &changes,
                commands::IntegrateArgs {
                    provisional,
                    for_replica,
                    for_forge,
                    tags: tag,
                    into,
                    message,
                    discard,
                    cleanup: if cleanup || discard.is_some() {
                        Some(true)
                    } else if no_cleanup {
                        Some(false)
                    } else {
                        None
                    },
                    dry_run,
                    json,
                    expect_basis,
                    shape,
                    debt: debt.map(|reason| commands::DebtDeclaration {
                        reason,
                        kind: debt_kind,
                        read: commands::IneligibleInputs { read, qualifiers },
                        importance: debt_importance,
                    }),
                    no_trailers,
                },
            )
        }
        Cmd::Debt {
            change,
            reason,
            importance,
            note,
            kind,
            read,
            qualifiers,
            extent,
            extent_paths,
            extent_exclude,
            extent_domain,
        } => {
            let inputs = commands::IneligibleInputs { read, qualifiers };
            let extent = crate::extent::ExtentInput::from_flags(
                extent.is_some(),
                extent_paths,
                extent_exclude,
                extent_domain,
            )?;
            commands::declare_debt(
                &ctx,
                &change,
                reason,
                kind,
                &inputs,
                extent.as_ref(),
                importance,
                note,
            )?;
            Ok(0)
        }
        Cmd::Audit {
            change,
            record_undischarged,
            verdict,
            body,
            body_file,
            findings_json,
            extent,
            extent_paths,
            extent_exclude,
            extent_domain,
            receipt,
            json,
        } => {
            if let Some(receipt) = receipt {
                return commands::ingest_receipt(
                    &ctx,
                    commands::ReceiptItemKind::Audit,
                    &receipt,
                    json,
                );
            }
            let (Some(change), Some(verdict)) = (change, verdict) else {
                anyhow::bail!("an audit names a change and --verdict");
            };
            ctx.ensure_audit_identity(record_undischarged)?;
            // An audit body is optional; read_body refuses an absent one.
            let body = match (&body, &body_file) {
                (None, None) => None,
                _ => Some(commands::read_body(body, body_file)?),
            };
            commands::audit(
                &ctx,
                &change,
                commands::AuditArgs {
                    verdict,
                    body,
                    findings_json,
                    findings: Vec::new(),
                    extent: crate::extent::ExtentInput::from_flags(
                        extent.is_some(),
                        extent_paths,
                        extent_exclude,
                        extent_domain,
                    )?,
                },
            )?;
            Ok(0)
        }
        Cmd::Close {
            change,
            assert_integrated,
            patchset,
            into,
            target_before,
            correspondence,
            derive_correspondence,
            abandoned,
            superseded,
            cleanup,
            external_reference,
        } => {
            commands::close(
                &ctx,
                &change,
                commands::CloseArgs {
                    assert_integrated,
                    patchset,
                    into,
                    target_before,
                    correspondence,
                    derive_correspondence,
                    abandoned,
                    superseded_by: superseded,
                    external_reference,
                    cleanup,
                },
            )?;
            Ok(0)
        }
        Cmd::Forge { cmd } => match cmd.expect("bare group returned earlier") {
            ForgeCmd::Show {
                change,
                provider,
                host,
                repo,
                pr,
                history,
                observation,
                body,
                json,
            } => {
                let identity = provider
                    .map(|provider| {
                        forge_view::Identity::parse(&format!(
                            "{}:{}/{}#{}",
                            provider,
                            host.unwrap(),
                            repo.unwrap(),
                            pr.unwrap()
                        ))
                    })
                    .transpose()?;
                forge_view::show(
                    &ctx,
                    change.as_deref(),
                    identity,
                    forge_view::Options {
                        history,
                        observation,
                        body,
                        ..Default::default()
                    },
                    json,
                )?;
                Ok(0)
            }
            ForgeCmd::Observe {
                change,
                file,
                custody_dir,
                example,
                json,
            } => {
                if example {
                    commands::forge_observe_example()?;
                } else {
                    let change = change.context("CHANGE is required without --example")?;
                    let file = file.context("--file is required without --example")?;
                    commands::forge_observe(&ctx, &change, &file, custody_dir.as_deref(), json)?;
                }
                Ok(0)
            }
            ForgeCmd::Ingest(cli) => {
                let ForgeIngestCli {
                    change,
                    file,
                    format,
                    provider,
                    host,
                    repo,
                    pr,
                    url,
                    base_repo,
                    base_ref,
                    head_repo,
                    head_ref,
                    head_sha,
                    base_sha,
                    comments_file,
                    reviews_file,
                    checks_file,
                    truncated,
                    read_id,
                    read_at,
                    adapter,
                    out_manifest,
                    out_custody_dir,
                    dry_run,
                    json,
                } = *cli;
                let read_at = read_at
                    .as_deref()
                    .map(|raw| {
                        chrono::DateTime::parse_from_rfc3339(raw)
                            .map(|dt| dt.with_timezone(&chrono::Utc))
                            .with_context(|| format!("invalid --read-at timestamp {raw:?}"))
                    })
                    .transpose()?;
                commands::forge_ingest(
                    &ctx,
                    &change,
                    commands::ForgeIngestArgs {
                        file,
                        format,
                        overrides: forge_ingest::IngestOverrides {
                            provider,
                            host,
                            repository: repo,
                            pr_number: pr,
                            url,
                            base_repo,
                            base_ref,
                            head_repo,
                            head_ref,
                            head_sha,
                            base_sha,
                            read_id,
                            read_at,
                            adapter,
                            truncated,
                        },
                        comments_file,
                        reviews_file,
                        checks_file,
                        out_manifest,
                        out_custody_dir,
                        dry_run,
                        json,
                    },
                )?;
                Ok(0)
            }
            ForgeCmd::Declare {
                change,
                host,
                base_repo,
                base_ref,
                head_repo,
                head_ref,
                policy,
            } => {
                commands::forge_declare(
                    &ctx, &change, host, base_repo, base_ref, head_repo, head_ref, policy,
                )?;
                Ok(0)
            }
            ForgeCmd::Link {
                observation,
                json,
                change,
                pr,
                url,
                base_repo,
                base_ref,
                head_repo,
                head_ref,
                head_sha,
            } => commands::forge_link(
                &ctx,
                &change,
                commands::ForgeLinkArgs {
                    observation,
                    json,
                    pr_number: pr,
                    url,
                    base_repo,
                    base_ref,
                    head_repo,
                    head_ref,
                    head_sha,
                },
            ),
            ForgeCmd::Checks {
                observation,
                json,
                link,
                change,
                pr_head,
                state,
                detail,
            } => {
                commands::forge_checks(
                    &ctx,
                    &change,
                    commands::ForgeChecksArgs {
                        pr_head,
                        state,
                        detail,
                        observation,
                        link,
                        json,
                    },
                )?;
                Ok(0)
            }
            ForgeCmd::PrState {
                observation,
                json,
                change,
                state,
                merge_sha,
                link,
            } => {
                commands::forge_pr_state(&ctx, &change, state, merge_sha, link, observation, json)?;
                Ok(0)
            }
        },
        Cmd::History { cmd } => match cmd.expect("bare group returned earlier") {
            HistoryCmd::Withdraw { event_id, reason } => {
                commands::withdraw_rewrite(&ctx, &event_id, reason)?;
                Ok(0)
            }
            HistoryCmd::Rewrite {
                map,
                reason,
                tool,
                cmd,
            } => match cmd {
                Some(rewrite) => dispatch_rewrite(&ctx, rewrite),
                None => {
                    let map = map.ok_or_else(|| anyhow::anyhow!("missing required --map"))?;
                    let reason =
                        reason.ok_or_else(|| anyhow::anyhow!("missing required --reason"))?;
                    commands::record_rewrite(&ctx, &map, reason, tool)?;
                    Ok(0)
                }
            },
            HistoryCmd::Resolve { revision } => commands::resolve_rewritten(&ctx, &revision),
        },
        Cmd::Candidate { cmd } => match cmd.expect("bare group returned earlier") {
            CandidateCmd::Register {
                tree,
                brief,
                producers,
                parents,
                adopts,
                episodes,
                id,
                evidence_file,
                custody_dir,
            } => commands::candidate::register(
                &ctx,
                commands::candidate::RegisterArgs {
                    tree,
                    brief,
                    producers,
                    parents,
                    adopts,
                    episodes,
                    id,
                    evidence_file,
                    custody_dir,
                },
            )
            .map(|_| 0),
            CandidateCmd::Show { id, json } => {
                commands::candidate::show(&ctx, &id, json).map(|_| 0)
            }
            CandidateCmd::List { brief, json } => {
                commands::candidate::list(&ctx, brief.as_deref(), json).map(|_| 0)
            }
            CandidateCmd::Judge {
                id,
                rejected: _,
                superseded_by,
                reason,
            } => commands::candidate::judge(&ctx, id, superseded_by, reason).map(|_| 0),
            CandidateCmd::Retire { id } => commands::candidate::retire(&ctx, id).map(|_| 0),
            CandidateCmd::Verify { id, gate } => {
                commands::selection::verify(&ctx, &id, gate.as_deref())
            }
            CandidateCmd::Select {
                chosen,
                into,
                target,
                evaluations,
                rationale,
            } => commands::selection::select(
                &ctx,
                commands::selection::SelectArgs {
                    chosen,
                    into,
                    target,
                    evaluations,
                    rationale,
                },
            ),
            CandidateCmd::Promote { selection } => commands::selection::promote(&ctx, &selection),
        },
        Cmd::Context { cmd } => match cmd.expect("bare group returned earlier") {
            ContextCmd::Read {
                subject,
                episode,
                record,
                path,
                digest,
                lines,
                whole,
                at,
                from_tapes,
            } => match (from_tapes, record, path, digest) {
                (Some(file), _, _, _) => commands::relations::read_from_tapes(
                    &ctx,
                    commands::relations::TapesArgs {
                        subject,
                        episode,
                        file,
                        at,
                    },
                ),
                (None, Some(record), Some(path), Some(digest)) => commands::relations::read(
                    &ctx,
                    commands::relations::ReadArgs {
                        subject,
                        episode,
                        record,
                        path,
                        digest,
                        coverage: match (lines, whole) {
                            (Some((from, to)), _) => model::ReadCoverage::Lines { from, to },
                            (None, true) => model::ReadCoverage::Whole,
                            (None, false) => model::ReadCoverage::Unknown,
                        },
                        at,
                    },
                ),
                _ => Err(anyhow::anyhow!(
                    "--record needs --path and --digest; or read from --from-tapes"
                )),
            }
            .map(|_| 0),
            ContextCmd::Declare {
                subject,
                cites: _,
                relies_on,
                considers,
                path,
                at,
                artifact,
                citation,
                disclosure_file,
                custody_dir,
                forge_origin,
            } => commands::relations::declare(
                &ctx,
                commands::relations::DeclareArgs {
                    subject,
                    relation: if relies_on {
                        model::DeclaredRelation::ReliesOn
                    } else if considers {
                        model::DeclaredRelation::Considers
                    } else {
                        model::DeclaredRelation::Cites
                    },
                    path,
                    at,
                    artifact,
                    citation,
                    disclosure_file,
                    custody_dir,
                    forge_origin,
                },
            )
            .map(|_| 0),
            ContextCmd::Capture {
                record,
                subject,
                pinned,
                unpinned: _,
            } => commands::relations::capture(
                &ctx,
                record,
                subject,
                if pinned {
                    model::CaptureState::Pinned
                } else {
                    model::CaptureState::Unpinned
                },
            )
            .map(|_| 0),
        },
        Cmd::Checkpoint { cmd } => match cmd.expect("bare group returned earlier") {
            CheckpointCmd::Record {
                name,
                rev,
                tag,
                note,
                milestone,
                series,
            } => commands::record_checkpoint(&ctx, name, rev, tag, note, milestone, series)
                .map(|_| 0),
            CheckpointCmd::Show { name, json } => {
                commands::show_checkpoint(&ctx, name, json).map(|_| 0)
            }
            CheckpointCmd::List { json } => commands::list_checkpoints(&ctx, json).map(|_| 0),
        },
        Cmd::Run { cmd } => match cmd.expect("bare group returned earlier") {
            RunCmd::Correction(args) => commands::run::correction(&ctx, args).map(|_| 0),
            RunCmd::Dispatch {
                intent,
                route,
                worktree,
                change,
                fork,
                range,
                journal,
                brief_event_id,
                note,
            } => {
                commands::dispatch_run(
                    &ctx,
                    commands::DispatchInput {
                        intent,
                        route,
                        worktree,
                        change,
                        fork,
                        range,
                        journal,
                        brief_event_id,
                        note,
                    },
                )?;
                Ok(0)
            }
            RunCmd::Bind {
                dispatch_event_id,
                executor_harness,
                executor_session,
                t3,
                handle,
                forked_from,
                parent_session,
                executor_role,
            } => {
                commands::bind_run(
                    &ctx,
                    &dispatch_event_id,
                    commands::BindingInput {
                        executor_harness,
                        executor_session,
                        t3,
                        handle,
                        forked_from,
                        parent_session,
                        role: executor_role.map(|role| role.name().to_string()),
                    },
                )?;
                Ok(0)
            }
            RunCmd::End {
                dispatch_event_id,
                outcome,
                reviewed_head,
                raised_json,
                deferred_json,
                collects,
                note,
            } => {
                commands::end_run(
                    &ctx,
                    &dispatch_event_id,
                    commands::EndingInput {
                        outcome,
                        reviewed_head,
                        raised_json,
                        deferred_json,
                        collects,
                        note,
                    },
                )?;
                Ok(0)
            }
            RunCmd::List { json } => {
                commands::list_runs(&ctx, json)?;
                Ok(0)
            }
            RunCmd::Cost { cmd } => dispatch_cost(&ctx, cmd.expect("bare group returned earlier")),
        },
        Cmd::Rounds { cmd } => match cmd.expect("bare group returned earlier") {
            RoundsCmd::Limit {
                change,
                rounds,
                reason,
            } => {
                commands::set_review_rounds(&ctx, &change, rounds, reason)?;
                Ok(0)
            }
            RoundsCmd::Ladder { cmd } => match cmd.expect("bare group returned earlier") {
                ReviewLadderCmd::Import { file } => {
                    commands::review_ladder_import(&ctx, &infer(None)?, &file)
                }
                ReviewLadderCmd::Show { json } => {
                    commands::review_ladder_show(&ctx, flag_change.as_deref(), json)
                }
            },
            RoundsCmd::Guard(args) => {
                commands::guard_decision(&ctx, args)?;
                Ok(0)
            }
            RoundsCmd::External { cmd } => match cmd.expect("bare group returned earlier") {
                ExternalCmd::Verdict {
                    change,
                    verdict,
                    decided_by,
                    reference,
                    revision,
                    findings_json,
                } => {
                    commands::record_external_verdict(
                        &ctx,
                        &change,
                        commands::ExternalVerdictArgs {
                            verdict,
                            decided_by,
                            reference,
                            revision,
                            findings_json,
                        },
                    )?;
                    Ok(0)
                }
            },
            RoundsCmd::Finding {
                change,
                summary,
                body,
                blocking,
                tags,
                severity,
                patchset,
                anchor,
                forge_source,
            } => {
                let change = infer(change.as_deref())?;
                let text = match (&body.body, &body.body_file) {
                    (None, None) => None,
                    _ => Some(commands::read_body(body.body, body.body_file)?),
                };
                commands::finding(
                    &ctx,
                    &change,
                    summary,
                    text,
                    blocking,
                    tags,
                    severity,
                    patchset,
                    &anchor.to_args(),
                    &forge_source,
                )?;
                Ok(0)
            }
            RoundsCmd::Comment {
                change,
                body,
                patchset,
                anchor,
            } => {
                let change = infer(change.as_deref())?;
                let text = commands::read_body(body.body, body.body_file)?;
                commands::comment(&ctx, &change, text, patchset, &anchor.to_args())?;
                Ok(0)
            }
            RoundsCmd::Reply {
                change,
                event_id,
                body,
            } => {
                let change = infer(change.as_deref())?;
                let text = commands::read_body(body.body, body.body_file)?;
                commands::reply(&ctx, &change, event_id, text)?;
                Ok(0)
            }
            RoundsCmd::Pass { cmd } => match cmd.expect("bare group returned earlier") {
                PassCmd::Open { member, note } => {
                    commands::open_pass(&ctx, member, note)?;
                    Ok(0)
                }
                PassCmd::Complete { pass_id, note } => {
                    commands::complete_pass(&ctx, pass_id, note)?;
                    Ok(0)
                }
                PassCmd::Abandon { pass_id, reason } => {
                    commands::abandon_pass(&ctx, pass_id, reason)?;
                    Ok(0)
                }
                PassCmd::List { json } => commands::list_passes(&ctx, json).map(|_| 0),
            },
        },
        Cmd::Policy { cmd } => match cmd.expect("bare group returned earlier") {
            PolicyCmd::Show => commands::policy_show(&ctx),
            PolicyCmd::Path => commands::policy_path(&ctx),
            PolicyCmd::Write { body_file } => {
                let text = commands::read_body(None, Some(body_file))?;
                commands::policy_write(&ctx, &text)
            }
        },
        Cmd::Config {
            check_writable,
            json,
        } => {
            if check_writable {
                return commands::check_writable(&ctx, json);
            }
            let cfg = config::load()?;
            let store_root = store::Store::resolve_root(&ctx.cwd)
                .map(|p| p.display().to_string())
                .ok();
            // The same resolution `arc journal dir` answers, reported where a
            // caller already collects paths. Unresolved is a null plus the
            // resolver's diagnostic, not a failure: config stays usable in a
            // directory no journal anchors, and answers without creating one.
            let journal_resolution = journal::resolve_dir(&ctx.cwd);
            let (journal_dir, journal_error) = match journal_resolution {
                Ok(dir) => (Some(dir.display().to_string()), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            let mut resolved = serde_json::json!({
                "schema": style::CONFIG_SCHEMA,
                "style": style::resolved_style(&ctx.cwd, "HEAD", style::StyleFlags::default())?.keys,
                "sandbox": cfg.sandbox.as_ref().map(|p| p.display().to_string()),
                "ai_home": cfg.ai_home.display().to_string(),
                "config_file": cfg.config_path.display().to_string(),
                "config_file_exists": cfg.config_path.is_file(),
                "worktrees_dir": cfg.worktrees_dir.display().to_string(),
                "data_root": cfg.data_root.map(|p| p.display().to_string()),
                "store_root_for_cwd": store_root,
                "journal_dir_for_cwd": journal_dir,
            });
            if let Some(error) = journal_error {
                resolved["journal_resolution_error"] = serde_json::json!(error);
            }
            println!("{}", serde_json::to_string_pretty(&resolved)?);
            Ok(0)
        }
        Cmd::Sandbox { cmd } => match cmd.expect("bare group returned earlier") {
            SandboxCmd::Clone {
                prefix,
                workbench_content,
                json,
            } => commands::sandbox::clone(&ctx, Path::new(&prefix), workbench_content, json),
            SandboxCmd::Diff { prefix, json } => {
                commands::sandbox::diff(&ctx, Path::new(&prefix), json)
            }
            SandboxCmd::Discard { prefix } => commands::sandbox::discard(&ctx, Path::new(&prefix)),
        },
        Cmd::Ledger { cmd } => match cmd.expect("bare group returned earlier") {
            LedgerCmd::Status { json } => commands::ledger_status(&ctx, json),
        },
        Cmd::Doctor { json, verbose } => commands::run_doctor(&ctx, json, verbose),
        Cmd::Instructions { cmd } => {
            let InstructionsCmd::Git { check } = cmd.expect("bare group returned earlier");
            commands::instructions_git(check.as_deref())
        }
        Cmd::Hooks { cmd } => match cmd.expect("bare group returned earlier") {
            HooksCmd::Install { force } => {
                commands::hooks_install(&ctx, force)?;
                Ok(0)
            }
            HooksCmd::Uninstall => {
                commands::hooks_uninstall(&ctx)?;
                Ok(0)
            }
            HooksCmd::Status => {
                commands::hooks_status(&ctx)?;
                Ok(0)
            }
        },
        Cmd::HookRun { name, args } => Ok(commands::hook_run(&ctx, &name, &args)),
        Cmd::Workspace { cmd } => {
            let (view, json) = match cmd.expect("bare group returned earlier") {
                WorkspaceCmd::Gates {
                    under,
                    here,
                    global: _,
                    retired,
                    json,
                } => (
                    commands::WorkspaceView::Gates {
                        scope: workspace_scope(under, here)?,
                        show_retired: retired,
                    },
                    json,
                ),
                WorkspaceCmd::List { json } => (commands::WorkspaceView::List, json),
                WorkspaceCmd::Inbox {
                    under,
                    here,
                    global: _,
                    json,
                } => (
                    commands::WorkspaceView::Inbox {
                        scope: workspace_scope(under, here)?,
                    },
                    json,
                ),
                WorkspaceCmd::Pins {
                    under,
                    here,
                    global: _,
                    json,
                } => (
                    commands::WorkspaceView::Pins {
                        scope: workspace_scope(under, here)?,
                    },
                    json,
                ),
                WorkspaceCmd::Progress {
                    under,
                    here,
                    global: _,
                    plain,
                    json,
                } => (
                    commands::WorkspaceView::Progress {
                        scope: workspace_scope(under, here)?,
                        plain,
                    },
                    json,
                ),
                WorkspaceCmd::Milestones {
                    under,
                    here,
                    global: _,
                    plain,
                    json,
                } => (
                    commands::WorkspaceView::Milestones {
                        scope: workspace_scope(under, here)?,
                        plain,
                    },
                    json,
                ),
                WorkspaceCmd::Inventory {
                    storage,
                    retired,
                    under,
                    here,
                    global: _,
                    json,
                } => (
                    commands::WorkspaceView::Inventory {
                        scope: workspace_scope(under, here)?,
                        storage,
                        show_retired: retired,
                    },
                    json,
                ),
                WorkspaceCmd::Reconcile {
                    under,
                    here,
                    global: _,
                    retired,
                    limit,
                    json,
                } => (
                    commands::WorkspaceView::Reconcile {
                        scope: workspace_scope(under, here)?,
                        show_retired: retired,
                        limit: usize::from(limit),
                    },
                    json,
                ),
                WorkspaceCmd::Report {
                    under,
                    here,
                    global: _,
                    previous,
                    retired,
                    library,
                    progress,
                    milestones,
                    json,
                } => (
                    commands::WorkspaceView::Report {
                        scope: workspace_scope(under, here)?,
                        previous,
                        show_retired: retired,
                        library,
                        progress,
                        milestones,
                    },
                    json,
                ),
                WorkspaceCmd::Watch {
                    under,
                    here,
                    global: _,
                    previous,
                    retired,
                    library,
                    progress,
                    milestones,
                } => (
                    commands::WorkspaceView::Watch {
                        scope: workspace_scope(under, here)?,
                        previous,
                        show_retired: retired,
                        library,
                        progress,
                        milestones,
                    },
                    true,
                ),
                WorkspaceCmd::Retire {
                    project,
                    reason,
                    archive_unresolved,
                    dry_run,
                    json,
                } => (
                    commands::WorkspaceView::Retire {
                        project,
                        reason,
                        archive_unresolved,
                        dry_run,
                    },
                    json,
                ),
                WorkspaceCmd::Restore {
                    project,
                    reason,
                    json,
                } => (commands::WorkspaceView::Restore { project, reason }, json),
                WorkspaceCmd::Backlog {
                    since,
                    items,
                    active,
                    all,
                    under,
                    here,
                    global: _,
                    unreachable,
                    retired,
                    rank_by,
                    json,
                } => (
                    commands::WorkspaceView::Backlog {
                        since,
                        items,
                        active,
                        all,
                        scope: workspace_scope(under, here)?,
                        show_unreachable: unreachable,
                        show_retired: retired,
                        rank_by,
                    },
                    json,
                ),
            };
            let code = commands::workspace(&ctx, view, json)?;
            Ok(code)
        }
        Cmd::Restack { change, advise } => {
            let change = infer(change.as_deref())?;
            commands::restack(&ctx, &change, advise)?;
            Ok(0)
        }
        Cmd::Catchup {
            change,
            session,
            thread,
            with_delegates,
            journal,
            archived,
            startup,
            comparison,
            subject_only,
            item,
            assigned_to,
            workspace,
            here,
            transcript,
            tail,
            sessions,
            limit,
            all,
            json,
            target_harness,
        } => {
            if flag_change.is_some()
                && (journal.is_some()
                    || item.is_some()
                    || session.is_some()
                    || thread.is_some()
                    || workspace
                    || here
                    || assigned_to.is_some())
            {
                bail!(
                    "--change conflicts with --journal, --item, --session, --thread, \
                     --workspace, --here, and --assigned-to"
                );
            }
            if startup {
                context::startup::print(
                    &ctx,
                    role,
                    (change.as_deref(), flag_change.as_deref()),
                    journal
                        .as_deref()
                        .map(context::startup::Anchor::Artifact)
                        .or_else(|| item.as_deref().map(context::startup::Anchor::Item)),
                    subject_only,
                    json,
                    comparison,
                );
                Ok(0)
            } else if journal.is_some() {
                journal::catchup_view(&ctx, limit.unwrap_or(20), json, archived || all)
            } else if let Some(target_thread) = thread {
                commands::messaging::catchup_thread(&ctx, &target_thread, with_delegates, json)
            } else if let Some(target) = session {
                let target_session = (!target.is_empty()).then_some(target.as_str());
                commands::rescue(
                    &ctx,
                    None,
                    target_session,
                    target_harness.as_deref(),
                    None,
                    json,
                    false,
                    transcript,
                    tail,
                )
            } else if workspace || here {
                let scope = workspace_scope(None, here)?;
                let view = if all {
                    commands::WorkspaceView::Backlog {
                        since: None,
                        items: false,
                        active: false,
                        all: true,
                        scope,
                        show_unreachable: false,
                        show_retired: false,
                        rank_by: commands::RankBasis::Blocking,
                    }
                } else {
                    commands::WorkspaceView::Inbox { scope }
                };
                commands::workspace(&ctx, view, json)
            } else if transcript {
                let explicit = select(change)?;
                dispatch_rescue_subject(&ctx, explicit, false, true, tail, json, &artifact, &infer)
            } else if let Some(reference) = select(change)? {
                if reference.ends_with(".md") {
                    dispatch_rescue_subject(
                        &ctx,
                        Some(reference),
                        false,
                        false,
                        tail,
                        json,
                        &artifact,
                        &infer,
                    )
                } else {
                    context::catchup_change(&ctx, &reference, json || json_selected, None, None)?;
                    Ok(0)
                }
            } else {
                commands::catchup(&ctx, limit, sessions, all, assigned_to.as_deref(), json)
            }
        }
        Cmd::Fr { write } => journal::feature_request(&ctx, write),
        Cmd::Feedback(args) => commands::feedback::run(&ctx, args),
        Cmd::Progress(args) => commands::progress::run(&ctx, args),
        Cmd::Coordinate(args) => commands::coordinate::run(&ctx, args),
        Cmd::Milestone(args) => commands::milestone::run(&ctx, args),
        Cmd::Journal { cmd, global } => {
            journal::run(&ctx, cmd.expect("bare group returned earlier"), global)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_rescue_subject(
    ctx: &commands::Ctx,
    explicit: Option<String>,
    take: bool,
    transcript: bool,
    tail: usize,
    json: bool,
    artifact: &impl Fn(&commands::Ctx, Option<&str>) -> Result<Option<String>>,
    infer: &impl Fn(Option<&str>) -> Result<String>,
) -> Result<i32> {
    match artifact(ctx, explicit.as_deref())? {
        Some(file) => {
            if transcript {
                bail!(
                    "--transcript reads the session recorded against a change; \
                     an artifact's record of what happened is its checkpoints"
                );
            }
            journal::rescue_artifact(ctx, &file, json, take)
        }
        None => match explicit {
            Some(reference) => {
                let change = infer(Some(&reference))?;
                commands::rescue(
                    ctx,
                    Some(&change),
                    None,
                    None,
                    None,
                    json,
                    take,
                    transcript,
                    tail,
                )
            }
            None => match infer(None) {
                Ok(change) => commands::rescue(
                    ctx,
                    Some(&change),
                    None,
                    None,
                    None,
                    json,
                    take,
                    transcript,
                    tail,
                ),
                Err(infer_err) => {
                    if take {
                        return Err(infer_err);
                    }
                    commands::rescue(
                        ctx,
                        None,
                        None,
                        None,
                        Some(infer_err),
                        json,
                        false,
                        transcript,
                        tail,
                    )
                }
            },
        },
    }
}

pub(super) fn dispatch_export(ctx: &commands::Ctx, args: ExportCliArgs) -> Result<i32> {
    commands::export_bundle(
        ctx,
        &args.change,
        &args.output,
        args.since.as_deref(),
        args.objects_json.as_deref(),
        args.git_bundle.as_deref(),
        args.custody_dir.as_deref(),
        args.scope.into(),
        args.json,
    )?;
    Ok(0)
}

pub(super) fn dispatch_import(ctx: &commands::Ctx, args: ImportCliArgs) -> Result<i32> {
    commands::import_bundle(
        ctx,
        &args.input,
        args.dry_run,
        args.provenance_only,
        args.publisher.as_deref(),
        args.received_sha256.as_deref(),
        args.custody_dir.as_deref(),
        args.json,
    )
    .map(|result| result.exit_code)
}

pub(super) fn dispatch_accept(ctx: &commands::Ctx, args: AcceptCliArgs) -> Result<i32> {
    commands::accept(
        ctx,
        commands::AcceptArgs {
            input: args.input,
            branch: args.branch,
            publisher: args.publisher,
            received_sha256: args.received_sha256,
            worktree: args.worktree,
            key: args.key,
            contributors: args.contributors,
            solo: args.solo,
            dry_run: args.dry_run,
            json: args.json,
            custody_dir: args.custody_dir,
        },
    )
}

pub(super) fn dispatch_rewrite(ctx: &commands::Ctx, cmd: RewriteCmd) -> Result<i32> {
    match cmd {
        RewriteCmd::Sign {
            key,
            from,
            include_shared,
            dry_run,
            no_sign,
            retag,
        } => commands::rewrite_sign(
            ctx,
            commands::SignArgs {
                key,
                from,
                include_shared,
                dry_run,
                no_sign,
                retag,
            },
        ),
        RewriteCmd::Trailers {
            edits,
            drop,
            append,
            sync,
            from,
            include_shared,
            key,
            dry_run,
            no_sign,
            retag,
        } => commands::rewrite_trailers(
            ctx,
            commands::TrailerArgs {
                key,
                from,
                include_shared,
                edits,
                drop,
                append,
                sync,
                dry_run,
                no_sign,
                retag,
            },
        ),
    }
}

pub(super) fn dispatch_cost(ctx: &commands::Ctx, cmd: CostCmd) -> Result<i32> {
    match cmd {
        CostCmd::Show {
            targets,
            tag,
            footprint,
            since,
            until,
            all,
            by,
            allocate,
            idle,
            prices,
            detail,
            commit,
            json,
        } => match commit {
            Some(commit) => {
                commands::show_commit_cost(ctx, &commit, prices.as_deref(), json).map(|_| 0)
            }
            None => {
                let instant = |raw: Option<String>| {
                    raw.map(|raw| crate::journal::parse_since(&raw)).transpose()
                };
                let query = commands::CostQuery {
                    targets,
                    tags: tag,
                    footprint,
                    since: instant(since)?,
                    until: instant(until)?,
                    all,
                    by,
                    allocation: allocate
                        .as_deref()
                        .and_then(commands::CostAllocation::parse),
                    idle,
                    prices,
                };
                commands::show_cost(ctx, &query, json, detail).map(|_| 0)
            }
        },
        CostCmd::Evidence {
            targets,
            tag,
            footprint,
            since,
            until,
            all,
            output_dir,
        } => {
            let instant =
                |raw: Option<String>| raw.map(|raw| crate::journal::parse_since(&raw)).transpose();
            let query = commands::CostQuery {
                targets,
                tags: tag,
                footprint,
                since: instant(since)?,
                until: instant(until)?,
                all,
                ..commands::CostQuery::default()
            };
            commands::export_cost_evidence(ctx, &query, output_dir.as_deref()).map(|_| 0)
        }
        CostCmd::Note { target, all } => {
            commands::note_cost(ctx, target.as_deref(), all).map(|_| 0)
        }
        CostCmd::Retain { target } => commands::retain_cost(ctx, &target).map(|_| 0),
    }
}
