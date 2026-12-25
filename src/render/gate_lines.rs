use super::*;

/// Why a passing *gate* verification cannot be reused as evidence at its
/// revision. `None` when it can, when it did not pass — a failure explains
/// itself — or when it is not gate evidence: probe readiness is a different
/// question, answered by the probe's own baseline and final results.
pub(super) fn unusable_gate_evidence_reason(
    entry: &crate::state::VerificationEntry,
    waiver: Option<&crate::state::DirtyTreeWaiver>,
) -> Option<&'static str> {
    if entry.gate.is_none()
        || entry.probe.is_some()
        || entry.green_at_head(waiver)
        || entry.result != crate::model::VerifyResult::Pass
    {
        return None;
    }
    Some(if entry.tree_moved {
        "the worktree changed while the command ran"
    } else if entry.worktree_dirty == Some(true) {
        "the worktree was dirty, so no checkout of this revision reproduces it"
    } else if entry.tested_tree.is_some() {
        "the worktree's cleanliness was not recorded"
    } else {
        "the tested tree was not recorded"
    })
}

/// What a passing gate line says about whether that gate could have failed.
///
/// A gate that has only ever passed and one watched to fail and then fixed
/// read identically otherwise, so the line says which it is. Empty for
/// anything but a pass: a failure has no discrimination to report, and neither
/// does a gate nobody has run.
///
/// Advisory. It qualifies a result; it never changes one.
pub fn discrimination_suffix(gate: &GateStatus) -> String {
    match (gate.discrimination, &gate.falsification) {
        (None, _) => String::new(),
        (Some(_), Some(falsification)) => format!(
            " (discriminating: failed at {}: {})",
            short_revision(&falsification.revision),
            falsification.predicted_reason
        ),
        (Some(_), None) => " (undiscriminated)".to_string(),
    }
}

/// Which run a gate's result comes from, when it is not one at this head.
///
/// A gate holds for a tree, so a run against another commit carrying the tree
/// being evaluated answers for this one. The line names that commit: a reader
/// checking gate output against `git log` would otherwise find no run at the
/// head at all. The tree itself is on the report's merged-tree line.
///
/// Advisory. It says where a result came from; it never changes one.
pub fn inheritance_suffix(gate: &GateStatus) -> String {
    match &gate.inherited_from {
        Some(revision) => format!(" (inherited from {})", short_revision(revision)),
        None => String::new(),
    }
}

/// What a gate's greenness is a claim about: the head's own content, or the
/// tree a merge into the target would ship when the change is behind it.
pub(super) fn gate_scope(gate: &GateStatus) -> String {
    match gate.evaluated_tree.as_deref() {
        Some(tree) => format!("merged tree {}", short_revision(tree)),
        None => "head".to_string(),
    }
}

pub(super) fn short_revision(revision: &str) -> &str {
    &revision[..revision.len().min(8)]
}

/// `merged tree: <short> (evaluated|unevaluated at <n> gates)`.
///
/// What a merge into the target would ship, and whether the required gates
/// have answered for it. `None` where no single tree exists to name: a textual
/// conflict, a missing branch or target, or a report built from the ledger
/// alone.
pub(super) fn merged_tree_line(report: &StatusReport) -> Option<String> {
    let tree = report.merged_tree.as_deref()?;
    let evaluated = report
        .gates
        .iter()
        .filter(|gate| gate.evidence_event_id.is_some())
        .count();
    let (state, count) = if evaluated > 0 {
        ("evaluated", evaluated)
    } else {
        ("unevaluated", report.gates.len())
    };
    Some(format!(
        "merged tree: {} ({state} at {count} gate{})",
        short_revision(tree),
        if count == 1 { "" } else { "s" }
    ))
}

/// One gate's line in a human-facing gate list: the raw result, why a passing
/// result still does not count at head, which run the result came from when it
/// is not one at this head, and whether a counted pass was ever shown capable
/// of failing.
pub fn gate_line(gate: &GateStatus) -> String {
    let status = match gate.not_green_reason() {
        None => format!(
            "{}{}{}",
            gate.result,
            inheritance_suffix(gate),
            discrimination_suffix(gate)
        ),
        Some(reason) => {
            let head_note = gate
                .branch_head_evidence
                .as_ref()
                .filter(|ev| ev.green)
                .map(|ev| format!("; passed at branch-head tree {}", short_revision(&ev.tree)))
                .unwrap_or_default();
            format!(
                "{} (not green at {}: {reason}{head_note}){}",
                gate.result,
                gate_scope(gate),
                inheritance_suffix(gate)
            )
        }
    };
    let base = gate
        .base_pass
        .as_ref()
        .map(|base| {
            format!(
                " (base pass from {} at {}; executed {})",
                base.baseline_event_id, base.revision, base.executed_at
            )
        })
        .unwrap_or_default();
    let batch = gate
        .timing
        .concurrent_batch
        .as_ref()
        .map(|batch| {
            format!(
                " (concurrent batch {}; measurement {})",
                batch.batch_id, batch.acceptance.id
            )
        })
        .unwrap_or_default();
    let work = crate::gate_budget::acceptance_line(&gate.budget)
        .map(|line| format!(" ({line})"))
        .unwrap_or_default();
    format!(
        "{status}{base}{batch}{work}{}",
        gate_declaration_suffix(gate)
    )
}

/// Which declarations readiness evaluated, and where they disagree with the
/// checkout or the change's own. Empty when nothing disagrees.
pub(super) fn declaration_notes(report: &StatusReport) -> String {
    let mut out = String::new();
    for error in &report.budget_errors {
        let _ = writeln!(out, "{error}");
    }
    for error in &report.gate_declaration_errors {
        let _ = writeln!(out, "{error}");
    }
    for suspension in &report.budget_suspensions {
        let _ = writeln!(out, "{}", suspension.describe());
    }
    for entry in &report.budget_raises {
        let _ = writeln!(
            out,
            "budget raise {}: {}",
            entry.record.event_id,
            entry
                .reason
                .as_deref()
                .unwrap_or("applicable; review or recorded debt governs acceptance")
        );
        for increase in &entry.record.raise.increases {
            let _ = writeln!(
                out,
                "  {}: {} -> {}; {} eligible lines; allowance {}; execution {:?}; {}",
                increase.gate.as_deref().unwrap_or("total"),
                crate::gate_budget::duration(increase.old_ms),
                crate::gate_budget::duration(increase.new_ms),
                increase.added,
                crate::gate_budget::duration(increase.allowance_ms),
                increase.execution,
                entry.record.raise.reason
            );
        }
    }
    if !report.declaration_notes.is_empty() {
        let _ = writeln!(out, "Declarations differ:");
        for note in &report.declaration_notes {
            let _ = writeln!(out, "  - {note}");
        }
    }
    out
}

pub(super) fn gate_declaration_suffix(gate: &GateStatus) -> String {
    if gate.declared_by.is_empty() {
        " (declaration source unavailable)".to_string()
    } else {
        format!(" (declared by {})", gate.declared_by.join(", "))
    }
}

/// The authorization basis, as a human-readable block. Used by
/// `integrate --dry-run` to show what the merge would be recorded as resting
/// on, before anything is written.
pub fn authorization_basis(basis: &crate::model::AuthorizationBasis) -> String {
    let mut out = String::new();
    if let Some(review) = &basis.reviewed_with_findings {
        let _ = writeln!(
            out,
            "    reviewed with findings (findings-deferred): {}",
            review.detail()
        );
    } else if let Some(verdict) = &basis.verdict_event_id {
        let _ = writeln!(out, "    verdict: {verdict}");
    } else if basis.external_verdict.is_none() {
        let _ = writeln!(out, "    verdict: none — authorized by declared debt");
    }
    if let Some(replay) = &basis.replayed_approval {
        let _ = writeln!(
            out,
            "    replayed-identical: approval of {} at {} covers replay onto {}",
            replay.reviewed_patchset,
            short_sha(&replay.reviewed_base),
            short_sha(&replay.replayed_base)
        );
    }
    if let Some(external) = &basis.external_verdict {
        let _ = writeln!(
            out,
            "    external verdict: {:?} by {} at {} (reference {})",
            external.verdict,
            external.decided_by,
            short_sha(&external.revision),
            external.reference
        );
    }
    let _ = match &basis.danger {
        Some(danger) => writeln!(
            out,
            "    danger: {} — {}",
            if danger.dangerous {
                "dangerous"
            } else {
                "not dangerous"
            },
            danger.explain()
        ),
        None => writeln!(out, "    danger: not recorded"),
    };
    for (gate, evidence) in &basis.gate_evidence {
        let sources = basis
            .gates
            .get(gate)
            .map(|declaration| declaration.declared_by.as_slice())
            .unwrap_or_default();
        let budget_note = basis
            .gate_budget_authorizations
            .get(gate)
            .map(|auth| {
                format!(
                    "; budget {} [{}]",
                    auth.budget_acceptance_basis.as_str(),
                    auth.effective_mode.as_str()
                )
            })
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "    gate {gate}: {evidence} (declared by {}{budget_note})",
            source_list(sources)
        );
    }
    for prerequisite in &basis.prerequisites {
        let _ = writeln!(
            out,
            "    prerequisite {}: closed by {}{}",
            prerequisite.change_id,
            prerequisite.closure_event_id,
            prerequisite
                .integrated_commit
                .as_deref()
                .map(|commit| format!(" at {}", short_sha(commit)))
                .unwrap_or_default()
        );
    }
    let _ = writeln!(
        out,
        "    blocking findings: {}; holds: {}",
        basis.blocking_findings.len(),
        basis.holds.len()
    );
    for (name, gate) in &basis.gates {
        let _ = writeln!(
            out,
            "    gate declaration {name}: {}{}{}{} (declared by {})",
            gate.command,
            gate.timeout
                .map(|timeout| format!(" (timeout {timeout}s)"))
                .unwrap_or_default(),
            if gate.profiles.is_empty() {
                String::new()
            } else {
                format!(" (profiles: {})", gate.profiles.join(", "))
            },
            if gate.binds.is_tree() {
                ""
            } else {
                " (binds commit)"
            },
            source_list(&gate.declared_by)
        );
    }
    if let Some(debt) = &basis.audit_debt_event_id {
        let _ = writeln!(out, "    debt waiving review: {debt}");
    }
    let _ = writeln!(
        out,
        "    policy: forbid_self_approval={} (declared by {}), require_declared_actor={} (declared by {}), git_identity={} (declared by {})",
        basis.policy.forbid_self_approval,
        source_list_for_rule(
            &basis.policy.declared_by,
            &format!("policy.forbid_self_approval={}", basis.policy.forbid_self_approval)
        ),
        basis.policy.require_declared_actor,
        source_list_for_rule(
            &basis.policy.declared_by,
            &format!("policy.require_declared_actor={}", basis.policy.require_declared_actor)
        ),
        basis.policy.provenance_git_identity,
        source_list_for_rule(
            &basis.policy.declared_by,
            &format!("provenance.git_identity={}", basis.policy.provenance_git_identity)
        )
    );
    for (rule, sources) in &basis.policy.declared_by {
        if rule.starts_with("danger.paths[") {
            let _ = writeln!(
                out,
                "    danger rule {rule}: declared by {}",
                sources.join(", ")
            );
        }
    }
    out
}

pub(super) fn source_list(sources: &[String]) -> String {
    if sources.is_empty() {
        "source unavailable".to_string()
    } else {
        sources.join(", ")
    }
}

pub(super) fn source_list_for_rule(sources: &BTreeMap<String, Vec<String>>, rule: &str) -> String {
    sources
        .get(rule)
        .map(|entries| source_list(entries))
        .unwrap_or_else(|| "Arc default".to_string())
}
