use super::*;

#[derive(Serialize, Deserialize)]
struct CachedBudgetRaise {
    record: crate::gate_raise::Record,
    approved_head: String,
}

#[derive(Serialize, Deserialize)]
struct CachedPatchset {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    budget_raise_ids: Vec<String>,
    id: String,
    actor: String,
    model: Option<String>,
    harness: Option<String>,
    session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    actor_source: Option<ActorSource>,
    on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inherited_authors: Vec<DebtIdentity>,
    base: String,
    head: String,
    approved_head: String,
    merge_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replayed_identical_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay_origin: Option<(String, String)>,
    #[serde(default)]
    mechanical_rebase: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brief_ref: Option<BriefRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brief_version: Option<usize>,
    author: Option<GitIdentity>,
    committer: Option<GitIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    contributors: Vec<String>,
    claim_id: Option<String>,
    claim_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    journal_refs: Vec<JournalArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<ExternalThreadRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate: Option<PatchsetCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    footprint: Option<PatchsetFootprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provenance_mismatch: Option<bool>,
    created_at: DateTime<Utc>,
}

impl CachedPatchset {
    fn from_ref(p: &Patchset) -> Self {
        let Patchset {
            budget_raise_ids,
            id,
            actor,
            model,
            harness,
            session,
            session_link,
            actor_source,
            on_behalf_of,
            inherited_authors,
            base,
            head,
            approved_head,
            merge_base,
            replayed_identical_from,
            replay_origin,
            mechanical_rebase,
            brief_ref,
            brief_version,
            author,
            committer,
            contributors,
            claim_id,
            claim_actor,
            journal_refs,
            thread,
            candidate,
            footprint,
            provenance_mismatch,
            created_at,
        } = p;
        Self {
            budget_raise_ids: budget_raise_ids.clone(),
            id: id.clone(),
            actor: actor.clone(),
            model: model.clone(),
            harness: harness.clone(),
            session: session.clone(),
            session_link: session_link.clone(),
            actor_source: *actor_source,
            on_behalf_of: on_behalf_of.clone(),
            inherited_authors: inherited_authors.clone(),
            base: base.clone(),
            head: head.clone(),
            approved_head: approved_head.clone(),
            merge_base: merge_base.clone(),
            replayed_identical_from: replayed_identical_from.clone(),
            replay_origin: replay_origin.clone(),
            mechanical_rebase: *mechanical_rebase,
            brief_ref: brief_ref.clone(),
            brief_version: *brief_version,
            author: author.clone(),
            committer: committer.clone(),
            contributors: contributors.clone(),
            claim_id: claim_id.clone(),
            claim_actor: claim_actor.clone(),
            journal_refs: journal_refs.clone(),
            thread: thread.clone(),
            candidate: candidate.clone(),
            footprint: footprint.clone(),
            provenance_mismatch: *provenance_mismatch,
            created_at: *created_at,
        }
    }

    fn into_value(self) -> Patchset {
        Patchset {
            budget_raise_ids: self.budget_raise_ids,
            id: self.id,
            actor: self.actor,
            model: self.model,
            harness: self.harness,
            session: self.session,
            session_link: self.session_link,
            actor_source: self.actor_source,
            on_behalf_of: self.on_behalf_of,
            inherited_authors: self.inherited_authors,
            base: self.base,
            head: self.head,
            approved_head: self.approved_head,
            merge_base: self.merge_base,
            replayed_identical_from: self.replayed_identical_from,
            replay_origin: self.replay_origin,
            mechanical_rebase: self.mechanical_rebase,
            brief_ref: self.brief_ref,
            brief_version: self.brief_version,
            author: self.author,
            committer: self.committer,
            contributors: self.contributors,
            claim_id: self.claim_id,
            claim_actor: self.claim_actor,
            journal_refs: self.journal_refs,
            thread: self.thread,
            candidate: self.candidate,
            footprint: self.footprint,
            provenance_mismatch: self.provenance_mismatch,
            created_at: self.created_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedBrief {
    origin: String,
    event_id: String,
    ts: DateTime<Utc>,
    actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_link: Option<String>,
    title: Option<String>,
    body: String,
    caused_by: Vec<BriefCause>,
    base_revision: Option<String>,
    acceptance_probes: Vec<AcceptanceProbe>,
    plan_ref: Option<String>,
    plan_slice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_source: Option<PlanSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    must_read: Vec<ReadRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scaffold: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_sections: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    siblings_mode: Option<SiblingsMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    siblings: Vec<SiblingEntry>,
}

impl CachedBrief {
    fn from_ref_header(b: &Brief) -> Self {
        Self {
            origin: String::new(),
            event_id: b.event_id.clone(),
            ts: b.ts,
            actor: String::new(),
            on_behalf_of: None,
            harness: None,
            model: None,
            session: None,
            session_link: None,
            title: None,
            body: String::new(),
            caused_by: Vec::new(),
            base_revision: None,
            acceptance_probes: Vec::new(),
            plan_ref: b.plan_ref.clone(),
            plan_slice: b.plan_slice.clone(),
            plan_source: b.plan_source.clone(),
            must_read: Vec::new(),
            scaffold: None,
            required_sections: Vec::new(),
            siblings_mode: None,
            siblings: Vec::new(),
        }
    }

    fn from_ref(b: &Brief) -> Self {
        let Brief {
            origin,
            event_id,
            ts,
            actor,
            on_behalf_of,
            harness,
            model,
            session,
            session_link,
            title,
            body,
            caused_by,
            base_revision,
            acceptance_probes,
            plan_ref,
            plan_slice,
            plan_source,
            must_read,
            scaffold,
            required_sections,
            siblings_mode,
            siblings,
        } = b;
        Self {
            origin: origin.clone(),
            event_id: event_id.clone(),
            ts: *ts,
            actor: actor.clone(),
            on_behalf_of: on_behalf_of.clone(),
            harness: harness.clone(),
            model: model.clone(),
            session: session.clone(),
            session_link: session_link.clone(),
            title: title.clone(),
            body: body.clone(),
            caused_by: caused_by.clone(),
            base_revision: base_revision.clone(),
            acceptance_probes: acceptance_probes.clone(),
            plan_ref: plan_ref.clone(),
            plan_slice: plan_slice.clone(),
            plan_source: plan_source.clone(),
            must_read: must_read.clone(),
            scaffold: scaffold.clone(),
            required_sections: required_sections.clone(),
            siblings_mode: *siblings_mode,
            siblings: siblings.clone(),
        }
    }

    fn into_value(self) -> Brief {
        Brief {
            origin: self.origin,
            event_id: self.event_id,
            ts: self.ts,
            actor: self.actor,
            on_behalf_of: self.on_behalf_of,
            harness: self.harness,
            model: self.model,
            session: self.session,
            session_link: self.session_link,
            title: self.title,
            body: self.body,
            caused_by: self.caused_by,
            base_revision: self.base_revision,
            acceptance_probes: self.acceptance_probes,
            plan_ref: self.plan_ref,
            plan_slice: self.plan_slice,
            plan_source: self.plan_source,
            must_read: self.must_read,
            scaffold: self.scaffold,
            required_sections: self.required_sections,
            siblings_mode: self.siblings_mode,
            siblings: self.siblings,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedVerdictEntry {
    entry: VerdictEntry,
    #[serde(default)]
    schema_version: u32,
}

impl CachedVerdictEntry {
    fn from_ref(entry: &VerdictEntry) -> Self {
        Self {
            entry: entry.clone(),
            schema_version: entry.schema_version,
        }
    }

    fn into_value(mut self) -> VerdictEntry {
        self.entry.schema_version = self.schema_version;
        self.entry
    }
}

#[derive(Serialize, Deserialize)]
struct CachedExternalVerdictEntry {
    origin_replica_id: String,
    source: String,
    event_id: String,
    revision: String,
    verdict: ExternalVerdict,
    decided_by: String,
    reference: String,
    findings: Vec<ExternalFinding>,
    recorded_by: String,
    created_at: DateTime<Utc>,
}

impl CachedExternalVerdictEntry {
    fn from_ref(e: &ExternalVerdictEntry) -> Option<Self> {
        let ExternalVerdictEntry {
            origin_replica_id,
            source,
            event_id,
            revision,
            verdict,
            decided_by,
            reference,
            findings,
            recorded_by,
            created_at,
        } = e;
        if *source != "external" {
            return None;
        }
        Some(Self {
            origin_replica_id: origin_replica_id.clone(),
            source: (*source).to_string(),
            event_id: event_id.clone(),
            revision: revision.clone(),
            verdict: *verdict,
            decided_by: decided_by.clone(),
            reference: reference.clone(),
            findings: findings.clone(),
            recorded_by: recorded_by.clone(),
            created_at: *created_at,
        })
    }

    fn into_value(self) -> Option<ExternalVerdictEntry> {
        let source: &'static str = match self.source.as_str() {
            "external" => "external",
            _ => return None,
        };
        Some(ExternalVerdictEntry {
            origin_replica_id: self.origin_replica_id,
            source,
            event_id: self.event_id,
            revision: self.revision,
            verdict: self.verdict,
            decided_by: self.decided_by,
            reference: self.reference,
            findings: self.findings,
            recorded_by: self.recorded_by,
            created_at: self.created_at,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct CachedDebt {
    origin_replica_id: String,
    event_id: String,
    reason: String,
    patchset_id: Option<String>,
    actor: String,
    on_behalf_of: Option<String>,
    model: Option<String>,
    harness: Option<String>,
    session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_link: Option<String>,
    declared_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    missing: Option<DebtMissing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coverage: Option<Vec<DebtCoverage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    production: Option<DebtProduction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ineligible_record: Option<IneligibleRead>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ineligible_reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ineligible_reviewer_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replayed: Option<ReplayedRead>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed_with_findings: Option<ReviewedWithFindings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extent: Option<crate::extent::Extent>,
}

impl CachedDebt {
    fn from_ref(d: &Debt) -> Self {
        let Debt {
            origin_replica_id,
            event_id,
            reason,
            patchset_id,
            actor,
            on_behalf_of,
            model,
            harness,
            session,
            session_link,
            declared_at,
            missing,
            coverage,
            production,
            ineligible,
            replayed,
            reviewed_with_findings,
            extent,
            // Derived by `ChangeState::settle_debt()` on restore.
            findings_reads: _,
            partial_coverage: _,
            discharged_by: _,
            discharged_by_event_id: _,
            discharge_extent: _,
            standing: _,
            importance: _,
        } = d;
        Self {
            origin_replica_id: origin_replica_id.clone(),
            event_id: event_id.clone(),
            reason: reason.clone(),
            patchset_id: patchset_id.clone(),
            actor: actor.clone(),
            on_behalf_of: on_behalf_of.clone(),
            model: model.clone(),
            harness: harness.clone(),
            session: session.clone(),
            session_link: session_link.clone(),
            declared_at: *declared_at,
            missing: *missing,
            coverage: coverage.clone(),
            production: production.clone(),
            ineligible_record: ineligible.as_ref().map(|r| r.record.clone()),
            ineligible_reviewer: ineligible.as_ref().and_then(|r| r.reviewer.clone()),
            ineligible_reviewer_model: ineligible.as_ref().and_then(|r| r.reviewer_model.clone()),
            replayed: replayed.clone(),
            reviewed_with_findings: reviewed_with_findings.clone(),
            extent: extent.clone(),
        }
    }

    fn into_value(self) -> Debt {
        Debt {
            origin_replica_id: self.origin_replica_id,
            event_id: self.event_id,
            reason: self.reason,
            patchset_id: self.patchset_id,
            actor: self.actor,
            on_behalf_of: self.on_behalf_of,
            model: self.model,
            harness: self.harness,
            session: self.session,
            session_link: self.session_link,
            declared_at: self.declared_at,
            missing: self.missing,
            coverage: self.coverage,
            production: self.production,
            ineligible: self.ineligible_record.map(|record| DebtRead {
                record,
                reviewer: self.ineligible_reviewer,
                reviewer_model: self.ineligible_reviewer_model,
                later_reads: Vec::new(),
            }),
            replayed: self.replayed,
            reviewed_with_findings: self.reviewed_with_findings,
            extent: self.extent,
            findings_reads: Vec::new(),
            partial_coverage: Vec::new(),
            discharged_by: None,
            discharged_by_event_id: None,
            discharge_extent: None,
            standing: DebtStanding::Declared,
            importance: DebtImportanceView::default(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedSetAsideReference {
    event_id: String,
    reference: String,
    revision: String,
    follows: String,
}

impl CachedSetAsideReference {
    fn from_ref(r: &SetAsideReference) -> Option<Self> {
        let SetAsideReference {
            event_id,
            reference,
            revision,
            follows,
        } = r;
        if !matches!(
            *reference,
            "post-integration-verification" | "falsification"
        ) {
            return None;
        }
        Some(Self {
            event_id: event_id.clone(),
            reference: (*reference).to_string(),
            revision: revision.clone(),
            follows: follows.clone(),
        })
    }

    fn into_value(self) -> Option<SetAsideReference> {
        let reference: &'static str = match self.reference.as_str() {
            "post-integration-verification" => "post-integration-verification",
            "falsification" => "falsification",
            _ => return None,
        };
        Some(SetAsideReference {
            event_id: self.event_id,
            reference,
            revision: self.revision,
            follows: self.follows,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct CachedVerificationEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declaration: Option<String>,
    event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta: Option<DeltaSelection>,
    run_id: Option<String>,
    probe: Option<ProbeEvidenceRef>,
    gate: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_seconds: Option<u64>,
    revision: String,
    recorded_revision: String,
    approved_revision: String,
    result: VerifyResult,
    attested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    timing: crate::verification_timing::VerificationTiming,
    output_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_artifact: Option<crate::verification_output::OutputArtifact>,
    timed_out: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    hostname: String,
    runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bypass: Option<BypassEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tested_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_dirty: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_dirty_tracked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_dirty_untracked: Option<bool>,
    #[serde(default)]
    tree_moved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    against_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recorded_against_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recorded_target_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    falsification: Option<Falsification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    falsification_inferred: Option<InferredFalsification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment: Option<EnvironmentEvidence>,
    created_at: DateTime<Utc>,
}

impl CachedVerificationEntry {
    fn from_ref(v: &VerificationEntry) -> Option<Self> {
        let VerificationEntry {
            base_pass,
            declaration,
            event_id,
            delta,
            run_id,
            probe,
            gate,
            command,
            timeout_seconds,
            revision,
            recorded_revision,
            approved_revision,
            result,
            attested,
            duration_ms,
            timing,
            output_tail,
            output_artifact,
            timed_out,
            hostname,
            runner,
            bypass,
            tested_tree,
            worktree_dirty,
            worktree_dirty_tracked,
            worktree_dirty_untracked,
            tree_moved,
            tree,
            against_target,
            recorded_against_target,
            target_revision,
            recorded_target_revision,
            falsification,
            falsification_inferred,
            environment,
            created_at,
        } = v;
        if base_pass.is_some() {
            return None;
        }
        Some(Self {
            declaration: declaration.clone(),
            event_id: event_id.clone(),
            delta: delta.clone(),
            run_id: run_id.clone(),
            probe: probe.clone(),
            gate: gate.clone(),
            command: command.clone(),
            timeout_seconds: *timeout_seconds,
            revision: revision.clone(),
            recorded_revision: recorded_revision.clone(),
            approved_revision: approved_revision.clone(),
            result: *result,
            attested: *attested,
            duration_ms: *duration_ms,
            timing: timing.clone(),
            output_tail: output_tail.clone(),
            output_artifact: output_artifact.clone(),
            timed_out: *timed_out,
            hostname: hostname.clone(),
            runner: runner.clone(),
            bypass: bypass.clone(),
            tested_tree: tested_tree.clone(),
            worktree_dirty: *worktree_dirty,
            worktree_dirty_tracked: *worktree_dirty_tracked,
            worktree_dirty_untracked: *worktree_dirty_untracked,
            tree_moved: *tree_moved,
            tree: tree.clone(),
            against_target: against_target.clone(),
            recorded_against_target: recorded_against_target.clone(),
            target_revision: target_revision.clone(),
            recorded_target_revision: recorded_target_revision.clone(),
            falsification: falsification.clone(),
            falsification_inferred: falsification_inferred.clone(),
            environment: environment.clone(),
            created_at: *created_at,
        })
    }

    fn into_value(self) -> VerificationEntry {
        VerificationEntry {
            base_pass: None,
            declaration: self.declaration,
            event_id: self.event_id,
            delta: self.delta,
            run_id: self.run_id,
            probe: self.probe,
            gate: self.gate,
            command: self.command,
            timeout_seconds: self.timeout_seconds,
            revision: self.revision,
            recorded_revision: self.recorded_revision,
            approved_revision: self.approved_revision,
            result: self.result,
            attested: self.attested,
            duration_ms: self.duration_ms,
            timing: self.timing,
            output_tail: self.output_tail,
            output_artifact: self.output_artifact,
            timed_out: self.timed_out,
            hostname: self.hostname,
            runner: self.runner,
            bypass: self.bypass,
            tested_tree: self.tested_tree,
            worktree_dirty: self.worktree_dirty,
            worktree_dirty_tracked: self.worktree_dirty_tracked,
            worktree_dirty_untracked: self.worktree_dirty_untracked,
            tree_moved: self.tree_moved,
            tree: self.tree,
            against_target: self.against_target,
            recorded_against_target: self.recorded_against_target,
            target_revision: self.target_revision,
            recorded_target_revision: self.recorded_target_revision,
            falsification: self.falsification,
            falsification_inferred: self.falsification_inferred,
            environment: self.environment,
            created_at: self.created_at,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct CachedClosureState {
    origin_replica_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shape: Option<IntegrationShape>,
    outcome: Closure,
    integrated_commit: Option<String>,
    superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    integration: Option<IntegrationKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_patchset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorization: Option<AuthorizationBasis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    integrator: Option<DebtIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    range_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    landing: Option<ClosureLanding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage_timings: Option<crate::verification_timing::LandingStageTimings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    correspondence: Vec<CorrespondedCommit>,
    event_id: String,
    created_at: DateTime<Utc>,
}

impl CachedClosureState {
    pub(crate) fn from_ref_without_authorization(c: &ClosureState) -> Self {
        let mut copy = Self::from_ref(c);
        copy.authorization = None;
        copy
    }

    pub(crate) fn from_ref_with_danger_only(c: &ClosureState) -> Self {
        let mut copy = Self::from_ref(c);
        copy.authorization = c.authorization.as_ref().and_then(|auth| {
            auth.danger.clone().map(|danger| AuthorizationBasis {
                reviewed_with_findings: None,
                replayed_approval: None,
                budget_rules: None,
                selected_verdict_provenance: None,
                verdict_event_id: None,
                external_verdict: None,
                gate_evidence: BTreeMap::new(),
                gate_budget_authorizations: BTreeMap::new(),
                prerequisites: Vec::new(),
                provisional_prerequisites: Vec::new(),
                blocking_findings: Vec::new(),
                holds: Vec::new(),
                gates: BTreeMap::new(),
                policy: NormalizedPolicy {
                    replica: crate::import_authorization::ReplicaPolicy::default(),
                    forbid_self_approval: false,
                    require_declared_actor: false,
                    provenance_git_identity: String::new(),
                    declared_by: BTreeMap::new(),
                },
                danger: Some(danger),
                audit_debt_event_id: None,
                verdict_provisional: None,
            })
        });
        copy
    }

    pub(crate) fn from_ref(c: &ClosureState) -> Self {
        let ClosureState {
            origin_replica_id,
            shape,
            outcome,
            integrated_commit,
            superseded_by,
            integration,
            source_patchset_id,
            source_head,
            target_branch,
            target_before,
            authorization,
            external_reference,
            integrator,
            range_base,
            landing,
            stage_timings,
            correspondence,
            event_id,
            created_at,
        } = c;
        Self {
            origin_replica_id: origin_replica_id.clone(),
            shape: *shape,
            outcome: *outcome,
            integrated_commit: integrated_commit.clone(),
            superseded_by: superseded_by.clone(),
            integration: *integration,
            source_patchset_id: source_patchset_id.clone(),
            source_head: source_head.clone(),
            target_branch: target_branch.clone(),
            target_before: target_before.clone(),
            authorization: authorization.clone(),
            external_reference: external_reference.clone(),
            integrator: integrator.clone(),
            range_base: range_base.clone(),
            landing: landing.clone(),
            stage_timings: stage_timings.clone(),
            correspondence: correspondence.clone(),
            event_id: event_id.clone(),
            created_at: *created_at,
        }
    }

    pub(crate) fn into_value(self) -> ClosureState {
        ClosureState {
            origin_replica_id: self.origin_replica_id,
            shape: self.shape,
            outcome: self.outcome,
            integrated_commit: self.integrated_commit,
            superseded_by: self.superseded_by,
            integration: self.integration,
            source_patchset_id: self.source_patchset_id,
            source_head: self.source_head,
            target_branch: self.target_branch,
            target_before: self.target_before,
            authorization: self.authorization,
            external_reference: self.external_reference,
            integrator: self.integrator,
            range_base: self.range_base,
            landing: self.landing,
            stage_timings: self.stage_timings,
            correspondence: self.correspondence,
            event_id: self.event_id,
            created_at: self.created_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedReviewRoundsOverride {
    actor: String,
    event_id: String,
    origin_replica_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rounds: Option<std::num::NonZeroU32>,
    #[serde(default)]
    unlimited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl CachedReviewRoundsOverride {
    fn from_ref(r: &ReviewRoundsOverride) -> Self {
        let ReviewRoundsOverride {
            actor,
            event_id,
            origin_replica_id,
            rounds,
            unlimited,
            reason,
        } = r;
        Self {
            actor: actor.clone(),
            event_id: event_id.clone(),
            origin_replica_id: origin_replica_id.clone(),
            rounds: *rounds,
            unlimited: *unlimited,
            reason: reason.clone(),
        }
    }

    fn into_value(self) -> ReviewRoundsOverride {
        ReviewRoundsOverride {
            actor: self.actor,
            event_id: self.event_id,
            origin_replica_id: self.origin_replica_id,
            rounds: self.rounds,
            unlimited: self.unlimited,
            reason: self.reason,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedRoleAssertionMeta {
    role: String,
    value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_patchset: Option<usize>,
}

/// Serialized cache payload for a closed `ChangeState`.
#[derive(Serialize, Deserialize)]
pub(crate) struct CachedChangeState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    budget_raises: Vec<CachedBudgetRaise>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    direct_executions: BTreeMap<String, Option<i32>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    provisional_signature_successors: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    recovered_falsification_revisions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    provisional_integrations: Vec<Event>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    provisional_resolutions: Vec<Event>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    model_attributions: BTreeMap<String, ModelAttribution>,
    change_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    contribution_roles: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    contribution_role_meta: Vec<CachedRoleAssertionMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    role_corrections: Vec<RoleCorrectionEntry>,
    slug: String,
    title: String,
    profile: String,
    #[serde(default)]
    iterating: bool,
    target_branch: String,
    branch: String,
    base: String,
    worktree: Option<String>,
    #[serde(default)]
    worktree_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_owner_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch_created: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot: Option<SlotRecord>,
    opened_by: String,
    opened_on_behalf_of: Option<String>,
    opened_harness: Option<String>,
    opened_model: Option<String>,
    opened_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_session_link: Option<String>,
    journal_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_ref_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from_fork: Option<ForkProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inherited_brief_scaffold: Option<String>,
    review_round_origin: (String, String),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_rounds: Option<std::num::NonZeroU32>,
    #[serde(default)]
    review_rounds_unlimited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_rounds_override: Option<CachedReviewRoundsOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    milestone_review_rounds: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    final_round_max_lines: Option<std::num::NonZeroU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    milestone_final_round_max_lines: Option<std::num::NonZeroU64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inherited_must_read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    assigned_to: Option<String>,
    priority: i32,
    opened_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    patchsets: Vec<CachedPatchset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    briefs: Vec<CachedBrief>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changelog: Option<ChangelogEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    messages: Vec<MessageEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    comments: Vec<CommentEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    findings: BTreeMap<String, FindingState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verdicts: Vec<CachedVerdictEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    external_verdicts: Vec<CachedExternalVerdictEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ready_to_send: Option<ReadyToSendEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    audit_verdicts: Vec<AuditVerdictEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    audit_findings: BTreeMap<String, FindingState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    debt: Option<CachedDebt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    superseded_debt: Option<CachedDebt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    debt_importance_history: Vec<DebtImportanceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dirty_tree_waiver: Option<DirtyTreeWaiver>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    kept: Vec<KeptContext>,
    #[serde(default)]
    dangerous: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_on_stages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verifications: Vec<CachedVerificationEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    post_integration_verifications: Vec<PostIntegrationVerificationEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    set_aside: Vec<CachedSetAsideReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verification_runs: Vec<VerificationRunEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim: Option<ClaimState>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    retired_claim_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    holds: BTreeMap<String, HoldState>,
    closure: CachedClosureState,
}

impl CachedChangeState {
    /// Encode a closed `ChangeState` when every field can be restored
    /// losslessly. Returns `None` for open changes or changes carrying
    /// external-context projections (`review_context`, `forge`,
    /// `round_trip` disclosures/origins, `guard_decisions`,
    /// `correction_reports`, or `base_pass` accounting).
    pub(crate) fn from_state(state: &ChangeState) -> Option<Self> {
        let ChangeState {
            budget_raises,
            budget_suspensions: _,
            direct_executions,
            review_context,
            privilege_scope: _,
            review_clearance: _,
            schema: _,
            provisional_signature_successors,
            recovered_falsification_revisions,
            provisional_integrations,
            provisional_resolutions,
            model_attributions,
            change_id,
            contribution_roles,
            contribution_role_meta,
            role_corrections,
            slug,
            title,
            profile,
            iterating,
            target_branch,
            branch,
            base,
            worktree,
            worktree_created,
            worktree_owner_token,
            branch_created,
            checkout_host,
            slot,
            opened_by,
            opened_on_behalf_of,
            opened_harness,
            opened_model,
            opened_session,
            opened_session_link,
            journal_ref,
            journal_ref_digest,
            from_fork,
            inherited_brief_scaffold,
            review_round_origin,
            review_rounds,
            review_rounds_unlimited,
            review_rounds_override,
            guard_decisions,
            correction_reports,
            milestone_review_rounds,
            final_round_max_lines,
            milestone_final_round_max_lines,
            inherited_must_read,
            blocked_by,
            tags,
            assigned_to,
            priority,
            opened_at,
            patchsets,
            briefs,
            changelog,
            messages,
            comments,
            findings,
            verdicts,
            external_verdicts,
            ready_to_send,
            audit_verdicts,
            audit_findings,
            debt,
            superseded_debt,
            debt_importance_history,
            dirty_tree_waiver,
            kept,
            dangerous,
            blocked_on_stages,
            lands_with: _,
            cross_repo_lands_with: _,
            pending_landing: _,
            verifications,
            post_integration_verifications,
            set_aside,
            verification_runs,
            claim,
            retired_claim_ids,
            holds,
            closure,
            forge,
            round_trip,
            rewrites: _,
        } = state;
        let closure = closure.as_ref()?;
        if review_context.is_some()
            || !guard_decisions.is_empty()
            || !correction_reports.is_empty()
            || *forge != crate::forge::ForgeState::default()
            || !round_trip.disclosures.is_empty()
            || !round_trip.origins.is_empty()
        {
            return None;
        }
        let verifications = verifications
            .iter()
            .map(CachedVerificationEntry::from_ref)
            .collect::<Option<Vec<_>>>()?;
        let external_verdicts = external_verdicts
            .iter()
            .map(CachedExternalVerdictEntry::from_ref)
            .collect::<Option<Vec<_>>>()?;
        let set_aside = set_aside
            .iter()
            .map(CachedSetAsideReference::from_ref)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            budget_raises: budget_raises
                .iter()
                .map(|record| CachedBudgetRaise {
                    record: record.clone(),
                    approved_head: record.approved_head.clone(),
                })
                .collect(),
            direct_executions: direct_executions.clone(),
            provisional_signature_successors: provisional_signature_successors.clone(),
            recovered_falsification_revisions: recovered_falsification_revisions.clone(),
            provisional_integrations: provisional_integrations.clone(),
            provisional_resolutions: provisional_resolutions.clone(),
            model_attributions: model_attributions.clone(),
            change_id: change_id.clone(),
            contribution_roles: contribution_roles.clone(),
            contribution_role_meta: contribution_role_meta
                .iter()
                .map(|((role, value), meta)| CachedRoleAssertionMeta {
                    role: role.clone(),
                    value: value.clone(),
                    after_patchset: meta.after_patchset,
                })
                .collect(),
            role_corrections: role_corrections.clone(),
            slug: slug.clone(),
            title: title.clone(),
            profile: profile.clone(),
            iterating: *iterating,
            target_branch: target_branch.clone(),
            branch: branch.clone(),
            base: base.clone(),
            worktree: worktree.clone(),
            worktree_created: *worktree_created,
            worktree_owner_token: worktree_owner_token.clone(),
            branch_created: *branch_created,
            checkout_host: checkout_host.clone(),
            slot: slot.clone(),
            opened_by: opened_by.clone(),
            opened_on_behalf_of: opened_on_behalf_of.clone(),
            opened_harness: opened_harness.clone(),
            opened_model: opened_model.clone(),
            opened_session: opened_session.clone(),
            opened_session_link: opened_session_link.clone(),
            journal_ref: journal_ref.clone(),
            journal_ref_digest: journal_ref_digest.clone(),
            from_fork: from_fork.clone(),
            inherited_brief_scaffold: inherited_brief_scaffold.clone(),
            review_round_origin: review_round_origin.clone(),
            review_rounds: *review_rounds,
            review_rounds_unlimited: *review_rounds_unlimited,
            review_rounds_override: review_rounds_override
                .as_ref()
                .map(CachedReviewRoundsOverride::from_ref),
            milestone_review_rounds: *milestone_review_rounds,
            final_round_max_lines: *final_round_max_lines,
            milestone_final_round_max_lines: *milestone_final_round_max_lines,
            inherited_must_read: inherited_must_read.clone(),
            blocked_by: blocked_by.clone(),
            tags: tags.clone(),
            assigned_to: assigned_to.clone(),
            priority: *priority,
            opened_at: *opened_at,
            patchsets: patchsets.iter().map(CachedPatchset::from_ref).collect(),
            briefs: briefs.iter().map(CachedBrief::from_ref).collect(),
            changelog: changelog.clone(),
            messages: messages.clone(),
            comments: comments.clone(),
            findings: findings.clone(),
            verdicts: verdicts.iter().map(CachedVerdictEntry::from_ref).collect(),
            external_verdicts,
            ready_to_send: ready_to_send.clone(),
            audit_verdicts: audit_verdicts.clone(),
            audit_findings: audit_findings.clone(),
            debt: debt.as_ref().map(CachedDebt::from_ref),
            superseded_debt: superseded_debt.as_deref().map(CachedDebt::from_ref),
            debt_importance_history: debt_importance_history.clone(),
            dirty_tree_waiver: dirty_tree_waiver.clone(),
            kept: kept.clone(),
            dangerous: *dangerous,
            blocked_on_stages: blocked_on_stages.clone(),
            verifications,
            post_integration_verifications: post_integration_verifications.clone(),
            set_aside,
            verification_runs: verification_runs.clone(),
            claim: claim.clone(),
            retired_claim_ids: retired_claim_ids.clone(),
            holds: holds.clone(),
            closure: CachedClosureState::from_ref(closure),
        })
    }

    /// Reconstruct the `ChangeState`. Caller must re-attach runtime fields
    /// (`review_clearance`, `budget_suspensions`, `privilege_scope`,
    /// `rewrites`, `lands_with`, `cross_repo_lands_with`,
    /// `pending_landing`), call `settle_debt()`, and join `round_trip` if
    /// candidate events target this change.
    pub(crate) fn into_state(self) -> Option<ChangeState> {
        let external_verdicts = self
            .external_verdicts
            .into_iter()
            .map(CachedExternalVerdictEntry::into_value)
            .collect::<Option<Vec<_>>>()?;
        let set_aside = self
            .set_aside
            .into_iter()
            .map(CachedSetAsideReference::into_value)
            .collect::<Option<Vec<_>>>()?;
        let closure = self.closure.into_value();
        let round_trip = crate::forge_round_trip::RoundTrip {
            local_integration_revision: closure.integrated_commit.clone(),
            accepting_patchset: closure.source_patchset_id.clone(),
            ..Default::default()
        };
        Some(ChangeState {
            budget_raises: self
                .budget_raises
                .into_iter()
                .map(|mut item| {
                    item.record.approved_head = item.approved_head;
                    item.record
                })
                .collect(),
            budget_suspensions: Vec::new(),
            direct_executions: self.direct_executions,
            review_context: None,
            privilege_scope: None,
            review_clearance: crate::policy::ReviewClearance::default(),
            schema: CHANGE_STATE_SCHEMA,
            provisional_signature_successors: self.provisional_signature_successors,
            recovered_falsification_revisions: self.recovered_falsification_revisions,
            provisional_integrations: self.provisional_integrations,
            provisional_resolutions: self.provisional_resolutions,
            model_attributions: self.model_attributions,
            change_id: self.change_id,
            contribution_roles: self.contribution_roles,
            contribution_role_meta: self
                .contribution_role_meta
                .into_iter()
                .map(|entry| {
                    (
                        (entry.role, entry.value),
                        RoleAssertionMeta {
                            after_patchset: entry.after_patchset,
                        },
                    )
                })
                .collect(),
            role_corrections: self.role_corrections,
            slug: self.slug,
            title: self.title,
            profile: self.profile,
            iterating: self.iterating,
            target_branch: self.target_branch,
            branch: self.branch,
            base: self.base,
            worktree: self.worktree,
            worktree_created: self.worktree_created,
            worktree_owner_token: self.worktree_owner_token,
            branch_created: self.branch_created,
            checkout_host: self.checkout_host,
            slot: self.slot,
            opened_by: self.opened_by,
            opened_on_behalf_of: self.opened_on_behalf_of,
            opened_harness: self.opened_harness,
            opened_model: self.opened_model,
            opened_session: self.opened_session,
            opened_session_link: self.opened_session_link,
            journal_ref: self.journal_ref,
            journal_ref_digest: self.journal_ref_digest,
            from_fork: self.from_fork,
            inherited_brief_scaffold: self.inherited_brief_scaffold,
            review_round_origin: self.review_round_origin,
            review_rounds: self.review_rounds,
            review_rounds_unlimited: self.review_rounds_unlimited,
            review_rounds_override: self
                .review_rounds_override
                .map(CachedReviewRoundsOverride::into_value),
            guard_decisions: Vec::new(),
            correction_reports: Vec::new(),
            milestone_review_rounds: self.milestone_review_rounds,
            final_round_max_lines: self.final_round_max_lines,
            milestone_final_round_max_lines: self.milestone_final_round_max_lines,
            inherited_must_read: self.inherited_must_read,
            blocked_by: self.blocked_by,
            tags: self.tags,
            assigned_to: self.assigned_to,
            priority: self.priority,
            opened_at: self.opened_at,
            patchsets: self
                .patchsets
                .into_iter()
                .map(CachedPatchset::into_value)
                .collect(),
            briefs: self
                .briefs
                .into_iter()
                .map(CachedBrief::into_value)
                .collect(),
            changelog: self.changelog,
            messages: self.messages,
            comments: self.comments,
            findings: self.findings,
            verdicts: self
                .verdicts
                .into_iter()
                .map(CachedVerdictEntry::into_value)
                .collect(),
            external_verdicts,
            ready_to_send: self.ready_to_send,
            audit_verdicts: self.audit_verdicts,
            audit_findings: self.audit_findings,
            debt: self.debt.map(CachedDebt::into_value),
            superseded_debt: self.superseded_debt.map(|debt| Box::new(debt.into_value())),
            debt_importance_history: self.debt_importance_history,
            dirty_tree_waiver: self.dirty_tree_waiver,
            kept: self.kept,
            dangerous: self.dangerous,
            blocked_on_stages: self.blocked_on_stages,
            lands_with: Vec::new(),
            cross_repo_lands_with: Vec::new(),
            pending_landing: None,
            verifications: self
                .verifications
                .into_iter()
                .map(CachedVerificationEntry::into_value)
                .collect(),
            post_integration_verifications: self.post_integration_verifications,
            set_aside,
            verification_runs: self.verification_runs,
            claim: self.claim,
            retired_claim_ids: self.retired_claim_ids,
            holds: self.holds,
            closure: Some(closure),
            forge: crate::forge::ForgeState::default(),
            round_trip,
            rewrites: empty_rewrites(),
        })
    }
}

/// Compact serialized cache payload for a closed `ChangeState` used by
/// read-only orientation views (`list --open`, `debt-list`, `inbox`,
/// `resume --startup`, `catchup`). Omits heavy per-change histories
/// (`verifications`, `closure.authorization`, `verification_runs`,
/// `messages`, `comments`, `changelog`) and retains full
/// debt/patchset/verdict/brief/attribution fields only for closed changes
/// with outstanding audit debt or deferred findings.
#[derive(Serialize, Deserialize)]
pub(crate) struct CachedClosedSummary {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    provisional_signature_successors: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    provisional_integrations: Vec<Event>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    provisional_resolutions: Vec<Event>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    model_attributions: BTreeMap<String, ModelAttribution>,
    change_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    contribution_roles: BTreeMap<String, Vec<String>>,
    slug: String,
    title: String,
    profile: String,
    target_branch: String,
    branch: String,
    base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<String>,
    #[serde(default)]
    worktree_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout_host: Option<String>,
    opened_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_session_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_ref_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from_fork: Option<ForkProvenance>,
    review_round_origin: (String, String),
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assigned_to: Option<String>,
    #[serde(default)]
    priority: i32,
    opened_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    patchsets: Vec<CachedPatchset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    briefs: Vec<CachedBrief>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    findings: BTreeMap<String, FindingState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verdicts: Vec<CachedVerdictEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    audit_verdicts: Vec<AuditVerdictEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    audit_findings: BTreeMap<String, FindingState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    debt: Option<CachedDebt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    superseded_debt: Option<CachedDebt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    debt_importance_history: Vec<DebtImportanceEntry>,
    #[serde(default)]
    dangerous: bool,
    closure: CachedClosureState,
}

impl CachedClosedSummary {
    /// Encode a closed `ChangeState` for compact orientation reads when it
    /// satisfies the same cacheability boundary as `CachedChangeState`.
    pub(crate) fn from_state(state: &ChangeState) -> Option<Self> {
        let closure = state.closure.as_ref()?;
        if state.review_context.is_some()
            || !state.guard_decisions.is_empty()
            || !state.correction_reports.is_empty()
            || state.forge != crate::forge::ForgeState::default()
            || !state.round_trip.disclosures.is_empty()
            || !state.round_trip.origins.is_empty()
        {
            return None;
        }
        let has_outstanding_debt = state.debt_outstanding();
        let deferred_findings = |map: &BTreeMap<String, FindingState>| {
            map.iter()
                .filter(|(_, finding)| finding.current_deferral().is_some())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let has_plan_ref = state.briefs.iter().any(|b| b.plan_ref.is_some());
        let briefs = if has_outstanding_debt || has_plan_ref {
            state
                .briefs
                .iter()
                .map(CachedBrief::from_ref_header)
                .collect()
        } else {
            Vec::new()
        };
        let patchsets = if has_outstanding_debt {
            state
                .patchsets
                .iter()
                .map(CachedPatchset::from_ref)
                .collect()
        } else {
            Vec::new()
        };
        let model_attributions = if has_outstanding_debt {
            state.model_attributions.clone()
        } else {
            BTreeMap::new()
        };
        let contribution_roles = if has_outstanding_debt {
            state.contribution_roles.clone()
        } else {
            BTreeMap::new()
        };
        let verdicts = if has_outstanding_debt {
            state
                .verdicts
                .iter()
                .map(CachedVerdictEntry::from_ref)
                .collect()
        } else {
            Vec::new()
        };
        let audit_verdicts = if has_outstanding_debt {
            state.audit_verdicts.clone()
        } else {
            Vec::new()
        };
        let debt = if has_outstanding_debt {
            state.debt.as_ref().map(CachedDebt::from_ref)
        } else {
            None
        };
        let superseded_debt = if has_outstanding_debt {
            state.superseded_debt.as_deref().map(CachedDebt::from_ref)
        } else {
            None
        };
        let debt_importance_history = if has_outstanding_debt {
            state.debt_importance_history.clone()
        } else {
            Vec::new()
        };
        Some(Self {
            provisional_signature_successors: state.provisional_signature_successors.clone(),
            provisional_integrations: state.provisional_integrations.clone(),
            provisional_resolutions: state.provisional_resolutions.clone(),
            model_attributions,
            change_id: state.change_id.clone(),
            contribution_roles,
            slug: state.slug.clone(),
            title: state.title.clone(),
            profile: state.profile.clone(),
            target_branch: state.target_branch.clone(),
            branch: state.branch.clone(),
            base: state.base.clone(),
            worktree: state.worktree.clone(),
            worktree_created: state.worktree_created,
            checkout_host: state.checkout_host.clone(),
            opened_by: state.opened_by.clone(),
            opened_on_behalf_of: state.opened_on_behalf_of.clone(),
            opened_harness: state.opened_harness.clone(),
            opened_model: state.opened_model.clone(),
            opened_session: state.opened_session.clone(),
            opened_session_link: state.opened_session_link.clone(),
            journal_ref: state.journal_ref.clone(),
            journal_ref_digest: state.journal_ref_digest.clone(),
            from_fork: state.from_fork.clone(),
            review_round_origin: state.review_round_origin.clone(),
            blocked_by: state.blocked_by.clone(),
            tags: state.tags.clone(),
            assigned_to: state.assigned_to.clone(),
            priority: state.priority,
            opened_at: state.opened_at,
            patchsets,
            briefs,
            findings: deferred_findings(&state.findings),
            verdicts,
            audit_verdicts,
            audit_findings: deferred_findings(&state.audit_findings),
            debt,
            superseded_debt,
            debt_importance_history,
            dangerous: state.dangerous,
            closure: if has_outstanding_debt {
                // `settle_debt()` derives `debt.importance` from
                // `closure.authorization.danger`, so debt-outstanding
                // changes retain only that field from `authorization`.
                CachedClosureState::from_ref_with_danger_only(closure)
            } else {
                CachedClosureState::from_ref_without_authorization(closure)
            },
        })
    }

    /// Reconstruct an orientation-ready `ChangeState` for a closed change.
    pub(crate) fn into_state(self) -> ChangeState {
        let closure = self.closure.into_value();
        let round_trip = crate::forge_round_trip::RoundTrip {
            local_integration_revision: closure.integrated_commit.clone(),
            accepting_patchset: closure.source_patchset_id.clone(),
            ..Default::default()
        };
        ChangeState {
            budget_raises: Vec::new(),
            budget_suspensions: Vec::new(),
            direct_executions: BTreeMap::new(),
            review_context: None,
            privilege_scope: None,
            review_clearance: crate::policy::ReviewClearance::default(),
            schema: CHANGE_STATE_SCHEMA,
            provisional_signature_successors: self.provisional_signature_successors,
            recovered_falsification_revisions: BTreeSet::new(),
            provisional_integrations: self.provisional_integrations,
            provisional_resolutions: self.provisional_resolutions,
            model_attributions: self.model_attributions,
            change_id: self.change_id,
            contribution_roles: self.contribution_roles,
            contribution_role_meta: BTreeMap::new(),
            role_corrections: Vec::new(),
            slug: self.slug,
            title: self.title,
            profile: self.profile,
            iterating: false,
            target_branch: self.target_branch,
            branch: self.branch,
            base: self.base,
            worktree: self.worktree,
            worktree_created: self.worktree_created,
            worktree_owner_token: None,
            branch_created: None,
            checkout_host: self.checkout_host,
            slot: None,
            opened_by: self.opened_by,
            opened_on_behalf_of: self.opened_on_behalf_of,
            opened_harness: self.opened_harness,
            opened_model: self.opened_model,
            opened_session: self.opened_session,
            opened_session_link: self.opened_session_link,
            journal_ref: self.journal_ref,
            journal_ref_digest: self.journal_ref_digest,
            from_fork: self.from_fork,
            inherited_brief_scaffold: None,
            review_round_origin: self.review_round_origin,
            review_rounds: None,
            review_rounds_unlimited: false,
            review_rounds_override: None,
            guard_decisions: Vec::new(),
            correction_reports: Vec::new(),
            milestone_review_rounds: None,
            final_round_max_lines: None,
            milestone_final_round_max_lines: None,
            inherited_must_read: Vec::new(),
            blocked_by: self.blocked_by,
            tags: self.tags,
            assigned_to: self.assigned_to,
            priority: self.priority,
            opened_at: self.opened_at,
            patchsets: self
                .patchsets
                .into_iter()
                .map(CachedPatchset::into_value)
                .collect(),
            briefs: self
                .briefs
                .into_iter()
                .map(CachedBrief::into_value)
                .collect(),
            changelog: None,
            messages: Vec::new(),
            comments: Vec::new(),
            findings: self.findings,
            verdicts: self
                .verdicts
                .into_iter()
                .map(CachedVerdictEntry::into_value)
                .collect(),
            external_verdicts: Vec::new(),
            ready_to_send: None,
            audit_verdicts: self.audit_verdicts,
            audit_findings: self.audit_findings,
            debt: self.debt.map(CachedDebt::into_value),
            superseded_debt: self.superseded_debt.map(|debt| Box::new(debt.into_value())),
            debt_importance_history: self.debt_importance_history,
            dirty_tree_waiver: None,
            kept: Vec::new(),
            dangerous: self.dangerous,
            blocked_on_stages: Vec::new(),
            lands_with: Vec::new(),
            cross_repo_lands_with: Vec::new(),
            pending_landing: None,
            verifications: Vec::new(),
            post_integration_verifications: Vec::new(),
            set_aside: Vec::new(),
            verification_runs: Vec::new(),
            claim: None,
            retired_claim_ids: BTreeSet::new(),
            holds: BTreeMap::new(),
            closure: Some(closure),
            forge: crate::forge::ForgeState::default(),
            round_trip,
            rewrites: empty_rewrites(),
        }
    }
}
