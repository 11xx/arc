//! Whether one change may be integrated, as one pure function over facts
//! observed under the target and change locks.
//!
//! [`decide`] reads no Git, no store, and no clock. Everything it needs is in
//! [`IntegrationFacts`], so the same facts always yield the same plan or the
//! same refusal. The caller performs the merge from the [`MergePlan`] and
//! confirms the result against it; nothing about the merge is re-derived
//! after the decision.
//!
//! A caller holding the basis an earlier dry run reported passes it as the
//! prior basis. The answer is then accompanied by the coordinates that moved
//! since, which a refusal or a warning names. The prior basis never changes
//! the decision: the fresh facts alone decide.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use serde::{Deserialize, Serialize};

use crate::model::{AuthorizationBasis, ExternalVerdictBasis, NormalizedGate, NormalizedPolicy};
use crate::policy::Contribution;
use crate::state::ChangeState;
use crate::status::StatusReport;

/// The local integration topology requested by the caller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Shape {
    #[default]
    FfOnly,
    NoFf,
}

/// Observe both ancestry directions for one destination revision and reviewed head.
pub fn ancestry(cwd: &Path, target: &str, approved: &str) -> anyhow::Result<(bool, bool)> {
    Ok((
        crate::gitio::is_ancestor(cwd, target, approved)?,
        crate::gitio::is_ancestor(cwd, approved, target)?,
    ))
}

/// An advancing fast-forward or an already-contained head can land without a merge.
pub fn ff_eligible(target_is_ancestor: bool, already_contained: bool) -> bool {
    target_is_ancestor || already_contained
}

pub fn divergence_guidance(st: &ChangeState, target: &str) -> String {
    let recovery = if target == st.target_branch {
        format!("run arc rebase {} --verify", st.change_id)
    } else {
        format!("arc rebase uses the recorded target {}; it cannot select {target}. In the change checkout, run git rebase {target}, then arc snapshot {} --verify", st.target_branch, st.change_id)
    };
    format!("{recovery}. Check any review or debt the replay still owes.")
}

pub const PLAN_SCHEMA: &str = "arc-integration-plan/1";

/// Said ahead of an error raised while the destination was moving.
const DESTINATION_MOVED: &str = "the integration target moved while preparing the merge; \
    nothing was written; re-run once it has settled";
const CONFIGURATION_MOVED: &str = "integration target, merge tree, gate or policy configuration \
                                   changed while preparing the merge; nothing was written; \
                                   re-run once the worktree has settled";

/// The checkout a merge into a target runs in, or a promotion moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetCheckout {
    pub path: PathBuf,
    /// The branch the checkout holds when it does not hold the target and
    /// must be moved onto it before the merge.
    pub switch_from: Option<String>,
}

/// The newest patchset: the one an integration merges, by exact head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    pub patchset_id: String,
    pub head: String,
}

/// What authorizes the newest patchset, as the readiness report reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Approval {
    pub verdict_event_id: Option<String>,
    pub verdict_provisional: Option<String>,
    pub external_verdict: Option<ExternalVerdictBasis>,
    /// Only when the waiver is what let the approval stand.
    pub audit_debt_event_id: Option<String>,
}

/// The gate and policy declarations an integration consumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declarations {
    pub budget_rules: Option<crate::gate_budget::BudgetRules>,
    pub gates: BTreeMap<String, NormalizedGate>,
    pub policy: NormalizedPolicy,
}

/// The exact destination and merge tree a readiness report judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readiness {
    pub target_revision: Option<String>,
    pub merged_tree: Option<String>,
}

impl Readiness {
    pub fn of(report: &StatusReport) -> Self {
        Self {
            target_revision: report.observed_target_head.clone(),
            merged_tree: report.merged_tree.clone(),
        }
    }
}

/// The second reading of readiness and the basis, taken after the first so
/// configuration moving between the two is caught.
pub struct Confirmation {
    pub readiness: Readiness,
    pub ready: bool,
    pub basis: anyhow::Result<AuthorizationBasis>,
}

/// The facts one integration decision follows from. Each observation that
/// can fail carries its error, which becomes the refusal only when the
/// decision reaches it.
pub struct IntegrationFacts {
    pub mode: Mode,
    pub mode_refusal: Option<String>,
    pub publication_target: String,
    pub recipient: Option<crate::model::ProvisionalRecipient>,
    pub completed_provisional: Option<ProvisionalCompletion>,
    /// The change is open, not iterating, and its branch is not fork work.
    pub lifecycle_allows_integration: bool,
    pub shape: Shape,
    pub target_is_ancestor: anyhow::Result<bool>,
    pub target: String,
    pub approved: Option<Approved>,
    /// Readiness under the locks, bound to the coordinates it actually judged.
    pub readiness: Readiness,
    pub ready: bool,
    pub approval: Approval,
    pub declarations: anyhow::Result<Declarations>,
    pub basis: anyhow::Result<AuthorizationBasis>,
    pub confirmation: anyhow::Result<Confirmation>,
    pub contribution: anyhow::Result<Option<Contribution>>,
    pub checkout: anyhow::Result<TargetCheckout>,
    /// The target checkout carries tracked modifications.
    pub tracked_dirt: anyhow::Result<bool>,
    /// The target branch's revision.
    pub target_revision: anyhow::Result<String>,
    /// The tree a clean merge of the approved head into the target yields.
    pub evaluated_tree: anyhow::Result<Option<String>>,
    /// Untracked or ignored paths in the target checkout the merge, or the
    /// switch onto the target, would write.
    pub write_collisions: anyhow::Result<Vec<String>>,
    /// Untracked or ignored paths in the target checkout.
    pub untouched: anyhow::Result<Vec<String>>,
    /// The target already contains the approved head.
    pub already_contained: anyhow::Result<bool>,
}

/// A merge the facts authorize, and everything the merge is confirmed
/// against once it has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePlan {
    pub shape: crate::model::IntegrationShape,
    pub target: String,
    pub old_target: String,
    pub approved: Approved,
    pub evaluated_tree: Option<String>,
    /// True only when integration creates a two-parent merge commit.
    pub merge_commit: bool,
    pub authorization: AuthorizationBasis,
    pub checkout: TargetCheckout,
    pub untouched: Vec<String>,
}

/// A contributed change the facts authorize recording ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPlan {
    pub target: String,
    pub target_revision: String,
    pub approved: Approved,
    pub contribution: Contribution,
    pub authorization: AuthorizationBasis,
}

#[derive(Debug)]
pub enum Refusal {
    /// The readiness report blocks; it explains why.
    NotReady,
    Mode(String),
    Diverged,
    /// Readiness or the basis differed between two readings.
    ConfigurationMoved,
    TrackedDirt {
        checkout: PathBuf,
    },
    WriteCollision {
        checkout: PathBuf,
        paths: Vec<String>,
    },
    /// An observation the decision needed could not be made, or refused on
    /// its own terms.
    Failed(anyhow::Error),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Diverged => f.write_str("target is not an ancestor of the approved head"),
            Refusal::Mode(reason) => f.write_str(reason),
            Refusal::NotReady => f.write_str("the change is not ready to integrate"),
            Refusal::ConfigurationMoved => f.write_str(CONFIGURATION_MOVED),
            Refusal::TrackedDirt { checkout } => write!(
                f,
                "worktree {} carries tracked modifications, staged or unstaged; commit the work in progress or copy it aside first",
                checkout.display()
            ),
            Refusal::WriteCollision { checkout, paths } => write!(
                f,
                "the update would write over paths the worktree {} holds untracked or ignored: \
                 {}",
                checkout.display(),
                paths.join(", ")
            ),
            Refusal::Failed(error) => write!(f, "{error:#}"),
        }
    }
}

impl Refusal {
    pub fn into_error(self) -> anyhow::Error {
        match self {
            Refusal::Failed(error) => error,
            other => anyhow!(other.to_string()),
        }
    }
}

#[derive(Debug)]
pub enum Decision {
    Provisional(ProvisionalPlan),
    Merge(MergePlan),
    ReadyToSend(SendPlan),
    Refused(Refusal),
}

/// One coordinate of a prior basis that the fresh facts no longer match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moved {
    ApprovedHead { from: String, to: String },
    Target { from: String, to: String },
    Gates { changed: Vec<String> },
    Policy,
    Preparation,
    Approval { from: String, to: String },
}

impl fmt::Display for Moved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Moved::ApprovedHead { from, to } => {
                write!(f, "the approved head you checked moved from {from} to {to}")
            }
            Moved::Target { from, to } => {
                write!(f, "the target you checked moved from {from} to {to}")
            }
            Moved::Gates { changed } => write!(
                f,
                "the gate declarations you checked changed: {}",
                changed.join(", ")
            ),
            Moved::Preparation => f.write_str("the integration mode, publication target, recipient or provisional prerequisites you checked changed"),
            Moved::Policy => f.write_str("the policy you checked changed"),
            Moved::Approval { from, to } => {
                write!(f, "the approval you checked moved from {from} to {to}")
            }
        }
    }
}

pub struct IntegrationOutcome {
    pub decision: Decision,
    /// The coordinates of the prior basis the fresh facts no longer match.
    /// Empty without a prior basis, and for a coordinate the facts could not
    /// observe.
    pub moved: Vec<Moved>,
}

/// One line naming everything that moved, or `None` when nothing did.
pub fn describe_moved(moved: &[Moved]) -> Option<String> {
    (!moved.is_empty()).then(|| {
        moved
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// The basis an integration would record, and the target revision it was
/// decided at, as `arc integrate --dry-run --json` prints it and
/// `--expect-basis` reads it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationPlan {
    pub schema: String,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub publication_target: String,
    #[serde(default)]
    pub staging_destination: Option<String>,
    #[serde(default)]
    pub recipient: Option<crate::model::ProvisionalRecipient>,
    #[serde(default)]
    pub provisional_prerequisites: Vec<crate::model::ProvisionalPrerequisite>,
    #[serde(default)]
    pub reuse_event_id: Option<String>,
    #[serde(default)]
    pub reuse_commit: Option<String>,
    pub change_id: String,
    /// `change-integrated`, or `ready-to-send` for a contributed change.
    pub records: String,
    pub target: String,
    pub target_revision: String,
    pub approved_patchset_id: String,
    pub approved_head: String,
    pub merge_commit: bool,
    pub shape: Option<crate::model::IntegrationShape>,
    pub evaluated_tree: Option<String>,
    pub authorization: AuthorizationBasis,
    /// The debt the execution declares before it decides, when the plan was
    /// asked for with `--debt`. Its event is the debt already in the ledger,
    /// or none until the execution writes one, so `authorization` names no
    /// debt event for a declaration still to come.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debt: Option<PlannedDebt>,
    /// Contribution trailers that integration would auto-stamp (on fast-forward
    /// commits or onto the merge commit message), when enabled and non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_trailers: Option<PlannedTrailers>,
}

/// Contribution trailers an integration would auto-stamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTrailers {
    /// `"fast-forward"` when commits in `target..head` would be rewritten via
    /// `role_additions`, or `"merge-commit"` when trailers would be appended to
    /// the merge commit message.
    pub target: String,
    /// Distinct trailer lines that would be appended, in canonical order.
    pub trailers: Vec<String>,
    /// Commits in `target..head` that would be rewritten (empty for merge-commit).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
}

/// Whether a planned debt is already in the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebtDisposition {
    /// The execution would append a new debt event.
    WouldDeclare,
    /// The change already carries this exact obligation; the execution
    /// answers with it.
    AlreadyDeclared,
}

/// The review obligation an integration would declare in place of a verdict
/// nobody recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedDebt {
    pub disposition: DebtDisposition,
    pub kind: crate::model::DebtMissing,
    pub reason: String,
    pub patchset_id: Option<String>,
    /// The event already holding the obligation, for `already-declared`.
    pub event_id: Option<String>,
    /// The read an `ineligible-review` debt names, and why routing did not
    /// count it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ineligible: Option<crate::model::IneligibleRead>,
    /// Explicit triage importance rank requested for this debt, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<crate::model::DebtImportance>,
}

impl PlannedDebt {
    /// Lines describing the debt, for a plan printed as text.
    pub fn describe(&self) -> Vec<String> {
        let kind = self.kind.as_str();
        let subject = self
            .patchset_id
            .as_deref()
            .map(|id| format!(" for {id}"))
            .unwrap_or_default();
        let mut lines = vec![match (self.disposition, &self.event_id) {
            (DebtDisposition::AlreadyDeclared, Some(event)) => format!(
                "debt already declared{subject} ({kind}): {}; event {event}",
                self.reason
            ),
            _ => format!("would declare debt{subject} ({kind}): {}", self.reason),
        }];
        if let Some(read) = &self.ineligible {
            let mut line = format!(
                "  names read {}: {}; {}",
                read.read,
                read.reasons(),
                read.assessment.as_str()
            );
            if let Some(version) = &read.route_version {
                line.push_str(&format!("; route {version}"));
            }
            lines.push(line);
        }
        if let Some(rank) = self.importance {
            lines.push(format!("  would rank {}", rank.as_str()));
        }
        lines
    }
}

impl IntegrationPlan {
    /// The plan as the execution that wrote the debt it said it would declare
    /// compares against: that one event is the debt the plan named by
    /// intent. Any other debt event at execution, or none written because an
    /// existing declaration was reused, still reads as a moved approval.
    pub fn after_declaring(&self, written: Option<&str>) -> IntegrationPlan {
        let mut basis = self.clone();
        let would_declare = basis
            .debt
            .as_ref()
            .is_some_and(|debt| debt.disposition == DebtDisposition::WouldDeclare);
        if would_declare && basis.authorization.audit_debt_event_id.is_none() {
            basis.authorization.audit_debt_event_id = written.map(str::to_string);
        }
        basis
    }

    pub fn of_merge(change_id: &str, plan: &MergePlan) -> Self {
        IntegrationPlan {
            provisional_prerequisites: Vec::new(),
            mode: Mode::Authoritative,
            publication_target: plan.target.clone(),
            staging_destination: None,
            recipient: None,
            reuse_event_id: None,
            reuse_commit: None,
            schema: PLAN_SCHEMA.to_string(),
            change_id: change_id.to_string(),
            records: "change-integrated".to_string(),
            target: plan.target.clone(),
            target_revision: plan.old_target.clone(),
            approved_patchset_id: plan.approved.patchset_id.clone(),
            approved_head: plan.approved.head.clone(),
            merge_commit: plan.merge_commit,
            shape: Some(plan.shape),
            evaluated_tree: plan.evaluated_tree.clone(),
            authorization: plan.authorization.clone(),
            debt: None,
            auto_trailers: None,
        }
    }

    pub fn of_send(change_id: &str, plan: &SendPlan) -> Self {
        IntegrationPlan {
            provisional_prerequisites: Vec::new(),
            mode: Mode::Authoritative,
            publication_target: plan.target.clone(),
            staging_destination: None,
            recipient: None,
            reuse_event_id: None,
            reuse_commit: None,
            schema: PLAN_SCHEMA.to_string(),
            change_id: change_id.to_string(),
            records: "ready-to-send".to_string(),
            target: plan.target.clone(),
            target_revision: plan.target_revision.clone(),
            approved_patchset_id: plan.approved.patchset_id.clone(),
            approved_head: plan.approved.head.clone(),
            merge_commit: false,
            shape: None,
            evaluated_tree: None,
            authorization: plan.authorization.clone(),
            debt: None,
            auto_trailers: None,
        }
    }
}

/// What authorizes the approved patchset: a verdict that approved it, an
/// external approval gating the current head, and the debt whose waiver let
/// the approval stand.
pub fn approval(st: &ChangeState, report: &StatusReport, approved_patchset_id: &str) -> Approval {
    let verdict_authorized_locally = report
        .verdict
        .as_ref()
        .is_some_and(|verdict| verdict.valid_for_current_head || report.approval_waived_by_debt);
    let verdict = verdict_authorized_locally
        .then(|| {
            report.verdict.as_ref().and_then(|assessed| {
                st.verdicts.iter().find(|verdict| {
                    verdict.event_id == assessed.event_id
                        && (verdict.patchset_id == approved_patchset_id
                            || report.replayed_approval.as_ref().is_some_and(|replay| {
                                replay.reviewed_patchset == verdict.patchset_id
                            }))
                        && verdict.verdict == crate::model::Verdict::Approved
                })
            })
        })
        .flatten();
    let external_verdict = report
        .external_verdicts
        .iter()
        .find(|external| {
            external.gates_current_head
                && external.verdict == crate::model::ExternalVerdict::Approved
        })
        .map(|external| ExternalVerdictBasis {
            event_id: external.event_id.clone(),
            revision: external.revision.clone(),
            verdict: external.verdict,
            decided_by: external.decided_by.clone(),
            reference: external.reference.clone(),
        });
    Approval {
        verdict_event_id: verdict.map(|verdict| verdict.event_id.clone()),
        verdict_provisional: verdict.and_then(|verdict| verdict.provisional.clone()),
        external_verdict,
        // A debt declared beside an approval that needed no waiver authorized
        // nothing, and recording it would claim the merge rested on
        // something it did not.
        audit_debt_event_id: st
            .debt
            .as_ref()
            .filter(|_| report.approval_waived_by_debt)
            .map(|debt| debt.event_id.clone()),
    }
}

/// Refuse a write into a checkout carrying tracked modifications, staged or
/// unstaged. A merge or a promotion beside uncommitted work writes into a
/// tree nobody can name afterwards.
pub fn guard_tracked_dirt(checkout: &Path, tracked_dirt: bool) -> Result<(), Refusal> {
    if tracked_dirt {
        return Err(Refusal::TrackedDirt {
            checkout: checkout.to_path_buf(),
        });
    }
    Ok(())
}

/// Refuse a write over paths the checkout holds untracked or ignored, given
/// the collisions between those paths and what the write would produce.
pub fn guard_writes(checkout: &Path, collisions: Vec<String>) -> Result<(), Refusal> {
    if !collisions.is_empty() {
        return Err(Refusal::WriteCollision {
            checkout: checkout.to_path_buf(),
            paths: collisions,
        });
    }
    Ok(())
}

pub fn decide(facts: IntegrationFacts, prior: Option<&IntegrationPlan>) -> IntegrationOutcome {
    let moved = prior.map(|prior| moved(prior, &facts)).unwrap_or_default();
    IntegrationOutcome {
        decision: decision(facts),
        moved,
    }
}

fn decision(facts: IntegrationFacts) -> Decision {
    if let Some(reason) = facts.mode_refusal {
        return Decision::Refused(Refusal::Mode(reason));
    }
    macro_rules! observed {
        ($fact:expr) => {
            match $fact {
                Ok(value) => value,
                Err(error) => return Decision::Refused(Refusal::Failed(error)),
            }
        };
    }
    if !facts.lifecycle_allows_integration {
        return Decision::Refused(Refusal::NotReady);
    }
    if facts.shape == Shape::FfOnly
        && matches!(&facts.contribution, Ok(None))
        && matches!((&facts.target_is_ancestor, &facts.already_contained), (Ok(ancestor), Ok(contained)) if !ff_eligible(*ancestor, *contained))
    {
        return Decision::Refused(Refusal::Diverged);
    }
    if !facts.ready {
        return Decision::Refused(Refusal::NotReady);
    }
    let Some(approved) = facts.approved else {
        return Decision::Refused(Refusal::Failed(anyhow!("no patchset recorded")));
    };
    let authorization = observed!(facts.basis);
    // Configuration files are not under any lock arc holds, so readiness and
    // the basis are two reads of something that can move between them.
    // Agreement between the two readings is what keeps the merge from
    // proceeding under one configuration and recording another.
    let confirmation = observed!(facts.confirmation);
    let confirmed = match confirmation.basis {
        Ok(basis) => basis,
        // A confirming basis that failed while the destination moved under it
        // keeps its own error and is told as that move: the error may be the
        // new destination's policy, which the caller has to act on.
        Err(error) => {
            let moved = matches!(&facts.target_revision, Ok(target)
                if facts.readiness.target_revision.as_ref() != Some(target)
                    || confirmation.readiness.target_revision.as_ref() != Some(target));
            return Decision::Refused(Refusal::Failed(if moved {
                error.context(DESTINATION_MOVED)
            } else {
                error
            }));
        }
    };
    if confirmed != authorization || !confirmation.ready {
        return Decision::Refused(Refusal::ConfigurationMoved);
    }
    let declarations = observed!(facts.declarations);
    if declarations.gates != authorization.gates
        || declarations.policy != authorization.policy
        || declarations.budget_rules != authorization.budget_rules
    {
        return Decision::Refused(Refusal::ConfigurationMoved);
    }

    let target_revision = observed!(facts.target_revision);
    if facts.readiness.target_revision.as_ref() != Some(&target_revision)
        || confirmation.readiness.target_revision.as_ref() != Some(&target_revision)
    {
        return Decision::Refused(Refusal::ConfigurationMoved);
    }
    let evaluated_tree =
        if facts.mode == Mode::Provisional || matches!(&facts.contribution, Ok(None)) {
            let tree = observed!(facts.evaluated_tree);
            if facts.readiness.merged_tree != tree || confirmation.readiness.merged_tree != tree {
                return Decision::Refused(Refusal::ConfigurationMoved);
            }
            tree
        } else {
            None
        };

    if facts.mode == Mode::Provisional {
        let Some(recipient) = facts.recipient else {
            return Decision::Refused(Refusal::Failed(anyhow!("provisional recipient is missing")));
        };
        let Some(tree) = evaluated_tree else {
            return Decision::Refused(Refusal::Diverged);
        };
        return Decision::Provisional(ProvisionalPlan {
            publication_target: facts.publication_target,
            staging_branch: facts.target,
            staging_before: target_revision,
            approved,
            evaluated_tree: tree,
            recipient,
            authorization,
            reuse: facts.completed_provisional,
        });
    }
    if let Some(contribution) = observed!(facts.contribution) {
        return Decision::ReadyToSend(SendPlan {
            target: facts.target,
            target_revision,
            approved,
            contribution,
            authorization,
        });
    }

    let checkout = observed!(facts.checkout);
    if let Err(refusal) = guard_tracked_dirt(&checkout.path, observed!(facts.tracked_dirt)) {
        return Decision::Refused(refusal);
    }
    let old_target = target_revision;
    if let Err(refusal) = guard_writes(&checkout.path, observed!(facts.write_collisions)) {
        return Decision::Refused(refusal);
    }
    let untouched = observed!(facts.untouched);
    let already_contained = observed!(facts.already_contained);
    if facts.shape == Shape::FfOnly && !already_contained {
        if !ff_eligible(observed!(facts.target_is_ancestor), already_contained) {
            return Decision::Refused(Refusal::Diverged);
        }
        if evaluated_tree.is_none() {
            return Decision::Refused(Refusal::Failed(anyhow!(
                "fast-forward has no evaluated tree"
            )));
        }
    }
    let shape = if already_contained {
        crate::model::IntegrationShape::AlreadyContained
    } else if facts.shape == Shape::FfOnly {
        crate::model::IntegrationShape::FastForward
    } else {
        crate::model::IntegrationShape::Merge
    };
    Decision::Merge(MergePlan {
        shape,
        target: facts.target,
        old_target,
        approved,
        evaluated_tree,
        merge_commit: shape == crate::model::IntegrationShape::Merge,
        authorization,
        checkout,
        untouched,
    })
}

/// The coordinates of `prior` the fresh facts contradict. A coordinate the
/// facts could not observe is not reported: unknown is not moved.
fn moved(prior: &IntegrationPlan, facts: &IntegrationFacts) -> Vec<Moved> {
    let mut moved = Vec::new();
    if prior.mode != facts.mode
        || prior.recipient != facts.recipient
        || (!prior.publication_target.is_empty()
            && prior.publication_target != facts.publication_target)
        || facts.basis.as_ref().is_ok_and(|basis| {
            prior.authorization.provisional_prerequisites != basis.provisional_prerequisites
        })
    {
        moved.push(Moved::Preparation);
    }

    let prior_head = format!("{} ({})", prior.approved_patchset_id, prior.approved_head);
    match &facts.approved {
        Some(approved)
            if approved.patchset_id == prior.approved_patchset_id
                && approved.head == prior.approved_head => {}
        Some(approved) => moved.push(Moved::ApprovedHead {
            from: prior_head,
            to: format!("{} ({})", approved.patchset_id, approved.head),
        }),
        None => moved.push(Moved::ApprovedHead {
            from: prior_head,
            to: "no patchset".to_string(),
        }),
    }

    if let Ok(revision) = &facts.target_revision {
        if prior.target != facts.target {
            moved.push(Moved::Target {
                from: format!("{} at {}", prior.target, prior.target_revision),
                to: format!("{} at {revision}", facts.target),
            });
        } else if &prior.target_revision != revision {
            moved.push(Moved::Target {
                from: prior.target_revision.clone(),
                to: revision.clone(),
            });
        }
    }

    if let Ok(declarations) = &facts.declarations {
        let before = &prior.authorization.gates;
        let after = &declarations.gates;
        let changed: Vec<String> = before
            .keys()
            .chain(after.keys())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter(|name| before.get(*name) != after.get(*name))
            .cloned()
            .collect();
        if !changed.is_empty() {
            moved.push(Moved::Gates { changed });
        }
        if prior.authorization.budget_rules != declarations.budget_rules {
            moved.push(Moved::Gates {
                changed: vec!["[budget]".into()],
            });
        }
        if prior.authorization.policy != declarations.policy {
            moved.push(Moved::Policy);
        }
    }

    let prior_approval = approval_label(
        prior.authorization.verdict_event_id.as_deref(),
        prior.authorization.external_verdict.as_ref(),
        prior.authorization.audit_debt_event_id.as_deref(),
    );
    let fresh_approval = approval_label(
        facts.approval.verdict_event_id.as_deref(),
        facts.approval.external_verdict.as_ref(),
        facts.approval.audit_debt_event_id.as_deref(),
    );
    if prior_approval != fresh_approval {
        moved.push(Moved::Approval {
            from: prior_approval,
            to: fresh_approval,
        });
    }
    moved
}

fn approval_label(
    verdict: Option<&str>,
    external: Option<&ExternalVerdictBasis>,
    debt: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(verdict) = verdict {
        parts.push(format!("verdict {verdict}"));
    }
    if let Some(external) = external {
        parts.push(format!("external verdict {}", external.event_id));
    }
    if let Some(debt) = debt {
        parts.push(format!("debt {debt}"));
    }
    if parts.is_empty() {
        "nothing".to_string()
    } else {
        parts.join(" with ")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Authoritative,
    Provisional,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionalCompletion {
    pub event_id: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionalPlan {
    pub publication_target: String,
    pub staging_branch: String,
    pub staging_before: String,
    pub approved: Approved,
    pub evaluated_tree: String,
    pub recipient: crate::model::ProvisionalRecipient,
    pub authorization: AuthorizationBasis,
    pub reuse: Option<ProvisionalCompletion>,
}
impl IntegrationPlan {
    pub fn of_provisional(change: &str, plan: &ProvisionalPlan) -> Self {
        Self {
            schema: PLAN_SCHEMA.into(),
            mode: Mode::Provisional,
            provisional_prerequisites: plan.authorization.provisional_prerequisites.clone(),
            change_id: change.into(),
            publication_target: plan.publication_target.clone(),
            staging_destination: Some(plan.staging_branch.clone()),
            recipient: Some(plan.recipient.clone()),
            reuse_event_id: plan.reuse.as_ref().map(|reuse| reuse.event_id.clone()),
            reuse_commit: plan.reuse.as_ref().map(|reuse| reuse.commit.clone()),
            records: "change-provisionally-integrated".into(),
            target: plan.staging_branch.clone(),
            target_revision: plan.staging_before.clone(),
            approved_patchset_id: plan.approved.patchset_id.clone(),
            approved_head: plan.approved.head.clone(),
            merge_commit: plan.reuse.is_none(),
            shape: Some(if plan.reuse.is_some() {
                crate::model::IntegrationShape::AlreadyContained
            } else {
                crate::model::IntegrationShape::Merge
            }),
            evaluated_tree: Some(plan.evaluated_tree.clone()),
            authorization: plan.authorization.clone(),
            debt: None,
            auto_trailers: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD_TARGET: &str = "1111111111111111111111111111111111111111";
    const NEW_TARGET: &str = "2222222222222222222222222222222222222222";
    const HEAD: &str = "3333333333333333333333333333333333333333";
    const TREE: &str = "4444444444444444444444444444444444444444";

    fn policy() -> NormalizedPolicy {
        NormalizedPolicy {
            replica: Default::default(),
            forbid_self_approval: false,
            require_declared_actor: false,
            provenance_git_identity: "shared".to_string(),
            declared_by: BTreeMap::new(),
        }
    }

    fn gates() -> BTreeMap<String, NormalizedGate> {
        BTreeMap::from([(
            "build".to_string(),
            NormalizedGate {
                concurrent: false,
                concurrent_acceptance: None,
                coverage_identity: None,
                paths: Vec::new(),
                inert: Vec::new(),
                budget_ms: None,
                budget_sources: Vec::new(),
                budget_mode: None,
                budget_mode_sources: Vec::new(),
                events: Vec::new(),
                selector: None,
                command: "make build".to_string(),
                profiles: Vec::new(),
                timeout: None,
                binds: crate::gates::Binding::Tree,
                declared_by: vec!["project".to_string()],
            },
        )])
    }

    fn basis() -> AuthorizationBasis {
        AuthorizationBasis {
            replayed_approval: None,
            reviewed_with_findings: None,
            budget_rules: None,
            selected_verdict_provenance: None,
            verdict_event_id: Some("verdict-1".to_string()),
            external_verdict: None,
            gate_evidence: BTreeMap::from([("build".to_string(), "evidence-1".to_string())]),
            gate_budget_authorizations: BTreeMap::new(),
            prerequisites: Vec::new(),
            provisional_prerequisites: Vec::new(),
            blocking_findings: Vec::new(),
            holds: Vec::new(),
            gates: gates(),
            policy: policy(),
            danger: None,
            audit_debt_event_id: None,
            verdict_provisional: None,
        }
    }

    fn checkout() -> TargetCheckout {
        TargetCheckout {
            path: PathBuf::from("/checkout"),
            switch_from: None,
        }
    }

    /// Facts that authorize a clean merge of `HEAD` into `main` at
    /// `OLD_TARGET`.
    fn ready() -> IntegrationFacts {
        IntegrationFacts {
            mode: Mode::Authoritative,
            mode_refusal: None,
            publication_target: "main".into(),
            recipient: None,
            completed_provisional: None,
            lifecycle_allows_integration: true,
            shape: Shape::NoFf,
            target_is_ancestor: Ok(true),
            target: "main".to_string(),
            approved: Some(Approved {
                patchset_id: "ps-1".to_string(),
                head: HEAD.to_string(),
            }),
            readiness: Readiness {
                target_revision: Some(OLD_TARGET.into()),
                merged_tree: Some(TREE.into()),
            },
            ready: true,
            approval: Approval {
                verdict_event_id: Some("verdict-1".to_string()),
                ..Approval::default()
            },
            declarations: Ok(Declarations {
                budget_rules: None,
                gates: gates(),
                policy: policy(),
            }),
            basis: Ok(basis()),
            confirmation: Ok(Confirmation {
                readiness: Readiness {
                    target_revision: Some(OLD_TARGET.into()),
                    merged_tree: Some(TREE.into()),
                },
                ready: true,
                basis: Ok(basis()),
            }),
            contribution: Ok(None),
            checkout: Ok(checkout()),
            tracked_dirt: Ok(false),
            target_revision: Ok(OLD_TARGET.to_string()),
            evaluated_tree: Ok(Some(TREE.to_string())),
            write_collisions: Ok(Vec::new()),
            untouched: Ok(Vec::new()),
            already_contained: Ok(false),
        }
    }

    /// The plan a dry run over [`ready`] prints.
    fn prior() -> IntegrationPlan {
        let Decision::Merge(plan) = decide(ready(), None).decision else {
            panic!("ready facts must plan a merge");
        };
        IntegrationPlan::of_merge("change-1", &plan)
    }

    fn refusal(facts: IntegrationFacts) -> Refusal {
        match decide(facts, None).decision {
            Decision::Refused(refusal) => refusal,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn ready_facts_plan_a_merge_of_the_approved_head_at_the_observed_target() {
        let outcome = decide(ready(), None);
        let Decision::Merge(plan) = outcome.decision else {
            panic!("expected a merge plan");
        };
        assert_eq!(plan.target, "main");
        assert_eq!(plan.old_target, OLD_TARGET);
        assert_eq!(plan.approved.head, HEAD);
        assert_eq!(plan.evaluated_tree.as_deref(), Some(TREE));
        assert!(plan.merge_commit);
        assert_eq!(plan.authorization, basis());
        assert!(outcome.moved.is_empty());
    }

    #[test]
    fn fast_forward_plan_binds_the_observed_target_and_approved_tree() {
        let facts = IntegrationFacts {
            shape: Shape::FfOnly,
            ..ready()
        };
        let Decision::Merge(plan) = decide(facts, None).decision else {
            panic!("expected integration");
        };
        assert_eq!(plan.shape, crate::model::IntegrationShape::FastForward);
        assert!(!plan.merge_commit);
        assert_eq!(plan.old_target, OLD_TARGET);
        assert_eq!(plan.approved.head, HEAD);
        assert_eq!(plan.evaluated_tree.as_deref(), Some(TREE));
        assert_eq!(plan.authorization, basis());
        assert_eq!(
            IntegrationPlan::of_merge("change-1", &plan).shape,
            Some(crate::model::IntegrationShape::FastForward)
        );
    }

    #[test]
    fn fast_forward_divergence_refuses_even_before_readiness() {
        let facts = IntegrationFacts {
            shape: Shape::FfOnly,
            target_is_ancestor: Ok(false),
            ready: false,
            ..ready()
        };
        assert!(matches!(refusal(facts), Refusal::Diverged));
    }

    /// Claim: a change its lifecycle does not let integrate is refused as not
    /// ready even when a fast-forward-only target has also diverged. Rejects
    /// reporting divergence, which a rebase could clear, in place of the
    /// standing lifecycle refusal.
    #[test]
    fn lifecycle_refusal_precedes_fast_forward_divergence() {
        let facts = IntegrationFacts {
            lifecycle_allows_integration: false,
            shape: Shape::FfOnly,
            target_is_ancestor: Ok(false),
            ready: false,
            ..ready()
        };
        assert!(matches!(refusal(facts), Refusal::NotReady));
    }

    #[test]
    fn an_already_contained_head_plans_no_merge_commit() {
        let facts = IntegrationFacts {
            already_contained: Ok(true),
            ..ready()
        };
        let Decision::Merge(plan) = decide(facts, None).decision else {
            panic!("expected a merge plan");
        };
        assert!(!plan.merge_commit);
        assert_eq!(plan.old_target, OLD_TARGET);
    }

    #[test]
    fn a_contributed_change_plans_ready_to_send_before_any_checkout_fact() {
        let facts = IntegrationFacts {
            contribution: Ok(Some(Contribution::default())),
            checkout: Err(anyhow!("no worktree has \"main\" checked out")),
            ..ready()
        };
        let Decision::ReadyToSend(send) = decide(facts, None).decision else {
            panic!("expected ready to send");
        };
        assert_eq!(send.approved.head, HEAD);
        assert_eq!(send.target_revision, OLD_TARGET);
    }

    #[test]
    fn readiness_refuses_before_any_later_fact_is_consulted() {
        let facts = IntegrationFacts {
            ready: false,
            basis: Err(anyhow!("nothing authorizes the merged patchset")),
            checkout: Err(anyhow!("no worktree")),
            ..ready()
        };
        assert!(matches!(refusal(facts), Refusal::NotReady));
    }

    /// Claim: integration refuses, saying nothing was written, when its
    /// confirming second reading finds the authorization basis moved or the
    /// change no longer ready. Rejects integrating on the first reading's
    /// basis.
    #[test]
    fn a_basis_the_second_reading_disagrees_with_refuses() {
        let mut moved_basis = basis();
        moved_basis.policy.forbid_self_approval = true;
        let differs = IntegrationFacts {
            confirmation: Ok(Confirmation {
                readiness: Readiness {
                    target_revision: Some(OLD_TARGET.into()),
                    merged_tree: Some(TREE.into()),
                },
                ready: true,
                basis: Ok(moved_basis),
            }),
            ..ready()
        };
        assert!(matches!(refusal(differs), Refusal::ConfigurationMoved));
        let unready = IntegrationFacts {
            confirmation: Ok(Confirmation {
                readiness: Readiness {
                    target_revision: Some(OLD_TARGET.into()),
                    merged_tree: Some(TREE.into()),
                },
                ready: false,
                basis: Ok(basis()),
            }),
            ..ready()
        };
        let refused = refusal(unready);
        assert!(matches!(refused, Refusal::ConfigurationMoved));
        assert!(refused.to_string().contains("nothing was written"));
    }

    /// Claim: a fact integration cannot observe, such as the target's checkout
    /// or what authorizes the merged patchset, refuses with that fact's own
    /// error. Rejects treating an unreadable fact as satisfied or reporting it
    /// as a different refusal.
    #[test]
    fn an_unobservable_fact_refuses_with_its_own_error() {
        let facts = IntegrationFacts {
            checkout: Err(anyhow!(
                "no worktree has \"main\" checked out; check it out first"
            )),
            ..ready()
        };
        let refused = refusal(facts);
        assert!(matches!(refused, Refusal::Failed(_)));
        assert!(refused.to_string().contains("check it out first"));
        let unapproved = IntegrationFacts {
            basis: Err(anyhow!("nothing authorizes the merged patchset")),
            ..ready()
        };
        assert!(refusal(unapproved)
            .to_string()
            .contains("nothing authorizes"));
    }

    #[test]
    fn tracked_dirt_in_the_target_checkout_refuses_by_its_own_reason() {
        let facts = IntegrationFacts {
            tracked_dirt: Ok(true),
            ..ready()
        };
        let refused = refusal(facts);
        assert!(matches!(refused, Refusal::TrackedDirt { .. }));
        assert!(refused
            .to_string()
            .contains("carries tracked modifications"));
    }

    #[test]
    fn a_write_over_an_untracked_path_refuses_naming_it() {
        let facts = IntegrationFacts {
            write_collisions: Ok(vec!["notes.txt".to_string()]),
            ..ready()
        };
        let refused = refusal(facts);
        assert!(matches!(refused, Refusal::WriteCollision { .. }));
        assert!(refused
            .to_string()
            .ends_with("untracked or ignored: notes.txt"));
    }

    #[test]
    fn the_checkout_guards_word_a_refusal_the_same_for_every_caller() {
        let checkout = Path::new("/repo");
        assert!(guard_tracked_dirt(checkout, false).is_ok());
        assert_eq!(
            guard_tracked_dirt(checkout, true).unwrap_err().to_string(),
            "worktree /repo carries tracked modifications, staged or unstaged; commit the work in progress or copy it aside first"
        );
        assert!(guard_writes(checkout, Vec::new()).is_ok());
        let collisions = vec!["notes.txt".to_string(), "out/".to_string()];
        assert_eq!(
            guard_writes(checkout, collisions).unwrap_err().to_string(),
            "the update would write over paths the worktree /repo holds untracked or ignored: \
             notes.txt, out/"
        );
    }

    #[test]
    fn an_unchanged_prior_basis_moves_nothing() {
        let outcome = decide(ready(), Some(&prior()));
        assert!(outcome.moved.is_empty());
        assert_eq!(describe_moved(&outcome.moved), None);
    }

    #[test]
    fn a_moved_target_is_named_without_changing_a_permitting_decision() {
        let mut facts = ready();
        facts.target_revision = Ok(NEW_TARGET.to_string());
        facts.readiness.target_revision = Some(NEW_TARGET.to_string());
        facts
            .confirmation
            .as_mut()
            .unwrap()
            .readiness
            .target_revision = Some(NEW_TARGET.to_string());
        let outcome = decide(facts, Some(&prior()));
        assert!(matches!(outcome.decision, Decision::Merge(_)));
        assert_eq!(
            outcome.moved,
            vec![Moved::Target {
                from: OLD_TARGET.to_string(),
                to: NEW_TARGET.to_string(),
            }]
        );
        assert_eq!(
            describe_moved(&outcome.moved).unwrap(),
            format!("the target you checked moved from {OLD_TARGET} to {NEW_TARGET}")
        );
    }

    #[test]
    fn a_moved_target_is_named_beside_a_refusal_it_does_not_cause() {
        let facts = IntegrationFacts {
            ready: false,
            target_revision: Ok(NEW_TARGET.to_string()),
            ..ready()
        };
        let outcome = decide(facts, Some(&prior()));
        assert!(matches!(
            outcome.decision,
            Decision::Refused(Refusal::NotReady)
        ));
        assert!(matches!(outcome.moved.as_slice(), [Moved::Target { .. }]));
    }

    #[test]
    fn moved_gate_and_policy_declarations_are_named() {
        let mut changed_gates = gates();
        changed_gates.get_mut("build").unwrap().command = "make release".to_string();
        changed_gates.insert(
            "lint".to_string(),
            NormalizedGate {
                concurrent: false,
                concurrent_acceptance: None,
                coverage_identity: None,
                paths: Vec::new(),
                inert: Vec::new(),
                budget_ms: None,
                budget_sources: Vec::new(),
                budget_mode: None,
                budget_mode_sources: Vec::new(),
                events: Vec::new(),
                selector: None,
                command: "make lint".to_string(),
                profiles: Vec::new(),
                timeout: None,
                binds: crate::gates::Binding::Tree,
                declared_by: Vec::new(),
            },
        );
        let mut changed_policy = policy();
        changed_policy.forbid_self_approval = true;
        let facts = IntegrationFacts {
            declarations: Ok(Declarations {
                budget_rules: None,
                gates: changed_gates,
                policy: changed_policy,
            }),
            ..ready()
        };
        let outcome = decide(facts, Some(&prior()));
        assert!(matches!(
            outcome.decision,
            Decision::Refused(Refusal::ConfigurationMoved)
        ));
        assert_eq!(
            outcome.moved,
            vec![
                Moved::Gates {
                    changed: vec!["build".to_string(), "lint".to_string()],
                },
                Moved::Policy,
            ]
        );
    }

    /// Claim: a gate whose binding alone changed since the plan is named as
    /// moved. Rejects a comparison that reads every gate as tree-bound.
    #[test]
    fn a_changed_gate_binding_is_named() {
        let mut rebound = gates();
        rebound.get_mut("build").unwrap().binds = crate::gates::Binding::Commit;
        let facts = IntegrationFacts {
            declarations: Ok(Declarations {
                budget_rules: None,
                gates: rebound,
                policy: policy(),
            }),
            ..ready()
        };
        let outcome = decide(facts, Some(&prior()));
        assert_eq!(
            outcome.moved,
            vec![Moved::Gates {
                changed: vec!["build".to_string()],
            }]
        );
    }

    fn debt_plan(disposition: DebtDisposition, event_id: Option<&str>) -> PlannedDebt {
        PlannedDebt {
            disposition,
            kind: crate::model::DebtMissing::NothingRead,
            reason: "review owed".to_string(),
            patchset_id: Some("ps-1".to_string()),
            event_id: event_id.map(str::to_string),
            ineligible: None,
            importance: None,
        }
    }

    fn facts_declaring(debt: &str) -> IntegrationFacts {
        let mut facts = ready();
        facts.approval = Approval {
            verdict_event_id: None,
            verdict_provisional: None,
            external_verdict: None,
            audit_debt_event_id: Some(debt.to_string()),
        };
        facts
    }

    #[test]
    fn a_planned_declaration_is_not_a_moved_approval_once_it_is_written() {
        let mut planned = prior();
        planned.authorization.verdict_event_id = None;
        planned.debt = Some(debt_plan(DebtDisposition::WouldDeclare, None));
        let basis = planned.after_declaring(Some("DEBT-EVENT"));
        let outcome = decide(facts_declaring("DEBT-EVENT"), Some(&basis));
        assert!(outcome.moved.is_empty(), "{:?}", outcome.moved);
    }

    #[test]
    fn a_debt_other_than_the_one_written_is_a_moved_approval() {
        let mut planned = prior();
        planned.authorization.verdict_event_id = None;
        planned.debt = Some(debt_plan(DebtDisposition::WouldDeclare, None));
        let basis = planned.after_declaring(Some("OWN"));
        let outcome = decide(facts_declaring("OTHER"), Some(&basis));
        assert!(matches!(outcome.moved.as_slice(), [Moved::Approval { .. }]));
    }

    #[test]
    fn a_declaration_reused_instead_of_written_is_a_moved_approval() {
        let mut planned = prior();
        planned.authorization.verdict_event_id = None;
        planned.debt = Some(debt_plan(DebtDisposition::WouldDeclare, None));
        let basis = planned.after_declaring(None);
        let outcome = decide(facts_declaring("EXISTING"), Some(&basis));
        assert!(matches!(outcome.moved.as_slice(), [Moved::Approval { .. }]));
    }

    #[test]
    fn a_debt_already_in_the_ledger_moving_is_a_moved_approval() {
        let mut planned = prior();
        planned.authorization.verdict_event_id = None;
        planned.authorization.audit_debt_event_id = Some("OLD-DEBT".to_string());
        planned.debt = Some(debt_plan(
            DebtDisposition::AlreadyDeclared,
            Some("OLD-DEBT"),
        ));
        let outcome = decide(facts_declaring("DEBT-EVENT"), Some(&planned));
        assert!(matches!(outcome.moved.as_slice(), [Moved::Approval { .. }]));
    }

    #[test]
    fn a_planned_debt_reads_as_what_the_execution_would_write() {
        let mut debt = debt_plan(DebtDisposition::WouldDeclare, None);
        assert_eq!(
            debt.describe(),
            vec!["would declare debt for ps-1 (nothing-read): review owed"]
        );
        debt.disposition = DebtDisposition::AlreadyDeclared;
        debt.event_id = Some("EV".to_string());
        assert_eq!(
            debt.describe(),
            vec!["debt already declared for ps-1 (nothing-read): review owed; event EV"]
        );
    }

    #[test]
    fn a_moved_head_and_a_withdrawn_approval_are_named() {
        let facts = IntegrationFacts {
            ready: false,
            approved: Some(Approved {
                patchset_id: "ps-2".to_string(),
                head: NEW_TARGET.to_string(),
            }),
            approval: Approval::default(),
            ..ready()
        };
        let outcome = decide(facts, Some(&prior()));
        assert_eq!(
            outcome.moved,
            vec![
                Moved::ApprovedHead {
                    from: format!("ps-1 ({HEAD})"),
                    to: format!("ps-2 ({NEW_TARGET})"),
                },
                Moved::Approval {
                    from: "verdict verdict-1".to_string(),
                    to: "nothing".to_string(),
                },
            ]
        );
    }

    #[test]
    fn final_destination_declaration_failure_refuses_integration() {
        let facts = IntegrationFacts {
            declarations: Err(anyhow!("destination policy requires a declared actor")),
            ..ready()
        };
        let Decision::Refused(Refusal::Failed(error)) = decide(facts, None).decision else {
            panic!("an unobserved destination cannot authorize integration");
        };
        assert!(error.to_string().contains("declared actor"));
    }

    #[test]
    fn an_unobserved_coordinate_is_not_reported_as_moved() {
        let facts = IntegrationFacts {
            target_revision: Err(anyhow!("target branch unreadable")),
            declarations: Err(anyhow!("destination declarations unreadable")),
            ..ready()
        };
        assert!(decide(facts, Some(&prior())).moved.is_empty());
    }
    /// Invariant I8. Claim: no readiness reading can authorize another destination or merge
    /// tree. Rejects either report's cached coordinates agreeing with itself
    /// while disagreeing with the fresh facts, independently of cache invalidation.
    #[test]
    fn readiness_coordinates_must_match_fresh_observations() {
        let mut accepted = Vec::new();
        for case in ["target", "tree", "confirmed-target", "confirmed-tree"] {
            let mut facts = ready();
            match case {
                "target" => facts.readiness.target_revision = Some("different".into()),
                "tree" => facts.readiness.merged_tree = Some("different".into()),
                "confirmed-target" => {
                    facts
                        .confirmation
                        .as_mut()
                        .unwrap()
                        .readiness
                        .target_revision = Some("different".into())
                }
                _ => {
                    facts.confirmation.as_mut().unwrap().readiness.merged_tree =
                        Some("different".into())
                }
            }
            if !matches!(
                decide(facts, None).decision,
                Decision::Refused(Refusal::ConfigurationMoved)
            ) {
                accepted.push(case);
            }
        }
        assert!(
            accepted.is_empty(),
            "mismatched readiness accepted: {accepted:?}"
        );
    }

    /// Claim: an error raised while the destination moved is reported with
    /// the move and keeps its own text. Rejects a refusal that names only
    /// missing evidence, and one that drops a destination policy error.
    #[test]
    fn a_moved_destination_is_named_beside_the_error_it_caused() {
        for cause in [
            "gate unit is green at head with no evidence",
            "the destination requires a declared actor",
        ] {
            let mut facts = ready();
            let confirmation = facts.confirmation.as_mut().unwrap();
            confirmation.readiness.target_revision = Some("different".into());
            confirmation.basis = Err(anyhow!(cause));
            let Decision::Refused(Refusal::Failed(error)) = decide(facts, None).decision else {
                panic!("a failed confirming basis must refuse with its error");
            };
            let text = format!("{error:#}");
            assert!(
                text.contains("target moved") && text.contains(cause),
                "{text}"
            );
        }
        let mut facts = ready();
        facts.confirmation.as_mut().unwrap().basis = Err(anyhow!("unrelated failure"));
        let Decision::Refused(Refusal::Failed(error)) = decide(facts, None).decision else {
            panic!("a failed confirming basis must refuse with its error");
        };
        assert_eq!(format!("{error:#}"), "unrelated failure");
    }
}
