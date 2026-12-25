use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispositionEntry {
    pub origin_replica_id: String,
    pub gating_eligible: bool,
    pub event_id: String,
    pub status: DispositionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferral: Option<FindingDeferral>,
    pub commit: Option<String>,
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    pub actor: String,
    pub supersedes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindingState {
    pub forge_sources: Vec<crate::forge_observation::ForgeSource>,
    pub id: String,
    pub blocking: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<FindingTag>,
    pub severity: Severity,
    pub summary: String,
    pub body: Option<String>,
    pub patchset_id: Option<String>,
    pub anchor: Option<Anchor>,
    pub origin_event: String,
    pub reported_by: String,
    /// Subject the finding was filed for when a lead ran the ceremony.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    /// Where `reported_by` came from. `None` on findings recorded before arc
    /// kept the provenance, which is unknown rather than declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_source: Option<ActorSource>,
    /// Dispositions recorded while the change is open. On an integrated
    /// change they are the finding state it shipped with.
    pub dispositions: Vec<DispositionEntry>,
    /// Dispositions recorded after integration, for a finding open when the
    /// change shipped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_integration: Vec<DispositionEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<ReplyEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplyEntry {
    pub event_id: String,
    pub actor: String,
    pub body: String,
}

impl FindingState {
    pub fn effective_author(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.reported_by)
    }

    pub fn author_assumed(&self) -> bool {
        author_assumed(self.on_behalf_of.as_deref(), self.actor_source)
    }

    /// Disposition tips: dispositions not superseded by any later one.
    /// One tip = its status governs; several = contested.
    pub fn tips(&self) -> Vec<&DispositionEntry> {
        eligible_disposition_tips(&self.dispositions)
    }

    /// The outstanding handoff, using the effective post-integration disposition
    /// when one exists and the shipping disposition otherwise.
    pub(crate) fn current_deferral(&self) -> Option<(&DispositionEntry, &FindingDeferral)> {
        let tips = self.after_integration_tips();
        let tips = if tips.is_empty() { self.tips() } else { tips };
        match tips.as_slice() {
            [entry] if entry.status == DispositionStatus::Deferred => {
                Some((*entry, entry.deferral.as_ref()?))
            }
            _ => None,
        }
    }

    pub fn contested(&self) -> bool {
        self.tips().len() > 1
    }

    pub fn effective_status(&self) -> Option<DispositionStatus> {
        let tips = self.tips();
        if tips.len() == 1 {
            Some(tips[0].status)
        } else {
            None
        }
    }

    /// The tips among the dispositions recorded after integration.
    pub fn after_integration_tips(&self) -> Vec<&DispositionEntry> {
        eligible_disposition_tips(&self.after_integration)
    }

    /// Whether the finding's own dispositions release it. For a review
    /// finding on an integrated change they are the state it shipped with.
    pub fn released(&self) -> bool {
        history_releases(&self.dispositions)
    }

    /// Whether the finding's applicable history releases it: the dispositions
    /// recorded after integration when there are any, otherwise its own.
    pub fn currently_released(&self) -> bool {
        if self.after_integration_tips().is_empty() {
            self.released()
        } else {
            history_releases(&self.after_integration)
        }
    }

    /// How the finding stands after integration, as readers print it: the
    /// single tip's status, `contested` for several, `None` for none.
    pub fn after_integration_status(&self) -> Option<String> {
        match self.after_integration_tips().as_slice() {
            [] => None,
            [tip] => Some(format!("{:?}", tip.status).to_lowercase()),
            _ => Some("contested".into()),
        }
    }

    pub fn blocks_integration(&self) -> bool {
        if !self.blocking {
            return false;
        }
        match self.effective_status() {
            Some(status) => !status.releases_block(),
            None => true, // open or contested
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerdictEntry {
    #[serde(flatten)]
    pub basis: crate::review_clearance::Basis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiebreak_reviewer: Option<crate::policy::TiebreakReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiebreak_target: Option<String>,
    pub forge_sources: Vec<crate::forge_observation::ForgeSource>,
    pub forge_frontier: Option<Vec<String>>,
    pub origin_replica_id: String,
    pub event_id: String,
    pub patchset_id: String,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_observed: Option<crate::model::AuthorityObserved>,
    pub causes: Vec<ReviewCause>,
    pub body: Option<String>,
    /// Harness identity recorded on the verdict event, when one was established.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Model identity recorded on the verdict event, when one was declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The model the reviewer's session store observed where it
    /// contradicted the recorded one. Independence judges the verdict under
    /// both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_model: Option<String>,
    /// The originating session used to validate the recorded model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Why this verdict is owed corroboration, when the caller said it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional: Option<String>,
    pub actor: String,
    /// Subject the verdict was cast for, when a lead reviewed on behalf of one.
    pub on_behalf_of: Option<String>,
    /// Where `actor` came from. `None` on verdicts recorded before arc kept
    /// the provenance, which is unknown rather than declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_source: Option<ActorSource>,
    /// How this verdict relates to the verdict tips it observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<VerdictRelation>,
    /// Envelope schema version of the source event, kept in memory so tip
    /// projection can distinguish pre-relation single-store ledgers (`<= 3`)
    /// from post-relation ledgers (`>= 4`) without changing derived state JSON.
    #[serde(skip)]
    pub schema_version: u32,
    /// The receipt item this verdict was ingested from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<crate::model::ReceiptReference>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl VerdictEntry {
    /// The author policy attributes this verdict to: the subject when cast on
    /// behalf of one, otherwise the invoker.
    pub fn effective_author(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.actor)
    }

    /// The models independence judges this verdict under.
    pub fn judged_models(&self) -> Vec<crate::model::ReaderModel> {
        crate::model::ReaderModel::judged(self.model.as_deref(), self.observed_model.as_deref())
    }

    /// Whether arc invented the identity this verdict is attributed to. A
    /// delegated subject is always somebody's claim; an invoker is assumed
    /// only when arc took it from git config or the harness session with
    /// nobody offering one.
    pub fn author_assumed(&self) -> bool {
        author_assumed(self.on_behalf_of.as_deref(), self.actor_source)
    }

    /// Whether this verdict stands as a tip in the verdict graph rather than
    /// supporting an observed verdict.
    pub fn counts_as_tip(&self) -> bool {
        !matches!(
            self.relation.as_ref(),
            Some(VerdictRelation::Corroborates { .. })
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyToSendEntry {
    pub event_id: String,
    pub patchset_id: String,
    pub head: String,
    pub history: String,
    pub target_branch: Option<String>,
    pub target_revision: Option<String>,
    pub authorization: crate::model::AuthorizationBasis,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternalVerdictEntry {
    pub origin_replica_id: String,
    pub source: &'static str,
    pub event_id: String,
    pub revision: String,
    pub verdict: crate::model::ExternalVerdict,
    pub decided_by: String,
    pub reference: String,
    pub findings: Vec<crate::model::ExternalFinding>,
    pub recorded_by: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Append the dispositions a verdict or audit event carries to the findings
/// they name, as separate disposition events of that kind would append them.
/// A finding the event does not know, or one named twice, refuses the event.
pub(super) fn apply_inline_dispositions(
    findings: &mut BTreeMap<String, FindingState>,
    ev: &Event,
    dispositions: &[crate::model::InlineDisposition],
    kind: &str,
) -> Result<()> {
    let mut named = BTreeSet::new();
    for inline in dispositions {
        if !named.insert(inline.finding_id.as_str()) {
            bail!(
                "event {} disposes {kind} {:?} twice",
                ev.event_id,
                inline.finding_id
            );
        }
        let Some(finding) = findings.get_mut(&inline.finding_id) else {
            bail!(
                "event {} disposes unknown {kind} {:?}",
                ev.event_id,
                inline.finding_id
            );
        };
        finding.dispositions.push(DispositionEntry {
            deferral: None,
            origin_replica_id: ev.repository_id.clone(),
            gating_eligible: inline.status != DispositionStatus::Deferred,
            event_id: ev.event_id.clone(),
            status: inline.status,
            commit: None,
            evidence: inline.evidence.clone(),
            evidence_event_id: None,
            actor: ev.actor.clone(),
            supersedes: inline.supersedes.clone(),
        });
    }
    Ok(())
}

/// Whether a disposition history releases its finding: a single tip that is
/// resolved, accepted-risk, or obsolete. Several tips are contested and
/// release nothing.
pub(super) fn eligible_disposition_tips(entries: &[DispositionEntry]) -> Vec<&DispositionEntry> {
    let eligible: Vec<_> = entries
        .iter()
        .filter(|entry| entry.gating_eligible)
        .collect();
    let superseded: BTreeSet<_> = eligible
        .iter()
        .flat_map(|entry| entry.supersedes.iter().map(String::as_str))
        .collect();
    eligible
        .into_iter()
        .filter(|entry| !superseded.contains(entry.event_id.as_str()))
        .collect()
}

pub(super) fn history_releases(entries: &[DispositionEntry]) -> bool {
    matches!(eligible_disposition_tips(entries).as_slice(), [tip] if tip.status.releases_block())
}

pub(super) fn project_verdict_tips<'a>(
    entries: &[&'a VerdictEntry],
    closed: bool,
) -> Vec<&'a VerdictEntry> {
    if closed {
        let start = entries
            .iter()
            .rposition(|verdict| verdict.relation.is_none())
            .unwrap_or(0);
        let slice = &entries[start..];
        let superseded: BTreeSet<&str> = slice
            .iter()
            .flat_map(|entry| match entry.relation.as_ref() {
                Some(VerdictRelation::Supersedes { observed }) => observed.as_slice(),
                _ => &[],
            })
            .map(String::as_str)
            .collect();
        return slice
            .iter()
            .copied()
            .filter(|entry| entry.counts_as_tip() && !superseded.contains(entry.event_id.as_str()))
            .collect();
    }
    let mut superseded: BTreeSet<&str> = BTreeSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        match entry.relation.as_ref() {
            Some(VerdictRelation::Supersedes { observed }) => {
                superseded.extend(observed.iter().map(String::as_str));
            }
            Some(VerdictRelation::Corroborates { .. }) => {}
            None if entry.schema_version <= 3 => {
                for earlier in &entries[..idx] {
                    if earlier.relation.is_none()
                        && earlier.schema_version <= 3
                        && earlier.origin_replica_id == entry.origin_replica_id
                    {
                        superseded.insert(earlier.event_id.as_str());
                    }
                }
            }
            None => {}
        }
    }
    entries
        .iter()
        .copied()
        .filter(|entry| entry.counts_as_tip() && !superseded.contains(entry.event_id.as_str()))
        .collect()
}
