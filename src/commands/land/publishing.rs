use super::*;

/// Revalidate under the commit guards, authorize, move the target, and
/// publish the completion.
#[allow(clippy::too_many_arguments)]
pub(super) fn commit(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    pinned: Plan,
    observed: &serde_json::Value,
    mut intent: landing::Intent,
    started_at: chrono::DateTime<chrono::Utc>,
    composed_evidence: Option<super::super::gatekeeping::LandingEvidence>,
    mut stage_recorder: crate::verification_timing::LandingStageRecorder,
) -> Result<i32> {
    let attempt = intent.attempt.clone();
    let _authority = stage_recorder.time_lock(|| crate::replica::lock(store))?;
    if let Some(refusal) = crate::replica::integration_refusal(store)? {
        abandon(
            ctx,
            store,
            &attempt,
            &format!("integration authority: {refusal}"),
        )?;
        eprintln!("Cannot land: {refusal}");
        return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
    }
    let _target = stage_recorder.time_lock(|| store.lock_target(&pinned.target_branch))?;
    let _graph = stage_recorder.time_lock(|| store.lock_graph())?;
    let mut sorted: Vec<&String> = pinned
        .members
        .iter()
        .map(|member| &member.change_id)
        .collect();
    sorted.sort();
    let mut _transitions = Vec::new();
    for change_id in sorted {
        _transitions.push(stage_recorder.time_lock(|| store.lock_transition(change_id))?);
    }
    let _repository_events = stage_recorder.time_lock(|| store.lock_repository_events())?;

    let references: Vec<String> = pinned
        .members
        .iter()
        .map(|member| member.change_id.clone())
        .collect();
    let now = observe(ctx, store, &references, &pinned.target_branch)?;
    if let Some(field) = moved_observation(observed, &now) {
        abandon_locked(ctx, store, &attempt, &format!("stale-{field}"))?;
        bail!("{field} moved while landing {attempt} was gated; nothing closed, land again");
    }
    let mut fresh = match plan(
        ctx,
        store,
        &references,
        Some(&pinned.target_branch),
        args.debt.as_deref(),
        Some(&attempt),
        args.no_trailers,
    )? {
        Ok(fresh) => fresh,
        Err(refusal) => {
            abandon_locked(ctx, store, &attempt, &format!("stale: {}", refusal.message))?;
            eprintln!("Cannot land: {}; nothing closed", refusal.message);
            return Ok(refusal.code);
        }
    };
    // A plan does not replay or stamp; the head this attempt composed or
    // stamped is its own.
    if !intent.composed.is_empty() && fresh.plan.shape == pinned.shape {
        if fresh.plan.shape == Shape::Stack && fresh.plan.tree != pinned.tree {
            abandon_locked(ctx, store, &attempt, "stale-tree")?;
            bail!("tree moved while landing {attempt} was gated; nothing closed, land again");
        }
        fresh.plan.target_after = pinned.target_after.clone();
        fresh.plan.tree = pinned.tree.clone();
    }
    if let Some(field) = moved_field(&pinned, &fresh.plan)? {
        abandon_locked(ctx, store, &attempt, &format!("stale-{field}"))?;
        bail!("{field} moved while landing {attempt} was gated; nothing closed, land again");
    }
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("landing-revalidated")?;
    let plan = fresh.plan;
    let top_index = plan.members.len() - 1;
    let top_report = &fresh.reports[top_index];
    let top_state = &fresh.states[top_index];
    let selected_evidence = match &composed_evidence {
        Some(evidence) => SelectedEvidence::Composed(evidence.clone()),
        None => SelectedEvidence::Stack(reported_evidence(top_report)),
    };
    if let Some(BudgetRefusal::MissingReceipt(reason) | BudgetRefusal::Observed(reason)) =
        budget_refusal(&plan, top_state, &selected_evidence)
    {
        abandon_locked(ctx, store, &attempt, &reason)?;
        eprintln!("Cannot land: {reason}; nothing closed");
        return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
    }
    let mut gate_evidence: BTreeMap<String, String> = BTreeMap::new();
    if let Some(composed) = &composed_evidence {
        for member in &plan.members {
            for (name, identity) in &member.gates {
                if !composed.contains_key(&(name.clone(), identity.clone())) {
                    abandon_locked(
                        ctx,
                        store,
                        &attempt,
                        "a required gate has no evidence at the composed head",
                    )?;
                    eprintln!(
                        "Cannot land: gate {name} for {} has no evidence at the composed head; nothing closed",
                        member.change_id
                    );
                    return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
                }
            }
        }
        // Top-level summary retains one receipt per gate name, preferring the
        // top member's receipt while each member's authorization carries its own.
        for name in plan.gates.keys() {
            let receipt = plan
                .members
                .iter()
                .rev()
                .find_map(|member| {
                    member
                        .gates
                        .get(name)
                        .and_then(|identity| composed.get(&(name.clone(), identity.clone())))
                })
                .cloned();
            if let Some(receipt) = receipt {
                gate_evidence.insert(name.clone(), receipt);
            }
        }
    }
    for gate in top_report
        .gates
        .iter()
        .filter(|_| composed_evidence.is_none())
    {
        if !plan.gates.contains_key(&gate.name) {
            continue;
        }
        match (&gate.evidence_event_id, gate.green_at_head) {
            (Some(evidence), true) => {
                gate_evidence.insert(gate.name.clone(), evidence.clone());
            }
            _ => {
                abandon_locked(
                    ctx,
                    store,
                    &attempt,
                    "a required gate is not green at the top head",
                )?;
                eprintln!(
                    "Cannot land: gate {} is not green at the top head; nothing closed",
                    gate.name
                );
                return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
            }
        }
    }
    if let Some(missing) = plan
        .gates
        .keys()
        .find(|name| !gate_evidence.contains_key(*name))
    {
        abandon_locked(
            ctx,
            store,
            &attempt,
            "a required gate has no evidence at the top head",
        )?;
        eprintln!("Cannot land: gate {missing} has no evidence at the top head; nothing closed");
        return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
    }

    // The checkout the target is installed in, when one holds it.
    let checkout = gitio::worktree_for_branch(&ctx.cwd, &plan.target_branch)?;
    if let Some(path) = &checkout {
        let checkout = crate::integration::TargetCheckout {
            path: path.clone(),
            switch_from: None,
        };
        let refusal = (|| -> Result<()> {
            if gitio::fresh_read(|| gitio::head(path))? != plan.target_before {
                bail!("{} is not at {}", path.display(), plan.target_before);
            }
            super::super::gatekeeping::checkout_tracked_dirt(path)?;
            super::super::gatekeeping::checkout_writes(
                &checkout,
                &plan.target_before,
                Some(plan.installed_tree()),
            )
        })();
        if let Err(error) = refusal {
            abandon_locked(ctx, store, &attempt, &format!("target checkout: {error:#}"))?;
            return Err(error);
        }
    }
    for state in &fresh.states {
        if let Some(worktree) = state.worktree.as_deref() {
            crate::journal::promote_worktree_spool(ctx, std::path::Path::new(worktree));
        }
    }

    // Authorize: the exact completion and its basis are saved before the
    // target moves.
    // Planned against the change as its ledger holds it, not the projection
    // that already reads the planned declaration.
    let debts: Vec<Option<super::super::audit::DebtPlan>> = plan
        .members
        .iter()
        .map(|member| {
            member
                .planned_debt
                .as_ref()
                .map(|debt| {
                    let mut recorded = store.state(&member.change_id)?;
                    recorded.target_branch = plan.target_branch.clone();
                    match (debt.kind, &member.replayed_approval) {
                        (crate::model::DebtMissing::ReplayedUnread, Some(approval)) => {
                            let landed = intent
                                .composed
                                .iter()
                                .find(|composed| composed.change_id == member.change_id)
                                .context("a replayed member has a composed record")?;
                            super::super::audit::plan_replayed_debt(
                                ctx,
                                store,
                                &recorded,
                                &debt.reason,
                                crate::model::ReplayedRead {
                                    approval: approval.clone(),
                                    base: member.base.clone(),
                                    parent: landed.parent.clone(),
                                },
                            )
                        }
                        _ => super::super::audit::plan_debt(
                            ctx,
                            store,
                            &recorded,
                            &debt.reason,
                            None,
                            &super::super::audit::IneligibleInputs::default(),
                        ),
                    }
                })
                .transpose()
                .map(|plan| plan.filter(|plan| plan.restated_event_id().is_none()))
        })
        .collect::<Result<_>>()?;
    let reserved = debts.iter().filter(|debt| debt.is_some()).count() + plan.members.len() + 1;
    let lander = ctx
        .event(
            store,
            Store::REPOSITORY_SCOPE,
            Payload::LandingAbandoned {
                attempt: attempt.clone(),
                reason: String::new(),
            },
        )?
        .into_event();
    // Each member's own landed range: where its first commit was placed and
    // its last landed commit.
    let landed_range = |index: usize| -> (String, String) {
        let member = &plan.members[index];
        intent
            .composed
            .iter()
            .find(|composed| composed.change_id == member.change_id)
            .map(|composed| (composed.parent.clone(), composed.tip.clone()))
            .unwrap_or_else(|| (member.base.clone(), member.head.clone()))
    };
    let built = |ids: Vec<String>| -> Result<landing::Intent> {
        let mut ids = ids.into_iter();
        let mut debt_ids = Vec::new();
        for debt in &debts {
            debt_ids.push(debt.as_ref().map(|_| ids.next().expect("reserved")));
        }
        let closure_ids: Vec<String> = plan
            .members
            .iter()
            .map(|_| ids.next().expect("reserved"))
            .collect();
        let completion_id = ids.next().expect("reserved");
        let mut landed = Vec::new();
        for (index, member) in plan.members.iter().enumerate() {
            let state = &fresh.states[index];
            let report = &fresh.reports[index];
            let approval = crate::integration::approval(state, report, &member.patchset_id);
            let mut prerequisites = super::super::gatekeeping::prerequisite_closures(store, state)?;
            for prerequisite in &member.prerequisites {
                if prerequisite.satisfied_by != "landing" {
                    continue;
                }
                let position = plan
                    .members
                    .iter()
                    .position(|other| other.change_id == prerequisite.change_id)
                    .context("a landing prerequisite is a member")?;
                prerequisites.push(crate::model::PrerequisiteClosure {
                    change_id: prerequisite.change_id.clone(),
                    closure_event_id: closure_ids[position].clone(),
                    integrated_commit: Some(landed_range(position).1),
                    landing: Some(attempt.clone()),
                });
            }
            let selected_verdict_provenance = approval
                .verdict_event_id
                .as_ref()
                .and_then(|id| {
                    state
                        .verdicts
                        .iter()
                        .find(|verdict| &verdict.event_id == id)
                })
                .map(
                    |verdict| crate::import_authorization::SelectedVerdictProvenance {
                        origin_replica_id: verdict.origin_replica_id.clone(),
                        admission_provenance: state
                            .privilege_scope
                            .as_ref()
                            .map(|scope| scope.provenance(&verdict.event_id))
                            .unwrap_or("legacy-unknown")
                            .into(),
                        receipt: state
                            .privilege_scope
                            .as_ref()
                            .and_then(|scope| scope.admission_for(&verdict.event_id))
                            .cloned(),
                    },
                );
            let debt = match (&debts[index], &debt_ids[index]) {
                (Some(plan_debt), Some(event_id)) => match plan_debt.payload() {
                    Payload::DebtDeclared {
                        reason,
                        patchset_id,
                        missing,
                        coverage,
                        production,
                        ineligible,
                        replayed,
                        ..
                    } => Some(crate::model::LandedDebt {
                        event_id: event_id.clone(),
                        reason: reason.clone(),
                        patchset_id: patchset_id
                            .clone()
                            .unwrap_or_else(|| member.patchset_id.clone()),
                        missing: *missing,
                        coverage: coverage.clone(),
                        production: production.clone(),
                        ineligible: ineligible.clone(),
                        replayed: replayed.clone(),
                    }),
                    _ => None,
                },
                _ => None,
            };
            let declarations = fresh.declarations[index].clone();
            let (range_base, integrated_commit) = landed_range(index);
            let replayed_approval =
                if member.replayed_approval.is_some() && member.planned_debt.is_none() {
                    let carried = report.replayed_approval.as_ref();
                    Some(crate::model::ReplayedIdentical {
                        kind: crate::model::ReplayApprovalKind::ReplayedIdentical,
                        reviewed_patchset: carried.map_or_else(
                            || member.patchset_id.clone(),
                            |read| read.reviewed_patchset.clone(),
                        ),
                        reviewed_base: carried
                            .map_or_else(|| member.base.clone(), |read| read.reviewed_base.clone()),
                        replayed_base: range_base.clone(),
                    })
                } else {
                    report.replayed_approval.clone().filter(|_| {
                        approval.verdict_event_id.is_some() && !report.approval_waived_by_debt
                    })
                };
            let member_gate_evidence: BTreeMap<String, String> = member
                .gates
                .iter()
                .filter_map(|(name, identity)| {
                    composed_evidence
                        .as_ref()
                        .and_then(|composed| composed.get(&(name.clone(), identity.clone())))
                        .or_else(|| gate_evidence.get(name))
                        .map(|evidence| (name.clone(), evidence.clone()))
                })
                .collect();
            let mut member_gate_budget_authorizations = BTreeMap::new();
            for (name, constraint) in &member.gate_budgets {
                if constraint.budget_ms.is_none() && constraint.budget_mode.is_legacy() {
                    continue;
                }
                let Some(evidence_id) = member_gate_evidence.get(name) else {
                    continue;
                };
                let (outcome, timing) = top_state
                    .verifications
                    .iter()
                    .find(|receipt| &receipt.event_id == evidence_id)
                    .map(|receipt| {
                        (
                            crate::gate_budget::ExecutionOutcome::from_receipt(
                                receipt.result,
                                receipt.timed_out,
                            ),
                            &receipt.timing,
                        )
                    })
                    .or_else(|| {
                        top_report
                            .gates
                            .iter()
                            .find(|gate| &gate.name == name)
                            .map(|gate| {
                                (
                                    crate::gate_budget::ExecutionOutcome::completed_pass(),
                                    &gate.timing,
                                )
                            })
                    })
                    .with_context(|| {
                        format!(
                            "{}: gate {name}: selected receipt {evidence_id} missing when recording landing authorization",
                            member.change_id
                        )
                    })?;
                let decision = crate::gate_budget::decide_destination(
                    outcome,
                    &crate::gate_budget::DestinationBudgetPolicy {
                        budget_ms: constraint.budget_ms,
                        budget_sources: &constraint.sources,
                        mode: constraint.budget_mode,
                        mode_sources: &constraint.budget_mode_sources,
                        surface: crate::gate_budget::BudgetSurface::Integration,
                        suspension: crate::gate_suspension::current(
                            constraint.suspension.as_deref(),
                        ),
                    },
                    timing,
                );
                anyhow::ensure!(
                    decision.accepted(),
                    "{}: gate {name}: budget decision refused when recording landing authorization ({})",
                    member.change_id,
                    decision.basis.as_str()
                );
                member_gate_budget_authorizations.insert(
                    name.clone(),
                    crate::model::GateBudgetAuthorization::from_decision(&decision),
                );
            }
            landed.push(crate::model::LandedMember {
                change_id: member.change_id.clone(),
                closure_event_id: closure_ids[index].clone(),
                source_patchset_id: member.patchset_id.clone(),
                source_head: member.head.clone(),
                range_base,
                integrated_commit,
                authorization: crate::model::AuthorizationBasis {
                    reviewed_with_findings: report.reviewed_with_findings.clone(),
                    replayed_approval,
                    budget_rules: declarations.budget_rules,
                    selected_verdict_provenance,
                    verdict_event_id: approval.verdict_event_id,
                    external_verdict: approval.external_verdict,
                    verdict_provisional: approval.verdict_provisional,
                    gate_evidence: member_gate_evidence,
                    gate_budget_authorizations: member_gate_budget_authorizations,
                    prerequisites,
                    provisional_prerequisites: Vec::new(),
                    blocking_findings: report.open_blocking_findings.clone(),
                    holds: report
                        .holds
                        .iter()
                        .map(|hold| hold.hold_event_id.clone())
                        .collect(),
                    gates: declarations.gates,
                    policy: declarations.policy,
                    danger: Some(report.danger.clone()),
                    audit_debt_event_id: debt
                        .as_ref()
                        .map(|debt| debt.event_id.clone())
                        .or(approval.audit_debt_event_id),
                },
                debt,
            });
        }
        let mut completion = lander.clone();
        completion.event_id = completion_id;
        completion.created_at = chrono::Utc::now();
        completion.stamp_invocation();
        completion.payload = Payload::LandingCompleted {
            attempt: attempt.clone(),
            target_branch: plan.target_branch.clone(),
            target_before: plan.target_before.clone(),
            target_after: plan.after().to_string(),
            tree: plan.installed_tree().to_string(),
            gate_evidence: gate_evidence.clone(),
            members: landed,
            started_at: Some(started_at),
            stage_timings: stage_recorder.build().map(Box::new),
        };
        let mut authorized = intent.clone();
        authorized.phase = landing::Phase::Authorized;
        authorized.completion = Some(completion);
        Ok(authorized)
    };
    intent = store.reserve_landing_ids(reserved, built)?;
    crash_point("authorized");

    // Apply: the target and the applied ref move in one transaction.
    let target_ref = format!("refs/heads/{}", plan.target_branch);
    let applied = landing::applied_ref(&attempt);
    let ref_start = crate::verification_timing::monotonic_ns();
    if let Err(error) = gitio::update_refs(
        &ctx.cwd,
        &[
            gitio::RefUpdate {
                name: target_ref.clone(),
                old: plan.target_before.clone(),
                new: plan.after().to_string(),
            },
            gitio::RefUpdate {
                name: applied.clone(),
                old: gitio::absent_oid(plan.after()),
                new: plan.after().to_string(),
            },
        ],
    ) {
        abandon_locked(
            ctx,
            store,
            &attempt,
            &format!("target did not move: {error:#}"),
        )?;
        return Err(error.context("the target did not move; nothing closed"));
    }
    crash_point("moved");
    if let Err(error) = reconcile_checkout(
        &ctx.cwd,
        checkout.as_deref(),
        &plan.target_branch,
        &plan.target_before,
        plan.after(),
    ) {
        let rollback = gitio::update_refs(
            &ctx.cwd,
            &[
                gitio::RefUpdate {
                    name: target_ref,
                    old: plan.after().to_string(),
                    new: plan.target_before.clone(),
                },
                gitio::RefUpdate {
                    name: applied,
                    old: plan.after().to_string(),
                    new: gitio::absent_oid(plan.after()),
                },
            ],
        );
        return match rollback {
            Ok(()) => {
                abandon_locked(
                    ctx,
                    store,
                    &attempt,
                    &format!("checkout update failed: {error:#}"),
                )?;
                Err(error.context(
                    "the target checkout could not be updated; the target was \
                                   restored and nothing closed",
                ))
            }
            Err(rollback) => Err(error.context(format!(
                "the target checkout could not be updated and restoring the target failed \
                 ({rollback:#}); run `arc land --recover {attempt}`"
            ))),
        };
    }
    let ref_end = crate::verification_timing::monotonic_ns();
    stage_recorder.record_ref_update(ref_start, ref_end);
    if let Some(completion) = intent.completion.as_mut() {
        if let Payload::LandingCompleted { stage_timings, .. } = &mut completion.payload {
            *stage_timings = stage_recorder.build().map(Box::new);
        }
    }
    intent.phase = landing::Phase::Applied;
    store.write_landing_intent(&intent)?;
    crash_point("applied");
    publish(store, &mut intent)?;
    drop(_repository_events);
    record_baseline(ctx, store, &intent)?;
    drop(_transitions);
    drop(_graph);
    drop(_target);
    finish_with_cleanup(ctx, store, &intent, args.cleanup, args.discard, args.json)?;
    Ok(0)
}

/// Bring the target checkout to `after`, where it still holds `before`, and
/// confirm it. A checkout that holds neither is left alone and refused.
pub(super) fn reconcile_checkout(
    cwd: &std::path::Path,
    checkout: Option<&std::path::Path>,
    target: &str,
    before: &str,
    after: &str,
) -> Result<()> {
    let Some(path) = checkout else {
        return Ok(());
    };
    if gitio::fresh_read(|| gitio::current_branch(path))?.as_deref() != Some(target) {
        bail!("{} no longer holds {target}", path.display());
    }
    // Stat information alone must not read as a modified file.
    let _ = gitio::git(path, &["update-index", "-q", "--refresh"]);
    let index = gitio::git(path, &["write-tree"])?;
    let before_tree = gitio::commit_tree(cwd, before)?;
    let after_tree = gitio::commit_tree(cwd, after)?;
    let worktree_matches_index = gitio::git(path, &["diff-files", "--quiet"]).is_ok();
    if index == before_tree && worktree_matches_index {
        gitio::git(path, &["read-tree", "-u", "-m", before, after])?;
    } else if !(index == after_tree && worktree_matches_index) {
        bail!(
            "{} matches neither {} nor {}; reconcile it by hand",
            path.display(),
            crate::render::short_sha(before),
            crate::render::short_sha(after)
        );
    }
    if gitio::fresh_read(|| gitio::head(path))? != after
        || gitio::git(path, &["write-tree"])? != after_tree
        || gitio::dirt(path)?.tracked
    {
        bail!("{} did not come to {after}", path.display());
    }
    Ok(())
}

/// Append the saved completion and record that it is published.
pub(super) fn publish(store: &Store, intent: &mut landing::Intent) -> Result<()> {
    let completion = intent
        .completion
        .as_ref()
        .context("an applied landing intent holds its completion")?;
    store.publish_reserved_repository_event(completion)?;
    intent.phase = landing::Phase::Published;
    store.write_landing_intent(intent)
}

pub(super) fn record_baseline(ctx: &Ctx, store: &Store, intent: &landing::Intent) -> Result<()> {
    let completion = intent
        .completion
        .as_ref()
        .context("a published landing holds its completion")?;
    if let Some(member) = intent.members.last() {
        let state = store.state(&member.change_id)?;
        if let Err(error) = crate::base_pass::record(ctx, store, completion, &state, || {
            let mut declarations = ctx.declarations(&state)?.gates;
            for member in &intent.members {
                let member_state = store.state(&member.change_id)?;
                declarations.owe_also(
                    ctx.declarations(&member_state)?.gates,
                    "landing destination",
                    "landing member",
                );
            }
            Ok(declarations)
        }) {
            eprintln!("warning: landing recorded; baseline unavailable: {error:#}");
        }
    }
    Ok(())
}

/// Cleanup after publication: the applied ref, the intent, and each member's
/// retention pins.
pub(super) fn finish(ctx: &Ctx, store: &Store, intent: &landing::Intent) -> Result<()> {
    finish_with_cleanup(ctx, store, intent, None, None, false)
}

pub(super) fn finish_with_cleanup(
    ctx: &Ctx,
    store: &Store,
    intent: &landing::Intent,
    cleanup: Option<bool>,
    discard: Option<crate::style::Discard>,
    json: bool,
) -> Result<()> {
    let completion = intent
        .completion
        .as_ref()
        .context("a published landing intent holds its completion")?;
    println!(
        "landed: {} into {} ({} members)",
        crate::render::short_sha(intent.target_after.as_deref().unwrap_or_default()),
        intent.target_branch,
        intent.members.len()
    );
    println!("event: {}", completion.event_id);
    let mut landed_states = Vec::new();
    for member in &intent.members {
        if let Err(error) = super::super::gatekeeping::release_retention_refs(
            ctx,
            &member.change_id,
            Some(&member.head),
        ) {
            eprintln!(
                "warning: {} landed; retention cleanup failed: {error:#}",
                member.change_id
            );
        }
        if let Ok(state) = store.state(&member.change_id) {
            landed_states.push(state);
        }
    }
    super::super::gatekeeping::advise_plan_promotions_for(store, &landed_states);
    let landed_refs: Vec<&ChangeState> = landed_states.iter().collect();
    crate::host::t3::emit_settle_cues(&landed_refs, json);
    let applied = landing::applied_ref(&intent.attempt);
    if gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &applied))?.is_some() {
        gitio::delete_ref(&ctx.cwd, &applied)?;
    }
    release_pin(&ctx.cwd, &intent.attempt)?;
    store.clear_landing_intent(&intent.attempt)?;
    if cleanup == Some(true) {
        cleanup_landed_members(ctx, store, intent, discard);
    }
    Ok(())
}

pub(super) fn cleanup_landed_members(
    ctx: &Ctx,
    store: &Store,
    intent: &landing::Intent,
    discard: Option<crate::style::Discard>,
) {
    let flags = crate::style::StyleFlags {
        cleanup: Some(true),
        discard,
        ..Default::default()
    };
    let style = match crate::policy::load_at(&ctx.cwd, &intent.target_before)
        .and_then(|policy| crate::style::resolved_style_with_policy(&policy, flags))
    {
        Ok(resolved) => super::super::gatekeeping::CleanupStyle {
            enabled: resolved.cleanup(),
            discard: resolved.discard(),
            disposable: resolved.disposable(),
        },
        Err(error) => {
            eprintln!(
                "warning: landing recorded; cleanup policy unavailable at {}: {error:#}",
                crate::render::short_sha(&intent.target_before)
            );
            super::super::gatekeeping::CleanupStyle {
                enabled: true,
                discard: discard.unwrap_or(crate::style::Discard::Artifacts),
                disposable: Vec::new(),
            }
        }
    };
    if !style.enabled {
        return;
    }
    let target = gitio::primary_worktree(&ctx.cwd).unwrap_or_else(|_| ctx.cwd.clone());
    for member in &intent.members {
        let state = match store.state(&member.change_id) {
            Ok(state) => state,
            Err(error) => {
                eprintln!(
                    "warning: landing recorded; cleanup could not load {}: {error:#}",
                    member.change_id
                );
                continue;
            }
        };
        super::super::slots::release_change_slot(
            ctx,
            store,
            &state,
            intent.target_after.as_deref(),
            Some(&state.branch),
        );
        super::super::gatekeeping::cleanup_landed_member(ctx, &state, &target, &ctx.cwd, &style);
    }
}
