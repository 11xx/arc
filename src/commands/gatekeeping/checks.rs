use super::*;
use crate::operation_println as println;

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
pub(super) struct CheckOutput<'a> {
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
pub(super) struct CheckBlocker {
    blocker: &'static str,
    exit_code: i32,
}

pub(super) fn check(
    ctx: &Ctx,
    reference: &str,
    explain: bool,
    json: bool,
    shape: Option<integration::Shape>,
) -> Result<i32> {
    let changelog_none = super::super::advisory_changelog_none(&ctx.cwd);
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
    super::super::doctor::advise_unclassified_additions(ctx, &st, &mut report);
    let states = store.readable_states()?;
    let debts = super::super::messaging::collect_debts(ctx, &states)?;
    report.advisories.extend(debts.advisories_for(ctx, &st));
    // Capacity information for the review action: shown when review is the
    // current action or one of the offered options, so an ordinary change
    // routed debt-first still sees what a review would cost, and a change
    // whose approval is satisfied names no queue at all.
    let review_is_live =
        report.next_action == "request_review" || report.review_options.contains(&"request_review");
    let review_queue = if review_is_live {
        Some(super::super::messaging::collect_review_queue(
            &store, &states,
        )?)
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

pub(super) fn check_tagged(
    ctx: &Ctx,
    tags: Vec<String>,
    shape: Option<integration::Shape>,
) -> Result<i32> {
    let changelog_none = super::super::advisory_changelog_none(&ctx.cwd);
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
        super::super::doctor::advise_unclassified_additions(ctx, state, &mut report);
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

pub(super) fn render_changelog_none(reason: Option<&str>) {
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
pub(in crate::commands) fn release_retention_refs(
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

pub(super) struct DeclaredCheck {
    pub(super) timings: Option<String>,
    pub(super) profiled_gate: Option<gates::Gate>,
    pub(super) declaration: Option<String>,
    pub(super) adopt_budget_format: bool,
    pub(super) budget: Option<crate::gate_budget::Declared>,
    pub(super) command: String,
    pub(super) timeout: Option<u64>,
    pub(super) environment: Option<String>,
    pub(super) exclusive: Option<crate::exclusive::Request>,
    pub(super) env: crate::gate_trailers::GateCommandEnv,
}

/// The execution contract a `--gate` or `--command` selection names.
pub(super) fn declared_check(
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
pub(super) fn attested_environment(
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
pub(super) fn refuse_late_attestation(st: &state::ChangeState, attest: bool) -> Result<()> {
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
pub(super) struct Receipt {
    pub(super) gate: Option<String>,
    pub(super) command: Option<String>,
    pub(super) result: VerifyResult,
    pub(super) tested_revision: String,
    pub(super) execution_host: String,
    pub(super) runner: String,
    pub(super) environment: Option<String>,
    pub(super) note: Option<String>,
}

/// Retain a check observed after integration as a receipt for the content
/// that shipped.
///
/// A receipt is bound to the tested revision and its tree, and that tree must
/// be the integrated commit's: a receipt for other content would sit on this
/// change reading as verification of what it shipped. It is a separate event
/// from gate evidence, so it changes no authorization basis, discharges no
/// debt, and satisfies no gate.
pub(super) fn verify_after_integration(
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
pub(super) fn shipped_commit(st: &state::ChangeState) -> Result<String> {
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
