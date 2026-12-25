use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum IdentityKind {
    Coordinate,
    Label,
    Unattributed,
}

impl IdentityKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Coordinate => "coordinate",
            Self::Label => "label",
            Self::Unattributed => "unattributed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct IdentityKey {
    pub(super) kind: IdentityKind,
    pub(super) identity: String,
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

    pub(super) fn unattributed() -> Self {
        Self {
            kind: IdentityKind::Unattributed,
            identity: UNATTRIBUTED.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndState {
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

pub(super) fn change_end_state(state: &ChangeState) -> EndState {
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

pub(in crate::commands) fn is_harness_session_id(harness: &str, value: &str) -> bool {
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
pub(super) fn canonical_coordinate(
    harness: &str,
    model: &str,
    session: Option<&str>,
) -> Option<String> {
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
pub(super) fn canonical_coordinate_from_str(raw: &str, session: Option<&str>) -> Option<String> {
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

pub(super) fn identity_from_subject(subject: &str, flag_model: Option<&str>) -> IdentityKey {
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

pub(super) fn identity_from_debt_identity(
    author: &DebtIdentity,
    allow_actor_label: bool,
) -> IdentityKey {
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
pub(super) fn recorder_model_bound(event: &Event) -> bool {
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

pub(super) fn event_identity(event: &Event) -> IdentityKey {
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
pub(super) fn session_key(value: &str) -> Option<(String, String)> {
    let (harness, session, _) = crate::coordinate::session_subject(value)?;
    is_harness_session_id(harness, session).then(|| (harness.to_string(), session.to_string()))
}

/// `(harness, session_id)` when `value` is a bare session identifier with no
/// explicit model segment (for example `codex:<uuid>`).
pub(super) fn bare_session_key(value: &str) -> Option<(String, String)> {
    let (harness, session, None) = crate::coordinate::session_subject(value)? else {
        return None;
    };
    is_harness_session_id(harness, session).then(|| (harness.to_string(), session.to_string()))
}

/// `(harness, session_id)` for a `DebtIdentity`, checking its structured
/// `harness`/`session` fields as well as its `actor` and `on_behalf_of`.
pub(super) fn debt_identity_session_key(id: &DebtIdentity) -> Option<(String, String)> {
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
pub(super) enum SessionEstablished {
    Unique(String),
    Ambiguous,
}

pub(super) fn tally_session_coordinate(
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

pub(super) fn tally_session_state(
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
pub(super) fn represented_subject_session_coordinate(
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
pub(super) struct ChangeAuthorHistory {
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
pub(super) fn resolve_contributor_direct_coordinate(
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
pub(super) fn resolve_contributor_fallback_coordinate(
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
pub(super) fn patchset_identities(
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
pub(super) fn summarize_by_model(changes: &[(String, ChangeState, Vec<Event>)]) -> Vec<ModelStats> {
    summarize_by_model_windowed(changes, &StatsWindow::default())
}

pub(super) fn summarize_by_model_windowed(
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

pub(super) const BY_MODEL_IDENTITY_WIDTH: usize = 36;

pub(super) const HISTORICAL_LABEL_SUFFIX: &str = " (historical label)";

/// Whether a `label` row in `arc stats --by-model` is a historical placeholder
/// or non-coordinate colon-form subject that could otherwise be mistaken for a
/// real `harness:model[#effort]` coordinate in text output.
pub(super) fn is_historical_placeholder_label(identity: &str, identity_kind: &str) -> bool {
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
pub(super) fn format_by_model_identity(
    identity: &str,
    identity_kind: &str,
    width: usize,
) -> String {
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

pub(super) fn format_rate(rate: &Rate) -> String {
    match rate.rate {
        Some(value) => format!("{:>5.1}% ({}/{})", value * 100.0, rate.count, rate.of),
        None => format!("   n/a ({}/{})", rate.count, rate.of),
    }
}

pub(super) fn load_by_model_changes(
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

pub(super) fn by_model(
    store: &Store,
    change_ids: &[String],
    json: bool,
    window: &StatsWindow,
) -> Result<()> {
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
