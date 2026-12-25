use super::*;
use crate::operation_println as println;

/// The review obligation an integration declares in place of a verdict
/// nobody recorded, as the caller spelled it.
pub struct DebtDeclaration {
    pub reason: String,
    pub kind: Option<DebtMissing>,
    pub read: super::super::audit::IneligibleInputs,
    pub importance: Option<DebtImportance>,
}

/// Everything an integration was asked for beyond which changes to land.
pub struct IntegrateArgs {
    pub provisional: bool,
    pub for_replica: Option<String>,
    pub for_forge: Option<String>,
    pub shape: Option<integration::Shape>,
    pub tags: Vec<String>,
    pub into: Option<String>,
    pub message: Option<String>,
    pub cleanup: Option<bool>,
    pub discard: Option<crate::style::Discard>,
    pub dry_run: bool,
    /// Print the dry run's plan as `arc-integration-plan` JSON.
    pub json: bool,
    /// A plan an earlier dry run printed, to compare the fresh decision with.
    pub expect_basis: Option<PathBuf>,
    pub debt: Option<DebtDeclaration>,
    /// Skip automatic contribution trailer stamping on this integration.
    pub no_trailers: bool,
}

pub fn integrate(ctx: &Ctx, references: &[String], args: IntegrateArgs) -> Result<i32> {
    if args.provisional {
        return super::super::provisional::integrate_provisionally(ctx, references, args);
    }
    let IntegrateArgs {
        provisional: _,
        for_replica: _,
        for_forge: _,
        shape,
        tags,
        into,
        message,
        cleanup,
        discard,
        dry_run,
        json,
        expect_basis,
        debt,
        no_trailers,
    } = args;
    if references.is_empty() && tags.is_empty() {
        bail!("provide a change or at least one --tag");
    }
    if !references.is_empty() && !tags.is_empty() {
        bail!("provide a change or --tag, not both");
    }
    if references.len() != 1 {
        if into.is_some() {
            bail!("--into is only valid when integrating one change");
        }
        if message.is_some() {
            bail!("--message is only valid when integrating one change");
        }
        if debt.is_some() {
            bail!(
                "--debt is only valid when integrating one change: a debt reason binds to \
                 one change's patchset, and a queue is for changes that are already green or \
                 already carry their verdict"
            );
        }
        if json {
            bail!("--json is only valid when integrating one change: a plan describes one merge");
        }
        if expect_basis.is_some() {
            bail!(
                "--expect-basis is only valid when integrating one change: a basis describes \
                 one change's merge"
            );
        }
    }
    let integrate_origin_ns = crate::verification_timing::monotonic_ns();
    let expect_basis = expect_basis
        .map(|path| read_expected_basis(&path))
        .transpose()?;
    let authority_store = ctx.store()?;
    let auth_lock_start = crate::verification_timing::monotonic_ns();
    let _authority_lock = crate::replica::lock(&authority_store)?;
    let auth_lock_end = crate::verification_timing::monotonic_ns();
    if let Some(refusal) = crate::replica::integration_refusal(&authority_store)? {
        eprintln!("Cannot integrate: {refusal}");
        return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
    }
    match (references, tags.is_empty()) {
        ([reference], true) => {
            let mut stage_recorder =
                crate::verification_timing::LandingStageRecorder::with_origin(integrate_origin_ns);
            stage_recorder.record_lock_interval(auth_lock_start, auth_lock_end);
            let store = ctx.store()?;
            let (_, state) = ctx.load_state(&store, reference)?;
            let target = into.as_deref().unwrap_or(&state.target_branch);
            let style = crate::style::resolved_style(
                &ctx.cwd,
                target,
                crate::style::StyleFlags {
                    shape,
                    cleanup,
                    discard,
                    ..Default::default()
                },
            )?;
            let flags = crate::style::StyleFlags {
                shape,
                cleanup,
                discard,
                ..Default::default()
            };
            let shape = style.shape();
            let cleanup = CleanupStyle::from(&style);
            if shape == integration::Shape::FfOnly && message.is_some() {
                bail!("--message names a merge commit; select --shape no-ff");
            }
            integrate_one(
                ctx,
                state,
                into,
                message,
                cleanup,
                ClosedBehavior::Refuse,
                SingleOptions {
                    shape,
                    style_flags: flags,
                    dry_run,
                    json,
                    expect_basis,
                    cleanup_checkout: None,
                    debt,
                    no_trailers,
                    stage_recorder: Some(stage_recorder),
                },
            )
        }
        (many, tags_empty) => {
            if many.is_empty() && tags_empty {
                bail!("provide a change or at least one --tag");
            }
            if !many.is_empty() && !tags_empty {
                bail!("provide a change or --tag, not both");
            }
            // A queue lands several merges, and each is its own commit into
            // its own recorded target. One message cannot name them all, and
            // one destination would silently retarget members whose target is
            // not the one named.
            if into.is_some() {
                bail!("--into is only valid when integrating one change");
            }
            if message.is_some() {
                bail!("--message is only valid when integrating one change");
            }
            // A debt is a judgment about one patchset: what review it owes,
            // and why that review could not run. One reason spread over every
            // member records an obligation that binds to nothing in
            // particular, which is the opposite of what the obligation is for.
            if debt.is_some() {
                bail!(
                    "--debt is only valid when integrating one change: a debt reason binds to \
                     one change's patchset, and a queue is for changes that are already green \
                     or already carry their verdict"
                );
            }
            let selection = if many.is_empty() {
                QueueSelection::Tagged(normalize_tags(tags)?)
            } else {
                QueueSelection::Named(many.to_vec())
            };
            integrate_queue(
                ctx,
                selection,
                cleanup,
                discard,
                dry_run,
                shape,
                no_trailers,
            )
        }
    }
}

/// How a queued run names the changes it will attempt.
pub(super) enum QueueSelection {
    Named(Vec<String>),
    Tagged(Vec<String>),
}

/// What one queued change's turn produced, in the terms the summary reports.
pub(super) enum QueueStep {
    Landed(String),
    Planned(String),
    Skipped(String),
    Stopped { code: i32, reason: String },
}

/// Integrate in dependency order, stopping at the first member that needs
/// intervention. Fast-forward queues refuse divergence before any replay or
/// gate run; merge queues can replay conflicted branches. Each integration
/// uses the same target and change locks as a single-change invocation.
pub(super) fn integrate_queue(
    ctx: &Ctx,
    selection: QueueSelection,
    cleanup: Option<bool>,
    discard: Option<crate::style::Discard>,
    dry_run: bool,
    shape: Option<integration::Shape>,
    no_trailers: bool,
) -> Result<i32> {
    let queue_ctx = ctx.with_cwd(gitio::primary_worktree(&ctx.cwd)?);
    let store = queue_ctx.store()?;
    let selected = match &selection {
        QueueSelection::Tagged(tags) => {
            let selected = queue_ctx
                .load_all_states(&store)?
                .into_iter()
                .filter(|(_, state)| tags.iter().all(|tag| state.tags.contains(tag)))
                .collect::<BTreeMap<_, _>>();
            if selected.is_empty() {
                bail!("no changes match tags {}", tags.join(", "));
            }
            selected
        }
        QueueSelection::Named(references) => {
            let mut selected = BTreeMap::new();
            for reference in references {
                let change_id = store.resolve_change(reference)?;
                // Two spellings of one change would make the queue attempt it
                // twice, and the second attempt would find it closed by the
                // first — a confusing way to say the request was malformed.
                if selected.contains_key(&change_id) {
                    bail!("{change_id} is named more than once in one queue");
                }
                let state = store.state(&change_id)?;
                selected.insert(change_id, state);
            }
            selected
        }
    };
    let order = dependency_order(&selected)?;

    println!("queue: {} changes in dependency order", order.len());
    let mut steps: Vec<(String, QueueStep)> = Vec::new();
    let mut stop_code = 0;
    let mut projected_targets = BTreeMap::new();
    let mut unresolved_targets = std::collections::BTreeSet::new();
    let mut projected_closures = std::collections::BTreeSet::new();
    let mut remaining = order.iter();
    for change_id in remaining.by_ref() {
        println!();
        let state = store.state(change_id)?;
        if state.is_closed() {
            if dry_run {
                println!(
                    "dry-run: would skip {change_id} ({})",
                    change_status(&state)
                );
            } else {
                println!("{change_id}: {}", change_status(&state));
            }
            steps.push((
                change_id.clone(),
                QueueStep::Skipped(change_status(&state).to_string()),
            ));
            continue;
        }
        let result = if dry_run {
            queue_dry_run(
                &queue_ctx,
                &store,
                change_id,
                crate::style::StyleFlags {
                    shape,
                    cleanup,
                    discard,
                    ..Default::default()
                },
                no_trailers,
                &mut projected_targets,
                &mut unresolved_targets,
                &mut projected_closures,
            )
        } else {
            queue_step(
                &queue_ctx,
                change_id,
                crate::style::StyleFlags {
                    shape,
                    cleanup,
                    discard,
                    ..Default::default()
                },
                no_trailers,
                &ctx.cwd,
            )
        };
        let step = result.unwrap_or_else(|error| QueueStep::Stopped {
            code: 1,
            reason: format!("{error:#}"),
        });
        let stopped = matches!(step, QueueStep::Stopped { .. });
        if let QueueStep::Stopped { code, .. } = &step {
            stop_code = *code;
        }
        steps.push((change_id.clone(), step));
        if stopped {
            break;
        }
    }
    let not_attempted = remaining.cloned().collect::<Vec<_>>();

    println!();
    println!("queue summary:");
    for (change_id, step) in &steps {
        match step {
            QueueStep::Landed(merged) => println!("  landed: {change_id} at {merged}"),
            QueueStep::Planned(target) => {
                println!("  would land: {change_id} into {target} (conditional)")
            }
            QueueStep::Skipped(reason) => println!("  skipped: {change_id} — {reason}"),
            QueueStep::Stopped { reason, .. } => println!("  stopped: {change_id} — {reason}"),
        }
    }
    for change_id in &not_attempted {
        println!("  not attempted: {change_id}");
    }
    Ok(stop_code)
}

/// One change's turn in the queue.
pub(super) fn queue_budget_stop(st: &ChangeState, report: &StatusReport) -> Option<QueueStep> {
    if report.budget_errors.is_empty()
        && !report.gates.iter().any(|g| {
            g.result == VerifyResult::Pass.as_str()
                && !g.green_at_head
                && !g.budget.accepted()
                && g.evidence_event_id.is_some()
        })
    {
        return None;
    }
    eprint!("{}", render::blocker_explanation(st, report));
    Some(QueueStep::Stopped {
        code: 5,
        reason: "budget refusal; inspect declarations or rerun explicitly after fixing the cost"
            .into(),
    })
}

pub(super) fn queue_step(
    ctx: &Ctx,
    change_id: &str,
    flags: crate::style::StyleFlags,
    no_trailers: bool,
    cleanup_checkout: &Path,
) -> Result<QueueStep> {
    let mut stage_recorder = crate::verification_timing::LandingStageRecorder::new();
    // Preparation and landing read append policy from the same checkout,
    // freshly for each member so earlier landings govern later writes.
    let store = ctx.store()?;
    let st = store.state(change_id)?;
    if st.is_closed() {
        println!("{change_id}: {}", change_status(&st));
        return Ok(QueueStep::Skipped(change_status(&st).to_string()));
    }
    let target_head = match gitio::branch_head(&ctx.cwd, &st.target_branch) {
        Ok(head) => head,
        Err(error) => {
            return Ok(QueueStep::Stopped {
                code: status::Blocker::TargetUnreadable.exit_code(),
                reason: format!("target branch unreadable: {error}"),
            })
        }
    };
    ctx.ensure_declared_actor(&store)?;
    ctx.ensure_target_declares_actor(&st)?;
    let policy = crate::policy::load_at(&ctx.cwd, &target_head)?;
    let style = crate::style::resolved_style_with_policy(&policy, flags.clone())?;
    integration_history_with_policy(ctx, &st, &target_head, &policy)?;
    if let (Some(contribution), Some(patchset)) = (&policy.contribution, st.latest_patchset()) {
        contribution_shape(ctx, &st.target_branch, &patchset.head, contribution.history)?;
    }
    let shape = style.shape();
    let cleanup = CleanupStyle::from(&style);
    println!("{change_id}: integrating into {}", st.target_branch);

    if shape == integration::Shape::FfOnly && ff_diverged(ctx, &st, &st.target_branch)? {
        return Ok(QueueStep::Stopped {
            code: refuse_divergence(&st, &st.target_branch, &st.target_branch),
            reason: "target diverged; rebase and fresh review or declared debt required".into(),
        });
    }
    let mut report = ctx.report_evaluating_integration(&store, &st, &st.target_branch, shape)?;
    if let Some(blocker) = report.blockers().iter().find(|blocker| {
        !matches!(
            blocker,
            status::Blocker::NeedsRebase
                | status::Blocker::GatesNotGreen
                | status::Blocker::MergedTreeUnevaluated
        )
    }) {
        eprint!("{}", render::blocker_explanation(&st, &report));
        return Ok(QueueStep::Stopped {
            code: blocker.exit_code(),
            reason: blocker.as_str().into(),
        });
    }
    if let Some(stop) = queue_budget_stop(&st, &report) {
        return Ok(stop);
    }
    if shape == integration::Shape::NoFf && report.needs_rebase {
        let code = rebase(ctx, change_id, RebaseOptions::default())?;
        if code != 0 {
            return Ok(QueueStep::Stopped {
                code,
                reason: format!("replaying onto {} needs a person", st.target_branch),
            });
        }
        let st = store.state(change_id)?;
        report = ctx.report_evaluating_integration(&store, &st, &st.target_branch, shape)?;
    }

    // Only where nothing has answered for the content that would ship: a
    // fully green change owes no run, and recording one would be evidence
    // about a question already settled.
    if report.blockers().iter().any(|blocker| {
        matches!(
            blocker,
            status::Blocker::GatesNotGreen | status::Blocker::MergedTreeUnevaluated
        )
    }) {
        let st = store.state(change_id)?;
        let target = st.target_branch.clone();
        let mut verification =
            crate::verification_timing::VerificationStageCollector::new(stage_recorder.origin_ns());
        verification.begin();
        let code = verify_against(
            ctx,
            &store,
            change_id,
            &st,
            &target,
            None,
            true,
            GateEvent::Integration,
            Some(&mut verification),
            crate::exclusive::Role::Landing,
        )?;
        verification.end();
        stage_recorder.set_verification(verification.finish_verification());
        stage_recorder.extend_hook_intervals(verification.hook_intervals());
        let st = store.state(change_id)?;
        report = ctx.report_evaluating_integration(&store, &st, &st.target_branch, shape)?;
        if code != 0 {
            let failed = report
                .gates
                .iter()
                .filter(|gate| !gate.green_at_head)
                .map(|gate| gate.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(QueueStep::Stopped {
                code: status::Blocker::GatesNotGreen.exit_code(),
                reason: format!("gate {failed} is not green at the merged tree"),
            });
        }
    }

    let st = store.state(change_id)?;
    if !report.integrate_ready() {
        eprint!("{}", render::blocker_explanation(&st, &report));
        return Ok(QueueStep::Stopped {
            code: status::check_exit_code(&report),
            reason: report.ready_reason.clone(),
        });
    }

    let code = integrate_one(
        ctx,
        st,
        None,
        None,
        cleanup,
        ClosedBehavior::SkipTagged,
        SingleOptions {
            shape,
            style_flags: flags,
            cleanup_checkout: Some(cleanup_checkout.to_path_buf()),
            no_trailers,
            stage_recorder: Some(stage_recorder),
            ..SingleOptions::default()
        },
    )?;
    if code != 0 {
        return Ok(QueueStep::Stopped {
            code,
            reason: "integration refused".into(),
        });
    }
    // A change can close between this turn's readiness read and the target
    // lock the merge waits on, and the guarded path reports that as a skip
    // rather than an error. The closure it left says which happened.
    let closed = store.state(change_id)?;
    match closed
        .closure
        .as_ref()
        .and_then(|c| c.integrated_commit.as_deref())
    {
        Some(merged) => Ok(QueueStep::Landed(merged.to_string())),
        None => Ok(QueueStep::Skipped(change_status(&closed).to_string())),
    }
}

/// What the queue would do to one change, reading only what is already
/// recorded. Nothing is replayed, run, merged, or written.
#[allow(clippy::too_many_arguments)]
pub(super) fn queue_dry_run(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    flags: crate::style::StyleFlags,
    no_trailers: bool,
    projected_targets: &mut BTreeMap<String, String>,
    unresolved_targets: &mut std::collections::BTreeSet<String>,
    projected_closures: &mut std::collections::BTreeSet<String>,
) -> Result<QueueStep> {
    let mut st = store.state(change_id)?;
    if st.is_closed() {
        println!("dry-run: would skip {change_id} ({})", change_status(&st));
        return Ok(QueueStep::Skipped(change_status(&st).to_string()));
    }
    let states = store.readable_states()?;
    st.blocked_by.retain(|id| {
        !super::super::dependency_integrated_with_projection(id, &states, projected_closures)
    });
    if unresolved_targets.contains(&st.target_branch) {
        let report = ctx.report_for_queue(store, &st, None)?;
        if let Some(blocker) = report.blockers().iter().find(|blocker| {
            matches!(
                blocker,
                status::Blocker::Closed
                    | status::Blocker::BranchMissing
                    | status::Blocker::ForkBranch
                    | status::Blocker::Iterating
                    | status::Blocker::BlockedByChanges
                    | status::Blocker::BlockingFindings
                    | status::Blocker::HoldActive
                    | status::Blocker::NoValidApproval
                    | status::Blocker::AcceptanceProbesNotGreen
                    | status::Blocker::SiblingsUnchanged
                    | status::Blocker::SiblingsExcluded
                    | status::Blocker::ItemsUnproved
            )
        }) {
            eprint!("{}", render::blocker_explanation(&st, &report));
            if *blocker == status::Blocker::NoValidApproval {
                if let Some(verdict) = &report.verdict {
                    eprintln!(
                        "recorded review verdict: {}",
                        serde_json::to_string(&verdict.verdict)?
                    );
                }
            }
            return Ok(QueueStep::Stopped {
                code: blocker.exit_code(),
                reason: blocker.as_str().into(),
            });
        }
        if let Some(stop) = queue_budget_stop(&st, &report) {
            return Ok(stop);
        }
        println!("dry-run: would integrate {change_id} into {}; destination ancestry, merged policy, style, history and authorization are conditional on earlier merges", st.target_branch);
        projected_closures.insert(change_id.to_string());
        return Ok(QueueStep::Planned(st.target_branch));
    }
    let actual = match gitio::branch_head(&ctx.cwd, &st.target_branch) {
        Ok(head) => head,
        Err(error) => {
            return Ok(QueueStep::Stopped {
                code: status::Blocker::TargetUnreadable.exit_code(),
                reason: format!("target branch unreadable: {error}"),
            })
        }
    };
    let revision = projected_targets.get(&st.target_branch).unwrap_or(&actual);
    let target = revision.as_str();
    let policy = crate::policy::load_at(&ctx.cwd, target)?;
    let style = crate::style::resolved_style_with_policy(&policy, flags)?;
    let shape = style.shape();
    integration_history_with_policy(ctx, &st, target, &policy)?;
    // Topology and constraints follow the projected destination; review,
    // findings, holds and iteration remain facts of the observed ledger.
    let report = ctx.report_for_queue(store, &st, Some(target))?;
    let auto_trailers = !no_trailers && policy.trailers.auto && policy.contribution.is_none();
    advise_role_trailers(&report, auto_trailers);
    let mut advancing = None;
    let mut conflicts = report.needs_rebase;
    let mut unresolved = true;
    let mut contained = false;
    let mut merge_tree = None;
    if report.state == "open"
        && !st.iterating
        && report.fork.is_none()
        && policy.contribution.is_none()
    {
        if let Some(patchset) = st.latest_patchset() {
            let (ancestor, already_contained) =
                integration::ancestry(&ctx.cwd, revision, &patchset.head)?;
            contained = already_contained;
            if shape == integration::Shape::FfOnly && !integration::ff_eligible(ancestor, contained)
            {
                return Ok(QueueStep::Stopped {
                    code: refuse_divergence(&st, &st.target_branch, &st.target_branch),
                    reason: "target diverged; rebase and fresh review or declared debt required"
                        .into(),
                });
            }
            let outcome = gitio::merge_outcome(&ctx.cwd, revision, &patchset.head)?;
            conflicts = outcome.conflicts;
            merge_tree = outcome.tree;
            unresolved = conflicts || (!contained && !ancestor);
            if !contained && (shape == integration::Shape::FfOnly || ancestor && !conflicts) {
                advancing = Some(patchset.head.clone());
            }
        }
    }
    let known = report
        .blockers()
        .iter()
        .copied()
        .filter(|blocker| {
            !matches!(
                blocker,
                status::Blocker::NeedsRebase
                    | status::Blocker::GatesNotGreen
                    | status::Blocker::MergedTreeUnevaluated
            )
        })
        .collect::<Vec<_>>();
    if let Some(blocker) = known.first() {
        eprint!("{}", render::blocker_explanation(&st, &report));
        return Ok(QueueStep::Stopped {
            code: blocker.exit_code(),
            reason: blocker.as_str().into(),
        });
    }
    if let Some(stop) = queue_budget_stop(&st, &report) {
        return Ok(stop);
    }
    if auto_trailers && !contained {
        if let Some(patchset) = st.latest_patchset() {
            let st_with_ctx = state_with_review_context(ctx, &st)?;
            if shape == integration::Shape::FfOnly {
                let preview = super::super::rewrite::preview_range_trailers(
                    &ctx.cwd,
                    &st_with_ctx,
                    &policy,
                    &report.danger,
                    target,
                    &patchset.head,
                )?;
                if !preview.commits.is_empty() {
                    let targets = targets_for_branch(
                        store,
                        &st.branch,
                        &st.target_branch,
                        &st.target_branch,
                    )?;
                    super::super::rewrite::check_integrate_shared_safety(
                        &ctx.cwd,
                        store,
                        &st_with_ctx,
                        &targets,
                        &preview.commits,
                    )?;
                    println!(
                        "dry-run: would auto-stamp trailers on {} for {change_id}: {}",
                        if preview.commits.len() == 1 {
                            "1 commit".to_string()
                        } else {
                            format!("{} commits", preview.commits.len())
                        },
                        preview.trailers.join("; ")
                    );
                    // Stamping produces a new commit SHA that dry-run does not
                    // write, so later members targeting this branch are conditional.
                    advancing = None;
                    unresolved = true;
                }
            } else {
                let base_msg = format!("merge({}): {}", st.slug, st.title);
                let (_, planned) = plan_merge_commit_trailers(
                    &ctx.cwd,
                    &st_with_ctx,
                    &policy,
                    &report.danger,
                    &patchset.head,
                    merge_tree.as_deref(),
                    &base_msg,
                )?;
                if let Some(planned) = planned {
                    println!(
                        "dry-run: would append trailers to merge commit for {change_id}: {}",
                        planned.trailers.join("; ")
                    );
                }
            }
        }
    }
    if shape == integration::Shape::NoFf && conflicts {
        println!(
            "dry-run: would replay {change_id} onto {} first; fresh review or debt is conditional",
            st.target_branch
        );
    }
    for gate in report.gates.iter().filter(|gate| {
        !gate.green_at_head
            || advancing.is_some() && projected_targets.contains_key(&st.target_branch)
    }) {
        println!(
            "dry-run: would run gate {} for {change_id}; landing is conditional on success",
            gate.name
        );
    }
    println!("dry-run: would integrate {change_id} into {}; conditional on fresh checkout guards, authorization and required gates", st.target_branch);
    if style.cleanup() {
        println!("dry-run: would clean up {change_id} with integration.discard = {}; checkout ownership and local content checks apply", style.discard().as_str());
    }
    if let Some(head) = advancing {
        projected_targets.insert(st.target_branch.clone(), head);
    }
    if unresolved {
        unresolved_targets.insert(st.target_branch.clone());
        println!("dry-run: subsequent members of {} have conditional destination ancestry and merged policy", st.target_branch);
    }
    projected_closures.insert(change_id.to_string());
    Ok(QueueStep::Planned(st.target_branch))
}

/// What one integration was asked for beyond the merge itself.
#[derive(Default)]
pub(super) struct SingleOptions {
    cleanup_checkout: Option<PathBuf>,
    debt: Option<DebtDeclaration>,
    shape: integration::Shape,
    style_flags: crate::style::StyleFlags,
    dry_run: bool,
    json: bool,
    /// The plan an earlier dry run printed. It never changes the decision;
    /// what moved since is named beside it.
    expect_basis: Option<IntegrationPlan>,
    no_trailers: bool,
    stage_recorder: Option<crate::verification_timing::LandingStageRecorder>,
}

/// Cleanup uses the style selected before the change is merged.
pub(in crate::commands) struct CleanupStyle {
    pub(in crate::commands) enabled: bool,
    pub(in crate::commands) discard: crate::style::Discard,
    pub(in crate::commands) disposable: Vec<crate::artifacts::Rule>,
}

pub(in crate::commands) fn cleanup_landed_member(
    ctx: &Ctx,
    st: &ChangeState,
    target: &Path,
    checkout: &Path,
    style: &CleanupStyle,
) {
    if let Err(error) = cleanup::cleanup_integrated_change(ctx, st, target, checkout, style) {
        eprintln!(
            "warning: integration recorded; cleanup for branch {} failed: {error:#}",
            st.branch
        );
        println!("kept branch {}: cleanup could not complete", st.branch);
    }
}

impl From<&crate::style::Style> for CleanupStyle {
    fn from(style: &crate::style::Style) -> Self {
        Self {
            enabled: style.cleanup(),
            discard: style.discard(),
            disposable: style.disposable(),
        }
    }
}

/// The resolved behavior and the flags whose precedence each reading preserves.
pub(super) struct IntegrationStyle {
    shape: integration::Shape,
    cleanup: CleanupStyle,
    flags: crate::style::StyleFlags,
}

impl IntegrationStyle {
    fn validate(&self, policy: &crate::policy::PolicyFile) -> Result<()> {
        let style = crate::style::resolved_style_with_policy(policy, self.flags.clone())
            .map_err(|_| Refusal::ConfigurationMoved.into_error())?;
        if style.shape() != self.shape || style.cleanup() != self.cleanup.enabled {
            return Err(Refusal::ConfigurationMoved.into_error());
        }
        Ok(())
    }
}

/// Read a plan `arc land --dry-run --json` printed.
pub(super) fn read_expected_basis(path: &Path) -> Result<IntegrationPlan> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read expected basis {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("expected basis {} is not JSON", path.display()))?;
    let schema = value.get("schema").and_then(|schema| schema.as_str());
    if schema != Some(integration::PLAN_SCHEMA) {
        bail!(
            "expected basis {} has schema {}, not {}; produce it with \
             `arc land <change> --dry-run --json`",
            path.display(),
            schema.unwrap_or("(none)"),
            integration::PLAN_SCHEMA
        );
    }
    serde_json::from_value(value)
        .with_context(|| format!("expected basis {} is malformed", path.display()))
}

#[derive(Clone, Copy)]
pub(super) enum ClosedBehavior {
    Refuse,
    SkipTagged,
}

/// Resolve the checkout the merge into `target` runs in.
///
/// A worktree holding the target is authoritative. When none does, arc still
/// merges in place in a non-symlink worktree it created whose owner marker
/// still matches, in a non-symlink slot checkout currently leased by this
/// change from a pool owned by this repository, or in the primary checkout
/// that `begin --no-worktree` moved onto the change's branch (or, in a bare
/// repository, an explicit bare checkout not created by arc): the change's
/// recorded worktree is the worktree holding the change branch, so checking
/// the target out there puts the checkout onto the target branch safely. A
/// linked worktree arc did not create, or one whose owner marker is absent or
/// mismatched, is never taken over and refuses, naming the missing target
/// checkout.
pub(in crate::commands) fn target_checkout(
    ctx: &Ctx,
    st: &ChangeState,
    target: &str,
) -> Result<TargetCheckout> {
    if let Some(path) = gitio::worktree_for_branch(&ctx.cwd, target)? {
        return Ok(TargetCheckout {
            path,
            switch_from: None,
        });
    }
    let recorded = st.worktree.as_deref().map(PathBuf::from);
    let in_place_eligible = if gitio::is_bare_common_repo(&ctx.cwd) {
        !st.worktree_created
            && recorded
                .as_deref()
                .is_some_and(|path| gitio::explicit_bare_checkout(path).is_some())
    } else {
        recorded.as_deref().is_some_and(|path| {
            let not_symlink =
                !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
            let owned_arc_worktree = st.worktree_created
                && not_symlink
                && gitio::worktree_owner_matches(
                    path,
                    &st.change_id,
                    st.worktree_owner_token.as_deref(),
                );
            let owned_slot = st.slot.as_ref().is_some_and(|slot| {
                crate::slots::owns_leased_checkout(&ctx.cwd, slot, &st.change_id, path)
            });
            owned_arc_worktree
                || owned_slot
                || gitio::primary_worktree(&ctx.cwd).is_ok_and(|primary| same_path(&primary, path))
        })
    };
    let holds_change = match recorded.as_deref() {
        Some(path) if in_place_eligible => gitio::worktree_for_branch(&ctx.cwd, &st.branch)?
            .is_some_and(|holding| same_path(&holding, path)),
        _ => false,
    };
    match (recorded, holds_change) {
        (Some(path), true) => Ok(TargetCheckout {
            path,
            switch_from: Some(st.branch.clone()),
        }),
        _ if gitio::is_bare_common_repo(&ctx.cwd) => {
            let common = gitio::common_dir(&ctx.cwd)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| "<bare-git-dir>".to_string());
            let target_before = gitio::branch_head(&ctx.cwd, target)
                .unwrap_or_else(|_| "<target-before>".to_string());
            bail!(
                "no worktree has {target:?} checked out in bare repository {common}; \
                 either supply its explicit bare checkout with \
                 `GIT_DIR={common} GIT_WORK_TREE=<work-tree> arc land {}` (when {target:?} is HEAD with no tracked modifications), \
                 check {target:?} out in a worktree first, \
                 or integrate manually and record closure with \
                 `arc close {} --assert-integrated <commit> --target-before {target_before}`",
                st.change_id,
                st.change_id,
            )
        }
        _ => bail!("no worktree has {target:?} checked out; check it out first"),
    }
}

/// Whether two paths name the same directory, comparing what the filesystem
/// resolves them to when both exist.
pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Refuse when the checkout a merge or a promotion writes into carries
/// tracked modifications. Writing beside uncommitted work leaves a tree
/// nobody can name afterwards.
pub(in crate::commands) fn checkout_tracked_dirt(checkout: &Path) -> Result<()> {
    integration::guard_tracked_dirt(checkout, gitio::dirt(checkout)?.tracked)
        .map_err(Refusal::into_error)
}

/// Refuse when a merge or a promotion would write over a path the checkout
/// holds untracked or ignored, and report the paths it leaves untouched.
pub(in crate::commands) fn checkout_writes(
    checkout: &TargetCheckout,
    target_head: &str,
    merged_tree: Option<&str>,
) -> Result<()> {
    let collisions = write_collisions(checkout, target_head, merged_tree)?;
    integration::guard_writes(&checkout.path, collisions).map_err(Refusal::into_error)?;
    report_untouched(checkout, &gitio::untracked_and_ignored(&checkout.path)?);
    Ok(())
}

/// The untracked or ignored paths of a checkout that a merge, or a promotion
/// to `merged_tree`, would write.
///
/// A merge computes its result from the tree it produces, so the paths it
/// writes are exactly those added or changed between the target head and that
/// tree, together with the parent directories they need. A checkout that must
/// first be moved onto the target writes the paths that differ between the
/// branch it holds and the target, so those are checked too: an ignored path
/// there loses its bytes to the switch, and a switch that fails after the
/// merge has begun leaves a state nobody asked for. Each candidate is checked
/// against the checkout itself, which covers ignored paths Git would overwrite
/// without saying so and bounds the work by the size of the change rather than
/// the size of the checkout.
pub(super) fn write_collisions(
    checkout: &TargetCheckout,
    target_head: &str,
    merged_tree: Option<&str>,
) -> Result<Vec<String>> {
    let mut files = Vec::new();
    let mut parents = Vec::new();
    let mut collect = |writes: gitio::WriteSet| {
        files.extend(writes.files);
        parents.extend(writes.parents);
    };
    if let Some(branch) = &checkout.switch_from {
        let from = gitio::branch_head(&checkout.path, branch)?;
        collect(gitio::write_set(&checkout.path, &from, target_head)?);
    }
    if let Some(tree) = merged_tree {
        collect(gitio::write_set(&checkout.path, target_head, tree)?);
    }
    files.sort();
    files.dedup();
    parents.sort();
    parents.dedup();
    let writes = gitio::WriteSet { files, parents };
    gitio::write_overlap(&checkout.path, &writes)
}

/// Say which untracked or ignored paths the update leaves where they are.
pub(super) fn report_untouched(checkout: &TargetCheckout, left: &[String]) {
    if !left.is_empty() {
        println!(
            "worktree {}: leaving {} untracked or ignored {} the update does not write: {}",
            checkout.path.display(),
            left.len(),
            if left.len() == 1 { "path" } else { "paths" },
            name_first_few(left, 3)
        );
    }
}

/// Name up to `limit` paths and count the rest, so a report stays one line
/// however much a checkout holds.
pub(super) fn name_first_few(paths: &[String], limit: usize) -> String {
    let mut named = paths
        .iter()
        .take(limit)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > limit {
        named.push_str(&format!(", and {} more", paths.len() - limit));
    }
    named
}

/// Integrate one already-selected change, starting from the state its caller
/// read before taking any lock. Tagged integration reuses this guarded path
/// for every open member so each merge gets the normal target, approval,
/// gate, and dependency checks.
#[allow(clippy::too_many_arguments)]
pub(super) fn integrate_one(
    ctx: &Ctx,
    initial: ChangeState,
    into: Option<String>,
    message: Option<String>,
    cleanup: CleanupStyle,
    closed_behavior: ClosedBehavior,
    options: SingleOptions,
) -> Result<i32> {
    let mut debt_receipt: Option<super::super::audit::DebtReceipt> = None;
    let result = (|| -> Result<i32> {
        let started_at = chrono::Utc::now();
        let SingleOptions {
            cleanup_checkout,
            debt,
            shape,
            style_flags,
            dry_run,
            json,
            mut expect_basis,
            no_trailers,
            stage_recorder,
        } = options;
        let mut stage_recorder =
            stage_recorder.unwrap_or_else(crate::verification_timing::LandingStageRecorder::new);
        let store = ctx.store()?;
        let change_id = initial.change_id.clone();
        if let Some(expected) = &expect_basis {
            if expected.change_id != change_id {
                bail!(
                    "the expected basis describes {}, not {change_id}",
                    expected.change_id
                );
            }
        }
        if initial.iterating && debt.is_none() {
            eprintln!(
                "change declares it is iterating; clear it with arc iterating {} --off",
                initial.change_id
            );
            return Ok(status::Blocker::Iterating.exit_code());
        }
        let target = into.unwrap_or_else(|| initial.target_branch.clone());
        let selection = IntegrationStyle {
            shape,
            cleanup,
            flags: style_flags,
        };
        if dry_run {
            integration_history(ctx, &initial, &target)?;
            // A dry run promises to write nothing, so there is no record for the
            // policy to be about.
            if json {
                return integrate_dry_run_json(
                    ctx,
                    &store,
                    &initial,
                    &target,
                    message.as_deref(),
                    &selection,
                    debt.as_ref(),
                    no_trailers,
                );
            }
            return integrate_dry_run(
                ctx,
                &store,
                &initial,
                &target,
                message.as_deref(),
                &selection,
                debt.as_ref(),
                no_trailers,
            );
        }
        // The same store the merge's closure event will be appended to, so the
        // merge and the record are judged by one reading of the policy.
        ctx.ensure_declared_actor(&store)?;
        let mut selected = initial.clone();
        selected.target_branch = target.clone();
        ctx.ensure_target_declares_actor(&selected)?;
        // Cross-change order is always target, then graph, then change. This
        // serializes the target worktree, and holds the must-land-together
        // frontier still from the readiness reading through the closure, without
        // allowing an integration/metadata lock cycle.
        let target_lock = stage_recorder.time_lock(|| store.lock_target(&target))?;
        let graph = stage_recorder.time_lock(|| store.lock_graph())?;
        let transition = stage_recorder.time_lock(|| store.lock_transition(&change_id))?;
        let mut st = store.state(&change_id)?;
        let recorded_target = st.target_branch.clone();
        st.target_branch = target.clone();
        if st.is_closed() && matches!(closed_behavior, ClosedBehavior::SkipTagged) {
            println!("{}: {}", st.change_id, change_status(&st));
            return Ok(0);
        }
        let Ok(target_head) = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target)) else {
            let report = ctx.report_for_integration(&store, &st, &target, shape)?;
            eprint!("{}", render::blocker_explanation(&st, &report));
            return Ok(status::check_exit_code(&report));
        };
        let policy = crate::policy::load_at(&ctx.cwd, &target_head)?;
        ensure_destination_actor(ctx, &policy)?;
        selection.validate(&policy)?;
        integration_history_with_policy(ctx, &st, &target_head, &policy)?;
        if shape == integration::Shape::FfOnly && ff_diverged(ctx, &st, &target)? {
            let code = refuse_divergence(&st, &target, &recorded_target);
            if let Some(prior) = &expect_basis {
                if let Ok(report) = ctx.report_for_integration(&store, &st, &target, shape) {
                    let outcome = integration::decide(
                        integration_facts(ctx, &store, &st, &report, &target, &selection, false),
                        Some(prior),
                    );
                    if let Some(moved) = integration::describe_moved(&outcome.moved) {
                        eprintln!("{moved}");
                    }
                }
            }
            return Ok(code);
        }
        let mut pending_final_round_importance: Option<DebtImportance> = None;
        if super::super::fork::fork_slug_for_branch(&ctx.cwd, &st.branch)?.is_none() {
            if let Some(debt) = debt {
                let final_round = st.latest_verdict().is_some_and(|verdict| {
                    verdict.verdict == crate::model::Verdict::ChangesRequested
                }) && ctx
                    .report_for_integration(&store, &st, &target, shape)?
                    .reviewed_with_findings
                    .is_some();
                if final_round {
                    pending_final_round_importance = debt.importance;
                } else {
                    let receipt = super::super::audit::declare_debt_locked(
                        ctx,
                        &store,
                        &st,
                        &debt.reason,
                        debt.kind,
                        &debt.read,
                    )?;
                    expect_basis = expect_basis
                        .map(|prior| prior.after_declaring(receipt.event_written_over(&st)));
                    let debt_event_id = receipt.event_id.clone();
                    debt_receipt = Some(receipt);
                    st = store.state(&change_id)?;
                    if let Some(rank) = debt.importance {
                        super::super::audit::record_debt_importance_locked(
                            ctx,
                            &store,
                            &st,
                            rank,
                            None,
                            &debt_event_id,
                        )?;
                        st = store.state(&change_id)?;
                    }
                    st.target_branch = target.clone();
                }
            }
        }
        // Integration is the last command that reads the change's worktree, and
        // `--cleanup` removes it. Whatever an executor spooled there is filed
        // before anything can delete the only copy, and before readiness can turn
        // the integration back: the writes belong in the journal either way.
        if let Some(worktree) = st.worktree.as_deref() {
            crate::journal::promote_worktree_spool(ctx, Path::new(worktree));
        }
        let eval_start = crate::verification_timing::monotonic_ns();
        let report = ctx.report_evaluating_integration(&store, &st, &target, shape)?;
        let eval_end = crate::verification_timing::monotonic_ns();
        if let Some(claim) = &st.claim {
            let timing = state::claim_timing_at(claim, chrono::Utc::now());
            let caller = super::super::claims::command_identity(ctx).ok();
            if timing.active && caller.as_ref() != Some(&claim.owner) {
                eprintln!(
                "warning: active foreign claim by {} via {}/{} at stage {}{}; integration remains lead-owned",
                claim.owner.actor,
                claim.owner.harness,
                claim.owner.session,
                timing.stage,
                if timing.stale { " (stale)" } else { "" }
            );
            }
        }
        let auto_trailers = !no_trailers && policy.trailers.auto;
        advise_role_trailers(&report, auto_trailers && policy.contribution.is_none());
        let facts = integration_facts(ctx, &store, &st, &report, &target, &selection, true);
        let outcome = integration::decide(facts, expect_basis.as_ref());
        let moved = integration::describe_moved(&outcome.moved);
        let plan = match outcome.decision {
            Decision::Refused(refusal) => {
                let code = match refusal {
                    Refusal::Diverged => Ok(refuse_divergence(&st, &target, &recorded_target)),
                    Refusal::NotReady => {
                        eprint!("{}", render::blocker_explanation(&st, &report));
                        Ok(status::check_exit_code(&report))
                    }
                    refusal => Err(refusal.into_error()),
                };
                if let Some(moved) = &moved {
                    eprintln!("{moved}");
                }
                return code;
            }
            Decision::ReadyToSend(send) => {
                warn_moved(moved.as_deref());
                return record_ready_to_send(
                    ctx,
                    &store,
                    &st,
                    &target,
                    &send.target_revision,
                    send.contribution,
                    &send.approved.patchset_id,
                    &send.approved.head,
                    send.authorization,
                );
            }
            Decision::Provisional(_) => bail!("authoritative decision produced a provisional plan"),
            Decision::Merge(plan) => {
                warn_moved(moved.as_deref());
                plan
            }
        };
        let integration::MergePlan {
            old_target,
            approved,
            evaluated_tree,
            shape: actual_shape,
            authorization,
            checkout,
            untouched,
            ..
        } = plan;
        if !stage_recorder.has_verification() {
            let reused_gates = authorization.gate_evidence.len() as u64;
            let kind = if reused_gates > 0 {
                crate::verification_timing::VerificationStageKind::Reused
            } else {
                crate::verification_timing::VerificationStageKind::NoneRequired
            };
            let span = crate::verification_timing::span_from_ns(
                stage_recorder.origin_ns(),
                eval_start,
                eval_end,
            );
            let observed = span.is_some();
            stage_recorder.set_verification(Some(
                crate::verification_timing::VerificationStageTimings {
                    kind: Some(kind),
                    span,
                    admission_ms: observed.then_some(0),
                    prepare_ms: observed.then_some(0),
                    run_ms: observed.then_some(0),
                    executed_gates: Some(0),
                    reused_gates: Some(reused_gates),
                },
            ));
        }
        let integration::Approved {
            patchset_id: approved_patchset_id,
            head: approved_head,
        } = approved;
        let base_merge_msg = message.unwrap_or_else(|| format!("merge({}): {}", st.slug, st.title));
        let merge_msg = if actual_shape == crate::model::IntegrationShape::Merge && auto_trailers {
            let st_with_ctx = state_with_review_context(ctx, &st)?;
            let (stamped, _) = plan_merge_commit_trailers(
                &ctx.cwd,
                &st_with_ctx,
                &policy,
                &report.danger,
                &approved_head,
                evaluated_tree.as_deref(),
                &base_merge_msg,
            )?;
            stamped
        } else {
            base_merge_msg
        };

        let wt = checkout.path.clone();
        let slot_use = stage_recorder.time_lock(|| crate::slots::exclusive_in(&wt))?;
        if actual_shape == crate::model::IntegrationShape::FastForward {
            refuse_initialized_gitlink_changes(&wt, &old_target, &approved_head)?;
        }
        let mut stamp_lock_interval: Option<(u64, u64)> = None;
        let mut stamp_repo_lock = None;
        let mut prepared_stamp =
            if actual_shape == crate::model::IntegrationShape::FastForward && auto_trailers {
                let lock_start = crate::verification_timing::monotonic_ns();
                let lock = store.lock_repository_events()?;
                let lock_end = crate::verification_timing::monotonic_ns();
                stamp_lock_interval = lock_start.zip(lock_end).filter(|(s, e)| e >= s);
                let st_with_ctx = state_with_review_context(ctx, &st)?;
                let prepared = super::super::rewrite::prepare_auto_stamp_for_integrate(
                    ctx,
                    &store,
                    &st_with_ctx,
                    &target,
                    &old_target,
                    &approved_head,
                    evaluated_tree.as_deref(),
                    &policy,
                    &report.danger,
                    || targets_for_branch(&store, &st.branch, &recorded_target, &target),
                )?;
                if prepared.is_some() {
                    stamp_repo_lock = Some(lock);
                }
                prepared
            } else {
                None
            };
        let shipping_head = prepared_stamp
            .as_ref()
            .map(|stamp| stamp.new_head.clone())
            .unwrap_or_else(|| approved_head.clone());
        let already_contained = actual_shape == crate::model::IntegrationShape::AlreadyContained;
        let authority_holds_local =
            crate::replica::observed_authority(&store)?.is_some_and(|authority| {
                authority.holder_repository_id.as_deref() == Some(&store.repository_id)
            });
        let mut ev = ctx.event(
            &store,
            &change_id,
            Payload::ChangeIntegrated {
                authority_grant_event_id: crate::replica::observed_authority(&store)?
                    .map(|a| a.grant_event_id),
                provisional_resolutions: if authority_holds_local {
                    crate::provisional::acceptances(&st, &approved_patchset_id, &shipping_head)?
                } else {
                    Vec::new()
                },
                integrated_commit: old_target.clone(),
                source_patchset_id: approved_patchset_id.clone(),
                source_head: shipping_head.clone(),
                target_branch: target.clone(),
                target_before: old_target.clone(),
                authorization: Some(authorization),
                already_contained,
                shape: Some(actual_shape),
                started_at: Some(started_at),
                landing: None,
                stage_timings: None,
            },
        )?;
        let stamped_used = prepared_stamp.is_some();
        let mut stamp_published = false;
        let mut ref_update_interval: Option<(u64, u64)> = None;
        let merged = (|| -> Result<String> {
        report_untouched(&checkout, &untouched);
        if checkout.switch_from.is_some() {
            gitio::checkout(&checkout.path, &target).with_context(|| {
                format!(
                    "cannot check {target} out in {} for the merge",
                    checkout.path.display()
                )
            })?;
            println!("checked out {target} in {}", checkout.path.display());
        }
        let msg = merge_msg;

        // Already-contained integrations retain the observed target; advancing
        // fast-forwards land at the approved (or atomically stamped) head
        // without a merge commit.
        if gitio::fresh_read(|| gitio::current_branch(&wt))?.as_deref() != Some(target.as_str())
            || gitio::fresh_read(|| gitio::head(&wt))? != old_target
        {
            bail!("target moved during integration before merge; nothing recorded");
        }
        if let Some(stamp) = &mut prepared_stamp {
            store.ensure_repository_event_allowed(&stamp.event)?;
            let ref_start = crate::verification_timing::monotonic_ns();
            gitio::update_refs(&wt, &stamp.ref_updates)?;
            // Refs have moved while `stamp.event` is unpublished. Every
            // subsequent failure before event publication routes through
            // guarded recovery so refs and ledger never diverge.
            if let Err(error) =
                gitio::git(&wt, &["read-tree", "-u", "-m", &old_target, &stamp.new_head])
            {
                return Err(recover_unpublished_stamp_failure(
                    &wt,
                    stamp,
                    false,
                    anyhow::anyhow!("checkout update failed: {error}"),
                ));
            }
            let ref_end = crate::verification_timing::monotonic_ns();
            ref_update_interval = ref_start.zip(ref_end).filter(|(s, e)| e >= s);
            let verified = (|| -> Result<String> {
                let head = gitio::fresh_read(|| gitio::head(&wt))?;
                if head != stamp.new_head
                    || gitio::fresh_read(|| gitio::branch_head(&wt, &target))
                        .ok()
                        .as_deref()
                        != Some(stamp.new_head.as_str())
                {
                    return Err(anyhow::anyhow!(
                        "fast-forward target moved during integration"
                    ));
                }
                if let Some(expected) = &evaluated_tree {
                    let shipped = gitio::commit_tree(&wt, &head)?;
                    if &shipped != expected {
                        return Err(anyhow::anyhow!(
                            "fast-forward {head} carries tree {shipped}, not the evaluated tree {expected}"
                        ));
                    }
                }
                let index_tree = gitio::git(&wt, &["write-tree"])?;
                let approved_tree = gitio::commit_tree(&wt, &stamp.new_head)?;
                if gitio::fresh_read(|| gitio::head(&wt)).ok().as_deref()
                    != Some(stamp.new_head.as_str())
                    || gitio::fresh_read(|| gitio::branch_head(&wt, &target))
                        .ok()
                        .as_deref()
                        != Some(stamp.new_head.as_str())
                    || gitio::fresh_read(|| gitio::current_branch(&wt))
                        .ok()
                        .flatten()
                        .as_deref()
                        != Some(target.as_str())
                    || index_tree != approved_tree
                    || gitio::dirt(&wt).map(|dirt| dirt.tracked).unwrap_or(true)
                {
                    return Err(anyhow::anyhow!(
                        "fast-forward target or checkout moved during integration"
                    ));
                }
                if gitio::fresh_read(|| gitio::head(&wt))? != head
                    || gitio::fresh_read(|| gitio::branch_head(&wt, &target))? != head
                    || gitio::fresh_read(|| gitio::current_branch(&wt))?.as_deref()
                        != Some(target.as_str())
                {
                    bail!("target or checkout moved during integration verification");
                }
                Ok(head)
            })();
            let merged = match verified {
                Ok(head) => head,
                Err(error) => {
                    return Err(recover_unpublished_stamp_failure(&wt, stamp, true, error));
                }
            };
            if let Err(error) = store.append_local_repository_event(&mut stamp.event) {
                match store.repository_event_is_published(&stamp.event) {
                    Ok(false) => {
                        return Err(recover_unpublished_stamp_failure(
                            &wt,
                            stamp,
                            true,
                            error.context("auto-stamp rewrite publication failed"),
                        ));
                    }
                    Ok(true) => {
                        stamp_published = true;
                        return Err(error.context(format!(
                            "auto-stamp rewrite event {} is published and refs moved; inspect \
                             before retrying",
                            stamp.event.event_id
                        )));
                    }
                    Err(inspection) => {
                        return Err(error.context(format!(
                            "auto-stamp rewrite publication is uncertain ({inspection:#}); \
                             refs moved"
                        )));
                    }
                }
            }
            stamp_published = true;
            println!(
                "auto-stamped trailers on {}: {} -> {} ({}, rewrite {})",
                st.branch,
                render::short_sha(&approved_head),
                render::short_sha(&stamp.new_head),
                if stamp.rewritten_commits == 1 {
                    "1 commit".to_string()
                } else {
                    format!("{} commits", stamp.rewritten_commits)
                },
                stamp.event.event_id,
            );
            stamp_repo_lock.take();
            return Ok(merged);
        }
        let merged = if already_contained {
            old_target.clone()
        } else if actual_shape == crate::model::IntegrationShape::FastForward {
            let target_ref = format!("refs/heads/{target}");
            let reflog = format!("arc land {}: fast-forward", st.slug);
            let ref_start = crate::verification_timing::monotonic_ns();
            gitio::git(
                &wt,
                &[
                    "update-ref",
                    "-m",
                    &reflog,
                    &target_ref,
                    &approved_head,
                    &old_target,
                ],
            )?;
            if let Err(error) =
                gitio::git(&wt, &["read-tree", "-u", "-m", &old_target, &approved_head])
            {
                let rollback = gitio::git(
                    &wt,
                    &["update-ref", &target_ref, &old_target, &approved_head],
                );
                let cause = match rollback {
                    Ok(_) => anyhow::anyhow!(
                        "checkout update failed: {error}; target ref restored to {old_target}"
                    ),
                    Err(rollback) => anyhow::anyhow!(
                        "checkout update failed: {error}; guarded ref rollback failed: {rollback}"
                    ),
                };
                return Err(cause);
            }
            let ref_end = crate::verification_timing::monotonic_ns();
            ref_update_interval = ref_start.zip(ref_end).filter(|(s, e)| e >= s);
            let head = gitio::fresh_read(|| gitio::head(&wt))?;
            if head != approved_head
                || gitio::fresh_read(|| gitio::branch_head(&wt, &target))
                    .ok()
                    .as_deref()
                    != Some(approved_head.as_str())
            {
                return Err(anyhow::anyhow!(
                    "fast-forward target moved during integration"
                ));
            }
            head
        } else {
            let ref_start = crate::verification_timing::monotonic_ns();
            if let Err(e) = gitio::git(
                &wt,
                &[
                    "-c",
                    &format!("branch.{target}.mergeOptions="),
                    "-c",
                    "merge.ff=false",
                    "merge",
                    "--no-ff",
                    "--no-squash",
                    "--no-edit",
                    "-m",
                    &msg,
                    &approved_head,
                ],
            ) {
                bail!("merge failed: {e}");
            }
            let ref_end = crate::verification_timing::monotonic_ns();
            ref_update_interval = ref_start.zip(ref_end).filter(|(s, e)| e >= s);

            let merged = gitio::fresh_read(|| gitio::head(&wt))?;
            let parents = gitio::commit_parents(&wt, &merged)?;
            if parents != vec![old_target.clone(), approved_head.clone()] {
                bail!(
                    "merge commit {merged} has unexpected parents {parents:?}; expected [{old_target}, {approved_head}] — target moved during integration, inspect before trusting this merge"
                );
            }
            merged
        };
        // The shipped tree must match the tree evaluated by the gates.
        // Failed transitions retain Git state for operator recovery.
        if let Some(expected) = &evaluated_tree {
            let shipped = gitio::commit_tree(&wt, &merged)?;
            if &shipped != expected {
                if actual_shape == crate::model::IntegrationShape::FastForward {
                    return Err(anyhow::anyhow!(
                        "fast-forward {merged} carries tree {shipped}, not the evaluated tree {expected}"
                    ));
                }

                bail!(
                    "merge commit {merged} carries tree {shipped}, not the evaluated tree {expected}; nothing was recorded"
                );
            }
        }

        if actual_shape == crate::model::IntegrationShape::FastForward {
            let index_tree = gitio::git(&wt, &["write-tree"])?;
            let approved_tree = gitio::commit_tree(&wt, &shipping_head)?;
            if gitio::fresh_read(|| gitio::head(&wt)).ok().as_deref()
                != Some(shipping_head.as_str())
                || gitio::fresh_read(|| gitio::branch_head(&wt, &target))
                    .ok()
                    .as_deref()
                    != Some(shipping_head.as_str())
                || gitio::fresh_read(|| gitio::current_branch(&wt))
                    .ok()
                    .flatten()
                    .as_deref()
                    != Some(target.as_str())
                || index_tree != approved_tree
                || gitio::dirt(&wt).map(|dirt| dirt.tracked).unwrap_or(true)
            {
                return Err(anyhow::anyhow!(
                    "fast-forward target or checkout moved during integration"
                ));
            }
        }
        if gitio::fresh_read(|| gitio::head(&wt))? != merged
            || gitio::fresh_read(|| gitio::branch_head(&wt, &target))? != merged
            || gitio::fresh_read(|| gitio::current_branch(&wt))?.as_deref() != Some(target.as_str())
        {
            bail!("target or checkout moved during integration verification");
        }
        Ok(merged)
    })()
    .map_err(|error| {
        let recovery_head = if stamp_published {
            &shipping_head
        } else {
            &approved_head
        };
        transition_failure(&wt, &target, recovery_head, error)
    })?;
        if stamped_used {
            gitio::forget_mutable_answers();
            st = store.state(&change_id)?;
            st.target_branch = target.clone();
        }
        if let Some((start, end)) = stamp_lock_interval {
            stage_recorder.record_lock_interval(Some(start), Some(end));
        }
        if let Some((start, end)) = ref_update_interval {
            stage_recorder.record_ref_update(Some(start), Some(end));
        }
        if let Payload::ChangeIntegrated {
            provisional_resolutions,
            integrated_commit,
            stage_timings,
            ..
        } = &mut ev.payload
        {
            if stamped_used && authority_holds_local {
                *provisional_resolutions =
                    crate::provisional::acceptances(&st, &approved_patchset_id, &shipping_head)?;
            }
            *integrated_commit = merged.clone();
            *stage_timings = stage_recorder.build().map(Box::new);
        }
        ev.created_at = chrono::Utc::now();
        if let Err(error) = store.append_local_event(&mut ev) {
            let publication = store.event_is_published(&ev);
            let (publication, next) = match publication {
            Ok(true) => ("published", "Do not retry integration. The closure is visible but its durability is unconfirmed; restore ledger durability, inspect arc show and perform any remaining retention or checkout cleanup."),
            Ok(false) => ("absent", "Repair ledger writability, confirm the reported Git state and approved head, then retry integration to record the already-contained closure."),
            Err(_) => ("unknown", "Restore ledger readability and inspect the exact event before choosing recovery; do not retry integration until publication is known."),
        };
            let cause = anyhow::anyhow!(
            "closure publication failed for event {}: {error:#}; publication state={publication}. {next}",
            ev.event_id
        );
            return Err(integration_recovery(&wt, &target, cause));
        }
        if let Err(error) =
            crate::base_pass::record(ctx, &store, &ev, &st, || Ok(ctx.declarations(&st)?.gates))
        {
            eprintln!("warning: integration recorded; baseline unavailable: {error:#}");
        }
        if let Some(rank) = pending_final_round_importance {
            let importance_result = store.state(&change_id).and_then(|integrated| {
                super::super::audit::record_debt_importance_locked(
                    ctx,
                    &store,
                    &integrated,
                    rank,
                    None,
                    &ev.event_id,
                )
            });
            if let Err(error) = importance_result {
                eprintln!(
                "warning: integration recorded; could not record debt importance ({}): {error:#}. Run `arc debt {} --importance {}`.",
                rank.as_str(),
                change_id,
                rank.as_str(),
            );
            }
        }
        // Git updates the checkout before the ledger records the closure.
        // Retention and worktree cleanup are post-closure maintenance and may
        // invoke Git hooks or other arc commands, so no state lock spans them.
        drop(transition);
        drop(graph);
        drop(target_lock);
        if already_contained {
            println!("integrated: {merged} (already contained {approved_head}; no merge created)");
        } else {
            println!("integrated: {merged}");
        }
        println!("event: {}", ev.event_id);
        if let Err(error) = release_retention_refs(ctx, &change_id, Some(&merged)) {
            eprintln!(
            "warning: integration recorded; retention cleanup failed: {error:#}. Remaining refs under {}, {} and {} stay pinned",
            gitio::retention_prefix(&change_id),
            gitio::tree_retention_prefix(&change_id),
            gitio::retained_prefix(&change_id),
        );
        }
        if let Some(advisory) = crate::status::missing_changelog_advisory(&st, Some(&ctx.cwd)) {
            eprintln!("advice: {}", advisory.detail);
        }
        crate::journal::auto_log(
            ctx,
            &st.slug,
            &format!("integrated {change_id} at {merged}"),
        );
        advise_plan_promotions(&store, &st);
        crate::host::t3::emit_settle_cues(&[&st], json);
        super::super::slots::release_change_slot(ctx, &store, &st, Some(&merged), Some(&st.branch));

        if selection.cleanup.enabled {
            let checkout = cleanup_checkout.as_deref().unwrap_or(&ctx.cwd);
            if let Err(error) =
                cleanup::cleanup_integrated_change(ctx, &st, &wt, checkout, &selection.cleanup)
            {
                eprintln!(
                    "warning: integration recorded; cleanup for branch {} failed: {error:#}",
                    st.branch
                );
                println!("kept branch {}: cleanup could not complete", st.branch);
            }
        }
        drop(slot_use);
        super::super::slots::warm_after_integration(ctx);
        Ok(0)
    })();
    // A publication failure's own message already names the event and its
    // state; any other later refusal leaves a debt the caller must be told is
    // in the ledger.
    let refused = match &result {
        Ok(code) => *code != 0,
        Err(error) => error
            .downcast_ref::<super::super::audit::DebtPublicationFailure>()
            .is_none(),
    };
    if let Some(receipt) = debt_receipt.filter(|_| refused) {
        eprintln!("{}", receipt.summary());
    }
    result
}

/// The closure that satisfied each of the change's prerequisites, followed
/// through supersession, read through one read of the ledger.
pub(in crate::commands) fn prerequisite_closures(
    store: &Store,
    st: &ChangeState,
) -> Result<Vec<crate::model::PrerequisiteClosure>> {
    let mut prerequisites = Vec::new();
    if st.blocked_by.is_empty() {
        return Ok(prerequisites);
    }
    let read = store.read().context(
        "the prerequisites cannot be read, so the authorization basis would be incomplete",
    )?;
    for blocker in &st.blocked_by {
        // A basis missing a prerequisite is a basis that misstates what was
        // checked, so an unreadable one refuses the merge rather than being
        // quietly omitted.
        let events = read.events(blocker).with_context(|| {
            format!("prerequisite {blocker} cannot be read, so the authorization basis would be incomplete")
        })?;
        let mut blocker_id = blocker.clone();
        let mut blocker_state = read.project(&events)?;
        // Dependency readiness follows supersession, so the basis must record
        // the closure that actually satisfied the dependency rather than the
        // superseded one, whose integrated commit is null.
        let mut seen = vec![blocker_id.clone()];
        while let Some(successor) = blocker_state
            .closure
            .as_ref()
            .filter(|closure| closure.outcome == Closure::Superseded)
            .and_then(|closure| closure.superseded_by.clone())
        {
            if seen.contains(&successor) {
                break;
            }
            let Ok(events) = read.events(&successor) else {
                break;
            };
            seen.push(successor.clone());
            blocker_id = successor;
            blocker_state = read.project(&events)?;
        }
        if let Some(closure) = &blocker_state.closure {
            prerequisites.push(crate::model::PrerequisiteClosure {
                change_id: blocker_id,
                closure_event_id: closure.event_id.clone(),
                integrated_commit: closure.integrated_commit.clone(),
                landing: None,
            });
        }
    }
    Ok(prerequisites)
}

/// Everything the guard consumed to authorize one merge, read from the same
/// state the readiness decision was made against.
///
/// The gate and policy values are the ones actually in effect in this
/// invocation's worktree — including uncommitted ones, which is exactly the
/// state Git cannot recover for an auditor later.
pub(super) fn authorization_basis(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    report: &crate::status::StatusReport,
    approved_patchset_id: &str,
    target: &str,
    selection: &IntegrationStyle,
) -> Result<crate::model::AuthorizationBasis> {
    // Either a verdict approved this patchset, or a declared debt stood in for
    // the review nobody performed. One of the two must hold: a merge with
    // neither has nothing authorizing it, and this record exists to say what
    // did.
    let approval = integration::approval(st, report, approved_patchset_id);
    if approval.verdict_event_id.is_none()
        && approval.external_verdict.is_none()
        && !st.debt_waives_latest_patchset()
        && report.reviewed_with_findings.is_none()
    {
        anyhow::bail!("integration is ready but nothing authorizes the merged patchset: no approving verdict and no declared debt");
    }

    let mut gate_evidence = BTreeMap::new();
    for gate in &report.gates {
        let evidence = gate.evidence_event_id.clone().with_context(|| {
            format!(
                "gate {} is green at head with no recorded evidence event",
                gate.name
            )
        })?;
        gate_evidence.insert(gate.name.clone(), evidence);
    }

    let prerequisites = prerequisite_closures(store, st)?;

    let mut selected = st.clone();
    selected.target_branch = target.to_string();
    let declarations = ctx.declarations(&selected)?;
    ensure_destination_actor(ctx, &declarations.policy)?;
    selection.validate(&declarations.policy)?;
    integration_history_with_policy(
        ctx,
        st,
        &gitio::branch_head(&ctx.cwd, target)?,
        &declarations.policy,
    )
    .map_err(|_| Refusal::ConfigurationMoved.into_error())?;
    let gate_budget_authorizations =
        collect_gate_budget_authorizations(&declarations.gates, &st.profile, &report.gates)?;
    let declarations = normalized_declarations(declarations, st);

    let selected_verdict_provenance = approval
        .verdict_event_id
        .as_ref()
        .and_then(|id| st.verdicts.iter().find(|verdict| &verdict.event_id == id))
        .map(
            |verdict| crate::import_authorization::SelectedVerdictProvenance {
                origin_replica_id: verdict.origin_replica_id.clone(),
                admission_provenance: st
                    .privilege_scope
                    .as_ref()
                    .map(|scope| scope.provenance(&verdict.event_id))
                    .unwrap_or("legacy-unknown")
                    .into(),
                receipt: st
                    .privilege_scope
                    .as_ref()
                    .and_then(|scope| scope.admission_for(&verdict.event_id))
                    .cloned(),
            },
        );
    Ok(crate::model::AuthorizationBasis {
        reviewed_with_findings: report.reviewed_with_findings.clone(),
        replayed_approval: report
            .replayed_approval
            .clone()
            .filter(|_| approval.verdict_event_id.is_some() && !report.approval_waived_by_debt),
        budget_rules: declarations.budget_rules.clone(),
        selected_verdict_provenance,
        verdict_event_id: approval.verdict_event_id,
        external_verdict: approval.external_verdict,
        verdict_provisional: approval.verdict_provisional,
        gate_evidence,
        gate_budget_authorizations,
        prerequisites,
        provisional_prerequisites: Vec::new(),
        // Empty by construction: `integrate_ready` is false while either is
        // non-empty, so the event cannot be written otherwise. Recording them
        // says the guard checked, rather than leaving an auditor to infer it.
        blocking_findings: report.open_blocking_findings.clone(),
        holds: report
            .holds
            .iter()
            .map(|hold| hold.hold_event_id.clone())
            .collect(),
        gates: declarations.gates,
        policy: declarations.policy,
        danger: Some(report.danger.clone()),
        audit_debt_event_id: approval.audit_debt_event_id,
    })
}

/// The gate and policy declarations in force for the change, normalized as
/// an authorization basis records them.
pub(super) fn consumed_declarations(
    ctx: &Ctx,
    st: &ChangeState,
    target_revision: &str,
) -> Result<integration::Declarations> {
    let declarations = crate::declarations::for_change_at(&ctx.cwd, st, Some(target_revision))?;
    ensure_destination_actor(ctx, &declarations.policy)?;
    Ok(normalized_declarations(declarations, st))
}

/// Map raw verification execution results onto `ExecutionOutcome` for budget
/// decisions. Baseline probes succeed on `VerifyResult::Fail`; every other
/// check requires `VerifyResult::Pass`.
pub(in crate::commands) fn verification_execution_outcome(
    probe: Option<&ProbeEvidenceRef>,
    result: VerifyResult,
    timed_out: bool,
) -> crate::gate_budget::ExecutionOutcome {
    let effective_result = match probe {
        Some(probe) if probe.phase == ProbePhase::Baseline && result == VerifyResult::Fail => {
            VerifyResult::Pass
        }
        Some(probe) if probe.phase == ProbePhase::Baseline && result == VerifyResult::Pass => {
            VerifyResult::Fail
        }
        _ => result,
    };
    crate::gate_budget::ExecutionOutcome::from_receipt(effective_result, timed_out)
}

/// Evaluate and capture the exact destination budget authorization for every
/// required budgeted or mode-declared gate in `gates`.
pub(in crate::commands) fn collect_gate_budget_authorizations(
    gates: &gates::GatesFile,
    profile: &str,
    reported: &[crate::status::GateStatus],
) -> Result<BTreeMap<String, crate::model::GateBudgetAuthorization>> {
    let by_name: BTreeMap<&str, &crate::status::GateStatus> = reported
        .iter()
        .map(|gate| (gate.name.as_str(), gate))
        .collect();
    let mut authorizations = BTreeMap::new();
    for (name, gate) in gates.required_for(profile) {
        if gate.effective_budget().is_none()
            && !gate.budget_mode.is_some_and(|mode| !mode.is_legacy())
        {
            continue;
        }
        let status = by_name.get(name.as_str()).with_context(|| {
            format!("gate {name} is required for integration but absent from readiness report")
        })?;
        let outcome = crate::gate_budget::ExecutionOutcome {
            result: if status.result == "pass" {
                VerifyResult::Pass
            } else if status.result == "not-admitted" {
                VerifyResult::NotAdmitted
            } else {
                VerifyResult::Fail
            },
            timed_out: status.timed_out,
            interrupted: false,
        };
        let decision = gate.destination_budget_decision(
            outcome,
            crate::gate_budget::BudgetSurface::Integration,
            &status.timing,
        );
        anyhow::ensure!(
            decision.accepted(),
            "gate {name} budget decision is not accepted ({})",
            decision.basis.as_str()
        );
        authorizations.insert(
            name.clone(),
            crate::model::GateBudgetAuthorization::from_decision(&decision),
        );
    }
    Ok(authorizations)
}

pub(in crate::commands) fn ensure_destination_actor(
    ctx: &Ctx,
    policy: &crate::policy::PolicyFile,
) -> Result<()> {
    if policy.policy.require_declared_actor
        && !ctx.actor_source.declared()
        && ctx.on_behalf_of.is_none()
    {
        let sources = policy
            .sources
            .sources_for("policy.require_declared_actor=true");
        bail!("destination policy requires a declared actor (declared by {}); pass --actor or set ARC_ACTOR", sources.join(", "));
    }
    Ok(())
}

pub(in crate::commands) fn normalized_declarations(
    declarations: crate::declarations::Declarations,
    st: &ChangeState,
) -> integration::Declarations {
    let (gates, policy) = (declarations.gates, declarations.policy);
    let gates_budget = gates.budget.clone();
    let gates = gates
        .required_for(&st.profile)
        .into_iter()
        .map(|(name, gate)| {
            (
                name.clone(),
                crate::model::NormalizedGate {
                    concurrent: gate.concurrent,
                    concurrent_acceptance: gate
                        .concurrent_acceptance
                        .as_ref()
                        .map(crate::gate_concurrency::Acceptance::reference),
                    coverage_identity: gates::coverage_identity(gate),
                    paths: gate.paths.clone(),
                    inert: gate.coverage.inert.clone(),
                    budget_ms: gate.effective_budget(),
                    budget_sources: gate.effective_budget_sources().to_vec(),
                    budget_mode: gate.budget_mode.filter(|mode| !mode.is_legacy()),
                    budget_mode_sources: if gate.budget_mode.is_some_and(|mode| !mode.is_legacy()) {
                        gate.effective_budget_mode_sources().to_vec()
                    } else {
                        Vec::new()
                    },
                    command: gate.command.clone(),
                    events: gate.events.clone(),
                    selector: gate.selector.clone(),
                    profiles: gate.profiles.clone(),
                    timeout: gate.timeout,
                    binds: gate.binds,
                    declared_by: gate.declared_by.clone(),
                },
            )
        })
        .collect();
    integration::Declarations {
        budget_rules: gates_budget,
        gates,
        policy: crate::model::NormalizedPolicy {
            replica: policy.replica,
            forbid_self_approval: policy.policy.forbid_self_approval,
            require_declared_actor: policy.policy.require_declared_actor,
            provenance_git_identity: policy.provenance.git_identity.as_str().to_string(),
            declared_by: policy.sources.as_map(),
        },
    }
}

/// The contribution declaration in force at the change's target, if any.
pub(super) fn contribution_policy(
    ctx: &Ctx,
    st: &ChangeState,
) -> Result<Option<crate::policy::Contribution>> {
    Ok(ctx.declarations(st)?.policy.contribution)
}

/// Local history constraints count the reviewed head above its target.
pub(super) fn integration_history(ctx: &Ctx, st: &ChangeState, target: &str) -> Result<()> {
    if st.is_closed() || !gitio::branch_exists(&ctx.cwd, target) {
        return Ok(());
    }
    let target_head = gitio::branch_head(&ctx.cwd, target)?;
    let policy = crate::policy::load_at(&ctx.cwd, &target_head)?;
    integration_history_with_policy(ctx, st, &target_head, &policy)
}

pub(super) fn integration_history_with_policy(
    ctx: &Ctx,
    st: &ChangeState,
    target_revision: &str,
    policy: &crate::policy::PolicyFile,
) -> Result<()> {
    if st.is_closed() {
        return Ok(());
    }
    if let Some(patchset) = st.latest_patchset() {
        crate::git_health::guard_shipped_patchset(
            &ctx.cwd,
            &patchset.base,
            &patchset.head,
            target_revision,
        )?;
    }
    if policy.contribution.is_some() || policy.integration_history != crate::policy::History::Squash
    {
        return Ok(());
    }
    let Some(patchset) = st.latest_patchset() else {
        return Ok(());
    };
    let base = gitio::merge_base(&ctx.cwd, target_revision, &patchset.head)?;
    let commits = gitio::git(
        &ctx.cwd,
        &["rev-list", "--count", &format!("{base}..{}", patchset.head)],
    )?;
    let count: usize = commits.trim().parse()?;
    if count > 1 {
        bail!("integration history is squash and the change has {count} commits since {target_revision}; run `arc snapshot --squash` to integrate one");
    }
    Ok(())
}

/// Refuse a head whose history is not the shape the receiver declared: a merge
/// commit anywhere since the base, or more than one commit when the history
/// is squashed.
pub(super) fn contribution_shape(
    ctx: &Ctx,
    target: &str,
    head: &str,
    history: crate::policy::History,
) -> Result<()> {
    let target_head = gitio::branch_head(&ctx.cwd, target)?;
    let base = gitio::merge_base(&ctx.cwd, &target_head, head)?;
    let range = format!("{base}..{head}");
    let commits = gitio::git(&ctx.cwd, &["rev-list", &range])?;
    let count = commits.lines().filter(|line| !line.is_empty()).count();
    if count == 0 {
        bail!("{head} adds no commit to {target}; there is nothing to send");
    }
    let merges = gitio::git(&ctx.cwd, &["rev-list", "--merges", &range])?;
    if let Some(merge) = merges.lines().find(|line| !line.is_empty()) {
        bail!(
            "contributed history carries merge commit {merge}; a receiver's branch takes \
             no merge commits — rebase the change onto {target}"
        );
    }
    if history == crate::policy::History::Squash && count > 1 {
        bail!(
            "contribution history is squash and the change has {count} commits since \
             {target}; run `arc snapshot --squash` to send one"
        );
    }
    Ok(())
}

/// Record that a contributed change passed every integration check at its
/// approved head, instead of merging it. The receiver merges, and its
/// decision closes the change.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_ready_to_send(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    target: &str,
    target_revision: &str,
    contribution: crate::policy::Contribution,
    patchset_id: &str,
    head: &str,
    authorization: AuthorizationBasis,
) -> Result<i32> {
    contribution_shape(ctx, target, head, contribution.history)?;
    if gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, target))? != target_revision {
        bail!("contribution destination moved during authorization; nothing recorded");
    }
    if st.ready_to_send.as_ref().is_some_and(|ready| {
        ready.head == head
            && ready.patchset_id == patchset_id
            && ready.target_branch.as_deref() == Some(target)
            && ready.target_revision.as_deref() == Some(target_revision)
            && ready.history == contribution.history.as_str()
            && ready.authorization == authorization
    }) {
        println!("{}: already ready to send at {head}", st.change_id);
        return Ok(0);
    }
    let payload = Payload::ReadyToSend {
        patchset_id: patchset_id.to_string(),
        head: head.to_string(),
        history: contribution.history.as_str().to_string(),
        target_branch: Some(target.to_string()),
        target_revision: Some(target_revision.to_string()),
        authorization,
    };
    let mut event = ctx.event(store, &st.change_id, payload)?;
    store.append_local_event(&mut event)?;
    println!(
        "ready to send: {} at {head} ({} history); nothing was merged",
        st.change_id,
        contribution.history.as_str()
    );
    println!(
        "Next: send {} to the receiver, then record its decision with \
         `arc rounds external verdict` or `arc close --assert-integrated`",
        st.branch
    );
    println!("event: {}", event.event_id);
    Ok(0)
}

/// Print that a prior basis moved while the fresh decision still permits.
pub(super) fn warn_moved(moved: Option<&str>) {
    if let Some(moved) = moved {
        eprintln!("warning: {moved}; proceeding on the fresh decision");
    }
}

pub(super) fn ff_diverged(ctx: &Ctx, st: &ChangeState, target: &str) -> Result<bool> {
    if change_status(st) != "open"
        || st.iterating
        || st.latest_patchset().is_none()
        || !gitio::branch_exists(&ctx.cwd, target)
        || super::super::fork::fork_slug_for_branch(&ctx.cwd, &st.branch)?.is_some()
    {
        return Ok(false);
    }
    if contribution_policy(ctx, st)?.is_some() {
        return Ok(false);
    }
    let Some(patchset) = st.latest_patchset() else {
        return Ok(false);
    };
    let revision = gitio::branch_head(&ctx.cwd, target)?;
    let (ancestor, contained) = integration::ancestry(&ctx.cwd, &revision, &patchset.head)?;
    Ok(!integration::ff_eligible(ancestor, contained))
}

pub(super) fn refuse_initialized_gitlink_changes(
    checkout: &Path,
    old: &str,
    approved: &str,
) -> Result<()> {
    let diff = gitio::git(
        checkout,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--ignore-submodules=none",
            old,
            approved,
            "--",
        ],
    )?;
    let mut entries = diff.split('\0').filter(|entry| !entry.is_empty());
    let mut initialized = Vec::new();
    while let Some(header) = entries.next() {
        let path = entries.next().context("gitlink diff omitted its path")?;
        let modes: Vec<_> = header.split_whitespace().take(2).collect();
        if modes
            .iter()
            .any(|mode| mode.trim_start_matches(':') == "160000")
            && checkout.join(path).join(".git").exists()
        {
            initialized.push(path.to_string());
        }
    }
    if !initialized.is_empty() {
        bail!("fast-forward changes initialized submodules: {}; use --shape no-ff or integrate manually with submodule updates", initialized.join(", "));
    }
    Ok(())
}

/// Recover from an unpublished failure after the atomic auto-stamp ref
/// transaction has moved target, source, and Arc bookkeeping refs.
///
/// Always rolls back refs via the guarded atomic transaction so any competing
/// ref move fails rollback without overwriting it and leaves refs and checkout
/// untouched. When forward `read-tree` has already run (`checkout_updated` is
/// true), destination checkout rollback is intentionally skipped rather than
/// running a reverse `read-tree`: Git cannot atomically exclude an external
/// `git switch` or concurrent edit between index preparation and `HEAD`
/// publication, so skipping checkout mutation guarantees competing edits and
/// concurrent branch switches are never clobbered. Any skipped or failed
/// rollback is reported explicitly.
pub(super) fn recover_unpublished_stamp_failure(
    wt: &Path,
    stamp: &super::super::rewrite::PreparedAutoStamp,
    checkout_updated: bool,
    cause: anyhow::Error,
) -> anyhow::Error {
    gitio::forget_mutable_answers();
    if let Err(rollback) = gitio::update_refs(wt, &stamp.rollback_updates) {
        gitio::forget_mutable_answers();
        return anyhow::anyhow!(
            "{cause:#}; guarded ref rollback failed (incomplete rollback — refs and checkout left untouched to preserve competing changes): {rollback:#}"
        );
    }
    gitio::forget_mutable_answers();
    if !checkout_updated {
        return anyhow::anyhow!("{cause:#}; refs restored to pre-integration state");
    }
    anyhow::anyhow!(
        "{cause:#}; refs restored to pre-integration state, but destination checkout rollback was skipped to preserve competing edits and concurrent branch switches (incomplete rollback — reconcile the checkout deliberately)"
    )
}

pub(super) fn transition_failure(
    checkout: &Path,
    target: &str,
    approved: &str,
    cause: anyhow::Error,
) -> anyhow::Error {
    integration_recovery(
        checkout,
        target,
        anyhow::anyhow!("{cause}; no integration event was recorded. Preserve local and competing work, inspect git diff and git reflog. If refs/heads/{target} is the intended destination and this checkout still holds {target}, reconcile it with git restore --source=refs/heads/{target} --staged --worktree --recurse-submodules -- ., resolve any unfinished merge deliberately, then retry arc land for approved head {approved}; arc performs no reset"),
    )
}

pub(super) fn integration_recovery(
    checkout: &Path,
    target: &str,
    cause: anyhow::Error,
) -> anyhow::Error {
    let revision = gitio::fresh_read(|| gitio::branch_head(checkout, target))
        .unwrap_or_else(|error| format!("unreadable: {error}"));
    let head = gitio::fresh_read(|| gitio::head(checkout))
        .unwrap_or_else(|error| format!("unreadable: {error}"));
    let branch = gitio::fresh_read(|| gitio::current_branch(checkout))
        .map(|branch| branch.unwrap_or_else(|| "detached".into()))
        .unwrap_or_else(|error| format!("unreadable: {error}"));
    let index = gitio::git(checkout, &["write-tree"])
        .unwrap_or_else(|error| format!("unreadable: {error}"));
    let dirt = gitio::git(checkout, &["status", "--porcelain"])
        .unwrap_or_else(|error| format!("unreadable: {error}"));
    anyhow::anyhow!("{cause}; refs/heads/{target}={revision}; checkout HEAD={head} ({branch}); index tree={index}; checkout status={dirt:?}; checkout={}", checkout.display())
}

pub(super) fn refuse_divergence(st: &ChangeState, target: &str, recorded_target: &str) -> i32 {
    let mut diagnostic = st.clone();
    diagnostic.target_branch = recorded_target.to_string();
    eprintln!(
        "Cannot integrate {}: target {target} is not an ancestor of the approved head. {}",
        st.change_id,
        integration::divergence_guidance(&diagnostic, target)
    );
    status::Blocker::NeedsRebase.exit_code()
}

/// Observe everything the integration decision follows from, reading the
/// change and its target once each. Nothing is recorded.
///
/// `evaluating` builds the confirming report the way `report` was built: one
/// that may evaluate in a checkout of its own and remove it, or one that only
/// observes.
pub(super) fn integration_facts(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    report: &crate::status::StatusReport,
    target: &str,
    selection: &IntegrationStyle,
    evaluating: bool,
) -> IntegrationFacts {
    gitio::forget_mutable_answers();
    let shape = selection.shape;
    let approved = st.latest_patchset().map(|patchset| integration::Approved {
        patchset_id: patchset.id.clone(),
        head: patchset.head.clone(),
    });
    let patchset_id = approved
        .as_ref()
        .map(|approved| approved.patchset_id.clone())
        .unwrap_or_default();
    let basis = approved
        .as_ref()
        .context("no patchset recorded")
        .and_then(|_| authorization_basis(ctx, store, st, report, &patchset_id, target, selection));
    let basis = basis.and_then(|basis| {
        #[cfg(debug_assertions)]
        crate::import_authorization::test_rendezvous("integration-budget-confirmation")?;
        Ok(basis)
    });
    // Read after the first basis: agreement between the two is the evidence
    // that the configuration held still across the decision.
    gitio::forget_mutable_answers();
    let confirmation = if evaluating {
        ctx.report_evaluating_integration(store, st, target, shape)
    } else {
        ctx.report_for_integration(store, st, target, shape)
    }
    .map(|confirmation| integration::Confirmation {
        readiness: integration::Readiness::of(&confirmation),
        ready: confirmation.integrate_ready(),
        basis: authorization_basis(
            ctx,
            store,
            st,
            &confirmation,
            &patchset_id,
            target,
            selection,
        ),
    });
    let checkout = target_checkout(ctx, st, target);
    let unobserved = || anyhow::anyhow!("the target checkout could not be resolved");
    let tracked_dirt = match &checkout {
        Ok(checkout) => gitio::dirt(&checkout.path).map(|dirt| dirt.tracked),
        Err(_) => Err(unobserved()),
    };
    // Read under the target lock, so the merge is checked against the same
    // tree the authorization covers.
    let target_revision = gitio::fresh_branch_head(&ctx.cwd, target);
    let mut selected = st.clone();
    selected.target_branch = target.to_string();
    let declarations = target_revision
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))
        .and_then(|revision| consumed_declarations(ctx, &selected, revision));
    let merge_inputs = match (&target_revision, &approved) {
        (Ok(revision), Some(approved)) => Some((revision.as_str(), approved.head.as_str())),
        _ => None,
    };
    let unmerged = || anyhow::anyhow!("the target revision or the approved head is unknown");
    let evaluated_tree = match merge_inputs {
        Some((revision, head)) => {
            gitio::merge_outcome(&ctx.cwd, revision, head).map(|outcome| outcome.tree)
        }
        None => Err(unmerged()),
    };
    let write_collisions = match (&checkout, &target_revision, &evaluated_tree) {
        (Ok(checkout), Ok(revision), Ok(tree)) => {
            write_collisions(checkout, revision, tree.as_deref())
        }
        _ => Err(unobserved()),
    };
    let untouched = match &checkout {
        Ok(checkout) => gitio::untracked_and_ignored(&checkout.path),
        Err(_) => Err(unobserved()),
    };
    let ancestry = match merge_inputs {
        Some((revision, head)) => integration::ancestry(&ctx.cwd, revision, head),
        None => Err(unmerged()),
    };
    let (target_is_ancestor, already_contained) = match ancestry {
        Ok((ancestor, contained)) => (Ok(ancestor), Ok(contained)),
        Err(error) => (Err(anyhow::anyhow!("{error}")), Err(error)),
    };
    IntegrationFacts {
        mode: integration::Mode::Authoritative,
        mode_refusal: crate::replica::integration_refusal(store).ok().flatten(),
        publication_target: target.into(),
        recipient: None,
        completed_provisional: None,
        lifecycle_allows_integration: report.state == "open"
            && !st.iterating
            && report.fork.is_none(),
        shape,
        target_is_ancestor,
        target: target.to_string(),
        approval: integration::approval(st, report, &patchset_id),
        declarations,
        approved,
        readiness: integration::Readiness::of(report),
        ready: report.integrate_ready(),
        basis,
        confirmation,
        contribution: contribution_policy(ctx, st),
        checkout,
        tracked_dirt,
        target_revision,
        evaluated_tree,
        write_collisions,
        untouched,
        already_contained,
    }
}

pub(super) fn state_with_review_context(ctx: &Ctx, state: &ChangeState) -> Result<ChangeState> {
    let declarations = crate::declarations::for_change(&ctx.cwd, state)?;
    let mut with_ctx = state.clone();
    with_ctx.set_review_context(declarations.review_context);
    Ok(with_ctx)
}

pub(super) fn targets_for_branch(
    store: &Store,
    branch: &str,
    recorded_target: &str,
    target: &str,
) -> Result<BTreeSet<String>> {
    let mut targets: BTreeSet<String> = store
        .readable_states()?
        .values()
        .filter(|state| state.branch == branch)
        .map(|state| state.target_branch.clone())
        .collect();
    targets.insert(recorded_target.to_string());
    targets.insert(target.to_string());
    Ok(targets)
}

pub(super) fn plan_merge_commit_trailers(
    cwd: &Path,
    state: &ChangeState,
    policy: &crate::policy::PolicyFile,
    danger: &status::DangerScope,
    approved_head: &str,
    evaluated_tree: Option<&str>,
    base_msg: &str,
) -> Result<(String, Option<integration::PlannedTrailers>)> {
    let mut projected = crate::trailers::for_change(
        state,
        &crate::trailers::ReviewProjection {
            current_head: Some(approved_head),
            policy,
            danger,
        },
    );
    // Review credit does not transfer to an unexamined merge result: when the
    // evaluated merge tree differs from the reviewed commit's tree (for
    // example, because the target advanced with disjoint commits), withhold
    // `Reviewed-by`.
    let approved_tree = gitio::commit_tree(cwd, approved_head)?;
    if evaluated_tree != Some(approved_tree.as_str()) {
        projected
            .trailers
            .retain(|line| !line.starts_with("Reviewed-by:"));
    }
    let supported = crate::trailers::supported_for_merge_commit(state, &projected.trailers);
    if supported.is_empty() {
        return Ok((base_msg.to_string(), None));
    }
    let applicable = crate::trailers::applicable_for_commit(base_msg.as_bytes(), &supported, &[]);
    let added: Vec<String> = applicable
        .iter()
        .filter(|line| !crate::trailers::contains(base_msg.as_bytes(), line))
        .cloned()
        .collect();
    if added.is_empty() {
        return Ok((base_msg.to_string(), None));
    }
    let stamped = crate::trailers::edit(base_msg.as_bytes(), &[], &applicable);
    let message = String::from_utf8(stamped).unwrap_or_else(|_| base_msg.to_string());
    Ok((
        message,
        Some(integration::PlannedTrailers {
            target: "merge-commit".to_string(),
            trailers: added,
            commits: Vec::new(),
        }),
    ))
}

pub(super) fn advise_role_trailers(report: &StatusReport, auto_trailers_active: bool) {
    for advisory in &report.advisories {
        if advisory.code == "missing-contribution-trailers" && auto_trailers_active {
            continue;
        }
        if matches!(
            advisory.code,
            "missing-contribution-trailers"
                | "placeholder-contribution-trailers"
                | "single-participant-contribution-trailers"
                | "contribution-trailers-unreadable"
        ) {
            eprintln!("advice: {}", advisory.detail);
        }
    }
}

/// The change as an integration reads it once its `--debt` is declared,
/// with that declaration judged but not written. A dry run decides from this,
/// so it meets the refusals the real run meets and shows the debt it would
/// declare. A fork never declares one.
pub(super) fn project_debt(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    debt: Option<&DebtDeclaration>,
    shape: integration::Shape,
) -> Result<(ChangeState, Option<integration::PlannedDebt>)> {
    let Some(debt) = debt else {
        return Ok((st.clone(), None));
    };
    if super::super::fork::fork_slug_for_branch(&ctx.cwd, &st.branch)?.is_some() {
        return Ok((st.clone(), None));
    }
    if st
        .latest_verdict()
        .is_some_and(|verdict| verdict.verdict == crate::model::Verdict::ChangesRequested)
    {
        if let Some(reviewed) = ctx
            .report_for_integration(store, st, &st.target_branch, shape)?
            .reviewed_with_findings
        {
            let planned = debt.importance.map(|rank| crate::integration::PlannedDebt {
                disposition: crate::integration::DebtDisposition::WouldDeclare,
                kind: crate::model::DebtMissing::FindingsDeferred,
                reason: reviewed.detail(),
                patchset_id: st.latest_patchset().map(|patchset| patchset.id.clone()),
                event_id: None,
                ineligible: None,
                importance: Some(rank),
            });
            return Ok((st.clone(), planned));
        }
    }
    let plan = super::super::audit::plan_debt(ctx, store, st, &debt.reason, debt.kind, &debt.read)?;
    let mut projected = plan.projected(store, st)?;
    projected.target_branch = st.target_branch.clone();
    Ok((
        projected,
        Some(plan.planned_with_importance(debt.importance)),
    ))
}

/// A plan names no event for a debt still to be declared.
pub(super) fn forget_planned_debt_event(
    plan: &mut IntegrationPlan,
    debt: Option<integration::PlannedDebt>,
) {
    let Some(debt) = debt else { return };
    if debt.disposition == integration::DebtDisposition::WouldDeclare {
        plan.authorization.audit_debt_event_id = None;
    }
    plan.debt = Some(debt);
}

/// The plan `integrate` would carry out, decided from the same facts and by
/// the same function as the merge, printed as JSON. Nothing is locked or
/// written.
#[allow(clippy::too_many_arguments)]
pub(super) fn integrate_dry_run_json(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    target: &str,
    message: Option<&str>,
    selection: &IntegrationStyle,
    debt: Option<&DebtDeclaration>,
    no_trailers: bool,
) -> Result<i32> {
    let recorded_target = st.target_branch.clone();
    let mut selected = st.clone();
    selected.target_branch = target.to_string();
    let st = &selected;
    let shape = selection.shape;
    ctx.ensure_declared_actor(store)?;
    ctx.ensure_target_declares_actor(st)?;
    if shape == integration::Shape::FfOnly && ff_diverged(ctx, st, target)? {
        return Ok(refuse_divergence(st, target, &recorded_target));
    }
    let (projected, planned_debt) = project_debt(ctx, store, st, debt, shape)?;
    let st = &projected;
    let report = ctx.report_for_integration(store, st, target, shape)?;
    let policy = gitio::branch_head(&ctx.cwd, target)
        .ok()
        .and_then(|head| crate::policy::load_at(&ctx.cwd, &head).ok())
        .unwrap_or_default();
    let auto_trailers = !no_trailers && policy.trailers.auto;
    advise_role_trailers(&report, auto_trailers && policy.contribution.is_none());
    let facts = integration_facts(ctx, store, st, &report, target, selection, false);
    let plan = match integration::decide(facts, None).decision {
        Decision::Refused(Refusal::Diverged) => {
            return Ok(refuse_divergence(st, target, &recorded_target))
        }
        Decision::Refused(Refusal::NotReady) => {
            eprint!("{}", render::blocker_explanation(st, &report));
            return Ok(status::check_exit_code(&report));
        }
        Decision::Refused(refusal) => return Err(refusal.into_error()),
        Decision::ReadyToSend(send) => {
            contribution_shape(ctx, target, &send.approved.head, send.contribution.history)?;
            IntegrationPlan::of_send(&st.change_id, &send)
        }
        Decision::Provisional(_) => bail!("authoritative decision produced a provisional plan"),
        Decision::Merge(plan) => {
            if plan.shape == crate::model::IntegrationShape::FastForward {
                refuse_initialized_gitlink_changes(
                    &plan.checkout.path,
                    &plan.old_target,
                    &plan.approved.head,
                )?;
            }
            // A conflicting merge records nothing, so there is no basis it
            // would record to print.
            if plan.merge_commit && plan.evaluated_tree.is_none() {
                eprintln!(
                    "dry-run: merging {} into {target} conflicts — rebase required",
                    st.change_id
                );
                return Ok(status::Blocker::NeedsRebase.exit_code());
            }
            let mut document = IntegrationPlan::of_merge(&st.change_id, &plan);
            let merge_policy = crate::policy::load_at(&ctx.cwd, &plan.old_target)?;
            if !no_trailers && merge_policy.trailers.auto {
                let st_with_ctx = state_with_review_context(ctx, st)?;
                if plan.shape == crate::model::IntegrationShape::FastForward {
                    let preview = super::super::rewrite::preview_range_trailers(
                        &ctx.cwd,
                        &st_with_ctx,
                        &merge_policy,
                        &report.danger,
                        &plan.old_target,
                        &plan.approved.head,
                    )?;
                    if !preview.commits.is_empty() {
                        let targets =
                            targets_for_branch(store, &st.branch, &recorded_target, target)?;
                        super::super::rewrite::check_integrate_shared_safety(
                            &ctx.cwd,
                            store,
                            &st_with_ctx,
                            &targets,
                            &preview.commits,
                        )?;
                        document.auto_trailers = Some(integration::PlannedTrailers {
                            target: "fast-forward".to_string(),
                            trailers: preview.trailers,
                            commits: preview.commits,
                        });
                    }
                } else if plan.shape == crate::model::IntegrationShape::Merge {
                    let base_msg = message
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("merge({}): {}", st.slug, st.title));
                    let (_, planned) = plan_merge_commit_trailers(
                        &ctx.cwd,
                        &st_with_ctx,
                        &merge_policy,
                        &report.danger,
                        &plan.approved.head,
                        plan.evaluated_tree.as_deref(),
                        &base_msg,
                    )?;
                    document.auto_trailers = planned;
                }
            }
            document
        }
    };
    let mut plan = plan;
    forget_planned_debt_event(&mut plan, planned_debt);
    println!("{}", serde_json::to_string_pretty(&plan)?);
    Ok(0)
}

pub(super) fn print_planned_debt(debt: Option<&integration::PlannedDebt>) {
    for line in debt.map(|debt| debt.describe()).unwrap_or_default() {
        println!("dry-run: {line}");
    }
}

/// Report what `integrate` would do without merging, closing, or writing
/// anything: run the same readiness preflight, then simulate the merge with
/// the needs-rebase machinery. Exit code mirrors `check`: 0 when the merge
/// would proceed cleanly, otherwise the first blocker's code.
#[allow(clippy::too_many_arguments)]
pub(super) fn integrate_dry_run(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    target: &str,
    message: Option<&str>,
    selection: &IntegrationStyle,
    debt: Option<&DebtDeclaration>,
    no_trailers: bool,
) -> Result<i32> {
    let recorded_target = st.target_branch.clone();
    let mut selected = st.clone();
    selected.target_branch = target.to_string();
    let st = &selected;
    let shape = selection.shape;
    // The refusals a real integration makes before touching anything: an
    // undeclared actor, and a target worktree that is missing or dirty. A dry
    // run that skipped them would report a merge the real path refuses.
    ctx.ensure_declared_actor(store)?;
    ctx.ensure_target_declares_actor(st)?;
    if let Some(contribution) = contribution_policy(ctx, st)? {
        let (projected, planned_debt) = project_debt(ctx, store, st, debt, shape)?;
        let st = &projected;
        print_planned_debt(planned_debt.as_ref());
        let report = ctx.report_for_integration(store, st, target, shape)?;
        advise_role_trailers(&report, false);
        if !report.integrate_ready() {
            eprint!("{}", render::blocker_explanation(st, &report));
            println!(
                "dry-run: would not record {} ready to send ({})",
                st.change_id, report.ready_reason
            );
            return Ok(status::check_exit_code(&report));
        }
        let head = st
            .latest_patchset()
            .context("no patchset recorded")?
            .head
            .clone();
        contribution_shape(ctx, target, &head, contribution.history)?;
        println!(
            "dry-run: would record {} ready to send at {} ({} history); nothing would be merged",
            st.change_id,
            &head[..head.len().min(12)],
            contribution.history.as_str()
        );
        return Ok(0);
    }
    if shape == integration::Shape::FfOnly && ff_diverged(ctx, st, target)? {
        return Ok(refuse_divergence(st, target, &recorded_target));
    }
    let (projected, planned_debt) = project_debt(ctx, store, st, debt, shape)?;
    let st = &projected;
    print_planned_debt(planned_debt.as_ref());
    let checkout = target_checkout(ctx, st, target)?;
    checkout_tracked_dirt(&checkout.path)?;
    let target_head = gitio::branch_head(&ctx.cwd, target)?;
    let policy = crate::policy::load_at(&ctx.cwd, &target_head)?;
    let auto_trailers = !no_trailers && policy.trailers.auto;
    let report = ctx.report_for_integration(store, st, target, shape)?;
    advise_role_trailers(&report, auto_trailers);
    if !report.integrate_ready() {
        eprint!("{}", render::blocker_explanation(st, &report));
        println!(
            "dry-run: would not integrate {} ({})",
            st.change_id, report.ready_reason
        );
        return Ok(status::check_exit_code(&report));
    }

    let approved_head = st
        .latest_patchset()
        .context("no patchset recorded")?
        .head
        .clone();
    let outcome = gitio::merge_outcome(&ctx.cwd, &target_head, &approved_head)?;
    checkout_writes(&checkout, &target_head, outcome.tree.as_deref())?;
    let conflicts = outcome.conflicts;
    // Git would report the merge up to date and create no merge commit. A
    // plan that named parents for a merge that cannot exist would describe a
    // different integration than the one the guard would perform.
    let (_, already_contained) = integration::ancestry(&ctx.cwd, &target_head, &approved_head)?;
    if shape == integration::Shape::FfOnly && !already_contained {
        refuse_initialized_gitlink_changes(&checkout.path, &target_head, &approved_head)?;
    }
    let msg = message
        .map(str::to_string)
        .unwrap_or_else(|| format!("merge({}): {}", st.slug, st.title));
    let planned_trailers = if auto_trailers && !already_contained {
        let st_with_ctx = state_with_review_context(ctx, st)?;
        if shape == integration::Shape::FfOnly {
            let preview = super::super::rewrite::preview_range_trailers(
                &ctx.cwd,
                &st_with_ctx,
                &policy,
                &report.danger,
                &target_head,
                &approved_head,
            )?;
            if preview.commits.is_empty() {
                None
            } else {
                let targets = targets_for_branch(store, &st.branch, &recorded_target, target)?;
                super::super::rewrite::check_integrate_shared_safety(
                    &ctx.cwd,
                    store,
                    &st_with_ctx,
                    &targets,
                    &preview.commits,
                )?;
                Some(integration::PlannedTrailers {
                    target: "fast-forward".to_string(),
                    trailers: preview.trailers,
                    commits: preview.commits,
                })
            }
        } else {
            plan_merge_commit_trailers(
                &ctx.cwd,
                &st_with_ctx,
                &policy,
                &report.danger,
                &approved_head,
                outcome.tree.as_deref(),
                &msg,
            )?
            .1
        }
    } else {
        None
    };

    println!("dry-run: would integrate {} into {target}", st.change_id);
    if selection.cleanup.enabled {
        println!("dry-run: would clean up {} with integration.discard = {}; checkout ownership and local content checks apply", st.change_id, selection.cleanup.discard.as_str());
    }
    if checkout.switch_from.is_some() {
        println!(
            "dry-run: would check out {target} in {} and merge there",
            checkout.path.display()
        );
    }
    if already_contained {
        println!(
            "  merge: none — {target_head} already contains {approved_head}; the change closes \
             there"
        );
    } else if shape == integration::Shape::FfOnly {
        println!("  fast-forward: {target_head} -> {approved_head}");
    } else {
        println!("  merge message: {msg}");
        println!("  merge parents: [{target_head}, {approved_head}]");
        println!(
            "  merge result: {}",
            if conflicts {
                "conflict — rebase required"
            } else {
                "clean"
            }
        );
    }
    if let Some(planned) = &planned_trailers {
        if planned.target == "fast-forward" {
            let count = planned.commits.len();
            println!(
                "  auto-trailers: would stamp {} in {}..{} (role_additions):",
                if count == 1 {
                    "1 commit".to_string()
                } else {
                    format!("{count} commits")
                },
                render::short_sha(&target_head),
                render::short_sha(&approved_head),
            );
        } else {
            println!("  auto-trailers: would append to merge commit message:");
        }
        for line in &planned.trailers {
            println!("    + {line}");
        }
    }
    if let Some(tree) = &outcome.tree {
        println!("  merge tree: {tree}");
    }
    // Only when the merge would actually happen: a conflicting dry run
    // records nothing, so printing a basis "it would record" would describe
    // an event that could not be written.
    if !conflicts {
        let basis = authorization_basis(
            ctx,
            store,
            st,
            &report,
            &st.latest_patchset().context("no patchset recorded")?.id,
            target,
            selection,
        )?;
        println!("  authorization basis it would record:");
        println!("{}", render::authorization_basis(&basis));
    }
    println!("  no events, refs, or worktrees were modified");
    Ok(if conflicts {
        status::Blocker::NeedsRebase.exit_code()
    } else {
        0
    })
}

/// Return selected changes in dependency order. Unrelated members are stable
/// by their ledger opening time, then immutable change ID.
pub(crate) fn dependency_order(selected: &BTreeMap<String, ChangeState>) -> Result<Vec<String>> {
    let mut pending = selected.keys().cloned().collect::<BTreeSet<_>>();
    let mut ordered = Vec::with_capacity(pending.len());

    while !pending.is_empty() {
        let mut ready = pending
            .iter()
            .filter(|change_id| {
                selected[*change_id]
                    .blocked_by
                    .iter()
                    .filter(|blocker| selected.contains_key(*blocker))
                    .all(|blocker| !pending.contains(blocker))
            })
            .cloned()
            .collect::<Vec<_>>();
        ready.sort_by(|left, right| {
            selected[left]
                .opened_at
                .cmp(&selected[right].opened_at)
                .then_with(|| left.cmp(right))
        });
        let Some(next) = ready.into_iter().next() else {
            bail!("selected changes contain a dependency cycle");
        };
        pending.remove(&next);
        ordered.push(next);
    }

    Ok(ordered)
}
