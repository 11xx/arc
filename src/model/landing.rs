use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayedIdentical {
    pub kind: ReplayApprovalKind,
    pub reviewed_patchset: String,
    pub reviewed_base: String,
    pub replayed_base: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplayApprovalKind {
    ReplayedIdentical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationBasis {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_with_findings: Option<ReviewedWithFindings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed_approval: Option<ReplayedIdentical>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_rules: Option<crate::gate_budget::BudgetRules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_verdict_provenance: Option<crate::import_authorization::SelectedVerdictProvenance>,
    /// The verdict that approved the merged patchset, when one did. Absent
    /// when a declared debt stood in for a review nobody performed: the
    /// merge then rests on `audit_debt_event_id` alone, and saying so is more
    /// honest than naming a verdict that does not exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict_event_id: Option<String>,
    /// External approval consumed for this merge, kept apart from verdicts
    /// Arc witnessed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_verdict: Option<ExternalVerdictBasis>,
    /// One passing verification per resolved required gate, by gate name.
    pub gate_evidence: std::collections::BTreeMap<String, String>,
    /// Exact destination budget-policy evaluation per required budgeted or
    /// mode-declared gate, keyed by gate name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub gate_budget_authorizations: std::collections::BTreeMap<String, GateBudgetAuthorization>,
    /// Each prerequisite change and the closure that satisfied it.
    pub prerequisites: Vec<PrerequisiteClosure>,
    #[serde(default)]
    pub provisional_prerequisites: Vec<ProvisionalPrerequisite>,
    /// Vectors that had to be empty for this event to be written at all.
    /// Recorded rather than implied, so an auditor reads a checked fact
    /// instead of inferring one from an absence.
    pub blocking_findings: Vec<String>,
    pub holds: Vec<String>,
    /// The normalized gate declarations consumed, by gate name.
    pub gates: std::collections::BTreeMap<String, NormalizedGate>,
    /// The normalized policy values consumed.
    pub policy: NormalizedPolicy,
    /// The danger determination consumed by the guard. Absent on events
    /// written before this fact was recorded; absence is not a safe result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger: Option<DangerScope>,
    /// The debt declaration that stood in for an absent verdict or made
    /// a self-approved merge eligible. It is an authorization input like the
    /// verdict: without it the merge would have been refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_debt_event_id: Option<String>,
    /// Why the authorizing verdict was owed corroboration, when it was.
    ///
    /// Without it an auditor reading this basis sees a verdict event id and
    /// concludes the merge was reviewed, with nothing to distinguish a
    /// reviewer whose judgment had been validated from one whose had not.
    /// The obligation must be legible from the record of the merge itself,
    /// not only from the verdict it points at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict_provisional: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrerequisiteClosure {
    pub change_id: String,
    pub closure_event_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrated_commit: Option<String>,
    /// The landing whose earlier member satisfied this prerequisite inside
    /// the same completion. `closure_event_id` then names that member's
    /// derived closure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing: Option<String>,
}

/// A change open when a checkpoint was recorded, as it stood then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointChange {
    pub change_id: String,
    pub slug: String,
    /// The stage its claim had reached, or `open` before any claim declared one.
    pub state: String,
    /// Absent on a change that had no patchset yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patchset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// A live, unconsumed journal todo when a checkpoint was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointTodo {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_key: Option<String>,
    /// The time of the journal event that filed it, or the filename stamp
    /// when no event names it. Journal events carry no identifier, so the
    /// filename and this time identify the creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

/// Snapshot of one progress series (or milestone track) at checkpoint time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSeries {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<CheckpointSeriesItem>,
}

/// Snapshot of one progress item at checkpoint time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSeriesItem {
    pub id: String,
    pub title: String,
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

/// An outstanding review debt recorded at a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDebt {
    pub change_id: String,
    pub slug: String,
    pub reason: String,
}

/// One landing member as its attempt pinned it at plan time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingPin {
    pub change_id: String,
    pub patchset_id: String,
    pub base: String,
    pub head: String,
    /// `sha256:` over the latest brief body, when the change has a brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_digest: Option<String>,
}

/// One source commit of an asserted integration and the commit it landed as,
/// patch-equal and in source order along `target_before..integrated_commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrespondedCommit {
    pub source: String,
    pub landed: String,
}

/// One member of a completed landing: its own landed range and what
/// authorized it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandedMember {
    pub change_id: String,
    /// The ID the member's derived closure carries.
    pub closure_event_id: String,
    pub source_patchset_id: String,
    pub source_head: String,
    /// The parent of the member's first landed commit: the start of its own
    /// range, distinct from the landing's `target_before`.
    pub range_base: String,
    /// The member's last landed commit.
    pub integrated_commit: String,
    pub authorization: AuthorizationBasis,
    /// The debt a `--debt` landing declared for a member no approval
    /// covered, as the `debt-declared` payload its derived event carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debt: Option<LandedDebt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandedDebt {
    /// The ID the member's derived debt event carries.
    pub event_id: String,
    pub reason: String,
    pub patchset_id: String,
    pub missing: DebtMissing,
    #[serde(default)]
    pub coverage: Vec<DebtCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production: Option<DebtProduction>,
    /// The findings read that leaves an `ineligible-review` obligation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ineligible: Option<IneligibleRead>,
    /// Present exactly when `missing` is `replayed-unread`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed: Option<ReplayedRead>,
}

/// What a `replayed-unread` debt names: the approval that read the member's
/// exact original patchset, the base it was read on, and the composed parent
/// arc replayed it onto without conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayedRead {
    /// The verdict or external verdict event of the approval.
    pub approval: String,
    /// The base the approved patchset was recorded on.
    pub base: String,
    /// The commit the member was replayed onto.
    pub parent: String,
}

/// The landing a member's derived closure came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingMembership {
    pub attempt: String,
    /// The `landing-completed` repository event.
    pub completion_event_id: String,
    /// The parent of the member's first landed commit.
    pub range_base: String,
    /// Where the landing left the target.
    pub target_after: String,
}
