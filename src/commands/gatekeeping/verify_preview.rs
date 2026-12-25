use super::*;
use crate::operation_println as println;

#[derive(serde::Serialize)]
pub(super) struct VerifyPreview {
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
pub(super) struct VerifyPreviewGate {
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

pub(super) fn gate_event_label(event: GateEvent) -> &'static str {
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
pub(super) fn verify_dry_run(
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
