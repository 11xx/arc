use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod attribution;
mod briefs;
mod claims;
mod cost;
mod debt;
mod landing;
mod payload;
mod review;
mod verification;
pub use attribution::*;
pub use briefs::*;
pub use claims::*;
pub use cost::*;
pub use debt::*;
pub use landing::*;
pub use payload::*;
pub use review::*;
pub use verification::*;

/// One operation's outcome, including whether its durable admission published.
#[derive(Debug, Clone, Serialize)]
pub struct OperationResult<T> {
    pub exit_code: i32,
    pub published: bool,
    pub output: T,
}
impl<T: Default> OperationResult<T> {
    pub fn unpublished(exit_code: i32) -> Self {
        Self {
            exit_code,
            published: false,
            output: T::default(),
        }
    }
}

/// A failed durable operation reports whether publication occurred.
#[derive(Debug)]
pub struct OperationFailure {
    pub published: bool,
    pub message: String,
}
impl std::fmt::Display for OperationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "publication published={}: {}",
            self.published, self.message
        )
    }
}
impl std::error::Error for OperationFailure {}

/// One-off review-round limit accepted on the CLI (`--review-rounds` and
/// `arc review-rounds`): either a positive round count (`1`, `2`, ...) or
/// `unlimited` to lift the built-in routing brake and any policy round cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewRoundsArg {
    Count(std::num::NonZeroU32),
    Unlimited,
}

impl std::fmt::Display for ReviewRoundsArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Count(n) => write!(f, "{n}"),
            Self::Unlimited => f.write_str("unlimited"),
        }
    }
}

impl std::str::FromStr for ReviewRoundsArg {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed == "unlimited" {
            return Ok(Self::Unlimited);
        }
        trimmed
            .parse::<std::num::NonZeroU32>()
            .map(Self::Count)
            .map_err(|_| {
                format!("invalid review rounds `{raw}`: expected a positive integer or `unlimited`")
            })
    }
}

/// Scope of a post-integration contribution-role correction.
///
/// Always ledger-only: names the integrated change as a whole, exact commits
/// in its shipped range, or an explicit `base..head` sub-range of its shipped
/// commits. `commits` on `Range` retains the resolved commit SHAs at recording
/// time so replay and projection remain deterministic without invoking Git.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RoleCorrectionScope {
    /// Applies across the integrated change unless narrowed by a commit/range
    /// exception.
    Change,
    /// Applies to exact commit SHAs belonging to the integrated change.
    Commits { commits: Vec<String> },
    /// Applies to commits in `base..head` within the integrated change.
    Range {
        base: String,
        head: String,
        commits: Vec<String>,
    },
}

impl RoleCorrectionScope {
    /// Exact commit SHAs covered by a commit- or range-scoped correction, or
    /// `None` for a change-wide correction.
    pub fn commits(&self) -> Option<&[String]> {
        match self {
            Self::Change => None,
            Self::Commits { commits } | Self::Range { commits, .. } => Some(commits.as_slice()),
        }
    }

    /// Whether this scope covers `commit_sha`.
    pub fn covers_commit(&self, commit_sha: &str) -> bool {
        match self {
            Self::Change => true,
            Self::Commits { commits } | Self::Range { commits, .. } => {
                commits.iter().any(|sha| sha == commit_sha)
            }
        }
    }

    /// Validate structural invariants for replay and write paths.
    pub fn validate(&self) -> anyhow::Result<()> {
        let valid_sha = |s: &str| {
            let s = s.trim();
            s.len() >= 7 && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
        };
        match self {
            Self::Change => Ok(()),
            Self::Commits { commits } => {
                anyhow::ensure!(
                    !commits.is_empty(),
                    "commit-scoped role correction requires at least one commit"
                );
                let mut seen = std::collections::BTreeSet::new();
                for sha in commits {
                    anyhow::ensure!(
                        valid_sha(sha),
                        "invalid commit SHA {sha:?} in role correction scope"
                    );
                    anyhow::ensure!(
                        seen.insert(sha.as_str()),
                        "duplicate commit SHA {sha:?} in role correction scope"
                    );
                }
                Ok(())
            }
            Self::Range {
                base,
                head,
                commits,
            } => {
                anyhow::ensure!(
                    valid_sha(base) && valid_sha(head),
                    "invalid range endpoints {base:?}..{head:?} in role correction scope"
                );
                anyhow::ensure!(
                    !commits.is_empty(),
                    "range-scoped role correction requires at least one resolved commit"
                );
                let mut seen = std::collections::BTreeSet::new();
                for sha in commits {
                    anyhow::ensure!(
                        valid_sha(sha),
                        "invalid commit SHA {sha:?} in role correction range"
                    );
                    anyhow::ensure!(
                        seen.insert(sha.as_str()),
                        "duplicate commit SHA {sha:?} in role correction range"
                    );
                }
                Ok(())
            }
        }
    }

    /// Human-readable one-line description of this scope.
    pub fn describe(&self) -> String {
        fn short(sha: &str) -> &str {
            &sha[..sha.len().min(8)]
        }
        match self {
            Self::Change => "change".to_string(),
            Self::Commits { commits } => {
                let list: Vec<&str> = commits.iter().map(|s| short(s)).collect();
                if list.len() == 1 {
                    format!("commit {}", list[0])
                } else {
                    format!("commits {}", list.join(", "))
                }
            }
            Self::Range {
                base,
                head,
                commits,
            } => format!(
                "range {}..{} ({} commit{})",
                short(base),
                short(head),
                commits.len(),
                if commits.len() == 1 { "" } else { "s" }
            ),
        }
    }
}

/// The envelope version emitted by ordinary events.
pub const SCHEMA_VERSION: u32 = 7;

/// The newest ledger format this build understands.
pub const STORE_FORMAT: u32 = 17;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplacedClaim {
    pub claim_id: String,
    pub actor: String,
    pub harness: String,
    pub session: String,
    pub stage: String,
    /// Why the lease was cut short, as the caller wrote it. Present when a
    /// takeover displaced a claim the rules would otherwise have protected;
    /// absent when the claim was already stale or expired and no reason was
    /// given. Arc records the text and verifies nothing: the evidence it
    /// names lives outside the ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BriefRef {
    pub event_id: String,
}

/// A journal artifact a patchset was framed by.
///
/// The link carries identifiers and a digest, never the artifact's text: a
/// reader follows the filename to the store that holds it, and the digest
/// says whether the body is still the one that framed the work. Nothing here
/// promises the file survives — keeping a recording is not arc's promise.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalArtifactRef {
    /// The artifact's filename inside the journal directory.
    pub file: String,
    /// `sha256:` over the body read when the link was recorded.
    pub digest: String,
    /// Which framing operation the link came from. Absent on links recorded
    /// before arc named their source, which says nothing about how they were
    /// supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<JournalRefVia>,
}

/// Where a patchset's journal link came from: the artifact the change was
/// opened from, the plan its brief names, or an explicit `--journal-ref`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum JournalRefVia {
    Begin,
    Brief,
    Flag,
}

impl JournalRefVia {
    pub fn as_str(self) -> &'static str {
        match self {
            JournalRefVia::Begin => "begin",
            JournalRefVia::Brief => "brief",
            JournalRefVia::Flag => "flag",
        }
    }
}

/// One append-only ledger entry. The envelope is common to every event;
/// the payload is internally tagged by `event_type`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub schema_version: u32,
    pub event_id: String,
    pub repository_id: String,
    pub change_id: String,
    pub actor: String,
    /// Where `actor` came from. An identity nobody claimed is not evidence of
    /// who acted, and once appended it can never be corrected, so a derived
    /// view has to be able to tell a declared identity from an assumed one.
    /// Absent on events written before this was recorded, which is `unknown`
    /// rather than declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_source: Option<ActorSource>,
    /// The checkout's `git config user.name` when `actor` was derived from the
    /// harness session: whoever configured the checkout the agent ran in, not
    /// a claim about who acted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    /// The subject an action is performed for when a lead runs delegated
    /// ceremony. `actor` stays the invoker who ran the command; the effective
    /// author of the event is `on_behalf_of.unwrap_or(actor)`. Additive:
    /// serialized only when set, so old events and bundles round-trip intact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(flatten)]
    pub model_provenance: ModelProvenance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Private acting-session link. Ledger and journal records may carry it;
    /// Git commits, changelogs, trailers, and forge text must not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_link: Option<String>,
    /// What the harness's own store said about `session` when the event was
    /// written, whether detection supplied the session or the caller declared
    /// it. A session id arrives from the environment or a flag and can name
    /// no session the harness ever wrote; this is the record that the store
    /// backed it, or did not. Absent when the event names no harness and
    /// session, and on events from builds that recorded it only for detected
    /// sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_resolution: Option<SessionResolution>,
    /// Why the store did not corroborate `session`, as one bounded line.
    /// Present exactly beside an `uncorroborated` or `unresolved` verdict, so
    /// a failed lookup is never read as a recording the store lacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_resolution_reason: Option<String>,
    /// The arc process that wrote the event (`inv-` and a lowercase ULID),
    /// shared by every event that process wrote. Absent on events written
    /// before arc recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    /// How long, in wall milliseconds, that process had been running when it
    /// issued the event's identity. Written together with `invocation_id` and
    /// `invocation_gated_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_elapsed_ms: Option<u64>,
    /// The gate run and preparation time, in milliseconds, on the receipts
    /// that process had recorded by then which landing gate and preparation
    /// time count (`Payload::landing_gate_time`). Written together with
    /// `invocation_id` and `invocation_elapsed_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_gated_ms: Option<u64>,
    pub created_at: DateTime<Utc>,
    #[serde(flatten)]
    pub payload: Payload,
}

/// What this process has recorded, for the invocation stamp: the kind of
/// each gate run it started, and the gate run and preparation time on the
/// receipts landing time counts, `None` once one of them lacked either.
struct Recorded {
    runs: BTreeMap<String, GateEvent>,
    gated_ms: Option<u64>,
}

static RECORDED: std::sync::Mutex<Recorded> = std::sync::Mutex::new(Recorded {
    runs: BTreeMap::new(),
    gated_ms: Some(0),
});

impl Event {
    /// Record this process, its running time and the gate and preparation
    /// time it has recorded on the event, counting the event itself when it
    /// is a receipt landing time counts. The three are written together, or
    /// none of them when that gate time is unknown. Called once, as the
    /// event's identity is issued.
    pub fn stamp_invocation(&mut self) {
        let mut recorded = RECORDED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &self.payload {
            Payload::VerificationRunStarted { event: kind, .. } => {
                recorded.runs.insert(self.event_id.clone(), *kind);
            }
            Payload::VerificationRecorded { run_id, .. } => {
                let kind = run_id
                    .as_ref()
                    .and_then(|run| recorded.runs.get(run))
                    .copied()
                    .unwrap_or_default();
                if let Some((run_ms, prepare_ms)) = self.payload.landing_gate_time(kind) {
                    recorded.gated_ms = recorded.gated_ms.and_then(|total| {
                        [run_ms, prepare_ms]
                            .into_iter()
                            .try_fold(total, |total, ms| total.checked_add(ms?))
                    });
                }
            }
            _ => {}
        }
        let gated_ms = recorded.gated_ms;
        self.invocation_id = gated_ms.map(|_| crate::ids::invocation_id().to_string());
        self.invocation_elapsed_ms = gated_ms.map(|_| crate::perf::elapsed_ms());
        self.invocation_gated_ms = gated_ms;
    }

    /// A sessionless worker declaration belongs to the subject. Only
    /// separately recorded evidence can name the recorder's model.
    pub(crate) fn recorder_model(&self) -> Option<&str> {
        if self.model_provenance.model_source == Some(ModelSource::Flag)
            && self
                .on_behalf_of
                .as_deref()
                .and_then(crate::coordinate::ModelSubject::parse)
                .is_some_and(|subject| subject.session.is_none())
        {
            self.model_provenance.recorder_model.as_deref()
        } else {
            self.model.as_deref()
        }
    }

    /// The model the session store observed where it contradicted the model
    /// this event records.
    pub fn observed_model(&self) -> Option<String> {
        self.model_provenance
            .model_disagreement
            .as_ref()
            .map(|disagreement| disagreement.observed.clone())
    }
}

/// Where a promoted change's work came from: the fork it was taken from at
/// the moment of promotion, recorded so a later reader can tell whether the
/// fork moved afterwards. It is a link, not an obligation: no review credit
/// crosses it, and the fork is neither consumed nor obligated by it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForkProvenance {
    /// The fork's slug, as the repository recorded it.
    pub slug: String,
    /// The fork branch the work was read from.
    pub branch: String,
    /// The revision the fork's own commits start from: their merge base with
    /// the change's target when the promotion ran.
    pub base: String,
    /// The fork head the work was taken from.
    pub head: String,
    /// The tree of that head, so a reader can tell the exact content the
    /// promotion read even after the fork branch moves.
    pub tree: String,
}

/// The topology recorded by a guarded integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IntegrationShape {
    FastForward,
    Merge,
    AlreadyContained,
}

impl IntegrationShape {
    pub fn from_legacy(already_contained: bool) -> Self {
        if already_contained {
            Self::AlreadyContained
        } else {
            Self::Merge
        }
    }
}

/// The contract a candidate answers: one version of one change's brief, and
/// the digest of that version's body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct CandidateBriefRef {
    pub change_id: String,
    pub brief_event_id: String,
    /// `sha256:` over the brief body.
    pub digest: String,
}

/// A read a brief requires: a journal artifact at one body digest, or a
/// file's blob at a revision, whole or a line range.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ReadRequirement {
    Artifact {
        /// The file name in this project's journal, or
        /// `<journal-dir>::<file>` in another project's.
        file: String,
        /// `sha256:` over the artifact body.
        digest: String,
    },
    File {
        revision: String,
        path: String,
        blob: String,
        extent: RequiredExtent,
    },
}

impl std::fmt::Display for ReadRequirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Artifact { file, digest } => write!(f, "{file}@{digest}"),
            Self::File {
                revision,
                path,
                extent: RequiredExtent::Whole,
                ..
            } => write!(f, "{revision}:{path}"),
            Self::File {
                revision,
                path,
                extent: RequiredExtent::Lines { from, to },
                ..
            } => write!(f, "{revision}:{path}:{from}-{to}"),
        }
    }
}

/// How much of a required file must have been read.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RequiredExtent {
    Whole,
    /// One-based, inclusive.
    Lines {
        from: u64,
        to: u64,
    },
}

/// The evaluation a selection counted for one required gate, and the
/// registration it was recorded on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectedEvaluation {
    pub gate: String,
    pub event_id: String,
    pub candidate_id: String,
}

/// The read a selection counted for one read requirement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectedRead {
    pub requirement: ReadRequirement,
    pub candidate_id: String,
    pub record: String,
    pub event_id: String,
}

/// A patchset's link to the candidate promoted into it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchsetCandidate {
    pub candidate_id: String,
    pub selection: String,
}

/// Derived size and touched-path footprint of a patchset's own diff
/// (`merge_base(base, head)..head` via `git diff --numstat --no-renames`).
///
/// Computed automatically when a patchset is recorded for drift telemetry and
/// preserved verbatim across export, import, and replay. Never an
/// authorization input.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchsetFootprint {
    pub files: usize,
    pub insertions: u64,
    pub deletions: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

impl PatchsetFootprint {
    pub fn total_lines(&self) -> u64 {
        self.insertions.saturating_add(self.deletions)
    }
}

/// What a relation attaches to: a change, or a registered candidate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RelationSubject {
    Change { change_id: String },
    Candidate { candidate_id: String },
}

impl RelationSubject {
    pub fn label(&self) -> String {
        match self {
            Self::Change { change_id } => format!("change {change_id}"),
            Self::Candidate { candidate_id } => format!("candidate {candidate_id}"),
        }
    }
}

/// The extent a tool recorded for a read. `unknown` is never `whole`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ReadCoverage {
    Whole,
    /// One-based, inclusive.
    Lines {
        from: u64,
        to: u64,
    },
    Unknown,
}

impl std::fmt::Display for ReadCoverage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Whole => write!(f, "whole"),
            Self::Lines { from, to } => write!(f, "lines {from}-{to}"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// A blob arc inferred for a read: the returned bytes equal the blob's bytes
/// for the read's path and range at `revision`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InferredBlob {
    pub revision: String,
    /// The repository-relative path at `revision`.
    pub path: String,
    pub blob: String,
    /// What the inference rests on: `content-matches-revision`.
    pub inference: String,
}

pub const CONTENT_MATCHES_REVISION: &str = "content-matches-revision";

/// The journal artifact a read's path names, with the artifact body's digest
/// as it stood when the read was recorded. The read's own digest is compared
/// with it, never assumed equal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadArtifact {
    /// The file name in this project's journal, or `<journal-dir>::<file>`
    /// in another project's.
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_digest: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DeclaredRelation {
    Cites,
    ReliesOn,
    Considers,
}

impl DeclaredRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cites => "cites",
            Self::ReliesOn => "relies-on",
            Self::Considers => "considers",
        }
    }
}

/// What a declaration points at: a path, optionally at a revision, or a
/// journal artifact by its file name or qualified `<journal-dir>::<file>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum DeclaredTarget {
    Path {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    Artifact {
        file: String,
    },
}

impl std::fmt::Display for DeclaredTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path { path, at: Some(at) } => write!(f, "{path} at {at}"),
            Self::Path { path, at: None } => write!(f, "{path}"),
            Self::Artifact { file } => write!(f, "artifact {file}"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureState {
    Pinned,
    Unpinned,
}

impl CaptureState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Unpinned => "unpinned",
        }
    }
}

/// What a declarant concluded about a candidate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CandidateJudgement {
    /// A considered alternative not taken.
    Rejected,
    /// Another registration answers in this one's place.
    SupersededBy { candidate_id: String },
}

/// The inputs to one guarded merge, recorded on the event that performed it.
///
/// An auditor could otherwise only replay preceding events and recover
/// project policy from Git. Operator policy is local to the shared Git
/// directory, so the declaration sources used by one decision are recorded
/// beside its normalized values. This does not make the ledger a config store:
/// arc records no configuration history, only the inputs to one decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalVerdictBasis {
    pub event_id: String,
    pub revision: String,
    pub verdict: ExternalVerdict,
    pub decided_by: String,
    pub reference: String,
}

/// The exact judgment and finding frontier used by final-round integration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedWithFindings {
    pub verdict: String,
    pub reviewed_patchset: String,
    pub rounds: u32,
    pub limit: u32,
    pub findings: Vec<ReviewedFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedFinding {
    pub finding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<DispositionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferral: Option<FindingDeferral>,
}

impl ReviewedWithFindings {
    pub fn detail(&self) -> String {
        let findings = self
            .findings
            .iter()
            .map(|entry| {
                let status = entry.status.map_or("open", DispositionStatus::as_str);
                match &entry.deferral {
                    Some(deferral) => format!(
                        "{} {status} to {}",
                        entry.finding,
                        deferral.home.reference()
                    ),
                    None => format!("{} {status}", entry.finding),
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "review round {}/{}; verdict {}: {findings}",
            self.rounds, self.limit, self.verdict
        )
    }
}

/// Whether a change touches a surface the project declared dangerous, and
/// therefore whether its verdict must come from somebody other than its
/// author.
///
/// A change may raise itself to dangerous and may never lower itself below
/// what config declares: escalation is a judgement anyone may make, while
/// de-escalation would let the party under shipping pressure decide its own
/// gate, which is the pressure the declaration exists to resist.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DangerScope {
    /// Whether an independent verdict is required for this change.
    pub dangerous: bool,
    /// Why, in a form `arc check` can name.
    pub rule: DangerRule,
    /// The touched paths that matched a declared pattern.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Opening revision range (`state.base..head`), recorded when the
    /// effective range evaluated for danger paths starts at a different base
    /// than `state.base`. Additive in `arc-status/27` and `arc-check/4`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_range: Option<String>,
    /// Effective revision range (`effective_base..head`) evaluated for
    /// declared danger paths, recorded when `effective_base != state.base`.
    /// Additive in `arc-status/27` and `arc-check/4`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_range: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DangerRule {
    /// The project declared no dangerous surfaces, so the gate is uniform.
    NotDeclared,
    /// Touched paths matched a declared pattern.
    DeclaredPath,
    /// The change raised itself at `begin`.
    Escalated,
    /// Nothing the project declared was touched.
    Untouched,
    /// The touched set could not be established; assumed dangerous.
    Undetermined,
}

/// Explicit destination budget-policy evaluation captured alongside an
/// authorizing verification receipt.
///
/// Records declared and surface-effective `BudgetMode`, mode provenance,
/// effective budget, observed command time, excess, and the resulting typed
/// `BudgetAcceptanceBasis` so downstream reporting and replay never infer
/// acceptance policy from elapsed time alone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateBudgetAuthorization {
    pub budget_mode: crate::gate_budget::BudgetMode,
    pub effective_mode: crate::gate_budget::BudgetMode,
    pub surface: crate::gate_budget::BudgetSurface,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budget_mode_sources: Vec<crate::gate_budget::BudgetModeSource>,
    pub budget_acceptance_basis: crate::gate_budget::BudgetAcceptanceBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_budget_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excess_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub busy_host_explained: bool,
}

impl GateBudgetAuthorization {
    pub fn from_decision(decision: &crate::gate_budget::DestinationBudgetDecision) -> Self {
        Self {
            budget_mode: decision.declared_mode,
            effective_mode: decision.effective_mode,
            surface: decision.surface,
            budget_mode_sources: decision.mode_sources.clone(),
            budget_acceptance_basis: decision.basis,
            effective_budget_ms: decision.budget_ms,
            run_ms: decision.run_ms,
            excess_ms: decision.excess_ms,
            busy_host_explained: decision.has_busy_host_explanation(),
        }
    }

    /// Whether this record carries budget-mode (`advisory`/`hard`) or
    /// advisory-overrun semantics requiring store format 17.
    pub fn uses_budget_mode_format(&self) -> bool {
        !self.budget_mode.is_legacy()
            || !self.effective_mode.is_legacy()
            || self.budget_acceptance_basis.is_advisory_overrun()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedGate {
    #[serde(default, skip_serializing_if = "is_false")]
    pub concurrent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent_acceptance: Option<crate::gate_concurrency::AcceptanceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inert: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budget_sources: Vec<crate::gate_budget::BudgetSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_mode: Option<crate::gate_budget::BudgetMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budget_mode_sources: Vec<crate::gate_budget::BudgetModeSource>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<GateEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub profiles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Absent for a tree-bound gate, so a basis recorded before gates could
    /// bind to a commit reads as the tree-bound basis it was.
    #[serde(default, skip_serializing_if = "crate::gates::Binding::is_tree")]
    pub binds: crate::gates::Binding,
    #[serde(default)]
    pub declared_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedPolicy {
    #[serde(default)]
    pub replica: crate::import_authorization::ReplicaPolicy,
    pub forbid_self_approval: bool,
    pub require_declared_actor: bool,
    pub provenance_git_identity: String,
    #[serde(default)]
    pub declared_by: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendPermission {
    OpenOnly,
    AnyPhaseFact,
    OpenOrIntegratedFact,
    IntegratedOnlyFact,
    LifecycleOwned,
    OpaqueImported,
}

/// Classify every ledger payload by the lifecycle phases in which commands
/// may append it. New payload variants must make an explicit lifecycle choice.
pub fn append_permission(payload: &Payload) -> AppendPermission {
    match payload {
        Payload::ChangeCheckoutBound { .. }
        | Payload::MetadataUpdated { .. }
        | Payload::RunCorrectionRecorded { .. }
        | Payload::GuardDecisionRecorded { .. }
        | Payload::ReviewRoundsSet { .. }
        | Payload::BriefRecorded { .. }
        | Payload::ChangeRolesAsserted { .. }
        | Payload::PatchsetAdded { .. }
        | Payload::PatchsetAttributionAmended { .. }
        | Payload::ClaimSet { .. }
        | Payload::StageSet { .. }
        | Payload::FindingAdded { .. }
        | Payload::DispositionRecorded { .. }
        | Payload::VerdictRecorded { .. }
        | Payload::ExternalVerdictRecorded { .. }
        | Payload::VerificationRunStarted { .. }
        | Payload::VerificationRecorded { .. }
        | Payload::GateBudgetRaised { .. }
        | Payload::VerificationBypassed { .. }
        | Payload::VerificationReused { .. }
        | Payload::VerificationBaseReused { .. }
        // Waiving dirt excuses a gate, and a closed change has no gate left
        // to excuse.
        | Payload::DirtyTreeWaived { .. }
        | Payload::HoldSet { .. }
        | Payload::ReadyToSend { .. }
        | Payload::ForgeProjection { .. } => AppendPermission::OpenOnly,
        Payload::ChangeProvisionallyIntegrated { .. }
        | Payload::ProvisionalIntegrationResolved { .. }
        | Payload::SlotLeased { .. }
        | Payload::SlotReleased { .. }
        | Payload::Message { .. }
        | Payload::ClaimReleased { .. }
        | Payload::ContextKept { .. }
        | Payload::CommentAdded { .. }
        | Payload::ReviewStarted { .. }
        | Payload::ReplyAdded { .. }
        | Payload::HoldReleased { .. }
        | Payload::ForgeObservationRecorded { .. }
        | Payload::ForgeLink { .. }
        | Payload::ForgeChecks { .. }
        | Payload::ForgePrState { .. } => AppendPermission::AnyPhaseFact,
        Payload::ChangelogRecorded { .. }
        | Payload::AuditDebtDeclared { .. }
        | Payload::DebtDeclared { .. }
        | Payload::DebtImportanceDeclared { .. } => {
            AppendPermission::OpenOrIntegratedFact
        }
        Payload::AuditVerdictRecorded { .. }
        | Payload::AuditFindingAdded { .. }
        | Payload::AuditDispositionRecorded { .. }
        | Payload::PostIntegrationDispositionRecorded { .. }
        | Payload::PostIntegrationVerificationRecorded { .. }
        | Payload::RoleCorrectionRecorded { .. }
        | Payload::RoleCorrectionWithdrawn { .. } => {
            AppendPermission::IntegratedOnlyFact
        }
        Payload::ChangeOpened { .. }
        | Payload::ChangeClosed { .. }
        | Payload::ChangeIntegrated { .. }
        | Payload::IntegrationAsserted { .. }
        | Payload::IterationScopeSet { .. } => AppendPermission::LifecycleOwned,
        // Repository-scoped: it is never appended to a change's log, so no
        // change-phase policy applies to it.
        Payload::PublicationVerified { .. }
        | Payload::GateBaselineRecorded { .. }
        | Payload::HistoryRewritten { .. }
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
        | Payload::GateBudgetsSuspended { .. }
        | Payload::GateBudgetsResumed { .. }
        | Payload::CheckpointRecorded { .. } => AppendPermission::AnyPhaseFact,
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
        | Payload::ContextDeclared { .. }
        | Payload::ContextCaptureReported { .. } => AppendPermission::AnyPhaseFact,
        Payload::Unknown => AppendPermission::OpaqueImported,
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Closure {
    Integrated,
    Abandoned,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum RunOutcome {
    Completed,
    RefusedOnPremise,
    Stopped,
    Unknown,
}

impl RunOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::RefusedOnPremise => "refused-on-premise",
            Self::Stopped => "stopped",
            Self::Unknown => "unknown",
        }
    }
}

/// A base and a head, as `<base>..<head>` is written on the command line.
/// Both ends are recorded verbatim: arc does not resolve, shorten, or verify
/// them, so a range naming revisions this repository never held is a record
/// that is wrong rather than one that is missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRange {
    pub base: String,
    pub head: String,
}

impl CommitRange {
    /// Parse the `<base>..<head>` form, refusing anything with an empty end.
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        let Some((base, head)) = value.split_once("..") else {
            return Err(format!("range {value:?} is not <base>..<head>"));
        };
        let (base, head) = (base.trim(), head.trim());
        if base.is_empty() || head.is_empty() {
            return Err(format!("range {value:?} needs a base and a head"));
        }
        Ok(Self {
            base: base.to_string(),
            head: head.to_string(),
        })
    }

    pub fn as_str(&self) -> String {
        format!("{}..{}", self.base, self.head)
    }
}

/// The journal artifact a run was dispatched against: the reference as it
/// was given, resolved the way `begin --from-journal` resolves one, and the
/// body it named then. A kind transition retires the artifact under its old
/// name, and the `supersedes` chain leads from either name to the other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunJournalSubject {
    /// A filename in this project's journal, or `<journal-dir>::<file>`.
    pub file: String,
    /// `sha256:` over the body read at dispatch.
    pub digest: String,
}

/// One finding a round raised. Severity is optional because a round that
/// names what it found has said the useful part; ranking it is a second
/// judgment nobody is obliged to make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFinding {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
}

/// One finding a round chose not to fix.
///
/// The reason is required. A deferral without one is indistinguishable from a
/// finding that was missed, and the next round inherits no way to tell whether
/// the decision still holds. The ID is what a later round collects it by, and
/// arc mints one when the caller supplies none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredFinding {
    pub id: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    pub why: String,
}

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ProvisionalRecipient {
    Replica { repository_id: String },
    Forge { reference: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityObserved {
    pub grant_event_id: String,
    pub holder_repository_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProvisionalResolutionKind {
    SameHead,
    RevisedHead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionalResolution {
    pub provisional_event_id: String,
    pub delivered_patchset_id: String,
    pub accepted_patchset_id: String,
    pub kind: ProvisionalResolutionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionalPrerequisite {
    pub change_id: String,
    pub provisional_event_id: String,
    pub source_patchset_id: String,
    pub provisional_commit: String,
}
