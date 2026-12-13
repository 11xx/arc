//! Mechanics for the cross-harness project journal.
//!
//! The ledger is authoritative and gating; the journal is advisory and
//! contextual. Artifacts stay freeform Markdown and remain readable and
//! writable by a tool-less agent; the append-only event log is versioned
//! JSONL (`journal-events/2` in `events.jsonl`; `journal-events/1` is still
//! read). `arc journal` only encodes
//! the invariants that drift in practice — directory resolution, timestamped
//! filenames, position identity and lifecycle, and journal event semantics.
//! It is a convenience and
//! correctness layer, never a gatekeeper, and it is intentionally decoupled
//! from the change ledger.
//!
//! Lanes are advisory occupancy announced through journal events. Their
//! liveness follows the owner's latest journal activity; they are never locks.

use crate::commands::Ctx;
use crate::config;
use crate::gitio;
use crate::model::{
    BlockerRef, ClaimStage, DisplacedClaim, JournalArtifactRef, JournalRefVia, PlanSource,
    PlannerIdentity,
};
use crate::perf::Counted;
use crate::replica::ReplicaIdentity;
use crate::state::{self, ChangeState, ClaimIdentity, ClaimState, StageProgress};
use crate::store::Store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

pub(crate) mod attachments;
pub(crate) mod deployment;
mod disposition;
pub(crate) mod guide_topics;
pub(crate) mod milestone;
mod page;
mod pins;
mod private_text;
mod reattribute;
mod reconcile;
pub(crate) use reconcile::recurrence;
pub(crate) mod relations;
pub(crate) mod series;
pub use series::ProofMode;
mod workbench;
pub(crate) use workbench::{
    copy_for_sandbox as copy_workbenches_for_sandbox, copy_open as copy_open_file,
    refuse_unreal_holding as refuse_unreal_workbench_holding, SandboxCopy as WorkbenchSandboxCopy,
    WorkbenchRow, HOLDING_DIR as WORKBENCH_DIR,
};

pub(crate) use pins::{pin_rows, render_pin_row, PinRow};

const JOURNAL_LOCK_DIR: &str = ".locks";
const JOURNAL_TRANSITION_LOCK: &str = "transition.lock";
const JOURNAL_EVENTS_LOCK: &str = "events.lock";

/// Where a provenance repair keeps the bytes it replaced. The name is fixed
/// so one repair always leaves the immediately previous log recoverable and
/// the backup never accumulates; `journal doctor` ignores it because it is
/// bookkeeping about the log rather than a record in it.
const PROVENANCE_BACKUP: &str = "events.jsonl.bak";

/// Where a provenance repair stages its replacement before publishing it.
/// Keeping the temporary inside a directory means a crash leaves a file no
/// reader or health check sees, and the replace itself is still one atomic
/// rename on the journal's own filesystem.
const REPAIR_STAGING_DIR: &str = ".repair-staging";

/// Serialize journal transitions whose preflight depends on current state.
/// The lock file persists, while the OS releases ownership with this handle,
/// so a crashed writer cannot strand the journal behind a stale marker.
pub(crate) struct JournalTransitionLock(File);

impl Drop for JournalTransitionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lock_journal_transition(dir: &Path) -> Result<JournalTransitionLock> {
    lock_journal_file(dir, JOURNAL_TRANSITION_LOCK, "transition")
}

// Transition callers acquire their state lock first, then this write lock.
// Append-only callers take only the write lock; no writer acquires in reverse.
fn lock_journal_events(dir: &Path) -> Result<JournalTransitionLock> {
    lock_journal_file(dir, JOURNAL_EVENTS_LOCK, "events")
}

fn lock_journal_file(dir: &Path, name: &str, purpose: &str) -> Result<JournalTransitionLock> {
    recover_journal_writes(dir)?;
    let lock = lock_journal_file_for_exchange(dir, name, purpose)?;
    ensure_exchange_settled(dir)?;
    check_event_tail(dir, &event_log_raw(dir)?)?;
    Ok(lock)
}

/// Exchange preparation and recovery own the locks while a transaction is pending.
fn lock_journal_file_for_exchange(
    dir: &Path,
    name: &str,
    purpose: &str,
) -> Result<JournalTransitionLock> {
    let lock_dir = dir.join(JOURNAL_LOCK_DIR);
    std::fs::create_dir_all(&lock_dir)
        .with_context(|| format!("cannot create journal lock dir {}", lock_dir.display()))?;
    let path = lock_dir.join(name);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open journal {purpose} lock {}", path.display()))?;
    crate::store::wait_for_lock(
        &file,
        &path,
        &format!("journal {purpose}"),
        crate::store::LOCK_TIMEOUT,
        crate::store::LockMode::Exclusive,
    )?;
    Ok(JournalTransitionLock(file))
}

/// Workspace-wide lock serializing prerequisite graph mutations across all
/// registered journals so concurrent `progress depend` writes (including
/// multi-hop N-project cycles with disjoint endpoints) cannot race past cycle
/// checks. Placed directly under `cfg.ai_home` (outside `journals/`) so it is
/// never mistaken for a project journal directory.
pub(super) fn lock_depend_graph(fallback_dir: &Path) -> Result<JournalTransitionLock> {
    let lock_parent = crate::config::load()
        .map(|cfg| cfg.ai_home)
        .unwrap_or_else(|_| fallback_dir.parent().unwrap_or(fallback_dir).to_path_buf());
    std::fs::create_dir_all(&lock_parent)
        .with_context(|| format!("cannot create lock parent {}", lock_parent.display()))?;
    let path = lock_parent.join(".arc-depend-graph.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open prerequisite graph lock {}", path.display()))?;
    crate::store::wait_for_lock(
        &file,
        &path,
        "prerequisite graph",
        crate::store::LOCK_TIMEOUT,
        crate::store::LockMode::Exclusive,
    )?;
    Ok(JournalTransitionLock(file))
}

/// Transition locks held by `arc begin` across source promotion and item
/// linking. When `--from-journal` and `--item` live in different journals,
/// both transition locks are acquired in canonical path order and kept until
/// both consumption and item linking finish so a concurrent `progress source`
/// edit cannot split promotion from attachment.
pub(crate) struct BeginTransitionLocks {
    source: Option<JournalTransitionLock>,
    item: Option<JournalTransitionLock>,
    same_journal: bool,
}

impl BeginTransitionLocks {
    pub(crate) fn source_lock(&self) -> Option<&JournalTransitionLock> {
        self.source.as_ref()
    }

    pub(crate) fn item_lock(&self) -> Option<&JournalTransitionLock> {
        if self.same_journal {
            self.source.as_ref()
        } else {
            self.item.as_ref()
        }
    }
}

pub(crate) fn lock_begin_transitions(
    ctx: &Ctx,
    from_journal: Option<&str>,
    has_item: bool,
) -> Result<BeginTransitionLocks> {
    let source_dir = from_journal
        .map(|reference| locate_artifact(ctx, reference).map(|loc| loc.hot))
        .transpose()?;
    let item_dir = has_item.then(|| resolve_dir(&ctx.cwd)).transpose()?;
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    match (source_dir, item_dir) {
        (None, None) => Ok(BeginTransitionLocks {
            source: None,
            item: None,
            same_journal: false,
        }),
        (Some(src), None) => Ok(BeginTransitionLocks {
            source: Some(lock_journal_transition(&src)?),
            item: None,
            same_journal: false,
        }),
        (None, Some(itm)) => Ok(BeginTransitionLocks {
            source: None,
            item: Some(lock_journal_transition(&itm)?),
            same_journal: false,
        }),
        (Some(src), Some(itm)) => {
            let src_key = canonical(&src);
            let itm_key = canonical(&itm);
            if src_key == itm_key {
                Ok(BeginTransitionLocks {
                    source: Some(lock_journal_transition(&src)?),
                    item: None,
                    same_journal: true,
                })
            } else if src_key < itm_key {
                let source = lock_journal_transition(&src)?;
                let item = lock_journal_transition(&itm)?;
                Ok(BeginTransitionLocks {
                    source: Some(source),
                    item: Some(item),
                    same_journal: false,
                })
            } else {
                let item = lock_journal_transition(&itm)?;
                let source = lock_journal_transition(&src)?;
                Ok(BeginTransitionLocks {
                    source: Some(source),
                    item: Some(item),
                    same_journal: false,
                })
            }
        }
    }
}

/// Closed set of artifact kinds. Malformed kinds are rejected by clap at
/// parse time, before anything is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum JournalKind {
    Note,
    Memory,
    Plan,
    Handoff,
    Review,
    Conclusion,
    Todo,
    Later,
    Discussion,
    Decision,
    Incident,
    FeatureRequest,
    Feedback,
}

impl JournalKind {
    fn as_str(self) -> &'static str {
        match self {
            JournalKind::Note => "note",
            JournalKind::Memory => "memory",
            JournalKind::Plan => "plan",
            JournalKind::Handoff => "handoff",
            JournalKind::Review => "review",
            JournalKind::Conclusion => "conclusion",
            JournalKind::Todo => "todo",
            JournalKind::Later => "later",
            JournalKind::Discussion => "discussion",
            JournalKind::Decision => "decision",
            JournalKind::Incident => "incident",
            JournalKind::FeatureRequest => "feature-request",
            JournalKind::Feedback => "feedback",
        }
    }
}

/// Where a feedback report belongs based on what caused the friction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeedbackRoute {
    /// Local Arc-managed tool or repository journal.
    Local,
    /// External or upstream tool issue or PR draft.
    Upstream,
    /// Operator attention or policy decision.
    Operator,
    /// Actionable follow-up suitable for delegation.
    Delegate,
}

impl FeedbackRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Upstream => "upstream",
            Self::Operator => "operator",
            Self::Delegate => "delegate",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "upstream" => Some(Self::Upstream),
            "operator" => Some(Self::Operator),
            "delegate" => Some(Self::Delegate),
            _ => None,
        }
    }
}

// Retirement is permanent: these compatibility tombstones never return to
// the active set. Removing one would make historical artifacts unknown again;
// new semantics get a new name.
const RETIRED_JOURNAL_KINDS: [&str; 3] = ["done", "inbox", "spec"];

/// Every kind an artifact name may carry. A progress series is written only
/// by `arc progress start`, so it is recognized here without being a kind any
/// journal verb writes.
fn recognized_journal_kinds() -> impl Iterator<Item = &'static str> {
    JournalKind::value_variants()
        .iter()
        .map(|kind| kind.as_str())
        .chain([series::KIND, milestone::KIND])
        .chain(RETIRED_JOURNAL_KINDS)
}

fn parse_journal_kind_filter(value: &str) -> Result<String, String> {
    if known_kind(value) {
        return Ok(value.to_string());
    }
    Err(format!(
        "unknown journal kind {value:?}; accepted values: {}",
        recognized_journal_kinds().collect::<Vec<_>>().join(", ")
    ))
}

/// Primary kinds that represent work waiting for a future session: they stay
/// in the main `journal open` queue until an explicit `journal consume`.
/// `discussion` is the actionable answer-owed kind: an open debate rides the
/// queue until someone resolves it.
const PRIMARY_ACTIONABLE_KINDS: [&str; 5] = ["todo", "handoff", "inbox", "plan", "discussion"];
const LATER_KIND: &str = "later";
const FEATURE_REQUEST_KIND: &str = "feature-request";
const FEEDBACK_KIND: &str = "feedback";

fn is_actionable_kind(kind: &str) -> bool {
    PRIMARY_ACTIONABLE_KINDS.contains(&kind)
        || kind == LATER_KIND
        || kind == FEATURE_REQUEST_KIND
        || kind == FEEDBACK_KIND
}

/// How a consumed artifact was discharged. Advisory vocabulary recorded in
/// the journal line; `done` covers the normal picked-up-and-finished path.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ConsumeOutcome {
    Done,
    Superseded,
    Discarded,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LaneOutcome {
    Done,
    Handoff,
    Abandoned,
    Expired,
}

/// The stances a position can record when the tool writes its first body line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PositionStance {
    For,
    Against,
    Amend,
}

impl PositionStance {
    fn as_str(self) -> &'static str {
        match self {
            Self::For => "for",
            Self::Against => "against",
            Self::Amend => "amend",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "for" => Some(Self::For),
            "against" => Some(Self::Against),
            "amend" => Some(Self::Amend),
            _ => None,
        }
    }
}

impl LaneOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Handoff => "handoff",
            Self::Abandoned => "abandoned",
            Self::Expired => "expired",
        }
    }
}

#[derive(Subcommand)]
pub enum LaneCmd {
    /// Open or replace an advisory work lane
    ///
    /// A lane's owner is the declared harness and session together, so both
    /// must be given. Opening replaces only that owner's own previous lane;
    /// another harness presenting the same session string keeps its lane.
    /// Liveness follows the owner's latest recorded activity by timestamp,
    /// whatever order records reached the log in; a spooled write promoted
    /// late never lowers it.
    /// Ownership checks and lane changes share the journal transition lock.
    Open {
        /// Kebab-case topic slug naming the lane
        topic: String,
        /// Journal topics this lane covers, so `journal open` can annotate
        /// the items another session is already holding
        #[arg(long)]
        scope: Option<String>,
        /// How long the lane stays live without activity (e.g. 30m, 2h)
        #[arg(long, default_value = "2h")]
        ttl: String,
        /// What the lane is currently doing, shown beside it
        #[arg(long)]
        status: Option<String>,
        /// Read the lane status from a file ('-' for stdin)
        #[arg(long, conflicts_with = "status")]
        status_file: Option<String>,
        /// Advisory arc-work-intent/1 JSON scoped to --item. See arc coordinate --help
        #[arg(long, requires = "item", value_name = "JSON")]
        intent: Option<String>,
        /// Progress series item this lane is working on (`<series>:<item>`),
        /// surfaced as an advisory pre-change claim on `arc progress`
        #[arg(long)]
        item: Option<String>,
    },
    /// Renew a lane owned by this harness and session.
    /// Recorded renewal requires both owner coordinates and compares them verbatim.
    /// Lane existence and ownership are checked before status input and again
    /// under the transition lock; opening and closure share that lock
    Renew {
        /// The lane to renew
        topic: String,
        /// Replace the liveness window (defaults to the lane's current one)
        #[arg(long)]
        ttl: Option<String>,
        /// Replace what the lane is currently doing
        #[arg(long)]
        status: Option<String>,
        /// Read the lane status from a file ('-' for stdin)
        #[arg(long, conflicts_with = "status")]
        status_file: Option<String>,
    },
    /// Close a lane
    ///
    /// A live lane closes only for the owning harness and session; a stale
    /// one closes for anyone with `--outcome expired`. Recorded closure requires
    /// both owner coordinates; foreign expiry is checked at the event timestamp.
    /// Ownership checks and lane changes share the journal transition lock.
    Close {
        /// The lane to close
        topic: String,
        /// How the lane ended
        #[arg(long, value_enum, default_value = "done")]
        outcome: LaneOutcome,
        /// Free-text detail recorded with the closure
        #[arg(long)]
        note: Option<String>,
    },
    /// List current live and stale lanes
    /// Records no events; ledger reads do not require a parseable append policy.
    List {
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
}

impl ConsumeOutcome {
    fn as_str(self) -> &'static str {
        match self {
            ConsumeOutcome::Done => "done",
            ConsumeOutcome::Superseded => "superseded",
            ConsumeOutcome::Discarded => "discarded",
        }
    }
}

/// Where an item came from, when it was distilled out of something rather
/// than authored here: a recorded session, or an item a person left in an
/// external intake.
///
/// The coordinate only. Transcript text, item bodies, credentials, and
/// content digests are deliberately outside the shape: the journal records
/// where evidence lives, never a copy of it. The two kinds share no field, so
/// the fields a recorded reference carries say which kind it is.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum SourceRef {
    Session(SessionSource),
    Intake(IntakeSource),
}

/// A recorded session an item was read out of.
///
/// `harness` and `session` name the recording and `ts` the moment inside it
/// the item was read out of. `turn`, `schema`, and `coverage` are recorded
/// only when an emitter supplies them, and none of them is inferred from the
/// fields that are present — a turn reference invented from a timestamp would
/// point at nothing.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct SessionSource {
    harness: String,
    session: String,
    ts: String,
    /// The turn's native ordinal within the recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<u64>,
    /// The emitter's own schema identifier for the record that was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema: Option<String>,
    /// How complete the evidence behind the item was, in the emitter's
    /// vocabulary. Absent means the emitter said nothing, never "complete".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coverage: Option<String>,
}

/// An item in an external intake: the intake's name and the item's ID there.
///
/// It names what an entry was made from, never who made it. The session that
/// files the entry is recorded as its writer, as for any write, so the same
/// item filed by any session is the same source.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct IntakeSource {
    intake: String,
    item: String,
}

/// The fields a session `--source` spec accepts, in the order it renders them.
const SESSION_FIELDS: [&str; 6] = ["harness", "session", "ts", "turn", "schema", "coverage"];

/// The fields an intake `--source` spec accepts, in the order it renders them.
const INTAKE_FIELDS: [&str; 2] = ["intake", "item"];

/// The longest intake item ID, in bytes.
const INTAKE_ITEM_MAX_BYTES: usize = 128;

/// The longest intake name, in bytes.
const INTAKE_NAME_MAX_BYTES: usize = 32;

/// Whether `name` is an intake name: `[a-z][a-z0-9-]{0,31}`.
pub(crate) fn valid_intake_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= INTAKE_NAME_MAX_BYTES
        && chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The disposition of an item a caller judged to need no work at all.
const NO_ACTION: &str = "no-action";

const SOURCE_SCHEMA: &str = "journal-source/2";

impl SourceRef {
    /// Read the space-separated `key=value` spec.
    ///
    /// The vocabulary is closed and every refusal happens here, before a write
    /// touches the journal: a spec accepted loosely records a coordinate that
    /// resolves to nothing, which is worse than no source reference at all.
    /// Any intake field makes the spec an intake source, which then admits no
    /// session field.
    fn parse(spec: &str) -> Result<Self> {
        let fields_help = format!(
            "{}; or {}",
            SESSION_FIELDS.join(", "),
            INTAKE_FIELDS.join(", ")
        );
        let mut fields: HashMap<&str, &str> = HashMap::new();
        for pair in spec.split_whitespace() {
            let Some((key, value)) = pair.split_once('=') else {
                bail!("source field {pair:?} is not key=value (fields: {fields_help})");
            };
            if !SESSION_FIELDS.contains(&key) && !INTAKE_FIELDS.contains(&key) {
                bail!("unknown source field {key:?} (fields: {fields_help})");
            }
            if value.is_empty() {
                bail!("source field {key} has no value");
            }
            if fields.insert(key, value).is_some() {
                bail!("source field {key} is given twice");
            }
        }
        if INTAKE_FIELDS.iter().any(|key| fields.contains_key(key)) {
            if let Some(key) = SESSION_FIELDS.iter().find(|key| fields.contains_key(*key)) {
                bail!(
                    "source field {key} names a session; an intake source takes only intake= and item="
                );
            }
            let required = |key: &str| -> Result<&str> {
                fields
                    .get(key)
                    .copied()
                    .with_context(|| format!("intake source needs {key}= (required: intake, item)"))
            };
            return IntakeSource::new(required("intake")?, required("item")?).map(Self::Intake);
        }
        let required = |key: &str| -> Result<String> {
            fields
                .get(key)
                .map(|value| (*value).to_string())
                .with_context(|| format!("source needs {key}= (required: harness, session, ts)"))
        };
        let harness = required("harness")?;
        let session = required("session")?;
        let ts = required("ts")?;
        if DateTime::parse_from_rfc3339(&ts).is_err() {
            bail!("source ts {ts:?} is not an RFC 3339 timestamp");
        }
        let turn = match fields.get("turn") {
            Some(value) => Some(
                value
                    .parse::<u64>()
                    .with_context(|| format!("source turn {value:?} is not a whole number"))?,
            ),
            None => None,
        };
        Ok(Self::Session(SessionSource {
            harness,
            session,
            ts,
            turn,
            schema: fields.get("schema").map(|value| (*value).to_string()),
            coverage: fields.get("coverage").map(|value| (*value).to_string()),
        }))
    }

    /// The spec that would record this reference again, so what a reader sees
    /// and what a writer types share one grammar.
    fn spec(&self) -> String {
        let source = match self {
            Self::Session(source) => source,
            Self::Intake(source) => {
                return format!("intake={} item={}", source.intake, source.item)
            }
        };
        let mut parts = vec![
            format!("harness={}", source.harness),
            format!("session={}", source.session),
            format!("ts={}", source.ts),
        ];
        if let Some(turn) = source.turn {
            parts.push(format!("turn={turn}"));
        }
        if let Some(schema) = &source.schema {
            parts.push(format!("schema={schema}"));
        }
        if let Some(coverage) = &source.coverage {
            parts.push(format!("coverage={coverage}"));
        }
        parts.join(" ")
    }

    /// Whether a recorded reference still names something. The journal is
    /// hand-writable, so an event carrying an unusable coordinate is reported
    /// by `journal doctor` rather than worked around by every derived view.
    fn well_formed(&self) -> bool {
        match self {
            Self::Session(source) => {
                !source.harness.trim().is_empty()
                    && !source.session.trim().is_empty()
                    && DateTime::parse_from_rfc3339(&source.ts).is_ok()
            }
            Self::Intake(source) => IntakeSource::new(&source.intake, &source.item).is_ok(),
        }
    }

    /// The stable portion of a source. Timestamp, turn and coverage describe
    /// a reading of a session and do not participate in item identity.
    fn origin(&self) -> (&'static str, &str, &str) {
        match self {
            Self::Session(source) => ("session", &source.harness, &source.session),
            Self::Intake(source) => ("intake", &source.intake, &source.item),
        }
    }

    /// The harness and session of a recorded-session source. An intake item
    /// names no session, so anything keyed by session passes it by.
    fn recording(&self) -> Option<(&str, &str)> {
        match self {
            Self::Session(source) => Some((&source.harness, &source.session)),
            Self::Intake(_) => None,
        }
    }
}

impl IntakeSource {
    /// An intake item, refused unless the intake is a name and the item one
    /// bounded token.
    fn new(intake: &str, item: &str) -> Result<Self> {
        if !valid_intake_name(intake) {
            bail!("intake {intake:?} is not a name matching [a-z][a-z0-9-]{{0,31}}");
        }
        if item.is_empty() || item.chars().any(char::is_whitespace) {
            bail!("intake item {item:?} must be one token with no whitespace");
        }
        if item.len() > INTAKE_ITEM_MAX_BYTES {
            bail!("intake item ID is longer than {INTAKE_ITEM_MAX_BYTES} bytes");
        }
        Ok(Self {
            intake: intake.to_string(),
            item: item.to_string(),
        })
    }
}

/// The source coordinate a write may declare.
///
/// A key names one item inside a source, so it is refused without the source
/// it indexes into rather than recorded as a bare label.
#[derive(clap::Args, Clone)]
pub struct SourceArgs {
    /// What this item was distilled from, as space-separated `key=value`
    /// pairs naming either a recorded session or an intake item. A session
    /// needs `harness=<name> session=<id> ts=<rfc3339>`, with `turn=<n>`,
    /// `schema=<name>`, and `coverage=<state>` recorded only when supplied.
    /// An intake item is exactly `intake=<name> item=<id>`: a name matching
    /// `[a-z][a-z0-9-]{0,31}` and one token of at most 128 bytes. The two
    /// forms never mix. No transcript text or item body enters the journal
    #[arg(long, value_name = "SPEC")]
    pub source: Option<String>,
    /// One nonempty token without whitespace or controls naming an item
    /// inside that source. A later write under
    /// the same key records nothing and reports the existing item's
    /// disposition instead. The source half of that identity is the harness
    /// and session for a recorded session, and the intake and item for an
    /// intake item, whichever session writes
    #[arg(long, value_name = "KEY", requires = "source")]
    pub item_key: Option<String>,
}

/// The arguments every kind-writing verb takes. `note --kind <k>` and the
/// kind's own subcommand are the same write; the subcommand exists so the
/// closed set is legible from `arc journal --help` rather than from a flag's
/// value enum.
#[derive(clap::Args)]
pub struct KindWrite {
    /// Kebab-case topic slug
    pub topic: String,
    /// Body source: a file path, or '-' for stdin (written verbatim)
    #[arg(long)]
    pub body_file: Option<String>,
    /// Title for the `# <title>` heading; refuses if the body already opens
    /// with an H1 (`# `); a body opening on prose is otherwise headed from the
    /// topic slug
    #[arg(long)]
    pub title: Option<String>,
    /// Scaffold template around the body (.arc/templates/<name>.md or a
    /// built-in: sol-low, sol-high, reviewer, bounded, discussion, feedback).
    /// The body takes the place of the template's `{{body}}` line, or follows
    /// a template without one; a heading the body opens with stays the
    /// artifact's first line
    #[arg(long, conflicts_with = "no_scaffold")]
    pub scaffold: Option<String>,
    /// Record the body alone, without the kind's default scaffold
    #[arg(long)]
    pub no_scaffold: bool,
    #[command(flatten)]
    pub source: SourceArgs,
    /// Write to the repository-local outbox instead of the journal, for a
    /// caller that cannot reach the journal directory. `arc journal spool
    /// --promote` files it later, keeping this write's identity. Cleanup
    /// ownership is optional; an unrecorded owner keeps the checkout
    #[arg(long)]
    pub spool: bool,
    /// Planner identity for a plan artifact; repeat once per planner. Each
    /// value is a one-line JSON object whose only fields are `actor`,
    /// `harness`, `session`, and `model`, each a nonempty string or null. An
    /// absent or null field records nothing, and at least one field must be
    /// a string. Effort is not a field: it rides in `model` as
    /// `<model>#<effort>`. Values join the body's `planned-by:` headers;
    /// omitted, a plan records those headers, or else the invoking identity.
    /// A planner it records with a placeholder harness, session, actor or
    /// model, or a session id as its model, refuses: omit the field
    #[arg(
        long = "planned-by",
        value_name = "JSON",
        conflicts_with = "no_planner"
    )]
    pub planned_by: Vec<String>,
    /// Preserve unknown planner authorship when transporting a plan.
    #[arg(long, conflicts_with = "planned_by")]
    pub no_planner: bool,
    /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
    /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable.
    /// Source paths are never written into the artifact or event log
    #[arg(long = "attach", value_name = "FILE")]
    pub attach: Vec<PathBuf>,
}

#[derive(Subcommand)]
pub enum JournalCmd {
    /// Print the resolved journal directory (creates nothing)
    ///
    /// Use it when a filesystem path is required. To read an artifact whose
    /// filename is known, `arc journal show <file.md>` needs no path, and
    /// searching the filesystem for the name is never the way to find it.
    ///
    /// Directory precedence and stable anchors: `arc guide journal-resolution`.
    /// `arc journal bind [<dir>]` creates a durable project outside Git.
    /// ARC_JOURNAL_DIR selects a directory; writes under it record no binding.
    /// Records no events; ledger reads do not require a parseable append policy.
    Dir {
        /// Print the cold sibling archive directory
        #[arg(long)]
        archive: bool,
        /// Explain the resolution source and stable anchor
        #[arg(long)]
        explain: bool,
    },
    /// Create and record a durable journal binding for a directory outside Git
    ///
    /// Prints <ai-home>/journals/<directory-path-slug>. The directory must exist
    /// and must be outside arc's home and every journal. Git repositories,
    /// including those with no commits, already imply a journal and refuse.
    /// Existing bindings and configured journal scopes refuse with their path.
    /// ARC_JOURNAL_DIR writes do not record bindings; use bind without the
    /// override to establish a durable project. --global is not supported.
    Bind {
        /// Directory to bind (defaults to the current directory)
        dir: Option<PathBuf>,
    },
    /// Check the journal for malformed or stale state (read-only)
    ///
    /// Exits 0 when the journal is clean or carries only advice, and 1 when it
    /// reports a problem. A journal that cannot be read at all also exits 1,
    /// with the error on stderr and no report; a usage error exits 2.
    /// Question state and corrections follow event-log append order.
    /// Transition checks include complete successor publication evidence and
    /// source retirement, with both hot and archived bodies considered. Position
    /// and evidence blocks are matched to their typed events for every artifact
    /// kind in both storage tiers. A missing half, ambiguous keyed evidence
    /// receipt or mismatch with the recorded payload is a problem. Indented
    /// code and unrecorded fenced entry examples are prose; recorded position,
    /// evidence, question, and answer markers terminate an open fence, and a
    /// heading repeating an entry ID already met is a quotation.
    /// Records no events; ledger reads do not require a parseable append policy.
    Doctor {
        /// Emit JSON with the journal dir, the problems, and the advice
        #[arg(long)]
        json: bool,
    },
    /// List journal writes parked in the repository-local outbox, for a
    /// caller that could not reach the journal directory. Unrecorded cleanup
    /// ownership keeps the checkout after promotion
    Spool {
        /// File each spooled write into the journal, oldest first, keeping
        /// the identity and timestamp it was spooled with and naming this caller
        /// as its promoter. A conflicting source key leaves the spooled write
        /// in the outbox. Events replay at their promotion append positions
        #[arg(long)]
        promote: bool,
    },
    /// Write a timestamped artifact and append its journal line
    Note {
        #[command(flatten)]
        write: KindWrite,
        /// Artifact kind (closed set). Defaults to `note`; every other kind
        /// has its own subcommand above, which is the same write said
        /// plainly. `discussion` is the exception and has none: a discussion
        /// is argued and read far more often than created, so its verbs are
        /// `position`, `question`, `answer` and the `discussion` summary, and
        /// `--kind discussion` stays the way to open one. It also brings the
        /// `discussion` scaffold unless told otherwise, which puts the body
        /// under `## The question` and ends on `## Positions`, so every
        /// position appended follows that heading
        #[arg(long, value_enum, default_value = "note")]
        kind: JournalKind,
    },
    /// File a proposal nobody is building yet
    FeatureRequest {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record work waiting for a session
    Todo {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Hand an unfinished thread to the next session
    Handoff {
        #[command(flatten)]
        write: KindWrite,
        /// Prepend a `## State` section read from the repository: branch,
        /// head, distance from the change's target, dirty or clean, the
        /// worktree, the change and its claim, open queue depth, and the
        /// installed build. Refused outside a Git repository
        #[arg(long)]
        derive: bool,
        /// Name the checkpoint this handoff stops at: a line naming it and
        /// its revision is added to the body. Refused when this repository
        /// records no checkpoint by that name, and with `--global`
        #[arg(long, value_name = "NAME")]
        checkpoint: Option<String>,
    },
    /// Record a plan before it becomes work
    Plan {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record what a piece of work concluded
    Conclusion {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record a settled decision, which is what resolves a discussion
    Decision {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record something that went wrong in the running of work, not in the
    /// code, so a decision's revisit trigger can fire on evidence
    Incident {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record a durable fact, surfaced by `catchup` every session.
    /// --global selects the operator journal; bodies are read with show.
    Memory {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Park a proposal that is real but not now
    Later {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record a review performed outside the ledger
    Review {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Record tool or workflow friction observed in this project
    Feedback {
        #[command(flatten)]
        write: KindWrite,
    },
    /// Append a log-only journal line (no artifact file is created).
    /// Prepared appends and promotions recover before writing; unprepared
    /// torn trailing lines refuse with a command preserving their bytes.
    /// With `--source --item-key --outcome no-action` the line is the standing
    /// answer that this source item needs no work, so a later scan of the same
    /// session is answered without an artifact entering any queue
    Log {
        /// Kebab-case topic slug
        topic: String,
        /// Free-text journal message
        message: String,
        #[command(flatten)]
        source: SourceArgs,
        /// Record this source item as needing no work at all. `no-action` is
        /// the only outcome a log line can carry: every other disposition
        /// belongs to an artifact
        #[arg(long, value_parser = [NO_ACTION], requires = "item_key")]
        outcome: Option<String>,
        /// Write to the repository-local outbox instead of the journal, for a
        /// caller that cannot reach the journal directory. Cleanup ownership is
        /// optional; an unrecorded owner keeps the checkout
        #[arg(long)]
        spool: bool,
    },
    /// Record a further source of an existing artifact: another recorded
    /// session, or an intake item. One item may be evidenced by several
    /// sources; this appends the extra coordinate as an event and never
    /// touches the artifact's body
    SourceAttach {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Source to attach, in the `--source` grammar of the write verbs:
        /// `harness=<name> session=<id> ts=<rfc3339>` with optional `turn=`,
        /// `schema=` and `coverage=`, or `intake=<name> item=<id>`
        #[arg(long, value_name = "SPEC")]
        source: String,
        /// This caller's key for the item inside that source
        #[arg(long, value_name = "KEY")]
        item_key: Option<String>,
    },
    /// What one recorded session, or one intake item, already produced here:
    /// every item key filed against it, its disposition, the artifact when
    /// one exists, and the events behind it (journal-source/2). Typed links
    /// include their recorded writer and withdrawals. Evidence events
    /// identify the block and its writer separately from the source. This is what
    /// makes a repeated scan cheap — an item already filed, discharged, or
    /// judged to need no action answers for itself instead of being
    /// distilled again. Name a recording with `--harness` and `--session`,
    /// or an intake item with `--intake` and `--item`.
    /// Records no events; ledger reads do not require a parseable append policy.
    #[command(group(
        clap::ArgGroup::new("origin")
            .required(true)
            .args(["harness", "intake"])
    ))]
    Source {
        /// The recording's harness, as the source reference recorded it
        #[arg(long, requires = "session")]
        harness: Option<String>,
        /// The native session id, as the source reference recorded it
        #[arg(long, requires = "harness")]
        session: Option<String>,
        /// The intake's name, as `--source intake=<name>` recorded it
        #[arg(long, requires = "item", conflicts_with_all = ["harness", "session"])]
        intake: Option<String>,
        /// The intake item's ID, as `--source item=<id>` recorded it
        #[arg(long, requires = "intake", conflicts_with_all = ["harness", "session"])]
        item: Option<String>,
        /// Report only this item key
        #[arg(long, value_name = "KEY")]
        item_key: Option<String>,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Compare local filings, pickup, delivery evidence and gaps (arc-journal-reconcile/1)
    ///
    /// Reads one journal and its local ledger. Select the operator journal explicitly
    /// with --global. The default covers live unpinned work including feedback.
    /// Use --scope actionable for a historical cohort, or --scope all to include
    /// references. Bounds and kinds filter before counting. An exact file is
    /// compared with current work but counts only itself. Pending transitions and
    /// up to 20 possible lost follow-ups sit outside the current queue counts.
    ///
    /// Recorded lineage, citations, promotions and waits retain their own standing.
    /// Exact nonblank bytes, brief digests, plan slices and keyed origins suggest
    /// overlap. A shared topic or effective title is only a search hint. Counts of
    /// pickup outcomes can overlap across slices. A landing or a recorded done
    /// outcome alone establishes neither full coverage, acceptance nor deployment.
    /// Probe results bind their own briefs and revisions. Staleness follows filed
    /// activity, independently of handoff age, verification and lease expiry.
    /// Gaps mean partial observations. No foreign ledger or registry is consulted.
    /// For a non-Git binding outside the project slug, set ARC_JOURNAL_DIR.
    ///
    /// --history expands one file, typed entry or exact change/event pair,
    /// including archived records and withdrawn links. It skips cohort overlap.
    /// Each expansion lists up to 20 direct links, artifacts, changes and topic
    /// hints, 20 recent records per file and 20 kept facts and cited events per
    /// change. Excerpts quote the first 1024 characters. Follow inspect commands
    /// for complete reasoning and check whether stated conditions still hold.
    /// A declared hypothesis or citation is unverified. A changed target
    /// preserves the original judgment without establishing its current scope.
    /// A standing distinct link to a whole file excludes only that pair from
    /// comparisons while both bodies match. Larger groups name excluded pairs.
    Reconcile(reconcile::Options),
    /// Filed artifacts grouped by their writing session, with source references,
    /// changes that took them up, and consumption outcomes (arc-journal-filed/1).
    /// Direct writes and published transition successors retain their original writers,
    /// including imported and spool-promoted artifacts. Successors name the
    /// artifact they supersede. A successor must carry its supersedes link and
    /// match the complete staged body or have its source's recorded retirement.
    /// Unverified intents are omitted; journal doctor reports pending transitions.
    /// Each item counts appended evidence and lists typed relations in JSON,
    /// including withdrawals. Open actionable
    /// items are stale after the threshold of recorded inactivity; active
    /// claims and evidence suppress staleness, and a pinned item is never stale. Plain reads record no activity.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Ledger discovery or access errors prevent reporting fates and counts.
    /// The operator journal and projects outside Git can report journal evidence alone.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON sessions retain raw models with model_recorded: false when no model
    /// is recorded; valid models omit the flag.
    Filed {
        /// Filter by an exact writing or source session id, only when explicitly typed
        #[arg(long)]
        session: Option<String>,
        /// Mark open actionable items stale beyond this many days
        #[arg(long, default_value = "14")]
        stale: u64,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Add a position block to an artifact and emit a typed `position` event.
    /// `--stance` writes the `Position: for | against | amend` line above the
    /// body; without it, the body can provide that line itself.
    /// Use `arc journal position <file> --body-file - --question <id> --option
    /// <opt>` to argue under one branch of an open question instead of
    /// unconditionally. Target availability is checked before reading the body
    /// and again under the transition lock
    Position {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Position or item this answers: a position ID, legacy timestamp, or
        /// item slug. Quote the claim answered on the line below the stance
        #[arg(long = "ref")]
        reference: Option<String>,
        /// Body source: a file path, or '-' for stdin (the position argument,
        /// written verbatim below a tool-computed `### Position` heading).
        #[arg(long)]
        body_file: String,
        /// Stance to write above the body and record on the typed event. Omit
        /// this when the body already opens with its own `Position:` line.
        #[arg(long, value_enum)]
        stance: Option<PositionStance>,
        /// Argue under one option of an open question, rather than
        /// unconditionally. Pass the question ID; `--option` names the branch
        #[arg(long)]
        question: Option<String>,
        /// The option this position argues under; requires `--question`
        #[arg(long)]
        option: Option<String>,
        /// Explicitly append to an unresolved discussion in cold storage.
        #[arg(long)]
        archived: bool,
        /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
        /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable
        #[arg(long = "attach", value_name = "FILE")]
        attach: Vec<PathBuf>,
    },
    /// Append an evidence block to a live artifact of any kind and emit a typed
    /// `evidence` event. Use it to add a finding, an option, or a revised
    /// section to a todo, feature request, plan, or other live item instead of
    /// filing a successor. The block is append-only, states no stance, and
    /// never enters a stance tally: argue a discussion with `arc journal
    /// position`, and replace a recorded field with `arc journal correct`. A
    /// consumed artifact refuses; file a successor. `show` prints the block,
    /// `filed` counts it per item, and it is recorded activity, so it keeps an
    /// open item from going stale. Structural position headings in the body
    /// refuse; fenced and indented examples are prose. Target availability is
    /// checked before reading the body and again under the transition lock.
    /// Evidence cannot be appended in cold storage;
    /// use `journal unarchive` before appending. `append` names the same
    /// command for a living document that grows by sections.
    ///
    /// A source records provenance separately from the writer. Add an item key
    /// for a recoverable append. The receipt names the original artifact,
    /// disposition and evidence ID even on a different target or after archive.
    /// Retries compare the trimmed title, published body (final newlines
    /// normalized) and ordered attachments. Generated image labels use their
    /// order so identical bytes can be supplied under a different filename.
    /// A mismatch refuses. Earlier filings
    /// and legacy records answer with their existing disposition without
    /// comparing payloads. Keyed evidence refuses unrecorded evidence blocks
    /// and embedded structural entry headings. Without a key each submission
    /// appends a new block.
    ///
    /// --relation binds a reason to --ref FILE[#ENTRY] with the whole target
    /// --basis from journal reconcile, or to an exact local --cite-change and --cite-event,
    /// or both. Partial fulfillment requires --portion and --residual FILE.
    /// Targets and residuals can be archived or consumed. Only the receiving
    /// artifact must be live and hot. Declare an actor or harness and session.
    /// The complete link participates in retry identity. Withdraw by evidence
    /// ID with journal retract, even after archival. No link settles a question,
    /// closes work or grants permission. Inspect either end with journal
    /// reconcile FILE --history. Local references accompany journal exports.
    #[command(visible_alias = "append")]
    Evidence {
        #[command(flatten)]
        link: Box<relations::Options>,
        /// Declare applicability or record a witnessed deployment for one series item.
        /// See `arc guide settlement` for JSON fields, identity and withdrawal rules.
        #[arg(long, value_name = "JSON", conflicts_with = "relation")]
        deployment: Option<String>,
        #[command(flatten)]
        source: SourceArgs,
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Body source: a file path, or '-' for stdin (written verbatim below
        /// a tool-computed `### Evidence` heading). Optional when `--attach` is given
        #[arg(long, required_unless_present = "attach")]
        body_file: Option<String>,
        /// One line naming the block, written after the heading's writer and
        /// time and recorded on the event; a rendered page and its contents
        /// use it in place of "Evidence". `journal correct --target <evd-id>
        /// --field title` amends it
        #[arg(long)]
        title: Option<String>,
        /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
        /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable
        #[arg(long = "attach", value_name = "FILE")]
        attach: Vec<PathBuf>,
    },
    /// Record that an artifact was checked against the project's source at the
    /// current anchor revision. The revision is omitted when the anchor has no
    /// Git head; the stamp appears on the open queue until the artifact is
    /// consumed or the anchor moves.
    Verified {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Optional context for what the source check established
        #[arg(long)]
        note: Option<String>,
    },
    /// Pin an artifact as a standing reference and emit a typed `pinned`
    /// event. A pin is a fact about an artifact of any kind, consumed or not,
    /// so a research note, a finished plan, or a discussion can each be one.
    /// `catchup` lists pins first; a pinned artifact never enters `open` or
    /// the queues read from it, is never stale in `filed`, is skipped by
    /// `archive --consumed`, and refuses `archive` and `relocate` until
    /// unpinned. The artifact must be in hot storage. Pinning again with the
    /// recorded reason and guide name writes nothing. `--guide` gives the
    /// pin a run-time guide route; see `arc guide guide-topics`. Omitting
    /// `--guide` preserves an existing guide name
    Pin {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// One line saying why the artifact stays visible
        #[arg(long)]
        reason: Option<String>,
        /// Kebab-case guide topic, distinct from built-in topics and command routes
        #[arg(long, value_name = "TOPIC")]
        guide: Option<String>,
    },
    /// Remove an artifact's pin and emit a typed `unpinned` event, returning
    /// an actionable artifact to the queues and removing its run-time guide
    /// route, if any. An artifact that is not pinned refuses
    Unpin {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
    },
    /// List pinned artifacts, most recently active first: title, reason, the
    /// count of appended blocks and the newest one, and storage when the body
    /// is not hot, and the published copy (arc-journal-pins/1). `--global`
    /// lists the operator journal's pins; `arc workspace pins` lists every
    /// project's.
    /// Records no events; ledger reads do not require a parseable append policy.
    Pins {
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Render an artifact as a standalone HTML page for reading away from
    /// the terminal: its title as corrected, its body, every appended block
    /// under its title, and a table of contents, which a narrow screen shows
    /// folded when it has more than eight entries. The page has no scripts and
    /// sends no referrer; raw HTML shows as code, links keep only http(s),
    /// mailto and in-page anchors, and images load over https or from verified
    /// journal attachments (`attachments/<sha256>.<ext>`) embedded inline as
    /// `data:` raster image URIs. Missing or corrupt attachments degrade to an
    /// escaped notice and warn on stderr. An
    /// artifact address in the text links to that artifact's published copy,
    /// or to its block on this page. A home-directory path, a path under a
    /// directory arc knows is local, a private, shared or link-local address,
    /// or a private host name refuses, naming each; `--strip-private`
    /// replaces them in the page (and strips embedded image metadata) and
    /// `--keep-private` renders them as written. This includes embedded image
    /// metadata, withdrawal reasons, and published destinations.
    /// Stripping a private destination leaves the citation as text.
    /// Reads the address forms `show` takes. Several addresses
    /// render in one run with `--json`, which reads each journal's event log
    /// once; an address that fails is reported in its entry and the rest
    /// still render, exiting 16.
    /// Records no events; ledger reads do not require a parseable append policy.
    Render {
        /// Artifact address: a filename, `<project>::<file>`,
        /// `<journal-dir>::<file>`, or a topic for its newest live artifact.
        /// Several need `--json`
        #[arg(required = true, value_name = "ADDRESS")]
        addresses: Vec<String>,
        /// Write the output to this file instead of stdout. Rendering to the
        /// same path each time lets a publisher that maps paths to copies
        /// update the same one
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Replace each private stretch with a placeholder naming its kind,
        /// in the page only, instead of refusing
        #[arg(long, conflicts_with = "keep_private")]
        strip_private: bool,
        /// Render private text as written, for a page that stays on its
        /// owner's network. The count still shows on stderr and in `--json`
        #[arg(long)]
        keep_private: bool,
        /// Only the page's markup (header, contents and text) for a host page
        /// that supplies the document, the stylesheet and a footer. Carries
        /// no render date, so the same journal gives the same bytes
        #[arg(long)]
        fragment: bool,
        /// One `arc-journal-render/1` document: the stylesheet once, then per
        /// address its journal, file, title, kind, block count, the sha256
        /// and length of the body as read, private stretches found,
        /// published URL and HTML, or the error that stopped it
        #[arg(long)]
        json: bool,
    },
    /// Record where a rendered copy of an artifact lives and emit a typed
    /// `published` event; the latest one is in force. `render`, `pins` and
    /// `catchup` print it, and an address of this artifact in another page
    /// links to it. Arc publishes nothing and never fetches the URL. The body
    /// may be hot or archived; recording the URL in force writes nothing
    Published {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The http(s) URL the publisher returned
        #[arg(long)]
        url: String,
    },
    /// Pose a question on a discussion that only a person can settle, and emit
    /// a typed `question` event. Placement is the design: `opening` is answered
    /// before any position is filed, so everyone argues from the same premise;
    /// `closing` is answered once the argument is in. There is no mid-argument
    /// placement — a question that blocks halfway makes the caller watch a run
    /// they delegated. Argue a closing question on both sides first, with
    /// `arc journal position <file> --body-file - --question <id> --option
    /// <opt>`. Pose one with `arc journal question <file> --placement
    /// opening|closing --option A --option B --body-file -`
    Question {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// When it is answered: `opening` settles a premise before any
        /// position is filed; `closing` settles a choice the argument raised.
        /// There is deliberately no mid-argument placement
        #[arg(long, value_parser = ["opening", "closing"])]
        placement: String,
        /// An answer the question offers; repeat for each. Two or more
        #[arg(long = "option", required = true)]
        options: Vec<String>,
        /// Body source: a file path, or '-' for stdin (what the question asks,
        /// written verbatim below a tool-computed `### Question` heading)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
        /// Who may settle it: `person` (the default, what the prose always
        /// meant), `anyone`, or `delegate` with --delegate <name>. A question
        /// marks what this session should not settle alone, not that no
        /// model may answer — an operator who delegated the call names the
        /// delegate
        #[arg(long, value_parser = ["person", "anyone", "delegate"])]
        settle_by: Option<String>,
        /// Settle-by delegate, as the name allowed to answer (use with
        /// --settle-by delegate)
        #[arg(long, requires = "settle_by")]
        delegate: Option<String>,
    },
    /// Append a work checkpoint to an artifact this session has claimed:
    /// where the work stands, what comes next, and what a successor should
    /// read. Requires a live claim held by this identity. Later checkpoints
    /// in one claim are ordinary progress and replace its earlier ones; a
    /// correction names what it replaces with `--supersedes`, and the flag
    /// repeats so a takeover converges several continuations at once
    Checkpoint {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Body source: a file path, or '-' for stdin (direction, remaining
        /// work, and rejected approaches, written verbatim below a
        /// tool-computed `### Work checkpoint` heading)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
        /// The action a successor should take next
        #[arg(long)]
        next: Option<String>,
        /// The command that says whether the work is good
        #[arg(long)]
        gate: Option<String>,
        /// What the work waits on: `change:<id>`, or free text for anything
        /// outside arc
        #[arg(long)]
        blocker: Option<String>,
        /// The checkpoint this one corrects; repeat to converge several in
        /// one takeover. Every target stays readable
        #[arg(long)]
        supersedes: Vec<String>,
        /// Attach a raster image (PNG, JPEG, WebP, or GIF, up to 5 MiB) content-addressed
        /// under `attachments/<sha256>.<ext>` and append its Markdown reference; repeatable
        #[arg(long = "attach", value_name = "FILE")]
        attach: Vec<PathBuf>,
    },
    /// List the scaffolds a write can add to its body, and print one before
    /// using it. A journal artifact is append-only, so choosing between
    /// `--scaffold`, a kind's default, and `--no-scaffold` blind makes a
    /// wrong guess permanent
    /// Records no events; ledger reads do not require a parseable append policy.
    Scaffolds {
        /// Print this scaffold's declared requirements (if any) and body instead of listing the names
        #[arg(long, value_name = "NAME")]
        show: Option<String>,
        /// Emit the machine-readable JSON view instead of text
        #[arg(long)]
        json: bool,
    },
    /// Every open question, across the journal, or one handle-grouped ballot.
    /// arc records what agents cannot settle alone; it does not ask. This is
    /// the view an agent reads to raise the question through its own harness
    /// prompt — file, id, placement, the options to offer, which branches were
    /// already argued, and any same-journal active progress items or open gated
    /// milestone waves waiting on it (`waited on by:` in text; optional
    /// `waited_by` with `series_items` and `milestone_waves` in
    /// `arc-journal-questions/4` JSON, omitted when empty) — and `answer` is
    /// where the reply comes back. With `--handle <opaque>`, groups every
    /// question delivered under that handle within this journal into immutable
    /// numbered slots (`1..N`) ordered by first delivery, including settled
    /// slots so numbers never shift (`M of N answered`; optional `handle`,
    /// `slot`, `status`, `answer`, and `suggestion_summary` in JSON). Without
    /// `--handle`, prints no slot numbers. `--json` carries the same, for
    /// building the prompt without parsing text. `--html` renders static,
    /// script-free embeddable HTML (`--out FILE`, `--fragment` without the
    /// document wrapper); private text refuses fail-closed by default unless
    /// `--strip-private` replaces stretches with placeholders or
    /// `--keep-private` keeps them for local operator display. Indented code
    /// and unrecorded fenced question and answer examples are prose; recorded
    /// entry, question, and answer markers terminate an open fence, and a
    /// heading repeating an entry ID already met is a quotation.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Questions {
        /// Group questions delivered under this handle into a numbered ballot
        /// (`1..N`) in first-delivery order (including settled slots)
        #[arg(long, value_name = "OPAQUE")]
        handle: Option<String>,
        /// Emit structured JSON instead of text
        #[arg(long, conflicts_with = "html")]
        json: bool,
        /// Render the ballot or open question queue as static embeddable HTML
        #[arg(long, conflicts_with = "json")]
        html: bool,
        /// Write HTML output to this file instead of stdout (requires `--html`)
        #[arg(long, value_name = "FILE", requires = "html")]
        out: Option<PathBuf>,
        /// Emit only `<style>...</style>` and `<div class="arc-ballot">...</div>`
        /// without `<!DOCTYPE html>`, `<html>`, `<head>`, or `<body>` (requires `--html`)
        #[arg(long, requires = "html")]
        fragment: bool,
        /// Replace detected private stretches with kind placeholders instead of
        /// refusing (requires `--html`)
        #[arg(long, conflicts_with = "keep_private", requires = "html")]
        strip_private: bool,
        /// Render private text verbatim (HTML-escaped) for local operator display,
        /// reporting kept stretch count on stderr when non-zero (requires `--html`)
        #[arg(long, requires = "html")]
        keep_private: bool,
    },
    /// Settle one open question, or answer a handle-grouped ballot in batch.
    /// Each answer append carries its own block digest and precise timestamp,
    /// so answers to a reopened question remain distinct during revision
    /// exchange. Branches that lost stay in the file: a branch argued and not
    /// taken is the only record that the alternative was explored rather than
    /// never considered. After recording an answer, prints one line per active
    /// standing progress item and open gated milestone wave in the same journal
    /// whose wait named the question (`no longer waits on <id>`) with its
    /// derived post-answer readiness (`ready` or remaining blockers), ignoring
    /// retired series, closed milestones, and non-standing or integrated items.
    /// Single mode: `arc journal answer <file> --question <id> --option <chosen>
    /// --body-file -` (or `--other "<answer>"`). Batch mode: `arc journal answer
    /// --handle <opaque> --batch <file|-> [--body-file <file>]`, reading lines
    /// `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>` (blank
    /// lines and `#` comments ignored). Everything after `=` up to the LF or
    /// CRLF line ending is the exact option, including spaces and tabs.
    /// Letters select positions a through z, ignoring ASCII case. Only use
    /// letters shown on the ballot. A letter naming another option is
    /// ambiguous, and menus over 26 options have no shortcuts.
    /// Batch answering is validated as a
    /// whole, applied in slot order, safe to re-run: invalid, conflicting, or
    /// ambiguous single-letter lines refuse with zero writes, while exact-same
    /// already-settled slots report `already settled` and skip. Pass global
    /// `--on-behalf-of <subject>` when a lead records an operator's reply.
    Answer {
        /// Artifact filename inside the journal dir (a name, not a path;
        /// required in single mode, omitted with `--handle` and `--batch`)
        filename: Option<String>,
        /// The question being settled (required in single mode)
        #[arg(long)]
        question: Option<String>,
        /// The option chosen; must be one the question offered. A typo is
        /// refused rather than silently recorded as an answer nobody offered
        #[arg(long, conflicts_with = "other")]
        option: Option<String>,
        /// An answer none of the offered options expressed, in the answerer's
        /// own words. Recorded as settling the question and as evidence the
        /// option set was inadequate, which `arc journal questions` reports —
        /// a menu the answerer had to step outside of was framed wrong, and
        /// that is worth knowing before the next one is posed
        #[arg(long, value_name = "ANSWER")]
        other: Option<String>,
        /// Body source: a file path, or '-' for stdin (why, written verbatim
        /// below a tool-computed `### Answer` heading). Required in single
        /// mode; optional shared rationale in `--batch` mode (empty when
        /// omitted; cannot be `-` when `--batch -` reads stdin).
        #[arg(long)]
        body_file: Option<String>,
        /// Delivery handle grouping the ballot slots to answer in `--batch`
        /// mode
        #[arg(long, value_name = "OPAQUE")]
        handle: Option<String>,
        /// Batch reply file, or '-' for stdin (`<slot><letter>`,
        /// `<slot>=<option>`, or `<slot> other <text>` per line; requires
        /// `--handle`)
        #[arg(long, value_name = "FILE")]
        batch: Option<String>,
    },
    /// Suggest one of a question's options without settling it. A suggestion
    /// carries the suggesting identity and its reason, shows beside the
    /// question in every question view, and is input to a decision: it never
    /// closes the question and never counts toward the stance tally. Use
    /// `arc journal suggest <file> --question <id> --option <opt> --body-file -`
    Suggest {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The open question the suggestion is input to
        #[arg(long)]
        question: String,
        /// The option suggested; must be one the question offered
        #[arg(long)]
        option: String,
        /// Body source: a file path, or '-' for stdin (the reason, recorded
        /// verbatim on the suggestion event)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
    },
    /// Record that a caller delivered an open question to somebody. arc keeps
    /// the fact; it sends nothing, holds no messaging credentials, and infers
    /// no delivery from prose. Without it a question queue cannot separate
    /// prompting work still to do from an answer merely pending, so every
    /// question view reports `delivery: unknown|unasked|delivered|answered`.
    /// Deliveries accumulate — asking twice records twice and erases nothing —
    /// and a question waiting on one named delegate accepts only that
    /// delegate. Questions sharing a `--handle` form a numbered ballot in
    /// first-delivery order within one journal. Use `arc journal delivered
    /// <file> --question <id> --to person|anyone|delegate:<name> [--handle
    /// <opaque>]`
    Delivered {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The question that was delivered
        #[arg(long)]
        question: String,
        /// Who was asked: `person`, `anyone`, or `delegate:<name>`
        #[arg(long = "to", value_name = "RECIPIENT")]
        to: String,
        /// Whatever opaque identifier the delivery system handed back — a
        /// thread id, a ticket, a message URL. Recorded verbatim so the
        /// delivery can be found again outside arc, and never resolved
        #[arg(long, value_name = "OPAQUE")]
        handle: Option<String>,
    },
    /// Replace one field of one recorded entry without rewriting it. The entry
    /// stays in the artifact as it was filed and a `### Correction` block
    /// records the replacement; derived views read the corrected value.
    /// `--target` names the entry: `artifact`, a position ID, an evidence ID,
    /// a question ID, or `answer:<question id>`. A consumed artifact accepts corrections — it
    /// is closed to new work, but a wrong record stays wrong
    Correct {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The entry to correct: `artifact`, a position ID, an evidence ID,
        /// a question ID, or `answer:<question id>`
        #[arg(long)]
        target: String,
        /// The field to replace. Which fields exist depends on the target:
        /// `title` and, on a plan, `planners` on the artifact; `stance`,
        /// `option`, `ref`, `actor`, and `model` on a position; `option`,
        /// `actor`, and `model` on an answer; `actor` and `model` on a
        /// question; `title`, `actor`, and `model` on an evidence block. A corrected actor, model or planner is held to what a
        /// write records: a placeholder or a session id model refuses. A
        /// model is checked against the target entry's session and the invoking
        /// session; an answer target uses its latest settlement, and a
        /// correction of it applies to the settlement it was made against,
        /// not to one that replaced it. Headers and
        /// recorded planner coordinates undergo the same semantic validation
        /// before credit is granted. A planner correction that fails the same
        /// checks when read reads as
        /// `planner_status: malformed` in `show --json`
        #[arg(long, value_parser = CORRECTABLE_FIELDS)]
        field: String,
        /// What the field should have said
        #[arg(long)]
        value: String,
        /// Why the recorded value was wrong
        #[arg(long)]
        note: Option<String>,
    },
    /// Withdraw a recorded entry while leaving it visible. A retracted position
    /// leaves the stance tally and the branches argued under a question; a
    /// retracted answer reopens the question it settled, and answering it again
    /// settles it with the new answer, which a later retraction can withdraw in
    /// turn. Retracted evidence is
    /// marked withdrawn in `show --json`. The block stays in the
    /// artifact, because an argument withdrawn is a different record from an
    /// argument never made. Consumed and archived artifacts accept retractions.
    /// Withdrawing a typed link requires a declared actor or harness and session.
    /// The link, its basis and any residual owner remain readable in history.
    Retract {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The entry to withdraw: a position ID, an evidence ID, or `answer:<question id>`
        #[arg(long)]
        target: String,
        /// Body source: a file path, or '-' for stdin (why it is withdrawn,
        /// written verbatim below a tool-computed `### Retraction` heading)
        /// Target availability is checked before reading and again under the
        /// transition lock.
        #[arg(long)]
        body_file: String,
    },
    /// Repair the recorded authorship of one artifact's creation event, in
    /// place. A maintenance operation the operator selects: ordinary journal
    /// mutation stays append-only and no correction block is appended. Only
    /// the named fields and dependent model evidence of the one creation
    /// (`note`) event change; every
    /// other record keeps its bytes, and the previous log is kept as
    /// `events.jsonl.bak`. Repair and every event append share an event-write
    /// lock across the read and replacement. Other event kinds are refused because
    /// their identity carries contribution, decision, or continuation that
    /// provenance repair must not rewrite, and so is a creation event
    /// recording an on-behalf-of subject. `--dry-run` names the exact record
    /// and every other record carrying the replaced identity, and writes
    /// nothing. Legacy placeholder harnesses and sessions read as absent and
    /// do not identify sibling references during repair. A model replacement is a flag declaration compared with the
    /// retained observation; changing harness or session clears that
    /// observation because it belongs to the replaced session. A pending exchange
    /// refuses repair; finish it first with `arc journal import <bundle>`, or
    /// `arc journal --global import <bundle>` for the global journal.
    Reattribute {
        /// Artifact filename this project's journal or its cold archive holds
        /// (a name, not a path). A file only another known journal holds, or
        /// its `<journal-dir>::<file>` reference, is refused naming that
        /// journal and its project, where the repair runs
        filename: String,
        /// The event kind to repair; only the creation event (`note`) is
        /// supported and anything else is refused by name
        #[arg(long, default_value = "note")]
        event: String,
        /// Replacement actor; absent leaves the recorded actor alone. Every
        /// replacement is held to what a write records: a placeholder, or a
        /// session id as the model, refuses, under --dry-run too
        #[arg(long = "set-actor", value_name = "ACTOR")]
        set_actor: Option<String>,
        /// Replacement harness; absent leaves the recorded harness alone
        #[arg(long = "set-harness", value_name = "HARNESS")]
        set_harness: Option<String>,
        /// Replacement session; absent leaves the recorded session alone.
        /// The effective model must not equal this session. Unnamed model
        /// fields otherwise keep their historical values
        #[arg(long = "set-session", value_name = "SESSION")]
        set_session: Option<String>,
        /// Replacement model; absent leaves the recorded model alone.
        /// A model equal to the effective recorded session refuses; a supplied
        /// --set-session selects that session for validation
        #[arg(long = "set-model", value_name = "MODEL")]
        set_model: Option<String>,
        /// Name the record and the other records carrying the replaced
        /// identity, then write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Dump understood journal events as newline-delimited JSON in append order.
    /// A trailing line without its newline refuses with a recovery diagnostic.
    /// Owned claim and lane lifecycle events without complete identity are
    /// unsupported; journal doctor reports them.
    /// Records no events; ledger reads do not require a parseable append policy.
    Events {
        /// Cap the number of events (first appended first)
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Newest-first artifacts plus the most recently appended journal tail (read-only)
    /// Incomplete successors carry availability `pending-transition` in
    /// arc-journal-catchup/9.
    /// Open workbenches are listed beside the lanes, as `journal workbench
    /// list` lists them; `--archived` lists none.
    /// Text warns when the running build revision differs from an arc checkout.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Catchup {
        /// Cap the artifact list and journal tail (default 20)
        #[arg(long)]
        limit: Option<usize>,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
        /// List cold archived artifacts (the journal tail remains hot)
        #[arg(long)]
        archived: bool,
    },
    /// List live shared project memories newest first
    /// Records no events; ledger reads do not require a parseable append policy.
    Memories {
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// List actionable artifacts in primary, later, feature-request, and feedback tiers
    ///
    /// Incomplete successors appear separately as pending transitions; they
    /// supply no actionable counts and cannot be promoted. A pinned artifact
    /// is a standing reference, not work, and is left out until unpinned.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Open {
        /// Restrict to one actionable kind; lower-priority tiers stay separate
        #[arg(long, value_parser = parse_journal_kind_filter)]
        kind: Option<String>,
        /// Emit arc-journal-open/1 JSON, including the pending recovery bucket
        #[arg(long)]
        json: bool,
    },
    /// List live artifacts (hot journal dir) newest first, optionally filtered by kind (read-only)
    ///
    /// The way to find an artifact whose filename is unknown. With the
    /// filename, `show` reads it; with an exact topic, `latest` resolves it;
    /// `open` lists only the actionable ones.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    List {
        /// Restrict to one kind
        #[arg(long, value_parser = parse_journal_kind_filter)]
        kind: Option<String>,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Project one observation of journal artifacts and their orthogonal
    /// lifecycle facts. Hot storage is the default; `--archived` is explicit.
    /// Incomplete successors have availability `pending-transition`.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Inventory {
        /// Inspect one exact artifact instead of the selected actionable set.
        file: Option<String>,
        /// Select the cold archive, including terminal and unresolved rows.
        #[arg(long)]
        archived: bool,
        /// Restrict the selected set to one actionable kind.
        #[arg(long)]
        kind: Option<String>,
        /// Emit the versioned JSON projection.
        #[arg(long)]
        json: bool,
    },
    /// Print one artifact's raw Markdown body, or one entry inside it, to
    /// stdout (read-only)
    ///
    /// The argument is an address, never a path:
    ///
    ///   <file>                   an artifact in this project's journal
    ///   <entry-id>               one entry, wherever this journal records it
    ///   <project>::<address>     either, in another project's journal, by
    ///                            registered slug or label
    ///   <journal-dir>::<address> either, in the journal at that absolute
    ///                            directory
    ///
    /// An entry ID is unique within its journal, so it is the whole address
    /// of an entry. `<file>#<entry-id>` also reads it, and is refused unless
    /// that artifact records the entry.
    ///
    /// Any other argument is a topic, which shows its newest live artifact
    /// and names it on stderr. An entry ID is `pos-`, `evd-`, `q-`, `cp-`,
    /// `cor-` or `ret-` followed by its ULID, and is never read as a topic.
    /// Each journal is read the same way: the hot journal first, then its
    /// cold archive, so an archived artifact reads as a live one does.
    /// Whole artifacts are regular files. Their names and the cold archive
    /// directory are opened without following symbolic links.
    /// `arc journal discussion <file.md>` reads an artifact's stances and
    /// open questions.
    ///
    /// An entry prints the sections its ID heads, verbatim, from the heading
    /// to the next entry heading; a question's answers follow it. stderr
    /// names the artifact, the cold archive when it lives there, each
    /// corrected field in force and any retraction, so stdout is the text a
    /// reader quotes. A retracted entry still prints. A bare ID this journal
    /// does not record is refused naming each other known journal that does;
    /// an ID recorded on a different artifact than the one named is refused
    /// naming its artifact. A `<project>::` qualifier is a read convenience:
    /// recorded references name the journal directory.
    /// Records no events; ledger reads do not require a parseable append policy.
    /// JSON artifact and entry recorded_by objects retain the raw model with
    /// model_recorded: false when missing, a placeholder or a session id;
    /// valid models omit the flag. JSON includes typed evidence links and
    /// cited_by backlinks with their withdrawals, independent of prose.
    Show {
        /// An artifact or entry address, or a topic
        filename: String,
        /// Emit the versioned artifact metadata projection: the body, the
        /// planners credited with `planner_status` and its sources, and
        /// `planner_correction_event`, the amendment ID of the planner
        /// correction in force. Positions and evidence carry their ID, heading,
        /// body, recorded identity, corrected fields, and retraction status.
        /// Sourced evidence includes its source and any item key. Entries with
        /// unmatched blocks have null recorded identity and detached events
        /// have null heading and body. Indented code and unrecorded fenced
        /// entry examples are prose; recorded position, evidence, question, and
        /// answer markers terminate an open fence, and a heading repeating an
        /// entry ID already met is a quotation. Entry bodies keep their
        /// indentation, and a position's stance is the line the discussion
        /// tally reads. Corrections and retractions
        /// list typed amendment events in log order. A correction that fails validation reads
        /// `planner_status: malformed` and credits no planner.
        ///
        /// An entry address emits `arc-journal-entry/1` instead: `address` in
        /// its canonical `<entry-id>` spelling under the qualifier given,
        /// `journal` (hot directory), `file`, `storage` (`hot` or `cold`),
        /// `id`, `kind`, `text` (what stdout prints), `recorded_by`,
        /// `corrected` (field and value pairs in force), `retracted`,
        /// `retraction_note`, and `entry`: for a position or evidence, the
        /// object `arc-journal-artifact/3` lists for it; otherwise null.
        #[arg(long)]
        json: bool,
    },
    /// Resolve the newest artifact filed under one topic and print it, so a
    /// workflow that appends continuations under a stable topic can read its
    /// own tail back without reproducing arc's ordering rules. The topic must
    /// match exactly; a similarly prefixed topic never matches. The hot
    /// journal wins over the cold archive whenever both hold a match. Inside
    /// one timestamp second a transition's terminal successor is preferred,
    /// and otherwise the order the event log recorded the artifacts in
    /// decides; a numeric filename suffix is never an ordering of its own.
    /// Records no events; ledger reads do not require a parseable append policy.
    Latest {
        /// Kebab-case topic slug, matched exactly
        topic: String,
        /// Restrict to one artifact kind, including kinds no longer written
        #[arg(long)]
        kind: Option<String>,
        /// Emit the resolved identity alongside the body as JSON
        #[arg(long)]
        json: bool,
    },
    /// Derived summary of a discussion: stance tally, participants, replies,
    /// age, and resolution with a resolver-participation flag (read-only).
    /// JSON lists typed evidence backlinks separately from the stance tally.
    /// The tally counts `Position: for | against | amend` lines inside
    /// `### Position` blocks, and flags blocks that state no stance. Indented
    /// code and unrecorded fenced entry examples are prose; recorded position,
    /// evidence, question, and answer markers terminate an open fence, and a
    /// heading repeating an entry ID already met is a quotation. Reports
    /// each open question with the positions argued under every option, so a
    /// branch nobody explored is visible before the question is answered.
    /// Resolve a discussion with `journal consume --outcome done --decision
    /// <file>`
    /// Records no events; ledger reads do not require a parseable append policy.
    /// Recorded models that are missing, placeholders or session ids print as
    /// model not recorded, qualified by the harness when it is established.
    /// JSON production identities retain raw models with model_recorded: false
    /// when missing, placeholders or session ids; valid models omit the flag.
    Discussion {
        /// Discussion artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Emit structured JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Adopt an existing journal for this project, recording the move.
    /// Refuses when both journals hold content: two histories are separable
    /// only while they are apart
    Rebind {
        /// The journal directory to adopt, as `journal doctor` names it
        from: String,
    },
    /// Print the current UTC timestamp in the journal house format (read-only)
    /// Records no events; ledger reads do not require a parseable append policy.
    Stamp,
    /// Manage advisory session work lanes
    Lane {
        #[command(subcommand)]
        command: LaneCmd,
    },
    /// Open a workbench: a directory in the journal for working material that
    /// outlives a session
    ///
    /// `arc journal workbench <slug> --purpose TEXT` creates
    /// `workbench/<slug>-<YYYYMMDD>/` under the journal with an index file,
    /// `WORKBENCH.md`, records a `workbench-opened` event, and prints the
    /// directory's absolute path as its last line. Anything may be written
    /// inside it. Arc records opening, adopting, linking, closing and
    /// archiving, never the content, and reads the content only to count
    /// files and bytes and to see when anything in it last changed. It
    /// rewrites the index from those records at each one.
    ///
    /// Opening a slug already open with the same purpose records nothing and
    /// prints that workbench's path; another purpose refuses. A second
    /// workbench of one slug and day takes a numeric suffix. `catchup` and
    /// `journal open` list open workbenches with purpose, size and age, and
    /// mark one stale once neither a record nor a file in it has changed for
    /// 14 days. `journal archive <name>` moves a closed workbench to the cold
    /// archive and `journal unarchive <name>` brings it back. The subcommands
    /// below name a workbench by its name, or by its slug while one workbench
    /// of that slug is open. Journal exchange carries no workbench:
    /// `arc guide journal-workbenches`
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Workbench(workbench::WorkbenchArgs),
    /// Mark one or more artifacts consumed so they leave the `open` queue.
    /// Consuming more than one artifact requires `--kind` so mixed-kind
    /// selections are refused before any event is written. `--dry-run`
    /// validates the selection and previews exact filenames, kinds, and
    /// outcome without writing.
    ///
    /// For a bound project journal use --disposition FILE --kind KIND
    /// --dry-run. Inspect the JSON, then repeat the selection with --apply
    /// TOKEN in place of --dry-run within 15 minutes. The token binds the
    /// caller, project, ordered selection, recorded events, bodies, claims,
    /// questions, local ledger observations and effects. Apply checks them
    /// again under the journal locks before publishing one batch. The ledger
    /// is observed separately. Neither a token nor evidence grants authority.
    ///
    /// FILE (or - for stdin) is a JSON array of 1 to 100 objects, up to 1 MiB.
    /// Each names file (unique live actionable filename), action, reason
    /// and evidence (one current typed evidence ID on that file). Use
    /// journal evidence --relation with a whole local --ref and --basis.
    /// Reason and acceptance are single lines of 1 to 2048 bytes each.
    ///
    /// done requires acceptance accounting in "acceptance" and a "decision"
    /// filename matching whole supports evidence for an active decision
    /// (a conclusion also works outside discussions). discarded needs whole
    /// supports evidence. superseded names "owner" matching duplicate-of
    /// (same kind) or the live residual of partial evidence. Partial coverage
    /// never establishes done. keep and defer leave work and claims open.
    /// For closure, list every open claim ID in "acknowledge_claims".
    /// Resolve conflicts or questions separately, then refresh evidence.
    /// An operator question needs its standing operator answer. A withdrawal
    /// disputes a recorded disposition in journal reconcile --history
    /// without reopening work. Applied items report exact consumption IDs.
    ///
    /// For example, a duplicate has {"file":"SOURCE","action":"superseded",
    /// "reason":"Same acceptance scope","owner":"OWNER","evidence":"evd-ID"}.
    /// Use exact filenames for SOURCE and OWNER and put the object in an array.
    /// The arc-journal-disposition/1 report gives issued_at and expires_at in
    /// Unix seconds, a token (issue time and SHA-256 digest), ledger_observed_at,
    /// and the checked items. Any journal event invalidates the preview.
    /// Use an active project binding without --global or ARC_JOURNAL_DIR.
    /// Finish interrupted journal writes separately before retrying.
    Consume {
        /// Artifact filenames inside the journal dir (names, not paths)
        #[arg(required_unless_present = "disposition", num_args = 1..)]
        filenames: Vec<String>,
        /// Require every selected artifact to be this kind (required when
        /// consuming more than one artifact)
        #[arg(long, value_parser = parse_journal_kind_filter)]
        kind: Option<String>,
        /// Select explicit local dispositions from a JSON file or - for stdin
        #[arg(long, value_name = "FILE", requires = "kind", conflicts_with_all = ["filenames", "outcome", "note", "decision", "drop_questions", "acknowledge_claim"])]
        disposition: Option<PathBuf>,
        /// Apply exactly the preview identified by this unexpired token
        #[arg(
            long,
            value_name = "TOKEN",
            requires = "disposition",
            conflicts_with = "dry_run"
        )]
        apply: Option<String>,
        /// How it was discharged
        #[arg(long, value_enum, default_value = "done")]
        outcome: ConsumeOutcome,
        /// Optional context appended to the journal line
        #[arg(long)]
        note: Option<String>,
        /// Decision artifact that records the verdict (valid with --outcome done)
        #[arg(long)]
        decision: Option<String>,
        /// Consume anyway, leaving an unanswered question undecided. Say in
        /// `--note` where the question went, or it goes nowhere
        #[arg(long)]
        drop_questions: bool,
        /// Acknowledge one open claim on the artifact by ID (repeatable).
        /// Consumption ends the work somebody else is doing, so it names
        /// every claim it ends rather than discovering them afterwards
        #[arg(long = "acknowledge-claim")]
        acknowledge_claim: Vec<String>,
        /// Validate the selection and preview what would be consumed without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Reverse a recorded consumption without rewriting the event log.
    ///
    /// Appends typed `reopened` events under the event lock bound (`reopens`)
    /// to each active unreversed consumption selected under the transition
    /// lock, so each named artifact returns to the state it held before the
    /// consumption without clearing a distinct, later consumption during
    /// replica exchange; history keeps both `consumed` and `reopened` events.
    /// Structural handoff consumptions (`journal transition`,
    /// `begin --from-journal`, and `journal promote --global`) are protected
    /// in every selector. With one project file, --consumption ID reverses
    /// only that active ID (from the apply result or journal reconcile
    /// --history). Other consumptions remain active, including on exchange.
    /// Otherwise explicit filenames bind a reversal to every active
    /// unreversed consumption on each named artifact; the `--session` /
    /// `--since` (and optional `--until`) batch form selects only currently
    /// consumed non-handoff artifacts whose standing (and every active)
    /// consumption belongs to that session and window, skipping artifacts
    /// carrying another active consumption outside the window. `--dry-run`
    /// names each matched artifact without writing anything. `--global`
    /// targets the operator journal.
    Reopen {
        /// Artifact filenames inside the journal dir (names, not paths).
        /// Required unless reopening by `--session` and `--since`.
        files: Vec<String>,
        /// Reverse only this exact active consumption on one local project file
        #[arg(long, value_name = "ID", conflicts_with_all = ["since", "until"])]
        consumption: Option<String>,
        /// Reopen every currently consumed artifact whose standing (and every
        /// active) consumption was recorded by this session inside the
        /// `--since`/`--until` window. Pass an explicit acting session before
        /// `reopen` (or via `ARC_SESSION`).
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Inclusive start of the consumption window: RFC 3339 or journal
        /// stamp (`YYYYMMDDTHHMMSSZ`), used with `--session`.
        #[arg(long, value_name = "TIME")]
        since: Option<String>,
        /// Inclusive end of the consumption window: RFC 3339 or journal
        /// stamp (`YYYYMMDDTHHMMSSZ`), used with `--session` and `--since`.
        #[arg(long, value_name = "TIME")]
        until: Option<String>,
        /// Why the consumption is reversed, recorded on each `reopened` event
        #[arg(long)]
        reason: String,
        /// List each artifact that would be reopened without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Change a live artifact's workflow kind without rewriting history: a
    /// typed successor is written, linked back with `supersedes`, and the
    /// source is retired as superseded. The safe manual sequence, performed
    /// as one guarded operation rather than hand-composed by every caller.
    /// Promotion to a code change stays with `begin --from-journal`, which
    /// is implementation authorization and never a kind conversion.
    /// The complete body is staged durably before the relation is recorded and
    /// published exclusively. Reusing a matching preparation syncs its file
    /// and directory before recording the relation. Retry uses those staged bytes.
    /// Plan targets require valid inherited planner metadata or --no-planner.
    /// A legacy successor requires verification against the original body and title;
    /// a mismatch preserves the artifact and refuses retirement. A successor
    /// whose publication evidence is incomplete is a pending transition and
    /// is refused as a source; retry the transition that created it.
    Transition {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// The successor's kind
        #[arg(long, value_enum)]
        to: JournalKind,
        /// Body source for the successor: a file path, or '-' for stdin.
        /// Omitted, the successor carries the source body verbatim under a
        /// heading naming what changed
        #[arg(long)]
        body_file: Option<String>,
        /// Title for the `# <title>` heading; a body opening on prose is
        /// otherwise headed from the topic slug
        #[arg(long)]
        title: Option<String>,
        /// Why the kind is changing, recorded in the transition event
        #[arg(long)]
        reason: Option<String>,
        /// Print the successor and the lifecycle effects without writing
        /// anything
        #[arg(long)]
        dry_run: bool,
        /// Acknowledge one open claim on the source artifact by ID
        /// (repeatable). A kind change retires the source, ending work in
        /// progress on it
        #[arg(long = "acknowledge-claim")]
        acknowledge_claim: Vec<String>,
        /// Assert an additional material planner on a plan successor
        /// (repeatable): a one-line JSON object in the shape `arc journal
        /// plan --help` states for --planned-by. A planner the successor would
        /// record, asserted or inherited, that carries a placeholder or a
        /// session id model refuses, under --dry-run too; correct an inherited
        /// one with `arc journal correct <file> --target artifact --field
        /// planners`, or pass --no-planner
        #[arg(long = "planned-by", conflicts_with = "no_planner")]
        planned_by: Vec<String>,
        /// Preserve unknown authorship on a plan successor.
        #[arg(long)]
        no_planner: bool,
    },
    /// Promote a live project memory into the operator journal. Requires
    /// --global. Both journals record the relation; the project memory is
    /// consumed as superseded and its historical body is retained. Both
    /// journals must have settled exchanges. An interrupted promotion is
    /// completed before subsequent writes or by retrying the same command.
    /// Complete staged bodies publish exclusively; success requires body and
    /// event replay verification. Changed bodies or a different global journal
    /// refuse recovery. Open claims require release-claim.
    /// Cleanup keeps global recovery discoverable until the source intent is
    /// durably removed. A committed relation with a remaining source intent
    /// is verified in hot or archived storage and needs only metadata cleanup.
    Promote {
        /// Project memory filename (a name, not a path).
        filename: String,
    },
    /// Move artifacts to the cold sibling archive without deleting history.
    /// A pinned artifact refuses until `journal unpin`. A closed workbench's
    /// name moves its whole directory there by one rename; an open one
    /// refuses until `journal workbench close`, and `--consumed` moves
    /// artifacts only
    Archive {
        /// Artifact filename inside the hot dir (a name, not a path), or a
        /// closed workbench's name
        #[arg(required_unless_present = "consumed", conflicts_with = "consumed")]
        filename: Option<String>,
        /// Archive every consumed actionable artifact, including lower-priority
        /// tiers. Pinned ones stay, each named on stderr
        #[arg(long)]
        consumed: bool,
        /// With --consumed, include only artifacts older than this many days
        #[arg(long, requires = "consumed")]
        older_than_days: Option<u64>,
        /// Optional context appended to each journal line
        #[arg(long)]
        note: Option<String>,
        /// Acknowledge one open claim being ended by the shelf operation.
        #[arg(long = "acknowledge-claim")]
        acknowledge_claim: Vec<String>,
        /// Explicitly shelve an unresolved discussion without consuming it.
        #[arg(long, conflicts_with_all = ["consumed", "older_than_days"])]
        unresolved: bool,
    },
    /// Restore one archived artifact, or one archived workbench, to hot storage.
    Unarchive {
        /// Archived artifact filename inside the journal dir (a name, not a
        /// path), or an archived workbench's name
        filename: String,
    },
    /// Move artifacts out of this journal into a directory arc does not read,
    /// leaving a tombstone.
    ///
    /// Each body is copied into the destination under its own filename,
    /// verified against its digest, and then removed from the hot directory,
    /// the cold archive, and any prepared transition copy, so `show`,
    /// `inventory --archived`, catchup, and every workspace view stop reaching
    /// it. A
    /// `relocated` event records the file, the destination path, the reason,
    /// and the body digest. The event log keeps what earlier events recorded
    /// about the artifact, such as its topic and title.
    ///
    /// Readers treat the tombstone as the artifact's fate. `show` and writes
    /// name the destination, `filed` reports the fate `relocated`, and
    /// supersedes and successor links to the artifact are marked relocated.
    /// Its open claims end, its storage moves and transitions read as
    /// settled, and `journal doctor` reports a tombstone whose body is still
    /// present. Exports refuse to carry a relocated artifact, and imports
    /// hold back a bundled copy of one, with what references it, so a peer
    /// replica cannot restore it. A peer's own copy is relocated there.
    ///
    /// The destination must lie outside arc's home and every known journal;
    /// it is created with mode 0700 when missing, and copies are written with
    /// mode 0600. Every named file is checked before anything moves. Refuses
    /// a destination that already holds the filename with a different body,
    /// and an artifact with an open claim, an unfinished transition or
    /// storage move, or unanswered questions, unless `--acknowledge-claim`,
    /// `--acknowledge-transition`, or `--drop-questions` accepts it, and a
    /// pinned artifact until `journal unpin`. Rerunning an interrupted
    /// relocation finishes it.
    Relocate {
        /// Artifact filenames inside the journal dir (names, not paths)
        #[arg(required = true)]
        files: Vec<String>,
        /// Destination directory outside arc
        #[arg(long, value_name = "DIR")]
        to: String,
        /// Why the artifacts leave the journal, recorded on each tombstone
        #[arg(long)]
        reason: String,
        /// End this open claim with the relocation; repeat for each
        #[arg(long = "acknowledge-claim", value_name = "ID")]
        acknowledge_claim: Vec<String>,
        /// Relocate an artifact whose transition or storage move is
        /// unfinished, leaving it unfinished
        #[arg(long)]
        acknowledge_transition: bool,
        /// Relocate an artifact with unanswered questions, leaving them
        /// undecided
        #[arg(long)]
        drop_questions: bool,
        /// Check every artifact and print what would move; write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Replace passages in one artifact's body in place, hot or archived.
    ///
    /// `--replace OLD --with NEW` pairs apply in order, each to every
    /// occurrence, and each must match; `--body-file` supplies the whole new
    /// body instead. The rewrite keeps every appended entry's heading line, in
    /// order, and a `supersedes:` first line unchanged. A `redacted` event
    /// records the reason, the body digests before and after, and the before
    /// and after digests of each changed section (the base text, or an
    /// appended entry by its identity). It never records the removed text,
    /// and refusals do not repeat it.
    ///
    /// `journal export` carries the redacted body with its event, and
    /// `journal import` takes a recorded redaction's result as the section's
    /// current revision on both sides of a merge, so a bundle written before
    /// the redaction never restores what it removed. Refuses a relocated
    /// artifact, an unfinished storage move, and an unfinished transition
    /// whose prepared copy would keep the old text. Rerunning an interrupted
    /// redaction finishes it.
    Redact {
        /// Artifact filename inside the journal dir (a name, not a path)
        filename: String,
        /// Text to replace; pair each with --with
        #[arg(
            long = "replace",
            value_name = "OLD",
            requires = "with",
            conflicts_with = "body_file",
            allow_hyphen_values = true
        )]
        replace: Vec<String>,
        /// Replacement for the --replace at the same position
        #[arg(
            long = "with",
            value_name = "NEW",
            requires = "replace",
            allow_hyphen_values = true
        )]
        with: Vec<String>,
        /// The whole new body: a file path, or '-' for stdin
        #[arg(long, required_unless_present = "replace")]
        body_file: Option<String>,
        /// Why the text is removed, recorded on the redaction
        #[arg(long)]
        reason: String,
        /// Check the rewrite and print what would change; write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Export selected journal artifacts as a versioned bundle for another
    /// replica. --global exports the operator journal without Git pairing.
    /// The bundle carries each artifact body, every log record written
    /// about it as written, including records this build cannot read and
    /// records state replay sets aside, its body digest, the exporting
    /// replica, and every artifact the selection references by filename.
    /// A relocated artifact cannot travel, so naming or referencing one
    /// refuses the export. Keyed evidence must match its receipt or a recorded
    /// redaction. Typed links carry local targets and residual artifacts even
    /// after withdrawal. A cited ledger event travels only as an identifier.
    /// Exports arc-journal-bundle/2.
    /// Checksums retain event field order and opaque payload tokens, excluding
    /// formatting whitespace.
    /// Records no events; ledger reads do not require a parseable append policy.
    Export {
        /// Artifact filenames inside the journal dir (names, not paths); the
        /// dependency closure of what they reference travels with them
        #[arg(required = true)]
        files: Vec<String>,
        /// Output file ('-' for stdout)
        #[arg(long)]
        output: String,
    },
    /// Import arc-journal-bundle/2 or /1 from another paired replica.
    /// --global accepts only operator journal bundles, without Git pairing.
    /// Prefix revisions retain the longer body. Concurrent appended sections
    /// merge by event identity, ordered by timestamp then ID. Answers to a
    /// reopened question retain distinct append identities.
    /// Edits to the base or a shared block refuse the entire bundle, naming
    /// both digests and the first differing block, unless a recorded
    /// redaction relates the two revisions: the redacted one is kept on
    /// either side. Storage tiers must agree. A bundled copy of an artifact
    /// this journal relocated is held back with what references it.
    /// Checksums retain event field order and opaque payload tokens, excluding
    /// formatting whitespace.
    /// Import refuses the entire bundle if two records decode to the same
    /// understood event. Ignored fields do not distinguish events, and a
    /// missing optional field is equivalent to an explicit null.
    /// Artifacts carrying unsupported events are held back as a unit, reported
    /// with the event kind and schema; their dependent artifacts are held back
    /// too. Admitted artifacts retain their provenance. Receipts cover only
    /// admitted artifacts, so held-back artifacts are retried on every import.
    /// Deduplication includes understood physical log records rejected by
    /// state replay.
    /// Events replay at their receiving append positions.
    /// Keyed evidence must match its block and payload or a recorded redaction.
    /// Competing owners of a keyed evidence receipt refuse the bundle.
    /// A completely admitted bundle changes nothing on a repeated import.
    /// Interrupted writes retain a prepared transaction; an import completes
    /// it before comparing revisions. Every journal write, including provenance
    /// repair and spool promotion, refuses a pending import and names its
    /// bundle digest and the remedy: `arc journal import <bundle>`, or
    /// `arc journal --global import <bundle>` when the global journal holds it.
    /// Reads stay allowed.
    /// Recovery refuses to overwrite unexpected body or event-log changes.
    /// --dry-run requires a completed exchange.
    Import {
        /// Input file ('-' for stdin)
        input: String,
        /// Validate and report without writing artifacts, events, or a receipt
        #[arg(long)]
        dry_run: bool,
    },
}

impl JournalCmd {
    /// Whether the command records an event or otherwise changes the journal.
    /// A write stands on the checkout that owns the Git state it records; a
    /// read only needs the journal.
    fn writes(&self) -> bool {
        match self {
            JournalCmd::Dir { .. }
            | JournalCmd::Doctor { .. }
            | JournalCmd::Source { .. }
            | JournalCmd::Filed { .. }
            | JournalCmd::Reconcile(_)
            | JournalCmd::Scaffolds { .. }
            | JournalCmd::Questions { .. }
            | JournalCmd::Events { .. }
            | JournalCmd::Catchup { .. }
            | JournalCmd::Memories { .. }
            | JournalCmd::Pins { .. }
            | JournalCmd::Render { .. }
            | JournalCmd::Open { .. }
            | JournalCmd::List { .. }
            | JournalCmd::Inventory { .. }
            | JournalCmd::Show { .. }
            | JournalCmd::Latest { .. }
            | JournalCmd::Discussion { .. }
            | JournalCmd::Export { .. }
            | JournalCmd::Stamp => false,
            JournalCmd::Spool { promote } => *promote,
            JournalCmd::Lane { command } => matches!(
                command,
                LaneCmd::Open { .. } | LaneCmd::Renew { .. } | LaneCmd::Close { .. }
            ),
            JournalCmd::Workbench(args) => args.writes(),
            JournalCmd::Consume { dry_run, .. }
            | JournalCmd::Transition { dry_run, .. }
            | JournalCmd::Reopen { dry_run, .. }
            | JournalCmd::Relocate { dry_run, .. }
            | JournalCmd::Redact { dry_run, .. } => !dry_run,
            _ => true,
        }
    }
}

/// The checkout a read-only journal command standing in a journal directory
/// runs from, and the refusal the others standing there get. `None` leaves
/// the caller's directory alone.
fn read_scope(ctx: &Ctx, cmd: &JournalCmd) -> Result<Option<PathBuf>> {
    if is_global_dir(&ctx.cwd)? {
        return Ok(None);
    }
    if std::env::var_os("ARC_JOURNAL_DIR").is_some() {
        return Ok(None);
    }
    let Some(anchor) = recorded_anchor(&ctx.cwd)? else {
        return Ok(None);
    };
    let anchor = PathBuf::from(anchor);
    if cmd.writes() {
        bail!(
            "journal writes run from the project checkout, not from its journal directory: cd {} and run this there",
            anchor.display()
        );
    }
    if !anchor.is_dir() {
        if let Some(retirement) = registration_retirement(&ctx.cwd)? {
            bail!(
                "this journal's registration was retired at {}; read it with ARC_JOURNAL_DIR={}",
                retirement.retired_at,
                ctx.cwd.display()
            );
        }
        bail!(
            "this journal records the project at {}, which is not there; run from where the project lives now, or set ARC_JOURNAL_DIR",
            anchor.display()
        );
    }
    Ok(Some(anchor))
}

pub fn run(ctx: &Ctx, cmd: JournalCmd, global: bool) -> Result<i32> {
    if let JournalCmd::Bind { dir } = &cmd {
        if global {
            bail!("journal bind creates a project journal; --global is not supported");
        }
        return bind(ctx, dir.as_deref());
    }
    if global
        && matches!(
            &cmd,
            JournalCmd::Handoff {
                checkpoint: Some(_),
                ..
            }
        )
    {
        bail!("--checkpoint names a checkpoint in a repository; a --global handoff has none");
    }
    if let JournalCmd::Promote { filename } = &cmd {
        if !global {
            bail!("journal promote requires --global");
        }
        return promote_memory(ctx, filename);
    }
    let global_ctx;
    let ctx = if global {
        global_ctx = ctx.with_cwd(config::global_journal_dir()?);
        &global_ctx
    } else {
        ctx
    };
    // A journal directory records the project it belongs to. Read-only
    // commands answer for that project exactly as they would from its
    // checkout; a write needs the checkout itself, where the Git state a
    // write records lives.
    let relocated;
    let ctx = match read_scope(ctx, &cmd)? {
        Some(anchor) => {
            relocated = ctx.with_cwd(anchor);
            &relocated
        }
        None => ctx,
    };
    if cmd.writes()
        && !matches!(
            cmd,
            JournalCmd::Import { .. }
                | JournalCmd::Reattribute { dry_run: true, .. }
                | JournalCmd::Consume {
                    disposition: Some(_),
                    ..
                }
                | JournalCmd::Reopen {
                    consumption: Some(_),
                    ..
                }
        )
    {
        if let Ok(dir) = resolve_dir(&ctx.cwd) {
            if let Err(error) = recover_journal_writes(&dir) {
                if !out_of_reach(&error) {
                    return Err(error);
                }
            }
        }
    }
    match cmd {
        JournalCmd::Bind { .. } => unreachable!("binding is dispatched before scope selection"),
        JournalCmd::Dir { archive, explain } => {
            let resolution = resolve(&ctx.cwd)?;
            let directory = if archive {
                archive_dir(&resolution.directory)
            } else {
                resolution.directory
            };
            if explain {
                println!("source: {}", resolution.source.as_str());
                println!(
                    "anchor: {}",
                    resolution
                        .anchor
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "none".into())
                );
                println!("directory: {}", directory.display());
            } else {
                println!("{}", directory.display());
            }
            Ok(0)
        }
        JournalCmd::Promote { .. } => {
            unreachable!("promotion is dispatched before scope selection")
        }
        JournalCmd::Doctor { json } => doctor(ctx, json),
        JournalCmd::Spool { promote } => spool(ctx, promote),
        JournalCmd::Note { write, kind } => write_kind(ctx, kind, write),
        JournalCmd::FeatureRequest { write } => write_kind(ctx, JournalKind::FeatureRequest, write),
        JournalCmd::Todo { write } => write_kind(ctx, JournalKind::Todo, write),
        JournalCmd::Handoff {
            write,
            derive,
            checkpoint,
        } => handoff(ctx, write, derive, checkpoint.as_deref()),
        JournalCmd::Plan { write } => write_kind(ctx, JournalKind::Plan, write),
        JournalCmd::Conclusion { write } => write_kind(ctx, JournalKind::Conclusion, write),
        JournalCmd::Decision { write } => write_kind(ctx, JournalKind::Decision, write),
        JournalCmd::Incident { write } => write_kind(ctx, JournalKind::Incident, write),
        JournalCmd::Memory { write } => write_kind(ctx, JournalKind::Memory, write),
        JournalCmd::Later { write } => write_kind(ctx, JournalKind::Later, write),
        JournalCmd::Review { write } => write_kind(ctx, JournalKind::Review, write),
        JournalCmd::Feedback { write } => write_kind(ctx, JournalKind::Feedback, write),
        JournalCmd::Log {
            topic,
            message,
            source,
            outcome,
            spool,
        } => log_line(ctx, &topic, &message, &source, outcome.as_deref(), spool),
        JournalCmd::SourceAttach {
            filename,
            source,
            item_key,
        } => source_attach(ctx, &filename, &source, item_key.as_deref()),
        JournalCmd::Source {
            harness,
            session,
            intake,
            item,
            item_key,
            json,
        } => {
            // The acting identity's global `--harness` and `--session` share
            // these ids, so their values reach an intake query too; clap has
            // already refused a typed mix of the two forms.
            let origin = match (intake, item, harness, session) {
                (Some(intake), Some(item), _, _) => {
                    SourceOrigin::Intake(IntakeSource::new(&intake, &item)?)
                }
                (None, None, Some(harness), Some(session)) => {
                    SourceOrigin::Session { harness, session }
                }
                _ => bail!(
                    "name a recording with --harness and --session, or an intake item with --intake and --item"
                ),
            };
            source_report(ctx, &origin, item_key.as_deref(), json)
        }
        JournalCmd::Filed {
            session,
            stale,
            json,
        } => filed(ctx, session.as_deref(), stale, json),
        JournalCmd::Reconcile(options) => reconcile::run(ctx, global, options),
        JournalCmd::Position {
            filename,
            reference,
            body_file,
            stance,
            question,
            option,
            archived,
            attach,
        } => position(
            ctx,
            &filename,
            reference.as_deref(),
            &body_file,
            stance,
            question.as_deref(),
            option.as_deref(),
            archived,
            &attach,
        ),
        JournalCmd::Evidence {
            link,
            deployment,
            source,
            filename,
            body_file,
            title,
            attach,
        } => evidence(
            ctx,
            (
                link.link()?,
                deployment
                    .as_deref()
                    .map(deployment::Submission::parse)
                    .transpose()?,
            ),
            &source,
            &filename,
            body_file.as_deref(),
            title.as_deref(),
            &attach,
        ),
        JournalCmd::Verified { filename, note } => verified(ctx, &filename, note.as_deref()),
        JournalCmd::Pin {
            filename,
            reason,
            guide,
        } => pins::pin(ctx, &filename, reason.as_deref(), guide.as_deref()),
        JournalCmd::Unpin { filename } => pins::unpin(ctx, &filename),
        JournalCmd::Pins { json } => pins::list(ctx, json),
        JournalCmd::Render {
            addresses,
            out,
            strip_private,
            keep_private,
            fragment,
            json,
        } => page::render(
            ctx,
            &addresses,
            match (strip_private, keep_private) {
                (true, _) => page::PrivateText::Strip,
                (_, true) => page::PrivateText::Keep,
                _ => page::PrivateText::Refuse,
            },
            page::RenderOutput {
                out: out.as_deref(),
                fragment,
                json,
            },
        ),
        JournalCmd::Published { filename, url } => page::record_published(ctx, &filename, &url),
        JournalCmd::Question {
            filename,
            placement,
            options,
            body_file,
            settle_by,
            delegate,
        } => question(
            ctx,
            &filename,
            &placement,
            &options,
            &body_file,
            settle_by.as_deref(),
            delegate.as_deref(),
        ),
        JournalCmd::Answer {
            filename,
            question,
            option,
            other,
            body_file,
            handle,
            batch,
        } => answer_dispatch(
            ctx,
            filename.as_deref(),
            question.as_deref(),
            option.as_deref(),
            other.as_deref(),
            body_file.as_deref(),
            handle.as_deref(),
            batch.as_deref(),
        ),
        JournalCmd::Suggest {
            filename,
            question,
            option,
            body_file,
        } => suggest(ctx, &filename, &question, &option, &body_file),
        JournalCmd::Delivered {
            filename,
            question,
            to,
            handle,
        } => delivered(ctx, &filename, &question, &to, handle.as_deref()),
        JournalCmd::Correct {
            filename,
            target,
            field,
            value,
            note,
        } => correct(ctx, &filename, &target, &field, &value, note.as_deref()),
        JournalCmd::Retract {
            filename,
            target,
            body_file,
        } => retract(ctx, &filename, &target, &body_file),
        JournalCmd::Reattribute {
            filename,
            event,
            set_actor,
            set_harness,
            set_session,
            set_model,
            dry_run,
        } => reattribute::reattribute(
            ctx,
            &filename,
            &event,
            reattribute::Reattribution {
                actor: set_actor.as_deref(),
                harness: set_harness.as_deref(),
                session: set_session.as_deref(),
                model: set_model.as_deref(),
            },
            dry_run,
        ),
        JournalCmd::Scaffolds { show, json } => scaffolds(ctx, show.as_deref(), json),
        JournalCmd::Checkpoint {
            filename,
            body_file,
            next,
            gate,
            blocker,
            supersedes,
            attach,
        } => checkpoint(
            ctx,
            &filename,
            &body_file,
            next.as_deref(),
            gate.as_deref(),
            blocker.as_deref(),
            &supersedes,
            &attach,
        ),
        JournalCmd::Questions {
            handle,
            json,
            html,
            out,
            fragment,
            strip_private,
            keep_private,
        } => {
            let html_output = html.then_some(page::QuestionsHtmlOutput {
                out: out.as_deref(),
                fragment,
                private: match (strip_private, keep_private) {
                    (true, _) => page::PrivateText::Strip,
                    (_, true) => page::PrivateText::Keep,
                    _ => page::PrivateText::Refuse,
                },
            });
            questions(ctx, handle.as_deref(), json, html_output)
        }
        JournalCmd::Events { limit } => events(ctx, limit),
        JournalCmd::Catchup {
            limit,
            json,
            archived,
        } => catchup(ctx, limit.unwrap_or(20), json, archived),
        JournalCmd::Memories { json } => memories(ctx, json),
        JournalCmd::Open { kind, json } => open(ctx, kind, json),
        JournalCmd::List { kind, json } => list(ctx, kind, json),
        JournalCmd::Inventory {
            file,
            archived,
            kind,
            json,
        } => inventory(ctx, file.as_deref(), archived, kind.as_deref(), json),
        JournalCmd::Show { filename, json } => show(ctx, &filename, json),
        JournalCmd::Latest { topic, kind, json } => latest(ctx, &topic, kind.as_deref(), json),
        JournalCmd::Discussion { filename, json } => discussion_summary(ctx, &filename, json),
        JournalCmd::Rebind { from } => rebind(ctx, &from),
        JournalCmd::Stamp => stamp(),
        JournalCmd::Lane { command } => lane(ctx, command),
        JournalCmd::Workbench(args) => workbench::run(ctx, args),
        JournalCmd::Consume {
            disposition: Some(path),
            kind,
            apply,
            dry_run,
            ..
        } => disposition::consume(
            ctx,
            &path,
            kind.as_deref().context("missing --kind")?,
            dry_run,
            apply.as_deref(),
        ),
        JournalCmd::Consume {
            disposition: None,
            apply: _,
            filenames,
            kind,
            outcome,
            note,
            decision,
            drop_questions,
            acknowledge_claim,
            dry_run,
        } => consume_many(
            ctx,
            &filenames,
            kind.as_deref(),
            outcome,
            note.as_deref(),
            decision.as_deref(),
            drop_questions,
            &acknowledge_claim,
            dry_run,
        ),
        JournalCmd::Reopen {
            consumption: Some(id),
            files,
            session,
            reason,
            dry_run,
            ..
        } => {
            if session.is_some() || files.len() != 1 {
                bail!("--consumption requires one filename and no session filter");
            }
            disposition::reverse(ctx, &files[0], &id, &reason, dry_run)
        }
        JournalCmd::Reopen {
            consumption: None,
            files,
            session,
            since,
            until,
            reason,
            dry_run,
        } => reopen(
            ctx,
            &files,
            session.as_deref(),
            since.as_deref(),
            until.as_deref(),
            &reason,
            dry_run,
        ),
        JournalCmd::Transition {
            filename,
            to,
            body_file,
            title,
            reason,
            dry_run,
            acknowledge_claim,
            planned_by,
            no_planner,
        } => transition(
            ctx,
            &filename,
            to,
            body_file.as_deref(),
            title.as_deref(),
            reason.as_deref(),
            dry_run,
            &acknowledge_claim,
            &planned_by,
            no_planner,
        ),
        JournalCmd::Archive {
            filename: Some(name),
            note,
            unresolved,
            acknowledge_claim,
            ..
        } if workbench::names_workbench(&name) => {
            if unresolved || !acknowledge_claim.is_empty() {
                bail!(
                    "--unresolved and --acknowledge-claim apply to artifacts, not to a workbench"
                );
            }
            workbench::archive(ctx, &name, note.as_deref())
        }
        JournalCmd::Archive {
            filename,
            consumed,
            older_than_days,
            note,
            unresolved,
            acknowledge_claim,
        } => archive(
            ctx,
            filename.as_deref(),
            consumed,
            older_than_days,
            note.as_deref(),
            unresolved,
            &acknowledge_claim,
        ),
        JournalCmd::Unarchive { filename } if workbench::names_workbench(&filename) => {
            workbench::unarchive(ctx, &filename)
        }
        JournalCmd::Unarchive { filename } => unarchive(ctx, &filename),
        JournalCmd::Relocate {
            files,
            to,
            reason,
            acknowledge_claim,
            acknowledge_transition,
            drop_questions,
            dry_run,
        } => relocate(
            ctx,
            &files,
            &to,
            &reason,
            RelocationAcknowledgements {
                claims: &acknowledge_claim,
                transition: acknowledge_transition,
                questions: drop_questions,
            },
            dry_run,
        ),
        JournalCmd::Redact {
            filename,
            replace,
            with,
            body_file,
            reason,
            dry_run,
        } => {
            if replace.len() != with.len() {
                bail!("each --replace needs one --with");
            }
            let rewrite = match body_file {
                Some(body_file) => Rewrite::Body(read_body_verbatim(&body_file)?),
                None => Rewrite::Replace(replace.into_iter().zip(with).collect()),
            };
            redact(ctx, &filename, rewrite, &reason, dry_run)
        }
        JournalCmd::Export { files, output } => export_artifacts(ctx, &files, &output).map(|()| 0),
        JournalCmd::Import { input, dry_run } => import_artifacts(ctx, &input, dry_run),
    }
}

/// Derive the cold sibling by appending `-archive` to the hot directory's
/// final path component, regardless of how the hot directory was configured.
pub fn archive_dir(hot: &Path) -> PathBuf {
    let mut cold = hot.as_os_str().to_os_string();
    cold.push("-archive");
    PathBuf::from(cold)
}

// ---------------------------------------------------------------------------
// Selected journal exchange
// ---------------------------------------------------------------------------

const EXCHANGE_DIR: &str = "exchange";
const EXCHANGE_IMPORTS_DIR: &str = "imports";

/// Where one journal keeps the receipts of the bundles it imported.
fn exchange_imports_dir(hot: &Path) -> PathBuf {
    hot.join(EXCHANGE_DIR).join(EXCHANGE_IMPORTS_DIR)
}

/// A reference one recorded event makes to another journal artifact.
pub(crate) enum ArtifactReference {
    /// An artifact this journal holds; the dependency closure carries it.
    Local(String),
    /// A decision recorded in another project's journal, which a bundle for
    /// this project cannot carry.
    ForeignProject { file: String, project: String },
}

const GLOBAL_PROJECT_ID: &str = "arc-global-journal";
const GLOBAL_REPLICA_FILE: &str = "replica.json";
const GLOBAL_REPLICA_PENDING_FILE: &str = ".replica.json.pending";

fn global_replica(hot: &Path) -> Result<Option<crate::replica::ReplicaIdentity>> {
    let path = hot.join(GLOBAL_REPLICA_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let identity = serde_json::from_slice(&std::fs::read(&path)?)?;
    crate::replica::validate_identity(&identity)?;
    Ok(Some(identity))
}

fn ensure_global_replica(hot: &Path) -> Result<crate::replica::ReplicaIdentity> {
    let _identity_lock = lock_journal_file(hot, "replica.lock", "global replica identity")?;
    let _events = lock_journal_events(hot)?;
    if let Some(identity) = global_replica(hot)? {
        return Ok(identity);
    }
    let identity = crate::replica::ReplicaIdentity {
        name: "global".to_string(),
        repository_id: crate::ids::new_identifier(),
    };
    std::fs::create_dir_all(hot)?;
    let staged = hot.join(GLOBAL_REPLICA_PENDING_FILE);
    std::fs::write(&staged, serde_json::to_vec(&identity)?)?;
    std::fs::rename(staged, hot.join(GLOBAL_REPLICA_FILE))?;
    Ok(identity)
}

fn export_artifacts(ctx: &Ctx, files: &[String], output: &str) -> Result<()> {
    let hot = resolve_dir(&ctx.cwd)?;
    let (project_id, local) = if is_global_dir(&hot)? {
        (
            GLOBAL_PROJECT_ID.to_string(),
            global_replica(&hot)?
                .context("global journal has no replica identity; write a global artifact first")?,
        )
    } else {
        let store = ctx.store()?;
        let replica = crate::replica::status(&store)?;
        let local = replica.local.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before exporting journal artifacts",
        )?;
        let project_id = replica.project_id.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before exporting journal artifacts",
        )?;
        (project_id, local)
    };
    let events = read_events(&hot)?;
    let records = read_physical_records(&hot)?;
    let (artifacts, bundled_attachments) =
        collect_exchange_artifacts(&hot, &events, &records, files)?;
    let bundle = crate::journal_exchange::JournalBundle::new(
        project_id,
        local,
        artifacts,
        bundled_attachments,
    )?;
    let digest = bundle.digest()?;
    let bytes = bundle.to_bytes()?;
    let reported = format!(
        "source replica: {} ({})\nartifacts: {}\nattachments: {}\nsha256: {digest}",
        bundle.source_replica.name,
        bundle.source_replica.repository_id,
        bundle.artifacts.len(),
        bundle.attachments.len()
    );
    if output == "-" {
        use std::io::Write as _;
        std::io::stdout().write_all(&bytes)?;
        eprintln!("{reported}");
    } else {
        std::fs::write(output, bytes)
            .with_context(|| format!("cannot write journal bundle {output}"))?;
        println!("{reported}");
        println!("output: {output}");
    }
    Ok(())
}

/// One record of the event log as written: kept verbatim so an exchange can
/// carry what this build cannot read, and what state replay sets aside.
struct PhysicalRecord {
    raw: String,
    file: Option<String>,
    event: Option<JournalEvent>,
}

/// Every JSON record in the log, in append order. A line that is not JSON is
/// no record and names no artifact; `journal doctor` reports it.
fn read_physical_records(dir: &Path) -> Result<Vec<PhysicalRecord>> {
    let jsonl = dir.join("events.jsonl");
    if !jsonl.is_file() {
        return Ok(Vec::new());
    }
    let bytes =
        std::fs::read(&jsonl).with_context(|| format!("cannot read {}", jsonl.display()))?;
    check_event_tail(dir, &bytes)?;
    let text =
        String::from_utf8(bytes).with_context(|| format!("cannot read {}", jsonl.display()))?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            Some(PhysicalRecord {
                raw: line.to_string(),
                file: value["file"].as_str().map(str::to_string),
                event: serde_json::from_value::<JournalEvent>(value)
                    .ok()
                    .filter(JournalEvent::known),
            })
        })
        .collect())
}

/// The selected artifacts and everything their recorded events reference by
/// filename, read from the hot journal or its cold archive. Each artifact
/// carries every physical record written about it.
fn collect_exchange_artifacts(
    hot: &Path,
    events: &[JournalEvent],
    records: &[PhysicalRecord],
    requested: &[String],
) -> Result<(
    Vec<crate::journal_exchange::BundledArtifact>,
    Vec<attachments::BundledAttachment>,
)> {
    let mut selected: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut pending: BTreeMap<String, Option<String>> =
        requested.iter().map(|file| (file.clone(), None)).collect();
    while let Some((file, referrer)) = pending.pop_first() {
        if selected.contains_key(&file) {
            continue;
        }
        if relocation(events, &file).is_some() {
            let carrier = referrer
                .map(|referrer| format!("{referrer} references {file}, which"))
                .unwrap_or_else(|| file.clone());
            bail!(
                "{carrier} was relocated out of this journal, and a bundle cannot carry it; export nothing"
            );
        }
        let storage = match locate_exchange_artifact(hot, &file) {
            Ok(storage) => storage,
            Err(error) => match referrer {
                Some(referrer) => bail!(
                    "{referrer} references {file}, which is not in {} or its cold archive; \
                     export nothing",
                    hot.display()
                ),
                None => return Err(error),
            },
        };
        ensure_storage_settled(hot, events, &file)?;
        for event in records
            .iter()
            .filter(|record| record.file.as_deref() == Some(file.as_str()))
            .filter_map(|record| record.event.as_ref())
        {
            for reference in artifact_references(event)? {
                match reference {
                    ArtifactReference::Local(referenced) => {
                        if !selected.contains_key(&referenced) {
                            pending
                                .entry(referenced)
                                .or_insert_with(|| Some(file.clone()));
                        }
                    }
                    ArtifactReference::ForeignProject { file, project } => bail!(
                        "{referenced} records a decision in {file} from project {project:?}, \
                         whose journal this bundle cannot carry; export nothing",
                        referenced = event.file.as_deref().unwrap_or("an event")
                    ),
                }
            }
        }
        selected.insert(file, storage);
    }
    let mut artifacts = Vec::with_capacity(selected.len());
    let mut bundled_attachments: BTreeMap<
        attachments::AttachmentId,
        attachments::BundledAttachment,
    > = BTreeMap::new();
    for (file, storage) in selected {
        let store_dir = if storage == crate::journal_exchange::COLD_STORAGE {
            archive_dir(hot)
        } else {
            hot.to_path_buf()
        };
        let path = store_dir.join(&file);
        let bytes =
            std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let body = String::from_utf8(bytes).with_context(|| {
            format!("{file} is not UTF-8 text; journal bundles carry Markdown artifacts")
        })?;
        for id in attachments::referenced_for_artifact(&body, events, &file) {
            if bundled_attachments.contains_key(&id) {
                continue;
            }
            let raw = match attachments::read_verified_in_store(&store_dir, &id) {
                attachments::ReadOutcome::Available { bytes, .. } => bytes,
                attachments::ReadOutcome::Missing => match attachments::read_verified(hot, &id) {
                    attachments::ReadOutcome::Available { bytes, .. } => bytes,
                    attachments::ReadOutcome::Missing => bail!(
                        "{file} references {}, which is missing from this journal; export nothing",
                        id.rel_path()
                    ),
                    attachments::ReadOutcome::Corrupt(reason) => bail!(
                        "{file} references {}, which is corrupt ({reason}); export nothing",
                        id.rel_path()
                    ),
                },
                attachments::ReadOutcome::Corrupt(reason) => bail!(
                    "{file} references {}, which is corrupt ({reason}); export nothing",
                    id.rel_path()
                ),
            };
            let bundled = attachments::BundledAttachment::from_verified(&id, &raw);
            bundled_attachments.insert(id, bundled);
        }
        check_evidence_blocks(&body, events, &file)?;
        let digest = crate::journal_exchange::body_digest(&body);
        let recorded = records
            .iter()
            .filter(|record| record.file.as_deref() == Some(file.as_str()))
            .map(|record| crate::journal_exchange::compact_event(&record.raw))
            .collect::<Result<Vec<_>>>()?;
        artifacts.push(crate::journal_exchange::BundledArtifact {
            file,
            storage: storage.to_string(),
            body,
            digest,
            events: recorded,
        });
    }
    Ok((artifacts, bundled_attachments.into_values().collect()))
}

/// Where one artifact's body lives for an exchange, refusing a name that is
/// not an artifact inside this journal.
fn locate_exchange_artifact(hot: &Path, file: &str) -> Result<&'static str> {
    if file.contains(['/', '\\']) {
        bail!("journal exchange takes artifact filenames inside the journal dir, not paths");
    }
    if parse_artifact_name(file).is_none() {
        bail!("{file:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    }
    if hot.join(file).is_file() {
        return Ok(crate::journal_exchange::HOT_STORAGE);
    }
    if archive_dir(hot).join(file).is_file() {
        return Ok(crate::journal_exchange::COLD_STORAGE);
    }
    bail!(
        "no such artifact {file} in {} or its cold archive",
        hot.display()
    )
}

/// The other artifacts one recorded event names by filename. A transition
/// names the artifact it supersedes, and a consumption names the decision
/// that settled the work; both are followed so the bundle can stand alone.
pub(crate) fn artifact_references(event: &JournalEvent) -> Result<Vec<ArtifactReference>> {
    let mut references = Vec::new();
    if let Some(receipt) = &event.deployment {
        references.extend(
            receipt
                .submission
                .references()
                .cloned()
                .map(ArtifactReference::Local),
        );
    }
    if let Some(link) = &event.relation {
        link.validate()?;
        references.extend(link.local().cloned().map(ArtifactReference::Local));
    }
    if let Some(source) = event.supersedes.as_deref() {
        if parse_artifact_name(source).is_some() {
            references.push(ArtifactReference::Local(source.to_string()));
        }
    }
    if let Some(decision) = event.decision.as_deref() {
        if let Some(project) = event.decision_project.as_deref() {
            references.push(ArtifactReference::ForeignProject {
                file: decision.to_string(),
                project: project.to_string(),
            });
        } else if parse_artifact_name(decision).is_some() {
            references.push(ArtifactReference::Local(decision.to_string()));
        } else {
            bail!(
                "{} records a decision reference {decision:?} that is not an artifact name",
                event.file.as_deref().unwrap_or("an event")
            );
        }
    }
    Ok(references)
}

impl JournalEvent {
    /// The identity of one answer event, which is what a settlement of its
    /// question is. Two answers to a reopened question differ in it even when
    /// they say the same thing.
    fn settlement_id(&self) -> Option<String> {
        let bytes = serde_json::to_vec(self).ok()?;
        Some(hex::encode(Sha256::digest(bytes)))
    }

    /// The identity of one `consumed` event: the hex SHA-256 digest of its
    /// canonical serialized event record. Two consumptions of the same
    /// artifact differ in it, so a `reopened` event carrying `reopens` reverses
    /// only the exact consumption it targets.
    pub(crate) fn consumption_id(&self) -> Option<String> {
        let bytes = serde_json::to_vec(self).ok()?;
        Some(hex::encode(Sha256::digest(bytes)))
    }

    /// The rewrite a `redacted` event records.
    pub(crate) fn redaction(&self) -> Option<&crate::journal_exchange::Redaction> {
        (self.event == "redacted")
            .then_some(self.redaction.as_ref())
            .flatten()
    }

    fn typed_evidence(&self) -> bool {
        self.relation.is_some() || self.deployment.is_some()
    }

    pub(crate) fn check_typed_binding(&self) -> Result<()> {
        if let Some(receipt) = &self.deployment {
            if self.evidence_payload_digest.as_ref() != Some(&receipt.payload_digest()?) {
                bail!("evidence payload differs from its deployment");
            }
        }
        if let Some(link) = &self.relation {
            if self.evidence_payload_digest.as_ref() != Some(&link.payload_digest()?) {
                bail!("evidence payload differs from its typed relation");
            }
        }
        Ok(())
    }

    /// A withdrawal must identify the same entry and reason in both records.
    pub(crate) fn check_withdrawal(&self, block: &str) -> Result<()> {
        if self.event == "retraction" && self.digest.is_some() {
            let (_, body) = block
                .split_once("\n\n")
                .context("missing retraction body")?;
            let (target, note) = body
                .split_once("\n\n")
                .context("missing withdrawal reason")?;
            if target.strip_prefix("Target: ") != self.target.as_deref()
                || Some(note.trim()) != self.note.as_deref()
            {
                bail!("withdrawal differs from its recorded target or reason");
            }
        }
        Ok(())
    }

    /// Check the caller-visible payload against the unredacted published block.
    pub(crate) fn check_evidence_payload(&self, block: &str) -> Result<()> {
        let Some(expected) = &self.evidence_payload_digest else {
            return Ok(());
        };
        let (heading, body) = block
            .split_once("\n\n")
            .context("malformed evidence block")?;
        let title = self.title.as_deref();
        let suffix = title
            .map(|value| format!("): {value}"))
            .unwrap_or_else(|| ")".to_string());
        let content = self
            .relation
            .as_ref()
            .map(|link| &link.content_digest)
            .or_else(|| self.deployment.as_ref().map(|r| &r.content_digest))
            .unwrap_or(expected);
        if !heading.ends_with(&suffix)
            || evidence_payload_digest(title, body, &self.attachments)? != *content
        {
            bail!("evidence payload differs from its receipt");
        }
        Ok(())
    }

    /// The heading label and ID of the body section an append event records.
    /// An answer shares its question's ID.
    fn entry_identity(&self) -> Option<(&'static str, &str)> {
        Some(match self.event.as_str() {
            "position" => ("Position", self.position_id.as_deref()?),
            "evidence" => ("Evidence", self.evidence_id.as_deref()?),
            "question" => ("Question", self.question_id.as_deref()?),
            "answer" => ("Answer", self.question_id.as_deref()?),
            "correction" => ("Correction", self.amendment_id.as_deref()?),
            "retraction" => ("Retraction", self.amendment_id.as_deref()?),
            "checkpoint" => ("Work checkpoint", self.checkpoint_id.as_deref()?),
            _ => return None,
        })
    }

    /// The section identity and ordering key carried by an append event.
    pub(crate) fn exchange_block(&self) -> Option<(String, String, &str, Option<&str>)> {
        let (heading, id) = self.entry_identity()?;
        let (matcher, key) = if self.event == "answer" {
            let option = self.option.as_deref()?;
            let menu = if self.off_menu == Some(true) {
                "(none offered) "
            } else {
                ""
            };
            (
                format!("### Answer {id} = {menu}{option} ("),
                format!("answer:{id}:{}", self.settlement_id()?),
            )
        } else {
            (format!("### {heading} {id} "), id.to_string())
        };
        Some((matcher, key, &self.ts, self.digest.as_deref()))
    }
}

/// One artifact an import would place, with what the receiving journal
/// already holds of it.
struct ExchangeImportPlan {
    artifact: crate::journal_exchange::BundledArtifact,
    local_digest: Option<String>,
    new_events: Vec<JournalEvent>,
    merged_body: Option<String>,
}

fn import_artifacts(ctx: &Ctx, input: &str, dry_run: bool) -> Result<i32> {
    let bytes = if input == "-" {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        bytes
    } else {
        std::fs::read(input).with_context(|| format!("cannot read journal bundle {input}"))?
    };
    let bundle = crate::journal_exchange::JournalBundle::parse(&bytes)?;
    let digest = bundle.digest()?;
    let hot = resolve_dir(&ctx.cwd)?;
    let cold = archive_dir(&hot);
    let global = is_global_dir(&hot)?;
    let store = if global { None } else { Some(ctx.store()?) };
    let local_replica = if let Some(store) = store.as_ref() {
        let replica = crate::replica::status(store)?;
        let local_replica = replica.local.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before importing journal artifacts",
        )?;
        let project_id = replica.project_id.clone().context(
            "this store is not a replica; record one with `arc replica init <name>` before importing journal artifacts",
        )?;
        if bundle.project_id != project_id {
            bail!(
                "journal bundle belongs to logical project {}; replica {} belongs to {}; nothing was imported",
                bundle.project_id,
                local_replica.name,
                project_id
            );
        }
        let paired = bundle.source_replica.repository_id == store.repository_id
            || replica
                .peers
                .iter()
                .any(|peer| peer.repository_id == bundle.source_replica.repository_id);
        if !paired {
            bail!(
                "journal bundle source {} ({}) is not paired with replica {}; record the pairing first; nothing was imported",
                bundle.source_replica.name,
                bundle.source_replica.repository_id,
                local_replica.name
            );
        }
        local_replica
    } else {
        if bundle.project_id != GLOBAL_PROJECT_ID {
            bail!("--global imports only global journal bundles; nothing was imported");
        }
        global_replica(&hot)?.unwrap_or(crate::replica::ReplicaIdentity {
            name: "global".to_string(),
            repository_id: crate::ids::new_identifier(),
        })
    };
    let receipt_path = exchange_imports_dir(&hot).join(format!("{digest}.json"));
    let _replica_state = store.as_ref().map(crate::replica::lock).transpose()?;
    if !dry_run {
        recover_journal_writes(&hot)?;
    }
    let _transition = lock_journal_file_for_exchange(&hot, JOURNAL_TRANSITION_LOCK, "transition")?;
    if exchange_pending_path(&hot).exists() {
        if dry_run {
            bail!("journal exchange is incomplete; retry journal import without --dry-run before reading revisions");
        }
        if let Some(store) = store.as_ref() {
            ctx.ensure_declared_actor(store)?;
        }
        let _events = lock_journal_file_for_exchange(&hot, JOURNAL_EVENTS_LOCK, "events")?;
        finish_exchange_transaction(&hot)?;
    }
    let local_records = read_understood_records(&hot)?;
    let mut held = BTreeSet::new();
    for event in &local_records {
        held.insert(serde_json::to_vec(event)?);
    }
    let local_events = replay_events(local_records);
    // A body this journal relocated stays out of it: a peer's copy is not
    // restored, and neither is what references it.
    let relocated: BTreeMap<String, Vec<String>> = bundle
        .artifacts
        .iter()
        .filter(|artifact| relocation(&local_events, &artifact.file).is_some())
        .map(|artifact| {
            (
                artifact.file.clone(),
                vec!["relocated out of this journal; a bundled copy is not restored".to_string()],
            )
        })
        .collect();
    let held_back = bundle.held_back_with(relocated)?;
    let now = Utc::now();
    let mut plan = Vec::with_capacity(bundle.artifacts.len());
    for artifact in &bundle.artifacts {
        if held_back.contains_key(&artifact.file) {
            continue;
        }
        let hot_path = hot.join(&artifact.file);
        let cold_path = cold.join(&artifact.file);
        let hot_digest = hot_path
            .is_file()
            .then(|| body_digest(&hot_path))
            .transpose()?;
        let cold_digest = cold_path
            .is_file()
            .then(|| body_digest(&cold_path))
            .transpose()?;
        if let (Some(hot_digest), Some(cold_digest)) = (hot_digest.as_ref(), cold_digest.as_ref()) {
            if hot_digest != cold_digest {
                bail!(
                    "conflicting hot and cold bodies for {}; nothing was imported",
                    artifact.file
                );
            }
        }
        let local_digest = hot_digest.or(cold_digest);
        let mut merged_body = None;
        if let Some(local_digest) = &local_digest {
            if local_digest != &artifact.digest {
                let path = if hot_path.is_file() {
                    &hot_path
                } else {
                    &cold_path
                };
                let local_body = std::fs::read_to_string(path)?;
                let events: Vec<_> = local_events
                    .iter()
                    .filter(|event| event.file.as_deref() == Some(artifact.file.as_str()))
                    .cloned()
                    .collect();
                let body = crate::journal_exchange::merge_revision(&local_body, &events, artifact)
                    .map_err(|error| anyhow::anyhow!(
                        "{} is present locally with digest {local_digest}, the bundle carries {}; first differing block: {error}; nothing was imported",
                        artifact.file, artifact.digest
                    ))?;
                if body != local_body {
                    merged_body = Some(body);
                }
            }
            let local_storage = if hot_path.is_file() {
                crate::journal_exchange::HOT_STORAGE
            } else {
                crate::journal_exchange::COLD_STORAGE
            };
            if local_storage != artifact.storage {
                bail!(
                    "{} is present locally in {local_storage} storage, the bundle carries it \
                     from {} storage; nothing was imported",
                    artifact.file,
                    artifact.storage
                );
            }
        }
        let mut new_events = Vec::new();
        let incoming = artifact.understood_events()?;
        check_evidence_blocks(&artifact.body, &incoming, &artifact.file)?;
        for event in incoming {
            if !held.contains(&serde_json::to_vec(&event)?) {
                new_events.push(event);
            }
        }
        if !new_events.is_empty() {
            if let Some(contest) = exchange_claim_contest(
                &local_events,
                &new_events,
                &artifact.file,
                &local_replica,
                &bundle.source_replica,
                now,
            ) {
                println!("{}", contest.render());
                println!("aborted: no artifacts or events written");
                return Ok(1);
            }
        }
        plan.push(ExchangeImportPlan {
            artifact: artifact.clone(),
            local_digest,
            new_events,
            merged_body,
        });
    }
    check_evidence_keys(
        local_events
            .iter()
            .chain(plan.iter().flat_map(|entry| &entry.new_events)),
    )?;
    relations::check_identities(
        local_events
            .iter()
            .chain(plan.iter().flat_map(|entry| &entry.new_events)),
    )?;
    let mut staged_attachments = Vec::new();
    let mut seen_staged: BTreeSet<(String, String)> = BTreeSet::new();
    let by_path: HashMap<&str, &attachments::BundledAttachment> = bundle
        .attachments
        .iter()
        .map(|att| (att.path.as_str(), att))
        .collect();
    for entry in &plan {
        let body = entry
            .merged_body
            .as_deref()
            .unwrap_or(entry.artifact.body.as_str());
        let mut tiers = vec![entry.artifact.storage.clone()];
        if entry.artifact.storage == crate::journal_exchange::HOT_STORAGE
            && cold.join(&entry.artifact.file).is_file()
        {
            tiers.push(crate::journal_exchange::COLD_STORAGE.to_string());
        }
        let understood = entry.artifact.understood_events()?;
        for id in attachments::referenced_for_artifact(body, &understood, &entry.artifact.file) {
            let rel = id.rel_path();
            if let Some(att) = by_path.get(rel.as_str()) {
                for tier in &tiers {
                    let dest_dir = if tier == crate::journal_exchange::COLD_STORAGE {
                        cold.as_path()
                    } else {
                        hot.as_path()
                    };
                    attachments::check_destination_available(dest_dir, &id).with_context(|| {
                        format!(
                            "cannot install {} for {}; nothing was imported",
                            rel, entry.artifact.file
                        )
                    })?;
                    if seen_staged.insert((tier.clone(), rel.clone())) {
                        staged_attachments.push(StagedAttachment {
                            storage: tier.clone(),
                            attachment: (*att).clone(),
                        });
                    }
                }
            }
        }
    }
    for (file, reasons) in &held_back {
        for reason in reasons {
            println!("held back: {file}: {reason}");
        }
    }
    if dry_run || plan.is_empty() {
        print_exchange_import(&bundle, &digest, &plan, dry_run);
        return Ok(0);
    }
    let previous_receipt: Option<crate::journal_exchange::ImportReceipt> = if receipt_path.is_file()
    {
        Some(serde_json::from_slice(&std::fs::read(&receipt_path)?)?)
    } else {
        None
    };
    if previous_receipt.as_ref().is_some_and(|receipt| {
        bundle.artifacts.iter().all(|artifact| {
            receipt
                .artifacts
                .iter()
                .any(|entry| entry.file == artifact.file)
        })
    }) && held_back.is_empty()
    {
        println!(
            "source replica: {} ({})",
            bundle.source_replica.name, bundle.source_replica.repository_id
        );
        println!("bundle sha256: {digest}");
        println!("artifacts: 0 imported (receipt already recorded); no changes");
        return Ok(0);
    }
    if let Some(store) = store.as_ref() {
        ctx.ensure_declared_actor(store)?;
    }
    let local_replica = if global {
        ensure_global_replica(&hot)?
    } else {
        local_replica
    };
    if let Err(error) = ensure_bound(ctx, &hot) {
        eprintln!("warning: could not record this journal's project binding: {error:#}");
    }
    let receipt = crate::journal_exchange::ImportReceipt {
        schema: crate::journal_exchange::IMPORT_RECEIPT_SCHEMA.to_string(),
        bundle_sha256: digest.clone(),
        source_replica: bundle.source_replica.clone(),
        imported_by: local_replica.clone(),
        imported_at: Utc::now(),
        artifacts: plan
            .iter()
            .map(|entry| crate::journal_exchange::ImportedArtifact {
                file: entry.artifact.file.clone(),
                storage: entry.artifact.storage.clone(),
                digest: entry.artifact.digest.clone(),
                events: entry.new_events.len()
                    + previous_receipt
                        .as_ref()
                        .and_then(|receipt| {
                            receipt
                                .artifacts
                                .iter()
                                .find(|artifact| artifact.file == entry.artifact.file)
                        })
                        .map_or(0, |artifact| artifact.events),
            })
            .collect(),
    };
    let _events = lock_journal_file_for_exchange(&hot, JOURNAL_EVENTS_LOCK, "events")?;
    let mut events = match std::fs::read_to_string(hot.join("events.jsonl")) {
        Ok(events) => events,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let events_basis = Some(events.clone());
    for entry in &plan {
        for event in &entry.new_events {
            events.push_str(&serde_json::to_string(event)?);
            events.push('\n');
        }
    }
    let mut bodies = Vec::new();
    for entry in &plan {
        if entry.local_digest.is_some() && entry.merged_body.is_none() {
            continue;
        }
        let mut artifact = entry.artifact.clone();
        if let Some(body) = &entry.merged_body {
            artifact.body = body.clone();
        }
        artifact.digest = crate::journal_exchange::body_digest(&artifact.body);
        if artifact.storage == crate::journal_exchange::HOT_STORAGE
            && cold.join(&artifact.file).is_file()
        {
            let mut duplicate = artifact.clone();
            duplicate.storage = crate::journal_exchange::COLD_STORAGE.to_string();
            bodies.push(duplicate);
        }
        bodies.push(artifact);
    }
    let body_bases = bodies
        .iter()
        .map(|artifact| exchange_body_digest(&hot, artifact))
        .collect::<Result<Vec<_>>>()?;
    let pending = ExchangeTransaction {
        bodies,
        body_bases: Some(body_bases),
        attachments: staged_attachments,
        events,
        events_basis,
        receipt: Some(receipt),
        promotion: None,
    };
    publish_exchange_file(&exchange_pending_path(&hot), &serde_json::to_vec(&pending)?)?;
    finish_exchange_transaction(&hot)?;
    print_exchange_import(&bundle, &digest, &plan, false);
    Ok(0)
}

fn print_exchange_import(
    bundle: &crate::journal_exchange::JournalBundle,
    digest: &str,
    plan: &[ExchangeImportPlan],
    dry_run: bool,
) {
    println!(
        "source replica: {} ({})",
        bundle.source_replica.name, bundle.source_replica.repository_id
    );
    println!("bundle sha256: {digest}");
    for entry in plan {
        if entry.local_digest.is_none() {
            println!("new: {} ({})", entry.artifact.file, entry.artifact.storage);
        } else if entry.merged_body.is_some() {
            println!(
                "updated: {} ({})",
                entry.artifact.file, entry.artifact.storage
            );
        } else {
            println!("skipped: {}", entry.artifact.file);
        }
    }
    let artifacts = plan
        .iter()
        .filter(|entry| entry.local_digest.is_none() || entry.merged_body.is_some())
        .count();
    let events: usize = plan.iter().map(|entry| entry.new_events.len()).sum();
    if dry_run {
        println!("dry-run: would import {artifacts} artifact(s) and {events} event(s)");
        if !plan.is_empty() {
            println!("receipt: would record source replica and bundle digest");
        }
    } else {
        println!("artifacts: {artifacts} imported");
        println!("events: {events} imported");
        if !plan.is_empty() {
            println!("receipt: recorded");
        }
    }
}

/// One verified attachment staged inside an [`ExchangeTransaction`] for a
/// specific storage tier (`hot` or `cold`).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StagedAttachment {
    storage: String,
    attachment: attachments::BundledAttachment,
}

/// The prepared bodies, complete event log, and receipt are one recoverable unit.
/// Imports require explicit recovery; ordinary appends and promotions recover before writes.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeTransaction {
    bodies: Vec<crate::journal_exchange::BundledArtifact>,
    #[serde(default)]
    body_bases: Option<Vec<Option<String>>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<StagedAttachment>,
    events: String,
    #[serde(default)]
    events_basis: Option<String>,
    #[serde(default)]
    receipt: Option<crate::journal_exchange::ImportReceipt>,
    #[serde(default)]
    promotion: Option<PromotionCommit>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromotionCommit {
    project: PathBuf,
    filename: String,
    prepared: MemoryPromotion,
    events: String,
    events_basis: String,
}

fn exchange_pending_path(hot: &Path) -> PathBuf {
    hot.join("exchange/pending.json")
}

fn ensure_exchange_settled(hot: &Path) -> Result<()> {
    let path = exchange_pending_path(hot);
    if path.try_exists()? {
        let pending: ExchangeTransaction = serde_json::from_slice(&std::fs::read(&path)?)
            .context("cannot read pending journal exchange")?;
        bail!("{}", exchange_refusal(hot, &pending, is_global_dir(hot)?));
    }
    Ok(())
}

/// Why a write is refused while a transaction is pending in `hot`, and the
/// command that finishes it. The global journal is selected by `--global`
/// rather than by the checkout a command runs from, so a remedy that names it
/// without the flag would act on the project journal instead.
fn exchange_refusal(hot: &Path, pending: &ExchangeTransaction, global: bool) -> String {
    let journal = if global {
        "arc journal --global"
    } else {
        "arc journal"
    };
    let path = exchange_pending_path(hot);
    if let Some(receipt) = &pending.receipt {
        return format!("journal exchange is incomplete (transaction {} at {}); run `{journal} import <bundle>` to finish it before writing the journal", receipt.bundle_sha256, path.display());
    }
    let remedy = if let Some(commit) = &pending.promotion {
        format!(
            "ARC_JOURNAL_DIR={} arc journal promote {} --global",
            crate::context::shell_quote(&commit.project.display().to_string()),
            crate::context::shell_quote(&commit.filename)
        )
    } else if global {
        format!("{journal} log recovery 'complete prepared append'")
    } else {
        format!(
            "ARC_JOURNAL_DIR={} arc journal log recovery 'complete prepared append'",
            crate::context::shell_quote(&hot.display().to_string())
        )
    };
    format!("prepared journal write is incomplete at {}; run `{remedy}` to finish it before writing the journal", path.display())
}

/// Publish a prepared journal transaction under its participating journal locks.
/// Commit the pending exchange in `hot`, then note the write in the
/// workspace feed.
fn finish_exchange_transaction(hot: &Path) -> Result<()> {
    let finished = commit_exchange_transaction(hot);
    if finished.is_ok() {
        crate::feed::journal_written(hot);
    }
    finished
}

fn commit_exchange_transaction(hot: &Path) -> Result<()> {
    let path = exchange_pending_path(hot);
    let pending: ExchangeTransaction = serde_json::from_slice(&std::fs::read(&path)?)
        .context("cannot read pending journal exchange")?;
    if let Some(receipt) = &pending.receipt {
        crate::ids::validate_id_component(&receipt.bundle_sha256)?;
    }
    for artifact in &pending.bodies {
        if artifact.file.contains(['/', '\\'])
            || parse_artifact_name(&artifact.file).is_none()
            || !matches!(
                artifact.storage.as_str(),
                crate::journal_exchange::HOT_STORAGE | crate::journal_exchange::COLD_STORAGE
            )
            || artifact.digest != crate::journal_exchange::body_digest(&artifact.body)
        {
            bail!("invalid body in pending journal exchange");
        }
    }
    if pending
        .body_bases
        .as_ref()
        .is_some_and(|bases| bases.len() != pending.bodies.len())
    {
        bail!("invalid body baselines in pending journal exchange");
    }
    if let Some(commit) = &pending.promotion {
        if commit.prepared.global != hot {
            bail!("promotion destination scope changed; recovery refuses");
        }
        if committed_memory_promotion(&commit.project, &commit.filename, &commit.prepared)? {
            return cleanup_exchange_transaction(&path, pending.promotion.as_ref(), |_| Ok(()));
        }
    }
    for (index, artifact) in pending.bodies.iter().enumerate() {
        let current = exchange_body_digest(hot, artifact)?;
        if current.is_none() {
            if let Some(commit) = &pending.promotion {
                let records: Vec<JournalEvent> = event_log_bytes(hot)?
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                if promotion_event_recorded(&records, &commit.prepared.promoted)? {
                    bail!("recorded promotion destination is missing; recovery refuses");
                }
            }
        }
        let matches_base = pending
            .body_bases
            .as_ref()
            .map_or(current.is_none(), |bases| current == bases[index]);
        if !matches_base && current.as_deref() != Some(&artifact.digest) {
            bail!("journal body {} changed after exchange preparation or has no recorded baseline; recovery refuses to overwrite it", artifact.file);
        }
    }
    validate_prepared_log(hot, &pending.events, pending.events_basis.as_deref())?;
    if let Some(commit) = &pending.promotion {
        if commit.prepared.global != hot
            || commit.filename.contains(['/', '\\'])
            || parse_artifact_name(&commit.filename).is_none()
            || std::fs::read_to_string(commit.project.join(&commit.filename))?
                != commit.prepared.body
        {
            bail!("source body or scope changed after promotion preparation; recovery refuses");
        }
        validate_prepared_log(&commit.project, &commit.events, Some(&commit.events_basis))?;
    }
    // Import respects event permissions before publishing bodies; promotion
    // publishes its complete body before recording the relation.
    if pending.promotion.is_none() {
        writable_event_log(hot)?;
    }
    let mut decoded_attachments = Vec::with_capacity(pending.attachments.len());
    for staged in &pending.attachments {
        if !matches!(
            staged.storage.as_str(),
            crate::journal_exchange::HOT_STORAGE | crate::journal_exchange::COLD_STORAGE
        ) {
            bail!("invalid attachment storage tier in pending journal exchange");
        }
        let (id, bytes) = staged.attachment.validate_and_decode()?;
        let dir = if staged.storage == crate::journal_exchange::COLD_STORAGE {
            archive_dir(hot)
        } else {
            hot.to_path_buf()
        };
        attachments::check_destination_available(&dir, &id)?;
        decoded_attachments.push((dir, id, bytes));
    }
    for (dir, id, bytes) in &decoded_attachments {
        attachments::store_bytes(dir, id, bytes, None, None)?;
    }
    for (index, artifact) in pending.bodies.iter().enumerate() {
        let dir = if artifact.storage == crate::journal_exchange::COLD_STORAGE {
            archive_dir(hot)
        } else {
            hot.to_path_buf()
        };
        let destination = dir.join(&artifact.file);
        if pending.promotion.is_some()
            && pending
                .body_bases
                .as_ref()
                .is_some_and(|bases| bases[index].is_none())
        {
            publish_exclusive_body(&destination, artifact.body.as_bytes())?;
        } else {
            publish_exchange_file(&destination, artifact.body.as_bytes())?;
        }
        if std::fs::read(&destination)? != artifact.body.as_bytes() {
            bail!("published journal body failed read-back verification");
        }
    }
    writable_event_log(hot)?;
    publish_exchange_file(&hot.join("events.jsonl"), pending.events.as_bytes())?;
    verify_prepared_log(hot, &pending.events)?;
    if let Some(commit) = &pending.promotion {
        let events = read_events(hot)?;
        if !promotion_event_recorded(&events, &commit.prepared.promoted)? {
            bail!("published promotion event failed replay verification");
        }
        writable_event_log(&commit.project)?;
        publish_exchange_file(
            &commit.project.join("events.jsonl"),
            commit.events.as_bytes(),
        )?;
        verify_prepared_log(&commit.project, &commit.events)?;
        if !promotion_event_recorded(&read_events(&commit.project)?, &commit.prepared.consumed)? {
            bail!("published consumption event failed replay verification");
        }
    }
    if let Some(receipt) = &pending.receipt {
        let receipt_path =
            exchange_imports_dir(hot).join(format!("{}.json", receipt.bundle_sha256));
        publish_exchange_file(&receipt_path, &serde_json::to_vec_pretty(receipt)?)?;
    }
    cleanup_exchange_transaction(&path, pending.promotion.as_ref(), |_| Ok(()))
}

fn cleanup_exchange_transaction(
    path: &Path,
    promotion: Option<&PromotionCommit>,
    mut after_step: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    // The destination record keeps recovery discoverable until source cleanup is durable.
    if let Some(commit) = promotion {
        let intent = promotion_intent(&commit.project, &commit.filename);
        if intent.try_exists()? {
            std::fs::remove_file(&intent)?;
        }
        after_step("source-unlink")?;
        File::open(intent.parent().context("promotion intent has no parent")?)?.sync_all()?;
        after_step("source-sync")?;
    }
    if path.try_exists()? {
        std::fs::remove_file(path)?;
    }
    after_step("global-unlink")?;
    File::open(path.parent().context("pending exchange has no parent")?)?.sync_all()?;
    after_step("global-sync")?;
    Ok(())
}

fn event_log_raw(hot: &Path) -> Result<Vec<u8>> {
    match std::fs::read(hot.join("events.jsonl")) {
        Ok(events) => Ok(events),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn event_log_bytes(hot: &Path) -> Result<String> {
    String::from_utf8(event_log_raw(hot)?)
        .with_context(|| format!("cannot read {}", hot.join("events.jsonl").display()))
}

fn check_event_tail(hot: &Path, events: &[u8]) -> Result<()> {
    if !events.is_empty() && !events.ends_with(b"\n") {
        let path = crate::context::shell_quote(&hot.join("events.jsonl").display().to_string());
        if let Err(recovery) = ensure_exchange_settled(hot) {
            bail!("torn trailing event in {path}; {recovery:#}");
        }
        bail!(
            r#"torn trailing event in {path}; preserve and remove only the incomplete tail with: python3 -c 'import pathlib,sys; p=pathlib.Path(sys.argv[1]); b=p.read_bytes(); backup=p.with_name(p.name+".torn-backup"); backup.open("xb").write(b); p.write_bytes(b[:b.rfind(bytes([10]))+1])' {path}"#
        );
    }
    Ok(())
}

fn validate_prepared_log(hot: &Path, expected: &str, basis: Option<&str>) -> Result<()> {
    let current = event_log_raw(hot)?;
    if basis.map(str::as_bytes) != Some(current.as_slice())
        && !expected.as_bytes().starts_with(&current)
    {
        bail!("journal event log changed after exchange preparation; recovery refuses to overwrite it");
    }
    check_event_tail(hot, expected.as_bytes())
}

fn writable_event_log(hot: &Path) -> Result<()> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(hot.join("events.jsonl"))
        .with_context(|| format!("cannot open {}", hot.join("events.jsonl").display()))?;
    Ok(())
}

fn verify_prepared_log(hot: &Path, expected: &str) -> Result<()> {
    if event_log_bytes(hot)? != expected {
        bail!("published journal events failed read-back verification");
    }
    check_event_tail(hot, expected.as_bytes())
}

/// A complete staged body acquires its final name without replacing any file.
fn publish_exclusive_body(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("promotion body has no parent")?;
    if path.try_exists()? {
        if std::fs::read(path)? != bytes {
            bail!("destination body changed after preparation; recovery refuses");
        }
        sync_exclusive_body(path)?;
        return sync_exclusive_body(dir);
    }
    let staged = dir.join(format!(".exchange-{}.body", ulid::Ulid::new()));
    publish_exchange_file(&staged, bytes)?;
    let result = std::fs::hard_link(&staged, path);
    std::fs::remove_file(&staged)?;
    result.with_context(|| format!("cannot publish exclusive body {}", path.display()))?;
    sync_exclusive_body(dir)?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    static BODY_SYNC_FAILURE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static BODY_SYNCS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn sync_exclusive_body(path: &Path) -> Result<()> {
    #[cfg(test)]
    {
        BODY_SYNCS.with(|paths| paths.borrow_mut().push(path.to_path_buf()));
        if BODY_SYNC_FAILURE.with(|failure| failure.borrow().as_deref() == Some(path)) {
            bail!("injected body sync failure");
        }
    }
    File::open(path)?.sync_all().map_err(Into::into)
}

fn promotion_intent(project: &Path, filename: &str) -> PathBuf {
    project.join(".promotions").join(format!("{filename}.json"))
}

fn prepared_event_log(hot: &Path, event: &JournalEvent) -> Result<(String, String)> {
    let current = event_log_bytes(hot)?;
    let mut basis = current.clone();
    let line = format!("{}\n", serde_json::to_string(event)?);
    if !basis.is_empty() && !basis.ends_with('\n') {
        let boundary = basis.rfind('\n').map_or(0, |index| index + 1);
        if !line.starts_with(&basis[boundary..]) {
            check_event_tail(hot, basis.as_bytes())?;
        }
        basis.truncate(boundary);
    }
    let present = basis.lines().any(|record| {
        serde_json::from_str::<serde_json::Value>(record).ok() == serde_json::to_value(event).ok()
    });
    if !present {
        basis.push_str(&line);
    }
    Ok((basis, current))
}

fn stage_memory_promotion(
    project: &Path,
    filename: &str,
    prepared: &MemoryPromotion,
) -> Result<()> {
    let global = &prepared.global;
    if global != &config::global_journal_dir()? {
        bail!("global journal changed after promotion preparation; recovery refuses");
    }
    if std::fs::read_to_string(project.join(filename))? != prepared.body {
        bail!("source body changed after promotion preparation; recovery refuses");
    }
    let successor = prepared
        .promoted
        .file
        .as_deref()
        .context("promotion has no destination")?;
    if successor.contains(['/', '\\'])
        || parse_artifact_name(successor).is_none()
        || prepared.consumed.file.as_deref() != Some(filename)
    {
        bail!("invalid pending memory promotion; recovery refuses");
    }
    let artifact = crate::journal_exchange::BundledArtifact {
        file: successor.to_string(),
        storage: crate::journal_exchange::HOT_STORAGE.to_string(),
        digest: crate::journal_exchange::body_digest(&prepared.body),
        body: prepared.body.clone(),
        events: vec![serde_json::value::to_raw_value(&prepared.promoted)?],
    };
    let current = exchange_body_digest(global, &artifact)?;
    if current
        .as_deref()
        .is_some_and(|digest| digest != artifact.digest)
    {
        bail!("destination body changed after promotion preparation; recovery refuses");
    }
    let (events, events_basis) = prepared_event_log(global, &prepared.promoted)?;
    let (source_events, source_basis) = prepared_event_log(project, &prepared.consumed)?;
    let source_records: Vec<JournalEvent> = source_basis
        .lines()
        .filter_map(|line| serde_json::from_str::<JournalEvent>(line).ok())
        .filter(JournalEvent::known)
        .collect();
    ensure_storage_settled(project, &source_records, filename)?;
    if is_consumed(&source_records, filename)
        && !promotion_event_recorded(&source_records, &prepared.consumed)?
    {
        bail!("source was consumed outside the pending promotion; recovery refuses");
    }
    if !open_artifact_claims(&source_records, filename).is_empty()
        || !unanswered_questions(&source_records, filename).is_empty()
    {
        bail!("source claims or questions changed after promotion preparation; recovery refuses");
    }
    let global_records: Vec<JournalEvent> = events_basis
        .lines()
        .filter_map(|line| serde_json::from_str::<JournalEvent>(line).ok())
        .filter(JournalEvent::known)
        .collect();
    if current.is_none()
        && (promotion_event_recorded(&global_records, &prepared.promoted)?
            || promotion_event_recorded(&source_records, &prepared.consumed)?)
    {
        bail!("recorded promotion destination is missing; recovery refuses");
    }
    let mut staged_attachments = Vec::new();
    for id in attachments::referenced_for_artifact(&prepared.body, &source_records, filename) {
        attachments::check_destination_available(global, &id)?;
        match attachments::read_verified(project, &id) {
            attachments::ReadOutcome::Available { bytes, .. } => {
                staged_attachments.push(StagedAttachment {
                    storage: crate::journal_exchange::HOT_STORAGE.to_string(),
                    attachment: attachments::BundledAttachment::from_verified(&id, &bytes),
                });
            }
            attachments::ReadOutcome::Missing => {
                bail!(
                    "{filename} references {}, which is missing from {}; cannot promote",
                    id.rel_path(),
                    project.display()
                );
            }
            attachments::ReadOutcome::Corrupt(reason) => {
                bail!(
                    "{filename} references {}, which is corrupt ({reason}); cannot promote",
                    id.rel_path()
                );
            }
        }
    }
    let pending = ExchangeTransaction {
        bodies: vec![artifact],
        body_bases: Some(vec![None]),
        attachments: staged_attachments,
        events,
        events_basis: Some(events_basis),
        receipt: None,
        promotion: Some(PromotionCommit {
            project: project.to_path_buf(),
            filename: filename.to_string(),
            prepared: prepared.clone(),
            events: source_events,
            events_basis: source_basis,
        }),
    };
    publish_exchange_file(
        &exchange_pending_path(global),
        &serde_json::to_vec(&pending)?,
    )
}

fn recover_memory_promotion(project: &Path, filename: &str) -> Result<()> {
    let intent = promotion_intent(project, filename);
    let bytes = match std::fs::read(&intent) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let prepared: MemoryPromotion = serde_json::from_slice(&bytes)?;
    if prepared.global != config::global_journal_dir()? {
        bail!("global journal changed after promotion preparation; recovery refuses");
    }
    let _source = lock_journal_file_for_exchange(project, JOURNAL_TRANSITION_LOCK, "transition")?;
    let _destination =
        lock_journal_file_for_exchange(&prepared.global, JOURNAL_TRANSITION_LOCK, "transition")?;
    let _source_events = lock_journal_file_for_exchange(project, JOURNAL_EVENTS_LOCK, "events")?;
    let _destination_events =
        lock_journal_file_for_exchange(&prepared.global, JOURNAL_EVENTS_LOCK, "events")?;
    if !intent.try_exists()? {
        return Ok(());
    }
    if !exchange_pending_path(&prepared.global).try_exists()? {
        if committed_memory_promotion(project, filename, &prepared)? {
            std::fs::remove_file(&intent)?;
            File::open(intent.parent().context("promotion intent has no parent")?)?.sync_all()?;
            return Ok(());
        }
        stage_memory_promotion(project, filename, &prepared)?;
    } else {
        let pending: ExchangeTransaction =
            serde_json::from_slice(&std::fs::read(exchange_pending_path(&prepared.global))?)?;
        if !pending
            .promotion
            .as_ref()
            .is_some_and(|commit| commit.project == project && commit.filename == filename)
        {
            bail!("journal exchange is incomplete; finish its import before promotion recovery");
        }
    }
    finish_exchange_transaction(&prepared.global)
}

/// Exact committed relations need only metadata cleanup, even after archival.
fn committed_memory_promotion(
    project: &Path,
    filename: &str,
    prepared: &MemoryPromotion,
) -> Result<bool> {
    let successor = prepared
        .promoted
        .file
        .as_deref()
        .context("promotion has no destination")?;
    if filename.contains(['/', '\\'])
        || parse_artifact_name(filename).is_none()
        || successor.contains(['/', '\\'])
        || parse_artifact_name(successor).is_none()
        || prepared.consumed.file.as_deref() != Some(filename)
    {
        bail!("invalid pending memory promotion; recovery refuses");
    }
    for dir in [project, prepared.global.as_path()] {
        let bytes = event_log_raw(dir)?;
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            return Ok(false);
        }
    }
    let source_events = read_events(project)?;
    let destination_events = read_events(&prepared.global)?;
    if !promotion_event_recorded(&source_events, &prepared.consumed)?
        || !promotion_event_recorded(&destination_events, &prepared.promoted)?
    {
        return Ok(false);
    }
    for (dir, file, events) in [
        (project, filename, source_events),
        (prepared.global.as_path(), successor, destination_events),
    ] {
        ensure_storage_settled(dir, &events, file)?;
        let path = artifact_body_path(dir, file)
            .context("recorded promotion body is missing; recovery refuses")?;
        if std::fs::read(path)? != prepared.body.as_bytes() {
            bail!("committed promotion body changed after preparation; recovery refuses");
        }
    }
    Ok(true)
}

/// Ordinary writers settle prepared appends and promotions before taking their lock.
fn recover_journal_writes(hot: &Path) -> Result<()> {
    let path = exchange_pending_path(hot);
    // A concurrent writer can finish and remove its intent before this
    // reader opens it. The lock holder rechecks the current transaction.
    let intent = match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(bytes) = intent {
        let pending: ExchangeTransaction = serde_json::from_slice(&bytes)?;
        if let Some(commit) = &pending.promotion {
            if promotion_intent(&commit.project, &commit.filename).try_exists()? {
                recover_memory_promotion(&commit.project, &commit.filename)?;
            } else {
                let _source = lock_journal_file_for_exchange(
                    &commit.project,
                    JOURNAL_TRANSITION_LOCK,
                    "transition",
                )?;
                let _destination =
                    lock_journal_file_for_exchange(hot, JOURNAL_TRANSITION_LOCK, "transition")?;
                let _source_events =
                    lock_journal_file_for_exchange(&commit.project, JOURNAL_EVENTS_LOCK, "events")?;
                let _destination_events =
                    lock_journal_file_for_exchange(hot, JOURNAL_EVENTS_LOCK, "events")?;
                finish_exchange_transaction(hot)?;
            }
        } else if pending.receipt.is_none() {
            let _events = lock_journal_file_for_exchange(hot, JOURNAL_EVENTS_LOCK, "events")?;
            if path.try_exists()? {
                let current: ExchangeTransaction = serde_json::from_slice(&std::fs::read(&path)?)?;
                if current.receipt.is_some() || current.promotion.is_some() {
                    ensure_exchange_settled(hot)?;
                }
                finish_exchange_transaction(hot)?;
            }
        }
    }
    let intents = hot.join(".promotions");
    if intents.is_dir() {
        for entry in std::fs::read_dir(intents)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if let Some(filename) = name.strip_suffix(".json") {
                recover_memory_promotion(hot, filename)?;
            }
        }
    }
    Ok(())
}

fn exchange_body_digest(
    hot: &Path,
    artifact: &crate::journal_exchange::BundledArtifact,
) -> Result<Option<String>> {
    let dir = if artifact.storage == crate::journal_exchange::COLD_STORAGE {
        archive_dir(hot)
    } else {
        hot.to_path_buf()
    };
    let path = dir.join(&artifact.file);
    path.is_file().then(|| body_digest(&path)).transpose()
}

/// Publish complete bytes by rename, preserving permissions and syncing the directory.
fn publish_exchange_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .context("journal exchange file has no parent")?;
    std::fs::create_dir_all(dir)?;
    let staging = dir.join(format!(".exchange-{}.tmp", ulid::Ulid::new()));
    let mut created = false;
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        created = true;
        if let Ok(metadata) = std::fs::metadata(path) {
            file.set_permissions(metadata.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&staging, path)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() && created {
        let _ = std::fs::remove_file(&staging);
    }
    result.with_context(|| format!("cannot publish {}", path.display()))
}

/// A live claim arriving with a bundle on an artifact a live local claim
/// holds. Resolution is the ordinary takeover path; the import records
/// nothing on either claim's behalf.
struct ExchangeClaimContest {
    file: String,
    local_replica: String,
    local_owner: String,
    incoming_replica: String,
    incoming_owner: String,
}

impl ExchangeClaimContest {
    fn render(&self) -> String {
        format!(
            "claim contest on artifact {}: replica {} holds a live local claim by {}; \
             incoming replica {} holds a live claim by {}",
            self.file,
            self.local_replica,
            self.local_owner,
            self.incoming_replica,
            self.incoming_owner
        )
    }
}

fn exchange_claim_contest(
    local_events: &[JournalEvent],
    new_events: &[JournalEvent],
    file: &str,
    local_replica: &ReplicaIdentity,
    source_replica: &ReplicaIdentity,
    now: DateTime<Utc>,
) -> Option<ExchangeClaimContest> {
    let local = artifact_claims(local_events, file);
    let local_live = local
        .iter()
        .find(|claim| claim.is_open() && state::claim_timing_at(&claim.state, now).active)?;
    let incoming = artifact_claims(new_events, file);
    let incoming_live = incoming
        .iter()
        .find(|claim| claim.is_open() && state::claim_timing_at(&claim.state, now).active)?;
    if local
        .iter()
        .any(|claim| claim.state.claim_id == incoming_live.state.claim_id)
    {
        return None;
    }
    Some(ExchangeClaimContest {
        file: file.to_string(),
        local_replica: local_replica.name.clone(),
        local_owner: local_live.state.owner.actor.clone(),
        incoming_replica: source_replica.name.clone(),
        incoming_owner: incoming_live.state.owner.actor.clone(),
    })
}

const SPOOL_SCHEMA: &str = "arc-journal-spool/2";

/// The spool version whose events always carried a harness and session. Its
/// writes are still filed.
const SPOOL_SCHEMA_V1: &str = "arc-journal-spool/1";
const OUTBOX_DIR: &str = "outbox";

/// One journal write held in the repository for a later caller to file.
///
/// The journal lives outside the repository, so a process sandboxed to the
/// repository it is editing cannot write one. Its deferrals would survive only
/// in a transcript, which makes the record depend on somebody relaying it by
/// hand. A spooled write is the same write, parked where the sandbox does
/// reach, carrying the identity of whoever made it so promotion adds a carrier
/// rather than replacing an author.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SpooledWrite {
    schema: String,
    /// The artifact this write would have created. Absent for a log line,
    /// which creates none; present exactly when `body` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    event: JournalEvent,
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<attachments::BundledAttachment>,
}

/// The outbox a checkout rooted at `toplevel` holds. A linked worktree is its
/// own toplevel, so each change's spool lives inside the worktree that made it
/// and disappears with that worktree.
fn outbox_in(toplevel: &Path) -> PathBuf {
    toplevel.join(".arc").join(OUTBOX_DIR)
}

/// The repository-local outbox, beside the ledger's other repository state.
fn outbox_dir(cwd: &Path) -> Result<PathBuf> {
    let toplevel = crate::gitio::toplevel(cwd)
        .context("cannot spool a journal write outside a Git repository")?;
    Ok(outbox_in(&toplevel))
}

/// Create the outbox, ignored by the repository that holds it. A spooled write
/// is in-flight state, not project content, and committing one would file it
/// into history instead of the journal.
fn ensure_outbox(dir: &Path, checkout: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create outbox {}", dir.display()))?;
    let ignore = dir.join(".gitignore");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ignore)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(b"*\n")?;
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata()?;
            let owner = OutboxOwner {
                device: metadata.dev(),
                inode: metadata.ino(),
                emptied: false,
            };
            // Ownership grants cleanup permission; spooling needs only the outbox.
            let _ = outbox_owner_path(checkout)
                .and_then(|path| Ok(std::fs::write(path, serde_json::to_vec(&owner)?)?));
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot write {}", ignore.display()))
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct OutboxOwner {
    device: u64,
    inode: u64,
    emptied: bool,
}

fn outbox_owner_path(checkout: &Path) -> Result<PathBuf> {
    Ok(
        PathBuf::from(gitio::git(checkout, &["rev-parse", "--absolute-git-dir"])?)
            .join("arc-outbox-owner"),
    )
}

fn outbox_owner(checkout: &Path) -> Result<Option<OutboxOwner>> {
    use std::os::unix::fs::MetadataExt;
    let owner = std::fs::read(outbox_owner_path(checkout)?)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<OutboxOwner>(&bytes).ok());
    let metadata = std::fs::symlink_metadata(outbox_in(checkout).join(".gitignore")).ok();
    Ok(owner.filter(|owner| {
        metadata.is_some_and(|metadata| {
            metadata.is_file() && metadata.dev() == owner.device && metadata.ino() == owner.inode
        })
    }))
}

/// Cleanup requires ownership and a successful promotion in this checkout.
pub(crate) fn outbox_emptied_by_arc(checkout: &Path) -> Result<bool> {
    Ok(outbox_owner(checkout)?.is_some_and(|owner| owner.emptied))
}

/// Whether a failed write means the journal is out of reach, rather than the
/// write being wrong. A directory this process may not create or write is the
/// sandbox case the outbox exists for; every other failure is a real one and
/// is reported rather than quietly diverted.
fn out_of_reach(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ReadOnlyFilesystem
            )
        })
    })
}

/// Park one write in the outbox and say where it went.
fn spool_write(
    ctx: &Ctx,
    stamp: &str,
    kind: &str,
    topic: &str,
    event: &JournalEvent,
    body: Option<&str>,
    attachments: Vec<attachments::BundledAttachment>,
) -> Result<i32> {
    let dir = outbox_dir(&ctx.cwd)?;
    ensure_outbox(&dir, &ctx.cwd)?;
    let name = uniquified(&format!("{stamp}-{kind}-{topic}.json"), |candidate| {
        dir.join(candidate).exists()
    })?;
    let path = dir.join(&name);
    let spooled = SpooledWrite {
        schema: SPOOL_SCHEMA.to_string(),
        filename: event.file.clone(),
        event: event.clone(),
        body: body.map(str::to_string),
        attachments,
    };
    let contents = serde_json::to_string_pretty(&spooled)?;
    // Exclusive creation, like the artifact write it stands in for: a
    // collision that survives name allocation must fail loudly rather than
    // overwrite a write nobody has filed yet.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| {
                format!(
                    "cannot create {} (a spooled write with this second's timestamp already exists)",
                    path.display()
                )
            })?;
        f.write_all(contents.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    println!("spooled: {}", path.display());
    Ok(0)
}

/// Every spool file, in timestamp order. The name carries the stamp, so
/// sorting by it orders the writes as they were made.
fn spooled_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// List what is waiting in the outbox, or file it into the journal.
fn spool(ctx: &Ctx, promote: bool) -> Result<i32> {
    let dir = outbox_dir(&ctx.cwd)?;
    let paths = spooled_paths(&dir)?;
    if paths.is_empty() {
        println!("no spooled writes  {}", dir.display());
        return Ok(0);
    }
    if !promote {
        println!("{} spooled write(s)  {}", paths.len(), dir.display());
        for path in &paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match read_spooled(path) {
                Ok(spooled) => println!(
                    "  {name}  {}  {}",
                    spooled.event.event,
                    spooled.filename.as_deref().unwrap_or_else(|| spooled
                        .event
                        .message
                        .as_deref()
                        .unwrap_or(""))
                ),
                Err(error) => println!("  {name}  unreadable: {error:#}"),
            }
        }
        println!("file them with: arc journal spool --promote");
        return Ok(0);
    }

    promote_outbox(ctx, &paths)?;
    Ok(0)
}

/// File everything waiting in one outbox, saying what moved and what stayed.
///
/// The spool file is the only copy of a write until its event is appended, so
/// a file that cannot be read or filed is left where it is and reported. The
/// caller supplies the paths, so the same promotion serves an outbox in this
/// checkout and one in a change's worktree.
fn promote_outbox(ctx: &Ctx, paths: &[PathBuf]) -> Result<()> {
    use crate::operation_println as println;
    let journal = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&journal)?;
    std::fs::create_dir_all(&journal)
        .with_context(|| format!("cannot create archive dir {}", journal.display()))?;
    let promoter = promoting_actor(ctx);
    let mut promoted = 0usize;
    let mut kept = 0usize;
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // A file arc cannot read is reported and left where it is: deleting a
        // write nobody could file would destroy the only copy of it.
        let spooled = match read_spooled(path) {
            Ok(spooled) => spooled,
            Err(error) => {
                println!("kept {name}: {error:#}");
                kept += 1;
                continue;
            }
        };
        match promote_one(ctx, &journal, &spooled, promoter.as_deref()) {
            Ok(filed) => {
                // The spool file is the only copy until the event is appended,
                // so it is removed last and never before.
                std::fs::remove_file(path)
                    .with_context(|| format!("cannot remove {}", path.display()))?;
                println!("promoted {name}{filed}");
                promoted += 1;
            }
            Err(error) => {
                println!("kept {name}: {error:#}");
                kept += 1;
            }
        }
    }
    if promoted > 0 && kept == 0 {
        if let Some(path) = paths.first() {
            let checkout = path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .context("outbox path has no checkout")?;
            if let Some(mut owner) = outbox_owner(checkout)? {
                owner.emptied = true;
                std::fs::write(outbox_owner_path(checkout)?, serde_json::to_vec(&owner)?)?;
            }
        }
    }
    println!("promoted {promoted}, kept {kept}");
    Ok(())
}

/// File any journal writes an executor spooled in `worktree`.
///
/// An executor that cannot reach the journal spools into the outbox of the
/// worktree it is confined to, and that outbox is deleted with the worktree.
/// Promotion therefore belongs to every command that reads a change's
/// worktree, and it is advisory: a spool that cannot be filed from here is
/// named and left intact, never a reason to stop the command that found it.
///
/// Promotion empties the outbox it reads, so a sandbox bounds which worktree
/// it will look in: a recorded checkout outside the prefix keeps its spool.
pub fn promote_worktree_spool(ctx: &Ctx, worktree: &Path) {
    use crate::operation_println as println;
    if !ctx.admits_path(worktree) {
        return;
    }
    let Some((dir, paths)) = waiting_spool(worktree) else {
        return;
    };
    println!("spool: {} write(s)  {}", paths.len(), dir.display());
    if let Err(error) = promote_outbox(ctx, &paths) {
        eprintln!(
            "warning: spooled journal writes in {} were left unfiled ({error:#}); file them with \
             `arc journal spool --promote` from {}",
            dir.display(),
            worktree.display()
        );
    }
}

/// The outbox of `worktree` and the writes waiting in it, or `None` when none
/// are. A pure read: reporting a spool must not create the directory that
/// would hold one, and a pruned worktree simply has nothing waiting.
pub fn waiting_spool(worktree: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let dir = outbox_in(worktree);
    let paths = spooled_paths(&dir).ok()?;
    (!paths.is_empty()).then_some((dir, paths))
}

fn read_spooled(path: &Path) -> Result<SpooledWrite> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let spooled: SpooledWrite = serde_json::from_str(&text)
        .with_context(|| format!("malformed spooled write in {}", path.display()))?;
    if spooled.schema != SPOOL_SCHEMA && spooled.schema != SPOOL_SCHEMA_V1 {
        bail!(
            "spooled write in {} is {}, not {SPOOL_SCHEMA}",
            path.display(),
            spooled.schema
        );
    }
    if spooled.filename.is_some() != spooled.body.is_some() {
        bail!(
            "spooled write in {} names an artifact without a body, or the reverse",
            path.display()
        );
    }
    for attachment in &spooled.attachments {
        attachment.validate_and_decode()?;
    }
    Ok(spooled)
}

/// File one spooled write, attachments and artifact first and event last.
fn promote_one(
    ctx: &Ctx,
    journal: &Path,
    spooled: &SpooledWrite,
    promoter: Option<&str>,
) -> Result<String> {
    let mut filed = String::new();
    // The identity is carried verbatim: promotion records who filed the write,
    // never who moved it. The promoting caller is named beside it.
    let mut event = spooled.event.clone();
    if event.item_key.is_some() {
        if let Some(existing) = already_recorded(
            &read_events(journal)?,
            event.source.as_ref(),
            event.item_key.as_deref(),
        ) {
            bail!("{existing}; source item already filed");
        }
    }
    let mut decoded_attachments = Vec::with_capacity(spooled.attachments.len());
    for attachment in &spooled.attachments {
        let (id, bytes) = attachment.validate_and_decode()?;
        attachments::check_destination_available(journal, &id)?;
        decoded_attachments.push((id, bytes));
    }
    for (id, bytes) in &decoded_attachments {
        attachments::store_bytes(journal, id, bytes, None, None)?;
    }
    if let (Some(filename), Some(body)) = (&spooled.filename, &spooled.body) {
        let (_, _) = check_artifact_name(ctx, filename)?;
        // The name is allocated where the journal is reachable, which is here
        // rather than where the write was parked: what a spooled artifact
        // collides with is whatever was filed while it waited.
        let filename = allocate_artifact_name(journal, filename)?;
        let path = journal.join(&filename);
        create_artifact(journal, &path, body)?;
        event.file = Some(filename);
        filed = format!(" -> {}", path.display());
    }
    event.promoted_by = promoter.map(str::to_string);
    append_event(ctx, journal, &event)?;
    Ok(filed)
}

/// Who is filing a spooled write. A declared actor names them; without one,
/// the harness is all that is known, and naming it is better than a promotion
/// that says nobody carried it. With neither, nobody is named.
fn promoting_actor(ctx: &Ctx) -> Option<String> {
    declared_actor(ctx).or_else(|| identity(ctx).0)
}

/// Whether the journal directory can be written, and where writes go when it
/// cannot. Reported rather than enforced: an unwritable journal is the case
/// the outbox exists for, not a failure.
pub fn writability(cwd: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    let dir = resolve_dir(cwd)?;
    let probe = std::fs::create_dir_all(&dir).and_then(|()| {
        let path = dir.join(format!(".probe-{}.tmp", crate::ids::new_identifier()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        std::fs::remove_file(&path)
    });
    match probe {
        Ok(()) => Ok((dir, None)),
        Err(_) => Ok((dir, Some(outbox_dir(cwd)?))),
    }
}

#[derive(Serialize)]
struct DoctorFinding {
    code: &'static str,
    detail: String,
}

#[derive(Serialize)]
struct DoctorReport {
    dir: String,
    problems: Vec<DoctorFinding>,
    advice: Vec<DoctorFinding>,
}

fn known_kind(kind: &str) -> bool {
    recognized_journal_kinds().any(|value| value == kind)
}

/// Whether a directory holds what a journal holds. A rebind moves whatever it
/// is given, so it should not be given an arbitrary directory.
fn looks_like_a_journal(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().to_string();
        if name == "events.jsonl"
            || name == "bindings.jsonl"
            || parse_artifact_name(&name).is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Remove a target journal that holds only its binding and journal-lock
/// metadata, so the adopted journal can be renamed into its place.
fn clear_bound_target(target: &Path) -> Result<()> {
    let lock_dir = target.join(JOURNAL_LOCK_DIR);
    if lock_dir.exists() && !holds_only_journal_locks(&lock_dir)? {
        bail!(
            "cannot replace internal lock dir {} because it holds unexpected content",
            lock_dir.display()
        );
    }
    for name in [JOURNAL_TRANSITION_LOCK, JOURNAL_EVENTS_LOCK] {
        let lock = lock_dir.join(name);
        if lock.is_file() {
            std::fs::remove_file(&lock)
                .with_context(|| format!("cannot remove {}", lock.display()))?;
        }
    }
    if lock_dir.is_dir() {
        std::fs::remove_dir(&lock_dir)
            .with_context(|| format!("cannot replace internal lock dir {}", lock_dir.display()))?;
    }
    let stale = bindings_path(target);
    if stale.is_file() {
        std::fs::remove_file(&stale)
            .with_context(|| format!("cannot remove {}", stale.display()))?;
    }
    std::fs::remove_dir(target)
        .with_context(|| format!("cannot replace empty {}", target.display()))
}

fn holds_only_journal_locks(lock_dir: &Path) -> Result<bool> {
    if !lock_dir.is_dir() {
        return Ok(false);
    }
    for entry in std::fs::read_dir(lock_dir)? {
        let entry = entry?;
        if (entry.file_name() != JOURNAL_TRANSITION_LOCK
            && entry.file_name() != JOURNAL_EVENTS_LOCK)
            || !entry.file_type()?.is_file()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a journal holds anything a rebind could destroy by merging.
///
/// Bindings and journal locks are not history. A binding says which project
/// the directory belongs to, which is exactly what a rebind is about to
/// restate. The lock directory is arc-owned coordination metadata. Neither may
/// close the recovery path for a journal freshly created at a moved project's
/// new location.
fn holds_history(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "bindings.jsonl"
            || (name == JOURNAL_LOCK_DIR && holds_only_journal_locks(&entry.path())?)
        {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

/// Adopt an orphaned journal for the project standing here.
///
/// The move is recorded rather than performed as an untracked `mv`, so the
/// journal states both where it came from and where it belongs. Nothing is
/// inferred: the operator names the source, and a target that already holds
/// content is refused, because concatenating two event logs destroys which
/// history came from which project.
fn rebind(ctx: &Ctx, from: &str) -> Result<i32> {
    let source = config::expand_tilde(from)?;
    if !source.is_dir() {
        bail!("no journal at {}", source.display());
    }
    let resolution = resolve(&ctx.cwd)?;
    let target = resolution.directory;
    let anchor = resolution
        .anchor
        .context("this project has no stable journal anchor to rebind to")?;
    let anchor = anchor.display().to_string();
    if source == target {
        bail!("{} is already this project's journal", source.display());
    }
    let _source = lock_journal_transition(&source)?;
    let _target = lock_journal_transition(&target)?;
    // Every refusal happens before anything moves, so a rebind either does the
    // whole thing or leaves both journals exactly as they were.
    if !looks_like_a_journal(&source)? {
        bail!(
            "{} does not look like a journal: no artifacts and no event log",
            source.display()
        );
    }
    let recorded = recorded_anchor(&source)?;
    if let Some(recorded) = recorded.as_deref() {
        if Path::new(recorded).is_dir() && Path::new(recorded) != Path::new(&anchor) {
            bail!(
                "{} belongs to {recorded}, which still exists. Adopting it would take a live \
                 project's history",
                source.display()
            );
        }
    }
    if target.is_dir() && holds_history(&target)? {
        bail!(
            "target journal {} already holds content; merging two histories is not something \
             a rebind can do without losing which came from where",
            target.display()
        );
    }
    let source_archive = archive_dir(&source);
    let target_archive = archive_dir(&target);
    if target_archive.exists() {
        bail!(
            "{} exists and did not come from {}; move or remove it before rebinding, so cold \
             history stays attached to the journal it belongs to",
            target_archive.display(),
            source.display()
        );
    }
    let previous = recorded.unwrap_or_else(|| source.display().to_string());

    // Order matters more than atomicity here, because no filesystem offers a
    // two-directory move that either happens or does not. So the record is
    // written first, into the journal that is about to travel: a rebind that
    // fails afterwards leaves a journal that states what was attempted, and
    // one that fails here has moved nothing at all.
    let (harness, session) = identity(ctx);
    append_binding(
        &source,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "rebound".to_string(),
            anchor: anchor.clone(),
            previous_anchor: Some(previous.clone()),
            harness,
            session,
            reason: None,
        },
    )?;

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    // The cold archive moves first: it is the half nobody looks at, so a
    // failure there is recoverable while the hot journal is still in place.
    let mut archive_moved = false;
    if source_archive.is_dir() {
        std::fs::rename(&source_archive, &target_archive).with_context(|| {
            format!(
                "cannot move {} to {}",
                source_archive.display(),
                target_archive.display()
            )
        })?;
        archive_moved = true;
    }
    if target.is_dir() {
        // Only arc-owned binding and journal-lock metadata can be here —
        // `holds_history` refused anything else. Clearing it last keeps the
        // window in which the target is unbound as short as the move allows:
        // everything that can fail on its own has already succeeded, and only
        // the rename remains.
        if let Err(error) = clear_bound_target(&target) {
            // The archive has already moved, so put it back before failing:
            // a retry should start from where it began, not from half a move.
            if archive_moved {
                if let Err(rollback) = std::fs::rename(&target_archive, &source_archive) {
                    bail!(
                        "{error}. Its cold archive is now at {} and could not be put back: \
                         {rollback}",
                        target_archive.display()
                    );
                }
            }
            return Err(error);
        }
    }
    if let Err(error) = std::fs::rename(&source, &target) {
        // A rename across filesystems cannot be atomic. Put back what did
        // move, and say precisely what is where if even that fails.
        if archive_moved {
            if let Err(rollback) = std::fs::rename(&target_archive, &source_archive) {
                bail!(
                    "cannot move {} to {}: {error}. Its cold archive is now at {} and could not \
                     be put back: {rollback}",
                    source.display(),
                    target.display(),
                    target_archive.display()
                );
            }
        }
        if let Err(restore) = std::fs::create_dir_all(&target) {
            bail!(
                "cannot move {} to {}: {error}. The empty target could not be recreated \
                 either: {restore}",
                source.display(),
                target.display()
            );
        }
        bail!(
            "cannot move {} to {}: {error}. Nothing moved. If they are on different \
             filesystems, copy the directory across and run this again",
            source.display(),
            target.display()
        );
    }

    println!("{}", target.display());
    println!("rebound: {previous} -> {anchor}");
    Ok(0)
}

/// Journals beside this one that were written for a project of this name,
/// when this one is empty.
///
/// The comparison is between recorded anchors, not between directory names:
/// a slug is a path with its separators flattened, so the last hyphen in it
/// may be part of the project's own name rather than a separator, and two
/// unrelated projects ending in `-api` would otherwise look like one moved
/// project. A journal with no recorded binding is not a candidate — the answer
/// improves as bindings accumulate rather than being guessed at.
///
/// This is a hint and never an instruction: merging two journals that both
/// hold history is worse than leaving one orphaned, because an orphan is at
/// least still separable.
fn split_journal_candidates(dir: &Path, anchor: Option<&Path>) -> Result<Vec<PathBuf>> {
    if dir.is_dir() && holds_history(dir)? {
        return Ok(Vec::new());
    }
    let (Some(root), Some(basename)) = (dir.parent(), anchor.and_then(|a| a.file_name())) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(found);
    };
    for entry in entries {
        let candidate = entry?.path();
        if candidate == dir || !candidate.is_dir() {
            continue;
        }
        // The cold archive of another journal is not a rename target.
        if candidate
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("-archive"))
        {
            continue;
        }
        let Some(recorded) = recorded_anchor(&candidate)? else {
            continue;
        };
        // A journal whose project still exists belongs to that project,
        // however its name reads. Only an orphan can be one this project left
        // behind.
        if Path::new(&recorded).is_dir() {
            continue;
        }
        if Path::new(&recorded).file_name() == Some(basename)
            && std::fs::read_dir(&candidate)?.next().is_some()
        {
            found.push(candidate);
        }
    }
    found.sort();
    Ok(found)
}

/// Check the three durable pieces of a kind transition against one another.
///
/// A transition is written as a relation event, a successor artifact, and a
/// superseded retirement event. The writes cannot share one filesystem
/// transaction, so every incomplete combination must remain visible to the
/// repair surface instead of looking like an ordinary queue item.
fn inspect_transition_integrity(
    dir: &Path,
    cold: &Path,
    hot_files: &[String],
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    let mut relations = HashSet::new();
    let mut relation_counts = HashMap::new();
    for event in events.iter().filter(|event| event.event == "transition") {
        let (Some(successor), Some(source)) = (event.file.as_deref(), event.supersedes.as_deref())
        else {
            continue;
        };
        let key = (source.to_string(), successor.to_string());
        *relation_counts.entry(key.clone()).or_insert(0usize) += 1;
        relations.insert(key.clone());

        // A relocated end of the relation is accounted for by its tombstone.
        let mut issues = Vec::new();
        if !dir.join(source).is_file()
            && !cold.join(source).is_file()
            && relocation(events, source).is_none()
        {
            issues.push("the source artifact is missing");
        }
        let successor_path = [dir.join(successor), cold.join(successor)]
            .into_iter()
            .find(|path| path.is_file());
        match successor_path {
            None if relocation(events, successor).is_some() => {}
            None => issues.push("the successor artifact is missing"),
            Some(path) if artifact_supersedes(&path).as_deref() != Some(source) => {
                issues.push("the successor does not carry the supersedes link")
            }
            Some(_) if !event.creates_artifact(dir, events) => {
                issues.push("the successor body has no complete publication evidence")
            }
            Some(_) => {}
        }
        if !events.iter().any(|candidate| {
            candidate.event == "consumed"
                && candidate.file.as_deref() == Some(source)
                && candidate.outcome.as_deref() == Some(ConsumeOutcome::Superseded.as_str())
        }) {
            issues.push("the source has no superseded retirement event");
        }
        if relation_counts[&key] > 1 {
            issues.push("the relation event is duplicated");
        }
        if !issues.is_empty() {
            problems.push(DoctorFinding {
                code: "incomplete-transition",
                detail: format!("{source} -> {successor}: {}", issues.join("; ")),
            });
        }
    }

    let mut artifacts = Vec::new();
    for (storage, names) in [
        ("hot", hot_files.to_vec()),
        ("cold", sorted_artifact_names(cold)?),
    ] {
        for name in names {
            let path = if storage == "hot" {
                dir.join(&name)
            } else {
                cold.join(&name)
            };
            if let Some(source) = artifact_supersedes(&path) {
                artifacts.push((source, name, storage));
            }
        }
    }
    for (source, successor, storage) in artifacts {
        if !relations.contains(&(source.clone(), successor.clone())) {
            problems.push(DoctorFinding {
                code: "incomplete-transition",
                detail: format!(
                    "{storage} artifact {successor} supersedes {source} without a transition relation event"
                ),
            });
        }
    }
    Ok(())
}

/// A fork marker must carry an absolute worktree path. Resolving a relative
/// path against the caller would make the same repository name a different
/// checkout from different worktrees, and there is no recorded anchor that
/// can recover the old meaning safely.
fn inspect_fork_marker_paths(
    dir: &Path,
    hot_files: &[String],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    for name in hot_files {
        let Some((_, topic, kind)) = parse_artifact_name(name) else {
            continue;
        };
        if kind != JournalKind::Plan.as_str() || !topic.starts_with("fork-") {
            continue;
        }
        let body = std::fs::read_to_string(dir.join(name))
            .with_context(|| format!("cannot read {}", dir.join(name).display()))?;
        let Some(recorded) = body
            .lines()
            .find_map(|line| line.strip_prefix("worktree: "))
        else {
            continue;
        };
        if !Path::new(recorded).is_absolute() {
            problems.push(DoctorFinding {
                code: "invalid-fork-marker",
                detail: format!(
                    "{name}: relative worktree path {recorded:?}; fork markers must record an absolute path"
                ),
            });
        }
    }
    Ok(())
}

/// The corrections and retractions in force on one artifact.
///
/// A correction replaces one field of one entry and a retraction withdraws
/// one; neither rewrites what was recorded. Every derived view resolves the
/// current value through here, so the artifact keeps reading as the argument
/// that happened while the views read as what is true. The latest correction
/// of a given target and field wins, in event order.
///
/// A question can be settled again after its answer is retracted, so
/// `answer:<question id>` names a succession of settlements. An amendment of
/// it belongs to one of them; the settlement a question has is its latest, and
/// only amendments bound to that one apply to it.
#[derive(Default)]
struct Amendments {
    corrections: Vec<Correction>,
    retracted: Vec<Retracted>,
    /// Every settlement each question has taken, oldest first.
    settlements: HashMap<String, Vec<Settlement>>,
}

struct Correction {
    /// The amendment ID the correction's block and event share, when it
    /// recorded one.
    id: Option<String>,
    target: String,
    field: String,
    value: String,
    /// The settlement an answer correction was made against.
    settlement: Option<String>,
}

/// One withdrawn entry and the reason it no longer holds.
#[derive(Serialize)]
struct Retracted {
    target: String,
    note: String,
    #[serde(skip)]
    settlement: Option<String>,
}

/// One answer event, as the settlement of its question.
struct Settlement {
    id: String,
    option: Option<String>,
    off_menu: bool,
    ts: String,
    actor: Option<String>,
    on_behalf_of: Option<String>,
}

impl Amendments {
    fn collect(events: &[JournalEvent], filename: &str) -> Self {
        let mut amendments = Self::default();
        for event in events
            .iter()
            .filter(|event| event.file.as_deref() == Some(filename))
        {
            amendments.observe(event);
        }
        amendments
    }

    /// The amendments in force on every artifact one is recorded against, so a
    /// view spanning the journal resolves each artifact against its own.
    fn collect_by_file(events: &[JournalEvent]) -> HashMap<String, Self> {
        let mut by_file: HashMap<String, Self> = HashMap::new();
        for event in events {
            if let Some(file) = event.file.clone() {
                by_file.entry(file).or_default().observe(event);
            }
        }
        by_file
    }

    /// Take one event of the artifact, in log order.
    fn observe(&mut self, event: &JournalEvent) {
        if !event.known() {
            return;
        }
        match event.event.as_str() {
            "answer" => {
                if let (Some(question), Some(id)) =
                    (event.question_id.clone(), event.settlement_id())
                {
                    self.settlements
                        .entry(question)
                        .or_default()
                        .push(Settlement {
                            id,
                            option: event.option.clone(),
                            off_menu: event.off_menu.unwrap_or(false),
                            ts: event.ts.clone(),
                            actor: event.actor.clone(),
                            on_behalf_of: event.on_behalf_of.clone(),
                        });
                }
            }
            "correction" | "retraction" => self.absorb(event),
            _ => {}
        }
    }

    /// The settlement an amendment of this target is bound to: the one it
    /// names, else the one standing at this point in the log.
    fn bound_settlement(&self, target: &str, named: Option<&String>) -> Option<String> {
        let question = target.strip_prefix("answer:")?;
        named.cloned().or_else(|| {
            self.settlements
                .get(question)
                .and_then(|all| all.last())
                .map(|settlement| settlement.id.clone())
        })
    }

    fn absorb(&mut self, event: &JournalEvent) {
        let target = event
            .target
            .clone()
            .expect("a known amendment names a target");
        let settlement = self.bound_settlement(&target, event.settlement.as_ref());
        if event.event == "correction" {
            self.corrections.push(Correction {
                id: event.amendment_id.clone(),
                target,
                field: event
                    .field
                    .clone()
                    .expect("a known correction names a field"),
                value: event
                    .value
                    .clone()
                    .expect("a known correction carries a value"),
                settlement,
            });
        } else if !self
            .retracted
            .iter()
            .any(|entry| entry.target == target && entry.settlement == settlement)
        {
            self.retracted.push(Retracted {
                note: event
                    .note
                    .clone()
                    .expect("a known retraction carries a note"),
                target,
                settlement,
            });
        }
    }

    /// The settlement a target's amendments must be bound to for them to
    /// apply: the question's latest for an answer, none for any other entry.
    fn current_settlement(&self, target: &str) -> Option<&str> {
        let question = target.strip_prefix("answer:")?;
        self.settlements
            .get(question)
            .and_then(|all| all.last())
            .map(|settlement| settlement.id.as_str())
    }

    /// Whether an amendment bound to `settlement` applies to `target` as it
    /// stands now.
    fn applies(&self, target: &str, settlement: Option<&str>) -> bool {
        !target.starts_with("answer:") || settlement == self.current_settlement(target)
    }

    /// The correction in force on one field of one target.
    fn latest(&self, target: &str, field: &str) -> Option<&Correction> {
        self.corrections.iter().rev().find(|correction| {
            correction.target == target
                && correction.field == field
                && self.applies(target, correction.settlement.as_deref())
        })
    }

    /// A field's value after corrections: the latest correction of it, or what
    /// was recorded.
    fn field<'a>(
        &'a self,
        target: &str,
        field: &str,
        recorded: Option<&'a str>,
    ) -> Option<&'a str> {
        self.latest(target, field)
            .map(|correction| correction.value.as_str())
            .or(recorded)
    }

    /// Each field of `target` a correction replaced, with the value in force,
    /// in the order the fields were first corrected.
    fn corrected_fields(&self, target: &str) -> Vec<(&str, &str)> {
        let mut fields: Vec<&str> = Vec::new();
        for correction in self.corrections.iter().filter(|c| c.target == target) {
            if !fields.contains(&correction.field.as_str()) {
                fields.push(&correction.field);
            }
        }
        fields
            .into_iter()
            .filter_map(|field| Some((field, self.latest(target, field)?.value.as_str())))
            .collect()
    }

    /// The reason `target` was withdrawn, when a retraction in force names it.
    fn retraction(&self, target: &str) -> Option<&str> {
        self.retracted
            .iter()
            .find(|entry| {
                entry.target == target && self.applies(target, entry.settlement.as_deref())
            })
            .map(|entry| entry.note.as_str())
    }

    fn is_retracted(&self, target: &str) -> bool {
        self.retraction(target).is_some()
    }

    /// The artifact's own title, when a correction replaced it.
    fn title(&self) -> Option<&str> {
        self.field("artifact", "title", None)
    }

    /// The question's latest settlement, withdrawn or not.
    fn settlement(&self, question: &str) -> Option<&Settlement> {
        self.settlements.get(question).and_then(|all| all.last())
    }

    /// The identity of the settlement a new amendment of the question's answer
    /// binds to.
    fn settlement_id(&self, question: &str) -> Option<&str> {
        self.settlement(question)
            .map(|settlement| settlement.id.as_str())
    }

    /// Whether the question stands settled: it has been answered and its
    /// latest answer was not withdrawn. A retracted answer leaves the question
    /// open, which is the state it was in before anyone answered it.
    fn answer_stands(&self, question: &str) -> bool {
        self.settlement(question).is_some() && !self.is_retracted(&format!("answer:{question}"))
    }

    /// A field of that question's latest answer, after corrections.
    fn answer_field<'a>(
        &'a self,
        question: &str,
        field: &str,
        recorded: Option<&'a str>,
    ) -> Option<&'a str> {
        self.field(&format!("answer:{question}"), field, recorded)
    }

    /// The standing settlement's effective choice, off-menu flag, and timestamp
    /// when the question is currently settled.
    fn standing_answer(&self, question: &str) -> Option<(String, bool, String)> {
        if !self.answer_stands(question) {
            return None;
        }
        let settlement = self.settlement(question)?;
        let target = format!("answer:{question}");
        if let Some(corrected) = self.latest(&target, "option") {
            Some((corrected.value.clone(), false, settlement.ts.clone()))
        } else {
            Some((
                settlement.option.clone()?,
                settlement.off_menu,
                settlement.ts.clone(),
            ))
        }
    }

    /// Whether the position an event recorded was withdrawn.
    fn position_retracted(&self, event: &JournalEvent) -> bool {
        event
            .position_id
            .as_deref()
            .is_some_and(|id| self.is_retracted(id))
    }

    /// The branch a position argues, after corrections.
    fn position_branch(&self, event: &JournalEvent) -> Option<String> {
        match event.position_id.as_deref() {
            Some(id) => self
                .field(id, "option", event.option.as_deref())
                .map(str::to_string),
            None => event.option.clone(),
        }
    }

    /// The identity a position is attributed to, after corrections: its model,
    /// qualified by its harness. Missing models are marked as unrecorded.
    fn identity_label(&self, event: &JournalEvent) -> String {
        let Some(id) = event.position_id.as_deref() else {
            return event_identity_label(event);
        };
        crate::coordinate::display_model(
            event.harness(),
            self.field(id, "model", event.model.as_deref()),
            event.session(),
            crate::coordinate::ModelStyle::Via,
        )
    }
}

/// Each position's reply target after corrections, parallel to `positions`.
fn position_references(
    positions: &[&JournalEvent],
    amendments: &Amendments,
) -> Vec<Option<String>> {
    positions
        .iter()
        .map(|event| match event.position_id.as_deref() {
            Some(id) => amendments
                .field(id, "ref", event.reference.as_deref())
                .map(str::to_string),
            None => event.reference.clone(),
        })
        .collect()
}

/// Every `correction` and `retraction` recorded against one artifact.
fn amendment_events<'a>(events: &'a [JournalEvent], filename: &str) -> Vec<&'a JournalEvent> {
    events
        .iter()
        .filter(|event| {
            event.known()
                && matches!(event.event.as_str(), "correction" | "retraction")
                && event.file.as_deref() == Some(filename)
        })
        .collect()
}

/// Whether the entry an amendment names was recorded on its artifact.
///
/// A position is recorded either as a typed event or as a heading carrying its
/// ID, because the stance tally reads the artifact and the reply graph reads
/// the log; an amendment that either one can resolve is not dangling.
fn amend_target_exists(
    events: &[JournalEvent],
    filename: &str,
    target: &AmendTarget,
    body: Option<&str>,
) -> bool {
    match target {
        AmendTarget::Artifact => true,
        AmendTarget::Position(id) | AmendTarget::Evidence(id) => {
            let kind = if matches!(target, AmendTarget::Position(_)) {
                "position"
            } else {
                "evidence"
            };
            target.record(events, filename).is_some()
                || body.is_some_and(|body| {
                    artifact_entry_blocks(body, events, filename)
                        .iter()
                        .any(|block| block.kind == kind && block.id.as_deref() == Some(id))
                })
        }
        AmendTarget::Question(_) | AmendTarget::Answer(_) => {
            target.record(events, filename).is_some()
        }
    }
}

/// Report amendments that cannot take effect.
///
/// An amendment naming an entry its artifact never recorded resolves to
/// nothing and is invisible in every derived view, which is exactly how a
/// correction that never took would otherwise be discovered. Corrections
/// take effect in append order.
fn inspect_amendments(dir: &Path, events: &[JournalEvent], problems: &mut Vec<DoctorFinding>) {
    let mut files: Vec<&str> = Vec::new();
    for event in events.iter().filter(|event| {
        event.known() && matches!(event.event.as_str(), "correction" | "retraction")
    }) {
        if let Some(file) = event.file.as_deref() {
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    for file in files {
        let body =
            artifact_body_path(dir, file).and_then(|path| std::fs::read_to_string(path).ok());
        for event in amendment_events(events, file) {
            let target = event
                .target
                .as_deref()
                .expect("a known amendment names a target");
            let parsed = event
                .amend_target()
                .expect("a known amendment names a resolvable target");
            if !amend_target_exists(events, file, &parsed, body.as_deref()) {
                problems.push(DoctorFinding {
                    code: "dangling-amendment-target",
                    detail: format!(
                        "{file}: {} names {target}, which it never recorded",
                        event.event
                    ),
                });
            }
        }
    }
}

fn doctor(ctx: &Ctx, json: bool) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory.clone();
    let cold = archive_dir(&dir);
    let mut problems = Vec::new();
    let mut advice = Vec::new();

    let jsonl = dir.join("events.jsonl");
    if jsonl.is_file() {
        let text = std::fs::read_to_string(&jsonl)
            .with_context(|| format!("cannot read {}", jsonl.display()))?;
        if let Err(error) = check_event_tail(&dir, text.as_bytes()) {
            problems.push(DoctorFinding {
                code: "torn-event-tail",
                detail: error.to_string(),
            });
        }
        let mut question_events = Vec::new();
        for (index, line) in text.lines().enumerate() {
            match serde_json::from_str::<JournalEvent>(line) {
                Ok(event) if event.known() => question_events.push((index + 1, event)),
                Ok(_) => problems.push(DoctorFinding {
                    code: "unknown-jsonl-event",
                    detail: format!("events.jsonl line {}", index + 1),
                }),
                Err(_) => problems.push(DoctorFinding {
                    code: "malformed-jsonl",
                    detail: format!("events.jsonl line {}", index + 1),
                }),
            }
        }
        let mut machine = QuestionMachine::default();
        for (line, event) in question_events {
            if !machine.accept(&event) {
                problems.push(DoctorFinding {
                    code: "invalid-question-state",
                    detail: format!("events.jsonl line {line}"),
                });
            }
        }
    }

    let is_global = is_global_dir(&dir)?;
    let mut hot_files = Vec::new();
    let mut retired_kind_counts = HashMap::new();
    if dir.is_dir() {
        let mut names = Vec::new();
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "events.jsonl"
                || name == "bindings.jsonl"
                || name == PROVENANCE_BACKUP
                || (is_global
                    && (name == GLOBAL_REPLICA_FILE || name == GLOBAL_REPLICA_PENDING_FILE))
            {
                continue;
            }
            names.push(name);
        }
        names.sort();
        for name in names {
            match parse_artifact_name(&name) {
                None => problems.push(DoctorFinding {
                    code: "malformed-artifact-name",
                    detail: name,
                }),
                Some((_, _, kind)) if RETIRED_JOURNAL_KINDS.contains(&kind.as_str()) => {
                    *retired_kind_counts.entry(kind).or_insert(0) += 1;
                    hot_files.push(name);
                }
                Some((_, _, kind)) if !known_kind(&kind) => {
                    problems.push(DoctorFinding {
                        code: "unknown-artifact-kind",
                        detail: format!("{name}: {kind}"),
                    });
                }
                Some(_) => hot_files.push(name),
            }
        }
    }
    for kind in RETIRED_JOURNAL_KINDS {
        if let Some(count) = retired_kind_counts.get(kind) {
            advice.push(DoctorFinding {
                code: "retired-artifact-kind",
                detail: format!("{kind}: {count} hot artifacts"),
            });
        }
    }

    // Semantic checks run on the event stream: consumption, lane liveness,
    // and artifact references all derive from it.
    let events = read_events(&dir)?;
    for intent in events
        .iter()
        .filter(|event| event.event == "storage-intent")
    {
        let complete = storage_is_complete(&events, intent);
        if !complete {
            problems.push(DoctorFinding {
                code: "pending-storage-operation",
                detail: format!(
                    "{} {} → {}",
                    intent.storage_operation.as_deref().unwrap_or("unknown"),
                    intent.storage_source.as_deref().unwrap_or("unknown"),
                    intent.storage_destination.as_deref().unwrap_or("unknown")
                ),
            });
        }
    }
    for name in &hot_files {
        if !parse_artifact_name(name)
            .is_some_and(|(_, _, kind)| kind == JournalKind::Discussion.as_str())
        {
            continue;
        }
        let body = std::fs::read_to_string(dir.join(name))
            .with_context(|| format!("cannot read {}", dir.join(name).display()))?;
        let (questions, answers) = unrecorded_question_blocks(&body, &events, name);
        if !questions.is_empty() {
            problems.push(DoctorFinding {
                code: "unrecorded-question-block",
                detail: format!("{name}: {}", questions.join(", ")),
            });
        }
        if !answers.is_empty() {
            problems.push(DoctorFinding {
                code: "unrecorded-answer-block",
                detail: format!("{name}: {}", answers.join(", ")),
            });
        }
    }
    // Two uncorrected tips on one artifact are two answers to "what should a
    // successor read". A claim's own later checkpoints are ordinary progress
    // and replace its earlier ones; tips that remain across claims are
    // contested until a `--supersedes` edge converges them.
    for name in &hot_files {
        let claims = artifact_claims(&events, name);
        let superseded = superseded_checkpoints(&claims);
        let tips: Vec<(&ArtifactClaim, &ArtifactCheckpoint)> = claims
            .iter()
            .flat_map(|claim| {
                claim
                    .tip_checkpoints(&superseded)
                    .into_iter()
                    .map(move |checkpoint| (claim, checkpoint))
            })
            .collect();
        if tips.len() > 1 {
            problems.push(DoctorFinding {
                code: "contested-checkpoint-tip",
                detail: format!(
                    "{name}: {} uncorrected checkpoints ({})",
                    tips.len(),
                    tips.iter()
                        .map(|(claim, checkpoint)| format!(
                            "{} in {}",
                            checkpoint.checkpoint_id, claim.state.claim_id
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }
    }
    inspect_transition_integrity(&dir, &cold, &hot_files, &events, &mut problems)?;
    inspect_fork_marker_paths(&dir, &hot_files, &mut problems)?;
    inspect_amendments(&dir, &events, &mut problems);
    inspect_entry_blocks(&dir, &cold, &events, &mut problems)?;
    inspect_relocations_and_redactions(&dir, &cold, &events, &mut problems)?;
    workbench::inspect(&dir, &events, &mut problems)?;
    attachments::inspect(&dir, &cold, &events, &mut problems, &mut advice)?;

    // A journal is addressed by the slugged path of its project. When that
    // path stops existing the journal becomes unreachable from anywhere, and
    // nothing errors: `journal open` reports an empty queue, which looks
    // exactly like a project with no backlog.
    let bindings = bindings_path(&dir);
    if bindings.is_file() {
        let text = std::fs::read_to_string(&bindings)
            .with_context(|| format!("cannot read {}", bindings.display()))?;
        for (index, line) in text.lines().enumerate() {
            if serde_json::from_str::<JournalBinding>(line)
                .is_ok_and(|binding| binding.schema == BINDING_SCHEMA)
            {
                continue;
            }
            problems.push(DoctorFinding {
                code: "malformed-binding",
                detail: format!("bindings.jsonl line {}", index + 1),
            });
        }
    }
    // A retired registration's missing anchor is the reason it was retired.
    let retired = registration_retirement(&dir)?.is_some();
    match recorded_anchor(&dir)?.as_deref() {
        Some(anchor) if !retired && !Path::new(anchor).is_dir() => problems.push(DoctorFinding {
            code: "orphaned-journal",
            detail: format!("bound to {anchor}, which no longer exists"),
        }),
        // A journal with no binding predates the record and gets one the next
        // time anything is written to it, so there is nothing to report.
        _ => {}
    }
    for candidate in split_journal_candidates(&dir, resolution.anchor.as_deref())? {
        advice.push(DoctorFinding {
            code: "split-journal",
            detail: format!(
                "{} holds artifacts for a project of this name; if this project moved, \
                 `arc journal rebind {}` adopts it",
                candidate.display(),
                candidate.display()
            ),
        });
    }
    for event in &events {
        if ["consumed", "reopened", "archived"].contains(&event.event.as_str()) {
            if let Some(file) = &event.file {
                // Only artifact-shaped names are references; legacy or
                // hand-written prose in the file field is not a dangle.
                if parse_artifact_name(file).is_some()
                    && !dir.join(file).is_file()
                    && !cold.join(file).is_file()
                    && relocation(&events, file).is_none()
                {
                    problems.push(DoctorFinding {
                        code: "dangling-artifact-reference",
                        detail: format!("{} references {file}", event.event),
                    });
                }
            }
        }
    }

    let archivable = hot_files
        .iter()
        .filter(|name| {
            parse_artifact_name(name).is_some_and(|(_, _, kind)| {
                (is_actionable_kind(&kind) || kind == "memory") && is_consumed(&events, name)
            })
        })
        .count();
    if archivable > 0 {
        advice.push(DoctorFinding {
            code: "archivable-artifacts",
            detail: format!("{archivable} consumed actionable artifacts or retired memories remain in the hot dir; run journal archive --consumed"),
        });
    }

    let now = Utc::now();
    for lane in lanes_from_journal(&events, now)
        .into_iter()
        .filter(|lane| lane.state == "stale")
    {
        let age = now
            .signed_duration_since(lane.last_activity_time)
            .num_seconds()
            .max(0) as u64;
        advice.push(DoctorFinding {
            code: "stale-lane",
            detail: format!(
                "{} owned by {} idle {}",
                lane.topic,
                lane.owner,
                format_age(age)
            ),
        });
    }

    let live_memories = hot_files
        .iter()
        .filter(|name| {
            parse_artifact_name(name).is_some_and(|(_, _, kind)| kind == "memory")
                && !is_consumed(&events, name)
        })
        .count();
    if live_memories > 20 {
        advice.push(DoctorFinding {
            code: "too-many-memories",
            detail: format!("{live_memories} live memories; recall degrades; retire aggressively"),
        });
    }

    let exit = i32::from(!problems.is_empty());
    let report = DoctorReport {
        dir: dir.display().to_string(),
        problems,
        advice,
    };
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("problems:");
        if report.problems.is_empty() {
            println!("  (none)");
        }
        for finding in &report.problems {
            println!("  {}: {}", finding.code, finding.detail);
        }
        println!("advice:");
        if report.advice.is_empty() {
            println!("  (none)");
        }
        for finding in &report.advice {
            println!("  {}: {}", finding.code, finding.detail);
        }
    }
    Ok(exit)
}

#[derive(Debug, Clone, Copy)]
enum ResolutionSource {
    Global,
    Env,
    ConfigPrefix,
    Git,
    RecordedAnchor,
    SluggedPath,
}

impl ResolutionSource {
    fn as_str(self) -> &'static str {
        match self {
            ResolutionSource::Global => "global",
            ResolutionSource::Env => "env",
            ResolutionSource::ConfigPrefix => "config-prefix",
            ResolutionSource::Git => "git",
            ResolutionSource::RecordedAnchor => "recorded-anchor",
            ResolutionSource::SluggedPath => "slugged-path",
        }
    }
}

struct JournalResolution {
    directory: PathBuf,
    source: ResolutionSource,
    anchor: Option<PathBuf>,
    relative_config_prefix: bool,
}

/// Resolve the journal directory from an explicit directory, a configured
/// stable path scope, Git repository identity, or a recorded root-journal
/// binding.
pub fn resolve_dir(cwd: &Path) -> Result<PathBuf> {
    Ok(resolve(cwd)?.directory)
}

/// The `dir:` line above a listing of artifact rows. The operator journal's
/// rows read only with `--global`, so its listing says so once.
fn print_dir_header(dir: &Path) {
    println!("dir: {}", dir.display());
    if is_global_dir(dir).unwrap_or(false) {
        println!("read with: arc journal show --global <file>");
    }
}

fn is_global_dir(path: &Path) -> Result<bool> {
    Ok(config::resolved(path) == config::resolved(&config::global_journal_dir()?))
}

fn resolve(cwd: &Path) -> Result<JournalResolution> {
    resolve_with(cwd, JournalSearch::Registered)
}

enum JournalSearch {
    Registered,
    Bind,
    Local,
}

fn resolve_with(cwd: &Path, search: JournalSearch) -> Result<JournalResolution> {
    if is_global_dir(cwd)? {
        return Ok(JournalResolution {
            directory: config::global_journal_dir()?,
            source: ResolutionSource::Global,
            anchor: None,
            relative_config_prefix: false,
        });
    }
    if let Some(dir) = std::env::var_os("ARC_JOURNAL_DIR") {
        return Ok(JournalResolution {
            directory: anchor_journal_destination(cwd, PathBuf::from(dir))?,
            source: ResolutionSource::Env,
            anchor: None,
            relative_config_prefix: false,
        });
    }
    let cfg = config::load()?;
    let canonical_cwd = std::fs::canonicalize(cwd)
        .with_context(|| format!("cannot canonicalize journal cwd {}", cwd.display()))?;
    // A Git repository is one project even when it has several checkout
    // paths. Match configured journal prefixes against that shared root so a
    // prefix cannot send the primary and a linked worktree to different
    // journals. Non-repository directories retain their cwd-based scopes.
    let repository = repo_root(&canonical_cwd).ok();
    let prefix_path = repository.as_deref().unwrap_or(&canonical_cwd);
    let mut configured = None;
    for (raw_anchor, raw_directory) in &cfg.journal_dirs {
        let anchor_path = config::expand_tilde(raw_anchor)?;
        if !anchor_path.is_absolute() {
            bail!("journal path scope must be absolute: {raw_anchor:?}");
        }
        let Ok(anchor) = std::fs::canonicalize(&anchor_path) else {
            continue;
        };
        if !prefix_path.starts_with(&anchor) {
            continue;
        }
        let depth = anchor.components().count();
        if configured
            .as_ref()
            .is_none_or(|(best_depth, _, _)| depth > *best_depth)
        {
            configured = Some((depth, anchor, config::expand_tilde(raw_directory)?));
        }
    }
    if let Some((_, anchor, directory)) = configured {
        let is_relative = !directory.is_absolute();
        let resolved_anchor = if is_relative {
            prefix_path.to_path_buf()
        } else {
            anchor
        };
        return Ok(JournalResolution {
            directory: anchor_journal_destination(cwd, directory)?,
            source: ResolutionSource::ConfigPrefix,
            anchor: Some(resolved_anchor),
            relative_config_prefix: is_relative,
        });
    }
    if let Some(root) = repository {
        return Ok(JournalResolution {
            directory: cfg.ai_home.join("journals").join(config::path_slug(&root)),
            source: ResolutionSource::Git,
            anchor: Some(root),
            relative_config_prefix: false,
        });
    }

    // A local projection can verify the directory at the exact project slug.
    // Discovering a different binding would require enumerating other journals.
    if matches!(search, JournalSearch::Local) {
        let directory =
            crate::registry::journals_root(&cfg).join(config::path_slug(&canonical_cwd));
        if !directory.is_dir()
            || recorded_anchor(&directory)?.is_some_and(|a| Path::new(&a) != canonical_cwd)
        {
            bail!("no local journal resolved for {}. Set ARC_JOURNAL_DIR to select a binding without a registry scan",canonical_cwd.display());
        }
        return Ok(JournalResolution {
            directory,
            source: ResolutionSource::SluggedPath,
            anchor: Some(canonical_cwd),
            relative_config_prefix: false,
        });
    }

    if let Some((directory, source)) = rootless_journal(&cfg, &canonical_cwd)? {
        return Ok(JournalResolution {
            directory,
            source,
            anchor: Some(canonical_cwd),
            relative_config_prefix: false,
        });
    }

    if is_journal_directory(&canonical_cwd)? {
        if let Some(anchor) = recorded_anchor(&canonical_cwd)? {
            bail!(
                "{} is a journal directory for the project at {anchor}; run this command \
                 from that checkout, or set ARC_JOURNAL_DIR",
                canonical_cwd.display()
            );
        }
        bail!(
            "{} holds journal artifacts but records no project checkout; run this command \
             from the project checkout, or set ARC_JOURNAL_DIR",
            canonical_cwd.display()
        );
    }

    let proposed = crate::registry::journals_root(&cfg).join(config::path_slug(&canonical_cwd));
    if matches!(search, JournalSearch::Bind) {
        return Ok(JournalResolution {
            directory: proposed,
            source: ResolutionSource::SluggedPath,
            anchor: Some(canonical_cwd),
            relative_config_prefix: false,
        });
    }
    let proposed_status = if proposed.is_dir() {
        match recorded_anchor(&proposed)? {
            Some(other) => format!("exists, bound to {other}"),
            None => "exists".to_string(),
        }
    } else if proposed.exists() {
        "exists".to_string()
    } else {
        "does not exist".to_string()
    };
    bail!(
        "cannot resolve a stable journal anchor from {}: checked ARC_JOURNAL_DIR \
         (environment), [journals.dirs] path prefixes (config), Git discovery, recorded \
         anchors, and the candidate slug journal {} ({}); no source matched; \
         run `arc journal bind` from this directory to create a durable anchor at {}; \
         set ARC_JOURNAL_DIR for a per-invocation override (records no anchor), or add an \
         absolute [journals.dirs] path-prefix entry to {} (a path-prefix entry covering a \
         directory with repositories beneath it will shadow their Git discovery)",
        canonical_cwd.display(),
        proposed.display(),
        proposed_status,
        proposed.display(),
        cfg.config_path.display()
    )
}

pub(crate) fn is_journal_directory(dir: &Path) -> Result<bool> {
    if dir.join("events.jsonl").is_file() || bindings_path(dir).is_file() {
        return Ok(true);
    }
    Ok(std::fs::read_dir(dir)?.filter_map(Result::ok).any(|entry| {
        parse_artifact_name(&entry.file_name().to_string_lossy())
            .is_some_and(|(stamp, _, _)| parse_artifact_timestamp(&stamp).is_some())
    }))
}

fn bind(ctx: &Ctx, dir: Option<&Path>) -> Result<i32> {
    if std::env::var_os("ARC_JOURNAL_DIR").is_some() {
        bail!("journal bind requires ARC_JOURNAL_DIR to be unset; the override does not record a binding");
    }
    let requested = dir.map_or_else(|| ctx.cwd.clone(), |dir| ctx.cwd.join(dir));
    let anchor = std::fs::canonicalize(&requested).with_context(|| {
        format!(
            "cannot bind directory {}: it must exist",
            requested.display()
        )
    })?;
    if !anchor.is_dir() {
        bail!("cannot bind {}: not a directory", anchor.display());
    }
    let cfg = config::load()?;
    if anchor.starts_with(config::resolved(&cfg.ai_home)) {
        bail!(
            "cannot bind {}: inside arc's home {}",
            anchor.display(),
            cfg.ai_home.display()
        );
    }
    for (_, journal) in crate::registry::known_journals(&cfg)? {
        if anchor.starts_with(config::resolved(&journal)) {
            bail!(
                "cannot bind {}: inside journal {}",
                anchor.display(),
                journal.display()
            );
        }
    }
    for ancestor in anchor.ancestors() {
        if is_journal_directory(ancestor)? {
            bail!(
                "cannot bind {}: inside journal {}",
                anchor.display(),
                ancestor.display()
            );
        }
    }
    if let Some(journal) = recorded_anchor_journal(&cfg, &anchor)? {
        bail!(
            "{} is already bound to {}",
            anchor.display(),
            journal.display()
        );
    }
    let resolution = resolve_with(&anchor, JournalSearch::Bind)?;
    if !matches!(resolution.source, ResolutionSource::SluggedPath) {
        bail!(
            "{} already has a journal at {} (source: {}); no binding created",
            anchor.display(),
            resolution.directory.display(),
            resolution.source.as_str()
        );
    }
    let journal = resolution.directory;
    if let Some(recorded) = recorded_anchor(&journal)? {
        bail!(
            "{} is already bound to {recorded}; cannot bind {}",
            journal.display(),
            anchor.display()
        );
    }
    let _events = lock_journal_events(&journal)?;
    if let Some(recorded) = recorded_anchor(&journal)? {
        bail!(
            "{} is already bound to {recorded}; cannot bind {}",
            journal.display(),
            anchor.display()
        );
    }
    let (harness, session) = identity(ctx);
    write_binding(
        &journal,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "bound".to_string(),
            anchor: anchor.display().to_string(),
            previous_anchor: None,
            harness,
            session,
            reason: None,
        },
    )?;
    println!("{}", journal.display());
    Ok(0)
}

/// The journal for a directory Git and config cannot anchor, in order of how
/// much the answer is stated rather than derived.
///
/// A binding is the journal's own statement of which project it belongs to,
/// so it is consulted first and an ambiguous one is refused. Failing that, the
/// journal named by slugging this very directory is the one arc would itself
/// create here, which is a forward computation rather than a guess — but only
/// while that journal states nothing about who owns it. A journal that names
/// some other anchor has already answered the question, and answered it `no`.
///
/// `unslug`'s reverse direction is deliberately absent: reversing a lossy slug
/// into a path by walking the filesystem is an inference, and a resolver
/// acting on one could open another project's journal.
fn rootless_journal(
    cfg: &config::Config,
    canonical_cwd: &Path,
) -> Result<Option<(PathBuf, ResolutionSource)>> {
    if let Some(directory) = recorded_anchor_journal(cfg, canonical_cwd)? {
        return Ok(Some((directory, ResolutionSource::RecordedAnchor)));
    }
    let slugged = crate::registry::journals_root(cfg).join(config::path_slug(canonical_cwd));
    if slugged.is_dir() && recorded_anchor(&slugged)?.is_none() {
        return Ok(Some((slugged, ResolutionSource::SluggedPath)));
    }
    Ok(None)
}

/// Find the one root journal whose binding names `canonical_cwd`.
///
/// More than one matching statement is unsafe to resolve.
fn recorded_anchor_journal(cfg: &config::Config, canonical_cwd: &Path) -> Result<Option<PathBuf>> {
    let mut matches = Vec::new();
    for (_, directory) in crate::registry::journal_directories(cfg)? {
        let Some(recorded) = recorded_anchor(&directory)? else {
            continue;
        };
        if Path::new(&recorded) == canonical_cwd {
            matches.push(directory);
        }
    }

    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => {
            let journals = matches
                .iter()
                .map(|directory| directory.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "cannot resolve journal for {}: multiple journals record this anchor: {}",
                canonical_cwd.display(),
                journals
            )
        }
    }
}

/// The main repository root, shared by every worktree. Keying the archive
/// off this (never a worktree path) means two worktrees of one repo always
/// resolve to the same directory.
/// Anchor a journal destination so every checkout of one repository reads the
/// same directory. A relative destination — from `ARC_JOURNAL_DIR` or a
/// configured scope — would otherwise be joined to whatever the caller's cwd
/// happens to be, which is the one input that can still send the primary and
/// a linked worktree to different journals. Outside a repository there is no
/// shared root, so the cwd is the only anchor available.
pub(crate) fn anchor_journal_destination(cwd: &Path, directory: PathBuf) -> Result<PathBuf> {
    if directory.is_absolute() {
        return Ok(directory);
    }
    let base = match std::fs::canonicalize(cwd) {
        Ok(canonical) => repo_root(&canonical).unwrap_or(canonical),
        Err(_) => cwd.to_path_buf(),
    };
    Ok(base.join(directory))
}

/// Effective journal directory and owning project anchor resolved for an
/// existing project path without honoring `ARC_JOURNAL_DIR`, together with the
/// winning `[journals.dirs]` prefix when a relative configured rule matched.
pub(crate) struct ResolvedProjectJournal {
    pub directory: PathBuf,
    pub anchor: PathBuf,
    pub relative_config_prefix: Option<PathBuf>,
}

/// Resolve the effective journal directory for an existing project path under
/// `cfg`, matching `resolve` without honoring `ARC_JOURNAL_DIR`.
pub(crate) fn resolve_project_dir_without_env(cfg: &config::Config, cwd: &Path) -> Result<PathBuf> {
    Ok(resolve_project_journal_without_env(cfg, cwd)?.directory)
}

/// Resolve the effective journal directory, effective project anchor, and
/// winning relative prefix for an existing project path under `cfg`, matching
/// `resolve` without honoring `ARC_JOURNAL_DIR`.
pub(crate) fn resolve_project_journal_without_env(
    cfg: &config::Config,
    cwd: &Path,
) -> Result<ResolvedProjectJournal> {
    let canonical_cwd = std::fs::canonicalize(cwd)
        .with_context(|| format!("cannot canonicalize journal cwd {}", cwd.display()))?;
    let repository = repo_root(&canonical_cwd).ok();
    let prefix_path = repository.as_deref().unwrap_or(&canonical_cwd);
    let mut configured = None;
    for (raw_anchor, raw_directory) in &cfg.journal_dirs {
        let anchor_path = config::expand_tilde(raw_anchor)?;
        if !anchor_path.is_absolute() {
            continue;
        }
        let Ok(anchor) = std::fs::canonicalize(&anchor_path) else {
            continue;
        };
        if !prefix_path.starts_with(&anchor) {
            continue;
        }
        let depth = anchor.components().count();
        if configured
            .as_ref()
            .is_none_or(|(best_depth, _, _)| depth > *best_depth)
        {
            configured = Some((depth, anchor, config::expand_tilde(raw_directory)?));
        }
    }
    if let Some((_, anchor, directory)) = configured {
        let relative_config_prefix = (!directory.is_absolute()).then_some(anchor);
        return Ok(ResolvedProjectJournal {
            directory: anchor_journal_destination(&canonical_cwd, directory)?,
            anchor: prefix_path.to_path_buf(),
            relative_config_prefix,
        });
    }
    if let Some(root) = repository {
        return Ok(ResolvedProjectJournal {
            directory: cfg.ai_home.join("journals").join(config::path_slug(&root)),
            anchor: root,
            relative_config_prefix: None,
        });
    }
    if let Some((directory, _)) = rootless_journal(cfg, &canonical_cwd)? {
        return Ok(ResolvedProjectJournal {
            directory,
            anchor: canonical_cwd,
            relative_config_prefix: None,
        });
    }
    bail!(
        "cannot resolve a stable journal anchor from {}",
        canonical_cwd.display()
    )
}

fn repo_root(cwd: &Path) -> Result<PathBuf> {
    let common = gitio::common_dir(cwd)?;
    let root = if common.file_name().is_some_and(|n| n == ".git") {
        common.parent().unwrap_or(&common).to_path_buf()
    } else {
        common
    };
    Ok(root)
}

/// A topic is kebab-case-safe when it is one or more lowercase
/// alphanumeric segments joined by single hyphens (no leading, trailing,
/// or doubled hyphens). This keeps filenames parseable and unambiguous.
fn valid_topic(topic: &str) -> bool {
    if topic.is_empty() {
        return false;
    }
    let mut prev_hyphen = true; // guards a leading hyphen
    for ch in topic.chars() {
        if ch == '-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen // guards a trailing hyphen
}

/// The harness and session an invocation declared, each absent when nobody
/// established it. Nothing stands in for a missing one.
fn identity(ctx: &Ctx) -> (Option<String>, Option<String>) {
    let established = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    (established(&ctx.harness), established(&ctx.session))
}

/// The acting identity when somebody declared one.
///
/// A fallback actor is `git config user.name` — the identity of whoever
/// configured the checkout, not a claim that they acted — so it is left out
/// rather than recorded as a person who did something.
fn declared_actor(ctx: &Ctx) -> Option<String> {
    ctx.actor_source
        .declared()
        .then(|| ctx.actor.trim().to_string())
        .filter(|actor| !actor.is_empty())
}

/// How an appended block names who wrote it.
///
/// A model is the primary attribution wherever one is known, because the
/// record exists to say which model argued what. Without one, a declared actor
/// is a person acting directly and is named as such; with neither, only the
/// harness is known, and with no harness either nobody is named.
fn attribution(ctx: &Ctx, harness: Option<&str>) -> Option<String> {
    match ctx
        .resolve_model()
        .model
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        Some(model) => Some(crate::coordinate::display_model(
            harness,
            Some(model),
            ctx.session.as_deref(),
            crate::coordinate::ModelStyle::Via,
        )),
        None => declared_actor(ctx).or_else(|| harness.map(str::to_string)),
    }
}

/// The parenthetical of a block heading: who wrote it when that is known, and
/// when.
fn heading_stamp(who: Option<String>, ts: &str) -> String {
    match who {
        Some(who) => format!("{who}, {ts}"),
        None => ts.to_string(),
    }
}

fn read_body_verbatim(body_file: &str) -> Result<String> {
    if body_file == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("cannot read body from stdin")?;
        Ok(buf)
    } else {
        std::fs::read_to_string(body_file)
            .with_context(|| format!("cannot read body file {body_file}"))
    }
}

/// The text after `Position:` on a line already stripped of block indentation.
fn position_stance_text(line: &str) -> Option<&str> {
    line.strip_prefix("Position:")
}

/// What follows `Position:` on the line that states a block's stance.
///
/// A block's stance is its first non-blank line, read the way block syntax
/// reads it: indented code, fenced examples, rules and headings never state
/// one. This is the single reading the tally, `show --json`, and the
/// `--stance` duplicate check all share.
fn block_stance_line<'a>(
    content: &'a str,
    events: &[JournalEvent],
    filename: &str,
) -> Option<&'a str> {
    let mut scan = EntryScan::default();
    for line in content.lines() {
        if quoted_entry_line(line, &mut scan, events, filename) {
            return None;
        }
        let Some(trimmed) = markdown_syntax_line(line) else {
            if line.trim().is_empty() {
                continue;
            }
            return None;
        };
        if is_horizontal_rule(trimmed) || trimmed.starts_with('#') {
            return None;
        }
        if trimmed.is_empty() {
            continue;
        }
        return position_stance_text(trimmed);
    }
    None
}

/// The first word of a block's stance line.
fn block_stance_word<'a>(
    content: &'a str,
    events: &[JournalEvent],
    filename: &str,
) -> Option<&'a str> {
    block_stance_line(content, events, filename).and_then(|rest| rest.split_whitespace().next())
}

fn opening_position_stance(body: &str) -> Option<String> {
    let rest = block_stance_line(body, &[], "")?;
    Some(
        rest.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase(),
    )
}

/// The scaffold a kind carries by default, for kinds whose conventions live in
/// a template rather than in the reader's head.
fn default_scaffold(kind: JournalKind) -> Option<&'static str> {
    match kind {
        JournalKind::Discussion => Some("discussion"),
        JournalKind::Feedback => Some("feedback"),
        _ => None,
    }
}

fn valid_item_key(key: &str) -> bool {
    !key.is_empty() && !key.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The source coordinate and item key a write declared, refused as a pair.
///
/// Every verb that accepts them resolves them here, so one grammar and one
/// set of refusals stand behind `note`, `log`, and `source-attach` alike.
fn declared_source(args: &SourceArgs) -> Result<(Option<SourceRef>, Option<String>)> {
    let source = args.source.as_deref().map(SourceRef::parse).transpose()?;
    let item_key = match args.item_key.as_deref() {
        Some(key) => {
            if source.is_none() {
                bail!("--item-key names an item inside a source; pass --source as well");
            }
            if !valid_item_key(key) {
                bail!("item key {key:?} must be one word with no whitespace");
            }
            Some(key.to_string())
        }
        None => None,
    };
    Ok((source, item_key))
}

/// The event that already recorded this item, if one did.
///
/// Identity is the source's origin and the caller's key together: the same
/// item read out of a different session, or keyed under a different intake
/// item, is a different item, and one origin carries as many items as the
/// caller gives it keys. Events arrive oldest first, so the first match is
/// the one that claimed the key.
fn recorded_item<'a>(
    events: &'a [JournalEvent],
    source: &SourceRef,
    item_key: &str,
) -> Option<&'a JournalEvent> {
    events.iter().find(|event| {
        event.item_key.as_deref() == Some(item_key)
            && event
                .source
                .as_ref()
                .is_some_and(|recorded| recorded.origin() == source.origin())
    })
}

/// What a recorded item answers a later scan with.
///
/// `open` is work still queued, `no-action` a judgment that the source needed
/// none, and `consumed:<outcome>` an item an artifact retired, carrying
/// whichever outcome consumption recorded. Every terminal artifact state
/// spells the same way, so a scan tells work still waiting from work already
/// disposed of by the prefix alone, and reads the outcome only when it cares
/// which disposal it was.
fn item_disposition(events: &[JournalEvent], anchor: &JournalEvent) -> String {
    let Some(file) = anchor.file.as_deref() else {
        return match anchor.outcome.as_deref() {
            Some(NO_ACTION) => NO_ACTION.to_string(),
            _ => "open".to_string(),
        };
    };
    match consumption(events, file) {
        Some(outcome) => format!("consumed:{outcome}"),
        None => "open".to_string(),
    }
}

/// How the `existing:` line names the entry that already holds an item key: by
/// the artifact when the item produced one, and otherwise by the recorded
/// moment of the log event that stands for it.
fn item_label(anchor: &JournalEvent) -> String {
    anchor.file.clone().unwrap_or_else(|| anchor.ts.clone())
}

/// Report an item this source already recorded, if it did.
///
/// A repeated scan of one recording must cost nothing and change nothing, so
/// the answer is the existing entry's disposition and the write is skipped
/// rather than duplicated.
fn already_recorded(
    events: &[JournalEvent],
    source: Option<&SourceRef>,
    item_key: Option<&str>,
) -> Option<String> {
    let existing = recorded_item(events, source?, item_key?)?;
    Some(existing_item(events, existing))
}

fn existing_item(events: &[JournalEvent], existing: &JournalEvent) -> String {
    format!(
        "existing: {} [{}]{}",
        item_label(existing),
        item_disposition(events, existing),
        existing
            .evidence_id
            .as_deref()
            .map(|id| format!(" {id}"))
            .unwrap_or_default()
    )
}

/// One write, whichever verb named the kind.
pub(crate) fn write_kind(ctx: &Ctx, kind: JournalKind, write: KindWrite) -> Result<i32> {
    note(ctx, kind, &write, None)
}

/// Write a handoff, optionally with its mechanical half derived rather than
/// transcribed. The derivation runs before the body is read: with
/// `--body-file -` a caller standing outside a repository would otherwise
/// wait on stdin for a write that cannot happen.
///
/// A named checkpoint is resolved first too, so a name this repository does
/// not record refuses before anything is written.
fn handoff(ctx: &Ctx, write: KindWrite, derive: bool, checkpoint: Option<&str>) -> Result<i32> {
    let checkpoint = checkpoint
        .map(|name| crate::commands::checkpoint_handoff_line(&ctx.cwd, name))
        .transpose()?;
    let state = match derive {
        true => Some(derived_state(ctx, Utc::now())?),
        false => None,
    };
    let prelude = match (state, checkpoint) {
        (Some(state), Some(line)) => Some(format!("{state}\n{line}")),
        (state, line) => state.or(line),
    };
    note(ctx, JournalKind::Handoff, &write, prelude.as_deref())
}

/// The mechanical half of a handoff, read from the repository at the moment
/// of writing. Branch, head, distance from the target, worktree, change,
/// queue depth and installed build are all derivable, and transcribing them
/// by hand is most of what makes a handoff expensive enough to skip; deriving
/// them leaves a session spending its effort on what it learned.
///
/// A fact this repository cannot answer renders as `unknown` rather than
/// being dropped, because an absent line is indistinguishable from a fact
/// nobody thought to record. The section is Markdown to be scanned, one fact
/// per line, and nothing here is meant to be parsed back.
fn derived_state(ctx: &Ctx, now: DateTime<Utc>) -> Result<String> {
    let cwd = ctx.cwd.as_path();
    let worktree = gitio::toplevel(cwd).map_err(|_| {
        anyhow::anyhow!(
            "--derive reads repository state; {} is not inside a Git repository",
            cwd.display()
        )
    })?;

    let change = infer_change_state(cwd);
    let target = change.as_ref().map(|state| state.target_branch.clone());
    let (ahead, behind) = match &target {
        Some(target) => (
            gitio::ahead_count(cwd, target, "HEAD").ok(),
            gitio::ahead_count(cwd, "HEAD", target).ok(),
        ),
        None => (None, None),
    };
    let repository = gitio::primary_worktree(cwd).ok();
    let tree = match gitio::is_clean(cwd) {
        Ok(true) => Some("clean".to_string()),
        Ok(false) => Some("dirty".to_string()),
        Err(_) => None,
    };
    let open_items = journal_queue_depth(ctx);

    let mut section = format!(
        "## State (derived at {})\n\n",
        now.to_rfc3339_opts(SecondsFormat::Secs, true)
    );
    let mut fact = |label: &str, value: Option<String>| {
        section.push_str(&format!(
            "- {label}: {}\n",
            value.unwrap_or_else(|| "unknown".to_string())
        ));
    };
    fact(
        "repository",
        repository.as_ref().map(|path| path.display().to_string()),
    );
    fact("branch", gitio::current_branch(cwd).ok().flatten());
    fact(
        "head",
        gitio::head_if_present(cwd)
            .ok()
            .flatten()
            .map(|head| short_revision(&head).to_string()),
    );
    fact("target", target);
    fact("ahead", ahead.map(|count| count.to_string()));
    fact("behind", behind.map(|count| count.to_string()));
    fact("tree", tree);
    fact("worktree", Some(worktree.display().to_string()));
    fact(
        "change",
        change.as_ref().map(|state| state.change_id.clone()),
    );
    fact("stage", change.as_ref().map(stage_label));
    fact(
        "claim",
        change.as_ref().map(|state| claim_label(state, now)),
    );
    fact("open journal items", open_items.map(|n| n.to_string()));
    fact("installed", Some(installed_label(cwd)));
    Ok(section)
}

/// The change this checkout belongs to, or nothing. A handoff is written
/// wherever a session stops, including outside every recorded worktree, so
/// failing to find one is an answer rather than an error.
fn infer_change_state(cwd: &Path) -> Option<ChangeState> {
    let store = Store::discover_for_reading(cwd).ok()?;
    let change_id = crate::context::infer_change(&store, cwd).ok().flatten()?;
    let events = store.load_events(&change_id).ok()?;
    store.project_state(&events, &store.rewrites().ok()?).ok()
}

/// How far a change has got, named the way every other view names it: the
/// stage its claim is progressing through, or `open` before any claim has
/// declared one.
pub(crate) fn stage_label(state: &ChangeState) -> String {
    match state
        .claim
        .as_ref()
        .and_then(|claim| claim.progress.as_ref())
    {
        Some(progress) => format!("{:?}", progress.stage).to_lowercase(),
        None => "open".to_string(),
    }
}

/// Who holds the change and whether that hold still counts, so a successor
/// knows whether it may pick the work up or must wait for a release.
fn claim_label(state: &ChangeState, now: DateTime<Utc>) -> String {
    let Some(claim) = state.claim.as_ref() else {
        return "none".to_string();
    };
    let timing = state::claim_timing_at(claim, now);
    let standing = match (timing.active, timing.stale) {
        (false, _) => "expired",
        (true, true) => "stale",
        (true, false) => "active",
    };
    format!(
        "{} via {} ({standing})",
        claim.owner.actor, claim.owner.harness
    )
}

/// How many actionable items the journal queue is carrying, which says how
/// much a successor is walking into beyond this artifact.
fn journal_queue_depth(ctx: &Ctx) -> Option<usize> {
    let (open, _, _) = collect_open(ctx, None, false).ok()?.tier_counts();
    Some(open)
}

/// The `arc` on PATH beside the repository head, because the build a
/// successor will run is not necessarily the one this checkout would produce.
fn installed_label(cwd: &Path) -> String {
    #[allow(
        clippy::disallowed_methods,
        reason = "Arc reads the installed executable version as operator metadata."
    )]
    let installed = crate::child_command::command("arc")
        .arg("--version")
        .counted_output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let head = gitio::primary_worktree(cwd)
        .and_then(|primary| gitio::head_if_present(&primary))
        .ok()
        .flatten()
        .map(|head| short_revision(&head).to_string())
        .unwrap_or_else(|| "unknown".to_string());
    format!("{installed} (repository head {head})")
}

/// File a feature request: the `arc fr` alias for
/// `arc journal feature-request`. The alias exists because a proposal nobody
/// can find the verb for is a proposal that gets written into a transcript
/// instead of the journal. It forwards strictly, so the contract has one
/// owner and the alias can never drift from it.
pub fn feature_request(ctx: &Ctx, write: KindWrite) -> Result<i32> {
    write_kind(ctx, JournalKind::FeatureRequest, write)
}

/// Inputs for filing a feedback report into a target project's journal.
pub(crate) struct FeedbackWrite<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) anchor: Option<&'a Path>,
    pub(crate) body_file: Option<&'a str>,
    pub(crate) key: Option<&'a str>,
    pub(crate) title: Option<&'a str>,
    pub(crate) route: Option<FeedbackRoute>,
    pub(crate) scaffold: Option<&'a str>,
    pub(crate) no_scaffold: bool,
    pub(crate) source: &'a SourceArgs,
}

/// Outcome of a feedback write: a new artifact, evidence appended to an open
/// artifact matching `--key`, or an idempotent hit on `(source, item_key)`.
pub(crate) enum FeedbackOutcome {
    Created {
        file: String,
        path: PathBuf,
        key: String,
        route: String,
    },
    Appended {
        file: String,
        path: PathBuf,
        key: String,
        route: Option<String>,
        evidence_id: String,
    },
    Existing {
        summary: String,
    },
}

/// One open feedback report in a project's journal, for `arc feedback --list`.
#[derive(Clone, Serialize)]
pub(crate) struct FeedbackListRow {
    pub(crate) key: String,
    pub(crate) file: String,
    pub(crate) title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<String>,
    pub(crate) evidence_count: usize,
    pub(crate) filed_at: Option<String>,
}

/// Derive a kebab-case topic slug from a human title when `--key` is omitted.
fn slugify_feedback_topic(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in title.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "report".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The dedup key recorded on a feedback artifact, if any event carried one.
fn artifact_feedback_key(events: &[JournalEvent], filename: &str) -> Option<String> {
    events
        .iter()
        .filter(|event| event.known() && event.file.as_deref() == Some(filename))
        .find_map(|event| event.feedback_key.clone())
}

/// The latest routing classification recorded on a feedback artifact.
fn artifact_feedback_route(events: &[JournalEvent], filename: &str) -> Option<String> {
    events
        .iter()
        .rev()
        .filter(|event| event.known() && event.file.as_deref() == Some(filename))
        .find_map(|event| event.feedback_route.clone())
}

/// Count recorded `evidence` blocks on an artifact.
fn artifact_evidence_count(events: &[JournalEvent], filename: &str) -> usize {
    events
        .iter()
        .filter(|event| {
            event.known() && event.event == "evidence" && event.file.as_deref() == Some(filename)
        })
        .count()
}

/// Whether a hot `feedback` artifact is open and eligible for the feedback
/// queue (`arc feedback --list` and `--key` dedup), matching `arc journal open`
/// eligibility: unconsumed, unpinned, settled (not a pending transition), and
/// not relocated.
fn is_open_feedback_eligible(
    dir: &Path,
    events: &[JournalEvent],
    pinned: &BTreeSet<String>,
    filename: &str,
) -> bool {
    !is_consumed(events, filename)
        && !pinned.contains(filename)
        && !pending_transition(dir, events, filename)
        && relocation(events, filename).is_none()
}

/// Find the newest open, eligible feedback artifact in `dir` matching `key`.
///
/// An explicit `feedback_key` match always wins over a filename-topic fallback
/// so a newer unkeyed report whose derived topic happens to match `key` never
/// steals appends from an explicitly keyed report.
fn find_open_feedback_by_key(
    dir: &Path,
    events: &[JournalEvent],
    key: &str,
) -> Result<Option<(String, String)>> {
    let pinned = pins::pinned_files(events);
    let mut topic_fallback: Option<(String, String)> = None;
    for name in sorted_artifact_names(dir)? {
        let Some((_, topic, kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if kind != FEEDBACK_KIND {
            continue;
        }
        if !is_open_feedback_eligible(dir, events, &pinned, &name) {
            continue;
        }
        let recorded_key = artifact_feedback_key(events, &name);
        if recorded_key.as_deref() == Some(key) {
            return Ok(Some((name, topic)));
        }
        if recorded_key.is_none() && topic == key && topic_fallback.is_none() {
            topic_fallback = Some((name, topic));
        }
    }
    Ok(topic_fallback)
}

/// List open, eligible feedback reports in `dir`, newest first.
pub(crate) fn feedback_list(dir: &Path) -> Result<Vec<FeedbackListRow>> {
    let events = read_events(dir)?;
    let pinned = pins::pinned_files(&events);
    let mut rows = Vec::new();
    for name in sorted_artifact_names(dir)? {
        let Some((ts, topic, kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if kind != FEEDBACK_KIND {
            continue;
        }
        if !is_open_feedback_eligible(dir, &events, &pinned, &name) {
            continue;
        }
        let key = artifact_feedback_key(&events, &name).unwrap_or_else(|| topic.clone());
        let route = artifact_feedback_route(&events, &name);
        let evidence_count = artifact_evidence_count(&events, &name);
        let title = amended_heading(&events, dir, &name)
            .map(|heading| heading.trim_start_matches('#').trim().to_string())
            .filter(|heading| !heading.is_empty())
            .unwrap_or_else(|| heading_from_topic(&topic));
        rows.push(FeedbackListRow {
            key,
            file: name,
            title,
            route,
            evidence_count,
            filed_at: filed_at_of(&ts),
        });
    }
    Ok(rows)
}

/// Maximum byte length of a feedback `--key`, leaving room for the timestamp
/// prefix, `-feedback`, numeric disambiguation suffix, and `.md` extension
/// within standard filesystem filename limits (`NAME_MAX` = 255).
const MAX_FEEDBACK_KEY_BYTES: usize = 200;

/// Maximum byte length of a journal artifact filename before publishing a
/// durable transaction intent.
const MAX_ARTIFACT_FILENAME_BYTES: usize = 255;

/// Atomically publish one artifact body (new or updated) and its journal
/// event through the recoverable journal transaction under the caller's
/// transition lock and the journal events lock (`transition` -> `events`).
///
/// Acquiring `events.lock`, validating the filename bound, and checking
/// event-log writability before writing the artifact body prevents lock
/// timeouts, unwritable logs, or unpublishable filenames from leaving
/// unrecorded files or stranding `exchange/pending.json`. If commit fails
/// before either the body or `events.jsonl` changes from its baseline, the
/// uncommittable intent is removed under the events lock.
fn commit_body_and_event(
    ctx: &Ctx,
    dir: &Path,
    filename: &str,
    existing_body_digest: Option<String>,
    new_body: String,
    event: &JournalEvent,
    images: &[attachments::ValidatedAttachment],
) -> Result<()> {
    if filename.len() > MAX_ARTIFACT_FILENAME_BYTES {
        bail!(
            "artifact filename is too long ({} bytes; maximum is {MAX_ARTIFACT_FILENAME_BYTES} bytes)",
            filename.len()
        );
    }
    if let Err(error) = ensure_bound(ctx, dir) {
        eprintln!("warning: could not record this journal's project binding: {error:#}");
    }
    let _events = lock_journal_events(dir)?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create archive dir {}", dir.display()))?;
    let cold = event.storage_at_write.as_deref() == Some("archived");
    let path = if cold {
        archive_dir(dir).join(filename)
    } else {
        dir.join(filename)
    };
    if let Some(link) = &event.relation {
        let events = read_events_strict_in(dir)?.unwrap_or_default();
        link.check_write(ctx, dir, &events)?;
    }
    if let Some(receipt) = &event.deployment {
        let events = read_events_strict_in(dir)?.unwrap_or_default();
        receipt.submission.check_write(dir, &events)?;
    }
    if existing_body_digest.is_none() && path.exists() {
        bail!(
            "cannot create {} (an artifact with this second's timestamp already exists)",
            path.display()
        );
    }
    writable_event_log(dir)?;
    let basis = event_log_bytes(dir)?;
    check_event_tail(dir, basis.as_bytes())?;
    let mut events = basis.clone();
    events.push_str(&serde_json::to_string(event)?);
    events.push('\n');

    let artifact = crate::journal_exchange::BundledArtifact {
        file: filename.to_string(),
        storage: if cold {
            crate::journal_exchange::COLD_STORAGE
        } else {
            crate::journal_exchange::HOT_STORAGE
        }
        .to_string(),
        digest: crate::journal_exchange::body_digest(&new_body),
        body: new_body,
        events: Vec::new(),
    };
    let pending = ExchangeTransaction {
        bodies: vec![artifact],
        body_bases: Some(vec![existing_body_digest.clone()]),
        attachments: images
            .iter()
            .map(|image| StagedAttachment {
                storage: crate::journal_exchange::HOT_STORAGE.to_string(),
                attachment: image.to_bundled(),
            })
            .collect(),
        events,
        events_basis: Some(basis.clone()),
        receipt: None,
        promotion: None,
    };
    let pending_path = exchange_pending_path(dir);
    publish_exchange_file(&pending_path, &serde_json::to_vec(&pending)?)?;
    match finish_exchange_transaction(dir) {
        Ok(()) => Ok(()),
        Err(error) => {
            // If neither the body nor events.jsonl moved off its baseline,
            // nothing durable was published yet: discard the uncommittable
            // intent so it cannot strand subsequent journal writes.
            let log_unchanged = event_log_bytes(dir).ok().as_deref() == Some(basis.as_str());
            let body_unchanged = match &existing_body_digest {
                None => !path.exists(),
                Some(expected) => body_digest(&path).ok().as_deref() == Some(expected.as_str()),
            };
            if log_unchanged && body_unchanged && pending_path.try_exists().unwrap_or(false) {
                let _ = std::fs::remove_file(&pending_path);
                if let Some(parent) = pending_path.parent() {
                    let _ = File::open(parent).and_then(|dir_file| dir_file.sync_all());
                }
            }
            Err(error)
        }
    }
}

/// File a feedback report into `write.dir`, deduplicating across sessions when
/// `--key` matches an open feedback item in that journal.
pub(crate) fn feedback_file(ctx: &Ctx, write: &FeedbackWrite<'_>) -> Result<FeedbackOutcome> {
    if let Some(key) = write.key {
        if !valid_topic(key) {
            bail!("--key {key:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
        }
        if key.len() > MAX_FEEDBACK_KEY_BYTES {
            bail!(
                "--key is too long ({} bytes; maximum is {MAX_FEEDBACK_KEY_BYTES} bytes)",
                key.len()
            );
        }
    }
    let (source, item_key) = declared_source(write.source)?;
    if write.dir.is_dir() {
        if let Some(existing) = already_recorded(
            &read_events(write.dir)?,
            source.as_ref(),
            item_key.as_deref(),
        ) {
            return Ok(FeedbackOutcome::Existing { summary: existing });
        }
    }
    let scaffold_name = match (write.scaffold, write.no_scaffold) {
        (Some(name), _) => Some(name),
        (None, true) => None,
        (None, false) => Some("feedback"),
    };
    let template_dir = write.anchor.filter(|path| path.is_dir());
    let template = match scaffold_name {
        Some(name) => {
            let raw = crate::commands::scaffold::resolve_in(template_dir, name)?;
            crate::commands::scaffold::parse(&raw)
                .with_context(|| format!("invalid scaffold {name:?}"))?
                .body
        }
        None => String::new(),
    };
    let content = match write.body_file {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };

    let _transition = lock_journal_transition(write.dir)?;
    let events = read_events(write.dir)?;
    if let Some(existing) = already_recorded(&events, source.as_ref(), item_key.as_deref()) {
        return Ok(FeedbackOutcome::Existing { summary: existing });
    }

    if let Some(key) = write.key {
        if let Some((existing_file, existing_topic)) =
            find_open_feedback_by_key(write.dir, &events, key)?
        {
            ensure_storage_settled(write.dir, &events, &existing_file)?;
            let block_title = write.title.map(block_title).transpose()?;
            let mut scan = EntryScan::after_recorded(&events, &existing_file);
            for line in content.lines() {
                if !quoted_entry_line(line, &mut scan, &events, &existing_file)
                    && is_position_heading(line)
                {
                    bail!(
                        "feedback evidence cannot contain a structural position heading; \
                         quote the example or use journal position"
                    );
                }
            }
            if content.trim().is_empty() {
                bail!(
                    "feedback key {key:?} matches open item {existing_file}; \
                     pass --body-file to append evidence"
                );
            }

            let now = Utc::now();
            let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
            let evidence_id = format!("evd-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
            let (harness, _) = identity(ctx);
            let heading = format!(
                "### Evidence {evidence_id} ({}){}",
                heading_stamp(attribution(ctx, harness.as_deref()), &ts),
                block_title
                    .as_deref()
                    .map(|title| format!(": {title}"))
                    .unwrap_or_default()
            );
            let path = write.dir.join(&existing_file);
            let existing_body = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            let existing_digest = crate::journal_exchange::body_digest(&existing_body);
            let new_body = format!("{existing_body}{}", block_bytes(&heading, &content));

            let mut event = JournalEvent::base(ctx, now, &existing_topic, "evidence");
            event.file = Some(existing_file.clone());
            event.title = block_title;
            event.evidence_id = Some(evidence_id.clone());
            event.storage_at_write = Some("hot".to_string());
            event.source = source;
            event.item_key = item_key;
            event.feedback_key = Some(key.to_string());
            event.feedback_route = write.route.map(|r| r.as_str().to_string());
            commit_body_and_event(
                ctx,
                write.dir,
                &existing_file,
                Some(existing_digest),
                new_body,
                &event,
                &[],
            )?;

            let route = write
                .route
                .map(|r| r.as_str().to_string())
                .or_else(|| artifact_feedback_route(&events, &existing_file));
            return Ok(FeedbackOutcome::Appended {
                file: existing_file,
                path,
                key: key.to_string(),
                route,
                evidence_id,
            });
        }
    }

    let topic = match (write.key, write.title) {
        (Some(key), _) => key.to_string(),
        (None, Some(title)) => slugify_feedback_topic(title),
        (None, None) => "report".to_string(),
    };
    let route = write.route.unwrap_or(FeedbackRoute::Local);
    let body = scaffolded(&template, &content);
    if body.trim().is_empty() && write.title.is_none_or(|t| t.trim().is_empty()) {
        bail!("nothing to record: pass --body-file, --scaffold, or --title");
    }

    let now = Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let filename =
        allocate_artifact_name(write.dir, &format!("{stamp}-{topic}-{FEEDBACK_KIND}.md"))?;
    let path = write.dir.join(&filename);
    let contents = headed(&topic, write.title, None, &body)?;

    let mut event = JournalEvent::base(ctx, now, &topic, "note");
    event.file = Some(filename.clone());
    event.title = write.title.map(str::to_string);
    event.source = source;
    event.item_key = item_key;
    event.feedback_key = write.key.map(str::to_string);
    event.feedback_route = Some(route.as_str().to_string());

    commit_body_and_event(ctx, write.dir, &filename, None, contents, &event, &[])?;

    Ok(FeedbackOutcome::Created {
        file: filename,
        path,
        key: write.key.map(str::to_string).unwrap_or(topic),
        route: route.as_str().to_string(),
    })
}

/// Whether an authored body opens on a Markdown heading.
///
/// Queue rows read an artifact's description from its first heading, so a body
/// that opens on prose is what leaves a row naming nothing.
fn opens_with_heading(body: &str) -> bool {
    body.lines()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.trim_start().starts_with('#'))
}

/// Parse only the metadata immediately following the first Markdown title.
/// Examples later in a plan are ordinary prose and are never interpreted.
fn planner_headers(body: &str) -> (Vec<PlannerIdentity>, bool, bool) {
    let mut lines = body.lines();
    let mut title_seen = false;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.starts_with("# ") {
            title_seen = true;
            break;
        }
        if !trimmed.is_empty() && !trimmed.starts_with("supersedes:") {
            return (Vec::new(), false, false);
        }
    }
    if !title_seen {
        return (Vec::new(), false, false);
    }
    let mut planners = Vec::new();
    let mut found = false;
    let mut malformed = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(raw) = trimmed.strip_prefix("planned-by:") else {
            break;
        };
        found = true;
        match serde_json::from_str::<serde_json::Value>(raw.trim()) {
            Ok(value) => match planner_from_value(&value) {
                Ok(planner) => planners.push(planner),
                Err(_) => malformed = true,
            },
            Err(_) => malformed = true,
        }
    }
    planners.sort_by(|a, b| a.key().cmp(&b.key()));
    planners.dedup_by(|a, b| a == b);
    (planners, malformed, found)
}

/// Parse planner fields; credit and write boundaries validate their coordinates.
fn planner_from_value(value: &serde_json::Value) -> Result<PlannerIdentity> {
    let object = value
        .as_object()
        .context("planner metadata must be a JSON object")?;
    for key in object.keys() {
        if !matches!(key.as_str(), "actor" | "harness" | "session" | "model") {
            bail!(
                concat!(
                    "unknown planner field {}; the fields are actor, harness, session, ",
                    "and model, and effort rides in model as <model>#<effort>"
                ),
                key
            );
        }
    }
    let field = |name: &str| -> Result<Option<String>> {
        let Some(value) = object.get(name) else {
            return Ok(None);
        };
        if value.is_null() {
            return Ok(None);
        }
        let value = value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .context(format!("planner {name} must be a nonempty string"))?;
        Ok(Some(value.to_string()))
    };
    let planner = PlannerIdentity {
        actor: field("actor")?,
        harness: field("harness")?,
        session: field("session")?,
        model: field("model")?,
    };
    if planner.actor.is_none()
        && planner.harness.is_none()
        && planner.session.is_none()
        && planner.model.is_none()
    {
        bail!("planner metadata must name at least one coordinate");
    }
    Ok(planner)
}

/// The planners a `planners` correction names: a JSON array of planner
/// objects, held to the rule a planner header is.
fn planners_from_correction(value: &str) -> Result<Vec<PlannerIdentity>> {
    let values: Vec<serde_json::Value> = serde_json::from_str(value)
        .context("--field planners takes a JSON array of planner objects")?;
    let planners = values
        .iter()
        .map(planner_from_value)
        .collect::<Result<Vec<_>>>()?;
    ensure_fresh_planners(&planners, None, "omit the field")?;
    Ok(planners)
}

struct PlannerMetadata {
    planners: Vec<PlannerIdentity>,
    headers: Vec<PlannerIdentity>,
    recorded: Option<Vec<PlannerIdentity>>,
    status: &'static str,
    basis: &'static str,
    /// The amendment ID of the planner correction in force, whether it was
    /// applied (`corrected`) or refused as unreadable (`malformed`). Absent
    /// when no correction was recorded, or when the one in force recorded no
    /// ID.
    correction_event: Option<String>,
}

impl PlannerMetadata {
    /// The ID of the planner correction refused as unreadable.
    fn refused_correction(&self) -> Option<&str> {
        (self.status == "malformed" && self.basis == "correction")
            .then_some(self.correction_event.as_deref())
            .flatten()
    }
}

fn planner_metadata(body: &str, events: &[JournalEvent], filename: &str) -> PlannerMetadata {
    let (headers, malformed, found) = planner_headers(body);
    let recorded = events.iter().rev().find_map(|e| {
        (e.file.as_deref() == Some(filename) && matches!(e.event.as_str(), "note" | "transition"))
            .then(|| e.planners.clone())
            .flatten()
    });
    let amendments = Amendments::collect(events, filename);
    let correction = amendments.latest("artifact", "planners");
    // The latest correction is the word on the planners. One that cannot be
    // read grants no credit, and neither an earlier correction nor the headers
    // speak in its place.
    let (mut planners, status, basis) = if let Some(correction) = correction {
        match planners_from_correction(&correction.value) {
            Ok(corrected) => (corrected, "corrected", "correction"),
            Err(_) => (Vec::new(), "malformed", "correction"),
        }
    } else if malformed
        || headers
            .iter()
            .any(|planner| planner.validate_coordinates(None).is_err())
    {
        (Vec::new(), "malformed", "body-header")
    } else if recorded.as_ref().is_some_and(|planners| {
        planners
            .iter()
            .any(|planner| planner.validate_coordinates(None).is_err())
    }) {
        (Vec::new(), "malformed", "journal-event")
    } else if recorded.as_ref().is_some_and(|r| found && r != &headers) {
        (Vec::new(), "conflict", "header-and-event")
    } else if let Some(recorded) = &recorded {
        (recorded.clone(), "ok", "journal-event")
    } else if found {
        (headers.clone(), "ok", "body-header")
    } else {
        (Vec::new(), "unknown", "unattributed")
    };
    planners.sort_by(|a, b| a.key().cmp(&b.key()));
    planners.dedup();
    PlannerMetadata {
        planners,
        headers,
        recorded,
        status,
        basis,
        correction_event: correction.and_then(|correction| correction.id.clone()),
    }
}

fn planner_header(planner: &PlannerIdentity) -> String {
    let mut object = serde_json::Map::new();
    for (name, value) in [
        ("actor", &planner.actor),
        ("harness", &planner.harness),
        ("session", &planner.session),
        ("model", &planner.model),
    ] {
        if let Some(value) = value {
            object.insert(name.to_string(), serde_json::Value::String(value.clone()));
        }
    }
    serde_json::Value::Object(object).to_string()
}

fn planner_identity(ctx: &Ctx) -> Option<PlannerIdentity> {
    if let Some(subject) = ctx.on_behalf_of.as_ref() {
        if declared_actor(ctx).as_ref() != Some(subject) {
            return Some(PlannerIdentity {
                actor: Some(subject.clone()),
                harness: None,
                session: None,
                model: None,
            });
        }
    }
    let planner = PlannerIdentity {
        actor: declared_actor(ctx),
        harness: ctx.harness.clone().filter(|v| !v.trim().is_empty()),
        session: ctx.session.clone().filter(|v| !v.trim().is_empty()),
        model: ctx.resolve_model().model,
    };
    (planner.actor.is_some()
        || planner.harness.is_some()
        || planner.session.is_some()
        || planner.model.is_some())
    .then_some(planner)
}

/// Insert explicit planner headers immediately after the first title. Existing
/// leading planner headers are replaced so repeated transitions do not stack
/// duplicate declarations.
fn apply_planner_headers(body: &str, planners: &[PlannerIdentity]) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let Some(title) = lines
        .iter()
        .position(|line| line.trim_start().starts_with("# "))
    else {
        return body.to_string();
    };
    let mut end = title + 1;
    while end < lines.len() {
        let trimmed = lines[end].trim();
        if trimmed.is_empty() || trimmed.starts_with("planned-by:") {
            end += 1;
        } else {
            break;
        }
    }
    let mut out = lines[..=title].join("\n");
    out.push_str("\n\n");
    for planner in planners {
        out.push_str("planned-by: ");
        out.push_str(&planner_header(planner));
        out.push('\n');
    }
    if !planners.is_empty() {
        out.push('\n');
    }
    let rest = lines[end..].join("\n");
    out.push_str(&rest);
    if body.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// A fresh declaration also rejects a model equal to the acting session.
fn ensure_fresh_planners(
    planners: &[PlannerIdentity],
    acting_session: Option<&str>,
    remedy: &str,
) -> Result<()> {
    for planner in planners {
        planner
            .validate_coordinates(acting_session)
            .with_context(|| format!("planner {}; {remedy}", planner_header(planner)))?;
    }
    Ok(())
}

fn planners_for_write(
    ctx: &Ctx,
    kind: JournalKind,
    write: &KindWrite,
    body: &str,
) -> Result<Option<Vec<PlannerIdentity>>> {
    let planners = planners_named(ctx, kind, write, body)?;
    if let Some(planners) = &planners {
        ensure_fresh_planners(planners, ctx.session.as_deref(), "omit the field")?;
    }
    Ok(planners)
}

fn planners_named(
    ctx: &Ctx,
    kind: JournalKind,
    write: &KindWrite,
    body: &str,
) -> Result<Option<Vec<PlannerIdentity>>> {
    let explicit = !write.planned_by.is_empty() || write.no_planner;
    if explicit && kind != JournalKind::Plan {
        bail!("--planned-by and --no-planner are valid only for plan artifacts");
    }
    if write.no_planner {
        return Ok(Some(Vec::new()));
    }
    if !write.planned_by.is_empty() {
        let mut planners = write
            .planned_by
            .iter()
            .map(|raw| {
                planner_from_value(
                    &serde_json::from_str(raw)
                        .with_context(|| format!("invalid --planned-by JSON: {raw}"))?,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let (headers, malformed, _) = planner_headers(body);
        if !malformed {
            planners.extend(headers);
        }
        planners.sort_by(|a, b| a.key().cmp(&b.key()));
        planners.dedup();
        return Ok(Some(planners));
    }
    let (headers, malformed, found) = planner_headers(body);
    if malformed {
        bail!("malformed planned-by metadata in plan body");
    }
    if found {
        return Ok(Some(headers));
    }
    Ok((kind == JournalKind::Plan)
        .then(|| planner_identity(ctx))
        .flatten()
        .map(|planner| vec![planner]))
}

/// The heading a kebab-case topic reads as: `queue-row-blank` becomes
/// `Queue row blank`.
fn heading_from_topic(topic: &str) -> String {
    let words = topic.replace('-', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => words,
    }
}

/// The opening H1 heading line (`# ...`) if the first non-blank line of `body`
/// starts with `# `.
fn opening_h1(body: &str) -> Option<&str> {
    let line = body.lines().find(|line| !line.trim().is_empty())?;
    let trimmed = line.trim();
    trimmed.starts_with("# ").then_some(trimmed)
}

/// The artifact's contents: the authored body under a heading, with any
/// derived prelude between them.
///
/// An explicit title refuses a body that already opens with an H1 (`# `),
/// naming both headings rather than emitting duplicate H1s. A body that opens
/// on prose is given a heading derived from its topic, because an artifact
/// whose queue row names nothing is one nobody finds again; the derivation is
/// announced so the author can correct it while the artifact is still in front
/// of them. The heading is decided from the authored body alone, so a prelude
/// the tool derived never stands in for one the author wrote.
fn headed(topic: &str, title: Option<&str>, prelude: Option<&str>, body: &str) -> Result<String> {
    if let (Some(title), Some(existing)) = (title, opening_h1(body)) {
        bail!(
            "cannot apply --title ({title:?}, rendered as `# {title}`): body already opens with \
             H1 {existing:?}; drop --title to keep the body's heading, or remove the leading `# ` \
             line from the body"
        );
    }
    let heading = match title {
        Some(title) => Some(title.to_string()),
        None if opens_with_heading(body) => None,
        None => {
            let derived = heading_from_topic(topic);
            // The notice goes beside the result rather than into it: stdout is
            // the artifact's path, which callers capture.
            eprintln!("heading derived from slug: # {derived}");
            Some(derived)
        }
    };
    let body = match prelude {
        Some(prelude) => crate::commands::scaffold::prepended(prelude, body),
        None => body.to_string(),
    };
    Ok(match heading {
        Some(heading) => format!("# {heading}\n\n{body}"),
        None => body,
    })
}

/// A body filled into its scaffold template. The heading the author's body
/// opens with stays the artifact's first line, above the template, so a
/// template that opens on prose never hides it from [`headed`].
fn scaffolded(template: &str, content: &str) -> String {
    let mut opening = content;
    while let Some((line, rest)) = opening.split_once('\n') {
        if !line.trim().is_empty() {
            break;
        }
        opening = rest;
    }
    let heading_line = opening
        .lines()
        .next()
        .filter(|_| opens_with_heading(opening));
    match heading_line {
        Some(line) if !template.is_empty() => {
            let rest = opening[line.len()..].trim_start_matches(['\n', '\r']);
            format!(
                "{}\n\n{}",
                line.trim(),
                crate::commands::scaffold::filled(template, rest)
            )
        }
        _ => crate::commands::scaffold::filled(template, content),
    }
}

fn privacy_scanner_for_journal(ctx: &Ctx, hot: &Path) -> private_text::Scanner {
    let mut roots = vec![ctx.cwd.clone(), hot.to_path_buf(), archive_dir(hot)];
    roots.extend(config::real_home().ok());
    roots.extend(config::ai_home().ok());
    roots.extend(recorded_anchor(hot).ok().flatten().map(PathBuf::from));
    private_text::Scanner::new(roots)
}

fn note(ctx: &Ctx, kind: JournalKind, write: &KindWrite, prelude: Option<&str>) -> Result<i32> {
    let topic = write.topic.as_str();
    let title = write.title.as_deref();
    if !valid_topic(topic) {
        bail!("topic {topic:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
    }
    let (source, item_key) = declared_source(&write.source)?;
    // A discussion carries its own conventions — the stance line the tally is
    // parsed from, the quoting reply form, the resolution vocabulary — so the
    // scaffold that states them is the default rather than something an author
    // has to know exists.
    let scaffold = match (write.scaffold.as_deref(), write.no_scaffold) {
        (Some(name), _) => Some(name),
        (None, true) => None,
        (None, false) => default_scaffold(kind),
    };
    let dir = resolve_dir(&ctx.cwd)?;
    // An item this recording already filed is answered before the body is
    // read: a rescan repeating the same distillation must neither block on a
    // stdin body it will not use nor need one at all.
    if let Some(existing) =
        already_recorded(&read_events(&dir)?, source.as_ref(), item_key.as_deref())
    {
        println!("{existing}");
        return Ok(0);
    }
    // Validate attachments and read the body before touching the filesystem so
    // a bad attachment, source path, or scaffold name leaves nothing written.
    let scanner = privacy_scanner_for_journal(ctx, &dir);
    let loaded_attachments = attachments::load_sources(&write.attach, &scanner)?;
    let template = match scaffold {
        Some(name) => {
            let raw = crate::commands::scaffold::resolve(ctx, name)?;
            crate::commands::scaffold::parse(&raw)
                .with_context(|| format!("invalid scaffold {name:?}"))?
                .body
        }
        None => String::new(),
    };
    let content = match write.body_file.as_deref() {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };
    let body = attachments::append_markdown_references(
        &scaffolded(&template, &content),
        &loaded_attachments,
    );
    // An artifact with nothing in it is a queue entry that says nothing. A
    // repo-local template may be empty, so the check is on what would be
    // written rather than on which options were passed.
    if body.trim().is_empty() && title.is_none_or(|t| t.trim().is_empty()) {
        bail!("nothing to record: pass --body-file, --attach, --scaffold, or --title");
    }
    let now = Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let filename = allocate_artifact_name(&dir, &format!("{stamp}-{topic}-{}.md", kind.as_str()))?;
    let path = dir.join(&filename);

    // A derived prelude sits above the body and is never enough on its own:
    // machine-readable state is the cheap half, and an artifact carrying only
    // that says nothing a successor could not read from the repository.
    let mut contents = headed(topic, title, prelude, &body)?;
    let planners = planners_for_write(ctx, kind, write, &body)?;
    if let Some(planners) = planners.as_ref() {
        contents = apply_planner_headers(&contents, planners);
    }
    let mut event = JournalEvent::base(ctx, now, topic, "note");
    event.file = Some(filename.clone());
    event.title = title.map(str::to_string);
    event.source = source;
    event.item_key = item_key;
    event.planners = planners;
    event.attachments = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    if kind == JournalKind::Discussion {
        event.outcome = Some("unresolved".to_string());
    }

    let spooled_attachments = || {
        loaded_attachments
            .iter()
            .map(attachments::ValidatedAttachment::to_bundled)
            .collect::<Vec<_>>()
    };
    if write.spool {
        return spool_write(
            ctx,
            &stamp,
            kind.as_str(),
            topic,
            &event,
            Some(&contents),
            spooled_attachments(),
        );
    }
    let _transition = match lock_journal_transition(&dir) {
        Ok(lock) => lock,
        Err(error) if out_of_reach(&error) => {
            return spool_write(
                ctx,
                &stamp,
                kind.as_str(),
                topic,
                &event,
                Some(&contents),
                spooled_attachments(),
            );
        }
        Err(error) => return Err(error),
    };
    // A concurrent submission can claim the key while the body is read.
    if event.item_key.is_some() {
        if let Some(existing) = already_recorded(
            &read_events(&dir)?,
            event.source.as_ref(),
            event.item_key.as_deref(),
        ) {
            println!("{existing}");
            return Ok(0);
        }
    }
    for att in &loaded_attachments {
        match attachments::store_bytes(&dir, &att.id, &att.bytes, None, None) {
            Ok(()) => {}
            Err(error) if out_of_reach(&error) => {
                return spool_write(
                    ctx,
                    &stamp,
                    kind.as_str(),
                    topic,
                    &event,
                    Some(&contents),
                    spooled_attachments(),
                );
            }
            Err(error) => return Err(error),
        }
    }
    // The artifact is the first thing written, so a journal this process
    // cannot reach fails here with nothing on disk and the write spools
    // instead. Anything else is a real failure and is reported as one.
    match create_artifact(&dir, &path, &contents) {
        Ok(()) => {}
        Err(error) if out_of_reach(&error) => {
            return spool_write(
                ctx,
                &stamp,
                kind.as_str(),
                topic,
                &event,
                Some(&contents),
                spooled_attachments(),
            );
        }
        Err(error) => return Err(error),
    }
    append_event(ctx, &dir, &event)?;
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    println!("{}", path.display());
    Ok(0)
}

/// How many artifacts may share one timestamp, topic and kind before a name
/// stops being derivable. Far above any plausible burst, and low enough that a
/// caller looping on a jammed directory fails instead of spinning.
const MAX_SAME_NAME_ARTIFACTS: u32 = 1000;

/// The first free name in the series `<stem>.<ext>`, `<stem>-2.<ext>`,
/// `<stem>-3.<ext>`, …, given a predicate saying which names are taken.
fn uniquified(name: &str, taken: impl Fn(&str) -> bool) -> Result<String> {
    if !taken(name) {
        return Ok(name.to_string());
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, format!(".{extension}")),
        None => (name, String::new()),
    };
    for suffix in 2..=MAX_SAME_NAME_ARTIFACTS {
        let candidate = format!("{stem}-{suffix}{extension}");
        if !taken(&candidate) {
            return Ok(candidate);
        }
    }
    bail!("cannot derive a free name for {name}: {MAX_SAME_NAME_ARTIFACTS} are already taken")
}

/// The name an artifact is filed under, given the name its timestamp, topic
/// and kind derive.
///
/// A timestamp is second-resolution, so two artifacts filed in the same second
/// under one topic and kind derive one name; the second is filed under a
/// numeric suffix. A name counts as taken in either the hot or the cold
/// directory, so an artifact archived between the two writes cannot free its
/// own name for a successor that would then collide with it on archival.
fn allocate_artifact_name(hot: &Path, filename: &str) -> Result<String> {
    let cold = archive_dir(hot);
    uniquified(filename, |candidate| {
        hot.join(candidate).exists() || cold.join(candidate).exists()
    })
}

/// Write one artifact, creating the journal directory if it is absent.
///
/// Exclusive creation: the caller allocates a free name, and a collision that
/// survives that allocation must fail loudly rather than silently overwrite a
/// queued artifact.
fn create_artifact(dir: &Path, path: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    let _events = lock_journal_events(dir)?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create archive dir {}", dir.display()))?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| {
            format!(
                "cannot create {} (an artifact with this second's timestamp already exists)",
                path.display()
            )
        })?;
    f.write_all(contents.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))
}

fn log_line(
    ctx: &Ctx,
    topic: &str,
    message: &str,
    declared: &SourceArgs,
    outcome: Option<&str>,
    spool: bool,
) -> Result<i32> {
    if !valid_topic(topic) {
        bail!("topic {topic:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
    }
    let (source, item_key) = declared_source(declared)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let now = Utc::now();
    // Free text is always a log event: marker promotion is reserved for the
    // internal consume/archive/lane callers, so a message that happens to
    // begin with "archived " or "consumed " cannot forge a typed event.
    let mut event = JournalEvent::base(ctx, now, topic, "log");
    event.message = Some(message.to_string());
    event.source = source;
    event.item_key = item_key;
    event.outcome = outcome.map(str::to_string);
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    // A spooled write cannot consult the journal, so the rescan check belongs
    // on the path that reaches it.
    if spool {
        return spool_write(ctx, &stamp, "log", topic, &event, None, Vec::new());
    }
    let written = std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create archive dir {}", dir.display()))
        .and_then(|()| {
            let _transition = event
                .item_key
                .as_ref()
                .map(|_| lock_journal_transition(&dir))
                .transpose()?;
            // An item this recording already filed answers for itself rather
            // than being filed twice.
            if let Some(existing) = already_recorded(
                &read_events(&dir)?,
                event.source.as_ref(),
                event.item_key.as_deref(),
            ) {
                println!("{existing}");
                return Ok(());
            }
            append_event(ctx, &dir, &event)
        });
    match written {
        Ok(()) => Ok(0),
        Err(error) if out_of_reach(&error) => {
            spool_write(ctx, &stamp, "log", topic, &event, None, Vec::new())
        }
        Err(error) => Err(error),
    }
}

/// Record a further source, a recorded session or an intake item, as evidence
/// behind an existing artifact.
///
/// One item can be evidenced by several sources, and the append is explicit
/// because nothing may attach a source by inferring one from prose. The
/// artifact's body is never touched: the reference is an event, and an artifact
/// that has been consumed still accepts one, since where a record came from
/// stays worth knowing after the work it described is discharged.
fn source_attach(ctx: &Ctx, filename: &str, source: &str, item_key: Option<&str>) -> Result<i32> {
    let declared = SourceArgs {
        source: Some(source.to_string()),
        item_key: item_key.map(str::to_string),
    };
    let (source, item_key) = declared_source(&declared)?;
    let source = source.context("source-attach needs a source reference")?;
    let (dir, _, topic) = open_artifact_for_amendment(ctx, filename)?;
    let _transition = lock_journal_transition(&dir)?;
    let events = read_events(&dir)?;
    if let Some(existing) = already_recorded(&events, Some(&source), item_key.as_deref()) {
        println!("{existing}");
        return Ok(0);
    }
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "source-attach");
    event.file = Some(filename.to_string());
    event.source = Some(source);
    event.item_key = item_key;
    append_event(ctx, &dir, &event)?;
    println!("attached: {filename}");
    Ok(0)
}

/// One source behind one artifact: a recorded session or an intake item.
#[derive(Clone, Serialize)]
pub(crate) struct ArtifactSource {
    #[serde(flatten)]
    source: SourceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_key: Option<String>,
}

/// Every source an artifact was distilled from, in the order they were
/// recorded. An artifact authored here carries none.
fn artifact_sources(events: &[JournalEvent], filename: &str) -> Vec<ArtifactSource> {
    events
        .iter()
        .filter(|event| event.file.as_deref() == Some(filename))
        .filter_map(|event| {
            event.source.as_ref().map(|source| ArtifactSource {
                source: source.clone(),
                item_key: event.item_key.clone(),
            })
        })
        .collect()
}

/// The sources on a queue row: absent rather than empty, so a row for an item
/// authored here carries no field at all.
fn queue_sources(events: &[JournalEvent], filename: &str) -> Option<Vec<ArtifactSource>> {
    let sources = artifact_sources(events, filename);
    (!sources.is_empty()).then_some(sources)
}

#[derive(Serialize)]
struct SourceItemEvent {
    ts: String,
    event: String,
    topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    source: SourceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_by: Option<RecordedIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deployment_receipt: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct SourceItem {
    /// Absent on a write that declared a source without naming an item inside
    /// it. Such a write is still reported: a source arc recorded and could not
    /// list back would send the next scan to distil it again.
    #[serde(skip_serializing_if = "Option::is_none")]
    item_key: Option<String>,
    disposition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    events: Vec<SourceItemEvent>,
}

/// The origin `journal source` answers for: a recording, or an intake item.
#[derive(Serialize)]
#[serde(untagged)]
enum SourceOrigin {
    Session { harness: String, session: String },
    Intake(IntakeSource),
}

impl SourceOrigin {
    /// Whether a recorded reference names this origin.
    fn holds(&self, source: &SourceRef) -> bool {
        match (self, source) {
            (Self::Session { harness, session }, _) => {
                source.recording() == Some((harness.as_str(), session.as_str()))
            }
            (Self::Intake(origin), SourceRef::Intake(recorded)) => origin == recorded,
            (Self::Intake(_), SourceRef::Session(_)) => false,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Session { harness, session } => format!("{harness}/{session}"),
            Self::Intake(origin) => format!("intake={} item={}", origin.intake, origin.item),
        }
    }
}

#[derive(Serialize)]
struct SourceReport<'a> {
    schema: &'static str,
    #[serde(flatten)]
    origin: &'a SourceOrigin,
    items: Vec<SourceItem>,
}

/// What one recording or intake item has already produced in this journal.
///
/// Derived from the event log rather than a store of its own: the events
/// already carry every reference and every disposition, and a second index
/// would be a copy that can disagree with them.
fn source_report(
    ctx: &Ctx,
    origin: &SourceOrigin,
    item_key: Option<&str>,
    json: bool,
) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    // Keyed items group under their key; a keyless one stands alone, since
    // nothing identifies it with any other entry.
    let mut items: Vec<SourceItem> = Vec::new();
    let mut keyed: HashMap<String, usize> = HashMap::new();
    for event in &events {
        let Some(source) = event.source.as_ref() else {
            continue;
        };
        if !origin.holds(source) {
            continue;
        }
        if item_key.is_some_and(|wanted| event.item_key.as_deref() != Some(wanted)) {
            continue;
        }
        let entry = SourceItemEvent {
            ts: event.ts.clone(),
            event: event.event.clone(),
            topic: event.topic.clone(),
            file: event.file.clone(),
            source: source.clone(),
            evidence_id: event.evidence_id.clone(),
            deployment_receipt: event
                .deployment
                .as_ref()
                .map(|_| deployment::describe(event, &events)),
            link: event
                .relation
                .as_ref()
                .map(|_| relations::describe(event, &events)),
            recorded_by: event
                .evidence_id
                .as_ref()
                .map(|_| RecordedIdentity::from(event)),
        };
        match event.item_key.as_deref() {
            Some(key) => match keyed.get(key) {
                Some(&index) => {
                    let item: &mut SourceItem = &mut items[index];
                    if item.file.is_none() {
                        item.file = event.file.clone();
                    }
                    item.events.push(entry);
                }
                None => {
                    keyed.insert(key.to_string(), items.len());
                    items.push(SourceItem {
                        item_key: Some(key.to_string()),
                        disposition: item_disposition(&events, event),
                        file: event.file.clone(),
                        events: vec![entry],
                    });
                }
            },
            None => items.push(SourceItem {
                item_key: None,
                disposition: item_disposition(&events, event),
                file: event.file.clone(),
                events: vec![entry],
            }),
        }
    }

    if json {
        let report = SourceReport {
            schema: SOURCE_SCHEMA,
            origin,
            items,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }
    if items.is_empty() {
        println!("no items recorded for {}", origin.label());
        return Ok(0);
    }
    for item in &items {
        println!(
            "{} [{}]{}",
            item.item_key.as_deref().unwrap_or("(no item key)"),
            item.disposition,
            item.file
                .as_deref()
                .map(|file| format!(" {file}"))
                .unwrap_or_default()
        );
        for event in &item.events {
            let receipt = event
                .evidence_id
                .as_deref()
                .map(|id| format!(" {id}"))
                .unwrap_or_default();
            println!(
                "  {} {}{receipt} {}",
                event.ts,
                event.event,
                event.source.spec()
            );
        }
    }
    Ok(0)
}

#[derive(Serialize)]
pub(crate) struct FiledItem {
    pub(crate) file: String,
    kind: String,
    title: Option<String>,
    filed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<String>,
    /// Whether the artifact `supersedes` names was relocated out of the
    /// journal.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    supersedes_relocated: bool,
    last_activity: String,
    pub(crate) fate: String,
    untouched_days: Option<i64>,
    changes: Vec<String>,
    /// Evidence blocks appended to the item.
    evidence: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    relations: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deployments: Vec<serde_json::Value>,
    sources: Vec<ArtifactSource>,
}

pub(crate) struct FiledSession {
    harness: Option<String>,
    session: Option<String>,
    model: Option<String>,
    pub(crate) items: Vec<FiledItem>,
}

impl Serialize for FiledSession {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        if let Some(value) = &self.harness {
            map.serialize_entry("harness", value)?;
        }
        if let Some(value) = &self.session {
            map.serialize_entry("session", value)?;
        }
        map.serialize_entry("model", &self.model)?;
        map.serialize_entry("items", &self.items)?;
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
pub(crate) struct FiledReport {
    schema: &'static str,
    stale_days: u64,
    pub(crate) stale_count: usize,
    counts: std::collections::BTreeMap<String, usize>,
    pub(crate) sessions: Vec<FiledSession>,
}

/// One derivation supplies the origin query and proactive stale counts.
/// Fate records consumption except when supersession names the promoting change.
pub(crate) fn filed_report(
    ctx: &Ctx,
    session: Option<&str>,
    stale_days: u64,
) -> Result<FiledReport> {
    let dir = resolve_dir(&ctx.cwd)?;
    let project = recorded_anchor(&dir)?
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    filed_report_in(&dir, &project, session, stale_days)
}

fn filed_store(dir: &Path, project: &Path) -> Result<Option<Store>> {
    if is_global_dir(dir)? {
        return Ok(None);
    }
    match Store::resolve_root(project) {
        Ok(root) => Store::open_at(&root),
        Err(error) if error.is::<gitio::OutsideRepository>() => {
            // Git can give the same answer when HEAD or the administrative
            // directory is inaccessible. Only markers within Git's discovery
            // scope contradict an explicit non-repository answer.
            let limits = std::env::var_os("GIT_CEILING_DIRECTORIES").unwrap_or_default();
            let ceilings: Vec<_> = std::env::split_paths(&limits)
                .filter(|path| path.is_absolute())
                .map(|path| config::resolved(&path))
                .collect();
            for ancestor in project.ancestors() {
                if ancestor != project && ceilings.iter().any(|limit| limit == ancestor) {
                    break;
                }
                let marker = ancestor.join(".git");
                match marker.symlink_metadata() {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        return Err(e)
                            .with_context(|| format!("cannot inspect {}", marker.display()))
                    }
                    Ok(_) => {
                        return Err(error).with_context(|| {
                            format!("cannot resolve Git metadata at {}", marker.display())
                        })
                    }
                }
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn filing_fate(related: &[JournalEvent], file: &str, promotions: &[String]) -> String {
    let consumed = standing_consumption(related, file);
    let promoted_consumption = consumed.is_some_and(|event| {
        event.outcome.as_deref() == Some("superseded")
            && (event.promotion.is_some()
                || event.note.as_deref().is_some_and(|note| {
                    promotions
                        .iter()
                        .any(|change| note == format!("change {change}"))
                }))
    });
    if relocation(related, file).is_some() {
        "relocated".to_string()
    } else if promoted_consumption || (consumed.is_none() && !promotions.is_empty()) {
        "taken".to_string()
    } else if let Some(outcome) = consumption(related, file) {
        outcome
    } else {
        "open".to_string()
    }
}

fn filing_is_stale(
    fate: &str,
    kind: &str,
    claimed: bool,
    pinned: bool,
    activity: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    stale_days: u64,
) -> bool {
    fate == "open"
        && is_actionable_kind(kind)
        && !claimed
        && !pinned
        && activity.is_some_and(|at| {
            now.signed_duration_since(at).num_seconds().max(0) as u64
                > stale_days.saturating_mul(86_400)
        })
}

pub(crate) fn filed_report_in(
    dir: &Path,
    project: &Path,
    session: Option<&str>,
    stale_days: u64,
) -> Result<FiledReport> {
    let events = read_events(dir)?;
    let index = FileIndex::new(&events);
    let pinned = pins::pinned_files(&events);
    let changes = filed_store(dir, project)
        .with_context(|| format!("cannot discover filing ledger for {}", project.display()))?
        .map(|store| store.readable_states_shared())
        .transpose()?
        .unwrap_or_default();
    let now = Utc::now();
    let mut groups: std::collections::BTreeMap<(Option<String>, Option<String>), FiledSession> =
        std::collections::BTreeMap::new();
    let mut seen = HashSet::new();
    let mut stale_count = 0;
    for event in events
        .iter()
        .filter(|event| event.creates_artifact_in(dir, |file| index.of(file)))
    {
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Some((_, _, kind)) = parse_artifact_name(file) else {
            continue;
        };
        if !seen.insert(file.to_string()) {
            continue;
        }
        let related = index.of(file);
        let sources = artifact_sources(related, file);
        if session.is_some_and(|session| {
            event.session() != Some(session)
                && !sources.iter().any(|source| {
                    source
                        .source
                        .recording()
                        .is_some_and(|(_, recorded)| recorded == session)
                })
        }) {
            continue;
        }
        let activity = related
            .iter()
            .filter(|event| event.file.as_deref() == Some(file))
            .filter_map(JournalEvent::timestamp)
            .max()
            .unwrap_or(now);
        let age = now.signed_duration_since(activity).num_days().max(0);
        let mut promotions: Vec<String> = inventory_promotions(changes.values(), file)
            .into_iter()
            .map(|promotion| promotion.change_id)
            .collect();
        promotions.extend(
            related
                .iter()
                .filter(|event| event.file.as_deref() == Some(file))
                .filter_map(|event| {
                    event
                        .promotion
                        .as_ref()
                        .map(|promotion| promotion.change_id.clone())
                }),
        );
        promotions.sort();
        promotions.dedup();
        let fate = filing_fate(related, file, &promotions);
        let evidence = related
            .iter()
            .filter(|event| event.event == "evidence" && event.file.as_deref() == Some(file))
            .count();
        let claimed = open_artifact_claims(related, file)
            .iter()
            .any(|claim| state::claim_timing_at(&claim.state, now).active);
        let stale = filing_is_stale(
            &fate,
            &kind,
            claimed,
            pinned.contains(file),
            Some(activity),
            now,
            stale_days,
        );
        let untouched_days = (fate == "open").then_some(age);
        let fate = if stale {
            stale_count += 1;
            "stale".to_string()
        } else {
            fate
        };
        let group = groups
            .entry((
                event.harness().map(str::to_string),
                event.session().map(str::to_string),
            ))
            .or_insert_with(|| FiledSession {
                harness: event.harness().map(str::to_string),
                session: event.session().map(str::to_string),
                model: event.model.clone(),
                items: Vec::new(),
            });
        group.items.push(FiledItem {
            file: file.to_string(),
            kind,
            title: event.title.clone(),
            filed_at: event.ts.clone(),
            supersedes: event.supersedes.clone(),
            supersedes_relocated: event
                .supersedes
                .as_deref()
                .is_some_and(|origin| relocation(index.of(origin), origin).is_some()),
            last_activity: activity.to_rfc3339(),
            fate,
            untouched_days,
            changes: promotions,
            evidence,
            deployments: related
                .iter()
                .filter(|e| e.file.as_deref() == Some(file) && e.deployment.is_some())
                .map(|e| deployment::describe(e, related))
                .collect(),
            relations: related
                .iter()
                .filter(|e| e.file.as_deref() == Some(file) && e.relation.is_some())
                .map(|e| relations::describe(e, related))
                .collect(),
            sources,
        });
    }
    let sessions: Vec<_> = groups.into_values().collect();
    let mut counts: std::collections::BTreeMap<String, usize> = [
        "open",
        "taken",
        "done",
        "superseded",
        "discarded",
        "relocated",
        "stale",
    ]
    .into_iter()
    .map(|fate| (fate.to_string(), 0))
    .collect();
    for item in sessions.iter().flat_map(|group| &group.items) {
        *counts.entry(item.fate.clone()).or_default() += 1;
    }
    Ok(FiledReport {
        schema: "arc-journal-filed/1",
        stale_days,
        stale_count,
        counts,
        sessions,
    })
}

fn filed(ctx: &Ctx, session: Option<&str>, stale_days: u64, json: bool) -> Result<i32> {
    let report = filed_report(ctx, session, stale_days)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for group in &report.sessions {
            println!(
                "{} ({})",
                session_label(group.harness.as_deref(), group.session.as_deref()),
                crate::coordinate::display_model(
                    None,
                    group.model.as_deref(),
                    group.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                )
            );
            for item in &group.items {
                let age = item
                    .untouched_days
                    .map(|days| format!(", untouched {days} days"))
                    .unwrap_or_default();
                let changes = if item.changes.is_empty() {
                    String::new()
                } else {
                    format!(", change {}", item.changes.join(", "))
                };
                let evidence = if item.evidence == 0 {
                    String::new()
                } else {
                    format!(", evidence {}", item.evidence)
                };
                println!("  {} [{}{age}{changes}{evidence}]", item.file, item.fate);
                if let Some(origin) = &item.supersedes {
                    let relocated = if item.supersedes_relocated {
                        " (relocated)"
                    } else {
                        ""
                    };
                    println!("    supersedes: {origin}{relocated}");
                }
                for source in &item.sources {
                    println!(
                        "    source: {}{}",
                        source.source.spec(),
                        source
                            .item_key
                            .as_deref()
                            .map(|key| format!(" item-key={key}"))
                            .unwrap_or_default()
                    );
                }
            }
        }
        if report.sessions.is_empty() {
            println!("no filed items");
        }
    }
    Ok(0)
}

/// Recent recordings and event writers share a harness/session key.
pub(crate) fn recent_sessions(
    ctx: &Ctx,
    limit: usize,
) -> Result<(Vec<crate::session_store::RecentSession>, Vec<String>)> {
    recent_sessions_from(ctx, limit, || {
        crate::session_store::project_sessions(&ctx.cwd, limit)
    })
}

/// `recent_sessions` with the project's recordings discovered by `discover`,
/// so a caller can discover them while it reads everything else.
pub(crate) fn recent_sessions_from(
    ctx: &Ctx,
    limit: usize,
    discover: impl FnOnce() -> Result<(Vec<crate::session_store::RecentSession>, Vec<String>)>,
) -> Result<(Vec<crate::session_store::RecentSession>, Vec<String>)> {
    use crate::session_store::RecentSession;
    if limit == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let (recordings, mut unavailable) = match discover() {
        Ok(result) => result,
        Err(error) => (Vec::new(), vec![format!("recording discovery: {error:#}")]),
    };
    let mut rows: std::collections::BTreeMap<(String, String), RecentSession> =
        std::collections::BTreeMap::new();
    for row in recordings {
        let target = rows
            .entry((row.harness.clone(), row.session.clone()))
            .or_insert_with(|| RecentSession::new(&row.harness, &row.session));
        target.observe(row.last_activity, row.model.as_deref());
    }
    let store = ctx.store()?;
    let mut writers = match store.repository_events() {
        Ok(events) => crate::store::SessionWriter::of(&events),
        Err(error) => {
            unavailable.push(format!("repository events: {error:#}"));
            Vec::new()
        }
    };
    let read = store.read()?;
    for change in read.change_ids()? {
        match read.writers(&change) {
            Ok(held) => writers.extend(held),
            Err(error) => unavailable.push(format!("change {change}: {error:#}")),
        }
    }
    for writer in writers {
        let (harness, session) = (writer.harness.as_str(), writer.session.as_str());
        if present(session).is_none() || present(harness).is_none() {
            continue;
        }
        let row = rows
            .entry((harness.to_string(), session.to_string()))
            .or_insert_with(|| RecentSession::new(harness, session));
        row.observe(Some(writer.created_at), writer.model.as_deref());
    }
    let (dir, events) =
        match resolve_dir(&ctx.cwd).and_then(|dir| read_events(&dir).map(|events| (dir, events))) {
            Ok((dir, events)) => (Some(dir), events),
            Err(error) => {
                unavailable.push(format!("journal sessions: {error:#}"));
                (None, Vec::new())
            }
        };
    let mut published = HashSet::new();
    let creations: Vec<_> = events
        .iter()
        .map(|event| {
            let created = dir.as_deref().is_some_and(|dir| event.creates_artifact(dir, &events));
            if created {
                if let Some(file) = event.file.as_deref() {
                    published.insert(file);
                }
            } else if event.event == "transition" {
                unavailable.push(format!(
                    "journal transition pending: {} → {}; successor body is missing, unreadable, or unverified",
                    event.supersedes.as_deref().unwrap_or("unknown"),
                    event.file.as_deref().unwrap_or("unknown")
                ));
            }
            created
        })
        .collect();
    let mut filed = HashSet::new();
    for (event, created) in events.iter().zip(&creations) {
        let (Some(harness), Some(session)) = (event.harness(), event.session()) else {
            continue;
        };
        let row = rows
            .entry((harness.to_string(), session.to_string()))
            .or_insert_with(|| RecentSession::new(harness, session));
        row.observe(event.timestamp(), event.model.as_deref());
        if *created {
            if let Some(file) = event
                .file
                .as_deref()
                .filter(|file| parse_artifact_name(file).is_some())
            {
                if filed.insert(file.to_string()) {
                    row.journal_items += 1;
                }
            }
        }
    }
    for (event, created) in events.iter().zip(&creations) {
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Some((_, _, kind)) = parse_artifact_name(file) else {
            continue;
        };
        if !["handoff", "conclusion"].contains(&kind.as_str())
            || !(*created || (event.event == "source-attach" && published.contains(file)))
        {
            continue;
        }
        let mut named = Vec::new();
        if let (true, Some(harness), Some(session)) = (*created, event.harness(), event.session()) {
            named.push((harness, session));
        }
        if let Some(recording) = event.source.as_ref().and_then(SourceRef::recording) {
            named.push(recording);
        }
        for (harness, session) in named {
            if present(harness).is_none() || present(session).is_none() {
                continue;
            }
            let row = rows
                .entry((harness.to_string(), session.to_string()))
                .or_insert_with(|| RecentSession::new(harness, session));
            let names = if kind == "handoff" {
                &mut row.handoffs
            } else {
                &mut row.conclusions
            };
            if !names.iter().any(|name| name == file) {
                names.push(file.to_string());
            }
        }
    }
    let mut rows: Vec<_> = rows.into_values().collect();
    let now = Utc::now();
    for row in &mut rows {
        row.unfiled = row
            .last_activity
            .is_some_and(|activity| activity >= now - chrono::Duration::days(7))
            && row.journal_items == 0
            && row.handoffs.is_empty()
            && row.conclusions.is_empty();
    }
    rows.sort_by(|left, right| {
        right
            .last_activity
            .cmp(&left.last_activity)
            .then_with(|| (&left.harness, &left.session).cmp(&(&right.harness, &right.session)))
    });
    rows.truncate(limit);
    Ok((rows, unavailable))
}

/// Add a position to a live artifact and emit a typed `position` event.
/// The Markdown block and the event are the two halves of the design: the
/// block is for people and structural stance parsing; the event supplies the
/// stable position ID, activity time, identity, and reply edge. Advisory and
/// fail-open like every journal write — the block is appended even if the
/// identity is only partially known, and the file stays hand-writable.
#[allow(clippy::too_many_arguments)]
fn position(
    ctx: &Ctx,
    filename: &str,
    reference: Option<&str>,
    body_file: &str,
    stance: Option<PositionStance>,
    question: Option<&str>,
    option: Option<&str>,
    archived: bool,
    attach: &[PathBuf],
) -> Result<i32> {
    // A branch needs both halves: which question, and which of its answers.
    // Refusing here keeps a half-declared branch out of the log, where it
    // would render as a position arguing under nothing.
    let branch = match (question, option) {
        (Some(question), Some(option)) => Some((question.to_string(), option.to_string())),
        (None, None) => None,
        (Some(_), None) => bail!("--question needs --option: name the branch this position argues"),
        (None, Some(_)) => {
            bail!("--option needs --question: name the question the branch belongs to")
        }
    };
    // Refuse a malformed name or a branch on a non-discussion before the body
    // is read: with `--body-file -` the read waits on stdin, and a caller who
    // mistyped the filename would wait with it rather than being told.
    let (_, kind) = check_artifact_name(ctx, filename)?;
    if branch.is_some() && kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    if archived {
        open_archived_discussion(ctx, filename)?;
    } else {
        open_artifact(ctx, filename)?;
    }
    let dir_preview = resolve_dir(&ctx.cwd)?;
    let scanner = privacy_scanner_for_journal(ctx, &dir_preview);
    let loaded_attachments = attachments::load_sources(attach, &scanner)?;
    // Body reads hold no transition lock; the target is checked again under it.
    let body = read_body_verbatim(body_file)?;
    if let Some(requested) = stance {
        if let Some(body_stance) = opening_position_stance(&body) {
            let body_label = if body_stance.is_empty() {
                "<empty>"
            } else {
                body_stance.as_str()
            };
            if body_stance == requested.as_str() {
                bail!(
                    "body already opens with stance {body_label}; --stance {} would emit a duplicate stance line",
                    requested.as_str()
                );
            }
            bail!(
                "body opens with stance {body_label}, but --stance {} requests a different stance",
                requested.as_str()
            );
        }
    }

    // Positions ride an open discussion in the hot directory; a cold archived
    // artifact is a closed record, not an append target.
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic, _kind, storage) = if archived {
        let (dir, path, topic) = open_archived_discussion(ctx, filename)?;
        (
            dir,
            path,
            topic,
            JournalKind::Discussion.as_str().to_string(),
            "archived",
        )
    } else {
        let (dir, path, topic, kind) = open_artifact(ctx, filename)?;
        (dir, path, topic, kind, "hot")
    };
    let existing = read_events(&dir)?;
    // A branch naming a question that was never posed, or an option it never
    // offered, is an orphan: it renders under nothing and silently drops out of
    // every branch count. Refuse it rather than record it.
    if let Some((question, option)) = &branch {
        let artifact = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let (_, unrecorded_answers) = unrecorded_question_blocks(&artifact, &existing, filename);
        if unrecorded_answers.iter().any(|id| id == question) {
            bail!(
                "{question} has a visible answer block with no typed event; repair the journal before extending its branches"
            );
        }
        let Some(posed) = existing.iter().find(|event| {
            event.known()
                && event.event == "question"
                && event.file.as_deref() == Some(filename)
                && event.question_id.as_deref() == Some(question.as_str())
        }) else {
            bail!("no question {question} on {filename}");
        };
        let offered = posed.options.clone().unwrap_or_default();
        if !offered.iter().any(|value| value == option) {
            bail!(
                "{option:?} is not one of the options {question} offered ({})",
                offered.join(", ")
            );
        }
        if Amendments::collect(&existing, filename).answer_stands(question)
            && existing.iter().any(|event| {
                event.event == "answer"
                    && event.file.as_deref() == Some(filename)
                    && event.question_id.as_deref() == Some(question.as_str())
            })
        {
            bail!("{question} is already answered; its branches are closed");
        }
    }

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let position_id = format!("pos-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let (harness, _) = identity(ctx);
    // The heading is tool-computed so the position timestamp is never authored
    // by hand. The model, when known, is the primary attribution — the whole
    // reason positions carry `### Position <id> (<model> via <harness>, <ts>)`.
    let under = match &branch {
        Some((question, option)) => format!(" under {question}={option}"),
        None => String::new(),
    };
    let heading = format!(
        "### Position {position_id} ({}){under}{}",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts),
        if archived { " [archived]" } else { "" }
    );
    let body = attachments::append_markdown_references(&body, &loaded_attachments);
    let position_body = match stance {
        Some(stance) => format!("Position: {}\n{body}", stance.as_str()),
        None => body,
    };
    let block = format!("\n{heading}\n\n{}\n", position_body.trim_end_matches('\n'));
    let attachment_store = if archived {
        archive_dir(&dir)
    } else {
        dir.clone()
    };
    for att in &loaded_attachments {
        attachments::store_bytes(&attachment_store, &att.id, &att.bytes, None, None)?;
    }

    // Append-only write: O_APPEND places the block at the current end even if
    // another writer added a position since, so concurrent appends never clobber
    // each other the way a read-modify-write would.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .with_context(|| format!("cannot open {} for append", path.display()))?;
        f.write_all(block.as_bytes())
            .with_context(|| format!("cannot append to {}", path.display()))?;
    }

    let mut event = JournalEvent::base(ctx, now, &topic, "position");
    event.file = Some(filename.to_string());
    event.position_id = Some(position_id);
    event.reference = reference.map(str::to_string);
    event.stance = stance.map(|stance| stance.as_str().to_string());
    event.storage_at_write = Some(storage.to_string());
    event.attachments = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    if let Some((question, option)) = branch {
        event.question_id = Some(question);
        event.option = Some(option);
    }
    append_event(ctx, &dir, &event)?;
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    println!("{}", path.display());
    Ok(0)
}

/// The canonical payload excludes the generated heading, target, source
/// metadata and writer. Final line feeds are normalized by block_bytes.
fn evidence_payload_digest(
    title: Option<&str>,
    body: &str,
    attachments: &[attachments::AttachmentRef],
) -> Result<String> {
    let payload = serde_json::to_string(&(title, body.trim_end_matches('\n'), attachments))?;
    Ok(crate::journal_exchange::body_digest(&payload))
}

/// Only a keyed receipt reserves an exclusive binding on exchange. Historical
/// associations without a payload remain readable even when they overlap.
fn check_evidence_keys<'a>(events: impl IntoIterator<Item = &'a JournalEvent>) -> Result<()> {
    let mut keys = HashMap::new();
    let mut ids = HashMap::new();
    for event in events {
        let keyed = event.evidence_payload_digest.is_some();
        if let Some(id) = &event.evidence_id {
            if let Some(previous) = ids.insert(id, keyed) {
                if previous || keyed {
                    bail!("ambiguous evidence receipt {id}");
                }
            }
        }
        if let (Some(source), Some(key)) = (&event.source, &event.item_key) {
            if let Some(previous) = keys.insert((source.origin(), key), event) {
                if keyed || previous.evidence_payload_digest.is_some() {
                    bail!(
                        "conflicting source item {key:?} on {} and {}",
                        item_label(previous),
                        item_label(event)
                    );
                }
            }
        }
    }
    Ok(())
}

/// A receipt must still identify one published block. Exchange section
/// validation also accounts for a recorded redaction of that block.
fn check_evidence_blocks(body: &str, events: &[JournalEvent], file: &str) -> Result<()> {
    if !events
        .iter()
        .any(|e| e.file.as_deref() == Some(file) && e.evidence_payload_digest.is_some())
    {
        return Ok(());
    }
    let own: Vec<_> = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file))
        .cloned()
        .collect();
    for block in artifact_entry_blocks(body, &own, file) {
        if block.kind == "evidence"
            && !block.id.as_ref().is_some_and(|id| {
                own.iter().any(|event| {
                    event.event == "evidence" && event.evidence_id.as_ref() == Some(id)
                })
            })
        {
            bail!("cannot verify evidence on {file}: unrecorded evidence block; run `arc journal doctor`");
        }
    }
    crate::journal_exchange::sections(body, &own)
        .with_context(|| format!("cannot verify evidence on {file}"))?;
    Ok(())
}

/// Append evidence to a live artifact of any kind and emit a typed `evidence`
/// event. The block adds to what an item says without replacing it, which is
/// what makes it the way to extend a live todo, feature request, or plan
/// rather than filing a successor. It carries no stance and no reply edge, so
/// it never enters a stance tally; the event supplies the stable id, the
/// activity time, and the writer.
fn evidence(
    ctx: &Ctx,
    (mut relation, submission): (Option<relations::Link>, Option<deployment::Submission>),
    declared: &SourceArgs,
    filename: &str,
    body_file: Option<&str>,
    title: Option<&str>,
    attach: &[PathBuf],
) -> Result<i32> {
    let (source, item_key) = declared_source(declared)?;
    let title = title.map(block_title).transpose()?;
    check_artifact_name(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let key = source.as_ref().zip(item_key.as_deref());
    // Recover a prepared append before looking up the original target. A
    // filing without a payload answers even when stdin is unavailable.
    if let Some((origin, key)) = key {
        let _transition = lock_journal_transition(&dir)?;
        let events = read_events_strict_in(&dir)?.unwrap_or_default();
        if let Some(existing) = recorded_item(&events, origin, key) {
            if existing.evidence_payload_digest.is_none() {
                check_evidence_keys(&events)?;
                println!("{}", existing_item(&events, existing));
                return Ok(0);
            }
        } else {
            open_artifact(ctx, filename)?;
        }
    } else {
        open_artifact(ctx, filename)?;
    }
    let scanner = privacy_scanner_for_journal(ctx, &dir);
    let mut loaded_attachments = attachments::load_sources(attach, &scanner)?;
    if key.is_some() {
        // A retry may read the same image from a different host or filename.
        // Only generated labels are positional. Authored Markdown stays verbatim.
        for (index, image) in loaded_attachments.iter_mut().enumerate() {
            image.alt = format!("Attached image {}", index + 1);
        }
    }
    let attachments: Vec<_> = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    let raw_body = match body_file {
        Some(source) => read_body_verbatim(source)?,
        None => String::new(),
    };
    let body = attachments::append_markdown_references(&raw_body, &loaded_attachments);
    if body.trim().is_empty() {
        bail!("evidence needs a body or --attach: say what was found");
    }

    let _transition = lock_journal_transition(&dir)?;
    let typed = relation.is_some() || submission.is_some();
    let recorded = if key.is_some() || typed {
        read_events_strict_in(&dir)?.unwrap_or_default()
    } else {
        read_events(&dir)?
    };
    let mut deployment = None;
    let payload = if let Some(submission) = submission {
        let receipt = deployment::Receipt {
            submission,
            content_digest: evidence_payload_digest(title.as_deref(), &body, &attachments)?,
        };
        let digest = receipt.payload_digest()?;
        deployment = Some(Box::new(receipt));
        Some(digest)
    } else if let Some(link) = &mut relation {
        link.content_digest = evidence_payload_digest(title.as_deref(), &body, &attachments)?;
        Some(link.payload_digest()?)
    } else if key.is_some() {
        Some(evidence_payload_digest(
            title.as_deref(),
            &body,
            &attachments,
        )?)
    } else {
        None
    };
    if let Some((origin, key)) = key {
        if let Some(existing) = recorded_item(&recorded, origin, key) {
            check_evidence_keys(&recorded)?;
            let summary = existing_item(&recorded, existing);
            if let Some(previous) = &existing.evidence_payload_digest {
                if Some(previous) != payload.as_ref() {
                    bail!("conflicting evidence payload for item {key:?}; {summary}");
                }
                let file = existing
                    .file
                    .as_deref()
                    .context("evidence without an artifact")?;
                ensure_storage_settled(&dir, &recorded, file)?;
                let handle = open_artifact_body_nofollow(&dir, file)?
                    .with_context(|| format!("missing evidence body; {summary}"))?;
                check_evidence_blocks(&std::io::read_to_string(handle)?, &recorded, file)?;
            }
            println!("{summary}");
            return Ok(0);
        }
    }
    if typed {
        check_evidence_keys(&recorded)?;
    }
    let (_, path, topic, _kind) = open_artifact(ctx, filename)?;
    let mut scan = EntryScan::after_recorded(&recorded, filename);
    for line in body.lines() {
        if !quoted_entry_line(line, &mut scan, &recorded, filename) {
            if is_position_heading(line) {
                bail!("evidence cannot contain a structural position heading; quote the example or use journal position");
            }
            if payload.is_some() && entry_heading_token(line).is_some() {
                bail!(
                    "keyed evidence cannot contain a structural entry heading; quote the example"
                );
            }
        }
    }
    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let evidence_id = format!("evd-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let (harness, _) = identity(ctx);
    let heading = format!(
        "### Evidence {evidence_id} ({}){}",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts),
        title
            .as_deref()
            .map(|title| format!(": {title}"))
            .unwrap_or_default()
    );
    let mut event = JournalEvent::base(ctx, now, &topic, "evidence");
    event.file = Some(filename.to_string());
    event.title = title;
    event.evidence_id = Some(evidence_id.clone());
    event.storage_at_write = Some("hot".to_string());
    event.attachments = attachments;
    event.source = source;
    event.item_key = item_key;
    event.evidence_payload_digest = payload;
    event.relation = relation;
    event.deployment = deployment;
    if event.source.is_some() || typed {
        let mut contents =
            std::io::read_to_string(workbench::open_journal_file(&dir, false, filename)?)?;
        let basis = crate::journal_exchange::body_digest(&contents);
        let block = block_bytes(&heading, &body);
        contents.push_str(&block);
        if event.evidence_payload_digest.is_some() {
            event.digest = Some(crate::journal_exchange::body_digest(&block));
            if event.relation.is_some() {
                event.relation_scope = Some(crate::journal_exchange::body_digest(&contents));
            }
            if typed && !event.known() {
                bail!("typed evidence requires a declared actor or harness and session and valid metadata at or before recording");
            }
            let mut events = recorded;
            events.push(event.clone());
            check_evidence_blocks(&contents, &events, filename)?;
        }
        commit_body_and_event(
            ctx,
            &dir,
            filename,
            Some(basis),
            contents,
            &event,
            &loaded_attachments,
        )?;
    } else {
        for att in &loaded_attachments {
            attachments::store_bytes(&dir, &att.id, &att.bytes, None, None)?;
        }
        append_block(&path, &heading, &body)?;
        append_event(ctx, &dir, &event)?;
    }
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    if event.item_key.is_some() || typed {
        println!("recorded: {filename} [open] {evidence_id}");
    } else {
        println!("{}", path.display());
    }
    Ok(0)
}

/// An appended block's title: one line, since it shares the heading line
/// whose ID every reader keys on.
fn block_title(title: &str) -> Result<String> {
    if title.contains(['\n', '\r']) {
        bail!("--title must be a single line");
    }
    let trimmed = title.trim();
    if trimmed.is_empty() {
        bail!("--title must name the block, or be omitted");
    }
    Ok(trimmed.to_string())
}

/// The syntactic half of the artifact preflight, separable because it writes
/// nothing: a caller who mistyped a name learns so before a body is read from
/// stdin. A path to a journal artifact's file is refused naming the reference
/// that resolves it.
fn check_artifact_name(ctx: &Ctx, filename: &str) -> Result<(String, String)> {
    refuse_foreign_write(filename)?;
    if filename.contains(['/', '\\']) {
        let spelled = reference_for_path(&ctx.cwd, filename);
        if let Some(spelled) = &spelled {
            refuse_foreign_write(spelled)?;
        }
        return Err(path_refusal(filename, spelled.as_deref()));
    }
    let Some((_, topic, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    Ok((topic, kind))
}

/// Shared preflight for an operation on an open artifact: the filename is a
/// name, the artifact exists, and it has not been consumed. A consumed
/// artifact is a closed record, so a later operation must not edit its history.
fn open_artifact(ctx: &Ctx, filename: &str) -> Result<(PathBuf, PathBuf, String, String)> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    ensure_storage_settled(&dir, &read_events(&dir)?, filename)?;
    let path = dir.join(filename);
    if !path.is_file() {
        return Err(missing_write_target(&dir, filename));
    }
    if is_consumed(&read_events(&dir)?, filename) {
        let successor = if kind == JournalKind::Discussion.as_str() {
            "open a successor discussion".to_string()
        } else {
            format!("file a successor {kind}")
        };
        bail!(
            "cannot append to consumed artifact {filename}; {successor}, \
             or amend the record with `journal correct` or `journal retract`"
        );
    }
    Ok((dir, path, topic, kind))
}

/// Explicit cold-storage preflight for a new discussion position. Shelving
/// keeps unresolved discussions appendable, but the caller must name the cold
/// store so an accidental write cannot silently resurrect ordinary history.
fn open_archived_discussion(ctx: &Ctx, filename: &str) -> Result<(PathBuf, PathBuf, String)> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    if kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    let hot = resolve_dir(&ctx.cwd)?;
    let cold = archive_dir(&hot);
    let path = cold.join(filename);
    if !path.is_file() {
        if artifact_body_path(&hot, filename).is_none() {
            return Err(missing_write_target(&hot, filename));
        }
        bail!("no archived artifact {filename} in {}", cold.display());
    }
    let events = read_events(&hot)?;
    ensure_storage_settled(&hot, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("cannot append to consumed archived artifact {filename}");
    }
    if artifact_resolution(&events, filename).0.as_deref() != Some("unresolved") {
        bail!("cold discussion resolution is unknown; classify it with `arc journal archive {filename} --unresolved --note <reason>`");
    }
    Ok((hot, path, topic))
}

/// Shared preflight for appending to an open discussion, including the
/// discussion-only kind check.
fn open_discussion(ctx: &Ctx, filename: &str) -> Result<(PathBuf, PathBuf, String)> {
    let (dir, path, topic, kind) = open_artifact(ctx, filename)?;
    if kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    Ok((dir, path, topic))
}

/// Open a discussion for settling a question that was already posed. A
/// consumed artifact is closed to new work, positions, and questions, but its
/// unanswered question remains a live obligation and may receive its one
/// settlement block.
///
/// The cold archive is searched after the hot journal, because consumption is
/// what makes an artifact archivable: an open question outlives its source,
/// and the source it outlives is exactly the kind that has already moved.
fn open_discussion_for_answer(ctx: &Ctx, filename: &str) -> Result<(PathBuf, PathBuf, String)> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    if kind != JournalKind::Discussion.as_str() {
        bail!("{filename} is a {kind}, not a discussion");
    }
    let hot = resolve_dir(&ctx.cwd)?;
    ensure_storage_settled(&hot, &read_events(&hot)?, filename)?;
    // The events stay in the hot journal, so the answer is recorded there
    // whichever directory holds the body it is appended to.
    let Some(path) = artifact_body_path(&hot, filename) else {
        return Err(missing_write_target(&hot, filename));
    };
    Ok((hot, path, topic))
}

/// Record that an open artifact was checked against the source the checker
/// was standing in. An unborn or otherwise headless checkout still gets the
/// verification fact; it simply has no revision to compare later.
///
/// The revision is the head of the checkout that was read. From the primary
/// checkout that is the project anchor. From a fork's worktree it is the
/// fork's own head, recorded with the scope that names it, because a fork
/// carries commits the anchor does not: stamping the anchor there would
/// credit the check to code nobody opened.
fn verified(ctx: &Ctx, filename: &str, note: Option<&str>) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory.clone();
    let _transition = lock_journal_transition(&dir)?;
    let (dir, _path, topic, _kind) = open_artifact(ctx, filename)?;
    let fork = crate::commands::fork::current(&ctx.cwd).ok().flatten();
    let (verified_revision, verified_scope) = match &fork {
        Some(fork) => (
            gitio::head_if_present(&fork.worktree)?,
            Some(format!("fork:{}", fork.slug)),
        ),
        None => (
            match resolution.anchor.as_deref() {
                Some(anchor) => gitio::head_if_present(anchor)?,
                None => None,
            },
            None,
        ),
    };
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "verified");
    event.file = Some(filename.to_string());
    event.verified_revision = verified_revision;
    event.verified_scope = verified_scope;
    event.note = note.map(str::to_string);
    append_event(ctx, &dir, &event)?;
    println!(
        "verified: {filename}{}{}",
        event
            .verified_revision
            .as_deref()
            .map(|revision| format!(" at {revision}"))
            .unwrap_or_default(),
        fork.map(|fork| format!(" in fork {}", fork.slug))
            .unwrap_or_default()
    );
    Ok(0)
}

/// The exact bytes a block adds to an artifact. Kept apart from the write so
/// a caller that must record what it appended digests the same text the file
/// received rather than a reconstruction of it.
fn block_bytes(heading: &str, body: &str) -> String {
    format!("\n{heading}\n\n{}\n", body.trim_end_matches('\n'))
}

fn append_block(path: &Path, heading: &str, body: &str) -> Result<()> {
    use std::io::Write;
    let block = block_bytes(heading, body);
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .with_context(|| format!("cannot open {} for append", path.display()))?;
    f.write_all(block.as_bytes())
        .with_context(|| format!("cannot append to {}", path.display()))
}

/// Pose a question only a person can settle.
///
/// Placement is the whole design. An `opening` question is answered before any
/// position exists, so every participant argues from the same premise. A
/// `closing` question is answered once the argument is in, so the answer is
/// made with the reasoning in front of it. There is no mid-argument placement,
/// because a question that blocks mid-run turns a delegated argument into
/// something the caller has to watch.
fn question(
    ctx: &Ctx,
    filename: &str,
    placement: &str,
    options: &[String],
    body_file: &str,
    settle_by: Option<&str>,
    delegate: Option<&str>,
) -> Result<i32> {
    let mut seen = HashSet::new();
    for option in options {
        if option.trim().is_empty() {
            bail!("an option cannot be empty");
        }
        if !seen.insert(option.as_str()) {
            bail!("option {option:?} is offered twice; a choice needs distinct answers");
        }
    }
    if options.len() < 2 {
        bail!("a question needs at least two options; one option is a statement");
    }
    open_discussion(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    let resolution = resolve(&ctx.cwd)?;
    let anchor = resolution.anchor.clone();
    let _transition = lock_journal_transition(&resolution.directory)?;
    let (dir, path, topic) = open_discussion(ctx, filename)?;

    let now = Utc::now();
    // Posing records a question whose delivery this build can report, so the
    // facility is marked here as well as at the first delivery. Without it the
    // first question in a journal would read as predating the record, and a
    // project that has never delivered anything could never say that nobody
    // has been asked.
    ensure_capability(
        ctx,
        &dir,
        now,
        anchor.as_deref(),
        &read_events(&dir)?,
        QUESTION_DELIVERY_CAPABILITY,
    )?;
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let question_id = format!("q-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let settle_by = match (settle_by, delegate) {
        (Some("person"), None) | (None, None) => None,
        (Some("anyone"), None) => Some("anyone".to_string()),
        (Some("delegate"), Some(name)) if name.trim().is_empty() => {
            bail!("--delegate <name> cannot be empty")
        }
        (Some("delegate"), Some(name)) => Some(format!("delegate:{}", name.trim())),
        (Some("delegate"), None) => {
            bail!("--settle-by delegate needs --delegate <name>: name who may answer")
        }
        (Some(other), _) if other != "person" && other != "anyone" => {
            bail!("unknown --settle-by value {other:?}; expected person, anyone, or delegate")
        }
        _ => bail!("--delegate is valid only with --settle-by delegate"),
    };
    // The heading carries the settle-by when it is not the default, so the
    // artifact itself answers "who may settle this" where the prose reads.
    let settle_label = match &settle_by {
        Some(value) if value != "person" => format!(" — settle by {value}"),
        _ => String::new(),
    };
    let heading = format!(
        "### Question {question_id} ({placement}, {ts}){settle_label} — {}",
        options.join(" | ")
    );
    append_block(&path, &heading, &body)?;

    let mut event = JournalEvent::base(ctx, now, &topic, "question");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id);
    event.placement = Some(placement.to_string());
    event.options = Some(options.to_vec());
    // Absent means the classic default: a person. Recording it explicitly
    // would rewrite the meaning of every event already on disk.
    event.settle_by = settle_by;
    append_event(ctx, &dir, &event)?;
    println!("{}", path.display());
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn answer_dispatch(
    ctx: &Ctx,
    filename: Option<&str>,
    question_id: Option<&str>,
    option: Option<&str>,
    other: Option<&str>,
    body_file: Option<&str>,
    handle: Option<&str>,
    batch: Option<&str>,
) -> Result<i32> {
    if handle.is_some() || batch.is_some() {
        let Some(handle) = handle else {
            bail!("--batch requires --handle <opaque>");
        };
        let Some(batch) = batch else {
            bail!("--handle requires --batch <file|->");
        };
        let handle = handle.trim();
        if handle.is_empty() {
            bail!("--handle must not be empty");
        }
        if filename.is_some() {
            bail!(
                "do not pass a filename with --handle and --batch; target discussions come from the handle's slots"
            );
        }
        if question_id.is_some() || option.is_some() || other.is_some() {
            bail!(
                "do not combine --question, --option, or --other with --batch; put each slot's reply in the batch input"
            );
        }
        if batch == "-" && body_file == Some("-") {
            bail!(
                "--batch - and --body-file - cannot both read stdin; pass a file path for one of them"
            );
        }
        return batch_answer(ctx, handle, batch, body_file);
    }

    let Some(filename) = filename else {
        bail!(
            "pass <filename> and --question <id> to answer one question, or --handle <opaque> --batch <file|-> for a batch"
        );
    };
    let Some(question_id) = question_id else {
        bail!("--question <id> is required when answering a single question");
    };
    if option.is_none() && other.is_none() {
        bail!("--option or --other is required when answering a single question");
    }
    let Some(body_file) = body_file else {
        bail!("--body-file <file|-> is required when answering a single question");
    };
    answer(ctx, filename, question_id, option, other, body_file)
}

fn unargued_closing_branches(
    events: &[JournalEvent],
    filename: &str,
    question_id: &str,
    placement: Option<&str>,
    offered: &[String],
) -> Vec<String> {
    if placement != Some("closing") {
        return Vec::new();
    }
    let argued: HashSet<&str> = events
        .iter()
        .filter(|event| {
            event.event == "position"
                && event.file.as_deref() == Some(filename)
                && event.question_id.as_deref() == Some(question_id)
        })
        .filter_map(|event| event.option.as_deref())
        .collect();
    offered
        .iter()
        .filter(|offered| !argued.contains(offered.as_str()))
        .cloned()
        .collect()
}

fn print_answer_advisories(
    question_id: &str,
    chosen_display: &str,
    unargued: &[String],
    departed: &[Suggestion],
) {
    if !unargued.is_empty() {
        let branches = if unargued.len() == 1 {
            "one branch"
        } else {
            "branches"
        };
        println!(
            "warning: {question_id} was answered with {branches} never argued ({})",
            unargued.join(", ")
        );
    }
    if !departed.is_empty() {
        let named = departed
            .iter()
            .map(|suggestion| format!("{} by {}", suggestion.option, suggestion.by))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "warning: {question_id} was answered with {chosen_display}, departing from standing suggestions ({named})"
        );
    }
}

/// Settle an open question by choosing one of the options it offered.
///
/// The losing branches are not deleted. A branch that was argued and not taken
/// is evidence about the one that was, and it is the only record that the
/// alternative was explored rather than never considered.
fn answer(
    ctx: &Ctx,
    filename: &str,
    question_id: &str,
    option: Option<&str>,
    other: Option<&str>,
    body_file: &str,
) -> Result<i32> {
    open_discussion_for_answer(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_discussion_for_answer(ctx, filename)?;
    let events = read_events(&dir)?;
    let artifact = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let (_, unrecorded_answers) = unrecorded_question_blocks(&artifact, &events, filename);
    if unrecorded_answers.iter().any(|id| id == question_id) {
        bail!(
            "{question_id} has a visible answer block with no typed event; repair the journal before settling it again"
        );
    }

    let Some(posed) = events.iter().find(|event| {
        event.known()
            && event.event == "question"
            && event.file.as_deref() == Some(filename)
            && event.question_id.as_deref() == Some(question_id)
    }) else {
        bail!("no question {question_id} on {filename}");
    };
    let offered = posed.options.clone().unwrap_or_default();
    // An answerer who steps outside the menu is settling the question, not
    // failing to answer it — every harness prompt offers that path, and
    // refusing it would send the answer back through prose arc cannot read.
    // It stays a separate flag so a mistyped option cannot become one
    // silently: a typo would then look like a decision.
    let chosen = match (option, other) {
        (Some(option), None) => {
            if !offered.iter().any(|value| value == option) {
                bail!(
                    "{option:?} is not one of the options {question_id} offered ({}); \
                     pass --other to answer outside them",
                    offered.join(", ")
                );
            }
            Chosen::Offered(option)
        }
        (None, Some(other)) if other.trim().is_empty() => {
            bail!("--other must say what the answer is")
        }
        // It is interpolated into a single-line `### Answer` heading, so a
        // newline would let the answer impersonate the next block heading at
        // exactly the point a parser resumes. Reasoning belongs in the body,
        // which is verbatim and unconstrained.
        (None, Some(other)) if other.contains(['\n', '\r']) => {
            bail!("--other must be a single line; put the reasoning in --body-file")
        }
        (None, Some(other)) => Chosen::OffMenu(other.trim()),
        _ => bail!("pass exactly one of --option or --other"),
    };
    if Amendments::collect(&events, filename).answer_stands(question_id) {
        bail!("{question_id} is already answered; open a successor question to revisit it");
    }
    // A warning, like every other thing this surface says about
    // participation. Enforcing it would measure the typed binding rather
    // than the arguing: a discussion whose positions argue every branch on
    // the merits without carrying the two flags would be refused, while a
    // thin position filed under each losing branch would satisfy it —
    // which is the choice-between-labels the requirement exists to
    // prevent. The answerer is told what was never argued and decides
    // whether that matters.
    let unargued = unargued_closing_branches(
        &events,
        filename,
        question_id,
        posed.placement.as_deref(),
        &offered,
    );

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let (harness, _) = identity(ctx);
    let who = heading_stamp(attribution(ctx, harness.as_deref()), &ts);
    // A standing suggestion is advice the answerer may follow or leave. The
    // answer is still theirs to give; naming what it departed from keeps a
    // reader from reconstructing the standing advice out of branch prose.
    let suggestions = suggestions_from(&events, filename, question_id);
    let chosen_option = match chosen {
        Chosen::Offered(option) => Some(option),
        Chosen::OffMenu(_) => None,
    };
    let departed: Vec<Suggestion> = suggestions
        .into_iter()
        .filter(|suggestion| chosen_option != Some(suggestion.option.as_str()))
        .collect();
    let heading = match chosen {
        Chosen::Offered(option) => format!("### Answer {question_id} = {option} ({who})"),
        Chosen::OffMenu(answer) => {
            format!("### Answer {question_id} = (none offered) {answer} ({who})")
        }
    };
    append_block(&path, &heading, &body)?;

    let mut event = JournalEvent::base(ctx, now, &topic, "answer");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id.to_string());
    event.digest = Some(crate::journal_exchange::body_digest(&block_bytes(
        &heading, &body,
    )));
    match chosen {
        Chosen::Offered(option) => event.option = Some(option.to_string()),
        Chosen::OffMenu(answer) => {
            event.option = Some(answer.to_string());
            event.off_menu = Some(true);
        }
    }
    append_event(ctx, &dir, &event)?;
    let mut post_events = events;
    post_events.push(event);
    drop(_transition);
    println!("{}", path.display());
    let chosen_display = match chosen {
        Chosen::Offered(option) => option,
        Chosen::OffMenu(answer) => answer,
    };
    print_answer_advisories(question_id, chosen_display, &unargued, &departed);
    match released_wait_lines(ctx, &dir, &post_events, filename, question_id, now) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
        }
        Err(error) => {
            eprintln!("warning: could not report released waits: {error:#}");
        }
    }
    Ok(0)
}

#[derive(Debug, PartialEq, Eq)]
enum BatchChoice {
    Letter(char),
    ExactOption(String),
    Other(String),
}

#[derive(Debug, PartialEq, Eq)]
struct BatchEntry {
    line_no: usize,
    slot: usize,
    choice: BatchChoice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResolvedChoice {
    Offered(String),
    OffMenu(String),
}

impl ResolvedChoice {
    fn display_text(&self) -> &str {
        match self {
            Self::Offered(option) | Self::OffMenu(option) => option.as_str(),
        }
    }

    fn display_summary(&self) -> String {
        match self {
            Self::Offered(option) => option.clone(),
            Self::OffMenu(text) => format!("(other) {text}"),
        }
    }
}

/// Parse batch answer lines (`<slot><letter>`, `<slot>=<option>`, or
/// `<slot> other <single-line answer>`), ignoring blank lines and `#` comments.
fn parse_batch_entries(input: &str) -> Result<Vec<BatchEntry>> {
    let mut entries = Vec::new();
    let mut seen_slots: HashMap<usize, usize> = HashMap::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        if raw_line.contains('\r') {
            bail!("batch line {line_no}: line must not contain bare carriage returns");
        }
        let line = raw_line.trim_start();
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let digit_len = trimmed
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digit_len == 0 {
            bail!(
                "batch line {line_no}: expected `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>`, got {trimmed:?}"
            );
        }
        let slot: usize = trimmed[..digit_len].parse().with_context(|| {
            format!(
                "batch line {line_no}: invalid slot number {:?}",
                &trimmed[..digit_len]
            )
        })?;
        if slot == 0 {
            bail!("batch line {line_no}: slot numbers start at 1, got 0");
        }
        let rest = &trimmed[digit_len..];
        let choice = if let Some(option) = line[digit_len..].strip_prefix('=') {
            if option.trim().is_empty() {
                bail!("batch line {line_no}: missing option name after `{slot}=`");
            }
            BatchChoice::ExactOption(option.to_string())
        } else if rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic() {
            BatchChoice::Letter(rest.as_bytes()[0].to_ascii_lowercase() as char)
        } else if rest.starts_with(char::is_whitespace) {
            let after_ws = rest.trim_start();
            if after_ws == "other" {
                bail!("batch line {line_no}: `<slot> other <text>` must say what the answer is");
            } else if let Some(text_raw) = after_ws
                .strip_prefix("other")
                .filter(|tail| tail.starts_with(char::is_whitespace))
            {
                let text = text_raw.trim();
                if text.is_empty() {
                    bail!(
                        "batch line {line_no}: `<slot> other <text>` must say what the answer is"
                    );
                }
                BatchChoice::Other(text.to_string())
            } else {
                bail!(
                    "batch line {line_no}: expected `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>`, got {trimmed:?}"
                );
            }
        } else {
            bail!(
                "batch line {line_no}: expected `<slot><letter>`, `<slot>=<option>`, or `<slot> other <text>`, got {trimmed:?}"
            );
        };
        if let Some(prev_line) = seen_slots.insert(slot, line_no) {
            bail!(
                "batch line {line_no}: duplicate entry for slot {slot} (already given on line {prev_line})"
            );
        }
        entries.push(BatchEntry {
            line_no,
            slot,
            choice,
        });
    }
    if entries.is_empty() {
        bail!("batch input contains no answers");
    }
    Ok(entries)
}

/// A positional shortcut is ambiguous only when its letter also names a
/// different option. Both renderers and the batch resolver use this test.
fn ballot_letter<'a>(idx: usize, offered: impl ExactSizeIterator<Item = &'a str>) -> Option<char> {
    if offered.len() > 26 || idx >= offered.len() {
        return None;
    }
    let letter = b'a' + idx as u8;
    let collides = offered
        .enumerate()
        .any(|(other, name)| other != idx && name.as_bytes().eq_ignore_ascii_case(&[letter]));
    (!collides).then_some(letter as char)
}

fn resolve_letter_option(slot: usize, letter: char, offered: &[String]) -> Result<String> {
    let idx = (letter as u8 - b'a') as usize;
    if ballot_letter(idx, offered.iter().map(String::as_str)).is_some() {
        return Ok(offered[idx].clone());
    }
    if offered.len() > 26 {
        bail!(
            "slot {slot}: letter shorthand `{slot}{letter}` is unavailable for questions with more than 26 options ({}); use `{slot}=<option>` instead",
            offered.len()
        );
    }
    if idx >= offered.len() {
        bail!("slot {slot}: letter `{letter}` is out of range; use `{slot}=<option>` instead");
    }
    bail!("slot {slot}: shorthand `{slot}{letter}` is ambiguous because another option is named `{letter}` ignoring case; use `{slot}=<option>` instead")
}

/// Answer one or more slots of a handle-grouped ballot.
///
/// Validated as a whole before any write, applied in ascending slot order, and
/// safe to re-run: already-settled slots carrying the exact same choice are
/// skipped cleanly, while any conflict or invalid line refuses with zero writes.
fn batch_answer(ctx: &Ctx, handle: &str, batch_file: &str, body_file: Option<&str>) -> Result<i32> {
    let batch_text = read_body_verbatim(batch_file)?;
    let body = match body_file {
        Some(path) => read_body_verbatim(path)?,
        None => String::new(),
    };
    let mut entries = parse_batch_entries(&batch_text)?;
    entries.sort_by_key(|entry| entry.slot);

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let events = read_events(&dir)?;
    let slots = ballot_slots(&events, handle);
    if slots.is_empty() {
        bail!("no questions recorded under handle {handle:?}");
    }

    let amendments_by_file = Amendments::collect_by_file(&events);
    let unamended = Amendments::default();
    let mut targets: HashMap<String, (PathBuf, String, Vec<String>)> = HashMap::new();

    enum PlannedAction {
        AlreadySettled {
            slot: usize,
            question_id: String,
            choice: ResolvedChoice,
        },
        Apply {
            slot: usize,
            filename: String,
            path: PathBuf,
            topic: String,
            question_id: String,
            placement: Option<String>,
            offered: Vec<String>,
            choice: ResolvedChoice,
        },
    }

    let mut plan = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(slot_info) = slots.get(entry.slot - 1) else {
            bail!(
                "batch line {}: slot {} does not exist on handle {handle:?} (valid slots: 1..={})",
                entry.line_no,
                entry.slot,
                slots.len()
            );
        };
        if !targets.contains_key(&slot_info.file) {
            let (_hot, path, topic) = open_discussion_for_answer(ctx, &slot_info.file)?;
            let artifact = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            let (_, unrecorded_answers) =
                unrecorded_question_blocks(&artifact, &events, &slot_info.file);
            targets.insert(slot_info.file.clone(), (path, topic, unrecorded_answers));
        }
        let (path, topic, unrecorded_answers) = &targets[&slot_info.file];
        if unrecorded_answers
            .iter()
            .any(|id| id == &slot_info.question)
        {
            bail!(
                "slot {} ({}) has a visible answer block with no typed event; repair the journal before settling it again",
                entry.slot,
                slot_info.question
            );
        }

        let choice = match entry.choice {
            BatchChoice::Letter(ch) => {
                ResolvedChoice::Offered(resolve_letter_option(entry.slot, ch, &slot_info.options)?)
            }
            BatchChoice::ExactOption(opt) => {
                if !slot_info.options.iter().any(|value| value == &opt) {
                    bail!(
                        "slot {} ({}): {opt:?} is not one of the options offered ({}); use `{} other <answer>` to answer outside them",
                        entry.slot,
                        slot_info.question,
                        slot_info.options.join(", "),
                        entry.slot
                    );
                }
                ResolvedChoice::Offered(opt)
            }
            BatchChoice::Other(text) => ResolvedChoice::OffMenu(text),
        };

        let amendments = amendments_by_file
            .get(&slot_info.file)
            .unwrap_or(&unamended);
        if let Some((existing_option, existing_off_menu, _ts)) =
            amendments.standing_answer(&slot_info.question)
        {
            let matches = match &choice {
                ResolvedChoice::Offered(opt) => !existing_off_menu && existing_option == *opt,
                ResolvedChoice::OffMenu(text) => existing_off_menu && existing_option == *text,
            };
            if matches {
                plan.push(PlannedAction::AlreadySettled {
                    slot: entry.slot,
                    question_id: slot_info.question.clone(),
                    choice,
                });
            } else {
                let existing_display = if existing_off_menu {
                    format!("(other) {existing_option}")
                } else {
                    existing_option
                };
                bail!(
                    "slot {} ({}) is already answered with {existing_display}; cannot change it to {} (retract the existing answer or open a successor question)",
                    entry.slot,
                    slot_info.question,
                    choice.display_summary()
                );
            }
        } else {
            plan.push(PlannedAction::Apply {
                slot: entry.slot,
                filename: slot_info.file.clone(),
                path: path.clone(),
                topic: topic.clone(),
                question_id: slot_info.question.clone(),
                placement: slot_info.placement.clone(),
                offered: slot_info.options.clone(),
                choice,
            });
        }
    }

    enum BatchOutcome {
        AlreadySettled {
            slot: usize,
            question_id: String,
            choice: ResolvedChoice,
        },
        Applied {
            slot: usize,
            filename: String,
            path: PathBuf,
            question_id: String,
            choice: ResolvedChoice,
            unargued: Vec<String>,
            departed: Vec<Suggestion>,
            now: DateTime<Utc>,
        },
    }

    let mut post_events = events;
    let mut landed: Vec<usize> = Vec::new();
    let mut outcomes: Vec<BatchOutcome> = Vec::with_capacity(plan.len());
    let (harness, _) = identity(ctx);
    let attr = attribution(ctx, harness.as_deref());

    let landed_context = |slot: usize, landed: &[usize]| -> String {
        let done: Vec<String> = landed.iter().map(ToString::to_string).collect();
        format!(
            "batch stopped at slot {slot} after landing slot(s) {}; re-run the same batch to apply remaining slots",
            done.join(", ")
        )
    };

    for action in plan {
        match action {
            PlannedAction::AlreadySettled {
                slot,
                question_id,
                choice,
            } => {
                outcomes.push(BatchOutcome::AlreadySettled {
                    slot,
                    question_id,
                    choice,
                });
            }
            PlannedAction::Apply {
                slot,
                filename,
                path,
                topic,
                question_id,
                placement,
                offered,
                choice,
            } => {
                let unargued = unargued_closing_branches(
                    &post_events,
                    &filename,
                    &question_id,
                    placement.as_deref(),
                    &offered,
                );
                let suggestions = suggestions_from(&post_events, &filename, &question_id);
                let chosen_option = match &choice {
                    ResolvedChoice::Offered(option) => Some(option.as_str()),
                    ResolvedChoice::OffMenu(_) => None,
                };
                let departed: Vec<Suggestion> = suggestions
                    .into_iter()
                    .filter(|suggestion| chosen_option != Some(suggestion.option.as_str()))
                    .collect();

                let now = Utc::now();
                let ts = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
                let who = heading_stamp(attr.clone(), &ts);
                let heading = match &choice {
                    ResolvedChoice::Offered(option) => {
                        format!("### Answer {question_id} = {option} ({who})")
                    }
                    ResolvedChoice::OffMenu(text) => {
                        format!("### Answer {question_id} = (none offered) {text} ({who})")
                    }
                };
                if let Err(err) = append_block(&path, &heading, &body) {
                    return if landed.is_empty() {
                        Err(err)
                    } else {
                        Err(err.context(landed_context(slot, &landed)))
                    };
                }

                let mut event = JournalEvent::base(ctx, now, &topic, "answer");
                event.file = Some(filename.clone());
                event.question_id = Some(question_id.clone());
                event.digest = Some(crate::journal_exchange::body_digest(&block_bytes(
                    &heading, &body,
                )));
                match &choice {
                    ResolvedChoice::Offered(option) => event.option = Some(option.clone()),
                    ResolvedChoice::OffMenu(text) => {
                        event.option = Some(text.clone());
                        event.off_menu = Some(true);
                    }
                }
                if let Err(err) = append_event(ctx, &dir, &event) {
                    return if landed.is_empty() {
                        Err(err)
                    } else {
                        Err(err.context(landed_context(slot, &landed)))
                    };
                }
                post_events.push(event);
                landed.push(slot);
                outcomes.push(BatchOutcome::Applied {
                    slot,
                    filename,
                    path,
                    question_id,
                    choice,
                    unargued,
                    departed,
                    now,
                });
            }
        }
    }
    drop(_transition);

    for outcome in outcomes {
        match outcome {
            BatchOutcome::AlreadySettled {
                slot,
                question_id,
                choice,
            } => {
                println!(
                    "slot {slot} ({question_id}): already settled with {}",
                    choice.display_summary()
                );
            }
            BatchOutcome::Applied {
                slot,
                filename,
                path,
                question_id,
                choice,
                unargued,
                departed,
                now,
            } => {
                println!(
                    "slot {slot} ({question_id}): answered with {} ({})",
                    choice.display_summary(),
                    path.display()
                );
                print_answer_advisories(&question_id, choice.display_text(), &unargued, &departed);
                match released_wait_lines(ctx, &dir, &post_events, &filename, &question_id, now) {
                    Ok(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                    }
                    Err(error) => {
                        eprintln!("warning: could not report released waits: {error:#}");
                    }
                }
            }
        }
    }
    Ok(0)
}

/// Record a suggestion without settling the question.
///
/// A suggestion is input to a decision, not the decision: it never closes a
/// question and never counts toward the stance tally. The event carries the
/// suggesting identity and the reason, and every question view shows it
/// beside the options, so a decider does not have to read every branch to
/// find the standing advice.
fn suggest(
    ctx: &Ctx,
    filename: &str,
    question_id: &str,
    option: &str,
    body_file: &str,
) -> Result<i32> {
    open_discussion_for_answer(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_discussion_for_answer(ctx, filename)?;
    let events = read_events(&dir)?;
    let Some(posed) = events.iter().find(|event| {
        event.known()
            && event.event == "question"
            && event.file.as_deref() == Some(filename)
            && event.question_id.as_deref() == Some(question_id)
    }) else {
        bail!("no question {question_id} on {filename}");
    };
    let offered = posed.options.clone().unwrap_or_default();
    if !offered.iter().any(|value| value == option) {
        bail!(
            "{option:?} is not one of the options {question_id} offered ({}); a \
             suggestion must name one of them",
            offered.join(", ")
        );
    }
    let amendments = Amendments::collect(&events, filename);
    if amendments.answer_stands(question_id) {
        bail!(
            "{question_id} is already answered; a suggestion is input to a decision, \
             not a way to reopen one"
        );
    }
    let now = Utc::now();
    let mut event = JournalEvent::base(ctx, now, &topic, "suggestion");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id.to_string());
    event.option = Some(option.to_string());
    event.note = Some(body.trim().to_string()).filter(|reason| !reason.is_empty());
    append_event(ctx, &dir, &event)?;
    println!("{}", path.display());
    Ok(0)
}

/// The facility that records who was asked an open question.
const QUESTION_DELIVERY_CAPABILITY: &str = "question-delivery";

/// The topic a capability marker is filed under. A marker dates the journal
/// rather than any one subject in it, so the topic slot carries the only
/// honest thing available: the kind of fact being marked.
const CAPABILITY_TOPIC: &str = "capability";

/// A facility the journal has begun recording, and where that began.
///
/// Derived state needs the boundary as much as the fact. An entry recorded
/// before the marker predates the facility, so a view reporting on that
/// facility has nothing to say about the entry; an entry recorded after it is
/// described by the facility's silence as much as by what it carries. Without
/// the boundary those two are the same absence.
#[derive(Serialize)]
struct Capability {
    /// The marker's position in the append-only log, which is the boundary
    /// itself. Position rather than timestamp: stamps are second-granular and
    /// a marker is routinely appended in the same second as the entries around
    /// it, which would collapse the two sides exactly where the distinction is
    /// the whole point.
    #[serde(skip)]
    position: usize,
    since: String,
    /// The anchor head the facility began at, when the project had one to
    /// read.
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

/// Where a named capability starts, if this journal has recorded it starting.
///
/// One reader serves every marker. A facility added later declares its own
/// name and reads it here; nothing about markers changes to accommodate it.
fn capability(events: &[JournalEvent], name: &str) -> Option<Capability> {
    events.iter().enumerate().find_map(|(position, event)| {
        (event.event == "capability" && event.name.as_deref() == Some(name) && event.known()).then(
            || Capability {
                position,
                since: event.ts.clone(),
                revision: event.revision.clone(),
            },
        )
    })
}

/// Record that this journal has begun writing a named kind of fact, once.
///
/// The marker separates entries the facility can describe from entries that
/// predate it, so it is appended before the first write that needs it and
/// never again for that name. Every command that can record the facility
/// marks it, not only the one that populates it: a question this build poses
/// can say whether anybody was asked, and would otherwise be indistinguishable
/// from one written before the facility existed.
///
/// It carries the timestamp of the write that needed it, so that the two share
/// a stamp and the marker's earlier place in the file settles the order. A
/// later stamp would sort the marker after the very entry it must precede.
fn ensure_capability(
    ctx: &Ctx,
    dir: &Path,
    now: DateTime<Utc>,
    anchor: Option<&Path>,
    events: &[JournalEvent],
    name: &str,
) -> Result<()> {
    if capability(events, name).is_some() {
        return Ok(());
    }
    let mut event = JournalEvent::base(ctx, now, CAPABILITY_TOPIC, "capability");
    event.name = Some(name.to_string());
    event.revision = match anchor {
        Some(anchor) => gitio::head_if_present(anchor)?,
        None => None,
    };
    append_event(ctx, dir, &event)
}

/// What is known about whether anybody was asked a question.
///
/// Distinct from whether it is answered, because the work each implies is
/// different: an unasked question needs a prompt, a delivered one needs
/// patience.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeliveryState {
    /// Posed before the journal recorded deliveries at all, so its silence is
    /// a missing record rather than a missing delivery.
    Unknown,
    /// Recorded under the facility and never delivered: prompting work remains.
    Unasked,
    /// Somebody was asked, and nothing here claims they read it.
    Delivered,
    /// Settled, whatever was asked on the way.
    Answered,
}

impl DeliveryState {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Unasked => "unasked",
            Self::Delivered => "delivered",
            Self::Answered => "answered",
        }
    }
}

/// One recorded delivery of one question.
///
/// Deliveries accumulate rather than replace: a question asked twice with no
/// answer is a different fact from one asked once, and erasing the earlier
/// attempt would hide the more urgent of the two.
#[derive(Clone, Serialize)]
pub(crate) struct QuestionDelivery {
    to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_link: Option<String>,
    ts: String,
}

/// Every recorded delivery of one question, oldest first.
fn question_deliveries(
    events: &[JournalEvent],
    file: &str,
    question: &str,
) -> Vec<QuestionDelivery> {
    events
        .iter()
        .filter(|event| {
            event.event == "question-delivered"
                && event.file.as_deref() == Some(file)
                && event.question_id.as_deref() == Some(question)
                && event.known()
        })
        .map(|event| QuestionDelivery {
            to: event.delivered_to.clone().unwrap_or_default(),
            handle: event.handle.clone(),
            actor: event.actor.clone(),
            harness: event.harness().map(str::to_string),
            session: event.session().map(str::to_string),
            session_link: event.session_link.clone(),
            ts: event.ts.clone(),
        })
        .collect()
}

/// The state one question's delivery record puts it in.
///
/// An answer wins over any delivery: what was asked on the way stays listed,
/// but the question is no longer waiting on anybody.
fn delivery_state(
    marker: Option<&Capability>,
    posed_at: usize,
    deliveries: usize,
    answered: bool,
) -> DeliveryState {
    if answered {
        return DeliveryState::Answered;
    }
    if deliveries > 0 {
        return DeliveryState::Delivered;
    }
    match marker {
        Some(marker) if posed_at > marker.position => DeliveryState::Unasked,
        _ => DeliveryState::Unknown,
    }
}

/// Record that a caller delivered an open question to somebody.
///
/// Arc keeps the fact and nothing else: it sends no prompt, holds no messaging
/// credentials, and infers no delivery from prose. The record is append-only,
/// so a repeat attempt is another row and the earlier one still stands.
fn delivered(
    ctx: &Ctx,
    filename: &str,
    question_id: &str,
    to: &str,
    handle: Option<&str>,
) -> Result<i32> {
    let to = to.trim();
    if !valid_audience(to) {
        bail!("{to:?} is not a recipient; expected person, anyone, or delegate:<name>");
    }
    let handle = handle.map(str::trim).filter(|handle| !handle.is_empty());
    let resolution = resolve(&ctx.cwd)?;
    let anchor = resolution.anchor.clone();
    let _transition = lock_journal_transition(&resolution.directory)?;
    let (dir, _path, topic) = open_discussion_for_answer(ctx, filename)?;
    let events = read_events(&dir)?;

    let Some(posed) = events.iter().find(|event| {
        event.known()
            && event.event == "question"
            && event.file.as_deref() == Some(filename)
            && event.question_id.as_deref() == Some(question_id)
    }) else {
        bail!("no question {question_id} on {filename}");
    };
    if Amendments::collect(&events, filename).answer_stands(question_id) {
        bail!("{question_id} is already answered; there is nothing left to ask for");
    }
    // A question waiting on one named delegate is not asked by prompting
    // anybody else. Recording that as a delivery would report prompting work
    // done against an audience that cannot settle the question, which is the
    // false "delivered" this record exists to prevent. Who may answer is
    // changed by correcting or superseding the question, not by delivering it
    // elsewhere.
    if let Some(delegate) = posed
        .settle_by
        .as_deref()
        .filter(|value| value.starts_with("delegate:"))
    {
        if to != delegate {
            bail!(
                "{question_id} may be settled only by {delegate}, so delivery to {to} \
                 would record prompting that cannot settle it; correct or supersede \
                 the question to change who may answer"
            );
        }
    }

    let now = Utc::now();
    ensure_capability(
        ctx,
        &dir,
        now,
        anchor.as_deref(),
        &events,
        QUESTION_DELIVERY_CAPABILITY,
    )?;

    let mut event = JournalEvent::base(ctx, now, &topic, "question-delivered");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id.to_string());
    event.delivered_to = Some(to.to_string());
    event.handle = handle.map(str::to_string);
    append_event(ctx, &dir, &event)?;

    let recorded = question_deliveries(&events, filename, question_id).len() + 1;
    println!("delivered {question_id} to {to} ({recorded} recorded)");
    Ok(0)
}

/// Shared preflight for amending an artifact's record.
///
/// Unlike an append, an amendment stays open for as long as the record is
/// read: a consumed artifact is closed to new work, but a wrong entry inside
/// it stays wrong. The cold archive is searched after the hot journal, because
/// consumption is what makes an artifact archivable and its events remain in
/// the hot journal whichever directory holds the body.
fn open_artifact_for_amendment(ctx: &Ctx, filename: &str) -> Result<(PathBuf, PathBuf, String)> {
    let (topic, _kind) = check_artifact_name(ctx, filename)?;
    let hot = resolve_dir(&ctx.cwd)?;
    ensure_storage_settled(&hot, &read_events(&hot)?, filename)?;
    let Some(path) = artifact_body_path(&hot, filename) else {
        return Err(missing_write_target(&hot, filename));
    };
    Ok((hot, path, topic))
}

/// One line of replacement text. Every correctable field is a single-line
/// scalar, and a newline in one would let the value impersonate the next block
/// heading at exactly the point a reader resumes.
fn amendment_value(value: &str) -> Result<&str> {
    if value.contains(['\n', '\r']) {
        bail!("--value must be a single line; put the reasoning in --note");
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("--value must say what the field should have said");
    }
    Ok(trimmed)
}

/// A corrected branch still has to name a branch the question offered, which
/// is what the position had to satisfy when it was filed. An answer is exempt:
/// settling a question outside its menu is allowed, so a corrected answer may
/// carry words the menu never did.
fn check_branch_correction(
    events: &[JournalEvent],
    filename: &str,
    target: &AmendTarget,
    value: &str,
) -> Result<()> {
    let AmendTarget::Position(id) = target else {
        return Ok(());
    };
    let question = position_events(events, filename)
        .into_iter()
        .find(|event| event.position_id.as_deref() == Some(id.as_str()))
        .and_then(|event| event.question_id.clone());
    let Some(question) = question else {
        bail!("{id} argues under no question, so it has no branch to correct");
    };
    let offered = events
        .iter()
        .find(|event| {
            event.known()
                && event.event == "question"
                && event.file.as_deref() == Some(filename)
                && event.question_id.as_deref() == Some(question.as_str())
        })
        .and_then(|event| event.options.clone())
        .unwrap_or_default();
    if !offered.iter().any(|option| option == value) {
        bail!(
            "{value:?} is not one of the options {question} offered ({})",
            offered.join(", ")
        );
    }
    Ok(())
}

/// Replace one field of one recorded entry.
///
/// The entry is never rewritten. A `### Correction` block records what the
/// field should have said, the typed event carries the same fact, and every
/// derived view resolves the field through the latest correction of it — so
/// the artifact still reads as the argument that happened, and the views still
/// read as what is true.
fn correct(
    ctx: &Ctx,
    filename: &str,
    target: &str,
    field: &str,
    value: &str,
    note: Option<&str>,
) -> Result<i32> {
    let Some(parsed) = AmendTarget::parse(target) else {
        bail!(
            "{target:?} is not an entry to correct: pass `artifact`, a position ID, an evidence ID, \
             a question ID, or `answer:<question id>`"
        );
    };
    if !parsed.correctable_fields().contains(&field) {
        bail!(
            "{target} has no {field} to correct; it carries {}",
            parsed.correctable_fields().join(", ")
        );
    }
    let value = amendment_value(value)?;
    if field == "stance" && PositionStance::parse(value).is_none() {
        bail!("--field stance takes for, against, or amend, not {value:?}");
    }
    // A corrected identity is recorded as fresh as any other write's.
    let defect = match field {
        "actor" => crate::coordinate::actor_defect(value),
        _ => None,
    };
    if let Some(defect) = defect {
        bail!(
            "--field {field} {value:?}: {}; name the value the entry should carry",
            defect.reason()
        );
    }
    if field == "planners" {
        if check_artifact_name(ctx, filename)?.1 != "plan" {
            bail!("planner corrections apply only to plans");
        }
        if note.is_none_or(|note| note.trim().is_empty()) {
            bail!("planner corrections require --note <reason>");
        }
        let planners = planners_from_correction(value)?;
        ensure_fresh_planners(&planners, ctx.session.as_deref(), "omit the field")?;
    }
    let note = note.map(str::trim).filter(|note| !note.is_empty());

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_artifact_for_amendment(ctx, filename)?;
    let events = read_events(&dir)?;
    let body = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    if !amend_target_exists(&events, filename, &parsed, Some(&body)) {
        bail!("no {target} on {filename}");
    }
    if field == "model" {
        let session = parsed
            .record(&events, filename)
            .and_then(|event| event.session());
        if let Some(defect) = crate::coordinate::model_defect(value, session)
            .or_else(|| crate::coordinate::model_defect(value, ctx.session.as_deref()))
        {
            bail!(
                "--field model {value:?}: {}; name the value the entry should carry",
                defect.reason()
            );
        }
    }
    if field == "option" {
        check_branch_correction(&events, filename, &parsed, value)?;
    }
    let settlement = settlement_of(&events, filename, &parsed);

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let (harness, _) = identity(ctx);
    let amendment_id = format!("cor-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let heading = format!(
        "### Correction {amendment_id} ({})",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts)
    );
    let mut block = format!("Target: {target}\nField: {field}\nValue: {value}\n");
    if let Some(note) = note {
        block.push_str(&format!("\n{note}\n"));
    }
    append_block(&path, &heading, &block)?;

    let mut event = JournalEvent::base(ctx, now, &topic, "correction");
    event.file = Some(filename.to_string());
    event.amendment_id = Some(amendment_id);
    event.target = Some(target.to_string());
    event.settlement = settlement;
    event.field = Some(field.to_string());
    event.value = Some(value.to_string());
    event.note = note.map(str::to_string);
    append_event(ctx, &dir, &event)?;
    println!("{}", path.display());
    Ok(0)
}

/// The settlement an amendment of an answer is made against: the question's
/// latest answer. Every other target has none.
fn settlement_of(events: &[JournalEvent], filename: &str, target: &AmendTarget) -> Option<String> {
    let AmendTarget::Answer(question) = target else {
        return None;
    };
    Amendments::collect(events, filename)
        .settlement_id(question)
        .map(str::to_string)
}

/// Withdraw a recorded entry while leaving it visible.
///
/// A retracted position leaves the stance tally and the branches argued under
/// a question, and a retracted answer reopens the question it settled. The
/// block stays where it was filed, because an argument withdrawn and an
/// argument never made are different records and only one of them shows that
/// somebody changed their mind.
fn retract(ctx: &Ctx, filename: &str, target: &str, body_file: &str) -> Result<i32> {
    let Some(parsed) = AmendTarget::parse(target).filter(AmendTarget::retractable) else {
        bail!(
            "{target:?} is not an entry to retract: pass a position ID, an evidence ID, or \
             `answer:<question id>`"
        );
    };
    // Target and artifact preflight precede any wait on the body source.
    open_artifact_for_amendment(ctx, filename)?;
    let body = read_body_verbatim(body_file)?;
    if body.trim().is_empty() {
        bail!("a retraction must say why the entry no longer holds");
    }

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let (dir, path, topic) = open_artifact_for_amendment(ctx, filename)?;
    let events = read_events(&dir)?;
    let artifact = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    if !amend_target_exists(&events, filename, &parsed, Some(&artifact)) {
        bail!("no {target} on {filename}");
    }
    let amendments = Amendments::collect(&events, filename);
    let already = match &parsed {
        AmendTarget::Answer(question) => !amendments.answer_stands(question),
        _ => amendments.is_retracted(target),
    };
    if already {
        bail!("{target} is already retracted");
    }
    let settlement = settlement_of(&events, filename, &parsed);

    let now = Utc::now();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let (harness, _) = identity(ctx);
    let amendment_id = format!("ret-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    let heading = format!(
        "### Retraction {amendment_id} ({})",
        heading_stamp(attribution(ctx, harness.as_deref()), &ts)
    );
    let text = format!("Target: {target}\n\n{body}");

    let mut event = JournalEvent::base(ctx, now, &topic, "retraction");
    event.file = Some(filename.to_string());
    event.amendment_id = Some(amendment_id);
    event.target = Some(target.to_string());
    event.settlement = settlement;
    event.note = Some(body.trim().to_string());
    if events
        .iter()
        .any(|e| e.file == event.file && e.evidence_id == event.target && e.typed_evidence())
    {
        if !relations::attributable(&event) {
            bail!("withdrawing typed evidence requires a declared actor or harness and session");
        }
        let mut history = read_events_strict_in(&dir)?.context("missing evidence history")?;
        check_evidence_keys(&history)?;
        let basis = crate::journal_exchange::body_digest(&artifact);
        let block = block_bytes(&heading, &text);
        event.digest = Some(crate::journal_exchange::body_digest(&block));
        event.storage_at_write = Some(
            if path.parent() == Some(dir.as_path()) {
                "hot"
            } else {
                "archived"
            }
            .into(),
        );
        let contents = artifact + &block;
        history.push(event.clone());
        check_evidence_blocks(&contents, &history, filename)?;
        commit_body_and_event(ctx, &dir, filename, Some(basis), contents, &event, &[])?;
    } else {
        append_block(&path, &heading, &text)?;
        append_event(ctx, &dir, &event)?;
    }
    println!("{}", path.display());
    Ok(0)
}

#[derive(Clone, Serialize)]
pub(crate) struct OpenQuestion {
    pub(crate) file: String,
    pub(crate) topic: String,
    pub(crate) question: String,
    pub(crate) placement: String,
    /// Who may settle it: `person` when absent (the classic default),
    /// `anyone`, or `delegate:<name>`. An agent reading this view knows
    /// whether it may answer or must prompt; a delegate knows the question
    /// is waiting on it specifically.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settle_by: Option<String>,
    /// The prose the question was posed with, so a prompt can show what is
    /// being asked without the caller opening the artifact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) heading: Option<String>,
    /// Who ran the command that posed it, when somebody declared an actor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    /// The subject it was posed for, when the invocation represented one. A
    /// delegate reading this queue tells a question a lead posed for it from
    /// one the lead posed as itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
    pub(crate) asked_at: String,
    /// Whether anybody was asked, which is a different fact from whether the
    /// question is answered: an unasked question needs a prompt, a delivered
    /// one needs patience, and a queue that cannot tell them apart reports
    /// both as work.
    pub(crate) delivery: DeliveryState,
    /// Every recorded delivery, oldest first. A repeat attempt is another row
    /// rather than a replacement: a question asked twice and still unanswered
    /// is more urgent than one asked once, and erasing the earlier attempt
    /// would hide exactly that.
    pub(crate) deliveries: Vec<QuestionDelivery>,
    /// The options to offer, each with how many positions argued that branch.
    /// A branch nobody argued is visible before the question is answered,
    /// which is the point of arguing them first.
    pub(crate) options: Vec<QuestionOption>,
}

#[derive(Clone, Serialize)]
pub(crate) struct QuestionOption {
    option: String,
    positions: usize,
}

/// One standing suggestion on an open question.
#[derive(Clone)]
pub(crate) struct Suggestion {
    /// The option suggested.
    pub(crate) option: String,
    /// The suggesting identity: `model via harness` when a model was
    /// declared, the actor when one was, and the harness otherwise.
    pub(crate) by: String,
    /// Who ran the command, when somebody declared an actor.
    pub(crate) actor: Option<String>,
    /// The subject the suggestion was recorded for, when the invocation
    /// represented one.
    pub(crate) on_behalf_of: Option<String>,
    /// The model that suggested it, when one was declared.
    pub(crate) model: Option<String>,
    /// The originating session used to validate the recorded model.
    session: Option<String>,
    pub(crate) at: String,
    /// The reason, recorded verbatim. Absent when the caller supplied none.
    pub(crate) note: Option<String>,
}

impl Serialize for Suggestion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("option", &self.option)?;
        map.serialize_entry("by", &self.by)?;
        map.serialize_entry("at", &self.at)?;
        for (key, value) in [
            ("actor", &self.actor),
            ("on_behalf_of", &self.on_behalf_of),
            ("model", &self.model),
            ("note", &self.note),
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

/// The suggestions standing on one question, oldest first. A suggestion is
/// input to a decision: it settles nothing and counts toward no branch, so
/// only the views built for the decider carry it.
fn suggestions_from(events: &[JournalEvent], file: &str, question: &str) -> Vec<Suggestion> {
    events
        .iter()
        .filter(|event| {
            event.known()
                && event.event == "suggestion"
                && event.file.as_deref() == Some(file)
                && event.question_id.as_deref() == Some(question)
        })
        .filter_map(|event| {
            Some(Suggestion {
                option: event.option.clone()?,
                by: suggestion_identity(event),
                actor: event.actor.clone(),
                on_behalf_of: event.on_behalf_of.clone(),
                model: event.model.clone(),
                session: event.session().map(str::to_string),
                at: event.ts.clone(),
                note: event.note.clone(),
            })
        })
        .collect()
}

fn suggestion_identity(event: &JournalEvent) -> String {
    crate::coordinate::display_model(
        event.harness(),
        event.model.as_deref(),
        event.session(),
        crate::coordinate::ModelStyle::Via,
    )
}

#[derive(Serialize)]
struct OpenQuestions {
    schema: &'static str,
    dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    /// Where this journal began recording deliveries. A reader cannot
    /// interpret `delivery: unknown` without it: the state means the question
    /// predates the record, and only the boundary says which questions those
    /// are. Absent until the first delivery is recorded, when every question
    /// predates it.
    #[serde(skip_serializing_if = "Option::is_none")]
    question_delivery: Option<Capability>,
    questions: Vec<QuestionView>,
}

/// Settled answer carried on an answered slot in a handle-grouped ballot.
#[derive(Serialize)]
struct QuestionAnswer {
    option: String,
    off_menu: bool,
    settled_at: String,
}

#[derive(Serialize)]
struct SuggestionCount {
    option: String,
    count: usize,
}

/// Consensus or split across standing suggestions on one question.
#[derive(Serialize)]
struct SuggestionSummary {
    kind: &'static str,
    total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    option: Option<String>,
    counts: Vec<SuggestionCount>,
}

fn summarize_suggestions(
    suggestions: &[Suggestion],
    offered: &[QuestionOption],
) -> Option<SuggestionSummary> {
    if suggestions.is_empty() {
        return None;
    }
    let mut tally: HashMap<&str, usize> = HashMap::new();
    for suggestion in suggestions {
        *tally.entry(suggestion.option.as_str()).or_default() += 1;
    }
    let mut counts: Vec<SuggestionCount> = Vec::new();
    for option in offered {
        if let Some(count) = tally.remove(option.option.as_str()) {
            counts.push(SuggestionCount {
                option: option.option.clone(),
                count,
            });
        }
    }
    for suggestion in suggestions {
        if let Some(count) = tally.remove(suggestion.option.as_str()) {
            counts.push(SuggestionCount {
                option: suggestion.option.clone(),
                count,
            });
        }
    }
    let (kind, option) = if counts.len() == 1 {
        ("consensus", Some(counts[0].option.clone()))
    } else {
        ("split", None)
    };
    Some(SuggestionSummary {
        kind,
        total: suggestions.len(),
        option,
        counts,
    })
}

struct BallotSlot {
    slot: usize,
    file: String,
    question: String,
    placement: Option<String>,
    options: Vec<String>,
}

/// Every question in this journal with at least one `question-delivered` event
/// carrying exact `handle`, assigned immutable 1-based slots in order of each
/// question's first delivery under `handle`.
fn ballot_slots(events: &[JournalEvent], handle: &str) -> Vec<BallotSlot> {
    let posed: HashMap<(&str, &str), &JournalEvent> = events
        .iter()
        .filter(|event| event.known() && event.event == "question")
        .filter_map(|event| {
            Some((
                (event.file.as_deref()?, event.question_id.as_deref()?),
                event,
            ))
        })
        .collect();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut slots = Vec::new();
    for event in events {
        if !(event.known()
            && event.event == "question-delivered"
            && event.handle.as_deref() == Some(handle))
        {
            continue;
        }
        let (Some(file), Some(question)) = (event.file.as_deref(), event.question_id.as_deref())
        else {
            continue;
        };
        let Some(posed_event) = posed.get(&(file, question)) else {
            continue;
        };
        if !seen.insert((file, question)) {
            continue;
        }
        slots.push(BallotSlot {
            slot: slots.len() + 1,
            file: file.to_string(),
            question: question.to_string(),
            placement: posed_event.placement.clone(),
            options: posed_event.options.clone().unwrap_or_default(),
        });
    }
    slots
}

/// Same-journal progress items and gated milestone waves waiting on one question.
#[derive(Default, Serialize)]
struct QuestionWaitedBy {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    series_items: Vec<SeriesItemWaiter>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    milestone_waves: Vec<MilestoneWaveWaiter>,
}

impl QuestionWaitedBy {
    fn is_empty(&self) -> bool {
        self.series_items.is_empty() && self.milestone_waves.is_empty()
    }
}

/// One standing open progress item whose `waits_on` targets a question.
#[derive(Serialize)]
struct SeriesItemWaiter {
    series: String,
    item: String,
    title: String,
}

/// One gated wave of an open milestone whose `after_question` targets a question.
#[derive(Serialize)]
struct MilestoneWaveWaiter {
    milestone: String,
    wave: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

/// One question as the queue reports it: the question's own shape plus the
/// suggestions standing on it and any same-journal work waiting on it. The
/// shared question projections (inventory, catchup, and the workspace backlog)
/// keep their shape; suggestions and waits belong to the view a decider reads,
/// not to the artifact record.
#[derive(Serialize)]
struct QuestionView {
    #[serde(skip_serializing_if = "Option::is_none")]
    slot: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    #[serde(flatten)]
    question: OpenQuestion,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<QuestionAnswer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<Suggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestion_summary: Option<SuggestionSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waited_by: Option<QuestionWaitedBy>,
}

impl QuestionView {
    fn reply_letter(&self, idx: usize) -> Option<char> {
        if self.status != Some("open") {
            return None;
        }
        ballot_letter(idx, self.question.options.iter().map(|o| o.option.as_str()))
    }
}

fn standing_series_waiter_matches(item: &series::Item, file: &str, question_id: &str) -> bool {
    item.stands()
        && item.state != series::ItemState::Done
        && item
            .waits_on
            .as_ref()
            .is_some_and(|wait| wait.file == file && wait.question == question_id)
}

fn gated_milestone_wave_matches(
    ms: &milestone::Milestone,
    wave: &milestone::Wave,
    file: &str,
    question_id: &str,
) -> bool {
    wave.gated.unwrap_or(!ms.advisory_waves)
        && wave
            .after_question
            .as_ref()
            .is_some_and(|gate| gate.file == file && gate.question == question_id)
}

fn short_artifact_topic(file: &str) -> String {
    parse_artifact_name(file)
        .map(|(_, topic, _)| topic)
        .unwrap_or_else(|| file.to_string())
}

fn item_change_is_integrated(
    item: &series::Item,
    local_ledger: &crate::commands::progress::reader::Ledger,
    registry: &crate::commands::progress::reader::Registry,
    dir: &Path,
) -> bool {
    let Some(change) = item.change.as_deref() else {
        return false;
    };
    let foreign = item
        .project
        .as_deref()
        .filter(|slug| registry.slug_of(dir) != Some(*slug));
    let state = match foreign {
        None => local_ledger.state(change).ok().flatten(),
        Some(slug) => registry
            .get(slug)
            .and_then(|project| project.ledger.state(change).ok().flatten()),
    };
    state.is_some_and(|s| {
        s.closure
            .as_ref()
            .is_some_and(|c| c.outcome == crate::model::Closure::Integrated)
    })
}

/// Build the reverse index from `(discussion_file, question_id)` to every
/// active same-journal standing series item and open gated milestone wave
/// waiting on it, excluding items whose linked change is already integrated.
fn waited_by_index(
    ctx: &Ctx,
    dir: &Path,
    events: &[JournalEvent],
) -> HashMap<(String, String), QuestionWaitedBy> {
    use crate::commands::progress::reader::{Ledger, Registry};

    let mut index: HashMap<(String, String), QuestionWaitedBy> = HashMap::new();
    let local_ledger = Ledger::local(ctx);
    let registry = Registry::lazy();
    for series in series::active_in(events) {
        for item in series.items {
            if !item.stands() || item.state == series::ItemState::Done {
                continue;
            }
            if item.waits_on.is_none() {
                continue;
            }
            if item_change_is_integrated(&item, &local_ledger, &registry, dir) {
                continue;
            }
            if let Some(wait) = item.waits_on {
                index
                    .entry((wait.file, wait.question))
                    .or_default()
                    .series_items
                    .push(SeriesItemWaiter {
                        series: series.file.clone(),
                        item: item.id,
                        title: item.title,
                    });
            }
        }
    }
    for ms in milestone::active_in(events) {
        for wave in ms.waves {
            if !wave.gated.unwrap_or(!ms.advisory_waves) {
                continue;
            }
            if let Some(gate) = wave.after_question {
                index
                    .entry((gate.file, gate.question))
                    .or_default()
                    .milestone_waves
                    .push(MilestoneWaveWaiter {
                        milestone: ms.file.clone(),
                        wave: wave.id,
                        title: wave.title,
                    });
            }
        }
    }
    index
}

fn format_waited_by_line(waited_by: &QuestionWaitedBy) -> String {
    let mut parts =
        Vec::with_capacity(waited_by.series_items.len() + waited_by.milestone_waves.len());
    for waiter in &waited_by.series_items {
        let topic = short_artifact_topic(&waiter.series);
        if waiter.title.is_empty() {
            parts.push(format!("{topic}:{}", waiter.item));
        } else {
            parts.push(format!("{topic}:{} ({})", waiter.item, waiter.title));
        }
    }
    for waiter in &waited_by.milestone_waves {
        let topic = short_artifact_topic(&waiter.milestone);
        match waiter.title.as_deref().filter(|t| !t.is_empty()) {
            Some(title) => parts.push(format!("milestone {topic} wave {} ({title})", waiter.wave)),
            None => parts.push(format!("milestone {topic} wave {}", waiter.wave)),
        }
    }
    parts.join(", ")
}

/// Derive human-readable release lines for every active standing series item
/// and open gated milestone wave in the same journal whose wait named
/// `(filename, question_id)`, evaluated against `post_events`.
fn released_wait_lines(
    ctx: &Ctx,
    dir: &Path,
    post_events: &[JournalEvent],
    filename: &str,
    question_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    use crate::commands::milestone::matrix;
    use crate::commands::progress::reader::{Ledger, PersonQuestions, Reader, Registry};

    let active_series = series::active_in(post_events);
    let matched_series: Vec<(&series::Series, Vec<&series::Item>)> = active_series
        .iter()
        .filter_map(|series| {
            let items: Vec<&series::Item> = series
                .items
                .iter()
                .filter(|item| standing_series_waiter_matches(item, filename, question_id))
                .collect();
            (!items.is_empty()).then_some((series, items))
        })
        .collect();

    let active_milestones = milestone::active_in(post_events);
    let matched_milestones: Vec<(&milestone::Milestone, Vec<usize>)> = active_milestones
        .iter()
        .filter_map(|ms| {
            let wave_indices: Vec<usize> = ms
                .waves
                .iter()
                .enumerate()
                .filter(|(_, wave)| gated_milestone_wave_matches(ms, wave, filename, question_id))
                .map(|(idx, _)| idx)
                .collect();
            (!wave_indices.is_empty()).then_some((ms, wave_indices))
        })
        .collect();

    if matched_series.is_empty() && matched_milestones.is_empty() {
        return Ok(Vec::new());
    }

    let matched_series_files: HashSet<&str> = matched_series
        .iter()
        .map(|(series, _)| series.file.as_str())
        .collect();

    let local_ledger = Ledger::local(ctx);
    let registry = Registry::lazy();
    registry.seed_events(dir, post_events.to_vec());
    let own_slug = registry.slug_of(dir).map(str::to_string);

    let need_milestones = !matched_milestones.is_empty()
        || active_milestones.iter().any(|ms| {
            ms.tracks.iter().any(|track| {
                track.role == milestone::TrackRole::Critical
                    && track
                        .reference
                        .project
                        .as_deref()
                        .is_none_or(|slug| own_slug.as_deref() == Some(slug))
                    && matched_series_files.contains(track.reference.file.as_str())
            })
        });

    let milestone_reports = if need_milestones {
        matrix::build_with_registry(
            dir,
            post_events,
            &local_ledger,
            &registry,
            None,
            false,
            false,
            now,
        )?
    } else {
        Vec::new()
    };

    let questions = PersonQuestions::new(dir, post_events);
    let reader = Reader::new(
        &local_ledger,
        dir,
        own_slug.as_deref(),
        post_events,
        &registry,
        &questions,
        now,
    );

    let mut lines = Vec::new();

    for (series, items) in matched_series {
        let mut rows = reader.rows(series)?;
        for report in &milestone_reports {
            for track in &report.tracks {
                let is_local_match = track.role == milestone::TrackRole::Critical
                    && track.unavailable.is_none()
                    && track
                        .project
                        .as_deref()
                        .is_none_or(|slug| own_slug.as_deref() == Some(slug))
                    && track.file == series.file;
                if !is_local_match {
                    continue;
                }
                for row in &mut rows {
                    if let Some(ms_row) = track.items.iter().find(|r| r.id == row.id) {
                        for blocker in &ms_row.blocked_by {
                            if !row.blocked_by.contains(blocker) {
                                row.blocked_by.push(blocker.clone());
                            }
                        }
                        if !row.blocked_by.is_empty()
                            && matches!(row.readiness, "ready" | "claimed")
                        {
                            row.readiness = "blocked";
                        }
                    }
                }
            }
        }

        let topic = short_artifact_topic(&series.file);
        for item in items {
            let Some(row) = rows.iter().find(|row| row.id == item.id) else {
                continue;
            };
            if row.stage == "integrated" {
                continue;
            }
            let label = if item.title.is_empty() {
                format!("{topic}:{}", item.id)
            } else {
                format!("{topic}:{} ({})", item.id, item.title)
            };
            let status = format_item_post_wait_readiness(row);
            lines.push(format!(
                "{label}: no longer waits on {question_id}; {status}"
            ));
        }
    }

    for (ms, wave_indices) in matched_milestones {
        let Some(report) = milestone_reports.iter().find(|r| r.file == ms.file) else {
            continue;
        };
        let topic = short_artifact_topic(&ms.file);
        for idx in wave_indices {
            let Some(wave) = report.waves.get(idx) else {
                continue;
            };
            let label = match wave.title.as_deref().filter(|t| !t.is_empty()) {
                Some(title) => format!("milestone {topic} wave {} ({title})", wave.id),
                None => format!("milestone {topic} wave {}", wave.id),
            };
            let status = format_milestone_wave_post_wait_readiness(report, idx);
            lines.push(format!(
                "{label}: no longer waits on {question_id}; {status}"
            ));
        }
    }

    Ok(lines)
}

fn format_item_post_wait_readiness(row: &crate::commands::progress::reader::ItemRow) -> String {
    match row.readiness {
        "ready" => "ready".to_string(),
        "blocked" => {
            if row.blocked_by.is_empty() {
                "blocked".to_string()
            } else {
                let blockers: Vec<String> = row
                    .blocked_by
                    .iter()
                    .map(crate::commands::progress::reader::Blocker::display_short)
                    .collect();
                format!("still blocked by {}", blockers.join(", "))
            }
        }
        "claimed" => match &row.claimed {
            Some(claim) => format!("claimed by {}", claim.owner),
            None => "claimed".to_string(),
        },
        "in-flight" => match &row.change {
            Some(change) => format!("in-flight ({change}, {})", row.stage),
            None => format!("in-flight ({})", row.stage),
        },
        "complete" => format!("complete ({})", row.stage),
        other => other.to_string(),
    }
}

fn format_milestone_wave_post_wait_readiness(
    report: &crate::commands::milestone::matrix::MilestoneReport,
    idx: usize,
) -> String {
    let mut blockers = Vec::new();
    for earlier in &report.waves[..idx] {
        let incomplete = earlier
            .critical
            .items
            .saturating_sub(earlier.critical.complete);
        if incomplete > 0 {
            blockers.push(format!(
                "wave {} ({incomplete} incomplete critical)",
                earlier.id
            ));
        }
        if earlier.effective_gated && earlier.question_answered == Some(false) {
            if let Some(gate) = &earlier.after_question {
                blockers.push(format!(
                    "wave {} (waiting on {})",
                    earlier.id, gate.question
                ));
            }
        }
    }
    if idx > 0 {
        for track in &report.tracks {
            if track.role == milestone::TrackRole::Critical {
                if let Some(reason) = &track.unavailable {
                    blockers.push(format!(
                        "critical track {} unavailable ({reason})",
                        track.display_name()
                    ));
                }
            }
        }
    }
    if blockers.is_empty() {
        "ready".to_string()
    } else {
        format!("still blocked by {}", blockers.join(", "))
    }
}

/// Every unanswered question across the journal, or a numbered ballot grouped
/// by delivery `--handle`.
fn questions(
    ctx: &Ctx,
    handle: Option<&str>,
    json: bool,
    html_output: Option<page::QuestionsHtmlOutput<'_>>,
) -> Result<i32> {
    let handle = match handle {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                bail!("--handle must not be empty");
            }
            Some(trimmed)
        }
        None => None,
    };
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let mut waited_by_map = waited_by_index(ctx, &dir, &events);

    let views: Vec<QuestionView> = if let Some(handle) = handle {
        let slots = ballot_slots(&events, handle);
        let mut by_key: HashMap<(String, String), OpenQuestion> =
            questions_from(&dir, &events, true)?
                .into_iter()
                .map(|question| ((question.file.clone(), question.question.clone()), question))
                .collect();
        let amendments_by_file = Amendments::collect_by_file(&events);
        let unamended = Amendments::default();
        slots
            .into_iter()
            .filter_map(|slot_info| {
                let question = by_key.remove(&(slot_info.file, slot_info.question))?;
                let amendments = amendments_by_file.get(&question.file).unwrap_or(&unamended);
                let answer = amendments.standing_answer(&question.question).map(
                    |(option, off_menu, settled_at)| QuestionAnswer {
                        option,
                        off_menu,
                        settled_at,
                    },
                );
                let status = if answer.is_some() { "answered" } else { "open" };
                let suggestions = suggestions_from(&events, &question.file, &question.question);
                let suggestion_summary = summarize_suggestions(&suggestions, &question.options);
                let waited_by = if answer.is_none() {
                    waited_by_map
                        .remove(&(question.file.clone(), question.question.clone()))
                        .filter(|waiters| !waiters.is_empty())
                } else {
                    None
                };
                Some(QuestionView {
                    slot: Some(slot_info.slot),
                    status: Some(status),
                    question,
                    answer,
                    suggestions,
                    suggestion_summary,
                    waited_by,
                })
            })
            .collect()
    } else {
        questions_from(&dir, &events, false)?
            .into_iter()
            .map(|question| {
                let suggestions = suggestions_from(&events, &question.file, &question.question);
                let suggestion_summary = summarize_suggestions(&suggestions, &question.options);
                let waited_by = waited_by_map
                    .remove(&(question.file.clone(), question.question.clone()))
                    .filter(|waiters| !waiters.is_empty());
                QuestionView {
                    slot: None,
                    status: None,
                    question,
                    answer: None,
                    suggestions,
                    suggestion_summary,
                    waited_by,
                }
            })
            .collect()
    };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&OpenQuestions {
                schema: "arc-journal-questions/4",
                dir: dir.display().to_string(),
                handle: handle.map(str::to_string),
                question_delivery: capability(&events, QUESTION_DELIVERY_CAPABILITY),
                questions: views,
            })?
        );
        return Ok(0);
    }

    if let Some(html_output) = html_output {
        return page::render_questions(ctx, &dir, handle, &views, html_output);
    }

    if let Some(handle) = handle {
        if views.is_empty() {
            println!("no questions recorded under handle {handle}");
            return Ok(0);
        }
        let answered_count = views
            .iter()
            .filter(|view| view.status == Some("answered"))
            .count();
        println!(
            "ballot {handle} ({answered_count} of {} answered):",
            views.len()
        );
        let mut has_letters = false;
        for view in &views {
            let slot = view.slot.unwrap_or(0);
            let question = &view.question;
            let status = view.status.unwrap_or("open");
            if status == "answered" {
                println!(
                    "  {slot}. [answered]  {}  {}  {}",
                    question.topic,
                    question.placement,
                    question.heading.as_deref().unwrap_or("")
                );
            } else {
                let settle_by = match &question.settle_by {
                    None => "person".to_string(),
                    Some(value) => value.clone(),
                };
                println!(
                    "  {slot}. [open]  {}  {}  {}  settle by: {}",
                    question.topic,
                    question.placement,
                    question.heading.as_deref().unwrap_or(""),
                    settle_by
                );
            }
            println!("    {} in {}", question.question, question.file);
            for (idx, option) in question.options.iter().enumerate() {
                if let Some(letter) = view.reply_letter(idx) {
                    has_letters = true;
                    println!(
                        "    {letter}) {} ({} argued)",
                        option.option, option.positions
                    );
                } else {
                    println!("    - {} ({} argued)", option.option, option.positions);
                }
            }
            if let Some(ans) = &view.answer {
                if ans.off_menu {
                    println!("    answered: (other) {} ({})", ans.option, ans.settled_at);
                } else {
                    println!("    answered: {} ({})", ans.option, ans.settled_at);
                }
            }
            if let Some(summary) = &view.suggestion_summary {
                match summary.kind {
                    "consensus" => {
                        let opt = summary.option.as_deref().unwrap_or("");
                        println!("    suggestions: consensus on {opt} ({})", summary.total);
                    }
                    _ => {
                        let breakdown: Vec<String> = summary
                            .counts
                            .iter()
                            .map(|count| format!("{} {}", count.option, count.count))
                            .collect();
                        println!("    suggestions: split ({})", breakdown.join(", "));
                    }
                }
            }
            for suggestion in &view.suggestions {
                println!("    suggested: {} by {}", suggestion.option, suggestion.by);
            }
            if let Some(waited_by) = &view.waited_by {
                println!("    waited on by: {}", format_waited_by_line(waited_by));
            }
        }
        if answered_count < views.len() {
            let shortcut = if has_letters {
                "`<slot><letter>` where labeled, "
            } else {
                ""
            };
            println!(
                "answer batch: arc journal answer --handle {handle} --batch -  (lines: {shortcut}`<slot>=<option>` or `<slot> other <text>`)"
            );
        }
        return Ok(0);
    }

    if views.is_empty() {
        println!("no question is awaiting settlement");
        return Ok(0);
    }
    println!("questions awaiting settlement ({}):", views.len());
    for view in &views {
        let question = &view.question;
        let settle_by = match &question.settle_by {
            None => "person".to_string(),
            Some(value) => value.clone(),
        };
        println!(
            "  [{}]  {}  {}  {}  {}  settle by: {}",
            question.delivery.label(),
            question.asked_at,
            question.topic,
            question.placement,
            question.heading.as_deref().unwrap_or(""),
            settle_by
        );
        println!("    {} in {}", question.question, question.file);
        for option in &question.options {
            println!("    - {} ({} argued)", option.option, option.positions);
        }
        for suggestion in &view.suggestions {
            println!("    suggested: {} by {}", suggestion.option, suggestion.by);
        }
        if let Some(waited_by) = &view.waited_by {
            println!("    waited on by: {}", format_waited_by_line(waited_by));
        }
        println!(
            "    answer: arc journal answer {} --question {} --option <choice> --body-file -",
            question.file, question.question
        );
    }
    Ok(0)
}

/// The prose a question was posed with, read from its block in the artifact.
///
/// The artifact's first heading is the wrong thing to show: on a scaffolded
/// discussion it is whatever the scaffold opens with, and on any file with
/// several questions it is the same string for all of them. A prompt needs
/// what was actually asked.
/// The file holding an artifact's body, hot journal first and cold archive
/// second. Consumption is what makes an artifact archivable, so anything that
/// reads a body derived from the event stream must look in both: the events
/// outlive the move and the reader would otherwise see the artifact vanish.
///
/// Only a bare artifact filename names a body, judged from its characters
/// before anything is read, and only a regular file there is one: a symbolic
/// link is not followed. A name an event records, or a caller passes, never
/// leads a reader out of the journal's directories.
pub(crate) fn artifact_body_path(hot: &Path, filename: &str) -> Option<PathBuf> {
    series::bare_artifact_kind(filename)?;
    [hot.join(filename), archive_dir(hot).join(filename)]
        .into_iter()
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()))
}

fn question_text(
    path: &Path,
    question_id: &str,
    events: &[JournalEvent],
    filename: &str,
) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut scan = EntryScan::default();
    let mut lines = text.lines().skip_while(|line| {
        quoted_entry_line(line, &mut scan, events, filename)
            || !markdown_syntax_line(line)
                .and_then(|line| line.strip_prefix("### Question "))
                .and_then(|rest| rest.strip_prefix(question_id))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    });
    lines.next()?;
    lines
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_string())
}

/// List the scaffolds a write can add to its body, or print one.
///
/// `--no-scaffold` implies kinds carry defaults and `--scaffold` names
/// built-ins, but neither said which exist or what any contains. A journal
/// artifact is append-only, so a caller choosing between them was guessing at
/// something it could not undo.
fn scaffolds(ctx: &Ctx, show: Option<&str>, json: bool) -> Result<i32> {
    if let Some(name) = show {
        let raw = crate::commands::scaffold_resolve(ctx, name)?;
        let parsed = crate::commands::scaffold::parse(&raw)
            .with_context(|| format!("invalid scaffold {name:?}"))?;
        if json {
            let mut value = serde_json::json!({
                "schema": "arc-journal-scaffolds/2",
                "scaffold": name,
                "body": parsed.body,
            });
            if !parsed.meta.required.is_empty() {
                value["required"] = serde_json::json!(parsed.meta.required);
            }
            if let Some(siblings) = parsed.meta.siblings {
                value["siblings"] = serde_json::json!(siblings);
            }
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            let has_meta = !parsed.meta.required.is_empty() || parsed.meta.siblings.is_some();
            if !parsed.meta.required.is_empty() {
                println!("required: {}", parsed.meta.required.join(", "));
            }
            if let Some(siblings) = parsed.meta.siblings {
                println!("siblings: {}", siblings.as_str());
            }
            if has_meta && !parsed.body.is_empty() {
                println!();
            }
            print!("{}", parsed.body);
        }
        return Ok(0);
    }

    let defaults: Vec<(&str, &str)> = recognized_journal_kinds()
        .filter_map(|kind| {
            crate::commands::scaffold_default_for_kind(kind).map(|name| (kind, name))
        })
        .collect();
    let available = crate::commands::scaffolds_available(ctx);
    if json {
        let rows: Vec<serde_json::Value> = available
            .iter()
            .map(|(name, from_repo)| {
                let meta = crate::commands::scaffold_resolve(ctx, name)
                    .and_then(|raw| crate::commands::scaffold::parse(&raw))
                    .map(|parsed| parsed.meta)
                    .unwrap_or_default();
                let mut row = serde_json::json!({
                    "name": name,
                    "source": if *from_repo { "repository" } else { "built-in" },
                    "purpose": crate::commands::SCAFFOLD_BUILT_IN
                        .iter()
                        .find(|(known, _)| known == name)
                        .map(|(_, purpose)| *purpose),
                });
                if !meta.required.is_empty() {
                    row["required"] = serde_json::json!(meta.required);
                }
                if let Some(siblings) = meta.siblings {
                    row["siblings"] = serde_json::json!(siblings);
                }
                row
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-journal-scaffolds/2",
                "scaffolds": rows,
                "kind_defaults": defaults
                    .iter()
                    .map(|(kind, name)| serde_json::json!({"kind": kind, "scaffold": name}))
                    .collect::<Vec<_>>(),
            }))?
        );
        return Ok(0);
    }

    println!("scaffolds (`--scaffold <name>` on any write):");
    for (name, from_repo) in &available {
        let purpose = crate::commands::SCAFFOLD_BUILT_IN
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, purpose)| *purpose)
            .unwrap_or("repository template");
        let source = if *from_repo {
            "  [.arc/templates, shadows any built-in of this name]"
        } else {
            ""
        };
        println!("  {name}  {purpose}{source}");
    }
    println!();
    if defaults.is_empty() {
        println!("no kind adds one unless asked.");
    } else {
        println!("added unless `--no-scaffold`:");
        for (kind, name) in &defaults {
            println!("  --kind {kind}  {name}");
        }
        println!("  every other kind records the body alone.");
    }
    println!();
    println!("read one before writing: `arc journal scaffolds --show <name>`");
    Ok(0)
}

/// Every unanswered question in one journal, newest first.
fn open_questions(dir: &Path) -> Result<Vec<OpenQuestion>> {
    let events = read_events(dir)?;
    questions_from(dir, &events, false)
}

/// Every `(discussion_file, question_id)` pair whose settlement currently
/// stands in `events` (i.e., an `answer` event exists and has not been
/// retracted).
pub(crate) fn answered_questions_in(events: &[JournalEvent]) -> HashSet<(&str, &str)> {
    let by_file = Amendments::collect_by_file(events);
    let unamended = Amendments::default();
    let amendments = |file: &str| by_file.get(file).unwrap_or(&unamended);
    events
        .iter()
        .filter(|event| event.event == "answer" && event.known())
        .filter_map(|event| Some((event.file.as_deref()?, event.question_id.as_deref()?)))
        .filter(|(file, question)| amendments(file).answer_stands(question))
        .collect()
}

/// Automatic joins may use only this project's regular local journal.
pub(crate) fn local_events(dir: &Path) -> Result<Option<Vec<JournalEvent>>> {
    anyhow::ensure!(
        crate::config::resolved(dir)
            != crate::config::resolved(&crate::config::global_journal_dir()?),
        "global journal"
    );
    anyhow::ensure!(
        !std::env::var_os("ARC_JOURNAL_DIR").is_some_and(|s| s.is_empty()),
        "empty journal override"
    );
    for path in [dir, &dir.join("events.jsonl")] {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            anyhow::ensure!(!meta.is_symlink(), "redirected journal");
        }
    }
    read_events_strict_in(dir)
}

/// A local person settlement explicitly attributed to the operator. A
/// correction to the question or the standing answer needs a fresh basis.
pub(crate) fn operator_answer(
    dir: &Path,
    events: &[JournalEvent],
    file: &str,
    question: &str,
    digest: &str,
) -> Result<Option<(String, String)>> {
    use std::io::Read;
    anyhow::ensure!(
        series::bare_artifact_kind(file).as_deref() == Some("discussion")
            && valid_question_id(question)
            && valid_digest(digest),
        "invalid operator answer reference"
    );
    ensure_storage_settled(dir, events, file)?;
    anyhow::ensure!(
        !pending_transition(dir, events, file) && relocation(events, file).is_none(),
        "operator source unavailable"
    );
    let held: Vec<_> = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file))
        .cloned()
        .collect();
    let mut amendments = Amendments::default();
    let mut posed = None;
    let mut answer = None;
    for event in &held {
        if event.question_id.as_deref() == Some(question) {
            match event.event.as_str() {
                "question"
                    if posed.is_none()
                        && event.known()
                        && matches!(event.settle_by.as_deref(), None | Some("person")) =>
                {
                    posed = Some(event)
                }
                "answer"
                    if posed.is_some() && event.known() && !amendments.answer_stands(question) =>
                {
                    answer = Some(event);
                }
                "question" | "answer" => return Ok(None),
                _ => {}
            }
        }
        amendments.observe(event);
    }
    let Some(answer) = answer else {
        return Ok(None);
    };
    let Some(actor) = answer.actor.as_ref().filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    if answer.on_behalf_of.as_ref().unwrap_or(actor) != "operator"
        || answer.digest.as_deref() != Some(digest)
        || !amendments.answer_stands(question)
        || !amendments.corrected_fields(question).is_empty()
        || !amendments
            .corrected_fields(&format!("answer:{question}"))
            .is_empty()
    {
        return Ok(None);
    }
    let settlement = answer
        .settlement_id()
        .context("missing operator settlement")?;
    let mut body = String::new();
    open_artifact_body_nofollow(dir, file)?
        .context("missing discussion")?
        .read_to_string(&mut body)?;
    let sections = crate::journal_exchange::sections(&body, &held)?;
    let key = format!("answer:{question}:{settlement}");
    anyhow::ensure!(
        sections.iter().any(|s| s.id == key
            && crate::journal_exchange::body_digest(&body[s.start..s.end]) == digest),
        "operator source bytes unavailable"
    );
    Ok(Some((settlement, actor.clone())))
}

/// Settlement and delivery facts without looking up the question's prose.
#[derive(Serialize)]
pub(crate) struct QuestionFacts {
    // Startup compares successive settlements without exposing the choice.
    #[serde(skip)]
    pub(crate) settlement: Option<String>,
    #[serde(skip)]
    pub(crate) choice: Option<(String, bool, String)>,
    question_event: usize,
    state: &'static str,
    pub(crate) delivery: DeliveryState,
    deliveries: usize,
    settle_by: &'static str,
}

pub(crate) fn question_facts(
    events: &[JournalEvent],
    file: &str,
    id: &str,
) -> Option<QuestionFacts> {
    let (position, posed) = events.iter().enumerate().find(|(_, e)| {
        e.event == "question"
            && e.file.as_deref() == Some(file)
            && e.question_id.as_deref() == Some(id)
            && e.known()
    })?;
    let amendments = Amendments::collect(events, file);
    let answered = amendments.answer_stands(id);
    let deliveries = question_deliveries(events, file, id).len();
    Some(QuestionFacts {
        settlement: amendments.settlement_id(id).map(str::to_owned),
        choice: amendments.standing_answer(id),
        question_event: position,
        state: if answered {
            "answered"
        } else if amendments.settlement(id).is_some() {
            "retracted"
        } else {
            "open"
        },
        delivery: delivery_state(
            capability(events, QUESTION_DELIVERY_CAPABILITY).as_ref(),
            position,
            deliveries,
            answered,
        ),
        deliveries,
        settle_by: match posed.settle_by.as_deref() {
            None | Some("person") => "person",
            Some("anyone") => "anyone",
            Some(by) if by.starts_with("delegate:") => "delegate",
            _ => "unknown",
        },
    })
}

/// Question records for exactly one file, including withdrawn settlements.
pub(crate) fn question_facts_in<'a>(
    events: &'a [JournalEvent],
    file: &'a str,
) -> impl Iterator<Item = QuestionFacts> + 'a {
    events
        .iter()
        .filter(move |e| e.event == "question" && e.file.as_deref() == Some(file))
        .filter_map(move |e| question_facts(events, file, e.question_id.as_deref()?))
}

fn questions_from(
    dir: &Path,
    events: &[JournalEvent],
    include_answered: bool,
) -> Result<Vec<OpenQuestion>> {
    let by_file = Amendments::collect_by_file(events);
    let unamended = Amendments::default();
    let amendments = |file: &str| by_file.get(file).unwrap_or(&unamended);
    let answered = answered_questions_in(events);
    let marker = capability(events, QUESTION_DELIVERY_CAPABILITY);
    let mut open = Vec::new();
    for (posed_at, event) in events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.event == "question" && event.known())
    {
        let (Some(file), Some(question)) = (event.file.as_deref(), event.question_id.as_deref())
        else {
            continue;
        };
        if !include_answered && answered.contains(&(file, question)) {
            continue;
        }
        // The same `known()` gate the answered set and the question scan use.
        // This is the number an agent shows a person to say whether a branch
        // was argued, so a malformed event must not inflate it.
        let argued = |option: &str| {
            events
                .iter()
                .filter(|event| {
                    event.event == "position"
                        && event.file.as_deref() == Some(file)
                        && event.question_id.as_deref() == Some(question)
                        && event.known()
                        && !amendments(file).position_retracted(event)
                        && amendments(file).position_branch(event).as_deref() == Some(option)
                })
                .count()
        };
        // Every question here is unanswered by construction, so the answered
        // state cannot arise: this queue reports what is still waiting, and
        // delivery says whether it is waiting on a prompt or on a reply.
        let deliveries = question_deliveries(events, file, question);
        open.push(OpenQuestion {
            delivery: delivery_state(
                marker.as_ref(),
                posed_at,
                deliveries.len(),
                answered.contains(&(file, question)),
            ),
            deliveries,
            heading: artifact_body_path(dir, file)
                .and_then(|path| question_text(&path, question, events, file)),
            file: file.to_string(),
            topic: event.topic.clone(),
            question: question.to_string(),
            placement: event.placement.clone().unwrap_or_default(),
            settle_by: event.settle_by.clone(),
            actor: event.actor.clone(),
            on_behalf_of: event.on_behalf_of.clone(),
            asked_at: event.ts.clone(),
            options: event
                .options
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|option| QuestionOption {
                    positions: argued(&option),
                    option,
                })
                .collect(),
        });
    }
    open.sort_by(|left, right| right.asked_at.cmp(&left.asked_at));
    Ok(open)
}

/// Where the artifact a question sits on stands in its lifecycle.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QuestionDisposition {
    /// The artifact is still in the hot queue.
    Open,
    /// The artifact was consumed with an outcome; the question is an
    /// unresolved record on a closed file, not permission to reopen it.
    Consumed,
    /// The hot file is gone and the cold archive does not hold it either.
    Missing,
    /// The file sits in the cold archive.
    Archived,
}

/// One unanswered question projected for a cross-project view, with the
/// disposition of the artifact it sits on.
#[derive(Clone, Serialize)]
pub(crate) struct WorkspaceQuestion {
    #[serde(flatten)]
    pub(crate) question: OpenQuestion,
    pub(crate) disposition: QuestionDisposition,
}

/// The read-only question projection over one explicit journal directory,
/// shared by `journal questions` and the workspace backlog. The existing
/// reducer is the only reading: no Markdown reinterpretation, no recount.
/// All unanswered questions are returned whatever became of their artifact;
/// the disposition is what lets a caller count only the ones worth acting on.
fn questions_with_disposition_from(
    dir: &Path,
    events: &[JournalEvent],
) -> Result<Vec<WorkspaceQuestion>> {
    let questions = questions_from(dir, events, false)?;
    Ok(questions
        .into_iter()
        .map(|question| {
            let file = &question.file;
            let disposition = if is_consumed(events, file) {
                QuestionDisposition::Consumed
            } else if dir.join(file).is_file() {
                QuestionDisposition::Open
            } else {
                let archived = archive_dir(dir).join(file);
                if archived.is_file() {
                    QuestionDisposition::Archived
                } else {
                    QuestionDisposition::Missing
                }
            };
            WorkspaceQuestion {
                question,
                disposition,
            }
        })
        .collect())
}

/// Which side of the offered menu an answer came from.
#[derive(Clone, Copy)]
enum Chosen<'a> {
    Offered(&'a str),
    OffMenu(&'a str),
}

fn events(ctx: &Ctx, limit: Option<usize>) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    for event in read_events(&dir)?
        .into_iter()
        .take(limit.unwrap_or(usize::MAX))
    {
        println!("{}", serde_json::to_string(&event)?);
    }
    Ok(0)
}

/// The version every event is written under. It names the optional harness and
/// session keys and every event kind, `evidence` included. Owned lifecycle
/// events require the complete claim or lane identity.
const JOURNAL_SCHEMA: &str = "journal-events/2";

/// The previous version, whose events carry both identity keys. Its events
/// remain readable, and a literal `unknown` in either key reads as absent.
const JOURNAL_SCHEMA_V1: &str = "journal-events/1";

/// Whether `schema` names a version of the event format this reader accepts.
fn accepted_event_schema(schema: &str) -> bool {
    schema == JOURNAL_SCHEMA || schema == JOURNAL_SCHEMA_V1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct JournalEvent {
    schema: String,
    ts: String,
    /// The harness the invocation ran under, when one was established. An
    /// event nobody could attribute to a harness omits the key rather than
    /// naming one, so a reader never mistakes arc's gap for a declared value.
    /// The key is held as recorded, a `journal-events/1` placeholder included,
    /// so an event arc only relays is relayed unchanged; read it through
    /// [`JournalEvent::harness`].
    #[serde(rename = "harness", default, skip_serializing_if = "Option::is_none")]
    recorded_harness: Option<String>,
    /// The session the invocation ran in, when one was established; omitted
    /// when not, and held as recorded, for the same reasons as the harness.
    /// Read it through [`JournalEvent::session`].
    #[serde(rename = "session", default, skip_serializing_if = "Option::is_none")]
    recorded_session: Option<String>,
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
    model: Option<String>,
    #[serde(flatten)]
    model_provenance: crate::model::ModelProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_link: Option<String>,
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
    storage_operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    storage_claims: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_destination: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_digest: Option<String>,
    /// The body digests a `redacted` event moved an artifact between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redaction: Option<crate::journal_exchange::Redaction>,
    topic: String,
    pub(crate) event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<String>,
    /// The project-anchor revision checked by a `verified` event. Optional so
    /// an event written before verification stamps existed, or on an unborn
    /// anchor, remains valid journal event input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_revision: Option<String>,
    /// Which checkout `verified_revision` names, when it is not the project
    /// anchor: `fork:<slug>` for a check made inside a fork's worktree. The
    /// anchor's head and a fork's head are different code, and a stamp that
    /// did not say which one was read would credit the check to source
    /// nobody looked at. Absent means the anchor, which is what every stamp
    /// written without the field meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_scope: Option<String>,
    /// The project whose journal holds the artifact named in `decision`,
    /// when it is not this one. Recorded as the registry slug, which is
    /// stable against a label that follows a directory rename.
    ///
    /// Optional, like the fields below it, so an events file written before
    /// cross-journal references existed remains valid journal event
    /// input. The schema version marks what a reader must accept, and a
    /// reader that accepts everything it accepted before has not changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_project: Option<String>,
    /// The kind of the artifact named in `decision`, so a reader knows what
    /// resolved the work without opening another project's journal.
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_kind: Option<String>,
    /// A digest of the referenced artifact's bytes when it was cited, so a
    /// later reader can tell a resolution that still says what it said from
    /// one that has been rewritten underneath.
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    /// Stable reply target for a position. Optional so pre-ID journal events
    /// remain valid journal event input.
    #[serde(skip_serializing_if = "Option::is_none")]
    position_id: Option<String>,
    /// Stable ID of an `evidence` event and the block its heading carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) evidence_id: Option<String>,
    /// Digest of the submitted evidence, independent of the target and writer.
    /// The separate block digest binds the exact published heading and text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) evidence_payload_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relation: Option<relations::Link>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) deployment: Option<Box<deployment::Receipt>>,
    /// Digest of the source including this block, for scope comparisons only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relation_scope: Option<String>,
    /// Stance explicitly written by `journal position --stance`. Optional so
    /// position events written before the flag remain valid journal event
    /// input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stance: Option<String>,
    /// The position or item a `position` event answers (`--ref`): a position
    /// ID, a legacy timestamp, or an item slug. The machine-readable half of
    /// the reply-to convention; optional, and never authored for non-position
    /// events.
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    /// Stable ID of a question. Set on the `question` event that opens one, on
    /// an `answer` event that settles it, and on a `position` event argued
    /// under one of its options. Optional, so every event written before
    /// questions existed remains valid journal event input — the same
    /// additive shape `position_id` took.
    #[serde(skip_serializing_if = "Option::is_none")]
    question_id: Option<String>,
    /// Where a question is answered: `opening` before any position is filed,
    /// or `closing` after the argument is in. Never `mid` — a question that
    /// blocks in the middle makes the caller monitor a run they delegated.
    #[serde(skip_serializing_if = "Option::is_none")]
    placement: Option<String>,
    /// Typed link from a kind-transition successor to the artifact it
    /// supersedes. The successor's first line carries the same fact in
    /// prose; this is the machine-readable half, so a reader can resolve the
    /// relationship without parsing Markdown. Optional, so events written
    /// before transitions existed remain valid input.
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<String>,
    /// The answers a question offers, in the order it offered them.
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<Vec<String>>,
    /// True on an `answer` whose text is not one of the options the question
    /// offered, so `option` carries the answerer's own words rather than a
    /// branch. Recorded because a menu somebody had to step outside of was
    /// framed wrong, and that is worth knowing before the next one is posed.
    #[serde(skip_serializing_if = "Option::is_none")]
    off_menu: Option<bool>,
    /// One of a question's options: the branch a `position` argues under, or
    /// the branch an `answer` chose.
    #[serde(skip_serializing_if = "Option::is_none")]
    option: Option<String>,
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
    delivered_to: Option<String>,
    /// An opaque identifier the delivery system gave the caller for what it
    /// sent — a thread id, a ticket, a message URL. Arc neither parses nor
    /// resolves it; it exists so the delivery can be found again outside arc.
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    /// Where a `published` event says a rendered copy of the artifact lives:
    /// an http(s) URL the publisher gave back. Arc never fetches it; a later
    /// render names it so the caller updates the same copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// The run-time guide route held by a `pinned` event. A pin without one
    /// remains a standing reference outside the guide index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guide: Option<String>,
    /// The facility a `capability` event marks the start of. A journal that
    /// has never written a kind of fact is silent about it rather than
    /// negative, so derived state needs the point at which that kind of fact
    /// began to be recorded. One marker per name, appended by the first write
    /// that needs it.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// The anchor head a `capability` marker was appended at, when the project
    /// had one to read. Absent on an unborn or headless checkout, which still
    /// gets the marker; it simply has no revision to compare later.
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    /// What a `correction` or `retraction` acts on, within the artifact named
    /// by `file`: `artifact`, a position ID, an evidence ID, a question ID, or
    /// `answer:<question id>`. Both events are append-only amendments whose
    /// effect lives in derived views, so the entry they name is never
    /// rewritten and stays readable as it was filed.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    /// The one field a `correction` replaces on its target. Which fields a
    /// target has is closed, so a correction naming a field its target does
    /// not carry is not a correction of anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    /// What a `correction` puts in place of the recorded field.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    /// Stable ID of an amendment, carried by the block it wrote so the visible
    /// Markdown and the typed event name the same one. Optional, like every
    /// identifier a hand-written event may omit.
    #[serde(skip_serializing_if = "Option::is_none")]
    amendment_id: Option<String>,
    /// The settlement an amendment of `answer:<question id>` was made against:
    /// the identity of that answer event. A question settled again after a
    /// retraction has several; an amendment binds to the one it named, and an
    /// amendment recorded without the key binds to the answer standing at its
    /// position in the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settlement: Option<String>,
    /// The `consumed` event a `reopened` event reverses, identified by its
    /// `consumption_id` digest. Binding a reversal to the exact consumption
    /// selected under the transition lock prevents an imported `reopened`
    /// event from clearing a distinct, later consumption recorded on another
    /// replica. Optional so an unbound `reopened` event reverses whichever
    /// consumption stands before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reopens: Option<String>,
    /// The recorded session or intake item this entry was distilled out of,
    /// when it was distilled rather than authored. Absent means the entry was
    /// authored here, which is what every event written without the field
    /// means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<SourceRef>,
    /// The caller's key for one item inside `source`. Its whole purpose is
    /// identity across repeated scans of the same source, so it is
    /// meaningless without the source it indexes into and is never recorded
    /// alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    item_key: Option<String>,
    /// Who filed an event that was spooled by one caller and appended by
    /// another. The identity fields keep naming the caller whose work this
    /// records; this one names the caller that carried it into the journal,
    /// so the two are never confused. Absent on a write that reached the
    /// journal directly, which is what every write without it meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    promoted_by: Option<String>,
    /// Stable ID of a claim on the artifact named by `file`. Every event that
    /// keeps a claim alive names the exact claim it belongs to, so a late or
    /// misdirected write refreshes nothing: activity on one claim is never
    /// evidence that a different one is still worked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim_id: Option<String>,
    /// The claim a `claim-set` displaced, recorded in the shape the ledger
    /// uses so a takeover reads the same whichever store it happened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    displaced: Option<DisplacedClaim>,
    /// Typed progress recorded by `claim-stage`, from the ledger's stage
    /// vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage: Option<String>,
    /// Stable ID of a work checkpoint, carried by the block it appended so
    /// the visible Markdown and the typed event name the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint_id: Option<String>,
    /// The action a checkpoint says comes next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// The command a checkpoint names as its gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate: Option<String>,
    /// What a stage or checkpoint says the work waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocker: Option<String>,
    /// The earlier checkpoint this one corrects. A correction is another
    /// checkpoint rather than an edit, so both remain readable and a reader
    /// can see that the first was contested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supersedes_checkpoint: Option<String>,
    /// Every earlier checkpoint this one corrects when a takeover converges
    /// more than one continuation at once. The first target is repeated in
    /// `supersedes_checkpoint` so a reader that predates this field still
    /// follows the correction it understands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supersedes_checkpoints: Option<Vec<String>>,
    /// Digest of the exact appended block bytes, binding an answer or checkpoint
    /// to its recorded event during revision exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    /// The change in another project that took up the artifact named by
    /// `file`. Carried by the `promoted` event a promotion from another
    /// project appends here, and by the `consumed` event that records the
    /// artifact's supersession by that change, because the owning ledger
    /// holds no record of a change opened elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    promotion: Option<ForeignPromotion>,
    /// The global operator journal memory filename created by `journal promote
    /// --global` when this `consumed` event retired a project memory. Carries
    /// only the bare artifact filename (never a local path) so replica
    /// exchange preserves global-promotion handoff protection across
    /// independent operator homes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    promoted_to_global: Option<String>,
    /// The workbench a `workbench-*` event acts on: the name of its directory
    /// under `workbench/`. These events name no `file`, so no artifact view
    /// reads them as activity on an artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workbench: Option<String>,
    /// What a workbench was opened or adopted for, one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    purpose: Option<String>,
    /// Changes a workbench event links, or names as what the workbench
    /// produced, as full change IDs of this project's ledger.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changes: Vec<String>,
    /// Artifacts of this journal a workbench event links, or names as what
    /// the workbench produced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    artifacts: Vec<String>,
    /// Files inside a workbench when the event was recorded, its index
    /// excluded. Counted from directory entries; no content is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<u64>,
    /// Bytes those files hold, from their metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// Where an adopted workbench's material lay before adoption moved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adopted_from: Option<String>,
    /// Cross-session dedup key recorded by `arc feedback --key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feedback_key: Option<String>,
    /// Routing classification recorded by `arc feedback --route`:
    /// `local`, `upstream`, `operator`, or `delegate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feedback_route: Option<String>,
    /// Optional progress series item targeted by a `lane-opened` event, so
    /// pre-change lanes appear on the item before `arc begin` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lane_item: Option<LaneItem>,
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
    series: series::SeriesFields,
    #[serde(flatten)]
    milestone: milestone::MilestoneFields,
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

const PROMOTION_BASES: [&str; 2] = ["journal_ref", "brief.plan_ref"];

/// Every field a correction may name, over all targets. Which of them a given
/// target actually carries is `AmendTarget::correctable_fields`.
const CORRECTABLE_FIELDS: [&str; 7] = [
    "stance", "option", "actor", "model", "ref", "title", "planners",
];

/// What a `correction` or `retraction` names inside one artifact.
///
/// The vocabulary is closed because an amendment that cannot be resolved to a
/// recorded entry corrects nothing: `journal doctor` reports one whose target
/// is absent, and every derived view ignores it.
#[derive(Clone, PartialEq, Eq, Debug)]
enum AmendTarget {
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
    fn record<'a>(&self, events: &'a [JournalEvent], filename: &str) -> Option<&'a JournalEvent> {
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

    fn parse(value: &str) -> Option<Self> {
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
    fn correctable_fields(&self) -> &'static [&'static str] {
        match self {
            Self::Artifact => &["title", "planners"],
            Self::Position(_) => &["stance", "option", "actor", "model", "ref"],
            Self::Question(_) => &["actor", "model"],
            Self::Evidence(_) => &["title", "actor", "model"],
            Self::Answer(_) => &["option", "actor", "model"],
        }
    }

    /// A retraction withdraws an argument, evidence, or a settlement. An artifact is
    /// withdrawn by consuming it, and a question by answering it, so neither
    /// is a retraction target.
    fn retractable(&self) -> bool {
        matches!(
            self,
            Self::Position(_) | Self::Evidence(_) | Self::Answer(_)
        )
    }
}

/// Which project a journal belongs to, recorded append-only in `bindings.jsonl`
/// beside the artifacts.
///
/// This is metadata about the journal rather than an entry in the project's
/// narrative, so it lives apart from `events.jsonl`: a reader asking what
/// happened on this project should not have to skip over bookkeeping about
/// where the journal itself lives.
#[derive(Debug, Serialize, Deserialize)]
struct JournalBinding {
    schema: String,
    ts: String,
    event: String,
    anchor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_anchor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    /// Why the registration was retired or restored, on those events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

const BINDING_SCHEMA: &str = "journal-binding/1";

fn bindings_path(dir: &Path) -> PathBuf {
    dir.join("bindings.jsonl")
}

fn read_bindings(dir: &Path) -> Result<Vec<JournalBinding>> {
    let path = bindings_path(dir);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    // Fails open like the event log: one bad line is not a reason to refuse
    // every command that touches the journal.
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str::<JournalBinding>(line).ok())
        .filter(|binding| binding.schema == BINDING_SCHEMA)
        .collect())
}

/// State that the journal in `dir` belongs to `anchor`, recording where it was
/// bound before. A journal is addressed by the slugged path of its project, so
/// a journal that travels — moved, or copied into a sandbox — needs the record
/// to say which project it now belongs to; without it, the directory is read as
/// its old project's, in a place that project does not live.
pub(crate) fn record_binding(
    dir: &Path,
    event: &str,
    anchor: &Path,
    previous: &Path,
    harness: Option<String>,
    session: Option<String>,
) -> Result<()> {
    append_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: event.to_string(),
            anchor: anchor.display().to_string(),
            previous_anchor: Some(previous.display().to_string()),
            harness,
            session,
            reason: None,
        },
    )
}

fn append_binding(dir: &Path, binding: &JournalBinding) -> Result<()> {
    let _events = lock_journal_events(dir)?;
    write_binding(dir, binding)
}

/// Append one binding; the caller holds the journal's events lock.
fn write_binding(dir: &Path, binding: &JournalBinding) -> Result<()> {
    use std::io::Write;
    let path = bindings_path(dir);
    let mut line = serde_json::to_string(binding)?;
    line.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("cannot append to {}", path.display()))?;
    crate::feed::binding_written(dir);
    Ok(())
}

impl JournalEvent {
    fn base(ctx: &Ctx, now: DateTime<Utc>, topic: &str, event: &str) -> Self {
        let (harness, session) = identity(ctx);
        let attribution = ctx.resolve_model();
        Self {
            schema: JOURNAL_SCHEMA.to_string(),
            ts: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            recorded_harness: harness,
            recorded_session: session,
            actor: declared_actor(ctx),
            on_behalf_of: ctx.on_behalf_of.clone(),
            session_link: ctx.session_link.clone(),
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
    fn creates_artifact(&self, dir: &Path, events: &[JournalEvent]) -> bool {
        self.creates_artifact_in(dir, |_| events)
    }

    /// As [`Self::creates_artifact`], reading only the events `related`
    /// gives for an artifact: at least every event naming it as its file.
    fn creates_artifact_in<'a>(
        &self,
        dir: &Path,
        related: impl Fn(&str) -> &'a [JournalEvent],
    ) -> bool {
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
                            && !file.contains(['/', '\\'])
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
                self.file.is_some()
                    && self
                        .supersedes
                        .as_deref()
                        .is_some_and(|source| parse_artifact_name(source).is_some())
                    && parse_artifact_name(self.file.as_deref().unwrap_or_default()).is_some()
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
    fn amend_target(&self) -> Option<AmendTarget> {
        self.target.as_deref().and_then(AmendTarget::parse)
    }

    /// Whether `file` names a journal artifact rather than arbitrary text.
    /// A claim on a name no artifact has is a claim on nothing.
    fn artifact_file(&self) -> bool {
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

fn valid_question_id(value: &str) -> bool {
    value.strip_prefix("q-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Every closure a `claim-released` event may declare. `promoted` is reserved
/// for the change that takes the artifact up and is never offered to a caller
/// releasing by hand; consumption ends a claim without an owner outcome at
/// all, so there is no `completed` here to invent one.
const CLAIM_RELEASE_OUTCOMES: [&str; 4] = ["paused", "abandoned", "expired", "promoted"];

fn valid_claim_id(value: &str) -> bool {
    prefixed_id(value, "claim-")
}

fn valid_checkpoint_id(value: &str) -> bool {
    prefixed_id(value, "cp-")
}

fn prefixed_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

fn valid_digest(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The ledger's stage vocabulary, read back from an event. Artifact claims
/// record progress in the same words change claims do, so a reader moving
/// between the two stores is never asked to learn a second set.
fn parse_claim_stage(value: &str) -> Option<ClaimStage> {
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

fn valid_evidence_id(value: &str) -> bool {
    prefixed_id(value, "evd-")
}

fn valid_position_id(value: &str) -> bool {
    value.strip_prefix("pos-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

fn valid_question_options(values: &[String]) -> bool {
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
fn valid_audience(value: &str) -> bool {
    value == "person"
        || value == "anyone"
        || value
            .strip_prefix("delegate:")
            .is_some_and(|name| !name.trim().is_empty())
}

/// A capability name is a bare lowercase identifier, the same shape a topic
/// has, so markers read as one namespace rather than as free text.
fn valid_capability_name(value: &str) -> bool {
    valid_topic(value)
}

/// One question's replay state. Branch coverage is not tracked here: whether
/// every option was argued is advice at answer time, not a condition on the
/// answer being real, so the reader must not discard an answer for lacking it.
struct QuestionProgress {
    options: Vec<String>,
    /// Options a position has argued under, so a repeated branch position does
    /// not count twice.
    argued: HashSet<String>,
    answered: bool,
    /// The identity of the answer that settled the question, while it stands.
    settlement: Option<String>,
}

#[derive(Default)]
struct QuestionMachine {
    questions: HashMap<(String, String), QuestionProgress>,
}

impl QuestionMachine {
    /// Accept events in journal order while preserving the question state
    /// machine. Structurally valid JSON is still advisory input: a dangling
    /// answer or a mutation after settlement is ignored and reported by
    /// `journal doctor`, never promoted into derived state.
    fn accept(&mut self, event: &JournalEvent) -> bool {
        if !event.known() {
            return false;
        }
        match event.event.as_str() {
            "question" => {
                let key = (
                    event.file.clone().expect("known question has a file"),
                    event.question_id.clone().expect("known question has an id"),
                );
                if self.questions.contains_key(&key) {
                    return false;
                }
                self.questions.insert(
                    key,
                    QuestionProgress {
                        options: event.options.clone().expect("known question has options"),
                        argued: HashSet::new(),
                        answered: false,
                        settlement: None,
                    },
                );
                true
            }
            "position" => {
                let (Some(question), Some(option)) =
                    (event.question_id.as_deref(), event.option.as_deref())
                else {
                    return true;
                };
                let key = (
                    event.file.clone().expect("known position has a file"),
                    question.to_string(),
                );
                let Some(progress) = self.questions.get_mut(&key) else {
                    return false;
                };
                if progress.answered || !progress.options.iter().any(|offered| offered == option) {
                    return false;
                }
                progress.argued.insert(option.to_string());
                true
            }
            // A suggestion adds advice to a question that is still open and
            // offered the option. It never moves the question's state, so one
            // after settlement, or naming an option the question never
            // offered, is ignored rather than promoted into a derived view.
            "suggestion" => {
                let (Some(question), Some(option)) =
                    (event.question_id.as_deref(), event.option.as_deref())
                else {
                    return true;
                };
                let key = (
                    event.file.clone().expect("known suggestion has a file"),
                    question.to_string(),
                );
                self.questions.get(&key).is_some_and(|progress| {
                    !progress.answered && progress.options.iter().any(|offered| offered == option)
                })
            }
            "answer" => {
                let key = (
                    event.file.clone().expect("known answer has a file"),
                    event.question_id.clone().expect("known answer has an id"),
                );
                let Some(progress) = self.questions.get_mut(&key) else {
                    return false;
                };
                let option = event.option.as_deref().expect("known answer has an option");
                // An off-menu answer carries the answerer's words rather than
                // a branch, so it is not checked against the options — being
                // outside them is the whole content of the event.
                let off_menu = event.off_menu.unwrap_or(false);
                if progress.answered
                    || (!off_menu && !progress.options.iter().any(|offered| offered == option))
                {
                    return false;
                }
                progress.answered = true;
                progress.settlement = event.settlement_id();
                true
            }
            // A delivery is a fact about a question that exists and is still
            // open. One naming no question resolves to nothing, and one after
            // settlement reports prompting for an answer already given.
            "question-delivered" => {
                let key = (
                    event.file.clone().expect("a known delivery has a file"),
                    event
                        .question_id
                        .clone()
                        .expect("a known delivery has a question id"),
                );
                self.questions
                    .get(&key)
                    .is_some_and(|progress| !progress.answered)
            }
            // A retracted answer leaves its question open, so the branches
            // reopen and one further settlement is in order — the state the
            // question was in before anyone answered it.
            "retraction" => {
                let Some(AmendTarget::Answer(question)) = event.amend_target() else {
                    return true;
                };
                let key = (
                    event.file.clone().expect("a known retraction has a file"),
                    question,
                );
                let Some(progress) = self.questions.get_mut(&key) else {
                    return false;
                };
                // A retraction bound to an earlier settlement withdraws what
                // is no longer the answer, and leaves the standing one alone.
                if event
                    .settlement
                    .as_ref()
                    .is_none_or(|bound| progress.settlement.as_ref() == Some(bound))
                {
                    progress.answered = false;
                    progress.settlement = None;
                }
                true
            }
            _ => true,
        }
    }
}

fn append_journal(
    dir: &Path,
    ctx: &Ctx,
    now: chrono::DateTime<Utc>,
    topic: &str,
    message: &str,
    filename: Option<&str>,
) -> Result<()> {
    let mut event = JournalEvent::base(ctx, now, topic, "log");
    if let Some(name) = filename {
        event.event = "note".to_string();
        event.file = Some(name.to_string());
        if !message.starts_with("wrote ") {
            event.title = Some(message.to_string());
        }
    } else if let Some((file, rest)) = message
        .strip_prefix("consumed ")
        .and_then(|rest| rest.split_once(" ["))
    {
        if let Some((outcome, note)) = rest.split_once(']') {
            event.event = "consumed".to_string();
            event.file = Some(file.to_string());
            event.outcome = Some(outcome.to_string());
            event.note = parse_optional_text(note).flatten();
        } else {
            event.message = Some(message.to_string());
        }
    } else if let Some(rest) = message.strip_prefix("archived ") {
        let (file, note) = rest
            .split_once(": ")
            .map_or((rest, None), |(f, n)| (f, Some(n)));
        event.event = "archived".to_string();
        event.file = Some(file.to_string());
        event.note = note.map(str::to_string);
    } else if let Some(marker) = parse_lane_marker(message) {
        match marker {
            LaneMarker::Opened { ttl, scope, status } => {
                event.event = "lane-opened".to_string();
                event.ttl_seconds = Some(ttl);
                event.scope = Some(scope);
                event.status = status;
            }
            LaneMarker::Renewed { ttl, status } => {
                event.event = "lane-renewed".to_string();
                event.ttl_seconds = ttl;
                event.status = status;
            }
            LaneMarker::Closed { outcome, note } => {
                event.event = "lane-closed".to_string();
                event.outcome = Some(outcome);
                event.note = note;
            }
        }
    } else {
        event.message = Some(message.to_string());
    }
    append_event(ctx, dir, &event)
}

/// The path this journal is bound to, as last recorded.
pub(crate) fn recorded_anchor(dir: &Path) -> Result<Option<String>> {
    Ok(read_bindings(dir)?.pop().map(|binding| binding.anchor))
}

/// A registration taken out of the workspace registry, as its `retired`
/// binding records it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Retirement {
    pub retired_at: String,
    pub anchor: String,
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// The retirement in force for this journal's registration. It is in force
/// while the newest binding is the `retired` one: a `restored` binding, a
/// rebind, or a write from a checkout that resolves here ends it.
pub(crate) fn registration_retirement(dir: &Path) -> Result<Option<Retirement>> {
    Ok(read_bindings(dir)?
        .pop()
        .filter(|binding| binding.event == "retired")
        .map(|binding| Retirement {
            retired_at: binding.ts,
            anchor: binding.anchor,
            reason: binding.reason,
            harness: binding.harness,
            session: binding.session,
        }))
}

/// One artifact retiring a registration would strand.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct HeldArtifact {
    pub file: String,
    pub kind: String,
    /// Questions on it nobody has answered.
    pub open_questions: usize,
}

/// A claim nothing has ended. An active one is live ownership.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct HeldClaim {
    pub file: String,
    pub claim_id: String,
    pub actor: String,
    pub harness: String,
    pub active: bool,
}

/// What a journal still holds that retiring its registration would strand.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct JournalHoldings {
    /// Unconsumed actionable artifacts in hot storage.
    pub unresolved: Vec<HeldArtifact>,
    /// Transitions and storage moves that have not finished.
    pub pending: Vec<String>,
    /// Open claims on hot artifacts.
    pub claims: Vec<HeldClaim>,
    /// Open workbenches, as `journal workbench list` lists them. They stay in
    /// the journal with their records, so they refuse nothing.
    pub workbenches: Vec<WorkbenchRow>,
}

impl JournalHoldings {
    pub(crate) fn active_claims(&self) -> impl Iterator<Item = &HeldClaim> {
        self.claims.iter().filter(|claim| claim.active)
    }

    /// Anything that blocks retirement even when unresolved items are archived
    /// with it: unfinished storage work and live ownership.
    pub(crate) fn blocks_archiving(&self) -> bool {
        !self.pending.is_empty() || self.active_claims().next().is_some()
    }
}

/// Read what a journal holds, open workbenches measured, from one read of
/// its events. Takes no lock.
pub(crate) fn journal_holdings(dir: &Path) -> Result<JournalHoldings> {
    let events = read_events(dir)?;
    let mut holdings = artifact_holdings(dir, &events)?;
    holdings.workbenches = workbench::open_rows_full_in(dir, &events);
    Ok(holdings)
}

/// What a journal's artifacts hold, the part a retirement can refuse on.
/// Takes no lock, so the retirement can repeat it under the events lock.
fn artifact_holdings(dir: &Path, events: &[JournalEvent]) -> Result<JournalHoldings> {
    let now = Utc::now();
    let mut holdings = JournalHoldings::default();
    let mut names = sorted_artifact_names(dir)?;
    for event in events.iter().filter(|e| e.event == "storage-intent") {
        if let Some(file) = &event.file {
            if pending_storage(events, file).is_some() && !names.contains(file) {
                names.push(file.clone());
            }
        }
    }
    for name in names {
        let Some((_, _, kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if pending_storage(events, &name).is_some() || pending_transition(dir, events, &name) {
            holdings.pending.push(name);
            continue;
        }
        for claim in open_artifact_claims(events, &name) {
            holdings.claims.push(HeldClaim {
                file: name.clone(),
                claim_id: claim.state.claim_id.clone(),
                actor: claim.state.owner.actor.clone(),
                harness: claim.state.owner.harness.clone(),
                active: state::claim_timing_at(&claim.state, now).active,
            });
        }
        if is_actionable_kind(&kind) && !is_consumed(events, &name) {
            holdings.unresolved.push(HeldArtifact {
                open_questions: unanswered_questions(events, &name).len(),
                file: name,
                kind,
            });
        }
    }
    Ok(holdings)
}

/// Retire this journal's registration, recording `reason`.
///
/// Unresolved artifacts refuse it unless `archive_unresolved` moves each to the
/// cold archive first, shelved as unresolved with the reason as its note.
/// Unfinished storage work and active claims refuse it either way. The final
/// check and the `retired` binding share the events lock, so an artifact filed
/// while the retirement runs refuses it rather than being stranded. Returns
/// the artifacts archived.
pub(crate) fn retire_registration(
    ctx: &Ctx,
    dir: &Path,
    anchor: &str,
    reason: &str,
    archive_unresolved: bool,
) -> Result<Vec<String>> {
    let _transition = lock_journal_transition(dir)?;
    let holdings = artifact_holdings(dir, &read_events(dir)?)?;
    refuse_retirement(&holdings, archive_unresolved)?;
    let mut archived = Vec::new();
    if archive_unresolved {
        let events = read_events(dir)?;
        for held in &holdings.unresolved {
            let acknowledged: Vec<String> = open_artifact_claims(&events, &held.file)
                .into_iter()
                .map(|claim| claim.state.claim_id)
                .collect();
            archive_stored(ctx, dir, &held.file, Some(reason), &acknowledged, true)
                .with_context(|| format!("cannot archive {}", held.file))?;
            archived.push(held.file.clone());
        }
    }
    let _events = lock_journal_events(dir)?;
    let holdings = artifact_holdings(dir, &read_events(dir)?)?;
    refuse_retirement(&holdings, false)
        .context("the journal changed while it was being retired")?;
    if Path::new(anchor).is_dir() {
        bail!("the anchor {anchor} exists; its registration cannot be retired");
    }
    let (harness, session) = identity(ctx);
    write_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "retired".to_string(),
            anchor: anchor.to_string(),
            previous_anchor: None,
            harness,
            session,
            reason: Some(reason.to_string()),
        },
    )?;
    Ok(archived)
}

fn refuse_retirement(holdings: &JournalHoldings, archive_unresolved: bool) -> Result<()> {
    if !holdings.pending.is_empty() {
        bail!(
            "unfinished transitions or storage moves: {}; finish them first (arc journal doctor names each)",
            holdings.pending.join(", ")
        );
    }
    let active: Vec<String> = holdings
        .active_claims()
        .map(|claim| format!("{} on {} ({})", claim.claim_id, claim.file, claim.actor))
        .collect();
    if !active.is_empty() {
        bail!("active claims: {}", active.join(", "));
    }
    if !archive_unresolved && !holdings.unresolved.is_empty() {
        let files: Vec<&str> = holdings
            .unresolved
            .iter()
            .map(|held| held.file.as_str())
            .collect();
        bail!(
            "unresolved artifacts: {}; resolve them, or pass --archive-unresolved to shelve them with the retirement",
            files.join(", ")
        );
    }
    Ok(())
}

/// End a retirement, recording `reason`. Archived artifacts stay archived;
/// `journal unarchive` brings each back from the project's checkout.
pub(crate) fn restore_registration(ctx: &Ctx, dir: &Path, reason: &str) -> Result<String> {
    let _events = lock_journal_events(dir)?;
    let Some(retirement) = registration_retirement(dir)? else {
        bail!("{} is not retired", dir.display());
    };
    let (harness, session) = identity(ctx);
    write_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "restored".to_string(),
            anchor: retirement.anchor.clone(),
            previous_anchor: None,
            harness,
            session,
            reason: Some(reason.to_string()),
        },
    )?;
    Ok(retirement.anchor)
}

/// Record which project this journal belongs to, once, the first time anything
/// is written to it. A journal is addressed by the slugged path of its Git
/// anchor, so moving the project silently starts a fresh one and strands the
/// old — and nothing in the old directory says where it came from. Advisory
/// like the rest of the journal: a failure to record the binding never unwinds
/// the artifact that was the point of the command.
fn ensure_bound(ctx: &Ctx, dir: &Path) -> Result<()> {
    if is_global_dir(dir)? {
        ensure_global_replica(dir)?;
        return Ok(());
    }
    // The question is whether a binding was recorded, not whether a file
    // exists: an empty or unreadable bindings file would otherwise suppress
    // the record forever.
    let recorded = recorded_anchor(dir)?;
    // Only a checkout whose journal this is can state that it owns it. A
    // write naming another journal, as a registration's retirement does from
    // wherever it runs, says nothing about where that journal belongs.
    let Ok(resolution) = resolve(&ctx.cwd) else {
        return Ok(());
    };
    if resolution.directory != dir {
        return Ok(());
    }
    let Some(anchor) = resolution.anchor else {
        return Ok(());
    };
    if resolution.relative_config_prefix {
        match config::load()
            .and_then(|cfg| crate::registry::remember_relative_checkout(&cfg, &anchor))
        {
            Ok(()) => {}
            Err(error) => {
                eprintln!(
                    "warning: could not record relative checkout index for {}: {error:#}",
                    anchor.display()
                );
            }
        }
    }
    // A write from the project re-registers a retired journal.
    let retired = registration_retirement(dir)?.is_some();
    if let Some(recorded) = recorded.as_deref() {
        // Two different paths can slug to one journal directory, because the
        // slug maps `/` and `.` alike. A dead anchor there names a project that
        // is gone while this one resolves to the very same journal, so the
        // record is simply wrong about who owns it.
        //
        // Restating is safe only while there is no history to inherit. arc
        // cannot tell "this project moved between colliding paths" from "a
        // different project of that name was deleted", and in the second case a
        // silent restatement would hand one project another's artifacts. So a
        // journal holding history keeps its dead anchor and is reported as an
        // orphan; adopting it stays `rebind`'s explicit job.
        let stale = !Path::new(recorded).is_dir();
        if !retired && (!stale || recorded == anchor.to_string_lossy() || holds_history(dir)?) {
            return Ok(());
        }
    }
    let (harness, session) = identity(ctx);
    append_binding(
        dir,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "bound".to_string(),
            anchor: anchor.display().to_string(),
            previous_anchor: recorded,
            harness,
            session,
            reason: None,
        },
    )
}

fn append_event(ctx: &Ctx, dir: &Path, event: &JournalEvent) -> Result<()> {
    append_events(ctx, dir, std::slice::from_ref(event))
}

/// Append several journal events atomically as one recoverable journal
/// transaction under `dir`'s event log lock.
fn append_events(ctx: &Ctx, dir: &Path, records: &[JournalEvent]) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    if let Err(error) = ensure_bound(ctx, dir) {
        eprintln!("warning: could not record this journal's project binding: {error:#}");
    }
    write_events(dir, records)
}

/// Register this project, so that opening a change is enough to make it
/// discoverable. The journal root is what enumerates projects, so a repository
/// whose ledger has changes but whose journal was never written would be
/// invisible to every cross-project view — the one place arc's own structure,
/// rather than habit, has to guarantee the project is known.
///
/// Advisory: nothing about opening a change depends on this succeeding, and a
/// journal that already carries a binding is left exactly as it is.
pub(crate) fn register_project(ctx: &Ctx) -> Result<()> {
    let dir = resolve_dir(&ctx.cwd)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create journal dir {}", dir.display()))?;
    ensure_bound(ctx, &dir)
}

fn write_event(dir: &Path, event: &JournalEvent) -> Result<()> {
    write_events(dir, std::slice::from_ref(event))
}

fn write_events(dir: &Path, records: &[JournalEvent]) -> Result<()> {
    let events = lock_journal_events(dir)?;
    write_events_locked(dir, records, &events)
}

fn write_events_locked(
    dir: &Path,
    records: &[JournalEvent],
    _events: &JournalTransitionLock,
) -> Result<()> {
    let basis = event_log_bytes(dir)?;
    check_event_tail(dir, basis.as_bytes())?;
    let mut events = basis.clone();
    for event in records {
        events.push_str(&serde_json::to_string(event)?);
        events.push('\n');
    }
    let pending = ExchangeTransaction {
        bodies: Vec::new(),
        body_bases: Some(Vec::new()),
        attachments: Vec::new(),
        events,
        events_basis: Some(basis),
        receipt: None,
        promotion: None,
    };
    publish_exchange_file(&exchange_pending_path(dir), &serde_json::to_vec(&pending)?)?;
    finish_exchange_transaction(dir)
}

const DEFAULT_LANE_TTL: u64 = 2 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
enum LaneMarker {
    Opened {
        ttl: u64,
        scope: Vec<String>,
        status: Option<String>,
    },
    Renewed {
        ttl: Option<u64>,
        status: Option<String>,
    },
    Closed {
        outcome: String,
        note: Option<String>,
    },
}

fn parse_ttl(value: &str) -> Option<u64> {
    let (number, unit) = value.split_at(value.len().checked_sub(1)?);
    let number: u64 = number.parse().ok()?;
    if number == 0 {
        return None;
    }
    number.checked_mul(match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return None,
    })
}

fn parse_optional_text(rest: &str) -> Option<Option<String>> {
    if rest.is_empty() {
        Some(None)
    } else {
        rest.strip_prefix(": ").map(|text| Some(text.to_string()))
    }
}

fn take_bracketed_ttl(rest: &str) -> Option<(u64, &str)> {
    let rest = rest.strip_prefix('[')?;
    let end = rest.find(']')?;
    let ttl = parse_ttl(&rest[..end])?;
    Some((ttl, &rest[end + 1..]))
}

fn parse_lane_marker(message: &str) -> Option<LaneMarker> {
    if let Some(mut rest) = message.strip_prefix("lane opened") {
        let mut ttl = DEFAULT_LANE_TTL;
        if let Some(after_space) = rest.strip_prefix(' ') {
            if after_space.starts_with('[') {
                (ttl, rest) = take_bracketed_ttl(after_space)?;
            }
        }
        let mut scope = Vec::new();
        if let Some(after_scope) = rest.strip_prefix(" scope=") {
            let (topics, tail) = match after_scope.split_once(": ") {
                Some((topics, status)) => (topics, Some(status)),
                None => (after_scope, None),
            };
            scope = topics.split(',').map(str::to_string).collect();
            if scope.is_empty() || scope.iter().any(|topic| !valid_topic(topic)) {
                return None;
            }
            return Some(LaneMarker::Opened {
                ttl,
                scope,
                status: tail.map(str::to_string),
            });
        }
        return Some(LaneMarker::Opened {
            ttl,
            scope,
            status: parse_optional_text(rest)?,
        });
    }
    if let Some(mut rest) = message.strip_prefix("lane renewed") {
        let mut ttl = None;
        if let Some(after_space) = rest.strip_prefix(' ') {
            if after_space.starts_with('[') {
                let (parsed, tail) = take_bracketed_ttl(after_space)?;
                ttl = Some(parsed);
                rest = tail;
            }
        }
        return Some(LaneMarker::Renewed {
            ttl,
            status: parse_optional_text(rest)?,
        });
    }
    if let Some(rest) = message.strip_prefix("lane closed ") {
        let rest = rest.strip_prefix('[')?;
        let end = rest.find(']')?;
        let outcome = &rest[..end];
        if !["done", "handoff", "abandoned", "expired"].contains(&outcome) {
            return None;
        }
        return Some(LaneMarker::Closed {
            outcome: outcome.to_string(),
            note: parse_optional_text(&rest[end + 1..])?,
        });
    }
    None
}

/// Replay understood events in the order the append lock published them.
/// A journal's replayed events. While the process shares its ledger reads,
/// each journal is projected once and every later read takes a copy.
pub(crate) fn read_events(dir: &Path) -> Result<Vec<JournalEvent>> {
    if !crate::store::shares_reads() {
        return Ok(replay_events(read_understood_records(dir)?));
    }
    let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let projected = PROJECTED.get_or_init(Default::default);
    if let Some(events) = projected
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(events.as_ref().clone());
    }
    let events = std::sync::Arc::new(replay_events(read_understood_records(dir)?));
    projected
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, std::sync::Arc::clone(&events));
    Ok(events.as_ref().clone())
}

type Projected = std::sync::Mutex<HashMap<PathBuf, std::sync::Arc<Vec<JournalEvent>>>>;

static PROJECTED: std::sync::OnceLock<Projected> = std::sync::OnceLock::new();

/// Forget the shared projection of the journal in `dir`.
pub(crate) fn forget_projection(dir: &Path) {
    if let Some(projected) = PROJECTED.get() {
        let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        projected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
    }
}

/// Forget the shared projection of every journal but those `keep` accepts,
/// by canonical directory.
pub(crate) fn retain_projections(keep: impl Fn(&Path) -> bool) {
    if let Some(projected) = PROJECTED.get() {
        projected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|dir, _| keep(dir));
    }
}

/// Forget every shared journal projection: the process wrote.
pub(crate) fn forget_projections() {
    if let Some(projected) = PROJECTED.get() {
        projected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

static PROJECTIONS: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, usize>>> =
    std::sync::OnceLock::new();

/// How many times this process read and parsed one journal's event log, for
/// the journal it read most often.
pub(crate) fn projections() -> usize {
    PROJECTIONS.get().map_or(0, |counts| {
        counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .copied()
            .max()
            .unwrap_or(0)
    })
}

/// Understood physical records include events that state replay rejects.
fn read_understood_records(dir: &Path) -> Result<Vec<JournalEvent>> {
    let _phase = crate::perf::phase("journal");
    crate::perf::count("journal_projections", 1);
    *PROJECTIONS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(dir.to_path_buf())
        .or_default() += 1;
    let mut events = Vec::new();
    let jsonl = dir.join("events.jsonl");
    if jsonl.is_file() {
        let bytes =
            std::fs::read(&jsonl).with_context(|| format!("cannot read {}", jsonl.display()))?;
        check_event_tail(dir, &bytes)?;
        let text =
            String::from_utf8(bytes).with_context(|| format!("cannot read {}", jsonl.display()))?;
        events.extend(text.lines().filter_map(|line| {
            let event: JournalEvent = serde_json::from_str(line).ok()?;
            event.known().then_some(event)
        }));
    }
    Ok(events)
}

fn ensure_no_dangling_ancestor_symlink(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    std::fs::metadata(ancestor).with_context(|| {
                        format!(
                            "dangling or inaccessible symlink {} in local journal path {}",
                            ancestor.display(),
                            path.display()
                        )
                    })?;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => bail!(
                "cannot inspect ancestor {} of local journal path {}: {err}",
                ancestor.display(),
                path.display()
            ),
        }
    }
    Ok(())
}

fn is_recognized_event_name(kind: &str) -> bool {
    matches!(
        kind,
        "log"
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

/// Strictly resolve and read this project's local journal for readiness proof
/// enforcement.
///
/// Returns `Ok(None)` only when the journal directory or its `events.jsonl`
/// genuinely does not exist yet (meaning no progress series exist here).
/// Every resolution failure, dangling parent/leaf symlink, permission error,
/// non-regular event log, torn tail, invalid UTF-8, or malformed JSON /
/// recognized journal event returns `Err(...)` so proof enforcement fails
/// closed rather than silently passing.
pub(crate) fn read_events_for_proof_check(cwd: &Path) -> Result<Option<Vec<JournalEvent>>> {
    if std::env::var_os("ARC_JOURNAL_DIR").is_some_and(|v| v.is_empty()) {
        bail!("cannot resolve local project journal: ARC_JOURNAL_DIR is set but empty");
    }
    let dir = resolve_dir(cwd).context("cannot resolve local project journal")?;
    read_events_strict_in(&dir)
}

/// Strict replay for a local journal whose directory has already been established.
pub(crate) fn read_events_strict_in(dir: &Path) -> Result<Option<Vec<JournalEvent>>> {
    match std::fs::symlink_metadata(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ensure_no_dangling_ancestor_symlink(dir)?;
            return Ok(None);
        }
        Err(err) => bail!(
            "cannot inspect local journal directory {}: {err}",
            dir.display()
        ),
        Ok(_) => {
            let meta = std::fs::metadata(dir).with_context(|| {
                format!("cannot access local journal directory {}", dir.display())
            })?;
            if !meta.is_dir() {
                bail!("local journal path {} is not a directory", dir.display());
            }
        }
    }
    let jsonl = dir.join("events.jsonl");
    match std::fs::symlink_metadata(&jsonl) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ensure_no_dangling_ancestor_symlink(&jsonl)?;
            return Ok(None);
        }
        Err(err) => bail!(
            "cannot inspect local journal event log {}: {err}",
            jsonl.display()
        ),
        Ok(_) => {
            let meta = std::fs::metadata(&jsonl).with_context(|| {
                format!("cannot access local journal event log {}", jsonl.display())
            })?;
            if !meta.is_file() {
                bail!(
                    "local journal event log {} is not a regular file",
                    jsonl.display()
                );
            }
        }
    }
    let bytes =
        std::fs::read(&jsonl).with_context(|| format!("cannot read {}", jsonl.display()))?;
    check_event_tail(dir, &bytes)?;
    let text =
        String::from_utf8(bytes).with_context(|| format!("cannot read {}", jsonl.display()))?;
    let mut events = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line).with_context(|| {
            format!("malformed JSON in {} at line {}", jsonl.display(), idx + 1)
        })?;
        let Some(obj) = value.as_object() else {
            bail!(
                "malformed journal record in {} at line {}: expected JSON object",
                jsonl.display(),
                idx + 1
            );
        };
        let event_name = obj
            .get("event")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let recognized = event_name.as_deref().is_some_and(is_recognized_event_name);
        match serde_json::from_value::<JournalEvent>(value) {
            Ok(event) => {
                if event.known() {
                    events.push(event);
                } else if recognized {
                    bail!(
                        "malformed '{}' journal event in {} at line {}",
                        event.event,
                        jsonl.display(),
                        idx + 1
                    );
                }
            }
            Err(err) if recognized || event_name.is_none() => {
                bail!(
                    "malformed journal event in {} at line {}: {err}",
                    jsonl.display(),
                    idx + 1
                );
            }
            Err(_) => {}
        }
    }
    Ok(Some(replay_events(events)))
}

fn replay_events(events: Vec<JournalEvent>) -> Vec<JournalEvent> {
    let mut machine = QuestionMachine::default();
    events
        .into_iter()
        .filter(|event| machine.accept(event))
        .collect()
}

fn event_message(event: &JournalEvent) -> String {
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

fn render_event(event: &JournalEvent) -> String {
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

/// The facility marker under which artifact claims are recorded. An artifact
/// filed before it can say nothing about whether anybody worked on it; one
/// filed after it, carrying no claim events, was never started.
const ARTIFACT_CLAIM_CAPABILITY: &str = "artifact-claims";

/// The lease a claim takes when the caller names no other, matching the
/// ledger's default so a claim means the same span in either store.
const DEFAULT_ARTIFACT_CLAIM_TTL: u64 = 2 * 60 * 60;

/// One checkpoint recorded against a claim.
#[derive(Clone, Serialize)]
pub(crate) struct ArtifactCheckpoint {
    pub(crate) checkpoint_id: String,
    pub(crate) ts: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) gate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) blocker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) supersedes_checkpoint: Option<String>,
    /// Every checkpoint this one corrects when a takeover names more than
    /// one; the first target is repeated in `supersedes_checkpoint` for
    /// readers that predate this field. Empty on a checkpoint that names one
    /// or none, so its projection is unchanged.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) supersedes_checkpoints: Vec<String>,
    pub(crate) digest: String,
}

/// How a claim stopped being worked.
///
/// Owner closure and effective termination are distinct facts. An owner who
/// releases says why; an artifact consumed, transitioned, or taken up by a
/// change ends every claim on it without anybody declaring an outcome, and
/// inventing one would credit the dead owner with a decision they never made.
#[derive(Clone, Serialize)]
pub(crate) struct ClaimClosure {
    /// The closure the owner declared, when the owner ended it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) outcome: Option<String>,
    /// The lifecycle event that ended it, when something other than the owner
    /// did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ended_by: Option<String>,
    pub(crate) ts: String,
}

/// One claim on one journal artifact.
///
/// The lease itself is a [`ClaimState`], the same value a change claim
/// reduces to, so both are timed by [`state::claim_timing_at`] and neither
/// store carries its own idea of when a lease has run out.
#[derive(Clone, Serialize)]
pub(crate) struct ArtifactClaim {
    pub(crate) file: String,
    #[serde(flatten)]
    pub(crate) state: ClaimState,
    /// The blocker reference as the caller wrote it, beside the typed form
    /// the shared state carries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) blocker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) displaced: Option<DisplacedClaim>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) checkpoints: Vec<ArtifactCheckpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) closure: Option<ClaimClosure>,
}

impl ArtifactClaim {
    pub(crate) fn is_open(&self) -> bool {
        self.closure.is_none()
    }

    /// The checkpoints that remain this claim's answers to what a successor
    /// should read, given the artifact-wide supersessions.
    pub(crate) fn tip_checkpoints<'a>(
        &'a self,
        superseded: &HashSet<String>,
    ) -> Vec<&'a ArtifactCheckpoint> {
        self.checkpoints
            .iter()
            .filter(|checkpoint| !superseded.contains(checkpoint.checkpoint_id.as_str()))
            .collect()
    }
}

/// Every checkpoint on one artifact that a later checkpoint replaces.
///
/// A checkpoint supersedes its claim's earlier checkpoints: ordinary progress
/// moves the continuation forward without a `--supersedes` edge. A named
/// target supersedes across claims, which is how a takeover converges the tip
/// an earlier identity left. Only a named target crosses the claim boundary:
/// two claims' tips stay contested until one of them is named.
fn superseded_checkpoints(claims: &[ArtifactClaim]) -> HashSet<String> {
    let mut superseded = HashSet::new();
    for claim in claims {
        if let Some((_, older)) = claim.checkpoints.split_last() {
            for checkpoint in older {
                superseded.insert(checkpoint.checkpoint_id.clone());
            }
        }
        for checkpoint in &claim.checkpoints {
            if let Some(target) = checkpoint.supersedes_checkpoint.as_deref() {
                superseded.insert(target.to_string());
            }
            for target in &checkpoint.supersedes_checkpoints {
                superseded.insert(target.clone());
            }
        }
    }
    superseded
}

/// Whether an artifact can be picked up, in one word.
///
/// Tier, blockers, and open questions are their own fields elsewhere: folding
/// them in here would make one enum answer several questions at once and
/// none of them legibly.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Availability {
    /// Nobody holds it.
    Available,
    /// The successor lacks complete publication evidence.
    PendingTransition,
    /// Somebody holds a lease that has not run out.
    Occupied,
    /// A lease is held and has run out, so it may be taken over.
    Reclaimable,
    /// The artifact has been consumed; no claim on it can be worked.
    Terminal,
}

/// What the promotion join says about the work an artifact drove.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PromotionState {
    /// Every change this artifact was promoted into has closed. The artifact
    /// itself stays live: an umbrella plan can outlive one promotion, so this
    /// is a reading of the ledger join, not a lifecycle state.
    Closed,
}

impl PromotionState {
    fn label(self) -> &'static str {
        match self {
            Self::Closed => "closed",
        }
    }
}

impl Availability {
    fn label(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::PendingTransition => "pending-transition",
            Self::Occupied => "occupied",
            Self::Reclaimable => "reclaimable",
            Self::Terminal => "terminal",
        }
    }
}

/// What is known about who has worked an artifact.
///
/// An artifact older than the facility is not an artifact nobody worked; it
/// is one whose history was never recorded, and the two must not read alike.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ClaimHistory {
    Unknown,
    NeverStarted,
}

/// The identity a claim event records: whoever the invocation represented,
/// falling back to whoever ran it. A lead claiming for an executor records
/// both, and it is the executor who holds the claim. An event that leaves out
/// any of the three names no holder, so it is no claim.
fn claim_owner(event: &JournalEvent) -> Option<ClaimIdentity> {
    Some(ClaimIdentity {
        actor: event
            .on_behalf_of
            .as_deref()
            .or(event.actor.as_deref())
            .and_then(present)?
            .to_string(),
        harness: event.harness()?.to_string(),
        session: event.session()?.to_string(),
    })
}

/// The actor a claim made by this invocation is held under: the subject it
/// represents, else the declared actor.
fn claim_actor(ctx: &Ctx) -> Option<String> {
    ctx.on_behalf_of.clone().or_else(|| declared_actor(ctx))
}

/// The caller's own claim identity, in the shape ownership is compared in,
/// when all three halves are established.
fn caller_claim_identity(ctx: &Ctx) -> Option<ClaimIdentity> {
    let (harness, session) = identity(ctx);
    Some(ClaimIdentity {
        actor: claim_actor(ctx)?,
        harness: harness?,
        session: session?,
    })
}

/// A blocker reference in the ledger's typed shape. A reference naming an
/// open change is that change; anything else is external to arc, which is
/// what the free text beside it is for.
fn artifact_blocker_ref(raw: &str) -> BlockerRef {
    match raw.split_once(':') {
        Some(("change", change_id)) if !change_id.is_empty() => BlockerRef::Change {
            change_id: change_id.to_string(),
        },
        _ => BlockerRef::External,
    }
}

/// Which lifecycle event ended the claims open on an artifact when it reached
/// one. A change taking the artifact up is named apart from an ordinary
/// consumption because a successor reads them differently: one says the work
/// moved into the ledger, the other says it was disposed of.
fn terminal_kind(event: &JournalEvent) -> Option<&'static str> {
    match event.event.as_str() {
        "consumed" => Some(
            if event.outcome.as_deref() == Some("superseded")
                && event
                    .note
                    .as_deref()
                    .is_some_and(|note| note.starts_with("change "))
            {
                "change-opened"
            } else {
                "consumed"
            },
        ),
        "transition" => Some("transition"),
        "relocated" => Some("relocated"),
        "archived" | "storage-completed"
            if event.outcome.as_deref() == Some("unresolved")
                && event
                    .storage_operation
                    .as_deref()
                    .is_none_or(|op| op == "archive") =>
        {
            Some("archived")
        }
        _ => None,
    }
}

/// Every claim recorded on one artifact, oldest first.
///
/// Only events naming a claim's exact ID move it: an unrelated write by the
/// same session is not evidence that the work is still being done, and
/// treating it as activity is how an abandoned lease stays live forever.
fn artifact_claims(events: &[JournalEvent], file: &str) -> Vec<ArtifactClaim> {
    let mut claims: Vec<ArtifactClaim> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    // Only an event naming the artifact, or superseding it, acts on its
    // claims. That test is cheap, so it runs before the full validity check.
    let addressed = |event: &&JournalEvent| {
        event.file.as_deref() == Some(file) || event.supersedes.as_deref() == Some(file)
    };
    for event in events
        .iter()
        .filter(addressed)
        .filter(|event| event.known())
    {
        let Some(timestamp) = event.timestamp() else {
            continue;
        };
        // A terminal event ends every claim still open at that point, and is
        // not addressed to any one of them.
        if let Some(kind) = terminal_kind(event) {
            for claim in claims.iter_mut().filter(|claim| claim.is_open()) {
                claim.closure = Some(ClaimClosure {
                    outcome: None,
                    ended_by: Some(kind.to_string()),
                    ts: event.ts.clone(),
                });
            }
            continue;
        }
        if event.file.as_deref() != Some(file) {
            continue;
        }
        let Some(claim_id) = event.claim_id.as_deref() else {
            continue;
        };
        if event.event == "claim-set" {
            let Some(owner) = claim_owner(event) else {
                continue;
            };
            // A displaced claim ends here. Nothing else would close it, and a
            // lease nobody can renew that still reads as held would occupy the
            // artifact forever.
            if let Some(displaced) = &event.displaced {
                if let Some(previous) = index
                    .get(&displaced.claim_id)
                    .copied()
                    .and_then(|at| claims.get_mut(at))
                    .filter(|claim| claim.is_open())
                {
                    previous.closure = Some(ClaimClosure {
                        outcome: None,
                        ended_by: Some("displaced".to_string()),
                        ts: event.ts.clone(),
                    });
                }
            }
            index.insert(claim_id.to_string(), claims.len());
            claims.push(ArtifactClaim {
                file: file.to_string(),
                state: ClaimState {
                    claim_id: claim_id.to_string(),
                    owner,
                    ttl_seconds: event.ttl_seconds.unwrap_or(DEFAULT_ARTIFACT_CLAIM_TTL),
                    // Artifact work is not staged against per-stage budgets:
                    // its lease is the whole of what expires.
                    stage_budgets: std::collections::BTreeMap::new(),
                    claimed_at: timestamp,
                    last_activity_at: timestamp,
                    progress: None,
                    // The artifact claim records its displacement in its own
                    // field, beside the lease rather than inside it.
                    displaced: None,
                },
                blocker: None,
                displaced: event.displaced.clone(),
                checkpoints: Vec::new(),
                closure: None,
            });
            continue;
        }
        let Some(claim) = index
            .get(claim_id)
            .copied()
            .and_then(|at| claims.get_mut(at))
            .filter(|claim| claim.is_open())
        else {
            continue;
        };
        if claim_owner(event).as_ref() != Some(&claim.state.owner) {
            continue;
        }
        match event.event.as_str() {
            "claim-renewed" => {
                if let Some(ttl) = event.ttl_seconds {
                    claim.state.ttl_seconds = ttl;
                }
                claim.state.last_activity_at = claim.state.last_activity_at.max(timestamp);
            }
            "claim-stage" => {
                let Some(stage) = event.stage.as_deref().and_then(parse_claim_stage) else {
                    continue;
                };
                claim.blocker = event.blocker.clone();
                claim.state.progress = Some(StageProgress {
                    stage,
                    note: event.note.clone(),
                    blocker: event.blocker.as_deref().map(artifact_blocker_ref),
                    changed_at: timestamp,
                });
                claim.state.last_activity_at = claim.state.last_activity_at.max(timestamp);
            }
            "checkpoint" => {
                claim.checkpoints.push(ArtifactCheckpoint {
                    checkpoint_id: event.checkpoint_id.clone().unwrap_or_default(),
                    ts: event.ts.clone(),
                    next: event.next.clone(),
                    gate: event.gate.clone(),
                    blocker: event.blocker.clone(),
                    supersedes_checkpoint: event.supersedes_checkpoint.clone(),
                    supersedes_checkpoints: event
                        .supersedes_checkpoints
                        .clone()
                        .unwrap_or_default(),
                    digest: event.digest.clone().unwrap_or_default(),
                });
                claim.state.last_activity_at = claim.state.last_activity_at.max(timestamp);
            }
            "claim-released" => {
                claim.closure = Some(ClaimClosure {
                    outcome: event.outcome.clone(),
                    ended_by: None,
                    ts: event.ts.clone(),
                });
            }
            _ => {}
        }
    }
    claims
}

/// The claims on an artifact that nothing has ended, oldest first.
pub(crate) fn open_artifact_claims(events: &[JournalEvent], file: &str) -> Vec<ArtifactClaim> {
    artifact_claims(events, file)
        .into_iter()
        .filter(ArtifactClaim::is_open)
        .collect()
}

/// The active advisory claim on `file` at `now`, when one is live.
pub(crate) fn active_artifact_claim(
    events: &[JournalEvent],
    file: &str,
    now: DateTime<Utc>,
) -> Option<ActiveArtifactClaim> {
    if is_consumed(events, file) {
        return None;
    }
    open_artifact_claims(events, file)
        .into_iter()
        .rev()
        .find_map(|claim| {
            let timing = state::claim_timing_at(&claim.state, now);
            timing.active.then(|| ActiveArtifactClaim {
                owner: format!(
                    "{} via {}",
                    claim.state.owner.actor, claim.state.owner.harness
                ),
                at: claim
                    .state
                    .claimed_at
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                expires_at: timing.expires_at,
            })
        })
}

fn pending_transition(dir: &Path, events: &[JournalEvent], file: &str) -> bool {
    if relocation(events, file).is_some() {
        return false;
    }
    events.iter().any(|event| {
        event.event == "transition"
            && event.file.as_deref() == Some(file)
            && !event.creates_artifact(dir, events)
    })
}

/// A successor whose publication evidence is incomplete is not live work:
/// promoting, converting, or claiming it would carry partial bytes forward.
/// Its source transition is what completes it.
fn refuse_pending_successor(dir: &Path, events: &[JournalEvent], file: &str) -> Result<()> {
    if pending_transition(dir, events, file) {
        bail!("{file} is a pending transition without complete publication evidence; retry its source transition before promotion");
    }
    Ok(())
}

/// Whether an artifact can be picked up, and what is known about who has.
fn artifact_availability(
    events: &[JournalEvent],
    file: &str,
    claims: &[ArtifactClaim],
    now: DateTime<Utc>,
) -> (Availability, Option<ClaimHistory>) {
    if is_consumed(events, file) {
        return (Availability::Terminal, None);
    }
    let open: Vec<&ArtifactClaim> = claims.iter().filter(|claim| claim.is_open()).collect();
    if open
        .iter()
        .any(|claim| state::claim_timing_at(&claim.state, now).active)
    {
        return (Availability::Occupied, None);
    }
    if !open.is_empty() {
        return (Availability::Reclaimable, None);
    }
    // Nothing holds it. Whether that means nobody ever worked it depends on
    // whether this journal was recording claims when the artifact was filed.
    let history = if claims.is_empty() {
        Some(match claim_history_covered(events, file) {
            true => ClaimHistory::NeverStarted,
            false => ClaimHistory::Unknown,
        })
    } else {
        None
    };
    (Availability::Available, history)
}

/// Whether claim history for this artifact is knowable: the facility marker
/// must stand before the write that filed it.
fn claim_history_covered(events: &[JournalEvent], file: &str) -> bool {
    let Some(marker) = capability(events, ARTIFACT_CLAIM_CAPABILITY) else {
        return false;
    };
    events
        .iter()
        .position(|event| event.file.as_deref() == Some(file))
        .is_some_and(|filed| marker.position < filed)
}

/// How a claim reads in a queue row: the ledger's own words, so a reader
/// moving between a change and an artifact is never asked which vocabulary
/// this one uses.
fn claim_condition(claim: &ArtifactClaim, now: DateTime<Utc>) -> &'static str {
    let timing = state::claim_timing_at(&claim.state, now);
    if timing.expired {
        "expired"
    } else if timing.stale {
        "stale"
    } else {
        "active"
    }
}

/// `[claimed by <actor> via <harness>: <condition>]` for every claim still
/// open on a row. Lanes render beside these and are never converted into
/// them: a lane is occupancy of a topic, a claim is occupancy of a file.
fn render_artifact_claims(claims: &[ArtifactClaim], now: DateTime<Utc>) -> String {
    claims
        .iter()
        .filter(|claim| claim.is_open())
        .map(|claim| {
            format!(
                " [claimed by {} via {}: {}]",
                claim.state.owner.actor,
                claim.state.owner.harness,
                claim_condition(claim, now)
            )
        })
        .collect()
}

/// The first claim on an artifact whose lease has run out, if any has.
///
/// A stalled claim, or the next lease expiry a watch must check. An artifact
/// with no claim has not stalled: there is nobody to stop hearing from.
pub(crate) fn artifact_claim_watch(
    ctx: &Ctx,
    file: &str,
) -> Result<(Option<String>, Option<DateTime<Utc>>)> {
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let now = Utc::now();
    let mut expires = None;
    for claim in open_artifact_claims(&events, file) {
        let timing = state::claim_timing_at(&claim.state, now);
        if !timing.active {
            return Ok((Some(claim.state.claim_id), None));
        }
        expires = Some(expires.map_or(timing.expires_at, |held: DateTime<Utc>| {
            held.min(timing.expires_at)
        }));
    }
    Ok((None, expires))
}

/// What a successor needs in order to pick up an artifact somebody left.
#[derive(Serialize)]
struct ArtifactRescue {
    file: String,
    heading: Option<String>,
    availability: Availability,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_history: Option<ClaimHistory>,
    claims: Vec<ArtifactClaim>,
}

/// Report where work on an artifact stopped, and optionally take it over.
///
/// The reading list is the tip checkpoints: the newest ones no later
/// checkpoint corrects. A superseded checkpoint stays in the record, because
/// a direction that was reversed is evidence about the one that replaced it.
pub fn rescue_artifact(ctx: &Ctx, file: &str, json: bool, take: bool) -> Result<i32> {
    if take {
        // Rescue recovers work somebody else abandoned. An unclaimed artifact
        // is taken with `claim`, and a live claim is not abandoned: taking
        // either here would let `rescue` acquire work nobody had left.
        let context = claim_context(ctx, file)?;
        let owner = require_claim_identity(ctx)?;
        let now = Utc::now();
        if !open_artifact_claims(&context.events, file)
            .iter()
            .any(|claim| {
                claim.state.owner != owner && !state::claim_timing_at(&claim.state, now).active
            })
        {
            eprintln!(
                "rescue --take requires a claim owned by another identity whose lease has run out"
            );
            return Ok(8);
        }
        let code = claim_artifact(ctx, file, None, true, None)?;
        if code != 0 {
            return Ok(code);
        }
    }
    let context = claim_context(ctx, file)?;
    let events = read_events(&context.dir)?;
    let now = Utc::now();
    let claims = artifact_claims(&events, file);
    let (availability, claim_history) = artifact_availability(&events, file, &claims, now);
    let report = ArtifactRescue {
        heading: amended_heading(&events, &context.dir, file),
        availability,
        claim_history,
        claims,
        file: file.to_string(),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }
    println!("artifact: {}", report.file);
    if let Some(heading) = &report.heading {
        println!("heading: {heading}");
    }
    println!("availability: {}", report.availability.label());
    if let Some(history) = &report.claim_history {
        println!(
            "history: {}",
            match history {
                ClaimHistory::Unknown => "unknown (filed before claims were recorded)",
                ClaimHistory::NeverStarted => "never-started",
            }
        );
    }
    println!("claims:");
    if report.claims.is_empty() {
        println!("  (none)");
    }
    let superseded = superseded_checkpoints(&report.claims);
    for claim in &report.claims {
        let condition = match &claim.closure {
            Some(closure) => closure
                .outcome
                .clone()
                .or_else(|| closure.ended_by.clone())
                .unwrap_or_else(|| "ended".to_string()),
            None => claim_condition(claim, now).to_string(),
        };
        println!(
            "  {}  {} via {} {}  {}",
            claim.state.claim_id,
            claim.state.owner.actor,
            claim.state.owner.harness,
            claim.state.owner.session,
            condition
        );
        if let Some(progress) = &claim.state.progress {
            println!("    stage: {}", progress.stage.as_str());
            if let Some(note) = &progress.note {
                println!("    note: {note}");
            }
        }
        if let Some(blocker) = &claim.blocker {
            println!("    blocker: {blocker}");
        }
        for checkpoint in claim.tip_checkpoints(&superseded) {
            println!("    checkpoint {}:", checkpoint.checkpoint_id);
            for (label, value) in [
                ("next", &checkpoint.next),
                ("gate", &checkpoint.gate),
                ("blocker", &checkpoint.blocker),
            ] {
                if let Some(value) = value {
                    println!("      {label}: {value}");
                }
            }
        }
    }
    Ok(0)
}

/// Refuse a terminal operation that would end work nobody said they were
/// ending.
///
/// Consumption, a kind change, and a change opening all stop the work on an
/// artifact whether or not its holder is watching. Naming each claim is the
/// caller saying they know what they are ending; a lease that has run out
/// needs the acknowledgment just the same, because the claim being dead is a
/// fact about the clock rather than its holder's consent.
fn ensure_claims_acknowledged(
    events: &[JournalEvent],
    file: &str,
    acknowledged: &[String],
    verb: &str,
) -> Result<()> {
    let open = open_artifact_claims(events, file);
    let unacknowledged: Vec<&ArtifactClaim> = open
        .iter()
        .filter(|claim| !acknowledged.iter().any(|id| id == &claim.state.claim_id))
        .collect();
    if unacknowledged.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    let listed = unacknowledged
        .iter()
        .map(|claim| {
            format!(
                "{} ({} via {}, {})",
                claim.state.claim_id,
                claim.state.owner.actor,
                claim.state.owner.harness,
                claim_condition(claim, now)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    bail!(
        "{file} carries {} open claim{}: {listed}\n\
         tip: {verb} it with --acknowledge-claim <id> for each, which ends them \
         without inventing an outcome their owners never declared",
        unacknowledged.len(),
        if unacknowledged.len() == 1 { "" } else { "s" },
    )
}

/// The artifact a subject positional names, when it names one.
///
/// A bare `.md` filename held by the current journal names an artifact.
/// A filename held only by other known journals is refused with its owners.
/// Change IDs cannot contain a dot, so the namespaces cannot collide.
pub(crate) fn artifact_subject(cwd: &Path, reference: &str) -> Result<Option<String>> {
    if !reference.ends_with(".md") || reference.contains(['/', '\\']) {
        return Ok(None);
    }
    let Ok(dir) = resolve_dir(cwd) else {
        return Ok(None);
    };
    if dir.join(reference).is_file() {
        return Ok(Some(reference.to_string()));
    }
    // Another journal that holds the file, or a search that could not say
    // whether one does, is a refusal; only a clean search that finds nothing
    // leaves the subject to name something else.
    if !journals_holding(&dir, reference).is_ok_and(|holders| holders.is_empty()) {
        return Err(missing_write_target(&dir, reference));
    }
    Ok(None)
}

/// The caller's identity, refused unless every half was declared.
///
/// Ownership is compared on all three, so a claim recorded under a fallback
/// would be a lease nobody can prove they hold and anybody can appear to.
fn require_claim_identity(ctx: &Ctx) -> Result<ClaimIdentity> {
    let (harness, session) = identity(ctx);
    let Some(actor) = claim_actor(ctx) else {
        bail!("claiming an artifact requires a declared actor (ARC_ACTOR or --actor)");
    };
    let Some(harness) = harness else {
        bail!("claiming an artifact requires a declared harness (ARC_HARNESS or --harness)");
    };
    let Some(session) = session else {
        bail!("claiming an artifact requires a declared session (ARC_SESSION or --session)");
    };
    Ok(ClaimIdentity {
        actor,
        harness,
        session,
    })
}

fn print_artifact_claim_conflict(message: &str, claim: &ArtifactClaim, now: DateTime<Utc>) {
    let timing = state::claim_timing_at(&claim.state, now);
    eprintln!(
        "claim conflict: {message}; claim={} owner={} harness={} session={} expires={}",
        claim.state.claim_id,
        claim.state.owner.actor,
        claim.state.owner.harness,
        claim.state.owner.session,
        timing.expires_at
    );
}

fn new_claim_id() -> String {
    format!(
        "claim-{}",
        ulid::Ulid::new().to_string().to_ascii_lowercase()
    )
}

fn new_checkpoint_id() -> String {
    format!("cp-{}", ulid::Ulid::new().to_string().to_ascii_lowercase())
}

/// Refuse to work an artifact that has been disposed of.
fn refuse_if_consumed(events: &[JournalEvent], file: &str) -> Result<()> {
    if let Some(outcome) = consumption(events, file) {
        bail!("{file} was consumed [{outcome}]; work on it ended with the artifact");
    }
    Ok(())
}

/// Everything a claim command needs about an artifact, read under the lock.
struct ClaimContext {
    dir: PathBuf,
    anchor: Option<PathBuf>,
    topic: String,
    events: Vec<JournalEvent>,
}

fn claim_context(ctx: &Ctx, file: &str) -> Result<ClaimContext> {
    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory.clone();
    let Some((_, topic, _)) = parse_artifact_name(file) else {
        bail!("{file:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if !dir.join(file).is_file() {
        return Err(missing_write_target(&dir, file));
    }
    let events = read_events(&dir)?;
    ensure_storage_settled(&dir, &events, file)?;
    refuse_pending_successor(&dir, &events, file)?;
    Ok(ClaimContext {
        dir,
        anchor: resolution.anchor,
        topic,
        events,
    })
}

/// Acquire, renew, or take over the claim on a journal artifact.
///
/// The rule is the ledger's, read against a lease with no stage budgets: a
/// live claim held by somebody else is refused unless the caller states why
/// the lease is being cut short, and one whose lease has run out is displaced
/// only when the caller says so. Silence would let a second worker start on
/// an artifact whose owner is still writing.
pub fn claim_artifact(
    ctx: &Ctx,
    file: &str,
    ttl: Option<&str>,
    takeover: bool,
    because: Option<&str>,
) -> Result<i32> {
    let owner = require_claim_identity(ctx)?;
    let ttl_seconds = ttl
        .map(crate::commands::parse_duration)
        .transpose()?
        .unwrap_or(DEFAULT_ARTIFACT_CLAIM_TTL);
    let context = claim_context(ctx, file)?;
    let _lock = lock_journal_transition(&context.dir)?;
    let events = read_events(&context.dir)?;
    refuse_if_consumed(&events, file)?;
    let now = Utc::now();
    let open = open_artifact_claims(&events, file);

    // Renewing in place keeps the claim ID stable, so every checkpoint and
    // stage already filed under it stays attached to the work it describes.
    if let Some(mine) = open.iter().find(|claim| {
        claim.state.owner == owner && state::claim_timing_at(&claim.state, now).active
    }) {
        let mut event = JournalEvent::base(ctx, now, &context.topic, "claim-renewed");
        event.file = Some(file.to_string());
        event.claim_id = Some(mine.state.claim_id.clone());
        event.ttl_seconds = ttl.is_some().then_some(ttl_seconds);
        append_event(ctx, &context.dir, &event)?;
        println!("renewed: {file} claim {}", mine.state.claim_id);
        return Ok(0);
    }

    let mut displaced = None;
    for existing in &open {
        let timing = state::claim_timing_at(&existing.state, now);
        if timing.active && existing.state.owner != owner && !(takeover && because.is_some()) {
            // A live lease is protected, and a stated reason is the whole of
            // what lifts the protection: arc records the text and checks none
            // of it, because the evidence that a worker died lives outside
            // the journal.
            print_artifact_claim_conflict("claim is already held", existing, now);
            eprintln!("--takeover is unavailable because the claim has not expired");
            eprintln!(
                "--takeover --because <reason> displaces it and records the reason, \
                 such as agent-status-absent or delegate-exit:<handle>"
            );
            return Ok(8);
        }
        if existing.state.owner != owner && !takeover {
            print_artifact_claim_conflict("claim has expired", existing, now);
            eprintln!("--takeover would displace this expired claim");
            return Ok(8);
        }
        displaced = Some(DisplacedClaim {
            claim_id: existing.state.claim_id.clone(),
            actor: existing.state.owner.actor.clone(),
            harness: existing.state.owner.harness.clone(),
            session: existing.state.owner.session.clone(),
            stage: timing.stage,
            reason: because.map(str::to_string),
        });
    }

    // The marker carries this write's own timestamp so it sorts before the
    // claim it covers: events are ordered by stamp with file position as the
    // tiebreak, and a later stamp would place the marker after the entry it
    // must precede.
    ensure_capability(
        ctx,
        &context.dir,
        now,
        context.anchor.as_deref(),
        &events,
        ARTIFACT_CLAIM_CAPABILITY,
    )?;
    let claim_id = new_claim_id();
    let mut event = JournalEvent::base(ctx, now, &context.topic, "claim-set");
    event.file = Some(file.to_string());
    event.claim_id = Some(claim_id.clone());
    event.ttl_seconds = Some(ttl_seconds);
    event.displaced = displaced.clone();
    append_event(ctx, &context.dir, &event)?;
    if let Some(displaced) = &displaced {
        println!(
            "displaced: claim={} owner={} harness={} session={} stage={}",
            displaced.claim_id,
            displaced.actor,
            displaced.harness,
            displaced.session,
            displaced.stage
        );
        if let Some(reason) = &displaced.reason {
            println!("displaced before its budget: {reason}");
        }
    }
    println!("claimed: {file} for {ttl_seconds}s");
    println!("claim: {claim_id}");
    Ok(0)
}

/// End the caller's own claim, saying how the work stopped.
///
/// Only the holder closes a claim. Another session's lease is taken over
/// rather than closed on its behalf: a release records an owner's decision,
/// and nobody else is in a position to make it.
pub fn release_artifact_claim(ctx: &Ctx, file: &str, outcome: &str) -> Result<i32> {
    let owner = require_claim_identity(ctx)?;
    let context = claim_context(ctx, file)?;
    let _lock = lock_journal_transition(&context.dir)?;
    let events = read_events(&context.dir)?;
    let open = open_artifact_claims(&events, file);
    let Some(mine) = open.iter().rev().find(|claim| claim.state.owner == owner) else {
        eprintln!("claim conflict: {file} has no open claim held by this identity");
        return Ok(8);
    };
    let mut event = JournalEvent::base(ctx, Utc::now(), &context.topic, "claim-released");
    event.file = Some(file.to_string());
    event.claim_id = Some(mine.state.claim_id.clone());
    event.outcome = Some(outcome.to_string());
    append_event(ctx, &context.dir, &event)?;
    println!("claim released: {file} [{outcome}]");
    println!("claim: {}", mine.state.claim_id);
    Ok(0)
}

/// Record typed progress against an owned claim on an artifact.
pub fn stage_artifact(
    ctx: &Ctx,
    file: &str,
    stage: ClaimStage,
    note: Option<String>,
    blocker: Option<String>,
    claim_if_needed: bool,
) -> Result<i32> {
    let note = note.filter(|note| !note.trim().is_empty());
    if stage == ClaimStage::BlockedOn && note.is_none() {
        bail!("blocked-on requires a nonempty --note");
    }
    if stage == ClaimStage::BlockedOn && blocker.is_none() {
        bail!("blocked-on requires --blocker");
    }
    if stage != ClaimStage::BlockedOn && blocker.is_some() {
        bail!("--blocker is only valid with blocked-on");
    }
    let owner = require_claim_identity(ctx)?;
    let context = claim_context(ctx, file)?;
    if claim_if_needed {
        let now = Utc::now();
        let held = open_artifact_claims(&context.events, file)
            .into_iter()
            .any(|claim| {
                claim.state.owner == owner && state::claim_timing_at(&claim.state, now).active
            });
        if !held {
            let code = claim_artifact(ctx, file, None, false, None)?;
            if code != 0 {
                return Ok(code);
            }
        }
    }
    let _lock = lock_journal_transition(&context.dir)?;
    let events = read_events(&context.dir)?;
    refuse_if_consumed(&events, file)?;
    let now = Utc::now();
    let open = open_artifact_claims(&events, file);
    let Some(mine) = open.iter().rev().find(|claim| claim.state.owner == owner) else {
        eprintln!("claim conflict: {file} has no claim held by this identity");
        return Ok(8);
    };
    if !state::claim_timing_at(&mine.state, now).active {
        print_artifact_claim_conflict("claim is expired", mine, now);
        return Ok(8);
    }
    let mut event = JournalEvent::base(ctx, now, &context.topic, "claim-stage");
    event.file = Some(file.to_string());
    event.claim_id = Some(mine.state.claim_id.clone());
    event.stage = Some(stage.as_str().to_string());
    event.note = note;
    event.blocker = blocker;
    append_event(ctx, &context.dir, &event)?;
    println!("stage: {} on {file}", stage.as_str());
    Ok(0)
}

/// Append a work checkpoint to a claimed artifact.
///
/// The block is the semantic half and the event is the structured one; the
/// digest binds them, so a reader can tell a checkpoint that still says what
/// it said from one whose prose has been rewritten underneath. A correction
/// is another checkpoint naming the one it supersedes, because a reader who
/// cannot see that a direction was contested cannot judge either.
#[allow(clippy::too_many_arguments)]
pub fn checkpoint(
    ctx: &Ctx,
    file: &str,
    body_file: &str,
    next: Option<&str>,
    gate: Option<&str>,
    blocker: Option<&str>,
    supersedes: &[String],
    attach: &[PathBuf],
) -> Result<i32> {
    let owner = require_claim_identity(ctx)?;
    let context = claim_context(ctx, file)?;
    let scanner = privacy_scanner_for_journal(ctx, &context.dir);
    let loaded_attachments = attachments::load_sources(attach, &scanner)?;
    let body = attachments::append_markdown_references(
        &read_body_verbatim(body_file)?,
        &loaded_attachments,
    );
    let _lock = lock_journal_transition(&context.dir)?;
    let context = claim_context(ctx, file)?;
    let events = read_events(&context.dir)?;
    refuse_if_consumed(&events, file)?;
    let now = Utc::now();
    let claims = artifact_claims(&events, file);
    let Some(mine) = claims
        .iter()
        .rev()
        .find(|claim| claim.is_open() && claim.state.owner == owner)
    else {
        bail!(
            "a checkpoint records progress on a claim; take one with \
             `arc claim {file}` before writing it"
        );
    };
    if !state::claim_timing_at(&mine.state, now).active {
        print_artifact_claim_conflict("claim is expired", mine, now);
        return Ok(8);
    }
    let mut targets: Vec<String> = Vec::new();
    for target in supersedes {
        if !targets.contains(target) {
            targets.push(target.clone());
        }
    }
    for target in &targets {
        if !claims
            .iter()
            .flat_map(|claim| claim.checkpoints.iter())
            .any(|checkpoint| &checkpoint.checkpoint_id == target)
        {
            bail!("no checkpoint {target} on {file}");
        }
    }
    for att in &loaded_attachments {
        attachments::store_bytes(&context.dir, &att.id, &att.bytes, None, None)?;
    }
    let checkpoint_id = new_checkpoint_id();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let heading = format!(
        "### Work checkpoint {checkpoint_id} ({} via {}, {ts})",
        owner.actor, owner.harness
    );
    let path = context.dir.join(file);
    let block = block_bytes(&heading, &body);
    append_block(&path, &heading, &body)?;

    let mut event = JournalEvent::base(ctx, now, &context.topic, "checkpoint");
    event.file = Some(file.to_string());
    event.claim_id = Some(mine.state.claim_id.clone());
    event.checkpoint_id = Some(checkpoint_id.clone());
    event.next = next.map(str::to_string);
    event.gate = gate.map(str::to_string);
    event.blocker = blocker.map(str::to_string);
    event.supersedes_checkpoint = targets.first().cloned();
    event.supersedes_checkpoints = (targets.len() > 1).then_some(targets);
    event.digest = Some(format!("sha256:{}", hex::encode(Sha256::digest(&block))));
    event.attachments = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    append_event(ctx, &context.dir, &event)?;
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    println!("checkpoint: {checkpoint_id} on {file}");
    println!("{}", path.display());
    Ok(0)
}

/// Who holds a lane. Session strings are minted by each harness independently,
/// so two harnesses can present the same one; the harness is therefore part of
/// the identity rather than a label beside it. Activity, renewal, closure,
/// takeover, and the one-lane-per-owner rule all key on the pair.
#[derive(Clone, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct LaneOwner {
    #[serde(rename = "owner_harness")]
    pub(crate) harness: String,
    #[serde(rename = "owner_session")]
    pub(crate) session: String,
}

impl std::fmt::Display for LaneOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.harness, self.session)
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct LaneEntry {
    pub(crate) topic: String,
    #[serde(flatten)]
    pub(crate) owner: LaneOwner,
    pub(crate) state: String,
    pub(crate) opened_at: String,
    pub(crate) last_activity: String,
    pub(crate) ttl_seconds: u64,
    pub(crate) scope: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) item: Option<LaneItem>,
    pub(crate) status: Option<String>,
    #[serde(skip)]
    pub(crate) opening: usize,
    #[serde(skip)]
    opened_time: DateTime<Utc>,
    #[serde(skip)]
    last_activity_time: DateTime<Utc>,
}

impl LaneEntry {
    /// Instant at which this lane becomes stale without renewed activity.
    pub(crate) fn expires_at(&self) -> DateTime<Utc> {
        self.last_activity_time + chrono::Duration::seconds(self.ttl_seconds as i64)
    }
}

/// Live lanes currently open in `events` at `now`.
pub(crate) fn live_lanes_in(events: &[JournalEvent], now: DateTime<Utc>) -> Vec<LaneEntry> {
    lanes_from_journal(events, now)
        .into_iter()
        .filter(|lane| lane.state == "live")
        .collect()
}

pub(crate) fn lanes_from_journal(events: &[JournalEvent], now: DateTime<Utc>) -> Vec<LaneEntry> {
    struct ActiveLane {
        opening: usize,
        topic: String,
        owner: LaneOwner,
        opened_time: DateTime<Utc>,
        ttl_seconds: u64,
        scope: Vec<String>,
        item: Option<LaneItem>,
        status: Option<String>,
    }

    let mut last_activity: HashMap<LaneOwner, DateTime<Utc>> = HashMap::new();
    let mut active: HashMap<String, ActiveLane> = HashMap::new();
    for (opening, event) in events.iter().enumerate() {
        if let (Some(owner), Some(timestamp)) = (event_owner(event), event.timestamp()) {
            last_activity
                .entry(owner)
                .and_modify(|latest| *latest = (*latest).max(timestamp))
                .or_insert(timestamp);
        }
        if !event.known() {
            continue;
        }
        let marker = match event.event.as_str() {
            "lane-opened" => Some(LaneMarker::Opened {
                ttl: event.ttl_seconds.unwrap_or(DEFAULT_LANE_TTL),
                scope: event.scope.clone().unwrap_or_default(),
                status: event.status.clone(),
            }),
            "lane-renewed" => Some(LaneMarker::Renewed {
                ttl: event.ttl_seconds,
                status: event.status.clone(),
            }),
            "lane-closed" => Some(LaneMarker::Closed {
                outcome: event.outcome.clone().unwrap_or_default(),
                note: event.note.clone(),
            }),
            _ => None,
        };
        let Some(marker) = marker else {
            continue;
        };
        let Some(timestamp) = event.timestamp() else {
            continue;
        };
        match marker {
            LaneMarker::Opened { ttl, scope, status } => {
                let Some(owner) = event_owner(event) else {
                    continue;
                };
                active.retain(|_, lane| lane.owner != owner);
                active.insert(
                    event.topic.clone(),
                    ActiveLane {
                        opening,
                        topic: event.topic.clone(),
                        owner,
                        opened_time: timestamp,
                        ttl_seconds: ttl,
                        scope,
                        item: event.lane_item.clone(),
                        status,
                    },
                );
            }
            LaneMarker::Renewed { ttl, status } => {
                if let Some(lane) = active.get_mut(&event.topic) {
                    if event_owner(event).as_ref() != Some(&lane.owner) {
                        continue;
                    }
                    if let Some(ttl) = ttl {
                        lane.ttl_seconds = ttl;
                    }
                    if status.is_some() {
                        lane.status = status;
                    }
                }
            }
            LaneMarker::Closed { outcome, .. } => {
                if let Some(lane) = active.get(&event.topic) {
                    let activity = last_activity
                        .get(&lane.owner)
                        .copied()
                        .unwrap_or(lane.opened_time);
                    let expired = timestamp
                        .signed_duration_since(activity)
                        .num_seconds()
                        .max(0) as u64
                        >= lane.ttl_seconds;
                    if event_owner(event).as_ref() == Some(&lane.owner)
                        || (outcome == "expired" && expired)
                    {
                        active.remove(&event.topic);
                    }
                }
            }
        }
    }

    let mut lanes: Vec<_> = active
        .into_values()
        .map(|lane| {
            let activity = last_activity
                .get(&lane.owner)
                .copied()
                .unwrap_or(lane.opened_time);
            let elapsed = now.signed_duration_since(activity).num_seconds().max(0) as u64;
            LaneEntry {
                opening: lane.opening,
                topic: lane.topic,
                owner: lane.owner,
                state: if elapsed < lane.ttl_seconds {
                    "live".to_string()
                } else {
                    "stale".to_string()
                },
                opened_at: lane.opened_time.to_rfc3339_opts(SecondsFormat::Secs, true),
                last_activity: activity.to_rfc3339_opts(SecondsFormat::Secs, true),
                ttl_seconds: lane.ttl_seconds,
                scope: lane.scope,
                item: lane.item,
                status: lane.status,
                opened_time: lane.opened_time,
                last_activity_time: activity,
            }
        })
        .collect();
    lanes.sort_by(|a, b| {
        (a.state == "stale")
            .cmp(&(b.state == "stale"))
            .then_with(|| b.opened_time.cmp(&a.opened_time))
    });
    lanes
}

/// Seconds between an artifact's creation stamp (`%Y%m%dT%H%M%SZ`, the leading
/// filename component) and `now`. `None` when the stamp does not parse, so a
/// malformed name degrades to no age rather than a bogus one.
fn artifact_age_seconds(now: DateTime<Utc>, stamp: &str) -> Option<u64> {
    let created = parse_artifact_timestamp(stamp)?;
    Some(now.signed_duration_since(created).num_seconds().max(0) as u64)
}

/// An artifact's filing time, read from the stamp its name carries.
///
/// One parser for every stamp reading in the codebase. The supported forms
/// are the canonical `%Y%m%dT%H%M%SZ` (which the journal itself writes) and
/// the legacy `%Y%m%dT%H%M%S` without a `Z`, which some pre-facility writers
/// produced; both name the same instant for the same digits and UTC is the
/// only zone either has ever meant. A stamp in neither form returns `None`,
/// and every caller treats that as "unknown time", never as a date guessed
/// from the digits.
pub(crate) fn parse_artifact_timestamp(stamp: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ")
        .or_else(|_| NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S"))
        .ok()
        .map(|naive| naive.and_utc())
}

/// How an artifact's filename stamp read: canonical with the `Z`, legacy
/// without it, or neither. `invalid` fails open everywhere — the row stays
/// visible, its time is null — so a malformed name is seen rather than
/// dropped, while a legacy stamp filters under a cutoff like any other.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
pub(crate) enum TimestampStatus {
    Canonical,
    Legacy,
    Invalid,
}

impl TimestampStatus {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Canonical => "canonical",
            Self::Legacy => "legacy",
            Self::Invalid => "invalid",
        }
    }

    fn classify(stamp: &str) -> Self {
        if NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ").is_ok() {
            Self::Canonical
        } else if parse_artifact_timestamp(stamp).is_some() {
            Self::Legacy
        } else {
            Self::Invalid
        }
    }
}

/// A caller-supplied boundary for "what is new", in either the journal's own
/// stamp format or RFC 3339. arc stores no previous-run marker: the delta's
/// memory belongs to whoever scheduled the run, so the command stays derived.
pub(crate) fn parse_since(raw: &str) -> Result<DateTime<Utc>> {
    if let Some(parsed) = parse_artifact_timestamp(raw) {
        return Ok(parsed);
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|_| {
            anyhow::anyhow!("expected a journal stamp (20260101T000000Z) or an RFC 3339 timestamp")
        })
}

/// A discussion waits from its newest typed position, falling back to artifact
/// creation before anyone has answered. Malformed timestamps fail open to the
/// creation age just like malformed event lines are ignored by `read_events`.
fn discussion_age_seconds(
    now: DateTime<Utc>,
    stamp: &str,
    filename: &str,
    events: &[JournalEvent],
) -> Option<u64> {
    events
        .iter()
        .filter(|event| event.event == "position" && event.file.as_deref() == Some(filename))
        .filter_map(JournalEvent::timestamp)
        .max()
        .map(|activity| now.signed_duration_since(activity).num_seconds().max(0) as u64)
        .or_else(|| artifact_age_seconds(now, stamp))
}

pub(crate) fn format_age(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86400)
    }
}

/// Open claims on journal artifacts, beside the lanes.
///
/// A lane is occupancy of a topic and a claim is occupancy of a file. Both
/// say somebody is working, so a session catching up reads them together;
/// neither is ever rewritten into the other.
fn render_catchup_claims(claims: &[ArtifactClaim], now: DateTime<Utc>) {
    println!("artifact claims:");
    let open: Vec<&ArtifactClaim> = claims.iter().filter(|claim| claim.is_open()).collect();
    if open.is_empty() {
        println!("  (none)");
    }
    let superseded = superseded_checkpoints(claims);
    for claim in open {
        let idle = now
            .signed_duration_since(claim.state.last_activity_at)
            .num_seconds()
            .max(0) as u64;
        println!(
            "  {}  {} via {} {}  {} (idle {}, ttl {})",
            claim.file,
            claim.state.owner.actor,
            claim.state.owner.harness,
            claim.state.owner.session,
            claim_condition(claim, now),
            format_age(idle),
            format_age(claim.state.ttl_seconds)
        );
        if let Some(reason) = claim.displaced.as_ref().and_then(|it| it.reason.as_deref()) {
            println!("    displaced before its budget: {reason}");
        }
        for checkpoint in claim.tip_checkpoints(&superseded) {
            if let Some(next) = &checkpoint.next {
                println!("    next: {next}");
            }
        }
    }
}

fn render_lanes(lanes: &[LaneEntry], now: DateTime<Utc>) {
    println!("lanes:");
    if lanes.is_empty() {
        println!("  (none)");
    }
    for lane in lanes {
        let age = now
            .signed_duration_since(lane.last_activity_time)
            .num_seconds()
            .max(0) as u64;
        let activity = if lane.state == "live" {
            format!(
                "live (updated {} ago, ttl {})",
                format_age(age),
                format_age(lane.ttl_seconds)
            )
        } else {
            format!(
                "stale (idle {}, ttl {})",
                format_age(age),
                format_age(lane.ttl_seconds)
            )
        };
        let scope = if lane.scope.is_empty() {
            String::new()
        } else {
            format!("  +scope: {}", lane.scope.join(", "))
        };
        let item = lane
            .item
            .as_ref()
            .map(|target| format!("  item: {target}"))
            .unwrap_or_default();
        println!(
            "  {}  {}  {}{}{}",
            lane.topic, lane.owner, activity, scope, item
        );
        if let Some(status) = &lane.status {
            println!("    {status}");
        }
    }
}

/// The owner a recorded event belongs to, when it names both halves.
fn event_owner(event: &JournalEvent) -> Option<LaneOwner> {
    Some(LaneOwner {
        harness: event.harness()?.to_string(),
        session: event.session()?.to_string(),
    })
}

/// The caller's own lane identity. Both halves must be declared: an undeclared
/// harness would otherwise let a caller match a lane on its session string
/// alone, which is exactly the collision the owner pair exists to prevent.
fn require_lane_owner(ctx: &Ctx) -> Result<LaneOwner> {
    let (harness, session) = identity(ctx);
    let Some(session) = session else {
        bail!("journal lane requires a session identity (--session or ARC_SESSION)");
    };
    let Some(harness) = harness else {
        bail!("journal lane requires a harness identity (--harness or ARC_HARNESS)");
    };
    Ok(LaneOwner { harness, session })
}

fn lane(ctx: &Ctx, command: LaneCmd) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    let now = Utc::now();
    let journal_events = read_events(&dir)?;
    let lanes = lanes_from_journal(&journal_events, now);
    match command {
        LaneCmd::Open {
            intent,
            topic,
            scope,
            ttl,
            status,
            status_file,
            item,
        } => {
            let intent = intent
                .as_deref()
                .map(crate::model::WorkIntent::parse)
                .transpose()?;
            let status = match (status, status_file) {
                (None, None) => None,
                (status, status_file) => Some(crate::commands::read_body(status, status_file)?),
            };
            let owner = require_lane_owner(ctx)?;
            if !valid_topic(&topic) {
                bail!("topic {topic:?} is not kebab-case-safe (use lowercase a-z, 0-9, single hyphens)");
            }
            let ttl_seconds =
                parse_ttl(&ttl).context("ttl must be a positive integer followed by s, m, or h")?;
            let scope: Vec<String> = scope
                .as_deref()
                .map(|value| value.split(',').map(str::to_string).collect())
                .unwrap_or_default();
            if scope.iter().any(|topic| !valid_topic(topic)) {
                bail!("scope topics must be comma-separated kebab-case-safe topics");
            }
            let _transition = lock_journal_transition(&dir)?;
            let now = Utc::now();
            let current_events = read_events(&dir)?;
            let lane_item = item
                .as_deref()
                .map(|spec| series::resolve_lane_item(&dir, &current_events, spec))
                .transpose()?;
            let lanes = lanes_from_journal(&current_events, now);
            if let Some(overlap) = lanes.iter().find(|lane| {
                lane.state == "live"
                    && lane.owner != owner
                    && (lane.topic == topic
                        || lane.scope.contains(&topic)
                        || (lane_item.is_some() && lane.item == lane_item))
            }) {
                eprintln!(
                    "warning: topic {topic} is covered by live lane {} owned by {}",
                    overlap.topic, overlap.owner
                );
            }
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("cannot create archive dir {}", dir.display()))?;
            let mut event = JournalEvent::base(ctx, now, &topic, "lane-opened");
            event.ttl_seconds = Some(ttl_seconds);
            event.scope = Some(scope);
            event.lane_item = lane_item;
            event.work_intent = intent;
            event.status = status;
            append_event(ctx, &dir, &event)?;
        }
        LaneCmd::Renew {
            topic,
            ttl,
            status,
            status_file,
        } => {
            let owner = require_lane_owner(ctx)?;
            let check_owner = |lanes: &[LaneEntry]| -> Result<()> {
                let current = lanes
                    .iter()
                    .find(|lane| lane.topic == topic)
                    .with_context(|| format!("lane {topic} does not exist or is already closed"))?;
                if current.owner != owner {
                    bail!("lane {topic} is owned by {}", current.owner);
                }
                Ok(())
            };
            check_owner(&lanes)?;
            if let Some(ttl) = &ttl {
                parse_ttl(ttl).context("ttl must be a positive integer followed by s, m, or h")?;
            }
            let status = match (status, status_file) {
                (None, None) => None,
                (status, status_file) => Some(crate::commands::read_body(status, status_file)?),
            };
            let _transition = lock_journal_transition(&dir)?;
            let now = Utc::now();
            let lanes = lanes_from_journal(&read_events(&dir)?, now);
            check_owner(&lanes)?;
            let mut message = "lane renewed".to_string();
            if let Some(ttl) = ttl {
                message.push_str(&format!(" [{ttl}]"));
            }
            if let Some(status) = status {
                message.push_str(&format!(": {status}"));
            }
            append_journal(&dir, ctx, now, &topic, &message, None)?;
        }
        LaneCmd::Close {
            topic,
            outcome,
            note,
        } => {
            let owner = require_lane_owner(ctx)?;
            let _transition = lock_journal_transition(&dir)?;
            let now = Utc::now();
            let lanes = lanes_from_journal(&read_events(&dir)?, now);
            let current = lanes
                .iter()
                .find(|lane| lane.topic == topic)
                .with_context(|| format!("lane {topic} does not exist or is already closed"))?;
            if current.owner != owner {
                let idle = now
                    .signed_duration_since(current.last_activity_time)
                    .num_seconds()
                    .max(0) as u64;
                if !matches!(outcome, LaneOutcome::Expired) || current.state != "stale" {
                    bail!(
                        "lane {topic} conflict: owner {}, caller {}, idle {}, ttl {}",
                        current.owner,
                        owner,
                        format_age(idle),
                        format_age(current.ttl_seconds)
                    );
                }
            }
            let mut message = format!("lane closed [{}]", outcome.as_str());
            if let Some(note) = note {
                message.push_str(&format!(": {note}"));
            }
            append_journal(&dir, ctx, now, &topic, &message, None)?;
        }
        LaneCmd::List { json } => {
            if json {
                #[derive(Serialize)]
                struct LaneList<'a> {
                    dir: String,
                    lanes: &'a [LaneEntry],
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&LaneList {
                        dir: dir.display().to_string(),
                        lanes: &lanes
                    })?
                );
            } else {
                render_lanes(&lanes, now);
            }
        }
    }
    Ok(0)
}

#[derive(Clone, Serialize)]
pub(crate) struct ArtifactEntry {
    pub(crate) file: String,
    pub(crate) timestamp: String,
    /// The raw filename stamp parsed into time, or null when it does not
    /// parse. Kept beside `timestamp`, which stays the raw filename text.
    pub(crate) filed_at: Option<String>,
    /// How the raw stamp read: `canonical` with the `Z` the journal writes,
    /// `legacy` without it, or `invalid`. An invalid stamp is not a reason to
    /// drop the row: the artifact stays visible with null time.
    pub(crate) timestamp_status: &'static str,
    pub(crate) topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<String>,
    pub(crate) heading: Option<String>,
    /// Seconds since the artifact's latest position event for discussions, or
    /// creation stamp for other kinds. Absent only if neither timestamp parses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) age_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lane: Option<ArtifactLane>,
    /// The open change that has taken this item up, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change: Option<ChangeRef>,
    /// The latest source check for this artifact, if one was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification: Option<VerificationStamp>,
    /// Positions standing on a filed claim, which amend what it says. Absent
    /// on a discussion, which is argued by positions rather than amended by
    /// them, and on any artifact carrying none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) amendments: Option<usize>,
    /// The sources this item was distilled from. Absent on an item
    /// authored here, which is most of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sources: Option<Vec<ArtifactSource>>,
    /// Every claim recorded on this artifact, oldest first, open and ended.
    /// An ended claim is what says where the last worker stopped, so a
    /// successor reads it rather than an empty row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) claims: Vec<ArtifactClaim>,
    /// Whether the item can be picked up. Absent on listings that are not a
    /// work queue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) availability: Option<Availability>,
    /// What is known about who has worked it, when nothing has. An artifact
    /// filed before the facility existed reads `unknown`; one filed after it
    /// with no claim was never started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) claim_history: Option<ClaimHistory>,
    /// Whether the body was read from the active journal or its cold archive.
    pub(crate) storage: String,
    /// Terminal or explicit unresolved classification, when recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resolution_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_position_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) has_archived_positions: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) questions: Vec<WorkspaceQuestion>,
    pub(crate) promotions: Option<Vec<InventoryPromotion>>,
    /// A plan whose every promotion has closed, so the work it drove is over
    /// while the artifact itself is still live. Absent on a plan nobody
    /// promoted and on one with work still open, which stay ordinary rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) promotion_state: Option<PromotionState>,
    /// Cross-session dedup key recorded on a feedback artifact, when declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) feedback_key: Option<String>,
    /// Routing classification recorded on a feedback artifact (`local`,
    /// `upstream`, `operator`, or `delegate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<String>,
    #[serde(flatten)]
    facts: InventoryFacts,
}

#[derive(Clone, Default, Serialize)]
struct InventoryFacts {
    #[serde(skip)]
    observed_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ledger: Option<InventoryLedger>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    checkpoint_tips: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    blockers: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    question_history: Vec<serde_json::Value>,
}

/// A patchset that recorded an artifact among the links that framed it.
#[derive(Clone, Serialize)]
pub(crate) struct PatchsetCitation {
    pub(crate) change_id: String,
    pub(crate) patchset_id: String,
    /// The head the patchset recorded, so a reader can find the work the
    /// artifact framed.
    pub(crate) head: String,
    /// The body digest recorded at link time, not a fresh reading. An
    /// artifact whose body changed since is a fact about the artifact, not
    /// about who cited it.
    pub(crate) digest: String,
    /// Which framing operation the link came from; absent on links recorded
    /// before arc named their source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) via: Option<JournalRefVia>,
}

fn inventory_citations<'a>(
    changes: impl IntoIterator<Item = &'a ChangeState>,
    filename: &str,
) -> Vec<PatchsetCitation> {
    let mut citations = Vec::new();
    for change in changes {
        for patchset in &change.patchsets {
            for link in &patchset.journal_refs {
                if link.file == filename {
                    citations.push(PatchsetCitation {
                        change_id: change.change_id.clone(),
                        patchset_id: patchset.id.clone(),
                        head: patchset.head.clone(),
                        digest: link.digest.clone(),
                        via: link.via,
                    });
                }
            }
        }
    }
    citations.sort_by(|a, b| (&a.change_id, &a.patchset_id).cmp(&(&b.change_id, &b.patchset_id)));
    citations
}

#[derive(Clone, Serialize)]
pub(crate) struct InventoryPromotion {
    pub(crate) change_id: String,
    pub(crate) status: String,
    pub(crate) basis: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brief_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brief_version: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) slice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_digest: Option<String>,
    pub(crate) plan_source: Option<PlanSource>,
    pub(crate) stage: String,
    pub(crate) closure: Option<crate::state::ClosureState>,
    /// The repository id of the ledger that holds the change, present when
    /// it is another project's: a promotion that project's `begin
    /// --from-journal` or `brief --plan-ref` recorded in this journal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repository_id: Option<String>,
    /// The promoting project's checkout, beside `repository_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) anchor: Option<String>,
}

#[derive(Clone)]
pub(crate) struct VerificationStamp {
    pub(crate) revision: Option<String>,
    /// Which checkout `revision` names, when it is not the project anchor.
    pub(crate) scope: Option<String>,
    pub(crate) timestamp: String,
    pub(crate) actor: Option<String>,
    /// The subject the check was recorded for, when the invocation
    /// represented one. It stands beside the actor rather than replacing it,
    /// so a queue row can say a lead stamped this for an executor.
    pub(crate) on_behalf_of: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) harness: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) session_link: Option<String>,
    /// `Some(false)` is current, `Some(true)` is moved, and `None` is unknown.
    pub(crate) moved: Option<bool>,
}

impl Serialize for VerificationStamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("timestamp", &self.timestamp)?;
        map.serialize_entry("moved", &self.moved)?;
        for (key, value) in [
            ("revision", &self.revision),
            ("scope", &self.scope),
            ("actor", &self.actor),
            ("on_behalf_of", &self.on_behalf_of),
            ("model", &self.model),
            ("harness", &self.harness),
            ("session", &self.session),
            ("session_link", &self.session_link),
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

#[derive(Clone, Serialize)]
pub(crate) struct ChangeRef {
    id: String,
    status: String,
}

#[derive(Serialize)]
pub(crate) struct ContextJournalItem {
    pub(crate) file: String,
    pub(crate) topic: String,
    pub(crate) kind: String,
    pub(crate) heading: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ContextJournal {
    pub(crate) lanes: Vec<LaneEntry>,
    pub(crate) open_items: Vec<ContextJournalItem>,
    /// Artifacts filed under the fork a change was promoted from, when one
    /// was. A fork's review evidence and the findings it left open live in
    /// artifacts rather than on a change that never existed, so a promoted
    /// change reads its source's topic alongside its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) from_fork_items: Vec<ContextJournalItem>,
}

impl ContextJournal {
    pub(crate) fn render_markdown(&self) {
        println!("\n## Journal\n");
        println!("### Live lanes");
        if self.lanes.is_empty() {
            println!("- (none)");
        } else {
            for lane in &self.lanes {
                println!(
                    "- {}: {}/{}{}",
                    lane.topic,
                    lane.owner.harness,
                    lane.owner.session,
                    lane.status
                        .as_deref()
                        .map(|status| format!(" — {status}"))
                        .unwrap_or_default()
                );
            }
        }
        println!("\n### Open items");
        if self.open_items.is_empty() {
            println!("- (none)");
        } else {
            for item in &self.open_items {
                println!(
                    "- {} [{}]{}",
                    item.file,
                    item.kind,
                    item.heading
                        .as_deref()
                        .map(|heading| format!(" — {heading}"))
                        .unwrap_or_default()
                );
            }
        }
        if !self.from_fork_items.is_empty() {
            println!("\n### From the fork");
            for item in &self.from_fork_items {
                println!(
                    "- {} [{}]{}",
                    item.file,
                    item.kind,
                    item.heading
                        .as_deref()
                        .map(|heading| format!(" — {heading}"))
                        .unwrap_or_default()
                );
            }
        }
    }
}

/// Read the live lanes and unconsumed actionable journal items relevant to a
/// change slug, plus the artifacts filed under the fork it was promoted from.
/// This is advisory context for `arc resume`, never policy input.
pub(crate) fn context_for_change(
    ctx: &Ctx,
    slug: &str,
    fork_slug: Option<&str>,
) -> Result<ContextJournal> {
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let fork_topic = fork_slug.map(|slug| format!("fork-{slug}"));
    let lanes = lanes_from_journal(&events, Utc::now())
        .into_iter()
        .filter(|lane| lane.state == "live")
        .collect();
    let mut open_items = Vec::new();
    let mut from_fork_items = Vec::new();
    if dir.is_dir() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let name = entry?.file_name().to_string_lossy().to_string();
            let Some((_, topic, kind)) = parse_artifact_name(&name) else {
                continue;
            };
            if is_consumed(&events, &name) || pending_transition(&dir, &events, &name) {
                continue;
            }
            let item = ContextJournalItem {
                heading: amended_heading(&events, &dir, &name),
                file: name,
                topic: topic.clone(),
                kind,
            };
            if fork_topic.as_deref() == Some(topic.as_str()) {
                from_fork_items.push(item);
            } else if topic.contains(slug) && is_actionable_kind(&item.kind) {
                open_items.push(item);
            }
        }
    }
    open_items.sort_by(|left, right| right.file.cmp(&left.file));
    from_fork_items.sort_by(|left, right| right.file.cmp(&left.file));
    Ok(ContextJournal {
        lanes,
        open_items,
        from_fork_items,
    })
}

#[derive(Clone, Serialize)]
pub(crate) struct ArtifactLane {
    topic: String,
    #[serde(flatten)]
    owner: LaneOwner,
    this_session: bool,
}

#[derive(Serialize)]
struct Catchup {
    schema: &'static str,
    dir: String,
    lanes: Vec<LaneEntry>,
    /// Every claim recorded on a listed artifact, ended ones included. A
    /// claim that has just been ended by a consumption is what tells a
    /// returning session that the work it left is gone and why.
    claims: Vec<ArtifactClaim>,
    /// Standing references, as `journal pins` lists them.
    pins: Vec<pins::PinRow>,
    /// Open workbenches, as `journal workbench list` lists them.
    workbenches: Vec<WorkbenchRow>,
    memories: Vec<ArtifactEntry>,
    files: Vec<ArtifactEntry>,
    journal_tail: Vec<String>,
}

/// Split `<ts>-<topic>-<kind>.md` into its parts.
/// The stem without its trailing `-<digits>` disambiguator, when it carries
/// one over a recognized kind.
fn strip_name_suffix(stem: &str) -> Option<&str> {
    let (head, suffix) = stem.rsplit_once('-')?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    recognized_journal_kinds()
        .any(|kind| head.strip_suffix(kind).is_some_and(|t| t.ends_with('-')))
        .then_some(head)
}

pub(crate) fn parse_artifact_name(name: &str) -> Option<(String, String, String)> {
    let stem = name.strip_suffix(".md")?;
    // A numeric suffix distinguishes artifacts that derive one name; it names
    // no part of the identity, so it is stripped before the identity is read.
    // Only a suffix whose removal uncovers a recognized kind is one: a kind
    // arc does not know is read as written.
    let stem = strip_name_suffix(stem).unwrap_or(stem);
    let first = stem.find('-')?;
    let ts = &stem[..first];
    let remainder = &stem[first + 1..];
    let known = recognized_journal_kinds()
        .filter_map(|kind| {
            remainder
                .strip_suffix(kind)
                .and_then(|topic| topic.strip_suffix('-'))
                .map(|topic| (topic, kind))
        })
        .max_by_key(|(_, kind)| kind.len());
    let (topic, kind) = match known {
        Some(parts) => parts,
        None => {
            let last = remainder.rfind('-')?;
            (&remainder[..last], &remainder[last + 1..])
        }
    };
    if ts.is_empty() || topic.is_empty() || kind.is_empty() {
        return None;
    }
    Some((ts.to_string(), topic.to_string(), kind.to_string()))
}

/// The heading a queue row shows: the artifact's title as corrected, and its
/// first heading otherwise. A correction is written as the heading it replaces
/// so a corrected row reads exactly like an uncorrected one.
fn amended_heading(events: &[JournalEvent], dir: &Path, filename: &str) -> Option<String> {
    Amendments::collect(events, filename)
        .title()
        .map(|title| format!("# {title}"))
        .or_else(|| first_heading(&dir.join(filename)))
}

fn first_heading(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find(|l| l.trim_start().starts_with('#'))
        .map(|l| l.trim().to_string())
}

fn artifact_resolution(
    events: &[JournalEvent],
    filename: &str,
) -> (Option<String>, Option<String>) {
    if let Some(outcome) = consumption(events, filename) {
        return (Some(outcome), Some("consumption".to_string()));
    }
    if let Some(_event) = events.iter().rev().find(|event| {
        matches!(
            event.event.as_str(),
            "archived" | "storage-completed" | "note"
        ) && event.file.as_deref() == Some(filename)
            && event.outcome.as_deref() == Some("unresolved")
            && event.known()
    }) {
        return (Some("unresolved".to_string()), Some("explicit".to_string()));
    }
    (None, None)
}

fn position_metadata(events: &[JournalEvent], filename: &str) -> (Option<String>, Option<bool>) {
    let positions: Vec<&JournalEvent> = events
        .iter()
        .filter(|event| {
            event.event == "position" && event.file.as_deref() == Some(filename) && event.known()
        })
        .collect();
    let last = positions.last().map(|event| event.ts.clone());
    let archived = positions
        .iter()
        .any(|event| event.storage_at_write.as_deref() == Some("archived"));
    let known = archived || positions.iter().all(|p| p.storage_at_write.is_some());
    (last, (known && !positions.is_empty()).then_some(archived))
}

/// All artifact filenames in `dir`, newest first: filenames lead with a
/// lexically sortable UTC stamp, so descending string order is newest-first.
/// `events.jsonl` and other non-artifact files never parse and drop out.
fn sorted_artifact_names(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    if dir.is_dir() {
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let name = entry?.file_name().to_string_lossy().to_string();
            if parse_artifact_name(&name).is_some() {
                names.push(name);
            }
        }
    }
    names.sort();
    names.reverse();
    Ok(names)
}

fn live_memories(dir: &Path) -> Result<Vec<ArtifactEntry>> {
    let journal = read_events(dir)?;
    let mut names = Vec::new();
    if dir.is_dir() {
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let name = entry?.file_name().to_string_lossy().to_string();
            if parse_artifact_name(&name).is_some_and(|(_, _, kind)| kind == "memory")
                && !is_consumed(&journal, &name)
            {
                names.push(name);
            }
        }
    }
    names.sort();
    names.reverse();
    Ok(names
        .into_iter()
        .filter_map(|name| {
            let (timestamp, topic, _) = parse_artifact_name(&name)?;
            let (resolution, resolution_basis) = artifact_resolution(&journal, &name);
            let (last_position_at, has_archived_positions) = position_metadata(&journal, &name);
            Some(ArtifactEntry {
                filed_at: filed_at_of(&timestamp),
                timestamp_status: TimestampStatus::classify(&timestamp).as_str(),
                heading: amended_heading(&journal, dir, &name),
                file: name,
                timestamp,
                topic,
                kind: None,
                age_seconds: None,
                lane: None,
                change: None,
                verification: None,
                amendments: None,
                sources: None,
                claims: Vec::new(),
                availability: None,
                claim_history: None,
                storage: "hot".to_string(),
                resolution,
                resolution_basis,
                last_position_at,
                has_archived_positions,
                questions: Vec::new(),
                promotions: None,
                promotion_state: None,
                feedback_key: None,
                route: None,
                facts: InventoryFacts::default(),
            })
        })
        .collect())
}

fn render_memories(memories: &[ArtifactEntry]) {
    println!("memory:");
    if memories.is_empty() {
        println!("  (none)");
    }
    for memory in memories {
        println!(
            "  {}  {}",
            memory.file,
            memory.heading.as_deref().unwrap_or("")
        );
    }
}

/// A prepared promotion fixes the destination and event bytes before publication.
/// Retries validate both bodies and finish the same relation without duplicating it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryPromotion {
    global: PathBuf,
    body: String,
    promoted: JournalEvent,
    consumed: JournalEvent,
}

fn promotion_event_recorded(events: &[JournalEvent], event: &JournalEvent) -> Result<bool> {
    let expected = serde_json::to_value(event)?;
    for recorded in events {
        if serde_json::to_value(recorded)? == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

fn promote_memory(ctx: &Ctx, filename: &str) -> Result<i32> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    if kind != "memory" {
        bail!("journal promote accepts only project memories");
    }
    let project = resolve_dir(&ctx.cwd)?;
    let global = config::global_journal_dir()?;
    if is_global_dir(&project)? {
        bail!("promotion needs a project memory, not a global memory");
    }
    // Both guarded locks precede intent, artifact, and event publication.
    let intent = promotion_intent(&project, filename);
    if intent.try_exists()? {
        recover_memory_promotion(&project, filename)?;
        let events = read_events(&project)?;
        let successor = events
            .iter()
            .rev()
            .find_map(|event| {
                (event.event == "consumed" && event.file.as_deref() == Some(filename))
                    .then(|| event.note.as_deref()?.strip_prefix("promoted to global::"))
                    .flatten()
            })
            .context("recovered promotion has no consumption record")?;
        println!("{}", global.join(successor).display());
        return Ok(0);
    }
    let _source_lock = lock_journal_transition(&project)?;
    let _destination_lock = lock_journal_transition(&global)?;
    let events = read_events(&project)?;
    if !open_artifact_claims(&events, filename).is_empty() {
        bail!("{filename} carries open claims; release each with `arc release-claim {filename} --outcome paused|abandoned|expired` before promotion");
    }
    if !unanswered_questions(&events, filename).is_empty() {
        bail!("cannot promote a memory with unanswered questions");
    }
    let global_ctx = ctx.with_cwd(global.clone());
    ensure_bound(&global_ctx, &global)?;
    read_events(&global)?;
    let anchor = resolve(&ctx.cwd)?.anchor.unwrap_or_else(|| ctx.cwd.clone());
    let source = format!("{}::{filename}", config::path_slug(&anchor));
    let pending: MemoryPromotion = if intent.try_exists()? {
        serde_json::from_slice(&std::fs::read(&intent)?)
            .context("cannot read pending memory promotion")?
    } else {
        let (_, path, _, _) = open_artifact(ctx, filename)?;
        let body = std::fs::read_to_string(&path)?;
        let now = Utc::now();
        let stamp = now.format("%Y%m%dT%H%M%SZ");
        let successor = allocate_artifact_name(&global, &format!("{stamp}-{topic}-memory.md"))?;
        let mut promoted = JournalEvent::base(&global_ctx, now, &topic, "note");
        promoted.file = Some(successor.clone());
        promoted.note = Some(format!("promoted from {source}"));
        let mut consumed = JournalEvent::base(ctx, now, &topic, "consumed");
        consumed.file = Some(filename.to_string());
        consumed.outcome = Some("superseded".to_string());
        consumed.note = Some(format!("promoted to global::{successor}"));
        consumed.promoted_to_global = Some(successor.clone());
        let pending = MemoryPromotion {
            global: global.clone(),
            body,
            promoted,
            consumed,
        };
        publish_exchange_file(&intent, &serde_json::to_vec(&pending)?)?;
        pending
    };
    let successor = pending
        .promoted
        .file
        .as_deref()
        .context("pending promotion has no destination")?;
    if pending.global != global
        || successor.contains(['/', '\\'])
        || !parse_artifact_name(successor).is_some_and(|(_, t, k)| t == topic && k == "memory")
        || pending.promoted.event != "note"
        || pending.promoted.topic != topic
        || pending.promoted.note.as_deref() != Some(&format!("promoted from {source}"))
        || pending.consumed.event != "consumed"
        || pending.consumed.topic != topic
        || pending.consumed.file.as_deref() != Some(filename)
        || pending.consumed.outcome.as_deref() != Some("superseded")
        || pending.consumed.note.as_deref() != Some(&format!("promoted to global::{successor}"))
        || pending
            .consumed
            .promoted_to_global
            .as_deref()
            .is_some_and(|dest| dest != successor)
    {
        bail!("pending memory promotion does not match this source and global journal; recovery refuses");
    }
    ensure_storage_settled(&project, &events, filename)?;
    if std::fs::read_to_string(project.join(filename))? != pending.body {
        bail!("source body changed after promotion preparation; recovery refuses");
    }
    let retired = promotion_event_recorded(&events, &pending.consumed)?;
    if is_consumed(&events, filename) && !retired {
        bail!("source was consumed outside the pending promotion; recovery refuses");
    }
    let _source_events = lock_journal_file_for_exchange(&project, JOURNAL_EVENTS_LOCK, "events")?;
    let _destination_events =
        lock_journal_file_for_exchange(&global, JOURNAL_EVENTS_LOCK, "events")?;
    stage_memory_promotion(&project, filename, &pending)?;
    finish_exchange_transaction(&global)?;
    println!("{}", global.join(successor).display());
    Ok(0)
}

fn global_memories() -> Result<Vec<ArtifactEntry>> {
    let dir = config::global_journal_dir()?;
    ensure_exchange_settled(&dir)?;
    if dir.try_exists()? && !dir.is_dir() {
        bail!("global journal {} is not a directory", dir.display());
    }
    let mut memories = live_memories(&dir)?;
    let now = Utc::now();
    for memory in &mut memories {
        memory.heading = memory
            .heading
            .as_deref()
            .map(|heading| heading.trim_start_matches('#').trim().to_string());
        memory.age_seconds = memory
            .filed_at
            .as_deref()
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| (now - stamp.with_timezone(&Utc)).num_seconds().max(0) as u64);
    }
    Ok(memories)
}

fn render_global_memories(memories: &[ArtifactEntry]) {
    println!("global memory (read with `arc journal show --global <file>`):");
    if memories.is_empty() {
        println!("  (none)");
    }
    for memory in memories {
        let age = memory
            .age_seconds
            .map(|seconds| format!("{}d", seconds / 86400))
            .unwrap_or_else(|| "unknown age".to_string());
        println!(
            "  {}  {}  ({age})",
            memory.file,
            memory.heading.as_deref().unwrap_or("")
        );
    }
}

fn memories(ctx: &Ctx, json: bool) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    let memories = live_memories(&dir)?;
    if json {
        #[derive(Serialize)]
        struct Memories {
            dir: String,
            memories: Vec<ArtifactEntry>,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Memories {
                dir: dir.display().to_string(),
                memories,
            })?
        );
    } else {
        render_memories(&memories);
    }
    Ok(0)
}

fn catchup(ctx: &Ctx, limit: usize, json: bool, archived: bool) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let hot_dir = resolution.directory;
    let project = resolution.anchor.as_deref().unwrap_or(&ctx.cwd);
    let dir = if archived {
        archive_dir(&hot_dir)
    } else {
        hot_dir.clone()
    };
    let journal = read_events(&hot_dir)?;
    let now = Utc::now();
    let report = project_inventory_bounded(
        ctx,
        &hot_dir,
        project,
        None,
        archived,
        None,
        true,
        Some(limit),
    )?;
    let files = report.items;
    let claims: Vec<_> = files
        .iter()
        .flat_map(|f| f.claims.iter().cloned())
        .collect();

    let journal_tail = journal_tail(&hot_dir, limit)?;
    let lanes = lanes_from_journal(&journal, now);
    let memories = if archived {
        Vec::new()
    } else {
        live_memories(&hot_dir)?
    };
    let pins = if archived {
        Vec::new()
    } else {
        pins::pin_rows(&hot_dir)?
    };
    let workbenches = if archived {
        Vec::new()
    } else {
        workbench::open_rows_in(&hot_dir, &journal)
    };

    if json {
        let out = Catchup {
            schema: "arc-journal-catchup/9",
            dir: dir.display().to_string(),
            lanes,
            claims,
            pins,
            workbenches,
            memories,
            files,
            journal_tail,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        crate::context::render_build_warning(project);
        if !pins.is_empty() {
            pins::render_pins(&pins, now);
        }
        render_lanes(&lanes, now);
        workbench::render_catchup(&workbenches);
        render_catchup_claims(&claims, now);
        if !archived {
            render_memories(&memories);
        }
        print_dir_header(&dir);
        println!("artifacts (newest first):");
        if files.is_empty() {
            println!("  (none)");
        }
        for f in &files {
            println!("  {}  {}", f.file, f.heading.as_deref().unwrap_or(""));
        }
        println!("journal tail:");
        if journal_tail.is_empty() {
            println!("  (none)");
        }
        for line in &journal_tail {
            println!("  {line}");
        }
    }
    Ok(0)
}

/// One currently unreversed `consumed` event on an artifact, with its log
/// position and canonical `consumption_id`.
#[derive(Clone)]
struct ActiveConsumption<'a> {
    index: usize,
    id: Option<String>,
    event: &'a JournalEvent,
}

fn is_valid_consumption_event(event: &JournalEvent) -> bool {
    event.known()
        && event.event == "consumed"
        && event
            .outcome
            .as_deref()
            .is_some_and(|outcome| ["done", "superseded", "discarded"].contains(&outcome))
}

/// Every unreversed `consumed` event currently active on `filename`, in log
/// order.
///
/// Each `consumed` event enters the active set under its canonical
/// `consumption_id`. A bound `reopened` event (`reopens` set) removes only the
/// matching `consumption_id`, leaving any distinct concurrent or later
/// consumption intact across replica exchange. An unbound `reopened` event
/// clears every consumption preceding it in log order.
fn active_consumptions<'a>(
    events: &'a [JournalEvent],
    filename: &str,
) -> Vec<ActiveConsumption<'a>> {
    let mut active: Vec<ActiveConsumption<'a>> = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if event.file.as_deref() != Some(filename) || !event.known() {
            continue;
        }
        match event.event.as_str() {
            "consumed" if is_valid_consumption_event(event) => {
                let id = event.consumption_id();
                if let Some(existing) = active
                    .iter_mut()
                    .find(|entry| entry.id.is_some() && entry.id == id)
                {
                    existing.index = index;
                    existing.event = event;
                } else {
                    active.push(ActiveConsumption { index, id, event });
                }
            }
            "reopened" => match event.reopens.as_deref() {
                Some(target) => active.retain(|entry| entry.id.as_deref() != Some(target)),
                None => active.clear(),
            },
            _ => {}
        }
    }
    active
}

/// Select the deterministic standing winner from a set of active consumptions:
/// latest timestamp, then highest canonical `consumption_id`, then latest log
/// index. Because `(timestamp, id)` depends only on event content, paired
/// replicas with the same event set converge regardless of import order.
fn select_standing_consumption<'a, 'b>(
    active: &'b [ActiveConsumption<'a>],
) -> Option<&'b ActiveConsumption<'a>> {
    active.iter().max_by(|left, right| {
        left.event
            .timestamp()
            .cmp(&right.event.timestamp())
            .then_with(|| left.id.cmp(&right.id))
            .then_with(|| left.index.cmp(&right.index))
    })
}

/// The standing `consumed` event for `filename`, when at least one unreversed
/// consumption remains active.
fn standing_consumption<'a>(
    events: &'a [JournalEvent],
    filename: &str,
) -> Option<&'a JournalEvent> {
    let active = active_consumptions(events, filename);
    select_standing_consumption(&active).map(|entry| entry.event)
}

/// The outcome an artifact is currently consumed with, if any.
fn consumption(events: &[JournalEvent], filename: &str) -> Option<String> {
    standing_consumption(events, filename).and_then(|event| event.outcome.clone())
}

pub(crate) fn is_consumed(events: &[JournalEvent], filename: &str) -> bool {
    consumption(events, filename).is_some()
}

/// One todo of a project's journal, live or consumed, hot or archived.
pub(crate) struct TodoRecord {
    pub(crate) file: String,
    pub(crate) title: Option<String>,
    pub(crate) item_key: Option<String>,
    /// The filing event's time, or the filename stamp when no event names
    /// the file.
    pub(crate) created_at: Option<DateTime<Utc>>,
    /// Whether the body is in the active journal rather than its archive.
    pub(crate) hot: bool,
    /// The latest consumption: its outcome and the consuming event's time.
    pub(crate) consumed: Option<(String, DateTime<Utc>)>,
}

impl TodoRecord {
    /// Live and unconsumed: what `journal open` lists as a todo.
    pub(crate) fn is_open(&self) -> bool {
        self.hot && self.consumed.is_none()
    }
}

/// Every todo the journal resolved from `cwd` holds or has filed, oldest
/// first: bodies in the active journal and its archive, and files a filing
/// event names whose body is in neither.
pub(crate) fn todo_records(cwd: &Path) -> Result<Vec<TodoRecord>> {
    let hot = resolve_dir(cwd)?;
    let archive = archive_dir(&hot);
    let events = read_events(&hot)?;
    let is_todo = |name: &str| {
        parse_artifact_name(name).is_some_and(|(_, _, kind)| kind == JournalKind::Todo.as_str())
    };
    let hot_names: BTreeSet<String> = sorted_artifact_names(&hot)?
        .into_iter()
        .filter(|name| is_todo(name))
        .collect();
    let mut names = hot_names.clone();
    names.extend(
        sorted_artifact_names(&archive)?
            .into_iter()
            .filter(|name| is_todo(name)),
    );
    names.extend(
        events
            .iter()
            .filter(|event| event.known() && event.event == "note")
            .filter_map(|event| event.file.clone())
            .filter(|name| is_todo(name)),
    );
    let mut records = Vec::new();
    for name in names {
        let filing = events.iter().find(|event| {
            event.known() && event.event == "note" && event.file.as_deref() == Some(name.as_str())
        });
        let hot_body = hot_names.contains(&name);
        let heading = amended_heading(&events, if hot_body { &hot } else { &archive }, &name);
        let title = heading
            .map(|heading| heading.trim_start_matches('#').trim().to_string())
            .filter(|title| !title.is_empty())
            .or_else(|| filing.and_then(|event| event.title.clone()));
        let created_at = filing.and_then(JournalEvent::timestamp).or_else(|| {
            parse_artifact_name(&name).and_then(|(stamp, _, _)| parse_artifact_timestamp(&stamp))
        });
        let consumed = standing_consumption(&events, &name)
            .and_then(|event| Some((event.outcome.clone()?, event.timestamp()?)));
        records.push(TodoRecord {
            item_key: filing.and_then(|event| event.item_key.clone()),
            file: name,
            title,
            created_at,
            hot: hot_body,
            consumed,
        });
    }
    Ok(records)
}

/// Who filed an artifact, as the event that filed it recorded them.
#[derive(Clone, Debug)]
pub(crate) struct RecordedIdentity {
    pub(crate) harness: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) actor: Option<String>,
    pub(crate) model: Option<String>,
}

impl From<&JournalEvent> for RecordedIdentity {
    fn from(event: &JournalEvent) -> Self {
        Self {
            harness: event.harness().map(str::to_string),
            session: event.session().map(str::to_string),
            actor: event.actor.clone(),
            model: event.model.clone(),
        }
    }
}

impl Serialize for RecordedIdentity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("actor", &self.actor)?;
        map.serialize_entry("harness", &self.harness)?;
        map.serialize_entry("session", &self.session)?;
        map.serialize_entry("model", &self.model)?;
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

/// A harness or session that is blank, or the literal `unknown` a
/// `journal-events/1` writer recorded for one it could not read, is an
/// absence. Established values are returned verbatim for ownership comparisons.
fn present(value: &str) -> Option<&str> {
    (!value.trim().is_empty() && value.trim() != "unknown").then_some(value)
}

/// The identity on the event that first named `filename` — the write that
/// created the artifact, not whatever touched it last.
pub(crate) fn recorded_identity(
    events: &[JournalEvent],
    filename: &str,
) -> Option<RecordedIdentity> {
    events
        .iter()
        .find(|event| event.file.as_deref() == Some(filename))
        .map(RecordedIdentity::from)
}

fn verification_stamp(
    events: &[JournalEvent],
    filename: &str,
    current_revision: Option<&str>,
    rewrites: Option<&crate::rewrite::RewriteMap>,
) -> Option<VerificationStamp> {
    let event = events
        .iter()
        .rev()
        .find(|event| event.event == "verified" && event.file.as_deref() == Some(filename))?;
    // A revision read inside a fork is not on the anchor's line of history,
    // so the anchor having moved says nothing about whether the check still
    // holds. An unanswerable comparison is left unanswered.
    //
    // A recorded rewrite moves the anchor without moving the project: the
    // stamped commit and the current one are the same content under different
    // names. So the stamp names the commit its anchor is called here, and the
    // comparison is made after following both forward — a stamp reporting a
    // commit no checkout can produce, or reporting movement across a rewrite
    // that moved nothing, is the same defect twice. A rewrite record that
    // cannot be read leaves the comparison unanswered for the same reason:
    // comparing revisions nothing followed forward reports movement the
    // rewrite made and the project did not.
    let moved = match (
        event.verified_scope.as_deref(),
        event.verified_revision.as_deref(),
        current_revision,
        rewrites,
    ) {
        (None, Some(verified), Some(current), Some(rewrites)) => {
            rewrites.same(verified, current).ok().map(|same| !same)
        }
        _ => None,
    };
    Some(VerificationStamp {
        revision: event.verified_revision.as_deref().map(|revision| {
            rewrites
                .and_then(|rewrites| rewrites.current(revision).ok())
                .unwrap_or_else(|| revision.to_string())
        }),
        scope: event.verified_scope.clone(),
        timestamp: event.ts.clone(),
        actor: event.actor.clone(),
        on_behalf_of: event.on_behalf_of.clone(),
        model: event.model.clone(),
        harness: event.harness().map(str::to_string),
        session: event.session().map(str::to_string),
        session_link: event.session_link.clone(),
        moved,
    })
}

#[derive(Serialize, Default)]
pub(crate) struct OpenItems {
    dir: String,
    open: Vec<ArtifactEntry>,
    later: Vec<ArtifactEntry>,
    feature_requests: Vec<ArtifactEntry>,
    feedback: Vec<ArtifactEntry>,
    pending: Vec<ArtifactEntry>,
    #[serde(skip)]
    pub(crate) questions: Vec<WorkspaceQuestion>,
    /// The open workbenches, read from the same events as the queue when the
    /// view asked for them.
    #[serde(skip)]
    pub(crate) workbenches: Vec<WorkbenchRow>,
}

impl OpenItems {
    pub(crate) fn dir(&self) -> &str {
        &self.dir
    }

    pub(crate) fn tier_counts(&self) -> (usize, usize, usize) {
        (
            self.open.len(),
            self.later.len(),
            self.feature_requests.len(),
        )
    }

    /// The primary tier's oldest entry, in whole days. Across projects this is
    /// what makes a small queue visible: one item waiting a month does not look
    /// like a backlog from inside its own project.
    pub(crate) fn oldest_open_days(&self) -> Option<u64> {
        self.open
            .iter()
            .filter_map(|entry| entry.age_seconds)
            .max()
            .map(|seconds| seconds / 86_400)
    }

    /// The primary tier's newest entries as `(file, kind, heading-or-topic)`,
    /// for callers that surface a pointer rather than the whole queue.
    pub(crate) fn primary_preview(&self, limit: usize) -> Vec<(String, String, String)> {
        self.open
            .iter()
            .take(limit)
            .map(|entry| {
                (
                    entry.file.clone(),
                    entry.kind.clone().unwrap_or_default(),
                    entry.heading.clone().unwrap_or_else(|| entry.topic.clone()),
                )
            })
            .collect()
    }
}

/// `filed_at` for a filename stamp: RFC 3339, or null when it does not parse.
fn filed_at_of(stamp: &str) -> Option<String> {
    parse_artifact_timestamp(stamp)
        .map(|filed| filed.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// The workspace-side view of one project's tier selection: the same three
/// tiers as `OpenItems`, with the delta's boundary stated instead of implied
/// and the rows whose time could not be read counted instead of left
/// invisible inside the totals.
#[derive(Serialize)]
pub(crate) struct TierSelection<'a> {
    pub(crate) open: Vec<&'a ArtifactEntry>,
    pub(crate) later: Vec<&'a ArtifactEntry>,
    pub(crate) feature_requests: Vec<&'a ArtifactEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) feedback: Vec<&'a ArtifactEntry>,
    pub(crate) pending: Vec<&'a ArtifactEntry>,
    /// The selected rows whose filename stamp does not parse. They ride
    /// inside their tier — a selection that silently dropped what it could
    /// not date would under-report — and are counted here so the inclusion
    /// is a stated fact rather than an accident of the filter.
    pub(crate) unknown_time: Vec<&'a ArtifactEntry>,
    /// The cutoff the selection was made under, normalized to RFC 3339.
    pub(crate) since: Option<String>,
    /// What the counts mean: `arrivals` under a cutoff, `outstanding` without.
    pub(crate) journal_counts: &'static str,
}

impl<'a> TierSelection<'a> {
    pub(crate) fn of(items: &'a OpenItems, cutoff: Option<DateTime<Utc>>) -> Self {
        let select = |entries: &'a Vec<ArtifactEntry>| {
            let mut selected = Vec::new();
            let mut unknown = Vec::new();
            for entry in entries {
                let filed = parse_artifact_timestamp(&entry.timestamp);
                let keep = cutoff.is_none_or(|cutoff| filed.is_none_or(|filed| filed >= cutoff));
                if keep {
                    selected.push(entry);
                    if filed.is_none() {
                        unknown.push(entry);
                    }
                }
            }
            (selected, unknown)
        };
        let (open, mut open_unknown) = select(&items.open);
        let (later, mut later_unknown) = select(&items.later);
        let (feature_requests, mut fr_unknown) = select(&items.feature_requests);
        let (feedback, mut feedback_unknown) = select(&items.feedback);
        let (pending, _) = select(&items.pending);
        let mut unknown_time = std::mem::take(&mut open_unknown);
        unknown_time.append(&mut later_unknown);
        unknown_time.append(&mut fr_unknown);
        unknown_time.append(&mut feedback_unknown);
        Self {
            open,
            later,
            feature_requests,
            feedback,
            pending,
            unknown_time,
            since: cutoff.map(|cutoff| cutoff.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            journal_counts: if cutoff.is_some() {
                "arrivals"
            } else {
                "outstanding"
            },
        }
    }
}

/// The actionable journal queue, split into its four tiers. Shared by
/// `journal open` and by every view that surfaces the backlog beside
/// ledger state. `workbenches` adds the open workbenches, measured, from the
/// same read of the events.
pub(crate) fn collect_open(ctx: &Ctx, kind: Option<&str>, workbenches: bool) -> Result<OpenItems> {
    let resolution = resolve(&ctx.cwd)?;
    let project = resolution.anchor.unwrap_or_else(|| ctx.cwd.clone());
    collect_open_in(ctx, &resolution.directory, &project, kind, workbenches)
}

/// The same queue for an explicitly named journal directory and project, so a
/// cross-project view can read a backlog it is not standing in.
pub(crate) fn collect_open_in(
    ctx: &Ctx,
    dir: &Path,
    project: &Path,
    kind: Option<&str>,
    workbenches: bool,
) -> Result<OpenItems> {
    let report = project_inventory(ctx, dir, project, None, false, kind, false)?;
    let mut result = OpenItems {
        dir: dir.display().to_string(),
        open: Vec::new(),
        later: Vec::new(),
        feature_requests: Vec::new(),
        feedback: Vec::new(),
        pending: Vec::new(),
        questions: report.questions,
        workbenches: if workbenches {
            workbench::open_rows_in(dir, &report.events)
        } else {
            Vec::new()
        },
    };
    for item in report.items {
        if item.availability == Some(Availability::PendingTransition) {
            result.pending.push(item);
            continue;
        }
        match item.kind.as_deref() {
            Some(LATER_KIND) => result.later.push(item),
            Some(FEATURE_REQUEST_KIND) => result.feature_requests.push(item),
            Some(FEEDBACK_KIND) => result.feedback.push(item),
            _ => result.open.push(item),
        }
    }
    Ok(result)
}

fn open(ctx: &Ctx, kind: Option<String>, json: bool) -> Result<i32> {
    // A kind filter selects artifacts; a workbench is not one.
    let items = collect_open(ctx, kind.as_deref(), kind.is_none())?;
    let workbenches = &items.workbenches;
    if json {
        #[derive(Serialize)]
        struct OpenReport<'a> {
            schema: &'static str,
            #[serde(flatten)]
            items: &'a OpenItems,
            workbenches: &'a [workbench::WorkbenchRow],
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&OpenReport {
                schema: "arc-journal-open/1",
                items: &items,
                workbenches,
            })?
        );
    } else {
        print_dir_header(Path::new(&items.dir));
        println!("{OPEN_TIER_LEGEND}");
        println!("open items (newest first):");
        if items.open.is_empty() {
            println!("  (none)");
        }
        for f in &items.open {
            render_open_entry(f);
        }
        if !items.pending.is_empty() {
            println!("pending transitions (retry the source transition before promotion):");
            for f in &items.pending {
                render_open_entry(f);
            }
        }
        println!("later items (newest first):");
        if items.later.is_empty() {
            println!("  (none)");
        }
        for f in &items.later {
            render_open_entry(f);
        }
        println!("feature requests (newest first):");
        if items.feature_requests.is_empty() {
            println!("  (none)");
        }
        for f in &items.feature_requests {
            render_open_entry(f);
        }
        println!("feedback reports (newest first):");
        if items.feedback.is_empty() {
            println!("  (none)");
        }
        for f in &items.feedback {
            render_open_entry(f);
        }
        if kind.is_none() {
            workbench::render_open(workbenches);
        }
    }
    Ok(0)
}

#[derive(Serialize)]
struct JournalInventory {
    schema: &'static str,
    journal_dir: String,
    anchor: Option<String>,
    observed_at: String,
    ledger: InventoryLedger,
    items: Vec<ArtifactEntry>,
    /// Patchsets that recorded each artifact among the links that framed
    /// them, keyed by filename. Kept beside the artifact rows rather than on
    /// them so the projections that reuse a row keep their shape.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    patchset_citations: BTreeMap<String, Vec<PatchsetCitation>>,
    #[serde(skip)]
    questions: Vec<WorkspaceQuestion>,
    /// The events the inventory was read from, for a view that derives more
    /// from the same read.
    #[serde(skip)]
    events: Vec<JournalEvent>,
}

#[derive(Clone, Serialize)]
struct InventoryLedger {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// Every change's state, through the read's own rewrites, so a process that
/// shares reads reduces each change once across all its views.
fn all_changes_in(store: &Store) -> Result<Vec<ChangeState>> {
    let read = store.read()?;
    let mut changes = Vec::new();
    for id in read.change_ids()? {
        changes.push(
            read.state(&id)
                .with_context(|| format!("cannot read change {id}"))?,
        );
    }
    Ok(changes)
}

/// The promotion state a plan's row carries: `Closed` once at least one
/// change names the plan and every one of them has closed. A plan nobody
/// promoted, or one with work still open, carries no state and stays an
/// ordinary queue row.
fn promotion_state_of(
    kind: &str,
    promotions: Option<&[InventoryPromotion]>,
) -> Option<PromotionState> {
    if kind != JournalKind::Plan.as_str() {
        return None;
    }
    let promotions = promotions?;
    (!promotions.is_empty()
        && promotions
            .iter()
            .all(|promotion| promotion.status == "closed"))
    .then_some(PromotionState::Closed)
}

/// Whether `filename` names a plan that at least one change promoted and
/// every one of them has closed. The closure advice reads this; it consumes
/// nothing and writes nothing.
pub(crate) fn last_promotion_closed(store: &Store, filename: &str) -> Result<bool> {
    // Another project's journal counts promotions this ledger cannot see, and
    // only that project may consume the plan.
    if split_qualified(filename).is_some() {
        return Ok(false);
    }
    if parse_artifact_name(filename).is_none_or(|(_, _, kind)| kind != JournalKind::Plan.as_str()) {
        return Ok(false);
    }
    if store.rewrites().is_err() {
        return Ok(false);
    }
    let changes = all_changes_in(store)?;
    let promotions = inventory_promotions(&changes, filename);
    Ok(!promotions.is_empty()
        && promotions
            .iter()
            .all(|promotion| promotion.status == "closed"))
}

fn inventory_promotions<'a>(
    changes: impl IntoIterator<Item = &'a ChangeState>,
    filename: &str,
) -> Vec<InventoryPromotion> {
    let mut promotions = Vec::new();
    for change in changes {
        if change.journal_ref.as_deref() == Some(filename) {
            promotions.push(InventoryPromotion {
                change_id: change.change_id.clone(),
                status: if change.is_closed() { "closed" } else { "open" }.to_string(),
                basis: "journal_ref".to_string(),
                brief_event_id: None,
                brief_version: None,
                slice: None,
                source_digest: None,
                plan_source: None,
                stage: stage_label(change),
                closure: change.closure.clone(),
                repository_id: None,
                anchor: None,
            });
        }
        for (version, brief) in change.briefs.iter().enumerate() {
            if brief.plan_ref.as_deref() != Some(filename) {
                continue;
            }
            promotions.push(InventoryPromotion {
                change_id: change.change_id.clone(),
                status: if change.is_closed() { "closed" } else { "open" }.to_string(),
                basis: "brief.plan_ref".to_string(),
                brief_event_id: Some(brief.event_id.clone()),
                brief_version: Some(version + 1),
                slice: brief.plan_slice.clone(),
                source_digest: brief
                    .plan_source
                    .as_ref()
                    .map(|source| source.sha256.clone()),
                plan_source: brief.plan_source.clone(),
                stage: stage_label(change),
                closure: change.closure.clone(),
                repository_id: None,
                anchor: None,
            });
        }
    }
    promotions
        .sort_by(|a, b| (&a.change_id, a.brief_version).cmp(&(&b.change_id, b.brief_version)));
    promotions
}

/// The changes other projects opened from `filename`, as this journal's
/// `promoted` events record them. Each one's status is read from the
/// promoting ledger at its recorded anchor; a ledger that cannot be read, or
/// that is not the recorded repository, leaves the status `unknown`, which no
/// promotion state treats as closed.
fn foreign_promotions(
    events: &[JournalEvent],
    filename: &str,
    ledgers: &mut ForeignLedgers,
) -> Vec<InventoryPromotion> {
    events
        .iter()
        .filter(|event| {
            event.event == "promoted" && event.file.as_deref() == Some(filename) && event.known()
        })
        .filter_map(|event| event.promotion.as_ref())
        .map(|promotion| {
            let change = ledgers.change(promotion);
            InventoryPromotion {
                change_id: promotion.change_id.clone(),
                status: match &change {
                    Some(change) if change.is_closed() => "closed",
                    Some(_) => "open",
                    None => "unknown",
                }
                .to_string(),
                basis: promotion.basis.clone(),
                brief_event_id: promotion.brief_event_id.clone(),
                brief_version: None,
                slice: promotion.slice.clone(),
                source_digest: None,
                plan_source: None,
                stage: change
                    .as_ref()
                    .map_or_else(|| "unknown".to_string(), stage_label),
                closure: change.and_then(|change| change.closure),
                repository_id: Some(promotion.repository_id.clone()),
                anchor: promotion.anchor.clone(),
            }
        })
        .collect()
}

/// Promoting ledgers read once per anchor for one observation, each judged by
/// one privilege scope for the whole observation.
#[derive(Default)]
struct ForeignLedgers {
    stores: HashMap<String, Option<ForeignLedger>>,
}

struct ForeignLedger {
    store: Store,
    scope: std::cell::OnceCell<Option<std::sync::Arc<crate::import_authorization::PrivilegeScope>>>,
}

impl ForeignLedgers {
    fn change(&mut self, promotion: &ForeignPromotion) -> Option<ChangeState> {
        let anchor = promotion.anchor.as_deref()?;
        let ledger = self
            .stores
            .entry(anchor.to_string())
            .or_insert_with(|| {
                Store::resolve_root(Path::new(anchor))
                    .ok()
                    .and_then(|root| Store::open_at_for(&root, Path::new(anchor)).ok().flatten())
                    .map(|store| ForeignLedger {
                        store,
                        scope: Default::default(),
                    })
            })
            .as_ref()
            .filter(|ledger| ledger.store.repository_id == promotion.repository_id)?;
        let store = &ledger.store;
        let rewrites = store.rewrites().ok()?;
        let scope = ledger
            .scope
            .get_or_init(|| store.privilege_scope().ok())
            .as_ref()?;
        store
            .project_state_in(
                scope,
                &store.load_events(&promotion.change_id).ok()?,
                &rewrites,
            )
            .ok()
    }
}

fn project_inventory(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    all_artifacts: bool,
) -> Result<JournalInventory> {
    project_inventory_bounded(ctx, hot, project, file, archived, kind, all_artifacts, None)
}

#[allow(clippy::too_many_arguments)]
fn project_inventory_bounded(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    all_artifacts: bool,
    max_items: Option<usize>,
) -> Result<JournalInventory> {
    if let Some(kind) = kind {
        if !is_actionable_kind(kind) {
            bail!("--kind {kind} is not actionable; inventory accepts todo|handoff|plan|discussion|later|feature-request|feedback");
        }
    }
    if let Some(file) = file {
        if file.contains(['/', '\\']) || parse_artifact_name(file).is_none() {
            bail!("{file:?} is not a journal artifact filename");
        }
    }
    let hot = hot.to_path_buf();
    let selected_dir = if archived {
        archive_dir(&hot)
    } else {
        hot.clone()
    };
    let events = read_events(&hot)?;
    let observed = Utc::now();
    let (ledger, changes, rewrites) = match Store::resolve_root(project) {
        Ok(root) => match Store::open_at_for(&root, project) {
            Ok(Some(store)) => {
                let rewrites = store.rewrites().ok();
                let loaded = rewrites
                    .as_ref()
                    .context("rewrite map unreadable")
                    .and_then(|_| all_changes_in(&store));
                let reason = loaded.as_ref().err().map(|e| format!("{e:#}"));
                let changes = loaded.unwrap_or_default();
                let state = if reason.is_none() {
                    "readable"
                } else {
                    "unreadable"
                };
                (InventoryLedger { state, reason }, changes, rewrites)
            }
            Ok(None) => (
                InventoryLedger {
                    state: "absent",
                    reason: None,
                },
                Vec::new(),
                Some(crate::rewrite::RewriteMap::default()),
            ),
            Err(error) => (
                InventoryLedger {
                    state: "unreadable",
                    reason: Some(error.to_string()),
                },
                Vec::new(),
                None,
            ),
        },
        Err(error) => (
            InventoryLedger {
                state: "unreadable",
                reason: Some(error.to_string()),
            },
            Vec::new(),
            None,
        ),
    };
    let lanes = lanes_from_journal(&events, observed);
    let caller = {
        let (harness, session) = identity(ctx);
        harness
            .zip(session)
            .map(|(harness, session)| LaneOwner { harness, session })
    };
    let question_rows = questions_with_disposition_from(&hot, &events)?;
    let all_questions = questions_from(&hot, &events, true)?;
    let current_revision = gitio::head_if_present(project).ok().flatten();
    let open_changes: Vec<_> = changes.iter().filter(|c| !c.is_closed()).cloned().collect();
    let names = if let Some(file) = file {
        if !selected_dir.join(file).is_file() {
            bail!("no such artifact {file} in {}", selected_dir.display());
        }
        vec![file.to_string()]
    } else {
        let pinned = pins::pinned_files(&events);
        let mut names: Vec<String> = sorted_artifact_names(&selected_dir)?
            .into_iter()
            .filter(|name| {
                parse_artifact_name(name).is_some_and(|(_, _, file_kind)| {
                    kind.is_none_or(|wanted| wanted == file_kind)
                        && (all_artifacts || is_actionable_kind(&file_kind))
                        && (all_artifacts || archived || !is_consumed(&events, name))
                        && (all_artifacts || !pinned.contains(name))
                })
            })
            .collect();
        if let Some(max_items) = max_items {
            names.truncate(max_items);
        }
        names
    };
    let mut items = Vec::new();
    let mut patchset_citations: BTreeMap<String, Vec<PatchsetCitation>> = BTreeMap::new();
    let mut foreign_ledgers = ForeignLedgers::default();
    for name in names {
        ensure_storage_settled(&hot, &events, &name)?;
        let Some((ts, topic, file_kind)) = parse_artifact_name(&name) else {
            continue;
        };
        let claims = artifact_claims(&events, &name);
        let superseded = superseded_checkpoints(&claims);
        let (availability, claim_history) = if pending_transition(&hot, &events, &name) {
            (Availability::PendingTransition, None)
        } else {
            artifact_availability(&events, &name, &claims, observed)
        };
        let (resolution_value, resolution_basis) = artifact_resolution(&events, &name);
        let (last_position_at, has_archived_positions) = position_metadata(&events, &name);
        let questions = question_rows
            .iter()
            .filter(|question| question.question.file == name)
            .cloned()
            .collect();
        // Reading the body is part of the observation: an unreadable file
        // must not be presented as a successfully observed empty heading.
        std::fs::read_to_string(selected_dir.join(&name))
            .with_context(|| format!("cannot read artifact {name}"))?;
        let mut checkpoint_tips = Vec::new();
        let mut blockers = Vec::new();
        for claim in &claims {
            for tip in claim.tip_checkpoints(&superseded) {
                checkpoint_tips.push(serde_json::json!({"claim_id": claim.state.claim_id, "claim_open": claim.is_open(), "checkpoint": tip}));
            }
            if let Some(blocker) = &claim.blocker {
                blockers.push(serde_json::json!({"claim_id": claim.state.claim_id, "claim_open": claim.is_open(), "reference": blocker, "typed": artifact_blocker_ref(blocker)}));
            }
            for checkpoint in &claim.checkpoints {
                if let Some(blocker) = &checkpoint.blocker {
                    blockers.push(serde_json::json!({"claim_id": claim.state.claim_id, "claim_open": claim.is_open(), "checkpoint_id": checkpoint.checkpoint_id, "reference": blocker, "typed": artifact_blocker_ref(blocker)}));
                }
            }
        }
        let amendments = Amendments::collect(&events, &name);
        let promotions = (ledger.state != "unreadable").then(|| {
            let mut promotions = inventory_promotions(&changes, &name);
            promotions.extend(foreign_promotions(&events, &name, &mut foreign_ledgers));
            promotions
        });
        let citations = if ledger.state != "unreadable" {
            inventory_citations(&changes, &name)
        } else {
            Vec::new()
        };
        if !citations.is_empty() {
            patchset_citations.insert(name.clone(), citations);
        }
        let promotion_state = promotion_state_of(&file_kind, promotions.as_deref());
        let question_history = all_questions.iter().filter(|q| q.file == name).map(|question| {
            let answer = amendments.settlement(&question.question);
            let state = if answer.is_none() { "unanswered" } else if amendments.answer_stands(&question.question) { "answered" } else { "retracted" };
            serde_json::json!({"question": question, "state": state, "answer": answer.and_then(|settlement| amendments.answer_field(&question.question, "option", settlement.option.as_deref()))})
        }).collect();
        items.push(ArtifactEntry {
            file: name.clone(),
            timestamp: ts.clone(),
            filed_at: filed_at_of(&ts),
            timestamp_status: TimestampStatus::classify(&ts).as_str(),
            topic: topic.clone(),
            kind: Some(file_kind.clone()),
            heading: amended_heading(&events, &selected_dir, &name),
            age_seconds: if file_kind == "discussion" {
                discussion_age_seconds(observed, &ts, &name, &events)
            } else {
                artifact_age_seconds(observed, &ts)
            },
            lane: lane_for_topic(&lanes, &topic, caller.as_ref()),
            change: change_annotation(&open_changes, &topic, &name),
            verification: verification_stamp(
                &events,
                &name,
                current_revision.as_deref(),
                rewrites.as_ref(),
            ),
            amendments: standing_amendments(
                &events,
                &name,
                &parse_artifact_name(&name)
                    .map(|(_, _, kind)| kind)
                    .unwrap_or_default(),
            ),
            sources: queue_sources(&events, &name),
            claims,
            availability: Some(availability),
            claim_history,
            storage: if archived {
                "archived".to_string()
            } else {
                "hot".to_string()
            },
            resolution: resolution_value,
            resolution_basis,
            last_position_at,
            has_archived_positions,
            questions,
            promotions,
            promotion_state,
            feedback_key: artifact_feedback_key(&events, &name),
            route: artifact_feedback_route(&events, &name),
            facts: InventoryFacts {
                observed_at: Some(observed),
                tier: Some(match file_kind.as_str() {
                    LATER_KIND => "later",
                    FEATURE_REQUEST_KIND => "feature-request",
                    FEEDBACK_KIND => "feedback",
                    _ => "primary",
                }),
                ledger: Some(ledger.clone()),
                checkpoint_tips,
                blockers,
                question_history,
            },
        });
    }
    Ok(JournalInventory {
        schema: "arc-journal-inventory/6",
        journal_dir: hot.display().to_string(),
        anchor: project.is_dir().then(|| project.display().to_string()),
        observed_at: observed.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        ledger,
        items,
        patchset_citations,
        questions: question_rows,
        events,
    })
}

/// Every artifact the selected store holds, with the inventory projection's
/// storage, resolution, claim, and promotion facts. Shared with the workspace
/// reconciliation so one projection answers what a project tour would.
pub(crate) fn inventory_artifacts(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    archived: bool,
) -> Result<Vec<ArtifactEntry>> {
    Ok(project_inventory(ctx, hot, project, None, archived, None, true)?.items)
}

/// A lightweight library row. Events supply amendments and fate; reading a
/// body is limited to the same first-heading lookup the actionable rows use.
#[derive(Debug, Serialize)]
pub(crate) struct LibraryEntry {
    file: String,
    path: String,
    #[serde(skip)]
    pub(crate) heading: Option<String>,
    kind: String,
    pub(crate) topic: String,
    timestamp: String,
    filed_at: Option<String>,
    changed_at: Option<DateTime<Utc>>,
    storage: &'static str,
    status: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    superseded_by_relocated: bool,
}

/// All hot and archived artifacts, plus recorded relocation tombstones, in
/// descending filename order. Each artifact's events are indexed once, so a
/// library read does not reconcile every body or scan the whole log per row.
pub(crate) fn library_artifacts(hot: &Path) -> Result<Vec<LibraryEntry>> {
    let events = read_events(hot)?;
    let indexed = FileIndex::new(&events);
    let facts = reconciliation_facts_from(hot, &events);
    let cold = archive_dir(hot);
    let mut locations = BTreeMap::new();
    for (dir, storage) in [(cold.as_path(), "archived"), (hot, "hot")] {
        for file in sorted_artifact_names(dir)? {
            locations.insert(file, (dir.to_path_buf(), storage));
        }
    }
    for (file, destination) in &facts.relocated {
        let path = Path::new(destination);
        if let Some(parent) = path.parent() {
            locations.insert(file.clone(), (parent.to_path_buf(), "relocated"));
        }
    }
    let mut rows = Vec::with_capacity(locations.len());
    for (file, (dir, storage)) in locations.into_iter().rev() {
        let Some((timestamp, topic, kind)) = parse_artifact_name(&file) else {
            continue;
        };
        let related = indexed.of(&file);
        let (resolution, resolution_basis) = artifact_resolution(related, &file);
        let superseded_by = facts.successors.get(&file).cloned();
        let status = if storage == "relocated" {
            "relocated"
        } else if superseded_by.is_some() {
            "superseded"
        } else if facts.consumed.contains_key(&file) {
            "consumed"
        } else if storage == "archived" {
            "archived"
        } else if is_actionable_kind(&kind) || resolution.as_deref() == Some("unresolved") {
            "unresolved"
        } else {
            "present"
        };
        let path = facts
            .relocated
            .get(&file)
            .map_or_else(|| dir.join(&file), PathBuf::from);
        let heading = if storage == "relocated" {
            Amendments::collect(related, &file)
                .title()
                .map(|title| format!("# {title}"))
                .or_else(|| first_heading(&path))
        } else {
            amended_heading(related, &dir, &file)
        };
        rows.push(LibraryEntry {
            filed_at: filed_at_of(&timestamp),
            pinned: pins::is_pinned(related, &file),
            changed_at: related
                .iter()
                .filter(|event| event.known())
                .filter_map(JournalEvent::timestamp)
                .max(),
            path: std::path::absolute(path)?.display().to_string(),
            file,
            heading,
            kind,
            topic,
            timestamp,
            storage,
            status,
            resolution,
            resolution_basis,
            superseded_by_relocated: superseded_by
                .as_ref()
                .is_some_and(|successor| facts.relocated.contains_key(successor)),
            superseded_by,
        });
    }
    Ok(rows)
}

/// What the event log says about an artifact's place in the queues, for a
/// reconciliation across two collections: which files a consumption terminal
/// closed, and which file a transition superseded. The events live in the hot
/// journal whichever store holds the artifact, so a cold artifact keeps its
/// explanation.
#[derive(Default)]
pub(crate) struct ReconciliationFacts {
    /// Consumption outcome per consumed artifact filename.
    pub consumed: HashMap<String, String>,
    /// Successor filename per superseded artifact filename.
    pub successors: HashMap<String, String>,
    /// Destination per artifact relocated out of the journal.
    pub relocated: HashMap<String, String>,
}

pub(crate) fn reconciliation_facts(dir: &Path) -> Result<ReconciliationFacts> {
    Ok(reconciliation_facts_from(dir, &read_events(dir)?))
}

fn reconciliation_facts_from(dir: &Path, events: &[JournalEvent]) -> ReconciliationFacts {
    let mut facts = ReconciliationFacts::default();
    let mut transition_successors: HashSet<String> = HashSet::new();
    let mut active_by_file: HashMap<&str, Vec<ActiveConsumption<'_>>> = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        match event.event.as_str() {
            "consumed" if is_valid_consumption_event(event) => {
                let id = event.consumption_id();
                let list = active_by_file.entry(file).or_default();
                if let Some(existing) = list
                    .iter_mut()
                    .find(|entry| entry.id.is_some() && entry.id == id)
                {
                    existing.index = index;
                    existing.event = event;
                } else {
                    list.push(ActiveConsumption { index, id, event });
                }
            }
            "reopened" => {
                if let Some(list) = active_by_file.get_mut(file) {
                    match event.reopens.as_deref() {
                        Some(target) => list.retain(|entry| entry.id.as_deref() != Some(target)),
                        None => list.clear(),
                    }
                }
            }
            "transition" => {
                if let Some(source) = event.supersedes.as_deref() {
                    transition_successors.insert(source.to_string());
                    facts
                        .successors
                        .entry(source.to_string())
                        .or_insert_with(|| file.to_string());
                }
            }
            "relocated" => {
                facts.relocated.insert(
                    file.to_string(),
                    event.storage_destination.clone().unwrap_or_default(),
                );
            }
            _ => {}
        }
    }
    for (file, active) in active_by_file {
        let Some(standing) = select_standing_consumption(&active).map(|entry| entry.event) else {
            continue;
        };
        if let Some(outcome) = standing.outcome.as_deref() {
            facts.consumed.insert(file.to_string(), outcome.to_string());
            // A superseded consumption that names an artifact this journal
            // holds as what resolved it records that artifact as its successor,
            // as a transition records the artifact it wrote. A name the
            // journal does not hold, or one that is not a bare artifact name,
            // records none.
            let successor = standing.decision.as_deref().filter(|decision| {
                outcome == "superseded"
                    && standing.decision_project.is_none()
                    && artifact_body_path(dir, decision).is_some()
            });
            if let Some(successor) = successor {
                if !transition_successors.contains(file) {
                    facts
                        .successors
                        .insert(file.to_string(), successor.to_string());
                }
            }
        }
    }
    facts
}

fn inventory(
    ctx: &Ctx,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    json: bool,
) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let project = resolution.anchor.as_deref().unwrap_or(&ctx.cwd);
    let mut report = project_inventory(
        ctx,
        &resolution.directory,
        project,
        file,
        archived,
        kind,
        false,
    )?;
    report.anchor = resolution.anchor.map(|p| p.display().to_string());
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "ledger: {}{}",
            report.ledger.state,
            report
                .ledger
                .reason
                .as_ref()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default()
        );
        for item in &report.items {
            render_open_entry(item);
            for citation in report
                .patchset_citations
                .get(&item.file)
                .into_iter()
                .flatten()
            {
                println!(
                    "  cited by {} {} ({}){}",
                    citation.change_id,
                    citation.patchset_id,
                    citation.digest,
                    citation
                        .via
                        .map(|via| format!(", via {}", via.as_str()))
                        .unwrap_or_default()
                );
            }
        }
        if report.items.is_empty() {
            println!("no inventory items");
        }
    }
    Ok(0)
}

/// What the four tiers mean, printed above the queue so a reader who has
/// never seen the kind vocabulary can act on it. `open` carries work a future
/// session is expected to pick up; `later`, `feature-request`, and `feedback`
/// sit apart until someone chooses to triage or spend on them.
const OPEN_TIER_LEGEND: &str =
    "tiers: open = todo|handoff|plan|discussion, plus artifacts of the retired \
inbox kind (work awaiting a session); later = parked; \
feature-request = unbuilt proposals; feedback = tool/workflow observations. \
A discussion argues a proposal to a decision and collects positions; \
a feature-request is the unbuilt proposal itself; \
a feedback report is an observation to triage (`journal transition` or `consume --outcome discarded`). \
Take one up with `arc begin <slug> --from-journal <file>`.";

/// One `journal open` line: the artifact's filename and age, then its heading
/// and any change/lane/verification annotations. The filename is the one the
/// journal holds, so `arc journal show` reads the row as printed.
pub(crate) fn render_open_entry(f: &ArtifactEntry) {
    render_open_entry_at(f, "");
}

/// A `journal open` line whose artifact `prefix` addresses: empty in the
/// project's own journal, `<project>::` or `<journal-dir>::` in a view across
/// projects, so a queue reads the same whichever command printed it.
pub(crate) fn render_open_entry_at(f: &ArtifactEntry, prefix: &str) {
    let age = f.age_seconds.map_or_else(String::new, |seconds| {
        format!(" ({} old)", format_age(seconds))
    });
    println!(
        "  {prefix}{}{}  {}{}{}{}{}{}{}",
        f.file,
        age,
        f.heading.as_deref().unwrap_or(""),
        render_feedback_route(f.route.as_deref()),
        render_change(f.change.as_ref()),
        render_artifact_lane(f.lane.as_ref()),
        render_artifact_claims(&f.claims, f.facts.observed_at.unwrap_or_else(Utc::now)),
        render_verification(f.verification.as_ref()),
        render_amendments(f.amendments)
    );
    if let Some(tier) = f.facts.tier {
        println!(
            "    {tier} · {} · {} · resolution: {}",
            f.storage,
            f.availability.map(|a| a.label()).unwrap_or("unknown"),
            f.resolution.as_deref().unwrap_or("unknown")
        );
        match &f.promotions {
            Some(promotions) => {
                for promotion in promotions {
                    println!(
                        "    promotion: {} ({}, {}){}",
                        promotion.change_id,
                        promotion.basis,
                        promotion.stage,
                        promotion
                            .repository_id
                            .as_deref()
                            .map(|repository| format!(
                                " in repository {repository}{}",
                                promotion
                                    .anchor
                                    .as_deref()
                                    .map(|anchor| format!(" at {anchor}"))
                                    .unwrap_or_default()
                            ))
                            .unwrap_or_default()
                    );
                }
            }
            None => println!("    promotion coverage: unknown"),
        }
        if let Some(state) = f.promotion_state {
            println!("    promotions: {}", state.label());
        }
        if !f.facts.blockers.is_empty() || !f.facts.checkpoint_tips.is_empty() {
            println!(
                "    recorded blockers: {} · checkpoint tips: {}",
                f.facts.blockers.len(),
                f.facts.checkpoint_tips.len()
            );
        }
    }
}

/// How many positions still stand on a filed claim.
///
/// A claim collects positions as amendments to what it says, so a row that
/// carries the count distinguishes one amended three times from one filed
/// once. A discussion is argued by positions rather than amended by them, and
/// its count is the whole `discussion` view, so it has none here.
fn standing_amendments(events: &[JournalEvent], filename: &str, kind: &str) -> Option<usize> {
    if kind == JournalKind::Discussion.as_str() {
        return None;
    }
    let amendments = Amendments::collect(events, filename);
    let standing = position_events(events, filename)
        .into_iter()
        .filter(|event| !amendments.position_retracted(event))
        .count();
    (standing > 0).then_some(standing)
}

fn render_amendments(amendments: Option<usize>) -> String {
    amendments.map_or_else(String::new, |count| format!(" [amended ×{count}]"))
}

fn render_feedback_route(route: Option<&str>) -> String {
    route.map_or_else(String::new, |route| format!(" [route: {route}]"))
}

fn lane_for_topic(
    lanes: &[LaneEntry],
    topic: &str,
    caller: Option<&LaneOwner>,
) -> Option<ArtifactLane> {
    lanes
        .iter()
        .find(|lane| {
            lane.state == "live"
                && (lane.topic == topic || lane.scope.iter().any(|item| item == topic))
        })
        .map(|lane| ArtifactLane {
            topic: lane.topic.clone(),
            owner: lane.owner.clone(),
            this_session: caller == Some(&lane.owner),
        })
}

fn render_change(change: Option<&ChangeRef>) -> String {
    match change {
        Some(change) => format!(" [change {}: {}]", change.id, change.status),
        None => String::new(),
    }
}

fn render_artifact_lane(lane: Option<&ArtifactLane>) -> String {
    let Some(lane) = lane else {
        return String::new();
    };
    if lane.this_session {
        format!(" [lane: {} — this session]", lane.topic)
    } else {
        let short_session: String = lane.owner.session.chars().take(8).collect();
        format!(
            " [lane: {} — {} {}, external]",
            lane.topic, lane.owner.harness, short_session
        )
    }
}

/// The stamp as a queue row reads it: who checked this, how long ago, and
/// whether the answer still holds. A row is scanned, not studied, so the
/// revision is abbreviated and the session is left to `--json` — a line long
/// enough to wrap costs more than the identifiers it carries are worth.
fn render_verification(verification: Option<&VerificationStamp>) -> String {
    let Some(verification) = verification else {
        return String::new();
    };
    let age = DateTime::parse_from_rfc3339(&verification.timestamp)
        .ok()
        .map(|timestamp| {
            Utc::now()
                .signed_duration_since(timestamp.with_timezone(&Utc))
                .num_seconds()
                .max(0) as u64
        })
        .map(format_age)
        .map(|age| format!(" {age} ago"))
        .unwrap_or_default();
    let checker = verification.actor.clone().unwrap_or_else(|| {
        crate::coordinate::display_model(
            verification.harness.as_deref(),
            verification.model.as_deref(),
            verification.session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        )
    });
    // Where a check was made is part of what it claims: a fork's head is not
    // the anchor's, and the row says so instead of letting a reader assume
    // the revision is one they can look up on the project's line of history.
    if let Some(scope) = verification.scope.as_deref() {
        let scope = scope
            .strip_prefix("fork:")
            .map(|slug| format!("fork {slug}"));
        if let (Some(revision), Some(scope)) = (&verification.revision, scope) {
            return format!(
                " [verified at {} in {scope}{age} by {checker}]",
                short_revision(revision)
            );
        }
    }
    // Only a stamp that has stopped holding needs saying. A current one is
    // already what "verified" means, and an unrevisioned one cannot be
    // compared at all — the missing revision says so without a second word.
    match (&verification.revision, verification.moved) {
        (None, _) => format!(" [verified by {checker}{age}, no revision]"),
        (Some(revision), Some(false)) => format!(
            " [verified at {}{age} by {checker}]",
            short_revision(revision)
        ),
        (Some(revision), Some(true)) => format!(
            " [verified at {}{age} by {checker}; anchor moved since]",
            short_revision(revision)
        ),
        (Some(revision), None) => format!(
            " [verified at {}{age} by {checker}; anchor comparison unknown]",
            short_revision(revision)
        ),
    }
}

fn short_revision(revision: &str) -> &str {
    &revision[..revision.len().min(8)]
}

#[derive(Serialize)]
struct ListEntry {
    file: String,
    timestamp: String,
    topic: String,
    kind: String,
    heading: Option<String>,
    consumed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<String>,
}

#[derive(Serialize)]
struct ListItems {
    dir: String,
    artifacts: Vec<ListEntry>,
}

/// The general artifact listing the kind-specific views (`open`, `memories`)
/// are special cases of: every artifact in the hot journal dir, newest first,
/// with its consumption state. Read-only; derives everything from filenames
/// and the event log.
fn list(ctx: &Ctx, kind: Option<String>, json: bool) -> Result<i32> {
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let mut artifacts: Vec<ListEntry> = Vec::new();
    for name in sorted_artifact_names(&dir)? {
        let Some((ts, topic, file_kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if let Some(kind) = kind.as_deref() {
            if file_kind != kind {
                continue;
            }
        }
        let heading = amended_heading(&events, &dir, &name);
        let consumed = consumption(&events, &name);
        let route = artifact_feedback_route(&events, &name);
        artifacts.push(ListEntry {
            file: name,
            timestamp: ts,
            topic,
            kind: file_kind,
            heading,
            consumed,
            route,
        });
    }

    if json {
        let out = ListItems {
            dir: dir.display().to_string(),
            artifacts,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_dir_header(&dir);
        println!("artifacts (newest first):");
        if artifacts.is_empty() {
            println!("  (none)");
        }
        for entry in &artifacts {
            let heading = entry.heading.as_deref().unwrap_or("");
            let route = render_feedback_route(entry.route.as_deref());
            let consumed = entry
                .consumed
                .as_deref()
                .map(|outcome| format!("  [consumed: {outcome}]"))
                .unwrap_or_default();
            println!("  {}  {}{}{}", entry.file, heading, route, consumed);
        }
    }
    Ok(0)
}

/// A position or evidence section in the artifact's Markdown.
struct ArtifactEntryBlock<'a> {
    kind: &'static str,
    id: Option<String>,
    heading: &'a str,
    body: &'a str,
}

fn entry_heading(line: &str) -> Option<(&'static str, Option<String>)> {
    let line = markdown_syntax_line(line)?;
    for (kind, heading, valid) in [
        (
            "position",
            "### Position",
            valid_position_id as fn(&str) -> bool,
        ),
        (
            "evidence",
            "### Evidence",
            valid_evidence_id as fn(&str) -> bool,
        ),
    ] {
        if let Some(rest) = line.strip_prefix(heading) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                let id = rest.split_whitespace().next().filter(|id| valid(id));
                return Some((kind, id.map(str::to_string)));
            }
        }
    }
    None
}

/// Quoted examples are prose; recorded entry markers terminate an open fence.
fn artifact_entry_blocks<'a>(
    body: &'a str,
    events: &[JournalEvent],
    filename: &str,
) -> Vec<ArtifactEntryBlock<'a>> {
    let mut blocks = Vec::new();
    let mut open: Option<(&str, Option<String>, &str, usize)> = None;
    let mut scan = EntryScan::default();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let heading = entry_heading(line);
        let start = offset;
        offset += line.len();
        if quoted_entry_line(line, &mut scan, events, filename) {
            continue;
        }
        let trimmed = markdown_syntax_line(line).unwrap_or("");
        let boundary = heading.is_some()
            || [
                "### Question",
                "### Answer",
                "### Correction",
                "### Retraction",
                "### Work checkpoint",
            ]
            .iter()
            .any(|prefix| {
                trimmed
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(char::is_whitespace))
            });
        if boundary {
            if let Some((kind, id, heading, content)) = open.take() {
                blocks.push(ArtifactEntryBlock {
                    kind,
                    id,
                    heading,
                    body: entry_body(&body[content..start]),
                });
            }
        }
        if let Some((kind, id)) = heading {
            open = Some((kind, id, line.trim_end(), offset));
        }
    }
    if let Some((kind, id, heading, content)) = open {
        blocks.push(ArtifactEntryBlock {
            kind,
            id,
            heading,
            body: entry_body(&body[content..]),
        });
    }
    blocks
}

/// An entry's text without its leading blank lines or trailing whitespace;
/// indentation on the first line is content.
fn entry_body(text: &str) -> &str {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    text[start..].trim_end()
}

fn entry_id(event: &JournalEvent) -> Option<&str> {
    match event.event.as_str() {
        "position" => event.position_id.as_deref(),
        "evidence" => event.evidence_id.as_deref(),
        _ => None,
    }
}

/// Match both halves of each entry across all artifact kinds and storage tiers.
/// A tombstone whose body is still in the journal is an interrupted
/// relocation, and a redaction whose result the body does not hold is an
/// interrupted redaction; rerunning either command finishes it.
fn inspect_relocations_and_redactions(
    hot: &Path,
    cold: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    let mut files: Vec<&str> = events
        .iter()
        .filter(|event| event.known() && matches!(event.event.as_str(), "relocated" | "redacted"))
        .filter_map(|event| event.file.as_deref())
        .collect();
    files.sort();
    files.dedup();
    for file in files {
        if relocation(events, file).is_some() {
            if [
                hot.join(file),
                cold.join(file),
                transition_body_path(hot, file),
            ]
            .iter()
            .any(|path| path.exists())
            {
                problems.push(DoctorFinding {
                    code: "relocated-body-present",
                    detail: format!("{file}: rerun `arc journal relocate` to finish removing it"),
                });
            }
            continue;
        }
        let Some(last) = events
            .iter()
            .rev()
            .filter(|event| event.known() && event.file.as_deref() == Some(file))
            .find_map(JournalEvent::redaction)
        else {
            continue;
        };
        let Some(path) = artifact_body_path(hot, file) else {
            continue;
        };
        if body_digest(&path)? == last.before {
            problems.push(DoctorFinding {
                code: "unapplied-redaction",
                detail: format!("{file}: rerun `arc journal redact` to finish rewriting it"),
            });
        }
    }
    Ok(())
}

fn inspect_entry_blocks(
    hot: &Path,
    cold: &Path,
    events: &[JournalEvent],
    problems: &mut Vec<DoctorFinding>,
) -> Result<()> {
    relations::inspect(hot, events, problems);
    if let Err(error) = check_evidence_keys(events) {
        problems.push(DoctorFinding {
            code: "ambiguous-evidence-receipt",
            detail: error.to_string(),
        });
    }
    let mut files = BTreeSet::new();
    for dir in [hot, cold] {
        if !dir.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let file = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && parse_artifact_name(&file).is_some() {
                files.insert(file);
            }
        }
    }
    for event in events
        .iter()
        .filter(|event| event.known() && matches!(event.event.as_str(), "position" | "evidence"))
    {
        if let Some(file) = event.file.as_ref() {
            files.insert(file.clone());
        }
    }
    // A relocated artifact's entries left with its body.
    files.retain(|file| relocation(events, file).is_none());
    for file in files {
        let body = artifact_body_path(hot, &file)
            .map(std::fs::read_to_string)
            .transpose()?;
        if let Some(text) = &body {
            if let Err(error) = check_evidence_blocks(text, events, &file) {
                problems.push(DoctorFinding {
                    code: "invalid-evidence-receipt",
                    detail: format!("{error:#}"),
                });
            }
        }
        let blocks = body
            .as_deref()
            .map(|body| artifact_entry_blocks(body, events, &file))
            .unwrap_or_default();
        let recorded: Vec<_> = events
            .iter()
            .filter(|event| {
                event.known()
                    && event.file.as_deref() == Some(&file)
                    && matches!(event.event.as_str(), "position" | "evidence")
            })
            .collect();
        for block in &blocks {
            if !recorded.iter().any(|event| {
                event.event == block.kind
                    && block.id.is_some()
                    && entry_id(event) == block.id.as_deref()
            }) {
                problems.push(DoctorFinding {
                    code: if block.kind == "evidence" {
                        "unrecorded-evidence-block"
                    } else {
                        "unrecorded-position-block"
                    },
                    detail: format!("{file}: {}", block.id.as_deref().unwrap_or(block.heading)),
                });
            }
        }
        for event in recorded {
            if !blocks.iter().any(|block| {
                block.kind == event.event
                    && block.id.is_some()
                    && block.id.as_deref() == entry_id(event)
            }) {
                problems.push(DoctorFinding {
                    code: if event.event == "evidence" {
                        "detached-evidence-event"
                    } else {
                        "detached-position-event"
                    },
                    detail: format!(
                        "{file}: {}",
                        entry_id(event).unwrap_or("entry without an ID")
                    ),
                });
            }
        }
    }
    Ok(())
}

fn structured_entries(
    kind: &str,
    blocks: &[ArtifactEntryBlock<'_>],
    events: &[JournalEvent],
    file: &str,
    amendments: &Amendments,
) -> Vec<serde_json::Value> {
    let recorded: Vec<_> = events
        .iter()
        .filter(|event| event.known() && event.event == kind && event.file.as_deref() == Some(file))
        .collect();
    let describe = |block: Option<&ArtifactEntryBlock<'_>>, event: Option<&JournalEvent>| {
        let id = block
            .and_then(|block| block.id.as_deref())
            .or_else(|| event.and_then(entry_id));
        let field = |name, value| id.map_or(value, |id| amendments.field(id, name, value));
        let stance = block.and_then(|block| block_stance_word(block.body, events, file));
        let mut value = serde_json::json!({
            "id": id,
            "heading": block.map(|block| block.heading),
            "body": block.map(|block| block.body),
            "recorded_by": event.map(RecordedIdentity::from),
            "actor": field("actor", event.and_then(|event| event.actor.as_deref())),
            "model": field("model", event.and_then(|event| event.model.as_deref())),
            "retracted": id.is_some_and(|id| amendments.is_retracted(id)),
        });
        if kind == "evidence" {
            if let Some(event) = event.filter(|e| e.deployment.is_some()) {
                value["deployment_receipt"] = deployment::describe(event, events);
            }
            if let Some(event) = event.filter(|e| e.relation.is_some()) {
                value["link"] = relations::describe(event, events);
            }
            if let Some(event) = event.filter(|event| event.source.is_some()) {
                value["source"] = serde_json::json!(event.source);
                if let Some(key) = &event.item_key {
                    value["item_key"] = serde_json::json!(key);
                }
            }
            value["title"] = serde_json::json!(field(
                "title",
                event.and_then(|event| event.title.as_deref())
            ));
        }
        if kind == "position" {
            value["stance"] = serde_json::json!(field(
                "stance",
                stance.or_else(|| event.and_then(|event| event.stance.as_deref()))
            ));
            value["option"] = serde_json::json!(field(
                "option",
                event.and_then(|event| event.option.as_deref())
            ));
            value["ref"] = serde_json::json!(field(
                "ref",
                event.and_then(|event| event.reference.as_deref())
            ));
            value["question_id"] =
                serde_json::json!(event.and_then(|event| event.question_id.as_deref()));
        }
        value
    };
    let mut entries: Vec<_> = blocks
        .iter()
        .filter(|block| block.kind == kind)
        .map(|block| {
            let event = recorded
                .iter()
                .find(|event| block.id.is_some() && block.id.as_deref() == entry_id(event));
            describe(Some(block), event.copied())
        })
        .collect();
    entries.extend(
        recorded
            .into_iter()
            .filter(|event| {
                !blocks.iter().any(|block| {
                    block.kind == kind
                        && block.id.is_some()
                        && block.id.as_deref() == entry_id(event)
                })
            })
            .map(|event| describe(None, Some(event))),
    );
    entries
}

/// Read what an address names: one artifact from hot storage or its cold
/// archive, or one entry inside it. An unqualified argument that is neither a
/// filename nor an entry ID is a topic, read as its newest live artifact.
fn show(ctx: &Ctx, argument: &str, json: bool) -> Result<i32> {
    let Some(address) = JournalAddress::parse(argument)? else {
        return show_topic(ctx, argument, json);
    };
    match (address.file.as_deref(), address.entry.as_deref()) {
        (_, Some(id)) => show_entry(ctx, &address, id, json),
        (Some(file), None) => {
            let location = match address.journal {
                AddressJournal::Own => locate_artifact(ctx, file)?,
                _ => {
                    let (hot, foreign) = address.locate(ctx)?;
                    ArtifactLocation {
                        hot,
                        file: file.to_string(),
                        foreign,
                    }
                }
            };
            show_artifact(&location, json)
        }
        (None, None) => bail!("{argument:?} names neither an artifact nor an entry"),
    }
}

fn show_topic(ctx: &Ctx, topic: &str, json: bool) -> Result<i32> {
    // Somebody holding a topic rather than a filename is one command from
    // the answer, so the error names it. Teaching the grammar and stopping
    // leaves the caller to guess which verb takes the other shape.
    if valid_topic(topic) {
        if let Some(newest) = newest_live_under(ctx, topic)? {
            return show(ctx, &newest, json);
        }
        bail!(
            "no live artifact under topic {topic:?}\n\
             tip: `arc journal latest {topic}` also searches the cold archive, \
             `arc journal list` browses them all"
        );
    }
    bail!("{topic:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
}

fn show_artifact(location: &ArtifactLocation, json: bool) -> Result<i32> {
    let filename = location.file.as_str();
    let body = read_located_body(location)?;
    let events = read_events(&location.hot)?;
    if json {
        let metadata = planner_metadata(&body, &events, filename);
        let recorded = recorded_identity(&events, filename);
        let amendments = Amendments::collect(&events, filename);
        let blocks = artifact_entry_blocks(&body, &events, filename);
        let attachment_rows: Vec<serde_json::Value> =
            attachments::referenced_for_artifact(&body, &events, filename)
                .into_iter()
                .map(|id| match attachments::read_verified(&location.hot, &id) {
                    attachments::ReadOutcome::Available { bytes, .. } => serde_json::json!({
                        "path": id.rel_path(),
                        "sha256": id.digest(),
                        "media_type": id.format.media_type(),
                        "bytes": bytes.len(),
                        "status": "available",
                    }),
                    attachments::ReadOutcome::Missing => serde_json::json!({
                        "path": id.rel_path(),
                        "sha256": id.digest(),
                        "media_type": id.format.media_type(),
                        "bytes": null,
                        "status": "missing",
                    }),
                    attachments::ReadOutcome::Corrupt(reason) => serde_json::json!({
                        "path": id.rel_path(),
                        "sha256": id.digest(),
                        "media_type": id.format.media_type(),
                        "bytes": null,
                        "status": "corrupt",
                        "error": reason,
                    }),
                })
                .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-journal-artifact/3",
                "cited_by": relations::backlinks(&events,filename,None),
                "file": filename,
                "body": body,
                "attachments": attachment_rows,
                "positions": structured_entries("position", &blocks, &events, filename, &amendments),
                "evidence": structured_entries("evidence", &blocks, &events, filename, &amendments),
                "corrections": amendment_events(&events, filename).into_iter()
                    .filter(|event| event.event == "correction").collect::<Vec<_>>(),
                "retractions": amendment_events(&events, filename).into_iter()
                    .filter(|event| event.event == "retraction").collect::<Vec<_>>(),
                "planners": metadata.planners,
                "planner_status": metadata.status,
                "planner_correction_event": metadata.correction_event,
                "planner_sources": {"headers": metadata.headers, "recorded": metadata.recorded},
                "recorded_by": recorded,
            }))?
        );
        return Ok(0);
    }
    // Where the artifact came from is arc's record about it, not a line of the
    // Markdown anybody wrote, so it goes to the diagnostic stream: stdout stays
    // the body verbatim and `journal show <file> > <file>` still round-trips.
    for source in artifact_sources(&events, filename) {
        eprintln!(
            "source: {}{}",
            source.source.spec(),
            source
                .item_key
                .map(|key| format!(" item-key={key}"))
                .unwrap_or_default()
        );
    }
    print!("{body}");
    Ok(0)
}

/// Read one entry: the sections its ID heads, verbatim on stdout, with where
/// it lives and the amendments in force on stderr.
fn show_entry(ctx: &Ctx, address: &JournalAddress, id: &str, json: bool) -> Result<i32> {
    let (hot, _) = address.locate(ctx)?;
    let events = read_events(&hot)?;
    let Some(recording) = recorded_entry(&events, id) else {
        let qualified = !matches!(address.journal, AddressJournal::Own);
        return Err(missing_entry(&hot, qualified, id));
    };
    let Some(file) = recording.file.clone() else {
        bail!("the event recording {id} names no artifact");
    };
    if let Some(named) = address.file.as_deref().filter(|named| *named != file) {
        bail!(
            "{id} is recorded on {file}, not {named}; read it as {}{id}",
            address.prefix()
        );
    }
    if let Some(refusal) = relocated_refusal(&hot, &file) {
        return Err(refusal);
    }
    ensure_storage_settled(&hot, &events, &file)?;
    let Some(path) = artifact_body_path(&hot, &file) else {
        bail!(
            "{file}, which records {id}, is in neither {} nor its cold archive",
            hot.display()
        );
    };
    let storage = if path.parent() == Some(hot.as_path()) {
        "hot"
    } else {
        "cold"
    };
    let body = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let sections = entry_sections(&body, &events, &file, id);
    if sections.is_empty() {
        bail!(
            "{file} records {id}, but no section of its body is headed by it; \
             `arc journal doctor` reports the detached entry"
        );
    }
    let text = sections.join("\n\n");
    let amendments = Amendments::collect(&events, &file);
    let retraction = amendments.retraction(id);
    if json {
        let kind = entry_id_kind(id).unwrap_or_default();
        let entry = matches!(kind, "position" | "evidence")
            .then(|| {
                let blocks = artifact_entry_blocks(&body, &events, &file);
                structured_entries(kind, &blocks, &events, &file, &amendments)
                    .into_iter()
                    .find(|entry| entry["id"] == id)
            })
            .flatten();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-journal-entry/1",
                "cited_by": relations::backlinks(&events,&file,Some(id)),
                "address": format!("{}{id}", address.prefix()),
                "journal": hot.display().to_string(),
                "file": file,
                "storage": storage,
                "id": id,
                "kind": kind,
                "text": text,
                "recorded_by": RecordedIdentity::from(recording),
                "corrected": amendments.corrected_fields(id).into_iter()
                    .map(|(field, value)| serde_json::json!({"field": field, "value": value}))
                    .collect::<Vec<_>>(),
                "retracted": retraction.is_some(),
                "retraction_note": retraction,
                "entry": entry,
            }))?
        );
        return Ok(0);
    }
    let tier = if storage == "hot" {
        ""
    } else {
        ", cold archive"
    };
    eprintln!("entry: {id} in {file}{tier}");
    for (field, value) in amendments.corrected_fields(id) {
        eprintln!("corrected: {field} = {value}");
    }
    if let Some(note) = retraction {
        eprintln!("retracted: {note}");
    }
    println!("{text}");
    Ok(0)
}

#[derive(Serialize)]
struct LatestArtifact {
    schema: &'static str,
    file: String,
    dir: String,
    storage: &'static str,
    timestamp: String,
    topic: String,
    kind: String,
    heading: Option<String>,
    consumed: Option<String>,
    body: String,
}

/// One artifact a `latest` lookup could answer with.
#[derive(Clone)]
struct LatestCandidate {
    name: String,
    timestamp: String,
    kind: String,
}

/// The candidate a `latest` lookup answers with.
///
/// The newest timestamp wins across seconds. Inside one second filename order
/// cannot decide: the numeric suffix that keeps two artifacts apart sorts
/// before the bare name, so descending order reaches the earlier artifact
/// first. The event log decides instead. A transition records the artifact it
/// superseded, so the one candidate no event supersedes is the end of its
/// chain and answers the lookup; where the relation leaves more than one, or
/// none, the order the events filed the artifacts in decides. Artifacts no
/// event names keep the filename order, and a suffix is never an ordering of
/// its own.
fn latest_candidate(
    candidates: &[LatestCandidate],
    events: &[JournalEvent],
) -> Option<LatestCandidate> {
    let newest = candidates
        .iter()
        .map(|candidate| candidate.timestamp.as_str())
        .max()?;
    let same_second: Vec<&LatestCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.timestamp == newest)
        .collect();
    if let [only] = same_second.as_slice() {
        return Some((*only).clone());
    }
    // A candidate no recorded transition supersedes is the end of its chain.
    // The check crosses kinds: the artifact that superseded an older plan is
    // what makes the newer plan terminal.
    let superseded = |name: &str| {
        events
            .iter()
            .any(|event| event.supersedes.as_deref() == Some(name))
    };
    let terminals: Vec<&LatestCandidate> = same_second
        .iter()
        .copied()
        .filter(|candidate| !superseded(&candidate.name))
        .collect();
    if let [terminal] = terminals.as_slice() {
        return Some((*terminal).clone());
    }
    // Recording order decides. An artifact no event names keeps the filename
    // order, which is the order the candidates arrive in.
    let mut best: Option<&LatestCandidate> = None;
    let mut best_rank = 0;
    for candidate in same_second {
        let rank = events
            .iter()
            .position(|event| event.file.as_deref() == Some(candidate.name.as_str()))
            .map(|index| index + 1)
            .unwrap_or(0);
        if best.is_none() || rank > best_rank {
            best = Some(candidate);
            best_rank = rank;
        }
    }
    best.cloned()
}

/// Resolve the newest artifact under one topic. Hot storage is searched
/// before the cold archive and a hot match wins outright: an archived
/// artifact is by definition older work, so a newer archived stamp would
/// still be the wrong answer for "where did this topic get to".
fn latest(ctx: &Ctx, topic: &str, kind: Option<&str>, json: bool) -> Result<i32> {
    let hot = resolve_dir(&ctx.cwd)?;
    let cold = archive_dir(&hot);
    let events = read_events(&hot)?;

    for (dir, storage) in [(&hot, "hot"), (&cold, "cold")] {
        let candidates = topic_candidates(dir, topic, kind)?;
        let Some(found) = latest_candidate(&candidates, &events) else {
            continue;
        };
        let path = dir.join(&found.name);
        let body = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        if !json {
            print!("{body}");
            return Ok(0);
        }
        let resolved = LatestArtifact {
            schema: "arc-journal-latest/1",
            heading: amended_heading(&events, dir, &found.name),
            consumed: consumption(&events, &found.name),
            file: found.name,
            dir: dir.display().to_string(),
            storage,
            timestamp: found.timestamp,
            topic: topic.to_string(),
            kind: found.kind,
            body,
        };
        println!("{}", serde_json::to_string_pretty(&resolved)?);
        return Ok(0);
    }

    match kind {
        Some(kind) => bail!(
            "no {kind} artifact under topic {topic:?} in {} or its cold archive",
            hot.display()
        ),
        None => bail!(
            "no artifact under topic {topic:?} in {} or its cold archive",
            hot.display()
        ),
    }
}

/// The artifacts in `dir` under `topic`, of `kind` when one is named.
fn topic_candidates(dir: &Path, topic: &str, kind: Option<&str>) -> Result<Vec<LatestCandidate>> {
    Ok(sorted_artifact_names(dir)?
        .into_iter()
        .filter_map(|name| {
            let (timestamp, file_topic, file_kind) = parse_artifact_name(&name)?;
            (file_topic == topic && kind.is_none_or(|selected| file_kind == selected)).then_some(
                LatestCandidate {
                    name,
                    timestamp,
                    kind: file_kind,
                },
            )
        })
        .collect())
}

/// The newest live artifact under `topic`, said on stderr so a caller who
/// named a topic knows which artifact answered and how many there are.
fn newest_live_under(ctx: &Ctx, topic: &str) -> Result<Option<String>> {
    let hot = resolve_dir(&ctx.cwd)?;
    let candidates = topic_candidates(&hot, topic, None)?;
    let Some(found) = latest_candidate(&candidates, &read_events(&hot)?) else {
        return Ok(None);
    };
    eprintln!(
        "showing {}, the newest of {} live artifact(s) under topic {topic:?}; \
         `arc journal list` names them all",
        found.name,
        candidates.len()
    );
    Ok(Some(found.name))
}

/// Separates a journal directory from an artifact filename in a qualified
/// artifact reference.
pub(crate) const REFERENCE_SEPARATOR: &str = "::";

/// Where a journal artifact reference resolves.
///
/// A reference is a bare filename, resolved in the current project's journal,
/// or `<journal-dir>::<file>`, resolved in the journal at the absolute
/// directory `<journal-dir>` — the path `arc journal dir` prints in the
/// project that owns it. Every surface that names an artifact for promotion or
/// framing resolves through here, and records the reference as it was given,
/// so every later reader resolves it the same way.
pub(crate) struct ArtifactLocation {
    /// The hot directory of the journal the reference names.
    pub(crate) hot: PathBuf,
    /// The artifact's filename inside that journal, never a path.
    pub(crate) file: String,
    /// Whether `hot` is another project's journal. A foreign journal is read
    /// and recorded against, never bound to this project.
    pub(crate) foreign: bool,
}

/// The journal directory and filename of a qualified reference, or `None`
/// for a bare filename. Only an absolute directory qualifies, so the
/// `<project>::<file>` form `--decision` takes is never read as one.
pub(crate) fn split_qualified(reference: &str) -> Option<(&str, &str)> {
    let (dir, file) = reference.rsplit_once(REFERENCE_SEPARATOR)?;
    Path::new(dir).is_absolute().then_some((dir, file))
}

/// Separates an artifact filename from the entry it names in an address.
const ENTRY_SEPARATOR: char = '#';

/// Each entry ID prefix and the kind of entry it names.
const ENTRY_ID_KINDS: [(&str, &str); 6] = [
    ("pos-", "position"),
    ("evd-", "evidence"),
    ("q-", "question"),
    ("cp-", "checkpoint"),
    ("cor-", "correction"),
    ("ret-", "retraction"),
];

/// The kind of entry an ID names, when the value is one: a known prefix and a
/// lowercase ULID. Nothing shaped like an ID is ever read as a topic.
fn entry_id_kind(value: &str) -> Option<&'static str> {
    ENTRY_ID_KINDS.iter().find_map(|(prefix, kind)| {
        let ulid = value.strip_prefix(prefix)?;
        (ulid.len() == 26
            && ulid
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()))
        .then_some(*kind)
    })
}

/// The journal a read address names.
enum AddressJournal {
    /// The journal of the project the command runs in.
    Own,
    /// The journal at an absolute hot directory.
    Dir(PathBuf),
    /// The journal of a registered project, by slug or label.
    Project(String),
}

/// What `journal show` reads: `[<journal-dir>::|<project>::]<entry-id>` for
/// an entry, `[<journal-dir>::|<project>::]<file>` for an artifact. An entry ID
/// is unique within its journal; `<file>#<entry-id>` also names one, checked
/// against the artifact that records it.
///
/// A `<project>::` qualifier is a read convenience. A recorded reference names
/// the journal directory, since a project label can stop resolving or come to
/// match several projects.
struct JournalAddress {
    journal: AddressJournal,
    file: Option<String>,
    entry: Option<String>,
}

impl JournalAddress {
    /// The address `raw` spells, or `None` for an unqualified argument that is
    /// neither an artifact filename nor an entry ID, which is a topic.
    fn parse(raw: &str) -> Result<Option<Self>> {
        let (journal, rest) = match raw.rsplit_once(REFERENCE_SEPARATOR) {
            None => (AddressJournal::Own, raw),
            Some((qualifier, rest)) => {
                let journal = if Path::new(qualifier).is_absolute() {
                    AddressJournal::Dir(PathBuf::from(qualifier))
                } else if qualifier.is_empty() || qualifier.contains(['/', '\\']) {
                    bail!(
                        "{qualifier:?} in {raw} is neither an absolute journal directory \
                         nor a registered project"
                    );
                } else {
                    AddressJournal::Project(qualifier.to_string())
                };
                (journal, rest)
            }
        };
        let (file, entry) = match rest.split_once(ENTRY_SEPARATOR) {
            Some((file, entry)) => (Some(file), Some(entry)),
            None if entry_id_kind(rest).is_some() => (None, Some(rest)),
            None => (Some(rest), None),
        };
        if let Some(entry) = entry.filter(|entry| entry_id_kind(entry).is_none()) {
            bail!(
                "{entry:?} in {raw} is not an entry ID: pos-, evd-, q-, cp-, cor- or ret- \
                 followed by its ULID"
            );
        }
        if let Some(file) = file.filter(|file| parse_artifact_name(file).is_none()) {
            if matches!(journal, AddressJournal::Own) && entry.is_none() {
                return Ok(None);
            }
            bail!(
                "{file:?} in {raw} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)"
            );
        }
        Ok(Some(Self {
            journal,
            file: file.map(str::to_string),
            entry: entry.map(str::to_string),
        }))
    }

    /// The qualifier as spelled, with its separator, or empty for this
    /// project's journal.
    fn prefix(&self) -> String {
        match &self.journal {
            AddressJournal::Own => String::new(),
            AddressJournal::Dir(dir) => format!("{}{REFERENCE_SEPARATOR}", dir.display()),
            AddressJournal::Project(name) => format!("{name}{REFERENCE_SEPARATOR}"),
        }
    }

    /// The hot directory of the journal the address names, and whether it is
    /// another project's.
    fn locate(&self, ctx: &Ctx) -> Result<(PathBuf, bool)> {
        self.locate_from(resolve_dir(&ctx.cwd))
    }

    /// [`Self::locate`] given `own`, the journal the command runs in, as
    /// resolved once by a caller locating many addresses.
    fn locate_from(&self, own: Result<PathBuf>) -> Result<(PathBuf, bool)> {
        let hot = match &self.journal {
            AddressJournal::Own => return Ok((own?, false)),
            AddressJournal::Dir(dir) => {
                if !dir.is_dir() || !looks_like_a_journal(dir).unwrap_or(false) {
                    bail!(
                        "{} is not a journal directory; name the path `arc journal dir` \
                         prints in the project that owns it",
                        dir.display()
                    );
                }
                dir.clone()
            }
            AddressJournal::Project(name) => registered_project(name)?.journal_dir,
        };
        let foreign = own.ok().map(|own| canonical_dir(&own)) != Some(canonical_dir(&hot));
        Ok((hot, foreign))
    }
}

/// The registered project a `<project>::` qualifier names, matched by slug or
/// label.
pub(crate) fn registered_project(prefix: &str) -> Result<crate::registry::Project> {
    let cfg = config::load()?;
    registered_project_in(&crate::registry::journal_projects(&cfg)?, prefix).cloned()
}

/// [`registered_project`] among `projects`, the registry as already read.
fn registered_project_in<'p>(
    projects: &'p [crate::registry::Project],
    prefix: &str,
) -> Result<&'p crate::registry::Project> {
    let matches: Vec<_> = projects
        .iter()
        .filter(|project| project.slug == prefix || project.label() == prefix)
        .collect();
    match matches.len() {
        0 => bail!("no registered project matched {prefix:?} by slug or label"),
        1 => Ok(matches[0]),
        _ => bail!(
            "project prefix {prefix:?} matched multiple registered projects: {}",
            matches
                .iter()
                .map(|project| format!("{} ({})", project.slug, project.label()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The address prefix a row in a cross-project view names `journal_dir` by:
/// the project's label when it resolves to exactly that journal, otherwise the
/// directory itself.
pub(crate) fn project_address_prefix(
    projects: &[crate::registry::Project],
    journal_dir: &Path,
) -> String {
    let journal_dir = canonical_dir(journal_dir);
    let label = projects
        .iter()
        .find(|project| canonical_dir(&project.journal_dir) == journal_dir)
        .map(crate::registry::Project::label);
    let unique = label.as_deref().filter(|label| {
        projects
            .iter()
            .filter(|project| project.slug == *label || project.label() == *label)
            .count()
            == 1
    });
    match unique {
        Some(label) => format!("{label}{REFERENCE_SEPARATOR}"),
        None => format!("{}{REFERENCE_SEPARATOR}", journal_dir.display()),
    }
}

/// The event that recorded the entry `id`: its first, so a question's
/// recording rather than an answer to it.
fn recorded_entry<'a>(events: &'a [JournalEvent], id: &str) -> Option<&'a JournalEvent> {
    events.iter().filter(|event| event.known()).find(|event| {
        event
            .entry_identity()
            .is_some_and(|(_, recorded)| recorded == id)
    })
}

/// The ID token after an entry heading's label, empty when it names none, or
/// `None` for a line that opens no entry.
fn entry_heading_token(line: &str) -> Option<&str> {
    let line = markdown_syntax_line(line)?;
    [
        "### Position",
        "### Evidence",
        "### Question",
        "### Answer",
        "### Correction",
        "### Retraction",
        "### Work checkpoint",
    ]
    .iter()
    .find_map(|label| {
        let rest = line.strip_prefix(label)?;
        (rest.is_empty() || rest.starts_with(char::is_whitespace))
            .then(|| rest.split_whitespace().next().unwrap_or(""))
    })
}

/// The sections of `body` the entry `id` heads, in body order, each from its
/// heading line to the next entry heading. A question's answers share its ID
/// and follow it. Quoted headings are prose, as [`artifact_entry_blocks`]
/// reads them.
fn entry_sections<'a>(
    body: &'a str,
    events: &[JournalEvent],
    filename: &str,
    id: &str,
) -> Vec<&'a str> {
    let mut sections = Vec::new();
    let mut open = None;
    let mut scan = EntryScan::default();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if quoted_entry_line(line, &mut scan, events, filename) {
            continue;
        }
        let Some(token) = entry_heading_token(line) else {
            continue;
        };
        if let Some(from) = open.take() {
            sections.push(body[from..start].trim_end());
        }
        if token == id {
            open = Some(start);
        }
    }
    if let Some(from) = open {
        sections.push(body[from..].trim_end());
    }
    sections
}

/// Every known journal other than `own` that records the entry `id`.
fn journals_recording(own: &Path, id: &str) -> Result<Vec<PathBuf>> {
    let journals = config::load().and_then(|cfg| crate::registry::known_journals(&cfg))?;
    let own = canonical_dir(own);
    Ok(journals
        .into_iter()
        .map(|(_, dir)| canonical_dir(&dir))
        .filter(|dir| *dir != own)
        .filter(|dir| {
            read_events(dir)
                .ok()
                .is_some_and(|events| recorded_entry(&events, id).is_some())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// The refusal for an entry ID the journal at `hot` does not record. A bare ID
/// is named in the qualified form of each other known journal that records
/// it; a qualified one named its journal and is refused there alone.
fn missing_entry(hot: &Path, qualified: bool, id: &str) -> anyhow::Error {
    let refusal = format!(
        "no entry {id} is recorded in the journal at {}",
        hot.display()
    );
    if qualified {
        return anyhow::anyhow!(refusal);
    }
    match journals_recording(hot, id) {
        Err(error) => anyhow::anyhow!("{refusal}; {}", unsearched(&error)),
        Ok(holders) if holders.is_empty() => anyhow::anyhow!(
            "{refusal}; an entry in another project's journal is named \
             <project>::{id} or <journal-dir>::{id}"
        ),
        Ok(holders) => {
            let projects = config::load()
                .and_then(|cfg| crate::registry::projects(&cfg))
                .unwrap_or_default();
            anyhow::anyhow!(
                "{refusal}; another project's journal records it: {}",
                holders
                    .iter()
                    .map(|dir| format!("{}{id}", project_address_prefix(&projects, dir)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

/// Resolve a reference to the journal that holds it. A bare reference must
/// be a filename, not a path; a qualified one must name a directory that is a
/// journal and a filename that is an artifact name. Whether the file exists
/// is each caller's question, since some accept the cold archive and some do
/// not; [`missing_artifact`] is the refusal when it does not.
pub(crate) fn locate_artifact(ctx: &Ctx, reference: &str) -> Result<ArtifactLocation> {
    let Some((dir, file)) = split_qualified(reference) else {
        if reference.contains(['/', '\\']) {
            let spelled = reference_for_path(&ctx.cwd, reference);
            return Err(path_refusal(reference, spelled.as_deref()));
        }
        return Ok(ArtifactLocation {
            hot: resolve_dir(&ctx.cwd)?,
            file: reference.to_string(),
            foreign: false,
        });
    };
    if file.contains(['/', '\\']) || parse_artifact_name(file).is_none() {
        bail!(
            "{file:?} in {reference} is not a journal artifact name \
             (<timestamp>-<topic>-<kind>.md)"
        );
    }
    let hot = PathBuf::from(dir);
    if !hot.is_dir() || !looks_like_a_journal(&hot).unwrap_or(false) {
        bail!(
            "{} is not a journal directory (named by {reference}); name the path \
             `arc journal dir` prints in the project that owns {file}",
            hot.display()
        );
    }
    let canonical = |path: &Path| std::fs::canonicalize(path).ok();
    let own = resolve_dir(&ctx.cwd).ok();
    let foreign = own.as_deref().and_then(canonical) != canonical(&hot);
    Ok(ArtifactLocation {
        hot,
        file: file.to_string(),
        foreign,
    })
}

/// The reference a path to a journal artifact's file spells: the filename in
/// this project's journal, `<journal-dir>::<file>` in another project's, the
/// hot directory as it resolves on disk. A path into a cold archive names the
/// hot journal it belongs to. `None` when the path is no artifact file of a
/// journal.
pub(crate) fn reference_for_path(cwd: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let name = absolute.file_name()?.to_str()?.to_string();
    parse_artifact_name(&name)?;
    let parent = canonical_dir(absolute.parent()?);
    let own = resolve_dir(cwd).ok().map(|hot| canonical_dir(&hot));
    if let Some(own) = own {
        if own == parent || canonical_dir(&archive_dir(&own)) == parent {
            return Some(name);
        }
    }
    let hot = archived_from(&parent).unwrap_or(parent);
    if !hot.is_dir() || !looks_like_a_journal(&hot).unwrap_or(false) {
        return None;
    }
    Some(format!("{}{REFERENCE_SEPARATOR}{name}", hot.to_str()?))
}

fn canonical_dir(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// The hot journal a cold archive directory belongs to, when `dir` is one.
fn archived_from(dir: &Path) -> Option<PathBuf> {
    let hot = PathBuf::from(dir.to_str()?.strip_suffix("-archive")?);
    (archive_dir(&hot) == dir && hot.is_dir()).then_some(hot)
}

/// The refusal for a path given where a journal reference belongs, naming the
/// reference that resolves when the path is a journal artifact's file.
fn path_refusal(path: &str, spelled: Option<&str>) -> anyhow::Error {
    match spelled {
        Some(spelled) => anyhow::anyhow!(
            "a journal reference names an artifact, not a path; name {path} as {spelled}"
        ),
        None => anyhow::anyhow!(
            "a journal reference is an artifact filename in this project's journal, or \
             <journal-dir>::<file> in another project's, not a path: {path}"
        ),
    }
}

/// The refusal for a reference that resolves to no artifact in `searched`. A
/// filename this project's journal does not hold is named in the
/// `<journal-dir>::<file>` form of each other known journal that holds it, or,
/// when none does, the qualified form is named.
pub(crate) fn missing_artifact(location: &ArtifactLocation, searched: &str) -> anyhow::Error {
    if let Some(refusal) = relocated_refusal(&location.hot, &location.file) {
        return refusal;
    }
    if location.foreign {
        return anyhow::anyhow!("no such artifact {} in {searched}", location.file);
    }
    artifact_refusal(
        &location.file,
        searched,
        journals_holding(&location.hot, &location.file),
    )
}

fn artifact_refusal(file: &str, searched: &str, holders: Result<Vec<PathBuf>>) -> anyhow::Error {
    let refusal = format!("no such artifact {file} in {searched}");
    match holders {
        Err(error) => anyhow::anyhow!("{refusal}; {}", unsearched(&error)),
        Ok(holders) if holders.is_empty() => anyhow::anyhow!(
            "{refusal}; an artifact in another project's journal is named \
             <journal-dir>::{file}"
        ),
        Ok(holders) => {
            let qualified = holders
                .iter()
                .map(|dir| format!("{}{REFERENCE_SEPARATOR}{file}", dir.display()))
                .collect::<Vec<_>>();
            anyhow::anyhow!(
                "{refusal}; another project's journal holds it: {}",
                qualified.join(", ")
            )
        }
    }
}

/// The refusal for a journal write naming a bare filename this project's
/// journal at `own` does not hold. Only the owning project writes to what its
/// journal holds, so each other known journal holding the filename is named
/// with its project, as the place the write runs from.
fn missing_write_target(own: &Path, file: &str) -> anyhow::Error {
    if let Some(refusal) = relocated_refusal(own, file) {
        return refusal;
    }
    write_target_refusal(own, file, journals_holding(own, file))
}

/// The refusal for an artifact this journal relocated: where it went, when,
/// and why.
fn relocated_refusal(hot: &Path, file: &str) -> Option<anyhow::Error> {
    let events = read_events(hot).ok()?;
    let tombstone = relocation(&events, file)?;
    Some(anyhow::anyhow!(
        "{file} was relocated out of this journal to {} at {}: {}",
        tombstone.storage_destination.as_deref().unwrap_or_default(),
        tombstone.ts,
        tombstone.note.as_deref().unwrap_or_default()
    ))
}

fn write_target_refusal(own: &Path, file: &str, holders: Result<Vec<PathBuf>>) -> anyhow::Error {
    let refusal = format!("no such artifact {file} in {}", own.display());
    let holders = match holders {
        Ok(holders) => holders,
        Err(error) => return anyhow::anyhow!("{refusal}; {}", unsearched(&error)),
    };
    if holders.is_empty() {
        return anyhow::anyhow!(refusal);
    }
    let owners = holders
        .iter()
        .map(|dir| format!("{}{}", dir.display(), project_of(dir)))
        .collect::<Vec<_>>();
    let owners = owners.join(", ");
    anyhow::anyhow!(
        "{refusal}; another project's journal holds it: {owners}; a journal write runs from the project that owns it, with the bare filename"
    )
}

/// What a refusal says when the other known journals could not be listed, so
/// an absent owner is not read as no owner.
fn unsearched(error: &anyhow::Error) -> String {
    format!("other projects' journals were not searched: {error:#}")
}

/// Each known journal other than `own` whose hot directory or cold archive
/// holds `file`, canonical and in order; or why the known journals could not
/// be listed.
fn journals_holding(own: &Path, file: &str) -> Result<Vec<PathBuf>> {
    let journals = config::load().and_then(|cfg| crate::registry::known_journals(&cfg))?;
    let own = canonical_dir(own);
    Ok(journals
        .into_iter()
        .map(|(_, dir)| canonical_dir(&dir))
        .filter(|dir| *dir != own && artifact_body_path(dir, file).is_some())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// ` (project <anchor>)` for a journal that recorded the project it belongs
/// to, or nothing when it recorded none.
fn project_of(dir: &Path) -> String {
    recorded_anchor(dir)
        .ok()
        .flatten()
        .map(|anchor| format!(" (project {anchor})"))
        .unwrap_or_default()
}

/// Refuse a journal write that would change the disposition of an artifact
/// another project's journal holds. Only the owning project consumes,
/// archives, or transitions what its journal holds.
fn refuse_foreign_write(reference: &str) -> Result<()> {
    let Some((dir, file)) = split_qualified(reference) else {
        return Ok(());
    };
    let owner = project_of(Path::new(dir));
    bail!(
        "{file} belongs to the journal at {dir}{owner}; a journal write that changes an \
         artifact's disposition runs from the project that owns it, with the bare filename"
    )
}

/// Read one artifact's raw body from the hot journal dir, then the cold
/// archive. For callers that thread an artifact's content elsewhere — `show`
/// prints it, `begin --from-journal` seeds a brief from it. Rejects path
/// separators so the argument stays a filename inside the journal dir, or a
/// `<journal-dir>::<file>` reference.
pub(crate) fn open_finding_home(ctx: &Ctx, reference: &str) -> Result<String> {
    let location = locate_artifact(ctx, reference)?;
    let ArtifactLocation { hot, file, foreign } = location;
    anyhow::ensure!(
        parse_artifact_name(&file)
            .is_some_and(|(_, _, kind)| matches!(kind.as_str(), "todo" | "feature-request")),
        "deferral home {reference:?} must be a todo or feature request"
    );
    let events = read_events(&hot)?;
    anyhow::ensure!(
        hot.join(&file)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
            && !pending_transition(&hot, &events, &file)
            && !is_consumed(&events, &file)
            && !pins::is_pinned(&events, &file),
        "deferral home {reference:?} must be available in journal open"
    );
    Ok(if foreign {
        format!("{}::{file}", hot.display())
    } else {
        file
    })
}

pub fn read_artifact_body(ctx: &Ctx, reference: &str) -> Result<String> {
    read_located_body(&locate_artifact(ctx, reference)?)
}

fn read_located_body(location: &ArtifactLocation) -> Result<String> {
    read_located_body_in(location, &read_events(&location.hot)?)
}

/// [`read_located_body`] against `events`, the hot journal's log already
/// read.
fn read_located_body_in(location: &ArtifactLocation, events: &[JournalEvent]) -> Result<String> {
    let (hot, filename) = (&location.hot, location.file.as_str());
    if series::bare_artifact_kind(filename).is_none() {
        bail!("{filename:?} is not a bare journal artifact filename");
    }
    ensure_storage_settled(hot, events, filename)?;
    for cold in [false, true] {
        let result = match workbench::open_journal_file(hot, cold, filename) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue
            }
            opened => opened,
        };
        return result
            .and_then(|file| Ok(std::io::read_to_string(file)?))
            .with_context(|| {
                let dir = if cold { archive_dir(hot) } else { hot.clone() };
                format!("cannot read {}", dir.join(filename).display())
            });
    }
    Err(missing_artifact(
        location,
        &format!("{} or its cold archive", hot.display()),
    ))
}

/// Resolve a journal artifact reference into the reference a patchset
/// records: the reference as given, `sha256:` over the body read now, and
/// where the link came from.
///
/// The name must be an artifact filename and must resolve in the hot journal
/// or its cold archive, so a recorded link always names something that
/// existed when it was recorded. Retention is a separate question; arc
/// records the identifier and never promises the file survives.
pub fn artifact_reference(
    ctx: &Ctx,
    reference: &str,
    via: JournalRefVia,
) -> Result<JournalArtifactRef> {
    Ok(JournalArtifactRef {
        file: reference.to_string(),
        digest: artifact_digest(ctx, reference)?,
        via: Some(via),
    })
}

/// `sha256:` over a journal artifact's body read now, from the hot journal or
/// its cold archive of the journal the reference names. A name that is not an
/// artifact filename, or resolves to nothing, is refused.
pub fn artifact_digest(ctx: &Ctx, reference: &str) -> Result<String> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    if parse_artifact_name(filename).is_none() {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    }
    let body = read_located_body(&location)?;
    Ok(format!(
        "sha256:{}",
        hex::encode(Sha256::digest(body.as_bytes()))
    ))
}

/// An artifact's names across its kind transitions, oldest first: each
/// artifact it supersedes, itself, and each successor a published transition
/// gave it. A reference in another project's journal yields references in the
/// same `<journal-dir>::<file>` form, so each entry resolves as given.
pub(crate) fn transition_lineage(ctx: &Ctx, reference: &str) -> Result<Vec<String>> {
    let location = locate_artifact(ctx, reference)?;
    let events = read_events(&location.hot)?;
    Ok(transition_lineage_in(&location.hot, &events, reference))
}

// Publication tests may read both the successor and its prepared body.
// A redirected path or special file cannot establish local publication.
fn transition_paths_local(dir: &Path, file: &str) -> bool {
    let local = |path: &Path, directory: bool| match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            }
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    local(&archive_dir(dir), true)
        && local(&dir.join(".transitions"), true)
        && local(&transition_body_path(dir, file), false)
}

/// Only edges incident on this file require checking publication. An
/// incomplete edge is evidence of a transition, never a link to follow.
pub(crate) fn transition_neighbors<'a>(
    dir: &'a Path,
    events: &'a [JournalEvent],
    file: &'a str,
) -> impl Iterator<Item = (&'a str, &'a str, bool)> + 'a {
    events.iter().filter_map(move |event| {
        if event.event != "transition" {
            return None;
        }
        let (from, to) = (event.supersedes.as_deref()?, event.file.as_deref()?);
        if from != file && to != file {
            return None;
        }
        let published = series::bare_artifact_kind(from).is_some()
            && series::bare_artifact_kind(to).is_some()
            && ensure_storage_settled(dir, events, to).is_ok()
            && transition_paths_local(dir, to)
            && event.creates_artifact(dir, events);
        Some((from, to, published))
    })
}

/// Follow published transitions in an already selected journal observation.
pub(crate) fn transition_lineage_in(
    dir: &Path,
    events: &[JournalEvent],
    reference: &str,
) -> Vec<String> {
    let file = split_qualified(reference).map_or(reference, |(_, file)| file);
    let edges: Vec<(&str, &str)> = events
        .iter()
        .filter(|event| {
            event.known() && event.event == "transition" && event.creates_artifact(dir, events)
        })
        .filter_map(|event| Some((event.supersedes.as_deref()?, event.file.as_deref()?)))
        .collect();
    let mut chain = std::collections::VecDeque::from([file]);
    while let Some(&(source, _)) = edges
        .iter()
        .find(|(_, successor)| Some(successor) == chain.front())
    {
        if chain.contains(&source) {
            break;
        }
        chain.push_front(source);
    }
    while let Some(&(_, successor)) = edges
        .iter()
        .find(|(source, _)| Some(source) == chain.back())
    {
        if chain.contains(&successor) {
            break;
        }
        chain.push_back(successor);
    }
    let prefix = split_qualified(reference)
        .map(|(dir, _)| format!("{dir}{REFERENCE_SEPARATOR}"))
        .unwrap_or_default();
    chain
        .into_iter()
        .map(|file| format!("{prefix}{file}"))
        .collect()
}

/// Validate that a reference identifies an existing plan in the hot journal
/// or its cold archive.
#[allow(dead_code)]
pub fn validate_plan_artifact(ctx: &Ctx, reference: &str) -> Result<()> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if kind != "plan" {
        bail!("{filename:?} is a {kind} artifact, not a plan");
    }
    read_located_body(&location)?;
    Ok(())
}

#[derive(Default)]
struct PlanReviewPolicy {
    rounds: Option<std::num::NonZeroU32>,
    final_round_max_lines: Option<std::num::NonZeroU64>,
}

/// Read the optional policy block at the top of a plan, following its title.
fn plan_review_policy(body: &str) -> Result<PlanReviewPolicy> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PlanPolicy {
        review: PlanReview,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PlanReview {
        rounds: Option<std::num::NonZeroU32>,
        final_round_max_lines: Option<std::num::NonZeroU64>,
    }

    let mut lines = body
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty())
        .peekable();
    lines.next_if(|line| line.starts_with("# "));
    let mut lines = lines.skip_while(|line| line.is_empty() || line.starts_with("planned-by:"));
    if lines.next() != Some("```arc-policy") {
        return Ok(PlanReviewPolicy::default());
    }
    let mut block = String::new();
    for line in lines {
        if line == "```" {
            let policy: PlanPolicy =
                toml::from_str(&block).context("invalid plan review policy")?;
            if policy.review.rounds.is_none() && policy.review.final_round_max_lines.is_none() {
                bail!(
                    "invalid plan review policy: [review] must declare `rounds` or `final_round_max_lines`"
                );
            }
            return Ok(PlanReviewPolicy {
                rounds: policy.review.rounds,
                final_round_max_lines: policy.review.final_round_max_lines,
            });
        }
        block.push_str(line);
        block.push('\n');
    }
    bail!("plan arc-policy block is not closed");
}

/// Read a plan once and capture the exact bytes and planner coordinates used
/// by a brief. The snapshot is immutable state on the brief event, so later
/// edits or corrections to the plan do not rewrite an existing brief. A plan
/// in another project's journal records that journal and the anchor it is
/// bound to.
pub fn plan_source(ctx: &Ctx, reference: &str, slice: &str) -> Result<PlanSource> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    crate::ids::validate_slug(slice)?;
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if kind != "plan" {
        bail!("{filename:?} is a {kind} artifact, not a plan");
    }
    let (hot, anchor) = if location.foreign {
        let anchor = recorded_anchor(&location.hot)?;
        (location.hot.clone(), anchor)
    } else {
        let resolution = resolve(&ctx.cwd)?;
        let anchor = resolution.anchor.map(|path| path.display().to_string());
        (resolution.directory, anchor)
    };
    let (path, storage) = if hot.join(filename).is_file() {
        (hot.join(filename), "hot")
    } else if archive_dir(&hot).join(filename).is_file() {
        (archive_dir(&hot).join(filename), "archived")
    } else {
        return Err(missing_artifact(
            &location,
            &format!("{} or its cold archive", hot.display()),
        ));
    };
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let body = String::from_utf8(bytes.clone()).context("plan body is not valid UTF-8")?;
    let events = read_events(&hot)?;
    ensure_storage_settled(&hot, &events, filename)?;
    let metadata = planner_metadata(&body, &events, filename);
    if matches!(metadata.status, "malformed" | "conflict") {
        let refused = metadata
            .refused_correction()
            .map(|id| format!(" (correction {id})"))
            .unwrap_or_default();
        eprintln!(
            "warning: {} planner metadata in {filename}{refused}; no planner credit",
            metadata.status
        );
    }
    let review_policy = plan_review_policy(&body)?;
    Ok(PlanSource {
        review_rounds: review_policy.rounds,
        final_round_max_lines: review_policy.final_round_max_lines,
        anchor,
        journal_dir: hot.display().to_string(),
        filename: filename.to_string(),
        slice: slice.to_string(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        planners: metadata.planners,
        planner_status: metadata.status.to_string(),
        provenance_basis: format!("{}:{storage}", metadata.basis),
    })
}

#[derive(Default, Serialize)]
struct StanceTally {
    #[serde(rename = "for")]
    in_favor: usize,
    against: usize,
    amend: usize,
    other: usize,
    /// Position blocks stating no `Position:` line at all. They are the reason
    /// a tally can read as settled while counting nothing: without this, an
    /// undercount is shaped exactly like a real result.
    unstated: usize,
}

#[derive(Serialize)]
struct Resolution {
    outcome: String,
    resolver: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<String>,
    /// Whether the resolving session also authored a position — the norm is
    /// that a contested discussion is resolved by a non-author of the winning
    /// position, so this flag surfaces a resolver who argued a side.
    resolver_participated: bool,
}

/// One question on a discussion, with what has been argued under it.
///
/// `branches` counts positions per option rather than listing them, because
/// the position ids are already in `rounds`; what a reader needs here is
/// whether an option was explored at all. An option with no positions is a
/// branch nobody argued, which is the difference between a choice made between
/// two explored futures and one made between two labels.
#[derive(Serialize)]
struct DiscussionQuestion {
    id: String,
    placement: String,
    options: Vec<String>,
    branches: Vec<DiscussionBranch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answered: Option<DiscussionAnswer>,
    /// Whether anybody was asked. `answered` wins once the question is
    /// settled; before that the distinction between a question nobody
    /// prompted and one whose reply is pending is the whole of what is left
    /// to do.
    pub(crate) delivery: DeliveryState,
    /// Every recorded delivery, oldest first, including those made before an
    /// answer arrived.
    pub(crate) deliveries: Vec<QuestionDelivery>,
    /// Suggestions standing on this question when the view was derived. A
    /// suggestion never settles anything; it is here so the decider sees the
    /// advice beside the branches.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<Suggestion>,
    /// An opening question is meant to settle a premise before anyone argues.
    /// Set when it is still open and positions exist anyway — the argument
    /// started without the premise it was supposed to rest on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    argued_before_answered: bool,
}

#[derive(Serialize)]
struct DiscussionBranch {
    option: String,
    positions: usize,
}

/// The branch a question settled on, and who settled it.
///
/// `actor` is whoever ran the command; `on_behalf_of` is the subject they ran
/// it for. Both are carried because collapsing them would credit a delegated
/// answer to the wrong side of the delegation, and a reader asking whether a
/// question was answered by someone who argued it needs the pair.
#[derive(Serialize)]
struct DiscussionAnswer {
    option: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
}

/// One position in a round: its stable id, and the same identity pair an
/// answer carries.
#[derive(Serialize)]
struct DiscussionPosition {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on_behalf_of: Option<String>,
}

#[derive(Serialize)]
struct DiscussionSummary {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cited_by: Vec<serde_json::Value>,
    storage: &'static str,
    resolution_status: Option<String>,
    resolution_basis: Option<String>,
    last_position_at: Option<String>,
    has_archived_positions: Option<bool>,
    schema: &'static str,
    file: String,
    topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    age_seconds: Option<u64>,
    /// `### Position` headings in the file that still stand — every position,
    /// however added, less the retracted ones.
    positions: usize,
    stances: StanceTally,
    /// Entries withdrawn on this artifact, with the reason each no longer
    /// holds. Their blocks stay in the file: an argument withdrawn and an
    /// argument never made are different records.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    retracted: Vec<Retracted>,
    /// Distinct `<model via harness>` identities from typed `position` events.
    /// Hand-written positions that never ran `journal position` are not counted
    /// here (they still count toward `positions` and `stances`).
    participants: Vec<String>,
    /// Typed `position` events that named a `--ref`.
    reply_refs: usize,
    /// Position blocks in the file that no `position` event carries: written by
    /// hand, recorded before ids existed, or carrying an id the log never saw.
    /// They are real positions — counted in `positions` and `stances` — that
    /// nothing can reference and therefore nothing can report as answered.
    unplaced: usize,
    /// Positions the event log records whose ID has no recognized matching
    /// heading. The heading may be gone or malformed; only the mismatch is
    /// established. These positions still appear in `rounds` and `unanswered`.
    detached: usize,
    /// Questions posed on this discussion, oldest first, each with the branches
    /// argued under it and the answer if one has been given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    questions: Vec<DiscussionQuestion>,
    /// Visible question and answer blocks whose typed transition never landed.
    /// A command can be interrupted between the Markdown and JSONL appends;
    /// surfacing the IDs keeps that partial write out of silent derived state.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unrecorded_question_blocks: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unrecorded_answer_blocks: Vec<String>,
    rounds: Vec<DiscussionRound>,
    unanswered: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<Resolution>,
}

#[derive(Default)]
struct QuestionBlockIds {
    questions: HashSet<String>,
    answers: HashSet<String>,
}

fn question_heading(line: &str) -> Option<(&'static str, &str)> {
    let line = markdown_syntax_line(line)?;
    for (kind, prefix, separator) in [
        ("question", "### Question ", " ("),
        ("answer", "### Answer ", " = "),
    ] {
        if let Some(id) = line
            .strip_prefix(prefix)
            .and_then(|rest| rest.split_once(separator).map(|(id, _)| id))
            .filter(|id| valid_question_id(id))
        {
            return Some((kind, id));
        }
    }
    None
}

fn question_block_ids(body: &str, events: &[JournalEvent], filename: &str) -> QuestionBlockIds {
    let mut ids = QuestionBlockIds::default();
    let mut scan = EntryScan::default();
    for line in body.lines() {
        if quoted_entry_line(line, &mut scan, events, filename) {
            continue;
        }
        if let Some((kind, id)) = question_heading(line) {
            match kind {
                "question" => {
                    ids.questions.insert(id.to_string());
                }
                "answer" => {
                    ids.answers.insert(id.to_string());
                }
                _ => unreachable!(),
            }
        }
    }
    ids
}

fn unrecorded_question_blocks(
    body: &str,
    events: &[JournalEvent],
    filename: &str,
) -> (Vec<String>, Vec<String>) {
    let blocks = question_block_ids(body, events, filename);
    let questions: HashSet<&str> = events
        .iter()
        .filter(|event| event.event == "question" && event.file.as_deref() == Some(filename))
        .filter_map(|event| event.question_id.as_deref())
        .collect();
    let answers: HashSet<&str> = events
        .iter()
        .filter(|event| event.event == "answer" && event.file.as_deref() == Some(filename))
        .filter_map(|event| event.question_id.as_deref())
        .collect();
    let mut unrecorded_questions = blocks
        .questions
        .into_iter()
        .filter(|id| !questions.contains(id.as_str()))
        .collect::<Vec<_>>();
    let mut unrecorded_answers = blocks
        .answers
        .into_iter()
        .filter(|id| !answers.contains(id.as_str()))
        .collect::<Vec<_>>();
    unrecorded_questions.sort();
    unrecorded_answers.sort();
    (unrecorded_questions, unrecorded_answers)
}

#[derive(Serialize)]
struct DiscussionRound {
    depth: usize,
    positions: Vec<DiscussionPosition>,
    participants: Vec<String>,
}

/// The identity label a position or resolution carries: `<model> via <harness>`
/// when the model is established; missing models name the harness when present.
fn event_identity_label(event: &JournalEvent) -> String {
    crate::coordinate::display_model(
        event.harness(),
        event.model.as_deref(),
        event.session(),
        crate::coordinate::ModelStyle::Via,
    )
}

/// What a view prints for an identity an event does not record: no harness to
/// name and no model to name it by.
const UNATTRIBUTED: &str = "unattributed";

/// The recording an event names, `<harness>/<session>`, as far as it records
/// one.
fn session_label(harness: Option<&str>, session: Option<&str>) -> String {
    match (harness, session) {
        (Some(harness), Some(session)) => format!("{harness}/{session}"),
        (Some(only), None) | (None, Some(only)) => only.to_string(),
        (None, None) => UNATTRIBUTED.to_string(),
    }
}

const MAX_DISCUSSION_DEPTH: usize = 256;

fn position_depth(
    start: usize,
    references: &[Option<String>],
    positions_by_id: &HashMap<&str, usize>,
) -> usize {
    let mut current = start;
    let mut depth = 1;
    let mut visited = HashMap::new();

    loop {
        if let Some(entry_depth) = visited.insert(current, depth) {
            return entry_depth;
        }
        let Some(parent) = references[current]
            .as_deref()
            .and_then(|reference| positions_by_id.get(reference))
            .copied()
        else {
            return depth;
        };
        if depth >= MAX_DISCUSSION_DEPTH {
            return MAX_DISCUSSION_DEPTH;
        }
        depth += 1;
        current = parent;
    }
}

/// Typed `position` events for one artifact, in ledger order.
fn position_events<'a>(events: &'a [JournalEvent], filename: &str) -> Vec<&'a JournalEvent> {
    events
        .iter()
        .filter(|event| {
            event.event == "position" && event.file.as_deref() == Some(filename) && event.known()
        })
        .collect()
}

/// Distinct identities that filed a position, first appearance first.
fn discussion_participants(positions: &[&JournalEvent], amendments: &Amendments) -> Vec<String> {
    let mut participants: Vec<String> = Vec::new();
    for event in positions {
        let label = amendments.identity_label(event);
        if !participants.contains(&label) {
            participants.push(label);
        }
    }
    participants
}

/// The two facts that say a decision was never actually tested: one voice
/// argued it, and no position answered another position.
///
/// Derived here rather than at each caller so the warning `consume` prints and
/// the view `discussion` renders cannot drift apart — a warning that disagreed
/// with the view a resolver just read would be worse than none.
fn untested_discussion(events: &[JournalEvent], filename: &str) -> Vec<String> {
    let positions = position_events(events, filename);
    if positions.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let amendments = Amendments::collect(events, filename);
    let participants = discussion_participants(&positions, &amendments);
    if participants.len() == 1 {
        warnings.push(format!(
            "every position came from one participant ({})",
            participants[0]
        ));
    }
    let (_, _, answered) = discussion_rounds(&positions, &amendments);
    if answered.is_empty() {
        warnings.push("no position answered another position".to_string());
    }
    warnings
}

fn discussion_rounds(
    positions: &[&JournalEvent],
    amendments: &Amendments,
) -> (Vec<DiscussionRound>, Vec<String>, HashSet<String>) {
    let positions_by_id: HashMap<&str, usize> = positions
        .iter()
        .enumerate()
        .filter_map(|(index, event)| event.position_id.as_deref().map(|id| (id, index)))
        .collect();
    let references = position_references(positions, amendments);
    let mut rounds: Vec<DiscussionRound> = Vec::new();

    for (index, event) in positions.iter().enumerate() {
        let Some(position_id) = event.position_id.as_ref() else {
            continue;
        };
        let depth = position_depth(index, &references, &positions_by_id);
        if !rounds.iter().any(|round| round.depth == depth) {
            rounds.push(DiscussionRound {
                depth,
                positions: Vec::new(),
                participants: Vec::new(),
            });
            rounds.sort_by_key(|round| round.depth);
        }
        let round = rounds
            .iter_mut()
            .find(|round| round.depth == depth)
            .expect("round was inserted");
        round.positions.push(DiscussionPosition {
            actor: amendments
                .field(position_id, "actor", event.actor.as_deref())
                .map(str::to_string),
            id: position_id.clone(),
            on_behalf_of: event.on_behalf_of.clone(),
        });
        let participant = amendments.identity_label(event);
        if !round.participants.contains(&participant) {
            round.participants.push(participant);
        }
    }

    let answered: HashSet<&str> = references
        .iter()
        .enumerate()
        .filter_map(|(index, reference)| {
            let reference = reference.as_deref()?;
            let target = positions_by_id.get(reference)?;
            (*target != index).then_some(reference)
        })
        .collect();
    let unanswered = positions
        .iter()
        .filter_map(|event| event.position_id.as_ref())
        .filter(|position_id| !answered.contains(position_id.as_str()))
        .cloned()
        .collect();

    let answered = answered
        .into_iter()
        .map(str::to_string)
        .collect::<HashSet<_>>();

    (rounds, unanswered, answered)
}

/// A thematic break, or the underline of a setext heading. Either one ends the
/// block above it, so a stance below belongs to the next section. Markdown
/// allows the marks to be spaced (`* * *`), so spacing is not what separates a
/// rule from prose.
fn is_horizontal_rule(trimmed: &str) -> bool {
    let marks: Vec<u8> = trimmed
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    marks.len() >= 3
        && matches!(marks[0], b'-' | b'=' | b'_' | b'*')
        && marks.iter().all(|b| *b == marks[0])
}

/// Block syntax permits at most three columns of indentation. Tabs advance
/// to the next four-column stop, so a leading tab belongs to indented code.
fn markdown_syntax_line(line: &str) -> Option<&str> {
    let mut columns = 0;
    let mut bytes = 0;
    for byte in line.bytes() {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4 - columns % 4,
            _ => break,
        }
        if columns >= 4 {
            return None;
        }
        bytes += 1;
    }
    Some(&line[bytes..])
}

/// A fence marker: its character, the length of its run, and whether anything
/// follows it.
///
/// A fence closes only on its own character, only on a run at least as long as
/// the one that opened it, and only when nothing follows the run — an opener
/// may carry an info string, and a closer may not, so a `` ```rust `` line
/// inside a fence is content rather than its end.
fn fence_marker(line: &str) -> Option<(u8, usize, bool)> {
    let trimmed = markdown_syntax_line(line)?;
    let first = trimmed.as_bytes().first().copied()?;
    if !matches!(first, b'`' | b'~') {
        return None;
    }
    let run = trimmed.bytes().take_while(|b| *b == first).count();
    let bare = trimmed[run..].trim().is_empty();
    (run >= 3).then_some((first, run, bare))
}

/// The reading state of an entry scan: the open fence, and the entries whose
/// headings have already been met.
///
/// An entry ID names one entry. Its first heading is the entry; a later
/// heading carrying the same ID is a quotation of it and stays prose, so
/// quoting a recorded entry can neither close a fence nor become a second
/// entry.
#[derive(Default)]
struct EntryScan {
    fence: Option<(u8, usize)>,
    seen: HashSet<(&'static str, String)>,
}

impl EntryScan {
    /// A scan that has already met every entry the log records on `filename`,
    /// for judging text that will be appended after them.
    fn after_recorded(events: &[JournalEvent], filename: &str) -> Self {
        let mut scan = Self::default();
        for event in events
            .iter()
            .filter(|event| event.known() && event.file.as_deref() == Some(filename))
        {
            let key = match event.event.as_str() {
                "position" | "evidence" => entry_id(event).map(|id| (event_kind(event), id)),
                "question" => event.question_id.as_deref().map(|id| ("question", id)),
                _ => None,
            };
            if let Some((kind, id)) = key {
                scan.seen.insert((kind, id.to_string()));
            }
        }
        scan
    }
}

fn event_kind(event: &JournalEvent) -> &'static str {
    if event.event == "position" {
        "position"
    } else {
        "evidence"
    }
}

/// The identity of the entry a heading line opens, when its ID is unique to it.
/// Answers are not keyed: a reopened question takes several.
fn entry_key(line: &str) -> Option<(&'static str, String)> {
    if let Some((kind, Some(id))) = entry_heading(line) {
        return Some((kind, id));
    }
    match question_heading(line) {
        Some(("question", id)) => Some(("question", id.to_string())),
        _ => None,
    }
}

/// Whether a line is quoted rather than entry structure. Only a typed entry
/// recorded on this artifact, met for the first time, can recover from an
/// unterminated fence; a repeated heading is a quotation.
fn quoted_entry_line(
    line: &str,
    scan: &mut EntryScan,
    events: &[JournalEvent],
    filename: &str,
) -> bool {
    match (scan.fence, fence_marker(line)) {
        (None, Some((marker, run, _))) => {
            scan.fence = Some((marker, run));
            true
        }
        (Some((marker, opened)), Some((closing, run, bare)))
            if marker == closing && run >= opened && bare =>
        {
            scan.fence = None;
            true
        }
        (Some(_), _) => {
            let recorded_question = question_heading(line).is_some_and(|(kind, id)| {
                events.iter().any(|event| {
                    event.known()
                        && event.file.as_deref() == Some(filename)
                        && event.event == kind
                        && event.question_id.as_deref() == Some(id)
                })
            });
            let recorded = recorded_question
                || entry_heading(line).is_some_and(|(kind, id)| {
                    id.is_some()
                        && events.iter().any(|event| {
                            event.known()
                                && event.file.as_deref() == Some(filename)
                                && event.event == kind
                                && entry_id(event) == id.as_deref()
                        })
                });
            let repeated = entry_key(line).is_some_and(|key| scan.seen.contains(&key));
            if recorded && !repeated {
                scan.fence = None;
                if let Some(key) = entry_key(line) {
                    scan.seen.insert(key);
                }
                return false;
            }
            true
        }
        (None, None) => match entry_key(line) {
            Some(key) => !scan.seen.insert(key),
            None => false,
        },
    }
}

fn is_position_heading(line: &str) -> bool {
    matches!(entry_heading(line), Some(("position", _)))
}

/// Count position blocks, and the stance each one states.
///
/// A block's stance is the first non-blank line under its heading, which is
/// where `journal position --stance` writes it and where a hand-written body
/// can provide it. A block whose first line argues instead of voting is counted
/// as `unstated`, so a tally that undercounts says so instead of reading as a
/// settled result — and a `Position:` line anywhere else, including inside a
/// fenced example, is prose.
fn position_blocks(body: &str, events: &[JournalEvent], filename: &str) -> Vec<PositionBlock> {
    artifact_entry_blocks(body, events, filename)
        .into_iter()
        .filter(|block| block.kind == "position")
        .map(|block| PositionBlock {
            id: block.id,
            stance: block_stance_word(block.body, events, filename)
                .map_or(BlockStance::Unstated, parse_block_stance),
        })
        .collect()
}

/// One `### Position` block as the artifact carries it.
struct PositionBlock {
    /// The ID its heading names, when the heading names one the reply graph
    /// can resolve.
    id: Option<String>,
    stance: BlockStance,
}

/// What a position block's first line said.
#[derive(Clone, Copy)]
enum BlockStance {
    Stated(PositionStance),
    /// A first line shaped like a stance, naming one that does not exist.
    Other,
    /// A block that argues instead of voting, kept apart so a tally that
    /// undercounts says so instead of reading as a settled result.
    Unstated,
}

fn parse_block_stance(value: &str) -> BlockStance {
    match PositionStance::parse(value) {
        Some(stance) => BlockStance::Stated(stance),
        None => BlockStance::Other,
    }
}

/// The stance each standing position states, after amendments.
///
/// A retracted position leaves the tally entirely: it was withdrawn, and a
/// withdrawn argument counted as a vote is what retraction exists to prevent,
/// so the count of positions and the tally over them stay the same set. A
/// corrected stance is the stance counted.
fn stance_tally(blocks: &[PositionBlock], amendments: &Amendments) -> (usize, StanceTally) {
    let mut positions = 0;
    let mut tally = StanceTally::default();
    for block in blocks {
        let id = block.id.as_deref();
        if id.is_some_and(|id| amendments.is_retracted(id)) {
            continue;
        }
        positions += 1;
        let stance = match id.and_then(|id| amendments.field(id, "stance", None)) {
            Some(corrected) => parse_block_stance(corrected),
            None => block.stance,
        };
        match stance {
            BlockStance::Stated(PositionStance::For) => tally.in_favor += 1,
            BlockStance::Stated(PositionStance::Against) => tally.against += 1,
            BlockStance::Stated(PositionStance::Amend) => tally.amend += 1,
            BlockStance::Other => tally.other += 1,
            BlockStance::Unstated => tally.unstated += 1,
        }
    }
    (positions, tally)
}

/// Derived summary of a discussion. Structural counts (positions, stances) come
/// from the artifact so hand-written positions are included; participation and
/// reply metrics come from the typed `position` events; resolution and the
/// resolver-participation flag come from the consumed event correlated against
/// those position events. Read-only.
fn discussion_summary(ctx: &Ctx, filename: &str, json: bool) -> Result<i32> {
    let Some((ts, topic, _kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    // The view reads what the write allows: `journal position` accepts any
    // live artifact (only branch positions need a discussion), so the view
    // renders any artifact too. A feature request that collected stances is
    // legible as what it became; question and resolution sections simply
    // stay empty where the write side never created them.
    let body = read_artifact_body(ctx, filename)?;
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;

    let amendments = Amendments::collect(&events, filename);
    let blocks = position_blocks(&body, &events, filename);
    let heading_ids: Vec<Option<String>> = blocks.iter().map(|block| block.id.clone()).collect();
    let (positions, stances) = stance_tally(&blocks, &amendments);
    let (unrecorded_question_blocks, unrecorded_answer_blocks) =
        unrecorded_question_blocks(&body, &events, filename);

    let position_events = position_events(&events, filename);
    let participants = discussion_participants(&position_events, &amendments);
    let reply_refs = position_references(&position_events, &amendments)
        .iter()
        .filter(|reference| reference.is_some())
        .count();
    let (rounds, unanswered, _) = discussion_rounds(&position_events, &amendments);
    // The tally reads the file and the graph reads the event log, so they can
    // disagree about how many positions exist. The difference is the honest
    // denominator gap, and reporting it is what keeps `unanswered` from reading
    // as the whole answer when it is only the part with ids.
    // Questions, oldest first. A question is only ever posed once, so the
    // event log order is the order they were asked.
    let delivery_marker = capability(&events, QUESTION_DELIVERY_CAPABILITY);
    let questions: Vec<DiscussionQuestion> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            event.known() && event.event == "question" && event.file.as_deref() == Some(filename)
        })
        .filter_map(|(posed_at, posed)| {
            let id = posed.question_id.clone()?;
            let options = posed.options.clone().unwrap_or_default();
            let answered = amendments
                .settlement(&id)
                .filter(|_| amendments.answer_stands(&id))
                .and_then(|settlement| {
                    Some(DiscussionAnswer {
                        option: amendments
                            .answer_field(&id, "option", settlement.option.as_deref())?
                            .to_string(),
                        actor: amendments
                            .answer_field(&id, "actor", settlement.actor.as_deref())
                            .map(str::to_string),
                        on_behalf_of: settlement.on_behalf_of.clone(),
                    })
                });
            let branches = options
                .iter()
                .map(|option| DiscussionBranch {
                    option: option.clone(),
                    positions: position_events
                        .iter()
                        .filter(|event| {
                            !amendments.position_retracted(event)
                                && event.question_id.as_deref() == Some(id.as_str())
                                && amendments.position_branch(event).as_deref()
                                    == Some(option.as_str())
                        })
                        .count(),
                })
                .collect();
            let argued_before_answered = posed.placement.as_deref() == Some("opening")
                && answered.is_none()
                && positions > 0;
            let deliveries = question_deliveries(&events, filename, &id);
            let suggestions = suggestions_from(&events, filename, &id);
            Some(DiscussionQuestion {
                delivery: delivery_state(
                    delivery_marker.as_ref(),
                    posed_at,
                    deliveries.len(),
                    answered.is_some(),
                ),
                deliveries,
                suggestions,
                id,
                placement: posed.placement.clone().unwrap_or_default(),
                options,
                branches,
                answered,
                argued_before_answered,
            })
        })
        .collect();

    // The file and the event log can disagree in both directions, and each
    // direction is a different fact. Compare the ids rather than the counts:
    // subtraction clamped one direction to zero and mislabelled the other.
    let recorded: HashSet<&str> = position_events
        .iter()
        .filter_map(|event| event.position_id.as_deref())
        .collect();
    let heading_id_set: HashSet<&str> = heading_ids.iter().filter_map(|id| id.as_deref()).collect();
    // A heading no event carries: written by hand with no id, written before
    // ids existed, or carrying an id the log never recorded. Whichever way, the
    // graph cannot name it, so nothing can answer it.
    let unplaced = heading_ids
        .iter()
        .filter(|id| match id {
            None => true,
            Some(id) => !recorded.contains(id.as_str()),
        })
        .count();
    // A recorded ID with no recognized matching heading. The heading may have
    // been removed or may still exist in malformed form; the ID sets prove the
    // mismatch, not its cause.
    let detached = recorded
        .iter()
        .filter(|id| !heading_id_set.contains(*id))
        .count();

    // Resolution: the standing consumed event for this file, if any. The
    // resolver participated when a position event shares its harness-native
    // session.
    let resolution = standing_consumption(&events, filename).map(|event| Resolution {
        outcome: event.outcome.clone().unwrap_or_default(),
        resolver: event_identity_label(event),
        decision: event.decision.clone(),
        resolver_participated: position_events.iter().any(|position| {
            event.harness().is_some()
                && event.session().is_some()
                && position.harness() == event.harness()
                && position.session() == event.session()
        }),
    });

    let (resolution_status, resolution_basis) = artifact_resolution(&events, filename);
    let (last_position_at, has_archived_positions) = position_metadata(&events, filename);
    let summary = DiscussionSummary {
        cited_by: relations::backlinks(&events, filename, None),
        storage: if dir.join(filename).try_exists()? {
            "hot"
        } else {
            "archived"
        },
        resolution_status,
        resolution_basis,
        last_position_at,
        has_archived_positions,
        schema: "journal-discussion/5",
        age_seconds: discussion_age_seconds(Utc::now(), &ts, filename, &events),
        file: filename.to_string(),
        topic,
        positions,
        stances,
        retracted: amendments.retracted,
        participants,
        reply_refs,
        unplaced,
        detached,
        questions,
        unrecorded_question_blocks,
        unrecorded_answer_blocks,
        rounds,
        unanswered,
        resolution,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
        return Ok(0);
    }

    println!("discussion: {} (topic {})", summary.file, summary.topic);
    if let Some(age) = summary.age_seconds {
        println!("age: {} old", format_age(age));
    }
    println!(
        "positions: {} — for {}, against {}, amend {}, other {}",
        summary.positions,
        summary.stances.in_favor,
        summary.stances.against,
        summary.stances.amend,
        summary.stances.other
    );
    if summary.stances.unstated > 0 {
        let (blocks, verb) = if summary.stances.unstated == 1 {
            ("block", "states")
        } else {
            ("blocks", "state")
        };
        println!(
            "unstated: {} position {blocks} {verb} no stance, so the tally undercounts \
             (`journal position --stance <for|against|amend>` writes the line; a body \
             edited by hand opens with it)",
            summary.stances.unstated,
        );
    }
    if !summary.retracted.is_empty() {
        println!("retracted:");
        for entry in &summary.retracted {
            println!(
                "  {}: {}",
                entry.target,
                entry.note.lines().next().unwrap_or_default()
            );
        }
    }
    let participants = if summary.participants.is_empty() {
        "(none via journal position)".to_string()
    } else {
        summary.participants.join(", ")
    };
    println!(
        "participants: {participants} ({} reply-ref{})",
        summary.reply_refs,
        if summary.reply_refs == 1 { "" } else { "s" }
    );
    for question in &summary.questions {
        let state = match &question.answered {
            Some(answer) => format!("answered {}", answer.option),
            None => "open".to_string(),
        };
        println!(
            "question {} ({}, {state}):",
            question.id, question.placement
        );
        for branch in &question.branches {
            println!(
                "  {}: {} position{}",
                branch.option,
                branch.positions,
                if branch.positions == 1 { "" } else { "s" }
            );
        }
        for suggestion in &question.suggestions {
            println!("  suggested: {} by {}", suggestion.option, suggestion.by);
        }
        if question.argued_before_answered {
            println!(
                "  note: an opening question is meant to settle a premise before anyone \
                 argues, and positions were filed while this one was still open"
            );
        }
    }
    if !summary.unrecorded_question_blocks.is_empty() {
        println!(
            "unrecorded question blocks: {} — visible Markdown has no typed transition; run journal doctor",
            summary.unrecorded_question_blocks.join(", ")
        );
    }
    if !summary.unrecorded_answer_blocks.is_empty() {
        println!(
            "unrecorded answer blocks: {} — visible Markdown has no typed transition; run journal doctor",
            summary.unrecorded_answer_blocks.join(", ")
        );
    }
    println!("rounds (same-depth positions could not have read each other):");
    for round in &summary.rounds {
        println!(
            "  round {}: {} — {}",
            round.depth,
            round
                .positions
                .iter()
                .map(|position| position.id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            round.participants.join(", ")
        );
    }
    println!(
        "unanswered: {}",
        if summary.unanswered.is_empty() {
            "(none)".to_string()
        } else {
            summary.unanswered.join(", ")
        }
    );
    if summary.unplaced > 0 {
        println!(
            "unplaced: {} position{} in the file that no event carries, so \
             nothing can reference {} and nothing above counts {} as answered",
            summary.unplaced,
            if summary.unplaced == 1 { "" } else { "s" },
            if summary.unplaced == 1 { "it" } else { "them" },
            if summary.unplaced == 1 { "it" } else { "them" },
        );
    }
    if summary.detached > 0 {
        println!(
            "detached: {} recorded position{} with no recognized matching heading id, \
             counted in the rounds above; any unmatched text is reported as unplaced",
            summary.detached,
            if summary.detached == 1 { "" } else { "s" },
        );
    }
    match &summary.resolution {
        Some(resolution) => {
            println!(
                "resolution: {} by {} — resolver {}",
                resolution.outcome,
                resolution.resolver,
                if resolution.resolver_participated {
                    "also authored a position"
                } else {
                    "did not author a position"
                }
            );
            if let Some(decision) = &resolution.decision {
                println!("decision: {decision}");
            }
        }
        None => println!("resolution: open"),
    }
    Ok(0)
}

/// The journal house timestamp: RFC 3339 seconds in UTC with a `Z` suffix —
/// the exact spelling `JournalEvent.ts` uses, so an inline prose stamp and an
/// event-log stamp are lexically identical and cross-greppable. Dated inline
/// headings come from here: the tool computes `now`, an agent never authors
/// a clock value it could skip or fabricate.
fn stamp() -> Result<i32> {
    println!("{}", Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true));
    Ok(0)
}

/// Question ids posed on this artifact that no `answer` event has settled.
///
/// Only typed questions are visible here. A question written as prose is
/// invisible to every derived view, which is the reason the guide asks for the
/// verb rather than the paragraph.
fn unanswered_questions(events: &[JournalEvent], filename: &str) -> Vec<String> {
    let amendments = Amendments::collect(events, filename);
    let answered: HashSet<&str> = events
        .iter()
        .filter(|event| {
            event.known() && event.event == "answer" && event.file.as_deref() == Some(filename)
        })
        .filter_map(|event| event.question_id.as_deref())
        .filter(|question| amendments.answer_stands(question))
        .collect();
    let mut open = events
        .iter()
        .filter(|event| {
            event.known() && event.event == "question" && event.file.as_deref() == Some(filename)
        })
        .filter_map(|event| event.question_id.clone())
        .filter(|id| !answered.contains(id.as_str()))
        .collect::<Vec<_>>();
    open.sort();
    open.dedup();
    open
}

struct ConsumePlan {
    file: String,
    topic: String,
    kind: String,
}

pub(crate) fn consume(
    ctx: &Ctx,
    filename: &str,
    outcome: ConsumeOutcome,
    note: Option<&str>,
    decision: Option<&str>,
    drop_questions: bool,
    acknowledge_claim: &[String],
) -> Result<i32> {
    consume_many(
        ctx,
        &[filename.to_string()],
        None,
        outcome,
        note,
        decision,
        drop_questions,
        acknowledge_claim,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn consume_many(
    ctx: &Ctx,
    filenames: &[String],
    kind_filter: Option<&str>,
    outcome: ConsumeOutcome,
    note: Option<&str>,
    decision: Option<&str>,
    drop_questions: bool,
    acknowledge_claim: &[String],
    dry_run: bool,
) -> Result<i32> {
    if filenames.is_empty() {
        bail!("consume requires one or more artifact filenames");
    }
    let mut unique_files: Vec<&str> = Vec::with_capacity(filenames.len());
    for filename in filenames {
        if !unique_files.contains(&filename.as_str()) {
            unique_files.push(filename.as_str());
        }
    }
    if filenames.len() > 1 && kind_filter.is_none() {
        bail!(
            "consuming multiple artifacts ({} selected) requires --kind <KIND> so mixed-kind \
             selections are refused before writing",
            unique_files.len()
        );
    }

    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&dir))
        .transpose()?;
    let events = read_events(&dir)?;

    let mut plans: Vec<ConsumePlan> = Vec::with_capacity(unique_files.len());
    for filename in &unique_files {
        let (topic, kind) = check_artifact_name(ctx, filename)?;
        plans.push(ConsumePlan {
            file: (*filename).to_string(),
            topic,
            kind,
        });
    }

    if let Some(expected_kind) = kind_filter {
        let mismatched: Vec<(&str, &str)> = plans
            .iter()
            .filter(|plan| plan.kind != expected_kind)
            .map(|plan| (plan.file.as_str(), plan.kind.as_str()))
            .collect();
        if !mismatched.is_empty() {
            let listed = mismatched
                .iter()
                .map(|(file, kind)| format!("  {file} ({kind})"))
                .collect::<Vec<_>>()
                .join("\n");
            bail!(
                "--kind {expected_kind} refused {} mismatched artifact{} (nothing written):\n{listed}",
                mismatched.len(),
                if mismatched.len() == 1 { "" } else { "s" },
            );
        }
    }

    let mut decision_filename = None;
    let mut decision_project = None;
    let mut decision_kind = None;
    let mut decision_digest = None;
    let mut decision_project_label = None;
    if let Some(decision) = decision {
        if !matches!(outcome, ConsumeOutcome::Done) {
            bail!("--decision is valid only with --outcome done");
        }
        if decision.contains(['/', '\\']) {
            bail!("--decision takes an artifact filename, not a path");
        }
        let (project_prefix, artifact) = match decision.split_once("::") {
            Some((project, artifact)) => (Some(project), artifact),
            None => (None, decision),
        };
        let Some((_, _, kind)) = parse_artifact_name(artifact) else {
            bail!("{artifact:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
        };
        let conclusion_allowed = plans.iter().all(|plan| {
            is_actionable_kind(&plan.kind) && plan.kind != JournalKind::Discussion.as_str()
        });
        if kind != JournalKind::Decision.as_str()
            && !(conclusion_allowed && kind == JournalKind::Conclusion.as_str())
        {
            bail!("{artifact} is a {kind} artifact, not a decision");
        }

        let (decision_dir, other_project, project_label) = match project_prefix {
            Some(prefix) => {
                let project = registered_project(prefix)?;
                let other = project.journal_dir != dir;
                (
                    project.journal_dir.clone(),
                    other.then(|| project.slug.clone()),
                    other.then(|| project.label()),
                )
            }
            None => (dir.clone(), None, None),
        };
        let decision_path = if decision_dir.join(artifact).is_file() {
            decision_dir.join(artifact)
        } else if archive_dir(&decision_dir).join(artifact).is_file() {
            archive_dir(&decision_dir).join(artifact)
        } else {
            bail!(
                "no such decision artifact {artifact} in {} or its cold archive",
                decision_dir.display()
            );
        };
        let bytes = std::fs::read(&decision_path).with_context(|| {
            format!("cannot read decision artifact {}", decision_path.display())
        })?;
        decision_filename = Some(artifact.to_string());
        decision_project = other_project;
        decision_project_label = project_label;
        decision_kind = Some(kind);
        decision_digest = Some(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))));
    }

    // Atomic preflight: validate every selected artifact before writing any
    // consumption event.
    for plan in &plans {
        ensure_storage_settled(&dir, &events, &plan.file)?;
        if artifact_body_path(&dir, &plan.file).is_none() {
            return Err(missing_write_target(&dir, &plan.file));
        }
        if is_consumed(&events, &plan.file) {
            bail!("{} is already consumed (see the journal)", plan.file);
        }
        // An artifact can carry two different things: work to do, and a question
        // to settle. Consumption disposes of the work correctly, and would drop
        // the question into a file no queue lists — a derived view that silently
        // under-reports, which is the failure this whole surface exists to avoid.
        let open = unanswered_questions(&events, &plan.file);
        if !open.is_empty() && !drop_questions {
            bail!(
                "{} holds {} unanswered question{}: {}\n\
                 tip: settle it with `arc journal answer {} --question <id> \
                 --option <choice> --body-file -`, re-file it as its own artifact, \
                 or pass --drop-questions and say in --note where it went",
                plan.file,
                open.len(),
                if open.len() == 1 { "" } else { "s" },
                open.join(", "),
                plan.file,
            );
        }
        ensure_claims_acknowledged(&events, &plan.file, acknowledge_claim, "consume")?;
    }

    if dry_run {
        for plan in &plans {
            println!(
                "would consume: {} ({}) [{}]",
                plan.file,
                plan.kind,
                outcome.as_str()
            );
            if plan.kind == JournalKind::Discussion.as_str() {
                for warning in untested_discussion(&events, &plan.file) {
                    println!("warning: {warning}");
                }
            }
        }
        if let (Some(decision), Some(kind)) =
            (decision_filename.as_deref(), decision_kind.as_deref())
        {
            let project = decision_project_label
                .as_deref()
                .map(|label| format!("{label}::"))
                .unwrap_or_default();
            println!("resolved by: {project}{decision}   ({kind})");
        }
        println!(
            "dry run: would consume {} artifact(s) [{}]; nothing written",
            plans.len(),
            outcome.as_str()
        );
        return Ok(0);
    }

    let now = Utc::now();
    let mut records = Vec::with_capacity(plans.len());
    for plan in &plans {
        let mut event = JournalEvent::base(ctx, now, &plan.topic, "consumed");
        event.file = Some(plan.file.clone());
        event.outcome = Some(outcome.as_str().to_string());
        event.note = note.map(str::to_string);
        event.decision = decision_filename.clone();
        event.decision_project = decision_project.clone();
        event.decision_kind = decision_kind.clone();
        event.decision_digest = decision_digest.clone();
        records.push(event);
    }
    append_events(ctx, &dir, &records)?;
    for plan in &plans {
        println!("consumed: {} [{}]", plan.file, outcome.as_str());
        // A one-participant discussion is a legitimate way to settle something,
        // and the resolver is already required to be a person or a lead. What the
        // resolver should not do is resolve one without being told which it was:
        // `discussion` renders these two facts, and until now `consume` read
        // neither, so one round by one model was disposed of with exactly the
        // ceremony a reversal survived. Discarding earns the warning too — more
        // so, since nothing at all is kept.
        if plan.kind == JournalKind::Discussion.as_str() {
            for warning in untested_discussion(&events, &plan.file) {
                println!("warning: {warning}");
            }
        }
    }
    if let (Some(decision), Some(kind)) = (decision_filename.as_deref(), decision_kind.as_deref()) {
        let project = decision_project_label
            .as_deref()
            .map(|label| format!("{label}::"))
            .unwrap_or_default();
        println!("resolved by: {project}{decision}   ({kind})");
    }
    Ok(0)
}

struct ReopenPlan {
    file: String,
    topic: String,
    outcome: String,
    consumption_ids: Vec<Option<String>>,
    archived: bool,
}

/// Read local `begin --from-journal` promotions recorded in the project's
/// ledger, keyed by journal artifact filename. Returns `None` when no ledger is
/// present or readable (e.g. a global journal or non-Git journal).
fn local_journal_promotions(project: &Path, dir: &Path) -> Option<HashMap<String, String>> {
    let root = Store::resolve_root(project).ok()?;
    let store = Store::open_at_for(&root, project).ok()??;
    if store.rewrites().is_err() {
        return None;
    }
    let changes = all_changes_in(&store).ok()?;
    let own_dir = canonical_dir(dir);
    let mut map = HashMap::new();
    for change in changes {
        let Some(reference) = change.journal_ref else {
            continue;
        };
        let file = match split_qualified(&reference) {
            Some((prefix, file)) => {
                if canonical_dir(Path::new(prefix)) != own_dir {
                    continue;
                }
                file.to_string()
            }
            None => reference,
        };
        map.entry(file).or_insert(change.change_id);
    }
    Some(map)
}

/// Whether `global_file` exists in the operator global journal and records a
/// `promoted from ...::<filename>` note event, corroborating a project
/// memory's global-promotion consumption against uncorroborated free-text notes.
fn global_promotion_corroborated(filename: &str, global_file: &str) -> bool {
    let Ok(global_dir) = config::global_journal_dir() else {
        return false;
    };
    if artifact_body_path(&global_dir, global_file).is_none() {
        return false;
    }
    let Ok(global_events) = read_events(&global_dir) else {
        return false;
    };
    let suffix = format!("::{filename}");
    global_events.iter().any(|event| {
        event.known()
            && event.event == "note"
            && event.file.as_deref() == Some(global_file)
            && event
                .note
                .as_deref()
                .is_some_and(|note| note.starts_with("promoted from ") && note.ends_with(&suffix))
    })
}

/// Whether a legacy `consumed [superseded]` event without `promoted_to_global`
/// matches the structural signature emitted by `journal promote --global`: a
/// project memory whose `promoted to global::<dst>` destination is a bare
/// memory filename carrying the source's topic and the consumption event's own
/// UTC timestamp.
fn is_legacy_global_promotion_shape(
    dir: &Path,
    filename: &str,
    event: &JournalEvent,
    global_file: &str,
) -> bool {
    if is_global_dir(dir).unwrap_or(false) || global_file.contains(['/', '\\']) {
        return false;
    }
    let Some((_, src_topic, src_kind)) = parse_artifact_name(filename) else {
        return false;
    };
    if src_kind != JournalKind::Memory.as_str() || event.topic != src_topic {
        return false;
    }
    let Some((dst_stamp, dst_topic, dst_kind)) = parse_artifact_name(global_file) else {
        return false;
    };
    if dst_kind != JournalKind::Memory.as_str() || dst_topic != src_topic {
        return false;
    }
    event
        .timestamp()
        .is_some_and(|ts| ts.format("%Y%m%dT%H%M%SZ").to_string() == dst_stamp)
}

/// Whether `value` has the exact shape `ids::new_change_id` issues
/// (`<valid-slug>-<6 lowercase base32 chars>`), used only as a fallback when
/// no local ledger is readable to corroborate a legacy `change <id>` note.
fn is_change_id_shape(value: &str) -> bool {
    let Some((slug, suffix)) = value.rsplit_once('-') else {
        return false;
    };
    suffix.len() == 6
        && suffix.bytes().all(|b| {
            b.is_ascii_digit()
                || matches!(
                    b,
                    b'a'..=b'h' | b'j'..=b'k' | b'm'..=b'n' | b'p'..=b't' | b'v'..=b'z'
                )
        })
        && crate::ids::validate_slug(slug).is_ok()
}

/// Structural handoff evidence on `filename` across the journal's durable
/// history, the project's ledger (when readable), and the global journal.
///
/// Checked across the artifact's full durable evidence rather than only its
/// current standing consumption so an unrelated ordinary consumption (including
/// one imported from another replica) cannot mask an active transition or
/// promotion. Every match is typed or corroborated so free-text `--note`
/// strings such as `"change of plans"` are never mistaken for promotions.
fn handoff_evidence(
    dir: &Path,
    events: &[JournalEvent],
    promoted_changes: Option<&HashMap<String, String>>,
    filename: &str,
) -> Option<String> {
    // 1. Typed kind-transition relation (`journal transition`).
    if let Some(transition) = events.iter().rev().find(|event| {
        event.known()
            && event.event == "transition"
            && event.supersedes.as_deref() == Some(filename)
            && event.file.is_some()
    }) {
        let successor = transition.file.as_deref().unwrap_or_default();
        return Some(format!("transitioned to {successor}"));
    }

    // 2. Authoritative local ledger promotion (`begin --from-journal FILE`).
    if let Some(change_id) = promoted_changes.and_then(|map| map.get(filename)) {
        return Some(format!("promoted to change {change_id}"));
    }

    // 3. Typed promotion records (`promoted` or `consumed` carrying a typed
    //    `promotion` or `promoted_to_global` payload) anywhere in the
    //    artifact's log.
    if let Some(promotion) = events.iter().rev().find_map(|event| {
        (event.known()
            && event.file.as_deref() == Some(filename)
            && matches!(event.event.as_str(), "promoted" | "consumed"))
        .then_some(event.promotion.as_ref())
        .flatten()
    }) {
        return Some(format!(
            "promoted to change {} (repository {})",
            promotion.change_id, promotion.repository_id
        ));
    }
    if let Some(global_file) = events.iter().rev().find_map(|event| {
        (event.known()
            && event.event == "consumed"
            && event.file.as_deref() == Some(filename)
            && event.outcome.as_deref() == Some(ConsumeOutcome::Superseded.as_str()))
        .then_some(event.promoted_to_global.as_deref())
        .flatten()
    }) {
        return Some(format!("promoted to global::{global_file}"));
    }

    // 4. Corroborated legacy/global handoff consumptions in the artifact's log.
    for event in events.iter().rev() {
        if !event.known()
            || event.event != "consumed"
            || event.file.as_deref() != Some(filename)
            || event.outcome.as_deref() != Some(ConsumeOutcome::Superseded.as_str())
        {
            continue;
        }
        let Some(note) = event.note.as_deref() else {
            continue;
        };
        if let Some(successor) = note.strip_prefix("transitioned to ").map(str::trim) {
            if parse_artifact_name(successor).is_some()
                && artifact_body_path(dir, successor)
                    .and_then(|path| artifact_supersedes(&path))
                    .as_deref()
                    == Some(filename)
            {
                return Some(format!("transitioned to {successor}"));
            }
        }
        if let Some(global_file) = note.strip_prefix("promoted to global::") {
            if !global_file.contains(['/', '\\'])
                && parse_artifact_name(global_file)
                    .is_some_and(|(_, _, kind)| kind == JournalKind::Memory.as_str())
                && (global_promotion_corroborated(filename, global_file)
                    || is_legacy_global_promotion_shape(dir, filename, event, global_file))
            {
                return Some(format!("promoted to global::{global_file}"));
            }
        }
        if promoted_changes.is_none() {
            if let Some(change_id) = note.strip_prefix("change ").map(str::trim) {
                if is_change_id_shape(change_id) {
                    return Some(format!("promoted to change {change_id}"));
                }
            }
        }
    }

    None
}

fn non_consumed_state(
    dir: &Path,
    events: &[JournalEvent],
    filename: &str,
    kind: &str,
    archived: bool,
) -> &'static str {
    if pending_transition(dir, events, filename) {
        return "pending transition";
    }
    if archived {
        if artifact_resolution(events, filename).0.as_deref() == Some("unresolved") {
            return "archived, unresolved";
        }
        return "archived";
    }
    let previously_reopened = events
        .iter()
        .rev()
        .filter(|event| event.file.as_deref() == Some(filename) && event.known())
        .find(|event| matches!(event.event.as_str(), "consumed" | "reopened"))
        .is_some_and(|event| event.event == "reopened");
    match (is_actionable_kind(kind), previously_reopened) {
        (true, true) => "open (already reopened)",
        (true, false) => "open",
        (false, true) => "live (already reopened)",
        (false, false) => "live",
    }
}

fn reopen(
    ctx: &Ctx,
    files: &[String],
    session: Option<&str>,
    since: Option<&str>,
    until: Option<&str>,
    reason: &str,
    dry_run: bool,
) -> Result<i32> {
    let reason = reason.trim();
    if reason.is_empty() {
        bail!("--reason must not be empty");
    }
    let has_files = !files.is_empty();
    let has_window = session.is_some() || since.is_some() || until.is_some();
    if has_files && has_window {
        bail!("pass artifact filenames or --session with --since, not both");
    }
    if !has_files && !has_window {
        bail!("reopen requires one or more artifact filenames, or --session with --since");
    }
    let window = if has_window {
        let Some(session) = session else {
            bail!("--since and --until require --session");
        };
        let session = session.trim();
        if session.is_empty() {
            bail!("--session must not be empty");
        }
        let Some(since_raw) = since else {
            bail!("--session requires --since to bound the consumption window");
        };
        let since_ts =
            parse_since(since_raw).with_context(|| format!("invalid --since {since_raw:?}"))?;
        let until_ts = until
            .map(|raw| parse_since(raw).with_context(|| format!("invalid --until {raw:?}")))
            .transpose()?;
        if let Some(until_ts) = until_ts {
            if until_ts < since_ts {
                bail!(
                    "--until ({}) is earlier than --since ({since_raw})",
                    until.unwrap_or_default()
                );
            }
        }
        Some((session.to_string(), since_ts, until_ts))
    } else {
        None
    };

    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory;
    let project = resolution.anchor.as_deref().unwrap_or(&ctx.cwd);
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&dir))
        .transpose()?;
    let events = read_events(&dir)?;
    let promoted_changes = if is_global_dir(&dir)? {
        None
    } else {
        local_journal_promotions(project, &dir)
    };

    let mut plans: Vec<ReopenPlan> = Vec::new();
    let mut skipped_handoffs: Vec<(String, String)> = Vec::new();
    let mut skipped_concurrent: Vec<(String, usize)> = Vec::new();
    if let Some((target_session, since_ts, until_ts)) = &window {
        let mut active_by_file: HashMap<&str, Vec<ActiveConsumption<'_>>> = HashMap::new();
        for (index, event) in events.iter().enumerate() {
            if !event.known() {
                continue;
            }
            let Some(file) = event.file.as_deref() else {
                continue;
            };
            if parse_artifact_name(file).is_none() {
                continue;
            }
            match event.event.as_str() {
                "consumed" if is_valid_consumption_event(event) => {
                    let id = event.consumption_id();
                    let list = active_by_file.entry(file).or_default();
                    if let Some(existing) = list
                        .iter_mut()
                        .find(|entry| entry.id.is_some() && entry.id == id)
                    {
                        existing.index = index;
                        existing.event = event;
                    } else {
                        list.push(ActiveConsumption { index, id, event });
                    }
                }
                "reopened" => {
                    if let Some(list) = active_by_file.get_mut(file) {
                        match event.reopens.as_deref() {
                            Some(target) => {
                                list.retain(|entry| entry.id.as_deref() != Some(target))
                            }
                            None => list.clear(),
                        }
                    }
                }
                _ => {}
            }
        }
        let matches_window = |entry: &ActiveConsumption<'_>| {
            entry.event.session() == Some(target_session.as_str())
                && entry
                    .event
                    .timestamp()
                    .is_some_and(|ts| ts >= *since_ts && until_ts.is_none_or(|until| ts <= until))
        };
        let mut candidates: Vec<(usize, &str, Vec<ActiveConsumption<'_>>)> = active_by_file
            .into_iter()
            .filter_map(|(file, active)| {
                if active.is_empty() || relocation(&events, file).is_some() {
                    return None;
                }
                // Only artifacts whose standing consumption belongs to the
                // requested session and window are eligible.
                let standing = select_standing_consumption(&active)?;
                if !matches_window(standing) {
                    return None;
                }
                let standing_index = standing.index;
                Some((standing_index, file, active))
            })
            .collect();
        candidates.sort_by_key(|(index, _, _)| *index);
        for (_, file, active) in candidates {
            if let Some(handoff) = handoff_evidence(&dir, &events, promoted_changes.as_ref(), file)
            {
                skipped_handoffs.push((file.to_string(), handoff));
                continue;
            }
            let outside = active.iter().filter(|entry| !matches_window(entry)).count();
            if outside > 0 {
                skipped_concurrent.push((file.to_string(), outside));
                continue;
            }
            let (topic, _) = check_artifact_name(ctx, file)?;
            ensure_storage_settled(&dir, &events, file)?;
            let Some(path) = artifact_body_path(&dir, file) else {
                return Err(missing_write_target(&dir, file));
            };
            let standing_outcome = select_standing_consumption(&active)
                .and_then(|entry| entry.event.outcome.clone())
                .unwrap_or_default();
            plans.push(ReopenPlan {
                file: file.to_string(),
                topic,
                outcome: standing_outcome,
                consumption_ids: active.into_iter().map(|entry| entry.id).collect(),
                archived: !dir.join(file).is_file() && path.is_file(),
            });
        }
    } else {
        for filename in files {
            if plans.iter().any(|plan| plan.file == *filename) {
                continue;
            }
            let (topic, kind) = check_artifact_name(ctx, filename)?;
            if let Some(refusal) = relocated_refusal(&dir, filename) {
                return Err(refusal);
            }
            ensure_storage_settled(&dir, &events, filename)?;
            let Some(path) = artifact_body_path(&dir, filename) else {
                return Err(missing_write_target(&dir, filename));
            };
            let archived = !dir.join(filename).is_file() && path.is_file();
            let active = active_consumptions(&events, filename);
            let Some(standing) = select_standing_consumption(&active).map(|entry| entry.event)
            else {
                let state = non_consumed_state(&dir, &events, filename, &kind, archived);
                bail!("{filename} is not consumed (current state: {state})");
            };
            if let Some(handoff) =
                handoff_evidence(&dir, &events, promoted_changes.as_ref(), filename)
            {
                bail!("cannot reopen {filename}: consumption is a structural handoff ({handoff})");
            }
            plans.push(ReopenPlan {
                file: filename.clone(),
                topic,
                outcome: standing.outcome.clone().unwrap_or_default(),
                consumption_ids: active.into_iter().map(|entry| entry.id).collect(),
                archived,
            });
        }
    }

    for (file, handoff) in &skipped_handoffs {
        eprintln!("skipped handoff: {file} ({handoff})");
    }
    for (file, outside) in &skipped_concurrent {
        eprintln!(
            "skipped concurrent: {file} ({outside} active consumption(s) outside the requested session/window would keep it consumed; reopen explicitly by filename to clear all)"
        );
    }

    if plans.is_empty() {
        if let Some((target_session, _, _)) = &window {
            println!(
                "no currently consumed artifacts matched session {target_session} in the requested window"
            );
        }
        if dry_run {
            println!("dry run: nothing written");
        }
        return Ok(0);
    }

    let detail = |plan: &ReopenPlan| -> String {
        let count = if plan.consumption_ids.len() > 1 {
            format!("; {} concurrent consumptions", plan.consumption_ids.len())
        } else {
            String::new()
        };
        let suffix = if plan.archived { " (cold archive)" } else { "" };
        format!("[was {}{count}]{suffix}", plan.outcome)
    };

    if dry_run {
        for plan in &plans {
            println!("would reopen: {} {}", plan.file, detail(plan));
        }
        println!(
            "dry run: would reopen {} artifact(s); nothing written",
            plans.len()
        );
        return Ok(0);
    }

    let now = Utc::now();
    let mut records: Vec<JournalEvent> = Vec::new();
    for plan in &plans {
        for consumption_id in &plan.consumption_ids {
            let mut event = JournalEvent::base(ctx, now, &plan.topic, "reopened");
            event.file = Some(plan.file.clone());
            event.note = Some(reason.to_string());
            event.reopens = consumption_id.clone();
            records.push(event);
        }
    }
    append_events(ctx, &dir, &records)?;
    for plan in &plans {
        println!("reopened: {} {}", plan.file, detail(plan));
        if plan.archived {
            eprintln!(
                "note: {} is in the cold archive; run `arc journal unarchive {}` to restore it to hot storage",
                plan.file, plan.file
            );
        }
    }
    Ok(0)
}

fn archive(
    ctx: &Ctx,
    filename: Option<&str>,
    consumed: bool,
    older_than_days: Option<u64>,
    note: Option<&str>,
    unresolved: bool,
    acknowledge_claim: &[String],
) -> Result<i32> {
    let hot = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&hot)?;
    if consumed {
        let events = read_events(&hot)?;
        let mut names = sorted_artifact_names(&hot)?;
        names.extend(
            events
                .iter()
                .filter(|e| e.event == "storage-intent")
                .filter_map(|e| e.file.clone()),
        );
        names.sort();
        names.dedup();
        let pinned = pins::pinned_files(&events);
        for name in names {
            let Some((stamp, _, kind)) = parse_artifact_name(&name) else {
                continue;
            };
            if (is_actionable_kind(&kind) || kind == "memory")
                && is_consumed(&events, &name)
                && older_than_days.is_none_or(|days| timestamp_older_than(&stamp, days))
                && (hot.join(&name).is_file() || pending_storage(&events, &name).is_some())
            {
                if pinned.contains(&name) && pending_storage(&events, &name).is_none() {
                    eprintln!("kept, pinned: {name}");
                    continue;
                }
                archive_one(ctx, &hot, &name, note, acknowledge_claim, false)?;
                println!("{name}");
            }
        }
    } else {
        let filename = filename.context("archive requires a filename or --consumed")?;
        archive_one(ctx, &hot, filename, note, acknowledge_claim, unresolved)?;
        println!("{filename}");
    }
    Ok(0)
}

fn unarchive(ctx: &Ctx, filename: &str) -> Result<i32> {
    let (topic, _) = check_artifact_name(ctx, filename)?;
    let hot = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&hot)?;
    let events = read_events(&hot)?;
    require_stored(&hot, &events, filename)?;
    move_artifact(ctx, &hot, &events, filename, "unarchive", None, None)?;
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "unarchived");
    event.file = Some(filename.to_string());
    append_event(ctx, &hot, &event)?;
    // Restoration does not alter resolution or revive a claim.
    println!("unarchived: {filename} ({topic})");
    Ok(0)
}

/// What a relocation was told to accept instead of refusing.
struct RelocationAcknowledgements<'a> {
    claims: &'a [String],
    transition: bool,
    questions: bool,
}

/// One artifact a relocation moves, checked before anything moves.
struct RelocationPlan {
    file: String,
    topic: String,
    /// Copies of the body inside the journal: hot, cold, and a prepared
    /// transition copy, whichever exist.
    copies: Vec<PathBuf>,
    digest: String,
    destination: PathBuf,
    /// Whether the destination already holds this body.
    copied: bool,
    /// Whether the tombstone is already recorded: an interrupted relocation.
    recorded: bool,
    claims: Vec<String>,
    /// Content-addressed attachments referenced by this artifact.
    attachments: Vec<attachments::AttachmentId>,
}

fn relocate(
    ctx: &Ctx,
    files: &[String],
    to: &str,
    reason: &str,
    accept: RelocationAcknowledgements<'_>,
    dry_run: bool,
) -> Result<i32> {
    if reason.trim().is_empty() {
        bail!("--reason must not be empty");
    }
    let hot = resolve_dir(&ctx.cwd)?;
    let destination = relocation_destination(ctx, &hot, to)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&hot))
        .transpose()?;
    let events = read_events(&hot)?;
    let mut plans: Vec<RelocationPlan> = Vec::new();
    for file in files {
        if plans.iter().any(|plan| &plan.file == file) {
            continue;
        }
        plans.push(plan_relocation(
            ctx,
            &hot,
            &events,
            file,
            &destination,
            &accept,
        )?);
    }
    for plan in &plans {
        if dry_run {
            println!(
                "would relocate: {} -> {} ({})",
                plan.file,
                plan.destination.display(),
                plan.digest
            );
            continue;
        }
        execute_relocation(ctx, &hot, plan, reason.trim())?;
        println!(
            "relocated: {} -> {} ({})",
            plan.file,
            plan.destination.display(),
            plan.digest
        );
    }
    if dry_run {
        println!("dry run: nothing written");
    }
    Ok(0)
}

/// The absolute destination directory, refused when arc reads anything
/// beneath it.
fn relocation_destination(ctx: &Ctx, hot: &Path, to: &str) -> Result<PathBuf> {
    let requested = config::expand_tilde(to)?;
    let requested = if requested.is_absolute() {
        requested
    } else {
        ctx.cwd.join(requested)
    };
    let resolved = resolve_existing_prefix(&requested)?;
    let cfg = config::load()?;
    let mut protected = vec![cfg.ai_home.clone(), hot.to_path_buf(), archive_dir(hot)];
    if let Some(data_root) = &cfg.data_root {
        protected.push(data_root.clone());
    }
    for (_, journal) in crate::registry::known_journals(&cfg)? {
        protected.push(archive_dir(&journal));
        protected.push(journal);
    }
    for root in protected {
        let root = resolve_existing_prefix(&root)?;
        if resolved.starts_with(&root) {
            bail!(
                "{} is inside {}, which arc reads; relocate to a directory outside arc",
                resolved.display(),
                root.display()
            );
        }
    }
    Ok(resolved)
}

/// `path` with its longest existing prefix canonicalized and the rest kept,
/// so a destination not created yet compares like one that exists.
fn resolve_existing_prefix(path: &Path) -> Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        rest.push(name.to_os_string());
        if !existing.pop() {
            break;
        }
    }
    let mut resolved = std::fs::canonicalize(&existing)
        .with_context(|| format!("cannot resolve {}", existing.display()))?;
    for name in rest.into_iter().rev() {
        if name == ".." || name == "." {
            bail!("{} must not climb out with `..`", path.display());
        }
        resolved.push(name);
    }
    Ok(resolved)
}

fn plan_relocation(
    ctx: &Ctx,
    hot: &Path,
    events: &[JournalEvent],
    file: &str,
    destination: &Path,
    accept: &RelocationAcknowledgements<'_>,
) -> Result<RelocationPlan> {
    let (topic, _) = check_artifact_name(ctx, file)?;
    let copies: Vec<PathBuf> = [
        hot.join(file),
        archive_dir(hot).join(file),
        transition_body_path(hot, file),
    ]
    .into_iter()
    .filter(|path| path.is_file())
    .collect();
    let target = destination.join(file);
    if let Some(tombstone) = relocation(events, file) {
        let digest = tombstone.storage_digest.clone().unwrap_or_default();
        let recorded = tombstone.storage_destination.as_deref().map(PathBuf::from);
        if copies.is_empty() {
            bail!(
                "{file} was already relocated to {}",
                recorded.as_deref().unwrap_or(&target).display()
            );
        }
        // An interrupted relocation: the tombstone is written and the copy
        // verified, so only the journal's copies remain to remove.
        let recorded = recorded.context("the tombstone names no destination")?;
        if !recorded.is_file() || body_digest(&recorded)? != digest {
            bail!(
                "{file} has a tombstone naming {}, which does not hold its body; restore that copy before finishing the relocation",
                recorded.display()
            );
        }
        let dest_dir = recorded
            .parent()
            .context("recorded relocation destination has no parent")?;
        let body_text = std::fs::read_to_string(&recorded).unwrap_or_default();
        let planned_attachments =
            attachments::plan_relocation_attachments(hot, events, file, &body_text, dest_dir)?;
        return Ok(RelocationPlan {
            file: file.to_string(),
            topic,
            copies,
            digest,
            destination: recorded,
            copied: true,
            recorded: true,
            claims: Vec::new(),
            attachments: planned_attachments,
        });
    }
    let Some(body) = artifact_body_path(hot, file) else {
        return Err(missing_write_target(hot, file));
    };
    pins::refuse_pinned_move(events, file, "relocate")?;
    let digest = body_digest(&body)?;
    for copy in &copies {
        if copy != &transition_body_path(hot, file) && body_digest(copy)? != digest {
            bail!("conflicting hot and cold bodies for {file}");
        }
    }
    let body_text = std::fs::read_to_string(&body).unwrap_or_default();
    let planned_attachments =
        attachments::plan_relocation_attachments(hot, events, file, &body_text, destination)?;
    let unfinished = pending_storage(events, file).is_some()
        || pending_transition(hot, events, file)
        || events.iter().any(|event| {
            event.event == "transition"
                && event.supersedes.as_deref() == Some(file)
                && !event.creates_artifact(hot, events)
        });
    if unfinished && !accept.transition {
        bail!(
            "{file} has an unfinished transition or storage move; finish it first (journal doctor names it), or pass --acknowledge-transition to leave it unfinished"
        );
    }
    ensure_claims_acknowledged(events, file, accept.claims, "relocate")?;
    let questions = unanswered_questions(events, file);
    if !questions.is_empty() && !accept.questions {
        bail!(
            "{file} holds {} unanswered question{} ({}); pass --drop-questions to leave {} undecided",
            questions.len(),
            if questions.len() == 1 { "" } else { "s" },
            questions.join(", "),
            if questions.len() == 1 { "it" } else { "them" }
        );
    }
    let copied = match std::fs::symlink_metadata(&target) {
        Ok(_) if body_digest(&target).ok().as_deref() == Some(digest.as_str()) => true,
        Ok(_) => bail!(
            "{} already exists with a different body; nothing was relocated",
            target.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", target.display()))
        }
    };
    Ok(RelocationPlan {
        file: file.to_string(),
        topic,
        copies,
        digest,
        destination: target,
        copied,
        recorded: false,
        claims: open_artifact_claims(events, file)
            .into_iter()
            .map(|claim| claim.state.claim_id)
            .collect(),
        attachments: planned_attachments,
    })
}

/// Copy, verify, record, then remove: an interruption at any step leaves
/// the body in the journal or a tombstone naming a verified copy, and a
/// rerun finishes from there.
fn execute_relocation(ctx: &Ctx, hot: &Path, plan: &RelocationPlan, reason: &str) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let directory = plan
        .destination
        .parent()
        .context("destination has no parent")?;
    if !plan.copied {
        if !directory.is_dir() {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("cannot create {}", directory.display()))?;
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
        let source = plan.copies.first().context("no copy to relocate")?;
        let body = std::fs::read(source)?;
        let staged = directory.join(format!(".{}.{}.relocating", plan.file, ulid::Ulid::new()));
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)
            .with_context(|| format!("cannot write {}", staged.display()))?;
        out.write_all(&body)?;
        out.sync_all()?;
        drop(out);
        let linked = std::fs::hard_link(&staged, &plan.destination);
        std::fs::remove_file(&staged)?;
        linked.with_context(|| format!("cannot create {}", plan.destination.display()))?;
        File::open(directory)?.sync_all()?;
    }
    if body_digest(&plan.destination)? != plan.digest {
        bail!(
            "{} does not match {}'s digest; nothing was removed",
            plan.destination.display(),
            plan.file
        );
    }
    attachments::copy_relocation_attachments(hot, directory, &plan.attachments)?;
    if !plan.recorded {
        let mut event = JournalEvent::base(ctx, Utc::now(), &plan.topic, "relocated");
        event.file = Some(plan.file.clone());
        event.note = Some(reason.to_string());
        event.storage_source = plan.copies.first().map(|path| path.display().to_string());
        event.storage_destination = Some(plan.destination.display().to_string());
        event.storage_digest = Some(plan.digest.clone());
        event.storage_claims = plan.claims.clone();
        append_event(ctx, hot, &event)?;
    }
    for copy in &plan.copies {
        std::fs::remove_file(copy).with_context(|| format!("cannot remove {}", copy.display()))?;
        File::open(copy.parent().context("copy has no parent")?)?.sync_all()?;
    }
    if !plan.attachments.is_empty() {
        let events = read_events(hot)?;
        let leaving = BTreeSet::from([plan.file.as_str()]);
        let cold = archive_dir(hot);
        attachments::prune_unreferenced_from_store(
            hot,
            &cold,
            &events,
            &plan.attachments,
            &leaving,
        )?;
        attachments::prune_unreferenced_from_store(
            &cold,
            hot,
            &events,
            &plan.attachments,
            &leaving,
        )?;
    }
    Ok(())
}

/// What a redaction writes: replacement pairs, or a whole new body.
enum Rewrite {
    Replace(Vec<(String, String)>),
    Body(String),
}

fn redact(ctx: &Ctx, file: &str, rewrite: Rewrite, reason: &str, dry_run: bool) -> Result<i32> {
    if reason.trim().is_empty() {
        bail!("--reason must not be empty");
    }
    let (topic, _) = check_artifact_name(ctx, file)?;
    let hot = resolve_dir(&ctx.cwd)?;
    let _transition = (!dry_run)
        .then(|| lock_journal_transition(&hot))
        .transpose()?;
    let events = read_events(&hot)?;
    if let Some(tombstone) = relocation(&events, file) {
        bail!(
            "{file} was relocated to {}; nothing in this journal holds its body",
            tombstone.storage_destination.as_deref().unwrap_or_default()
        );
    }
    ensure_storage_settled(&hot, &events, file)?;
    if transition_body_path(&hot, file).exists() {
        bail!(
            "{file} has an unfinished transition whose prepared copy would keep the old text; finish the transition first"
        );
    }
    let Some(path) = artifact_body_path(&hot, file) else {
        return Err(missing_write_target(&hot, file));
    };
    let old = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let own: Vec<JournalEvent> = events
        .iter()
        .filter(|event| event.file.as_deref() == Some(file))
        .cloned()
        .collect();
    let new = match rewrite {
        Rewrite::Body(body) => body,
        Rewrite::Replace(pairs) => {
            let mut body = old.clone();
            for (index, (from, to)) in pairs.iter().enumerate() {
                if from.is_empty() || !body.contains(from.as_str()) {
                    bail!("replacement {} matches nothing in {file}", index + 1);
                }
                body = body.replace(from.as_str(), to);
            }
            body
        }
    };
    if new == old {
        bail!("the rewrite leaves {file} unchanged");
    }
    let redaction = redaction_of(file, &old, &new, &own)?;
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "redacted");
    event.file = Some(file.to_string());
    event.note = Some(reason.trim().to_string());
    event.redaction = Some(redaction.clone());
    let mut after_events = own.clone();
    after_events.push(event.clone());
    let before_ids: Vec<String> = crate::journal_exchange::sections(&old, &own)?
        .into_iter()
        .map(|section| section.id)
        .collect();
    let after_ids: Vec<String> = crate::journal_exchange::sections(&new, &after_events)
        .with_context(|| format!("the rewrite breaks an appended entry of {file}"))?
        .into_iter()
        .map(|section| section.id)
        .collect();
    if before_ids != after_ids {
        bail!("the rewrite changes which entries {file} holds");
    }
    let changed: Vec<&str> = redaction
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect();
    if dry_run {
        println!(
            "would redact: {file} ({} -> {}); sections: {}",
            redaction.before,
            redaction.after,
            changed.join(", ")
        );
        println!("dry run: nothing written");
        return Ok(0);
    }
    // A rerun of an interrupted redaction finds its event already recorded.
    let recorded = own
        .iter()
        .rev()
        .find_map(JournalEvent::redaction)
        .is_some_and(|last| last.before == redaction.before && last.after == redaction.after);
    if !recorded {
        append_event(ctx, &hot, &event)?;
    }
    replace_body(&path, &new)?;
    println!(
        "redacted: {file} ({} -> {}); sections: {}",
        redaction.before,
        redaction.after,
        changed.join(", ")
    );
    Ok(0)
}

/// The before and after digests of `old` and `new` and of each section the
/// rewrite changed. Sections are found in `new` by the heading lines of the
/// appended entries `old` holds, in order; a rewrite that loses or reorders
/// one refuses.
fn redaction_of(
    file: &str,
    old: &str,
    new: &str,
    events: &[JournalEvent],
) -> Result<crate::journal_exchange::Redaction> {
    use crate::journal_exchange::body_digest as digest;
    let first_line = |text: &str| text.lines().next().map(str::to_string);
    if first_line(old).is_some_and(|line| line.starts_with("supersedes: "))
        && first_line(old) != first_line(new)
    {
        bail!("the rewrite changes the `supersedes:` line of {file}");
    }
    let sections = crate::journal_exchange::sections(old, events)?;
    let mut bounds = vec![0usize];
    let mut cursor = 0usize;
    for section in sections.iter().skip(1) {
        let heading = old[section.start..section.end]
            .trim_start_matches('\n')
            .lines()
            .next()
            .unwrap_or_default();
        let needle = format!("\n{heading}\n");
        let found = new[cursor..]
            .find(&needle)
            .or_else(|| {
                let tail = format!("\n{heading}");
                new[cursor..]
                    .ends_with(&tail)
                    .then(|| new.len() - cursor - tail.len())
            })
            .with_context(|| {
                format!(
                    "the rewrite changes, removes, or reorders the heading of entry {} in {file}",
                    section.id
                )
            })?;
        let start = cursor + found;
        bounds.push(start);
        cursor = start + 1;
    }
    let mut changed = Vec::new();
    for (index, section) in sections.iter().enumerate() {
        let new_start = bounds[index];
        let new_end = bounds.get(index + 1).copied().unwrap_or(new.len());
        let before = &old[section.start..section.end];
        let after = &new[new_start..new_end];
        if before != after {
            changed.push(crate::journal_exchange::RedactedSection {
                id: section.id.clone(),
                before: digest(before),
                after: digest(after),
            });
        }
    }
    Ok(crate::journal_exchange::Redaction {
        before: digest(old),
        after: digest(new),
        sections: changed,
    })
}

/// Replace a body file atomically, keeping its permissions.
fn replace_body(path: &Path, body: &str) -> Result<()> {
    publish_exchange_file(path, body.as_bytes())
}

fn timestamp_older_than(timestamp: &str, days: u64) -> bool {
    let Some(parsed) = parse_artifact_timestamp(timestamp) else {
        return false;
    };
    let Ok(days) = i64::try_from(days) else {
        return false;
    };
    parsed < Utc::now() - chrono::Duration::days(days)
}

fn storage_intent(
    ctx: &Ctx,
    topic: &str,
    operation: &str,
    source: &Path,
    destination: &Path,
    digest: &str,
) -> JournalEvent {
    let mut event = JournalEvent::base(ctx, Utc::now(), topic, "storage-intent");
    event.file = source
        .file_name()
        .map(|name| name.to_string_lossy().to_string());
    event.storage_operation = Some(operation.to_string());
    event.storage_id = Some(format!("storage-{}", ulid::Ulid::new()));
    event.storage_source = Some(source.display().to_string());
    event.storage_destination = Some(destination.display().to_string());
    event.storage_digest = Some(digest.to_string());
    event
}

fn storage_completed(ctx: &Ctx, topic: &str, intent: &JournalEvent) -> JournalEvent {
    let mut event = JournalEvent::base(ctx, Utc::now(), topic, "storage-completed");
    event.file = intent.file.clone();
    event.storage_id = intent.storage_id.clone();
    event.storage_claims = intent.storage_claims.clone();
    event.storage_resolution = intent.storage_resolution.clone();
    event.storage_operation = intent.storage_operation.clone();
    event.storage_source = intent.storage_source.clone();
    event.storage_destination = intent.storage_destination.clone();
    event.storage_digest = intent.storage_digest.clone();
    event.outcome = intent.outcome.clone();
    event.note = intent.note.clone();
    event
}

fn storage_is_complete(events: &[JournalEvent], intent: &JournalEvent) -> bool {
    let mut reached = false;
    events.iter().any(|done| {
        if std::ptr::eq(done, intent) {
            reached = true;
        }
        reached
            && done.event == "storage-completed"
            && done.storage_id == intent.storage_id
            && done.file == intent.file
            && done.storage_operation == intent.storage_operation
            && done.storage_source == intent.storage_source
            && done.storage_destination == intent.storage_destination
            && done.storage_digest == intent.storage_digest
    })
}

fn pending_storage<'a>(events: &'a [JournalEvent], filename: &str) -> Option<&'a JournalEvent> {
    if relocation(events, filename).is_some() {
        return None;
    }
    events.iter().rev().find(|e| {
        e.event == "storage-intent"
            && e.file.as_deref() == Some(filename)
            && !storage_is_complete(events, e)
    })
}

/// Each artifact's events in log order: those naming it as their file or as
/// the artifact they supersede.
struct FileIndex {
    by_file: HashMap<String, Vec<JournalEvent>>,
}

impl FileIndex {
    fn new(events: &[JournalEvent]) -> Self {
        let mut by_file: HashMap<String, Vec<JournalEvent>> = HashMap::new();
        for event in events {
            let file = event.file.as_deref();
            for named in [
                file,
                event
                    .supersedes
                    .as_deref()
                    .filter(|source| Some(*source) != file),
            ]
            .into_iter()
            .flatten()
            {
                by_file
                    .entry(named.to_string())
                    .or_default()
                    .push(event.clone());
            }
        }
        Self { by_file }
    }

    fn of(&self, file: &str) -> &[JournalEvent] {
        self.by_file.get(file).map_or(&[], Vec::as_slice)
    }
}

/// The tombstone of an artifact relocated out of this journal.
pub(crate) fn relocation<'a>(events: &'a [JournalEvent], file: &str) -> Option<&'a JournalEvent> {
    events
        .iter()
        .rev()
        .find(|event| event.event == "relocated" && event.file.as_deref() == Some(file))
}

pub(crate) fn ensure_storage_settled(
    hot: &Path,
    events: &[JournalEvent],
    file: &str,
) -> Result<()> {
    if pending_storage(events, file).is_some() {
        bail!("pending storage operation for {file}; retry its archive/unarchive command first");
    }
    if hot.join(file).try_exists()? && archive_dir(hot).join(file).try_exists()? {
        bail!("conflicting hot and cold bodies for {file}");
    }
    Ok(())
}

fn body_digest(path: &Path) -> Result<String> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        bail!("artifact is not a regular file: {}", path.display());
    }
    Ok(format!(
        "sha256:{}",
        hex::encode(Sha256::digest(std::fs::read(path)?))
    ))
}

/// Digest an already-open regular file handle without re-resolving any path.
pub(crate) fn body_digest_file(mut file: std::fs::File) -> Result<String> {
    use std::io::Read;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("artifact is not a regular file");
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))))
}

/// Open a bare journal artifact body from `hot` or its sibling cold archive
/// without following symlinks in either directory name or the filename.
pub(crate) fn open_artifact_body_nofollow(
    hot: &Path,
    filename: &str,
) -> Result<Option<std::fs::File>> {
    if series::bare_artifact_kind(filename).is_none() {
        return Ok(None);
    }
    let parent_path = hot
        .parent()
        .with_context(|| format!("journal directory {} has no parent", hot.display()))?;
    let hot_name = hot
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("journal directory {} has no valid name", hot.display()))?;
    let cold_name = format!("{hot_name}-archive");
    let parent = crate::custody::anchored::Dir::open_root(parent_path)
        .with_context(|| format!("cannot open journal root {}", parent_path.display()))?;
    for dir_name in [hot_name, cold_name.as_str()] {
        let Some(dir) = parent.descend(dir_name, None)? else {
            continue;
        };
        match dir.open_entry(filename) {
            Ok(file) => {
                if !file.metadata()?.is_file() {
                    bail!("artifact {filename} is not a regular file");
                }
                return Ok(Some(file));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if crate::custody::anchored::Dir::refused_link(&error) => {
                bail!("artifact {filename} is a symlink; refusing to follow it");
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot open artifact {filename} in {dir_name}"));
            }
        }
    }
    Ok(None)
}

/// Validate a bare artifact filename of `expected_kind` inside `hot` or its
/// sibling archive without following symlinks, and digest the open handle.
pub(crate) fn artifact_body_digest_nofollow(
    hot: &Path,
    filename: &str,
    expected_kind: &str,
    flag: &str,
) -> Result<String> {
    let Some(actual) = series::bare_artifact_kind(filename) else {
        bail!(
            "{flag} takes a bare {expected_kind} filename (<timestamp>-<topic>-{expected_kind}.md), not a path"
        );
    };
    if actual != expected_kind {
        bail!("{flag} takes a {expected_kind} artifact; {filename} is a {actual}");
    }
    let Some(file) = open_artifact_body_nofollow(hot, filename)? else {
        bail!(
            "no {expected_kind} {filename} as a regular file in {} or its cold archive",
            hot.display()
        );
    };
    body_digest_file(file)
}

fn same_storage_body(source: &Path, destination: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::symlink_metadata(source)?;
        let b = std::fs::symlink_metadata(destination)?;
        Ok(a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (source, destination);
        Ok(false)
    }
}

/// Refuse a storage move of a file that neither store of the journal at `hot`
/// holds and no pending move names, naming each other known journal that
/// holds it.
fn require_stored(hot: &Path, events: &[JournalEvent], filename: &str) -> Result<()> {
    if artifact_body_path(hot, filename).is_none() && pending_storage(events, filename).is_none() {
        return Err(missing_write_target(hot, filename));
    }
    Ok(())
}

/// A hard link claims the destination exclusively before unlinking the source.
/// An interrupted link/unlink pair retains the same inode at both paths.
fn move_artifact(
    ctx: &Ctx,
    hot: &Path,
    events: &[JournalEvent],
    filename: &str,
    operation: &str,
    outcome: Option<&str>,
    note: Option<&str>,
) -> Result<()> {
    let (topic, _) = check_artifact_name(ctx, filename)?;
    let cold = archive_dir(hot);
    let (source, destination) = if operation == "archive" {
        (hot.join(filename), cold.join(filename))
    } else {
        (cold.join(filename), hot.join(filename))
    };
    let pending = pending_storage(events, filename);
    let intent = if let Some(intent) = pending {
        if intent.storage_operation.as_deref() != Some(operation)
            || intent.storage_source.as_deref() != source.to_str()
            || intent.storage_destination.as_deref() != destination.to_str()
            || intent.outcome.as_deref() != outcome
        {
            bail!(
                "different storage operation pending for {filename}; retry the recorded operation"
            );
        }
        intent.clone()
    } else {
        if !source.try_exists()? {
            if destination.try_exists()?
                && events
                    .iter()
                    .rev()
                    .find(|e| e.file.as_deref() == Some(filename) && e.event == "storage-completed")
                    .is_some_and(|e| {
                        e.storage_operation.as_deref() == Some(operation)
                            && e.outcome.as_deref() == outcome
                    })
            {
                return Ok(());
            }
            bail!("no such artifact in source store: {}", source.display());
        }
        if destination.try_exists()? {
            bail!(
                "storage destination already exists: {}",
                destination.display()
            );
        }
        let mut intent = storage_intent(
            ctx,
            &topic,
            operation,
            &source,
            &destination,
            &body_digest(&source)?,
        );
        intent.outcome = outcome.map(str::to_string);
        intent.note = note.map(str::to_string);
        intent.storage_claims = open_artifact_claims(events, filename)
            .iter()
            .map(|claim| claim.state.claim_id.clone())
            .collect();
        intent.storage_resolution = artifact_resolution(events, filename).0;
        append_event(ctx, hot, &intent)?;
        intent
    };
    let source_exists = source.try_exists()?;
    let destination_exists = destination.try_exists()?;
    if !source_exists && !destination_exists {
        bail!("both storage paths missing for {filename}");
    }
    for path in [&source, &destination] {
        if path.try_exists()?
            && Some(body_digest(path)?).as_deref() != intent.storage_digest.as_deref()
        {
            bail!("storage digest mismatch for {}", path.display());
        }
    }
    if source_exists && destination_exists && !same_storage_body(&source, &destination)? {
        bail!("conflicting storage bodies for {filename}");
    }
    let (source_store, dest_store) = if operation == "archive" {
        (hot, cold.as_path())
    } else {
        (cold.as_path(), hot)
    };
    let body_path = if source_exists { &source } else { &destination };
    let body_text = std::fs::read_to_string(body_path).unwrap_or_default();
    let copied_attachments =
        attachments::copy_for_artifact(source_store, dest_store, &body_text, events, filename)?;
    if source_exists {
        if !destination_exists {
            std::fs::create_dir_all(destination.parent().context("destination has no parent")?)?;
            std::fs::hard_link(&source, &destination)
                .with_context(|| format!("cannot claim destination {}", destination.display()))?;
        }
        std::fs::remove_file(&source)?;
    }
    let leaving = BTreeSet::from([filename]);
    attachments::prune_unreferenced_from_store(
        source_store,
        dest_store,
        events,
        &copied_attachments,
        &leaving,
    )?;
    append_event(ctx, hot, &storage_completed(ctx, &topic, &intent))?;
    Ok(())
}

fn archive_one(
    ctx: &Ctx,
    hot: &Path,
    filename: &str,
    note: Option<&str>,
    acknowledge_claim: &[String],
    unresolved: bool,
) -> Result<()> {
    let (_, kind) = check_artifact_name(ctx, filename)?;
    if unresolved && kind != "discussion" {
        bail!("--unresolved is valid only for discussion artifacts");
    }
    let events = read_events(hot)?;
    if pending_storage(&events, filename).is_none() {
        pins::refuse_pinned_move(&events, filename, "archive")?;
    }
    archive_stored(ctx, hot, filename, note, acknowledge_claim, unresolved)
}

/// Move one artifact to the cold archive. `unresolved` shelves an unconsumed
/// artifact of any actionable kind; `archive_one` narrows that to discussions,
/// and a registration's retirement uses it for every kind it shelves.
fn archive_stored(
    ctx: &Ctx,
    hot: &Path,
    filename: &str,
    note: Option<&str>,
    acknowledge_claim: &[String],
    unresolved: bool,
) -> Result<()> {
    let (topic, kind) = check_artifact_name(ctx, filename)?;
    let events = read_events(hot)?;
    require_stored(hot, &events, filename)?;
    let consumed = is_consumed(&events, filename);
    if unresolved {
        if note.is_none_or(|v| v.trim().is_empty()) {
            bail!("archive --unresolved requires a nonempty --note");
        }
        if consumed {
            bail!("{filename} is already consumed");
        }
    } else if (is_actionable_kind(&kind) || kind == "memory") && !consumed {
        bail!("{filename} is actionable and must be consumed before it can be archived");
    }
    ensure_claims_acknowledged(&events, filename, acknowledge_claim, "archive")?;
    if unresolved
        && !hot.join(filename).try_exists()?
        && pending_storage(&events, filename).is_none()
    {
        body_digest(&archive_dir(hot).join(filename))?;
        let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "archived");
        event.file = Some(filename.to_string());
        event.outcome = Some("unresolved".to_string());
        event.note = note.map(str::to_string);
        append_event(ctx, hot, &event)?;
        return Ok(());
    }
    move_artifact(
        ctx,
        hot,
        &events,
        filename,
        "archive",
        unresolved.then_some("unresolved"),
        note,
    )?;
    let mut message = format!("archived {filename}");
    if let Some(note) = note {
        message.push_str(&format!(": {note}"));
    }
    append_journal(hot, ctx, Utc::now(), &topic, &message, None)
}

fn journal_tail(dir: &Path, limit: usize) -> Result<Vec<String>> {
    let lines: Vec<String> = read_events(dir)?
        .iter()
        .filter(|event| event.known())
        .map(render_event)
        .collect();
    let start = lines.len().saturating_sub(limit);
    Ok(lines[start..].to_vec())
}

// --- Ledger bridge: begin --from-journal, lifecycle auto-log, annotation ---

/// Verify a journal artifact exists and is an open, unconsumed actionable
/// item suitable to open a change from. Errors otherwise.
pub fn require_open_actionable(ctx: &Ctx, reference: &str) -> Result<String> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if !is_actionable_kind(&kind) {
        bail!(
            "{filename} is a {kind} artifact, not an actionable item ({}|{}|{}|{})",
            PRIMARY_ACTIONABLE_KINDS.join("|"),
            LATER_KIND,
            FEATURE_REQUEST_KIND,
            FEEDBACK_KIND
        );
    }
    let dir = &location.hot;
    ensure_storage_settled(dir, &read_events(dir)?, filename)?;
    if !dir.join(filename).is_file() {
        return Err(missing_artifact(&location, &dir.display().to_string()));
    }
    let events = read_events(dir)?;
    refuse_pending_successor(dir, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    // Promotion consumes the source as superseded, which never claims a
    // question was settled — and the artifact's body travels onto the change
    // as its seed brief, so the question goes with the work. That is why this
    // warns where `consume` refuses: `consume` claims disposal, promotion does
    // not. Either way the ids are named, because the artifact leaves the open
    // queue in both.
    let open = unanswered_questions(&events, filename);
    if !open.is_empty() {
        eprintln!(
            "warning: {filename} holds {} unanswered question{} ({}) that this change does not \
             settle; re-file it as its own artifact or it leaves the open queue undecided",
            open.len(),
            if open.len() == 1 { "" } else { "s" },
            open.join(", ")
        );
    }
    Ok(kind)
}

/// Whether two `--from-journal` references resolve to the exact same journal
/// directory and artifact filename.
pub(crate) fn same_artifact_reference(ctx: &Ctx, left: &str, right: &str) -> Result<bool> {
    let left = locate_artifact(ctx, left)?;
    let right = locate_artifact(ctx, right)?;
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    Ok(canonical(&left.hot) == canonical(&right.hot) && left.file == right.file)
}

/// Whether `reference` names an open, unconsumed, live actionable artifact in
/// its journal (without printing unanswered-question warnings).
pub(crate) fn reference_is_open_actionable(ctx: &Ctx, reference: &str) -> Result<bool> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        return Ok(false);
    };
    if !is_actionable_kind(&kind) {
        return Ok(false);
    }
    let dir = &location.hot;
    let events = read_events(dir)?;
    if !dir.join(filename).is_file()
        || pending_transition(dir, &events, filename)
        || is_consumed(&events, filename)
    {
        return Ok(false);
    }
    Ok(true)
}

/// The kinds a transition may produce. A transition retires one live
/// workflow artifact and opens its successor; a `decision` is how a
/// discussion *ends*, not what it becomes, and a `note`/`memory`/`review`
/// are records rather than work — so the matrix admits exactly the
/// actionable kinds plus the record kinds a proposal turns into.
fn transition_allowed_target(kind: JournalKind) -> bool {
    matches!(
        kind,
        JournalKind::Todo
            | JournalKind::Plan
            | JournalKind::Handoff
            | JournalKind::Later
            | JournalKind::FeatureRequest
            | JournalKind::Discussion
    )
}

fn artifact_supersedes(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let source = text.lines().next()?.strip_prefix("supersedes: ")?.trim();
    parse_artifact_name(source).map(|_| source.to_string())
}

fn find_transition_artifact(
    dir: &Path,
    topic: &str,
    target_kind: &str,
    source: &str,
) -> Result<Option<String>> {
    let mut found = None;
    for name in sorted_artifact_names(dir)? {
        let Some((_, artifact_topic, artifact_kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if artifact_topic != topic
            || artifact_kind != target_kind
            || artifact_supersedes(&dir.join(&name)).as_deref() != Some(source)
        {
            continue;
        }
        if found.is_some() {
            bail!(
                "multiple {} successors supersede {}; repair the journal before retrying",
                target_kind,
                source
            );
        }
        found = Some(name);
    }
    Ok(found)
}

fn write_successor(path: &Path, contents: &str) -> Result<()> {
    publish_exclusive_body(path, contents.as_bytes())?;
    verify_successor(path, contents)
}

fn transition_body_path(dir: &Path, successor: &str) -> PathBuf {
    dir.join(".transitions").join(successor)
}

fn verify_successor(path: &Path, contents: &str) -> Result<()> {
    if !std::fs::read(path)?.starts_with(contents.as_bytes()) {
        bail!("transition successor {} does not match its complete prepared body; preserve it and supply the original body and title when retrying a legacy transition", path.display());
    }
    File::open(path)?.sync_all()?;
    File::open(path.parent().context("successor has no parent")?)?.sync_all()?;
    Ok(())
}

fn cleanup_transition_body(dir: &Path, successor: &str) -> Result<()> {
    let path = transition_body_path(dir, successor);
    if path.try_exists()? {
        std::fs::remove_file(&path)?;
        File::open(path.parent().context("prepared successor has no parent")?)?.sync_all()?;
    }
    Ok(())
}

fn append_transition_retirement(
    ctx: &Ctx,
    dir: &Path,
    topic: &str,
    source: &str,
    successor: &str,
) -> Result<()> {
    let mut consumed = JournalEvent::base(ctx, Utc::now(), topic, "consumed");
    consumed.file = Some(source.to_string());
    consumed.outcome = Some(ConsumeOutcome::Superseded.as_str().to_string());
    consumed.note = Some(format!("transitioned to {successor}"));
    append_event(ctx, dir, &consumed)
}

/// Stage a complete body, record the relation, publish the successor, and retire
/// the source. A pending relation retains its prepared bytes for a retry;
/// publication verifies the whole body before the source can leave its queue.
#[allow(clippy::too_many_arguments)]
fn transition(
    ctx: &Ctx,
    filename: &str,
    to: JournalKind,
    body_file: Option<&str>,
    title: Option<&str>,
    reason: Option<&str>,
    dry_run: bool,
    acknowledge_claim: &[String],
    planned_by: &[String],
    no_planner: bool,
) -> Result<i32> {
    if (!planned_by.is_empty() || no_planner) && to != JournalKind::Plan {
        bail!("--planned-by and --no-planner require a plan target");
    }
    if !transition_allowed_target(to) {
        bail!(
            "--to {} is not a transition target; a decision is how a discussion ends, \
             not what it becomes, and note/memory/review are records rather than work",
            to.as_str()
        );
    }
    refuse_foreign_write(filename)?;
    if filename.contains(['/', '\\']) {
        bail!("transition takes an artifact filename inside the journal dir, not a path");
    }
    let Some((_, topic, from_kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if !is_actionable_kind(&from_kind) {
        bail!(
            "{filename} is a {from_kind} artifact, not an actionable item ({})",
            PRIMARY_ACTIONABLE_KINDS
                .iter()
                .copied()
                .chain(std::iter::once(LATER_KIND))
                .chain(std::iter::once(FEATURE_REQUEST_KIND))
                .chain(std::iter::once(FEEDBACK_KIND))
                .collect::<Vec<_>>()
                .join("|")
        );
    }
    if from_kind == to.as_str() {
        bail!("{} is already a {} artifact", filename, from_kind);
    }
    let supplied_body = body_file.map(read_body_verbatim).transpose()?;
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = if dry_run {
        None
    } else {
        Some(lock_journal_transition(&dir)?)
    };
    let source_path = dir.join(filename);
    if !source_path.is_file() {
        return Err(missing_write_target(&dir, filename));
    }
    let events = read_events(&dir)?;
    refuse_pending_successor(&dir, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    // An unanswered question is not settled by a kind change. It remains
    // attached to the consumed source, where the answer operation can still
    // append its settlement and keep the original provenance visible.
    let open = unanswered_questions(&events, filename);
    if !open.is_empty() && !dry_run {
        eprintln!(
            "warning: {filename} holds {} unanswered question{} ({}) that the successor \
             does not settle; it remains answerable on the consumed source",
            open.len(),
            if open.len() == 1 { "" } else { "s" },
            open.join(", ")
        );
    }

    // The successor's body: the caller's body when given, otherwise the
    // source's own body under a heading that names what changed. A same-second
    // sibling of the same topic and kind derives the same name, so the name is
    // allocated against both stores before anything refers to it.
    let now = Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let derived_name = format!("{stamp}-{topic}-{}.md", to.as_str());
    let successor_name = allocate_artifact_name(&dir, &derived_name)?;
    let successor_path = dir.join(&successor_name);
    let source_bytes = std::fs::read(&source_path)
        .with_context(|| format!("cannot read {}", source_path.display()))?;
    let inherited = String::from_utf8_lossy(&source_bytes).into_owned();
    let body = match supplied_body {
        Some(body) => body,
        None => {
            let heading = format!(
                "\nTransitioned from `{filename}`: kind {} → {}.",
                from_kind,
                to.as_str()
            );
            format!("{inherited}{heading}\n")
        }
    };
    let mut contents = headed(&topic, title, None, &body)?;
    let planners = if to == JournalKind::Plan {
        let metadata = planner_metadata(
            &body,
            if body_file.is_some() { &[] } else { &events },
            filename,
        );
        if !no_planner && metadata.status == "malformed" {
            bail!("malformed planner metadata; correct it with `arc journal correct {filename} --target artifact --field planners`, or pass --no-planner");
        }
        let mut planners = if no_planner {
            Vec::new()
        } else {
            metadata.planners
        };
        for raw in planned_by {
            planners.push(planner_from_value(
                &serde_json::from_str(raw)
                    .with_context(|| format!("invalid --planned-by JSON: {raw}"))?,
            )?);
        }
        planners.sort_by(|a, b| a.key().cmp(&b.key()));
        planners.dedup();
        ensure_fresh_planners(
            &planners,
            ctx.session.as_deref(),
            &format!(
                "omit the field, correct an inherited planner with `arc journal correct \
                 {filename} --target artifact --field planners`, or pass --no-planner"
            ),
        )?;
        if no_planner || !planned_by.is_empty() || !planners.is_empty() {
            contents = apply_planner_headers(&contents, &planners);
        }
        Some(planners)
    } else {
        None
    };
    let supersession = format!("supersedes: {filename}\n\n",);
    if dry_run {
        println!("successor: {}", successor_path.display());
        println!("first lines:");
        for line in format!(
            "{supersession}{}",
            contents.lines().next().unwrap_or_default()
        )
        .lines()
        {
            println!("  {line}");
        }
        println!(
            "effects: write {} · transition event {} → {} · consume {} [superseded]",
            successor_path.display(),
            from_kind,
            to.as_str(),
            filename
        );
        return Ok(0);
    }
    let events = read_events(&dir)?;
    ensure_storage_settled(&dir, &events, filename)?;
    refuse_pending_successor(&dir, &events, filename)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    ensure_claims_acknowledged(&events, filename, acknowledge_claim, "transition")?;

    if let Some(existing) = events
        .iter()
        .rev()
        .find(|event| event.event == "transition" && event.supersedes.as_deref() == Some(filename))
    {
        let successor = existing
            .file
            .as_deref()
            .context("transition event has no successor filename")?;
        let Some((_, existing_topic, existing_kind)) = parse_artifact_name(successor) else {
            bail!("transition event names malformed successor {successor}");
        };
        if existing_topic != topic || existing_kind != to.as_str() {
            bail!(
                "{filename} already has a transition to {successor}; retry that transition instead"
            );
        }
        // The successor may have been consumed and archived between the
        // interrupted transition and this retry. Resolving it across both
        // stores is what stops the retry recreating a hot duplicate that
        // shadows the real one.
        let prepared = match std::fs::read_to_string(transition_body_path(&dir, successor)) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                format!("{supersession}{contents}")
            }
            Err(error) => return Err(error.into()),
        };
        if prepared.lines().next() != Some(&format!("supersedes: {filename}")) {
            bail!("prepared successor does not match its source; recovery refuses");
        }
        match artifact_body_path(&dir, successor) {
            Some(path) if artifact_supersedes(&path).as_deref() != Some(filename) => bail!(
                "transition successor {} exists without the supersedes link to {}",
                path.display(),
                filename
            ),
            Some(path) => verify_successor(&path, &prepared)?,
            None => write_successor(&dir.join(successor), &prepared)?,
        }
        append_transition_retirement(ctx, &dir, &topic, filename, successor)?;
        cleanup_transition_body(&dir, successor)?;
        println!(
            "completed transition: {filename} → {successor} ({} superseded)",
            from_kind
        );
        return Ok(0);
    }

    let successor_name = match find_transition_artifact(&dir, &topic, to.as_str(), filename)? {
        Some(found) => found,
        // Allocated again under the transition lock, so a name taken between
        // the first derivation and the lock cannot be written over.
        None => allocate_artifact_name(&dir, &derived_name)?,
    };
    let successor_path = dir.join(&successor_name);
    let prepared = format!("{supersession}{contents}");
    if successor_path.try_exists()? {
        verify_successor(&successor_path, &prepared)?;
    }
    let prepared_path = transition_body_path(&dir, &successor_name);
    std::fs::create_dir_all(
        prepared_path
            .parent()
            .context("prepared successor has no parent")?,
    )?;
    File::open(&dir)?.sync_all()?;
    publish_exclusive_body(&prepared_path, prepared.as_bytes())?;

    // The relation is the durable intent. If the next write is interrupted,
    // the journal doctor can name it and a retry can finish it without
    // inventing another successor.
    let mut event = JournalEvent::base(ctx, now, &topic, "transition");
    event.planners = planners;
    event.file = Some(successor_name.clone());
    event.supersedes = Some(filename.to_string());
    event.note = reason.map(str::to_string);
    append_event(ctx, &dir, &event)?;
    if !successor_path.exists() {
        write_successor(&successor_path, &prepared)?;
    }
    append_transition_retirement(ctx, &dir, &topic, filename, &successor_name)?;
    cleanup_transition_body(&dir, &successor_name)?;
    println!(
        "transitioned: {filename} → {successor_name} ({} superseded)",
        from_kind
    );
    Ok(0)
}

/// Append a journal `consumed` event marking an artifact superseded by the
/// change opened from it, in the journal that holds the artifact. The artifact
/// file itself is never edited. For an artifact another project's journal
/// holds, `promotion` names the change, and the event carries it.
pub fn consume_superseded_by_change(
    ctx: &Ctx,
    reference: &str,
    change_id: &str,
    promotion: Option<&ForeignPromotion>,
    _transition: &JournalTransitionLock,
) -> Result<()> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, topic, _)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name");
    };
    let dir = &location.hot;
    let events = read_events(dir)?;
    if is_consumed(&events, filename) {
        bail!("{filename} is already consumed (see the journal)");
    }
    let now = Utc::now();
    // Opening a change is the invoker saying where their own work on the
    // artifact went, so their claim closes with the outcome that names it.
    // Anybody else's claim is ended by the change opening and carries no
    // outcome: nothing here knows how their work stopped, and guessing would
    // credit them with a decision they never made.
    let owner = caller_claim_identity(ctx);
    if let Some(mine) = open_artifact_claims(&events, filename)
        .into_iter()
        .rev()
        .find(|claim| Some(&claim.state.owner) == owner.as_ref())
    {
        let mut event = JournalEvent::base(ctx, now, &topic, "claim-released");
        event.file = Some(filename.to_string());
        event.claim_id = Some(mine.state.claim_id.clone());
        event.outcome = Some("promoted".to_string());
        event.note = Some(format!("change {change_id}"));
        append_located_event(ctx, &location, &event)?;
    }
    let mut event = JournalEvent::base(ctx, now, &topic, "consumed");
    event.file = Some(filename.to_string());
    event.outcome = Some("superseded".to_string());
    if location.foreign {
        if let Some(promotion) = promotion {
            event.note = Some(format!(
                "change {change_id} in repository {}",
                promotion.repository_id
            ));
            event.promotion = Some(promotion.clone());
        } else {
            event.note = Some(format!("change {change_id}"));
        }
    } else {
        event.note = Some(format!("change {change_id}"));
        if let Some(promotion) = promotion {
            // Strip local filesystem anchor from same-project consumption
            // events so exported journal bundles never leak local paths.
            let mut local_promotion = promotion.clone();
            local_promotion.anchor = None;
            event.promotion = Some(local_promotion);
        }
    }
    append_located_event(ctx, &location, &event)
}

/// Record in the journal that holds an artifact that a change in another
/// project took it up. The owning journal's ledger has no record of that
/// change, so this event is how its inventory, open queue, and workspace
/// report learn of the promotion. The event names the invoking identity like
/// any other; the promoting project is named by `promotion`, and the owning
/// journal's binding is left as it is.
pub(crate) fn record_foreign_promotion(
    ctx: &Ctx,
    reference: &str,
    promotion: &ForeignPromotion,
) -> Result<()> {
    let location = locate_artifact(ctx, reference)?;
    if !location.foreign {
        return Ok(());
    }
    let Some((_, topic, _)) = parse_artifact_name(&location.file) else {
        bail!("{:?} is not a journal artifact name", location.file);
    };
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "promoted");
    event.file = Some(location.file.clone());
    event.promotion = Some(promotion.clone());
    append_located_event(ctx, &location, &event)
}

/// The promoting side of a cross-project promotion: this project's ledger
/// and checkout, naming `change_id`.
pub(crate) fn promotion_from(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    basis: &str,
) -> ForeignPromotion {
    let anchor = resolve(&ctx.cwd)
        .ok()
        .and_then(|resolution| resolution.anchor)
        .or_else(|| {
            std::fs::canonicalize(&ctx.cwd)
                .ok()
                .and_then(|cwd| repo_root(&cwd).ok())
        });
    ForeignPromotion {
        repository_id: store.repository_id.clone(),
        change_id: change_id.to_string(),
        anchor: anchor.map(|path| path.display().to_string()),
        basis: basis.to_string(),
        slice: None,
        brief_event_id: None,
    }
}

/// Append to the journal a location names. The caller's own journal records
/// its project binding on first write; another project's journal is never
/// bound to the caller.
fn append_located_event(
    ctx: &Ctx,
    location: &ArtifactLocation,
    event: &JournalEvent,
) -> Result<()> {
    if location.foreign {
        write_event(&location.hot, event)
    } else {
        append_event(ctx, &location.hot, event)
    }
}

/// Best-effort lifecycle narration into the advisory journal. Does nothing
/// unless `[journal] auto_log` is set. A write failure, or a configuration
/// that cannot be loaded, is a warning, never a propagated error: the
/// authoritative ledger transition already succeeded.
pub fn auto_log(ctx: &Ctx, topic: &str, message: &str) {
    if !valid_topic(topic) {
        return;
    }
    match auto_log_enabled(config::load().map(|cfg| cfg.journal_auto_log)) {
        Ok(true) => {}
        Ok(false) => return,
        Err(warning) => {
            eprintln!("{warning}");
            return;
        }
    }
    if let Err(error) = try_auto_log(ctx, topic, message) {
        eprintln!("warning: journal auto-log failed: {error:#}");
    }
}

/// Whether `[journal] auto_log` is on, or the warning that says why it is
/// off when the configuration that holds it could not be loaded.
fn auto_log_enabled(setting: Result<bool>) -> std::result::Result<bool, String> {
    setting.map_err(|error| {
        format!("warning: journal auto-log is off: cannot load the arc configuration: {error:#}")
    })
}

fn try_auto_log(ctx: &Ctx, topic: &str, message: &str) -> Result<()> {
    let dir = resolve_dir(&ctx.cwd)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create journal dir {}", dir.display()))?;
    append_journal(&dir, ctx, Utc::now(), topic, message, None)
}

/// `[change <id>: <stage|state>]` for an item covered by an open change,
/// matched by topic-slug equality or an explicit `journal_ref`.
fn change_annotation(changes: &[ChangeState], topic: &str, filename: &str) -> Option<ChangeRef> {
    let change = changes
        .iter()
        .find(|state| state.slug == topic || state.journal_ref.as_deref() == Some(filename))?;
    let status = stage_label(change);
    Some(ChangeRef {
        id: change.change_id.clone(),
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claim: the heading an authored body opens with is its first
    /// non-blank line, whatever whitespace-only lines precede it, and it
    /// goes above the scaffold template with nothing derived. Rejects a
    /// blank line taken for the heading, which buries the authored one
    /// under the template.
    #[test]
    fn a_heading_after_blank_lines_stays_on_top_of_the_template() {
        let template = "> Conventions.\n\n{{body}}\n\n## Positions\n";
        let body = scaffolded(template, " \n\t\n# Authored\n\nBody\n");
        assert_eq!(
            body,
            "# Authored\n\n> Conventions.\n\nBody\n\n## Positions\n"
        );
        assert!(opens_with_heading(&body));
        assert_eq!(
            scaffolded(template, "Prose first.\n"),
            "> Conventions.\n\nProse first.\n\n## Positions\n"
        );
    }

    /// An intake name is a short lowercase slug. Rejects a looser check that
    /// would admit names `--source intake=` cannot round-trip or that a
    /// person would not recognize as the same intake.
    #[test]
    fn intake_names_are_short_lowercase_slugs() {
        for name in ["tray", "t", "a-1", &"a".repeat(32)] {
            assert!(valid_intake_name(name), "{name}");
        }
        for name in [
            "",
            "Tray",
            "1tray",
            "-tray",
            "tr ay",
            "tr_ay",
            &"a".repeat(33),
        ] {
            assert!(!valid_intake_name(name), "{name}");
        }
    }

    fn assert_producer_annotation(kind: &str) {
        for model in [
            None,
            Some("unknown"),
            Some(""),
            Some("m#none"),
            Some("fixture-recording#high"),
            Some("m#high"),
        ] {
            let mut value = serde_json::json!({
                "schema": JOURNAL_SCHEMA, "ts": "2026-10-01T12:00:00Z",
                "event": kind, "topic": "fixture", "file": "20261001T120000Z-fixture-discussion.md",
                "harness": "codex", "session": "fixture-recording",
                "actor": "writer", "question_id": "q-fixture", "option": "option"
            });
            if let Some(model) = model {
                value["model"] = model.into();
            }
            let event: JournalEvent = serde_json::from_value(value).unwrap();
            let result = if kind == "suggestion" {
                serde_json::to_value(
                    &suggestions_from(
                        &[event],
                        "20261001T120000Z-fixture-discussion.md",
                        "q-fixture",
                    )[0],
                )
                .unwrap()
            } else {
                serde_json::to_value(
                    verification_stamp(
                        &[event],
                        "20261001T120000Z-fixture-discussion.md",
                        None,
                        None,
                    )
                    .unwrap(),
                )
                .unwrap()
            };
            assert_eq!(
                result.get("model_recorded"),
                (model != Some("m#high")).then_some(&serde_json::Value::Bool(false)),
                "{kind}: {result}"
            );
            assert_eq!(result["model"].as_str(), model, "{kind}: {result}");
        }
    }

    #[test]
    fn suggestion_json_annotates_missing_models() {
        assert_producer_annotation("suggestion");
    }

    #[test]
    fn stamp_json_annotates_missing_models() {
        assert_producer_annotation("verified");
    }

    #[test]
    fn filed_producer_json_marks_missing_models() {
        for model in [
            Some("unknown"),
            Some("fixture-recording#high"),
            None,
            Some("m#high"),
        ] {
            let row = FiledSession {
                harness: Some("codex".into()),
                session: Some("fixture-recording".into()),
                model: model.map(str::to_string),
                items: vec![],
            };
            let value = serde_json::to_value(row).unwrap();
            assert_eq!(value["model"].as_str(), model);
            assert_eq!(
                value.get("model_recorded"),
                (model != Some("m#high")).then_some(&serde_json::Value::Bool(false))
            );
        }
    }

    #[test]
    fn artifact_producer_json_marks_missing_models() {
        for model in [
            Some("unknown"),
            Some("fixture-recording#high"),
            None,
            Some("m#high"),
        ] {
            let identity = RecordedIdentity {
                actor: Some("writer".into()),
                harness: Some("codex".into()),
                session: Some("fixture-recording".into()),
                model: model.map(str::to_string),
            };
            let value = serde_json::to_value(identity).unwrap();
            assert_eq!(value["model"].as_str(), model);
            assert_eq!(
                value.get("model_recorded"),
                (model != Some("m#high")).then_some(&serde_json::Value::Bool(false))
            );
        }
    }

    #[test]
    fn a_refusal_names_why_other_journals_were_not_searched() {
        let failure = || anyhow::anyhow!("malformed config.toml").context("cannot read the file");
        let message = write_target_refusal(
            Path::new("/journal"),
            "20260101T000000Z-a-todo.md",
            Err(failure()),
        )
        .to_string();
        assert_eq!(
            message,
            "no such artifact 20260101T000000Z-a-todo.md in /journal; other projects' journals were not searched: cannot read the file: malformed config.toml"
        );
        let file = "20260101T000000Z-a-todo.md";
        let message = artifact_refusal(file, "/journal", Err(failure())).to_string();
        assert!(
            message.ends_with("; other projects' journals were not searched: cannot read the file: malformed config.toml"),
            "{message}"
        );
        // A clean search that finds no holder keeps the qualified-form hint.
        let message = artifact_refusal(file, "/journal", Ok(Vec::new())).to_string();
        assert!(message.contains("is named <journal-dir>::"), "{message}");
    }

    #[test]
    fn auto_log_names_why_it_is_off_when_the_configuration_cannot_be_loaded() {
        assert_eq!(auto_log_enabled(Ok(true)), Ok(true));
        assert_eq!(auto_log_enabled(Ok(false)), Ok(false));
        let failure = anyhow::anyhow!("malformed config.toml").context("cannot read the file");
        assert_eq!(
            auto_log_enabled(Err(failure)),
            Err("warning: journal auto-log is off: cannot load the arc configuration: cannot read the file: malformed config.toml".to_string())
        );
    }

    #[test]
    fn matching_body_retry_confirms_file_and_directory_durability() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(".transitions");
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("successor.md");
        let body = b"# Prepared successor\nComplete custom body.\n";
        BODY_SYNC_FAILURE.with(|failure| *failure.borrow_mut() = Some(directory.clone()));
        let first = publish_exclusive_body(&path, body);
        assert!(first.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), body);
        for boundary in [&directory, &path] {
            BODY_SYNC_FAILURE.with(|failure| *failure.borrow_mut() = Some(boundary.clone()));
            let retry = publish_exclusive_body(&path, body);
            BODY_SYNC_FAILURE.with(|failure| *failure.borrow_mut() = None);
            assert!(
                retry.is_err(),
                "matching preparation skipped {} sync",
                boundary.display()
            );
        }
        BODY_SYNCS.with(|paths| paths.borrow_mut().clear());
        publish_exclusive_body(&path, body).unwrap();
        BODY_SYNCS.with(|paths| assert_eq!(*paths.borrow(), [path.clone(), directory.clone()]));
        let before = std::fs::read(&path).unwrap();
        assert!(publish_exclusive_body(&path, b"different").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn transition_prefix_is_not_publication_evidence() {
        let root = tempfile::tempdir().unwrap();
        let source = "20261004T120000Z-prefix-todo.md";
        let successor = "20261004T120001Z-prefix-handoff.md";
        let event: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
            "harness": "test", "session": "writer", "topic": "prefix",
            "event": "transition", "file": successor, "supersedes": source
        }))
        .unwrap();
        std::fs::write(root.path().join(source), "# Work\n").unwrap();
        std::fs::write(
            root.path().join(successor),
            format!("supersedes: {source}\n\n# Short "),
        )
        .unwrap();
        std::fs::write(
            root.path().join("events.jsonl"),
            format!("{}\n", serde_json::to_string(&event).unwrap()),
        )
        .unwrap();
        assert!(!event.creates_artifact(root.path(), std::slice::from_ref(&event)));
    }

    #[test]
    fn promotion_cleanup_interruptions_keep_recovery_discoverable() {
        for boundary in [
            "source-unlink",
            "source-sync",
            "global-unlink",
            "global-sync",
        ] {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("project");
            let global = root.path().join("global");
            let filename = "20261004T120000Z-cleanup-memory.md";
            let successor = "20261004T120001Z-cleanup-memory.md";
            let promoted: JournalEvent = serde_json::from_value(serde_json::json!({
                "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
                "harness": "test", "session": "writer", "topic": "cleanup",
                "event": "note", "file": successor
            }))
            .unwrap();
            let consumed: JournalEvent = serde_json::from_value(serde_json::json!({
                "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
                "harness": "test", "session": "writer", "topic": "cleanup",
                "event": "consumed", "file": filename, "outcome": "superseded"
            }))
            .unwrap();
            let commit = PromotionCommit {
                project: project.clone(),
                filename: filename.to_string(),
                prepared: MemoryPromotion {
                    global: global.clone(),
                    body: "# Rule\n".to_string(),
                    promoted,
                    consumed,
                },
                events: String::new(),
                events_basis: String::new(),
            };
            let intent = promotion_intent(&project, filename);
            let pending = exchange_pending_path(&global);
            publish_exchange_file(&intent, b"intent").unwrap();
            publish_exchange_file(&pending, b"pending").unwrap();
            let failure = cleanup_exchange_transaction(&pending, Some(&commit), |step| {
                if step == boundary {
                    bail!("injected cleanup interruption at {step}");
                }
                Ok(())
            });
            assert!(failure.is_err(), "{boundary}");
            assert!(
                !intent.exists(),
                "{boundary}: source cleanup must precede global release"
            );
            assert_eq!(
                pending.exists(),
                matches!(boundary, "source-unlink" | "source-sync"),
                "{boundary}"
            );
            cleanup_exchange_transaction(&pending, Some(&commit), |_| Ok(())).unwrap();
            assert!(!intent.exists() && !pending.exists(), "{boundary}");
        }
    }

    #[test]
    fn prepared_successor_verification_covers_the_whole_body() {
        let root = tempfile::tempdir().unwrap();
        let source = "20261004T120000Z-verified-todo.md";
        let successor = "20261004T120001Z-verified-handoff.md";
        let event: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema": JOURNAL_SCHEMA, "ts": "2026-10-04T12:00:01Z",
            "harness": "test", "session": "writer", "topic": "verified",
            "event": "transition", "file": successor, "supersedes": source
        }))
        .unwrap();
        let body = format!("supersedes: {source}\n\n# Handoff\nThe entire body.\n");
        let prepared = transition_body_path(root.path(), successor);
        publish_exclusive_body(&prepared, body.as_bytes()).unwrap();
        let path = root.path().join(successor);
        for length in [0, body.find("# Handoff").unwrap(), body.len() - 1] {
            std::fs::write(&path, &body[..length]).unwrap();
            assert!(!event.creates_artifact(root.path(), std::slice::from_ref(&event)));
            assert!(verify_successor(&path, &body).is_err());
        }
        std::fs::remove_file(&path).unwrap();
        write_successor(&path, &body).unwrap();
        assert!(event.creates_artifact(root.path(), std::slice::from_ref(&event)));
        std::fs::write(
            &path,
            format!("{body}\n### Position\nAdditional evidence.\n"),
        )
        .unwrap();
        verify_successor(&path, &body).unwrap();
        assert!(event.creates_artifact(root.path(), std::slice::from_ref(&event)));
    }

    #[test]
    fn topic_validation() {
        assert!(valid_topic("delegation-blocker-ux"));
        assert!(valid_topic("m5"));
        assert!(valid_topic("plan-01"));
        assert!(!valid_topic(""));
        assert!(!valid_topic("-lead"));
        assert!(!valid_topic("lead-"));
        assert!(!valid_topic("a--b"));
        assert!(!valid_topic("Has-Caps"));
        assert!(!valid_topic("has space"));
        assert!(!valid_topic("has/slash"));
    }

    #[test]
    fn artifact_name_parsing() {
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-note.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic".to_string(),
                "note".to_string()
            ))
        );
        // Legacy stamp without the trailing Z still parses.
        assert_eq!(
            parse_artifact_name("20260717T062830-topic-plan.md"),
            Some((
                "20260717T062830".to_string(),
                "topic".to_string(),
                "plan".to_string()
            ))
        );
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-feature-request.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic".to_string(),
                "feature-request".to_string()
            ))
        );
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-with-hyphens-feature-request.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic-with-hyphens".to_string(),
                "feature-request".to_string()
            ))
        );
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-unknown-kind.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic-unknown".to_string(),
                "kind".to_string()
            ))
        );
        // A numeric suffix disambiguates a name; it is no part of the kind.
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-note-2.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic".to_string(),
                "note".to_string()
            ))
        );
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-feature-request-11.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic".to_string(),
                "feature-request".to_string()
            ))
        );
        // Only over a recognized kind: a kind arc does not know reads as written.
        assert_eq!(
            parse_artifact_name("20260717T062830Z-topic-unknown-3.md"),
            Some((
                "20260717T062830Z".to_string(),
                "topic-unknown".to_string(),
                "3".to_string()
            ))
        );
        assert_eq!(parse_artifact_name("journal.md"), None);
        assert_eq!(parse_artifact_name("no-suffix"), None);
    }

    #[test]
    fn lane_marker_parsing_accepts_contract_shapes_and_rejects_malformed_markers() {
        assert_eq!(
            parse_lane_marker("lane opened [30m] scope=alpha,beta: working"),
            Some(LaneMarker::Opened {
                ttl: 1800,
                scope: vec!["alpha".to_string(), "beta".to_string()],
                status: Some("working".to_string()),
            })
        );
        assert_eq!(
            parse_lane_marker("lane opened"),
            Some(LaneMarker::Opened {
                ttl: DEFAULT_LANE_TTL,
                scope: vec![],
                status: None,
            })
        );
        assert_eq!(
            parse_lane_marker("lane renewed [1h]: still working"),
            Some(LaneMarker::Renewed {
                ttl: Some(3600),
                status: Some("still working".to_string()),
            })
        );
        assert_eq!(
            parse_lane_marker("lane renewed"),
            Some(LaneMarker::Renewed {
                ttl: None,
                status: None,
            })
        );
        assert_eq!(
            parse_lane_marker("lane closed [handoff]: passed on"),
            Some(LaneMarker::Closed {
                outcome: "handoff".to_string(),
                note: Some("passed on".to_string()),
            })
        );
        assert_eq!(
            parse_lane_marker("lane closed [done]"),
            Some(LaneMarker::Closed {
                outcome: "done".to_string(),
                note: None,
            })
        );
        assert_eq!(parse_lane_marker("quoted lane opened [2h]"), None);
        assert_eq!(parse_lane_marker("lane opened [0s]"), None);
        assert_eq!(parse_lane_marker("lane opened [2d]"), None);
        assert_eq!(parse_lane_marker("lane opened scope=Bad_Topic"), None);
    }
}

/// The journal half of `arc catchup`: live lanes, shared memories, and the
/// actionable queue (full in JSON and `--all`, compact preview in default text).
/// Rendered beside ledger state so one command answers "what is waiting on this
/// project" from both stores at once.
#[derive(Serialize)]
pub(crate) struct Orientation {
    /// Standing references, listed first: what this project keeps coming
    /// back to, kept out of the queue below.
    pins: Vec<pins::PinRow>,
    lanes: Vec<LaneEntry>,
    /// Open workbenches: working material in progress, beside the lanes.
    workbenches: Vec<workbench::WorkbenchRow>,
    memories: Vec<ArtifactEntry>,
    global_memories: Vec<ArtifactEntry>,
    global_memory_error: Option<String>,
    project_journal_error: Option<String>,
    /// Questions no agent may settle. Reported first, because a session that
    /// picks up work while one waits can do everything except the thing that
    /// is actually blocked.
    open_questions: Vec<OpenQuestion>,
    #[serde(flatten)]
    queue: OpenItems,
}

pub(crate) fn orientation(ctx: &Ctx) -> Result<Orientation> {
    let now = Utc::now();
    let (global_memories, global_memory_error) = match global_memories() {
        Ok(memories) => (memories, None),
        Err(error) => {
            let source = config::global_journal_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|_| "global journal".to_string());
            (Vec::new(), Some(format!("{source}: {error:#}")))
        }
    };
    let project = (|| -> Result<_> {
        let dir = resolve_dir(&ctx.cwd)?;
        ensure_exchange_settled(&dir)?;
        Ok((
            pins::pin_rows(&dir)?,
            lanes_from_journal(&read_events(&dir)?, now),
            live_memories(&dir)?,
            open_questions(&dir)?,
            collect_open(ctx, None, true)?,
        ))
    })();
    let (pins, lanes, workbenches, memories, open_questions, queue, project_journal_error) =
        match project {
            Ok((pins, lanes, memories, questions, mut queue)) => {
                let workbenches = std::mem::take(&mut queue.workbenches);
                (pins, lanes, workbenches, memories, questions, queue, None)
            }
            Err(error) => {
                let source = resolve_dir(&ctx.cwd)
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_else(|_| "project journal".to_string());
                let queue = OpenItems {
                    dir: source.clone(),
                    open: Vec::new(),
                    later: Vec::new(),
                    feature_requests: Vec::new(),
                    feedback: Vec::new(),
                    pending: Vec::new(),
                    questions: Vec::new(),
                    workbenches: Vec::new(),
                };
                (
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    queue,
                    Some(format!("{source}: {error:#}")),
                )
            }
        };
    Ok(Orientation {
        pins,
        lanes,
        workbenches,
        memories,
        global_memories,
        global_memory_error,
        project_journal_error,
        open_questions,
        queue,
    })
}

impl Orientation {
    pub(crate) fn render(&self, queue_preview_limit: Option<usize>) {
        if let Some(error) = &self.project_journal_error {
            println!(
                "journal: unavailable ({})",
                error.replace(['\n', '\r'], " ")
            );
        } else {
            self.render_project(queue_preview_limit);
            return;
        }
        self.render_global();
    }

    fn render_global(&self) {
        if let Some(error) = &self.global_memory_error {
            println!(
                "global memory: unavailable ({})",
                error.replace(['\n', '\r'], " ")
            );
        } else {
            render_global_memories(&self.global_memories);
        }
    }

    fn render_project(&self, queue_preview_limit: Option<usize>) {
        if !self.pins.is_empty() {
            pins::render_pins(&self.pins, Utc::now());
        }
        render_lanes(&self.lanes, Utc::now());
        workbench::render_catchup(&self.workbenches);
        if !self.open_questions.is_empty() {
            println!(
                "questions awaiting settlement ({}):",
                self.open_questions.len()
            );
            for question in &self.open_questions {
                let settle_by = match &question.settle_by {
                    None => "person",
                    Some(value) => value.as_str(),
                };
                if settle_by == "person" {
                    println!(
                        "  {}  {}  {}",
                        question.question,
                        question.topic,
                        question.heading.as_deref().unwrap_or("")
                    );
                } else {
                    println!(
                        "  {}  {}  {}  (settle by: {settle_by})",
                        question.question,
                        question.topic,
                        question.heading.as_deref().unwrap_or("")
                    );
                }
            }
            println!("  `arc journal questions` for the options, `journal answer` to settle one");
        }
        render_memories(&self.memories);
        self.render_global();
        match queue_preview_limit {
            Some(cap) => self.render_queue_preview(cap),
            None => self.render_queue_full(),
        }
    }

    fn render_queue_preview(&self, cap: usize) {
        let (open, later, feature_requests) = self.queue.tier_counts();
        let feedback = self.queue.feedback.len();
        let pending = self.queue.pending.len();
        println!("journal: {}", self.queue.dir());
        if open == 0 && later == 0 && feature_requests == 0 && feedback == 0 && pending == 0 {
            println!("  (none)");
            return;
        }
        let mut counts = format!("{open} open, {later} later, {feature_requests} feature-request");
        if feedback > 0 {
            counts.push_str(&format!(", {feedback} feedback"));
        }
        if pending > 0 {
            counts.push_str(&format!(", {pending} pending transition"));
        }
        println!("  {counts}");
        let preview = self.queue.primary_preview(cap);
        for (file, kind, heading) in &preview {
            println!("  {file}  {kind}  {heading}");
        }
        let omitted = open.saturating_sub(preview.len());
        if omitted > 0 {
            println!("  (+{omitted} more open)");
        }
        println!("  full queue: arc journal open");
    }

    fn render_queue_full(&self) {
        println!("journal: {}", self.queue.dir());
        println!("  {OPEN_TIER_LEGEND}");
        for (label, entries) in [
            ("open", &self.queue.open),
            ("later", &self.queue.later),
            ("feature-request", &self.queue.feature_requests),
            ("feedback", &self.queue.feedback),
            ("pending transition", &self.queue.pending),
        ] {
            println!("{label} ({}):", entries.len());
            if entries.is_empty() {
                println!("  (none)");
            }
            for entry in entries {
                render_open_entry(entry);
            }
        }
    }
}

#[cfg(test)]
mod question_text_tests {
    use super::question_text;
    use std::io::Write;

    fn fixture(body: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(body.as_bytes()).unwrap();
        file
    }

    /// The id must end at a boundary. Matching a prefix would answer a
    /// request for `q-a` with `q-a1`'s prose, and prompt somebody with a
    /// question they were not asked.
    #[test]
    fn a_longer_id_sharing_a_prefix_is_not_matched() {
        let file = fixture(concat!(
            "### Question q-a1 (opening, t) - x | y\n\nLonger.\n\n",
            "### Question q-a (opening, t) - x | y\n\nShorter.\n",
        ));
        assert_eq!(
            question_text(file.path(), "q-a", &[], "").as_deref(),
            Some("Shorter.")
        );
        assert_eq!(
            question_text(file.path(), "q-a1", &[], "").as_deref(),
            Some("Longer.")
        );
    }

    /// A fenced block quoting the conventions is prose, exactly as it is for
    /// position headings.
    #[test]
    fn a_fenced_example_is_not_read_as_the_question() {
        let file = fixture(concat!(
            "```\n### Question q-a (opening, t) - x | y\n\nAn example.\n```\n\n",
            "### Question q-a (opening, t) - x | y\n\nThe real one.\n",
        ));
        assert_eq!(
            question_text(file.path(), "q-a", &[], "").as_deref(),
            Some("The real one.")
        );
    }

    #[test]
    fn indented_fence_markers_do_not_hide_a_question() {
        for indent in ["    ", "\t", "   \t"] {
            let file = fixture(&format!(
                "{indent}```md\n\n### Question q-a (opening, t) - x | y\n\nThe real one.\n"
            ));
            assert_eq!(
                question_text(file.path(), "q-a", &[], "").as_deref(),
                Some("The real one.")
            );
        }
    }

    /// A block that was hand-edited away degrades to absent rather than to
    /// the next block's prose.
    #[test]
    fn a_missing_block_yields_nothing() {
        let file = fixture("# Title\n\nNo question blocks here.\n");
        assert_eq!(question_text(file.path(), "q-a", &[], ""), None);
    }
}

#[cfg(test)]
mod heading_id_tests {
    use super::entry_heading;

    #[test]
    fn heading_indentation_respects_markdown_columns() {
        for indent in ["", " ", "  ", "   "] {
            assert_eq!(
                position_heading_id(&format!("{indent}### Position pos-example")).as_deref(),
                Some("pos-example")
            );
        }
        for indent in ["    ", "\t", "   \t"] {
            assert_eq!(
                position_heading_id(&format!("{indent}### Position pos-example")),
                None
            );
        }
    }

    fn position_heading_id(line: &str) -> Option<String> {
        entry_heading(line).and_then(|(kind, id)| (kind == "position").then_some(id).flatten())
    }

    /// The id is the whole word or nothing. Reading up to the first character
    /// that cannot be in an id would turn a malformed heading into a valid one,
    /// and a heading that falsely matches a recorded position hides the very
    /// disagreement `unplaced` exists to report.
    #[test]
    fn a_heading_id_is_the_whole_word_or_nothing() {
        assert_eq!(
            position_heading_id("### Position pos-01abc (m via h, t)").as_deref(),
            Some("pos-01abc")
        );
        assert_eq!(
            position_heading_id("### Position pos-manual").as_deref(),
            Some("pos-manual")
        );
        // No suffix is not an id, however much it looks like a prefix.
        assert_eq!(position_heading_id("### Position pos-"), None);
        // Trailing punctuation belongs to the word, so the word is not an id.
        assert_eq!(position_heading_id("### Position pos-punct!"), None);
        assert_eq!(position_heading_id("### Position pos-a.b"), None);
        // A heading with no id at all: the ordinary hand-written case.
        assert_eq!(position_heading_id("### Position (m via h, t)"), None);
        assert_eq!(position_heading_id("## Position pos-01abc"), None);
    }
}

#[cfg(test)]
mod timestamp_tests {
    use super::{parse_artifact_timestamp, parse_since, TimestampStatus};

    /// The canonical and legacy forms of one instant filter identically:
    /// a stamp without the `Z` names the same UTC time as the same digits
    /// with it, so no reading of a filename can depend on which form a
    /// writer produced.
    #[test]
    fn legacy_and_canonical_forms_of_one_instant_agree() {
        let canonical = parse_artifact_timestamp("20260701T120000Z").unwrap();
        let legacy = parse_artifact_timestamp("20260701T120000").unwrap();
        assert_eq!(canonical, legacy);
        assert_eq!(
            TimestampStatus::classify("20260701T120000Z"),
            TimestampStatus::Canonical
        );
        assert_eq!(
            TimestampStatus::classify("20260701T120000"),
            TimestampStatus::Legacy
        );
    }

    /// A stamp in neither form is invalid, not zero, not "now", not a date
    /// guessed from the digits that do parse.
    #[test]
    fn a_neither_form_stamp_is_invalid() {
        assert_eq!(parse_artifact_timestamp("not-a-stamp"), None);
        assert_eq!(parse_artifact_timestamp("20260701T120000+05:00"), None);
        assert_eq!(
            TimestampStatus::classify("not-a-stamp"),
            TimestampStatus::Invalid
        );
    }

    /// The archive-age rule (accepts both forms) and the open-age rule must
    /// agree on legacy dates, which they do by sharing this one parser; the
    /// probe asserts the shared input convention itself.
    #[test]
    fn parse_since_takes_both_stamp_forms_and_rfc3339() {
        let from_stamp = parse_since("20260701T120000Z").unwrap();
        let from_legacy = parse_since("20260701T120000").unwrap();
        let from_rfc = parse_since("2026-07-01T12:00:00Z").unwrap();
        assert_eq!(from_stamp, from_rfc);
        assert_eq!(from_legacy, from_rfc);
    }
}

#[cfg(test)]
mod exchange_refusal_tests {
    use super::{exchange_refusal, ExchangeTransaction};
    use std::path::Path;

    fn pending(with_receipt: bool) -> ExchangeTransaction {
        let mut transaction = serde_json::json!({"bodies": [], "events": ""});
        if with_receipt {
            transaction["receipt"] = serde_json::json!({
                "schema": "arc-journal-import/1", "bundle_sha256": "a".repeat(64),
                "source_replica": {"name": "sender", "repository_id": "sender-id"},
                "imported_by": {"name": "receiver", "repository_id": "receiver-id"},
                "imported_at": "2026-01-01T00:00:00Z", "artifacts": []
            });
        }
        serde_json::from_value(transaction).unwrap()
    }

    /// An incomplete import is finished by the import that began it, run
    /// against the journal that holds it. Naming the project command for the
    /// global journal sends the caller to a journal that refuses the bundle.
    #[test]
    fn an_incomplete_import_is_finished_in_the_journal_holding_it() {
        let hot = Path::new("/journal");
        let global = exchange_refusal(hot, &pending(true), true);
        assert!(global.contains("`arc journal --global import <bundle>`"));
        let project = exchange_refusal(hot, &pending(true), false);
        assert!(project.contains("`arc journal import <bundle>`"));
        assert!(!project.contains("--global"));
    }

    /// A prepared append is finished by a write to the journal that holds it,
    /// and the global journal is reachable only through `--global`.
    #[test]
    fn a_prepared_append_is_finished_in_the_journal_holding_it() {
        let hot = Path::new("/journal");
        let global = exchange_refusal(hot, &pending(false), true);
        assert!(global.contains("`arc journal --global log recovery "));
        let project = exchange_refusal(hot, &pending(false), false);
        assert!(project.contains("ARC_JOURNAL_DIR="));
        assert!(project.contains(" arc journal log recovery "));
        assert!(!project.contains("--global"));
    }
}

#[cfg(test)]
mod append_order_tests {
    use super::{read_events, write_event, JournalEvent, JOURNAL_SCHEMA};
    use std::sync::mpsc;

    #[test]
    fn two_writers_replay_in_append_order_despite_reversed_observation_times() {
        let root = tempfile::tempdir().unwrap();
        let (appended, ready) = mpsc::channel();
        let event = |message: &str, ts: &str| -> JournalEvent {
            serde_json::from_value(serde_json::json!({
                "schema": JOURNAL_SCHEMA, "topic": "ordering", "event": "log",
                "ts": ts, "message": message
            }))
            .unwrap()
        };
        let delayed = event("prepared first, appended last", "2026-01-01T00:00:00Z");
        let first = event("appended first", "2026-01-01T00:00:01Z");
        std::thread::scope(|scope| {
            let dir = root.path();
            scope.spawn(move || {
                ready.recv().unwrap();
                write_event(dir, &delayed).unwrap();
            });
            scope.spawn(move || {
                write_event(dir, &first).unwrap();
                appended.send(()).unwrap();
            });
        });
        let raw = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        let appended: Vec<JournalEvent> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let replay = read_events(root.path()).unwrap();
        assert_eq!(
            serde_json::to_value(replay).unwrap(),
            serde_json::to_value(appended).unwrap()
        );
    }
}

#[cfg(test)]
mod ownership_regressions {
    use super::*;

    fn event(kind: &str) -> JournalEvent {
        serde_json::from_value(serde_json::json!({
            "schema": "journal-events/2", "ts": "2026-01-01T00:00:00Z",
            "topic": "work", "actor": "holder", "harness": "test",
            "session": "holder", "event": kind,
            "file": "20260101T000000Z-work-todo.md", "claim_id": "claim-a",
            "ttl_seconds": 60, "scope": [], "stage": "implementing",
            "outcome": if kind == "claim-released" { "paused" } else { "done" }, "checkpoint_id": "cp-a", "digest": format!("sha256:{}", "a".repeat(64))
        })).unwrap()
    }

    #[test]
    fn owned_claim_lifecycle_rejects_missing_and_foreign_identity() {
        for kind in [
            "claim-renewed",
            "claim-stage",
            "checkpoint",
            "claim-released",
        ] {
            for identity in [
                "actor",
                "harness",
                "session",
                "foreign-actor",
                "foreign-harness",
                "foreign-session",
            ] {
                let initial = event("claim-set");
                assert!(initial.known());
                let mut update = event(kind);
                assert!(update.known(), "{kind}");
                update.ts = "2026-01-01T00:00:30Z".into();
                match identity {
                    "actor" => update.actor = None,
                    "harness" => update.recorded_harness = None,
                    "session" => update.recorded_session = None,
                    "foreign-actor" => update.actor = Some("other".into()),
                    "foreign-harness" => update.recorded_harness = Some("other".into()),
                    _ => update.recorded_session = Some("other".into()),
                }
                assert_eq!(
                    update.known(),
                    identity.starts_with("foreign"),
                    "{kind}: {identity}"
                );
                let claims = artifact_claims(&[initial, update], "20260101T000000Z-work-todo.md");
                assert!(claims[0].is_open(), "{kind}: {identity}");
                assert!(claims[0].state.progress.is_none(), "{kind}: {identity}");
                assert!(claims[0].checkpoints.is_empty(), "{kind}: {identity}");
                assert_eq!(
                    claims[0].state.last_activity_at.to_rfc3339(),
                    "2026-01-01T00:00:00+00:00",
                    "{kind}: {identity}"
                );
            }
        }
    }

    /// Activity is the latest observed, so an older record reaching the log
    /// late leaves a claim as recently active as it was.
    #[test]
    fn a_late_older_record_never_lowers_claim_or_discussion_activity() {
        let file = "20260101T000000Z-work-todo.md";
        for kind in ["claim-renewed", "claim-stage", "checkpoint"] {
            let initial = event("claim-set");
            let mut fresh = event(kind);
            fresh.ts = "2026-01-01T00:00:50Z".into();
            let mut late = event(kind);
            late.ts = "2026-01-01T00:00:20Z".into();
            let claims = artifact_claims(&[initial, fresh, late], file);
            assert_eq!(
                claims[0].state.last_activity_at.to_rfc3339(),
                "2026-01-01T00:00:50+00:00",
                "{kind}"
            );
        }
        let position = |ts: &str| {
            let mut position = event("position");
            position.ts = ts.into();
            position.file = Some("20260101T000000Z-debate-discussion.md".into());
            position
        };
        let events = [
            position("2026-01-01T00:10:00Z"),
            position("2026-01-01T00:02:00Z"),
        ];
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:12:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            discussion_age_seconds(
                now,
                "20260101T000000Z",
                "20260101T000000Z-debate-discussion.md",
                &events
            ),
            Some(120)
        );
    }

    #[test]
    fn owned_lane_lifecycle_rejects_missing_and_foreign_identity() {
        for kind in ["lane-renewed", "lane-closed"] {
            for identity in ["harness", "session", "foreign-harness", "foreign-session"] {
                let initial = event("lane-opened");
                assert!(initial.known());
                let mut update = event(kind);
                assert!(update.known(), "{kind}");
                update.ttl_seconds = Some(900);
                match identity {
                    "harness" => update.recorded_harness = None,
                    "session" => update.recorded_session = None,
                    "foreign-harness" => update.recorded_harness = Some("other".into()),
                    _ => update.recorded_session = Some("other".into()),
                }
                assert_eq!(
                    update.known(),
                    identity.starts_with("foreign"),
                    "{kind}: {identity}"
                );
                let lanes = lanes_from_journal(&[initial, update], Utc::now());
                assert_eq!(lanes.len(), 1, "{kind}: {identity}");
                assert_eq!(lanes[0].ttl_seconds, 60, "{kind}: {identity}");
            }
        }
    }

    #[test]
    fn foreign_lane_expiry_requires_elapsed_lease() {
        for (seconds, remaining) in [(30, 1), (60, 0)] {
            let opened = event("lane-opened");
            let mut closed = event("lane-closed");
            closed.recorded_session = Some("other".into());
            closed.outcome = Some("expired".into());
            closed.ts =
                (opened.timestamp().unwrap() + chrono::Duration::seconds(seconds)).to_rfc3339();
            assert_eq!(
                lanes_from_journal(&[opened, closed], Utc::now()).len(),
                remaining
            );
        }
    }

    #[test]
    fn recorded_questions_and_answers_recover_open_fences() {
        let file = "20260101T000000Z-work-discussion.md";
        let question: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema": "journal-events/2", "ts": "2026-01-01T00:00:00Z", "topic": "work",
            "file": file, "event": "question", "question_id": "q-a", "placement": "opening", "options": ["a", "b"]
        })).unwrap();
        let answer: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema": "journal-events/2", "ts": "2026-01-01T00:00:00Z", "topic": "work",
            "file": file, "event": "answer", "question_id": "q-a", "option": "a"
        }))
        .unwrap();
        assert!(question.known() && answer.known());
        for fence in ["```md", "~~~md"] {
            let body = format!("{fence}\n### Question q-example (opening, t)\n   ### Question q-a (opening, t)\nWhich?\n{fence}\n### Answer q-example = a (t)\n   ### Answer q-a = a (t)\nChosen.\n");
            let ids = question_block_ids(&body, &[question.clone(), answer.clone()], file);
            assert_eq!(ids.questions, HashSet::from(["q-a".into()]));
            assert_eq!(ids.answers, HashSet::from(["q-a".into()]));
            let wrong_file = question_block_ids(
                &body,
                &[question.clone(), answer.clone()],
                "20260101T000000Z-other-discussion.md",
            );
            assert!(wrong_file.questions.is_empty() && wrong_file.answers.is_empty());
        }
    }

    /// Replay and readers agree on which settlement an amendment withdrew,
    /// however the amendments reached the log.
    #[test]
    fn an_amendment_bound_to_an_earlier_settlement_leaves_the_standing_answer() {
        let file = "20260101T000000Z-work-discussion.md";
        let event = |value: serde_json::Value| -> JournalEvent {
            let mut base = serde_json::json!({
                "schema": "journal-events/2", "topic": "work", "file": file,
                "ts": "2026-01-01T00:00:00Z"
            });
            base.as_object_mut()
                .unwrap()
                .extend(value.as_object().unwrap().clone());
            serde_json::from_value(base).unwrap()
        };
        let question = event(serde_json::json!({
            "event": "question", "question_id": "q-a", "placement": "opening",
            "options": ["a", "b"]
        }));
        let first = event(serde_json::json!({
            "event": "answer", "question_id": "q-a", "option": "a", "ts": "2026-01-01T00:01:00Z"
        }));
        let second = event(serde_json::json!({
            "event": "answer", "question_id": "q-a", "option": "b", "ts": "2026-01-01T00:03:00Z"
        }));
        let first_id = first.settlement_id().unwrap();
        let second_id = second.settlement_id().unwrap();
        assert_ne!(first_id, second_id);
        let retraction = |settlement: &str| {
            event(serde_json::json!({
                "event": "retraction", "target": "answer:q-a", "amendment_id": "ret-a",
                "note": "withdrawn", "settlement": settlement, "ts": "2026-01-01T00:02:00Z"
            }))
        };
        let correction = |settlement: &str, value: &str| {
            event(serde_json::json!({
                "event": "correction", "target": "answer:q-a", "amendment_id": "cor-a",
                "field": "option", "value": value, "settlement": settlement
            }))
        };
        // Withdrawn, answered again, then a late record of the first
        // withdrawal and of a correction to the first answer.
        let log = [
            question,
            first.clone(),
            correction(&first_id, "b"),
            retraction(&first_id),
            second.clone(),
            retraction(&first_id),
            correction(&first_id, "a"),
        ];
        let mut machine = QuestionMachine::default();
        assert!(log.iter().all(|event| machine.accept(event)));
        assert!(machine.questions.values().all(|progress| progress.answered));
        let amendments = Amendments::collect(&log, file);
        assert!(amendments.answer_stands("q-a"));
        assert_eq!(
            amendments.answer_field("q-a", "option", Some("b")),
            Some("b")
        );
        let settlement = amendments.settlement("q-a").unwrap();
        assert_eq!(settlement.id, second_id);
        // Withdrawing the standing answer reopens the question.
        let mut reopened = log.to_vec();
        reopened.push(retraction(&second_id));
        let mut machine = QuestionMachine::default();
        assert!(reopened.iter().all(|event| machine.accept(event)));
        assert!(machine
            .questions
            .values()
            .all(|progress| !progress.answered));
        assert!(!Amendments::collect(&reopened, file).answer_stands("q-a"));
    }

    #[test]
    fn question_presence_ignores_quoted_examples() {
        for quote in ["```md\n", "~~~md\n", "    ", "\t"] {
            let body = if quote.ends_with('\n') {
                format!("{quote}### Question q-example (opening, t)\n### Answer q-example = a (t)\n{}\n", quote.trim().trim_end_matches("md"))
            } else {
                format!("{quote}### Question q-example (opening, t)\n{quote}### Answer q-example = a (t)\n")
            };
            let ids = question_block_ids(&body, &[], "");
            assert!(ids.questions.is_empty(), "{body}");
            assert!(ids.answers.is_empty(), "{body}");
        }
    }

    #[test]
    fn batch_parser_and_letter_disambiguation_rules() {
        let entries = parse_batch_entries("# comment\n\n1A\n2=exact opt\n3 other custom line\n")
            .expect("valid batch");
        assert_eq!(
            entries,
            vec![
                BatchEntry {
                    line_no: 3,
                    slot: 1,
                    choice: BatchChoice::Letter('a'),
                },
                BatchEntry {
                    line_no: 4,
                    slot: 2,
                    choice: BatchChoice::ExactOption("exact opt".to_string()),
                },
                BatchEntry {
                    line_no: 5,
                    slot: 3,
                    choice: BatchChoice::Other("custom line".to_string()),
                },
            ]
        );
        assert!(parse_batch_entries("3 other bad\rline\n").is_err());
        assert!(parse_batch_entries("0a\n").is_err());
        assert!(parse_batch_entries("1=\n").is_err());

        // Single-letter options matching their own positional letter are unambiguous.
        let matching = vec!["a".to_string(), "b".to_string()];
        assert_eq!(resolve_letter_option(1, 'a', &matching).unwrap(), "a");
        assert_eq!(resolve_letter_option(1, 'b', &matching).unwrap(), "b");

        // A letter naming a different option is ambiguous.
        let swapped = vec!["b".to_string(), "a".to_string()];
        let err = resolve_letter_option(1, 'a', &swapped)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("ambiguous") && err.contains("1=<option>"),
            "{err}"
        );

        // Questions with >26 options disable letter shorthand.
        let many: Vec<String> = (1..=27).map(|i| format!("opt-{i}")).collect();
        let err = resolve_letter_option(2, 'a', &many)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("more than 26") && err.contains("2=<option>"),
            "{err}"
        );
    }
}
