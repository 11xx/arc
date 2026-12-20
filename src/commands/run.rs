//! Repository-scoped records for delegated run dispatch and terminal outcomes.

use super::*;
use crate::model::{
    CommitRange, DeferredFinding, Event, Payload, RunFinding, RunJournalSubject, RunOutcome,
    Severity,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const RUN_LIST_SCHEMA: &str = "arc-run-list/1";

/// What a delegated run was dispatched against.
///
/// Rounds are ordinals within a subject, so the subject is what makes a
/// sequence of dispatches one conversation rather than a list. A ledger change
/// is one shape it takes; a fork, a bare commit range, and a journal artifact
/// are the others, and the loop of bounded rounds runs on all four. A journal
/// subject is the reference as the dispatch gave it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RunSubject {
    Change { id: String },
    Fork { slug: String },
    Range { base: String, head: String },
    Journal { file: String },
}

impl RunSubject {
    /// The subject a dispatch payload names, or nothing when it names none.
    fn of(payload: &Payload) -> Option<Self> {
        let Payload::RunDispatched {
            change,
            fork,
            range,
            journal,
            ..
        } = payload
        else {
            return None;
        };
        match (change, fork, range, journal) {
            (Some(id), _, _, _) => Some(Self::Change { id: id.clone() }),
            (_, Some(slug), _, _) => Some(Self::Fork { slug: slug.clone() }),
            (_, _, Some(range), _) => Some(Self::Range {
                base: range.base.clone(),
                head: range.head.clone(),
            }),
            (_, _, _, Some(journal)) => Some(Self::Journal {
                file: journal.file.clone(),
            }),
            _ => None,
        }
    }

    /// How the subject reads in a listing, as the flag that named it.
    pub fn label(&self) -> String {
        match self {
            Self::Change { id } => format!("change {id}"),
            Self::Fork { slug } => format!("fork {slug}"),
            Self::Range { base, head } => format!("range {base}..{head}"),
            Self::Journal { file } => format!("journal {file}"),
        }
    }
}

/// One dispatch, its ordinal within its subject, its backend binding, and its
/// ending.
pub struct Round<'a> {
    /// Absent on a dispatch recorded without a subject. Such a run belongs to
    /// no sequence, so it is numbered in none.
    pub subject: Option<RunSubject>,
    pub round: Option<usize>,
    pub dispatch: &'a Event,
    pub binding: Option<RunBinding<'a>>,
    pub ending: Option<RunEnding<'a>>,
}

/// One deferral no later round on its subject has collected.
pub struct OpenDeferral {
    pub subject: Option<RunSubject>,
    pub round: Option<usize>,
    pub dispatch_event_id: String,
    pub finding: DeferredFinding,
    pub deferred_at: DateTime<Utc>,
}

impl OpenDeferral {
    pub fn age_seconds(&self, now: DateTime<Utc>) -> u64 {
        (now - self.deferred_at).num_seconds().max(0) as u64
    }

    /// The subject this deferral is open on, as a reader names it.
    pub fn subject_label(&self) -> String {
        self.subject
            .as_ref()
            .map(RunSubject::label)
            .unwrap_or_else(|| "unattributed".to_string())
    }
}

/// Every dispatch in the repository, oldest first, numbered within its subject.
///
/// The ordinal is derived here and nowhere else: a round is not a fact anyone
/// records, and a second derivation of it would disagree the first time a
/// dispatch was written out of order.
pub fn rounds(events: &[Event]) -> Vec<Round<'_>> {
    let mut counts: HashMap<RunSubject, usize> = HashMap::new();
    let mut rounds = Vec::new();
    for event in events {
        if !matches!(event.payload, Payload::RunDispatched { .. }) {
            continue;
        }
        let subject = RunSubject::of(&event.payload);
        let round = subject.as_ref().map(|subject| {
            let count = counts.entry(subject.clone()).or_insert(0);
            *count += 1;
            *count
        });
        rounds.push(Round {
            subject,
            round,
            dispatch: event,
            binding: binding_for(events, &event.event_id),
            ending: ending_for(events, &event.event_id),
        });
    }
    rounds
}

/// Every open deferral this repository holds, or nothing when the repository
/// event log cannot be read. Orientation views report ledger state either way.
pub fn open_deferrals_for(store: &Store) -> Vec<OpenDeferral> {
    store
        .orientation_repository_events()
        .map(|events| open_deferrals(&events))
        .unwrap_or_default()
}

/// Deferrals still waiting, newest first.
///
/// A deferral is open until a later round on the same subject collects it.
/// Collection is scoped to the subject because an ID is only meaningful in the
/// sequence that minted it, and a round on other work cannot discharge an
/// obligation it never read.
pub fn open_deferrals(events: &[Event]) -> Vec<OpenDeferral> {
    let rounds = rounds(events);
    let mut open = Vec::new();
    for round in &rounds {
        let Some(ending) = &round.ending else {
            continue;
        };
        for finding in ending.deferred {
            let collected = rounds.iter().any(|later| {
                later.subject == round.subject
                    && later.ending.as_ref().is_some_and(|later_ending| {
                        later_ending.event.created_at > ending.event.created_at
                            && later_ending.collects.iter().any(|id| id == &finding.id)
                    })
            });
            if collected {
                continue;
            }
            open.push(OpenDeferral {
                subject: round.subject.clone(),
                round: round.round,
                dispatch_event_id: round.dispatch.event_id.clone(),
                finding: finding.clone(),
                deferred_at: ending.event.created_at,
            });
        }
    }
    open.sort_by_key(|deferral| std::cmp::Reverse(deferral.deferred_at));
    open
}

#[derive(Debug, Serialize)]
struct RunListDocument {
    schema: &'static str,
    runs: Vec<RunRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    t3_delegates: Vec<crate::host::t3::UnmeasuredT3Delegate>,
}

#[derive(Debug, Serialize)]
pub(crate) struct RunCorrection {
    brief: String,
    standing: &'static str,
    #[serde(flatten)]
    assignment: crate::operator_corrections::Assignment,
}

impl RunCorrection {
    pub(crate) fn summary(&self) -> String {
        format!(
            "correction {} ({}): {}  result={}",
            self.brief, self.standing, self.assignment.delivery, self.assignment.result
        )
    }
}

/// Preserve the same dispatch join in the run and coordination views.
pub(crate) fn by_dispatch(
    corrections: Vec<crate::operator_corrections::Correction>,
) -> HashMap<String, Vec<RunCorrection>> {
    let mut rows = HashMap::<String, Vec<RunCorrection>>::new();
    for correction in corrections {
        for assignment in correction.assignments {
            rows.entry(assignment.dispatch.clone())
                .or_default()
                .push(RunCorrection {
                    brief: correction.brief.clone(),
                    standing: correction.standing,
                    assignment,
                });
        }
    }
    rows
}

#[derive(Debug, Serialize)]
struct RunRow {
    dispatch_event_id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    operator_corrections: Vec<RunCorrection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    correction_gap: Option<&'static str>,
    route: String,
    worktree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<RunSubject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<usize>,
    change: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fork: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    range: Option<CommitRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    journal: Option<RunJournalSubject>,
    /// The journal subject's names across its kind transitions, oldest first,
    /// when its journal resolves.
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_lineage: Option<Vec<String>>,
    brief_event_id: Option<String>,
    note: Option<String>,
    dispatched_at: DateTime<Utc>,
    /// The backend session that executed the run; null while unbound.
    binding: Option<BindingRow>,
    ending_event_id: Option<String>,
    ended_at: Option<DateTime<Utc>>,
    outcome: Option<RunOutcome>,
    ending_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewed_head: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    raised: Vec<RunFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deferred: Vec<DeferredFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    collects: Vec<String>,
    /// The subset of `deferred` no later round on this subject collected.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    open_deferrals: Vec<DeferredFinding>,
}

#[derive(Debug, Serialize)]
struct BindingRow {
    event_id: String,
    executor_harness: String,
    executor_session: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forked_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    bound_at: DateTime<Utc>,
    /// Other distinct binding tuples held for this dispatch.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    conflicts: Vec<BindingRow>,
}

pub fn correction(ctx: &Ctx, args: crate::operator_corrections::Args) -> Result<()> {
    use crate::operator_corrections::{self, Evidence, Record};
    let store = ctx.store()?;
    let _journal = crate::journal::lock_begin_transitions(ctx, None, true)?;
    let id = store.resolve_change(&args.change)?;
    let _transition = store.lock_transition(&id)?;
    let _repository = store.lock_repository_events()?;
    let state = store.state(&id)?;
    let events = store.repository_events()?;
    let (dir, journal) = operator_corrections::local_journal(ctx)?;
    let current =
        operator_corrections::derive(&state, &rounds(&events), Some((&dir, &journal)), false);
    let assignment = current
        .iter()
        .find(|r| r.brief == args.brief_event && r.standing == "operative")
        .and_then(|r| r.assignments.iter().find(|a| a.dispatch == args.dispatch))
        .context("stale or unconfirmed operator correction")?;
    anyhow::ensure!(
        matches!(
            assignment.delivery,
            "assigned" | "pending" | "acknowledged" | "unconfirmed" | "unreached"
        ),
        "correction needs an unambiguous local assignment"
    );
    let report = Evidence {
        dispatch: args.dispatch,
        binding: args.binding_event,
        brief: args.brief_event,
        kind: args.kind,
        evidence: args.evidence,
        ending: args.ending_event,
    };
    let payload = Payload::RunCorrectionRecorded {
        report: Box::new(report),
    };
    ensure_append_allowed(&state, &payload)?;
    let mut event = ctx.event(&store, &id, payload)?;
    if let Payload::RunCorrectionRecorded { report } = &event.payload {
        Record::replay(&state, &event, report, &events)?;
    }
    store.append_local_event(&mut event)?;
    println!("event: {}", event.event_id);
    Ok(())
}

/// Everything one dispatch records.
pub struct DispatchInput {
    pub intent: Option<String>,
    pub route: String,
    pub worktree: String,
    pub change: Option<String>,
    pub fork: Option<String>,
    pub range: Option<String>,
    pub journal: Option<String>,
    pub brief_event_id: Option<String>,
    pub note: Option<String>,
}

/// Record that a caller dispatched a run through a resolved route.
pub fn dispatch_run(ctx: &Ctx, dispatch: DispatchInput) -> Result<()> {
    let DispatchInput {
        intent,
        route,
        worktree,
        change,
        fork,
        range,
        journal,
        brief_event_id,
        note,
    } = dispatch;
    let work_intent = intent
        .as_deref()
        .map(crate::model::WorkIntent::parse)
        .transpose()?;
    let named: Vec<&str> = [
        change.as_ref().map(|_| "--change"),
        fork.as_ref().map(|_| "--fork"),
        range.as_ref().map(|_| "--range"),
        journal.as_ref().map(|_| "--journal"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if named.is_empty() {
        bail!(
            "run dispatch refused: name what the run is against with --change <id>, --fork <slug>, --range <base>..<head>, or --journal <file>"
        );
    }
    if named.len() > 1 {
        bail!(
            "run dispatch refused: a run has one subject, and {} were given",
            named.join(" and ")
        );
    }
    let range = range
        .as_deref()
        .map(CommitRange::parse)
        .transpose()
        .map_err(|error| anyhow::anyhow!("run dispatch refused: {error}"))?;
    let journal = journal
        .map(|file| {
            crate::journal::artifact_digest(ctx, &file)
                .map(|digest| RunJournalSubject { file, digest })
        })
        .transpose()
        .map_err(|error| anyhow::anyhow!("run dispatch refused: {error:#}"))?;

    let store = ctx.store()?;
    let _repository_events = store.lock_repository_events()?;
    let earlier = store.load_repository_events()?;
    let mut event = ctx.event(
        &store,
        Store::REPOSITORY_SCOPE,
        Payload::RunDispatched {
            work_intent,
            route,
            worktree,
            change,
            fork,
            range,
            journal,
            brief_event_id,
            note,
        },
    )?;
    let subject = RunSubject::of(&event.payload);
    let round = rounds(&earlier)
        .iter()
        .filter(|round| round.subject == subject)
        .count()
        + 1;
    store.append_local_repository_event(&mut event)?;
    println!("run dispatched");
    if let Some(subject) = &subject {
        println!("round: {round} of {}", subject.label());
    }
    println!("event: {}", event.event_id);
    drop(_repository_events);
    if let Some(RunSubject::Change { id }) = subject {
        // The dispatch is published. A missing observation cannot turn it
        // into a failed write or imply receipt of the revised assignment.
        if store.holds_change(&id).unwrap_or(false) {
            match store
                .state(&id)
                .and_then(|state| crate::operator_corrections::project(ctx, &store, &state, None))
            {
                Ok(rows) => {
                    if let Some(c) = rows.first().filter(|c| c.standing != "superseded") {
                        let given = matches!(&event.payload,Payload::RunDispatched {brief_event_id:Some(id),..} if id==&c.brief);
                        let basis = if given {
                            "assigned"
                        } else {
                            "brief mismatch or missing"
                        };
                        println!(
                            "operator correction: {} ({}) {basis}, receipt unknown",
                            c.brief, c.standing
                        );
                    }
                }
                Err(_) => eprintln!("warning: operator corrections unavailable"),
            }
        }
    }
    Ok(())
}

/// Everything `run end` records beyond the dispatch it ends.
pub struct EndingInput {
    pub outcome: RunOutcome,
    pub reviewed_head: Option<String>,
    pub raised_json: Option<String>,
    pub deferred_json: Option<String>,
    pub collects: Vec<String>,
    pub note: Option<String>,
}

/// Record a terminal outcome for a previously recorded dispatch.
pub fn end_run(ctx: &Ctx, dispatch_event_id: &str, ending: EndingInput) -> Result<()> {
    // Read the findings before touching the ledger so a malformed file leaves
    // no half-recorded ending behind.
    let raised = read_raised(ending.raised_json.as_deref())?;
    let deferred = read_deferred(ending.deferred_json.as_deref())?;

    let store = ctx.store()?;
    let _repository_events = store.lock_repository_events()?;
    let events = store.load_repository_events()?;
    let dispatch = find_dispatch(&store, &events, dispatch_event_id, "run end")?;
    if let Some(existing) = ending_for(&events, dispatch_event_id) {
        bail!(
            "run end refused: dispatch {dispatch_event_id} already ended with {} in event {}",
            existing.outcome.as_str(),
            existing.event.event_id
        );
    }
    // A collected ID has to name a deferral actually waiting on this subject.
    // Accepting an unknown one would let a round report an obligation
    // discharged that no round ever took on.
    let subject = RunSubject::of(&dispatch.payload);
    let open = open_deferrals(&events);
    for id in &ending.collects {
        if !open
            .iter()
            .any(|deferral| deferral.subject == subject && &deferral.finding.id == id)
        {
            bail!(
                "run end refused: no open deferral {id} on {}",
                subject
                    .as_ref()
                    .map(RunSubject::label)
                    .unwrap_or_else(|| "this run's subject".to_string())
            );
        }
    }

    let outcome = ending.outcome;
    let mut event = ctx.event(
        &store,
        Store::REPOSITORY_SCOPE,
        Payload::RunEnded {
            dispatch_event_id: dispatch_event_id.to_string(),
            outcome,
            reviewed_head: ending.reviewed_head,
            raised,
            deferred: deferred.clone(),
            collects: ending.collects,
            note: ending.note,
        },
    )?;
    store.append_local_repository_event(&mut event)?;
    println!("run ended: {}", outcome.as_str());
    for finding in &deferred {
        println!(
            "deferred: {} {}",
            finding.id,
            crate::render::one_line(&finding.summary)
        );
    }
    println!("event: {}", event.event_id);
    Ok(())
}

/// Who executed a dispatched run, as the caller learned it.
pub struct BindingInput {
    pub executor_harness: Option<String>,
    pub executor_session: Option<String>,
    /// Optional local T3 child thread link (`t3-thread://v2/<env>/<child>` or
    /// `t3:<child>`) resolved to harness, session, and canonical handle.
    pub t3: Option<String>,
    pub handle: Option<String>,
    pub forked_from: Option<String>,
    /// The session that spawned the executor as its native child.
    pub parent_session: Option<String>,
    /// `implementer` or `reviewer`.
    pub role: Option<String>,
}

/// Record which backend session executed a previously recorded dispatch.
///
/// A dispatch has one binding. Writing the same values again records nothing
/// and names the binding already held, so a caller that retries after an
/// interruption converges; different values refuse, because two executors for
/// one dispatch would make every later measurement of it ambiguous.
pub fn bind_run(ctx: &Ctx, dispatch_event_id: &str, binding: BindingInput) -> Result<()> {
    let BindingInput {
        executor_harness,
        executor_session,
        t3,
        handle,
        forked_from,
        parent_session,
        role,
    } = binding;
    let resolved_t3 = if let Some(link) = t3.as_deref() {
        if executor_harness.is_some() || executor_session.is_some() {
            bail!("run bind refused: --t3 cannot be combined with --executor-harness or --executor-session");
        }
        if handle.is_some() {
            bail!("run bind refused: --t3 cannot be combined with --handle");
        }
        Some(
            crate::host::t3::resolve_t3_child_for_bind(link)
                .map_err(|error| anyhow::anyhow!("run bind refused: --t3: {error:#}"))?,
        )
    } else {
        None
    };
    let (executor_harness, executor_session, handle, forked_from, parent_session) =
        match resolved_t3 {
            Some(resolved) => (
                resolved.harness,
                resolved.session,
                resolved.handle,
                forked_from.or(resolved.forked_from),
                parent_session.or(resolved.parent_session),
            ),
            None => (
                executor_harness
                    .context("run bind refused: pass --executor-harness and --executor-session, or --t3 <link>")?,
                executor_session
                    .context("run bind refused: pass --executor-harness and --executor-session, or --t3 <link>")?,
                handle,
                forked_from,
                parent_session,
            ),
        };
    let from_t3 = t3.is_some();
    for (flag, value, harness, allow_t3_handle) in [
        ("--executor-harness", Some(&executor_harness), true, false),
        ("--executor-session", Some(&executor_session), false, false),
        ("--handle", handle.as_ref(), false, true),
        ("--forked-from", forked_from.as_ref(), false, false),
        ("--parent-session", parent_session.as_ref(), false, false),
    ] {
        if let Some(defect) = value.and_then(|value| {
            if allow_t3_handle && crate::model::is_canonical_t3_thread_handle(value) {
                None
            } else {
                binding_defect(value, harness)
            }
        }) {
            bail!("run bind refused: {flag}: {defect}; omit a value nobody established");
        }
    }
    if executor_session.contains("::") {
        bail!("run bind refused: --executor-session: a native child is named by its own id, with its parent under --parent-session");
    }
    // The reader identifies a native child before the ledger lock is taken:
    // a recording can be large, and other writers wait on the lock.
    if let Some(parent) = parent_session.as_deref() {
        if let Err(reason) =
            super::native_child::identify(&executor_harness, parent, &executor_session)
        {
            bail!("run bind refused: --parent-session: {reason}");
        }
    }

    let store = ctx.store()?;
    let _repository_events = store.lock_repository_events()?;
    let events = store.load_repository_events()?;
    ensure_portable_bindings(&events)?;
    find_dispatch(&store, &events, dispatch_event_id, "run bind")?;
    if let Some(existing) = binding_for(&events, dispatch_event_id) {
        if !existing.conflicts.is_empty() {
            bail!("run bind refused: dispatch {dispatch_event_id} has a binding conflict");
        }
        if existing.executor_harness == &executor_harness
            && existing.executor_session == &executor_session
            && existing.handle == &handle
            && existing.forked_from == &forked_from
            && existing.parent_session == &parent_session
            && existing.role == &role
        {
            println!(
                "run already bound: {} session {}",
                existing.executor_harness, existing.executor_session
            );
            println!("event: {}", existing.event.event_id);
            return Ok(());
        }
        bail!(
            "run bind refused: dispatch {dispatch_event_id} is already bound to {} in event {}",
            existing.describe(),
            existing.event.event_id
        );
    }

    let mut event = ctx.event(
        &store,
        Store::REPOSITORY_SCOPE,
        Payload::RunBound {
            dispatch_event_id: dispatch_event_id.to_string(),
            executor_harness: executor_harness.clone(),
            executor_session: executor_session.clone(),
            handle: handle.clone(),
            forked_from,
            parent_session: parent_session.clone(),
            role,
        },
    )?;
    store.append_local_repository_event(&mut event)?;
    match &parent_session {
        Some(parent) => {
            println!("run bound: {executor_harness} child {executor_session} of session {parent}")
        }
        None => println!("run bound: {executor_harness} session {executor_session}"),
    }
    if from_t3 {
        if let Some(handle) = &handle {
            println!("handle: {handle}");
        }
    }
    println!("event: {}", event.event_id);
    Ok(())
}

/// Why a binding value cannot be recorded, or nothing when it can. A harness
/// is a name, so it carries no `:` and is no session id; every value is one
/// token that names something, never a placeholder standing in for nothing.
fn binding_defect(value: &str, harness: bool) -> Option<&'static str> {
    use crate::coordinate::{is_placeholder, is_session_id};
    if value.trim().is_empty() {
        return Some("an empty value names nothing");
    }
    if is_placeholder(value) {
        return Some("a placeholder is not an identity");
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some("an identity carries no whitespace or control characters");
    }
    if value.contains(['/', '\\', '~']) {
        return Some("a binding identity cannot be a recording locator");
    }
    if harness && value.contains(':') {
        return Some("a harness name carries no ':'");
    }
    if harness && is_session_id(value, None) {
        return Some("a session id is not a harness");
    }
    None
}

/// The repository-scoped dispatch `dispatch_event_id` names, or the refusal
/// `verb` gives for an id that names nothing or names another kind of event.
fn find_dispatch<'a>(
    store: &Store,
    events: &'a [Event],
    dispatch_event_id: &str,
    verb: &str,
) -> Result<&'a Event> {
    let Some(dispatch) = events
        .iter()
        .find(|event| event.event_id == dispatch_event_id)
    else {
        if let Some(event) = find_change_event(store, dispatch_event_id)? {
            let kind = crate::render::event_kind_summary(&event.payload).0;
            bail!(
                "{verb} refused: event {dispatch_event_id} is {kind}, not a repository-scoped run-dispatched event"
            );
        }
        bail!("{verb} refused: no event has id {dispatch_event_id}");
    };
    if !matches!(dispatch.payload, Payload::RunDispatched { .. }) {
        let kind = crate::render::event_kind_summary(&dispatch.payload).0;
        bail!("{verb} refused: event {dispatch_event_id} is {kind}, not a run-dispatched event");
    }
    Ok(dispatch)
}

/// A finding as a caller writes it. A deferral may name its own ID; every
/// other field is the recorded one, so the file and the record read alike.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FindingInput {
    summary: String,
    #[serde(default)]
    severity: Option<Severity>,
    #[serde(default)]
    why: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

fn read_findings(source: Option<&str>) -> Result<Vec<FindingInput>> {
    let Some(source) = source else {
        return Ok(Vec::new());
    };
    let text = if source == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("cannot read findings from stdin")?;
        buf
    } else {
        std::fs::read_to_string(source)
            .with_context(|| format!("cannot read findings file {source}"))?
    };
    serde_json::from_str(&text).with_context(|| {
        format!("malformed findings JSON from {source}: expected an array of objects, each with a summary")
    })
}

fn read_raised(source: Option<&str>) -> Result<Vec<RunFinding>> {
    read_findings(source)?
        .into_iter()
        .map(|finding| {
            if finding.why.is_some() || finding.id.is_some() {
                bail!("a raised finding takes a summary and an optional severity; 'why' and 'id' belong to a deferral");
            }
            Ok(RunFinding {
                summary: finding.summary,
                severity: finding.severity,
            })
        })
        .collect()
}

fn read_deferred(source: Option<&str>) -> Result<Vec<DeferredFinding>> {
    read_findings(source)?
        .into_iter()
        .map(|finding| {
            let Some(why) = finding.why.filter(|why| !why.trim().is_empty()) else {
                bail!(
                    "deferred finding {:?} needs a why: a deferral without a reason cannot be told from a finding that was missed",
                    crate::render::one_line(&finding.summary)
                );
            };
            Ok(DeferredFinding {
                id: finding.id.unwrap_or_else(ids::new_deferral_id),
                summary: finding.summary,
                severity: finding.severity,
                why,
            })
        })
        .collect()
}

/// List every recorded dispatch grouped by the subject it ran against, with
/// the rounds numbered within each and the backend session each is bound to.
/// An absent ending remains visible as `open`, an absent binding as
/// `unbound`.
pub fn list_runs(ctx: &Ctx, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let events = store.load_repository_events()?;
    ensure_portable_bindings(&events)?;
    let open = open_deferrals(&events);
    let mut lineages: HashMap<String, Option<Vec<String>>> = HashMap::new();
    let rounds = rounds(&events);
    let mut corrections = HashMap::<String, Vec<RunCorrection>>::new();
    let changes: std::collections::BTreeSet<_> = rounds
        .iter()
        .filter_map(|round| match &round.subject {
            Some(RunSubject::Change { id }) => Some(id),
            _ => None,
        })
        .collect();
    let local = std::cell::OnceCell::new();
    let mut gaps = HashMap::new();
    let read = std::cell::OnceCell::new();
    let want_t3 = crate::host::t3::has_store();
    let mut t3_states = Vec::new();
    for id in changes {
        match store.holds_change(id) {
            Ok(true) => {}
            Ok(false) => {
                gaps.insert(id, "change-missing");
                continue;
            }
            Err(_) => {
                gaps.insert(id, "change-unavailable");
                continue;
            }
        }
        let Some(state) = read
            .get_or_init(|| store.read().ok())
            .as_ref()
            .and_then(|r| r.state(id).ok())
        else {
            gaps.insert(id, "change-unavailable");
            continue;
        };
        if crate::operator_corrections::applies(&state) {
            let journal =
                local.get_or_init(|| crate::operator_corrections::local_journal(ctx).ok());
            corrections.extend(by_dispatch(crate::operator_corrections::derive(
                &state,
                &rounds,
                journal
                    .as_ref()
                    .map(|(dir, events)| (dir.as_path(), events.as_slice())),
                false,
            )));
        }
        if want_t3 {
            t3_states.push(state);
        }
    }
    let t3_delegates = if want_t3 && !rounds.is_empty() {
        let mut bound_sessions = std::collections::BTreeSet::new();
        let mut bound_handles = std::collections::BTreeSet::new();
        let mut extra_sessions = Vec::new();
        let mut unbound_dispatches: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        for event in &events {
            if let Payload::RunBound {
                executor_harness,
                executor_session,
                handle,
                ..
            } = &event.payload
            {
                bound_sessions.insert((executor_harness.clone(), executor_session.clone()));
                if let Some(h) = handle {
                    bound_handles.insert(h.clone());
                }
            }
        }
        for round in &rounds {
            let change_id = match &round.subject {
                Some(RunSubject::Change { id }) => Some(id.clone()),
                _ => None,
            };
            if let (Some(h), Some(s)) = (
                round.dispatch.harness.as_deref(),
                round.dispatch.session.as_deref(),
            ) {
                extra_sessions.push((h.to_owned(), s.to_owned(), change_id.clone()));
            }
            if let Some(binding) = &round.binding {
                extra_sessions.push((
                    binding.executor_harness.clone(),
                    binding.executor_session.clone(),
                    change_id.clone(),
                ));
            }
            if round.binding.is_none() {
                if let Some(id) = change_id {
                    unbound_dispatches
                        .entry(id)
                        .and_modify(|slot| *slot = None)
                        .or_insert_with(|| Some(round.dispatch.event_id.clone()));
                }
            }
        }
        let state_refs: Vec<_> = t3_states.iter().collect();
        crate::host::t3::unbound_delegates_for_run_list(
            &state_refs,
            &extra_sessions,
            &bound_sessions,
            &bound_handles,
            &unbound_dispatches,
        )
    } else {
        Vec::new()
    };
    let rows = rounds
        .iter()
        .rev()
        .map(|round| {
            let lineage = match &round.subject {
                Some(RunSubject::Journal { file }) => lineages
                    .entry(file.clone())
                    .or_insert_with(|| crate::journal::transition_lineage(ctx, file).ok())
                    .clone(),
                _ => None,
            };
            let mut row = run_row(round, &open, lineage);
            row.correction_gap = row.change.as_ref().and_then(|id| gaps.get(id).copied());
            row.operator_corrections = corrections
                .remove(&row.dispatch_event_id)
                .unwrap_or_default();
            row
        })
        .collect::<Vec<_>>();

    if json {
        let document = RunListDocument {
            schema: RUN_LIST_SCHEMA,
            runs: rows,
            t3_delegates,
        };
        println!("{}", serde_json::to_string_pretty(&document)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("no runs");
        return Ok(());
    }
    // Subjects in most-recent-dispatch order, rounds ascending within each:
    // the sequence only reads as a sequence forwards.
    let mut order: Vec<Option<RunSubject>> = Vec::new();
    for row in &rows {
        if !order.contains(&row.subject) {
            order.push(row.subject.clone());
        }
    }
    for subject in order {
        let group = rows
            .iter()
            .rev()
            .filter(|row| row.subject == subject)
            .collect::<Vec<_>>();
        let mut heading = subject
            .as_ref()
            .map(RunSubject::label)
            .unwrap_or_else(|| "unattributed".to_string());
        if let (Some(RunSubject::Journal { file }), Some(current)) = (
            &subject,
            group
                .first()
                .and_then(|row| row.journal_lineage.as_ref())
                .and_then(|lineage| lineage.last()),
        ) {
            if current != file {
                heading.push_str(&format!(" (now {current})"));
            }
        }
        println!("{heading}  {} round(s)", group.len());
        for row in group {
            print_round(row);
        }
    }
    if !t3_delegates.is_empty() {
        println!("t3 delegates (advisory, t3-projection, authoritative: false):");
        for delegate in &t3_delegates {
            println!("  {}", delegate.text_line());
        }
    }
    Ok(())
}

pub(crate) fn ensure_portable_bindings(events: &[Event]) -> Result<()> {
    for event in events {
        if let Payload::RunBound {
            executor_harness,
            executor_session,
            handle,
            forked_from,
            parent_session,
            ..
        } = &event.payload
        {
            if !crate::model::portable_binding(
                executor_harness,
                executor_session,
                handle,
                forked_from,
                parent_session,
            ) {
                bail!(
                    "run binding {} contains nonportable metadata; assignment is incomplete",
                    event.event_id
                );
            }
        }
    }
    Ok(())
}

fn print_round(row: &RunRow) {
    let outcome = row.outcome.map(RunOutcome::as_str).unwrap_or("open");
    let round = row
        .round
        .map_or_else(|| "round -".to_string(), |round| format!("round {round}"));
    let mut line = format!(
        "  {round}  {outcome}  route={}  worktree={}  dispatched={}  dispatch={}",
        crate::render::one_line(&row.route),
        crate::render::one_line(&row.worktree),
        row.dispatched_at.format("%Y-%m-%dT%H:%M:%SZ"),
        row.dispatch_event_id
    );
    if let Some(change) = &row.change {
        line.push_str(&format!("  change={}", crate::render::one_line(change)));
    }
    if let Some(note) = &row.note {
        line.push_str(&format!("  note={}", crate::render::one_line(note)));
    }
    if let Some(note) = &row.ending_note {
        line.push_str(&format!("  ending-note={}", crate::render::one_line(note)));
    }
    println!("{line}");
    if let Some(reason) = row.correction_gap {
        println!("    operator corrections unchecked ({reason})");
    }
    for c in &row.operator_corrections {
        println!("    {}", c.summary());
    }
    match &row.binding {
        Some(binding) => {
            if !binding.conflicts.is_empty() {
                println!("    binding conflict: incompatible executor tuples");
            }
            let mut bound = format!(
                "    executor={} session={}",
                crate::render::one_line(&binding.executor_harness),
                crate::render::one_line(&binding.executor_session)
            );
            if let Some(handle) = &binding.handle {
                bound.push_str(&format!(" handle={}", crate::render::one_line(handle)));
            }
            if let Some(origin) = &binding.forked_from {
                bound.push_str(&format!(" forked-from={}", crate::render::one_line(origin)));
            }
            if let Some(parent) = &binding.parent_session {
                bound.push_str(&format!(" parent={}", crate::render::one_line(parent)));
            }
            if let Some(role) = &binding.role {
                bound.push_str(&format!(" role={}", crate::render::one_line(role)));
            }
            println!("{bound}");
            for conflict in &binding.conflicts {
                println!(
                    "    executor={} session={} handle={} forked-from={} event={}",
                    crate::render::one_line(&conflict.executor_harness),
                    crate::render::one_line(&conflict.executor_session),
                    conflict
                        .handle
                        .as_deref()
                        .map(crate::render::one_line)
                        .unwrap_or_default(),
                    conflict
                        .forked_from
                        .as_deref()
                        .map(crate::render::one_line)
                        .unwrap_or_default(),
                    conflict.event_id,
                );
            }
        }
        None => println!("    unbound"),
    }

    let mut ending = Vec::new();
    if let Some(head) = &row.reviewed_head {
        ending.push(format!("reviewed={}", crate::render::short_sha(head)));
    }
    if !row.raised.is_empty() {
        ending.push(format!("raised={}", row.raised.len()));
    }
    if !row.deferred.is_empty() {
        ending.push(format!(
            "deferred={}  open-deferrals={}",
            row.deferred.len(),
            row.open_deferrals.len()
        ));
    }
    if !row.collects.is_empty() {
        ending.push(format!("collects={}", row.collects.join(",")));
    }
    if !ending.is_empty() {
        println!("    {}", ending.join("  "));
    }
    for finding in &row.open_deferrals {
        println!(
            "    open {}: {} — {}",
            finding.id,
            crate::render::one_line(&finding.summary),
            crate::render::one_line(&finding.why)
        );
    }
}

fn run_row(
    round: &Round<'_>,
    open: &[OpenDeferral],
    journal_lineage: Option<Vec<String>>,
) -> RunRow {
    let Payload::RunDispatched {
        route,
        worktree,
        change,
        fork,
        range,
        journal,
        brief_event_id,
        note,
        ..
    } = &round.dispatch.payload
    else {
        unreachable!("rounds() yields dispatch events only");
    };
    let ending = round.ending.as_ref();
    let deferred: Vec<DeferredFinding> = ending
        .map(|ending| ending.deferred.clone())
        .unwrap_or_default();
    let open_deferrals = deferred
        .iter()
        .filter(|finding| {
            open.iter().any(|deferral| {
                deferral.dispatch_event_id == round.dispatch.event_id
                    && deferral.finding.id == finding.id
            })
        })
        .cloned()
        .collect();
    RunRow {
        operator_corrections: Vec::new(),
        correction_gap: None,
        dispatch_event_id: round.dispatch.event_id.clone(),
        route: route.clone(),
        worktree: worktree.clone(),
        subject: round.subject.clone(),
        round: round.round,
        change: change.clone(),
        fork: fork.clone(),
        range: range.clone(),
        journal: journal.clone(),
        journal_lineage,
        brief_event_id: brief_event_id.clone(),
        note: note.clone(),
        dispatched_at: round.dispatch.created_at,
        binding: round.binding.as_ref().map(binding_row),
        ending_event_id: ending.map(|ending| ending.event.event_id.clone()),
        ended_at: ending.map(|ending| ending.event.created_at),
        outcome: ending.map(|ending| *ending.outcome),
        ending_note: ending.and_then(|ending| ending.note.clone()),
        reviewed_head: ending.and_then(|ending| ending.reviewed_head.clone()),
        raised: ending
            .map(|ending| ending.raised.clone())
            .unwrap_or_default(),
        deferred,
        collects: ending
            .map(|ending| ending.collects.clone())
            .unwrap_or_default(),
        open_deferrals,
    }
}

fn binding_row(binding: &RunBinding<'_>) -> BindingRow {
    BindingRow {
        event_id: binding.event.event_id.clone(),
        executor_harness: binding.executor_harness.clone(),
        executor_session: binding.executor_session.clone(),
        handle: binding.handle.clone(),
        forked_from: binding.forked_from.clone(),
        parent_session: binding.parent_session.clone(),
        role: binding.role.clone(),
        bound_at: binding.event.created_at,
        conflicts: binding.conflicts.iter().map(binding_row).collect(),
    }
}

/// The ending recorded against one dispatch, with the payload already read.
/// Returning the fields rather than the event keeps every caller off a
/// re-match that could only fail by construction.
pub struct RunEnding<'a> {
    pub event: &'a Event,
    pub outcome: &'a RunOutcome,
    pub note: &'a Option<String>,
    pub reviewed_head: &'a Option<String>,
    pub raised: &'a Vec<RunFinding>,
    pub deferred: &'a Vec<DeferredFinding>,
    pub collects: &'a Vec<String>,
}

fn ending_for<'a>(events: &'a [Event], dispatch_event_id: &str) -> Option<RunEnding<'a>> {
    events.iter().rev().find_map(|event| match &event.payload {
        Payload::RunEnded {
            dispatch_event_id: id,
            outcome,
            note,
            reviewed_head,
            raised,
            deferred,
            collects,
        } if id == dispatch_event_id => Some(RunEnding {
            event,
            outcome,
            note,
            reviewed_head,
            raised,
            deferred,
            collects,
        }),
        _ => None,
    })
}

/// The backend binding recorded against one dispatch, with the payload
/// already read.
pub struct RunBinding<'a> {
    pub event: &'a Event,
    pub executor_harness: &'a String,
    pub executor_session: &'a String,
    pub handle: &'a Option<String>,
    /// Distinct tuples observed for the same dispatch; equal tuples are duplicates.
    pub conflicts: Vec<RunBinding<'a>>,
    pub forked_from: &'a Option<String>,
    pub parent_session: &'a Option<String>,
    pub role: &'a Option<String>,
}

impl RunBinding<'_> {
    /// The binding as a refusal names it.
    fn describe(&self) -> String {
        let mut described = format!(
            "{} session {}",
            self.executor_harness, self.executor_session
        );
        if let Some(handle) = self.handle {
            described.push_str(&format!(" handle {handle}"));
        }
        if let Some(origin) = self.forked_from {
            described.push_str(&format!(" forked-from {origin}"));
        }
        if let Some(parent) = self.parent_session {
            described.push_str(&format!(" parent {parent}"));
        }
        if let Some(role) = self.role {
            described.push_str(&format!(" role {role}"));
        }
        described
    }
}

/// All distinct binding tuples for one dispatch, with conflicts carried on
/// the first observation. Imported duplicates do not change assignment.
pub fn binding_for<'a>(events: &'a [Event], dispatch_event_id: &str) -> Option<RunBinding<'a>> {
    bindings(events.iter(), dispatch_event_id)
}

pub(crate) fn bindings<'a>(
    events: impl Iterator<Item = &'a Event>,
    dispatch_event_id: &str,
) -> Option<RunBinding<'a>> {
    let mut bindings = events.filter_map(|event| match &event.payload {
        Payload::RunBound {
            dispatch_event_id: id,
            executor_harness,
            executor_session,
            handle,
            forked_from,
            parent_session,
            role,
        } if id == dispatch_event_id => Some(RunBinding {
            event,
            executor_harness,
            executor_session,
            handle,
            conflicts: Vec::new(),
            forked_from,
            parent_session,
            role,
        }),
        _ => None,
    });
    let mut first = bindings.next()?;
    for binding in bindings {
        let same = |held: &RunBinding<'_>| {
            held.executor_harness == binding.executor_harness
                && held.executor_session == binding.executor_session
                && held.handle == binding.handle
                && held.forked_from == binding.forked_from
                && held.parent_session == binding.parent_session
                && held.role == binding.role
        };
        if !same(&first) && !first.conflicts.iter().any(same) {
            first.conflicts.push(binding);
        }
    }
    Some(first)
}

fn find_change_event(store: &Store, event_id: &str) -> Result<Option<Event>> {
    let read = store.read()?;
    for change_id in read.change_ids()? {
        if let Some(event) = read
            .events(&change_id)?
            .into_iter()
            .find(|event| event.event_id == event_id)
        {
            return Ok(Some(event));
        }
    }
    Ok(None)
}
