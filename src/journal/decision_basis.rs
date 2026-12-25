use super::*;

#[derive(Default, Serialize)]
pub(super) struct StanceTally {
    #[serde(rename = "for")]
    pub(super) in_favor: usize,
    pub(super) against: usize,
    pub(super) amend: usize,
    pub(super) other: usize,
    /// Position blocks stating no `Position:` line at all. They are the reason
    /// a tally can read as settled while counting nothing: without this, an
    /// undercount is shaped exactly like a real result.
    pub(super) unstated: usize,
}

#[derive(Serialize)]
pub(super) struct Resolution {
    pub(super) outcome: String,
    pub(super) resolver: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision: Option<String>,
    /// Whether the resolving session also authored a position — the norm is
    /// that a contested discussion is resolved by a non-author of the winning
    /// position, so this flag surfaces a resolver who argued a side.
    pub(super) resolver_participated: bool,
    /// Structured decision basis carried from the consuming decision, including
    /// original authority, proposer distinction, exact accepted revision,
    /// operative scope, corrections, and live standing caveats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision_basis: Option<DecisionBasisView>,
}

/// Author of the accepted position, preserved separately from the authorizing
/// decision actor so a proposal never collapses into operator authority.
#[derive(Clone, Serialize)]
pub(crate) struct DecisionProposer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) participant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
}

/// Original recorded and effective authority for a decision, preserving
/// `--on-behalf-of` beside the recording actor.
#[derive(Clone, Serialize)]
pub(crate) struct DecisionAuthority {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recorded_actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) effective_actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) harness: Option<String>,
}

/// One standing artifact-level correction affecting a decision's authority or
/// operative scope.
#[derive(Clone, Serialize)]
pub(crate) struct DecisionBasisCorrection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<String>,
    pub(crate) field: String,
    pub(crate) value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    pub(crate) ts: String,
}

/// Derived structured view of a decision's basis, authority, proposer,
/// operative scope, corrections, and standing caveats.
#[derive(Clone, Serialize)]
pub(crate) struct DecisionBasisView {
    pub(crate) basis: DecisionBasis,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resolves: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) accepted_position: Option<AcceptedPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) accepted_position_status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) current_accepted_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rounds: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recorded_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<String>,
    pub(crate) authority: DecisionAuthority,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) proposer: Option<DecisionProposer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) corrections: Vec<DecisionBasisCorrection>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) remaining_open_questions: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) caveats: Vec<String>,
}

/// Derive the structured decision basis view for an artifact, whether it is a
/// decision itself or a discussion resolved by one.
pub(crate) fn artifact_decision_basis_view(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
) -> Option<DecisionBasisView> {
    derive_decision_basis_view(dir, events, filename).or_else(|| {
        standing_consumption(events, filename)
            .and_then(|event| derive_consumption_decision_basis_view(dir, events, event))
    })
}

/// Derive the structured decision basis view for a local decision artifact,
/// returning `None` for legacy decisions recorded without a typed basis.
pub(crate) fn derive_decision_basis_view(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
) -> Option<DecisionBasisView> {
    let (note_idx, note_event) = events.iter().enumerate().find(|(_, event)| {
        event.known() && event.event == "note" && event.file.as_deref() == Some(filename)
    })?;
    let record = note_event.decision_basis.as_ref()?;
    Some(build_decision_basis_view(
        dir,
        events,
        Some(filename),
        note_idx,
        note_event,
        record,
    ))
}

/// Derive the structured decision basis view carried by a standing `consumed`
/// event, preferring the live local decision artifact so later authority or
/// scope corrections stay visible while falling back to the carried snapshot
/// when the decision lives in another project.
pub(crate) fn derive_consumption_decision_basis_view(
    dir: &Path,
    events: &[JournalEvent],
    consumed_event: &JournalEvent,
) -> Option<DecisionBasisView> {
    if consumed_event.decision_project.is_none() {
        if let Some(decision_file) = consumed_event.decision.as_deref() {
            if let Some(view) = derive_decision_basis_view(dir, events, decision_file) {
                return Some(view);
            }
        }
    }
    let record = consumed_event.decision_basis.as_ref()?;
    let idx = events
        .iter()
        .position(|candidate| std::ptr::eq(candidate, consumed_event))
        .unwrap_or(events.len());
    Some(build_decision_basis_view(
        dir,
        events,
        consumed_event.decision.as_deref(),
        idx,
        consumed_event,
        record,
    ))
}

pub(super) fn build_decision_basis_view(
    dir: &Path,
    events: &[JournalEvent],
    decision_file: Option<&str>,
    source_idx: usize,
    source_event: &JournalEvent,
    record: &DecisionBasisRecord,
) -> DecisionBasisView {
    let decision_amendments = decision_file.map(|file| Amendments::collect(events, file));
    let recorded_actor = source_event.actor.clone();
    let effective_actor = decision_amendments
        .as_ref()
        .and_then(|amendments| amendments.field("artifact", "actor", recorded_actor.as_deref()))
        .map(str::to_string)
        .or_else(|| recorded_actor.clone());
    let recorded_scope = record.scope.clone();
    let effective_scope = decision_amendments
        .as_ref()
        .and_then(|amendments| amendments.field("artifact", "scope", recorded_scope.as_deref()))
        .map(str::to_string)
        .or_else(|| recorded_scope.clone());

    let corrections: Vec<DecisionBasisCorrection> = decision_file
        .map(|file| {
            events
                .iter()
                .filter(|event| {
                    event.known()
                        && event.event == "correction"
                        && event.file.as_deref() == Some(file)
                        && event.target.as_deref() == Some("artifact")
                        && matches!(event.field.as_deref(), Some("actor" | "scope"))
                })
                .filter_map(|event| {
                    Some(DecisionBasisCorrection {
                        id: event.amendment_id.clone(),
                        field: event.field.clone()?,
                        value: event.value.clone()?,
                        note: event.note.clone(),
                        actor: event.actor.clone(),
                        ts: event.ts.clone(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let authority = DecisionAuthority {
        recorded_actor: recorded_actor.clone(),
        effective_actor: effective_actor.clone(),
        on_behalf_of: source_event.on_behalf_of.clone(),
        model: source_event.model.clone(),
        harness: source_event.harness().map(str::to_string),
    };

    let accepted_position = match (
        record.accepted_position.as_ref(),
        record.accepted_revision.as_ref(),
    ) {
        (Some(id), Some(revision)) => Some(AcceptedPosition {
            id: id.clone(),
            revision: revision.clone(),
        }),
        _ => None,
    };

    let mut accepted_position_status: Option<&'static str> = None;
    let mut current_accepted_revision: Option<String> = None;
    let mut proposer: Option<DecisionProposer> = None;
    let mut remaining_open_questions: Vec<String> = Vec::new();
    let mut caveats: Vec<String> = Vec::new();

    if let Some(target_file) = record.resolves.as_deref() {
        remaining_open_questions.extend(unanswered_questions(events, target_file));
        let target_body = artifact_body_path(dir, target_file)
            .and_then(|path| std::fs::read_to_string(path).ok());
        let resolved = resolve_artifact_entries(dir, events, target_file, target_body.as_deref());
        let target_amendments = resolved.effective_amendments(events, target_file);
        if let Some(accepted) = &accepted_position {
            let pos_event = resolved.position_event(accepted.id.as_str());
            if let Some(pos_event) = pos_event {
                proposer = Some(DecisionProposer {
                    participant: position_party(pos_event, &target_amendments),
                    actor: target_amendments
                        .field(&accepted.id, "actor", pos_event.actor.as_deref())
                        .map(str::to_string),
                    on_behalf_of: pos_event.on_behalf_of.clone(),
                });
                if target_amendments.is_retracted(&accepted.id) {
                    accepted_position_status = Some("retracted");
                    caveats.push("accepted-position-retracted".to_string());
                } else if target_body.is_some() {
                    if let Some(block_body) = resolved.position_block_body(accepted.id.as_str()) {
                        match position_revision(
                            pos_event,
                            block_body,
                            &target_amendments,
                            events,
                            target_file,
                        ) {
                            Ok(rev) if rev == accepted.revision => {
                                accepted_position_status = Some("matched");
                            }
                            Ok(rev) => {
                                accepted_position_status = Some("edited");
                                current_accepted_revision = Some(rev);
                                caveats.push("accepted-position-edited".to_string());
                            }
                            Err(_) => {
                                accepted_position_status = Some("missing");
                                caveats.push("accepted-position-missing".to_string());
                            }
                        }
                    } else {
                        accepted_position_status = Some("missing");
                        caveats.push("accepted-position-missing".to_string());
                    }
                } else {
                    accepted_position_status = Some("missing");
                    caveats.push("accepted-position-missing".to_string());
                }
            } else {
                accepted_position_status = Some("missing");
                caveats.push("accepted-position-missing".to_string());
            }
        }
        let reopened_after = events
            .iter()
            .enumerate()
            .skip(source_idx.saturating_add(1))
            .any(|(_, event)| {
                event.known()
                    && event.file.as_deref() == Some(target_file)
                    && event.event == "reopened"
            });
        if reopened_after {
            caveats.push("discussion-reopened".to_string());
        }
    }
    if let Some(file) = decision_file {
        for q in unanswered_questions(events, file) {
            if !remaining_open_questions.contains(&q) {
                remaining_open_questions.push(q);
            }
        }
    }
    remaining_open_questions.sort();
    remaining_open_questions.dedup();
    if !remaining_open_questions.is_empty() {
        caveats.push("open-questions-remain".to_string());
    }
    if authority.effective_actor != authority.recorded_actor {
        caveats.push("authority-corrected".to_string());
    }
    if effective_scope != recorded_scope {
        caveats.push("scope-corrected".to_string());
    }
    if decision_file.is_some_and(|file| is_consumed(events, file)) {
        caveats.push("decision-consumed".to_string());
    }

    DecisionBasisView {
        basis: record.basis,
        decision: decision_file.map(str::to_string),
        resolves: record.resolves.clone(),
        accepted_position,
        accepted_position_status,
        current_accepted_revision,
        rounds: record.rounds,
        recorded_scope,
        scope: effective_scope,
        authority,
        proposer,
        corrections,
        remaining_open_questions,
        caveats,
    }
}

/// Format a structured decision basis into concise human-readable lines for
/// `discussion`, `show` (stderr), and `consume`.
pub(super) fn format_decision_basis_lines(view: &DecisionBasisView) -> Vec<String> {
    let mut lines = Vec::new();
    let mut summary_parts = vec![view.basis.as_str().to_string()];
    if let Some(resolves) = &view.resolves {
        summary_parts.push(format!("resolves {resolves}"));
    }
    if let Some(accepted) = &view.accepted_position {
        let short_rev = accepted.revision.get(..19).unwrap_or(&accepted.revision);
        let status = view
            .accepted_position_status
            .filter(|status| *status != "matched")
            .map(|status| format!(" [{status}]"))
            .unwrap_or_default();
        summary_parts.push(format!("accepted {} ({short_rev}){status}", accepted.id));
    }
    if let Some(rounds) = view.rounds {
        summary_parts.push(format!(
            "{rounds} round{}",
            if rounds == 1 { "" } else { "s" }
        ));
    }
    if let Some(scope) = &view.scope {
        summary_parts.push(format!("scope: {scope}"));
    }
    lines.push(format!("decision basis: {}", summary_parts.join(" · ")));

    let mut auth_parts = Vec::new();
    if let Some(actor) = &view.authority.effective_actor {
        if view.authority.recorded_actor.as_deref() != Some(actor.as_str()) {
            let original = view
                .authority
                .recorded_actor
                .as_deref()
                .unwrap_or("unattributed");
            auth_parts.push(format!("actor {actor} (corrected from {original})"));
        } else {
            auth_parts.push(format!("actor {actor}"));
        }
    }
    if let Some(obo) = &view.authority.on_behalf_of {
        auth_parts.push(format!("on behalf of {obo}"));
    }
    if let Some(proposer) = &view.proposer {
        if let Some(label) = proposer
            .participant
            .as_deref()
            .or(proposer.actor.as_deref())
            .or(proposer.on_behalf_of.as_deref())
        {
            auth_parts.push(format!("proposed by {label}"));
        }
    }
    if !auth_parts.is_empty() {
        lines.push(format!("authority: {}", auth_parts.join(" · ")));
    }
    if !view.remaining_open_questions.is_empty() {
        lines.push(format!(
            "remaining open questions: {}",
            view.remaining_open_questions.join(", ")
        ));
    }
    if !view.caveats.is_empty() {
        lines.push(format!("caveats: {}", view.caveats.join(", ")));
    }
    lines
}
