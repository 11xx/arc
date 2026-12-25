use super::*;

/// What kind of fact was kept. The distinction is the point: these decay
/// differently and are worth different amounts on resume. A rejected approach
/// is the highest-value one and the least likely to be re-derived, because a
/// cold session will cheerfully try it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeptKind {
    /// A premise checked rather than assumed.
    Verified,
    /// An approach tried and abandoned, and why.
    Rejected,
    /// Something the work discovered it must respect.
    Constraint,
    /// Believed but not established. Recorded as a guess, so a later reader
    /// cannot mistake it for a finding.
    Hypothesis,
}

impl KeptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            KeptKind::Verified => "verified",
            KeptKind::Rejected => "rejected",
            KeptKind::Constraint => "constraint",
            KeptKind::Hypothesis => "hypothesis",
        }
    }
}

/// What a declared debt says was missing.
///
/// The kind is the weight, carried as a label rather than a number: a deficit
/// is a different obligation depending on what was read, and one count over
/// every debt says only how many exist. Declaration order is severity order,
/// least covered first, which is the order a queue works through them.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
#[clap(rename_all = "kebab-case")]
pub enum DebtMissing {
    /// No verdict on any patchset of the change.
    NothingRead,
    /// An approved patchset, then a merge or rebase resolution nobody read.
    MergeResolutionUnread,
    /// An approved patchset, then authored work nobody read.
    RepairUnread,
    /// An approved patchset that `arc land --together` replayed without conflict onto a
    /// base it was not reviewed on: the edit was read, the context it landed
    /// in was not. Derived, never declared.
    ReplayedUnread,
    /// Verdicts on the shipped patchset, all of them from its contributors.
    ContributorOnly,
    /// A read did not clear review. The record names the read and why.
    IneligibleReview,
    /// A read by somebody independent, which nobody supplied. Also what an
    /// obligation recorded before kinds existed means.
    IndependentReview,
    /// A final-round change request shipped with recorded findings.
    FindingsDeferred,
}

impl DebtMissing {
    /// Every kind, in severity order. A count split over this covers every
    /// obligation exactly once, so a split and a total cannot disagree.
    pub const ALL: [DebtMissing; 8] = [
        DebtMissing::NothingRead,
        DebtMissing::MergeResolutionUnread,
        DebtMissing::RepairUnread,
        DebtMissing::ReplayedUnread,
        DebtMissing::ContributorOnly,
        DebtMissing::IneligibleReview,
        DebtMissing::IndependentReview,
        DebtMissing::FindingsDeferred,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NothingRead => "nothing-read",
            Self::MergeResolutionUnread => "merge-resolution-unread",
            Self::RepairUnread => "repair-unread",
            Self::ReplayedUnread => "replayed-unread",
            Self::ContributorOnly => "contributor-only",
            Self::IneligibleReview => "ineligible-review",
            Self::IndependentReview => "independent-review",
            Self::FindingsDeferred => "findings-deferred",
        }
    }
}

/// How urgent or risky a change's review obligation is to drain, orthogonal to
/// what review coverage is missing (`DebtMissing`).
///
/// Declaration order is queue order: highest importance first (`Critical < High
/// < Normal < Low` in derived `Ord`). Use [`Self::higher`] and
/// [`Self::meets_minimum`] rather than `<` / `>` directly so comparisons stay
/// unambiguous.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
#[clap(rename_all = "kebab-case")]
pub enum DebtImportance {
    /// Highest-risk or urgent obligation; drained first.
    Critical,
    /// Elevated risk or blast radius; default for declared danger paths and floor for `--dangerous` changes.
    High,
    /// Ordinary review obligation (default when undeclared without danger).
    Normal,
    /// Low-risk or routine work; still owed until discharged.
    Low,
}

impl DebtImportance {
    /// Every rank, in queue order (highest importance first).
    pub const ALL: [DebtImportance; 4] = [
        DebtImportance::Critical,
        DebtImportance::High,
        DebtImportance::Normal,
        DebtImportance::Low,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }

    /// Return the more urgent of two importance ranks.
    pub fn higher(self, other: Self) -> Self {
        if self <= other {
            self
        } else {
            other
        }
    }

    /// Whether `self` is at least as urgent as `minimum`.
    pub fn meets_minimum(self, minimum: Self) -> bool {
        self <= minimum
    }
}

/// Reasons for an ineligible read, declared by the caller or derived from
/// a ladder judgment. Declaration order determines their display order.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
#[clap(rename_all = "kebab-case")]
pub enum ReviewQualifier {
    /// The reviewer and an author are the same model, at any effort.
    SameModel,
    /// The reviewer is in an author's model family.
    SameFamily,
    /// The reviewer's review tier is below an author's floor.
    BelowFloor,
    /// An author's floor is unestablished.
    FloorUnknown,
    /// The reviewer holds no seated review tier, so no floor can place it.
    ReviewerUnseated,
    /// The reviewer's review tier at its effort is below the clearance
    /// floor: its read may find defects but does not clear.
    BelowClearance,
}

impl ReviewQualifier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameModel => "same-model",
            Self::SameFamily => "same-family",
            Self::BelowFloor => "below-floor",
            Self::FloorUnknown => "floor-unknown",
            Self::ReviewerUnseated => "reviewer-unseated",
            Self::BelowClearance => "below-clearance",
        }
    }

    /// Every name the closed set accepts, for refusals that list them.
    pub const NAMES: &'static str =
        "same-model, same-family, below-floor, floor-unknown, reviewer-unseated, below-clearance";

    /// A qualifier list as a record keeps it: deduplicated, in set order.
    pub fn normalized(qualifiers: impl IntoIterator<Item = ReviewQualifier>) -> Vec<Self> {
        qualifiers
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// The read an `ineligible-review` debt names and why it does not count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IneligibleRead {
    /// The verdict, post-integration audit, or external verdict event the
    /// read recorded.
    pub read: String,
    /// Derived findings may name a reason without a qualifier.
    pub qualifiers: Vec<ReviewQualifier>,
    /// Why the read does not clear under `review_clearance = "assessed"`,
    /// when arc derived this record from a findings read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<String>,
}

impl IneligibleRead {
    /// Why the read does not count, for a line that lists it: its
    /// qualifiers or the findings reason.
    pub fn reasons(&self) -> String {
        let qualifiers = self
            .qualifiers
            .iter()
            .map(|qualifier| qualifier.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        match (&self.findings, qualifiers.is_empty()) {
            (Some(findings), true) => format!("findings read: {findings}"),
            (Some(findings), false) => format!("findings read: {findings} ({qualifiers})"),
            (None, _) => qualifiers,
        }
    }
}

/// The effort a model string names in a trailing `#suffix`, when it names one.
pub fn model_effort(model: &str) -> Option<&str> {
    model
        .rsplit_once('#')
        .map(|(_, effort)| effort)
        .filter(|effort| !effort.is_empty())
}

/// One verdict's recorded review identity and the coordinates it was cast at.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DebtCoverage {
    pub reviewer: String,
    /// The originating verdict session used to validate its recorded model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Absent when the verdict event recorded no model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort named by the model string's trailing `#suffix`, when it
    /// carries one. The model string above stays whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Serialize for DebtCoverage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("reviewer", &self.reviewer)?;
        for (key, value) in [
            ("session", &self.session),
            ("model", &self.model),
            ("effort", &self.effort),
        ] {
            if let Some(value) = value {
                map.serialize_entry(key, value)?;
            }
        }
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

impl DebtCoverage {
    /// Coverage from one recorded review identity, reading the effort off the
    /// model string.
    pub fn new(reviewer: String, model: Option<String>, session: Option<String>) -> Self {
        let effort = model.as_deref().and_then(model_effort).map(str::to_owned);
        DebtCoverage {
            reviewer,
            session,
            model,
            effort,
        }
    }
}

/// One identity at the coordinates arc keeps for it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DebtIdentity {
    pub actor: String,
    /// Subject the work was recorded for, when a lead ran delegated ceremony.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort named by the model string's trailing `#suffix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

impl Serialize for DebtIdentity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("actor", &self.actor)?;
        for (key, value) in [
            ("on_behalf_of", &self.on_behalf_of),
            ("harness", &self.harness),
            ("model", &self.model),
            ("effort", &self.effort),
            ("session", &self.session),
        ] {
            if let Some(value) = value {
                map.serialize_entry(key, value)?;
            }
        }
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

impl DebtIdentity {
    pub fn new(
        actor: String,
        on_behalf_of: Option<String>,
        harness: Option<String>,
        model: Option<String>,
        session: Option<String>,
    ) -> Self {
        let effort = model.as_deref().and_then(model_effort).map(str::to_owned);
        DebtIdentity {
            actor,
            on_behalf_of,
            harness,
            model,
            effort,
            session,
        }
    }

    /// The identity policy attributes the work to: the subject when one was
    /// named, otherwise the invoker.
    pub fn effective_actor(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.actor)
    }
}

/// A contribution role a reviewer can hold without thereby authoring the
/// work. Only these roles turn a read into a dirty-context read: authorship
/// is a refusal, not a deduction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewRole {
    Planner,
    Orchestrator,
}

impl ReviewRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewRole::Planner => "planner",
            ReviewRole::Orchestrator => "orchestrator",
        }
    }

    /// A role list as a record keeps it: deduplicated, in set order.
    pub fn normalized(roles: impl IntoIterator<Item = ReviewRole>) -> Vec<Self> {
        roles
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// How the work a debt covers was produced: who set the contract and who
/// answered it.
///
/// Coordinates, not a ranking. Whether a planner outranks an implementer, or
/// either model outranks the other, is a judgment arc does not make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebtProduction {
    /// Who set the contract the shipped work answered: a planner the plan
    /// records when the brief names one, else an asserted `Planned-by`, else
    /// the brief's recorder. Absent when the change carries no brief or plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<DebtIdentity>,
    /// The brief version current at the shipped patchset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_version: Option<usize>,
    /// Who recorded the shipped patchset.
    pub implementer: DebtIdentity,
    /// The invoker that recorded the work for its implementer, when the
    /// patchset was taken on somebody's behalf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<DebtIdentity>,
    /// The actor that integrated the change. Absent until it integrated, and
    /// on work that did not integrate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrator: Option<DebtIdentity>,
    /// The `Implemented-by` values of the commits in the patchset's range,
    /// verbatim and without repeats. Empty records that the range names no
    /// implementer; absent records that the range was not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailer_implementers: Option<Vec<String>>,
    /// Whether a brief exists and somebody other than its author implemented
    /// it. False for unbriefed work and for work its own planner wrote.
    pub following_brief: bool,
}

impl DebtProduction {
    /// What the commits' `Implemented-by` lines say, when it is worth saying:
    /// the range names no implementer, or one other than the recorder.
    pub fn trailer_note(&self) -> Option<String> {
        let named = self.trailer_implementers.as_ref()?;
        if named.is_empty() {
            return Some("no Implemented-by trailers".to_string());
        }
        let recorder = self
            .implementer
            .harness
            .as_deref()
            .zip(self.implementer.model.as_deref())
            .map(|(harness, model)| (harness, model.split('#').next().unwrap_or(model)));
        let only_recorder = named.iter().all(|value| {
            let parts = value
                .split_once(':')
                .map(|(harness, rest)| (harness, rest.split('#').next().unwrap_or(rest)));
            parts.is_some() && parts == recorder
        });
        (!only_recorder).then(|| format!("Implemented-by trailers: {}", named.join(", ")))
    }
}
