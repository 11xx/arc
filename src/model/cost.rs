use super::*;

/// One session's consumption as one read measured it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostFacts {
    /// The reader that measured the session: tapes' core library and the
    /// revision arc pins it at.
    pub reader: String,
    /// The normalization arc applied to the reader's answer.
    pub calculation: String,
    /// Bytes of the source the read observed.
    pub frontier: u64,
    /// `sha256:` over the observed source prefix, when the reader pinned one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// What the counters are, as tapes names it: `recorded-total` or
    /// `summed-requests`. Absent when the source recorded no counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    /// How much of the session the counters cover: `session`, `read-window`
    /// or `since-reset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<String>,
    /// Earliest observed source timestamp, including copied recording turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_started_at: Option<DateTime<Utc>>,
    /// The read could not establish the source's complete opening boundary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_start_uncertain: bool,
    /// Completeness and validity gaps per counter category and `usd`.
    /// Absence means category coverage was not retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity_gaps: Option<BTreeMap<String, Vec<String>>>,
    /// Token counters by tapes' categories. Reasoning is a subset of output.
    #[serde(default)]
    pub counters: CostCounters,
    /// Recorded relatives and any uncertainty in the lineage read.
    /// Absence means lineage was not retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<CostLineage>,
    /// The dollar figure the harness wrote: a harness-calculated estimate
    /// with an unknown pricing basis, never a charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_estimate_usd: Option<f64>,
    /// Why the measurement is incomplete. Empty when it covers the session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incomplete: Vec<String>,
    /// Which records the counters select where a recording keeps more than
    /// one conversation path: `active-branch` or `retained-branches`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<String>,
    /// The counters restated in tapes' disjoint categories, which add across
    /// harnesses. Absence means they were not retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disjoint: Option<CostDisjoint>,
    /// Pricing completeness of the harness-written dollar figures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_coverage: Option<CostPricing>,
    /// The consumption events a request sum counted, with per-quantity
    /// coverage and how each event is identified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<CostEvents>,
    /// The recorded total reconciled per counter with the requests its
    /// recording family identifies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residual: Option<CostResidual>,
    /// Whether the session was running when these facts were retained, as
    /// agent-status answered: `live`, `ended` or `unknown`. A fresh read
    /// carries none; absence reads as unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<String>,
    /// The one model the recording says served the session, as
    /// `model#variant` when it names a variant. Absent when it names none or
    /// several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    /// The recording leaves attribution uncertain, as tapes' model
    /// observation says, so the one model that served the figure did not
    /// certainly serve all of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attribution_uncertain: bool,
    /// The disjoint categories of each model the figure is priced by, share
    /// by share: where the recording names several models, counts events on
    /// branches besides the active one, or, under uncertain attribution,
    /// leaves part of the figure to no model. Empty where `served_model`
    /// prices the figure whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<CostModelShare>,
    /// The session read per span, when the ledger gives it more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spans: Option<CostSpans>,
    /// The list-price estimate under the price table a view loads. It is
    /// priced from these facts when they are shown and is never retained.
    #[serde(skip)]
    pub list_price: Option<CostListPrice>,
    /// What price terms set by the request read, as the read that measured
    /// the figure kept it. Never retained, so retained facts hold none.
    #[serde(skip)]
    pub request_terms: CostRequestTerms,
}

/// One raw `(model, variant)` share exactly as the tapes reader recorded it,
/// keeping the recording's own request identity (including raw casing) separate
/// from the normalized display coordinate.
#[derive(Debug, Clone)]
pub struct RawPriceShare {
    pub request_id: String,
    pub request_variant: Option<String>,
    pub model: String,
    pub variant: Option<String>,
    pub disjoint: CostDisjoint,
}

/// The requests a figure counted, one by one, and the billing its
/// recording establishes, which a price table's terms set by the request
/// read. It describes how the figure is priced, not what it measures, so
/// any two compare equal.
#[derive(Debug, Clone, Default)]
pub struct CostRequestTerms {
    /// Absent when the read did not keep the figure's requests one by one.
    pub requests: Option<agent_tapes_core::pricing::RequestUses>,
    pub billing: Option<agent_tapes_core::pricing::Billing>,
    /// The first and last activity the figure spans, which bound the
    /// validity windows its requests could fall in.
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// Per-`(request_id, request_variant)` shares exactly as tapes recorded
    /// them, used so live pricing matches `requests` and legacy case-exact
    /// price rows without coupling price row IDs to request identities.
    pub raw_shares: Vec<RawPriceShare>,
    /// When `raw_shares` is empty, the single recording's raw `(id, variant)`
    /// for exact request and legacy-row lookup.
    pub sole_raw: Option<(String, Option<String>)>,
}

impl PartialEq for CostRequestTerms {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// One model's part of a figure, by its model id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostModelShare {
    pub model: String,
    pub disjoint: CostDisjoint,
}

/// A session read once per disjoint segment of its timeline. Segments are
/// cut at every boundary of the spans the ledger gives the session, so no
/// request is in two of them; the segments and the remainder add up to
/// `whole` per counter, within `whole`'s accounting basis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostSpans {
    /// Why the read could not split the session: `span reading unsupported`
    /// when the reader refuses to divide it. The segments are empty then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsplit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<CostSegment>,
    /// Requests no segment holds: those whose time the recording leaves
    /// unrecorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remainder: Option<Box<CostFacts>>,
    #[serde(default)]
    pub remainder_requests: u64,
    /// The whole session in the segments' accounting basis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole: Option<Box<CostFacts>>,
    /// How a participant's unattributed segments were estimated, when the
    /// read estimated them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<CostEstimate>,
}

/// The working-stretch estimate of a participant's unattributed segments:
/// its basis, the idle gap that cuts a stretch, and why no part was
/// estimated when none was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostEstimate {
    pub basis: String,
    pub idle_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
}

/// One part of an unattributed segment, cut by the participant's working
/// stretches and its own events in them, and the item the estimate gives
/// it: none for a stretch without an event of the participant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostEstimatePart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<String>,
    pub requests: u64,
    pub facts: Box<CostFacts>,
}

/// One segment `[from, to)` of a session's timeline, the work items and runs
/// whose spans cover it, and what the session consumed inside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostSegment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DateTime<Utc>>,
    /// The covering work items, by their view labels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work: Vec<String>,
    /// The covering runs, by dispatch event id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<String>,
    /// Counted requests the segment holds.
    pub requests: u64,
    pub facts: Box<CostFacts>,
    /// For a segment no single item covers in a participant's read, the
    /// parts the working-stretch estimate cuts it into, which together hold
    /// every timed request the segment holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub estimates: Vec<CostEstimatePart>,
}

/// What defines a segment: its bounds, covering work items and runs.
pub(crate) type SegmentDefinition<'a> = (
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    &'a [String],
    &'a [String],
);

impl CostSegment {
    /// The segment's definition, without what was measured inside it.
    pub(crate) fn bounds(&self) -> SegmentDefinition<'_> {
        (self.from, self.to, &self.work, &self.runs)
    }
}

impl CostSpans {
    pub(crate) fn portable(&self) -> bool {
        self.unsplit
            .as_deref()
            .is_none_or(|reason| reason == "span reading unsupported")
            && self.segments.iter().all(|segment| {
                segment
                    .work
                    .iter()
                    .chain(&segment.runs)
                    .all(|label| portable_cost_metadata(label) && !label.is_empty())
                    && segment.facts.portable()
                    && segment.estimates.iter().all(|part| {
                        part.work
                            .as_deref()
                            .is_none_or(|label| portable_cost_metadata(label) && !label.is_empty())
                            && part.facts.portable()
                    })
            })
            && self.remainder.as_deref().is_none_or(CostFacts::portable)
            && self.whole.as_deref().is_none_or(CostFacts::portable)
            && self.estimate.as_ref().is_none_or(|estimate| {
                estimate.basis == "working-stretch"
                    && estimate
                        .withheld
                        .as_deref()
                        .is_none_or(portable_cost_metadata)
            })
    }
}

/// A list-price estimate of one figure: an amount where every priced token
/// has one price, else the least and the most it can be, the table rows it
/// used, and why it is not a complete estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct CostListPrice {
    pub currency: String,
    /// The schema of the table that priced it.
    pub schema: &'static str,
    /// Absent when nothing in the figure could be priced.
    pub amount: Option<f64>,
    /// The most the priced part can cost, present only where a price in
    /// doubt leaves `amount` the least it can.
    pub at_most: Option<f64>,
    pub models: Vec<String>,
    pub gaps: Vec<String>,
}

/// Token counts in categories no token belongs to twice: uncached input,
/// cache read, cache write by TTL, and output, with reasoning a subset of
/// output. Each is absent when the native counters do not determine it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostDisjoint {
    pub convention: CostConvention,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncached_input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<CostCacheWrites>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    /// Why a category, by tapes' category name, is not completely measured.
    /// A category absent from the map is complete; absence of the map means
    /// category coverage was not retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gaps: Option<BTreeMap<String, Vec<String>>>,
}

/// How the harness's native counters divide a request's tokens, as tapes
/// names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CostConvention {
    /// `excludes-cache` or `includes-cache-read`.
    pub input: String,
    /// `includes-reasoning` or `excludes-reasoning`.
    pub output: String,
}

/// Cache writes by how long the provider keeps the entry. The buckets sum to
/// the writes; `ttl_unrecorded` holds writes the source gave no TTL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostCacheWrites {
    pub ephemeral_5m: u64,
    pub ephemeral_1h: u64,
    pub ttl_unrecorded: u64,
}

impl CostCacheWrites {
    pub fn total(&self) -> Option<u64> {
        self.ephemeral_5m
            .checked_add(self.ephemeral_1h)?
            .checked_add(self.ttl_unrecorded)
    }
}

/// Pricing completeness as tapes reports it. A written zero beside nonzero
/// usage is unpriced, never a measured zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostPricing {
    pub complete: bool,
    pub zero_written_requests: u64,
    pub zero_written_observations: u64,
}

/// Consumption events a request sum counted, each once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostEvents {
    pub counted: u64,
    pub active_branch: u64,
    pub other_branches: u64,
    /// Further observations of counted events; they add nothing.
    pub repeats: u64,
    /// Per counter category and `cost`: events that measured it, that did
    /// not record it, and that wrote a zero price beside usage.
    pub coverage: BTreeMap<String, CostEventCoverage>,
    pub identity: CostEventIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostEventCoverage {
    pub measured: u64,
    pub missing: u64,
    pub unpriced: u64,
}

/// How counted events are keyed: by a provider response, by an entry within
/// this recording alone, or not at all. `account_namespace` is
/// `established` or `unestablished` when provider responses key events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostEventIdentity {
    pub provider_response: u64,
    pub recording_entry: u64,
    pub unidentified: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_namespace: Option<String>,
}

/// A recorded total reconciled with its recording family's identified
/// requests. `unavailable` names why no reconciliation was read; the other
/// fields are tapes' answer, with statuses and reasons as tapes names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostResidual {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<String>,
    #[serde(default)]
    pub scope_established: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_coverage: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counters: Vec<CostCounterResidual>,
    /// Evidence that would establish the total's scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// The family recordings read, by role, frontier and digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<CostResidualSource>,
}

/// One counter's recorded total, identified union, and signed difference
/// `recorded - identified`, never clamped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostCounterResidual {
    pub counter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identified: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difference: Option<i64>,
    /// `reconciled`, `conflict`, `discrepancy` or `withheld`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostResidualSource {
    /// `parent` or `child`.
    pub role: String,
    /// A child recording's native agent id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub complete: bool,
    /// The distinct requests this recording identifies.
    #[serde(default)]
    pub requests: u64,
    /// The counters of those requests, a separate observation from every
    /// other recording's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identified: Option<CostCounters>,
}

/// Native session relations used to detect potentially overlapping recordings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostLineage {
    pub parent: Option<String>,
    pub children: Vec<CostRelative>,
    pub forked_from: Option<String>,
    /// Failed or bounded reads cannot establish absence of other relatives.
    pub unknown: Vec<String>,
    /// Children whose recordings the parent's own store holds under it, such
    /// as Claude subagents, named by native agent id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_children: Vec<CostNativeChild>,
}

/// A child recording held under its parent's, named by its native agent id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostNativeChild {
    pub agent: String,
    /// The agent type the harness recorded, in its own vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Whether the child's own recording is in the store.
    pub resolved: bool,
}

/// A session key a cost read measures: a plain native id, or a native child
/// held under its parent's recording as `<parent>::<agent>`.
pub(crate) fn native_session_key(key: &str) -> bool {
    match key.split_once("::") {
        Some((parent, agent)) => plain_session_id(parent) && plain_session_id(agent),
        None => plain_session_id(key),
    }
}

pub(crate) fn plain_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn counted_reason(reason: &str, suffix: &str) -> bool {
    reason
        .strip_suffix(suffix)
        .is_some_and(|count| count.parse::<usize>().is_ok())
}

pub(crate) fn portable_lineage_reason(reason: &str) -> bool {
    matches!(
        reason,
        "lineage read failed"
            | "lineage read bounded"
            | "lineage identity mismatch"
            | "lineage relative unresolved"
            | "lineage relative is not a plain session id"
    ) || counted_reason(reason, " lineage notes")
}

/// Why a figure whose counters cover only the window the read reached is
/// incomplete.
pub(crate) const COUNTERS_READ_WINDOW: &str =
    "the counters cover only the window the read reached, not the whole session";

/// Why a figure whose counters restarted inside the session is incomplete.
pub(crate) const COUNTERS_SINCE_RESET: &str =
    "the counters cover only what followed their last reset, not the whole session";

/// The accounting coverage a retained reason names in an earlier wording,
/// which retained facts may still hold.
pub(crate) fn retained_coverage_reason(reason: &str) -> Option<&'static str> {
    match reason {
        "the counters cover the read-window, not the whole session" => Some("read-window"),
        "the counters cover the since-reset, not the whole session" => Some("since-reset"),
        _ => None,
    }
}

pub(crate) fn portable_cost_reason(reason: &str) -> bool {
    matches!(
        reason,
        "the source recorded no usage counters"
            | "the read was bounded and withheld part of the source"
            | "the reader established no source frontier"
            | "abandoned branch consumption is outside the pinned reader's active branch"
            | COUNTERS_READ_WINDOW
            | COUNTERS_SINCE_RESET
            | "the counters cover less than the whole session"
            | "retained measurement gap"
    ) || retained_coverage_reason(reason).is_some()
        || counted_reason(reason, " source read gaps")
        || counted_reason(reason, " selection warnings")
}

pub(crate) fn portable_quantity_reason(reason: &str) -> bool {
    matches!(
        reason,
        "recorded category is absent"
            | "recorded zero price accompanies nonzero or unknown usage"
            | "recorded price is invalid"
            | "quantity coverage was not retained"
            | "accounting basis is unknown"
            | "some counted events did not record this category"
            | "some counted events recorded no price"
            | "a request stopped before its usage was complete"
            | "some source records could not be read"
            | "the figure covers only the part of the recording the read reached"
            | "the counters restarted inside the recording"
            | "no accounting establishes what the figure covers"
            | "some requests could not be attributed to a model"
            | "the recorded counters do not determine this category"
            | "some records carrying usage were not read"
            | "recorded total is below its identified requests"
            | "recorded cost kind is unsupported"
            | "the price table has no row for the model that served the usage"
            | "some cache writes recorded no TTL"
            | "a price term set by the request may apply to requests the figure does not hold one by one"
            | "the recording does not establish whether a long-context surcharge was billed"
            | "no price row was in effect at the request's time"
    )
}

/// Why a Claude family reconciliation is withheld when its parent recording's
/// length or SHA-256 digest is absent or does not match the primary measurement.
pub(crate) const RECONCILIATION_SOURCE_MISMATCH: &str =
    "reconciliation source does not match the measurement";

pub(crate) fn portable_residual_reason(reason: &str) -> bool {
    matches!(
        reason,
        "reconciliation read failed"
            | "reconciliation frontier differs from the measurement"
            | RECONCILIATION_SOURCE_MISMATCH
            | "retained reconciliation gap"
    )
}

/// A category tapes names by a short kebab-case token.
pub(super) fn fixed_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// A versioned rule set, `<name>/<n>`.
pub(super) fn versioned_token(value: &str) -> bool {
    value.split_once('/').is_some_and(|(name, version)| {
        fixed_token(name) && !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit())
    })
}

/// The disjoint categories tapes qualifies.
pub(crate) const DISJOINT_CATEGORIES: [&str; 5] = [
    "uncached_input",
    "cache_read",
    "cache_write",
    "output",
    "reasoning",
];

pub(super) const COUNTER_CATEGORIES: [&str; 5] =
    ["input", "output", "reasoning", "cache_read", "cache_write"];

pub(crate) fn portable_selection(selection: &str) -> bool {
    matches!(selection, "active-branch" | "retained-branches")
}

/// A model coordinate, `model` or `model#effort`, with at most one `#`. A
/// model is the id its provider gives it: ASCII letters, digits and `.-_:@+`,
/// in `/`-separated namespace segments (`z-ai/glm-5.3-flash`), none of them
/// empty, `.` or `..`, so no model reads as a path.
pub(crate) fn portable_coordinate(coordinate: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '@' | '+')
            })
    };
    let mut parts = coordinate.split('#');
    coordinate.len() <= 256
        && parts
            .next()
            .is_some_and(|model| model.split('/').all(token))
        && parts
            .next()
            .is_none_or(|effort| !effort.contains('/') && token(effort))
        && parts.next().is_none()
}

pub(crate) fn portable_liveness(liveness: &str) -> bool {
    matches!(liveness, "live" | "ended" | "unknown")
}

impl CostDisjoint {
    pub(crate) fn portable(&self) -> bool {
        matches!(
            self.convention.input.as_str(),
            "excludes-cache" | "includes-cache-read"
        ) && matches!(
            self.convention.output.as_str(),
            "includes-reasoning" | "excludes-reasoning"
        ) && self.gaps.iter().flatten().all(|(category, reasons)| {
            DISJOINT_CATEGORIES.contains(&category.as_str())
                && reasons
                    .iter()
                    .all(|reason| portable_quantity_reason(reason))
        })
    }
}

impl CostEvents {
    pub(crate) fn portable(&self) -> bool {
        self.coverage
            .keys()
            .all(|key| key == "cost" || COUNTER_CATEGORIES.contains(&key.as_str()))
            && self
                .identity
                .account_namespace
                .as_deref()
                .is_none_or(|namespace| matches!(namespace, "established" | "unestablished"))
    }
}

impl CostResidual {
    pub(crate) fn portable(&self) -> bool {
        self.unavailable
            .as_deref()
            .is_none_or(portable_residual_reason)
            && self.rules.as_deref().is_none_or(versioned_token)
            && self.identity_coverage.as_deref().is_none_or(fixed_token)
            && self.missing.iter().all(|reason| fixed_token(reason))
            && self.counters.iter().all(|counter| {
                COUNTER_CATEGORIES.contains(&counter.counter.as_str())
                    && matches!(
                        counter.status.as_str(),
                        "reconciled" | "conflict" | "discrepancy" | "withheld"
                    )
                    && counter.reasons.iter().all(|reason| fixed_token(reason))
            })
            && self.sources.iter().all(|source| {
                matches!(source.role.as_str(), "parent" | "child")
                    && source.digest.as_deref().is_none_or(portable_cost_metadata)
                    && source.agent.as_deref().is_none_or(plain_session_id)
            })
    }
}

pub(crate) fn portable_cost_metadata(value: &str) -> bool {
    !value.contains(['/', '\\', '~']) && !value.chars().any(char::is_control)
}

/// Return true when `value` is a canonical `t3-thread://v2/<env>/<thread>` link
/// carrying safe non-empty environment and thread segments with no path
/// separators, traversal segments, quotes, angle brackets, whitespace,
/// backslashes, tildes, or control characters.
pub(crate) fn is_canonical_t3_thread_handle(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("t3-thread://v2/") else {
        return false;
    };
    let Some((env, thread)) = rest.split_once('/') else {
        return false;
    };
    let safe_segment = |seg: &str| {
        !seg.is_empty()
            && !matches!(seg, "." | "..")
            && !seg.chars().any(|c| {
                matches!(c, '/' | '\\' | '~' | '<' | '>' | '\'' | '"')
                    || c.is_whitespace()
                    || c.is_control()
            })
    };
    safe_segment(env) && safe_segment(thread)
}

pub(crate) fn portable_binding(
    harness: &str,
    session: &str,
    handle: &Option<String>,
    origin: &Option<String>,
    parent: &Option<String>,
) -> bool {
    [
        Some(harness),
        Some(session),
        origin.as_deref(),
        parent.as_deref(),
    ]
    .into_iter()
    .flatten()
    .all(portable_cost_metadata)
        && handle
            .as_deref()
            .is_none_or(|h| portable_cost_metadata(h) || is_canonical_t3_thread_handle(h))
}

impl CostFacts {
    /// Transport admits session relatives and fixed reason categories only.
    pub(crate) fn portable(&self) -> bool {
        portable_cost_metadata(&self.reader)
            && portable_cost_metadata(&self.calculation)
            && self
                .basis
                .as_deref()
                .is_none_or(|basis| matches!(basis, "recorded-total" | "summed-requests"))
            && self.coverage.as_deref().is_none_or(|coverage| {
                matches!(coverage, "session" | "read-window" | "since-reset")
            })
            && self
                .digest
                .as_ref()
                .is_none_or(|digest| portable_cost_metadata(digest))
            && self
                .harness_estimate_usd
                .is_none_or(|amount| amount.is_finite() && amount >= 0.0)
            && self.quantity_gaps.as_ref().is_none_or(|gaps| {
                gaps.iter().all(|(category, reasons)| {
                    matches!(
                        category.as_str(),
                        "input" | "output" | "reasoning" | "cache_read" | "cache_write" | "usd"
                    ) && reasons
                        .iter()
                        .all(|reason| portable_quantity_reason(reason))
                })
            })
            && self
                .incomplete
                .iter()
                .all(|reason| portable_cost_reason(reason))
            && self.lineage.as_ref().is_none_or(|lineage| {
                [&lineage.parent, &lineage.forked_from]
                    .into_iter()
                    .flatten()
                    .all(|id| plain_session_id(id))
                    && lineage.children.iter().all(|child| {
                        plain_session_id(&child.harness) && plain_session_id(&child.session)
                    })
                    && lineage
                        .unknown
                        .iter()
                        .all(|reason| portable_lineage_reason(reason))
                    && lineage.native_children.iter().all(|child| {
                        plain_session_id(&child.agent)
                            && child.role.as_deref().is_none_or(portable_cost_metadata)
                    })
            })
            && self.selection.as_deref().is_none_or(portable_selection)
            && self.liveness.as_deref().is_none_or(portable_liveness)
            && self.served_model.as_deref().is_none_or(portable_coordinate)
            && self.disjoint.as_ref().is_none_or(CostDisjoint::portable)
            && self.events.as_ref().is_none_or(CostEvents::portable)
            && self.residual.as_ref().is_none_or(CostResidual::portable)
            && self.spans.as_ref().is_none_or(CostSpans::portable)
            && self
                .by_model
                .iter()
                .all(|share| portable_coordinate(&share.model) && share.disjoint.portable())
    }
}

/// A child in its harness's native session namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostRelative {
    pub harness: String,
    pub session: String,
}

/// Token counters by tapes' categories, each absent when the source recorded
/// none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostCounters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
}
