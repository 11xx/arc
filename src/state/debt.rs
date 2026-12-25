use super::*;

/// An effective author is assumed when nobody declared the actor — arc took it
/// from git config or the harness session — and nobody supplied a subject. Provenance recorded before arc kept it is *unknown*
/// rather than assumed: an old event says nothing either way, and treating
/// silence as an invention would retroactively invalidate approvals that were
/// valid when they were made.
pub(super) fn author_assumed(on_behalf_of: Option<&str>, source: Option<ActorSource>) -> bool {
    on_behalf_of.is_none() && source.is_some_and(|source| !source.declared())
}

/// A role assertion as an identity. A human value is its own actor, and an
/// agent coordinate keeps its harness and model beside the value as the
/// actor it was declared as.
pub(crate) fn identity_from_role_value(value: &str) -> DebtIdentity {
    let value = value.trim();
    if !value.contains('<') {
        if let Some((harness, rest)) = value.split_once(':') {
            if !harness.trim().is_empty() && !rest.trim().is_empty() {
                return DebtIdentity::new(
                    value.to_string(),
                    None,
                    Some(harness.trim().to_string()),
                    Some(rest.trim().to_string()),
                    None,
                );
            }
        }
    }
    DebtIdentity::new(value.to_string(), None, None, None, None)
}

/// A plan header's planner as an identity, with a session or model standing
/// for an actor the header did not name.
pub(super) fn identity_from_planner(planner: &PlannerIdentity) -> DebtIdentity {
    let actor = planner
        .actor
        .clone()
        .or_else(|| planner.session.clone())
        .or_else(|| planner.model.clone())
        .unwrap_or_default();
    DebtIdentity::new(
        actor,
        None,
        planner.harness.clone(),
        planner.model.clone(),
        planner.session.clone(),
    )
}

/// Whether an identity is the reviewer `actor` at any of `models`, compared
/// the way independence compares identities: the actor whole, or a model
/// without its effort.
pub(super) fn identity_names(identity: &DebtIdentity, actor: &str, models: &[&str]) -> bool {
    if identity.effective_actor() == actor {
        return true;
    }
    let Some(recorded) = identity.model.as_deref() else {
        return false;
    };
    let recorded = recorded.split('#').next().unwrap_or(recorded).trim();
    !recorded.is_empty()
        && models
            .iter()
            .any(|model| model.split('#').next().unwrap_or(model).trim() == recorded)
}

/// Where a declared review obligation stands.
///
/// Distinct from readiness: `ChangeState::debt_outstanding` is true only for
/// [`DebtStanding::Owed`], so a debt on a change that has not integrated is
/// neither owed nor discharged. It is declared, and no review has answered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebtStanding {
    /// Declared on a change that has not integrated.
    Declared,
    /// The change integrated and no eligible review has answered the debt.
    Owed,
    /// The change integrated and an eligible review answered the debt;
    /// `Debt::discharged_by` names it.
    Discharged,
}

impl DebtStanding {
    /// The one line a presentation gives the standing of a debt.
    pub fn label(self) -> &'static str {
        match self {
            DebtStanding::Declared => "declared, not yet integrated",
            DebtStanding::Owed => "owed",
            DebtStanding::Discharged => "discharged",
        }
    }
}

/// Where a review obligation's effective importance rank came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebtImportanceSource {
    /// Set by an explicit `debt-importance-declared` event (not overridden by a
    /// danger floor).
    Declared,
    /// Set by a ledger-recorded danger fact (`declared-path` default when
    /// undeclared, or `escalated` `high` floor).
    Danger,
    /// Neither an explicit declaration nor a danger fact applies (`normal`).
    Default,
}

impl DebtImportanceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Danger => "danger",
            Self::Default => "default",
        }
    }
}

/// Ledger-recorded danger fact that sets a `high` default (`declared-path`) or
/// hard `high` floor (`escalated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebtImportanceDanger {
    pub rule: DangerRule,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

impl DebtImportanceDanger {
    pub fn label(&self) -> String {
        match self.rule {
            DangerRule::Escalated => "opened --dangerous".to_string(),
            DangerRule::DeclaredPath if !self.paths.is_empty() => {
                format!("declared path: {}", self.paths.join(", "))
            }
            DangerRule::DeclaredPath => "declared path".to_string(),
            other => format!("{other:?}").to_lowercase(),
        }
    }
}

/// One recorded explicit importance declaration on a change's review debt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebtImportanceEntry {
    pub event_id: String,
    pub rank: DebtImportance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The debt event in force when this rank was declared (provenance only).
    pub against: String,
    pub declared_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub declared_at: chrono::DateTime<chrono::Utc>,
}

/// Effective importance rank for a review obligation, derived from the latest
/// explicit declaration (if any) and ledger-recorded danger facts alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebtImportanceView {
    pub rank: DebtImportance,
    pub source: DebtImportanceSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<DebtImportanceEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<DebtImportanceDanger>,
}

impl Default for DebtImportanceView {
    fn default() -> Self {
        Self {
            rank: DebtImportance::Normal,
            source: DebtImportanceSource::Default,
            declared: None,
            danger: None,
        }
    }
}

impl DebtImportanceView {
    /// Human-readable one-line summary of effective rank and provenance.
    pub fn label(&self, current_debt_event_id: Option<&str>) -> String {
        let mut details = Vec::new();
        match self.source {
            DebtImportanceSource::Default => details.push("default".to_string()),
            DebtImportanceSource::Danger => {
                if let Some(danger) = &self.danger {
                    if danger.rule == DangerRule::DeclaredPath
                        && !self.rank.meets_minimum(DebtImportance::High)
                    {
                        details.push(format!("danger default high: {}", danger.label()));
                    } else {
                        details.push(danger.label());
                    }
                }
                if let Some(declared) = &self.declared {
                    let mut text = format!(
                        "declared {} by {}",
                        declared.rank.as_str(),
                        declared.declared_by
                    );
                    if let Some(note) = &declared.note {
                        text.push_str(&format!(": {}", crate::render::one_line(note)));
                    }
                    if current_debt_event_id.is_some_and(|id| id != declared.against) {
                        text.push_str(&format!("; against {}", declared.against));
                    }
                    details.push(text);
                }
            }
            DebtImportanceSource::Declared => {
                if let Some(declared) = &self.declared {
                    let mut text = format!("declared by {}", declared.declared_by);
                    if let Some(note) = &declared.note {
                        text.push_str(&format!(": {}", crate::render::one_line(note)));
                    }
                    if current_debt_event_id.is_some_and(|id| id != declared.against) {
                        text.push_str(&format!("; against {}", declared.against));
                    }
                    details.push(text);
                }
                if let Some(danger) = &self.danger {
                    if danger.rule == DangerRule::DeclaredPath
                        && !self.rank.meets_minimum(DebtImportance::High)
                    {
                        details.push(format!("danger default high: {}", danger.label()));
                    } else {
                        details.push(danger.label());
                    }
                }
            }
        }
        format!("{} ({})", self.rank.as_str(), details.join("; "))
    }
}

/// A declared review obligation and where it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Debt {
    pub origin_replica_id: String,
    pub event_id: String,
    pub reason: String,
    /// The patchset this waiver was declared against, if it waived anything.
    pub patchset_id: Option<String>,
    pub actor: String,
    pub on_behalf_of: Option<String>,
    pub model: Option<String>,
    pub harness: Option<String>,
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_link: Option<String>,
    pub declared_at: chrono::DateTime<chrono::Utc>,
    /// What the versioned obligation says was missing. Absent on the
    /// pre-versioned obligation, whose meaning is legacy independent-review
    /// debt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<DebtMissing>,
    /// Verdict coverage captured when the versioned obligation was declared.
    /// An empty array means the bound patchset had no verdicts; absence is the
    /// legacy shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Vec<DebtCoverage>>,
    /// Who planned and who implemented the work the obligation covers. Absent
    /// when nothing was snapshotted, and on the legacy shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub production: Option<DebtProduction>,
    /// The read an `ineligible-review` obligation names, with the reviewer
    /// read off that verdict or audit event and the audits since that did not clear
    /// it. Absent on every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ineligible: Option<DebtRead>,
    /// The approval and bases a `replayed-unread` obligation names. Absent on
    /// every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replayed: Option<crate::model::ReplayedRead>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_with_findings: Option<ReviewedWithFindings>,
    /// What the owed review must cover, as declared. Absent, the
    /// obligation's extent is not established.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extent: Option<crate::extent::Extent>,
    /// Under `review_clearance = "assessed"`, the reads since the
    /// declaration that find without clearing, listed beside the obligation
    /// and never counted against it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings_reads: Vec<FindingsRead>,
    /// The reads since the declaration that would discharge the obligation
    /// but for their extent: listed beside it as partial coverage, never
    /// combined, never counted against it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub partial_coverage: Vec<PartialCoverage>,
    /// The first verdict or audit no [`DischargeBar`] bars, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discharged_by: Option<DebtCoverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discharged_by_event_id: Option<String>,
    /// How the discharging read covers the obligation: `covered` when its
    /// extent covers the obligation's, `not-established` when neither
    /// recorded one. Absent while nothing discharges it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discharge_extent: Option<&'static str>,
    /// Where the obligation stands, read from the closure and the discharge
    /// predicate once every event is in. `discharged_by` is the discharger
    /// only when this is [`DebtStanding::Discharged`].
    pub standing: DebtStanding,
    /// Effective triage importance rank, orthogonal to `missing` and
    /// `standing`, computed from ledger facts alone.
    pub importance: DebtImportanceView,
}

/// The read an `ineligible-review` debt names, as the ledger reads it now.
///
/// `record` is what was declared. The reviewer and the model are copied from
/// the verdict or audit event it names, so they are as recorded there and never a
/// tier or a family. `later_reads` lists what has been recorded since without
/// clearing the obligation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DebtRead {
    #[serde(flatten)]
    pub record: IneligibleRead,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub later_reads: Vec<LaterRead>,
}

impl DebtRead {
    /// The reader and the reason the read did not clear.
    pub fn label(&self) -> String {
        let reviewer = match (&self.reviewer, &self.reviewer_model) {
            (Some(reviewer), Some(model)) => format!("{reviewer} ({model})"),
            (Some(reviewer), None) => format!("{reviewer} (model unrecorded)"),
            (None, _) => "reviewer unavailable".to_string(),
        };
        let mut line = format!(
            "ineligible read: {}; reviewer {reviewer}",
            self.record.reasons()
        );
        if !self.later_reads.is_empty() {
            line.push_str(&format!(
                "; {} later read{} did not clear it",
                self.later_reads.len(),
                if self.later_reads.len() == 1 { "" } else { "s" }
            ));
        }
        line
    }

    /// Triage within the kind: a read below the author's floor is the weakest.
    pub fn below_floor(&self) -> bool {
        self.record
            .qualifiers
            .contains(&ReviewQualifier::BelowFloor)
    }
}

/// A verdict or audit that judged the work an obligation covers but, under
/// `review_clearance = "assessed"`, does not clear it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingsRead {
    /// Always `findings`: the kind of read this is.
    pub kind: &'static str,
    pub event_id: String,
    /// `verdict` or `audit`.
    pub source: &'static str,
    pub verdict: Verdict,
    pub reviewer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Why it does not clear, a stable name.
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub qualifiers: Vec<ReviewQualifier>,
    /// The command whose answer would let a read clear.
    pub remedy: &'static str,
}

impl FindingsRead {
    /// One line naming the read and why it does not clear.
    pub fn label(&self) -> String {
        let model = self.model.as_deref().unwrap_or("model unrecorded");
        format!(
            "findings read {} ({} {:?} by {} ({model})): {}; remedy `{}`",
            self.event_id, self.source, self.verdict, self.reviewer, self.reason, self.remedy
        )
    }
}

/// A read that would discharge an obligation but for its extent: a scoped
/// read of a whole obligation, a read of another subject, or one whose
/// entries leave part of the obligation unread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartialCoverage {
    /// Always `partial`: the kind of coverage this read gives.
    pub kind: &'static str,
    pub event_id: String,
    /// `verdict` or `audit`.
    pub source: &'static str,
    pub verdict: Verdict,
    pub reviewer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What the read covered. Absent, its extent is not established.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extent: Option<crate::extent::Extent>,
    /// Why it does not cover the obligation, a stable name.
    pub reason: &'static str,
    /// The obligation paths the read leaves uncovered or excludes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

impl PartialCoverage {
    /// One line naming the read and what it leaves uncovered.
    pub fn label(&self) -> String {
        let model = self.model.as_deref().unwrap_or("model unrecorded");
        let extent = self
            .extent
            .as_ref()
            .map(crate::extent::Extent::label)
            .unwrap_or_else(|| "extent not established".into());
        format!(
            "partial coverage {} ({} {:?} by {} ({model}); {extent}): {}",
            self.event_id, self.source, self.verdict, self.reviewer, self.reason
        )
    }
}

/// An audit recorded against an `ineligible-review` debt that did not clear
/// it: listed beside the obligation, never counted against it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaterRead {
    pub event_id: String,
    pub reviewer: String,
    /// The model the audit recorded, kept raw; `model_recorded` is `false`
    /// beside it when it is missing, a placeholder or the audit's session id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_recorded: Option<bool>,
    /// The audit's session, which a model is judged against.
    #[serde(skip)]
    pub session: Option<String>,
}

impl Debt {
    /// Whether `event` declares this undischarged obligation again: the same
    /// patchset, reason, kind, coverage, and production, by the same declarer.
    pub fn restated_by(&self, event: &Event) -> bool {
        let Payload::DebtDeclared {
            reason,
            patchset_id,
            missing,
            coverage,
            production,
            ineligible,
            replayed,
            extent,
        } = &event.payload
        else {
            return false;
        };
        self.discharged_by.is_none()
            && self.reason == *reason
            && self.patchset_id == *patchset_id
            && self.missing == Some(*missing)
            && self.coverage.as_ref() == Some(coverage)
            && self.production == *production
            && self.ineligible.as_ref().map(|read| &read.record) == ineligible.as_ref()
            && self.replayed == *replayed
            && self.extent == *extent
            && self.actor == event.actor
            && self.on_behalf_of == event.on_behalf_of
    }
}

/// Permission for dirty evidence to count, at one revision.
///
/// Bound the way the thing it excuses is bound: gate evidence counts only at
/// the change's own head, so the waiver covers that revision and dies at the
/// next commit rather than standing as an open exemption.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirtyTreeWaiver {
    pub origin_replica_id: String,
    pub event_id: String,
    pub reason: String,
    /// The head this was declared at, and the only revision it covers.
    pub revision: String,
    pub actor: String,
    pub declared_at: chrono::DateTime<chrono::Utc>,
}

/// One fact a session judged load-bearing mid-work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeptContext {
    pub event_id: String,
    pub kind: KeptKind,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Events on this change the fact cites as its grounds. Additive in
    /// `arc-state/3` and `arc-status/27`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cites: Vec<String>,
    pub actor: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditVerdictEntry {
    #[serde(flatten)]
    pub basis: crate::review_clearance::Basis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiebreak_reviewer: Option<crate::policy::TiebreakReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiebreak_target: Option<String>,
    pub origin_replica_id: String,
    pub event_id: String,
    /// The integrated revision reviewed.
    pub revision: String,
    pub verdict: Verdict,
    pub body: Option<String>,
    /// Model identity recorded on the audit event, when one was declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The model the auditor's session store observed where it contradicted
    /// the recorded one. Independence judges the audit under both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_model: Option<String>,
    /// The originating session used to validate the recorded model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The non-authoring roles the auditor held on the audited work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_roles: Vec<crate::model::ReviewRole>,
    pub actor: String,
    pub on_behalf_of: Option<String>,
    /// Where `actor` came from. `None` on audits recorded before arc kept the
    /// provenance, which is unknown rather than declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_source: Option<ActorSource>,
    /// The receipt item this audit was ingested from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<crate::model::ReceiptReference>,
    /// What the auditor read. Absent, its extent is not established.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extent: Option<crate::extent::Extent>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl AuditVerdictEntry {
    pub fn effective_author(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.actor)
    }

    /// The models independence judges this audit under.
    pub fn judged_models(&self) -> Vec<crate::model::ReaderModel> {
        crate::model::ReaderModel::judged(self.model.as_deref(), self.observed_model.as_deref())
    }

    /// Whether arc invented the identity this audit is attributed to rather
    /// than somebody declaring it.
    pub fn author_assumed(&self) -> bool {
        author_assumed(self.on_behalf_of.as_deref(), self.actor_source)
    }
}

/// A recorded reference replay could not follow because the only map that
/// carried it to the revision it names was withdrawn. The event stays in the
/// ledger and the change stays readable; the reference counts for nothing
/// until a map carrying it is recorded again.
#[derive(Debug, Clone, Serialize)]
pub struct SetAsideReference {
    /// The event whose reference is set aside.
    pub event_id: String,
    /// `post-integration-verification` sets the whole receipt aside;
    /// `falsification` sets aside only the passing run's falsification claim.
    pub reference: &'static str,
    /// The revision the reference names.
    pub revision: String,
    /// The revision it has to follow from: the integrated commit, or the
    /// failure's recorded revision.
    pub follows: String,
}
