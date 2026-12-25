use super::*;

/// What a cost view reads: named targets and range selectors, whose union
/// is the selected work, and how its table groups rows.
#[derive(Default)]
pub struct CostQuery {
    /// Change ids or prefixes and journal artifacts.
    pub targets: Vec<String>,
    /// Every change carrying all of these tags.
    pub tags: Vec<String>,
    /// Every change and journal item this `harness:id` session was bound to
    /// or acted on.
    pub footprint: Option<String>,
    /// Every change with a ledger event at or after this instant.
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    /// Every change with a ledger event at or before this instant.
    pub until: Option<chrono::DateTime<chrono::Utc>>,
    /// Every change in this ledger.
    pub all: bool,
    /// Table groupings, in order: agent, role, model, harness, change or
    /// session.
    pub by: Vec<String>,
    /// How what no item holds is allocated beside the conserving figures.
    pub allocation: Option<Allocation>,
    /// The idle gap that ends a participant's working stretch, in
    /// milliseconds; [`DEFAULT_IDLE_MS`] when absent.
    pub idle: Option<u64>,
    /// The price table `--prices` names.
    pub prices: Option<std::path::PathBuf>,
}

impl CostQuery {
    pub(super) fn idle_ms(&self) -> u64 {
        self.idle.unwrap_or(DEFAULT_IDLE_MS)
    }

    pub fn target(target: &str) -> Self {
        Self {
            targets: vec![target.to_string()],
            ..Self::default()
        }
    }

    fn ranged(&self) -> bool {
        self.targets.len() != 1
            || !self.tags.is_empty()
            || self.footprint.is_some()
            || self.since.is_some()
            || self.until.is_some()
            || self.all
    }

    fn selectors(&self) -> Value {
        json!({"targets": self.targets, "tags": self.tags, "footprint": self.footprint,
            "since": self.since, "until": self.until, "all": self.all})
    }
}

/// A `harness:id` footprint selector, split at its first colon. The id is a
/// session id, or a native child's `<parent>::<agent>` key.
pub(super) fn footprint_key(raw: &str) -> Result<(String, String)> {
    let plain_or_child = |session: &str| match session.split_once("::") {
        Some((parent, agent)) => plain_session_id(parent) && plain_session_id(agent),
        None => plain_session_id(session),
    };
    match raw.split_once(':') {
        Some((harness, session)) if plain_session_id(harness) && plain_or_child(session) => {
            Ok((harness.to_string(), session.to_string()))
        }
        _ => bail!(
            "--footprint takes harness:session, such as claude:<session id>, or a native child's claude:<parent>::<agent>"
        ),
    }
}

/// The targets every range selector names, in a stable order and each once:
/// explicit targets first, then the changes and journal items the selectors
/// add. A change whose state cannot be read for a tag is a selection gap.
pub(super) fn range_targets(
    snapshot: &LedgerSnapshot,
    query: &CostQuery,
    gaps: &mut Vec<Value>,
) -> Result<Vec<String>> {
    let events = &snapshot.repository;
    let subjects = &snapshot.subjects;
    let mut targets: Vec<String> = query.targets.clone();
    let in_window = |at: &chrono::DateTime<chrono::Utc>| {
        query.since.is_none_or(|since| *at >= since) && query.until.is_none_or(|until| *at <= until)
    };
    let windowed = query.since.is_some() || query.until.is_some();
    let footprint = query.footprint.as_deref().map(footprint_key).transpose()?;
    let names = |event: &Event, key: &(String, String)| {
        named_sessions(event, subjects)
            .iter()
            .any(|named| &named.key == key)
    };
    let mut child_bound = false;
    for round in rounds(events) {
        let subject = match &round.subject {
            Some(RunSubject::Change { id }) => id.clone(),
            Some(RunSubject::Journal { file }) => file.clone(),
            _ => continue,
        };
        let windowed_in = windowed
            && std::iter::once(round.dispatch.created_at)
                .chain(round.ending.as_ref().map(|ending| ending.event.created_at))
                .any(|at| in_window(&at))
            && matches!(round.subject, Some(RunSubject::Change { .. }));
        let bound = footprint.as_ref().is_some_and(|key| {
            names(round.dispatch, key)
                || round.binding.iter().any(|binding| {
                    std::iter::once(binding)
                        .chain(&binding.conflicts)
                        .any(|binding| {
                            let session = match binding.parent_session {
                                Some(parent) => super::super::native_child::child_key(
                                    binding.executor_harness,
                                    parent,
                                    binding.executor_session,
                                ),
                                None => binding.executor_session.clone(),
                            };
                            binding.executor_harness == &key.0 && session == key.1
                        })
                })
        });
        child_bound |= bound;
        if windowed_in || bound {
            targets.push(subject);
        }
    }
    if let Some((harness, session)) = footprint
        .as_ref()
        .filter(|(_, session)| session.contains("::"))
    {
        if !child_bound {
            bail!("--footprint {harness}:{session} names a native child no binding records");
        }
    }
    // Only tag selection needs change replay. A failed map leaves tags unknown.
    let rewrites = (!query.tags.is_empty()).then_some(snapshot.rewrites.as_ref());
    // A landing acts on each member it closes, at the time it completed.
    for id in &snapshot.change_ids {
        let change_events =
            crate::landing::with_derived(snapshot.events(id), snapshot.landings.derived_events(id));
        let tagged = rewrites.is_some_and(|rewrites| {
            let projected = rewrites
                .and_then(|res| res.as_ref().ok())
                .and_then(|map| {
                    crate::state::reduce_with_repository(&change_events, map, events).ok()
                });
            match projected {
                Some(state) => query.tags.iter().all(|tag| state.tags.contains(tag)),
                None => {
                    gaps.push(json!({"record": id, "reason": "change state unreadable, so its tags are unknown", "work": []}));
                    false
                }
            }
        });
        let windowed_in = windowed
            && change_events
                .iter()
                .any(|event| in_window(&event.created_at));
        let acted = footprint
            .as_ref()
            .is_some_and(|key| change_events.iter().any(|event| names(event, key)));
        if query.all || tagged || windowed_in || acted {
            targets.push(id.clone());
        }
    }
    let mut seen = BTreeSet::new();
    targets.retain(|target| seen.insert(target.clone()));
    Ok(targets)
}

/// The union of every target's selection: each work item once, every gap,
/// and the selectors that named them.
pub(super) fn select_query(
    ctx: &Ctx,
    snapshot: &LedgerSnapshot,
    query: &CostQuery,
) -> Result<Selection> {
    if !query.ranged() {
        return select(ctx, snapshot, &query.targets[0]);
    }
    let mut gaps = Vec::new();
    let targets = range_targets(snapshot, query, &mut gaps)?;
    if targets.is_empty() {
        bail!("the cost range selects no work");
    }
    let mut items: Vec<WorkItem> = Vec::new();
    let mut named = Vec::new();
    let mut readable = false;
    for target in &targets {
        let selection = select(ctx, snapshot, target)?;
        readable |= selection.readable;
        named.push(selection.target);
        for gap in selection.gaps {
            if !gaps.contains(&gap) {
                gaps.push(gap);
            }
        }
        for item in selection.items {
            match items.iter_mut().find(|held| held.key == item.key) {
                Some(held) => {
                    if held.source.is_none() {
                        held.source = item.source;
                    }
                }
                None => items.push(item),
            }
        }
    }
    let changes = items
        .iter()
        .filter(|item| matches!(item.key, WorkKey::Change(_)))
        .count();
    Ok(Selection {
        target: json!({"kind": "range", "selectors": query.selectors(), "targets": named,
            "changes": changes, "journals": items.len() - changes}),
        items,
        gaps,
        ledger_gaps: Vec::new(),
        readable,
    })
}

/// A change selects itself and its source artifact; an artifact selects its
/// transition lineage and changes begun from it. A citation selects nothing.
pub(super) fn select(ctx: &Ctx, snapshot: &LedgerSnapshot, target: &str) -> Result<Selection> {
    let mut gaps = Vec::new();
    if looks_like_journal(target) {
        let item = selected_journal(ctx, target, &mut gaps);
        let journal = item.key.clone();
        let lineage = item.lineage.clone();
        let mut items = vec![item];
        for change_id in &snapshot.change_ids {
            let change_events = snapshot.events(change_id);
            match opened_reference(change_events) {
                Some(Some(reference)) if possible_journal(&items[0], &reference) => {
                    match artifact_identity(ctx, &reference) {
                        Ok(identity) if items[0].journal_members.contains(&identity) => {
                            items.push(WorkItem {
                                key: WorkKey::Change(change_id.clone()),
                                lineage: Vec::new(),
                                journal_members: BTreeSet::new(),
                                source: Some(journal.clone()),
                                complete: true,
                            });
                        }
                        Ok(_) if items[0].complete => {}
                        _ => selection_gap(
                            &mut gaps,
                            change_id,
                            "change journal membership unavailable",
                            std::slice::from_ref(&journal),
                        ),
                    }
                }
                None => selection_gap(
                    &mut gaps,
                    change_id,
                    "change opening unreadable",
                    std::slice::from_ref(&journal),
                ),
                _ => {}
            }
        }
        return Ok(Selection {
            target: json!({"kind": "journal", "file": target, "lineage": lineage}),
            items,
            gaps,
            ledger_gaps: Vec::new(),
            readable: crate::journal::artifact_digest(ctx, target).is_ok(),
        });
    }
    let ids = &snapshot.change_ids;
    let matches: Vec<&String> = ids
        .iter()
        .filter(|id| id.as_str() == target || id.starts_with(target))
        .collect();
    let change_id = if ids.iter().any(|id| id == target) {
        target.to_string()
    } else if matches.len() == 1 {
        matches[0].clone()
    } else if matches.len() > 1 {
        bail!("cost target matches multiple changes");
    } else if rounds(&snapshot.repository)
        .iter()
        .any(|round| matches!(&round.subject, Some(RunSubject::Change { id }) if id == target))
    {
        target.to_string()
    } else {
        bail!("cost target has no readable change or dispatch");
    };
    let held = ids.contains(&change_id);
    let reference = held
        .then(|| opened_reference(snapshot.events(&change_id)))
        .flatten();
    let mut items = vec![WorkItem {
        key: WorkKey::Change(change_id.clone()),
        lineage: Vec::new(),
        journal_members: BTreeSet::new(),
        source: None,
        complete: true,
    }];
    if held && reference.is_none() {
        gaps.push(
            json!({"record": change_id, "reason": "change opening unreadable",
            "work": [items[0].key.label()], "scopes": ["inclusive", "union"]}),
        );
    }
    let readable = reference.is_some();
    if let Some(Some(reference)) = reference {
        let item = selected_journal(ctx, &reference, &mut gaps);
        items[0].source = Some(item.key.clone());
        items.push(item);
    }
    Ok(Selection {
        target: json!({"kind": "change", "id": change_id.clone()}),
        items,
        gaps,
        ledger_gaps: Vec::new(),
        readable,
    })
}

pub(super) struct AssignedRun {
    pub(super) dispatch_event_id: String,
    /// The executor model the dispatch's route names, effort dropped.
    pub(super) model: Option<String>,
    pub(super) role: &'static str,
    pub(super) round: Option<usize>,
    pub(super) candidates: Vec<String>,
    pub(super) conflicting: bool,
    pub(super) invalid: bool,
}

pub(super) type Runs = BTreeMap<WorkKey, Vec<AssignedRun>>;

pub(super) type Sessions = BTreeMap<(String, String), (Vec<Span>, BTreeSet<WorkKey>)>;

/// What the dispatches assign.
pub(super) struct Assigned {
    pub(super) runs: Runs,
    /// The bound sessions with a span in the selection.
    pub(super) sessions: Sessions,
    /// The work each dispatch is for, selected or not.
    pub(super) dispatches: BTreeMap<String, WorkKey>,
    /// Every session any dispatch binds, selected or not.
    pub(super) bound: BTreeSet<(String, String)>,
}

/// The selected runs per work item, every bound session with at least
/// one span in the selection, with all of its spans across the repository:
/// a span on unselected work divides the session beyond the view. A run
/// is a change's when its dispatch names that change's exact id, so what a
/// run is assigned to never moves as other changes are opened.
pub(super) fn assign(ctx: &Ctx, selection: &mut Selection, events: &[Event]) -> Assigned {
    let selected: BTreeSet<WorkKey> = selection
        .items
        .iter()
        .map(|item| item.key.clone())
        .collect();
    let mut runs: Runs = BTreeMap::new();
    let mut sessions: Sessions = BTreeMap::new();
    let mut dispatches = BTreeMap::new();
    let mut bound = BTreeSet::new();
    let mut possible_sessions = BTreeSet::new();
    for round in rounds(events) {
        let mut uncertain = Vec::new();
        let work = match &round.subject {
            Some(RunSubject::Change { id }) => {
                for gap in &selection.gaps {
                    if gap["record"] == *id && gap["reason"] == "change opening unreadable" {
                        uncertain.extend(
                            selection
                                .items
                                .iter()
                                .filter(|item| {
                                    matches!(item.key, WorkKey::Journal(_))
                                        && gap["work"].as_array().is_some_and(|keys| {
                                            keys.contains(&json!(item.key.label()))
                                        })
                                })
                                .map(|item| item.key.clone()),
                        );
                    }
                }
                WorkKey::Change(id.clone())
            }
            Some(RunSubject::Journal { file }) => {
                let candidates: Vec<_> = selection
                    .items
                    .iter()
                    .filter(|item| {
                        matches!(item.key, WorkKey::Journal(_)) && possible_journal(item, file)
                    })
                    .collect();
                match if candidates.is_empty() {
                    None
                } else {
                    Some(artifact_identity(ctx, file))
                } {
                    Some(Ok(identity)) => candidates
                        .iter()
                        .find(|item| item.journal_members.contains(&identity))
                        .map(|item| item.key.clone())
                        .unwrap_or_else(|| {
                            uncertain.extend(
                                candidates
                                    .iter()
                                    .filter(|item| !item.complete)
                                    .map(|item| item.key.clone()),
                            );
                            WorkKey::UnselectedJournal {
                                identity: format!("journal dispatch {}", round.dispatch.event_id),
                                file: portable_journal_file(&identity.1)
                                    .or_else(|| portable_journal_file(file)),
                            }
                        }),
                    Some(Err(_)) => {
                        uncertain.extend(candidates.iter().map(|item| item.key.clone()));
                        WorkKey::UnselectedJournal {
                            identity: format!(
                                "unresolved journal dispatch {}",
                                round.dispatch.event_id
                            ),
                            file: portable_journal_file(file),
                        }
                    }
                    None => WorkKey::UnselectedJournal {
                        identity: format!(
                            "unselected journal dispatch {}",
                            round.dispatch.event_id
                        ),
                        file: portable_journal_file(file),
                    },
                }
            }
            Some(subject) => WorkKey::Other(subject.label()),
            None => WorkKey::Other("unattributed".to_string()),
        };
        dispatches.insert(round.dispatch.event_id.clone(), work.clone());
        if !uncertain.is_empty() {
            selection_gap(
                &mut selection.gaps,
                &round.dispatch.event_id,
                "dispatch journal membership unavailable",
                &uncertain,
            );
        }
        let bindings: Vec<_> = round
            .binding
            .iter()
            .flat_map(|binding| std::iter::once(binding).chain(&binding.conflicts))
            .collect();
        let invalid = bindings.iter().any(|binding| {
            !crate::model::portable_binding(
                binding.executor_harness,
                binding.executor_session,
                binding.handle,
                binding.forked_from,
                binding.parent_session,
            )
        });
        let readable: Vec<_> = bindings
            .iter()
            .filter(|binding| {
                plain_session_id(binding.executor_harness)
                    && plain_session_id(binding.executor_session)
                    && binding
                        .parent_session
                        .as_deref()
                        .is_none_or(plain_session_id)
            })
            .collect();
        // A native child is measured under the key its harness reads it by.
        let session_of =
            |binding: &&&super::super::run::RunBinding<'_>| match binding.parent_session {
                Some(parent) => super::super::native_child::child_key(
                    binding.executor_harness,
                    parent,
                    binding.executor_session,
                ),
                None => binding.executor_session.clone(),
            };
        let candidates: BTreeSet<String> = readable
            .iter()
            .map(|binding| format!("{}:{}", binding.executor_harness, session_of(binding)))
            .collect();
        if selected.contains(&work) {
            let harnesses: BTreeSet<&String> = readable
                .iter()
                .map(|binding| binding.executor_harness)
                .collect();
            let model = match &round.dispatch.payload {
                Payload::RunDispatched { route, .. } => model_of(route),
                _ => None,
            }
            .map(|model| match harnesses.first() {
                Some(harness) if harnesses.len() == 1 => on_harness(harness, model),
                _ => model,
            });
            runs.entry(work.clone()).or_default().push(AssignedRun {
                dispatch_event_id: round.dispatch.event_id.clone(),
                model,
                role: executor_role(
                    round
                        .binding
                        .as_ref()
                        .and_then(|binding| binding.role.as_deref()),
                ),
                round: round.round,
                candidates: candidates.into_iter().collect(),
                conflicting: bindings.len() > 1,
                invalid,
            });
        }
        if invalid && (selected.contains(&work) || !uncertain.is_empty()) {
            selection_gap(
                &mut selection.gaps,
                &round.dispatch.event_id,
                "binding metadata nonportable",
                if uncertain.is_empty() {
                    std::slice::from_ref(&work)
                } else {
                    &uncertain
                },
            );
        }
        for binding in readable.iter() {
            let key = (binding.executor_harness.clone(), session_of(binding));
            bound.insert(key.clone());
            if !uncertain.is_empty() {
                possible_sessions.insert(key.clone());
            }
            let (spans, membership) = sessions.entry(key).or_default();
            membership.insert(work.clone());
            spans.push(Span {
                dispatch_event_id: round.dispatch.event_id.clone(),
                dispatched_at: round.dispatch.created_at,
                ended_at: round.ending.as_ref().map(|ending| ending.event.created_at),
                route: match &round.dispatch.payload {
                    Payload::RunDispatched { route, .. } => route_coordinate(route),
                    _ => None,
                },
                forked_from: binding
                    .forked_from
                    .as_ref()
                    .filter(|id| plain_session_id(id))
                    .cloned(),
                parent: binding.parent_session.clone(),
                caller: round
                    .dispatch
                    .harness
                    .clone()
                    .zip(round.dispatch.session.clone()),
                handle: binding.handle.clone(),
                role: binding.role.clone(),
                round: round.round,
                work: work.clone(),
            });
        }
    }
    sessions.retain(|key, (_, membership)| {
        possible_sessions.contains(key) || membership.iter().any(|work| selected.contains(work))
    });
    Assigned {
        runs,
        sessions,
        dispatches,
        bound,
    }
}

/// Every retained observation of one session, oldest first.
pub(super) fn retained_for<'a>(
    events: &'a [Event],
    harness: &str,
    session: &str,
) -> Vec<(&'a Event, &'a CostFacts)> {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            Payload::CostFactsRetained {
                executor_harness,
                executor_session,
                facts,
            } if executor_harness == harness && executor_session == session => {
                Some((event, &**facts))
            }
            _ => None,
        })
        .collect()
}
