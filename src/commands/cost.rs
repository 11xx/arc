//! The work cost view: what the sessions that act on a change's or a journal
//! artifact's work consumed, measured through tapes, and the retained facts
//! that let the arithmetic replay after a source rotates.
//!
//! Measurement and assignment are separate facts. A session is measured by
//! the pinned tapes reader, or by facts retained from an earlier read. An
//! executor session is assigned to work through the dispatches bound to it. A
//! participant is a session with no binding whose ledger events act on the
//! work. A session the ledger gives several spans is read per segment of its
//! timeline, and each work item takes the segments it alone covers; work that
//! holds every item a session acted on counts it whole.
//! A session whose recording cannot be measured qualifies every total it would
//! join and is never counted as zero. A total names its quantity kind and is
//! withheld, refused, or absent rather than understated.

mod batch;
mod evidence;
mod span;

use super::cost_liveness::{Liveness, Snapshot};
use super::cost_read::CostRead;
use super::run::{rounds, RunSubject};
use super::*;
use crate::model::{
    plain_session_id, portable_coordinate, portable_cost_metadata, portable_cost_reason,
    portable_lineage_reason, portable_liveness, portable_quantity_reason, portable_selection,
    retained_coverage_reason, CostCacheWrites, CostConvention, CostCounterResidual, CostCounters,
    CostDisjoint, CostEstimate, CostEstimatePart, CostEventCoverage, CostEventIdentity, CostEvents,
    CostFacts, CostLineage, CostListPrice, CostNativeChild, CostPricing, CostRelative,
    CostRequestTerms, CostResidual, CostResidualSource, CostSegment, CostSpans, Event, Payload,
    COUNTERS_READ_WINDOW, COUNTERS_SINCE_RESET, DISJOINT_CATEGORIES,
    RECONCILIATION_SOURCE_MISMATCH,
};
use agent_tapes_core::attribution::{Basis, Owner, Take, Tier};
use agent_tapes_core::measurement::{MeasurementCompleteness, MeasurementReason};
use serde_json::{json, Value};
use span::Plan;
use std::collections::{BTreeMap, BTreeSet};

/// Append one formatted line to a text report.
macro_rules! emit {
    ($out:expr, $($arg:tt)*) => {{
        $out.push_str(&format!($($arg)*));
        $out.push('\n');
    }};
}
pub(super) use emit;

mod assembly;
mod measuring;
mod pricing;
mod rendering;
mod retained;
mod selecting;
mod sessions;
mod totals;
pub use assembly::*;
pub(crate) use measuring::*;
use pricing::*;
pub use rendering::*;
pub use retained::*;
pub use selecting::*;
use sessions::*;
use totals::*;

pub const COST_SCHEMA: &str = "arc-cost/1";

/// The reader a fresh measurement names: tapes' core library at the release
/// and revision Cargo.toml pins, which the build script reads.
pub const TAPES_READER: &str = env!("ARC_TAPES_READER");

/// How arc normalizes a reader's usage answer into retained facts. It moves
/// when that normalization does, so facts from an older one stay identifiable.
pub const COST_CALCULATION: &str = "usage-normalization 9";

const USD_KIND: &str = "harness-calculated-estimate";
const TOKEN_KIND: &str = "resource-quantity";
const CATEGORIES: [&str; 5] = ["input", "output", "reasoning", "cache_read", "cache_write"];
/// tapes' disjoint categories, cache writes also by TTL, and the sum of the
/// four categories.
const DISJOINT: [&str; 9] = [
    "uncached_input",
    "cache_read",
    "cache_write",
    "cache_write_5m",
    "cache_write_1h",
    "cache_write_ttl_unrecorded",
    "output",
    "reasoning",
    "total",
];
const ZERO_PRICE: &str = "recorded zero price accompanies nonzero or unknown usage";
const UNLISTED_MODEL: &str = "the price table has no row for the model that served the usage";
const TTL_UNRECORDED: &str = "some cache writes recorded no TTL";
const RESIDUAL_CONFLICT: &str = "recorded total is below its identified requests";
const LIST_KIND: &str = agent_tapes_core::pricing::ESTIMATE_KIND;
const NO_TABLE: &str = "no price table is loaded";
const NO_SERVED_MODEL: &str = "no single model is known to have served the figure";

/// Work a dispatched run is assigned to, through the subject it names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
enum WorkKey {
    Change(String),
    /// Canonical journal directory and newest filename in the transition chain.
    Journal(ArtifactIdentity),
    /// A dispatch for a journal artifact no selected item holds: keyed by its
    /// dispatch identity so distinct dispatches keep separate membership and
    /// spans, while carrying a portable bare filename for presentation when
    /// one can be extracted.
    UnselectedJournal {
        identity: String,
        file: Option<String>,
    },
    /// Work this view does not select: a fork, a range, or a dispatch with
    /// no subject.
    Other(String),
}

impl WorkKey {
    fn label(&self) -> String {
        match self {
            WorkKey::Change(id) => format!("change:{id}"),
            WorkKey::Journal((_, file)) => format!("journal:{file}"),
            WorkKey::UnselectedJournal { identity, .. } => format!("other:{identity}"),
            WorkKey::Other(label) => format!("other:{label}"),
        }
    }
}

/// One selected work item: its key, the names a journal artifact carried,
/// and the journal artifact a change was begun from when the view selects it.
struct WorkItem {
    key: WorkKey,
    lineage: Vec<String>,
    journal_members: BTreeSet<ArtifactIdentity>,
    source: Option<WorkKey>,
    complete: bool,
}

type ArtifactIdentity = (std::path::PathBuf, String);

fn artifact_identity(ctx: &Ctx, reference: &str) -> Result<ArtifactIdentity> {
    let location = crate::journal::locate_artifact(ctx, reference)
        .map_err(|_| anyhow::anyhow!("journal membership read failed"))?;
    let directory = std::fs::canonicalize(location.hot)
        .map_err(|_| anyhow::anyhow!("journal membership read failed"))?;
    Ok((directory, location.file))
}

fn journal_item(ctx: &Ctx, reference: &str) -> Result<WorkItem> {
    let lineage = crate::journal::transition_lineage(ctx, reference)
        .map_err(|_| anyhow::anyhow!("journal lineage read failed"))?;
    let journal_members = lineage
        .iter()
        .map(|name| artifact_identity(ctx, name))
        .collect::<Result<_>>()?;
    let latest = lineage.last().context("journal lineage is empty")?;
    Ok(WorkItem {
        key: WorkKey::Journal(artifact_identity(ctx, latest)?),
        lineage,
        journal_members,
        source: None,
        complete: true,
    })
}

/// What the view reports on and the work it selects.
struct Selection {
    target: Value,
    items: Vec<WorkItem>,
    gaps: Vec<Value>,
    ledger_gaps: Vec<Value>,
    readable: bool,
}

/// One dispatch bound to an executor session.
#[derive(Clone)]
struct Span {
    dispatch_event_id: String,
    dispatched_at: chrono::DateTime<chrono::Utc>,
    /// When the run's recorded `run end` was written, if one was.
    ended_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The model coordinate the dispatch's route names, when it names one.
    route: Option<String>,
    forked_from: Option<String>,
    /// The session that spawned the executor as its native child.
    parent: Option<String>,
    /// The session that recorded the dispatch, when it names one.
    caller: Option<(String, String)>,
    /// The delegate's handle for the run, when the binding names one.
    handle: Option<String>,
    /// The role the binding names; absent reads as implementer.
    role: Option<String>,
    round: Option<usize>,
    work: WorkKey,
}

/// Where a session's measurement came from.
#[derive(Clone)]
enum Source {
    Fresh,
    Retained(String, String),
    Unavailable(String),
}

#[derive(Clone)]
struct Measured {
    source: Source,
    facts: Option<CostFacts>,
    conflict: Option<Value>,
    /// The liveness retained with facts at the measured frontier: those the
    /// view uses, or for a fresh read, any retained at the same frontier.
    retained_liveness: Option<String>,
    /// When the facts the view uses were retained, for a retained source.
    retained_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Role name for a divided participant whose events on the selected work carry
/// no acting role, so its share is shown without inventing an acting or
/// executor role.
const NON_ACTING_ROLE: &str = "non-acting";

/// What a session's events show it did. The variants are the fixed role
/// names, in the order the view lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Integrator,
    Orchestrator,
    Reviewer,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Integrator => "integrator",
            Role::Orchestrator => "orchestrator",
            Role::Reviewer => "reviewer",
        }
    }
}

/// The one place an event kind names a role: a snapshot or a verdict is a
/// reviewer's, an integration, a debt or a closure an integrator's (a
/// landing member's included, through the closure its completion derives),
/// and a dispatch an orchestrator's. Any other kind makes its session no
/// participant, and nothing else, prose or trailer, supplies a role.
fn role_of(payload: &Payload) -> Option<Role> {
    match payload {
        Payload::PatchsetAdded { .. }
        | Payload::ReviewStarted { .. }
        | Payload::VerdictRecorded { .. }
        | Payload::ExternalVerdictRecorded { .. }
        | Payload::AuditVerdictRecorded { .. } => Some(Role::Reviewer),
        Payload::ChangeIntegrated { .. }
        | Payload::ChangeProvisionallyIntegrated { .. }
        | Payload::ProvisionalIntegrationResolved { .. }
        | Payload::IntegrationAsserted { .. }
        | Payload::DebtDeclared { .. }
        | Payload::AuditDebtDeclared { .. }
        | Payload::DebtImportanceDeclared { .. }
        | Payload::ReviewRoundsSet { .. }
        | Payload::ChangeClosed { .. } => Some(Role::Integrator),
        Payload::RunDispatched { .. } => Some(Role::Orchestrator),
        _ => None,
    }
}

/// The role an event gives a session it names: the role its kind names,
/// except that a patchset makes a reviewer only of a session no dispatch
/// binds. A bound session's patchsets are the work its binding gave it, and
/// its own verdicts, integrations and dispatches give it their roles beside
/// that one.
fn acting_role(payload: &Payload, bound: bool) -> Option<Role> {
    match payload {
        Payload::PatchsetAdded { .. } if bound => None,
        _ => role_of(payload),
    }
}

/// Why a participant's figure is incomplete while agent-status lists it.
const PARTICIPANT_LIVE: &str = "participant session is live: measured as of its read frontier";
/// Why a figure from facts retained before the session was known to end is
/// incomplete: the session may have gone on past the retained frontier.
const RETAINED_BEFORE_END: &str =
    "participant facts were retained before its session was known to end: measured as of their retained frontier";

/// Why an executor's figure is incomplete while agent-status lists it.
const EXECUTOR_LIVE: &str = "executor session is live: measured as of its read frontier";
/// Why an executor's figure from facts retained before its last run ended is
/// incomplete.
const RETAINED_BEFORE_RUN_END: &str =
    "executor facts were retained before its last run ended: measured as of their retained frontier";

/// What liveness a session's figure is read under, and why it is not final
/// when it is not.
#[derive(Clone)]
struct SessionLiveness {
    fresh: Liveness,
    retained: Option<String>,
    /// For an executor, how many of its bound dispatches have a recorded
    /// run end, of how many.
    runs: Option<(usize, usize)>,
    /// A dispatch has no run end in a ledger that was read whole. A missing
    /// end in a ledger with unreadable records says nothing about running.
    open_run: bool,
    incomplete: Option<String>,
}

impl SessionLiveness {
    /// A participant has no run to end, so agent-status alone answers. A
    /// fresh read of an ended session is final; facts retained after the
    /// session ended are final unless it is listed again.
    fn participant(measured: &Measured, fresh: Liveness) -> Self {
        let retained_ended = measured.retained_liveness.as_deref() == Some("ended");
        let incomplete = match (fresh, &measured.source) {
            (Liveness::Live, _) => Some(PARTICIPANT_LIVE.to_string()),
            (Liveness::Ended, Source::Fresh) => None,
            _ if retained_ended => None,
            (Liveness::Ended, _) => Some(RETAINED_BEFORE_END.to_string()),
            (Liveness::Unknown(reason), _) => Some(format!(
                "participant session liveness is unknown ({reason}): measured as of its read frontier"
            )),
        };
        Self {
            fresh,
            retained: measured.retained_liveness.clone(),
            runs: None,
            open_run: false,
            incomplete,
        }
    }

    /// The ledger is the stronger evidence for an executor: a session whose
    /// every bound dispatch has a recorded run end has ended, and one whose
    /// dispatch has none is still running. An agent-status listing makes it
    /// live either way. When unreadable repository or import records could
    /// hold a missing run end, liveness falls back to agent-status and
    /// retained-ended evidence rather than treating an unverified run as final.
    fn executor(
        measured: &Measured,
        fresh: Liveness,
        spans: &[Span],
        repository_complete: bool,
    ) -> Self {
        let open: Vec<&str> = spans
            .iter()
            .filter(|span| span.ended_at.is_none())
            .map(|span| span.dispatch_event_id.as_str())
            .collect();
        let last_end = spans.iter().filter_map(|span| span.ended_at).max();
        let retained_ended = measured.retained_liveness.as_deref() == Some("ended");
        let retained_after_end = retained_ended
            || measured
                .retained_at
                .zip(last_end)
                .is_some_and(|(at, end)| at >= end);
        let incomplete = match (fresh, &measured.source) {
            (Liveness::Live, _) => Some(EXECUTOR_LIVE.to_string()),
            _ if !open.is_empty() && repository_complete => Some(format!(
                "executor dispatch {} has no recorded run end: measured as of its read frontier",
                open.join(", ")
            )),
            (Liveness::Ended, Source::Fresh) if !open.is_empty() => None,
            _ if !open.is_empty() && retained_ended => None,
            (Liveness::Ended, _) if !open.is_empty() => Some(RETAINED_BEFORE_END.to_string()),
            (Liveness::Unknown(reason), _) if !open.is_empty() => Some(format!(
                "executor dispatch {} has no readable run end and session liveness is unknown ({reason}): measured as of its read frontier",
                open.join(", ")
            )),
            (_, Source::Fresh) => None,
            _ if retained_after_end => None,
            _ => Some(RETAINED_BEFORE_RUN_END.to_string()),
        };
        Self {
            fresh,
            retained: measured.retained_liveness.clone(),
            runs: Some((spans.len() - open.len(), spans.len())),
            open_run: !open.is_empty() && repository_complete,
            incomplete,
        }
    }

    /// The figure is incomplete because the session is still running: listed
    /// by agent-status, or an executor with a dispatch that has not ended.
    fn running(&self) -> bool {
        self.incomplete.is_some() && (self.fresh == Liveness::Live || self.open_run)
    }

    fn json(&self) -> Value {
        let mut value = json!({"answer": self.fresh.answer(), "reason": self.fresh.reason(),
            "source": "agent-status", "retained": self.retained,
            "final": self.incomplete.is_none()});
        if let Some((ended, dispatches)) = self.runs {
            value["runs"] = json!({"ended": ended, "dispatches": dispatches});
        }
        value
    }
}

/// A session no dispatch binds, measured because its ledger events act on
/// the selected work or because it is a divided participant elsewhere in this
/// ledger whose own events place a share on the selected work.
#[derive(Clone)]
struct Participation {
    roles: BTreeSet<Role>,
    /// The acting roles its events gave it on each selected work item.
    roles_by_work: BTreeMap<WorkKey, BTreeSet<Role>>,
    /// The ledger read had no gap, so the membership names every change the
    /// session acted on. Otherwise a record that could name another one is
    /// unreadable and the session is never counted as the work's alone.
    membership_complete: bool,
}

impl Participation {
    fn role_names(&self) -> Vec<&'static str> {
        if self.roles.is_empty() {
            vec![NON_ACTING_ROLE]
        } else {
            self.roles.iter().map(|role| role.name()).collect()
        }
    }

    fn role_names_for(&self, keys: &[&WorkKey]) -> Vec<&'static str> {
        let roles: BTreeSet<&'static str> = keys
            .iter()
            .flat_map(|key| self.roles_by_work.get(*key))
            .flatten()
            .map(|role| role.name())
            .collect();
        if roles.is_empty() {
            vec![NON_ACTING_ROLE]
        } else {
            roles.into_iter().collect()
        }
    }
}

/// Whether a session's figure is divided among the work its spans cover.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Split {
    /// The ledger gives the session one span, so its figure is not divided.
    Whole,
    /// Read per segment of its timeline.
    Divided,
    /// Several spans, but no segment figures to divide, for this reason.
    Unsplit(&'static str),
}

#[derive(Clone)]
struct SessionRow {
    harness: String,
    session: String,
    spans: Vec<Span>,
    membership: BTreeSet<WorkKey>,
    measured: Measured,
    split: Split,
    overlap: BTreeSet<String>,
    participation: Option<Participation>,
    /// The roles its own events and those recorded on its behalf give it on
    /// the selected work, beside the roles its bindings name.
    acted: BTreeSet<Role>,
    liveness: Option<SessionLiveness>,
    /// The model coordinate the row is attributed to, and where it came from.
    agent: Option<(String, &'static str)>,
    /// A coordinate a source gave the row that names another harness.
    agent_conflict: Option<(String, &'static str)>,
    /// The session that spawned this executor as its native child, as its
    /// bindings name it.
    parent: Option<String>,
}

impl SessionRow {
    /// The first source that names one coordinate: the bound dispatches'
    /// routes, the models the session's own events carry and its subjects
    /// declare, then the model its
    /// recording says served it. Several distinct coordinates in one source
    /// establish none there, and neither does a coordinate whose prefix names
    /// a harness other than the row's: the first such one is kept as the
    /// row's conflict.
    fn attribute(&mut self, person: Option<&Person>) {
        let one = |coordinates: BTreeSet<String>| {
            let mut coordinates = coordinates.into_iter();
            match (coordinates.next(), coordinates.next()) {
                (Some(coordinate), None) => Some(coordinate),
                _ => None,
            }
        };
        let routes = one(self
            .spans
            .iter()
            .filter_map(|span| span.route.clone())
            .collect())
        .filter(|_| self.spans.iter().all(|span| span.route.is_some()));
        let events = one(person
            .map(|person| person.coordinates.clone())
            .unwrap_or_default());
        let recording = self
            .measured
            .facts
            .as_ref()
            .and_then(|facts| facts.served_model.clone());
        // A native child is attributed by its own model evidence first: the
        // lead's route names what it asked for, the recording what served.
        let sources = if self.parent.is_some() {
            [
                (recording, "recording"),
                (routes, "route"),
                (events, "events"),
            ]
        } else {
            [
                (routes, "route"),
                (events, "events"),
                (recording, "recording"),
            ]
        };
        self.agent = None;
        self.agent_conflict = None;
        for (coordinate, source) in sources {
            let Some(coordinate) =
                coordinate.map(|coordinate| on_harness(&self.harness, coordinate))
            else {
                continue;
            };
            if names_harness(&coordinate) {
                self.agent_conflict.get_or_insert((coordinate, source));
                continue;
            }
            self.agent = Some((coordinate, source));
            break;
        }
    }

    /// `harness:model#effort`, or the harness alone when no model is
    /// established, then any coordinate naming another harness beside it:
    /// `claude (route codex:gpt-6.1-sol#high)`.
    fn agent_label(&self) -> String {
        let label = match &self.agent {
            Some((coordinate, _)) => format!("{}:{coordinate}", self.harness),
            None => self.harness.clone(),
        };
        match &self.agent_conflict {
            Some((coordinate, source)) => format!("{label} ({source} {coordinate})"),
            None => label,
        }
    }

    /// The roles its bindings name and the roles its events give it, by one
    /// rule for an executor and a participant alike. A divided participant
    /// with only non-acting events on the selected work carries `non-acting`
    /// rather than an executor role.
    fn roles(&self) -> Vec<&'static str> {
        let mut roles: BTreeSet<&'static str> = self
            .spans
            .iter()
            .map(|span| executor_role(span.role.as_deref()))
            .collect();
        roles.extend(self.acted.iter().map(|role| role.name()));
        if roles.is_empty() {
            if self.participation.is_some() {
                vec![NON_ACTING_ROLE]
            } else {
                vec!["implementer"]
            }
        } else {
            roles.into_iter().collect()
        }
    }
}

impl SessionRow {
    fn key(&self) -> String {
        format!("{}:{}", self.harness, self.session)
    }
}

/// The role a binding names, as the view spells it.
fn executor_role(role: Option<&str>) -> &'static str {
    match role {
        Some("reviewer") => "reviewer",
        _ => "implementer",
    }
}

/// A selected run: the work it is for, the executor model its route names,
/// the role its binding names, and the sessions its binding names.
pub(super) struct ExecutorRun {
    pub work: String,
    pub model: Option<String>,
    pub role: &'static str,
    pub sessions: Vec<String>,
}

/// A session whose ledger events act on the selected work, bound or not: its
/// kind, the roles its events give it, the models its own events, or the
/// subject recorded on its behalf, declared in each, the model its recording
/// says served it, and why it has no figure when it has none.
pub(super) struct Acting {
    pub key: String,
    /// `executor` when a dispatch binds it, else `participant`.
    pub kind: &'static str,
    pub roles: BTreeSet<&'static str>,
    pub models: BTreeMap<&'static str, BTreeSet<String>>,
    /// The served model, effort and a prefix naming its harness dropped.
    pub served: Option<String>,
    pub unmeasured: Option<String>,
}

pub use agent_tapes_core::attribution::Allocation;

#[cfg(test)]
mod tests;
