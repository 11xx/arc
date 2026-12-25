use super::*;

pub(super) const DEFAULT_LANE_TTL: u64 = 2 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LaneMarker {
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

pub(super) fn parse_ttl(value: &str) -> Option<u64> {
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

pub(super) fn parse_optional_text(rest: &str) -> Option<Option<String>> {
    if rest.is_empty() {
        Some(None)
    } else {
        rest.strip_prefix(": ").map(|text| Some(text.to_string()))
    }
}

pub(super) fn take_bracketed_ttl(rest: &str) -> Option<(u64, &str)> {
    let rest = rest.strip_prefix('[')?;
    let end = rest.find(']')?;
    let ttl = parse_ttl(&rest[..end])?;
    Some((ttl, &rest[end + 1..]))
}

pub(super) fn parse_lane_marker(message: &str) -> Option<LaneMarker> {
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

/// Who holds a lane. Session strings are minted by each harness independently,
/// so two harnesses can present the same one; the harness is therefore part of
/// the identity rather than a label beside it. Activity, renewal, closure,
/// takeover, and the one-lane-per-owner rule all key on the pair.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    pub(super) opened_time: DateTime<Utc>,
    #[serde(skip)]
    pub(super) last_activity_time: DateTime<Utc>,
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

pub(super) fn active_lanes_from_journal(
    events: &[JournalEvent],
) -> Vec<projection_cache::CachedActiveLane> {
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

    active
        .into_values()
        .map(|lane| {
            let activity = last_activity
                .get(&lane.owner)
                .copied()
                .unwrap_or(lane.opened_time);
            projection_cache::CachedActiveLane {
                opening: lane.opening,
                topic: lane.topic,
                owner: lane.owner,
                opened_time: lane.opened_time,
                last_activity_time: activity,
                ttl_seconds: lane.ttl_seconds,
                scope: lane.scope,
                item: lane.item,
                status: lane.status,
            }
        })
        .collect()
}

pub(crate) fn lanes_from_journal(events: &[JournalEvent], now: DateTime<Utc>) -> Vec<LaneEntry> {
    projection_cache::CachedActiveLane::materialize(&active_lanes_from_journal(events), now)
}

/// Seconds between an artifact's creation stamp (`%Y%m%dT%H%M%SZ`, the leading
/// filename component) and `now`. `None` when the stamp does not parse, so a
/// malformed name degrades to no age rather than a bogus one.
pub(super) fn artifact_age_seconds(now: DateTime<Utc>, stamp: &str) -> Option<u64> {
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

    pub(super) fn classify(stamp: &str) -> Self {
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
pub(super) fn discussion_age_seconds(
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
pub(super) fn render_catchup_claims(claims: &[ArtifactClaim], now: DateTime<Utc>) {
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

pub(super) fn render_lanes(lanes: &[LaneEntry], now: DateTime<Utc>) {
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
pub(super) fn event_owner(event: &JournalEvent) -> Option<LaneOwner> {
    Some(LaneOwner {
        harness: event.harness()?.to_string(),
        session: event.session()?.to_string(),
    })
}

/// The caller's own lane identity. Both halves must be declared: an undeclared
/// harness would otherwise let a caller match a lane on its session string
/// alone, which is exactly the collision the owner pair exists to prevent.
pub(super) fn require_lane_owner(ctx: &Ctx) -> Result<LaneOwner> {
    let (harness, session) = identity(ctx);
    let Some(session) = session else {
        bail!("journal lane requires a session identity (--session or ARC_SESSION)");
    };
    let Some(harness) = harness else {
        bail!("journal lane requires a harness identity (--harness or ARC_HARNESS)");
    };
    Ok(LaneOwner { harness, session })
}

pub(super) fn lane(ctx: &Ctx, command: LaneCmd) -> Result<i32> {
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
