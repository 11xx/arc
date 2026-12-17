//! A pull-only join over explicitly selected journals and ledgers. Item links
//! retain their own identity while repository work is projected once.

use super::milestone::matrix;
use super::progress::reader::{
    self, Blocker, ItemRow, PersonQuestions, Reader, Registered, Registry,
};
use super::run::{self, RunSubject};
use super::Ctx;
use crate::journal::{self, milestone::TrackRole, series, JournalEvent};
use crate::model::{Access, AccessKind, AccessMode, Payload, RunOutcome, WorkIntent};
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
    /// Compare explicit scopes, recorded edits and pressure (arc-overlap/1)
    ///
    /// Includes the selected coordination report. Pair sides index rows and
    /// entries from zero. A null entry compares a whole declaration. Dispatch
    /// spans and project lanes index that report. Lane opening indices refer
    /// to replayed events at the recorded journal revision.
    /// Ended, expired, noncurrent and foreign-replica declarations are
    /// inactive. Only local metadata at the selected checkout supplies
    /// declared account locks and slot observations. Recorded
    /// footprints are whole-change observations, never attribution. Historical
    /// pairs describe the selected revisions only. An empty result cannot
    /// certify disjointness. Null times mean unavailable measurements.
    /// Gate names describe declared demand. Lease age, phase and historical
    /// timings establish neither live use nor available capacity. No locks,
    /// identity commands, gate runs or reservations. Limits per read are
    /// 32 repositories, 512 rows, 4096 entries, reasons and gate readings.
    /// Metadata files are limited to 256 KiB each. Paths without an
    /// unambiguous ledger root stay outside the path comparison.
    #[arg(long)]
    overlap: bool,
    /// Hypothetical arc-work-intent/1 JSON, repeatable. Prefix with REPOSITORY_ID= for multiple repositories
    ///
    /// Also accepted by run dispatch --intent and journal lane open --item
    /// ... --intent. Example JSON
    /// {"schema":"arc-work-intent/1","entries":[{"kind":"contract","name":"api:wire","mode":"write"}]}.
    /// Give 1..64 unique kind/name pairs, up to 256 bytes per name and
    /// 32768 bytes of input. Use read/write for literal path, directory
    /// (component prefix) or contract (namespace:key). Use shared/exclusive
    /// for resource (host:key or account:key). Labels contain ASCII letters,
    /// digits, dots, underscores and hyphens. Paths are repository-relative
    /// with slash separators, no dot segments, .git, backslashes, ~, $, colon,
    /// controls, replacement characters or padded segments. Omit private
    /// locators. Wildcards are literal. A declaration confers no authority.
    /// A single journal without a ledger can compare proposed contracts
    /// and resources only. Name a repository for ambiguous selections.
    #[arg(long, requires = "overlap", value_name = "[REPOSITORY_ID=]JSON")]
    propose: Vec<String>,
    /// Select a recorded footprint by exact REPOSITORY_ID::CHANGE=PATCHSET (repeatable, default latest)
    #[arg(long, requires = "overlap")]
    at_patchset: Vec<String>,
    /// Show integrated and closed changes in text output instead of collapsing them
    #[arg(long)]
    all: bool,
    /// Emit arc-coordination/1 JSON, or arc-overlap/1 with --overlap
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) t3_delegates: Vec<crate::t3_advisory::ThreadActiveT3Delegates>,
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
    #[serde(skip)]
    opening: usize,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) t3_delegates: Vec<crate::t3_advisory::ActiveT3Delegate>,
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) operator_corrections: Vec<run::RunCorrection>,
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
    fn of(round: &run::Round<'_>, journal_lineage: Option<Vec<String>>) -> Self {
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
            subject: round.subject.clone(),
            operator_corrections: Vec::new(),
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
    comparison: Option<&'a mut Comparison>,
    home: &'a Registered,
    registry: &'a Registry,
    selected: BTreeMap<&'a Path, (&'a Registered, Selection)>,
    open_change_states: Vec<(String, String, state::ChangeState)>,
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
                    opening: lane.opening,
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

    fn change(
        &mut self,
        project: &Registered,
        repository_id: &str,
        id: &str,
        rounds: &[run::Round],
        first: usize,
        local: &std::cell::OnceCell<Option<Vec<JournalEvent>>>,
    ) -> Result<()> {
        let Some(state) = project.ledger.state(id)? else {
            self.gap(
                format!("{repository_id}::{id}"),
                "change absent from ledger",
            );
            return Ok(());
        };
        if let Some(comparison) = self.comparison.as_mut() {
            comparison.edits(repository_id, id, &state)?;
        }
        if crate::operator_corrections::applies(&state) {
            let journal = if std::ptr::eq(project, self.home) {
                local
                    .get_or_init(|| journal::local_events(&project.journal_dir).ok().flatten())
                    .as_deref()
                    .map(|events| (project.journal_dir.as_path(), events))
            } else {
                None
            };
            let mut corrections = run::by_dispatch(crate::operator_corrections::derive(
                &state, rounds, journal, false,
            ));
            for span in &mut self.report.dispatches[first..] {
                if let Some(rows) = corrections.remove(&span.dispatch_event_id) {
                    span.operator_corrections = rows;
                }
            }
        }
        let patchset = state.latest_patchset();
        let change_row = Change {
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
            branch: state.branch.clone(),
            worktree: state.worktree.clone(),
            base: state.base.clone(),
            assigned_to: state.assigned_to.clone(),
            closure: state.closure.as_ref().map(|closure| closure.outcome),
            claim: state
                .claim
                .clone()
                .map(|claim| Claim::at(claim, self.report.observed_at)),
            blocked_by: state.blocked_by.clone(),
            lands_with: state.lands_with.clone(),
            cross_repo_lands_with: state.cross_repo_lands_with.clone(),
            t3_delegates: Vec::new(),
        };
        if state.closure.is_none() {
            self.open_change_states
                .push((repository_id.to_string(), id.to_string(), state));
        }
        self.report.changes.push(change_row);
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
        let rounds = run::rounds(&events);
        let first = self.report.dispatches.len();
        let local = std::cell::OnceCell::new();
        for round in &rounds {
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
            if let Some(comparison) = self.comparison.as_mut() {
                let Payload::RunDispatched { work_intent, .. } = &round.dispatch.payload else {
                    unreachable!()
                };
                comparison.assignment(
                    Some(&round.dispatch.repository_id),
                    Source::Dispatch {
                        span: self.report.dispatches.len(),
                        drift: "unknown",
                    },
                    work_intent.as_ref(),
                    if round.ending.is_some() {
                        Some("ended")
                    } else if round.dispatch.repository_id != store.repository_id {
                        Some("foreign-replica")
                    } else {
                        None
                    },
                );
            }
            self.report.dispatches.push(Span::of(round, lineage));
        }
        if let Some(id) = selection.dispatch {
            ensure!(found, "no dispatch with event id {id}");
        }
        for id in changes {
            if let Err(error) =
                self.change(project, &store.repository_id, &id, &rounds, first, &local)
            {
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
            if let Some(comparison) = self.comparison.as_mut() {
                for (lane, selected) in row.lanes.iter().enumerate() {
                    let opening = selected.opening;
                    let event = &events(project)?[opening];
                    comparison.assignment(
                        row.repository_id.as_deref(),
                        Source::Lane {
                            project: self.report.projects.len(),
                            lane,
                            opening,
                        },
                        event.work_intent.as_ref(),
                        (selected.state != "live").then_some("expired"),
                    );
                }
            }
            self.report.projects.push(row);
        }
        if self.comparison.is_some() {
            ensure!(
                repositories.len() <= 32,
                "more than 32 selected repositories"
            );
        }
        if let Some(comparison) = self.comparison.as_mut() {
            for row in &mut comparison.rows {
                if row
                    .repository_id
                    .as_ref()
                    .is_some_and(|id| ambiguous.contains(id))
                {
                    row.repository_id = None;
                }
            }
        }
        for (id, (project, store, selection)) in repositories {
            if ambiguous.contains(id) {
                continue;
            }
            if let Some(comparison) = self.comparison.as_mut() {
                comparison.resources(project, id, self.report.observed_at);
            }
            if let Err(error) = self.ledger(project, store, selection, &journals) {
                if explicit || std::ptr::eq(project, self.home) {
                    return Err(error);
                }
                self.gap(&project.slug, format!("ledger unreadable: {error:#}"));
            }
        }
        self.attach_t3_advisory();
        Ok(self.report)
    }

    /// Attach non-authoritative running T3 host-projected delegates to open
    /// changes and originating T3 threads (`basis: "t3-projection"`,
    /// `authoritative: false`). Never alters readiness, liveness, or ownership.
    fn attach_t3_advisory(&mut self) {
        let mut item_ids_by_change: BTreeMap<(Option<String>, String), Vec<String>> =
            BTreeMap::new();
        for track in &self.report.series {
            for item in &track.items {
                if let Some(change_id) = &item.change {
                    item_ids_by_change
                        .entry((item.repository_id.clone(), change_id.clone()))
                        .or_default()
                        .push(item.id.clone());
                }
            }
        }
        let subjects: Vec<crate::t3_advisory::CoordinateChangeSubject<'_>> = self
            .open_change_states
            .iter()
            .map(|(repo_id, change_id, state)| {
                let mut item_ids = item_ids_by_change
                    .get(&(Some(repo_id.clone()), change_id.clone()))
                    .cloned()
                    .unwrap_or_default();
                if let Some(unqualified) = item_ids_by_change.get(&(None, change_id.clone())) {
                    item_ids.extend(unqualified.iter().cloned());
                }
                crate::t3_advisory::CoordinateChangeSubject {
                    repository_id: repo_id.as_str(),
                    change_id: change_id.as_str(),
                    state,
                    series_item_ids: item_ids,
                }
            })
            .collect();
        let mut extra_sessions = Vec::new();
        for span in &self.report.dispatches {
            if let (Some(h), Some(s)) = (
                span.caller.harness.as_deref(),
                span.caller.session.as_deref(),
            ) {
                extra_sessions.push((h.to_owned(), s.to_owned()));
            }
        }
        for project in &self.report.projects {
            for lane in &project.lanes {
                extra_sessions.push((lane.owner.harness.clone(), lane.owner.session.clone()));
            }
        }
        let mut projection = crate::t3_advisory::coordinate_delegates(&subjects, &extra_sessions);
        for change in &mut self.report.changes {
            if change.closure.is_some() {
                continue;
            }
            if let Some(matched) = projection
                .by_change
                .remove(&(change.repository_id.clone(), change.change_id.clone()))
            {
                change.t3_delegates = matched;
            }
        }
        self.report.t3_delegates = projection.threads;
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
    build_with(ctx, subject, now, None)
}

fn build_with(
    ctx: &Ctx,
    subject: Subject<'_>,
    now: DateTime<Utc>,
    comparison: Option<&mut Comparison>,
) -> Result<Coordination> {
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
        comparison,
        home,
        registry: &registry,
        selected: BTreeMap::new(),
        open_change_states: Vec::new(),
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
            t3_delegates: Vec::new(),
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
    let mut comparison = Comparison::default();
    for pin in &args.at_patchset {
        let (key, patchset) = pin
            .split_once('=')
            .context("expected REPOSITORY_ID::CHANGE=PATCHSET")?;
        ensure!(
            comparison
                .pins
                .insert(key.to_owned(), patchset.to_owned())
                .is_none(),
            "duplicate patchset selection"
        );
    }
    let report = if args.overlap {
        build_with(ctx, subject, Utc::now(), Some(&mut comparison))?
    } else {
        build(ctx, subject, Utc::now())?
    };
    if args.overlap {
        comparison.finish(&report, &args.propose)?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&Overlap {
                    schema: OVERLAP_SCHEMA,
                    coordination: &report,
                    comparison: &comparison
                })?
            );
        } else {
            view::print_report(&report, args.all);
            view::print_comparison(&comparison, &report);
        }
    } else if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        view::print_report(&report, args.all);
    }
    Ok(0)
}

const OVERLAP_SCHEMA: &str = "arc-overlap/1";

#[derive(Serialize)]
struct Overlap<'a> {
    schema: &'static str,
    coordination: &'a Coordination,
    #[serde(flatten)]
    comparison: &'a Comparison,
}

/// Indices refer to the arrays of this observation only. The nested
/// coordination report supplies the exact identities and subject pins.
#[derive(Default, Serialize)]
struct Comparison {
    rows: Vec<Row>,
    pairs: Vec<Pair>,
    candidate_pairs: usize,
    undeclared: usize,
    pressure: Vec<Pressure>,
    history: Vec<History>,
    #[serde(skip)]
    pins: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Row {
    repository_id: Option<String>,
    source: Source,
    status: &'static str,
    entries: Vec<Access>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Source {
    Lane {
        project: usize,
        lane: usize,
        opening: usize,
    },
    Dispatch {
        span: usize,
        drift: &'static str,
    },
    Proposal {
        number: usize,
    },
    Gate {
        name: String,
    },
    Footprint {
        change: String,
        patchset: Option<String>,
        head: Option<String>,
        base: Option<String>,
        brief: Option<String>,
        current_brief: Option<String>,
        recorded_at: Option<DateTime<Utc>>,
    },
}

#[derive(Serialize)]
struct Pressure {
    repository_id: String,
    pool: crate::slots::PoolObservation,
    gate_locks: &'static str,
    live_use: &'static str,
}

#[derive(Serialize)]
struct History {
    repository_id: String,
    change: String,
    event: String,
    revision: String,
    recorded_at: DateTime<Utc>,
    gate: String,
    admission_ms: Option<u64>,
    wait_ms: Option<u64>,
    prepare_ms: Option<u64>,
    run_ms: Option<u64>,
}

#[derive(Clone, Copy, Serialize)]
struct Evidence {
    row: usize,
    entry: Option<usize>,
}

#[derive(Serialize)]
struct Pair {
    left: Evidence,
    right: Evidence,
    reason: &'static str,
}

impl Row {
    fn comparable(&self) -> bool {
        matches!(
            self.status,
            "declared" | "proposed" | "observed" | "historical"
        )
    }
}

impl Comparison {
    fn assignment(
        &mut self,
        repository_id: Option<&str>,
        source: Source,
        intent: Option<&WorkIntent>,
        inactive: Option<&'static str>,
    ) {
        self.undeclared += usize::from(intent.is_none());
        self.rows.push(Row {
            repository_id: repository_id.map(str::to_owned),
            source,
            status: inactive.unwrap_or(if intent.is_some() {
                "declared"
            } else {
                "undeclared"
            }),
            entries: intent.map(|i| i.entries.clone()).unwrap_or_default(),
        });
    }

    fn edits(&mut self, repo: &str, id: &str, state: &state::ChangeState) -> Result<()> {
        let key = format!("{repo}::{id}");
        let latest = state.latest_patchset();
        let patch = if let Some(pin) = self.pins.get(&key) {
            let mut found = state.patchsets.iter().filter(|p| &p.id == pin);
            let patch = found.next().context("unknown patchset selection")?;
            ensure!(found.next().is_none(), "ambiguous patchset selection");
            Some(patch)
        } else {
            latest
        };
        let mut row = Row {
            repository_id: Some(repo.to_owned()),
            source: Source::Footprint {
                change: id.to_owned(),
                patchset: patch.map(|p| p.id.clone()),
                head: patch.map(|p| p.head.clone()),
                base: patch.map(|p| p.base.clone()),
                brief: patch
                    .and_then(|p| p.brief_ref.as_ref())
                    .map(|b| b.event_id.clone()),
                current_brief: state.latest_brief().map(|b| b.event_id.clone()),
                recorded_at: patch.map(|p| p.created_at),
            },
            status: if patch.is_none() {
                "no-patchset"
            } else {
                "missing-footprint"
            },
            entries: Vec::new(),
        };
        if let Some((patch, footprint)) = patch.and_then(|p| p.footprint.as_ref().map(|f| (p, f))) {
            ensure!(
                footprint.paths.len() <= 4096,
                "footprint exceeds 4096 paths"
            );
            let mut seen = BTreeSet::new();
            row.entries = footprint
                .paths
                .iter()
                .map(|name| Access {
                    kind: AccessKind::Path,
                    name: name.clone(),
                    mode: AccessMode::Write,
                })
                .collect();
            row.status = if footprint.files != row.entries.len()
                || !row
                    .entries
                    .iter()
                    .all(|entry| entry.valid() && seen.insert(&entry.name))
            {
                row.entries.clear();
                "ambiguous-footprint"
            } else if state.closure.is_some()
                || patch.base != state.base
                || Some(&patch.id) != latest.map(|p| &p.id)
            {
                "historical"
            } else {
                "observed"
            };
        }
        self.pins.remove(&key);
        self.rows.push(row);
        for verification in &state.verifications {
            let Some(gate) = &verification.gate else {
                continue;
            };
            let timing = &verification.timing;
            ensure!(
                self.history.len() < 4096,
                "more than 4096 historical gate readings"
            );
            self.history.push(History {
                repository_id: repo.to_owned(),
                change: id.to_owned(),
                event: verification.event_id.clone(),
                revision: verification.recorded_revision.clone(),
                recorded_at: verification.created_at,
                gate: gate.clone(),
                admission_ms: timing.admission_ms,
                wait_ms: timing.wait_ms,
                prepare_ms: timing.prepare_ms,
                run_ms: timing.run_ms,
            });
        }
        Ok(())
    }

    fn resources(&mut self, project: &Registered, repo: &str, now: DateTime<Utc>) {
        use crate::slots::{observe_pool, PoolObservation};
        let mut pressure = Pressure {
            repository_id: repo.to_owned(),
            pool: PoolObservation::unknown("checkout-unknown"),
            gate_locks: "unknown",
            live_use: "unknown",
        };
        if let Some((top, common)) = checkout(project) {
            pressure.pool = observe_pool(&top, &common, now)
                .unwrap_or_else(|_| PoolObservation::unknown("unreadable-or-invalid"));
            if let Ok(locks) = declared_locks(&top, &common) {
                pressure.gate_locks = "observed";
                for (name, access) in locks {
                    self.rows.push(Row {
                        repository_id: Some(repo.to_owned()),
                        source: Source::Gate { name },
                        status: "declared",
                        entries: vec![access],
                    });
                }
            }
        }
        self.pressure.push(pressure);
    }

    fn finish(&mut self, report: &Coordination, proposals: &[String]) -> Result<()> {
        ensure!(self.pins.is_empty(), "patchset outside selected coverage");
        for (number, raw) in proposals.iter().enumerate() {
            let (repo, text) = if raw.trim_start().starts_with('{') {
                let repo = match &self.pressure[..] {
                    [one]
                        if report
                            .projects
                            .iter()
                            .all(|p| p.repository_id.as_ref() == Some(&one.repository_id)) =>
                    {
                        Some(&one.repository_id)
                    }
                    [] if report.projects.len() == 1 => None,
                    _ => bail!("qualify proposals with a selected repository ID"),
                };
                (repo, raw.as_str())
            } else {
                let (repo, text) = raw.split_once('=').context("expected REPOSITORY_ID=JSON")?;
                let selected = self
                    .pressure
                    .iter()
                    .find(|p| p.repository_id == repo)
                    .context("proposal outside selected repositories")?;
                (Some(&selected.repository_id), text)
            };
            let entries = WorkIntent::parse(text)?.entries;
            ensure!(
                repo.is_some()
                    || entries.iter().all(|entry| matches!(
                        entry.kind,
                        AccessKind::Contract | AccessKind::Resource
                    )),
                "proposed paths require an unambiguous selected repository"
            );
            self.rows.push(Row {
                repository_id: repo.cloned(),
                source: Source::Proposal { number },
                status: "proposed",
                entries,
            });
        }
        ensure!(
            self.rows.len() <= 512
                && self.rows.iter().map(|r| r.entries.len()).sum::<usize>() <= 4096,
            "overlap exceeds 512 rows or 4096 entries, narrow the selection"
        );
        self.compare_edits(report)?;
        let mut index: BTreeMap<(Option<&str>, AccessKind, &str), Vec<Evidence>> = BTreeMap::new();
        for (candidates, (row, r)) in self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.comparable())
            .enumerate()
        {
            self.candidate_pairs += candidates;
            for (entry, access) in r.entries.iter().enumerate() {
                let repo = match access.kind {
                    AccessKind::Path | AccessKind::Directory => {
                        let Some(id) = r.repository_id.as_deref() else {
                            continue;
                        };
                        Some(id)
                    }
                    _ => None,
                };
                index
                    .entry((repo, access.kind, &access.name))
                    .or_default()
                    .push(Evidence {
                        row,
                        entry: Some(entry),
                    });
            }
        }
        for (&(repo, kind, name), group) in &index {
            for (i, &left) in group.iter().enumerate() {
                for &right in &group[..i] {
                    compare(&self.rows, report, left, right, &mut self.pairs)?;
                }
                if repo.is_some() {
                    for (end, _) in name.match_indices('/') {
                        if let Some(parents) =
                            index.get(&(repo, AccessKind::Directory, &name[..end]))
                        {
                            for &right in parents {
                                compare(&self.rows, report, left, right, &mut self.pairs)?;
                            }
                        }
                    }
                    if kind == AccessKind::Path {
                        if let Some(dirs) = index.get(&(repo, AccessKind::Directory, name)) {
                            for &right in dirs {
                                compare(&self.rows, report, left, right, &mut self.pairs)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Compare the whole change with each explicitly scoped round. This
    /// says nothing about which executor made any particular edit.
    fn compare_edits(&mut self, report: &Coordination) -> Result<()> {
        let edits: BTreeMap<_, _> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let Source::Footprint {
                    change,
                    brief,
                    current_brief,
                    ..
                } = &row.source
                else {
                    return None;
                };
                Some((
                    (row.repository_id.clone(), change.clone()),
                    (index, brief.clone(), current_brief.clone(), row.status),
                ))
            })
            .collect();
        for i in 0..self.rows.len() {
            let row = &self.rows[i];
            let Source::Dispatch { span, .. } = row.source else {
                continue;
            };
            let dispatch = &report.dispatches[span];
            let Some(RunSubject::Change { id }) = &dispatch.subject else {
                continue;
            };
            if !row.comparable() {
                continue;
            }
            let Some((index, brief, current, status)) =
                edits.get(&(row.repository_id.clone(), id.clone()))
            else {
                self.rows[i].status = "unknown-change";
                continue;
            };
            if dispatch.brief_event_id.is_some() && dispatch.brief_event_id != *current {
                self.rows[i].status = if current.is_none() {
                    "unknown-brief"
                } else {
                    "noncurrent-brief"
                };
                continue;
            }
            let coverage = if *status != "observed" {
                *status
            } else if *brief != dispatch.brief_event_id || *brief != *current {
                "unmatched-brief"
            } else if !row
                .entries
                .iter()
                .any(|e| matches!(e.kind, AccessKind::Directory | AccessKind::Path))
            {
                "paths-undeclared"
            } else {
                let before = self.pairs.len();
                for (observed, path) in self.rows[*index].entries.iter().enumerate() {
                    if !row.entries.iter().any(|e| {
                        matches!(e.kind, AccessKind::Directory | AccessKind::Path)
                            && e.mode == AccessMode::Write
                            && (e.name == path.name
                                || (e.kind == AccessKind::Directory
                                    && path
                                        .name
                                        .strip_prefix(&e.name)
                                        .is_some_and(|s| s.starts_with('/'))))
                    }) {
                        ensure!(
                            self.pairs.len() < 4096,
                            "more than 4096 overlap reasons, narrow the selection"
                        );
                        self.pairs.push(Pair {
                            left: Evidence {
                                row: i,
                                entry: None,
                            },
                            right: Evidence {
                                row: *index,
                                entry: Some(observed),
                            },
                            reason: "out-of-intent",
                        });
                    }
                }
                if self.pairs.len() == before {
                    "no-observed-drift"
                } else {
                    "out-of-intent"
                }
            };
            self.rows[i].source = Source::Dispatch {
                span,
                drift: coverage,
            };
        }
        Ok(())
    }
}

fn compare(
    rows: &[Row],
    report: &Coordination,
    left: Evidence,
    right: Evidence,
    pairs: &mut Vec<Pair>,
) -> Result<()> {
    if left.row == right.row {
        return Ok(());
    }
    let a = &rows[left.row];
    let b = &rows[right.row];
    if let (Source::Dispatch { span, .. }, Source::Footprint { change, .. })
    | (Source::Footprint { change, .. }, Source::Dispatch { span, .. }) = (&a.source, &b.source)
    {
        if a.repository_id == b.repository_id
            && matches!(&report.dispatches[*span].subject,Some(RunSubject::Change{id}) if id==change)
        {
            return Ok(());
        }
    }
    let x = &a.entries[left.entry.context("missing indexed entry")?];
    let y = &b.entries[right.entry.context("missing indexed entry")?];
    use AccessMode::*;
    let reason = match (x.mode, y.mode) {
        (Shared, Shared) => "shared-resource",
        (Exclusive, _) | (_, Exclusive) => "exclusive-contention",
        (Read, Read) => "shared-read",
        (Write, Write) => "write-write",
        _ if x.kind == AccessKind::Contract => "producer-consumer",
        _ => "read-write",
    };
    ensure!(
        pairs.len() < 4096,
        "more than 4096 overlap reasons, narrow the selection"
    );
    pairs.push(Pair {
        left,
        right,
        reason,
    });
    Ok(())
}

/// Resolve the ordinary primary or linked checkout from local metadata.
/// Unrecognized layouts provide no evidence about the pool or account.
fn checkout(project: &Registered) -> Option<(PathBuf, PathBuf)> {
    let repo = crate::gitio::answers::repository(project.ledger.repo.as_deref()?)?;
    if repo.admin == repo.directory {
        return None;
    }
    let common = match crate::slots::read_metadata(&repo.admin.join("commondir")).ok()? {
        None => repo.admin,
        Some(path) => repo.admin.join(path.trim_end()).canonicalize().ok()?,
    };
    if !common.ends_with(".git")
        || !common.join("objects").is_dir()
        || repo.directory.join(".arc").is_symlink()
    {
        return None;
    }
    Some((repo.directory, common))
}

/// Read the two declaration layers only. No gate selection, policy
/// evaluation, invariant reads or admission takes place.
fn declared_locks(top: &Path, common: &Path) -> Result<BTreeMap<String, Access>> {
    use crate::slots::read_metadata;
    let mut locks = BTreeMap::new();
    for (path, operator) in [
        (top.join(".arc/gates.toml"), false),
        (common.join("arc/operator-policy.toml"), true),
    ] {
        let Some(text) = read_metadata(&path)? else {
            continue;
        };
        let layer = if operator {
            crate::gates::parse_operator_text(&text)?
        } else {
            toml::from_str::<crate::gates::GatesFile>(&text)?
        };
        for (name, gate) in layer.gates {
            if let Some(lock) = gate.exclusive {
                let access = Access {
                    kind: AccessKind::Resource,
                    name: format!("account:{lock}"),
                    mode: AccessMode::Exclusive,
                };
                ensure!(
                    access.valid()
                        && name.len() <= 256
                        && !name.chars().any(char::is_control)
                        && locks
                            .get(&name)
                            .is_none_or(|held: &Access| held.name == access.name),
                    "ambiguous gate lock"
                );
                locks.insert(name, access);
            }
        }
    }
    Ok(locks)
}
