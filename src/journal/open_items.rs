use super::*;

/// One currently unreversed `consumed` event on an artifact, with its log
/// position and canonical `consumption_id`.
#[derive(Clone)]
pub(super) struct ActiveConsumption<'a> {
    pub(super) index: usize,
    pub(super) id: Option<String>,
    pub(super) event: &'a JournalEvent,
}

pub(super) fn is_valid_consumption_event(event: &JournalEvent) -> bool {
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
pub(super) fn active_consumptions<'a>(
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
pub(super) fn select_standing_consumption<'a, 'b>(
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
pub(super) fn standing_consumption<'a>(
    events: &'a [JournalEvent],
    filename: &str,
) -> Option<&'a JournalEvent> {
    let active = active_consumptions(events, filename);
    select_standing_consumption(&active).map(|entry| entry.event)
}

/// The outcome an artifact is currently consumed with, if any.
pub(super) fn consumption(events: &[JournalEvent], filename: &str) -> Option<String> {
    standing_consumption(events, filename).and_then(|event| event.outcome.clone())
}

pub(crate) fn is_consumed(events: &[JournalEvent], filename: &str) -> bool {
    consumption(events, filename).is_some()
}

/// One currently unreversed park state on an artifact: either an explicit
/// `parked` event or the implicit initial park state of a `later`-kind filing.
#[derive(Clone)]
pub(crate) struct ActivePark<'a> {
    index: usize,
    pub(crate) id: String,
    pub(crate) event: Option<&'a JournalEvent>,
}

/// Every unreversed park state currently active on `filename`, combining the
/// initial `later` kind (until reversed) with explicit `parked`/`unparked`
/// events. Bound `unparked` events remove only their matching park target so
/// concurrent or later parks survive replica exchange regardless of import
/// order.
pub(crate) fn active_parks<'a>(
    events: &'a [JournalEvent],
    filename: &str,
    kind: &str,
) -> Vec<ActivePark<'a>> {
    let mut initial_later = kind == LATER_KIND;
    let mut revoked_bound: HashSet<&str> = HashSet::new();
    for event in events {
        if event.file.as_deref() != Some(filename) || !event.known() {
            continue;
        }
        if event.event == "unparked" {
            if let Some(target) = event.unparks.as_deref() {
                revoked_bound.insert(target);
            }
        }
    }
    if revoked_bound.contains(INITIAL_LATER_PARK_ID) {
        initial_later = false;
    }
    let mut active: Vec<ActivePark<'a>> = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if event.file.as_deref() != Some(filename) || !event.known() {
            continue;
        }
        match event.event.as_str() {
            "parked" => {
                let Some(id) = event.effective_park_id() else {
                    continue;
                };
                if revoked_bound.contains(id.as_str()) {
                    continue;
                }
                if let Some(existing) = active.iter_mut().find(|entry| entry.id == id) {
                    existing.index = index;
                    existing.event = Some(event);
                } else {
                    active.push(ActivePark {
                        index,
                        id,
                        event: Some(event),
                    });
                }
            }
            "unparked" if event.unparks.is_none() => {
                initial_later = false;
                active.clear();
            }
            _ => {}
        }
    }
    if initial_later {
        active.push(ActivePark {
            index: 0,
            id: INITIAL_LATER_PARK_ID.to_string(),
            event: None,
        });
    }
    active
}

/// Deterministic standing park state across replicas: explicit `parked` events
/// take precedence over the implicit `later` kind, then latest timestamp,
/// highest `park_id`, and latest log index.
pub(super) fn select_standing_park<'a, 'b>(
    active: &'b [ActivePark<'a>],
) -> Option<&'b ActivePark<'a>> {
    active.iter().max_by(|left, right| {
        left.event
            .is_some()
            .cmp(&right.event.is_some())
            .then_with(|| {
                left.event
                    .and_then(JournalEvent::timestamp)
                    .cmp(&right.event.and_then(JournalEvent::timestamp))
            })
            .then_with(|| left.id.cmp(&right.id))
            .then_with(|| left.index.cmp(&right.index))
    })
}

pub(crate) fn park_info(events: &[JournalEvent], filename: &str, kind: &str) -> Option<ParkInfo> {
    if is_consumed(events, filename) {
        return None;
    }
    let active = active_parks(events, filename, kind);
    let standing = select_standing_park(&active)?;
    Some(match standing.event {
        Some(event) => ParkInfo {
            park_id: standing.id.clone(),
            basis: "event".to_string(),
            reason: event.note.clone(),
            parked_at: Some(event.ts.clone()),
            parked_by: Some(RecordedIdentity::from(event)),
        },
        None => ParkInfo {
            park_id: standing.id.clone(),
            basis: "kind".to_string(),
            reason: None,
            parked_at: None,
            parked_by: None,
        },
    })
}

pub(crate) fn is_parked(events: &[JournalEvent], filename: &str, kind: &str) -> bool {
    !is_consumed(events, filename) && !active_parks(events, filename, kind).is_empty()
}

/// Queue tier derived from orthogonal park state first, then the artifact's
/// home kind. Unparking a `later`-kind artifact promotes it to `primary`.
pub(crate) fn effective_tier(kind: &str, parked: bool) -> &'static str {
    if parked {
        "later"
    } else {
        match kind {
            FEATURE_REQUEST_KIND => "feature-request",
            FEEDBACK_KIND => "feedback",
            _ => "primary",
        }
    }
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
    pub(crate) model_unavailable: Option<crate::model::ModelUnavailable>,
    pub(crate) session_resolution: Option<crate::model::SessionResolution>,
    pub(crate) session_resolution_reason: Option<String>,
}

impl From<&JournalEvent> for RecordedIdentity {
    fn from(event: &JournalEvent) -> Self {
        Self {
            harness: event.harness().map(str::to_string),
            session: event.session().map(str::to_string),
            actor: event.actor.clone(),
            model: event.model.clone(),
            model_unavailable: event.model_provenance.model_unavailable.clone(),
            session_resolution: event.session_resolution,
            session_resolution_reason: event.session_resolution_reason.clone(),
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
        if let Some(unavailable) = &self.model_unavailable {
            map.serialize_entry("model_unavailable", unavailable)?;
        }
        if let Some(resolution) = &self.session_resolution {
            map.serialize_entry("session_resolution", resolution)?;
        }
        if let Some(reason) = &self.session_resolution_reason {
            map.serialize_entry("session_resolution_reason", reason)?;
        }
        map.end()
    }
}

/// A harness or session that is blank, or the literal `unknown` a
/// `journal-events/1` writer recorded for one it could not read, is an
/// absence. Established values are returned verbatim for ownership comparisons.
pub(super) fn present(value: &str) -> Option<&str> {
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

pub(super) fn verification_stamp(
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
    pub(super) dir: String,
    pub(super) open: Vec<ArtifactEntry>,
    pub(super) later: Vec<ArtifactEntry>,
    pub(super) feature_requests: Vec<ArtifactEntry>,
    pub(super) feedback: Vec<ArtifactEntry>,
    pub(super) pending: Vec<ArtifactEntry>,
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
}

/// `filed_at` for a filename stamp: RFC 3339, or null when it does not parse.
pub(super) fn filed_at_of(stamp: &str) -> Option<String> {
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

/// Already-loaded ledger states offered by an aggregate caller (`catchup`,
/// `inbox`) so journal projection does not re-read closed changes.
pub(crate) struct SharedStatesHint<'a> {
    pub(crate) store_root: &'a Path,
    pub(crate) states: &'a std::sync::Arc<BTreeMap<String, ChangeState>>,
    pub(crate) all_readable: bool,
}

pub(super) fn caller_owner(ctx: &Ctx) -> Option<LaneOwner> {
    let (harness, session) = identity(ctx);
    harness
        .zip(session)
        .map(|(harness, session)| LaneOwner { harness, session })
}

pub(super) fn open_items_from_cached(
    ctx: &Ctx,
    dir: &Path,
    project: &Path,
    kind: Option<&str>,
    workbenches: bool,
    observed: DateTime<Utc>,
    cached: &projection_cache::CachedJournalProjection,
) -> OpenItems {
    let caller = caller_owner(ctx);
    let lanes = projection_cache::CachedActiveLane::materialize(&cached.active_lanes, observed);
    let needs_head = cached
        .hot_open_items
        .iter()
        .any(|item| kind.is_none_or(|wanted| wanted == item.kind) && item.verified_event.is_some());
    let current_revision = if needs_head {
        gitio::head_if_present(project).ok().flatten()
    } else {
        None
    };
    let rewrites = if needs_head {
        Some(crate::rewrite::RewriteMap::from_cache(
            cached.ledger.rewrites.clone(),
        ))
    } else {
        None
    };
    let ledger = InventoryLedger {
        state: "readable",
        reason: None,
    };
    let mut result = OpenItems {
        dir: dir.display().to_string(),
        open: Vec::new(),
        later: Vec::new(),
        feature_requests: Vec::new(),
        feedback: Vec::new(),
        pending: Vec::new(),
        questions: cached.questions_with_disposition.clone(),
        workbenches: if workbenches {
            workbench::open_rows_in(dir, &cached.workbench_events)
        } else {
            Vec::new()
        },
    };
    for item in &cached.hot_open_items {
        if let Some(wanted) = kind {
            if item.kind != wanted {
                continue;
            }
        }
        let entry = item.materialize(
            observed,
            &lanes,
            caller.as_ref(),
            current_revision.as_deref(),
            rewrites.as_ref(),
            &cached.ledger,
            &ledger,
        );
        if entry.availability == Some(Availability::PendingTransition) {
            result.pending.push(entry);
            continue;
        }
        match entry.facts.tier {
            Some("later") => result.later.push(entry),
            Some("feature-request") => result.feature_requests.push(entry),
            Some("feedback") => result.feedback.push(entry),
            _ => result.open.push(entry),
        }
    }
    result
}

#[allow(clippy::type_complexity)]
pub(super) fn try_catchup_from_cache(
    ctx: &Ctx,
    hot_dir: &Path,
    project: &Path,
    limit: usize,
    archived: bool,
    now: DateTime<Utc>,
) -> Option<(
    Vec<ArtifactEntry>,
    Vec<ArtifactClaim>,
    Vec<String>,
    Vec<LaneEntry>,
    Vec<ArtifactEntry>,
    Vec<pins::PinRow>,
    Vec<workbench::WorkbenchRow>,
)> {
    if archived {
        return None;
    }
    let root = Store::resolve_root(project).ok()?;
    let store = Store::open_at_for(&root, project).ok()??;
    let cached = projection_cache::read(&store, hot_dir)?;
    let enough_items = limit <= cached.hot_recent_items.len() || cached.hot_recent_complete;
    let enough_tail = limit <= cached.tail_lines.len() || cached.tail_complete;
    if !enough_items || !enough_tail {
        return None;
    }
    let pins: Vec<pins::PinRow> = cached
        .pins
        .into_iter()
        .map(pins::CachedPinRow::into_row)
        .collect::<Option<Vec<_>>>()?;
    let caller = caller_owner(ctx);
    let lanes = projection_cache::CachedActiveLane::materialize(&cached.active_lanes, now);
    let selected = &cached.hot_recent_items[..limit.min(cached.hot_recent_items.len())];
    let needs_head = selected.iter().any(|item| item.verified_event.is_some());
    let current_revision = if needs_head {
        gitio::head_if_present(project).ok().flatten()
    } else {
        None
    };
    let rewrites = if needs_head {
        Some(crate::rewrite::RewriteMap::from_cache(
            cached.ledger.rewrites.clone(),
        ))
    } else {
        None
    };
    let ledger = InventoryLedger {
        state: "readable",
        reason: None,
    };
    let files: Vec<ArtifactEntry> = selected
        .iter()
        .map(|item| {
            item.materialize(
                now,
                &lanes,
                caller.as_ref(),
                current_revision.as_deref(),
                rewrites.as_ref(),
                &cached.ledger,
                &ledger,
            )
        })
        .collect();
    let claims: Vec<ArtifactClaim> = files
        .iter()
        .flat_map(|f| f.claims.iter().cloned())
        .collect();
    let tail_start = cached.tail_lines.len().saturating_sub(limit);
    let journal_tail = cached.tail_lines[tail_start..].to_vec();
    let memories = cached
        .memories
        .into_iter()
        .map(projection_cache::CachedMemoryEntry::into_entry)
        .collect();
    let workbenches = workbench::open_rows_in(hot_dir, &cached.workbench_events);
    Some((
        files,
        claims,
        journal_tail,
        lanes,
        memories,
        pins,
        workbenches,
    ))
}

/// The actionable journal queue, split into its four tiers. Shared by
/// `journal open` and by every view that surfaces the backlog beside
/// ledger state. `workbenches` adds the open workbenches, measured, from the
/// same read of the events.
pub(crate) fn collect_open(ctx: &Ctx, kind: Option<&str>, workbenches: bool) -> Result<OpenItems> {
    collect_open_with_states(ctx, kind, workbenches, None)
}

pub(crate) fn collect_open_with_states(
    ctx: &Ctx,
    kind: Option<&str>,
    workbenches: bool,
    shared_states: Option<SharedStatesHint<'_>>,
) -> Result<OpenItems> {
    let resolution = resolve(&ctx.cwd)?;
    let project = resolution.anchor.unwrap_or_else(|| ctx.cwd.clone());
    collect_open_in_with_states(
        ctx,
        &resolution.directory,
        &project,
        kind,
        workbenches,
        shared_states,
        true,
    )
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
    collect_open_in_with_states(ctx, dir, project, kind, workbenches, None, true)
}

pub(super) fn collect_open_in_with_states(
    ctx: &Ctx,
    dir: &Path,
    project: &Path,
    kind: Option<&str>,
    workbenches: bool,
    shared_states: Option<SharedStatesHint<'_>>,
    try_cache: bool,
) -> Result<OpenItems> {
    if let Some(kind) = kind {
        if !is_actionable_kind(kind) {
            bail!("--kind {kind} is not actionable; inventory accepts todo|handoff|plan|discussion|later|feature-request|feedback");
        }
    }
    if try_cache {
        if let Ok(root) = Store::resolve_root(project) {
            if let Ok(Some(store)) = Store::open_at_for(&root, project) {
                if let Some(cached) = projection_cache::read(&store, dir) {
                    return Ok(open_items_from_cached(
                        ctx,
                        dir,
                        project,
                        kind,
                        workbenches,
                        Utc::now(),
                        &cached,
                    ));
                }
            }
        }
    }
    let report = project_inventory_bounded_with_states(
        ctx,
        dir,
        project,
        None,
        false,
        kind,
        false,
        None,
        shared_states,
        false,
    )?;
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
        match item.facts.tier {
            Some("later") => result.later.push(item),
            Some("feature-request") => result.feature_requests.push(item),
            Some("feedback") => result.feedback.push(item),
            _ => result.open.push(item),
        }
    }
    Ok(result)
}

pub(super) fn open(ctx: &Ctx, kind: Option<String>, json: bool) -> Result<i32> {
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
