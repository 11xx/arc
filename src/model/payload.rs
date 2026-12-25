use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event_type", rename_all = "kebab-case")]
pub enum Payload {
    ChangeOpened {
        slug: String,
        title: String,
        profile: String,
        target_branch: String,
        branch: String,
        base: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        worktree_created: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_owner_token: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocked_by: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
        /// Journal artifact filename this change was opened from, if any.
        /// Additive: absent for changes not begun via `--from-journal`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        journal_ref: Option<String>,
        /// `sha256:` over that artifact's body read when the change opened.
        /// Absent on changes opened before arc recorded one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        journal_ref_digest: Option<String>,
        /// The fork `begin --from-fork` promoted work from. A recorded link
        /// and nothing more: it grants no review credit, creates no
        /// obligation on the fork or the change, and is not a lifecycle
        /// state. Additive: absent for changes not begun via `--from-fork`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_fork: Option<ForkProvenance>,
        /// Raised at `begin` to demand an independent verdict whatever the
        /// change turns out to touch. One-way: nothing lowers it later.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dangerous: bool,
        /// Default brief scaffold inherited from matching open local
        /// milestone(s) at `begin --item`. Additive: absent when none applied.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_rounds: Option<std::num::NonZeroU32>,
        /// True when `begin --review-rounds unlimited` explicitly lifted the
        /// built-in routing loop brake and any policy round cap.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        review_rounds_unlimited: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone_review_rounds: Option<std::num::NonZeroU32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        final_round_max_lines: Option<std::num::NonZeroU64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone_final_round_max_lines: Option<std::num::NonZeroU64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inherited_brief_scaffold: Option<String>,
        /// Default `--must-read` locators inherited from matching open local
        /// milestone(s) at `begin --item`. Additive: absent when none applied.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inherited_must_read: Vec<String>,
        /// Whether `arc begin` created the branch (`Some(true)`), adopted an
        /// existing branch (`Some(false)`), or predates this field (`None`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch_created: Option<bool>,
        /// Host that owns the linked checkout (for example `"t3"`), strictly
        /// provenance for messages and residue reporting, never cleanup authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_host: Option<String>,
    },
    ChangeCheckoutBound {
        branch: String,
        worktree: String,
        worktree_created: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_owner_token: Option<String>,
        /// Host that owns the linked checkout (for example `"t3"`), strictly
        /// provenance for messages and residue reporting, never cleanup authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_host: Option<String>,
    },
    /// The change's checkout is slot `slot` of the pool at `root`, leased
    /// under `token` until a `slot-released` names it.
    SlotLeased {
        root: String,
        slot: String,
        path: String,
        token: String,
    },
    /// The slot lease `token` ended; the checkout stays for the next change.
    SlotReleased {
        slot: String,
        token: String,
    },
    ChangeRolesAsserted {
        asserted: BTreeMap<String, Vec<String>>,
        withdrawn: BTreeMap<String, Vec<String>>,
    },
    /// Append-only, ledger-only correction of explicit contribution role
    /// assertions (`Planned-by`, `Orchestrated-by`) recorded after integration.
    RoleCorrectionRecorded {
        scope: RoleCorrectionScope,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        asserted: BTreeMap<String, Vec<String>>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        withdrawn: BTreeMap<String, Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Append-only withdrawal of an earlier post-integration
    /// `RoleCorrectionRecorded` event, retaining full history.
    RoleCorrectionWithdrawn {
        correction_event_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    MetadataUpdated {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add_blocked_by: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove_blocked_by: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add_tags: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove_tags: Vec<String>,
        /// Assignment update (latest wins). `Some("")` clears; `None` leaves
        /// the current assignment untouched. Advisory only — never enforced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assign: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<i32>,
    },
    /// A structured cross-change announcement. Messages are announcements,
    /// never policy input: `check`/`integrate` ignore them entirely.
    Message {
        message_type: MessageType,
        severity: MessageSeverity,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        metadata: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<crate::forge_round_trip::ForgeDelivery>,
    },
    BriefRecorded {
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        body: String,
        /// Why this version exists. Empty on v1; required from v2, because a
        /// renegotiated contract without a recorded cause is indistinguishable
        /// from a proactive rewrite.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caused_by: Vec<BriefCause>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_revision: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        acceptance_probes: Vec<AcceptanceProbe>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_slice: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_source: Option<PlanSource>,
        /// Reads the contract requires of whoever answers it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        must_read: Vec<ReadRequirement>,
        /// Scaffold name applied when recording this contract, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scaffold: Option<String>,
        /// Required section names enforced by the scaffold, in declared order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        required_sections: Vec<String>,
        /// Sibling-site verification mode declared by the scaffold, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        siblings_mode: Option<SiblingsMode>,
        /// Parsed sibling-site entries from the brief's `siblings` fenced block.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        siblings: Vec<SiblingEntry>,
    },
    /// The change's release copy, or the record that it needs none.
    ChangelogRecorded {
        /// Empty on a record that the change needs no entry.
        #[serde(alias = "section")]
        category: String,
        /// Empty on a record that the change needs no entry.
        body: String,
        /// The changelog entry this one replaces, when it supersedes an
        /// earlier projection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supersedes: Option<String>,
        /// Why the change needs no entry. Present only on a record saying
        /// so, which projects nothing; a reader of an older store format
        /// would project it as an entry, so recording it stamps format 7.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        no_entry_reason: Option<String>,
    },
    PatchsetAdded {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        budget_raise_ids: Vec<String>,
        patchset_id: String,
        base: String,
        head: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        merge_base: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replayed_identical_from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brief_ref: Option<BriefRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author_email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        committer_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        committer_email: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        contributors: Vec<String>,
        /// Author coordinates carried from a mechanical replay or derived
        /// from completed, bound implementation runs, model included.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inherited_authors: Vec<DebtIdentity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim_actor: Option<String>,
        /// Journal artifacts recorded as framing this patchset, each with the
        /// body digest read when the link was recorded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        journal_refs: Vec<JournalArtifactRef>,
        /// An external thread this work belongs to, as a scheme and an id.
        /// Arc stores the pair and never resolves or fetches it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<ExternalThreadRef>,
        /// The candidate a promotion recorded this patchset from, and the
        /// selection that permitted it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        candidate: Option<PatchsetCandidate>,
        /// When the `arc rebase` that replayed this head started. Present
        /// only on a patchset a rebase recorded without stopping.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rebase_started_at: Option<DateTime<Utc>>,
        /// Derived diff footprint of the patchset's own diff
        /// (`merge_base(base, head)..head`) recorded automatically at snapshot
        /// time for drift telemetry. Never an authorization input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        footprint: Option<PatchsetFootprint>,
    },
    /// An explicit contributor declaration for one patchset. The patchset's
    /// contributor set may change only before its first verdict.
    #[serde(alias = "patchset-contributors-amended")]
    PatchsetAttributionAmended {
        patchset_id: String,
        contributors: Vec<String>,
    },
    ClaimSet {
        claim_id: String,
        ttl_seconds: u64,
        stage_budgets: BTreeMap<StageBudget, u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        displaced: Option<DisplacedClaim>,
    },
    ClaimReleased {
        claim_id: String,
    },
    StageSet {
        claim_id: String,
        stage: ClaimStage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocker: Option<BlockerRef>,
    },
    /// A fact a session judged load-bearing while the work was happening.
    ///
    /// Compaction is lossy compression chosen by something that does not know
    /// what will be needed; the session doing the work does. `arc resume`
    /// hands these back, so a compacted or cold session does not re-derive
    /// them — or, worse, re-try an approach already rejected.
    ContextKept {
        kind: KeptKind,
        body: String,
        /// What established it. Absent when the caller offered none, which is
        /// itself worth seeing: a fact with no evidence reads as a claim.
        #[serde(skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
        /// Events on the same change the fact rests on, each checked to exist
        /// and to be of a citable kind when the fact was kept. A citation
        /// names a record; it does not upgrade the fact's kind.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cites: Vec<String>,
    },
    /// A reviewer began reading the change, so its share of the reviewer's
    /// session runs from here to its last event on the change.
    ReviewStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patchset_id: Option<String>,
    },
    CommentAdded {
        body: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        patchset_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        anchor: Option<Anchor>,
    },
    FindingAdded {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        forge_sources: Vec<crate::forge_observation::ForgeSource>,
        finding_id: String,
        blocking: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<FindingTag>,
        severity: Severity,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        patchset_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        anchor: Option<Anchor>,
    },
    ReplyAdded {
        parent_event_id: String,
        body: String,
    },
    DispositionRecorded {
        finding_id: String,
        status: DispositionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferral: Option<FindingDeferral>,
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence_event_id: Option<String>,
        /// Event IDs of the disposition tips this one observed and replaces.
        /// Two dispositions superseding the same tip fork the chain; the
        /// finding is contested until a later disposition supersedes all tips.
        #[serde(default)]
        supersedes: Vec<String>,
    },
    VerdictRecorded {
        #[serde(flatten)]
        basis: crate::review_clearance::Basis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tiebreak_reviewer: Option<crate::policy::TiebreakReviewer>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tiebreak_target: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        forge_sources: Vec<crate::forge_observation::ForgeSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forge_frontier: Option<Vec<String>>,
        patchset_id: String,
        verdict: Verdict,
        /// Publication authority observed while recording the judgment; grants no review eligibility.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority_observed: Option<AuthorityObserved>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        causes: Vec<ReviewCause>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        /// Findings recorded atomically with the verdict (one review, one event).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        findings: Vec<InlineFinding>,
        /// How this verdict relates to the verdict tips it observed. A
        /// corroboration leaves those tips authoritative; a supersession
        /// replaces them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relation: Option<VerdictRelation>,
        /// Why this verdict is owed corroboration, when the caller says it is.
        ///
        /// A verdict answers "what did the reviewer conclude". This answers a
        /// different question — "should that conclusion be relied on yet" —
        /// and the two were previously collapsed, so a reviewer whose
        /// judgment had never been validated discharged the gate exactly as
        /// one whose judgment had.
        ///
        /// The caller asserts it; arc never infers it. Deciding which
        /// reviewers are proven would mean holding a roster, which is the
        /// routing opinion arc does not have.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provisional: Option<String>,
        /// Dispositions of review findings published with this verdict.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dispositions: Vec<InlineDisposition>,
        /// The receipt item this verdict was ingested from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<ReceiptReference>,
    },
    /// A verdict copied from a decision made outside Arc, with its source and
    /// exact revision kept apart from witnessed review.
    ExternalVerdictRecorded {
        revision: String,
        verdict: ExternalVerdict,
        decided_by: String,
        reference: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        findings: Vec<ExternalFinding>,
    },
    /// A review obligation this change carries but has not discharged.
    ///
    /// Declaring it is what lets a change integrate without an independent
    /// verdict: the requirement is not waived, it is recorded as debt that
    /// `arc query --debt` can find after the reviewer becomes available.
    AuditDebtDeclared {
        reason: String,
        /// The patchset the waiver applies to. A waiver that stands in for an
        /// approval binds the way an approval binds: to one patchset, so a
        /// later commit invalidates it instead of excusing everything that
        /// follows. Absent when the debt is discovered after integration,
        /// where there is no gate left to waive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patchset_id: Option<String>,
    },
    /// A debt: what review a change was missing when it shipped, and what
    /// review it did have. Named for what it records rather than for the
    /// ceremony that discharges it — an audit is one of two things that can,
    /// and the record is ordinary rather than an exception. The untyped
    /// `AuditDebtDeclared` above is what earlier builds wrote, and keeps its
    /// event type forever so nothing already recorded is lost.
    #[serde(rename = "debt-declared")]
    DebtDeclared {
        reason: String,
        /// The patchset the waiver applies to, when it was declared before
        /// integration.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patchset_id: Option<String>,
        missing: DebtMissing,
        /// Every verdict recorded on the bound patchset at declaration time.
        #[serde(default)]
        coverage: Vec<DebtCoverage>,
        /// Who planned and who implemented the work this debt covers. Absent
        /// when no patchset was bound, and on obligations recorded before
        /// production was kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        production: Option<DebtProduction>,
        /// The read an `ineligible-review` debt names. Present exactly when
        /// `missing` is that kind and the debt was declared with its read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ineligible: Option<IneligibleRead>,
        /// The approval and the two bases a `replayed-unread` debt names.
        /// Present exactly when `missing` is that kind, which only a landing
        /// completion derives.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replayed: Option<ReplayedRead>,
        /// What the owed review must cover. Absent, the obligation's extent
        /// is not established: only a read without one, or a whole read of
        /// what shipped, discharges it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extent: Option<crate::extent::Extent>,
    },
    /// An explicit importance rank recorded for a change's review obligation,
    /// orthogonal to deficit kind and never discharging or weakening the debt.
    ///
    /// Attaches to the change so re-declaring debt on a later patchset keeps
    /// its rank; `debt_event_id` records which in-force debt event stood when
    /// this rank was declared.
    #[serde(rename = "debt-importance-declared")]
    DebtImportanceDeclared {
        rank: DebtImportance,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        debt_event_id: String,
    },
    RunCorrectionRecorded {
        report: Box<crate::operator_corrections::Evidence>,
    },
    GuardDecisionRecorded {
        decision: Box<crate::review_guards::Decision>,
    },
    /// One-off mid-change override of the effective review-round limit for this
    /// change, recorded without modifying repository configuration.
    #[serde(rename = "review-rounds-set")]
    ReviewRoundsSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rounds: Option<std::num::NonZeroU32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unlimited: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Dirty-tree evidence allowed to count, for one revision.
    ///
    /// Dirt stays fatal by default: evidence from a tree no checkout
    /// reproduces is recorded and declines to count. The exception is declared
    /// rather than assumed, and binds the way the thing it excuses binds —
    /// gate evidence counts only at the change's own head, so the waiver
    /// covers exactly that revision and dies at the next commit.
    DirtyTreeWaived {
        reason: String,
        /// The revision whose evidence this waives, which is the head the
        /// waiver was declared at.
        revision: String,
    },
    /// A review performed after integration.
    ///
    /// Deliberately not a late `VerdictRecorded`. Sharing the event would make
    /// every consumer filter by closure timestamp to answer "what shipped with
    /// what review", and one that forgot would silently credit a change with
    /// review it did not have. The separation lives in the event model, where
    /// it cannot be forgotten.
    AuditVerdictRecorded {
        #[serde(flatten)]
        basis: crate::review_clearance::Basis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tiebreak_reviewer: Option<crate::policy::TiebreakReviewer>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tiebreak_target: Option<String>,
        /// The integrated revision audited, not a patchset.
        revision: String,
        verdict: Verdict,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        findings: Vec<InlineFinding>,
        /// The non-authoring roles the auditor held on the audited work: a
        /// dirty-context fact for routing to score, never a refusal here.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        held_roles: Vec<ReviewRole>,
        /// Dispositions of audit findings published with this audit.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dispositions: Vec<InlineDisposition>,
        /// The receipt item this audit was ingested from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<ReceiptReference>,
        /// What the auditor read. Absent, the audit's extent is not
        /// established, and it discharges no obligation that names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extent: Option<crate::extent::Extent>,
    },
    /// A finding raised by a post-integration audit. An audit that could only
    /// say approved-or-not would be a rubber stamp.
    AuditFindingAdded {
        finding_id: String,
        blocking: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<FindingTag>,
        severity: Severity,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        anchor: Option<Anchor>,
    },
    /// A disposition recorded against a post-integration audit finding.
    ///
    /// This stays distinct from `DispositionRecorded`: allowing that
    /// open-change event after integration would also let later ceremony
    /// rewrite the finding state that existed when the change shipped.
    AuditDispositionRecorded {
        finding_id: String,
        status: DispositionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferral: Option<FindingDeferral>,
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence_event_id: Option<String>,
        #[serde(default)]
        supersedes: Vec<String>,
    },
    /// A disposition recorded after integration against a review finding
    /// that was open when the change shipped.
    ///
    /// It sits beside the finding's dispositions, never among them, so the
    /// finding state the change shipped with stays as it shipped. It is not
    /// a verdict and discharges no review debt.
    PostIntegrationDispositionRecorded {
        finding_id: String,
        status: DispositionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferral: Option<FindingDeferral>,
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence_event_id: Option<String>,
        #[serde(default)]
        supersedes: Vec<String>,
    },
    /// A check somebody ran against the integrated tree after the change
    /// integrated, as its producer reports it; arc ran nothing.
    ///
    /// Deliberately not a late `VerificationRecorded`. Gate evidence,
    /// readiness, reuse and the authorization basis read only that event, so
    /// a receipt kept apart from it cannot be counted toward a decision
    /// already made, discharge review debt, or satisfy a gate after the fact.
    PostIntegrationVerificationRecorded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gate: Option<String>,
        command: String,
        /// The revision the producer tested.
        revision: String,
        /// The tree of `revision`, equal to the integrated commit's tree when
        /// the receipt was recorded.
        tree: String,
        /// The integrated commit whose content this receipt verifies, as the
        /// change's integration recorded it. An earlier release's receipt
        /// recorded after a rewrite names the commit a map carried it to.
        integrated_commit: String,
        result: VerifyResult,
        /// The timeout the gate declared when the receipt was recorded.
        /// Absent for an ad hoc command or a gate declaring none: unknown, not
        /// unlimited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_seconds: Option<u64>,
        /// The host or environment that executed the command.
        hostname: String,
        /// Stable identity of the runner or job that executed it.
        runner: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<EnvironmentEvidence>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    PublicationVerified {
        retention_ref: String,
        target: String,
        revision: String,
        tree: String,
        profile: String,
        gates: std::collections::BTreeMap<String, PublicationGateResult>,
        result: VerifyResult,
        /// Historical cost acceptance; current publication rejudges the receipts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget_accepted: Option<bool>,
        declarations: String,
    },
    VerificationRunStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "GateEvent::is_integration")]
        event: GateEvent,
        revision: String,
        mode: VerificationRunMode,
        skip_green: bool,
        gates: Vec<VerificationRunGate>,
    },
    GateBudgetRaised {
        raise: crate::gate_raise::Raise,
    },
    /// A bounded suspension of budget judgement on this ledger, in force from
    /// the event's `created_at` until `until`. Empty `gates` covers every gate.
    GateBudgetsSuspended {
        until: DateTime<Utc>,
        reason: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        gates: Vec<String>,
    },
    /// Ends the named suspensions before their recorded end.
    GateBudgetsResumed {
        suspension_event_ids: Vec<String>,
    },
    VerificationRecorded {
        /// Identity of a scoped or confined declaration. Absence answers only
        /// unconfined declarations without coverage or concurrency settings.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        declaration: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gate: Option<String>,
        command: String,
        revision: String,
        result: VerifyResult,
        /// Absent when arc did not execute the command. Existing ledger events
        /// carry this field and round-trip byte-identically as `Some`.
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Absent when arc did not execute the command. Existing ledger events
        /// carry this field and round-trip byte-identically as `Some`.
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(flatten)]
        timing: crate::verification_timing::VerificationTiming,
        /// Final bytes of combined stdout and stderr observed by arc.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_tail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_artifact: Option<crate::verification_output::OutputArtifact>,
        /// Arc terminated the gate after its declared timeout elapsed.
        #[serde(default, skip_serializing_if = "is_false")]
        timed_out: bool,
        /// The timeout the gate was declared with when this ran. A run under a
        /// laxer timeout is not evidence for a stricter one, and `None` — on
        /// events written before this was recorded, or a gate declaring no
        /// timeout — is unknown rather than unlimited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_seconds: Option<u64>,
        hostname: String,
        /// Evidence that arc did not execute itself (e.g. a sandboxed
        /// executor ran the gate, or the result comes from another host).
        /// Absent = arc ran the command and observed the result, so existing
        /// ledgers and bundles serialize and replay byte-identically.
        #[serde(default, skip_serializing_if = "is_false")]
        attested: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probe: Option<ProbeEvidenceRef>,
        /// Stable external runner identity for attested evidence.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        /// The environment this evidence was produced in, when the gate
        /// declared an environment probe. Absent on a gate that declares
        /// none, and on evidence written before arc recorded environments,
        /// which satisfies only probe-less gates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<EnvironmentEvidence>,
        /// Optional free-form note recorded alongside the evidence.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// The failure this evidence answers. Absent means the check was never
        /// recorded failing before it passed — which is the ordinary case, and
        /// is unknown rather than a claim the check cannot discriminate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        falsification: Option<Falsification>,
        /// The failure arc derived this pass follows, recorded whether or not
        /// one was declared. Absent on a failure, on probe evidence, on a pass
        /// no earlier failure of the same check precedes, and on evidence
        /// written before arc derived it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        falsification_inferred: Option<InferredFalsification>,
        /// The tree arc actually ran against, written into the object database
        /// and pinned by a ref, so a recorded tree is one that is still there.
        /// A revision alone describes a tree no checkout reproduces whenever
        /// the worktree carried uncommitted work, which is the ordinary shape
        /// of agent execution. Absent on attested evidence, on events written
        /// before arc recorded it, and on a run whose tree could not be
        /// pinned: unknown, not clean.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tested_tree: Option<String>,
        /// Whether that tree differed from the revision's own. Absent means
        /// unknown for the same reasons.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_dirty: Option<bool>,
        /// Which kind of dirt, recorded separately from whether there was any.
        /// One bool could not say, so the premise that this wedges
        /// overwhelmingly on untracked-only dirt was unmeasurable and a waiver
        /// reason had to be written from memory. Absent on evidence recorded
        /// before the split, which is not the same as clean.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_dirty_tracked: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_dirty_untracked: Option<bool>,
        /// The worktree changed while the command ran, so the evidence
        /// describes no single tree.
        #[serde(default, skip_serializing_if = "is_false")]
        tree_moved: bool,
        /// The tree of the revision this evidence names.
        ///
        /// A gate holds for content, and content is what a merge carries
        /// forward; the revision is the commit that happened to hold it. Two
        /// commits with one tree are one evaluation, and a merge produces a
        /// tree neither side committed. Absent on evidence written before arc
        /// recorded it, where the revision resolves it as long as the commit
        /// is reachable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree: Option<String>,
        /// The target head the evaluated tree was computed against, on
        /// evidence for a synthesized merge. A merge with a moved target is a
        /// different merge, so naming the target says both what this evidence
        /// is about and when it stops applying.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        against_target: Option<String>,
        /// The change's target head observed when direct (non-merge)
        /// verification ran. Carried commit-bound evidence compares this exact
        /// destination against the selected destination rather than relying on
        /// ancestry alone. Absent on older records, attestations, and runs
        /// without a separate target branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_revision: Option<String>,
        /// The landing attempt whose single gate run at its top head this
        /// evidence is. Absent on every run outside a landing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        landing: Option<String>,
    },
    /// Historical judgement recorded in place of a gate run. It records who
    /// judged, at which head and tree, and why, and satisfies no requirement.
    VerificationBypassed {
        gate: String,
        revision: String,
        tree: String,
        reason: String,
        /// Historical qualification text recorded with the bypass.
        qualification: String,
    },
    VerificationReused {
        run_id: String,
        gate: String,
        revision: String,
        /// The tree this reuse answers for. Absent events bind to revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree: Option<String>,
        evidence_event_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delta: Option<DeltaSelection>,
    },
    /// Immutable completion facts, published only after the target effect.
    GateBaselineRecorded {
        baseline: Box<crate::base_pass::Baseline>,
    },
    VerificationBaseReused {
        run_id: String,
        gate: String,
        revision: String,
        tree: String,
        witness: Box<crate::base_pass::Reuse>,
    },
    HoldSet {
        reason: String,
    },
    HoldReleased {
        /// The `HoldSet` event this releases. Absent only on events written
        /// before holds had identity, where it keeps its historical
        /// release-everything meaning.
        #[serde(skip_serializing_if = "Option::is_none")]
        hold_event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// A terminal outcome arc did not merge itself. New writes carry only
    /// `abandoned` and `superseded`; an `integrated` outcome here is history
    /// from before arc distinguished a guarded merge from an assertion.
    ChangeClosed {
        outcome: Closure,
        #[serde(skip_serializing_if = "Option::is_none")]
        integrated_commit: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        superseded_by: Option<String>,
    },
    /// An integration arc performed under its own guard, binding the approved
    /// head, evaluated tree, target revision and authorization. A fast-forward
    /// lands at the approved head; a merge verifies both parents; an
    /// already-contained integration leaves the target revision unchanged.
    ChangeProvisionallyIntegrated {
        project_id: String,
        source_patchset_id: String,
        source_head: String,
        publication_target: String,
        staging_branch: String,
        staging_before: String,
        provisional_commit: String,
        evaluated_tree: String,
        recipient: ProvisionalRecipient,
        authority_observed: Option<AuthorityObserved>,
        authorization: AuthorizationBasis,
    },
    ProvisionalIntegrationResolved {
        provisional_event_id: String,
        integration_event_id: String,
        accepted_patchset_id: String,
        authority_grant_event_id: String,
        kind: ProvisionalResolutionKind,
        reason: String,
    },
    ChangeIntegrated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority_grant_event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        provisional_resolutions: Vec<ProvisionalResolution>,
        integrated_commit: String,
        source_patchset_id: String,
        source_head: String,
        target_branch: String,
        target_before: String,
        /// Everything the guard consumed to authorize this one irreversible
        /// decision. Absent only on events written before arc recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authorization: Option<AuthorizationBasis>,
        /// The target already held the approved head, so `target_before`
        /// equals `integrated_commit`. An advancing fast-forward is false.
        #[serde(default, skip_serializing_if = "is_false")]
        already_contained: bool,
        /// Absent fields derive from `already_contained`: true means
        /// already-contained, false means merge.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shape: Option<IntegrationShape>,
        /// When the `arc land` that recorded this event started on the
        /// change. Absent on events written before arc recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// The landing this closure derives from. Present only on a closure
        /// a `landing-completed` repository event derives; never written to
        /// a change's own ledger.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        landing: Option<LandingMembership>,
        /// Monotonic stage timings observed during this integration. Absent on
        /// events written before arc recorded them, and carried from the shared
        /// `landing-completed` event when a landing closes a member.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage_timings: Option<Box<crate::verification_timing::LandingStageTimings>>,
    },
    /// An integration somebody performed elsewhere and asserted afterwards.
    /// Deliberately carries no authorization: arc did not guard this merge and
    /// cannot claim it was authorized, only that it was asserted.
    /// A contributed change passed every integration check at this head and
    /// is ready to go to its receiver. Nothing was merged: the receiver's
    /// decision closes the change later.
    ReadyToSend {
        patchset_id: String,
        head: String,
        /// The history shape the head was checked against.
        history: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_revision: Option<String>,
        authorization: AuthorizationBasis,
    },
    IntegrationAsserted {
        integrated_commit: String,
        source_patchset_id: String,
        source_head: String,
        target_branch: String,
        /// Where the target stood before: an explicitly asserted ancestor,
        /// or a merge head's first parent when no ancestor was named.
        /// Absent for other heads when no ancestor was named.
        #[serde(skip_serializing_if = "Option::is_none")]
        target_before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_reference: Option<String>,
        /// The asserted commit-for-commit correspondence that stands in for
        /// ancestry when the change's commits reached the target as other
        /// commits. Empty when the asserted revision contains the source
        /// head.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        correspondence: Vec<CorrespondedCommit>,
    },
    /// The author declares whether this change is being iterated on rather
    /// than driven to a merge. An iterating change records progress with
    /// snapshots and declared debt, and integrates only once the
    /// declaration is cleared.
    IterationScopeSet {
        iterating: bool,
    },
    /// Declared forge projection: the explicit repository tuple plus policy
    /// a later observed link is validated against. Latest declaration wins.
    ForgeProjection {
        host: String,
        base_repo: String,
        base_ref: String,
        head_repo: String,
        head_ref: String,
        policy: crate::forge::ForgePolicy,
    },
    /// Adapter-reported acquisition and generation claims; no readiness
    /// or integration authority follows from admission.
    ForgeObservationRecorded {
        observation: crate::forge_observation::ForgeObservation,
    },
    /// Observed PR tuple validated against its declaration and policy.
    ForgeLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observation: Option<String>,
        pr_number: u64,
        url: String,
        base_repo: String,
        base_ref: String,
        head_repo: String,
        head_ref: String,
        head_sha: String,
    },
    /// Observed hosted-check rollup at an exact PR head. Zero checks is
    /// `not-configured`/`not-triggered`, never `passed`.
    ForgeChecks {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        binding_recorded: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link_event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observation: Option<String>,
        pr_head: String,
        state: crate::forge::ForgeCheckState,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// Observed PR lifecycle, bound to the exact link and head it was read
    /// at. `merged` carries the actual merge commit. The binding fields are
    /// absent only on events written before lifecycle facts were bound.
    ForgePrState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observation: Option<String>,
        state: crate::forge::ForgePrState,
        #[serde(skip_serializing_if = "Option::is_none")]
        merge_sha: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        link_event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pr_head: Option<String>,
    },
    /// A Git history rewrite this repository underwent. Nothing already
    /// written changes: an old event keeps saying exactly what it said, and
    /// readers follow a recorded revision forward through this. The mapping
    /// is either arc's own output or one the operator supplied, and both are
    /// judged by the same rules before being recorded.
    HistoryRewritten {
        /// Old revision to its replacement, or to nothing when the rewrite
        /// dropped the commit entirely. A revision the rewrite left alone is
        /// absent: that is not a move.
        mapping: std::collections::BTreeMap<String, Option<String>>,
        reason: String,
        /// What performed the rewrite, when the operator says so.
        #[serde(skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// The old revisions, spelled as in `mapping`, whose successor
        /// differs from them in nothing but its signature: the same tree,
        /// author, committer, message and other headers, with parents
        /// differing only as the rewrite translates them. An approval follows
        /// a rewrite only through these. It is judged by whoever records the
        /// event, while both commits exist, so an old commit that is gone
        /// leaves its entry out rather than assumed. Events written without
        /// it verify nothing.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        signature_only: Vec<String>,
        /// The old revisions, spelled as in `mapping`, whose successor
        /// differs from them only by complete role entries (`Planned-by`,
        /// `Implemented-by`, `Reviewed-by`, `Orchestrated-by`) appended to
        /// the message's final trailer block, and perhaps by its signature:
        /// the same tree and bytes in every other header, with parents
        /// reached only through rewrites that preserve an approval. An
        /// approval follows a rewrite through these as through
        /// `signature_only`, and no revision is named by both. Admitting a
        /// signing reads `signature_only` alone. Judged the same way, by
        /// whoever records the event; an older reader skips the field and
        /// holds the approval stale, which is the stricter reading.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        role_additions: Vec<String>,
        /// Ref moves performed by the rewrite. External maps and records
        /// without this field have no recorded ref-move information.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        refs: BTreeMap<String, crate::rewrite::RefMove>,
        /// The refs the rewrite created to keep a replaced commit reachable
        /// — each a patchset head or a commit a verdict was recorded on —
        /// with the commit it holds. Records without this field retained
        /// nothing.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        retained: BTreeMap<String, String>,
    },
    /// Withdraw one repository rewrite map without undoing any Git ref moves.
    HistoryRewriteWithdrawn {
        rewrite_event_id: String,
        reason: String,
    },
    /// A caller-declared review pass over exact change and patchset members.
    /// The declaration records coverage only; it grants no authority to any
    /// gate and arc does not observe the review itself.
    ReviewPassOpened {
        pass_id: String,
        members: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A caller-declared successful ending for a review pass.
    ReviewPassCompleted {
        pass_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A caller-declared abandoned ending for a review pass.
    ReviewPassAbandoned {
        pass_id: String,
        reason: String,
    },
    /// Two changes that must reach their target in one landing. The relation
    /// is symmetric; its components are the transitive closure of every
    /// declaration not withdrawn since.
    LandsWithDeclared {
        /// The two changes, in sorted order.
        changes: Vec<String>,
    },
    /// Withdraw one must-land-together relation.
    LandsWithWithdrawn {
        /// The two changes, in sorted order.
        changes: Vec<String>,
        reason: String,
    },
    /// A local change and a change in another repository that must land
    /// together. Recorded symmetrically in both repositories' ledgers.
    CrossRepoLandsWithDeclared {
        local_change: String,
        partner_repository_id: String,
        partner_project: String,
        partner_change_id: String,
    },
    /// Withdraw a cross-repository must-land-together relation.
    CrossRepoLandsWithWithdrawn {
        local_change: String,
        partner_repository_id: String,
        partner_project: String,
        partner_change_id: String,
        reason: String,
    },
    /// A landing attempt was planned and pinned, and its intent is durable.
    /// Until a completion or an abandonment names the attempt, its members
    /// read as pending and refuse every other terminal transition.
    LandingPrepared {
        attempt: String,
        target_branch: String,
        /// The target revision the attempt was planned against.
        target_before: String,
        /// The members in landing order, each pinned as planned.
        members: Vec<LandingPin>,
        /// The attempt this one was split from, when a failed landing was
        /// split.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// A landing arc performed under its own guard. Each member's integrated
    /// closure, and the debt a `--debt` landing declared for it, derive from
    /// this one fact, so no member closes without the others.
    LandingCompleted {
        attempt: String,
        target_branch: String,
        /// The target revision before the landing: the destination revision
        /// whose declarations and policy governed every member.
        target_before: String,
        /// The target revision the landing installed.
        target_after: String,
        /// The tree the gates answered for, which is the installed tree.
        tree: String,
        /// One passing verification per required gate, run once at the top
        /// head, by gate name.
        gate_evidence: std::collections::BTreeMap<String, String>,
        members: Vec<LandedMember>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Monotonic stage timings observed once for this landing attempt.
        /// Shared across all members rather than double-counted per member.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage_timings: Option<Box<crate::verification_timing::LandingStageTimings>>,
    },
    /// A landing attempt that installed nothing and closes nothing.
    LandingAbandoned {
        attempt: String,
        reason: String,
    },
    /// A named revision somebody is testing, with the changes and journal
    /// todos open when it was named. A plain fact: it grants and requires no
    /// authority, and nothing reads it to decide what may integrate.
    CheckpointRecorded {
        /// Unique among this repository's checkpoints.
        name: String,
        revision: String,
        tree: String,
        /// The branch the recording checkout had checked out, when it had one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// The annotated tag written on the revision, when one was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        changes: Vec<CheckpointChange>,
        todos: Vec<CheckpointTodo>,
        /// Every todo the journal had filed when the checkpoint was
        /// recorded, open or consumed, live or archived, by file name: the
        /// boundary "filed since" is judged against. Absent on checkpoints
        /// recorded before arc kept it, which judge by filing time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filed_todos: Option<Vec<String>>,
        /// Bound milestone filename recorded with `--milestone`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone: Option<String>,
        /// Bound progress series snapshots recorded via `--milestone` or `--series`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        series: Option<Vec<CheckpointSeries>>,
        /// Outstanding review debts at the checkpoint revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        debts: Option<Vec<CheckpointDebt>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A caller told arc that a delegated run was dispatched through a
    /// resolved route. arc records the dispatch context but does not choose,
    /// start, or supervise the run.
    ///
    /// Exactly one subject is named. A ledger change is one shape a delegation
    /// takes, not the only one: the loop of bounded rounds runs just as often
    /// on a fork, which is outside the lifecycle by design, on a bare commit
    /// range in a repository whose ledger holds nothing yet, or on a journal
    /// artifact that no change has been begun from. A record that could bind
    /// only to a change would be unavailable to exactly the work that most
    /// needs it.
    RunDispatched {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_intent: Option<WorkIntent>,
        route: String,
        worktree: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        change: Option<String>,
        /// The fork slug this run was dispatched against.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fork: Option<String>,
        /// The commit range this run was dispatched against.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<CommitRange>,
        /// The journal artifact this run was dispatched against.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        journal: Option<RunJournalSubject>,
        #[serde(skip_serializing_if = "Option::is_none")]
        brief_event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A caller told arc which backend session executed a dispatched run.
    ///
    /// The caller learns the executor's session only after launch, so the
    /// binding is its own fact, written once per dispatch at any time after
    /// it, an ending included. A follow-up or a resume is its own dispatch
    /// with its own binding: two dispatches bound to one executor session are
    /// two spans of one measurement scope, never one run.
    RunBound {
        dispatch_event_id: String,
        /// The harness that ran the executor session.
        executor_harness: String,
        /// The executor's native session id in that harness.
        executor_session: String,
        /// The delegate's handle for the run, when the caller has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handle: Option<String>,
        /// Session in the executor's harness whose history it began as a copy of.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forked_from: Option<String>,
        /// The session that spawned the executor as its native child: a Claude
        /// subagent's parent, whose recording holds the subagent's as
        /// `<parent>::<agent>`, or the session another harness's child names
        /// as its parent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_session: Option<String>,
        /// The role the executor served in, `implementer` or `reviewer`;
        /// absent reads as `implementer`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },
    /// Normalized consumption facts arc read from one executor or participant
    /// session, kept so the cost view's arithmetic replays after the source
    /// rotates. The facts name the reader and calculation that produced them and the
    /// source frontier and digest they describe; the source bytes stay in the
    /// harness's own store. A later retention for the same session supersedes
    /// nothing: each is an observation at its frontier, never added to
    /// another.
    CostFactsRetained {
        executor_harness: String,
        executor_session: String,
        facts: Box<CostFacts>,
    },
    /// A caller told arc that a dispatched run reached a terminal outcome.
    /// `unknown` records that no more specific outcome is known.
    ///
    /// A round additionally carries what it read and what it produced: the
    /// head it reviewed, the findings it raised, the findings it deliberately
    /// left, and the earlier deferrals it collected. A deferral recorded
    /// nowhere is a deferral nobody will honor, so the ending that made the
    /// decision is where it is written down.
    RunEnded {
        dispatch_event_id: String,
        outcome: RunOutcome,
        /// The revision the round reviewed, when the caller names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_head: Option<String>,
        /// Findings the round raised for repair.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        raised: Vec<RunFinding>,
        /// Findings the round decided not to fix, each with the reason.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deferred: Vec<DeferredFinding>,
        /// Deferral IDs this round took up. A deferral is open until a later
        /// round on the same subject collects it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        collects: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A registered alternative answer to a brief: content, the contract it
    /// answers, who produced it, and where it came from. Repository-scoped.
    /// It opens no change and creates no patchset, and no later event alters
    /// it.
    CandidateRegistered {
        candidate_id: String,
        /// The registered content. A commit given at registration is
        /// recorded as its tree.
        tree: String,
        brief: CandidateBriefRef,
        /// Who produced the content. Never empty.
        producers: Vec<String>,
        /// Registrations this one continues. Each names the same brief
        /// version.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parents: Vec<String>,
        /// Registrations whose content this one carries into its own
        /// contract. The producers include every producer along each
        /// adopted registration's parent chain.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        adopts: Vec<String>,
        /// Claims recorded on the brief's change that the work ran under.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        episodes: Vec<String>,
        /// Digest of the received evidence requested by this registration.
        /// Absence establishes no recoverable evidence request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_evidence_sha256: Option<String>,
    },
    /// A declarant's judgement of a candidate. It changes no registration.
    CandidateJudged {
        candidate_id: String,
        judgement: CandidateJudgement,
        reason: String,
    },
    /// A candidate's pin was deleted on the operator's command while no root
    /// reached it. The registration stands.
    CandidateRetired {
        candidate_id: String,
    },
    /// Execution evidence received from outside this ledger, recorded for a
    /// registered candidate. It is the sender's claim, written once beside the
    /// registration, and it is no evaluation: no gate, selection or
    /// promotion reads it as one. Repository-scoped.
    CandidateEvidenceReceived {
        candidate_id: String,
        evidence: crate::received_evidence::ReceivedEvidence,
    },
    /// A required gate run against a candidate's tree in a scratch checkout.
    /// Repository-scoped, keyed by the tree, and carrying the declaration it
    /// ran under as consumed, so a later reader compares coordinates rather
    /// than trusting a name.
    CandidateVerified {
        candidate_id: String,
        tree: String,
        gate: String,
        /// The gate's command as declared when it ran.
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_seconds: Option<u64>,
        /// The gate's environment probe as declared when it ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment_probe: Option<String>,
        /// What that probe yielded in the checkout. Absent when the gate
        /// declares no probe or the probe yielded no identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<EnvironmentEvidence>,
        #[serde(flatten)]
        timing: crate::verification_timing::VerificationTiming,
        result: VerifyResult,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_tail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_artifact: Option<crate::verification_output::OutputArtifact>,
        #[serde(default, skip_serializing_if = "is_false")]
        timed_out: bool,
        hostname: String,
    },
    /// A named choice validated against every ground and permitted: the
    /// basis a promotion rests on. It records no effect; a promotion is its
    /// own event.
    CandidateSelected {
        /// The chosen registration.
        candidate_id: String,
        /// The destination change, whose brief the registration answers.
        destination: String,
        /// The destination's branch head the selection was validated at.
        head: String,
        target_branch: String,
        /// The target head the selection was validated at.
        target: String,
        /// The shipped tree: the chosen registration's.
        tree: String,
        /// The evaluation answering each required gate.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        evaluations: Vec<SelectedEvaluation>,
        /// The read meeting each requirement of the brief version.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<SelectedRead>,
        reuse: crate::policy::EvaluationReuse,
        /// The producers along the chosen registration's parent chain.
        contributors: Vec<String>,
        selector: String,
        rationale: String,
        /// An earlier selection for the same destination, never promoted,
        /// that this one stands in place of.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supersedes: Option<String>,
    },
    /// A selection's effect, observed: the destination branch moved to
    /// `revision` and the patchset recorded there.
    CandidatePromoted {
        selection: String,
        candidate_id: String,
        destination: String,
        patchset_id: String,
        revision: String,
    },
    /// A tool's record of a read that succeeded: which bytes it returned for
    /// which path and range, within one episode of work on a subject. The
    /// read's version is the digest of the returned bytes.
    ContextRead {
        subject: RelationSubject,
        /// The claim the read happened under, recorded on the subject's
        /// change (a candidate's brief change).
        episode: String,
        /// The tool record's stable identifier. One per subject.
        record: String,
        /// The path as the tool recorded it.
        path: String,
        /// `sha256:` over the bytes the tool returned.
        digest: String,
        coverage: ReadCoverage,
        /// The revision the returned bytes were compared against, when one
        /// was named.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compared_at: Option<String>,
        /// The blob the bytes equal at `compared_at`. An inference, present
        /// only when the bytes matched.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob: Option<InferredBlob>,
        /// The journal artifact the path names, when it is inside the
        /// journal, hot or cold.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<ReadArtifact>,
        /// The tool record document the read was taken from, when it came
        /// from one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// A declarant's claim that a subject cites, relies on, or considers a
    /// piece of context. It is never a read.
    ContextDeclared {
        subject: RelationSubject,
        relation: DeclaredRelation,
        target: DeclaredTarget,
        /// A read record on the same subject the claim points at.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        citation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disclosure: Option<crate::forge_round_trip::Disclosure>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<crate::forge_round_trip::SourceGeneration>,
    },
    /// What the provider reported for the retention of a read record's
    /// recording. A claim about retention, attributed to its declarant.
    ContextCaptureReported {
        subject: RelationSubject,
        record: String,
        capture: CaptureState,
    },
    /// An event whose `event_type` this build does not recognize (e.g. one
    /// imported from a newer arc). Typed loading skips these entries; the
    /// underlying files and raw export preserve their original bytes intact.
    #[serde(other)]
    Unknown,
}
