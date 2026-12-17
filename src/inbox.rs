use crate::model::{DebtCoverage, DebtImportance, DebtMissing, DebtProduction, Severity, Verdict};
use crate::state::{ChangeState, ClaimIdentity, DebtImportanceSource};
use crate::status::{ClaimStatus, StatusReport};
use serde::Serialize;
use std::collections::BTreeMap;

pub const INBOX_SCHEMA: &str = "arc-inbox/11";

/// A local branch no open change and no active fork own. The branch is where
/// work gets lost: nothing in the ledger or the journal names it, so every
/// queue reports empty while it holds commits.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnownedBranch {
    pub name: String,
    /// Days since the branch tip was committed. Absent when Git records no
    /// date for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_days: Option<u64>,
    /// Commits the branch carries alone, relative to the integration target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    /// Commits the target carries alone, relative to the branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<usize>,
    /// The worktree that holds the branch, when one does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The command that gives the branch an owner: `begin --adopt`, or `git
    /// branch -d` for a merged cleanup candidate.
    pub action: String,
}

/// A registered worktree no open change and no active fork own. Its dirt is
/// reported by count so a long-lived checkout cannot hide behind a size
/// figure alone.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnownedWorktree {
    pub path: String,
    /// The branch checked out there, when it is not detached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Modified tracked files. Absent when the check could not run, which is
    /// not the same as a clean worktree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty_files: Option<usize>,
    /// Untracked files. Absent when the check could not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untracked_files: Option<usize>,
    /// The command that gives the worktree an owner, when one fits.
    pub action: String,
}

/// Branches and worktrees no open change and no active fork own, in the three
/// states a session acts on differently: unmerged work worth keeping, merged
/// refs worth deleting, and checkouts worth either.
#[derive(Debug, Default)]
pub struct Unowned {
    pub branches: Vec<UnownedBranch>,
    pub merged_branches: Vec<UnownedBranch>,
    pub worktrees: Vec<UnownedWorktree>,
}

/// One finding a delegated round deferred and no later round has collected.
///
/// A deferral that is not in the answer to "what is waiting" is a deferral
/// nobody will honor, which is the whole failure recording one is meant to
/// prevent. The row names the run that deferred it, so the next session can
/// read the decision rather than rediscover the finding.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DeferredRow {
    pub id: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    pub why: String,
    /// The subject it is open on, as `run list` heads its group.
    pub subject: String,
    /// The round that deferred it, absent on a run that named no subject.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round: Option<usize>,
    pub dispatch_event_id: String,
    pub age_seconds: u64,
}

/// A review finding with an outstanding handoff to a named owner.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FindingDeferralRow {
    pub change: String,
    pub finding: String,
    pub summary: String,
    pub disposition: String,
    pub deferral: crate::model::FindingDeferral,
}

/// The journal's actionable backlog, carried beside the ledger buckets.
///
/// An inbox reporting only ledger state answers "what is in flight" and
/// silently implies nothing else is waiting, when the queue a session should
/// actually pull from may live entirely in the journal. The rollup names the
/// tiers and previews the primary one; `arc journal open` renders it in full.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct JournalBacklog {
    pub dir: String,
    pub open: usize,
    pub later: usize,
    #[serde(rename = "feature-requests")]
    pub feature_requests: usize,
    /// Newest primary-tier items, as `(file, kind, heading)`.
    pub preview: Vec<JournalBacklogRow>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct JournalBacklogRow {
    pub file: String,
    pub kind: String,
    pub heading: String,
}

/// One change's line within an inbox bucket.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InboxRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_guards: Option<crate::review_guards::Report>,
    pub change_id: String,
    pub title: String,
    pub priority: i32,
    /// Who should act next on this change while it sits in this bucket.
    pub next_actor: String,
    /// The allowed guidance actions for this change, carried when the bucket
    /// routes to the lead with more than one legitimate next step. Guidance,
    /// not an authorization: acting on it is still the caller's own command.
    /// Additive in arc-inbox/9.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_options: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<String>,
    /// The active claim owner when this is a claim-backed row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<ClaimIdentity>,
    /// The active claim stage when this is a claim-backed row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// Seconds elapsed in the active claim stage when this is a claim-backed row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    /// Every active hold when this is a held row. A row that cannot name the
    /// hold cannot be acted on: releasing one names the event that set it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<crate::status::HoldEntry>,
    /// The same obligation as status reports, only on debt-owed rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt: Option<Box<crate::state::Debt>>,
    /// What kind of deficit a debt row records. Absent on every other bucket,
    /// and on an obligation declared before kinds were kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_missing: Option<DebtMissing>,
    /// What review the shipped work did have, on a debt row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_coverage: Option<Vec<DebtCoverage>>,
    /// Who planned and who implemented the work, on a debt row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_production: Option<DebtProduction>,
    /// The read an `ineligible-review` debt row names, and why routing did
    /// not count it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_ineligible: Option<crate::state::DebtRead>,
    /// Effective triage importance rank on a debt row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_importance: Option<DebtImportance>,
    /// Where `debt_importance` came from (`declared`, `danger`, or `default`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_importance_source: Option<DebtImportanceSource>,
    /// When the debt was declared, kept for canonical queue ordering only.
    #[serde(skip)]
    pub debt_declared_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Why this change sits here, when the bucket cannot say so by name.
    /// Carried by `unclassified` rows, which exist precisely because no
    /// bucket name explains them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Derived marker (never persisted): true when the bound brief changed
    /// after an earlier eligible `changes-requested` verdict with diff
    /// expansion, or an opt-in `[policy]` scope-growth advisory threshold
    /// tripped. Derived solely from recorded patchset footprints and ledger
    /// events.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scope_expanded: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The `arc-inbox/8` rollup: a lead-facing queue derived entirely from
/// existing ledger + Git state. A change may appear in more than one bucket
/// when it is genuinely in more than one actionable state (e.g. blocked and
/// awaiting review); each bucket is computed independently.
#[derive(Debug, Clone, Serialize)]
pub struct Inbox {
    pub schema: &'static str,
    /// The `--assigned-to` filter applied, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<String>,
    #[serde(rename = "needs-review")]
    pub needs_review: Vec<InboxRow>,
    pub iterating: Vec<InboxRow>,
    #[serde(rename = "changes-requested")]
    pub changes_requested: Vec<InboxRow>,
    #[serde(rename = "ready-to-integrate")]
    pub ready_to_integrate: Vec<InboxRow>,
    pub blocked: Vec<InboxRow>,
    pub held: Vec<InboxRow>,
    #[serde(rename = "in-progress")]
    pub in_progress: Vec<InboxRow>,
    pub stalled: Vec<InboxRow>,
    /// Open changes with no recorded patchset yet (and not actively claimed or
    /// iterating): waiting on the implementer to commit and snapshot work,
    /// kept out of `needs-review` so base-only changes never read as review
    /// backlog.
    pub opened: Vec<InboxRow>,
    /// Changes owing a review nobody has recorded. The only bucket holding
    /// integrated changes: the obligation outlives the change, and a queue
    /// that dropped it at closure would lose exactly the work it exists to
    /// track.
    #[serde(rename = "debt-owed")]
    pub debt_owed: Vec<InboxRow>,
    /// The debt-owed count split by what each obligation says is missing, in
    /// severity order, and only for kinds present. One number over every
    /// obligation says how many exist and nothing about what any of them owes,
    /// which is the question a lead picking the next one is asking.
    #[serde(rename = "debt-owed-by-kind")]
    pub debt_owed_by_kind: Vec<DebtKindCount>,
    /// The debt-owed count split by effective importance rank, highest first,
    /// omitting ranks nothing owes.
    #[serde(rename = "debt-owed-by-importance")]
    pub debt_owed_by_importance: Vec<DebtImportanceCount>,
    /// Open changes no other bucket claimed. Every bucket is an independent
    /// predicate, so a state none of them anticipated lands nowhere and the
    /// queue reports empty while work waits. This bucket makes that failure
    /// loud instead of silent; a row here is a gap in the derivation, not a
    /// resting place, and carries `ready_reason` so it can be acted on.
    ///
    /// Always serialized, like every sibling bucket. A consumer told to
    /// null-check one key and not the other eight will forget, and the key it
    /// forgets is the one reporting that arc failed to classify open work.
    pub unclassified: Vec<InboxRow>,
    /// Findings delegated rounds deferred and no later round collected,
    /// newest first. Always serialized, like every bucket above.
    pub deferred: Vec<DeferredRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub finding_deferrals: Vec<FindingDeferralRow>,
    /// Local branches no open change and no active fork own and the target
    /// does not contain, newest first. Read from refs and `git worktree
    /// list`; no file content is read, because this runs on every catchup.
    #[serde(default)]
    pub unowned_branches: Vec<UnownedBranch>,
    /// Unowned branches the target already contains: cleanup candidates,
    /// listed apart from the unmerged work.
    #[serde(default)]
    pub merged_branches: Vec<UnownedBranch>,
    /// Registered worktrees no open change and no active fork own, with their
    /// dirty and untracked file counts.
    #[serde(default)]
    pub unowned_worktrees: Vec<UnownedWorktree>,
    /// Absent when the journal directory could not be resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<JournalBacklog>,
}

impl Inbox {
    pub fn new(assigned_to: Option<String>) -> Self {
        Inbox {
            schema: INBOX_SCHEMA,
            assigned_to,
            journal: None,
            needs_review: Vec::new(),
            iterating: Vec::new(),
            changes_requested: Vec::new(),
            ready_to_integrate: Vec::new(),
            blocked: Vec::new(),
            held: Vec::new(),
            in_progress: Vec::new(),
            stalled: Vec::new(),
            opened: Vec::new(),
            debt_owed: Vec::new(),
            debt_owed_by_kind: Vec::new(),
            debt_owed_by_importance: Vec::new(),
            unclassified: Vec::new(),
            deferred: Vec::new(),
            finding_deferrals: Vec::new(),
            unowned_branches: Vec::new(),
            merged_branches: Vec::new(),
            unowned_worktrees: Vec::new(),
        }
    }

    /// Record the branches and worktrees no owner names. Best-effort at the
    /// caller: an empty surface is a report, not an inference.
    pub fn absorb_unowned(&mut self, unowned: Unowned) {
        self.unowned_branches = unowned.branches;
        self.merged_branches = unowned.merged_branches;
        self.unowned_worktrees = unowned.worktrees;
    }

    /// Bucket names paired with their rows, in rendering order.
    pub fn sections(&self) -> [(&'static str, &Vec<InboxRow>); 11] {
        [
            ("needs-review", &self.needs_review),
            ("iterating", &self.iterating),
            ("changes-requested", &self.changes_requested),
            ("ready-to-integrate", &self.ready_to_integrate),
            ("blocked", &self.blocked),
            ("held", &self.held),
            ("in-progress", &self.in_progress),
            ("stalled", &self.stalled),
            ("opened", &self.opened),
            ("debt-owed", &self.debt_owed),
            ("unclassified", &self.unclassified),
        ]
    }

    /// Classify one open change into every bucket it qualifies for. The
    /// report carries the reused readiness/blocker/claim derivations so no
    /// policy is reimplemented here.
    pub fn absorb(&mut self, state: &ChangeState, report: &StatusReport) {
        let scope_expanded = report
            .scope_drift
            .as_ref()
            .is_some_and(|drift| drift.scope_expanded);
        let row = |next_actor: &str| InboxRow {
            change_id: state.change_id.clone(),
            title: state.title.clone(),
            priority: state.priority,
            next_actor: next_actor.to_string(),
            assigned_to: state.assigned_to.clone(),
            owner: None,
            stage: None,
            age_seconds: None,
            holds: Vec::new(),
            debt: None,
            debt_missing: None,
            debt_coverage: None,
            debt_production: None,
            debt_ineligible: None,
            debt_importance: None,
            debt_importance_source: None,
            debt_declared_at: None,
            reason: None,
            review_options: report.review_options.clone(),
            review_guards: report.review_guards.clone(),
            scope_expanded,
        };
        let claim_row = |claim: &ClaimStatus| {
            let next_actor = if claim.owner.harness.is_empty() {
                "implementer"
            } else {
                &claim.owner.harness
            };
            InboxRow {
                change_id: state.change_id.clone(),
                title: state.title.clone(),
                priority: state.priority,
                next_actor: next_actor.to_string(),
                assigned_to: state.assigned_to.clone(),
                owner: Some(claim.owner.clone()),
                stage: Some(claim.stage.clone()),
                age_seconds: Some(claim.age_seconds),
                holds: Vec::new(),
                debt: None,
                debt_missing: None,
                debt_coverage: None,
                debt_production: None,
                debt_ineligible: None,
                debt_importance: None,
                debt_importance_source: None,
                debt_declared_at: None,
                reason: None,
                review_options: Vec::new(),
                review_guards: report.review_guards.clone(),
                scope_expanded,
            }
        };

        let mut classified = false;
        if !report.holds.is_empty() {
            let mut held = row("lead");
            held.holds = report.holds.clone();
            self.held.push(held);
            classified = true;
        }
        if report.blocker_status.blocked {
            self.blocked.push(row("wait"));
            classified = true;
        }
        let active_claim = report.claim.as_ref().filter(|claim| claim.active);
        if let Some(claim) = active_claim {
            if claim.stale {
                self.stalled.push(claim_row(claim));
            } else {
                self.in_progress.push(claim_row(claim));
            }
            classified = true;
        }
        if state.iterating {
            self.iterating.push(row("implementer"));
            classified = true;
        } else {
            // A reviewer assignment exists to produce an approval. When the
            // report is already ready under an in-force waiver or a qualifying
            // final-round review, assigning a reviewer would route the same
            // change into two buckets — one asking for a review nobody needs
            // and one asking for the merge that is next. Pending debt
            // obligations stay visible through the status flags and the debt
            // row. At or past a declared `[review] rounds` limit, routing also
            // hands unresolved or disqualified work to the lead rather than
            // dispatching another automated review or repair loop.
            let ready_without_review = report.integrate_ready()
                && (report.approval_waived_by_debt || report.reviewed_with_findings.is_some());
            // A prerequisite can take priority in next_action without changing
            // who owns the subsequent review or repair decision.
            let triage_to_lead = report.at_review_round_limit()
                || (report.scope_growth_tripped() && !report.integrate_ready());
            if state.latest_patchset().is_none() {
                if active_claim.is_none() {
                    self.opened.push(row("implementer"));
                    classified = true;
                }
            } else if needs_review(state) && !ready_without_review {
                let actor = if triage_to_lead
                    || report.reviewed_with_findings.is_some()
                    || report.next_action == "declare_debt"
                {
                    // Debt declarations, round-limit decisions, and scope-growth
                    // trips belong to the lead, not an automated reviewer dispatch.
                    "lead"
                } else {
                    "reviewer"
                };
                self.needs_review.push(row(actor));
                classified = true;
            }
            if changes_requested(state) {
                let actor = if triage_to_lead {
                    "lead"
                } else {
                    "implementer"
                };
                self.changes_requested.push(row(actor));
                classified = true;
            }
            if report.integrate_ready() {
                self.ready_to_integrate.push(row("lead"));
                classified = true;
            }
        }
        if !classified {
            // Reaching here means every predicate above declined an open
            // change. Silence would report an empty queue while work waits,
            // so the change surfaces with the reason it is not ready.
            let mut row = row("lead");
            row.reason = Some(report.ready_reason.clone());
            self.unclassified.push(row);
        }
    }

    /// Order every queue bucket by descending scheduling priority.
    pub fn sort_by_priority(&mut self) {
        self.needs_review
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.iterating
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.changes_requested
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.ready_to_integrate
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.blocked
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.held.sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.in_progress
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.stalled
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.opened
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
        self.debt_owed.sort_by(|a, b| {
            debt_sort_key(
                a.debt_importance.unwrap_or(DebtImportance::Normal),
                a.debt_missing,
                a.debt_ineligible.as_ref(),
                a.debt_declared_at,
                &a.change_id,
            )
            .cmp(&debt_sort_key(
                b.debt_importance.unwrap_or(DebtImportance::Normal),
                b.debt_missing,
                b.debt_ineligible.as_ref(),
                b.debt_declared_at,
                &b.change_id,
            ))
        });
        self.unclassified
            .sort_by_key(|row| std::cmp::Reverse(row.priority));
    }

    /// Record a change that owes a review. Called for closed changes too, so
    /// it stands apart from `absorb`, which only sees open work.
    pub fn absorb_debt(&mut self, state: &ChangeState) {
        if !state.debt_outstanding() {
            return;
        }
        let debt = state.debt.as_ref();
        self.debt_owed.push(InboxRow {
            change_id: state.change_id.clone(),
            title: state.title.clone(),
            priority: state.priority,
            next_actor: "reviewer".to_string(),
            assigned_to: state.assigned_to.clone(),
            owner: None,
            stage: None,
            age_seconds: None,
            holds: Vec::new(),
            debt: debt.cloned().map(Box::new),
            debt_missing: debt.and_then(|debt| debt.missing),
            debt_coverage: debt.and_then(|debt| debt.coverage.clone()),
            debt_production: debt.and_then(|debt| debt.production.clone()),
            debt_ineligible: debt.and_then(|debt| debt.ineligible.clone()),
            debt_importance: debt.map(|debt| debt.importance.rank),
            debt_importance_source: debt.map(|debt| debt.importance.source),
            debt_declared_at: debt.map(|debt| debt.declared_at),
            reason: None,
            review_options: Vec::new(),
            review_guards: None,
            scope_expanded: false,
        });
        // Recomputed from the rows themselves rather than tallied alongside
        // them, so the split can never disagree with what it splits.
        self.debt_owed_by_kind =
            debt_kind_counts(self.debt_owed.iter().map(|row| row.debt_missing));
        self.debt_owed_by_importance = debt_importance_counts(
            self.debt_owed
                .iter()
                .map(|row| row.debt_importance.unwrap_or(DebtImportance::Normal)),
        );
    }
}

/// Canonical queue order for owed review debt, shared across `query --debt`,
/// `inbox`, `catchup`, `workspace backlog` and `workspace report`:
/// 1. effective importance (`critical` .. `low`),
/// 2. deficit kind (`nothing-read` .. `findings-deferred`),
/// 3. within `ineligible-review`, `below-floor` reads first,
/// 4. oldest declaration first (`declared_at` ascending),
/// 5. `change_id` ascending for deterministic ties.
pub fn debt_sort_key<'a>(
    importance: DebtImportance,
    missing: Option<DebtMissing>,
    ineligible: Option<&crate::state::DebtRead>,
    declared_at: Option<chrono::DateTime<chrono::Utc>>,
    change_id: &'a str,
) -> (DebtPriority, &'a str) {
    (
        DebtPriority::new(
            importance,
            missing,
            ineligible.is_some_and(crate::state::DebtRead::below_floor),
            declared_at,
        ),
        change_id,
    )
}

/// The part of the canonical debt order independent of change identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DebtPriority {
    importance: DebtImportance,
    missing: DebtMissing,
    within_floor: bool,
    declared_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl DebtPriority {
    pub fn new(
        importance: DebtImportance,
        missing: Option<DebtMissing>,
        below_floor: bool,
        declared_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        Self {
            importance,
            missing: missing.unwrap_or(DebtMissing::IndependentReview),
            within_floor: !below_floor,
            declared_at,
        }
    }
}

/// One effective importance rank and how many outstanding obligations carry it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DebtImportanceCount {
    pub importance: String,
    pub count: usize,
}

/// Obligations counted by effective importance, highest first, omitting ranks
/// nothing owes.
pub fn debt_importance_counts(
    ranks: impl IntoIterator<Item = DebtImportance>,
) -> Vec<DebtImportanceCount> {
    let mut counts: BTreeMap<DebtImportance, usize> = BTreeMap::new();
    for rank in ranks {
        *counts.entry(rank).or_default() += 1;
    }
    DebtImportance::ALL
        .iter()
        .filter_map(|rank| {
            counts.get(rank).map(|count| DebtImportanceCount {
                importance: rank.as_str().to_string(),
                count: *count,
            })
        })
        .collect()
}

impl DebtImportanceCount {
    /// A split rendered as `critical 1, high 2, normal 3`.
    pub fn render(counts: &[DebtImportanceCount]) -> String {
        counts
            .iter()
            .map(|entry| format!("{} {}", entry.importance, entry.count))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One kind of deficit and how many outstanding obligations carry it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DebtKindCount {
    pub kind: String,
    pub count: usize,
}

/// Obligations counted by kind, in severity order, omitting kinds nothing
/// owes. One without a recorded kind counts as the independent review an
/// obligation recorded before kinds existed means.
pub fn debt_kind_counts(
    kinds: impl IntoIterator<Item = Option<DebtMissing>>,
) -> Vec<DebtKindCount> {
    let mut counts: BTreeMap<DebtMissing, usize> = BTreeMap::new();
    for kind in kinds {
        *counts
            .entry(kind.unwrap_or(DebtMissing::IndependentReview))
            .or_default() += 1;
    }
    DebtMissing::ALL
        .iter()
        .filter_map(|missing| {
            counts.get(missing).map(|count| DebtKindCount {
                kind: missing.as_str().to_string(),
                count: *count,
            })
        })
        .collect()
}

impl DebtKindCount {
    /// A split rendered as `nothing-read 2, contributor-only 1`.
    pub fn render(counts: &[DebtKindCount]) -> String {
        counts
            .iter()
            .map(|entry| format!("{} {}", entry.kind, entry.count))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A new patchset has landed since the last verdict (or the change was never
/// reviewed): the reviewer — or the implementer, if nothing is snapshotted
/// yet — owns the next move.
pub fn needs_review(state: &ChangeState) -> bool {
    match state.latest_verdict() {
        None => true,
        Some(verdict) => state
            .latest_patchset()
            .is_some_and(|patchset| verdict.created_at < patchset.created_at),
    }
}

/// The latest verdict asked for changes and no newer patchset has answered it.
pub fn changes_requested(state: &ChangeState) -> bool {
    let Some(verdict) = state.latest_verdict() else {
        return false;
    };
    if verdict.verdict != Verdict::ChangesRequested {
        return false;
    }
    // No patchset newer than the verdict has superseded the request.
    state
        .latest_patchset()
        .is_none_or(|patchset| patchset.created_at <= verdict.created_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn debt_sort_key_orders_importance_then_kind_then_age_then_id() {
        let older = Some(Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap());
        let newer = Some(Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).unwrap());

        let mut rows = [
            (
                "low-nothing",
                DebtImportance::Low,
                Some(DebtMissing::NothingRead),
                older,
            ),
            (
                "normal-indep",
                DebtImportance::Normal,
                Some(DebtMissing::IndependentReview),
                older,
            ),
            (
                "normal-nothing-new",
                DebtImportance::Normal,
                Some(DebtMissing::NothingRead),
                newer,
            ),
            (
                "normal-nothing-old",
                DebtImportance::Normal,
                Some(DebtMissing::NothingRead),
                older,
            ),
            (
                "critical-indep",
                DebtImportance::Critical,
                Some(DebtMissing::IndependentReview),
                newer,
            ),
            (
                "high-findings",
                DebtImportance::High,
                Some(DebtMissing::FindingsDeferred),
                newer,
            ),
        ];
        rows.sort_by(|a, b| {
            debt_sort_key(a.1, a.2, None, a.3, a.0).cmp(&debt_sort_key(b.1, b.2, None, b.3, b.0))
        });
        let ids: Vec<&str> = rows.iter().map(|r| r.0).collect();
        assert_eq!(
            ids,
            vec![
                "critical-indep",
                "high-findings",
                "normal-nothing-old",
                "normal-nothing-new",
                "normal-indep",
                "low-nothing",
            ]
        );
    }

    #[test]
    fn debt_importance_counts_follow_queue_order_and_omit_zeros() {
        let counts = debt_importance_counts([
            DebtImportance::Low,
            DebtImportance::Critical,
            DebtImportance::Low,
            DebtImportance::High,
        ]);
        assert_eq!(
            counts,
            vec![
                DebtImportanceCount {
                    importance: "critical".into(),
                    count: 1,
                },
                DebtImportanceCount {
                    importance: "high".into(),
                    count: 1,
                },
                DebtImportanceCount {
                    importance: "low".into(),
                    count: 2,
                },
            ]
        );
        assert_eq!(
            DebtImportanceCount::render(&counts),
            "critical 1, high 1, low 2"
        );
    }
}
