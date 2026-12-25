use crate::model::*;
use crate::rewrite::RewriteMap;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod debt;
mod findings;
mod queries;
mod replay;
mod verification;
pub use debt::*;
pub use findings::*;
pub use queries::*;
pub use replay::*;
pub use verification::*;

pub const CHANGE_STATE_SCHEMA: &str = "arc-state/3";

#[derive(Debug, Clone, Serialize)]
pub struct Patchset {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budget_raise_ids: Vec<String>,
    pub id: String,
    pub actor: String,
    pub model: Option<String>,
    pub harness: Option<String>,
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_link: Option<String>,
    /// Where `actor` came from. `None` on patchsets recorded before arc kept
    /// the provenance, which is unknown rather than declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_source: Option<ActorSource>,
    /// Subject the snapshot was taken for, when a lead ran delegated ceremony.
    pub on_behalf_of: Option<String>,
    /// Author coordinates carried from a mechanical replay or derived
    /// from completed, bound implementation runs, model included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherited_authors: Vec<crate::model::DebtIdentity>,
    pub base: String,
    pub head: String,
    /// The commit an approval of this patchset still stands on: `head` as
    /// recorded, followed only through rewrites that changed a signature and
    /// nothing else. It differs from `head` once a recorded rewrite changed
    /// content, which is what leaves an approval stale.
    #[serde(skip)]
    pub approved_head: String,
    pub merge_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replayed_identical_from: Option<String>,
    #[serde(skip)]
    pub replay_origin: Option<(String, String)>,
    /// True when this patchset was recorded by a mechanical `arc rebase`
    /// rather than new authored work.
    #[serde(skip)]
    pub(crate) mechanical_rebase: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief_ref: Option<BriefRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief_version: Option<usize>,
    pub author: Option<GitIdentity>,
    pub committer: Option<GitIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributors: Vec<String>,
    pub claim_id: Option<String>,
    pub claim_actor: Option<String>,
    /// Journal artifacts the patchset was recorded as being framed by, each
    /// with the body digest read at record time. Empty on patchsets recorded
    /// without links, which is not a claim that none framed the work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub journal_refs: Vec<crate::model::JournalArtifactRef>,
    /// The external thread the work belongs to, as a scheme and an id.
    /// `None` when none was recorded; arc never infers one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<crate::model::ExternalThreadRef>,
    /// The candidate a promotion recorded this patchset from, with the
    /// selection that permitted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<crate::model::PatchsetCandidate>,
    /// Derived diff footprint of this patchset's own diff recorded at snapshot
    /// time for drift telemetry. Absent on legacy patchsets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<crate::model::PatchsetFootprint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance_mismatch: Option<bool>,
    pub created_at: DateTime<Utc>,
}

impl Patchset {
    /// The author policy attributes this snapshot to: the subject when taken on
    /// behalf of one, otherwise the invoker.
    pub fn effective_author(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.actor)
    }

    /// The coordinate this recording made for its own recorder. The model,
    /// harness and session beside a patchset's actor describe that session,
    /// not an `--on-behalf-of` subject, so the subject is left empty here.
    fn recorded_coordinate(&self) -> DebtIdentity {
        DebtIdentity::new(
            self.actor.clone(),
            None,
            self.harness.clone(),
            self.model.clone(),
            self.session.clone(),
        )
    }

    /// The contributor that matches a reviewer, using the effective author as
    /// the compatibility fallback for patchsets without a contributor set.
    pub fn contributor_match(&self, reviewer: &str) -> Option<&str> {
        if self.contributors.is_empty() {
            (self.effective_author() == reviewer).then_some(self.effective_author())
        } else {
            self.contributors
                .iter()
                .find(|contributor| contributor == &reviewer)
                .map(String::as_str)
        }
    }

    /// Whether the identity used by the compatibility fallback was assumed by
    /// arc rather than declared by the caller.
    pub fn author_assumed(&self) -> bool {
        self.contributors.is_empty()
            && author_assumed(self.on_behalf_of.as_deref(), self.actor_source)
    }

    pub fn contributors_source(&self) -> &'static str {
        if self.contributors.is_empty() {
            "declared-by-invoker"
        } else {
            "declared"
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Brief {
    #[serde(skip)]
    pub origin: String,
    pub event_id: String,
    pub ts: DateTime<Utc>,
    pub actor: String,
    /// Subject a lead recorded this brief for. The brief's effective author is
    /// this when present, matching how a verdict's identity is read — the two
    /// must agree, or comparing them compares different things.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    /// Coordinates of the identity that recorded this version, so a reader can
    /// tell what produced the contract and not only who signed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_link: Option<String>,
    pub title: Option<String>,
    pub body: String,
    pub caused_by: Vec<BriefCause>,
    pub base_revision: Option<String>,
    pub acceptance_probes: Vec<AcceptanceProbe>,
    pub plan_ref: Option<String>,
    pub plan_slice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_source: Option<PlanSource>,
    /// Reads the contract requires of whoever answers it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub must_read: Vec<crate::model::ReadRequirement>,
    /// Scaffold name applied when recording this contract, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaffold: Option<String>,
    /// Required section names enforced by the scaffold, in declared order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_sections: Vec<String>,
    /// Sibling-site verification mode declared by the scaffold, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub siblings_mode: Option<crate::model::SiblingsMode>,
    /// Parsed sibling-site entries from the brief's `siblings` fenced block.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub siblings: Vec<crate::model::SiblingEntry>,
}

/// The change's latest changelog record: its release copy, or the record
/// that it needs none.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangelogEntry {
    pub event_id: String,
    /// Empty when the record says the change needs no entry.
    pub category: String,
    /// Empty when the record says the change needs no entry.
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// Why the change needs no entry, when that is what was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_entry_reason: Option<String>,
    pub actor: String,
    pub on_behalf_of: Option<String>,
    pub harness: Option<String>,
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_link: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl ChangelogEntry {
    pub fn effective_author(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.actor)
    }

    /// Whether the record is release copy the projection emits, rather than
    /// the record that the change needs none.
    pub fn is_entry(&self) -> bool {
        self.no_entry_reason.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitIdentity {
    pub name: String,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimIdentity {
    pub actor: String,
    pub harness: String,
    pub session: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageProgress {
    pub stage: ClaimStage,
    pub note: Option<String>,
    pub blocker: Option<BlockerRef>,
    pub changed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimState {
    pub claim_id: String,
    pub owner: ClaimIdentity,
    pub ttl_seconds: u64,
    pub stage_budgets: BTreeMap<StageBudget, u64>,
    pub claimed_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    pub progress: Option<StageProgress>,
    /// The claim this one displaced when it was acquired, kept so a reader
    /// of the live claim can see whose lease it ended and why. A renewal
    /// carries it forward: it describes the acquisition, not the last write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub displaced: Option<DisplacedClaim>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimTiming {
    pub active: bool,
    pub expired: bool,
    pub stale: bool,
    pub expires_at: DateTime<Utc>,
    pub stage: String,
    pub stage_started_at: DateTime<Utc>,
    pub age_seconds: u64,
    pub budget_seconds: Option<u64>,
}

/// Derive every clock-sensitive claim property from one injected instant.
/// Command checks, status, alternatives, watch, and replay all share this
/// helper so recorded events remain deterministic while wall-clock views do
/// not drift into subtly different definitions.
pub fn claim_timing_at(claim: &ClaimState, now: DateTime<Utc>) -> ClaimTiming {
    let expires_at = claim
        .last_activity_at
        .checked_add_signed(seconds_delta(claim.ttl_seconds))
        .unwrap_or(DateTime::<Utc>::MAX_UTC);
    let expired = now >= expires_at;
    let (stage, stage_started_at, budget_seconds) = match &claim.progress {
        Some(progress) => (
            progress.stage.as_str().to_string(),
            progress.changed_at,
            claim
                .stage_budgets
                .get(&progress.stage.budget_key())
                .copied(),
        ),
        None => (
            StageBudget::Launch.as_str().to_string(),
            claim.claimed_at,
            claim.stage_budgets.get(&StageBudget::Launch).copied(),
        ),
    };
    let age_seconds = elapsed_seconds(stage_started_at, now);
    let stale = !expired && budget_seconds.is_some_and(|budget| age_seconds > budget);
    ClaimTiming {
        active: !expired,
        expired,
        stale,
        expires_at,
        stage,
        stage_started_at,
        age_seconds,
        budget_seconds,
    }
}

fn elapsed_seconds(since: DateTime<Utc>, now: DateTime<Utc>) -> u64 {
    now.signed_duration_since(since).num_seconds().max(0) as u64
}

fn seconds_delta(seconds: u64) -> TimeDelta {
    let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
    TimeDelta::try_seconds(seconds).unwrap_or(TimeDelta::MAX)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentEntry {
    pub event_id: String,
    pub actor: String,
    pub body: String,
    pub patchset_id: Option<String>,
    pub anchor: Option<Anchor>,
    pub replies: Vec<(String, String, String)>, // (event_id, actor, body)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageEntry {
    pub event_id: String,
    pub message_type: MessageType,
    pub severity: MessageSeverity,
    pub summary: String,
    pub detail: Option<String>,
    pub metadata: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::forge_round_trip::ForgeDelivery>,
    pub actor: String,
    pub harness: Option<String>,
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_link: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// One active hold, identified by the event that set it. Holds accumulate:
/// releasing one leaves every other in place.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldState {
    pub hold_event_id: String,
    pub reason: String,
    pub held_by: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosureState {
    pub origin_replica_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape: Option<crate::model::IntegrationShape>,
    pub outcome: Closure,
    pub integrated_commit: Option<String>,
    pub superseded_by: Option<String>,
    /// How the integration happened, for an integrated closure: `guarded`
    /// when arc performed and guarded the merge, `asserted` when somebody
    /// performed it elsewhere and said so, `legacy-unclassified` for closures
    /// written before arc could tell those apart. Absent when the change did
    /// not integrate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration: Option<IntegrationKind>,
    /// The patchset and head that were merged, the branch merged into, and
    /// where that branch stood first. Absent on legacy closures, which
    /// recorded none of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_patchset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_before: Option<String>,
    /// What the guard consumed to authorize a guarded merge. Absent on an
    /// asserted integration, which arc did not authorize, and on guarded
    /// events written before arc recorded it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization: Option<crate::model::AuthorizationBasis>,
    /// External reference associated with a recorded receiver outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_reference: Option<String>,
    /// The session that performed the integration. Integrating somebody
    /// else's work is its own role, never a contribution to the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrator: Option<crate::model::DebtIdentity>,
    /// The start of this change's own landed range, when a landing closed
    /// it: the parent of its first landed commit. `target_before` stays the
    /// destination revision that governed the landing, which every
    /// declaration and policy reader keeps reading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_base: Option<String>,
    /// The landing this closure derives from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing: Option<ClosureLanding>,
    /// Monotonic stage timings observed during this integration or landing.
    /// Absent on legacy closures, asserted integrations, and records written
    /// before arc recorded stage timings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_timings: Option<crate::verification_timing::LandingStageTimings>,
    /// For an asserted integration whose commits landed as other commits,
    /// each source commit and the commit asserted to be it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub correspondence: Vec<crate::model::CorrespondedCommit>,
    pub event_id: String,
    #[serde(skip)]
    pub created_at: DateTime<Utc>,
}

/// The landing an integrated closure derives from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosureLanding {
    pub attempt: String,
    pub completion_event_id: String,
    pub target_after: String,
}

impl ClosureState {
    /// Where this change's own integrated range starts: its landed range's
    /// base, else where the target stood before.
    pub fn range_base(&self) -> Option<&str> {
        self.range_base.as_deref().or(self.target_before.as_deref())
    }
}

/// The closure an integration event reduces to. Both kinds record the same
/// facts; they differ in whether arc guarded the merge.
#[allow(clippy::too_many_arguments)]
fn integrated_closure(
    ev: &Event,
    integration: IntegrationKind,
    integrated_commit: &str,
    source_patchset_id: &str,
    source_head: &str,
    target_branch: &str,
    target_before: Option<String>,
) -> ClosureState {
    ClosureState {
        origin_replica_id: ev.repository_id.clone(),
        shape: None,
        outcome: Closure::Integrated,
        integrated_commit: Some(integrated_commit.to_string()),
        superseded_by: None,
        integration: Some(integration),
        source_patchset_id: Some(source_patchset_id.to_string()),
        source_head: Some(source_head.to_string()),
        target_branch: Some(target_branch.to_string()),
        target_before,
        authorization: None,
        external_reference: None,
        integrator: Some(crate::model::DebtIdentity::new(
            ev.actor.clone(),
            None,
            ev.harness.clone(),
            ev.model.clone(),
            ev.session.clone(),
        )),
        range_base: None,
        landing: None,
        stage_timings: None,
        correspondence: Vec::new(),
        event_id: ev.event_id.clone(),
        created_at: ev.created_at,
    }
}

/// How an integrated change reached its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IntegrationKind {
    /// arc performed the merge and verified its own preconditions.
    Guarded,
    /// Somebody else performed it; arc recorded the assertion.
    Asserted,
    /// Written before the two were distinguishable. arc cannot infer which
    /// this was, and says so rather than guessing.
    LegacyUnclassified,
}

/// The coverage a debt declaration captured, with each entry's session read
/// from the verdict it was captured from when the declaration predates the
/// field. A session is what tells a model from the key a recording was filed
/// under, so an entry without one cannot be validated.
///
/// Declarations capture every verdict on the bound patchset in order, so an
/// entry takes the session of the verdict at its position when that verdict
/// has the same identity, and otherwise the one session every matching verdict
/// shares. An entry that neither settles stays as recorded.
fn captured_coverage(
    captured: &[DebtCoverage],
    verdicts: &[VerdictEntry],
    patchset_id: Option<&str>,
) -> Vec<DebtCoverage> {
    let Some(patchset_id) = patchset_id else {
        return captured.to_vec();
    };
    let held: Vec<DebtCoverage> = verdicts
        .iter()
        .filter(|verdict| verdict.patchset_id == patchset_id)
        .map(|verdict| {
            DebtCoverage::new(
                verdict.effective_author().to_string(),
                verdict.model.clone(),
                verdict.session.clone(),
            )
        })
        .collect();
    let same_identity = |entry: &DebtCoverage, verdict: &DebtCoverage| {
        entry.reviewer == verdict.reviewer && entry.model == verdict.model
    };
    captured
        .iter()
        .enumerate()
        .map(|(position, entry)| {
            let mut entry = entry.clone();
            if entry.session.is_some() {
                return entry;
            }
            let positional = (captured.len() == held.len())
                .then(|| &held[position])
                .filter(|verdict| same_identity(&entry, verdict))
                .and_then(|verdict| verdict.session.clone());
            let sessions: BTreeSet<&String> = held
                .iter()
                .filter(|verdict| same_identity(&entry, verdict))
                .filter_map(|verdict| verdict.session.as_ref())
                .collect();
            entry.session = positional.or_else(|| match sessions.len() {
                1 => sessions.into_iter().next().cloned(),
                _ => None,
            });
            entry
        })
        .collect()
}

/// A change's lease on a pool slot. The checkout at `path` outlives the
/// change; `released` records that the lease ended.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SlotRecord {
    pub root: String,
    pub slot: String,
    pub path: String,
    pub token: String,
    pub released: bool,
}

impl SlotRecord {
    /// The lease, while it holds.
    pub fn held(&self) -> bool {
        !self.released
    }
}

/// One mid-change per-change override of the effective review-round limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewRoundsOverride {
    #[serde(skip)]
    pub actor: String,
    pub event_id: String,
    #[serde(skip)]
    pub origin_replica_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rounds: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlimited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Append-only withdrawal record for a post-integration contribution-role
/// correction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoleCorrectionWithdrawal {
    pub event_id: String,
    pub created_at: DateTime<Utc>,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub origin_replica_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One append-only, ledger-only post-integration contribution-role correction.
///
/// Retained verbatim even after withdrawal so full attribution history stays
/// auditable without altering pre-integration assertions, commits, closure
/// authorization, approvals, or review debt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoleCorrectionEntry {
    pub event_id: String,
    pub created_at: DateTime<Utc>,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub origin_replica_id: String,
    pub scope: crate::model::RoleCorrectionScope,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub asserted: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub withdrawn: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawal: Option<RoleCorrectionWithdrawal>,
}

impl RoleCorrectionEntry {
    pub fn is_active(&self) -> bool {
        self.withdrawal.is_none()
    }

    pub fn touches_role(&self, role: &str) -> bool {
        self.asserted.contains_key(role) || self.withdrawn.contains_key(role)
    }
}

/// Timeline metadata for an active `(role, value)` contribution assertion,
/// derived from event order relative to recorded patchsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoleAssertionMeta {
    /// Index of the latest patchset recorded before this assertion first
    /// entered force, or `None` when asserted before any patchset existed.
    pub after_patchset: Option<usize>,
}

/// The current state of one change, derived by replaying its events in
/// ULID order. The event ledger is authoritative; this is a view.
#[derive(Debug, Clone, Serialize)]
pub struct ChangeState {
    pub budget_raises: Vec<crate::gate_raise::Record>,
    /// The budget suspensions the reading store recorded and nobody resumed,
    /// whatever the time: a fact of the ledger the projection was read from,
    /// never of the change.
    #[serde(skip)]
    pub budget_suspensions: Vec<crate::gate_suspension::Suspension>,
    #[serde(skip)]
    pub direct_executions: BTreeMap<String, Option<i32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_context: Option<crate::review_context::ReviewContext>,
    #[serde(skip)]
    pub privilege_scope: Option<std::sync::Arc<crate::import_authorization::PrivilegeScope>>,
    /// The clearance rule this projection judged reads by: the policy in
    /// force where the ledger was read, never a recorded fact.
    #[serde(skip)]
    pub review_clearance: crate::policy::ReviewClearance,
    pub schema: &'static str,
    #[serde(skip)]
    pub provisional_signature_successors: BTreeMap<String, String>,
    /// The revisions falsification references named as recorded, where
    /// identity recovery replaced them with the failure's own. Projection
    /// shows the recovered identity; a checker that asks what the ledger
    /// cites still needs the recorded one.
    #[serde(skip)]
    pub(crate) recovered_falsification_revisions: BTreeSet<String>,
    pub provisional_integrations: Vec<Event>,
    pub provisional_resolutions: Vec<Event>,
    /// Write-time model evidence, keyed by the ledger event that carries it.
    pub model_attributions: BTreeMap<String, ModelAttribution>,
    pub change_id: String,
    /// Explicit contribution assertions in force, independent of event ancestry.
    pub contribution_roles: BTreeMap<String, Vec<String>>,
    /// Event-order boundary for each active `(role, value)` assertion so
    /// per-commit stamping scopes credit to work that followed the assertion.
    #[serde(skip)]
    pub(crate) contribution_role_meta: BTreeMap<(String, String), RoleAssertionMeta>,
    /// Append-only post-integration contribution-role corrections (active and
    /// withdrawn). Never mutates `contribution_roles`, closure authorization,
    /// approvals, or review debt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub role_corrections: Vec<RoleCorrectionEntry>,
    pub slug: String,
    pub title: String,
    pub profile: String,
    #[serde(default)]
    pub iterating: bool,
    pub target_branch: String,
    pub branch: String,
    pub base: String,
    pub worktree: Option<String>,
    #[serde(default)]
    pub worktree_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_owner_token: Option<String>,
    /// Whether `arc begin` created the branch (`Some(true)`), adopted an
    /// existing branch (`Some(false)`), or predates this record (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_created: Option<bool>,
    /// Host that owns the linked checkout (for example `"t3"`), strictly
    /// provenance for messages and residue reporting, never cleanup authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_host: Option<String>,
    /// The slot lease the change's checkout holds or held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<SlotRecord>,
    pub opened_by: String,
    pub opened_on_behalf_of: Option<String>,
    pub opened_harness: Option<String>,
    pub opened_model: Option<String>,
    pub opened_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened_session_link: Option<String>,
    /// Journal artifact this change was opened from, if any.
    pub journal_ref: Option<String>,
    /// `sha256:` over that artifact's body read when the change opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_ref_digest: Option<String>,
    /// The fork `begin --from-fork` promoted work from, when one did. A
    /// recorded link: no review credit, obligation, or lifecycle state
    /// crosses it, and the fork survives the promotion untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_fork: Option<crate::model::ForkProvenance>,
    /// Default brief scaffold inherited from matching open local milestone(s)
    /// at `begin --item`, applied to the change's first brief when `--scaffold`
    /// is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_brief_scaffold: Option<String>,
    #[serde(skip)]
    pub review_round_origin: (String, String),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_rounds: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_rounds_unlimited: bool,
    /// Latest mid-change one-off review-rounds override (`arc review-rounds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_rounds_override: Option<ReviewRoundsOverride>,
    #[serde(skip)]
    pub guard_decisions: Vec<crate::review_guards::Record>,
    #[serde(skip)]
    pub correction_reports: Vec<crate::operator_corrections::Record>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_review_rounds: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_round_max_lines: Option<std::num::NonZeroU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone_final_round_max_lines: Option<std::num::NonZeroU64>,
    /// Default `--must-read` locators inherited from matching open local
    /// milestone(s) at `begin --item`, merged into the change's first brief.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherited_must_read: Vec<String>,
    pub blocked_by: Vec<String>,
    pub tags: Vec<String>,
    pub assigned_to: Option<String>,
    pub priority: i32,
    pub opened_at: chrono::DateTime<chrono::Utc>,
    pub patchsets: Vec<Patchset>,
    pub briefs: Vec<Brief>,
    /// The latest changelog record, release copy or the record that the
    /// change needs none; [`ChangeState::changelog_entry`] yields only copy.
    pub changelog: Option<ChangelogEntry>,
    pub messages: Vec<MessageEntry>,
    pub comments: Vec<CommentEntry>,
    pub findings: BTreeMap<String, FindingState>,
    pub verdicts: Vec<VerdictEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_verdicts: Vec<ExternalVerdictEntry>,
    /// The latest head a contribution was checked against and found ready
    /// to send. Absent until `integrate` runs under a contribution policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_to_send: Option<ReadyToSendEntry>,
    /// Post-integration audits, deliberately separate from `verdicts` so that
    /// "what shipped with what review" cannot be rewritten after the fact.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audit_verdicts: Vec<AuditVerdictEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub audit_findings: BTreeMap<String, FindingState>,
    /// The latest review obligation applicable under the receiver's policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debt: Option<Debt>,
    /// A declaration excluded from the current projection. It is retained
    /// so that a different privilege scope or clearance context can restore it.
    #[serde(skip)]
    pub(crate) superseded_debt: Option<Box<Debt>>,
    /// Chronological history of explicit debt importance declarations on this
    /// change, oldest first. Carried forward across debt re-declarations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub debt_importance_history: Vec<DebtImportanceEntry>,
    /// The latest dirty-tree waiver, which counts only while it names the
    /// current head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_tree_waiver: Option<DirtyTreeWaiver>,
    /// Facts a session kept while the work was happening, oldest first, so
    /// `resume` can hand them back to a compacted or cold successor. Skipped
    /// when empty so outputs that serialize the state whole keep their shape
    /// for changes that never kept anything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<KeptContext>,
    /// Raised at `begin` to demand an independent verdict regardless of what
    /// the change touches. One-way: a change may raise itself, never lower
    /// itself below what the project declared.
    #[serde(default)]
    pub dangerous: bool,
    /// Event IDs of every `blocked-on` stage, so a later brief can name the
    /// block that caused it without rescanning the event log.
    pub blocked_on_stages: Vec<String>,
    /// The other members of this change's must-land-together component.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lands_with: Vec<String>,
    /// Active cross-repository must-land-together partners recorded for this change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cross_repo_lands_with: Vec<crate::landing::CrossRepoLandsWithPartner>,
    /// The prepared, unfinished landing attempt this change is a member of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_landing: Option<String>,
    pub verifications: Vec<VerificationEntry>,
    /// Checks observed after integration, never counted as gate evidence.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_integration_verifications: Vec<PostIntegrationVerificationEntry>,
    /// References a withdrawn rewrite map stranded, reported rather than
    /// replayed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub set_aside: Vec<SetAsideReference>,
    pub verification_runs: Vec<VerificationRunEntry>,
    pub claim: Option<ClaimState>,
    #[serde(skip)]
    pub(crate) retired_claim_ids: BTreeSet<String>,
    /// Active holds, keyed by the `HoldSet` event that set them. Two
    /// collaborators hold independently: neither replaces the other's, and a
    /// release names the one it lifts.
    pub holds: BTreeMap<String, HoldState>,
    pub closure: Option<ClosureState>,
    pub forge: crate::forge::ForgeState,
    pub round_trip: crate::forge_round_trip::RoundTrip,
    /// Recorded rewrites applied to this state, retained in memory so live Git
    /// readers can follow commit parents through `signature_only` and
    /// `role_additions` rewrites.
    #[serde(skip)]
    pub(crate) rewrites: std::sync::Arc<crate::rewrite::RewriteMap>,
}

impl ChangeState {
    /// The earliest patchset index from which `patchsets[idx]` was mechanically
    /// replayed or rebased without introducing new work, or `idx` itself.
    pub(crate) fn patchset_origin_index(&self, mut idx: usize) -> usize {
        let mut seen = BTreeSet::new();
        while seen.insert(idx) {
            let Some(patchset) = self.patchsets.get(idx) else {
                break;
            };
            if let Some(origin_id) = patchset.replayed_identical_from.as_deref() {
                if let Some(origin_idx) = self.patchsets.iter().position(|p| p.id == origin_id) {
                    idx = origin_idx;
                    continue;
                }
            }
            if patchset.mechanical_rebase && idx > 0 {
                idx -= 1;
                continue;
            }
            break;
        }
        idx
    }

    /// Every commit this view names, each with what names it.
    ///
    /// The enumeration lives beside the projection it enumerates, so a field
    /// added to one is added to the other rather than to whichever reader
    /// somebody remembered. A revision nothing can resolve is the difference
    /// between evidence and a claim, and a checker that silently skipped a
    /// field would report a ledger sound in exactly the place it is not.
    ///
    /// Trees and blobs are not here. They are content, and content survives a
    /// rewrite that only renames the commits holding it.
    pub fn recorded_revisions(&self) -> Vec<(String, String)> {
        let mut found: Vec<(String, String)> = Vec::new();
        let mut note = |revision: &str, what: String| {
            let revision = revision.trim();
            if !revision.is_empty() && revision.chars().all(|c| c.is_ascii_hexdigit()) {
                found.push((revision.to_string(), what));
            }
        };
        note(&self.base, "base".to_string());
        for record in &self.budget_raises {
            note(&record.raise.head, "budget raise head".into());
            note(
                &record.raise.target_revision,
                "budget raise destination".into(),
            );
        }
        for patchset in &self.patchsets {
            note(&patchset.head, format!("{} head", patchset.id));
            note(&patchset.base, format!("{} base", patchset.id));
            if let Some(merge_base) = patchset.merge_base.as_deref() {
                note(merge_base, format!("{} merge-base", patchset.id));
            }
        }
        for brief in &self.briefs {
            if let Some(base) = brief.base_revision.as_deref() {
                note(base, "brief base".to_string());
            }
        }
        for verification in &self.verifications {
            note(&verification.revision, "verification".to_string());
            if let Some(target) = verification.against_target.as_deref() {
                note(target, "verification target".to_string());
            }
            if let Some(target) = verification.target_revision.as_deref() {
                note(target, "verification destination".to_string());
            }
            if let Some(falsification) = &verification.falsification {
                note(&falsification.revision, "falsification".to_string());
            }
            if let Some(inferred) = &verification.falsification_inferred {
                note(&inferred.revision, "inferred falsification".to_string());
            }
        }
        for revision in &self.recovered_falsification_revisions {
            note(revision, "falsification".to_string());
        }
        for run in &self.verification_runs {
            note(&run.revision, "verification run".to_string());
        }
        for receipt in &self.post_integration_verifications {
            note(
                &receipt.revision,
                "verification after integration".to_string(),
            );
        }
        for audit in &self.audit_verdicts {
            note(&audit.revision, "audit".to_string());
        }
        for external in &self.external_verdicts {
            note(&external.revision, "external verdict".to_string());
        }
        if let Some(waiver) = &self.dirty_tree_waiver {
            note(&waiver.revision, "dirty-tree waiver".to_string());
        }
        for finding in self.findings.values().chain(self.audit_findings.values()) {
            for disposition in &finding.dispositions {
                if let Some(commit) = disposition.commit.as_deref() {
                    note(commit, format!("{} disposition", finding.id));
                }
            }
        }
        if let Some(closure) = &self.closure {
            if let Some(commit) = closure.integrated_commit.as_deref() {
                note(commit, "integration".to_string());
            }
            if let Some(head) = closure.source_head.as_deref() {
                note(head, "integrated source head".to_string());
            }
            if let Some(before) = closure.target_before.as_deref() {
                note(before, "integration target".to_string());
            }
            if let Some(base) = closure.range_base.as_deref() {
                note(base, "landed range base".to_string());
            }
            if let Some(authorization) = &closure.authorization {
                for prerequisite in &authorization.prerequisites {
                    if let Some(commit) = prerequisite.integrated_commit.as_deref() {
                        note(commit, format!("prerequisite {}", prerequisite.change_id));
                    }
                }
            }
        }
        // A forge records revisions the same way, and a rewritten branch
        // strands them the same way. Every observation is kept rather than the
        // newest: an earlier head is still recorded, and still named something
        // that was supposed to exist.
        for link in &self.forge.links {
            note(&link.observed_head_sha, "forge link head".to_string());
        }
        for checks in &self.forge.checks_history {
            note(&checks.observed_pr_head, "forge checks head".to_string());
        }
        for pr_state in &self.forge.pr_states {
            if let Some(merge_sha) = pr_state.observed_merge_sha.as_deref() {
                note(merge_sha, "forge merge".to_string());
            }
            if let Some(pr_head) = pr_state.observed_pr_head.as_deref() {
                note(pr_head, "forge pr head".to_string());
            }
        }
        found
    }

    /// Follow every revision this view holds forward through the recorded
    /// rewrites, so each one names the commit it names in this repository.
    ///
    /// Every revision follows a rewrite except the one an approval stands on,
    /// which follows only a rewrite that changed a signature and nothing else.
    ///
    /// Trees and blobs are deliberately untouched. A rewrite that preserves
    /// content produces new commits over the same trees, so tree-keyed gate
    /// evidence must count identically across it; a rewrite that changes
    /// content produces trees no recorded map describes, and inventing a
    /// successor for one would vouch for content nobody evaluated.
    pub fn follow_rewrites(&mut self, rewrites: &RewriteMap) -> Result<()> {
        if rewrites.is_empty() {
            return Ok(());
        }
        self.follow_rewrites_shared(&std::sync::Arc::new(rewrites.clone()))
    }

    pub(crate) fn follow_rewrites_shared(
        &mut self,
        rewrites: &std::sync::Arc<RewriteMap>,
    ) -> Result<()> {
        if rewrites.is_empty() {
            return Ok(());
        }
        self.rewrites = std::sync::Arc::clone(rewrites);
        for event in &self.provisional_integrations {
            if let Payload::ChangeProvisionallyIntegrated {
                source_head,
                provisional_commit,
                ..
            } = &event.payload
            {
                self.provisional_signature_successors.insert(
                    source_head.clone(),
                    rewrites.signature_successor(source_head)?,
                );
                self.provisional_signature_successors.insert(
                    provisional_commit.clone(),
                    rewrites.signature_successor(provisional_commit)?,
                );
            }
        }
        rewrites.advance(&mut self.base)?;
        for patchset in &mut self.patchsets {
            rewrites.advance(&mut patchset.base)?;
            rewrites.advance(&mut patchset.head)?;
            // Once a change has closed, its approval is the record of what
            // authorized the close rather than a gate, and follows every
            // rewrite as the rest of the record does.
            patchset.approved_head = if self.closure.is_some() {
                patchset.head.clone()
            } else {
                rewrites.approved_successor(&patchset.approved_head)?
            };
            rewrites.advance_opt(&mut patchset.merge_base)?;
        }
        for brief in &mut self.briefs {
            rewrites.advance_opt(&mut brief.base_revision)?;
        }
        for finding in self
            .findings
            .values_mut()
            .chain(self.audit_findings.values_mut())
        {
            for disposition in &mut finding.dispositions {
                rewrites.advance_opt(&mut disposition.commit)?;
            }
        }
        if let Some(waiver) = &mut self.dirty_tree_waiver {
            rewrites.advance(&mut waiver.revision)?;
        }
        for audit in &mut self.audit_verdicts {
            rewrites.advance(&mut audit.revision)?;
        }
        // An extent names what was read, so it follows only the rewrites an
        // approval follows: a successor that changed content is not what
        // either side covered.
        let extents = self
            .audit_verdicts
            .iter_mut()
            .filter_map(|audit| audit.extent.as_mut())
            .chain(self.debt.as_mut().and_then(|debt| debt.extent.as_mut()))
            .chain(
                self.superseded_debt
                    .as_mut()
                    .and_then(|debt| debt.extent.as_mut()),
            );
        for extent in extents {
            for revision in extent.subject.revisions_mut() {
                *revision = rewrites.approved_successor(revision)?;
            }
        }
        for verification in &mut self.verifications {
            rewrites.advance(&mut verification.revision)?;
            verification.approved_revision =
                rewrites.approved_successor(&verification.approved_revision)?;
            if let Some(tree) = &mut verification.timing.work_tree {
                rewrites.advance_opt(&mut tree.revision)?;
            }
            rewrites.advance_opt(&mut verification.against_target)?;
            rewrites.advance_opt(&mut verification.target_revision)?;
            if let Some(falsification) = &mut verification.falsification {
                rewrites.advance(&mut falsification.revision)?;
            }
            if let Some(inferred) = &mut verification.falsification_inferred {
                rewrites.advance(&mut inferred.revision)?;
            }
        }
        for record in &mut self.budget_raises {
            record.approved_head = rewrites.approved_successor(&record.approved_head)?;
        }
        for run in &mut self.verification_runs {
            rewrites.advance(&mut run.revision)?;
        }
        for receipt in &mut self.post_integration_verifications {
            rewrites.advance(&mut receipt.revision)?;
            rewrites.advance(&mut receipt.integrated_commit)?;
        }
        for correction in &mut self.role_corrections {
            match &mut correction.scope {
                crate::model::RoleCorrectionScope::Change => {}
                crate::model::RoleCorrectionScope::Commits { commits } => {
                    for sha in commits {
                        rewrites.advance(sha)?;
                    }
                }
                crate::model::RoleCorrectionScope::Range {
                    base,
                    head,
                    commits,
                } => {
                    rewrites.advance(base)?;
                    rewrites.advance(head)?;
                    for sha in commits {
                        rewrites.advance(sha)?;
                    }
                }
            }
        }
        if let Some(closure) = &mut self.closure {
            rewrites.advance_opt(&mut closure.integrated_commit)?;
            rewrites.advance_opt(&mut closure.source_head)?;
            rewrites.advance_opt(&mut closure.target_before)?;
            rewrites.advance_opt(&mut closure.range_base)?;
            if let Some(landing) = &mut closure.landing {
                rewrites.advance(&mut landing.target_after)?;
            }
            if let Some(authorization) = &mut closure.authorization {
                for prerequisite in &mut authorization.prerequisites {
                    rewrites.advance_opt(&mut prerequisite.integrated_commit)?;
                }
            }
        }
        self.forge.follow_rewrites(rewrites)
    }

    pub fn latest_patchset(&self) -> Option<&Patchset> {
        self.patchsets.last()
    }

    /// The brief a patchset was built from, which is not always the newest
    /// one: recording a new brief without re-snapshotting leaves the patchset
    /// bound to the version the work was actually done against.
    pub fn brief_for(&self, patchset: &Patchset) -> Option<&Brief> {
        let brief_ref = patchset.brief_ref.as_ref()?;
        self.briefs
            .iter()
            .find(|brief| brief.event_id == brief_ref.event_id)
    }

    pub fn latest_brief(&self) -> Option<&Brief> {
        self.briefs.last()
    }

    /// The release copy the projection emits for this change: the latest
    /// changelog record, unless that record says the change needs none.
    pub fn changelog_entry(&self) -> Option<&ChangelogEntry> {
        self.changelog.as_ref().filter(|entry| entry.is_entry())
    }

    /// Who wrote the brief a patchset was built from, read the same way a
    /// verdict's identity is: a lead acting for an executor is that executor
    /// on both sides, or the comparison compares different things.
    ///
    /// Bound to the patchset rather than to the newest brief, because a brief
    /// version recorded after the snapshot describes work this patchset is
    /// not.
    pub fn brief_author_for(&self, patchset: &Patchset) -> Option<&str> {
        self.brief_for(patchset)
            .map(|brief| brief.on_behalf_of.as_deref().unwrap_or(&brief.actor))
    }

    /// Whether every verdict identity in some window came from the brief's
    /// author. `None` when there is no brief, or no verdict to attribute.
    ///
    /// This asserts nothing about independence — arc cannot know that a
    /// reviewer directed the work. It reports that the identity which wrote
    /// the brief is the only one that recorded a verdict, and the window the
    /// caller chose decides which verdicts that covers.
    pub fn reviewed_only_by_brief_author<'a>(
        &self,
        patchset: &Patchset,
        identities: impl IntoIterator<Item = &'a str>,
    ) -> Option<bool> {
        let author = self.brief_author_for(patchset)?;
        let mut identities = identities.into_iter().peekable();
        identities.peek()?;
        Some(identities.all(|identity| identity == author))
    }

    /// Verdict tips across all recorded verdicts: corroborations support the
    /// observed tip without becoming another authority, while supersessions
    /// replace the observed tips. Open changes retain independent first
    /// verdicts as competing tips until explicitly superseded; closed changes
    /// preserve historical relationless projection.
    pub fn verdict_tips(&self) -> Vec<&VerdictEntry> {
        let refs: Vec<&VerdictEntry> = self.verdicts.iter().collect();
        project_verdict_tips(&refs, self.is_closed())
    }

    pub fn review_eligible(&self, event_id: &str, origin: &str) -> bool {
        self.privilege_scope.as_ref().is_none_or(|scope| {
            scope.permits(
                event_id,
                origin,
                crate::import_authorization::Role::ReviewAuthority,
            )
        })
    }

    /// The receiver's verdict history: local tip-forming judgments take
    /// precedence over foreign review even when the foreign events have review
    /// permission. A local corroboration alone supports the corroborated
    /// foreign history rather than discarding it.
    fn authoritative_verdict_history(&self) -> Vec<&VerdictEntry> {
        let eligible: Vec<_> = self
            .verdicts
            .iter()
            .filter(|verdict| self.review_eligible(&verdict.event_id, &verdict.origin_replica_id))
            .collect();
        let Some(scope) = &self.privilege_scope else {
            return eligible;
        };
        let local: Vec<_> = eligible
            .iter()
            .copied()
            .filter(|verdict| verdict.origin_replica_id == scope.local_origin)
            .collect();
        if local.iter().any(|verdict| verdict.counts_as_tip()) {
            local
        } else {
            eligible
        }
    }

    pub fn eligible_verdict_tips(&self) -> Vec<&VerdictEntry> {
        let selected = self.authoritative_verdict_history();
        project_verdict_tips(&selected, self.is_closed())
    }

    pub fn apply_privilege_scope(
        &mut self,
        scope: std::sync::Arc<crate::import_authorization::PrivilegeScope>,
        events: &[Event],
    ) {
        for finding in self
            .findings
            .values_mut()
            .chain(self.audit_findings.values_mut())
        {
            for entry in finding
                .dispositions
                .iter_mut()
                .chain(&mut finding.after_integration)
            {
                let role = if matches!(
                    entry.status,
                    DispositionStatus::AcceptedRisk | DispositionStatus::Deferred
                ) {
                    crate::import_authorization::Role::Waiver
                } else {
                    crate::import_authorization::Role::ReviewAuthority
                };
                entry.gating_eligible &= !entry.status.releases_block()
                    || scope.permits(&entry.event_id, &entry.origin_replica_id, role);
            }
        }
        self.holds.clear();
        for event in events {
            match &event.payload {
                Payload::HoldSet { reason } => {
                    self.holds.insert(
                        event.event_id.clone(),
                        HoldState {
                            hold_event_id: event.event_id.clone(),
                            reason: reason.clone(),
                            held_by: event.actor.clone(),
                            created_at: event.created_at,
                        },
                    );
                }
                Payload::HoldReleased { hold_event_id, .. }
                    if scope.permits(
                        &event.event_id,
                        &event.repository_id,
                        crate::import_authorization::Role::Waiver,
                    ) =>
                {
                    match hold_event_id {
                        Some(id) => {
                            self.holds.remove(id);
                        }
                        None => self.holds.clear(),
                    }
                }
                _ => {}
            }
        }
        self.privilege_scope = Some(scope);
        self.settle_debt();
    }

    pub fn verdict_contested(&self) -> bool {
        self.eligible_verdict_tips().len() > 1
    }

    /// The sole authoritative verdict, when the observed verdict graph has
    /// one tip. Validity against the current head is a Git-time question
    /// answered by the status layer.
    pub fn latest_verdict(&self) -> Option<&VerdictEntry> {
        let tips = self.eligible_verdict_tips();
        match tips.as_slice() {
            [tip] => Some(*tip),
            _ => None,
        }
    }

    /// Most recent external decision that names this exact revision.
    pub fn latest_external_verdict_for_revision(
        &self,
        revision: &str,
    ) -> Option<&ExternalVerdictEntry> {
        self.external_verdicts
            .iter()
            .rev()
            .find(|verdict| verdict.revision == revision)
    }

    pub fn open_blocking_findings(&self) -> Vec<&FindingState> {
        self.findings
            .values()
            .filter(|f| f.blocks_integration())
            .collect()
    }

    pub fn is_closed(&self) -> bool {
        self.closure.is_some()
    }

    /// Latest matching verification evidence per gate name at an exact revision.
    pub fn gate_evidence_at_matching(
        &self,
        gate: &str,
        revision: &str,
        matches: impl Fn(&VerificationEntry) -> bool,
    ) -> Option<&VerificationEntry> {
        self.verifications
            .iter()
            .rfind(|v| v.gate.as_deref() == Some(gate) && v.revision == revision && matches(v))
    }

    /// Latest matching verification evidence per gate name at an exact tree.
    ///
    /// A gate holds for content, so the tree is the key wherever what ships is
    /// the content of no commit either side made. Evidence written before arc
    /// recorded the tree names only a revision; `resolve` turns that revision
    /// into the tree it points at, and a revision resolving to nothing matches
    /// no tree, which is unknown rather than a match.
    pub fn gate_evidence_at_tree_matching(
        &self,
        gate: &str,
        tree: &str,
        resolve: &dyn Fn(&str) -> Option<String>,
        matches: impl Fn(&VerificationEntry) -> bool,
    ) -> Option<&VerificationEntry> {
        self.verifications.iter().rfind(|v| {
            v.gate.as_deref() == Some(gate) && v.describes_tree(tree, resolve) && matches(v)
        })
    }

    /// The latest passing evidence that showed this gate able to fail at this
    /// tree, keyed the way the evidence that counts there is keyed.
    pub fn gate_falsification_at_tree(
        &self,
        gate: &str,
        tree: &str,
        resolve: &dyn Fn(&str) -> Option<String>,
    ) -> Option<&VerificationEntry> {
        self.verifications.iter().rfind(|v| {
            v.gate.as_deref() == Some(gate)
                && v.result == VerifyResult::Pass
                && v.falsification.is_some()
                && v.describes_tree(tree, resolve)
        })
    }

    /// The latest passing evidence that showed this gate able to fail at this
    /// revision.
    ///
    /// Falsification is a fact about the gate at a revision, not about one run
    /// of it: once a check has been watched to fail and then pass against this
    /// tree, running it again does not unlearn that. Reading only the newest
    /// evidence would let any rerun — `verify --all`, and so every `done` —
    /// silently retract the finding.
    pub fn gate_falsification_at(&self, gate: &str, revision: &str) -> Option<&VerificationEntry> {
        self.verifications.iter().rfind(|v| {
            v.gate.as_deref() == Some(gate)
                && v.revision == revision
                && v.result == VerifyResult::Pass
                && v.falsification.is_some()
        })
    }

    pub fn resolve_finding_id(&self, needle: &str) -> Result<String> {
        resolve_unique_id(self.findings.keys().map(String::as_str), needle, "finding")
    }
}

pub(crate) use closed_cache_codec::{CachedChangeState, CachedClosedSummary, CachedClosureState};

/// Lossless serialization codec for closed-change derived cache entries.
///
/// `ChangeState`'s own `Serialize` implementation defines the public
/// `arc-state/3` JSON wire schema and deliberately omits internal replay
/// fields with `#[serde(skip)]`. This codec preserves every internal field
/// needed to reconstruct an identical `ChangeState` without altering
/// `arc-state/3`. Runtime projection fields (`privilege_scope`,
/// `review_clearance`, `budget_suspensions`, `rewrites`, `lands_with`,
/// `cross_repo_lands_with`, `pending_landing`, and `settle_debt()` outputs)
/// are re-attached by the caller from the live read.
mod closed_cache_codec;

#[cfg(test)]
mod tests;
