use super::*;

/// Where a comment or finding attaches. Blob OIDs anchor to immutable
/// objects; line numbers alone drift.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Anchor {
    pub path: String,
    pub side: Side,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineFinding {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forge_sources: Vec<crate::forge_observation::ForgeSource>,
    pub finding_id: String,
    pub blocking: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<FindingTag>,
    pub severity: Severity,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
}

/// A disposition recorded inside a verdict or audit event, applied by the
/// reducer exactly as a separate disposition event of the same kind would be:
/// a verdict's to a review finding, an audit's to an audit finding. Its entry
/// carries the enclosing event's identity, so the read and the dispositions
/// it carries publish or fail together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineDisposition {
    pub finding_id: String,
    pub status: DispositionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Event IDs of the finding's disposition tips this one observed and
    /// replaces, as a separate disposition records them.
    #[serde(default)]
    pub supersedes: Vec<String>,
}

/// Where a verdict or audit came from when it was ingested from an
/// `arc-review-receipt/1` item: the item's key, the digest of the item's
/// canonical content, and the digest and byte length of the whole receipt
/// file, whose bytes the ledger keeps in custody under that digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptReference {
    pub key: String,
    pub item_digest: String,
    pub receipt_digest: String,
    /// The receipt file's exact length, which custody verifies its bytes
    /// against. A reference without one names bytes no export carries and
    /// no import can verify.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_byte_length: Option<u64>,
}

impl ReceiptReference {
    /// The custody content this reference cites, when it records a length.
    pub fn content(&self) -> Option<crate::custody::Content> {
        Some(crate::custody::Content {
            sha256: self.receipt_digest.clone(),
            byte_length: self.receipt_byte_length?,
        })
    }
}

/// A finding copied from an external review record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalFinding {
    pub finding_id: String,
    pub blocking: bool,
    pub severity: Severity,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<AnchorInput>,
}

/// Shape accepted by `arc review --findings-json`: finding IDs are
/// assigned by the CLI at write time.
#[derive(Debug, Clone, Deserialize)]
pub struct FindingInput {
    #[serde(default)]
    pub forge_sources: Vec<String>,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default)]
    pub tags: Vec<FindingTag>,
    pub severity: Severity,
    pub summary: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub anchor: Option<AnchorInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnchorInput {
    pub path: String,
    #[serde(default = "default_side")]
    pub side: Side,
    #[serde(default)]
    pub line_start: Option<u32>,
    #[serde(default)]
    pub line_end: Option<u32>,
    #[serde(default)]
    pub context: Option<String>,
}

pub(super) fn default_side() -> Side {
    Side::Head
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Side {
    Base,
    Head,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Critical,
    Major,
    Minor,
    Note,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Approved,
    ChangesRequested,
    CommentOnly,
}

/// A decision supplied by a receiver outside the local review ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalVerdict {
    Approved,
    ChangesRequested,
    Rejected,
}

/// The relationship between a verdict and the verdicts it observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum VerdictRelationKind {
    /// Supports the observed verdicts without replacing them.
    Corroborates,
    /// Replaces the observed verdict tips.
    Supersedes,
}

/// A typed verdict edge that records both its meaning and the events it saw.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum VerdictRelation {
    Corroborates { observed: Vec<String> },
    Supersedes { observed: Vec<String> },
}

impl VerdictRelationKind {
    pub fn with_observed(self, observed: Vec<String>) -> VerdictRelation {
        match self {
            Self::Corroborates => VerdictRelation::Corroborates { observed },
            Self::Supersedes => VerdictRelation::Supersedes { observed },
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Corroborates => "corroborates",
            Self::Supersedes => "supersedes",
        }
    }
}

impl VerdictRelation {
    pub fn kind(&self) -> VerdictRelationKind {
        match self {
            Self::Corroborates { .. } => VerdictRelationKind::Corroborates,
            Self::Supersedes { .. } => VerdictRelationKind::Supersedes,
        }
    }

    pub fn observed(&self) -> &[String] {
        match self {
            Self::Corroborates { observed } | Self::Supersedes { observed } => observed,
        }
    }

    pub fn description(&self) -> String {
        let observed = self.observed();
        if observed.is_empty() {
            self.kind().as_str().to_string()
        } else {
            format!("{} {}", self.kind().as_str(), observed.join(", "))
        }
    }
}

/// Reviewer-classified root causes for a requested-rework round.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewCause {
    /// The patchset faithfully exposed a missing, false, or ambiguous premise.
    Brief,
    /// The patchset violated a correct applicable brief.
    Executor,
    /// Later target work invalidated a correct brief and implementation.
    IntegrationStaleness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum FindingTag {
    DataSafety,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "reference", rename_all = "kebab-case")]
pub enum FindingHome {
    SeriesItem(String),
    JournalArtifact(String),
    Change(String),
}

impl FindingHome {
    pub fn reference(&self) -> &str {
        match self {
            Self::SeriesItem(reference)
            | Self::JournalArtifact(reference)
            | Self::Change(reference) => reference,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingDeferral {
    pub home: FindingHome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_safety_override: Option<String>,
}

impl FindingDeferral {
    pub(crate) fn permits(&self, tags: &[FindingTag]) -> bool {
        !self.home.reference().trim().is_empty()
            && (!tags.contains(&FindingTag::DataSafety)
                || self
                    .data_safety_override
                    .as_deref()
                    .is_some_and(|reason| !reason.trim().is_empty()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum DispositionStatus {
    Resolved,
    AcceptedRisk,
    Deferred,
    Obsolete,
    StillOpen,
    Disputed,
}

impl DispositionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DispositionStatus::Resolved => "resolved",
            DispositionStatus::AcceptedRisk => "accepted-risk",
            DispositionStatus::Deferred => "deferred",
            DispositionStatus::Obsolete => "obsolete",
            DispositionStatus::StillOpen => "still-open",
            DispositionStatus::Disputed => "disputed",
        }
    }

    /// Statuses that release a blocking finding.
    pub fn releases_block(self) -> bool {
        matches!(
            self,
            DispositionStatus::Resolved
                | DispositionStatus::AcceptedRisk
                | DispositionStatus::Deferred
                | DispositionStatus::Obsolete
        )
    }
}
