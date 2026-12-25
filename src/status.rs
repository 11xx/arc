use crate::approval::{self, ApprovalFacts, ApprovalOutcome};
use crate::blockers::{self, BlockerFacts, GateFact};
use crate::declarations::Declarations;
use crate::gates::GatesFile;
use crate::gitio;
use crate::model::{
    Falsification, MessageSeverity, MessageType, ProbePhase, Verdict, VerifyResult,
};
use crate::policy::PolicyFile;
use crate::state::{self, ChangeState, ClaimIdentity, GitIdentity};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub use crate::blockers::Blocker;
pub use crate::siblings::SiblingsStatus;

mod advisories;
mod answers;
mod assembly;
mod evidence;
mod floor;
mod survival;
pub use advisories::*;
pub use answers::*;
pub use assembly::*;
pub use evidence::*;
pub use floor::*;
pub use survival::*;

pub const STATUS_SCHEMA: &str = "arc-status/27";
pub const BLOCKER_STATUS_SCHEMA: &str = "arc-blocker-status/1";

/// Open blocking finding IDs for `state` at `current_head`, combining
/// ledger disposition state with Git resolution-commit matching.
pub(crate) fn open_blocking_finding_ids(
    cwd: Option<&Path>,
    state: &ChangeState,
    current_head: Option<&str>,
) -> Vec<String> {
    let resolution_statuses = evaluate_finding_resolutions(cwd, state, current_head);
    state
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
        .collect()
}

/// Non-merge commits in the change's own `base..head` range paired with their
/// stable Git patch-ids.
fn change_range_patch_ids(
    cwd: &Path,
    state: &ChangeState,
    head: &str,
) -> Result<Vec<(String, String)>> {
    let ps_base = state
        .latest_patchset()
        .map(|p| p.base.as_str())
        .filter(|base| gitio::is_ancestor(cwd, base, head).unwrap_or(false));
    let target_mb = gitio::branch_head(cwd, &state.target_branch)
        .ok()
        .and_then(|target| gitio::merge_base(cwd, &target, head).ok());
    let state_base = gitio::is_ancestor(cwd, &state.base, head)
        .unwrap_or(false)
        .then_some(state.base.as_str());
    let range_base = match (ps_base, target_mb.as_deref()) {
        (Some(pb), Some(tmb)) if gitio::is_ancestor(cwd, pb, tmb).unwrap_or(false) => Some(tmb),
        (Some(pb), _) => Some(pb),
        (None, Some(tmb)) => Some(tmb),
        (None, None) => state_base,
    };
    let Some(base) = range_base else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    for commit in gitio::range_commits(cwd, base, head)? {
        if gitio::commit_parents(cwd, &commit)?.len() > 1 {
            continue;
        }
        if let Some(pid) = gitio::patch_id(cwd, &commit)? {
            entries.push((commit, pid));
        }
    }
    Ok(entries)
}

#[derive(Debug, Serialize)]
pub struct HoldSummary {
    pub active: bool,
    /// Every active hold, in event-ID order. Holds are independent, so a
    /// caller that acts on one has not cleared the others.
    pub reasons: Vec<HoldEntry>,
}

fn hold_entries(state: &ChangeState) -> Vec<HoldEntry> {
    state
        .holds
        .values()
        .map(|hold| HoldEntry {
            hold_event_id: hold.hold_event_id.clone(),
            reason: hold.reason.clone(),
            held_by: hold.held_by.clone(),
        })
        .collect()
}

/// One active hold, named by the event that set it so a release can lift
/// exactly that one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HoldEntry {
    pub hold_event_id: String,
    pub reason: String,
    pub held_by: String,
}

#[derive(Debug, Serialize)]
pub struct BlockerSummary {
    pub open_findings: usize,
    pub blocking_findings: usize,
    pub gate_status: BTreeMap<String, String>,
    pub hold: HoldSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaimStatus {
    pub claim_id: String,
    pub owner: ClaimIdentity,
    pub active: bool,
    pub expired: bool,
    pub stale: bool,
    pub ttl_seconds: u64,
    pub claimed_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub stage: String,
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<crate::model::BlockerRef>,
    pub stage_started_at: DateTime<Utc>,
    pub age_seconds: u64,
    pub budget_seconds: Option<u64>,
    pub stage_budgets: BTreeMap<crate::model::StageBudget, u64>,
    /// Why the claim this one displaced had its lease cut short, as the
    /// taker stated it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displaced_reason: Option<String>,
    pub snapshot_author: Option<GitIdentity>,
    pub snapshot_committer: Option<GitIdentity>,
    pub snapshot_claim_actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance_mismatch: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct MessageStatus {
    pub event_id: String,
    pub message_type: MessageType,
    pub severity: MessageSeverity,
    pub summary: String,
    pub detail: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub actor: String,
    pub harness: Option<String>,
    pub session: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl From<&crate::state::MessageEntry> for MessageStatus {
    fn from(message: &crate::state::MessageEntry) -> Self {
        Self {
            event_id: message.event_id.clone(),
            message_type: message.message_type,
            severity: message.severity,
            summary: message.summary.clone(),
            detail: message.detail.clone(),
            metadata: message.metadata.clone(),
            actor: message.actor.clone(),
            harness: message.harness.clone(),
            session: message.session.clone(),
            created_at: message.created_at,
        }
    }
}

/// One reviewer identity's coverage of the change.
///
/// "Somebody reviewed this change" and "somebody reviewed what is about to
/// ship" are different claims, and only the second one is worth anything at
/// integration time. A panel can run correctly for ten rounds and still let
/// the final corrections ship unseen, which is why coverage is measured
/// against the final patchset rather than against participation.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewerCoverage {
    /// The effective author of this reviewer's verdicts and findings.
    pub reviewer: String,
    /// The newest patchset this reviewer filed a verdict or finding against.
    pub last_patchset: String,
    pub verdicts: usize,
    pub findings: usize,
    /// This reviewer saw the patchset that is about to ship.
    pub covers_final: bool,
    /// This reviewer matches a contributor on the patchset it last saw, so its
    /// verdict carries no independence.
    pub is_author: bool,
    /// The contributor matched by this reviewer, when the review is
    /// non-independent for that patchset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_contributor: Option<String>,
    /// Whether the patchset used its compatibility attribution or an explicit
    /// contributor declaration.
    pub contributors_source: &'static str,
    /// The reviewer cannot be placed: arc invented its identity from git
    /// configuration, or it carries the snapshot actor's name with no
    /// `--on-behalf-of` recorded on either side. Reported as unknown rather
    /// than as independence or as self-review, either of which would claim
    /// more than the ledger holds. True whenever the covering verdict's
    /// identity was assumed, matching the guard that rejects such an approval.
    pub attribution_unknown: bool,
}

/// The versioned machine-readable contract agent harnesses program against.
/// Everything here is derivable from the ledger plus Git.
#[derive(Debug, Serialize)]
pub struct ReviewSubject {
    pub patchset_id: String,
    /// The identity that ran the snapshot command.
    pub invoker: String,
    /// Who the attribution policy treats the work as by: the represented
    /// subject when the snapshot was on behalf of one, else the invoker.
    pub effective_author: String,
    /// The effective contributor set the independence check compares: the
    /// explicitly declared set when the patchset carries one, else the
    /// single-element fallback of the effective author.
    pub contributors: Vec<String>,
    /// Where `contributors` came from: an explicitly recorded set, or the
    /// compatibility fallback. A synthesized fallback is not a declaration,
    /// and reporting it as one would let a lead mistake a guess for a claim.
    pub basis: &'static str,
}

/// Build the identity comparison for the patchset a report is reviewing.
/// Closed reports pass the shipped patchset here, while open reports pass the
/// current patchset; the comparison therefore follows the same subject the
/// gate and debt projection use.
pub(crate) fn review_subject_for_patchset(patchset: &state::Patchset) -> ReviewSubject {
    ReviewSubject {
        patchset_id: patchset.id.clone(),
        invoker: patchset.actor.clone(),
        effective_author: patchset.effective_author().to_string(),
        contributors: if patchset.contributors.is_empty() {
            vec![patchset.effective_author().to_string()]
        } else {
            patchset.contributors.clone()
        },
        basis: if patchset.contributors.is_empty() {
            "effective-author"
        } else {
            "explicit-contributors"
        },
    }
}

/// A change's blockers, highest precedence first. Readiness is their absence
/// and the `arc check` code is the first one's, so neither can be stated
/// apart from the list.
#[derive(Debug)]
pub struct Readiness {
    blockers: Vec<Blocker>,
}

impl Readiness {
    pub fn new(blockers: Vec<Blocker>) -> Self {
        Self { blockers }
    }

    pub fn ready(&self) -> bool {
        self.blockers.is_empty()
    }

    pub fn exit_code(&self) -> i32 {
        blockers::exit_code(&self.blockers)
    }
}

impl Serialize for Readiness {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut fields = serializer.serialize_struct("Readiness", 3)?;
        fields.serialize_field("ready_to_integrate", &self.ready())?;
        // The arc-status/1 spelling, kept for consumers that read it.
        fields.serialize_field("integrate_ready", &self.ready())?;
        fields.serialize_field("blockers", &self.blockers)?;
        fields.end()
    }
}

/// Built-in default read-side routing loop brake applied to open changes when
/// no explicit `[review] rounds` cap or `unlimited` override is in force.
/// Governs `status`/`inbox` lead handoff only — never enables
/// `reviewed_with_findings` integration authorization on undeclared repos.
pub const DEFAULT_ROUTING_REVIEW_ROUNDS: u32 = 2;

#[derive(Debug, Serialize)]
pub struct StatusReport {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub operator_corrections: Vec<crate::operator_corrections::Correction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_guards: Option<crate::review_guards::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_rounds: Option<u32>,
    /// Effective read-side routing loop brake for this open change: matches
    /// explicit `review_rounds` when declared, `None` when explicitly set to
    /// `unlimited`, and defaults to `DEFAULT_ROUTING_REVIEW_ROUNDS` (2) when
    /// undeclared. Never alters `integrate` authorization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_review_rounds: Option<u32>,
    /// Distinct patchsets with an eligible change request when a round limit
    /// or routing loop brake is in force on an open change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_rounds_completed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_round_max_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_with_findings: Option<crate::model::ReviewedWithFindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replayed_approval: Option<crate::model::ReplayedIdentical>,
    pub budget_raises: Vec<crate::gate_raise::Applicability>,
    /// The budget suspensions in force on this ledger when the report was
    /// built; empty when none is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub budget_suspensions: Vec<crate::gate_suspension::Suspension>,
    pub budget_errors: Vec<String>,
    /// Errors from declared `Witness:` / `Change-size:` trailers or target-branch
    /// invariant list files. Empty when absent or valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_declaration_errors: Vec<String>,
    pub budget_rules: Option<crate::gate_budget::BudgetRules>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_context: Option<crate::review_context::ReviewContext>,
    pub integration_mode: crate::integration::Mode,
    pub integration_mode_refusal: Option<String>,
    pub provisional_integrations: Vec<crate::provisional::Obligation>,
    pub unfinished_provisional_integrations: Vec<crate::commands::provisional::PendingTransition>,
    pub obsolete_provisional_ancestry: Vec<String>,
    pub provisional_prerequisites: Vec<crate::model::ProvisionalPrerequisite>,
    pub provisional_staging_destination: Option<String>,
    pub replay_snapshot_required: bool,
    /// Integration's refusal of a reserved-domain commit in the patchset that
    /// would ship, word for word, naming the commit and how to re-author it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reserved_identity: Option<String>,
    pub recorded_verdict_tips: Vec<String>,
    pub eligible_verdict_tips: Vec<String>,
    pub verdict_assessments: Vec<VerdictAssessment>,
    pub schema: &'static str,
    pub change_id: String,
    pub slug: String,
    pub title: String,
    pub profile: String,
    pub iterating: bool,
    pub state: String,
    pub target_branch: String,
    pub branch: String,
    pub base: String,
    /// The fork that records this change's branch, when one does. A change on
    /// fork work is unintegrable from every checkout: the boundary binds to
    /// the change record rather than to the directory the caller stands in,
    /// and this is the fork the refusal names. `None` for a branch no fork
    /// records, including every branch arc opens itself. Additive in
    /// `arc-status/20`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
    pub worktree: Option<String>,
    /// Host that owns the linked checkout (for example `"t3"`), strictly
    /// provenance for messages and residue reporting, never cleanup authority.
    /// Additive in `arc-status/27`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_host: Option<String>,
    /// The pool slot whose checkout the change uses, and whether its lease
    /// has ended; absent for a change that never leased one. Additive in
    /// `arc-status/27`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<crate::state::SlotRecord>,
    pub opened_by: String,
    pub opened_harness: Option<String>,
    pub tags: Vec<String>,
    /// The fork `begin --from-fork` promoted this change's work from, when
    /// one did. The recorded link is the fork slug and the source base, head,
    /// and tree the work was read from; it is not review coverage and not an
    /// obligation. Additive in `arc-status/21`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_fork: Option<crate::model::ForkProvenance>,
    pub blocked_by: Vec<String>,
    pub assigned_to: Option<String>,
    pub priority: i32,
    pub messages: Vec<MessageStatus>,
    pub blocks: Vec<String>,
    /// Canonical closures; local provisional prerequisite references are separate.
    pub blocker_status: BlockerStatus,
    /// The change's must-land-together component, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lands_with: Option<crate::commands::land::LandsWithReport>,
    /// The prepared, unfinished landing attempt holding the change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_landing: Option<String>,
    pub claim: Option<ClaimStatus>,
    pub current_head: Option<String>,
    /// The destination revision used for this report's merged tree and evidence.
    #[serde(skip)]
    pub observed_target_head: Option<String>,
    pub needs_rebase: bool,
    /// The tree of `current_head`, when a live repository checkout resolved it.
    /// Alongside `merged_tree`, this distinguishes branch-head content from a
    /// prospective merged tree when the target moved. Additive in
    /// `arc-status/27`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_tree: Option<String>,
    /// The tree a merge into the target would ship, which is what the required
    /// gates have to answer for. It is the head's own tree while the change is
    /// rebased, and content neither branch committed once it is behind. `None`
    /// where no single tree exists to name: no branch, no target, a textual
    /// conflict, or a report derived from the ledger alone. Additive in
    /// `arc-status/15`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_tree: Option<String>,
    pub latest_patchset: Option<crate::state::Patchset>,
    /// The identities the independence check compares on the latest
    /// patchset: the effective author and the effective contributor set,
    /// with which of the two supplied them. Derived from the same Patchset
    /// methods the rejection check uses, so text and JSON cannot disagree
    /// about who is being compared. Absent with no patchset: an
    /// unsnapshotted change has no author set to report, and inventing one
    /// would put words in nobody's mouth. Additive in arc-status/18.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_subject: Option<ReviewSubject>,
    pub brief: Option<BriefStatus>,
    /// Literal comparison with the newest snapshot, including after closure.
    pub head_matches_latest_patchset: bool,
    /// Patchset used to describe head drift: the closure's source patchset
    /// when recorded, otherwise the newest snapshot.
    pub comparison_patchset: Option<String>,
    pub head_matches_comparison_patchset: bool,
    pub worktree_dirty: Option<bool>,
    pub verdict: Option<VerdictStatus>,
    /// External decisions remain distinct from observed local verdicts.
    /// Additive in `arc-status/24`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub external_verdicts: Vec<ExternalVerdictStatus>,
    /// Whether a local or eligible external approval covers the current head.
    /// Additive in `arc-status/24`.
    pub has_valid_approval: bool,
    /// Who reviewed what, newest coverage first. Additive in arc-status/6.
    pub review_map: Vec<ReviewerCoverage>,
    /// What a lead should know before integrating and arc will not refuse for:
    /// thin or stale review coverage, review only by the brief's author, an
    /// undischarged audit obligation. Never affects readiness or exit status.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<Advisory>,
    pub findings: Vec<FindingSummary>,
    pub open_blocking_findings: Vec<String>,
    pub holds: Vec<HoldEntry>,
    pub gates: Vec<GateStatus>,
    /// Source files for the policy rules that apply to this change.
    /// Additive in `arc-status/23`.
    pub policy_sources: BTreeMap<String, Vec<String>>,
    /// Where the declarations in play disagree: the checkout against the
    /// target, or the change's gate against the target's. Readiness answers
    /// for the target's declarations plus the gates the change adds, so
    /// `status`, `check` and `integrate` agree. Additive in `arc-status/26`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub declaration_notes: Vec<String>,
    pub probes: Vec<ProbeStatus>,
    /// Diff-derived status of the current patchset's bound brief `siblings`
    /// fenced block; absent when no `siblings` block was declared or no live
    /// repository diff is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub siblings: Option<SiblingsStatus>,
    /// Derived diff footprint and two-anchor post-review scope-drift
    /// telemetry. Purely advisory; absent when no patchset exists or its
    /// footprint is unavailable. Additive in `arc-status/27`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_drift: Option<crate::scope_drift::ScopeDrift>,
    /// Standing local progress-series items linked to this change that require
    /// proof and are not covered by a discriminating acceptance probe at head.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unproved_items: Vec<UnprovedItem>,
    /// Failure reading or resolving this project's local journal when checking
    /// proof-required items; blocks readiness under `items-unproved` (exit 23)
    /// so proof enforcement fails closed rather than silently passing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_check_error: Option<String>,
    pub blocker_summary: BlockerSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_rejection_reason: Option<String>,
    /// Standing verdicts compete without superseding each other (either
    /// independent first verdicts or multiple verdicts replacing the same
    /// earlier verdict), so none of them is authoritative and the change
    /// carries no usable verdict until one supersedes them all. Reported
    /// because the alternative reads as though nobody reviewed the change.
    #[serde(skip_serializing_if = "is_false")]
    pub verdict_contested: bool,
    /// A declared debt supplied a missing verdict or let a self-approval
    /// stand. Only then is the waiver an authorization input.
    #[serde(skip_serializing_if = "is_false")]
    pub approval_waived_by_debt: bool,
    pub next_action: String,
    /// The allowed guidance actions for the current state, in the order a
    /// lead should weigh them. Empty where a single action is the only
    /// correct one. Guidance, not an authorization token: nothing is written
    /// by reading this list, and the user or lead executes the action
    /// themselves. Additive in arc-status/18.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_options: Vec<&'static str>,
    /// Facts sessions kept while working, oldest first. Carried on the report
    /// so `resume` and `status --json` hand them back without a second read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<crate::state::KeptContext>,
    /// Whether this change is in scope for the independent-review rule, and
    /// which declaration put it there.
    pub danger: DangerScope,
    pub ready_reason: String,
    #[serde(flatten)]
    readiness: Readiness,
    pub closure: Option<crate::state::ClosureState>,
    /// The head a contribution was last found ready to send at. Additive in
    /// `arc-status/25`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_to_send: Option<crate::state::ReadyToSendEntry>,
    /// A declared review obligation with no audit answering it. Additive in
    /// arc-status/6.
    pub debt_outstanding: bool,
    /// Where the declared review obligation stands: `declared` before the
    /// change integrates, `owed` after it until a review answers it,
    /// `discharged` once one has. Absent when no debt was declared.
    /// `debt_outstanding` is true only for `owed`. Additive in `arc-status/27`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt_standing: Option<crate::state::DebtStanding>,
    /// The change's gating approval was recorded as owed corroboration, and
    /// no audit has supplied it. Reported beside `debt_outstanding`
    /// because it is the same obligation seen one step earlier: debt says a
    /// review never happened, this says one happened and is not yet trusted.
    /// Additive in `arc-status/9`.
    pub provisional_approval_outstanding: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debt: Option<crate::state::Debt>,
    /// The dirty-tree waiver in force at the current head, if one is. A waiver
    /// naming an earlier revision is spent, and is not reported as though it
    /// still excused anything. Additive in `arc-status/10`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty_tree_waiver: Option<crate::state::DirtyTreeWaiver>,
    /// Reviews recorded after integration, never mixed into `verdict`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audit_verdicts: Vec<crate::state::AuditVerdictEntry>,
    /// Checks observed after integration, never mixed into `gates`.
    /// Additive in `arc-status/27`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_integration_verifications: Vec<crate::state::PostIntegrationVerificationEntry>,
    /// Observed forge (hosted-PR) facts. Absent for changes with no forge
    /// events that are not on the `forge` profile. Additive in arc-status/5.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge: Option<crate::forge::ForgeStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge_view: Option<serde_json::Value>,
    /// Advisory running T3 host-projected delegates for open changes in
    /// `arc status` / `arc show` (`basis: "t3-projection"`, `authoritative: false`).
    /// Never populated during `arc resume --startup` and never affects readiness
    /// or `next_action`. Additive in `arc-status/27`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3_delegates: Option<crate::host::t3::ChangeT3Advisory>,
    #[serde(skip)]
    pub provenance_check_enabled: bool,
}

#[derive(Debug, Serialize)]
pub struct BriefStatus {
    pub version: usize,
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    /// How far the brief's base revision sits from the change head, so a
    /// reader knows whether the brief's citations still describe the tree.
    /// Additive in `arc-status/11`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_drift: Option<BriefBaseDrift>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub acceptance_probes: Vec<crate::model::AcceptanceProbe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_slice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_source: Option<crate::model::PlanSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scaffold: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub required_sections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub siblings_mode: Option<crate::model::SiblingsMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub siblings: Vec<crate::model::SiblingEntry>,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum BriefBaseDrift {
    /// The brief was checked against the revision the change now heads.
    Current,
    /// The head descends from the base by this many commits.
    Behind { commits: usize },
    /// The base is not in the change's history at all — rebased or rewound —
    /// so it describes a tree this change no longer contains.
    Detached,
}

impl BriefBaseDrift {
    /// The clause a brief-printing surface appends after the base revision.
    /// `None` when the base is the head and there is nothing to say. One
    /// definition, because four surfaces print it and a wording that lived in
    /// four places would go stale in three of them.
    pub fn annotation(&self) -> Option<String> {
        match self {
            BriefBaseDrift::Current => None,
            BriefBaseDrift::Behind { commits } => Some(format!(
                " — **{commits} commits behind the change head**; line citations may have decayed"
            )),
            BriefBaseDrift::Detached => Some(
                " — **not in this change's history** (rebased or rewound); line citations describe a tree this change no longer contains"
                    .to_string(),
            ),
        }
    }
}

pub fn brief_base_drift(
    cwd: &Path,
    base_revision: Option<&str>,
    head: Option<&str>,
) -> Option<BriefBaseDrift> {
    let (Some(base), Some(head)) = (base_revision, head) else {
        return None;
    };
    if base == head {
        return Some(BriefBaseDrift::Current);
    }
    if !gitio::is_ancestor(cwd, base, head).ok()? {
        return Some(BriefBaseDrift::Detached);
    }
    Some(BriefBaseDrift::Behind {
        commits: gitio::commit_count(cwd, base, head).ok()?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct VerdictAssessment {
    pub event_id: String,
    pub origin_replica_id: String,
    pub origin_name: Option<String>,
    pub actor: String,
    pub on_behalf_of: Option<String>,
    pub admission_provenance: String,
    pub covers_current_head: bool,
    pub gating_eligible: bool,
    pub selected_authorizing_event: bool,
    pub rejection_reason: Option<String>,
    /// Under `review_clearance = "assessed"`, `clearing` or `findings`: whether
    /// the verdict clears the work or only records what it found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    /// Why a `findings` verdict does not clear.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings_reason: Option<&'static str>,
}

pub fn verdict_assessments(
    state: &ChangeState,
    current_head: Option<&str>,
    policy: &crate::policy::PolicyFile,
    danger: &DangerScope,
    implementers: &BTreeMap<String, Vec<String>>,
    carried: Option<&str>,
) -> Vec<VerdictAssessment> {
    let selected = state
        .latest_verdict()
        .map(|verdict| verdict.event_id.as_str());
    state
        .verdicts
        .iter()
        .map(|verdict| {
            let assessed = state.verdict_uses_assessed(verdict, policy.policy.review_clearance);
            let gap = assessed
                .then(|| state.verdict_clearance_gap(verdict))
                .flatten();
            let patchset = state
                .patchsets
                .iter()
                .find(|patchset| patchset.id == verdict.patchset_id);
            let replay_covers = carried == Some(verdict.event_id.as_str());
            let covers = replay_covers
                || patchset
                    .is_some_and(|patchset| Some(patchset.approved_head.as_str()) == current_head);
            let reason = state
                .privilege_scope
                .as_ref()
                .and_then(|scope| scope.rejection(&verdict.event_id, &verdict.origin_replica_id))
                .or_else(|| {
                    patchset
                        .filter(|_| {
                            policy.policy.forbid_self_approval
                                && danger.dangerous
                                && !state.debt_waives_latest_patchset()
                        })
                        .and_then(|patchset| {
                            crate::approval::self_approval_rejection(
                                patchset,
                                verdict.effective_author(),
                                verdict.author_assumed(),
                                &verdict.judged_models(),
                                implementers
                                    .get(&patchset.id)
                                    .map_or(&[][..], Vec::as_slice),
                                state.verdict_tiebreak(verdict).is_some(),
                            )
                        })
                })
                .or_else(|| {
                    gap.as_ref()
                        .filter(|_| {
                            verdict.verdict == Verdict::Approved
                                && !state.debt_waives_latest_patchset()
                        })
                        .map(crate::approval::findings_rejection)
                });
            let eligible = reason.is_none();
            VerdictAssessment {
                event_id: verdict.event_id.clone(),
                origin_replica_id: verdict.origin_replica_id.clone(),
                origin_name: state
                    .privilege_scope
                    .as_ref()
                    .and_then(|scope| scope.origin_names.get(&verdict.origin_replica_id))
                    .cloned(),
                actor: verdict.actor.clone(),
                on_behalf_of: verdict.on_behalf_of.clone(),
                admission_provenance: state
                    .privilege_scope
                    .as_ref()
                    .map(|scope| scope.provenance(&verdict.event_id))
                    .unwrap_or("legacy-unknown")
                    .into(),
                covers_current_head: covers,
                gating_eligible: eligible,
                selected_authorizing_event: covers
                    && (replay_covers
                        || state
                            .latest_patchset()
                            .is_some_and(|patchset| patchset.id == verdict.patchset_id))
                    && eligible
                    && selected == Some(verdict.event_id.as_str())
                    && verdict.verdict == Verdict::Approved,
                rejection_reason: reason,
                kind: assessed.then_some(if gap.is_some() {
                    "findings"
                } else {
                    "clearing"
                }),
                findings_reason: gap.as_ref().map(|why| why.as_str()),
            }
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub struct VerdictStatus {
    pub event_id: String,
    pub origin_replica_id: String,
    pub verdict: Verdict,
    pub patchset_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Why this verdict is owed corroboration, when the reviewer said it is.
    /// Additive in `arc-status/9`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provisional: Option<String>,
    pub actor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    /// Whether arc invented the identity this verdict is attributed to rather
    /// than someone declaring it. Additive in `arc-status/6`.
    pub author_assumed: bool,
    /// Whether this verdict applies to the newest patchset and current head,
    /// independent of whether it is an approval or satisfies review policy.
    pub matches_current_head: bool,
    pub valid_for_current_head: bool,
}

#[derive(Debug, Serialize)]
pub struct ExternalVerdictStatus {
    /// External source marker is part of the public status projection.
    /// Additive in `arc-status/24`.
    pub source: &'static str,
    pub event_id: String,
    pub revision: String,
    pub verdict: crate::model::ExternalVerdict,
    pub decided_by: String,
    pub reference: String,
    pub recorded_by: String,
    pub created_at: DateTime<Utc>,
    /// The named revision equals the current patchset head.
    pub matches_current_patchset: bool,
    /// The external approval satisfies review policy for this head.
    pub gates_current_head: bool,
    pub findings: Vec<crate::model::ExternalFinding>,
}

/// Build the status report: replayed ledger state joined with live Git
/// facts, dependency state, and the declared gate policy.
pub use crate::model::{DangerRule, DangerScope};

impl StatusReport {
    /// Attach the change's must-land-together component and raise its
    /// blocker when another member is open or closed without integrating.
    pub fn require_lands_with(&mut self, report: Option<crate::commands::land::LandsWithReport>) {
        let blocks = report
            .as_ref()
            .is_some_and(crate::commands::land::LandsWithReport::blocks)
            && !self.readiness.blockers.contains(&Blocker::Closed);
        self.lands_with = report;
        self.readiness
            .blockers
            .retain(|blocker| *blocker != Blocker::LandsWith);
        if !blocks {
            return;
        }
        self.readiness.blockers.push(Blocker::LandsWith);
        self.readiness.blockers.sort_by_key(|blocker| {
            blockers::PRIORITY
                .iter()
                .position(|candidate| candidate == blocker)
        });
        if self.readiness.blockers.first() == Some(&Blocker::LandsWith) {
            let wedged = self
                .lands_with
                .as_ref()
                .is_some_and(crate::commands::land::LandsWithReport::needs_withdrawal);
            self.next_action = if wedged {
                "withdraw_lands_with".into()
            } else {
                "land_together".into()
            };
        }
        self.ready_reason = self
            .readiness
            .blockers
            .iter()
            .map(|blocker| blocker.as_str())
            .collect::<Vec<_>>()
            .join(", ");
    }

    pub fn require_replay_snapshot(&mut self, required: bool) {
        self.replay_snapshot_required = required;
        if required {
            if !self.readiness.blockers.contains(&Blocker::NoValidApproval) {
                self.readiness.blockers.push(Blocker::NoValidApproval);
            }
            self.readiness.blockers.sort_by_key(|blocker| {
                blockers::PRIORITY
                    .iter()
                    .position(|candidate| candidate == blocker)
            });
            self.next_action = "snapshot_replayed_head".into();
            self.ready_reason = "provisional ancestry substitution requires a new patchset and fresh review or debt".into();
        }
    }
    pub fn require_provisional_replay(&mut self, commits: Vec<String>) {
        self.obsolete_provisional_ancestry = commits;
        if !self.obsolete_provisional_ancestry.is_empty() {
            self.next_action = "replay_provisional_ancestry".into();
            self.ready_reason =
                "publication requires replay onto accepted authority history".into();
        }
        if !self.obsolete_provisional_ancestry.is_empty()
            && !self.readiness.blockers.contains(&Blocker::NeedsRebase)
        {
            self.readiness.blockers.push(Blocker::NeedsRebase);
            self.readiness.blockers.sort_by_key(|blocker| {
                blockers::PRIORITY
                    .iter()
                    .position(|candidate| candidate == blocker)
            });
        }
    }
    pub fn select_mode(&mut self, mode: crate::integration::Mode, refusal: Option<String>) {
        self.integration_mode = mode;
        let final_round_requires_authority = mode == crate::integration::Mode::Provisional
            && self.reviewed_with_findings.is_some()
            && !self.has_valid_approval
            && !self.approval_waived_by_debt;
        if final_round_requires_authority {
            self.reviewed_with_findings = None;
            self.advisories
                .retain(|entry| entry.code != "reviewed-with-findings");
        }
        self.integration_mode_refusal = refusal.or_else(|| {
            final_round_requires_authority
                .then(|| "final-round findings authorize guarded integration only".into())
        });
        self.readiness
            .blockers
            .retain(|blocker| *blocker != Blocker::IntegrationMode);
        if let Some(reason) = &self.integration_mode_refusal {
            self.readiness.blockers.insert(0, Blocker::IntegrationMode);
            self.ready_reason = reason.clone();
            if mode == crate::integration::Mode::Authoritative {
                self.next_action = "check_provisional".into();
            } else if final_round_requires_authority {
                self.next_action = "request_review".into();
            }
        }
    }
    /// Every blocker on the change, highest precedence first.
    pub fn blockers(&self) -> &[Blocker] {
        &self.readiness.blockers
    }

    /// True exactly when the change carries no blocker.
    pub fn integrate_ready(&self) -> bool {
        self.readiness.ready()
    }

    /// True when a review-round routing cap (explicit or built-in default) is
    /// in force on an open change and at least that many distinct patchsets
    /// received an eligible change request.
    pub fn at_review_round_limit(&self) -> bool {
        self.routing_review_rounds
            .zip(self.review_rounds_completed)
            .is_some_and(|(limit, completed)| completed >= limit)
    }

    /// True when a declared `[policy]` scope-growth threshold tripped under
    /// the latest patchset's current brief.
    pub fn scope_growth_tripped(&self) -> bool {
        self.scope_drift
            .as_ref()
            .is_some_and(crate::scope_drift::ScopeDrift::routing_growth_tripped)
    }
}

/// Exit code for `arc check`: the code of the highest-precedence blocker, or
/// 0 when there is none, which is what makes the change integrate-ready.
pub fn check_exit_code(report: &StatusReport) -> i32 {
    report.readiness.exit_code()
}

/// Final probe execution at head must satisfy the same clean, unmoved worktree
/// and tree-provenance rules as gate evidence.
fn final_probe_clean_at_head(
    entry: &state::VerificationEntry,
    head_tree: Option<&str>,
    waiver: Option<&state::DirtyTreeWaiver>,
) -> bool {
    let expected_tree = head_tree.or(entry.tree.as_deref());
    let tree_matches = if entry.attested {
        expected_tree.is_none_or(|expected| {
            entry
                .tested_tree
                .as_deref()
                .is_none_or(|tested| tested == expected)
        })
    } else if entry.worktree_dirty == Some(true) {
        true
    } else {
        expected_tree.is_none_or(|expected| entry.tested_tree.as_deref() == Some(expected))
    };
    entry.green_at_head(waiver) && tree_matches
}

fn verification_result_label(result: Option<VerifyResult>) -> String {
    result.map_or("pending", VerifyResult::as_str).into()
}

#[cfg(test)]
mod tests;
