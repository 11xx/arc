use super::*;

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
    pub(super) fn as_str(self) -> &'static str {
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
pub(super) const RETIRED_JOURNAL_KINDS: [&str; 3] = ["done", "inbox", "spec"];

/// Every kind an artifact name may carry. A progress series is written only
/// by `arc progress start`, so it is recognized here without being a kind any
/// journal verb writes.
pub(super) fn recognized_journal_kinds() -> impl Iterator<Item = &'static str> {
    JournalKind::value_variants()
        .iter()
        .map(|kind| kind.as_str())
        .chain([series::KIND, milestone::KIND])
        .chain(RETIRED_JOURNAL_KINDS)
}

pub(super) fn parse_journal_kind_filter(value: &str) -> Result<String, String> {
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
pub(super) const PRIMARY_ACTIONABLE_KINDS: [&str; 5] =
    ["todo", "handoff", "inbox", "plan", "discussion"];

pub(super) const LATER_KIND: &str = "later";

pub(super) const FEATURE_REQUEST_KIND: &str = "feature-request";

pub(super) const FEEDBACK_KIND: &str = "feedback";

pub(super) fn is_actionable_kind(kind: &str) -> bool {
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
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::For => "for",
            Self::Against => "against",
            Self::Amend => "amend",
        }
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "for" => Some(Self::For),
            "against" => Some(Self::Against),
            "amend" => Some(Self::Amend),
            _ => None,
        }
    }
}

/// How a decision resolves its subject: exact recorded agreement on a
/// discussion or an explicit ruling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionBasis {
    /// Requires a standing exact acceptance on the resolved discussion.
    Agreed,
    /// Explicit resolution without requiring recorded agreement.
    Ruling,
}

impl DecisionBasis {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Agreed => "agreed",
            Self::Ruling => "ruling",
        }
    }
}

pub(super) const MAX_DECISION_SCOPE_CHARS: usize = 160;

/// Canonical single-token operative scopes that `arc-startup/1` may project
/// verbatim without exposing free-form prose on the startup wire.
pub(super) const CANONICAL_DECISION_SCOPES: [&str; 6] = [
    "plan-only",
    "design",
    "execute",
    "advisory",
    "research",
    "review-only",
];

pub(crate) fn startup_decision_scope(scope: &str) -> &'static str {
    let trimmed = scope.trim();
    for canonical in CANONICAL_DECISION_SCOPES {
        if trimmed.eq_ignore_ascii_case(canonical) {
            return canonical;
        }
    }
    "custom"
}

pub(super) fn validate_decision_scope(raw: &str) -> Result<String> {
    if raw.contains(['\n', '\r']) {
        bail!("--scope must be a single line");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--scope must not be empty");
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        bail!("--scope must not contain control characters");
    }
    if trimmed.chars().count() > MAX_DECISION_SCOPE_CHARS {
        bail!("--scope exceeds {MAX_DECISION_SCOPE_CHARS} characters");
    }
    Ok(trimmed.to_string())
}

/// Typed basis carried by a decision `note` event and propagated onto a
/// `consumed` event when `journal consume --decision` cites that decision.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct DecisionBasisRecord {
    pub(crate) basis: DecisionBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resolves: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) accepted_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) accepted_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<String>,
}

impl DecisionBasisRecord {
    pub(crate) fn well_formed(&self) -> bool {
        if let Some(file) = self.resolves.as_deref() {
            if file.contains(['/', '\\']) || parse_artifact_name(file).is_none() {
                return false;
            }
        }
        match (
            self.accepted_position.as_deref(),
            self.accepted_revision.as_deref(),
        ) {
            (None, None) => {}
            (Some(pos), Some(rev)) => {
                if self.resolves.is_none() || !valid_position_id(pos) || !valid_digest(rev) {
                    return false;
                }
            }
            _ => return false,
        }
        if self.rounds.is_some() && self.resolves.is_none() {
            return false;
        }
        if self.basis == DecisionBasis::Agreed
            && (self.resolves.is_none()
                || self.accepted_position.is_none()
                || self.accepted_revision.is_none())
        {
            return false;
        }
        if let Some(scope) = self.scope.as_deref() {
            if validate_decision_scope(scope).is_err() {
                return false;
            }
        }
        true
    }
}

impl LaneOutcome {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Handoff => "handoff",
            Self::Abandoned => "abandoned",
            Self::Expired => "expired",
        }
    }
}

impl ConsumeOutcome {
    pub(super) fn as_str(self) -> &'static str {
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
    pub(super) intake: String,
    pub(super) item: String,
}

/// The fields a session `--source` spec accepts, in the order it renders them.
pub(super) const SESSION_FIELDS: [&str; 6] =
    ["harness", "session", "ts", "turn", "schema", "coverage"];

/// The fields an intake `--source` spec accepts, in the order it renders them.
pub(super) const INTAKE_FIELDS: [&str; 2] = ["intake", "item"];

/// The longest intake item ID, in bytes.
pub(super) const INTAKE_ITEM_MAX_BYTES: usize = 128;

/// The longest intake name, in bytes.
pub(super) const INTAKE_NAME_MAX_BYTES: usize = 32;

/// Whether `name` is an intake name: `[a-z][a-z0-9-]{0,31}`.
pub(crate) fn valid_intake_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= INTAKE_NAME_MAX_BYTES
        && chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The disposition of an item a caller judged to need no work at all.
pub(super) const NO_ACTION: &str = "no-action";

pub(super) const SOURCE_SCHEMA: &str = "journal-source/2";

impl SourceRef {
    /// Read the space-separated `key=value` spec.
    ///
    /// The vocabulary is closed and every refusal happens here, before a write
    /// touches the journal: a spec accepted loosely records a coordinate that
    /// resolves to nothing, which is worse than no source reference at all.
    /// Any intake field makes the spec an intake source, which then admits no
    /// session field.
    pub(super) fn parse(spec: &str) -> Result<Self> {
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
    pub(super) fn spec(&self) -> String {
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
    pub(super) fn well_formed(&self) -> bool {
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
    pub(super) fn origin(&self) -> (&'static str, &str, &str) {
        match self {
            Self::Session(source) => ("session", &source.harness, &source.session),
            Self::Intake(source) => ("intake", &source.intake, &source.item),
        }
    }

    /// The harness and session of a recorded-session source. An intake item
    /// names no session, so anything keyed by session passes it by.
    pub(super) fn recording(&self) -> Option<(&str, &str)> {
        match self {
            Self::Session(source) => Some((&source.harness, &source.session)),
            Self::Intake(_) => None,
        }
    }
}

impl IntakeSource {
    /// An intake item, refused unless the intake is a name and the item one
    /// bounded token.
    pub(super) fn new(intake: &str, item: &str) -> Result<Self> {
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
