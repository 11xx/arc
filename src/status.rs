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

pub const STATUS_SCHEMA: &str = "arc-status/27";
pub const BLOCKER_STATUS_SCHEMA: &str = "arc-blocker-status/1";

#[derive(Debug, Clone, Serialize)]
pub struct DependencyChangeStatus {
    pub change_id: String,
    pub slug: String,
    pub status: String,
    pub integrated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockerStatus {
    pub schema: &'static str,
    pub blocked: bool,
    /// Status of every declared prerequisite. The historical field name is
    /// retained because orchestrators already consume it from the design spec.
    pub blockers_ready: Vec<DependencyChangeStatus>,
}

/// Whether a gate's passing evidence was ever shown capable of failing.
///
/// A pass alone cannot say. `Discriminating` means the same check was recorded
/// failing at an earlier revision of this change, for a reason predicted
/// before it ran, and this run answers that failure. `Undiscriminated` means
/// no such failure was recorded — the usual case, and not a defect.
///
/// Advisory throughout: nothing here participates in readiness, gate results,
/// or exit codes.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Discrimination {
    Discriminating,
    Undiscriminated,
}

/// Passing gate evidence at the branch head's own tree when readiness is
/// evaluating a different prospective merged tree because the target moved.
/// Additive in `arc-status/27` and `arc-check/4`.
#[derive(Debug, Clone, Serialize)]
pub struct BranchHeadEvidence {
    pub tree: String,
    pub revision: String,
    pub event_id: String,
    pub result: String,
    pub green: bool,
}

#[derive(Debug, Serialize)]
pub struct GateStatus {
    #[serde(skip_serializing_if = "is_false")]
    pub batch_acceptance_missing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_pass: Option<crate::base_pass::Accounting>,
    pub budget: crate::gate_budget::BudgetJudgement,
    pub execution_host: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(flatten)]
    pub timing: crate::verification_timing::VerificationTiming,
    pub command: String,
    /// Policy files that declared this effective gate. Additive in
    /// `arc-status/23`.
    pub declared_by: Vec<String>,
    pub result: String,
    /// Whether eligible passing evidence meets the gate's integration requirement.
    pub green_at_head: bool,
    /// Historical judgement recorded in place of a run; grants no authority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bypass: Option<crate::state::BypassEntry>,
    /// Passing evidence exists at this head, but for a different command than
    /// the gate now declares. Not green: the declaration is the check.
    #[serde(skip_serializing_if = "is_false")]
    pub declaration_changed: bool,
    /// The head evidence for this gate is attested (arc did not run it), so a
    /// lead can apply stricter judgment even though it counts for green-ness.
    pub attested: bool,
    /// The tree this gate's readiness was read at, named only where it is not
    /// the head's own content — that is, where the change is behind its target
    /// and a merge would ship something neither branch committed. Absent means
    /// the head's content is what ships, and the gate answers for it.
    /// Additive in `arc-status/15`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluated_tree: Option<String>,
    /// Passing evidence at the branch head's own tree when `evaluated_tree`
    /// names a different prospective merged tree. Keeps the passed branch-head
    /// tree unambiguous beside the required merged tree without changing
    /// readiness or gate evidence identity. Additive in `arc-status/27` and
    /// `arc-check/4`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_head_evidence: Option<BranchHeadEvidence>,
    /// The revision the counted evidence was recorded at, named only where it
    /// is not the current head. A gate answers for content, so a run against
    /// another commit holding the tree being evaluated answers for this one;
    /// this says which run that was, so a green gate nobody ran at this head
    /// is never mistaken for one that was never keyed at all. A bypass names
    /// the immutable head where its judgement was recorded.
    /// Additive in `arc-status/16`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<String>,
    /// The tree the command ran against, and whether it differed from the
    /// revision's. Absent is unknown, never a claim the tree was clean.
    /// Additive in `arc-status/6`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tested_tree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_dirty: Option<bool>,
    /// Which kind of dirt, so a waiver reason is self-evident at the moment of
    /// waiving. Absent on evidence recorded before the split, which is not the
    /// same as clean. Additive in `arc-status/10`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_dirty_tracked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_dirty_untracked: Option<bool>,
    /// The worktree changed while the command ran, so this evidence describes
    /// no single tree.
    #[serde(skip_serializing_if = "is_false")]
    pub tree_moved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Whether this gate's evidence describes the environment being
    /// evaluated, named only for a gate that declares an environment probe.
    /// Additive in `arc-status/22`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<GateEnvironmentStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
    /// Private diagnostic capture of an executed gate, passing or failing.
    /// Additive in `arc-status/27`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_artifact: Option<crate::verification_output::OutputArtifact>,
    #[serde(skip_serializing_if = "is_false")]
    pub timed_out: bool,
    /// Whether this gate was ever shown capable of failing at this revision.
    /// Absent when the counted evidence is not a pass: discrimination is a
    /// property of a pass, and a failure or a missing run has none to report.
    /// Additive in `arc-status/14`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discrimination: Option<Discrimination>,
    /// The failure that was answered, when one was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub falsification: Option<Falsification>,
    /// The evidence carrying that reference, named only when it is not the
    /// evidence that counts. A rerun at the same revision appends newer
    /// passing evidence without a reference, and the gate stays
    /// discriminating; the two ids then say which run proved what.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discrimination_event_id: Option<String>,
    /// The failure arc derived the counted pass follows. It never sets
    /// `discrimination`, which only a declared falsification does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub falsification_inferred: Option<crate::model::InferredFalsification>,
}

/// Whether a gate's evidence describes the environment being evaluated.
///
/// Present only for a gate that declares an environment probe. Readiness
/// counts the evidence only when the recorded identity equals the one the
/// probe yields in a clean checkout of the content the evidence is looked up
/// at; the identities are opaque, and only equality between them is read.
#[derive(Debug, Clone, Serialize)]
pub struct GateEnvironmentStatus {
    /// The identity recorded on the evidence being counted. Absent when that
    /// evidence carries none, which is evidence written before environments
    /// were recorded or evidence whose probe could not answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// The identity the declared probe yields in a clean checkout of the
    /// evaluated content. Absent on a ledger replay, which observes no
    /// environment, where no such checkout exists, and where the probe could
    /// not answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// The evidence was produced in a different environment, so it does not
    /// answer for this one. A mismatch is reported as inapplicable rather
    /// than missing: the run happened, it just describes somewhere else.
    #[serde(skip_serializing_if = "is_false")]
    pub inapplicable: bool,
    /// The evidence carries no environment identity, so nothing says which
    /// environment produced it. Unknown, not inapplicable: there is no second
    /// identity to compare against.
    #[serde(skip_serializing_if = "is_false")]
    pub unknown: bool,
    /// The declared probe could not be read in that checkout;
    /// the run's exit, overrun, or empty output is named. Every receipt for
    /// the gate is not-green while this holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_failed: Option<String>,
    /// No clean checkout holds the content the evidence is looked up at, so
    /// the probe ran nowhere and nothing was compared. Every receipt for the
    /// gate is not-green while this holds. Additive in `arc-status/27`.
    #[serde(skip_serializing_if = "is_false")]
    pub needs_evaluation: bool,
}

/// A checkout created to hold the content an evaluation reads, removed when
/// dropped.
pub trait EvaluationCheckout {
    fn path(&self) -> &Path;
}

/// Creates a checkout holding exactly the given tree, for a caller allowed to
/// create one.
pub type CreateEvaluationCheckout<'a> = &'a dyn Fn(&str) -> Result<Box<dyn EvaluationCheckout>>;

/// Where a report runs a gate's declared environment probe.
enum ProbeSite<'a> {
    /// A ledger replay observes no environment and takes a recorded identity
    /// at its word.
    Replay,
    /// A live report runs the probe in a clean checkout whose content is the
    /// tree the evidence is looked up at: `invoking` when it holds that tree,
    /// else the change's worktree, else one `create` makes. With none of
    /// them the probe runs nowhere.
    Live {
        invoking: &'a Path,
        create: Option<CreateEvaluationCheckout<'a>>,
    },
}

/// The checkout a report's environment probes run in, resolved once.
enum ProbeSubject {
    Checkout(PathBuf),
    Owned(Box<dyn EvaluationCheckout>),
    Unobservable,
}

impl ProbeSubject {
    fn resolve(site: &ProbeSite<'_>, tree: Option<&str>, state: &ChangeState) -> Result<Self> {
        if gitio::preview::active() {
            return Ok(Self::Unobservable);
        }
        let (ProbeSite::Live { invoking, create }, Some(tree)) = (site, tree) else {
            return Ok(Self::Unobservable);
        };
        let recorded = state
            .worktree
            .as_deref()
            .map(PathBuf::from)
            .filter(|worktree| worktree.exists());
        let holding = std::iter::once(invoking.to_path_buf())
            .chain(recorded)
            .find(|checkout| {
                gitio::commit_tree(checkout, "HEAD").is_ok_and(|head| head == tree)
                    && gitio::is_clean(checkout).unwrap_or(false)
            });
        Ok(match (holding, create) {
            (Some(checkout), _) => Self::Checkout(checkout),
            (None, Some(create)) => Self::Owned(create(tree)?),
            (None, None) => Self::Unobservable,
        })
    }

    fn path(&self) -> Option<&Path> {
        match self {
            Self::Checkout(path) => Some(path),
            Self::Owned(checkout) => Some(checkout.path()),
            Self::Unobservable => None,
        }
    }
}

impl GateStatus {
    /// Why this gate is not green at head, in the caller's terms.
    ///
    /// A gate whose evidence passed but cannot be reused says so here; the
    /// bare result would read `pass` and contradict every readiness check.
    /// `None` means the gate is green.
    pub fn not_green_reason(&self) -> Option<String> {
        if self.green_at_head {
            return None;
        }
        if self.bypass.is_some() {
            return Some(
                "recorded bypass is history and satisfies no gate requirement; run the gate".into(),
            );
        }
        if self.batch_acceptance_missing {
            return Some("concurrent batch acceptance is not current on this store and host; run the gate alone or measure the current batch".into());
        }
        if self.result == "pass" && !self.timed_out {
            if let Some(reason) = self.budget.reason(
                &self.timing,
                self.execution_host.as_deref().unwrap_or("unrecorded"),
            ) {
                return Some(reason);
            }
        }
        // Before the provenance checks: this evidence may be perfectly good
        // provenance for a command the gate no longer declares, and saying
        // its tree was unrecorded would send the reader to the wrong repair.
        if self.declaration_changed {
            return Some("the gate declaration changed since this evidence was recorded".into());
        }
        // An environment mismatch is a fact about where the run happened, not
        // about its provenance on this checkout, so it is reported first.
        if let Some(environment) = &self.environment {
            if environment.unknown {
                return Some(
                    "the evidence records no environment identity, so no environment can be \
                     said to have produced it"
                        .into(),
                );
            }
            if environment.inapplicable {
                return Some(format!(
                    "the evidence was produced in environment {} but the declared probe yields \
                     {} for the content being evaluated",
                    environment.evidence.as_deref().unwrap_or("unknown"),
                    environment.current.as_deref().unwrap_or("unknown")
                ));
            }
            if let Some(failure) = &environment.probe_failed {
                return Some(format!(
                    "the declared environment probe could not be read here: {failure}"
                ));
            }
            if environment.needs_evaluation {
                return Some(match &self.evaluated_tree {
                    Some(tree) => format!(
                        "no clean checkout holds the merged tree {tree}, so the declared \
                         environment probe ran nowhere; arc land evaluates it in a \
                         checkout of its own"
                    ),
                    None => "no clean checkout holds the head's tree, so the declared \
                             environment probe ran nowhere; run this from the change's worktree \
                             with its head checked out and clean, or arc land evaluates it \
                             in a checkout of its own"
                        .into(),
                });
            }
        }
        Some(
            match self.result.as_str() {
                "pending" if self.evaluated_tree.is_some() => "no evidence at the merged tree",
                "pending" => "no evidence at head",
                "fail" => "the gate failed",
                "not-admitted" => {
                    "the gate was not admitted before any check ran, so nothing was evaluated; rerun it"
                }
                _ if self.tree_moved => "the worktree changed while the gate ran",
                _ if self.worktree_dirty == Some(true) => {
                    "evidence recorded on a dirty worktree, so no checkout of this revision \
                     reproduces it"
                }
                // Local evidence with a retained tree but no recorded
                // cleanliness cannot establish whether the tree was clean.
                _ if self.tested_tree.is_some() => "the worktree's cleanliness was not recorded",
                _ => "the tested tree was not recorded, so the evidence has no provenance",
            }
            .into(),
        )
    }

    /// What actually clears this gate, given the state of the worktree now.
    ///
    /// Re-running a gate against a still-dirty tree records the same unusable
    /// evidence, so while the tree is dirty the only step that makes progress
    /// is cleaning it. Once it is clean the stale evidence can only be
    /// replaced by a rerun — the historical dirty flag on evidence already
    /// recorded is not something cleaning can change.
    pub fn clearing_action(&self, worktree_dirty: Option<bool>) -> String {
        if self.green_at_head {
            return "integrate".into();
        }
        if self.result == "pass"
            && !self.timed_out
            && !self.budget.accepted()
            && self.evidence_event_id.is_some()
        {
            return format!("inspect_gate_budget:{}", self.name);
        }
        // While the tree is dirty, no local run can produce evidence that
        // counts — attested evidence carries its own execution context and is
        // unaffected — including a rerun of a gate that failed, and including
        // a gate that failed *because* of the uncommitted file. Cleaning is not claimed to
        // fix a failure; it is the precondition for any run whose result is
        // usable. It also cannot loop where the live tree is known: this reads
        // it, so once the tree is clean the advice becomes the rerun. Where it
        // is unknown — a change with no worktree — the advice is the rerun,
        // and whether such a change can gate at all is its own question.
        if worktree_dirty == Some(true) {
            return format!("clean_worktree:{}", self.name);
        }
        format!("run_gate:{}", self.name)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeStatus {
    pub name: String,
    pub command: String,
    pub brief_version: usize,
    pub baseline_revision: String,
    pub baseline_result: String,
    pub baseline_attested: bool,
    pub final_revision: String,
    pub final_result: String,
    pub final_attested: bool,
    pub discriminating_at_head: bool,
    /// The brief's base is the head under review, so the probe would have to
    /// fail and pass at one revision. No run can discharge it; only a brief
    /// based on the revision the work started from can. Additive in
    /// `arc-status/6`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub undischargeable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budget_sources: Vec<crate::gate_budget::BudgetSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_budget: Option<crate::gate_budget::BudgetJudgement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_budget: Option<crate::gate_budget::BudgetJudgement>,
    /// Canonical progress-series items (`<series-file>:<item>`) this probe covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    /// Repo-relative head files declared on the probe to overlay onto base
    /// during baseline execution. Additive in `arc-status/27`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_paths: Vec<String>,
    /// Repo-relative paths actually overlaid from head onto the baseline
    /// scratch checkout for the latest baseline run. Additive in `arc-status/27`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baseline_overlaid_paths: Vec<String>,
    /// Why the latest baseline run was recorded as inconclusive (`zero-tests`
    /// or `base-compile-error`), preventing discrimination. Additive in
    /// `arc-status/27`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_inconclusive_reason: Option<String>,
    #[serde(skip)]
    pub declared_budget_ms: Option<u64>,
    #[serde(skip)]
    pub declared_timeout_seconds: Option<u64>,
    #[serde(skip)]
    pub baseline_timeout_failure: Option<ProbeTimeoutFailure>,
    #[serde(skip)]
    pub final_timeout_failure: Option<ProbeTimeoutFailure>,
}

/// Why a recorded probe run fails the timeout constraint in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeTimeoutFailure {
    /// The command itself timed out when executed.
    TimedOut,
    /// The recorded duration exceeds the live effective `timeout_seconds`.
    ExceededLiveTimeout { run_ms: u64, timeout_seconds: u64 },
    /// A live effective `timeout_seconds` applies, and the receipt has no measured duration.
    UnmeasuredForTimeout { timeout_seconds: u64 },
}

/// Judge a probe run's recorded timeout flag and duration against the live
/// effective `timeout_seconds`. A timed-out run never discharges, and under a
/// live timeout a receipt requires a measured `run_ms <= timeout_seconds * 1000`.
pub(crate) fn probe_timeout_failure(
    timed_out: bool,
    run_ms: Option<u64>,
    timeout_seconds: Option<u64>,
) -> Option<ProbeTimeoutFailure> {
    if timed_out {
        return Some(ProbeTimeoutFailure::TimedOut);
    }
    let timeout_seconds = timeout_seconds?;
    match run_ms {
        Some(run_ms) if u128::from(run_ms) > u128::from(timeout_seconds) * 1000 => {
            Some(ProbeTimeoutFailure::ExceededLiveTimeout {
                run_ms,
                timeout_seconds,
            })
        }
        Some(_) => None,
        None => Some(ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds }),
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A standing local progress-series item linked to a change that requires
/// proof (`proof = required`) and is not covered by a discriminating
/// acceptance probe on the current patchset's brief.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnprovedItem {
    pub series: String,
    pub topic: String,
    pub item: String,
    pub title: String,
}

/// Whether a probe's bound `items` list covers `(series_file, series_topic, item_id)`.
pub(crate) fn probe_covers_item(
    probe_items: &[String],
    series_file: &str,
    series_topic: &str,
    item_id: &str,
) -> bool {
    let canonical = format!("{series_file}:{item_id}");
    let by_topic = format!("{series_topic}:{item_id}");
    probe_items
        .iter()
        .any(|r| r == &canonical || r == &by_topic)
}

/// Whether a probe declared on a brief based at `base` can discharge at a
/// patchset whose head is `head`. It cannot when the base and the head are one
/// revision, or when the brief predates base revisions and there is no
/// revision to fail at — `verify --probe-phase baseline` refuses that outright.
pub fn probe_base_dischargeable(base: Option<&str>, head: &str) -> bool {
    base.is_some_and(|base| !base.is_empty() && base != head)
}

/// Structured survival judgment for a commit-bound `resolved` disposition
/// against the change's current head. Additive in `arc-status/27` and
/// `arc-findings/3`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResolutionSurvival {
    /// One of `"contained"`, `"carried_by_patch_id"`, `"not_in_head"`,
    /// `"reverted"`, or `"unverified"`.
    pub outcome: &'static str,
    /// Whether the commit-bound resolution survives at the current head.
    pub survives: bool,
    /// The commit recorded on the disposition (after following recorded rewrites).
    pub recorded_commit: String,
    /// The commit in the current head carrying the fix (same as `recorded_commit`
    /// when contained, or the matching patch-id commit when carried across rebase).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_commit: Option<String>,
    /// The commit in history that reverted or ambiguously rewrote the fix, when
    /// the resolution did not survive and a culprit commit was identified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalidated_by: Option<String>,
    /// Human-readable explanation when the resolution did not survive or was
    /// carried across rebase by patch-id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How a finding's cited resolution commit relates to the change's current head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionCommitStatus {
    /// No commit was cited on the disposition, or the finding is not resolved.
    Unbound,
    /// The cited commit (after following recorded rewrites) is an ancestor of
    /// `head` and its fix survives at `head`.
    Contained(String),
    /// The cited commit is not an ancestor of `head`, but a commit in
    /// `base..head` carries the exact same Git patch-id and its fix survives
    /// at `head`.
    CarriedByPatchId { recorded: String, carried: String },
    /// The cited commit (or its patch-id-carried successor) appears in history
    /// but was reverted before `head`.
    RevertedInHead {
        recorded: String,
        commit: String,
        reverted_by: Option<String>,
    },
    /// The original change cannot be verified at `head` (for example, a later
    /// commit rewrote the fixing site ambiguously or history could not be
    /// projected).
    UnverifiedAtHead {
        recorded: String,
        commit: String,
        invalidated_by: Option<String>,
    },
    /// The cited commit is neither an ancestor of `head` nor carried by patch-id
    /// in `base..head`.
    NotInHead(String),
}

fn short_commit_sha(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

impl ResolutionCommitStatus {
    /// Whether this status leaves the finding open at `head`.
    pub fn leaves_open(&self) -> bool {
        matches!(
            self,
            Self::NotInHead(_) | Self::RevertedInHead { .. } | Self::UnverifiedAtHead { .. }
        )
    }

    /// Canonical human-readable explanation for non-surviving resolutions and
    /// patch-id-carried rebase matches, shared across `status`, `check`,
    /// `show`, `findings`, `review`, and `diff`.
    pub fn reason_summary(&self) -> Option<String> {
        match self {
            Self::Unbound | Self::Contained(_) => None,
            Self::CarriedByPatchId { recorded, carried } => Some(format!(
                "resolution commit {} carried to {} by patch-id",
                short_commit_sha(recorded),
                short_commit_sha(carried),
            )),
            Self::NotInHead(commit) => Some(format!(
                "resolution commit {} not in head (dropped or patch altered)",
                short_commit_sha(commit),
            )),
            Self::RevertedInHead {
                recorded,
                commit,
                reverted_by,
            } => {
                let target = if recorded != commit {
                    format!(
                        "{} (carried from {})",
                        short_commit_sha(commit),
                        short_commit_sha(recorded),
                    )
                } else {
                    short_commit_sha(commit).to_string()
                };
                match reverted_by.as_deref() {
                    Some(by) => Some(format!(
                        "resolution commit {target} was reverted before head at {}",
                        short_commit_sha(by),
                    )),
                    None => Some(format!(
                        "resolution commit {target} was reverted before head"
                    )),
                }
            }
            Self::UnverifiedAtHead {
                recorded,
                commit,
                invalidated_by,
            } => {
                let target = if recorded != commit {
                    format!(
                        "{} (carried from {})",
                        short_commit_sha(commit),
                        short_commit_sha(recorded),
                    )
                } else {
                    short_commit_sha(commit).to_string()
                };
                match invalidated_by.as_deref() {
                    Some(by) => Some(format!(
                        "cannot verify resolution commit {target} at head; rewritten at {}",
                        short_commit_sha(by),
                    )),
                    None => Some(format!("cannot verify resolution commit {target} at head")),
                }
            }
        }
    }

    /// Structured JSON survival projection for commit-bound `resolved`
    /// dispositions. Returns `None` for unbound resolutions.
    pub fn to_survival(&self) -> Option<ResolutionSurvival> {
        match self {
            Self::Unbound => None,
            Self::Contained(commit) => Some(ResolutionSurvival {
                outcome: "contained",
                survives: true,
                recorded_commit: commit.clone(),
                effective_commit: Some(commit.clone()),
                invalidated_by: None,
                reason: None,
            }),
            Self::CarriedByPatchId { recorded, carried } => Some(ResolutionSurvival {
                outcome: "carried_by_patch_id",
                survives: true,
                recorded_commit: recorded.clone(),
                effective_commit: Some(carried.clone()),
                invalidated_by: None,
                reason: self.reason_summary(),
            }),
            Self::NotInHead(commit) => Some(ResolutionSurvival {
                outcome: "not_in_head",
                survives: false,
                recorded_commit: commit.clone(),
                effective_commit: None,
                invalidated_by: None,
                reason: self.reason_summary(),
            }),
            Self::RevertedInHead {
                recorded,
                commit,
                reverted_by,
            } => Some(ResolutionSurvival {
                outcome: "reverted",
                survives: false,
                recorded_commit: recorded.clone(),
                effective_commit: Some(commit.clone()),
                invalidated_by: reverted_by.clone(),
                reason: self.reason_summary(),
            }),
            Self::UnverifiedAtHead {
                recorded,
                commit,
                invalidated_by,
            } => Some(ResolutionSurvival {
                outcome: "unverified",
                survives: false,
                recorded_commit: recorded.clone(),
                effective_commit: Some(commit.clone()),
                invalidated_by: invalidated_by.clone(),
                reason: self.reason_summary(),
            }),
        }
    }
}

/// The current head revision used to evaluate commit-bound finding resolutions
/// for `state`. Matches `build_at_with_shape` so `status`, `check`, `show`,
/// `findings`, and `review` always judge against the exact same revision.
pub(crate) fn current_head_for_finding_survival(cwd: &Path, state: &ChangeState) -> Option<String> {
    if state.is_closed() {
        None
    } else {
        gitio::branch_head(cwd, &state.branch).ok()
    }
}

/// Authoritative finding status combining ledger dispositions with Git
/// resolution-commit survival at the current head.
pub(crate) fn effective_finding_status(
    finding: &crate::state::FindingState,
    resolution: Option<&ResolutionCommitStatus>,
) -> String {
    if resolution.is_some_and(ResolutionCommitStatus::leaves_open) {
        return "open".into();
    }
    finding
        .effective_status()
        .map(|s| format!("{s:?}").to_lowercase())
        .unwrap_or_else(|| {
            if finding.contested() {
                "contested".into()
            } else {
                "open".into()
            }
        })
}

/// Authoritative openness check for views that filter to unresolved findings
/// (such as SARIF and `arc diff`), agreeing with `effective_finding_status`.
pub(crate) fn finding_currently_open(
    finding: &crate::state::FindingState,
    resolution: Option<&ResolutionCommitStatus>,
) -> bool {
    !finding.currently_released()
        || (finding.after_integration_tips().is_empty()
            && resolution.is_some_and(ResolutionCommitStatus::leaves_open))
}

#[derive(Debug, Serialize)]
pub struct FindingSummary {
    pub id: String,
    pub blocking: bool,
    pub severity: crate::model::Severity,
    pub summary: String,
    pub status: String,
    pub contested: bool,
    /// What the finding actually says, and where. A one-line summary is enough
    /// to count findings and not enough to act on one, which is the position a
    /// reader inheriting a change is in. Additive in `arc-status/6`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<crate::model::Anchor>,
    /// The patchset the finding was filed against. A finding predating the
    /// patchset under review is a different kind of fact from one filed
    /// against it, and the count alone cannot tell them apart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patchset_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<crate::model::FindingTag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferral: Option<crate::model::FindingDeferral>,
    pub reported_by: String,
    /// Structured survival judgment for a commit-bound `Resolved` disposition
    /// against the current head and `base..head` patch-ids. Additive in
    /// `arc-status/27`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_survival: Option<ResolutionSurvival>,
    /// Internal Git-time verification status retained for rendering helpers.
    #[serde(skip)]
    pub resolution_commit_status: Option<ResolutionCommitStatus>,
}

impl FindingSummary {
    pub fn unresolved(&self) -> bool {
        !matches!(
            self.status.as_str(),
            "resolved" | "acceptedrisk" | "obsolete" | "deferred"
        )
    }
}

/// Verify each open finding's cited resolution commit against `current_head`
/// and the change's own commit range (`base..head`).
///
/// A `Resolved` disposition citing commit `C1` stands when:
/// - `C1` (already advanced through recorded rewrites) is an ancestor of
///   `current_head`, or
/// - `C1` is a non-merge commit with a non-empty Git patch-id and some
///   non-merge commit `C2` in `base..head` carries that exact patch-id.
///
/// When neither holds, the disposition's cited commit is missing from the
/// change's head (`ResolutionCommitStatus::NotInHead`), leaving the finding
/// open. Range patch-ids are computed lazily only when a cited commit is not
/// already an ancestor of `current_head`.
pub(crate) fn evaluate_finding_resolutions(
    cwd: Option<&Path>,
    state: &ChangeState,
    current_head: Option<&str>,
) -> BTreeMap<String, ResolutionCommitStatus> {
    let mut statuses = BTreeMap::new();
    let (Some(cwd), Some(head)) = (cwd, current_head) else {
        return statuses;
    };
    if state.is_closed() {
        return statuses;
    }
    let mut range_patch_ids: Option<Vec<(String, String)>> = None;
    for finding in state.findings.values() {
        let tips = finding.tips();
        let [tip] = tips.as_slice() else {
            continue;
        };
        if tip.status != crate::model::DispositionStatus::Resolved {
            continue;
        }
        let Some(recorded) = tip.commit.as_deref() else {
            statuses.insert(finding.id.clone(), ResolutionCommitStatus::Unbound);
            continue;
        };
        if gitio::is_ancestor(cwd, recorded, head).unwrap_or(false) {
            statuses.insert(
                finding.id.clone(),
                resolution_at_head(cwd, recorded, recorded, head),
            );
            continue;
        }
        let entries = range_patch_ids
            .get_or_insert_with(|| change_range_patch_ids(cwd, state, head).unwrap_or_default());
        let carried = gitio::commit_exists(cwd, recorded)
            .unwrap_or(false)
            .then(|| {
                let parents = gitio::commit_parents(cwd, recorded).ok()?;
                if parents.len() > 1 {
                    return None;
                }
                let expected_pid = gitio::patch_id(cwd, recorded).ok().flatten()?;
                entries
                    .iter()
                    .rfind(|(_, pid)| pid == &expected_pid)
                    .map(|(commit, _)| commit.clone())
            })
            .flatten();
        match carried {
            Some(carried) => {
                statuses.insert(
                    finding.id.clone(),
                    resolution_at_head(cwd, recorded, &carried, head),
                );
            }
            None => {
                statuses.insert(
                    finding.id.clone(),
                    ResolutionCommitStatus::NotInHead(recorded.to_string()),
                );
            }
        }
    }
    statuses
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FixSurvival {
    Survives,
    Reverted { by: Option<String> },
    Unverified { by: Option<String> },
}

fn resolution_at_head(
    cwd: &Path,
    recorded: &str,
    actual: &str,
    head: &str,
) -> ResolutionCommitStatus {
    match fix_survives_in_head(cwd, actual, head) {
        FixSurvival::Survives if recorded == actual => {
            ResolutionCommitStatus::Contained(actual.to_string())
        }
        FixSurvival::Survives => ResolutionCommitStatus::CarriedByPatchId {
            recorded: recorded.to_string(),
            carried: actual.to_string(),
        },
        FixSurvival::Reverted { by } => ResolutionCommitStatus::RevertedInHead {
            recorded: recorded.to_string(),
            commit: actual.to_string(),
            reverted_by: by,
        },
        FixSurvival::Unverified { by } => ResolutionCommitStatus::UnverifiedAtHead {
            recorded: recorded.to_string(),
            commit: actual.to_string(),
            invalidated_by: by,
        },
    }
}

/// Whether `fix_commit` (already known to be an ancestor of `head`) still
/// survives in `head` rather than having been reverted or partially rolled back
/// by subsequent commits, and which commit in `fix_commit..head` invalidated
/// it when it does not.
///
/// Compares the final tree at `head` directly against `fix_commit` and its
/// pre-fix parent using raw path bytes and zero-context blob-OID diffs:
/// - Any path unchanged between `fix_commit` and `head` survives immediately.
/// - Any path whose `(mode, oid)` returned to its pre-fix state (including
///   deleted additions, restored deletions, mode rollbacks, or single-file
///   rollbacks in a multi-file fix) fails closed as reverted.
/// - For regular text blobs modified again after `fix_commit`, each hunk of
///   `diff -U0 (pre_oid, fix_oid)` is tracked to its aligned region in `head`
///   via `diff -U0 (fix_oid, head_oid)` with left-tightening minimum-displacement
///   anchor relaxation so nearby context edits, unrelated copies of old text
///   elsewhere in the file, and reverts followed by reapplication with adjacent
///   edits are all judged accurately at the affected region.
fn fix_survives_in_head(cwd: &Path, fix_commit: &str, head: &str) -> FixSurvival {
    if fix_commit == head {
        return FixSurvival::Survives;
    }
    let Ok(fix_entries) = gitio::commit_raw_tree_diff(cwd, fix_commit) else {
        return FixSurvival::Unverified { by: None };
    };
    if fix_entries.is_empty() {
        return FixSurvival::Survives;
    }
    let Ok(head_diff_entries) = gitio::raw_tree_diff_between(cwd, fix_commit, head) else {
        return FixSurvival::Unverified { by: None };
    };
    if head_diff_entries.is_empty() {
        return FixSurvival::Survives;
    }
    let head_by_path: std::collections::HashMap<&[u8], (&str, &str)> = head_diff_entries
        .iter()
        .map(|entry| {
            (
                entry.path.as_slice(),
                (entry.new_mode.as_str(), entry.new_oid.as_str()),
            )
        })
        .collect();

    let mut modified_text_entries = Vec::new();
    let mut first_unverified: Option<FixSurvival> = None;
    for entry in &fix_entries {
        let Some(&(head_mode, head_oid)) = head_by_path.get(entry.path.as_slice()) else {
            // Tree entry at `head` is identical to `fix_commit`.
            continue;
        };
        if head_mode == entry.old_mode && head_oid == entry.old_oid {
            let by = find_entry_rollback_commit(cwd, fix_commit, head, entry, false);
            return FixSurvival::Reverted { by };
        }
        if entry.old_mode != "000000"
            && entry.new_mode != "000000"
            && entry.old_mode != entry.new_mode
            && head_mode == entry.old_mode
        {
            let by = find_entry_rollback_commit(cwd, fix_commit, head, entry, true);
            return FixSurvival::Reverted { by };
        }
        // A regular file modified or added by the fix cannot be verified to
        // survive if a later commit deleted it or replaced it with a non-regular
        // entry (for example a symlink or gitlink). Note that deleting a newly
        // added file already returned `Reverted` via the exact rollback check.
        if is_regular_blob_mode(&entry.new_mode) && !is_regular_blob_mode(head_mode) {
            if first_unverified.is_none() {
                let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, _| {
                    !is_regular_blob_mode(mode)
                });
                first_unverified = Some(FixSurvival::Unverified { by });
            }
            continue;
        }
        // A file deleted by the fix cannot be verified to survive if a later
        // commit restored a path entry there with modified content.
        if entry.old_mode != "000000" && entry.new_mode == "000000" && head_mode != "000000" {
            if first_unverified.is_none() {
                let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, _| {
                    mode != "000000"
                });
                first_unverified = Some(FixSurvival::Unverified { by });
            }
            continue;
        }
        // A regular file the fix added, wrote in place of a symlink, or gave
        // another mode, and later emptied (or reduced to whitespace-only when
        // the fix left non-whitespace content) fails closed as reverted rather
        // than silently surviving. No changed lines exist to track in it.
        if (!is_regular_blob_mode(&entry.old_mode) || entry.old_oid == entry.new_oid)
            && is_regular_blob_mode(&entry.new_mode)
            && is_regular_blob_mode(head_mode)
            && head_oid != entry.new_oid
        {
            let (Ok(fix_bytes), Ok(head_bytes)) = (
                gitio::read_blob(cwd, &entry.new_oid),
                gitio::read_blob(cwd, head_oid),
            ) else {
                if first_unverified.is_none() {
                    first_unverified = Some(FixSurvival::Unverified { by: None });
                }
                continue;
            };
            if blob_emptied(&fix_bytes, &head_bytes) {
                let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
                    is_regular_blob_mode(mode)
                        && gitio::read_blob(cwd, oid)
                            .map(|bytes| blob_emptied(&fix_bytes, &bytes))
                            .unwrap_or(false)
                });
                return FixSurvival::Reverted { by };
            }
            continue;
        }
        if is_regular_blob_mode(&entry.old_mode)
            && is_regular_blob_mode(&entry.new_mode)
            && is_regular_blob_mode(head_mode)
            && entry.old_oid != entry.new_oid
            && head_oid != entry.new_oid
        {
            modified_text_entries.push((entry, head_oid));
        }
    }
    if modified_text_entries.is_empty() {
        return first_unverified.unwrap_or(FixSurvival::Survives);
    }

    let Ok(commits) = gitio::range_commits_with_parents(cwd, fix_commit, head) else {
        return FixSurvival::Unverified { by: None };
    };
    let mut edge_diffs: std::collections::HashMap<(String, String), Vec<gitio::RawTreeDiffEntry>> =
        std::collections::HashMap::new();
    for (entry, head_oid) in modified_text_entries {
        match text_blob_survives_along_history(
            cwd,
            fix_commit,
            head,
            entry,
            head_oid,
            &commits,
            &mut edge_diffs,
        ) {
            FixSurvival::Survives => {}
            reverted @ FixSurvival::Reverted { .. } => return reverted,
            unverified @ FixSurvival::Unverified { .. } => {
                if first_unverified.is_none() {
                    first_unverified = Some(unverified);
                }
            }
        }
    }
    first_unverified.unwrap_or(FixSurvival::Survives)
}

fn blob_emptied(fix_bytes: &[u8], head_bytes: &[u8]) -> bool {
    if fix_bytes.is_empty() {
        return false;
    }
    if head_bytes.is_empty() {
        return true;
    }
    !fix_bytes.contains(&0)
        && !head_bytes.contains(&0)
        && !fix_bytes.iter().all(|b| b.is_ascii_whitespace())
        && head_bytes.iter().all(|b| b.is_ascii_whitespace())
}

fn find_entry_rollback_commit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    mode_only: bool,
) -> Option<String> {
    find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
        if mode_only {
            mode == entry.old_mode
        } else {
            mode == entry.old_mode && oid == entry.old_oid
        }
    })
}

fn find_entry_predicate_commit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    predicate: impl Fn(&str, &str) -> bool,
) -> Option<String> {
    let commits = gitio::range_commits_with_parents(cwd, fix_commit, head).ok()?;
    let mut states: std::collections::HashMap<&str, (String, String)> =
        std::collections::HashMap::new();
    let mut culprits: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    states.insert(fix_commit, (entry.new_mode.clone(), entry.new_oid.clone()));
    culprits.insert(fix_commit, None);

    for (commit, parents) in &commits {
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| states.contains_key(parent))
            .collect();
        if reachable.is_empty() {
            continue;
        }
        let Some(&parent) = reachable.first() else {
            continue;
        };
        let diff = gitio::raw_tree_diff_between(cwd, parent, commit).ok()?;
        let (mode, oid) = match diff.iter().find(|e| e.path == entry.path) {
            Some(changed) => (changed.new_mode.clone(), changed.new_oid.clone()),
            None => states[parent].clone(),
        };
        let culprit = if predicate(&mode, &oid) {
            reachable
                .iter()
                .filter_map(|parent| culprits.get(parent).and_then(|c| c.as_ref()))
                .min()
                .cloned()
                .or_else(|| Some(commit.clone()))
        } else {
            None
        };
        states.insert(commit.as_str(), (mode, oid));
        culprits.insert(commit.as_str(), culprit);
    }
    culprits.get(head).cloned().flatten()
}

fn is_regular_blob_mode(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

/// Zero-context diff hunk with 0-based half-open line ranges in `old` and `new`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct U0Hunk {
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
}

fn parse_u0_hunks(diff: &[u8]) -> Option<Vec<U0Hunk>> {
    let mut hunks = Vec::new();
    for line in split_lines(diff) {
        if line.starts_with(b"Binary files ") {
            return None;
        }
        let Some(rest) = line.strip_prefix(b"@@ -") else {
            continue;
        };
        let rest = std::str::from_utf8(rest).ok()?;
        let header = rest.split(" @@").next()?;
        let (old_part, new_part) = header.split_once(" +")?;
        let (old_start, old_end) = parse_u0_range(old_part)?;
        let (new_start, new_end) = parse_u0_range(new_part)?;
        hunks.push(U0Hunk {
            old_start,
            old_end,
            new_start,
            new_end,
        });
    }
    Some(hunks)
}

fn parse_u0_range(part: &str) -> Option<(usize, usize)> {
    let (start_s, count) = match part.split_once(',') {
        Some((s, c)) => (s, c.parse::<usize>().ok()?),
        None => (part, 1usize),
    };
    let start = start_s.parse::<usize>().ok()?;
    if count == 0 {
        // In `git diff -U0`, `start,0` names the insertion/deletion boundary
        // immediately after 1-based line `start`, which is 0-based index `start`.
        Some((start, start))
    } else {
        let zero_start = start.checked_sub(1)?;
        Some((zero_start, zero_start + count))
    }
}

/// Reconstruct 0-based matched line pairs `(old_i, new_i)` from `old_len`,
/// `new_len`, and the sorted non-overlapping zero-context hunks between them.
fn matched_pairs_from_u0(old_len: usize, new_len: usize, hunks: &[U0Hunk]) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut oi = 0usize;
    let mut ni = 0usize;
    for hunk in hunks {
        while oi < hunk.old_start && ni < hunk.new_start {
            pairs.push((oi, ni));
            oi += 1;
            ni += 1;
        }
        oi = hunk.old_end;
        ni = hunk.new_end;
    }
    while oi < old_len && ni < new_len {
        pairs.push((oi, ni));
        oi += 1;
        ni += 1;
    }
    pairs
}

/// Relax matched pairs leftwards to undo `git diff`'s hunk compaction toward
/// EOF when an identical line exists closer to the expected local position.
fn tighten_matches_left(old_lines: &[&[u8]], new_lines: &[&[u8]], matches: &mut [(usize, usize)]) {
    for idx in 0..matches.len() {
        let (oi, ni) = matches[idx];
        let lo = if idx == 0 { 0 } else { matches[idx - 1].1 + 1 };
        let expected = if idx == 0 {
            oi
        } else {
            matches[idx - 1].1 + oi.saturating_sub(matches[idx - 1].0)
        };
        let mut best_ni = ni;
        let mut best_key = (ni.abs_diff(expected), ni);
        for (cand, line) in new_lines.iter().enumerate().take(ni + 1).skip(lo) {
            if *line == old_lines[oi] {
                let key = (cand.abs_diff(expected), cand);
                if key < best_key {
                    best_key = key;
                    best_ni = cand;
                }
            }
        }
        matches[idx].1 = best_ni;
    }
}

/// Convert sorted matched line pairs `(old_i, new_i)` back into sorted
/// non-overlapping zero-context hunks.
fn u0_hunks_from_matches(
    old_len: usize,
    new_len: usize,
    matches: &[(usize, usize)],
) -> Vec<U0Hunk> {
    let mut hunks = Vec::new();
    let mut oi = 0usize;
    let mut ni = 0usize;
    for &(mo, mn) in matches {
        if oi < mo || ni < mn {
            hunks.push(U0Hunk {
                old_start: oi,
                old_end: mo,
                new_start: ni,
                new_end: mn,
            });
        }
        oi = mo + 1;
        ni = mn + 1;
    }
    if oi < old_len || ni < new_len {
        hunks.push(U0Hunk {
            old_start: oi,
            old_end: old_len,
            new_start: ni,
            new_end: new_len,
        });
    }
    hunks
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedHunk {
    start: usize,
    end: usize,
    removed_lines: Vec<Vec<u8>>,
    removed_baseline: Vec<usize>,
    inserted_lines: Vec<Vec<u8>>,
    inserted_target: Vec<usize>,
    is_insertion: bool,
    single_removed_line: bool,
    absorbed_neighbor_count: usize,
}

/// Bound the number of distinct tracked-hunk configurations retained per commit
/// so normal merges stay exact and order-invariant while pathological diamond
/// DAGs remain bounded.
const MAX_TRACKED_CONFIGS: usize = 64;

#[derive(Debug, Clone)]
enum CommitBlobState {
    Tracked {
        oid: String,
        configs: Vec<Vec<TrackedHunk>>,
    },
    /// Opaque (binary or non-regular) intermediate state preserving every
    /// reachable parent's last usable `(oid, hunks)` text snapshot so text
    /// restoration at a merge or later commit evaluates all saved text
    /// ancestors symmetrically regardless of parent ordering.
    Unprojectable {
        saved: Vec<(String, Vec<TrackedHunk>)>,
    },
    /// Tracked configuration set exceeded `MAX_TRACKED_CONFIGS`; fails closed
    /// when needed to prove survival so parent order cannot hide a rollback.
    Overflowed,
}

#[derive(Debug)]
enum ResolvedConfigs {
    Tracked(Vec<Vec<TrackedHunk>>),
    Unprojectable,
    Overflowed,
}

fn push_unique_config(dest: &mut Vec<Vec<TrackedHunk>>, hunks: Vec<TrackedHunk>) -> bool {
    if dest.contains(&hunks) {
        return true;
    }
    if dest.len() >= MAX_TRACKED_CONFIGS {
        return false;
    }
    dest.push(hunks);
    true
}

fn push_unique_saved(
    dest: &mut Vec<(String, Vec<TrackedHunk>)>,
    oid: String,
    hunks: Vec<TrackedHunk>,
) -> bool {
    if dest.iter().any(|(o, h)| o == &oid && h == &hunks) {
        return true;
    }
    if dest.len() >= MAX_TRACKED_CONFIGS {
        return false;
    }
    dest.push((oid, hunks));
    true
}

fn collect_saved_from_state(
    state: &CommitBlobState,
    dest: &mut Vec<(String, Vec<TrackedHunk>)>,
) -> bool {
    match state {
        CommitBlobState::Tracked { oid, configs } => {
            for hunks in configs {
                if !push_unique_saved(dest, oid.clone(), hunks.clone()) {
                    return false;
                }
            }
            true
        }
        CommitBlobState::Unprojectable { saved } => {
            for (oid, hunks) in saved {
                if !push_unique_saved(dest, oid.clone(), hunks.clone()) {
                    return false;
                }
            }
            true
        }
        CommitBlobState::Overflowed => false,
    }
}

/// Resolve all distinct tracked-hunk configurations for `target_oid` from
/// `candidates` symmetrically (parent-order invariant):
/// - If any candidate has `src_oid == target_oid`, retain all distinct exact
///   matches.
/// - Otherwise project every candidate `src_oid -> target_oid` and retain all
///   distinct projected configurations so downstream commits check survival
///   against every eligible parent's tracked spans regardless of parent order.
/// - Exceeding `MAX_TRACKED_CONFIGS` returns `Overflowed` rather than silently
///   truncating candidates.
fn resolve_all_configs(
    cwd: &Path,
    target_oid: &str,
    candidates: &[(String, Vec<TrackedHunk>)],
) -> ResolvedConfigs {
    let Ok(target_bytes) = gitio::read_blob(cwd, target_oid) else {
        return ResolvedConfigs::Unprojectable;
    };
    if target_bytes.contains(&0) {
        return ResolvedConfigs::Unprojectable;
    }

    let mut exact = Vec::new();
    for (src_oid, src_hunks) in candidates {
        if src_oid == target_oid && !push_unique_config(&mut exact, src_hunks.clone()) {
            return ResolvedConfigs::Overflowed;
        }
    }
    if !exact.is_empty() {
        return ResolvedConfigs::Tracked(exact);
    }

    let mut projected_all = Vec::new();
    for (src_oid, src_hunks) in candidates {
        let mut projected = src_hunks.clone();
        if project_hunks_between_blobs(cwd, src_oid, target_oid, &mut projected).is_some()
            && !push_unique_config(&mut projected_all, projected)
        {
            return ResolvedConfigs::Overflowed;
        }
    }
    if projected_all.is_empty() {
        ResolvedConfigs::Unprojectable
    } else {
        ResolvedConfigs::Tracked(projected_all)
    }
}

fn init_tracked_hunks(
    pre_lines: &[&[u8]],
    fix_lines: &[&[u8]],
    fix_hunks: &[U0Hunk],
) -> Vec<TrackedHunk> {
    let mut tracked = Vec::with_capacity(fix_hunks.len());
    for hunk in fix_hunks {
        let old_lines = &pre_lines[hunk.old_start..hunk.old_end];
        let new_lines = &fix_lines[hunk.new_start..hunk.new_end];
        let is_insertion = old_lines.is_empty() && !new_lines.is_empty();

        let mut removed_lines = Vec::new();
        let mut removed_baseline = Vec::new();
        if !old_lines.is_empty() {
            let mut new_counts: std::collections::HashMap<&[u8], usize> =
                std::collections::HashMap::new();
            for &line in new_lines {
                *new_counts.entry(line).or_insert(0) += 1;
            }
            let mut seen = std::collections::HashSet::new();
            for &line in old_lines {
                if let Some(count) = new_counts.get_mut(line) {
                    if *count > 0 {
                        *count -= 1;
                        continue;
                    }
                }
                if seen.insert(line) {
                    let baseline = new_lines.iter().filter(|&&l| l == line).count();
                    removed_lines.push(line.to_vec());
                    removed_baseline.push(baseline);
                }
            }
        }

        // When a multi-line hunk removed at least one substantive line (containing
        // alphanumeric tokens), ignore pure whitespace/delimiter lines (such as
        // blank lines or closing braces) so later refactors of the fixed block do
        // not falsely read as a rollback of the original defect.
        if removed_lines.iter().any(|line| is_substantive_line(line)) {
            let mut filtered_lines = Vec::with_capacity(removed_lines.len());
            let mut filtered_baseline = Vec::with_capacity(removed_baseline.len());
            for (line, base) in removed_lines.into_iter().zip(removed_baseline) {
                if is_substantive_line(&line) {
                    filtered_lines.push(line);
                    filtered_baseline.push(base);
                }
            }
            removed_lines = filtered_lines;
            removed_baseline = filtered_baseline;
        }

        let mut inserted_lines = Vec::new();
        let mut inserted_target = Vec::new();
        if is_insertion {
            let mut seen = std::collections::HashSet::new();
            for &line in new_lines {
                if seen.insert(line) {
                    let target = new_lines.iter().filter(|&&l| l == line).count();
                    inserted_lines.push(line.to_vec());
                    inserted_target.push(target);
                }
            }
        }

        tracked.push(TrackedHunk {
            start: hunk.new_start,
            end: hunk.new_end,
            removed_lines,
            removed_baseline,
            inserted_lines,
            inserted_target,
            is_insertion,
            single_removed_line: old_lines.len() == 1 && !new_lines.is_empty(),
            absorbed_neighbor_count: 0,
        });
    }
    tracked
}

fn project_tracked_hunk(
    tracked: &mut TrackedHunk,
    p_lines: &[&[u8]],
    c_lines: &[&[u8]],
    hunks: &[U0Hunk],
) {
    let s = tracked.start;
    let e = tracked.end;

    // When separate diff hunks touch both boundaries of `span` and shift it
    // across inserted/deleted lines (or insert right at `s` or `e`), include
    // both boundary hunks so relocating a copy of fixed text across edited
    // neighbors cannot detach `span` from a rollback at the original site.
    let left_touch = hunks.iter().find(|d| d.old_end == s);
    let right_touch = hunks.iter().find(|d| d.old_start == e);
    let boundary_relocation = if s < e {
        if let (Some(dl), Some(dr)) = (left_touch, right_touch) {
            let dl_delta =
                (dl.new_end - dl.new_start) as isize - (dl.old_end - dl.old_start) as isize;
            let dr_delta =
                (dr.new_end - dr.new_start) as isize - (dr.old_end - dr.old_start) as isize;
            dl.old_start == s
                || dr.old_end == e
                || (dl_delta > 0 && dr_delta < 0)
                || (dl_delta < 0 && dr_delta > 0)
        } else {
            false
        }
    } else {
        false
    };

    let mut delta_before: isize = 0;
    let mut first_overlap: Option<usize> = None;
    let mut last_overlap: Option<usize> = None;

    for (idx, d) in hunks.iter().enumerate() {
        let overlaps = if s == e {
            d.old_start <= s && d.old_end >= e
        } else if (d.old_start < e && d.old_end > s)
            || (boundary_relocation && (d.old_end == s || d.old_start == e))
        {
            true
        } else {
            tracked.is_insertion
                && tracked.absorbed_neighbor_count > 0
                && (e - s) <= tracked.absorbed_neighbor_count
                && d.old_start == d.old_end
                && (d.old_start == s || d.old_start == e)
        };

        if overlaps {
            if first_overlap.is_none() {
                first_overlap = Some(idx);
            }
            last_overlap = Some(idx);
        } else if d.old_end <= s && first_overlap.is_none() {
            delta_before += (d.new_end - d.new_start) as isize - (d.old_end - d.old_start) as isize;
        }
    }

    let (Some(first_idx), Some(last_idx)) = (first_overlap, last_overlap) else {
        tracked.start = (s as isize + delta_before) as usize;
        tracked.end = (e as isize + delta_before) as usize;
        return;
    };

    let first = hunks[first_idx];
    let last = hunks[last_idx];

    let (new_start, left_absorbed) = if first.old_start <= s {
        (first.new_start, &p_lines[first.old_start..s])
    } else {
        ((s as isize + delta_before) as usize, &p_lines[0..0])
    };
    let (new_end, right_absorbed) = if last.old_end >= e {
        (last.new_end, &p_lines[e..last.old_end])
    } else {
        (last.new_end + (e - last.old_end), &p_lines[0..0])
    };

    for &line in left_absorbed.iter().chain(right_absorbed.iter()) {
        tracked.absorbed_neighbor_count += 1;
        for (i, rem) in tracked.removed_lines.iter().enumerate() {
            if rem.as_slice() == line {
                tracked.removed_baseline[i] += 1;
            }
        }
        for (i, ins) in tracked.inserted_lines.iter().enumerate() {
            if ins.as_slice() == line {
                tracked.inserted_target[i] += 1;
            }
        }
    }

    // Clamp `removed_baseline` to the count still present in `c_lines[new_start..new_end]`
    // so an absorbed neighboring duplicate that disappears in this commit cannot
    // offset a later commit restoring the defective line at the fixed site.
    for (rem, base) in tracked
        .removed_lines
        .iter()
        .zip(&mut tracked.removed_baseline)
    {
        let present_in_new = c_lines[new_start..new_end]
            .iter()
            .filter(|&&line| line == rem.as_slice())
            .count();
        *base = (*base).min(present_in_new);
    }

    tracked.start = new_start;
    tracked.end = new_end;
}

fn tracked_hunk_survives(tracked: &TrackedHunk, head_lines: &[&[u8]]) -> Option<bool> {
    let end = tracked.end.min(head_lines.len());
    let start = tracked.start.min(end);
    let head_win = &head_lines[start..end];
    if !tracked.is_insertion {
        for (removed, &baseline) in tracked.removed_lines.iter().zip(&tracked.removed_baseline) {
            let count = head_win
                .iter()
                .filter(|&&line| line == removed.as_slice())
                .count();
            if count <= baseline {
                continue;
            }
            // Restoration at the projected site demonstrates a rollback.
            // Reappearance elsewhere in an expanded region can also be a
            // rewrite that reuses the original line under a different guard.
            if tracked.single_removed_line && head_win.first() != Some(&removed.as_slice()) {
                return None;
            }
            return Some(false);
        }
        Some(true)
    } else {
        let intact = tracked
            .inserted_lines
            .iter()
            .zip(&tracked.inserted_target)
            .all(|(inserted, &target)| {
                head_win
                    .iter()
                    .filter(|&&line| line == inserted.as_slice())
                    .count()
                    >= target
            });
        Some(intact || head_win.len() > tracked.absorbed_neighbor_count)
    }
}

/// Project `initial` tracked hunks across a single blob transition `from_oid -> to_oid`.
fn project_hunks_between_blobs(
    cwd: &Path,
    from_oid: &str,
    to_oid: &str,
    hunks: &mut [TrackedHunk],
) -> Option<()> {
    let from_bytes = gitio::read_blob(cwd, from_oid).ok()?;
    let to_bytes = gitio::read_blob(cwd, to_oid).ok()?;
    if from_bytes.contains(&0) || to_bytes.contains(&0) {
        return None;
    }
    let from_lines = split_lines(&from_bytes);
    let to_lines = split_lines(&to_bytes);
    let diff = gitio::diff_blobs_u0(cwd, from_oid, to_oid).ok()?;
    let raw_hunks = parse_u0_hunks(&diff)?;
    let mut matches = matched_pairs_from_u0(from_lines.len(), to_lines.len(), &raw_hunks);
    tighten_matches_left(&from_lines, &to_lines, &mut matches);
    let tight_hunks = u0_hunks_from_matches(from_lines.len(), to_lines.len(), &matches);
    for tracked in hunks {
        project_tracked_hunk(tracked, &from_lines, &to_lines, &tight_hunks);
    }
    Some(())
}

fn is_substantive_line(line: &[u8]) -> bool {
    line.iter().any(|b| b.is_ascii_alphanumeric())
}

fn eval_configs_at_lines(configs: &[Vec<TrackedHunk>], lines: &[&[u8]]) -> Option<bool> {
    let mut unknown = false;
    for tracked in configs.iter().flatten() {
        match tracked_hunk_survives(tracked, lines) {
            Some(false) => return Some(false),
            None => unknown = true,
            Some(true) => {}
        }
    }
    (!unknown).then_some(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    Reverted,
    Unverified,
}

fn find_eof_rollback_commit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    pre_nl: bool,
    commits: &[(String, Vec<String>)],
    edge_diffs: &mut std::collections::HashMap<(String, String), Vec<gitio::RawTreeDiffEntry>>,
) -> Option<String> {
    let mut nl_states: std::collections::HashMap<&str, Option<bool>> =
        std::collections::HashMap::new();
    let mut culprits: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    nl_states.insert(fix_commit, Some(!pre_nl));
    culprits.insert(fix_commit, None);

    for (commit, parents) in commits {
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| nl_states.contains_key(parent))
            .collect();
        let Some(&parent) = reachable.first() else {
            continue;
        };
        let key = (parent.to_string(), commit.clone());
        let entries = match edge_diffs.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => occ.into_mut(),
            std::collections::hash_map::Entry::Vacant(vac) => {
                let diff = gitio::raw_tree_diff_between(cwd, parent, commit).ok()?;
                vac.insert(diff)
            }
        };
        let nl = match entries.iter().find(|e| e.path == entry.path) {
            Some(changed) => {
                if is_regular_blob_mode(&changed.new_mode) {
                    gitio::read_blob(cwd, &changed.new_oid)
                        .ok()
                        .filter(|bytes| !bytes.contains(&0))
                        .map(|bytes| bytes.ends_with(b"\n"))
                } else {
                    None
                }
            }
            None => nl_states[parent],
        };
        let culprit = if nl == Some(pre_nl) {
            reachable
                .iter()
                .filter_map(|parent| culprits.get(parent).and_then(|c| c.as_ref()))
                .min()
                .cloned()
                .or_else(|| Some(commit.clone()))
        } else {
            None
        };
        nl_states.insert(commit.as_str(), nl);
        culprits.insert(commit.as_str(), culprit);
    }
    culprits.get(head).cloned().flatten()
}

fn find_state_culprit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    commits: &[(String, Vec<String>)],
    states: &std::collections::HashMap<&str, CommitBlobState>,
    target: FailureKind,
) -> Option<String> {
    let mut blob_cache: std::collections::HashMap<String, Option<Vec<u8>>> =
        std::collections::HashMap::new();
    let mut culprits: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    culprits.insert(fix_commit, None);

    for (commit, parents) in commits {
        let Some(state) = states.get(commit.as_str()) else {
            continue;
        };
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| culprits.contains_key(parent))
            .collect();
        if reachable.is_empty() {
            continue;
        }
        let matches_target = if commit == head {
            true
        } else {
            match state {
                CommitBlobState::Tracked { oid, configs } => {
                    let bytes = blob_cache
                        .entry(oid.clone())
                        .or_insert_with(|| gitio::read_blob(cwd, oid).ok());
                    match bytes.as_deref() {
                        Some(raw) if !raw.contains(&0) => {
                            let lines = split_lines(raw);
                            matches!(
                                (target, eval_configs_at_lines(configs, &lines)),
                                (FailureKind::Reverted, Some(false))
                                    | (FailureKind::Unverified, None)
                            )
                        }
                        _ => target == FailureKind::Unverified,
                    }
                }
                CommitBlobState::Unprojectable { .. } | CommitBlobState::Overflowed => {
                    target == FailureKind::Unverified
                }
            }
        };
        let culprit = if matches_target {
            reachable
                .iter()
                .filter_map(|parent| culprits.get(parent).and_then(|c| c.as_ref()))
                .min()
                .cloned()
                .or_else(|| Some(commit.clone()))
        } else {
            None
        };
        culprits.insert(commit.as_str(), culprit);
    }
    culprits.get(head).cloned().flatten()
}

/// Track each `fix_commit` hunk's line span commit-by-commit along
/// `fix_commit..head` so edits to neighboring lines in intermediate commits do
/// not widen the tracked span before a later rollback or refactor.
fn text_blob_survives_along_history(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    head_oid: &str,
    commits: &[(String, Vec<String>)],
    edge_diffs: &mut std::collections::HashMap<(String, String), Vec<gitio::RawTreeDiffEntry>>,
) -> FixSurvival {
    let (Ok(pre_bytes), Ok(fix_bytes), Ok(head_bytes)) = (
        gitio::read_blob(cwd, &entry.old_oid),
        gitio::read_blob(cwd, &entry.new_oid),
        gitio::read_blob(cwd, head_oid),
    ) else {
        return FixSurvival::Unverified { by: None };
    };
    if pre_bytes.contains(&0) || fix_bytes.contains(&0) || head_bytes.contains(&0) {
        if blob_emptied(&fix_bytes, &head_bytes) {
            let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
                is_regular_blob_mode(mode)
                    && gitio::read_blob(cwd, oid)
                        .map(|bytes| blob_emptied(&fix_bytes, &bytes))
                        .unwrap_or(false)
            });
            return FixSurvival::Unverified { by };
        }
        return FixSurvival::Survives;
    }
    if blob_emptied(&fix_bytes, &head_bytes) {
        let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
            is_regular_blob_mode(mode)
                && gitio::read_blob(cwd, oid)
                    .map(|bytes| blob_emptied(&fix_bytes, &bytes))
                    .unwrap_or(false)
        });
        return FixSurvival::Unverified { by };
    }
    // Check EOF newline termination independently on every text fix, including
    // mixed fixes that change both text and trailing newline.
    let pre_nl = pre_bytes.ends_with(b"\n");
    let fix_nl = fix_bytes.ends_with(b"\n");
    let head_nl = head_bytes.ends_with(b"\n");
    if pre_nl != fix_nl && head_nl == pre_nl {
        let by =
            find_eof_rollback_commit(cwd, fix_commit, head, entry, pre_nl, commits, edge_diffs);
        return FixSurvival::Reverted { by };
    }

    let pre_lines = split_lines(&pre_bytes);
    let fix_lines = split_lines(&fix_bytes);
    let head_lines = split_lines(&head_bytes);
    if pre_lines == fix_lines {
        return FixSurvival::Survives;
    }

    let Ok(pf_diff) = gitio::diff_blobs_u0(cwd, &entry.old_oid, &entry.new_oid) else {
        return FixSurvival::Unverified { by: None };
    };
    let Some(fix_hunks) = parse_u0_hunks(&pf_diff) else {
        return FixSurvival::Survives;
    };
    if fix_hunks.is_empty() {
        return FixSurvival::Survives;
    }

    let initial_hunks = init_tracked_hunks(&pre_lines, &fix_lines, &fix_hunks);
    let mut states: std::collections::HashMap<&str, CommitBlobState> =
        std::collections::HashMap::new();
    states.insert(
        fix_commit,
        CommitBlobState::Tracked {
            oid: entry.new_oid.clone(),
            configs: vec![initial_hunks.clone()],
        },
    );

    for (commit, parents) in commits {
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| states.contains_key(parent))
            .collect();
        if reachable.is_empty() {
            continue;
        }

        // Prefer unchanged `Tracked` parents (retaining every distinct config
        // across all unchanged tracked parents so `-s ours` inherits only the
        // unchanged branch while tied unchanged parents remain order-invariant).
        // When `commit` changes the entry relative to every reachable parent
        // (including mixed text + opaque merges), project EVERY reachable
        // parent's saved text states symmetrically and retain all distinct
        // resulting configs so downstream commits remain parent-order invariant.
        let mut inherited_tracked_oid: Option<String> = None;
        let mut inherited_tracked_configs: Vec<Vec<TrackedHunk>> = Vec::new();
        let mut inherited_overflowed = false;
        let mut has_inherited_unprojectable = false;
        let mut changed_entry: Option<(String, String)> = None;
        let mut all_saved: Vec<(String, Vec<TrackedHunk>)> = Vec::new();
        let mut all_saved_overflowed = false;
        for &parent in &reachable {
            let key = (parent.to_string(), commit.clone());
            let entries = match edge_diffs.entry(key) {
                std::collections::hash_map::Entry::Occupied(occ) => occ.into_mut(),
                std::collections::hash_map::Entry::Vacant(vac) => {
                    let Ok(diff) = gitio::raw_tree_diff_between(cwd, parent, commit) else {
                        return FixSurvival::Unverified { by: None };
                    };
                    vac.insert(diff)
                }
            };
            if !all_saved_overflowed && !collect_saved_from_state(&states[parent], &mut all_saved) {
                all_saved_overflowed = true;
            }
            match entries.iter().find(|e| e.path == entry.path) {
                None => match &states[parent] {
                    CommitBlobState::Tracked { oid, configs } => {
                        if inherited_tracked_oid.is_none() {
                            inherited_tracked_oid = Some(oid.clone());
                        }
                        for cfg in configs {
                            if !inherited_overflowed
                                && !push_unique_config(&mut inherited_tracked_configs, cfg.clone())
                            {
                                inherited_overflowed = true;
                            }
                        }
                    }
                    CommitBlobState::Unprojectable { .. } => {
                        has_inherited_unprojectable = true;
                    }
                    CommitBlobState::Overflowed => {
                        inherited_overflowed = true;
                    }
                },
                Some(changed) => {
                    if changed_entry.is_none() {
                        changed_entry = Some((changed.new_mode.clone(), changed.new_oid.clone()));
                    }
                }
            }
        }

        let next_state = if inherited_overflowed {
            CommitBlobState::Overflowed
        } else if let Some(oid) = inherited_tracked_oid {
            CommitBlobState::Tracked {
                oid,
                configs: inherited_tracked_configs,
            }
        } else if has_inherited_unprojectable {
            if all_saved_overflowed {
                CommitBlobState::Overflowed
            } else {
                CommitBlobState::Unprojectable { saved: all_saved }
            }
        } else if let Some((c_mode, c_oid)) = changed_entry {
            if all_saved_overflowed {
                CommitBlobState::Overflowed
            } else if !is_regular_blob_mode(&c_mode) {
                CommitBlobState::Unprojectable { saved: all_saved }
            } else {
                match resolve_all_configs(cwd, &c_oid, &all_saved) {
                    ResolvedConfigs::Tracked(configs) => CommitBlobState::Tracked {
                        oid: c_oid,
                        configs,
                    },
                    ResolvedConfigs::Unprojectable => {
                        CommitBlobState::Unprojectable { saved: all_saved }
                    }
                    ResolvedConfigs::Overflowed => CommitBlobState::Overflowed,
                }
            }
        } else {
            continue;
        };
        states.insert(commit.as_str(), next_state);
    }

    let final_configs = match states.get(head) {
        Some(CommitBlobState::Tracked { configs, .. }) => configs.clone(),
        Some(CommitBlobState::Unprojectable { saved }) => {
            match resolve_all_configs(cwd, head_oid, saved) {
                ResolvedConfigs::Tracked(configs) => configs,
                ResolvedConfigs::Unprojectable | ResolvedConfigs::Overflowed => {
                    let by = find_state_culprit(
                        cwd,
                        fix_commit,
                        head,
                        commits,
                        &states,
                        FailureKind::Unverified,
                    );
                    return FixSurvival::Unverified { by };
                }
            }
        }
        Some(CommitBlobState::Overflowed) => {
            let by = find_state_culprit(
                cwd,
                fix_commit,
                head,
                commits,
                &states,
                FailureKind::Unverified,
            );
            return FixSurvival::Unverified { by };
        }
        None => {
            let mut projected = initial_hunks;
            if project_hunks_between_blobs(cwd, &entry.new_oid, head_oid, &mut projected).is_none()
            {
                return FixSurvival::Unverified { by: None };
            }
            vec![projected]
        }
    };

    match eval_configs_at_lines(&final_configs, &head_lines) {
        Some(true) => FixSurvival::Survives,
        Some(false) => {
            let by = find_state_culprit(
                cwd,
                fix_commit,
                head,
                commits,
                &states,
                FailureKind::Reverted,
            );
            FixSurvival::Reverted { by }
        }
        None => {
            let by = find_state_culprit(
                cwd,
                fix_commit,
                head,
                commits,
                &states,
                FailureKind::Unverified,
            );
            FixSurvival::Unverified { by }
        }
    }
}

fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed.split(|&b| b == b'\n').collect()
}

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

/// Explicit stacked-floor authorization inputs for [`DangerScope::resolve`].
///
/// Raising `effective_base` from `merge_base(target, head)` to `state.base` is
/// permitted only when `state.base` is covered by an active open prerequisite
/// in `state.blocked_by` or equals the head of an earlier member in an atomic
/// `arc land --together` plan.
#[derive(Debug, Clone, Copy, Default)]
pub struct DangerFloor<'a> {
    /// Heads of active open prerequisites in `state.blocked_by`.
    /// Authorizes `state.base` when `state.base` is an ancestor of any entry.
    pub open_prerequisite_heads: &'a [String],
    /// Heads of earlier members in an atomic `arc land --together` plan.
    /// Authorizes `state.base` when `state.base` equals any entry.
    pub landing_earlier_heads: &'a [String],
}

/// Resolution inputs for [`DangerScope::resolve`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DangerResolveContext<'a> {
    /// Observed target branch head for an open change. Must be `None` for
    /// closed changes and `--at` historical replay.
    pub target_head: Option<&'a str>,
    /// Clean prospective merged tree (`target_head` merged with `head`), when
    /// available.
    pub merged_tree: Option<&'a str>,
    /// Explicit stacked-floor authorization inputs.
    pub floor: DangerFloor<'a>,
}

/// Resolve active open prerequisite heads for `state.blocked_by`.
///
/// Only open prerequisites can authorize `state.base` as a stacked floor for
/// danger-scope resolution: closed prerequisites either already moved the
/// target past their commits or closed without integrating and must never
/// hide unintegrated danger commits.
pub(crate) fn open_prerequisite_heads(
    cwd: &Path,
    state: &ChangeState,
    states: &BTreeMap<String, ChangeState>,
) -> Vec<String> {
    if state.is_closed() || state.blocked_by.is_empty() {
        return Vec::new();
    }
    let mut heads = Vec::new();
    for prereq_id in &state.blocked_by {
        let Some(prereq) = states.get(prereq_id) else {
            continue;
        };
        if prereq.is_closed() {
            continue;
        }
        let head = gitio::branch_head(cwd, &prereq.branch)
            .ok()
            .or_else(|| prereq.latest_patchset().map(|ps| ps.head.clone()));
        if let Some(head) = head {
            heads.push(head);
        }
    }
    heads
}

fn stacked_floor_authorized(cwd: &Path, state_base: &str, floor: DangerFloor<'_>) -> bool {
    floor
        .open_prerequisite_heads
        .iter()
        .any(|prereq_head| gitio::is_ancestor(cwd, state_base, prereq_head).unwrap_or(false))
        || floor
            .landing_earlier_heads
            .iter()
            .any(|earlier_head| earlier_head == state_base)
}

impl DangerScope {
    /// Independent review is owed when the repository forbids self-approval
    /// *and* this change is in scope for that rule.
    pub fn requires_independent_review(&self, policy: &PolicyFile) -> bool {
        policy.policy.forbid_self_approval && self.dangerous
    }

    /// Dual-range diagnostic clause when the effective danger range differs
    /// from the change's opening range.
    pub fn range_note(&self) -> Option<String> {
        match (
            self.opening_range.as_deref(),
            self.effective_range.as_deref(),
        ) {
            (Some(opening), Some(effective)) => Some(format!(
                "opening range {opening}, effective range {effective}"
            )),
            _ => None,
        }
    }

    /// One line naming why the gate landed where it did.
    pub fn explain(&self) -> String {
        let base = match self.rule {
            DangerRule::NotDeclared => {
                "the project declares no dangerous surfaces, so every change needs one".into()
            }
            DangerRule::Escalated => "the change was opened --dangerous".into(),
            DangerRule::DeclaredPath => {
                format!("it touches declared surfaces: {}", self.paths.join(", "))
            }
            DangerRule::Untouched => "it touches no declared dangerous surface".into(),
            DangerRule::Undetermined => {
                "the touched paths could not be established, so it is assumed dangerous".into()
            }
        };
        match self.range_note() {
            Some(note) => format!("{base} ({note})"),
            None => base,
        }
    }

    /// No working tree to diff, or the effective range could not be
    /// established. An unknown surface is the one case where guessing wrong
    /// must not lower the bar.
    pub fn undetermined(state: &ChangeState) -> Self {
        DangerScope {
            dangerous: true,
            rule: if state.dangerous {
                DangerRule::Escalated
            } else {
                DangerRule::Undetermined
            },
            paths: Vec::new(),
            opening_range: None,
            effective_range: None,
        }
    }

    pub(crate) fn resolve(
        state: &ChangeState,
        policy: &PolicyFile,
        cwd: &Path,
        head: Option<&str>,
        ctx: DangerResolveContext<'_>,
    ) -> Self {
        // Closed changes never consult live target_branch. Return the recorded
        // authorization danger scope when present; otherwise evaluate the
        // closure's own landed range base (when non-degenerate) or
        // state.base..head.
        if state.is_closed() {
            if let Some(recorded) = state
                .closure
                .as_ref()
                .and_then(|closure| closure.authorization.as_ref())
                .and_then(|auth| auth.danger.as_ref())
            {
                return recorded.clone();
            }
            if state.dangerous {
                return DangerScope {
                    dangerous: true,
                    rule: DangerRule::Escalated,
                    paths: Vec::new(),
                    opening_range: None,
                    effective_range: None,
                };
            }
            if !policy.danger.is_declared() {
                return DangerScope {
                    dangerous: true,
                    rule: DangerRule::NotDeclared,
                    paths: Vec::new(),
                    opening_range: None,
                    effective_range: None,
                };
            }
            let Some(head) = head else {
                return DangerScope::undetermined(state);
            };
            let effective_base = state
                .closure
                .as_ref()
                .and_then(|closure| closure.range_base.as_deref())
                .filter(|&rb| rb != head || head == state.base)
                .unwrap_or(state.base.as_str());
            let Ok(changed) = gitio::changed_paths_between(cwd, effective_base, head) else {
                return DangerScope::undetermined(state);
            };
            return Self::from_changed_paths(state, policy, effective_base, head, &changed);
        }

        if state.dangerous {
            return DangerScope {
                dangerous: true,
                rule: DangerRule::Escalated,
                paths: Vec::new(),
                opening_range: None,
                effective_range: None,
            };
        }
        // An undeclared list keeps the previous uniform behaviour, so
        // adopting the feature is opt-in rather than a silent loosening.
        if !policy.danger.is_declared() {
            return DangerScope {
                dangerous: true,
                rule: DangerRule::NotDeclared,
                paths: Vec::new(),
                opening_range: None,
                effective_range: None,
            };
        }
        let Some(head) = head else {
            return DangerScope::undetermined(state);
        };

        // Historical replay (`--at`) or unreadable target: evaluate
        // `state.base..head` without consulting live `target_branch`.
        let Some(target_head) = ctx.target_head else {
            let Ok(changed) = gitio::changed_paths_between(cwd, &state.base, head) else {
                return DangerScope::undetermined(state);
            };
            return Self::from_changed_paths(state, policy, &state.base, head, &changed);
        };

        let Ok(bases) = gitio::merge_bases(cwd, target_head, head) else {
            return DangerScope::undetermined(state);
        };
        if bases.len() != 1 {
            return DangerScope::undetermined(state);
        }
        let mb = bases[0].as_str();

        // Open `already-contained` change (`mb == head` while
        // `head != state.base`): never collapse to an empty `head..head` diff.
        let (effective_base, used_stacked_floor) = if mb == head && head != state.base {
            (state.base.as_str(), false)
        } else if mb != state.base
            && gitio::is_ancestor(cwd, mb, &state.base).unwrap_or(false)
            && gitio::is_ancestor(cwd, &state.base, head).unwrap_or(false)
            && stacked_floor_authorized(cwd, &state.base, ctx.floor)
        {
            (state.base.as_str(), true)
        } else {
            (mb, false)
        };

        let Ok(mut changed) = gitio::changed_paths_between(cwd, effective_base, head) else {
            return DangerScope::undetermined(state);
        };
        if let Some(merged_tree) = ctx.merged_tree {
            let Ok(merged_paths) = gitio::changed_paths_between(cwd, target_head, merged_tree)
            else {
                return DangerScope::undetermined(state);
            };
            if used_stacked_floor {
                let Ok(floor_paths) = gitio::changed_paths_between(cwd, mb, &state.base) else {
                    return DangerScope::undetermined(state);
                };
                let floor_set: std::collections::BTreeSet<Vec<u8>> =
                    floor_paths.into_iter().collect();
                for path in merged_paths {
                    if !floor_set.contains(&path) {
                        changed.push(path);
                    }
                }
            } else {
                changed.extend(merged_paths);
            }
        }
        Self::from_changed_paths(state, policy, effective_base, head, &changed)
    }

    fn from_changed_paths(
        state: &ChangeState,
        policy: &PolicyFile,
        effective_base: &str,
        head: &str,
        changed: &[Vec<u8>],
    ) -> Self {
        let paths = policy
            .danger
            .matching_bytes(changed.iter().map(Vec::as_slice));
        let (opening_range, effective_range) = if effective_base != state.base {
            (
                Some(format!("{}..{}", state.base, head)),
                Some(format!("{effective_base}..{head}")),
            )
        } else {
            (None, None)
        };
        DangerScope {
            dangerous: !paths.is_empty(),
            rule: if paths.is_empty() {
                DangerRule::Untouched
            } else {
                DangerRule::DeclaredPath
            },
            paths,
            opening_range,
            effective_range,
        }
    }
}

/// The tree each revision names, for evidence recorded before arc kept the
/// tree beside it.
///
/// Resolved once per distinct revision rather than per gate, and only where a
/// tree-keyed reading is what the report needs. A revision whose commit is
/// gone is absent here, and evidence naming it then matches no tree.
pub(crate) fn legacy_evidence_trees(state: &ChangeState, cwd: &Path) -> BTreeMap<String, String> {
    state
        .verifications
        .iter()
        .filter(|entry| entry.tree.is_none())
        .map(|entry| entry.revision.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|revision| {
            Some((
                revision.to_string(),
                gitio::commit_tree(cwd, revision).ok()?,
            ))
        })
        .collect()
}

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
fn build_with_footprint_fallback(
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
fn build_at_with_footprint_fallback(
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
            .filter(|worktree| worktree.exists())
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
fn build_at_with_shape_and_footprint(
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
            .filter(|worktree| worktree.exists())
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
fn round_limits(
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

fn final_round_max_lines_limit(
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

fn replayed_approval(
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

enum ReviewedWithFindingsOutcome {
    Qualified(crate::model::ReviewedWithFindings),
    Disqualified(String),
    Inapplicable,
}

fn verdict_clears_assessed(
    state: &ChangeState,
    policy: &PolicyFile,
    verdict: &crate::state::VerdictEntry,
) -> bool {
    !state.verdict_uses_assessed(verdict, policy.policy.review_clearance)
        || state.verdict_clearance_gap(verdict).is_none()
}

fn eligible_cr_rounds(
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
fn reviewed_with_findings(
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

static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many status reports this process has built.
pub(crate) fn reports_built() -> usize {
    REPORTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// `probe_site` says where a declared environment probe may run: a live
/// report probes the content the evidence is looked up at, and a ledger
/// replay reports recorded identities without probing.
#[allow(clippy::too_many_arguments)]
fn build_report(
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
fn unwaived_brief_chain<'a>(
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

fn brief_sibling_entries(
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
fn siblings_status_for_change(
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
fn unproved_items_for_change(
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

/// One advisory: something a lead should know before integrating, which is
/// deliberately not a blocker. An orchestrator's review is a valid review
/// unless a project's policy says otherwise, so arc reports the shape of the
/// review and lets the project judge it.
#[derive(Debug, Clone, Serialize)]
pub struct Advisory {
    /// Stable machine-readable kind, so a consumer can act on one advisory
    /// without parsing prose.
    pub code: &'static str,
    pub detail: String,
}

/// Advise a changelog record unless the change has one or the invoking
/// checkout declares that the repository keeps no changelog. An unreadable
/// declaration retains the advice and warns; advice never blocks integration.
pub fn missing_changelog_advisory(state: &ChangeState, cwd: Option<&Path>) -> Option<Advisory> {
    if state.changelog.is_some() {
        return None;
    }
    if cwd.is_some_and(|cwd| crate::commands::advisory_changelog_none(cwd).is_some()) {
        return None;
    }
    Some(Advisory {
        code: "no-changelog-entry",
        detail: format!(
            "no changelog entry on {id}; record one with `arc changelog {slug} --category CATEGORY --body-file FILE`, or that it needs none with `arc changelog {slug} --none --reason TEXT`",
            id = state.change_id,
            slug = state.slug
        ),
    })
}

/// The authoring model coordinates the ledger records for each patchset a
/// verdict names, where policy asks for an independent reviewer. Commit text
/// is not consulted: a range whose ledger records no model names nobody here,
/// and the read is judged by the identities the ledger does hold.
fn reviewed_patchset_implementers(
    state: &ChangeState,
    policy: &PolicyFile,
) -> BTreeMap<String, Vec<String>> {
    if !policy.policy.forbid_self_approval {
        return BTreeMap::new();
    }
    let mut read = BTreeMap::new();
    for patchset in state.patchsets.iter().filter(|patchset| {
        state
            .verdicts
            .iter()
            .any(|verdict| verdict.patchset_id == patchset.id)
    }) {
        let production = state
            .debt
            .as_ref()
            .and_then(|debt| debt.production.as_ref());
        let ledger = state.authoring_model_values(patchset, production);
        if !ledger.is_empty() {
            read.insert(patchset.id.clone(), ledger);
        }
    }
    read
}

/// The brief's author, when every verdict on `final_patchset` came from it.
///
/// Verdicts on the patchset that is shipping — not the review map, whose rows
/// count a reviewer's whole history. A reviewer who approved an earlier
/// patchset and only filed a finding on this one has approved nothing here,
/// and one who filed only findings has approved nothing at all; counting
/// either would answer a question about the wrong window.
fn reviewed_only_by_brief_author<'a>(
    state: &'a ChangeState,
    final_patchset: &state::Patchset,
) -> Option<&'a str> {
    let covering_reviewers = state
        .verdicts
        .iter()
        .filter(|verdict| {
            verdict.patchset_id == final_patchset.id
                && state.review_eligible(&verdict.event_id, &verdict.origin_replica_id)
        })
        .map(|verdict| {
            verdict
                .on_behalf_of
                .as_deref()
                .unwrap_or(verdict.actor.as_str())
        });
    match (
        state.brief_author_for(final_patchset),
        state.reviewed_only_by_brief_author(final_patchset, covering_reviewers),
    ) {
        (Some(author), Some(true)) => Some(author),
        _ => None,
    }
}

/// Advice on the contribution trailers of the commits in `target..head`:
/// projected lines a commit lacks, and role lines whose value is no fresh
/// coordinate. Advice only; neither alters integration authorization, `ready`
/// or the exit code.
pub(crate) fn role_trailer_advisories(
    state: &ChangeState,
    cwd: &Path,
    target: Option<&str>,
    head: Option<&str>,
    policy: &PolicyFile,
    danger: &DangerScope,
) -> Vec<Advisory> {
    let (Some(target), Some(head)) = (target, head) else {
        return Vec::new();
    };
    let unreadable = |detail: String| {
        vec![Advisory {
            code: "contribution-trailers-unreadable",
            detail,
        }]
    };
    let messages = match gitio::range_messages(cwd, target, head) {
        Ok(messages) => messages,
        Err(error) => {
            return unreadable(format!(
                "could not inspect contribution trailers: {error:#}"
            ))
        }
    };
    missing_role_trailers_advisory(state, cwd, head, policy, danger, &messages)
        .into_iter()
        .chain(placeholder_role_trailers_advisory(&messages))
        .chain(single_participant_role_trailers_advisory(
            &messages,
            |value| crate::trailers::contributors_at(state, value),
        ))
        .collect()
}

/// Projected contribution lines a commit lacks. Only fresh coordinates from
/// `trailers::for_change` (`Planned-by`, `Implemented-by`, `Reviewed-by`,
/// `Orchestrated-by`) scoped to each commit's patchset and orchestration phase
/// are advised: unresolved or placeholder values are notes in `arc trailers`,
/// and no remedy appends a line that names nobody or credits unrelated earlier
/// commits.
fn missing_role_trailers_advisory(
    state: &ChangeState,
    cwd: &Path,
    head: &str,
    policy: &PolicyFile,
    danger: &DangerScope,
    messages: &[(String, Vec<u8>)],
) -> Option<Advisory> {
    let review = crate::trailers::ReviewProjection {
        current_head: Some(head),
        policy,
        danger,
    };
    let raw_commits = if crate::trailers::needs_commit_graph(state, messages, head) {
        let revisions: Vec<&str> = messages.iter().map(|(sha, _)| sha.as_str()).collect();
        gitio::read_commits(cwd, &revisions).ok()
    } else {
        None
    };
    let range_commits: Vec<crate::trailers::RangeCommit<'_>> = match &raw_commits {
        Some(raw) if raw.len() == messages.len() => messages
            .iter()
            .zip(raw)
            .map(|((sha, msg), commit)| crate::trailers::RangeCommit {
                sha: sha.as_str(),
                message: msg.as_slice(),
                parents: Some(commit.parents.as_slice()),
            })
            .collect(),
        _ => messages
            .iter()
            .map(|(sha, msg)| crate::trailers::RangeCommit {
                sha: sha.as_str(),
                message: msg.as_slice(),
                parents: None,
            })
            .collect(),
    };
    let scoped = crate::trailers::scoped_for_commits(state, &review, &range_commits, &[]);
    let missing = crate::trailers::missing_scoped_in_range(&scoped, &range_commits);
    if missing.is_empty() {
        return None;
    }
    let first = messages
        .iter()
        .find(|(commit, _)| missing.iter().any(|(_, commits)| commits.contains(commit)))
        .map(|(commit, _)| commit.as_str())?;
    let details = missing
        .iter()
        .map(|(line, commits)| format!("{line} (missing on {})", commits.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    // A bulk `arc rewrite trailers --from <first> --append ...` rewrites every
    // commit returned by `gitio::commits_from(cwd, first, head)` — which on a
    // merge DAG can include sibling commits outside `first`'s ancestry. Offer
    // that alternative only when the exact rewrite set is readable, stays
    // inside `target..head`, and accepts every missing line under commit
    // scoping without violating the single-participant rule.
    let by_commit: BTreeMap<&str, (&[u8], &[String])> = messages
        .iter()
        .zip(&scoped.per_commit)
        .map(|((commit, message), applicable)| {
            (commit.as_str(), (message.as_slice(), applicable.as_slice()))
        })
        .collect();
    let missing_lines: Vec<String> = missing.iter().map(|(line, _)| line.clone()).collect();
    let bulk_safe = gitio::commits_from(cwd, first, head)
        .ok()
        .filter(|range| !range.is_empty())
        .is_some_and(|range| {
            range.iter().all(|commit| {
                by_commit
                    .get(commit.as_str())
                    .is_some_and(|(message, applicable)| {
                        let rewritten = crate::trailers::edit(message, &[], &missing_lines);
                        missing_lines.iter().all(|line| applicable.contains(line))
                            && !crate::trailers::introduces_single_participant_issue(
                                message, &rewritten,
                            )
                    })
            })
        });
    let remedy = if bulk_safe {
        let append = missing
            .iter()
            .map(|(line, _)| format!(" --append {}", crate::context::shell_quote(line)))
            .collect::<String>();
        format!("`arc history rewrite trailers --sync` (or `arc history rewrite trailers --from {first}{append}`)")
    } else {
        "`arc history rewrite trailers --sync`".to_string()
    };
    let detail = if policy.contribution.is_none() && policy.trailers.auto {
        format!(
            "projected contribution trailers missing: {details}; `arc land` and `arc land --together` \
             auto-stamp them by default (or run {remedy} before integration for PRs or with \
             `--no-trailers`); appending complete role trailers preserves approvals, debt waivers, \
             and gates"
        )
    } else {
        format!(
            "projected contribution trailers missing: {details}; before integration run \
             {remedy}; appending complete role trailers preserves approvals, debt waivers, \
             and gates"
        )
    };
    Some(Advisory {
        code: "missing-contribution-trailers",
        detail,
    })
}

/// Commit role lines whose value carries a placeholder or a session id, or
/// is a person without an email: what `arc instructions git --check` reports
/// as `placeholder`.
fn placeholder_role_trailers_advisory(messages: &[(String, Vec<u8>)]) -> Option<Advisory> {
    let mut found = Vec::new();
    let mut first = None;
    for (commit, message) in messages {
        for issue in crate::trailers::check_contribution(message) {
            if issue.kind != "placeholder" {
                continue;
            }
            first.get_or_insert(commit.as_str());
            found.push(format!(
                "{commit}: {}: {} ({})",
                issue.key, issue.value, issue.detail
            ));
        }
    }
    let first = first?;
    Some(Advisory {
        code: "placeholder-contribution-trailers",
        detail: format!(
            "commit role trailers carry values that are no coordinate: {}; an unestablished \
             value is omitted, never written: before integration run `arc history rewrite trailers \
             --from {first} --edits <file>`, where <file> opens with `# arc-trailer-edits/1` \
             and holds, for each line named above, one line of tab-separated fields: the \
             commit, `drop` and the exact line to omit it, or the commit, `replace`, the \
             exact line and the real coordinate that is known; the other lines under the \
             same key stay; JSON-quote a field to encode an internal tab as \\t; \
             replacing or dropping trailers with --edits requires a fresh snapshot and \
             approval or declared debt",
            found.join("; ")
        ),
    })
}

/// Commit `Planned-by` or `Orchestrated-by` lines that violate the
/// single-participant rule: what `arc instructions git --check` reports as
/// `single-participant`. A coordinate names a model, not a session, so a line
/// whose coordinate `contributors_at` finds on several recorded contributors
/// may credit another of them: it is reported as ambiguous, with no remedy.
fn single_participant_role_trailers_advisory(
    messages: &[(String, Vec<u8>)],
    contributors_at: impl Fn(&str) -> usize,
) -> Option<Advisory> {
    let mut found = Vec::new();
    let mut ambiguous = Vec::new();
    let mut first = None;
    for (commit, message) in messages {
        for issue in crate::trailers::check_contribution(message) {
            if issue.kind != "single-participant" {
                continue;
            }
            let sharing = contributors_at(&issue.value);
            if sharing > 1 {
                ambiguous.push(format!(
                    "{commit}: {}: {} ({sharing} recorded contributors share this coordinate)",
                    issue.key, issue.value
                ));
                continue;
            }
            first.get_or_insert(commit.as_str());
            found.push(format!(
                "{commit}: {}: {} ({})",
                issue.key, issue.value, issue.detail
            ));
        }
    }
    let ambiguity = (!ambiguous.is_empty()).then(|| {
        format!(
            "ambiguous role trailers: {}; the message alone cannot tell a team from one \
             participant, so keep a line when another of them did that work, which the ledger \
             records per session",
            ambiguous.join("; ")
        )
    });
    let Some(first) = first else {
        return ambiguity.map(|detail| Advisory {
            code: "single-participant-contribution-trailers",
            detail,
        });
    };
    let ambiguity = ambiguity
        .map(|text| format!("; {text}"))
        .unwrap_or_default();
    Some(Advisory {
        code: "single-participant-contribution-trailers",
        detail: format!(
            "commit role trailers credit planning or orchestration without another implementer: \
             {}; `Planned-by` and `Orchestrated-by` credit work done for another participant: \
             before integration run `arc history rewrite trailers --from {first} --edits <file>`, \
             where <file> opens with `# arc-trailer-edits/1` and holds, for each line named \
             above, `<commit>\\tdrop\\t<exact line>` to omit it; dropping trailers with \
             --edits requires a fresh snapshot and approval or declared debt{ambiguity}",
            found.join("; ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codes 8, 9 and 10 are refusals that any command can raise — claim or
    /// stage conflict, execution-role refusal, and forge-link refusal — so a
    /// caller reads them the same way whichever verb produced them. Blocker
    /// codes are `check`/`integrate` verdicts and must not shadow those, or a
    /// caller branching on `check` misreads a documented meaning. Codes that
    /// are genuinely per-command, such as `watch`'s timeout, are outside this
    /// rule and deliberately not listed.
    const CROSS_COMMAND_REFUSALS: [i32; 3] = [8, 9, 10];

    #[test]
    fn blocker_exit_codes_are_distinct_and_avoid_cross_command_refusals() {
        let blockers = [
            Blocker::Closed,
            Blocker::BranchMissing,
            Blocker::TargetUnreadable,
            Blocker::Iterating,
            Blocker::BlockedByChanges,
            Blocker::LandingPending,
            Blocker::LandsWith,
            Blocker::ReservedIdentity,
            Blocker::NeedsRebase,
            Blocker::BlockingFindings,
            Blocker::NoValidApproval,
            Blocker::GatesNotGreen,
            Blocker::AcceptanceProbesNotGreen,
            Blocker::SiblingsUnchanged,
            Blocker::SiblingsExcluded,
            Blocker::ItemsUnproved,
            Blocker::HoldActive,
        ];
        let mut seen: BTreeMap<i32, Vec<&'static str>> = BTreeMap::new();
        for blocker in blockers {
            seen.entry(blocker.exit_code())
                .or_default()
                .push(blocker.as_str());
        }
        // Closed, BranchMissing and TargetUnreadable deliberately share 6: each means
        // the change is not in a workable state and a caller acts identically on them.
        for (code, names) in &seen {
            assert!(
                names.len() == 1 || *code == 6,
                "exit {code} is shared by {names:?}; only 6 may be shared"
            );
            assert!(
                !CROSS_COMMAND_REFUSALS.contains(code),
                "blocker {names:?} took exit {code}, which is a cross-command refusal"
            );
        }
        assert_eq!(
            Blocker::AcceptanceProbesNotGreen.exit_code(),
            12,
            "the probe blocker must keep its own code"
        );
        assert_eq!(
            Blocker::SiblingsUnchanged.exit_code(),
            22,
            "the siblings-unchanged blocker must keep its own code"
        );
        assert_eq!(
            Blocker::SiblingsExcluded.exit_code(),
            24,
            "the siblings-excluded blocker must keep its own code"
        );
        assert_eq!(
            Blocker::ItemsUnproved.exit_code(),
            23,
            "the unproved-items blocker must keep its own code"
        );
    }

    #[test]
    fn readiness_with_any_blocker_is_not_ready_and_exits_non_zero() {
        let clear = Readiness::new(Vec::new());
        assert!(clear.ready());
        assert_eq!(clear.exit_code(), 0);
        for blocker in blockers::PRIORITY {
            let readiness = Readiness::new(vec![blocker]);
            assert!(!readiness.ready(), "{}", blocker.as_str());
            assert_eq!(readiness.exit_code(), blocker.exit_code());
            assert_ne!(readiness.exit_code(), 0, "{}", blocker.as_str());
        }
        let every = Readiness::new(blockers::PRIORITY.to_vec());
        assert!(!every.ready());
        assert_eq!(every.exit_code(), blockers::PRIORITY[0].exit_code());
    }

    #[test]
    fn readiness_serializes_both_spellings_from_the_list() {
        assert_eq!(
            serde_json::to_string(&Readiness::new(Vec::new())).unwrap(),
            r#"{"ready_to_integrate":true,"integrate_ready":true,"blockers":[]}"#
        );
        assert_eq!(
            serde_json::to_string(&Readiness::new(vec![Blocker::HoldActive])).unwrap(),
            r#"{"ready_to_integrate":false,"integrate_ready":false,"blockers":["hold-active"]}"#
        );
    }

    /// The advice names placeholder role lines only: a fresh coordinate is
    /// what a line should carry, and a malformed value is `--check`'s own
    /// report, not a coordinate somebody failed to establish.
    #[test]
    fn placeholder_advice_names_each_commit_and_placeholder_line() {
        let messages = vec![
            (
                "c1".to_string(),
                b"feat: one\n\nImplemented-by: codex:gpt-6.1-sol#xhigh\nPlanned-by: codex\n"
                    .to_vec(),
            ),
            (
                "c2".to_string(),
                b"feat: two\n\nOrchestrated-by: codex:unknown\nImplemented-by: \
                  codex:019f0000-0000-7000-8000-00000000000a\n"
                    .to_vec(),
            ),
        ];
        let advisory = placeholder_role_trailers_advisory(&messages).unwrap();
        assert_eq!(advisory.code, "placeholder-contribution-trailers");
        assert!(advisory
            .detail
            .contains("c2: Orchestrated-by: codex:unknown (a placeholder is not a coordinate)"));
        assert!(advisory.detail.contains(
            "c2: Implemented-by: codex:019f0000-0000-7000-8000-00000000000a (a session id is not a model)"
        ));
        assert!(advisory.detail.contains("--from c2 --edits <file>"));
        assert!(advisory.detail.contains("arc-trailer-edits/1"));
        assert!(!advisory.detail.contains("--drop"), "{}", advisory.detail);
        assert!(!advisory.detail.contains("c1"), "{}", advisory.detail);
        assert!(placeholder_role_trailers_advisory(&messages[..1]).is_none());
    }

    #[test]
    fn single_participant_advice_names_each_commit_and_line() {
        let messages = vec![
            (
                "c1".to_string(),
                b"feat: multi\n\nPlanned-by: claude:lead#high\nImplemented-by: codex:worker#medium\nOrchestrated-by: claude:lead#high\n"
                    .to_vec(),
            ),
            (
                "c2".to_string(),
                b"feat: solo\n\nPlanned-by: claude:lead#high\nImplemented-by: claude:lead#high\nOrchestrated-by: claude:lead#high\n"
                    .to_vec(),
            ),
        ];
        let solo = |_: &str| 1;
        let advisory = single_participant_role_trailers_advisory(&messages, solo).unwrap();
        assert_eq!(advisory.code, "single-participant-contribution-trailers");
        assert!(
            advisory.detail.contains("c2: Planned-by: claude:lead#high"),
            "{}",
            advisory.detail
        );
        assert!(
            advisory
                .detail
                .contains("c2: Orchestrated-by: claude:lead#high"),
            "{}",
            advisory.detail
        );
        assert!(advisory.detail.contains("--from c2 --edits <file>"));
        assert!(advisory.detail.contains("arc-trailer-edits/1"));
        assert!(!advisory.detail.contains("c1"), "{}", advisory.detail);
        assert!(single_participant_role_trailers_advisory(&messages[..1], solo).is_none());

        // Several recorded sessions at one coordinate: ambiguous, no remedy.
        let shared = single_participant_role_trailers_advisory(&messages, |_| 4).unwrap();
        assert_eq!(shared.code, "single-participant-contribution-trailers");
        assert!(
            shared
                .detail
                .contains("4 recorded contributors share this coordinate"),
            "{}",
            shared.detail
        );
        assert!(!shared.detail.contains("--edits"), "{}", shared.detail);
    }

    #[test]
    fn probe_timeout_failure_judges_timed_out_exceeded_and_unmeasured() {
        assert_eq!(
            probe_timeout_failure(true, Some(100), None),
            Some(ProbeTimeoutFailure::TimedOut)
        );
        assert_eq!(
            probe_timeout_failure(true, None, Some(1)),
            Some(ProbeTimeoutFailure::TimedOut)
        );
        assert_eq!(probe_timeout_failure(false, None, None), None);
        assert_eq!(probe_timeout_failure(false, Some(60_000), None), None);
        assert_eq!(probe_timeout_failure(false, Some(1000), Some(1)), None);
        assert_eq!(
            probe_timeout_failure(false, Some(1001), Some(1)),
            Some(ProbeTimeoutFailure::ExceededLiveTimeout {
                run_ms: 1001,
                timeout_seconds: 1,
            })
        );
        assert_eq!(
            probe_timeout_failure(false, None, Some(1)),
            Some(ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds: 1 })
        );
    }

    fn test_event(
        id: &str,
        actor: &str,
        model: Option<&str>,
        payload: serde_json::Value,
    ) -> crate::model::Event {
        let mut obj = serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": id,
            "repository_id": "repo",
            "change_id": "chg",
            "actor": actor,
            "created_at": "2026-10-01T00:00:00Z",
        });
        if let Some(model) = model {
            obj["model"] = serde_json::json!(model);
        }
        obj.as_object_mut()
            .unwrap()
            .extend(payload.as_object().unwrap().clone());
        serde_json::from_value(obj).unwrap()
    }

    fn empty_blocker_status() -> BlockerStatus {
        BlockerStatus {
            schema: BLOCKER_STATUS_SCHEMA,
            blocked: false,
            blockers_ready: Vec::new(),
        }
    }

    #[test]
    fn probe_statuses_rejects_dirty_moved_or_mismatched_tree_final_probe() {
        let base_rev = "1".repeat(40);
        let head_rev = "2".repeat(40);
        let head_tree = "3".repeat(40);
        let dirty_tree = "4".repeat(40);
        let brief_id = "01J00000000000000000000002";

        let base_events = vec![
            test_event(
                "01J00000000000000000000001",
                "author",
                None,
                serde_json::json!({
                    "event_type": "change-opened",
                    "slug": "probe-clean",
                    "title": "probe clean check",
                    "profile": "local",
                    "target_branch": "master",
                    "branch": "arc/probe-clean",
                    "base": base_rev,
                }),
            ),
            test_event(
                brief_id,
                "author",
                None,
                serde_json::json!({
                    "event_type": "brief-recorded",
                    "body": "contract",
                    "base_revision": base_rev,
                    "acceptance_probes": [{"name": "marker", "command": "true"}],
                }),
            ),
            test_event(
                "01J00000000000000000000003",
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": "ps-1",
                    "base": base_rev,
                    "head": head_rev,
                    "brief_ref": {"event_id": brief_id},
                }),
            ),
            test_event(
                "01J00000000000000000000004",
                "author",
                None,
                serde_json::json!({
                    "event_type": "verification-recorded",
                    "command": "true",
                    "revision": base_rev,
                    "result": "fail",
                    "exit_code": 1,
                    "hostname": "host",
                    "probe": {
                        "brief_event_id": brief_id,
                        "name": "marker",
                        "phase": "baseline",
                    },
                }),
            ),
        ];

        let run_case = |extra: Vec<crate::model::Event>| -> StatusReport {
            let mut events = base_events.clone();
            events.extend(extra);
            let state = state::reduce(&events).unwrap();
            build_as_of(
                &state,
                &GatesFile::default(),
                &PolicyFile::default(),
                false,
                empty_blocker_status(),
                Vec::new(),
                Utc::now(),
                None,
                None,
            )
            .unwrap()
        };

        let final_probe_event = |id: &str,
                                 attested: bool,
                                 tested_tree: Option<&str>,
                                 worktree_dirty: Option<bool>,
                                 tree_moved: bool| {
            let mut payload = serde_json::json!({
                "event_type": "verification-recorded",
                "command": "true",
                "revision": head_rev,
                "tree": head_tree,
                "result": "pass",
                "hostname": "host",
                "attested": attested,
                "tree_moved": tree_moved,
                "probe": {
                    "brief_event_id": brief_id,
                    "name": "marker",
                    "phase": "final",
                },
            });
            if let Some(tree) = tested_tree {
                payload["tested_tree"] = serde_json::json!(tree);
            }
            if let Some(dirty) = worktree_dirty {
                payload["worktree_dirty"] = serde_json::json!(dirty);
            }
            test_event(id, "author", None, payload)
        };

        // Dirty worktree without waiver must not discharge.
        let dirty = run_case(vec![final_probe_event(
            "01J00000000000000000000005",
            false,
            Some(&dirty_tree),
            Some(true),
            false,
        )]);
        assert!(!dirty.probes[0].discriminating_at_head);
        assert!(dirty
            .blockers()
            .contains(&Blocker::AcceptanceProbesNotGreen));

        // Worktree that moved mid-run must not discharge.
        let moved = run_case(vec![final_probe_event(
            "01J00000000000000000000005",
            false,
            Some(&head_tree),
            Some(false),
            true,
        )]);
        assert!(!moved.probes[0].discriminating_at_head);

        // Clean flag with mismatched tested_tree must not discharge.
        let wrong_tree = run_case(vec![final_probe_event(
            "01J00000000000000000000005",
            false,
            Some(&dirty_tree),
            Some(false),
            false,
        )]);
        assert!(!wrong_tree.probes[0].discriminating_at_head);

        // Eligible dirty-tree waiver for head_rev excuses dirty, unmoved probe evidence.
        let waived = run_case(vec![
            final_probe_event(
                "01J00000000000000000000005",
                false,
                Some(&dirty_tree),
                Some(true),
                false,
            ),
            test_event(
                "01J00000000000000000000006",
                "lead",
                None,
                serde_json::json!({
                    "event_type": "dirty-tree-waived",
                    "reason": "untracked log file",
                    "revision": head_rev,
                }),
            ),
        ]);
        assert!(waived.probes[0].discriminating_at_head);

        // Clean, unmoved probe matching head_tree discharges.
        let clean = run_case(vec![final_probe_event(
            "01J00000000000000000000005",
            false,
            Some(&head_tree),
            Some(false),
            false,
        )]);
        assert!(clean.probes[0].discriminating_at_head);

        // Attested final pass discharges without local tree provenance.
        let attested = run_case(vec![final_probe_event(
            "01J00000000000000000000005",
            true,
            None,
            None,
            false,
        )]);
        assert!(attested.probes[0].discriminating_at_head);
    }

    #[test]
    fn reviewed_with_findings_requires_assessed_clearance_on_changes_requested() {
        let base_rev = "1".repeat(40);
        let head_rev = "2".repeat(40);
        let make_state = |reviewer: &str, model: Option<&str>| {
            let events = vec![
                test_event(
                    "01J00000000000000000000001",
                    "author",
                    None,
                    serde_json::json!({
                        "event_type": "change-opened",
                        "slug": "assessed-cr",
                        "title": "assessed cr check",
                        "profile": "local",
                        "target_branch": "master",
                        "branch": "arc/assessed-cr",
                        "base": base_rev,
                        "review_rounds": 1,
                    }),
                ),
                test_event(
                    "01J00000000000000000000002",
                    "author",
                    None,
                    serde_json::json!({
                        "event_type": "patchset-added",
                        "patchset_id": "ps-1",
                        "base": base_rev,
                        "head": head_rev,
                    }),
                ),
                test_event(
                    "01J00000000000000000000003",
                    reviewer,
                    model,
                    serde_json::json!({
                        "event_type": "finding-added",
                        "finding_id": "f-1",
                        "blocking": true,
                        "severity": "major",
                        "summary": "fix edge case",
                        "patchset_id": "ps-1",
                    }),
                ),
                test_event(
                    "01J00000000000000000000004",
                    reviewer,
                    model,
                    serde_json::json!({
                        "event_type": "verdict-recorded",
                        "patchset_id": "ps-1",
                        "verdict": "changes-requested",
                    }),
                ),
                test_event(
                    "01J00000000000000000000005",
                    "author",
                    None,
                    serde_json::json!({
                        "event_type": "disposition-recorded",
                        "finding_id": "f-1",
                        "status": "resolved",
                    }),
                ),
            ];
            state::reduce(&events).unwrap()
        };

        let mut assessed_policy = PolicyFile::default();
        assessed_policy.policy.review_clearance = crate::policy::ReviewClearance::Assessed;

        let mut resolutions = BTreeMap::new();
        resolutions.insert("f-1".to_string(), ResolutionCommitStatus::Unbound);

        // Agent without ladder clearance has a clearance gap under assessed policy.
        let unassessed_agent = make_state("reviewer-bot", Some("codex:gpt-5#high"));
        assert_eq!(
            eligible_cr_rounds(&unassessed_agent, &assessed_policy, &|_| true),
            0
        );
        let latest = unassessed_agent.latest_patchset().unwrap();
        let verdict = unassessed_agent.latest_verdict().unwrap();
        assert!(matches!(
            reviewed_with_findings(
                &unassessed_agent,
                &assessed_policy,
                None,
                1,
                None,
                latest,
                verdict,
                &resolutions,
                &[],
                &[],
                &|_| true,
            ),
            ReviewedWithFindingsOutcome::Inapplicable
        ));

        // Under legacy policy the same CR qualifies.
        let legacy_policy = PolicyFile::default();
        assert_eq!(
            eligible_cr_rounds(&unassessed_agent, &legacy_policy, &|_| true),
            1
        );
        assert!(matches!(
            reviewed_with_findings(
                &unassessed_agent,
                &legacy_policy,
                None,
                1,
                None,
                latest,
                verdict,
                &resolutions,
                &[],
                &[],
                &|_| true,
            ),
            ReviewedWithFindingsOutcome::Qualified(_)
        ));

        // Under assessed policy a clearing human reviewer qualifies.
        let clearing_human = make_state("Reviewer <reviewer@example.com>", None);
        assert_eq!(
            eligible_cr_rounds(&clearing_human, &assessed_policy, &|_| true),
            1
        );
        let latest_h = clearing_human.latest_patchset().unwrap();
        let verdict_h = clearing_human.latest_verdict().unwrap();
        assert!(matches!(
            reviewed_with_findings(
                &clearing_human,
                &assessed_policy,
                None,
                1,
                None,
                latest_h,
                verdict_h,
                &resolutions,
                &[],
                &[],
                &|_| true,
            ),
            ReviewedWithFindingsOutcome::Qualified(_)
        ));
    }

    #[test]
    fn replayed_approval_follows_patchset_index_across_ps99_to_ps100() {
        let dir = tempfile::tempdir().unwrap();
        gitio::git(dir.path(), &["init"]).unwrap();
        gitio::git(dir.path(), &["config", "user.name", "Test"]).unwrap();
        gitio::git(dir.path(), &["config", "user.email", "test@example.com"]).unwrap();
        gitio::git(dir.path(), &["config", "commit.gpgsign", "false"]).unwrap();

        std::fs::write(dir.path().join("base.txt"), "base\n").unwrap();
        gitio::git(dir.path(), &["add", "base.txt"]).unwrap();
        gitio::git(dir.path(), &["commit", "-m", "base1"]).unwrap();
        let base1 = gitio::head(dir.path()).unwrap();

        std::fs::write(dir.path().join("work.txt"), "feature\n").unwrap();
        gitio::git(dir.path(), &["add", "work.txt"]).unwrap();
        gitio::git(dir.path(), &["commit", "-m", "feature"]).unwrap();
        let head1 = gitio::head(dir.path()).unwrap();

        gitio::git(dir.path(), &["checkout", &base1]).unwrap();
        std::fs::write(dir.path().join("other.txt"), "target move\n").unwrap();
        gitio::git(dir.path(), &["add", "other.txt"]).unwrap();
        gitio::git(dir.path(), &["commit", "-m", "base2"]).unwrap();
        let base2 = gitio::head(dir.path()).unwrap();

        std::fs::write(dir.path().join("work.txt"), "feature\n").unwrap();
        gitio::git(dir.path(), &["add", "work.txt"]).unwrap();
        gitio::git(dir.path(), &["commit", "-m", "feature replayed"]).unwrap();
        let head2 = gitio::head(dir.path()).unwrap();

        let mut events = vec![test_event(
            "01J00000000000000000000000",
            "author",
            None,
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "ps100",
                "title": "patchset 100 replay",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/ps100",
                "base": base1,
            }),
        )];
        for n in 1..=99 {
            events.push(test_event(
                &format!("01J0000000000000000000{n:04}"),
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": format!("ps-{n}"),
                    "base": base1,
                    "head": head1,
                }),
            ));
        }
        events.push(test_event(
            "01J00000000000000000000200",
            "reviewer",
            None,
            serde_json::json!({
                "event_type": "verdict-recorded",
                "patchset_id": "ps-99",
                "verdict": "approved",
            }),
        ));
        events.push(test_event(
            "01J00000000000000000000201",
            "author",
            None,
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-100",
                "base": base2,
                "head": head2,
                "replayed_identical_from": "ps-99",
            }),
        ));
        let state = state::reduce(&events).unwrap();
        let latest = state.latest_patchset().unwrap();
        assert_eq!(latest.id, "ps-100");
        let replay = replayed_approval(&state, Some(dir.path()), latest, &[]).unwrap();
        assert_eq!(replay.reviewed_patchset, "ps-99");
        assert_eq!(replay.reviewed_base, base1);
        assert_eq!(replay.replayed_base, base2);

        // Self-referential or forward replay pointer must be rejected.
        let mut bad_state = state.clone();
        bad_state
            .patchsets
            .last_mut()
            .unwrap()
            .replayed_identical_from = Some("ps-100".into());
        assert!(replayed_approval(
            &bad_state,
            Some(dir.path()),
            bad_state.latest_patchset().unwrap(),
            &[],
        )
        .is_none());
    }

    #[test]
    fn fork_branch_routes_next_action_and_select_mode_updates_provisional_refusal() {
        let base_rev = "1".repeat(40);
        let head_rev = "2".repeat(40);
        let events = vec![
            test_event(
                "01J00000000000000000000001",
                "author",
                None,
                serde_json::json!({
                    "event_type": "change-opened",
                    "slug": "fork-routing",
                    "title": "fork routing",
                    "profile": "local",
                    "target_branch": "master",
                    "branch": "fork/demo",
                    "base": base_rev,
                }),
            ),
            test_event(
                "01J00000000000000000000002",
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": "ps-1",
                    "base": base_rev,
                    "head": head_rev,
                }),
            ),
        ];
        let state = state::reduce(&events).unwrap();
        let fork_report = build_as_of(
            &state,
            &GatesFile::default(),
            &PolicyFile::default(),
            false,
            empty_blocker_status(),
            Vec::new(),
            Utc::now(),
            None,
            Some("demo".into()),
        )
        .unwrap();
        assert!(fork_report.blockers().contains(&Blocker::ForkBranch));
        assert_eq!(fork_report.next_action, "promote_fork:demo");
        assert!(fork_report.review_options.is_empty());

        let mut provisional = build_as_of(
            &state,
            &GatesFile::default(),
            &PolicyFile::default(),
            false,
            empty_blocker_status(),
            Vec::new(),
            Utc::now(),
            None,
            None,
        )
        .unwrap();
        provisional.has_valid_approval = false;
        provisional.approval_waived_by_debt = false;
        provisional.next_action = "integrate".into();
        provisional.reviewed_with_findings = Some(crate::model::ReviewedWithFindings {
            verdict: "01J00000000000000000000009".into(),
            reviewed_patchset: "ps-1".into(),
            rounds: 1,
            limit: 1,
            findings: Vec::new(),
        });
        provisional.select_mode(crate::integration::Mode::Provisional, None);
        assert_eq!(
            provisional.blockers().first(),
            Some(&Blocker::IntegrationMode)
        );
        assert!(provisional.reviewed_with_findings.is_none());
        assert_eq!(provisional.next_action, "request_review");
    }

    fn init_danger_test_repo() -> (tempfile::TempDir, PathBuf, String) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        gitio::git(&root, &["init", "-b", "master"]).unwrap();
        gitio::git(&root, &["config", "user.name", "Author"]).unwrap();
        gitio::git(&root, &["config", "user.email", "author@arc-fixture.dev"]).unwrap();
        gitio::git(&root, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(root.join("README.md"), "init\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/auth.rs"),
            "pub fn check() -> bool { true }\n",
        )
        .unwrap();
        gitio::git(&root, &["add", "."]).unwrap();
        gitio::git(&root, &["commit", "-m", "init"]).unwrap();
        let base = gitio::head(&root).unwrap();
        (tmp, root, base)
    }

    fn commit_file(root: &Path, rel: &str, content: &str, msg: &str) -> String {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
        gitio::git(root, &["add", rel]).unwrap();
        gitio::git(root, &["commit", "-m", msg]).unwrap();
        gitio::head(root).unwrap()
    }

    fn danger_policy() -> PolicyFile {
        let mut policy = PolicyFile::default();
        policy.policy.forbid_self_approval = true;
        policy.danger.paths = vec!["src/auth.rs".into()];
        policy
    }

    fn open_state_with_base(
        slug: &str,
        branch: &str,
        base: &str,
        head: &str,
        blocked_by: Vec<&str>,
    ) -> ChangeState {
        let mut open_payload = serde_json::json!({
            "event_type": "change-opened",
            "slug": slug,
            "title": slug,
            "profile": "local",
            "target_branch": "master",
            "branch": branch,
            "base": base,
        });
        if !blocked_by.is_empty() {
            open_payload["blocked_by"] = serde_json::json!(blocked_by);
        }
        let events = vec![
            test_event("01J00000000000000000000101", "author", None, open_payload),
            test_event(
                "01J00000000000000000000102",
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": "ps-1",
                    "base": base,
                    "head": head,
                }),
            ),
        ];
        state::reduce(&events).unwrap()
    }

    #[test]
    fn danger_scope_rebased_untouched_and_declared_paths_use_effective_base() {
        let (_tmp, root, t0) = init_danger_test_repo();
        // Target advances with a declared dangerous edit.
        let t1 = commit_file(
            &root,
            "src/auth.rs",
            "pub fn check() -> bool { false }\n",
            "target danger edit",
        );

        // (a) Rebased non-protected change: opened at t0, rebased onto t1, edits only README.md.
        gitio::git(&root, &["checkout", "-b", "arc/rebased-safe", &t1]).unwrap();
        let safe_head = commit_file(&root, "README.md", "docs update\n", "docs update");
        let safe_state =
            open_state_with_base("rebased-safe", "arc/rebased-safe", &t0, &safe_head, vec![]);
        let policy = danger_policy();
        let merged_safe = gitio::merge_outcome(&root, &t1, &safe_head).unwrap().tree;
        let scope_safe = DangerScope::resolve(
            &safe_state,
            &policy,
            &root,
            Some(&safe_head),
            DangerResolveContext {
                target_head: Some(&t1),
                merged_tree: merged_safe.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(!scope_safe.dangerous, "{scope_safe:?}");
        assert_eq!(scope_safe.rule, DangerRule::Untouched);
        assert!(scope_safe.paths.is_empty());
        assert_eq!(
            scope_safe.opening_range.as_deref(),
            Some(format!("{t0}..{safe_head}").as_str())
        );
        assert_eq!(
            scope_safe.effective_range.as_deref(),
            Some(format!("{t1}..{safe_head}").as_str())
        );

        // (b) Rebased change touching a declared dangerous path stays DeclaredPath.
        gitio::git(&root, &["checkout", "-b", "arc/rebased-danger", &t1]).unwrap();
        let danger_head = commit_file(
            &root,
            "src/auth.rs",
            "pub fn check() -> bool { true && true }\n",
            "branch danger edit",
        );
        let danger_state = open_state_with_base(
            "rebased-danger",
            "arc/rebased-danger",
            &t0,
            &danger_head,
            vec![],
        );
        let merged_danger = gitio::merge_outcome(&root, &t1, &danger_head).unwrap().tree;
        let scope_danger = DangerScope::resolve(
            &danger_state,
            &policy,
            &root,
            Some(&danger_head),
            DangerResolveContext {
                target_head: Some(&t1),
                merged_tree: merged_danger.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(scope_danger.dangerous, "{scope_danger:?}");
        assert_eq!(scope_danger.rule, DangerRule::DeclaredPath);
        assert_eq!(scope_danger.paths, vec!["src/auth.rs"]);
        assert_eq!(
            scope_danger.opening_range.as_deref(),
            Some(format!("{t0}..{danger_head}").as_str())
        );
        assert_eq!(
            scope_danger.effective_range.as_deref(),
            Some(format!("{t1}..{danger_head}").as_str())
        );
    }

    #[test]
    fn danger_scope_guard_9a_stacked_floor_requires_explicit_authorization() {
        let (_tmp, root, t0) = init_danger_test_repo();
        // Commit P1 sits between target (t0) and child's state.base, touching a [danger] path.
        gitio::git(&root, &["checkout", "-b", "arc/parent", &t0]).unwrap();
        let p1 = commit_file(
            &root,
            "src/auth.rs",
            "pub fn check() -> bool { false }\n",
            "parent danger commit",
        );
        gitio::git(&root, &["checkout", "-b", "arc/child", &p1]).unwrap();
        let c1 = commit_file(&root, "README.md", "child docs\n", "child safe commit");

        let policy = danger_policy();
        let merged = gitio::merge_outcome(&root, &t0, &c1).unwrap().tree;

        // (c) Unowned/unblocked stacked change: Guard 9A must NOT raise effective_base to p1.
        let unblocked = open_state_with_base("child", "arc/child", &p1, &c1, vec![]);
        let scope_unblocked = DangerScope::resolve(
            &unblocked,
            &policy,
            &root,
            Some(&c1),
            DangerResolveContext {
                target_head: Some(&t0),
                merged_tree: merged.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(scope_unblocked.dangerous, "{scope_unblocked:?}");
        assert_eq!(scope_unblocked.rule, DangerRule::DeclaredPath);
        assert_eq!(scope_unblocked.paths, vec!["src/auth.rs"]);
        assert_eq!(
            scope_unblocked.opening_range.as_deref(),
            Some(format!("{p1}..{c1}").as_str())
        );
        assert_eq!(
            scope_unblocked.effective_range.as_deref(),
            Some(format!("{t0}..{c1}").as_str())
        );

        // (d) Stacked change with an active open blocked_by prerequisite covering p1: Untouched.
        let blocked = open_state_with_base("child", "arc/child", &p1, &c1, vec!["parent-chg"]);
        let mut parent_state = open_state_with_base("parent", "arc/parent", &t0, &p1, vec![]);
        parent_state.change_id = "parent-chg".into();
        let mut states = BTreeMap::new();
        states.insert("parent-chg".to_string(), parent_state);
        let prereq_heads = open_prerequisite_heads(&root, &blocked, &states);
        assert_eq!(prereq_heads, vec![p1.clone()]);
        let scope_blocked = DangerScope::resolve(
            &blocked,
            &policy,
            &root,
            Some(&c1),
            DangerResolveContext {
                target_head: Some(&t0),
                merged_tree: merged.as_deref(),
                floor: DangerFloor {
                    open_prerequisite_heads: &prereq_heads,
                    landing_earlier_heads: &[],
                },
            },
        );
        assert!(!scope_blocked.dangerous, "{scope_blocked:?}");
        assert_eq!(scope_blocked.rule, DangerRule::Untouched);
        assert!(scope_blocked.opening_range.is_none());
        assert!(scope_blocked.effective_range.is_none());

        // Also authorized when p1 is the head of an earlier member in arc land --together.
        let landing_heads = vec![p1.clone()];
        let scope_landing = DangerScope::resolve(
            &unblocked,
            &policy,
            &root,
            Some(&c1),
            DangerResolveContext {
                target_head: Some(&t0),
                merged_tree: merged.as_deref(),
                floor: DangerFloor {
                    open_prerequisite_heads: &[],
                    landing_earlier_heads: &landing_heads,
                },
            },
        );
        assert!(!scope_landing.dangerous, "{scope_landing:?}");
        assert_eq!(scope_landing.rule, DangerRule::Untouched);
    }

    #[test]
    fn danger_scope_guard_9b_crisscross_fails_closed_and_branch_merge_catches_reverts() {
        let (_tmp, root, t0) = init_danger_test_repo();
        let policy = danger_policy();

        // (e) Criss-cross merge with two merge bases fails closed as Undetermined.
        gitio::git(&root, &["checkout", "-b", "side-a", &t0]).unwrap();
        let a = commit_file(&root, "a.txt", "a\n", "commit a");
        gitio::git(&root, &["checkout", "-b", "side-b", &t0]).unwrap();
        let b = commit_file(&root, "b.txt", "b\n", "commit b");
        gitio::git(&root, &["checkout", "side-a"]).unwrap();
        gitio::git(&root, &["merge", "--no-ff", "-m", "merge b into a", &b]).unwrap();
        let m1 = gitio::head(&root).unwrap();
        gitio::git(&root, &["checkout", "side-b"]).unwrap();
        gitio::git(&root, &["merge", "--no-ff", "-m", "merge a into b", &a]).unwrap();
        let m2 = gitio::head(&root).unwrap();

        let bases = gitio::merge_bases(&root, &m1, &m2).unwrap();
        assert_eq!(
            bases.len(),
            2,
            "expected criss-cross merge bases: {bases:?}"
        );
        let cc_state = open_state_with_base("crisscross", "side-b", &t0, &m2, vec![]);
        let cc_scope = DangerScope::resolve(
            &cc_state,
            &policy,
            &root,
            Some(&m2),
            DangerResolveContext {
                target_head: Some(&m1),
                merged_tree: None,
                floor: DangerFloor::default(),
            },
        );
        assert!(cc_scope.dangerous, "{cc_scope:?}");
        assert_eq!(cc_scope.rule, DangerRule::Undetermined);

        // (f) Branch with `git merge -s ours target` reverting target's [danger] edit
        // must be caught as DeclaredPath by two-dot mb..head + merged_tree union.
        gitio::git(&root, &["checkout", "master"]).unwrap();
        let t1 = commit_file(
            &root,
            "src/auth.rs",
            "pub fn check() -> bool { /* hardened */ true }\n",
            "target hardens auth",
        );
        gitio::git(&root, &["checkout", "-b", "arc/ours-revert", &t0]).unwrap();
        let _b1 = commit_file(&root, "README.md", "branch doc\n", "branch doc");
        gitio::git(
            &root,
            &["merge", "-s", "ours", "-m", "merge target ours", &t1],
        )
        .unwrap();
        let revert_head = gitio::head(&root).unwrap();
        let merged = gitio::merge_outcome(&root, &t1, &revert_head).unwrap().tree;
        let revert_state =
            open_state_with_base("ours-revert", "arc/ours-revert", &t0, &revert_head, vec![]);
        let revert_scope = DangerScope::resolve(
            &revert_state,
            &policy,
            &root,
            Some(&revert_head),
            DangerResolveContext {
                target_head: Some(&t1),
                merged_tree: merged.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(revert_scope.dangerous, "{revert_scope:?}");
        assert_eq!(revert_scope.rule, DangerRule::DeclaredPath);
        assert_eq!(revert_scope.paths, vec!["src/auth.rs"]);
    }

    #[test]
    fn danger_scope_guard_9c_closed_and_already_contained_never_collapse() {
        let (_tmp, root, t0) = init_danger_test_repo();
        let policy = danger_policy();
        gitio::git(&root, &["checkout", "-b", "arc/already", &t0]).unwrap();
        let c1 = commit_file(
            &root,
            "src/auth.rs",
            "pub fn check() -> bool { false }\n",
            "danger commit",
        );
        // Fast-forward master to c1 outside arc so mb(master, c1) == c1 == head.
        gitio::git(&root, &["checkout", "master"]).unwrap();
        gitio::git(&root, &["merge", "--ff-only", &c1]).unwrap();
        let t_after = gitio::head(&root).unwrap();
        assert_eq!(t_after, c1);

        // (g1) Open already-contained change: mb == head && head != state.base stays DeclaredPath.
        let open_ac = open_state_with_base("already", "arc/already", &t0, &c1, vec![]);
        let merged = gitio::merge_outcome(&root, &t_after, &c1).unwrap().tree;
        let scope_ac = DangerScope::resolve(
            &open_ac,
            &policy,
            &root,
            Some(&c1),
            DangerResolveContext {
                target_head: Some(&t_after),
                merged_tree: merged.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(scope_ac.dangerous, "{scope_ac:?}");
        assert_eq!(scope_ac.rule, DangerRule::DeclaredPath);
        assert_eq!(scope_ac.paths, vec!["src/auth.rs"]);

        // (g2) Closed dangerous change with recorded closure.authorization.danger returns it
        // verbatim without consulting live target_branch.
        let closed_recorded = state::reduce(&[
            test_event(
                "01J00000000000000000000201",
                "author",
                None,
                serde_json::json!({
                    "event_type": "change-opened",
                    "slug": "closed-rec",
                    "title": "closed recorded",
                    "profile": "local",
                    "target_branch": "master",
                    "branch": "arc/closed-rec",
                    "base": t0,
                }),
            ),
            test_event(
                "01J00000000000000000000202",
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": "ps-1",
                    "base": t0,
                    "head": c1,
                }),
            ),
            test_event(
                "01J00000000000000000000203",
                "lead",
                None,
                serde_json::json!({
                    "event_type": "change-integrated",
                    "integrated_commit": c1,
                    "source_patchset_id": "ps-1",
                    "source_head": c1,
                    "target_branch": "master",
                    "target_before": t0,
                    "authorization": {
                        "gate_evidence": {},
                        "prerequisites": [],
                        "blocking_findings": [],
                        "holds": [],
                        "gates": {},
                        "policy": {
                            "forbid_self_approval": true,
                            "require_declared_actor": false,
                            "provenance_git_identity": "all"
                        },
                        "danger": {
                            "dangerous": true,
                            "rule": "declared-path",
                            "paths": ["src/auth.rs"]
                        }
                    }
                }),
            ),
        ])
        .unwrap();
        let scope_closed_rec = DangerScope::resolve(
            &closed_recorded,
            &PolicyFile::default(),
            &root,
            Some(&c1),
            DangerResolveContext {
                target_head: Some(&t_after),
                merged_tree: merged.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(scope_closed_rec.dangerous, "{scope_closed_rec:?}");
        assert_eq!(scope_closed_rec.rule, DangerRule::DeclaredPath);
        assert_eq!(scope_closed_rec.paths, vec!["src/auth.rs"]);

        // (g3) Closed change without recorded authorization.danger (asserted/legacy) falls back
        // to state.base..head and never collapses to empty via live target_branch.
        let closed_asserted = state::reduce(&[
            test_event(
                "01J00000000000000000000301",
                "author",
                None,
                serde_json::json!({
                    "event_type": "change-opened",
                    "slug": "closed-asserted",
                    "title": "closed asserted",
                    "profile": "local",
                    "target_branch": "master",
                    "branch": "arc/closed-asserted",
                    "base": t0,
                }),
            ),
            test_event(
                "01J00000000000000000000302",
                "author",
                None,
                serde_json::json!({
                    "event_type": "patchset-added",
                    "patchset_id": "ps-1",
                    "base": t0,
                    "head": c1,
                }),
            ),
            test_event(
                "01J00000000000000000000303",
                "lead",
                None,
                serde_json::json!({
                    "event_type": "change-closed",
                    "outcome": "integrated",
                    "integrated_commit": c1,
                }),
            ),
        ])
        .unwrap();
        let scope_closed_asserted = DangerScope::resolve(
            &closed_asserted,
            &policy,
            &root,
            Some(&c1),
            DangerResolveContext {
                target_head: Some(&t_after),
                merged_tree: merged.as_deref(),
                floor: DangerFloor::default(),
            },
        );
        assert!(scope_closed_asserted.dangerous, "{scope_closed_asserted:?}");
        assert_eq!(scope_closed_asserted.rule, DangerRule::DeclaredPath);
        assert_eq!(scope_closed_asserted.paths, vec!["src/auth.rs"]);
    }

    #[test]
    fn danger_scope_guard_9d_build_as_of_never_reads_live_target_ref() {
        let (_tmp, root, t0) = init_danger_test_repo();
        let policy = danger_policy();
        // Target moves to t1 touching src/auth.rs; change is opened at t0 and rebased onto t1
        // with only a docs edit.
        let t1 = commit_file(
            &root,
            "src/auth.rs",
            "pub fn check() -> bool { false }\n",
            "target danger edit",
        );
        gitio::git(&root, &["checkout", "-b", "arc/as-of", &t1]).unwrap();
        let c1 = commit_file(&root, "README.md", "docs\n", "docs edit");
        // Point master to an unrelated orphan commit or delete it: build_as_of must not read
        // refs/heads/master at all and must evaluate state.base..head.
        gitio::git(&root, &["branch", "-D", "master"]).unwrap();

        let state = open_state_with_base("as-of", "arc/as-of", &t0, &c1, vec![]);
        let report = build_as_of(
            &state,
            &GatesFile::default(),
            &policy,
            false,
            empty_blocker_status(),
            Vec::new(),
            Utc::now(),
            Some(&root),
            None,
        )
        .unwrap();
        // Because build_as_of passes target_head = None, it evaluates state.base (t0) .. head (c1)
        // directly from objects without touching refs/heads/master.
        assert!(report.danger.dangerous, "{:?}", report.danger);
        assert_eq!(report.danger.rule, DangerRule::DeclaredPath);
        assert_eq!(report.danger.paths, vec!["src/auth.rs"]);
        assert!(report.danger.opening_range.is_none());
        assert!(report.danger.effective_range.is_none());
    }

    #[test]
    fn fix_survives_in_head_fails_closed_on_deleted_symlinked_restored_or_emptied_fix_files() {
        let (_tmp, root, _t0) = init_danger_test_repo();

        // 1. Modified regular file deleted later -> Unverified (not Survives).
        commit_file(&root, "mod.rs", "broken();\n", "feat: add mod");
        let fix_mod = commit_file(&root, "mod.rs", "fixed();\n", "fix: repair mod");
        gitio::git(&root, &["rm", "-q", "mod.rs"]).unwrap();
        gitio::git(&root, &["commit", "-q", "-m", "chore: delete mod"]).unwrap();
        let del_mod = gitio::git(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            fix_survives_in_head(&root, &fix_mod, &del_mod),
            FixSurvival::Unverified {
                by: Some(del_mod.clone())
            }
        );

        // 2. Modified regular file emptied later -> Unverified (not Survives).
        commit_file(&root, "empty_mod.rs", "broken();\n", "feat: add empty_mod");
        let fix_empty_mod =
            commit_file(&root, "empty_mod.rs", "fixed();\n", "fix: repair empty_mod");
        let emptied_mod = commit_file(&root, "empty_mod.rs", "", "chore: empty file");
        assert_eq!(
            fix_survives_in_head(&root, &fix_empty_mod, &emptied_mod),
            FixSurvival::Unverified {
                by: Some(emptied_mod.clone())
            }
        );

        // 3. Newly added fix file emptied later -> Reverted (not Survives).
        let fix_added = commit_file(
            &root,
            "guard.rs",
            "pub fn guard() -> bool { true }\n",
            "fix: add guard module",
        );
        let emptied_added = commit_file(&root, "guard.rs", "   \n", "chore: gut guard");
        assert_eq!(
            fix_survives_in_head(&root, &fix_added, &emptied_added),
            FixSurvival::Reverted {
                by: Some(emptied_added.clone())
            }
        );

        // Positive control: newly added fix file with legitimate follow-up edit survives.
        let fix_added_ok = commit_file(
            &root,
            "guard_ok.rs",
            "pub fn guard() -> bool { true }\n",
            "fix: add guard_ok",
        );
        let refined_added = commit_file(
            &root,
            "guard_ok.rs",
            "pub fn guard() -> bool { true }\npub fn extra() {}\n",
            "feat: extend guard_ok",
        );
        assert_eq!(
            fix_survives_in_head(&root, &fix_added_ok, &refined_added),
            FixSurvival::Survives
        );

        // 4. Deleted defective file restored later with 1-byte change -> Unverified.
        commit_file(&root, "bad.rs", "unsafe_op();\n", "feat: add bad");
        gitio::git(&root, &["rm", "-q", "bad.rs"]).unwrap();
        gitio::git(&root, &["commit", "-q", "-m", "fix: delete bad"]).unwrap();
        let fix_del = gitio::git(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let restored_del = commit_file(
            &root,
            "bad.rs",
            "unsafe_op(); // back\n",
            "chore: restore bad with comment",
        );
        assert_eq!(
            fix_survives_in_head(&root, &fix_del, &restored_del),
            FixSurvival::Unverified {
                by: Some(restored_del.clone())
            }
        );

        // 5. Modified regular file replaced with a symlink -> Unverified.
        #[cfg(unix)]
        {
            commit_file(&root, "sym.rs", "broken();\n", "feat: add sym");
            let fix_sym = commit_file(&root, "sym.rs", "fixed();\n", "fix: repair sym");
            std::fs::remove_file(root.join("sym.rs")).unwrap();
            std::os::unix::fs::symlink("guard_ok.rs", root.join("sym.rs")).unwrap();
            gitio::git(&root, &["add", "sym.rs"]).unwrap();
            gitio::git(
                &root,
                &["commit", "-q", "-m", "chore: replace with symlink"],
            )
            .unwrap();
            let sym_commit = gitio::git(&root, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            assert_eq!(
                fix_survives_in_head(&root, &fix_sym, &sym_commit),
                FixSurvival::Unverified {
                    by: Some(sym_commit)
                }
            );

            // 6. Symlink replaced with a regular file, later emptied.
            std::fs::remove_file(root.join("sym.rs")).unwrap();
            let fix_regular = commit_file(&root, "sym.rs", "fixed();\n", "fix: write sym");
            let emptied = commit_file(&root, "sym.rs", "", "chore: empty sym");
            assert_eq!(
                fix_survives_in_head(&root, &fix_regular, &emptied),
                FixSurvival::Reverted { by: Some(emptied) }
            );

            // 7. A script the fix only made executable, later emptied.
            use std::os::unix::fs::PermissionsExt;
            commit_file(&root, "run.sh", "echo ok\n", "feat: add script");
            std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            gitio::git(&root, &["commit", "-qam", "fix: make script executable"]).unwrap();
            let fix_mode = gitio::git(&root, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            let edited = commit_file(&root, "run.sh", "echo fine\n", "chore: reword");
            assert_eq!(
                fix_survives_in_head(&root, &fix_mode, &edited),
                FixSurvival::Survives
            );
            let emptied = commit_file(&root, "run.sh", "", "chore: empty script");
            assert_eq!(
                fix_survives_in_head(&root, &fix_mode, &emptied),
                FixSurvival::Reverted { by: Some(emptied) }
            );
        }
    }
}
