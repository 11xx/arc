use super::*;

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
pub(super) fn event_prefix(event: &Event) -> String {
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
pub(super) fn receipt_label(receipt: &crate::model::ReceiptReference) -> String {
    format!(
        "receipt `{}` (file sha256 `{}`)",
        receipt.key,
        short_sha(&receipt.receipt_digest)
    )
}

/// The dispositions the read `event_id` published inside its own event.
pub(super) fn inline_dispositions<'a>(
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

pub(super) fn disposition_summary(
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

pub(super) fn first_line(body: &str) -> String {
    body.lines().next().unwrap_or_default().to_string()
}
