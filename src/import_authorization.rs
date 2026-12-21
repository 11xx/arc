//! Receiver-local publishing capabilities and admission evidence.
use crate::model::{DispositionStatus, ExternalVerdict, Payload};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug)]
pub struct Refusal(pub String);
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Refusal {}
fn refuse(message: String) -> anyhow::Error {
    Refusal(message).into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Facts,
    ReviewInput,
    ReviewAuthority,
    DebtInput,
    Waiver,
    Authority,
    Rewrite,
    Integration,
    ProvisionalIntegration,
    ExternalDecision,
}
impl Role {
    fn privileged(self) -> bool {
        matches!(
            self,
            Self::ReviewAuthority
                | Self::Waiver
                | Self::Authority
                | Self::Integration
                | Self::ExternalDecision
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicaPolicy {
    #[serde(default)]
    pub trusted_review_replicas: Vec<String>,
    #[serde(default)]
    pub publishers: Vec<Publisher>,
    #[serde(default)]
    pub provisional_enabled: Option<bool>,
    #[serde(default)]
    pub protected_targets: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publisher {
    pub principal: String,
    pub source_replica_id: String,
    #[serde(default)]
    pub origins: Vec<Origin>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub replica_id: String,
    pub roles: Vec<Role>,
    #[serde(default)]
    pub actors: Vec<String>,
}
impl ReplicaPolicy {
    pub fn validate(&self) -> Result<()> {
        let nonblank = |value: &str, key: &str| -> Result<()> {
            if value.trim().is_empty() {
                bail!("replica.{key}: blank identifier");
            }
            Ok(())
        };
        let mut principals = BTreeSet::new();
        for publisher in &self.publishers {
            nonblank(&publisher.principal, "publishers.principal")?;
            nonblank(&publisher.source_replica_id, "publishers.source_replica_id")?;
            if !principals.insert(&publisher.principal) {
                bail!(
                    "replica.publishers: duplicate principal {}",
                    publisher.principal
                );
            }
            let mut origins = BTreeSet::new();
            for origin in &publisher.origins {
                nonblank(&origin.replica_id, "publishers.origins.replica_id")?;
                if !origins.insert(&origin.replica_id) {
                    bail!(
                        "replica.publishers.origins: duplicate origin {}",
                        origin.replica_id
                    );
                }
                if origin.roles.iter().any(|role| role.privileged()) && origin.actors.is_empty() {
                    bail!("replica.publishers.origins.actors: privileged roles require an explicit actor allowlist");
                }
                let mut actors = BTreeSet::new();
                for actor in &origin.actors {
                    nonblank(actor, "publishers.origins.actors")?;
                    if !actors.insert(actor) {
                        bail!("replica.publishers.origins.actors: duplicate actor {actor}");
                    }
                }
                if origin.roles.iter().copied().collect::<BTreeSet<_>>().len() != origin.roles.len()
                {
                    bail!("replica.publishers.origins.roles: duplicate capability");
                }
            }
        }
        let mut trusted = BTreeSet::new();
        for origin in &self.trusted_review_replicas {
            nonblank(origin, "trusted_review_replicas")?;
            if !trusted.insert(origin) {
                bail!("replica.trusted_review_replicas: duplicate origin {origin}");
            }
        }
        Ok(())
    }
}

/// The capabilities a disposition of `status` needs, as one group.
fn disposition_roles(status: DispositionStatus) -> Vec<Role> {
    match status {
        DispositionStatus::AcceptedRisk | DispositionStatus::Deferred => vec![Role::Waiver],
        DispositionStatus::Resolved | DispositionStatus::Obsolete => vec![Role::ReviewAuthority],
        DispositionStatus::StillOpen | DispositionStatus::Disputed => vec![Role::Facts],
    }
}

/// Alternatives within a group; every group requires one granted capability.
pub fn required_roles(payload: &Payload) -> Option<Vec<Vec<Role>>> {
    use Payload::*;
    use Role::*;
    Some(match payload {
        // A disposition published inside the read asks what the same
        // disposition asks as its own event.
        VerdictRecorded { dispositions, .. } | AuditVerdictRecorded { dispositions, .. } => {
            let mut roles = vec![vec![ReviewInput, ReviewAuthority]];
            roles.extend(
                dispositions
                    .iter()
                    .map(|inline| disposition_roles(inline.status)),
            );
            roles
        }
        DebtDeclared { .. } | AuditDebtDeclared { .. } | DebtImportanceDeclared { .. } => {
            vec![vec![DebtInput, Waiver]]
        }
        // Historical bypasses retain their transport capability, without granting authority.
        DirtyTreeWaived { .. }
        | VerificationBypassed { .. }
        | HoldReleased { .. }
        | ReviewRoundsSet { .. } => {
            vec![vec![Waiver]]
        }
        // A suspension binds only the store that recorded it; carrying one
        // asks for the capability its acceptance would need there.
        GateBudgetsSuspended { .. } => vec![vec![Waiver]],
        GateBudgetsResumed { .. } => vec![vec![Facts]],
        DispositionRecorded { status, .. }
        | AuditDispositionRecorded { status, .. }
        | PostIntegrationDispositionRecorded { status, .. } => vec![disposition_roles(*status)],
        ExternalVerdictRecorded { verdict, .. } => {
            let mut roles = vec![vec![ExternalDecision]];
            if *verdict == ExternalVerdict::Rejected {
                roles.push(vec![Integration]);
            }
            roles
        }
        HistoryRewritten { .. } | HistoryRewriteWithdrawn { .. } => vec![vec![Rewrite]],
        ChangeProvisionallyIntegrated { .. } => vec![vec![ProvisionalIntegration]],
        ProvisionalIntegrationResolved { .. } => vec![vec![Integration]],
        // A relation decides what may integrate alone, so declaring or
        // withdrawing one is an integration decision.
        LandsWithDeclared { .. }
        | LandsWithWithdrawn { .. }
        | CrossRepoLandsWithDeclared { .. }
        | CrossRepoLandsWithWithdrawn { .. }
        | LandingPrepared { .. }
        | LandingAbandoned { .. } => vec![vec![Integration]],
        // A completion that carries debt publishes obligations as well as
        // closures, and needs the authority each requires.
        LandingCompleted { members, .. } => {
            let mut roles = vec![vec![Integration]];
            if members.iter().any(|member| member.debt.is_some()) {
                roles.push(vec![DebtInput, Waiver]);
            }
            roles
        }
        ChangeIntegrated { .. }
        | GateBaselineRecorded { .. }
        | IntegrationAsserted { .. }
        | ChangeClosed { .. }
        | ReadyToSend { .. } => vec![vec![Integration]],
        ChangeOpened {
            review_rounds: Some(_),
            ..
        }
        | ChangeOpened {
            review_rounds_unlimited: true,
            ..
        }
        | ChangeOpened {
            milestone_review_rounds: Some(_),
            ..
        }
        | ChangeOpened {
            final_round_max_lines: Some(_),
            ..
        }
        | ChangeOpened {
            milestone_final_round_max_lines: Some(_),
            ..
        }
        | BriefRecorded { .. }
        | PatchsetAdded {
            replayed_identical_from: Some(_),
            ..
        } => vec![vec![Facts], vec![Facts, Waiver]],
        ChangeCheckoutBound { .. }
        | SlotLeased { .. }
        | SlotReleased { .. }
        | ChangeOpened { .. }
        | ChangeRolesAsserted { .. }
        | RoleCorrectionRecorded { .. }
        | RoleCorrectionWithdrawn { .. }
        | MetadataUpdated { .. }
        | Message { .. }
        | ChangelogRecorded { .. }
        | PatchsetAdded { .. }
        | PatchsetAttributionAmended { .. }
        | ClaimSet { .. }
        | ClaimReleased { .. }
        | StageSet { .. }
        | RunCorrectionRecorded { .. }
        | GuardDecisionRecorded { .. }
        | ContextKept { .. }
        | CommentAdded { .. }
        | ReviewStarted { .. }
        | FindingAdded { .. }
        | ReplyAdded { .. }
        | AuditFindingAdded { .. }
        | PublicationVerified { .. }
        | VerificationRunStarted { .. }
        | VerificationRecorded { .. }
        | GateBudgetRaised { .. }
        | PostIntegrationVerificationRecorded { .. }
        | VerificationReused { .. }
        | VerificationBaseReused { .. }
        | HoldSet { .. }
        | IterationScopeSet { .. }
        | ForgeProjection { .. }
        | ForgeObservationRecorded { .. }
        | ForgeLink { .. }
        | ForgeChecks { .. }
        | ForgePrState { .. }
        | ReviewPassOpened { .. }
        | ReviewPassCompleted { .. }
        | ReviewPassAbandoned { .. }
        | CheckpointRecorded { .. }
        | RunDispatched { .. }
        | RunBound { .. }
        | RunEnded { .. }
        | CostFactsRetained { .. }
        | CandidateRegistered { .. }
        | CandidateJudged { .. }
        | CandidateRetired { .. }
        | CandidateEvidenceReceived { .. }
        | CandidateVerified { .. }
        | CandidateSelected { .. }
        | CandidatePromoted { .. }
        | ContextRead { .. }
        | ContextDeclared { .. }
        | ContextCaptureReported { .. } => vec![vec![Facts]],
        Unknown => return None,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportAuthorization {
    pub principal: String,
    pub authentication: String,
    pub received_sha256: String,
    pub source_replica_id: String,
    pub project_id: Option<String>,
    pub policy_sha256: String,
    pub events: Vec<EventAuthorization>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAuthorization {
    pub event_id: String,
    pub scope: String,
    pub origin_replica_id: String,
    pub event_sha256: String,
    pub authorized_roles: Vec<Role>,
}
pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
/// Bind the exact received input before interpreting its contents.
pub fn verify_received_digest(bytes: &[u8], expected: Option<&str>) -> Result<()> {
    if let Some(expected) = expected {
        let actual = digest(bytes);
        if expected != actual {
            return Err(refuse(format!(
                "received-byte digest mismatch: expected {expected}, actual {actual}"
            )));
        }
    }
    Ok(())
}

pub fn policy_digest(policy: &ReplicaPolicy) -> Result<String> {
    Ok(digest(&serde_json::to_vec(policy)?))
}

/// Optional dependency-closure context used to explain whether an unauthorized
/// incoming event is required by the selected change's history or falls outside
/// it, and to name the bounded remedy.
pub struct ClosureRemedyContext<'a> {
    pub change_id: &'a str,
    pub required_repository_event_ids: &'a BTreeSet<String>,
}

impl ClosureRemedyContext<'_> {
    fn format_suffix(&self, scope: &str, event_id: &str) -> String {
        let change = crate::context::shell_quote(self.change_id);
        if scope == "repository" && !self.required_repository_event_ids.contains(event_id) {
            format!(
                "; outside {}'s dependency closure; remedy: re-export {} with a scoped bundle \
                 (`arc replica bundle export {change} --output <file>`) rather than broadening replica \
                 capabilities or withdrawing published events",
                self.change_id, self.change_id
            )
        } else {
            format!(
                "; required by {}'s dependency closure; remedy: obtain an explicit capability \
                 grant from the authority holder in operator-policy.toml, or prepare an \
                 authority-native replacement change with retained lineage (never withdraw or \
                 delete published events to ship)",
                self.change_id
            )
        }
    }
}

/// The caller supplies only newly introduced events, after conflict detection.
pub struct ImportRequest<'a> {
    pub bytes: &'a [u8],
    pub principal: Option<&'a str>,
    pub received_sha256: Option<&'a str>,
    pub source_replica_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub receiver_id: &'a str,
    pub receiver_project: Option<&'a str>,
    pub events: &'a [(String, Value)],
    pub closure: Option<ClosureRemedyContext<'a>>,
}
pub fn plan_import(
    policy: &ReplicaPolicy,
    source: &Path,
    request: ImportRequest<'_>,
) -> Result<Option<ImportAuthorization>> {
    let enforced = request.receiver_project.is_some()
        || !policy.publishers.is_empty()
        || request.events.iter().any(|(_, event)| {
            matches!(
                event["event_type"].as_str(),
                Some("change-provisionally-integrated" | "provisional-integration-resolved")
            )
        });
    if request.principal.is_none() && request.received_sha256.is_none() && !enforced {
        return Ok(None);
    }
    let (Some(principal), Some(expected)) = (request.principal, request.received_sha256) else {
        return Err(refuse(format!(
            "receiving replica {} requires --publisher PRINCIPAL and --received-sha256 SHA256",
            request.receiver_id
        )));
    };
    let actual = digest(request.bytes);
    if expected != actual {
        return Err(refuse(format!(
            "received-byte digest mismatch: expected {expected}, actual {actual}"
        )));
    }
    let publisher = policy
        .publishers
        .iter()
        .find(|publisher| publisher.principal == principal)
        .ok_or_else(|| {
            refuse(format!(
                "unknown principal {principal}; declared exporter {:?}; enrollment source {}",
                request.source_replica_id,
                source.display()
            ))
        })?;
    if request.source_replica_id != Some(publisher.source_replica_id.as_str()) {
        return Err(refuse(format!("principal {principal}: declared exporter {:?} differs from enrolled exporter {}; enrollment source {}", request.source_replica_id, publisher.source_replica_id, source.display())));
    }
    if request.receiver_project.is_some() && request.project_id != request.receiver_project {
        let witness = request
            .events
            .first()
            .map(|(_, event)| {
                format!(
                    "event {}, recorded origin {}",
                    event["event_id"], event["repository_id"]
                )
            })
            .unwrap_or_else(|| "no newly introduced events".into());
        return Err(refuse(format!(
            "wrong project {:?} for receiving replica {} (project {:?}); {witness}",
            request.project_id, request.receiver_id, request.receiver_project
        )));
    }
    let mut events = Vec::new();
    for (scope, value) in request.events {
        let event_id = value["event_id"]
            .as_str()
            .context("event has no event_id")?;
        let origin_id = value["repository_id"]
            .as_str()
            .context("event has no recorded origin")?;
        let origin = publisher
            .origins
            .iter()
            .find(|origin| origin.replica_id == origin_id)
            .ok_or_else(|| {
                let remedy = request
                    .closure
                    .as_ref()
                    .map(|ctx| ctx.format_suffix(scope, event_id))
                    .unwrap_or_default();
                refuse(format!(
                    "project {:?}: event {event_id} has unenrolled origin {origin_id}{remedy}",
                    request.project_id
                ))
            })?;
        let requirements = if scope == "replica" {
            let event: crate::replica::ReplicaEvent = serde_json::from_value(value.clone())?;
            required_replica_roles(&event.payload)
        } else {
            let event: crate::model::Event = serde_json::from_value(value.clone())?;
            required_roles(&event.payload).ok_or_else(|| {
                refuse(format!(
                    "unclassified payload {} in event {event_id}",
                    value["event_type"]
                ))
            })?
        };
        let mut authorized_roles = Vec::new();
        for group in requirements {
            let granted: Vec<_> = group
                .iter()
                .filter(|role| origin.roles.contains(role))
                .copied()
                .collect();
            if granted.is_empty() {
                let remedy = request
                    .closure
                    .as_ref()
                    .map(|ctx| ctx.format_suffix(scope, event_id))
                    .unwrap_or_default();
                return Err(refuse(format!(
                    "event {event_id}, origin {origin_id}: missing capability {group:?}; claimed actor {}, subject {}{remedy}",
                    value["actor"], value["on_behalf_of"]
                )));
            }
            for role in granted {
                if role.privileged() {
                    let actor = if scope == "replica" {
                        value["recorded_by"].as_str()
                    } else {
                        value["actor"].as_str()
                    };
                    let subject = value["on_behalf_of"].as_str();
                    if actor
                        .is_none_or(|actor| !origin.actors.iter().any(|allowed| allowed == actor))
                        || subject.is_some_and(|subject| {
                            !origin.actors.iter().any(|allowed| allowed == subject)
                        })
                    {
                        let remedy = request
                            .closure
                            .as_ref()
                            .map(|ctx| ctx.format_suffix(scope, event_id))
                            .unwrap_or_default();
                        return Err(refuse(format!(
                            "event {event_id}, origin {origin_id}, role {role:?}: forbidden privileged actor {actor:?}, subject {subject:?}{remedy}"
                        )));
                    }
                }
                if !authorized_roles.contains(&role) {
                    authorized_roles.push(role);
                }
            }
        }
        events.push(EventAuthorization {
            event_id: event_id.into(),
            scope: scope.clone(),
            origin_replica_id: origin_id.into(),
            event_sha256: canonical_event_digest(value)?,
            authorized_roles,
        });
    }
    Ok(Some(ImportAuthorization {
        principal: principal.into(),
        authentication: "transport-asserted".into(),
        received_sha256: actual,
        source_replica_id: publisher.source_replica_id.clone(),
        project_id: request.project_id.map(str::to_string),
        policy_sha256: policy_digest(policy)?,
        events,
    }))
}

/// Canonical content includes the complete envelope and every payload field.
pub fn canonical_event_digest(value: &Value) -> Result<String> {
    #[cfg(test)]
    DIGESTS.with(|count| count.set(count.get() + 1));
    Ok(digest(&serde_json::to_vec(value)?))
}

pub fn validate_receipt_events(
    receipt: &ImportAuthorization,
    values: &[(String, Value)],
) -> Result<()> {
    let mut seen = BTreeSet::new();
    for grant in &receipt.events {
        if !seen.insert(&grant.event_id) {
            bail!("conflicting receipt identity {}", grant.event_id);
        }
        let value = values
            .iter()
            .find(|(scope, value)| {
                scope == &grant.scope && value["event_id"].as_str() == Some(&grant.event_id)
            })
            .map(|(_, value)| value)
            .with_context(|| {
                format!(
                    "receipt event {} has no matching scope {}",
                    grant.event_id, grant.scope
                )
            })?;
        if value["repository_id"].as_str() != Some(grant.origin_replica_id.as_str())
            || canonical_event_digest(value)? != grant.event_sha256
        {
            bail!(
                "receipt content digest or origin mismatch for {}",
                grant.event_id
            );
        }
    }
    Ok(())
}

/// Admission cannot introduce an ID already held with another scope or content.
pub fn validate_import_identities(
    store: &crate::store::Store,
    values: &[(String, Value)],
) -> Result<()> {
    let mut held = std::collections::BTreeMap::<String, BTreeSet<(String, String)>>::new();
    for change in store.list_change_ids()? {
        for (id, value) in store.raw_events(&change)? {
            held.entry(id)
                .or_default()
                .insert(("change".into(), canonical_event_digest(&value)?));
        }
    }
    for (id, value) in store.raw_repository_events_unseen(&BTreeSet::new())? {
        held.entry(id)
            .or_default()
            .insert(("repository".into(), canonical_event_digest(&value)?));
    }
    for (scope, value) in values {
        let id = value["event_id"]
            .as_str()
            .context("import event has no ID")?;
        let identity = (scope.clone(), canonical_event_digest(value)?);
        let identities = held.entry(id.into()).or_default();
        if identities.iter().any(|existing| existing != &identity) {
            bail!("conflicting event identity {id}: scope or canonical content differs");
        }
        identities.insert(identity);
    }
    Ok(())
}

/// Receiver permissions remain separate from the recorded verdict graph.
///
/// A scope describes the ledger as it stood when it was derived. A reader that
/// consults several changes derives it once, for its one read, and passes it
/// to each; a reader that writes derives a fresh one after the write.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrivilegeScope {
    pub local_origin: String,
    pub authority_holder: Option<String>,
    pub authority_grant_holders: std::collections::BTreeMap<String, String>,
    pub origin_names: std::collections::BTreeMap<String, String>,
    pub trusted_review_replicas: Vec<String>,
    pub admissions: std::collections::BTreeMap<String, EventAuthorization>,
    pub imported_event_ids: BTreeSet<String>,
    /// Scope, origin and content digest the ledger holds for each admitted
    /// event, which an admission must match to take effect.
    pub bound_events: std::collections::BTreeMap<String, (String, String, String)>,
    /// Event IDs held twice with different scope, origin or content,
    /// admitted or not.
    pub ambiguous_event_ids: BTreeSet<String>,
}

/// Where a ledger holds events: one change's, or the repository's.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum EventHolder {
    Change(String),
    Repository,
}

/// Count scope derivations within the unit-test thread.
#[cfg(test)]
fn note_scope_derived() {
    DERIVATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
thread_local! {
    static DERIVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DIGESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type BoundEvents = std::collections::BTreeMap<String, (String, String, String)>;

/// The identity the ledger holds for every event an admission names, and the
/// IDs held twice with different identities.
///
/// An ID listed by two holders is contested and bound like an admitted one,
/// so that the same ID with different content, origin or scope is seen as
/// ambiguous wherever it sits. A holder that cannot be read binds nothing.
fn bind_held_events(
    store: &crate::store::Store,
    batches: &[crate::store::ImportBatch],
    admitted: &std::collections::BTreeMap<String, EventAuthorization>,
) -> Result<(BoundEvents, BTreeSet<String>)> {
    let ids_of = |values: &[Value]| -> Vec<String> {
        values
            .iter()
            .filter_map(|value| value["event_id"].as_str().map(str::to_string))
            .collect()
    };
    let mut holders: Vec<EventHolder> = Vec::new();
    let mut listed: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
    for change in store.list_change_ids_in(batches)? {
        let Ok(mut ids) = store.event_file_ids(&change) else {
            continue;
        };
        for batch in batches.iter().filter(|batch| batch.change_id == change) {
            ids.extend(ids_of(&batch.events));
        }
        holders.push(EventHolder::Change(change));
        for id in ids {
            listed.entry(id).or_default().push(holders.len() - 1);
        }
    }
    if let Ok(mut ids) = store.repository_event_file_ids() {
        for batch in batches {
            ids.extend(ids_of(&batch.repository_events));
        }
        holders.push(EventHolder::Repository);
        for id in ids {
            listed.entry(id).or_default().push(holders.len() - 1);
        }
    }
    let contested = |id: &str| {
        admitted.contains_key(id) || listed.get(id).is_some_and(|holders| holders.len() > 1)
    };
    let to_read: BTreeSet<usize> = listed
        .iter()
        .filter(|(id, _)| contested(id))
        .flat_map(|(_, holders)| holders.iter().copied())
        .collect();
    let mut bound_events = BoundEvents::new();
    let mut ambiguous_event_ids = BTreeSet::new();
    for index in to_read {
        let (scope, read) = match &holders[index] {
            EventHolder::Change(change) => ("change", store.raw_events_in(change, batches)),
            EventHolder::Repository => ("repository", store.raw_repository_events_in(batches)),
        };
        let Ok(values) = read else {
            continue;
        };
        for (id, value) in values.into_iter().filter(|(id, _)| contested(id)) {
            let identity = (
                scope.to_string(),
                value["repository_id"]
                    .as_str()
                    .context("event has no origin")?
                    .to_string(),
                canonical_event_digest(&value)?,
            );
            if let Some(held) = bound_events.insert(id.clone(), identity.clone()) {
                if held != identity {
                    ambiguous_event_ids.insert(id);
                }
            }
        }
    }
    Ok((bound_events, ambiguous_event_ids))
}

impl PrivilegeScope {
    /// Derive the scope from the ledger as it stands. The import batches come
    /// from the store, so a process that shares its reads decodes each batch
    /// once for the store and the scope together.
    pub fn for_store(store: &crate::store::Store) -> Result<Self> {
        Self::for_batches(store, &store.import_batches()?)
    }

    /// Derive the scope from the ledger, judging the import batches a read of
    /// it already holds.
    ///
    /// Only an event an admission receipt names, or one whose ID the ledger
    /// holds in more than one place, is read for its identity: IDs come from
    /// file names and import batches, and the digest that binds an admission
    /// to the bytes it admitted is computed for those events alone. The cost
    /// grows with the admissions, not with the ledger.
    pub fn for_batches(
        store: &crate::store::Store,
        batches: &[crate::store::ImportBatch],
    ) -> Result<Self> {
        #[cfg(test)]
        note_scope_derived();
        let _phase = crate::perf::phase("scope");
        crate::perf::count("scope_derivations", 1);
        let policy = match &store.operator_policy_path {
            Some(path) => crate::policy::replica_at(path)?,
            None => ReplicaPolicy::default(),
        };
        let mut admissions = std::collections::BTreeMap::new();
        let mut imported_event_ids = BTreeSet::new();
        for batch in batches {
            for value in batch.events.iter().chain(&batch.repository_events) {
                imported_event_ids.insert(
                    value["event_id"]
                        .as_str()
                        .context("imported event has no ID")?
                        .to_string(),
                );
            }
            if let Some(receipt) = &batch.authorization {
                for event in &receipt.events {
                    if admissions
                        .insert(event.event_id.clone(), event.clone())
                        .is_some()
                    {
                        bail!("duplicate event authorization receipt");
                    }
                }
            }
        }
        let (mut bound_events, ambiguous_event_ids) = if admissions.is_empty() {
            Default::default()
        } else {
            bind_held_events(store, batches, &admissions)?
        };
        admissions.retain(|id, receipt| {
            !ambiguous_event_ids.contains(id)
                && bound_events.get(id).is_some_and(|(scope, origin, hash)| {
                    scope == &receipt.scope
                        && origin == &receipt.origin_replica_id
                        && hash == &receipt.event_sha256
                })
        });
        bound_events.retain(|id, _| admissions.contains_key(id));
        let replica = crate::replica::status(store)?;
        let authority_holder = replica
            .authority
            .as_ref()
            .and_then(|authority| authority.holder.as_ref())
            .map(|holder| holder.repository_id.clone());
        let origin_names = replica
            .local
            .into_iter()
            .chain(replica.peers)
            .map(|identity| (identity.repository_id, identity.name))
            .collect();
        Ok(Self {
            authority_holder,
            authority_grant_holders: crate::replica::grant_holders(store)?,
            origin_names,
            local_origin: store.repository_id.clone(),
            trusted_review_replicas: policy.trusted_review_replicas,
            admissions,
            imported_event_ids,
            bound_events,
            ambiguous_event_ids,
        })
    }
    pub fn admission_for(&self, event_id: &str) -> Option<&EventAuthorization> {
        if self.ambiguous_event_ids.contains(event_id) {
            return None;
        }
        let receipt = self.admissions.get(event_id)?;
        let (scope, origin, hash) = self.bound_events.get(event_id)?;
        (scope == &receipt.scope
            && origin == &receipt.origin_replica_id
            && hash == &receipt.event_sha256)
            .then_some(receipt)
    }

    pub fn permits(&self, event_id: &str, origin: &str, role: Role) -> bool {
        if self.ambiguous_event_ids.contains(event_id) {
            return false;
        }
        let capability = match self.admission_for(event_id) {
            Some(receipt) => {
                receipt.origin_replica_id == origin && receipt.authorized_roles.contains(&role)
            }
            None => origin == self.local_origin && !self.imported_event_ids.contains(event_id),
        };
        capability
            && (role != Role::ReviewAuthority
                || origin == self.local_origin
                || self
                    .trusted_review_replicas
                    .iter()
                    .any(|trusted| trusted == origin))
    }
    pub fn provenance(&self, event_id: &str) -> &'static str {
        if self.admission_for(event_id).is_some() {
            "transport-asserted"
        } else {
            "legacy-unknown"
        }
    }
    pub fn rejection(&self, event_id: &str, origin: &str) -> Option<String> {
        if self.permits(event_id, origin, Role::ReviewAuthority) {
            None
        } else if self
            .admission_for(event_id)
            .is_none_or(|event| !event.authorized_roles.contains(&Role::ReviewAuthority))
        {
            Some(format!(
                "origin {origin} has no admitted review-authority; local verdict owed"
            ))
        } else {
            Some(format!(
                "origin {origin} is not trusted for review; local verdict owed"
            ))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedVerdictProvenance {
    pub origin_replica_id: String,
    pub admission_provenance: String,
    pub receipt: Option<EventAuthorization>,
}

/// Every replica payload is an authority assertion, including membership.
pub fn required_replica_roles(payload: &crate::replica::ReplicaPayload) -> Vec<Vec<Role>> {
    use crate::replica::ReplicaPayload::*;
    match payload {
        Initialized
        | Paired { .. }
        | AuthorityOffered { .. }
        | AuthorityAcquired { .. }
        | AuthorityReclaimed { .. }
        | AuthorityReclaimRequested { .. }
        | AuthorityReturnConfirmed { .. } => vec![vec![Role::Authority]],
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custody: Option<crate::custody::TransferSummary>,
    pub introduced_event_ids: Vec<String>,
    pub authorization: Option<ImportAuthorization>,
}
pub type ImportResult = crate::model::OperationResult<ImportSummary>;

#[cfg(test)]
pub fn scope_derivations() -> usize {
    DERIVATIONS.with(std::cell::Cell::get)
}

/// Pause an import at an authorization boundary until its test releases it.
#[cfg(debug_assertions)]
pub(crate) fn test_rendezvous(phase: &str) -> anyhow::Result<()> {
    use std::io::{Read, Write};

    if std::env::var("ARC_TEST_IMPORT_RENDEZVOUS").as_deref() != Ok(phase) {
        return Ok(());
    }
    let mut stderr = std::io::stderr().lock();
    writeln!(stderr, "arc test: import {phase}")?;
    stderr.flush()?;
    drop(stderr);
    let mut release = [0];
    std::io::stdin().read_exact(&mut release)?;
    anyhow::ensure!(release == *b"+", "invalid import rendezvous release");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use serde_json::json;
    use std::collections::BTreeMap;

    const LOCAL: &str = "local-replica";
    const PEER: &str = "peer-replica";

    struct Ledger {
        dir: tempfile::TempDir,
        store: Store,
    }

    fn event(id: &str, change: &str, origin: &str, text: &str) -> Value {
        json!({
            "event_id": id,
            "change_id": change,
            "repository_id": origin,
            "event_type": "message",
            "text": text,
        })
    }

    impl Ledger {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("config.json"),
                json!({
                    "schema_version": 1,
                    "repository_id": LOCAL,
                    "created_at": "2026-10-01T00:00:00Z",
                })
                .to_string(),
            )
            .unwrap();
            let store = Store {
                operator_policy_path: None,
                root: dir.path().to_path_buf(),
                repository_id: LOCAL.into(),
                require_declared_actor: false,
                require_declared_actor_sources: Vec::new(),
                review_clearance: Default::default(),
                read_only: false,
            };
            Self { dir, store }
        }

        fn put(&self, change: &str, value: &Value) {
            let events = self.dir.path().join("changes").join(change).join("events");
            std::fs::create_dir_all(&events).unwrap();
            let id = value["event_id"].as_str().unwrap();
            std::fs::write(events.join(format!("{id}.json")), value.to_string()).unwrap();
        }

        /// Publish one import batch whose receipt admits `admitted`.
        fn deliver(
            &self,
            name: &str,
            change: &str,
            events: &[Value],
            repository_events: &[Value],
            admitted: &[&str],
        ) {
            let grant = |scope: &str, value: &Value| EventAuthorization {
                event_id: value["event_id"].as_str().unwrap().into(),
                scope: scope.into(),
                origin_replica_id: value["repository_id"].as_str().unwrap().into(),
                event_sha256: canonical_event_digest(value).unwrap(),
                authorized_roles: vec![Role::Facts],
            };
            let granted = events
                .iter()
                .map(|value| grant("change", value))
                .chain(
                    repository_events
                        .iter()
                        .map(|value| grant("repository", value)),
                )
                .filter(|grant| admitted.contains(&grant.event_id.as_str()))
                .collect::<Vec<_>>();
            let batch = json!({
                "schema": "arc-import-batch/1",
                "change_id": change,
                "events": events,
                "repository_events": repository_events,
                "authorization": ImportAuthorization {
                    principal: "channel".into(),
                    authentication: "transport-asserted".into(),
                    received_sha256: "0".repeat(64),
                    source_replica_id: PEER.into(),
                    project_id: None,
                    policy_sha256: "0".repeat(64),
                    events: granted,
                },
            });
            let imports = self.dir.path().join("imports");
            std::fs::create_dir_all(&imports).unwrap();
            std::fs::write(imports.join(format!("{name}.json")), batch.to_string()).unwrap();
        }
    }

    /// The identity of every event the ledger holds, bound in full.
    fn reference_binding(
        store: &Store,
        admissions: &mut BTreeMap<String, EventAuthorization>,
    ) -> (BoundEvents, BTreeSet<String>) {
        let mut bound_events = BoundEvents::new();
        let mut ambiguous = BTreeSet::new();
        let mut bind = |scope: &str, id: String, value: Value| {
            let identity = (
                scope.to_string(),
                value["repository_id"].as_str().unwrap().to_string(),
                canonical_event_digest(&value).unwrap(),
            );
            if let Some(held) = bound_events.insert(id.clone(), identity.clone()) {
                if held != identity {
                    ambiguous.insert(id);
                }
            }
        };
        for change in store.list_change_ids().unwrap() {
            if let Ok(values) = store.raw_events(&change) {
                for (id, value) in values {
                    bind("change", id, value);
                }
            }
        }
        if let Ok(values) = store.raw_repository_events_unseen(&BTreeSet::new()) {
            for (id, value) in values {
                bind("repository", id, value);
            }
        }
        admissions.retain(|id, receipt| {
            !ambiguous.contains(id)
                && bound_events.get(id).is_some_and(|(scope, origin, hash)| {
                    scope == &receipt.scope
                        && origin == &receipt.origin_replica_id
                        && hash == &receipt.event_sha256
                })
        });
        (bound_events, ambiguous)
    }

    /// Admitted and unadmitted events, IDs held twice (one admitted, one not),
    /// and an admitted event whose change cannot be read.
    fn fixture(unadmitted: usize) -> Ledger {
        let ledger = Ledger::new();
        ledger.put("alpha", &event("A1", "alpha", LOCAL, "local"));
        for index in 0..unadmitted {
            ledger.put(
                "gamma",
                &event(&format!("L{index:03}"), "gamma", LOCAL, "bulk"),
            );
        }
        let remote = |id: &str, change: &str| event(id, change, PEER, "remote");
        // B1 and R1 are admitted and held once; B2 is admitted but a second
        // holder carries other content under its ID.
        ledger.deliver(
            "one",
            "beta",
            &[remote("B1", "beta"), remote("B2", "beta")],
            &[json!({
                "event_id": "R1",
                "change_id": null,
                "repository_id": PEER,
                "event_type": "paired",
            })],
            &["B1", "B2", "R1"],
        );
        ledger.put("alpha", &event("B2", "alpha", LOCAL, "second holder"));
        // U1 is unadmitted and held by two changes.
        ledger.put("alpha", &event("U1", "alpha", LOCAL, "first"));
        ledger.put("gamma", &event("U1", "gamma", LOCAL, "second"));
        // X1 is admitted, but its change holds a file under the same ID with
        // other content, so the change cannot be read.
        ledger.put("delta", &event("X1", "delta", LOCAL, "file"));
        ledger.deliver("two", "delta", &[remote("X1", "delta")], &[], &["X1"]);
        ledger
    }

    fn all_ids(ledger: &Ledger) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        for change in ledger.store.list_change_ids().unwrap() {
            ids.extend(ledger.store.event_file_ids(&change).unwrap());
        }
        ids.extend(["B1", "B2", "R1", "X1", "U1", "A1", "missing"].map(String::from));
        ids
    }

    #[test]
    fn admission_and_ambiguity_match_binding_every_event() {
        let ledger = fixture(5);
        let scope = PrivilegeScope::for_store(&ledger.store).unwrap();

        let mut expected = BTreeMap::new();
        for batch in crate::store::import_batches(&ledger.store.root).unwrap() {
            for event in batch.authorization.unwrap().events {
                expected.insert(event.event_id.clone(), event);
            }
        }
        let (_, ambiguous) = reference_binding(&ledger.store, &mut expected);

        assert_eq!(
            expected.keys().collect::<Vec<_>>(),
            vec!["B1", "R1"],
            "the fixture admits the unambiguous, readable events"
        );
        assert_eq!(scope.admissions, expected);
        assert_eq!(
            scope.ambiguous_event_ids, ambiguous,
            "ambiguity covers admitted and unadmitted IDs alike"
        );
        assert_eq!(
            ambiguous,
            BTreeSet::from(["B2".to_string(), "U1".to_string()])
        );
        for id in all_ids(&ledger) {
            for role in [Role::Facts, Role::ReviewAuthority] {
                for origin in [LOCAL, PEER] {
                    let mut reference = scope.clone();
                    reference.admissions = expected.clone();
                    reference.ambiguous_event_ids = ambiguous.clone();
                    assert_eq!(
                        scope.permits(&id, origin, role),
                        reference.permits(&id, origin, role),
                        "{id} {origin} {role:?}"
                    );
                }
            }
            assert_eq!(
                scope.provenance(&id),
                if expected.contains_key(&id) {
                    "transport-asserted"
                } else {
                    "legacy-unknown"
                },
                "{id}"
            );
        }
        assert_eq!(
            scope.bound_events.keys().collect::<Vec<_>>(),
            scope.admissions.keys().collect::<Vec<_>>(),
            "only admitted events keep a bound identity"
        );
    }

    #[test]
    fn digests_cover_admitted_events_not_the_ledger() {
        let digests = |unadmitted: usize| {
            let ledger = fixture(unadmitted);
            DIGESTS.with(|count| count.set(0));
            PrivilegeScope::for_store(&ledger.store).unwrap();
            DIGESTS.with(std::cell::Cell::get)
        };
        let small = digests(0);
        assert!(small > 0);
        assert_eq!(digests(60), small);
    }

    #[test]
    fn an_absent_receipt_leaves_the_ledger_unread() {
        let ledger = Ledger::new();
        for index in 0..20 {
            ledger.put(
                "alpha",
                &event(&format!("L{index:03}"), "alpha", LOCAL, "bulk"),
            );
        }
        DIGESTS.with(|count| count.set(0));
        let scope = PrivilegeScope::for_store(&ledger.store).unwrap();
        assert_eq!(DIGESTS.with(std::cell::Cell::get), 0);
        assert!(scope.admissions.is_empty() && scope.ambiguous_event_ids.is_empty());
    }

    #[test]
    fn each_derivation_is_counted() {
        let ledger = Ledger::new();
        let before = scope_derivations();
        PrivilegeScope::for_store(&ledger.store).unwrap();
        PrivilegeScope::for_store(&ledger.store).unwrap();
        assert_eq!(scope_derivations() - before, 2);
    }
}
