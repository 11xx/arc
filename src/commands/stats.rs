//! Derived ledger analytics: the durations and counts the append-only
//! ledger already holds, projected per change and aggregated. Pure
//! derivation — no writes, no new events.

use super::*;
use crate::model::{
    BlockerRef, ClaimStage, Closure, DebtIdentity, DispositionStatus, Event, JournalRefVia,
    KeptKind, ModelSource, Payload, ReviewCause, Severity, Verdict, VerifyResult,
};
use crate::state::IntegrationKind;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Serialize;

const BY_MODEL_SCHEMA: &str = "arc-stats-by-model/2";
const REVIEWS_SCHEMA: &str = "arc-stats-reviews/1";

const REVIEWS_HONESTY_NOTE: &str = "Dispositions record compliance and pushback, not finding truth, and post-review growth reflects reviewer, author, and lead together.";

/// Inclusive UTC time window parsed from optional `--since` / `--until` flags.
#[derive(Debug, Clone, Default)]
struct StatsWindow {
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
}

impl StatsWindow {
    fn parse(since: Option<&str>, until: Option<&str>) -> Result<Self> {
        let since = since.map(|raw| parse_stats_bound(raw, false)).transpose()?;
        let until = until.map(|raw| parse_stats_bound(raw, true)).transpose()?;
        if let (Some(s), Some(u)) = (since, until) {
            if s > u {
                bail!("--since ({s}) must not be after --until ({u})");
            }
        }
        Ok(Self { since, until })
    }

    fn is_active(&self) -> bool {
        self.since.is_some() || self.until.is_some()
    }

    fn contains(&self, ts: DateTime<Utc>) -> bool {
        self.since.is_none_or(|s| ts >= s) && self.until.is_none_or(|u| ts <= u)
    }

    fn echo(
        &self,
        event_time_basis: &'static str,
        change_time_basis: &'static str,
    ) -> StatsWindowEcho {
        StatsWindowEcho {
            since: self.since,
            until: self.until,
            event_time_basis,
            change_time_basis,
        }
    }
}

fn parse_stats_bound(raw: &str, is_until: bool) -> Result<DateTime<Utc>> {
    let trimmed = raw.trim();
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let naive = if is_until {
            date.and_hms_nano_opt(23, 59, 59, 999_999_999)
        } else {
            date.and_hms_opt(0, 0, 0)
        }
        .ok_or_else(|| anyhow::anyhow!("invalid calendar date: {trimmed}"))?;
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    }
    crate::journal::parse_since(trimmed).map_err(|_| {
        anyhow::anyhow!(
            "invalid timestamp `{trimmed}`: expected YYYY-MM-DD, a journal stamp (20260101T000000Z), or an RFC 3339 timestamp"
        )
    })
}

#[derive(Serialize, Debug, Clone)]
struct StatsWindowEcho {
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    event_time_basis: &'static str,
    change_time_basis: &'static str,
}

/// Which changes `arc stats` reports over.
pub enum StatsSelection {
    All,
    Change(String),
    Tag(String),
}

/// What `arc stats` reports over the selection.
pub enum StatsView {
    /// One row per change, with aggregate percentiles.
    Changes {
        since: Option<String>,
        until: Option<String>,
    },
    /// One row per delegated identity.
    ByModel {
        since: Option<String>,
        until: Option<String>,
    },
    /// Reviewer × author pairs and per-reviewer subtotals from ledger facts.
    Reviews {
        since: Option<String>,
        until: Option<String>,
    },
    /// How often each provenance record was written where it could have been.
    Provenance,
    /// Each integrated change's final landing, split into phases.
    RoundTrip {
        since: Option<String>,
        until: Option<String>,
    },
}

#[derive(Serialize)]
struct StatsOutput {
    schema: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<StatsWindowEcho>,
    changes: Vec<ChangeStats>,
    aggregate: Aggregate,
}

#[derive(Serialize)]
struct ChangeStats {
    change_id: String,
    slug: String,
    state: &'static str,
    /// open → integrated wall time; absent until integrated.
    wall_time_seconds: Option<u64>,
    /// Seconds spent in each typed executor stage.
    stage_seconds: BTreeMap<String, u64>,
    /// snapshot → first verdict on any patchset; absent until reviewed.
    review_latency_seconds: Option<u64>,
    /// Observed gate wall time (summed runs); attested evidence excluded.
    gate_seconds: BTreeMap<String, u64>,
    findings_by_severity: BTreeMap<String, usize>,
    review_rounds_by_cause: BTreeMap<String, usize>,
    blocks_by_kind: BTreeMap<String, usize>,
    changes_requested_rounds: usize,
    completed_rework_rounds: usize,
    reworked: bool,
    first_pass_approval: bool,
    patchset_count: usize,
    /// Total lines (`insertions + deletions`) at the earliest patchset with an
    /// eligible `changes-requested` verdict; null before any such verdict or
    /// when the footprint is unavailable.
    first_reviewed_lines: Option<u64>,
    /// Total lines (`insertions + deletions`) at the change's latest patchset;
    /// null when no patchset exists or its footprint is unavailable.
    final_lines: Option<u64>,
    /// `final_lines / first_reviewed_lines`, null when either is absent or
    /// `first_reviewed_lines == 0`.
    post_review_growth_factor: Option<f64>,
    /// Number of paths touched in the latest patchset that were absent at the
    /// earliest eligible `changes-requested` patchset; null when unavailable.
    post_review_new_files: Option<usize>,
    /// True when the bound brief changed or a new brief version was recorded
    /// after the earliest eligible `changes-requested` verdict.
    brief_updated_after_review: bool,
}

#[derive(Serialize)]
struct Aggregate {
    changes: usize,
    stage: BTreeMap<String, Percentiles>,
    gate: BTreeMap<String, Percentiles>,
    /// p90 per stage rounded up to a clean duration — a suggestion for
    /// `stage-budget` tuning, never applied automatically.
    suggested_stage_budgets: BTreeMap<String, u64>,
    review_rounds_by_cause: BTreeMap<String, usize>,
    blocks_by_kind: BTreeMap<String, usize>,
    changes_reworked: usize,
    first_pass_approvals: usize,
    completed_rework_rounds: usize,
}

#[derive(Serialize)]
struct Percentiles {
    samples: usize,
    median_seconds: u64,
    p90_seconds: u64,
}

/// Counts of changes an identity contributed to, partitioned by end state.
#[derive(Serialize, Default, Debug, Clone, PartialEq, Eq)]
struct ChangesByState {
    integrated: usize,
    abandoned: usize,
    /// Closed via asserted integration without an arc merge.
    closed: usize,
    superseded: usize,
    open: usize,
}

/// A rate together with the numerator and denominator counts it was computed
/// from, so callers can inspect sample size alongside the share.
#[derive(Serialize, Debug, Clone, PartialEq)]
struct Rate {
    count: usize,
    of: usize,
    /// `count / of`, or `null` when `of == 0`.
    rate: Option<f64>,
}

impl Rate {
    fn new(count: usize, of: usize) -> Self {
        Self {
            count,
            of,
            rate: (of > 0).then(|| count as f64 / of as f64),
        }
    }
}

/// One identity's contribution across the selection.
#[derive(Serialize, Debug, PartialEq)]
struct ModelStats {
    /// Canonical recorded `harness:model[#effort]` coordinate when established,
    /// the verbatim subject for label-only or non-coordinate records, or
    /// `(unattributed)` when neither was recorded.
    identity: String,
    /// `coordinate` for a canonical `harness:model[#effort]` coordinate,
    /// `label` for a non-coordinate or bare-session subject kept verbatim,
    /// or `unattributed` when no coordinate or delegated subject was recorded.
    identity_kind: &'static str,
    changes: usize,
    changes_by_state: ChangesByState,
    /// `integrated / (integrated + abandoned)` over closed-out integrated and
    /// abandoned changes only; `open`, `closed`, and `superseded` stay out of
    /// the denominator.
    land_rate: Rate,
    /// Share of closed-out changes (`integrated`, `abandoned`, `closed`, and
    /// `superseded`, excluding `open`) whose first patchset was approved
    /// without a rework round.
    first_patchset_approval: Rate,
    /// Patchsets contributed as implementer.
    patchsets: usize,
    /// Rework rounds opened against a patchset this identity contributed —
    /// what its work cost, not what it cleaned up. The revision that answers a
    /// round belongs to whoever wrote it, and crediting the round there would
    /// charge the fixer for the defect. A round is a revision cycle, so
    /// several changes-requested verdicts on one patchset count once, exactly
    /// as they do per change.
    rework_rounds_caused: usize,
    /// Verdicts issued as reviewer, before integration and after it. An audit
    /// is a review that happened; leaving it out would understate exactly the
    /// reviewers a debt-carrying change depended on.
    verdicts: usize,
}

#[derive(Serialize)]
struct ByModelOutput {
    schema: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<StatsWindowEcho>,
    models: Vec<ModelStats>,
}

/// Verdicts tallied by kind together with pre-integration vs post-integration
/// audit counts and the changes-requested rate.
#[derive(Serialize, Debug, Clone, PartialEq)]
struct VerdictCounts {
    total: usize,
    pre_integration: usize,
    audits: usize,
    approved: usize,
    changes_requested: usize,
    comment_only: usize,
    changes_requested_rate: Rate,
}

/// Findings attributed strictly by origin: inline findings attach to the
/// verdict's actor, while standalone `finding-added` / `audit-finding-added`
/// events carry no verdict link and attach to their own event actor.
#[derive(Serialize, Debug, Clone, PartialEq)]
struct ReviewFindingsCounts {
    inline: usize,
    standalone: usize,
    total: usize,
    blocking: usize,
    by_severity: BTreeMap<&'static str, usize>,
    verdict_causes: BTreeMap<&'static str, usize>,
    /// `inline / verdicts.total`, null when `verdicts.total == 0`.
    inline_findings_per_verdict: Option<f64>,
    /// Ratio of two independently attributed counts (`(inline + standalone) /
    /// verdicts.total`), null when `verdicts.total == 0`. Standalone findings
    /// are attributed to their own event actor and are not linked to verdicts.
    attributed_findings_to_verdicts_ratio: Option<f64>,
}

/// Finding dispositions partitioned over findings filed inside the window.
/// `deferred` is kept distinct from `recorded_pushback_share` because deferral
/// postpones work rather than rejecting the finding.
#[derive(Serialize, Debug, Clone, PartialEq)]
struct ReviewDispositionCounts {
    resolved: usize,
    obsolete: usize,
    accepted_risk: usize,
    deferred: usize,
    disputed: usize,
    contested: usize,
    undisposed: usize,
    still_open: usize,
    /// `(obsolete + accepted_risk + disputed) / disposed`, where `disposed =
    /// resolved + obsolete + accepted_risk + deferred + disputed`.
    recorded_pushback_share: Rate,
}

/// Nearest-rank median and p90 over non-negative integer samples with sample size.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
struct CountPercentiles {
    n: usize,
    median: u64,
    p90: u64,
}

/// Retrospective post-first-CR expansion over changes whose earliest eligible
/// `changes-requested` verdict belongs to this `(reviewer, author)` pair, read
/// strictly from recorded footprints (zero Git forks).
#[derive(Serialize, Debug, Clone, PartialEq)]
struct PostFirstCrGrowth {
    n: usize,
    growth_unavailable: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p90_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_added_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p90_added_lines: Option<i64>,
}

/// One `(reviewer, author)` pair row in `arc-stats-reviews/1`, ordered lexically.
#[derive(Serialize, Debug, PartialEq)]
struct ReviewPairStats {
    reviewer: String,
    reviewer_kind: &'static str,
    author: String,
    author_kind: &'static str,
    verdicts: VerdictCounts,
    /// Distinct `(change_id, patchset_id)` pairs where this reviewer issued an
    /// eligible `changes-requested` verdict on a patchset by this author.
    rounds_opened: usize,
    changes_with_cr: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    rounds_per_change: Option<CountPercentiles>,
    findings: ReviewFindingsCounts,
    dispositions: ReviewDispositionCounts,
    post_first_cr_growth: PostFirstCrGrowth,
}

/// Per-reviewer subtotal row in `arc-stats-reviews/1`, ordered lexically.
/// Post-first-CR growth belongs strictly to `(reviewer, author)` pair rows.
#[derive(Serialize, Debug, PartialEq)]
struct ReviewerSubtotalStats {
    reviewer: String,
    reviewer_kind: &'static str,
    verdicts: VerdictCounts,
    rounds_opened: usize,
    changes_with_cr: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    rounds_per_change: Option<CountPercentiles>,
    findings: ReviewFindingsCounts,
    dispositions: ReviewDispositionCounts,
}

#[derive(Serialize)]
struct ReviewsOutput {
    schema: &'static str,
    note: &'static str,
    window: StatsWindowEcho,
    pairs: Vec<ReviewPairStats>,
    reviewers: Vec<ReviewerSubtotalStats>,
}

/// Row key when an event records neither a delegated subject nor a valid
/// `harness:model[#effort]` coordinate.
const UNATTRIBUTED: &str = "(unattributed)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum IdentityKind {
    Coordinate,
    Label,
    Unattributed,
}

impl IdentityKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Coordinate => "coordinate",
            Self::Label => "label",
            Self::Unattributed => "unattributed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IdentityKey {
    kind: IdentityKind,
    identity: String,
}

impl IdentityKey {
    fn coordinate(coordinate: String) -> Self {
        Self {
            kind: IdentityKind::Coordinate,
            identity: coordinate,
        }
    }

    fn label(label: &str) -> Self {
        Self {
            kind: IdentityKind::Label,
            identity: label.to_string(),
        }
    }

    fn unattributed() -> Self {
        Self {
            kind: IdentityKind::Unattributed,
            identity: UNATTRIBUTED.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndState {
    Integrated,
    Abandoned,
    Closed,
    Superseded,
    Open,
}

impl EndState {
    fn is_closed_out(self) -> bool {
        !matches!(self, Self::Open)
    }
}

fn change_end_state(state: &ChangeState) -> EndState {
    match state.closure.as_ref() {
        None => EndState::Open,
        Some(closure) => match closure.outcome {
            Closure::Integrated => match closure.integration {
                Some(IntegrationKind::Asserted) => EndState::Closed,
                Some(IntegrationKind::Guarded)
                | Some(IntegrationKind::LegacyUnclassified)
                | None => EndState::Integrated,
            },
            Closure::Abandoned => EndState::Abandoned,
            Closure::Superseded => EndState::Superseded,
        },
    }
}

pub(super) fn is_harness_session_id(harness: &str, value: &str) -> bool {
    let base = value.split('#').next().unwrap_or(value).trim();
    let cloud =
        |rest: &str| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric());
    crate::coordinate::is_session_id(base, None)
        || (harness == "claude" && base.strip_prefix("cse_").is_some_and(cloud))
        || (harness == "opencode"
            && base
                .strip_prefix("ses_")
                .is_some_and(|rest| !rest.is_empty()))
}

/// Build a canonical `harness:model[#effort]` coordinate when both segments are
/// valid and neither is a placeholder or session identifier.
fn canonical_coordinate(harness: &str, model: &str, session: Option<&str>) -> Option<String> {
    let harness = harness.trim();
    let model = model.trim();
    if harness.is_empty() || model.is_empty() {
        return None;
    }
    // Normalize session-form values that arrive split as `(harness, "<session>:<model>")`.
    if model.contains(':') {
        let combined = format!("{harness}:{model}");
        if let Some((h, id, Some(declared))) = crate::coordinate::session_subject(&combined) {
            return canonical_coordinate(h, declared, Some(id));
        }
        return None;
    }
    if crate::coordinate::is_placeholder(harness)
        || crate::coordinate::model_defect(model, session).is_some()
        || is_harness_session_id(harness, model)
    {
        return None;
    }
    let coordinate = format!("{harness}:{model}");
    if crate::coordinate::coordinate_defect(&coordinate, session).is_some()
        || crate::coordinate::is_person(&coordinate)
    {
        return None;
    }
    Some(coordinate)
}

/// Parse a string into a canonical `harness:model[#effort]` coordinate without
/// guessing. Accepts direct `harness:model[#effort]` and session subjects of
/// the form `harness:session:model[#effort]` (with optional trailing label).
fn canonical_coordinate_from_str(raw: &str, session: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || crate::coordinate::is_person(trimmed) {
        return None;
    }
    if let Some((harness, id, declared_model)) = crate::coordinate::session_subject(trimmed) {
        return match declared_model {
            Some(model) => canonical_coordinate(harness, model, Some(id)),
            None => canonical_coordinate(harness, id, session),
        };
    }
    let (harness, model) = trimmed.split_once(':')?;
    canonical_coordinate(harness, model, session)
}

fn identity_from_subject(subject: &str, flag_model: Option<&str>) -> IdentityKey {
    if subject.trim().is_empty() {
        return IdentityKey::unattributed();
    }
    if let Some(coord) = canonical_coordinate_from_str(subject, None) {
        return IdentityKey::coordinate(coord);
    }
    // A bare session subject paired with an explicit `--model` flag records
    // that subject's model coordinate without borrowing an invoker's model.
    // Placeholder harness or session segments (such as historical `codex:unknown`)
    // remain non-coordinate labels rather than bare sessions.
    if let (Some((harness, sid, None)), Some(model)) =
        (crate::coordinate::session_subject(subject), flag_model)
    {
        if !crate::coordinate::is_placeholder(harness) && !crate::coordinate::is_placeholder(sid) {
            if let Some(coord) = canonical_coordinate(harness, model, Some(sid)) {
                return IdentityKey::coordinate(coord);
            }
        }
    }
    IdentityKey::label(subject)
}

fn identity_from_debt_identity(author: &DebtIdentity, allow_actor_label: bool) -> IdentityKey {
    if let (Some(harness), Some(model)) = (author.harness.as_deref(), author.model.as_deref()) {
        if let Some(coord) = canonical_coordinate(harness, model, author.session.as_deref()) {
            return IdentityKey::coordinate(coord);
        }
    }
    if let Some(obo) = author
        .on_behalf_of
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        return identity_from_subject(obo, None);
    }
    if let Some(coord) = canonical_coordinate_from_str(&author.actor, author.session.as_deref()) {
        return IdentityKey::coordinate(coord);
    }
    if allow_actor_label && !author.actor.trim().is_empty() {
        return IdentityKey::label(&author.actor);
    }
    IdentityKey::unattributed()
}

/// Whether `event.model` describes the recorder (`event.actor` / `event.harness`)
/// rather than a delegated `--on-behalf-of` subject.
fn recorder_model_bound(event: &Event) -> bool {
    let Some(obo) = event
        .on_behalf_of
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return true;
    };
    if obo == event.actor {
        return true;
    }
    crate::coordinate::session_subject(obo).is_none()
        && matches!(
            event.model_provenance.model_source,
            Some(ModelSource::Resolved | ModelSource::Env)
        )
}

fn event_identity(event: &Event) -> IdentityKey {
    if let Some(obo) = event
        .on_behalf_of
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let flag_model = (event.model_provenance.model_source == Some(ModelSource::Flag))
            .then_some(event.model.as_deref())
            .flatten();
        return identity_from_subject(obo, flag_model);
    }
    if let (Some(harness), Some(model)) = (event.harness.as_deref(), event.model.as_deref()) {
        if let Some(coord) = canonical_coordinate(harness, model, event.session.as_deref()) {
            return IdentityKey::coordinate(coord);
        }
    }
    if let Some(coord) = canonical_coordinate_from_str(&event.actor, event.session.as_deref()) {
        return IdentityKey::coordinate(coord);
    }
    IdentityKey::unattributed()
}

/// `(harness, session_id)` when `value` names a harness session id (whether
/// bare `harness:<session>` or session-qualified `harness:<session>:model`).
fn session_key(value: &str) -> Option<(String, String)> {
    let (harness, session, _) = crate::coordinate::session_subject(value)?;
    is_harness_session_id(harness, session).then(|| (harness.to_string(), session.to_string()))
}

/// `(harness, session_id)` when `value` is a bare session identifier with no
/// explicit model segment (for example `codex:<uuid>`).
fn bare_session_key(value: &str) -> Option<(String, String)> {
    let (harness, session, None) = crate::coordinate::session_subject(value)? else {
        return None;
    };
    is_harness_session_id(harness, session).then(|| (harness.to_string(), session.to_string()))
}

/// `(harness, session_id)` for a `DebtIdentity`, checking its structured
/// `harness`/`session` fields as well as its `actor` and `on_behalf_of`.
fn debt_identity_session_key(id: &DebtIdentity) -> Option<(String, String)> {
    if let (Some(h), Some(s)) = (id.harness.as_deref(), id.session.as_deref()) {
        let h = h.trim();
        let s = s.trim();
        if !h.is_empty() && is_harness_session_id(h, s) {
            return Some((h.to_string(), s.to_string()));
        }
    }
    session_key(&id.actor).or_else(|| session_key(id.effective_actor()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionEstablished {
    Unique(String),
    Ambiguous,
}

fn tally_session_coordinate(
    map: &mut BTreeMap<(String, String), SessionEstablished>,
    key: (String, String),
    coord: &str,
) {
    map.entry(key)
        .and_modify(|slot| {
            if !matches!(slot, SessionEstablished::Unique(existing) if existing == coord) {
                *slot = SessionEstablished::Ambiguous;
            }
        })
        .or_insert_with(|| SessionEstablished::Unique(coord.to_string()));
}

fn tally_session_state(
    map: &mut BTreeMap<(String, String), SessionEstablished>,
    key: (String, String),
    state: SessionEstablished,
) {
    match state {
        SessionEstablished::Unique(coord) => tally_session_coordinate(map, key, &coord),
        SessionEstablished::Ambiguous => {
            map.insert(key, SessionEstablished::Ambiguous);
        }
    }
}

/// `(harness, session_id)` and canonical coordinate established by
/// `--on-behalf-of` (with optional explicit `--model` flag) when the
/// represented subject names a harness session — including labeled session
/// aliases like `codex:<uuid> (alias)` paired with `--model`.
fn represented_subject_session_coordinate(
    obo: Option<&str>,
    flag_model: Option<&str>,
) -> Option<((String, String), String)> {
    let obo_str = obo?;
    let key = session_key(obo_str)?;
    match identity_from_subject(obo_str, flag_model) {
        IdentityKey {
            kind: IdentityKind::Coordinate,
            identity,
        } => Some((key, identity)),
        _ => None,
    }
}

/// Per-change author evidence accumulated chronologically across patchsets so
/// every lookup runs in O(log K) without recursively re-evaluating prior
/// patchsets on long rebase chains.
#[derive(Default)]
struct ChangeAuthorHistory {
    /// Newest established canonical coordinate per exact contributor/actor key.
    by_exact: BTreeMap<String, String>,
    /// Newest established canonical coordinate per `(harness, session_id)`, or
    /// `Ambiguous` when a patchset established multiple distinct coordinates
    /// for the same session.
    by_session: BTreeMap<(String, String), SessionEstablished>,
    /// `(actor, coordinate)` pairs legitimately established on earlier patchsets.
    legit_actor_coords: BTreeSet<(String, String)>,
    /// `(actor, harness, model, session)` tuples recorded on earlier patchsets
    /// whose recorder was not model-bound (the model belonged to a delegated
    /// subject).
    unbound_recorders: BTreeSet<(String, String, String, Option<String>)>,
}

impl ChangeAuthorHistory {
    fn is_poisoned_inherited(&self, inherited: &DebtIdentity) -> bool {
        let (Some(h), Some(m)) = (inherited.harness.as_deref(), inherited.model.as_deref()) else {
            return false;
        };
        let Some(coord) = canonical_coordinate(h, m, inherited.session.as_deref()) else {
            return false;
        };
        let key = (
            inherited.actor.clone(),
            h.to_string(),
            m.to_string(),
            inherited.session.clone(),
        );
        self.unbound_recorders.contains(&key)
            && !self
                .legit_actor_coords
                .contains(&(inherited.actor.clone(), coord))
    }

    fn lookup(&self, contributor: &str) -> Option<String> {
        if let Some(coord) = self.by_exact.get(contributor) {
            return Some(coord.clone());
        }
        // Same-session inference applies only to bare session identifiers, and
        // never guesses when a prior patchset established multiple coordinates
        // for the same session.
        let key = bare_session_key(contributor)?;
        match self.by_session.get(&key) {
            Some(SessionEstablished::Unique(coord)) => Some(coord.clone()),
            Some(SessionEstablished::Ambiguous) | None => None,
        }
    }

    fn record_patchset(
        &mut self,
        established: &[(String, String)],
        extra_sessions: &BTreeMap<(String, String), SessionEstablished>,
    ) {
        let mut patchset_sessions: BTreeMap<(String, String), SessionEstablished> = BTreeMap::new();
        for (actor, coord) in established {
            self.by_exact.insert(actor.clone(), coord.clone());
            self.legit_actor_coords
                .insert((actor.clone(), coord.clone()));
            if let Some(key) = session_key(actor) {
                tally_session_coordinate(&mut patchset_sessions, key, coord);
            }
        }
        for (key, state) in extra_sessions {
            tally_session_state(&mut patchset_sessions, key.clone(), state.clone());
        }
        for (key, state) in patchset_sessions {
            if state == SessionEstablished::Ambiguous {
                self.by_exact
                    .retain(|exact, _| bare_session_key(exact).as_ref() != Some(&key));
            }
            self.by_session.insert(key, state);
        }
    }

    fn record_unbound_recorder(&mut self, event: &Event) {
        if recorder_model_bound(event) {
            return;
        }
        if let (Some(h), Some(m)) = (event.harness.as_deref(), event.model.as_deref()) {
            self.unbound_recorders.insert((
                event.actor.clone(),
                h.to_string(),
                m.to_string(),
                event.session.clone(),
            ));
        }
    }
}

/// Resolve one contributor on `event` from direct, exact, and explicit
/// current-patchset evidence (Steps 1-4), without consulting same-session
/// inference or prior-patchset history.
fn resolve_contributor_direct_coordinate(
    event: &Event,
    patchset: &crate::state::Patchset,
    contributor: &str,
    obo: Option<&str>,
    flag_model: Option<&str>,
    history: &ChangeAuthorHistory,
) -> Option<String> {
    // 1. Explicit coordinate carried directly by the contributor string
    //    (e.g. `codex:gpt-6.1-sol#xhigh` or `codex:<uuid>:gpt-probe#high`).
    if let Some(coord) = canonical_coordinate_from_str(contributor, None) {
        return Some(coord);
    }

    // 2. Exact match in retained `inherited_authors` (guarding against
    //    delegated models copied onto an un-bound earlier recorder).
    if let Some(inherited) = patchset
        .inherited_authors
        .iter()
        .find(|id| contributor == id.actor || contributor == id.effective_actor())
    {
        if !history.is_poisoned_inherited(inherited) {
            if let IdentityKey {
                kind: IdentityKind::Coordinate,
                identity,
            } = identity_from_debt_identity(inherited, false)
            {
                return Some(identity);
            }
        }
    }

    // 3. Exact `--on-behalf-of` subject match (including explicit `--model`
    //    flag on a bare session subject).
    if obo == Some(contributor) {
        if let IdentityKey {
            kind: IdentityKind::Coordinate,
            identity,
        } = identity_from_subject(contributor, flag_model)
        {
            return Some(identity);
        }
    }

    // 4. Exact recorder match. A delegated event can carry independent
    // recorder evidence alongside the represented worker's model.
    if contributor == patchset.actor {
        let model = if recorder_model_bound(event) {
            event.model.as_deref()
        } else {
            event.model_provenance.recorder_model.as_deref()
        };
        return canonical_coordinate(event.harness.as_deref()?, model?, event.session.as_deref());
    }

    None
}

/// Resolve a contributor without direct current-patchset evidence using
/// unified same-session inference (bare session names only) and then
/// prior-patchset `history`.
fn resolve_contributor_fallback_coordinate(
    contributor: &str,
    current_session_evidence: &BTreeMap<(String, String), SessionEstablished>,
    history: &ChangeAuthorHistory,
) -> Option<String> {
    // 5. Same-session inference for bare session names (`harness:<session>`)
    //    only, reading the unified current-patchset session evidence map
    //    (all direct contributor bindings, retained authors, and represented
    //    subject with optional `--model`). Competing coordinates on the
    //    current patchset mark this session ambiguous and block historical
    //    fallback.
    if let Some(bare_key) = bare_session_key(contributor) {
        match current_session_evidence.get(&bare_key) {
            Some(SessionEstablished::Unique(coord)) => return Some(coord.clone()),
            Some(SessionEstablished::Ambiguous) => return None,
            None => {}
        }
    }

    // 6. Prior-patchset history (exact match first, then bare-session match).
    history.lookup(contributor)
}

/// Distinct author identities for a `PatchsetAdded` event, resolved in a
/// single chronological pass using `history` and updating `history` with any
/// newly established coordinates or un-bound recorder observations.
fn patchset_identities(
    event: &Event,
    state: &ChangeState,
    history: &mut ChangeAuthorHistory,
    patchset_id: &str,
) -> Vec<IdentityKey> {
    let Some(patchset) = state.patchsets.iter().find(|ps| ps.id == patchset_id) else {
        let ident = event_identity(event);
        history.record_unbound_recorder(event);
        return vec![ident];
    };
    let obo = event
        .on_behalf_of
        .as_deref()
        .filter(|value| !value.trim().is_empty());
    let flag_model = (event.model_provenance.model_source == Some(ModelSource::Flag))
        .then_some(event.model.as_deref())
        .flatten();

    if patchset.contributors.is_empty() && patchset.inherited_authors.is_empty() {
        let mut ident = event_identity(event);
        if ident.kind == IdentityKind::Label {
            if let Some(coord) = history.lookup(&ident.identity) {
                ident = IdentityKey::coordinate(coord);
            }
        }
        if ident.kind == IdentityKind::Coordinate {
            let subject_key = obo.unwrap_or(&event.actor);
            history.record_patchset(
                &[(subject_key.to_string(), ident.identity.clone())],
                &BTreeMap::new(),
            );
        }
        history.record_unbound_recorder(event);
        return vec![ident];
    }

    let mut seen = BTreeSet::new();
    let mut newly_established: Vec<(String, String)> = Vec::new();
    let mut current_session_evidence: BTreeMap<(String, String), SessionEstablished> =
        BTreeMap::new();

    if !patchset.contributors.is_empty() {
        // Phase A: resolve direct/exact current-patchset bindings (Steps 1-4)
        // for every contributor and build the single unified per-session
        // evidence map for all sessions participating in this patchset's
        // contributors (direct contributor bindings, represented-subject
        // `--on-behalf-of` with optional `--model`, and non-poisoned retained
        // authors). Both same-session inference (Step 5) and history recording
        // consume this exact map so conflict detection never diverges and
        // non-contributors are never credited as authors.
        let mut contributor_sessions: BTreeSet<(String, String)> = BTreeSet::new();
        let mut direct_coords: Vec<Option<String>> =
            Vec::with_capacity(patchset.contributors.len());
        for contributor in &patchset.contributors {
            let direct = resolve_contributor_direct_coordinate(
                event,
                patchset,
                contributor,
                obo,
                flag_model,
                history,
            );
            if let Some(key) = session_key(contributor) {
                contributor_sessions.insert(key.clone());
                if let Some(ref coord) = direct {
                    tally_session_coordinate(&mut current_session_evidence, key, coord);
                }
            }
            direct_coords.push(direct);
        }
        if let Some((key, coord)) = represented_subject_session_coordinate(obo, flag_model) {
            if contributor_sessions.contains(&key) {
                tally_session_coordinate(&mut current_session_evidence, key, &coord);
            }
        }
        for inherited in &patchset.inherited_authors {
            if history.is_poisoned_inherited(inherited) {
                continue;
            }
            if let Some(key) = debt_identity_session_key(inherited) {
                if contributor_sessions.contains(&key) {
                    if let IdentityKey {
                        kind: IdentityKind::Coordinate,
                        identity,
                    } = identity_from_debt_identity(inherited, false)
                    {
                        tally_session_coordinate(&mut current_session_evidence, key, &identity);
                    }
                }
            }
        }

        // Phase B: apply direct coordinates or fall back to unified
        // same-session inference (Step 5) and prior-patchset history (Step 6).
        for (contributor, direct) in patchset.contributors.iter().zip(direct_coords) {
            let coord = direct.or_else(|| {
                resolve_contributor_fallback_coordinate(
                    contributor,
                    &current_session_evidence,
                    history,
                )
            });
            let ident = if let Some(coord) = coord {
                newly_established.push((contributor.clone(), coord.clone()));
                IdentityKey::coordinate(coord)
            } else if (contributor == &patchset.actor
                && patchset.on_behalf_of.is_none()
                && patchset.contributors.len() == 1)
                || contributor.trim().is_empty()
            {
                IdentityKey::unattributed()
            } else {
                IdentityKey::label(contributor)
            };
            seen.insert(ident);
        }
    } else {
        for author in &patchset.inherited_authors {
            let ident = if history.is_poisoned_inherited(author) {
                if let Some(coord) = history.lookup(&author.actor) {
                    IdentityKey::coordinate(coord)
                } else if author.actor.trim().is_empty() {
                    IdentityKey::unattributed()
                } else {
                    IdentityKey::label(&author.actor)
                }
            } else {
                let resolved = identity_from_debt_identity(author, true);
                if resolved.kind == IdentityKind::Label {
                    if let Some(coord) = history.lookup(&resolved.identity) {
                        IdentityKey::coordinate(coord)
                    } else {
                        resolved
                    }
                } else {
                    resolved
                }
            };
            if ident.kind == IdentityKind::Coordinate {
                newly_established.push((author.actor.clone(), ident.identity.clone()));
                if author.effective_actor() != author.actor {
                    newly_established
                        .push((author.effective_actor().to_string(), ident.identity.clone()));
                }
                if let Some(key) = debt_identity_session_key(author) {
                    tally_session_coordinate(&mut current_session_evidence, key, &ident.identity);
                }
            }
            seen.insert(ident);
        }
    }

    history.record_patchset(&newly_established, &current_session_evidence);
    history.record_unbound_recorder(event);

    if seen.is_empty() {
        vec![event_identity(event)]
    } else {
        seen.into_iter().collect()
    }
}

#[cfg(test)]
fn summarize_by_model(changes: &[(String, ChangeState, Vec<Event>)]) -> Vec<ModelStats> {
    summarize_by_model_windowed(changes, &StatsWindow::default())
}

fn summarize_by_model_windowed(
    changes: &[(String, ChangeState, Vec<Event>)],
    window: &StatsWindow,
) -> Vec<ModelStats> {
    #[derive(Default)]
    struct Row {
        changes: BTreeMap<String, (EndState, bool)>,
        patchsets: usize,
        rework_rounds: usize,
        verdicts: usize,
    }

    let mut rows: BTreeMap<IdentityKey, Row> = BTreeMap::new();
    for (change_id, state, events) in changes {
        let end_state = change_end_state(state);
        let rework = derive_rework(events);
        // Earliest CR timestamp per patchset, so windowed rework counts only
        // rounds whose opening CR falls inside the window.
        let mut first_cr_ts_by_ps: BTreeMap<&str, DateTime<Utc>> = BTreeMap::new();
        for event in events {
            if let Payload::VerdictRecorded {
                patchset_id,
                verdict: Verdict::ChangesRequested,
                ..
            } = &event.payload
            {
                first_cr_ts_by_ps
                    .entry(patchset_id.as_str())
                    .or_insert(event.created_at);
            }
        }
        // Who contributed each patchset, so a rework round lands on the
        // identity whose work opened it rather than on the reviewer.
        let mut patchset_subjects: BTreeMap<&str, Vec<IdentityKey>> = BTreeMap::new();
        let mut author_history = ChangeAuthorHistory::default();
        for event in events {
            let in_window = window.contains(event.created_at);
            match &event.payload {
                Payload::PatchsetAdded { patchset_id, .. } => {
                    let identities =
                        patchset_identities(event, state, &mut author_history, patchset_id);
                    if in_window {
                        for ident in &identities {
                            let row = rows.entry(ident.clone()).or_default();
                            row.changes
                                .entry(change_id.clone())
                                .or_insert((end_state, rework.first_pass_approval));
                            row.patchsets += 1;
                        }
                    }
                    patchset_subjects.insert(patchset_id.as_str(), identities);
                }
                Payload::VerdictRecorded { .. } | Payload::AuditVerdictRecorded { .. } => {
                    if in_window {
                        let ident = event_identity(event);
                        let row = rows.entry(ident).or_default();
                        row.changes
                            .entry(change_id.clone())
                            .or_insert((end_state, rework.first_pass_approval));
                        row.verdicts += 1;
                    }
                }
                _ => {
                    if in_window {
                        // Touching a change is any recorded contribution to it, so
                        // an identity that only filed findings or ran gates has a
                        // row rather than vanishing.
                        let ident = event_identity(event);
                        let row = rows.entry(ident).or_default();
                        row.changes
                            .entry(change_id.clone())
                            .or_insert((end_state, rework.first_pass_approval));
                    }
                }
            }
        }
        for patchset_id in rework.reworked_patchsets {
            if window.is_active()
                && !first_cr_ts_by_ps
                    .get(patchset_id.as_str())
                    .is_some_and(|ts| window.contains(*ts))
            {
                continue;
            }
            let subjects = patchset_subjects
                .get(patchset_id.as_str())
                .cloned()
                .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
            for ident in subjects {
                rows.entry(ident).or_default().rework_rounds += 1;
            }
        }
    }

    rows.into_iter()
        .map(|(key, row)| {
            let mut by_state = ChangesByState::default();
            let mut closed_out = 0usize;
            let mut first_pass_approved = 0usize;
            for &(end_state, first_pass) in row.changes.values() {
                match end_state {
                    EndState::Integrated => by_state.integrated += 1,
                    EndState::Abandoned => by_state.abandoned += 1,
                    EndState::Closed => by_state.closed += 1,
                    EndState::Superseded => by_state.superseded += 1,
                    EndState::Open => by_state.open += 1,
                }
                if end_state.is_closed_out() {
                    closed_out += 1;
                    if first_pass {
                        first_pass_approved += 1;
                    }
                }
            }
            let land_rate = Rate::new(
                by_state.integrated,
                by_state.integrated + by_state.abandoned,
            );
            let first_patchset_approval = Rate::new(first_pass_approved, closed_out);
            ModelStats {
                identity: key.identity,
                identity_kind: key.kind.as_str(),
                changes: row.changes.len(),
                changes_by_state: by_state,
                land_rate,
                first_patchset_approval,
                patchsets: row.patchsets,
                rework_rounds_caused: row.rework_rounds,
                verdicts: row.verdicts,
            }
        })
        .collect()
}

const BY_MODEL_IDENTITY_WIDTH: usize = 36;
const HISTORICAL_LABEL_SUFFIX: &str = " (historical label)";

/// Whether a `label` row in `arc stats --by-model` is a historical placeholder
/// or non-coordinate colon-form subject that could otherwise be mistaken for a
/// real `harness:model[#effort]` coordinate in text output.
fn is_historical_placeholder_label(identity: &str, identity_kind: &str) -> bool {
    if identity_kind != "label" {
        return false;
    }
    let trimmed = identity.trim();
    if trimmed.is_empty() || crate::coordinate::is_person(trimmed) {
        return false;
    }
    crate::coordinate::is_placeholder(trimmed) || trimmed.contains(':')
}

/// Format an identity cell for `arc stats --by-model` text output within
/// `width` characters. Historical placeholder labels reserve room for their
/// `(historical label)` marker before truncating the raw label, so a long
/// defective subject never loses its distinction from a real coordinate.
fn format_by_model_identity(identity: &str, identity_kind: &str, width: usize) -> String {
    if !is_historical_placeholder_label(identity, identity_kind) {
        return truncate(identity, width);
    }
    let suffix_len = HISTORICAL_LABEL_SUFFIX.chars().count();
    let head_width = width.saturating_sub(suffix_len);
    if head_width == 0 {
        return truncate(&format!("{identity}{HISTORICAL_LABEL_SUFFIX}"), width);
    }
    format!(
        "{}{HISTORICAL_LABEL_SUFFIX}",
        truncate(identity, head_width)
    )
}

fn format_rate(rate: &Rate) -> String {
    match rate.rate {
        Some(value) => format!("{:>5.1}% ({}/{})", value * 100.0, rate.count, rate.of),
        None => format!("   n/a ({}/{})", rate.count, rate.of),
    }
}

fn load_by_model_changes(
    store: &Store,
    change_ids: &[String],
) -> Result<Vec<(String, ChangeState, Vec<Event>)>> {
    let read = store.read()?;
    read.rewrites()?;
    let mut loaded = Vec::with_capacity(change_ids.len());
    for change_id in change_ids {
        let raw_events = read.events(change_id)?;
        let state = read.project(&raw_events)?;
        let events =
            crate::landing::with_derived(&raw_events, read.landings()?.derived_events(change_id));
        loaded.push((change_id.clone(), state, events));
    }
    Ok(loaded)
}

fn by_model(store: &Store, change_ids: &[String], json: bool, window: &StatsWindow) -> Result<()> {
    let loaded = load_by_model_changes(store, change_ids)?;

    let models = summarize_by_model_windowed(&loaded, window);

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&ByModelOutput {
                schema: BY_MODEL_SCHEMA,
                window: window
                    .is_active()
                    .then(|| window.echo("event-timestamp", "event-in-window")),
                models,
            })?
        );
        return Ok(());
    }
    println!(
        "{:<36} {:>7} {:>4} {:>4} {:>4} {:>4} {:>4} {:>16} {:>16} {:>4} {:>9} {:>8}",
        "identity",
        "changes",
        "int",
        "abnd",
        "clsd",
        "sup",
        "open",
        "land-rate",
        "first-pass",
        "ps",
        "caused-rw",
        "verdicts"
    );
    for model in &models {
        let s = &model.changes_by_state;
        println!(
            "{:<36} {:>7} {:>4} {:>4} {:>4} {:>4} {:>4} {:>16} {:>16} {:>4} {:>9} {:>8}",
            format_by_model_identity(
                &model.identity,
                model.identity_kind,
                BY_MODEL_IDENTITY_WIDTH,
            ),
            model.changes,
            s.integrated,
            s.abandoned,
            s.closed,
            s.superseded,
            s.open,
            format_rate(&model.land_rate),
            format_rate(&model.first_patchset_approval),
            model.patchsets,
            model.rework_rounds_caused,
            model.verdicts
        );
    }
    Ok(())
}

#[derive(Default)]
struct ReviewMetricsAccum {
    pre_integration: usize,
    audits: usize,
    approved: usize,
    changes_requested: usize,
    comment_only: usize,
    rounds_opened: usize,
    rounds_per_change: Vec<u64>,
    inline_findings: usize,
    standalone_findings: usize,
    blocking_findings: usize,
    severity: BTreeMap<&'static str, usize>,
    causes: BTreeMap<&'static str, usize>,
    resolved: usize,
    obsolete: usize,
    accepted_risk: usize,
    deferred: usize,
    disputed: usize,
    contested: usize,
    undisposed: usize,
    growth_n: usize,
    growth_unavailable: usize,
    growth_factors: Vec<f64>,
    growth_added_lines: Vec<i64>,
}

#[derive(Clone, Copy)]
enum FindingDispositionBucket {
    Resolved,
    Obsolete,
    AcceptedRisk,
    Deferred,
    Disputed,
    Contested,
    Undisposed,
}

impl ReviewMetricsAccum {
    fn tally_verdict(&mut self, verdict: Verdict, causes: &[ReviewCause], is_audit: bool) {
        if is_audit {
            self.audits += 1;
        } else {
            self.pre_integration += 1;
        }
        match verdict {
            Verdict::Approved => self.approved += 1,
            Verdict::ChangesRequested => {
                self.changes_requested += 1;
                if causes.is_empty() {
                    *self.causes.entry("unspecified").or_default() += 1;
                } else {
                    for cause in causes {
                        *self.causes.entry(review_cause_name(*cause)).or_default() += 1;
                    }
                }
            }
            Verdict::CommentOnly => self.comment_only += 1,
        }
    }

    fn tally_finding(
        &mut self,
        inline: bool,
        blocking: bool,
        severity: Severity,
        disposition: FindingDispositionBucket,
    ) {
        if inline {
            self.inline_findings += 1;
        } else {
            self.standalone_findings += 1;
        }
        if blocking {
            self.blocking_findings += 1;
        }
        *self.severity.entry(severity_name(severity)).or_default() += 1;
        match disposition {
            FindingDispositionBucket::Resolved => self.resolved += 1,
            FindingDispositionBucket::Obsolete => self.obsolete += 1,
            FindingDispositionBucket::AcceptedRisk => self.accepted_risk += 1,
            FindingDispositionBucket::Deferred => self.deferred += 1,
            FindingDispositionBucket::Disputed => self.disputed += 1,
            FindingDispositionBucket::Contested => self.contested += 1,
            FindingDispositionBucket::Undisposed => self.undisposed += 1,
        }
    }

    fn tally_change_rounds(&mut self, distinct_cr_patchsets: usize) {
        if distinct_cr_patchsets > 0 {
            self.rounds_opened += distinct_cr_patchsets;
            self.rounds_per_change.push(distinct_cr_patchsets as u64);
        }
    }

    fn build_verdicts(&self) -> VerdictCounts {
        let total = self.approved + self.changes_requested + self.comment_only;
        VerdictCounts {
            total,
            pre_integration: self.pre_integration,
            audits: self.audits,
            approved: self.approved,
            changes_requested: self.changes_requested,
            comment_only: self.comment_only,
            changes_requested_rate: Rate::new(self.changes_requested, total),
        }
    }

    fn build_findings(&self, total_verdicts: usize) -> ReviewFindingsCounts {
        let total = self.inline_findings + self.standalone_findings;
        let inline_findings_per_verdict =
            (total_verdicts > 0).then(|| self.inline_findings as f64 / total_verdicts as f64);
        let attributed_findings_to_verdicts_ratio =
            (total_verdicts > 0).then(|| total as f64 / total_verdicts as f64);
        ReviewFindingsCounts {
            inline: self.inline_findings,
            standalone: self.standalone_findings,
            total,
            blocking: self.blocking_findings,
            by_severity: self.severity.clone(),
            verdict_causes: self.causes.clone(),
            inline_findings_per_verdict,
            attributed_findings_to_verdicts_ratio,
        }
    }

    fn build_dispositions(&self) -> ReviewDispositionCounts {
        let disposed =
            self.resolved + self.obsolete + self.accepted_risk + self.deferred + self.disputed;
        let pushback = self.obsolete + self.accepted_risk + self.disputed;
        ReviewDispositionCounts {
            resolved: self.resolved,
            obsolete: self.obsolete,
            accepted_risk: self.accepted_risk,
            deferred: self.deferred,
            disputed: self.disputed,
            contested: self.contested,
            undisposed: self.undisposed,
            still_open: self.undisposed + self.disputed + self.contested,
            recorded_pushback_share: Rate::new(pushback, disposed),
        }
    }

    fn build_rounds_percentiles(&self) -> Option<CountPercentiles> {
        if self.rounds_per_change.is_empty() {
            return None;
        }
        let mut sorted = self.rounds_per_change.clone();
        sorted.sort_unstable();
        Some(CountPercentiles {
            n: sorted.len(),
            median: nearest_rank(&sorted, 0.5),
            p90: nearest_rank(&sorted, 0.9),
        })
    }

    fn build_growth(&self) -> PostFirstCrGrowth {
        let (median_factor, p90_factor) = if self.growth_factors.is_empty() {
            (None, None)
        } else {
            let mut sorted = self.growth_factors.clone();
            sorted.sort_by(f64::total_cmp);
            (
                Some(nearest_rank_f64(&sorted, 0.5)),
                Some(nearest_rank_f64(&sorted, 0.9)),
            )
        };
        let (median_added_lines, p90_added_lines) = if self.growth_added_lines.is_empty() {
            (None, None)
        } else {
            let mut sorted = self.growth_added_lines.clone();
            sorted.sort_unstable();
            (
                Some(nearest_rank_i64(&sorted, 0.5)),
                Some(nearest_rank_i64(&sorted, 0.9)),
            )
        };
        PostFirstCrGrowth {
            n: self.growth_n,
            growth_unavailable: self.growth_unavailable,
            median_factor,
            p90_factor,
            median_added_lines,
            p90_added_lines,
        }
    }
}

fn nearest_rank_f64(sorted: &[f64], quantile: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let index = ((quantile * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

fn nearest_rank_i64(sorted: &[i64], quantile: f64) -> i64 {
    debug_assert!(!sorted.is_empty());
    let index = ((quantile * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

fn disposition_bucket_in_window(
    finding: Option<&crate::state::FindingState>,
    event_ts: &BTreeMap<&str, DateTime<Utc>>,
    window: &StatsWindow,
) -> FindingDispositionBucket {
    let Some(finding) = finding else {
        return FindingDispositionBucket::Undisposed;
    };
    let pick_tips = |entries: &[crate::state::DispositionEntry]| -> Vec<DispositionStatus> {
        let filtered: Vec<&crate::state::DispositionEntry> = entries
            .iter()
            .filter(|entry| {
                entry.gating_eligible
                    && event_ts
                        .get(entry.event_id.as_str())
                        .is_some_and(|ts| window.contains(*ts))
            })
            .collect();
        if filtered.is_empty() {
            return Vec::new();
        }
        let superseded: BTreeSet<&str> = filtered
            .iter()
            .flat_map(|entry| entry.supersedes.iter().map(String::as_str))
            .collect();
        let has_relations = filtered.iter().any(|entry| !entry.supersedes.is_empty());
        if !has_relations {
            return filtered
                .last()
                .map(|entry| entry.status)
                .into_iter()
                .collect();
        }
        filtered
            .into_iter()
            .filter(|entry| !superseded.contains(entry.event_id.as_str()))
            .map(|entry| entry.status)
            .collect()
    };
    let tips = {
        let after = pick_tips(&finding.after_integration);
        if after.is_empty() {
            pick_tips(&finding.dispositions)
        } else {
            after
        }
    };
    match tips.as_slice() {
        [] => FindingDispositionBucket::Undisposed,
        [DispositionStatus::Resolved] => FindingDispositionBucket::Resolved,
        [DispositionStatus::Obsolete] => FindingDispositionBucket::Obsolete,
        [DispositionStatus::AcceptedRisk] => FindingDispositionBucket::AcceptedRisk,
        [DispositionStatus::Deferred] => FindingDispositionBucket::Deferred,
        [DispositionStatus::Disputed] => FindingDispositionBucket::Disputed,
        _ => FindingDispositionBucket::Contested,
    }
}

fn summarize_reviews(
    changes: &[(String, ChangeState, Vec<Event>)],
    window: &StatsWindow,
) -> (Vec<ReviewPairStats>, Vec<ReviewerSubtotalStats>) {
    let mut pair_rows: BTreeMap<(IdentityKey, IdentityKey), ReviewMetricsAccum> = BTreeMap::new();
    let mut reviewer_rows: BTreeMap<IdentityKey, ReviewMetricsAccum> = BTreeMap::new();

    for (_, state, events) in changes {
        let event_ts: BTreeMap<&str, DateTime<Utc>> = events
            .iter()
            .map(|event| (event.event_id.as_str(), event.created_at))
            .collect();

        // Chronological author attribution across all patchsets of the change.
        let mut patchset_subjects: BTreeMap<&str, Vec<IdentityKey>> = BTreeMap::new();
        let mut author_history = ChangeAuthorHistory::default();
        for event in events {
            if let Payload::PatchsetAdded { patchset_id, .. } = &event.payload {
                let identities =
                    patchset_identities(event, state, &mut author_history, patchset_id);
                patchset_subjects.insert(patchset_id.as_str(), identities);
            }
        }
        let default_authors: Vec<IdentityKey> = state
            .latest_patchset()
            .and_then(|ps| patchset_subjects.get(ps.id.as_str()))
            .cloned()
            .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
        let shipped_authors: Vec<IdentityKey> = state
            .closure
            .as_ref()
            .and_then(|closure| closure.source_patchset_id.as_deref())
            .and_then(|ps_id| patchset_subjects.get(ps_id))
            .cloned()
            .unwrap_or_else(|| default_authors.clone());
        let authors_for_revision = |revision: &str| -> Vec<IdentityKey> {
            state
                .patchsets
                .iter()
                .rev()
                .find(|ps| ps.head == revision)
                .and_then(|ps| patchset_subjects.get(ps.id.as_str()))
                .cloned()
                .unwrap_or_else(|| shipped_authors.clone())
        };

        // 1. Event-level verdicts, inline findings, and standalone findings
        //    (filtered by each event's own timestamp).
        for event in events {
            if !window.contains(event.created_at) {
                continue;
            }
            match &event.payload {
                Payload::VerdictRecorded {
                    patchset_id,
                    verdict,
                    causes,
                    findings,
                    ..
                } => {
                    let reviewer = event_identity(event);
                    let authors = patchset_subjects
                        .get(patchset_id.as_str())
                        .cloned()
                        .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
                    let sub = reviewer_rows.entry(reviewer.clone()).or_default();
                    sub.tally_verdict(*verdict, causes, false);
                    for inline in findings {
                        let disp = disposition_bucket_in_window(
                            state.findings.get(&inline.finding_id),
                            &event_ts,
                            window,
                        );
                        sub.tally_finding(true, inline.blocking, inline.severity, disp);
                    }
                    for author in authors {
                        let pair = pair_rows.entry((reviewer.clone(), author)).or_default();
                        pair.tally_verdict(*verdict, causes, false);
                        for inline in findings {
                            let disp = disposition_bucket_in_window(
                                state.findings.get(&inline.finding_id),
                                &event_ts,
                                window,
                            );
                            pair.tally_finding(true, inline.blocking, inline.severity, disp);
                        }
                    }
                }
                Payload::AuditVerdictRecorded {
                    revision,
                    verdict,
                    findings,
                    ..
                } => {
                    let reviewer = event_identity(event);
                    let authors = authors_for_revision(revision);
                    let sub = reviewer_rows.entry(reviewer.clone()).or_default();
                    sub.tally_verdict(*verdict, &[], true);
                    for inline in findings {
                        let disp = disposition_bucket_in_window(
                            state.audit_findings.get(&inline.finding_id),
                            &event_ts,
                            window,
                        );
                        sub.tally_finding(true, inline.blocking, inline.severity, disp);
                    }
                    for author in authors {
                        let pair = pair_rows.entry((reviewer.clone(), author)).or_default();
                        pair.tally_verdict(*verdict, &[], true);
                        for inline in findings {
                            let disp = disposition_bucket_in_window(
                                state.audit_findings.get(&inline.finding_id),
                                &event_ts,
                                window,
                            );
                            pair.tally_finding(true, inline.blocking, inline.severity, disp);
                        }
                    }
                }
                Payload::FindingAdded {
                    finding_id,
                    blocking,
                    severity,
                    patchset_id,
                    ..
                } => {
                    // Standalone findings have no verdict link and credit their
                    // own event actor (never heuristically joined to a verdict).
                    let subject = event_identity(event);
                    let authors = patchset_id
                        .as_deref()
                        .and_then(|id| patchset_subjects.get(id))
                        .cloned()
                        .unwrap_or_else(|| default_authors.clone());
                    let disp = disposition_bucket_in_window(
                        state.findings.get(finding_id),
                        &event_ts,
                        window,
                    );
                    reviewer_rows
                        .entry(subject.clone())
                        .or_default()
                        .tally_finding(false, *blocking, *severity, disp);
                    for author in authors {
                        pair_rows
                            .entry((subject.clone(), author))
                            .or_default()
                            .tally_finding(false, *blocking, *severity, disp);
                    }
                }
                Payload::AuditFindingAdded {
                    finding_id,
                    blocking,
                    severity,
                    ..
                } => {
                    let subject = event_identity(event);
                    let disp = disposition_bucket_in_window(
                        state.audit_findings.get(finding_id),
                        &event_ts,
                        window,
                    );
                    reviewer_rows
                        .entry(subject.clone())
                        .or_default()
                        .tally_finding(false, *blocking, *severity, disp);
                    for author in &shipped_authors {
                        pair_rows
                            .entry((subject.clone(), author.clone()))
                            .or_default()
                            .tally_finding(false, *blocking, *severity, disp);
                    }
                }
                _ => {}
            }
        }

        // 2. Change-level rounds opened and post-first-CR growth, filtered by
        //    the change's earliest eligible `changes-requested` verdict time.
        let first_cr_event = events.iter().find(|event| {
            matches!(
                &event.payload,
                Payload::VerdictRecorded {
                    verdict: Verdict::ChangesRequested,
                    ..
                }
            ) && state.review_eligible(&event.event_id, &event.repository_id)
        });
        if let Some(first_cr) = first_cr_event.filter(|event| window.contains(event.created_at)) {
            let mut reviewer_cr_ps: BTreeMap<IdentityKey, BTreeSet<&str>> = BTreeMap::new();
            let mut pair_cr_ps: BTreeMap<(IdentityKey, IdentityKey), BTreeSet<&str>> =
                BTreeMap::new();
            for event in events {
                if let Payload::VerdictRecorded {
                    patchset_id,
                    verdict: Verdict::ChangesRequested,
                    ..
                } = &event.payload
                {
                    if !state.review_eligible(&event.event_id, &event.repository_id) {
                        continue;
                    }
                    let reviewer = event_identity(event);
                    reviewer_cr_ps
                        .entry(reviewer.clone())
                        .or_default()
                        .insert(patchset_id.as_str());
                    let authors = patchset_subjects
                        .get(patchset_id.as_str())
                        .cloned()
                        .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
                    for author in authors {
                        pair_cr_ps
                            .entry((reviewer.clone(), author))
                            .or_default()
                            .insert(patchset_id.as_str());
                    }
                }
            }
            for (reviewer, ps_set) in reviewer_cr_ps {
                reviewer_rows
                    .entry(reviewer)
                    .or_default()
                    .tally_change_rounds(ps_set.len());
            }
            for (pair_key, ps_set) in pair_cr_ps {
                pair_rows
                    .entry(pair_key)
                    .or_default()
                    .tally_change_rounds(ps_set.len());
            }

            // Post-first-CR growth: strictly `FootprintLookup::RecordedOnly`
            // (zero Git forks); legacy changes without recorded footprints
            // count in `growth_unavailable`.
            if let Payload::VerdictRecorded { patchset_id, .. } = &first_cr.payload {
                let first_reviewer = event_identity(first_cr);
                let first_authors = patchset_subjects
                    .get(patchset_id.as_str())
                    .cloned()
                    .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
                let lookup = crate::scope_drift::FootprintLookup::RecordedOnly;
                let base_fp = state
                    .patchsets
                    .iter()
                    .find(|ps| ps.id == *patchset_id)
                    .and_then(|ps| crate::scope_drift::resolve_footprint(ps, lookup));
                let latest_fp = state
                    .latest_patchset()
                    .and_then(|ps| crate::scope_drift::resolve_footprint(ps, lookup));
                for author in first_authors {
                    let pair = pair_rows
                        .entry((first_reviewer.clone(), author))
                        .or_default();
                    match (base_fp.as_ref(), latest_fp.as_ref()) {
                        (Some(base), Some(latest)) => {
                            let base_lines = base.total_lines();
                            let latest_lines = latest.total_lines();
                            let added = (latest_lines as i128 - base_lines as i128)
                                .clamp(i64::MIN as i128, i64::MAX as i128)
                                as i64;
                            pair.growth_n += 1;
                            pair.growth_added_lines.push(added);
                            if base_lines > 0 {
                                pair.growth_factors
                                    .push(latest_lines as f64 / base_lines as f64);
                            }
                        }
                        _ => {
                            pair.growth_unavailable += 1;
                        }
                    }
                }
            }
        }
    }

    let mut pairs: Vec<ReviewPairStats> = pair_rows
        .into_iter()
        .map(|((reviewer, author), acc)| {
            let verdicts = acc.build_verdicts();
            let findings = acc.build_findings(verdicts.total);
            let dispositions = acc.build_dispositions();
            let rounds_per_change = acc.build_rounds_percentiles();
            let post_first_cr_growth = acc.build_growth();
            ReviewPairStats {
                reviewer: reviewer.identity,
                reviewer_kind: reviewer.kind.as_str(),
                author: author.identity,
                author_kind: author.kind.as_str(),
                verdicts,
                rounds_opened: acc.rounds_opened,
                changes_with_cr: acc.rounds_per_change.len(),
                rounds_per_change,
                findings,
                dispositions,
                post_first_cr_growth,
            }
        })
        .collect();
    // Strict lexical ordering by `(reviewer, author)`: never sort by a metric.
    pairs.sort_by(|a, b| (&a.reviewer, &a.author).cmp(&(&b.reviewer, &b.author)));

    let mut reviewers: Vec<ReviewerSubtotalStats> = reviewer_rows
        .into_iter()
        .map(|(reviewer, acc)| {
            let verdicts = acc.build_verdicts();
            let findings = acc.build_findings(verdicts.total);
            let dispositions = acc.build_dispositions();
            let rounds_per_change = acc.build_rounds_percentiles();
            ReviewerSubtotalStats {
                reviewer: reviewer.identity,
                reviewer_kind: reviewer.kind.as_str(),
                verdicts,
                rounds_opened: acc.rounds_opened,
                changes_with_cr: acc.rounds_per_change.len(),
                rounds_per_change,
                findings,
                dispositions,
            }
        })
        .collect();
    reviewers.sort_by(|a, b| a.reviewer.cmp(&b.reviewer));

    (pairs, reviewers)
}

fn format_growth(g: &PostFirstCrGrowth) -> String {
    let core = match (g.median_factor, g.p90_factor, g.median_added_lines) {
        (Some(med), Some(p90), Some(add)) => {
            format!("{med:.2}x/{p90:.2}x ({add:+}L, n={})", g.n)
        }
        (_, _, Some(add)) => format!("n/a ({add:+}L, n={})", g.n),
        _ => format!("n/a (n={})", g.n),
    };
    if g.growth_unavailable > 0 {
        format!("{core}, unavail={}", g.growth_unavailable)
    } else {
        core
    }
}

fn reviews_stats(
    store: &Store,
    change_ids: &[String],
    json: bool,
    window: &StatsWindow,
) -> Result<()> {
    let read = store.read()?;
    read.rewrites()?;
    let mut loaded = Vec::with_capacity(change_ids.len());
    for change_id in change_ids {
        let events = read.events(change_id)?;
        let mut state = read.project(&events)?;
        crate::replica::localize_change(&store.repository_id, &events, &mut state);
        loaded.push((change_id.clone(), state, events));
    }

    let (pairs, reviewers) = summarize_reviews(&loaded, window);
    let window_echo = window.echo("event-timestamp", "first-eligible-cr-timestamp");

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&ReviewsOutput {
                schema: REVIEWS_SCHEMA,
                note: REVIEWS_HONESTY_NOTE,
                window: window_echo,
                pairs,
                reviewers,
            })?
        );
        return Ok(());
    }

    if window.is_active() {
        let since = window
            .since
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "start".into());
        let until = window
            .until
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "now".into());
        println!(
            "window: {since} .. {until} (events: event-timestamp; change rounds/growth: first-eligible-cr-timestamp)"
        );
    }
    println!("Reviewers (lexical order; subtotals omit pair-level growth):");
    println!(
        "{:<34} {:>5} {:>16} {:>6} {:>11} {:>4} {:>16} {:>4} {:>4}",
        "reviewer", "verd", "cr-rate", "rounds", "find(i+s)", "blk", "pushback", "def", "open"
    );
    for row in &reviewers {
        println!(
            "{:<34} {:>5} {:>16} {:>6} {:>11} {:>4} {:>16} {:>4} {:>4}",
            truncate(&row.reviewer, 34),
            row.verdicts.total,
            format_rate(&row.verdicts.changes_requested_rate),
            row.rounds_opened,
            format!("{}+{}", row.findings.inline, row.findings.standalone),
            row.findings.blocking,
            format_rate(&row.dispositions.recorded_pushback_share),
            row.dispositions.deferred,
            row.dispositions.still_open,
        );
    }

    println!("\nPairs (reviewer × author, lexical order):");
    println!(
        "{:<30} {:<30} {:>5} {:>16} {:>6} {:>9} {:>16} {:>4} post-cr-growth(med/p90)",
        "reviewer", "author", "verd", "cr-rate", "rounds", "find(i+s)", "pushback", "def",
    );
    for row in &pairs {
        println!(
            "{:<30} {:<30} {:>5} {:>16} {:>6} {:>9} {:>16} {:>4} {}",
            truncate(&row.reviewer, 30),
            truncate(&row.author, 30),
            row.verdicts.total,
            format_rate(&row.verdicts.changes_requested_rate),
            row.rounds_opened,
            format!("{}+{}", row.findings.inline, row.findings.standalone),
            format_rate(&row.dispositions.recorded_pushback_share),
            row.dispositions.deferred,
            format_growth(&row.post_first_cr_growth),
        );
    }
    println!("\nNote: {REVIEWS_HONESTY_NOTE}");
    Ok(())
}

/// A count and the population it was counted in, so a reader sees a rate and
/// what it is a rate of.
#[derive(Serialize, Default, Clone, Copy)]
struct Ratio {
    count: usize,
    of: usize,
}

impl Ratio {
    fn tally(&mut self, hit: bool) {
        self.of += 1;
        self.count += usize::from(hit);
    }
}

impl std::fmt::Display for Ratio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} of {}", self.count, self.of)
    }
}

/// Passing non-probe gate evidence, by where its falsification came from.
#[derive(Serialize, Default)]
struct FalsificationProvenance {
    /// Of passes: carries a declared `falsification`.
    declared: Ratio,
    /// Of passes: carries `falsification_inferred` and no declaration.
    inferred: Ratio,
    /// Of passes: carries neither.
    none: Ratio,
    /// Of `none`: an earlier failure of the same check on the same change
    /// precedes it, so the inference rule would name one. These passes were
    /// recorded before arc derived the inference.
    none_after_failure: Ratio,
}

/// Patchset journal links, split by whether the change was opened from a
/// journal artifact.
#[derive(Serialize, Default)]
struct JournalRefProvenance {
    /// Of all patchsets: carries at least one `journal_refs` entry.
    patchsets_with_refs: Ratio,
    /// Of patchsets on changes opened from a journal artifact.
    opened_from_journal: Ratio,
    /// Of patchsets on changes opened without one.
    opened_without_journal: Ratio,
    /// Of all references on those patchsets, by the recorded `via`;
    /// `unrecorded` for links written before arc named their source.
    via: BTreeMap<&'static str, Ratio>,
}

#[derive(Serialize, Default)]
struct BriefProvenance {
    /// Of all brief versions: carries a `plan_ref`.
    versions_with_plan_ref: Ratio,
    /// Of selected changes: the in-force brief carries a `plan_ref`.
    changes_with_plan_ref: Ratio,
}

#[derive(Serialize)]
struct ProvenanceOutput {
    schema: &'static str,
    changes: usize,
    falsification: FalsificationProvenance,
    journal_refs: JournalRefProvenance,
    /// Of integrated changes: at least one kept fact of kind `rejected`.
    rejected_alternatives: Ratio,
    briefs: BriefProvenance,
    /// Of kept facts: cites at least one event.
    cited_kept_facts: Ratio,
    /// Of selected changes: at least one read record on the change's ledger.
    changes_with_reads: Ratio,
}

const VIA_UNRECORDED: &str = "unrecorded";

fn via_name(via: Option<JournalRefVia>) -> &'static str {
    via.map_or(VIA_UNRECORDED, JournalRefVia::as_str)
}

fn provenance(store: &Store, change_ids: &[String], json: bool) -> Result<()> {
    let read = store.read()?;
    read.rewrites()?;
    let mut falsification = FalsificationProvenance::default();
    let mut journal_refs = JournalRefProvenance::default();
    let mut via_counts: BTreeMap<&'static str, usize> = [
        JournalRefVia::Begin,
        JournalRefVia::Brief,
        JournalRefVia::Flag,
    ]
    .into_iter()
    .map(|via| (via.as_str(), 0))
    .chain([(VIA_UNRECORDED, 0)])
    .collect();
    let mut rejected_alternatives = Ratio::default();
    let mut briefs = BriefProvenance::default();
    let mut cited_kept_facts = Ratio::default();
    let mut changes_with_reads = Ratio::default();

    let mut passes = 0;
    let mut none_after_failure = 0;
    for change_id in change_ids {
        let events = read.events(change_id)?;
        let state = read.project(&events)?;

        for (index, entry) in state.verifications.iter().enumerate() {
            if entry.result != VerifyResult::Pass || entry.probe.is_some() {
                continue;
            }
            passes += 1;
            if entry.falsification.is_some() {
                falsification.declared.count += 1;
            } else if entry.falsification_inferred.is_some() {
                falsification.inferred.count += 1;
            } else {
                falsification.none.count += 1;
                let prior = &state.verifications[..index];
                if state::infer_falsification(prior, entry.gate.as_deref(), &entry.command)
                    .is_some()
                {
                    none_after_failure += 1;
                }
            }
        }

        let from_journal = state.journal_ref.is_some();
        for patchset in &state.patchsets {
            let linked = !patchset.journal_refs.is_empty();
            journal_refs.patchsets_with_refs.tally(linked);
            if from_journal {
                journal_refs.opened_from_journal.tally(linked);
            } else {
                journal_refs.opened_without_journal.tally(linked);
            }
            for reference in &patchset.journal_refs {
                *via_counts.entry(via_name(reference.via)).or_default() += 1;
            }
        }

        let integrated = state
            .closure
            .as_ref()
            .is_some_and(|closure| closure.outcome == Closure::Integrated);
        if integrated {
            rejected_alternatives.tally(
                state
                    .kept
                    .iter()
                    .any(|fact| fact.kind == KeptKind::Rejected),
            );
        }

        for brief in &state.briefs {
            briefs
                .versions_with_plan_ref
                .tally(brief.plan_ref.is_some());
        }
        briefs.changes_with_plan_ref.tally(
            state
                .latest_brief()
                .is_some_and(|brief| brief.plan_ref.is_some()),
        );

        for fact in &state.kept {
            cited_kept_facts.tally(!fact.cites.is_empty());
        }

        changes_with_reads.tally(
            events
                .iter()
                .any(|event| matches!(event.payload, Payload::ContextRead { .. })),
        );
    }

    for ratio in [
        &mut falsification.declared,
        &mut falsification.inferred,
        &mut falsification.none,
    ] {
        ratio.of = passes;
    }
    falsification.none_after_failure = Ratio {
        count: none_after_failure,
        of: falsification.none.count,
    };
    let references: usize = via_counts.values().sum();
    journal_refs.via = via_counts
        .into_iter()
        .map(|(via, count)| {
            (
                via,
                Ratio {
                    count,
                    of: references,
                },
            )
        })
        .collect();

    let output = ProvenanceOutput {
        schema: "arc-stats-provenance/1",
        changes: change_ids.len(),
        falsification,
        journal_refs,
        rejected_alternatives,
        briefs,
        cited_kept_facts,
        changes_with_reads,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(());
    }
    let f = &output.falsification;
    println!(
        "falsification: {} passes; declared {}, inferred {}, none {} ({} after an earlier failure)",
        passes, f.declared.count, f.inferred.count, f.none.count, f.none_after_failure.count
    );
    let j = &output.journal_refs;
    let via = j
        .via
        .iter()
        .map(|(via, ratio)| format!("{via} {}", ratio.count))
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "journal refs: {} patchsets carry one; opened from journal {}, opened without {}; {} references: {}",
        j.patchsets_with_refs, j.opened_from_journal, j.opened_without_journal, references, via
    );
    println!(
        "rejected alternatives: {} integrated changes",
        output.rejected_alternatives
    );
    println!(
        "plan-linked briefs: {} versions, {} changes in force",
        output.briefs.versions_with_plan_ref, output.briefs.changes_with_plan_ref
    );
    println!("cited kept facts: {}", output.cited_kept_facts);
    println!("changes with read records: {}", output.changes_with_reads);
    Ok(())
}

/// One landing: the integrated patchset's recording, or the start of the
/// `arc rebase` that recorded it, to the integration event.
///
/// The phases partition that window. `rebase` runs from the recorded rebase
/// start to the patchset. `gates` is the union of the arc-observed gate runs
/// recorded after the patchset, each run spanning its `run_ms` (or legacy
/// `duration_ms`) back from its own event, so concurrent runs count once.
/// `integration` runs from the
/// recorded start of `arc land`, or without one from the last event
/// before the integration event, to that event. `waiting` is the rest. A
/// reuse runs nothing and takes no time.
#[derive(Serialize, Debug, PartialEq)]
struct Landing {
    change_id: String,
    slug: String,
    patchset_id: String,
    /// The `patchset-added` event that opens the window.
    start_event_id: String,
    /// The final integration event, which closes it.
    integration_event_id: String,
    /// The opening patchset's base differs from the base recorded before it.
    rebased: bool,
    /// The pool slot whose kept checkout the change used, when it leased
    /// one before its integration; null for an ordinary checkout.
    slot: Option<String>,
    round_trip_seconds: u64,
    /// Null unless the opening patchset records when its `arc rebase`
    /// started.
    rebase_seconds: Option<u64>,
    gate_seconds: u64,
    waiting_seconds: u64,
    integration_seconds: u64,
    /// `recorded` when the integration event records when `arc land`
    /// started; `last-event` when the phase opens at the last event before it.
    integration_start: &'static str,
    /// Each gate's own observed run time inside the window, keyed by gate
    /// name, or by command for an unnamed run. Concurrent runs overlap, so
    /// these may sum above `gate_seconds`.
    gates: BTreeMap<String, u64>,
    gate_runs: usize,
    /// `verification-reused` events inside the window. Counted, never timed.
    reused: usize,
    /// The longest of gates, waiting, integration and rebase; the first on a
    /// tie.
    dominant_phase: &'static str,
    /// Shared landing attempt when this closure came from `landing-completed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    landing_attempt: Option<String>,
    /// Monotonic landing stage timings recorded at closure; absent on legacy
    /// closures or unrecorded landings.
    #[serde(skip_serializing_if = "Option::is_none")]
    stage_timings: Option<crate::verification_timing::LandingStageTimings>,
    /// Sum of executed gate command wall times (`run_ms`) inside the window,
    /// present only when every executed run in the window recorded `run_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    gate_wall_ms: Option<u64>,
    /// Sum of executed gate tree CPU times inside the window, present only
    /// when every executed run in the window recorded CPU usage.
    #[serde(skip_serializing_if = "Option::is_none")]
    gate_cpu_ms: Option<u64>,
    /// Sum of executed gate preparation times (`prepare_ms`) inside the window,
    /// present only when every executed run in the window recorded `prepare_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    prepare_ms: Option<u64>,
}

#[derive(Serialize)]
struct SlowLanding {
    change_id: String,
    round_trip_seconds: u64,
    dominant_phase: &'static str,
}

#[derive(Serialize, Default)]
struct RoundTripGateCoverage {
    executed_runs: usize,
    legacy_duration_samples: usize,
    excluded: super::gate_reports::distributions::ExcludedCounts,
    wall: super::gate_reports::distributions::MetricDistribution,
    cpu: super::gate_reports::distributions::MetricDistribution,
    prepare_cold: super::gate_reports::distributions::MetricDistribution,
    prepare_warm: super::gate_reports::distributions::MetricDistribution,
}

#[derive(Serialize)]
struct RoundTripAggregate {
    landings: usize,
    /// Lower median of `round_trip_seconds`; absent with no landings.
    median_seconds: Option<u64>,
    /// Nearest-rank p90 of `round_trip_seconds`; absent with no landings.
    p90_seconds: Option<u64>,
    worst_seconds: Option<u64>,
    excluded_by_window: usize,
    excluded_unintegrated: usize,
    /// The five longest landings, longest first.
    slowest: Vec<SlowLanding>,
    /// Deduplicated landing-stage distributions (multi-member atomic landings
    /// counted once) with cold vs warm checkout breakdown.
    stages: super::gate_reports::distributions::StageDistributions,
    /// Executed gate wall, CPU, and cold vs warm preparation coverage across
    /// the selected landings.
    gate_timing_coverage: RoundTripGateCoverage,
}

#[derive(Serialize)]
struct RoundTripOutput {
    schema: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<StatsWindowEcho>,
    landings: Vec<Landing>,
    aggregate: RoundTripAggregate,
}

fn is_integration(payload: &Payload) -> bool {
    matches!(
        payload,
        Payload::ChangeIntegrated { .. }
            | Payload::IntegrationAsserted { .. }
            | Payload::ChangeClosed {
                outcome: Closure::Integrated,
                ..
            }
    )
}

/// Where the change's final landing opens and closes in `events`: the
/// `patchset-added` of the patchset the last integration event names (on a
/// legacy close, the last one before it) and that integration event. `None`
/// when nothing integrated the change or that patchset was never recorded on
/// this ledger.
pub(super) fn final_landing(events: &[Event]) -> Option<(usize, usize)> {
    let end = events
        .iter()
        .rposition(|event| is_integration(&event.payload))?;
    let integrated_patchset = match &events[end].payload {
        Payload::ChangeIntegrated {
            source_patchset_id, ..
        }
        | Payload::IntegrationAsserted {
            source_patchset_id, ..
        } => Some(source_patchset_id.as_str()),
        // An integration closed before arc named its patchset landed the
        // latest one recorded before it.
        _ => None,
    };
    let start = events[..end]
        .iter()
        .rposition(|event| match &event.payload {
            Payload::PatchsetAdded { patchset_id, .. } => {
                integrated_patchset.is_none_or(|wanted| wanted == patchset_id)
            }
            _ => false,
        })?;
    Some((start, end))
}

/// The change's final landing, or `None` when nothing integrated it or the
/// integrated patchset was never recorded on this ledger.
fn landing(change_id: &str, slug: &str, events: &[Event]) -> Option<Landing> {
    let (start, end) = final_landing(events)?;
    let Payload::PatchsetAdded {
        patchset_id,
        base,
        rebase_started_at,
        ..
    } = &events[start].payload
    else {
        unreachable!("the window opens on a patchset");
    };
    let slot = events[..end]
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::SlotLeased { slot, .. } => Some(slot.clone()),
            _ => None,
        });
    let prior_base = events[..start]
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::PatchsetAdded { base, .. } | Payload::ChangeOpened { base, .. } => Some(base),
            _ => None,
        });

    let recorded = events[start].created_at.timestamp_millis();
    let opened = rebase_started_at.map_or(recorded, |at| at.timestamp_millis().min(recorded));
    let closed = events[end].created_at.timestamp_millis().max(recorded);
    let integrate_started = match &events[end].payload {
        Payload::ChangeIntegrated {
            started_at: Some(at),
            ..
        } => Some(at.timestamp_millis().clamp(recorded, closed)),
        _ => None,
    };
    let integration_from = integrate_started.unwrap_or_else(|| {
        if end > start + 1 {
            events[end - 1].created_at.timestamp_millis()
        } else {
            recorded
        }
        .clamp(recorded, closed)
    });

    let mut gates: BTreeMap<String, i64> = BTreeMap::new();
    let mut spans: Vec<(i64, i64)> = Vec::new();
    let mut reused = 0;
    let mut gate_wall_sum: Option<u64> = Some(0);
    let mut gate_cpu_sum: Option<u64> = Some(0);
    let mut prepare_sum: Option<u64> = Some(0);
    let mut executed_for_sums = 0usize;
    for event in &events[start + 1..end] {
        match &event.payload {
            Payload::VerificationRecorded {
                gate,
                command,
                result,
                duration_ms,
                timing,
                attested: false,
                ..
            } => {
                if *result != VerifyResult::NotAdmitted && !timing.work_copied {
                    executed_for_sums += 1;
                    gate_wall_sum = gate_wall_sum
                        .zip(timing.run_ms)
                        .and_then(|(a, b)| a.checked_add(b));
                    gate_cpu_sum = gate_cpu_sum
                        .zip(crate::gate_work::observed_tree_cpu_ms(timing))
                        .and_then(|(a, b)| a.checked_add(b));
                    prepare_sum = prepare_sum
                        .zip(timing.prepare_ms)
                        .and_then(|(a, b)| a.checked_add(b));
                }
                if let Some(duration_ms) = duration_ms {
                    let ran_until = event.created_at.timestamp_millis();
                    let duration_ms = timing.run_ms.unwrap_or(*duration_ms);
                    let from = (ran_until - duration_ms as i64).clamp(recorded, integration_from);
                    let to = ran_until.clamp(recorded, integration_from);
                    *gates
                        .entry(gate.clone().unwrap_or_else(|| command.clone()))
                        .or_default() += to - from;
                    spans.push((from, to));
                }
            }
            Payload::VerificationReused { .. } => reused += 1,
            _ => {}
        }
    }
    let (landing_attempt, stage_timings) = super::gate_reports::landing::stage_timings(events);
    let gate_runs = spans.len();
    spans.sort_unstable();
    let mut busy = 0;
    let mut covered = recorded;
    for (from, to) in spans {
        let from = from.max(covered);
        if to > from {
            busy += to - from;
            covered = to;
        }
    }

    let seconds = |millis: i64| (millis / 1000) as u64;
    let round_trip_seconds = seconds(closed - opened);
    let rebase_seconds = rebase_started_at.map(|_| seconds(recorded - opened));
    let gate_seconds = seconds(busy);
    let integration_seconds = seconds(closed - integration_from);
    // Flooring each phase separately can only lose time to the remainder, so
    // the phases still sum to the round trip.
    let waiting_seconds =
        round_trip_seconds - rebase_seconds.unwrap_or(0) - gate_seconds - integration_seconds;
    let dominant_phase = [
        ("gates", gate_seconds),
        ("waiting", waiting_seconds),
        ("integration", integration_seconds),
        ("rebase", rebase_seconds.unwrap_or(0)),
    ]
    .into_iter()
    .rev()
    .max_by_key(|(_, phase)| *phase)
    .map(|(name, _)| name)
    .unwrap_or("gates");

    Some(Landing {
        change_id: change_id.to_string(),
        slug: slug.to_string(),
        patchset_id: patchset_id.clone(),
        start_event_id: events[start].event_id.clone(),
        integration_event_id: events[end].event_id.clone(),
        rebased: prior_base.is_some_and(|prior| prior != base),
        slot,
        round_trip_seconds,
        rebase_seconds,
        gate_seconds,
        waiting_seconds,
        integration_seconds,
        integration_start: if integrate_started.is_some() {
            "recorded"
        } else {
            "last-event"
        },
        gates: gates
            .into_iter()
            .map(|(gate, millis)| (gate, seconds(millis)))
            .collect(),
        gate_runs,
        reused,
        dominant_phase,
        landing_attempt,
        stage_timings,
        gate_wall_ms: (executed_for_sums > 0).then_some(gate_wall_sum).flatten(),
        gate_cpu_ms: (executed_for_sums > 0).then_some(gate_cpu_sum).flatten(),
        prepare_ms: (executed_for_sums > 0).then_some(prepare_sum).flatten(),
    })
}

fn round_trip_aggregate(
    landings: &[Landing],
    excluded_by_window: usize,
    excluded_unintegrated: usize,
    stages: super::gate_reports::distributions::StageDistributions,
    gate_timing_coverage: RoundTripGateCoverage,
) -> RoundTripAggregate {
    let mut by_length: Vec<&Landing> = landings.iter().collect();
    by_length.sort_by(|a, b| {
        b.round_trip_seconds
            .cmp(&a.round_trip_seconds)
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    let mut samples: Vec<u64> = landings.iter().map(|l| l.round_trip_seconds).collect();
    samples.sort_unstable();
    RoundTripAggregate {
        landings: landings.len(),
        median_seconds: super::gate_reports::distributions::lower_median(&samples),
        p90_seconds: super::gate_reports::distributions::nearest_rank_p90(&samples),
        worst_seconds: samples.last().copied(),
        excluded_by_window,
        excluded_unintegrated,
        slowest: by_length
            .into_iter()
            .take(5)
            .map(|landing| SlowLanding {
                change_id: landing.change_id.clone(),
                round_trip_seconds: landing.round_trip_seconds,
                dominant_phase: landing.dominant_phase,
            })
            .collect(),
        stages,
        gate_timing_coverage,
    }
}

fn round_trips(
    store: &Store,
    change_ids: &[String],
    json: bool,
    window: &StatsWindow,
) -> Result<()> {
    let read = store.read()?;
    read.rewrites()?;
    let mut landings = Vec::new();
    let mut costs = super::gate_reports::landing::Costs::default();
    let mut excluded_by_window = 0usize;
    let mut excluded_unintegrated = 0usize;

    let mut executed_runs = 0usize;
    let mut legacy_duration_samples = 0usize;
    let mut excluded = super::gate_reports::distributions::ExcludedCounts::default();
    let mut wall_vals = Vec::new();
    let mut cpu_vals = Vec::new();
    let mut cold_prep_runs = 0usize;
    let mut cold_prep_vals = Vec::new();
    let mut warm_prep_runs = 0usize;
    let mut warm_prep_vals = Vec::new();

    for change_id in change_ids {
        let events = read.events(change_id)?;
        let state = read.project(&events)?;
        let events = read.events_with_landings(change_id)?;
        let Some((start, end)) = final_landing(&events) else {
            excluded_unintegrated += 1;
            continue;
        };
        let integrated_ts = events[end].created_at;
        if window.is_active() && !window.contains(integrated_ts) {
            excluded_by_window += 1;
            continue;
        }
        let Some(row) = landing(change_id, &state.slug, &events) else {
            excluded_unintegrated += 1;
            continue;
        };
        let is_warm = row.slot.is_some();
        for event in &events[start + 1..end] {
            match &event.payload {
                Payload::VerificationRecorded {
                    result,
                    duration_ms,
                    timing,
                    attested,
                    ..
                } => {
                    if *attested {
                        excluded.attested += 1;
                    } else if *result == VerifyResult::NotAdmitted {
                        excluded.not_admitted += 1;
                    } else if timing.work_copied {
                        excluded.copied_receipts += 1;
                    } else {
                        executed_runs += 1;
                        match timing.run_ms {
                            Some(ms) => wall_vals.push(ms),
                            None if duration_ms.is_some() => legacy_duration_samples += 1,
                            None => {}
                        }
                        if let Some(cpu_ms) = crate::gate_work::observed_tree_cpu_ms(timing) {
                            cpu_vals.push(cpu_ms);
                        }
                        if is_warm {
                            warm_prep_runs += 1;
                            if let Some(prep_ms) = timing.prepare_ms {
                                warm_prep_vals.push(prep_ms);
                            }
                        } else {
                            cold_prep_runs += 1;
                            if let Some(prep_ms) = timing.prepare_ms {
                                cold_prep_vals.push(prep_ms);
                            }
                        }
                    }
                }
                Payload::VerificationReused { delta, .. } => {
                    if delta.is_some() {
                        excluded.selected_out += 1;
                    } else {
                        excluded.reused += 1;
                    }
                }
                Payload::VerificationBaseReused { .. } => {
                    excluded.base_passes += 1;
                }
                _ => {}
            }
        }
        costs.observe(change_id, &events, Some(integrated_ts));
        landings.push(row);
    }

    let stage_receipts = costs.unique_stage_receipts();
    let stages = super::gate_reports::distributions::StageDistributions::from_receipts(
        &stage_receipts,
        excluded_by_window,
    );
    let gate_timing_coverage = RoundTripGateCoverage {
        executed_runs,
        legacy_duration_samples,
        excluded,
        wall: super::gate_reports::distributions::MetricDistribution::from_values(
            wall_vals,
            executed_runs,
        ),
        cpu: super::gate_reports::distributions::MetricDistribution::from_values(
            cpu_vals,
            executed_runs,
        ),
        prepare_cold: super::gate_reports::distributions::MetricDistribution::from_values(
            cold_prep_vals,
            cold_prep_runs,
        ),
        prepare_warm: super::gate_reports::distributions::MetricDistribution::from_values(
            warm_prep_vals,
            warm_prep_runs,
        ),
    };
    let aggregate = round_trip_aggregate(
        &landings,
        excluded_by_window,
        excluded_unintegrated,
        stages,
        gate_timing_coverage,
    );
    if json {
        let output = RoundTripOutput {
            schema: "arc-stats-round-trip/1",
            window: window
                .is_active()
                .then(|| window.echo("integration-time", "integration-time")),
            landings,
            aggregate,
        };
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(());
    }
    println!(
        "{:<28} {:>10} {:>8} {:>8} {:>8} {:>8} {:>6} {:>7} {:>7} dominant",
        "change", "round-trip", "rebase", "gates", "waiting", "integ", "reused", "rebased", "slot"
    );
    for landing in &landings {
        println!(
            "{:<28} {:>10} {:>8} {:>8} {:>8} {:>8} {:>6} {:>7} {:>7} {}",
            truncate(&landing.slug, 28),
            format_duration(landing.round_trip_seconds),
            landing
                .rebase_seconds
                .map_or_else(|| "-".to_string(), format_duration),
            format_duration(landing.gate_seconds),
            format_duration(landing.waiting_seconds),
            format_duration(landing.integration_seconds),
            landing.reused,
            if landing.rebased { "yes" } else { "no" },
            landing.slot.as_deref().unwrap_or("-"),
            landing.dominant_phase
        );
    }
    match (aggregate.median_seconds, aggregate.worst_seconds) {
        (Some(median), Some(worst)) => {
            println!(
                "\nRound trip ({} landings; {} excluded by window, {} unintegrated): median {}, p90 {}, worst {}",
                aggregate.landings,
                aggregate.excluded_by_window,
                aggregate.excluded_unintegrated,
                format_duration(median),
                aggregate
                    .p90_seconds
                    .map_or_else(|| "-".to_string(), format_duration),
                format_duration(worst)
            );
            println!("slowest:");
            for slow in &aggregate.slowest {
                println!(
                    "  {:<40} {:>10} {}",
                    slow.change_id,
                    format_duration(slow.round_trip_seconds),
                    slow.dominant_phase
                );
            }
            println!();
            aggregate.stages.render("");
            let cov = &aggregate.gate_timing_coverage;
            let ex = &cov.excluded;
            println!(
                "gate timing coverage ({} executed runs, {} legacy duration_ms; excluded: {} [reused {}, selected-out {}, base-passes {}, attested {}, not-admitted {}, copied {}]):",
                cov.executed_runs,
                cov.legacy_duration_samples,
                ex.total(),
                ex.reused,
                ex.selected_out,
                ex.base_passes,
                ex.attested,
                ex.not_admitted,
                ex.copied_receipts
            );
            println!("  wall: {}", cov.wall.summary_line());
            println!("  cpu: {}", cov.cpu.summary_line());
            println!(
                "  preparation (cold checkouts): {}",
                cov.prepare_cold.summary_line()
            );
            println!(
                "  preparation (warm slots): {}",
                cov.prepare_warm.summary_line()
            );
        }
        _ => println!(
            "\nno landings: no selected change is integrated ({} excluded by window, {} unintegrated)",
            aggregate.excluded_by_window, aggregate.excluded_unintegrated
        ),
    }
    Ok(())
}

pub fn stats(ctx: &Ctx, selection: StatsSelection, json: bool, view: StatsView) -> Result<()> {
    let store = ctx.store()?;
    let change_ids = match &selection {
        StatsSelection::Change(reference) => vec![ctx.load_state(&store, reference)?.0],
        StatsSelection::All => store.readable_states()?.into_keys().collect(),
        StatsSelection::Tag(tag) => {
            let tag = tag.trim().to_string();
            store
                .readable_states()?
                .into_values()
                .filter(|state| state.tags.contains(&tag))
                .map(|state| state.change_id)
                .collect()
        }
    };

    let window = match view {
        StatsView::ByModel { since, until } => {
            let window = StatsWindow::parse(since.as_deref(), until.as_deref())?;
            return by_model(&store, &change_ids, json, &window);
        }
        StatsView::Reviews { since, until } => {
            let window = StatsWindow::parse(since.as_deref(), until.as_deref())?;
            return reviews_stats(&store, &change_ids, json, &window);
        }
        StatsView::Provenance => return provenance(&store, &change_ids, json),
        StatsView::RoundTrip { since, until } => {
            let window = StatsWindow::parse(since.as_deref(), until.as_deref())?;
            return round_trips(&store, &change_ids, json, &window);
        }
        StatsView::Changes { since, until } => {
            StatsWindow::parse(since.as_deref(), until.as_deref())?
        }
    };

    let (changes, gate_runs) =
        collect_windowed_changes(&store, &change_ids, &window, Some(&ctx.cwd))?;

    let aggregate = aggregate_stats(&changes, &gate_runs);
    if json {
        let output = StatsOutput {
            schema: "arc-stats/2",
            window: window
                .is_active()
                .then(|| window.echo("any-event", "any-event-in-window")),
            changes,
            aggregate,
        };
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_table(&changes, &aggregate);
    }
    Ok(())
}

type WindowedChanges = (Vec<ChangeStats>, BTreeMap<String, Vec<u64>>);

fn collect_windowed_changes(
    store: &Store,
    change_ids: &[String],
    window: &StatsWindow,
    cwd: Option<&Path>,
) -> Result<WindowedChanges> {
    let mut changes = Vec::new();
    // Per-gate run durations across the selection, for aggregate percentiles.
    let mut gate_runs: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    let read = store.read()?;
    read.rewrites()?;
    for change_id in change_ids {
        let raw_events = read.events(change_id)?;
        let events =
            crate::landing::with_derived(&raw_events, read.landings()?.derived_events(change_id));
        if window.is_active() && !events.iter().any(|event| window.contains(event.created_at)) {
            continue;
        }
        let mut state = read.project(&raw_events)?;
        crate::replica::localize_change(&store.repository_id, &raw_events, &mut state);
        for (gate, seconds) in observed_gate_runs(&events) {
            gate_runs.entry(gate).or_default().push(seconds);
        }
        changes.push(change_stats(&events, &state, cwd));
    }
    Ok((changes, gate_runs))
}

fn change_stats(events: &[Event], state: &ChangeState, cwd: Option<&Path>) -> ChangeStats {
    let mut findings_by_severity: BTreeMap<String, usize> = BTreeMap::new();
    for finding in state.findings.values() {
        *findings_by_severity
            .entry(severity_name(finding.severity).to_string())
            .or_default() += 1;
    }
    let mut gate_seconds: BTreeMap<String, u64> = BTreeMap::new();
    for (gate, seconds) in observed_gate_runs(events) {
        *gate_seconds.entry(gate).or_default() += seconds;
    }

    let rework = derive_rework(events);
    let lookup = match cwd {
        Some(cwd) => crate::scope_drift::FootprintLookup::RecordedOrGit(cwd),
        None => crate::scope_drift::FootprintLookup::RecordedOnly,
    };
    let latest_ps = state.latest_patchset();
    let final_fp =
        latest_ps.and_then(|patchset| crate::scope_drift::resolve_footprint(patchset, lookup));
    let final_lines = final_fp.as_ref().map(|fp| fp.total_lines());
    let first_cr_ps = crate::scope_drift::earliest_eligible_cr_patchset(state);
    let first_cr_fp =
        first_cr_ps.and_then(|patchset| crate::scope_drift::resolve_footprint(patchset, lookup));
    let first_reviewed_lines = first_cr_fp.as_ref().map(|fp| fp.total_lines());
    let post_review_growth_factor = match (first_reviewed_lines, final_lines) {
        (Some(base), Some(final_total)) if base > 0 => Some(final_total as f64 / base as f64),
        _ => None,
    };
    let post_review_new_files = first_cr_fp
        .as_ref()
        .zip(final_fp.as_ref())
        .map(|(base, final_fp)| crate::scope_drift::new_paths_between(base, final_fp).len());
    let brief_updated_after_review = brief_updated_after_first_cr(events, state, first_cr_ps);

    ChangeStats {
        change_id: state.change_id.clone(),
        slug: state.slug.clone(),
        state: if state.is_closed() { "closed" } else { "open" },
        wall_time_seconds: wall_time(events),
        stage_seconds: stage_durations(events),
        review_latency_seconds: review_latency(events),
        gate_seconds,
        findings_by_severity,
        review_rounds_by_cause: review_rounds_by_cause(events),
        blocks_by_kind: blocks_by_kind(events),
        changes_requested_rounds: rework.changes_requested_rounds,
        completed_rework_rounds: rework.completed_rework_rounds,
        reworked: rework.completed_rework_rounds > 0,
        first_pass_approval: rework.first_pass_approval,
        patchset_count: state.patchsets.len(),
        first_reviewed_lines,
        final_lines,
        post_review_growth_factor,
        post_review_new_files,
        brief_updated_after_review,
    }
}

fn brief_updated_after_first_cr(
    events: &[Event],
    state: &ChangeState,
    first_cr_ps: Option<&crate::state::Patchset>,
) -> bool {
    let Some(anchor) = first_cr_ps else {
        return false;
    };
    if state
        .latest_patchset()
        .is_some_and(|latest| latest.brief_ref != anchor.brief_ref)
    {
        return true;
    }
    let Some(first_cr_index) = events.iter().position(|event| {
        matches!(
            &event.payload,
            Payload::VerdictRecorded {
                verdict: Verdict::ChangesRequested,
                ..
            }
        ) && state.review_eligible(&event.event_id, &event.repository_id)
    }) else {
        return false;
    };
    events[first_cr_index + 1..]
        .iter()
        .any(|event| matches!(event.payload, Payload::BriefRecorded { .. }))
}

/// Open → integrated wall time in seconds, if the change has been integrated.
fn wall_time(events: &[Event]) -> Option<u64> {
    let opened = events
        .iter()
        .find(|event| matches!(event.payload, Payload::ChangeOpened { .. }))?
        .created_at;
    let closed = events
        .iter()
        .find(|event| {
            matches!(
                event.payload,
                Payload::ChangeIntegrated { .. }
                    | Payload::IntegrationAsserted { .. }
                    | Payload::ChangeClosed {
                        outcome: crate::model::Closure::Integrated,
                        ..
                    }
            )
        })?
        .created_at;
    Some(seconds_between(opened, closed))
}

/// Seconds spent in each typed stage, from stage transitions bounded by
/// claim release or, for an unreleased claim, its expiry.
fn stage_durations(events: &[Event]) -> BTreeMap<String, u64> {
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut open: Option<(String, DateTime<Utc>)> = None;
    let mut expiry: Option<DateTime<Utc>> = None;

    let mut close = |open: &mut Option<(String, DateTime<Utc>)>, at: DateTime<Utc>| {
        if let Some((stage, start)) = open.take() {
            *totals.entry(stage).or_default() += seconds_between(start, at);
        }
    };

    for event in events {
        match &event.payload {
            Payload::ClaimSet { ttl_seconds, .. } => {
                close(&mut open, event.created_at);
                expiry = Some(event.created_at + Duration::seconds(*ttl_seconds as i64));
            }
            Payload::StageSet { stage, .. } => {
                close(&mut open, event.created_at);
                open = Some((stage_name(*stage).to_string(), event.created_at));
            }
            Payload::ClaimReleased { .. } => {
                close(&mut open, event.created_at);
            }
            _ => {}
        }
    }
    // A stage still open at the end of the ledger is bounded by claim expiry.
    if let (Some((stage, start)), Some(expiry)) = (open, expiry) {
        if expiry > start {
            *totals.entry(stage).or_default() += seconds_between(start, expiry);
        }
    }
    totals
}

/// snapshot → first recorded verdict on that patchset, chronologically.
fn review_latency(events: &[Event]) -> Option<u64> {
    let mut snapshot_at: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
    for event in events {
        match &event.payload {
            Payload::PatchsetAdded { patchset_id, .. } => {
                snapshot_at
                    .entry(patchset_id.clone())
                    .or_insert(event.created_at);
            }
            Payload::VerdictRecorded { patchset_id, .. } => {
                if let Some(snapshot) = snapshot_at.get(patchset_id) {
                    return Some(seconds_between(*snapshot, event.created_at));
                }
            }
            _ => {}
        }
    }
    None
}

/// One (gate, seconds) pair per verification arc actually ran and timed.
/// Attested evidence (no observed duration) is excluded by construction.
fn observed_gate_runs(events: &[Event]) -> Vec<(String, u64)> {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            Payload::VerificationRecorded {
                gate: Some(gate),
                duration_ms,
                timing,
                attested: false,
                ..
            } => timing
                .run_ms
                .or(*duration_ms)
                .map(|ms| (gate.clone(), ms / 1000)),
            _ => None,
        })
        .collect()
}

fn aggregate_stats(changes: &[ChangeStats], gate_runs: &BTreeMap<String, Vec<u64>>) -> Aggregate {
    let mut stage_samples: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for change in changes {
        for (stage, seconds) in &change.stage_seconds {
            stage_samples
                .entry(stage.clone())
                .or_default()
                .push(*seconds);
        }
    }

    let stage: BTreeMap<String, Percentiles> = stage_samples
        .iter()
        .map(|(name, samples)| (name.clone(), percentiles(samples)))
        .collect();
    let gate: BTreeMap<String, Percentiles> = gate_runs
        .iter()
        .map(|(name, samples)| (name.clone(), percentiles(samples)))
        .collect();
    let suggested_stage_budgets = stage
        .iter()
        .map(|(name, p)| (name.clone(), round_up_clean(p.p90_seconds)))
        .collect();
    let mut review_rounds_by_cause = BTreeMap::new();
    let mut blocks_by_kind = BTreeMap::new();
    for change in changes {
        for (cause, count) in &change.review_rounds_by_cause {
            *review_rounds_by_cause.entry(cause.clone()).or_default() += count;
        }
        for (kind, count) in &change.blocks_by_kind {
            *blocks_by_kind.entry(kind.clone()).or_default() += count;
        }
    }
    let changes_reworked = changes.iter().filter(|change| change.reworked).count();
    let first_pass_approvals = changes
        .iter()
        .filter(|change| change.first_pass_approval)
        .count();
    let completed_rework_rounds = changes
        .iter()
        .map(|change| change.completed_rework_rounds)
        .sum();

    Aggregate {
        changes: changes.len(),
        stage,
        gate,
        suggested_stage_budgets,
        review_rounds_by_cause,
        blocks_by_kind,
        changes_reworked,
        first_pass_approvals,
        completed_rework_rounds,
    }
}

fn blocks_by_kind(events: &[Event]) -> BTreeMap<String, usize> {
    let mut blocks = BTreeMap::new();
    for event in events {
        if let Payload::StageSet {
            stage: ClaimStage::BlockedOn,
            blocker,
            ..
        } = &event.payload
        {
            let kind = match blocker {
                Some(BlockerRef::Brief { .. }) => "brief",
                Some(BlockerRef::Finding { .. }) => "finding",
                Some(BlockerRef::Change { .. }) => "change",
                Some(BlockerRef::External) => "external",
                None => "unclassified",
            };
            *blocks.entry(kind.to_string()).or_default() += 1;
        }
    }
    blocks
}

struct ReworkStats {
    changes_requested_rounds: usize,
    completed_rework_rounds: usize,
    first_pass_approval: bool,
    /// The patchsets whose rounds completed, so a round can be attributed to
    /// whoever contributed the work it asked to be revised.
    reworked_patchsets: Vec<String>,
}

fn derive_rework(events: &[Event]) -> ReworkStats {
    let patchsets: BTreeMap<&str, usize> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.payload {
            Payload::PatchsetAdded { patchset_id, .. } => Some((patchset_id.as_str(), index)),
            _ => None,
        })
        .collect();
    // Re-snapshotting at the same head is how a patchset binds to a corrected
    // brief. Counting that as a revision cycle would inflate the rework signal
    // for exactly the leads careful enough to correct a brief. What answers a
    // request is the next patchset after it, so that is the one compared —
    // not whichever patchset was eventually approved, which may be a later
    // round's or may coincidentally share the requested head.
    let ordered: Vec<(usize, &str, &str)> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.payload {
            Payload::PatchsetAdded {
                patchset_id, head, ..
            } => Some((index, patchset_id.as_str(), head.as_str())),
            _ => None,
        })
        .collect();
    let head_of = |wanted: &str| {
        ordered
            .iter()
            .find(|(_, id, _)| *id == wanted)
            .map(|(_, _, head)| *head)
    };
    let answering_head = |after: usize| {
        ordered
            .iter()
            .find(|(index, _, _)| *index > after)
            .map(|(_, _, head)| *head)
    };
    // A round is a revision cycle, not a verdict event. Several
    // changes-requested verdicts on one patchset are answered by one revision,
    // so they open one round, dated from the first of them.
    let mut requested: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, event) in events.iter().enumerate() {
        if let Payload::VerdictRecorded {
            patchset_id,
            verdict: Verdict::ChangesRequested,
            ..
        } = &event.payload
        {
            requested.entry(patchset_id.as_str()).or_insert(index);
        }
    }
    let approvals: Vec<(usize, &str)> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.payload {
            Payload::VerdictRecorded {
                patchset_id,
                verdict: Verdict::Approved,
                ..
            } => Some((index, patchset_id.as_str())),
            _ => None,
        })
        .collect();

    let reworked_patchsets: Vec<String> = requested
        .iter()
        .filter(|(requested_id, request_index)| {
            // The revision that answers this request moved the code, and some
            // later approval closed the round it opened.
            answering_head(**request_index) != head_of(requested_id)
                && approvals.iter().any(|(approval_index, patchset_id)| {
                    approval_index > *request_index
                        && patchsets
                            .get(patchset_id)
                            .is_some_and(|patchset_index| patchset_index > *request_index)
                })
        })
        .map(|(patchset_id, _)| (*patchset_id).to_string())
        .collect();
    let completed_rework_rounds = reworked_patchsets.len();
    let first_patchset = patchsets
        .iter()
        .min_by_key(|(_, index)| *index)
        .map(|(id, _)| *id);
    let first_pass_approval = completed_rework_rounds == 0
        && first_patchset.is_some_and(|first_patchset| {
            !requested.contains_key(first_patchset)
                && approvals
                    .iter()
                    .find(|(_, patchset_id)| *patchset_id == first_patchset)
                    .is_some_and(|(approval_index, _)| {
                        requested
                            .values()
                            .all(|request_index| request_index > approval_index)
                    })
        });

    ReworkStats {
        changes_requested_rounds: requested.len(),
        completed_rework_rounds,
        first_pass_approval,
        reworked_patchsets,
    }
}

/// A cause explains the round it belongs to, not each verdict that mentions it,
/// so a cause repeated across several verdicts on one patchset counts once. A
/// round citing two causes counts under both, so this tally sums above the
/// round count by design.
fn review_rounds_by_cause(events: &[Event]) -> BTreeMap<String, usize> {
    let mut by_round: BTreeMap<&str, BTreeSet<&'static str>> = BTreeMap::new();
    for event in events {
        if let Payload::VerdictRecorded {
            patchset_id,
            verdict: Verdict::ChangesRequested,
            causes,
            ..
        } = &event.payload
        {
            let round = by_round.entry(patchset_id.as_str()).or_default();
            round.extend(causes.iter().map(|cause| review_cause_name(*cause)));
        }
    }
    let mut rounds = BTreeMap::new();
    for causes in by_round.values() {
        for cause in causes {
            *rounds.entry((*cause).to_string()).or_default() += 1;
        }
    }
    rounds
}

fn review_cause_name(cause: ReviewCause) -> &'static str {
    match cause {
        ReviewCause::Brief => "brief",
        ReviewCause::Executor => "executor",
        ReviewCause::IntegrationStaleness => "integration-staleness",
    }
}

/// Nearest-rank median and p90 over a sample set.
fn percentiles(samples: &[u64]) -> Percentiles {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    Percentiles {
        samples: sorted.len(),
        median_seconds: nearest_rank(&sorted, 0.5),
        p90_seconds: nearest_rank(&sorted, 0.9),
    }
}

fn nearest_rank(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (quantile * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

/// Round a duration up to the next clean budget value.
fn round_up_clean(seconds: u64) -> u64 {
    const LADDER: [u64; 12] = [
        30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 28800, 86400,
    ];
    for step in LADDER {
        if seconds <= step {
            return step;
        }
    }
    // Above a day, round up to whole days.
    seconds.div_ceil(86400) * 86400
}

fn seconds_between(start: DateTime<Utc>, end: DateTime<Utc>) -> u64 {
    (end - start).num_seconds().max(0) as u64
}

fn stage_name(stage: ClaimStage) -> &'static str {
    match stage {
        ClaimStage::Started => "started",
        ClaimStage::SpecRead => "spec-read",
        ClaimStage::Implementing => "implementing",
        ClaimStage::Verifying => "verifying",
        ClaimStage::BlockedOn => "blocked-on",
        ClaimStage::Snapshotted => "snapshotted",
    }
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "critical",
        Severity::Major => "major",
        Severity::Minor => "minor",
        Severity::Note => "note",
    }
}

fn print_table(changes: &[ChangeStats], aggregate: &Aggregate) {
    println!(
        "{:<28} {:<10} {:>8} {:>8} {:>4} {:>4} {:>10} {:>8} {:>8}",
        "change", "state", "wall", "review", "ps", "rw", "first-pass", "findings", "growth"
    );
    for change in changes {
        let wall = change
            .wall_time_seconds
            .map(format_duration)
            .unwrap_or_else(|| "—".into());
        let review = change
            .review_latency_seconds
            .map(format_duration)
            .unwrap_or_else(|| "—".into());
        let findings: usize = change.findings_by_severity.values().sum();
        let growth = change
            .post_review_growth_factor
            .map(|factor| format!("{factor:.2}x"))
            .unwrap_or_else(|| "—".into());
        println!(
            "{:<28} {:<10} {:>8} {:>8} {:>4} {:>4} {:>10} {:>8} {:>8}",
            truncate(&change.slug, 28),
            change.state,
            wall,
            review,
            change.patchset_count,
            change.completed_rework_rounds,
            if change.first_pass_approval {
                "yes"
            } else {
                "no"
            },
            findings,
            growth
        );
    }

    println!("\nAggregate ({} changes)", aggregate.changes);
    if !aggregate.stage.is_empty() {
        println!(
            "{:<16} {:>8} {:>8} {:>16}",
            "stage", "median", "p90", "suggested-budget"
        );
        for (name, p) in &aggregate.stage {
            let budget = aggregate
                .suggested_stage_budgets
                .get(name)
                .copied()
                .unwrap_or(0);
            println!(
                "{:<16} {:>8} {:>8} {:>16}",
                name,
                format_duration(p.median_seconds),
                format_duration(p.p90_seconds),
                format_duration(budget)
            );
        }
    }
    if !aggregate.gate.is_empty() {
        println!("{:<16} {:>8} {:>8}", "gate", "median", "p90");
        for (name, p) in &aggregate.gate {
            println!(
                "{:<16} {:>8} {:>8}",
                name,
                format_duration(p.median_seconds),
                format_duration(p.p90_seconds)
            );
        }
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        let prefix: String = text.chars().take(width.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Closure, Verdict, VerifyResult};

    fn event(id: &str, seconds: i64, payload: Payload) -> Event {
        Event {
            schema_version: 1,
            event_id: id.to_string(),
            repository_id: "repo".into(),
            change_id: "c".into(),
            actor: "tester".into(),
            actor_source: Some(ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            model: None,
            model_provenance: Default::default(),
            harness: Some("test".into()),
            session: Some("s".into()),
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            created_at: DateTime::<Utc>::from_timestamp(1_000_000 + seconds, 0).unwrap(),
            payload,
        }
    }

    #[test]
    fn stage_durations_sum_between_transitions() {
        let events = vec![
            event(
                "1",
                0,
                Payload::ClaimSet {
                    claim_id: "cl".into(),
                    ttl_seconds: 7200,
                    stage_budgets: Default::default(),
                    displaced: None,
                },
            ),
            event(
                "2",
                0,
                Payload::StageSet {
                    claim_id: "cl".into(),
                    stage: ClaimStage::Implementing,
                    note: None,
                    blocker: None,
                },
            ),
            event(
                "3",
                120,
                Payload::StageSet {
                    claim_id: "cl".into(),
                    stage: ClaimStage::Verifying,
                    note: None,
                    blocker: None,
                },
            ),
            event(
                "4",
                150,
                Payload::ClaimReleased {
                    claim_id: "cl".into(),
                },
            ),
        ];
        let durations = stage_durations(&events);
        assert_eq!(durations.get("implementing"), Some(&120));
        assert_eq!(durations.get("verifying"), Some(&30));
    }

    #[test]
    fn unreleased_stage_is_bounded_by_claim_expiry() {
        let events = vec![
            event(
                "1",
                0,
                Payload::ClaimSet {
                    claim_id: "cl".into(),
                    ttl_seconds: 100,
                    stage_budgets: Default::default(),
                    displaced: None,
                },
            ),
            event(
                "2",
                0,
                Payload::StageSet {
                    claim_id: "cl".into(),
                    stage: ClaimStage::Implementing,
                    note: None,
                    blocker: None,
                },
            ),
        ];
        // No release: implementing runs until expiry (100s), not forever.
        assert_eq!(stage_durations(&events).get("implementing"), Some(&100));
    }

    #[test]
    fn review_latency_measures_first_verdict_after_its_snapshot() {
        let events = vec![
            event(
                "1",
                0,
                Payload::PatchsetAdded {
                    replayed_identical_from: None,
                    budget_raise_ids: Vec::new(),
                    patchset_id: "ps-01".into(),
                    base: "b".into(),
                    head: "h".into(),
                    merge_base: None,
                    brief_ref: None,
                    author_name: None,
                    author_email: None,
                    committer_name: None,
                    committer_email: None,
                    contributors: Vec::new(),
                    inherited_authors: Vec::new(),
                    claim_id: None,
                    claim_actor: None,
                    journal_refs: Vec::new(),
                    thread: None,
                    candidate: None,
                    rebase_started_at: None,
                    footprint: None,
                },
            ),
            event(
                "2",
                45,
                Payload::VerdictRecorded {
                    basis: Default::default(),
                    tiebreak_reviewer: None,
                    tiebreak_target: None,
                    dispositions: Vec::new(),
                    receipt: None,
                    forge_frontier: None,
                    forge_sources: Vec::new(),
                    patchset_id: "ps-01".into(),
                    verdict: Verdict::Approved,
                    authority_observed: None,
                    causes: Vec::new(),
                    body: None,
                    findings: Vec::new(),
                    relation: None,
                    provisional: None,
                },
            ),
        ];
        assert_eq!(review_latency(&events), Some(45));
    }

    #[test]
    fn gate_runs_exclude_attested_and_untimed_evidence() {
        let timed = event(
            "1",
            0,
            Payload::VerificationRecorded {
                declaration: None,
                timeout_seconds: None,
                tree: None,
                against_target: None,
                target_revision: None,
                landing: None,
                tested_tree: None,
                worktree_dirty: None,
                worktree_dirty_tracked: None,
                worktree_dirty_untracked: None,
                tree_moved: false,
                gate: Some("build".into()),
                command: "cargo build".into(),
                revision: "h".into(),
                result: VerifyResult::Pass,
                exit_code: Some(0),
                duration_ms: Some(5000),
                timing: Default::default(),
                output_tail: None,
                output_artifact: None,
                timed_out: false,
                hostname: "host".into(),
                attested: false,
                run_id: None,
                probe: None,
                runner: None,
                environment: None,
                note: None,
                falsification: None,
                falsification_inferred: None,
            },
        );
        let attested = event(
            "2",
            0,
            Payload::VerificationRecorded {
                declaration: None,
                timeout_seconds: None,
                tree: None,
                against_target: None,
                target_revision: None,
                landing: None,
                tested_tree: None,
                worktree_dirty: None,
                worktree_dirty_tracked: None,
                worktree_dirty_untracked: None,
                tree_moved: false,
                gate: Some("test".into()),
                command: "cargo test".into(),
                revision: "h".into(),
                result: VerifyResult::Pass,
                exit_code: None,
                duration_ms: None,
                timing: Default::default(),
                output_tail: None,
                output_artifact: None,
                timed_out: false,
                hostname: "host".into(),
                attested: true,
                run_id: None,
                probe: None,
                runner: Some("external".into()),
                environment: None,
                note: None,
                falsification: None,
                falsification_inferred: None,
            },
        );
        let runs = observed_gate_runs(&[timed, attested]);
        assert_eq!(runs, vec![("build".to_string(), 5)]);
    }

    #[test]
    fn wall_time_spans_open_to_integrated() {
        let events = vec![
            event(
                "1",
                0,
                Payload::ChangeOpened {
                    milestone_review_rounds: None,
                    review_rounds: None,
                    review_rounds_unlimited: false,
                    final_round_max_lines: None,
                    milestone_final_round_max_lines: None,
                    dangerous: false,
                    slug: "feat".into(),
                    title: "t".into(),
                    profile: "local".into(),
                    target_branch: "master".into(),
                    branch: "arc/feat".into(),
                    base: "b".into(),
                    worktree: None,
                    worktree_created: false,
                    worktree_owner_token: None,
                    blocked_by: Vec::new(),
                    tags: Vec::new(),
                    journal_ref: None,
                    journal_ref_digest: None,
                    from_fork: None,
                    inherited_brief_scaffold: None,
                    inherited_must_read: Vec::new(),
                    branch_created: None,
                    checkout_host: None,
                },
            ),
            event(
                "2",
                3600,
                Payload::ChangeClosed {
                    outcome: Closure::Integrated,
                    integrated_commit: Some("m".into()),
                    superseded_by: None,
                },
            ),
        ];
        assert_eq!(wall_time(&events), Some(3600));
    }

    fn patchset(id: &str, seconds: i64, patchset_id: &str, base: &str) -> Event {
        rebased_patchset(id, seconds, patchset_id, base, None)
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_000_000 + seconds, 0).unwrap()
    }

    fn rebased_patchset(
        id: &str,
        seconds: i64,
        patchset_id: &str,
        base: &str,
        rebase_started: Option<i64>,
    ) -> Event {
        event(
            id,
            seconds,
            Payload::PatchsetAdded {
                replayed_identical_from: None,
                budget_raise_ids: Vec::new(),
                patchset_id: patchset_id.into(),
                base: base.into(),
                head: "h".into(),
                merge_base: None,
                brief_ref: None,
                author_name: None,
                author_email: None,
                committer_name: None,
                committer_email: None,
                contributors: Vec::new(),
                inherited_authors: Vec::new(),
                claim_id: None,
                claim_actor: None,
                journal_refs: Vec::new(),
                thread: None,
                candidate: None,
                rebase_started_at: rebase_started.map(at),
                footprint: None,
            },
        )
    }

    fn gate_run(id: &str, seconds: i64, gate: &str, duration_seconds: u64) -> Event {
        event(
            id,
            seconds,
            Payload::VerificationRecorded {
                declaration: None,
                timeout_seconds: None,
                tree: None,
                against_target: None,
                target_revision: None,
                landing: None,
                tested_tree: Some("t".into()),
                worktree_dirty: Some(false),
                worktree_dirty_tracked: None,
                worktree_dirty_untracked: None,
                tree_moved: false,
                gate: Some(gate.into()),
                command: format!("run {gate}"),
                revision: "h".into(),
                result: VerifyResult::Pass,
                exit_code: Some(0),
                duration_ms: Some(duration_seconds * 1000),
                timing: Default::default(),
                output_tail: None,
                output_artifact: None,
                timed_out: false,
                hostname: "host".into(),
                attested: false,
                run_id: None,
                probe: None,
                runner: None,
                environment: None,
                note: None,
                falsification: None,
                falsification_inferred: None,
            },
        )
    }

    fn reuse(id: &str, seconds: i64, gate: &str, evidence: &str) -> Event {
        event(
            id,
            seconds,
            Payload::VerificationReused {
                run_id: "run".into(),
                gate: gate.into(),
                revision: "h".into(),
                tree: None,
                evidence_event_id: evidence.into(),
                delta: None,
            },
        )
    }

    fn integrated(id: &str, seconds: i64, patchset_id: &str) -> Event {
        integrated_from(id, seconds, patchset_id, None)
    }

    fn integrated_from(
        id: &str,
        seconds: i64,
        patchset_id: &str,
        integrate_started: Option<i64>,
    ) -> Event {
        event(
            id,
            seconds,
            Payload::ChangeIntegrated {
                authority_grant_event_id: None,
                provisional_resolutions: Vec::new(),
                integrated_commit: "m".into(),
                source_patchset_id: patchset_id.into(),
                source_head: "h".into(),
                target_branch: "master".into(),
                target_before: "b".into(),
                authorization: None,
                already_contained: false,
                shape: None,
                started_at: integrate_started.map(at),
                landing: None,
                stage_timings: None,
            },
        )
    }

    /// Claim: gates, waiting and integration partition the round trip, with
    /// concurrent gate runs counted once and a run that began before the
    /// window counted only inside it. Rejects summing each run's duration,
    /// which charges three parallel 200-second runs as 600 seconds of a
    /// 220-second landing.
    #[test]
    fn landing_phases_sum_to_the_round_trip() {
        let events = vec![
            gate_run("0", -50, "build", 10),
            patchset("1", 0, "ps-01", "b"),
            // Started 30 seconds before the window opened.
            gate_run("2", 20, "build", 50),
            gate_run("3", 210, "lint", 200),
            gate_run("4", 210, "test", 200),
            gate_run("5", 210, "doc", 200),
            integrated("6", 220, "ps-01"),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.round_trip_seconds, 220);
        assert_eq!(landing.gate_seconds, 210, "[0,20] and [10,210] cover 210s");
        assert_eq!(landing.integration_seconds, 10);
        assert_eq!(landing.waiting_seconds, 0);
        assert_eq!(
            landing.gate_seconds + landing.waiting_seconds + landing.integration_seconds,
            landing.round_trip_seconds
        );
        assert_eq!(landing.gates.get("build"), Some(&20));
        assert_eq!(landing.gates.get("test"), Some(&200));
        assert_eq!(landing.gate_runs, 4);
        assert_eq!(landing.dominant_phase, "gates");
    }

    /// Claim: a reused gate costs the landing nothing; its evidence's run
    /// time belongs to the landing that ran it. Rejects charging every run on
    /// the change, which bills this landing the 100 seconds an earlier
    /// patchset's build took.
    #[test]
    fn a_reused_gate_counts_zero_seconds() {
        let events = vec![
            patchset("1", 0, "ps-01", "b"),
            gate_run("2", 100, "build", 100),
            patchset("3", 200, "ps-02", "b"),
            reuse("4", 210, "build", "2"),
            integrated("5", 220, "ps-02"),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.reused, 1);
        assert_eq!(landing.gate_seconds, 0);
        assert!(landing.gates.is_empty(), "{:?}", landing.gates);
        assert_eq!(landing.gate_runs, 0);
        assert_eq!(landing.round_trip_seconds, 20);
        assert_eq!(landing.waiting_seconds, 10);
        assert_eq!(landing.integration_seconds, 10);
        assert!(!landing.rebased);
    }

    /// Claim: a change integrated twice reports the landing of its last
    /// integration, from the patchset that integration names. Rejects the
    /// first integration event, which reports the 100-second landing of
    /// `ps-01`, and the change's first patchset, which spans the whole change.
    #[test]
    fn a_change_integrated_twice_reports_its_final_landing() {
        let events = vec![
            patchset("1", 0, "ps-01", "b"),
            integrated("2", 100, "ps-01"),
            patchset("3", 1000, "ps-02", "b2"),
            gate_run("4", 1050, "build", 30),
            integrated("5", 1150, "ps-02"),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.integration_event_id, "5");
        assert_eq!(landing.patchset_id, "ps-02");
        assert_eq!(landing.start_event_id, "3");
        assert_eq!(landing.round_trip_seconds, 150);
        assert_eq!(landing.gate_seconds, 30);
        assert_eq!(landing.integration_seconds, 100);
        assert_eq!(landing.waiting_seconds, 20);
        assert_eq!(landing.dominant_phase, "integration");
        assert!(landing.rebased, "ps-02 moved its base from b to b2");
    }

    /// Claim: a patchset recorded by `arc rebase` opens the window at the
    /// rebase's recorded start and reports the replay as its own phase.
    /// Rejects opening the window at the patchset, which drops the 40-second
    /// replay from the round trip and reports no rebase phase.
    #[test]
    fn a_recorded_rebase_start_times_the_rebase_phase() {
        let events = vec![
            patchset("1", 0, "ps-01", "b"),
            rebased_patchset("2", 100, "ps-02", "b2", Some(60)),
            gate_run("3", 130, "build", 30),
            integrated("4", 150, "ps-02"),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.rebase_seconds, Some(40));
        assert_eq!(landing.round_trip_seconds, 90);
        assert_eq!(landing.gate_seconds, 30);
        assert_eq!(landing.integration_seconds, 20);
        assert_eq!(landing.waiting_seconds, 0);
        assert_eq!(landing.dominant_phase, "rebase");
        assert!(landing.rebased);
    }

    /// Claim: an integration event that records when `arc land` started
    /// times the integration phase from that start, so the wait before the
    /// command was invoked counts as waiting. Rejects timing it from the last
    /// event before the integration, which charges the 300 seconds between
    /// the verdict and the command to integration.
    #[test]
    fn a_recorded_integrate_start_separates_the_wait_before_it() {
        let events = vec![
            patchset("1", 0, "ps-01", "b"),
            gate_run("2", 30, "build", 30),
            integrated_from("3", 340, "ps-01", Some(330)),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.integration_seconds, 10);
        assert_eq!(landing.integration_start, "recorded");
        assert_eq!(landing.waiting_seconds, 300);
        assert_eq!(landing.gate_seconds, 30);
        assert_eq!(landing.round_trip_seconds, 340);
        assert_eq!(landing.rebase_seconds, None);
    }

    /// Claim: a landing whose events record neither start reads exactly as
    /// the derivation without them: the window opens at the patchset and
    /// integration opens at the last event before it. Rejects treating an
    /// absent start as the window's opening, which charges the whole landing
    /// to integration.
    #[test]
    fn a_landing_without_recorded_starts_keeps_the_derived_phases() {
        let events = vec![
            patchset("1", 0, "ps-01", "b"),
            gate_run("2", 30, "build", 30),
            integrated("3", 340, "ps-01"),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.integration_start, "last-event");
        assert_eq!(landing.rebase_seconds, None);
        assert_eq!(landing.round_trip_seconds, 340);
        assert_eq!(landing.gate_seconds, 30);
        assert_eq!(landing.integration_seconds, 310);
        assert_eq!(landing.waiting_seconds, 0);
    }

    /// Claim: only an integration makes a landing. Rejects a zero-length row
    /// for a change that was snapshotted and verified but never integrated.
    /// Claim: a landing names the slot its change leased, so a kept checkout
    /// reads apart from an ordinary one; a change that leased none names
    /// nothing. Rejects a round trip that cannot tell the two apart.
    #[test]
    fn a_landing_names_the_slot_its_change_leased() {
        let leased = event(
            "0",
            -10,
            Payload::SlotLeased {
                root: "/pool".into(),
                slot: "slot-02".into(),
                path: "/pool/slot-02".into(),
                token: "t".into(),
            },
        );
        let mut events = vec![
            leased,
            patchset("1", 0, "ps-01", "b"),
            integrated("2", 20, "ps-01"),
        ];
        let landing = landing("c", "s", &events).expect("an integrated change lands");
        assert_eq!(landing.slot.as_deref(), Some("slot-02"));
        events.remove(0);
        let landing = landing_without_slot(&events);
        assert_eq!(landing, None, "a change without a lease named a slot");
    }

    fn landing_without_slot(events: &[Event]) -> Option<String> {
        landing("c", "s", events).and_then(|landing| landing.slot)
    }

    #[test]
    fn an_unintegrated_change_has_no_round_trip() {
        let events = vec![
            patchset("1", 0, "ps-01", "b"),
            gate_run("2", 100, "build", 100),
        ];
        assert_eq!(landing("c", "s", &events), None);
    }

    #[test]
    fn round_up_clean_snaps_to_ladder() {
        assert_eq!(round_up_clean(10), 30);
        assert_eq!(round_up_clean(65), 120);
        assert_eq!(round_up_clean(500), 600);
        assert_eq!(round_up_clean(90_000), 172_800);
    }

    #[test]
    fn nearest_rank_picks_expected_samples() {
        let sorted = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        assert_eq!(nearest_rank(&sorted, 0.5), 5);
        assert_eq!(nearest_rank(&sorted, 0.9), 9);
    }

    fn opened_event(id: &str, change_id: &str) -> Event {
        let mut ev = event(
            id,
            0,
            Payload::ChangeOpened {
                milestone_review_rounds: None,
                review_rounds: None,
                review_rounds_unlimited: false,
                final_round_max_lines: None,
                milestone_final_round_max_lines: None,
                dangerous: false,
                slug: change_id.into(),
                title: change_id.into(),
                profile: "local".into(),
                target_branch: "master".into(),
                branch: format!("arc/{change_id}"),
                base: "b".into(),
                worktree: None,
                worktree_created: false,
                worktree_owner_token: None,
                blocked_by: Vec::new(),
                tags: Vec::new(),
                journal_ref: None,
                journal_ref_digest: None,
                from_fork: None,
                inherited_brief_scaffold: None,
                inherited_must_read: Vec::new(),
                branch_created: None,
                checkout_host: None,
            },
        );
        ev.change_id = change_id.into();
        ev
    }

    fn with_identity(
        mut ev: Event,
        actor: &str,
        on_behalf_of: Option<&str>,
        harness: Option<&str>,
        model: Option<&str>,
        model_source: Option<ModelSource>,
    ) -> Event {
        ev.actor = actor.into();
        ev.on_behalf_of = on_behalf_of.map(str::to_string);
        ev.harness = harness.map(str::to_string);
        ev.model = model.map(str::to_string);
        ev.model_provenance.model_source = model_source;
        ev
    }

    fn ps_event(id: &str, seconds: i64, patchset_id: &str, head: &str) -> Event {
        event(
            id,
            seconds,
            Payload::PatchsetAdded {
                replayed_identical_from: None,
                budget_raise_ids: Vec::new(),
                patchset_id: patchset_id.into(),
                base: "b".into(),
                head: head.into(),
                merge_base: None,
                brief_ref: None,
                author_name: None,
                author_email: None,
                committer_name: None,
                committer_email: None,
                contributors: Vec::new(),
                inherited_authors: Vec::new(),
                claim_id: None,
                claim_actor: None,
                journal_refs: Vec::new(),
                thread: None,
                candidate: None,
                rebase_started_at: None,
                footprint: None,
            },
        )
    }

    fn verdict_event(id: &str, seconds: i64, patchset_id: &str, verdict: Verdict) -> Event {
        event(
            id,
            seconds,
            Payload::VerdictRecorded {
                basis: Default::default(),
                tiebreak_reviewer: None,
                tiebreak_target: None,
                dispositions: Vec::new(),
                receipt: None,
                forge_frontier: None,
                forge_sources: Vec::new(),
                patchset_id: patchset_id.into(),
                verdict,
                authority_observed: None,
                causes: Vec::new(),
                body: None,
                findings: Vec::new(),
                relation: None,
                provisional: None,
            },
        )
    }

    fn change_tuple(change_id: &str, events: Vec<Event>) -> (String, ChangeState, Vec<Event>) {
        let state = crate::state::reduce(&events).expect("fixture events reduce");
        (change_id.to_string(), state, events)
    }

    #[test]
    fn by_model_groups_canonical_coordinates_and_keeps_labels_separate() {
        let uuid_a = "01a1a5a7-08d2-7662-a98a-92deffb9a8ae";
        let uuid_b = "01a151ac-d0b4-7fe3-b00b-85d628eb83d3";
        let uuid_c = "01a0ff27-edd0-7722-8810-5f7aca8afe6c";

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(
                    opened_event("1", "c1"),
                    "lead",
                    None,
                    Some("codex"),
                    Some("gpt-6.1-sol#xhigh"),
                    Some(ModelSource::Resolved),
                ),
                with_identity(
                    ps_event("2", 10, "ps-01", "h1"),
                    "lead",
                    Some("codex:gpt-6.1-sol#xhigh"),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                with_identity(
                    verdict_event("3", 20, "ps-01", Verdict::Approved),
                    "lead",
                    Some(&format!("codex:{uuid_a}:gpt-6.1-sol#xhigh (reviewer)")),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                with_identity(
                    verdict_event("4", 25, "ps-01", Verdict::Approved),
                    "lead",
                    Some(&format!("codex:{uuid_c}")),
                    Some("claude"),
                    Some("gpt-6.1-sol#xhigh"),
                    Some(ModelSource::Flag),
                ),
                // Bare session id with invoker-resolved model stays separate
                // and must never borrow the invoker's Claude model.
                with_identity(
                    verdict_event("5", 30, "ps-01", Verdict::Approved),
                    "lead",
                    Some(&format!("codex:{uuid_b}")),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                // Label-only subjects stay separate verbatim.
                with_identity(
                    verdict_event("6", 35, "ps-01", Verdict::Approved),
                    "lead",
                    Some("codex-sol"),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                with_identity(
                    verdict_event("7", 40, "ps-01", Verdict::Approved),
                    "lead",
                    Some("Codex Sol Reviewer"),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                with_identity(
                    verdict_event("8", 45, "ps-01", Verdict::Approved),
                    "lead",
                    Some("gpt-6.1-sol#xhigh"),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                // Non-delegated event with no model stays unattributed.
                with_identity(
                    integrated("9", 50, "ps-01"),
                    "Lucas Gabriel",
                    None,
                    Some("claude"),
                    None,
                    None,
                ),
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        // Canonical coordinate combines non-delegated harness:model, direct
        // on_behalf_of coordinate, session:model subject, and bare session with
        // explicit --model flag.
        let sol = by_id["codex:gpt-6.1-sol#xhigh"];
        assert_eq!(sol.identity_kind, "coordinate");
        assert_eq!(sol.changes, 1);
        assert_eq!(sol.patchsets, 1);
        assert_eq!(sol.verdicts, 2);

        // Label-only and bare-session rows remain distinct, never merged.
        for label in [
            "codex-sol",
            "Codex Sol Reviewer",
            "gpt-6.1-sol#xhigh",
            &format!("codex:{uuid_b}"),
        ] {
            let row = by_id[label];
            assert_eq!(row.identity_kind, "label", "{label}");
            assert_eq!(row.verdicts, 1, "{label}");
        }

        // Invoker's Claude model was never attributed to delegated events.
        assert!(!by_id.contains_key("claude:claude-opus-5-5#high"));

        let unattr = by_id[UNATTRIBUTED];
        assert_eq!(unattr.identity_kind, "unattributed");
        assert_eq!(unattr.changes, 1);
    }

    #[test]
    fn by_model_rates_exclude_open_closed_and_superseded_as_specified() {
        let model = |ev: Event| {
            with_identity(
                ev,
                "exec",
                None,
                Some("codex"),
                Some("gpt-6.1-sol#xhigh"),
                Some(ModelSource::Resolved),
            )
        };
        let reviewer = |ev: Event| {
            with_identity(
                ev,
                "rev",
                None,
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            )
        };

        // c1: integrated, ps-01 approved on first pass.
        let c1 = change_tuple(
            "c1",
            vec![
                model(opened_event("1", "c1")),
                model(ps_event("2", 10, "ps-01", "h1")),
                reviewer(verdict_event("3", 20, "ps-01", Verdict::Approved)),
                model(integrated("4", 30, "ps-01")),
            ],
        );
        // c2: integrated after 1 rework round (NOT first-pass approved).
        let c2 = change_tuple(
            "c2",
            vec![
                model(opened_event("1", "c2")),
                model(ps_event("2", 10, "ps-01", "h1")),
                reviewer(verdict_event("3", 20, "ps-01", Verdict::ChangesRequested)),
                model(ps_event("4", 30, "ps-02", "h2")),
                reviewer(verdict_event("5", 40, "ps-02", Verdict::Approved)),
                model(integrated("6", 50, "ps-02")),
            ],
        );
        // c3: abandoned after changes requested.
        let c3 = change_tuple(
            "c3",
            vec![
                model(opened_event("1", "c3")),
                model(ps_event("2", 10, "ps-01", "h1")),
                reviewer(verdict_event("3", 20, "ps-01", Verdict::ChangesRequested)),
                model(event(
                    "4",
                    30,
                    Payload::ChangeClosed {
                        outcome: Closure::Abandoned,
                        integrated_commit: None,
                        superseded_by: None,
                    },
                )),
            ],
        );
        // c4: closed (asserted integration, no arc merge) with ps-01 approved.
        let c4 = change_tuple(
            "c4",
            vec![
                model(opened_event("1", "c4")),
                model(ps_event("2", 10, "ps-01", "h1")),
                reviewer(verdict_event("3", 20, "ps-01", Verdict::Approved)),
                model(event(
                    "4",
                    30,
                    Payload::IntegrationAsserted {
                        integrated_commit: "m".into(),
                        source_patchset_id: "ps-01".into(),
                        source_head: "h1".into(),
                        target_branch: "master".into(),
                        target_before: Some("b".into()),
                        external_reference: None,
                        correspondence: Vec::new(),
                    },
                )),
            ],
        );
        // c5: superseded without approval.
        let c5 = change_tuple(
            "c5",
            vec![
                model(opened_event("1", "c5")),
                model(ps_event("2", 10, "ps-01", "h1")),
                model(event(
                    "3",
                    20,
                    Payload::ChangeClosed {
                        outcome: Closure::Superseded,
                        integrated_commit: None,
                        superseded_by: Some("c1".into()),
                    },
                )),
            ],
        );
        // c6: open with ps-01 approved — excluded from both rates.
        let c6 = change_tuple(
            "c6",
            vec![
                model(opened_event("1", "c6")),
                model(ps_event("2", 10, "ps-01", "h1")),
                reviewer(verdict_event("3", 20, "ps-01", Verdict::Approved)),
            ],
        );
        // c7: open-only model — both rates must be None (0/0).
        let c7 = change_tuple(
            "c7",
            vec![
                with_identity(
                    opened_event("1", "c7"),
                    "exec",
                    None,
                    Some("antigravity"),
                    Some("gemini-4-neon#high"),
                    Some(ModelSource::Resolved),
                ),
                with_identity(
                    ps_event("2", 10, "ps-01", "h1"),
                    "exec",
                    None,
                    Some("antigravity"),
                    Some("gemini-4-neon#high"),
                    Some(ModelSource::Resolved),
                ),
            ],
        );

        let rows = summarize_by_model(&[c1, c2, c3, c4, c5, c6, c7]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        let sol = by_id["codex:gpt-6.1-sol#xhigh"];
        assert_eq!(sol.changes, 6);
        assert_eq!(
            sol.changes_by_state,
            ChangesByState {
                integrated: 2,
                abandoned: 1,
                closed: 1,
                superseded: 1,
                open: 1,
            }
        );
        // Land rate: 2 integrated / (2 integrated + 1 abandoned) = 2/3.
        assert_eq!(sol.land_rate.count, 2);
        assert_eq!(sol.land_rate.of, 3);
        assert!((sol.land_rate.rate.unwrap() - (2.0 / 3.0)).abs() < 1e-12);
        // First-patchset approval: closed-out changes are c1..=c5 (5 changes);
        // c1 and c4 had ps-01 approved without rework (c6 is open, excluded).
        assert_eq!(sol.first_patchset_approval.count, 2);
        assert_eq!(sol.first_patchset_approval.of, 5);
        assert!((sol.first_patchset_approval.rate.unwrap() - 0.4).abs() < 1e-12);
        assert_eq!(sol.patchsets, 7);
        assert_eq!(sol.rework_rounds_caused, 1);

        let gem = by_id["antigravity:gemini-4-neon#high"];
        assert_eq!(gem.changes, 1);
        assert_eq!(gem.changes_by_state.open, 1);
        assert_eq!(gem.land_rate, Rate::new(0, 0));
        assert_eq!(gem.first_patchset_approval, Rate::new(0, 0));
        assert_eq!(format_rate(&gem.land_rate), "   n/a (0/0)");
    }

    #[test]
    fn by_model_patchset_contributors_credit_authors_not_recording_lead() {
        let mut ps = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "opus-lead",
            None,
            Some("claude"),
            Some("claude-opus-5-5#high"),
            Some(ModelSource::Resolved),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ref mut inherited_authors,
            ..
        } = ps.payload
        {
            contributors.push("codex:01a1d771-d401-7bd0-8b41-dd9ce2d9410a".into());
            inherited_authors.push(DebtIdentity::new(
                "codex:01a1d771-d401-7bd0-8b41-dd9ce2d9410a".into(),
                None,
                Some("codex".into()),
                Some("gpt-6.1-sol#xhigh".into()),
                Some("01a1d771-d401-7bd0-8b41-dd9ce2d9410a".into()),
            ));
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "opus-lead", None, None, None, None),
                ps,
                with_identity(
                    verdict_event("3", 20, "ps-01", Verdict::Approved),
                    "opus-lead",
                    None,
                    None,
                    None,
                    None,
                ),
                with_identity(
                    integrated("4", 30, "ps-01"),
                    "opus-lead",
                    None,
                    None,
                    None,
                    None,
                ),
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("claude:claude-opus-5-5#high"));
        let sol = by_id["codex:gpt-6.1-sol#xhigh"];
        assert_eq!(sol.identity_kind, "coordinate");
        assert_eq!(sol.patchsets, 1);
        assert_eq!(sol.changes_by_state.integrated, 1);
        assert_eq!(sol.land_rate, Rate::new(1, 1));
        assert_eq!(sol.first_patchset_approval, Rate::new(1, 1));
    }

    #[test]
    fn by_model_does_not_replace_unrelated_contributor_with_delegated_model() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let session_contrib = format!("codex:{uuid}");
        let mut ps = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some("codex:gpt-guess#high"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps.payload
        {
            contributors.push(session_contrib.clone());
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps,
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("codex:gpt-guess#high"));
        let row = by_id[session_contrib.as_str()];
        assert_eq!(row.identity_kind, "label");
        assert_eq!(row.patchsets, 1);
    }

    #[test]
    fn by_model_applies_flag_model_to_exact_session_contributor_on_shared_patchset() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let session_contrib = format!("codex:{uuid}");
        let mut ps = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some(&session_contrib),
            Some("claude"),
            Some("gpt-flag#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps.payload
        {
            contributors.push(session_contrib.clone());
            contributors.push("other".into());
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps,
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        let flagged = by_id["codex:gpt-flag#high"];
        assert_eq!(flagged.identity_kind, "coordinate");
        assert_eq!(flagged.patchsets, 1);
        let other = by_id["other"];
        assert_eq!(other.identity_kind, "label");
        assert_eq!(other.patchsets, 1);
        assert!(!by_id.contains_key(session_contrib.as_str()));
    }

    #[test]
    fn by_model_never_pairs_delegated_subject_model_with_recorder_harness() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let obo = format!("codex:{uuid}:gpt-test#high");
        let mut ps = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some(&obo),
            Some("claude"),
            Some("gpt-test#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps.payload
        {
            contributors.push("lead".into());
            contributors.push("other".into());
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps,
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("claude:gpt-test#high"));
        assert_eq!(by_id["lead"].identity_kind, "label");
        assert_eq!(by_id["lead"].patchsets, 1);
        assert_eq!(by_id["other"].identity_kind, "label");
        assert_eq!(by_id["other"].patchsets, 1);
    }

    #[test]
    fn by_model_normalizes_session_form_contributor_coordinates() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let session_coord = format!("codex:{uuid}:gpt-contributor#high");
        let mut ps = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            None,
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps.payload
        {
            contributors.push(session_coord.clone());
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps,
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key(session_coord.as_str()));
        let row = by_id["codex:gpt-contributor#high"];
        assert_eq!(row.identity_kind, "coordinate");
        assert_eq!(row.patchsets, 1);
    }

    #[test]
    fn by_model_excludes_reworked_ps01_from_first_patchset_approval_even_after_earlier_approval() {
        let model = |ev: Event| {
            with_identity(
                ev,
                "exec",
                None,
                Some("codex"),
                Some("gpt-6.1-sol#xhigh"),
                Some(ModelSource::Resolved),
            )
        };
        let rev_a = |ev: Event| {
            with_identity(
                ev,
                "rev-a",
                None,
                Some("claude"),
                Some("claude-opus-5-5#high"),
                Some(ModelSource::Resolved),
            )
        };
        let rev_b = |ev: Event| {
            with_identity(
                ev,
                "rev-b",
                None,
                Some("claude"),
                Some("claude-opus-5-5#xhigh"),
                Some(ModelSource::Resolved),
            )
        };

        let c1 = change_tuple(
            "c1",
            vec![
                model(opened_event("1", "c1")),
                model(ps_event("2", 10, "ps-01", "h1")),
                rev_a(verdict_event("3", 20, "ps-01", Verdict::Approved)),
                rev_b(verdict_event("4", 30, "ps-01", Verdict::ChangesRequested)),
                model(ps_event("5", 40, "ps-02", "h2")),
                rev_b(verdict_event("6", 50, "ps-02", Verdict::Approved)),
                model(event(
                    "7",
                    60,
                    Payload::ChangeClosed {
                        outcome: Closure::Abandoned,
                        integrated_commit: None,
                        superseded_by: None,
                    },
                )),
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        let sol = by_id["codex:gpt-6.1-sol#xhigh"];
        assert_eq!(sol.rework_rounds_caused, 1);
        assert_eq!(sol.first_patchset_approval, Rate::new(0, 1));
    }

    #[test]
    fn by_model_preserves_whitespace_distinct_labels_verbatim() {
        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(
                    opened_event("1", "c1"),
                    "lead",
                    Some("  Label  "),
                    None,
                    None,
                    None,
                ),
                with_identity(
                    ps_event("2", 10, "ps-01", "h1"),
                    "lead",
                    Some("Label"),
                    None,
                    None,
                    None,
                ),
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert_eq!(by_id["  Label  "].identity_kind, "label");
        assert_eq!(by_id["  Label  "].patchsets, 0);
        assert_eq!(by_id["Label"].identity_kind, "label");
        assert_eq!(by_id["Label"].patchsets, 1);
    }

    #[test]
    fn by_model_clean_rebase_does_not_credit_delegated_model_to_recorder_harness() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let obo = format!("codex:{uuid}:gpt-carry#high");

        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some(&obo),
            Some("claude"),
            Some("gpt-carry#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push("lead".into());
            contributors.push("helper".into());
        }

        // Clean rebase carries `inherited_authors` built from `ps-01`'s
        // `authoring_coordinates`, which paired `lead`'s `claude` harness with
        // the delegated subject's `gpt-carry#high` model.
        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some(&obo),
            Some("claude"),
            Some("gpt-carry#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ref mut inherited_authors,
            ..
        } = ps2.payload
        {
            contributors.push("lead".into());
            contributors.push("helper".into());
            inherited_authors.push(DebtIdentity::new(
                "lead".into(),
                None,
                Some("claude".into()),
                Some("gpt-carry#high".into()),
                Some("s".into()),
            ));
            inherited_authors.push(DebtIdentity::new("helper".into(), None, None, None, None));
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("claude:gpt-carry#high"));
        assert_eq!(by_id["lead"].identity_kind, "label");
        assert_eq!(by_id["lead"].patchsets, 2);
        assert_eq!(by_id["helper"].identity_kind, "label");
        assert_eq!(by_id["helper"].patchsets, 2);
    }

    #[test]
    fn by_model_later_snapshot_reuses_earlier_exact_session_coordinate() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let bare = format!("codex:{uuid}");
        let obo = format!("codex:{uuid}:gpt-repeat#high");

        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some(&obo),
            Some("claude"),
            Some("gpt-repeat#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push(bare.clone());
            contributors.push("helper".into());
        }

        // Second snapshot omits `--on-behalf-of` / `--model`, so snapshot
        // represents the bare first contributor `codex:<uuid>`.
        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some(&bare),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps2.payload
        {
            contributors.push(bare.clone());
            contributors.push("helper".into());
        }

        let c1 = change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
            ],
        );

        let rows = summarize_by_model(&[c1]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key(bare.as_str()));
        let coord = by_id["codex:gpt-repeat#high"];
        assert_eq!(coord.identity_kind, "coordinate");
        assert_eq!(coord.changes, 1);
        assert_eq!(coord.patchsets, 2);
        let helper = by_id["helper"];
        assert_eq!(helper.identity_kind, "label");
        assert_eq!(helper.changes, 1);
        assert_eq!(helper.patchsets, 2);
    }

    #[test]
    fn by_model_long_clean_rebase_chain_runs_in_linear_time_for_legit_and_poisoned_replays() {
        // 30 legitimate recorder replays — exponential recursion would take
        // minutes/hours; single-pass history completes in milliseconds.
        let mut legit_events = vec![with_identity(
            opened_event("0", "legit"),
            "lead",
            None,
            None,
            None,
            None,
        )];
        let mut ps1 = with_identity(
            ps_event("1", 10, "ps-01", "h1"),
            "lead",
            None,
            Some("claude"),
            Some("claude-probe#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push("lead".into());
            contributors.push("helper".into());
        }
        legit_events.push(ps1);
        for i in 2..=31 {
            let mut replay = with_identity(
                ps_event(
                    &i.to_string(),
                    i as i64 * 10,
                    &format!("ps-{i:02}"),
                    &format!("h{i}"),
                ),
                "lead",
                None,
                Some("claude"),
                None,
                None,
            );
            if let Payload::PatchsetAdded {
                ref mut contributors,
                ref mut inherited_authors,
                ..
            } = replay.payload
            {
                contributors.push("lead".into());
                contributors.push("helper".into());
                inherited_authors.push(DebtIdentity::new(
                    "lead".into(),
                    None,
                    Some("claude".into()),
                    Some("claude-probe#high".into()),
                    Some("s".into()),
                ));
                inherited_authors.push(DebtIdentity::new("helper".into(), None, None, None, None));
            }
            legit_events.push(replay);
        }

        // 30 delegated-poison replays — must stay linear AND emit no phantom
        // `claude:gpt-carry#high` coordinate.
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let obo = format!("codex:{uuid}:gpt-carry#high");
        let mut poisoned_events = vec![with_identity(
            opened_event("0", "poisoned"),
            "lead",
            None,
            None,
            None,
            None,
        )];
        let mut p1 = with_identity(
            ps_event("1", 10, "ps-01", "p1"),
            "lead",
            Some(&obo),
            Some("claude"),
            Some("gpt-carry#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = p1.payload
        {
            contributors.push("lead".into());
            contributors.push("helper".into());
        }
        poisoned_events.push(p1);
        for i in 2..=31 {
            let mut replay = with_identity(
                ps_event(
                    &i.to_string(),
                    i as i64 * 10,
                    &format!("ps-{i:02}"),
                    &format!("p{i}"),
                ),
                "lead",
                Some(&obo),
                Some("claude"),
                Some("gpt-carry#high"),
                Some(ModelSource::Flag),
            );
            if let Payload::PatchsetAdded {
                ref mut contributors,
                ref mut inherited_authors,
                ..
            } = replay.payload
            {
                contributors.push("lead".into());
                contributors.push("helper".into());
                inherited_authors.push(DebtIdentity::new(
                    "lead".into(),
                    None,
                    Some("claude".into()),
                    Some("gpt-carry#high".into()),
                    Some("s".into()),
                ));
                inherited_authors.push(DebtIdentity::new("helper".into(), None, None, None, None));
            }
            poisoned_events.push(replay);
        }

        let start = std::time::Instant::now();
        let rows = summarize_by_model(&[
            change_tuple("legit", legit_events),
            change_tuple("poisoned", poisoned_events),
        ]);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "rebase chain attribution took {:?}",
            start.elapsed()
        );
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("claude:gpt-carry#high"));
        assert_eq!(by_id["claude:claude-probe#high"].patchsets, 31);
        assert_eq!(by_id["lead"].identity_kind, "label");
        assert_eq!(by_id["lead"].patchsets, 31);
        assert_eq!(by_id["helper"].patchsets, 62);
    }

    #[test]
    fn by_model_exact_and_explicit_session_contributors_are_never_masked_by_aliases() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d9410a";
        let bare = format!("codex:{uuid}");
        let probe = format!("codex:{uuid}:gpt-probe#high");
        let newer = format!("codex:{uuid}:gpt-new#medium");

        // Case 1: two explicit models sharing one session UUID credit BOTH coordinates.
        let mut ps_two = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some(&probe),
            Some("claude"),
            Some("gpt-probe#high"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps_two.payload
        {
            contributors.push(probe.clone());
            contributors.push(newer.clone());
        }

        // Case 2: bare session followed by explicit session-qualified model
        // resolves to the explicit coordinate without emitting raw labels.
        let mut ps_mixed = with_identity(
            ps_event("2", 10, "ps-01", "h2"),
            "lead",
            Some(&bare),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps_mixed.payload
        {
            contributors.push(bare.clone());
            contributors.push(probe.clone());
        }

        let rows_two = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps_two,
            ],
        )]);
        let by_id_two: BTreeMap<&str, &ModelStats> =
            rows_two.iter().map(|r| (r.identity.as_str(), r)).collect();
        assert_eq!(
            by_id_two["codex:gpt-probe#high"].identity_kind,
            "coordinate"
        );
        assert_eq!(by_id_two["codex:gpt-probe#high"].patchsets, 1);
        assert_eq!(
            by_id_two["codex:gpt-new#medium"].identity_kind,
            "coordinate"
        );
        assert_eq!(by_id_two["codex:gpt-new#medium"].patchsets, 1);

        let rows_mixed = summarize_by_model(&[change_tuple(
            "c2",
            vec![
                with_identity(opened_event("1", "c2"), "lead", None, None, None, None),
                ps_mixed,
            ],
        )]);
        let by_id_mixed: BTreeMap<&str, &ModelStats> = rows_mixed
            .iter()
            .map(|r| (r.identity.as_str(), r))
            .collect();
        assert!(!by_id_mixed.contains_key(bare.as_str()));
        assert!(!by_id_mixed.contains_key(probe.as_str()));
        assert_eq!(
            by_id_mixed["codex:gpt-probe#high"].identity_kind,
            "coordinate"
        );
        assert_eq!(by_id_mixed["codex:gpt-probe#high"].patchsets, 1);
    }

    #[test]
    fn by_model_preserves_session_ambiguity_after_multi_model_snapshot() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94199";
        let bare = format!("codex:{uuid}");
        let alpha = format!("codex:{uuid}:gpt-alpha#high");
        let beta = format!("codex:{uuid}:gpt-beta#medium");

        for order in [[alpha.clone(), beta.clone()], [beta.clone(), alpha.clone()]] {
            let mut ps1 = with_identity(
                ps_event("2", 10, "ps-01", "h1"),
                "lead",
                Some("observer"),
                Some("claude"),
                None,
                None,
            );
            if let Payload::PatchsetAdded {
                ref mut contributors,
                ..
            } = ps1.payload
            {
                contributors.extend(order);
            }

            let mut ps2 = with_identity(
                ps_event("3", 20, "ps-02", "h2"),
                "lead",
                Some("observer"),
                Some("claude"),
                None,
                None,
            );
            if let Payload::PatchsetAdded {
                ref mut contributors,
                ..
            } = ps2.payload
            {
                contributors.push(bare.clone());
            }

            let rows = summarize_by_model(&[change_tuple(
                "c1",
                vec![
                    with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                    ps1,
                    ps2,
                ],
            )]);
            let by_id: BTreeMap<&str, &ModelStats> =
                rows.iter().map(|r| (r.identity.as_str(), r)).collect();

            assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
            assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
            assert_eq!(by_id["codex:gpt-beta#medium"].identity_kind, "coordinate");
            assert_eq!(by_id["codex:gpt-beta#medium"].patchsets, 1);
            assert_eq!(by_id[bare.as_str()].identity_kind, "label");
            assert_eq!(by_id[bare.as_str()].patchsets, 1);
        }
    }

    #[test]
    fn by_model_current_ambiguous_session_blocks_prior_session_fallback() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94999";
        let bare = format!("codex:{uuid}");
        let prior = format!("codex:{uuid}:gpt-prior#low");
        let alpha = format!("codex:{uuid}:gpt-alpha#high");
        let beta = format!("codex:{uuid}:gpt-beta#medium");

        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push(prior);
        }

        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps2.payload
        {
            contributors.push(alpha);
            contributors.push(beta);
            contributors.push(bare.clone());
        }

        let rows = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
            ],
        )]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert_eq!(by_id["codex:gpt-prior#low"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-prior#low"].patchsets, 1);
        assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
        assert_eq!(by_id["codex:gpt-beta#medium"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-beta#medium"].patchsets, 1);
        assert_eq!(by_id[bare.as_str()].identity_kind, "label");
        assert_eq!(by_id[bare.as_str()].patchsets, 1);
    }

    #[test]
    fn by_model_mixed_source_session_ambiguity_persists_to_later_snapshot() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
        let bare = format!("codex:{uuid}");
        let prior = format!("codex:{uuid}:gpt-prior#low");
        let alpha = format!("codex:{uuid}:gpt-alpha#high");
        let beta = format!("codex:{uuid}:gpt-beta#medium");

        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push(prior);
        }

        // ps-02: represented subject names `beta` while explicit peer names
        // `alpha` alongside bare `S` -> `alpha` gets 1 ps, bare `S` gets 1 ps,
        // `beta` is NOT credited as contributor, AND `S` becomes Ambiguous in
        // history.
        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some(&beta),
            Some("claude"),
            Some("gpt-beta#medium"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps2.payload
        {
            contributors.push(alpha);
            contributors.push(bare.clone());
        }

        // ps-03: bare `S` alone with no new model evidence must stay bare label
        // (2 total patchsets on bare `S`, still 1 on `alpha`).
        let mut ps3 = with_identity(
            ps_event("4", 30, "ps-03", "h3"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps3.payload
        {
            contributors.push(bare.clone());
        }

        let rows = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
                ps3,
            ],
        )]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("codex:gpt-beta#medium"));
        assert_eq!(by_id["codex:gpt-prior#low"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-prior#low"].patchsets, 1);
        assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
        assert_eq!(by_id[bare.as_str()].identity_kind, "label");
        assert_eq!(by_id[bare.as_str()].patchsets, 2);
    }

    #[test]
    fn by_model_labeled_session_alias_with_flag_model_conflicts_on_current_and_next_snapshot() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
        let bare = format!("codex:{uuid}");
        let alias = format!("{bare} (alias)");
        let alpha = format!("codex:{uuid}:gpt-alpha#high");

        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some(&alias),
            Some("claude"),
            Some("gpt-beta#medium"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push(alpha);
            contributors.push(bare.clone());
        }

        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps2.payload
        {
            contributors.push(bare.clone());
        }

        let rows = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
            ],
        )]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert!(!by_id.contains_key("codex:gpt-beta#medium"));
        assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
        assert_eq!(by_id[bare.as_str()].identity_kind, "label");
        assert_eq!(by_id[bare.as_str()].patchsets, 2);
    }

    #[test]
    fn by_model_recorder_bound_session_alias_conflicts_on_current_and_next_snapshot() {
        let uuid = "01a1d771-d401-7bd0-8b41-dd9ce2d94121";
        let bare = format!("codex:{uuid}");
        let alias = format!("{bare} (alias)");
        let alpha = format!("codex:{uuid}:gpt-alpha#high");

        let mut ps1 = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            &alias,
            None,
            Some("codex"),
            Some("gpt-beta#medium"),
            Some(ModelSource::Flag),
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps1.payload
        {
            contributors.push(alias.clone());
            contributors.push(alpha);
            contributors.push(bare.clone());
        }

        let mut ps2 = with_identity(
            ps_event("3", 20, "ps-02", "h2"),
            "lead",
            Some("observer"),
            Some("claude"),
            None,
            None,
        );
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps2.payload
        {
            contributors.push(bare.clone());
        }

        let rows = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(opened_event("1", "c1"), "lead", None, None, None, None),
                ps1,
                ps2,
            ],
        )]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();

        assert_eq!(by_id["codex:gpt-beta#medium"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-beta#medium"].patchsets, 1);
        assert_eq!(by_id["codex:gpt-alpha#high"].identity_kind, "coordinate");
        assert_eq!(by_id["codex:gpt-alpha#high"].patchsets, 1);
        assert_eq!(by_id[bare.as_str()].identity_kind, "label");
        assert_eq!(by_id[bare.as_str()].patchsets, 2);
    }

    #[test]
    fn by_model_marks_historical_placeholder_labels_and_keeps_recorder_separate() {
        // Historical placeholder subjects and colon-form non-coordinates get marked
        // `(historical label)` in text output, even when truncated.
        assert_eq!(
            format_by_model_identity("codex:unknown", "label", BY_MODEL_IDENTITY_WIDTH),
            "codex:unknown (historical label)"
        );
        assert_eq!(
            format_by_model_identity("unknown", "label", BY_MODEL_IDENTITY_WIDTH),
            "unknown (historical label)"
        );
        let long_placeholder = "codex:019f0000-0000-7000-8000-000000000002:unknown";
        let formatted_long =
            format_by_model_identity(long_placeholder, "label", BY_MODEL_IDENTITY_WIDTH);
        assert!(
            formatted_long.ends_with(" (historical label)")
                && formatted_long.chars().count() <= BY_MODEL_IDENTITY_WIDTH,
            "{formatted_long}"
        );

        // Same-looking prefix: real coordinate stays unmarked while placeholder
        // label keeps its `(historical label)` marker.
        let real_long = "codex:very-long-model-name-0123456789#high";
        let bad_long = "codex:very-long-model-name-0123456789#unknown";
        let formatted_real =
            format_by_model_identity(real_long, "coordinate", BY_MODEL_IDENTITY_WIDTH);
        let formatted_bad = format_by_model_identity(bad_long, "label", BY_MODEL_IDENTITY_WIDTH);
        assert!(
            !formatted_real.contains("(historical label)"),
            "{formatted_real}"
        );
        assert!(
            formatted_bad.ends_with(" (historical label)"),
            "{formatted_bad}"
        );

        // Normal free-form labels, persons, and `(unattributed)` stay unmarked.
        assert_eq!(
            format_by_model_identity("codex-sol", "label", BY_MODEL_IDENTITY_WIDTH),
            "codex-sol"
        );
        assert_eq!(
            format_by_model_identity(
                "Alice <alice@example.com>",
                "label",
                BY_MODEL_IDENTITY_WIDTH
            ),
            "Alice <alice@example.com>"
        );
        assert_eq!(
            format_by_model_identity("(unattributed)", "unattributed", BY_MODEL_IDENTITY_WIDTH),
            "(unattributed)"
        );

        // A placeholder subject paired with `--model` must NEVER be promoted as
        // a bare session id into a canonical coordinate.
        let key = identity_from_subject("codex:unknown", Some("gpt-5#high"));
        assert_eq!(key.kind, IdentityKind::Label);
        assert_eq!(key.identity, "codex:unknown");

        // Delegated historical placeholder keeps recorder evidence completely separate.
        let mut ps = with_identity(
            ps_event("2", 10, "ps-01", "h1"),
            "lead",
            Some("codex:unknown"),
            Some("claude"),
            Some("claude-opus-5-5#high"),
            Some(ModelSource::Resolved),
        );
        ps.model_provenance.recorder_model = Some("claude-opus-5-5#high".into());
        if let Payload::PatchsetAdded {
            ref mut contributors,
            ..
        } = ps.payload
        {
            contributors.push("codex:unknown".into());
            contributors.push("lead".into());
        }
        let rows = summarize_by_model(&[change_tuple(
            "c1",
            vec![
                with_identity(
                    opened_event("1", "c1"),
                    "lead",
                    Some("codex:unknown"),
                    Some("claude"),
                    Some("claude-opus-5-5#high"),
                    Some(ModelSource::Resolved),
                ),
                ps,
            ],
        )]);
        let by_id: BTreeMap<&str, &ModelStats> =
            rows.iter().map(|r| (r.identity.as_str(), r)).collect();
        assert_eq!(by_id["codex:unknown"].identity_kind, "label");
        assert_eq!(by_id["codex:unknown"].patchsets, 1);
        assert_eq!(
            by_id["claude:claude-opus-5-5#high"].identity_kind,
            "coordinate"
        );
        assert_eq!(by_id["claude:claude-opus-5-5#high"].patchsets, 1);
    }

    #[test]
    fn atomic_landing_closures_appear_in_windowed_changes_and_by_model() {
        use crate::store::LocalEvent;

        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::for_tests(&tmp.path().join("store"));
        let change_id = "chg-atomic-land".to_string();

        let mut opened = LocalEvent::draft(
            serde_json::from_value(serde_json::json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": "",
                "repository_id": "repo",
                "change_id": change_id,
                "actor": "author",
                "harness": "codex",
                "model": "gpt-5#high",
                "created_at": "2026-10-01T10:00:00Z",
                "event_type": "change-opened",
                "slug": "atomic-landed",
                "title": "Atomic landed change",
                "profile": "default",
                "branch": "arc/atomic-landed",
                "target_branch": "master",
                "base": "1111111111111111111111111111111111111111",
            }))
            .unwrap(),
        );
        store.append_local_event(&mut opened).unwrap();

        let mut patchset = LocalEvent::draft(
            serde_json::from_value(serde_json::json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": "",
                "repository_id": "repo",
                "change_id": change_id,
                "actor": "author",
                "harness": "codex",
                "model": "gpt-5#high",
                "created_at": "2026-10-01T11:00:00Z",
                "event_type": "patchset-added",
                "patchset_id": "ps-01",
                "head": "2222222222222222222222222222222222222222",
                "base": "1111111111111111111111111111111111111111",
            }))
            .unwrap(),
        );
        store.append_local_event(&mut patchset).unwrap();

        let mut landing = LocalEvent::draft(
            serde_json::from_value(serde_json::json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": "",
                "repository_id": "repo",
                "change_id": Store::REPOSITORY_SCOPE,
                "actor": "integrator",
                "harness": "claude",
                "model": "claude-opus-5-5#high",
                "created_at": "2026-10-05T12:00:00Z",
                "event_type": "landing-completed",
                "attempt": "attempt-1",
                "target_branch": "master",
                "target_before": "1111111111111111111111111111111111111111",
                "target_after": "4444444444444444444444444444444444444444",
                "tree": "3333333333333333333333333333333333333333",
                "gate_evidence": {},
                "members": [{
                    "change_id": change_id,
                    "closure_event_id": "09zlanded00000000000000001",
                    "source_patchset_id": "ps-01",
                    "source_head": "2222222222222222222222222222222222222222",
                    "range_base": "1111111111111111111111111111111111111111",
                    "integrated_commit": "4444444444444444444444444444444444444444",
                    "authorization": {
                        "gate_evidence": {},
                        "prerequisites": [],
                        "blocking_findings": [],
                        "holds": [],
                        "gates": {},
                        "policy": {
                            "forbid_self_approval": true,
                            "require_declared_actor": false,
                            "provenance_git_identity": "warn"
                        }
                    }
                }]
            }))
            .unwrap(),
        );
        store.append_local_repository_event(&mut landing).unwrap();

        let window =
            StatsWindow::parse(Some("2026-10-05T00:00:00Z"), Some("2026-10-06T00:00:00Z")).unwrap();
        let ids = vec![change_id];

        // Windowed `arc stats` must include the change whose atomic landing
        // fell inside the window even though all change-local events predate it.
        let (changes, _) = collect_windowed_changes(&store, &ids, &window, None).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].slug, "atomic-landed");
        assert_eq!(changes[0].state, "closed");
        assert_eq!(changes[0].wall_time_seconds, Some(4 * 86_400 + 7_200));

        // Both windowed and unwindowed `by_model` must credit the atomic
        // landing's integrator via the derived ChangeIntegrated event.
        let loaded = load_by_model_changes(&store, &ids).unwrap();
        let windowed_rows = summarize_by_model_windowed(&loaded, &window);
        let windowed_by_id: BTreeMap<&str, &ModelStats> = windowed_rows
            .iter()
            .map(|row| (row.identity.as_str(), row))
            .collect();
        let integrator = windowed_by_id
            .get("claude:claude-opus-5-5#high")
            .expect("atomic landing integrator must appear in windowed by_model");
        assert_eq!(integrator.changes, 1);
        assert_eq!(integrator.changes_by_state.integrated, 1);
        assert!(!windowed_by_id.contains_key("codex:gpt-5#high"));

        let all_rows = summarize_by_model(&loaded);
        let all_by_id: BTreeMap<&str, &ModelStats> = all_rows
            .iter()
            .map(|row| (row.identity.as_str(), row))
            .collect();
        assert_eq!(all_by_id["codex:gpt-5#high"].changes_by_state.integrated, 1);
        assert_eq!(
            all_by_id["claude:claude-opus-5-5#high"]
                .changes_by_state
                .integrated,
            1
        );
    }
}
