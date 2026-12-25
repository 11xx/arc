use super::*;
use crate::operation_println as println;

/// The verification `snapshot --verify` runs once the patchset is recorded:
/// every required gate, or the named ones, each answered by a pass already
/// recorded for this tree unless `rerun` is set.
pub(super) fn verify_recorded(
    ctx: &Ctx,
    reference: &str,
    verify_requested: bool,
    gates: Vec<String>,
    all: bool,
    rerun: bool,
) -> Result<i32> {
    if !verify_requested {
        return Ok(0);
    }
    if all || gates.is_empty() {
        return verify(
            ctx,
            reference,
            VerifyArgs {
                event: None,
                all: true,
                parallel: false,
                rerun,
                gate: None,
                command: None,
                probe: None,
                brief_version: None,
                probe_phase: None,
                attest: false,
                after_integration: false,
                result: None,
                tested_revision: None,
                execution_host: None,
                runner: None,
                environment: None,
                note: None,
                waive_dirty: None,
                falsified_by: None,
                predicted: None,
                against: None,
                dry_run: false,
                json: false,
                bypass: None,
                landing: None,
            },
        );
    }
    if gates.len() > 1 {
        let unique = gates.iter().collect::<BTreeSet<_>>();
        if unique.len() != gates.len() {
            bail!("--gate values must be unique within one verification run");
        }
        let store = ctx.store()?;
        let (change_id, st) = ctx.load_state(&store, reference)?;
        let redirected = gate_run_ctx(ctx, &st)?;
        let run_ctx = redirected.as_ref().unwrap_or(ctx);
        let declarations = ctx.declarations(&st)?.gates;
        let selected = gates
            .iter()
            .map(|name| {
                declarations
                    .gates
                    .get_key_value(name)
                    .with_context(|| format!("gate {name:?} not declared in .arc/gates.toml"))
            })
            .collect::<Result<Vec<_>>>()?;
        let selected_names: Vec<&str> = selected.iter().map(|(name, _)| name.as_str()).collect();
        declarations.ensure_runnable(Some(&selected_names))?;
        if declarations.has_budgets() {
            store.adopt_budgets()?;
        }
        let revision = gitio::head(&run_ctx.cwd)?;
        let tree = gitio::commit_tree(&run_ctx.cwd, &revision)?;
        let run_id = start_verification_run(
            run_ctx,
            &store,
            &change_id,
            &revision,
            VerificationRunMode::Sequential,
            !rerun,
            &selected,
        )?;
        let environments = gate_environments(
            &run_ctx.cwd,
            selected.iter().map(|(name, gate)| (name.as_str(), *gate)),
        )?;
        let total = selected.len();
        let target_head = gitio::branch_head(&run_ctx.cwd, &st.target_branch).ok();
        let Partition {
            budget_refused,
            reused,
            delta_reuses,
            base_reuses,
            to_run,
        } = partition(
            run_ctx,
            &st,
            selected,
            Answering {
                tree: &tree,
                head: &revision,
                label: "green at head",
                against_target: None,
                destination: status::CommitDestination::Target(target_head.as_deref()),
            },
            &environments,
            GateEvent::Integration,
            !rerun,
        );
        append_base_reuses(
            ctx,
            &store,
            &change_id,
            &run_id,
            &revision,
            &tree,
            &base_reuses,
        )?;
        append_reuses(ctx, &store, &change_id, &run_id, &revision, &tree, &reused)?;
        append_delta_reuses(
            ctx,
            &store,
            &change_id,
            &run_id,
            &revision,
            &tree,
            &delta_reuses,
        )?;
        let mut passed = reused.len() + delta_reuses.len() + base_reuses.len() - budget_refused;
        for (name, gate) in to_run {
            let code = record_verification(
                run_ctx,
                &store,
                &change_id,
                VerificationInput {
                    confine: gate.confine.clone(),
                    timings: gate.timings.clone(),
                    budget: Some(gate.declared_budget()),
                    exclusive: crate::exclusive::Request::for_gate(gate),
                    env: crate::gate_trailers::GateCommandEnv::for_gate(gate),
                    preparation_ms: 0,
                    run_id: Some(run_id.clone()),
                    probe: None,
                    gate: Some(name.clone()),
                    command: gate.command.clone(),
                    timeout_seconds: gate.timeout,
                    work_declaration: Some(gates::declaration_identity(gate)),
                    declaration: gates::coverage_identity(gate),
                    attested_result: None,
                    tested_revision: None,
                    execution_host: None,
                    runner: None,
                    environment_identity: declared_environment(&environments, gate)
                        .map(str::to_owned),
                    note: None,
                    falsification: None,
                    against_target: None,
                    target_revision: target_head.clone(),
                    landing: None,
                },
            )?;
            if code == 0 {
                passed += 1;
            }
        }
        println!("gates: {passed}/{total} pass");
        return Ok(if passed == total { 0 } else { 1 });
    }
    let total = gates.len();
    let mut passed = 0;
    for gate in gates {
        let code = verify(
            ctx,
            reference,
            VerifyArgs {
                event: None,
                all: false,
                parallel: false,
                rerun,
                gate: Some(gate),
                command: None,
                probe: None,
                brief_version: None,
                probe_phase: None,
                attest: false,
                after_integration: false,
                result: None,
                tested_revision: None,
                execution_host: None,
                runner: None,
                environment: None,
                note: None,
                waive_dirty: None,
                falsified_by: None,
                predicted: None,
                against: None,
                dry_run: false,
                json: false,
                bypass: None,
                landing: None,
            },
        )?;
        if code == 0 {
            passed += 1;
        }
    }
    println!("gates: {passed}/{total} pass");
    Ok(if passed == total { 0 } else { 1 })
}

pub fn done(
    ctx: &Ctx,
    reference: &str,
    contributors: Option<Vec<String>>,
    solo: bool,
    journal_refs: Vec<String>,
    thread: Option<String>,
) -> Result<i32> {
    // An input the snapshot would refuse refuses before the claim's stage
    // moves.
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let request = super::super::review::SnapshotRequest::validate(
        ctx,
        &store,
        &change_id,
        contributors,
        solo,
        &journal_refs,
        thread,
    )?;
    if super::super::claims::owns_live_claim(ctx, reference)? {
        let code =
            super::super::claims::stage(ctx, reference, StageArg::Verifying, None, None, false)?;
        if code != 0 {
            return Ok(code);
        }
    }
    super::super::review::record_snapshot(ctx, &store, &change_id, None, None, request)?;
    // A profile with no declared gate has nothing to run. Reporting the check
    // state is still the whole point of `done`, and the state says plainly
    // that nothing was evaluated, so a green never stands in for a gate
    // nobody declared.
    let (_, st) = ctx.load_state(&store, reference)?;
    let declarations = ctx.declarations(&st)?.gates;
    let required = declarations.required_for(&st.profile);
    if required.is_empty() {
        println!(
            "no gates declared for profile {}; nothing was run",
            st.profile
        );
    } else {
        let _ = verify(
            ctx,
            reference,
            VerifyArgs {
                event: None,
                all: true,
                parallel: false,
                rerun: false,
                gate: None,
                command: None,
                probe: None,
                brief_version: None,
                probe_phase: None,
                attest: false,
                after_integration: false,
                result: None,
                tested_revision: None,
                execution_host: None,
                runner: None,
                environment: None,
                note: None,
                waive_dirty: None,
                falsified_by: None,
                predicted: None,
                against: None,
                dry_run: false,
                json: false,
                bypass: None,
                landing: None,
            },
        )?;
    }
    check(ctx, reference, false, false, None)
}
