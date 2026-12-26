use super::*;
use crate::gitio::listing::{worktree_path, WorktreePath};

pub fn build(
    state: &ChangeState,
    cwd: &Path,
    declarations: &Declarations,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    fork: Option<String>,
) -> Result<StatusReport> {
    build_with_floor(
        state,
        cwd,
        declarations,
        dependency_status,
        blocks,
        fork,
        DangerFloor::default(),
    )
}

pub fn build_with_floor(
    state: &ChangeState,
    cwd: &Path,
    declarations: &Declarations,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    fork: Option<String>,
    danger_floor: DangerFloor<'_>,
) -> Result<StatusReport> {
    build_with_footprint_fallback(
        state,
        cwd,
        declarations,
        dependency_status,
        blocks,
        fork,
        true,
        danger_floor,
    )
}

/// Build a status report for a multi-change listing (`catchup`, `inbox`,
/// `workspace`): derives `scope_drift` strictly from recorded patchset
/// footprints without spawning per-change `git diff` fallbacks.
pub fn build_for_listing_with_floor(
    state: &ChangeState,
    cwd: &Path,
    declarations: &Declarations,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    fork: Option<String>,
    danger_floor: DangerFloor<'_>,
) -> Result<StatusReport> {
    build_with_footprint_fallback(
        state,
        cwd,
        declarations,
        dependency_status,
        blocks,
        fork,
        false,
        danger_floor,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_with_footprint_fallback(
    state: &ChangeState,
    cwd: &Path,
    declarations: &Declarations,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    fork: Option<String>,
    allow_git_footprint_fallback: bool,
    danger_floor: DangerFloor<'_>,
) -> Result<StatusReport> {
    let mut selected = state.clone();
    selected.set_review_context(declarations.review_context.clone());
    let state = &selected;
    let mut report = build_at_with_footprint_fallback(
        state,
        cwd,
        &declarations.gates,
        &declarations.policy,
        declarations.target_unreadable,
        dependency_status,
        blocks,
        Utc::now(),
        fork,
        allow_git_footprint_fallback,
        danger_floor,
    )?;
    report.declaration_notes = declarations.notes.clone();
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_at_with_footprint_fallback(
    state: &ChangeState,
    cwd: &Path,
    gates: &GatesFile,
    policy: &PolicyFile,
    target_unreadable: bool,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    now: DateTime<Utc>,
    fork: Option<String>,
    allow_git_footprint_fallback: bool,
    danger_floor: DangerFloor<'_>,
) -> Result<StatusReport> {
    let shape = if target_unreadable || state.is_closed() {
        crate::integration::Shape::FfOnly
    } else {
        crate::style::resolved_style(
            cwd,
            &state.target_branch,
            crate::style::StyleFlags::default(),
        )?
        .shape()
    };
    build_at_with_shape_and_footprint(
        state,
        cwd,
        gates,
        policy,
        target_unreadable,
        dependency_status,
        blocks,
        now,
        fork,
        shape,
        None,
        allow_git_footprint_fallback,
        danger_floor,
    )
}

/// Ask Git, in batches, for what `build_at_with_shape` reads about each open
/// change among `states`, so that a listing reporting on all of them runs the
/// same Git commands however many there are.
pub fn prefetch_listing<'a>(cwd: &Path, states: impl Iterator<Item = &'a ChangeState>) {
    if !crate::store::shares_reads() {
        return;
    }
    let mut wanted = gitio::listing::Wanted::default();
    for state in states.filter(|state| !state.is_closed()) {
        let target = gitio::branch_head(cwd, &state.target_branch).ok();
        if let (Some(head), Some(target)) = (gitio::branch_head(cwd, &state.branch).ok(), &target) {
            wanted.merges.push((target.clone(), head));
        }
        if let (Some(patchset), Some(target)) = (state.latest_patchset(), &target) {
            wanted
                .ancestry
                .push((target.clone(), patchset.head.clone()));
            wanted
                .identities
                .push((target.clone(), patchset.base.clone(), patchset.head.clone()));
        }
        if let Some(worktree) = state
            .worktree
            .as_deref()
            .map(Path::new)
            .filter(|worktree| worktree_path(worktree) == WorktreePath::Directory)
        {
            wanted.worktrees.push(worktree.to_path_buf());
        }
    }
    gitio::listing::prefetch(cwd, &wanted);
}

#[allow(clippy::too_many_arguments)]
pub fn build_at_with_shape_and_floor(
    state: &ChangeState,
    cwd: &Path,
    gates: &GatesFile,
    policy: &PolicyFile,
    target_unreadable: bool,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    now: DateTime<Utc>,
    fork: Option<String>,
    shape: crate::integration::Shape,
    evaluate: Option<CreateEvaluationCheckout<'_>>,
    danger_floor: DangerFloor<'_>,
) -> Result<StatusReport> {
    build_at_with_shape_and_footprint(
        state,
        cwd,
        gates,
        policy,
        target_unreadable,
        dependency_status,
        blocks,
        now,
        fork,
        shape,
        evaluate,
        true,
        danger_floor,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_at_with_shape_and_footprint(
    state: &ChangeState,
    cwd: &Path,
    gates: &GatesFile,
    policy: &PolicyFile,
    target_unreadable: bool,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    now: DateTime<Utc>,
    fork: Option<String>,
    shape: crate::integration::Shape,
    evaluate: Option<CreateEvaluationCheckout<'_>>,
    allow_git_footprint_fallback: bool,
    danger_floor: DangerFloor<'_>,
) -> Result<StatusReport> {
    // A closed change is judged at the head its ledger recorded: its branch
    // may be deleted or reused, and its target is never merged into again.
    let (current_head, target_head) = if state.is_closed() {
        (state.closed_head().map(str::to_string), None)
    } else {
        (
            gitio::branch_head(cwd, &state.branch).ok(),
            gitio::branch_head(cwd, &state.target_branch).ok(),
        )
    };
    // One merge-tree run answers both questions it can answer: whether the
    // text conflicts, and what a clean merge would ship.
    let merge = match (&current_head, &target_head) {
        (Some(head), Some(target)) => Some(gitio::merge_outcome(cwd, target, head)?),
        _ => None,
    };
    let diverged = if shape == crate::integration::Shape::FfOnly && policy.contribution.is_none() {
        match (state.latest_patchset(), &target_head) {
            (Some(patchset), Some(target)) => {
                let (ancestor, contained) =
                    crate::integration::ancestry(cwd, target, &patchset.head)?;
                !crate::integration::ff_eligible(ancestor, contained)
            }
            _ => false,
        }
    } else {
        false
    };
    let needs_rebase = diverged || merge.as_ref().is_some_and(|merge| merge.conflicts);
    let merged_tree = merge.and_then(|merge| merge.tree);
    // The predicate integration refuses on, so readiness never reads ready
    // for a patchset integration would refuse. A read that fails leaves the
    // refusal to integration, which reports the failure itself.
    let reserved = match (state.is_closed(), state.latest_patchset()) {
        (false, Some(patchset)) => crate::git_health::shipped_reserved(
            cwd,
            &patchset.base,
            &patchset.head,
            target_head.as_deref(),
        )
        .ok()
        .flatten(),
        _ => None,
    };
    let worktree_dirty = if state.is_closed() {
        None
    } else {
        state
            .worktree
            .as_deref()
            .map(Path::new)
            .filter(|worktree| worktree_path(worktree) == WorktreePath::Directory)
            .map(|worktree| gitio::is_clean(worktree).map(|clean| !clean))
            .transpose()?
    };
    let danger = DangerScope::resolve(
        state,
        policy,
        cwd,
        current_head.as_deref(),
        DangerResolveContext {
            target_head: target_head.as_deref(),
            merged_tree: merged_tree.as_deref(),
            floor: danger_floor,
        },
    );
    let role_advisories = if state.is_closed() {
        Vec::new()
    } else {
        role_trailer_advisories(
            state,
            cwd,
            target_head.as_deref(),
            current_head.as_deref(),
            policy,
            &danger,
        )
    };
    let commit_destination = if state.is_closed() {
        CommitDestination::None
    } else {
        CommitDestination::Target(target_head.as_deref())
    };
    let mut report = build_report(
        state,
        gates,
        policy,
        target_unreadable,
        dependency_status,
        blocks,
        now,
        Some(cwd),
        ProbeSite::Live {
            invoking: cwd,
            create: evaluate,
        },
        current_head,
        commit_destination,
        needs_rebase,
        reserved,
        merged_tree,
        worktree_dirty,
        danger,
        fork,
        allow_git_footprint_fallback,
    )?;
    report.observed_target_head = target_head;
    report.advisories.extend(role_advisories);
    Ok(report)
}

/// Build a report from a state replayed to a past event. Live Git facts are
/// not consulted: an open state is judged at its latest patchset's head, a
/// closed one at the head its closure recorded, and rebase state is not
/// simulated. Used by `--at`.
/// A report derived from the ledger alone, for callers with no working tree.
///
/// `repo` is any path inside the repository. It is not a working tree and is
/// not read as one: resolving the danger scope needs the recorded base and
/// patchset head plus the objects they name, which every clone already has.
/// Passing `None` leaves the scope undetermined, which assumes dangerous.
#[allow(clippy::too_many_arguments)]
pub fn build_as_of(
    state: &ChangeState,
    gates: &GatesFile,
    policy: &PolicyFile,
    target_unreadable: bool,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    now: DateTime<Utc>,
    repo: Option<&Path>,
    fork: Option<String>,
) -> Result<StatusReport> {
    let current_head = match state.closed_head() {
        Some(head) => Some(head.to_string()),
        None => state
            .latest_patchset()
            .map(|patchset| patchset.head.clone()),
    };
    build_report(
        state,
        gates,
        policy,
        target_unreadable,
        dependency_status,
        blocks,
        now,
        repo,
        ProbeSite::Replay,
        current_head.clone(),
        CommitDestination::None,
        false,
        None,
        None,
        None,
        match repo {
            Some(repo) => DangerScope::resolve(
                state,
                policy,
                repo,
                current_head.as_deref(),
                DangerResolveContext::default(),
            ),
            None => DangerScope::undetermined(state),
        },
        fork,
        true,
    )
}

pub(crate) fn waiver_fact(state: &ChangeState, event: &str, origin: &str) -> bool {
    state
        .privilege_scope
        .as_ref()
        .is_none_or(|scope| scope.permits(event, origin, crate::import_authorization::Role::Waiver))
}

/// Resolve `(review_rounds, routing_review_rounds)`:
/// - `review_rounds` is the explicitly declared `[review] rounds` cap that
///   authorizes `reviewed_with_findings` integration (strictly opt-in; never
///   synthesized in undeclared repos).
/// - `routing_review_rounds` is the read-side routing loop brake: matches any
///   explicit count, becomes `None` when explicitly overridden to `unlimited`,
///   and defaults to [`DEFAULT_ROUTING_REVIEW_ROUNDS`] (2) when undeclared.
pub(super) fn round_limits(
    state: &ChangeState,
    reviewed: Option<&crate::state::Patchset>,
    policy: &PolicyFile,
) -> (Option<u32>, Option<u32>) {
    let (event, origin) = &state.review_round_origin;
    let opening_eligible = waiver_fact(state, event, origin);
    let plan_limit = reviewed
        .and_then(|patchset| patchset.brief_ref.as_ref())
        .and_then(|reference| {
            state
                .briefs
                .iter()
                .find(|brief| brief.event_id == reference.event_id)
        })
        .filter(|brief| waiver_fact(state, &brief.event_id, &brief.origin))
        .and_then(|brief| brief.plan_source.as_ref()?.review_rounds);
    let opening_unlimited = opening_eligible && state.review_rounds_unlimited;
    let base_declared = if opening_unlimited {
        None
    } else {
        state
            .review_rounds
            .filter(|_| opening_eligible)
            .or(plan_limit)
            .or(state.milestone_review_rounds.filter(|_| opening_eligible))
            .or(policy.review.rounds)
            .map(std::num::NonZeroU32::get)
    };

    let mid_override = state
        .review_rounds_override
        .as_ref()
        .filter(|ov| waiver_fact(state, &ov.event_id, &ov.origin_replica_id));
    if let Some(ov) = mid_override {
        if ov.unlimited {
            return (None, None);
        }
        if let Some(rounds) = ov.rounds.map(std::num::NonZeroU32::get) {
            // Only adjust `review_rounds` (integration shortcut) when this
            // change/repo already opted into `[review] rounds`; on undeclared
            // repos, extending rounds extends only the routing brake so
            // requesting extra review never enables unreviewed-repair merging.
            let auth_rounds = base_declared.map(|_| rounds);
            return (auth_rounds, Some(rounds));
        }
    }

    if opening_unlimited {
        (None, None)
    } else if let Some(rounds) = base_declared {
        (Some(rounds), Some(rounds))
    } else if state.is_closed() {
        (None, None)
    } else {
        (None, Some(DEFAULT_ROUTING_REVIEW_ROUNDS))
    }
}

pub(super) fn final_round_max_lines_limit(
    state: &ChangeState,
    reviewed: Option<&crate::state::Patchset>,
    policy: &PolicyFile,
) -> Option<u64> {
    let (event, origin) = &state.review_round_origin;
    let opening_eligible = waiver_fact(state, event, origin);
    let plan_limit = reviewed
        .and_then(|patchset| patchset.brief_ref.as_ref())
        .and_then(|reference| {
            state
                .briefs
                .iter()
                .find(|brief| brief.event_id == reference.event_id)
        })
        .filter(|brief| waiver_fact(state, &brief.event_id, &brief.origin))
        .and_then(|brief| brief.plan_source.as_ref()?.final_round_max_lines);
    state
        .final_round_max_lines
        .filter(|_| opening_eligible)
        .or(plan_limit)
        .or(state
            .milestone_final_round_max_lines
            .filter(|_| opening_eligible))
        .or(policy.review.final_round_max_lines)
        .map(std::num::NonZeroU64::get)
}

pub(super) fn replayed_approval(
    state: &ChangeState,
    cwd: Option<&Path>,
    latest: &crate::state::Patchset,
    external: &[crate::state::ExternalVerdictEntry],
) -> Option<crate::model::ReplayedIdentical> {
    let cwd = cwd?;
    let verdict = state
        .latest_verdict()
        .filter(|verdict| verdict.verdict == Verdict::Approved && verdict.provisional.is_none())?;
    let position = |patchset_id: &str| {
        state
            .patchsets
            .iter()
            .position(|patchset| patchset.id == patchset_id)
    };
    let mut replay_index = position(&latest.id)?;
    let mut replay = latest;
    while replay.id != verdict.patchset_id {
        let (event, origin) = replay.replay_origin.as_ref()?;
        if !waiver_fact(state, event, origin) || replay.approved_head != replay.head {
            return None;
        }
        let prior_id = replay.replayed_identical_from.as_deref()?;
        let prior_index = position(prior_id)?;
        let prior = &state.patchsets[prior_index];
        if prior_index >= replay_index
            || prior.approved_head != prior.head
            || prior.brief_ref != replay.brief_ref
            || external
                .iter()
                .rfind(|external| external.revision == prior.head)
                .is_some_and(|external| external.verdict != crate::model::ExternalVerdict::Approved)
            || !gitio::identical_change_diff(
                cwd,
                &prior.base,
                &prior.head,
                &replay.base,
                &replay.head,
            )
            .ok()?
        {
            return None;
        }
        replay_index = prior_index;
        replay = prior;
    }
    (replay.id != latest.id).then(|| crate::model::ReplayedIdentical {
        kind: crate::model::ReplayApprovalKind::ReplayedIdentical,
        reviewed_patchset: replay.id.clone(),
        reviewed_base: replay.base.clone(),
        replayed_base: latest.base.clone(),
    })
}

pub(super) enum ReviewedWithFindingsOutcome {
    Qualified(crate::model::ReviewedWithFindings),
    Disqualified(String),
    Inapplicable,
}

pub(super) fn verdict_clears_assessed(
    state: &ChangeState,
    policy: &PolicyFile,
    verdict: &crate::state::VerdictEntry,
) -> bool {
    !state.verdict_uses_assessed(verdict, policy.policy.review_clearance)
        || state.verdict_clearance_gap(verdict).is_none()
}

pub(super) fn eligible_cr_rounds(
    state: &ChangeState,
    policy: &PolicyFile,
    independent: &impl Fn(&crate::state::VerdictEntry) -> bool,
) -> u32 {
    state
        .verdicts
        .iter()
        .filter(|entry| {
            entry.verdict == Verdict::ChangesRequested
                && state.review_eligible(&entry.event_id, &entry.origin_replica_id)
                && verdict_clears_assessed(state, policy, entry)
                && independent(entry)
        })
        .map(|entry| &entry.patchset_id)
        .collect::<BTreeSet<_>>()
        .len() as u32
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reviewed_with_findings(
    state: &ChangeState,
    policy: &PolicyFile,
    cwd: Option<&Path>,
    limit: u32,
    final_round_max_lines: Option<u64>,
    latest: &crate::state::Patchset,
    verdict: &crate::state::VerdictEntry,
    resolutions: &BTreeMap<String, ResolutionCommitStatus>,
    open_blocking: &[String],
    external: &[crate::state::ExternalVerdictEntry],
    independent: &impl Fn(&crate::state::VerdictEntry) -> bool,
) -> ReviewedWithFindingsOutcome {
    use crate::model::{DispositionStatus, ReviewedFinding, ReviewedWithFindings};

    if verdict.verdict != Verdict::ChangesRequested || !open_blocking.is_empty() {
        return ReviewedWithFindingsOutcome::Inapplicable;
    }
    let Some(reviewed) = state
        .patchsets
        .iter()
        .find(|patchset| patchset.id == verdict.patchset_id)
    else {
        return ReviewedWithFindingsOutcome::Inapplicable;
    };
    if !verdict_clears_assessed(state, policy, verdict)
        || !independent(verdict)
        || external
            .iter()
            .rfind(|entry| entry.revision == reviewed.head)
            .is_some_and(|entry| entry.verdict != crate::model::ExternalVerdict::Approved)
    {
        return ReviewedWithFindingsOutcome::Inapplicable;
    }
    let rounds = eligible_cr_rounds(state, policy, independent);
    if rounds < limit
        || latest.approved_head != latest.head
        || reviewed.approved_head != reviewed.head
        || latest.brief_ref != reviewed.brief_ref
        || latest.base != reviewed.base
    {
        return ReviewedWithFindingsOutcome::Inapplicable;
    }

    let mut entries = Vec::new();
    let mut fixing_commits = BTreeSet::new();
    let mut named_blocker = false;
    for finding in state.findings.values() {
        let in_round = finding.patchset_id.as_deref() == Some(&reviewed.id);
        if !finding.blocking && !in_round {
            continue;
        }
        let tips = finding.tips();
        let tip = match tips.as_slice() {
            [tip] => Some(*tip),
            _ => None,
        };
        if finding.blocking {
            named_blocker |= in_round;
            let Some(tip) = tip else {
                return ReviewedWithFindingsOutcome::Inapplicable;
            };
            match tip.status {
                DispositionStatus::Deferred => {
                    if !tip
                        .deferral
                        .as_ref()
                        .is_some_and(|deferral| deferral.permits(&finding.tags))
                    {
                        return ReviewedWithFindingsOutcome::Inapplicable;
                    }
                }
                DispositionStatus::Resolved => match resolutions.get(&finding.id) {
                    Some(ResolutionCommitStatus::Contained(commit)) => {
                        fixing_commits.insert(commit.as_str());
                    }
                    Some(ResolutionCommitStatus::CarriedByPatchId { carried, .. }) => {
                        fixing_commits.insert(carried.as_str());
                    }
                    Some(ResolutionCommitStatus::Unbound) if reviewed.id == latest.id => {}
                    _ => return ReviewedWithFindingsOutcome::Inapplicable,
                },
                _ => return ReviewedWithFindingsOutcome::Inapplicable,
            }
        }
        entries.push(ReviewedFinding {
            finding: finding.id.clone(),
            disposition: tip.map(|entry| entry.event_id.clone()),
            status: tip.map(|entry| entry.status),
            deferral: tip.and_then(|entry| entry.deferral.clone()),
        });
    }
    if !named_blocker {
        return ReviewedWithFindingsOutcome::Inapplicable;
    }
    if reviewed.id != latest.id {
        let Some(cwd) = cwd else {
            return ReviewedWithFindingsOutcome::Inapplicable;
        };
        if !gitio::is_ancestor(cwd, &reviewed.head, &latest.head).unwrap_or(false) {
            return ReviewedWithFindingsOutcome::Inapplicable;
        }
        let Ok(added) = gitio::range_commits_with_parents(cwd, &reviewed.head, &latest.head) else {
            return ReviewedWithFindingsOutcome::Inapplicable;
        };
        if added
            .iter()
            .any(|(id, parents)| parents.len() != 1 || !fixing_commits.contains(id.as_str()))
        {
            return ReviewedWithFindingsOutcome::Inapplicable;
        }
        let Ok(fix_diff) = gitio::raw_tree_diff_between(cwd, &reviewed.head, &latest.head) else {
            return ReviewedWithFindingsOutcome::Disqualified(format!(
                "unreviewed fix range {}..{} could not be diffed in Git; \
                 revert the out-of-scope edit or defer the finding to a live home, \
                 or take an ordinary review pass",
                reviewed.head, latest.head
            ));
        };
        let fix_paths: Vec<Vec<u8>> = fix_diff.into_iter().map(|entry| entry.path).collect();

        let mut excluded_hits: BTreeMap<String, crate::siblings::ExcludedTouched> = BTreeMap::new();
        if let Some(brief_ref) = reviewed.brief_ref.as_ref() {
            let Some(chain) = unwaived_brief_chain(state, &brief_ref.event_id) else {
                return ReviewedWithFindingsOutcome::Disqualified(format!(
                    "bound brief {} could not be resolved to check excluded paths; \
                     revert the out-of-scope edit or defer the finding to a live home, \
                     or take an ordinary review pass",
                    brief_ref.event_id
                ));
            };
            for brief in chain.iter().rev() {
                match brief_sibling_entries(brief) {
                    Ok(entries) => {
                        if !entries.is_empty() {
                            for (path, hit) in
                                crate::siblings::classify_excluded(&entries, &fix_paths)
                            {
                                excluded_hits.entry(path).or_insert(hit);
                            }
                        }
                    }
                    Err(err)
                        if brief.siblings_mode == Some(crate::model::SiblingsMode::Enforce) =>
                    {
                        return ReviewedWithFindingsOutcome::Disqualified(format!(
                            "bound brief `siblings` exclusions could not be evaluated ({err}); \
                             revert the out-of-scope edit or defer the finding to a live home, \
                             or take an ordinary review pass"
                        ));
                    }
                    Err(_) => {}
                }
            }
        }

        let mut new_danger_hits: BTreeSet<String> = BTreeSet::new();
        if policy.danger.is_declared() {
            let fix_danger: Vec<&[u8]> = fix_paths
                .iter()
                .map(Vec::as_slice)
                .filter(|path| policy.danger.is_dangerous_bytes(path))
                .collect();
            if !fix_danger.is_empty() {
                let Ok(reviewed_base) = gitio::merge_base(cwd, &reviewed.base, &reviewed.head)
                else {
                    return ReviewedWithFindingsOutcome::Disqualified(format!(
                        "unreviewed fix range touched [danger] path(s) and reviewed patchset {} \
                         merge base could not be resolved in Git; revert the out-of-scope edit \
                         or defer the finding to a live home, or take an ordinary review pass",
                        reviewed.id
                    ));
                };
                let Ok(reviewed_diff) =
                    gitio::raw_tree_diff_between(cwd, &reviewed_base, &reviewed.head)
                else {
                    return ReviewedWithFindingsOutcome::Disqualified(format!(
                        "unreviewed fix range touched [danger] path(s) and reviewed patchset {} \
                         diff could not be computed in Git; revert the out-of-scope edit or defer \
                         the finding to a live home, or take an ordinary review pass",
                        reviewed.id
                    ));
                };
                let reviewed_paths: BTreeSet<Vec<u8>> =
                    reviewed_diff.into_iter().map(|entry| entry.path).collect();
                for path in fix_danger {
                    if !reviewed_paths.contains(path) {
                        new_danger_hits.insert(String::from_utf8_lossy(path).into_owned());
                    }
                }
            }
        }

        let mut line_limit_reason: Option<String> = None;
        if let Some(max_lines) = final_round_max_lines {
            // Recompute insertions + deletions directly from Git (`git -c
            // diff.relative=false diff -z --numstat --no-renames`); never trust
            // `PatchsetAdded.footprint`. Binary files contribute 0 lines (their
            // paths remain protected by the brief-excluded and `[danger]`
            // structural guards above).
            let Ok(fix_footprint) =
                gitio::diff_footprint_between(cwd, &reviewed.head, &latest.head)
            else {
                return ReviewedWithFindingsOutcome::Disqualified(format!(
                    "unreviewed fix range {}..{} could not be measured in Git for \
                     final_round_max_lines ({max_lines}); shrink the repair or defer \
                     the finding to a live home, or take an ordinary review pass",
                    reviewed.head, latest.head
                ));
            };
            let fix_lines = fix_footprint
                .insertions
                .saturating_add(fix_footprint.deletions);
            if fix_lines > max_lines {
                line_limit_reason = Some(format!(
                    "fix range changed {fix_lines} lines (limit {max_lines})"
                ));
            }
        }

        if !excluded_hits.is_empty() || !new_danger_hits.is_empty() || line_limit_reason.is_some() {
            let mut reasons = Vec::new();
            if !excluded_hits.is_empty() {
                let items = excluded_hits
                    .values()
                    .map(crate::siblings::ExcludedTouched::format_detail)
                    .collect::<Vec<_>>()
                    .join(", ");
                reasons.push(format!("brief-excluded path(s): {items}"));
            }
            if !new_danger_hits.is_empty() {
                let items = new_danger_hits.into_iter().collect::<Vec<_>>().join(", ");
                reasons.push(format!("newly entered [danger] path(s): {items}"));
            }
            if reasons.is_empty() {
                let line_reason = line_limit_reason.unwrap_or_default();
                return ReviewedWithFindingsOutcome::Disqualified(format!(
                    "unreviewed fix range disqualified: {line_reason}; \
                     shrink the repair or defer the finding to a live home, \
                     or take an ordinary review pass"
                ));
            }
            let detail = match line_limit_reason {
                Some(line_reason) => format!(
                    "unreviewed fix range disqualified because it touched {} and {line_reason}; \
                     revert or shrink the out-of-scope edit or defer the finding to a live home, \
                     or take an ordinary review pass",
                    reasons.join("; ")
                ),
                None => format!(
                    "unreviewed fix range disqualified because it touched {}; \
                     revert the out-of-scope edit or defer the finding to a live home, \
                     or take an ordinary review pass",
                    reasons.join("; ")
                ),
            };
            return ReviewedWithFindingsOutcome::Disqualified(detail);
        }
    }
    ReviewedWithFindingsOutcome::Qualified(ReviewedWithFindings {
        verdict: verdict.event_id.clone(),
        reviewed_patchset: reviewed.id.clone(),
        rounds,
        limit,
        findings: entries,
    })
}

pub(super) static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many status reports this process has built.
pub(crate) fn reports_built() -> usize {
    REPORTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// `probe_site` says where a declared environment probe may run: a live
/// report probes the content the evidence is looked up at, and a ledger
/// replay reports recorded identities without probing.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_report(
    state: &ChangeState,
    gates: &GatesFile,
    policy: &PolicyFile,
    target_unreadable: bool,
    dependency_status: BlockerStatus,
    blocks: Vec<String>,
    now: DateTime<Utc>,
    cwd: Option<&Path>,
    probe_site: ProbeSite<'_>,
    current_head: Option<String>,
    commit_destination: CommitDestination<'_>,
    needs_rebase: bool,
    reserved: Option<crate::git_health::ReservedCommit>,
    merged_tree: Option<String>,
    worktree_dirty: Option<bool>,
    danger: DangerScope,
    fork: Option<String>,
    allow_git_footprint_fallback: bool,
) -> Result<StatusReport> {
    REPORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::perf::count("status_reports", 1);
    let provenance_mode = policy.provenance.git_identity;
    let provenance_check_enabled = provenance_mode == crate::config::GitIdentityMode::PerActor;
    let mut latest_patchset = state.latest_patchset().cloned();
    if let Some(patchset) = &mut latest_patchset {
        patchset.provenance_mismatch = state::provenance_mismatch(
            provenance_mode,
            patchset.claim_actor.as_deref(),
            patchset.author.as_ref(),
            patchset.committer.as_ref(),
        );
    }
    // The review subject derives from the same methods the independence
    // check calls, so the projection cannot drift from what the gate does.
    // Once closed, the closure's source patchset is the subject that shipped;
    // latest_patchset remains the separate history projection.
    let review_subject = state
        .debt_subject_patchset()
        .map(review_subject_for_patchset);
    let head_matches = match (&current_head, &latest_patchset) {
        (Some(h), Some(p)) => *h == p.head,
        _ => false,
    };
    let comparison = match state
        .closure
        .as_ref()
        .and_then(|closure| closure.source_patchset_id.as_deref())
    {
        Some(id) => state.patchsets.iter().find(|patchset| patchset.id == id),
        None => state.latest_patchset(),
    };
    let comparison_patchset = comparison.map(|patchset| patchset.id.clone());
    let head_matches_comparison_patchset = comparison
        .zip(current_head.as_deref())
        .is_some_and(|(patchset, head)| patchset.head == head);
    // An approval stands on the commit it approved, followed only through
    // rewrites that changed its signature, appended role entries, or both.
    // The patchset's own head follows every rewrite, so gate evidence and the
    // review subject keep describing the branch; only the verdict is left
    // behind by a rewrite that changed anything else.
    let approved_head_matches = match (&current_head, &latest_patchset) {
        (Some(h), Some(p)) => *h == p.approved_head,
        _ => false,
    };
    let base_drift = cwd.and_then(|cwd| {
        state.latest_brief().and_then(|brief| {
            brief_base_drift(cwd, brief.base_revision.as_deref(), current_head.as_deref())
        })
    });

    let review_map = reviewer_coverage(state);
    let eligible_external: Vec<_> = state
        .external_verdicts
        .iter()
        .filter(|verdict| {
            state.privilege_scope.as_ref().is_none_or(|scope| {
                scope.permits(
                    &verdict.event_id,
                    &verdict.origin_replica_id,
                    crate::import_authorization::Role::ExternalDecision,
                )
            })
        })
        .cloned()
        .collect();
    let implementers = reviewed_patchset_implementers(state, policy);
    let replayed_approval = latest_patchset
        .as_ref()
        .filter(|_| head_matches)
        .and_then(|latest| replayed_approval(state, cwd, latest, &eligible_external));
    let reviewed_patchset = state.latest_verdict().and_then(|verdict| {
        state
            .patchsets
            .iter()
            .find(|patchset| patchset.id == verdict.patchset_id)
    });
    let (review_rounds, routing_review_rounds) = round_limits(
        state,
        reviewed_patchset.or(latest_patchset.as_ref()),
        policy,
    );
    let final_round_max_lines = final_round_max_lines_limit(
        state,
        reviewed_patchset.or(latest_patchset.as_ref()),
        policy,
    );
    let eligible_verdict_tips = state.eligible_verdict_tips();
    let mut approval = approval::decide(&ApprovalFacts {
        tiebreak: state
            .latest_verdict()
            .is_some_and(|verdict| state.verdict_tiebreak(verdict).is_some()),
        ladder_clearance: state
            .latest_verdict()
            .and_then(|verdict| state.verdict_ladder_clearance(verdict)),
        latest_patchset: latest_patchset.as_ref(),
        implementers: reviewed_patchset
            .and_then(|patchset| implementers.get(&patchset.id))
            .map_or(&[][..], Vec::as_slice),
        current_head: current_head.as_deref(),
        head_matches,
        approved_head_matches,
        replayed_identical_from: reviewed_patchset.filter(|_| replayed_approval.is_some()),
        verdict_tips: &eligible_verdict_tips,
        external_verdicts: &eligible_external,
        debt_waives_latest_patchset: state.debt_waives_latest_patchset(),
        forbid_self_approval: policy.policy.forbid_self_approval,
        forbid_self_approval_sources: policy
            .sources
            .sources_for("policy.forbid_self_approval=true")
            .join(", "),
        danger: &danger,
        review_map: &review_map,
        provisional_approval_reason: state
            .outstanding_provisional_approval()
            .and_then(|verdict| verdict.provisional.as_deref()),
        reviewed_only_by_brief_author: latest_patchset
            .as_ref()
            .and_then(|patchset| reviewed_only_by_brief_author(state, patchset)),
        debt_outstanding: state.debt_outstanding(),
        review_clearance: policy.policy.review_clearance,
    });
    if !approval.approval_valid
        && !approval.waiver_satisfies_approval
        && approval.approval_rejection_reason.is_none()
    {
        let origins: BTreeSet<_> = state
            .verdicts
            .iter()
            .filter(|verdict| !state.review_eligible(&verdict.event_id, &verdict.origin_replica_id))
            .map(|verdict| verdict.origin_replica_id.as_str())
            .collect();
        if !origins.is_empty() {
            approval.approval_rejection_reason = Some(format!(
                "imported verdict origins {origins:?} are ineligible; local verdict owed"
            ));
        }
    }

    let ApprovalOutcome {
        verdict,
        external_verdicts,
        current_external_verdict,
        local_verdict_refuses_this_head,
        external_refuses_this_head,
        approval_valid,
        waiver_satisfies_approval,
        approval_waived_by_debt,
        approval_rejection_reason,
        verdict_contested,
        mut advisories,
    } = approval;
    if !state.is_closed() {
        advisories.extend(missing_changelog_advisory(state, cwd));
    }
    advisories.extend(
        gates
            .retired_bypass_keys()
            .into_iter()
            .map(|detail| Advisory {
                code: "gate-bypass-retired",
                detail,
            }),
    );
    for (event, entry) in state
        .verdicts
        .iter()
        .filter_map(|verdict| {
            state
                .verdict_tiebreak(verdict)
                .map(|entry| (&verdict.event_id, entry))
        })
        .chain(state.audit_verdicts.iter().filter_map(|audit| {
            state
                .audit_tiebreak(audit)
                .map(|entry| (&audit.event_id, entry))
        }))
    {
        advisories.push(Advisory {
            code: "tiebreak-reviewer",
            detail: format!("read {event}: {}", entry.label()),
        });
    }

    // Computed before the report takes ownership of the head it is compared
    // against. A waiver covers exactly the revision it names.
    let dirty_tree_waiver_in_force = state
        .eligible_dirty_tree_waiver()
        .cloned()
        .filter(|waiver| Some(&waiver.revision) == current_head.as_ref());

    let resolution_statuses = evaluate_finding_resolutions(cwd, state, current_head.as_deref());
    let findings: Vec<FindingSummary> = state
        .findings
        .values()
        .map(|f| {
            let resolution_commit_status = resolution_statuses.get(&f.id).cloned();
            let status = effective_finding_status(f, resolution_commit_status.as_ref());
            let resolution_survival = resolution_commit_status
                .as_ref()
                .and_then(ResolutionCommitStatus::to_survival);
            FindingSummary {
                id: f.id.clone(),
                blocking: f.blocking,
                severity: f.severity,
                summary: f.summary.clone(),
                status,
                contested: f.contested(),
                body: f.body.clone(),
                anchor: f.anchor.clone(),
                patchset_id: f.patchset_id.clone(),
                reported_by: f.reported_by.clone(),
                tags: f.tags.clone(),
                deferral: f.current_deferral().map(|(_, deferral)| deferral.clone()),
                resolution_survival,
                resolution_commit_status,
            }
        })
        .collect();

    let open_blocking: Vec<String> = state
        .findings
        .values()
        .filter(|f| {
            f.blocks_integration()
                || (f.blocking
                    && resolution_statuses
                        .get(&f.id)
                        .is_some_and(ResolutionCommitStatus::leaves_open))
        })
        .map(|f| f.id.clone())
        .collect();

    let round_tree_matches = || {
        let (Some(cwd), Some(latest), Some(merged)) =
            (cwd, latest_patchset.as_ref(), merged_tree.as_deref())
        else {
            return false;
        };
        let Ok(edit) = gitio::raw_tree_diff_between(cwd, &latest.base, &latest.head) else {
            return false;
        };
        let Ok(drift) = gitio::raw_tree_diff_between(cwd, &latest.head, merged) else {
            return false;
        };
        let edited: BTreeSet<_> = edit.iter().map(|entry| &entry.path).collect();
        drift.iter().all(|entry| !edited.contains(&entry.path))
    };
    let verdict_is_independent = |entry: &crate::state::VerdictEntry| {
        if !verdict_clears_assessed(state, policy, entry) {
            return false;
        }
        if !danger.requires_independent_review(policy) {
            return true;
        }
        state
            .patchsets
            .iter()
            .find(|patchset| patchset.id == entry.patchset_id)
            .is_some_and(|patchset| {
                approval::self_approval_rejection(
                    patchset,
                    entry.effective_author(),
                    entry.author_assumed(),
                    &entry.judged_models(),
                    implementers.get(&patchset.id).map_or(&[], Vec::as_slice),
                    state.verdict_tiebreak(entry).is_some(),
                )
                .is_none()
            })
    };
    let review_rounds_completed = (!state.is_closed()
        && (review_rounds.is_some() || routing_review_rounds.is_some()))
    .then(|| eligible_cr_rounds(state, policy, &verdict_is_independent));
    let at_review_round_limit = routing_review_rounds
        .zip(review_rounds_completed)
        .is_some_and(|(limit, completed)| completed >= limit);
    let (reviewed_with_findings, reviewed_with_findings_disqualification) = if state.is_closed() {
        (
            state.closure.as_ref().and_then(|closure| {
                closure
                    .authorization
                    .as_ref()?
                    .reviewed_with_findings
                    .clone()
            }),
            None,
        )
    } else if head_matches
        && !external_refuses_this_head
        && !approval_valid
        && policy.contribution.is_none()
        && review_rounds.is_some()
        && state
            .latest_verdict()
            .is_some_and(|verdict| verdict.verdict == Verdict::ChangesRequested)
        && round_tree_matches()
    {
        match review_rounds
            .zip(latest_patchset.as_ref())
            .zip(state.latest_verdict())
            .map(|((limit, latest), verdict)| {
                reviewed_with_findings(
                    state,
                    policy,
                    cwd,
                    limit,
                    final_round_max_lines,
                    latest,
                    verdict,
                    &resolution_statuses,
                    &open_blocking,
                    &eligible_external,
                    &verdict_is_independent,
                )
            }) {
            Some(ReviewedWithFindingsOutcome::Qualified(review)) => (Some(review), None),
            Some(ReviewedWithFindingsOutcome::Disqualified(reason)) => (None, Some(reason)),
            Some(ReviewedWithFindingsOutcome::Inapplicable) | None => (None, None),
        }
    } else {
        (None, None)
    };
    if let Some(review) = &reviewed_with_findings {
        advisories.push(Advisory {
            code: "reviewed-with-findings",
            detail: format!("{} (findings-deferred debt)", review.detail()),
        });
    } else if let Some(rounds) = review_rounds.filter(|_| !state.is_closed()) {
        let detail = match reviewed_with_findings_disqualification {
            Some(reason) => format!("final review round {rounds}; {reason}"),
            None => format!("final review round {rounds}; integration after a change request requires each blocking finding to be resolved or deferred"),
        };
        advisories.push(Advisory {
            code: "review-round-limit",
            detail,
        });
    } else if at_review_round_limit {
        if let Some(limit) = routing_review_rounds {
            advisories.push(Advisory {
                code: "review-round-limit",
                detail: format!(
                    "routing loop brake reached at {limit} change-request round(s); decide next step as lead, run an explicit review, declare debt on a repair snapshot, or extend with `arc rounds limit {} <N|unlimited>`",
                    state.slug
                ),
            });
        }
    }
    let replayed_approval =
        replayed_approval.filter(|_| approval_valid && !approval_waived_by_debt);
    if let Some(replay) = &replayed_approval {
        advisories.push(Advisory {
            code: "replayed-identical",
            detail: format!(
                "approval of {} covers the identical replay; destination gates still apply",
                replay.reviewed_patchset
            ),
        });
    }
    for finding in state.findings.values().chain(state.audit_findings.values()) {
        if let Some((_, deferral)) = finding.current_deferral() {
            advisories.push(Advisory {
                code: "finding-deferred",
                detail: format!("{} → {}", finding.id, deferral.home.reference()),
            });
        }
    }
    let round_satisfies_review = reviewed_with_findings.is_some();
    // The tree the gates must answer for, named only where it is not the
    // head's own — that is, where a merge would ship content neither branch
    // committed.
    let head_tree = cwd
        .zip(current_head.as_deref())
        .and_then(|(cwd, head)| gitio::commit_tree(cwd, head).ok());
    let evaluated_tree = merged_tree
        .clone()
        .filter(|merged| head_tree.as_ref() != Some(merged));
    // A gate answers for content, so content is the key everywhere it is
    // known: the merge's tree where the change is behind its target, the
    // head's own otherwise. A rebase that moves the base without touching the
    // diff produces a new commit holding a tree some run already answered
    // for, and that answer still describes what ships. Only a head whose tree
    // cannot be read falls back to the revision.
    let lookup_tree = evaluated_tree.clone().or_else(|| head_tree.clone());
    let legacy_trees = match (&lookup_tree, cwd) {
        (Some(_), Some(cwd)) => legacy_evidence_trees(state, cwd),
        _ => BTreeMap::new(),
    };
    let resolve_tree = |revision: &str| legacy_trees.get(revision).cloned();

    let mut gate_statuses: Vec<GateStatus> = Vec::new();
    // A probe is one property of the checkout, so gates declaring the same
    // probe under the same bound share one run. The checkout is resolved at
    // the first probe that needs one, and one this report owns lives until
    // the report is built.
    let mut probe_runs: BTreeMap<(String, Option<u64>), crate::gates::ProbeRun> = BTreeMap::new();
    let mut probe_subject: Option<ProbeSubject> = None;
    let live = matches!(probe_site, ProbeSite::Live { .. });
    for (name, gate) in gates.required_for(&state.profile) {
        let _confinement = crate::confinement::Scope::new(&gate.confine);
        let bound = |entry: &state::VerificationEntry| {
            current_head.as_deref().is_some_and(|head| {
                answers_for_commit(entry, gate, head, commit_destination, &state.rewrites, cwd)
            })
        };
        let evidence_at = |matches: &dyn Fn(&state::VerificationEntry) -> bool| match (
            &lookup_tree,
            current_head.as_deref(),
        ) {
            (Some(tree), _) => state.gate_evidence_at_tree_matching(
                name,
                tree,
                &resolve_tree,
                |entry: &state::VerificationEntry| {
                    crate::state::verification_event(state, entry)
                        == crate::model::GateEvent::Integration
                        && entry
                            .base_pass
                            .as_ref()
                            .is_none_or(|base| base.target == state.target_branch)
                        && bound(entry)
                        && matches(entry)
                },
            ),
            (None, Some(head)) => {
                state.gate_evidence_at_matching(name, head, |entry: &state::VerificationEntry| {
                    crate::state::verification_event(state, entry)
                        == crate::model::GateEvent::Integration
                        && entry
                            .base_pass
                            .as_ref()
                            .is_none_or(|base| base.target == state.target_branch)
                        && matches(entry)
                })
            }
            (None, None) => None,
        };
        let newest = evidence_at(&|_| true);
        let (current, probe_failed, needs_evaluation) = match gate.environment.as_deref() {
            Some(probe) if live && evidence_at(&|e| e.environment.is_some()).is_some() => {
                if probe_subject.is_none() {
                    probe_subject = Some(ProbeSubject::resolve(
                        &probe_site,
                        lookup_tree.as_deref(),
                        state,
                    )?);
                }
                match probe_subject.as_ref().and_then(ProbeSubject::path) {
                    None => (None, None, true),
                    Some(checkout) => {
                        let key = (probe.to_owned(), gate.timeout);
                        if !probe_runs.contains_key(&key) {
                            probe_runs.insert(
                                key.clone(),
                                crate::gates::environment_probe(checkout, probe, gate.timeout)?,
                            );
                        }
                        let run = probe_runs.get(&key).expect("probe run just cached");
                        (
                            run.identity.clone(),
                            run.failure.as_ref().map(|failure| failure.describe()),
                            false,
                        )
                    }
                }
            }
            _ => (None, None, false),
        };
        let evidence = evidence_at(&|e| {
            e.bypass.is_none()
                && matches_declaration(e, gate)
                && if live {
                    matches_environment(e, gate, current.as_deref())
                } else {
                    gate.environment.is_none() || e.environment.is_some()
                }
        })
        .or(newest);
        let bypassed = evidence.is_some_and(|e| e.bypass.is_some());
        // Applicability is asked of a checkout holding the content being
        // evaluated. A ledger replay observes no environment and takes a
        // recorded identity at its word; only a live report can say whether
        // the probe answers for that content.
        let environment = match gate.environment.as_deref() {
            None => None,
            // Nothing ran, so there is no environment to compare.
            Some(_) if bypassed => None,
            Some(_) => {
                let recorded = evidence
                    .and_then(|e| e.environment.as_ref())
                    .map(|environment| environment.identity.clone());
                let inapplicable = current
                    .as_deref()
                    .zip(recorded.as_deref())
                    .is_some_and(|(current, recorded)| current != recorded);
                let unknown = evidence.is_some() && recorded.is_none();
                Some(GateEnvironmentStatus {
                    evidence: recorded,
                    current,
                    inapplicable,
                    unknown,
                    probe_failed,
                    needs_evaluation,
                })
            }
        };
        // A gate that declares an environment probe is answered only by
        // evidence whose recorded identity is the one the probe yields for
        // the evaluated content. A probe that yields none, or that no clean
        // checkout of that content can run, leaves every receipt not-green;
        // a ledger replay counts a recorded identity by its presence.
        let environment_applies = match (&environment, live) {
            (None, _) => true,
            (Some(environment), false) => environment.evidence.is_some(),
            (Some(environment), true) => {
                environment.current.is_some()
                    && environment.evidence.is_some()
                    && !environment.inapplicable
            }
        };
        let result = evidence.map(|e| e.result);
        // Discrimination is asked of the gate at this revision, not of the
        // newest run, so a rerun that appends a plain pass cannot retract
        // what an earlier run established against the same tree.
        let counted_pass = evidence.filter(|e| e.result == crate::model::VerifyResult::Pass);
        let discriminating = counted_pass.and_then(|e| match &lookup_tree {
            Some(tree) => state.gate_falsification_at_tree(name, tree, &resolve_tree),
            None => state.gate_falsification_at(name, &e.revision),
        });
        let outcome = evidence.map_or(
            crate::gate_budget::ExecutionOutcome {
                result: crate::model::VerifyResult::Fail,
                timed_out: false,
                interrupted: false,
            },
            |e| crate::gate_budget::ExecutionOutcome::from_receipt(e.result, e.timed_out),
        );
        let budget_decision = gate.destination_budget_decision(
            outcome,
            crate::gate_budget::BudgetSurface::Integration,
            evidence.map(|e| &e.timing).unwrap_or(&Default::default()),
        );
        let budget = budget_decision.to_judgement();
        let budget_ok = budget_decision.accepted();
        let branch_head_evidence =
            evaluated_tree
                .as_ref()
                .zip(head_tree.as_deref())
                .and_then(|(_, branch_head_tree)| {
                    let matches_head = |entry: &state::VerificationEntry| {
                        crate::state::verification_event(state, entry)
                            == crate::model::GateEvent::Integration
                            && entry
                                .base_pass
                                .as_ref()
                                .is_none_or(|base| base.target == state.target_branch)
                            && (gate.binds != crate::gates::Binding::Commit
                                || (entry.against_target.is_none()
                                    && current_head.as_deref() == Some(entry.revision.as_str())))
                            && entry.bypass.is_none()
                            && matches_declaration(entry, gate)
                            && (gate.environment.is_none() || entry.environment.is_some())
                            && entry.green_at_head(state.eligible_dirty_tree_waiver())
                            && gate
                                .destination_budget_decision(
                                    crate::gate_budget::ExecutionOutcome::from_receipt(
                                        entry.result,
                                        entry.timed_out,
                                    ),
                                    crate::gate_budget::BudgetSurface::Integration,
                                    &entry.timing,
                                )
                                .accepted()
                    };
                    state
                        .gate_evidence_at_tree_matching(
                            name,
                            branch_head_tree,
                            &resolve_tree,
                            matches_head,
                        )
                        .map(|entry| BranchHeadEvidence {
                            tree: branch_head_tree.to_string(),
                            revision: entry.revision.clone(),
                            event_id: entry.event_id.clone(),
                            result: verification_result_label(Some(entry.result)),
                            green: true,
                        })
                });
        gate_statuses.push(GateStatus {
            batch_acceptance_missing: evidence.is_some_and(|entry| {
                !crate::gate_concurrency::accepted_here(
                    gate,
                    entry.timing.concurrent_batch.as_ref(),
                )
            }),
            base_pass: evidence.and_then(|entry| entry.base_pass.clone()),
            budget,
            execution_host: evidence.map(|e| e.hostname.clone()),
            name: name.clone(),
            duration_ms: evidence.and_then(|e| e.duration_ms),
            timing: evidence.map(|e| e.timing.clone()).unwrap_or_default(),
            command: gate.command.clone(),
            declared_by: gate.declared_by.clone(),
            evaluated_tree: evaluated_tree.clone(),
            branch_head_evidence,
            inherited_from: evidence
                .map(|e| {
                    if e.bypass.is_some() {
                        e.recorded_revision.clone()
                    } else {
                        e.revision.clone()
                    }
                })
                .filter(|revision| Some(revision.as_str()) != current_head.as_deref()),
            result: verification_result_label(result),
            // Evidence produced on a dirty tree describes something no
            // checkout of this revision reproduces, and evidence whose
            // tree moved mid-run describes no single tree at all. Both
            // are displayed and neither counts as green — throwing them
            // away would push loops toward not recording at all, which is
            // worse than recording them honestly.
            // Evidence is green for the command it ran, not for the
            // gate's name. A declaration edited after the run describes a
            // different check, and counting the old pass would let a gate
            // nobody has run authorize a merge.
            // The whole declaration, not just the command: a run under a
            // laxer timeout is not evidence for a stricter one, and a run
            // whose declared timeout is unknown cannot be shown to satisfy
            // a declaration that has one.
            green_at_head: evidence.is_some_and(|e| {
                e.green_at_head(state.eligible_dirty_tree_waiver())
                    && matches_declaration(e, gate)
                    && environment_applies
                    && budget_ok
            }),
            bypass: evidence.and_then(|e| e.bypass.clone()),
            declaration_changed: evidence.is_some_and(|e| {
                e.green_at_head(state.eligible_dirty_tree_waiver()) && !matches_declaration(e, gate)
            }),
            attested: evidence.is_some_and(|e| e.attested),
            tested_tree: evidence.and_then(|e| e.tested_tree.clone()),
            worktree_dirty: evidence.and_then(|e| e.worktree_dirty),
            worktree_dirty_tracked: evidence.and_then(|e| e.worktree_dirty_tracked),
            worktree_dirty_untracked: evidence.and_then(|e| e.worktree_dirty_untracked),
            tree_moved: evidence.is_some_and(|e| e.tree_moved),
            evidence_event_id: evidence.map(|e| e.event_id.clone()),
            revision: evidence.map(|e| e.revision.clone()),
            hostname: evidence.map(|e| e.hostname.clone()),
            runner: evidence.and_then(|e| e.runner.clone()),
            environment,
            output_tail: evidence
                .filter(|e| {
                    matches!(
                        e.result,
                        crate::model::VerifyResult::Fail | crate::model::VerifyResult::NotAdmitted
                    )
                })
                .and_then(|e| e.output_tail.clone()),
            output_artifact: evidence.and_then(|e| e.output_artifact.clone()),
            timed_out: evidence
                .is_some_and(|e| e.result == crate::model::VerifyResult::Fail && e.timed_out),
            discrimination: counted_pass.map(|_| match discriminating {
                Some(_) => Discrimination::Discriminating,
                None => Discrimination::Undiscriminated,
            }),
            falsification: discriminating.and_then(|e| e.falsification.clone()),
            discrimination_event_id: discriminating
                .map(|e| e.event_id.clone())
                .filter(|id| Some(id.as_str()) != counted_pass.map(|e| e.event_id.as_str())),
            falsification_inferred: counted_pass.and_then(|e| e.falsification_inferred.clone()),
        });
    }
    let probe_statuses = latest_patchset
        .as_ref()
        .and_then(|patchset| {
            let brief_ref = patchset.brief_ref.as_ref()?;
            let brief_version = patchset.brief_version?;
            let brief = state
                .briefs
                .iter()
                .find(|brief| brief.event_id == brief_ref.event_id)?;
            let baseline_revision = brief.base_revision.as_deref().unwrap_or("");
            let patchset_head_tree = if current_head.as_deref() == Some(patchset.head.as_str()) {
                head_tree.clone()
            } else {
                cwd.and_then(|cwd| gitio::commit_tree(cwd, &patchset.head).ok())
            };
            let dirty_waiver = state.eligible_dirty_tree_waiver();
            Some(
                brief
                    .acceptance_probes
                    .iter()
                    .map(|probe| {
                        let evidence = |phase, revision: &str| {
                            state.verifications.iter().rev().find(|entry| {
                                entry.revision == revision
                                    && entry.probe.as_ref().is_some_and(|evidence| {
                                        evidence.brief_event_id == brief.event_id
                                            && evidence.name == probe.name
                                            && evidence.phase == phase
                                    })
                            })
                        };
                        let baseline = evidence(ProbePhase::Baseline, baseline_revision);
                        let final_evidence = evidence(ProbePhase::Final, &patchset.head);
                        let undischargeable = !probe_base_dischargeable(
                            brief.base_revision.as_deref(),
                            &patchset.head,
                        );
                        let bounds = gates.effective_probe_bounds(probe);
                        let baseline_budget = baseline.and_then(|entry| {
                            bounds.budget_ms.map(|_| {
                                crate::gate_budget::judge(
                                    bounds.budget_ms,
                                    &bounds.budget_sources,
                                    None,
                                    &entry.timing,
                                )
                            })
                        });
                        let final_budget = final_evidence.and_then(|entry| {
                            bounds.budget_ms.map(|_| {
                                crate::gate_budget::judge(
                                    bounds.budget_ms,
                                    &bounds.budget_sources,
                                    None,
                                    &entry.timing,
                                )
                            })
                        });
                        let baseline_budget_ok =
                            baseline_budget.as_ref().is_none_or(|b| b.accepted());
                        let final_budget_ok = final_budget.as_ref().is_none_or(|b| b.accepted());
                        let baseline_timeout_failure = baseline.and_then(|entry| {
                            probe_timeout_failure(
                                entry.timed_out,
                                entry.timing.run_ms,
                                bounds.timeout_seconds,
                            )
                        });
                        let final_timeout_failure = final_evidence.and_then(|entry| {
                            probe_timeout_failure(
                                entry.timed_out,
                                entry.timing.run_ms,
                                bounds.timeout_seconds,
                            )
                        });
                        let baseline_overlaid_paths = baseline
                            .and_then(|entry| entry.probe.as_ref())
                            .map(|p| p.overlaid_paths.clone())
                            .unwrap_or_default();
                        let baseline_inconclusive_reason = baseline.and_then(|entry| {
                            entry
                                .probe
                                .as_ref()
                                .and_then(|p| p.inconclusive_reason.clone())
                        });
                        let baseline_result = if baseline_inconclusive_reason.is_some() {
                            "inconclusive".to_string()
                        } else {
                            verification_result_label(baseline.map(|entry| entry.result))
                        };
                        ProbeStatus {
                            name: probe.name.clone(),
                            command: probe.command.clone(),
                            brief_version,
                            baseline_revision: baseline_revision.to_owned(),
                            baseline_result,
                            baseline_attested: baseline.is_some_and(|entry| entry.attested),
                            final_revision: patchset.head.clone(),
                            final_result: verification_result_label(
                                final_evidence.map(|entry| entry.result),
                            ),
                            final_attested: final_evidence.is_some_and(|entry| entry.attested),
                            // Fail and Pass recorded at one revision is
                            // contradictory evidence, not a discharged probe,
                            // so an undischargeable probe is never green.
                            discriminating_at_head: !undischargeable
                                && baseline.is_some_and(|entry| entry.result == VerifyResult::Fail)
                                && baseline_inconclusive_reason.is_none()
                                && baseline_timeout_failure.is_none()
                                && baseline_budget_ok
                                && final_evidence.is_some_and(|entry| {
                                    final_probe_clean_at_head(
                                        entry,
                                        patchset_head_tree.as_deref(),
                                        dirty_waiver,
                                    )
                                })
                                && final_timeout_failure.is_none()
                                && final_budget_ok,
                            undischargeable,
                            budget_ms: bounds.budget_ms,
                            budget_sources: bounds.budget_sources,
                            timeout_seconds: bounds.timeout_seconds,
                            baseline_run_ms: baseline.and_then(|entry| entry.timing.run_ms),
                            baseline_budget,
                            final_run_ms: final_evidence.and_then(|entry| entry.timing.run_ms),
                            final_budget,
                            items: probe.items.clone(),
                            overlay_paths: probe.overlay_paths.clone(),
                            baseline_overlaid_paths,
                            baseline_inconclusive_reason,
                            declared_budget_ms: probe.budget_ms,
                            declared_timeout_seconds: probe.timeout_seconds,
                            baseline_timeout_failure,
                            final_timeout_failure,
                        }
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .unwrap_or_default();

    let siblings = if state.is_closed() {
        None
    } else {
        siblings_status_for_change(cwd, state, latest_patchset.as_ref())
    };
    if let Some(siblings_status) = &siblings {
        if !siblings_status.enforces_missing_changed()
            && !siblings_status.missing_changed.is_empty()
        {
            advisories.push(Advisory {
                code: "siblings-unchanged",
                detail: format!(
                    "declared `changed` sibling path(s) not touched in the patchset's own diff: {}",
                    siblings_status.missing_changed.join(", ")
                ),
            });
        }
        if !siblings_status.enforces_excluded() && !siblings_status.excluded_touched.is_empty() {
            let items = siblings_status
                .excluded_touched
                .iter()
                .map(crate::siblings::ExcludedTouched::format_detail)
                .collect::<Vec<_>>()
                .join(", ");
            advisories.push(Advisory {
                code: "excluded-scope-touched",
                detail: format!(
                    "touched path(s) declared `unaffected` or `deferred` in the brief's `siblings` block: {items}"
                ),
            });
        }
        if !siblings_status.undeclared_scope.is_empty() {
            advisories.push(Advisory {
                code: "undeclared-scope",
                detail: format!(
                    "touched path(s) not covered by any entry in the brief's `siblings` block: {}",
                    siblings_status.undeclared_scope.join(", ")
                ),
            });
        }
        if !siblings_status.conflicts.is_empty() {
            advisories.push(Advisory {
                code: "siblings-conflict",
                detail: format!(
                    "recorded brief's `siblings` block declares conflicting directives for the same path (resolved as `changed`): {}",
                    siblings_status.conflicts.join(", ")
                ),
            });
        }
    }
    let siblings_unchanged = siblings.as_ref().is_some_and(SiblingsStatus::blocks);
    let siblings_excluded = siblings
        .as_ref()
        .is_some_and(SiblingsStatus::blocks_excluded);

    let footprint_lookup = if allow_git_footprint_fallback {
        match cwd {
            Some(cwd) => crate::scope_drift::FootprintLookup::RecordedOrGit(cwd),
            None => crate::scope_drift::FootprintLookup::RecordedOnly,
        }
    } else {
        crate::scope_drift::FootprintLookup::RecordedOnly
    };
    let scope_drift = crate::scope_drift::derive(state, policy, footprint_lookup);
    let scope_growth_tripped = !state.is_closed()
        && scope_drift
            .as_ref()
            .is_some_and(crate::scope_drift::ScopeDrift::routing_growth_tripped);
    if !state.is_closed() {
        if let Some(drift) = &scope_drift {
            if !drift.advisory_triggers.is_empty() {
                advisories.push(Advisory {
                    code: "scope-growth",
                    detail: drift.advisory_triggers.join("; "),
                });
            }
        }
        for gate in &gate_statuses {
            if gate.green_at_head
                && gate.budget.verdict == crate::gate_budget::BudgetVerdict::AdvisoryOverrun
            {
                if let Some(line) = crate::gate_budget::acceptance_line(&gate.budget) {
                    let prefix = if gate.budget.reaches_double_target() {
                        " (>=2x target)"
                    } else {
                        ""
                    };
                    advisories.push(Advisory {
                        code: "gate-advisory-overrun",
                        detail: format!("gate {}{prefix}: {line}", gate.name),
                    });
                }
            }
        }
    }

    let (unproved_items, proof_check_error) = if state.is_closed() {
        (Vec::new(), None)
    } else {
        unproved_items_for_change(cwd, &state.change_id, &probe_statuses)
    };

    let budget_errors = gates.budget_errors();
    let gate_declaration_errors = gates.declaration_errors();
    let blockers = blockers::derive(&BlockerFacts {
        invalid_gate_budget: !budget_errors.is_empty() || !gate_declaration_errors.is_empty(),
        mode_refused: false,
        closed: state.is_closed(),
        branch_missing: current_head.is_none(),
        // A closed change is judged by nothing further, so a target deleted
        // after the fact is not something it still owes.
        target_unreadable: target_unreadable && !state.is_closed(),
        // A fork's branch is where work stays unintegrated on purpose, whoever
        // asks and from wherever they ask it. The refusal reads the change, so
        // standing in the fork's worktree is neither required nor enough.
        on_fork: fork.is_some(),
        iterating: state.iterating,
        blocked_by_changes: dependency_status.blocked,
        landing_pending: state.pending_landing.is_some() && !state.is_closed(),
        lands_with: false,
        reserved_identity: reserved.is_some(),
        needs_rebase,
        merged_tree_evaluated: evaluated_tree.is_some(),
        gates: gate_statuses
            .iter()
            .map(|gate| GateFact {
                green_at_head: gate.green_at_head,
                // A gate that was not admitted ran nothing, so it evaluated
                // nothing either.
                evidence_recorded: gate.evidence_event_id.is_some()
                    && gate.result != VerifyResult::NotAdmitted.as_str(),
            })
            .collect(),
        open_blocking_findings: !open_blocking.is_empty(),
        approval_valid,
        waiver_satisfies_approval: waiver_satisfies_approval || round_satisfies_review,
        probes_discriminating: probe_statuses
            .iter()
            .map(|probe| probe.discriminating_at_head)
            .collect(),
        siblings_unchanged,
        siblings_excluded,
        unproved_items: !unproved_items.is_empty() || proof_check_error.is_some(),
        hold_active: !state.holds.is_empty(),
    });

    let gate_summary = gate_statuses
        .iter()
        .map(|gate| (gate.name.clone(), gate.result.clone()))
        .collect();
    let open_findings = findings
        .iter()
        .filter(|finding| finding.unresolved())
        .count();
    let blocker_summary = BlockerSummary {
        open_findings,
        blocking_findings: open_blocking.len(),
        gate_status: gate_summary,
        hold: HoldSummary {
            active: !state.holds.is_empty(),
            reasons: hold_entries(state),
        },
        approval_reason: approval_rejection_reason.clone(),
    };

    // One approval-satisfied value for every consumer: the existing
    // valid-approval or in-force-waiver predicates, combined exactly as the
    // blocker derivation combines them. A verdict the head cannot use — a
    // changes-requested or comment-only verdict on this patchset — blocks
    // the waiver, and no Approved verdict is fabricated to align displays:
    // a missing verdict remains missing.
    let approval_satisfied = approval_valid || waiver_satisfies_approval || round_satisfies_review;
    // Routing never settles a refusal. The round limit takes precedence
    // when both guards apply, including while a finding is still open.
    let review_triage = if at_review_round_limit {
        Some("triage_round_limit")
    } else if scope_growth_tripped {
        Some("triage_scope_growth")
    } else {
        None
    };
    let refusing_verdict = verdict
        .as_ref()
        .filter(|_| local_verdict_refuses_this_head && !round_satisfies_review)
        .map(|entry| entry.verdict);

    let triage_findings = !state.iterating
        && (scope_growth_tripped || refusing_verdict == Some(Verdict::ChangesRequested));

    let next_action =
        if state.is_closed() {
            "none:closed".into()
        } else if let Some(attempt) = &state.pending_landing {
            format!("recover_landing:{attempt}")
        } else if current_head.is_none() {
            "restore_branch".into()
        } else if target_unreadable {
            format!("restore_target:{}", state.target_branch)
        } else if let Some(fork_slug) = fork.as_ref().filter(|_| proof_check_error.is_none()) {
            format!("promote_fork:{fork_slug}")
        } else if dependency_status
            .blockers_ready
            .iter()
            .any(|dependency| dependency.status == "wedged")
        {
            "repair_blockers:metadata".into()
        } else if dependency_status.blocked {
            "wait_for:blockers".into()
        } else if let Some(reserved) = &reserved {
            format!("reauthor:{}", reserved.commit)
        } else if needs_rebase {
            "rebase".into()
        } else if !head_matches || !approved_head_matches {
            "snapshot".into()
        } else if !open_blocking.is_empty() {
            review_triage
                .filter(|_| triage_findings)
                .unwrap_or("resolve_findings")
                .into()
        } else if let Some(hold) = state.holds.values().next() {
            format!("release_hold:{}", hold.hold_event_id)
        } else if !budget_errors.is_empty() {
            "repair_gate_budgets".into()
        } else if !gate_declaration_errors.is_empty() {
            "repair_gate_declarations".into()
        } else if let Some(gate) = gate_statuses.iter().find(|gate| !gate.green_at_head) {
            // A gate read at a merged tree is not repaired by running it at the
            // head: that records evidence for content the merge discards. The
            // merge is what has to be evaluated, and re-evaluated once the work
            // that makes it pass lands.
            if evaluated_tree.is_some() {
                format!("verify_against:{}", state.target_branch)
            } else {
                gate.clearing_action(worktree_dirty)
            }
        } else if let Some(probe) = probe_statuses
            .iter()
            .find(|probe| !probe.discriminating_at_head)
        {
            format!("run_probe:{}", probe.name)
        } else if siblings
            .as_ref()
            .is_some_and(|siblings| siblings.enforces_missing_changed() && siblings.error.is_some())
        {
            "repair_siblings".into()
        } else if let Some(path) = siblings
            .as_ref()
            .filter(|siblings| siblings.enforces_missing_changed())
            .and_then(|siblings| siblings.missing_changed.first())
        {
            format!("touch_sibling:{path}")
        } else if siblings
            .as_ref()
            .is_some_and(|siblings| siblings.enforces_excluded() && siblings.error.is_some())
        {
            "repair_siblings".into()
        } else if let Some(entry) = siblings
            .as_ref()
            .filter(|siblings| siblings.enforces_excluded())
            .and_then(|siblings| siblings.excluded_touched.first())
        {
            format!("revert_excluded_sibling:{}", entry.path())
        } else if proof_check_error.is_some() {
            "repair_journal".into()
        } else if let Some(item) = unproved_items.first() {
            format!("prove_item:{}:{}", item.topic, item.item)
        } else if state.iterating {
            // An iterating change owes declared debt rather than a verdict,
            // so it never reaches `request_review`. It reaches this arm only once
            // findings, holds, gates and probes are clear, because those are real
            // work whether or not integration is the goal.
            if state.debt.is_none() && state.latest_patchset().is_some() {
                "declare_debt".into()
            } else {
                "iterating:clear".into()
            }
        } else if external_refuses_this_head {
            match current_external_verdict {
                Some(crate::model::ExternalVerdict::ChangesRequested) => {
                    "external_changes_requested".into()
                }
                Some(crate::model::ExternalVerdict::Rejected) => "external_rejected".into(),
                _ => unreachable!("only non-approving external verdicts refuse this head"),
            }
        } else if let Some(refusal) = refusing_verdict {
            // Debt cannot route around a reviewer who declined this patchset.
            match refusal {
                Verdict::ChangesRequested => review_triage.unwrap_or("changes-requested").into(),
                Verdict::CommentOnly => "comment-only".into(),
                Verdict::Approved => unreachable!("approved verdict cannot refuse this head"),
            }
        } else if let Some(reason) = approval_rejection_reason
            .as_ref()
            .filter(|_| !round_satisfies_review)
        {
            // A rejection the waiver does not cover is a real refusal, not a
            // routing question; it keeps the policy's own reason as the action.
            reason.clone()
        } else if state.ready_to_send.as_ref().is_some_and(|ready| {
            head_matches && current_head.as_deref() == Some(ready.head.as_str())
        }) {
            // Everything a merge would need held at this head, and the merge is
            // the receiver's. What is left is sending it and recording the answer.
            "await_receiver".into()
        } else if approval_satisfied {
            // The waiver is already in force and everything above is clear, so
            // steering the caller back into a review queue would contradict the
            // readiness this same report computes. The debt record and the
            // approval_waived_by_debt flag still say what authorized this.
            "integrate".into()
        } else if let Some(action) = review_triage {
            action.into()
        } else if danger.requires_independent_review(policy) {
            // Policy requires an independent verdict; debt is not an option the
            // lead may take from guidance alone, and unknown danger stays
            // dangerous.
            "request_review".into()
        } else {
            // Ordinary scope with no valid approval: the lead may declare debt
            // with the specific coverage and deferral, or request review. The
            // choice is the caller's; reading this list writes nothing.
            "declare_debt".into()
        };
    // The options list beside the action: an empty list says the action is
    // the only correct one, which is most states. A required-review case
    // names review alone; a satisfied approval, an iterating change, a
    // refusal the waiver does not cover, or any higher-priority work names
    // nothing at all.
    let higher_priority_work = state.is_closed()
        || current_head.is_none()
        || fork.is_some()
        || dependency_status.blocked
        || reserved.is_some()
        || needs_rebase
        || !head_matches
        || !approved_head_matches
        || !open_blocking.is_empty()
        || !state.holds.is_empty()
        || !budget_errors.is_empty()
        || !gate_declaration_errors.is_empty()
        || gate_statuses.iter().any(|gate| !gate.green_at_head)
        || probe_statuses
            .iter()
            .any(|probe| !probe.discriminating_at_head)
        || siblings_unchanged
        || siblings_excluded
        || !unproved_items.is_empty()
        || proof_check_error.is_some();
    let review_options: Vec<&'static str> = if higher_priority_work
        || state.iterating
        || approval_satisfied
        || review_triage.is_some()
        || local_verdict_refuses_this_head
        || external_refuses_this_head
        || approval_rejection_reason.is_some()
    {
        Vec::new()
    } else if danger.requires_independent_review(policy) {
        vec!["request_review"]
    } else {
        vec!["declare_debt", "request_review"]
    };

    let forge = crate::forge::build_status(
        &state.forge,
        &state.profile,
        latest_patchset
            .as_ref()
            .map(|patchset| patchset.approved_head.as_str()),
        !state.holds.is_empty(),
    );

    let readiness = Readiness::new(blockers);
    let ready_reason = if readiness.ready() {
        // Ready with no declared gate is not a gate that passed.
        if gate_statuses.is_empty() {
            format!("no gates declared for profile {}", state.profile)
        } else {
            "all integration gates pass".into()
        }
    } else {
        readiness
            .blockers
            .iter()
            .map(|blocker| blocker.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let carried_verdict = replayed_approval
        .as_ref()
        .zip(verdict.as_ref())
        .filter(|(_, verdict)| verdict.valid_for_current_head)
        .map(|(_, verdict)| verdict.event_id.clone());
    let mut report = StatusReport {
        operator_corrections: Vec::new(),
        review_guards: None,
        review_rounds,
        routing_review_rounds,
        review_rounds_completed,
        final_round_max_lines,
        reviewed_with_findings,
        replayed_approval,
        review_context: state.review_context.clone(),
        obsolete_provisional_ancestry: Vec::new(),
        provisional_prerequisites: Vec::new(),
        provisional_staging_destination: None,
        replay_snapshot_required: false,
        reserved_identity: reserved.map(|reserved| reserved.to_string()),
        integration_mode: crate::integration::Mode::Authoritative,
        integration_mode_refusal: None,
        provisional_integrations: crate::provisional::project_obligations_at(state, now),
        unfinished_provisional_integrations: Vec::new(),
        recorded_verdict_tips: state
            .verdict_tips()
            .iter()
            .map(|verdict| verdict.event_id.clone())
            .collect(),
        eligible_verdict_tips: eligible_verdict_tips
            .iter()
            .map(|verdict| verdict.event_id.clone())
            .collect(),
        verdict_assessments: verdict_assessments(
            state,
            current_head.as_deref(),
            policy,
            &danger,
            &implementers,
            carried_verdict.as_deref(),
        ),
        schema: STATUS_SCHEMA,
        change_id: state.change_id.clone(),
        slug: state.slug.clone(),
        title: state.title.clone(),
        profile: state.profile.clone(),
        iterating: state.iterating,
        state: if state.is_closed() {
            "closed".into()
        } else {
            "open".into()
        },
        target_branch: state.target_branch.clone(),
        branch: state.branch.clone(),
        base: state.base.clone(),
        fork,
        worktree: state.worktree.clone(),
        checkout_host: state.checkout_host.clone(),
        slot: state.slot.clone(),
        opened_by: state.opened_by.clone(),
        opened_harness: state.opened_harness.clone(),
        from_fork: state.from_fork.clone(),
        tags: state.tags.clone(),
        blocked_by: state.blocked_by.clone(),
        assigned_to: state.assigned_to.clone(),
        priority: state.priority,
        messages: state.messages.iter().map(MessageStatus::from).collect(),
        blocks,
        blocker_status: dependency_status,
        lands_with: None,
        pending_landing: state.pending_landing.clone(),
        claim: claim_status_at(state, now, provenance_mode),
        current_head,
        observed_target_head: None,
        needs_rebase,
        head_tree,
        merged_tree,
        latest_patchset,
        review_subject,
        brief: state.latest_brief().map(|brief| BriefStatus {
            version: state.briefs.len(),
            title: brief.title.clone(),
            base_revision: brief.base_revision.clone(),
            base_drift,
            acceptance_probes: brief.acceptance_probes.clone(),
            plan_ref: brief.plan_ref.clone(),
            plan_slice: brief.plan_slice.clone(),
            plan_source: brief.plan_source.clone(),
            scaffold: brief.scaffold.clone(),
            required_sections: brief.required_sections.clone(),
            siblings_mode: brief.siblings_mode,
            siblings: brief.siblings.clone(),
            recorded_at: brief.ts,
        }),
        head_matches_latest_patchset: head_matches,
        comparison_patchset,
        head_matches_comparison_patchset,
        worktree_dirty,
        verdict,
        external_verdicts,
        has_valid_approval: approval_valid,
        review_map,
        advisories,
        findings,
        open_blocking_findings: open_blocking,
        holds: hold_entries(state),
        gates: gate_statuses,
        policy_sources: policy.sources.as_map(),
        budget_raises: gates.raises.clone(),
        budget_suspensions: gates.budget_suspensions.clone(),
        budget_errors,
        gate_declaration_errors,
        budget_rules: gates.budget.clone(),
        declaration_notes: Vec::new(),
        probes: probe_statuses,
        siblings,
        scope_drift,
        unproved_items,
        proof_check_error,
        blocker_summary,
        approval_rejection_reason,
        verdict_contested,
        approval_waived_by_debt,
        next_action,
        review_options,
        kept: state.kept.clone(),
        danger,
        ready_reason,
        readiness,
        closure: state.closure.clone(),
        ready_to_send: state.ready_to_send.clone(),
        debt_outstanding: state.debt_outstanding(),
        debt_standing: state.debt_standing(),
        provisional_approval_outstanding: state.provisional_approval_outstanding(),
        debt: state.debt.clone(),
        dirty_tree_waiver: dirty_tree_waiver_in_force,
        audit_verdicts: state.audit_verdicts.clone(),
        post_integration_verifications: state.post_integration_verifications.clone(),
        forge,
        forge_view: None,
        t3_delegates: None,
        provenance_check_enabled,
    };
    report.review_guards = crate::review_guards::derive(state, &report, policy, target_unreadable);
    Ok(report)
}
