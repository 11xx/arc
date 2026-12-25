use crate::commands::ArcAlternative;
use crate::model::{DebtCoverage, DebtIdentity, DebtMissing, DebtProduction, Event, Payload};
use crate::state::{ChangeState, DebtStanding};
use crate::status::{Blocker, BriefBaseDrift, GateStatus, StatusReport};
use std::collections::BTreeMap;
use std::fmt::Write;

/// Why a passing *gate* verification cannot be reused as evidence at its
/// revision. `None` when it can, when it did not pass — a failure explains
/// itself — or when it is not gate evidence: probe readiness is a different
/// question, answered by the probe's own baseline and final results.
fn unusable_gate_evidence_reason(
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
fn gate_scope(gate: &GateStatus) -> String {
    match gate.evaluated_tree.as_deref() {
        Some(tree) => format!("merged tree {}", short_revision(tree)),
        None => "head".to_string(),
    }
}

fn short_revision(revision: &str) -> &str {
    &revision[..revision.len().min(8)]
}

/// `merged tree: <short> (evaluated|unevaluated at <n> gates)`.
///
/// What a merge into the target would ship, and whether the required gates
/// have answered for it. `None` where no single tree exists to name: a textual
/// conflict, a missing branch or target, or a report built from the ledger
/// alone.
fn merged_tree_line(report: &StatusReport) -> Option<String> {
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
fn declaration_notes(report: &StatusReport) -> String {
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

fn gate_declaration_suffix(gate: &GateStatus) -> String {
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

fn source_list(sources: &[String]) -> String {
    if sources.is_empty() {
        "source unavailable".to_string()
    } else {
        sources.join(", ")
    }
}

fn source_list_for_rule(sources: &BTreeMap<String, Vec<String>>, rule: &str) -> String {
    sources
        .get(rule)
        .map(|entries| source_list(entries))
        .unwrap_or_else(|| "Arc default".to_string())
}

/// Human-readable Markdown view of one change. Suitable for terminals
/// and for dropping into a journal artifact; the ledger stays private.
/// Describe a local verdict's currency against the current patchset and head,
/// keeping head currency distinct from approval validity.
pub fn verdict_head_label(
    verdict: crate::model::Verdict,
    valid_for_current_head: bool,
    matches_current_head: bool,
) -> &'static str {
    if valid_for_current_head {
        "valid for current head"
    } else if matches_current_head {
        match verdict {
            crate::model::Verdict::ChangesRequested => {
                "active for current head (changes requested)"
            }
            crate::model::Verdict::CommentOnly => "current for this head (comment only)",
            crate::model::Verdict::Approved => "current head (not valid for approval)",
        }
    } else {
        "STALE for current head"
    }
}

pub fn markdown(
    state: &ChangeState,
    report: &StatusReport,
    alternatives: &[ArcAlternative],
) -> String {
    let mut out = String::new();
    let w = &mut out;

    let _ = writeln!(w, "# {} (`{}`)", state.title, state.change_id);
    let _ = writeln!(w);
    let _ = writeln!(w, "- State: {}", report.state);
    if let Some(context) = &state.review_context {
        for (event, judgment) in &context.judgments {
            let _ = writeln!(
                w,
                "- Ladder read `{event}`: {}; basis {} ({}, version {})",
                judgment.kind,
                judgment.basis_time.to_rfc3339(),
                judgment.basis_source,
                judgment
                    .basis_version
                    .as_deref()
                    .unwrap_or("not-established")
            );
            for detail in judgment.details.iter().chain(&judgment.conservative_bounds) {
                let _ = writeln!(w, "  - {detail}");
            }
        }
    }

    for transition in &report.unfinished_provisional_integrations {
        let _ = writeln!(w, "- {}", transition.describe());
    }
    for row in &report.provisional_integrations {
        let _ = writeln!(w, "- Provisional integration `{}`: {}; recipient {:?}; source replica {}; local merge `{}` at `{}`; {}", row.event_id, row.disposition, row.recipient, row.source_replica, row.provisional_commit, row.staging_branch, row.reason.as_deref().unwrap_or("publication acceptance owed"));
    }
    let _ = writeln!(w, "- Profile: {}", state.profile);
    if state.iterating {
        let _ = writeln!(
            w,
            "- Iterating: integration is not the goal until this is cleared"
        );
    }
    let _ = writeln!(
        w,
        "- Branch: `{}` → `{}`",
        state.branch, state.target_branch
    );
    let _ = writeln!(w, "- Base: `{}`", state.base);
    if let Some(wt) = &state.worktree {
        let _ = writeln!(w, "- Worktree: `{wt}`");
    }
    if let Some(slot) = &state.slot {
        let _ = writeln!(
            w,
            "- Slot: {} of the pool at `{}` ({})",
            slot.slot,
            slot.root,
            if slot.held() { "leased" } else { "released" }
        );
    }
    if let Some(file) = &state.journal_ref {
        let digest = state
            .journal_ref_digest
            .as_deref()
            .map(|digest| format!(" ({digest})"))
            .unwrap_or_default();
        let _ = writeln!(w, "- Opened from: `{file}`{digest}");
    }
    for hold in state.holds.values() {
        let _ = writeln!(
            w,
            "- **Hold active** (`{}`, {}): {}",
            hold.hold_event_id, hold.held_by, hold.reason
        );
    }
    if let Some(attempt) = &report.pending_landing {
        let _ = writeln!(
            w,
            "- **Pending landing** `{attempt}`: finish it with `arc land --recover {attempt}`"
        );
    }
    if let Some(lands_with) = &report.lands_with {
        let mut entries: Vec<String> = lands_with
            .members
            .iter()
            .map(|member| {
                format!(
                    "{} (`{}`, {})",
                    member.slug, member.change_id, member.status
                )
            })
            .collect();
        for member in &lands_with.cross_repo_members {
            let detail = match &member.diagnostic {
                Some(diag) => format!("{}: {diag}", member.status),
                None => member.status.clone(),
            };
            entries.push(format!(
                "{}::{} ({detail})",
                member.partner_project, member.partner_change_id
            ));
        }
        let _ = writeln!(w, "- Lands with: {}", entries.join(", "));
    }
    if let Some(c) = &state.closure {
        // How an integration happened is the distinction the ledger exists to
        // hold; a human view that renders all three identically hides it from
        // the reader most likely to care.
        let how = match c.integration {
            Some(crate::state::IntegrationKind::Guarded) => " (guarded by arc)",
            Some(crate::state::IntegrationKind::Asserted) => " (asserted; arc did not guard it)",
            Some(crate::state::IntegrationKind::LegacyUnclassified) => {
                " (recorded before arc distinguished guarded from asserted)"
            }
            None => "",
        };
        let _ = writeln!(
            w,
            "- Closed: {:?}{}{how}",
            c.outcome,
            c.integrated_commit
                .as_deref()
                .map(|s| format!(" at `{s}`"))
                .unwrap_or_default()
        );
        if let (Some(branch), Some(before)) = (&c.target_branch, &c.target_before) {
            let _ = writeln!(
                w,
                "  - into `{branch}`, which stood at `{}`",
                &before[..before.len().min(8)]
            );
        }
        if let Some(landing) = &c.landing {
            let _ = writeln!(
                w,
                "  - via landing `{}` (completion `{}`); its own range starts at `{}`",
                landing.attempt,
                landing.completion_event_id,
                c.range_base().map(short_sha).unwrap_or_default()
            );
        }
        if !c.correspondence.is_empty() {
            let _ = writeln!(
                w,
                "  - asserted correspondence, source commit to landed commit:"
            );
            for pair in &c.correspondence {
                let _ = writeln!(
                    w,
                    "    - `{}` -> `{}`",
                    short_sha(&pair.source),
                    short_sha(&pair.landed)
                );
            }
        }
        if let Some(reference) = &c.external_reference {
            let _ = writeln!(w, "  - external outcome reference: `{reference}`");
        }
        if let Some(stages) = &c.stage_timings {
            let _ = writeln!(w, "  - landing stages: {}", format_stage_timings(stages));
        } else if c.outcome == crate::model::Closure::Integrated {
            let _ = writeln!(w, "  - landing stages: unrecorded");
        }
    }
    if !state.tags.is_empty() {
        let _ = writeln!(w, "- Tags: {}", state.tags.join(", "));
    }
    if let Some(assigned) = &state.assigned_to {
        let _ = writeln!(w, "- Assigned to: {assigned}");
    }
    let _ = writeln!(w, "- Priority: {}", state.priority);
    let _ = writeln!(
        w,
        "- Worktree state: head {}; uncommitted edits {}",
        match (
            report.comparison_patchset.as_deref(),
            report.head_matches_comparison_patchset,
        ) {
            (Some(id), matches)
                if report.closure.as_ref().is_some_and(|closure| {
                    closure.source_patchset_id.as_deref() == Some(id)
                }) =>
            {
                if matches {
                    format!("matches shipped patchset {id}")
                } else {
                    format!("differs from shipped patchset {id}")
                }
            }
            (None, _) => "has no recorded patchset".to_string(),
            (Some(id), true) => format!("matches newest patchset {id}"),
            (Some(_), false) => "has moved past newest patchset".to_string(),
        },
        match report.worktree_dirty {
            Some(true) => "present",
            Some(false) => "absent",
            None => "unknown",
        }
    );

    if let Some(line) = merged_tree_line(report) {
        let _ = writeln!(w, "- {line}");
    }
    if report.danger.range_note().is_some() {
        let _ = writeln!(
            w,
            "- Danger scope: {} ({})",
            if report.danger.dangerous {
                "dangerous"
            } else {
                "not dangerous"
            },
            report.danger.explain()
        );
    }
    let _ = writeln!(w, "- Next step: {}", next_step(report));
    if let Some(t3) = &report.t3_delegates {
        let _ = writeln!(
            w,
            "- Advisory ({}): {} running T3 delegate{} on thread `{}` (`authoritative: false`; see T3 Delegates below)",
            t3.basis,
            t3.running_count,
            if t3.running_count == 1 { "" } else { "s" },
            t3.thread_id
        );
    }

    if !report.blocker_status.blockers_ready.is_empty() {
        let _ = writeln!(w, "\n## Blocked by\n");
        for blocker in &report.blocker_status.blockers_ready {
            let _ = writeln!(
                w,
                "- {} (`{}`): {}{}{}",
                blocker.slug,
                blocker.change_id,
                blocker.status,
                if blocker.integrated { " ✓" } else { "" },
                blocker
                    .recovery
                    .as_deref()
                    .map(|recovery| format!(" — {recovery}"))
                    .unwrap_or_default()
            );
        }
    }

    if !alternatives.is_empty() {
        let _ = writeln!(w, "\n## Suggested alternatives (ready now)\n");
        for alternative in alternatives {
            let _ = writeln!(
                w,
                "- {} (`{}`): {}",
                alternative.slug, alternative.change_id, alternative.reason
            );
        }
    }

    if let Some(claim) = &report.claim {
        let _ = writeln!(w, "\n## Claim / Progress\n");
        let condition = if claim.expired {
            "EXPIRED"
        } else if claim.stale {
            "STALE"
        } else if claim.stage == "blocked-on" {
            "BLOCKED"
        } else {
            "active"
        };
        let _ = writeln!(
            w,
            "- Owner: {} via {}/{} — **{}**",
            claim.owner.actor, claim.owner.harness, claim.owner.session, condition
        );
        let _ = writeln!(
            w,
            "- Stage: `{}`{} — age {}s{}",
            claim.stage,
            claim
                .note
                .as_deref()
                .map(|note| format!(" — {note}"))
                .unwrap_or_default(),
            claim.age_seconds,
            claim
                .budget_seconds
                .map(|budget| format!(" / budget {budget}s"))
                .unwrap_or_default()
        );
        if let Some(blocker) = &claim.blocker {
            let blocker = match blocker {
                crate::model::BlockerRef::Brief { brief_event_id } => {
                    format!("brief `{brief_event_id}`")
                }
                crate::model::BlockerRef::Finding { finding_id } => {
                    format!("finding `{finding_id}`")
                }
                crate::model::BlockerRef::Change { change_id } => {
                    format!("change `{change_id}`")
                }
                crate::model::BlockerRef::External => "external".to_string(),
            };
            let _ = writeln!(w, "- Blocker: {blocker}");
        }
        let _ = writeln!(
            w,
            "- Activity: claimed {}, last {}, expires {} (TTL {}s)",
            claim.claimed_at, claim.last_activity_at, claim.expires_at, claim.ttl_seconds
        );
        if let Some(reason) = &claim.displaced_reason {
            let _ = writeln!(w, "- displaced before its budget: {reason}");
        }
    }

    if let Some(t3) = &report.t3_delegates {
        let _ = writeln!(w, "\n## T3 Delegates (advisory, {})\n", t3.basis);
        let _ = writeln!(
            w,
            "- Non-authoritative host projection (`authoritative: false`; never alters readiness, `next_action`, or ownership)"
        );
        let _ = writeln!(
            w,
            "- Thread: `{}` ({} running)",
            t3.thread_id, t3.running_count
        );
        for delegate in &t3.matched {
            let _ = writeln!(
                w,
                "- Matched: {} [{}]",
                delegate.compact_label(),
                delegate.matched_by
            );
        }
        for delegate in &t3.thread_running {
            let _ = writeln!(w, "- Other running on thread: {}", delegate.compact_label());
        }
        let _ = writeln!(w, "- Inspect: `{}`", t3.drill_down_command);
    }

    if !state.contribution_roles.is_empty() || !state.role_corrections.is_empty() {
        let _ = writeln!(w, "\n## Contribution roles\n");
        let heading = if state.role_corrections.is_empty() {
            "Assertions"
        } else {
            "Original pre-integration assertions (immutable)"
        };
        if state.contribution_roles.is_empty() {
            let _ = writeln!(w, "- {heading}: (none)");
        } else {
            let _ = writeln!(w, "- {heading}:");
            for (role, values) in &state.contribution_roles {
                for value in values {
                    let _ = writeln!(w, "  - {role}: {value}");
                }
            }
        }
        if !state.role_corrections.is_empty() {
            let effective = crate::trailers::effective_roles_for_change(state, None);
            if !effective.commit_exceptions.is_empty() {
                let _ = writeln!(w, "- Active commit-scoped exceptions:");
                for exception in &effective.commit_exceptions {
                    let summary: Vec<String> = exception
                        .roles
                        .iter()
                        .map(|(role, values)| {
                            if values.is_empty() {
                                format!("{role}: (none)")
                            } else {
                                format!("{role}: {}", values.join(", "))
                            }
                        })
                        .collect();
                    let _ = writeln!(
                        w,
                        "  - `{}` ({}): {}",
                        exception.correction_event_id,
                        exception.scope.describe(),
                        summary.join("; ")
                    );
                }
            }
            for conflict in &effective.conflicts {
                let _ = writeln!(w, "- **Role correction conflict**: {}", conflict.detail);
            }
            let _ = writeln!(w, "- Post-integration ledger-only corrections:");
            for entry in &state.role_corrections {
                let status = if entry.is_active() {
                    "active"
                } else {
                    "withdrawn"
                };
                let mut changes = Vec::new();
                for (role, values) in &entry.asserted {
                    for value in values {
                        changes.push(format!("{role}: {value}"));
                    }
                }
                for (role, values) in &entry.withdrawn {
                    for value in values {
                        changes.push(format!("withdraw {role}: {value}"));
                    }
                }
                let reason = entry
                    .reason
                    .as_deref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    w,
                    "  - `{}` [{status}] by {} on {}: {}{reason}",
                    entry.event_id,
                    entry.actor,
                    entry.scope.describe(),
                    changes.join(", ")
                );
                if let Some(withdrawal) = &entry.withdrawal {
                    let w_reason = withdrawal
                        .reason
                        .as_deref()
                        .map(|r| format!(" — {r}"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        w,
                        "    - withdrawn by {} (`{}`){w_reason}",
                        withdrawal.actor, withdrawal.event_id
                    );
                }
            }
        }
    }

    if !state.patchsets.is_empty() {
        let _ = writeln!(w, "\n## Patchsets\n");
        for p in &state.patchsets {
            let _ = writeln!(w, "- `{}`: `{}` → `{}`", p.id, p.base, p.head);
            if let (Some(brief_ref), Some(version)) = (&p.brief_ref, p.brief_version) {
                let _ = writeln!(w, "  - brief: v{version} (`{}`)", brief_ref.event_id);
            }
            if p.contributors.is_empty() {
                let _ = writeln!(
                    w,
                    "  - contributors: {} (declared-by-invoker)",
                    p.effective_author()
                );
            } else {
                let _ = writeln!(w, "  - contributors: {}", p.contributors.join(", "));
            }
            if let Some(subject) = &p.on_behalf_of {
                let _ = writeln!(w, "  - snapshot by: {} (for {subject})", p.actor);
            }
            if let Some(author) = &p.author {
                let _ = writeln!(
                    w,
                    "  - author: {}{}",
                    author.name,
                    author
                        .email
                        .as_deref()
                        .map(|email| format!(" <{email}>"))
                        .unwrap_or_default()
                );
            }
            if let Some(committer) = &p.committer {
                let _ = writeln!(
                    w,
                    "  - committer: {}{}",
                    committer.name,
                    committer
                        .email
                        .as_deref()
                        .map(|email| format!(" <{email}>"))
                        .unwrap_or_default()
                );
            }
            for link in &p.journal_refs {
                let via = link
                    .via
                    .map(|via| format!(", via {}", via.as_str()))
                    .unwrap_or_default();
                let _ = writeln!(w, "  - framed by: `{}` ({}){via}", link.file, link.digest);
            }
            if let Some(thread) = &p.thread {
                let _ = writeln!(w, "  - thread: {}:{}", thread.scheme, thread.id);
            }
            if let Some(actor) = &p.claim_actor {
                let provenance_warning = if report.provenance_check_enabled
                    && p.provenance_mismatch == Some(true)
                {
                    format!(
                        " — **PROVENANCE MISMATCH**; use `--on-behalf-of` for a delegated snapshot or set `[provenance] git_identity = \"shared\"` when the project uses one committing identity (declared by {})",
                        source_list_for_rule(
                            &report.policy_sources,
                            "provenance.git_identity=per-actor"
                        )
                    )
                } else {
                    String::new()
                };
                let _ = writeln!(
                    w,
                    "  - claim actor at snapshot: {}{}",
                    actor, provenance_warning
                );
            }
        }
    }

    if let Some(brief) = state.latest_brief() {
        let version = state.briefs.len();
        let _ = writeln!(w, "\n## Brief (v{version})\n");
        if let Some(title) = &brief.title {
            let _ = writeln!(w, "### {title}\n");
        }
        if let Some(base_revision) = &brief.base_revision {
            let drift = report
                .brief
                .as_ref()
                .and_then(|brief| brief.base_drift.as_ref())
                .and_then(BriefBaseDrift::annotation)
                .unwrap_or_default();
            let _ = writeln!(w, "- Base revision: `{base_revision}`{drift}");
        }
        if let (Some(plan_ref), Some(plan_slice)) = (&brief.plan_ref, &brief.plan_slice) {
            let _ = writeln!(w, "- Plan: `{plan_ref}`");
            let _ = writeln!(w, "- Slice: `{plan_slice}`\n");
        }
        if !brief.acceptance_probes.is_empty() {
            let _ = writeln!(w, "- Acceptance probes:");
            for probe in &brief.acceptance_probes {
                let _ = writeln!(
                    w,
                    "  - `{}`: `{}`{}",
                    probe.name,
                    probe.command,
                    probe.display_suffix()
                );
            }
            let _ = writeln!(w);
        }
        let _ = write!(w, "{}", brief.body);
        if !brief.body.ends_with('\n') {
            let _ = writeln!(w);
        }
    }

    if let Some(v) = &report.verdict {
        let _ = writeln!(w, "\n## Verdict\n");
        let by = match &v.on_behalf_of {
            Some(subject) => format!("{} (for {subject})", v.actor),
            None => v.actor.clone(),
        };
        let _ = writeln!(
            w,
            "- {:?} on `{}` by {} — {}",
            v.verdict,
            v.patchset_id,
            by,
            verdict_head_label(v.verdict, v.valid_for_current_head, v.matches_current_head)
        );
        if let Some(reason) = &report.approval_rejection_reason {
            let _ = writeln!(w, "- {reason}");
        }
        if report.approval_rejection_reason.is_some() {
            if let Some(line) = review_subject_line(report) {
                let _ = writeln!(w, "- {line}");
            }
        }
        if let Some(entry) = state
            .verdicts
            .iter()
            .find(|entry| entry.event_id == v.event_id)
            .and_then(|verdict| state.verdict_tiebreak(verdict))
        {
            let _ = writeln!(w, "- {}", entry.label());
        }
        let receipt = state
            .verdicts
            .iter()
            .find(|entry| entry.event_id == v.event_id)
            .and_then(|entry| entry.receipt.as_ref());
        if let Some(receipt) = receipt {
            let _ = writeln!(w, "- {}", receipt_label(receipt));
        }
        for (finding_id, disposition) in inline_dispositions(&state.findings, &v.event_id) {
            let _ = writeln!(
                w,
                "- disposes `{finding_id}` {}{}",
                disposition.status.as_str(),
                disposition
                    .evidence
                    .as_deref()
                    .map(|evidence| format!(" — {evidence}"))
                    .unwrap_or_default()
            );
        }
        if let Some(body) = &v.body {
            let _ = writeln!(w, "\n{body}");
        }
    }

    if !report.external_verdicts.is_empty() {
        let _ = writeln!(w, "\n## External verdicts\n");
        for external in &report.external_verdicts {
            let _ = writeln!(
                w,
                "- [external] {:?} at `{}` by {} — {} (reference `{}`)",
                external.verdict,
                external.revision,
                external.decided_by,
                if external.gates_current_head {
                    "valid for current head"
                } else if external.matches_current_patchset {
                    "applies to current patchset but does not satisfy local review policy"
                } else {
                    "stale for current head"
                },
                external.reference
            );
            for finding in &external.findings {
                let _ = writeln!(
                    w,
                    "  - external finding `{}` [{}{:?}] {}",
                    finding.finding_id,
                    if finding.blocking { "blocking/" } else { "" },
                    finding.severity,
                    finding.summary
                );
                if let Some(body) = &finding.body {
                    let _ = writeln!(w, "    {body}");
                }
            }
        }
    }

    if !state.findings.is_empty() {
        let _ = writeln!(w, "\n## Findings\n");
        for f in state.findings.values() {
            let resolution = report
                .findings
                .iter()
                .find(|item| item.id == f.id)
                .and_then(|item| item.resolution_commit_status.as_ref());
            let shipped =
                if resolution.is_some_and(crate::status::ResolutionCommitStatus::leaves_open) {
                    "open".into()
                } else {
                    f.effective_status()
                        .map(|s| format!("{s:?}").to_lowercase())
                        .unwrap_or_else(|| {
                            if f.contested() {
                                "CONTESTED".into()
                            } else {
                                "open".into()
                            }
                        })
                };
            let status = match f.after_integration_status() {
                Some(after) => format!("{shipped} at ship; {after} after integration"),
                None => shipped,
            };
            let reopened_note = resolution
                .filter(|r| r.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            let _ = writeln!(
                w,
                "- `{}` [{}{:?}] {} — {}{}",
                f.id,
                if f.blocking { "blocking/" } else { "" },
                f.severity,
                f.summary,
                status,
                reopened_note
            );
            if let Some(reason) = resolution
                .filter(|r| !r.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
            {
                let _ = writeln!(w, "  - resolution: {reason}");
            }
            if let Some(a) = &f.anchor {
                let _ = writeln!(
                    w,
                    "  - `{}` ({:?}{})",
                    a.path,
                    a.side,
                    a.line_start
                        .map(|s| format!(", lines {}-{}", s, a.line_end.unwrap_or(s)))
                        .unwrap_or_default()
                );
            }
            for d in &f.dispositions {
                let _ = writeln!(
                    w,
                    "  - disposition: {:?} by {}{}{}",
                    d.status,
                    d.actor,
                    d.commit
                        .as_deref()
                        .map(|c| format!(" (commit `{c}`)"))
                        .unwrap_or_default(),
                    d.evidence_event_id
                        .as_deref()
                        .map(|id| format!(" (evidence event `{id}`)"))
                        .unwrap_or_default()
                );
            }
            for d in &f.after_integration {
                let _ = writeln!(
                    w,
                    "  - after integration: {:?} by {}{}",
                    d.status,
                    d.actor,
                    d.commit
                        .as_deref()
                        .map(|c| format!(" (commit `{c}`)"))
                        .unwrap_or_default()
                );
            }
            for reply in &f.replies {
                let _ = writeln!(w, "  - {}: {}", reply.actor, reply.body);
            }
        }
    }

    if !report.gates.is_empty() {
        let _ = writeln!(w, "\n## Gates\n");
        for g in &report.gates {
            let scope = gate_scope(g);
            let _ = writeln!(
                w,
                "- {}: `{}` — {} at {scope}{}{}{}",
                g.name,
                g.command,
                if g.green_at_head {
                    "green"
                } else {
                    "NOT green"
                },
                if g.attested {
                    " (attested)"
                } else if g.timed_out {
                    " (timed out)"
                } else if g.result == crate::model::VerifyResult::NotAdmitted.as_str() {
                    " (not admitted)"
                } else if g.evidence_event_id.is_some() && g.bypass.is_none() {
                    " (executed)"
                } else {
                    ""
                },
                discrimination_suffix(g),
                gate_declaration_suffix(g)
            );
            if !g.green_at_head {
                if let Some(head_ev) = g.branch_head_evidence.as_ref().filter(|ev| ev.green) {
                    if let Some(merged) = g.evaluated_tree.as_deref() {
                        let _ = writeln!(
                            w,
                            "  - passed at branch-head tree {} ({} at {}); prospective merged tree {} requires verification",
                            short_revision(&head_ev.tree),
                            head_ev.event_id,
                            short_revision(&head_ev.revision),
                            short_revision(merged),
                        );
                    }
                }
            }
            if let Some(batch) = &g.timing.concurrent_batch {
                let _ = writeln!(
                    w,
                    "  - concurrent batch {}; measurement {}",
                    batch.batch_id, batch.acceptance.id
                );
                if g.batch_acceptance_missing {
                    if let Some(reason) = g.not_green_reason() {
                        let _ = writeln!(w, "  - {reason}");
                    }
                }
            }
            if let Some(bypass) = &g.bypass {
                let _ = writeln!(
                    w,
                    "  - historical bypass by {}: {} (the gate declared: {}); satisfies no requirement",
                    bypass.actor, bypass.reason, bypass.qualification
                );
            }
            if g.attested {
                let _ = writeln!(
                    w,
                    "  - attested by {} on {}",
                    g.runner.as_deref().unwrap_or("unknown runner"),
                    g.hostname.as_deref().unwrap_or("unknown host")
                );
            }
            if let Some(output) = &g.output_artifact {
                let completeness = if output.capture_error.is_some() {
                    "capture failed"
                } else if output.truncated {
                    "truncated"
                } else {
                    "complete"
                };
                let _ = writeln!(
                    w,
                    "  - diagnostics: {completeness}, {} of {} bytes; {} (store {})",
                    output.byte_length,
                    output.observed_bytes,
                    output.path.as_deref().unwrap_or("no artifact"),
                    output.producing_store
                );
            }
            if let Some(output_tail) = &g.output_tail {
                let marker = if output_tail.len() >= 4096 {
                    "[output truncated to final 4096 bytes]"
                } else {
                    "[output tail]"
                };
                let _ = writeln!(w, "  {marker}");
                for line in output_tail.lines() {
                    let _ = writeln!(w, "    {line}");
                }
            }
        }
    } else {
        let _ = writeln!(w, "\n## Gates\n");
        let _ = writeln!(w, "- none declared for profile {}", report.profile);
    }

    if !report.declaration_notes.is_empty() {
        let _ = writeln!(w, "\n## Declarations differ\n");
        for note in &report.declaration_notes {
            let _ = writeln!(w, "- {note}");
        }
    }

    if !report.policy_sources.is_empty() {
        let _ = writeln!(w, "\n## Policy declarations\n");
        for (rule, sources) in &report.policy_sources {
            let _ = writeln!(w, "- {rule}: declared by {}", sources.join(", "));
        }
    }

    if !report.probes.is_empty() {
        let _ = writeln!(w, "\n## Acceptance probes\n");
        for probe in &report.probes {
            let bounds = probe_bounds_suffix(probe.budget_ms, probe.timeout_seconds);
            let items = if probe.items.is_empty() {
                String::new()
            } else {
                let formatted = probe
                    .items
                    .iter()
                    .map(|item| crate::model::short_probe_item_ref(item))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(" (for {formatted})")
            };
            let baseline = probe_phase_detail(
                &probe.baseline_result,
                probe.baseline_run_ms,
                probe.baseline_timeout_failure,
                probe.baseline_budget.as_ref(),
                probe.baseline_inconclusive_reason.as_deref(),
                &probe.baseline_overlaid_paths,
            );
            let final_detail = probe_phase_detail(
                &probe.final_result,
                probe.final_run_ms,
                probe.final_timeout_failure,
                probe.final_budget.as_ref(),
                None,
                &[],
            );
            let _ = writeln!(
                w,
                "- `{}` (brief v{}){bounds}{items}: baseline {} at `{}`; final {} at `{}` — {}",
                probe.name,
                probe.brief_version,
                baseline,
                probe.baseline_revision,
                final_detail,
                probe.final_revision,
                if probe.discriminating_at_head {
                    "discriminating at head"
                } else {
                    "NOT discriminating at head"
                }
            );
            if !probe.discriminating_at_head
                && !probe.undischargeable
                && ((probe.baseline_result == "pass"
                    && !matches!(
                        probe.baseline_timeout_failure,
                        Some(crate::status::ProbeTimeoutFailure::TimedOut)
                    ))
                    || probe.baseline_inconclusive_reason.is_some())
            {
                let _ = writeln!(
                    w,
                    "  - {}",
                    probe_blocker_line(&state.change_id, probe, false)
                );
            }
        }
        let _ = writeln!(
            w,
            "\nBase-fail/head-pass proves behavioral discrimination, not semantic relevance; \
             the reviewer must inspect the baseline output and confirm it failed for the intended reason."
        );
    }

    if let Some(siblings) = &report.siblings {
        let mode = if siblings.enforced {
            "enforced"
        } else {
            "advisory"
        };
        let _ = writeln!(w, "\n## Siblings ({mode})\n");
        if let Some(error) = &siblings.error {
            let _ = writeln!(w, "- Siblings check failed (blocking): {error}");
        } else if siblings.missing_changed.is_empty() {
            let _ = writeln!(
                w,
                "- All declared `changed` siblings touched in the patchset's own diff."
            );
        } else {
            let label = if siblings.enforces_missing_changed() {
                "Missing `changed` siblings (blocking)"
            } else {
                "Missing `changed` siblings (advisory)"
            };
            let _ = writeln!(w, "- {label}:");
            for path in &siblings.missing_changed {
                let _ = writeln!(w, "  - `{path}`");
            }
        }
        if !siblings.excluded_touched.is_empty() {
            let label = if siblings.enforces_excluded() {
                "Excluded scope touched (blocking)"
            } else {
                "Excluded scope touched (advisory)"
            };
            let _ = writeln!(w, "- {label}:");
            for entry in &siblings.excluded_touched {
                let _ = writeln!(w, "  - {}", entry.format_markdown());
            }
        }
        if !siblings.undeclared_scope.is_empty() {
            let _ = writeln!(w, "- Undeclared scope (advisory):");
            for path in &siblings.undeclared_scope {
                let _ = writeln!(w, "  - `{path}`");
            }
        }
        if !siblings.conflicts.is_empty() {
            let _ = writeln!(
                w,
                "- Conflicting declarations on recorded brief (advisory, resolved as `changed`):"
            );
            for conflict in &siblings.conflicts {
                let _ = writeln!(w, "  - {conflict}");
            }
        }
    }

    for correction in &report.operator_corrections {
        let _ = writeln!(w, "\n## Operator correction\n\n{}", correction.summary());
    }
    if let Some(guards) = &report.review_guards {
        let summary = guards.summary();
        if !summary.is_empty() {
            let _ = writeln!(w, "\n## Review guards\n\n{summary}");
        }
    }

    if let Some(drift) = &report.scope_drift {
        let _ = writeln!(w, "\n## Scope drift\n");
        let brief_note = drift
            .brief_version
            .map(|version| format!("v{version}"))
            .unwrap_or_else(|| "none".to_string());
        let _ = writeln!(
            w,
            "- Current (`{}`): {}; brief {brief_note}, {} patchset(s) since brief",
            drift.current.patchset_id,
            crate::scope_drift::format_footprint(&drift.current),
            drift.patchsets_since_brief
        );
        if drift.scope_expanded {
            let _ = writeln!(w, "- Scope expanded: yes");
        }
        for (label, anchor) in [
            ("Change anchor", drift.change_anchor.as_ref()),
            ("Brief anchor", drift.brief_anchor.as_ref()),
        ] {
            if let Some(anchor) = anchor {
                let _ = writeln!(
                    w,
                    "- {}",
                    crate::scope_drift::format_anchor_drift(label, anchor)
                );
                if !anchor.new_paths.is_empty() {
                    let _ = writeln!(w, "  - New paths: {}", anchor.new_paths.join(", "));
                }
                if !anchor.new_danger_paths.is_empty() {
                    let _ = writeln!(
                        w,
                        "  - New `[danger]` paths: {}",
                        anchor.new_danger_paths.join(", ")
                    );
                }
            }
        }
        for trigger in &drift.advisory_triggers {
            let _ = writeln!(w, "- Advisory (`scope-growth`): {trigger}");
        }
    }

    if !report.unproved_items.is_empty() || report.proof_check_error.is_some() {
        let _ = writeln!(w, "\n## Unproved items\n");
        if let Some(error) = &report.proof_check_error {
            let _ = writeln!(
                w,
                "- local journal unreadable — proof-required items could not be verified: {error}"
            );
        }
        for item in &report.unproved_items {
            let _ = writeln!(
                w,
                "- `{}:{}` ({}) — bind and discharge a probe with `arc brief {} --probe <name>=<command> --for {}:{}`",
                item.topic, item.item, item.title, state.change_id, item.topic, item.item
            );
        }
    }

    if !state.verification_runs.is_empty() {
        let _ = writeln!(w, "\n## Verification runs\n");
        for run in &state.verification_runs {
            let _ = writeln!(
                w,
                "### Verification run `{}` — {}\n",
                run.run_id,
                if run.complete {
                    "complete"
                } else {
                    "incomplete"
                }
            );
            let _ = writeln!(
                w,
                "- Revision: `{}`; mode: {:?}; skip green: {}",
                run.revision, run.mode, run.skip_green
            );
            for terminal in &run.terminals {
                match terminal {
                    crate::state::VerificationRunTerminal::Recorded {
                        gate,
                        evidence_event_id,
                        result,
                    } => {
                        let _ =
                            writeln!(w, "- {gate}: observed {:?} (`{evidence_event_id}`)", result);
                    }
                    crate::state::VerificationRunTerminal::Reused {
                        gate,
                        evidence_event_id,
                        reuse_event_id,
                    } => {
                        let _ = writeln!(
                            w,
                            "- {gate}: reused `{evidence_event_id}` (`{reuse_event_id}`)"
                        );
                    }
                }
            }
            if !run.missing_gates.is_empty() {
                let _ = writeln!(w, "- Missing: {}", run.missing_gates.join(", "));
            }
        }
    }

    if !state.verifications.is_empty() {
        let _ = writeln!(w, "\n## Verifications\n");
        for v in &state.verifications {
            let label = match (&v.probe, &v.gate) {
                (Some(probe), _) => format!(
                    "probe {} {:?} (brief {})",
                    probe.name, probe.phase, probe.brief_event_id
                ),
                (None, Some(gate)) => gate.clone(),
                (None, None) => "(ad hoc)".into(),
            };
            if let Some(bypass) = &v.bypass {
                let _ = writeln!(
                    w,
                    "- {label} at `{}` → Bypassed by {}: {} (nothing ran)",
                    v.revision, bypass.actor, bypass.reason
                );
                continue;
            }
            let _ = writeln!(
                w,
                "- {} `{}` at `{}` → {:?}{} (on {})",
                label,
                v.command,
                v.revision,
                v.result,
                if v.attested {
                    " (attested)"
                } else if v.timed_out {
                    " (timed out)"
                } else if v.result == crate::model::VerifyResult::NotAdmitted {
                    " (not admitted)"
                } else {
                    " (executed)"
                },
                v.hostname
            );
            if let Some(batch) = &v.timing.concurrent_batch {
                let _ = writeln!(
                    w,
                    "  - concurrent batch {}; measurement {}",
                    batch.batch_id, batch.acceptance.id
                );
            }
            if let Some(base) = &v.base_pass {
                let _ = writeln!(w, "  - base pass from {} at {}; execution {} at {}; changed paths {:?}; coverage {}", base.baseline_event_id, base.revision, base.execution_event_id, base.executed_at, base.changed_paths, base.declaration);
            }
            if v.attested {
                let _ = writeln!(
                    w,
                    "  - attested by {} on {}",
                    v.runner.as_deref().unwrap_or("unknown runner"),
                    v.hostname
                );
            } else if v.result != crate::model::VerifyResult::NotAdmitted {
                let _ = writeln!(w, "  - timing: {}", format_verification_timing(v));
            }
            // A passing run that cannot be reused reads as `Pass` above, next
            // to a gate summary that says the same gate is not green. Saying
            // why here is what keeps the two from contradicting each other.
            if let Some(gate) = report
                .gates
                .iter()
                .find(|g| g.evidence_event_id.as_deref() == Some(v.event_id.as_str()))
            {
                if let Some(reason) = gate.budget.reason(&v.timing, &v.hostname) {
                    let _ = writeln!(w, "  - current budget applicability: {reason}");
                } else if let Some(line) = crate::gate_budget::acceptance_line(&gate.budget) {
                    let _ = writeln!(w, "  - current budget applicability: {line}");
                }
            }
            if let Some(reason) =
                unusable_gate_evidence_reason(v, state.eligible_dirty_tree_waiver())
            {
                let _ = writeln!(w, "  - not reusable as evidence: {reason}");
            }
        }
    }

    post_integration_verifications(w, &state.post_integration_verifications);
    set_aside(w, &state.set_aside);

    if !state.messages.is_empty() {
        let _ = writeln!(w, "\n## Messages\n");
        for m in &state.messages {
            let _ = writeln!(
                w,
                "- [{}/{}] {} ({})",
                m.message_type.as_str(),
                m.severity.as_str(),
                m.summary,
                m.actor
            );
            if let Some(detail) = &m.detail {
                let _ = writeln!(w, "  - {detail}");
            }
        }
    }

    if !state.comments.is_empty() {
        let _ = writeln!(w, "\n## Comments\n");
        for c in &state.comments {
            let _ = writeln!(w, "- {} (`{}`): {}", c.actor, c.event_id, c.body);
            for (_, actor, body) in &c.replies {
                let _ = writeln!(w, "  - {actor}: {body}");
            }
        }
    }

    if crate::forge_round_trip::applies(state) {
        let _ = writeln!(w, "\n## Forge round trip\n");
        let _ = writeln!(
            w,
            "- Local integration: {}",
            state
                .round_trip
                .local_integration_revision
                .as_deref()
                .unwrap_or("not recorded")
        );
        let _ = writeln!(
            w,
            "- Provider lifecycle: {}; observed merge: {}",
            state
                .round_trip
                .provider_lifecycle
                .as_deref()
                .unwrap_or("not recorded"),
            state
                .round_trip
                .observed_merge_sha
                .as_deref()
                .unwrap_or("not observed")
        );
        for availability in &state.round_trip.disclosure_availability {
            let _ = writeln!(
                w,
                "- Disclosure {} outgoing/readback bytes: {}",
                availability.disclosure_id, availability.outgoing_bytes
            );
            if let Some(line) = &availability.compact_provenance {
                let _ = writeln!(w, "  {line}");
            }
        }
        for origin in &state.round_trip.origins {
            let _ = writeln!(
                w,
                "- Preparation origin: {}:{}:{} (declared context)",
                origin.change_id, origin.observation, origin.generation
            );
        }
    }
    if let Some(view) = &report.forge_view {
        let _ = writeln!(w, "\n{}", crate::forge_view::render(view).trim_end());
    }
    if let Some(forge) = &report.forge {
        let _ = writeln!(w, "\n## Forge\n");
        let _ = writeln!(w, "- Projection: {}", forge.projection);
        for diagnostic in &forge.diagnostics {
            let _ = writeln!(
                w,
                "- Forge diagnostic `{}` at `{}`: {}",
                diagnostic.kind, diagnostic.event_id, diagnostic.message
            );
        }
        for observation in &forge.observations {
            let d = &observation.document;
            let _ = writeln!(w, "- Observation `{}`: read `{}` at {}; coverage {:?}; {} generations; {} content references", observation.event_id, d.read_id, d.read_at, d.coverage.overall.state, d.generations.len(), d.contents().count());
            for g in &d.generations {
                let _ = writeln!(
                    w,
                    "  - Generation `{}`: {} `{}`, sha256 `{}`, predecessor `{}`",
                    g.generation_id,
                    g.kind,
                    g.node_id,
                    g.sha256,
                    g.predecessor.as_deref().unwrap_or("none")
                );
            }
        }
        if let Some(declared) = &forge.declared {
            let _ = writeln!(
                w,
                "- Declared: {} — base `{}`@`{}` ← head `{}`@`{}` (policy {})",
                declared.host,
                declared.base_repo,
                declared.base_ref,
                declared.head_repo,
                declared.head_ref,
                declared.policy
            );
        }
        if let Some(link) = &forge.link {
            let _ = writeln!(
                w,
                "- Link source: {}; acquisition: {}",
                link.acquisition,
                link.read_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
            let _ = writeln!(
                w,
                "- PR #{}: {} (observed head `{}`, resolved head `{}`)",
                link.pr_number,
                link.url,
                link.observed_head_sha,
                link.resolved_head_sha.as_deref().unwrap_or("null")
            );
            let _ = writeln!(w, "- Observed head match: {}", forge.observed_head_match);
            let _ = writeln!(w, "- Resolved head match: {}", forge.resolved_head_match);
        }
        if let Some(checks) = &forge.checks_record {
            let _ = writeln!(
                w,
                "- Checks source: {}; acquisition: {}",
                checks.acquisition,
                checks
                    .read_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
            let _ = writeln!(
                w,
                "- Check head: observed `{}`, resolved `{}`; applicable: {}",
                checks.observed_pr_head,
                checks.resolved_pr_head.as_deref().unwrap_or("null"),
                forge.checks_applicable
            );
        }
        let _ = writeln!(
            w,
            "- Checks: {}{}",
            forge.checks,
            forge
                .checks_detail
                .as_deref()
                .map(|detail| format!(" — {detail}"))
                .unwrap_or_default()
        );
        if let Some(pr_state) = &forge.pr_state {
            let _ = writeln!(
                w,
                "- Lifecycle source: {}; acquisition: {}",
                pr_state.acquisition,
                pr_state
                    .read_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
            let _ = writeln!(
                w,
                "- PR state: {} (observed head `{}`, resolved head `{}`)",
                pr_state.state,
                pr_state.observed_pr_head.as_deref().unwrap_or("null"),
                pr_state.resolved_pr_head.as_deref().unwrap_or("null")
            );
            if let Some(merge) = &pr_state.observed_merge_sha {
                let _ = writeln!(
                    w,
                    "- Merge: observed `{merge}`, resolved `{}`",
                    pr_state.resolved_merge_sha.as_deref().unwrap_or("null")
                );
            }
        }
        let _ = writeln!(
            w,
            "- Forge ready: {}",
            if forge.forge_ready { "yes" } else { "no" }
        );
        for caveat in &forge.caveats {
            let _ = writeln!(w, "  - caveat: {caveat}");
        }
        if let Some(awaiting) = &forge.awaiting_user {
            let _ = writeln!(
                w,
                "- **Awaiting user:** open PR {} at observed head `{}`, resolved head `{}`",
                awaiting.pr_url,
                awaiting.observed_head_sha,
                awaiting.resolved_head_sha.as_deref().unwrap_or("null")
            );
        }
    }

    if !report.review_map.is_empty() {
        let _ = writeln!(w, "\n## Review coverage\n");
        for row in &report.review_map {
            let attribution = if let Some(contributor) = &row.matched_contributor {
                format!(
                    " — non-independent: matches contributor {contributor} ({})",
                    row.contributors_source
                )
            } else if row.attribution_unknown {
                " — attribution unknown: nobody declared this identity".to_string()
            } else if row.is_author {
                " — non-independent".to_string()
            } else {
                String::new()
            };
            let _ = writeln!(
                w,
                "- {} last saw `{}`{}{}{}",
                row.reviewer,
                row.last_patchset,
                if row.covers_final {
                    " (covers the final patchset)"
                } else {
                    " (**stale**)"
                },
                attribution,
                format_args!(" [{} verdicts, {} findings]", row.verdicts, row.findings),
            );
        }
        for advisory in &report.advisories {
            let _ = writeln!(w, "- advisory ({}): {}", advisory.code, advisory.detail);
        }
    }

    if report.debt.is_some() || !report.audit_verdicts.is_empty() {
        let standing = report.debt.as_ref().map(|debt| debt.standing);
        let _ = writeln!(
            w,
            "\n## {}\n",
            if standing == Some(DebtStanding::Declared) && report.audit_verdicts.is_empty() {
                "Review debt"
            } else {
                "Post-integration audit"
            }
        );
        if let Some(debt) = &report.debt {
            let lead = match debt.standing {
                DebtStanding::Declared => "Declared, not yet integrated",
                DebtStanding::Owed => "Owed",
                DebtStanding::Discharged => "Owed (discharged)",
            };
            let _ = writeln!(w, "- {lead}: {} (declared by {})", debt.reason, debt.actor);
            if let Some(missing) = debt.missing {
                let _ = writeln!(w, "  - Missing: {}", missing.as_str());
            } else {
                let _ = writeln!(w, "  - Record: legacy");
            }
            let _ = writeln!(
                w,
                "  - Importance: {}",
                debt.importance.label(Some(&debt.event_id))
            );
            if let Some(production) = &debt.production {
                let _ = writeln!(w, "  - Produced: {}", debt_production_label(production));
            }
            if let Some(coverage) = &debt.coverage {
                if coverage.is_empty() {
                    let _ = writeln!(w, "  - Coverage: none");
                } else {
                    let _ = writeln!(w, "  - Coverage:");
                    for reviewer in coverage {
                        let _ = writeln!(w, "    - {}", debt_coverage_detail(reviewer));
                    }
                }
            }
            if let Some(read) = &debt.ineligible {
                let _ = writeln!(w, "  - Read: `{}`; {}", read.record.read, read.label());
                for later in &read.later_reads {
                    let _ = writeln!(w, "    - Later read: {}", later_read_label(later));
                }
            }
            let _ = writeln!(w, "  - Extent: {}", extent_label(debt.extent.as_ref()));
            for read in &debt.findings_reads {
                let _ = writeln!(w, "  - {}", read.label());
            }
            for read in &debt.partial_coverage {
                let _ = writeln!(w, "  - {}", read.label());
            }
            if let Some(discharged_by) = debt
                .discharged_by
                .as_ref()
                .filter(|_| debt.standing == DebtStanding::Discharged)
            {
                let _ = writeln!(
                    w,
                    "  - Discharged by: {}{}",
                    debt_coverage_detail(discharged_by),
                    match debt.discharge_extent {
                        Some("not-established") => "; extent: not established",
                        _ => "",
                    }
                );
            }
        }
        for audit in &report.audit_verdicts {
            if let Some(entry) = state.audit_tiebreak(audit) {
                let _ = writeln!(w, "- {}", entry.label());
            }
            let disposed: Vec<String> = inline_dispositions(&state.audit_findings, &audit.event_id)
                .map(|(finding_id, disposition)| {
                    format!("`{finding_id}` {}", disposition.status.as_str())
                })
                .collect();
            let _ = writeln!(
                w,
                "- {:?} at `{}` by {} ({}){}{}{}{}",
                audit.verdict,
                &audit.revision[..audit.revision.len().min(8)],
                audit.effective_author(),
                crate::coordinate::display_model(
                    None,
                    audit.model.as_deref(),
                    audit.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                ),
                audit
                    .extent
                    .as_ref()
                    .map(|extent| format!("; extent: {}", extent.label()))
                    .unwrap_or_default(),
                audit
                    .receipt
                    .as_ref()
                    .map(|receipt| format!("; {}", receipt_label(receipt)))
                    .unwrap_or_default(),
                if disposed.is_empty() {
                    String::new()
                } else {
                    format!("; disposes {}", disposed.join(", "))
                },
                audit
                    .body
                    .as_deref()
                    .map(|body| format!(" — {}", body.lines().next().unwrap_or_default()))
                    .unwrap_or_default()
            );
        }
    }

    let _ = writeln!(w, "\n## Integration\n");
    if report.integrate_ready() {
        let _ = writeln!(w, "- ready to integrate");
    } else {
        for b in report.blockers() {
            let _ = writeln!(w, "- blocker: {b:?}");
        }
    }

    out
}

/// Advisory review-coverage lines, printed after the ready/blocked verdict.
///
/// These are advisories by design. Blocking on thin coverage would refuse the
/// single-reviewer changes that make up most of the work, and an
/// orchestrator's review is a valid review unless a project's policy says
/// otherwise; the point is that nobody integrates without having been told.
/// An extent as a reader sees it, or that none was established.
fn extent_label(extent: Option<&crate::extent::Extent>) -> String {
    extent
        .map(crate::extent::Extent::label)
        .unwrap_or_else(|| "not established".into())
}

/// One line naming the identities the independence check compares on the
/// current review subject. Shown beside approval rejection and in check
/// output so a lead reading the refusal sees the exact sets that were compared,
/// without re-deriving them from snapshot events.
pub fn review_subject_line(report: &StatusReport) -> Option<String> {
    let subject = report.review_subject.as_ref()?;
    Some(review_subject_detail(subject))
}

/// One identity-comparison line for a review subject carried outside a full
/// status report, such as an integrated debt row in `catchup`.
pub fn review_subject_detail(subject: &crate::status::ReviewSubject) -> String {
    let contributors = subject.contributors.join(", ");
    format!(
        "review subject: `{}` compares reviewer against contributors [{}] ({})",
        subject.patchset_id, contributors, subject.basis,
    )
}

pub fn advisories(report: &StatusReport) {
    if report.advisories.is_empty() {
        return;
    }
    println!("\nAdvisories (never blocking):");
    for advisory in &report.advisories {
        println!("  {}: {}", advisory.code, advisory.detail);
    }
}

/// Detailed refusal text for `check` and `integrate`. Exit codes remain the
/// machine contract; this text tells a human or executor how to recover.
/// The headline names every blocker, and each blocker's detail precedes the
/// next step, so a reader who keeps any one line of it still learns why.
pub fn blocker_explanation(state: &ChangeState, report: &StatusReport) -> String {
    let mut out = String::new();
    if !report.obsolete_provisional_ancestry.is_empty() {
        let _ = writeln!(out, "publication head {:?} contains provisional merges {}; replay onto accepted authority history with arc rebase {} --verify, then record a new patchset and fresh review or debt", report.current_head, report.obsolete_provisional_ancestry.join(", "), state.change_id);
    }
    if report.replay_snapshot_required {
        let _ = writeln!(out, "a provisional ancestry substitution requires a new patchset: arc snapshot {} --verify, then fresh review or explicit debt", state.change_id);
    }
    let titles = report
        .blockers()
        .iter()
        .map(|blocker| blocker_title(*blocker))
        .collect::<Vec<_>>();
    if titles.is_empty() {
        let _ = writeln!(out, "Cannot integrate {}", state.change_id);
    } else {
        let _ = writeln!(
            out,
            "Cannot integrate {}: {}",
            state.change_id,
            titles.join("; ")
        );
    }
    let _ = writeln!(out);

    for (index, blocker) in report.blockers().iter().enumerate() {
        let _ = writeln!(out, "Blocker {}: {}", index + 1, blocker_title(*blocker));
        match blocker {
            Blocker::IntegrationMode => {
                let _ = writeln!(
                    out,
                    "  - {}",
                    report
                        .integration_mode_refusal
                        .as_deref()
                        .unwrap_or("integration mode refused")
                );
            }
            Blocker::Closed => {
                let _ = writeln!(out, "  - Change is already closed");
            }
            Blocker::LandingPending => {
                let attempt = report.pending_landing.as_deref().unwrap_or("?");
                let _ = writeln!(
                    out,
                    "  - landing {attempt} holds this change; finish it with `arc land --recover \
                     {attempt}`"
                );
            }
            Blocker::LandsWith => {
                if let Some(lands_with) = &report.lands_with {
                    let _ = writeln!(
                        out,
                        "  - {}",
                        crate::commands::land::describe_block(&state.change_id, lands_with)
                    );
                }
            }
            Blocker::BranchMissing => {
                let _ = writeln!(out, "  - Branch `{}` is missing", state.branch);
            }
            Blocker::TargetUnreadable => {
                let _ = writeln!(
                    out,
                    "  - Target branch `{}` cannot be resolved, so the gate and policy \
                     declarations the change is judged by could not be read",
                    state.target_branch
                );
            }
            Blocker::ForkBranch => {
                // The refusal names the change's branch, not the directory the
                // caller stands in. The report carries the fork; the branch
                // stands in as the slug only if a report somehow reached here
                // without it.
                let slug = report.fork.as_deref().unwrap_or(state.branch.as_str());
                let _ = writeln!(
                    out,
                    "  - {}",
                    crate::commands::fork::integrate_refusal(&state.branch, slug)
                );
            }
            Blocker::Iterating => {
                let _ = writeln!(
                    out,
                    "  - change declares it is iterating; clear it with `arc iterating {} --off`",
                    state.change_id
                );
            }
            Blocker::BlockedByChanges => {
                for dependency in report
                    .blocker_status
                    .blockers_ready
                    .iter()
                    .filter(|dependency| {
                        !dependency.integrated
                            && !report
                                .provisional_prerequisites
                                .iter()
                                .any(|reference| reference.change_id == dependency.change_id)
                    })
                {
                    let _ = writeln!(
                        out,
                        "  - {} (`{}`): {}{}",
                        dependency.slug,
                        dependency.change_id,
                        dependency.status,
                        dependency
                            .recovery
                            .as_deref()
                            .map(|recovery| format!(" — {recovery}"))
                            .unwrap_or_default()
                    );
                }
            }
            Blocker::ReservedIdentity => {
                if let Some(refusal) = &report.reserved_identity {
                    let _ = writeln!(out, "  - {refusal}");
                }
            }
            Blocker::NeedsRebase => {
                let _ = writeln!(
                    out,
                    "  - needs rebase: target {} conflicts or is not an ancestor of the approved head. {}",
                    state.target_branch, crate::integration::divergence_guidance(state, &state.target_branch)
                );
            }
            Blocker::MergedTreeUnevaluated => {
                let merged_short = report
                    .merged_tree
                    .as_deref()
                    .map(short_revision)
                    .unwrap_or("unknown");
                let _ = writeln!(
                    out,
                    "  - merging into {} would ship prospective merged tree {merged_short}, which \
                     no required gate has run against",
                    state.target_branch
                );
                if let Some(head_tree) = report.head_tree.as_deref() {
                    let passed_at_head: Vec<&str> = report
                        .gates
                        .iter()
                        .filter(|gate| {
                            gate.branch_head_evidence
                                .as_ref()
                                .is_some_and(|ev| ev.green)
                        })
                        .map(|gate| gate.name.as_str())
                        .collect();
                    if !passed_at_head.is_empty() {
                        let _ = writeln!(
                            out,
                            "  - branch-head tree {} passed ({}), but {} moved so prospective \
                             merged tree {merged_short} still needs verification",
                            short_revision(head_tree),
                            passed_at_head.join(", "),
                            state.target_branch
                        );
                    }
                }
                let _ = writeln!(
                    out,
                    "  - evaluate that merge with `arc verify --against {}`",
                    state.target_branch
                );
                let _ = writeln!(
                    out,
                    "  - the result is spent as soon as {} moves again, exactly as a verdict is",
                    state.target_branch
                );
            }
            Blocker::BlockingFindings => {
                for finding in report
                    .findings
                    .iter()
                    .filter(|finding| report.open_blocking_findings.contains(&finding.id))
                {
                    let missing_commit = finding
                        .resolution_commit_status
                        .as_ref()
                        .filter(|status| status.leaves_open())
                        .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  - `{}` [{:?}] {}{}{missing_commit}",
                        finding.id,
                        finding.severity,
                        finding.summary,
                        finding_era(finding, report)
                    );
                }
            }
            Blocker::NoValidApproval => {
                let source = report
                    .policy_sources
                    .get("policy.forbid_self_approval=true")
                    .map(|items| format!(" (declared by {})", items.join(", ")))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  - {}{source}",
                    report
                        .approval_rejection_reason
                        .as_deref()
                        .unwrap_or("Current head has no valid approval")
                );
                if let Some(line) = review_subject_line(report) {
                    let _ = writeln!(out, "  - {line}");
                }
            }
            Blocker::GatesNotGreen => {
                for error in &report.budget_errors {
                    let _ = writeln!(out, "  {error}");
                }
                for error in &report.gate_declaration_errors {
                    let _ = writeln!(out, "  {error}");
                }
                for gate in report.gates.iter().filter(|gate| !gate.green_at_head) {
                    let head_note = gate
                        .branch_head_evidence
                        .as_ref()
                        .filter(|ev| ev.green)
                        .map(|ev| {
                            format!(
                                " (passed at branch-head tree {}, {})",
                                short_revision(&ev.tree),
                                ev.event_id
                            )
                        })
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  - Gate `{}` is not green at {}: {}{head_note}{}",
                        gate.name,
                        gate_scope(gate),
                        gate.not_green_reason().unwrap_or_default(),
                        gate_declaration_suffix(gate)
                    );
                }
                let _ = writeln!(
                    out,
                    "  Gates evaluated: those {}'s .arc/gates.toml declares, plus any {}'s adds",
                    state.target_branch, state.branch
                );
            }
            Blocker::AcceptanceProbesNotGreen => {
                for probe in report
                    .probes
                    .iter()
                    .filter(|probe| !probe.discriminating_at_head)
                {
                    if probe.undischargeable {
                        let _ = writeln!(
                            out,
                            "  - Probe `{}` cannot discharge: {}. Record a brief based on the \
                             revision the work started from",
                            probe.name,
                            undischargeable_reason(probe)
                        );
                        continue;
                    }
                    let _ = writeln!(
                        out,
                        "  - {}",
                        probe_blocker_line(&state.change_id, probe, true)
                    );
                }
            }
            Blocker::SiblingsUnchanged => {
                if let Some(siblings) = &report.siblings {
                    if let Some(error) = &siblings.error {
                        let _ = writeln!(
                            out,
                            "  - enforced `siblings` contract could not be evaluated: {error}; \
                             repair the git repository or update the brief's `siblings` block with a cause"
                        );
                    }
                    for path in &siblings.missing_changed {
                        let _ = writeln!(
                            out,
                            "  - declared `changed` sibling `{path}` was not touched in the \
                             current patchset's own diff; touch `{path}` and \
                             snapshot, or update the brief's `siblings` block with a cause"
                        );
                    }
                }
            }
            Blocker::SiblingsExcluded => {
                if let Some(siblings) = &report.siblings {
                    if let Some(error) = &siblings.error {
                        let _ = writeln!(
                            out,
                            "  - enforced `siblings` exclusions could not be evaluated: {error}; \
                             repair the git repository or revise the brief (`arc brief {}`)",
                            state.change_id
                        );
                    }
                    for entry in &siblings.excluded_touched {
                        let _ = writeln!(
                            out,
                            "  - excluded sibling {} was touched in the current patchset's own diff; \
                             revert the out-of-scope edit and snapshot, or revise the brief (`arc brief {}`)",
                            entry.format_markdown(),
                            state.change_id
                        );
                    }
                }
            }
            Blocker::ItemsUnproved => {
                if let Some(error) = &report.proof_check_error {
                    let _ = writeln!(
                        out,
                        "  - local journal could not be resolved or read, so proof-required \
                         progress items cannot be verified: {error}; repair or restore read \
                         access (try `arc journal doctor`)"
                    );
                }
                for item in &report.unproved_items {
                    let _ = writeln!(
                        out,
                        "  - `{}:{}` ({}) requires a covering, discriminating acceptance probe; \
                         declare one with `arc brief {} --probe <name>=<command> --for {}:{}` \
                         and discharge it at base and head",
                        item.topic, item.item, item.title, state.change_id, item.topic, item.item
                    );
                }
            }
            Blocker::HoldActive => {
                for hold in &report.holds {
                    let _ = writeln!(
                        out,
                        "  - hold `{}` by {}: {}",
                        hold.hold_event_id, hold.held_by, hold.reason
                    );
                }
            }
        }
        let _ = writeln!(out);
    }
    let notes = declaration_notes(report);
    if !notes.is_empty() {
        let _ = writeln!(out, "{notes}");
    }
    let _ = writeln!(out, "Next step: {}", next_step(report));
    out.push_str(&crate::guide::blocker_pointers(report.blockers()));
    out
}

/// `next_action` as its reader acts on it: a command with the change filled
/// in, or an instruction where no single command does it, followed by the
/// code in parentheses. Every human `Next step:` line is this; JSON carries
/// the code alone. A code without a rendering prints as itself.
pub fn next_step(report: &StatusReport) -> String {
    let code = report.next_action.as_str();
    let change = report.change_id.as_str();
    let review = format!("arc review {change} --verdict <verdict>");
    // An approval rejection is its own code: the policy's reason, which
    // already says what is wrong, so only the command follows it.
    if report.approval_rejection_reason.as_deref() == Some(code) {
        if report.verdict_contested {
            return format!("{code}: {review}");
        }
        return format!("{code}; ask a reviewer independent of the contributors to run: {review}");
    }
    let external = format!(
        "arc rounds external verdict {change} --verdict <verdict> --decided-by <who> --reference <ref> --revision <revision>"
    );
    let step = match code.split_once(':').unwrap_or((code, "")) {
        ("snapshot_replayed_head", _) => format!("arc snapshot {change} --verify; obtain fresh review or declare debt for the recorded patchset"),
        ("replay_provisional_ancestry", _) => format!("in the change checkout: git rebase {}; arc snapshot {change} --verify; obtain fresh review or debt", crate::context::shell_quote(&report.target_branch)),
        ("check_provisional", _) => format!("arc check {change} --provisional; acquire authority only through the replica offer protocol"),
        ("repair_gate_budgets", _) => "repair the declared gate budgets and total; arc guide gates".into(),
        ("inspect_gate_budget", gate) => format!("arc gates over {change} --gate {gate}; fix the cost, then arc verify {change} --gate {gate} --rerun"),
        ("none", "closed") => "nothing; the change is closed".to_string(),
        ("restore_branch", _) => match &report.latest_patchset {
            Some(patchset) => format!(
                "recreate branch {branch} at its newest patchset: git branch {branch} {}",
                patchset.head,
                branch = report.branch
            ),
            None => format!("recreate branch {}", report.branch),
        },
        ("restore_target", target) => format!(
            "restore target branch {target}; the change is judged by the declarations on it"
        ),
        ("recover_landing", attempt) => format!("arc land --recover {attempt}"),
        ("land_together", _) | ("withdraw_lands_with", _) => report
            .lands_with
            .as_ref()
            .map(|lands_with| lands_with.remedy(change))
            .unwrap_or_else(|| format!("arc land --together {change}")),
        ("repair_blockers", _) => {
            let withdrawals: String = dependencies_with_status(report, "wedged")
                .map(|dependency| format!(" --remove-blocked-by {dependency}"))
                .collect();
            format!(
                "withdraw the prerequisite closed without integrating, or name its replacement with --blocked-by: arc metadata {change}{withdrawals}"
            )
        }
        ("wait_for", _) => {
            let open = dependencies_with_status(report, "open").collect::<Vec<_>>();
            let waiting = if open.is_empty() {
                "the prerequisites".to_string()
            } else {
                open.join(", ")
            };
            format!("wait for {waiting} to integrate; arc is-blocked {change} --json reports them")
        }
        ("reauthor", commit) => format!(
            "commit {commit}: {}, then: arc snapshot {change}",
            crate::git_health::REAUTHOR
        ),
        ("rebase", _) => format!("arc rebase {change}"),
        ("snapshot", _) => format!("arc snapshot {change}"),
        ("triage_round_limit", _) => {
            let growth = if report.scope_growth_tripped() { " and scope growth threshold" } else { "" };
            format!("review round limit{growth} reached. The lead should run arc findings {change} and decide whether to narrow the repair, defer findings or extend the limit with arc rounds limit {change} <N|unlimited>")
        }
        ("triage_scope_growth", _) => format!(
            "scope growth threshold reached. The lead should run arc findings {change}, inspect the diff and decide whether to narrow the repair or revise the brief and run arc snapshot {change}"
        ),
        ("resolve_findings", _) => {
            let finding = report
                .open_blocking_findings
                .first()
                .map_or("<finding>", String::as_str);
            format!(
                "address blocking finding {finding}, then: arc resolve {change} {finding} --status resolved"
            )
        }
        ("release_hold", hold) => format!("arc hold {change} --release {hold}"),
        ("run_gate", gate) => format!("arc verify {change} --gate {gate}"),
        ("clean_worktree", gate) => format!(
            "commit or discard the worktree's uncommitted edits, then: arc verify {change} --gate {gate}"
        ),
        ("verify_against", target) => format!("arc verify {change} --against {target}"),
        ("run_probe", name) => match report.probes.iter().find(|probe| probe.name == name) {
            Some(probe) if probe.undischargeable => undischargeable_probe_step(report, probe),
            Some(probe) if probe.baseline_inconclusive_reason.is_some() => {
                match probe.baseline_inconclusive_reason.as_deref() {
                    Some("zero-tests") => format!(
                        "probe `{name}` baseline was inconclusive (zero-tests) at {}: overlay its \
                         test file with `arc brief {change} --probe-overlay {name}=<test-path> \
                         --cause-note <reason>` (or use a behavioral probe that runs against base), \
                         then rerun `arc verify {change} --probe {name} --probe-phase baseline`",
                        probe.baseline_revision
                    ),
                    Some("base-compile-error") => format!(
                        "probe `{name}` baseline was inconclusive (base-compile-error) at {}: \
                         overlaid test did not compile/import against base; update the probe to a \
                         behavioral check that compiles and runs against base",
                        probe.baseline_revision
                    ),
                    Some(reason) => format!(
                        "probe `{name}` baseline was inconclusive ({reason}) at {}: rerun \
                         `arc verify {change} --probe {name} --probe-phase baseline`",
                        probe.baseline_revision
                    ),
                    None => unreachable!(),
                }
            }
            Some(probe)
                if probe.baseline_result == "pass" && probe.baseline_timeout_failure.is_none() =>
            {
                format!(
                    "probe `{name}` passed at base {} (cannot discriminate; standing regression \
                     suites belong in `arc verify --command` or `.arc/gates.toml`): \
                     arc brief {change} --withdraw-probe {name} --cause-note <reason>",
                    probe.baseline_revision
                )
            }
            Some(probe)
                if probe.baseline_result != "fail"
                    || probe.baseline_timeout_failure.is_some()
                    || probe
                        .baseline_budget
                        .as_ref()
                        .is_some_and(|budget| !budget.accepted()) =>
            {
                format!(
                    "with {} checked out in the change's worktree: arc verify {change} --probe {name} --probe-phase baseline",
                    probe.baseline_revision
                )
            }
            _ => format!("arc verify {change} --probe {name}"),
        },
        ("repair_siblings", _) => format!(
            "repair the git diff or update the brief's `siblings` block with a cause: \
             arc brief {change} --cause-note \"...\" --body-file <file>"
        ),
        ("touch_sibling", path) => format!(
            "touch declared `changed` sibling `{path}` and run arc snapshot {change}, \
             or update the brief's `siblings` block with a cause"
        ),
        ("revert_excluded_sibling", path) => format!(
            "revert out-of-scope edit to excluded sibling `{path}` and run arc snapshot {change}, \
             or revise the brief with a cause: arc brief {change} --cause-note \"...\" --body-file <file>"
        ),
        ("repair_journal", _) => {
            "repair or restore read access to this project's journal so proof-required items can be checked (try `arc journal doctor`)".into()
        }
        ("prove_item", target) => format!(
            "bind and discharge a discriminating probe for `{target}`: \
             arc brief {change} --probe <name>=<command> --for {target}"
        ),
        ("declare_debt", _) => {
            format!("arc debt {change} --reason \"<what was read and what review is owed>\"")
        }
        ("iterating", "clear") => format!("arc iterating {change} --off"),
        ("external_changes_requested", _) => format!(
            "address the external reviewer's requested changes, then record their next decision: {external}"
        ),
        ("external_rejected", _) => format!(
            "revise what the external reviewer rejected, then record their next decision: {external}"
        ),
        ("comment-only", _) => format!(
            "address the comment-only verdict, record any new commits with arc snapshot {change}, then ask for a fresh verdict: {review}"
        ),
        ("changes-requested", _) => format!(
            "address the requested changes, record them with arc snapshot {change}, then ask for a fresh verdict: {review}"
        ),
        ("await_receiver", _) => {
            format!("send the change to its receiver, then record their decision: {external}")
        }
        ("integrate", _) if report.integration_mode == crate::integration::Mode::Provisional => format!("arc land {change} --provisional{}", report.provisional_staging_destination.as_ref().map(|branch| format!(" --into {}", crate::context::shell_quote(branch))).unwrap_or_default()),
        ("integrate", _) => format!("arc land {change}"),
        ("request_review", _) => {
            format!("ask a reviewer independent of the contributors to run: {review}")
        }
        _ => return code.to_string(),
    };
    format!("{step} ({code})")
}

/// The recovery for a probe its patchset's brief cannot discharge. A patchset
/// binds the brief that is latest when it is recorded, so the brief version a
/// probe can fail at comes first and the snapshot that binds it second. Once
/// a later version exists, that snapshot is all that remains, so a recovery
/// stopped between the two resumes rather than recording another version.
fn undischargeable_probe_step(report: &StatusReport, probe: &crate::status::ProbeStatus) -> String {
    let change = report.change_id.as_str();
    let bound = probe.brief_version;
    let (contributors, note) = match contributor_arguments(report) {
        Ok(arguments) => (arguments, String::new()),
        Err(identity) => (
            "--contributors=<contributors>".to_string(),
            format!(
                ", with <contributors> chosen by hand: {identity:?} has no exact --contributors spelling, since the flag splits on commas and trims each name"
            ),
        ),
    };
    let snapshot = format!("arc snapshot {change} {contributors}");
    // Binding a later brief discharges nothing unless that brief is one the
    // probe can fail at.
    let later = report
        .brief
        .as_ref()
        .filter(|brief| {
            brief.version > bound
                && crate::status::probe_base_dischargeable(
                    brief.base_revision.as_deref(),
                    &probe.final_revision,
                )
        })
        .map(|brief| brief.version);
    if let Some(latest) = later {
        return format!("snapshot to bind the patchset to brief v{latest}{note}: {snapshot}");
    }
    format!(
        "as lead, record a brief based on the revision the work started from, redeclaring v{bound}'s probes, and snapshot to bind the patchset to it{note}: arc brief {change} --body-file <file> --base <revision the work started from> --cause-note \"<why v{bound} could not discharge its probes>\" --probes-json {} && {snapshot}",
        redeclared_probes(report)
    )
}

/// The latest patchset's effective contributors as `--contributors=`
/// arguments: its recorded set when nonempty, otherwise its effective author.
/// A snapshot that rebinds the same head to a later brief records the same
/// work, so it declares the same hands, which is also what a live claim held
/// by another actor requires of it.
///
/// Each identity is its own `--contributors=` argument, so one that begins
/// with `-` stays a value. The flag splits on commas and trims each name, so
/// an identity holding a comma or edge whitespace has no exact spelling; the
/// error is that identity.
fn contributor_arguments(report: &StatusReport) -> Result<String, String> {
    let Some(patchset) = &report.latest_patchset else {
        return Ok("--contributors=<contributors>".to_string());
    };
    let identities = if patchset.contributors.is_empty() {
        vec![patchset.effective_author()]
    } else {
        patchset.contributors.iter().map(String::as_str).collect()
    };
    identities
        .into_iter()
        .map(|identity| {
            if identity.is_empty() || identity.contains(',') || identity.trim() != identity {
                Err(identity.to_string())
            } else {
                Ok(format!("--contributors={}", shell_word(identity)))
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|arguments| arguments.join(" "))
}

/// `value` as one shell word: bare when it holds nothing a shell interprets.
fn shell_word(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:@/+=,%".contains(c));
    if plain {
        value.to_string()
    } else {
        crate::context::shell_quote(value)
    }
}

/// The patchset's brief's probes as a shell-quoted `--probes-json` argument.
/// A brief version declares only the probes it is given, so a version that
/// replaces an undischargeable one restates every probe or drops it.
fn redeclared_probes(report: &StatusReport) -> String {
    let probes: Vec<crate::model::AcceptanceProbe> = report
        .probes
        .iter()
        .map(|probe| crate::model::AcceptanceProbe {
            name: probe.name.clone(),
            command: probe.command.clone(),
            budget_ms: probe.declared_budget_ms,
            timeout_seconds: probe.declared_timeout_seconds,
            items: probe.items.clone(),
            overlay_paths: probe.overlay_paths.clone(),
        })
        .collect();
    let json = serde_json::to_string(&probes).unwrap_or_default();
    crate::context::shell_quote(&json)
}

fn dependencies_with_status<'a>(
    report: &'a StatusReport,
    status: &'a str,
) -> impl Iterator<Item = &'a str> {
    report
        .blocker_status
        .blockers_ready
        .iter()
        .filter(move |dependency| dependency.status == status)
        .map(|dependency| dependency.change_id.as_str())
}

/// The required gates that do not answer for the head, and why each does not.
///
/// It reads the same gate statuses readiness is decided from, so what it lists
/// is what `check` refuses for rather than a second opinion about the same
/// evidence.
pub fn gates_owed(report: &StatusReport) -> String {
    let mut out = String::new();
    if report.gates.is_empty() {
        let _ = writeln!(
            out,
            "gates: no gates declared for profile {}; nothing was evaluated",
            report.profile
        );
        return out;
    }
    let owed: Vec<&GateStatus> = report
        .gates
        .iter()
        .filter(|gate| !gate.green_at_head)
        .collect();
    if owed.is_empty() {
        if let Some(tree) = report
            .gates
            .first()
            .and_then(|gate| gate.evaluated_tree.as_deref())
        {
            let _ = writeln!(
                out,
                "gates: every required gate is green at merged tree {}",
                short_revision(tree)
            );
        } else {
            let _ = writeln!(out, "gates: every required gate is green at head");
        }
        return out;
    }
    let _ = writeln!(out, "gates owed:");
    for gate in owed {
        let head_note = gate
            .branch_head_evidence
            .as_ref()
            .filter(|ev| ev.green)
            .map(|ev| {
                format!(
                    " (passed at branch-head tree {}, {})",
                    short_revision(&ev.tree),
                    ev.event_id
                )
            })
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  - `{}` at {}: {}{head_note}{}",
            gate.name,
            gate_scope(gate),
            gate.not_green_reason().unwrap_or_default(),
            gate_declaration_suffix(gate)
        );
    }
    out
}

fn blocker_title(blocker: Blocker) -> &'static str {
    match blocker {
        Blocker::IntegrationMode => "integration mode refused",
        Blocker::Closed => "change closed",
        Blocker::BranchMissing => "branch missing",
        Blocker::TargetUnreadable => "target declarations unreadable",
        Blocker::ForkBranch => "change sits on fork work",
        Blocker::Iterating => "change is iterating",
        Blocker::BlockedByChanges => "prerequisite changes unresolved",
        Blocker::LandingPending => "a landing attempt is pending",
        Blocker::LandsWith => "must land together",
        Blocker::ReservedIdentity => "commit with a reserved-domain address",
        Blocker::NeedsRebase => {
            "target branch requires rebase under the selected integration shape"
        }
        Blocker::MergedTreeUnevaluated => "merged tree has no gate evidence",
        Blocker::BlockingFindings => "open blocking findings",
        Blocker::NoValidApproval => "missing or stale approval",
        Blocker::GatesNotGreen => "required gates not green",
        Blocker::AcceptanceProbesNotGreen => "acceptance probes not discriminating",
        Blocker::SiblingsUnchanged => "declared changed siblings untouched",
        Blocker::SiblingsExcluded => "excluded siblings touched",
        Blocker::ItemsUnproved => "proof-required progress items unproved",
        Blocker::HoldActive => "hold active",
    }
}

/// One coverage entry as `<reviewer>@<effort> [route <v>]`. A coordinate the
/// record does not carry is left out rather than filled in.
fn debt_coverage_label(coverage: &DebtCoverage) -> String {
    let mut label = coverage.reviewer.clone();
    if crate::coordinate::model_recorded(coverage.model.as_deref(), coverage.session.as_deref()) {
        if let Some(effort) = &coverage.effort {
            label.push('@');
            label.push_str(effort);
        }
    }
    label
}

/// One coverage entry with its validated model label.
fn debt_coverage_detail(coverage: &DebtCoverage) -> String {
    format!(
        "{} ({})",
        debt_coverage_label(coverage),
        crate::coordinate::display_model(
            None,
            coverage.model.as_deref(),
            coverage.session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        )
    )
}

/// One production identity as `<actor>@<effort>`, read the way every other
/// identity comparison reads one: the subject when a lead acted for somebody.
pub(crate) fn debt_identity_label(identity: &DebtIdentity) -> String {
    if !crate::coordinate::model_recorded(identity.model.as_deref(), identity.session.as_deref())
        || crate::coordinate::actor_defect(identity.effective_actor()).is_some()
    {
        return crate::coordinate::display_model(
            identity.harness.as_deref(),
            identity.model.as_deref(),
            identity.session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        );
    }
    match &identity.effort {
        Some(effort) => format!("{}@{effort}", identity.effective_actor()),
        None => identity.effective_actor().to_string(),
    }
}

/// How the work was produced, as `planned by <planner> (brief v<n>),
/// implemented by <implementer>`, then the orchestrator and integrator when
/// the ledger records them. Unbriefed work names only its implementer.
pub(crate) fn debt_production_label(production: &DebtProduction) -> String {
    let mut parts = Vec::new();
    if let Some(planner) = &production.planner {
        let version = production
            .brief_version
            .map(|version| format!(" (brief v{version})"))
            .unwrap_or_default();
        parts.push(format!(
            "planned by {}{version}",
            debt_identity_label(planner)
        ));
    }
    parts.push(format!(
        "implemented by {}",
        debt_identity_label(&production.implementer)
    ));
    let mut label = match production.trailer_note() {
        Some(note) => format!("{} ({note})", parts.join(", ")),
        None => parts.join(", "),
    };
    if let Some(orchestrator) = &production.orchestrator {
        label.push_str(&format!(
            ", orchestrated by {}",
            debt_identity_label(orchestrator)
        ));
    }
    if let Some(integrator) = &production.integrator {
        label.push_str(&format!(
            ", integrated by {}",
            debt_identity_label(integrator)
        ));
    }
    label
}

/// One audit that left an `ineligible-review` obligation open, as the
/// reviewer and model it recorded.
pub fn later_read_label(later: &crate::state::LaterRead) -> String {
    format!(
        "audit `{}` by {} ({})",
        later.event_id,
        later.reviewer,
        crate::coordinate::display_model(
            None,
            later.model.as_deref(),
            later.session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        )
    )
}

/// One obligation as a line: what kind of deficit, who produced the work it
/// covers, and what review that work did have. A coordinate the record does
/// not carry is left out rather than filled in.
pub fn debt_line(
    missing: Option<DebtMissing>,
    production: Option<&DebtProduction>,
    coverage: Option<&[DebtCoverage]>,
    ineligible: Option<&crate::state::DebtRead>,
) -> String {
    let mut line = format!(
        "debt: {}",
        missing.map(DebtMissing::as_str).unwrap_or("unversioned")
    );
    if let Some(production) = production {
        let _ = write!(line, "; {}", debt_production_label(production));
    }
    if let Some(coverage) = coverage.filter(|entries| !entries.is_empty()) {
        let _ = write!(
            line,
            "; coverage: {}",
            coverage
                .iter()
                .map(debt_coverage_label)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let Some(read) = ineligible {
        let _ = write!(line, "; {}", read.label());
    }
    line
}

/// One chronological log line for a ledger event:
/// `<ts>  <actor>@<harness> (<model>)  <event-type>  <summary>`, with the
/// missing and defective models marked as unrecorded.
pub fn event_line(event: &Event) -> String {
    let (kind, summary) = event_kind_summary(&event.payload);
    if summary.is_empty() {
        format!("{}  {kind}", event_prefix(event))
    } else {
        format!("{}  {kind}  {summary}", event_prefix(event))
    }
}

/// The `<ts>  <actor>@<harness> (<model>)` half of a log line, shared by
/// events and by the facts an event carries inside it. The model annotation
/// distinguishes coordinates from missing and defective recorded values.
fn event_prefix(event: &Event) -> String {
    let ts = event.created_at.format("%Y-%m-%dT%H:%M:%SZ");
    let actor = match &event.on_behalf_of {
        Some(subject) => format!("{} (for {subject})", event.actor),
        None => event.actor.clone(),
    };
    let producer = crate::coordinate::display_model(
        event.harness.as_deref(),
        event.model.as_deref(),
        event.session.as_deref(),
        crate::coordinate::ModelStyle::Annotation,
    );
    let source = event
        .model_provenance
        .model_source
        .map(|source| format!(" source: {}", source.as_str()))
        .unwrap_or_default();
    let observation = event
        .model_provenance
        .model_observation
        .as_ref()
        .map(|obs| format!("; {}", obs.line(event.session.as_deref())))
        .unwrap_or_default();
    let disagreement = event
        .model_provenance
        .model_disagreement
        .as_ref()
        .map(|mismatch| {
            format!(
                "; declared: {}, observed: {}",
                crate::coordinate::display_model(
                    None,
                    Some(&mismatch.declared),
                    event.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                ),
                crate::coordinate::display_model(
                    None,
                    Some(&mismatch.observed),
                    event.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                )
            )
        })
        .unwrap_or_default();
    let unavailable = event
        .model_provenance
        .model_unavailable
        .as_ref()
        .filter(|unavailable| unavailable.should_warn_stderr())
        .map(|unavailable| format!("; {}", unavailable.log_line()))
        .unwrap_or_default();
    let provenance = one_line(&format!("{source}{observation}{disagreement}{unavailable}"));
    format!("{ts}  {actor}@{producer}{provenance}")
}

/// Which patchset a finding predates, when it is not the one under review.
///
/// A blocking-findings count saturates by the second round and gates nothing
/// after that, so the useful distinction is between what was raised against
/// what is about to ship and what was carried in from an earlier round.
fn finding_era(finding: &crate::status::FindingSummary, report: &StatusReport) -> String {
    let Some(latest) = report.latest_patchset.as_ref() else {
        return String::new();
    };
    match finding.patchset_id.as_deref() {
        Some(filed_against) if filed_against == latest.id => String::new(),
        Some(filed_against) => format!(" (against {filed_against})"),
        // Filed before anything was snapshotted, so it predates every
        // patchset rather than answering the one under review.
        None => " (raised before the first patchset)".to_string(),
    }
}

/// Log lines for findings carried inside another event. A review batch files
/// findings as part of its verdict, so without these the same object renders
/// only when it was filed standalone — and the batch is the path review loops
/// use.
pub fn nested_finding_lines(event: &Event) -> Vec<String> {
    let (findings, kind) = match &event.payload {
        Payload::VerdictRecorded { findings, .. } => (findings, "finding-added"),
        Payload::AuditVerdictRecorded { findings, .. } => (findings, "audit-finding-added"),
        Payload::ExternalVerdictRecorded { findings, .. } => {
            return findings
                .iter()
                .map(|finding| {
                    format!(
                        "{}  external-finding-added  {} [{}{:?}] {}",
                        event_prefix(event),
                        finding.finding_id,
                        if finding.blocking { "blocking/" } else { "" },
                        finding.severity,
                        finding.summary
                    )
                })
                .collect();
        }
        _ => return Vec::new(),
    };
    // Each line carries the same prefix an event line does, because these are
    // the same facts recorded by the same actor at the same moment — only the
    // ledger packs them into one event.
    findings
        .iter()
        .map(|finding| {
            format!(
                "{}  {kind}  {} [{}{:?}] {}",
                event_prefix(event),
                finding.finding_id,
                if finding.blocking { "blocking/" } else { "" },
                finding.severity,
                finding.summary
            )
        })
        .collect()
}

/// Why a declared probe has no revision pair that could discharge it.
fn undischargeable_reason(probe: &crate::status::ProbeStatus) -> &'static str {
    if probe.baseline_revision.is_empty() {
        "its brief records no base revision, so there is nothing for it to fail at"
    } else {
        "its brief's base is the head under review, so no run produces both a Fail and a Pass"
    }
}

fn probe_bounds_suffix(budget_ms: Option<u64>, timeout_seconds: Option<u64>) -> String {
    let mut parts = Vec::new();
    if let Some(ms) = budget_ms {
        parts.push(format!("budget {}", crate::gate_budget::duration(ms)));
    }
    if let Some(seconds) = timeout_seconds {
        parts.push(format!(
            "timeout {}",
            crate::commands::format_duration(seconds)
        ));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(", "))
    }
}

fn probe_phase_detail(
    result: &str,
    run_ms: Option<u64>,
    timeout_failure: Option<crate::status::ProbeTimeoutFailure>,
    budget: Option<&crate::gate_budget::BudgetJudgement>,
    inconclusive_reason: Option<&str>,
    overlaid_paths: &[String],
) -> String {
    let overlay_suffix = if overlaid_paths.is_empty() {
        String::new()
    } else {
        format!(" [overlay: {}]", overlaid_paths.join(", "))
    };
    if let Some(reason) = inconclusive_reason {
        let base = match run_ms {
            Some(ms) => format!("{result} ({reason}, {})", crate::gate_budget::duration(ms)),
            None => format!("{result} ({reason})"),
        };
        return format!("{base}{overlay_suffix}");
    }
    if let Some(failure) = timeout_failure {
        let base = match failure {
            crate::status::ProbeTimeoutFailure::TimedOut => match run_ms {
                Some(ms) => format!(
                    "{result} (timed out, ran {})",
                    crate::gate_budget::duration(ms)
                ),
                None => format!("{result} (timed out)"),
            },
            crate::status::ProbeTimeoutFailure::ExceededLiveTimeout {
                run_ms,
                timeout_seconds,
            } => format!(
                "{result} (exceeded timeout, ran {} of {})",
                crate::gate_budget::duration(run_ms),
                crate::commands::format_duration(timeout_seconds)
            ),
            crate::status::ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds } => {
                format!(
                    "{result} (unmeasured for timeout {})",
                    crate::commands::format_duration(timeout_seconds)
                )
            }
        };
        return format!("{base}{overlay_suffix}");
    }
    let base = match budget {
        Some(judgement) => match judgement.verdict {
            crate::gate_budget::BudgetVerdict::OverBudget => {
                let ran = judgement
                    .run_ms
                    .or(run_ms)
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                let limit = judgement
                    .budget_ms
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                format!("{result} (over budget, ran {ran} of {limit})")
            }
            crate::gate_budget::BudgetVerdict::Unmeasured => {
                let limit = judgement
                    .budget_ms
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                format!("{result} (unmeasured for budget {limit})")
            }
            crate::gate_budget::BudgetVerdict::Excused => {
                let ran = judgement
                    .run_ms
                    .or(run_ms)
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                let note = crate::gate_budget::acceptance_line(judgement)
                    .unwrap_or_else(|| "accepted over budget".into());
                format!("{result} ({ran}; {note})")
            }
            _ => match run_ms {
                Some(ms) => format!("{result} ({})", crate::gate_budget::duration(ms)),
                None => result.to_string(),
            },
        },
        None => match run_ms {
            Some(ms) => format!("{result} ({})", crate::gate_budget::duration(ms)),
            None => result.to_string(),
        },
    };
    format!("{base}{overlay_suffix}")
}

fn probe_budget_failure(
    phase: &str,
    judgement: Option<&crate::gate_budget::BudgetJudgement>,
) -> Option<String> {
    let judgement = judgement?;
    if judgement.accepted() {
        return None;
    }
    let limit = judgement
        .budget_ms
        .map(crate::gate_budget::duration)
        .unwrap_or_else(|| "?".into());
    Some(match judgement.verdict {
        crate::gate_budget::BudgetVerdict::OverBudget => {
            let ran = judgement
                .run_ms
                .map(crate::gate_budget::duration)
                .unwrap_or_else(|| "?".into());
            format!("{phase} over budget (ran {ran} of {limit})")
        }
        crate::gate_budget::BudgetVerdict::Unmeasured => {
            format!("{phase} unmeasured for budget {limit}")
        }
        _ => format!("{phase} budget refused"),
    })
}

fn probe_timeout_blocker_reason(
    phase: &str,
    failure: crate::status::ProbeTimeoutFailure,
) -> Option<String> {
    match failure {
        crate::status::ProbeTimeoutFailure::TimedOut => None,
        crate::status::ProbeTimeoutFailure::ExceededLiveTimeout {
            run_ms,
            timeout_seconds,
        } => Some(format!(
            "{phase} exceeded timeout (ran {} of {})",
            crate::gate_budget::duration(run_ms),
            crate::commands::format_duration(timeout_seconds)
        )),
        crate::status::ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds } => {
            Some(format!(
                "{phase} unmeasured for timeout {}",
                crate::commands::format_duration(timeout_seconds)
            ))
        }
    }
}

fn probe_blocker_line(
    change_id: &str,
    probe: &crate::status::ProbeStatus,
    capitalized: bool,
) -> String {
    let label = if capitalized { "Probe" } else { "probe" };
    let baseline_killed = matches!(
        probe.baseline_timeout_failure,
        Some(crate::status::ProbeTimeoutFailure::TimedOut)
    );
    let final_killed = matches!(
        probe.final_timeout_failure,
        Some(crate::status::ProbeTimeoutFailure::TimedOut)
    );
    let mut specific_issues = Vec::new();
    if baseline_killed {
        specific_issues.push(format!(
            "baseline timed out at `{}`",
            probe.baseline_revision
        ));
    } else if probe.baseline_result == "fail" {
        if let Some(reason) = probe
            .baseline_timeout_failure
            .and_then(|failure| probe_timeout_blocker_reason("baseline", failure))
            .or_else(|| probe_budget_failure("baseline", probe.baseline_budget.as_ref()))
        {
            specific_issues.push(reason);
        }
    }
    if final_killed {
        specific_issues.push(format!("final timed out at `{}`", probe.final_revision));
    } else if probe.final_result == "pass" {
        if let Some(reason) = probe
            .final_timeout_failure
            .and_then(|failure| probe_timeout_blocker_reason("final", failure))
            .or_else(|| probe_budget_failure("final", probe.final_budget.as_ref()))
        {
            specific_issues.push(reason);
        }
    }
    if let Some(reason) = probe.baseline_inconclusive_reason.as_deref() {
        let explanation = match reason {
            "zero-tests" => format!(
                "baseline inconclusive (zero-tests) at `{}` (no tests ran at base; overlay the \
                 test file with `arc brief {change_id} --probe-overlay {}=<test-path> \
                 --cause-note <reason>` or use a behavioral probe that runs against base)",
                probe.baseline_revision, probe.name
            ),
            "base-compile-error" => format!(
                "baseline inconclusive (base-compile-error) at `{}` (overlaid test failed to \
                 compile or import against base; use a behavioral probe that compiles and runs \
                 against base)",
                probe.baseline_revision
            ),
            other => format!(
                "baseline inconclusive ({other}) at `{}` (does not prove discrimination)",
                probe.baseline_revision
            ),
        };
        let mut parts = vec![explanation];
        if probe.final_result != "pass" && !final_killed {
            parts.push(format!(
                "needs {} at `{}`",
                if capitalized { "Pass" } else { "pass" },
                probe.final_revision
            ));
        }
        parts.extend(specific_issues);
        return format!("{label} `{}`: {}", probe.name, parts.join("; "));
    }
    if probe.baseline_result == "pass" && !baseline_killed {
        let mut parts = vec![format!(
            "baseline passed at `{}` (cannot discriminate this change; standing regression \
             suites belong in `arc verify --command` or `.arc/gates.toml`; withdraw with \
             `arc brief {change_id} --withdraw-probe {} --cause-note <reason>`)",
            probe.baseline_revision, probe.name
        )];
        if probe.final_result != "pass" && !final_killed {
            parts.push(format!(
                "needs {} at `{}`",
                if capitalized { "Pass" } else { "pass" },
                probe.final_revision
            ));
        }
        parts.extend(specific_issues);
        return format!("{label} `{}`: {}", probe.name, parts.join("; "));
    }
    if specific_issues.is_empty() {
        return format!(
            "{label} `{}` needs {} at `{}` and {} at `{}`",
            probe.name,
            if capitalized { "Fail" } else { "fail" },
            probe.baseline_revision,
            if capitalized { "Pass" } else { "pass" },
            probe.final_revision
        );
    }
    let mut parts = Vec::new();
    if probe.baseline_result != "fail" && !baseline_killed {
        parts.push(format!(
            "needs {} at `{}`",
            if capitalized { "Fail" } else { "fail" },
            probe.baseline_revision
        ));
    }
    if probe.final_result != "pass" && !final_killed {
        parts.push(format!(
            "needs {} at `{}`",
            if capitalized { "Pass" } else { "pass" },
            probe.final_revision
        ));
    }
    parts.extend(specific_issues);
    format!("{label} `{}`: {}", probe.name, parts.join("; "))
}

/// Flatten stored free text into one line, for surfaces whose structure a
/// stray newline would break: a log row, a Markdown bullet, a section list.
/// The ledger keeps the body verbatim; only the rendering is flattened.
pub(crate) fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The events a kept fact cites, as a suffix; empty when it cites none.
pub(crate) fn kept_citations(cites: &[String]) -> String {
    if cites.is_empty() {
        String::new()
    } else {
        format!(" (cites {})", cites.join(", "))
    }
}

/// Stable kebab event type plus a type-specific one-line summary.
pub(crate) fn event_kind_summary(payload: &Payload) -> (&'static str, String) {
    match payload {
        Payload::GateBudgetRaised { raise } => ("gate-budget-raised", format!("{}: {}", raise.head, raise.reason)),
        Payload::GateBudgetsSuspended { until, reason, gates } => (
            "gate-budgets-suspended",
            format!(
                "{} until {}: {}",
                if gates.is_empty() { "every gate".to_string() } else { gates.join(", ") },
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                one_line(reason)
            ),
        ),
        Payload::GateBudgetsResumed { suspension_event_ids } => (
            "gate-budgets-resumed", suspension_event_ids.join(", "),
        ),
        Payload::GateBaselineRecorded { baseline } => ("gate-baseline-recorded", format!("{} at {}: {} executed gates", baseline.target, baseline.revision, baseline.gates.len())),
        Payload::VerificationBaseReused { gate, witness, .. } => ("verification-base-reused", format!("{gate}: base pass from {}", witness.baseline_event_id)),
        Payload::PublicationVerified { target, revision, result, .. } => (
            "publication-verified", format!("{target} at {revision}: {result:?}"),
        ),
        Payload::ChangeCheckoutBound {
            branch,
            worktree,
            worktree_created,
            ..
        } => (
            "change-checkout-bound",
            format!("{branch} at {worktree} (owned: {worktree_created})"),
        ),
        Payload::ChangeOpened { slug, title, .. } => ("change-opened", format!("{slug}: {title}")),
        Payload::SlotLeased { slot, path, .. } => ("slot-leased", format!("{slot} at {path}")),
        Payload::SlotReleased { slot, .. } => ("slot-released", slot.clone()),
        Payload::ChangeRolesAsserted {
            asserted,
            withdrawn,
        } => (
            "change-roles-asserted",
            format!(
                "asserted: {}; withdrawn: {}",
                asserted
                    .iter()
                    .flat_map(|(role, values)| values
                        .iter()
                        .map(move |value| format!("{role}: {value}")))
                    .collect::<Vec<_>>()
                    .join(", "),
                withdrawn
                    .iter()
                    .flat_map(|(role, values)| values
                        .iter()
                        .map(move |value| format!("{role}: {value}")))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        Payload::RoleCorrectionRecorded {
            scope,
            asserted,
            withdrawn,
            reason,
        } => {
            let mut parts = vec![scope.describe()];
            let asserted_str = asserted
                .iter()
                .flat_map(|(role, values)| {
                    values.iter().map(move |value| format!("{role}: {value}"))
                })
                .collect::<Vec<_>>()
                .join(", ");
            if !asserted_str.is_empty() {
                parts.push(format!("asserted: {asserted_str}"));
            }
            let withdrawn_str = withdrawn
                .iter()
                .flat_map(|(role, values)| {
                    values.iter().map(move |value| format!("{role}: {value}"))
                })
                .collect::<Vec<_>>()
                .join(", ");
            if !withdrawn_str.is_empty() {
                parts.push(format!("withdrawn: {withdrawn_str}"));
            }
            if let Some(reason) = reason {
                parts.push(one_line(reason));
            }
            ("role-correction-recorded", parts.join("; "))
        }
        Payload::RoleCorrectionWithdrawn {
            correction_event_id,
            reason,
        } => (
            "role-correction-withdrawn",
            match reason {
                Some(reason) => format!("{correction_event_id}: {}", one_line(reason)),
                None => correction_event_id.clone(),
            },
        ),
        Payload::ContextKept {
            kind, body, cites, ..
        } => (
            "context-kept",
            format!(
                "[{}] {}{}",
                kind.as_str(),
                one_line(body),
                kept_citations(cites)
            ),
        ),
        Payload::MetadataUpdated {
            add_blocked_by,
            remove_blocked_by,
            add_tags,
            remove_tags,
            assign,
            priority,
        } => {
            let mut parts = Vec::new();
            for blocker in add_blocked_by {
                parts.push(format!("+blocked-by {blocker}"));
            }
            for blocker in remove_blocked_by {
                parts.push(format!("-blocked-by {blocker}"));
            }
            for tag in add_tags {
                parts.push(format!("+{tag}"));
            }
            for tag in remove_tags {
                parts.push(format!("-{tag}"));
            }
            if let Some(assign) = assign {
                parts.push(if assign.is_empty() {
                    "unassign".into()
                } else {
                    format!("assign {assign}")
                });
            }
            if let Some(priority) = priority {
                parts.push(format!("priority {priority}"));
            }
            ("metadata-updated", parts.join(", "))
        }
        Payload::Message {
            severity, summary, delivery, ..
        } => ("message", format!("[{severity:?}] {summary}{}", delivery.as_ref().map(|d| format!("; attempt {} outcome {}; delivery {:?}; acknowledgement {:?}; acted-on {:?}", d.attempt_id, d.evidence_id, d.delivery.standing, d.acknowledgement.standing, d.acted_on.standing)).unwrap_or_default())),
        Payload::BriefRecorded { title, .. } => (
            "brief-recorded",
            title.clone().unwrap_or_else(|| "brief".into()),
        ),
        Payload::ChangelogRecorded {
            category,
            body,
            supersedes,
            no_entry_reason,
        } => {
            let recorded = match no_entry_reason {
                Some(reason) => format!("no entry: {}", first_line(reason)),
                None => format!("{}: {}", category, first_line(body)),
            };
            (
                "changelog-recorded",
                match supersedes {
                    Some(superseded) => format!("{recorded} (supersedes {superseded})"),
                    None => recorded,
                },
            )
        }
        Payload::PatchsetAdded {
            patchset_id,
            head,
            journal_refs,
            thread,
            ..
        } => {
            let mut summary = format!("{patchset_id} {}", short_sha(head));
            if !journal_refs.is_empty() {
                summary.push_str(&format!("; {} journal link(s)", journal_refs.len()));
                let vias = journal_refs
                    .iter()
                    .filter_map(|link| link.via.map(|via| via.as_str()))
                    .collect::<Vec<_>>();
                if !vias.is_empty() {
                    summary.push_str(&format!(" via {}", vias.join(", ")));
                }
            }
            if let Some(thread) = thread {
                summary.push_str(&format!("; thread {}:{}", thread.scheme, thread.id));
            }
            ("patchset-added", summary)
        }
        Payload::PatchsetAttributionAmended {
            patchset_id,
            contributors,
        } => (
            "patchset-attribution-amended",
            format!("{patchset_id}: {}", contributors.join(", ")),
        ),
        Payload::ClaimSet {
            claim_id,
            displaced,
            ..
        } => (
            "claim-set",
            match displaced {
                Some(displaced) => match &displaced.reason {
                    Some(reason) => format!(
                        "{claim_id} displaced {} before its budget: {reason}",
                        displaced.claim_id
                    ),
                    None => format!("{claim_id} displaced {}", displaced.claim_id),
                },
                None => claim_id.clone(),
            },
        ),
        Payload::ClaimReleased { claim_id } => ("claim-released", claim_id.clone()),
        Payload::StageSet { stage, note, .. } => {
            let stage = format!("{stage:?}").to_lowercase();
            match note {
                Some(note) => ("stage-set", format!("{stage} — {note}")),
                None => ("stage-set", stage),
            }
        }
        Payload::CommentAdded { body, .. } => ("comment-added", first_line(body)),
        Payload::ReviewStarted { patchset_id } => (
            "review-started",
            patchset_id.clone().unwrap_or_default(),
        ),
        Payload::FindingAdded {
            finding_id,
            severity,
            summary,
            ..
        } => (
            "finding-added",
            format!("{finding_id} [{severity:?}] {summary}"),
        ),
        Payload::ReplyAdded { body, .. } => ("reply-added", first_line(body)),
        Payload::DispositionRecorded {
            finding_id,
            status,
            evidence_event_id,
            ..
        } => (
            "disposition-recorded",
            disposition_summary(finding_id, status, evidence_event_id.as_deref()),
        ),
        Payload::DirtyTreeWaived { reason, revision } => (
            "dirty-tree-waived",
            format!(
                "{}: {}",
                &revision[..revision.len().min(8)],
                one_line(reason)
            ),
        ),
        Payload::AuditDebtDeclared {
            reason,
            patchset_id,
        } => (
            "audit-debt-declared",
            match patchset_id {
                Some(id) => format!("{id}: {reason}"),
                None => reason.clone(),
            },
        ),
        Payload::DebtDeclared {
            reason,
            patchset_id,
            missing,
            coverage,
            production,
            ineligible,
            replayed,
            extent,
        } => (
            "debt-declared",
            format!(
                "{}; missing {}; coverage: {}{}{}{}; extent: {}",
                match patchset_id {
                    Some(id) => format!("{id}: {reason}"),
                    None => reason.clone(),
                },
                missing.as_str(),
                if coverage.is_empty() {
                    "none".to_string()
                } else {
                    coverage
                        .iter()
                        .map(debt_coverage_detail)
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                production
                    .as_ref()
                    .map(|production| format!("; {}", debt_production_label(production)))
                    .unwrap_or_default(),
                ineligible
                    .as_ref()
                    .map(|read| format!(
                        "; read {} ({})",
                        read.read,
                        read.reasons(),
                    ))
                    .unwrap_or_default(),
                replayed
                    .as_ref()
                    .map(|replayed| format!(
                        "; approval {} read on {}, replayed onto {}",
                        replayed.approval,
                        short_sha(&replayed.base),
                        short_sha(&replayed.parent)
                    ))
                    .unwrap_or_default(),
                extent_label(extent.as_ref())
            ),
        ),
        Payload::DebtImportanceDeclared {
            rank,
            note,
            debt_event_id,
        } => (
            "debt-importance-declared",
            match note {
                Some(note) => format!(
                    "{} (against {}): {}",
                    rank.as_str(),
                    debt_event_id,
                    one_line(note)
                ),
                None => format!("{} (against {})", rank.as_str(), debt_event_id),
            },
        ),
        Payload::RunCorrectionRecorded { report } => (
            "run-correction-recorded",
            format!("{:?} for dispatch {} on brief {}", report.kind, report.dispatch, report.brief),
        ),
        Payload::GuardDecisionRecorded { decision } => (
            "guard-decision-recorded",
            format!("{:?} {:?} (rationale {})", decision.guard, decision.action, decision.rationale_event),
        ),
        Payload::ReviewRoundsSet {
            rounds,
            unlimited,
            reason,
        } => (
            "review-rounds-set",
            {
                let value = if *unlimited {
                    "unlimited".to_string()
                } else if let Some(n) = rounds {
                    n.to_string()
                } else {
                    "unset".to_string()
                };
                match reason {
                    Some(reason) => format!("{value}: {}", one_line(reason)),
                    None => value,
                }
            },
        ),
        Payload::AuditVerdictRecorded {
            revision,
            verdict,
            body,
            held_roles,
            extent,
            ..
        } => {
            let mut summary = format!(
                "{} at {}",
                format!("{verdict:?}").to_lowercase(),
                &revision[..revision.len().min(8)]
            );
            if let Some(extent) = extent {
                summary.push_str(&format!(" (extent: {})", extent.label()));
            }
            if !held_roles.is_empty() {
                summary.push_str(&format!(
                    " (held roles: {})",
                    held_roles
                        .iter()
                        .map(|role| role.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if let Some(body) = body {
                summary.push_str(" — ");
                summary.push_str(body.lines().next().unwrap_or_default());
            }
            ("audit-verdict-recorded", summary)
        }
        Payload::AuditFindingAdded {
            finding_id,
            severity,
            summary,
            ..
        } => (
            "audit-finding-added",
            format!("{finding_id} [{severity:?}] {summary}"),
        ),
        Payload::AuditDispositionRecorded {
            finding_id,
            status,
            evidence_event_id,
            ..
        } => (
            "audit-disposition-recorded",
            disposition_summary(finding_id, status, evidence_event_id.as_deref()),
        ),
        Payload::PostIntegrationDispositionRecorded {
            finding_id,
            status,
            evidence_event_id,
            ..
        } => (
            "post-integration-disposition-recorded",
            disposition_summary(finding_id, status, evidence_event_id.as_deref()),
        ),
        Payload::VerdictRecorded {
            patchset_id,
            verdict,
            body,
            ..
        } => {
            let mut summary = format!("{} {patchset_id}", format!("{verdict:?}").to_lowercase());
            if let Some(body) = body {
                summary.push_str(" — ");
                summary.push_str(&first_line(body));
            }
            ("verdict-recorded", summary)
        }
        Payload::ReadyToSend {
            patchset_id,
            head,
            history,
            ..
        } => (
            "ready-to-send",
            format!(
                "{patchset_id} at {} ({history} history); nothing merged",
                short_sha(head)
            ),
        ),
        Payload::ExternalVerdictRecorded {
            revision,
            verdict,
            decided_by,
            reference,
            ..
        } => (
            "external-verdict-recorded",
            format!(
                "[external] {} at {} by {} ({})",
                format!("{verdict:?}").to_lowercase(),
                short_sha(revision),
                decided_by,
                reference
            ),
        ),
        Payload::VerificationRunStarted {
            mode,
            gates,
            skip_green,
            ..
        } => (
            "verification-run-started",
            format!("{mode:?} {} gate(s), skip-green={skip_green}", gates.len()),
        ),
        Payload::VerificationRecorded {
            gate,
            probe,
            result,
            ..
        } => {
            let outcome = match probe
                .as_ref()
                .and_then(|p| p.inconclusive_reason.as_deref())
            {
                Some(reason) => format!("inconclusive ({reason})"),
                None => result.as_str().to_string(),
            };
            (
                "verification-recorded",
                format!(
                    "{} {outcome}",
                    probe
                        .as_ref()
                        .map(|probe| format!("probe:{}:{:?}", probe.name, probe.phase))
                        .or_else(|| gate.clone())
                        .unwrap_or_else(|| "-".into()),
                ),
            )
        }
        Payload::PostIntegrationVerificationRecorded {
            gate,
            command,
            revision,
            result,
            ..
        } => (
            "post-integration-verification-recorded",
            format!(
                "{} {} at {} (after integration)",
                gate.as_deref().unwrap_or(command),
                result.as_str(),
                short_sha(revision)
            ),
        ),
        Payload::VerificationBypassed { gate, reason, .. } => {
            ("verification-bypassed", format!("{gate} bypassed: {reason}"))
        }
        Payload::VerificationReused {
            gate,
            evidence_event_id,
            ..
        } => (
            "verification-reused",
            format!("{gate} reused {evidence_event_id}"),
        ),
        Payload::HoldSet { reason } => ("hold-set", reason.clone()),
        Payload::HoldReleased {
            hold_event_id,
            reason,
        } => (
            "hold-released",
            match (hold_event_id, reason) {
                (Some(id), Some(reason)) => format!("{id}: {reason}"),
                (Some(id), None) => id.clone(),
                (None, reason) => reason.clone().unwrap_or_default(),
            },
        ),
        Payload::ChangeIntegrated {
            integrated_commit,
            target_branch,
            already_contained,
            shape,
            authorization,
            ..
        } => {
            let external = authorization
                .as_ref()
                .and_then(|authorization| authorization.external_verdict.as_ref())
                .map(|external| format!(" [external: {}]", external.reference))
                .unwrap_or_default();
            (
                "change-integrated",
                if shape.unwrap_or_else(|| {
                    crate::model::IntegrationShape::from_legacy(*already_contained)
                }) == crate::model::IntegrationShape::AlreadyContained
                {
                    format!(
                        "{} into {target_branch} (already contained; no merge created){external}",
                        short_sha(integrated_commit)
                    )
                } else if *shape == Some(crate::model::IntegrationShape::FastForward) {
                    format!(
                        "{} into {target_branch} (fast-forward){external}",
                        short_sha(integrated_commit)
                    )
                } else {
                    format!(
                        "{} into {target_branch}{external}",
                        short_sha(integrated_commit)
                    )
                },
            )
        }
        Payload::IntegrationAsserted {
            integrated_commit,
            target_branch,
            external_reference,
            correspondence,
            ..
        } => {
            let external = external_reference
                .as_deref()
                .map(|reference| format!(" [external: {reference}]"))
                .unwrap_or_default();
            let corresponded = if correspondence.is_empty() {
                String::new()
            } else {
                format!(" ({} commits by correspondence)", correspondence.len())
            };
            (
                "integration-asserted",
                format!(
                    "{} into {target_branch}{external}{corresponded}",
                    short_sha(integrated_commit)
                ),
            )
        }
        Payload::IterationScopeSet { iterating } => {
            ("iteration-scope-set", format!("iterating: {iterating}"))
        }
        Payload::HistoryRewritten {
            mapping, reason, ..
        } => (
            "history-rewritten",
            format!("{} revisions: {reason}", mapping.len()),
        ),
        Payload::HistoryRewriteWithdrawn {
            rewrite_event_id,
            reason,
        } => (
            "history-rewrite-withdrawn",
            format!("{rewrite_event_id}: {}", one_line(reason)),
        ),
        Payload::ReviewPassOpened {
            pass_id, members, ..
        } => (
            "review-pass-opened",
            format!("{pass_id}: {} members", members.len()),
        ),
        Payload::ReviewPassCompleted { pass_id, .. } => ("review-pass-completed", pass_id.clone()),
        Payload::ReviewPassAbandoned { pass_id, reason } => (
            "review-pass-abandoned",
            format!("{pass_id}: {}", one_line(reason)),
        ),
        Payload::LandsWithDeclared { changes } => ("lands-with-declared", changes.join(" + ")),
        Payload::LandsWithWithdrawn { changes, reason } => (
            "lands-with-withdrawn",
            format!("{}: {}", changes.join(" + "), one_line(reason)),
        ),
        Payload::CrossRepoLandsWithDeclared {
            local_change,
            partner_project,
            partner_change_id,
            ..
        } => (
            "cross-repo-lands-with-declared",
            format!("{local_change} + {partner_project}::{partner_change_id}"),
        ),
        Payload::CrossRepoLandsWithWithdrawn {
            local_change,
            partner_project,
            partner_change_id,
            reason,
            ..
        } => (
            "cross-repo-lands-with-withdrawn",
            format!(
                "{local_change} + {partner_project}::{partner_change_id}: {}",
                one_line(reason)
            ),
        ),
        Payload::LandingPrepared {
            attempt,
            target_branch,
            members,
            ..
        } => (
            "landing-prepared",
            format!(
                "{attempt} into {target_branch}: {}",
                members
                    .iter()
                    .map(|member| member.change_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        Payload::LandingCompleted {
            attempt,
            target_branch,
            target_after,
            members,
            ..
        } => (
            "landing-completed",
            format!(
                "{attempt}: {} into {target_branch} ({} members)",
                short_sha(target_after),
                members.len()
            ),
        ),
        Payload::LandingAbandoned { attempt, reason } => (
            "landing-abandoned",
            format!("{attempt}: {}", one_line(reason)),
        ),
        Payload::CheckpointRecorded {
            name,
            revision,
            changes,
            todos,
            ..
        } => (
            "checkpoint-recorded",
            format!(
                "{} at {}: {} changes, {} todos",
                one_line(name),
                short_sha(revision),
                changes.len(),
                todos.len()
            ),
        ),
        Payload::RunDispatched {
            route,
            worktree,
            change,
            fork,
            range,
            journal,
            note,
            ..
        } => {
            let mut summary = format!("route={} worktree={}", one_line(route), one_line(worktree));
            if let Some(change) = change {
                summary.push_str(&format!(" change={}", one_line(change)));
            }
            if let Some(fork) = fork {
                summary.push_str(&format!(" fork={}", one_line(fork)));
            }
            if let Some(range) = range {
                summary.push_str(&format!(" range={}", one_line(&range.as_str())));
            }
            if let Some(journal) = journal {
                summary.push_str(&format!(" journal={}", one_line(&journal.file)));
            }
            if let Some(note) = note {
                summary.push_str(" — ");
                summary.push_str(&one_line(note));
            }
            ("run-dispatched", summary)
        }
        Payload::RunBound {
            dispatch_event_id,
            executor_harness,
            executor_session,
            handle,
            ..
        } => {
            let mut summary = format!(
                "{dispatch_event_id} executor={} session={}",
                one_line(executor_harness),
                one_line(executor_session)
            );
            if let Some(handle) = handle {
                summary.push_str(&format!(" handle={}", one_line(handle)));
            }
            ("run-bound", summary)
        }
        Payload::CostFactsRetained {
            executor_harness,
            executor_session,
            facts,
        } => (
            "cost-facts-retained",
            format!(
                "{}:{} frontier={}",
                one_line(executor_harness),
                one_line(executor_session),
                facts.frontier
            ),
        ),
        Payload::RunEnded {
            dispatch_event_id,
            outcome,
            reviewed_head,
            raised,
            deferred,
            collects,
            note,
        } => {
            let mut summary = format!("{} for {dispatch_event_id}", outcome.as_str());
            if let Some(head) = reviewed_head {
                summary.push_str(&format!(" reviewed={}", short_sha(head)));
            }
            for (label, count) in [
                ("raised", raised.len()),
                ("deferred", deferred.len()),
                ("collects", collects.len()),
            ] {
                if count > 0 {
                    summary.push_str(&format!(" {label}={count}"));
                }
            }
            if let Some(note) = note {
                summary.push_str(" — ");
                summary.push_str(&one_line(note));
            }
            ("run-ended", summary)
        }
        Payload::CandidateRegistered {
            candidate_id,
            tree,
            brief,
            ..
        } => (
            "candidate-registered",
            format!(
                "{candidate_id}: {} for {}",
                short_sha(tree),
                brief.change_id
            ),
        ),
        Payload::CandidateJudged {
            candidate_id,
            judgement,
            reason,
        } => {
            let judged = match judgement {
                crate::model::CandidateJudgement::Rejected => "rejected".to_string(),
                crate::model::CandidateJudgement::SupersededBy { candidate_id } => {
                    format!("superseded by {candidate_id}")
                }
            };
            (
                "candidate-judged",
                format!("{candidate_id} {judged}: {}", one_line(reason)),
            )
        }
        Payload::CandidateRetired { candidate_id } => ("candidate-retired", candidate_id.clone()),
        Payload::CandidateEvidenceReceived {
            candidate_id,
            evidence,
        } => (
            "candidate-evidence-received",
            format!(
                "{candidate_id}: external claims tested at {}",
                short_sha(&evidence.heads.tested.commit)
            ),
        ),
        Payload::CandidateVerified {
            candidate_id,
            gate,
            result,
            ..
        } => (
            "candidate-verified",
            format!("{candidate_id} gate {gate}: {result:?}"),
        ),
        Payload::CandidateSelected {
            candidate_id,
            destination: change_id,
            ..
        } => (
            "candidate-selected",
            format!("{candidate_id} into {change_id}"),
        ),
        Payload::CandidatePromoted {
            candidate_id,
            destination: change_id,
            patchset_id,
            ..
        } => (
            "candidate-promoted",
            format!("{candidate_id} into {change_id} as {patchset_id}"),
        ),
        Payload::ContextRead {
            subject,
            record,
            path,
            coverage,
            ..
        } => (
            "context-read",
            format!("{} read {path} ({coverage}) as {record}", subject.label()),
        ),
        Payload::ContextDeclared {
            subject,
            relation,
            target,
            ..
        } => (
            "context-declared",
            format!("{} {} {target}", subject.label(), relation.as_str()),
        ),
        Payload::ContextCaptureReported {
            subject,
            record,
            capture,
        } => (
            "context-capture-reported",
            format!("{record} on {}: {}", subject.label(), capture.as_str()),
        ),
        Payload::ChangeClosed {
            outcome,
            integrated_commit,
            ..
        } => {
            let outcome = format!("{outcome:?}").to_lowercase();
            match integrated_commit {
                Some(commit) => (
                    "change-closed",
                    format!("{outcome} at {}", short_sha(commit)),
                ),
                None => ("change-closed", outcome),
            }
        }
        Payload::ForgeProjection { base_repo, .. } => ("forge-projection", base_repo.clone()),
        Payload::ForgeObservationRecorded { observation } => ("forge-observation-recorded", observation.read_id.clone()),
        Payload::ForgeLink { pr_number, .. } => ("forge-link", format!("#{pr_number}")),
        Payload::ForgeChecks { state, .. } => ("forge-checks", format!("{state:?}").to_lowercase()),
        Payload::ForgePrState { state, .. } => {
            ("forge-pr-state", format!("{state:?}").to_lowercase())
        }
        Payload::ChangeProvisionallyIntegrated { provisional_commit, staging_branch, recipient, .. } => ("change-provisionally-integrated", format!("{provisional_commit} into {staging_branch}; recipient {recipient:?}; publication owed")),
        Payload::ProvisionalIntegrationResolved { provisional_event_id, integration_event_id, reason, .. } => ("provisional-integration-resolved", format!("{provisional_event_id} accepted by {integration_event_id}: {reason}")),
        Payload::Unknown => ("unknown", String::new()),
    }
}

/// The receipt item a read was recorded from, and the file's digest.
fn receipt_label(receipt: &crate::model::ReceiptReference) -> String {
    format!(
        "receipt `{}` (file sha256 `{}`)",
        receipt.key,
        short_sha(&receipt.receipt_digest)
    )
}

/// The dispositions the read `event_id` published inside its own event.
fn inline_dispositions<'a>(
    findings: &'a BTreeMap<String, crate::state::FindingState>,
    event_id: &'a str,
) -> impl Iterator<Item = (&'a str, &'a crate::state::DispositionEntry)> {
    findings.iter().flat_map(move |(finding_id, finding)| {
        finding
            .dispositions
            .iter()
            .filter(move |disposition| disposition.event_id == event_id)
            .map(move |disposition| (finding_id.as_str(), disposition))
    })
}

fn disposition_summary(
    finding_id: &str,
    status: &crate::model::DispositionStatus,
    evidence_event_id: Option<&str>,
) -> String {
    let mut summary = format!("{finding_id} {}", format!("{status:?}").to_lowercase());
    if let Some(evidence_event_id) = evidence_event_id {
        summary.push_str(&format!(" (evidence event {evidence_event_id})"));
    }
    summary
}

pub(crate) fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

fn first_line(body: &str) -> String {
    body.lines().next().unwrap_or_default().to_string()
}

fn check_condition_entry(
    blocker: Blocker,
    state: &ChangeState,
    report: &StatusReport,
) -> (String, String) {
    match blocker {
        Blocker::IntegrationMode => (
            "integration mode allowed".to_string(),
            report
                .integration_mode_refusal
                .clone()
                .unwrap_or_else(|| "integration mode refused".to_string()),
        ),
        Blocker::Closed => (
            "change is open".to_string(),
            "change is already closed".to_string(),
        ),
        Blocker::BranchMissing => (
            "branch present".to_string(),
            format!("branch `{}` is missing", state.branch),
        ),
        Blocker::TargetUnreadable => (
            "target declarations readable".to_string(),
            format!(
                "target `{}` cannot be resolved, so the declarations the change is judged by \
                 could not be read",
                state.target_branch
            ),
        ),
        Blocker::LandingPending => {
            let attempt = report.pending_landing.as_deref().unwrap_or("?");
            (
                "no landing attempt in progress".to_string(),
                format!(
                    "landing {attempt} holds this change; finish it with `arc land --recover \
                     {attempt}`"
                ),
            )
        }
        Blocker::ForkBranch => {
            let slug = report.fork.as_deref().unwrap_or(state.branch.as_str());
            (
                "not an unintegrated fork branch".to_string(),
                crate::commands::fork::integrate_refusal(&state.branch, slug),
            )
        }
        Blocker::Iterating => (
            "integration scope is cleared".to_string(),
            format!(
                "change declares it is iterating; clear it with `arc iterating {} --off`",
                state.change_id
            ),
        ),
        Blocker::BlockedByChanges => (
            "prerequisites satisfy selected mode".to_string(),
            report
                .blocker_status
                .blockers_ready
                .iter()
                .filter(|dependency| {
                    !dependency.integrated
                        && !report
                            .provisional_prerequisites
                            .iter()
                            .any(|reference| reference.change_id == dependency.change_id)
                })
                .map(|dependency| {
                    format!(
                        "{} (`{}`): {}",
                        dependency.slug, dependency.change_id, dependency.status
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Blocker::LandsWith => (
            "no unfulfilled lands-with constraint".to_string(),
            report
                .lands_with
                .as_ref()
                .map(|lands_with| {
                    crate::commands::land::describe_block(&state.change_id, lands_with)
                })
                .unwrap_or_else(|| {
                    "change must land together with its declared partner(s)".to_string()
                }),
        ),
        Blocker::ReservedIdentity => (
            "commit identities name people".to_string(),
            report.reserved_identity.clone().unwrap_or_default(),
        ),
        Blocker::NeedsRebase => (
            "rebased on target".to_string(),
            format!(
                "target `{}` moved with conflicting changes",
                state.target_branch
            ),
        ),
        Blocker::MergedTreeUnevaluated => {
            let merged_short = report
                .merged_tree
                .as_deref()
                .map(short_revision)
                .unwrap_or("unknown");
            let mut detail = format!(
                "no required gate has run against prospective merged tree {merged_short} (merging \
                 into `{}`); run `arc verify --against {}`",
                state.target_branch, state.target_branch
            );
            if let Some(head_tree) = report.head_tree.as_deref() {
                let passed_at_head: Vec<&str> = report
                    .gates
                    .iter()
                    .filter(|gate| {
                        gate.branch_head_evidence
                            .as_ref()
                            .is_some_and(|ev| ev.green)
                    })
                    .map(|gate| gate.name.as_str())
                    .collect();
                if !passed_at_head.is_empty() {
                    detail.push_str(&format!(
                        "\nbranch-head tree {} passed ({}), but `{}` moved so prospective \
                         merged tree {merged_short} still needs verification",
                        short_revision(head_tree),
                        passed_at_head.join(", "),
                        state.target_branch
                    ));
                }
            }
            ("merged tree evaluated".to_string(), detail)
        }
        Blocker::BlockingFindings => (
            "no open blocking findings".to_string(),
            report
                .findings
                .iter()
                .filter(|finding| report.open_blocking_findings.contains(&finding.id))
                .map(|finding| {
                    let missing_commit = finding
                        .resolution_commit_status
                        .as_ref()
                        .filter(|status| status.leaves_open())
                        .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    format!(
                        "`{}` [{:?}] {}{}{missing_commit}",
                        finding.id,
                        finding.severity,
                        finding.summary,
                        finding_era(finding, report)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Blocker::NoValidApproval => (
            "valid approval at head".to_string(),
            report
                .approval_rejection_reason
                .clone()
                .unwrap_or_else(|| "current head has no valid approval".into()),
        ),
        Blocker::GatesNotGreen => {
            // No declared gate is a satisfied condition nothing was checked
            // against, and a reader must not take the tick for a pass.
            let label = if report.gates.is_empty() {
                format!("no gates declared for profile {}", state.profile)
            } else {
                "required gates green".to_string()
            };
            let detail = report
                .gates
                .iter()
                .filter(|gate| !gate.green_at_head)
                .map(|gate| {
                    let head_note = gate
                        .branch_head_evidence
                        .as_ref()
                        .filter(|ev| ev.green)
                        .map(|ev| {
                            format!(
                                " (passed at branch-head tree {}, {})",
                                short_revision(&ev.tree),
                                ev.event_id
                            )
                        })
                        .unwrap_or_default();
                    format!(
                        "gate `{}` is not green at {}: {}{head_note}{}",
                        gate.name,
                        gate_scope(gate),
                        gate.not_green_reason().unwrap_or_default(),
                        gate_declaration_suffix(gate)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            (label, detail)
        }
        Blocker::AcceptanceProbesNotGreen => (
            "declared acceptance probes discriminate".to_string(),
            report
                .probes
                .iter()
                .filter(|probe| !probe.discriminating_at_head)
                .map(|probe| {
                    if probe.undischargeable {
                        return format!(
                            "probe `{}` cannot discharge: {}",
                            probe.name,
                            undischargeable_reason(probe)
                        );
                    }
                    probe_blocker_line(&state.change_id, probe, false)
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Blocker::SiblingsUnchanged => (
            "declared changed siblings touched".to_string(),
            report
                .siblings
                .as_ref()
                .filter(|siblings| siblings.enforces_missing_changed())
                .map(|siblings| {
                    let mut lines = Vec::new();
                    if let Some(error) = &siblings.error {
                        lines.push(error.clone());
                    }
                    lines.extend(siblings.missing_changed.iter().map(|path| {
                        format!(
                            "declared `changed` sibling `{path}` was not touched in the \
                             patchset's own diff"
                        )
                    }));
                    lines.join("\n")
                })
                .unwrap_or_default(),
        ),
        Blocker::SiblingsExcluded => (
            "excluded siblings untouched".to_string(),
            report
                .siblings
                .as_ref()
                .filter(|siblings| siblings.enforces_excluded())
                .map(|siblings| {
                    let mut lines = Vec::new();
                    if !siblings.enforces_missing_changed() {
                        if let Some(error) = &siblings.error {
                            lines.push(error.clone());
                        }
                    }
                    lines.extend(siblings.excluded_touched.iter().map(|entry| {
                        format!(
                            "excluded sibling {} was touched in the patchset's own diff",
                            entry.format_markdown()
                        )
                    }));
                    lines.join("\n")
                })
                .unwrap_or_default(),
        ),
        Blocker::ItemsUnproved => {
            let mut details = Vec::new();
            if let Some(error) = &report.proof_check_error {
                details.push(format!(
                    "local journal unreadable: cannot verify proof-required items: {error}"
                ));
            }
            details.extend(report.unproved_items.iter().map(|item| {
                format!(
                    "`{}:{}` ({}) lacks a covering discriminating probe; run \
                     `arc brief {} --probe <name>=<command> --for {}:{}`",
                    item.topic, item.item, item.title, state.change_id, item.topic, item.item
                )
            }));
            (
                "proof-required progress items covered by discriminating probes".to_string(),
                details.join("\n"),
            )
        }
        Blocker::HoldActive => (
            "no active hold".to_string(),
            report
                .holds
                .iter()
                .map(|hold| format!("hold `{}`: {}", hold.hold_event_id, hold.reason))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

/// Full integration-readiness checklist: every gate condition, passing or
/// failing, in exit-code precedence order. Unlike `blocker_explanation`
/// (which lists only blockers), this renders the complete evaluation so a
/// reviewer sees what already passes alongside what does not.
pub fn check_explanation(state: &ChangeState, report: &StatusReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Integration readiness for {}", state.change_id);
    if let Some(line) = merged_tree_line(report) {
        let _ = writeln!(out, "{line}");
    }
    if report.danger.range_note().is_some() {
        let _ = writeln!(
            out,
            "danger scope: {} ({})",
            if report.danger.dangerous {
                "dangerous"
            } else {
                "not dangerous"
            },
            report.danger.explain()
        );
    }
    let _ = writeln!(out);

    let blocked = |blocker: Blocker| report.blockers().contains(&blocker);
    for blocker in crate::blockers::PRIORITY {
        let (label, detail) = check_condition_entry(blocker, state, report);
        if blocked(blocker) {
            let _ = writeln!(out, "  [ ] {label}");
            if !detail.is_empty() {
                for line in detail.lines() {
                    let _ = writeln!(out, "        {line}");
                }
            }
        } else {
            let _ = writeln!(out, "  [x] {label}");
        }
        match blocker {
            Blocker::GatesNotGreen => {
                // A green gate answers whether it passes, not whether it could have
                // failed, nor which run said so. Neither question has a blocker or an
                // exit code, so the checklist is the only place a reader meets them.
                for gate in &report.gates {
                    let suffix = format!(
                        "{}{}",
                        inheritance_suffix(gate),
                        discrimination_suffix(gate)
                    );
                    if !suffix.is_empty() {
                        let _ = writeln!(out, "        gate `{}`:{suffix}", gate.name);
                    }
                }
            }
            Blocker::SiblingsExcluded => {
                if let Some(siblings) = &report.siblings {
                    if !siblings.enforces_missing_changed() && !siblings.missing_changed.is_empty()
                    {
                        let _ = writeln!(
                            out,
                            "        advisory: missing declared `changed` sibling(s): {}",
                            siblings.missing_changed.join(", ")
                        );
                    }
                    if !siblings.enforces_excluded() && !siblings.excluded_touched.is_empty() {
                        let items = siblings
                            .excluded_touched
                            .iter()
                            .map(crate::siblings::ExcludedTouched::format_detail)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let _ = writeln!(out, "        advisory: excluded scope touched: {items}");
                    }
                    if !siblings.undeclared_scope.is_empty() {
                        let _ = writeln!(
                            out,
                            "        advisory: undeclared scope: {}",
                            siblings.undeclared_scope.join(", ")
                        );
                    }
                    if !siblings.conflicts.is_empty() {
                        let _ = writeln!(
                            out,
                            "        advisory: siblings conflict (resolved as `changed`): {}",
                            siblings.conflicts.join(", ")
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let notes = declaration_notes(report);
    if !notes.is_empty() {
        let _ = writeln!(out);
        out.push_str(&notes);
    }
    let _ = writeln!(out);
    if report.integrate_ready() {
        let _ = writeln!(out, "Ready to integrate (exit 0)");
    } else {
        let code = crate::status::check_exit_code(report);
        let first = report
            .blockers()
            .first()
            .map(|blocker| blocker.as_str())
            .unwrap_or("blocked");
        let _ = writeln!(out, "Exit code: {code} ({first})");
    }
    out.push_str(&crate::guide::blocker_pointers(report.blockers()));
    out
}

/// Recorded coverage and receiver permission are distinct review facts.
pub fn verdict_assessments(assessments: &[crate::status::VerdictAssessment]) {
    for verdict in assessments {
        println!("verdict {}: origin {} ({}), actor {}, subject {:?}, provenance {}, covers head {}, gating eligible {}{}",
            verdict.event_id, verdict.origin_replica_id, verdict.origin_name.as_deref().unwrap_or("unnamed"), verdict.actor,
            verdict.on_behalf_of, verdict.admission_provenance, verdict.covers_current_head, verdict.gating_eligible,
            verdict.rejection_reason.as_ref().map(|reason| format!(", {reason}")).unwrap_or_default());
    }
}

/// Checks observed after integration, under their own heading so none reads
/// as evidence the integration had.
fn post_integration_verifications(
    w: &mut String,
    receipts: &[crate::state::PostIntegrationVerificationEntry],
) {
    if receipts.is_empty() {
        return;
    }
    let _ = writeln!(w, "\n## Verification after integration\n");
    for receipt in receipts {
        let label = receipt.gate.as_deref().unwrap_or("(ad hoc)");
        let _ = writeln!(
            w,
            "- {label} `{}` at `{}` (tree `{}`) → {:?} (attested, observed after integration)",
            receipt.command, receipt.revision, receipt.tree, receipt.result
        );
        let _ = writeln!(
            w,
            "  - integrated commit `{}`; ran on {} by {}{}",
            receipt.integrated_commit,
            receipt.hostname,
            receipt.runner,
            receipt
                .timeout_seconds
                .map(|seconds| format!(" under a {seconds}s timeout"))
                .unwrap_or_default()
        );
        let _ = writeln!(
            w,
            "  - recorded {} by {} (`{}`)",
            receipt
                .created_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            receipt.effective_producer(),
            receipt.event_id
        );
        if let Some(note) = &receipt.note {
            let _ = writeln!(w, "  - note: {note}");
        }
    }
}

/// References replay set aside, each with the recovery that restores it.
fn set_aside(w: &mut String, references: &[crate::state::SetAsideReference]) {
    if references.is_empty() {
        return;
    }
    let _ = writeln!(w, "\n## Set aside\n");
    for reference in references {
        let _ = writeln!(
            w,
            "- {} `{}` names `{}`, which only a withdrawn rewrite map carried `{}` to; it counts \
             for nothing until `arc history rewrite` records a map that does",
            reference.reference, reference.event_id, reference.revision, reference.follows
        );
    }
}

fn format_ms_seconds(ms: u64) -> String {
    format!("{:.3}s", ms as f64 / 1000.0)
}

fn format_stage_timings(stages: &crate::verification_timing::LandingStageTimings) -> String {
    let opt =
        |value: Option<u64>| value.map_or_else(|| "unobserved".to_string(), format_ms_seconds);
    let verification = match &stages.verification {
        Some(v) => {
            let kind = match v.kind {
                Some(crate::verification_timing::VerificationStageKind::Executed) => "executed",
                Some(crate::verification_timing::VerificationStageKind::Reused) => "reused",
                Some(crate::verification_timing::VerificationStageKind::Mixed) => "mixed",
                Some(crate::verification_timing::VerificationStageKind::NoneRequired) => {
                    "none-required"
                }
                None => "unknown",
            };
            let mut details = vec![kind.to_string()];
            if let Some(adm) = v.admission_ms {
                details.push(format!("admission {}", format_ms_seconds(adm)));
            }
            if let Some(prep) = v.prepare_ms {
                details.push(format!("prepare {}", format_ms_seconds(prep)));
            }
            if let Some(run) = v.run_ms {
                details.push(format!("run {}", format_ms_seconds(run)));
            }
            format!(
                "{} ({})",
                opt(v.span.map(|s| s.elapsed_ms)),
                details.join(", ")
            )
        }
        None => "unobserved".to_string(),
    };
    format!(
        "lock_wait {}, verification {}, ref_update {}, hooks {}, push {}",
        opt(stages.lock_wait_ms()),
        verification,
        opt(stages.ref_update_ms()),
        opt(stages.hooks_ms()),
        opt(stages.push_ms())
    )
}

fn format_verification_timing(v: &crate::state::VerificationEntry) -> String {
    let wall = match (v.timing.run_ms, v.duration_ms) {
        (Some(run), _) => format!("wall {}", format_ms_seconds(run)),
        (None, Some(legacy)) => format!(
            "wall unmeasured (legacy duration {} includes preparation and waiting)",
            format_ms_seconds(legacy)
        ),
        (None, None) => "wall unmeasured".to_string(),
    };
    let cpu = match (
        crate::gate_work::observed_tree_cpu_ms(&v.timing),
        v.timing.cpu_user_ms,
        v.timing.cpu_system_ms,
    ) {
        (Some(total), Some(user), Some(sys)) => format!(
            "CPU {} (user {}, sys {})",
            format_ms_seconds(total),
            format_ms_seconds(user),
            format_ms_seconds(sys)
        ),
        (Some(total), _, _) => format!("CPU {}", format_ms_seconds(total)),
        (None, _, _) => "CPU unmeasured".to_string(),
    };
    let mut parts = vec![wall, cpu];
    if let Some(prep) = v.timing.prepare_ms {
        parts.push(format!("prepare {}", format_ms_seconds(prep)));
    }
    if let Some(adm) = v.timing.admission_ms {
        parts.push(format!("admission {}", format_ms_seconds(adm)));
    }
    if let Some(wait) = v.timing.wait_ms {
        parts.push(format!("wait {}", format_ms_seconds(wait)));
    }
    parts.join(", ")
}

#[cfg(test)]
mod recorded_model_tests {
    use super::*;

    /// Claim: a later audit's label shows only a model a write may record.
    /// Rejects printing a historical placeholder or the audit's own session id
    /// as the model an audit was read under.
    #[test]
    fn later_read_label_shows_no_defective_model() {
        let later = |model: &str| crate::state::LaterRead {
            event_id: "01EXAMPLE".into(),
            reviewer: "reviewer".into(),
            model: Some(model.into()),
            model_recorded: None,
            session: Some("019a0000-0000-7000-8000-000000000001".into()),
        };
        for defective in ["unknown", "019a0000-0000-7000-8000-000000000001"] {
            let label = later_read_label(&later(defective));
            assert!(label.contains("(model not recorded)"), "{label}");
            assert!(!label.contains(defective), "{label}");
        }
        assert!(later_read_label(&later("gpt-6.1-sol#high")).contains("(gpt-6.1-sol#high)"));
    }

    #[test]
    fn coverage_session_relative_model_is_unrecorded() {
        let coverage: crate::model::DebtCoverage = serde_json::from_value(serde_json::json!({
            "reviewer": "reader", "model": "fixture-recording#high",
            "session": "fixture-recording", "effort": "high"
        }))
        .unwrap();
        assert_eq!(
            debt_coverage_detail(&coverage),
            "reader (model not recorded)"
        );
        assert_eq!(debt_coverage_label(&coverage), "reader");
    }

    #[test]
    fn producer_placeholders_are_unattributed() {
        for model in [
            Some("unknown"),
            Some("m#none"),
            Some("recording-key#low"),
            Some(""),
            None,
        ] {
            let production = DebtProduction {
                planner: None,
                brief_version: None,
                implementer: crate::model::DebtIdentity::new(
                    "codex:unknown".into(),
                    None,
                    Some("codex".into()),
                    model.map(str::to_string),
                    Some("recording-key".into()),
                ),
                orchestrator: None,
                integrator: None,
                trailer_implementers: None,
                following_brief: false,
            };
            let label = debt_production_label(&production);
            assert_eq!(label, "implemented by codex (model not recorded)");
            let mut absent = production;
            absent.implementer.harness = None;
            assert_eq!(
                debt_production_label(&absent),
                "implemented by model not recorded"
            );
        }
    }

    #[test]
    fn check_explanation_covers_every_blocker_variant_including_five_formerly_omitted() {
        let make_event = |payload: crate::model::Payload| crate::model::Event {
            schema_version: crate::model::SCHEMA_VERSION,
            event_id: crate::ids::new_identifier(),
            repository_id: "repo".to_string(),
            change_id: "chg-check".to_string(),
            created_at: chrono::Utc::now(),
            actor: "Lead <lead@example.com>".to_string(),
            actor_source: Some(crate::model::ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            harness: None,
            session: None,
            model: None,
            model_provenance: Default::default(),
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            payload,
        };
        let opened: crate::model::Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "check-me",
            "title": "Check me",
            "profile": "default",
            "target_branch": "master",
            "branch": "arc/check-me",
            "base": "base-0",
        }))
        .unwrap();
        let closed: crate::model::Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-closed",
            "outcome": "integrated",
            "integrated_commit": "head-1",
        }))
        .unwrap();
        let open_state = crate::state::reduce(&[make_event(opened.clone())]).unwrap();
        let closed_state = crate::state::reduce(&[make_event(opened), make_event(closed)]).unwrap();
        let gates = crate::gates::GatesFile::default();
        let policy = crate::policy::PolicyFile::default();
        let empty_deps = || crate::status::BlockerStatus {
            schema: crate::status::BLOCKER_STATUS_SCHEMA,
            blocked: false,
            blockers_ready: Vec::new(),
        };

        // Closed blocker renders `[ ] change is open` with explanation.
        let closed_report = crate::status::build_as_of(
            &closed_state,
            &gates,
            &policy,
            false,
            empty_deps(),
            Vec::new(),
            chrono::Utc::now(),
            None,
            None,
        )
        .unwrap();
        let closed_out = check_explanation(&closed_state, &closed_report);
        assert!(closed_out.contains("  [ ] change is open"), "{closed_out}");
        assert!(
            closed_out.contains("change is already closed"),
            "{closed_out}"
        );
        assert!(closed_out.contains("Exit code: 6 (closed)"), "{closed_out}");

        // ForkBranch and IntegrationMode blockers render unchecked rows with details.
        let mut fork_report = crate::status::build_as_of(
            &open_state,
            &gates,
            &policy,
            false,
            empty_deps(),
            Vec::new(),
            chrono::Utc::now(),
            None,
            Some("fork-exp".to_string()),
        )
        .unwrap();
        fork_report.select_mode(
            crate::integration::Mode::Authoritative,
            Some("authority held by another replica".to_string()),
        );
        let fork_out = check_explanation(&open_state, &fork_report);
        assert!(
            fork_out.contains("  [ ] integration mode allowed"),
            "{fork_out}"
        );
        assert!(
            fork_out.contains("authority held by another replica"),
            "{fork_out}"
        );
        assert!(
            fork_out.contains("  [ ] not an unintegrated fork branch"),
            "{fork_out}"
        );

        // Every Blocker variant in PRIORITY produces a non-empty checklist label
        // and non-empty explanation detail for the five formerly omitted variants.
        for blocker in crate::blockers::PRIORITY {
            let (label, detail) = check_condition_entry(blocker, &open_state, &fork_report);
            assert!(!label.is_empty(), "{blocker:?} must have a checklist label");
            if matches!(
                blocker,
                Blocker::IntegrationMode
                    | Blocker::Closed
                    | Blocker::LandingPending
                    | Blocker::ForkBranch
                    | Blocker::LandsWith
            ) {
                assert!(
                    !detail.is_empty(),
                    "{blocker:?} must have non-empty check --explain detail"
                );
            }
        }
    }
}
