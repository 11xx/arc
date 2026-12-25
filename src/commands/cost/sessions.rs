use super::*;

/// A coordinate as read under the harness that ran it: a route or a declared
/// model may carry that harness as a prefix, `claude:claude-opus-5-5#medium`,
/// which a `harness:model#effort` label already names once.
pub(super) fn on_harness(harness: &str, coordinate: String) -> String {
    match coordinate
        .strip_prefix(harness)
        .and_then(|rest| rest.strip_prefix(':'))
    {
        Some(rest) if !rest.is_empty() => rest.to_string(),
        _ => coordinate,
    }
}

/// Whether a coordinate's prefix names a harness tapes reads recordings of,
/// as `codex` in `codex:gpt-6.1-sol#high` does.
pub(super) fn names_harness(coordinate: &str) -> bool {
    coordinate.split_once(':').is_some_and(|(prefix, rest)| {
        !rest.is_empty() && agent_tapes_core::model::TokenConvention::of(prefix).is_some()
    })
}

/// The model of a `model[#effort]` coordinate, without its effort.
pub(super) fn model_of(coordinate: &str) -> Option<String> {
    let model = coordinate.split('#').next().unwrap_or(coordinate).trim();
    (!model.is_empty()).then(|| model.to_string())
}

/// The `harness:id` an event was recorded on behalf of, before anything
/// says whether it names a session, with the model the subject declares for
/// it: `harness:id:model[#effort]`, either form followed by a parenthesized
/// label or not, names the session `id` served by `model`.
pub(super) fn subject_of(event: &Event) -> Option<((String, String), Option<String>)> {
    let (harness, id, model) = crate::coordinate::session_subject(event.on_behalf_of.as_deref()?)?;
    Some((
        (harness.to_string(), id.to_string()),
        model.map(str::to_string),
    ))
}

/// Why a subject session nothing on this machine holds has no figure.
pub(super) const NOT_LOCATED: &str = "not located on this machine";

/// Whether `id` has the shape `harness` gives a session id, so it names no
/// model, person or label: a UUID, as Claude, Codex and Pi write one, a
/// Claude cloud session's `cse_…`, or an OpenCode `ses_…`.
pub(super) fn session_shaped(harness: &str, id: &str) -> bool {
    let cloud =
        |rest: &str| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric());
    crate::coordinate::is_session_id(id, None)
        || (harness == "claude" && id.strip_prefix("cse_").is_some_and(cloud))
        || (harness == "opencode" && id.strip_prefix("ses_").is_some_and(|rest| !rest.is_empty()))
}

/// The `--on-behalf-of` subjects in this ledger that name a session: an id
/// the subject harness's tapes reader locates as one of its recordings, as
/// each harness shapes its ids (OpenCode's `ses_…`, a Pi id as its
/// recording names it, a Claude or Codex UUID), one whose store could not
/// answer, one the ledger retains facts for, or one shaped as its harness
/// shapes a session id that nothing on this machine locates. Any other
/// subject, a person, a label or a `harness:model`, names a party and no
/// session.
pub(super) struct Subjects {
    sessions: BTreeSet<(String, String)>,
    /// The sessions among them that only their shape names: their recording
    /// is not on this machine.
    pub(super) unlocated: BTreeSet<(String, String)>,
}

impl Subjects {
    pub(super) fn from_events(
        repository: &[Event],
        changes: &BTreeMap<String, Vec<Event>>,
        backends: &Backends,
    ) -> Self {
        let mut candidates: BTreeSet<(String, String)> = repository
            .iter()
            .filter_map(subject_of)
            .map(|(key, _)| key)
            .collect();
        for events in changes.values() {
            candidates.extend(events.iter().filter_map(subject_of).map(|(key, _)| key));
        }
        let mut subjects = Self {
            sessions: BTreeSet::new(),
            unlocated: BTreeSet::new(),
        };
        for (harness, id) in candidates {
            let stores = backends.of(&harness);
            let located = !retained_for(repository, &harness, &id).is_empty()
                || stores.iter().any(|backend| {
                    // A join that expects misses: no store is walked twice.
                    backend.locate_relative(&id).map_or(true, |session| {
                        session.is_some_and(|session| session.id == id)
                    })
                });
            let shaped = !stores.is_empty() && session_shaped(&harness, &id);
            if !located && !shaped {
                continue;
            }
            if !located {
                subjects.unlocated.insert((harness.clone(), id.clone()));
            }
            subjects.sessions.insert((harness, id));
        }
        subjects
    }

    /// The session `event` was recorded on behalf of, if its subject names
    /// one, with the model the subject declares for it.
    fn of(&self, event: &Event) -> Option<((String, String), Option<String>)> {
        subject_of(event).filter(|(key, _)| self.sessions.contains(key))
    }
}

/// A session an event names.
pub(super) struct Named {
    pub(super) key: (String, String),
    /// It is the event's acting session, not the subject it was recorded on
    /// behalf of.
    own: bool,
    /// The model coordinate a subject declares for its session.
    declared: Option<String>,
}

/// The sessions an event names, each once: its acting session, marked own,
/// and the session it was recorded on behalf of. This one rule decides the
/// work a session is part of, for its membership and for `--footprint`.
pub(super) fn named_sessions(event: &Event, subjects: &Subjects) -> Vec<Named> {
    let actor = match (&event.harness, &event.session) {
        (Some(harness), Some(session))
            if plain_session_id(harness) && plain_session_id(session) =>
        {
            Some((harness.clone(), session.clone()))
        }
        _ => None,
    };
    let subject = subjects
        .of(event)
        .filter(|(subject, _)| Some(subject) != actor.as_ref());
    actor
        .into_iter()
        .map(|key| Named {
            key,
            own: true,
            declared: None,
        })
        .chain(subject.map(|(key, declared)| Named {
            key,
            own: false,
            declared,
        }))
        .collect()
}

/// A session the ledger's events name.
#[derive(Default)]
pub(super) struct Person {
    /// Every work item in this ledger whose events carry the session, as
    /// their acting session or the subject they were recorded on behalf of.
    pub(super) membership: BTreeSet<WorkKey>,
    /// Every item it recorded an own event on.
    pub(super) spanned: BTreeSet<WorkKey>,
    /// Every event it recorded on those items, with the item and the role
    /// its kind gives it.
    pub(super) events: Vec<(agent_tapes_core::attribution::Event<WorkKey>, Option<Role>)>,
    /// What its events on the selected work show it did.
    pub(super) roles: BTreeSet<Role>,
    /// What its events on each selected work item show it did.
    pub(super) roles_by_work: BTreeMap<WorkKey, BTreeSet<Role>>,
    /// The models its own events, or the subjects recorded on its behalf,
    /// declared in each role on the selected work, effort dropped.
    pub(super) models: BTreeMap<Role, BTreeSet<String>>,
    /// The model coordinates its own events on the selected work declared or
    /// resolved, and those its subjects declared, effort kept.
    pub(super) coordinates: BTreeSet<String>,
    /// Its events on the selected work, of any kind.
    selected_events: usize,
    /// It has an event of a role-bearing kind on the selected work.
    pub(super) acts: bool,
    /// It has an event of a role-bearing kind on any work item in this ledger.
    acted_anywhere: bool,
    /// A dispatch binds it, so it is an executor and no participant.
    pub(super) bound: bool,
}

/// The sessions every event in this ledger names, read once, and the acting
/// events that name none.
pub(super) struct Ledger {
    pub(super) people: BTreeMap<(String, String), Person>,
    /// Acting events on the selected work without a usable harness and
    /// session: whoever wrote them cannot be named or measured.
    pub(super) unattributed_events: usize,
    /// No ledger record went unread across any scope.
    pub(super) complete: bool,
    /// No repository-scope or import-batch record went unread, so missing
    /// `run-ended` records are authoritative rather than potentially hidden.
    pub(super) repository_complete: bool,
}

impl Person {
    /// It has several members, and one of them only events recorded on its
    /// behalf name, which give it no span there.
    pub(super) fn spanless(&self) -> bool {
        self.membership.len() > 1 && self.membership.len() > self.spanned.len()
    }

    fn role_names(&self) -> Vec<&'static str> {
        if self.roles.is_empty() {
            vec![NON_ACTING_ROLE]
        } else {
            self.roles.iter().map(|role| role.name()).collect()
        }
    }
}

impl Ledger {
    /// The sessions measured as participants: unbound, and either acting on
    /// the selected work or a divided participant elsewhere in this ledger
    /// whose own events place a share on the selected work.
    pub(super) fn participants(&self) -> impl Iterator<Item = (&(String, String), &Person)> {
        self.people.iter().filter(|(_, person)| {
            !person.bound
                && (person.acts
                    || (person.acted_anywhere && person.selected_events > 0 && person.divided()))
        })
    }
}

/// One pass over the repository's dispatches and every change's events, so a
/// session's membership names each change it acted on, not only the selected
/// ones.
pub(super) fn read_ledger(
    snapshot: &LedgerSnapshot,
    selection: &Selection,
    assigned: &Assigned,
) -> Ledger {
    let selected: BTreeSet<&WorkKey> = selection.items.iter().map(|item| &item.key).collect();
    let subjects = &snapshot.subjects;
    let mut ledger = Ledger {
        people: BTreeMap::new(),
        unattributed_events: 0,
        complete: false,
        repository_complete: false,
    };
    let mut note = |event: &Event, work: WorkKey| {
        let on_selection = selected.contains(&work);
        let named = named_sessions(event, subjects);
        if !named.iter().any(|named| named.own) && on_selection && role_of(&event.payload).is_some()
        {
            ledger.unattributed_events += 1;
        }
        // The subject's event was recorded by the invoker: its instant and
        // session are the invoker's, so it opens no span of the subject. Its
        // model is the subject's, so it credits the invoker with none, and the
        // subject with only what its subject names.
        let for_other_session = named.iter().any(|named| !named.own);
        for Named { key, own, declared } in named {
            let role = acting_role(&event.payload, assigned.bound.contains(&key));
            let harness = key.0.clone();
            let person = ledger.people.entry(key).or_default();
            if role.is_some() {
                person.acted_anywhere = true;
            }
            if own {
                person.spanned.insert(work.clone());
                person.events.push((
                    agent_tapes_core::attribution::Event {
                        at: event.created_at,
                        work: work.clone(),
                        tier: Tier::Bound,
                    },
                    role,
                ));
            }
            person.membership.insert(work.clone());
            if !on_selection {
                continue;
            }
            person.selected_events += 1;
            let model = if own && !for_other_session {
                event.recorder_model().map(str::to_owned)
            } else {
                declared
            };
            if let Some(model) = model.as_deref().filter(|model| portable_coordinate(model)) {
                person.coordinates.insert(model.to_string());
            }
            if let Some(role) = role {
                person.acts = true;
                person.roles.insert(role);
                person
                    .roles_by_work
                    .entry(work.clone())
                    .or_default()
                    .insert(role);
                if let Some(model) = model.as_deref().and_then(model_of) {
                    let model = on_harness(&harness, model);
                    person.models.entry(role).or_default().insert(model);
                }
            }
        }
    };
    for event in &snapshot.repository {
        if let Some(work) = assigned.dispatches.get(&event.event_id) {
            note(event, work.clone());
        }
    }
    // A landing's completion closes each member through a closure derived
    // from it, which makes the lander each member's integrator.
    for change_id in &snapshot.change_ids {
        let derived = snapshot.landings.derived_events(change_id);
        let recorded = snapshot.events(change_id);
        let merged;
        let events = if derived.is_empty() {
            recorded
        } else {
            merged = crate::landing::with_derived(recorded, derived);
            merged.as_slice()
        };
        for event in events {
            note(event, WorkKey::Change(change_id.clone()));
        }
    }
    for (key, person) in &mut ledger.people {
        person.bound = assigned.bound.contains(key);
    }
    ledger.complete = snapshot.gaps.is_empty();
    ledger.repository_complete = !snapshot.gaps.iter().any(is_repository_gap);
    ledger
}

/// The evidence each session with several spans is divided by: an
/// executor's runs, and a participant's own events on each work item.
pub(super) fn span_plans(sessions: &Sessions, ledger: &Ledger) -> BTreeMap<(String, String), Plan> {
    let executors = sessions
        .iter()
        .filter(|(_, (spans, _))| spans.len() > 1)
        .map(|(key, (spans, _))| {
            let plan = Plan {
                spans: spans
                    .iter()
                    .map(|span| agent_tapes_core::attribution::Span {
                        work: span.work.clone(),
                        run: Some(span.dispatch_event_id.clone()),
                        from: span.dispatched_at,
                        to: span.ended_at,
                        tier: Tier::Bound,
                    })
                    .collect(),
                events: Vec::new(),
            };
            (key.clone(), plan)
        });
    let participants = ledger
        .participants()
        .filter(|(_, person)| person.divided())
        .map(|(key, person)| {
            let plan = Plan {
                spans: Vec::new(),
                events: person
                    .events
                    .iter()
                    .map(|(event, _)| event.clone())
                    .collect(),
            };
            (key.clone(), plan)
        });
    executors.chain(participants).collect()
}

/// Sessions that acted on the selected work and are not among the measured
/// rows: a session that holds no acting event kind, one bound to a dispatch
/// elsewhere, and a participant whose recording the store cannot resolve,
/// with the reason. Their consumption is outside assignment coverage, and
/// the view names them without a figure.
pub(super) fn outside_sessions(
    ledger: &Ledger,
    sessions: &[SessionRow],
    unmeasured: &BTreeMap<(String, String), String>,
) -> Vec<Value> {
    ledger
        .people
        .iter()
        .filter(|(key, person)| {
            person.selected_events > 0
                && (unmeasured.contains_key(key)
                    || !sessions
                        .iter()
                        .any(|row| row.harness == key.0 && row.session == key.1))
        })
        .map(|(key, person)| {
            let ((harness, session), events) = (key, person.selected_events);
            let mut row = json!({"harness": harness, "session": session, "events": events});
            if let Some(reason) = unmeasured.get(key) {
                row["roles"] = json!(person.role_names());
                row["reason"] = json!(reason);
            }
            row
        })
        .collect()
}
