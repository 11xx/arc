//! A correction is a causal brief revision. The journal owns the settlement,
//! the change owns the attribution, and the repository owns run identities.
use crate::commands::{run, Ctx};
use crate::journal::{self, JournalEvent};
use crate::model::{BriefCause, Event, Payload};
use crate::state::{Brief, ChangeState};
use crate::store::Store;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Source {
    change: String,
    pub previous: String,
    pub file: String,
    pub question: String,
    digest: String,
    settlement: String,
    answer_actor: String,
}

pub type Local<'a> = (&'a Path, &'a [JournalEvent]);

pub fn local_journal(ctx: &Ctx) -> Result<(PathBuf, Vec<JournalEvent>)> {
    let dir = journal::resolve_dir(&ctx.cwd)?;
    let events = journal::local_events(&dir)?.context("operator journal unavailable")?;
    Ok((dir, events))
}

impl Source {
    pub fn resolve(ctx: &Ctx, state: &ChangeState, reference: &str) -> Result<Self> {
        let mut fields = reference.splitn(4, ':');
        let [Some(previous), Some(file), Some(question), Some(digest)] =
            std::array::from_fn(|_| fields.next())
        else {
            anyhow::bail!("expected operator:OLD_EVENT:FILE:QUESTION:sha256:HEX");
        };
        let (dir, events) = local_journal(ctx)?;
        let (settlement, answer_actor) =
            journal::operator_answer(&dir, &events, file, question, digest)
                .map_err(|_| anyhow::anyhow!("operator source unavailable"))?
                .context("expected an unamended, standing operator answer")?;
        Ok(Self {
            change: state.change_id.clone(),
            previous: previous.into(),
            file: file.into(),
            question: question.into(),
            digest: digest.into(),
            settlement,
            answer_actor,
        })
    }

    fn standing(&self, local: Option<Local<'_>>) -> &'static str {
        let Some((dir, events)) = local else {
            return "unavailable";
        };
        match journal::operator_answer(dir, events, &self.file, &self.question, &self.digest) {
            Ok(Some((id, actor))) if id == self.settlement && actor == self.answer_actor => {
                "operative"
            }
            Ok(_) => "withdrawn-or-changed",
            Err(_) => "unavailable",
        }
    }
}

fn lead(event: &Event) -> Result<()> {
    ensure!(
        event.change_id != Store::REPOSITORY_SCOPE
            && event.on_behalf_of.is_none()
            && !crate::coordinate::is_placeholder(&event.actor)
            && !event.actor.trim().is_empty()
            && event.actor_source.is_some_and(|s| s.declared()),
        "operator correction requires a declared lead actor"
    );
    Ok(())
}

fn sources(causes: &[BriefCause]) -> impl Iterator<Item = &Source> {
    causes.iter().filter_map(|c| match c {
        BriefCause::Operator { source } => Some(source.as_ref()),
        _ => None,
    })
}

fn source(brief: &Brief) -> Option<&Source> {
    sources(&brief.caused_by).next()
}

pub fn validate_source(event: &Event, causes: &[BriefCause]) -> Result<()> {
    let mut refs = sources(causes);
    let Some(r) = refs.next() else { return Ok(()) };
    lead(event)?;
    ensure!(
        refs.next().is_none()
            && r.change == event.change_id
            && journal::series::bare_artifact_kind(&r.file).as_deref() == Some("discussion")
            && r.question
                .strip_prefix("q-")
                .is_some_and(|q| !q.is_empty() && q.bytes().all(|b| b.is_ascii_alphanumeric()))
            && r.digest
                .strip_prefix("sha256:")
                .is_some_and(crate::custody::is_digest)
            && crate::custody::is_digest(&r.settlement)
            && !r.answer_actor.trim().is_empty()
            && !crate::coordinate::is_placeholder(&r.answer_actor),
        "invalid or conflicting operator correction source"
    );
    Ok(())
}

pub fn validate_brief(state: &ChangeState, event: &Event, causes: &[BriefCause]) -> Result<()> {
    validate_source(event, causes)?;
    if let Some(r) = sources(causes).next() {
        ensure!(
            !state.is_closed()
                && r.change == state.change_id
                && state
                    .latest_brief()
                    .is_some_and(|b| b.event_id == r.previous)
                && !state
                    .briefs
                    .iter()
                    .filter_map(source)
                    .any(|s| s.settlement == r.settlement),
            "stale operator correction: expected the current brief and a distinct settlement"
        );
    }
    Ok(())
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Delivered,
    Acknowledged,
    Result,
}

#[derive(clap::Args)]
pub struct Args {
    /// Change whose revised brief governs the assignment
    pub change: String,
    /// Exact dispatch event ID on this change
    pub dispatch: String,
    /// Evidence of sending the correction, receiving it, or using it in a completed result
    pub kind: Kind,
    /// Current operator correction brief event ID
    #[arg(long)]
    pub brief_event: String,
    /// Exact executor binding event ID
    #[arg(long)]
    pub binding_event: String,
    /// Opaque evidence ID (letters, digits, hyphen or underscore), never a message or path
    #[arg(long)]
    pub evidence: String,
    /// Exact completed run ending whose result used the corrected brief
    #[arg(long)]
    pub ending_event: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub dispatch: String,
    pub binding: String,
    pub brief: String,
    pub kind: Kind,
    pub evidence: String,
    pub ending: Option<String>,
}

impl Evidence {
    pub fn validate(&self, event: &Event) -> Result<()> {
        lead(event)?;
        ensure!(
            self.ending.is_some() == (self.kind == Kind::Result),
            "only result requires --ending-event"
        );
        ensure!(
            self.evidence != self.dispatch
                && self.evidence != self.binding
                && self.evidence != self.brief
                && self.ending.as_ref() != Some(&self.evidence),
            "correction requires separate evidence"
        );
        for id in [&self.dispatch, &self.binding, &self.brief, &self.evidence]
            .into_iter()
            .chain(&self.ending)
        {
            ensure!(
                crate::ids::validate_id_component(id).is_ok()
                    && !crate::coordinate::is_placeholder(id),
                "expected an exact evidence or event ID"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Record {
    event: String,
    actor: String,
    origin: String,
    #[serde(flatten)]
    evidence: Evidence,
}

impl Record {
    pub fn replay(
        state: &ChangeState,
        event: &Event,
        report: &Evidence,
        events: &[Event],
    ) -> Result<Self> {
        report.validate(event)?;
        let brief = state
            .latest_brief()
            .filter(|b| b.event_id == report.brief && b.origin == event.repository_id)
            .context("stale correction brief")?;
        let r = source(brief).context("expected an operator correction")?;
        ensure!(
            !state.is_closed() && state.change_id == event.change_id,
            "correction requires an open change"
        );
        // A later binding conflict suspends reliance on earlier reports,
        // while the recorded prefix still has to support the attribution.
        let before = |e: &&Event| event.event_id.is_empty() || e.event_id < event.event_id;
        let dispatch = events
            .iter()
            .filter(before)
            .find(|e| e.event_id == report.dispatch)
            .context("unknown correction dispatch")?;
        let Payload::RunDispatched {
            change: Some(change),
            brief_event_id: Some(assigned),
            ..
        } = &dispatch.payload
        else {
            anyhow::bail!("correction needs a change and an exact assigned brief");
        };
        ensure!(
            dispatch.repository_id == event.repository_id
                && change == &state.change_id
                && (assigned == &r.previous || assigned == &brief.event_id)
                && assigned < &dispatch.event_id,
            "dispatch does not name this change and brief"
        );
        let binding = run::bindings(events.iter().filter(before), &report.dispatch)
            .context("missing correction binding")?;
        ensure!(
            binding.event.event_id == report.binding
                && binding.event.repository_id == event.repository_id
                && dispatch.event_id < report.binding
                && binding.conflicts.is_empty(),
            "correction requires the exact unambiguous dispatch binding"
        );
        run::ensure_portable_bindings(std::slice::from_ref(binding.event))?;
        let mut ends = events.iter().filter(before).filter(|e| {
            matches!(&e.payload, Payload::RunEnded { dispatch_event_id, .. }
                if dispatch_event_id == &report.dispatch)
        });
        match (ends.next(), &report.ending) {
            (None, None) => {}
            (Some(end), Some(id))
                if id == &end.event_id
                    && end.repository_id == event.repository_id
                    && end.event_id > brief.event_id
                    && end.event_id > report.binding
                    && ends.next().is_none()
                    && matches!(
                        end.payload,
                        Payload::RunEnded {
                            outcome: crate::model::RunOutcome::Completed,
                            ..
                        }
                    ) => {}
            _ => anyhow::bail!(
                "stale correction: expected an open run or its exact completed result"
            ),
        }
        for prior in &state.correction_reports {
            let held = &prior.evidence;
            if held.dispatch == report.dispatch && held.brief == report.brief {
                ensure!(
                    held.kind != report.kind
                        && held.evidence != report.evidence
                        && prior.event != report.evidence
                        && !(held.kind == Kind::Acknowledged && report.kind == Kind::Delivered),
                    "duplicate or stale correction evidence"
                );
            }
        }
        Ok(Self {
            event: event.event_id.clone(),
            actor: event.actor.clone(),
            origin: event.repository_id.clone(),
            evidence: report.clone(),
        })
    }
}

fn local_fact(state: &ChangeState, id: &str, origin: &str) -> bool {
    state.privilege_scope.as_ref().is_some_and(|s| {
        origin == s.local_origin
            && !s.imported_event_ids.contains(id)
            && s.permits(id, origin, crate::import_authorization::Role::Facts)
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Assignment {
    pub dispatch: String,
    binding: Option<String>,
    ending: Option<String>,
    assigned_brief: Option<String>,
    pub delivery: &'static str,
    pub result: &'static str,
    result_brief: Option<String>,
    reports: Vec<Record>,
}

#[derive(Debug, Serialize)]
pub struct Correction {
    pub brief: String,
    pub source: Source,
    actor: String,
    pub standing: &'static str,
    pub assignments: Vec<Assignment>,
}

pub fn names_discussion(state: &ChangeState, file: &str) -> bool {
    state.briefs.iter().any(|b| {
        source(b).is_some_and(|r| r.file == file) && local_fact(state, &b.event_id, &b.origin)
    })
}

pub fn applies(state: &ChangeState) -> bool {
    state.briefs.iter().any(|b| source(b).is_some())
}

pub fn project(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    at: Option<&str>,
) -> Result<Vec<Correction>> {
    if !applies(state) {
        return Ok(Vec::new());
    }
    let local = at.is_none().then(|| local_journal(ctx).ok()).flatten();
    let held = store.repository_events()?;
    let events = match at {
        Some(limit) => &held[..held.partition_point(|e| e.event_id.as_str() <= limit)],
        None => held.as_slice(),
    };
    Ok(derive(
        state,
        &run::rounds(events),
        local
            .as_ref()
            .map(|(dir, events)| (dir.as_path(), events.as_slice())),
        at.is_some(),
    ))
}

pub fn derive(
    state: &ChangeState,
    rounds: &[run::Round<'_>],
    local: Option<Local<'_>>,
    historical: bool,
) -> Vec<Correction> {
    state
        .briefs
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, brief)| {
            let r = source(brief)?;
            let next = state.briefs.get(index + 1);
            let standing = if next.is_some() {
                "superseded"
            } else if historical || state.is_closed() {
                "historical"
            } else if !local_fact(state, &brief.event_id, &brief.origin) {
                "imported"
            } else {
                r.standing(local)
            };
            let assignments = rounds
                .iter()
                .filter_map(|round| assignment(state, brief, r, next, standing, round))
                .collect();
            Some(Correction {
                brief: brief.event_id.clone(),
                source: r.clone(),
                actor: brief.actor.clone(),
                standing,
                assignments,
            })
        })
        .collect()
}

fn assignment(
    state: &ChangeState,
    brief: &Brief,
    r: &Source,
    next: Option<&Brief>,
    standing: &'static str,
    round: &run::Round,
) -> Option<Assignment> {
    let dispatch = round.dispatch;
    let Payload::RunDispatched {
        change: Some(id),
        brief_event_id: given,
        ..
    } = &dispatch.payload
    else {
        return None;
    };
    if id != &state.change_id
        || next.is_some_and(|n| dispatch.event_id >= n.event_id)
        || round
            .ending
            .as_ref()
            .is_some_and(|end| end.event.event_id < brief.event_id)
    {
        return None;
    }
    let prior = given.as_ref().filter(|id| *id < &dispatch.event_id);
    let current = prior == Some(&brief.event_id);
    let affected = prior == Some(&r.previous);
    let reports: Vec<_> = state
        .correction_reports
        .iter()
        .filter(|rec| {
            rec.evidence.dispatch == dispatch.event_id && rec.evidence.brief == brief.event_id
        })
        .cloned()
        .collect();
    let binding = round.binding.as_ref();
    let ending = round.ending.as_ref().map(|e| &e.event.event_id);
    let trusted = |event: &Event| local_fact(state, &event.event_id, &event.repository_id);
    let known = trusted(dispatch)
        && binding.is_none_or(|b| trusted(b.event))
        && round.ending.as_ref().is_none_or(|e| trusted(e.event));
    let conflict = binding.is_some_and(|b| !b.conflicts.is_empty());
    let has = |kind| {
        reports.iter().any(|rec| {
            rec.evidence.kind == kind
                && local_fact(state, &rec.event, &rec.origin)
                && binding.is_some_and(|b| rec.evidence.binding == b.event.event_id)
                && rec
                    .evidence
                    .ending
                    .as_ref()
                    .is_none_or(|id| Some(id) == ending)
        })
    };
    let delivery = if !known {
        "imported"
    } else if conflict {
        "conflict"
    } else if !current && !affected {
        "unknown-brief"
    } else if binding.is_none() {
        "unbound"
    } else if has(Kind::Acknowledged) {
        "acknowledged"
    } else if has(Kind::Delivered) {
        "unconfirmed"
    } else if current {
        "assigned"
    } else if ending.is_some() {
        "unreached"
    } else {
        "pending"
    };
    let result = if ending.is_none() {
        "open"
    } else if !known || conflict || binding.is_none() || (!affected && !current) {
        "unknown"
    } else if round
        .ending
        .as_ref()
        .is_some_and(|end| *end.outcome != crate::model::RunOutcome::Completed)
    {
        "no-completed-result"
    } else if standing != "operative" {
        "historical"
    } else if has(Kind::Result) {
        "reported-current"
    } else if affected {
        "stale"
    } else {
        "unconfirmed"
    };
    let result_brief = (result == "reported-current").then(|| brief.event_id.clone());
    Some(Assignment {
        dispatch: dispatch.event_id.clone(),
        binding: binding.map(|b| b.event.event_id.clone()),
        ending: ending.cloned(),
        assigned_brief: given.clone(),
        delivery,
        result,
        result_brief,
        reports,
    })
}

impl Correction {
    pub fn summary(&self) -> String {
        let mut line = format!(
            "{} → {} ({})",
            self.source.previous, self.brief, self.standing
        );
        for a in &self.assignments {
            line.push_str(&format!(
                "\n- dispatch {}: {}, result {}",
                a.dispatch, a.delivery, a.result
            ));
        }
        line
    }
}
