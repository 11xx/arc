//! A pull-only join over explicitly selected journals and ledgers. Item links
//! retain their own identity while repository work is projected once.

use super::milestone::matrix;
use super::progress::reader::{
    self, Blocker, ItemRow, PersonQuestions, Reader, Registered, Registry,
};
use super::run::{self, RunSubject};
use super::Ctx;
use crate::journal::{self, milestone::TrackRole, series, JournalEvent};
use crate::model::{Payload, RunOutcome};
use crate::state::{self, ClaimIdentity, ClaimState};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use clap::{ArgGroup, Args};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod view;

const COORDINATION_SCHEMA: &str = "arc-coordination/1";

#[derive(Args)]
#[command(group(ArgGroup::new("scope").required(true).args(["series", "milestone", "change_flag", "dispatch"])))]
pub(crate) struct CoordinateArgs {
    /// Series topic or filename in this journal
    #[arg(long)]
    series: Option<String>,
    /// Milestone topic or filename in this journal, including its attached tracks
    #[arg(long)]
    milestone: Option<String>,
    /// Change ID or unique prefix, optionally qualified as PROJECT::CHANGE
    #[arg(long, id = "change_flag", value_name = "CHANGE")]
    change: Option<String>,
    /// Exact dispatch event ID, optionally qualified as PROJECT::DISPATCH
    #[arg(long)]
    dispatch: Option<String>,
    /// Emit arc-coordination/1 JSON instead of plain text
    #[arg(long)]
    json: bool,
}

#[derive(Serialize)]
pub(crate) struct Coordination {
    pub(crate) schema: &'static str,
    pub(crate) observed_at: DateTime<Utc>,
    pub(crate) scope: Scope,
    pub(crate) projects: Vec<Project>,
    pub(crate) milestone_waves: Vec<matrix::WaveReport>,
    pub(crate) series: Vec<Track>,
    pub(crate) changes: Vec<Change>,
    pub(crate) dispatches: Vec<Span>,
    pub(crate) unknown: Vec<Gap>,
}

#[derive(Serialize)]
pub(crate) struct Scope {
    pub(crate) kind: &'static str,
    pub(crate) reference: String,
    pub(crate) journal_dir: PathBuf,
}

#[derive(Serialize)]
pub(crate) struct Gap {
    pub(crate) subject: String,
    pub(crate) reason: String,
}

#[derive(Serialize)]
pub(crate) struct Project {
    pub(crate) project_slug: Option<String>,
    pub(crate) journal_dir: PathBuf,
    pub(crate) repository_id: Option<String>,
    pub(crate) journal_revision: Option<String>,
    pub(crate) artifact_claims: BTreeMap<String, Vec<Claim>>,
    pub(crate) lanes: Vec<Lane>,
}

#[derive(Serialize)]
pub(crate) struct Lane {
    pub(crate) topic: String,
    pub(crate) owner: journal::LaneOwner,
    pub(crate) state: String,
    pub(crate) item: journal::LaneItem,
    pub(crate) last_activity: String,
    pub(crate) ttl_seconds: u64,
    pub(crate) expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub(crate) struct Claim {
    pub(crate) claim_id: String,
    pub(crate) owner: ClaimIdentity,
    pub(crate) claimed_at: DateTime<Utc>,
    pub(crate) ttl_seconds: u64,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) stage: String,
    pub(crate) stage_started_at: DateTime<Utc>,
    pub(crate) budget_seconds: Option<u64>,
    pub(crate) expired: bool,
    pub(crate) stale: bool,
}

impl Claim {
    fn at(claim: ClaimState, now: DateTime<Utc>) -> Self {
        let timing = state::claim_timing_at(&claim, now);
        Self {
            claim_id: claim.claim_id,
            owner: claim.owner,
            claimed_at: claim.claimed_at,
            ttl_seconds: claim.ttl_seconds,
            expires_at: timing.expires_at,
            stage: timing.stage,
            stage_started_at: timing.stage_started_at,
            budget_seconds: timing.budget_seconds,
            expired: timing.expired,
            stale: timing.stale,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Track {
    pub(crate) project_slug: Option<String>,
    pub(crate) journal_dir: Option<PathBuf>,
    pub(crate) file: String,
    pub(crate) role: Option<TrackRole>,
    pub(crate) waves: Vec<series::Wave>,
    pub(crate) unavailable: Option<String>,
    pub(crate) items: Vec<Item>,
}

#[derive(Serialize)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) stage: &'static str,
    pub(crate) wave: Option<String>,
    pub(crate) change: Option<String>,
    pub(crate) project_slug: Option<String>,
    pub(crate) repository_id: Option<String>,
    pub(crate) source: Option<reader::SourceStatus>,
    pub(crate) depends_on: Vec<String>,
    pub(crate) waiting: Option<reader::Waiting>,
    pub(crate) split_into: Vec<String>,
    pub(crate) transferred_from: Option<series::ItemRef>,
    pub(crate) transferred_to: Option<series::ItemRef>,
    pub(crate) series_readiness: &'static str,
    pub(crate) series_blockers: Vec<Blocker>,
    pub(crate) readiness: &'static str,
    pub(crate) milestone_barriers: Vec<Blocker>,
}

#[derive(Serialize)]
pub(crate) struct Change {
    pub(crate) repository_id: String,
    pub(crate) change_id: String,
    pub(crate) branch: String,
    pub(crate) worktree: Option<String>,
    pub(crate) base: String,
    pub(crate) patchset: Option<String>,
    pub(crate) head: Option<String>,
    pub(crate) integrated_revision: Option<String>,
    pub(crate) assigned_to: Option<String>,
    pub(crate) closure: Option<crate::model::Closure>,
    pub(crate) claim: Option<Claim>,
    pub(crate) blocked_by: Vec<String>,
    pub(crate) lands_with: Vec<String>,
    pub(crate) cross_repo_lands_with: Vec<crate::landing::CrossRepoLandsWithPartner>,
}

#[derive(Serialize)]
pub(crate) struct Span {
    pub(crate) repository_id: String,
    pub(crate) dispatch_event_id: String,
    pub(crate) subject: Option<RunSubject>,
    pub(crate) journal_digest: Option<String>,
    pub(crate) journal_lineage: Option<Vec<String>>,
    pub(crate) round: Option<usize>,
    pub(crate) route: String,
    pub(crate) worktree: String,
    pub(crate) brief_event_id: Option<String>,
    pub(crate) caller: Caller,
    pub(crate) dispatched_at: DateTime<Utc>,
    pub(crate) assignment: &'static str,
    pub(crate) bindings: Vec<Binding>,
    pub(crate) ending_event_id: Option<String>,
    pub(crate) ended_at: Option<DateTime<Utc>>,
    pub(crate) outcome: Option<RunOutcome>,
    pub(crate) reviewed_head: Option<String>,
    pub(crate) liveness: &'static str,
}

#[derive(Serialize)]
pub(crate) struct Caller {
    pub(crate) actor: String,
    pub(crate) harness: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) on_behalf_of: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Binding {
    pub(crate) event_id: String,
    pub(crate) bound_at: DateTime<Utc>,
    pub(crate) executor_harness: String,
    pub(crate) executor_session: String,
    pub(crate) role: String,
    pub(crate) recorded_role: Option<String>,
    pub(crate) parent_session: Option<String>,
    pub(crate) forked_from: Option<String>,
    pub(crate) handle: Option<String>,
}

impl Span {
    fn of(round: run::Round<'_>, journal_lineage: Option<Vec<String>>) -> Self {
        let event = round.dispatch;
        let Payload::RunDispatched {
            route,
            worktree,
            brief_event_id,
            journal,
            ..
        } = &event.payload
        else {
            unreachable!("rounds contains only dispatches")
        };
        let bindings: Vec<_> = round
            .binding
            .iter()
            .flat_map(|first| std::iter::once(first).chain(&first.conflicts))
            .map(|binding| Binding {
                event_id: binding.event.event_id.clone(),
                bound_at: binding.event.created_at,
                executor_harness: binding.executor_harness.clone(),
                executor_session: binding.executor_session.clone(),
                role: binding.role.clone().unwrap_or_else(|| "implementer".into()),
                recorded_role: binding.role.clone(),
                parent_session: binding.parent_session.clone(),
                forked_from: binding.forked_from.clone(),
                handle: binding.handle.clone(),
            })
            .collect();
        let end = round.ending.as_ref();
        Self {
            repository_id: event.repository_id.clone(),
            dispatch_event_id: event.event_id.clone(),
            subject: round.subject,
            journal_digest: journal.as_ref().map(|j| j.digest.clone()),
            journal_lineage,
            round: round.round,
            route: route.clone(),
            worktree: worktree.clone(),
            brief_event_id: brief_event_id.clone(),
            caller: Caller {
                actor: event.actor.clone(),
                harness: event.harness.clone(),
                session: event.session.clone(),
                on_behalf_of: event.on_behalf_of.clone(),
            },
            dispatched_at: event.created_at,
            assignment: match bindings.len() {
                0 => "unbound",
                1 => "bound",
                _ => "conflict",
            },
            bindings,
            ending_event_id: end.map(|e| e.event.event_id.clone()),
            ended_at: end.map(|e| e.event.created_at),
            outcome: end.map(|e| *e.outcome),
            reviewed_head: end.and_then(|e| e.reviewed_head.clone()),
            liveness: "unknown",
        }
    }
}

#[derive(Default)]
struct Selection {
    changes: BTreeSet<String>,
    files: BTreeSet<String>,
    series: BTreeSet<String>,
    dispatch: Option<String>,
}

struct Observation<'a> {
    home: &'a Registered,
    registry: &'a Registry,
    selected: BTreeMap<&'a Path, (&'a Registered, Selection)>,
    report: Coordination,
}

fn events(project: &Registered) -> Result<&[JournalEvent]> {
    project.events().map_err(|reason| {
        anyhow::anyhow!("cannot read {}: {reason}", project.journal_dir.display())
    })
}

fn slug(project: &Registered) -> Option<String> {
    (!project.slug.is_empty()).then(|| project.slug.clone())
}

impl<'a> Observation<'a> {
    fn select(&mut self, project: &'a Registered) -> &mut Selection {
        &mut self
            .selected
            .entry(&project.journal_dir)
            .or_insert_with(|| (project, Selection::default()))
            .1
    }

    fn gap(&mut self, subject: impl Into<String>, reason: impl Into<String>) {
        self.report.unknown.push(Gap {
            subject: subject.into(),
            reason: reason.into(),
        });
    }

    fn linked(
        &mut self,
        owner: &'a Registered,
        slug: Option<&str>,
        subject: &str,
    ) -> Option<&'a Registered> {
        let Some(slug) = slug else { return Some(owner) };
        let project = self.registry.get(slug);
        if project.is_none() {
            self.gap(
                format!("{slug}::{subject}"),
                "project unregistered or ambiguous",
            );
        }
        project
    }

    fn track(
        &mut self,
        owner: &'a Registered,
        series: series::Series,
        role: Option<TrackRole>,
        rows: Vec<ItemRow>,
    ) {
        let selection = self.select(owner);
        selection.series.insert(series.file.clone());
        selection.files.insert(series.file.clone());
        let mut items = Vec::new();
        for mut row in rows {
            for blocker in &mut row.blocked_by {
                if blocker.stage == "unknown" && blocker.reason.is_none() {
                    blocker.reason = Some("linked change absent or unreadable".into());
                }
            }
            let mut repository_id = None;
            if let Some(id) = &row.change {
                if let Some(target) = self.linked(owner, row.project_slug.as_deref(), id) {
                    self.select(target).changes.insert(id.clone());
                    repository_id = target
                        .ledger
                        .store()
                        .ok()
                        .flatten()
                        .map(|s| s.repository_id.clone());
                }
            }
            if let Some(source) = &row.source {
                if let Some(target) =
                    self.linked(owner, source.project_slug.as_deref(), &source.file)
                {
                    self.select(target).files.insert(source.file.clone());
                }
            }
            let (series_readiness, count) = row
                .before_barrier
                .unwrap_or((row.readiness, row.blocked_by.len()));
            let milestone_barriers = row.blocked_by.split_off(count);
            items.push(Item {
                id: row.id,
                title: row.title,
                stage: row.stage,
                wave: row.wave,
                change: row.change,
                project_slug: row.project_slug,
                repository_id,
                source: row.source,
                depends_on: row.depends_on,
                waiting: row.waiting,
                split_into: row.split_into,
                transferred_from: row.transferred_from,
                transferred_to: row.transferred_to,
                series_readiness,
                series_blockers: row.blocked_by,
                readiness: row.readiness,
                milestone_barriers,
            });
        }
        self.report.series.push(Track {
            project_slug: slug(owner),
            journal_dir: Some(owner.journal_dir.clone()),
            file: series.file,
            role,
            waves: series.waves,
            unavailable: None,
            items,
        });
    }

    fn milestone(&mut self, name: &str) -> Result<()> {
        let home = self.home;
        let mut reports = matrix::build_with_registry(
            &home.journal_dir,
            events(home)?,
            &home.ledger,
            self.registry,
            Some(name),
            false,
            false,
            self.report.observed_at,
        )?;
        let ms = reports.pop().context("missing milestone")?;
        self.select(home).files.insert(ms.file.clone());
        self.report.scope.reference = ms.file;
        self.report.milestone_waves = ms.waves;
        for track in ms.tracks {
            let owner = self.linked(home, track.project.as_deref(), &track.file);
            if let Some(reason) = track.unavailable {
                ensure!(
                    !owner.is_some_and(|p| std::ptr::eq(p, home)),
                    "cannot read local track {}: {reason}",
                    track.file
                );
                self.report.series.push(Track {
                    project_slug: track.project,
                    journal_dir: owner.map(|p| p.journal_dir.clone()),
                    file: track.file,
                    role: Some(track.role),
                    waves: Vec::new(),
                    unavailable: Some(reason),
                    items: Vec::new(),
                });
                continue;
            }
            let project = owner.context("missing milestone track project")?;
            let series = series::replay(events(project)?, &track.file)
                .context("missing milestone series")?;
            self.track(project, series, Some(track.role), track.items);
        }
        Ok(())
    }

    fn series(&mut self, name: &str) -> Result<()> {
        let home = self.home;
        let events = events(home)?;
        let series = series::named_in(events, &home.journal_dir, name)?;
        let questions = PersonQuestions::new(&home.journal_dir, events);
        let reader = Reader::new(
            &home.ledger,
            &home.journal_dir,
            self.registry.slug_of(&home.journal_dir),
            events,
            self.registry,
            &questions,
            self.report.observed_at,
        );
        let rows = reader.rows(&series)?;
        self.report.scope.reference = series.file.clone();
        self.track(home, series, None, rows);
        Ok(())
    }

    fn explicit(&mut self, reference: &str, dispatch: bool) -> Result<()> {
        let (project, id) = match reference.split_once("::") {
            Some((name, id)) => (
                self.registry
                    .resolve(name)
                    .with_context(|| format!("unregistered or ambiguous project {name:?}"))?,
                id,
            ),
            None => (self.home, reference),
        };
        crate::ids::validate_id_component(id)?;
        self.report.scope.journal_dir = project.journal_dir.clone();
        let store = project
            .ledger
            .store()?
            .context("selected project has no ledger")?;
        if dispatch {
            self.select(project).dispatch = Some(id.to_string());
        } else {
            self.select(project)
                .changes
                .insert(store.resolve_change(id)?);
        }
        Ok(())
    }

    fn journal(&mut self, project: &Registered, selection: &Selection) -> Result<Project> {
        let mut row = Project {
            project_slug: slug(project),
            journal_dir: project.journal_dir.clone(),
            repository_id: None,
            journal_revision: None,
            artifact_claims: BTreeMap::new(),
            lanes: Vec::new(),
        };
        if selection.files.is_empty() {
            return Ok(row);
        }
        let events = match events(project) {
            Ok(events) => events,
            Err(error) if !std::ptr::eq(project, self.home) => {
                self.gap(&project.slug, format!("journal unreadable: {error:#}"));
                return Ok(row);
            }
            Err(error) => return Err(error),
        };
        let mut revision = Sha256::new();
        serde_json::to_writer(&mut revision, events)?;
        row.journal_revision = Some(format!("sha256:{}", hex::encode(revision.finalize())));
        for file in &selection.files {
            let claims = journal::open_artifact_claims(events, file)
                .into_iter()
                .map(|claim| Claim::at(claim.state, self.report.observed_at))
                .collect();
            row.artifact_claims.insert(file.clone(), claims);
        }
        if !selection.series.is_empty() {
            for lane in journal::lanes_from_journal(events, self.report.observed_at) {
                let expires_at = lane.expires_at();
                let Some(item) = lane
                    .item
                    .filter(|item| selection.series.contains(&item.file))
                else {
                    continue;
                };
                row.lanes.push(Lane {
                    expires_at,
                    topic: lane.topic,
                    owner: lane.owner,
                    state: lane.state,
                    item,
                    last_activity: lane.last_activity,
                    ttl_seconds: lane.ttl_seconds,
                });
            }
        }
        Ok(row)
    }

    fn change(&mut self, project: &Registered, repository_id: &str, id: &str) -> Result<()> {
        let Some(state) = project.ledger.state(id)? else {
            self.gap(
                format!("{repository_id}::{id}"),
                "change absent from ledger",
            );
            return Ok(());
        };
        let patchset = state.latest_patchset();
        self.report.changes.push(Change {
            repository_id: repository_id.to_string(),
            change_id: id.to_string(),
            patchset: patchset.map(|p| p.id.clone()),
            head: patchset.map(|p| p.head.clone()),
            integrated_revision: state.closure.as_ref().and_then(|closure| {
                closure
                    .landing
                    .as_ref()
                    .map(|landing| landing.target_after.clone())
                    .or_else(|| closure.integrated_commit.clone())
            }),
            branch: state.branch,
            worktree: state.worktree,
            base: state.base,
            assigned_to: state.assigned_to,
            closure: state.closure.map(|closure| closure.outcome),
            claim: state
                .claim
                .map(|claim| Claim::at(claim, self.report.observed_at)),
            blocked_by: state.blocked_by,
            lands_with: state.lands_with,
            cross_repo_lands_with: state.cross_repo_lands_with,
        });
        Ok(())
    }

    fn lineage(&self, project: &Registered, reference: &str) -> Result<Vec<String>> {
        // A recorded locator may identify a selected or registered journal.
        // Never use a dispatch payload as authority to open an arbitrary path.
        let (owner, file) = match journal::split_qualified(reference) {
            Some((dir, file)) => {
                let dir = Path::new(dir);
                let owner = if dir == self.home.journal_dir {
                    self.home
                } else {
                    self.registry.by_dir(dir).context("unregistered journal")?
                };
                (owner, file)
            }
            None => (project, reference),
        };
        ensure!(
            !file.contains(['/', '\\']) && journal::parse_artifact_name(file).is_some(),
            "invalid journal subject"
        );
        let events = events(owner)?;
        ensure!(
            events
                .iter()
                .any(|event| event.file.as_deref() == Some(file)),
            "subject absent from journal history"
        );
        Ok(journal::transition_lineage_in(
            &owner.journal_dir,
            events,
            reference,
        ))
    }

    fn ledger(
        &mut self,
        project: &'a Registered,
        store: &crate::store::Store,
        selection: Selection,
        journals: &BTreeMap<&Path, BTreeSet<String>>,
    ) -> Result<()> {
        let events = store.repository_events()?;
        let mut changes = selection.changes;
        let mut found = false;
        let mut lineages = BTreeMap::new();
        for round in run::rounds(&events) {
            let event_id = &round.dispatch.event_id;
            let selected = if let Some(id) = &selection.dispatch {
                id == event_id
            } else {
                match &round.subject {
                    Some(RunSubject::Change { id }) => changes.contains(id),
                    Some(RunSubject::Journal { file }) => match journal::split_qualified(file) {
                        None => selection.files.contains(file),
                        Some((dir, name)) => journals.iter().any(|(selected, names)| {
                            names.contains(name) && reader::same_dir(selected, Path::new(dir))
                        }),
                    },
                    _ => false,
                }
            };
            if !selected {
                continue;
            }
            found = true;
            let lineage = match &round.subject {
                Some(RunSubject::Journal { file }) => {
                    let held = lineages
                        .entry(file.clone())
                        .or_insert_with(|| self.lineage(project, file));
                    match held {
                        Ok(lineage) => Some(lineage.clone()),
                        Err(reason) => {
                            self.gap(event_id, format!("journal lineage unknown: {reason:#}"));
                            None
                        }
                    }
                }
                Some(RunSubject::Change { id }) => {
                    changes.insert(id.clone());
                    None
                }
                _ => None,
            };
            if let Some(binding) = &round.binding {
                for candidate in std::iter::once(binding).chain(&binding.conflicts) {
                    run::ensure_portable_bindings(std::slice::from_ref(candidate.event))?;
                }
            }
            self.report.dispatches.push(Span::of(round, lineage));
        }
        if let Some(id) = selection.dispatch {
            ensure!(found, "no dispatch with event id {id}");
        }
        for id in changes {
            if let Err(error) = self.change(project, &store.repository_id, &id) {
                if std::ptr::eq(project, self.home)
                    || matches!(self.report.scope.kind, "change" | "dispatch")
                {
                    return Err(error);
                }
                self.gap(
                    format!("{}::{id}", project.slug),
                    format!("change unreadable: {error:#}"),
                );
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Coordination> {
        // Distinct item paths can converge on the same repository. Keep the
        // journal observations separate and union their ledger subjects before
        // numbering rounds or rendering any work.
        // An assignment may name another selected journal with a qualified
        // reference. Keep its filename paired with the owning directory.
        let journals = self
            .selected
            .values()
            .map(|(project, selection)| (project.journal_dir.as_path(), selection.files.clone()))
            .collect();
        let mut repositories = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        let explicit = matches!(self.report.scope.kind, "change" | "dispatch");
        for (_, (project, selection)) in std::mem::take(&mut self.selected) {
            let mut row = self.journal(project, &selection)?;
            match project.ledger.store() {
                Ok(Some(store)) => {
                    row.repository_id = Some(store.repository_id.clone());
                    let (owner, held, subjects) = repositories
                        .entry(&store.repository_id)
                        .or_insert_with(|| (project, store, Selection::default()));
                    if store.root != held.root {
                        ambiguous.insert(&store.repository_id);
                        self.gap(
                            &store.repository_id,
                            "multiple ledger roots for one repository",
                        );
                    } else {
                        if std::ptr::eq(project, self.home) {
                            *owner = project;
                        }
                        subjects.changes.extend(selection.changes);
                        subjects.files.extend(selection.files);
                        subjects.dispatch = selection.dispatch;
                    }
                }
                Ok(None) => {
                    if !selection.changes.is_empty() {
                        self.gap(
                            project.journal_dir.display().to_string(),
                            "linked ledger unavailable",
                        );
                    }
                }
                Err(error) if !explicit && !std::ptr::eq(project, self.home) => {
                    self.gap(&project.slug, format!("ledger unreadable: {error:#}"));
                }
                Err(error) => return Err(error),
            }
            self.report.projects.push(row);
        }
        for (id, (project, store, selection)) in repositories {
            if ambiguous.contains(id) {
                continue;
            }
            if let Err(error) = self.ledger(project, store, selection, &journals) {
                if explicit || std::ptr::eq(project, self.home) {
                    return Err(error);
                }
                self.gap(&project.slug, format!("ledger unreadable: {error:#}"));
            }
        }
        Ok(self.report)
    }
}

/// Exact input for callers composing a read at a shared lease clock.
#[derive(Clone, Copy)]
pub(crate) enum Subject<'a> {
    Series(&'a str),
    Milestone(&'a str),
    Change(&'a str),
    Dispatch(&'a str),
}

pub(crate) fn build(ctx: &Ctx, subject: Subject<'_>, now: DateTime<Utc>) -> Result<Coordination> {
    let dir = journal::resolve_dir(&ctx.cwd)?;
    let (kind, name) = match subject {
        Subject::Series(name) => ("series", name),
        Subject::Milestone(name) => ("milestone", name),
        Subject::Change(name) => ("change", name),
        Subject::Dispatch(name) => ("dispatch", name),
    };
    let direct =
        matches!(subject, Subject::Change(_) | Subject::Dispatch(_)) && !name.contains("::");
    let registry = if direct {
        Registry::lazy()
    } else {
        Registry::for_coordination(ctx, &dir)?
    };
    let local;
    let home = match (!direct).then(|| registry.by_dir(&dir)).flatten() {
        Some(project) => project,
        None => {
            local = Registered::local(ctx, dir.clone());
            &local
        }
    };
    let mut observation = Observation {
        home,
        registry: &registry,
        selected: BTreeMap::new(),
        report: Coordination {
            schema: COORDINATION_SCHEMA,
            observed_at: now,
            scope: Scope {
                kind,
                reference: name.to_string(),
                journal_dir: dir,
            },
            projects: Vec::new(),
            milestone_waves: Vec::new(),
            series: Vec::new(),
            changes: Vec::new(),
            dispatches: Vec::new(),
            unknown: Vec::new(),
        },
    };
    match subject {
        Subject::Series(name) => observation.series(name)?,
        Subject::Milestone(name) => observation.milestone(name)?,
        Subject::Change(name) => observation.explicit(name, false)?,
        Subject::Dispatch(name) => observation.explicit(name, true)?,
    }
    observation.finish()
}

pub(crate) fn run(ctx: &Ctx, args: CoordinateArgs) -> Result<i32> {
    let subject = match (&args.series, &args.milestone, &args.change, &args.dispatch) {
        (Some(name), None, None, None) => Subject::Series(name),
        (None, Some(name), None, None) => Subject::Milestone(name),
        (None, None, Some(name), None) => Subject::Change(name),
        (None, None, None, Some(name)) => Subject::Dispatch(name),
        _ => bail!("select exactly one scope"),
    };
    let report = build(ctx, subject, Utc::now())?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        view::print_report(&report);
    }
    Ok(0)
}
