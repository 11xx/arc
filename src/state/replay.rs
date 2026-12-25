use super::*;

/// Resolve a prefix to exactly one identifier, preferring an exact match.
/// An ambiguous prefix refuses rather than picking the first candidate: the
/// resolved id is written canonically into an append-only event, so guessing
/// wrong is both permanent and silent.
pub fn resolve_unique_id<'a>(
    candidates: impl Iterator<Item = &'a str>,
    needle: &str,
    noun: &str,
) -> Result<String> {
    let mut prefixed = Vec::new();
    for candidate in candidates {
        if candidate == needle {
            return Ok(candidate.to_string());
        }
        if candidate.starts_with(needle) {
            prefixed.push(candidate);
        }
    }
    match prefixed.len() {
        0 => bail!("no {noun} matches {needle:?}"),
        1 => Ok(prefixed[0].to_string()),
        _ => bail!("ambiguous {noun} {needle:?}"),
    }
}

/// The same reduction, with every recorded revision followed forward through
/// the repository's recorded history rewrites.
///
/// The ledger is append-only and stays exactly as written; this is the view,
/// and a view's job is to answer in terms of the repository the reader has. A
/// projection that repeated pre-rewrite revisions would report a change whose
/// head does not match its own patchset, whose gates ran somewhere else, and
/// whose waiver covers a commit nobody can name — all of it derived from a
/// rewrite that changed no content.
#[cfg(test)]
pub fn reduce_following(events: &[Event], rewrites: &RewriteMap) -> Result<ChangeState> {
    reduce_following_with_repository(events, rewrites, &[])
}

pub fn reduce_following_with_repository(
    events: &[Event],
    rewrites: &RewriteMap,
    repository: &[Event],
) -> Result<ChangeState> {
    let mut state = reduce_with_repository(events, rewrites, repository)?;
    state.follow_rewrites(rewrites)?;
    Ok(state)
}

pub(crate) fn reduce_following_with_shared_rewrites(
    events: &[Event],
    rewrites: &std::sync::Arc<RewriteMap>,
    repository: &[Event],
) -> Result<ChangeState> {
    let mut state = reduce_with_repository(events, rewrites, repository)?;
    state.follow_rewrites_shared(rewrites)?;
    Ok(state)
}

pub(crate) fn empty_rewrites() -> std::sync::Arc<RewriteMap> {
    static EMPTY: std::sync::OnceLock<std::sync::Arc<RewriteMap>> = std::sync::OnceLock::new();
    std::sync::Arc::clone(EMPTY.get_or_init(|| std::sync::Arc::new(RewriteMap::default())))
}

/// Replay recorded structure without deciding which claims can authorize
/// this receiver. Eligibility belongs to `apply_privilege_scope`; changing
/// receiver trust cannot invalidate recorded references or later facts.
/// Without a rewrite map, a change that needs one does not replay, so every
/// production reader supplies repository facts to resolve baseline references.
#[cfg(test)]
pub fn reduce(events: &[Event]) -> Result<ChangeState> {
    reduce_with_rewrites(events, &RewriteMap::default())
}

/// Replay at recorded revisions, using active rewrites only to establish a
/// falsification reference's identity. The failure event remains authoritative.
#[cfg(test)]
pub fn reduce_with_rewrites(events: &[Event], rewrites: &RewriteMap) -> Result<ChangeState> {
    reduce_with_repository(events, rewrites, &[])
}

pub fn reduce_with_repository(
    events: &[Event],
    rewrites: &RewriteMap,
    repository: &[Event],
) -> Result<ChangeState> {
    let baselines: BTreeMap<_, _> = if events
        .iter()
        .any(|event| matches!(event.payload, Payload::VerificationBaseReused { .. }))
    {
        repository
            .iter()
            .filter_map(|event| match &event.payload {
                Payload::GateBaselineRecorded { baseline } => {
                    Some((event.event_id.as_str(), baseline.as_ref()))
                }
                _ => None,
            })
            .collect()
    } else {
        BTreeMap::new()
    };
    let replies = events
        .iter()
        .filter(|event| matches!(event.payload, Payload::ReplyAdded { .. }))
        .collect::<Vec<_>>();
    let mut iter = events
        .iter()
        .filter(|event| !matches!(event.payload, Payload::ReplyAdded { .. }));
    let first = iter.next();
    let (mut state, first_event) = match first {
        Some(ev) => match &ev.payload {
            Payload::ChangeOpened {
                slug,
                title,
                profile,
                target_branch,
                branch,
                base,
                worktree,
                worktree_created,
                worktree_owner_token,
                blocked_by,
                tags,
                journal_ref,
                journal_ref_digest,
                from_fork,
                dangerous,
                inherited_brief_scaffold,
                review_rounds,
                review_rounds_unlimited,
                milestone_review_rounds,
                final_round_max_lines,
                milestone_final_round_max_lines,
                inherited_must_read,
                branch_created,
                checkout_host,
            } => (
                ChangeState {
                    budget_raises: Vec::new(),
                    budget_suspensions: Vec::new(),
                    direct_executions: BTreeMap::new(),
                    provisional_signature_successors: BTreeMap::new(),
                    recovered_falsification_revisions: BTreeSet::new(),
                    provisional_integrations: Vec::new(),
                    provisional_resolutions: Vec::new(),
                    privilege_scope: None,
                    review_clearance: Default::default(),
                    review_context: None,
                    schema: CHANGE_STATE_SCHEMA,
                    model_attributions: BTreeMap::new(),
                    contribution_roles: BTreeMap::new(),
                    contribution_role_meta: BTreeMap::new(),
                    role_corrections: Vec::new(),
                    dangerous: *dangerous,
                    dirty_tree_waiver: None,
                    iterating: false,
                    change_id: ev.change_id.clone(),
                    slug: slug.clone(),
                    title: title.clone(),
                    profile: profile.clone(),
                    target_branch: target_branch.clone(),
                    branch: branch.clone(),
                    base: base.clone(),
                    worktree: worktree.clone(),
                    worktree_created: *worktree_created,
                    worktree_owner_token: worktree_owner_token.clone(),
                    branch_created: *branch_created,
                    checkout_host: checkout_host.clone(),
                    slot: None,
                    opened_by: ev.actor.clone(),
                    opened_on_behalf_of: ev.on_behalf_of.clone(),
                    opened_harness: ev.harness.clone(),
                    opened_model: ev.model.clone(),
                    opened_session: ev.session.clone(),
                    opened_session_link: ev.session_link.clone(),
                    journal_ref: journal_ref.clone(),
                    journal_ref_digest: journal_ref_digest.clone(),
                    from_fork: from_fork.clone(),
                    inherited_brief_scaffold: inherited_brief_scaffold.clone(),
                    review_round_origin: (ev.event_id.clone(), ev.repository_id.clone()),
                    review_rounds: *review_rounds,
                    review_rounds_unlimited: *review_rounds_unlimited,
                    review_rounds_override: None,
                    correction_reports: Vec::new(),
                    guard_decisions: Vec::new(),
                    milestone_review_rounds: *milestone_review_rounds,
                    final_round_max_lines: *final_round_max_lines,
                    milestone_final_round_max_lines: *milestone_final_round_max_lines,
                    inherited_must_read: inherited_must_read.clone(),
                    blocked_by: blocked_by.clone(),
                    tags: tags.clone(),
                    assigned_to: None,
                    priority: 0,
                    opened_at: ev.created_at,
                    patchsets: Vec::new(),
                    briefs: Vec::new(),
                    changelog: None,
                    messages: Vec::new(),
                    comments: Vec::new(),
                    findings: BTreeMap::new(),
                    verdicts: Vec::new(),
                    external_verdicts: Vec::new(),
                    ready_to_send: None,
                    audit_verdicts: Vec::new(),
                    audit_findings: BTreeMap::new(),
                    debt: None,
                    superseded_debt: None,
                    debt_importance_history: Vec::new(),
                    blocked_on_stages: Vec::new(),
                    lands_with: Vec::new(),
                    cross_repo_lands_with: Vec::new(),
                    pending_landing: None,
                    verifications: Vec::new(),
                    post_integration_verifications: Vec::new(),
                    set_aside: Vec::new(),
                    verification_runs: Vec::new(),
                    claim: None,
                    retired_claim_ids: BTreeSet::new(),
                    holds: BTreeMap::new(),
                    closure: None,
                    kept: Vec::new(),
                    forge: crate::forge::ForgeState::default(),
                    round_trip: crate::forge_round_trip::RoundTrip::default(),
                    rewrites: empty_rewrites(),
                },
                ev,
            ),
            _ => bail!(
                "change {} ledger does not start with change-opened",
                ev.change_id
            ),
        },
        None => bail!("empty event ledger"),
    };
    let _ = first_event;
    state.model_attributions = events
        .iter()
        .filter(|event| {
            event.model_provenance.model_source.is_some()
                || event.model_provenance.model_unavailable.is_some()
        })
        .map(|event| {
            (
                event.event_id.clone(),
                ModelAttribution {
                    model: event.model.clone(),
                    provenance: event.model_provenance.clone(),
                    session_verdict: None,
                },
            )
        })
        .collect();

    let recording_origins: BTreeMap<&str, &str> = events
        .iter()
        .map(|event| (event.event_id.as_str(), event.repository_id.as_str()))
        .collect();
    let legacy_link = |links: &[crate::forge::ForgeLinkRecord], event: &Event| {
        links
            .iter()
            .rev()
            .find(|link| {
                recording_origins.get(link.event_id.as_str()).copied()
                    == Some(event.repository_id.as_str())
            })
            .map(|link| link.event_id.clone())
    };
    let mut read_documents = BTreeMap::new();
    let mut conflicting_reads = BTreeSet::new();
    for event in events {
        if let Payload::ForgeObservationRecorded { observation } = &event.payload {
            if read_documents
                .insert(observation.read_id.as_str(), observation)
                .is_some_and(|old| old != observation)
            {
                conflicting_reads.insert(observation.read_id.as_str());
            }
        }
    }
    let mut legacy_checks_binding = false;
    for ev in iter {
        crate::gate_work::validate_event(ev)?;
        if let Payload::BriefRecorded { caused_by, .. } = &ev.payload {
            crate::operator_corrections::validate_brief(&state, ev, caused_by)?;
        }
        if matches!(
            ev.payload,
            Payload::BriefRecorded { .. } | Payload::PatchsetAdded { .. }
        ) {
            for record in state
                .guard_decisions
                .iter_mut()
                .rev()
                .take_while(|r| r.next_scope_event.is_none())
            {
                record.next_scope_event = Some(ev.event_id.clone());
            }
        }
        let projection_error =
            crate::forge_observation::projection_error(&ev.payload, &state.forge);
        if let Some(message) = &projection_error {
            state
                .forge
                .diagnostics
                .push(crate::forge_observation::ForgeDiagnostic {
                    event_id: ev.event_id.clone(),
                    kind: "projection-unresolved",
                    message: message.clone(),
                });
        }
        match &ev.payload {
            Payload::ChangeOpened { .. } => {
                bail!("duplicate change-opened event {}", ev.event_id)
            }
            Payload::ChangeCheckoutBound {
                branch,
                worktree,
                worktree_created,
                worktree_owner_token,
                checkout_host,
            } => {
                if branch != &state.branch {
                    bail!(
                        "checkout binding branch {branch:?} differs from change branch {:?}",
                        state.branch
                    );
                }
                state.worktree = Some(worktree.clone());
                state.worktree_created = *worktree_created;
                state.worktree_owner_token = worktree_owner_token.clone();
                state.checkout_host = checkout_host.clone();
            }
            Payload::SlotLeased {
                root,
                slot,
                path,
                token,
            } => {
                state.slot = Some(SlotRecord {
                    root: root.clone(),
                    slot: slot.clone(),
                    path: path.clone(),
                    token: token.clone(),
                    released: false,
                });
            }
            Payload::SlotReleased { slot, token } => {
                if let Some(record) = state
                    .slot
                    .as_mut()
                    .filter(|record| &record.slot == slot && &record.token == token)
                {
                    record.released = true;
                }
            }
            Payload::ChangeRolesAsserted {
                asserted,
                withdrawn,
            } => {
                crate::trailers::validate_roles(asserted)?;
                crate::trailers::validate_roles(withdrawn)?;
                for (role, values) in withdrawn {
                    if let Some(current) = state.contribution_roles.get_mut(role) {
                        current.retain(|value| !values.contains(value));
                    }
                    for value in values {
                        state
                            .contribution_role_meta
                            .remove(&(role.clone(), value.clone()));
                    }
                }
                let latest_patchset_idx = state.patchsets.len().checked_sub(1);
                for (role, values) in asserted {
                    let current = state.contribution_roles.entry(role.clone()).or_default();
                    for value in values {
                        if !current.contains(value) {
                            current.push(value.clone());
                            state.contribution_role_meta.insert(
                                (role.clone(), value.clone()),
                                RoleAssertionMeta {
                                    after_patchset: latest_patchset_idx,
                                },
                            );
                        }
                    }
                }
                state
                    .contribution_roles
                    .retain(|_, values| !values.is_empty());
            }
            Payload::RoleCorrectionRecorded {
                scope,
                asserted,
                withdrawn,
                reason,
            } => {
                if !state
                    .closure
                    .as_ref()
                    .is_some_and(|closure| closure.outcome == Closure::Integrated)
                {
                    bail!(
                        "post-integration role correction {} comes before change {} integrated",
                        ev.event_id,
                        state.change_id
                    );
                }
                scope.validate()?;
                crate::trailers::validate_roles(asserted)?;
                crate::trailers::validate_roles(withdrawn)?;
                if asserted.is_empty() && withdrawn.is_empty() {
                    bail!(
                        "post-integration role correction {} carries neither assertions nor withdrawals",
                        ev.event_id
                    );
                }
                for (role, values) in asserted {
                    if let Some(removed) = withdrawn.get(role) {
                        for value in values {
                            if removed.contains(value) {
                                bail!(
                                    "post-integration role correction {} both asserts and withdraws {role}: {value}",
                                    ev.event_id
                                );
                            }
                        }
                    }
                }
                if reason.as_deref().is_some_and(|r| r.trim().is_empty()) {
                    bail!(
                        "post-integration role correction {} carries a blank reason",
                        ev.event_id
                    );
                }
                state.role_corrections.push(RoleCorrectionEntry {
                    event_id: ev.event_id.clone(),
                    created_at: ev.created_at,
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    harness: ev.harness.clone(),
                    model: ev.model.clone(),
                    session: ev.session.clone(),
                    origin_replica_id: ev.repository_id.clone(),
                    scope: scope.clone(),
                    asserted: asserted.clone(),
                    withdrawn: withdrawn.clone(),
                    reason: reason.clone(),
                    withdrawal: None,
                });
            }
            Payload::RoleCorrectionWithdrawn {
                correction_event_id,
                reason,
            } => {
                if !state
                    .closure
                    .as_ref()
                    .is_some_and(|closure| closure.outcome == Closure::Integrated)
                {
                    bail!(
                        "post-integration role correction withdrawal {} comes before change {} integrated",
                        ev.event_id,
                        state.change_id
                    );
                }
                if reason.as_deref().is_some_and(|r| r.trim().is_empty()) {
                    bail!(
                        "post-integration role correction withdrawal {} carries a blank reason",
                        ev.event_id
                    );
                }
                let Some(entry) = state
                    .role_corrections
                    .iter_mut()
                    .find(|entry| entry.event_id == *correction_event_id)
                else {
                    bail!(
                        "post-integration role correction withdrawal {} references unknown correction {:?}",
                        ev.event_id,
                        correction_event_id
                    );
                };
                if let Some(existing) = &entry.withdrawal {
                    bail!(
                        "post-integration role correction {} was already withdrawn by {}",
                        correction_event_id,
                        existing.event_id
                    );
                }
                entry.withdrawal = Some(RoleCorrectionWithdrawal {
                    event_id: ev.event_id.clone(),
                    created_at: ev.created_at,
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    harness: ev.harness.clone(),
                    model: ev.model.clone(),
                    session: ev.session.clone(),
                    origin_replica_id: ev.repository_id.clone(),
                    reason: reason.clone(),
                });
            }
            Payload::IterationScopeSet { iterating } => {
                state.iterating = *iterating;
            }
            Payload::MetadataUpdated {
                add_blocked_by,
                remove_blocked_by,
                add_tags,
                remove_tags,
                assign,
                priority,
            } => {
                state
                    .blocked_by
                    .retain(|id| !remove_blocked_by.contains(id));
                for id in add_blocked_by {
                    if !state.blocked_by.contains(id) {
                        state.blocked_by.push(id.clone());
                    }
                }
                state.tags.retain(|tag| !remove_tags.contains(tag));
                for tag in add_tags {
                    if !state.tags.contains(tag) {
                        state.tags.push(tag.clone());
                    }
                }
                state.blocked_by.sort();
                state.tags.sort();
                // Latest assignment wins; an empty value clears it.
                if let Some(assign) = assign {
                    let trimmed = assign.trim();
                    state.assigned_to = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                if let Some(priority) = priority {
                    state.priority = *priority;
                }
            }
            Payload::Message {
                message_type,
                severity,
                summary,
                detail,
                metadata,
                delivery,
            } => state.messages.push(MessageEntry {
                event_id: ev.event_id.clone(),
                message_type: *message_type,
                severity: *severity,
                summary: summary.clone(),
                detail: detail.clone(),
                metadata: metadata.clone(),
                delivery: delivery.clone(),
                actor: ev.actor.clone(),
                harness: ev.harness.clone(),
                session: ev.session.clone(),
                session_link: ev.session_link.clone(),
                created_at: ev.created_at,
            }),
            Payload::BriefRecorded {
                title,
                body,
                caused_by,
                base_revision,
                acceptance_probes,
                plan_ref,
                plan_slice,
                plan_source,
                must_read,
                scaffold,
                required_sections,
                siblings_mode,
                siblings,
            } => state.briefs.push(Brief {
                origin: ev.repository_id.clone(),
                event_id: ev.event_id.clone(),
                ts: ev.created_at,
                actor: ev.actor.clone(),
                on_behalf_of: ev.on_behalf_of.clone(),
                harness: ev.harness.clone(),
                model: ev.model.clone(),
                session: ev.session.clone(),
                session_link: ev.session_link.clone(),
                title: title.clone(),
                body: body.clone(),
                caused_by: caused_by.clone(),
                base_revision: base_revision.clone(),
                acceptance_probes: acceptance_probes.clone(),
                plan_ref: plan_ref.clone(),
                plan_slice: plan_slice.clone(),
                plan_source: plan_source.as_ref().map(PlanSource::validated),
                must_read: must_read.clone(),
                scaffold: scaffold.clone(),
                required_sections: required_sections.clone(),
                siblings_mode: *siblings_mode,
                siblings: siblings.clone(),
            }),
            Payload::ChangelogRecorded {
                category,
                body,
                supersedes,
                no_entry_reason,
            } => {
                state.changelog = Some(ChangelogEntry {
                    event_id: ev.event_id.clone(),
                    category: category.clone(),
                    body: body.clone(),
                    supersedes: supersedes.clone(),
                    no_entry_reason: no_entry_reason.clone(),
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    harness: ev.harness.clone(),
                    session: ev.session.clone(),
                    session_link: ev.session_link.clone(),
                    created_at: ev.created_at,
                });
            }
            Payload::PatchsetAdded {
                budget_raise_ids,
                patchset_id,
                base,
                head,
                merge_base,
                replayed_identical_from,
                brief_ref,
                author_name,
                author_email,
                committer_name,
                committer_email,
                contributors,
                claim_id,
                claim_actor,
                journal_refs,
                thread,
                candidate,
                inherited_authors,
                rebase_started_at,
                footprint,
            } => {
                if let Some(claim_id) = claim_id {
                    crate::ids::validate_id_component(claim_id)?;
                }
                if let Some(claim) = state
                    .claim
                    .as_mut()
                    .filter(|claim| claim_id.as_deref() == Some(claim.claim_id.as_str()))
                {
                    claim.last_activity_at = ev.created_at;
                    claim.progress = Some(StageProgress {
                        stage: ClaimStage::Snapshotted,
                        note: None,
                        blocker: None,
                        changed_at: ev.created_at,
                    });
                }
                let author = git_identity(author_name, author_email);
                let committer = git_identity(committer_name, committer_email);
                let brief_version = brief_ref
                    .as_ref()
                    .map(|brief_ref| {
                        state
                            .briefs
                            .iter()
                            .position(|brief| brief.event_id == brief_ref.event_id)
                            .map(|index| index + 1)
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "patchset {patchset_id} references unknown or later brief {}",
                                    brief_ref.event_id
                                )
                            })
                    })
                    .transpose()?;
                let provenance_mismatch = provenance_mismatch(
                    crate::config::GitIdentityMode::PerActor,
                    claim_actor.as_deref(),
                    author.as_ref(),
                    committer.as_ref(),
                );
                state.patchsets.push(Patchset {
                    budget_raise_ids: budget_raise_ids.clone(),
                    id: patchset_id.clone(),
                    actor: ev.actor.clone(),
                    model: ev.recorder_model().map(str::to_owned),
                    harness: ev.harness.clone(),
                    session: ev.session.clone(),
                    session_link: ev.session_link.clone(),
                    actor_source: ev.actor_source,
                    on_behalf_of: ev.on_behalf_of.clone(),
                    inherited_authors: inherited_authors.clone(),
                    base: base.clone(),
                    head: head.clone(),
                    approved_head: head.clone(),
                    merge_base: merge_base.clone(),
                    replayed_identical_from: replayed_identical_from.clone(),
                    replay_origin: replayed_identical_from
                        .as_ref()
                        .map(|_| (ev.event_id.clone(), ev.repository_id.clone())),
                    mechanical_rebase: rebase_started_at.is_some(),
                    brief_ref: brief_ref.clone(),
                    brief_version,
                    author,
                    committer,
                    contributors: contributors.clone(),
                    claim_id: claim_id.clone(),
                    claim_actor: claim_actor.clone(),
                    journal_refs: journal_refs.clone(),
                    thread: thread.clone(),
                    candidate: candidate.clone(),
                    footprint: footprint.clone(),
                    provenance_mismatch,
                    created_at: ev.created_at,
                });
            }
            Payload::PatchsetAttributionAmended {
                patchset_id,
                contributors,
            } => {
                crate::ids::validate_id_component(patchset_id)?;
                if contributors.is_empty() {
                    bail!(
                        "patchset attribution amendment {} must name at least one contributor",
                        ev.event_id
                    );
                }
                let Some(patchset) = state
                    .patchsets
                    .iter_mut()
                    .find(|patchset| patchset.id == *patchset_id)
                else {
                    bail!(
                        "patchset attribution amendment {} references unknown patchset {patchset_id}",
                        ev.event_id
                    );
                };
                if let Some(verdict) = state
                    .verdicts
                    .iter()
                    .find(|verdict| verdict.patchset_id == *patchset_id)
                {
                    bail!(
                        "patchset {patchset_id} attribution cannot be amended after verdict {}",
                        verdict.event_id
                    );
                }
                patchset.replayed_identical_from = None;
                patchset.contributors = contributors.clone();
            }
            Payload::ClaimSet {
                claim_id,
                ttl_seconds,
                stage_budgets,
                displaced,
            } => {
                let harness = ev
                    .harness
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("claim event {} has no harness", ev.event_id))?;
                let session = ev
                    .session
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("claim event {} has no session", ev.event_id))?;
                let owner = ClaimIdentity {
                    actor: ev.actor.clone(),
                    harness,
                    session,
                };
                crate::ids::validate_id_component(claim_id)?;
                if let Some(displaced) = displaced {
                    crate::ids::validate_id_component(&displaced.claim_id)?;
                    state.retired_claim_ids.insert(displaced.claim_id.clone());
                    if state
                        .claim
                        .as_ref()
                        .is_some_and(|claim| claim.claim_id == displaced.claim_id)
                    {
                        state.claim = None;
                    }
                }
                let claim_id = claim_id.clone();
                if state.retired_claim_ids.contains(&claim_id) {
                    continue;
                }
                // Histories produced before transition locking (or merged by
                // import) may contain two acquisitions that both observed no
                // live owner. The first replayed owner wins until release or
                // expiry; the stale contender remains observable in the raw
                // ledger without taking over the typed view.
                if let Some(current) = state.claim.as_ref() {
                    let active = claim_timing_at(current, ev.created_at).active;
                    if current.claim_id == claim_id {
                        if current.owner != owner || !active {
                            if !active {
                                state.retired_claim_ids.insert(claim_id);
                                state.claim = None;
                            }
                            continue;
                        }
                    } else if active {
                        state.retired_claim_ids.insert(claim_id);
                        continue;
                    } else {
                        state.retired_claim_ids.insert(current.claim_id.clone());
                    }
                }
                let renewal = state.claim.as_ref().filter(|claim| {
                    claim.claim_id == claim_id
                        && claim.owner == owner
                        && claim_timing_at(claim, ev.created_at).active
                });
                let claimed_at = renewal.map_or(ev.created_at, |claim| claim.claimed_at);
                let progress = renewal.and_then(|claim| claim.progress.clone());
                let carried = renewal.and_then(|claim| claim.displaced.clone());
                state.claim = Some(ClaimState {
                    claim_id,
                    owner,
                    ttl_seconds: *ttl_seconds,
                    stage_budgets: stage_budgets.clone(),
                    claimed_at,
                    last_activity_at: ev.created_at,
                    progress,
                    displaced: displaced.clone().or(carried),
                });
            }
            Payload::ClaimReleased { claim_id } => {
                crate::ids::validate_id_component(claim_id)?;
                if state
                    .claim
                    .as_ref()
                    .is_some_and(|claim| claim.claim_id == *claim_id)
                {
                    state.claim = None;
                }
                state.retired_claim_ids.insert(claim_id.clone());
            }
            Payload::StageSet {
                claim_id,
                stage,
                note,
                blocker,
            } => {
                crate::ids::validate_id_component(claim_id)?;
                if *stage == ClaimStage::BlockedOn {
                    state.blocked_on_stages.push(ev.event_id.clone());
                }
                if *stage != ClaimStage::BlockedOn && blocker.is_some() {
                    bail!("non-blocked stage {} carries a blocker", ev.event_id);
                }
                match blocker {
                    Some(BlockerRef::Brief { brief_event_id }) => {
                        crate::ids::validate_id_component(brief_event_id)?;
                        if !state
                            .briefs
                            .iter()
                            .any(|brief| brief.event_id == *brief_event_id)
                        {
                            bail!(
                                "blocked-on stage {} references unknown or later brief {brief_event_id}",
                                ev.event_id
                            );
                        }
                    }
                    Some(BlockerRef::Finding { finding_id }) => {
                        crate::ids::validate_id_component(finding_id)?;
                        if !state.findings.contains_key(finding_id) {
                            bail!(
                                "blocked-on stage {} references unknown or later finding {finding_id}",
                                ev.event_id
                            );
                        }
                    }
                    Some(BlockerRef::Change { change_id }) => {
                        crate::ids::validate_id_component(change_id)?;
                    }
                    Some(BlockerRef::External) | None => {}
                }
                if state.retired_claim_ids.contains(claim_id) {
                    continue;
                }
                let Some(claim) = state.claim.as_mut() else {
                    // A concurrently appended release can sort before an
                    // already-authorized stage event. Keep the raw transition,
                    // but do not let it make all subsequent typed replay fail.
                    continue;
                };
                if claim_id != &claim.claim_id {
                    continue;
                }
                if claim.owner.actor != ev.actor
                    || ev.harness.as_deref() != Some(claim.owner.harness.as_str())
                    || ev.session.as_deref() != Some(claim.owner.session.as_str())
                {
                    continue;
                }
                if !claim_timing_at(claim, ev.created_at).active {
                    continue;
                }
                claim.last_activity_at = ev.created_at;
                claim.progress = Some(StageProgress {
                    stage: *stage,
                    note: note.clone(),
                    blocker: blocker.clone(),
                    changed_at: ev.created_at,
                });
            }
            Payload::ContextKept {
                kind,
                body,
                evidence,
                cites,
            } => state.kept.push(KeptContext {
                event_id: ev.event_id.clone(),
                kind: *kind,
                body: body.clone(),
                evidence: evidence.clone(),
                cites: cites.clone(),
                actor: ev.actor.clone(),
                created_at: ev.created_at,
            }),
            // A review start bounds a reviewer's span in a cost view and
            // changes no state.
            Payload::ReviewStarted { .. } => {}
            Payload::CommentAdded {
                body,
                patchset_id,
                anchor,
            } => state.comments.push(CommentEntry {
                event_id: ev.event_id.clone(),
                actor: ev.actor.clone(),
                body: body.clone(),
                patchset_id: patchset_id.clone(),
                anchor: anchor.clone(),
                replies: Vec::new(),
            }),
            Payload::FindingAdded {
                forge_sources,
                finding_id,
                blocking,
                tags,
                severity,
                summary,
                body,
                patchset_id,
                anchor,
            } => {
                state.findings.insert(
                    finding_id.clone(),
                    FindingState {
                        forge_sources: forge_sources.clone(),
                        id: finding_id.clone(),
                        blocking: *blocking,
                        tags: tags.clone(),
                        severity: *severity,
                        summary: summary.clone(),
                        body: body.clone(),
                        patchset_id: patchset_id.clone(),
                        anchor: anchor.clone(),
                        origin_event: ev.event_id.clone(),
                        reported_by: ev.actor.clone(),
                        on_behalf_of: ev.on_behalf_of.clone(),
                        actor_source: ev.actor_source,
                        dispositions: Vec::new(),
                        after_integration: Vec::new(),
                        replies: Vec::new(),
                    },
                );
            }
            Payload::ReplyAdded {
                parent_event_id: _,
                body: _,
            } => unreachable!("reply events are replayed in the second pass"),
            Payload::DispositionRecorded {
                finding_id,
                status,
                deferral,
                commit,
                evidence,
                evidence_event_id,
                supersedes,
            } => {
                let Some(f) = state.findings.get_mut(finding_id) else {
                    bail!(
                        "disposition {} references unknown finding {finding_id:?}",
                        ev.event_id
                    );
                };
                f.dispositions.push(DispositionEntry {
                    origin_replica_id: ev.repository_id.clone(),
                    gating_eligible: *status != DispositionStatus::Deferred
                        || deferral
                            .as_ref()
                            .is_some_and(|deferral| deferral.permits(&f.tags)),
                    event_id: ev.event_id.clone(),
                    status: *status,
                    deferral: deferral.clone(),
                    commit: commit.clone(),
                    evidence: evidence.clone(),
                    evidence_event_id: evidence_event_id.clone(),
                    actor: ev.actor.clone(),
                    supersedes: supersedes.clone(),
                });
            }
            Payload::VerdictRecorded {
                basis,
                tiebreak_reviewer,
                tiebreak_target,
                forge_sources,
                forge_frontier,
                patchset_id,
                verdict,
                authority_observed,
                causes,
                provisional,
                body,
                findings,
                relation,
                dispositions,
                receipt,
            } => {
                for inline in findings {
                    state.findings.insert(
                        inline.finding_id.clone(),
                        FindingState {
                            forge_sources: inline.forge_sources.clone(),
                            id: inline.finding_id.clone(),
                            blocking: inline.blocking,
                            tags: inline.tags.clone(),
                            severity: inline.severity,
                            summary: inline.summary.clone(),
                            body: inline.body.clone(),
                            patchset_id: Some(patchset_id.clone()),
                            anchor: inline.anchor.clone(),
                            origin_event: ev.event_id.clone(),
                            reported_by: ev.actor.clone(),
                            on_behalf_of: ev.on_behalf_of.clone(),
                            actor_source: ev.actor_source,
                            dispositions: Vec::new(),
                            after_integration: Vec::new(),
                            replies: Vec::new(),
                        },
                    );
                }
                state.verdicts.push(VerdictEntry {
                    basis: basis.clone(),
                    tiebreak_reviewer: tiebreak_reviewer.clone(),
                    tiebreak_target: tiebreak_target.clone(),
                    forge_sources: forge_sources.clone(),
                    forge_frontier: forge_frontier.clone(),
                    origin_replica_id: ev.repository_id.clone(),
                    event_id: ev.event_id.clone(),
                    patchset_id: patchset_id.clone(),
                    verdict: *verdict,
                    authority_observed: authority_observed.clone(),
                    causes: causes.clone(),
                    body: body.clone(),
                    harness: ev.harness.clone(),
                    model: ev.model.clone(),
                    observed_model: ev.observed_model(),
                    session: ev.session.clone(),
                    provisional: provisional.clone(),
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    actor_source: ev.actor_source,
                    relation: relation.clone(),
                    schema_version: ev.schema_version,
                    receipt: receipt.clone(),
                    created_at: ev.created_at,
                });
                apply_inline_dispositions(&mut state.findings, ev, dispositions, "finding")?;
            }
            Payload::ReadyToSend {
                patchset_id,
                head,
                history,
                target_branch,
                target_revision,
                authorization,
            } => {
                state.ready_to_send = Some(ReadyToSendEntry {
                    event_id: ev.event_id.clone(),
                    patchset_id: patchset_id.clone(),
                    head: head.clone(),
                    history: history.clone(),
                    target_branch: target_branch.clone(),
                    target_revision: target_revision.clone(),
                    authorization: authorization.clone(),
                    created_at: ev.created_at,
                });
            }
            Payload::ExternalVerdictRecorded {
                revision,
                verdict,
                decided_by,
                reference,
                findings,
            } => {
                let closes_rejected_patchset = *verdict == crate::model::ExternalVerdict::Rejected
                    && state
                        .latest_patchset()
                        .is_some_and(|patchset| patchset.head == *revision);
                let closed_patchset = closes_rejected_patchset
                    .then(|| state.latest_patchset().cloned())
                    .flatten();
                state.external_verdicts.push(ExternalVerdictEntry {
                    origin_replica_id: ev.repository_id.clone(),
                    source: "external",
                    event_id: ev.event_id.clone(),
                    revision: revision.clone(),
                    verdict: *verdict,
                    decided_by: decided_by.clone(),
                    reference: reference.clone(),
                    findings: findings.clone(),
                    recorded_by: ev.actor.clone(),
                    created_at: ev.created_at,
                });
                if let Some(patchset) = closed_patchset {
                    state.closure = Some(ClosureState {
                        origin_replica_id: ev.repository_id.clone(),
                        shape: None,
                        outcome: Closure::Abandoned,
                        integrated_commit: None,
                        superseded_by: None,
                        integration: None,
                        source_patchset_id: Some(patchset.id),
                        source_head: Some(revision.clone()),
                        target_branch: None,
                        target_before: None,
                        authorization: None,
                        external_reference: Some(reference.clone()),
                        integrator: None,
                        range_base: None,
                        landing: None,
                        stage_timings: None,
                        correspondence: Vec::new(),
                        event_id: ev.event_id.clone(),
                        created_at: ev.created_at,
                    });
                }
            }
            Payload::DirtyTreeWaived { reason, revision } => {
                state.dirty_tree_waiver = Some(DirtyTreeWaiver {
                    origin_replica_id: ev.repository_id.clone(),
                    event_id: ev.event_id.clone(),
                    reason: reason.clone(),
                    revision: revision.clone(),
                    actor: ev.actor.clone(),
                    declared_at: ev.created_at,
                });
            }
            Payload::AuditDebtDeclared {
                reason,
                patchset_id,
            } => {
                state.debt = Some(Debt {
                    origin_replica_id: ev.repository_id.clone(),
                    event_id: ev.event_id.clone(),
                    reason: reason.clone(),
                    patchset_id: patchset_id.clone(),
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    model: ev.model.clone(),
                    harness: ev.harness.clone(),
                    session: ev.session.clone(),
                    session_link: ev.session_link.clone(),
                    declared_at: ev.created_at,
                    missing: None,
                    coverage: None,
                    production: None,
                    ineligible: None,
                    replayed: None,
                    reviewed_with_findings: None,
                    extent: None,
                    findings_reads: Vec::new(),
                    partial_coverage: Vec::new(),
                    discharged_by: None,
                    discharged_by_event_id: None,
                    discharge_extent: None,
                    standing: DebtStanding::Declared,
                    importance: DebtImportanceView::default(),
                });
            }
            Payload::DebtDeclared {
                reason,
                patchset_id,
                missing,
                coverage,
                production,
                ineligible,
                replayed,
                extent,
            } => {
                state.debt = Some(Debt {
                    origin_replica_id: ev.repository_id.clone(),
                    event_id: ev.event_id.clone(),
                    reason: reason.clone(),
                    patchset_id: patchset_id.clone(),
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    model: ev.model.clone(),
                    harness: ev.harness.clone(),
                    session: ev.session.clone(),
                    session_link: ev.session_link.clone(),
                    declared_at: ev.created_at,
                    missing: Some(*missing),
                    coverage: Some(captured_coverage(
                        coverage,
                        &state.verdicts,
                        patchset_id.as_deref(),
                    )),
                    production: production.clone(),
                    ineligible: ineligible.clone().map(|record| DebtRead {
                        record,
                        reviewer: None,
                        reviewer_model: None,
                        later_reads: Vec::new(),
                    }),
                    replayed: replayed.clone(),
                    reviewed_with_findings: None,
                    extent: extent.clone(),
                    findings_reads: Vec::new(),
                    partial_coverage: Vec::new(),
                    discharged_by: None,
                    discharged_by_event_id: None,
                    discharge_extent: None,
                    standing: DebtStanding::Declared,
                    importance: DebtImportanceView::default(),
                });
            }
            Payload::DebtImportanceDeclared {
                rank,
                note,
                debt_event_id,
            } => {
                state.debt_importance_history.push(DebtImportanceEntry {
                    event_id: ev.event_id.clone(),
                    rank: *rank,
                    note: note.clone(),
                    against: debt_event_id.clone(),
                    declared_by: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    model: ev.model.clone(),
                    harness: ev.harness.clone(),
                    session: ev.session.clone(),
                    declared_at: ev.created_at,
                });
            }
            Payload::RunCorrectionRecorded { report } => {
                let record =
                    crate::operator_corrections::Record::replay(&state, ev, report, repository)?;
                state.correction_reports.push(record);
            }
            Payload::GuardDecisionRecorded { decision } => {
                let record = crate::review_guards::Record::replay(&state, ev, decision)?;
                state.guard_decisions.push(record);
            }
            Payload::ReviewRoundsSet {
                rounds,
                unlimited,
                reason,
            } => {
                state.review_rounds_override = Some(ReviewRoundsOverride {
                    actor: ev.actor.clone(),
                    event_id: ev.event_id.clone(),
                    origin_replica_id: ev.repository_id.clone(),
                    rounds: *rounds,
                    unlimited: *unlimited,
                    reason: reason.clone(),
                });
            }
            Payload::AuditVerdictRecorded {
                basis,
                tiebreak_reviewer,
                tiebreak_target,
                revision,
                verdict,
                body,
                findings,
                held_roles,
                dispositions,
                receipt,
                extent,
            } => {
                for inline in findings {
                    state.audit_findings.insert(
                        inline.finding_id.clone(),
                        FindingState {
                            forge_sources: inline.forge_sources.clone(),
                            id: inline.finding_id.clone(),
                            blocking: inline.blocking,
                            tags: inline.tags.clone(),
                            severity: inline.severity,
                            summary: inline.summary.clone(),
                            body: inline.body.clone(),
                            patchset_id: None,
                            anchor: inline.anchor.clone(),
                            origin_event: ev.event_id.clone(),
                            reported_by: ev.actor.clone(),
                            on_behalf_of: ev.on_behalf_of.clone(),
                            actor_source: ev.actor_source,
                            dispositions: Vec::new(),
                            after_integration: Vec::new(),
                            replies: Vec::new(),
                        },
                    );
                }
                state.audit_verdicts.push(AuditVerdictEntry {
                    basis: basis.clone(),
                    tiebreak_reviewer: tiebreak_reviewer.clone(),
                    tiebreak_target: tiebreak_target.clone(),
                    origin_replica_id: ev.repository_id.clone(),
                    event_id: ev.event_id.clone(),
                    revision: revision.clone(),
                    verdict: *verdict,
                    body: body.clone(),
                    model: ev.model.clone(),
                    observed_model: ev.observed_model(),
                    session: ev.session.clone(),
                    held_roles: held_roles.clone(),
                    actor: ev.actor.clone(),
                    on_behalf_of: ev.on_behalf_of.clone(),
                    actor_source: ev.actor_source,
                    receipt: receipt.clone(),
                    extent: extent.clone(),
                    created_at: ev.created_at,
                });
                apply_inline_dispositions(
                    &mut state.audit_findings,
                    ev,
                    dispositions,
                    "audit finding",
                )?;
            }
            Payload::AuditFindingAdded {
                finding_id,
                blocking,
                tags,
                severity,
                summary,
                body,
                anchor,
            } => {
                state.audit_findings.insert(
                    finding_id.clone(),
                    FindingState {
                        forge_sources: Vec::new(),
                        id: finding_id.clone(),
                        blocking: *blocking,
                        tags: tags.clone(),
                        severity: *severity,
                        summary: summary.clone(),
                        body: body.clone(),
                        patchset_id: None,
                        anchor: anchor.clone(),
                        origin_event: ev.event_id.clone(),
                        reported_by: ev.actor.clone(),
                        on_behalf_of: ev.on_behalf_of.clone(),
                        actor_source: ev.actor_source,
                        dispositions: Vec::new(),
                        after_integration: Vec::new(),
                        replies: Vec::new(),
                    },
                );
            }
            Payload::AuditDispositionRecorded {
                finding_id,
                status,
                deferral,
                commit,
                evidence,
                evidence_event_id,
                supersedes,
            } => {
                let Some(finding) = state.audit_findings.get_mut(finding_id) else {
                    bail!(
                        "audit disposition {} references unknown audit finding {finding_id:?}",
                        ev.event_id
                    );
                };
                finding.dispositions.push(DispositionEntry {
                    origin_replica_id: ev.repository_id.clone(),
                    gating_eligible: *status != DispositionStatus::Deferred
                        || deferral
                            .as_ref()
                            .is_some_and(|deferral| deferral.permits(&finding.tags)),
                    event_id: ev.event_id.clone(),
                    status: *status,
                    deferral: deferral.clone(),
                    commit: commit.clone(),
                    evidence: evidence.clone(),
                    evidence_event_id: evidence_event_id.clone(),
                    actor: ev.actor.clone(),
                    supersedes: supersedes.clone(),
                });
            }
            Payload::PostIntegrationDispositionRecorded {
                finding_id,
                status,
                deferral,
                commit,
                evidence,
                evidence_event_id,
                supersedes,
            } => {
                if !state
                    .closure
                    .as_ref()
                    .is_some_and(|closure| closure.outcome == Closure::Integrated)
                {
                    bail!(
                        "post-integration disposition {} comes before change {} integrated",
                        ev.event_id,
                        state.change_id
                    );
                }
                let Some(finding) = state.findings.get_mut(finding_id) else {
                    bail!(
                        "post-integration disposition {} references unknown finding {finding_id:?}",
                        ev.event_id
                    );
                };
                finding.after_integration.push(DispositionEntry {
                    origin_replica_id: ev.repository_id.clone(),
                    gating_eligible: *status != DispositionStatus::Deferred
                        || deferral
                            .as_ref()
                            .is_some_and(|deferral| deferral.permits(&finding.tags)),
                    event_id: ev.event_id.clone(),
                    status: *status,
                    deferral: deferral.clone(),
                    commit: commit.clone(),
                    evidence: evidence.clone(),
                    evidence_event_id: evidence_event_id.clone(),
                    actor: ev.actor.clone(),
                    supersedes: supersedes.clone(),
                });
            }
            Payload::PostIntegrationVerificationRecorded {
                gate,
                command,
                revision,
                tree,
                integrated_commit,
                result,
                timeout_seconds,
                hostname,
                runner,
                environment,
                note,
            } => {
                let shipped = state
                    .closure
                    .as_ref()
                    .filter(|closure| closure.outcome == Closure::Integrated)
                    .and_then(|closure| closure.integrated_commit.as_deref());
                match shipped {
                    None => bail!(
                        "post-integration verification {} comes before change {} integrated",
                        ev.event_id,
                        state.change_id
                    ),
                    // Recorded after a rewrite, the receipt names the
                    // integrated commit's successor.
                    Some(shipped)
                        if shipped != integrated_commit
                            && !rewrites.rewrites_to(shipped, integrated_commit)? =>
                    {
                        if !rewrites.withdrawn_rewrites_to(shipped, integrated_commit) {
                            bail!(
                                "post-integration verification {} names {integrated_commit}, \
                                 but change {} integrated {shipped}",
                                ev.event_id,
                                state.change_id
                            );
                        }
                        state.set_aside.push(SetAsideReference {
                            event_id: ev.event_id.clone(),
                            reference: "post-integration-verification",
                            revision: integrated_commit.clone(),
                            follows: shipped.to_string(),
                        });
                        continue;
                    }
                    Some(_) => {}
                }
                state
                    .post_integration_verifications
                    .push(PostIntegrationVerificationEntry {
                        event_id: ev.event_id.clone(),
                        after_integration: true,
                        gate: gate.clone(),
                        command: command.clone(),
                        revision: revision.clone(),
                        tree: tree.clone(),
                        integrated_commit: integrated_commit.clone(),
                        result: *result,
                        timeout_seconds: *timeout_seconds,
                        hostname: hostname.clone(),
                        runner: runner.clone(),
                        environment: environment.clone(),
                        note: note.clone(),
                        actor: ev.actor.clone(),
                        on_behalf_of: ev.on_behalf_of.clone(),
                        harness: ev.harness.clone(),
                        model: ev.model.clone(),
                        session: ev.session.clone(),
                        created_at: ev.created_at,
                    });
            }
            Payload::VerificationRunStarted {
                profile,
                event,
                revision,
                mode,
                skip_green,
                gates,
                ..
            } => {
                let gate_names = gates
                    .iter()
                    .map(|gate| gate.name.clone())
                    .collect::<BTreeSet<_>>();
                if gate_names.len() != gates.len() || gates.is_empty() {
                    bail!(
                        "verification run {} must declare a nonempty unique gate set",
                        ev.event_id
                    );
                }
                state.verification_runs.push(VerificationRunEntry {
                    profile: profile.clone(),
                    run_id: ev.event_id.clone(),
                    event: *event,
                    revision: revision.clone(),
                    mode: *mode,
                    skip_green: *skip_green,
                    gates: gates.clone(),
                    terminals: Vec::new(),
                    missing_gates: gates.iter().map(|gate| gate.name.clone()).collect(),
                    complete: false,
                    created_at: ev.created_at,
                });
            }
            Payload::GateBudgetRaised { raise } => {
                if raise.change_id != state.change_id || raise.increases.is_empty() {
                    bail!("invalid budget raise subject");
                }
                state.budget_raises.push(crate::gate_raise::Record {
                    event_id: ev.event_id.clone(),
                    approved_head: raise.head.clone(),
                    raise: raise.clone(),
                });
            }
            Payload::VerificationRecorded {
                exit_code,
                declaration,
                gate,
                command,
                duration_ms,
                timing,
                timeout_seconds,
                revision,
                result,
                hostname,
                attested,
                run_id,
                probe,
                runner,
                environment,
                output_tail,
                output_artifact,
                timed_out,
                tested_tree,
                worktree_dirty,
                worktree_dirty_tracked,
                worktree_dirty_untracked,
                tree_moved,
                tree,
                against_target,
                target_revision,
                falsification,
                falsification_inferred,
                ..
            } => {
                if let Some(batch) = &timing.concurrent_batch {
                    if batch.acceptance.producing_store != ev.repository_id
                        || !crate::gate_concurrency::receipt_matches(
                            batch,
                            gate.as_deref(),
                            declaration.as_deref(),
                        )
                    {
                        bail!(
                            "verification {} has invalid concurrent batch provenance",
                            ev.event_id
                        );
                    }
                }
                state
                    .direct_executions
                    .insert(ev.event_id.clone(), *exit_code);
                let mut falsification = falsification.clone();
                if let Some(claimed) = &falsification {
                    if let Some(failure) = state
                        .verifications
                        .iter()
                        .find(|entry| entry.event_id == claimed.event_id)
                    {
                        if claimed.revision != failure.revision
                            && !rewrites.rewrites_to(&failure.revision, &claimed.revision)?
                            && rewrites.withdrawn_rewrites_to(&failure.revision, &claimed.revision)
                        {
                            state.set_aside.push(SetAsideReference {
                                event_id: ev.event_id.clone(),
                                reference: "falsification",
                                revision: claimed.revision.clone(),
                                follows: failure.revision.clone(),
                            });
                            falsification = None;
                        }
                    }
                }
                if let Some(falsification) = &mut falsification {
                    if let Some(failure) = state
                        .verifications
                        .iter()
                        .find(|entry| entry.event_id == falsification.event_id)
                    {
                        if falsification.revision != failure.revision
                            && rewrites.rewrites_to(&failure.revision, &falsification.revision)?
                        {
                            state
                                .recovered_falsification_revisions
                                .insert(falsification.revision.clone());
                            falsification.revision = failure.revision.clone();
                        }
                    }
                    if let Some(mismatch) = falsification_mismatch(
                        &state.verifications,
                        gate.as_deref(),
                        command,
                        falsification,
                    ) {
                        bail!(
                            "verification {} claims falsification by {mismatch}",
                            ev.event_id
                        );
                    }
                }
                if gate.is_some() && probe.is_some() {
                    bail!(
                        "verification {} cannot be both a gate and an acceptance probe",
                        ev.event_id
                    );
                }
                if *result == VerifyResult::Bypassed {
                    bail!(
                        "verification {} records a run as bypassed; a bypass is its own event",
                        ev.event_id
                    );
                }
                if let Some(probe) = probe {
                    let brief = state
                        .briefs
                        .iter()
                        .find(|brief| brief.event_id == probe.brief_event_id)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "verification {} references unknown or later brief {}",
                                ev.event_id,
                                probe.brief_event_id
                            )
                        })?;
                    let declaration = brief
                        .acceptance_probes
                        .iter()
                        .find(|declared| declared.name == probe.name)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "verification {} references undeclared probe {}",
                                ev.event_id,
                                probe.name
                            )
                        })?;
                    if declaration.command != *command {
                        bail!(
                            "verification {} command does not match declared probe {}",
                            ev.event_id,
                            probe.name
                        );
                    }
                }
                if let Some(run_id) = run_id {
                    let gate = gate.as_deref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "verification {} belongs to run {run_id} but has no gate",
                            ev.event_id
                        )
                    })?;
                    add_run_terminal(
                        &mut state.verification_runs,
                        run_id,
                        revision,
                        VerificationRunTerminal::Recorded {
                            gate: gate.to_owned(),
                            evidence_event_id: ev.event_id.clone(),
                            result: *result,
                        },
                    )?;
                }
                state.verifications.push(VerificationEntry {
                    base_pass: None,
                    declaration: declaration.clone(),
                    event_id: ev.event_id.clone(),
                    delta: None,
                    timeout_seconds: *timeout_seconds,
                    tested_tree: tested_tree.clone(),
                    worktree_dirty: *worktree_dirty,
                    worktree_dirty_tracked: *worktree_dirty_tracked,
                    worktree_dirty_untracked: *worktree_dirty_untracked,
                    tree_moved: *tree_moved,
                    tree: tree.clone(),
                    against_target: against_target.clone(),
                    recorded_against_target: against_target.clone(),
                    target_revision: target_revision.clone(),
                    recorded_target_revision: target_revision.clone(),
                    run_id: run_id.clone(),
                    probe: probe.clone(),
                    gate: gate.clone(),
                    command: command.clone(),
                    revision: revision.clone(),
                    recorded_revision: revision.clone(),
                    approved_revision: revision.clone(),
                    result: *result,
                    attested: *attested,
                    duration_ms: *duration_ms,
                    timing: timing.clone(),
                    output_tail: output_tail.clone(),
                    output_artifact: output_artifact.clone(),
                    timed_out: *timed_out,
                    hostname: hostname.clone(),
                    runner: runner.clone(),
                    bypass: None,
                    environment: environment.clone(),
                    falsification,
                    falsification_inferred: falsification_inferred.clone(),
                    created_at: ev.created_at,
                });
            }
            Payload::VerificationBypassed {
                gate,
                revision,
                tree,
                reason,
                qualification,
            } => {
                state.verifications.push(VerificationEntry {
                    base_pass: None,
                    declaration: None,
                    event_id: ev.event_id.clone(),
                    delta: None,
                    run_id: None,
                    probe: None,
                    gate: Some(gate.clone()),
                    command: String::new(),
                    timeout_seconds: None,
                    revision: revision.clone(),
                    recorded_revision: revision.clone(),
                    approved_revision: revision.clone(),
                    result: VerifyResult::Bypassed,
                    attested: false,
                    duration_ms: None,
                    timing: Default::default(),
                    output_tail: None,
                    output_artifact: None,
                    timed_out: false,
                    hostname: String::new(),
                    runner: None,
                    bypass: Some(BypassEntry {
                        actor: ev.actor.clone(),
                        reason: reason.clone(),
                        qualification: qualification.clone(),
                    }),
                    tested_tree: None,
                    worktree_dirty: None,
                    worktree_dirty_tracked: None,
                    worktree_dirty_untracked: None,
                    tree_moved: false,
                    tree: Some(tree.clone()),
                    against_target: None,
                    recorded_against_target: None,
                    target_revision: None,
                    recorded_target_revision: None,
                    falsification: None,
                    falsification_inferred: None,
                    environment: None,
                    created_at: ev.created_at,
                });
            }
            Payload::VerificationBaseReused {
                run_id,
                gate,
                revision,
                tree,
                witness,
            } => {
                if !crate::base_pass::unobserved(&state, gate) {
                    bail!("base pass cannot displace another verification observation");
                }
                let run = state
                    .verification_runs
                    .iter()
                    .find(|run| &run.run_id == run_id)
                    .ok_or_else(|| anyhow::anyhow!("base pass names no verification run"))?;
                let baseline = baselines
                    .get(witness.baseline_event_id.as_str())
                    .context("base pass has no authenticated integration baseline")?;
                let profile = &baseline.profile;
                witness.validate(baseline, profile)?;
                if run.event != crate::model::GateEvent::Integration
                    || run.profile.as_deref() != Some(profile)
                    || state.profile != *profile
                    || &witness.gate != gate
                    || &witness.revision != revision
                    || &witness.tree != tree
                {
                    bail!("base pass destination mismatch");
                }
                let derived = crate::base_pass::derive(witness, baseline, ev, run_id)?;
                if !run.gates.iter().any(|declared| {
                    declared.name == *gate
                        && declared.command == derived.command
                        && declared.timeout_seconds == derived.timeout_seconds
                }) {
                    bail!("base pass does not match its destination run declaration");
                }
                add_run_terminal(
                    &mut state.verification_runs,
                    run_id,
                    revision,
                    VerificationRunTerminal::Reused {
                        gate: gate.clone(),
                        evidence_event_id: baseline.gates[gate].execution.event_id.clone(),
                        reuse_event_id: ev.event_id.clone(),
                    },
                )?;
                state.verifications.push(derived);
            }
            Payload::GateBaselineRecorded { baseline } => {
                baseline.validate()?;
            }
            Payload::VerificationReused {
                run_id,
                gate,
                revision,
                tree,
                evidence_event_id,
                delta,
            } => {
                let evidence = state
                    .verifications
                    .iter()
                    .find(|entry| entry.event_id == *evidence_event_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "verification reuse {} references unknown or later evidence {}",
                            ev.event_id,
                            evidence_event_id
                        )
                    })?;
                let source_event = verification_event(&state, evidence);
                let destination_event = state
                    .verification_runs
                    .iter()
                    .find(|run| run.run_id == *run_id)
                    .map(|run| run.event)
                    .ok_or_else(|| anyhow::anyhow!("verification reuse names no run"))?;
                let tree_matches = match delta {
                    Some(delta) => {
                        valid_delta_selection(delta)
                            && tree.as_deref() == Some(delta.target_tree.as_str())
                            && evidence.recorded_tree() == Some(delta.source_tree.as_str())
                            && !delta.selected_gates.contains(gate)
                            && !delta.selector.is_empty()
                            && !delta.declaration.is_empty()
                            && evidence
                                .declaration
                                .as_ref()
                                .map_or(delta.selector != crate::gates::PATH_SELECTOR, |id| {
                                    id == &delta.declaration
                                })
                            && evidence.green_at_head(state.eligible_dirty_tree_waiver())
                    }
                    None => match tree {
                        Some(tree) => evidence.recorded_tree() == Some(tree.as_str()),
                        None => evidence.revision == *revision,
                    },
                };
                if evidence.gate.as_deref() != Some(gate)
                    || !tree_matches
                    || evidence.result != VerifyResult::Pass
                    || source_event != destination_event
                {
                    bail!("verification reuse {} does not match passing {gate} evidence at {revision}", ev.event_id);
                }
                let derived = delta.as_ref().map(|delta| {
                    let mut derived = evidence.clone();
                    derived.event_id = ev.event_id.clone();
                    derived.run_id = Some(run_id.clone());
                    derived.revision = revision.clone();
                    derived.recorded_revision = revision.clone();
                    derived.approved_revision = revision.clone();
                    derived.tree = tree.clone();
                    derived.against_target = delta.against_target.clone();
                    derived.recorded_against_target = delta.against_target.clone();
                    derived.target_revision = None;
                    derived.recorded_target_revision = None;
                    derived.delta = Some(delta.clone());
                    derived.created_at = ev.created_at;
                    derived.falsification = None;
                    derived.falsification_inferred = None;
                    derived
                });
                add_run_terminal(
                    &mut state.verification_runs,
                    run_id,
                    revision,
                    VerificationRunTerminal::Reused {
                        gate: gate.clone(),
                        evidence_event_id: evidence_event_id.clone(),
                        reuse_event_id: ev.event_id.clone(),
                    },
                )?;
                if let Some(derived) = derived {
                    state.verifications.push(derived);
                }
            }
            Payload::HoldSet { reason } => {
                state.holds.insert(
                    ev.event_id.clone(),
                    HoldState {
                        hold_event_id: ev.event_id.clone(),
                        reason: reason.clone(),
                        held_by: ev.actor.clone(),
                        created_at: ev.created_at,
                    },
                );
            }
            // A release naming no hold predates hold identity, where releasing
            // meant releasing everything. Honouring that keeps replay of old
            // ledgers truthful rather than leaving holds nobody can lift.
            // A release names the hold it lifts; one that names a hold no
            // longer active is a no-op rather than a replay failure. Two
            // collaborators can independently release the same hold, and a
            // ledger nobody can reduce is a ledger nobody can repair — the
            // contradiction belongs in `doctor`, which reports it, not in the
            // reducer, which would make every derived view unreadable.
            Payload::HoldReleased { hold_event_id, .. } => match hold_event_id {
                Some(id) => {
                    state.holds.remove(id);
                }
                None => state.holds.clear(),
            },
            Payload::ChangeClosed {
                outcome,
                integrated_commit,
                superseded_by,
            } => {
                state.closure = Some(ClosureState {
                    origin_replica_id: ev.repository_id.clone(),
                    shape: None,
                    outcome: *outcome,
                    integrated_commit: integrated_commit.clone(),
                    superseded_by: superseded_by.clone(),
                    // An integrated `ChangeClosed` predates the distinction,
                    // and arc cannot truthfully infer how the merge happened.
                    integration: (*outcome == Closure::Integrated)
                        .then_some(IntegrationKind::LegacyUnclassified),
                    source_patchset_id: None,
                    source_head: None,
                    target_branch: None,
                    integrator: None,
                    target_before: None,
                    authorization: None,
                    external_reference: None,
                    range_base: None,
                    landing: None,
                    stage_timings: None,
                    correspondence: Vec::new(),
                    event_id: ev.event_id.clone(),
                    created_at: ev.created_at,
                });
            }
            Payload::ChangeProvisionallyIntegrated { .. } => {
                state.provisional_integrations.push(ev.clone())
            }
            Payload::ProvisionalIntegrationResolved { .. } => {
                state.provisional_resolutions.push(ev.clone())
            }
            Payload::ChangeIntegrated {
                provisional_resolutions,
                authority_grant_event_id: _,
                integrated_commit,
                source_patchset_id,
                source_head,
                target_branch,
                target_before,
                authorization,
                already_contained,
                shape,
                started_at: _,
                landing,
                stage_timings,
            } => {
                let mut closure = integrated_closure(
                    ev,
                    IntegrationKind::Guarded,
                    integrated_commit,
                    source_patchset_id,
                    source_head,
                    target_branch,
                    Some(target_before.clone()),
                );
                closure.shape = Some(shape.unwrap_or_else(|| {
                    crate::model::IntegrationShape::from_legacy(*already_contained)
                }));
                if !provisional_resolutions.is_empty() {
                    state.provisional_resolutions.push(ev.clone());
                }
                if let Some(reviewed) = authorization
                    .as_ref()
                    .and_then(|basis| basis.reviewed_with_findings.as_ref())
                {
                    let reviewed_patchset = state
                        .patchsets
                        .iter()
                        .find(|patchset| patchset.id == reviewed.reviewed_patchset);
                    let shipped = state
                        .patchsets
                        .iter()
                        .find(|patchset| &patchset.id == source_patchset_id);
                    state.debt = Some(Debt {
                        origin_replica_id: ev.repository_id.clone(),
                        event_id: ev.event_id.clone(),
                        reason: reviewed.detail(),
                        patchset_id: Some(source_patchset_id.clone()),
                        actor: ev.actor.clone(),
                        on_behalf_of: ev.on_behalf_of.clone(),
                        model: ev.model.clone(),
                        harness: ev.harness.clone(),
                        session: ev.session.clone(),
                        session_link: ev.session_link.clone(),
                        declared_at: ev.created_at,
                        missing: Some(DebtMissing::FindingsDeferred),
                        coverage: reviewed_patchset
                            .map(|patchset| state.debt_coverage_for(patchset)),
                        production: shipped
                            .map(|patchset| state.debt_production_for(patchset, None)),
                        ineligible: None,
                        replayed: None,
                        reviewed_with_findings: Some(reviewed.clone()),
                        extent: None,
                        findings_reads: Vec::new(),
                        partial_coverage: Vec::new(),
                        discharged_by: None,
                        discharged_by_event_id: None,
                        discharge_extent: None,
                        standing: DebtStanding::Declared,
                        importance: DebtImportanceView::default(),
                    });
                }
                closure.authorization = authorization.clone();
                closure.range_base = landing.as_ref().map(|landing| landing.range_base.clone());
                closure.landing = landing.as_ref().map(|landing| ClosureLanding {
                    attempt: landing.attempt.clone(),
                    completion_event_id: landing.completion_event_id.clone(),
                    target_after: landing.target_after.clone(),
                });
                closure.stage_timings = stage_timings.as_deref().cloned();
                closure.external_reference = authorization
                    .as_ref()
                    .and_then(|basis| basis.external_verdict.as_ref())
                    .map(|verdict| verdict.reference.clone());
                state.closure = Some(closure);
            }
            Payload::IntegrationAsserted {
                integrated_commit,
                source_patchset_id,
                source_head,
                target_branch,
                target_before,
                external_reference,
                correspondence,
            } => {
                let mut closure = integrated_closure(
                    ev,
                    IntegrationKind::Asserted,
                    integrated_commit,
                    source_patchset_id,
                    source_head,
                    target_branch,
                    target_before.clone(),
                );
                closure.external_reference = external_reference.clone();
                closure.correspondence = correspondence.clone();
                state.closure = Some(closure);
            }
            Payload::ForgeProjection {
                host,
                base_repo,
                base_ref,
                head_repo,
                head_ref,
                policy,
            } => {
                state.forge.projection = Some(crate::forge::ForgeProjectionRecord {
                    host: host.clone(),
                    base_repo: base_repo.clone(),
                    base_ref: base_ref.clone(),
                    head_repo: head_repo.clone(),
                    head_ref: head_ref.clone(),
                    policy: policy.clone(),
                });
            }
            Payload::ForgeObservationRecorded { observation } => {
                crate::forge_observation::replay_observation(
                    &mut state.forge,
                    ev,
                    observation,
                    conflicting_reads.contains(observation.read_id.as_str()),
                );
            }
            Payload::ForgeLink {
                observation,
                pr_number,
                url,
                base_repo,
                base_ref,
                head_repo,
                head_ref,
                head_sha,
            } => {
                let record = crate::forge::ForgeLinkRecord {
                    provider_identity: observation
                        .as_ref()
                        .and_then(|id| {
                            state
                                .forge
                                .observations
                                .iter()
                                .find(|r| r.names_event(id) && r.usable())
                        })
                        .map(|r| r.document.provider_identity.clone()),
                    unresolved_binding: projection_error.is_some(),
                    observation: observation.clone(),
                    acquisition: if observation.is_some() {
                        "retention-reference"
                    } else {
                        "unretained-assertion"
                    },
                    read_at: observation
                        .as_ref()
                        .and_then(|id| {
                            state
                                .forge
                                .observations
                                .iter()
                                .find(|r| r.names_event(id) && r.usable())
                        })
                        .map(|r| r.document.read_at),
                    event_id: ev.event_id.clone(),
                    pr_number: *pr_number,
                    url: url.clone(),
                    base_repo: base_repo.clone(),
                    base_ref: base_ref.clone(),
                    head_repo: head_repo.clone(),
                    head_ref: head_ref.clone(),
                    observed_head_sha: head_sha.clone(),
                    resolved_head_sha: Some(head_sha.clone()),
                };
                state.forge.links.push(record.clone());
                state.forge.link = Some(record);
            }
            Payload::ForgeChecks {
                binding_recorded,
                link_event_id,
                observation,
                pr_head,
                state: check_state,
                detail,
            } => {
                legacy_checks_binding = !binding_recorded && link_event_id.is_none();
                let record = crate::forge::ForgeChecksRecord {
                    unresolved_binding: projection_error.is_some(),
                    observation: observation.clone(),
                    acquisition: if observation.is_some() {
                        "retention-reference"
                    } else {
                        "unretained-assertion"
                    },
                    read_at: observation
                        .as_ref()
                        .and_then(|id| {
                            state
                                .forge
                                .observations
                                .iter()
                                .find(|r| r.names_event(id) && r.usable())
                        })
                        .map(|r| r.document.read_at),
                    observed_pr_head: pr_head.clone(),
                    resolved_pr_head: Some(pr_head.clone()),
                    link_event_id: if legacy_checks_binding {
                        legacy_link(&state.forge.links, ev)
                    } else {
                        link_event_id.clone()
                    },
                    state: *check_state,
                    detail: detail.clone(),
                };
                state.forge.checks_history.push(record.clone());
                state.forge.checks = Some(record);
            }
            Payload::ForgePrState {
                observation,
                state: pr_state,
                merge_sha,
                link_event_id,
                pr_head,
            } => {
                // Explicit bindings name a recorded link and head. Legacy
                // readings need a prior link from their recording repository.
                let unresolved_binding = projection_error.is_some()
                    || match (link_event_id, pr_head) {
                        (Some(id), Some(_)) => {
                            !state.forge.links.iter().any(|link| link.event_id == *id)
                        }
                        (None, None) => legacy_link(&state.forge.links, ev).is_none(),
                        _ => true,
                    };
                state
                    .forge
                    .pr_states
                    .push(crate::forge::ForgePrStateRecord {
                        observation: observation.clone(),
                        acquisition: if observation.is_some() {
                            "retention-reference"
                        } else {
                            "unretained-assertion"
                        },
                        read_at: observation
                            .as_ref()
                            .and_then(|id| {
                                state
                                    .forge
                                    .observations
                                    .iter()
                                    .find(|r| r.names_event(id) && r.usable())
                            })
                            .map(|r| r.document.read_at),
                        state: *pr_state,
                        observed_merge_sha: merge_sha.clone(),
                        resolved_merge_sha: merge_sha.clone(),
                        link_event_id: link_event_id.clone(),
                        observed_pr_head: pr_head.clone(),
                        resolved_pr_head: pr_head.clone(),
                        unresolved_binding,
                    });
            }
            // Repository-scoped, so none is ever in a change's log; if one
            // arrives by import it says nothing about this change.
            Payload::HistoryRewritten { .. }
            | Payload::HistoryRewriteWithdrawn { .. }
            | Payload::ReviewPassOpened { .. }
            | Payload::ReviewPassCompleted { .. }
            | Payload::ReviewPassAbandoned { .. }
            | Payload::LandsWithDeclared { .. }
            | Payload::LandsWithWithdrawn { .. }
            | Payload::CrossRepoLandsWithDeclared { .. }
            | Payload::CrossRepoLandsWithWithdrawn { .. }
            | Payload::LandingPrepared { .. }
            | Payload::LandingCompleted { .. }
            | Payload::LandingAbandoned { .. }
            | Payload::CheckpointRecorded { .. }
            | Payload::GateBudgetsSuspended { .. }
            | Payload::GateBudgetsResumed { .. }
            | Payload::RunDispatched { .. }
            | Payload::RunBound { .. }
            | Payload::RunEnded { .. }
            | Payload::CostFactsRetained { .. }
            | Payload::CandidateRegistered { .. }
            | Payload::CandidateJudged { .. }
            | Payload::CandidateRetired { .. }
            | Payload::CandidateEvidenceReceived { .. }
            | Payload::CandidateVerified { .. }
            | Payload::CandidateSelected { .. }
            | Payload::CandidatePromoted { .. }
            | Payload::ContextRead { .. }
            | Payload::ContextCaptureReported { .. } => {}
            // An event this build does not recognize. Typed loading skips
            // unknown events before replay, so this arm is defensive: keep the
            // raw history intact without mutating the derived view.
            Payload::ContextDeclared { .. } => state.round_trip.observe(&ev.payload),
            Payload::PublicationVerified { .. } => {}
            Payload::Unknown => {}
        }
    }
    let unusable_source = |id: &str| {
        state
            .forge
            .observations
            .iter()
            .find(|r| r.names_event(id))
            .is_none_or(|r| !r.usable())
    };
    for link in &mut state.forge.links {
        link.unresolved_binding |= link.observation.as_deref().is_some_and(&unusable_source);
        if link.unresolved_binding {
            link.provider_identity = None;
            link.read_at = None;
            link.resolved_head_sha = None;
        }
    }
    state.forge.link = state.forge.links.last().cloned();
    let bad_link = |id: &str| {
        state
            .forge
            .links
            .iter()
            .find(|link| link.event_id == id)
            .is_none_or(|link| link.unresolved_binding)
    };
    for checks in state
        .forge
        .checks
        .iter_mut()
        .chain(&mut state.forge.checks_history)
    {
        checks.unresolved_binding |= checks.observation.as_deref().is_some_and(&unusable_source)
            || checks.link_event_id.as_deref().is_some_and(&bad_link);
        if checks.unresolved_binding {
            checks.read_at = None;
            checks.resolved_pr_head = None;
        }
    }
    for lifecycle in &mut state.forge.pr_states {
        lifecycle.unresolved_binding |= lifecycle
            .observation
            .as_deref()
            .is_some_and(&unusable_source)
            || lifecycle.link_event_id.as_deref().is_some_and(&bad_link);
        if lifecycle.unresolved_binding {
            lifecycle.read_at = None;
            lifecycle.resolved_pr_head = None;
            lifecycle.resolved_merge_sha = None;
        }
    }
    for record in &state.forge.observations {
        for (kind, message) in [
            (
                "observation-conflict",
                record
                    .conflict
                    .then(|| "read_id has conflicting documents".to_string()),
            ),
            ("observation-invalid", record.invalid.clone()),
        ] {
            if let Some(message) = message {
                state
                    .forge
                    .diagnostics
                    .push(crate::forge_observation::ForgeDiagnostic {
                        event_id: record.event_id.clone(),
                        kind,
                        message,
                    });
            }
        }
    }
    for event in events {
        let source = match &event.payload {
            Payload::ForgeLink { observation, .. }
            | Payload::ForgeChecks { observation, .. }
            | Payload::ForgePrState { observation, .. } => observation,
            _ => continue,
        };
        if source.as_deref().is_some_and(&unusable_source)
            && !state
                .forge
                .diagnostics
                .iter()
                .any(|d| d.event_id == event.event_id)
        {
            state
                .forge
                .diagnostics
                .push(crate::forge_observation::ForgeDiagnostic {
                    event_id: event.event_id.clone(),
                    kind: "projection-unresolved",
                    message: "observation unavailable, conflicting or invalid".into(),
                });
        }
    }
    if legacy_checks_binding && state.forge.relinked() {
        for checks in state
            .forge
            .checks
            .iter_mut()
            .chain(state.forge.checks_history.last_mut())
        {
            checks.link_event_id = None;
        }
    }
    for reply in replies {
        attach_reply(&mut state, reply);
    }
    state.settle_debt();
    Ok(state)
}

pub(super) fn attach_reply(state: &mut ChangeState, reply: &Event) {
    let Payload::ReplyAdded {
        parent_event_id,
        body,
    } = &reply.payload
    else {
        return;
    };
    if let Some(comment) = state
        .comments
        .iter_mut()
        .find(|comment| &comment.event_id == parent_event_id)
    {
        comment
            .replies
            .push((reply.event_id.clone(), reply.actor.clone(), body.clone()));
        return;
    }
    if let Some(finding) = state.findings.get_mut(parent_event_id) {
        finding.replies.push(ReplyEntry {
            event_id: reply.event_id.clone(),
            actor: reply.actor.clone(),
            body: body.clone(),
        });
        return;
    }
    if let Some(finding) = state.audit_findings.get_mut(parent_event_id) {
        finding.replies.push(ReplyEntry {
            event_id: reply.event_id.clone(),
            actor: reply.actor.clone(),
            body: body.clone(),
        });
        return;
    }
    let mut matches = state
        .findings
        .values()
        .filter(|finding| &finding.origin_event == parent_event_id)
        .map(|finding| finding.id.clone());
    if let Some(finding_id) = matches.next() {
        if matches.next().is_some() {
            return;
        }
        if let Some(finding) = state.findings.get_mut(&finding_id) {
            finding.replies.push(ReplyEntry {
                event_id: reply.event_id.clone(),
                actor: reply.actor.clone(),
                body: body.clone(),
            });
        }
        return;
    }
    let mut audit_matches = state
        .audit_findings
        .values()
        .filter(|finding| &finding.origin_event == parent_event_id)
        .map(|finding| finding.id.clone());
    let Some(finding_id) = audit_matches.next() else {
        return;
    };
    if audit_matches.next().is_some() {
        return;
    }
    if let Some(finding) = state.audit_findings.get_mut(&finding_id) {
        finding.replies.push(ReplyEntry {
            event_id: reply.event_id.clone(),
            actor: reply.actor.clone(),
            body: body.clone(),
        });
    }
}

pub(super) fn add_run_terminal(
    runs: &mut [VerificationRunEntry],
    run_id: &str,
    revision: &str,
    terminal: VerificationRunTerminal,
) -> Result<()> {
    let run = runs
        .iter_mut()
        .find(|run| run.run_id == run_id)
        .ok_or_else(|| anyhow::anyhow!("verification references unknown or later run {run_id}"))?;
    if run.revision != revision {
        bail!(
            "verification run {run_id} is at {} but terminal is at {revision}",
            run.revision
        );
    }
    let gate = terminal.gate();
    if !run.gates.iter().any(|declared| declared.name == gate) {
        bail!("verification run {run_id} does not declare gate {gate}");
    }
    if run.terminals.iter().any(|existing| existing.gate() == gate) {
        bail!("verification run {run_id} has duplicate terminal edge for gate {gate}");
    }
    run.terminals.push(terminal);
    run.missing_gates = run
        .gates
        .iter()
        .filter(|declared| {
            !run.terminals
                .iter()
                .any(|terminal| terminal.gate() == declared.name)
        })
        .map(|declared| declared.name.clone())
        .collect();
    run.complete = run.missing_gates.is_empty();
    Ok(())
}

pub(super) fn git_identity(name: &Option<String>, email: &Option<String>) -> Option<GitIdentity> {
    name.as_ref().map(|name| GitIdentity {
        name: name.clone(),
        email: email.clone(),
    })
}

/// A claim actor matches a git identity when it equals its name or email.
pub(super) fn identity_matches(identity: &GitIdentity, actor: &str) -> bool {
    identity.name == actor || identity.email.as_deref() == Some(actor)
}

/// Compare a claim actor with Git identities only when the project assigns a
/// distinct Git identity to each actor.
pub(crate) fn provenance_mismatch(
    mode: crate::config::GitIdentityMode,
    claim_actor: Option<&str>,
    author: Option<&GitIdentity>,
    committer: Option<&GitIdentity>,
) -> Option<bool> {
    if mode == crate::config::GitIdentityMode::Shared {
        return None;
    }
    claim_actor.zip(author).map(|(actor, author)| {
        !(identity_matches(author, actor)
            || committer.is_some_and(|committer| identity_matches(committer, actor)))
    })
}
