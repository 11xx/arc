use crate::commands::ArcAlternative;
use crate::model::{DebtCoverage, DebtIdentity, DebtMissing, DebtProduction, Event, Payload};
use crate::state::{ChangeState, DebtStanding};
use crate::status::{Blocker, BriefBaseDrift, GateStatus, StatusReport};
use std::collections::BTreeMap;
use std::fmt::Write;

mod blockers;
mod document;
mod events;
mod gate_lines;
mod probes;
pub use blockers::*;
pub use document::*;
pub use events::*;
pub use gate_lines::*;
pub(crate) use probes::*;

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
mod recorded_model_tests;
