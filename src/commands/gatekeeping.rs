//! Gate verification keeps observed process evidence distinct from attestation.
//! Executed gates run in a process group, retain private combined diagnostics
//! and a bounded output tail, and honor an optional timeout; attested gates carry only the
//! externally supplied result. Declared gates may run concurrently, but their
//! evidence is appended afterward in deterministic gate-name order.

use super::*;
mod cleanup;
mod together;
use crate::integration::{
    self, Decision, IntegrationFacts, IntegrationPlan, Refusal, TargetCheckout,
};
use crate::operation_println as println;
use crate::process_group::join_before_deadline;
use std::collections::BTreeMap;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::{self, TryRecvError};
pub fn check_selection(
    ctx: &Ctx,
    reference: Option<&str>,
    tags: Vec<String>,
    explain: bool,
    json: bool,
    shape: Option<integration::Shape>,
) -> Result<i32> {
    match (reference, tags.is_empty()) {
        (Some(reference), true) => check(ctx, reference, explain, json, shape),
        (None, false) => check_tagged(ctx, normalize_tags(tags)?, shape),
        (Some(_), false) => bail!("provide a change or --tag, not both"),
        (None, true) => bail!("provide a change or at least one --tag"),
    }
}

#[derive(serde::Serialize)]
struct CheckOutput<'a> {
    gates: &'a [crate::status::GateStatus],
    budget_raises: &'a [crate::gate_raise::Applicability],
    budget_errors: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    gate_declaration_errors: &'a [String],
    budget_rules: &'a Option<crate::gate_budget::BudgetRules>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_context: Option<&'a crate::review_context::ReviewContext>,
    verdict_assessments: &'a [crate::status::VerdictAssessment],
    selected_authorizing_event: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_rounds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    final_round_max_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewed_with_findings: Option<&'a crate::model::ReviewedWithFindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replayed_approval: Option<&'a crate::model::ReplayedIdentical>,
    schema: &'static str,
    change_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    head_tree: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    merged_tree: Option<&'a str>,
    ready: bool,
    exit_code: i32,
    blockers: Vec<CheckBlocker>,
    danger: &'a crate::status::DangerScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    siblings: Option<&'a crate::status::SiblingsStatus>,
    #[serde(skip_serializing_if = "<[crate::status::UnprovedItem]>::is_empty")]
    unproved_items: &'a [crate::status::UnprovedItem],
    #[serde(skip_serializing_if = "Option::is_none")]
    proof_check_error: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changelog_none: Option<&'a str>,
    /// What a lead should know and arc will not refuse for. Never affects
    /// `ready` or the exit code; a change may legitimately ship with one
    /// reviewer, an orchestrator's review is a valid review unless a
    /// project's policy says otherwise, and contribution trailers, missing
    /// or carrying a placeholder or a session id, never block integration.
    #[serde(skip_serializing_if = "<[crate::status::Advisory]>::is_empty")]
    advisories: &'a [crate::status::Advisory],
    /// Historical bypass judgements, by gate name; these grant no authority.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    bypassed: BTreeMap<&'a str, &'a crate::state::BypassEntry>,
    /// Reads that would discharge the change's review debt but for their
    /// extent, each listed on its own beside the obligation.
    #[serde(skip_serializing_if = "<[crate::state::PartialCoverage]>::is_empty")]
    debt_partial_coverage: &'a [crate::state::PartialCoverage],
    /// Effective triage importance of the change's review debt, when one is in
    /// force.
    #[serde(skip_serializing_if = "Option::is_none")]
    debt_importance: Option<&'a crate::state::DebtImportanceView>,
}

#[derive(serde::Serialize)]
struct CheckBlocker {
    blocker: &'static str,
    exit_code: i32,
}

pub const VERIFY_PREVIEW_SCHEMA: &str = "arc-verify-preview/1";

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

struct VerificationInput {
    work_declaration: Option<String>,
    confine: Option<crate::confinement::Declaration>,
    timings: Option<String>,
    declaration: Option<String>,
    budget: Option<crate::gate_budget::Declared>,
    exclusive: Option<crate::exclusive::Request>,
    env: crate::gate_trailers::GateCommandEnv,
    preparation_ms: u64,
    run_id: Option<String>,
    probe: Option<ProbeEvidenceRef>,
    gate: Option<String>,
    command: String,
    timeout_seconds: Option<u64>,
    attested_result: Option<VerifyResult>,
    tested_revision: Option<String>,
    execution_host: Option<String>,
    runner: Option<String>,
    /// The environment identity the evidence carries: the digest an attested
    /// caller supplied, or the digest the gate's declared probe produced at
    /// the checkout the command ran in. `None` for a check that declares no
    /// environment probe.
    environment_identity: Option<String>,
    note: Option<String>,
    falsification: Option<Falsification>,
    /// The target head a synthesized merge was computed against, on a run
    /// evaluating that merge rather than a commit either branch holds.
    against_target: Option<String>,
    /// The change's target branch head observed for a direct (non-merge) run.
    target_revision: Option<String>,
    /// The landing attempt this run gates.
    landing: Option<String>,
}

struct CompletedVerification {
    display_budget: Option<Box<crate::gate_budget::BudgetJudgement>>,
    declaration: Option<String>,
    run_id: Option<String>,
    probe: Option<ProbeEvidenceRef>,
    gate: Option<String>,
    command: String,
    timeout_seconds: Option<u64>,
    revision: String,
    result: VerifyResult,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    timing: crate::verification_timing::VerificationTiming,
    output_tail: Option<String>,
    output_artifact: Option<crate::verification_output::OutputArtifact>,
    timed_out: bool,
    hostname: String,
    attested: bool,
    runner: Option<String>,
    environment_identity: Option<String>,
    note: Option<String>,
    falsification: Option<Falsification>,
    tested_tree: Option<String>,
    worktree_dirty: Option<bool>,
    worktree_dirty_tracked: Option<bool>,
    worktree_dirty_untracked: Option<bool>,
    tree_moved: bool,
    parallel_batch: bool,
    against_target: Option<String>,
    target_revision: Option<String>,
    landing: Option<String>,
    intervals: crate::verification_timing::GateRunIntervals,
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

fn verify_with_landing_and_role(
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
                        super::format_duration(timeout_seconds),
                    );
                }
                status::ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds } => {
                    println!(
                        "probe {}: unmeasured for timeout {}",
                        declaration.name,
                        super::format_duration(timeout_seconds),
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
fn reuse_named_gate(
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

/// A detached checkout that lives only as long as one evaluation.
///
/// A synthesized merge is on no branch, so gating it needs a tree of its own.
/// Removal covers preparation errors and failing gates. Preparation that
/// changes source preserves the checkout for inspection.
pub(super) struct ScratchWorktree {
    repo: PathBuf,
    pub(super) path: PathBuf,
    preserve: bool,
    pub(super) preparation_ms: u64,
    pub(super) preparation_interval: Option<(u64, u64)>,
    pub(super) hook_interval: Option<(u64, u64)>,
}

const SCRATCH_WORKTREE_OWNER_FILE: &str = "arc-scratch-owner";
const SCRATCH_WORKTREE_OWNER_TAG: &str = "arc-scratch-worktree/1";

fn scratch_worktree_owned(repo: &Path, path: &Path) -> bool {
    let Ok(common) = gitio::common_dir(repo).and_then(|dir| Ok(std::fs::canonicalize(dir)?)) else {
        return false;
    };
    let Ok(admin) = gitio::worktree_admin_dir(path) else {
        return false;
    };
    if !admin.starts_with(common.join("worktrees")) {
        return false;
    }
    std::fs::read_to_string(admin.join(SCRATCH_WORKTREE_OWNER_FILE))
        .ok()
        .as_deref()
        .map(str::trim)
        == Some(SCRATCH_WORKTREE_OWNER_TAG)
}

impl ScratchWorktree {
    pub(super) fn create(repo: &Path, path: PathBuf, revision: &str) -> Result<Self> {
        let mut scratch = Self::create_for_probe(repo, path, revision)?;
        let preparing = Instant::now();
        let prep_start = crate::verification_timing::monotonic_ns();
        if let Err(error) = crate::warm_worktree::prepare(&scratch.path) {
            scratch.preserve = error.is::<crate::warm_worktree::SourceMutation>();
            return Err(error);
        }
        let prep_end = crate::verification_timing::monotonic_ns();
        scratch.preparation_ms = preparing.elapsed().as_millis() as u64;
        scratch.preparation_interval = prep_start.zip(prep_end).filter(|(start, end)| end >= start);
        Ok(scratch)
    }

    /// Environment probes observe source without running build preparation.
    pub(super) fn create_for_probe(repo: &Path, path: PathBuf, revision: &str) -> Result<Self> {
        let hook_interval = Self::populate(repo, &path, revision)?;
        Ok(Self {
            repo: repo.to_path_buf(),
            path,
            preserve: false,
            preparation_ms: 0,
            preparation_interval: None,
            hook_interval,
        })
    }

    fn populate(repo: &Path, path: &Path, revision: &str) -> Result<Option<(u64, u64)>> {
        let display = path.display().to_string();
        let repository = gitio::primary_worktree(repo).unwrap_or_else(|_| repo.to_path_buf());
        if let Some(prefix) = config::excluded_by_sandbox(&repository, path)? {
            bail!("{display} lies outside the sandbox at {}", prefix.display());
        }
        let resolved = config::resolved(path);
        let registered = gitio::worktree_inventory(repo)
            .map(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.path == path || config::resolved(&entry.path) == resolved)
            })
            .unwrap_or(false);
        if std::fs::symlink_metadata(path).is_ok() || registered {
            // Only remove a stale scratch worktree that carries arc's scratch
            // ownership marker; never force-remove an unowned path or worktree.
            if scratch_worktree_owned(repo, path) {
                let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
            } else {
                bail!(
                    "{display} exists and does not carry arc scratch ownership; move or remove \
                     it and run this again"
                );
            }
        }
        if std::fs::symlink_metadata(path).is_ok() {
            bail!(
                "{display} exists and is not a worktree arc can remove; delete it and run this \
                 again"
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        gitio::git(
            repo,
            &[
                "worktree",
                "add",
                "--no-checkout",
                "--detach",
                &display,
                revision,
            ],
        )?;
        let admin = match gitio::worktree_admin_dir(path) {
            Ok(admin) => admin,
            Err(error) => {
                let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
                return Err(error);
            }
        };
        if let Err(error) = std::fs::write(
            admin.join(SCRATCH_WORKTREE_OWNER_FILE),
            SCRATCH_WORKTREE_OWNER_TAG,
        ) {
            let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
            return Err(error).with_context(|| {
                format!("cannot record scratch ownership in {}", admin.display())
            });
        }
        match gitio::populate_checkout_timed(path) {
            Ok(hook_interval) => Ok(hook_interval),
            Err(error) => {
                let _ = gitio::git(repo, &["worktree", "remove", "--force", &display]);
                Err(error)
            }
        }
    }
}

impl status::EvaluationCheckout for ScratchWorktree {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchWorktree {
    fn drop(&mut self) {
        if self.preserve {
            return;
        }
        let display = self.path.display().to_string();
        if !scratch_worktree_owned(&self.repo, &self.path) {
            eprintln!(
                "warning: skipping removal of scratch worktree {display} without arc scratch ownership"
            );
            return;
        }
        if let Err(error) = gitio::git(&self.repo, &["worktree", "remove", "--force", &display]) {
            eprintln!("warning: could not remove the scratch worktree {display} ({error:#})");
        }
    }
}

#[derive(serde::Serialize)]
struct VerifyPreview {
    schema: &'static str,
    repository: String,
    repository_id: String,
    change_id: String,
    branch: String,
    profile: String,
    event: &'static str,
    selector: &'static str,
    rerun: bool,
    parallel: bool,
    target_branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    against_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    against_target_revision: Option<String>,
    change_head: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    evaluated_revision: Option<String>,
    evaluated_tree: String,
    evaluated_tree_kind: &'static str,
    gates: Vec<VerifyPreviewGate>,
}

#[derive(serde::Serialize)]
struct VerifyPreviewGate {
    name: String,
    command: String,
    declared_events: Vec<&'static str>,
    declared_by: Vec<String>,
    disposition: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reuse_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reused_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reused_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_accepted: Option<bool>,
    reason: String,
}

fn gate_event_label(event: GateEvent) -> &'static str {
    match event {
        GateEvent::Integration => "integration",
        GateEvent::Publication => "publication",
    }
}

/// Read-only preview of declared gate selection and reuse vs. execute/forced-rerun
/// disposition for an exact `arc verify` invocation.
///
/// Performs zero gate execution, zero preparation work, zero ledger locks or writes,
/// and writes zero receipts or retention refs.
#[allow(clippy::too_many_arguments)]
fn verify_dry_run(
    ctx: &Ctx,
    store: &Store,
    reference: &str,
    landing_gates: Option<(&str, &[(String, gates::Gate)])>,
    event: GateEvent,
    all: bool,
    parallel: bool,
    rerun: bool,
    gate: Option<&str>,
    against: Option<&str>,
    has_falsified_by: bool,
    json: bool,
) -> Result<i32> {
    let (change_id, mut st) = ctx.load_state(store, reference)?;
    if let Some((target, _)) = landing_gates {
        st.target_branch = target.to_string();
    }
    let repository = gitio::toplevel(&ctx.cwd)?.display().to_string();
    let repository_id = store.repository_id.clone();

    let (
        selector,
        declarations,
        selected_names,
        change_head,
        against_branch,
        against_target_revision,
        evaluated_revision,
        evaluated_tree,
        evaluated_tree_kind,
        answering_label,
    ) = if let Some(target) = against {
        st.target_branch = target.to_string();
        let declarations = ctx.declarations(&st)?.gates;
        let required: Vec<String> = declarations
            .required_for_event(&st.profile, event)
            .into_iter()
            .map(|(name, _)| name.clone())
            .collect();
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
        (
            "against",
            declarations,
            required,
            change_head,
            Some(target.to_string()),
            Some(target_head),
            None,
            merged_tree,
            "merged-tree",
            "green at the merged tree",
        )
    } else if all {
        let declarations = if let Some((_, planned)) = landing_gates {
            gates::GatesFile {
                gates: planned.iter().cloned().collect(),
                ..Default::default()
            }
        } else {
            ctx.declarations(&st)?.gates
        };
        let required: Vec<String> = declarations
            .required_for_event(&st.profile, event)
            .into_iter()
            .map(|(name, _)| name.clone())
            .collect();
        let change_head = gitio::branch_head(&ctx.cwd, &st.branch)?;
        let tree = gitio::commit_tree(&ctx.cwd, &change_head)?;
        (
            "all",
            declarations,
            required,
            change_head.clone(),
            None,
            None,
            Some(change_head),
            tree,
            "branch-head",
            "green at head",
        )
    } else if let Some(name) = gate {
        let declarations = ctx.declarations(&st)?.gates;
        if !declarations.gates.contains_key(name) {
            if brief_declares_probe(&st, name) {
                bail!(
                    "gate {name:?} not declared in .arc/gates.toml; the current brief declares \
                     acceptance probe {name:?} — run `arc verify --probe {name}`"
                );
            }
            bail!("gate {name:?} not declared in .arc/gates.toml");
        }
        let change_head = gitio::branch_head(&ctx.cwd, &st.branch)?;
        let tree = gitio::commit_tree(&ctx.cwd, &change_head)?;
        (
            "gate",
            declarations,
            vec![name.to_string()],
            change_head.clone(),
            None,
            None,
            Some(change_head),
            tree,
            "branch-head",
            "green at head",
        )
    } else {
        bail!("{}", missing_selector(ctx, &st));
    };

    if !selected_names.is_empty() {
        let name_refs: Vec<&str> = selected_names.iter().map(String::as_str).collect();
        declarations.ensure_runnable(Some(&name_refs))?;
    }

    let target_head_for_dest = match &against_target_revision {
        Some(rev) => Some(rev.clone()),
        None => gitio::branch_head(&ctx.cwd, &st.target_branch).ok(),
    };
    let destination = match &against_target_revision {
        Some(rev) => status::CommitDestination::AgainstTarget(rev),
        None => status::CommitDestination::Target(target_head_for_dest.as_deref()),
    };
    let answering = Answering {
        tree: &evaluated_tree,
        head: &change_head,
        label: answering_label,
        against_target: against_target_revision.as_deref(),
        destination,
    };

    let redirected = if against_branch.is_some() {
        None
    } else {
        gate_run_ctx(ctx, &st).ok().flatten()
    };
    let eval_ctx = redirected.as_ref().unwrap_or(ctx);

    let legacy_trees = status::legacy_evidence_trees(&st, &ctx.cwd);
    let resolve_tree = |revision: &str| legacy_trees.get(revision).cloned();
    let declared_names: Vec<String> = if selector == "gate" {
        declarations.gates.keys().cloned().collect()
    } else {
        selected_names.clone()
    };
    let mut deltas: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let baselines = (event == GateEvent::Integration
        && selected_names.iter().any(|name| {
            declarations
                .gates
                .get(name)
                .is_some_and(|g| g.coverage.base_passes)
                && crate::base_pass::unobserved(&st, name)
        }))
    .then(|| crate::base_pass::sources(&ctx.cwd, store, &st, &change_head))
    .flatten();
    let checkout_clean_at_head = evaluated_revision.as_deref().is_some_and(|head| {
        gitio::head(&eval_ctx.cwd).ok().as_deref() == Some(head)
            && gitio::is_clean_for_verification(&eval_ctx.cwd).unwrap_or(false)
    });
    let reuse = !rerun;

    let mut preview_gates = Vec::with_capacity(selected_names.len());
    for name in &selected_names {
        let gate = &declarations.gates[name];
        let declared_events = if gate.events.is_empty() {
            vec!["integration", "publication"]
        } else {
            gate.events
                .iter()
                .map(|item| gate_event_label(*item))
                .collect()
        };

        let (disposition, reuse_kind, reused_event_id, reused_revision, budget_accepted, reason) =
            if gate.environment.is_some() {
                if !reuse {
                    (
                        "forced-rerun",
                        None,
                        None,
                        None,
                        None,
                        "forced by --rerun; declares environment probe (not executed in --dry-run)"
                            .to_string(),
                    )
                } else {
                    (
                        "execute",
                        None,
                        None,
                        None,
                        None,
                        "declares environment probe (not executed in --dry-run; live reuse depends on environment identity)".to_string(),
                    )
                }
            } else if let Some(evidence) = reusable_evidence_for_event(
                &ctx.cwd,
                &st,
                name,
                gate,
                &answering,
                &resolve_tree,
                None,
                event,
            ) {
                let accepted = gate
                    .destination_budget_decision(
                        crate::gate_budget::ExecutionOutcome::from_receipt(
                            evidence.result,
                            evidence.timed_out,
                        ),
                        crate::gate_budget::BudgetSurface::Integration,
                        &evidence.timing,
                    )
                    .accepted();
                if !reuse {
                    (
                        "forced-rerun",
                        None,
                        Some(evidence.event_id.clone()),
                        Some(evidence.revision.clone()),
                        Some(accepted),
                        format!(
                            "forced by --rerun (would reuse {} at {})",
                            evidence.event_id,
                            render::short_sha(&evidence.revision)
                        ),
                    )
                } else if has_falsified_by {
                    (
                        "execute",
                        None,
                        Some(evidence.event_id.clone()),
                        Some(evidence.revision.clone()),
                        Some(accepted),
                        "--falsified-by always runs".to_string(),
                    )
                } else {
                    let reason = if accepted {
                        format!(
                            "reusable passing receipt {} ({})",
                            evidence.event_id, answering.label
                        )
                    } else {
                        format!(
                            "structurally eligible receipt {} (budget not accepted; rerun with --rerun)",
                            evidence.event_id
                        )
                    };
                    (
                        "reuse",
                        Some("exact-tree"),
                        Some(evidence.event_id.clone()),
                        Some(evidence.revision.clone()),
                        Some(accepted),
                        reason,
                    )
                }
            } else if let Some((source_id, delta)) =
                (gate.selector.is_none() && gate.coverage.enabled() && checkout_clean_at_head)
                    .then(|| {
                        incremental_evidence(
                            eval_ctx,
                            &st,
                            name,
                            gate,
                            answering.tree,
                            &declared_names,
                            &mut deltas,
                            None,
                            event,
                        )
                    })
                    .flatten()
            {
                let source_ev = st.verifications.iter().find(|e| e.event_id == source_id);
                let source_rev = source_ev.map(|e| e.revision.clone());
                let accepted = source_ev.map(|e| {
                    gate.destination_budget_decision(
                        crate::gate_budget::ExecutionOutcome::from_receipt(e.result, e.timed_out),
                        crate::gate_budget::BudgetSurface::Integration,
                        &e.timing,
                    )
                    .accepted()
                });
                if !reuse {
                    (
                        "forced-rerun",
                        None,
                        Some(source_id.clone()),
                        source_rev,
                        accepted,
                        format!(
                            "forced by --rerun (arc paths would reuse {} from tree {})",
                            source_id,
                            render::short_sha(&delta.source_tree)
                        ),
                    )
                } else if has_falsified_by {
                    (
                        "execute",
                        None,
                        Some(source_id),
                        source_rev,
                        accepted,
                        "--falsified-by always runs".to_string(),
                    )
                } else {
                    (
                        "reuse",
                        Some("delta-paths"),
                        Some(source_id),
                        source_rev,
                        accepted,
                        format!(
                            "arc paths proves unchanged scope from tree {}",
                            render::short_sha(&delta.source_tree)
                        ),
                    )
                }
            } else if let Some(witness) = baselines
                .as_ref()
                .filter(|_| crate::base_pass::unobserved(&st, name))
                .and_then(|sources| sources.for_gate(name))
                .filter(|_| checkout_clean_at_head)
                .and_then(|source| {
                    let paths = deltas
                        .entry(source.baseline.tree.clone())
                        .or_insert_with(|| {
                            gates::delta_paths(&ctx.cwd, &source.baseline.tree, answering.tree)
                        })
                        .as_deref()?;
                    crate::base_pass::select(
                        &st,
                        source,
                        name,
                        gate,
                        evaluated_revision.as_deref()?,
                        answering.tree,
                        answering.against_target,
                        None,
                        paths,
                    )
                })
            {
                let source_execution = crate::base_pass::execution(&witness);
                let accepted = gate
                    .destination_budget_decision(
                        crate::gate_budget::ExecutionOutcome::completed_pass(),
                        crate::gate_budget::BudgetSurface::Integration,
                        &source_execution.timing,
                    )
                    .accepted();
                if !reuse {
                    (
                        "forced-rerun",
                        None,
                        Some(witness.baseline_event_id.clone()),
                        Some(witness.baseline.revision.clone()),
                        Some(accepted),
                        format!(
                            "forced by --rerun (base pass available from {} at {})",
                            witness.baseline_event_id,
                            render::short_sha(&witness.baseline.revision)
                        ),
                    )
                } else if has_falsified_by {
                    (
                        "execute",
                        None,
                        Some(witness.baseline_event_id.clone()),
                        Some(witness.baseline.revision.clone()),
                        Some(accepted),
                        "--falsified-by always runs".to_string(),
                    )
                } else {
                    (
                        "reuse",
                        Some("base-pass"),
                        Some(witness.baseline_event_id.clone()),
                        Some(witness.baseline.revision.clone()),
                        Some(accepted),
                        format!(
                            "base pass from {} at {}",
                            witness.baseline_event_id,
                            render::short_sha(&witness.baseline.revision)
                        ),
                    )
                }
            } else if !reuse {
                (
                    "forced-rerun",
                    None,
                    None,
                    None,
                    None,
                    "forced by --rerun (no reusable receipt at evaluated tree)".to_string(),
                )
            } else if gate.selector.is_some() {
                (
                    "execute",
                    None,
                    None,
                    None,
                    None,
                    "no exact-tree receipt; project selector not executed in --dry-run".to_string(),
                )
            } else {
                (
                    "execute",
                    None,
                    None,
                    None,
                    None,
                    "no reusable receipt at evaluated tree".to_string(),
                )
            };

        preview_gates.push(VerifyPreviewGate {
            name: name.clone(),
            command: gate.command.clone(),
            declared_events,
            declared_by: gate.declared_by.clone(),
            disposition,
            reuse_kind,
            reused_event_id,
            reused_revision,
            budget_accepted,
            reason,
        });
    }

    let preview = VerifyPreview {
        schema: VERIFY_PREVIEW_SCHEMA,
        repository,
        repository_id,
        change_id,
        branch: st.branch,
        profile: st.profile,
        event: gate_event_label(event),
        selector,
        rerun,
        parallel,
        target_branch: st.target_branch,
        against_branch,
        against_target_revision,
        change_head,
        evaluated_revision,
        evaluated_tree,
        evaluated_tree_kind,
        gates: preview_gates,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&preview)?);
        return Ok(0);
    }

    println!("dry run: verify preview (no gates run, no preparation, no receipts written)");
    println!(
        "repository: {} ({})",
        preview.repository, preview.repository_id
    );
    println!(
        "change: {} (branch {}, profile {})",
        preview.change_id, preview.branch, preview.profile
    );
    println!("event: {}", preview.event);
    match &preview.against_branch {
        Some(branch) => println!("selector: against {branch} (rerun: {})", preview.rerun),
        None => println!(
            "selector: {} (parallel: {}, rerun: {})",
            preview.selector, preview.parallel, preview.rerun
        ),
    }
    if let Some(rev) = &preview.evaluated_revision {
        println!("evaluated revision: {rev}");
    } else {
        println!("change head: {}", preview.change_head);
        if let (Some(branch), Some(target_rev)) =
            (&preview.against_branch, &preview.against_target_revision)
        {
            println!("target head: {target_rev} ({branch})");
        }
    }
    println!(
        "evaluated tree: {} ({})",
        preview.evaluated_tree, preview.evaluated_tree_kind
    );
    if preview.gates.is_empty() {
        println!("gates (0): none declared for profile {}", preview.profile);
    } else {
        println!("gates ({}):", preview.gates.len());
        for item in &preview.gates {
            let declared_by = if item.declared_by.is_empty() {
                "declaration source unavailable".to_string()
            } else {
                item.declared_by.join(", ")
            };
            println!(
                "  - {}: {} ({}; declared by {})",
                item.name, item.disposition, item.reason, declared_by
            );
        }
    }
    Ok(0)
}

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
fn verify_against(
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
        let path = super::lifecycle::worktree_path_for(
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
fn gate_run_ctx(ctx: &Ctx, st: &ChangeState) -> Result<Option<Ctx>> {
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
fn phase_counts_at_head(phase: ProbePhase) -> bool {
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
fn warn_if_attested_off_head(ctx: &Ctx, st: &state::ChangeState, tested_revision: &str) {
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
fn ensure_at_change_head(ctx: &Ctx, st: &state::ChangeState) -> Result<()> {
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
fn brief_declares_probe(state: &state::ChangeState, name: &str) -> bool {
    state
        .latest_brief()
        .is_some_and(|brief| brief.acceptance_probes.iter().any(|p| p.name == name))
}

fn start_verification_run(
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
fn start_verification_run_for_event(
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
struct Answering<'a> {
    tree: &'a str,
    /// The change's head, which a commit-bound gate's evidence must name.
    head: &'a str,
    label: &'a str,
    /// The target head a synthesized merge of `head` was computed against.
    against_target: Option<&'a str>,
    /// Destination context for commit-bound gate carry and provenance checks.
    destination: status::CommitDestination<'a>,
}

/// Which of a run's gates are answered by evidence already recorded, and
/// which are left to run.
struct Partition<'a> {
    budget_refused: usize,
    reused: Vec<(String, String)>,
    delta_reuses: Vec<(String, String, DeltaSelection)>,
    base_reuses: Vec<(String, crate::base_pass::Selected)>,
    to_run: Vec<(&'a String, &'a gates::Gate)>,
}

/// Answer each gate from a pass already recorded for this content where one
/// exists, unless `reuse` is off, and print the gates that will not run.
///
/// `ctx` is the checkout holding that content: incremental reuse asks a
/// project selector about it, and a commit-bound gate's merge evidence is told
/// apart by its parents there.
fn partition<'a>(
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
fn reusable_evidence_for_event<'a>(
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
fn incremental_evidence(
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
fn append_base_reuses(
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
fn append_delta_reuses(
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
fn append_reuses(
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
        super::squash::squash_for_snapshot(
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
        super::review::snapshot(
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

/// The verification `snapshot --verify` runs once the patchset is recorded:
/// every required gate, or the named ones, each answered by a pass already
/// recorded for this tree unless `rerun` is set.
fn verify_recorded(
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
    let request = super::review::SnapshotRequest::validate(
        ctx,
        &store,
        &change_id,
        contributors,
        solo,
        &journal_refs,
        thread,
    )?;
    if super::claims::owns_live_claim(ctx, reference)? {
        let code = super::claims::stage(ctx, reference, StageArg::Verifying, None, None, false)?;
        if code != 0 {
            return Ok(code);
        }
    }
    super::review::record_snapshot(ctx, &store, &change_id, None, None, request)?;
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

/// Options for [`rebase`].
#[derive(Debug, Default)]
pub struct RebaseOptions {
    /// Explicit open parent change to replay the child's own commit range onto,
    /// keeping the child's final integration target unchanged.
    pub parent: Option<String>,
    /// Finish an interrupted guarded stacked rebase after resolving conflicts.
    pub continue_rebase: bool,
    /// Abort an interrupted guarded stacked rebase and restore pre-rebase state.
    pub abort: bool,
    /// Run every required gate at the replayed head.
    pub verify: bool,
    /// Explicit contributor list for the recorded patchset.
    pub contributors: Option<Vec<String>>,
    /// Declare the invoking actor as sole contributor.
    pub solo: bool,
}

/// Replay a change's branch onto its target branch (or an explicit open parent
/// change with `--parent`) and record the result.
///
/// Where Git can, arc performs the replay itself with `git replay` in an
/// isolated repository and reads the new tip from the ref that replay
/// updated, so a replay is mechanical because arc produced it, not because
/// anything in the project afterwards says one happened. A `git rebase`
/// fallback that completes is ordinary work.
///
/// The replay runs in the worktree that holds the branch: its index and state
/// files are the only place a stopped rebase can be continued from. A conflict
/// stops the rebase and leaves it in progress, because the partial resolution
/// is a person's work and aborting would discard it.
pub fn rebase(ctx: &Ctx, reference: &str, options: RebaseOptions) -> Result<i32> {
    if options.abort {
        if options.parent.is_some()
            || options.continue_rebase
            || options.verify
            || options.contributors.is_some()
            || options.solo
        {
            bail!("--abort cannot be combined with --parent, --continue, --verify, --contributors, or --solo");
        }
        return rebase_abort_stacked(ctx, reference);
    }
    if options.continue_rebase {
        if options.parent.is_some() {
            bail!("--continue cannot be combined with --parent");
        }
        return rebase_continue_stacked(
            ctx,
            reference,
            options.verify,
            options.contributors,
            options.solo,
        );
    }
    if let Some(parent_ref) = options.parent {
        return rebase_onto_parent(
            ctx,
            reference,
            &parent_ref,
            options.verify,
            options.contributors,
            options.solo,
        );
    }

    let verify_requested = options.verify;
    let started_at = chrono::Utc::now();
    let requested_contributors =
        super::review::contributor_declaration(ctx, options.contributors, options.solo)?;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    // Held from the claim check until the replayed head is recorded: a claim
    // taken while the replay runs would otherwise refuse the patchset after
    // the branch has moved.
    let transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    if st.is_closed() {
        eprintln!("{change_id} is closed; its branch has nothing left to replay");
        return Ok(status::Blocker::Closed.exit_code());
    }
    if let Some(pending) = store.rebase_intent(&change_id)? {
        eprintln!(
            "{change_id} has a guarded stacked rebase onto {} in progress; finish it with \
             `arc rebase {change_id} --continue` or restore the pre-rebase branch with \
             `arc rebase {change_id} --abort`",
            pending.parent_change_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    let wt = replay_worktree(ctx, &st)?;
    // Both refusals describe the same worktree, and a stopped rebase is also
    // dirty, so the more specific state is named first or the advice is wrong.
    if gitio::rebase_in_progress(&wt)? {
        let worktree = wt.display();
        eprintln!(
            "{change_id} is already mid-rebase in {worktree}; finish it with \
             `git -C {worktree} rebase --continue` or abandon it with `--abort`"
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if !gitio::is_clean(&wt)? {
        let dirt = gitio::dirt(&wt)?;
        eprintln!(
            "worktree {} carries {}; commit the work in progress or copy it aside before rebasing, or the replay has uncommitted work to reconcile",
            wt.display(),
            describe_dirt(dirt)
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }

    let target_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.target_branch))?;
    let head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?;
    // Recorded authorship and run evidence are established at the original
    // head, before mechanical replay changes the commits' timestamps.
    let replay_of = st
        .latest_patchset()
        .filter(|patchset| patchset.head == head);
    if gitio::is_ancestor(&ctx.cwd, &target_head, &head)? {
        println!(
            "{} already carries {} at {target_head}; nothing to replay",
            st.branch, st.target_branch
        );
        if st
            .latest_patchset()
            .is_none_or(|patchset| patchset.head != head)
        {
            println!("head {head} is not recorded; record it with `arc snapshot {change_id}`");
        }
        return Ok(0);
    }
    // The replayed head is recorded as a patchset, so a claim that would
    // refuse that recording refuses the rebase while the branch is untouched.
    super::review::ensure_attribution_over_claim(
        ctx,
        &st,
        requested_contributors.is_some(),
        chrono::Utc::now(),
    )?;
    // Replayed commits take the repository's committer identity; refuse a
    // missing or reserved-domain committer before moving the branch or writing
    // retention refs so snapshot cannot fail after the branch has moved.
    gitio::replay_committer_identity(&wt)?;

    let carry_approval = replay_of.is_some()
        && requested_contributors.is_none()
        && ctx.on_behalf_of.is_none()
        && st.latest_verdict().is_some_and(|verdict| {
            verdict.verdict == crate::model::Verdict::Approved && verdict.provisional.is_none()
        })
        && ctx.report(&store, &st).is_ok_and(|report| {
            report.has_valid_approval
                && !report.approval_waived_by_debt
                && report
                    .verdict
                    .is_some_and(|verdict| verdict.valid_for_current_head)
        });

    let replay_attribution =
        if replay_of.is_none() && requested_contributors.is_none() && ctx.on_behalf_of.is_none() {
            let (base, _) = super::review::patchset_base(ctx, &st, &head)?;
            super::snapshot_attribution::from_runs(
                ctx,
                &store,
                &st,
                &store.load_events(&change_id)?,
                &base,
                &head,
            )
            .ok()
            .flatten()
        } else {
            None
        };

    let _slot_use = crate::slots::exclusive_in(&wt)?;
    let retained = crate::retention::replayed(&ctx.cwd, &store, &change_id, &target_head, &head)?;
    let (retentions, _) = crate::retention::creations(&ctx.cwd, &retained)?;
    gitio::update_refs(&ctx.cwd, &retentions)
        .context("cannot hold the cited commits the rebase replaces; nothing was replayed")?;
    for created in &retentions {
        println!("retained: {} {}", created.name, created.new);
    }
    match gitio::replay(&wt, &st.branch, &target_head, &head)? {
        gitio::ReplayOutcome::Stopped => {
            let conflicts = gitio::unmerged_paths(&wt)?;
            println!(
                "rebase of {} onto {} stopped on a conflict; it is left in progress",
                st.branch, st.target_branch
            );
            for path in &conflicts {
                println!("  - {path}");
            }
            let worktree = wt.display();
            println!("resolve each file, then:");
            println!("  git -C {worktree} add <path>");
            println!("  git -C {worktree} rebase --continue");
            println!("  arc snapshot {change_id}            # record the replayed head");
            println!("  arc snapshot {change_id} --verify   # and run every required gate");
            Ok(status::Blocker::NeedsRebase.exit_code())
        }
        outcome => {
            // A replay arc performed names its own tip; a fallback rebase is
            // read from the branch it moved like any other snapshot.
            let replayed = match &outcome {
                gitio::ReplayOutcome::Replayed { tip } => tip.clone(),
                _ => gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &st.branch))?,
            };
            println!(
                "rebased {} onto {} at {replayed}",
                st.branch, st.target_branch
            );
            crate::journal::auto_log(
                ctx,
                &st.slug,
                &format!(
                    "rebased {change_id} onto {} at {replayed}",
                    st.target_branch
                ),
            );
            let request = match (&outcome, replay_of, replay_attribution) {
                (gitio::ReplayOutcome::Replayed { tip }, Some(patchset), _) => {
                    super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        tip.clone(),
                        requested_contributors,
                        carry_approval,
                    )
                }
                (gitio::ReplayOutcome::Replayed { tip }, None, Some(attribution)) => {
                    super::review::SnapshotRequest::replayed_runs(attribution, tip.clone())
                }
                (_, Some(patchset), _)
                    if carry_approval
                        && gitio::identical_fallback_replay(
                            &ctx.cwd,
                            &patchset.base,
                            &patchset.head,
                            &target_head,
                            &replayed,
                        )
                        .unwrap_or(false) =>
                {
                    super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        replayed.clone(),
                        None,
                        true,
                    )
                }
                _ => super::review::SnapshotRequest::attributed(requested_contributors),
            }
            .rebased_at(started_at);
            let patchset_id = super::review::snapshot_holding(
                ctx,
                &store,
                &change_id,
                &transition,
                None,
                None,
                request,
            )?;
            // Verification takes the lock for each run it records.
            drop(transition);
            let code = verify_recorded(ctx, reference, verify_requested, Vec::new(), false, false)?;
            // The gates the replayed head owes are advice about a rebase that
            // already stands, so a failure to evaluate them is a warning and
            // never the rebase's result.
            match ctx
                .load_state(&store, reference)
                .and_then(|(_, replayed_state)| ctx.report(&store, &replayed_state))
            {
                Ok(report) => print!("{}", render::gates_owed(&report)),
                Err(error) => eprintln!(
                    "warning: {patchset_id} is recorded at {replayed}; the gates it owes could not be evaluated: {error:#}"
                ),
            }
            Ok(code)
        }
    }
}

fn short_rev(rev: &str) -> &str {
    &rev[..rev.len().min(8)]
}

/// Acquire transition locks for two distinct changes in canonical lexicographical
/// order to prevent lock-inversion deadlocks across concurrent rebases.
fn lock_two_transitions(
    store: &Store,
    first_id: &str,
    second_id: &str,
) -> Result<(crate::store::TransitionLock, crate::store::TransitionLock)> {
    if first_id == second_id {
        bail!("cannot lock the same change {first_id} twice");
    }
    if first_id < second_id {
        let first = store.lock_transition(first_id)?;
        let second = store.lock_transition(second_id)?;
        Ok((first, second))
    } else {
        let second = store.lock_transition(second_id)?;
        let first = store.lock_transition(first_id)?;
        Ok((first, second))
    }
}

fn validate_parent_open(parent_id: &str, parent_st: &ChangeState) -> Result<()> {
    let Some(closure) = &parent_st.closure else {
        return Ok(());
    };
    match closure.outcome {
        Closure::Integrated => bail!(
            "parent change {parent_id} is already integrated into {}; replay onto {} with `arc rebase` instead",
            parent_st.target_branch,
            parent_st.target_branch
        ),
        Closure::Abandoned => bail!(
            "parent change {parent_id} is abandoned; cannot replay onto a closed or retired parent"
        ),
        Closure::Superseded => {
            let suffix = closure
                .superseded_by
                .as_deref()
                .map(|by| format!(" by {by}"))
                .unwrap_or_default();
            bail!(
                "parent change {parent_id} is superseded{suffix}; replay onto the active change instead"
            )
        }
    }
}

/// Resolve the child's upstream replay boundary (`previous_base`) in Git history.
///
/// Prefers the projected base of the latest patchset (or opening base when no
/// patchset exists) if it is an ancestor of `child_head`; falls back to the raw
/// recorded base when a rewrite on the parent advanced the projected base while
/// the child branch still sits on the pre-rewrite parent commit.
fn resolve_previous_base(
    cwd: &Path,
    store: &Store,
    change_id: &str,
    st: &ChangeState,
    child_head: &str,
) -> Result<String> {
    let projected = st
        .latest_patchset()
        .map(|ps| ps.base.as_str())
        .unwrap_or(st.base.as_str());
    if gitio::commit_exists(cwd, projected)? && gitio::is_ancestor(cwd, projected, child_head)? {
        return Ok(projected.to_string());
    }
    let events = store.load_events(change_id)?;
    let raw = events
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::PatchsetAdded { base, .. } => Some(base.clone()),
            _ => None,
        })
        .or_else(|| {
            events.iter().find_map(|event| match &event.payload {
                Payload::ChangeOpened { base, .. } => Some(base.clone()),
                _ => None,
            })
        });
    if let Some(raw) = raw {
        if gitio::commit_exists(cwd, &raw)? && gitio::is_ancestor(cwd, &raw, child_head)? {
            return Ok(raw);
        }
    }
    bail!(
        "cannot determine replay boundary for {change_id}: recorded base {} is not an ancestor of {} at {}",
        short_rev(projected),
        st.branch,
        short_rev(child_head)
    )
}

/// Refuse direct self-parenting and transitive cycles across `blocked_by`,
/// open stack bases, persisted stacked rebase intents, and Git ancestry.
fn ensure_no_parent_cycle(
    cwd: &Path,
    store: &Store,
    child_id: &str,
    parent_id: &str,
    previous_base: &str,
    child_head: &str,
    parent_head: &str,
) -> Result<()> {
    if child_id == parent_id {
        bail!("cannot rebase {child_id} onto itself");
    }
    let states = store.readable_states()?;
    // 1. Dependency cycle via blocked_by.
    let mut pending = vec![parent_id];
    let mut visited = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if id == child_id {
            bail!(
                "cyclic parent chain: {parent_id} depends on {child_id} via blocked-by; refusing to rebase {child_id} onto {parent_id}"
            );
        }
        if !visited.insert(id) {
            continue;
        }
        if let Some(state) = states.get(id) {
            pending.extend(state.blocked_by.iter().map(String::as_str));
        }
    }
    // 2. Active stacked-rebase cycle via persisted rebase intents.
    let intents = store.rebase_intents()?;
    let intent_parent: BTreeMap<&str, &str> = intents
        .iter()
        .map(|intent| (intent.change_id.as_str(), intent.parent_change_id.as_str()))
        .collect();
    let mut cursor = parent_id;
    let mut seen_intents = BTreeSet::new();
    while seen_intents.insert(cursor) {
        let Some(&next) = intent_parent.get(cursor) else {
            break;
        };
        if next == child_id {
            bail!(
                "cyclic parent chain: {parent_id} has an in-progress stacked rebase pointing back to {child_id}"
            );
        }
        cursor = next;
    }
    // 3. Open stack base -> head cycle across open changes.
    let mut head_to_changes: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (id, state) in &states {
        if state.closure.is_some() {
            continue;
        }
        if let Ok(branch_head) = gitio::branch_head(cwd, &state.branch) {
            head_to_changes
                .entry(branch_head)
                .or_default()
                .push(id.as_str());
        }
        if let Some(ps) = state.latest_patchset() {
            head_to_changes
                .entry(ps.head.clone())
                .or_default()
                .push(id.as_str());
        }
    }
    let mut stack_pending = vec![parent_id];
    let mut stack_visited = BTreeSet::new();
    while let Some(id) = stack_pending.pop() {
        if !stack_visited.insert(id) {
            continue;
        }
        let Some(state) = states.get(id) else {
            continue;
        };
        let base_rev = state
            .latest_patchset()
            .map(|ps| ps.base.as_str())
            .unwrap_or(state.base.as_str());
        if let Some(below) = head_to_changes.get(base_rev) {
            for &below_id in below {
                if below_id == id {
                    continue;
                }
                if below_id == child_id {
                    bail!(
                        "cyclic parent chain: {parent_id}'s base stack already rests on {child_id}; refusing to rebase {child_id} onto {parent_id}"
                    );
                }
                stack_pending.push(below_id);
            }
        }
    }
    // 4. Git ancestry cycle: parent already descends from child's own commits.
    if previous_base != child_head && gitio::is_ancestor(cwd, child_head, parent_head)? {
        bail!(
            "cyclic parent chain: parent change {parent_id} at {} already descends from {child_id} at {}",
            short_rev(parent_head),
            short_rev(child_head)
        );
    }
    Ok(())
}

/// Extract a strictly linear single-parent commit sequence from `base` (exclusive)
/// to `head` (inclusive), oldest first.
fn extract_linear_range(cwd: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    let commits = gitio::range_commits_with_parents(cwd, base, head)?;
    if commits.is_empty() {
        bail!(
            "no commits in {}..{} to replay",
            short_rev(base),
            short_rev(head)
        );
    }
    let mut expected_parent = base;
    let mut oids = Vec::with_capacity(commits.len());
    for (oid, parents) in &commits {
        if parents.len() != 1 {
            bail!(
                "cannot replay non-linear history containing commit {} ({} parents) in {}..{}; linearize the range first",
                short_rev(oid),
                parents.len(),
                short_rev(base),
                short_rev(head)
            );
        }
        if parents[0] != expected_parent {
            bail!(
                "commit range {}..{} is not a single linear chain at {}",
                short_rev(base),
                short_rev(head),
                short_rev(oid)
            );
        }
        expected_parent = oid;
        oids.push(oid.clone());
    }
    if expected_parent != head {
        bail!(
            "commit range {}..{} did not end at {}",
            short_rev(base),
            short_rev(head),
            short_rev(head)
        );
    }
    Ok(oids)
}

fn ensure_no_conflicting_rewrites(store: &Store, old_commits: &[String]) -> Result<()> {
    let rewrites = store.rewrites()?;
    for oid in old_commits {
        let current = rewrites.current(oid)?;
        if current != *oid {
            bail!(
                "commit {} in the range to replay is already mapped to {} by an active history rewrite; resolve or withdraw that rewrite first",
                short_rev(oid),
                short_rev(&current)
            );
        }
    }
    Ok(())
}

fn ensure_target_declared_actor_if_readable(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
) -> Result<()> {
    ctx.ensure_declared_actor(store)?;
    if !ctx.actor_source.declared() && ctx.on_behalf_of.is_none() {
        if let Ok(declarations) = crate::declarations::for_change(&ctx.cwd, st) {
            if !declarations.target_unreadable && declarations.policy.policy.require_declared_actor
            {
                ctx.ensure_target_declares_actor(st)?;
            }
        }
    }
    Ok(())
}

fn commit_metadata_matches(old: &gitio::RawCommit, new: &gitio::RawCommit) -> bool {
    old.author.name == new.author.name
        && old.author.email == new.author.email
        && old.author.date == new.author.date
        && old.message == new.message
}

/// Build an exact, verified old-to-new commit mapping for `old_commits`
/// replayed onto `parent_rev` ending at `new_head`.
fn build_rebase_mapping(
    cwd: &Path,
    old_commits: &[String],
    parent_rev: &str,
    new_head: &str,
    captured: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Option<String>>> {
    if !gitio::is_ancestor(cwd, parent_rev, new_head)? {
        bail!(
            "replayed head {} does not descend from pinned parent revision {}",
            short_rev(new_head),
            short_rev(parent_rev)
        );
    }
    let new_with_parents = gitio::range_commits_with_parents(cwd, parent_rev, new_head)?;
    if new_with_parents.is_empty() {
        if new_head != parent_rev {
            bail!(
                "replayed range {}..{} is empty but head {} differs from parent {}",
                short_rev(parent_rev),
                short_rev(new_head),
                short_rev(new_head),
                short_rev(parent_rev)
            );
        }
        return Ok(old_commits.iter().map(|old| (old.clone(), None)).collect());
    }
    let mut expected_parent = parent_rev;
    let mut new_commits = Vec::with_capacity(new_with_parents.len());
    for (oid, parents) in &new_with_parents {
        if parents.len() != 1 || parents[0] != expected_parent {
            bail!(
                "replayed range {}..{} is not a single linear chain at {}",
                short_rev(parent_rev),
                short_rev(new_head),
                short_rev(oid)
            );
        }
        expected_parent = oid;
        new_commits.push(oid.clone());
    }
    if expected_parent != new_head {
        bail!(
            "replayed range {}..{} did not end at {}",
            short_rev(parent_rev),
            short_rev(new_head),
            short_rev(new_head)
        );
    }

    if new_commits.len() > old_commits.len() {
        bail!(
            "replayed range has {} commit(s) while the original range had {}; record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {}`",
            new_commits.len(),
            old_commits.len(),
            parent_rev
        );
    }

    // Validate captured pairs against old_commits and new_commits ordering.
    let old_index: BTreeMap<&str, usize> = old_commits
        .iter()
        .enumerate()
        .map(|(idx, oid)| (oid.as_str(), idx))
        .collect();
    let new_index: BTreeMap<&str, usize> = new_commits
        .iter()
        .enumerate()
        .map(|(idx, oid)| (oid.as_str(), idx))
        .collect();

    let mut anchors: Vec<(usize, usize)> = Vec::new();
    for (old, new) in captured {
        let Some(&oi) = old_index.get(old.as_str()) else {
            bail!(
                "captured rebase pair names commit {} outside the original range",
                short_rev(old)
            );
        };
        let Some(&ni) = new_index.get(new.as_str()) else {
            bail!(
                "captured rebase pair for {} names {} outside the replayed range; record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {}`",
                short_rev(old),
                short_rev(new),
                parent_rev
            );
        };
        anchors.push((oi, ni));
    }
    anchors.sort_by_key(|&(oi, _)| oi);
    for window in anchors.windows(2) {
        if window[0].0 >= window[1].0 || window[0].1 >= window[1].1 {
            bail!("captured rebase commit pairs are not strictly ordered");
        }
    }

    // Verify every unanchored segment by metadata and (when metadata is not
    // unique within the segment) stable Git patch-id, requiring a single
    // strictly increasing assignment across both equal-count and dropped-commit
    // outcomes.
    let old_refs: Vec<&str> = old_commits.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_commits.iter().map(String::as_str).collect();
    let old_raw = gitio::read_commits(cwd, &old_refs)?;
    let new_raw = gitio::read_commits(cwd, &new_refs)?;

    let mut matched: BTreeMap<usize, usize> = BTreeMap::new();
    let mut prev_old = 0usize;
    let mut prev_new = 0usize;
    let mut segments = anchors;
    segments.push((old_commits.len(), new_commits.len()));

    for (seg_old_end, seg_new_end) in segments {
        let old_len = seg_old_end - prev_old;
        let new_len = seg_new_end - prev_new;
        if new_len > old_len {
            bail!(
                "replayed segment has {} commit(s) while the original segment had {}; record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {}`",
                new_len,
                old_len,
                parent_rev
            );
        }
        if new_len > 0 {
            let meta: Vec<Vec<bool>> = (0..new_len)
                .map(|j| {
                    (0..old_len)
                        .map(|i| {
                            commit_metadata_matches(&old_raw[prev_old + i], &new_raw[prev_new + j])
                        })
                        .collect()
                })
                .collect();
            let needs_patch_id = meta
                .iter()
                .any(|row| row.iter().filter(|&&m| m).count() > 1)
                || (0..old_len).any(|a| {
                    ((a + 1)..old_len).any(|b| {
                        commit_metadata_matches(&old_raw[prev_old + a], &old_raw[prev_old + b])
                    })
                });
            let allowed: Vec<Vec<bool>> = if needs_patch_id {
                let old_pids: Vec<_> = old_commits[prev_old..seg_old_end]
                    .iter()
                    .map(|oid| gitio::patch_id(cwd, oid))
                    .collect::<Result<_>>()?;
                let new_pids: Vec<_> = new_commits[prev_new..seg_new_end]
                    .iter()
                    .map(|oid| gitio::patch_id(cwd, oid))
                    .collect::<Result<_>>()?;
                (0..new_len)
                    .map(|j| {
                        let strong: Vec<bool> = (0..old_len)
                            .map(|i| {
                                meta[j][i] && old_pids[i].is_some() && old_pids[i] == new_pids[j]
                            })
                            .collect();
                        if strong.iter().any(|&s| s) {
                            strong
                        } else {
                            meta[j].clone()
                        }
                    })
                    .collect()
            } else {
                meta
            };

            let mut dp = vec![vec![0u8; old_len + 1]; new_len + 1];
            dp[new_len].fill(1);
            for j in (0..new_len).rev() {
                for i in (0..old_len).rev() {
                    let take = if allowed[j][i] { dp[j + 1][i + 1] } else { 0 };
                    dp[j][i] = dp[j][i + 1].saturating_add(take).min(2);
                }
            }
            if dp[0][0] != 1 {
                let detail = if dp[0][0] == 0 {
                    "no matching commit sequence"
                } else {
                    "multiple candidate commits match"
                };
                bail!(
                    "cannot unambiguously map replayed commits back to original range ({} -> {} commits: {detail}); record the mapping explicitly with `arc history rewrite --map` and `arc snapshot --base {parent_rev}`",
                    old_commits.len(),
                    new_commits.len()
                );
            }
            let mut i = 0usize;
            for (j, row) in allowed.iter().enumerate() {
                while !(row[i] && dp[j + 1][i + 1] == 1) {
                    i += 1;
                }
                matched.insert(prev_old + i, prev_new + j);
                i += 1;
            }
        }
        if seg_old_end < old_commits.len() && seg_new_end < new_commits.len() {
            matched.insert(seg_old_end, seg_new_end);
            prev_old = seg_old_end + 1;
            prev_new = seg_new_end + 1;
        }
    }

    let mut mapping = BTreeMap::new();
    for (oi, old) in old_commits.iter().enumerate() {
        let successor = matched.get(&oi).map(|&ni| new_commits[ni].clone());
        mapping.insert(old.clone(), successor);
    }
    Ok(mapping)
}

fn rewrite_mapping_already_published(
    store: &Store,
    mapping: &BTreeMap<String, Option<String>>,
) -> Result<Option<String>> {
    let read = store.read()?;
    let events = read.repository_events()?;
    let scope = read.scope()?;
    let active = crate::rewrite::active_assertions(events, scope)?;
    Ok(active
        .into_iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::HistoryRewritten {
                mapping: recorded, ..
            } if recorded == mapping => Some(event.event_id.clone()),
            _ => None,
        }))
}

#[allow(clippy::too_many_arguments)]
fn complete_stacked_rebase(
    ctx: &Ctx,
    store: &Store,
    reference: &str,
    child_id: &str,
    child_st: &ChangeState,
    parent_id: &str,
    parent_rev: &str,
    old_head: &str,
    replayed_tip: &str,
    mapping: BTreeMap<String, Option<String>>,
    request: super::review::SnapshotRequest,
    child_transition: crate::store::TransitionLock,
    parent_transition: crate::store::TransitionLock,
    mut persisted_state: Option<crate::store::StackedRebaseState>,
    verify_requested: bool,
) -> Result<i32> {
    let mut refs = BTreeMap::new();
    refs.insert(
        format!("refs/heads/{}", child_st.branch),
        crate::rewrite::RefMove {
            old: old_head.to_string(),
            new: replayed_tip.to_string(),
        },
    );
    let reason = format!(
        "rebased {child_id} onto parent {parent_id} at {}",
        short_rev(parent_rev)
    );
    let count = mapping.len();

    // Acquire repository-events lock AFTER per-change transition locks to uphold
    // the global lock hierarchy. Validate the rewrite map before appending the
    // patchset so a contradicting map never leaves partial state.
    let repository_events = store.lock_repository_events()?;
    let existing_rewrite = rewrite_mapping_already_published(store, &mapping)?;
    let (prepared_rewrite, retention_plan) = if existing_rewrite.is_none() {
        let retention = crate::retention::plan(&ctx.cwd, store, &mapping, &refs)?;
        let event = super::history::prepare_mapping(
            ctx,
            store,
            mapping.clone(),
            reason,
            Some("arc rebase".into()),
            refs,
            retention.retain.clone(),
        )?;
        store.ensure_repository_event_allowed(&event)?;
        (Some(event), Some(retention))
    } else {
        (None, None)
    };

    if let Some(retention) = &retention_plan {
        let (held, _) = crate::retention::creations(&ctx.cwd, &retention.retain)?;
        gitio::update_refs(&ctx.cwd, &held)?;
        for created in &held {
            println!("retained: {} {}", created.name, created.new);
        }
        super::rewrite::report_unretained(&retention.gone);
    }

    let patchset_id = if let Some(already) = persisted_state
        .as_ref()
        .and_then(|s| s.recorded_patchset_id.clone())
    {
        already
    } else {
        let patchset_id = super::review::snapshot_holding(
            ctx,
            store,
            child_id,
            &child_transition,
            Some(parent_rev.to_string()),
            None,
            request,
        )?;
        if let Some(state) = persisted_state.as_mut() {
            state.recorded_patchset_id = Some(patchset_id.clone());
            state.completed_head = Some(replayed_tip.to_string());
            store.write_rebase_intent(state)?;
        }
        patchset_id
    };

    let rewrite_event_id = match (existing_rewrite, prepared_rewrite) {
        (Some(id), _) => id,
        (None, Some(mut event)) => {
            store
                .append_local_repository_event(&mut event)
                .with_context(|| {
                    format!(
                        "{patchset_id} is recorded at {replayed_tip}, but the {count}-commit \
                         history-rewritten map failed to publish; finish publishing with \
                         `arc rebase {child_id} --continue`"
                    )
                })?;
            println!("history rewrite recorded: {count} revisions");
            println!("rewrite: {}", event.event_id);
            event.event_id.clone()
        }
        (None, None) => unreachable!("either an existing rewrite or a prepared event exists"),
    };

    if persisted_state.is_some() {
        store.clear_rebase_intent(child_id)?;
    }

    println!(
        "rebased {} onto parent {parent_id} ({}) at {replayed_tip}",
        child_st.branch,
        short_rev(parent_rev)
    );
    crate::journal::auto_log(
        ctx,
        &child_st.slug,
        &format!(
            "rebased {child_id} onto parent {parent_id} ({}) at {replayed_tip} (rewrite {rewrite_event_id})",
            short_rev(parent_rev)
        ),
    );

    // Verification takes its own locks for each run it records.
    drop(repository_events);
    drop(parent_transition);
    drop(child_transition);

    let code = verify_recorded(ctx, reference, verify_requested, Vec::new(), false, false)?;
    match ctx
        .load_state(store, reference)
        .and_then(|(_, replayed_state)| ctx.report(store, &replayed_state))
    {
        Ok(report) => print!("{}", render::gates_owed(&report)),
        Err(error) => eprintln!(
            "warning: {patchset_id} is recorded at {replayed_tip}; the gates it owes could not be evaluated: {error:#}"
        ),
    }
    Ok(code)
}

fn rebase_onto_parent(
    ctx: &Ctx,
    reference: &str,
    parent_ref: &str,
    verify_requested: bool,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<i32> {
    let started_at = chrono::Utc::now();
    let requested_contributors = super::review::contributor_declaration(ctx, contributors, solo)?;
    let store = ctx.store()?;
    let child_id = store.resolve_change(reference)?;
    let parent_id = store.resolve_change(parent_ref)?;
    if child_id == parent_id {
        bail!("cannot rebase {child_id} onto itself");
    }

    // Phase 1: Initial pinning outside locks.
    let initial_child = store.state(&child_id)?;
    if initial_child.closure.is_some() {
        eprintln!("{child_id} is closed; its branch has nothing left to replay");
        return Ok(status::Blocker::Closed.exit_code());
    }
    let initial_parent = store.state(&parent_id)?;
    validate_parent_open(&parent_id, &initial_parent)?;
    if initial_parent.target_branch != initial_child.target_branch {
        bail!(
            "parent change {parent_id} targets {} while {child_id} targets {}; stacked rebase requires the same integration target",
            initial_parent.target_branch,
            initial_child.target_branch
        );
    }
    if initial_parent.branch == initial_child.branch {
        bail!(
            "parent change {parent_id} and {child_id} share branch {:?}; stacked rebase requires distinct branches",
            initial_child.branch
        );
    }
    if let Some(pending) = store.rebase_intent(&child_id)? {
        eprintln!(
            "{child_id} already has a guarded stacked rebase onto {} in progress; finish it with \
             `arc rebase {child_id} --continue` or restore the pre-rebase branch with \
             `arc rebase {child_id} --abort`",
            pending.parent_change_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if store.rebase_intent(&parent_id)?.is_some() {
        bail!(
            "parent change {parent_id} has a stacked rebase in progress; finish or abort it before replaying {child_id} onto it"
        );
    }

    let pinned_child_head =
        gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &initial_child.branch))?;
    let pinned_parent_head =
        gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &initial_parent.branch))?;
    let pinned_previous_base = resolve_previous_base(
        &ctx.cwd,
        &store,
        &child_id,
        &initial_child,
        &pinned_child_head,
    )?;
    ensure_no_parent_cycle(
        &ctx.cwd,
        &store,
        &child_id,
        &parent_id,
        &pinned_previous_base,
        &pinned_child_head,
        &pinned_parent_head,
    )?;

    // Deterministic test hook for exercising intervening movement between pin and lock.
    if let Some(ready) = std::env::var_os("ARC_REBASE_PAUSE_READY") {
        let _ = std::fs::write(ready, "ready\n");
    }
    super::pause_until_released("ARC_REBASE_PAUSE")?;

    // Phase 2: Acquire canonical locks and re-verify every invariant under lock.
    let (child_transition, parent_transition) =
        lock_two_transitions(&store, &child_id, &parent_id)?;
    let child_st = store.state(&child_id)?;
    if child_st.closure.is_some() {
        eprintln!("{child_id} is closed; its branch has nothing left to replay");
        return Ok(status::Blocker::Closed.exit_code());
    }
    let parent_st = store.state(&parent_id)?;
    validate_parent_open(&parent_id, &parent_st)?;
    if parent_st.target_branch != child_st.target_branch {
        bail!(
            "parent change {parent_id} targets {} while {child_id} targets {}; stacked rebase requires the same integration target",
            parent_st.target_branch,
            child_st.target_branch
        );
    }
    if parent_st.branch == child_st.branch {
        bail!(
            "parent change {parent_id} and {child_id} share branch {:?}; stacked rebase requires distinct branches",
            child_st.branch
        );
    }
    if let Some(pending) = store.rebase_intent(&child_id)? {
        eprintln!(
            "{child_id} already has a guarded stacked rebase onto {} in progress; finish it with \
             `arc rebase {child_id} --continue` or restore the pre-rebase branch with \
             `arc rebase {child_id} --abort`",
            pending.parent_change_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if store.rebase_intent(&parent_id)?.is_some() {
        bail!(
            "parent change {parent_id} has a stacked rebase in progress; finish or abort it before replaying {child_id} onto it"
        );
    }

    let wt = replay_worktree(ctx, &child_st)?;
    if gitio::rebase_in_progress(&wt)? {
        let worktree = wt.display();
        eprintln!(
            "{change_id} is already mid-rebase in {worktree}; finish it with \
             `git -C {worktree} rebase --continue` or abandon it with `--abort`",
            change_id = child_id
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if gitio::current_branch(&wt)?.as_deref() != Some(child_st.branch.as_str()) {
        bail!(
            "worktree {} is not on branch {:?}; check out {:?} before rebasing",
            wt.display(),
            child_st.branch,
            child_st.branch
        );
    }
    if !gitio::is_clean(&wt)? {
        let dirt = gitio::dirt(&wt)?;
        eprintln!(
            "worktree {} carries {}; commit the work in progress or copy it aside before rebasing, or the replay has uncommitted work to reconcile",
            wt.display(),
            describe_dirt(dirt)
        );
        return Ok(status::Blocker::NeedsRebase.exit_code());
    }
    if let Some(parent_wt) = gitio::worktree_for_branch(&ctx.cwd, &parent_st.branch)? {
        if gitio::rebase_in_progress(&parent_wt)? {
            bail!(
                "parent change {parent_id} is mid-rebase in {}; finish or abort it before replaying {child_id} onto it",
                parent_wt.display()
            );
        }
    }

    let child_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &child_st.branch))?;
    let parent_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &parent_st.branch))?;
    if parent_head != pinned_parent_head {
        bail!(
            "parent change {parent_id} moved from {} to {} before locks were acquired; nothing was replayed — re-run `arc rebase {child_id} --parent {parent_id}`",
            short_rev(&pinned_parent_head),
            short_rev(&parent_head)
        );
    }
    if child_head != pinned_child_head {
        bail!(
            "change {child_id} moved from {} to {} before locks were acquired; nothing was replayed — re-run `arc rebase {child_id} --parent {parent_id}`",
            short_rev(&pinned_child_head),
            short_rev(&child_head)
        );
    }
    let previous_base = resolve_previous_base(&ctx.cwd, &store, &child_id, &child_st, &child_head)?;
    if previous_base != pinned_previous_base {
        bail!(
            "change {child_id}'s replay boundary changed from {} to {} before locks were acquired; nothing was replayed",
            short_rev(&pinned_previous_base),
            short_rev(&previous_base)
        );
    }
    ensure_no_parent_cycle(
        &ctx.cwd,
        &store,
        &child_id,
        &parent_id,
        &previous_base,
        &child_head,
        &parent_head,
    )?;

    if previous_base == parent_head && gitio::is_ancestor(&ctx.cwd, &parent_head, &child_head)? {
        println!(
            "{} already sits on parent {parent_id} at {parent_head}; nothing to replay",
            child_st.branch
        );
        if child_st
            .latest_patchset()
            .is_none_or(|patchset| patchset.head != child_head || patchset.base != parent_head)
        {
            println!(
                "head {child_head} is not recorded on {parent_head}; record it with `arc snapshot {child_id} --base {parent_head}`"
            );
        }
        return Ok(0);
    }

    let old_commits = extract_linear_range(&ctx.cwd, &previous_base, &child_head)?;
    ensure_no_conflicting_rewrites(&store, &old_commits)?;

    // Authority, claim, and commit-health checks before branch mutation.
    // Validate the committer identity that replay will stamp before moving the
    // branch, alongside both parent commits on the integration target and the
    // child's replayed range so post-move snapshot_holding cannot fail on
    // reserved addresses.
    gitio::replay_committer_identity(&wt)?;
    // identities carried by either range.
    ensure_target_declared_actor_if_readable(ctx, &store, &child_st)?;
    super::review::ensure_attribution_over_claim(
        ctx,
        &child_st,
        requested_contributors.is_some(),
        chrono::Utc::now(),
    )?;
    crate::git_health::guard_patchset(&ctx.cwd, &child_st.target_branch, &parent_head)?;
    crate::git_health::guard_patchset(&ctx.cwd, &previous_base, &child_head)?;

    let replay_of = child_st
        .latest_patchset()
        .filter(|patchset| patchset.head == child_head);
    let replay_attribution =
        if replay_of.is_none() && requested_contributors.is_none() && ctx.on_behalf_of.is_none() {
            super::snapshot_attribution::from_runs(
                ctx,
                &store,
                &child_st,
                &store.load_events(&child_id)?,
                &previous_base,
                &child_head,
            )
            .ok()
            .flatten()
        } else {
            None
        };

    let _slot_use = crate::slots::exclusive_in(&wt)?;
    let retained =
        crate::retention::replayed(&ctx.cwd, &store, &child_id, &previous_base, &child_head)?;
    let (retentions, _) = crate::retention::creations(&ctx.cwd, &retained)?;
    gitio::update_refs(&ctx.cwd, &retentions)
        .context("cannot hold the cited commits the rebase replaces; nothing was replayed")?;
    for created in &retentions {
        println!("retained: {} {}", created.name, created.new);
    }

    // Persist intent before mutating the branch so any post-move failure
    // (conflict, snapshot error, or rewrite publication error) remains
    // recoverable via `--continue` or `--abort`.
    let mut persisted = crate::store::StackedRebaseState {
        version: crate::store::StackedRebaseState::VERSION,
        change_id: child_id.clone(),
        branch: child_st.branch.clone(),
        worktree: wt.to_string_lossy().into_owned(),
        target_branch: child_st.target_branch.clone(),
        parent_change_id: parent_id.clone(),
        parent_branch: parent_st.branch.clone(),
        parent_rev: parent_head.clone(),
        previous_base: previous_base.clone(),
        old_head: child_head.clone(),
        old_commits: old_commits.clone(),
        replay_of_patchset: replay_of.map(|ps| ps.id.clone()),
        requested_contributors: requested_contributors.clone(),
        started_at,
        captured_mapping: BTreeMap::new(),
        recorded_patchset_id: None,
        completed_head: None,
    };
    store.write_rebase_intent(&persisted)?;

    let outcome = match gitio::replay_onto(
        &wt,
        &child_st.branch,
        &previous_base,
        &parent_head,
        &child_head,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            let unmoved = !gitio::rebase_in_progress(&wt).unwrap_or(true)
                && gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &child_st.branch))
                    .ok()
                    .as_deref()
                    == Some(child_head.as_str());
            if unmoved {
                let _ = store.clear_rebase_intent(&child_id);
            }
            return Err(error);
        }
    };

    match outcome {
        gitio::ReplayOutcome::Stopped => {
            persisted.captured_mapping = gitio::rebase_rewritten_list(&wt)?;
            store.write_rebase_intent(&persisted)?;
            let conflicts = gitio::unmerged_paths(&wt)?;
            println!(
                "rebase of {} onto parent {parent_id} ({}) stopped on a conflict; it is left in progress",
                child_st.branch,
                short_rev(&parent_head)
            );
            for path in &conflicts {
                println!("  - {path}");
            }
            let worktree = wt.display();
            println!("resolve each file, then:");
            println!("  git -C {worktree} add <path>");
            println!("  arc rebase {child_id} --continue            # finish and record mapping + patchset");
            println!("  arc rebase {child_id} --continue --verify   # and run every required gate");
            println!("or restore the pre-rebase branch:");
            println!("  arc rebase {child_id} --abort");
            Ok(status::Blocker::NeedsRebase.exit_code())
        }
        outcome => {
            let replayed = match &outcome {
                gitio::ReplayOutcome::Replayed { tip } => tip.clone(),
                _ => gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &child_st.branch))?,
            };
            persisted.completed_head = Some(replayed.clone());
            store.write_rebase_intent(&persisted)?;
            let mapping = build_rebase_mapping(
                &ctx.cwd,
                &old_commits,
                &parent_head,
                &replayed,
                &BTreeMap::new(),
            )?;
            // Never auto-grant or weaken approval across a parent change:
            // carry_approval is false, while clean mechanical replay or verified
            // identical fallback preserves inherited author coordinates.
            let request = match (&outcome, replay_of, replay_attribution) {
                (gitio::ReplayOutcome::Replayed { tip }, Some(patchset), _) => {
                    super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        tip.clone(),
                        requested_contributors,
                        false,
                    )
                }
                (gitio::ReplayOutcome::Replayed { tip }, None, Some(attribution)) => {
                    super::review::SnapshotRequest::replayed_runs(attribution, tip.clone())
                }
                (_, Some(patchset), _)
                    if gitio::identical_fallback_replay(
                        &ctx.cwd,
                        &previous_base,
                        &child_head,
                        &parent_head,
                        &replayed,
                    )
                    .unwrap_or(false) =>
                {
                    super::review::SnapshotRequest::replayed(
                        patchset.id.clone(),
                        replayed.clone(),
                        requested_contributors,
                        false,
                    )
                }
                _ => super::review::SnapshotRequest::attributed(requested_contributors),
            }
            .rebased_at(started_at);

            complete_stacked_rebase(
                ctx,
                &store,
                reference,
                &child_id,
                &child_st,
                &parent_id,
                &parent_head,
                &child_head,
                &replayed,
                mapping,
                request,
                child_transition,
                parent_transition,
                Some(persisted),
                verify_requested,
            )
        }
    }
}

fn rebase_continue_stacked(
    ctx: &Ctx,
    reference: &str,
    verify_requested: bool,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<i32> {
    let cli_contributors = super::review::contributor_declaration(ctx, contributors, solo)?;
    let store = ctx.store()?;
    let child_id = store.resolve_change(reference)?;
    let Some(initial_state) = store.rebase_intent(&child_id)? else {
        let st = store.state(&child_id)?;
        if let Ok(wt) = replay_worktree(ctx, &st) {
            if gitio::rebase_in_progress(&wt)? {
                bail!(
                    "no guarded stacked rebase state exists for {child_id}; finish the Git rebase with \
                     `git -C {} rebase --continue` and record with `arc snapshot {child_id}`",
                    wt.display()
                );
            }
        }
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };

    let (child_transition, parent_transition) =
        lock_two_transitions(&store, &child_id, &initial_state.parent_change_id)?;
    let Some(mut state) = store.rebase_intent(&child_id)? else {
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };
    let child_st = store.state(&child_id)?;
    if child_st.closure.is_some() {
        eprintln!(
            "{child_id} is closed; clear the interrupted stacked rebase with `arc rebase {child_id} --abort`"
        );
        return Ok(status::Blocker::Closed.exit_code());
    }
    let parent_st = store.state(&state.parent_change_id)?;
    validate_parent_open(&state.parent_change_id, &parent_st).with_context(|| {
        format!(
            "cannot continue stacked rebase of {child_id}; abort with `arc rebase {child_id} --abort`"
        )
    })?;
    if child_st.target_branch != state.target_branch
        || parent_st.target_branch != state.target_branch
    {
        bail!(
            "integration target changed while stacked rebase of {child_id} was in progress; abort with `arc rebase {child_id} --abort`"
        );
    }
    if child_st.branch != state.branch || parent_st.branch != state.parent_branch {
        bail!(
            "branch identity changed while stacked rebase of {child_id} was in progress; abort with `arc rebase {child_id} --abort`"
        );
    }

    let current_parent_head =
        gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &parent_st.branch))?;
    if current_parent_head != state.parent_rev {
        bail!(
            "parent change {} moved from pinned revision {} to {} while the rebase of {child_id} was in progress; abort with `arc rebase {child_id} --abort` and replay onto the new parent head",
            state.parent_change_id,
            short_rev(&state.parent_rev),
            short_rev(&current_parent_head)
        );
    }

    let wt = PathBuf::from(&state.worktree);
    if !wt.is_dir() {
        bail!("recorded rebase worktree {} no longer exists", wt.display());
    }
    if let Some(prefix) = ctx.excluded_by_sandbox(&wt)? {
        bail!(
            "recorded rebase worktree {} lies outside the sandbox at {}",
            wt.display(),
            prefix.display()
        );
    }

    let effective_contributors = cli_contributors.or_else(|| state.requested_contributors.clone());
    ensure_target_declared_actor_if_readable(ctx, &store, &child_st)?;
    super::review::ensure_attribution_over_claim(
        ctx,
        &child_st,
        effective_contributors.is_some(),
        chrono::Utc::now(),
    )?;

    let _slot_use = crate::slots::exclusive_in(&wt)?;

    let replayed_tip = if gitio::rebase_in_progress(&wt)? {
        verify_rebase_head_name(&wt, &state.branch, &child_id, "continue")?;
        let conflicts = gitio::unmerged_paths(&wt)?;
        if !conflicts.is_empty() {
            println!(
                "rebase of {} onto parent {} ({}) still has unresolved conflicts",
                state.branch,
                state.parent_change_id,
                short_rev(&state.parent_rev)
            );
            for path in &conflicts {
                println!("  - {path}");
            }
            println!(
                "resolve each file, stage with `git -C {} add <path>`, then run `arc rebase {child_id} --continue`",
                wt.display()
            );
            return Ok(status::Blocker::NeedsRebase.exit_code());
        }
        // Capture any already-replayed commits before Git deletes rebase-merge on finish.
        for (old, new) in gitio::rebase_rewritten_list(&wt)? {
            state.captured_mapping.insert(old, new);
        }
        store.write_rebase_intent(&state)?;

        match gitio::rebase_continue(&wt)? {
            gitio::ReplayOutcome::Stopped => {
                for (old, new) in gitio::rebase_rewritten_list(&wt)? {
                    state.captured_mapping.insert(old, new);
                }
                store.write_rebase_intent(&state)?;
                let conflicts = gitio::unmerged_paths(&wt)?;
                println!(
                    "rebase of {} onto parent {} ({}) stopped on another conflict; it is left in progress",
                    state.branch,
                    state.parent_change_id,
                    short_rev(&state.parent_rev)
                );
                for path in &conflicts {
                    println!("  - {path}");
                }
                let worktree = wt.display();
                println!("resolve each file, then:");
                println!("  git -C {worktree} add <path>");
                println!("  arc rebase {child_id} --continue");
                println!("or restore the pre-rebase branch:");
                println!("  arc rebase {child_id} --abort");
                return Ok(status::Blocker::NeedsRebase.exit_code());
            }
            gitio::ReplayOutcome::Rebased | gitio::ReplayOutcome::Replayed { .. } => {
                let tip = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch))?;
                state.completed_head = Some(tip.clone());
                store.write_rebase_intent(&state)?;
                tip
            }
        }
    } else {
        if gitio::current_branch(&wt)?.as_deref() != Some(state.branch.as_str()) {
            bail!(
                "worktree {} is not on branch {:?}; restore it or run `arc rebase {child_id} --abort`",
                wt.display(),
                state.branch
            );
        }
        if !gitio::is_clean(&wt)? {
            let dirt = gitio::dirt(&wt)?;
            eprintln!(
                "worktree {} carries {}; commit or clean it before finishing `arc rebase {child_id} --continue`",
                wt.display(),
                describe_dirt(dirt)
            );
            return Ok(status::Blocker::NeedsRebase.exit_code());
        }
        let live_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch))?;
        if let Some(completed) = state.completed_head.clone() {
            if live_head != completed {
                bail!(
                    "{} moved from completed replay head {} to {}; refusing to finish stacked rebase of {child_id} automatically",
                    state.branch,
                    short_rev(&completed),
                    short_rev(&live_head)
                );
            }
            completed
        } else {
            if live_head == state.old_head {
                bail!(
                    "no Git rebase is in progress and {} is still at pre-rebase head {}; no replay occurred — clear saved rebase state with `arc rebase {child_id} --abort`",
                    state.branch,
                    short_rev(&state.old_head)
                );
            }
            state.completed_head = Some(live_head.clone());
            store.write_rebase_intent(&state)?;
            live_head
        }
    };

    let mapping = build_rebase_mapping(
        &ctx.cwd,
        &state.old_commits,
        &state.parent_rev,
        &replayed_tip,
        &state.captured_mapping,
    )?;

    // Conflict continuation is manual resolution, never mechanical replay or approval carry.
    let request = super::review::SnapshotRequest::attributed(effective_contributors)
        .rebased_at(state.started_at);

    let parent_id = state.parent_change_id.clone();
    let parent_rev = state.parent_rev.clone();
    let old_head = state.old_head.clone();
    complete_stacked_rebase(
        ctx,
        &store,
        reference,
        &child_id,
        &child_st,
        &parent_id,
        &parent_rev,
        &old_head,
        &replayed_tip,
        mapping,
        request,
        child_transition,
        parent_transition,
        Some(state),
        verify_requested,
    )
}

fn verify_rebase_head_name(wt: &Path, branch: &str, child_id: &str, action: &str) -> Result<()> {
    let expected = format!("refs/heads/{branch}");
    let active = gitio::rebase_head_name(wt)?;
    if active.as_deref() != Some(expected.as_str()) {
        bail!(
            "Git rebase in {} targets {} instead of {expected}; refusing to {action} stacked rebase of {child_id}",
            wt.display(),
            active.as_deref().unwrap_or("an unknown ref")
        );
    }
    Ok(())
}

/// Restore a branch whose unrecorded replay moved it to `expected_current`
/// back to `old_head` via compare-and-swap, keeping any live checkout in sync.
fn restore_replayed_branch(
    cwd: &Path,
    branch: &str,
    expected_current: &str,
    old_head: &str,
    checkout: Option<&Path>,
) -> Result<()> {
    gitio::rev_parse(cwd, &format!("{old_head}^{{commit}}")).with_context(|| {
        format!(
            "pre-rebase head {} is no longer reachable",
            short_rev(old_head)
        )
    })?;
    let refname = format!("refs/heads/{branch}");
    if let Some(wt) = checkout {
        if gitio::current_branch(wt)?.as_deref() != Some(branch) {
            bail!("worktree {} is not on branch {:?}", wt.display(), branch);
        }
        if !gitio::is_clean(wt)? {
            bail!(
                "worktree {} has uncommitted changes; clean it before restoring {branch}",
                wt.display()
            );
        }
        gitio::git(
            wt,
            &["read-tree", "-n", "-m", "-u", expected_current, old_head],
        )?;
        gitio::git(cwd, &["update-ref", &refname, old_head, expected_current])?;
        gitio::git(wt, &["read-tree", "-m", "-u", expected_current, old_head])?;
    } else {
        gitio::git(cwd, &["update-ref", &refname, old_head, expected_current])?;
    }
    Ok(())
}

fn rebase_abort_stacked(ctx: &Ctx, reference: &str) -> Result<i32> {
    let store = ctx.store()?;
    let child_id = store.resolve_change(reference)?;
    let Some(initial_state) = store.rebase_intent(&child_id)? else {
        let st = store.state(&child_id)?;
        if let Ok(wt) = replay_worktree(ctx, &st) {
            if gitio::rebase_in_progress(&wt)? {
                bail!(
                    "no guarded stacked rebase state exists for {child_id}; abort the Git rebase with \
                     `git -C {} rebase --abort`",
                    wt.display()
                );
            }
        }
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };

    let (_child_transition, _parent_transition) =
        lock_two_transitions(&store, &child_id, &initial_state.parent_change_id)?;
    let Some(state) = store.rebase_intent(&child_id)? else {
        bail!("no guarded stacked rebase is in progress for {child_id}");
    };
    if let Some(patchset_id) = &state.recorded_patchset_id {
        bail!(
            "stacked rebase of {child_id} already recorded {patchset_id}; finish with `arc rebase {child_id} --continue` instead of aborting"
        );
    }

    let wt = PathBuf::from(&state.worktree);
    let recorded_exists = wt.is_dir();
    let checkout = if recorded_exists {
        Some(wt.clone())
    } else {
        gitio::worktree_for_branch(&ctx.cwd, &state.branch)?.filter(|path| path.is_dir())
    };
    let _slot_use = if let Some(dir) = &checkout {
        if let Some(prefix) = ctx.excluded_by_sandbox(dir)? {
            bail!(
                "rebase worktree {} lies outside the sandbox at {}",
                dir.display(),
                prefix.display()
            );
        }
        let slot_use = crate::slots::exclusive_in(dir)?;
        if gitio::rebase_in_progress(dir)? {
            if !recorded_exists {
                bail!(
                    "branch {} has a live Git rebase in {}; abort or finish it there first",
                    state.branch,
                    dir.display()
                );
            }
            verify_rebase_head_name(dir, &state.branch, &child_id, "abort")?;
            gitio::rebase_abort(dir)?;
            if gitio::rebase_in_progress(dir)? {
                bail!(
                    "Git rebase is still in progress in {} after `git rebase --abort`",
                    dir.display()
                );
            }
        }
        Some(slot_use)
    } else {
        None
    };

    if !recorded_exists && !gitio::branch_exists(&ctx.cwd, &state.branch) {
        store.clear_rebase_intent(&child_id)?;
        println!(
            "cleared stale stacked rebase state for {child_id} (recorded worktree {} and branch {} no longer exist)",
            wt.display(),
            state.branch
        );
        return Ok(0);
    }

    let current_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch))?;
    if current_head != state.old_head {
        if state.completed_head.as_deref() == Some(current_head.as_str()) {
            restore_replayed_branch(
                &ctx.cwd,
                &state.branch,
                &current_head,
                &state.old_head,
                checkout.as_deref(),
            )?;
        } else {
            bail!(
                "{} is at {} rather than pre-rebase head {}; refusing to discard an already-moved branch",
                state.branch,
                short_rev(&current_head),
                short_rev(&state.old_head)
            );
        }
    }
    store.clear_rebase_intent(&child_id)?;
    println!(
        "aborted stacked rebase of {child_id} onto {}; {} restored at {}",
        state.parent_change_id, state.branch, state.old_head
    );
    Ok(0)
}

/// The worktree a change's branch is replayed in.
///
/// A checked-out branch names its worktree, and that lookup is authoritative
/// because it reads Git rather than the ledger. It answers nothing while a
/// rebase is stopped part-way, though: Git detaches HEAD for the replay, so
/// the branch belongs to no worktree until the rebase ends, and only the
/// recorded path still says where the state a person continues from lives.
///
/// A sandbox bounds the recorded fallback. Git's own answer is about this
/// repository and needs no bound; a recorded path is a statement about where
/// a checkout was, and one outside the prefix names a tree a sandboxed replay
/// must not rewrite.
fn replay_worktree(ctx: &Ctx, st: &ChangeState) -> Result<PathBuf> {
    if let Some(checked_out) = gitio::worktree_for_branch(&ctx.cwd, &st.branch)? {
        return Ok(checked_out);
    }
    let recorded = st.worktree.as_deref().map(PathBuf::from);
    let Some(recorded) = recorded.filter(|path| path.is_dir()) else {
        bail!(
            "no worktree has {:?} checked out; check it out before rebasing",
            st.branch
        );
    };
    if let Some(prefix) = ctx.excluded_by_sandbox(&recorded)? {
        bail!(
            "{}'s recorded checkout {} lies outside the sandbox at {}, so there is nowhere to \
             replay {:?}\n\
             tip: give it a checkout inside the sandbox with `git worktree add {}/<name> {}`",
            st.change_id,
            recorded.display(),
            prefix.display(),
            st.branch,
            prefix.display(),
            st.branch
        );
    }
    Ok(recorded)
}

/// What a worktree carries, in the terms the refusal needs.
fn describe_dirt(dirt: gitio::Dirt) -> &'static str {
    match (dirt.tracked, dirt.untracked) {
        (true, true) => "uncommitted changes and untracked files",
        (true, false) => "uncommitted changes",
        (false, true) => "untracked files",
        (false, false) => "changes Git reports but does not classify",
    }
}

const PARALLEL_SCRATCH_NAMESPACE: &str = ".arc-parallel";
const PARALLEL_SCRATCH_OWNER_FILE: &str = "arc-parallel-scratch-owner";
const MAX_PARALLEL_SCRATCH_SLOTS: usize = 256;

/// Stable, filesystem-safe base name for one gate's temporary parallel worktree
/// inside the `.arc-parallel` namespace.
///
/// Reusing the lowest free slot path across sequential runs lets path-stable
/// preparation keep its build directory warm while concurrent invocations take
/// distinct locked slots and never collide.
fn parallel_scratch_base(common_dir: &Path, repo_name: &str, slug: &str, gate: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;

    let sanitize = |raw: &str, max: usize, fallback: &str| -> String {
        let cleaned: String = raw
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' {
                    ch
                } else {
                    '-'
                }
            })
            .take(max)
            .collect();
        let trimmed = cleaned.trim_matches('-');
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let mut digest = Sha256::new();
    digest.update(common_dir.as_os_str().as_bytes());
    digest.update([0]);
    digest.update(slug.as_bytes());
    digest.update([0]);
    digest.update(gate.as_bytes());
    let hash = hex::encode(digest.finalize());
    format!(
        "{}-{}-{}-{}",
        sanitize(repo_name, 24, "repo"),
        sanitize(slug, 24, "change"),
        sanitize(gate, 24, "gate"),
        &hash[..12]
    )
}

fn normalize_scratch_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in config::resolved(path).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn parallel_scratch_owner_marker(common_dir: &Path, path: &Path, token: &str) -> String {
    format!(
        "arc-parallel-scratch/2\n{}\n{}\n{}\n",
        common_dir.display(),
        path.display(),
        token
    )
}

fn is_detached_oid(head_contents: &str) -> bool {
    let trimmed = head_contents.trim();
    !trimmed.starts_with("ref:")
        && trimmed.len() >= 40
        && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn resolve_git_link(base: &Path, recorded: &Path) -> PathBuf {
    if recorded.is_relative() {
        base.join(recorded)
    } else {
        recorded.to_path_buf()
    }
}

fn git_paths_match(left: &Path, right: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        return a == b;
    }
    normalize_scratch_path(left) == normalize_scratch_path(right)
}

fn path_matches_dir_identity(path: &Path, dev: u64, ino: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_dir() && meta.dev() == dev && meta.ino() == ino,
        Err(_) => false,
    }
}

/// Run a Git command in its own process group so SIGINT/SIGTERM/SIGHUP stops
/// and reaps Git and any blocked hook descendants immediately. Returns the
/// reaped status and stderr tail before checking interruption so callers can
/// adopt and clean up resources that Git already created before cancellation.
fn run_interruptible_git_status(
    cwd: &Path,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String)> {
    run_interruptible_git_inner(Some(cwd), None, args)
}

/// Run a Git command bound directly to an open directory descriptor via
/// `fchdir(2)` in `pre_exec`, so path replacement at the worktree pathname
/// cannot redirect Git onto a different checkout.
fn run_interruptible_git_at_fd(dir_fd: std::os::fd::RawFd, args: &[&str]) -> Result<()> {
    let (status, stderr_tail) = run_interruptible_git_inner(None, Some(dir_fd), args)?;
    crate::interruption::check()?;
    if !status.success() {
        bail!("git {} failed: {}", args.join(" "), stderr_tail.trim());
    }
    Ok(())
}

fn run_interruptible_git_inner(
    cwd: Option<&Path>,
    dir_fd: Option<std::os::fd::RawFd>,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String)> {
    use std::os::unix::process::CommandExt;

    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    let mut command = match cwd {
        Some(cwd) => gitio::git_command_for(cwd),
        None => gitio::git_command(),
    };
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if let Some(fd) = dir_fd {
        command.env_remove("PWD");
        // SAFETY: `fchdir` is async-signal-safe and `fd` remains open in the
        // parent across `spawn` (closing automatically on `execve` via CLOEXEC).
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut group = crate::process_group::OwnedGroup::spawn(&mut command)
        .with_context(|| format!("cannot start git {}", args.join(" ")))?;
    let stdout = group
        .child()
        .stdout
        .take()
        .context("git stdout pipe unavailable")?;
    let stderr = group
        .child()
        .stderr
        .take()
        .context("git stderr pipe unavailable")?;
    let out = thread::spawn(move || {
        crate::process_group::read_tail(stdout, crate::process_group::STDERR_TAIL_BYTES)
    });
    let err = thread::spawn(move || {
        crate::process_group::read_tail(stderr, crate::process_group::STDERR_TAIL_BYTES)
    });
    let mut exited = false;
    loop {
        if !exited {
            exited = group
                .leader_exited()
                .with_context(|| format!("cannot observe git {}", args.join(" ")))?;
        }
        if (exited && out.is_finished() && err.is_finished())
            || crate::interruption::check().is_err()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let status = group
        .stop()
        .with_context(|| format!("cannot stop git {} process group", args.join(" ")))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let _ = crate::process_group::join_before_deadline(out, Some(deadline), "git stdout reader");
    let stderr_tail =
        crate::process_group::join_before_deadline(err, Some(deadline), "git stderr reader")?
            .transpose()?
            .unwrap_or_default();
    Ok((status, stderr_tail))
}

fn git_at_fd(
    dir_fd: std::os::fd::RawFd,
    extra_env: Option<(&str, &str)>,
    args: &[&str],
) -> Result<String> {
    use crate::perf::Counted;
    use std::os::unix::process::CommandExt;

    let mut command = gitio::git_command();
    command.args(args).env_remove("PWD");
    if let Some((key, value)) = extra_env {
        command.env(key, value);
    }
    // SAFETY: `fchdir` is async-signal-safe and `dir_fd` remains open in the
    // parent across `counted_output` (closing automatically on `execve` via CLOEXEC).
    unsafe {
        command.pre_exec(move || {
            if libc::fchdir(dir_fd) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command
        .counted_output()
        .with_context(|| format!("cannot run git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn has_dot_git_at_fd(dir_fd: std::os::fd::RawFd) -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `dir_fd` is a valid open directory fd and `c".git"` is NUL-terminated.
    unsafe {
        libc::fstatat(
            dir_fd,
            c".git".as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        ) == 0
    }
}

fn tracked_only_at_fd(dir_fd: std::os::fd::RawFd) -> bool {
    if !has_dot_git_at_fd(dir_fd) {
        return true;
    }
    git_at_fd(
        dir_fd,
        None,
        &["config", "--get", "status.showUntrackedFiles"],
    )
    .is_ok_and(|value| value.trim().eq_ignore_ascii_case("no"))
}

fn worktree_tree_at_fd(dir_fd: std::os::fd::RawFd, admin: &Path) -> Result<String> {
    let index_path = admin.join(format!(
        "arc-scratch-index.{}",
        crate::ids::new_identifier()
    ));
    let index = index_path.display().to_string();
    let tracked_only = tracked_only_at_fd(dir_fd);
    let result = (|| {
        if tracked_only {
            let real_index = admin.join("index");
            if real_index.is_file() {
                std::fs::copy(&real_index, &index_path)
                    .with_context(|| format!("cannot copy index {}", real_index.display()))?;
            } else {
                let _ = git_at_fd(
                    dir_fd,
                    Some(("GIT_INDEX_FILE", &index)),
                    &["read-tree", "HEAD"],
                );
            }
            git_at_fd(dir_fd, Some(("GIT_INDEX_FILE", &index)), &["add", "-u"])?;
        } else {
            let _ = git_at_fd(
                dir_fd,
                Some(("GIT_INDEX_FILE", &index)),
                &["read-tree", "HEAD"],
            );
            git_at_fd(dir_fd, Some(("GIT_INDEX_FILE", &index)), &["add", "-A"])?;
        }
        git_at_fd(dir_fd, Some(("GIT_INDEX_FILE", &index)), &["write-tree"])
    })();
    let _ = std::fs::remove_file(&index_path);
    result
}

fn dirt_at_fd(dir_fd: std::os::fd::RawFd) -> Result<gitio::Dirt> {
    let status = if tracked_only_at_fd(dir_fd) {
        git_at_fd(
            dir_fd,
            None,
            &["status", "--porcelain", "--untracked-files=no"],
        )?
    } else {
        git_at_fd(dir_fd, None, &["status", "--porcelain"])?
    };
    let mut dirt = gitio::Dirt::default();
    for line in status.lines().filter(|line| !line.trim().is_empty()) {
        if line.starts_with("??") {
            dirt.untracked = true;
        } else {
            dirt.tracked = true;
        }
    }
    Ok(dirt)
}

fn head_at_fd(dir_fd: std::os::fd::RawFd) -> Result<String> {
    git_at_fd(dir_fd, None, &["rev-parse", "HEAD"])
}

fn commit_tree_at_fd(dir_fd: std::os::fd::RawFd, revision: &str) -> Result<String> {
    git_at_fd(
        dir_fd,
        None,
        &["rev-parse", &format!("{revision}^{{tree}}")],
    )
}

fn open_dir_nofollow(path: &Path) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `c_path` is a valid NUL-terminated path; returned fd is checked >= 0.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened valid descriptor owned exclusively here.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

fn fstat_fd(fd: std::os::fd::RawFd) -> std::io::Result<(u64, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fstat` writes into `stat` for a valid open file descriptor.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Ok((stat.st_dev as u64, stat.st_ino as u64))
}

fn read_regular_file_at(dir_fd: std::os::fd::RawFd, name: &str) -> std::io::Result<String> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::FromRawFd;

    let c_name =
        CString::new(name).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `dir_fd` is a valid directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is freshly opened and owned exclusively by `file`.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{name} is not a regular file"),
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

fn unlink_at_ignore_not_found(dir_fd: std::os::fd::RawFd, name: &str) -> std::io::Result<()> {
    use std::ffi::CString;

    let c_name =
        CString::new(name).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `dir_fd` is open and `c_name` is a NUL-terminated basename.
    if unsafe { libc::unlinkat(dir_fd, c_name.as_ptr(), 0) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    Ok(())
}

/// Atomically publish `bytes` to `dir/name` without overwriting an existing
/// file and without ever exposing a zero-byte or partial file.
fn write_file_atomic_exclusive_in_dir(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let temp = dir.join(format!(".{name}.tmp.{}", ulid::Ulid::new()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)
        .with_context(|| format!("cannot create {}", temp.display()))?;
    let written = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("cannot write {}", temp.display()));
    }
    let link_result = std::fs::hard_link(&temp, dir.join(name));
    let _ = std::fs::remove_file(&temp);
    link_result.with_context(|| format!("cannot publish {}/{name}", dir.display()))?;
    Ok(())
}

/// Exclusive Git `<admin>/HEAD.lock` guard held across detached-HEAD
/// verification and destructive cleanup so concurrent `git switch -c` or branch
/// ref transactions cannot repurpose the checkout between check and removal.
struct HeadLockGuard {
    admin_fd: std::os::fd::RawFd,
    armed: bool,
}

impl HeadLockGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HeadLockGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = unlink_at_ignore_not_found(self.admin_fd, "HEAD.lock");
        }
    }
}

fn acquire_admin_head_lock(admin_fd: std::os::fd::RawFd) -> std::io::Result<HeadLockGuard> {
    use std::ffi::CString;
    use std::io::Write;
    use std::os::fd::FromRawFd;

    let c_name = CString::new("HEAD.lock").expect("static lock name contains no NUL");
    // SAFETY: `admin_fd` is a valid open directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            admin_fd,
            c_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is freshly created and owned exclusively here.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let _ = file.write_all(b"arc-parallel-scratch-cleanup\n");
    let _ = file.flush();
    drop(file);
    Ok(HeadLockGuard {
        admin_fd,
        armed: true,
    })
}

/// Recursively remove every entry inside the open directory `dir_fd` strictly
/// relative to `dir_fd` (never following symlinks and never re-resolving paths).
/// When `skip_name` is provided, that top-level entry is left in place.
fn remove_dir_contents_at(
    dir_fd: std::os::fd::RawFd,
    skip_name: Option<&[u8]>,
) -> std::io::Result<()> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SAFETY: `dup` duplicates a valid open directory descriptor.
    let dup_fd = unsafe { libc::dup(dir_fd) };
    if dup_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: reset directory offset before `fdopendir`.
    unsafe {
        libc::lseek(dup_fd, 0, libc::SEEK_SET);
    }
    // SAFETY: `fdopendir` takes ownership of `dup_fd` on success.
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let error = std::io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `dup_fd` is still open and owned here.
        unsafe {
            libc::close(dup_fd);
        }
        return Err(error);
    }
    let mut entries = Vec::new();
    let mut read_error = None;
    loop {
        // SAFETY: clear errno before `readdir` to distinguish EOF from error.
        let entry = unsafe {
            *libc::__errno_location() = 0;
            libc::readdir(dirp)
        };
        if entry.is_null() {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                read_error = Some(err);
            }
            break;
        }
        // SAFETY: `d_name` is a NUL-terminated entry name inside `entry`.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        if skip_name.is_some_and(|skip| name.to_bytes() == skip) {
            continue;
        }
        entries.push(CString::from(name));
    }
    // SAFETY: `dirp` was returned by `fdopendir` and is closed exactly once.
    unsafe {
        libc::closedir(dirp);
    }
    if let Some(error) = read_error {
        return Err(error);
    }

    for name in entries {
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `fstatat` inspects `name` relative to `dir_fd` without following symlinks.
        if unsafe {
            libc::fstatat(
                dir_fd,
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            return Err(err);
        }
        // SAFETY: `fstatat` succeeded and initialized `st`.
        let st = unsafe { st.assume_init() };
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        if is_dir {
            // SAFETY: open child directory relative to `dir_fd` without following symlinks.
            let mut child_fd = unsafe {
                libc::openat(
                    dir_fd,
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if child_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    // SAFETY: make directory readable/traversable relative to `dir_fd`.
                    unsafe {
                        libc::fchmodat(dir_fd, name.as_ptr(), 0o700, 0);
                        child_fd = libc::openat(
                            dir_fd,
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        );
                    }
                } else if err.kind() == std::io::ErrorKind::NotFound {
                    continue;
                } else {
                    return Err(err);
                }
            }
            if child_fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `child_fd` is a valid freshly opened descriptor.
            let child = unsafe { OwnedFd::from_raw_fd(child_fd) };
            remove_dir_contents_at(child.as_raw_fd(), None)?;
            drop(child);
            // SAFETY: remove now-empty child directory relative to `dir_fd`.
            if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    // SAFETY: restore write permission on `dir_fd` and retry.
                    unsafe {
                        libc::fchmod(dir_fd, 0o700);
                    }
                    if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                        let retry = std::io::Error::last_os_error();
                        if retry.kind() != std::io::ErrorKind::NotFound {
                            return Err(retry);
                        }
                    }
                } else if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err);
                }
            }
        } else {
            // SAFETY: unlink non-directory entry relative to `dir_fd`.
            if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    // SAFETY: restore write permission on `dir_fd` and retry.
                    unsafe {
                        libc::fchmod(dir_fd, 0o700);
                    }
                    if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } != 0 {
                        let retry = std::io::Error::last_os_error();
                        if retry.kind() != std::io::ErrorKind::NotFound {
                            return Err(retry);
                        }
                    }
                } else if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

/// Remove the directory at `path` via `rmdir` only if `lstat(path)` still
/// matches `(dev, ino)`. If `path` was moved or replaced, leaves any
/// replacement completely untouched.
fn rmdir_if_same_inode(path: &Path, dev: u64, ino: u64) {
    if path_matches_dir_identity(path, dev, ino) {
        let _ = std::fs::remove_dir(path);
    }
}

/// Remove a verified Git worktree admin directory relative to `<common>/worktrees`
/// using an already-opened and verified `admin_fd`, unlinking `HEAD.lock` last
/// so Git cannot mutate `HEAD` while the directory is being torn down.
fn remove_verified_admin_dir(
    common_dir: &Path,
    admin: &Path,
    admin_fd: std::os::fd::OwnedFd,
) -> Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let admin_name = admin
        .file_name()
        .context("parallel scratch admin dir has no name")?;
    let worktrees_dir = common_dir.join("worktrees");
    let worktrees_fd = open_dir_nofollow(&worktrees_dir)
        .with_context(|| format!("cannot open {}", worktrees_dir.display()))?;
    unlink_at_ignore_not_found(admin_fd.as_raw_fd(), "HEAD")
        .with_context(|| format!("cannot unlink {}/HEAD", admin.display()))?;
    remove_dir_contents_at(admin_fd.as_raw_fd(), Some(b"HEAD.lock"))
        .with_context(|| format!("cannot clear {}", admin.display()))?;
    unlink_at_ignore_not_found(admin_fd.as_raw_fd(), "HEAD.lock")
        .with_context(|| format!("cannot unlink {}/HEAD.lock", admin.display()))?;
    drop(admin_fd);
    let c_name = CString::new(admin_name.as_bytes())
        .map_err(|e| anyhow::anyhow!("invalid admin dir name: {e}"))?;
    // SAFETY: `worktrees_fd` is open and `c_name` is a NUL-terminated basename.
    if unsafe {
        libc::unlinkat(
            worktrees_fd.as_raw_fd(),
            c_name.as_ptr(),
            libc::AT_REMOVEDIR,
        )
    } != 0
    {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(err).with_context(|| format!("cannot remove {}", admin.display()));
        }
    }
    Ok(())
}

fn resolve_admin_from_dir_fd(dir_fd: std::os::fd::RawFd, worktree_path: &Path) -> Result<PathBuf> {
    let text = read_regular_file_at(dir_fd, ".git")
        .with_context(|| format!("cannot read {}/.git", worktree_path.display()))?;
    let rest = text
        .trim()
        .strip_prefix("gitdir:")
        .with_context(|| format!("{}/.git is not a gitdir link", worktree_path.display()))?;
    let target = resolve_git_link(worktree_path, Path::new(rest.trim()));
    std::fs::canonicalize(&target)
        .with_context(|| format!("cannot resolve worktree admin dir {}", target.display()))
}

fn verify_admin_detached_and_gitdir(
    admin_fd: std::os::fd::RawFd,
    admin: &Path,
    expected_path: &Path,
) -> Result<bool> {
    let head = match read_regular_file_at(admin_fd, "HEAD") {
        Ok(head) => head,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !is_detached_oid(&head) {
        return Ok(false);
    }
    let gitdir = match read_regular_file_at(admin_fd, "gitdir") {
        Ok(gitdir) => gitdir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let recorded = resolve_git_link(admin, Path::new(gitdir.trim()));
    let expected = expected_path.join(".git");
    Ok(git_paths_match(&recorded, &expected))
}

fn dot_git_points_to_admin(
    dir_fd: std::os::fd::RawFd,
    worktree_path: &Path,
    admin: &Path,
) -> Result<bool> {
    let text = match read_regular_file_at(dir_fd, ".git") {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let Some(rest) = text.trim().strip_prefix("gitdir:") else {
        return Ok(false);
    };
    let target = resolve_git_link(worktree_path, Path::new(rest.trim()));
    let canonical_target = match std::fs::canonicalize(&target) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    let canonical_admin = match std::fs::canonicalize(admin) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    Ok(canonical_target == canonical_admin)
}

fn try_acquire_parallel_slot_lock(path: &Path) -> Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("cannot open parallel scratch lock {}", path.display()))?;
    if !file.metadata()?.file_type().is_file() {
        bail!(
            "parallel scratch lock {} is not a regular file",
            path.display()
        );
    }
    // SAFETY: `file` owns the open descriptor and keeps the flock until Drop.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error)
            .with_context(|| format!("cannot lock parallel scratch {}", path.display()));
    }
    Ok(Some(file))
}

enum ParallelScratchOwnership {
    /// Exclusively created empty directory pinned by `(dir_fd, dev, ino)`
    /// before `git worktree add --detach --no-checkout` runs. Drop only removes
    /// the empty directory via non-recursive `rmdir` on matching `(dev, ino)`
    /// and never touches populated checkouts or admin registrations.
    ReservedEmptyDir {
        dir_fd: std::os::fd::OwnedFd,
        dev: u64,
        ino: u64,
    },
    /// Proven detached parallel scratch worktree pinned by an open directory
    /// descriptor (`dir_fd`), inode identity `(dev, ino)`, and per-allocation
    /// ownership token in `<admin>/arc-parallel-scratch-owner`.
    OwnedWorktree {
        admin: PathBuf,
        dir_fd: std::os::fd::OwnedFd,
        dev: u64,
        ino: u64,
        token: String,
    },
}

/// An isolated detached checkout owned exclusively by one parallel gate run.
///
/// Each allocation exclusively creates and pins a fresh unique per-run
/// directory directly inside `<worktrees_dir>/.arc-parallel` before invoking
/// Git (avoiding path reuse, relocation, and post-add replacement adoption, so
/// relative Git worktree links work natively and crashed runs never strand
/// future invocations), while holding a per-slot flock strictly to key warm
/// default `path-stable` build storage. Cleanup acquires `<admin>/HEAD.lock`
/// before verifying detached state, severs `.git`/`gitdir`, and clears contents
/// strictly through the pinned `dir_fd`.
struct ParallelScratchWorktree {
    common_dir: PathBuf,
    path: PathBuf,
    storage_key: PathBuf,
    ownership: ParallelScratchOwnership,
    _lock: std::fs::File,
}

impl ParallelScratchWorktree {
    fn allocate(ctx: &Ctx, slug: &str, gate: &str, revision: &str) -> Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::DirBuilderExt;

        crate::interruption::check()?;
        let toplevel = gitio::toplevel(&ctx.cwd)?;
        let common_dir = std::fs::canonicalize(gitio::common_dir(&ctx.cwd)?)?;
        let repo_name = toplevel
            .file_name()
            .context("cannot determine repository name")?
            .to_string_lossy()
            .into_owned();
        let config = crate::config::load()?;
        let worktrees_root = if config.worktrees_dir.is_relative() {
            toplevel.join(config.worktrees_dir)
        } else {
            config.worktrees_dir
        };
        let scratch_root = worktrees_root.join(PARALLEL_SCRATCH_NAMESPACE);
        let lock_root = common_dir.join("arc").join("parallel-scratch");
        for dir in [common_dir.join("arc"), lock_root.clone()] {
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot create {}", dir.display()));
                }
            }
            if !std::fs::symlink_metadata(&dir)?.file_type().is_dir() {
                bail!("{} is not a real directory", dir.display());
            }
        }
        let base = parallel_scratch_base(&common_dir, &repo_name, slug, gate);
        for slot in 0..MAX_PARALLEL_SCRATCH_SLOTS {
            crate::interruption::check()?;
            let lock_path = lock_root.join(format!("{base}-{slot}.lock"));
            let Some(lock) = try_acquire_parallel_slot_lock(&lock_path)? else {
                continue;
            };
            let storage_key = normalize_scratch_path(&scratch_root.join(format!("{base}-{slot}")));
            let token = ulid::Ulid::new().to_string();
            let path = normalize_scratch_path(&scratch_root.join(format!("{base}-{slot}-{token}")));
            if let Some(prefix) = ctx.excluded_by_sandbox(&path)? {
                bail!(
                    "{} lies outside the sandbox at {}",
                    path.display(),
                    prefix.display()
                );
            }
            let resolved = config::resolved(&path);
            if std::fs::symlink_metadata(&path).is_ok()
                || gitio::worktree_inventory(&ctx.cwd)?
                    .iter()
                    .any(|entry| entry.path == path || config::resolved(&entry.path) == resolved)
            {
                bail!(
                    "refusing to use occupied path {} without parallel-scratch ownership; \
                     move or remove it and retry",
                    path.display()
                );
            }
            let parent = path
                .parent()
                .context("parallel scratch path has no parent")?;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
            if !std::fs::symlink_metadata(parent)?.file_type().is_dir() {
                bail!("{} is not a real directory", parent.display());
            }
            crate::interruption::check()?;

            // Exclusively reserve and pin the empty target directory BEFORE
            // invoking Git so we never reopen the pathname to adopt a
            // same-commit detached replacement swapped in after Git returns.
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .with_context(|| format!("cannot reserve parallel scratch {}", path.display()))?;
            let reserved_fd = open_dir_nofollow(&path)
                .with_context(|| format!("cannot open reserved scratch {}", path.display()))?;
            let (dev, ino) = fstat_fd(reserved_fd.as_raw_fd())?;
            let mut guard = Self {
                common_dir: common_dir.clone(),
                path: path.clone(),
                storage_key,
                ownership: ParallelScratchOwnership::ReservedEmptyDir {
                    dir_fd: reserved_fd,
                    dev,
                    ino,
                },
                _lock: lock,
            };
            let path_display = path.display().to_string();
            let (add_status, add_stderr) = run_interruptible_git_status(
                &ctx.cwd,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--no-checkout",
                    &path_display,
                    revision,
                ],
            )?;
            if !add_status.success() {
                // Propagate interruption first if Git was stopped before
                // completing; `guard` stays in `ReservedEmptyDir`, so any
                // external checkout placed at `path` is left untouched.
                crate::interruption::check()?;
                bail!(
                    "git worktree add --detach --no-checkout {path_display} {revision} failed: {}",
                    add_stderr.trim()
                );
            }
            // Git completed `worktree add` into our pre-pinned directory. Claim
            // ownership BEFORE checking for a signal that arrived right after
            // Git registered the worktree, so Drop cleanly removes the
            // registration if we exit due to interruption.
            if !path_matches_dir_identity(&path, dev, ino) {
                bail!(
                    "refusing to claim parallel scratch {} because its reserved directory identity changed",
                    path.display()
                );
            }
            let reserved_raw_fd = match &guard.ownership {
                ParallelScratchOwnership::ReservedEmptyDir { dir_fd, .. } => dir_fd.as_raw_fd(),
                ParallelScratchOwnership::OwnedWorktree { .. } => unreachable!(),
            };
            let admin = resolve_admin_from_dir_fd(reserved_raw_fd, &path)?;
            let worktrees_admin = std::fs::canonicalize(common_dir.join("worktrees"))?;
            if !admin.starts_with(&worktrees_admin) {
                bail!(
                    "parallel scratch admin dir {} lies outside {}",
                    admin.display(),
                    worktrees_admin.display()
                );
            }
            let admin_fd = open_dir_nofollow(&admin)
                .with_context(|| format!("cannot open {}", admin.display()))?;
            if !verify_admin_detached_and_gitdir(admin_fd.as_raw_fd(), &admin, &path)? {
                bail!(
                    "refusing to claim worktree at {} because HEAD is not detached or gitdir does not match",
                    path.display()
                );
            }
            let head_ref = read_regular_file_at(admin_fd.as_raw_fd(), "HEAD")
                .with_context(|| format!("cannot read {}/HEAD", admin.display()))?;
            if head_ref.trim() != revision {
                bail!(
                    "refusing to claim worktree at {} because HEAD does not match {}",
                    path.display(),
                    revision
                );
            }
            drop(admin_fd);
            write_file_atomic_exclusive_in_dir(
                &admin,
                PARALLEL_SCRATCH_OWNER_FILE,
                parallel_scratch_owner_marker(&common_dir, &path, &token).as_bytes(),
            )?;
            let placeholder_fd = open_dir_nofollow(&common_dir)?;
            let owned_dir_fd = match std::mem::replace(
                &mut guard.ownership,
                ParallelScratchOwnership::ReservedEmptyDir {
                    dir_fd: placeholder_fd,
                    dev,
                    ino,
                },
            ) {
                ParallelScratchOwnership::ReservedEmptyDir { dir_fd, .. } => dir_fd,
                ParallelScratchOwnership::OwnedWorktree { .. } => unreachable!(),
            };
            let raw_dir_fd = owned_dir_fd.as_raw_fd();
            guard.ownership = ParallelScratchOwnership::OwnedWorktree {
                admin,
                dir_fd: owned_dir_fd,
                dev,
                ino,
                token,
            };
            crate::interruption::check()?;
            guard.verify_live_ownership(Some(revision))?;

            // Populate the working tree (including any post-checkout hook)
            // strictly inside the pinned `dir_fd` via `fchdir(2)` without
            // `--detach` or `--force`, so neither a swapped checkout at `path`
            // nor an in-place branch switch can lose edits or be detached.
            run_interruptible_git_at_fd(raw_dir_fd, &["checkout", "HEAD"])?;
            crate::interruption::check()?;
            guard.verify_live_ownership(Some(revision))?;
            return Ok(guard);
        }
        bail!(
            "all {MAX_PARALLEL_SCRATCH_SLOTS} parallel scratch slots for gate {gate:?} are in use"
        );
    }

    fn pinned_handle(&self) -> Result<(std::os::fd::RawFd, &Path)> {
        use std::os::fd::AsRawFd;

        match &self.ownership {
            ParallelScratchOwnership::OwnedWorktree { dir_fd, admin, .. } => {
                Ok((dir_fd.as_raw_fd(), admin.as_path()))
            }
            ParallelScratchOwnership::ReservedEmptyDir { .. } => {
                bail!("parallel scratch {} is not owned", self.path.display())
            }
        }
    }

    /// Confirm that `self.path` still resolves to the exact pinned directory
    /// inode, retains our ownership token, remains detached (at
    /// `expected_revision` when specified), and keeps mutually consistent
    /// `.git` and `admin/gitdir` links.
    fn verify_live_ownership(&self, expected_revision: Option<&str>) -> Result<()> {
        use std::os::fd::AsRawFd;

        let ParallelScratchOwnership::OwnedWorktree {
            admin,
            dir_fd,
            dev,
            ino,
            token,
        } = &self.ownership
        else {
            bail!("parallel scratch {} is not owned", self.path.display());
        };
        if !path_matches_dir_identity(&self.path, *dev, *ino) {
            bail!(
                "refusing to use parallel scratch {} because its directory identity changed",
                self.path.display()
            );
        }
        let admin_fd = open_dir_nofollow(admin).with_context(|| {
            format!("cannot inspect parallel scratch admin {}", admin.display())
        })?;
        let marker = read_regular_file_at(admin_fd.as_raw_fd(), PARALLEL_SCRATCH_OWNER_FILE)
            .with_context(|| {
                format!(
                    "parallel scratch {} lost its ownership marker",
                    self.path.display()
                )
            })?;
        if marker != parallel_scratch_owner_marker(&self.common_dir, &self.path, token) {
            bail!(
                "refusing to use parallel scratch {} because its ownership marker changed",
                self.path.display()
            );
        }
        if !verify_admin_detached_and_gitdir(admin_fd.as_raw_fd(), admin, &self.path)? {
            bail!(
                "refusing to use parallel scratch {} because its detached state or gitdir binding changed",
                self.path.display()
            );
        }
        if let Some(expected_rev) = expected_revision {
            let head = read_regular_file_at(admin_fd.as_raw_fd(), "HEAD")
                .with_context(|| format!("cannot read {}/HEAD", admin.display()))?;
            if head.trim() != expected_rev {
                bail!(
                    "refusing to use parallel scratch {} because HEAD is no longer detached at {}",
                    self.path.display(),
                    expected_rev
                );
            }
        }
        if !dot_git_points_to_admin(dir_fd.as_raw_fd(), &self.path, admin)? {
            bail!(
                "refusing to use parallel scratch {} because its .git link no longer points to {}",
                self.path.display(),
                admin.display()
            );
        }
        Ok(())
    }
}

impl Drop for ParallelScratchWorktree {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        match &self.ownership {
            ParallelScratchOwnership::ReservedEmptyDir { dev, ino, .. } => {
                // Non-recursive `rmdir(2)` on matching `(dev, ino)` removes an
                // unused empty reservation while leaving any populated external
                // checkout or swapped path completely untouched.
                rmdir_if_same_inode(&self.path, *dev, *ino);
            }
            ParallelScratchOwnership::OwnedWorktree {
                admin,
                dir_fd,
                dev,
                ino,
                token,
            } => {
                let admin_fd = match open_dir_nofollow(admin) {
                    Ok(fd) => fd,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                    Err(error) => {
                        eprintln!(
                            "warning: cannot inspect parallel scratch admin {}: {error:#}",
                            admin.display()
                        );
                        return;
                    }
                };
                // Acquire Git's `<admin>/HEAD.lock` exclusively before checking
                // detached state so no concurrent `git switch -c` can repurpose
                // the checkout between check and deletion.
                let mut head_lock = match acquire_admin_head_lock(admin_fd.as_raw_fd()) {
                    Ok(lock) => lock,
                    Err(error) => {
                        eprintln!(
                            "warning: refusing to remove {} because parallel scratch HEAD lock could not be acquired ({error:#})",
                            self.path.display()
                        );
                        return;
                    }
                };
                let token_ok =
                    read_regular_file_at(admin_fd.as_raw_fd(), PARALLEL_SCRATCH_OWNER_FILE)
                        .map(|text| {
                            text == parallel_scratch_owner_marker(
                                &self.common_dir,
                                &self.path,
                                token,
                            )
                        })
                        .unwrap_or(false);
                let detached_and_bound =
                    verify_admin_detached_and_gitdir(admin_fd.as_raw_fd(), admin, &self.path)
                        .unwrap_or(false);
                let dot_git_ok =
                    dot_git_points_to_admin(dir_fd.as_raw_fd(), &self.path, admin).unwrap_or(false);
                let path_ok = path_matches_dir_identity(&self.path, *dev, *ino);
                if !token_ok || !detached_and_bound || !dot_git_ok || !path_ok {
                    eprintln!(
                        "warning: refusing to remove {} because parallel-scratch ownership or detached state changed",
                        self.path.display()
                    );
                    return;
                }
                // Sever Git worktree linkage while `HEAD.lock` is held and
                // before enumerating `dir_fd`, preventing any branch switch
                // from racing directory removal.
                let _ = unlink_at_ignore_not_found(dir_fd.as_raw_fd(), ".git");
                let _ = unlink_at_ignore_not_found(admin_fd.as_raw_fd(), "gitdir");
                // Remove contents strictly through the pinned `dir_fd` so a
                // replacement directory swapped in at `self.path` can never
                // be touched.
                if let Err(error) = remove_dir_contents_at(dir_fd.as_raw_fd(), None) {
                    eprintln!(
                        "warning: could not clear parallel scratch worktree {} ({error:#})",
                        self.path.display()
                    );
                }
                rmdir_if_same_inode(&self.path, *dev, *ino);
                head_lock.disarm();
                if let Err(error) = remove_verified_admin_dir(&self.common_dir, admin, admin_fd) {
                    eprintln!(
                        "warning: could not remove parallel scratch admin {} ({error:#})",
                        admin.display()
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_all_parallel(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    slug: &str,
    required: Vec<(&String, &gates::Gate)>,
    total: usize,
    skipped_green: usize,
    run_id: &str,
    revision: &str,
    preparation_ms: u64,
    note: Option<String>,
    target_revision: Option<&str>,
    landing: Option<String>,
    mut collector: Option<&mut crate::verification_timing::VerificationStageCollector>,
    admission_role: crate::exclusive::Role,
) -> Result<i32> {
    if required.is_empty() {
        println!("gates: {skipped_green}/{total} pass");
        return Ok(if skipped_green == total { 0 } else { 1 });
    }
    if required.iter().any(|(_, gate)| gate.budget.is_some()) {
        store.adopt_budgets()?;
    }
    // Hold signal watch across the full scratch lifecycle. Declared before
    // `scratches` so Rust drops `scratches` first while signals stay watched,
    // ensuring every temporary detached worktree is removed before exiting.
    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    let hostname = super::local_hostname();
    let mut scratches = Vec::with_capacity(required.len());
    for (name, _) in &required {
        scratches.push(ParallelScratchWorktree::allocate(
            ctx, slug, name, revision,
        )?);
    }
    // Group gates that resolve to the same path-stable build directory so
    // preparation and consumption stay under one continuous lease per gate
    // without contending on a shared external `prepare.directory`. Distinct
    // storage groups run concurrently.
    let mut storage_groups: Vec<Vec<usize>> = Vec::new();
    let mut group_by_dir: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for (index, ((_, gate), scratch)) in required.iter().zip(&scratches).enumerate() {
        crate::interruption::check()?;
        scratch.verify_live_ownership(Some(revision))?;
        let (dir_fd, admin_path) = scratch.pinned_handle()?;
        let pinned = crate::warm_worktree::PinnedCheckout {
            dir_fd,
            admin: admin_path,
            common: &scratch.common_dir,
        };
        let resolved = {
            let _confinement = crate::confinement::Scope::new(&gate.confine);
            crate::warm_worktree::resolved_build_directory(
                &scratch.path,
                Some(&scratch.storage_key),
                Some(pinned),
            )?
        };
        match resolved {
            Some(dir) => {
                if let Some(&group_index) = group_by_dir.get(&dir) {
                    storage_groups[group_index].push(index);
                } else {
                    let group_index = storage_groups.len();
                    group_by_dir.insert(dir, group_index);
                    storage_groups.push(vec![index]);
                }
            }
            None => storage_groups.push(vec![index]),
        }
    }
    for (name, gate) in &required {
        eprintln!("running {name}: {}", gate.command);
    }
    let executed = thread::scope(|scope| {
        let handles = storage_groups
            .into_iter()
            .map(|indices| {
                let required = &required;
                let scratches = &scratches;
                let hostname = hostname.as_str();
                let note = note.as_deref();
                let landing = landing.as_deref();
                scope.spawn(
                    move || -> Result<Vec<(usize, CompletedVerification, bool, String)>> {
                        let mut group_results = Vec::with_capacity(indices.len());
                        for index in indices {
                            crate::interruption::check()?;
                            let (name, gate) = required[index];
                            let scratch = &scratches[index];
                            let scratch_path = scratch.path.as_path();
                            let (dir_fd, admin_path) = scratch.pinned_handle()?;
                            let pinned = crate::warm_worktree::PinnedCheckout {
                                dir_fd,
                                admin: admin_path,
                                common: &scratch.common_dir,
                            };
                            let verify_ownership = || scratch.verify_live_ownership(Some(revision));
                            verify_ownership()?;
                            let _confinement = crate::confinement::Scope::new(&gate.confine);
                            let preparing = Instant::now();
                            let prep_start = crate::verification_timing::monotonic_ns();
                            let prepared = crate::warm_worktree::prepare_isolated(
                                scratch_path,
                                Some(&scratch.storage_key),
                                Some(pinned),
                                Some(&verify_ownership),
                            )?;
                            let prep_end = crate::verification_timing::monotonic_ns();
                            let gate_preparation_ms = preparing.elapsed().as_millis() as u64
                                + if index == 0 { preparation_ms } else { 0 };
                            crate::interruption::check()?;
                            scratch.verify_live_ownership(Some(revision))?;
                            let environment_identity = match gate.environment.as_deref() {
                                Some(probe) => {
                                    let run = gates::environment_probe_with_prepared(
                                        scratch_path,
                                        probe,
                                        gate.timeout,
                                        Some(&prepared),
                                        Some(dir_fd),
                                    )?;
                                    if let Some(failure) = &run.failure {
                                        eprintln!(
                                        "warning: environment probe {probe:?} for gate {name:?} \
                                         yielded no identity: {}",
                                        failure.describe()
                                    );
                                    }
                                    run.identity
                                }
                                None => None,
                            };
                            crate::interruption::check()?;
                            scratch.verify_live_ownership(Some(revision))?;
                            let before = worktree_tree_at_fd(dir_fd, admin_path)?;
                            let dirt_before = dirt_at_fd(dir_fd)?;
                            let commit_tree = commit_tree_at_fd(dir_fd, revision)?;
                            let dirty_before = dirt_before.tracked
                                || dirt_before.untracked
                                || before != commit_tree;
                            let input = VerificationInput {
                                confine: gate.confine.clone(),
                                timings: gate.timings.clone(),
                                budget: Some(gate.declared_budget()),
                                exclusive: crate::exclusive::Request::for_gate(gate)
                                    .map(|request| request.with_role(admission_role)),
                                env: crate::gate_trailers::GateCommandEnv::for_gate(gate),
                                preparation_ms: gate_preparation_ms,
                                run_id: Some(run_id.to_owned()),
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
                                environment_identity,
                                note: note.map(str::to_owned),
                                falsification: None,
                                against_target: None,
                                target_revision: target_revision.map(str::to_owned),
                                landing: landing.map(str::to_owned),
                            };
                            let mut item = execute_verification(
                                input,
                                scratch_path,
                                revision.to_owned(),
                                hostname.to_owned(),
                                store.root.as_path(),
                                store.repository_id.as_str(),
                                change_id,
                                Some(&prepared),
                                Some(dir_fd),
                            )?;
                            drop(prepared);
                            scratch.verify_live_ownership(None)?;
                            let after = worktree_tree_at_fd(dir_fd, admin_path)?;
                            let post = head_at_fd(dir_fd)?;
                            let dirt_after = dirt_at_fd(dir_fd)?;
                            let head_moved = post != revision;
                            let tree_moved = after != before
                                || head_moved
                                || dirt_after.tracked
                                || dirt_after.untracked;
                            item.tested_tree = Some(before);
                            item.worktree_dirty = Some(dirty_before);
                            item.worktree_dirty_tracked = Some(dirt_before.tracked);
                            item.worktree_dirty_untracked = Some(dirt_before.untracked);
                            item.tree_moved = tree_moved;
                            item.parallel_batch = true;
                            if let Some((start, end)) =
                                prep_start.zip(prep_end).filter(|(s, e)| e >= s)
                            {
                                item.intervals.prepare = Some(match item.intervals.prepare {
                                    Some((old_s, old_e)) => (old_s.min(start), old_e.max(end)),
                                    None => (start, end),
                                });
                            }
                            group_results.push((index, item, head_moved, post));
                        }
                        Ok(group_results)
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut completed = Vec::with_capacity(required.len());
        let mut first_error = None;
        for handle in handles {
            let outcome = handle
                .join()
                .map_err(|_| anyhow::anyhow!("gate worker panicked"))
                .and_then(|result| result);
            match outcome {
                Ok(entries) => completed.extend(entries),
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        first_error.map_or(Ok(completed), Err)
    });
    // Remove all temporary detached worktrees while the signal watch stays
    // active, before propagating any interruption or execution error.
    drop(scratches);
    crate::interruption::check()?;
    let mut executed = executed?;
    executed.sort_by_key(|(index, _, _, _)| *index);
    let post_head = gitio::fresh_read(|| gitio::head(&ctx.cwd))?;
    if post_head != revision {
        eprintln!(
            "warning: head moved during parallel verification ({revision} -> {post_head}); evidence recorded at {revision}"
        );
    }
    let mut completed = Vec::with_capacity(executed.len());
    let mut work_references = crate::gate_work::References::default();
    for (_, mut item, head_moved, post) in executed {
        if head_moved {
            eprintln!(
                "warning: head moved in {}'s isolated worktree during parallel verification ({revision} -> {post}); evidence recorded at {revision}",
                item.gate.as_deref().unwrap_or("command")
            );
        }
        if item.tree_moved {
            eprintln!(
                "warning: {}'s isolated worktree changed while the gate ran, so this evidence describes no single tree",
                item.gate.as_deref().unwrap_or("command")
            );
        }
        crate::gate_work::refuse_unattributed_batch(&mut item.timing);
        attach_work_reference(&mut work_references, store, &ctx.cwd, &mut item)?;
        if let Some(collector) = collector.as_deref_mut() {
            collector.add_executed(1);
            collector.record_gate_intervals(item.intervals);
        }
        completed.push(item);
    }
    let current_state = store.state(change_id)?;
    let current = ctx.declarations(&current_state)?;
    if current.gates.has_budgets() {
        store.adopt_budgets()?;
    }
    let ran_passed: usize = completed
        .iter_mut()
        .map(|item| {
            let judged = item
                .gate
                .as_ref()
                .and_then(|name| current.gates.gates.get(name))
                .map(|g| {
                    let mut judgement = g.destination_budget_judgement(
                        verification_execution_outcome(
                            item.probe.as_ref(),
                            item.result,
                            item.timed_out,
                        ),
                        crate::gate_budget::BudgetSurface::Integration,
                        &item.timing,
                    );
                    let _ = crate::gate_raise::fill_advice(
                        &ctx.cwd,
                        &current_state,
                        item.gate.as_deref().unwrap(),
                        &mut judgement,
                    );
                    judgement
                });
            item.display_budget = judged
                .map(Box::new)
                .or_else(|| item.timing.budget_at_run.clone());
            let budget = item.display_budget.as_deref();
            let subject = format!("gate {}", item.gate.as_deref().unwrap_or("command"));
            if let Some(reason) = budget.and_then(|b| b.reason(&item.timing, &item.hostname)) {
                println!("{subject}: {reason}");
            } else if let Some(warning) =
                budget.and_then(|b| crate::gate_budget::advisory_overrun_warning(&subject, b))
            {
                eprintln!("{warning}");
            }
            usize::from(
                item.result == VerifyResult::Pass
                    && !item.timed_out
                    && budget.is_none_or(|b| b.accepted()),
            )
        })
        .sum();
    append_verifications(ctx, store, change_id, completed)?;
    let passed = ran_passed + skipped_green;
    println!("gates: {passed}/{total} pass");
    Ok(if passed == total { 0 } else { 1 })
}

/// Turn `--falsified-by`/`--predicted` into the reference that will be
/// recorded, or refuse.
///
/// The reference binds to the failure's original recorded revision. Resolve
/// it before running the command; append replays against the locked ledger.
fn resolve_falsification(
    store: &Store,
    change_id: &str,
    gate: Option<&str>,
    command: &str,
    falsified_by: Option<(String, String)>,
) -> Result<Option<Falsification>> {
    let Some((event_id, predicted_reason)) = falsified_by else {
        return Ok(None);
    };
    let state = state::reduce_with_repository(
        &store.load_events(change_id)?,
        &store.rewrites()?,
        &store.repository_events()?,
    )?;
    let revision = state
        .verifications
        .iter()
        .find(|entry| entry.event_id == event_id)
        .map(|entry| entry.revision.clone())
        .unwrap_or_default();
    let falsification = Falsification {
        event_id,
        revision,
        predicted_reason,
    };
    match state::falsification_mismatch(&state.verifications, gate, command, &falsification) {
        Some(mismatch) => bail!("--falsified-by {mismatch}"),
        None => Ok(Some(falsification)),
    }
}

/// The environment identity a gate's declared probe yields, when it declares
/// one and the probe answered. A cached `None` is a probe that could not
/// answer; it is not rerun for every gate that shares it.
pub(super) type DeclaredEnvironments = BTreeMap<(String, Option<u64>), Option<String>>;

pub(super) fn declared_environment<'a>(
    identities: &'a DeclaredEnvironments,
    gate: &gates::Gate,
) -> Option<&'a str> {
    gate.environment
        .as_deref()
        .and_then(|probe| identities.get(&(probe.to_owned(), gate.timeout)))
        .and_then(|identity| identity.as_deref())
}

/// Read every distinct declared probe once, keyed by its command and the
/// bound it runs under.
///
/// Gates sharing one probe describe one environment, so the command runs once;
/// the identities are read before any gate runs, so a probe that cannot answer
/// is reported before the batch records anything, and its gates then record
/// evidence that names no environment.
pub(super) fn gate_environments<'a>(
    cwd: &Path,
    gates: impl Iterator<Item = (&'a str, &'a gates::Gate)>,
) -> Result<DeclaredEnvironments> {
    gate_environments_with_prepared(cwd, gates, None)
}

fn gate_environments_with_prepared<'a>(
    cwd: &Path,
    gates: impl Iterator<Item = (&'a str, &'a gates::Gate)>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
) -> Result<DeclaredEnvironments> {
    let mut identities = DeclaredEnvironments::new();
    for (name, gate) in gates {
        let _confinement = crate::confinement::Scope::new(&gate.confine);
        let Some(probe) = gate.environment.as_deref() else {
            continue;
        };
        let key = (probe.to_owned(), gate.timeout);
        if identities.contains_key(&key) {
            continue;
        }
        let run = gates::environment_probe_with_prepared(cwd, probe, gate.timeout, prepared, None)?;
        if let Some(failure) = &run.failure {
            eprintln!(
                "warning: environment probe {probe:?} for gate {name:?} yielded no identity: {}",
                failure.describe()
            );
        }
        identities.insert(key, run.identity);
    }
    Ok(identities)
}

fn create_baseline_checkout(
    ctx: &Ctx,
    slug: &str,
    base: &str,
    probe: &str,
    brief_version: usize,
) -> Result<PathBuf> {
    let name = format!(
        "baseline-{slug}-{}-{}",
        &base[..base.len().min(8)],
        ulid::Ulid::new()
    );
    let chosen = super::lifecycle::worktree_path_for(&ctx.cwd, &name)?;
    let absolute = config::resolved(&gitio::toplevel(&ctx.cwd)?.join(chosen));
    let mut path = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                path.pop();
            }
            component => path.push(component.as_os_str()),
        }
    }
    let quoted_path = crate::context::shell_quote(&path.display().to_string());
    let mut allocation_attempted = false;
    let creation = (|| -> Result<()> {
        if let Some(prefix) = ctx.excluded_by_sandbox(&path)? {
            bail!(
                "{} lies outside the sandbox at {}",
                path.display(),
                prefix.display()
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        crate::worktree_usage::report_root_free(&path);
        if path.exists() {
            bail!("scratch path {} already exists", path.display());
        }
        allocation_attempted = true;
        gitio::git(
            &ctx.cwd,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().context("non-UTF8 worktree path")?,
                base,
            ],
        )?;
        Ok(())
    })();
    if let Err(error) = creation {
        if allocation_attempted {
            let mut cleanup_command = format!("git worktree remove --force --force {quoted_path}");
            let cleanup = (|| -> Result<()> {
                let registered = gitio::worktree_inventory(&ctx.cwd)?
                    .iter()
                    .any(|entry| entry.path == path);
                if registered {
                    gitio::remove_worktree(&ctx.cwd, &path, true)?;
                } else if path.exists() {
                    cleanup_command = format!("rm -rf -- {quoted_path}");
                    std::fs::remove_dir_all(&path)
                        .with_context(|| format!("cannot remove {}", path.display()))?;
                }
                let registrations = gitio::common_dir(&ctx.cwd)?.join("worktrees");
                if registrations.is_dir() {
                    for entry in std::fs::read_dir(&registrations)? {
                        let entry = entry?;
                        if !entry.file_type()?.is_dir() {
                            continue;
                        }
                        let admin = entry.path();
                        let gitdir = match std::fs::read_to_string(admin.join("gitdir")) {
                            Ok(gitdir) => gitdir,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(error) => return Err(error.into()),
                        };
                        if Path::new(gitdir.trim()) == path.join(".git") {
                            cleanup_command = format!(
                                "rm -rf -- {}",
                                crate::context::shell_quote(&admin.display().to_string())
                            );
                            std::fs::remove_dir_all(&admin)
                                .with_context(|| format!("cannot remove {}", admin.display()))?;
                        }
                    }
                }
                cleanup_command = format!("git worktree remove --force --force {quoted_path}");
                if gitio::worktree_inventory(&ctx.cwd)?
                    .iter()
                    .any(|entry| entry.path == path)
                {
                    bail!("worktree registration remains for {}", path.display());
                }
                Ok(())
            })();
            if let Err(cleanup) = cleanup {
                bail!(
                    "cannot create baseline scratch checkout {}: {error:#}
allocation retained: {cleanup:#}
cleanup: {cleanup_command}",
                    path.display()
                );
            }
        }
        bail!(
            "cannot create baseline scratch checkout {}: {error:#}
manual recipe:
git worktree add --detach {quoted_path} {base}
(cd {quoted_path} && arc verify {} --probe {} --brief-version {brief_version} --probe-phase baseline)
git worktree remove --force {quoted_path}",
            path.display(),
            crate::context::shell_quote(slug),
            crate::context::shell_quote(probe)
        );
    }
    eprintln!("baseline scratch checkout: {}", path.display());
    Ok(path)
}

/// Resolve the HEAD blobs to overlay onto a baseline scratch checkout.
///
/// Explicit `overlay_paths` on the probe take precedence and refuse cleanly if
/// any declared path is absent or non-regular at `head`. When the probe
/// declares no explicit `overlay_paths` and `[probes].test_paths` globs are
/// configured, changed paths between `base` and `head` matching those globs
/// that exist as regular files at `head` are overlaid.
fn prepare_baseline_overlays(
    cwd: &Path,
    declaration: &crate::model::AcceptanceProbe,
    test_paths: &[String],
    base: &str,
    head: &str,
) -> Result<Vec<(String, u32, Vec<u8>)>> {
    let mut prepared = Vec::new();
    if !declaration.overlay_paths.is_empty() {
        for raw_path in &declaration.overlay_paths {
            let path = crate::model::validate_overlay_path(raw_path)?;
            let Some((mode, bytes)) = gitio::regular_blob_bytes(cwd, head, &path)? else {
                bail!(
                    "overlay path {path:?} for probe {:?} does not exist at HEAD {}",
                    declaration.name,
                    render::short_sha(head)
                );
            };
            prepared.push((path, mode, bytes));
        }
        return Ok(prepared);
    }
    if test_paths.is_empty() {
        return Ok(prepared);
    }
    let mut matched: Vec<String> = gitio::changed_paths(cwd, base, head)?
        .into_iter()
        .filter(|path| {
            test_paths
                .iter()
                .any(|pattern| crate::policy::glob_match(pattern, path))
        })
        .collect();
    matched.sort();
    matched.dedup();
    for raw_path in matched {
        let Ok(path) = crate::model::validate_overlay_path(&raw_path) else {
            continue;
        };
        if let Ok(Some((mode, bytes))) = gitio::regular_blob_bytes(cwd, head, &path) {
            prepared.push((path, mode, bytes));
        }
    }
    Ok(prepared)
}

/// Write prepared HEAD blobs into the detached baseline scratch checkout,
/// creating parent directories as needed and never following symlinks outside
/// the scratch directory.
fn apply_baseline_overlays(scratch_path: &Path, overlays: &[(String, u32, Vec<u8>)]) -> Result<()> {
    for (rel_path, mode, bytes) in overlays {
        let mut cursor = scratch_path.to_path_buf();
        let segments: Vec<&str> = rel_path.split('/').collect();
        for segment in &segments[..segments.len().saturating_sub(1)] {
            cursor.push(segment);
            if let Ok(meta) = std::fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    bail!(
                        "cannot overlay {rel_path:?}: ancestor {} in scratch checkout is a symlink",
                        cursor.display()
                    );
                }
            }
        }
        let target = scratch_path.join(rel_path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "cannot create overlay parent directory {}",
                    parent.display()
                )
            })?;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() {
                std::fs::remove_file(&target).with_context(|| {
                    format!(
                        "cannot replace symlink at overlay target {}",
                        target.display()
                    )
                })?;
            }
        }
        std::fs::write(&target, bytes)
            .with_context(|| format!("cannot write overlaid file {}", target.display()))?;
        #[cfg(unix)]
        if *mode == 0o100755 {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("cannot set executable mode on {}", target.display()))?;
        }
    }
    Ok(())
}

/// Read combined stdout/stderr captured for a run (bounded to 512 KiB plus any
/// trailing bytes from `output_tail`), falling back to `output_tail` when no
/// artifact file is present.
fn read_captured_output(
    output_root: &Path,
    artifact: Option<&crate::verification_output::OutputArtifact>,
    output_tail: Option<&str>,
) -> String {
    const MAX_INSPECT_BYTES: usize = 512 * 1024;
    if let Some(rel) = artifact.and_then(|a| a.path.as_deref()) {
        let path = output_root.join(rel);
        if let Ok(file) = std::fs::File::open(&path) {
            use std::io::Read;
            let mut buf = Vec::new();
            if file
                .take(MAX_INSPECT_BYTES as u64)
                .read_to_end(&mut buf)
                .is_ok()
            {
                let mut text = String::from_utf8_lossy(&buf).into_owned();
                if let Some(tail) = output_tail {
                    if buf.len() == MAX_INSPECT_BYTES {
                        text.push('\n');
                        text.push_str(tail);
                    }
                }
                return text;
            }
        }
    }
    output_tail.unwrap_or_default().to_string()
}

/// Inspect baseline probe output to guard against non-discriminating runs:
/// - `base-compile-error`: when an overlay is active and the baseline fails to
///   compile or import against base without executing a failing test assertion.
/// - `zero-tests`: when test-runner output shows zero tests executed and no
///   positive evidence of any executed test.
///
/// Custom shell probes without runner markers return `None`, and runs with
/// positive failing test evidence return `None` so genuine failures discharge.
fn classify_baseline_inconclusive(
    output: &str,
    result: VerifyResult,
    overlay_active: bool,
) -> Option<&'static str> {
    if output.is_empty() {
        return None;
    }
    let clean = strip_ansi(output);
    if overlay_active
        && result == VerifyResult::Fail
        && !has_failing_test_evidence(&clean)
        && has_compile_or_import_error(&clean)
    {
        return Some("base-compile-error");
    }
    if !has_executed_test_evidence(&clean) && has_zero_tests_marker(&clean) {
        return Some("zero-tests");
    }
    None
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// True when `suffix` appears in `line` immediately preceded by a positive
/// decimal integer (`>= 1`) bounded on the left by start-of-string or a
/// non-alphanumeric separator.
fn has_positive_count_before(line: &str, suffix: &str) -> bool {
    let bytes = line.as_bytes();
    let mut offset = 0;
    while let Some(pos) = line[offset..].find(suffix) {
        let abs = offset + pos;
        let mut start = abs;
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start < abs {
            let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            if left_ok {
                if let Ok(value) = line[start..abs].parse::<u64>() {
                    if value > 0 {
                        return true;
                    }
                }
            }
        }
        offset = abs + suffix.len();
    }
    false
}

fn has_failing_test_evidence(clean: &str) -> bool {
    for line in clean.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("test ") && lower.ends_with("... failed") {
            return true;
        }
        if lower.contains("test result: failed") && has_positive_count_before(&lower, " failed") {
            return true;
        }
        if trimmed.starts_with("FAIL [") || trimmed.starts_with("--- FAIL:") {
            return true;
        }
        if trimmed.starts_with("FAILED ") && trimmed.contains("::") {
            return true;
        }
        if lower.contains(" failed")
            && (lower.contains(" in ") || lower.contains(" passed") || lower.contains("===="))
            && has_positive_count_before(&lower, " failed")
        {
            return true;
        }
        if lower.starts_with("tests:") && has_positive_count_before(&lower, " failed") {
            return true;
        }
        if has_positive_count_before(&lower, " failing") {
            return true;
        }
    }
    false
}

fn has_executed_test_evidence(clean: &str) -> bool {
    if has_failing_test_evidence(clean) {
        return true;
    }
    for line in clean.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("running ") && has_positive_count_before(&lower, " test") {
            return true;
        }
        if lower.contains("test result:")
            && (has_positive_count_before(&lower, " passed")
                || has_positive_count_before(&lower, " failed"))
        {
            return true;
        }
        if lower.starts_with("test ") && lower.ends_with("... ok") {
            return true;
        }
        if trimmed.starts_with("=== RUN ")
            || trimmed.starts_with("--- PASS:")
            || trimmed.starts_with("PASS [")
        {
            return true;
        }
        if has_positive_count_before(&lower, " tests run")
            || has_positive_count_before(&lower, " test run")
        {
            return true;
        }
        if trimmed.starts_with("PASSED ") && trimmed.contains("::") {
            return true;
        }
        if lower.contains(" passed")
            && (lower.contains(" in ") || lower.contains("===="))
            && has_positive_count_before(&lower, " passed")
        {
            return true;
        }
        if lower.starts_with("tests:") && has_positive_count_before(&lower, " passed") {
            return true;
        }
        if has_positive_count_before(&lower, " passing") {
            return true;
        }
    }
    false
}

fn has_zero_tests_marker(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "running 0 tests",
        "0 passed; 0 failed",
        "error: no test target named",
        "collected 0 items",
        "no tests ran",
        "/ 0 selected",
        "[no test files]",
        "no tests to run",
        "no tests found",
        "no test files found",
        "0 tests run",
        "0 tests executed",
        "matched no tests",
        "no tests matched",
        "no tests were run",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn has_compile_or_import_error(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    clean.contains("error[E0")
        || lower.contains("could not compile")
        || clean.contains("ImportError")
        || clean.contains("ModuleNotFoundError")
        || clean.contains("TS23")
        || clean.contains("Cannot find module")
        || clean.contains("ERR_MODULE_NOT_FOUND")
        || lower.contains("[build failed]")
        || clean.contains("undefined:")
}

fn attach_work_reference(
    references: &mut crate::gate_work::References,
    store: &Store,
    cwd: &Path,
    item: &mut CompletedVerification,
) -> Result<()> {
    if item.attested {
        return Ok(());
    }
    if let Some(identity) = item.timing.work_identity.as_deref().cloned() {
        item.timing.work_tree = item.tested_tree.as_ref().map(|tree| {
            Box::new(crate::gate_work::Tree {
                tree: tree.clone(),
                revision: Some(item.revision.clone()),
                clean: item.worktree_dirty == Some(false),
                unmoved: !item.tree_moved,
                parallel_probe: item.parallel_batch || item.worktree_dirty.is_none(),
            })
        });
        references.attach(
            store,
            cwd,
            identity,
            item.timing.budget_at_run.as_ref().and_then(|b| b.budget_ms),
            &mut item.timing,
        )?;
        if let Some(budget) = &item.timing.budget_at_run {
            let outcome =
                verification_execution_outcome(item.probe.as_ref(), item.result, item.timed_out);
            let mode = budget
                .budget_mode
                .unwrap_or(crate::gate_budget::BudgetMode::Legacy);
            item.timing.budget_at_run = Some(Box::new(
                crate::gate_budget::decide_destination(
                    outcome,
                    &crate::gate_budget::DestinationBudgetPolicy {
                        budget_ms: budget.budget_ms,
                        budget_sources: &budget.sources,
                        mode,
                        mode_sources: &[],
                        surface: crate::gate_budget::BudgetSurface::Integration,
                        suspension: budget.suspension.as_deref(),
                    },
                    &item.timing,
                )
                .to_judgement(),
            ));
        }
    }
    Ok(())
}

struct RecordedOutcome {
    result: VerifyResult,
    budget_accepted: bool,
    timed_out: bool,
    run_ms: Option<u64>,
    inconclusive_reason: Option<String>,
    intervals: crate::verification_timing::GateRunIntervals,
}

fn record_verification(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    input: VerificationInput,
) -> Result<i32> {
    record_verification_collecting(ctx, store, change_id, input, None)
}

fn record_verification_collecting(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    input: VerificationInput,
    collector: Option<&mut crate::verification_timing::VerificationStageCollector>,
) -> Result<i32> {
    let outcome = record_verification_outcome_at(ctx, &ctx.cwd, store, change_id, input)?;
    if let Some(collector) = collector {
        collector.add_executed(1);
        collector.record_gate_intervals(outcome.intervals);
    }
    Ok(
        if outcome.result == VerifyResult::Pass && outcome.budget_accepted {
            0
        } else {
            1
        },
    )
}

fn record_verification_outcome_at(
    ctx: &Ctx,
    command_cwd: &Path,
    store: &Store,
    change_id: &str,
    input: VerificationInput,
) -> Result<RecordedOutcome> {
    if input.budget.as_ref().is_some_and(|b| b.budget_ms.is_some()) {
        store.adopt_budgets()?;
    }
    let revision = match &input.tested_revision {
        Some(revision) => revision.clone(),
        None => gitio::fresh_read(|| gitio::head(command_cwd))?,
    };
    let hostname = match &input.execution_host {
        Some(hostname) => hostname.clone(),
        None => super::local_hostname(),
    };
    if input.attested_result.is_none() {
        eprintln!("running: {}", input.command);
    }
    // What the command is about to run against, captured before it runs. arc
    // cannot know the tree a remote runner used, so attested evidence records
    // no tree rather than the local one, which would be a guess.
    let before = if input.attested_result.is_none() {
        Some(gitio::worktree_tree(command_cwd)?)
    } else {
        None
    };
    let mut completed = execute_verification(
        input,
        command_cwd,
        revision.clone(),
        hostname,
        &store.root,
        &store.repository_id,
        change_id,
        None,
        None,
    )?;
    if !completed.attested {
        let post = gitio::fresh_read(|| gitio::head(command_cwd))?;
        if post != revision {
            eprintln!(
                "warning: head moved during verification ({revision} -> {post}); \
                 evidence recorded at {revision}"
            );
        }
        if let Some(before) = before {
            let after = gitio::worktree_tree(command_cwd)?;
            let commit_tree = gitio::commit_tree(command_cwd, &revision).ok();
            completed.worktree_dirty = commit_tree.map(|tree| tree != before);
            // Which kind of dirt, so the waiver reason is self-evident and the
            // frequency premise is measurable rather than remembered.
            if let Ok(dirt) = gitio::dirt(command_cwd) {
                completed.worktree_dirty_tracked = Some(dirt.tracked);
                completed.worktree_dirty_untracked = Some(dirt.untracked);
            }
            completed.tree_moved = after != before;
            if completed.tree_moved {
                eprintln!(
                    "warning: the worktree changed while the command ran, so this evidence \
                     describes no single tree"
                );
            }
            completed.tested_tree = Some(before);
        }
    }
    attach_work_reference(&mut Default::default(), store, command_cwd, &mut completed)?;
    let mut budget = completed.timing.budget_at_run.clone();
    if completed.landing.is_none() {
        if let Some(name) = completed.gate.as_deref() {
            let current_state = store.state(change_id)?;
            let current = ctx.declarations(&current_state)?;
            if current.gates.has_budgets() {
                store.adopt_budgets()?;
            }
            if let Some(gate) = current.gates.gates.get(name) {
                let mut judgement = gate.destination_budget_judgement(
                    verification_execution_outcome(
                        completed.probe.as_ref(),
                        completed.result,
                        completed.timed_out,
                    ),
                    crate::gate_budget::BudgetSurface::Integration,
                    &completed.timing,
                );
                let _ =
                    crate::gate_raise::fill_advice(&ctx.cwd, &current_state, name, &mut judgement);
                budget = Some(Box::new(judgement));
            }
        }
    }
    completed.display_budget = budget.clone();
    let accepted = budget.as_ref().is_none_or(|b| b.accepted());
    let subject = match (&completed.gate, &completed.probe) {
        (Some(gate), _) => format!("gate {gate}"),
        (None, Some(probe)) => format!("probe {}", probe.name),
        (None, None) => "gate command".to_string(),
    };
    if let Some(reason) = budget
        .as_deref()
        .and_then(|b| b.reason(&completed.timing, &completed.hostname))
    {
        println!("{subject}: {reason}");
    } else if let Some(warning) = budget
        .as_deref()
        .and_then(|b| crate::gate_budget::advisory_overrun_warning(&subject, b))
    {
        eprintln!("{warning}");
    }
    let result = completed.result;
    let timed_out = completed.timed_out;
    let run_ms = completed.timing.run_ms;
    let intervals = completed.intervals;
    let inconclusive_reason = completed
        .probe
        .as_ref()
        .and_then(|probe| probe.inconclusive_reason.clone());
    append_verifications(ctx, store, change_id, vec![completed])?;
    Ok(RecordedOutcome {
        result,
        budget_accepted: accepted,
        timed_out,
        run_ms,
        inconclusive_reason,
        intervals,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_verification(
    input: VerificationInput,
    cwd: &Path,
    revision: String,
    hostname: String,
    output_root: &Path,
    producing_store: &str,
    change_id: &str,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
) -> Result<CompletedVerification> {
    let VerificationInput {
        work_declaration,
        confine,
        timings,
        declaration,
        budget,
        exclusive,
        env,
        preparation_ms,
        run_id,
        mut probe,
        gate,
        command,
        timeout_seconds,
        attested_result,
        tested_revision: _,
        execution_host: _,
        runner,
        environment_identity,
        note,
        falsification,
        against_target,
        target_revision,
        landing,
    } = input;
    let _confinement = crate::confinement::Scope::new(&confine);
    let attested = attested_result.is_some();
    let mut timing = crate::verification_timing::VerificationTiming::default();
    let (execution_limit_ms, origin) = match timeout_seconds {
        Some(seconds) => (
            Some(seconds.checked_mul(1000).context("gate timeout overflow")?),
            Some("timeout".to_string()),
        ),
        None => (
            budget
                .as_ref()
                .and_then(|b| b.budget_ms)
                .map(|ms| ms.checked_mul(10).context("ten-times budget overflow"))
                .transpose()?,
            budget
                .as_ref()
                .and_then(|b| b.budget_ms)
                .map(|_| "budget-times-ten".to_string()),
        ),
    };
    let (result, exit_code, duration_ms, output_tail, output_artifact, timed_out, intervals) =
        match attested_result {
            // Attested evidence has only the caller's result because arc did not
            // execute a process or observe an exit code or duration.
            Some(result) => (
                result,
                None,
                None,
                None,
                None,
                false,
                crate::verification_timing::GateRunIntervals::default(),
            ),
            None => {
                let started = std::time::Instant::now();
                let observed = run_gate_budgeted_with_prep(
                    &command,
                    timings.as_deref(),
                    cwd,
                    execution_limit_ms.map(Duration::from_millis),
                    output_root,
                    producing_store,
                    exclusive
                        .as_ref()
                        .map(|request| (request, change_id, gate.as_deref().unwrap_or("command"))),
                    prepared,
                    pinned_cwd,
                    &env,
                )?;
                let duration_ms = started.elapsed().as_millis() as u64;
                timing = observed.timing;
                timing.prepare_ms = timing.prepare_ms.map(|ms| ms + preparation_ms);
                #[cfg(debug_assertions)]
                if let Ok(raw) = std::env::var("ARC_TEST_COMMAND_PREPARE_MS") {
                    timing.prepare_ms = Some(raw.parse().context("invalid test prepare_ms")?);
                }
                let mut result = VerifyResult::observed(
                    observed.status.success(),
                    observed.status.code(),
                    observed.timed_out,
                );
                if !observed.timed_out && result != VerifyResult::NotAdmitted {
                    if let Some(probe_ref) = probe.as_mut() {
                        if probe_ref.phase == ProbePhase::Baseline {
                            let full_output = read_captured_output(
                                output_root,
                                observed.output_artifact.as_ref(),
                                observed.output_tail.as_deref(),
                            );
                            if let Some(reason) = classify_baseline_inconclusive(
                                &full_output,
                                result,
                                !probe_ref.overlaid_paths.is_empty(),
                            ) {
                                result = VerifyResult::NotAdmitted;
                                probe_ref.inconclusive_reason = Some(reason.to_string());
                            }
                        }
                    }
                }
                let exit_code =
                    (!observed.admission_expired).then(|| observed.status.code().unwrap_or(-1));
                (
                    result,
                    exit_code,
                    Some(duration_ms),
                    observed.output_tail,
                    observed.output_artifact,
                    observed.timed_out,
                    observed.intervals,
                )
            }
        };
    if !attested {
        timing.exclusive = exclusive.as_ref().map(|request| request.name.clone());
        timing.admission_ms = exclusive
            .as_ref()
            .map(|request| request.admission.as_millis() as u64);
        timing.execution_limit_ms = execution_limit_ms;
        timing.execution_limit_origin = origin;
    }
    if timing.instructions.is_some() {
        let subject_key = gate
            .clone()
            .or_else(|| probe.as_ref().map(crate::gate_work::probe_work_key));
        if let (Some(subject_key), Some(declaration)) = (subject_key, work_declaration) {
            timing.work_identity = Some(Box::new(crate::gate_work::Identity::new(
                subject_key,
                declaration,
                hostname.clone(),
                &timing,
            )));
        }
    }
    let outcome = verification_execution_outcome(probe.as_ref(), result, timed_out);
    timing.budget_at_run = budget
        .filter(|b| b.budget_ms.is_some())
        .map(|b| Box::new(b.decide(outcome, &timing).to_judgement()));
    Ok(CompletedVerification {
        display_budget: None,
        declaration,
        run_id,
        probe,
        gate,
        command,
        timeout_seconds,
        revision,
        result,
        exit_code,
        duration_ms,
        timing,
        output_tail,
        output_artifact,
        timed_out,
        hostname,
        attested,
        runner,
        environment_identity,
        note,
        falsification,
        against_target,
        target_revision,
        landing,
        intervals,
        // Filled in by the caller, which is what sees the worktree on both
        // sides of the run.
        tested_tree: None,
        worktree_dirty: None,
        worktree_dirty_tracked: None,
        worktree_dirty_untracked: None,
        tree_moved: false,
        parallel_batch: false,
    })
}

/// Record what the gates observed. Whatever could not be recorded is printed
/// as `not recorded:`, so a refusal keeps the observed result without the
/// ledger holding evidence nobody wrote.
fn append_verifications(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    completed: Vec<CompletedVerification>,
) -> Result<()> {
    let observed = completed.iter().map(observed_result).collect::<Vec<_>>();
    let mut accounted = 0;
    let appended = record_verifications(ctx, store, change_id, completed, &mut accounted);
    if appended.is_err() && accounted < observed.len() {
        for line in &observed[accounted..] {
            eprintln!("not recorded: {line}");
        }
        appended.context("verification evidence was not recorded for the listed results; rerun those gates to record it")
    } else {
        appended
    }
}

fn observed_result(item: &CompletedVerification) -> String {
    let subject = match (&item.gate, &item.probe) {
        (Some(gate), _) => format!("gate {gate}"),
        (None, Some(probe)) => format!("probe {}", probe.name),
        (None, None) => format!("command {}", item.command),
    };
    let exit = item
        .exit_code
        .map(|code| format!(" (exit {code})"))
        .unwrap_or_default();
    format!("{subject}: {:?}{exit} at {}", item.result, item.revision)
}

/// An event ID is issued only at publication. Until then, each attempt
/// owns a distinct ref, even when several gates tested the same object.
struct VerificationPin {
    name: String,
    oid: String,
    target: bool,
}

impl VerificationPin {
    fn prepare(cwd: &Path, change: &str, oid: &str, target: bool) -> Result<Self> {
        let kind = if target { "target" } else { "tree" };
        let name = gitio::tree_retention_ref(
            change,
            &format!("prepare-{kind}-{}", crate::ids::new_identifier()),
        );
        gitio::git(cwd, &["update-ref", "--no-deref", &name, oid, ""])?;
        Ok(Self {
            name,
            oid: oid.into(),
            target,
        })
    }

    fn discard(&self, cwd: &Path) {
        if let Err(error) = gitio::git(
            cwd,
            &["update-ref", "--no-deref", "-d", &self.name, &self.oid],
        ) {
            eprintln!(
                "warning: could not remove preparation pin {}: {error:#}",
                self.name
            );
        }
    }

    /// Creation and withdrawal form one Git transaction. A rejected handoff
    /// leaves the preparation ref holding the published evidence. A sibling
    /// may already have installed the same destination pin.
    fn publish(&self, cwd: &Path, event: &Event) -> Option<String> {
        let name = if self.target {
            gitio::target_retention_ref(&event.change_id, &self.oid)
        } else {
            gitio::tree_retention_ref(&event.change_id, &event.event_id)
        };
        let already_held = || {
            self.target
                && gitio::list_refs(cwd, &name).is_ok_and(|refs| {
                    refs.iter()
                        .any(|(reference, oid)| reference == &name && oid == &self.oid)
                })
        };
        if already_held() {
            self.discard(cwd);
            return None;
        }
        let absent = gitio::absent_oid(&self.oid);
        let moves = [
            gitio::RefUpdate {
                name: name.clone(),
                old: absent.clone(),
                new: self.oid.clone(),
            },
            gitio::RefUpdate {
                name: self.name.clone(),
                old: self.oid.clone(),
                new: absent,
            },
        ];
        match gitio::update_refs(cwd, &moves) {
            Ok(()) => Some(name),
            Err(error) => {
                if already_held() {
                    self.discard(cwd);
                } else {
                    eprintln!("warning: could not transfer preparation pin {} to {name} for {}: {error:#}", self.name, self.oid);
                }
                None
            }
        }
    }
}

enum VerificationPublication {
    Pending,
    Published,
    Unconfirmed,
}

struct VerificationRecord {
    publication: VerificationPublication,
    event: crate::store::LocalEvent,
    pins: Vec<VerificationPin>,
    budget_marker: String,
}

impl VerificationRecord {
    fn draft(
        ctx: &Ctx,
        store: &Store,
        change_id: &str,
        item: CompletedVerification,
    ) -> Result<Self> {
        let result = item.result;
        let budget_applies_to_outcome = !item.timed_out
            && match &item.probe {
                Some(probe) if probe.phase == ProbePhase::Baseline => result == VerifyResult::Fail,
                _ => result == VerifyResult::Pass,
            };
        let budget_marker = match item
            .display_budget
            .as_deref()
            .or(item.timing.budget_at_run.as_deref())
        {
            Some(budget)
                if budget_applies_to_outcome
                    && budget.verdict == crate::gate_budget::BudgetVerdict::OverBudget =>
            {
                format!(
                    " (over budget, ran {} of {})",
                    crate::gate_budget::duration(budget.run_ms.expect("over-budget run")),
                    crate::gate_budget::duration(budget.budget_ms.expect("declared budget"))
                )
            }
            Some(budget) if budget_applies_to_outcome => {
                crate::gate_budget::acceptance_line(budget)
                    .map(|line| format!(" ({line})"))
                    .unwrap_or_default()
            }
            _ => String::new(),
        };
        let tree = gitio::commit_tree(&ctx.cwd, &item.revision).ok();
        let payload = Payload::VerificationRecorded {
            declaration: item.declaration,
            run_id: item.run_id,
            probe: item.probe,
            gate: item.gate,
            command: item.command,
            timeout_seconds: item.timeout_seconds,
            revision: item.revision,
            result: item.result,
            exit_code: item.exit_code,
            duration_ms: item.duration_ms,
            timing: item.timing,
            output_tail: item.output_tail,
            output_artifact: item.output_artifact,
            timed_out: item.timed_out,
            hostname: item.hostname,
            attested: item.attested,
            runner: item.runner,
            environment: item
                .environment_identity
                .map(|identity| EnvironmentEvidence {
                    identity,
                    producing_store: store.repository_id.clone(),
                }),
            note: item.note,
            falsification: item.falsification,
            falsification_inferred: None,
            // The content the gate holds for, written beside the revision
            // carrying it so the record still says what was evaluated once
            // that commit is unreachable. Unknown rather than guessed where
            // the revision does not resolve here, which is any attested run
            // naming a revision this repository does not have.
            tree,
            against_target: item.against_target,
            target_revision: item.target_revision,
            landing: item.landing,
            tested_tree: item.tested_tree,
            worktree_dirty: item.worktree_dirty,
            worktree_dirty_tracked: item.worktree_dirty_tracked,
            worktree_dirty_untracked: item.worktree_dirty_untracked,
            tree_moved: item.tree_moved,
        };
        Ok(Self {
            publication: VerificationPublication::Pending,
            event: ctx.event(store, change_id, payload)?,
            pins: Vec::new(),
            budget_marker,
        })
    }

    fn prepare(&mut self, cwd: &Path) {
        let event = &mut *self.event;
        let Payload::VerificationRecorded {
            tested_tree,
            target_revision,
            worktree_dirty,
            timing,
            ..
        } = &mut event.payload
        else {
            unreachable!()
        };
        if let Some(tree) = tested_tree {
            match VerificationPin::prepare(cwd, &event.change_id, tree, false) {
                Ok(pin) => self.pins.push(pin),
                Err(error) => {
                    eprintln!("warning: could not keep tree {tree} reachable ({error:#}); recording this run without local provenance");
                    *tested_tree = None;
                    *worktree_dirty = None;
                    if let Some(tree) = &mut timing.work_tree {
                        tree.clean = false;
                    }
                }
            }
        }
        if let Some(target) = target_revision {
            match VerificationPin::prepare(cwd, &event.change_id, target, true) {
                Ok(pin) => self.pins.push(pin),
                Err(error) => {
                    eprintln!("warning: could not keep verification destination {target} reachable ({error:#}); recording this run without destination provenance");
                    *target_revision = None;
                }
            }
        }
    }

    fn append(&mut self, store: &Store) -> Result<()> {
        if let Err(error) = store.append_local_event(&mut self.event) {
            let publication = store.publication_after_failed_append(&self.event);
            if publication == "absent" {
                return Err(error);
            }
            self.publication = VerificationPublication::Unconfirmed;
            let id = &self.event.event_id;
            return Err(error).context(format!(
                "verification event {id} publication {publication}. Inspect arc show before retrying"
            ));
        }
        self.publication = VerificationPublication::Published;
        Ok(())
    }

    fn report(&self, ctx: &Ctx, st: &ChangeState) {
        let Payload::VerificationRecorded {
            gate,
            probe,
            attested,
            result,
            revision,
            exit_code,
            timing,
            command,
            timeout_seconds,
            environment,
            ..
        } = &self.event.payload
        else {
            unreachable!()
        };
        if let Some(budget) = timing.budget_at_run.as_ref().and_then(|b| b.budget_ms) {
            let mut recent = std::iter::once(timing.run_ms)
                .chain(
                    st.verifications
                        .iter()
                        .rev()
                        .filter(|e| {
                            e.gate == *gate
                                && e.probe.as_ref().map(|p| (&p.name, p.phase))
                                    == probe.as_ref().map(|p| (&p.name, p.phase))
                                && e.delta.is_none()
                                && !e.attested
                                && e.result != VerifyResult::NotAdmitted
                                && e.command == *command
                                && e.timeout_seconds == *timeout_seconds
                                && e.environment.as_ref().map(|e| &e.identity)
                                    == environment.as_ref().map(|e| &e.identity)
                        })
                        .map(|e| e.timing.run_ms),
                )
                .flatten()
                .take(20)
                .collect::<Vec<_>>();
            recent.sort_unstable();
            if let Some(median) = recent.get(recent.len().saturating_sub(1) / 2) {
                if u128::from(*median) * 100 > u128::from(budget) * 80 {
                    let subject = match (gate, probe) {
                        (Some(gate), _) => format!("gate {gate}"),
                        (None, Some(probe)) => format!("probe {}", probe.name),
                        (None, None) => "gate command".to_string(),
                    };
                    eprintln!(
                        "{subject}: recent command median {} exceeds 80% of budget {}",
                        crate::gate_budget::duration(*median),
                        crate::gate_budget::duration(budget)
                    );
                }
            }
        }
        let budget_marker = &self.budget_marker;
        let inconclusive_reason = probe
            .as_ref()
            .and_then(|probe| probe.inconclusive_reason.as_deref());
        if let Some(gate) = gate {
            let declared_by = ctx
                .declarations(st)
                .ok()
                .and_then(|declarations| {
                    declarations
                        .gates
                        .gates
                        .get(gate)
                        .map(|item| item.declared_by.join(", "))
                })
                .filter(|sources| !sources.is_empty())
                .unwrap_or_else(|| "declaration source unavailable".to_string());
            println!("gate: {gate} (declared by {declared_by})");
        }
        let (attested_marker, executed_marker) = if *attested {
            (" (attested)", "")
        } else if *result == VerifyResult::NotAdmitted {
            ("", "")
        } else {
            ("", " (executed)")
        };
        if let Some(reason) = inconclusive_reason {
            println!(
                "verification: Inconclusive ({reason}){attested_marker}{budget_marker}{executed_marker} at {revision}"
            );
        } else {
            println!(
                "verification: {result:?}{attested_marker}{budget_marker}{executed_marker} at {revision}"
            );
            if *result == VerifyResult::NotAdmitted {
                if exit_code.is_none() && !*attested {
                    println!("not admitted: exclusive admission expired before any check ran; rerun the gate");
                } else {
                    println!(
                        "not admitted: the command exited {} before any check ran, so nothing was \
                         evaluated; rerun the gate",
                        crate::model::NOT_ADMITTED_EXIT
                    );
                }
            }
        }
        println!("event: {}", self.event.event_id);
    }
}

/// Replay before touching refs, then repeat from a fresh read under the
/// publication locks. A hook can close the change, add evidence, or change
/// the admitted rewrite history. Only the second replay authorizes append.
fn replay_verifications(
    store: &Store,
    change_id: &str,
    records: &mut [VerificationRecord],
) -> Result<ChangeState> {
    let read = store.read()?;
    let mut events = read.events(change_id)?;
    let mut st = read.project(&events)?;
    crate::replica::localize_change(&store.repository_id, &events, &mut st);
    for record in records {
        let event = &mut record.event;
        ensure_append_allowed(&st, &event.payload)?;
        if let Payload::VerificationRecorded {
            result: VerifyResult::Pass,
            probe: None,
            gate,
            command,
            falsification_inferred,
            ..
        } = &mut event.payload
        {
            *falsification_inferred =
                state::infer_falsification(&st.verifications, gate.as_deref(), command);
        }
        events.push(event.preview_after(&events)?);
    }
    read.project(&events)
        .context("verification would make the change unreadable; nothing was written")?;
    Ok(st)
}

fn record_verifications(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    completed: Vec<CompletedVerification>,
    accounted: &mut usize,
) -> Result<()> {
    let mut records = completed
        .into_iter()
        .map(|item| VerificationRecord::draft(ctx, store, change_id, item))
        .collect::<Result<Vec<_>>>()?;
    let mut state = replay_verifications(store, change_id, &mut records)?;
    for record in &mut records {
        record.prepare(&ctx.cwd);
    }

    let append = (|| -> Result<()> {
        let _transition = store.lock_transition(change_id)?;
        let _repository_events = store.lock_repository_events()?;
        state = replay_verifications(store, change_id, &mut records)?;
        for record in &mut records {
            record.append(store)?;
        }
        Ok(())
    })();

    finish_verification_pins(&ctx.cwd, store, change_id, &records);
    for record in &records {
        match record.publication {
            VerificationPublication::Pending => break,
            VerificationPublication::Published => record.report(ctx, &state),
            VerificationPublication::Unconfirmed => {}
        }
        *accounted += 1;
    }
    append
}

fn finish_verification_pins(
    cwd: &Path,
    store: &Store,
    change_id: &str,
    records: &[VerificationRecord],
) {
    let mut installed = Vec::new();
    for record in records {
        for pin in &record.pins {
            match record.publication {
                VerificationPublication::Pending => pin.discard(cwd),
                VerificationPublication::Published => {
                    if let Some(name) = pin.publish(cwd, &record.event) {
                        installed.push((name, pin.oid.as_str()));
                    }
                }
                // An unreadable publication can still cite these objects.
                VerificationPublication::Unconfirmed => {}
            }
        }
    }
    if !installed.is_empty() {
        if let Err(error) = release_integrated_pins(cwd, store, change_id, installed) {
            eprintln!("warning: could not check verification pins after publication: {error:#}");
        }
    }
}

/// Integration may have enumerated the preparation refs before the handoff.
/// A closure after this read sees the final names in its own cleanup.
fn release_integrated_pins(
    cwd: &Path,
    store: &Store,
    change_id: &str,
    installed: Vec<(String, &str)>,
) -> Result<()> {
    let Some(commit) = store
        .state(change_id)?
        .closure
        .filter(|closure| closure.outcome == Closure::Integrated)
        .and_then(|closure| closure.integrated_commit)
    else {
        return Ok(());
    };
    let reachable = gitio::reachable_objects(cwd, &commit)?;
    for (name, oid) in installed {
        if reachable.contains(oid) {
            gitio::git(cwd, &["update-ref", "--no-deref", "-d", &name, oid])?;
        }
    }
    Ok(())
}

/// The refusal for a verify that names nothing to run, with the choices that
/// would have run something and the declared gates `--all` covers.
fn missing_selector(ctx: &Ctx, st: &state::ChangeState) -> String {
    let declared = ctx
        .declarations(st)
        .map(|declarations| declarations.gates.gates.keys().cloned().collect::<Vec<_>>());
    let gates = match declared {
        Ok(names) if names.is_empty() => "no gates are declared".to_string(),
        Ok(names) => format!("declared gates: {}", names.join(", ")),
        Err(_) => "the declared gates could not be read".to_string(),
    };
    format!(
        "nothing to run: pass --all for every declared gate, --gate <name> for one, or \
         --command <cmd> for an ad hoc check ({gates})"
    )
}

fn nonempty_attestation_value(value: Option<String>, flag: &str) -> Result<String> {
    let value = value.with_context(|| format!("--attest requires {flag} <VALUE>"))?;
    let value = value.trim();
    if value.is_empty() {
        bail!("{flag} must not be empty");
    }
    Ok(value.to_owned())
}

pub(super) struct GateRun {
    pub(super) admission_expired: bool,
    pub(super) status: ExitStatus,
    pub(super) output_tail: Option<String>,
    pub(super) output_artifact: Option<crate::verification_output::OutputArtifact>,
    pub(super) timed_out: bool,
    pub(super) timing: crate::verification_timing::VerificationTiming,
    pub(super) intervals: crate::verification_timing::GateRunIntervals,
}

impl GateRun {
    fn not_admitted(wait_ms: u64, admission: Option<(u64, u64)>) -> Self {
        use std::os::unix::process::ExitStatusExt;
        Self {
            admission_expired: true,
            status: ExitStatus::from_raw(75 << 8),
            output_tail: None,
            output_artifact: None,
            timed_out: false,
            timing: crate::verification_timing::VerificationTiming {
                wait_ms: Some(wait_ms),
                ..Default::default()
            },
            intervals: crate::verification_timing::GateRunIntervals {
                admission,
                prepare: None,
                run: None,
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_gate_budgeted(
    cmd: &str,
    timings: Option<&str>,
    cwd: &Path,
    timeout: Option<Duration>,
    output_root: &Path,
    producing_store: &str,
    admission: Option<(&crate::exclusive::Request, &str, &str)>,
    env: &crate::gate_trailers::GateCommandEnv,
) -> Result<GateRun> {
    run_gate_budgeted_with_prep(
        cmd,
        timings,
        cwd,
        timeout,
        output_root,
        producing_store,
        admission,
        None,
        None,
        env,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_gate_budgeted_with_prep(
    cmd: &str,
    timings: Option<&str>,
    cwd: &Path,
    timeout: Option<Duration>,
    output_root: &Path,
    producing_store: &str,
    admission: Option<(&crate::exclusive::Request, &str, &str)>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
    env: &crate::gate_trailers::GateCommandEnv,
) -> Result<GateRun> {
    with_check_timings(timings, cwd, || {
        run_gate_with_capture(
            cmd,
            cwd,
            timeout,
            admission,
            prepared,
            pinned_cwd,
            env,
            || crate::verification_output::Capture::new(output_root, producing_store),
        )
    })
}

pub(super) fn measure_gate(gate: &gates::Gate, name: &str, cwd: &Path) -> Result<GateRun> {
    let _confinement = crate::confinement::Scope::new(&gate.confine);
    let request = crate::exclusive::Request::for_gate(gate);
    let env = crate::gate_trailers::GateCommandEnv::for_gate(gate);
    with_check_timings(gate.timings.as_deref(), cwd, || {
        run_gate_with_capture(
            &gate.command,
            cwd,
            gate.execution_limit()?.0.map(Duration::from_millis),
            request
                .as_ref()
                .map(|request| (request, "measurement", name)),
            None,
            None,
            &env,
            crate::verification_output::Capture::transient,
        )
    })
}

fn with_check_timings(
    timings: Option<&str>,
    cwd: &Path,
    run: impl FnOnce() -> Result<GateRun>,
) -> Result<GateRun> {
    let pending = timings.map(|name| crate::check_timings::Pending::begin(cwd, name));
    let mut run = run()?;
    if !run.admission_expired {
        if let Some((pending, name)) = pending.zip(timings) {
            let receipt = pending.finish(cwd, name);
            if let Some(error) = &receipt.error {
                eprintln!("check timings {name:?}: {error}; gate outcome is unchanged");
            }
            if receipt.dropped > 0 {
                eprintln!(
                    "check timings {name:?}: retained {} entries; dropped {}",
                    receipt.checks.len(),
                    receipt.dropped
                );
            }
            run.timing.check_timings = Some(Box::new(receipt));
        }
    }
    Ok(run)
}

#[allow(clippy::too_many_arguments)]
fn run_gate_with_capture(
    cmd: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    admission: Option<(&crate::exclusive::Request, &str, &str)>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
    env: &crate::gate_trailers::GateCommandEnv,
    capture: impl FnOnce() -> crate::verification_output::Capture,
) -> Result<GateRun> {
    let (shell, wait_ms, admission_interval) = match admission {
        Some((request, change, gate)) => {
            let adm_start = crate::verification_timing::monotonic_ns();
            let (lock, wait_ms) = crate::exclusive::acquire(request, cwd, change, gate)?;
            let Some(lock) = lock else {
                let adm_end = crate::verification_timing::monotonic_ns();
                return Ok(GateRun::not_admitted(
                    wait_ms,
                    adm_start.zip(adm_end).filter(|(s, e)| e >= s),
                ));
            };
            let (shell, slot_wait_ms) = crate::slots::measured_shell_with_lock(cwd, Some(lock))?;
            let adm_end = crate::verification_timing::monotonic_ns();
            (
                shell,
                wait_ms + slot_wait_ms,
                adm_start.zip(adm_end).filter(|(s, e)| e >= s),
            )
        }
        None => {
            let adm_start = crate::verification_timing::monotonic_ns();
            let (shell, slot_wait_ms) = crate::slots::measured_shell(cwd)?;
            let adm_end = crate::verification_timing::monotonic_ns();
            let interval = (slot_wait_ms > 0)
                .then(|| adm_start.zip(adm_end).filter(|(s, e)| e >= s))
                .flatten();
            (shell, slot_wait_ms, interval)
        }
    };
    run_gate_in_shell(
        shell,
        wait_ms,
        admission_interval,
        cmd,
        cwd,
        timeout,
        prepared,
        pinned_cwd,
        env,
        capture,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_gate_in_shell(
    mut shell: crate::slots::Shell,
    wait_ms: u64,
    admission_interval: Option<(u64, u64)>,
    cmd: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    prepared: Option<&crate::warm_worktree::PreparedStorage>,
    pinned_cwd: Option<std::os::fd::RawFd>,
    env: &crate::gate_trailers::GateCommandEnv,
    capture: impl FnOnce() -> crate::verification_output::Capture,
) -> Result<GateRun> {
    let command = &mut shell.command;
    command
        .arg("-c")
        .arg(format!("exec 2>&1\n{cmd}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .detached_session();
    if let Some(fd) = pinned_cwd {
        command.env_remove("PWD");
        // SAFETY: `fchdir` is async-signal-safe and `fd` remains open in the
        // parent across `spawn` (closing automatically on `execve` via CLOEXEC).
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    } else {
        command.current_dir(cwd);
    }
    env.apply(command);
    let preparing = Instant::now();
    let prep_start = crate::verification_timing::monotonic_ns();
    let _preparation = if let Some(prepared) = prepared {
        prepared.configure(command);
        crate::warm_worktree::CommandLease::default()
    } else {
        crate::warm_worktree::prepare_command(command, cwd)?
    };
    let prep_end = crate::verification_timing::monotonic_ns();
    let prepare_ms = preparing.elapsed().as_millis() as u64;
    #[cfg(not(test))]
    let mut deadline = None;
    #[cfg(test)]
    let mut deadline = timeout.and_then(|limit| Instant::now().checked_add(limit));
    let _watch = crate::interruption::Watch::start().context("cannot watch for interruption")?;
    crate::interruption::check()?;
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("gate-before-launch")?;
    shell.check_exclusive_cancelled()?;
    let mut work_conditions = crate::gate_work::conditions_before_spawn();
    let arc_cpu_before = crate::gate_work::arc_cpu();
    let mut child = shell.spawn().context("failed to run gate command")?;
    let stdout = child
        .child()
        .stdout
        .take()
        .context("gate output pipe unavailable")?;
    let (reader_done_tx, reader_done_rx) = mpsc::sync_channel(1);
    let capture = capture();
    let reader = thread::spawn(move || {
        capture.read_with_notify(stdout, || {
            let _ = reader_done_tx.send(());
        })
    });

    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("gate-command-spawned")?;
    let mut exited = false;
    let mut reader_done = false;
    let timed_out = loop {
        if !exited {
            exited = child
                .leader_exited()
                .context("failed to wait for gate command")?;
        }
        if deadline.is_none() {
            if let (Some(limit), Some(start_ns), Some(now_ns)) = (
                timeout,
                child.observation.started_ns,
                crate::verification_timing::monotonic_ns(),
            ) {
                let elapsed = Duration::from_nanos(now_ns.saturating_sub(start_ns));
                deadline = Some(
                    Instant::now()
                        .checked_add(limit.saturating_sub(elapsed))
                        .context("gate timeout is too large")?,
                );
            }
        }
        if !reader_done {
            reader_done = match reader_done_rx.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => true,
                Err(TryRecvError::Empty) => false,
            };
        }
        if (exited && reader_done)
            || crate::interruption::check().is_err()
            || child.is_exclusive_cancelled_fast()
        {
            break false;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break true;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let status = child
        .stop()
        .context("failed to stop the gate's process group")?;
    let finished_ns = crate::verification_timing::monotonic_ns();
    crate::interruption::check()?;
    child.check_exclusive_cancelled()?;

    let (output, output_artifact) = join_before_deadline(reader, deadline, "gate output reader")?
        .transpose()
        .context("failed to read gate output")?
        .map(|(output, artifact)| (output, Some(artifact)))
        .unwrap_or_default();
    let output_tail = (!output.is_empty()).then(|| String::from_utf8_lossy(&output).into_owned());
    let mut timing = child.observation.timing.clone();
    work_conditions.invocation_cpu_ms = crate::gate_work::cpu_during(arc_cpu_before, &timing);
    crate::gate_work::record_tree_cpu(&timing);
    timing.work_conditions = Some(Box::new(work_conditions));
    timing.wait_ms = Some(wait_ms);
    timing.prepare_ms = Some(prepare_ms);
    timing.run_ms = child
        .observation
        .started_ns
        .zip(finished_ns)
        .and_then(|(start, end)| end.checked_sub(start))
        .map(|ns| ns / 1_000_000);
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var("ARC_TEST_COMMAND_RUN_MS") {
        timing.run_ms = Some(raw.parse().context("invalid test command run_ms")?);
        timing.instructions = None;
        timing.host_busy_ms = None;
        timing.host_capacity_ms = None;
    }
    crate::gate_work::test_observations(&mut timing)?;
    let run_interval = child
        .observation
        .started_ns
        .zip(finished_ns)
        .filter(|(start, end)| end >= start);
    let prepare_interval = prep_start.zip(prep_end).filter(|(start, end)| end >= start);
    Ok(GateRun {
        admission_expired: false,
        status,
        output_tail,
        output_artifact,
        timed_out,
        timing,
        intervals: crate::verification_timing::GateRunIntervals {
            admission: admission_interval,
            prepare: prepare_interval,
            run: run_interval,
        },
    })
}

pub fn hold(ctx: &Ctx, reference: &str, reason: String) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, st) = locked_state(&store, reference)?;
    let payload = Payload::HoldSet { reason };
    ensure_append_allowed(&st, &payload)?;
    let mut ev = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut ev)?;
    // The event ID is how this hold is released, so printing it is what makes
    // an independent hold usable rather than merely recorded.
    println!("hold {} set on {change_id}", ev.event_id);
    Ok(())
}

/// Release one hold by the event that set it. Naming the hold is what lets two
/// collaborators hold the same change without either lifting the other's.
pub fn release_hold(
    ctx: &Ctx,
    reference: &str,
    hold_event_id: &str,
    reason: Option<String>,
) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, st) = locked_state(&store, reference)?;
    if st.holds.is_empty() {
        bail!("no active hold on {change_id}");
    }
    let held = resolve_hold(&st, hold_event_id, &change_id)?;
    let mut ev = ctx.event(
        &store,
        &change_id,
        Payload::HoldReleased {
            hold_event_id: Some(held.clone()),
            reason,
        },
    )?;
    store.append_local_event(&mut ev)?;
    println!("hold {held} released on {change_id}");
    let left = st.holds.len() - 1;
    if left > 0 {
        println!("{left} other hold(s) still active");
    }
    Ok(())
}

/// Resolve a hold reference to an exact active hold event, accepting a unique
/// prefix the way every other event reference in the CLI does.
fn resolve_hold(state: &ChangeState, reference: &str, change_id: &str) -> Result<String> {
    // An unset shell variable expands to the empty string, which every ID is
    // a prefix of. Releasing a hold by accident is exactly what the identity
    // exists to prevent.
    if reference.is_empty() {
        bail!("name the hold to release; an empty reference matches every hold");
    }
    let matches: Vec<&String> = state
        .holds
        .keys()
        .filter(|id| id.starts_with(reference))
        .collect();
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!(
            "{reference} is not an active hold on {change_id}; active: {}",
            state.holds.keys().cloned().collect::<Vec<_>>().join(", ")
        ),
        many => bail!(
            "{reference} matches {} active holds on {change_id}; name one exactly",
            many.len()
        ),
    }
}

/// The review obligation an integration declares in place of a verdict
/// nobody recorded, as the caller spelled it.
pub struct DebtDeclaration {
    pub reason: String,
    pub kind: Option<DebtMissing>,
    pub read: super::audit::IneligibleInputs,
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
        return super::provisional::integrate_provisionally(ctx, references, args);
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
enum QueueSelection {
    Named(Vec<String>),
    Tagged(Vec<String>),
}

/// What one queued change's turn produced, in the terms the summary reports.
enum QueueStep {
    Landed(String),
    Planned(String),
    Skipped(String),
    Stopped { code: i32, reason: String },
}

/// Integrate in dependency order, stopping at the first member that needs
/// intervention. Fast-forward queues refuse divergence before any replay or
/// gate run; merge queues can replay conflicted branches. Each integration
/// uses the same target and change locks as a single-change invocation.
fn integrate_queue(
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
fn queue_budget_stop(st: &ChangeState, report: &StatusReport) -> Option<QueueStep> {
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

fn queue_step(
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
fn queue_dry_run(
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
        !super::dependency_integrated_with_projection(id, &states, projected_closures)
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
                let preview = super::rewrite::preview_range_trailers(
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
                    super::rewrite::check_integrate_shared_safety(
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
struct SingleOptions {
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
pub(super) struct CleanupStyle {
    pub(super) enabled: bool,
    pub(super) discard: crate::style::Discard,
    pub(super) disposable: Vec<crate::artifacts::Rule>,
}

pub(super) fn cleanup_landed_member(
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
struct IntegrationStyle {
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
fn read_expected_basis(path: &Path) -> Result<IntegrationPlan> {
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
enum ClosedBehavior {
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
pub(super) fn target_checkout(ctx: &Ctx, st: &ChangeState, target: &str) -> Result<TargetCheckout> {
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
fn same_path(left: &Path, right: &Path) -> bool {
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
pub(super) fn checkout_tracked_dirt(checkout: &Path) -> Result<()> {
    integration::guard_tracked_dirt(checkout, gitio::dirt(checkout)?.tracked)
        .map_err(Refusal::into_error)
}

/// Refuse when a merge or a promotion would write over a path the checkout
/// holds untracked or ignored, and report the paths it leaves untouched.
pub(super) fn checkout_writes(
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
fn write_collisions(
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
fn report_untouched(checkout: &TargetCheckout, left: &[String]) {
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
fn name_first_few(paths: &[String], limit: usize) -> String {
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
fn integrate_one(
    ctx: &Ctx,
    initial: ChangeState,
    into: Option<String>,
    message: Option<String>,
    cleanup: CleanupStyle,
    closed_behavior: ClosedBehavior,
    options: SingleOptions,
) -> Result<i32> {
    let mut debt_receipt: Option<super::audit::DebtReceipt> = None;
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
        if super::fork::fork_slug_for_branch(&ctx.cwd, &st.branch)?.is_none() {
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
                    let receipt = super::audit::declare_debt_locked(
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
                        super::audit::record_debt_importance_locked(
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
            let caller = super::claims::command_identity(ctx).ok();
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
                let prepared = super::rewrite::prepare_auto_stamp_for_integrate(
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
                super::audit::record_debt_importance_locked(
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
        super::slots::release_change_slot(ctx, &store, &st, Some(&merged), Some(&st.branch));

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
        super::slots::warm_after_integration(ctx);
        Ok(0)
    })();
    // A publication failure's own message already names the event and its
    // state; any other later refusal leaves a debt the caller must be told is
    // in the ledger.
    let refused = match &result {
        Ok(code) => *code != 0,
        Err(error) => error
            .downcast_ref::<super::audit::DebtPublicationFailure>()
            .is_none(),
    };
    if let Some(receipt) = debt_receipt.filter(|_| refused) {
        eprintln!("{}", receipt.summary());
    }
    result
}

/// The closure that satisfied each of the change's prerequisites, followed
/// through supersession, read through one read of the ledger.
pub(super) fn prerequisite_closures(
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
fn authorization_basis(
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
fn consumed_declarations(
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
pub(super) fn verification_execution_outcome(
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
pub(super) fn collect_gate_budget_authorizations(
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

pub(super) fn ensure_destination_actor(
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

pub(super) fn normalized_declarations(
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
fn contribution_policy(ctx: &Ctx, st: &ChangeState) -> Result<Option<crate::policy::Contribution>> {
    Ok(ctx.declarations(st)?.policy.contribution)
}

/// Local history constraints count the reviewed head above its target.
fn integration_history(ctx: &Ctx, st: &ChangeState, target: &str) -> Result<()> {
    if st.is_closed() || !gitio::branch_exists(&ctx.cwd, target) {
        return Ok(());
    }
    let target_head = gitio::branch_head(&ctx.cwd, target)?;
    let policy = crate::policy::load_at(&ctx.cwd, &target_head)?;
    integration_history_with_policy(ctx, st, &target_head, &policy)
}

fn integration_history_with_policy(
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
fn contribution_shape(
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
fn record_ready_to_send(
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
fn warn_moved(moved: Option<&str>) {
    if let Some(moved) = moved {
        eprintln!("warning: {moved}; proceeding on the fresh decision");
    }
}

fn ff_diverged(ctx: &Ctx, st: &ChangeState, target: &str) -> Result<bool> {
    if change_status(st) != "open"
        || st.iterating
        || st.latest_patchset().is_none()
        || !gitio::branch_exists(&ctx.cwd, target)
        || super::fork::fork_slug_for_branch(&ctx.cwd, &st.branch)?.is_some()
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

fn refuse_initialized_gitlink_changes(checkout: &Path, old: &str, approved: &str) -> Result<()> {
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
fn recover_unpublished_stamp_failure(
    wt: &Path,
    stamp: &super::rewrite::PreparedAutoStamp,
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

fn transition_failure(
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

fn integration_recovery(checkout: &Path, target: &str, cause: anyhow::Error) -> anyhow::Error {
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

fn refuse_divergence(st: &ChangeState, target: &str, recorded_target: &str) -> i32 {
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
fn integration_facts(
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

fn state_with_review_context(ctx: &Ctx, state: &ChangeState) -> Result<ChangeState> {
    let declarations = crate::declarations::for_change(&ctx.cwd, state)?;
    let mut with_ctx = state.clone();
    with_ctx.set_review_context(declarations.review_context);
    Ok(with_ctx)
}

fn targets_for_branch(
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

fn plan_merge_commit_trailers(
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

fn advise_role_trailers(report: &StatusReport, auto_trailers_active: bool) {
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
fn project_debt(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    debt: Option<&DebtDeclaration>,
    shape: integration::Shape,
) -> Result<(ChangeState, Option<integration::PlannedDebt>)> {
    let Some(debt) = debt else {
        return Ok((st.clone(), None));
    };
    if super::fork::fork_slug_for_branch(&ctx.cwd, &st.branch)?.is_some() {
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
    let plan = super::audit::plan_debt(ctx, store, st, &debt.reason, debt.kind, &debt.read)?;
    let mut projected = plan.projected(store, st)?;
    projected.target_branch = st.target_branch.clone();
    Ok((
        projected,
        Some(plan.planned_with_importance(debt.importance)),
    ))
}

/// A plan names no event for a debt still to be declared.
fn forget_planned_debt_event(plan: &mut IntegrationPlan, debt: Option<integration::PlannedDebt>) {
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
fn integrate_dry_run_json(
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
                    let preview = super::rewrite::preview_range_trailers(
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
                        super::rewrite::check_integrate_shared_safety(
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

fn print_planned_debt(debt: Option<&integration::PlannedDebt>) {
    for line in debt.map(|debt| debt.describe()).unwrap_or_default() {
        println!("dry-run: {line}");
    }
}

/// Report what `integrate` would do without merging, closing, or writing
/// anything: run the same readiness preflight, then simulate the merge with
/// the needs-rebase machinery. Exit code mirrors `check`: 0 when the merge
/// would proceed cleanly, otherwise the first blocker's code.
#[allow(clippy::too_many_arguments)]
fn integrate_dry_run(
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
            let preview = super::rewrite::preview_range_trailers(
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
                super::rewrite::check_integrate_shared_safety(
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

/// How a change is being closed, as the CLI expresses it. One struct rather
/// than eight positional arguments, because the outcomes are mutually
/// exclusive and a call site should show which one it chose.
pub struct CloseArgs {
    pub assert_integrated: Option<String>,
    pub patchset: Option<String>,
    pub into: Option<String>,
    pub target_before: Option<String>,
    pub correspondence: Option<std::path::PathBuf>,
    pub derive_correspondence: bool,
    pub abandoned: bool,
    pub superseded_by: Option<String>,
    pub external_reference: Option<String>,
    pub cleanup: bool,
}

pub fn close(ctx: &Ctx, reference: &str, args: CloseArgs) -> Result<()> {
    let CloseArgs {
        assert_integrated,
        patchset,
        into,
        target_before,
        correspondence,
        derive_correspondence,
        abandoned,
        superseded_by,
        external_reference,
        cleanup,
    } = args;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    // Graph before change, as every graph writer orders them: an asserted
    // integration reads the must-land-together frontier and must not race
    // a relation written beside it.
    let _graph = assert_integrated
        .is_some()
        .then(|| store.lock_graph())
        .transpose()?;
    let transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    if st.is_closed() {
        bail!("change {change_id} is already closed");
    }
    super::land::refuse_pending(&st)?;
    if assert_integrated.is_some() {
        super::land::refuse_alone(&st, &store.readable_states()?)?;
    }
    if patchset.is_some() && assert_integrated.is_none() {
        bail!("--patchset describes an asserted integration; pass --assert-integrated <REV>");
    }
    if into.is_some() && assert_integrated.is_none() {
        bail!("--into describes an asserted integration; pass --assert-integrated <REV>");
    }
    if target_before.is_some() && assert_integrated.is_none() {
        bail!("--target-before describes an asserted integration; pass --assert-integrated <REV>");
    }
    if correspondence.is_some() && assert_integrated.is_none() {
        bail!("--correspondence describes an asserted integration; pass --assert-integrated <REV>");
    }
    if derive_correspondence && assert_integrated.is_none() {
        bail!("--derive-correspondence describes an asserted integration; pass --assert-integrated <REV>");
    }
    if correspondence.is_some() && derive_correspondence {
        bail!("--correspondence and --derive-correspondence cannot be combined");
    }
    if let Some(reference) = external_reference.as_deref() {
        if reference.trim().is_empty() || reference.contains('\n') || reference.contains('\r') {
            bail!("--external-reference must be one nonempty line");
        }
        if assert_integrated.is_none() {
            bail!("--external-reference requires --assert-integrated");
        }
    }
    let is_asserted = assert_integrated.is_some();
    let (payload, integrated_rev, derived_summary) =
        match (assert_integrated, abandoned, superseded_by) {
            (Some(rev), false, None) => {
                let rev = gitio::fresh_read(|| gitio::rev_parse(&ctx.cwd, &rev))?;
                let patchset = match patchset {
                    Some(id) => st
                        .patchsets
                        .iter()
                        .find(|patchset| patchset.id == id)
                        .with_context(|| format!("{id} is not a patchset of {change_id}"))?,
                    None => st.latest_patchset().with_context(|| {
                        format!(
                            "no patchset recorded on {change_id}, so nothing says what was \
                         integrated; record one with `arc snapshot {change_id}` first"
                        )
                    })?,
                };
                if let Some(reference) = external_reference.as_deref() {
                    let external = st
                        .latest_external_verdict_for_revision(&patchset.head)
                        .filter(|external| {
                            external.verdict == crate::model::ExternalVerdict::Approved
                                && external.reference == reference
                        })
                        .with_context(|| {
                            format!(
                                "no external approval at {} has reference {reference:?}",
                                patchset.head
                            )
                        })?;
                    let _ = external;
                }
                let target = into.unwrap_or_else(|| st.target_branch.clone());
                if !gitio::branch_exists(&ctx.cwd, &target) {
                    bail!(
                    "{target} is not a branch in this repository; an assertion names where the \
                     work actually landed"
                );
                }
                // An assertion arc did not guard still has to be about this
                // change. Without these two checks it could name any commit at
                // all, and the ledger would record an integration that never
                // happened — worse than recording nothing, because it reads as
                // authoritative. A correspondence stands in for the ancestry
                // proof, and is checked once `target_before` is known.
                if external_reference.is_none()
                    && correspondence.is_none()
                    && !derive_correspondence
                    && !gitio::is_ancestor(&ctx.cwd, &patchset.head, &rev)?
                {
                    let worker_return_hint =
                        if crate::replica::integration_refusal(&store)?.is_some() {
                            format!(
                            "; on a paired worker whose change was signed and integrated on the \
                             authority, export the closed change from the authority (`arc replica bundle export \
                             {change_id} --output <bundle> [--git-bundle <objects.bundle>]`) and \
                             import it here (`arc replica bundle import <bundle> --publisher <authority> \
                             --received-sha256 <sha256>`)"
                        )
                        } else {
                            String::new()
                        };
                    bail!(
                        "{rev} does not contain {} ({}), so it is not an integration of this \
                         change; if it landed by rebase, cherry-pick, or squash, pass \
                         --target-before <REV> with --derive-correspondence (or --correspondence \
                         <FILE>){worker_return_hint}",
                        patchset.id,
                        &patchset.head[..patchset.head.len().min(8)]
                    );
                }
                if !gitio::is_ancestor(
                    &ctx.cwd,
                    &rev,
                    &gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target))?,
                )? {
                    bail!("{rev} is not on {target}; nothing there integrated this change");
                }
                // A merge's first parent is the prior target when the merge itself
                // integrated the change. A fast-forward onto a merge head instead
                // makes that parent part of the change. An explicit ancestor is
                // recorded as asserted; only an absent flag permits inference.
                let parents = gitio::commit_parents(&ctx.cwd, &rev)?;
                let target_before = match (target_before, parents.len()) {
                    (Some(named), _) => {
                        let base = gitio::fresh_read(|| gitio::rev_parse(&ctx.cwd, &named))?;
                        if !gitio::is_ancestor(&ctx.cwd, &base, &rev)? {
                            bail!("--target-before {named} ({base}) is not an ancestor of {rev}");
                        }
                        Some(base)
                    }
                    (None, 2..) => parents.into_iter().next(),
                    (None, _) => None,
                };
                let (correspondence, derived_summary) =
                    match (&correspondence, derive_correspondence, &target_before) {
                        (Some(path), false, Some(before)) => (
                            crate::correspondence::check(
                                &ctx.cwd,
                                path,
                                &crate::correspondence::Subject {
                                    change_id: &change_id,
                                    patchset_id: &patchset.id,
                                    base: &patchset.base,
                                    head: &patchset.head,
                                    target_before: before,
                                    revision: &rev,
                                },
                            )?,
                            None,
                        ),
                        (None, true, Some(before)) => {
                            let derived = crate::correspondence::derive(
                                &ctx.cwd,
                                &crate::correspondence::Subject {
                                    change_id: &change_id,
                                    patchset_id: &patchset.id,
                                    base: &patchset.base,
                                    head: &patchset.head,
                                    target_before: before,
                                    revision: &rev,
                                },
                            )?;
                            let count = derived.pairs.len();
                            (derived.pairs, Some((derived.mode, count)))
                        }
                        (Some(_), _, None) => bail!("--correspondence needs --target-before"),
                        (None, true, None) => {
                            bail!("--derive-correspondence needs --target-before")
                        }
                        (Some(_), true, _) => unreachable!("checked above"),
                        (None, false, _) => (Vec::new(), None),
                    };
                (
                    Payload::IntegrationAsserted {
                        integrated_commit: rev.clone(),
                        source_patchset_id: patchset.id.clone(),
                        source_head: patchset.head.clone(),
                        target_branch: target,
                        target_before,
                        external_reference: external_reference.clone(),
                        correspondence,
                    },
                    Some(rev),
                    derived_summary,
                )
            }
            (None, true, None) => (
                Payload::ChangeClosed {
                    outcome: Closure::Abandoned,
                    integrated_commit: None,
                    superseded_by: None,
                },
                None,
                None,
            ),
            (None, _, Some(other)) => {
                let other_id = store.resolve_change(&other)?;
                (
                    Payload::ChangeClosed {
                        outcome: Closure::Superseded,
                        integrated_commit: None,
                        superseded_by: Some(other_id),
                    },
                    None,
                    None,
                )
            }
            _ => bail!(
            "provide --assert-integrated <rev>, --abandoned, or --superseded/--superseded-by <change>"
        ),
        };
    let mut ev = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut ev)?;
    drop(transition);
    println!("closed: {change_id}");
    if let Some((mode, count)) = derived_summary {
        println!(
            "correspondence: {} ({count} pair{})",
            mode.as_str(),
            if count == 1 { "" } else { "s" }
        );
    }
    println!("event: {}", ev.event_id);
    if let Err(error) = release_retention_refs(ctx, &change_id, integrated_rev.as_deref()) {
        eprintln!(
            "warning: closure recorded; retention cleanup failed: {error:#}. Remaining refs under {}, {} and {} stay pinned",
            gitio::retention_prefix(&change_id),
            gitio::tree_retention_prefix(&change_id),
            gitio::retained_prefix(&change_id),
        );
    }
    crate::journal::auto_log(ctx, &st.slug, &format!("closed change {change_id}"));
    advise_plan_promotions(&store, &st);
    crate::host::t3::emit_settle_cues(&[&st], false);
    super::slots::release_change_slot(ctx, &store, &st, None, None);
    if cleanup {
        let style = crate::style::resolved_style(
            &ctx.cwd,
            &st.target_branch,
            crate::style::StyleFlags::default(),
        )
        .map(|resolved| CleanupStyle::from(&resolved))
        .unwrap_or(CleanupStyle {
            enabled: true,
            discard: crate::style::Discard::Artifacts,
            disposable: Vec::new(),
        });
        match gitio::primary_worktree(&ctx.cwd) {
            Ok(target) => {
                let result = if is_asserted {
                    cleanup::cleanup_integrated_change(ctx, &st, &target, &ctx.cwd, &style)
                } else {
                    cleanup::cleanup_abandoned_change(ctx, &st, &target, &ctx.cwd, &style)
                };
                if let Err(error) = result {
                    eprintln!(
                        "warning: closure recorded; cleanup for branch {} failed: {error:#}",
                        st.branch
                    );
                    println!("kept branch {}: cleanup could not complete", st.branch);
                }
            }
            Err(error) => {
                eprintln!(
                    "warning: closure recorded; cleanup skipped (cannot locate primary worktree): {error:#}"
                );
            }
        }
    }
    Ok(())
}

/// Name the `journal conclusion` and `journal consume` commands when closing
/// a change left any linked plan (`journal_ref` or latest brief `plan_ref`)
/// with no open promotion. Best-effort: the closure it describes is already
/// recorded, so a join that cannot be read is a warning rather than a failed
/// close.
pub(super) fn advise_plan_promotions(store: &Store, st: &crate::state::ChangeState) {
    advise_plan_promotions_for(store, std::slice::from_ref(st));
}

pub(super) fn advise_plan_promotions_for(store: &Store, states: &[crate::state::ChangeState]) {
    let mut plans = Vec::new();
    for st in states {
        for plan in [
            st.journal_ref.as_deref(),
            st.latest_brief()
                .and_then(|brief| brief.plan_ref.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            if !plans.contains(&plan) {
                plans.push(plan);
            }
        }
    }
    for plan in plans {
        match crate::journal::last_promotion_closed(store, plan) {
            Ok(true) => {
                let topic = crate::journal::parse_artifact_name(plan)
                    .map(|(_, topic, _)| topic)
                    .unwrap_or_else(|| "<topic>".to_string());
                eprintln!(
                    "advice: every promotion of {plan} has closed; record a conclusion with \
                     `arc journal conclusion {topic}` and consume it with \
                     `arc journal consume {plan} --outcome done`"
                );
            }
            Ok(false) => {}
            Err(error) => eprintln!("warning: could not check promotions of {plan}: {error:#}"),
        }
    }
}

fn check(
    ctx: &Ctx,
    reference: &str,
    explain: bool,
    json: bool,
    shape: Option<integration::Shape>,
) -> Result<i32> {
    let changelog_none = super::advisory_changelog_none(&ctx.cwd);
    let store = ctx.store()?;
    let (change_id, st) = ctx.load_state(&store, reference)?;
    let shape =
        if st.is_closed() || crate::declarations::for_change(&ctx.cwd, &st)?.target_unreadable {
            shape.unwrap_or_default()
        } else {
            crate::style::resolved_style(
                &ctx.cwd,
                &st.target_branch,
                crate::style::StyleFlags {
                    shape,
                    ..Default::default()
                },
            )?
            .shape()
        };
    let mut report = ctx.report_for_integration(&store, &st, &st.target_branch, shape)?;
    let code = status::check_exit_code(&report);
    super::doctor::advise_unclassified_additions(ctx, &st, &mut report);
    let states = store.readable_states()?;
    let debts = super::messaging::collect_debts(ctx, &states)?;
    report.advisories.extend(debts.advisories_for(ctx, &st));
    // Capacity information for the review action: shown when review is the
    // current action or one of the offered options, so an ordinary change
    // routed debt-first still sees what a review would cost, and a change
    // whose approval is satisfied names no queue at all.
    let review_is_live =
        report.next_action == "request_review" || report.review_options.contains(&"request_review");
    let review_queue = if review_is_live {
        Some(super::messaging::collect_review_queue(&store, &states)?)
    } else {
        None
    };
    let partial_coverage = st
        .debt
        .as_ref()
        .map(|debt| debt.partial_coverage.as_slice())
        .unwrap_or_default();
    if json {
        if let Some(queue) = &review_queue {
            if !queue.is_empty() {
                report.advisories.push(crate::status::Advisory {
                    code: "review-queue",
                    detail: queue.detail(),
                });
            }
        }
        let output = CheckOutput {
            review_rounds: report.review_rounds,
            final_round_max_lines: report.final_round_max_lines,
            reviewed_with_findings: report.reviewed_with_findings.as_ref(),
            replayed_approval: report.replayed_approval.as_ref(),
            gates: &report.gates,
            budget_errors: &report.budget_errors,
            gate_declaration_errors: &report.gate_declaration_errors,
            budget_raises: &report.budget_raises,
            budget_rules: &report.budget_rules,
            review_context: report.review_context.as_ref(),
            schema: "arc-check/4",
            verdict_assessments: &report.verdict_assessments,
            selected_authorizing_event: report
                .verdict_assessments
                .iter()
                .find(|verdict| verdict.selected_authorizing_event)
                .map(|verdict| verdict.event_id.as_str()),
            change_id: &change_id,
            head_tree: report.head_tree.as_deref(),
            merged_tree: report.merged_tree.as_deref(),
            ready: report.integrate_ready(),
            exit_code: code,
            blockers: report
                .blockers()
                .iter()
                .map(|blocker| CheckBlocker {
                    blocker: blocker.as_str(),
                    exit_code: blocker.exit_code(),
                })
                .collect(),
            danger: &report.danger,
            siblings: report.siblings.as_ref(),
            unproved_items: &report.unproved_items,
            proof_check_error: report.proof_check_error.as_deref(),
            advisories: &report.advisories,
            changelog_none: changelog_none.as_deref(),
            bypassed: report
                .gates
                .iter()
                .filter_map(|gate| Some((gate.name.as_str(), gate.bypass.as_ref()?)))
                .collect(),
            debt_partial_coverage: partial_coverage,
            debt_importance: report.debt.as_ref().map(|debt| &debt.importance),
        };
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(code);
    }
    if explain {
        print!("{}", render::check_explanation(&st, &report));
    } else if report.integrate_ready() {
        // A profile with no declared gate is ready, but "all integration
        // gates pass" would claim an evaluation nobody performed.
        if report.gates.is_empty() {
            println!(
                "ready: no gates declared for profile {}; nothing was evaluated",
                report.profile
            );
        } else {
            println!("ready: all integration gates pass");
        }
    } else {
        print!("{}", render::blocker_explanation(&st, &report));
    }
    if !explain {
        if report.danger.range_note().is_some() {
            println!(
                "danger: {} ({})",
                if report.danger.dangerous {
                    "dangerous"
                } else {
                    "not dangerous"
                },
                report.danger.explain()
            );
        }
        for gate in report
            .gates
            .iter()
            .filter(|gate| gate.base_pass.is_some() || gate.timing.concurrent_batch.is_some())
        {
            println!("gate {}: {}", gate.name, render::gate_line(gate));
        }
    }
    crate::render::verdict_assessments(&report.verdict_assessments);
    if let Some(queue) = &review_queue {
        queue.render();
    }
    render_changelog_none(changelog_none.as_deref());
    render::advisories(&report);
    if let Some(debt) = &report.debt {
        println!(
            "debt importance: {}",
            debt.importance.label(Some(&debt.event_id))
        );
    }
    for read in partial_coverage {
        println!("debt: {}", read.label());
    }
    Ok(code)
}

fn check_tagged(ctx: &Ctx, tags: Vec<String>, shape: Option<integration::Shape>) -> Result<i32> {
    let changelog_none = super::advisory_changelog_none(&ctx.cwd);
    let store = ctx.store()?;
    let states = store.readable_states()?;
    let selected = states
        .values()
        .filter(|state| tags.iter().all(|tag| state.tags.contains(tag)))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        bail!("no changes match tags {}", tags.join(", "));
    }
    render_changelog_none(changelog_none.as_deref());
    let mut aggregate = 0;
    for state in selected {
        if state.is_closed() {
            println!("{}: {}", state.change_id, change_status(state));
            continue;
        }
        let shape = if state.is_closed()
            || crate::declarations::for_change(&ctx.cwd, state)?.target_unreadable
        {
            shape.unwrap_or_default()
        } else {
            crate::style::resolved_style(
                &ctx.cwd,
                &state.target_branch,
                crate::style::StyleFlags {
                    shape,
                    ..Default::default()
                },
            )?
            .shape()
        };
        let mut report = ctx.report_for_integration(&store, state, &state.target_branch, shape)?;
        let code = status::check_exit_code(&report);
        super::doctor::advise_unclassified_additions(ctx, state, &mut report);
        println!(
            "{}: {}",
            state.change_id,
            if code == 0 { "ready" } else { "blocked" }
        );
        if code != 0 {
            print!("{}", render::blocker_explanation(state, &report));
            if aggregate == 0 {
                aggregate = code;
            }
        }
        // A tagged preflight is what a lead reads before `integrate --tag`.
        // Reporting a member ready while withholding that nobody but the
        // brief's author approved it hides the advisory exactly where it was
        // going to be acted on.
        render::advisories(&report);
    }
    Ok(aggregate)
}

fn render_changelog_none(reason: Option<&str>) {
    if let Some(reason) = reason {
        println!(".arc/changelog.toml: none = {reason:?}");
    }
}

/// Drop a change's retention refs only for heads proven reachable from
/// the integration commit. Everything else stays pinned: abandoned or
/// externally rewritten (squash/rebase) work must never become
/// GC-collectable through arc. Unpinning by hand remains possible with
/// `git update-ref -d refs/arc/keep/<change>/<patchset>`.
///
/// The commits held under `refs/arc/retained/<change>/` follow the same rule.
/// The ledger goes on citing them after the change closes, and the commit a
/// rewrite replaced is on no branch, so it is almost never one the
/// integration reaches; where one is, history holds it and the ref is
/// redundant.
pub(super) fn release_retention_refs(
    ctx: &Ctx,
    change_id: &str,
    integrated: Option<&str>,
) -> Result<()> {
    for (prefix, what) in [
        (gitio::retention_prefix(change_id), "head"),
        (gitio::retained_prefix(change_id), "commit"),
    ] {
        for (name, oid) in gitio::list_refs(&ctx.cwd, &prefix)? {
            let reachable = match integrated {
                Some(rev) => gitio::is_ancestor(&ctx.cwd, &oid, rev)?,
                None => false,
            };
            if reachable {
                gitio::delete_ref(&ctx.cwd, &name)?;
            } else {
                println!("kept {name}: {what} {oid} is not reachable from the integrated commit");
            }
        }
    }
    // A tree pinned by verification is evidence about a change that is now
    // closed. Keeping every one forever would grow a ref per verification run
    // without bound; what survives is the same thing that survives for heads —
    // whatever is not already reachable from what shipped. One object walk
    // answers for every pin, and only when there is a pin to answer for.
    let tree_refs = gitio::list_refs(&ctx.cwd, &gitio::tree_retention_prefix(change_id))?;
    if !tree_refs.is_empty() {
        let reachable = match integrated {
            Some(rev) => gitio::reachable_objects(&ctx.cwd, rev)?,
            None => Default::default(),
        };
        for (name, oid) in tree_refs {
            if reachable.contains(&oid) {
                gitio::delete_ref(&ctx.cwd, &name)?;
            }
        }
    }
    Ok(())
}

struct DeclaredCheck {
    timings: Option<String>,
    profiled_gate: Option<gates::Gate>,
    declaration: Option<String>,
    adopt_budget_format: bool,
    budget: Option<crate::gate_budget::Declared>,
    command: String,
    timeout: Option<u64>,
    environment: Option<String>,
    exclusive: Option<crate::exclusive::Request>,
    env: crate::gate_trailers::GateCommandEnv,
}

/// The execution contract a `--gate` or `--command` selection names.
fn declared_check(
    ctx: &Ctx,
    st: &state::ChangeState,
    gate: Option<&str>,
    command: Option<String>,
) -> Result<DeclaredCheck> {
    match (gate, command) {
        (Some(name), None) => {
            let gates = ctx.declarations(st)?.gates;
            let declared = match gates.gates.get(name) {
                Some(declared) => declared,
                // A gate and a probe are different objects run by adjacent
                // flags. When the miss is a probe the brief already declares,
                // the error knows the right flag and should say it.
                None if brief_declares_probe(st, name) => bail!(
                    "gate {name:?} not declared in .arc/gates.toml; the current brief declares \
                     acceptance probe {name:?} — run `arc verify --probe {name}`"
                ),
                None => bail!("gate {name:?} not declared in .arc/gates.toml"),
            };
            gates.ensure_runnable(Some(&[name]))?;
            Ok(DeclaredCheck {
                timings: declared.timings.clone(),
                profiled_gate: declared.coverage.base_passes.then(|| declared.clone()),
                declaration: gates::coverage_identity(declared),
                adopt_budget_format: gates.has_budgets(),
                budget: Some(declared.declared_budget()),
                command: declared.command.clone(),
                timeout: declared.timeout,
                environment: declared.environment.clone(),
                exclusive: crate::exclusive::Request::for_gate(declared),
                env: crate::gate_trailers::GateCommandEnv::for_gate(declared),
            })
        }
        (None, Some(command)) => Ok(DeclaredCheck {
            timings: None,
            profiled_gate: None,
            declaration: None,
            adopt_budget_format: false,
            budget: None,
            command,
            timeout: None,
            environment: None,
            exclusive: None,
            env: Default::default(),
        }),
        (Some(_), Some(_)) => bail!("--gate and --command are mutually exclusive"),
        (None, None) => bail!("{}", missing_selector(ctx, st)),
    }
}

/// An attested run happened where arc cannot observe an environment, so the
/// caller states the identity. A declaration with no probe has nothing for an
/// identity to be compared against, so one is refused rather than kept as
/// unreferenced metadata.
fn attested_environment(
    gate: Option<&str>,
    declares_probe: bool,
    environment: Option<String>,
) -> Result<Option<String>> {
    if declares_probe {
        return environment.map(Some).with_context(|| {
            format!(
                "--attest for gate {:?} requires --environment <IDENTITY>: the gate declares an \
                 environment probe",
                gate.unwrap_or_default()
            )
        });
    }
    if environment.is_some() {
        bail!("--environment applies only to a gate whose declaration has an environment probe");
    }
    Ok(None)
}

/// Gate evidence is open-only, so an attestation reaching an integrated
/// change is refused with the receipt form that does fit it.
fn refuse_late_attestation(st: &state::ChangeState, attest: bool) -> Result<()> {
    let integrated = st
        .closure
        .as_ref()
        .is_some_and(|closure| closure.outcome == Closure::Integrated);
    if attest && integrated {
        bail!(
            "change {} is integrated, and gate evidence is open-only; record a check observed \
             after integration with `arc verify {} --attest --after-integration ...`",
            st.change_id,
            st.slug
        );
    }
    Ok(())
}

/// What the caller reports about a check run against an integrated change.
struct Receipt {
    gate: Option<String>,
    command: Option<String>,
    result: VerifyResult,
    tested_revision: String,
    execution_host: String,
    runner: String,
    environment: Option<String>,
    note: Option<String>,
}

/// Retain a check observed after integration as a receipt for the content
/// that shipped.
///
/// A receipt is bound to the tested revision and its tree, and that tree must
/// be the integrated commit's: a receipt for other content would sit on this
/// change reading as verification of what it shipped. It is a separate event
/// from gate evidence, so it changes no authorization basis, discharges no
/// debt, and satisfies no gate.
fn verify_after_integration(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    st: &state::ChangeState,
    receipt: Receipt,
) -> Result<i32> {
    let integrated_commit = shipped_commit(st)?;
    let DeclaredCheck {
        command,
        timeout: timeout_seconds,
        environment: declared_environment,
        ..
    } = declared_check(ctx, st, receipt.gate.as_deref(), receipt.command)?;
    let environment = attested_environment(
        receipt.gate.as_deref(),
        declared_environment.is_some(),
        receipt.environment,
    )?;
    let integrated_tree = gitio::commit_tree(&ctx.cwd, &integrated_commit).with_context(|| {
        format!(
            "integrated commit {integrated_commit} does not resolve in this repository, so the \
             tested tree cannot be compared with what shipped"
        )
    })?;
    let tree = gitio::commit_tree(&ctx.cwd, &receipt.tested_revision)?;
    if tree != integrated_tree {
        bail!(
            "tested revision {} has tree {tree}, but integrated commit {integrated_commit} has \
             tree {integrated_tree}; a receipt after integration verifies only the content that \
             shipped, so test {integrated_commit} or a revision with its tree",
            receipt.tested_revision
        );
    }
    let _transition = store.lock_transition(change_id)?;
    let st = store.state(change_id)?;
    if shipped_commit(&st)? != integrated_commit {
        bail!("change {change_id} changed while the receipt was prepared; run it again");
    }
    // The receipt names the commit the integration recorded, which no
    // withdrawal can strand; views follow it forward like every revision.
    let recorded = state::reduce_with_repository(
        &store.load_events_with_landings(change_id)?,
        &store.rewrites()?,
        &store.repository_events()?,
    )?;
    let payload = Payload::PostIntegrationVerificationRecorded {
        gate: receipt.gate.clone(),
        command,
        revision: receipt.tested_revision.clone(),
        tree,
        integrated_commit: shipped_commit(&recorded)?,
        result: receipt.result,
        timeout_seconds,
        hostname: receipt.execution_host,
        runner: receipt.runner,
        environment: environment.map(|identity| EnvironmentEvidence {
            identity,
            producing_store: store.repository_id.clone(),
        }),
        note: receipt.note,
    };
    ensure_append_allowed(&st, &payload)?;
    let mut event = ctx.event(store, change_id, payload)?;
    store.append_local_event(&mut event)?;
    if let Some(gate) = &receipt.gate {
        println!("gate: {gate}");
    }
    println!(
        "verification after integration: {:?} (attested) at {} for integrated commit {}",
        receipt.result, receipt.tested_revision, integrated_commit
    );
    println!("event: {}", event.event_id);
    Ok(if receipt.result == VerifyResult::Pass {
        0
    } else {
        1
    })
}

/// The commit an integrated change shipped, or why a receipt has nothing to
/// bind to.
fn shipped_commit(st: &state::ChangeState) -> Result<String> {
    let Some(closure) = &st.closure else {
        bail!(
            "change {} is open; --after-integration records a check observed after the change \
             integrated. Record evidence for an open change with the ordinary attestation: \
             `arc verify {} --attest --result <pass|fail> --tested-revision <rev> \
             --execution-host <host> --runner <runner> --gate <name>`",
            st.change_id,
            st.slug
        );
    };
    if closure.outcome != Closure::Integrated {
        let outcome = match closure.outcome {
            Closure::Abandoned => "abandoned",
            _ => "superseded",
        };
        bail!(
            "change {} is {outcome}; only an integrated change shipped content a receipt can \
             verify",
            st.change_id
        );
    }
    closure.integrated_commit.clone().with_context(|| {
        format!(
            "change {} recorded no integrated commit, so nothing binds a receipt to what shipped",
            st.change_id
        )
    })
}

#[cfg(test)]
mod verification_pin_tests {
    use super::*;
    use crate::store::{fail_directory_sync, LocalEvent};

    /// A visible event survives a directory sync error with both objects
    /// pinned. Unwritten siblings in the batch relinquish only their own refs.
    #[test]
    fn uncertain_publication_keeps_its_pins_without_leaking_the_rest_of_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        gitio::git(cwd, &["init", "-q", "-b", "master"]).unwrap();
        gitio::git(
            cwd,
            &[
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-m",
                "test: fixture",
            ],
        )
        .unwrap();
        let head = gitio::head(cwd).unwrap();
        let tree = gitio::commit_tree(cwd, &head).unwrap();
        let store = Store::for_tests(&cwd.join("store"));
        let mut batch = ["first", "second"].map(|command| {
            let value = serde_json::json!({
                "schema_version": 1, "event_id": "", "repository_id": "repo",
                "change_id": "change", "actor": "tester", "created_at": chrono::Utc::now(),
                "event_type": "verification-recorded", "revision": head, "command": command,
                "result": "pass", "hostname": "fixture", "tested_tree": tree, "target_revision": head
            });
            let mut record = VerificationRecord {
                event: LocalEvent::draft(serde_json::from_value(value).unwrap()),
                pins: Vec::new(),
                budget_marker: String::new(),
                publication: VerificationPublication::Pending,
            };
            record.prepare(cwd);
            assert_eq!(record.pins.len(), 2);
            record
        });
        fail_directory_sync(true);
        let appended = batch[0].append(&store);
        fail_directory_sync(false);
        let error = format!("{:#}", appended.unwrap_err());
        assert!(error.contains("visible-unconfirmed"), "{error}");
        assert!(store.event_is_published(&batch[0].event).unwrap());
        finish_verification_pins(cwd, &store, "change", &batch);
        let refs = gitio::list_refs(cwd, &gitio::tree_retention_prefix("change")).unwrap();
        assert_eq!(refs.len(), 2);
        for pin in &batch[0].pins {
            assert!(refs.contains(&(pin.name.clone(), pin.oid.clone())));
        }
    }
}

#[cfg(test)]
mod pipe_deadline_tests {
    use super::*;

    // The unit-test executable has no holder entry point. These tests exercise
    // process-group cleanup; CLI tests exercise the command holder and receipts.
    fn run_gate(
        cmd: &str,
        cwd: &Path,
        timeout_seconds: Option<u64>,
        output_root: &Path,
        producing_store: &str,
    ) -> Result<GateRun> {
        let _confinement = crate::confinement::Scope::new(&None);
        run_gate_in_shell(
            crate::slots::shell(cwd)?,
            0,
            None,
            cmd,
            cwd,
            timeout_seconds.map(Duration::from_secs),
            None,
            None,
            &crate::gate_trailers::GateCommandEnv::default(),
            || crate::verification_output::Capture::new(output_root, producing_store),
        )
    }

    #[test]
    fn escaped_gate_descendant_cannot_extend_pipe_cleanup() {
        use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
        let cwd = tempfile::tempdir().unwrap();
        let pid_file = cwd.path().join("descendant.pid");
        let started = Instant::now();
        let run = run_gate(
            &format!("setsid sh -c 'echo $$ > descendant.pid; sleep {OUTLIVING_SECS}' & exit 0"),
            cwd.path(),
            Some(1),
            cwd.path(),
            "fixture",
        )
        .unwrap();
        let elapsed = started.elapsed();
        // Terminate the fixture-owned escaped group before asserting the bound.
        if let Ok(pid) = std::fs::read_to_string(&pid_file) {
            crate::process_group::kill_process_group(pid.trim().parse().unwrap()).unwrap();
        }
        assert!(elapsed < HANG_BOUND);
        assert!(run.status.success());
        assert!(run.timed_out);
        assert!(run.output_artifact.is_none());
    }

    /// A gate that passes must not leave a descendant running: arc stops the
    /// whole group it started before it returns the result. Rejects returning
    /// as soon as the shell exits and its pipe closes while a redirected
    /// background process lives on.
    #[test]
    fn a_passing_gate_leaves_no_descendant_running() {
        use crate::process_group::test_support::{ends_within, kill, read_pid, HANG_BOUND};
        let cwd = tempfile::tempdir().unwrap();
        let run = run_gate(
            &format!(
                "sleep {} >/dev/null 2>&1 & echo $! > descendant.pid",
                crate::process_group::test_support::OUTLIVING_SECS
            ),
            cwd.path(),
            Some(HANG_BOUND.as_secs()),
            cwd.path(),
            "fixture",
        )
        .unwrap();
        let descendant = read_pid(cwd.path(), "descendant.pid");
        let ended = ends_within(descendant, HANG_BOUND);
        if !ended {
            kill(descendant);
        }
        assert!(run.status.success());
        assert!(!run.timed_out);
        assert!(ended, "gate descendant {descendant} outlived the gate");
    }

    /// The gate's group ID stays reserved by its unreaped leader until arc
    /// has signalled the group. Rejects reaping the leader as soon as it
    /// exits: with the group's only other member escaped into its own
    /// session, the reaped ID is free for reuse, and a later kill of the
    /// group would reach whatever process group next takes that number.
    #[test]
    fn the_gate_leader_stays_reserved_until_its_group_is_stopped() {
        use crate::process_group::test_support::{leader_script, LeaderObservation, HANG_BOUND};
        let cwd = tempfile::tempdir().unwrap();
        let path = cwd.path().to_owned();
        let gate = thread::spawn(move || {
            run_gate(
                &leader_script(),
                &path,
                Some(HANG_BOUND.as_secs()),
                &path,
                "fixture",
            )
        });
        let observation = LeaderObservation::new(cwd.path());
        let reserved = observation.reserved_after_exit();
        observation.kill_escaped();
        let run = gate.join().unwrap().unwrap();
        assert!(
            reserved,
            "gate leader was reaped while its group could still be signalled"
        );
        assert!(run.status.success());
        assert!(!run.timed_out);
    }

    #[test]
    fn parallel_scratch_head_lock_excludes_branch_switch_and_drop_respects_lock_and_branches() {
        use std::os::fd::AsRawFd;

        for use_relative in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let repo = temp.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let run_git = |cwd: &Path, args: &[&str]| {
                let output = gitio::git_command()
                    .args(args)
                    .current_dir(cwd)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "git {:?} failed: {}",
                    args,
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            run_git(&repo, &["init", "-q"]);
            run_git(&repo, &["config", "user.email", "test@example.invalid"]);
            run_git(&repo, &["config", "user.name", "Tester"]);
            if use_relative {
                run_git(&repo, &["config", "worktree.useRelativePaths", "true"]);
            }
            std::fs::write(repo.join("file.txt"), "hello\n").unwrap();
            run_git(&repo, &["add", "file.txt"]);
            run_git(&repo, &["commit", "-qm", "init"]);
            let revision = gitio::head(&repo).unwrap();
            let common_dir = std::fs::canonicalize(gitio::common_dir(&repo).unwrap()).unwrap();

            // Helper creating an owned ParallelScratchWorktree directly.
            let make_scratch = |name: &str| {
                let wt = normalize_scratch_path(&temp.path().join(name));
                let wt_str = wt.display().to_string();
                run_git(
                    &repo,
                    &[
                        "worktree",
                        "add",
                        "--detach",
                        "--no-checkout",
                        &wt_str,
                        &revision,
                    ],
                );
                let dir_fd = open_dir_nofollow(&wt).unwrap();
                let (dev, ino) = fstat_fd(dir_fd.as_raw_fd()).unwrap();
                let admin = resolve_admin_from_dir_fd(dir_fd.as_raw_fd(), &wt).unwrap();
                let token = ulid::Ulid::new().to_string();
                write_file_atomic_exclusive_in_dir(
                    &admin,
                    PARALLEL_SCRATCH_OWNER_FILE,
                    parallel_scratch_owner_marker(&common_dir, &wt, &token).as_bytes(),
                )
                .unwrap();
                let raw_fd = dir_fd.as_raw_fd();
                let lock =
                    try_acquire_parallel_slot_lock(&temp.path().join(format!("{name}.lock")))
                        .unwrap()
                        .unwrap();
                let scratch = ParallelScratchWorktree {
                    common_dir: common_dir.clone(),
                    path: wt.clone(),
                    storage_key: wt.clone(),
                    ownership: ParallelScratchOwnership::OwnedWorktree {
                        admin: admin.clone(),
                        dir_fd,
                        dev,
                        ino,
                        token,
                    },
                    _lock: lock,
                };
                run_interruptible_git_at_fd(raw_fd, &["checkout", "HEAD"]).unwrap();
                scratch.verify_live_ownership(Some(&revision)).unwrap();
                (scratch, wt, admin)
            };

            // 1. Holding `<admin>/HEAD.lock` prevents `git switch -c` from
            // repurposing the detached scratch onto a branch.
            {
                let (scratch, wt, admin) = make_scratch("wt-lock-excludes");
                let admin_fd = open_dir_nofollow(&admin).unwrap();
                let lock = acquire_admin_head_lock(admin_fd.as_raw_fd()).unwrap();
                let switch = gitio::git_command()
                    .args(["switch", "-c", "raced-branch"])
                    .current_dir(&wt)
                    .output()
                    .unwrap();
                assert!(
                    !switch.status.success(),
                    "git switch -c unexpectedly succeeded while HEAD.lock was held"
                );
                assert!(is_detached_oid(
                    &std::fs::read_to_string(admin.join("HEAD")).unwrap()
                ));
                drop(lock);
                assert!(!admin.join("HEAD.lock").exists());
                drop(admin_fd);
                drop(scratch);
                assert!(!wt.exists(), "normal owned scratch was not cleaned up");
                assert!(!admin.exists(), "normal owned admin dir was not cleaned up");
            }

            // 2. If `<admin>/HEAD.lock` is already held externally, Drop
            // refuses cleanup and leaves the worktree and sentinel intact.
            {
                let (scratch, wt, admin) = make_scratch("wt-busy-lock");
                std::fs::write(wt.join("sentinel.txt"), "keep-locked\n").unwrap();
                std::fs::write(admin.join("HEAD.lock"), "external-git\n").unwrap();
                drop(scratch);
                assert_eq!(
                    std::fs::read_to_string(wt.join("sentinel.txt")).unwrap(),
                    "keep-locked\n"
                );
                assert!(admin.exists());
                std::fs::remove_file(admin.join("HEAD.lock")).unwrap();
                run_git(
                    &repo,
                    &["worktree", "remove", "--force", wt.to_str().unwrap()],
                );
            }

            // 3. If the checkout was switched onto a branch before Drop, Drop
            // acquires HEAD.lock, sees `ref:`, releases HEAD.lock without
            // leaking it, and preserves the branch checkout and sentinel.
            {
                let (scratch, wt, admin) = make_scratch("wt-switched-branch");
                run_git(&wt, &["switch", "-c", "kept-branch"]);
                std::fs::write(wt.join("sentinel.txt"), "keep-branch\n").unwrap();
                drop(scratch);
                assert!(
                    !admin.join("HEAD.lock").exists(),
                    "Drop leaked HEAD.lock after refusing branch cleanup"
                );
                assert_eq!(
                    std::fs::read_to_string(wt.join("sentinel.txt")).unwrap(),
                    "keep-branch\n"
                );
                assert!(std::fs::read_to_string(admin.join("HEAD"))
                    .unwrap()
                    .starts_with("ref: refs/heads/kept-branch"));
                run_git(
                    &repo,
                    &["worktree", "remove", "--force", wt.to_str().unwrap()],
                );
            }
        }
    }

    #[test]
    fn baseline_inconclusive_classifier_handles_runners_overlays_and_custom_probes() {
        // Custom shell probes without runner markers are never misclassified.
        assert_eq!(
            classify_baseline_inconclusive("", VerifyResult::Fail, false),
            None
        );
        assert_eq!(
            classify_baseline_inconclusive(
                "expected file feature.txt to exist\n",
                VerifyResult::Fail,
                false
            ),
            None
        );
        assert_eq!(
            classify_baseline_inconclusive("expected 42, got 0\n", VerifyResult::Fail, true),
            None
        );

        // Zero-test outcomes across runners (with or without ANSI codes).
        for sample in [
                "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out\n",
                "\x1b[1mrunning 0 tests\x1b[0m\n",
                "error: no test target named `new_test`\n",
                "collected 0 items\nno tests ran in 0.01s\n",
                "collected 8 items / 8 deselected / 0 selected\nno tests ran in 0.02s\n",
                "?   \tgithub.com/org/pkg\t[no test files]\n",
                "testing: warning: no tests to run\nPASS\n",
                "No tests found, exiting with code 1\n",
                "Summary [0.01s] 0 tests run: 0 passed, 0 skipped\n",
                "matched no tests\n",
            ] {
                assert_eq!(
                    classify_baseline_inconclusive(sample, VerifyResult::Fail, false),
                    Some("zero-tests"),
                    "sample failed to classify as zero-tests: {sample:?}"
                );
                assert_eq!(
                    classify_baseline_inconclusive(sample, VerifyResult::Pass, false),
                    Some("zero-tests"),
                    "passing zero-test sample failed to classify as zero-tests: {sample:?}"
                );
            }

        // Multi-target cargo test with 0 tests in lib and 1 genuine failing test in integration
        // binary must NOT false-positive as zero-tests.
        let multi_target_fail = "\
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out

running 1 test
test new_regression ... FAILED

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";
        assert_eq!(
            classify_baseline_inconclusive(multi_target_fail, VerifyResult::Fail, true),
            None
        );

        // Compile/import failures under active overlay classify as base-compile-error.
        for sample in [
                "\x1b[31merror[E0425]\x1b[0m: cannot find function `new_api`\nerror: could not compile `demo` (test \"new_test\")\n",
                "ERROR collecting tests/test_new.py\nImportError: cannot import name 'new_api'\nno tests ran in 0.05s\n",
                "ModuleNotFoundError: No module named 'new_mod'\n",
                "src/new.test.ts(4,10): error TS2305: Module has no exported member 'newApi'.\n",
                "Cannot find module './new_api'\n",
                "# pkg [pkg.test]\n./new_test.go:12:5: undefined: NewApi\nFAIL\tpkg [build failed]\n",
            ] {
                assert_eq!(
                    classify_baseline_inconclusive(sample, VerifyResult::Fail, true),
                    Some("base-compile-error"),
                    "overlaid compile error failed to classify: {sample:?}"
                );
            }

        // Compile markers without overlay do NOT classify as base-compile-error.
        assert_eq!(
            classify_baseline_inconclusive(
                "error[E0425]: cannot find value\nerror: could not compile `demo`\n",
                VerifyResult::Fail,
                false
            ),
            None
        );

        // Overlaid test that actually runs and fails an assertion mentioning an error code
        // counts as genuine Fail, not base-compile-error.
        let assertion_mentions_error = "\
running 1 test
test checks_error_code ... FAILED
assertion failed: output did not contain error[E0425]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";
        assert_eq!(
            classify_baseline_inconclusive(assertion_mentions_error, VerifyResult::Fail, true),
            None
        );
    }

    #[test]
    fn worktree_tree_at_fd_respects_tracked_only_and_preserves_index_and_sentinels() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;

        struct RestorePerm(PathBuf);
        impl Drop for RestorePerm {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let bare = temp.path().join("bare.git");
        let seed = temp.path().join("seed-home");
        std::fs::create_dir_all(seed.join(".config/codex")).unwrap();
        let run_git = |args: &[&str]| {
            let out = gitio::git_command().args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let bare_str = bare.to_str().unwrap();
        let seed_str = seed.to_str().unwrap();
        run_git(&["init", "--bare", "-q", bare_str]);
        run_git(&["--git-dir", bare_str, "config", "user.name", "Tester"]);
        run_git(&[
            "--git-dir",
            bare_str,
            "config",
            "user.email",
            "tester@example.dev",
        ]);
        run_git(&[
            "--git-dir",
            bare_str,
            "config",
            "status.showUntrackedFiles",
            "no",
        ]);
        std::fs::write(seed.join(".config/codex/config.toml"), "theme = \"dark\"\n").unwrap();
        std::fs::write(seed.join(".bashrc"), "export A=base\n").unwrap();
        run_git(&[
            "--git-dir",
            bare_str,
            "--work-tree",
            seed_str,
            "add",
            ".config/codex/config.toml",
            ".bashrc",
        ]);
        run_git(&[
            "--git-dir",
            bare_str,
            "--work-tree",
            seed_str,
            "commit",
            "-qm",
            "init",
        ]);

        let wt = temp.path().join("linked-scratch");
        run_git(&[
            "--git-dir",
            bare_str,
            "worktree",
            "add",
            "--detach",
            "-q",
            wt.to_str().unwrap(),
            "HEAD",
        ]);
        let dir_fd = open_dir_nofollow(&wt).unwrap();
        let admin = resolve_admin_from_dir_fd(dir_fd.as_raw_fd(), &wt).unwrap();

        // Untracked readable sentinel + unreadable 0o000 directory.
        std::fs::create_dir_all(wt.join("sentinel")).unwrap();
        std::fs::write(wt.join("sentinel/secret.txt"), "FD-SENTINEL-SECRET\n").unwrap();
        let sentinel_oid = run_git(&[
            "--git-dir",
            bare_str,
            "hash-object",
            wt.join("sentinel/secret.txt").to_str().unwrap(),
        ]);
        let locked = wt.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("nope.txt"), "LOCKED-FD\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _restore = RestorePerm(locked);

        // Clean tracked state with untracked sentinels present.
        let clean_tree = worktree_tree_at_fd(dir_fd.as_raw_fd(), &admin).unwrap();
        assert_eq!(
            clean_tree,
            commit_tree_at_fd(dir_fd.as_raw_fd(), "HEAD").unwrap()
        );
        let clean_dirt = dirt_at_fd(dir_fd.as_raw_fd()).unwrap();
        assert!(!clean_dirt.tracked && !clean_dirt.untracked);

        // Add unrelated staged edit, staged new file, and unstaged edit.
        std::fs::write(wt.join(".bashrc"), "export A=staged\n").unwrap();
        run_git(&["-C", wt.to_str().unwrap(), "add", ".bashrc"]);
        std::fs::write(wt.join(".bashrc"), "export A=unstaged\n").unwrap();
        std::fs::write(wt.join(".profile"), "export P=staged\n").unwrap();
        run_git(&["-C", wt.to_str().unwrap(), "add", ".profile"]);

        let index_before = std::fs::read(admin.join("index")).unwrap();
        let dirty_tree = worktree_tree_at_fd(dir_fd.as_raw_fd(), &admin).unwrap();
        assert_eq!(index_before, std::fs::read(admin.join("index")).unwrap());
        let dirty_dirt = dirt_at_fd(dir_fd.as_raw_fd()).unwrap();
        assert!(dirty_dirt.tracked && !dirty_dirt.untracked);

        assert!(
            !gitio::git_command()
                .args(["--git-dir", bare_str, "cat-file", "-e", &sentinel_oid])
                .output()
                .unwrap()
                .status
                .success(),
            "worktree_tree_at_fd must never store untracked sentinel in ODB"
        );
        let listed = run_git(&[
            "--git-dir",
            bare_str,
            "ls-tree",
            "-r",
            "--name-only",
            &dirty_tree,
        ]);
        let paths: Vec<&str> = listed.lines().collect();
        assert_eq!(
            paths,
            vec![".bashrc", ".config/codex/config.toml", ".profile"]
        );
        assert_eq!(
            run_git(&[
                "--git-dir",
                bare_str,
                "show",
                &format!("{dirty_tree}:.bashrc")
            ]),
            "export A=unstaged"
        );
        assert_eq!(
            run_git(&["-C", wt.to_str().unwrap(), "show", ":.bashrc"]),
            "export A=staged"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join(".bashrc")).unwrap(),
            "export A=unstaged\n"
        );
    }
}
