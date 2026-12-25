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

mod by_model;
mod provenance;
mod reviews;
mod rework;
mod round_trips;
pub(in crate::commands) use by_model::*;
use provenance::*;
use reviews::*;
use rework::*;
pub(in crate::commands) use round_trips::*;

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
mod tests;
