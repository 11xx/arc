use super::*;

impl Store {
    pub(crate) fn adopt_concurrency(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(11))
    }

    pub(crate) fn adopt_base_passes(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(10))
    }

    pub(crate) fn adopt_budgets(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(9))
    }

    pub(crate) fn adopt_budget_modes(&self) -> Result<()> {
        self.refuse_read_only()?;
        self.stamp_format(Some(17))
    }

    pub(super) fn stamp_format_for(&self, payload: &Payload) -> Result<()> {
        if crate::gate_budget::payload_uses_budget_mode(payload) {
            self.adopt_budget_modes()?;
        }
        if crate::gate_work::payload_uses_work(payload) {
            self.stamp_format(Some(12))?;
        }
        if crate::gate_suspension::payload_uses_suspension(payload) {
            self.stamp_format(Some(13))?;
        }
        if crate::gate_concurrency::payload_uses_concurrency(payload) {
            self.adopt_concurrency()?;
        }
        if crate::gate_budget::budgeted_payload(payload) {
            self.adopt_budgets()?;
        }
        if payload_uses_review_rounds(payload) {
            self.stamp_format(Some(14))?;
        }
        if payload_uses_cross_repo_lands_with(payload) {
            self.stamp_format(Some(15))?;
        }
        if payload_uses_final_round_max_lines(payload) {
            self.stamp_format(Some(16))?;
        }
        let introduced_in = match payload {
            Payload::GateBaselineRecorded { .. } | Payload::VerificationBaseReused { .. } => {
                Some(10)
            }
            // An older reader ignores the field and keeps a finding resolved
            // that the event reopens, so it must refuse the store instead.
            Payload::VerdictRecorded { dispositions, .. }
            | Payload::AuditVerdictRecorded { dispositions, .. }
                if !dispositions.is_empty() =>
            {
                Some(7)
            }
            // An older reader ignores an extent and reads the obligation as
            // discharged by a read that does not cover it.
            Payload::DebtDeclared {
                extent: Some(_), ..
            }
            | Payload::AuditVerdictRecorded {
                extent: Some(_), ..
            } => Some(7),
            Payload::ChangeProvisionallyIntegrated { .. }
            | Payload::ProvisionalIntegrationResolved { .. } => Some(7),
            Payload::VerdictRecorded {
                authority_observed: Some(_),
                ..
            } => Some(7),
            Payload::ExternalVerdictRecorded { .. }
            | Payload::ReadyToSend { .. }
            | Payload::IntegrationAsserted {
                external_reference: Some(_),
                ..
            }
            | Payload::ChangeIntegrated {
                authorization:
                    Some(crate::model::AuthorizationBasis {
                        external_verdict: Some(_),
                        ..
                    }),
                ..
            } => Some(4),
            Payload::ChangeIntegrated {
                authorization: Some(authorization),
                ..
            } if authorization.verdict_event_id.is_none() => Some(3),
            // An older reader follows an approval through every rewrite, the
            // ones that changed content included.
            Payload::HistoryRewritten { .. } => Some(6),
            // An older reader skips the candidate ledger and would report a
            // registered candidate's pin as unregistered, and skips relations
            // and would explain a change with recorded reads as having none.
            payload if is_candidate_payload(payload) => Some(7),
            Payload::ContextRead { .. }
            | Payload::ContextDeclared { .. }
            | Payload::ContextCaptureReported { .. } => Some(7),
            Payload::HistoryRewriteWithdrawn { .. }
            | Payload::ChangeRolesAsserted { .. }
            | Payload::ChangeCheckoutBound { .. }
            | Payload::SlotLeased { .. }
            | Payload::SlotReleased { .. } => Some(7),
            // An older reader skips a post-integration disposition and reports
            // the finding with no disposition after it shipped.
            Payload::PostIntegrationDispositionRecorded { .. } => Some(7),
            // An older reader skips a post-integration verification and reports
            // the integrated change with nothing observed after it shipped.
            Payload::PostIntegrationVerificationRecorded { .. } => Some(7),
            // An older reader lists a journal-subject dispatch as unattributed
            // and skips a binding, reporting a bound run as unbound.
            Payload::RunDispatched {
                journal: Some(_), ..
            }
            | Payload::RunBound { .. }
            | Payload::CostFactsRetained { .. } => Some(7),
            // An older reader projects a record that a change needs no entry
            // as an entry with an empty category and body.
            Payload::ChangelogRecorded {
                no_entry_reason: Some(_),
                ..
            } => Some(7),
            // An older reader skips a relation and integrates one member
            // alone, and skips a landing and reads its members as open.
            Payload::LandsWithDeclared { .. }
            | Payload::LandsWithWithdrawn { .. }
            | Payload::LandingPrepared { .. }
            | Payload::LandingCompleted { .. }
            | Payload::LandingAbandoned { .. } => Some(7),
            // An older reader skips a checkpoint and reports none recorded.
            Payload::CheckpointRecorded { .. } => Some(7),
            Payload::ChangeIntegrated { .. } | Payload::IntegrationAsserted { .. } => Some(2),
            _ => None,
        };
        self.stamp_format(introduced_in)
    }

    /// Decide the format barrier from imported JSON. Candidate event kinds
    /// share their classification with typed records.
    #[cfg(test)]
    pub(super) fn stamp_format_for_value(&self, value: Option<&serde_json::Value>) -> Result<()> {
        if value.is_some_and(has_budget_mode_semantics) {
            self.adopt_budget_modes()?;
        }
        if value.is_some_and(has_final_round_max_lines_semantics) {
            self.stamp_format(Some(16))?;
        }
        if value.is_some_and(has_cross_repo_lands_with_semantics) {
            self.stamp_format(Some(15))?;
        }
        if value.is_some_and(has_review_round_semantics) {
            self.stamp_format(Some(14))?;
        }
        if value.is_some_and(has_work_semantics) {
            self.stamp_format(Some(12))?;
        }
        if value.is_some_and(has_suspension_semantics) {
            self.stamp_format(Some(13))?;
        }
        if value.is_some_and(has_concurrent_semantics) {
            self.adopt_concurrency()?;
        }
        if value.is_some_and(has_base_pass_semantics) {
            self.adopt_base_passes()?;
        }
        if value.is_some_and(has_budget_semantics) {
            self.adopt_budgets()?;
        }
        if value
            .and_then(|value| value.get("session_resolution"))
            .and_then(serde_json::Value::as_str)
            == Some("unresolved")
        {
            self.stamp_format(Some(5))?;
        }
        let introduced_in = match value
            .and_then(|value| value.get("event_type"))
            .and_then(serde_json::Value::as_str)
        {
            Some("verdict-recorded") | Some("audit-verdict-recorded")
                if value
                    .and_then(|value| value.get("dispositions"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|dispositions| !dispositions.is_empty()) =>
            {
                Some(7)
            }
            Some("debt-declared") | Some("audit-verdict-recorded")
                if value
                    .and_then(|value| value.get("extent"))
                    .is_some_and(|extent| !extent.is_null()) =>
            {
                Some(7)
            }
            Some("external-verdict-recorded") | Some("ready-to-send") => Some(4),
            Some("history-rewritten") => Some(6),
            Some("verdict-recorded")
                if value
                    .and_then(|value| value.get("authority_observed"))
                    .is_some_and(|observed| !observed.is_null()) =>
            {
                Some(7)
            }
            Some(event_type) if is_candidate_event_type(event_type) => Some(7),
            Some("context-read") | Some("context-declared") | Some("context-capture-reported") => {
                Some(7)
            }
            Some("history-rewrite-withdrawn")
            | Some("change-roles-asserted")
            | Some("change-checkout-bound") => Some(7),
            Some("post-integration-disposition-recorded")
            | Some("post-integration-verification-recorded") => Some(7),
            Some("run-bound") | Some("cost-facts-retained") => Some(7),
            Some("run-dispatched")
                if value
                    .and_then(|value| value.get("journal"))
                    .is_some_and(|journal| !journal.is_null()) =>
            {
                Some(7)
            }
            Some("changelog-recorded")
                if value
                    .and_then(|value| value.get("no_entry_reason"))
                    .is_some_and(|reason| !reason.is_null()) =>
            {
                Some(7)
            }
            Some("integration-asserted")
                if value
                    .and_then(|value| value.get("external_reference"))
                    .and_then(serde_json::Value::as_str)
                    .is_some() =>
            {
                Some(4)
            }
            Some("change-integrated")
                if value
                    .and_then(|value| value.get("authorization"))
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(authorization_has_external_verdict) =>
            {
                Some(4)
            }
            Some("change-integrated")
                if value
                    .and_then(|value| value.get("authorization"))
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(authorization_has_no_verdict) =>
            {
                Some(3)
            }
            Some("change-provisionally-integrated" | "provisional-integration-resolved") => Some(7),
            Some(
                "lands-with-declared"
                | "lands-with-withdrawn"
                | "landing-prepared"
                | "landing-completed"
                | "landing-abandoned"
                | "checkpoint-recorded",
            ) => Some(7),
            Some("change-integrated") | Some("integration-asserted") => Some(2),
            _ => None,
        };
        self.stamp_format(introduced_in)
    }

    pub(super) fn stamp_format(&self, introduced_in: Option<u32>) -> Result<()> {
        let Some(introduced_in) = introduced_in else {
            return Ok(());
        };
        // Different changes have different transition locks, but all of them
        // update this one monotonic barrier. Serialize the read-modify-rename
        // so a stale writer for an older format cannot land after a newer one.
        let _format = self.lock_format()?;
        self.stamp_format_locked(introduced_in)
    }

    pub(super) fn stamp_format_locked(&self, introduced_in: u32) -> Result<()> {
        let config_path = self.root.join("config.json");
        let mut cfg: StoreConfig = match fs::read(&config_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("malformed arc config.json")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let cfg = StoreConfig {
                    schema_version: introduced_in,
                    repository_id: self.repository_id.clone(),
                    created_at: chrono::Utc::now(),
                };
                write_exclusive(&config_path, &serde_json::to_vec_pretty(&cfg)?)?;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        if cfg.schema_version >= introduced_in {
            return Ok(());
        }
        cfg.schema_version = introduced_in;
        let body = serde_json::to_vec_pretty(&cfg)?;
        let temporary = config_path.with_extension(format!("json.{}", ids::new_identifier()));
        forget_shared_reads(Some(&self.root));
        let publish = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .with_context(|| format!("cannot create {}", temporary.display()))?;
            file.write_all(&body)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &config_path).with_context(|| {
                format!("cannot stamp store format in {}", config_path.display())
            })?;
            let directory = File::open(&self.root)
                .with_context(|| format!("cannot fsync {}", self.root.display()))?;
            directory
                .sync_all()
                .with_context(|| format!("cannot fsync {}", self.root.display()))?;
            Ok(())
        })();
        if publish.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        publish
    }

    /// Repair stores written during the format-3 omission window. Those
    /// ledgers already contain waiver-only integration events that a format-2
    /// reader cannot decode, so restoring the barrier records an existing fact
    /// rather than upgrading an otherwise old-readable store on mere access.
    pub(super) fn repair_missing_format_three_stamp(&self) -> Result<()> {
        let config_path = self.root.join("config.json");
        let cfg: StoreConfig = serde_json::from_slice(&fs::read(&config_path)?)
            .context("malformed arc config.json")?;
        if cfg.schema_version >= 3 || !self.contains_waiver_only_integration()? {
            return Ok(());
        }
        self.stamp_format(Some(3))
    }

    fn contains_waiver_only_integration(&self) -> Result<bool> {
        let changes = self.changes_dir();
        let entries = match fs::read_dir(&changes) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", changes.display()))
            }
        };
        for change in entries {
            let events = change?.path().join("events");
            let event_entries = match event_entries(&events) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", events.display()))
                }
            };
            for event in event_entries {
                let path = event?.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Ok(value) = serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?)
                else {
                    continue;
                };
                if value.get("event_type").and_then(serde_json::Value::as_str)
                    == Some("change-integrated")
                    && value
                        .get("authorization")
                        .and_then(serde_json::Value::as_object)
                        .is_some_and(authorization_has_no_verdict)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn refuse_read_only(&self) -> Result<()> {
        if self.read_only {
            bail!("this ledger handle was opened for reading and records nothing");
        }
        Ok(())
    }

    /// Under `require_declared_actor`, refuse to record an event whose author
    /// nobody claimed.
    ///
    /// The check lives at the append rather than at the command, because no
    /// list of writing commands stays accurate as commands are added, and what
    /// the policy is about is the permanence of the record.
    ///
    /// A bundle import is deliberately outside this. Its events are another
    /// repository's history being transferred, not this session's claim about
    /// who acted, and a ledger that cannot receive history is worse than one
    /// that receives an identity it would not have written itself.
    pub(super) fn refuse_undeclared_author(&self, event: &Event) -> Result<()> {
        let delegated = event
            .on_behalf_of
            .as_deref()
            .is_some_and(|subject| !subject.trim().is_empty());
        let declared =
            event.actor_source.is_some_and(ActorSource::declared) && !event.actor.trim().is_empty();
        if delegated || declared {
            return Ok(());
        }
        if !self.require_declared_actor {
            return Ok(());
        }
        bail!(
            "policy requires a declared actor (declared by {}): {:?} on event {} was not declared by anyone. Pass --actor or set ARC_ACTOR.",
            if self.require_declared_actor_sources.is_empty() {
                "source unavailable".to_string()
            } else {
                self.require_declared_actor_sources.join(", ")
            },
            event.actor,
            event.event_id
        )
    }
}

/// The fields of a `history-rewritten` event that record what the recording
/// repository found when it compared the commits.
pub const SIGNATURE_ONLY_FIELD: &str = "signature_only";

pub const ROLE_ADDITIONS_FIELD: &str = "role_additions";

pub const JUDGEMENT_FIELDS: [&str; 2] = [SIGNATURE_ONLY_FIELD, ROLE_ADDITIONS_FIELD];

/// Whether two copies of one repository event are the same fact.
///
/// The judgements of [`JUDGEMENT_FIELDS`] are the receiver's own: an import
/// replaces the sender's with ones made against the objects it holds, so the
/// copy it holds and the copy a bundle carries are one event when they agree
/// on everything else.
pub(super) fn same_repository_event(
    existing: &serde_json::Value,
    incoming: &serde_json::Value,
) -> bool {
    let bare = |value: &serde_json::Value| {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            for field in JUDGEMENT_FIELDS {
                object.remove(field);
            }
        }
        value
    };
    bare(existing) == bare(incoming)
}

#[cfg(test)]
pub(super) fn authorization_has_external_verdict(
    authorization: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    authorization
        .get("external_verdict")
        .is_some_and(|external| !external.is_null())
}

pub(super) fn authorization_has_no_verdict(
    authorization: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    authorization
        .get("verdict_event_id")
        .is_none_or(serde_json::Value::is_null)
}

/// Whether this build may read a store at all.
///
/// A store written by a newer arc may hold event types this build would skip
/// as unknown — and skipping a lifecycle event means reading a closed change
/// as open, then closing it a second way. Refusing is the only honest answer,
/// and it has to hold on every path that opens a store, not just the one that
/// creates it.
pub(super) fn payload_uses_final_round_max_lines(payload: &Payload) -> bool {
    match payload {
        Payload::ChangeOpened {
            final_round_max_lines,
            milestone_final_round_max_lines,
            review_rounds_unlimited,
            ..
        } => {
            final_round_max_lines.is_some()
                || milestone_final_round_max_lines.is_some()
                || *review_rounds_unlimited
        }
        Payload::BriefRecorded { plan_source, .. } => plan_source
            .as_ref()
            .is_some_and(|plan| plan.final_round_max_lines.is_some()),
        Payload::ReviewRoundsSet { .. } => true,
        _ => false,
    }
}

pub(super) fn has_budget_mode_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (key == "verdict" && value == "advisory-overrun")
                || (matches!(key.as_str(), "budget_mode" | "effective_mode")
                    && matches!(value.as_str(), Some("advisory" | "hard")))
                || (key == "budget_acceptance_basis" && value == "advisory-overrun")
                || has_budget_mode_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_budget_mode_semantics),
        _ => false,
    }
}

pub(super) fn has_final_round_max_lines_semantics(value: &serde_json::Value) -> bool {
    if value.get("event_type").and_then(serde_json::Value::as_str) == Some("review-rounds-set") {
        return true;
    }
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (matches!(
                key.as_str(),
                "final_round_max_lines" | "milestone_final_round_max_lines"
            ) && !value.is_null())
                || (key == "review_rounds_unlimited" && value == &serde_json::Value::Bool(true))
                || has_final_round_max_lines_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_final_round_max_lines_semantics),
        _ => false,
    }
}

pub(super) fn payload_uses_cross_repo_lands_with(payload: &Payload) -> bool {
    matches!(
        payload,
        Payload::CrossRepoLandsWithDeclared { .. } | Payload::CrossRepoLandsWithWithdrawn { .. }
    )
}

pub(super) fn has_cross_repo_lands_with_semantics(value: &serde_json::Value) -> bool {
    matches!(
        value.get("event_type").and_then(serde_json::Value::as_str),
        Some("cross-repo-lands-with-declared" | "cross-repo-lands-with-withdrawn")
    )
}

pub(super) fn payload_uses_review_rounds(payload: &Payload) -> bool {
    let has_tag = |tags: &[crate::model::FindingTag]| !tags.is_empty();
    let has_basis = |basis: &crate::model::AuthorizationBasis| {
        basis.reviewed_with_findings.is_some() || basis.replayed_approval.is_some()
    };
    match payload {
        Payload::ChangeOpened {
            review_rounds,
            milestone_review_rounds,
            ..
        } => review_rounds.is_some() || milestone_review_rounds.is_some(),
        Payload::BriefRecorded { plan_source, .. } => plan_source
            .as_ref()
            .is_some_and(|plan| plan.review_rounds.is_some()),
        Payload::PatchsetAdded {
            replayed_identical_from,
            ..
        } => replayed_identical_from.is_some(),
        Payload::FindingAdded { tags, .. } | Payload::AuditFindingAdded { tags, .. } => {
            has_tag(tags)
        }
        Payload::VerdictRecorded {
            findings,
            dispositions,
            ..
        }
        | Payload::AuditVerdictRecorded {
            findings,
            dispositions,
            ..
        } => {
            findings.iter().any(|finding| has_tag(&finding.tags))
                || dispositions.iter().any(|disposition| {
                    disposition.status == crate::model::DispositionStatus::Deferred
                })
        }
        Payload::DispositionRecorded { status, .. }
        | Payload::AuditDispositionRecorded { status, .. }
        | Payload::PostIntegrationDispositionRecorded { status, .. } => {
            *status == crate::model::DispositionStatus::Deferred
        }
        Payload::ChangeIntegrated { authorization, .. } => {
            authorization.as_ref().is_some_and(has_basis)
        }
        Payload::ChangeProvisionallyIntegrated { authorization, .. } => has_basis(authorization),
        Payload::LandingCompleted { members, .. } => members
            .iter()
            .any(|member| has_basis(&member.authorization)),
        _ => false,
    }
}

pub(super) fn has_review_round_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (matches!(
                key.as_str(),
                "review_rounds"
                    | "milestone_review_rounds"
                    | "replayed_identical_from"
                    | "reviewed_with_findings"
                    | "replayed_approval"
                    | "deferral"
            ) && !value.is_null())
                || (key == "status" && value == "deferred")
                || (key == "missing" && value == "findings-deferred")
                || (key == "tags"
                    && value
                        .as_array()
                        .is_some_and(|tags| tags.iter().any(|tag| tag == "data-safety")))
                || has_review_round_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_review_round_semantics),
        _ => false,
    }
}

pub(super) fn has_work_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            (key == "work_copied"
                && value == true
                && map.get("work_identity").is_some_and(|v| !v.is_null()))
                || (key == "work_reference" && !value.is_null())
                || (key == "verdict" && value == "excused")
                || has_work_semantics(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(has_work_semantics),
        _ => false,
    }
}

/// A suspension event, or a receipt whose recorded verdict rests on one.
pub(super) fn has_suspension_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            matches!(
                map.get("event_type").and_then(|value| value.as_str()),
                Some("gate-budgets-suspended" | "gate-budgets-resumed")
            ) || map.iter().any(|(key, value)| {
                (key == "verdict" && value == "suspended") || has_suspension_semantics(value)
            })
        }
        serde_json::Value::Array(values) => values.iter().any(has_suspension_semantics),
        _ => false,
    }
}

pub(super) fn has_concurrent_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            (map.get("event_type").and_then(|value| value.as_str())
                == Some("verification-run-started")
                && map.get("mode").and_then(|value| value.as_str()) == Some("declared"))
                || map.iter().any(|(key, value)| {
                    (matches!(key.as_str(), "concurrent_batch" | "concurrent_acceptance")
                        && !value.is_null())
                        || (key == "concurrent" && value == true)
                        || has_concurrent_semantics(value)
                })
        }
        serde_json::Value::Array(values) => values.iter().any(has_concurrent_semantics),
        _ => false,
    }
}

pub(super) fn has_base_pass_semantics(value: &serde_json::Value) -> bool {
    matches!(
        value["event_type"].as_str(),
        Some("gate-baseline-recorded" | "verification-base-reused")
    )
}

pub(super) fn has_budget_semantics(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.get("event_type").and_then(|v| v.as_str()) == Some("gate-budget-raised")
                || map.iter().any(|(key, value)| {
                    matches!(
                        key.as_str(),
                        "budget_at_run"
                            | "budget_rules"
                            | "budget_ms"
                            | "budget_accepted"
                            | "budget_raise_ids"
                    ) && !value.is_null()
                        || has_budget_semantics(value)
                })
        }
        serde_json::Value::Array(values) => values.iter().any(has_budget_semantics),
        _ => false,
    }
}

pub(super) fn ensure_readable_format(schema_version: u32, path: &Path) -> Result<()> {
    ensure_readable_format_at(schema_version, crate::model::STORE_FORMAT)
        .with_context(|| format!("{} was written by a newer arc", path.display()))
}

/// Whether a build that understands store format `understood` may read a
/// store stamped `schema_version`.
pub(super) fn ensure_readable_format_at(schema_version: u32, understood: u32) -> Result<()> {
    if schema_version > understood {
        bail!(
            "store format {schema_version}, this build understands {understood}; upgrade arc \
             rather than reading it with this build"
        );
    }
    Ok(())
}
