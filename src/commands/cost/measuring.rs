use super::*;

/// A fresh read when the source answers, else the retained facts at the
/// furthest frontier. A fresh read that disagrees with facts retained at the
/// same frontier carries the conflict; neither is added to the other.
/// Read every session's source, several at once: each read is independent,
/// and a lineage read can scan a whole harness store.
pub(super) fn read_all(
    backends: &Backends,
    keys: BTreeSet<(String, String)>,
    plans: &BTreeMap<(String, String), Plan>,
    idle_ms: u64,
) -> BTreeMap<(String, String), std::result::Result<CostFacts, String>> {
    let keys: Vec<(String, String)> = keys.into_iter().collect();
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .clamp(1, 8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let reads = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(keys.len()) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((harness, session)) = keys.get(index) else {
                    break;
                };
                let empty = Plan::default();
                let plan = plans
                    .get(&(harness.clone(), session.clone()))
                    .unwrap_or(&empty);
                let read = read_fresh(backends, harness, session, plan, idle_ms);
                if let Ok(mut reads) = reads.lock() {
                    reads.insert((harness.clone(), session.clone()), read);
                }
            });
        }
    });
    reads.into_inner().unwrap_or_default()
}

pub(super) fn measure(
    events: &[Event],
    harness: &str,
    session: &str,
    fresh: std::result::Result<CostFacts, String>,
    idle_ms: u64,
) -> Measured {
    // The furthest frontier, and among equal frontiers the latest retention.
    let retained = retained_for(events, harness, session)
        .into_iter()
        .max_by_key(|(_, facts)| facts.frontier)
        .map(|(event, facts)| (event, sanitized_facts(facts)));
    match fresh {
        Ok(fresh) => {
            let retained_liveness = retained
                .as_ref()
                .filter(|(_, held)| held.frontier == fresh.frontier)
                .and_then(|(_, held)| held.liveness.clone());
            let conflict = retained
                .as_ref()
                .filter(|(_, held)| {
                    held.frontier == fresh.frontier
                        && held.calculation == fresh.calculation
                        && !same_measurement(held, &fresh)
                })
                .map(|(event, held)| {
                    json!({
                        "retained_event_id": event.event_id,
                        "frontier": held.frontier,
                        "retained": measurement_facts(held),
                        "fresh": measurement_facts(&fresh),
                    })
                });
            Measured {
                source: Source::Fresh,
                facts: Some(fresh),
                conflict,
                retained_liveness,
                retained_at: None,
            }
        }
        Err(reason) => match retained {
            Some((event, mut held)) => {
                at_idle(&mut held, idle_ms);
                Measured {
                    source: Source::Retained(event.event_id.clone(), reason),
                    retained_liveness: held.liveness.clone(),
                    retained_at: Some(event.created_at),
                    facts: Some(held),
                    conflict: None,
                }
            }
            None => Measured {
                source: Source::Unavailable(reason),
                facts: None,
                conflict: None,
                retained_liveness: None,
                retained_at: None,
            },
        },
    }
}

/// Retained facts as a view at `idle_ms` reads them: an estimate made at
/// another idle gap answers another question, so it is withheld and the
/// measured segments stand.
pub(super) fn at_idle(facts: &mut CostFacts, idle_ms: u64) {
    let Some(spans) = facts.spans.as_mut() else {
        return;
    };
    let Some(estimate) = spans
        .estimate
        .as_mut()
        .filter(|estimate| estimate.idle_ms != idle_ms)
    else {
        return;
    };
    estimate.idle_ms = idle_ms;
    estimate
        .withheld
        .get_or_insert_with(|| span::RETAINED_IDLE.to_string());
    for segment in &mut spans.segments {
        segment.estimates.clear();
    }
}

/// Whether the measured facts divide the session along `plan`. A fresh read
/// was made along it; retained facts divide the session only when their
/// segments are the ones the ledger gives it now. A participant's spans are
/// known only while every ledger record is readable.
pub(super) fn split_of(measured: &Measured, plan: &Plan, membership_complete: bool) -> Split {
    if plan.is_empty() {
        return Split::Whole;
    }
    let Some(facts) = measured.facts.as_ref() else {
        return Split::Unsplit(span::UNMEASURED);
    };
    if !membership_complete {
        return Split::Unsplit(span::INCOMPLETE_MEMBERSHIP);
    }
    let plan = plan.cut(None).segments;
    match facts.spans.as_ref() {
        Some(spans) if spans.unsplit.is_some() => Split::Unsplit(span::UNSUPPORTED),
        Some(spans)
            if spans.segments.len() == plan.len()
                && plan
                    .iter()
                    .zip(&spans.segments)
                    .all(|(segment, retained)| span::defines(segment, retained)) =>
        {
            Split::Divided
        }
        _ => Split::Unsplit(span::RETAINED_MISMATCH),
    }
}

/// Two reads measured the same thing, whichever reader made them and
/// whatever liveness each was taken under.
/// Segment figures are compared only when both reads cut the session alike.
pub(super) fn same_measurement(left: &CostFacts, right: &CostFacts) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    left.reader.clone_from(&right.reader);
    left.liveness.clone_from(&right.liveness);
    let definitions = |facts: &CostFacts| {
        facts.spans.as_ref().map(|spans| {
            spans
                .segments
                .iter()
                .map(|segment| {
                    let (from, to, work, runs) = segment.bounds();
                    (from, to, work.to_vec(), runs.to_vec())
                })
                .collect::<Vec<_>>()
        })
    };
    if definitions(&left) != definitions(&right) {
        left.spans = None;
        right.spans = None;
    }
    // Estimates read at another idle gap estimate something else.
    if let (Some(left), Some(right)) = (left.spans.as_mut(), right.spans.as_mut()) {
        if left.estimate != right.estimate {
            for spans in [left, right] {
                spans.estimate = None;
                for segment in &mut spans.segments {
                    segment.estimates.clear();
                }
            }
        }
    }
    left == right
}

/// The facts a conflict compares, without the reader and calculation names
/// or the liveness they were taken under.
pub(super) fn measurement_facts(facts: &CostFacts) -> Value {
    let mut value = serde_json::to_value(facts).unwrap_or_default();
    if let Some(object) = value.as_object_mut() {
        for name in ["reader", "calculation", "frontier", "liveness"] {
            object.remove(name);
        }
    }
    value
}

pub(super) static BACKEND_SETS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// How many sets of tapes backends this process built for cost reads.
pub(crate) fn backend_sets() -> usize {
    BACKEND_SETS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A read-only snapshot of the ledger's repository events, per-change events,
/// subjects, gaps, and liveness probe. Single-target queries build one once
/// and borrow slices from it; batched `note_cost` runs hold one on
/// [`Backends`] and share it across noted changes while the ledger stands
/// still.
pub(super) struct LedgerSnapshot {
    store_root: std::path::PathBuf,
    pub(super) repository: Vec<Event>,
    pub(super) change_ids: Vec<String>,
    changes: BTreeMap<String, Vec<Event>>,
    pub(super) gaps: Vec<Value>,
    pub(super) subjects: Subjects,
    pub(super) landings: crate::landing::Landings,
    pub(super) rewrites: Option<std::result::Result<crate::rewrite::RewriteMap, String>>,
    liveness: std::sync::OnceLock<Snapshot>,
}

impl LedgerSnapshot {
    pub(super) fn from_read(
        read: &mut CostRead<'_>,
        store: &Store,
        backends: &Backends,
        load_rewrites: bool,
    ) -> Self {
        let repository = read.events(Store::REPOSITORY_SCOPE);
        let change_ids = read.change_ids();
        let mut changes = BTreeMap::new();
        for change_id in &change_ids {
            changes.insert(change_id.clone(), read.events(change_id));
        }
        let subjects = Subjects::from_events(&repository, &changes, backends);
        let landings = crate::landing::Landings::from_events(&repository);
        let rewrites = load_rewrites.then(|| {
            read.rewrites(&repository)
                .map_err(|error| error.to_string())
        });
        Self {
            store_root: store.root.clone(),
            repository,
            change_ids,
            changes,
            gaps: read.gaps.clone(),
            subjects,
            landings,
            rewrites,
            liveness: std::sync::OnceLock::new(),
        }
    }

    pub(super) fn read(store: &Store, backends: &Backends, load_rewrites: bool) -> Self {
        let mut read = CostRead::new(store);
        Self::from_read(&mut read, store, backends, load_rewrites)
    }

    pub(super) fn events(&self, change_id: &str) -> &[Event] {
        self.changes.get(change_id).map_or(&[], Vec::as_slice)
    }

    pub(super) fn liveness(&self) -> &Snapshot {
        self.liveness.get_or_init(Snapshot::read)
    }
}

/// A snapshot and the ledger frontier it was read at.
pub(super) struct SharedLedger {
    frontier: String,
    snapshot: std::sync::Arc<LedgerSnapshot>,
}

/// The tapes backends one cost command reads every session through, by
/// harness, built at its first read. Every worker thread and every change
/// the command reads shares them, so a store's walk, its catalog and its
/// lineage index serve every session the command reads; the sessions a held
/// backend lists are those its walk found.
#[derive(Default)]
pub(in crate::commands) struct Backends {
    pub(super) stores:
        std::sync::OnceLock<BTreeMap<String, Vec<Box<dyn agent_tapes_core::backend::Backend>>>>,
    pub(super) notes: Option<batch::Batch>,
    pub(super) ledger: Option<std::sync::Mutex<Option<SharedLedger>>>,
}

impl Backends {
    pub(in crate::commands) fn for_notes(changes: usize) -> Self {
        let share = changes > 1;
        Self {
            notes: share.then(batch::Batch::default),
            ledger: share.then(Default::default),
            ..Self::default()
        }
    }

    /// The ledger as it stands now. A batch reuses the last snapshot until a
    /// record is published, so each change is still measured against the
    /// ledger of its own turn.
    pub(super) fn ledger_snapshot(
        &self,
        store: &Store,
        load_rewrites: bool,
    ) -> std::sync::Arc<LedgerSnapshot> {
        let read = || std::sync::Arc::new(LedgerSnapshot::read(store, self, load_rewrites));
        let Some(shared) = self.ledger.as_ref().filter(|_| !load_rewrites) else {
            return read();
        };
        // Taken before the read: a record published during it moves the next
        // frontier, never this one.
        let Some(frontier) = cost_read::frontier(store) else {
            return read();
        };
        let mut held = shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(held) = held
            .as_ref()
            .filter(|held| held.frontier == frontier && held.snapshot.store_root == store.root)
        {
            return held.snapshot.clone();
        }
        let snapshot = read();
        *held = Some(SharedLedger {
            frontier,
            snapshot: snapshot.clone(),
        });
        snapshot
    }

    pub(super) fn of(&self, harness: &str) -> &[Box<dyn agent_tapes_core::backend::Backend>] {
        self.stores
            .get_or_init(|| {
                BACKEND_SETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut by_harness: BTreeMap<String, Vec<_>> = BTreeMap::new();
                for backend in agent_tapes_core::backend::backends() {
                    by_harness
                        .entry(backend.harness().to_string())
                        .or_default()
                        .push(backend);
                }
                by_harness
            })
            .get(harness)
            .map_or(&[], Vec::as_slice)
    }
}

/// Why a tapes read gave no figure.
pub(super) const READ_FAILED: &str = "usage read failed";

/// Why a tapes read gave no figure when its store stayed busy or
/// unavailable through every attempt tapes makes: reading again may
/// measure the session.
pub(super) const READ_TRANSIENT: &str = "usage read failed transiently; a later read may succeed";

pub(super) fn read_failed(transient: bool) -> String {
    if transient {
        READ_TRANSIENT
    } else {
        READ_FAILED
    }
    .to_string()
}

/// Measure one session through the pinned tapes reader, over its whole
/// recording, and per segment of `plan` when the ledger gives it several
/// spans. A Claude session that spawned native children is measured by its
/// own requests: its recorded total covers its children too, and they are
/// measured from their own recordings.
pub(super) fn read_fresh(
    backends: &Backends,
    harness: &str,
    session: &str,
    plan: &Plan,
    idle_ms: u64,
) -> std::result::Result<CostFacts, String> {
    let notes = backends.notes.as_ref();
    let backends = backends.of(harness);
    if backends.is_empty() {
        return Err("session store unsupported".to_string());
    }
    if let Some((parent, _)) = session.split_once("::") {
        return read_child(backends, harness, parent, session, plan);
    }
    let resolved = agent_tapes_core::resolve_session(backends, session)
        .map_err(|error| read_failed(error.is_transient()))?;
    if resolved.session.id != session {
        return Err("usage identity mismatch".to_string());
    }
    let selection_warnings = resolved
        .diagnostics
        .latest_warnings(&resolved.session)
        .len();
    let candidate = notes
        .and_then(|batch| batch.candidate(&resolved, harness, plan, idle_ms, selection_warnings));
    if let Some(mut facts) = candidate.as_ref().and_then(batch::Candidate::lookup) {
        // Codex child headers come from a store walk that a later named
        // lookup can refresh. Pi without a parent has no external join.
        if harness == "codex" {
            facts.lineage = Some(read_lineage(backends, harness, session));
        }
        return Ok(facts);
    }
    let pending = candidate.and_then(batch::Candidate::arm);
    let backend = &backends[resolved.backend_index];
    let mut tally = agent_tapes_core::usage::TurnTally::default();
    let mut earliest = None;
    // A participant's request timeline and working stretches come from the
    // same read as its usage.
    let options = agent_tapes_core::backend::StreamOptions {
        timeline: !plan.events.is_empty(),
    };
    let read = backend
        .stream_transcript_with(&resolved.session, None, options, &mut |turn| {
            earliest = earliest.into_iter().chain(turn.ts).min();
            tally.add(&turn);
            Ok(())
        })
        .map_err(|error| read_failed(agent_tapes_core::transient::is_transient(&error)))?;
    let estimating = (!plan.events.is_empty()).then(|| {
        let stretches = agent_tapes_core::usage::stretches(&read, idle_ms as i64);
        Estimating {
            idle_ms,
            withheld: stretches.is_none().then(|| {
                agent_tapes_core::usage::timeline_withheld(&read)
                    .unwrap_or(span::TIMELINE_UNAVAILABLE)
                    .to_string()
            }),
            starts: stretches
                .unwrap_or_default()
                .iter()
                .map(|stretch| stretch.first)
                .collect(),
        }
    });
    let whole = backend
        .stream_session(&resolved.session, &read)
        .map_err(|error| read_failed(agent_tapes_core::transient::is_transient(&error)))?;
    let lineage = read_lineage(backends, harness, session);
    let family = harness == "claude" && !lineage.native_children.is_empty();
    let view = agent_tapes_core::usage::streamed(&whole, tally.clone(), &read);
    let mut facts = if family {
        let spans = read_spans(
            backend.as_ref(),
            &resolved.session,
            &read,
            &tally,
            plan,
            estimating.as_ref(),
            selection_warnings,
            harness,
        );
        let mut own = *spans
            .whole
            .clone()
            .ok_or_else(|| OWN_REQUESTS_UNREAD.to_string())?;
        own.spans = (!plan.is_empty()).then_some(spans);
        own
    } else {
        let mut facts = normalize(&view, selection_warnings, harness);
        if !plan.is_empty() {
            facts.spans = Some(read_spans(
                backend.as_ref(),
                &resolved.session,
                &read,
                &tally,
                plan,
                estimating.as_ref(),
                selection_warnings,
                harness,
            ));
        }
        facts
    };
    if harness == "claude" {
        facts.residual = Some(residual(
            backend.as_ref(),
            &resolved.session,
            &read,
            facts.frontier,
            facts.digest.as_deref(),
        ));
        qualify_residual(&mut facts, harness);
    }
    facts.source_started_at = earliest.into_iter().chain(whole.started_at).min();
    facts.source_start_uncertain = whole.start_uncertain
        || view.truncated
        || !view.truncation.is_empty()
        || view.read.as_ref().is_none_or(|read| !read.gaps.is_empty());
    let mut lineage = lineage;
    if view
        .consumption
        .as_ref()
        .is_some_and(|consumption| consumption.identity.fork_parent_unestablished)
    {
        lineage
            .unknown
            .push("lineage relative unresolved".to_string());
        lineage.unknown.sort();
        lineage.unknown.dedup();
    }
    facts.lineage = Some(lineage);
    if let Some(pending) = pending {
        pending.remember(&facts, read.source_revision.as_deref());
    }
    Ok(facts)
}

/// Why a Claude parent with native children has no figure: its own requests
/// could not be read apart from the recorded total that covers its children.
pub(super) const OWN_REQUESTS_UNREAD: &str = "parent requests unread apart from its children";

/// Measure a native child held under its parent's recording, by its own
/// requests. Its tie to the parent is the binding's, not an overlap.
pub(super) fn read_child(
    backends: &[Box<dyn agent_tapes_core::backend::Backend>],
    harness: &str,
    parent: &str,
    key: &str,
    plan: &Plan,
) -> std::result::Result<CostFacts, String> {
    let resolved = agent_tapes_core::resolve_session(backends, parent)
        .map_err(|error| read_failed(error.is_transient()))?;
    if resolved.session.id != parent {
        return Err(READ_FAILED.to_string());
    }
    let backend = &backends[resolved.backend_index];
    let (children, failures) = backend.window_children(&resolved.session);
    let Some(child) = children.into_iter().find(|child| child.id == key) else {
        let unreadable = failures.iter().any(|failure| failure.starts_with(key));
        return Err(if unreadable {
            READ_FAILED
        } else {
            CHILD_MISSING
        }
        .to_string());
    };
    let mut tally = agent_tapes_core::usage::TurnTally::default();
    let mut earliest = None;
    let read = backend
        .stream_transcript(&child, None, &mut |turn| {
            earliest = earliest.into_iter().chain(turn.ts).min();
            tally.add(&turn);
            Ok(())
        })
        .map_err(|error| read_failed(agent_tapes_core::transient::is_transient(&error)))?;
    let selection_warnings = resolved
        .diagnostics
        .latest_warnings(&resolved.session)
        .len();
    let spans = read_spans(
        backend.as_ref(),
        &child,
        &read,
        &tally,
        plan,
        None,
        selection_warnings,
        harness,
    );
    let mut facts = *spans.whole.clone().ok_or_else(|| READ_FAILED.to_string())?;
    facts.spans = (!plan.is_empty()).then_some(spans);
    facts.source_started_at = earliest.into_iter().chain(child.started_at).min();
    facts.source_start_uncertain = child.start_uncertain || !read.gaps.is_empty();
    facts.lineage = Some(CostLineage::default());
    Ok(facts)
}

/// Why a bound native child has no figure: its parent's store holds no
/// recording for it.
pub(super) const CHILD_MISSING: &str = "child recording missing";

/// The session's recorded relatives. A child recording its parent's store
/// holds under it, named by agent id rather than a session id, is a native
/// child: it is measured from its own recording when a binding names it, and
/// is listed under its parent otherwise, never an unresolved relative.
pub(super) fn read_lineage(
    backends: &[Box<dyn agent_tapes_core::backend::Backend>],
    harness: &str,
    session: &str,
) -> CostLineage {
    let view = match agent_tapes_core::lineage_full_with_backends(
        backends,
        agent_tapes_core::Selection::IdInHarness {
            id: session,
            harness,
        },
    ) {
        Ok(view) if view.session.id == session => view,
        Ok(_) => {
            return CostLineage {
                unknown: vec!["lineage identity mismatch".to_string()],
                ..CostLineage::default()
            }
        }
        Err(_) => {
            return CostLineage {
                unknown: vec!["lineage read failed".to_string()],
                ..CostLineage::default()
            }
        }
    };
    let mut unknown = Vec::new();
    if !view.notes.is_empty() {
        unknown.push(format!("{} lineage notes", view.notes.len()));
    }
    if view.truncated {
        unknown.push("lineage read bounded".to_string());
    }
    let parent = view.lineage.parent.and_then(|parent| {
        if !parent.resolved && plain_session_id(&parent.native_id) {
            unknown.push("lineage relative unresolved".to_string());
        }
        safe_relative(parent.native_id, &mut unknown)
    });
    let mut native_children = Vec::new();
    let children = view
        .lineage
        .children
        .into_iter()
        .filter_map(|child| {
            let Some(session) = child.session_id else {
                if harness == "claude" && plain_session_id(&child.reference) {
                    native_children.push(CostNativeChild {
                        agent: child.reference,
                        role: child
                            .role
                            .filter(|role| portable_cost_metadata(role) && !role.is_empty()),
                        resolved: child.resolved,
                    });
                } else {
                    unknown.push("lineage relative unresolved".to_string());
                }
                return None;
            };
            if !child.resolved {
                unknown.push("lineage relative unresolved".to_string());
            }
            if !plain_session_id(&child.harness) {
                unknown.push("lineage relative is not a plain session id".to_string());
                return None;
            }
            safe_relative(session, &mut unknown).map(|session| CostRelative {
                harness: child.harness,
                session,
            })
        })
        .collect();
    let forked_from = view
        .lineage
        .forked_from
        .and_then(|id| safe_relative(id, &mut unknown));
    unknown.sort();
    unknown.dedup();
    native_children.sort_by(|left, right| left.agent.cmp(&right.agent));
    native_children.dedup_by(|left, right| left.agent == right.agent);
    CostLineage {
        parent,
        children,
        forked_from,
        unknown,
        native_children,
    }
}

/// A participant's working stretches, which with its own events estimate
/// the segments no item covers, or why they cannot.
pub(super) struct Estimating {
    /// Each working stretch's first stamp, in order.
    starts: Vec<span::Instant>,
    idle_ms: u64,
    withheld: Option<String>,
}

/// The session's figure in each segment of `plan`, read in one pass. The
/// segments and the remainder add up to the whole in the segments' basis.
#[allow(clippy::too_many_arguments)]
pub(super) fn read_spans(
    backend: &dyn agent_tapes_core::backend::Backend,
    session: &agent_tapes_core::model::Session,
    read: &agent_tapes_core::backend::StreamedTranscript,
    tally: &agent_tapes_core::usage::TurnTally,
    plan: &Plan,
    estimating: Option<&Estimating>,
    selection_warnings: usize,
    harness: &str,
) -> CostSpans {
    // The estimate parts are read in the same pass as the segments they cut:
    // each part is a span of its own inside its segment.
    let plan = plan.cut(
        estimating
            .filter(|estimating| estimating.withheld.is_none())
            .map(|estimating| &estimating.starts[..]),
    );
    let Ok(figures) = backend.stream_spans(session, read, &plan.bounds()) else {
        return CostSpans {
            unsplit: Some(span::UNSUPPORTED.to_string()),
            segments: Vec::new(),
            remainder: None,
            remainder_requests: 0,
            whole: None,
            estimate: None,
        };
    };
    let usage = agent_tapes_core::usage::spans(&figures, tally, read);
    let requests = |view: &agent_tapes_core::usage::UsageView| {
        view.span
            .as_ref()
            .map_or(0, |placement| placement.requests as u64)
    };
    let mut segments: Vec<CostSegment> = plan
        .segments
        .iter()
        .zip(&usage.spans)
        .map(|(segment, view)| CostSegment {
            from: segment.from,
            to: segment.to,
            work: span::work_labels(segment),
            runs: segment.runs.clone(),
            requests: requests(view),
            facts: Box::new(normalize(view, selection_warnings, harness)),
            estimates: Vec::new(),
        })
        .collect();
    for (window, view) in plan
        .windows
        .iter()
        .zip(usage.spans.iter().skip(plan.segments.len()))
    {
        if let Some(segment) = segments.get_mut(window.segment) {
            segment.estimates.push(CostEstimatePart {
                from: window.from,
                to: window.to,
                work: window.work.as_ref().map(|(work, _)| work.label()),
                requests: requests(view),
                facts: Box::new(normalize(view, selection_warnings, harness)),
            });
        }
    }
    CostSpans {
        unsplit: None,
        segments,
        estimate: estimating.map(|estimating| CostEstimate {
            basis: Basis::WorkingStretch.as_str().to_string(),
            idle_ms: estimating.idle_ms,
            withheld: estimating.withheld.clone(),
        }),
        remainder_requests: requests(&usage.remainder),
        remainder: Some(Box::new(normalize(
            &usage.remainder,
            selection_warnings,
            harness,
        ))),
        whole: Some(Box::new(normalize(
            &usage.whole,
            selection_warnings,
            harness,
        ))),
    }
}

pub(super) fn safe_relative(id: String, unknown: &mut Vec<String>) -> Option<String> {
    if plain_session_id(&id) {
        Some(id)
    } else {
        unknown.push("lineage relative is not a plain session id".to_string());
        None
    }
}

pub(super) fn sanitized_facts(held: &CostFacts) -> CostFacts {
    let mut facts = held.clone();
    for value in [&mut facts.reader, &mut facts.calculation] {
        if !portable_cost_metadata(value) {
            *value = "retained metadata unavailable".to_string();
            facts
                .incomplete
                .push("retained measurement gap".to_string());
        }
    }
    if facts
        .basis
        .as_deref()
        .is_some_and(|basis| !matches!(basis, "recorded-total" | "summed-requests"))
    {
        facts.basis = None;
        facts
            .incomplete
            .push("retained measurement gap".to_string());
    }
    if facts
        .coverage
        .as_deref()
        .is_some_and(|coverage| !matches!(coverage, "session" | "read-window" | "since-reset"))
    {
        facts.coverage = None;
        facts
            .incomplete
            .push("retained measurement gap".to_string());
    }
    if facts
        .digest
        .as_ref()
        .is_some_and(|digest| !portable_cost_metadata(digest))
    {
        facts.digest = None;
        facts
            .incomplete
            .push("retained measurement gap".to_string());
    }
    if facts
        .selection
        .as_deref()
        .is_some_and(|selection| !portable_selection(selection))
    {
        facts.selection = None;
        facts
            .incomplete
            .push("retained measurement gap".to_string());
    }
    if facts
        .served_model
        .as_deref()
        .is_some_and(|model| !portable_coordinate(model))
    {
        facts.served_model = None;
    }
    // An unreadable liveness answer reads as unknown; the measurement stands.
    if facts
        .liveness
        .as_deref()
        .is_some_and(|liveness| !portable_liveness(liveness))
    {
        facts.liveness = None;
    }
    if let Some(gaps) = facts
        .disjoint
        .as_mut()
        .and_then(|disjoint| disjoint.gaps.as_mut())
    {
        let unknown_category = gaps
            .keys()
            .any(|key| !DISJOINT_CATEGORIES.contains(&key.as_str()));
        gaps.retain(|key, _| DISJOINT_CATEGORIES.contains(&key.as_str()));
        if unknown_category {
            for category in DISJOINT_CATEGORIES {
                gaps.entry(category.to_string())
                    .or_default()
                    .push("quantity coverage was not retained".to_string());
            }
        }
        for reason in gaps.values_mut().flatten() {
            if !portable_quantity_reason(reason) {
                *reason = "quantity coverage was not retained".to_string();
            }
        }
    }
    if facts
        .disjoint
        .as_ref()
        .is_some_and(|disjoint| !disjoint.portable())
    {
        facts.disjoint = None;
        facts
            .incomplete
            .push("retained measurement gap".to_string());
    }
    if facts
        .events
        .as_ref()
        .is_some_and(|events| !events.portable())
    {
        facts.events = None;
        facts
            .incomplete
            .push("retained measurement gap".to_string());
    }
    if let Some(residual) = &mut facts.residual {
        sanitize_residual(residual);
    }
    if let Some(gaps) = &mut facts.quantity_gaps {
        let unknown_category = gaps
            .keys()
            .any(|key| key != "usd" && !CATEGORIES.contains(&key.as_str()));
        gaps.retain(|key, _| key == "usd" || CATEGORIES.contains(&key.as_str()));
        if unknown_category {
            for category in std::iter::once("usd").chain(CATEGORIES) {
                gaps.entry(category.to_string())
                    .or_default()
                    .push("quantity coverage was not retained".to_string());
            }
        }
        for reason in gaps.values_mut().flatten() {
            if !portable_quantity_reason(reason) {
                *reason = "quantity coverage was not retained".to_string();
            }
        }
    }
    qualify_price(&mut facts);
    for reason in &mut facts.incomplete {
        if let Some(coverage) = retained_coverage_reason(reason) {
            *reason = partial_coverage(coverage).to_string();
        } else if !portable_cost_reason(reason) {
            *reason = "retained measurement gap".to_string();
        }
    }
    if let Some(lineage) = &mut facts.lineage {
        let unclassified = lineage
            .unknown
            .iter()
            .filter(|reason| !portable_lineage_reason(reason))
            .count();
        lineage
            .unknown
            .retain(|reason| portable_lineage_reason(reason));
        if unclassified > 0 {
            lineage
                .unknown
                .push(format!("{unclassified} lineage notes"));
        }
        lineage.parent = lineage
            .parent
            .take()
            .and_then(|id| safe_relative(id, &mut lineage.unknown));
        lineage.forked_from = lineage
            .forked_from
            .take()
            .and_then(|id| safe_relative(id, &mut lineage.unknown));
        lineage.native_children.retain(|child| {
            let safe = plain_session_id(&child.agent);
            if !safe {
                lineage
                    .unknown
                    .push("lineage relative is not a plain session id".to_string());
            }
            safe
        });
        for child in &mut lineage.native_children {
            if child
                .role
                .as_deref()
                .is_some_and(|role| !portable_cost_metadata(role))
            {
                child.role = None;
            }
        }
        lineage.children.retain(|child| {
            let safe = plain_session_id(&child.harness) && plain_session_id(&child.session);
            if !safe {
                lineage
                    .unknown
                    .push("lineage relative is not a plain session id".to_string());
            }
            safe
        });
        lineage.unknown.sort();
        lineage.unknown.dedup();
    }
    if let Some(spans) = facts.spans.as_mut() {
        for segment in &mut spans.segments {
            *segment.facts = sanitized_facts(&segment.facts);
            for part in &mut segment.estimates {
                *part.facts = sanitized_facts(&part.facts);
            }
        }
        for figure in spans.remainder.iter_mut().chain(spans.whole.iter_mut()) {
            **figure = sanitized_facts(figure);
        }
        if let Some(withheld) = spans
            .estimate
            .as_mut()
            .and_then(|estimate| estimate.withheld.as_mut())
            .filter(|reason| !portable_cost_metadata(reason))
        {
            *withheld = "retained measurement gap".to_string();
        }
    }
    // Segments that cannot be classified leave the session whole.
    if facts.spans.as_ref().is_some_and(|spans| !spans.portable()) {
        facts.spans = None;
    }
    facts
}
