use super::*;

/// The report destination determines how to name accounting domains and
/// whether to include private binding instructions in assignment reasons.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::commands) enum CostOutput {
    Json,
    Text,
    Note,
}

impl CostOutput {
    pub(in crate::commands) fn show(json: bool) -> Self {
        if json {
            Self::Json
        } else {
            Self::Text
        }
    }
}

/// What one read of a target yields: the cost report, and the
/// facts that map a role to the sessions behind it.
pub(in crate::commands) struct CostView {
    pub report: Value,
    pub runs: Vec<ExecutorRun>,
    pub acting: Vec<Acting>,
    /// The report's entries, held while it is.
    _held: Held,
}

/// Print the read-only cost view of a change or a journal artifact. Each
/// work-item and session entry is rendered as it is written, so the view
/// never holds every entry at once; the table renders from the report's
/// frame alone.
pub fn show_cost(ctx: &Ctx, query: &CostQuery, json: bool, detail: bool) -> Result<()> {
    use std::io::Write;
    let assembled = assemble(ctx, query, &Backends::default())?;
    let view = assembled.view();
    let render = Render::new(&assembled, &view, CostOutput::show(json));
    let frame = render.frame();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if json {
        serde_json::to_writer_pretty(
            &mut out,
            &Document {
                render: &render,
                frame: &frame,
            },
        )?;
        writeln!(out)?;
    } else if detail {
        render.write_detail(&mut out, &frame)?;
    } else {
        out.write_all(super::super::cost_table::table_text(&frame).as_bytes())?;
        write_unmeasured_host_delegates(&mut out, &assembled.unmeasured_host_delegates)?;
    }
    out.flush()?;
    Ok(())
}

/// A report written as one document: the frame's parts in order, with the
/// `work` and `sessions` entries each rendered as it is written.
pub(super) struct Document<'r, 'a> {
    render: &'r Render<'a>,
    frame: &'r Value,
}

impl serde::Serialize for Document<'_, '_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let parts = self.frame.as_object().into_iter().flatten();
        let mut map = serializer.serialize_map(self.frame.as_object().map(serde_json::Map::len))?;
        let items = &self.render.selection.items;
        for (key, value) in parts {
            match key.as_str() {
                "work" => map.serialize_entry(
                    key,
                    &Entries(items.len(), |index| self.render.work_entry(&items[index])),
                )?,
                "sessions" => map.serialize_entry(
                    key,
                    &Entries(self.render.sessions.len(), |index| {
                        self.render.session_entry(index)
                    }),
                )?,
                _ => map.serialize_entry(key, value)?,
            }
        }
        map.end()
    }
}

/// A count of entries, each rendered by its index as it is serialized and
/// dropped once written.
pub(super) struct Entries<F>(usize, F);

impl<F: Fn(usize) -> Value> serde::Serialize for Entries<F> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.0))?;
        for index in 0..self.0 {
            let _held = Held::new(1);
            seq.serialize_element(&(self.1)(index))?;
        }
        seq.end()
    }
}

/// Write the evidence the sessions' figures of a query rest on to standard
/// output as one file, or into `output_dir` as a directory of files, and
/// summarize it on standard error. An output directory tapes could not be
/// given is refused before the query is read.
pub fn export_evidence(
    ctx: &Ctx,
    query: &CostQuery,
    output_dir: Option<&std::path::Path>,
) -> Result<()> {
    if let Some(dir) = output_dir {
        evidence::vacant(dir)?;
    }
    let assembled = assemble(ctx, query, &Backends::default())?;
    let producer = format!("arc/{}", env!("CARGO_PKG_VERSION"));
    let written = evidence::render(ctx, &assembled.evidence, &producer, chrono::Utc::now())?;
    let division = evidence::divide(&written.text)?;
    match output_dir {
        None => {
            let [header, records] = division.whole()?;
            print!("{header}{records}");
            eprint!("{}", written.summary());
        }
        Some(dir) => {
            evidence::write_directory(dir, &division)?;
            eprintln!("{}files: {}", written.summary(), division.len());
        }
    }
    Ok(())
}

/// Read the cost view of a change or a journal artifact through `backends`,
/// which a command reading several shares across its reads.
pub(in crate::commands) fn read_cost(
    ctx: &Ctx,
    target: &str,
    prices: Option<&std::path::Path>,
    backends: &Backends,
    output: CostOutput,
) -> Result<CostView> {
    let mut query = CostQuery::target(target);
    query.prices = prices.map(std::path::Path::to_path_buf);
    assemble(ctx, &query, backends)?.into_view(output)
}

/// What one read of a query holds once its sessions are measured: every
/// input of its report, which renders from them entry by entry.
pub(super) struct Assembled {
    pub(super) selection: Selection,
    pub(super) runs: Runs,
    pub(super) sessions: Vec<SessionRow>,
    pub(super) outside: Vec<Value>,
    pub(super) ledger: Ledger,
    unmeasured: BTreeMap<(String, String), String>,
    children: Children,
    bound: BTreeSet<(String, String)>,
    prices: agent_tapes_core::pricing::PriceLookup,
    evidence: evidence::Exported,
    by: Vec<String>,
    allocation: Option<Allocation>,
    idle_ms: u64,
    pub(super) footprint: Option<String>,
    pub(super) unmeasured_host_delegates: Vec<crate::host::t3::UnmeasuredT3Delegate>,
}

/// Read the ledger and measure every session a query selects.
pub(super) fn assemble(ctx: &Ctx, query: &CostQuery, backends: &Backends) -> Result<Assembled> {
    use agent_tapes_core::pricing;
    let prices = if query.prices.is_some() || pricing::environment_table_path().is_some() {
        pricing::lookup(query.prices.as_deref())?
    } else {
        // Arc's default price source is the configured table.
        pricing::lookup_defaults(pricing::default_table_path().as_deref(), None)
    }
    .found;
    let store = ctx.store()?;
    let ledger_snapshot = backends.ledger_snapshot(&store, !query.tags.is_empty());
    let events: &[Event] = &ledger_snapshot.repository;
    let subjects = &ledger_snapshot.subjects;
    let mut selection = select_query(ctx, &ledger_snapshot, query)?;
    qualify_ledger(&mut selection, &ledger_snapshot.gaps);
    let assigned = assign(ctx, &mut selection, events);
    if !selection.readable && assigned.runs.is_empty() && assigned.sessions.is_empty() {
        bail!("cost target has no readable metadata");
    }
    let ledger = read_ledger(&ledger_snapshot, &selection, &assigned);
    let Assigned {
        runs,
        sessions,
        bound,
        ..
    } = assigned;
    let plans = span_plans(&sessions, &ledger);
    let mut fresh = read_all(
        backends,
        sessions
            .keys()
            .chain(ledger.participants().map(|(key, _)| key))
            .filter(|key| !subjects.unlocated.contains(*key))
            .cloned()
            .collect(),
        &plans,
        query.idle_ms(),
    );
    let empty = Plan::default();
    let plan_of = |harness: &str, session: &str| {
        plans
            .get(&(harness.to_string(), session.to_string()))
            .unwrap_or(&empty)
    };
    let mut fresh_read = |harness: &str, session: &str| {
        fresh
            .remove(&(harness.to_string(), session.to_string()))
            .unwrap_or_else(|| {
                read_fresh(
                    backends,
                    harness,
                    session,
                    plan_of(harness, session),
                    query.idle_ms(),
                )
            })
    };
    let mut sessions: Vec<SessionRow> = sessions
        .into_iter()
        .map(|((harness, session), (spans, membership))| {
            let mut measured = measure(
                events,
                &harness,
                &session,
                fresh_read(&harness, &session),
                query.idle_ms(),
            );
            let liveness = SessionLiveness::executor(
                &measured,
                ledger_snapshot.liveness().of(&harness, &session),
                &spans,
                ledger.repository_complete,
            );
            if let Some(facts) = measured.facts.as_mut() {
                facts.incomplete.extend(liveness.incomplete.clone());
            }
            let split = split_of(&measured, plan_of(&harness, &session), true);
            let parent = spans.iter().find_map(|span| span.parent.clone());
            let acted = ledger
                .people
                .get(&(harness.clone(), session.clone()))
                .map(|person| person.roles.clone())
                .unwrap_or_default();
            SessionRow {
                harness,
                session,
                spans,
                membership,
                measured,
                split,
                overlap: BTreeSet::new(),
                participation: None,
                acted,
                liveness: Some(liveness),
                agent: None,
                agent_conflict: None,
                parent,
            }
        })
        .collect();
    // A participant whose recording cannot be read is still a row: its
    // missing figure qualifies every total it would have joined.
    let mut unmeasured = BTreeMap::new();
    for ((harness, session), person) in ledger.participants() {
        let fresh = if subjects
            .unlocated
            .contains(&(harness.clone(), session.clone()))
        {
            Err(NOT_LOCATED.to_string())
        } else {
            fresh_read(harness, session)
        };
        let mut measured = measure(events, harness, session, fresh, query.idle_ms());
        let liveness = SessionLiveness::participant(
            &measured,
            ledger_snapshot.liveness().of(harness, session),
        );
        match (measured.facts.as_mut(), &measured.source) {
            (Some(facts), _) => facts.incomplete.extend(liveness.incomplete.clone()),
            (None, Source::Unavailable(reason)) => {
                unmeasured.insert((harness.clone(), session.clone()), reason.clone());
            }
            (None, _) => {
                unmeasured.insert((harness.clone(), session.clone()), READ_FAILED.to_string());
            }
        }
        let split = match split_of(&measured, plan_of(harness, session), ledger.complete) {
            Split::Whole if person.spanless() => Split::Unsplit(span::ON_BEHALF),
            split => split,
        };
        sessions.push(SessionRow {
            harness: harness.clone(),
            session: session.clone(),
            spans: Vec::new(),
            membership: person.membership.clone(),
            measured,
            split,
            overlap: BTreeSet::new(),
            participation: Some(Participation {
                roles: person.roles.clone(),
                roles_by_work: person.roles_by_work.clone(),
                membership_complete: ledger.complete,
            }),
            acted: person.roles.clone(),
            liveness: Some(liveness),
            agent: None,
            agent_conflict: None,
            parent: None,
        });
    }
    separate_family_parents(&mut sessions, &mut unmeasured);
    for row in &mut sessions {
        if let Some(facts) = row.measured.facts.as_mut() {
            price(facts, prices.table());
        }
    }
    let groups = lineage_groups(&sessions);
    for row in &mut sessions {
        row.overlap = groups
            .iter()
            .find(|group| group.contains(&row.key()))
            .cloned()
            .unwrap_or_default();
    }
    for row in &mut sessions {
        let person = ledger
            .people
            .get(&(row.harness.clone(), row.session.clone()));
        row.attribute(person);
    }
    let outside = outside_sessions(&ledger, &sessions, &unmeasured);
    let evidence = evidence::collect(&sessions, &ledger, &outside);
    selection.ledger_gaps = ledger_snapshot.gaps.clone();
    let mut children = read_all(
        backends,
        unbound_spawned(&sessions, &bound),
        &BTreeMap::new(),
        query.idle_ms(),
    );
    for facts in children.values_mut().flatten() {
        price(facts, prices.table());
    }
    let unmeasured_host_delegates =
        collect_unmeasured_t3_delegates(&store, &selection, events, &bound, &ledger, &sessions);
    Ok(Assembled {
        selection,
        runs,
        sessions,
        outside,
        ledger,
        unmeasured,
        children,
        bound,
        prices,
        evidence,
        by: query.by.clone(),
        allocation: query.allocation,
        idle_ms: query.idle_ms(),
        footprint: query.footprint.clone(),
        unmeasured_host_delegates,
    })
}

pub(super) fn collect_unmeasured_t3_delegates(
    store: &Store,
    selection: &Selection,
    events: &[Event],
    bound: &BTreeSet<(String, String)>,
    ledger: &Ledger,
    sessions: &[SessionRow],
) -> Vec<crate::host::t3::UnmeasuredT3Delegate> {
    if !crate::host::t3::has_store() {
        return Vec::new();
    }
    let mut states = Vec::new();
    for item in &selection.items {
        if let WorkKey::Change(id) = &item.key {
            if let Ok(state) = store.state(id) {
                states.push(state);
            }
        }
    }
    let mut extra_sessions: Vec<(String, String, Option<String>)> = Vec::new();
    for row in sessions {
        let mut saw_change = false;
        for member in &row.membership {
            if let WorkKey::Change(id) = member {
                extra_sessions.push((row.harness.clone(), row.session.clone(), Some(id.clone())));
                saw_change = true;
            }
        }
        if !saw_change {
            extra_sessions.push((row.harness.clone(), row.session.clone(), None));
        }
    }
    let mut bound_handles = BTreeSet::new();
    for event in events {
        if let Payload::RunBound {
            handle: Some(handle),
            ..
        } = &event.payload
        {
            bound_handles.insert(handle.clone());
        }
    }
    let participant_sessions: BTreeSet<(String, String)> =
        ledger.participants().map(|(key, _)| key.clone()).collect();
    let mut unbound_dispatch_by_change: BTreeMap<String, Option<String>> = BTreeMap::new();
    for round in rounds(events) {
        if round.binding.is_none() {
            if let Some(RunSubject::Change { id }) = &round.subject {
                unbound_dispatch_by_change
                    .entry(id.clone())
                    .and_modify(|slot| *slot = None)
                    .or_insert_with(|| Some(round.dispatch.event_id.clone()));
            }
        }
    }
    let state_refs: Vec<_> = states.iter().collect();
    crate::host::t3::unmeasured_cost_delegates(
        &state_refs,
        &extra_sessions,
        bound,
        &bound_handles,
        &participant_sessions,
        &unbound_dispatch_by_change,
    )
}

pub(super) fn unmeasured_host_delegate_lines(
    delegates: &[crate::host::t3::UnmeasuredT3Delegate],
) -> Vec<String> {
    let mut by_thread: BTreeMap<&str, Vec<&crate::host::t3::UnmeasuredT3Delegate>> =
        BTreeMap::new();
    for delegate in delegates {
        by_thread
            .entry(delegate.thread_id.as_str())
            .or_default()
            .push(delegate);
    }
    let mut lines = Vec::new();
    for (_, group) in by_thread {
        let count = group.len();
        let noun = if count == 1 { "delegate" } else { "delegates" };
        lines.push(format!(
            "{count} T3 {noun} on this thread unmeasured; bind with `{}`",
            group[0].bind_hint
        ));
    }
    lines
}

pub(super) fn write_unmeasured_host_delegates(
    out: &mut impl std::io::Write,
    delegates: &[crate::host::t3::UnmeasuredT3Delegate],
) -> std::io::Result<()> {
    if delegates.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "unmeasured host delegates (advisory, t3-projection, authoritative: false):"
    )?;
    for line in unmeasured_host_delegate_lines(delegates) {
        writeln!(out, "  {line}")?;
    }
    if delegates.len() > 1 {
        for delegate in delegates {
            writeln!(out, "  - {}", delegate.text_line())?;
        }
    }
    Ok(())
}

impl Assembled {
    fn view(&self) -> View<'_> {
        View {
            by: &self.by,
            prices: &self.prices,
            allocation: self.allocation,
            idle_ms: self.idle_ms,
            children: &self.children,
            bound: &self.bound,
        }
    }

    /// The whole report, and the facts that map a role to its sessions.
    fn into_view(self, output: CostOutput) -> Result<CostView> {
        let (report, held) = {
            let view = self.view();
            Render::new(&self, &view, output).report()
        };
        let Assembled {
            runs,
            sessions,
            ledger,
            unmeasured,
            ..
        } = self;
        let executor_runs = runs
            .iter()
            .flat_map(|(work, runs)| {
                runs.iter().map(|run| ExecutorRun {
                    work: work.label(),
                    model: run.model.clone(),
                    role: run.role,
                    sessions: if run.conflicting {
                        Vec::new()
                    } else {
                        run.candidates.clone()
                    },
                })
            })
            .collect();
        let acting = ledger
            .people
            .iter()
            .filter(|(_, person)| person.acts)
            .filter_map(|((harness, session), person)| {
                let key = format!("{harness}:{session}");
                let row = sessions.iter().find(|row| row.key() == key)?;
                let served = row
                    .measured
                    .facts
                    .as_ref()
                    .and_then(|facts| facts.served_model.as_deref())
                    .and_then(model_of)
                    .map(|model| on_harness(harness, model));
                Some(Acting {
                    kind: if person.bound {
                        "executor"
                    } else {
                        "participant"
                    },
                    roles: person.roles.iter().map(|role| role.name()).collect(),
                    served,
                    models: person
                        .models
                        .iter()
                        .map(|(role, models)| (role.name(), models.clone()))
                        .collect(),
                    unmeasured: unmeasured.get(&(harness.clone(), session.clone())).cloned(),
                    key,
                })
            })
            .collect();
        Ok(CostView {
            report,
            runs: executor_runs,
            acting,
            _held: held,
        })
    }
}

/// The spawned children each row's recording names under their own session
/// ids that no dispatch binds: they are listed under their parent, outside
/// every total, and read for that listing alone.
pub(super) fn unbound_spawned(
    sessions: &[SessionRow],
    bound: &BTreeSet<(String, String)>,
) -> BTreeSet<(String, String)> {
    sessions
        .iter()
        .filter_map(|row| row.measured.facts.as_ref()?.lineage.as_ref())
        .flat_map(|lineage| &lineage.children)
        .map(|child| (child.harness.clone(), child.session.clone()))
        .filter(|key| !bound.contains(key))
        .collect()
}

/// A figure of `counters` alone, in the request basis of `base`, the facts
/// of the session whose recording family holds them.
pub(super) fn counted_facts(
    base: &CostFacts,
    harness: &str,
    counters: &CostCounters,
    complete: bool,
) -> CostFacts {
    let mut facts = base.clone();
    facts.spans = None;
    facts.residual = None;
    facts.events = None;
    facts.lineage = Some(CostLineage::default());
    facts.list_price = None;
    // The child's requests and activity are not its parent's; only the
    // billing of the recording family is shared.
    facts.request_terms = CostRequestTerms {
        billing: base.request_terms.billing.clone(),
        ..CostRequestTerms::default()
    };
    facts.by_model = Vec::new();
    facts.served_model = None;
    facts.attribution_uncertain = false;
    facts.cost_coverage = None;
    facts.harness_estimate_usd = None;
    facts.basis = Some("summed-requests".to_string());
    facts.coverage = Some("session".to_string());
    facts.counters = counters.clone();
    let tokens = agent_tapes_core::model::Tokens {
        input: counters.input,
        output: counters.output,
        reasoning: counters.reasoning,
        cache_read: counters.cache_read,
        cache_write: counters.cache_write,
    };
    facts.disjoint = agent_tapes_core::model::TokenConvention::of(harness)
        .map(|convention| {
            agent_tapes_core::model::DisjointTokens::from_native(&tokens, convention, None)
        })
        .as_ref()
        .and_then(cost_disjoint);
    let mut gaps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for category in CATEGORIES {
        if counter(counters, category).is_none() {
            gaps.entry(category.to_string())
                .or_default()
                .push("recorded category is absent".to_string());
        }
    }
    gaps.entry("usd".to_string())
        .or_default()
        .push("recorded category is absent".to_string());
    facts.quantity_gaps = Some(gaps);
    facts.incomplete = if complete {
        Vec::new()
    } else {
        vec![CHILD_SOURCE_INCOMPLETE.to_string()]
    };
    facts
}

/// A child listed under `parent` with `facts` as its figure, under its own
/// identity so no total reads it as the parent counted again.
pub(super) fn child_row(
    parent: &SessionRow,
    harness: &str,
    session: &str,
    facts: CostFacts,
) -> SessionRow {
    let mut child = parent.with_facts(facts);
    child.harness = harness.to_string();
    child.session = session.to_string();
    child.spans = Vec::new();
    child.membership = BTreeSet::new();
    child.split = Split::Whole;
    child.overlap = BTreeSet::new();
    child.participation = None;
    child.acted = BTreeSet::new();
    child.liveness = None;
    child.agent = None;
    child.agent_conflict = None;
    child.parent = Some(parent.session.clone());
    child
}

/// A child listed under `parent` that has no figure, for `reason`: a total
/// holding it has no amount beside its known subtotal.
pub(super) fn unmeasured_child(
    parent: &SessionRow,
    harness: &str,
    session: &str,
    reason: &str,
) -> SessionRow {
    let mut child = parent.clone();
    child.harness = harness.to_string();
    child.session = session.to_string();
    child.spans = Vec::new();
    child.membership = BTreeSet::new();
    child.measured = Measured {
        source: Source::Unavailable(reason.to_string()),
        facts: None,
        conflict: None,
        retained_liveness: None,
        retained_at: None,
    };
    child.split = Split::Unsplit(span::UNMEASURED);
    child.overlap = BTreeSet::new();
    child.participation = None;
    child.acted = BTreeSet::new();
    child.liveness = None;
    child.agent = None;
    child.agent_conflict = None;
    child.parent = Some(parent.session.clone());
    child
}

/// Why a child recording's figure in its family is a known subtotal: tapes
/// read a record it could not count, or a request that failed.
pub(super) const CHILD_SOURCE_INCOMPLETE: &str =
    "the child recording holds records its requests do not count";

/// A parent's native family: each child its recording names, bound to a
/// row or listed with the consumption no binding assigns, outside every
/// total; and for a Claude parent, the recorded total reconciled with the
/// requests of the whole family, and whether the parent's own requests and
/// each child's add up to that union.
pub(super) fn family_json(
    row: &SessionRow,
    sessions: &[SessionRow],
    view: &View<'_>,
) -> Option<Value> {
    let table = view.prices.table();
    let facts = row.measured.facts.as_ref();
    let lineage = facts.and_then(|facts| facts.lineage.as_ref());
    let bound: Vec<&SessionRow> = sessions
        .iter()
        .filter(|child| {
            child.harness == row.harness && child.parent.as_deref() == Some(&row.session)
        })
        .collect();
    // A child any dispatch binds is assigned, to this view's work or to
    // work it does not select; only a child no binding names is unassigned.
    let assigned = |harness: &str, session: &str| {
        view.bound
            .contains(&(harness.to_string(), session.to_string()))
    };
    let natives: Vec<&CostNativeChild> = lineage
        .map(|lineage| lineage.native_children.iter().collect())
        .unwrap_or_default();
    let spawned: Vec<&CostRelative> = lineage
        .map(|lineage| lineage.children.iter().collect())
        .unwrap_or_default();
    if bound.is_empty() && natives.is_empty() && spawned.is_empty() {
        return None;
    }
    let residual = facts
        .and_then(|facts| facts.residual.as_ref())
        .filter(|residual| residual.unavailable.is_none());
    let source_of = |agent: &str| {
        residual.and_then(|residual| {
            residual
                .sources
                .iter()
                .find(|source| source.role == "child" && source.agent.as_deref() == Some(agent))
        })
    };
    let scope = |what: &str| format!("session {} {what}", row.key());
    let mut children = Vec::new();
    let mut unassigned: Vec<SessionRow> = Vec::new();
    let mut unmeasured = 0usize;
    for child in &natives {
        let session = format!("{}::{}", row.session, child.agent);
        let key = format!("{}:{session}", row.harness);
        let held = assigned(&row.harness, &session);
        let figure = facts
            .zip(source_of(&child.agent))
            .and_then(|(facts, source)| {
                let counters = source.identified.as_ref()?;
                let mut figure = counted_facts(facts, &row.harness, counters, source.complete);
                price(&mut figure, table);
                Some((
                    child_row(row, &row.harness, &session, figure),
                    source.requests,
                ))
            });
        let recording = if child.resolved { "present" } else { "missing" };
        let mut entry = json!({"agent": child.agent, "key": key, "role": child.role,
            "recording": recording, "bound": held, "row": bound.iter().any(|row| row.key() == key)});
        let reason = if child.resolved {
            "the family reconciliation holds no figure for it"
        } else {
            CHILD_MISSING
        };
        match &figure {
            Some((figure, requests)) => {
                entry["requests"] = json!(requests);
                entry["totals"] = totals(&[figure], &[], &scope(&format!("child {}", child.agent)));
            }
            None => entry["reason"] = json!(reason),
        }
        if !held {
            match figure {
                Some((figure, _)) => unassigned.push(figure),
                None => {
                    unassigned.push(unmeasured_child(row, &row.harness, &session, reason));
                    unmeasured += 1;
                }
            }
        }
        children.push(entry);
    }
    for child in &spawned {
        let key = format!("{}:{}", child.harness, child.session);
        let held = assigned(&child.harness, &child.session);
        let mut entry = json!({"session": child.session, "key": key, "bound": held,
            "row": bound.iter().any(|row| row.key() == key)});
        if !held {
            match view
                .children
                .get(&(child.harness.clone(), child.session.clone()))
            {
                Some(Ok(facts)) => {
                    let figure = child_row(row, &child.harness, &child.session, facts.clone());
                    entry["totals"] =
                        totals(&[&figure], &[], &scope(&format!("child {}", child.session)));
                    unassigned.push(figure);
                }
                Some(Err(reason)) => {
                    entry["reason"] = json!(reason);
                    unassigned.push(unmeasured_child(
                        row,
                        &child.harness,
                        &child.session,
                        reason,
                    ));
                    unmeasured += 1;
                }
                None => {
                    entry["reason"] = json!(READ_FAILED);
                    unassigned.push(unmeasured_child(
                        row,
                        &child.harness,
                        &child.session,
                        READ_FAILED,
                    ));
                    unmeasured += 1;
                }
            }
        }
        children.push(entry);
    }
    let held: Vec<&SessionRow> = unassigned.iter().collect();
    let mut value = json!({
        "statement": "a parent's figure is its own requests; each child is measured from its own recording, as an executor row where a binding names it, and otherwise listed here outside every total",
        "bound": bound.iter().map(|child| child.key()).collect::<Vec<_>>(),
        "children": children,
        "unassigned": {"children": unassigned.len(), "unmeasured": unmeasured,
            "totals": totals(&held, &[], &scope("unassigned children"))},
    });
    if row.harness == "claude" {
        value["reconciliation"] =
            family_reconciliation(facts.and_then(|facts| facts.residual.as_ref()));
    }
    Some(value)
}

/// The recorded total against the family's identified requests, and whether
/// the parent's own requests and every child's add up to that union. The
/// residual, the recorded total less that union, is the parent's and is no
/// child's; it is shown, never added to a total.
pub(super) fn family_reconciliation(residual: Option<&CostResidual>) -> Value {
    let Some(residual) = residual else {
        return json!({"status": "unavailable", "reason": "reconciliation was not read"});
    };
    if let Some(reason) = &residual.unavailable {
        return json!({"status": "unavailable", "reason": reason});
    }
    let mut differs = Vec::new();
    let mut unestablished = residual.identity_coverage.as_deref() != Some("validated-family");
    for row in &residual.counters {
        // A counter no recording in the family records has nothing to add.
        let recorded = residual.sources.iter().any(|source| {
            source
                .identified
                .as_ref()
                .is_some_and(|counters| counter(counters, &row.counter).is_some())
        });
        if !recorded && row.identified.is_none() {
            continue;
        }
        let parts: Option<u64> = residual.sources.iter().try_fold(0u64, |sum, source| {
            let counters = source.identified.as_ref();
            match counters.and_then(|counters| counter(counters, &row.counter)) {
                Some(amount) => sum.checked_add(amount),
                None if source.requests == 0 => Some(sum),
                None => None,
            }
        });
        match (parts, row.identified) {
            (Some(parts), Some(union)) if parts == union => {}
            (Some(_), Some(_)) => differs.push(row.counter.clone()),
            _ => unestablished = true,
        }
    }
    let status = if unestablished {
        "unestablished"
    } else if differs.is_empty() {
        "conserved"
    } else {
        "not-conserved"
    };
    json!({
        "status": status,
        "statement": "the parent's own requests and each child's add up to the family's identified union per counter unless `differs` names one, as a request two recordings both hold leaves it; the residual is the recorded total less that union, the parent's own, and joins no total",
        "differs": differs,
        "residual": residual.counters,
        "scope_established": residual.scope_established,
    })
}

/// Why a parent session has no figure in a view that measures its native
/// children apart: the only figure held is a recorded total, which covers
/// those children too, so counting it beside them would count them twice.
pub(super) const PARENT_TOTAL_COVERS_CHILDREN: &str = "recorded total covers its native children";

/// A Claude parent whose native children the view measures apart, or whose
/// recording names children with consumption of their own, counts only its
/// own requests. Held facts in the recorded-total basis cannot be separated,
/// so the parent is unmeasured rather than counted with its children twice.
pub(super) fn separate_family_parents(
    sessions: &mut [SessionRow],
    unmeasured: &mut BTreeMap<(String, String), String>,
) {
    let parents: BTreeSet<(String, String)> = sessions
        .iter()
        .filter_map(|row| Some((row.harness.clone(), row.parent.clone()?)))
        .collect();
    for row in sessions.iter_mut().filter(|row| row.harness == "claude") {
        let Some(facts) = row.measured.facts.as_ref() else {
            continue;
        };
        let spawned = facts
            .lineage
            .as_ref()
            .is_some_and(|lineage| !lineage.native_children.is_empty());
        let bound = parents.contains(&(row.harness.clone(), row.session.clone()));
        if (spawned || bound) && facts.basis.as_deref() == Some("recorded-total") {
            row.measured.facts = None;
            row.measured.source = Source::Unavailable(PARENT_TOTAL_COVERS_CHILDREN.to_string());
            row.split = Split::Unsplit(span::UNMEASURED);
            if row.participation.is_some() {
                unmeasured.insert(
                    (row.harness.clone(), row.session.clone()),
                    PARENT_TOTAL_COVERS_CHILDREN.to_string(),
                );
            }
        }
    }
}
