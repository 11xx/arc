use super::*;
use crate::operation_println as println;

pub struct VerifyArgs {
    pub event: Option<GateEvent>,
    pub all: bool,
    pub parallel: bool,
    /// Run declared gates even where a pass at this tree would answer.
    pub rerun: bool,
    pub gate: Option<String>,
    pub command: Option<String>,
    pub probe: Option<String>,
    pub brief_version: Option<usize>,
    pub probe_phase: Option<ProbePhase>,
    pub attest: bool,
    /// Record the attestation as a receipt for an integrated change's
    /// shipped tree rather than as gate evidence.
    pub after_integration: bool,
    pub result: Option<VerifyResult>,
    pub tested_revision: Option<String>,
    pub execution_host: Option<String>,
    pub runner: Option<String>,
    pub environment: Option<String>,
    pub note: Option<String>,
    pub waive_dirty: Option<String>,
    pub falsified_by: Option<String>,
    pub predicted: Option<String>,
    pub against: Option<String>,
    pub dry_run: bool,
    pub json: bool,
    pub bypass: Option<String>,
    /// The landing attempt a whole-set run gates, recorded on its evidence.
    pub landing: Option<String>,
}

pub(super) struct VerificationInput {
    pub(super) work_declaration: Option<String>,
    pub(super) confine: Option<crate::confinement::Declaration>,
    pub(super) timings: Option<String>,
    pub(super) declaration: Option<String>,
    pub(super) budget: Option<crate::gate_budget::Declared>,
    pub(super) exclusive: Option<crate::exclusive::Request>,
    pub(super) env: crate::gate_trailers::GateCommandEnv,
    pub(super) preparation_ms: u64,
    pub(super) run_id: Option<String>,
    pub(super) probe: Option<ProbeEvidenceRef>,
    pub(super) gate: Option<String>,
    pub(super) command: String,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) attested_result: Option<VerifyResult>,
    pub(super) tested_revision: Option<String>,
    pub(super) execution_host: Option<String>,
    pub(super) runner: Option<String>,
    /// The environment identity the evidence carries: the digest an attested
    /// caller supplied, or the digest the gate's declared probe produced at
    /// the checkout the command ran in. `None` for a check that declares no
    /// environment probe.
    pub(super) environment_identity: Option<String>,
    pub(super) note: Option<String>,
    pub(super) falsification: Option<Falsification>,
    /// The target head a synthesized merge was computed against, on a run
    /// evaluating that merge rather than a commit either branch holds.
    pub(super) against_target: Option<String>,
    /// The change's target branch head observed for a direct (non-merge) run.
    pub(super) target_revision: Option<String>,
    /// The landing attempt this run gates.
    pub(super) landing: Option<String>,
}

pub(super) struct CompletedVerification {
    pub(super) display_budget: Option<Box<crate::gate_budget::BudgetJudgement>>,
    pub(super) declaration: Option<String>,
    pub(super) run_id: Option<String>,
    pub(super) probe: Option<ProbeEvidenceRef>,
    pub(super) gate: Option<String>,
    pub(super) command: String,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) revision: String,
    pub(super) result: VerifyResult,
    pub(super) exit_code: Option<i32>,
    pub(super) duration_ms: Option<u64>,
    pub(super) timing: crate::verification_timing::VerificationTiming,
    pub(super) output_tail: Option<String>,
    pub(super) output_artifact: Option<crate::verification_output::OutputArtifact>,
    pub(super) timed_out: bool,
    pub(super) hostname: String,
    pub(super) attested: bool,
    pub(super) runner: Option<String>,
    pub(super) environment_identity: Option<String>,
    pub(super) note: Option<String>,
    pub(super) falsification: Option<Falsification>,
    pub(super) tested_tree: Option<String>,
    pub(super) worktree_dirty: Option<bool>,
    pub(super) worktree_dirty_tracked: Option<bool>,
    pub(super) worktree_dirty_untracked: Option<bool>,
    pub(super) tree_moved: bool,
    pub(super) parallel_batch: bool,
    pub(super) against_target: Option<String>,
    pub(super) target_revision: Option<String>,
    pub(super) landing: Option<String>,
    pub(super) intervals: crate::verification_timing::GateRunIntervals,
}

pub fn verify(ctx: &Ctx, reference: &str, args: VerifyArgs) -> Result<i32> {
    verify_with_landing_and_role(ctx, reference, args, None, None, None)
}

/// Verify a change with an explicit exclusive-admission role (e.g. acceptance).
pub(crate) fn verify_with_role(
    ctx: &Ctx,
    reference: &str,
    args: VerifyArgs,
    role: crate::exclusive::Role,
) -> Result<i32> {
    verify_with_landing_and_role(ctx, reference, args, None, None, Some(role))
}

/// Verify a stack against the destination and gate union pinned by its plan.
pub(crate) fn verify_landing_stack(
    ctx: &Ctx,
    reference: &str,
    args: VerifyArgs,
    target: &str,
    gates: &[(String, gates::Gate)],
    collector: &mut crate::verification_timing::VerificationStageCollector,
) -> Result<i32> {
    verify_with_landing_and_role(
        ctx,
        reference,
        args,
        Some((target, gates)),
        Some(collector),
        Some(crate::exclusive::Role::Landing),
    )
}

pub(super) fn verify_with_landing_and_role(
    ctx: &Ctx,
    reference: &str,
    args: VerifyArgs,
    landing_gates: Option<(&str, &[(String, gates::Gate)])>,
    mut collector: Option<&mut crate::verification_timing::VerificationStageCollector>,
    explicit_role: Option<crate::exclusive::Role>,
) -> Result<i32> {
    let VerifyArgs {
        event,
        all,
        parallel,
        rerun,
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
        landing,
    } = args;
    let admission_role = explicit_role.unwrap_or_else(|| {
        if landing.is_some() || landing_gates.is_some() {
            crate::exclusive::Role::Landing
        } else {
            crate::exclusive::Role::Implementation
        }
    });
    if bypass.is_some() {
        bail!("{}", gates::BYPASS_RETIRED);
    }
    if json && !dry_run {
        bail!("--json requires --dry-run");
    }
    if dry_run
        && (attest
            || after_integration
            || waive_dirty.is_some()
            || probe.is_some()
            || command.is_some())
    {
        bail!(
            "--dry-run previews declared gate selection (--all, --gate, or --against) and \
             cannot be combined with --command, --probe, --attest, --after-integration, or \
             --waive-dirty"
        );
    }
    // A receipt is a check somebody else ran against what shipped. Arc has
    // nothing left to run it in, and the flags that select gate sets, excuse
    // dirt, or answer a failure all describe evidence a decision can count.
    if after_integration {
        if !attest {
            bail!(
                "--after-integration records a check arc did not run, so it requires --attest \
                 with --result, --tested-revision, --execution-host, and --runner"
            );
        }
        if probe.is_some() || waive_dirty.is_some() || falsified_by.is_some() {
            bail!(
                "--after-integration records one gate or command, so it cannot be combined \
                 with --probe, --waive-dirty, or --falsified-by"
            );
        }
    }
    if event.is_some() && !all && against.is_none() {
        bail!("--event requires --all or --against");
    }
    let event = event.unwrap_or_default();
    if all
        && (gate.is_some()
            || command.is_some()
            || probe.is_some()
            || brief_version.is_some()
            || probe_phase.is_some()
            || attest
            || result.is_some()
            || tested_revision.is_some()
            || execution_host.is_some()
            || runner.is_some())
    {
        bail!(
            "--all cannot be combined with --gate, --command, --probe, --brief-version, \
             --probe-phase, --attest, --result, --tested-revision, --execution-host, or --runner"
        );
    }
    if all && (falsified_by.is_some() || predicted.is_some()) {
        bail!(
            "--falsified-by and --predicted cannot be combined with --all: a falsification \
             answers one check, and a batch runs several"
        );
    }
    // The reference without the reason records that something failed and not
    // why it was expected to; the reason without the reference is an
    // unsupported claim. Neither half is evidence on its own.
    let falsified_by = match (falsified_by, predicted) {
        (Some(event_id), Some(reason)) => {
            let reason = reason.trim().to_string();
            if reason.is_empty() {
                bail!("--predicted must state why the check was expected to fail");
            }
            Some((event_id, reason))
        }
        (Some(_), None) => bail!("--falsified-by requires --predicted <reason>"),
        (None, Some(_)) => bail!("--predicted requires --falsified-by <event-id>"),
        (None, None) => None,
    };
    // Evaluating a merge is a whole-gate-set question about content that is
    // on no branch, so the flags naming one check, asserting a result arc did
    // not observe, or describing this worktree have nothing to select or
    // excuse there.
    if against.is_some()
        && (gate.is_some()
            || command.is_some()
            || probe.is_some()
            || attest
            || parallel
            || waive_dirty.is_some()
            || falsified_by.is_some())
    {
        bail!(
            "--against runs the required gate set on a synthesized merge, so it cannot \
             be combined with --gate, --command, --probe, --attest, --parallel, \
             --waive-dirty, or --falsified-by"
        );
    }
    if parallel && !all {
        bail!("--parallel requires --all");
    }
    // Parallel verification runs each gate in its own clean detached worktree
    // at HEAD, so a dirty-tree waiver has no uncommitted tree to excuse.
    if parallel && waive_dirty.is_some() {
        bail!(
            "--waive-dirty cannot be combined with --parallel: parallel verification runs \
             each gate in an isolated clean worktree at HEAD and requires a clean change \
             worktree. Run the gates sequentially to waive."
        );
    }
    // Only a declared gate arc runs itself has a pass to reuse.
    if rerun && (attest || command.is_some() || probe.is_some()) {
        bail!(
            "--rerun forces a declared gate to run where a pass would be reused, so it cannot \
             be combined with --attest, --command, or --probe"
        );
    }
    let reuse = !rerun;
    if probe.is_some() && (gate.is_some() || command.is_some()) {
        bail!("--probe is mutually exclusive with --gate and --command");
    }
    if probe.is_none() && (brief_version.is_some() || probe_phase.is_some()) {
        bail!("--brief-version and --probe-phase require --probe");
    }
    // --attest records evidence arc did not observe (so it needs the caller's
    // --result); without it arc runs the command and observing --result is a bug.
    if attest {
        let missing: Vec<&str> = [
            (result.is_none(), "--result pass|fail"),
            (tested_revision.is_none(), "--tested-revision <REV>"),
            (execution_host.is_none(), "--execution-host <VALUE>"),
            (runner.is_none(), "--runner <VALUE>"),
        ]
        .into_iter()
        .filter_map(|(absent, flag)| absent.then_some(flag))
        .collect();
        if !missing.is_empty() {
            bail!("--attest requires {}", missing.join(", "));
        }
    }
    let attested_result = match (attest, result) {
        (true, Some(result)) => Some(result),
        (true, None) => unreachable!("checked with the other attestation fields"),
        (false, Some(_)) => bail!("--result is only valid with --attest"),
        (false, None) => None,
    };
    // A locally observed run learns its environment from the gate's declared
    // probe; only an attested run has an environment arc cannot observe.
    if environment.is_some() && !attest {
        bail!("--environment is only valid with --attest");
    }
    let (tested_revision, execution_host, runner) = if attest {
        let tested_revision =
            tested_revision.context("--attest requires --tested-revision <REV>")?;
        let execution_host = nonempty_attestation_value(execution_host, "--execution-host")?;
        let runner = nonempty_attestation_value(runner, "--runner")?;
        (
            Some(gitio::fresh_read(|| {
                gitio::rev_parse(&ctx.cwd, &tested_revision)
            })?),
            Some(execution_host),
            Some(runner),
        )
    } else {
        if tested_revision.is_some() || execution_host.is_some() || runner.is_some() {
            bail!("--tested-revision, --execution-host, and --runner are only valid with --attest");
        }
        (None, None, None)
    };
    let store = ctx.store()?;
    if dry_run {
        return verify_dry_run(
            ctx,
            &store,
            reference,
            landing_gates,
            event,
            all,
            parallel,
            rerun,
            gate.as_deref(),
            against.as_deref(),
            falsified_by.is_some(),
            json,
        );
    }
    // Verification runs an arbitrary command whose effects outlive the
    // refusal, so the identity question is settled before anything executes.
    ctx.ensure_declared_actor(&store)?;
    let (change_id, mut st) = ctx.load_state(&store, reference)?;
    if let Some((target, _)) = landing_gates {
        st.target_branch = target.to_string();
    }
    if after_integration {
        return verify_after_integration(
            ctx,
            &store,
            &change_id,
            &st,
            Receipt {
                gate,
                command,
                result: attested_result.context("--after-integration requires --result")?,
                tested_revision: tested_revision
                    .context("--after-integration requires --tested-revision")?,
                execution_host: execution_host
                    .context("--after-integration requires --execution-host")?,
                runner: runner.context("--after-integration requires --runner")?,
                environment,
                note,
            },
        );
    }
    refuse_late_attestation(&st, attest)?;
    let mut declared = Some(ctx.declarations(&st)?);
    let confinement = declared.as_ref().and_then(|d| d.gates.confine.clone());
    let _confinement = crate::confinement::Scope::new(&confinement);
    // Gates and final probes run where the change lives. Baseline probes
    // choose between the invoking checkout and a scratch checkout at the base.
    // Attestation and merge evidence have no recorded worktree to choose.
    let redirected = if attest
        || against.is_some()
        || (probe.is_some() && probe_phase == Some(ProbePhase::Baseline))
    {
        None
    } else {
        gate_run_ctx(ctx, &st)?
    };
    let run_ctx = redirected.as_ref().unwrap_or(ctx);
    // Which gates are required is read where `arc status` reads it, from the
    // change's target and the change's own branch, so what a run discharges
    // and what status still owes cannot disagree. Only the tree the command
    // reads follows the change.
    // Declared before anything runs, so the evidence this invocation records
    // is judged under the waiver rather than needing a second pass to excuse
    // it. It names the head it was declared at — the head of the checkout the
    // gate runs in, which is the tree whose dirt it excuses — and that is the
    // only revision it covers.
    if waive_dirty.is_some()
        && !attest
        && probe.is_some()
        && probe_phase == Some(ProbePhase::Baseline)
    {
        let brief = match brief_version {
            Some(0) => bail!("brief version 0 not found"),
            Some(version) => st
                .briefs
                .get(version - 1)
                .with_context(|| format!("brief version {version} not found"))?,
            None => st
                .latest_brief()
                .context("no brief recorded for acceptance probe")?,
        };
        let base = brief
            .base_revision
            .as_deref()
            .context("legacy brief has no base revision for baseline probe evidence")?;
        if gitio::fresh_read(|| gitio::head(&run_ctx.cwd))? != base {
            bail!("--waive-dirty cannot be combined with a scratch baseline: the scratch checkout is clean and the waiver would bind to a revision the probe does not test");
        }
    }
    let st = if let Some(reason) = waive_dirty.as_deref() {
        let reason = reason.trim();
        if reason.is_empty() {
            bail!(
                "--waive-dirty must say why dirty evidence should count; an empty reason waives the gate without recording a reason"
            );
        }
        let _transition = store.lock_transition(&change_id)?;
        let locked = store.state(&change_id)?;
        let revision = gitio::fresh_read(|| gitio::head(&run_ctx.cwd))?;
        let mut ev = ctx.event(
            &store,
            &change_id,
            Payload::DirtyTreeWaived {
                reason: reason.to_string(),
                revision: revision.clone(),
            },
        )?;
        ensure_append_allowed(&locked, &ev.payload)?;
        store.append_local_event(&mut ev)?;
        println!(
            "dirty-tree waived at {}: {reason}",
            &revision[..revision.len().min(8)]
        );
        store.state(&change_id)?
    } else {
        st
    };
    if let Some(probe_name) = probe {
        if environment.is_some() {
            bail!("--environment applies only to a declared gate with an environment probe");
        }
        let (version, brief) = match brief_version {
            Some(0) => bail!("brief version 0 not found"),
            Some(version) => (
                version,
                st.briefs
                    .get(version - 1)
                    .with_context(|| format!("brief version {version} not found"))?,
            ),
            None => (
                st.briefs.len(),
                st.latest_brief()
                    .context("no brief recorded for acceptance probe")?,
            ),
        };
        let declaration = brief
            .acceptance_probes
            .iter()
            .find(|declared| declared.name == probe_name)
            .with_context(|| {
                format!("brief v{version} does not declare acceptance probe {probe_name:?}")
            })?;
        let phase = probe_phase.unwrap_or(ProbePhase::Final);
        let mut baseline_base = None;
        if phase == ProbePhase::Baseline {
            let base = brief
                .base_revision
                .as_deref()
                .context("legacy brief has no base revision for baseline probe evidence")?;
            baseline_base = Some(base);
            if let Some(tested_revision) = &tested_revision {
                if tested_revision != base {
                    bail!(
                        "attested baseline probe requires --tested-revision {base}, got {tested_revision}"
                    );
                }
            }
        }
        // Baseline evidence belongs at the brief's base; final evidence
        // belongs at the change head.
        if phase_counts_at_head(phase) {
            match &tested_revision {
                Some(revision) => warn_if_attested_off_head(ctx, &st, revision),
                None => ensure_at_change_head(run_ctx, &st)?,
            }
        }
        let expected = match phase {
            ProbePhase::Baseline => VerifyResult::Fail,
            ProbePhase::Final => VerifyResult::Pass,
        };
        let falsification =
            resolve_falsification(&store, &change_id, None, &declaration.command, falsified_by)?;
        let invoking_head = if baseline_base.is_some() && !attest {
            Some(gitio::fresh_read(|| gitio::head(&run_ctx.cwd))?)
        } else {
            None
        };
        let prepared_overlays = match (baseline_base, invoking_head.as_deref()) {
            (Some(base), Some(head)) if head == base => {
                if !declaration.overlay_paths.is_empty() {
                    bail!(
                        "probe {:?} declares overlay_paths, which requires running baseline from \
                         a commit other than the brief's base {} (switch to the change branch so \
                         arc can overlay HEAD's files onto a clean scratch checkout of base)",
                        declaration.name,
                        render::short_sha(base)
                    );
                }
                Vec::new()
            }
            (Some(base), Some(head)) => prepare_baseline_overlays(
                &run_ctx.cwd,
                declaration,
                declared
                    .as_ref()
                    .and_then(|d| d.gates.probes.as_ref())
                    .map(|p| p.test_paths.as_slice())
                    .unwrap_or(&[]),
                base,
                head,
            )?,
            _ => Vec::new(),
        };
        let overlaid_paths: Vec<String> = prepared_overlays
            .iter()
            .map(|(path, _, _)| path.clone())
            .collect();
        let scratch =
            match (baseline_base, invoking_head.as_deref()) {
                (Some(base), Some(head)) if !attest && head != base => Some(
                    create_baseline_checkout(ctx, &st.slug, base, &probe_name, version)?,
                ),
                _ => None,
            };
        let command_cwd = scratch.as_deref().unwrap_or(&run_ctx.cwd);
        let probe_bounds = declared
            .as_ref()
            .map(|d| d.gates.effective_probe_bounds(declaration))
            .unwrap_or_else(|| gates::GatesFile::default().effective_probe_bounds(declaration));
        let probe_budget = probe_bounds
            .budget_ms
            .map(|budget_ms| crate::gate_budget::Declared {
                budget_ms: Some(budget_ms),
                sources: probe_bounds.budget_sources.clone(),
                mode: crate::gate_budget::BudgetMode::Legacy,
                mode_sources: Vec::new(),
                surface: crate::gate_budget::BudgetSurface::Integration,
                suspension: None,
            });
        let probe_ref = ProbeEvidenceRef {
            brief_event_id: brief.event_id.clone(),
            name: declaration.name.clone(),
            phase,
            overlaid_paths: overlaid_paths.clone(),
            inconclusive_reason: None,
        };
        let probe_work_declaration = crate::gate_work::probe_declaration_identity(
            &probe_ref,
            &declaration.command,
            probe_bounds.timeout_seconds,
            confinement.as_ref(),
        );
        let result = (|| -> Result<RecordedOutcome> {
            if let Some(scratch_path) = scratch.as_deref() {
                if !prepared_overlays.is_empty() {
                    apply_baseline_overlays(scratch_path, &prepared_overlays)?;
                    println!(
                        "overlay: {} (from {} onto base {})",
                        overlaid_paths.join(", "),
                        render::short_sha(invoking_head.as_deref().unwrap_or_default()),
                        render::short_sha(baseline_base.unwrap_or_default()),
                    );
                }
            }
            record_verification_outcome_at(
                ctx,
                command_cwd,
                &store,
                &change_id,
                VerificationInput {
                    work_declaration: Some(probe_work_declaration),
                    confine: confinement.clone(),
                    timings: None,
                    declaration: None,
                    budget: probe_budget,
                    exclusive: None,
                    env: Default::default(),
                    preparation_ms: 0,
                    run_id: None,
                    probe: Some(probe_ref),
                    gate: None,
                    command: declaration.command.clone(),
                    timeout_seconds: probe_bounds.timeout_seconds,
                    attested_result,
                    tested_revision,
                    execution_host,
                    runner,
                    environment_identity: None,
                    note,
                    falsification,
                    against_target: None,
                    target_revision: None,
                    landing: None,
                },
            )
        })();
        if let Some(path) = scratch {
            if let Err(error) = gitio::remove_worktree(&ctx.cwd, &path, true) {
                eprintln!(
                    "warning: cannot remove baseline scratch checkout {}: {error:#}; remove it with: git worktree remove --force {}",
                    path.display(),
                    crate::context::shell_quote(&path.display().to_string())
                );
            }
        }
        let outcome = result?;
        let timeout_failure = status::probe_timeout_failure(
            outcome.timed_out,
            outcome.run_ms,
            probe_bounds.timeout_seconds,
        );
        if let Some(failure) = timeout_failure {
            match failure {
                status::ProbeTimeoutFailure::TimedOut => {}
                status::ProbeTimeoutFailure::ExceededLiveTimeout {
                    run_ms,
                    timeout_seconds,
                } => {
                    println!(
                        "probe {}: exceeded timeout, ran {} of {}",
                        declaration.name,
                        crate::gate_budget::duration(run_ms),
                        super::super::format_duration(timeout_seconds),
                    );
                }
                status::ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds } => {
                    println!(
                        "probe {}: unmeasured for timeout {}",
                        declaration.name,
                        super::super::format_duration(timeout_seconds),
                    );
                }
            }
        }
        if phase == ProbePhase::Baseline {
            if let Some(reason) = outcome.inconclusive_reason.as_deref() {
                let base_short = render::short_sha(baseline_base.unwrap_or_default());
                match reason {
                    "zero-tests" => {
                        println!(
                            "probe {}: baseline inconclusive (zero-tests) at {base_short} — \
                             no tests ran at base, so this run does not prove discrimination",
                            declaration.name,
                        );
                        println!(
                            "fix: overlay the test file with `arc brief {change_id} --probe-overlay {}=<test-path> --cause-note <reason>`, \
                             or use a behavioral probe that runs against base",
                            declaration.name,
                        );
                    }
                    "base-compile-error" => {
                        println!(
                            "probe {}: baseline inconclusive (base-compile-error) at {base_short} — \
                             overlaid test failed to compile or import against base, so this run does not prove discrimination",
                            declaration.name,
                        );
                        println!(
                            "fix: use a behavioral probe that compiles and runs against base \
                             (without depending on symbols introduced by this change)"
                        );
                    }
                    other => {
                        println!(
                            "probe {}: baseline inconclusive ({other}) at {base_short} — \
                             this run does not prove discrimination",
                            declaration.name,
                        );
                    }
                }
            } else if outcome.result == VerifyResult::Pass && timeout_failure.is_none() {
                println!(
                    "probe {}: baseline passed at {} (cannot discriminate this change; standing \
                     regression suites belong in `arc verify --command` or `.arc/gates.toml`)",
                    declaration.name,
                    render::short_sha(baseline_base.unwrap_or_default()),
                );
                println!(
                    "withdraw with: arc brief {change_id} --withdraw-probe {} --cause-note <reason>",
                    declaration.name,
                );
            }
        }
        return Ok(
            if outcome.result == expected
                && outcome.inconclusive_reason.is_none()
                && timeout_failure.is_none()
                && outcome.budget_accepted
            {
                0
            } else {
                1
            },
        );
    }
    // Evidence for a merge is counted at its tree rather than at the change's
    // head, so the head check below is not the question this path answers.
    if let Some(target) = against {
        return verify_against(
            ctx,
            &store,
            &change_id,
            &st,
            &target,
            note,
            reuse,
            event,
            None,
            admission_role,
        );
    }
    // The remaining paths record evidence for the selected event at the
    // change's head.
    match &tested_revision {
        Some(revision) => warn_if_attested_off_head(ctx, &st, revision),
        None => ensure_at_change_head(run_ctx, &st)?,
    }
    if all {
        let gates = if let Some((_, planned)) = landing_gates {
            gates::GatesFile {
                gates: planned.iter().cloned().collect(),
                ..Default::default()
            }
        } else {
            declared.take().context("declarations are read once")?.gates
        };
        let required = gates.required_for_event(&st.profile, event);
        if required.is_empty() {
            println!(
                "no gates declared for profile {}; nothing was run (use `arc verify --command <cmd>` to record ad hoc verification); declare gates in .arc/gates.toml (see `arc guide gates`) so future runs verify automatically",
                st.profile
            );
            return Ok(0);
        }
        let selected_names: Vec<&str> = required.iter().map(|(name, _)| name.as_str()).collect();
        gates.ensure_runnable(Some(&selected_names))?;
        let head = gitio::fresh_read(|| gitio::head(&run_ctx.cwd))?;
        let tree = gitio::commit_tree(&run_ctx.cwd, &head)?;
        if parallel {
            let dirt = gitio::dirt(&run_ctx.cwd)?;
            let worktree_tree = gitio::worktree_tree(&run_ctx.cwd)?;
            if dirt.tracked || dirt.untracked || worktree_tree != tree {
                bail!(
                    "--parallel requires a clean worktree at HEAD: each gate runs in its own \
                     detached worktree at {}, which would not observe uncommitted changes. \
                     Commit, stash, or clean the worktree first, or run `arc verify --all` \
                     sequentially.",
                    &head[..head.len().min(8)]
                );
            }
        }
        if gates.has_budgets() {
            store.adopt_budgets()?;
        }
        let need_reuse_environments =
            !parallel || (reuse && required.iter().any(|(_, gate)| gate.environment.is_some()));
        let mut parallel_reuse_prep = None;
        let mut preparation_ms = if need_reuse_environments {
            let preparing = Instant::now();
            let prep_start = crate::verification_timing::monotonic_ns();
            if parallel {
                parallel_reuse_prep = Some(crate::warm_worktree::prepare_isolated(
                    &run_ctx.cwd,
                    None,
                    None,
                    None,
                )?);
            } else {
                crate::warm_worktree::prepare(&run_ctx.cwd)?;
            }
            let prep_end = crate::verification_timing::monotonic_ns();
            if let Some(collector) = collector.as_deref_mut() {
                collector.record_prepare(prep_start, prep_end);
            }
            preparing.elapsed().as_millis() as u64
        } else {
            0
        };
        let total = required.len();
        let mode = if parallel {
            VerificationRunMode::Parallel
        } else {
            together::mode(&required)
        };
        let run_id = start_verification_run_for_event(
            run_ctx, &store, &change_id, &head, mode, reuse, &required, event,
        )?;
        // Applicability is a property of this checkout, so every declared
        // probe is read before reuse is decided. A probe is run once per
        // distinct command, however many gates declare it. For --parallel,
        // these identities decide reuse only; executed gates re-probe inside
        // their own prepared detached worktree.
        let environments = if need_reuse_environments {
            gate_environments_with_prepared(
                &run_ctx.cwd,
                required.iter().map(|(name, gate)| (name.as_str(), *gate)),
                parallel_reuse_prep.as_ref(),
            )?
        } else {
            DeclaredEnvironments::new()
        };
        drop(parallel_reuse_prep);
        let target_head = gitio::branch_head(&run_ctx.cwd, &st.target_branch).ok();
        let Partition {
            budget_refused,
            mut reused,
            delta_reuses,
            base_reuses,
            to_run,
        } = partition(
            run_ctx,
            &st,
            required,
            Answering {
                tree: &tree,
                head: &head,
                label: "green at head",
                against_target: None,
                destination: status::CommitDestination::Target(target_head.as_deref()),
            },
            &environments,
            event,
            reuse,
        );
        append_base_reuses(ctx, &store, &change_id, &run_id, &head, &tree, &base_reuses)?;
        reused.extend(base_reuses.iter().map(|(name, witness)| {
            (
                name.clone(),
                crate::base_pass::execution(witness).event_id.clone(),
            )
        }));
        append_reuses(
            ctx,
            &store,
            &change_id,
            &run_id,
            &head,
            &tree,
            &reused
                .iter()
                .filter(|(name, _)| !base_reuses.iter().any(|(base, _)| base == name))
                .cloned()
                .collect::<Vec<_>>(),
        )?;
        append_delta_reuses(
            ctx,
            &store,
            &change_id,
            &run_id,
            &head,
            &tree,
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
        if parallel {
            return verify_all_parallel(
                run_ctx,
                &store,
                &change_id,
                &st.slug,
                to_run,
                total,
                reused.len() - budget_refused,
                &run_id,
                &head,
                preparation_ms,
                note,
                target_head.as_deref(),
                landing,
                collector,
                admission_role,
            );
        }
        let passed = reused.len() - budget_refused
            + together::run_required(
                run_ctx,
                &store,
                &change_id,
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
                    tested_revision: None,
                    execution_host: None,
                    runner: None,
                    environment_identity: declared_environment(&environments, gate)
                        .map(str::to_owned),
                    note: note.clone(),
                    falsification: None,
                    against_target: None,
                    target_revision: target_head.clone(),
                    landing: landing.clone(),
                },
            )?;
        println!("gates: {passed}/{total} pass");
        return Ok(if passed == total { 0 } else { 1 });
    }
    let DeclaredCheck {
        command: cmd,
        timeout,
        environment: declared_environment,
        exclusive,
        env,
        declaration,
        budget,
        adopt_budget_format,
        profiled_gate,
        timings,
    } = declared_check(ctx, &st, gate.as_deref(), command)?;
    let exclusive = exclusive.map(|request| request.with_role(admission_role));
    if adopt_budget_format {
        store.adopt_budgets()?;
    }
    if declared
        .as_ref()
        .context("declarations are read once")?
        .gates
        .gates
        .values()
        .any(|gate| gate.concurrent)
    {
        store.adopt_concurrency()?;
    }
    let preparing = Instant::now();
    if !attest {
        crate::warm_worktree::prepare(&run_ctx.cwd)?;
    }
    let preparation_ms = if attest {
        0
    } else {
        preparing.elapsed().as_millis() as u64
    };
    let environment_identity = match (attest, &declared_environment) {
        (true, declared) => attested_environment(gate.as_deref(), declared.is_some(), environment)?,
        // A run arc performs reads the identity from the gate's declared probe.
        (false, Some(probe)) => {
            let run = gates::environment_probe(&run_ctx.cwd, probe, timeout)?;
            if let Some(failure) = &run.failure {
                eprintln!(
                    "warning: environment probe {probe:?} for gate {:?} yielded no identity: {}",
                    gate.as_deref().unwrap_or_default(),
                    failure.describe()
                );
            }
            run.identity
        }
        (false, None) => None,
    };
    // A falsification is a claim about the run it names, so it always runs.
    if let Some(name) = gate
        .as_deref()
        .filter(|_| reuse && !attest && falsified_by.is_none())
    {
        if let Some(code) = reuse_named_gate(
            run_ctx,
            &store,
            &change_id,
            &st,
            name,
            environment_identity.as_deref(),
        )? {
            return Ok(code);
        }
    }
    let falsification =
        resolve_falsification(&store, &change_id, gate.as_deref(), &cmd, falsified_by)?;
    let run_id = if !attest {
        profiled_gate
            .as_ref()
            .zip(gate.as_ref())
            .map(|(declared, name)| {
                let head = gitio::fresh_read(|| gitio::head(&run_ctx.cwd))?;
                start_verification_run_for_event(
                    run_ctx,
                    &store,
                    &change_id,
                    &head,
                    VerificationRunMode::Sequential,
                    reuse,
                    &[(name, declared)],
                    event,
                )
            })
            .transpose()?
    } else {
        None
    };
    record_verification(
        run_ctx,
        &store,
        &change_id,
        VerificationInput {
            work_declaration: profiled_gate.as_ref().map(gates::declaration_identity),
            confine: confinement.clone(),
            timings,
            declaration,
            budget,
            exclusive,
            env,
            preparation_ms,
            run_id,
            probe: None,
            gate,
            command: cmd,
            timeout_seconds: timeout,
            attested_result,
            tested_revision,
            execution_host,
            runner,
            environment_identity,
            note,
            falsification,
            against_target: None,
            target_revision: (!attest)
                .then(|| gitio::branch_head(&run_ctx.cwd, &st.target_branch).ok())
                .flatten(),
            landing: None,
        },
    )
}

/// Record reuse of a pass that already answers for one named gate at the
/// head of `run_ctx`, and say whether there was one.
///
/// The reuse is recorded as a run of that one gate, the way a whole-set run
/// records each gate it does not run.
pub(super) fn reuse_named_gate(
    run_ctx: &Ctx,
    store: &Store,
    change_id: &str,
    st: &ChangeState,
    name: &str,
    environment: Option<&str>,
) -> Result<Option<i32>> {
    let declarations = run_ctx.declarations(st)?.gates;
    let Some((name, gate)) = declarations.gates.get_key_value(name) else {
        return Ok(None);
    };
    let head = gitio::head(&run_ctx.cwd)?;
    let tree = gitio::commit_tree(&run_ctx.cwd, &head)?;
    if gate.coverage.base_passes && crate::base_pass::unobserved(st, name) {
        if let Some(source) = crate::base_pass::sources(&run_ctx.cwd, store, st, &head)
            .and_then(|sources| sources.for_gate(name).cloned())
        {
            let paths = gates::delta_paths(&run_ctx.cwd, &source.baseline.tree, &tree);
            let clean = gitio::is_clean_for_verification(&run_ctx.cwd)?;
            if let Some(witness) = paths.filter(|_| clean).and_then(|paths| {
                crate::base_pass::select(
                    st,
                    &source,
                    name,
                    gate,
                    &head,
                    &tree,
                    None,
                    environment,
                    &paths,
                )
            }) {
                let source_execution = crate::base_pass::execution(&witness);
                let timing = &source_execution.timing;
                let hostname = &source_execution.hostname;
                let decision = gate.destination_budget_decision(
                    crate::gate_budget::ExecutionOutcome::completed_pass(),
                    crate::gate_budget::BudgetSurface::Integration,
                    timing,
                );
                let judgement = decision.to_judgement();
                if let Some(reason) = judgement.reason(timing, hostname) {
                    println!("gate {name}: {reason}; rerun explicitly with --rerun");
                } else if let Some(warning) = crate::gate_budget::advisory_overrun_warning(
                    &format!("gate {name}"),
                    &judgement,
                ) {
                    eprintln!("{warning}");
                }
                let run_id = start_verification_run(
                    run_ctx,
                    store,
                    change_id,
                    &head,
                    VerificationRunMode::Sequential,
                    true,
                    &[(name, gate)],
                )?;
                println!(
                    "gate {name}: base pass from {} at {}",
                    witness.baseline_event_id, witness.baseline.revision
                );
                append_base_reuses(
                    run_ctx,
                    store,
                    change_id,
                    &run_id,
                    &head,
                    &tree,
                    &[(name.clone(), witness)],
                )?;
                return Ok(Some(if decision.accepted() { 0 } else { 1 }));
            }
        }
    }
    let legacy_trees = status::legacy_evidence_trees(st, &run_ctx.cwd);
    let resolve_tree = |revision: &str| legacy_trees.get(revision).cloned();
    let label = "green at head";
    let target_head = gitio::branch_head(&run_ctx.cwd, &st.target_branch).ok();
    let evidence = reusable_evidence_for_event(
        &run_ctx.cwd,
        st,
        name,
        gate,
        &Answering {
            tree: &tree,
            head: &head,
            label,
            against_target: None,
            destination: status::CommitDestination::Target(target_head.as_deref()),
        },
        &resolve_tree,
        environment,
        GateEvent::Integration,
    );
    let Some(evidence) = evidence else {
        let declared_names = declarations.gates.keys().cloned().collect::<Vec<_>>();
        let mut deltas = BTreeMap::new();
        let Some((source, delta)) = incremental_evidence(
            run_ctx,
            st,
            name,
            gate,
            &tree,
            &declared_names,
            &mut deltas,
            environment,
            GateEvent::Integration,
        ) else {
            return Ok(None);
        };
        let source_evidence = st
            .verifications
            .iter()
            .find(|e| e.event_id == source)
            .context("selected reuse source is missing")?;
        let decision = gate.destination_budget_decision(
            crate::gate_budget::ExecutionOutcome::from_receipt(
                source_evidence.result,
                source_evidence.timed_out,
            ),
            crate::gate_budget::BudgetSurface::Integration,
            &source_evidence.timing,
        );
        let judgement = decision.to_judgement();
        let run_id = start_verification_run(
            run_ctx,
            store,
            change_id,
            &head,
            VerificationRunMode::Sequential,
            true,
            &[(name, gate)],
        )?;
        println!(
            "gate {name}: skipped ({} proves unchanged scope from {})",
            if delta.selector == gates::PATH_SELECTOR {
                "arc paths"
            } else {
                "project selector"
            },
            delta.source_tree
        );
        append_delta_reuses(
            run_ctx,
            store,
            change_id,
            &run_id,
            &head,
            &tree,
            &[(name.clone(), source, delta)],
        )?;
        if let Some(reason) = judgement.reason(&source_evidence.timing, &source_evidence.hostname) {
            println!("gate {name}: {reason}; rerun explicitly with --rerun");
        } else if let Some(warning) =
            crate::gate_budget::advisory_overrun_warning(&format!("gate {name}"), &judgement)
        {
            eprintln!("{warning}");
        }
        return Ok(Some(if decision.accepted() { 0 } else { 1 }));
    };
    let decision = gate.destination_budget_decision(
        crate::gate_budget::ExecutionOutcome::from_receipt(evidence.result, evidence.timed_out),
        crate::gate_budget::BudgetSurface::Integration,
        &evidence.timing,
    );
    let judgement = decision.to_judgement();
    let label = if decision.accepted() {
        label
    } else {
        "structurally eligible receipt"
    };
    let reused = [(name.clone(), evidence.event_id.clone())];
    let run_id = start_verification_run(
        run_ctx,
        store,
        change_id,
        &head,
        VerificationRunMode::Sequential,
        true,
        &[(name, gate)],
    )?;
    println!(
        "gate {name}: skipped ({label}; declared by {})",
        gate.declared_by.join(", ")
    );
    append_reuses(run_ctx, store, change_id, &run_id, &head, &tree, &reused)?;
    if let Some(reason) = judgement.reason(&evidence.timing, &evidence.hostname) {
        println!("gate {name}: {reason}; rerun explicitly with --rerun");
    } else if let Some(warning) =
        crate::gate_budget::advisory_overrun_warning(&format!("gate {name}"), &judgement)
    {
        eprintln!("{warning}");
    }
    Ok(Some(if decision.accepted() { 0 } else { 1 }))
}
