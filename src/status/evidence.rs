use super::*;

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
pub(super) enum ProbeSite<'a> {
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
pub(super) enum ProbeSubject {
    Checkout(PathBuf),
    Owned(Box<dyn EvaluationCheckout>),
    Unobservable,
}

impl ProbeSubject {
    pub(super) fn resolve(
        site: &ProbeSite<'_>,
        tree: Option<&str>,
        state: &ChangeState,
    ) -> Result<Self> {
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

    pub(super) fn path(&self) -> Option<&Path> {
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

pub(super) fn is_false(value: &bool) -> bool {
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
