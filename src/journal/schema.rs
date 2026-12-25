use super::*;

/// The version every event is written under. It names the optional harness and
/// session keys and every event kind, `evidence` included. Owned lifecycle
/// events require the complete claim or lane identity.
pub(super) const JOURNAL_SCHEMA: &str = "journal-events/2";

/// The previous version, whose events carry both identity keys. Its events
/// remain readable, and a literal `unknown` in either key reads as absent.
pub(super) const JOURNAL_SCHEMA_V1: &str = "journal-events/1";

/// Whether `schema` names a version of the event format this reader accepts.
pub(super) fn accepted_event_schema(schema: &str) -> bool {
    schema == JOURNAL_SCHEMA || schema == JOURNAL_SCHEMA_V1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct JournalEvent {
    schema: String,
    pub(super) ts: String,
    /// The harness the invocation ran under, when one was established. An
    /// event nobody could attribute to a harness omits the key rather than
    /// naming one, so a reader never mistakes arc's gap for a declared value.
    /// The key is held as recorded, a `journal-events/1` placeholder included,
    /// so an event arc only relays is relayed unchanged; read it through
    /// [`JournalEvent::harness`].
    #[serde(rename = "harness", default, skip_serializing_if = "Option::is_none")]
    pub(super) recorded_harness: Option<String>,
    /// The session the invocation ran in, when one was established; omitted
    /// when not, and held as recorded, for the same reasons as the harness.
    /// Read it through [`JournalEvent::session`].
    #[serde(rename = "session", default, skip_serializing_if = "Option::is_none")]
    pub(super) recorded_session: Option<String>,
    /// Who acted, when somebody declared it. A journal event records the
    /// identity it was given rather than choosing among them: a person acting
    /// directly has an actor and no model, and an event carrying neither says
    /// so by omission instead of naming a person nobody named. An actor arc
    /// fell back to is not a claim that anyone acted, so it is not recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    /// The subject a delegated invocation was run for (`--on-behalf-of`),
    /// recorded beside the actor and never in place of one. A lead filing a
    /// note or a position for an executor is two facts — who ran the command,
    /// and whose work it records — and an event keeping only the first names
    /// the wrong participant to every reader after it. Absent means the
    /// invocation represented nobody: no subject is inferred from prose,
    /// model, or session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(flatten)]
    pub(super) model_provenance: crate::model::ModelProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_link: Option<String>,
    /// What the harness's own store said about `session` when the event was
    /// written, whether detection supplied the session or the caller declared
    /// it. Absent when the event names no harness and session, and on events
    /// written without store verdicts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) session_resolution: Option<crate::model::SessionResolution>,
    /// Why the store did not corroborate `session`, as one bounded line.
    /// Present beside an `uncorroborated` or `unresolved` verdict, keeping
    /// failed lookups distinct from a store that lacks a recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) session_resolution_reason: Option<String>,
    /// Planner identities asserted for a plan artifact. Optional so older
    /// journal events remain valid and headerless legacy plans stay distinct
    /// from explicitly attributed ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) planners: Option<Vec<PlannerIdentity>>,
    /// Storage selected when an argument was appended. Legacy positions do
    /// not carry this field and remain readable with unknown provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) storage_at_write: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) storage_claims: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_destination: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_digest: Option<String>,
    /// The body digests a `redacted` event moved an artifact between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) redaction: Option<crate::journal_exchange::Redaction>,
    pub(super) topic: String,
    pub(crate) event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) handoff_link: Option<handoffs::Link>,
    /// The project-anchor revision checked by a `verified` event. Optional so
    /// an event written before verification stamps existed, or on an unborn
    /// anchor, remains valid journal event input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) verified_revision: Option<String>,
    /// Which checkout `verified_revision` names, when it is not the project
    /// anchor: `fork:<slug>` for a check made inside a fork's worktree. The
    /// anchor's head and a fork's head are different code, and a stamp that
    /// did not say which one was read would credit the check to source
    /// nobody looked at. Absent means the anchor, which is what every stamp
    /// written without the field meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) verified_scope: Option<String>,
    /// The project whose journal holds the artifact named in `decision`,
    /// when it is not this one. Recorded as the registry slug, which is
    /// stable against a label that follows a directory rename.
    ///
    /// Optional, like the fields below it, so an events file written before
    /// cross-journal references existed remains valid journal event
    /// input. The schema version marks what a reader must accept, and a
    /// reader that accepts everything it accepted before has not changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision_project: Option<String>,
    /// The kind of the artifact named in `decision`, so a reader knows what
    /// resolved the work without opening another project's journal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision_kind: Option<String>,
    /// A digest of the referenced artifact's bytes when it was cited, so a
    /// later reader can tell a resolution that still says what it said from
    /// one that has been rewritten underneath.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ttl_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) scope: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<String>,
    /// Stable reply target for a position. Optional so pre-ID journal events
    /// remain valid journal event input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) position_id: Option<String>,
    /// Stable ID of an `evidence` event and the block its heading carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) evidence_id: Option<String>,
    /// Digest of the submitted evidence, independent of the target and writer.
    /// The separate block digest binds the exact published heading and text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) evidence_payload_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) relation: Option<relations::Link>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) deployment: Option<Box<deployment::Receipt>>,
    /// Digest of the source including this block, for scope comparisons only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) relation_scope: Option<String>,
    /// Stance explicitly written by `journal position --stance`. Optional so
    /// position events written before the flag remain valid journal event
    /// input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stance: Option<String>,
    /// The position or item a `position` event answers (`--ref`): a position
    /// ID, a legacy timestamp, or an item slug. The machine-readable half of
    /// the reply-to convention; optional, and never authored for non-position
    /// events.
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub(super) reference: Option<String>,
    /// Position ID whose exact recorded resolution this position accepts
    /// (`journal position --accepts`). Optional so existing position events
    /// remain valid `journal-events/2` input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) accepts: Option<String>,
    /// Digest of the accepted position's resolution revision at acceptance
    /// time, binding its body, effective stance, question branch, and reply
    /// reference so later edits or amendments do not carry acceptance forward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) accepts_revision: Option<String>,
    /// Typed decision basis recorded by `journal decision --basis ...` and
    /// carried onto `consumed` events by `journal consume --decision`. Optional
    /// so legacy decision and consumption events remain valid `journal-events/2`
    /// input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) decision_basis: Option<DecisionBasisRecord>,
    /// Stable ID of a question. Set on the `question` event that opens one, on
    /// an `answer` event that settles it, and on a `position` event argued
    /// under one of its options. Optional, so every event written before
    /// questions existed remains valid journal event input — the same
    /// additive shape `position_id` took.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) question_id: Option<String>,
    /// Where a question is answered: `opening` before any position is filed,
    /// or `closing` after the argument is in. Never `mid` — a question that
    /// blocks in the middle makes the caller monitor a run they delegated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) placement: Option<String>,
    /// Typed link from a kind-transition successor to the artifact it
    /// supersedes. The successor's first line carries the same fact in
    /// prose; this is the machine-readable half, so a reader can resolve the
    /// relationship without parsing Markdown. Optional, so events written
    /// before transitions existed remain valid input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) supersedes: Option<String>,
    /// The answers a question offers, in the order it offered them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) options: Option<Vec<String>>,
    /// True on an `answer` whose text is not one of the options the question
    /// offered, so `option` carries the answerer's own words rather than a
    /// branch. Recorded because a menu somebody had to step outside of was
    /// framed wrong, and that is worth knowing before the next one is posed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) off_menu: Option<bool>,
    /// One of a question's options: the branch a `position` argues under, or
    /// the branch an `answer` chose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) option: Option<String>,
    /// Who may settle the question: absent (or `person`) means a person,
    /// `anyone` lets any session answer, `delegate:<name>` names the session
    /// or actor delegated the call. A question marks what this session
    /// should not settle alone; the prose that claimed no model may answer
    /// was a narrower rule than the mechanism ever enforced. Optional, so
    /// every question written before the field existed keeps its meaning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settle_by: Option<String>,
    /// Who a `question-delivered` event says was asked, in the same vocabulary
    /// `settle_by` uses: `person`, `anyone`, or `delegate:<name>`. Arc records
    /// that a caller delivered the question; it never sends anything, so this
    /// is a report of prompting already done rather than a claim the recipient
    /// read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) delivered_to: Option<String>,
    /// An opaque identifier the delivery system gave the caller for what it
    /// sent — a thread id, a ticket, a message URL. Arc neither parses nor
    /// resolves it; it exists so the delivery can be found again outside arc.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) handle: Option<String>,
    /// Where a `published` event says a rendered copy of the artifact lives:
    /// an http(s) URL the publisher gave back. Arc never fetches it; a later
    /// render names it so the caller updates the same copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) url: Option<String>,
    /// The run-time guide route held by a `pinned` event. A pin without one
    /// remains a standing reference outside the guide index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) guide: Option<String>,
    /// The facility a `capability` event marks the start of. A journal that
    /// has never written a kind of fact is silent about it rather than
    /// negative, so derived state needs the point at which that kind of fact
    /// began to be recorded. One marker per name, appended by the first write
    /// that needs it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    /// The anchor head a `capability` marker was appended at, when the project
    /// had one to read. Absent on an unborn or headless checkout, which still
    /// gets the marker; it simply has no revision to compare later.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) revision: Option<String>,
    /// What a `correction` or `retraction` acts on, within the artifact named
    /// by `file`: `artifact`, a position ID, an evidence ID, a question ID, or
    /// `answer:<question id>`. Both events are append-only amendments whose
    /// effect lives in derived views, so the entry they name is never
    /// rewritten and stays readable as it was filed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<String>,
    /// The one field a `correction` replaces on its target. Which fields a
    /// target has is closed, so a correction naming a field its target does
    /// not carry is not a correction of anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) field: Option<String>,
    /// What a `correction` puts in place of the recorded field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) value: Option<String>,
    /// Stable ID of an amendment, carried by the block it wrote so the visible
    /// Markdown and the typed event name the same one. Optional, like every
    /// identifier a hand-written event may omit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) amendment_id: Option<String>,
    /// The settlement an amendment of `answer:<question id>` was made against:
    /// the identity of that answer event. A question settled again after a
    /// retraction has several; an amendment binds to the one it named, and an
    /// amendment recorded without the key binds to the answer standing at its
    /// position in the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) settlement: Option<String>,
    /// The `consumed` event a `reopened` event reverses, identified by its
    /// `consumption_id` digest. Binding a reversal to the exact consumption
    /// selected under the transition lock prevents an imported `reopened`
    /// event from clearing a distinct, later consumption recorded on another
    /// replica. Optional so an unbound `reopened` event reverses whichever
    /// consumption stands before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reopens: Option<String>,
    /// Stable ID of a `parked` lifecycle event (`prk-...`), keeping repeated
    /// park cycles on the same artifact distinct even within one second and
    /// across replica exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) park_id: Option<String>,
    /// The park state an `unparked` event reverses: a `park_id` (`prk-...`),
    /// a 64-hex event digest, or `"kind:later"` for a `later`-kind artifact's
    /// initial parked state. Absent on an unbound hand-written reversal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unparks: Option<String>,
    /// The recorded session or intake item this entry was distilled out of,
    /// when it was distilled rather than authored. Absent means the entry was
    /// authored here, which is what every event written without the field
    /// means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source: Option<SourceRef>,
    /// The caller's key for one item inside `source`. Its whole purpose is
    /// identity across repeated scans of the same source, so it is
    /// meaningless without the source it indexes into and is never recorded
    /// alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) item_key: Option<String>,
    /// Who filed an event that was spooled by one caller and appended by
    /// another. The identity fields keep naming the caller whose work this
    /// records; this one names the caller that carried it into the journal,
    /// so the two are never confused. Absent on a write that reached the
    /// journal directly, which is what every write without it meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) promoted_by: Option<String>,
    /// Stable ID of a claim on the artifact named by `file`. Every event that
    /// keeps a claim alive names the exact claim it belongs to, so a late or
    /// misdirected write refreshes nothing: activity on one claim is never
    /// evidence that a different one is still worked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) claim_id: Option<String>,
    /// The claim a `claim-set` displaced, recorded in the shape the ledger
    /// uses so a takeover reads the same whichever store it happened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) displaced: Option<DisplacedClaim>,
    /// Typed progress recorded by `claim-stage`, from the ledger's stage
    /// vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stage: Option<String>,
    /// Stable ID of a work checkpoint, carried by the block it appended so
    /// the visible Markdown and the typed event name the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) checkpoint_id: Option<String>,
    /// The action a checkpoint says comes next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) next: Option<String>,
    /// The command a checkpoint names as its gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gate: Option<String>,
    /// What a stage or checkpoint says the work waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) blocker: Option<String>,
    /// The earlier checkpoint this one corrects. A correction is another
    /// checkpoint rather than an edit, so both remain readable and a reader
    /// can see that the first was contested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) supersedes_checkpoint: Option<String>,
    /// Every earlier checkpoint this one corrects when a takeover converges
    /// more than one continuation at once. The first target is repeated in
    /// `supersedes_checkpoint` so a reader that predates this field still
    /// follows the correction it understands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) supersedes_checkpoints: Option<Vec<String>>,
    /// Digest of the exact appended block bytes, binding an answer or checkpoint
    /// to its recorded event during revision exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) digest: Option<String>,
    /// The change in another project that took up the artifact named by
    /// `file`. Carried by the `promoted` event a promotion from another
    /// project appends here, and by the `consumed` event that records the
    /// artifact's supersession by that change, because the owning ledger
    /// holds no record of a change opened elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) promotion: Option<ForeignPromotion>,
    /// The global operator journal memory filename created by `journal promote
    /// --global` when this `consumed` event retired a project memory. Carries
    /// only the bare artifact filename (never a local path) so replica
    /// exchange preserves global-promotion handoff protection across
    /// independent operator homes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) promoted_to_global: Option<String>,
    /// The workbench a `workbench-*` event acts on: the name of its directory
    /// under `workbench/`. These events name no `file`, so no artifact view
    /// reads them as activity on an artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workbench: Option<String>,
    /// What a workbench was opened or adopted for, one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) purpose: Option<String>,
    /// Changes a workbench event links, or names as what the workbench
    /// produced, as full change IDs of this project's ledger.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) changes: Vec<String>,
    /// Artifacts of this journal a workbench event links, or names as what
    /// the workbench produced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) artifacts: Vec<String>,
    /// Files inside a workbench when the event was recorded, its index
    /// excluded. Counted from directory entries; no content is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) files: Option<u64>,
    /// Bytes those files hold, from their metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) bytes: Option<u64>,
    /// Where an adopted workbench's material lay before adoption moved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) adopted_from: Option<String>,
    /// Cross-session dedup key recorded by `arc feedback --key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) feedback_key: Option<String>,
    /// Routing classification recorded by `arc feedback --route`:
    /// `local`, `upstream`, `operator`, or `delegate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) feedback_route: Option<String>,
    /// Optional progress series item targeted by a `lane-opened` event, so
    /// pre-change lanes appear on the item before `arc begin` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) lane_item: Option<LaneItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) work_intent: Option<crate::model::WorkIntent>,
    /// Content-addressed image attachments stored beside the artifact when this
    /// event was written. Never carries host source paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) attachments: Vec<attachments::AttachmentRef>,
    /// What a progress series' events carry: the plan a series follows, the
    /// item an `item-*` event acts on and where it goes, a split's parts, a
    /// linked change, and a related series.
    #[serde(flatten)]
    pub(super) series: series::SeriesFields,
    #[serde(flatten)]
    pub(super) milestone: milestone::MilestoneFields,
}

/// A progress series item claimed by an advisory work lane.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct LaneItem {
    pub(crate) file: String,
    pub(crate) item: String,
}

impl std::fmt::Display for LaneItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.file, self.item)
    }
}

/// An active advisory claim held on a journal artifact via `arc claim`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveArtifactClaim {
    pub(crate) owner: String,
    pub(crate) at: String,
    pub(crate) expires_at: DateTime<Utc>,
}

/// A change opened in one project from an artifact another project's journal
/// holds, as the owning journal records it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ForeignPromotion {
    /// The promoting ledger's repository id.
    pub(crate) repository_id: String,
    pub(crate) change_id: String,
    /// The promoting project's checkout, where its ledger is read from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) anchor: Option<String>,
    /// `journal_ref` for `begin --from-journal`, `brief.plan_ref` for a
    /// brief's plan reference: the same bases a local promotion carries.
    pub(crate) basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) slice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) brief_event_id: Option<String>,
}

impl ForeignPromotion {
    fn well_formed(&self) -> bool {
        !self.repository_id.trim().is_empty()
            && !self.change_id.trim().is_empty()
            && PROMOTION_BASES.contains(&self.basis.as_str())
    }
}

pub(super) const PROMOTION_BASES: [&str; 2] = ["journal_ref", "brief.plan_ref"];

/// Every field a correction may name, over all targets. Which of them a given
/// target actually carries is `AmendTarget::correctable_fields`.
pub(super) const CORRECTABLE_FIELDS: [&str; 8] = [
    "stance", "option", "actor", "model", "ref", "title", "planners", "scope",
];

/// What a `correction` or `retraction` names inside one artifact.
///
/// The vocabulary is closed because an amendment that cannot be resolved to a
/// recorded entry corrects nothing: `journal doctor` reports one whose target
/// is absent, and every derived view ignores it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum AmendTarget {
    /// The artifact itself, rather than any entry inside it.
    Artifact,
    Position(String),
    Evidence(String),
    Question(String),
    /// The settlement of the named question.
    Answer(String),
}

impl AmendTarget {
    /// The latest typed record the target names. A reopened question's answer
    /// belongs to its latest settlement rather than a withdrawn one.
    pub(super) fn record<'a>(
        &self,
        events: &'a [JournalEvent],
        filename: &str,
    ) -> Option<&'a JournalEvent> {
        events.iter().rev().find(|event| {
            event.known()
                && event.file.as_deref() == Some(filename)
                && match self {
                    Self::Artifact => event.event == "note",
                    Self::Position(id) => {
                        event.event == "position" && event.position_id.as_deref() == Some(id)
                    }
                    Self::Evidence(id) => {
                        event.event == "evidence" && event.evidence_id.as_deref() == Some(id)
                    }
                    Self::Question(id) => {
                        event.event == "question" && event.question_id.as_deref() == Some(id)
                    }
                    Self::Answer(id) => {
                        event.event == "answer" && event.question_id.as_deref() == Some(id)
                    }
                }
        })
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        if value == "artifact" {
            return Some(Self::Artifact);
        }
        if let Some(question) = value.strip_prefix("answer:") {
            return valid_question_id(question).then(|| Self::Answer(question.to_string()));
        }
        if valid_question_id(value) {
            return Some(Self::Question(value.to_string()));
        }
        if valid_evidence_id(value) {
            return Some(Self::Evidence(value.to_string()));
        }
        valid_position_id(value).then(|| Self::Position(value.to_string()))
    }

    /// The fields this target carries, and so the only ones a correction may
    /// replace on it. A title belongs to an artifact, a stance and a reply
    /// reference to a position, a chosen branch to a position or an answer;
    /// the identity a thing was recorded under belongs to every entry an
    /// author filed.
    pub(super) fn correctable_fields(&self) -> &'static [&'static str] {
        match self {
            Self::Artifact => &["title", "planners", "scope", "actor"],
            Self::Position(_) => &["stance", "option", "actor", "model", "ref"],
            Self::Question(_) => &["actor", "model"],
            Self::Evidence(_) => &["title", "actor", "model"],
            Self::Answer(_) => &["option", "actor", "model"],
        }
    }

    /// A retraction withdraws an argument, evidence, or a settlement. An artifact is
    /// withdrawn by consuming it, and a question by answering it, so neither
    /// is a retraction target.
    pub(super) fn retractable(&self) -> bool {
        matches!(
            self,
            Self::Position(_) | Self::Evidence(_) | Self::Answer(_)
        )
    }
}

impl JournalEvent {
    pub(super) fn base(ctx: &Ctx, now: DateTime<Utc>, topic: &str, event: &str) -> Self {
        let (harness, session) = identity(ctx);
        let attribution = ctx.resolve_model();
        ctx.announce_model_unavailable(&attribution);
        let (session_resolution, session_resolution_reason) =
            if harness.is_some() && session.is_some() {
                (
                    attribution
                        .session_verdict
                        .as_ref()
                        .map(crate::model::SessionVerdict::resolution),
                    attribution
                        .session_verdict
                        .as_ref()
                        .and_then(crate::model::SessionVerdict::reason)
                        .map(str::to_string),
                )
            } else {
                (None, None)
            };
        Self {
            schema: JOURNAL_SCHEMA.to_string(),
            ts: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            recorded_harness: harness,
            recorded_session: session,
            actor: declared_actor(ctx),
            on_behalf_of: ctx.on_behalf_of.clone(),
            session_link: ctx.session_link.clone(),
            session_resolution,
            session_resolution_reason,
            model: attribution.model,
            model_provenance: attribution.provenance,
            planners: None,
            storage_at_write: None,
            storage_operation: None,
            storage_id: None,
            storage_claims: Vec::new(),
            storage_resolution: None,
            storage_source: None,
            storage_destination: None,
            storage_digest: None,
            redaction: None,
            topic: topic.to_string(),
            event: event.to_string(),
            message: None,
            file: None,
            title: None,
            outcome: None,
            note: None,
            guide: None,
            decision: None,
            handoff_link: None,
            verified_revision: None,
            verified_scope: None,
            decision_project: None,
            decision_kind: None,
            decision_digest: None,
            ttl_seconds: None,
            scope: None,
            status: None,
            supersedes: None,
            settle_by: None,
            delivered_to: None,
            handle: None,
            url: None,
            name: None,
            revision: None,
            position_id: None,
            evidence_id: None,
            evidence_payload_digest: None,
            relation: None,
            deployment: None,
            relation_scope: None,
            stance: None,
            reference: None,
            accepts: None,
            accepts_revision: None,
            decision_basis: None,
            question_id: None,
            placement: None,
            options: None,
            off_menu: None,
            option: None,
            target: None,
            field: None,
            value: None,
            amendment_id: None,
            settlement: None,
            reopens: None,
            park_id: None,
            unparks: None,
            source: None,
            item_key: None,
            promoted_by: None,
            claim_id: None,
            displaced: None,
            stage: None,
            checkpoint_id: None,
            next: None,
            gate: None,
            blocker: None,
            supersedes_checkpoint: None,
            supersedes_checkpoints: None,
            digest: None,
            promotion: None,
            promoted_to_global: None,
            workbench: None,
            purpose: None,
            changes: Vec::new(),
            artifacts: Vec::new(),
            files: None,
            bytes: None,
            adopted_from: None,
            feedback_key: None,
            feedback_route: None,
            lane_item: None,
            work_intent: None,
            attachments: Vec::new(),
            series: series::SeriesFields::default(),
            milestone: milestone::MilestoneFields::default(),
        }
    }

    /// Publication requires a complete prepared body or a recorded retirement.
    pub(super) fn creates_artifact(&self, dir: &Path, events: &[JournalEvent]) -> bool {
        self.creates_artifact_in(dir, |_| events)
    }

    /// As [`Self::creates_artifact`], reading only the events `related`
    /// gives for an artifact: at least every event naming it as its file.
    pub(super) fn creates_artifact_in<'a>(
        &self,
        dir: &Path,
        related: impl Fn(&str) -> &'a [JournalEvent],
    ) -> bool {
        if (self.accepts.is_some() || self.accepts_revision.is_some()) && self.event != "position" {
            return false;
        }
        if self.decision_basis.is_some() && !matches!(self.event.as_str(), "note" | "consumed") {
            return false;
        }
        match self.event.as_str() {
            "note" => true,
            "transition"
                if self
                    .file
                    .as_deref()
                    .is_some_and(|file| relocation(related(file), file).is_some()) =>
            {
                true
            }
            "transition" => self.file.as_deref().is_some_and(|file| {
                self.supersedes.as_deref().is_some_and(|source| {
                    let Some(path) = artifact_body_path(dir, file) else {
                        return false;
                    };
                    if artifact_supersedes(&path).as_deref() != Some(source) {
                        return false;
                    }
                    match std::fs::read(transition_body_path(dir, file)) {
                        Ok(prepared) => {
                            artifact_supersedes(&transition_body_path(dir, file)).as_deref()
                                == Some(source)
                                && std::fs::read(path).is_ok_and(|body| body.starts_with(&prepared))
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            related(source).iter().any(|event| {
                                event.event == "consumed"
                                    && event.file.as_deref() == Some(source)
                                    && event.outcome.as_deref() == Some("superseded")
                                    && event.note.as_deref()
                                        == Some(&format!("transitioned to {file}"))
                            })
                        }
                        Err(_) => false,
                    }
                })
            }),
            _ => false,
        }
    }

    /// The harness this event records, absent when none was established.
    pub(crate) fn harness(&self) -> Option<&str> {
        self.recorded_harness.as_deref().and_then(present)
    }

    /// The session this event records, absent when none was established.
    pub(crate) fn session(&self) -> Option<&str> {
        self.recorded_session.as_deref().and_then(present)
    }

    pub(crate) fn timestamp(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.ts)
            .ok()
            .map(|v| v.with_timezone(&Utc))
    }

    pub(crate) fn known(&self) -> bool {
        if self
            .handoff_link
            .as_ref()
            .is_some_and(|link| !link.valid(self))
        {
            return false;
        }
        if self.work_intent.is_some()
            && (self.event != "lane-opened" || self.lane_item.is_none() || self.file.is_some())
        {
            return false;
        }
        if !accepted_event_schema(&self.schema)
            || self.timestamp().is_none()
            || !valid_topic(&self.topic)
        {
            return false;
        }
        if matches!(
            self.event.as_str(),
            "claim-set" | "claim-renewed" | "claim-stage" | "claim-released" | "checkpoint"
        ) && claim_owner(self).is_none()
        {
            return false;
        }
        if matches!(
            self.event.as_str(),
            "lane-opened" | "lane-renewed" | "lane-closed"
        ) && event_owner(self).is_none()
        {
            return false;
        }
        // A source reference is what makes an item findable again, so an
        // unusable coordinate, or a key with no source to index into, is not
        // a weaker record of the same thing — it is a record of nothing.
        if !self
            .source
            .as_ref()
            .is_none_or(|source| source.well_formed())
            || (self.item_key.is_some() && self.source.is_none())
            || self
                .evidence_payload_digest
                .as_deref()
                .is_some_and(|payload| {
                    self.event != "evidence"
                        || !valid_digest(payload)
                        || !self.digest.as_deref().is_some_and(valid_digest)
                        || (!self.typed_evidence() && self.item_key.is_none())
                        || self.item_key.as_deref().is_some_and(|s| !valid_item_key(s))
                })
        {
            return false;
        }
        if self.deployment.as_ref().is_some_and(|d| {
            self.relation.is_some()
                || self.evidence_payload_digest.is_none()
                || !relations::attributable(self)
                || !d.valid(self)
                || self.check_typed_binding().is_err()
        }) {
            return false;
        }
        if self.relation.is_some() != self.relation_scope.is_some()
            || self.relation.as_ref().is_some_and(|link| {
                self.evidence_payload_digest.is_none()
                    || !valid_digest(&link.content_digest)
                    || !relations::attributable(self)
                    || !self.relation_scope.as_deref().is_some_and(valid_digest)
                    || link.validate().is_err()
            })
        {
            return false;
        }
        // A promotion that names nobody records nothing: the field exists to
        // separate the caller who filed the write from the one who carried it.
        if self
            .promoted_by
            .as_deref()
            .is_some_and(|actor| actor.trim().is_empty())
        {
            return false;
        }
        if self
            .promotion
            .as_ref()
            .is_some_and(|promotion| !promotion.well_formed())
        {
            return false;
        }
        if !self.feedback_key.as_deref().is_none_or(valid_topic) {
            return false;
        }
        if !self
            .feedback_route
            .as_deref()
            .is_none_or(|route| FeedbackRoute::parse(route).is_some())
        {
            return false;
        }
        if !self
            .attachments
            .iter()
            .all(attachments::AttachmentRef::well_formed)
        {
            return false;
        }
        if (self.accepts.is_some() || self.accepts_revision.is_some()) && self.event != "position" {
            return false;
        }
        if let Some(basis) = &self.decision_basis {
            if !basis.well_formed() {
                return false;
            }
            match self.event.as_str() {
                "note" => {
                    let is_decision = self
                        .file
                        .as_deref()
                        .and_then(parse_artifact_name)
                        .is_some_and(|(_, _, kind)| kind == JournalKind::Decision.as_str());
                    if !is_decision {
                        return false;
                    }
                }
                "consumed" => {}
                _ => return false,
            }
        }
        // A name that is not an artifact's is still readable history. One that
        // could reach outside the journal is not.
        if self.file.as_deref().is_some_and(has_unsafe_artifact_token) {
            return false;
        }
        match self.event.as_str() {
            // A log line carries an outcome only to stand as the no-action
            // disposition of a source item, which needs the item it answers
            // for.
            "log" => {
                self.message.is_some()
                    && self.outcome.as_deref().is_none_or(|outcome| {
                        outcome == NO_ACTION && self.item_key.is_some() && self.source.is_some()
                    })
            }
            "handoff-linked" => self.handoff_link.is_some(),
            "source-attach" => self.file.is_some() && self.source.is_some(),
            "note"
                if self
                    .file
                    .as_deref()
                    .is_some_and(milestone::is_milestone_file) =>
            {
                milestone::well_formed(self)
            }
            "note" => self.file.is_some(),
            "verified" => self.file.is_some(),
            "pinned" => {
                self.artifact_file()
                    && self.guide.as_deref().is_none_or(valid_topic)
                    && self.note.as_deref().is_none_or(|reason| {
                        !reason.trim().is_empty() && !reason.contains(['\n', '\r'])
                    })
            }
            "unpinned" => self.artifact_file(),
            "published" => self.artifact_file() && self.url.as_deref().is_some_and(page::valid_url),
            "position" => {
                self.file.is_some()
                    && self
                        .stance
                        .as_deref()
                        .is_none_or(|stance| PositionStance::parse(stance).is_some())
                    && match (self.accepts.as_deref(), self.accepts_revision.as_deref()) {
                        (None, None) => true,
                        (Some(target), Some(revision)) => {
                            valid_position_id(target)
                                && valid_digest(revision)
                                && self.position_id.as_deref() != Some(target)
                                && !matches!(self.stance.as_deref(), Some("amend" | "against"))
                        }
                        _ => false,
                    }
                    && self.placement.is_none()
                    && self.options.is_none()
                    && match (self.question_id.as_deref(), self.option.as_deref()) {
                        (None, None) => true,
                        (Some(question), Some(option)) => {
                            valid_question_id(question)
                                && !option.trim().is_empty()
                                && self.file_is_discussion()
                        }
                        _ => false,
                    }
            }
            // Evidence adds to an item and argues nothing, so it carries
            // none of the fields that describe an argument: a stance, a reply
            // edge, or a branch.
            "evidence" => {
                self.artifact_file()
                    && self.evidence_id.as_deref().is_some_and(valid_evidence_id)
                    && self.stance.is_none()
                    && self.reference.is_none()
                    && self.position_id.is_none()
                    && self.question_id.is_none()
                    && self.option.is_none()
                    && self.placement.is_none()
                    && self.options.is_none()
            }
            "consumed" => {
                self.file.is_some()
                    && (self.milestone.milestone_checkpoint.is_none()
                        || milestone::well_formed(self))
                    && self
                        .outcome
                        .as_deref()
                        .is_some_and(|value| ["done", "superseded", "discarded"].contains(&value))
                    && self.promoted_to_global.as_deref().is_none_or(|file| {
                        self.outcome.as_deref() == Some(ConsumeOutcome::Superseded.as_str())
                            && parse_artifact_name(file)
                                .is_some_and(|(_, _, kind)| kind == JournalKind::Memory.as_str())
                    })
            }
            "reopened" => {
                self.artifact_file()
                    && self
                        .note
                        .as_deref()
                        .is_some_and(|note| !note.trim().is_empty())
                    && self.reopens.as_deref().is_none_or(|id| {
                        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
                    })
            }
            "parked" => {
                self.artifact_file()
                    && self.park_id.as_deref().is_none_or(valid_park_id)
                    && self
                        .note
                        .as_deref()
                        .is_none_or(|note| !note.trim().is_empty() && !note.contains(['\n', '\r']))
            }
            "unparked" => {
                self.artifact_file()
                    && self.unparks.as_deref().is_none_or(valid_unparks_target)
                    && self
                        .note
                        .as_deref()
                        .is_none_or(|note| !note.trim().is_empty() && !note.contains(['\n', '\r']))
            }
            "archived" => self.file.is_some(),
            "unarchived" => self.artifact_file(),
            "relocated" => {
                self.artifact_file()
                    && self
                        .note
                        .as_deref()
                        .is_some_and(|note| !note.trim().is_empty())
                    && self.storage_destination.is_some()
                    && self.storage_digest.as_deref().is_some_and(valid_digest)
            }
            "redacted" => {
                self.artifact_file()
                    && self
                        .note
                        .as_deref()
                        .is_some_and(|note| !note.trim().is_empty())
                    && self
                        .redaction
                        .as_ref()
                        .is_some_and(crate::journal_exchange::Redaction::well_formed)
            }
            "promoted" => self.artifact_file() && self.promotion.is_some(),
            "storage-intent" | "storage-completed" => {
                self.artifact_file()
                    && self
                        .storage_operation
                        .as_deref()
                        .is_some_and(|op| matches!(op, "archive" | "unarchive"))
                    && self.storage_source.is_some()
                    && self.storage_destination.is_some()
                    && self.storage_digest.as_deref().is_some_and(valid_digest)
            }
            // A question is only a question if it names itself, says when it is
            // answered, and offers a choice. Two options is the floor: one
            // option is a statement.
            "question" => {
                self.file_is_discussion()
                    && self.question_id.as_deref().is_some_and(valid_question_id)
                    && self
                        .placement
                        .as_deref()
                        .is_some_and(|value| ["opening", "closing"].contains(&value))
                    && self
                        .options
                        .as_ref()
                        .is_some_and(|values| valid_question_options(values))
                    && self.option.is_none()
                    && self.settle_by.as_deref().is_none_or(valid_audience)
            }
            "answer" => {
                self.file_is_discussion()
                    && self.question_id.as_deref().is_some_and(valid_question_id)
                    && self
                        .option
                        .as_deref()
                        .is_some_and(|option| !option.trim().is_empty())
                    && self.placement.is_none()
                    && self.options.is_none()
            }
            // A suggestion names one question and one of its options, plus the
            // reason it was suggested. It settles nothing, so it carries none
            // of the fields that describe a settlement.
            "suggestion" => {
                self.file_is_discussion()
                    && self.question_id.as_deref().is_some_and(valid_question_id)
                    && self
                        .option
                        .as_deref()
                        .is_some_and(|option| !option.trim().is_empty())
                    && self.placement.is_none()
                    && self.options.is_none()
            }
            // A delivery names one question on one discussion and one audience
            // that was asked. The handle is optional because most delivery
            // systems hand back nothing; an empty one is a caller that meant
            // to supply it and did not, which would read as a handle nobody
            // can look up.
            "question-delivered" => {
                self.file_is_discussion()
                    && self.question_id.as_deref().is_some_and(valid_question_id)
                    && self.delivered_to.as_deref().is_some_and(valid_audience)
                    && self
                        .handle
                        .as_deref()
                        .is_none_or(|handle| !handle.trim().is_empty())
                    && self.option.is_none()
                    && self.options.is_none()
            }
            // A marker says a facility began, and says nothing else: it binds
            // to no artifact, because what it dates is the journal rather than
            // any one file in it.
            "capability" => self.name.as_deref().is_some_and(valid_capability_name),
            // An amendment names one entry and one replacement for it. Both
            // halves are required: a correction missing either corrects
            // nothing, and a retraction without a reason withdraws an argument
            // while hiding why it no longer holds.
            "correction" => {
                self.file.is_some()
                    && self
                        .value
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                    && match (self.amend_target(), self.field.as_deref()) {
                        (Some(target), Some(field)) => target.correctable_fields().contains(&field),
                        _ => false,
                    }
            }
            "retraction" => {
                self.file.is_some()
                    && self
                        .note
                        .as_deref()
                        .is_some_and(|note| !note.trim().is_empty())
                    && self
                        .amend_target()
                        .is_some_and(|target| target.retractable())
            }
            // A claim names the artifact it occupies and the lease it holds.
            // Without both it says somebody is working without saying on what
            // or until when, which no reader can act on.
            "claim-set" => self.artifact_file() && self.names_claim() && self.ttl_seconds.is_some(),
            // Activity is bound to one exact claim. An event that names no
            // claim cannot refresh one, because "whichever is current" is how
            // an unrelated write keeps abandoned work alive.
            "claim-renewed" => self.artifact_file() && self.names_claim(),
            "claim-stage" => {
                self.artifact_file()
                    && self.names_claim()
                    && self.stage.as_deref().is_some_and(|stage| {
                        parse_claim_stage(stage).is_some_and(|parsed| {
                            parsed != ClaimStage::BlockedOn || self.blocker.is_some()
                        })
                    })
            }
            // A release says how the work ended. `promoted` is written only by
            // the change that took the artifact up; the rest are what an owner
            // may declare.
            "claim-released" => {
                self.artifact_file()
                    && self.names_claim()
                    && self
                        .outcome
                        .as_deref()
                        .is_some_and(|value| CLAIM_RELEASE_OUTCOMES.contains(&value))
            }
            // A checkpoint is a block on the artifact and an event about it.
            // The digest is what binds the two: without it the event describes
            // prose that may since have been rewritten.
            "checkpoint" => {
                self.artifact_file()
                    && self.names_claim()
                    && self
                        .checkpoint_id
                        .as_deref()
                        .is_some_and(valid_checkpoint_id)
                    && self.digest.as_deref().is_some_and(valid_digest)
                    && self
                        .supersedes_checkpoint
                        .as_deref()
                        .is_none_or(valid_checkpoint_id)
                    && self
                        .supersedes_checkpoints
                        .as_deref()
                        .is_none_or(|targets| {
                            !targets.is_empty()
                                && targets.iter().all(|target| valid_checkpoint_id(target))
                        })
            }
            "lane-opened" => {
                self.ttl_seconds.is_some()
                    && self.scope.is_some()
                    && self.lane_item.as_ref().is_none_or(|target| {
                        series::is_series_file(&target.file) && series::valid_item_id(&target.item)
                    })
            }
            "lane-renewed" => true,
            "lane-closed" => self
                .outcome
                .as_deref()
                .is_some_and(|value| ["done", "handoff", "abandoned", "expired"].contains(&value)),
            "transition" => {
                self.artifact_file()
                    && self
                        .supersedes
                        .as_deref()
                        .is_some_and(|source| parse_artifact_name(source).is_some())
                    && self.supersedes.as_deref() != self.file.as_deref()
            }
            "workbench-opened"
            | "workbench-adopted"
            | "workbench-linked"
            | "workbench-closed"
            | "workbench-archived"
            | "workbench-unarchived" => workbench::well_formed(self),
            "item-added"
            | "item-renamed"
            | "item-moved"
            | "item-dropped"
            | "item-done"
            | "item-reopened"
            | "item-linked"
            | "item-unlinked"
            | "item-sourced"
            | "item-unsourced"
            | "item-waved"
            | "item-unwaved"
            | "item-depended"
            | "item-undepended"
            | "item-split"
            | "item-transfer-pending"
            | "item-transferred"
            | "item-waiting"
            | "item-unwaited"
            | "item-proof"
            | "wave-declared"
            | "wave-renamed"
            | "wave-moved"
            | "wave-removed"
            | "series-proof"
            | "series-related"
            | "series-unrelated" => series::well_formed(self),
            kind if milestone::is_known_event_name(kind) => milestone::well_formed(self),
            _ => false,
        }
    }

    /// The entry this event amends, when it names one that can be resolved.
    pub(super) fn amend_target(&self) -> Option<AmendTarget> {
        self.target.as_deref().and_then(AmendTarget::parse)
    }

    /// Whether `file` names a journal artifact rather than arbitrary text.
    /// A claim on a name no artifact has is a claim on nothing.
    pub(super) fn artifact_file(&self) -> bool {
        self.file
            .as_deref()
            .is_some_and(|file| parse_artifact_name(file).is_some())
    }

    fn names_claim(&self) -> bool {
        self.claim_id.as_deref().is_some_and(valid_claim_id)
    }

    fn file_is_discussion(&self) -> bool {
        self.file.as_deref().is_some_and(|file| {
            parse_artifact_name(file)
                .is_some_and(|(_, _, kind)| kind == JournalKind::Discussion.as_str())
        })
    }
}

pub(super) fn valid_question_id(value: &str) -> bool {
    value.strip_prefix("q-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Every closure a `claim-released` event may declare. `promoted` is reserved
/// for the change that takes the artifact up and is never offered to a caller
/// releasing by hand; consumption ends a claim without an owner outcome at
/// all, so there is no `completed` here to invent one.
pub(super) const CLAIM_RELEASE_OUTCOMES: [&str; 4] = ["paused", "abandoned", "expired", "promoted"];

pub(super) fn valid_claim_id(value: &str) -> bool {
    prefixed_id(value, "claim-")
}

pub(super) fn valid_checkpoint_id(value: &str) -> bool {
    prefixed_id(value, "cp-")
}

pub(super) fn prefixed_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

pub(super) fn valid_digest(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The ledger's stage vocabulary, read back from an event. Artifact claims
/// record progress in the same words change claims do, so a reader moving
/// between the two stores is never asked to learn a second set.
pub(super) fn parse_claim_stage(value: &str) -> Option<ClaimStage> {
    [
        ClaimStage::Started,
        ClaimStage::SpecRead,
        ClaimStage::Implementing,
        ClaimStage::Verifying,
        ClaimStage::BlockedOn,
        ClaimStage::Snapshotted,
    ]
    .into_iter()
    .find(|stage| stage.as_str() == value)
}

pub(super) fn valid_evidence_id(value: &str) -> bool {
    prefixed_id(value, "evd-")
}

pub(super) const INITIAL_LATER_PARK_ID: &str = "kind:later";

pub(super) fn new_park_id() -> String {
    format!("prk-{}", ulid::Ulid::new().to_string().to_ascii_lowercase())
}

pub(super) fn valid_park_id(value: &str) -> bool {
    prefixed_id(value, "prk-")
}

pub(super) fn valid_unparks_target(value: &str) -> bool {
    value == INITIAL_LATER_PARK_ID
        || valid_park_id(value)
        || (value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(super) fn valid_position_id(value: &str) -> bool {
    value.strip_prefix("pos-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

pub(super) fn valid_question_options(values: &[String]) -> bool {
    let mut seen = HashSet::new();
    values.len() >= 2
        && values
            .iter()
            .all(|value| !value.trim().is_empty() && seen.insert(value.as_str()))
}

/// Who a question may be addressed to: a person, an open audience, or one
/// named delegate. Posing and delivering share this vocabulary so that a
/// delivery and the settle-by it is meant to satisfy are directly comparable —
/// a question waiting on one delegate and a delivery to another are the same
/// kind of value, and the mismatch is visible without translation.
pub(super) fn valid_audience(value: &str) -> bool {
    value == "person"
        || value == "anyone"
        || value
            .strip_prefix("delegate:")
            .is_some_and(|name| !name.trim().is_empty())
}

/// A capability name is a bare lowercase identifier, the same shape a topic
/// has, so markers read as one namespace rather than as free text.
pub(super) fn valid_capability_name(value: &str) -> bool {
    valid_topic(value)
}

pub(super) fn is_recognized_event_name(kind: &str) -> bool {
    matches!(
        kind,
        "log"
            | "handoff-linked"
            | "source-attach"
            | "note"
            | "verified"
            | "pinned"
            | "unpinned"
            | "published"
            | "position"
            | "evidence"
            | "consumed"
            | "reopened"
            | "parked"
            | "unparked"
            | "archived"
            | "unarchived"
            | "relocated"
            | "redacted"
            | "promoted"
            | "storage-intent"
            | "storage-completed"
            | "question"
            | "answer"
            | "suggestion"
            | "question-delivered"
            | "capability"
            | "correction"
            | "retraction"
            | "claim-set"
            | "claim-renewed"
            | "claim-stage"
            | "claim-released"
            | "checkpoint"
            | "lane-opened"
            | "lane-renewed"
            | "lane-closed"
            | "transition"
            | "workbench-opened"
            | "workbench-adopted"
            | "workbench-linked"
            | "workbench-closed"
            | "workbench-archived"
            | "workbench-unarchived"
            | "item-added"
            | "item-renamed"
            | "item-moved"
            | "item-dropped"
            | "item-done"
            | "item-reopened"
            | "item-linked"
            | "item-unlinked"
            | "item-sourced"
            | "item-unsourced"
            | "item-waved"
            | "item-unwaved"
            | "item-depended"
            | "item-undepended"
            | "item-split"
            | "item-transfer-pending"
            | "item-transferred"
            | "item-waiting"
            | "item-unwaited"
            | "item-proof"
            | "wave-declared"
            | "wave-renamed"
            | "wave-moved"
            | "wave-removed"
            | "series-proof"
            | "series-related"
            | "series-unrelated"
    ) || milestone::is_known_event_name(kind)
}

pub(super) fn event_message(event: &JournalEvent) -> String {
    match event.event.as_str() {
        "log" => event.message.clone().unwrap_or_default(),
        "note" => event
            .title
            .clone()
            .unwrap_or_else(|| "wrote artifact".into()),
        "evidence" => format!(
            "added evidence to {}{}",
            event.file.as_deref().unwrap_or_default(),
            event
                .title
                .as_deref()
                .map(|title| format!(": {title}"))
                .unwrap_or_default()
        ),
        "pinned" => format!(
            "pinned {}{}",
            event.file.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default()
        ),
        "unpinned" => format!("unpinned {}", event.file.as_deref().unwrap_or_default()),
        "published" => format!(
            "published {} at {}",
            event.file.as_deref().unwrap_or_default(),
            event.url.as_deref().unwrap_or_default()
        ),
        "verified" => format!(
            "verified {}{}{}{}",
            event.file.as_deref().unwrap_or_default(),
            event
                .verified_revision
                .as_deref()
                .map(|revision| format!(" at {revision}"))
                .unwrap_or_default(),
            event
                .verified_scope
                .as_deref()
                .and_then(|scope| scope.strip_prefix("fork:"))
                .map(|slug| format!(" in fork {slug}"))
                .unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|value| format!(": {value}"))
                .unwrap_or_default()
        ),
        "question" => format!(
            "asked {} [{}] ({}) on {}",
            event.question_id.as_deref().unwrap_or_default(),
            event.placement.as_deref().unwrap_or_default(),
            event.options.clone().unwrap_or_default().join(" | "),
            event.file.as_deref().unwrap_or_default(),
        ),
        "answer" => format!(
            "answered {} = {} on {}",
            event.question_id.as_deref().unwrap_or_default(),
            event.option.as_deref().unwrap_or_default(),
            event.file.as_deref().unwrap_or_default(),
        ),
        "question-delivered" => format!(
            "delivered {} to {} on {}{}",
            event.question_id.as_deref().unwrap_or_default(),
            event.delivered_to.as_deref().unwrap_or_default(),
            event.file.as_deref().unwrap_or_default(),
            event
                .handle
                .as_deref()
                .map(|handle| format!(" [{handle}]"))
                .unwrap_or_default()
        ),
        "capability" => format!(
            "capability {}{}",
            event.name.as_deref().unwrap_or_default(),
            event
                .revision
                .as_deref()
                .map(|revision| format!(" at {revision}"))
                .unwrap_or_default()
        ),
        "consumed" => format!(
            "consumed {} [{}]{}",
            event.file.as_deref().unwrap_or_default(),
            event.outcome.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        "reopened" => format!(
            "reopened {}: {}",
            event.file.as_deref().unwrap_or_default(),
            event.note.as_deref().unwrap_or_default()
        ),
        "parked" => format!(
            "parked {}{}",
            event.file.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        "unparked" => format!(
            "unparked {}{}",
            event.file.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        "transition" => format!(
            "transitioned {} -> {}{}",
            event.supersedes.as_deref().unwrap_or_default(),
            event.file.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|value| format!(": {value}"))
                .unwrap_or_default()
        ),
        "archived" => format!(
            "archived {}{}",
            event.file.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        "storage-intent" => format!(
            "storage intent {} {} → {}",
            event.storage_operation.as_deref().unwrap_or_default(),
            event.storage_source.as_deref().unwrap_or_default(),
            event.storage_destination.as_deref().unwrap_or_default()
        ),
        "storage-completed" => format!(
            "storage completed {} {}",
            event.storage_operation.as_deref().unwrap_or_default(),
            event.file.as_deref().unwrap_or_default()
        ),
        "unarchived" => format!("unarchived {}", event.file.as_deref().unwrap_or_default()),
        "relocated" => format!(
            "relocated {} to {}: {}",
            event.file.as_deref().unwrap_or_default(),
            event.storage_destination.as_deref().unwrap_or_default(),
            event.note.as_deref().unwrap_or_default()
        ),
        "redacted" => format!(
            "redacted {}: {}",
            event.file.as_deref().unwrap_or_default(),
            event.note.as_deref().unwrap_or_default()
        ),
        "promoted" => {
            let promotion = event.promotion.as_ref();
            format!(
                "promoted {} to change {} in repository {} ({})",
                event.file.as_deref().unwrap_or_default(),
                promotion.map_or("", |p| p.change_id.as_str()),
                promotion.map_or("", |p| p.repository_id.as_str()),
                promotion.map_or("", |p| p.basis.as_str()),
            )
        }
        "lane-opened" => format!(
            "lane opened [{}]{}{}{}",
            format_age(event.ttl_seconds.unwrap_or(DEFAULT_LANE_TTL)),
            event
                .scope
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|v| format!(" scope={}", v.join(",")))
                .unwrap_or_default(),
            event
                .lane_item
                .as_ref()
                .map(|item| format!(" item={item}"))
                .unwrap_or_default(),
            event
                .status
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        "lane-renewed" => format!(
            "lane renewed{}{}",
            event
                .ttl_seconds
                .map(|v| format!(" [{}]", format_age(v)))
                .unwrap_or_default(),
            event
                .status
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        "lane-closed" => format!(
            "lane closed [{}]{}",
            event.outcome.as_deref().unwrap_or_default(),
            event
                .note
                .as_deref()
                .map(|v| format!(": {v}"))
                .unwrap_or_default()
        ),
        kind if kind.starts_with("workbench-") => workbench::event_message(event),
        kind if kind.starts_with("milestone-") => milestone::event_message(event),
        kind if kind.starts_with("item-")
            || kind.starts_with("series-")
            || kind.starts_with("wave-") =>
        {
            series::event_message(event)
        }
        _ => String::new(),
    }
}

pub(super) fn render_event(event: &JournalEvent) -> String {
    let mut line = format!("- {}", event.ts);
    for identity in [event.harness(), event.session()].into_iter().flatten() {
        line.push(' ');
        line.push_str(identity);
    }
    line.push_str(&format!(" {}: {}", event.topic, event_message(event)));
    if event.event == "note" {
        if let Some(file) = &event.file {
            line.push_str(&format!(" ({file})"));
        }
    }
    if let Some(promoted_by) = &event.promoted_by {
        line.push_str(&format!(" [promoted by {promoted_by}]"));
    }
    line
}
