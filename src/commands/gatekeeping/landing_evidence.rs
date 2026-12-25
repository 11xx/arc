use super::*;
use crate::operation_println as println;

/// Run the required gates against the merge that would ship.
///
/// A change behind its target merges to content neither branch committed, so
/// nothing has been run against what would actually land. That content is
/// written as a commit, checked out on its own, gated there, and the evidence
/// is recorded against the tree — the coordinate the merge preserves and the
/// commit id does not. The target head is recorded beside it, because a merge
/// with a moved target is a different merge and this evidence is about the
/// earlier one.
///
/// `reuse` answers a gate from the evidence already recorded at that merged
/// tree instead of rerunning the gate that produced it.
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_against(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    st: &ChangeState,
    target: &str,
    note: Option<String>,
    reuse: bool,
    event: GateEvent,
    mut collector: Option<&mut crate::verification_timing::VerificationStageCollector>,
    admission_role: crate::exclusive::Role,
) -> Result<i32> {
    let mut selected = st.clone();
    selected.target_branch = target.to_string();
    let st = &selected;
    let declarations = ctx.declarations(st)?.gates;
    let _confinement = crate::confinement::Scope::new(&declarations.confine);
    let required = declarations.required_for_event(&st.profile, event);
    if required.is_empty() {
        println!(
            "no gates declared for profile {}; nothing was run (use `arc verify --command <cmd>` to record ad hoc verification); declare gates in .arc/gates.toml (see `arc guide gates`) so future runs verify automatically",
            st.profile
        );
        return Ok(0);
    }
    let selected_names: Vec<&str> = required.iter().map(|(name, _)| name.as_str()).collect();
    declarations.ensure_runnable(Some(&selected_names))?;
    if declarations.has_budgets() {
        store.adopt_budgets()?;
    }
    let target_head = gitio::branch_head(&ctx.cwd, target)
        .with_context(|| format!("cannot resolve target {target:?}"))?;
    let change_head = gitio::branch_head(&ctx.cwd, &st.branch)?;
    let merged_tree = gitio::merge_outcome(&ctx.cwd, &target_head, &change_head)?
        .tree
        .with_context(|| {
            format!(
                "merging {} into {target} conflicts textually, so there is no single tree to \
                 evaluate; rebase first",
                st.branch
            )
        })?;
    let synthesized = gitio::commit_tree_with_parents(
        &ctx.cwd,
        &merged_tree,
        &[&target_head, &change_head],
        "arc synthesized merge",
    )?;
    // The evidence about to be recorded names this commit and nothing else
    // refers to it, so without a ref it is collectable and the record would
    // cite content that is gone.
    gitio::update_ref(
        &ctx.cwd,
        &gitio::merge_retention_ref(change_id, &synthesized),
        &synthesized,
    )?;

    println!("merged tree: {merged_tree}");
    println!("synthesized merge: {synthesized}");

    let total = required.len();
    let run_id = start_verification_run_for_event(
        ctx,
        store,
        change_id,
        &synthesized,
        together::mode(&required),
        reuse,
        &required,
        event,
    )?;
    let answering = Answering {
        tree: &merged_tree,
        head: &change_head,
        label: "green at the merged tree",
        against_target: Some(&target_head),
        destination: status::CommitDestination::AgainstTarget(&target_head),
    };
    // A checkout exists only to run a command or a declared probe in, and a
    // probe reads the merged content: applicability is a property of the tree
    // that would ship. A declared probe therefore needs the checkout before
    // reuse can be decided; without one, a gate answered at this tree already
    // leaves nothing to run.
    let any_probe = required.iter().any(|(_, gate)| gate.environment.is_some());
    let answered_already = reuse && {
        let legacy_trees = status::legacy_evidence_trees(st, &ctx.cwd);
        let resolve_tree = |revision: &str| legacy_trees.get(revision).cloned();
        required.iter().all(|(name, gate)| {
            reusable_evidence_for_event(
                &ctx.cwd,
                st,
                name,
                gate,
                &answering,
                &resolve_tree,
                None,
                event,
            )
            .is_some()
        })
    };
    let mut _scratch = None;
    let mut scratch_ctx = None;
    if any_probe || !answered_already {
        let token = ulid::Ulid::new();
        let path = super::super::lifecycle::worktree_path_for(
            &ctx.cwd,
            &format!("{}-against-{}-{token}", st.slug, std::process::id()),
        )?;
        let scratch = ScratchWorktree::create(&ctx.cwd, path, &synthesized)?;
        if let Some(collector) = collector.as_deref_mut() {
            if let Some((start, end)) = scratch.hook_interval {
                collector.record_hook(Some(start), Some(end));
            }
            if let Some((start, end)) = scratch.preparation_interval {
                collector.record_prepare(Some(start), Some(end));
            }
        }
        _scratch = Some(scratch);
        scratch_ctx = _scratch
            .as_ref()
            .map(|scratch| ctx.with_cwd(scratch.path.clone()));
    }
    let probe_ctx = scratch_ctx.as_ref().unwrap_or(ctx);
    let environments = gate_environments(
        &probe_ctx.cwd,
        required.iter().map(|(name, gate)| (name.as_str(), *gate)),
    )?;
    let Partition {
        budget_refused,
        mut reused,
        delta_reuses,
        base_reuses,
        to_run,
    } = partition(
        probe_ctx,
        st,
        required,
        answering,
        &environments,
        event,
        reuse,
    );
    append_base_reuses(
        ctx,
        store,
        change_id,
        &run_id,
        &synthesized,
        &merged_tree,
        &base_reuses,
    )?;
    let base_names = base_reuses
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<BTreeSet<_>>();
    reused.extend(base_reuses.iter().map(|(name, witness)| {
        (
            name.clone(),
            crate::base_pass::execution(witness).event_id.clone(),
        )
    }));
    append_reuses(
        ctx,
        store,
        change_id,
        &run_id,
        &synthesized,
        &merged_tree,
        &reused
            .iter()
            .filter(|(name, _)| !base_names.contains(name))
            .cloned()
            .collect::<Vec<_>>(),
    )?;
    append_delta_reuses(
        ctx,
        store,
        change_id,
        &run_id,
        &synthesized,
        &merged_tree,
        &delta_reuses,
    )?;
    reused.extend(
        delta_reuses
            .iter()
            .map(|(name, source, _)| (name.clone(), source.clone())),
    );
    if let Some(collector) = collector.as_deref_mut() {
        collector.add_reused(reused.len() as u64);
    }

    let mut passed = reused.len() - budget_refused;
    let mut preparation_ms = _scratch
        .as_ref()
        .map_or(0, |scratch| scratch.preparation_ms);
    if !to_run.is_empty() {
        let scratch_ctx = scratch_ctx
            .as_ref()
            .context("a gate is left to run but its checkout was not created")?;
        passed += together::run_required(
            scratch_ctx,
            store,
            change_id,
            to_run,
            collector,
            |name, gate| VerificationInput {
                confine: gate.confine.clone(),
                timings: gate.timings.clone(),
                budget: Some(gate.declared_budget()),
                exclusive: crate::exclusive::Request::for_gate(gate)
                    .map(|request| request.with_role(admission_role)),
                env: crate::gate_trailers::GateCommandEnv::for_gate(gate),
                preparation_ms: std::mem::take(&mut preparation_ms),
                run_id: Some(run_id.clone()),
                probe: None,
                gate: Some(name.clone()),
                command: gate.command.clone(),
                timeout_seconds: gate.timeout,
                work_declaration: Some(gates::declaration_identity(gate)),
                declaration: gates::coverage_identity(gate),
                attested_result: None,
                tested_revision: Some(synthesized.clone()),
                execution_host: None,
                runner: None,
                environment_identity: declared_environment(&environments, gate).map(str::to_owned),
                note: note.clone(),
                falsification: None,
                against_target: Some(target_head.clone()),
                target_revision: None,
                landing: None,
            },
        )?;
    }
    println!("gates: {passed}/{total} pass at the merged tree");
    Ok(if passed == total { 0 } else { 1 })
}

/// Passing gate receipts keyed by `(gate_name, declaration_identity)`.
pub(crate) type LandingEvidence = BTreeMap<(String, String), String>;

/// The gates a composed landing runs once, at the commit it composed.
pub(crate) struct LandingGateRun<'a> {
    /// The member the run is recorded on.
    pub change_id: &'a str,
    /// Every gate obligation a member requires.
    pub gates: &'a [(String, gates::Gate)],
    pub commit: &'a str,
    pub tree: &'a str,
    /// A checkout holding `commit`, where every gate runs.
    pub checkout: &'a Path,
    pub attempt: &'a str,
    /// Preparation time already spent setting up `checkout` (carried onto the
    /// first executed gate receipt so `prepare_ms` stays accurate).
    pub preparation_ms: u64,
}

/// Partition gate obligations into sequential passes where each pass has unique
/// gate names so distinct `(gate_name, declaration_identity)` obligations run
/// cleanly without shadowing one another.
pub(crate) fn group_landing_passes<'a>(
    obligations: &'a [(String, gates::Gate)],
) -> Vec<Vec<(&'a String, &'a gates::Gate)>> {
    let mut passes: Vec<Vec<(&'a String, &'a gates::Gate)>> = Vec::new();
    for (name, gate) in obligations {
        if let Some(pass) = passes
            .iter_mut()
            .find(|pass| !pass.iter().any(|(existing, _)| *existing == name))
        {
            pass.push((name, gate));
        } else {
            passes.push(vec![(name, gate)]);
        }
    }
    passes
}

/// Run a composed landing's gate obligations in its checkout, recording
/// evidence on one member with the landing named. A pass already recorded at
/// the composed tree answers its obligation under the rule every run follows:
/// a tree-bound pass by tree, a commit-bound pass only at the composed commit,
/// and matching declaration identity (including declared gate trailers).
/// Returns the exit code and, per `(gate_name, declaration_identity)`, the
/// passing evidence that answers it at the composed commit.
pub(crate) fn verify_landing_head(
    ctx: &Ctx,
    store: &Store,
    run: LandingGateRun<'_>,
    collector: &mut crate::verification_timing::VerificationStageCollector,
) -> Result<(i32, LandingEvidence)> {
    let event = GateEvent::Integration;
    let checkout_ctx = ctx.with_cwd(run.checkout.to_path_buf());
    // The evidence about to be recorded cites the composed head, which a
    // failed attempt leaves on no branch: without a pin the record would
    // cite content that is gone, and no other store could import it.
    gitio::update_ref(
        &ctx.cwd,
        &gitio::landing_retention_ref(run.change_id, run.commit),
        run.commit,
    )?;
    let passes = group_landing_passes(run.gates);
    let answering = || Answering {
        tree: run.tree,
        head: run.commit,
        label: "green at the composed head",
        against_target: None,
        destination: status::CommitDestination::None,
    };
    let environments = gate_environments(
        run.checkout,
        run.gates.iter().map(|(name, gate)| (name.as_str(), gate)),
    )?;
    let mut failed = 0usize;
    let mut preparation_ms = run.preparation_ms;
    for required in &passes {
        let current_state = store.state(run.change_id)?;
        let run_id = start_verification_run_for_event(
            ctx,
            store,
            run.change_id,
            run.commit,
            together::mode(required),
            true,
            required,
            event,
        )?;
        let Partition {
            budget_refused,
            reused,
            delta_reuses,
            base_reuses,
            to_run,
        } = partition(
            &checkout_ctx,
            &current_state,
            required.clone(),
            answering(),
            &environments,
            event,
            true,
        );
        append_base_reuses(
            ctx,
            store,
            run.change_id,
            &run_id,
            run.commit,
            run.tree,
            &base_reuses,
        )?;
        append_reuses(
            ctx,
            store,
            run.change_id,
            &run_id,
            run.commit,
            run.tree,
            &reused,
        )?;
        append_delta_reuses(
            ctx,
            store,
            run.change_id,
            &run_id,
            run.commit,
            run.tree,
            &delta_reuses,
        )?;
        collector.add_reused((reused.len() + delta_reuses.len() + base_reuses.len()) as u64);
        let to_run_count = to_run.len();
        let passed = together::run_required(
            &checkout_ctx,
            store,
            run.change_id,
            to_run,
            Some(&mut *collector),
            |name, gate| VerificationInput {
                confine: gate.confine.clone(),
                timings: gate.timings.clone(),
                budget: Some(gate.declared_budget()),
                exclusive: crate::exclusive::Request::for_gate(gate)
                    .map(|request| request.with_role(crate::exclusive::Role::Landing)),
                env: crate::gate_trailers::GateCommandEnv::for_gate(gate),
                preparation_ms: std::mem::take(&mut preparation_ms),
                run_id: Some(run_id.clone()),
                probe: None,
                gate: Some(name.clone()),
                command: gate.command.clone(),
                timeout_seconds: gate.timeout,
                work_declaration: Some(gates::declaration_identity(gate)),
                declaration: gates::coverage_identity(gate),
                attested_result: None,
                tested_revision: Some(run.commit.to_string()),
                execution_host: None,
                runner: None,
                environment_identity: declared_environment(&environments, gate).map(str::to_owned),
                note: None,
                falsification: None,
                against_target: None,
                target_revision: None,
                landing: Some(run.attempt.to_string()),
            },
        )?;
        failed += budget_refused + to_run_count - passed;
    }
    let state = store.state(run.change_id)?;
    let legacy_trees = status::legacy_evidence_trees(&state, &ctx.cwd);
    let resolve_tree = |revision: &str| legacy_trees.get(revision).cloned();
    let mut evidence = BTreeMap::new();
    for (name, gate) in run.gates {
        if let Some(found) = reusable_evidence_for_event(
            &ctx.cwd,
            &state,
            name,
            gate,
            &answering(),
            &resolve_tree,
            declared_environment(&environments, gate),
            event,
        ) {
            evidence.insert(
                (name.clone(), gates::declaration_identity(gate)),
                found.event_id.clone(),
            );
        }
    }
    let total = run.gates.len();
    println!(
        "gates: {}/{total} pass at the composed head",
        total - failed.min(total)
    );
    let code = if failed == 0 && evidence.len() == total {
        0
    } else {
        1
    };
    Ok((code, evidence))
}

/// The checkout a gate run belongs in, when it is not the invoking one.
///
/// Gate evidence is counted at the change's head, so the tree a gate reads
/// has to be the change's own. A run started from another checkout of the
/// repository is redirected to the change's recorded worktree rather than
/// gating whatever that checkout happens to hold. `None` says the invoking
/// checkout is already the right one, including the case of a change that
/// records no worktree — there the head check speaks for itself.
///
/// A sandbox bounds the redirect: a recorded path outside the prefix is a
/// checkout arc will not run anything in, so it counts as none at all.
pub(super) fn gate_run_ctx(ctx: &Ctx, st: &ChangeState) -> Result<Option<Ctx>> {
    let Some(recorded) = st.worktree.as_deref().map(PathBuf::from) else {
        return Ok(None);
    };
    let toplevel = gitio::toplevel(&ctx.cwd)?;
    if config::resolved(&toplevel) == config::resolved(&recorded) {
        return Ok(None);
    }
    if let Some(prefix) = ctx.excluded_by_sandbox(&recorded)? {
        let change_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?;
        bail!(
            "{}'s recorded checkout {} lies outside the sandbox at {}, so its gates have \
             nowhere to run\n\
             tip: give it one inside the sandbox with `git worktree add {}/<name> {}`, or \
             record evidence arc did not run with `arc verify --attest --tested-revision \
             {change_head} ...`",
            st.change_id,
            recorded.display(),
            prefix.display(),
            prefix.display(),
            st.branch
        );
    }
    let checkout = gitio::toplevel(&recorded)
        .ok()
        .filter(|top| config::resolved(top) == config::resolved(&recorded));
    if checkout.is_none() {
        let change_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?;
        bail!(
            "{}'s worktree {} is not a checkout, so its gates have nowhere to run\n\
             tip: give it one with `git worktree add {} {}`, or record evidence arc did \
             not run with `arc verify --attest --tested-revision {change_head} ...`",
            st.change_id,
            recorded.display(),
            recorded.display(),
            st.branch
        );
    }
    println!("running in {} ({})", recorded.display(), st.change_id);
    Ok(Some(ctx.with_cwd(recorded)))
}

/// Whether evidence from this probe phase is counted at the change's head.
///
/// A total match rather than a `!=`: a phase added later must be classified
/// here deliberately instead of inheriting head treatment because it is not
/// `Baseline`.
pub(super) fn phase_counts_at_head(phase: ProbePhase) -> bool {
    match phase {
        // Baseline evidence is counted at the brief's base revision, which is
        // by design not the head.
        ProbePhase::Baseline => false,
        ProbePhase::Final => true,
    }
}

/// Warn when attested evidence names a revision status will never count.
///
/// Attestation is the caller's assertion about a run arc did not observe, so
/// arc takes the revision it is given rather than overruling it. But evidence
/// off the change head is ignored exactly as it is for a gate arc ran itself,
/// and saying nothing is what turns that into a trap.
pub(super) fn warn_if_attested_off_head(ctx: &Ctx, st: &state::ChangeState, tested_revision: &str) {
    let Ok(change_head) = gitio::branch_head(&ctx.cwd, &st.branch) else {
        eprintln!(
            "warning: cannot resolve {}'s branch {}, so whether this evidence will be counted \
             is unknown",
            st.change_id, st.branch
        );
        return;
    };
    if tested_revision != change_head {
        eprintln!(
            "warning: attested at {tested_revision}, which is not {}'s head ({change_head}); \
             status counts evidence only at the head, so this will not discharge the gate",
            st.change_id
        );
    }
}

/// Refuse to run a gate anywhere but at the change's own head.
///
/// Evidence is recorded at the head of whatever checkout the command ran in,
/// and status only counts evidence at the change's head. Recording it
/// elsewhere is therefore permanently ignored: `next_action` keeps answering
/// `run_gate:<name>`, and following that advice changes nothing. Refusing
/// before the command runs turns a loop that cannot be completed into one
/// step that can — and for a change with no checkout at all, names the two
/// ways to get one.
///
/// This function implements no exemption: every caller that reaches it is
/// recording evidence status counts at the head. Deciding what is exempt —
/// attested evidence, and a baseline probe — belongs at the call sites, which
/// know which kind of evidence they are about to record.
pub(super) fn ensure_at_change_head(ctx: &Ctx, st: &state::ChangeState) -> Result<()> {
    let change_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?;
    if gitio::fresh_read(|| gitio::head(&ctx.cwd))? == change_head {
        return Ok(());
    }
    // `worktree_for_branch` answers "who has the branch checked out", so a
    // worktree sitting detached on this branch's history answers None. That is
    // a checkout in the wrong state, not a missing one, and advising `worktree
    // add` beside it would be advice that cannot be followed.
    let recorded = st
        .worktree
        .as_deref()
        .map(std::path::Path::new)
        .filter(|recorded| config::resolved(&ctx.cwd).starts_with(config::resolved(recorded)));
    if let Some(recorded) = recorded {
        bail!(
            "{} lives in {} but that worktree's HEAD is not its branch head ({change_head}), so \
             gate evidence would be recorded where status will never count it\n\
             tip: `git -C {} checkout {}`",
            st.change_id,
            recorded.display(),
            recorded.display(),
            st.branch
        );
    }
    match gitio::worktree_for_branch(&ctx.cwd, &st.branch)? {
        Some(worktree) => bail!(
            "gate evidence would be recorded away from {}'s head, where status will never \
             count it\ntip: run this from {}",
            st.change_id,
            worktree.display()
        ),
        None => bail!(
            "{} has no checkout, so a gate run here would record evidence at the wrong \
             revision and status would never count it\n\
             tip: give it one with `git worktree add <path> {}`, or record evidence arc did \
             not run with `arc verify --attest --tested-revision {change_head} ...`",
            st.change_id,
            st.branch
        ),
    }
}

/// Whether the change's latest brief declares an acceptance probe by this name.
pub(super) fn brief_declares_probe(state: &state::ChangeState, name: &str) -> bool {
    state
        .latest_brief()
        .is_some_and(|brief| brief.acceptance_probes.iter().any(|p| p.name == name))
}

pub(super) fn start_verification_run(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    revision: &str,
    mode: VerificationRunMode,
    reuse: bool,
    gates: &[(&String, &gates::Gate)],
) -> Result<String> {
    start_verification_run_for_event(
        ctx,
        store,
        change_id,
        revision,
        mode,
        reuse,
        gates,
        GateEvent::Integration,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start_verification_run_for_event(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    revision: &str,
    mode: VerificationRunMode,
    reuse: bool,
    gates: &[(&String, &gates::Gate)],
    event: GateEvent,
) -> Result<String> {
    if gates.iter().any(|(_, gate)| gate.budget.is_some()) {
        store.adopt_budgets()?;
    }
    let _transition = store.lock_transition(change_id)?;
    let state = store.state(change_id)?;
    let payload = Payload::VerificationRunStarted {
        profile: Some(state.profile.clone()),
        event,
        revision: revision.to_owned(),
        mode,
        skip_green: reuse,
        gates: gates
            .iter()
            .map(|(name, gate)| VerificationRunGate {
                name: (*name).clone(),
                command: gate.command.clone(),
                timeout_seconds: gate.timeout,
            })
            .collect(),
    };
    ensure_append_allowed(&state, &payload)?;
    let mut event = ctx.event(store, change_id, payload)?;
    store.append_local_event(&mut event)?;
    Ok(event.event_id.clone())
}

/// The content a run answers for, and what it says when a gate is reused.
pub(super) struct Answering<'a> {
    pub(super) tree: &'a str,
    /// The change's head, which a commit-bound gate's evidence must name.
    pub(super) head: &'a str,
    pub(super) label: &'a str,
    /// The target head a synthesized merge of `head` was computed against.
    pub(super) against_target: Option<&'a str>,
    /// Destination context for commit-bound gate carry and provenance checks.
    pub(super) destination: status::CommitDestination<'a>,
}

/// Which of a run's gates are answered by evidence already recorded, and
/// which are left to run.
pub(super) struct Partition<'a> {
    pub(super) budget_refused: usize,
    pub(super) reused: Vec<(String, String)>,
    pub(super) delta_reuses: Vec<(String, String, DeltaSelection)>,
    pub(super) base_reuses: Vec<(String, crate::base_pass::Selected)>,
    pub(super) to_run: Vec<(&'a String, &'a gates::Gate)>,
}

/// Answer each gate from a pass already recorded for this content where one
/// exists, unless `reuse` is off, and print the gates that will not run.
///
/// `ctx` is the checkout holding that content: incremental reuse asks a
/// project selector about it, and a commit-bound gate's merge evidence is told
/// apart by its parents there.
pub(super) fn partition<'a>(
    ctx: &Ctx,
    st: &ChangeState,
    gates: Vec<(&'a String, &'a gates::Gate)>,
    answering: Answering<'_>,
    environments: &DeclaredEnvironments,
    event: GateEvent,
    reuse: bool,
) -> Partition<'a> {
    let mut partition = Partition {
        base_reuses: Vec::new(),
        budget_refused: 0,
        reused: Vec::new(),
        delta_reuses: Vec::new(),
        to_run: Vec::new(),
    };
    if !reuse {
        partition.to_run = gates;
        return partition;
    }
    let legacy_trees = status::legacy_evidence_trees(st, &ctx.cwd);
    let resolve_tree = |revision: &str| legacy_trees.get(revision).cloned();
    let declared_names = gates
        .iter()
        .map(|(name, _)| (*name).clone())
        .collect::<Vec<_>>();
    let mut deltas = BTreeMap::new();
    let baselines = (event == GateEvent::Integration
        && gates.iter().any(|(name, gate)| {
            gate.coverage.base_passes && crate::base_pass::unobserved(st, name)
        }))
    .then(|| ctx.store().ok())
    .flatten()
    .and_then(|store| crate::base_pass::sources(&ctx.cwd, &store, st, answering.head));
    let evaluated_revision = baselines
        .as_ref()
        .filter(|sources| !sources.is_empty())
        .and_then(|_| gitio::head(&ctx.cwd).ok());
    let clean =
        evaluated_revision.is_some() && gitio::is_clean_for_verification(&ctx.cwd).unwrap_or(false);
    for (name, gate) in gates {
        let _confinement = crate::confinement::Scope::new(&gate.confine);
        let environment = declared_environment(environments, gate);
        if let Some(evidence) = reusable_evidence_for_event(
            &ctx.cwd,
            st,
            name,
            gate,
            &answering,
            &resolve_tree,
            environment,
            event,
        ) {
            let decision = gate.destination_budget_decision(
                crate::gate_budget::ExecutionOutcome::from_receipt(
                    evidence.result,
                    evidence.timed_out,
                ),
                crate::gate_budget::BudgetSurface::Integration,
                &evidence.timing,
            );
            let judgement = decision.to_judgement();
            println!(
                "gate {name}: skipped ({}; declared by {})",
                if decision.accepted() {
                    answering.label
                } else {
                    "structurally eligible receipt"
                },
                gate.declared_by.join(", ")
            );
            if let Some(reason) = judgement.reason(&evidence.timing, &evidence.hostname) {
                println!("gate {name}: {reason}; rerun explicitly with --rerun");
                partition.budget_refused += 1;
            } else if let Some(warning) =
                crate::gate_budget::advisory_overrun_warning(&format!("gate {name}"), &judgement)
            {
                eprintln!("{warning}");
            }
            partition
                .reused
                .push((name.clone(), evidence.event_id.clone()));
        } else if let Some((source, mut delta)) = incremental_evidence(
            ctx,
            st,
            name,
            gate,
            answering.tree,
            &declared_names,
            &mut deltas,
            environment,
            event,
        ) {
            delta.against_target = answering.against_target.map(str::to_owned);
            println!(
                "gate {name}: skipped ({} proves unchanged scope from {})",
                if delta.selector == gates::PATH_SELECTOR {
                    "arc paths"
                } else {
                    "project selector"
                },
                delta.source_tree
            );
            if let Some(evidence) = st.verifications.iter().find(|e| e.event_id == source) {
                let judgement = gate.destination_budget_judgement(
                    crate::gate_budget::ExecutionOutcome::from_receipt(
                        evidence.result,
                        evidence.timed_out,
                    ),
                    crate::gate_budget::BudgetSurface::Integration,
                    &evidence.timing,
                );
                if let Some(reason) = judgement.reason(&evidence.timing, &evidence.hostname) {
                    println!("gate {name}: {reason}; rerun explicitly with --rerun");
                    partition.budget_refused += 1;
                } else if let Some(warning) = crate::gate_budget::advisory_overrun_warning(
                    &format!("gate {name}"),
                    &judgement,
                ) {
                    eprintln!("{warning}");
                }
            }
            partition.delta_reuses.push((name.clone(), source, delta));
        } else if let Some(witness) = baselines
            .as_ref()
            .filter(|_| crate::base_pass::unobserved(st, name))
            .and_then(|sources| sources.for_gate(name))
            .filter(|_| clean)
            .and_then(|source| {
                let paths = deltas
                    .entry(source.baseline.tree.clone())
                    .or_insert_with(|| {
                        gates::delta_paths(&ctx.cwd, &source.baseline.tree, answering.tree)
                    })
                    .as_deref()?;
                crate::base_pass::select(
                    st,
                    source,
                    name,
                    gate,
                    evaluated_revision.as_deref()?,
                    answering.tree,
                    answering.against_target,
                    environment,
                    paths,
                )
            })
        {
            let source_execution = crate::base_pass::execution(&witness);
            let timing = &source_execution.timing;
            let hostname = &source_execution.hostname;
            let judgement = gate.destination_budget_judgement(
                crate::gate_budget::ExecutionOutcome::completed_pass(),
                crate::gate_budget::BudgetSurface::Integration,
                timing,
            );
            if let Some(reason) = judgement.reason(timing, hostname) {
                println!("gate {name}: {reason}; rerun explicitly with --rerun");
                partition.budget_refused += 1;
            } else if let Some(warning) =
                crate::gate_budget::advisory_overrun_warning(&format!("gate {name}"), &judgement)
            {
                eprintln!("{warning}");
            }
            println!(
                "gate {name}: base pass from {} at {} (executed {})",
                witness.baseline_event_id,
                witness.baseline.revision,
                crate::base_pass::execution(&witness).created_at
            );
            partition.base_reuses.push((name.clone(), witness));
        } else {
            partition.to_run.push((name, gate));
        }
    }
    partition
}

/// The passing evidence a run reuses for `name` at the content it answers
/// for, if any.
///
/// Reuse is keyed the way readiness is: by tree, so a gate a run skips is a
/// gate status already counts as green whichever commit the run that answered
/// was against, and by commit as well for a gate bound to commits. Reuse is
/// reuse of a *run*: the recorded command must be the one declared now, and
/// evidence from another environment ran, but not here.
/// Only the newest evidence that applies is a candidate, because it is the
/// one readiness counts; an older pass never stands in for it. The reuse
/// event names the tree, and replay checks it against the content key the
/// evidence itself carries, so newest evidence keyed only by a revision is
/// rerun.
#[allow(clippy::too_many_arguments)]
pub(super) fn reusable_evidence_for_event<'a>(
    cwd: &Path,
    st: &'a ChangeState,
    name: &str,
    gate: &gates::Gate,
    answering: &Answering<'_>,
    resolve_tree: &dyn Fn(&str) -> Option<String>,
    environment: Option<&str>,
    event: GateEvent,
) -> Option<&'a state::VerificationEntry> {
    let tree = answering.tree;
    st.gate_evidence_at_tree_matching(name, tree, resolve_tree, |evidence| {
        state::verification_event(st, evidence) == event
            && status::answers_for_commit(
                evidence,
                gate,
                answering.head,
                answering.destination,
                &st.rewrites,
                Some(cwd),
            )
            && status::matches_declaration(evidence, gate)
            && status::matches_environment(evidence, gate, environment)
    })
    .filter(|evidence| {
        evidence.recorded_tree() == Some(tree)
            && evidence.green_at_head(st.eligible_dirty_tree_waiver())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn incremental_evidence(
    ctx: &Ctx,
    st: &ChangeState,
    name: &str,
    gate: &gates::Gate,
    tree: &str,
    declared_names: &[String],
    deltas: &mut BTreeMap<String, Option<Vec<String>>>,
    environment: Option<&str>,
    event: GateEvent,
) -> Option<(String, DeltaSelection)> {
    // A delta is a difference between trees, which says nothing about the
    // commits a commit-bound gate reads.
    if event != GateEvent::Integration || gate.binds == gates::Binding::Commit {
        return None;
    }
    if gate.selector.is_none() && !gate.coverage.enabled() {
        return None;
    }
    let head = gitio::fresh_read(|| gitio::head(&ctx.cwd)).ok()?;
    if gitio::commit_tree(&ctx.cwd, &head).ok()?.as_str() != tree
        || !gitio::is_clean_for_verification(&ctx.cwd).ok()?
    {
        return None;
    }
    let source = st.verifications.iter().rev().find(|evidence| {
        evidence.gate.as_deref() == Some(name)
            && state::verification_event(st, evidence) == event
            && status::matches_declaration(evidence, gate)
    })?;
    if !source.green_at_head(None) || !status::matches_environment(source, gate, environment) {
        return None;
    }
    let source_tree = source.recorded_tree()?;
    if source_tree == tree {
        return None;
    }
    let paths = deltas
        .entry(source_tree.to_owned())
        .or_insert_with(|| gates::delta_paths(&ctx.cwd, source_tree, tree))
        .as_deref()?;
    let delta = gates::select_delta(
        &ctx.cwd,
        gate,
        name,
        source_tree,
        tree,
        declared_names,
        paths,
    )?;
    if gitio::fresh_read(|| gitio::head(&ctx.cwd)).ok()? != head
        || !gitio::is_clean_for_verification(&ctx.cwd).ok()?
    {
        return None;
    }
    Some((source.event_id.clone(), delta))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_base_reuses(
    ctx: &Ctx,
    store: &Store,
    change: &str,
    run: &str,
    revision: &str,
    tree: &str,
    reuses: &[(String, crate::base_pass::Selected)],
) -> Result<()> {
    if reuses.is_empty() {
        return Ok(());
    }
    store.adopt_base_passes()?;
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("base-pass-before-append")?;
    let _transition = store.lock_transition(change)?;
    let state = store.state(change)?;
    if reuses
        .iter()
        .any(|(gate, _)| !crate::base_pass::unobserved(&state, gate))
    {
        bail!("base pass cannot displace another verification observation; run gates with --rerun");
    }
    let mut checked = BTreeSet::new();
    let mut pinned = BTreeSet::new();
    for (gate, witness) in reuses {
        if checked.insert(witness.git_subject()) {
            crate::base_pass::validate_git(&ctx.cwd, witness, &witness.baseline)?;
        }
        for commit in std::iter::once(witness.baseline.revision.as_str()).chain(
            witness
                .baseline
                .gates
                .values()
                .map(|entry| entry.execution.revision.as_str()),
        ) {
            if pinned.insert((witness.baseline_event_id.clone(), commit)) {
                gitio::update_ref(
                    &ctx.cwd,
                    &gitio::retained_ref(change, &witness.baseline_event_id, commit),
                    commit,
                )?;
            }
        }
        let payload = Payload::VerificationBaseReused {
            run_id: run.into(),
            gate: gate.clone(),
            revision: revision.into(),
            tree: tree.into(),
            witness: Box::new(witness.witness.clone()),
        };
        let mut event = ctx.event(store, change, payload)?;
        store.append_local_event(&mut event)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_delta_reuses(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    run_id: &str,
    revision: &str,
    tree: &str,
    reused: &[(String, String, DeltaSelection)],
) -> Result<()> {
    if reused.is_empty() {
        return Ok(());
    }
    let _transition = store.lock_transition(change_id)?;
    let state = store.state(change_id)?;
    for (gate, source, delta) in reused {
        let payload = Payload::VerificationReused {
            run_id: run_id.to_owned(),
            gate: gate.clone(),
            revision: revision.to_owned(),
            tree: Some(tree.to_owned()),
            evidence_event_id: source.clone(),
            delta: Some(delta.clone()),
        };
        ensure_append_allowed(&state, &payload)?;
        let mut event = ctx.event(store, change_id, payload)?;
        store.append_local_event(&mut event)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_reuses(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    run_id: &str,
    revision: &str,
    tree: &str,
    reused: &[(String, String)],
) -> Result<()> {
    if reused.is_empty() {
        return Ok(());
    }
    let _transition = store.lock_transition(change_id)?;
    let events = store.load_events(change_id)?;
    let mut state = store.project_state(&events, &store.rewrites()?)?;
    crate::replica::localize_change(&store.repository_id, &events, &mut state);
    for (gate, evidence_event_id) in reused {
        let payload = Payload::VerificationReused {
            run_id: run_id.to_owned(),
            gate: gate.clone(),
            revision: revision.to_owned(),
            tree: Some(tree.to_owned()),
            evidence_event_id: evidence_event_id.clone(),
            delta: None,
        };
        ensure_append_allowed(&state, &payload)?;
        let mut event = ctx.event(store, change_id, payload)?;
        store.append_local_event(&mut event)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn snapshot_with_verify(
    ctx: &Ctx,
    reference: &str,
    base: Option<String>,
    brief_version: Option<usize>,
    verify_requested: bool,
    gates: Vec<String>,
    all: bool,
    rerun: bool,
    contributors: Option<Vec<String>>,
    solo: bool,
    journal_refs: Vec<String>,
    thread: Option<String>,
    squash: bool,
    message: Option<String>,
) -> Result<i32> {
    if !verify_requested && (!gates.is_empty() || all || rerun) {
        bail!("--gate, --all and --rerun require --verify");
    }
    if all && !gates.is_empty() {
        bail!("--all cannot be combined with --gate");
    }
    if !gates.is_empty() {
        let unique = gates.iter().collect::<BTreeSet<_>>();
        if unique.len() != gates.len() {
            bail!("--gate values must be unique within one verification run");
        }
        let store = ctx.store()?;
        let (_, st) = ctx.load_state(&store, reference)?;
        let declarations = ctx.declarations(&st)?.gates;
        for name in &gates {
            if !declarations.gates.contains_key(name) {
                bail!("gate {name:?} not declared in .arc/gates.toml");
            }
        }
    }
    if squash {
        let message = message.as_deref().context("--squash requires --message")?;
        super::super::squash::squash_for_snapshot(
            ctx,
            reference,
            message,
            brief_version,
            contributors,
            solo,
            journal_refs,
            thread,
        )?;
    } else {
        super::super::review::snapshot(
            ctx,
            reference,
            base,
            brief_version,
            contributors,
            solo,
            journal_refs,
            thread,
        )?;
    }
    verify_recorded(ctx, reference, verify_requested, gates, all, rerun)
}
