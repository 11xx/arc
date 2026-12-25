use super::*;

pub fn claim_status_at(
    state: &ChangeState,
    now: DateTime<Utc>,
    provenance_mode: crate::config::GitIdentityMode,
) -> Option<ClaimStatus> {
    let claim = state.claim.as_ref()?;
    let timing = state::claim_timing_at(claim, now);
    let snapshot = state.latest_patchset().filter(|patchset| {
        timing.stage == "snapshotted"
            && patchset.claim_id.as_deref() == Some(claim.claim_id.as_str())
    });
    Some(ClaimStatus {
        claim_id: claim.claim_id.clone(),
        owner: claim.owner.clone(),
        active: timing.active,
        expired: timing.expired,
        stale: timing.stale,
        ttl_seconds: claim.ttl_seconds,
        claimed_at: claim.claimed_at,
        last_activity_at: claim.last_activity_at,
        expires_at: timing.expires_at,
        stage: timing.stage,
        note: claim
            .progress
            .as_ref()
            .and_then(|progress| progress.note.clone()),
        blocker: claim
            .progress
            .as_ref()
            .and_then(|progress| progress.blocker.clone()),
        stage_started_at: timing.stage_started_at,
        age_seconds: timing.age_seconds,
        budget_seconds: timing.budget_seconds,
        stage_budgets: claim.stage_budgets.clone(),
        displaced_reason: claim
            .displaced
            .as_ref()
            .and_then(|displaced| displaced.reason.clone()),
        snapshot_author: snapshot.and_then(|patchset| patchset.author.clone()),
        snapshot_committer: snapshot.and_then(|patchset| patchset.committer.clone()),
        snapshot_claim_actor: snapshot.and_then(|patchset| patchset.claim_actor.clone()),
        provenance_mismatch: snapshot.and_then(|patchset| {
            state::provenance_mismatch(
                provenance_mode,
                patchset.claim_actor.as_deref(),
                patchset.author.as_ref(),
                patchset.committer.as_ref(),
            )
        }),
    })
}

/// Chronological slice of briefs ending at `bound_brief_event_id` starting from
/// the latest brief in that prefix satisfying [`waiver_fact`] (or index 0 when
/// none does). Every brief after that start lacks `waiver_fact`, so earlier
/// exclusions in the slice remain in force across it.
pub(super) fn unwaived_brief_chain<'a>(
    state: &'a ChangeState,
    bound_brief_event_id: &str,
) -> Option<&'a [crate::state::Brief]> {
    let target_idx = state
        .briefs
        .iter()
        .position(|brief| brief.event_id == bound_brief_event_id)?;
    let tail_start = (0..=target_idx)
        .rfind(|&idx| {
            let brief = &state.briefs[idx];
            waiver_fact(state, &brief.event_id, &brief.origin)
        })
        .unwrap_or(0);
    Some(&state.briefs[tail_start..=target_idx])
}

pub(super) fn brief_sibling_entries(
    brief: &crate::state::Brief,
) -> std::result::Result<std::borrow::Cow<'_, [crate::model::SiblingEntry]>, String> {
    if !brief.siblings.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(&brief.siblings));
    }
    match crate::siblings::parse_entries(
        &brief.body,
        brief.siblings_mode,
        brief.scaffold.as_deref(),
    ) {
        Ok(parsed) => Ok(std::borrow::Cow::Owned(
            parsed.into_iter().map(|p| p.entry).collect(),
        )),
        Err(err) => Err(format!("{err:#}")),
    }
}

/// Evaluate the current patchset's bound brief `siblings` block against the
/// patchset's own raw tree diff (`merge_base(patchset.base, patchset.head)..patchset.head`),
/// carrying forward any enforced `unaffected`/`deferred` exclusions from earlier
/// briefs that no subsequent brief with `waiver_fact` released.
/// Deleted paths and both sides of a rename count as touched because
/// `raw_tree_diff_between` runs with `--no-renames`.
pub(super) fn siblings_status_for_change(
    cwd: Option<&Path>,
    state: &ChangeState,
    latest_patchset: Option<&crate::state::Patchset>,
) -> Option<SiblingsStatus> {
    let cwd = cwd?;
    let patchset = latest_patchset?;
    let brief_ref = patchset.brief_ref.as_ref()?;
    let chain = unwaived_brief_chain(state, &brief_ref.event_id)?;
    let (brief, prior_unwaived) = chain.split_last()?;
    let bound_enforced = brief.siblings_mode == Some(crate::model::SiblingsMode::Enforce);

    let target_entries = match brief_sibling_entries(brief) {
        Ok(entries) => entries,
        Err(err) if bound_enforced => {
            return Some(SiblingsStatus {
                enforced: true,
                missing_changed_enforced: true,
                excluded_enforced: true,
                missing_changed: Vec::new(),
                excluded_touched: Vec::new(),
                undeclared_scope: Vec::new(),
                conflicts: Vec::new(),
                error: Some(format!(
                    "enforced brief `siblings` block could not be evaluated: {err}"
                )),
            });
        }
        Err(_) => std::borrow::Cow::Borrowed(&[][..]),
    };

    let mut prior_enforced_entries: Vec<std::borrow::Cow<'_, [crate::model::SiblingEntry]>> =
        Vec::new();
    let mut prior_enforced_error: Option<String> = None;
    for earlier in prior_unwaived {
        if earlier.siblings_mode != Some(crate::model::SiblingsMode::Enforce) {
            continue;
        }
        match brief_sibling_entries(earlier) {
            Ok(entries) => {
                if crate::siblings::has_exclusions(&entries) {
                    prior_enforced_entries.push(entries);
                }
            }
            Err(err) => {
                if prior_enforced_error.is_none() {
                    prior_enforced_error = Some(format!(
                        "prior enforced brief `siblings` block could not be evaluated: {err}"
                    ));
                }
            }
        }
    }
    let has_prior_enforced_exclusions =
        !prior_enforced_entries.is_empty() || prior_enforced_error.is_some();

    if target_entries.is_empty() && !bound_enforced && !has_prior_enforced_exclusions {
        return None;
    }
    if let Some(error) = prior_enforced_error {
        return Some(SiblingsStatus {
            enforced: true,
            missing_changed_enforced: bound_enforced,
            excluded_enforced: true,
            missing_changed: Vec::new(),
            excluded_touched: Vec::new(),
            undeclared_scope: Vec::new(),
            conflicts: Vec::new(),
            error: Some(error),
        });
    }

    let merge_base = match gitio::merge_base(cwd, &patchset.base, &patchset.head) {
        Ok(base) => base,
        Err(err) if bound_enforced || has_prior_enforced_exclusions => {
            return Some(SiblingsStatus {
                enforced: true,
                missing_changed_enforced: bound_enforced,
                excluded_enforced: true,
                missing_changed: Vec::new(),
                excluded_touched: Vec::new(),
                undeclared_scope: Vec::new(),
                conflicts: Vec::new(),
                error: Some(format!(
                    "cannot resolve merge base between patchset base {} and head {}: {err:#}",
                    patchset.base, patchset.head
                )),
            });
        }
        Err(_) => return None,
    };
    let touched_paths: Vec<Vec<u8>> =
        match gitio::raw_tree_diff_between(cwd, &merge_base, &patchset.head) {
            Ok(diff) => diff.into_iter().map(|entry| entry.path).collect(),
            Err(err) if bound_enforced || has_prior_enforced_exclusions => {
                return Some(SiblingsStatus {
                    enforced: true,
                    missing_changed_enforced: bound_enforced,
                    excluded_enforced: true,
                    missing_changed: Vec::new(),
                    excluded_touched: Vec::new(),
                    undeclared_scope: Vec::new(),
                    conflicts: Vec::new(),
                    error: Some(format!(
                        "cannot diff merge base {merge_base} against patchset head {}: {err:#}",
                        patchset.head
                    )),
                });
            }
            Err(_) => return None,
        };

    let mut status = if !target_entries.is_empty() || bound_enforced {
        crate::siblings::evaluate(&target_entries, bound_enforced, &touched_paths)
    } else {
        SiblingsStatus {
            enforced: false,
            missing_changed_enforced: false,
            excluded_enforced: false,
            missing_changed: Vec::new(),
            excluded_touched: Vec::new(),
            undeclared_scope: Vec::new(),
            conflicts: Vec::new(),
            error: None,
        }
    };

    let mut carried_excluded: BTreeMap<String, crate::siblings::ExcludedTouched> = BTreeMap::new();
    for entries in prior_enforced_entries.iter().rev() {
        for (path, hit) in crate::siblings::classify_excluded(entries, &touched_paths) {
            carried_excluded.entry(path).or_insert(hit);
        }
    }
    if !carried_excluded.is_empty() {
        let mut merged: BTreeMap<String, crate::siblings::ExcludedTouched> = status
            .excluded_touched
            .into_iter()
            .map(|entry| (entry.path().to_string(), entry))
            .collect();
        for (path, hit) in &carried_excluded {
            merged.entry(path.clone()).or_insert_with(|| hit.clone());
        }
        status
            .undeclared_scope
            .retain(|path| !carried_excluded.contains_key(path));
        status.excluded_touched = merged.into_values().collect();
        status.excluded_enforced = true;
        status.enforced = true;
    }

    if target_entries.is_empty()
        && !bound_enforced
        && status.excluded_touched.is_empty()
        && status.error.is_none()
    {
        return None;
    }

    Some(status)
}

/// Active, unretired progress series in this project's journal whose standing
/// items link to `change_id` with effective `proof = required` and lack a
/// covering discriminating probe in `probe_statuses`. Items in other projects'
/// journals are never consulted.
///
/// When no checkout is available (historical/as-of replay) or no local journal
/// exists yet, returns `(Vec::new(), None)`. When the local journal cannot be
/// resolved or exists but cannot be read or parsed, returns an error detail so
/// readiness fails closed under `Blocker::ItemsUnproved` (exit 23).
pub(super) fn unproved_items_for_change(
    cwd: Option<&Path>,
    change_id: &str,
    probe_statuses: &[ProbeStatus],
) -> (Vec<UnprovedItem>, Option<String>) {
    let Some(cwd) = cwd else {
        return (Vec::new(), None);
    };
    let events = match crate::journal::read_events_for_proof_check(cwd) {
        Ok(Some(events)) => events,
        Ok(None) => return (Vec::new(), None),
        Err(err) => return (Vec::new(), Some(format!("{err:#}"))),
    };
    let mut unproved = Vec::new();
    for series in crate::journal::series::active_in(&events) {
        let topic = crate::journal::parse_artifact_name(&series.file)
            .map(|(_, topic, _)| topic)
            .unwrap_or_else(|| series.file.clone());
        for item in &series.items {
            if !item.stands()
                || item.project.is_some()
                || item.change.as_deref() != Some(change_id)
                || !series.item_requires_proof(item)
            {
                continue;
            }
            let covered = probe_statuses.iter().any(|probe| {
                probe.discriminating_at_head
                    && probe_covers_item(&probe.items, &series.file, &topic, &item.id)
            });
            if !covered {
                unproved.push(UnprovedItem {
                    series: series.file.clone(),
                    topic: topic.clone(),
                    item: item.id.clone(),
                    title: item.title.clone(),
                });
            }
        }
    }
    (unproved, None)
}

/// Walk every verdict and finding, grouping by the identity policy attributes
/// them to, and record the newest patchset each one saw.
///
/// Ordering is by patchset position in the change's own snapshot sequence, not
/// by timestamp: a verdict filed late against an old patchset reviewed the old
/// patchset. Reviewers with no patchset attribution at all are omitted rather
/// than credited with covering something.
pub fn reviewer_coverage(state: &ChangeState) -> Vec<ReviewerCoverage> {
    let position = |patchset_id: &str| {
        state
            .patchsets
            .iter()
            .position(|patchset| patchset.id == patchset_id)
    };
    let final_patchset = state.latest_patchset();

    struct Tally {
        best: usize,
        best_id: String,
        verdicts: usize,
        findings: usize,
        attributed: bool,
        declared: bool,
    }
    let mut tallies: BTreeMap<String, Tally> = BTreeMap::new();
    let mut record =
        |reviewer: &str, patchset_id: &str, attributed: bool, declared: bool, is_verdict: bool| {
            let Some(index) = position(patchset_id) else {
                return;
            };
            let entry = tallies.entry(reviewer.to_string()).or_insert(Tally {
                best: index,
                best_id: patchset_id.to_string(),
                verdicts: 0,
                findings: 0,
                attributed,
                declared,
            });
            if index >= entry.best {
                entry.best = index;
                entry.best_id = patchset_id.to_string();
            }
            // Any explicit attribution anywhere makes this identity legible, and
            // one event that claimed the name makes it somebody's claim.
            entry.attributed |= attributed;
            entry.declared |= declared;
            if is_verdict {
                entry.verdicts += 1;
            } else {
                entry.findings += 1;
            }
        };

    for verdict in &state.verdicts {
        if !state.review_eligible(&verdict.event_id, &verdict.origin_replica_id) {
            continue;
        }
        record(
            verdict.effective_author(),
            &verdict.patchset_id,
            verdict.on_behalf_of.is_some(),
            !verdict.author_assumed(),
            true,
        );
    }
    for finding in state.findings.values() {
        if let Some(patchset_id) = finding.patchset_id.as_deref() {
            record(
                finding.effective_author(),
                patchset_id,
                finding.on_behalf_of.is_some(),
                !finding.author_assumed(),
                false,
            );
        }
    }

    let mut rows: Vec<ReviewerCoverage> = tallies
        .into_iter()
        .map(|(reviewer, tally)| {
            // Independence is a fact about the patchset this reviewer
            // actually read, not about whatever happens to be newest now.
            // Judging it against the final patchset lets a later snapshot by
            // a different author retroactively make a reviewer independent,
            // or a self-review look independent once someone else pushes.
            let reviewed = state
                .patchsets
                .iter()
                .find(|patchset| patchset.id == tally.best_id);
            let matched_contributor = reviewed
                .and_then(|patchset| patchset.contributor_match(&reviewer))
                .map(str::to_string);
            let is_author = matched_contributor.is_some();
            ReviewerCoverage {
                covers_final: final_patchset.is_some_and(|patchset| patchset.id == tally.best_id),
                // Unplaceable rather than independent, either way round: an
                // identity arc invented names nobody in particular, and one
                // carrying the snapshot actor's name with no subject declared
                // on either side may or may not be that actor.
                attribution_unknown: !tally.declared
                    || (is_author
                        && !tally.attributed
                        && reviewed.is_some_and(|patchset| {
                            patchset.on_behalf_of.is_none() && patchset.contributors.is_empty()
                        })),
                is_author,
                matched_contributor,
                contributors_source: reviewed
                    .map(crate::state::Patchset::contributors_source)
                    .unwrap_or("unknown"),
                reviewer,
                last_patchset: tally.best_id,
                verdicts: tally.verdicts,
                findings: tally.findings,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.covers_final
            .cmp(&a.covers_final)
            .then_with(|| a.reviewer.cmp(&b.reviewer))
    });
    rows
}

/// Whether recorded evidence ran the gate as it is declared now.
pub fn matches_declaration(
    evidence: &crate::state::VerificationEntry,
    gate: &crate::gates::Gate,
) -> bool {
    evidence.declaration.as_ref().map_or_else(
        || {
            gate.confine.is_none()
                && !gate.coverage.enabled()
                && !gate.concurrent
                && gate.gate_trailers.is_empty()
                && gate.invariants.is_none()
        },
        |identity| identity == &crate::gates::declaration_identity(gate),
    ) && crate::gate_concurrency::accepted_here(gate, evidence.timing.concurrent_batch.as_ref())
        && evidence.command == gate.command
        && evidence.timeout_seconds == gate.timeout
        && evidence.delta.as_ref().is_none_or(|delta| {
            delta.declaration == crate::gates::declaration_identity(gate)
                && ((delta.selector == crate::gates::PATH_SELECTOR && gate.coverage.enabled())
                    || gate.selector.as_deref() == Some(delta.selector.as_str()))
        })
}

/// Destination context against which commit-bound gate evidence is judged.
#[derive(Debug, Clone, Copy)]
pub enum CommitDestination<'a> {
    /// Live open-change check or head verification against the change's target
    /// branch (`None` when the target head cannot be resolved).
    Target(Option<&'a str>),
    /// Explicit synthesized-merge verification (`verify --against <target>`),
    /// pinned to a specific target commit.
    AgainstTarget(&'a str),
    /// Closed change, ledger replay (`--at`), or target-less composed run with
    /// no separate moving target branch.
    None,
}

/// Whether `evidence` answers for `head` under `gate`'s binding.
///
/// A tree-bound gate accepts any evidence matching the evaluated tree. A
/// commit-bound one accepts:
/// - synthesized-merge evidence (`against_target` recorded) whose original
///   first parent equals the recorded and selected destination and whose
///   second (source) parent reaches `head` through `signature_only` and
///   `role_additions` rewrites;
/// - direct head evidence recorded at `head` itself (matching its recorded
///   destination when present, and for `--against`, requiring the recorded
///   destination to equal the selected target and be an ancestor of `head`);
/// - carried direct head evidence whose `approved_revision` matches `head`
///   through `signature_only` and `role_additions` rewrites, provided its
///   recorded destination equals the selected destination and is an ancestor
///   of `head` (conservatively refusing older records lacking destination
///   provenance when a live destination is selected).
pub fn answers_for_commit(
    evidence: &crate::state::VerificationEntry,
    gate: &crate::gates::Gate,
    head: &str,
    destination: CommitDestination<'_>,
    rewrites: &crate::rewrite::RewriteMap,
    cwd: Option<&Path>,
) -> bool {
    if gate.binds == crate::gates::Binding::Tree {
        return true;
    }
    if let Some(original_target) = evidence.recorded_against_target.as_deref() {
        let Some(cwd) = cwd else {
            return false;
        };
        let target_matches = match destination {
            CommitDestination::Target(Some(selected))
            | CommitDestination::AgainstTarget(selected) => selected == original_target,
            CommitDestination::Target(None) => false,
            CommitDestination::None => true,
        };
        if !target_matches {
            return false;
        }
        let Ok(parents) = gitio::commit_parents(cwd, &evidence.recorded_revision) else {
            return false;
        };
        if parents.len() != 2 || parents[0] != original_target {
            return false;
        }
        return rewrites
            .approved_successor(&parents[1])
            .is_ok_and(|approved| approved == head);
    }
    if evidence.recorded_revision == head {
        return match destination {
            CommitDestination::AgainstTarget(selected) => {
                evidence.recorded_target_revision.as_deref() == Some(selected)
                    && cwd
                        .is_some_and(|cwd| gitio::is_ancestor(cwd, selected, head).unwrap_or(false))
            }
            CommitDestination::Target(Some(selected)) => evidence
                .recorded_target_revision
                .as_deref()
                .is_none_or(|recorded| recorded == selected),
            CommitDestination::Target(None) | CommitDestination::None => true,
        };
    }
    if evidence.approved_revision != head {
        return false;
    }
    match destination {
        CommitDestination::Target(Some(selected)) | CommitDestination::AgainstTarget(selected) => {
            evidence.recorded_target_revision.as_deref() == Some(selected)
                && cwd.is_some_and(|cwd| gitio::is_ancestor(cwd, selected, head).unwrap_or(false))
        }
        CommitDestination::Target(None) => false,
        CommitDestination::None => true,
    }
}

/// Whether evidence was produced in the environment a gate declares.
///
/// A gate with no probe accepts evidence from any environment. A gate that
/// declares one accepts only evidence carrying an identity equal to what the
/// probe yields where the caller is deciding; `current` is that identity,
/// `None` where no probe was run.
pub fn matches_environment(
    evidence: &crate::state::VerificationEntry,
    gate: &crate::gates::Gate,
    current: Option<&str>,
) -> bool {
    match gate.environment.as_deref() {
        None => true,
        Some(_) => evidence
            .environment
            .as_ref()
            .is_some_and(|recorded| Some(recorded.identity.as_str()) == current),
    }
}
